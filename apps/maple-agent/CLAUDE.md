# Maple Agent (GPUI)

GPUI desktop-v2 prototype for Maple, under `apps/maple-agent/`.
Read the repository-root `AGENTS.md` and `$develop-maple-agent` as well.
Commands below run from this component directory through its pinned Nix shell.

GPUI desktop app for Maple. Workspace crates: `app` (package `maple-agent-app`, binary `maple-agent`),
`crates/maple-agent`, `crates/maple-billing`, and the agent core `crates/pi-ai`,
`crates/pi-agent-core`, `crates/pi-coding-agent`, which must not depend on Maple
crates. See `README.md` for the layout, prerequisites, and command line modes.

Keep `crates/pi-*` unchanged for Maple product work. Implement policy and UI
behavior through the existing host, extension, and operations interfaces in
`crates/maple-agent` and `app`. Exceptions must address a critical need and
explain why existing interfaces are insufficient; see `crates/UPSTREAM.md` for
upstream review work.

Packaged Dev and Prod OAuth use their compiled Auth origins and a one-attempt
loopback listener in `app/src/hosted_oauth.rs`; unpackaged builds retain the
provider callback paste flow. Keep the listener bound to `127.0.0.1` through
completion, close it on cancellation/deadline/view disposal, and redeem the
original SDK prepared handle only once. Publish through the existing backend
account authority; never log callback queries or grants. Update profile metadata
and release verification together when changing the compiled Auth destination.

## Remote computers

