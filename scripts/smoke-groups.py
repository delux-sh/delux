#!/usr/bin/env python3
"""Exercise session groups through a real picker and two isolated tmux servers.

One computer is local and one uses a private loopback OpenSSH server. Application
state is only read by this driver; all grouping and renaming use actual picker keys.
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


ESCAPE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))")
SGR = re.compile(r"\x1b\[([0-9;:]*)m")


def styled_cells(line):
    """(character, reversed, background) for each cell of a `capture-pane -e` line."""
    cells, reverse, background, position = [], False, None, 0
    for escape in ESCAPE.finditer(line):
        cells.extend((char, reverse, background) for char in line[position:escape.start()])
        position = escape.end()
        sgr = SGR.fullmatch(escape.group())
        params = sgr.group(1).split(";") if sgr else []
        while params:
            code = params.pop(0)
            if code in ("", "0"):
                reverse, background = False, None
            elif code in ("7", "27"):
                reverse = code == "7"
            elif code in ("38", "48"):
                extended = params[:1] + params[1:2 if params[:1] == ["5"] else 4]
                del params[:len(extended)]
                if code == "48":
                    background = ";".join(extended)
            elif code.startswith("48:"):
                background = code
            elif code == "49":
                background = None
            elif code.isdigit() and (40 <= int(code) <= 47 or 100 <= int(code) <= 107):
                background = code
    cells.extend((char, reverse, background) for char in line[position:])
    return cells


def painted(cells, border):
    """Cells drawn as the selection bar: reversed (default tint) or on a
    background other than their border's (tinted or inactive bar)."""
    return bool(cells) and all(reverse or background not in (None, border[2])
                               for _, reverse, background in cells)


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
            before = self.screen() if key == "Escape" else None
            self.control(self.viewer, "send-keys", "-t", "picker:0.0", key)
            if before is not None:
                # ESC and a key read together parse as Alt+key. Let the picker handle
                # ESC first; a no-op Escape changes nothing, so stop waiting after 2s.
                deadline = time.monotonic() + 2
                while self.screen() == before and time.monotonic() < deadline:
                    time.sleep(0.05)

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

    def styled_screen(self):
        capture = self.control(self.viewer, "capture-pane", "-p", "-e", "-t", "picker:0.0").stdout
        return [styled_cells(line) for line in capture.splitlines()]

    def selected_rows(self):
        """Sidebar rows drawn as the selection bar after their marker column."""
        rows = []
        for index, cells in enumerate(self.styled_screen(), 1):
            if cells and cells[0][0] == "╰":
                break
            borders = [column for column, (char, _, _) in enumerate(cells) if char == "│"]
            if not borders:
                continue
            left = borders[0]
            right = borders[1] if len(borders) > 1 else len(cells)
            if painted(cells[left + 2:right], cells[left]):
                rows.append((index, "".join(char for char, _, _ in cells[left + 1:right])))
        return rows

    def selected_panels(self):
        """Text of every `│`-bounded run of cells drawn entirely as the selection bar."""
        panels = []
        for cells in self.styled_screen():
            borders = [column for column, (char, _, _) in enumerate(cells) if char == "│"]
            panels.extend("".join(char for char, _, _ in cells[left + 1:right])
                          for left, right in zip(borders, borders[1:])
                          if painted(cells[left + 1:right], cells[left]))
        return panels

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

    def set_groups_enabled(self, enabled, key="Enter"):
        if self.catalog().get("enabled", False) == enabled:
            return
        self.keys("F2")
        self.wait("Experimental settings", lambda:
                  "Settings · Experimental" in self.screen()
                  and "Groups (experimental)" in self.screen())
        self.keys("Down", "Down", "Down", "Down")
        self.wait("fifth settings row selected", lambda:
                  any("Groups (experimental)" in panel for panel in self.selected_panels()))
        self.keys(key)
        checkbox = "[x]" if enabled else "[ ]"
        self.wait("Groups setting durably saved", lambda:
                  self.catalog().get("enabled") is enabled
                  and f"{checkbox} Groups (experimental)" in self.screen())
        self.snapshot("groups-enabled" if enabled else "groups-disabled")
        self.keys("Escape")
        self.wait("Experimental settings closed", lambda:
                  "Settings · Experimental" not in self.screen())

    def groups_hidden(self):
        rows = self.sidebar()
        screen = self.screen()
        footer = screen.lower().splitlines()[-1]
        return (not any(row.startswith("Groups") or "+ New group" in row for row in rows)
                and not any(group["name"] in row
                            for group in self.catalog().get("groups", []) for row in rows)
                and not re.search(r" · \d+ selected", screen.splitlines()[0])
                and not any(hint in footer for hint in ("m groups", "space mark", "m move")))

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
        selected = lambda: any(name in row for _, row in self.selected_rows())
        self.wait("filtered list selection rendered", lambda: bool(self.selected_rows()))
        if not selected():
            self.keys("Down")
        self.wait("session row selected", selected)

    def group_id(self, name):
        return next(group["id"] for group in self.catalog().get("groups", []) if group["name"] == name)

    def assigned(self, computer, session):
        return self.catalog().get("memberships", {}).get(computer, {}).get(session)

    def sidebar(self):
        return [text.strip() for _, text in self.sidebar_rows()]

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

    def exercise_experimental(self):
        require(not self.catalog().get("enabled", False), "clean start enabled Groups")
        self.wait("Groups hidden by default", self.groups_hidden)
        self.snapshot("experimental-default-off")
        original_catalog = self.group_path.read_bytes() if self.group_path.exists() else None
        self.select_session("beta")
        self.keys("m", "Space", "F1")
        self.wait("F1 works with Groups disabled", lambda: "Keyboard shortcuts" in self.screen())
        def help_scroll():
            match = re.search(r"Scroll (\d+)/(\d+)", self.screen())
            return int(match[1]) if match else 0
        self.keys("End")
        self.wait("help reaches its final shortcuts", lambda: help_scroll() > 1)
        last_page = help_scroll()
        self.keys("Home")
        self.wait("help returns to its first shortcuts", lambda: help_scroll() == 1)
        while True:
            page = help_scroll()
            require(not any(text in self.screen().lower()
                            for text in ("create group", "assign marked sessions", "for grouping",
                                         "group-name", "group deletion", "group (optional)")),
                    "disabled help advertises group actions")
            self.snapshot(f"experimental-off-help-{page}")
            if page == last_page:
                break
            self.keys("PageDown")
            self.wait("next disabled help page rendered", lambda: help_scroll() > page)
        self.keys("F1")
        self.wait("help closes with Groups disabled", lambda: "Keyboard shortcuts" not in self.screen())
        self.wait("disabled shortcuts do not mark sessions or reveal group controls", self.groups_hidden)
        require((self.group_path.read_bytes() if self.group_path.exists() else None) == original_catalog,
                "disabled group keys wrote the catalog")
        self.keys("n")
        self.wait("normal New session form while Groups disabled", lambda:
                  "Directory" in self.screen() and "Start" in self.screen())
        require("Group (optional)" not in self.screen() and "Ungrouped" not in self.screen(),
                "disabled Groups leaked into New session")
        self.snapshot("experimental-off-new-session")
        self.text("experimental-created")
        self.keys("Enter", "C-u")
        self.text(str(self.local / "home"))
        self.keys("Enter", "Enter", "Down", "Enter")
        self.wait("ordinary session created and attached while Groups disabled", lambda:
                  "experimental-created:" in self.identities()[0]
                  and self.control(self.sockets[0], "display-message", "-p",
                                   "-t", "experimental-created", "#{session_attached}").stdout.strip() == "1")
        self.keys("F6")
        self.wait("F6 expands while Groups disabled", lambda:
                  "Browse" not in self.screen() and "f6 restore sidebar" in self.screen())
        marker = self.root / "experimental-off-input"
        self.text(f"printf '%s\\n' groups-off > {shlex.quote(str(marker))}")
        self.keys("Enter")
        self.wait("expanded normal session owns input", lambda:
                  marker.exists() and marker.read_text() == "groups-off\n")
        shutil.copyfile(marker, self.evidence / marker.name)
        self.snapshot("experimental-off-expanded")
        self.keys("F6", "BTab")
        self.wait("normal Browse restored", lambda: "Browse" in self.screen())
        self.clear_filter()
        self.set_groups_enabled(True)
        require(self.catalog()["enabled"], "Enter did not enable Groups")
        self.wait("Groups visible after opt-in", self.unified_sections)
        group_name = "Experimental lab"
        self.select_session("beta")
        self.keys("f", "m", "n")
        self.wait("opted-in group creation", lambda: "Create group" in self.screen() and "Name:" in self.screen())
        self.text(group_name)
        self.keys("Enter")
        self.wait("local group assignment saved", lambda: self.assigned("local", "beta") is not None)
        group = self.group_id(group_name)
        self.select_session("gamma")
        self.keys("m", "Home", "Down", "Enter")
        self.wait("remote assignment saved", lambda: self.assigned("group-fixture", "gamma") == group)
        self.clear_filter()
        self.click_sidebar(group_name)
        self.wait("collapse saved before disable", lambda: group in self.catalog()["collapsed"])
        saved = self.catalog()
        sessions = self.identities()
        pins = self.saved_pins()
        require({"computer": "local", "session": "beta"} in pins, "real session pin was not saved")
        self.snapshot("experimental-on-collapsed")
        self.quit()
        self.launch()
        require(self.catalog() == saved, "restart lost enabled Groups or assignments")
        self.wait("enabled Groups render after restart", self.unified_sections)
        self.select_session("beta")
        self.keys("Enter")
        self.wait("grouped session attached", lambda: self.control(
            self.sockets[0], "display-message", "-p", "-t", "beta",
            "#{session_attached}").stdout.strip() == "1")
        self.keys("BTab", "Space")
        clients = self.control(self.sockets[0], "list-clients", "-F",
                               "#{client_pid}:#{client_tty}:#{session_name}").stdout
        work = self.remote_work_identities()
        self.set_groups_enabled(False, key="Space")
        self.wait("disabled Groups disappear immediately", self.groups_hidden)
        require(self.control(self.sockets[0], "list-clients", "-F",
                             "#{client_pid}:#{client_tty}:#{session_name}").stdout == clients,
                "disabling Groups disconnected or replaced the active terminal")
        expected = {**saved, "enabled": False}
        require(self.catalog() == expected, "disabling changed groups, memberships, or collapse")
        require(self.saved_pins() == pins, "disabling changed pins")
        require(self.remote_work_identities() == work, "disabling changed continuity identities")
        require(self.identities() == sessions, "disabling changed real tmux identities")
        self.select_session("gamma")
        self.keys("m", "Space", "F1")
        self.wait("disabled group keys leave help usable", lambda: "Keyboard shortcuts" in self.screen())
        self.keys("F1")
        self.wait("disabled group keys do not open a group dialog", lambda:
                  "Keyboard shortcuts" not in self.screen() and "Groups ·" not in self.screen())
        require(self.catalog() == expected, "disabled group actions mutated saved data")
        self.wait("disabled shortcuts leave no group selection markers", self.groups_hidden)
        self.keys("n")
        self.wait("disabled New session form with saved memberships", lambda:
                  "Directory" in self.screen() and "Start" in self.screen())
        require("Group (optional)" not in self.screen() and "Ungrouped" not in self.screen()
                and group_name not in self.screen(), "disabled form exposed saved groups")
        self.snapshot("experimental-disabled-new-session")
        self.keys("Escape")
        self.wait("disabled creation cancelled", lambda: "[ Create session ]" not in self.screen())
        self.find(group_name)
        require(not any("beta" in row or "gamma" in row for row in self.sidebar()),
                "disabled group-name search leaked memberships")
        self.snapshot("experimental-off-group-search")
        self.clear_filter()
        self.wait("pins remain available with Groups disabled", lambda: "Pinned sessions" in self.sidebar())
        self.snapshot("experimental-disabled-preserved")
        self.set_groups_enabled(True)
        self.select_session("gamma")
        self.keys("m", "Home", "Enter")
        self.wait("re-enabled action targets current selection, not old marks", lambda:
                  self.assigned("group-fixture", "gamma") is None)
        require(self.assigned("local", "beta") == group, "disable retained an old marked target")
        self.select_session("gamma")
        self.keys("m", "Home", "Down", "Enter")
        self.wait("remote assignment restored after mark isolation check", lambda:
                  self.assigned("group-fixture", "gamma") == group)
        require(self.catalog() == saved, "mark isolation check changed unrelated group metadata")
        self.set_groups_enabled(False)
        require(self.catalog() == expected, "second disable changed retained group metadata")
        self.quit()
        self.launch()
        require(self.catalog() == expected, "restart did not preserve disabled Groups data")
        self.wait("Groups stay hidden after restart", self.groups_hidden)
        require(self.identities() == sessions, "disabled restart replaced a session")
        require(self.saved_pins() == pins, "disabled restart lost pins")
        self.set_groups_enabled(True, key="Space")
        require(self.catalog() == saved, "re-enabling did not restore the exact saved catalog")
        self.wait("saved group sections restored", self.unified_sections)
        self.find(group_name)
        self.wait("restored collapsed assignments searchable", lambda:
                  all(any(name in row for row in self.sidebar()) for name in ("beta", "gamma")))
        require(group in self.catalog()["collapsed"], "restored search changed collapse")
        self.select_session("gamma")
        self.keys("m")
        self.wait("disable cleared previous marks", lambda: "Groups · 1 selected" in self.screen())
        self.keys("Escape")
        self.snapshot("experimental-reenabled")
        require(self.identities() == sessions, "Experimental lifecycle changed a tmux identity")
        require(not json.loads(self.state_path.read_text()).get("remember_workspaces", False),
                "Groups opt-in enabled workspace recording")
        require(all(not (base / "state/delux/workspaces").exists()
                    for base in (self.local, self.remote)), "Groups created workspace recordings")
        shutil.copyfile(self.group_path, self.evidence / "experimental-groups.json")
        shutil.copyfile(self.state_path, self.evidence / "experimental-pins.json")
        self.quit()
        self.record("experimental-lifecycle-passed", identities=sessions)

    def exercise_groups(self):
        self.set_groups_enabled(True)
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
        index = matches[-1][0]
        selected = lambda: any(row_index == index for row_index, _ in self.selected_rows())
        if not selected():
            self.click_at(5, index, f"remote {name}")
        self.wait(f"remote {name} selected without attaching", selected)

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
        self.set_groups_enabled(True)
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
        self.set_groups_enabled(False)
        self.wait("offline Pins retain their reconnect summary with Groups disabled", lambda:
                  self.reconnect_counts() == [2] and self.groups_hidden())
        require(self.catalog() == {**before_groups, "enabled": False},
                "disabling offline Groups changed its saved metadata")
        require(json.loads(self.state_path.read_text()) == before_state,
                "disabling offline Groups changed saved pins")
        self.snapshot("reconnect-groups-disabled")
        self.find(group_name)
        self.wait("disabled group-name filter cannot expose pinned reconnect members", lambda:
                  not self.reconnect_counts())
        self.find("group-fixture")
        self.set_groups_enabled(True, key="Space")
        self.wait("re-enabling restores both offline reconnect summaries", lambda:
                  self.reconnect_counts() == [2, 2])
        require(self.catalog() == before_groups, "offline toggle changed memberships or collapse")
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
                  any(index == group_row for index, _ in self.selected_rows())
                  and "Remote username:" not in self.screen())
        self.click_at(5, group_row, "second click reconnects")
        self.wait_sign_in()
        self.snapshot("reconnect-prompt")
        self.keys("Escape")
        self.wait("Escape cancels reconnect and retains selected group summary", lambda:
                  "Remote username:" not in self.screen() and self.reconnect_counts() == [2, 2]
                  and any(index == group_row for index, _ in self.selected_rows()))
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

    def lifetimes(self):
        """Every session and pane by tmux identity, without names."""
        return [sorted(self.control(server, "list-panes", "-a", "-F",
                                    "#{session_id}:#{session_created}:#{pane_id}:#{pane_pid}:"
                                    "#{pane_dead}").stdout.splitlines())
                for server in self.sockets]

    def session_names(self, index):
        # -u: the fixture's C locale would otherwise replace non-ASCII names.
        return dict(line.split(" ", 1) for line in self.run(
            self.tmux, "-u", "-N", "-S", self.sockets[index], "list-sessions", "-F",
            "#{session_id} #{session_name}").stdout.splitlines())

    def rename_selected(self, old, new):
        self.keys("R")
        self.wait(f"rename field for {old}", lambda:
                  f"Rename {old} on" in self.screen() and "enter rename" in self.screen())
        self.keys("C-u")
        self.text(new)
        self.keys("Enter")

    def selected_row(self, name):
        return any(name in row for _, row in self.selected_rows())

    def exercise_rename(self):
        self.set_groups_enabled(True)
        group_name = "Rename lab"
        self.select_remote_session("gamma")
        self.keys("f", "Space")
        self.select_session("beta")
        self.keys("f", "Space", "m")
        self.wait("both renamed targets selected for grouping", lambda:
                  "Groups · 2 selected" in self.screen())
        self.keys("n")
        self.wait("rename group name input", lambda: "Create group" in self.screen())
        self.text(group_name)
        self.keys("Enter")
        targets = (("local", "beta"), ("group-fixture", "gamma"))
        self.wait("pins and group saved through the picker", lambda:
                  any(group["name"] == group_name for group in self.catalog().get("groups", []))
                  and all({"computer": computer, "session": name} in self.saved_pins()
                          and self.assigned(computer, name) == self.group_id(group_name)
                          for computer, name in targets))
        group = self.group_id(group_name)
        lifetimes = self.lifetimes()
        names = [self.session_names(0), self.session_names(1)]
        self.snapshot("rename-before")

        # Local, Groups enabled, with tmux format, quote, separator and Unicode text.
        local = "beta #{pid}; it's \"ok\" 雪"
        self.select_session("beta")
        self.rename_selected("beta", local)
        self.wait("local session renamed in place", lambda:
                  self.session_names(0) == {**names[0], next(
                      key for key, value in names[0].items() if value == "beta"): local})
        self.wait("local pin and group follow the new name and the selection", lambda:
                  {"computer": "local", "session": local} in self.saved_pins()
                  and {"computer": "local", "session": "beta"} not in self.saved_pins()
                  and self.assigned("local", local) == group
                  and self.assigned("local", "beta") is None
                  and "Renamed beta to" in self.screen() and self.selected_row("beta #{"))
        require(self.lifetimes() == lifetimes, "local rename changed a tmux identity")
        self.snapshot("rename-local")

        # A duplicate is refused in the field and changes nothing.
        self.select_remote_session("alpha")
        self.rename_selected("alpha", "gamma")
        self.wait("duplicate refused inline", lambda: "already exists" in self.screen())
        require(self.session_names(1) == names[1], "duplicate rename changed remote names")
        self.snapshot("rename-duplicate")
        self.keys("Escape")
        self.wait("rename field cancelled", lambda: "Rename alpha on" not in self.screen())

        # Remote over loopback SSH, Groups disabled: the sidecar still follows.
        self.set_groups_enabled(False)
        remote = "gamma renamed"
        self.select_remote_session("gamma")
        self.rename_selected("gamma", remote)
        self.wait("remote session renamed in place", lambda:
                  sorted(self.session_names(1).values()) == ["alpha", remote])
        self.wait("remote pin and disabled group membership follow", lambda:
                  {"computer": "group-fixture", "session": remote} in self.saved_pins()
                  and {"computer": "group-fixture", "session": "gamma"} not in self.saved_pins()
                  and self.assigned("group-fixture", remote) == group
                  and self.assigned("group-fixture", "gamma") is None
                  and self.catalog().get("enabled") is False
                  and self.selected_row(remote))
        require(self.lifetimes() == lifetimes, "remote rename changed a tmux identity")
        self.wait("continuity keeps the runtime and observes the new name", lambda:
                  sorted(work["name"] for work in self.remote_work()) == ["alpha", remote])
        self.snapshot("rename-remote")
        self.original = self.identities()
        self.quit()
        self.launch()
        self.wait("renamed pins restored after restart without stale history", lambda:
                  "Pinned sessions" in self.sidebar()
                  and sum("★" in row for row in self.sidebar()) == 4
                  and any(remote in row for row in self.sidebar())
                  and any("beta #{pid}; it's" in row for row in self.sidebar())
                  and not any("Session history" in row for row in self.sidebar()))
        require(self.lifetimes() == lifetimes, "restart changed a tmux identity")
        shutil.copyfile(self.state_path, self.evidence / "rename-pins.json")
        shutil.copyfile(self.group_path, self.evidence / "rename-groups.json")
        self.snapshot("rename-restart")
        self.record("rename-journey-passed", group=group, lifetimes=lifetimes)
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
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--reconnect-only", action="store_true",
                      help="run only the saved-session reconnect continuation with UI-created groups")
    mode.add_argument("--groups-only", action="store_true",
                      help="run the original group creation, editing, and embedded-session journey")
    mode.add_argument("--experimental-only", action="store_true",
                      help="verify default-off, F2 opt-in, disable, restart, and restoration")
    mode.add_argument("--rename-only", action="store_true",
                      help="rename local and loopback SSH sessions with Shift-R; pins and groups follow")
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
        if args.experimental_only:
            journey.exercise_experimental()
        elif args.groups_only:
            journey.exercise_groups()
        elif args.rename_only:
            journey.exercise_rename()
        else:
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
