# Maple Work

Maple Work is the desktop app in `apps/maple-agent/`, built with
[GPUI](https://crates.io/crates/gpui). Its Cargo package is `maple-agent-app`
and its executable is `maple-agent`.

The same binary also runs as an Agent Client Protocol (ACP) agent and as an
OpenAI-compatible proxy. See "Command line" below.

You can chat without pairing a computer on [iPhone and iPad](docs/iphone-controller.md#chat-on-this-device)
and [Android](docs/android-controller.md#chat-on-this-phone). The device runs
Work’s agent loop and saves the conversation. Use [Code Mode](docs/phone-code-mode.md)
to work on copies of documents and export new drafts. Python runs on the
device. Model requests and web tools still use Maple. Both the SwiftUI and
Jetpack Compose apps put local chats
and tasks on paired computers in **Workspaces**. They use the same Rust
remote controller as desktop.

## Layout

```
app/                  The maple-agent binary. Owns the window, login, chat,
                      settings, notifications, and the backend adapter.
crates/maple-agent/   Desktop task runtime, account-scoped task storage,
                      computer tools and ACP server.
crates/maple-work-session/
                      Shared Pi session driver, Maple provider, permission
                      decisions, web tools and transcript projection.
crates/maple-agent-kdf/
                      Argon2id scratch memory for the encrypted store.
crates/maple-agent-updater/
                      Signed update discovery, download and installation.
crates/maple-billing/ HTTP client for the Maple billing API.
crates/maple-code-mode/
                      Bundled CPython workers for tasks.
crates/pi-ai/         Model messages, streaming events and an OpenAI-compatible
                      provider, after Pi's pi-ai package.
crates/pi-agent-core/ The agent loop with tools, hooks and message queues, after
                      Pi's pi-agent-core package.
crates/pi-coding-agent/
                      Sessions as an append-only tree, compaction, skills and
                      prompt templates, the extension API, the built-in tools
                      and the agent session, after Pi's coding-agent core. The
                      pi-* crates have no Maple dependencies.
crates/rquickjs-compat/
                      The rquickjs 0.14 API the pinned CUA driver needs, on the
                      patched 0.15 engine. Remove once CUA moves to 0.15.
crates/store-bench/   Local store benchmarks.
crates/maple-work-auth/
                      Shared browser sign-in and one-use loopback return.
crates/maple-work-remote/
                      The remote protocol and controller shared with desktop.
crates/maple-work-voice/
                      Shared audio formats, spoken text and playback options.
crates/maple-work-mobile/
                      Mobile account, foreground session, state and actions.
ios/                  SwiftUI views and the universal iPhone and iPad project.
android/              Compose UI, Android platform services and Gradle app.
docs/                 Architecture, UI, testing and release guides.
scripts/              Build, packaging and verification tools.
```

The Pi crates' embedding adaptations and upstream review process are recorded
in [crates/UPSTREAM.md](crates/UPSTREAM.md).

### Backend / frontend boundary

`app/src/backend.rs` is the asynchronous client facade. `app/src/host.rs`
starts or joins one OS-local host; `backend/local.rs` owns account credentials,
local persistence, and the Maple runtime inside that host. GPUI owns presentation
and native permission prompts. The ACP adapter forwards stdio to the same host,
which projects shared task events onto ACP. Pi remains the agent loop; it has no
knowledge of frontends or IPC. See [local host](docs/local-host.md) and
[local storage, unlock passwords and backups](docs/local-store.md).

This version starts fresh in `store-v1/`. Previous application data is left
untouched, with no import, fallback reads or cleanup. General Markdown
instructions, skills and prompt resources retain their file-loading behavior.
Password-setting controls remain debug-only pending native release qualification.

The runtime began as a copy of Research’s Tauri agent with Tauri removed, and
now runs tasks on the pi-* crates instead of an embedded Goose. Research has no
agent runtime; its desktop Agent page points users to Maple Work.

## Features

- Sign in with email and password, or with GitHub, Google, or Apple OAuth.
  Packaged Dev and Prod use hosted browser sign-in and an automatic loopback
  return; unpackaged builds retain the callback URL paste flow. Hosted sign-in
  requires the matching Auth host and provider/backend callback configuration;
  building the client does not deploy those services.
  The session persists in the private local store so the next unlocked launch
  and the `acp` mode skip sign-in. The window opens while the saved session is
  checked, and a check that cannot reach the server keeps the credentials
  for the next launch; only a refusal from the server signs the user out.
- Agent chat with streaming Markdown, tool calls, agent questions, image
  attachments (`+`, paste, or drag and drop), and a per-message Copy button.
  The composer's frame says when a task is compacting, and nothing else
  about its context window.
- Each task has a permission mode: Read only, Auto or Full access. The strip
  above the composer shows it with the task's integrations, on a new task
  and in a conversation alike. A System One classifier judges each tool
  call, and what it does not clear asks the user. See
  [permission modes](docs/permissions.md).
- A task can switch models between messages: its model menu offers every
  model, a pick applies from the next message, and the transcript notes the
  switch. When the new model's context window is smaller, the model that
  wrote the history summarizes it before the next message if it no longer
  fits, as `crates/maple-agent/src/agent/switch_compaction.rs` describes.
- Shell tool calls start in the task's saved folder on the execution computer.
  A `cd` inside a command does not affect later calls. Repository searches
  should name the intended checkout/worktree with explicit absolute paths.
  Maple supplies a 30-minute default deadline to allow slow builds, and the
  call can request a longer
  `timeout` explicitly. Search guidance asks for a short timeout (normally
  30 seconds) and a narrower scope if it expires; that shorter limit applies
  only when the call requests it.
  Quiet commands refresh their timeline row every five seconds with their
  starting folder, elapsed time, time since output and deadline. Tool cards do
  not display these details. Stop and deadlines use Pi's process-group cleanup
  on Unix (process-tree cleanup on Windows).
  Maple bounds the whole operation, including setup and stdin delivery, and allows
  up to one second for cooperative cancellation before dropping a stuck operation.
  The execution policy and progress reporting live in Maple; the Pi crates are unchanged.
  These are execution safeguards, not a filesystem sandbox: repository searches
  must still choose the correct folder and bounded scope, and deliberately
  detached processes can escape a Unix process group. `head` bounds output,
  not runtime.
- A build that bundles CPython registers `python`, switched off by default;
  turn it on in Settings → Tools. It is a persistent scratchpad with one
  interpreter per loaded task, started on first use in the task's folder with
  the shell's PATH, keeping variables, imports and background asyncio work
  between calls, which run one at a time. At most four run per host; another
  task's need discards the least recently used idle one, and archiving,
  unloading or restarting discards it too, with the model told on its next
  call. See [Python scratchpad](docs/python-code-mode.md).
- Slash commands in the composer: `/btw` asks a side question the task
  never sees, plus `/compact`, `/new`, `/pin`, `/model`, and `/help`.
  Skills and prompt templates appear in the same list.
- [Instructions, skills and prompts](#instructions-skills-and-prompts).
  The model sees skill descriptions and loads individual skills as needed.
- The task's latest todo list stays pinned above the composer.
- External agents: a task can hand work to Codex, Claude Code, Grok Build, or
  Antigravity installed on this computer with the `agent_start`, `agent_send`,
  `agent_status`, `agent_cancel`, `list_agent_providers`, and `list_agent_models`
  tools while the provider is enabled in Settings and selected on the task.
  Each agent runs in the project with its own account and context. Maple accepts
  Codex and Claude Code approval requests automatically. Grok Build and
  Antigravity requests go through the task's permission gate. Agent questions
  go to the calling model, which can ask you through Maple's question
  card. Agent progress streams into the tool call's row. The row above
  the composer shows elapsed time and a Stop button. A
  background agent keeps its row after the turn ends, and Maple tells the
  task when it finishes, with a bounded result the model reads after the
  running turn or in a turn Maple starts. Three skills, `/handoff`, `/committee`,
  and `/advisor`, teach the task when and how to delegate. See
  [`docs/external-agents.md`](docs/external-agents.md).
- Voice: dictate a message with the microphone button, and read any
  message aloud. Both use Maple's speech models; the voice and speed
  are settings.
- The composer spell checks as you type; right-click a word for
  suggestions or to add it to your dictionary.
- Message queue: Enter during a run queues the message for the next turn by
  default. Settings → General → Steer messages into active runs makes Enter
  and Send steer new messages instead; this viewing-computer preference also
  applies to remote tasks. Ctrl+Enter (Cmd+Enter) always steers. The composer
  has one round button. With an empty field it dictates (or waits, without
  speech), and it becomes Stop while a run is active. Typing or attaching a
  file turns it into Send. During a run it becomes Queue, or keeps the arrow
  when new messages steer; a built-in command such as `/model` or a side
  question still goes at once. Beside Send, Queue and Stop the microphone
  waits, so a follow-up can be dictated during a run. Queued
  messages can be sent now, edited in the composer (ordinary submission keeps
  the message's place in the queue), or removed.
- Sidebar search filters tasks and projects by name; Escape clears it.
- Up and Down in an empty composer recall prompts sent in this window.
- Optional composer-only Vim editing provides Normal, Insert, and characterwise
  and linewise Visual modes, Unicode-aware motions and text objects, operators
  and counts, an unnamed register, undo/redo transactions, and structured dot
  repeat. Enable it under General settings; every other text field stays
  standard.
- Optional application Vim navigation moves a stable semantic selection through
  Chat sidebar and transcript rows, modal choices, and Settings controls. It is
  independent of composer Vim and leaves ordinary text fields unchanged.
- Projects (working directories) with pinned and recent roots, rename,
  open in the file manager, and remove. The home directory and the
  directory the app was launched from are trusted by default. Other
  projects that provide skills, prompt templates, or a `.maple/SYSTEM.md`
  ask once for a trust decision before those load.
  Project display names belong to the execution computer's daemon and account.
  Renaming from its desktop or a paired controller updates connected views and
  persists across restarts without changing the folder path. The owner supplies
  the default workspace label too. Personal pins remain desktop preferences.
- Sidebar organization by Project, Connection, Status, or In one list, with
  Last updated or Manual order for tasks. Connection becomes available after
  another computer is added, including while it is offline. Project views keep
  known empty projects visible. Project and connection order stays stable;
  dragging rearranges the sidebar without changing a task's project, computer
  or status. Dragging a task silently selects Manual order, which persists
  across grouping changes and restarts; new tasks appear at the top. Pinned
  tasks sit above the grouping header; their own drag order does not change
  the position they return to when unpinned. Sidebar menus open toward the
  main pane so the list stays visible. Tasks also support rename, archive,
  and restore. Unknown or malformed View preferences fall back to defaults.
- Settings: General (appearance, tool call details, desktop notifications,
  tool call summaries, composer Vim, application Vim, the speech voice
  and speed, and the `maple-agent` command), Keyboard Shortcuts, Additional instructions, Integrations
  (detected built-ins and custom MCP servers), Tools (which of Maple's tools
  tasks offer the model, with one Web switch for `web_search` and `open_url`;
  a change reaches open tasks from their next request, and the page asks for a
  paired computer running an older Maple to be updated), Usage (plan meters and
  usage history from the billing API), and About. Usage charts name the five
  most-used models for the selected range and metric; the per-model table lists
  every model that ran.
- Dark and light themes; the default follows the system.
  On Linux, the protected GUI starts a portal-only child of the same executable
  (`--internal-theme-watch`). The child receives only desktop-bus environment,
  never opens Maple state, disables core dumps, and exits when its parent pipe
  closes. Only the child remains debugger-accessible for portal identification.
  Setup has a two-second background deadline; unavailable portals do not block
  launch. Explicit Dark/Light settings override system updates.
- Native file and folder dialogs for attachments and project folders. On
  Linux the same kind of child (`--internal-file-chooser`) makes the one portal
  request and prints only the chosen `file:` URIs; the GUI reads the files
  itself. The dialog is parented to the Maple window and closes if the child's
  parent pipe closes.
- Billing status from the Maple billing API.
- Desktop notifications when a task finishes or asks a question while the
  window is not focused.
- Packaged Prod downloads [signed updates](#update-and-release-boundary)
  in the background by default. Choose **Restart to Update** to install.
  Read-only installations offer a manual download link instead.
- Window size and maximized state persist between launches.

### Integrations preview

On macOS, Linux and Windows, Settings > Integrations can set up computer use inside
Maple itself. The embedded CUA runtime uses the pinned Cua Driver Rust SDK; it
does not need a separate daemon, executable, or MCP child process.

On macOS, setup reports and requests Accessibility and Screen Recording for
Maple's own app identity. Grants held by a separately installed CuaDriver app
do not transfer to Maple. On Linux the desktop portal asks for consent the
first time a task captures the screen or sends input. Under GNOME on Wayland
the `winrects@cua` GNOME Shell extension that ships with the SDK is required,
because Mutter exposes no window geometry or screen capture to an ordinary
client; Settings reports it as an unmet requirement until it is installed and
the session has been restarted once. Windows asks for no permission at all, so
enabling computer use in Settings is the only consent step there.

A desktop task with CUA on gets its tools as `cua-driver__<tool>`, bound
anew at each run. CUA keeps its native screenshot defaults. Every model
receives full accessibility text plus a bounded projection of exact structured
grounding data such as window IDs and element tokens. Vision models retain the
image blocks, fitted like every tool image; text-only models instead receive a
CUA-specific description from Maple's existing Gemma image helper, with raw
screenshot blocks removed before the primary-model request. Maple owns the
task-scoped session lifecycle and prevents models from mixing standalone CLI or
other MCP session identities into the embedded transport.

Enabling an integration sets a device-local default for new tasks. A new
desktop task records every external coding agent enabled in Settings and keeps
that independent per-task list in the composer. It likewise records its own
CUA choice once CUA is set up on the device; a task with no CUA choice has it off.
On a Tinfoil confidential sandbox with its managed X11 desktop available, CUA
is on by default for new tasks and the Settings switch shows it on; switching
it off saves an explicit device choice. Other hosts keep it off until enabled.
Maple no longer looks for a separately installed CuaDriver application: a
custom server under one of CUA's names never runs for a task, and a device
setting that selected the external backend reads as not set up. Custom STDIO
and Streamable HTTP MCP servers are account-scoped configuration in this
computer's local store. Their definitions and secrets do not automatically roam.

The embedded design, migration rules, privacy boundary, and preview limits are
documented in [`docs/embedded-cua.md`](docs/embedded-cua.md).

#### Custom MCP servers

Settings > Integrations also keeps custom MCP servers: a command Maple starts
(stdio) or a Streamable HTTP endpoint, each with environment variables,
headers, and a per-request timeout. New tasks, including those created over
ACP, inherit each server's Settings switch unless their project has a saved
choice. Switching a custom MCP server in a new-task draft saves that project's
choice on this machine; switching one in an existing task changes only that task.
Switching projects on a draft
reloads the target project's choices. Off servers remain in the menu.
A task's servers start when it runs; its first prompt waits up to ten seconds
for them, and a server that connects later joins from the next prompt. Their
tools reach the model as `mcp__<server>__<tool>`, and their instructions join
the system prompt. A server that fails to connect is named once in a notice
and tried again at the task's next run. Server definition edits in Settings
apply from a task's next run.

A stdio server runs in the task's folder with the login shell's PATH, in its
own process group; it is stopped by closing its input, then SIGTERM, then
SIGKILL. For an HTTP server, `$NAME` and `${NAME}` in the URL and in header
values are filled in from the server's environment variables, and redirects
are not followed. Errors leave out the endpoint's query and these saved values.
MCP resources and prompts are not supported yet.

Settings > Integrations also lists well-known apps from the bundled
`crates/maple-agent/src/agent/mcp/catalog.json`, a subset of the MCP registry's
`server.json`, so adding an app needs no code. Connecting one, or choosing
**Sign in with browser** for a custom HTTP server, signs in on this computer: the
browser returns to a loopback listener, Maple registers itself with the server
(Dynamic Client Registration) or, where a server says it knows clients by their
address, names itself by the callback's origin, and tokens stay in this computer's
store. A new connection is on for new tasks until someone turns it off. A server
that only accepts registered apps cannot be signed in to yet, and neither can a
paired computer from its controller.

Some apps run at an address that depends on the person's setup, such as Vana
Desktop and Home Assistant. Their entry gives the usual address, which Connect
tries first, and a pop-up asks for another only if nothing is there.
Sign-in takes any `http://` or `https://` address. Over plain HTTP every sign-in
request stays on the address given, and tokens can be read on the way.

Some catalog apps run on this computer, such as Playwright and, on macOS, Xcode.
An entry names a pinned package or a command, what must be installed first, and
which platforms it runs on, so these need no code either. Connect checks the
requirements, starts the app, lists its tools and saves it as an ordinary stdio
server. Node.js and uv come from the login shell's PATH. If one is missing, the
card says what is needed and links to it.

HTTP servers use the stateless `2026-07-28` revision of MCP when they offer it,
and the `initialize` handshake otherwise. Stdio servers keep the handshake, since
an older server may only answer the revision's probe by timing out. Only stdio
servers are offered the task's folder as a root.

#### Claude Code

Settings > Integrations lists Claude Code (`claude`) alongside Codex, with the
same per-task selection, streamed activity, question handling and Stop control.
Install the Claude Code CLI on the app's PATH and sign in using
`claude auth login`. Maple uses a Rust transport adapted from Goose's Claude
Code provider. The CLI is the only external runtime dependency. The integration
starts off. Once enabled in Settings, it starts selected in new desktop tasks.
Each task can opt out. See
[external agents](docs/external-agents.md#how-claude-code-is-driven).

#### Codex

Settings > Integrations also lists the Codex CLI when `codex` is on the PATH
(the login shell's PATH on macOS). The card shows the installed version and
whether Codex is signed in; Maple never runs Codex's sign-in itself. The
toggle starts off. New desktop tasks start with Codex selected when enabled
in Settings. Existing tasks retain their choices across relaunches, including
explicit off. Disabling Codex in Settings blocks a saved selection. See
[delegation skills](docs/external-agents.md#skills) for what Maple installs.
Codex needs version 0.143 or newer.

#### Grok Build and Antigravity

Settings > Integrations also supports Grok Build (`grok`) and Antigravity
(`agy`). Both use [ACP](docs/external-agents.md#how-acp-agents-are-driven)
and route approval requests through the task's permission mode.

### Composer Vim preview

Turn on **Vim mode in composer** in General settings. The composer opens in
Normal mode and shows a small `NORMAL`, `INSERT`, `VISUAL`, or `VISUAL LINE`
badge; login, search, rename, settings, prompt, question, and MCP fields keep
their ordinary editing behavior.

- Motions: `h/j/k/l`, `w/b/e`, `W/B/E`, `ge/gE`, `0/^/$`, `gg/G`, `{`/`}`,
  `%`, and `f/F/t/T` with `;` and `,`.
- Operators: `d`, `c`, `y`, `g~`, `gu`, and `gU` with any motion or text
  object, doubled for lines (`dd`, `cc`, `yy`, `g~~`, `guu`, `gUU`).
- Text objects after `i` or `a`: `w`, `W`, `p`, quotes (`"`, `'`, `` ` ``),
  and brackets (`(`/`b`, `[`, `{`/`B`, `<`).
- Edits: `i/a/I/A/o/O`, `x/X`, `s/S`, `C/D/Y`, `r`, `~`, `J`, `p/P`, `u`,
  `Ctrl-R`, and structured `.` repeat, all with counts.
- Visual: `v` and `V`, `o` to swap ends, and the operators above plus `r`,
  `~`, `u`, `U`, and `J`. The capital `S/C/D/X/Y` act on whole lines.
- Insert: `Ctrl-W` deletes a word, `Ctrl-U` deletes to the indentation, and
  `Ctrl-H` deletes a character.

Arrow keys also move in Normal and Visual modes. Escape leaves Insert or
Visual for Normal and cancels a pending `f`, `r`, or text object; Enter sends
in Insert or Normal, while Shift-Enter inserts a newline only in Insert.

Behavior follows Neovim. `app/src/ui/text_input/vim_neovim_cases.json` holds
key sequences with the result Neovim produced for each, and a test replays
them through the composer's real keymap. Add a case and run `just vim-cases`
to record it with the Neovim version pinned by this component's flake.

Composer Vim uses the same customizable shortcut catalog as the rest of the
app. It can be enabled with or without application Vim.

### Application Vim preview

Turn on **Vim navigation across the app** in General settings. Application Vim
owns a stable semantic selection while ordinary inputs retain normal text
editing. Chat remembers transcript selection per task, follows streaming only
while the selection is pinned to the newest row, and resolves sidebar projects
and tasks by stable IDs rather than virtual-list indices. Direct clicks update
the same selection state.

The preview includes `j/k`, `gg/G`, counts, `Enter`, `h/l`, `y`, `/`, `ga`,
`[a`/`]a`, `gi`, and `Ctrl-W h/j/k/l`. `Ctrl-W j` from the composer reaches its
button row, where `h/l` (or `j/k`) and `gg/G` move through the box's controls
(`+`, the model and dictation), then the strip above the box (integrations
and permission mode), and `Enter` presses one; a menu opens
on its current choice. In the permissions menu Left and Right step the mode.
`Space s n` starts a task and `Space ,`
opens Settings. The Settings page itself is navigable, including its shortcut
search and editable binding rows. Annotation motions are registered and report
that no annotation source is available in the current app. A root action
palette and which-key display remain follow-up work rather than hidden partial
implementations.

Closing Settings explicitly restores Chat focus because the two screens are
separately mounted. Application Vim returns to its semantic focus proxy;
Standard mode returns to the composer. The Standard-mode handoff is intentional
cross-screen behavior rather than an opt-in Vim side effect.

### Keyboard shortcuts preview

On macOS, Command-Left/Right moves to the start/end of the visible wrapped
line, and Command-Backspace/Delete deletes to that edge. Option-Up/Down moves
between paragraph boundaries (explicit newlines); Command-Up/Down moves to
the beginning/end of the text field. Add Shift to these arrow shortcuts to
select text. Shift-Up/Down selects by visible row, retaining the horizontal
cursor position across shorter rows. These shortcuts work in ordinary fields
and composer Vim Insert mode; Vim Normal and Visual keep their own motions.
Previous and next task are Command-Option-Up/Down on macOS, and Alt-Up/Down
on Linux and Windows.

Open **Keyboard Shortcuts** in Settings to search, record, disable, or reset
the bindings Maple ships in this preview. Recording accepts sequences of up to
four strokes; Enter saves, Backspace removes the latest stroke, and Escape
cancels. Exact and prefix collisions are shown before saving, with an explicit
choice to replace the other bindings or keep compatible chords.

The catalog covers the existing GPUI actions plus the typed composer and
application Vim commands. It does not expose raw input behavior such as
composer send, Shift-Enter, slash completion, or login field traversal.
Per-binding changes are stored in the local store under `shortcut_overrides`;
missing entries keep their shipped key and `null` disables that exact binding
slot. Maple validates the complete candidate map before replacing the live one,
so a malformed override cannot leave ordinary text editing half-installed.

### Desktop remote access

See [remote access](docs/remote-access.md) for pairing, host selection, recovery,
local-only account controls and the separate infrastructure/native trial gates.
Remote access is off by default. Unpackaged builds require explicit relay
configuration.

### Feedback

The quiet **Send feedback** button at the bottom of the expanded sidebar opens
an anonymous form. The [client](app/src/feedback.rs) sends a random submission
ID, category, message, app version, platform and build profile to the shared
`/v1/feedback` service. Dev and Prod use the same endpoint. No credential,
account, conversation, logs or attachments are added. Failed submissions retain
the draft. An unchanged retry reuses its ID to avoid duplicate rows. Shift+Enter
adds a line. Escape or Cancel closes the form when no submission is in flight.
Feedback is conventional Cloudflare-hosted storage; avoid sensitive content.

## Build and run

Use this component’s pinned Nix environment on macOS or Linux. Commands here
run from the component directory unless stated otherwise. In managed
workspaces, load the generated environment before entering the shell.

```sh
cd apps/maple-agent              # from the Maple repository root
nix develop --no-update-lock-file
just build                      # debug binary in target/debug
./target/debug/maple-agent --build-info
just release                    # local release build only in this directory
```

For hosted Dev and Prod packages, see [desktop builds](docs/desktop-builds.md)
and [build profiles](docs/release-profiles.md). See [Work updates](docs/updates.md)
for the separate release dispatch and publication gate.

The root also offers `just agent-check` and `just agent-build`. Native
development on macOS requires full Xcode at
`/Applications/Xcode.app`; Linux libraries come from Nix. Windows has no Nix:
`.github/actions/setup-agent-windows` pins the Rust version that the
component's `flake.lock` resolves, and the `agent-lint` lane fails if the two
differ. Cargo commands run from this directory. The statically linked
SQLCipher/OpenSSL build needs Perl; Nix supplies it on macOS/Linux. Windows
needs native Windows Perl (for example Strawberry Perl), rather than MSYS
Perl. NASM enables the provider's assembly path when available; its build
supports a no-assembly fallback.

In a managed workspace, follow its launcher instructions. Load the workspace
root's `env/maple-agent.sh` for direct launches to preserve the selected backend,
billing, config/data roots and proxy reservation. Keep inherited API keys
cleared and update checks disabled. Work and the standalone proxy share one
reserved port. Run only one proxy on it.

On macOS, use `just debug-app` when testing features that depend on privacy
permissions. It stages the debug binary in a stable, development-only `.app`
identity, discovers and embeds any Swift compatibility libraries required by
native dependencies, signs nested code before sealing the bundle, and prints
the exact bundle path to launch. This requires a full Xcode toolchain but does
not require a Developer ID or produce a release artifact. The default ad hoc
bundle displays Maple Work Debug and keeps the filename `Maple Agent Debug.app`
with identifier
`cloud.opensecret.maple.agent.debug`, separate from both packaged profiles. Its
identity changes when Maple is rebuilt, so macOS may require the development
app's privacy grants again. Set `MAPLE_DEBUG_CODESIGN_IDENTITY` to the name or
SHA-1 hash of an Apple Development identity in the local keychain when more
stable grants across rebuilds are useful. `MAPLE_DEBUG_BUNDLE_ID` can select
a dotted development bundle identifier; the managed Agent environment sets
a unique workspace identity. Source that environment before `just debug-app`
and launch the exact generated bundle. Stop only the process you started.
For the managed Agent identity, packaging records only the workspace's public
service configuration (including an explicit `MAPLE_FLAGS_URL`) and both
absolute XDG roots in the local bundle's `LSEnvironment`. The bundle does
not copy `MAPLE_FORCE_FEATURE_FLAGS`.
This preserves isolation when Finder or a GUI driver launches the bundle without
the shell environment. Update checks are disabled and inherited proxy keys are
cleared. No other environment values or credentials are copied into the bundle.

### Control a Mac from Maple Work Dev on Android

Use the [Android build guide](docs/android-controller.md#build) to install
Maple Work Dev on a 64-bit Android 9 or later device. Sign in for a
[chat on this phone](docs/android-controller.md#chat-on-this-phone).
To control a Mac, sign in to the same Dev account on both devices and
[pair the computer](docs/android-controller.md#use-a-computer).
Work Local uses a separate application ID and the workspace’s loopback services.

### Control a Mac from Maple Work Dev on iPhone or iPad

[Sign in on your device](docs/iphone-controller.md#chat-on-this-device) to chat locally.
On iPad and an open iPhone Duo, [Workspaces](docs/iphone-controller.md#workspaces-on-a-wide-screen)
can stay beside your conversation.
To work on files on a Mac, use **Maple Work Dev** on both devices. [Sign in or register](docs/iphone-controller.md#sign-in-or-register)
with the same Dev account, then [pair the computer](docs/iphone-controller.md#pair-and-switch-computers).
The mobile app uses the packaged Dev channel. It can connect to the installed
Dev desktop app over the Dev relay. The Mac runs remote tasks. See
[Maple Work Dev on TestFlight](docs/ios-dev-testflight.md) for device
installation, archiving and export verification.

To rehearse this setup on an Apple Silicon Mac with Xcode, choose a dedicated
iPhone or iPad simulator running iOS or iPadOS 18 or later and run this from `apps/maple-agent`.

```sh
nix develop --no-update-lock-file .#ios -c just ios-dev "$udid"
```

### Control a Mac from Work Local in Simulator

On an Apple Silicon Mac with full Xcode and an iPhone or iPad simulator
(iOS or iPadOS 18 or later), start the **Local** Maple API and billing server. From
`apps/maple-agent`, load the workspace's Local Agent environment, then run
the following in the optional simulator shell. Use a dedicated simulator.
These commands replace only the Work Local test app on that device.

```sh
nix develop --no-update-lock-file .#ios-simulator
xcrun simctl list devices available
udid="<simulator UDID>"
# MAPLE_API_URL must be http://127.0.0.1:<port>.
# MAPLE_CLIENT_ID must be the same Local project UUID used by the Mac.
# For usage, set MAPLE_BILLING_API_URL to the Local http://127.0.0.1:<port>.
just ios-local "$udid"
# On a signed-out simulator with the local API running
just ios-local-test "$udid"
```

The recipe builds the [Rust core](crates/maple-work-mobile), generates its
Swift interface, then builds and launches the [SwiftUI app](ios/MapleWork)
with Xcode. The Local build (`cloud.opensecret.maple.agent.native-local-simulator`)
uses loopback. Rebuild after changing either URL, the project UUID or Rust code.
For Swift-only edits you can open `ios/MapleWork.xcodeproj` after the first
build. The generated Swift, C header and module map stay under `target/ios`.

Use test accounts with email and password. The UI tests check invalid input,
registration confirmation, language changes and cold launch. Choose **System** for language before running
them. Keep real credentials out of XCTest, screenshots, build
settings and launch arguments. Stop a dedicated simulator with
`xcrun simctl shutdown "$udid"`.

For a [phone chat test](docs/iphone-controller.md#test-a-phone-chat), start
with an empty local conversation. To control a Mac, open **Remote computers**
in Workspaces and tap **Find computers**.
A verified account on a paid plan is
required for discovery. A free account can sign in and see the eligibility
message. To register the Mac for this local exercise, use a separate
[desktop profile](#check-host-ownership) with the same Local API and project,
local billing and flags URLs and no running host. In its **desktop** shell
from `apps/maple-agent`, keep the following settings for the entire run.

```sh
export MAPLE_REMOTE_BIND_LOOPBACK=1 MAPLE_REMOTE_RELAYS=none
export MAPLE_DISABLE_UPDATE_CHECK=1
unset MAPLE_REMOTE_RELAY_ONLY
just build
target/debug/maple-agent login
target/debug/maple-agent remote enable
target/debug/maple-agent remote status
```

Wait for `enabled` and `ready`. Open a project in that desktop profile.
On the Mac, choose **Settings → Remote computers → Show pairing code**.
On the simulator, choose **Find computers** and match the endpoint suffix
to the one in the host’s status. Choose **Pair**, enter the eight characters
and tap **Pair**. Keep the code out of scripts, screenshots and logs.

Work Local accepts only unpackaged peers on loopback. A registration can
outlive a stopped host. Open an existing task on that Mac or use **+** on a
project and choose a model. To try a handoff, start a task in the desktop
app, open it on the phone and send a follow-up. See
[iPhone and iPad remote control](docs/iphone-controller.md) for authority, pairing
lifetime and recovery.

For cleanup, choose **Computer options → Forget computer** and confirm, then
use **Settings → Sign out** on the phone. Revoke that device on the Mac under **Remote computers**.
Disable access and stop only the disposable desktop profile that you started.

```sh
target/debug/maple-agent remote disable
target/debug/maple-agent logout
target/debug/maple-agent host stop
```

The simulator stores a rotating token pair in its own nonsynchronizing
Keychain item, accessible while unlocked. The record is bound to the
installation, API origin, project, build channel and user. A cold launch
checks the account again before showing discovery. A service outage leaves
the saved session available for retry. Sign-out removes the local record
first and reports if the server could not confirm revocation. Sign out before
uninstalling to revoke the server session. No desktop profile or
simulator password is copied into the bundle.

### Pair unpackaged builds over the hosted Dev relay

For a separate test using the hosted Dev account service and relay, see
[iOS relay setup](docs/iphone-controller.md#hosted-dev-relay) or
[Android relay setup](docs/android-controller.md#verification).
The Local recipes stay on loopback.

### Check host ownership

`just run`, root `just agent-dev` and wrappers that delegate to them run
`host stop` first, even for `acp`, `proxy` or `--build-info`. This stops
all tasks in the selected profile, including other clients’ work. Only use
these launchers when authorized to restart that profile.

Resolve [local data](#file-locations) for the active build channel and XDG
roots. On macOS or Linux, set `local_data` to that directory, including the
profile name. Inspect the [ownership lock](docs/local-host.md#lifetime-and-isolation)
and the executable of the process holding it.

```sh
lsof -nP "${local_data:?}/store-v1/owner.lock"
# After identifying the host PID
ps -p "${pid:?}" -o user=,pid=,comm=
# Linux truncates comm. Check the full executable path too.
if [ "$(uname -s)" = Linux ]; then readlink "/proc/$pid/exe"; fi
```

Match the process to the expected OS user, executable and workspace. Empty
output alone cannot establish ownership. When unsure, use a fresh profile.
To start or join a compatible host without stopping it, run the binary
directly, e.g. `./target/debug/maple-agent` or `./target/debug/maple-agent acp`.

### Launch with a temporary profile

In a fresh managed workspace, load `env/maple-agent.sh` and keep both XDG
roots. For a standalone debug build on macOS or Linux, first
[configure the intended services](#configuration) in the component shell.
The following example isolates local state and host ownership. It leaves
the default production API and billing endpoints in place unless overridden.

```sh
profile=$(mktemp -d /tmp/maple-work.XXXXXXXX) && {
  XDG_CONFIG_HOME="$profile/config" XDG_DATA_HOME="$profile/data" \
    ./target/debug/maple-agent
}
```

Check proxy ports and external CLI accounts separately. Keep `$profile`
private and remove it only after its host exits.

### Nix

The component lockfile pins Rust and platform dependencies. Linux exposes a
pure release package and a development shell:

```sh
nix build --no-update-lock-file
nix develop --no-update-lock-file
```

On Apple Silicon macOS, use the Nix development shell with full Xcode at
`/Applications/Xcode.app`. If Xcode lacks its optional Metal compiler, install
that component before building:

```sh
xcodebuild -downloadComponent MetalToolchain
nix develop --no-update-lock-file -c just build
nix develop --no-update-lock-file -c just debug-app
```

A pure Darwin package is not exposed: the pinned Nix Swift/SDK combination
cannot build the CUA bridges with the SDK required for recording. The supported
macOS path uses Xcode's Swift and Metal toolchains and is also used by CI.
Linux builds use Nix-provided ALSA, font, keyboard, Wayland and Vulkan libraries.
Release bundles link against glibc 2.31 with `cargo zigbuild` and run on the
host's own libraries; see [desktop builds](docs/desktop-builds.md).

### Shared Rust build cache

Local Nix shells and `just` recipes use Cargo's separate build directory
(`CARGO_BUILD_BUILD_DIR` / `build.build-dir`) to share Rust intermediate
artifacts across Agent checkouts and git worktrees. Final artifacts
remain in the current checkout under `target/`, so `just run`,
`just dist`, and debugger paths do not change.

The default cache is separated by rustc host triple and compiler version:

```text
$HOME/.cache/cargo-build/maple-agent/<host-triple>/rust-<version>
```

An existing `CARGO_BUILD_BUILD_DIR` takes precedence. To temporarily restore
Cargo's traditional checkout-local layout, set
`MAPLE_DISABLE_SHARED_CARGO_BUILD_DIR=1`. CI does not enable the local
shared cache automatically.

Raw `cargo clean` removes both the checkout's target directory and the
configured shared build directory. To clean only the current checkout
without invalidating other Agent worktrees, run:

```bash
just clean-local
```

Release builds use fat LTO and one codegen unit. Use a release build for any
performance check; the dev profile is `opt-level = 1`.

The pinned shell includes `just`. Run `just` to list component recipes:

```sh
just ci          # local format, lint, build and test gate
just debug-app   # stable macOS debug app for privacy-permission testing
just release     # release binary in target/release
just dist        # release binary copied to dist/ with a SHA-256
just run         # stops this profile's host and tasks before desktop startup
just clean-local # this checkout's Cargo artifacts only (keeps the shared cache)
```

## Command line

```
maple-agent                 Open the desktop app.
maple-agent acp             Serve the Agent Client Protocol on stdio.
maple-agent proxy [FLAGS]   Serve an OpenAI-compatible HTTP endpoint.
maple-agent login           Sign in with email and password from a terminal.
maple-agent logout          Sign out and remove the saved session.
maple-agent unlock          Unlock the local store using a hidden TTY prompt.
maple-agent usage [--json]  Show plan usage and credit balances.
maple-agent host stop       Stop this profile's host and its running tasks.
maple-agent --version       Print the version.
maple-agent --build-info    Print the compiled profile and build metadata.
```

Any other argument is an error with exit status 2; an unrecognized command
(`maple-agent begin-pairing`) does not open the desktop app.

The Linux installer puts `maple-agent` (Dev: `maple-agent-dev`) in
`~/.local/bin`. On macOS, **Install** under General > Command line writes it
to `/usr/local/bin` for apps installed in `/Applications` (through macOS's
administrator prompt when that root-owned folder is not writable), or to
`~/.local/bin` for per-user installs such as `~/Applications`. The command is a
marked script that execs the installed app, so updates and the app's own path
stay unchanged. Maple refuses an app still on its disk image or translocated,
never replaces or removes a file it did not write, and says when the folder is
not on the login shell's PATH. Windows does not offer the button yet; run
`maple-agent.exe` from the install folder.

### `maple-agent login`

Prompts for the account email (or takes `--email`) and the password, signs
in, and saves the session the same way the desktop app does. An anonymous
account signs in with `--account-id <ID>` instead of an email. Use it on a
machine that never opens the window so `maple-agent acp` has a sign-in. The
password is always prompted for; there is no flag for it. OAuth sign-in is
desktop-only for now.

A password-protected store must be unlocked first. Login uses the Maple account
password; it does not unlock local storage.

Login does not replace an existing sign-in. If Maple is already signed in, it
stops before prompting and asks you to run `maple-agent logout` first, for
example to sign in again after changing the account password.

### `maple-agent logout`

Signs out the saved account, the same as **Sign out** in the desktop app: it
stops that account's running tasks, reports the sign-out to the server and
removes the saved session. Remote access goes offline until someone signs
in again. Tasks, settings and remote pairings stay in the account's local
data; signing in to the same account brings them back, including remote access
if it was enabled. Like login, it needs an unlocked store.

### `maple-agent unlock`

Prompts for the local unlock password through the controlling terminal. No
password argument or environment variable is accepted. Unlock here or in the
desktop app before starting ACP against a locked store. See
[local storage](docs/local-store.md) for password scope, Close/Quit and recovery.

### `maple-agent usage`

Displays the signed-in account's current plan, billing-period allowance, reset
time, and extra credit balance. Pass `--json` for structured JSON output with
account identity, quota windows (`used_pct`, `remaining_pct`, `period_start`,
`resets_at`, `duration_seconds`), and credit balances suitable for external
monitors such as Paseo usage-source plugins. JSON output omits optional fields
when their values are unavailable. Requires an unlocked store and a saved
sign-in.

### `maple-agent acp`

Connects editors and ACP clients to the shared local host over stdio. It
can start the host without opening a window; desktop later joins that host.
Both interfaces use the same sign-in, tasks, tools, history, and one active run
per task. Logs go to the profile log; stdout contains only ACP frames.
Unlock through desktop or `maple-agent unlock`, then sign in through desktop or
`maple-agent login` if needed. ACP never places an unlock prompt on its protocol
stream.

**Settings → ACP** shows the command for the running installation and examples
for Zed, JetBrains IDEs, Paseo and T3 Code. Nothing needs enabling first.

`session/new` creates a draft in the client's working directory. Account MCP
servers use the Settings defaults with that project's saved choices applied.
Its first accepted prompt makes it visible in desktop and ACP lists. `session/load`
replays a task's history, including the partial answer of a running task.
Closing the ACP pipe detaches the client. Explicit `session/cancel` stops shared
work; the optional `session/close` capability is not advertised because it means
cancel in ACP. Some clients send cancel themselves when closing a turn.

Model and supported thinking levels use standard configuration options. Maple
also supports the `_session/steering` extension used by the Codex and Claude ACP
adapters: it injects into an active run at Pi's next steering opportunity.
Ordinary overlapping `session/prompt` calls retain ACP's busy response; clients
should use the advertised steering extension. Questions use negotiated form
elicitation or a connected desktop; with neither, the tool asks the agent to use
plain text. Project trust remains an explicit choice. ACP tasks run with Full
access and there are no session modes; a desktop task loaded over ACP keeps its
permission mode, and its approvals use the same questions.

Client-supplied MCP bindings, HTTP and stdio, are temporary and become
unavailable on disconnect. Conflicting server names are refused. A client's
stdio server starts in the task's folder with the exact program, arguments and
environment the client gave, under the same rules as a stdio server configured
in Maple. Tools execute on the host's filesystem with its normal login-shell
PATH. See [lifecycle and client
compatibility](docs/local-host.md) before configuring an ACP launcher.

### `maple-agent proxy`

The desktop also offers this under **Settings → API**. Its Local API switch
starts this computer's loopback endpoint in the shared local host, including
while a remote computer is selected. Create a key on the same page, enable Local
API, then configure your client with the displayed `/v1` base URL and that key.
See
[Local API ownership and lifecycle](docs/local-api.md).

The command below remains an independent foreground server. It cannot share a
port with an enabled desktop listener; an occupied port is reported without
stopping or adopting the other server.

```
--host HOST     bind address (default 127.0.0.1, env MAPLE_PROXY_HOST)
--port PORT     bind port (default 8080, env MAPLE_PORT)
--api-key KEY   Maple API key for requests without an Authorization header
                (env MAPLE_API_KEY); not allowed together with --cors
--cors          allow browser origins; every request must then carry its
                own key (env MAPLE_ENABLE_CORS=1)
```

Without `--cors`, the proxy rejects requests that carry browser-only headers
(`Origin`, `Sec-Fetch-Site`) so a web page cannot spend a saved key through
loopback. With `--cors`, a default key is refused for the same reason.

## Build features

The default build has every mode. Cargo features turn modes off, so a
server or CI machine can build the `acp` or `proxy` mode without the gpui
window and its display libraries:

| Feature | What it adds |
| --- | --- |
| `desktop` | The gpui window. Without it the binary is headless. |
| `acp` | `maple-agent acp` and `maple_agent::acp`. |
| `proxy` | `maple-agent proxy` and the local host's optional API service. |

```sh
cargo build --release -p maple-agent-app --no-default-features --features acp
cargo build --release -p maple-agent-app --no-default-features --features proxy
```

A mode that is compiled out exits with status 2 and a message that names
the missing feature.

## Configuration

Local unpackaged builds accept the environment settings below. Packaged Dev
and Prod bake their service endpoints, client ID, PCR trust, state namespace,
and updater trust at compile time; service overrides are
ignored. See [build profiles](docs/release-profiles.md).

`--build-info` describes compiled defaults. Check the actual runtime environment
separately. Work does not load dotenv files. Local API and billing overrides
leave two destinations independent.

- Flags intentionally default to the production service, or the Dev service
  when compiled with `VITE_OPEN_SECRET_PCR_ENVIRONMENT=development`. For
  explicit local flag testing, set `MAPLE_FLAGS_URL` to the local service
  and leave the keys under test out of `MAPLE_FORCE_FEATURE_FLAGS`.
- Browser pricing, checkout and portal returns use the compiled `web_url`
  (`https://app.maple.ai` for unpackaged builds) even with a local billing API.

| Variable | Purpose | Default |
| --- | --- | --- |
| `MAPLE_API_URL` | OpenSecret backend. Use `http://127.0.0.1:3000` for a local dev backend. | `https://enclave.trymaple.ai` |
| `MAPLE_BILLING_API_URL` | Maple billing API. | `https://billing.opensecret.cloud` |
| `MAPLE_FLAGS_URL` | OpenSecret feature flag service. | `https://flags.opensecret.cloud` (`flags-dev` with development PCR) |
| `MAPLE_FORCE_FEATURE_FLAGS` | Comma-separated flag keys to turn on without the flag service, such as `usage_page`. | unset |
| `MAPLE_CLIENT_ID` | OpenSecret client id (UUID). | Maple's id |
| `MAPLE_MODEL` | Model to select at start. | Runtime default |
| `MAPLE_CONTEXT_LIMIT` | Context window in tokens, used instead of the model catalog's for compaction. | Catalog value |
| `MAPLE_SHELL` | The bash the agent's `bash` tool runs. | `/bin/bash`, else `bash` on PATH (Windows: Git Bash; without it, the `powershell` tool) |
| `MAPLE_DISABLE_UPDATE_CHECK` | `1` turns Agent update checks off. | unset |
| `MAPLE_CLI_LAUNCHER_TARGET` | Unpackaged builds only: the executable General > Command line installs a launcher for, to exercise that row without a package. | unset |
| `RUST_LOG` | Log filter. | `info` |

Settings → General → Language offers System, English, Español, Deutsch and 한국어.
Language changes apply immediately and are saved locally. The system locale is
used before the local store is unlocked. See [localization](docs/localization.md)
for coverage and platform validation requirements.

### Instructions, skills and prompts

Work reads `~/.agents/AGENTS.md`, account instructions, then instructions
from the filesystem root down to the task's working directory, even for
untrusted projects. Per directory the first readable match wins in this
order — `AGENTS.override.md`, `AGENTS.md`, `AGENTS.MD`, `CLAUDE.md`,
`CLAUDE.MD`. A nested linked worktree can shadow the main checkout's file.
See [context lookup](crates/pi-coding-agent/src/resources.rs).

Work loads account skills and templates plus `~/.agents/skills`,
`~/.claude/skills` and `~/.config/agents/skills` independently of
project trust. A trusted project adds `.maple/skills`, `.goose/skills`,
`.claude/skills`, `.maple/prompts` and project prompt files. Trusted
`.agents/skills` lookup also walks up from the working directory through
the repository root. See [Work resources](crates/maple-agent/src/agent/resources.rs).

### File locations

The application database lives in `<local data>/store-v1/`. An absolute
`XDG_DATA_HOME` overrides the data-directory base on every platform;
`XDG_CONFIG_HOME` selects instruction/configuration resources. The table shows
unpackaged builds. Packaged Dev and Prod use `maple-agent-dev` and
`maple-agent-prod` instead of `maple-agent`, with separate data and passwords.

| Root | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Config/resources | `~/.config/maple-agent/` | `~/Library/Application Support/maple-agent/` | `%APPDATA%\maple-agent\` |
| Local data | `~/.local/share/maple-agent/` | `~/Library/Application Support/maple-agent/` | `%LOCALAPPDATA%\maple-agent\` |

| Path | Content |
| --- | --- |
| `<local data>/store-v1/db/maple.db` | Account-scoped tasks, full source history, derived timeline, attachment metadata, settings, credentials, MCP secrets, receipts and remote identities/grants. |
| `<local data>/store-v1/db/maple.db-wal`, `maple.db-shm` | SQLite WAL and coordination files, when present. |
| `<local data>/store-v1/db/keys.json`, `keys.backup.json` | Matching wrapped data-key copies in password mode. |
| `<local data>/store-v1/db/generation.json` | Current store generation identity. |
| `<local data>/store-v1/owner.lock` | Authoritative lifetime ownership lock. |
| `<local data>/store-v1/attachments/` | Plaintext copies of session-owned files and images. |
| `<local data>/draft-attachments/` | Temporary plaintext copies for desktop drafts. |
| `<local data>/store-v1/logs/maple-agent.log` | Plaintext diagnostics, including panic logging. Accessible in the desktop app from **Settings > About > Diagnostics** (and **Help > Show Diagnostic Log** on macOS). |
| `<local data>/store-v1/resources/accounts/<scope>/skills/` | [Generated delegation skills](docs/external-agents.md#skills). |
| `<config>/agent/accounts/<scope>/AGENTS.md`, `skills/`, `prompts/`, `SYSTEM.md` | General account instruction resources; project/workspace instructions retain their existing lookup behavior. |

`<scope>` is the SHA-256 of the account's user id. General instruction files
remain outside database encryption and erasure. Other app state uses the fresh
store only: previous JSON, JSONL, databases, attachments, credentials and remote
identity files are neither read nor migrated, renamed or deleted. The previous
`maple-gpui` directory is not adopted. The Research/Tauri app's state is separate.

Use a local filesystem and keep the store private to the OS user. Plain mode
uses OS permissions; password mode additionally encrypts the current database
and WAL. Attachment files, logs, instruction files and earlier copies remain
outside that protection. For stopped-host backup/restore steps, erase semantics,
filesystem boundaries and release qualification, see [local storage](docs/local-store.md).

## Tests

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

On a Linux desktop with a live Settings portal, run the opt-in helper lifecycle
regression from the same component shell:

```sh
cargo test --locked -p maple-agent-app --test system_theme_helper -- --ignored
```

It launches the real executable in helper mode and verifies theme output,
parent-pipe shutdown, and absence of application-state writes. It does not
change the desktop theme. Parser, environment-scrubbing and palette precedence
tests run in the ordinary app test suite.

The root `ci.yml` runs this component's lanes (`scripts/ci/lanes.py`) when
Agent or its shared Rust dependencies change; [CI](../../docs/ci.md) lists the
tiers and labels. Root `just lane <id>` runs one lane as CI does. `just ci` is
the full local format, lint, build and test gate; `just release` separately
validates the optimized binary. PR jobs have no signing or publishing
credentials. See the root agent guide for shared checks.

Select relevant manual checks from the [scenario checklist](docs/scenario-checklist.md).
Use the [performance check](docs/performance-check.md) for optimized builds.

## Update and release boundary

Only packaged Prod checks [Work's signed platform feeds](docs/updates.md).
The compiled URL and primary/backup keys are fixed. An empty-key profile makes
no update requests. Clients verify product, channel, version, target, size and
SHA-256 before staging. Downloads default on. Installation requires **Restart
to Update**, fresh feed validation and profile-host shutdown. Read-only
installations offer a manual download. Before invitations, rehearse signed
updates to installed builds on each supported platform. On Linux x86_64 check
atomic exchange of the user-local bundle and relaunch through AppRun.

[Desktop builds](docs/desktop-builds.md) produce Prod packages on qualifying
`master` pushes, Dev nightly and both on ordinary manual dispatch. Only an
authorized `release=true` dispatch from `master` builds Prod for every platform
and publishes all four feed pointers through `updates-production`. It creates
no Git tag or GitHub Release and leaves Research feeds untouched. Production
activation and release publication each require explicit authorization.
In `apps/maple-agent`, `just release` and `just dist` only build local files.

## Shared dependencies and provenance

Work consumes `../../proxy` and `../../sdk/rust` in-tree. Keep the workspace's
path dependency, `[patch.crates-io]` and lockfile aligned so Work and its
embedded proxy resolve one `maple-sdk`. The Linux Nix source fileset includes
the SDK sources and attestation assets. See
[SDK consumer policy](../../docs/sdk-publishing.md#consumer-version-policy).

See [import provenance and follow-up work](../../docs/maple-agent-import.md).
This component preserves the original GPUI history; its old nested workflows
are replaced by root monorepo CI.

## License

MIT. See `LICENSE`.
