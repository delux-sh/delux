"""Consumer-visible setup regressions; all files/process metadata are isolated."""

import base64
import hashlib
import importlib.util
import json
from pathlib import Path
import os
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("reporting_setup", Path(__file__).with_name("reporting_setup.py"))
setup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(setup)
PAYLOAD = setup.MARKER.decode() + "\nexport default function reporter() {}\n"
PAYLOADS = {"pi": PAYLOAD, "opencode": PAYLOAD}


class ReportingSetupTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.home = Path(self.directory.name).resolve()
        self.environment = {"HOME": str(self.home), "OMP_PROFILE": "work"}
        self.path = self.home / ".omp/profiles/work/agent/extensions/delux-agent-status.ts"
        self.version = "3.8"
        self.native_status = ""
        self.adapter_status = ""
        self.started = "100"
        self.agent = "omp"

    def command(self, args, env=None):
        if args[:2] == ["tmux", "list-panes"]:
            return "\t".join(["$0", "12", "%0", "10", "9", "11", self.version,
                              self.native_status, self.adapter_status]) + "\n"
        if args[:2] == ["tmux", "display-message"]:
            return "review\n"
        if args[:2] == ["ps", "-eo"]:
            return "10 1 sh\n20 10 " + self.agent + "\n"
        raise AssertionError(args)

    def process(self, pid):
        if pid == 10:
            return ["/bin/sh"], {"HOME": str(self.home)}, "99", str(self.home)
        return [self.agent], self.environment.copy(), self.started, str(self.home)

    def inspect(self):
        with patch.object(setup, "run", side_effect=self.command), patch.object(setup, "process_data", side_effect=self.process):
            return setup.inspect(PAYLOADS)

    def install(self, token):
        with patch.object(setup, "run", side_effect=self.command), patch.object(setup, "process_data", side_effect=self.process):
            return setup.install(PAYLOADS, token)

    def test_named_profile_install_is_read_only_until_explicit_action(self):
        report = self.inspect()
        target = report["targets"][0]
        self.assertFalse(self.path.exists())
        self.assertEqual((report["native"], target["profile"], target["state"]), (False, "work", "missing"))
        self.assertEqual(target["files"], [str(self.path)])
        self.assertEqual(target["action"], "install")
        receipt = self.install(target["token"])
        self.assertEqual(receipt["files"], [str(self.path)])
        self.assertEqual(self.path.read_text(), PAYLOAD)
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        installed = self.inspect()["targets"][0]
        self.assertEqual(installed["state"], "installed")
        self.assertIsNone(installed["token"])
        self.assertIsNone(installed["action"])

    def test_only_observed_status_confirms_reporting(self):
        self.path.parent.mkdir(parents=True)
        self.path.write_text(PAYLOAD)
        self.assertEqual(self.inspect()["targets"][0]["state"], "installed")
        self.adapter_status = "waiting 100"
        self.assertEqual(self.inspect()["targets"][0]["state"], "reporting")
        self.native_status = "idle"
        self.assertEqual(self.inspect()["targets"][0]["state"], "installed")
        self.native_status = "blocked"
        self.assertEqual(self.inspect()["targets"][0]["state"], "reporting")

    def test_native_capability_without_status_is_not_confirmation(self):
        self.version = "3.9"
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "native")
        self.assertIsNone(target["action"])
        self.assertFalse(self.path.exists())
        self.version = "3.8-custom"
        self.assertIsNone(self.inspect()["native"])

    def test_shell_without_status_is_not_told_to_install(self):
        self.agent = "sh"
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "unknown")
        self.assertIsNone(target["action"])
        self.assertEqual(target["files"], [])

    def _job_stat(self, pid, state, group, foreground, started="100", terminal=123):
        return (f"{pid} (omp worker) {state} 10 {group} 10 {terminal} {foreground} " +
                "0 " * 13 + started + "\n").encode()

    def test_stopped_sibling_does_not_hide_foreground_agent(self):
        processes = {10: (1, "sh"), 20: (10, "omp"), 30: (10, "omp"), 40: (30, "omp")}
        stats = {"/proc/20/stat": self._job_stat(20, "T", 20, 30),
                 "/proc/30/stat": self._job_stat(30, "S", 30, 30)}
        with patch.object(setup.sys, "platform", "linux"), \
                patch.object(setup, "process_data", side_effect=self.process), \
                patch.object(setup, "read_limited", side_effect=stats.__getitem__):
            candidate = setup.find_agent(10, processes)
        self.assertEqual(candidate[0], 30)
        self.assertEqual(candidate[4], self.started)

    def test_ambiguous_foreground_evidence_never_selects_an_agent(self):
        processes = {10: (1, "sh"), 20: (10, "omp"), 30: (10, "omp")}
        cases = {
            "two foreground agents": (self._job_stat(20, "S", 30, 30), self._job_stat(30, "S", 30, 30)),
            "no foreground agent": (self._job_stat(20, "S", 20, 10), self._job_stat(30, "S", 30, 10)),
            "foreground changed": (self._job_stat(20, "S", 20, 20), self._job_stat(30, "S", 30, 30)),
            "process replaced": (self._job_stat(20, "T", 20, 30), self._job_stat(30, "S", 30, 30, started="101")),
            "no terminal": (self._job_stat(20, "T", 20, 30), self._job_stat(30, "S", 30, -1, terminal=0)),
            "stopped foreground": (self._job_stat(20, "S", 20, 30), self._job_stat(30, "T", 30, 30)),
            "malformed identity": (b"gone", self._job_stat(30, "S", 30, 30)),
        }
        for name, values in cases.items():
            stats = dict(zip(("/proc/20/stat", "/proc/30/stat"), values))
            with self.subTest(name=name), patch.object(setup.sys, "platform", "linux"), \
                    patch.object(setup, "process_data", side_effect=self.process), \
                    patch.object(setup, "read_limited", side_effect=stats.__getitem__):
                with self.assertRaisesRegex(setup.SetupError, "no unique foreground agent"):
                    setup.find_agent(10, processes)

    def test_unreadable_sibling_never_becomes_unique_agent_evidence(self):
        processes = {10: (1, "sh"), 20: (10, "omp"), 30: (10, "omp")}

        def process(pid):
            if pid == 30:
                raise OSError("Process metadata unavailable")
            return self.process(pid)

        with patch.object(setup, "process_data", side_effect=process):
            with self.assertRaisesRegex(setup.SetupError, "Could not inspect all pane processes"):
                setup.find_agent(10, processes)

    def test_wide_process_tree_does_not_exceed_inspection_limit_or_select_partial_candidate(self):
        processes = {10: (1, "sh"), **{pid: (10, "omp") for pid in range(20, 620)}}
        with patch.object(setup, "process_data", side_effect=self.process) as process:
            with self.assertRaisesRegex(setup.SetupError, "process limit reached"):
                setup.find_agent(10, processes)
        self.assertEqual(process.call_count, 512)

    def test_foreground_profile_change_invalidates_installation_confirmation(self):
        active = 20

        def command(args, env=None):
            if args[:2] == ["ps", "-eo"]:
                return "10 1 sh\n20 10 omp\n30 10 omp\n"
            return self.command(args, env)

        def process(pid):
            argv, environment, started, cwd = self.process(pid)
            if pid == 30:
                environment["OMP_PROFILE"] = "other"
            return argv, environment, started, cwd

        def stat_data(path):
            pid = int(path.split("/")[2])
            return self._job_stat(pid, "S" if pid == active else "T", pid, active)

        with patch.object(setup.sys, "platform", "linux"), \
                patch.object(setup, "run", side_effect=command), \
                patch.object(setup, "process_data", side_effect=process), \
                patch.object(setup, "read_limited", side_effect=stat_data):
            target = setup.inspect(PAYLOADS)["targets"][0]
            self.assertEqual(target["profile"], "work")
            self.assertEqual(target["action"], "install")
            active = 30
            with self.assertRaisesRegex(setup.SetupError, "changed since inspection"):
                setup.install(PAYLOADS, target["token"])
        self.assertFalse((self.home / ".omp").exists())

    def test_process_restart_invalidates_confirmation(self):
        target = self.inspect()["targets"][0]
        self.started = "101"
        replacement = self.inspect()["targets"][0]
        self.assertNotEqual(target["id"], replacement["id"])
        with self.assertRaisesRegex(setup.SetupError, "changed since inspection"):
            self.install(target["token"])
        self.assertFalse(self.path.exists())

    def test_profile_change_invalidates_confirmation(self):
        token = self.inspect()["targets"][0]["token"]
        self.environment["OMP_PROFILE"] = "personal"
        with self.assertRaisesRegex(setup.SetupError, "changed since inspection"):
            self.install(token)
        self.assertFalse((self.home / ".omp").exists())

    def test_conflicting_file_after_inspection_is_not_overwritten(self):
        token = self.inspect()["targets"][0]["token"]
        self.path.parent.mkdir(parents=True)
        self.path.write_text("user-owned extension\n")
        with self.assertRaisesRegex(setup.SetupError, "changed since inspection"):
            self.install(token)
        self.assertEqual(self.path.read_text(), "user-owned extension\n")
        self.assertEqual(self.inspect()["targets"][0]["state"], "conflict")

    def test_changed_owned_reporter_is_not_overwritten(self):
        self.path.parent.mkdir(parents=True)
        old = setup.MARKER + b"\nold reporter\n"
        self.path.write_bytes(old)
        target = self.inspect()["targets"][0]
        self.assertEqual(target["action"], "update")
        self.path.write_bytes(old + b"concurrent edit\n")
        with self.assertRaises(setup.SetupError):
            self.install(target["token"])
        self.assertEqual(self.path.read_bytes(), old + b"concurrent edit\n")

    def test_owned_reporter_updates_without_leftover_temporary_files(self):
        self.path.parent.mkdir(parents=True)
        self.path.write_bytes(setup.MARKER + b"\nold reporter\n")
        self.install(self.inspect()["targets"][0]["token"])
        self.assertEqual(self.path.read_text(), PAYLOAD)
        self.assertEqual(list(self.path.parent.iterdir()), [self.path])

    def test_symlink_parent_is_refused(self):
        outside = self.home / "outside"
        outside.mkdir()
        (self.home / ".omp").symlink_to(outside, target_is_directory=True)
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "conflict")
        self.assertIsNone(target["token"])
        self.assertEqual(list(outside.iterdir()), [])

    def test_owned_profile_symlink_confirms_resolved_shared_file(self):
        shared = self.home / ".omp/agent"
        shared.mkdir(parents=True)
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        profile.symlink_to("../../agent", target_is_directory=True)
        target = self.inspect()["targets"][0]
        resolved = shared / "extensions/delux-agent-status.ts"
        self.assertEqual(target["files"], [str(resolved)])
        self.assertIn("other profiles sharing this directory", target["detail"])
        self.assertFalse(resolved.exists())
        self.install(target["token"])
        self.assertEqual(resolved.read_text(), PAYLOAD)
        self.assertTrue(profile.is_symlink())

    def test_profile_symlink_cannot_escape_root_or_chain(self):
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        outside = self.home / "outside"
        outside.mkdir()
        chained = self.home / ".omp/shared"
        chained.symlink_to(outside, target_is_directory=True)
        for destination in (outside, chained, self.home / ".omp"):
            with self.subTest(destination=destination):
                profile.symlink_to(destination, target_is_directory=True)
                target = self.inspect()["targets"][0]
                self.assertEqual(target["state"], "conflict")
                self.assertIsNone(target["token"])
                profile.unlink()
        self.assertEqual(list(outside.iterdir()), [])

    def test_profile_symlink_retarget_invalidates_confirmation(self):
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        first = self.home / ".omp/first"
        second = self.home / ".omp/second"
        first.mkdir()
        second.mkdir()
        profile.symlink_to(first, target_is_directory=True)
        token = self.inspect()["targets"][0]["token"]
        profile.unlink()
        profile.symlink_to(second, target_is_directory=True)
        with self.assertRaisesRegex(setup.SetupError, "changed since inspection"):
            self.install(token)
        self.assertEqual(list(first.iterdir()), [])
        self.assertEqual(list(second.iterdir()), [])

    def test_profile_symlink_retarget_after_reinspection_is_refused(self):
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        first = self.home / ".omp/first"
        second = self.home / ".omp/second"
        first.mkdir()
        second.mkdir()
        profile.symlink_to(first, target_is_directory=True)
        report = self.inspect()
        profile.unlink()
        profile.symlink_to(second, target_is_directory=True)
        with patch.object(setup, "inspect", return_value=report):
            with self.assertRaisesRegex(setup.SetupError, "symlink changed after confirmation"):
                setup.install(PAYLOADS, report["targets"][0]["token"])
        self.assertEqual(list(first.iterdir()), [])
        self.assertEqual(list(second.iterdir()), [])

    def test_profile_symlink_rejects_shared_writable_destination(self):
        shared = self.home / ".omp/agent"
        shared.mkdir(parents=True)
        shared.chmod(0o777)
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        profile.symlink_to(shared, target_is_directory=True)
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "conflict")
        self.assertIsNone(target["token"])
        self.assertEqual(list(shared.iterdir()), [])

    def test_profile_symlink_does_not_allow_symlink_reporter(self):
        shared = self.home / ".omp/agent/extensions"
        shared.mkdir(parents=True)
        original = self.home / "original"
        original.write_text(PAYLOAD)
        (shared / self.path.name).symlink_to(original)
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        profile.symlink_to(shared.parent, target_is_directory=True)
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "conflict")
        self.assertIsNone(target["token"])
        self.assertEqual(original.read_text(), PAYLOAD)

    def test_profile_symlink_parent_traversal_cannot_hide_an_external_link(self):
        profile = self.path.parent.parent
        profile.parent.mkdir(parents=True)
        outside = self.home / "outside"
        (outside / "nested").mkdir(parents=True)
        (profile.parent / "redirect").symlink_to(outside / "nested", target_is_directory=True)
        profile.symlink_to("redirect/../agent", target_is_directory=True)
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "conflict")
        self.assertIsNone(target["token"])
        self.assertIn(str(outside / "agent/extensions/delux-agent-status.ts"), target["detail"])
        self.assertFalse((outside / "agent").exists())

    def test_hardlinked_reporter_is_refused(self):
        self.path.parent.mkdir(parents=True)
        original = self.home / "original"
        original.write_text(PAYLOAD)
        os.link(original, self.path)
        target = self.inspect()["targets"][0]
        self.assertEqual(target["state"], "conflict")
        self.assertIsNone(target["action"])
        self.assertEqual(original.read_text(), PAYLOAD)

    def test_invalid_token_cannot_choose_an_arbitrary_path(self):
        forged = base64.urlsafe_b64encode(json.dumps({"path": str(self.home / "victim")}).encode()).decode()
        with self.assertRaises(setup.SetupError):
            self.install(forged)
        self.assertFalse((self.home / "victim").exists())

    def test_profile_precedence_and_default_override(self):
        cases = [
            ({"OMP_PROFILE": "work", "PI_CODING_AGENT_DIR": "/ignored"}, ".omp/profiles/work/agent", "work"),
            ({"OMP_PROFILE": "", "PI_PROFILE": "ignored"}, ".omp/agent", None),
            ({"OMP_PROFILE": " default ", "PI_PROFILE": "ignored"}, ".omp/agent", None),
            ({"PI_PROFILE": "legacy"}, ".omp/profiles/legacy/agent", "legacy"),
            ({"OMP_PROFILE": "work", "PI_CONFIG_DIR": "/custom"}, "custom/profiles/work/agent", "work"),
            ({"OMP_PROFILE": "default", "PI_CODING_AGENT_DIR": str(self.home / "override")}, "override", None),
            ({"OMP_PROFILE": "", "PI_PROFILE": "old", "PI_CODING_AGENT_DIR": str(self.home / ".omp/profiles/old/agent")}, ".omp/agent", None),
        ]
        for values, directory, profile in cases:
            with self.subTest(values=values):
                env = {"HOME": str(self.home), **values}
                path, actual_profile, _ = setup.target_path("omp", ["omp"], env, str(self.home))
                self.assertEqual(path, str(self.home / directory / "extensions/delux-agent-status.ts"))
                self.assertEqual(actual_profile, profile)

    def test_cli_profile_overrides_environment(self):
        path, profile, _ = setup.target_path("omp", ["omp", "--profile", "cli"], self.environment, str(self.home))
        self.assertEqual(profile, "cli")
        self.assertIn("/profiles/cli/", path)

    def test_invalid_profile_and_disabled_extensions_are_not_installable(self):
        for value in ("../other", "Bad", "con", "work.", "a" * 65):
            with self.subTest(profile=value), self.assertRaises(setup.SetupError):
                setup.target_path("omp", ["omp"], {"HOME": str(self.home), "OMP_PROFILE": value}, str(self.home))
        with self.assertRaisesRegex(setup.SetupError, "discovery is disabled"):
            setup.target_path("omp", ["omp", "--no-extensions"], self.environment, str(self.home))

    def test_descriptor_write_rechecks_confirmation_digest(self):
        self.path.parent.mkdir(parents=True)
        self.path.write_bytes(setup.MARKER + b"\nuser changed this\n")
        with self.assertRaisesRegex(setup.SetupError, "changed after inspection"):
            setup.install_adapter(str(self.path), PAYLOAD.encode(), hashlib.sha256(b"previous").hexdigest())
        self.assertIn(b"user changed this", self.path.read_bytes())


if __name__ == "__main__":
    unittest.main()
