#!/usr/bin/env python3
"""Exercise session groups through a real picker and two isolated tmux servers.

One computer is local and one uses a private loopback OpenSSH server. Application
state is only read by this driver; all grouping changes use actual picker keys.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import socket
import subprocess
import tempfile
import time


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


class Journey:
    def __init__(self, binary, evidence, root):
        self.binary, self.evidence, self.root = binary, evidence, root
        self.tmux = shutil.which("tmux")
        require(self.tmux, "tmux must be installed")
        self.sshd = None
        self.events = (evidence / "events.jsonl").open("w")
        self.viewer = root / "viewer.sock"
        self.remote = root / "remote"
        self.local = root / "local"
        self.bin = root / "bin"
        for directory in (self.local, self.remote, self.bin):
            directory.mkdir()
        for base in (self.local, self.remote):
            for name in ("home", "config", "state", "cache", "tmp"):
                (base / name).mkdir()
        self.env = self.environment(self.local)
        self.remote_env = self.environment(self.remote)
        self.sockets = [base / f"tmux-{os.getuid()}" / "default"
                        for base in (self.local, self.remote)]
        for socket_path in self.sockets:
            socket_path.parent.mkdir(mode=0o700)
        self.config = root / "tmux.conf"
        self.config.write_text('set -g default-shell /bin/sh\nset -g default-command /bin/sh\n'
                               'set -g update-environment ""\nset -g status off\n'
                               'set-window-option -g automatic-rename off\n'
                               'set-window-option -g remain-on-exit on\n')
        self.group_path = self.local / "state/delux/state.json.groups.json"
        self.state_path = self.local / "state/delux/state.json"
        self.continuity_path = self.local / "state/delux/state.json.continuity.json"
        self.picker_started = False
        self.record("binary", path=str(binary), sha256=hashlib.sha256(binary.read_bytes()).hexdigest())

    def environment(self, base):
        return {
            "HOME": str(base / "home"), "XDG_CONFIG_HOME": str(base / "config"),
            "XDG_STATE_HOME": str(base / "state"), "XDG_CACHE_HOME": str(base / "cache"),
            "XDG_RUNTIME_DIR": str(base), "OMP_DAEMON_DIR": str(base / "daemon"),
            "TMUX_TMPDIR": str(base), "TMPDIR": str(base / "tmp"),
            "PATH": f"{self.bin}:{Path(self.tmux).parent}:/usr/bin:/bin:/usr/sbin:/sbin",
            "SHELL": "/bin/sh", "TERM": "xterm-256color", "LC_ALL": "C",
            "ZDOTDIR": str(base / "home"), "ENV": "/dev/null", "BASH_ENV": "/dev/null",
        }

    def record(self, event, **fields):
        self.events.write(json.dumps({"time": time.time(), "event": event, **fields}) + "\n")
        self.events.flush()

    def run(self, *args, env=None, check=True):
        args = [str(arg) for arg in args]
        result = subprocess.run(args, env=env or self.env, cwd=self.root,
                                capture_output=True, text=True, timeout=10)
        self.record("command", argv=args, stdout=result.stdout, stderr=result.stderr,
                    exit_code=result.returncode)
        if check:
            result.check_returncode()
        return result

    def control(self, server, *args, check=True):
        return self.run(self.tmux, "-N", "-S", server, *args, check=check)

    def wait(self, label, condition):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if condition():
                self.record("condition-passed", label=label)
                return
            time.sleep(0.05)
        self.snapshot("failure")
        raise RuntimeError(f"timed out waiting for {label}")

    def seed(self):
        self.record("version", output=self.run(self.binary, "--version").stdout.strip())
        for index, names in enumerate((("alpha", "beta"), ("alpha", "gamma"))):
            env = self.env if index == 0 else self.remote_env
            for name in names:
                self.run(self.tmux, "-S", self.sockets[index], "-f", self.config,
                         "new-session", "-d", "-s", name, "-x", "120", "-y", "40", "/bin/sh", env=env)
        self.original = self.identities()
        self.start_ssh()
        data = json.loads(self.run(self.binary, "list", "--host", "group-fixture", "--json").stdout)
        computers = {computer["computer"]["key"]: computer for computer in data["computers"]}
        require(set(computers) == {"local", "group-fixture"}, f"wrong computers: {computers}")
        for key, names in (("local", {"alpha", "beta"}), ("group-fixture", {"alpha", "gamma"})):
            require({session["name"] for session in computers[key]["sessions"]} == names,
                    f"wrong live inventory for {key}: {computers[key]}")
        self.record("two-computer-inventory", inventory=data)

    def start_ssh(self):
        require(Path("/usr/sbin/sshd").exists(), "loopback proof requires /usr/sbin/sshd")
        for name in ("host-key", "client-key"):
            self.run("/usr/bin/ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", self.root / name)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        user = self.run("/usr/bin/id", "-un").stdout.strip()
        self.ssh_port, self.ssh_user = port, user
        force = self.root / "remote-command"
        assignments = " ".join(shlex.quote(f"{key}={value}") for key, value in self.remote_env.items())
        force.write_text(f'#!/bin/sh\nexec /usr/bin/env -i {assignments} /bin/sh -c "$SSH_ORIGINAL_COMMAND"\n')
        force.chmod(0o700)
        config = self.root / "sshd_config"
        config.write_text(
            f"Port {port}\nListenAddress 127.0.0.1\nHostKey {self.root}/host-key\n"
            f"PidFile {self.root}/sshd.pid\nAuthorizedKeysFile {self.root}/client-key.pub\n"
            f"AllowUsers {user}\nForceCommand {force}\nStrictModes no\nUsePAM no\n"
            "PasswordAuthentication no\nKbdInteractiveAuthentication no\nPermitUserRC no\n"
            "AllowAgentForwarding no\nAllowTcpForwarding no\nX11Forwarding no\n"
            f"SetEnv HOME={self.remote}/home ZDOTDIR={self.remote}/home ENV=/dev/null BASH_ENV=/dev/null\n")
        host_key = (self.root / "host-key.pub").read_text()
        (self.root / "known_hosts").write_text(f"[127.0.0.1]:{port} {host_key}")
        client_config = self.root / "ssh_config"
        client_config.write_text(
            f"Host group-fixture\n ProxyCommand none\n HostName 127.0.0.1\n Port {port}\n User {user}\n"
            f" IdentityFile {self.root}/client-key\n UserKnownHostsFile {self.root}/known_hosts\n"
            " GlobalKnownHostsFile /dev/null\n IdentityAgent none\n IdentitiesOnly yes\n"
            " StrictHostKeyChecking yes\n BatchMode yes\n ForwardAgent no\n"
            "Host *\n ProxyCommand /usr/bin/false\n")
        wrapper = self.bin / "ssh"
        wrapper.write_text(f'#!/bin/sh\nexec /usr/bin/ssh -F {shlex.quote(str(client_config))} "$@"\n')
        wrapper.chmod(0o700)
        self.listen_ssh()

    def listen_ssh(self):
        log = (self.evidence / "sshd.log").open("a")
        self.sshd = subprocess.Popen(
            ["/usr/sbin/sshd", "-D", "-e", "-f", str(self.root / "sshd_config")],
            env=self.remote_env, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=log)
        log.close()
        def listening():
            require(self.sshd.poll() is None, "private sshd exited; inspect sshd.log")
            return self.ssh_listening()
        self.wait("private loopback SSH listener", listening)

    def ssh_listening(self):
        try:
            with socket.create_connection(("127.0.0.1", self.ssh_port), timeout=0.2):
                return True
        except OSError:
            return False

    def close_ssh_masters(self):
        for control in (self.local / "delux").glob("*/*"):
            if control.is_socket():
                self.run(self.bin / "ssh", "-S", control, "-O", "exit", "group-fixture", check=False)

    def pause_ssh(self):
        self.sshd.terminate()
        self.sshd.wait(timeout=5)
        self.close_ssh_masters()
        self.wait("private loopback SSH listener stopped", lambda: not self.ssh_listening())
        result = self.run(self.bin / "ssh", "-o", "ConnectTimeout=2", "group-fixture", "true",
                          check=False)
        require(result.returncode != 0 and "Connection refused" in result.stderr,
                "private remote is still reachable after stopping its listener")

    def identities(self):
        return [self.control(server, "list-panes", "-a", "-F",
                             "#{session_name}:#{session_id}:#{pane_id}:#{pane_pid}:#{pane_dead}").stdout
                for server in self.sockets]

    def launch(self):
        command = ["/usr/bin/env", "-u", "TMUX", "-u", "TMUX_PANE",
                   str(self.binary), "--host", "group-fixture"]
        if self.picker_started:
            self.control(self.viewer, "respawn-pane", "-k", "-t", "picker:0.0", *command)
        else:
            self.run(self.tmux, "-S", self.viewer, "-f", self.config,
                     "new-session", "-d", "-s", "picker", "-x", "120", "-y", "40", *command)
            self.picker_started = True
        self.wait("live picker inventory", lambda: all(name in self.screen() for name in ("beta", "gamma")))
        self.wait("picker discovery settled", self.inventory_settled)
        self.snapshot("ready")

    def inventory_settled(self):
        screen = self.screen().lower()
        return "probing" not in screen and "discovering" not in screen

    def screen(self):
        return self.control(self.viewer, "capture-pane", "-p", "-t", "picker:0.0").stdout

    def snapshot(self, name):
        if self.picker_started:
            result = self.control(self.viewer, "capture-pane", "-p", "-t", "picker:0.0", check=False)
            (self.evidence / f"{name}.txt").write_text(result.stdout)
            ansi = self.control(self.viewer, "capture-pane", "-p", "-e", "-t", "picker:0.0", check=False)
            (self.evidence / f"{name}.ansi").write_text(ansi.stdout)

    def keys(self, *keys):
        self.record("keys", keys=keys)
        for key in keys:
            self.control(self.viewer, "send-keys", "-t", "picker:0.0", key)

    def text(self, text):
        self.record("text-input", text=text)
        self.control(self.viewer, "send-keys", "-t", "picker:0.0", "-l", text)

    def sidebar_rows(self):
        rows = []
        for index, line in enumerate(self.screen().splitlines(), 1):
            if line.startswith("╰"):
                break
            if "│" in line:
                rows.append((index, line.split("│", 2)[1]))
        return rows

    def click_at(self, column, row, label=""):
        self.record("mouse-click", label=label, column=column, row=row)
        self.control(self.viewer, "send-keys", "-t", "picker:0.0", "-l",
                     f"\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m")

    def click_sidebar(self, label, occurrence=0):
        rows = [index for index, text in self.sidebar_rows() if label in text]
        require(0 <= occurrence < len(rows), f"no visible sidebar action {label}")
        self.click_at(5, rows[occurrence], label)

    def catalog(self):
        return json.loads(self.group_path.read_text()) if self.group_path.exists() else {}

    def clear_filter(self):
        def filtered():
            return any(line.startswith("/") for line in self.screen().splitlines())
        if filtered():
            self.keys("Escape")
            self.wait("filter cleared", lambda: not filtered())

    def find(self, query):
        self.clear_filter()
        self.keys("/")
        self.wait("filter input focused", lambda: "type to filter" in self.screen())
        self.text(query)
        self.wait("filter query rendered", lambda:
                  any(line.rstrip("▏") == f"/{query}" for line in self.screen().splitlines()))
        self.keys("Enter")
        self.wait("filter input accepted", lambda: "type to filter" not in self.screen())
        self.keys("Home")

    def select_session(self, name):
        self.find(name)
        if any(name in sessions for sessions in self.catalog().get("memberships", {}).values()):
            self.keys("Down")
        self.wait("session row selected", lambda:
                  any("❯" in line and name in line for line in self.screen().splitlines()))

    def group_id(self, name):
        return next(group["id"] for group in self.catalog().get("groups", []) if group["name"] == name)

    def assigned(self, computer, session):
        return self.catalog().get("memberships", {}).get(computer, {}).get(session)

    def sidebar(self):
        return [text.strip().removeprefix("❯").strip() for _, text in self.sidebar_rows()]

    def unified_sections(self, attention=False):
        rows = self.sidebar()
        labels = (["Needs input", "Pinned sessions"] if attention else []) + [
            "Groups", "+ New group…", "Computers"]
        positions = [next((i for i, row in enumerate(rows) if row.startswith(label)), -1)
                     for label in labels]
        return all(index >= 0 for index in positions) and positions == sorted(set(positions))

    def trailing_actions(self):
        rows = self.sidebar()
        computers = next((i for i, row in enumerate(rows) if row == "Computers"), -1)
        new_group = next((i for i, row in enumerate(rows) if row == "+ New group…"), -1)
        if computers < 0 or new_group < 0:
            return False
        groups = self.catalog().get("groups", [])
        if groups:
            if not all(any(group["name"] in row for row in rows[:new_group]) for group in groups):
                return False
        elif new_group == 0 or rows[new_group - 1] != "Groups":
            return False
        actions = [i for i in range(computers + 1, len(rows)) if rows[i] == "+ New session…"]
        return (len(actions) == 2 and not any(rows[new_group + 1:computers])
                and all(any(name in rows[i - 1] for name in ("alpha", "beta", "gamma"))
                        for i in actions))

    def exercise_groups(self):
        original_preferences = self.state_path.read_bytes() if self.state_path.exists() else None
        self.wait("groups and computers share Browse", self.unified_sections)
        self.wait("each ready computer offers session creation", lambda:
                  sum("+ New session…" in row for row in self.sidebar()) == 2)
        self.wait("creation actions follow live items", self.trailing_actions)
        self.keys("Home", "Enter")
        self.wait("create group row opens name input", lambda:
                  "Create group" in self.screen() and "Name:" in self.screen())
        self.text("Multiples")
        self.keys("Enter")
        self.wait("empty group saved from Browse action", lambda:
                  any(group["name"] == "Multiples" for group in self.catalog().get("groups", [])))
        require(self.identities() == self.original, "creating a group created or changed sessions")
        self.select_session("alpha")
        self.keys("Space", "Down", "Space", "m", "Home", "Down", "Enter")
        self.wait("cross-computer bulk assignment", lambda:
                  self.assigned("local", "alpha") is not None and
                  self.assigned("local", "alpha") == self.assigned("group-fixture", "alpha"))
        multiples = self.group_id("Multiples")
        self.select_session("beta")
        self.keys("m", "n")
        self.wait("second group name input", lambda:
                  "Create group" in self.screen() and "Name:" in self.screen())
        self.text("Parity")
        self.keys("Enter")
        self.wait("second group created", lambda: self.assigned("local", "beta") is not None)
        parity = self.group_id("Parity")
        require(parity != multiples, "different groups reused an identity")
        self.select_session("gamma")
        self.keys("m", "Home", "Down", "Down", "Enter")
        self.wait("remote session assigned to existing group", lambda:
                  self.assigned("group-fixture", "gamma") == parity)
        self.clear_filter()
        self.wait("groups above all computers", self.unified_sections)
        self.wait("grouped sessions also appear under computers", lambda:
                  sum("alpha" in row for row in self.sidebar()) == 4)
        self.wait("new group follows every group and child", self.trailing_actions)
        self.snapshot("cross-computer-groups")
        self.keys("Home", "Enter")
        self.wait("collapse preference saved", lambda: multiples in self.catalog()["collapsed"])
        self.wait("collapse keeps both computer copies visible", lambda:
                  sum("alpha" in row for row in self.sidebar()) == 2)
        self.snapshot("collapsed")
        self.find("Multiples")
        self.wait("group-name search reveals collapsed children and computer copies", lambda:
                  sum("alpha" in row for row in self.sidebar()) == 4)
        require(multiples in self.catalog()["collapsed"], "filter changed collapse preference")
        self.snapshot("group-search")
        self.clear_filter()
        self.quit()
        self.launch()
        require(multiples in self.catalog()["collapsed"], "restart lost collapse preference")
        require(self.assigned("local", "alpha") == multiples and
                self.assigned("group-fixture", "alpha") == multiples, "restart lost membership")
        self.snapshot("restart-groups")
        self.keys("Home", "Enter")
        self.wait("group expanded", lambda: multiples not in self.catalog()["collapsed"])
        self.select_session("beta")
        self.keys("m", "Home", "Down", "Down", "r", "C-u")
        self.wait("rename input focused", lambda: "Rename group" in self.screen())
        self.text("Parity labs")
        self.keys("Enter")
        self.wait("rename saved", lambda: any(group["name"] == "Parity labs"
                  for group in self.catalog()["groups"]))
        require(self.group_id("Parity labs") == parity, "rename changed group identity")
        require(self.assigned("group-fixture", "gamma") == parity, "rename lost remote membership")
        self.clear_filter()
        self.wait("renamed group remains above computers", self.unified_sections)
        self.snapshot("unified-browse")
        self.quit()
        self.launch()
        self.wait("restart retains unified Browse", self.unified_sections)
        require("layout" not in self.catalog() and "ungrouped_collapsed" not in self.catalog(),
                "catalog retained obsolete layout preferences")
        self.find("Parity labs")
        self.keys("n")
        self.wait("group heading requests the missing computer", lambda:
                  "choose computer" in self.screen())
        self.keys("Home", "Enter")
        self.wait("group heading preselects its group in the form", lambda:
                  "Directory" in self.screen() and "(•) Parity labs" in self.screen())
        self.snapshot("group-context-creation")
        self.keys("Escape")
        self.wait("contextual creation cancelled", lambda: "[ Create session ]" not in self.screen())
        require(self.identities() == self.original, "cancelled contextual creation changed sessions")
        self.select_session("beta")
        self.keys("n")
        self.wait("session shortcut opens form directly", lambda:
                  "Directory" in self.screen() and "Start" in self.screen()
                  and "Ungrouped" in self.screen())
        require("choose group" not in self.screen() and "choose computer" not in self.screen(),
                "session shortcut inserted a prerequisite chooser")
        self.snapshot("direct-creation-form")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.wait("compact creation form", lambda:
                  len(self.screen().splitlines()) == 24 and "Ungrouped" in self.screen()
                  and "Create session" in self.screen())
        self.snapshot("creation-80x24")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "120", "-y", "40")
        self.wait("full creation form restored", lambda: len(self.screen().splitlines()) == 40)
        self.keys("Escape")
        self.wait("creation cancelled", lambda: "[ Create session ]" not in self.screen())
        require(self.identities() == self.original, "cancelled creation changed sessions")
        self.keys("n")
        self.wait("creation form reopened", lambda: "Directory" in self.screen() and "Start" in self.screen())
        self.text("group-created")
        self.keys("Enter", "C-u")
        self.text(str(self.local / "home"))
        self.keys("Enter", "Down", "Down", "Enter")
        self.wait("optional group selected in the form", lambda: "(•) Parity labs" in self.screen())
        self.snapshot("creation-group-selected")
        self.keys("Enter", "Down", "Enter")
        self.wait("created session assigned to selected group", lambda:
                  self.assigned("local", "group-created") == parity)
        require("group-created:" in self.identities()[0], "created session is not on chosen computer")
        self.wait("created session attached", lambda: self.control(
            self.sockets[0], "display-message", "-p", "-t", "group-created",
            "#{session_attached}").stdout.strip() == "1")
        self.keys("BTab")
        self.snapshot("created-session")
        self.clear_filter()
        self.select_session("beta")
        self.keys("m", "Home", "Down", "Down", "d")
        self.snapshot("delete-confirmation")
        self.keys("y")
        self.wait("group deleted without sessions", lambda:
                  all(group["id"] != parity for group in self.catalog()["groups"]))
        require(self.assigned("local", "beta") is None and
                self.assigned("group-fixture", "gamma") is None and
                self.assigned("local", "group-created") is None, "delete retained memberships")
        self.clear_filter()
        self.snapshot("deleted-group")
        self.select_session("gamma")
        self.clear_filter()
        self.click_sidebar("+ New session…", occurrence=1)
        self.wait("computer action opens form directly", lambda:
                  "Directory" in self.screen() and "Start" in self.screen()
                  and "Ungrouped" in self.screen())
        require("choose group" not in self.screen() and "choose computer" not in self.screen(),
                "computer action inserted a prerequisite chooser")
        self.snapshot("clicked-computer-creation")
        self.text("computer-created")
        self.keys("Enter", "C-u")
        self.text(str(self.remote / "home"))
        self.keys("Enter", "Enter", "Enter", "Down", "Enter")
        self.wait("computer action creates on its remote computer", lambda:
                  "computer-created:" in self.identities()[1])
        require("computer-created:" not in self.identities()[0],
                "remote computer action created a local session")
        require(self.assigned("group-fixture", "computer-created") is None,
                "computer creation ignored the Ungrouped choice")
        self.wait("computer-created session attached", lambda: self.control(
            self.sockets[1], "display-message", "-p", "-t", "computer-created",
            "#{session_attached}").stdout.strip() == "1")
        self.keys("BTab")
        self.snapshot("computer-created-session")
        self.keys("Home")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.wait("narrow picker redraw", lambda: len(self.screen().splitlines()) == 24)
        self.snapshot("narrow-groups")
        self.quit()
        current_preferences = self.state_path.read_bytes() if self.state_path.exists() else None
        require(current_preferences == original_preferences, "group changes rewrote legacy preferences")
        shutil.copyfile(self.group_path, self.evidence / "final-groups.json")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "120", "-y", "40")
        self.launch()
        self.select_session("alpha")
        self.keys("f")
        self.clear_filter()
        self.control(self.sockets[0], "set-option", "-p", "-t", "beta:0.0",
                     "@agent_status", f"waiting {int(time.time())}")
        self.keys("r", "Home")
        self.wait("Needs input, pins, groups, and computers in one list",
                  lambda: self.unified_sections(attention=True))
        self.snapshot("all-browse-sections")
        expected_pin = {"computer": "local", "session": "alpha"}
        def pins():
            return json.loads(self.state_path.read_text())["pins"]
        require(expected_pin in pins(), "pin action did not save the local session")
        shutil.copyfile(self.state_path, self.evidence / "pinned-state.json")
        self.control(self.sockets[0], "set-option", "-p", "-u", "-t", "beta:0.0", "@agent_status")
        self.quit()
        self.launch()
        self.wait("saved pin rendered after restart", lambda: "Pinned sessions" in self.sidebar())
        require(expected_pin in pins(), "pin lost on restart")
        self.snapshot("pin-restart")
        self.select_session("alpha")
        self.keys("f")
        self.clear_filter()
        self.wait("unpin removes saved shortcut and section", lambda:
                  expected_pin not in pins() and "Pinned sessions" not in self.sidebar())
        shutil.copyfile(self.state_path, self.evidence / "unpinned-state.json")
        self.snapshot("unpinned")
        self.quit()
        self.record("group-journey-passed", group_ids=[multiples, parity])

    def saved_pins(self):
        if not self.state_path.exists():
            return []
        return json.loads(self.state_path.read_text()).get("pins", [])

    def remote_work(self):
        if not self.continuity_path.exists():
            return []
        return [work for work in json.loads(self.continuity_path.read_text())["work"]
                if work["host"]["key"] == "group-fixture"]

    def remote_work_identities(self):
        return sorted((work["name"], json.dumps(work["host"], sort_keys=True),
                       json.dumps(work["id"], sort_keys=True),
                       json.dumps(work["runtime"], sort_keys=True)) for work in self.remote_work())

    def select_remote_session(self, name):
        self.find("group-fixture")
        matches = [(index, row) for index, row in self.sidebar_rows()
                   if re.search(rf"\b{re.escape(name)}\b", row)]
        require(matches, f"remote {name} is not visible in the host-filtered list")
        index, row = matches[-1]
        if "❯" not in row:
            self.click_at(5, index, f"remote {name}")
        self.wait(f"remote {name} selected without attaching", lambda:
                  any(row_index == index and "❯" in text
                      for row_index, text in self.sidebar_rows()))

    def top_rows(self):
        rows = self.sidebar()
        end = next((index for index, row in enumerate(rows)
                    if row in ("Computers", "Other computers")), len(rows))
        return rows[:end]

    def reconnect_counts(self):
        return [int(match[1]) for row in self.top_rows()
                if (match := re.search(r"\b(\d+) saved(?: sessions?)?\b", row))]

    def wait_sign_in(self):
        self.wait("reconnect opens the existing remote username prompt", lambda:
                  f"Remote username: {self.ssh_user}" in self.screen()
                  and "group-fixture" in self.screen()
                  and "Reading SSH settings" not in self.screen())

    def exercise_reconnect(self):
        group_name = "Reconnect lab"
        expected_pins = [{"computer": "group-fixture", "session": name}
                         for name in ("alpha", "gamma")]
        for name, pin in zip(("alpha", "gamma"), expected_pins):
            self.select_remote_session(name)
            self.keys("f")
            self.wait(f"remote {name} pinned through the picker", lambda pin=pin:
                      pin in self.saved_pins())
            self.keys("Space")
        self.keys("m")
        self.wait("both remote sessions selected for grouping", lambda:
                  "Groups · 2 selected" in self.screen())
        self.keys("n")
        self.wait("reconnect group name input", lambda:
                  "Create group" in self.screen() and "Name:" in self.screen())
        self.text(group_name)
        self.keys("Enter")
        self.wait("remote pair assigned to the UI-created group", lambda:
                  any(group["name"] == group_name for group in self.catalog().get("groups", []))
                  and all(self.assigned("group-fixture", name) == self.group_id(group_name)
                          for name in ("alpha", "gamma")))
        group = self.group_id(group_name)
        self.clear_filter()
        self.wait("real discovery persisted both remote observations", lambda:
                  {"alpha", "gamma"} <= {work["name"] for work in self.remote_work()})
        before_sessions = self.identities()
        before_work = self.remote_work_identities()
        before_groups = self.catalog()
        before_state = json.loads(self.state_path.read_text())
        self.snapshot("reconnect-live")
        self.quit()
        self.launch()
        require(self.catalog() == before_groups, "restart changed reconnect group metadata")
        require(json.loads(self.state_path.read_text()) == before_state,
                "restart changed saved pins")
        self.pause_ssh()
        require(self.identities() == before_sessions, "SSH outage changed tmux identities")
        self.keys("r")
        self.wait("offline pins and group each aggregate two saved sessions", lambda:
                  self.inventory_settled() and self.reconnect_counts() == [2, 2])
        self.click_sidebar("Session history")
        self.wait("expanded history retains both individual cached observations", lambda:
                  all(any(f"Cached · {name}" in row for row in self.sidebar()[len(self.top_rows()):])
                      for name in ("alpha", "gamma")))
        self.find("group-fixture")
        self.wait("host search retains both reconnect summaries", lambda:
                  self.reconnect_counts() == [2, 2])
        require(not any(re.search(r"\b(alpha|gamma)\b", row) for row in self.top_rows()),
                "individual cached remote sessions leaked into Pins or Groups")
        rows = self.sidebar()
        history = rows[len(self.top_rows()):]
        require(all(any(name in row for row in history) for name in ("alpha", "gamma")),
                "filtered computer history lost detailed remote observations")
        self.snapshot("reconnect-offline")
        self.find("gamma")
        self.wait("member-name search counts only its matching saved session", lambda:
                  self.reconnect_counts() == [1, 1])
        require(not any(re.search(r"\b(alpha|gamma)\b", row) for row in self.top_rows()),
                "member-name search exposed individual cached rows in top sections")
        self.snapshot("reconnect-member-search")
        self.find(group_name)
        self.wait("group-name search retains both matching members", lambda:
                  self.reconnect_counts() == [2, 2])
        self.snapshot("reconnect-group-search")
        self.clear_filter()
        self.click_sidebar(group_name)
        self.wait("offline group collapse saved", lambda: group in self.catalog()["collapsed"])
        self.wait("collapsed group hides only its own summary", lambda:
                  self.reconnect_counts() == [2])
        self.find(group_name)
        self.wait("group search temporarily reveals collapsed reconnect members", lambda:
                  self.reconnect_counts() == [2, 2])
        require(group in self.catalog()["collapsed"], "search rewrote group collapse preference")
        self.clear_filter()
        self.click_sidebar(group_name)
        self.wait("offline group expansion saved", lambda: group not in self.catalog()["collapsed"])
        self.find("group-fixture")
        self.keys("Home")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "80", "-y", "24")
        self.wait("compact reconnect summaries retain count, destination, and action", lambda:
                  len(self.screen().splitlines()) == 24 and self.reconnect_counts() == [2, 2]
                  and "group-fixture" in self.screen() and "reconnect" in self.screen().lower()
                  and "enter" in self.screen().lower())
        require(all("group-fixture" in row for row in self.top_rows()
                    if re.search(r"\b2 saved(?: sessions?)?\b", row)),
                "compact summary truncated its destination")
        screen = self.screen().lower()
        require(any(word in screen for word in ("unknown", "unverified", "not verified", "not live")),
                "compact reconnect preview does not explain unknown session liveness")
        footer = screen.splitlines()[-1]
        require(not re.search(r"\b(pin|unpin|end|mark)\b", footer),
                "aggregate footer advertises individual-session actions")
        self.snapshot("reconnect-80x24")
        self.control(self.viewer, "resize-window", "-t", "picker:0", "-x", "120", "-y", "40")
        self.wait("full reconnect list restored", lambda: len(self.screen().splitlines()) == 40)
        self.keys("f", "Space", "x", "m")
        self.wait("aggregate cannot be pinned, marked, or ended as a session", lambda:
                  "Groups · 0 selected" in self.screen())
        require(json.loads(self.state_path.read_text()) == before_state,
                "pinning a reconnect summary changed saved session pins")
        self.keys("Escape")
        self.wait("aggregate action check returns to Browse", lambda:
                  self.reconnect_counts() == [2, 2])
        self.keys("Home")
        summary_rows = [(index, row) for index, row in self.sidebar_rows()
                        if re.search(r"\b2 saved(?: sessions?)?\b", row)]
        require(len(summary_rows) == 2, "expected one summary in Pins and one in the group")
        group_row = summary_rows[1][0]
        self.click_at(5, group_row, "first click selects the group reconnect summary")
        self.wait("first summary click selects without opening sign-in", lambda:
                  any(index == group_row and "❯" in row for index, row in self.sidebar_rows())
                  and "Remote username:" not in self.screen())
        self.click_at(5, group_row, "second click reconnects")
        self.wait_sign_in()
        self.snapshot("reconnect-prompt")
        self.keys("Escape")
        self.wait("Escape cancels reconnect and retains selected group summary", lambda:
                  "Remote username:" not in self.screen() and self.reconnect_counts() == [2, 2]
                  and any(index == group_row and "❯" in row for index, row in self.sidebar_rows()))
        require(self.catalog() == before_groups, "cancelled reconnect changed group metadata")
        require(self.remote_work_identities() == before_work,
                "offline discovery discarded or replaced remote observations")
        self.keys("Tab")
        self.wait_sign_in()
        self.keys("Enter")
        self.wait("offline reconnect reports unreachable and retains both summaries", lambda:
                  "group-fixture: unreachable" in self.screen()
                  and "Remote username:" not in self.screen()
                  and self.reconnect_counts() == [2, 2])
        require(self.identities() == before_sessions, "failed reconnect changed tmux identities")
        self.snapshot("reconnect-failed")
        self.listen_ssh()
        self.keys("Home", "Enter")
        self.wait_sign_in()
        self.keys("Enter")
        self.wait("summary reconnect restores live sessions without auto-attaching", lambda:
                  "group-fixture is ready" in self.screen()
                  and "Remote username:" not in self.screen() and not self.reconnect_counts())
        self.clear_filter()
        self.wait("original remote pair returns to both Pins and its group", lambda:
                  all(sum(name in row for row in self.top_rows()) == 2
                      for name in ("alpha", "gamma")))
        require(self.identities() == before_sessions, "reconnect replaced a tmux session or pane")
        require(self.remote_work_identities() == before_work, "reconnect changed observed runtime identities")
        require(self.catalog() == before_groups, "reconnect changed group identities or memberships")
        require(json.loads(self.state_path.read_text()) == before_state, "reconnect changed saved pins")
        for server in self.sockets:
            require(all(line == "0" for line in self.control(
                server, "list-sessions", "-F", "#{session_attached}").stdout.splitlines()),
                "reconnect attached to a session without consent")
        self.snapshot("reconnect-restored")
        shutil.copyfile(self.group_path, self.evidence / "reconnect-groups.json")
        shutil.copyfile(self.state_path, self.evidence / "reconnect-pins.json")
        shutil.copyfile(self.continuity_path, self.evidence / "reconnect-continuity.json")
        self.record("reconnect-journey-passed", group=group, identities=before_work)
        self.quit()

    def quit(self):
        self.keys("q")
        self.wait("clean picker exit", lambda: self.control(
            self.viewer, "display-message", "-p", "-t", "picker:0.0", "#{pane_dead}:#{pane_dead_status}").stdout.strip() == "1:0")
        for before, after in zip(self.original, self.identities()):
            require(set(before.splitlines()) <= set(after.splitlines()),
                    "group operations changed an original fixture session")

    def cleanup(self):
        if self.picker_started:
            self.snapshot("cleanup")
        for server in [self.viewer, *self.sockets]:
            self.control(server, "kill-server", check=False)
        self.close_ssh_masters()
        if self.sshd is not None:
            self.sshd.terminate()
            self.sshd.wait(timeout=5)
        for server in [self.viewer, *self.sockets]:
            deadline = time.monotonic() + 5
            while True:
                with socket.socket(socket.AF_UNIX) as connection:
                    if connection.connect_ex(str(server)) != 0:
                        break
                require(time.monotonic() < deadline, f"private server survived: {server}")
                time.sleep(0.05)
        self.events.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--evidence", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--reconnect-only", action="store_true",
                      help="run only the saved-session reconnect continuation with UI-created groups")
    mode.add_argument("--groups-only", action="store_true",
                      help="run the original group creation, editing, and embedded-session journey")
    args = parser.parse_args()
    binary = args.binary.resolve()
    evidence = args.evidence.resolve()
    require(binary.is_file(), "build Delux before running this journey")
    evidence.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="dg-", dir="/tmp"))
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
        if not args.reconnect_only:
            journey.exercise_groups()
        if not args.groups_only:
            if not args.reconnect_only:
                journey.launch()
            journey.exercise_reconnect()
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
