# Motion

Maple Work uses motion to show where something came from, what state it is
in or how the app responded to input. A theme can also animate artwork in
space reserved for it. Motion never stands between the user and the next
action. The shared primitives live in `app/src/ui/motion.rs`.

## Rules

- **Purpose first.** Interface motion shows feedback, a change of state or
  where something went. Decorative motion is opt-in through a theme.
- **Never delay input.** Content is clickable and typeable the moment it is
  drawn. Sends, keyboard shortcuts, Escape and Stop act on the frame they
  arrive; nothing waits for an animation to finish. The composer is where
  the user types, so where it sits never animates: it changes place at once
  between a new task and a conversation, and it empties at once on a send.
- **Interruptible.** Every transition that can reverse (hover, reveal,
  switches, chevrons, the composer, the sidebar) is a spring that retargets
  from the value on screen and keeps the speed it has. A second click never
  jumps back to an endpoint, restarts, or turns a corner.
- **Fast in, faster out.** Entrances ease out. Menus, popovers and dialogs
  close at once: dismissal is the user's decision and the next action must
  not wait for it. Reversible state changes run the same curve both ways.
- **Opacity first, small distances.** gpui cannot scale or transform a `div`,
  so content enters with opacity and a short rise (6 px; 8 px for dialog
  cards), drawn as a paint offset: layout stays put, and the hitbox moves
  with the paint. Only SVG icons scale or rotate.
  Height animates only where a box truly changes size: text fields, the
  expanded composer, the sidebar, and a row arriving at the end of the
  thread, which opens so older rows glide up rather than jump.
- **High-frequency work stays still.** Streaming tokens, typed characters,
  keyboard navigation inside menus and lists, and history that loads or
  scrolls into view do not animate. Rows animate once, when they arrive
  live, never again when they scroll back into view.
- **No bounce, no stagger.** Springs are damped so that they do not
  overshoot from rest, and no curve is elastic; items that arrive together
  appear together.
- **Reduced motion.** Settings → Appearance → Reduce motion settles every
  transition at its end state on the next frame and holds looping
  indicators still. Every primitive in `motion.rs` honors it; new motion
  must use those primitives rather than reading time itself.

## Tokens

The tokens are constants in `app/src/ui/motion.rs` and live nowhere else.
Each names one kind of motion and holds its timing, so editing a token
there retunes every animation of that kind.

A token holds two timings, because the app moves in two ways. A one-shot
entrance runs for the token's duration on its curve; nothing interrupts
it. A reversible value is a spring, and the token's settle time is how long
that spring takes to come to rest from a standstill.

| Token | Entrance | Curve | Settle | Used for |
|---|---|---|---|---|
| `HOVER` | 120 ms | smoothstep | 180 ms | hover plates, controls that appear on hover |
| `REVEAL` | 140 ms | ease-out quint | 210 ms | menus, popovers, tooltips, page and pane changes |
| `TOGGLE` | 150 ms | ease-out cubic | 230 ms | switches, checkboxes, chevrons, icon swaps, status changes |
| `ENTER` | 180 ms | ease-out quint | 270 ms | live transcript rows, notices and cards above the composer, dialogs |
| `PANEL` | 200 ms | ease-out cubic | 320 ms | sidebar, composer expand and shrink |
| `resize(distance)` | 120–200 ms | ease-out cubic | 190–320 ms | text fields growing and shrinking with their text, by distance |
| `RECOLOR` | 240 ms | ease-out cubic | — | the whole palette changing when a look is chosen in Settings |

`DAMPING_RATIO` sets how every spring is damped. At 1 a spring is the
fastest that does not overshoot from rest. Below 1 it overshoots and comes
back; above 1 it settles more slowly.

The effort slider is the one control with physics of its own. It is dragged
by hand, so it follows the pointer on springs tuned for that and lets the
thumb overshoot a stop as it lands. Those tunings are constants at the top
of `app/src/ui/effort_slider.rs` and `app/src/ui/chat/effort.rs`, and they
stay out of the tokens on purpose: nothing else should move like it.

Press feedback is immediate (`.active()`), and focus rings appear at once.
Looping indicators (spinners, a running turn's line, a running task's
breathing dot and title shine) use the shared 15 fps `ticker` clock and
pause in background windows and under reduced motion, resting on a full dot
and a plain title.

## Theme scenes

The resolved [theme](../app/src/ui/theme.rs) can carry a
[scene](../app/src/ui/theme/scene.rs). Choose it in the current Light or
Dark gallery. Other palettes reserve no scene space and start no scene
clock. Both Christmas palettes retain their separate snow and invitation.

