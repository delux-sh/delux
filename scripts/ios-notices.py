#!/usr/bin/env python3
"""Generate/check bundled iOS notices from audited, clean SwiftPM checkouts.

Uses only Python's standard library and the git executable. No network access.
Dependency updates require a new license audit and an update to AUDITED_PINS;
changing the lock alone must never silently retain old supplemental notices.
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / "ios/Delux.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved"
OUTPUT = ROOT / "ios/Delux/Legal/THIRD-PARTY-NOTICES.txt"

AUDITED_PINS = {'swift-argument-parser': ('1.8.2',
                           '6a52f3251125d74daf04fcbd5e6f08a75d074382',
                           'https://github.com/apple/swift-argument-parser'),
 'swift-asn1': ('1.7.4',
                '917b472dbe53ba699cbb0495f9a95a084bc6364d',
                'https://github.com/apple/swift-asn1.git'),
 'swift-atomics': ('1.3.1',
                   '0442cb5a3f98ab802acb777929fdb446bda11a34',
                   'https://github.com/apple/swift-atomics.git'),
 'swift-collections': ('1.7.6',
                       '88754449ab766a739610b660e117762115fabc9c',
                       'https://github.com/apple/swift-collections.git'),
 'swift-crypto': ('3.15.1',
                  '95ba0316a9b733e92bb6b071255ff46263bbe7dc',
                  'https://github.com/apple/swift-crypto'),
 'swift-nio': ('2.105.0', '2f58d8ef84438d6517fc78bcea2f8527e3c72936', 'https://github.com/apple/swift-nio'),
 'swift-nio-ssh': ('0.15.1',
                   'd1985926494b624e751b379009dc83f3395fd88a',
                   'https://github.com/apple/swift-nio-ssh'),
 'swift-system': ('1.9.0',
                  '640e5755b5826f4437eaeedd366fd776737db62c',
                  'https://github.com/apple/swift-system.git'),
 'swiftterm': ('1.20.0',
               '5d14406844143538cd8f8851d2d8a67c1fe443e5',
               'https://github.com/migueldeicaza/SwiftTerm')}

# Required files are explicit so missing nested or top-level notices are fatal.
REQUIRED_NOTICES = {
    "swift-argument-parser": ("LICENSE.txt",),
    "swift-asn1": ("LICENSE.txt", "NOTICE.txt"),
    "swift-atomics": ("LICENSE.txt",),
    "swift-collections": ("LICENSE.txt",),
    "swift-crypto": ("LICENSE.txt", "NOTICE.txt"),
    "swift-nio": ("LICENSE.txt", "NOTICE.txt", "Sources/CNIOLLHTTP/LICENSE"),
    "swift-nio-ssh": ("LICENSE.txt",),
    "swift-system": ("LICENSE.txt",),
    "swiftterm": ("LICENSE",),
}
SCOPE = {
    "swift-argument-parser": "Conservatively included: SwiftTerm's Termcast tool dependency, not its iOS library.",
    "swift-asn1": "Conservatively included: Crypto Extras dependency, not the selected Crypto iOS product.",
    "swift-system": "Conservatively included: NIO filesystem dependency, not the selected NIOCore/NIOPosix targets.",
    "swift-crypto": "Crypto uses Apple's CryptoKit on iOS. BoringSSL/Fiat notices are conservatively retained for the pinned source package.",
    "swift-nio": "Includes notices for ancillary package targets not necessarily linked into Delux.",
}
LEGAL_NAME = re.compile(r"^(?:licen[sc]e|notices?|copying|copyright)(?:[._-].*)?$", re.I)
LEGAL_MARKER = re.compile(r"copyright|©|spdx-license|licen[sc]e|public domain|permission is hereby|redistribution and use", re.I)
# Preserve complete legal comment blocks, including non-leading vendored notices.
# Line-comment groups include blank comment lines, without normalizing their text.
COMMENTS = re.compile(r"/\*.*?\*/|^[ \t]*//[^\n]*(?:\n[ \t]*//[^\n]*)*|^[ \t]*[;#][^\n]*(?:\n[ \t]*[;#][^\n]*)*", re.M | re.S)
SOURCE_SUFFIXES = {".swift", ".c", ".h", ".cc", ".cpp", ".hpp", ".inc", ".s", ".asm", ".metal", ".gyb", ".sh"}

# Verbatim upstream supplements missing from the vendored checkouts. URLs and
# hashes record provenance; keeping the text here makes regeneration offline.
SUPPLEMENTS = (
    ('swift-crypto', 'BoringSSL LICENSE (upstream revision recorded by Swift Crypto)',
     'https://raw.githubusercontent.com/google/boringssl/0226f30467f540a3f62ef48d453f93927da199b6/LICENSE',
     '827c8d8fc207c2392794eef9e00fe246f9f61fdcc132556c275be3dd8c3cd97f',
     """
                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.


