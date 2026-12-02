import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { test, type TestContext } from "node:test";
import { installWorkspaceRecorder } from "./delux-workspaces.ts";

interface Result {
	recorded: boolean;
	detail: string;
}
interface Context {
	agent?: { kind?: string };
	cwd?: string;
	sessionManager?: {
		getSessionId?(): string | undefined;
		getSessionFile?(): string | undefined;
		getCwd?(): string;
		isSessionConfirmedOnDisk?(): boolean;
		isSessionOnDisk?(): boolean;
	};
}
interface Request {
	action: string;
	pane_id: string;
	tmux: string;
	process_pid: number;
	omp: { session_id: string; session_file: string; profile: string; cwd: string } | null;
}
class FakeHost {
	private handlers = new Map<string, (event: unknown, ctx: Context | undefined) => Promise<Result>>();
	on(event: string, handler: (event: unknown, ctx: Context | undefined) => Promise<Result>) {
		this.handlers.set(event, handler);
	}
	emit(event: string, ctx?: Context) {
		const handler = this.handlers.get(event);
		assert.ok(handler, `No handler for emitted lifecycle event ${event}`);
		return handler({ type: event }, ctx);
	}
}

// A real isolated child exercises pipes, exit status, deadlines and ordering.
// It never invokes tmux or touches the production workspace store.
const CHILD = `
import fcntl, json, os, sys, time
request = json.load(sys.stdin)
with open(os.environ['FIXTURE_LOCK'], 'a') as lock:
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print('Concurrent recorder children', file=sys.stderr)
        sys.exit(21)
    with open(os.environ['FIXTURE_LOG'], 'a') as log:
        log.write(json.dumps(request) + '\\n')
    mode = os.environ.get('FIXTURE_MODE', '')
    if mode == 'slow':
        time.sleep(0.05)
    if mode == 'failure':
        print('deliberate fixture failure', file=sys.stderr)
        sys.exit(9)
    if mode == 'timeout':
        time.sleep(60)
    if mode == 'overflow':
        print('x' * 131072)
    elif mode == 'invalid':
        print(json.dumps({'recorded': 'yes', 'detail': 'not a receipt'}))
    elif mode == 'empty':
        pass
    elif mode == 'disabled':
        print(json.dumps({'recorded': False, 'detail': 'Workspace recording is disabled.'}))
    else:
        print(json.dumps({'recorded': True, 'detail': 'Workspace captured.'}))
`;

async function fixture(t: TestContext) {
	const directory = await realpath(await mkdtemp(join(tmpdir(), "delux-recorder-test-")));
	t.after(() => rm(directory, { recursive: true, force: true }));
	const environment: NodeJS.ProcessEnv = {
		...process.env,
		HOME: directory,
		XDG_STATE_HOME: join(directory, "state"),
		TMUX: `${directory}/tmux.sock,321,0`,
		TMUX_PANE: "%7",
		OMP_PROFILE: "",
		PI_PROFILE: "",
		PI_CONFIG_DIR: ".omp",
		FIXTURE_LOG: join(directory, "requests.jsonl"),
		FIXTURE_LOCK: join(directory, "child.lock"),
		FIXTURE_MODE: "",
	};
	delete environment.PI_CODING_AGENT_DIR;
	const current = {
		id: "session-one",
		file: join(directory, "session-one.jsonl") as string | undefined,
		cwd: join(directory, "project"),
	};
	const context: Context = {
		agent: { kind: "main" },
		cwd: directory,
		sessionManager: {
			getSessionId: () => current.id,
			getSessionFile: () => current.file,
			getCwd: () => current.cwd,
		},
	};
	const host = new FakeHost();
	const options = { environment, argv: ["omp"], workerSource: CHILD, timeoutMs: 3000 };
	async function requests(): Promise<Request[]> {
		try {
			return (await readFile(environment.FIXTURE_LOG!, "utf8")).trim().split("\n").filter(Boolean).map(line => JSON.parse(line));
		} catch (error) {
			if ((error as NodeJS.ErrnoException).code === "ENOENT") return [];
			throw error;
		}
	}
	return { directory, environment, current, context, host, options, requests };
}

