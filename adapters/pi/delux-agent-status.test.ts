import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createConnection, createServer } from "node:net";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { randomUUID } from "node:crypto";
import { test, type TestContext } from "node:test";
import deluxAgentStatus, { AttentionBridge } from "./delux-agent-status.ts";

type Metadata = { version: number; instanceID: string; token: string; endpoint: string; paneID: string; tmuxSocket: string };

async function fixture(t: TestContext) {
	// A short path is required by sockaddr_un on macOS. No production directory is touched.
	const root = mkdtempSync("/tmp/da-test-");
	const store = join(root, "ipc");
	mkdirSync(store, { mode: 0o700 });
	const bin = join(root, "bin");
	mkdirSync(bin, { mode: 0o700 });
	const tmuxSocket = join(root, "default");
	const tmux = createServer();
	await new Promise<void>(resolve => tmux.listen(tmuxSocket, resolve));
	const old = { PATH: process.env.PATH, TMUX: process.env.TMUX, TMUX_PANE: process.env.TMUX_PANE };
	// Fixed, private executables simulate only the inventory protocol; data never becomes shell source.
	writeFileSync(join(bin, "tmux"), `#!/bin/sh
case "$*" in
  *display-message*) printf '100\\t12345\\t150\\n' ;;
  *set-option*) printf '%s\\n' "$*" >> '${join(root, "status.log")}' ;;
  *list-panes*) printf '%%1\\t$2\\t100\\t12345\\t12346\\t%s\\t150\\n' "$ATTENTION_TEST_SOCKET" ;;
  *) exit 1 ;;
esac
`, { mode: 0o700 });
	writeFileSync(join(bin, "ps"), `#!/bin/sh\nprintf '${process.pid} 150\\n150 1\\n1 0\\n'\n`, { mode: 0o700 });
	process.env.PATH = `${bin}:${old.PATH}`;
	process.env.TMUX = `${tmuxSocket},100,0`;
	process.env.TMUX_PANE = "%1";
	const bridge = new AttentionBridge(store);
	let session = "session-one";
	let calls = 0;
	let mode = "normal";
	let revision = "revision-one";
	let available = true;
	const ctx = {
		agent: { kind: "main" },
		sessionManager: { getSessionId: () => session },
		getAttentionInteractions: () => available ? [{ id: "request-one", revision, kind: "question", title: "Actual question",
			context: "Native live form", options: [{ id: "yes", label: "Yes" }], updatedAt: 12347, canRespond: true }] : [],
		respondToAttentionInteraction: async (answer: { responseID: string; id: string; revision: string }) => {
			calls++;
			if (mode === "throw") throw new Error("Native failure after admission");
			const status = answer.revision === revision && available ? "accepted" as const : "stale" as const;
			if (status === "accepted") available = false;
			return { responseID: mode === "correlation" ? randomUUID() : answer.responseID,
				requestID: answer.id, revision: answer.revision, status,
				detail: mode === "long-detail" ? "a".repeat(4093) + "\u{1d11e}".repeat(20000) : "Native receipt." };
		},
	};
	t.after(async () => {
		bridge.close();
		await new Promise<void>(resolve => tmux.close(() => resolve()));
		for (const [key, value] of Object.entries(old)) {
			if (value === undefined) delete process.env[key]; else process.env[key] = value;
		}
		rmSync(root, { recursive: true, force: true });
	});
	return { root, store, bridge, ctx, tmuxSocket, calls: () => calls,
		session: (value: string) => { session = value; }, mode: (value: string) => { mode = value; },
		revision: (value: string) => { revision = value; } };
}

function metadata(store: string): Metadata {
	const names = readdirSync(store).filter(name => name.endsWith(".json"));
	assert.equal(names.length, 1, "Ready fixture publishes exactly one endpoint");
	return JSON.parse(readFileSync(join(store, names[0]), "utf8"));
}

function exchange(store: string, meta: Metadata, value: unknown): Promise<any> {
	return new Promise((resolve, reject) => {
		const socket = createConnection(join(store, meta.endpoint));
		let data = "";
		socket.setTimeout(6000, () => socket.destroy(new Error("Fixture IPC timed out")));
		socket.on("error", reject);
		socket.on("connect", () => socket.write(typeof value === "string" ? value : JSON.stringify(value) + "\n"));
		socket.on("data", chunk => { data += chunk.toString(); });
		socket.on("end", () => {
			if (!data) resolve(null);
			else { try { resolve(JSON.parse(data)); } catch (error) { reject(error); } }
		});
	});
}

