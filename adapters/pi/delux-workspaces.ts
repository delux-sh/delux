// delux-workspaces adapter. Installed by Delux; reinstalling replaces this file.
// Optional, main-agent-only recorder. The shared Python helper checks the remote
// enabled marker, validates persisted identity, and durably captures all tmux
// windows/panes under the same lock as Delux. No running Delux process is needed.
import { spawn } from "node:child_process";
import { isAbsolute } from "node:path";

// The explicit installer embeds adapters/workspaces.py as a JSON string here.
const WORKER_SOURCE = "__DELUX_WORKSPACES_PYTHON__";
const MAX_TEXT = 4096;

interface SessionManager {
	getSessionId?(): string | undefined;
	getSessionFile?(): string | undefined;
	getCwd?(): string;
	isSessionConfirmedOnDisk?(): boolean;
	isSessionOnDisk?(): boolean;
}
interface Context {
	agent?: { kind?: string };
	cwd?: string;
	sessionManager?: SessionManager;
}
interface Result {
	recorded: boolean;
	detail: string;
}
interface Host {
	on(event: string, handler: (event: unknown, ctx: Context | undefined) => Promise<Result>): void;
}
interface Omp {
	session_id: string;
	session_file: string;
	profile: string;
	cwd: string;
}
interface Request {
	action: "record";
	pane_id: string;
	tmux: string;
	process_pid: number;
	omp: Omp | null;
}
interface Options {
	workerSource?: string;
	python?: string;
	environment?: NodeJS.ProcessEnv;
	argv?: readonly string[];
	timeoutMs?: number;
	outputLimit?: number;
}

function notRecorded(detail: string): Result {
	return { recorded: false, detail };
}

function text(value: unknown): value is string {
	return typeof value === "string" && value.length > 0 && value.length <= MAX_TEXT && !/[\x00-\x1f\x7f]/.test(value);
}

function profile(argv: readonly string[], environment: NodeJS.ProcessEnv): string {
	let selected: string | undefined;
	for (let i = 1; i < argv.length && argv[i] !== "--"; i++) {
		if (argv[i] === "--profile") {
			if (!argv[i + 1] || argv[i + 1].startsWith("--")) throw new Error("Missing OMP profile.");
			selected = argv[++i];
		} else if (argv[i].startsWith("--profile=")) {
			selected = argv[i].slice("--profile=".length);
		}
	}
	selected = (selected ?? environment.OMP_PROFILE ?? environment.PI_PROFILE ?? "").trim();
	if (selected === "" || selected === "default") return "";
	if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(selected) || selected.endsWith(".") ||
		/^(con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\.|$)/.test(selected)) {
		throw new Error("Invalid OMP profile.");
	}
	return selected;
}

function identity(ctx: Context, argv: readonly string[], environment: NodeJS.ProcessEnv): Omp | null {
	const manager = ctx.sessionManager;
	if (!manager?.getSessionId || !manager.getSessionFile) return null;
	// Do not force persistence. Even a real session file path may only have been
	// allocated; the helper verifies its actual JSONL header before recording it.
	if (manager.isSessionConfirmedOnDisk?.() === false || manager.isSessionOnDisk?.() === false) return null;
	const sessionId = manager.getSessionId();
	const sessionFile = manager.getSessionFile();
	if (!sessionId || !sessionFile) return null;
	const cwd = manager.getCwd?.() ?? ctx.cwd;
	if (!text(sessionId) || !text(sessionFile) || !isAbsolute(sessionFile) || !text(cwd) || !isAbsolute(cwd)) {
		throw new Error("OMP session identity or working directory is invalid.");
	}
	return { session_id: sessionId, session_file: sessionFile, profile: profile(argv, environment), cwd };
}

