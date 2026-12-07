#!/usr/bin/env python3
"""Local iOS packaging checks and archive/export preparation; never uploads."""

import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import struct
import subprocess
import sys
from xml.parsers.expat import ExpatError
import zlib


ROOT = Path(__file__).resolve().parents[1]
LOCK = Path("ios/Delux.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved")
APP = Path("ios/Delux")
RESOURCES = {
    "LICENSE": Path("LICENSE"),
    "THIRD-PARTY-NOTICES.txt": APP / "Legal/THIRD-PARTY-NOTICES.txt",
    "PRIVACY.txt": APP / "Legal/PRIVACY.txt",
    "reporting_setup.py": Path("adapters/reporting_setup.py"),
    "attention.py": Path("adapters/attention.py"),
    "delux-agent-status.ts": Path("adapters/pi/delux-agent-status.ts"),
    "delux-agent-status.js": Path("adapters/opencode/delux-agent-status.js"),
}
PACKAGE_FLAGS = ["-disableAutomaticPackageResolution",
                 "-onlyUsePackageVersionsFromResolvedFile", "-skipPackagePluginValidation"]


class PackagingError(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise PackagingError(message)


def build_number(value):
    # Conservative release CFBundleVersion syntax, without development suffixes.
    if not re.fullmatch(r"[1-9][0-9]{0,3}(?:\.(?:0|[1-9][0-9]?)){0,2}", value):
        raise argparse.ArgumentTypeError(
            "build number must be 1–9999, optionally followed by one or two .0–99 components")
    return value


def fresh_path(value):
    path = Path(value).expanduser().absolute()
    if path.exists() or path.is_symlink():
        raise argparse.ArgumentTypeError(f"output already exists (never overwritten): {path}")
    if not path.parent.is_dir():
        raise argparse.ArgumentTypeError(f"output parent must already be a directory: {path.parent}")
    return path


def team_id(value):
    if not re.fullmatch(r"[A-Z0-9]{10}", value):
        raise argparse.ArgumentTypeError("team ID must contain exactly 10 uppercase letters/digits")
    return value


def load_plist(path):
    try:
        with path.open("rb") as stream:
            value = plistlib.load(stream)
    except (OSError, ValueError, plistlib.InvalidFileException, ExpatError) as error:
        raise PackagingError(f"invalid or missing plist {path}: {error}") from error
    require(isinstance(value, dict), f"plist must contain a dictionary: {path}")
    return value


def validate_icon(path):
    """Check PNG chunks without image libraries, including palette transparency."""
    with path.open("rb") as stream:
        require(stream.read(8) == b"\x89PNG\r\n\x1a\n", f"not a PNG icon: {path}")
        first = True
        image_data = False
        while True:
            header = stream.read(8)
            require(len(header) == 8, f"truncated PNG icon: {path}")
            size, kind = struct.unpack(">I4s", header)
            require(size <= 16 * 1024 * 1024, f"oversized PNG chunk: {path}")
            data = stream.read(size)
            crc = stream.read(4)
            require(len(data) == size and len(crc) == 4, f"truncated PNG chunk: {path}")
            require(struct.unpack(">I", crc)[0] == zlib.crc32(data, zlib.crc32(kind)),
                    f"invalid PNG checksum: {path}")
            if first:
                require(kind == b"IHDR" and size == 13, f"missing PNG IHDR: {path}")
                width, height, depth, color, compression, filtering, interlace = struct.unpack(">IIBBBBB", data)
                require((width, height) == (1024, 1024), "AppIcon must be 1024×1024")
                require(color in (0, 2, 3), "AppIcon must not have an alpha channel")
                require(depth in (1, 2, 4, 8, 16) and compression == filtering == 0
                        and interlace in (0, 1), "invalid PNG IHDR encoding")
                first = False
            else:
                require(kind != b"IHDR", "duplicate PNG IHDR")
            require(kind != b"tRNS", "AppIcon must not contain PNG tRNS transparency")
            image_data |= kind == b"IDAT" and size > 0
            if kind == b"IEND":
                require(size == 0 and image_data and not stream.read(1), "invalid PNG ending/image data")
                return


def string_list(value, label, nonempty=False):
    require(isinstance(value, list) and all(isinstance(item, str) and item for item in value)
            and (not nonempty or bool(value)), f"{label} must be an array of nonempty strings")


def validate_privacy(path):
    privacy = load_plist(path)
    require(type(privacy.get("NSPrivacyTracking")) is bool, "privacy tracking must be a boolean")
    string_list(privacy.get("NSPrivacyTrackingDomains", []), "privacy tracking domains")
    collected = privacy.get("NSPrivacyCollectedDataTypes")
    require(isinstance(collected, list), "privacy collected data types must be an array")
    for item in collected:
        require(isinstance(item, dict), "privacy collected data entry must be a dictionary")
        require(isinstance(item.get("NSPrivacyCollectedDataType"), str), "missing collected data type")
        for key in ("NSPrivacyCollectedDataTypeLinked", "NSPrivacyCollectedDataTypeTracking"):
            require(type(item.get(key)) is bool, f"{key} must be a boolean")
        string_list(item.get("NSPrivacyCollectedDataTypePurposes"), "collected data purposes", True)
    accessed = privacy.get("NSPrivacyAccessedAPITypes")
    require(isinstance(accessed, list), "privacy accessed API types must be an array")
    categories = set()
    for item in accessed:
        require(isinstance(item, dict), "privacy accessed API entry must be a dictionary")
        category = item.get("NSPrivacyAccessedAPIType")
        require(isinstance(category, str) and category.startswith("NSPrivacyAccessedAPICategory"),
                "invalid privacy API category")
        require(category not in categories, f"duplicate privacy API category: {category}")
        categories.add(category)
        reasons = item.get("NSPrivacyAccessedAPITypeReasons")
        string_list(reasons, "required-reason API reasons", True)
        require(all(re.fullmatch(r"[A-Z0-9]{4}\.[0-9]+", reason) for reason in reasons),
                "invalid required-reason API reason format")
    require("NSPrivacyAccessedAPICategoryUserDefaults" in categories,
            "privacy manifest must declare the app's UserDefaults usage")
    return privacy


def encryption_warning(info):
    if "ITSAppUsesNonExemptEncryption" not in info:
        print("warning: encryption determination is outstanding; answer Apple's export-compliance "
              "questions before distribution. No exemption is inferred.", file=sys.stderr)
    else:
        require(type(info["ITSAppUsesNonExemptEncryption"]) is bool,
                "ITSAppUsesNonExemptEncryption must be a boolean")


def source_metadata(root):
    # Read only the manifest's scalar build settings, not arbitrary YAML.
    text = (root / "ios/project.yml").read_text()
    result = {}
    for key in ("PRODUCT_BUNDLE_IDENTIFIER", "MARKETING_VERSION", "CURRENT_PROJECT_VERSION"):
        match = re.search(r"^\s+" + key + r":\s*[\"']?([^\s\"'#]+)", text, re.MULTILINE)
        require(match is not None, f"missing source build setting: {key}")
        result[key] = match.group(1)
    require(result["PRODUCT_BUNDLE_IDENTIFIER"] == "sh.delux.ios", "unexpected app bundle identifier")
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", result["MARKETING_VERSION"]),
            "marketing version must have three numeric components")
    build_number(result["CURRENT_PROJECT_VERSION"])
    return result