function response(meta: Metadata, changes: Record<string, unknown> = {}) {
	return { version: 1, op: "respond", token: meta.token, instanceID: meta.instanceID,
		harnessSessionID: "session-one", answer: { responseID: randomUUID(), id: "request-one", revision: "revision-one", choiceID: "yes" },
		...changes };
}

function helper(store: string, tmuxSocket: string, operation: string, input?: unknown): Promise<any> {
	const source = "import sys,json; sys.path.insert(0,sys.argv[1]); import attention; " +
		"result = attention.snapshot(sys.argv[2]) if sys.argv[3] == 'snapshot' else attention.respond(json.load(sys.stdin), sys.argv[2]); " +
		"print(json.dumps(result))";
	return new Promise((resolveResult, reject) => {
		const child = spawn("python3", ["-c", source, fileURLToPath(new URL("..", import.meta.url)), store, operation], {
			env: { ...process.env, ATTENTION_TEST_SOCKET: tmuxSocket }, stdio: ["pipe", "pipe", "pipe"], timeout: 10000,
		});
		let stdout = "";
		let stderr = "";
		child.stdout.on("data", data => { stdout += data; });
		child.stderr.on("data", data => { stderr += data; });
		child.on("error", reject);
		child.on("close", code => {
			if (code !== 0) reject(new Error(`Helper exited ${code}: ${stderr}`));
			else { try { resolveResult(JSON.parse(stdout)); } catch (error) { reject(error); } }
		});
		child.stdin.end(input === undefined ? "" : JSON.stringify(input));
	});
}

test("private endpoint snapshots native records, authenticates, and cleans only owned artifacts", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	assert.equal(lstatSync(f.store).mode & 0o777, 0o700);
	assert.equal(lstatSync(join(f.store, meta.instanceID + ".json")).mode & 0o777, 0o600);
	assert.equal(lstatSync(join(f.store, meta.endpoint)).mode & 0o777, 0o600);
	const result = await exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token });
	assert.equal(result.harnessSessionID, "session-one");
	assert.equal(result.interactions[0].title, "Actual question");
	assert.ok(!JSON.stringify(result).includes(meta.token));
	for (const token of ["x".repeat(64), "é".repeat(64), "", null]) {
		assert.equal(await exchange(f.store, meta, { version: 1, op: "snapshot", token }), null);
	}
	assert.equal(await exchange(f.store, meta, "{bad}\n"), null);
	assert.equal(await exchange(f.store, meta, JSON.stringify({ version: 1, op: "snapshot", token: meta.token }) + "\n{}\n"), null);
	writeFileSync(join(f.store, "foreign.txt"), "preserve");
	f.bridge.close();
	assert.deepEqual(readdirSync(f.store), ["foreign.txt"]);
});

test("unsupported hosts publish honest detail and never accept responses", async t => {
	const f = await fixture(t);
	await f.bridge.update({ sessionManager: f.ctx.sessionManager });
	const meta = await metadata(f.store);
	const result = await exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token });
	assert.deepEqual(result.interactions, []);
	assert.equal(result.activity, null);
	assert.match(result.detail, /does not expose/);
	assert.equal((await exchange(f.store, meta, response(meta))).status, "rejected");
	assert.equal(f.calls(), 0);
});

