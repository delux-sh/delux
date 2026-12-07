#!/usr/bin/env python3
"""Verify F6, F4 companion input ownership, resizing, and real session preservation."""

import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import shutil
import signal
import tempfile


spec = importlib.util.spec_from_file_location("group_journey", Path(__file__).with_name("smoke-groups.py"))
groups = importlib.util.module_from_spec(spec)
spec.loader.exec_module(groups)
require = groups.require


class Journey(groups.Journey):
    def seed(self):
        self.sockets = self.sockets[:1]
        self.record("version", output=self.run(self.binary, "--version").stdout.strip())
        self.run(self.tmux, "-S", self.sockets[0], "-f", self.config,
                 "new-session", "-d", "-s", "copy-smoke", "-x", "120", "-y", "40", "/bin/sh")
        self.original = self.identities()
        self.identity = self.session_identity()
        inventory = json.loads(self.run(self.binary, "list", "--local", "--json").stdout)
        require(len(inventory["computers"]) == 1, "unexpected computer in local inventory")
        require([item["name"] for item in inventory["computers"][0]["sessions"]] == ["copy-smoke"],
                "unexpected local sessions")
        self.record("local-inventory", inventory=inventory, identity=self.identity)

    def session_identity(self):
        return self.control(self.sockets[0], "display-message", "-p", "-t", "copy-smoke:0.0",
                            "#{pid}:#{session_id}:#{pane_id}:#{pane_pid}:#{pane_dead}").stdout.strip()

    def clients(self):
        return self.control(self.sockets[0], "list-clients", "-F", "#{client_pid}:#{client_tty}").stdout.strip()

    def columns(self):
        return int(self.control(self.sockets[0], "display-message", "-p", "-t", "copy-smoke:0.0",
                                "#{pane_width}").stdout.strip())

    def launch(self):
        command = ["/usr/bin/env", "-u", "TMUX", "-u", "TMUX_PANE", str(self.binary), "--local"]
        if self.picker_started:
            self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "120", "-y", "40")
            self.control(self.viewer, "respawn-pane", "-k", "-t", "picker:0.0", *command)
        else:
            self.run(self.tmux, "-S", self.viewer, "-f", self.config,
                     "new-session", "-d", "-s", "picker", "-x", "120", "-y", "40", *command)
            self.picker_started = True
        self.wait("local picker ready", lambda: "copy-smoke" in self.screen() and self.inventory_settled())
        require("Browse" in self.screen(), "picker did not start with its sidebar")
        self.snapshot("ready")

    def expanded(self, width):
        screen = self.screen()
        if "f6 restore sidebar" not in screen or "Browse" in screen or self.columns() != width:
            return False
        content = self.control(self.sockets[0], "capture-pane", "-p", "-t", "copy-smoke:0.0").stdout.splitlines()
        return screen.splitlines()[:len(content)] == content

    def unchanged(self):
        require(self.clients() == self.client, "toggle replaced or disconnected the attached client")
        require(self.session_identity() == self.identity, "toggle changed the original session or shell")
        self.record("attachment-preserved", client=self.client, identity=self.identity)

    def marker(self, name):
        path = self.root / name
        token = f"COPY_{name.upper()}_OK"
        self.text(f"printf '%s%s\\n' COPY_ {name.upper()}_OK | tee {shlex.quote(str(path))}")
        self.keys("Enter")
        self.wait(f"shell side effect {name}", lambda: path.exists() and path.read_text() == token + "\n")
        self.wait(f"shell output {name}", lambda: token in self.control(
            self.sockets[0], "capture-pane", "-p", "-t", "copy-smoke:0.0").stdout.splitlines())
        shutil.copyfile(path, self.evidence / f"{name}.marker")
        self.unchanged()

    def input_owner(self, name, expected_pid=None, width=None):
        path = self.root / name
        self.text(f"printf '%s\\n' \"$$\" > {shlex.quote(str(path))}; stty size >> {shlex.quote(str(path))}")
        self.keys("Enter")
        self.wait(f"{name} input reaches a live shell", lambda:
                  path.exists() and len(path.read_text().splitlines()) == 2)
        pid, size = path.read_text().splitlines()
        require(pid.isdecimal(), f"{name} did not report its shell identity")
        if expected_pid is not None:
            require(pid == expected_pid, f"{name} reached the wrong shell or replaced it")
        if width is not None:
            require(int(size.split()[1]) == width, f"{name} did not use the full terminal width")
        shutil.copyfile(path, self.evidence / f"{name}.marker")
        self.unchanged()
        return pid

    def exercise_companion(self):
        require(not self.catalog().get("enabled", False), "companion proof must run with Groups off")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "120", "-y", "40")
        self.wait("wide split terminal restored", lambda:
                  "Browse" in self.screen() and len(self.screen().splitlines()) == 40)
        agent_pid = self.control(self.sockets[0], "display-message", "-p", "-t",
                                 "copy-smoke:0.0", "#{pane_pid}").stdout.strip()
        self.input_owner("agent-before-companion", expected_pid=agent_pid)
        self.keys("F4")
        self.wait("F4 opens the companion with Groups off", lambda:
                  "Close shell" in self.screen() and "Shell ·" in self.screen())
        companion_pid = self.input_owner("companion-split")
        require(companion_pid != agent_pid, "companion input reached the agent shell")
        self.snapshot("companion-split")
        self.keys("F6")
        self.wait("focused companion expands", lambda:
                  "Browse" not in self.screen() and "f6 restore sidebar" in self.screen())
        self.input_owner("companion-expanded", expected_pid=companion_pid, width=120)
        require(not any(char in self.screen() for char in "│╭╮╰╯"),
                "expanded companion retained picker borders")
        self.snapshot("companion-expanded")
        self.keys("F6")
        self.wait("companion split layout restored", lambda:
                  "Browse" in self.screen() and "Close shell" in self.screen())
        self.input_owner("companion-restored", expected_pid=companion_pid)
        self.keys("F4")
        self.input_owner("agent-restored", expected_pid=agent_pid)
        self.keys("F6")
        self.wait("agent expands with companion retained", lambda: self.expanded(120))
        self.input_owner("agent-expanded-with-companion", expected_pid=agent_pid, width=120)
        self.keys("F4")
        self.wait("F4 switches expanded terminal to companion", lambda:
                  "Browse" not in self.screen() and "f6 restore sidebar" in self.screen())
        self.input_owner("companion-switched-expanded", expected_pid=companion_pid, width=120)
        self.keys("F6")
        self.wait("restoring after target switch retains both terminals", lambda:
                  "Browse" in self.screen() and "Close shell" in self.screen())
        self.input_owner("companion-after-switch", expected_pid=companion_pid)
        self.keys("BTab")
        self.wait("Browse owns input before expansion", lambda: "list focused" in self.screen())
        self.keys("F6")
        self.wait("Browse can expand the retained companion", lambda:
                  "Browse" not in self.screen() and "f6 restore sidebar" in self.screen())
        self.input_owner("companion-from-browse", expected_pid=companion_pid, width=120)
        self.keys("F6")
        self.wait("F6 restores original Browse focus", lambda:
                  "Browse" in self.screen() and "list focused" in self.screen())
        self.keys("/")
        self.wait("restored list consumes input instead of the companion", lambda:
                  "type to filter" in self.screen())
        self.text("copy-smoke")
        self.keys("Enter", "Escape", "F4")
        self.wait("companion refocused after Browse", lambda:
                  "Close shell" in self.screen() and "type to filter" not in self.screen())
        self.input_owner("companion-after-browse", expected_pid=companion_pid)
        self.text("exit")
        self.keys("Enter")
        self.wait("closing companion keeps the agent available", lambda:
                  "Close shell" not in self.screen() and "f6 full terminal" in self.screen())
        self.input_owner("agent-after-companion-exit", expected_pid=agent_pid)
        self.snapshot("companion-closed-agent-preserved")
        require(self.identities() == self.original, "companion lifecycle changed tmux identities")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.wait("original compact layout restored", lambda:
                  len(self.screen().splitlines()) == 24 and self.columns() < 80)

    def exercise(self):
        require(not self.catalog().get("enabled", False), "terminal journey must start with Groups off")
        self.wait("Groups hidden during normal terminal use", self.groups_hidden)
        self.select_session("copy-smoke")
        self.keys("Enter")
        self.wait("one attached client", lambda: len(self.clients().splitlines()) == 1)
        self.wait("discoverable F6 shortcut", lambda: "f6 full terminal" in self.screen())
        self.client = self.clients()
        require(self.columns() < 120, "fixture did not begin in the split view")
        self.snapshot("split-view")

        lines = ["printf '%s\\n' \\", "  'COPY_" + "abcdefghij" * 9 + "' \\", "  'done'"]
        self.text("printf '\\033[2J\\033[H'; printf '%s\\n' " + shlex.join(lines))
        self.keys("Enter")
        self.wait("multiline command output", lambda: [line.rstrip() for line in self.control(
            self.sockets[0], "capture-pane", "-p", "-J", "-t", "copy-smoke:0.0").stdout.splitlines()][:3] == lines)
        self.keys("F6")
        self.wait("full-width terminal", lambda: self.expanded(120))
        expected = "\n" + "\n".join(lines) + "\n"
        self.wait("unframed multiline command", lambda: expected in "\n" + self.screen())
        screen = self.screen()
        require(not any(char in screen for char in "│╭╮╰╯"), "Delux left borders in the expanded view")
        self.record("multiline-output", expected_lines=lines)
        self.snapshot("expanded-command")
        self.unchanged()
        self.marker("expanded")

        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.wait("narrow full-width terminal", lambda: self.expanded(80))
        self.snapshot("expanded-narrow")
        self.marker("narrow")
        for cycle in range(2):
            self.keys("F6")
            self.wait("sidebar restored", lambda:
                      "Browse" in self.screen() and "f6 full terminal" in self.screen() and self.columns() < 80)
            self.snapshot(f"restored-{cycle}")
            self.unchanged()
            self.keys("F6")
            self.wait("full width restored", lambda: self.expanded(80))
            self.unchanged()

        self.keys("BTab")
        self.wait("Browse focus restored", lambda:
                  "Browse" in self.screen() and "restore sidebar" not in self.screen())
        self.unchanged()
        self.keys("Tab")
        self.wait("terminal refocused without expansion", lambda:
                  "f6 full terminal" in self.screen() and "Browse" in self.screen())
        self.marker("refocused")
        self.snapshot("refocused-split")
        self.exercise_companion()

        self.keys("F6")
        self.wait("expanded before native detach", lambda: self.expanded(80))
        self.keys("C-b", "d")
        self.wait("native detach restores Browse", lambda:
                  not self.clients() and "Browse" in self.screen() and "restore sidebar" not in self.screen())
        require(self.session_identity() == self.identity, "native detach changed the original shell")
        self.snapshot("detached")
        self.quit()
        self.launch()
        require(not self.clients(), "relaunch attached without user input")
        self.snapshot("relaunch-split")
        self.quit()
        self.record("terminal-view-journey-passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    args = parser.parse_args()
    binary, evidence = args.binary.resolve(), args.evidence.resolve()
    require(binary.is_file(), "build Delux before running this journey")
    evidence.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="dtv-", dir="/tmp")).resolve()
    journey = None
    summary = {"passed": False, "cleanup_passed": False, "scratch": str(root), "binary": str(binary)}

    def interrupted(signum, _frame):
        raise RuntimeError(f"interrupted by signal {signum}")

    for sig in (signal.SIGALRM, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupted)
    signal.alarm(180)
    try:
        journey = Journey(binary, evidence, root)
        journey.seed()
        journey.launch()
        journey.exercise()
        summary["passed"] = True
    finally:
        signal.alarm(0)
        try:
            if journey is not None:
                journey.cleanup()
            shutil.rmtree(root)
            summary["cleanup_passed"] = True
        finally:
            (evidence / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
            print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
