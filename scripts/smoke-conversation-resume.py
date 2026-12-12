#!/usr/bin/env python3
"""Prove chooser and exact conversation resume with real OMP in private tmux.

The two JSONL conversations are fixture history, not model-generated output.
No prompt is submitted, provider credentials are not inherited, and Delux state
is only read. All resume and recording actions use the actual picker UI.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import tempfile
import time

spec = importlib.util.spec_from_file_location("groups", Path(__file__).with_name("smoke-groups.py"))
groups = importlib.util.module_from_spec(spec)
spec.loader.exec_module(groups)
require = groups.require


class Journey(groups.Journey):
    def seed(self):
        omp = shutil.which("omp")
        require(omp, "real OMP must be installed")
        self.project = self.local / "home/project"
        self.project.mkdir()
        self.histories = self.local / "home/history"
        self.histories.mkdir()
        self.history = {}
        for number, label in enumerate(("older-proof", "newer-proof"), 1):
            session_id = f"00000000-0000-4000-8000-{number:012d}"
            stamp = f"2026-01-0{number}T12:00:00.000Z"
            message = {"role": "user", "content": [{"type": "text", "text": f"Retain {label} conversation context."}],
                       "timestamp": number * 1000}
            entries = [
                {"type": "title", "v": 1, "title": label, "source": "user", "updatedAt": stamp, "pad": ""},
                {"type": "session", "version": 3, "id": session_id, "timestamp": stamp, "cwd": str(self.project)},
                {"type": "message", "id": "a0000001", "parentId": None, "timestamp": stamp, "message": message},
                {"type": "message", "id": "a0000002", "parentId": "a0000001", "timestamp": stamp,
                 "message": {"role": "assistant", "content": [{"type": "text", "text": f"Preserved {label} answer."}],
                             "api": "openai-responses", "provider": "openai", "model": "gpt-4o",
                             "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0,
                                       "totalTokens": 2, "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
                             "stopReason": "stop", "timestamp": number * 1000}},
            ]
            path = self.histories / f"2026-01-0{number}T12-00-00-000Z_{session_id}.jsonl"
            title_size = len(json.dumps(entries[0], separators=(",", ":")).encode()) + 1
            entries[0]["pad"] = " " * (256 - title_size)
            path.write_text("".join(json.dumps(entry, separators=(",", ":")) + "\n" for entry in entries))
            self.history[label] = (session_id, path)
        args = [omp, "--session-dir", str(self.histories), "--no-extensions", "--tools", "read", "--no-skills",
                "--no-rules", "--no-context-files", "--no-lsp", "--no-title", "--offline",
                "--model", "openai/gpt-4o", "--thinking", "off"]
        wrapper = self.bin / "omp"
        wrapper.write_text("#!/bin/sh\nexec " + shlex.join(args) + ' "$@"\n')
        wrapper.chmod(0o700)
        # A public dummy value avoids onboarding; the journey submits no prompt.
        self.env["OPENAI_API_KEY"] = "delux-fixture-no-provider-request"
        self.workspace_path = self.local / "state/delux/state.json.workspaces.json"
        self.run(self.tmux, "-S", self.sockets[0], "-f", self.config, "new-session", "-d", "-s", "conversation-proof",
                 "-x", "120", "-y", "40", "-c", self.project, "/bin/sh")
        self.record("version", output=self.run(self.binary, "--version").stdout.strip(),
                    omp=self.run(omp, "--version").stdout.strip())

    def launch(self):
        self.run(self.tmux, "-S", self.viewer, "-f", self.config, "new-session", "-d", "-s", "picker",
                 "-x", "120", "-y", "40", "/usr/bin/env", "-u", "TMUX", "-u", "TMUX_PANE",
                 self.binary, "--local")
        self.picker_started = True
        self.wait("local session listed", lambda: "conversation-proof" in self.screen() and self.inventory_settled())

    def snapshot(self, name):
        super().snapshot(name)
        panes = self.control(self.sockets[0], "list-panes", "-a", "-F", "#{pane_id}", check=False)
        for pane in panes.stdout.splitlines():
            output = self.control(self.sockets[0], "capture-pane", "-p", "-S", "-", "-t", pane, check=False)
            (self.evidence / f"{name}-pane-{pane[1:]}.txt").write_text(output.stdout)

    def saved(self, name="conversation-proof"):
        if not self.workspace_path.exists():
            return None
        return next((saved for saved in json.loads(self.workspace_path.read_text())
                     if saved["record"]["name"] == name), None)

    def recorded(self, label, name="conversation-proof"):
        saved = self.saved(name)
        return saved and any(pane.get("omp", {}).get("session_id") == self.history[label][0]
                             for window in saved["record"]["windows"] for pane in window["panes"] if pane.get("omp"))

    def end_selected(self, name):
        self.select_session(name)
        self.keys("x")
        self.wait("end confirmation", lambda: "End session" in self.screen() and "Cancel" in self.screen())
        self.keys("Tab", "Enter")
        self.wait("fixture session ended", lambda: self.control(
            self.sockets[0], "has-session", "-t", "=" + name, check=False).returncode != 0)
        self.wait("end result settled", lambda: "Ended " in self.screen() and self.inventory_settled())
        self.clear_filter()

    def choose_history(self, label, name="conversation-proof"):
        self.wait("real OMP conversation picker", lambda: label in self.screen())
        self.snapshot("omp-picker-" + label)
        self.text(label)
        self.keys("Enter")
        self.wait("selected conversation displayed", lambda: f"Preserved {label} answer." in self.screen())
        self.wait("exact chosen conversation recorded", lambda: self.recorded(label, name))
        saved = self.saved(name)
        value = next(pane["omp"] for window in saved["record"]["windows"] for pane in window["panes"] if pane.get("omp"))
        require(value["session_file"] == str(self.history[label][1]), "resumed a different history file")
        require(value["profile"] == "proof", "lost selected profile")
        require(value["cwd"] == str(self.project), "lost conversation directory")
        self.snapshot("resumed-" + label)
        self.record("conversation-resumed", name=name, identity=value)

    def exercise(self):
        self.keys("F2", "Enter")
        self.wait("recording enabled", lambda: self.state_path.exists() and
                  json.loads(self.state_path.read_text()).get("remember_workspaces"))
        self.keys("Escape")
        self.wait("shell-only history captured", lambda: self.saved() is not None)
        require(all(pane.get("omp") is None for window in self.saved()["record"]["windows"]
                    for pane in window["panes"]), "fixture unexpectedly has an exact identity")
        self.end_selected("conversation-proof")
        self.keys("w")
        self.wait("missing conversation offers choice", lambda:
                  "Choose conversation" in self.screen() or "choose conversation" in self.screen())
        self.snapshot("missing-identity")
        self.keys("Enter")
        self.wait("profile choice", lambda: "OMP profile" in self.screen())
        self.keys("Escape")
        require(self.control(self.sockets[0], "has-session", "-t", "=conversation-proof", check=False).returncode != 0,
                "cancelling chooser created a session")
        self.keys("Enter")
        self.wait("profile choice reopened", lambda: "OMP profile" in self.screen())
        self.text("proof")
        self.keys("Enter")
        self.wait("explicit chooser confirmation", lambda: "Enter choose conversation" in self.screen())
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "80", "-y", "24")
        self.wait("compact chooser confirmation", lambda:
                  len(self.screen().splitlines()) == 24 and "Enter choose conversation" in self.screen())
        self.snapshot("chooser-review-80x24")
        require("\\n" not in self.screen(), "confirmation displayed escaped newlines")
        self.keys("Enter")
        self.choose_history("older-proof")
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "120", "-y", "40")
        self.keys("BTab")
        self.end_selected("conversation-proof")
        self.keys("w")
        self.wait("exact conversation offered", lambda: "recorded" in self.screen().lower() and "Missing" in self.screen())
        self.snapshot("exact-resume-offer")
        self.keys("Enter")
        self.wait("exact resume confirmation", lambda: "Enter resume" in self.screen())
        self.snapshot("exact-resume-review")
        self.keys("Enter")
        self.wait("older exact conversation restored", lambda: "Preserved older-proof answer." in self.screen())
        require("Preserved newer-proof answer." not in self.screen(), "restored the latest instead of the recorded conversation")
        self.wait("exact identity survives second restore", lambda: self.recorded("older-proof"))
        self.snapshot("exact-conversation-restored")
        self.keys("BTab")
        self.clear_filter()
        self.select_session("conversation-proof")
        self.keys("n")
        self.text("new-conversation-proof")
        self.keys("Down", "C-u")
        self.text(str(self.project))
        self.wait("Resume OMP launcher discovered", lambda:
                  "Resume OMP" in self.screen() and "Checking which tools" not in self.screen())
        self.keys("Down", "Down", "Down", "Space")
        self.wait("Resume OMP selected", lambda: "(•) Resume OMP" in self.screen())
        self.keys("Tab")
        self.text("proof")
        self.keys("Down", "Down", "Enter")
        self.choose_history("newer-proof", "new-conversation-proof")
        self.keys("BTab", "q")
        self.wait("clean picker exit", lambda: self.control(
            self.viewer, "display-message", "-p", "-t", "picker:0.0", "#{pane_dead}:#{pane_dead_status}").stdout.strip() == "1:0")
        shutil.copyfile(self.workspace_path, self.evidence / "saved-conversations.json")
        self.record("conversation-journey-passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    args = parser.parse_args()
    binary, evidence = args.binary.resolve(), args.evidence.resolve()
    require(binary.is_file(), "build Delux before this journey")
    evidence.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="dcr-", dir="/tmp")).resolve()
    journey = None
    summary = {"passed": False, "cleanup_passed": False, "scratch": str(root), "binary": str(binary)}

    def interrupted(signum, _frame):
        raise RuntimeError(f"interrupted by signal {signum}")

    for sig in (signal.SIGALRM, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupted)
    signal.alarm(120)
    try:
        journey = Journey(binary, evidence, root)
        journey.seed()
        journey.launch()
        journey.exercise()
        summary["passed"] = True
    finally:
        signal.alarm(0)
        try:
            if journey:
                journey.cleanup()
            shutil.rmtree(root)
            summary["cleanup_passed"] = True
        finally:
            (evidence / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
            print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
