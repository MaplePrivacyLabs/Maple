# Maple Theme Spec for the gpui Agent Chat UI

This spec gives the exact values that the gpui rewrite must use for the agent
chat UI. Values for agent-only elements, such as sidebar task rows and the
input-requested row, are defined in this spec. Shared values come from these
Maple Research frontend sources:

- `frontend/tailwind.config.cjs` (token names, radius scale)
- `frontend/src/index.css` (HSL tokens for light and dark)
- `frontend/src/chat.css` (chat typography and markdown sizes)
- `frontend/src/components/UnifiedChat.tsx`, `chat/ChatTurn.tsx`,
  `Sidebar.tsx` (class names that bind tokens to elements)

Maple defines the tokens as HSL. This document converts them to hex. Where
the web app draws a translucent color over the page, the "composited" column
gives the flat hex to paint in gpui (dark theme, over `#0A0A0A`).

The dark theme is the primary target. The light theme values are listed in
the same tables.

## 1. Neutral scale

Both themes use one neutral scale.

| Token | Hex |
|---|---|
| neutral-50 | `#FAFAFA` |
| neutral-100 | `#F5F5F5` |
| neutral-200 | `#E5E5E5` |
| neutral-300 | `#D4D4D4` |
| neutral-400 | `#A3A3A3` |
| neutral-500 | `#737373` |
| neutral-600 | `#525252` |
| neutral-700 | `#404040` |
| neutral-800 | `#262626` |
| neutral-900 | `#171717` |
| neutral-950 | `#0A0A0A` |

## 2. Background colors

| Surface | Dark | Light | Source |
|---|---|---|---|
| App background (`--background`) | `#0A0A0A` | `#FAFAFA` | `bg-background` on the chat column and composer area |
| Card / popover (`--card`) | `#171717` | `#FFFFFF` | |
| Muted (`--muted`) | `#262626` | `#F5F5F5` | |
| Sidebar (`--sidebar`) | `#262626` | `#F5F5F5` | `Sidebar.tsx`: `bg-muted dark:bg-[hsl(var(--sidebar))]` |
| Sidebar chrome (`--sidebar-chrome`) | `#404040` | `#FFFFFF` | header and footer strips in the sidebar |
| Sidebar chrome hover | `#525252` | `#F5F5F5` | |
| Sidebar row hover | `#404040` | `#FAFAFA` | |
| Sidebar row selected | `#525252` | `#E5E5E5` | |
| Sidebar row selected + hover | `#737373` | `#D4D4D4` | |
| Sidebar scrollbar thumb | `#525252` | `#A6A6A6` | hover: `#737373` / `#999999` |
| Composer background | `#0A0A0A` | `#FAFAFA` | `bg-background` inside a bordered `rounded-3xl` container |
| User message bubble | `#171717` (`--card`) | `#F5F5F5` (`--muted`) | `ChatTurn.tsx`: `bg-muted dark:bg-card` |
| Assistant message | transparent | transparent | Assistant turns have no bubble. Text sits on the app background. |
| Tool card (`bg-muted/20`) | `#101010` (composited) | `#F8F8F8` (composited) | `rounded-3xl border` collapsible card |
| Inline tool row (`bg-muted/30`) | `#121212` | `#F7F7F7` | web search / small status rows |
| Attachment chip (`bg-muted/50`) | `#181818` | `#F7F7F7` | |
| Tool card, error state (`bg-destructive/5`) | `#140E0D` | `#F8ECE9` | |
| Input requested row (`maple-primary/0.06`) | `#191210` | `#FAF4F1` | the MCP elicitation row |
| Maple surface (`--maple-surface`) | `#171717` | `#FAFAFA` | |
| Maple surface dim | `#262626` | `#BABCCB` | |

## 3. Text colors

