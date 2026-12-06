# Contributing to Delux

Thanks for helping. Delux finds, creates, and attaches to tmux sessions across your computers through SSH in the terminal you already use. Changes that keep it small, predictable, and safe are the easiest to accept.

## Before you start

- **Bug fixes and documentation** can go straight to a pull request.
- **New features or larger refactors:** open an issue first, so we can agree on scope before you spend time on it. Features that need a remote agent, a server, or account sync are out of scope.
- **Security issues:** don't open a public issue; see [SECURITY.md](SECURITY.md).

## UI release scope

For 0.1.0, keep explicit focus-to-interact, clear Preview/Connected/Active states, and hints when scrolling over an inactive panel. Scrolling must not implicitly attach or move keyboard focus.

Deferred until after 0.1.0: a settings panel and configurable scrolling, including an optional scroll-under-pointer behavior. Scrolling a read-only preview is distinct from forwarding wheel input to a connected application; preserve that distinction when designing these options.

## Development

You need Rust 1.88 or newer and tmux 3.2 or newer (`rustup` is recommended for Rust). The SSH authentication regression also needs OpenSSH's client, `ssh-keygen`, and `/usr/sbin/sshd`; it starts a loopback server with temporary keys, not your normal SSH service. CI installs these dependencies on Linux. The full suite runs on macOS and Linux.

Install `direnv` to run the command-session environment regressions, including allowed and blocked `.envrc` files. CI installs it on both platforms. Delux itself does not require direnv.

```bash
cargo build
```

Use the isolated setup below to run the picker or inventory commands during development, rather than pointing `cargo run` at your normal sessions.

CI runs these three checks on Linux and macOS; run them before opening a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

Picker state and updates live in `src/tui.rs`; input, layout, drawing, runtime, and regression tests are separate modules under `src/tui/`.

Unix operations use `rustix` where its contracts fit. PTY allocation uses `libc::openpty` to support Linux kernels without `TIOCGPTPEER`. Keep post-fork hooks allocation/lock-free and preserve kill-before-reap ordering. Terminal-state capture deliberately retains zero-initialized libc storage because Darwin can leave part of `c_cc` unwritten; do not replace it merely to remove an `unsafe` block.

## Never touch real sessions while testing

Delux attaches to and sends keys through tmux, so a test or a manual experiment pointed at your real tmux server can type into a running program. Tests use isolated tmux servers on temporary sockets; keep it that way. For manual testing, start a throwaway server and temporary config and state in a subshell:

```bash
(
  set -eu
  unset TMUX TMUX_PANE
  sandbox="$(mktemp -d /tmp/delux-test.XXXXXX)"
  export TMUX_TMPDIR="$sandbox" XDG_STATE_HOME="$sandbox/state"
  trap 'tmux -L default kill-server 2>/dev/null || true; rm -rf "$sandbox"' EXIT
  tmux -L default -f /dev/null new-session -d -s demo
  cargo run -- --local --config "$sandbox/cli.json"
)
```

Keep the isolated `TMUX_TMPDIR` and the `unset`: they prevent commands from reaching your normal server. The short `/tmp` path avoids Unix-socket path limits on macOS. `set -e` stops setup if creating the temporary directory fails, and the exit trap stops the throwaway server and removes its files. `-f /dev/null` avoids loading your usual tmux configuration.

Don't drive the picker with automated keystrokes against your own sessions or other people's computers.

## Preparing and publishing a release

Releases are published from protected `main` and installed through the project's Homebrew tap. Preparation and a manual Release workflow dispatch do not publish anything. Tagging, release approval, and tap updates are separate, explicit maintainer decisions.

`scripts/dist.sh` replaces the generated `dist/` directory and builds all supported targets for the current host. Pass target triples to build a subset. In addition to Rust, packaging needs:

```bash
cargo install cargo-about --locked --features cli --version 0.9.2
cargo install cargo-zigbuild --locked --version 0.23.4
```

Linux builds also need Zig 0.17.0. The Release workflow pins Rust, Zig, and these tools; use those versions when reproducing release archives. `about.toml` defines the accepted dependency licenses, and packaging fails on unresolved licenses. Archives carry project licenses, generated dependency notices, and the Rust toolchain's copyright inventory. `licenses/musl-COPYRIGHT` is copied from Zig 0.17.0's `lib/libc/musl/COPYRIGHT`; review it when changing the Zig version.

Before approving a release:

- Run CI and manually dispatch Release for nonpublishing validation. Inspect the archives, `SHA256SUMS`, bundled license notices, and committed release notes in `docs/releases/<version>.md`.
- Require native package checks on all four platforms: macOS Apple Silicon (`macos-15`), macOS Intel (`macos-15-intel`), Linux x86_64 (`ubuntu-24.04`), and Linux ARM64 (`ubuntu-24.04-arm`). Each must install the actual generated formula with full dependency resolution, run `brew test` and `brew audit --strict`, and exercise the isolated CLI/picker checks. Do not substitute emulation or skipped dependencies. Record actual evidence and any runtime gaps in `docs/verification.md`.
- Confirm protected main, immutable `v*` tags, and required approval for the `release` environment. GitHub private vulnerability reporting is the intended security channel; see [SECURITY.md](SECURITY.md).
- Obtain explicit maintainer approval for the exact version and commit before creating or pushing `v<version>`. Never use a tag for a dry run.

