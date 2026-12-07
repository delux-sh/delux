# Delux

**Your tmux sessions, across your computers.**

tmux keeps your work running. Delux helps you find it again: browse local and remote sessions in one list, preview what's on screen, and open or create a session in the right-hand panel. Switch back to the list without disconnecting.

![Delux browsing three computers' tmux sessions, opening one in the right-hand panel, and pinning another](docs/demo.gif)

*Recorded in a demo environment with synthetic computers and sessions.*

Delux uses SSH and tmux. It can find computers through [Tailscale](https://tailscale.com) and Bonjour/mDNS on your LAN, or use SSH destinations you provide. Nothing to install on remote machines beyond the usual SSH and tmux tools.

## Why I built this

Mainly for coding agents. Once I outgrew my laptop, I put old computers to work running agents around the clock, and soon had a lot of tmux sessions to juggle and maintain. Delux is for those of you doing the same with tmux, Tailscale, and SSH.

## Install

For macOS and Linux, with [Homebrew](https://brew.sh):

```sh
brew install delux-sh/tap/delux
```

[Release archives](https://github.com/delux-sh/delux/releases) cover macOS Apple Silicon and Intel, and Linux ARM64 and x86_64. Homebrew installs tmux and, on Linux, OpenSSH; macOS uses its system OpenSSH. If an older manual installation still runs, check `command -v delux` and your `PATH` so it does not shadow Homebrew's binary.

To upgrade an existing Homebrew installation:

```sh
brew update
brew upgrade delux-sh/tap/delux
```

### Build from source

You'll need Rust 1.88+ and a C linker—Xcode Command Line Tools on macOS, or your Linux distribution's build tools:

```sh
git clone https://github.com/delux-sh/delux.git
cd delux
cargo install --path . --locked
export PATH="$HOME/.cargo/bin:$PATH"
```

Keep `~/.cargo/bin` on your shell's `PATH`.

Local discovery and attachment need **tmux 3.2+**. Remote access needs a local OpenSSH client and an SSH server on the remote computer, with **tmux 3.2+**, `base64`, and `tr` available to noninteractive `/bin/sh` commands. No remote Delux service or installation is needed. Tailscale and its CLI are optional. Automatic LAN discovery requires the computer to advertise `_ssh._tcp` through Bonjour or Avahi; otherwise, configure its address explicitly.

## Use it

```sh
delux                         # local sessions + LAN and Tailscale computers
delux --local                 # just this computer
delux --host dev-box          # local sessions + an SSH host or alias
delux list --json              # inventory for scripts
delux attach dev-box project   # full-terminal attachment, without the picker
```

LAN discovery works without Tailscale. Use `--local` to skip network discovery, or `--host` to use an explicit SSH destination instead of discovery. You can repeat `--host` and add `--no-local` to show only remote computers. See `delux --help` for all options.

Automatic Tailscale discovery includes only untagged, unshared computers whose known owner matches this computer's known owner. Add other computers explicitly with configured `hosts` or `--host`.

An unambiguous LAN advertisement is paired with an existing computer rather than added as a duplicate. Names only nominate routes: an alternate LAN connection must verify the original SSH host identity before authentication. The CLI spends at most three seconds selecting a LAN route before falling back to the normal destination. Existing connections stay on their current route; failed session commands are never replayed on another route.

Other VPNs can interfere with Tailscale's DNS and connectivity. If SSH fails while both are active, check your VPN's compatibility with Tailscale; connecting by IP address instead of hostname may not help.

`delux list` prints session columns aligned by display width, with a blank line between computers. It prints available results even if a computer fails, but exits with status 1. Use `--json` for scripts.

### In the picker

The picker starts in **Browse**, with a **Needs input** section above pinned sessions whenever sessions report waiting. It shows up to nine sessions, each labeled with its computer and a numbered shortcut. With the sidebar focused, press `1`–`9` to open the corresponding session. Numbers remain ordinary input in the terminal, filter and forms.

Press `v`, or click **View all attention** in the sidebar title, for the complete **Attention** view. It collects all sessions explicitly reporting **waiting** across the computers in the current discovery scope; **Errors** is separate and expands automatically when no waiting sessions remain. Opening a session does not clear its status. Both views refresh reported status without replacing or disconnecting an open terminal.

Coverage shows checked, checking, unavailable computers, and sessions without reported status. Missing status is not treated as success or inferred from inactivity. An empty inbox with incomplete coverage is not an all-clear; expand **Computer checks** or return to Browse to investigate.

Press `s` in Attention to **Set up reporting**. Delux checks native support and running agents/profiles, then offers supported reporter installation only after showing the exact files and receiving confirmation. Installed files are not proof of live reporting. See [guided setup](adapters/README.md#guided-setup).

| Key | Action |
| --- | --- |
| ↑ / ↓ or `j` / `k` | Move |
| `enter` | Open a session, sign in, or create on an empty ready computer |
| `tab` | Open the highlighted session from the sidebar; ordinary completion/input inside either terminal |
| `shift-tab` | Return to the list without disconnecting |
| `F4` | Open a shell beside the connected session, or switch focus between shell and agent |
| `shift-→` / `shift-←` | Focus the current session's open shell / agent; otherwise passed to the terminal |
| `F2` | Settings, including experimental workspace recovery |
| `w` | Saved workspaces, when Remember workspaces is enabled |
| `1`–`9` | Open the numbered Needs input session (sidebar focus only) |
| `v` | View all Attention / return to Browse |
| `e` | Expand or collapse errors in Attention |
| `c` | Expand or collapse computer checks in Attention |
| `s` | Inspect and set up reporting in Attention |
| `n` | Create a session on the selected computer |
| `x` | End the selected session, after confirmation |
| `/` | Filter computers and sessions |
| `f` | Pin a session |
| `p` | Cycle the session tint |
| `u` | Set the SSH user |
| `a` | Add a computer by SSH destination or alias |
| `r` | Rescan |
| `q` | Quit |

The **Browse** sidebar has **Needs input**, **Pinned sessions** (shortcuts labeled with their computer), **Computers** (ready or still probing, with sessions nested beneath), and **Other computers** (sign-in, host-key, missing-tool, and connection failures). Nonempty sections have one blank line between them; empty sections are hidden. Pinning adds a shortcut without removing the session from its computer. Status and pin indicators occupy separate columns. Status rows remain selectable; filtering searches computers and sessions, including the inline queue. Status changes move a computer between sections without changing which computer you have selected. A selected session is remembered across a failed probe and restored if it returns.

Computers already reported offline start in **Other computers**, before probing finishes. A successful probe moves them into **Computers** even if Tailscale still reports them offline.

The machine running Delux appears under its operating-system hostname, with a trailing `.local` suffix omitted. Its CLI/configuration identifier remains `local`, so existing pins and mappings keep working. The plain-text `delux list` heading includes both, for example `laptop — local`; use `local` with `delux attach`.

When the terminal has focus, the sidebar turns gray and typing goes to the session. Use `shift-tab` or click inside Browse to restore list focus; click inside a connected terminal to type there again. Clicking a session preview attaches to that session, just like Enter or Tab, including right after launch. Clicking Browse only changes focus—it does not select or open another session. Browsing other rows previews them without disconnecting the open session. Detach with your tmux prefix followed by `d` (usually Ctrl-B, then `d`). Detaching or quitting Delux leaves sessions running.

The panel title distinguishes **Preview** (Enter to attach), **Connected** (Tab to interact), and **Active** (Shift-Tab for the list). Inactive borders and titles are muted; session output stays readable.

**Shell beside agent:** click **Open shell · F4** on the connected panel's bottom border, or press `F4`. Delux opens an interactive shell on that session's computer using a separate SSH connection, without attaching to or changing tmux. Local sessions get a local shell. SSH may ask you to authenticate again; commands and passwords go only to the focused pane. Nothing from the agent's output is executed automatically.

The shell appears on the right, or below the agent in narrow windows; very small windows show only the focused pane. With a companion shell open, press `Shift-Right` to focus it and `Shift-Left` to focus the agent. `F4` opens or toggles the shell; clicking either terminal's body focuses it, and `Shift-Tab` returns to the sidebar. Tab remains ordinary terminal input for completion in both panes. Without a companion shell for the current session, Shift-Left/Right also go to the terminal.

Each shell belongs to the exact tmux session that opened it. Browsing another session hides it; attaching to another session parks it without interrupting its SSH connection or running commands. Return to the original session to restore the same shell. Each session can have its own shell, including sessions on the same computer. A new session reusing an old name or ID does not inherit the old shell. Hidden shells continue processing output. Click **Close shell** on the shell's bottom border to close it, even while a program is running. The confirmation defaults to Cancel; use Tab or arrows to select Close shell, then Enter. Only that shell closes—the agent and other shells stay running. F4 afterward opens a fresh shell. Typing `exit` at the shell prompt also closes it. Ending its owning session or quitting Delux closes it and may terminate its commands. Failed or offline computer checks alone never close parked shells. These shells are not persistent or part of saved workspace recovery.

When opening or closing the shell resizes the agent pane, Delux briefly keeps its last frame visible while the redraw settles, instead of showing intermediate history replays. Input and output processing continue; resize smoothing is capped at one second for silent or continuously streaming programs.

Scroll with the pointer over the focused panel. Scrolling over an inactive preview or terminal shows a centered message in that panel: **Press Enter to attach** or **Press Tab to interact**. A keypress dismisses it; the message does not connect, change focus, or resize the terminal. For tmux scrollback, run `tmux set -g mouse on` on the session's computer, or use copy mode (usually Ctrl-B, then `[`). The list also supports wheel navigation.

**Sign in** and **Trust key** show the **remote username** before connecting. It comes from your saved `user@host` destination or SSH settings/default; confirm it rather than assuming a saved key identifies the account. Ctrl-U changes it; Enter confirms and opens SSH prompts. Only username overrides are saved to Delux. Passwords stay hidden; Ctrl-C cancels sign-in. Verify host-key fingerprints before accepting them.

Press `a` in the list to add an SSH destination such as `alice@build-box` or an alias from `~/.ssh/config`. Enter saves it to `hosts` in the active `cli.json` (including a custom `--config` path), using the destination as both its name and value, just like `--host DEST`. Esc cancels. Delux rescans, preserving order within each sidebar section, and selects the new computer; adding only probes in the background, never opens an interactive SSH connection. Duplicate names or destinations are rejected. This action is unavailable with `--local` or `--host`, which exclude other configured hosts; restart without those flags to add computers. `--no-local` still allows it.

Duplicate checks include saved computers hidden by `ignore` and mappings saved by another running picker; adding never overwrites an existing mapping.

**New session:** press `n`, or Enter on a ready computer with no sessions. Choose a name, a directory (`~`, `~/path`, or an absolute path), and **Start**: Shell, OMP, Resume OMP…, Claude, Codex, or Custom command. Delux checks for `omp`, `claude`, and `codex` on the selected computer's command PATH, including over SSH, and shows the installed choices. This checks executable availability, not authentication or account access. Shell and Custom command remain usable during the check. A missing saved launcher stays selected with a warning and cannot be started; choose another launcher explicitly. Lookup failures are shown as errors, not mistaken for missing installations. Reopen New session after changing installations or reconnecting to check again.

If creation interrupts an unfinished tool check and then fails, Delux resumes the check after the rescan finishes and the same computer is ready. This never retries session creation automatically.

**Start** shows the available launchers as indented options, with the selected one marked. Up/Down moves focus without changing the selection; Space selects the focused option. Enter selects it and advances to the next setting. Tab leaves the choices without selecting a different launcher. OMP, Claude and Codex start in the chosen directory; Resume OMP opens OMP's own conversation picker on that computer. An optional OMP profile selects its isolated history and settings; leave it blank to use OMP's normal profile/environment. Custom command can run other installed terminal tools, such as `gemini`.

When `direnv` is installed on the selected computer, command sessions load the chosen directory's allowed `.envrc` before starting the program. A blank OMP profile honors `OMP_PROFILE` from direnv; an explicit profile overrides it. Delux does not approve blocked `.envrc` files. Shell sessions keep their normal shell startup behavior.

Select **Use as default** with Space to remember Start and its profile or custom command after successful session creation. The default applies to future sessions on all computers from this Delux client; names and directories are never saved as defaults. One-off changes, cancellation, and failed creation do not replace your saved choice. Shell remains the initial default. The program must be installed and authenticated on the selected computer; when it exits, its tmux session may end. Launching a tool does not install its Attention reporter.

If the chosen directory is missing, Delux asks before creating it and any missing parent directories on the selected computer. **Cancel** is selected initially; select **Create directory and session** to continue. Cancelling returns to the form without creating anything. Existing files and inaccessible paths are errors, not creation offers. A directory created with your approval remains if session creation later fails; uncertain session failures still require a rescan before retrying.

In Directory, **Tab completes paths on the selected computer**—including over SSH—and shows matching directories directly beneath the path, with completion feedback below the matches. Type more to narrow multiple matches, then press Tab again. Feedback distinguishes an existing directory, no matches, and a lookup or connection error. Spaces and special characters are literal; do not shell-escape the path. Lookups happen only when you press Tab. Use Up/Down to move through settings and launcher options; Tab moves to the next setting outside Directory. Enter in a text field or on Use as default advances to the next setting—it never creates a session. When ready, focus **Create session** at the bottom and press Enter or Space to create and attach. Esc, Ctrl-C or Shift-Tab cancels from anywhere. Sign in first if needed.

Long directory matches use their actual wrapped height. When the suggestions exceed the available rows, `… more results` marks the hidden results; type more of the directory name and press Tab to narrow them.

**End session:** with the list focused, press `x`. Check the session and computer in the confirmation: ending a session closes all its windows, panes and companion shell and can terminate running programs or agents, losing unsaved work. **Cancel** is selected initially; use Tab or an arrow key to select **End session**, then Enter. Esc cancels. Delux verifies the captured session identity before ending it; a replacement is never selected by name. If the connection fails, the operation may already have happened: Delux rescans without automatically retrying. Detach and quit still leave tmux sessions running.

### Experimental workspaces

With the sidebar focused, press **F2 → Remember workspaces** to opt in. The setting is **off by default**. Press **w** for saved workspaces. Python 3.9+ and tmux 3.2+ are required on each computer using this experiment; it covers the default tmux server only. No daemon or remote Delux installation is required.

While enabled, Delux periodically records discovered tmux sessions, including sessions started outside Delux: windows, pane layouts, directories, and exact OMP conversation identities where the optional recorder has reported them. Metadata is saved on the session's computer under `$XDG_STATE_HOME/delux/workspaces/` (normally `~/.local/state/delux/workspaces/`). A separate local catalog beside picker state (`state.json.workspaces.json`, bounded to 8 MiB/1024 records) keeps recovery metadata out of the 64 KiB preferences budget; old embedded records migrate on the next update. Each computer retains at most 128 records and 768 KiB of metadata: explicitly forget unused workspaces to make room. Nothing is restarted automatically, and arbitrary shell commands are never replayed.

The workspace list distinguishes **Running**, **Missing**, **Checking**, **Unavailable**, and **Unknown**. Missing means a successful recent check found that exact runtime absent; an SSH error or unreachable computer is not proof that a session stopped. Delux does not infer an OOM kill or reboot as the cause.

- **Enter / Tab:** open a running workspace, or review a restart of one confirmed missing.
- **x:** review stopping a running workspace. Delux records its structure before ending that exact tmux session. This frees process memory, but is not hibernation: unsaved data and in-flight work can be lost.
- **f:** review forgetting a workspace record, without ending its processes or deleting OMP history. For an unavailable computer, confirmation removes only the local copy; the remote record and recording are unchanged, and the record may return after reconnecting.
- **r:** refresh computers and recovery metadata. Restart, stop, forget, and installation require an explicit **y** confirmation; Enter does not approve them.

Restart recreates the saved windows and panes and lets them resize to the attached terminal. Ordinary panes open fresh `/bin/sh` shells in their saved directories; arbitrary programs, shell variables, and unsaved process memory are not restored. Recorded OMP panes resume their exact saved conversations, not whichever conversation was most recent. A failed OMP launch keeps its pane, diagnostic scrollback and conversation identity for inspection. OMP must be installed and available in the computer's noninteractive PATH, with authentication usable in that environment. Missing history or conflicting live sessions stop recovery. An interrupted request may already have changed the computer: refresh before trying again; Delux never automatically retries a restart.

A partially interrupted restart retains a durable uncertainty marker and refuses replay, even if its SSH process died. Inspect the computer first. Forget permanently abandons that saved recovery record; it does not offer a retry, and the existing runtime stays excluded from recording. OMP history is retained for manual resume in a newly created session. Successfully completed restarts retain the original workspace ID.

For exact OMP recovery, open **F2**, choose **Computer** with Left/Right, then **Set up exact OMP recovery**. Enter the OMP profile (blank for default), review the installation and press **y**. This installs a separate `delux-workspaces.ts` extension in that profile; enabling the experiment alone installs nothing. Restart/resume an already-running OMP yourself at a safe point so it loads the extension. The recorder tracks the main conversation as it starts, switches or branches, including OMP launched manually inside tmux while Delux is closed. Subagents do not replace the main conversation. A conversation is only recoverable after OMP has actually persisted it.

Disabling the experiment retains records and OMP history, hides the workspace browser, and queues recorder shutdowns for previously enabled computers in the current discovery scope. **An offline or out-of-scope computer can keep recording until Delux reaches it again**; Settings shows pending shutdowns. Merely quitting Delux does not disable a previously enabled worker recorder. Recovery is not backup: deleting a computer's OMP history or losing its disk cannot be repaired from the workspace metadata.

**Before enabling recovery, back up your Delux state file.** Enabling it writes fields that Delux 0.3.0 and older reject. For a downgrade, first disable recovery and let reachable computers acknowledge recorder shutdown, then preserve a copy of the current state and workspace catalog and restore your pre-experiment state backup. Offline computers can keep recording until reached; downgrading does not stop them. Do not delete OMP history to reset Delux settings.

### Agent status

On tmux versions that support OSC 7501 program status (newer than 3.8), tools that emit it show their status with no setup. For older tmux versions or tools that do not emit it, run this on each computer where agents run inside tmux:

```sh
delux agents install          # wire detected Claude Code, Codex, Gemini CLI, OpenCode, Pi and OMP
delux agents                  # show what is found and wired
```

Pi and OMP share one adapter; if their resolved extension directories are the same, uninstalling either removes reporting for both. OMP named profiles are supported: for example, `OMP_PROFILE=work delux agents install omp`.

Other tools with a compatible hooks file can be described in `~/.config/delux/agents/<id>.json` (or the corresponding `XDG_CONFIG_HOME` directory). See [Define your own agent](adapters/README.md#define-your-own-agent) for the format and limits.

For Codex, open Codex and run `/hooks` once to trust the new hooks. Restart agent sessions that were already running. Use `delux agents install NAME` to select a tool, or `delux agents uninstall [NAME...]` to remove Delux reporting.

For any other tool, call `delux agent-status set working`, `delux agent-status set waiting` (or `blocked`), `delux agent-status set done`, or `delux agent-status set error` from its hooks, and `delux agent-status clear` on session start/end. These commands do nothing outside tmux and silently ignore tmux failures.

The states shown are `working`, `waiting`, `done`, and `error` (failed and stopped); `idle` shows nothing. Native program status takes precedence over installed hooks. Delux shows status in the picker and `delux list`; JSON sessions include `agent` as `null` or an object with `state` and optional timestamp `since` (`null` when absent). The reporter supplies a Unix timestamp; native status has none. A `working` status becomes stale after ten minutes without a newer status or pane output. The [adapter contract](adapters/README.md) also supports setting the tmux option directly.

### A few boundaries

Delux uses the **default tmux server**, not custom `tmux -L` / `-S` servers. Creation is explicit and never replaces an existing session. After a timeout or cancellation, Delux rescans without retrying creation: the session may already exist.

Session ages show when output last changed; explicit agent status separately reports whether an agent is working, waiting, done, or stopped with an error.

The embedded terminal supports keyboard input and mouse-wheel scrolling. Clicks focus Delux panes but are not forwarded to terminal applications; dragging, terminal graphics, and advanced keyboard protocols are unsupported. Use `delux attach` when you need your terminal's full behavior. Inside the same local tmux server, selecting a session switches your current client instead of nesting it.

## Configuration

The CLI uses `~/.ssh/config` for users, keys, ports, jump hosts, and aliases. It doesn't store passwords or private keys. SSH forwarding is disabled; see the [security model](SECURITY.md#security-model). The iPhone companion stores its own credentials as described below.

To always include or ignore computers, create `~/.config/delux/cli.json`:

```json
{
  "hosts": {
    "dev-linux": "my-linux-ssh-alias",
    "mac-mini": "alice@mac-mini"
  },
  "lan": {
    "alice@mac-mini": { "hostname": "mac-mini.local", "port": 22 }
  },
  "ignore": ["retired-box"]
}
```

`names` optionally maps a `hosts` key to a friendly display name, for example `"names": {"dev-linux": "Development Linux"}`. Saving an SSH username preserves the discovered name separately from the stable routing key, so a discovery failure does not replace it with a Tailscale node ID. For an existing ID-keyed entry, add its friendly name under the same key in `names`; do not rename the routing key or change its destination. Use the updated CLI before adding this field: older versions reject it.

`lan` supplies preferred addresses for computers that do not advertise SSH or whose LAN name differs. Keys are the complete SSH **destination**, including any `user@` prefix—not the display name in `hosts`. The port defaults to 22. Explicit `--host` requests also honor these mappings. Both addresses must present the same trusted host identity. ProxyJump, ProxyCommand, hostname canonicalization and route-dependent SSH settings conservatively retain the normal destination.

`--config PATH` selects another file. Configuration and state also respect `XDG_CONFIG_HOME` and `XDG_STATE_HOME`. [Discovery rules and local storage](SECURITY.md#discovery-and-local-data) cover shared computers, matching, and saved preferences.

## iPhone companion (source build)

`ios/` contains a native SwiftUI dashboard and SwiftTerm terminal over Apple's SwiftNIO SSH. In **Browse**, choose a nearby computer and enter its SSH username and password. Verify its host-key fingerprint to see its tmux sessions. You can also enter a hostname or IP address manually. Open a terminal or create a session with a directory and optional command. The app connects directly without a Delux daemon or wallet on the server.

Swipe vertically in the terminal to scroll; flick to coast and touch to stop. Long-press and choose **Select** to select and copy text. Remote scrolling uses iOS drag and deceleration with speed matched to tmux's default five-line wheel bindings. Remote apps still control their scroll steps, and SSH latency affects when text redraws. Delux does not change your tmux bindings.

The dashboard starts in **Browse** and remembers your Attention/Browse choice. Cards show waiting sessions, errors and, when the harness supports them, native questions and suggested replies. Reply/open and **Later** actions sit above a short, phone-width excerpt of recent output; **Show Terminal** opens the complete captured context separately. Later snoozes that request for 15 minutes. Restore it from Later at any time; a changed request appears independently. **Coverage** names sessions without reported status and unavailable computers; **Browse** retains the full computer/session list.

Coverage distinguishes **Idle · reporter connected** from **Unverified**. Idle requires a fresh, authenticated connection and explicit idle activity from the reporter; an empty card list or an installed file is not proof. Older reporters that answer the connection check without activity metadata show **Reporter connected · activity unknown**, not Idle. Failed, expired, offline or mismatched session-lifetime checks cannot retain a connected label. These labels also appear in Browse; they do not grant native reply capability.

For status-only reporters, Later applies to that session's reported state, not terminal text; clock ticks and redraws do not undo the snooze. Only compatible native interaction APIs identify individual requests.

Tap **Set up reporting** below Coverage to inspect saved computers over SSH and review an installation. Running terminals stay connected; Delux never restarts agents. Pi, OMP and OpenCode reporting can be installed without a Delux binary on the server.

Reporting setup can follow an OMP profile's `agent` symlink only to an owned, non-shared-writable directory inside the same OMP configuration root; confirmation names the resolved reporter file. Further symlinks remain blocked. Stopped/background agents do not make detection ambiguous when one agent is provably in the pane's foreground process group. Installing a reporter does not retroactively load it into running agents: reload or resume them at a safe point, then check for an observed status or a live reporter connection in Coverage. A newly started idle reporter does not need a throwaway conversation turn to establish coverage.

Interactive cards require both the bundled reporter and a harness implementing `getAttentionInteractions` and `respondToAttentionInteraction`. **Installed OMP 19.2.1 does not expose these APIs.** Its status cards still support terminal access and Later, but installing a reporter does not enable remote forms or suggested replies. Live idle coverage was also verified with installed OMP 19.4.2; that establishes reporting, not native interaction support. Full OMP integration currently depends on the separate, unreleased OMP source changes; Delux does not upgrade OMP or restart running agents.

On a compatible harness, review the exact reply, choice or form values before explicitly sending. Answers target the captured native request and revision over a separate SSH channel, not simulated terminal keystrokes. Stale requests cannot be answered, and an unconfirmed delivery is not retried automatically. Remote form scripts and network requests are blocked; the harness validates submitted values. If delivery is uncertain, inspect the session before answering again.

Long-press a session row and choose **End Session…**, or use the terminal's session-actions menu. The confirmation names the session and SSH destination and defaults to **Cancel**. Ending closes every window and pane in that session; leaving the terminal or backgrounding the app does not.

In a connected terminal, choose **Attach**, then **Photos**, **Camera**, or **Files**. Delux uploads files up to 100 MiB over a separate SSH connection and inserts the quoted remote path at the cursor. It does not press Return or submit a prompt. Photos uses a compatible image format; choose Files to upload the original unchanged. Uploads use private temporary directories on the computer; move a file if you need to keep it beyond system cleanup. Cancel stops an unfinished transfer. A connection loss after the upload completes can leave a remote file without inserting its path.

New connections use password authentication. **Advanced Settings** also offers a generated per-computer Ed25519 key. Copy its public key into that server account's `authorized_keys`. Existing key connections keep their keys and authentication method. After installing a missing public key, choose **Retry Saved Key**. Missing or rejected passwords offer **Sign In**; network failures do not request credentials. Credentials stay in the device-only Keychain. Verify the server fingerprint through another trusted channel before connecting. Forgetting a trusted fingerprint is an explicit action in Edit Computer.

**Nearby computers** in Browse lists LAN SSH advertisements. After a saved computer whose host key you verified connects, Delux can also run its `tailscale status --json` over SSH and list that tailnet's online Linux and macOS computers owned by the same user. Enable Tailscale on this iPhone to reach those addresses; a peer being visible from another computer does not guarantee this phone can reach it. Tap one to sign in, or use **Enter an Address Manually**; pull to refresh checks again. Add/Edit Computer also lets you pair an advertised LAN address with a saved computer without duplicating its credentials. Allow Local Network access when iOS asks. Discovery never transfers credentials, grants host trust, or trusts another computer's host key.

First-time host-key verification uses the primary address. After a fingerprint is pinned, LAN gets a 750 ms head start; the primary connection starts immediately if LAN fails, or after that delay if LAN stalls. The first fully authenticated connection wins, and both routes must match the same pin before credentials are loaded. The dashboard and terminal show **LAN** when that route wins. Active terminals do not migrate mid-session, and commands are not retried across routes.

To build with Xcode and XcodeGen installed:

```sh
cd ios
xcodegen generate
open Delux.xcodeproj
```

Choose the **Delux** scheme and an iPhone simulator; **Product → Test** runs its tests. Xcode 26.4.1 is the locally tested toolchain. For a physical iPhone, select your signing team in Xcode and enable Developer Mode on the phone. SwiftTerm's pinned build-information plugin needs Xcode approval; command-line builds use `-skipPackagePluginValidation`. Simulator builds still need ad-hoc signing (`CODE_SIGN_IDENTITY=-`), not `CODE_SIGNING_ALLOWED=NO`, because Keychain requires application entitlements. `project.yml` is the project source; regenerate the project after changing it. Package versions are locked in the shared `Package.resolved`.

LAN connections do not require Tailscale. Connect through the separate Tailscale iOS app when the primary address needs it. Desktop SSH aliases, ProxyJump, imported private keys and keyboard-interactive/MFA are not supported. The app closes SSH connections in the background and reconnects to the saved session lifetime when reopened; remote tmux sessions keep running. There are no background notifications or universal agent-approval buttons: unsupported requests must be answered inside the actual terminal. No App Store or TestFlight release is published. **About Delux** (the info button in Browse) shows the privacy notice, GPL license, and third-party notices.

### TestFlight preparation

The local packaging helper never uploads, changes your Apple account, or requests provisioning updates. It requires Python 3, Xcode, and XcodeGen. Start from reviewed source; a dirty working tree produces a preparation artifact, not a distribution-ready release.

```bash
python3 scripts/ios-testflight.py validate-source
python3 -m unittest discover -s scripts -p 'test_ios_*.py'
release_dir=$(mktemp -d /tmp/delux-ios-release-XXXXXX)
python3 scripts/ios-testflight.py archive --unsigned --build-number 2 --output "$release_dir/preparation"
```

This creates a generic-iPhone **Release** archive, matching dSYM, and a source-revision/dirty-state receipt. Unsigned archives cannot be installed or exported for TestFlight. Local checks validate packaging, not Apple's acceptance or the legal accuracy of privacy/export declarations. Output directories must be new; nothing is overwritten. Every uploaded build needs an explicit, unused build number for its app version.

After enrollment, configure the enrolled team and signing assets in Xcode, register `sh.delux.ios` if available, and create the App Store Connect app record. Set `DELUX_DEVELOPMENT_TEAM` in your shell to that team's ten-character ID; do not use the Personal Team ID. Then create a **new signed archive**:

```bash
python3 scripts/ios-testflight.py archive --build-number 3 --output "$release_dir/signed"
python3 scripts/ios-testflight.py export --archive "$release_dir/signed/Delux.xcarchive" --output "$release_dir/export"
```

Export remains local. The checked-in options select **internal-only TestFlight** and preserve the supplied build number. An internal-only build cannot later be promoted to external TestFlight or the App Store; external testing needs a separately reviewed distribution configuration and a new build. After the gates below are resolved, open the signed archive in Xcode Organizer, validate it with Apple, and explicitly choose **TestFlight Internal Only** when uploading. Wait for processing and encryption-compliance clearance before assigning it to an internal tester group. Internal testers must be eligible App Store Connect users; do not grant account access merely to avoid external beta review.

[TestFlight metadata](ios/TestFlight.json) contains the app-record values, beta description, testing instructions, and review notes. Supply your own monitored feedback email and review contact information; external review also needs an isolated, reachable demo SSH computer, its fingerprint, and temporary credentials submitted privately. No credentials belong in the repository.

**Distribution gates, including after enrollment:**

- **SDK privacy:** pinned SwiftTerm 1.20.0 compiles Kitty local-file/shared-memory transports using `stat`/`fstat` without an SDK privacy manifest. SwiftTerm 1.21.0 disables those transports by default but still compiles the APIs without a manifest; upgrading alone is not an established fix. Resolve this in the SDK before distribution. Do not invent an app-level reason or unrelated resource bundle to hide it. The app's manifest declares only its own APIs: UserDefaults (`CA92.1`) and `fstat` on staged attachments inside the app container (`C617.1`). NIOPosix and Crypto carry their own SDK manifests.
- **License:** Delux is GPL-3.0-or-later. Review compatibility with Apple's distribution terms and corresponding-source obligations before conveying a build. Bundling licenses does not supply an exception or permission to relicense contributors' work.
- **Encryption:** complete Apple's export-compliance determination. The pinned Swift Crypto `Crypto` product uses Apple's CryptoKit on iOS; its BoringSSL implementation is not selected for that product. Confirm the final archive and intended distribution territories rather than assuming that merely using SSH either requires documentation or qualifies for an exemption. `ITSAppUsesNonExemptEncryption` is deliberately unset until that determination.
- **Privacy and provenance:** review the exact release source and dependencies, publish and verify a public URL for the [privacy notice](ios/Delux/Legal/PRIVACY.txt), and preserve the corresponding source for the shipped build. TestFlight automatically shares crash/usage data with Apple and the developer; the notice distinguishes that from Delux's own direct SSH connections and attachment uploads.

The dashboard's **About Delux** screen exposes the privacy notice, GPL license, and complete third-party notices. To check notices against the exact resolved packages after an archive:

```bash
python3 scripts/ios-notices.py --checkouts "$release_dir/preparation/DerivedData/SourcePackages/checkouts" --check
```

Dependency updates require a new license audit and updated audited pins before regeneration; the generator rejects stale pins, modified checkouts, and missing licenses. It runs offline. SDK privacy manifests must also be inspected in the final archive; the source checker cannot establish SDK compliance.

Apple references: [TestFlight overview](https://developer.apple.com/help/app-store-connect/test-a-beta-version/testflight-overview), [SDK privacy packaging](https://developer.apple.com/documentation/bundleresources/adding-a-privacy-manifest-to-your-app-or-third-party-sdk), [export compliance](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance), and [beta review information](https://developer.apple.com/help/app-store-connect/test-a-beta-version/provide-test-information).

## Contributing

This is a personal side project. Bug reports, small fixes, and ideas are welcome; please open an issue before starting a larger change.

See [CONTRIBUTING.md](CONTRIBUTING.md) for development and DCO sign-offs. Report vulnerabilities [privately](SECURITY.md). [Verification notes](docs/verification.md) record tested platforms and remaining gaps.

## Acknowledgements

The CLI uses [tmux](https://github.com/tmux/tmux), [OpenSSH](https://www.openssh.com), [Tailscale](https://tailscale.com), [Ratatui](https://ratatui.rs) and [vt100](https://github.com/doy/vt100-rust). The iPhone companion adds [SwiftTerm](https://github.com/migueldeicaza/SwiftTerm) and [SwiftNIO SSH](https://github.com/apple/swift-nio-ssh). Thank you to the people who make them.

## License

[GPL-3.0-or-later](LICENSE). Copyright 2026 William Chen.
