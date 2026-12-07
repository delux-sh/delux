#!/usr/bin/env python3
"""Verify continuity through real private tmux, loopback SSH, and picker input.

The SSH listener outage is real. A fixture-only SSH guard also refuses new
clients so a cached multiplex master cannot hide that outage. Existing clients
and tmux sessions stay alive. This is not a real Tailscale daemon outage test.
"""

import argparse
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import signal
import subprocess
import tempfile


spec = importlib.util.spec_from_file_location("group_journey", Path(__file__).with_name("smoke-groups.py"))
groups = importlib.util.module_from_spec(spec)
spec.loader.exec_module(groups)
require = groups.require


class Journey(groups.Journey):
    def __init__(self, binary, evidence, root):
        super().__init__(binary, evidence, root)
        self.blocked = root / "new-ssh-blocked"
        self.ssh_calls = root / "ssh-calls"
        self.continuity_path = self.local / "state/delux/state.json.continuity.json"
        self.config_path = self.local / "config/delux/cli.json"
        self.config_path.parent.mkdir()
        self.config_path.write_text(json.dumps({
            "hosts": {"group-fixture": "group-fixture"},
            "names": {"group-fixture": "Lab Mac"},
        }))

    def seed(self):
        super().seed()
        wrapper = self.bin / "ssh"
        wrapper.write_text(
            "#!/bin/sh\n"
            f"printf '%s\\n' \"$*\" >> {shlex.quote(str(self.ssh_calls))}\n"
            f"if test -f {shlex.quote(str(self.blocked))}; then\n"
            "  printf '%s\\n' 'ssh: connect to host 127.0.0.1: Connection refused' >&2\n"
            "  exit 255\nfi\n"
            f"exec /usr/bin/ssh -F {shlex.quote(str(self.root / 'ssh_config'))} \"$@\"\n")
        wrapper.chmod(0o700)

    def launch(self, options=None, expected=("gamma", "Lab Mac")):
        command = ["/usr/bin/env", "-u", "TMUX", "-u", "TMUX_PANE", str(self.binary)]
        command += options if options is not None else ["--host", "group-fixture"]
        if self.picker_started:
            self.control(self.viewer, "respawn-pane", "-k", "-t", "picker:0.0", *command)
        else:
            self.run(self.tmux, "-S", self.viewer, "-f", self.config,
                     "new-session", "-d", "-s", "picker", "-x", "120", "-y", "40", *command)
            self.picker_started = True
        self.wait("expected picker rows", lambda: all(text in self.screen() for text in expected))
        self.wait("picker discovery settled", self.inventory_settled)

    def continuity(self):
        return json.loads(self.continuity_path.read_text()) if self.continuity_path.exists() else {}

    def remote_work(self):
        return [work for work in self.continuity().get("work", [])
                if work.get("name") == "gamma" and work.get("host", {}).get("key") == "group-fixture"]

    def intent_is(self, intent):
        return any(str(work.get("intent", "")).lower() == intent.lower() for work in self.remote_work())

    def cached(self):
        rows = self.sidebar()
        end = next((index for index, row in enumerate(rows) if row == "Computers"), len(rows))
        return (sum("1 saved session · Lab Mac" in row for row in rows[:end]) == 2
                and not any("gamma" in row for row in rows[:end])
                and any("Session history" in row for row in rows))

    def select_cached(self):
        self.find("gamma")
        self.wait("matching history observation", lambda:
                  any("Cached · gamma" in row for row in self.sidebar()))
        self.click_sidebar("Cached · gamma")
        self.wait("history observation selected", lambda:
                  any("❯" in row and "Cached · gamma" in row for _, row in self.sidebar_rows()))

    def resume_ready(self, state):
        screen = self.screen()
        return ("Resume work" in screen and state in screen
                and "Workspace request in progress." not in screen)

    def details(self):
        self.keys("i")
        self.wait("work details", lambda: " Details " in self.screen() and "gamma" in self.screen())

    def assert_no_recording(self):
        for base in (self.local, self.remote):
            require(not (base / "state/delux/workspaces").exists(),
                    f"ordinary observation enabled remote recording at {base}")

    def attach_marker(self, name):
        marker = self.remote / name
        self.keys("Enter")
        self.wait("original remote runtime attached", lambda: self.control(
            self.sockets[1], "display-message", "-p", "-t", "gamma",
            "#{session_attached}").stdout.strip() != "0")
        self.text(f"printf '%s\\n' {shlex.quote(name)} > {shlex.quote(str(marker))}")
        self.keys("Enter")
        self.wait("shell command side effect", lambda: marker.exists() and marker.read_text().strip() == name)
        shutil.copyfile(marker, self.evidence / name)
        self.keys("BTab")
        require(self.identities() == self.original, "attaching changed the fixture runtime")

    def outage(self):
        self.blocked.touch()
        self.sshd.terminate()
        self.sshd.wait(timeout=5)
        self.record("listener-stopped", new_client_guard=str(self.blocked),
                    existing_clients="retained", remote_tmux="retained")

    def reconnect(self):
        self.blocked.unlink()
        log = (self.evidence / "sshd-reconnected.log").open("w")
        self.sshd = subprocess.Popen(["/usr/sbin/sshd", "-D", "-e", "-f", str(self.root / "sshd_config")],
                                     env=self.remote_env, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.DEVNULL, stderr=log)
        log.close()
        self.wait("loopback connection restored", lambda: self.run(
            self.bin / "ssh", "group-fixture", "true", check=False).returncode == 0)

    def exercise(self):
        self.set_groups_enabled(True)
        self.wait("observations saved", lambda: bool(self.remote_work()))
        self.select_session("gamma")
        self.keys("f", "m", "n")
        self.wait("group name form", lambda: "Name:" in self.screen())
        self.text("Continuity")
        self.keys("Enter")
        self.wait("group assignment saved", lambda: self.assigned("group-fixture", "gamma") is not None)
        self.keys("Escape")
        self.select_session("gamma")
        self.details()
        self.keys("k")
        self.wait("keep intent persisted", lambda: self.intent_is("kept"))
        self.snapshot("kept-details")
        self.keys("Escape", "w")
        self.wait("kept work in Resume", lambda: "Resume" in self.screen() and "gamma" in self.screen())
        require("x stop" not in self.screen().lower() and "f forget" not in self.screen().lower(),
                "observed work advertised saved-record actions")
        self.snapshot("observed-live-resume")
        self.attach_marker("attached-before-outage")
        self.keys("Escape")
        self.assert_no_recording()
        self.outage()
        self.keys("r")
        self.wait("cached remote work after failed probe", lambda: self.cached() and "probing" not in self.screen())
        self.snapshot("outage-browse")
        self.select_cached()
        require("end session" not in self.screen().lower(),
                "cached row advertised ending a live session")
        self.keys("Enter")
        self.wait("cached row opens details", lambda:
                  "Recovery fidelity: observation only" in self.screen())
        self.snapshot("cached-enter-details")
        self.keys("Escape")
        self.wait("cached details closed", lambda: "Recovery fidelity:" not in self.screen())
        self.keys("w")
        self.wait("kept cached work in Resume", lambda: "gamma" in self.screen())
        self.attach_marker("active-during-outage")
        self.snapshot("outage-active-client")
        require(self.identities() == self.original, "outage action changed fixture sessions")
        self.keys("Escape")
        self.quit()
        self.launch(expected=("1 saved session · Lab Mac", "Session history"))
        self.wait("reconnect summaries and history survive picker restart", self.cached)
        self.snapshot("outage-relaunch")
        require(self.intent_is("kept"), "restart lost Keep intent")
        require(self.assigned("group-fixture", "gamma") is not None, "restart lost Group")
        preferences = json.loads(self.state_path.read_text())
        require(any(pin.get("computer") == "group-fixture" and pin.get("session") == "gamma"
                    for pin in preferences.get("pins", [])), "restart lost pin")
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "80", "-y", "24")
        self.keys("w")
        self.wait("cached Resume offers details", lambda:
                  "Resume work" in self.screen() and "Enter details" in self.screen())
        require("x stop" not in self.screen().lower() and "f forget" not in self.screen().lower(),
                "cached observation advertised saved-record actions")
        self.snapshot("outage-resume")
        self.keys("x", "f", "Enter")
        self.wait("cached Resume opens details", lambda:
                  " Details " in self.screen() and "not confirmed live" in self.screen())
        require("Restart gamma" not in self.screen(), "unavailable work offered restart")
        self.snapshot("outage-resume-details")
        require(self.identities() == self.original, "cached resume changed fixture sessions")
        self.keys("Escape")
        self.wait("Details returns to Resume", lambda: "Resume work" in self.screen())
        self.keys("Escape")
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "120", "-y", "40")
        self.wait("cached group and computer sections visible together", lambda:
                  "Continuity" in self.screen() and "Other computers" in self.screen() and self.cached())
        self.snapshot("outage-unified-browse")
        self.select_cached()
        self.details()
        self.keys("c")
        self.wait("completion persisted", lambda: self.intent_is("complete"))
        self.keys("Escape")
        self.quit()
        self.launch(expected=("1 saved session · Lab Mac", "Session history"))
        self.keys("w")
        self.wait("Resume panel", lambda: "Resume" in self.screen())
        require("gamma" not in self.screen(), "completed work remained in default Resume")
        require("Enter attach" not in self.screen() and "x stop" not in self.screen().lower(),
                "empty Resume advertised session actions")
        self.snapshot("empty-resume")
        self.keys("c")
        self.wait("completed work visible on request", lambda: "gamma" in self.screen())
        self.snapshot("completed-resume")
        self.details()
        self.keys("o")
        self.wait("reopen persisted", lambda: self.intent_is("open"))
        self.keys("k")
        self.wait("keep reopened work", lambda: self.intent_is("kept"))
        self.keys("Escape", "Escape")
        self.assert_no_recording()
        require(self.identities() == self.original, "task state changed a process")
        self.reconnect()
        self.keys("r")
        self.wait("remote inventory live again", lambda: "gamma" in self.screen() and not self.cached())
        self.keys("w")
        self.wait("kept live work available", lambda: "gamma" in self.screen())
        self.attach_marker("attached-after-reconnect")
        self.keys("Escape")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.select_session("gamma")
        self.details()
        self.wait("narrow details rendered", lambda: len(self.screen().splitlines()) == 24)
        self.snapshot("details-80x24")
        self.keys("Escape")
        self.quit()
        calls = self.ssh_calls.read_text() if self.ssh_calls.exists() else ""
        self.launch(["--local"], expected=("beta",))
        require("Lab Mac" not in self.screen() and "gamma" not in self.screen(), "local scope leaked remote rows")
        self.keys("w")
        self.wait("local scoped Resume", lambda: "Resume" in self.screen())
        require("gamma" not in self.screen(), "local scope leaked remote Resume work")
        self.keys("Escape")
        self.quit()
        require((self.ssh_calls.read_text() if self.ssh_calls.exists() else "") == calls,
                "local-only invocation issued SSH")
        self.launch(["--no-local", "--host", "group-fixture"])
        require("beta" not in self.screen(), "no-local scope leaked local session")
        self.snapshot("no-local-scope")
        self.wait("scoped discovery settled", lambda: "probing" not in self.screen())
        self.select_session("gamma")
        self.details()
        self.keys("d")
        self.wait("local forget confirmation", lambda: "Forget local observation" in self.screen())
        self.keys("Escape")
        require(bool(self.remote_work()), "cancelling local forget removed work")
        self.keys("d", "y")
        self.wait("local observation forgotten", lambda: not self.remote_work())
        require(self.identities() == self.original, "local forget changed a running session")
        require(self.assigned("group-fixture", "gamma") is not None, "local forget changed group membership")
        require(json.loads(self.state_path.read_text()).get("pins") == preferences.get("pins"),
                "local forget changed pins")
        self.snapshot("local-observation-forgotten")
        self.quit()
        self.assert_no_recording()
        for source in (self.state_path, self.group_path, self.continuity_path):
            shutil.copyfile(source, self.evidence / source.name)
        self.record("continuity-journey-passed", remote_runtime=self.original[1])

    def exercise_mouse(self):
        self.set_groups_enabled(True)
        def selected(name):
            return any(text.lstrip().startswith("❯") and name in text
                       for _, text in self.sidebar_rows())

        def attached(socket, name):
            return int(self.control(socket, "display-message", "-p", "-t", name,
                                    "#{session_attached}").stdout.strip()) > 0

        self.click_sidebar("gamma")
        self.wait("mouse selects remote session", lambda: selected("gamma"))
        require(not attached(self.sockets[1], "gamma"), "first click attached an unselected session")
        self.snapshot("mouse-selected-remote")
        self.click_sidebar("gamma")
        self.wait("selected remote row attaches", lambda: attached(self.sockets[1], "gamma"))
        marker = self.remote / "mouse-remote-input"
        self.text(f"printf '%s\\n' mouse-remote > {shlex.quote(str(marker))}")
        self.keys("Enter")
        self.wait("mouse-attached remote shell receives input", lambda:
                  marker.exists() and marker.read_text().strip() == "mouse-remote")
        self.click_sidebar("gamma")
        self.wait("first sidebar click restores Browse focus", lambda: "list focused" in self.screen())
        require(attached(self.sockets[1], "gamma"), "focus click disconnected the active terminal")
        self.snapshot("mouse-restores-browse-focus")

        self.click_sidebar("alpha")
        self.wait("mouse selects local alpha", lambda: selected("alpha"))
        require(not attached(self.sockets[0], "alpha"), "selection attached local alpha")
        require(attached(self.sockets[1], "gamma"), "selection disconnected remote gamma")
        self.snapshot("mouse-preview-preserves-remote")
        self.click_sidebar("alpha")
        self.wait("selected local alpha attaches", lambda: attached(self.sockets[0], "alpha"))
        self.keys("BTab")

        covered_row = next(index for index, text in self.sidebar_rows() if "beta" in text)
        self.keys("i")
        self.wait("Details owns mouse input", lambda: " Details " in self.screen())
        self.click_at(5, covered_row, "covered beta row")
        self.keys("k")
        self.wait("Details remains open after covered-row click", lambda: " Details " in self.screen())
        require(not attached(self.sockets[0], "beta"), "Details leaked a click into Browse")
        self.snapshot("mouse-details-owns-input")
        self.keys("Escape", "w")
        self.wait("Resume owns mouse input", lambda: "Resume work" in self.screen() and "alpha" in self.screen())
        self.click_at(5, covered_row, "covered beta row")
        self.keys("i")
        self.wait("Resume retains its selected work after click", lambda:
                  " Details " in self.screen() and "alpha" in self.screen())
        require(not attached(self.sockets[0], "beta"), "Resume leaked a click into Browse")
        self.keys("Escape", "Escape")

        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "70", "-y", "14")
        self.keys("End", "Up")
        self.wait("compact Browse scrolls to remote gamma", lambda:
                  len(self.screen().splitlines()) == 14 and selected("gamma"))
        require(not any(text.strip() == "Groups" for _, text in self.sidebar_rows()),
                "compact mouse test did not scroll the list")
        self.snapshot("mouse-compact-scrolled")
        visible_alphas = sum("alpha" in text for _, text in self.sidebar_rows())
        self.click_sidebar("alpha", occurrence=visible_alphas - 1)
        self.wait("mouse selects same-named remote alpha", lambda: selected("alpha"))
        require(not attached(self.sockets[1], "alpha"), "compact selection attached remote alpha")
        require(attached(self.sockets[0], "alpha"), "compact selection disconnected local alpha")
        self.click_sidebar("alpha", occurrence=visible_alphas - 1)
        self.wait("compact selected row attaches exact remote alpha", lambda:
                  attached(self.sockets[1], "alpha"))
        marker = self.remote / "mouse-same-name-input"
        self.text(f"printf '%s\\n' remote-alpha > {shlex.quote(str(marker))}")
        self.keys("Enter")
        self.wait("same-named remote session receives input", lambda:
                  marker.exists() and marker.read_text().strip() == "remote-alpha")
        require(not (self.local / marker.name).exists(), "remote input ran on the local computer")
        self.keys("BTab")
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "70", "-y", "40")
        self.wait("stacked Browse and terminal rendered", lambda:
                  len(self.screen().splitlines()) == 40
                  and sum(line.startswith("╭") for line in self.screen().splitlines()) >= 2)
        self.click_sidebar("beta")
        self.wait("stacked mouse selects local beta", lambda: selected("beta"))
        require(not attached(self.sockets[0], "beta"), "stacked selection attached beta")
        require(attached(self.sockets[1], "alpha"), "stacked selection disconnected remote alpha")
        self.snapshot("mouse-stacked-preview")
        self.click_sidebar("beta")
        self.wait("stacked selected row attaches beta", lambda: attached(self.sockets[0], "beta"))
        marker = self.local / "mouse-stacked-input"
        self.text(f"printf '%s\\n' local-beta > {shlex.quote(str(marker))}")
        self.keys("Enter")
        self.wait("stacked mouse-attached shell receives input", lambda:
                  marker.exists() and marker.read_text().strip() == "local-beta")
        self.snapshot("mouse-stacked-attached")
        require(self.identities() == self.original, "mouse navigation changed fixture sessions")
        self.keys("BTab")
        self.quit()
        self.record("mouse-journey-passed")

    def exercise_history(self):
        name = "finished-work"
        self.control(self.sockets[0], "new-session", "-d", "-s", name,
                     "-c", str(self.local / "home"), "/bin/sh")
        self.keys("r")
        self.wait("temporary session observed", lambda:
                  name in self.screen() and self.inventory_settled())
        self.select_session(name)
        self.keys("x")
        self.wait("end confirmation", lambda:
                  "End session" in self.screen() and "Cancel" in self.screen())
        self.keys("Tab", "Enter")
        self.wait("temporary session ended", lambda: name not in self.identities()[0])
        self.wait("end result rendered", lambda:
                  f"Ended {name} on" in self.screen() and "Cancel" not in self.screen())
        self.wait("inventory settled after end", self.inventory_settled)
        self.clear_filter()
        self.wait("history collapsed by default", lambda:
                  any("Session history" in row for row in self.sidebar())
                  and not any(name in row for row in self.sidebar()))
        rows = self.sidebar()
        history = next(i for i, row in enumerate(rows) if "Session history" in row)
        require(rows[history - 1] == "+ New session…",
                "session creation must follow live rows and precede history")
        require(any(session in rows[history - 2] for session in ("alpha", "beta")),
                "session creation did not follow the live sessions")
        require(any(work["name"] == name for work in self.continuity()["work"]),
                "hiding history deleted the observation")
        self.wait("collapsed history inventory settled", self.inventory_settled)
        footer = self.screen().splitlines()[-1].lower()
        require("end session" not in footer and "enter/tab open" not in footer,
                "hidden selection advertised live-session actions")
        self.snapshot("history-collapsed")
        self.click_sidebar("Session history")
        self.wait("history expanded by click", lambda: any(name in row for row in self.sidebar()))
        self.snapshot("history-expanded")
        self.click_sidebar("Session history")
        self.wait("history collapsed by click", lambda: not any(name in row for row in self.sidebar()))
        self.find(name)
        self.wait("search exposes history", lambda: any(name in row for row in self.sidebar()))
        self.keys("End")
        self.wait("historical session selected", lambda:
                  any("❯" in line and name in line for line in self.screen().splitlines()))
        require("end session" not in self.screen().lower(),
                "historical row offered a live-session action")
        self.keys("Enter")
        self.wait("historical session opens details", lambda:
                  "Recovery fidelity: observation only" in self.screen() and name in self.screen())
        self.snapshot("history-details")
        self.keys("Escape")
        self.wait("history details closed", lambda: "Recovery fidelity:" not in self.screen())
        self.clear_filter()
        self.wait("search did not persist history expansion", lambda:
                  not any(name in row for row in self.sidebar()))
        self.quit()
        self.launch(["--local"], expected=("beta",))
        self.wait("history remains collapsed after restart", lambda:
                  any("Session history" in row for row in self.sidebar())
                  and not any(name in row for row in self.sidebar()))
        self.snapshot("history-restart")
        require(self.identities() == self.original, "history actions changed live fixture sessions")
        self.quit()
        self.record("history-journey-passed")

    def exercise_recovery(self):
        self.select_session("beta")
        self.keys("i")
        self.wait("local work details", lambda: "beta" in self.screen() and " Details " in self.screen())
        self.keys("k", "Escape")
        self.wait("Details closes before settings shortcut", lambda:
                  " Details " not in self.screen() and "Browse" in self.screen())
        self.keys("F2")
        self.wait("recording settings", lambda: "Remember workspaces" in self.screen())
        self.keys("Enter")
        self.wait("recording enabled", lambda: self.state_path.exists()
                  and json.loads(self.state_path.read_text()).get("remember_workspaces", False))
        self.snapshot("recording-enabled")
        workspace_path = self.local / "state/delux/state.json.workspaces.json"

        def saved_beta():
            if not workspace_path.exists():
                return None
            return next((saved for saved in json.loads(workspace_path.read_text())
                         if saved["host"]["key"] == "local" and saved["record"]["name"] == "beta"), None)

        self.wait("real shell recovery record", lambda: saved_beta() is not None)
        before = saved_beta()
        self.record("saved-before-stop", workspace=before)
        self.wait("recording request settled", lambda: "Check complete" in self.screen())
        self.keys("Enter")
        self.wait("recording disabled", lambda:
                  not json.loads(self.state_path.read_text()).get("remember_workspaces", False)
                  and not json.loads(self.state_path.read_text()).get("workspace_recorders", []))
        self.keys("Escape")
        self.keys("w")
        self.wait("kept local work ready in Resume", lambda: self.resume_ready("Running"))
        require("x stop" in self.screen().lower(), "confirmed running saved work omitted stop review")
        self.snapshot("resume-running-actions")
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "60", "-y", "24")
        self.wait("narrow Resume retains wrapped footer actions", lambda:
                  len(self.screen().splitlines()) == 24
                  and "F2" in "\n".join(self.screen().splitlines()[-4:])
                  and "recording" in "\n".join(self.screen().splitlines()[-4:]))
        footer = "\n".join(self.screen().splitlines()[-4:])
        require("Esc back" in footer and "f forget record" in footer,
                "narrow Resume clipped available actions")
        self.snapshot("resume-running-actions-narrow")
        self.control(self.viewer, "resize-window", "-t", "picker", "-x", "120", "-y", "40")
        self.wait("wide Resume restored", lambda:
                  len(self.screen().splitlines()) == 40
                  and "F2 recording" in "\n".join(self.screen().splitlines()[-3:]))
        self.keys("x")
        self.wait("explicit stop review", lambda: "Stop beta" in self.screen())
        self.snapshot("stop-review")
        self.keys("Enter")
        require(self.control(self.sockets[0], "has-session", "-t", "=beta", check=False).returncode == 0,
                "Enter approved a destructive action")
        self.keys("y")
        self.wait("exact beta runtime stopped", lambda:
                  self.control(self.sockets[0], "has-session", "-t", "=beta", check=False).returncode != 0)
        self.keys("r")
        self.wait("confirmed missing saved work", lambda:
                  self.resume_ready("Missing"))
        require("x stop" not in self.screen().lower(), "missing saved work advertised stopping")
        self.snapshot("resume-missing-actions")
        self.keys("Enter")
        self.wait("layout-only restart review", lambda:
                  "Restart beta" in self.screen() and "shell" in self.screen().lower())
        self.snapshot("layout-restart-review")
        self.keys("Enter")
        require(self.control(self.sockets[0], "has-session", "-t", "=beta", check=False).returncode != 0,
                "Enter approved restart")
        self.keys("y")
        self.wait("replacement beta exists", lambda:
                  self.control(self.sockets[0], "has-session", "-t", "=beta", check=False).returncode == 0)
        self.wait("restore lineage persisted", lambda:
                  saved_beta() is not None and saved_beta()["record"].get("lineage") is not None)
        after = saved_beta()
        require(after["record"]["id"] == before["record"]["id"], "restore changed workspace identity")
        require(after["record"]["session"] != before["record"]["session"], "restore reused old lifetime")
        require(after["record"]["lineage"]["previous"] == before["record"]["session"],
                "lineage does not identify prior runtime")
        self.record("saved-after-restore", workspace=after)
        require(not json.loads(self.state_path.read_text()).get("remember_workspaces", False),
                "resume enabled recording")
        self.original = self.identities()
        self.wait("restored beta attached", lambda: self.control(
            self.sockets[0], "display-message", "-p", "-t", "beta", "#{session_attached}").stdout.strip() != "0")
        marker = self.local / "restored-shell"
        self.text(f"printf '%s\\n' restored > {shlex.quote(str(marker))}")
        self.keys("Enter")
        self.wait("restored shell side effect", lambda: marker.exists() and marker.read_text().strip() == "restored")
        self.keys("BTab", "Escape")
        self.select_session("beta")
        self.keys("i", "PageDown", "PageDown")
        self.wait("restored provenance visible", lambda: "Restored at Unix" in self.screen())
        self.snapshot("restored-provenance")
        self.keys("Escape")
        self.quit()
        self.launch(["--local"], expected=("beta",))
        self.select_session("beta")
        self.keys("i", "PageDown", "PageDown")
        self.wait("lineage after picker restart", lambda: "Restored at Unix" in self.screen())
        self.snapshot("lineage-relaunch")
        self.keys("Escape")
        self.quit()
        shutil.copyfile(workspace_path, self.evidence / workspace_path.name)
        self.record("recovery-journey-passed", workspace_id=before["record"]["id"])

    def cleanup(self):
        for source in (self.local / "state/delux").glob("*.json"):
            shutil.copyfile(source, self.evidence / f"cleanup-{source.name}")
        self.blocked.unlink(missing_ok=True)
        super().cleanup()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--feature", choices=("continuity", "recovery", "history", "mouse"), default="continuity")
    args = parser.parse_args()
    binary, evidence = args.binary.resolve(), args.evidence.resolve()
    require(binary.is_file(), "build Delux before running this journey")
    evidence.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="dc-", dir="/tmp")).resolve()
    journey = None
    summary = {"passed": False, "cleanup_passed": False, "scratch": str(root),
               "binary": str(binary), "feature": args.feature}

    def interrupted(signum, _frame):
        raise RuntimeError(f"interrupted by signal {signum}")

    for sig in (signal.SIGALRM, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupted)
    signal.alarm(180)
    try:
        journey = Journey(binary, evidence, root)
        journey.seed()
        if args.feature in ("recovery", "history"):
            journey.launch(["--local"], expected=("beta",))
            if args.feature == "recovery":
                journey.exercise_recovery()
            else:
                journey.exercise_history()
        else:
            journey.launch()
            if args.feature == "mouse":
                journey.exercise_mouse()
            else:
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