test("manual main sessions capture exact identity and reconcile switched, branched and moved files", async t => {
	const f = await fixture(t);
	f.options.argv = ["omp", "--profile=work"];
	installWorkspaceRecorder(f.host, f.options);
	for (const event of ["session_start", "session_switch", "session_branch", "turn_end", "agent_end", "session_shutdown"]) {
		f.current.id = `identity-${event}`;
		f.current.file = join(f.directory, `path with spaces; $literal '${event}.jsonl`);
		f.current.cwd = join(f.directory, `project-${event}`);
		assert.equal((await f.host.emit(event, f.context)).recorded, true);
		const actual = (await f.requests()).at(-1)!;
		assert.deepEqual(actual, {
			action: "record", pane_id: "%7", tmux: f.environment.TMUX,
			process_pid: process.pid,
			omp: { session_id: f.current.id, session_file: f.current.file, profile: "work", cwd: f.current.cwd },
		});
	}
	const sameId = f.current.id;
	f.current.file = join(f.directory, "moved", "conversation.jsonl");
	f.current.cwd = join(f.directory, "moved");
	await f.host.emit("turn_end", f.context);
	assert.deepEqual((await f.requests()).at(-1)!.omp, {
		session_id: sameId, session_file: f.current.file, profile: "work", cwd: f.current.cwd,
	});
});

test("subagents, unknown agent roles and sessions outside tmux do not launch a recorder", async t => {
	const f = await fixture(t);
	installWorkspaceRecorder(f.host, f.options);
	for (const agent of [{ kind: "sub" }, { kind: "other" }, undefined]) {
		assert.equal((await f.host.emit("agent_end", { ...f.context, agent })).recorded, false);
	}
	assert.equal((await f.host.emit("session_start")).recorded, false);
	delete f.environment.TMUX;
	assert.equal((await f.host.emit("turn_end", f.context)).recorded, false);
	f.environment.TMUX = "socket,321,0";
	delete f.environment.TMUX_PANE;
	assert.equal((await f.host.emit("turn_end", f.context)).recorded, false);
	f.environment.TMUX_PANE = "%7; touch unsafe";
	assert.equal((await f.host.emit("turn_end", f.context)).recorded, false);
	assert.deepEqual(await f.requests(), []);
});

test("unpersisted conversations capture structure without claiming an exact recoverable identity", async t => {
	const f = await fixture(t);
	let persisted = false;
	f.context.sessionManager!.isSessionConfirmedOnDisk = () => persisted;
	installWorkspaceRecorder(f.host, f.options);
	await f.host.emit("session_start", f.context);
	assert.equal((await f.requests()).at(-1)!.omp, null);
	persisted = true;
	await f.host.emit("turn_end", f.context);
	assert.equal((await f.requests()).at(-1)!.omp!.session_id, f.current.id);
	f.context.sessionManager!.isSessionOnDisk = () => false;
	await f.host.emit("session_switch", f.context);
	assert.equal((await f.requests()).at(-1)!.omp, null);
	delete f.context.sessionManager!.isSessionOnDisk;
	delete f.context.sessionManager!.isSessionConfirmedOnDisk;
	f.current.file = undefined;
	await f.host.emit("agent_end", f.context);
	assert.equal((await f.requests()).at(-1)!.omp, null);
	f.current.file = join(f.directory, "persisted-later.jsonl");
	await f.host.emit("turn_end", f.context);
	assert.equal((await f.requests()).at(-1)!.omp!.session_file, f.current.file);
	delete f.context.sessionManager;
	await f.host.emit("session_branch", f.context);
	assert.equal((await f.requests()).at(-1)!.omp, null);
});

test("queued lifecycle events freeze identity and environment before a session switch", async t => {
	const f = await fixture(t);
	f.environment.FIXTURE_MODE = "slow";
	installWorkspaceRecorder(f.host, f.options);
	const first = f.host.emit("session_start", f.context);
	f.current.id = "session-two";
	f.current.file = join(f.directory, "two.jsonl");
	f.environment.TMUX_PANE = "%8";
	const second = f.host.emit("session_switch", f.context);
	f.current.id = "session-three";
	const third = f.host.emit("session_branch", f.context);
	assert.deepEqual((await Promise.all([first, second, third])).map(result => result.recorded), [true, true, true]);
	assert.deepEqual((await f.requests()).map(request => [request.pane_id, request.omp!.session_id]), [
		["%7", "session-one"], ["%8", "session-two"], ["%8", "session-three"],
	]);
});