| Role | Dark | Light | Source |
|---|---|---|---|
| Primary (`--foreground`) | `#FAFAFA` | `#262626` | message text, tool titles |
| Secondary (`text-foreground/80`) | `#CACACA` (composited) | `#515151` | tool output body |
| Muted (`--muted-foreground`) | `#A3A3A3` | `#737373` | timestamps, status labels, spinner |
| Placeholder (`muted-foreground/60`) | `#666666` | `#A8A8A8` | composer placeholder |
| Link (`foreground/0.72`) | `#B7B7B7` | `#616161` | markdown links, no underline until hover |
| Typing dots (`bg-foreground/60`) | `#9A9A9A` | `#7A7A7A` | three 8 px dots, pulse animation |
| Product label ("Maple") | `#FAFAFA` | `#262626` | 14 px, weight 600 |
| On sidebar chrome | `#FAFAFA` | `#262626` | |
| Primary button text (`--primary-foreground`) | `#0A0A0A` | `#FAFAFA` | on `--primary` fill `#FAFAFA` / `#171717` |

## 4. Accent colors

| Token | Dark | Light | Use |
|---|---|---|---|
| Maple primary (coral) | `#FF9771` | `#FF9771` | send button, focus ring, caret, link accents, permission shield icon, web search icon |
| Maple primary strong | `#E77040` | `#E77040` | bottom stop of the send button gradient |
| On primary | `#0A0A0A` | `#FFFFFF` | icon inside the send button |
| Primary container | `#40261C` | `#FFE8E0` | hover fill on composer icon buttons |
| Ring (`--ring`) | `#FF9771` | `#FF9771` | keyboard focus outline |
| Maple secondary (pebble) | `#6E6F81` | `#8A8B9A` | |
| Maple secondary 700 | `#9F9FAD` | `#5A5B6A` | composer icon buttons (attach, mic) |
| Maple secondary container | `#2F2F37` | `#E8E8ED` | composer border at rest |
| Maple tertiary (bark) | `#8C645A` | `#9E7469` | |
| Blue | `#3FDBFF` | `#3FDBFF` | "new" dot ring in sidebar |
| Purple | `#9469F8` | `#9469F8` | |
| Bitcoin | `#F7931A` | `#F7931A` | |

Send button: 32 x 32 px circle. Vertical gradient from `#FF9771` (top) to
`#E77040` (bottom). Icon color is On primary at 90 % opacity.

## 5. Border colors

| Border | Dark | Light | Source |
|---|---|---|---|
| Default (`--border`) | `#262626` | `#E5E5E5` | user bubble border, dividers |
| Input (`--input`) | `#262626` | `#E5E5E5` | |
| Composer at rest | `#2F2F37` | `#E8E8ED` | `border-[hsl(var(--maple-secondary-container))]` |
| Composer focused | `#FF9771` | `#FF9771` | `focus-within:border-[hsl(var(--maple-primary))]` |
| Tool card (`border-muted/40`) | `#151515` (composited) | `#F8F8F8` | almost invisible; the card reads as a soft fill |
| Tool card error (`border-destructive/35`) | `#4F271D` | `#EFC9BF` | |
| Input requested row (`maple-primary/0.45`) | `#784A38` | `#FDC8B8` | |
| Sidebar right edge (`border-border/20`) | `#262626` | `#EEEEEE` | 1 px |
| Markdown blockquote left bar | `#262626` (4 px, 0.25 em) | `#E5E5E5` | |

Border width is 1 px everywhere unless stated.

## 6. Radius scale

`--radius` is `0.5rem` (8 px).

| Name | Px | Use |
|---|---|---|
| sm | 4 | |
| md | 6 | |
| lg | 8 | |
| xl | 12 | small icon buttons, image thumbnails, code blocks |
| 2xl | 16 | user bubble, inline tool row, attachment chip |
| 3xl | 24 | composer, tool card |
| full | 9999 | send button, typing dots |

## 7. Spacing scale used in the chat

Tailwind unit = 4 px.