function capture(request: Request, environment: NodeJS.ProcessEnv, options: Options): Promise<Result> {
	const source = options.workerSource ?? WORKER_SOURCE;
	if (source.startsWith("__DELUX_")) {
		return Promise.resolve(notRecorded("Workspace recorder has not been installed with its helper."));
	}
	const { promise, resolve } = Promise.withResolvers<Result>();
	let finished = false;
	let stdout = "";
	let stderr = "";
	let bytes = 0;
	let timer: NodeJS.Timeout | undefined;
	const finish = (result: Result) => {
		if (finished) return;
		finished = true;
		clearTimeout(timer);
		resolve(result);
	};
	try {
		// A separate process group lets a deadline stop tmux grandchildren too.
		// JSON goes through stdin, never a shell or the process command line.
		const child = spawn(options.python ?? "python3", ["-c", source], {
			env: environment,
			stdio: ["pipe", "pipe", "pipe"],
			detached: true,
		});
		const stop = (detail: string) => {
			if (finished) return;
			try {
				if (child.pid) process.kill(-child.pid, "SIGKILL");
			} catch {
				child.kill("SIGKILL");
			}
			child.stdin.destroy();
			child.stdout.destroy();
			child.stderr.destroy();
			finish(notRecorded(detail));
		};
		timer = setTimeout(() => stop("Workspace recorder timed out."), options.timeoutMs ?? 8000);
		const receive = (chunk: Buffer, error: boolean) => {
			if (finished) return;
			bytes += chunk.length;
			if (bytes > (options.outputLimit ?? 65536)) {
				stop("Workspace recorder output exceeded its limit.");
				return;
			}
			if (error) stderr += chunk.toString("utf8");
			else stdout += chunk.toString("utf8");
		};
		child.stdout.on("data", chunk => receive(chunk, false));
		child.stderr.on("data", chunk => receive(chunk, true));
		child.on("error", () => finish(notRecorded("Workspace recorder could not start Python 3.")));
		child.stdin.on("error", () => stop("Workspace recorder could not receive session metadata."));
		child.on("close", (code, signal) => {
			if (finished) return;
			if (code !== 0 || signal) {
				const detail = stderr.trim().replace(/[\x00-\x1f\x7f]/g, " ").slice(0, 512);
				finish(notRecorded(`Workspace recorder failed${detail ? `: ${detail}` : "."}`));
				return;
			}
			try {
				const reply: unknown = JSON.parse(stdout);
				if (!reply || typeof reply !== "object" || !("recorded" in reply) || typeof reply.recorded !== "boolean" ||
					!("detail" in reply) || typeof reply.detail !== "string") throw new Error("Invalid reply");
				finish({ recorded: reply.recorded, detail: reply.detail });
			} catch {
				finish(notRecorded("Workspace recorder returned an invalid response."));
			}
		});
		child.stdin.end(JSON.stringify(request));
	} catch {
		finish(notRecorded("Workspace recorder could not start Python 3."));
	}
	return promise;
}

/** Injectable process configuration keeps behavior tests isolated from user state. */
export function installWorkspaceRecorder(host: Host, options: Options = {}): void {
	let pending: Promise<Result> = Promise.resolve(notRecorded("No workspace capture requested."));
	const handler = (_event: unknown, ctx: Context | undefined): Promise<Result> => {
		const environment = { ...(options.environment ?? process.env) };
		if (ctx?.agent?.kind !== "main" || !environment.TMUX || !environment.TMUX_PANE) {
			return Promise.resolve(notRecorded("Not a main OMP session inside tmux."));
		}
		if (!/^%\d+$/.test(environment.TMUX_PANE) || !text(environment.TMUX)) {
			return Promise.resolve(notRecorded("Invalid tmux runtime identity."));
		}
		let request: Request;
		try {
			// Read the manager before awaiting anything: a subsequent switch can
			// mutate the same manager while an earlier capture is still running.
			request = {
				action: "record", pane_id: environment.TMUX_PANE, tmux: environment.TMUX,
				process_pid: process.pid,
				omp: identity(ctx, options.argv ?? process.argv, environment),
			};
		} catch (error) {
			return Promise.resolve(notRecorded(error instanceof Error ? error.message : "Unable to read OMP session identity."));
		}
		// Capture errors are explicit false results, not success or unhandled
		// rejections. The next real lifecycle event may attempt a fresh capture.
		pending = pending.then(() => capture(request, environment, options));
		return pending;
	};
	for (const event of ["session_start", "session_switch", "session_branch", "turn_end", "agent_end", "session_shutdown"]) {
		host.on(event, handler);
	}
}

export default function deluxWorkspaces(host: Host): void {
	// Explicit --extension and profile discovery can load different copies.
	// Register once per OMP process, not once per module path.
	const key = Symbol.for("delux.workspaceRecorder");
	const registered = globalThis as typeof globalThis & { [key: symbol]: boolean | undefined };
	if (registered[key]) return;
	registered[key] = true;
	installWorkspaceRecorder(host);
}