def validate_export_options(path):
    options = load_plist(path)
    require(options.get("method") == "app-store-connect" and options.get("destination") == "export",
            "ExportOptions must select app-store-connect with local export, never upload")
    require(options.get("signingStyle") == "automatic"
            and options.get("manageAppVersionAndBuildNumber") is False
            and options.get("testFlightInternalTestingOnly") is True
            and options.get("uploadSymbols") is True, "unexpected TestFlight export options")
    require("teamID" not in options, "source ExportOptions must not hardcode a development team")
    return options


def validate_source(root):
    metadata = source_metadata(root)
    validate_export_options(root / "ios/ExportOptions.plist")
    info = load_plist(root / APP / "Info.plist")
    require("_ssh._tcp" in info.get("NSBonjourServices", []), "missing SSH Bonjour service declaration")
    encryption_warning(info)
    validate_privacy(root / APP / "PrivacyInfo.xcprivacy")
    catalog = root / APP / "Assets.xcassets/AppIcon.appiconset"
    icons = json.loads((catalog / "Contents.json").read_text()).get("images", [])
    require(isinstance(icons, list) and bool(icons), "missing app icon catalog entries")
    for icon in icons:
        require(isinstance(icon, dict) and icon.get("size") == "1024x1024",
                "AppIcon catalog must use a 1024×1024 icon")
        filename = icon.get("filename")
        require(isinstance(filename, str) and Path(filename).name == filename,
                "invalid app icon filename")
        validate_icon(catalog / filename)
    for name, relative in RESOURCES.items():
        path = root / relative
        require(path.is_file() and path.stat().st_size > 0, f"missing/empty source resource: {name}")
    lock = json.loads((root / LOCK).read_text())
    require(isinstance(lock, dict) and lock.get("version") in (2, 3)
            and isinstance(lock.get("pins"), list) and lock["pins"],
            "missing Swift package lockfile pins")
    identities = set()
    for pin in lock["pins"]:
        require(isinstance(pin, dict), "invalid Swift package pin")
        identity = pin.get("identity")
        require(isinstance(identity, str) and identity not in identities, "invalid/duplicate package identity")
        identities.add(identity)
        state = pin.get("state", {})
        require(isinstance(state, dict) and isinstance(state.get("revision"), str)
                and re.fullmatch(r"[0-9a-f]{40}", state["revision"]),
                f"package is not pinned to a revision: {identity}")
    require({"swift-nio", "swift-nio-ssh", "swift-crypto", "swiftterm"} <= identities,
            "lockfile is missing a direct app dependency")
    return metadata