| Element | Value |
|---|---|
| Transcript column max width | 896 px (`max-w-4xl`), centered |
| Transcript padding | 16 px (24 px on desktop) |
| User turn vertical padding | 16 px top and bottom |
| User turn, stacked (consecutive user turns) | 4 px top, 0 bottom |
| User bubble max width | min(100 %, 672 px) |
| User bubble padding | 16 px horizontal, 12 px vertical |
| Assistant turn vertical padding | 16 px (desktop: 16 px all sides) |
| Assistant turn: gap between avatar column and content | 12 px (desktop), 8 px (narrow) |
| Assistant avatar | 32 x 32 px |
| Assistant content: gap between blocks | 8 px |
| Gap between turns | 0 extra; the turn padding gives 32 px between two message bodies |
| Tool card padding | 16 px horizontal, 12 px vertical |
| Tool card bottom margin | 8 px |
| Tool card: gap icon to title | 8 px |
| Tool card body indent | 24 px left, 8 px top |
| Inline tool row padding | 12 px horizontal, 8 px vertical |
| Input requested row padding | 16 px horizontal, 12 px vertical |
| Composer outer padding | 16 px horizontal, inside the 896 px column |
| Composer text area | 16 px left, 32 px right padding |
| Composer bottom toolbar | icon buttons 32 x 32 px (36 px on desktop), 8 px gap |
| Action row (copy etc.) gap | 4 px |
| Code block padding | 16 px top, 16 px sides, 8 px bottom |
| Markdown paragraph bottom margin | 10 px |
| Markdown heading top margin | 24 px, bottom 16 px |

## 8. Typography

Font family: **Manrope**, sans-serif fallback. Code: `ui-monospace`,
SF Mono, Menlo, Consolas.

| Text | Size | Line height | Weight |
|---|---|---|---|
| App body (chrome) | 14 px | normal | 400 |
| Chat message text (`--chat-font-size`) | 15 px | 1.65 (~25 px) | 400 |
| Chat message letter spacing | 0.1 px | | |
| Chat "sm" tier (tool cards, status) | 14 px | 20 px | 400 |
| Tool title | 13 px | 20 px | 500 |
| Tool meta / status label | 11 px | 20 px | 400 |
| Chat "xs" tier | 12 px | 16 px | 400 |
| Product label ("Maple") | 14 px | 1 | 600 |
| Composer text | 16 px | 24 px | 400 |
| Markdown h1 | 2 em | | 600 |
| Markdown h2 | 1.5 em | | 600 |
| Markdown h3 | 1.25 em | | 600 |
| Markdown h4 | 1 em | | 600 |
| Bold | | | 600 |
| Code block | 85 % (~12.75 px) | 1.45 | 400 |
| Inline code | 85 % | | 400 |
| Input requested row title | 14 px | 20 px | 500 |
| Input requested row detail | 12 px | 16 px | 400, muted |

## 9. Status colors

| State | Dark | Light | Where |
|---|---|---|---|
| Running tool | spinner in muted `#A3A3A3` / `#737373`; title text in muted | | `Loader2` 16 px, spin |
| Success | `#87A253` | `#7B8F4A` | check icon 16 px (`text-maple-success`) |
| Error (`--destructive`, both themes) | `#D05E41` | `#D05E41` | X icon, status label, card border/fill (see sections 2 and 5) |
| Error (`--maple-error`) | `#CC5233` | `#D05E41` | inline search rows, inline error text |
| Warning / incomplete | `#CE994B` | `#D4A35A` | X icon and label for interrupted tools; 6 px dot in "waiting" pill |
| Info | `#6C7E93` | `#7E8DA1` | |
| Input requested row (pending) | icon `#FF9771`; border `#784A38`; fill `#191210` | icon `#FF9771`; border `#FDC8B8`; fill `#FAF4F1` | `ShieldCheck` 16 px. Resolved state returns to the plain tool card |
| Typing indicator | three 8 px dots `#9A9A9A`, pulse with 0 / 75 / 150 ms delay | `#7A7A7A` | |

## 10. Syntax highlighting (dark)

| Token | HSL | Hex |
|---|---|---|
| comment | 225 27% 43% | `#505F8B` |
| keyword | 199 95% 74% | `#7ED4FC` |
| string | 93 75% 67% | `#B0EA6C` |
| number | 22 100% 69% | `#FFA361` |
| attribute | 270 75% 78% | `#CAA1F1` |
| selector tag | 158 64% 65% | `#6CDEB1` |
| addition | 211 93% 75% | `#84BEFB` |
| deletion | 349 86% 72% | `#F57A93` |
| punctuation | 225 27% 70% | `#9EA9C7` |

## 11. Notes for the gpui implementation

- The web app paints many surfaces with alpha. gpui can paint the composited
  hex values given above instead. This avoids blend order errors.
- The user bubble in dark mode is `#171717` on `#0A0A0A` with a `#262626`
  border. The contrast is low by design.
- The composer border is the only element that changes color on focus
  (`#2F2F37` to `#FF9771`). Buttons show focus with a 2 px `#FF9771` ring.