test("main lifecycle drives activity independently of empty interactions and tmux clearing", async t => {
	const f = await fixture(t);
	const update = AttentionBridge.prototype.update;
	const close = AttentionBridge.prototype.close;
	// Route the real factory's bridge into the fixture's private directory.
	AttentionBridge.prototype.update = function (...args: Parameters<typeof update>) {
		return update.apply(f.bridge, args);
	};
	AttentionBridge.prototype.close = () => close.call(f.bridge);
	try {
		type Handler = Parameters<Parameters<typeof deluxAgentStatus>[0]["on"]>[1];
		const handlers = new Map<string, Handler>();
		deluxAgentStatus({ on: (event, handler) => { handlers.set(event, handler); } });
		const ctx = { agent: { kind: "main" }, sessionManager: f.ctx.sessionManager };
		const emit = async (event: string, payload?: Parameters<Handler>[0], context = ctx) => {
			await handlers.get(event)!(payload, context);
			await update.call(f.bridge, ctx);
		};
		await emit("turn_start");
		const meta = metadata(f.store);
		const activity = async (expected: string | null) => {
			const snapshot = await exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token });
			assert.equal(snapshot.activity, expected);
			assert.deepEqual(snapshot.interactions, []);
			assert.match(snapshot.detail, /does not expose/);
		};
		await activity(null);
		await emit("session_start");
		await activity("idle");
		assert.match(readFileSync(join(f.root, "status.log"), "utf8"), /^set-option -p -u -t %1 @agent_status\n$/);
		await emit("ui_prompt_start");
		await activity("waiting");
		await emit("ui_prompt_end");
		await activity("idle");
		await emit("agent_start");
		await activity("working");
		await emit("turn_start");
		await activity("working");
		await emit("tool_call", { toolName: "ask", toolCallId: "question" });
		await activity("waiting");
		for (const event of ["session_start", "agent_start", "agent_end", "agent_settled", "ui_prompt_end", "session_shutdown"]) {
			await emit(event, undefined, { ...ctx, agent: { kind: "sub" } });
			await activity("waiting");
		}
		await emit("tool_result", { toolName: "ask", toolCallId: "question" });
		await activity("working");
		for (const [opened, resolved] of [["tool_approval_requested", "tool_approval_resolved"],
			["plan_review_requested", "plan_review_resolved"], ["ui_prompt_start", "ui_prompt_end"]]) {
			await emit(opened);
			await activity("waiting");
			await emit(resolved);
			await activity("working");
		}
		await emit("agent_end");
		await activity("done");
		await emit("agent_start");
		await activity("working");
		await emit("agent_settled");
		await activity("done");
		await emit("session_start");
		await activity("idle");
		await emit("session_shutdown");
		assert.deepEqual(readdirSync(f.store), []);
	} finally {
		AttentionBridge.prototype.update = update;
		AttentionBridge.prototype.close = close;
	}
});

test("context refresh and subagent updates do not infer activity from native records", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx, "working");
	const meta = metadata(f.store);
	assert.equal((await exchange(f.store, meta, response(meta))).status, "accepted");
	await f.bridge.update(f.ctx);
	await f.bridge.update({ ...f.ctx, agent: { kind: "sub" } }, "done");
	const snapshot = await exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token });
	assert.equal(snapshot.activity, "working");
	assert.deepEqual(snapshot.interactions, []);
	assert.equal(snapshot.detail, "");
});

test("activity requires lifecycle evidence for the current harness session", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = metadata(f.store);
	const snapshot = () => exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token });
	assert.equal((await snapshot()).activity, null);
	await f.bridge.update(f.ctx, "idle");
	assert.equal((await snapshot()).activity, "idle");
	f.session("session-two");
	assert.equal((await snapshot()).activity, null);
	await f.bridge.update(f.ctx);
	assert.equal((await snapshot()).activity, null);
	await f.bridge.update(f.ctx, "working");
	assert.equal((await snapshot()).activity, "working");
});

test("unserializable native snapshots preserve authenticated reporter coverage with partial detail", async t => {
	const f = await fixture(t);
	const cycle: unknown[] = [];
	cycle.push(cycle);
	for (const record of [cycle, { value: 1n }]) {
		await f.bridge.update({ ...f.ctx, getAttentionInteractions: () => [record] }, "working");
		const meta = metadata(f.store);
		const snapshot = await exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token });
		assert.equal(snapshot.activity, "working");
		assert.deepEqual(snapshot.interactions, []);
		assert.match(snapshot.detail, /failed; snapshot is incomplete/);
		const result = await helper(f.store, f.tmuxSocket, "snapshot");
		assert.equal(result.reporters.length, 1);
		assert.equal(result.reporters[0].activity, "working");
		assert.deepEqual(result.interactions, []);
		assert.match(result.detail, /incomplete/);
	}
});

test("captured process and harness identities cannot retarget a response", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	assert.equal((await exchange(f.store, meta, response(meta, { instanceID: randomUUID() }))).status, "stale");
	const request = response(meta);
	f.session("session-two");
	assert.equal((await exchange(f.store, meta, request)).status, "stale");
	assert.equal(f.calls(), 0);
	assert.equal((await exchange(f.store, meta, { version: 1, op: "snapshot", token: meta.token })).harnessSessionID, "session-two");
});

