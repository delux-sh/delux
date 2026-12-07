#!/usr/bin/env python3
"""Isolated notice-preservation and dependency-drift regression tests."""

import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest


SPEC = importlib.util.spec_from_file_location("ios_notices", Path(__file__).with_name("ios-notices.py"))
notices = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(notices)


class NoticeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def repository(self, files):
        checkout = self.root / "swift-nio"
        checkout.mkdir()
        subprocess.run(["git", "init", "--quiet", "--template=", str(checkout)], check=True)
        for name, text in files.items():
            path = checkout / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        subprocess.run(["git", "-C", str(checkout), "add", "."], check=True)
        subprocess.run([
            "git", "-C", str(checkout), "-c", "user.name=Notice Test",
            "-c", "user.email=notice-test@example.invalid", "-c", "commit.gpgsign=false",
            "-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "fixture",
        ], check=True)
        return checkout, notices.git(checkout, "rev-parse", "HEAD").strip()

    def nio_files(self):
        return {
            "LICENSE.txt": "Package license\n",
            "NOTICE.txt": "Package attribution\n",
            "Sources/CNIOLLHTTP/LICENSE": "Nested license © Example\nPermission is hereby granted.\n",
            "Sources/Example.c": "int first;\n/* Copyright 2026 Example\n * Redistribution and use permitted.\n */\nint last;\n",
        }

    def test_nested_license_and_nonleading_notice_are_preserved(self):
        files = self.nio_files()
        checkout, revision = self.repository(files)
        result = notices.package_notices("swift-nio", checkout, revision)
        self.assertIn(files["Sources/CNIOLLHTTP/LICENSE"], result)
        self.assertIn("/* Copyright 2026 Example\n * Redistribution and use permitted.\n */", result)
        self.assertNotIn("int first;", result)

    def test_missing_nested_notice_fails_instead_of_omitting_it(self):
        files = self.nio_files()
        del files["Sources/CNIOLLHTTP/LICENSE"]
        checkout, revision = self.repository(files)
        with self.assertRaisesRegex(notices.NoticeError, "missing required notice Sources/CNIOLLHTTP/LICENSE"):
            notices.package_notices("swift-nio", checkout, revision)

    def test_empty_nested_notice_fails(self):
        files = self.nio_files()
        files["Sources/CNIOLLHTTP/LICENSE"] = " \n"
        checkout, revision = self.repository(files)
        with self.assertRaisesRegex(notices.NoticeError, "empty notice Sources/CNIOLLHTTP/LICENSE"):
            notices.package_notices("swift-nio", checkout, revision)

    def test_revision_mismatch_fails(self):
        checkout, _ = self.repository(self.nio_files())
        with self.assertRaisesRegex(notices.NoticeError, "revision does not match"):
            notices.package_notices("swift-nio", checkout, "0" * 40)

    def test_deleted_or_modified_checkout_notice_fails(self):
        checkout, revision = self.repository(self.nio_files())
        (checkout / "NOTICE.txt").unlink()
        with self.assertRaisesRegex(notices.NoticeError, "modified or missing"):
            notices.package_notices("swift-nio", checkout, revision)

    def test_lock_version_revision_location_and_inventory_drift_fail(self):
        pins = [
            {"identity": identity, "kind": "remoteSourceControl", "location": location,
             "state": {"version": version, "revision": revision}}
            for identity, (version, revision, location) in notices.AUDITED_PINS.items()
        ]
        for mutation in ("version", "revision", "location", "removed", "duplicate"):
            changed = json.loads(json.dumps(pins))
            if mutation in ("version", "revision"):
                changed[0]["state"][mutation] = "changed"
            elif mutation == "location":
                changed[0]["location"] = "https://example.invalid/replacement"
            elif mutation == "removed":
                changed.pop()
            else:
                changed.append(changed[0])
            lock = self.root / "Package.resolved"
            lock.write_text(json.dumps({"pins": changed}), encoding="utf-8")
            with self.subTest(mutation=mutation):
                with self.assertRaisesRegex(notices.NoticeError, "differs from AUDITED_PINS"):
                    notices.load_pins(lock)

    def test_comment_permissions_and_final_line_survive(self):
        text = "// Copyright © 2026 Example\n//\n// Permission is hereby granted.\nint x;\n/* public domain */"
        self.assertEqual(list(notices.embedded_notices(text)), [
            "// Copyright © 2026 Example\n//\n// Permission is hereby granted.",
            "/* public domain */",
        ])


if __name__ == "__main__":
    unittest.main()
