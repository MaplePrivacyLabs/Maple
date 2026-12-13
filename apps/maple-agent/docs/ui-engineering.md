# Maple Work UI engineering

Paths under `ui/` start at `app/src/`. Follow these rules when changing GPUI
views, input, translations or rendering.

## Popups

Every dropdown, overflow menu, and context menu goes through
`ui/popup.rs`. Do not wire a floating panel by hand. A view keeps one
`Popup` per nesting level and wires each opener with `Popup::trigger`.
Commands and keys that open a menu call `Popup::open` (or
`open_highlighted` to start on the current choice). The view rebuilds the
open `Menu` on every render, as a child of a `relative` box around the
trigger, and calls `Popup::sync_focus` first thing in its render (an outer
popup before a nested one). The popup already provides these behaviors.

- a second press on the trigger closes the menu
- a press outside closes it, with nested menus counted as inside
- occlusion, and placement beside the trigger that flips instead of
  covering it
- one open menu per window
- keyboard and Application Vim navigation, with text fields retaining their
  keys and Escape going to the view first
- returning focus when the menu closes, even if the view stops drawing it
- accessibility

A text field inside a menu that goes away calls `Popup::refocus`, so the
menu keeps the keyboard. Menu keys live in the keymap's `Menu` context.

## Motion

Animate through `ui/motion.rs` only. [Motion](motion.md) holds the
tokens and rules. The effort slider is the one exception, with its own
tunings beside it. Motion never delays input, retargets from the value on
screen, closes menus and dialogs at once, and settles immediately under
reduced motion. Streaming text, typing, and keyboard navigation do not
animate. Time entrances inside `gpui::list` from view state so they never replay
when elements scroll back into view. Use only `ui/motion.rs` timing tokens.
For a reversible value keep and retarget a `Tween` on a token's spring. For a
one-shot entrance use the token's duration and curve.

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
keep standard text editing. Reserve `.composer_vim(...)` for the composer.
Propagate changes to application Vim into open forms. Modal typing must leave
Chat's composer fallback before its application-navigation handling runs.
Test forms beneath the real Chat key context with `simulate_keystrokes`,
including literal `i`, `j`, `k`, and `l`. `simulate_input` alone bypasses the
key bindings that can steal those characters.

## Performance

This app must feel instant. Treat frame time and UI-thread stalls as bugs.

- Render functions run on every `cx.notify()`. Do not parse, sort, group,
  or clone collections inside `render_*`. Precompute when state changes
  (see `Sidebar::rebuild_sections`, `MarkdownCache`) and read it in render.
- Render the transcript with `gpui::list` and `ListState`. Never emit all
  timeline items as plain children. On an in-place change call
  `list_state.remeasure_items(ix..ix + 1)` to retain the last height as a
  hint and preserve the scroll anchor. Reserve `splice` for arrivals and
  removals because it drops the measurement and moves the anchor to that row.
  Keep `FollowMode::Tail` and use `scroll_to_end` to pin the tail or
  `pause_following_tail` to hold it. Never scroll at render time. Check
  `test_streaming_chunk_keeps_wheel_scrolling_up` for regressions.
- Never block the UI thread. File dialogs, file reads, and SQLite go
  through `tokio::task::spawn_blocking` or `AgentBackend::spawn`.
- Markdown parses off the UI thread. `MarkdownCache::get` returns the
  previous document (or the raw text) while a background parse runs and
  `ChatScreen::markdown_parsed` installs the result. Only a short cold
  source parses inline. Never call `markdown::parse` from a render path.
- Batch events. The backend pump drains the channel and applies a batch
  in one update. `apply_service_event` returns whether anything visible
  changed so a batch with no visible change does not re-render.
- Poll only when needed, and only `cx.notify()` when a value changed.
  Prefer pushed events over timers.
- Create and cache entities (`cx.new`), SQLite connections and shaped text
  once. Reuse them across frames and calls.
- Panels are entities embedded with `Entity::cached`, so a notify on the
  screen does not rebuild them (the sidebar is `ui/chat/sidebar.rs`).
  A cached view must never read the screen entity during render (that
  is a re-entrant borrow and a dependency that defeats the cache). The
  screen pushes what the panel shows through setters, and the panel
  answers through `cx.emit` events or, when a click needs the window,
  through a plain closure holding a `WeakEntity` of the screen. Never
  call the screen from a `cx.listener` on a panel. Listeners run inside
  the panel's update, and the screen may update the panel back. Caching
  needs a definite size. A content-sized box (the composer) cannot be a
  cached view. Avoid `Window::refresh` because it discards every cached view.
- Release builds use fat LTO and one codegen unit. Use release builds
  for every [performance check](performance-check.md). Dev uses `opt-level = 1`.

## Localization

Use the embedded Fluent catalog and `ui::i18n` for new UI labels, including
accessibility text. See [localization](localization.md) for extraction and
locale enablement. Cache parameterized messages when their state changes. Keep
element IDs, protocol values, model prompts, user content and persisted timeline
text unchanged. Apply language changes live and invalidate cached translated
text when the locale changes. Extend the converted-module guard as each module
is extracted. Keep host and ACP errors source-owned and format them in the UI.
Preserve raw diagnostics for unknown codes and recovery logic. Require
platform, font and packaging evidence before enabling another locale. When
English changes, update each translation, then run
`just translations-reviewed <locale>`.