test("concurrent duplicates admit once, replay the receipt, and reject changed payloads", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	const request = response(meta);
	const [first, second] = await Promise.all([exchange(f.store, meta, request), exchange(f.store, meta, request)]);
	assert.equal(first.status, "accepted");
	assert.deepEqual(first, second);
	assert.equal(f.calls(), 1);
	assert.deepEqual(await exchange(f.store, meta, request), first);
	const changed = { ...request, answer: { ...request.answer, choiceID: "no" } };
	assert.equal((await exchange(f.store, meta, changed)).status, "rejected");
	assert.equal(f.calls(), 1);
});

test("stale revisions and invalid answer shapes are never fabricated as acceptance", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	f.revision("revision-two");
	assert.equal((await exchange(f.store, meta, response(meta))).status, "stale");
	const request = response(meta);
	assert.equal(await exchange(f.store, meta, { ...request, answer: { ...request.answer, text: "two answers" } }), null);
	assert.equal(f.calls(), 1);
});

test("native exception or uncorrelated receipt remains uncertain and is never automatically retried", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	for (const mode of ["throw", "correlation"]) {
		f.mode(mode);
		const request = response(meta);
		const before = f.calls();
		const first = await exchange(f.store, meta, request);
		assert.equal(first.status, "uncertain");
		assert.deepEqual(await exchange(f.store, meta, request), first);
		assert.equal(f.calls(), before + 1);
	}
});

test("native receipts retain acceptance and deduplication with bounded whole UTF-8 detail", async t => {
	const f = await fixture(t);
	f.mode("long-detail");
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	const request = response(meta);
	const first = await exchange(f.store, meta, request);
	assert.equal(first.status, "accepted");
	assert.equal(first.detail, "a".repeat(4093));
	assert.ok(Buffer.byteLength(first.detail, "utf8") <= 4096);
	assert.deepEqual(await exchange(f.store, meta, request), first);
	assert.equal(f.calls(), 1);
});

test("unsafe or symlinked directories are never repaired or published into", async t => {
	const f = await fixture(t);
	chmodSync(f.store, 0o755);
	await f.bridge.update(f.ctx);
	assert.deepEqual(readdirSync(f.store), []);
	assert.equal(lstatSync(f.store).mode & 0o777, 0o755);
	chmodSync(f.store, 0o700);
	const alias = join(f.root, "alias");
	symlinkSync(f.store, alias);
	const bridge = new AttentionBridge(alias);
	t.after(() => bridge.close());
	await bridge.update(f.ctx);
	assert.deepEqual(readdirSync(f.store), []);
});

test("subagents never publish endpoints", async t => {
	const f = await fixture(t);
	await f.bridge.update({ ...f.ctx, agent: { kind: "sub" } });
	assert.deepEqual(readdirSync(f.store), []);
});

test("Python helper and real extension IPC snapshot/respond preserve native admission and duplicate receipts", async t => {
	const f = await fixture(t);
	await f.bridge.update(f.ctx);
	const meta = await metadata(f.store);
	const snapshot = await helper(f.store, f.tmuxSocket, "snapshot");
	assert.equal(snapshot.detail, "");
	assert.equal(snapshot.interactions.length, 1);
	assert.deepEqual(snapshot.reporters, [{ instanceID: meta.instanceID, paneID: "%1", sessionID: "$2",
		serverPID: 100, serverStarted: 12345, sessionCreated: 12346, activity: null }]);
	const interaction = snapshot.interactions[0];
	assert.equal(interaction.instanceID, meta.instanceID);
	assert.equal(interaction.sessionID, "$2");
	assert.ok(!JSON.stringify(snapshot).includes(meta.token));
	const request = { responseID: randomUUID(), interaction, choiceID: "yes" };
	const first = await helper(f.store, f.tmuxSocket, "respond", request);
	assert.equal(first.status, "accepted");
	assert.equal(first.responseID, request.responseID);
	assert.deepEqual(await helper(f.store, f.tmuxSocket, "respond", request), first);
	assert.equal(f.calls(), 1);
	const stale = { ...request, responseID: randomUUID(), interaction: { ...interaction, serverStarted: 999 } };
	assert.equal((await helper(f.store, f.tmuxSocket, "respond", stale)).status, "stale");
	assert.equal(f.calls(), 1);
});
