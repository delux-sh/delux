// delux-agent-status adapter. Installed by `delux agents install`; reinstalling replaces this file.
// Reports a Pi or OMP session's status to tmux, where Delux reads it.
//
// Install on each computer that runs Pi or OMP inside tmux:
//   delux agents install pi
//   delux agents install omp
//
// It sets the pane option `@agent_status` to "working", "waiting" or "done",
// followed by the Unix time of the change. Outside tmux it does nothing.
//
// One file serves both tools: OMP is built on Pi and can share Pi's extension
// directory, where two different adapters would both load and disagree.

import { spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { chmodSync, closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, unlinkSync, writeFileSync } from "node:fs";
import { createServer, type Server, type Socket } from "node:net";
import { join } from "node:path";

type State = "working" | "waiting" | "done";
type Activity = "idle" | State;

/** The only event and context fields this adapter reads. */
interface StatusEvent {
	toolName?: string;
	toolCallId?: string;
}
interface StatusContext {
	agent?: { kind?: string };
	sessionManager?: { getSessionId?(): string | undefined };
	getAttentionInteractions?(): unknown[];
	respondToAttentionInteraction?(answer: AttentionAnswer): Promise<AttentionReceipt>;
}
type Handler = (event: StatusEvent | undefined, ctx: StatusContext | undefined) => Promise<void> | void;
// Structural on purpose: each tool types its events differently and adds
// events between versions, and importing either tool's types would tie this
// file to one of them.
interface Host {
	on(event: string, handler: Handler): void;
}

// Two tmux commands started together can finish in either order, so each
// change waits for the one before it. Otherwise "done" could lose to "working".
let applied: Promise<void> = Promise.resolve();

/** Set, or with `null` clear, the status on this process's own tmux pane. */
function report(state: State | null): Promise<void> {
	const pane = process.env.TMUX_PANE;
	if (!process.env.TMUX || !pane) return applied;
	const args =
		state === null
			? ["set-option", "-p", "-u", "-t", pane, "@agent_status"]
			: ["set-option", "-p", "-t", pane, "@agent_status", `${state} ${Math.floor(Date.now() / 1000)}`];
	applied = applied.then(
		() =>
			new Promise<void>(resolve => {
				try {
					// A stuck tmux must not hold up the agent, and a missing one is not an error.
					const child = spawn("tmux", args, { stdio: "ignore", timeout: 2000 });
					child.on("error", () => resolve());
					child.on("exit", () => resolve());
				} catch {
					resolve();
				}
			}),
	);
	return applied;
}

type AttentionAnswer = {
	responseID: string;
	id: string;
	revision: string;
	text?: string;
	choiceID?: string;
	formValues?: Record<string, string | number | string[]>;
};
type AttentionReceipt = {
	responseID: string;
	requestID: string;
	revision: string;
	status: "accepted" | "stale" | "rejected" | "uncertain";
	detail: string;
};
const FRAME_LIMIT = 1024 * 1024;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function privateStat(path: string, kind: "directory" | "socket" | "file") {
	const st = lstatSync(path);
	if (st.uid !== process.getuid?.() || (st.mode & 0o777) !== (kind === "directory" ? 0o700 : 0o600) ||
		!(kind === "directory" ? st.isDirectory() : kind === "socket" ? st.isSocket() : st.isFile())) {
		throw new Error("Unsafe attention path");
	}
	return st;
}

function validAnswer(value: unknown): value is AttentionAnswer {
	if (!value || typeof value !== "object" || Array.isArray(value)) return false;
	const a = value as AttentionAnswer;
	if (typeof a.responseID !== "string" || !UUID.test(a.responseID) ||
		typeof a.id !== "string" || !a.id || a.id.length > 4096 ||
		typeof a.revision !== "string" || !a.revision || a.revision.length > 4096) return false;
	if ([a.text, a.choiceID, a.formValues].filter(v => v !== undefined).length !== 1) return false;
	if (a.text !== undefined) return typeof a.text === "string" && a.text.length <= 65536;
	if (a.choiceID !== undefined) return typeof a.choiceID === "string" && a.choiceID.length <= 4096;
	if (!a.formValues || typeof a.formValues !== "object" || Array.isArray(a.formValues)) return false;
	return Object.entries(a.formValues).length <= 128 && Object.entries(a.formValues).every(([key, v]) =>
		key.length <= 4096 && (typeof v === "string" ? v.length <= 65536 :
			typeof v === "number" ? Number.isFinite(v) :
			Array.isArray(v) && v.length <= 128 && v.every(s => typeof s === "string" && s.length <= 65536)));
}

/** One main factory owns one private endpoint; old hosts still publish unsupported detail. */
export class AttentionBridge {
	private readonly instanceID = randomUUID();
	private readonly token = randomBytes(32).toString("hex");
	private readonly endpoint = `${this.instanceID}.sock`;
	private readonly metadataName = `${this.instanceID}.json`;
	private readonly clients = new Set<Socket>();
	private readonly deliveries = new Map<string, { fingerprint: string; receipt: Promise<AttentionReceipt> }>();
	private deliveryBytes = 0;
	private inFlight = 0;
	private context: StatusContext | undefined;
	private activity: Activity | null = null;
	private activitySession: string | undefined;
	private server: Server | undefined;
	private starting: Promise<void> | undefined;
	private stopped = false;
	private paneID = "";
	private tmuxSocket = "";
	private owned = new Map<string, { dev: number; ino: number }>();

	constructor(private readonly root = `/tmp/delux-attention-${process.getuid?.()}`) {}

	update(ctx: StatusContext | undefined, activity?: Activity | null): Promise<void> | undefined {
		if (this.stopped || ctx?.agent?.kind === "sub") return;
		if (activity !== undefined) {
			this.activity = activity;
			this.activitySession = (ctx ?? this.context)?.sessionManager?.getSessionId?.() ?? "";
		}
		if (!ctx) return;
		this.context = ctx;
		if (!this.server && !this.starting && process.env.TMUX && /^%\d+$/.test(process.env.TMUX_PANE ?? "")) {
			this.starting = this.start().catch(() => {
				// The status adapter must work even when IPC cannot be safely published.
				this.close();
			});
		}
		return this.starting;
	}

	private async start(): Promise<void> {
		const tmux = process.env.TMUX!;
		const match = /^(\/.+),(\d+),\d+$/.exec(tmux);
		if (!match || typeof process.getuid !== "function") throw new Error("No tmux identity");
		this.paneID = process.env.TMUX_PANE!;
		this.tmuxSocket = match[1];
		const path = join(this.root, this.endpoint);
		if (Buffer.byteLength(path) > 100) throw new Error("Socket path is too long");
		try { mkdirSync(this.root, { mode: 0o700 }); } catch (error) {
			if ((error as NodeJS.ErrnoException).code !== "EEXIST") throw error;
		}
		privateStat(this.root, "directory");
		// Capture the server lifetime, not merely its reusable socket filename.
		// Executor promises retain compatibility with older Pi/Node hosts.
		const identity = await new Promise<string>((resolve, reject) => {
			const child = spawn("tmux", ["-u", "-N", "-S", this.tmuxSocket, "display-message", "-p", "-t", this.paneID,
				"#{pid}\t#{start_time}\t#{pane_pid}"], { stdio: ["ignore", "pipe", "ignore"], timeout: 2000 });
			let data = "";
			child.stdout.on("data", chunk => {
				data += chunk.toString();
				if (data.length > 1024) { child.kill(); reject(new Error("Oversize tmux identity")); }
			});
			child.on("error", reject);
			child.on("close", code => code === 0 ? resolve(data.trim()) : reject(new Error("Unavailable tmux identity")));
		});
		const parts = identity.split("\t");
		if (parts.length !== 3 || parts.some(v => !/^[1-9]\d*$/.test(v)) || parts[0] !== match[2]) {
			throw new Error("Changed tmux server");
		}
		if (this.stopped) return;
		privateStat(this.root, "directory");
		const server = createServer(socket => this.connect(socket));
		this.server = server;
		await new Promise<void>((resolve, reject) => {
			server.once("error", reject);
			server.listen(path, () => {
				server.removeListener("error", reject);
				resolve();
			});
		});
		server.on("error", () => this.close());
		const st = lstatSync(path);
		this.owned.set(path, { dev: st.dev, ino: st.ino });
		chmodSync(path, 0o600);
		privateStat(path, "socket");
		server.unref();
		if (this.stopped) { this.close(); return; }
		const metadataPath = join(this.root, this.metadataName);
		const fd = openSync(metadataPath, constants.O_CREAT | constants.O_EXCL | constants.O_WRONLY | constants.O_NOFOLLOW, 0o600);
		try {
			const metadataStat = fstatSync(fd);
			this.owned.set(metadataPath, { dev: metadataStat.dev, ino: metadataStat.ino });
			writeFileSync(fd, JSON.stringify({
				version: 1, instanceID: this.instanceID, pid: process.pid, token: this.token,
				endpoint: this.endpoint, paneID: this.paneID, tmuxSocket: this.tmuxSocket,
				serverPID: Number(parts[0]), serverStarted: Number(parts[1]), panePID: Number(parts[2]),
			}));
		} finally { closeSync(fd); }
		process.once("exit", this.onExit);
	}

	private readonly onExit = () => this.close();

	close(): void {
		this.stopped = true;
		this.context = undefined;
		process.removeListener("exit", this.onExit);
		for (const client of this.clients) client.destroy();
		this.clients.clear();
		this.server?.close();
		this.server = undefined;
		for (const [path, identity] of this.owned) {
			try {
				privateStat(this.root, "directory");
				const st = lstatSync(path);
				if (st.uid === process.getuid?.() && st.dev === identity.dev && st.ino === identity.ino) unlinkSync(path);
			} catch { /* Never remove a replacement or someone else's artifacts. */ }
		}
		this.owned.clear();
	}

	private connect(socket: Socket): void {
		if (this.stopped || this.clients.size >= 16) { socket.destroy(); return; }
		this.clients.add(socket);
		socket.on("error", () => {});
		socket.on("close", () => this.clients.delete(socket));
		// Absolute, not idle, timeout: slow writers cannot keep a connection alive.
		const deadline = setTimeout(() => socket.destroy(), 5000);
		deadline.unref();
		socket.on("close", () => clearTimeout(deadline));
		let size = 0;
		const chunks: Buffer[] = [];
		let handled = false;
		socket.on("data", (chunk: Buffer) => {
			if (handled) { socket.destroy(); return; }
			size += chunk.length;
			if (size > FRAME_LIMIT) { socket.destroy(); return; }
			chunks.push(chunk);
			if (!chunk.includes(10)) return;
			handled = true;
			const bytes = Buffer.concat(chunks);
			if (bytes.indexOf(10) !== bytes.length - 1) { socket.destroy(); return; }
			let request: Record<string, unknown>;
			try { request = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes)); } catch { socket.destroy(); return; }
			if (!request || typeof request !== "object" || Array.isArray(request) || request.version !== 1 ||
				typeof request.token !== "string" || !/^[0-9a-f]{64}$/.test(request.token) ||
				!timingSafeEqual(Buffer.from(request.token), Buffer.from(this.token))) { socket.destroy(); return; }
			void this.dispatch(request).then(result => {
				const data = JSON.stringify(result) + "\n";
				if (Buffer.byteLength(data) > FRAME_LIMIT) socket.destroy();
				else socket.end(data);
			}).catch(() => socket.destroy());
		});
	}

	private async dispatch(request: Record<string, unknown>): Promise<unknown> {
		const ctx = this.context;
		const session = ctx?.sessionManager?.getSessionId?.() ?? "";
		const supported = !!session && typeof ctx?.getAttentionInteractions === "function" &&
			typeof ctx.respondToAttentionInteraction === "function";
		if (request.op === "snapshot") {
			let interactions: unknown[] = [];
			let detail = supported ? "" : "This host does not expose the native attention APIs and current session identity.";
			if (supported) {
				try {
					const records = ctx!.getAttentionInteractions!();
					if (!Array.isArray(records)) throw new Error("Invalid snapshot");
					interactions = records.slice(0, 128);
					if (records.length > 128) detail = "Native interaction limit reached; snapshot is incomplete.";
					// Trim only with an explicit partial-result warning.
					while (interactions.length && Buffer.byteLength(JSON.stringify(interactions)) > FRAME_LIMIT - 16384) {
						interactions.pop();
						detail = "Native interaction byte limit reached; snapshot is incomplete.";
					}
				} catch {
					// Serialization can fail after records were assigned (cycles, BigInt).
					// Keep the authenticated reporter available without leaking an invalid frame.
					interactions = [];
					detail = "Native attention snapshot failed; snapshot is incomplete.";
				}
			}
			return { version: 1, instanceID: this.instanceID, harnessSessionID: session,
				paneID: this.paneID, tmuxSocket: this.tmuxSocket,
				activity: session === this.activitySession ? this.activity : null, interactions, detail };
		}
		if (request.op !== "respond" || !validAnswer(request.answer)) throw new Error("Invalid request");
		const answer = request.answer;
		const receipt = (status: AttentionReceipt["status"], detail: string): AttentionReceipt =>
			({ responseID: answer.responseID, requestID: answer.id, revision: answer.revision, status, detail });
		if (this.stopped || request.instanceID !== this.instanceID || request.harnessSessionID !== session || !session) {
			return { version: 1, ...receipt("stale", "The captured harness session is no longer current.") };
		}
		if (!supported) return { version: 1, ...receipt("rejected", "This host does not support native attention responses.") };
		// Do not evict IDs: doing so could deliver an old uncertain response twice.
		const fingerprint = createHash("sha256")
			.update(JSON.stringify([session, answer.id, answer.revision, answer.text, answer.choiceID, answer.formValues])).digest("hex");
		const previous = this.deliveries.get(answer.responseID);
		if (previous) return { version: 1, ...await (previous.fingerprint === fingerprint ? previous.receipt :
			Promise.resolve(receipt("rejected", "Response ID was already used for another answer."))) };
		if (this.deliveries.size >= 4096 || this.deliveryBytes >= 8 * FRAME_LIMIT || this.inFlight >= 16) {
			return { version: 1, ...receipt("rejected", "Response deduplication or admission capacity reached; answer locally.") };
		}
		this.inFlight++;
		// Store before calling native code, including synchronous re-entrancy.
		const pending = Promise.resolve().then(async () => {
			if (this.stopped || this.context !== ctx || ctx!.sessionManager?.getSessionId?.() !== session) {
				return receipt("stale", "The harness session changed before delivery.");
			}
			try {
				const result = await ctx!.respondToAttentionInteraction!(answer);
				if (!result || result.responseID !== answer.responseID || result.requestID !== answer.id ||
					result.revision !== answer.revision || !["accepted", "stale", "rejected", "uncertain"].includes(result.status) ||
					typeof result.detail !== "string") {
					return receipt("uncertain", "Native delivery returned an invalid receipt; do not retry automatically.");
				}
				const detailBytes = Buffer.from(result.detail.slice(0, 4096), "utf8");
				let detailEnd = Math.min(detailBytes.length, 4096);
				while (detailEnd > 0 && detailEnd < detailBytes.length && (detailBytes[detailEnd] & 0xc0) === 0x80) detailEnd--;
				return receipt(result.status, detailBytes.subarray(0, detailEnd).toString("utf8"));
			} catch { return receipt("uncertain", "Native delivery failed after dispatch; do not retry automatically."); }
		}).then(result => {
			this.deliveryBytes += Buffer.byteLength(JSON.stringify(result));
			return result;
		}).finally(() => { this.inFlight--; });
		this.deliveries.set(answer.responseID, { fingerprint, receipt: pending });
		return { version: 1, ...await pending };
	}
}

