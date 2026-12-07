#!/usr/bin/env python3
"""Fast, isolated packaging checks; no Xcode, signing, or network access."""

import argparse
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import plistlib
import struct
import tempfile
import unittest
import zlib


spec = importlib.util.spec_from_file_location("ios_testflight", Path(__file__).with_name("ios-testflight.py"))
packaging = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packaging)


def plist(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(plistlib.dumps(value))


def png(path, color=2, transparency=False, width=1024):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    channels = {2: 3, 6: 4}[color]
    image = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, 1024, 8, color, 0, 0, 0))
    if transparency:
        image += chunk(b"tRNS", b"\x00" * 6)
    image += chunk(b"IDAT", zlib.compress(b"\x00" * (1024 * (1 + width * channels))))
    path.write_bytes(image + chunk(b"IEND", b""))


def macho(path, device=False, cpu=0x0100000C, platform=2, uuid=b"abcdefghijklmnop"):
    commands = struct.pack("<II", 0x1B, 24) + uuid
    if device:
        commands += struct.pack("<6I", 0x32, 24, platform, 0x110000, 0x110000, 0)
    header = struct.pack("<8I", 0xFEEDFACF, cpu, 0, 2 if device else 10,
                         2 if device else 1, len(commands), 0, 0)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(header + commands)


class PackagingTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.source = self.root / packaging.APP
        self.source.mkdir(parents=True)
        (self.root / "ios/project.yml").write_text(
            "settings:\n  PRODUCT_BUNDLE_IDENTIFIER: sh.delux.ios\n"
            "  MARKETING_VERSION: '0.1.0'\n  CURRENT_PROJECT_VERSION: '1'\n")
        plist(self.source / "Info.plist", {"NSBonjourServices": ["_ssh._tcp"]})
        self.export_options = {
            "method": "app-store-connect", "destination": "export", "signingStyle": "automatic",
            "manageAppVersionAndBuildNumber": False, "testFlightInternalTestingOnly": True,
            "uploadSymbols": True,
        }
        plist(self.root / "ios/ExportOptions.plist", self.export_options)
        self.privacy = {
            "NSPrivacyTracking": False,
            "NSPrivacyTrackingDomains": [],
            "NSPrivacyCollectedDataTypes": [],
            "NSPrivacyAccessedAPITypes": [{
                "NSPrivacyAccessedAPIType": "NSPrivacyAccessedAPICategoryUserDefaults",
                "NSPrivacyAccessedAPITypeReasons": ["CA92.1"],
            }],
        }
        plist(self.source / "PrivacyInfo.xcprivacy", self.privacy)
        for name, relative in packaging.RESOURCES.items():
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"fixture resource: {name}\n")
        catalog = self.source / "Assets.xcassets/AppIcon.appiconset"
        catalog.mkdir(parents=True)
        self.icon = catalog / "AppIcon.png"
        png(self.icon)
        (catalog / "Contents.json").write_text(json.dumps({
            "images": [{"filename": "AppIcon.png", "size": "1024x1024", "idiom": "universal"}],
        }))
        lock = self.root / packaging.LOCK
        lock.parent.mkdir(parents=True)
        lock.write_text(json.dumps({"version": 3, "pins": [
            {"identity": name, "state": {"revision": "a" * 40}}
            for name in ("swift-nio", "swift-nio-ssh", "swift-crypto", "swiftterm")
        ]}))
        self.archive = self.root / "Delux.xcarchive"
        self.app = self.archive / "Products/Applications/Delux.app"
        self.info = {
            "CFBundleIdentifier": "sh.delux.ios", "CFBundleShortVersionString": "0.1.0",
            "CFBundleVersion": "2", "CFBundlePackageType": "APPL", "CFBundleExecutable": "Delux",
            "DTPlatformName": "iphoneos", "CFBundleSupportedPlatforms": ["iPhoneOS"],
            "MinimumOSVersion": "17.0", "NSLocalNetworkUsageDescription": "Connect to SSH computers.",
            "NSBonjourServices": ["_ssh._tcp"],
        }
        plist(self.app / "Info.plist", self.info)
        plist(self.archive / "Info.plist", {"ApplicationProperties": {
            "ApplicationPath": "Applications/Delux.app",
            **{key: self.info[key] for key in ("CFBundleIdentifier", "CFBundleShortVersionString", "CFBundleVersion")},
        }})
        plist(self.app / "PrivacyInfo.xcprivacy", self.privacy)
        for name, relative in packaging.RESOURCES.items():
            (self.app / name).write_bytes((self.root / relative).read_bytes())
        macho(self.app / "Delux", device=True)
        self.dsym = self.archive / "dSYMs/Delux.app.dSYM/Contents/Resources/DWARF/Delux"
        macho(self.dsym)
        self.stderr = contextlib.redirect_stderr(io.StringIO())
        self.stderr.__enter__()
        self.addCleanup(self.stderr.__exit__, None, None, None)

    def validate_archive(self, **kwargs):
        return packaging.validate_archive(self.archive, self.root, **kwargs)

    def test_source_and_unsigned_archive_accept_complete_artifacts(self):
        packaging.validate_source(self.root)
        app, signed = self.validate_archive(expected_build="2")
        self.assertEqual(app, self.app)
        self.assertFalse(signed)

    def test_icon_rejects_alpha_transparency_and_wrong_dimensions(self):
        for options, message in (({"color": 6}, "alpha"), ({"transparency": True}, "tRNS"),
                                 ({"width": 512}, "1024")):
            with self.subTest(options=options):
                png(self.icon, **options)
                with self.assertRaisesRegex(packaging.PackagingError, message):
                    packaging.validate_source(self.root)

    def test_icon_rejects_corrupt_or_truncated_chunks(self):
        contents = self.icon.read_bytes()
        for contents in (contents[:-4], contents[:29] + b"\x00\x00\x00\x00" + contents[33:]):
            with self.subTest(size=len(contents)):
                self.icon.write_bytes(contents)
                with self.assertRaisesRegex(packaging.PackagingError, "truncated|checksum"):
                    packaging.validate_icon(self.icon)

    def test_privacy_rejects_missing_reasons_or_user_defaults(self):
        for accessed in ([], [{"NSPrivacyAccessedAPIType": "NSPrivacyAccessedAPICategoryUserDefaults",
                              "NSPrivacyAccessedAPITypeReasons": []}]):
            with self.subTest(accessed=accessed):
                self.privacy["NSPrivacyAccessedAPITypes"] = accessed
                plist(self.source / "PrivacyInfo.xcprivacy", self.privacy)
                with self.assertRaises(packaging.PackagingError):
                    packaging.validate_source(self.root)

    def test_privacy_rejects_nonboolean_tracking(self):
        self.privacy["NSPrivacyTracking"] = "false"
        plist(self.source / "PrivacyInfo.xcprivacy", self.privacy)
        with self.assertRaisesRegex(packaging.PackagingError, "boolean"):
            packaging.validate_source(self.root)

    def test_source_rejects_missing_notice(self):
        (self.root / packaging.RESOURCES["THIRD-PARTY-NOTICES.txt"]).unlink()
        with self.assertRaisesRegex(packaging.PackagingError, "missing/empty source resource"):
            packaging.validate_source(self.root)

    def test_source_rejects_unpinned_dependency(self):
        lock = self.root / packaging.LOCK
        value = json.loads(lock.read_text())
        value["pins"][0]["state"]["revision"] = "main"
        lock.write_text(json.dumps(value))
        with self.assertRaisesRegex(packaging.PackagingError, "not pinned"):
            packaging.validate_source(self.root)

    def test_source_rejects_upload_destination_and_hardcoded_team(self):
        for change in ({"destination": "upload"}, {"teamID": "ABCDEFGHIJ"},
                       {"manageAppVersionAndBuildNumber": True}, {"testFlightInternalTestingOnly": False}):
            with self.subTest(change=change):
                plist(self.root / "ios/ExportOptions.plist", {**self.export_options, **change})
                with self.assertRaises(packaging.PackagingError):
                    packaging.validate_source(self.root)

    def test_privacy_rejects_malformed_xml(self):
        (self.source / "PrivacyInfo.xcprivacy").write_text("<plist><dict>")
        with self.assertRaisesRegex(packaging.PackagingError, "invalid or missing plist"):
            packaging.validate_source(self.root)

    def test_archive_rejects_missing_or_changed_license(self):
        license_path = self.app / "LICENSE"
        license_path.unlink()
        with self.assertRaisesRegex(packaging.PackagingError, "missing resource: LICENSE"):
            self.validate_archive()
        license_path.write_text("wrong license")
        with self.assertRaisesRegex(packaging.PackagingError, "resource differs from source: LICENSE"):
            self.validate_archive()

    def test_archive_rejects_missing_notices(self):
        (self.app / "THIRD-PARTY-NOTICES.txt").unlink()
        with self.assertRaisesRegex(packaging.PackagingError, "missing resource: THIRD-PARTY"):
            self.validate_archive()

    def test_archive_rejects_mismatched_build_and_bundle_metadata(self):
        with self.assertRaisesRegex(packaging.PackagingError, "build number differs"):
            self.validate_archive(expected_build="3")
        self.info["CFBundleIdentifier"] = "sh.delux.other"
        plist(self.app / "Info.plist", self.info)
        with self.assertRaisesRegex(packaging.PackagingError, "CFBundleIdentifier"):
            self.validate_archive()

    def test_archive_rejects_simulator_metadata_or_executable(self):
        self.info["DTPlatformName"] = "iphonesimulator"
        plist(self.app / "Info.plist", self.info)
        with self.assertRaisesRegex(packaging.PackagingError, "DTPlatformName"):
            self.validate_archive()
        self.info["DTPlatformName"] = "iphoneos"
        plist(self.app / "Info.plist", self.info)
        macho(self.app / "Delux", device=True, platform=7)
        with self.assertRaisesRegex(packaging.PackagingError, "not built for an iOS device"):
            self.validate_archive()

    def test_archive_rejects_wrong_architecture(self):
        macho(self.app / "Delux", device=True, cpu=0x01000007)
        with self.assertRaisesRegex(packaging.PackagingError, "not arm64"):
            self.validate_archive()

    def test_archive_rejects_missing_or_mismatched_dsym(self):
        self.dsym.unlink()
        with self.assertRaisesRegex(packaging.PackagingError, "missing the app dSYM"):
            self.validate_archive()
        macho(self.dsym, uuid=b"0123456789abcdef")
        with self.assertRaisesRegex(packaging.PackagingError, "UUID mismatch"):
            self.validate_archive()

    def test_archive_rejects_changed_privacy_manifest(self):
        self.privacy["NSPrivacyTracking"] = True
        plist(self.app / "PrivacyInfo.xcprivacy", self.privacy)
        with self.assertRaisesRegex(packaging.PackagingError, "privacy manifest differs"):
            self.validate_archive()

    def test_unsigned_archive_cannot_be_exported(self):
        with self.assertRaisesRegex(packaging.PackagingError, "unsigned archive cannot be exported"):
            self.validate_archive(require_signed=True)

    def test_cli_rejects_invalid_build_numbers(self):
        for number in ("0", "01", "-1", "10000", "1.100", "1.01", "1.2.3.4", "2beta1", "1/2", ""):
            with self.subTest(number=number), self.assertRaises(SystemExit) as error:
                packaging.parser().parse_args([
                    "archive", "--unsigned", "--build-number=" + number,
                    "--output", str(self.root / "new-output"),
                ])
            self.assertEqual(error.exception.code, 2)

    def test_cli_requires_explicit_build_number(self):
        with self.assertRaises(SystemExit) as error:
            packaging.parser().parse_args(["archive", "--unsigned", "--output", str(self.root / "new")])
        self.assertEqual(error.exception.code, 2)

    def test_cli_rejects_existing_output_and_missing_parent(self):
        file = self.root / "existing-file"
        file.write_text("preserve me")
        symlink = self.root / "dangling-symlink"
        symlink.symlink_to(self.root / "absent")
        for path in (self.root, file, symlink, self.root / "absent/new"):
            with self.subTest(path=path), self.assertRaises(SystemExit) as error:
                packaging.parser().parse_args(["archive", "--unsigned", "--build-number", "2", "--output", str(path)])
            self.assertEqual(error.exception.code, 2)
        self.assertEqual(file.read_text(), "preserve me")

    def test_team_id_rejects_signing_settings_injection(self):
        for value in ("", "Personal Team", "123", "ABCDEFGHIJ CODE_SIGNING_ALLOWED=NO"):
            with self.subTest(value=value), self.assertRaises(argparse.ArgumentTypeError):
                packaging.team_id(value)


if __name__ == "__main__":
    unittest.main()