Chat and agent features are remote-first: a paired computer can do with a task
what this one can, in the same change. Desktop preferences, browser and
credential flows, and host administration stay local. Before adding or changing
a task operation, follow [adding task features](docs/remote-access.md#adding-task-features).

## Build, test, run

`just` lists the recipes. `just ci` runs the checks of CI's Agent lanes
together (format, clippy with `-D warnings` for every feature set, tests); root
`just lane <id>` runs one lane exactly as CI does. Run `just ci` before a
commit. The repository pre-commit hook (`.githooks/pre-commit` here) runs
`just ci-lint` and `just ci-test`, the recipes of CI's `agent-lint` and
`agent-test` lanes, when Agent files are staged; `MAPLE_HOOK_FULL=1` adds
`just ci-extra`.

Cargo denies warnings in Agent workspace members and in the in-tree SDK and
proxy. The manifests carry this policy so build, test, and Clippy can reuse
dependency artifacts.

Build and test through `just` or `nix develop` so this checkout shares
Cargo intermediates with other Agent worktrees
(`CARGO_BUILD_BUILD_DIR` under `~/.cache/cargo-build/maple-agent/`). Do
not set a per-worktree `CARGO_TARGET_DIR` or
`MAPLE_DISABLE_SHARED_CARGO_BUILD_DIR` unless asked. Raw `cargo`
outside those environments rebuilds gpui into this checkout's `target/`.

```sh
just build     # debug binary
just run       # debug binary with RUST_LOG=warn,maple_agent=debug
just release   # release binary (fat LTO, one codegen unit)
just headless  # acp and proxy modes only, no window
just clean     # this checkout's target/ and dist/ only
```

Raw `cargo clean` would delete the shared cache; use `just clean` or
`just clean-local`.

Stop only the exact process launched for this checkout, through its originating
terminal or recorded PID after verifying the full executable path. Multiple
workspaces can run `maple-agent`; a process name is not ownership. Managed
workspaces provide `bin/maple-agent` with separate config/data roots and a
shared proxy-port reservation. Never start two proxies on that reservation.

## Local store

Production stores are opened only by the authoritative host and its bounded
read-only integrity-check child; desktop and ACP use host APIs. Keep raw SQLite
handles inside `crates/maple-agent/src/store/`. Never keep a read transaction
across an await, IPC write or UI frame. Use `BEGIN IMMEDIATE` for writes and
Durable commits for authoritative data. Append migrations rather than changing
released schema steps; bump `TIMELINE_FORMAT` when item builders change and test
plain/keyed parity. Use the fresh `store-v1/` only: no previous app-data import,
fallback reads or cleanup. General Markdown instruction resources are the stated
exception. See [local storage](docs/local-store.md) for lifecycle and backup rules.

## Logs and freezes

The app logs to stderr and to `~/.local/share/maple-agent/store-v1/logs/maple-agent.log`
(level `info` by default; `RUST_LOG=debug` for more). Panics are logged
there too. Tail it with `tail -f ~/.local/share/maple-agent/store-v1/logs/maple-agent.log`.
Use the profile/MDE's actual root on other platforms. Host dump/debug-attachment
hardening may refuse debugger attachment; `MAPLE_ALLOW_DEBUG_ATTACH=1` bypasses
that protection only in a debug build started deliberately for local diagnosis.

If the app freezes, dump all thread backtraces while it is still hung:

```sh
gdb -p VERIFIED_PID -batch -ex "thread apply all bt" > /tmp/maple-hang.txt 2>&1
```

The default release profile strips symbols. `just release-debug` builds a
release binary that keeps line tables for usable backtraces.

## Popups

Every dropdown, overflow menu, and context menu goes through
`ui/popup.rs`. Do not wire a floating panel by hand. A view keeps one
`Popup` per nesting level and wires each opener with `Popup::trigger`.
Commands and keys that open a menu call `Popup::open` (or
`open_highlighted` to start on the current choice). The view rebuilds the
open `Menu` on every render, as a child of a `relative` box around the
trigger, and calls `Popup::sync_focus` first thing in its render (an outer
popup before a nested one). The popup handles the rest:

- a second press on the trigger closes the menu
- a press outside closes it; a menu opened inside it counts as inside
- occlusion, and placement beside the trigger that flips instead of
  covering it
- one open menu per window
- keyboard and Application Vim navigation; a text field inside the menu
  keeps its keys, and its Escape goes to the view first
- returning focus when the menu closes, even if the view stops drawing it
- accessibility

A text field inside a menu that goes away calls `Popup::refocus`, so the
menu keeps the keyboard. Menu keys live in the keymap's `Menu` context.

## Motion

Animate through `ui/motion.rs` only; [motion](docs/motion.md) holds the
tokens and rules. The effort slider is the one exception, with its own
tunings beside it. Motion never delays input, retargets from the value on
screen, closes menus and dialogs at once, and settles immediately under
reduced motion. Streaming text, typing, and keyboard navigation do not
animate. Rows inside `gpui::list` time their entrance from view state, not
element state, so they never replay when scrolled back into view. Timing
comes from the tokens in `ui/motion.rs` and nowhere else: a reversible value
is a `Tween` on a token's spring, kept and retargeted rather than replaced,
and a one-shot entrance runs a token's duration and curve.

## Accessibility

GPUI only reports elements with both an id and a role, and it builds the tree
during prepaint and paint. Screen readers and Cua read the same tree.

- Plain text children (`.child("Save")`) are invisible to accessibility. Use
  `gpui::text!` for text that carries meaning. A button takes its name from a
  `text!` child, or from `.aria_label(...)` when it has only an icon. `text!`
  derives its id from the call site, so give it one with
  `text!(id = ..., text)` when a call repeats under a parent with no id.
- Embed cached views with `embed_cached_view`. A cached view that reuses its
  last frame adds nothing to the tree update, so its nodes would disappear on
  the next repaint elsewhere in the window.
- A masked `TextInput` and `SecretInput` never expose their value.

## Ordinary forms and application Vim

Ordinary `TextInput` fields use `.application_vim(enabled)` and an
`.on_application_escape(...)` handoff, as in the project-folder dialog. They
keep standard text editing; `.composer_vim(...)` belongs only to the composer.
Propagate changes to application Vim into open forms. Modal typing must leave
Chat's composer fallback before its application-navigation handling runs.
Test forms beneath the real Chat key context with `simulate_keystrokes`,
including literal `i`, `j`, `k`, and `l`; `simulate_input` alone bypasses the
key bindings that can steal those characters.

## Performance

This app must feel instant. Treat frame time and UI-thread stalls as bugs.

- Render functions run on every `cx.notify()`. Do not parse, sort, group,
  or clone collections inside `render_*`. Precompute when state changes
  (see `Sidebar::rebuild_sections`, `MarkdownCache`) and read it in render.
- The transcript renders through `gpui::list` with `ListState`. Keep it
  that way: never emit all timeline items as plain children. When an item
  changes in place, call `list_state.remeasure_items(ix..ix + 1)`: it
  keeps the row's last height as a hint and leaves the scroll anchor
  alone. Reserve `splice` for items arriving or leaving; a splice drops
  the measurement and moves the scroll anchor to the spliced row. The
  list follows its own tail (`FollowMode::Tail`); call `scroll_to_end`
  to pin it and `pause_following_tail` to hold it, never a render-time
  scroll (regression test: `test_streaming_chunk_keeps_wheel_scrolling_up`).
- Never block the UI thread. File dialogs, file reads, and SQLite go
  through `tokio::task::spawn_blocking` or `AgentBackend::spawn`.
- Markdown parses off the UI thread. `MarkdownCache::get` returns the
  previous document (or the raw text) while a background parse runs and
  `ChatScreen::markdown_parsed` installs the result; only a short cold
  source parses inline. Never call `markdown::parse` from a render path.
- Batch events. The backend pump drains the channel and applies a batch
  in one update; `apply_service_event` returns whether anything visible
  changed so a batch with no visible change does not re-render.
- Poll only when needed, and only `cx.notify()` when a value changed.
  Prefer pushed events over timers.
- Reuse handles: entities (`cx.new`), SQLite connections, and shaped text
  are created once and cached, not per frame or per call.
- Panels are entities embedded with `Entity::cached`, so a notify on the
  screen does not rebuild them (the sidebar is `ui/chat/sidebar.rs`).
  A cached view must never read the screen entity during render (that
  is a re-entrant borrow and a dependency that defeats the cache): the
  screen pushes what the panel shows through setters, and the panel
  answers through `cx.emit` events or, when a click needs the window,
  through a plain closure holding a `WeakEntity` of the screen. Never
  call the screen from a `cx.listener` on a panel: listeners run inside
  the panel's update, and the screen may update the panel back. Caching
  needs a definite size; a content-sized box (the composer) cannot be a
  cached view. Avoid `Window::refresh`; it discards every cached view.
- Release builds use fat LTO and one codegen unit. Use release builds
  for any performance check; the dev profile is `opt-level = 1`.

## Localization

Use the embedded Fluent catalog and `ui::i18n` for new UI labels, including
accessibility text; see [localization](docs/localization.md) for extraction and
locale enablement. Cache parameterized messages when their state changes. Keep
element IDs, protocol values, model prompts, user content and persisted timeline
text unchanged. Language changes apply live; invalidate cached translated text
when the locale changes. Extend the converted-module guard as each module is
extracted. Keep host error codes source-owned and format
them in the UI; preserve raw diagnostics for unknown codes and recovery logic.
When English changes, update each translation, then run
`just translations-reviewed <locale>`.