| Theme | Appearance | Companion and setting |
|---|---|---|
| [Winter Village](../app/src/ui/theme/scene/christmas.rs) | Dark | A snowman skates under the northern lights and tosses a star |
| [Midnight Tokyo](../app/src/ui/theme/scene/tokyo.rs) | Dark | A station cat follows a neon fish between trains |
| [Sakura](../app/src/ui/theme/scene/sakura.rs) | Light | A dancer opens a folding fan by the lake and a shrine fox greets the pointer |

Reserve layout for the destination immediately. While colors and material
finishes transition, hide the scene. Once the fade finishes, paint only
the scene of the resolved palette in this window. Reduced motion skips
the fade and shows the new composition at rest.

| Surface | What the scene can use |
|---|---|
| New task | Sky above the heading, landscape below the privacy line and empty space beside the composer |
| Conversation | Empty sky above the first visible row and margins outside the reading column |
| Task list | Background behind the cached list, dimmed under measured rows |
| Sidebar footer | A strip above Settings and update controls that can extend into the unused left margin of a conversation |
| Title bar | The draggable spacer between controls |
| Settings and gallery | A static navigation accent and a compact preview at rest |

The host measures content during prepaint. Each layer draws through a
mask in the same frame, so long drafts, attached files, prompts, localized
text and font changes take priority. New Task leaves 14 px around the
measured column. Expanding the composer clears its main scene. In chat
the transcript, status, cards and editor share a centered column. The
outer margin can grow by up to 52 px per side on medium widths. The
scrollbar and the context menu still reach the window edge. On short
windows the footer shrinks, then gives all its space back to the list.

### Adding a built-in scene

1. Define the [palette](../app/src/ui/theme/palettes.rs) and add one row to
   the appropriate gallery in the [catalog](../app/src/ui/theme/catalog.rs).
   Use the next free numeric ID and a unique settings string. Connect the
   scene, add the label and search terms in [each language](localization.md)
   and test both the colors and the artwork. The catalog supplies the
   picker order, native appearance and saved preference mapping.
2. Compose each surface from ordered `Layer` values. Choose a `Region` and
   the minimum size at which that layer earns a repaint. Leave unused
   stacks empty. Supply a compact composition for the gallery. Its clock
   stays at rest even while another scene is running.
3. Use the optional [control decorations](../app/src/ui/theme/scene/controls.rs)
   for the button, current task, composer rim, messages or code headers.
   A button or header painting yields space to translated labels. Message
   corners must fit in the smallest bubble's top or right padding.
   Keep the original controls, hit targets, keyboard behavior and contrast.
4. Bundle the illustrations with the scene. GPUI caches each SVG at 2×.
   A [sprite sheet](../app/src/ui/theme/scene/sprites.rs) can supply many
   poses or particles. An `Atlas` positions a character's parts in design
   coordinates and snaps them to device pixels. Changing the pose or
   resizing the window reuses the same texture.

Each companion can set an `actor_limit` and a route in two dimensions.
Position, velocity, gesture and the passive pointer test use the same time
sample. The host clamps the route to the space it granted the actor.
Use `seed` for repeatable variation across particles and `fade_horizon`
to soften a skyline clipped by a growing response.

Decorative layers add no controls or accessibility nodes. The host passes
the visible task's coarse state. Only a successful foreground turn starts
a celebration. The painters need no message text, project path, account
data or network access. All recipes ship in the app. There is no external
theme loader or script execution.

One `SceneClock` per scene and moving surface drives all its layers. Use elapsed
time for positions and poses so the choreography survives a missed frame
or a change of display. `SCENE_DRIFT` sets the weather cycle.
`COMPANION_GREETING` and `COMPANION_CELEBRATION` limit one-shot gestures.

Moving surfaces in a view share a GPUI display callback. Scenes target
60 fps, or 30 fps in Low Power Mode. Faster displays can skip refreshes
without laying out the chat. Under serious or critical thermal pressure,
scenes fall back to the same 6 fps timer as other loops. The ordinary
`ticker` still requests 15 fps in normal use. A narrow portrait needs
no frames at rest. Hidden or inactive windows, focused menus, modal
dialogs and **Reduce motion** pause animation. Normal task controls
communicate status independently of the artwork.

Run `cargo test --locked -p maple-agent-app --bin maple-agent -- scene`
in the component shell for layout, artwork, poses, input, timing and
chat event tests. Run the `appearance_theme` tests for keyboard and
pointer behavior in the gallery.

## Where motion applies