- The coral `#FF9771` is the same in both themes. Only the "on primary" text
  changes (`#0A0A0A` dark, `#FFFFFF` light).

## 12. Standard looks and Maple Finishes

Settings → Appearance shows the current theme, a small swatch of its material
and its name, with Change beside it. Change unfolds every look as one Theme
grid under it and becomes Done, which folds the grid away again, as Escape
does once any details are put away; leaving the page puts it away at once,
without a fold. The grid has four tiles to a row: the looks everyone has
(Auto, which follows the OS, Cloud and Graphite) beside Mecha; Carbon,
Titanium, Dracula and Patina, also on every plan; and Steel and Olive, with
Max and higher, beside Enamel and Gilded, earned by use. Titanium and Mecha
are light; the other finishes are dark.

From December 1 through January 6 (local time), the first two rows are
Auto, Christmas, Cloud, Graphite / Mecha, Carbon, Dracula, Patina. Christmas
is available on every plan. Its brass bells and sealed letter stay in the
sidebar, away from the transcript and composer. The picker checks the date
when opened and keeps its order until closed. Titanium returns on January 7.
Both choices keep their own saved IDs year-round. If the current look isn't
in the grid, its swatch stays above it and Tab lands on Auto without applying it.

Each tile is a miniature window in the look's own colors floating on
its material (`app/assets/themes/`), with the name under it. The materials
are one family, generated together by the design artifacts'
`make_theme_images.py`: layered plates of each look's material under one
sweeping curve and one soft light from the upper left, so they read as a set
and every one stays legible at the Theme row's swatch size. A tile the
account does not hold shows a lock and what it takes (Max, or the credits to
use, as in 10M credits) on one line with its name; when they do not fit, the
name truncates first, down to 32 pt, then the requirement. An earned one
shows a bar under its window with the credits used toward it. The grid is one
radio group with one Tab stop. Arrow keys choose through it: Left and Right
in reading order, Up and Down within the column, all wrapping, Home and End
to the first and last tile. A tile, or Upgrade, that keyboard focus lands on
scrolls into view, as Application Vim's selection does. The selected ring and
the keyboard focus ring use `accent_ink`, which holds 3:1 on the card.

