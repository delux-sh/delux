#!/usr/bin/env python3
"""Exercise keyboard help and trailing create controls in a private terminal."""

import argparse
import importlib.util
import json
from pathlib import Path
import shlex
import shutil
import signal
import tempfile


spec = importlib.util.spec_from_file_location("terminal_view_journey", Path(__file__).with_name("smoke-terminal-view.py"))
view = importlib.util.module_from_spec(spec)
spec.loader.exec_module(view)
require = view.require


class Journey(view.Journey):
    def help_visible(self):
        return "Keyboard shortcuts" in self.screen()

    def open_help(self, key="F1"):
        self.keys(key)
        self.wait("keyboard help opened", self.help_visible)
        lines = self.screen().splitlines()
        heading = next(index for index, line in enumerate(lines) if "Keyboard shortcuts" in line)
        require(0 < heading < len(lines) - 1 and "│" in lines[heading],
                "help replaced the screen instead of opening a bordered modal")

    def close_help(self, key="Escape"):
        self.keys(key)
        self.wait("keyboard help closed", lambda: not self.help_visible())

    def sidebar_line(self, text):
        return next(line.split("│", 2)[1] for line in self.screen().splitlines()
                    if "│" in line and text in line.split("│", 2)[1])

    def exercise(self):
        self.wait("trailing session control", lambda:
                  "copy-smoke" in self.screen() and "+ New session…" in self.screen())
        screen = self.screen()
        require(screen.index("copy-smoke") < screen.index("+ New session…"),
                "session creation precedes the existing session")
        require(self.sidebar_line("copy-smoke").index("copy-smoke") ==
                self.sidebar_line("+ New session…").index("+ New session…"),
                "session creation does not align with session names")
        self.snapshot("trailing-session-action")
        self.open_help("?")
        require(self.screen().splitlines()[0] == screen.splitlines()[0],
                "help hid the underlying picker header")
        self.snapshot("browse-help")
        self.close_help("F1")

        self.set_groups_enabled(True)
        for name in ("First group", "Second group"):
            self.click_sidebar("+ New group…")
            self.wait("group name form", lambda: "Create group" in self.screen() and "Name:" in self.screen())
            self.text(name)
            self.open_help()
            self.close_help()
            require(name in self.screen(), "help discarded the group name")
            self.keys("Enter")
            self.wait("named group saved", lambda:
                      any(group["name"] == name for group in self.catalog().get("groups", [])))
        screen = self.screen()
        require(max(screen.index(name) for name in ("First group", "Second group")) <
                screen.index("+ New group…"), "group creation precedes existing groups")
        require(self.sidebar_line("First group").index("First group") ==
                self.sidebar_line("+ New group…").index("+ New group…"),
                "group creation does not align with group names")
        self.snapshot("trailing-group-action")

        self.select_session("copy-smoke")
        self.keys("Enter")
        self.wait("one attached client", lambda: len(self.clients().splitlines()) == 1)
        self.client = self.clients()
        self.wait("terminal focused", lambda: "f6 full terminal" in self.screen())
        self.keys("F6")
        self.wait("expanded terminal", lambda: self.expanded(120))
        self.text("printf '%s\\n' HELP_TYPED_")
        self.open_help()
        self.wait("help names the full-terminal context", lambda: "Opened from: Full terminal" in self.screen())
        self.snapshot("full-terminal-help")
        require(self.columns() == 120, "help resized the live terminal")

        self.keys("q", "F6", "C-c")
        self.text("LEAKED")
        self.keys("Enter")
        self.text("\x1b[200~PASTE_LEAK\n\x1b[201~")
        self.text("\x1b[<0;5;4M\x1b[<0;5;4m")
        require(self.help_visible(), "help keys activated the underlying view")
        self.unchanged()
        before_scroll = self.screen()
        self.keys("End")
        self.wait("help scrolled to later shortcuts", lambda:
                  self.help_visible() and self.screen() != before_scroll)
        self.snapshot("help-end")
        self.keys("Home")
        self.wait("help returned to its start", lambda: "Opened from: Full terminal" in self.screen())

        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "40", "-y", "12")
        self.wait("narrow help", lambda:
                  len(self.screen().splitlines()) == 12 and self.help_visible() and "Esc/F1" in self.screen())
        require(self.columns() == 120, "resizing help changed the hidden terminal geometry")
        self.snapshot("help-40x12")
        self.text("\x1b[<65;10;5M")
        self.keys("End")
        self.snapshot("help-40x12-end")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.wait("help resized back", lambda: len(self.screen().splitlines()) == 24 and self.help_visible())
        self.close_help()
        self.wait("expanded terminal restored", lambda: self.expanded(80))
        marker = self.root / "help-key-isolation"
        self.text("OK > " + shlex.quote(str(marker)))
        self.keys("Enter")
        self.wait("help preserved the pending shell command", lambda:
                  marker.exists() and marker.read_text() == "HELP_TYPED_OK\n")
        shutil.copyfile(marker, self.evidence / "help-key-isolation.marker")
        self.unchanged()

        literal = self.root / "literal-question"
        self.text("printf '%s\\n' '?' > " + shlex.quote(str(literal)))
        self.keys("Enter")
        self.wait("question mark reached the shell", lambda: literal.exists() and literal.read_text() == "?\n")
        require(not self.help_visible(), "terminal question mark opened help")
        shutil.copyfile(literal, self.evidence / "literal-question.marker")
        self.keys("F6", "BTab")
        self.wait("Browse focus restored", lambda: "Browse" in self.screen() and "restore sidebar" not in self.screen())
        self.clear_filter()
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "120", "-y", "40")
        self.wait("full Browse restored", lambda: len(self.screen().splitlines()) == 40)
        self.select_session("copy-smoke")
        self.keys("n")
        self.wait("new session form", lambda: "Directory" in self.screen() and "Start" in self.screen())
        self.keys("C-u")
        self.text("draft?")
        require(not self.help_visible(), "question mark in a form opened help")
        self.open_help()
        self.wait("help names the form context", lambda: "Opened from: New session" in self.screen())
        self.text("LEAKED")
        self.text("\x1b[200~PASTE_LEAK\x1b[201~")
        self.keys("Enter")
        self.snapshot("new-session-help")
        self.close_help("F1")
        self.wait("form draft restored", lambda: "draft?" in self.screen() and "Directory" in self.screen())
        require("LEAKED" not in self.screen() and "PASTE_LEAK" not in self.screen(),
                "help input changed the session form")
        self.snapshot("preserved-session-form")
        self.keys("Escape")
        self.wait("creation cancelled", lambda: "[ Create session ]" not in self.screen())
        self.unchanged()
        require(self.identities() == self.original, "help or cancelled forms changed the original sessions")
        self.quit()
        self.record("picker-help-journey-passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    args = parser.parse_args()
    binary, evidence = args.binary.resolve(), args.evidence.resolve()
    require(binary.is_file(), "build Delux before running this journey")
    evidence.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="dhelp-", dir="/tmp")).resolve()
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