| Surface | In | Out |
|---|---|---|
| Hover on buttons, rows, menu items | background eases in, `HOVER` | eases back, `HOVER` |
| Menus, dropdowns, popovers | pointer: fade and 4 px slide away from the trigger, `REVEAL`; keyboard: at once | immediate |
| Tooltips | fade, `REVEAL`, after the existing delay | immediate |
| Dialogs, confirmations and the image preview | scrim fades, card fades and rises, `ENTER` | immediate |
| Screen change (Chat ↔ Settings) and Settings sections | new content fades in, `REVEAL` | immediate |
| Empty state ↔ conversation (first message, opening a task, New Task) | the composer changes place at once, its frame with it | at once |
| Switching tasks | transcript fades in when its snapshot lands, `REVEAL` | immediate |
| Live transcript rows at the end of the thread (sent message, reply, thinking, tool call, error, stop notice) | height grows from 0 and the row fades in, `ENTER`, so older rows glide up; scrolled up, a fade and 6 px rise | — |
| Sent message | the composer empties at once and the bubble's slot opens from the height it gave up, so the thread does not drop; the bubble rises in, the real row takes its exact place, and "Sending…" and the turn's line share one slot under it | — |
| A step's state | a running step is dim and inks at once when it finishes; nothing on it loops, the turn's line carries the motion | — |
| Disclosed details (tool output, thinking) | fade in, `REVEAL` | immediate |
| Streaming text | grows in place, no animation | — |
| A turn's line ("Maple is thinking", "Worked for 11s") | fades in under the transcript, `REVEAL`, and keeps its place when the turn's first step takes it into the list; while Maple works a shine crosses the words and the mark's blocks shrink and grow one at a time to draw the M (up the left side, through the notch, down the right; never along the bottom), then the mark rests a moment before it draws again; never both shining; the words morph when they change and the time counts whole seconds | immediate |
| Activity chunks between visible messages, shown from their inline headers | fade in independently, `REVEAL`; each chevron turns, `TOGGLE` | immediate |
| Notices, queued messages, cards above the composer | fade and rise, `ENTER` | immediate |
| Files attached to the draft | fade and 6 px rise, `ENTER` | immediate |
| Composer and multi-line fields | height eases to the new line count, `resize(distance)` | same |
| Composer expand / shrink | height eases, `PANEL`; maximize and minimize icons cross-fade and scale, `TOGGLE` | same, reversed |
| A field a choice reveals (Buy credits → Custom amount) | box unfolds to the field's height and the field fades in, `PANEL` | folds the same way, reversed |
| The composer's round button (dictate, send, queue, stop, listening, busy) | fills and glyphs cross-fade, glyphs scale from 60%, `TOGGLE`; it widens into the Queue pill, `TOGGLE`; a sent message's arrow lifts 7 px as it fades; listening breathes, `LISTENING_BREATH` (1.4 s), and the wave beside the mic runs, `LISTENING_WAVE` (1.13 s) | same, reversed |
| The mic beside Send or Queue while a draft waits, and beside Stop during a run | its slot opens and it slides 10 px out from under the round button, `TOGGLE` | folds back the same way |
| The composer's border on focus | eases from its hairline to coral, `TOGGLE` | same, reversed |
| The composer's expand button | fades and scales in from 80% while the pointer is over the box, `ENTER` | fades out, `HOVER` |
| The composer's placeholder changing with the task (new task, reply, queue a follow-up) | the new one fades in, `TOGGLE` | — |
| Integrations turned on or off | only the count's changed characters morph | same |
| Permission mode | the segmented control's knob slides, `TOGGLE`; the strip's icon cross-fades and scales, `TOGGLE`, and its label morphs | same, reversed |
| The attach popover's well | the tile lightens and the clip tilts on hover, `REVEAL`; files dragged over it swap its text | same, reversed |
| Switches and checkboxes | knob slides, fill cross-fades, `TOGGLE` | same, reversed |
| Disclosure chevrons | rotate 90°, `TOGGLE` | same, reversed |
| Look chosen in Settings | every color eases from the one on screen to the new palette, `RECOLOR`; a second choice starts from what is on screen, and the same choice again lets the fade finish | — |
| Sidebar collapse | width eases, `PANEL` | same, reversed |
| Task status in the sidebar, project folders | indicators and folder icons cross-fade, `TOGGLE` | same |
| A running task in the sidebar | grey dot breathes, `RUNNING_BREATH` (2.4 s); on dark a soft band crosses the title, then rests, `RUNNING_SHINE` (4.8 s) | stops at once when the run ends |