A matching tag starts the release workflow, but publication must wait for CI, all four native package checks, and approval of the protected `release` environment. The workflow publishes the committed version-specific release notes, not autogenerated notes. Review the artifacts and commit before granting approval.

### Publish the Homebrew tap separately

There is no automatic tap update or tap-token prerequisite. After the GitHub release is actually published, download its **published** `SHA256SUMS` and archives, verify the archive checksums, and generate the formula from the corresponding release source:

```bash
gh release download v0.1.0 --repo delux-sh/delux --dir release-downloads
(
  cd release-downloads
  shasum -a 256 -c SHA256SUMS
)
scripts/homebrew-formula.sh 0.1.0 release-downloads/SHA256SUMS > /path/to/homebrew-tap/Formula/delux.rb
```

Use a fresh download directory and create the tap's `Formula/` directory if needed. Substitute the approved version for later releases. The generator requires exactly one valid checksum for each of the four targets; never guess checksums or substitute dry-run hashes for published ones. Its optional `BASE_URL` (including `file://`) is for prepublication archive testing, not the published formula.

Review the generated URLs, checksums, dependency declarations, and GPL-3.0-or-later license. In a clean Homebrew environment, install the reviewed formula from the published URLs with `brew install delux-sh/tap/delux`. The canonical fully qualified name grants [trust only to that formula](https://docs.brew.sh/Tap-Trust#installing-from-a-tap). Install with its dependencies, then run `brew test delux` and `brew audit --strict delux`; do not bypass dependency resolution. Publish the tap and its formula only with separate maintainer approval, then update installation documentation to say downloads and Homebrew are available.

## Updating the README demo

`docs/demo.gif` is recorded from the real picker against synthetic data only. `scripts/record-demo.py` starts a private loopback SSH server and isolated tmux servers with staged output, drives the picker in a PTY, and removes everything afterwards; it never reads your SSH configuration or agent, your tmux sessions, or Tailscale. Re-record after visible UI changes, then render with [agg](https://github.com/asciinema/agg):

```bash
cargo build --release --locked
python3 scripts/record-demo.py "$PWD/target/release/delux" target/demo.cast
agg --theme github-dark --font-size 14 --fps-cap 15 --last-frame-duration 3 target/demo.cast docs/demo.gif
```

Watch the result before committing it. Never record your own sessions, and keep every name in the walkthrough fictional.

## Pull requests

- Keep each pull request to one change, with tests for new behavior.
- Describe what changed, why, and how you verified it. AI-assisted code is welcome when you have reviewed, understood, and tested it.
- Say which systems you tested on (macOS, Linux, architecture).
- Allowing maintainers to push small fixes to your branch speeds up review.

## License

Delux is licensed under the [GNU General Public License, version 3 or later](LICENSE) (`GPL-3.0-or-later`). Contributions must be submitted under the same license. Contributors retain copyright ownership of their contributions: there is no copyright assignment or contributor license agreement (CLA), and no special commercial relicensing rights are granted to the maintainer. Preserve third-party copyright and license notices.

## Developer Certificate of Origin

Read the [Developer Certificate of Origin 1.1](DCO) ([original text](https://developercertificate.org/)). By adding a `Signed-off-by` trailer, you certify its terms for that contribution. Every commit in your pull request must include a sign-off matching that commit's author name and email. The DCO check examines only the pull request's commits, not earlier repository history.

Configure the public identity you want recorded, then use lowercase `-s`:

```bash
git config user.name "Your Name or Username"
git config user.email "your-public-email@example.com"
git commit -s
```

A username and a GitHub-provided `noreply` email are welcome; use the same name and email for the commit author and sign-off. Both are public and retained in Git history. `git commit -s` adds `Signed-off-by: Your Name or Username <your-public-email@example.com>` to the commit message. It is a DCO certification, not cryptographic signing (`git commit -S`).

To sign off your most recent unsigned commit, first confirm that it is your contribution, the author identity matches your configured identity, and your working tree and index are clean:

```bash
git commit --amend --no-edit -s
```

For several unsigned commits, use `git rebase -i <base-commit>` on your own PR branch, where `<base-commit>` is the commit immediately before your PR's commits. Mark only your unsigned commits as `edit`; at each stop, run the amend command above and then `git rebase --continue`. Do not certify someone else's contribution or rewrite historical commits outside your PR. If another author has an unsigned commit, ask that author to sign it off.

Amending or rebasing changes commit IDs. If you already pushed, coordinate with anyone using the branch and use `git push --force-with-lease <remote> <your-pr-branch>` only for your own PR branch, never a shared or protected branch. Never use plain `--force`.

The automated DCO workflow reads commit metadata through the GitHub API without checking out or running PR code. Missing or mismatched author sign-offs fail the check. GitHub exposes at most 250 commits through this API; split larger PRs so every commit can be checked.