def macho_metadata(path, device=False):
    """Read the arm64 thin Mach-O header/load commands and UUID, not binary payloads.

    Archives produced here explicitly build only arm64, including the dSYM.
    """
    with path.open("rb") as stream:
        header = stream.read(32)
        require(len(header) == 32 and header[:4] == b"\xcf\xfa\xed\xfe",
                f"expected a thin 64-bit arm64 Mach-O: {path}")
        _, cpu, _, filetype, count, size, _, _ = struct.unpack("<8I", header)
        require(cpu == 0x0100000C, f"not arm64: {path}")
        require(filetype == (2 if device else 10), f"unexpected Mach-O file type: {path}")
        require(size <= 16 * 1024 * 1024 and count <= size // 8, f"invalid Mach-O commands: {path}")
        commands = stream.read(size)
        require(len(commands) == size, f"truncated Mach-O load commands: {path}")
    offset = 0
    uuid = None
    platform = None
    for _ in range(count):
        require(offset + 8 <= size, f"truncated Mach-O command: {path}")
        command, length = struct.unpack_from("<II", commands, offset)
        require(length >= 8 and offset + length <= size, f"invalid Mach-O command size: {path}")
        if command == 0x1B:  # LC_UUID
            require(length == 24, f"invalid Mach-O UUID: {path}")
            uuid = commands[offset + 8:offset + 24]
        elif command == 0x32:  # LC_BUILD_VERSION
            require(length >= 24, f"invalid Mach-O build version: {path}")
            platform = struct.unpack_from("<I", commands, offset + 8)[0]
        elif command == 0x25:  # LC_VERSION_MIN_IPHONEOS (older device builds)
            platform = 2
        offset += length
    require(offset == size and uuid is not None, f"missing UUID/invalid Mach-O commands: {path}")
    if device:
        require(platform == 2, f"executable is not built for an iOS device: {path}")
    return uuid


def validate_archive(path, root, expected_build=None, require_signed=False):
    source = source_metadata(root)
    archive = load_plist(path / "Info.plist")
    properties = archive.get("ApplicationProperties")
    require(isinstance(properties, dict), "archive is missing ApplicationProperties")
    require(properties.get("ApplicationPath") == "Applications/Delux.app", "unexpected archive app path")
    app = path / "Products/Applications/Delux.app"
    info = load_plist(app / "Info.plist")
    for key, value in (("CFBundleIdentifier", source["PRODUCT_BUNDLE_IDENTIFIER"]),
                       ("CFBundleShortVersionString", source["MARKETING_VERSION"]),
                       ("CFBundlePackageType", "APPL"), ("CFBundleExecutable", "Delux"),
                       ("DTPlatformName", "iphoneos"), ("CFBundleSupportedPlatforms", ["iPhoneOS"])):
        require(info.get(key) == value, f"archive {key} must be {value!r}")
    number = info.get("CFBundleVersion")
    require(isinstance(number, str), "archive has no build number")
    build_number(number)
    if expected_build is not None:
        require(number == expected_build, f"archive build number differs from requested {expected_build}")
    for key in ("CFBundleIdentifier", "CFBundleShortVersionString", "CFBundleVersion"):
        require(properties.get(key) == info[key], f"archive/app metadata disagree on {key}")
    require(isinstance(info.get("MinimumOSVersion"), str)
            and re.fullmatch(r"[0-9]+(?:\.[0-9]+){1,2}", info["MinimumOSVersion"]),
            "archive is missing a valid minimum iOS version")
    require(isinstance(info.get("NSLocalNetworkUsageDescription"), str)
            and info["NSLocalNetworkUsageDescription"].strip(), "archive lacks local-network purpose text")
    require("_ssh._tcp" in info.get("NSBonjourServices", []), "archive lacks SSH Bonjour declaration")
    encryption_warning(info)
    require(validate_privacy(app / "PrivacyInfo.xcprivacy") ==
            validate_privacy(root / APP / "PrivacyInfo.xcprivacy"), "archive privacy manifest differs from source")
    for name, relative in RESOURCES.items():
        bundled = app / name
        if name in ("THIRD-PARTY-NOTICES.txt", "PRIVACY.txt") and not bundled.is_file():
            bundled = app / "Legal" / name
        require(bundled.is_file() and bundled.stat().st_size > 0, f"archive is missing resource: {name}")
        require(bundled.read_bytes() == (root / relative).read_bytes(), f"archive resource differs from source: {name}")
    executable_uuid = macho_metadata(app / "Delux", device=True)
    dsym = path / "dSYMs/Delux.app.dSYM/Contents/Resources/DWARF/Delux"
    require(dsym.is_file(), "archive is missing the app dSYM")
    require(macho_metadata(dsym) == executable_uuid, "app/dSYM UUID mismatch")
    signed = bool(properties.get("SigningIdentity")) and (app / "embedded.mobileprovision").is_file() \
        and (app / "_CodeSignature/CodeResources").is_file()
    require(not require_signed or signed,
            "unsigned archive cannot be exported for TestFlight; create a new signed archive after enrollment")
    return app, signed


def run(command, root):
    print("+ " + " ".join(str(part) for part in command), flush=True)
    subprocess.run(command, cwd=root, check=True)


def require_tools(*names):
    for name in names:
        require(shutil.which(name), f"required tool is not installed/on PATH: {name}")


def check_lock(root, original):
    require((root / LOCK).read_bytes() == original,
            "Package.resolved changed during preparation; review it before retrying (not restored automatically)")


def preparation_record(root, args):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    # Record only the boolean, never filenames, a diff, or copies of untracked files.
    dirty = bool(subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=normal"], cwd=root).strip())
    return {
        "source_revision": revision,
        "source_dirty": dirty,
        "build_number": args.build_number,
        "unsigned": args.unsigned,
        "distribution_ready": False,
        "required_reviews": ["source provenance", "licensing/distribution rights",
                             "app and SDK privacy accuracy", "encryption/export compliance", "Apple validation"],
    }


def archive_app(args, root):
    validate_source(root)
    require_tools("git", "xcodegen", "xcodebuild")
    provenance = preparation_record(root, args)
    lock = (root / LOCK).read_bytes()
    # mkdir is exclusive, even if another process creates the path after argument parsing.
    args.output.mkdir()
    archive = args.output / "Delux.xcarchive"
    (args.output / "preparation.json").write_text(json.dumps(provenance, indent=2) + "\n")
    if provenance["source_dirty"]:
        print("warning: dirty working tree; this archive is a preparation artifact, not distribution-ready.",
              file=sys.stderr)
    try:
        run(["xcodegen", "generate", "--spec", "project.yml"], root / "ios")
        check_lock(root, lock)
        command = ["xcodebuild", "archive", "-project", "ios/Delux.xcodeproj", "-scheme", "Delux",
                   "-configuration", "Release", "-destination", "generic/platform=iOS",
                   "-archivePath", str(archive), "-derivedDataPath", str(args.output / "DerivedData"),
                   *PACKAGE_FLAGS, f"CURRENT_PROJECT_VERSION={args.build_number}",
                   "ARCHS=arm64", "ONLY_ACTIVE_ARCH=NO", "DEBUG_INFORMATION_FORMAT=dwarf-with-dsym"]
        if args.unsigned:
            command += ["CODE_SIGNING_ALLOWED=NO", "CODE_SIGNING_REQUIRED=NO", "CODE_SIGN_IDENTITY=",
                        "DEVELOPMENT_TEAM="]
        else:
            command += [f"DEVELOPMENT_TEAM={args.team_id}", "CODE_SIGN_STYLE=Automatic"]
        run(command, root)
    finally:
        check_lock(root, lock)
    app, signed = validate_archive(archive, root, args.build_number, require_signed=not args.unsigned)
    if signed:
        run(["codesign", "--verify", "--deep", "--strict", str(app)], root)
    print(f"Local archive prepared: {archive}")
    print("Unsigned preparation only; not installable or exportable for TestFlight." if args.unsigned else
          "Signed archive prepared locally; nothing uploaded.")


def export_archive(args, root):
    require_tools("xcodebuild", "codesign", "security")
    app, _ = validate_archive(args.archive, root, require_signed=True)
    run(["codesign", "--verify", "--deep", "--strict", str(app)], root)
    profile = plistlib.loads(subprocess.check_output(
        ["security", "cms", "-D", "-i", str(app / "embedded.mobileprovision")]))
    require(args.team_id in profile.get("TeamIdentifier", []),
            "requested team does not match the archive provisioning profile")
    options = validate_export_options(root / "ios/ExportOptions.plist")
    options["teamID"] = args.team_id
    args.output.mkdir()
    options_path = args.output / "ExportOptions.plist"
    with options_path.open("wb") as stream:
        plistlib.dump(options, stream)
    run(["xcodebuild", "-exportArchive", "-archivePath", str(args.archive),
         "-exportPath", str(args.output / "Export"), "-exportOptionsPlist", str(options_path)], root)
    print(f"Internal-only TestFlight export prepared locally: {args.output / 'Export'}; nothing uploaded.")


def parser():
    result = argparse.ArgumentParser(description=__doc__, epilog=(
        "Local checks are not Apple validation, a license clearance, or an encryption determination. "
        "Review source provenance, distribution rights, privacy, and encryption before any upload. "
        "No upload, account login, provisioning updates, or credentials are performed/stored. "
        "Signed operations require installed signing assets; enroll and configure them separately. "
        "Archives include a preparation.json receipt beside the archive recording revision/dirty state "
        "without recording private filenames or copying untracked files. Dirty/unsigned artifacts "
        "are not distribution-ready. Export does not approve those review gates."))
    sub = result.add_subparsers(dest="command", required=True)
    sub.add_parser("validate-source", help="check source icon, privacy, resources, metadata, and package lock")
    archive = sub.add_parser("archive", help="generate the project and archive Release for a generic iOS device")
    archive.add_argument("--build-number", type=build_number, required=True,
                         help="explicit CFBundleVersion, unique/unused for this app version in App Store Connect; "
                              "local preparation cannot check Apple's build history (example: 2 or 2.1)")
    archive.add_argument("--output", type=fresh_path, required=True,
                         help="new directory under an existing parent; contains Delux.xcarchive and DerivedData")
    archive.add_argument("--unsigned", action="store_true",
                         help="explicitly disable signing for local preparation before enrollment; cannot export")
    archive.add_argument("--team-id", type=team_id,
                         help="enrolled Apple team ID (or DELUX_DEVELOPMENT_TEAM); never inferred from Xcode")
    validate = sub.add_parser("validate-archive", help="inspect a local archive; does not contact Apple")
    validate.add_argument("--archive", type=Path, required=True)
    validate.add_argument("--build-number", type=build_number, help="also require this exact build number")
    validate.add_argument("--allow-unsigned", action="store_true", help="accept unsigned preparation artifacts")
    export = sub.add_parser("export", help="export a signed archive locally for internal-only TestFlight; never upload")
    export.add_argument("--archive", type=Path, required=True)
    export.add_argument("--output", type=fresh_path, required=True,
                        help="new directory under an existing parent; never overwrites an earlier export")
    export.add_argument("--team-id", type=team_id, help="enrolled team ID, or DELUX_DEVELOPMENT_TEAM")
    return result


def main(argv=None):
    cli = parser()
    args = cli.parse_args(argv)
    try:
        if args.command in ("archive", "export"):
            if getattr(args, "unsigned", False):
                require(args.team_id is None, "--unsigned cannot be combined with --team-id")
            else:
                args.team_id = team_id(args.team_id or os.environ.get("DELUX_DEVELOPMENT_TEAM", ""))
        if args.command == "validate-source":
            validate_source(ROOT)
            print("Source packaging checks passed.")
        elif args.command == "archive":
            archive_app(args, ROOT)
        elif args.command == "validate-archive":
            app, signed = validate_archive(args.archive, ROOT, args.build_number,
                                           require_signed=not args.allow_unsigned)
            if signed:
                run(["codesign", "--verify", "--deep", "--strict", str(app)], ROOT)
            print("Local archive checks passed" + (" (unsigned preparation only)." if not signed else "."))
        else:
            export_archive(args, ROOT)
    except (PackagingError, argparse.ArgumentTypeError, OSError, ValueError,
            subprocess.CalledProcessError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print("These local checks do not replace Apple's validation or distribution requirements.")
    print("Before any upload: review source provenance, licensing/distribution rights, privacy, "
          "and encryption/export compliance; dirty or unsigned preparation is not distribution-ready.")
    print("Known SDK/privacy distribution gates are documented in README's TestFlight preparation section.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