The turn's line stays informational and keeps one clock for the whole turn.
Each activity chunk has its own disclosure; folding one leaves the other
chunks and the assistant's explanations alone. Tool details keep their own
disclosure state. Chunk headers use the same hover and chevron motion as
other controls; they do not add another looping indicator.

Loading spinners for work that usually finishes quickly (opening a task,
saving a mode change) appear only after 300 ms, so fast loads never flash a
spinner.

## Implementation

- `Tween` is the one reversible value: a spring on gpui's integrator that
  starts from the value and speed on screen and settles at once under
  reduced motion. Views that own a transition (the sidebar, the composer)
  keep a `Tween` in their state, retarget that same `Tween` when the state
  changes again, sample it in `render`, and call
  `window.request_animation_frame()` only while it moves. Use
  `Tween::pixels` for a length, so it stops within a quarter pixel.
- Starting the app with `MAPLE_MOTION=eased` runs reversible values on their
  token's duration and curve instead of a spring, restarting the curve from
  the value on screen. It exists to compare the two in one build.
- `theme::transition_to` fades the whole palette: every top-level window's
  `theme::sync_window` mixes the frame's colors once from the palette on
  screen, which the color getters then read, and asks for the next frame with
  `cx.refresh_windows()`, so cached views repaint too, and once more after it
  ends. Reduce motion turned on mid-fade lands the fade at the next sync.
- `animated(id, target, ...)` keeps a `Tween` in element state for render code
  that owns no state (chevrons, switches, icon swaps). It never animates on
  mount.
- `.hover_bg(color)` gives a control a background that eases in under the
  pointer and back to the fill the control has at rest. It reads that fill
  from the control, so set it first with `.bg(..)` and leave it unset for a
  control with none; there is no second colour to keep in step. Every hover
  background in the app goes through it. Keep native `.hover()` for the
  cursor and text colour, and native `.active()` for press feedback.
  `motion::reveal(element, visible)` fades a control in and out in place.
- `unfold(id, open, content)` opens content in place: its box eases between
  nothing and the content's height while the content fades, so what follows
  glides, and it folds away the same way. Use it for in-flow content a
  choice shows or hides, not for menus or dialogs, which close at once.
- `fade_in`, `rise_in` and `slide_in` are one-shot entrances keyed by element
  id; a new id replays them. `swap_in(element, id, key)` fades content in
  whenever `key` changes but draws its first appearance at once, for
  content that replaces other content in one place (the window's screen, a
  Settings section). At the start of the fade only what is behind the
  content shows, so its parent must paint an opaque background; the
  window's own backdrop is black.
- Fading an ancestor of a cached view (`Entity::cached`, the sidebar) is
  safe: gpui paints a cached view afresh when the opacity it inherits
  changes. A cached view under a fade therefore re-renders on every frame
  of it, which a short fade can afford and a long one should avoid.
- Fades never block input. A fading screen, transcript or entering card
  takes clicks and keys from its first frame. Do not add a hit-blocking
  cover to hide a change.
- Menus open from their trigger: the panel's fade and slide are drawn inside
  the deferred draw, because opacity does not reach into `deferred()`.
  A menu the keyboard opens appears at once, and keyboard highlight moves
  inside a menu settle at once; pointer openings and hover ease.
- Transcript rows sit in a `gpui::list`, whose items lose element state when
  they scroll away. Their entrance is driven by the arrival time kept in view
  state, so a row animates once and never replays. A row that replaces the
  slot under the transcript (a turn's line, a sent message, a failed
  send) opens from the slot's height, so nothing above it jumps. A turn's
  first step draws the line itself: the line stays where the slot showed it
  and only what is under it opens. The sent
  message's row takes over from its bubble by the key the transcript files
  the row under (`timeline_view_key`), which for a real host's rows is not
  the id the event names; test hand-offs with rows that carry a live or
  stored identity.
- The message being sent is drawn with the sent message's own pieces
  (`attachment_row`, `attachment_thumbnail`, `attachment_chip` and the
  same bubble), so the row that takes over changes nothing inside the
  message: pictures stay above the text at the same size, and a message
  of pictures only has no bubble before or after. The row shows the
  draft's picture until the stored one loads, so a thumbnail never gives
  way to a file name. Anything new a sent message shows must be drawn the
  same way in the preview.
- Every animated frame re-renders the window. Keep animations short, request
  frames only while something moves, and never animate inside cached views
  without an element id that is stable across frames.
- Tests that assert settled layout opt into reduced motion
  (`cx.set_reduce_motion(true)`); motion tests sample deterministic time.