test("profile precedence and runtime cwd are preserved without inspecting conversation history", async t => {
	const f = await fixture(t);
	f.environment.PI_PROFILE = "inherited";
	delete f.environment.OMP_PROFILE;
	installWorkspaceRecorder(f.host, f.options);
	await f.host.emit("session_start", f.context);
	assert.equal((await f.requests()).at(-1)!.omp!.profile, "inherited");
	f.environment.OMP_PROFILE = "chosen";
	await f.host.emit("turn_end", f.context);
	assert.equal((await f.requests()).at(-1)!.omp!.profile, "chosen");
	f.options.argv.push("--profile", "cli", "--", "--profile=ignored");
	await f.host.emit("turn_end", f.context);
	assert.equal((await f.requests()).at(-1)!.omp!.profile, "cli");
	f.options.argv = ["omp", "--profile=default"];
	delete f.context.sessionManager!.getCwd;
	await f.host.emit("turn_end", f.context);
	assert.deepEqual((await f.requests()).at(-1)!.omp, {
		session_id: f.current.id, session_file: f.current.file, profile: "", cwd: f.context.cwd,
	});
});

test("invalid profiles, relative paths and failed context getters never advertise recovery", async t => {
	const f = await fixture(t);
	installWorkspaceRecorder(f.host, f.options);
	for (const profile of ["../escape", "UPPERCASE", "bad.", "nul", "con.txt"]) {
		f.options.argv = ["omp", `--profile=${profile}`];
		const result = await f.host.emit("session_start", f.context);
		assert.equal(result.recorded, false);
		assert.match(result.detail, /profile/);
	}
	f.options.argv = ["omp", "--profile"];
	assert.equal((await f.host.emit("turn_end", f.context)).recorded, false);
	f.options.argv = ["omp"];
	f.current.cwd = "relative/project";
	assert.equal((await f.host.emit("turn_end", f.context)).recorded, false);
	f.current.cwd = f.directory;
	f.current.file = "relative.jsonl";
	assert.equal((await f.host.emit("turn_end", f.context)).recorded, false);
	f.current.file = join(f.directory, "valid.jsonl");
	f.context.sessionManager!.getSessionId = () => { throw new Error("session unavailable"); };
	assert.match((await f.host.emit("turn_end", f.context)).detail, /session unavailable/);
	assert.deepEqual(await f.requests(), []);
});

test("a disabled helper reply stays disabled and failures do not poison later lifecycle events", async t => {
	const f = await fixture(t);
	installWorkspaceRecorder(f.host, f.options);
	for (const mode of ["disabled", "failure", "invalid", "empty"]) {
		f.environment.FIXTURE_MODE = mode;
		const result = await f.host.emit("turn_end", f.context);
		assert.equal(result.recorded, false);
		if (mode === "failure") assert.match(result.detail, /deliberate fixture failure/);
	}
	f.environment.FIXTURE_MODE = "";
	assert.equal((await f.host.emit("agent_end", f.context)).recorded, true);
});

test("missing Python, output overflow and hung children produce bounded false results", async t => {
	const f = await fixture(t);
	installWorkspaceRecorder(f.host, { ...f.options, python: join(f.directory, "missing-python") });
	assert.match((await f.host.emit("session_start", f.context)).detail, /could not start Python/);
	installWorkspaceRecorder(f.host, { ...f.options, outputLimit: 128 });
	f.environment.FIXTURE_MODE = "overflow";
	assert.match((await f.host.emit("turn_end", f.context)).detail, /exceeded its limit/);
	installWorkspaceRecorder(f.host, { ...f.options, timeoutMs: 100 });
	f.environment.FIXTURE_MODE = "timeout";
	const timedOut = await f.host.emit("turn_end", f.context);
	assert.equal(timedOut.recorded, false);
	assert.match(timedOut.detail, /timed out/);
});

test("the actual helper leaves absent and disabled workspace stores untouched", async t => {
	const f = await fixture(t);
	const helper = fileURLToPath(new URL("../workspaces.py", import.meta.url));
	installWorkspaceRecorder(f.host, {
		...f.options,
		workerSource: `import runpy\nrunpy.run_path(${JSON.stringify(helper)}, run_name='__main__')\n`,
	});
	const absent = await f.host.emit("session_start", f.context);
	assert.equal(absent.recorded, false);
	assert.match(absent.detail, /disabled/i);
	assert.deepEqual(await readdir(f.directory), []);
	const root = join(f.environment.XDG_STATE_HOME!, "delux", "workspaces");
	await mkdir(root, { recursive: true, mode: 0o700 });
	await writeFile(join(root, "enabled"), "0\n", { mode: 0o600 });
	for (const event of ["session_start", "session_switch", "turn_end", "agent_end"]) {
		const result = await f.host.emit(event, f.context);
		assert.equal(result.recorded, false);
		assert.match(result.detail, /disabled/i);
	}
	assert.deepEqual(await readdir(root), ["enabled"]);
	assert.equal(await readFile(join(root, "enabled"), "utf8"), "0\n");
	assert.deepEqual(await f.requests(), []);
});