The earned finishes unlock once the account has used $10,000 and $21,000 of
credits. Settings never shows the dollar goal; it converts it with billing's
`credits_per_usd` from `GET /v1/maple/usage/prices` (10,000,000 and
21,000,000 credits at today's rate) and compares it with the credits used,
the sum of every month `GET /v1/maple/usage` returns across Maple apps, API
keys and both pools, as the Usage page adds its months up. Both are fetched
once on arriving at Appearance (the rate only if the Usage page has not
already read it); nothing is fixed in the app but the dollar goals. Settings
reads the plan from Billing and never grants a finish itself; plan answers,
the app's and Settings' alike, are ordered by when their request started, so
an older or failed answer never undoes a newer one, and a plan read for one
account is never worn for another. A saved Max finish on an account known not
to hold Max is worn as Auto and stays saved, so it comes back with the plan;
an unknown plan keeps it. An earned finish that is worn stays unlocked. Locks
stay hidden until the answer for that finish arrives; a finish chosen before
then waits for it, and if the read failed, asks again for only what is
missing (the plan alone, or the rate or credits used). Failing again lets the
choice go and says so under the grid until a reading succeeds. Choosing a
locked finish unfolds how to get it under the grid. The details stay open
when the same tile is chosen again, and fold away after a click off the grid
and the details, Escape (which puts them away before it folds the grid),
Done, or a reading that shows the account holds the finish; keyboard focus
on Upgrade then goes back to the finish's tile. Choosing a locked Max finish
also previews it: it is worn without saving while its details are open, with
Upgrade (to Billing) the only control. Folding them, another choice or
leaving Settings puts the saved theme back. Earned finishes are never
previewed; their details show the credits used toward them instead (the
meter's fill in `accent_ink`, 3:1 on its track). Moving between two earned
finishes keeps that meter in place: the bar eases to the new share as the
goal counts to the new one, and the figures hold the width of the longest
goal, so nothing beside them shifts. Debug builds read
`MAPLE_DEBUG_FINISHES` (for example `plan=free,credits=720000`) to show
locked and earned states on any account, `MAPLE_DEBUG_OPEN_SETTINGS=appearance`
to open Settings on that page at launch (`themes` opens its grid too), and
`MAPLE_DEBUG_THEME` (a saved ID such as `gilded`) to wear a look once the
chat is up without saving it; release builds and tests ignore all three.

Settings has no accent choice; each finish comes with its own. Carbon and
Steel draw Maple orange bright with an ink label (`#F67D57`), and Titanium's
light metal a deeper step of it with a white label (`#D2522A`, filled
`#C14A23` under a label). The rest keep accents of their own: cobalt
(`#2346D1`, beside Mecha's red send plate and yellow selection), Dracula
purple (`#BD93F9`), bone (`#E2D9BC`), verdigris (`#56C2A2`), lapis blue
(`#78B4EF` with an ink label, filled `#92CBFF`) and antique gold (`#D8BC78`
with an ink mark, filled `#C4A15A` with an ink label). Gilded is black and
gold: warm blacks (`#0D0B08`) with ivory reading text (`#F1E6CC`) and gold
type. Titanium is satin titanium: cool silver surfaces (`#EBEDEF`) with
graphite type. Enamel is lapis enamel: deep blue surfaces (`#111A34`) with
porcelain type. Dracula is the editor theme from draculatheme.com, as #1653
first drew it.

The saved `theme` setting is the choice's stable ID: `system`, `light` and
`dark` for the standard looks, which are the values earlier versions saved,
and a finish's ID (`mecha`, `carbon`, `titanium`, `dracula`, `patina`,
`steel`, `olive`, `enamel`, `gilded`). `copper` and `brass`, from an earlier
lineup, wear Carbon and Gilded. An unknown ID, such as a finish from a newer
version, draws as Standard Maple and stays saved until the user picks
another look.

Each finish is a `Theme` in `app/src/ui/theme/palettes.rs` and lists every
role. `text_roles_read_on_every_surface` and `rendered_pairs_meet_their_floors`
pin the pairs the app draws, and every finish meets them without exemptions:
4.5:1 for body text and labels; 3:1 for status and link colors and for marks,
knobs and focus rings. The legacy accent button fills with `accent_fill`
(`accent_fill_hover` hovered), which equals the accent except where the
accent suits marks better than a label (Titanium, Enamel, Gilded). The
slider thumb has its own role, `slider_thumb`. A finish's chart keeps the
validated light or dark series with gridlines of its own.

A choice made in Settings goes through `theme::transition_to`: the new palette
is active at once, but every color on screen eases to it over the `RECOLOR`
motion token (240 ms), mixed in Oklab, once per frame. A second choice mid-way
starts from the colors on screen; the same choice again lets the fade finish.
Reduced motion switches at once, and turned on mid-fade lands the fade on the
next frame. Each window's `theme::sync_window` mixes the frame's colors once,
which the color getters and `cx.theme()` then read, and asks every window for
the next frame until the fade ends. `theme::preview` wears a look without
saving it (`theme::previewing()`), and the next `transition_to` or
`apply_preference` ends it. Translucent overlays, shadows and monochrome
marks switch with `theme::is_light()` at once, and the usage chart with the
active theme.

### Materials

A finish can be made of something as well as colored: a `Theme` may carry a
`material` (`app/src/ui/theme/materials.rs`) that adds a sheet of its metal,
the relief and polish of its keys, wells and cards, lamps for status, and the
outline of its plates, as data beside its palette. Mecha, Titanium, Enamel and
Gilded wear one; Cloud, Graphite and every other finish have none and draw
flat, exactly as before. The palette still owns every color text is drawn in,
so the contrast tests keep covering what people read.

- **Sheet.** An opaque image of the metal (`app/assets/materials/`, 300×1100
  pt at 2x for the brushed sheets, whose grain needs it, and at 1x for
  Enamel's unbrushed glaze, which has no detail finer than a point) drawn
  behind everything in the chat and Settings sidebars, from their top left at
  its own width, as tall as the sidebar (the window, less the title bar the
  app draws where the system draws none) or its own height if that is more.
  The parts of a sidebar leave their own backgrounds clear over it; the chat
  sidebar's footer, which must hide the rows scrolling under it, draws its own
  piece lined up with the rest. A fade into a flat color can't match metal, so
  over a sheet cut-off titles end in an ellipsis instead. Every color the
  sheet holds keeps the sidebar's text, muted text, icons, focus ring, Vim
  marker and pin over their floors (`sheets_keep_sidebar_type_over_their_floors`
  reads its palette). Gilded's sheet, plate and coin are generated by the
  design artifacts' `premium/textures.py`: brushed black metal with a soft
  falloff of light from the top, fine horizontal brushing and grain, and no
  sweeping reflections. Titanium's and Enamel's are generated by the design
  artifacts' `rework/app_assets.py`: horizontal satin brushing with a broad
  reflection, and an unbrushed glaze with a broad light and a narrow
  rolled-edge reflection. Each is saved with only the colors it uses in its
  palette, so the tests read exactly what is on screen.
- **Keys.** The selected task row, the composer's controls and the filled pill
  buttons can be raised: a light lip along the top, a ring and a cast shadow,
  and a press that sinks the key by its travel instead of the flat inset
  press. A key face may bring its own fills and label colors, as Enamel's
  enamel caps do; `material_faces_and_lamps_meet_their_floors` holds those
  labels to 4.5:1 on every fill the key shows. Raised composer controls stand
  6 pt apart instead of 4 so their rings keep some air.
- **Send key.** Round by default, or a key of its own size and radius
  (Mecha's plate, Enamel's 34-point key, Gilded's 36-point coin). It grows out
  of the round button as the material fades in, its corners tighter than the
  circle's from the first frame. Its relief fades with the send fill, so the
  key stands up, and a press sinks it, only while there is something to send.
  A material may strike a coin for it: an image three times the key's size
  drawn over the fill under the arrow; the arrow clears 3:1 on every opaque
  color it holds, hovered and pressed too.
- **Inlays.** Gilded sets brushed gold into your messages' bubbles and the
  selected task row, and Titanium a darker strip of satin titanium into the
  selected row alone: an opaque image of the metal stretched over each inside
  its border, fading in and out with the material. A light hairline along its
  top and shade along its foot are drawn over the image (a surface's own
  inset shadows paint under its children). Text on it takes the metal's own
  ink in place of the palette's, and the row's project line its detail color.
  On the selected row the status marks take the detail color, unlit, and the
  hover buttons sit on the same metal, lined up with the row's own, their
  hover and press a tint over it. `inlays_keep_their_labels_over_their_floors`
  reads every color the image holds: label and detail at 4.5:1, an icon under
  the press tint at 3:1. While a material fades, its text changes lightness
  once, halfway, from the palette's to the metal's ink, in step with the
  metal; where the metal at that frame's opacity would leave the text under
  4.5:1 it holds back before the switch, or comes forward after it, so every
  frame reads at 4.5:1 or as well as the palette's own text on the surface
  under it (two looks of opposite lightness pass through grey), on the
  selected row's fill at rest and hovered alike.
  `inlaid_text_reads_on_every_frame_of_a_fade` checks every frame both ways
  and with fades turned back part way. Only a material with a sheet inlays the
  selection, since elsewhere titles fade into the row's color. A row being
  renamed goes without its metal, and a running title on metal goes without
  its shine, which would wash out the metal's ink.
- **Wells and cards.** The composer, code blocks and diffs can be carved in;
  your messages' bubbles and permission requests get a lip or a cast shadow.
- **Lamps.** The dot of a task that finished unseen sits in a dark bezel and
  glows in its own color; the running dot keeps its own breathing glow. A lamp
  clears 3:1 on the sidebar by its own color or its bezel. On metal every mark
  takes the metal's detail color, unlit.
- **Groove.** A material may engrave the line over the sidebar's footer: a cut
  with light under it, Mecha's seam between two plates.
- **Plates.** Mecha cuts the top-right and bottom-left corners of its rows,
  cards, composer, controls and pills nearly square, like plate armour. The
  composer's frame is cut to match, and frame and box rise as one plate with
  one shadow: the plate's relief takes over from the frame's lift, and the box
  casts none of its own.

The material fades with the palette: during `theme::transition_to` the one
leaving fades out over the first half of `RECOLOR` and the one arriving fades
in over the second, so two never show at once. A choice made mid-fade starts
from the material on screen, and reduced motion switches at once.