Licenses for support code
-------------------------

Parts of the TLS test suite are under the Go license. This code is not included
in BoringSSL (i.e. libcrypto and libssl) when compiled, however, so
distributing code linked against BoringSSL does not trigger this license:

Copyright (c) 2009 The Go Authors. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Google Inc. nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
"""),
    ('swift-crypto', 'BoringSSL third_party/fiat/LICENSE (same upstream revision)',
     'https://raw.githubusercontent.com/google/boringssl/0226f30467f540a3f62ef48d453f93927da199b6/third_party/fiat/LICENSE',
     '9eacbcb81be660840c714a560a9d65ba07913db98dd4baf969f78dd499fdd60f',
     """The Apache License, Version 2.0 (Apache-2.0)

Copyright 2015-2020 the fiat-crypto authors (see the AUTHORS file)

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
"""),
    ('swift-nio', 'uSHET LICENSE (revision cited by NIO NOTICE.txt; ancillary jsmn notice retained)',
     'https://raw.githubusercontent.com/18sg/uSHET/c09e0acafd86720efe42dc15c63e0cc228244c32/LICENSE',
     '62a279b6a64b37680b691436c3ac1c0f6e8eeb81d8ad0a05c1dfc68f2c9ca28a',
     """uSHET Library
=============

Copyright (c) 2014 Thomas Nixon, Jonathan Heathcote

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.


jsmn Library
============

Copyright (c) 2010 Serge A. Zaitsev

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
"""),
    ('swiftterm', 'Unicode License V3 (Unicode data used by SwiftTerm; retrieved 2026-12-04)',
     'https://www.unicode.org/license.txt',
     'e7a93b009565cfce55919a381437ac4db883e9da2126fa28b91d12732bc53d96',
     """UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2026 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
