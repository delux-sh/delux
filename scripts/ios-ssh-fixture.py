#!/usr/bin/env python3
"""Serve an isolated password SSH/tmux fixture for iOS Simulator smoke checks.

Run with `uv run --with paramiko==4.0.0 scripts/ios-ssh-fixture.py`.
The JSON startup record contains the temporary credentials and private root.
Only loopback listens. Ctrl-C closes clients and removes the private tmux server.
"""

import base64
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import secrets
import select
import shlex
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import termios
import threading

import paramiko


class Server(paramiko.ServerInterface):
    def __init__(self, password, env, root):
        self.password = password
        self.env = env
        self.root = root
        self.terminals = {}

    def get_allowed_auths(self, username):
        return "password"

    def check_auth_password(self, username, password):
        return (paramiko.AUTH_SUCCESSFUL if username == "fixture" and
                secrets.compare_digest(password, self.password) else paramiko.AUTH_FAILED)

    def check_channel_request(self, kind, chanid):
        return paramiko.OPEN_SUCCEEDED if kind == "session" else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_pty_request(self, channel, term, width, height, *args):
        self.terminals[channel.get_id()] = (width, height)
        return True

    def check_channel_window_change_request(self, channel, width, height, *args):
        state = self.terminals.get(channel.get_id())
        if isinstance(state, int):
            fcntl.ioctl(state, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
        return True

    def check_channel_exec_request(self, channel, command):
        threading.Thread(target=self.execute, args=(channel, command.decode()), daemon=True).start()
        return True

    def execute(self, channel, command):
        process = None
        master = None
        try:
            size = self.terminals.get(channel.get_id())
            if size:
                master, slave = pty.openpty()
                fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", size[1], size[0], 0, 0))
                process = subprocess.Popen(["/bin/sh", "-c", command], stdin=slave, stdout=slave,
                                           stderr=slave, env=self.env, cwd=self.root, start_new_session=True,
                                           preexec_fn=lambda: fcntl.ioctl(slave, termios.TIOCSCTTY, 0))
                os.close(slave)
                self.terminals[channel.get_id()] = master
                source = master
                sink = master
            else:
                process = subprocess.Popen(["/bin/sh", "-c", command], stdin=subprocess.PIPE,
                                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                           env=self.env, cwd=self.root, start_new_session=True)
                source = process.stdout.fileno()
                sink = process.stdin.fileno()
            input_open = True
            while not channel.closed:
                readable, _, _ = select.select([source, channel] if input_open else [source], [], [], 0.2)
                if source in readable:
                    try:
                        data = os.read(source, 65536)
                    except OSError:
                        break
                    if not data:
                        break
                    channel.sendall(data)
                if input_open and channel in readable:
                    data = channel.recv(65536)
                    if not data:
                        input_open = False
                        if master is None:
                            process.stdin.close()
                    else:
                        view = memoryview(data)
                        while view:
                            view = view[os.write(sink, view):]
            if process.poll() is None and channel.closed:
                if master is not None:
                    os.close(master)
                    master = None
                else:
                    process.stdin.close()
                process.terminate()
            channel.send_exit_status(process.wait(timeout=5))
        except (OSError, EOFError, subprocess.TimeoutExpired):
            if process and process.poll() is None:
                process.kill()
                process.wait()
        finally:
            self.terminals.pop(channel.get_id(), None)
            if master is not None:
                os.close(master)
            if process is not None:
                for pipe in (process.stdin, process.stdout):
                    if pipe is not None:
                        pipe.close()
            channel.close()


def interrupt(signum, frame):
    raise KeyboardInterrupt


def main():
    signal.signal(signal.SIGTERM, interrupt)
    tmux = shutil.which("tmux")
    if not tmux:
        raise SystemExit("tmux is required")
    with tempfile.TemporaryDirectory(prefix="delux-ios-", dir="/tmp") as directory:
        root = Path(directory)
        (root / "tmux").mkdir(mode=0o700)
        (root / "tmp").mkdir(mode=0o700)
        env = {"HOME": str(root), "PATH": str(Path(tmux).parent) + ":/usr/bin:/bin:/usr/sbin:/sbin",
               "TMUX_TMPDIR": str(root / "tmux"), "TMPDIR": str(root / "tmp"),
               "TERM": "xterm-256color", "LANG": "en_US.UTF-8", "PS1": "fixture> "}
        key_path = root / "host-key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key_path)], check=True)
        key = paramiko.Ed25519Key.from_private_key_file(str(key_path))
        fingerprint = "SHA256:" + base64.b64encode(hashlib.sha256(key.asbytes()).digest()).decode().rstrip("=")
        password = secrets.token_hex(12)
        clients = []
        advertisement = None
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            port = listener.getsockname()[1]
            subprocess.run([tmux, "-L", "default", "-f", "/dev/null", "new-session", "-d", "-s",
                            "attachment-check", "/bin/bash --noprofile --norc"], env=env, cwd=root, check=True)
            try:
                name = "Delux Fixture " + str(port)
                advertisement = subprocess.Popen(["dns-sd", "-P", name, "_ssh._tcp", "local.",
                                                  str(port), "delux-fixture.local.", "127.0.0.1"],
                                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                print(json.dumps({"name": name, "host": "127.0.0.1", "port": port, "username": "fixture",
                                  "password": password, "fingerprint": fingerprint, "root": str(root),
                                  "tmux": f"TMUX_TMPDIR={shlex.quote(env['TMUX_TMPDIR'])} {shlex.quote(tmux)} -L default"}), flush=True)
                while True:
                    connection, _ = listener.accept()
                    transport = paramiko.Transport(connection)
                    transport.add_server_key(key)
                    clients.append(transport)
                    server = Server(password, env, root)
                    def serve(transport=transport, server=server):
                        try:
                            transport.start_server(server=server)
                            channels = []
                            while transport.is_active():
                                channel = transport.accept(timeout=1)
                                channels = [item for item in channels if not item.closed]
                                if channel is not None:
                                    channels.append(channel)
                        except (EOFError, OSError, paramiko.SSHException):
                            transport.close()
                    threading.Thread(target=serve, daemon=True).start()
            except KeyboardInterrupt:
                pass
            finally:
                for transport in clients:
                    transport.close()
                if advertisement:
                    advertisement.terminate()
                    advertisement.wait()
                subprocess.run([tmux, "-L", "default", "kill-server"], env=env, check=False)


if __name__ == "__main__":
    main()