export default function deluxAgentStatus(pi: Host) {
	const on = pi.on.bind(pi);
	const attention = new AttentionBridge();

	let running = false;
	// Clearing tmux status is distinct from a verified reporter's idle activity.
	let resting: "idle" | "done" | null = null;
	// Open requests that need the user: approvals, plan reviews, questions.
	const requests = new Set<string>();
	// Blocking prompts shown by the tool or by another extension.
	let prompts = 0;

	/**
	 * Registers a handler for the main agent only. OMP binds the factory again
	 * for every subagent, and a finished subagent must not mark the session done.
	 */
	function onMain(event: string, change: (event: StatusEvent | undefined) => State | null | undefined): void {
		on(event, (payload, ctx) => {
			if (ctx?.agent?.kind === "sub") return;
			const state = change(payload);
			if (event === "session_shutdown") attention.close();
			else attention.update(ctx, state === null ? "idle" : state === "done" ? resting : state);
			// Returned so a shutdown waits for the status to be cleared.
			if (state !== undefined) return report(state);
		});
	}
	const current = (): State => (requests.size > 0 || prompts > 0 ? "waiting" : running ? "working" : "done");

	onMain("session_start", () => {
		running = false;
		resting = "idle";
		requests.clear();
		prompts = 0;
		return null;
	});
	onMain("agent_start", () => {
		running = true;
		return current();
	});
	// Refresh the timestamp during long runs so "working" is not taken for stale.
	onMain("turn_start", () => (running ? current() : undefined));
	// A run can end and the tool still continue on its own (retry, compaction,
	// a queued message). `agent_start` then reports "working" again, and Pi's
	// `agent_settled` confirms the final stop.
	for (const event of ["agent_end", "agent_settled"]) {
		onMain(event, () => {
			running = false;
			resting = "done";
			requests.clear();
			prompts = 0;
			return current();
		});
	}

	// OMP: approvals, plan reviews, and the question tool.
	const pairs: [opened: string, closed: string, key: (event: StatusEvent | undefined) => string | undefined][] = [
		["tool_approval_requested", "tool_approval_resolved", () => "approval"],
		["plan_review_requested", "plan_review_resolved", () => "plan"],
		["tool_call", "tool_result", event => (event?.toolName === "ask" ? `ask:${event.toolCallId}` : undefined)],
	];
	for (const [opened, closed, key] of pairs) {
		onMain(opened, event => {
			const id = key(event);
			if (id === undefined) return undefined;
			requests.add(id);
			return current();
		});
		onMain(closed, event => {
			const id = key(event);
			return id !== undefined && requests.delete(id) ? current() : undefined;
		});
	}

	// Pi: every blocking prompt, including ones other extensions show.
	onMain("ui_prompt_start", () => {
		prompts += 1;
		return current();
	});
	onMain("ui_prompt_end", () => {
		prompts = Math.max(0, prompts - 1);
		return current();
	});

	onMain("session_shutdown", () => null);
}