"""),
)

class NoticeError(ValueError):
    pass


def git(checkout, *args):
    result = subprocess.run(
        ["git", "-C", str(checkout), *args], capture_output=True, check=False
    )
    if result.returncode:
        raise NoticeError(f"{checkout.name}: git {' '.join(args)} failed: {result.stderr.decode().strip()}")
    return result.stdout.decode("utf-8")


def load_pins(lock_path):
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    pins = lock.get("pins", [])
    actual = {
        p["identity"]: (p["state"].get("version"), p["state"]["revision"], p["location"])
        for p in pins
    }
    if len(actual) != len(pins) or actual != AUDITED_PINS:
        raise NoticeError("Package.resolved differs from AUDITED_PINS; audit updated dependencies before regenerating notices")
    if any(p["kind"] != "remoteSourceControl" for p in pins):
        raise NoticeError("Expected pinned remoteSourceControl dependencies")
    return actual


def checkout_files(checkout, revision):
    if not (checkout / ".git").exists():
        raise NoticeError(f"Missing git checkout: {checkout}")
    if git(checkout, "rev-parse", "HEAD").strip() != revision:
        raise NoticeError(f"{checkout.name}: checkout revision does not match Package.resolved")
    # Staged, unstaged, and deleted tracked source/license files all invalidate
    # the audit. Ignore untracked build output created by SwiftPM/Xcode.
    if git(checkout, "status", "--porcelain", "--untracked-files=no").strip():
        raise NoticeError(f"{checkout.name}: tracked checkout files are modified or missing")
    return sorted(git(checkout, "ls-files", "-z").rstrip("\0").split("\0"))


def embedded_notices(text):
    for match in COMMENTS.finditer(text):
        block = match.group()
        if LEGAL_MARKER.search(block):
            yield block


def section(title, text):
    # Do not strip or reflow upstream text, including final-newline differences.
    return f"\n--- {title} ---\n\n" + text + ("" if text.endswith("\n") else "\n")


def package_notices(identity, checkout, revision):
    files = checkout_files(checkout, revision)
    available = set(files)
    required = REQUIRED_NOTICES[identity]
    for name in required:
        if name not in available or not (checkout / name).is_file():
            raise NoticeError(f"{identity}: missing required notice {name}")
    notices = [name for name in files if LEGAL_NAME.fullmatch(Path(name).name)]
    parts = []
    for name in notices:
        text = (checkout / name).read_bytes().decode("utf-8")
        if not text.strip():
            raise NoticeError(f"{identity}: empty notice {name}")
        parts.append(section(name, text))
    seen = set()
    for name in files:
        if not name.startswith("Sources/") or Path(name).suffix.lower() not in SOURCE_SUFFIXES:
            continue
        text = (checkout / name).read_bytes().decode("utf-8")
        for block in embedded_notices(text):
            if block not in seen:
                seen.add(block)
                parts.append(section(f"Embedded notice; representative source: {name}", block))
    if not seen:
        raise NoticeError(f"{identity}: no source copyright/license notices found")
    for package, title, url, digest, text in SUPPLEMENTS:
        if package == identity:
            if hashlib.sha256(text.encode("utf-8")).hexdigest() != digest:
                raise NoticeError(f"Supplement checksum mismatch: {title}")
            parts.append(section(f"{title}\nSource: {url}\nSHA-256: {digest}", text))
    if identity == "swiftterm":
        parts.append(section("Unicode data provenance", "SwiftTerm's ArabicShapingData.swift and BidiMirroringData.swift cite Unicode 17.0.\nUnicode 17.0.0 UCD ReadMe.txt and BidiMirroring.txt state: © 2025 Unicode®, Inc.\nhttps://www.unicode.org/Public/17.0.0/ucd/ReadMe.txt\nhttps://www.unicode.org/Public/17.0.0/ucd/BidiMirroring.txt\nUnicodeWidthData.swift is generated by scripts/regen_unicode_width_data.py\nfrom Unicode's latest EastAsianWidth.txt and emoji-variation-sequences.txt;\nthe checkout does not record the downloaded width-data version.\n"))
    return "".join(parts)


def generate(checkouts, lock_path=LOCK):
    pins = load_pins(lock_path)
    if not checkouts.is_dir():
        raise NoticeError(f"Missing checkout directory: {checkouts}")
    directories = {}
    for path in checkouts.iterdir():
        if path.is_dir():
            identity = path.name.lower()
            if identity in directories:
                raise NoticeError(f"Ambiguous checkout directories for {identity}")
            directories[identity] = path
    parts = ["Delux iOS — Third-Party Notices\n\n"
             "Generated by scripts/ios-notices.py from the audited Package.resolved pins.\n"
             "This file preserves package licenses, notices, and distinct embedded source\n"
             "license/copyright comments. Identical source comments are included once,\n"
             "with a representative source path. Upstream supplemental licenses absent\n"
             "from vendored directories are reproduced with their source URLs and hashes.\n\n"
             "All locked dependencies are listed conservatively, including ancillary tools,\n"
             "platforms, and unlinked targets. Inclusion does not assert that all of them\n"
             "execute in the iOS app. These notices do not change any license or establish\n"
             "compatibility with Apple's distribution terms. Delux's own license is\n"
             "provided separately.\n"]
    for identity, (version, revision, location) in sorted(pins.items()):
        checkout = directories.get(identity)
        if checkout is None:
            raise NoticeError(f"Missing checkout for locked dependency {identity}")
        parts.append(f"\n{'=' * 78}\n{identity} {version}\nRevision: {revision}\nSource: {location}\n")
        if identity in SCOPE:
            parts.append(SCOPE[identity] + "\n")
        parts.append(package_notices(identity, checkout, revision))
    return "".join(parts).encode("utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkouts", type=Path, required=True, help="Explicit SwiftPM SourcePackages/checkouts directory")
    parser.add_argument("--lock", type=Path, default=LOCK, help="Package.resolved to validate against the audited pins")
    parser.add_argument("--output", type=Path, default=OUTPUT)
    parser.add_argument("--check", action="store_true", help="Fail if bundled notices are missing or stale; never write")
    args = parser.parse_args(argv)
    try:
        content = generate(args.checkouts, args.lock)
        if args.check:
            if not args.output.is_file() or args.output.read_bytes() != content:
                raise NoticeError(f"Bundled notices missing or stale: {args.output}; regenerate without --check")
            print(f"Notices match audited dependency pins: {args.output}")
        else:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_bytes(content)
            print(f"Wrote {args.output}")
    except (NoticeError, OSError, UnicodeError, KeyError, TypeError, json.JSONDecodeError) as error:
        parser.exit(1, f"ios-notices: {error}\n")


if __name__ == "__main__":
    main()
