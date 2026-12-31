//! Text input, ported from the gpui 0.2.2 `input` example and adapted for
//! Maple: neutral theming, optional password masking, an Enter-key hook for
//! form submit and composer send, and an optional multi-line mode that wraps
//! text and grows with its content (Shift+Enter inserts a newline). In the
//! chat composer that newline also continues a Markdown list.

mod bounds;
mod code;
mod list_continuation;
pub mod vim;
pub(crate) mod vim_actions;

use super::popup::{Menu, MenuItem, Placement, Popup};
use super::{application_vim, motion, spell, theme};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, Bounds, ClipboardEntry, ClipboardItem, ContentMask, Context, CursorStyle, Element,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, Font,
    GlobalElementId, InteractiveElement, LayoutId, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, SharedString, Style, Subscription, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, WrappedLine, actions, div, fill, point, prelude::*, px, relative, rgb,
    size,
};
use unicode_segmentation::UnicodeSegmentation;

use self::vim::{
    HistoryPlan, HistorySnapshot, InsertEditKind, InsertEntry, LifecycleEvent, Motion, VimCommand,
    VimMode, VimOutcome, VimSignal, VimState, VimStatus,
};
use self::vim_actions::{
    VimBeginFind, VimBeginOperator, VimBeginReplace, VimCancel, VimChangeCase, VimContextual,
    VimCountDigit, VimDeleteChars, VimEnterInsert, VimInsertDeleteLine, VimInsertDeleteWord,
    VimJoinLines, VimMotion, VimOpenLine, VimPaste, VimRedo, VimRepeat, VimShortcut,
    VimSwapVisualEnds, VimToggleVisual, VimToggleVisualLine, VimUndo,
};

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        SelectLineStart,
        SelectLineEnd,
        DeleteToLineStart,
        DeleteToLineEnd,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordBackward,
        DeleteWordForward,
        ParagraphStart,
        ParagraphEnd,
        SelectParagraphStart,
        SelectParagraphEnd,
        DocumentStart,
        DocumentEnd,
        SelectDocumentStart,
        SelectDocumentEnd,
        Up,
        Down,
        SelectUp,
        SelectDown,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
        Undo,
        Redo,
    ]
);

type EnterHandler = Box<dyn Fn(String, &mut Window, &mut Context<TextInput>) + 'static>;
type PasteImageHandler = Box<dyn Fn(gpui::Image, &mut Window, &mut Context<TextInput>) + 'static>;
type VimLeaveHandler = Box<dyn Fn(&mut Window, &mut Context<TextInput>) + 'static>;
type ApplicationEscapeHandler = Box<dyn Fn(&mut Window, &mut Context<TextInput>) + 'static>;
/// First look at a key press with the input's current text. Return true to
/// consume it. The handler runs while this input is being updated, so it
/// must not read or update this input entity; defer anything that does.
type KeyHandler = Box<
    dyn Fn(&gpui::KeyDownEvent, &SharedString, &mut Window, &mut Context<TextInput>) -> bool
        + 'static,
>;

#[derive(Clone)]
struct ImeBaseline {
    content: String,
    range: Range<usize>,
}

// Speech is a display-only suffix. All GPUI and IME offsets still refer to
// the real document. Only a final result or deliberate edit commits words.
struct ProvisionalInsert {
    anchor: usize,
    words: SharedString,
    lines: usize,
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    provisional: Option<ProvisionalInsert>,
    dictation_invalidated: bool,
    placeholder: SharedString,
    placeholder_key: Option<&'static str>,
    /// When a translated placeholder last changed to another, so the new
    /// one fades in rather than swapping at once.
    placeholder_changed: Option<std::time::Instant>,
    selected_range: Range<usize>,
    selection_reversed: bool,
    /// A soft wrap has two visual caret positions at the same byte offset.
    /// Line-start commands keep the caret on the following display row.
    cursor_affinity: CursorAffinity,
    /// Desired horizontal position during a run of vertical arrow commands.
    /// A short row must not pull later movements away from this column.
    vertical_goal_x: Option<Pixels>,
    marked_range: Option<Range<usize>>,
    last_layout: Option<TextLayout>,
    last_bounds: Option<Bounds<Pixels>>,
    /// Horizontal scroll of a single-line input so the cursor stays in
    /// view when the text is wider than the box.
    scroll_x: Pixels,
    /// Vertical scroll of a multi-line input so text taller than the box
    /// stays reachable. Positive values scroll down.
    scroll_y: Pixels,
    /// Scroll the cursor into view on the next prepaint. Set by edits and
    /// cursor moves; a wheel scroll leaves it unset so the view stays put.
    keep_cursor_visible: bool,
    /// Wrap long text and accept Shift+Enter newlines; the element grows
    /// with the content up to `max_lines`.
    multiline: bool,
    /// Fill the parent's height instead of sizing to the content
    /// (expanded composer).
    fill_height: bool,
    max_lines: usize,
    /// Last (text, wrap width, font, size, line-height) -> row count, so
    /// layout does not re-shape unchanged text every frame, and a chat
    /// face/size change does not keep a stale row count.
    measure_cache: Option<(SharedString, Pixels, Font, Pixels, Pixels, usize, usize)>,
    /// Drawn height of a multi-line input that sizes to its text, eased
    /// between row counts (see [`Growth`]).
    growth: Option<Growth>,
    /// Shaped lines from the last prepaint with the inputs they came
    /// from; reused while nothing that affects shaping has changed.
    shape_cache: Option<ShapeCache>,
    is_selecting: bool,
    /// The right-click menu, keyed by the window position it opened at.
    popup: Popup<TextInput, gpui::Point<Pixels>>,
    /// Render '*' in place of content characters (password fields).
    mask: bool,
    /// Eight ASCII code characters, drawn as slots around a four/four separator.
    segmented_code: bool,
    /// Clear the content once the Enter hook has consumed it (composer behavior).
    /// Explicit tab order for this input within its surface. Inputs without
    /// distinct indices collapse onto the same tab-stop path, which makes
    /// focus navigation a no-op.
    tab_index: Option<isize>,
    on_enter: Option<EnterHandler>,
    /// Called when the clipboard holds an image instead of text.
    on_paste_image: Option<PasteImageHandler>,
    /// First look at every key press; returning true consumes the key.
    on_key: Option<KeyHandler>,
    /// Underline words the dictionary rejects (composer only).
    spell_check: bool,
    /// Byte ranges of misspelled words, refreshed on every content change
    /// so prepaint only reads it.
    misspelled: Vec<Range<usize>>,
    /// `spell::generation()` at the last check. Text set before the
    /// dictionary finished loading is re-checked when this falls behind.
    spell_generation: (u32, bool),
    /// The misspelled word under the open right-click menu, with its
    /// replacement candidates.
    spell_menu: Option<(Range<usize>, Vec<String>)>,
    /// Text states before each edit, oldest first. Capped at
    /// [`UNDO_DEPTH`]; the oldest goes when the cap is reached.
    undo_stack: VecDeque<EditSnapshot>,
    /// States undone so far, newest last. An edit clears them.
    redo_stack: Vec<EditSnapshot>,
    /// Where the last edit left the cursor, so a run of typing or
    /// deleting at that point folds into one undo step.
    last_edit: Option<EditAnchor>,
    /// Whether this input is the main chat composer. Kept separately from the
    /// optional engine so a disabled composer still has the right key context
    /// without letting stale modal state participate in ordinary editing.
    is_composer: bool,
    /// Present only while composer Vim is enabled. An absent engine is a hard
    /// boundary: ordinary caret, selection, popup, and focus lifecycles cannot
    /// be overwritten by stale modal offsets.
    vim: Option<VimState>,
    /// Repeat the screen's application-Vim marker on the focused input's
    /// own key context. GPUI resolves bindings from the focused context, so
    /// this cannot rely on an ancestor screen marker alone.
    application_vim: bool,
    /// Stable state behind an active IME composition. Only its final commit
    /// becomes part of the current Vim insertion transaction.
    vim_ime_baseline: Option<ImeBaseline>,
    /// Synchronous application-region transition used by Normal Escape.
    on_vim_leave: Option<VimLeaveHandler>,
    /// Synchronous return from an ordinary field to its owning application
    /// navigation proxy. Kept separate from composer Vim's mode transition.
    on_application_escape: Option<ApplicationEscapeHandler>,
    /// Commits an Insert transaction and clears pending grammar when focus
    /// leaves the composer.
    focus_out_subscription: Option<Subscription>,
    /// Focus went from the field into its own right-click menu, which
    /// suspended Vim instead (see `on_right_click`). If the menu closes
    /// without handing focus back, focus left the field through it.
    focus_in_menu: bool,
}

/// How many text states one input remembers for undo.
const UNDO_DEPTH: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CursorAffinity {
    Upstream,
    Downstream,
}

/// The content and selection before an edit.
#[derive(Clone)]
struct EditSnapshot {
    content: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    cursor_affinity: CursorAffinity,
}

/// The kinds of edit that fold into one undo step. Everything else
/// (a paste, an edit over a selection, an IME composition, new text
/// set from code) starts its own step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Insert,
    Delete,
}

/// The last edit and the cursor it left behind.
#[derive(Clone, Copy, PartialEq, Eq)]
struct EditAnchor {
    kind: EditKind,
    offset: usize,
}

impl TextInput {
    /// Intercept key presses before the input's own handling. The composer
    /// uses this for slash-palette navigation; the handler receives the
    /// input's current text so it never reads this entity mid-update.
    pub fn on_key(
        mut self,
        handler: impl Fn(
            &gpui::KeyDownEvent,
            &SharedString,
            &mut Window,
            &mut Context<TextInput>,
        ) -> bool
        + 'static,
    ) -> Self {
        self.on_key = Some(Box::new(handler));
        self
    }

    /// A catalog-backed placeholder and accessibility label that follow live language changes.
    pub fn localized(key: &'static str, cx: &mut Context<Self>) -> Self {
        let mut input = Self::new("", cx);
        input.placeholder_key = Some(key);
        input
    }

    fn placeholder(&self) -> SharedString {
        self.placeholder_key
            .map_or_else(|| self.placeholder.clone(), super::i18n::tr)
    }

    pub fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: "".into(),
            provisional: None,
            dictation_invalidated: false,
            placeholder_key: None,
            placeholder: SharedString::from(placeholder.to_string()),
            placeholder_changed: None,
            selected_range: 0..0,
            selection_reversed: false,
            cursor_affinity: CursorAffinity::Upstream,
            vertical_goal_x: None,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            scroll_x: px(0.),
            scroll_y: px(0.),
            keep_cursor_visible: false,
            multiline: false,
            fill_height: false,
            max_lines: 8,
            measure_cache: None,
            growth: None,
            shape_cache: None,
            is_selecting: false,
            popup: Popup::new(|this| &mut this.popup, cx),
            mask: false,
            segmented_code: false,
            tab_index: None,
            on_enter: None,
            on_paste_image: None,
            on_key: None,
            spell_check: false,
            misspelled: Vec::new(),
            spell_generation: (0, false),
            spell_menu: None,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            last_edit: None,
            is_composer: false,
            vim: None,
            application_vim: false,
            vim_ime_baseline: None,
            on_vim_leave: None,
            on_application_escape: None,
            focus_out_subscription: None,
            focus_in_menu: false,
        }
    }

    /// One native text field with code slots, retaining ordinary editing and
    /// accessibility. Pairing submission remains an explicit form action.
    pub fn pairing_code(mut self) -> Self {
        self.segmented_code = true;
        self
    }

    /// Mark this input as the chat composer and choose its initial modal
    /// state. Ordinary inputs never call this builder.
    pub fn composer_vim(mut self, enabled: bool) -> Self {
        self.is_composer = true;
        self.vim = enabled.then(|| VimState::at(&self.content, self.cursor_offset()));
        self
    }

    pub fn application_vim(mut self, enabled: bool) -> Self {
        self.application_vim = enabled;
        self
    }

    pub fn set_application_vim_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.application_vim != enabled {
            self.application_vim = enabled;
            cx.notify();
        }
    }

    /// Handle a second composer Escape (already in Normal mode) by returning
    /// synchronously to the owning application's semantic focus proxy.
    pub fn on_vim_leave(
        mut self,
        handler: impl Fn(&mut Window, &mut Context<TextInput>) + 'static,
    ) -> Self {
        self.on_vim_leave = Some(Box::new(handler));
        self
    }

    /// Return Escape from an ordinary input to its screen-owned semantic
    /// focus proxy while application Vim is enabled. The key binding remains
    /// context-gated, so ordinary inputs keep their standard editing behavior
    /// when application Vim is off.
    pub fn on_application_escape(
        mut self,
        handler: impl Fn(&mut Window, &mut Context<TextInput>) + 'static,
    ) -> Self {
        self.on_application_escape = Some(Box::new(handler));
        self
    }

    pub fn vim_mode(&self) -> Option<VimMode> {
        self.vim.as_ref().map(VimState::mode)
    }

    pub fn vim_status(&self) -> Option<VimStatus> {
        self.vim.as_ref().map(VimState::status)
    }

    /// Underline misspelled words and offer replacements in the
    /// right-click menu.
    pub fn spell_check(mut self) -> Self {
        self.spell_check = true;
        self
    }

    /// Recompute the misspelled ranges. Call after every content change.
    fn refresh_spelling(&mut self) {
        if self.spell_check && !self.mask {
            if self.spell_generation != spell::generation() {
                self.spell_menu = None;
            }
            self.spell_generation = spell::generation();
            self.misspelled = spell::misspelled_ranges(&self.content);
        }
    }

    /// Replace the word under the right-click menu with `replacement`.
    fn apply_suggestion(&mut self, range: Range<usize>, replacement: &str, cx: &mut Context<Self>) {
        if self.content.get(range.clone()).is_none() {
            return;
        }
        self.replace_range_with_kind(range, replacement, InsertEditKind::SelectionReplacement, cx);
    }

    /// Give this input an explicit position in the tab order.
    ///
    /// The order lives on the focus handle, not only on the element: gpui
    /// applies an element's `tab_index` only to a focus handle it creates
    /// itself, and this input tracks its own handle. Without this the handle
    /// stays a non-tab-stop and `window.focus_next` skips the input.
    pub fn with_tab_index(mut self, index: isize) -> Self {
        self.tab_index = Some(index);
        self.focus_handle = self.focus_handle.clone().tab_index(index).tab_stop(true);
        self
    }

    pub fn masked(mut self) -> Self {
        self.mask = true;
        self
    }

    /// The text assistive technology may read. A masked field never exposes
    /// its content, matching what it draws.
    fn accessible_value(&self) -> Option<SharedString> {
        (!self.mask).then(|| self.content.clone())
    }

    /// The accessibility role reported for this field. Masked inputs report
    /// `PasswordInput` so assistive technology announces them as password
    /// fields.
    fn accessible_role(&self) -> gpui::Role {
        if self.mask {
            gpui::Role::PasswordInput
        } else if self.multiline {
            gpui::Role::MultilineTextInput
        } else {
            gpui::Role::TextInput
        }
    }

    /// Wrap text and grow with the content, up to `max_lines` rows.
    pub fn multiline(mut self, max_lines: usize) -> Self {
        self.multiline = true;
        self.max_lines = max_lines.max(1);
        self
    }

    fn visible_line_limit(&self) -> usize {
        self.provisional
            .as_ref()
            .map_or(self.max_lines, |p| p.lines)
    }

    /// Fill the parent's height (used while the composer is expanded).
    pub fn set_fill_height(&mut self, fill: bool, cx: &mut Context<Self>) {
        if self.fill_height != fill {
            self.fill_height = fill;
            // Back to sizing by the text: start from its height rather
            // than easing from the rows before the fill.
            self.growth = None;
            cx.notify();
        }
    }

    /// The field's height as drawn last frame, and the height its text
    /// needs (one to `max_lines` rows). They differ while it fills its
    /// parent; the expanded composer eases back to the text's height.
    pub fn drawn_and_text_height(&self) -> Option<(Pixels, Pixels)> {
        let (layout, bounds) = (self.last_layout.as_ref()?, self.last_bounds.as_ref()?);
        let text = layout
            .height()
            .min(layout.line_height * self.visible_line_limit() as f32);
        Some((bounds.size.height, text))
    }

    /// How much shorter the field gets when it is cleared: the height of
    /// its text beyond one row. Nothing while it fills its parent, which
    /// keeps its height whatever it holds.
    pub fn height_beyond_one_row(&self) -> Pixels {
        if self.fill_height {
            return px(0.);
        }
        self.last_layout.as_ref().map_or(px(0.), |layout| {
            let text = layout
                .height()
                .min(layout.line_height * self.visible_line_limit() as f32);
            (text - layout.line_height).max(px(0.))
        })
    }

    /// The height to draw for `rows` measured at `width` in `font`. A
    /// new row count under the same measure comes from the text, so the
    /// box eases to it from the height on screen; a new width or font
    /// (a window resize, the sidebar sliding, a chat font change), the
    /// first layout, and reduced motion snap.
    fn grow(
        &mut self,
        rows: usize,
        width: Pixels,
        font: &Font,
        font_size: Pixels,
        line_height: Pixels,
        reduced: bool,
    ) -> Pixels {
        let target = (line_height * rows as f32).as_f32();
        match &mut self.growth {
            Some(growth)
                if growth.width == width
                    && growth.font == *font
                    && growth.font_size == font_size
                    && growth.line_height == line_height =>
            {
                let now = motion::now();
                let distance = px(target - growth.height.value(now));
                let (height, _) =
                    growth
                        .height
                        .step(target, motion::resize(distance), now, reduced);
                growth.drawn = height;
                px(height)
            }
            _ => {
                self.growth = Some(Growth {
                    height: motion::Tween::pixels(target),
                    drawn: target,
                    width,
                    font: font.clone(),
                    font_size,
                    line_height,
                });
                px(target)
            }
        }
    }

    pub fn on_enter(
        mut self,
        handler: impl Fn(String, &mut Window, &mut Context<TextInput>) + 'static,
    ) -> Self {
        self.on_enter = Some(Box::new(handler));
        self
    }

    /// Receive images pasted with Ctrl-V; text pastes go into the input.
    pub fn on_paste_image(
        mut self,
        handler: impl Fn(gpui::Image, &mut Window, &mut Context<TextInput>) + 'static,
    ) -> Self {
        self.on_paste_image = Some(Box::new(handler));
        self
    }

    /// Attach or replace the Enter hook after construction. The handler
    /// receives the current text so it never reads this entity re-entrantly.
    pub fn set_on_enter(
        &mut self,
        handler: impl Fn(String, &mut Window, &mut Context<TextInput>) + 'static,
    ) {
        self.on_enter = Some(Box::new(handler));
    }

    /// Persist typed edits immediately but wait for the final recognition
    /// before saving speech. This also keeps task changes free of duplicates.
    pub(crate) fn draft_text(&self) -> String {
        self.text()
    }

    pub(crate) fn dictation_edit_in_progress(&self) -> bool {
        self.marked_range.is_some() || self.vim_ime_baseline.is_some() || self.dictation_invalidated
    }

    pub(crate) fn dictation_edited(&self) -> bool {
        self.dictation_invalidated
    }

    fn invalidate_dictation(&mut self) {
        if self.provisional.take().is_some() {
            self.dictation_invalidated = true;
        }
    }

    pub(crate) fn discard_dictation(&mut self, cx: &mut Context<Self>) {
        self.dictation_invalidated = false;
        if self.provisional.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn begin_dictation(&mut self, cx: &mut Context<Self>) {
        self.dictation_invalidated = false;
        let lines = self
            .measure_cache
            .as_ref()
            .map_or(1, |c| c.5)
            .max(self.content.lines().count())
            .max(3)
            .min(self.max_lines);
        self.provisional = Some(ProvisionalInsert {
            anchor: self.content.len(),
            words: "".into(),
            lines,
        });
        cx.notify();
    }

    pub(crate) fn keep_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.provisional {
            let words = p.words.clone();
            self.update_dictation(&words, true, cx);
            self.dictation_invalidated = true;
            cx.notify();
        }
    }

    pub(crate) fn update_dictation(&mut self, words: &str, finished: bool, cx: &mut Context<Self>) {
        if self.dictation_invalidated {
            return;
        }
        let words = words.trim();
        if !finished {
            if self.provisional.is_none() {
                self.begin_dictation(cx);
            }
            if let Some(p) = &mut self.provisional
                && p.words.as_ref() != words
            {
                p.words = words.to_owned().into();
                self.keep_cursor_visible = true;
                cx.notify();
            }
            return;
        }
        self.discard_dictation(cx);
        if words.is_empty() {
            return;
        }
        // Finish any active preedit before inserting, including an empty
        // Vim preedit whose baseline still needs to be restored.
        if self.vim_ime_baseline.is_some() {
            let committed = self
                .marked_range
                .clone()
                .and_then(|range| self.content.get(range))
                .unwrap_or_default()
                .to_owned();
            self.commit_vim_ime(&committed, cx);
        }
        self.marked_range = None;
        let normal = matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual));
        self.prepare_for_typing(cx);
        let end = self.content.len();
        let suffix = self.speech_suffix(words);
        self.last_edit = None;
        self.replace_range_with_kind(end..end, &suffix, InsertEditKind::Text, cx);
        self.last_edit = None;
        if normal {
            self.execute_vim_command(VimCommand::Cancel, cx);
        }
    }

    fn speech_suffix(&self, words: &str) -> String {
        if self.content.is_empty()
            || self.content.ends_with(char::is_whitespace)
            || words.is_empty()
        {
            words.to_owned()
        } else {
            format!(" {words}")
        }
    }

    pub fn text(&self) -> String {
        self.content.to_string()
    }

    /// The content without a copy, for checks that only read it.
    pub fn text_ref(&self) -> &str {
        &self.content
    }

    /// Change a translated placeholder without replacing the draft or selection.
    /// An empty field shows the new one fading in (TOGGLE), so a task starting
    /// or ending a turn never makes the field blink.
    pub fn set_placeholder_key(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if self.placeholder_key == Some(key) {
            return;
        }
        if self.placeholder_key.is_some() && self.content.is_empty() {
            self.placeholder_changed = Some(super::motion::now());
        }
        self.placeholder_key = Some(key);
        cx.notify();
    }

    /// How far a changed placeholder has faded in, in `[0, 1]`.
    fn placeholder_shown(&self, reduced: bool) -> f32 {
        self.placeholder_changed.map_or(1., |changed| {
            super::motion::ease_out_cubic(super::motion::progress(
                changed,
                super::motion::TOGGLE,
                super::motion::now(),
                reduced,
            ))
        })
    }

    pub fn set_placeholder(&mut self, text: &str, cx: &mut Context<Self>) {
        self.placeholder_key = None;
        self.placeholder = SharedString::from(text.to_string());
        cx.notify();
    }

    /// Change the composer setting live without replacing its draft.
    pub fn set_vim_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.is_composer {
            return;
        }

        match (enabled, self.vim.take()) {
            (true, None) => {
                // Standard-mode edits are not tracked by the Vim engine. A
                // newly enabled session starts from the live ordinary caret
                // with empty registers and repeat state.
                self.vim = Some(VimState::at(&self.content, self.cursor_offset()));
                self.apply_vim_selection();
                self.last_edit = None;
                cx.notify();
            }
            (true, Some(vim)) => {
                self.vim = Some(vim);
            }
            (false, Some(mut vim)) => {
                // Commit an active Insert transaction and mirror its final
                // caret once before dropping the engine. From this point on,
                // ordinary editing has no modal lifecycle to run.
                let outcome = vim.handle_lifecycle(&self.content, LifecycleEvent::Disable);
                self.vim = Some(vim);
                self.apply_vim_outcome(outcome, cx);
                self.vim = None;
                self.vim_ime_baseline = None;
                cx.notify();
            }
            (false, None) => {}
        }
    }

    /// Existing Chat type-to-compose remains ordinary when only composer Vim
    /// is enabled: entering from another surface starts one Insert transaction
    /// before the first character is applied.
    pub fn prepare_for_typing(&mut self, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            if self.vim_mode() == Some(VimMode::Visual) {
                self.execute_vim_command(VimCommand::Cancel, cx);
            }
            self.execute_vim_command(VimCommand::EnterInsert(InsertEntry::BeforeCursor), cx);
        }
    }

    /// A task change is a hard modal boundary even though Maple currently
    /// keeps one visible composer draft. Registers, dot state, and history
    /// must not accidentally operate across task ownership.
    pub fn reset_vim_context(&mut self, cx: &mut Context<Self>) {
        if let Some(mut vim) = self.vim.take() {
            let outcome =
                vim.handle_lifecycle(&self.content, LifecycleEvent::ExternalDraftReplacement);
            self.vim = Some(vim);
            self.apply_vim_outcome(outcome, cx);
            let cursor_offset = self.cursor_offset();
            if let Some(vim) = &mut self.vim {
                vim.reset_after_external_text(&self.content, cursor_offset, false);
            }
            self.apply_vim_selection();
            self.forget_edits();
            cx.notify();
        }
    }

    /// Application `gi`: enter Insert at the last insertion boundary. Draft
    /// replacement paths reset the engine first, so the saved byte offset is
    /// always valid for the current text.
    pub fn focus_last_insertion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mut vim) = self.vim.take() else {
            return false;
        };
        if vim.mode() == VimMode::Disabled {
            self.vim = Some(vim);
            return false;
        }
        let outcome = vim.enter_at_last_insertion(&self.content);
        self.vim = Some(vim);
        self.apply_vim_outcome(outcome, cx);
        true
    }

    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.invalidate_dictation();
        let normalized;
        let text = if self.segmented_code {
            let Some(value) = code::normalize(text, 0) else {
                return;
            };
            normalized = value;
            normalized.as_str()
        } else {
            text
        };
        if self.vim.is_some() {
            self.finish_vim_lifecycle(LifecycleEvent::ExternalDraftReplacement, cx);
            self.forget_edits();
        } else {
            self.record_edit(false);
            self.last_edit = None;
        }
        self.content = SharedString::from(text.to_string());
        self.selected_range = self.content.len()..self.content.len();
        self.keep_cursor_visible = true;
        self.forget_text_positions(cx);
        if let Some(vim) = &mut self.vim {
            vim.reset_after_external_text(&self.content, self.content.len(), false);
        }
        self.apply_vim_selection();
        self.refresh_spelling();
        cx.notify();
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.invalidate_dictation();
        self.finish_vim_lifecycle(LifecycleEvent::SendOrClear, cx);
        self.forget_edits();
        self.content = "".into();
        // A send or a clear empties the field on the frame it happens; only
        // typing eases its height.
        self.growth = None;
        self.selected_range = 0..0;
        self.scroll_y = px(0.);
        self.forget_text_positions(cx);
        self.misspelled.clear();
        if let Some(vim) = &mut self.vim {
            vim.reset_after_external_text("", 0, true);
        }
        self.apply_vim_selection();
        cx.notify();
    }

    /// Drop every state that holds a byte range into the old content: an
    /// IME composition, a reversed selection, and the menus whose items
    /// point at a word.
    fn forget_text_positions(&mut self, cx: &mut Context<Self>) {
        self.vertical_goal_x = None;
        self.cursor_affinity = CursorAffinity::Upstream;
        self.marked_range = None;
        self.vim_ime_baseline = None;
        self.selection_reversed = false;
        self.spell_menu = None;
        self.popup.close(cx);
    }

    fn push_history_snapshot(&mut self, snapshot: HistorySnapshot) {
        if self.undo_stack.len() == UNDO_DEPTH {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(EditSnapshot {
            content: snapshot.text.into(),
            selected_range: snapshot.cursor..snapshot.cursor,
            selection_reversed: false,
            cursor_affinity: CursorAffinity::Upstream,
        });
        self.redo_stack.clear();
        self.last_edit = None;
    }

    fn apply_vim_history(&mut self, history: HistoryPlan, cx: &mut Context<Self>) {
        match history {
            HistoryPlan::None => {}
            HistoryPlan::Reset => self.forget_edits(),
            HistoryPlan::Commit { before, .. } => self.push_history_snapshot(before),
            HistoryPlan::Undo { count } => {
                for _ in 0..count {
                    let Some(previous) = self.undo_stack.pop_back() else {
                        break;
                    };
                    // Like Vim, redo puts the cursor back where the change
                    // began, not where it left the cursor.
                    let mut redone = self.snapshot();
                    let cursor = redo_cursor(
                        &previous.content,
                        previous.selected_range.start,
                        &self.content,
                    );
                    redone.selected_range = cursor..cursor;
                    redone.selection_reversed = false;
                    self.redo_stack.push(redone);
                    self.restore(previous, cx);
                    let cursor = self.cursor_offset();
                    if let Some(vim) = &mut self.vim {
                        vim.sync_after_history(&self.content, cursor);
                    }
                }
            }
            HistoryPlan::Redo { count } => {
                for _ in 0..count {
                    let Some(next) = self.redo_stack.pop() else {
                        break;
                    };
                    self.undo_stack.push_back(self.snapshot());
                    self.restore(next, cx);
                    let cursor = self.cursor_offset();
                    if let Some(vim) = &mut self.vim {
                        vim.sync_after_history(&self.content, cursor);
                    }
                }
            }
        }
    }

    fn apply_vim_selection(&mut self) {
        let Some(vim) = &self.vim else {
            return;
        };
        let selection = vim.selection(&self.content);
        self.selected_range = selection.range;
        self.selection_reversed = selection.reversed;
    }

    fn apply_vim_outcome(&mut self, outcome: VimOutcome, cx: &mut Context<Self>) {
        self.vertical_goal_x = None;
        self.cursor_affinity = CursorAffinity::Upstream;
        let text_changed = outcome.text_changed;
        if outcome.consumed {
            self.keep_cursor_visible = true;
        }
        self.apply_vim_history(outcome.history, cx);
        self.apply_vim_selection();
        self.last_edit = None;
        self.marked_range = None;
        self.vim_ime_baseline = None;
        if text_changed {
            self.refresh_spelling();
        }
        cx.notify();
    }

    fn finish_vim_lifecycle(&mut self, event: LifecycleEvent, cx: &mut Context<Self>) {
        let Some(mut vim) = self.vim.take() else {
            return;
        };
        let outcome = vim.handle_lifecycle(&self.content, event);
        self.vim = Some(vim);
        self.apply_vim_outcome(outcome, cx);
    }

    fn execute_vim_command_with_signal(
        &mut self,
        command: VimCommand,
        cx: &mut Context<Self>,
    ) -> (bool, VimSignal) {
        if self.marked_range.is_some() && command == VimCommand::Cancel {
            if let Some(baseline) = self.vim_ime_baseline.take() {
                let cursor = baseline.range.start;
                self.restore_vim_composition(baseline);
                self.selected_range = cursor..cursor;
                self.refresh_spelling();
            }
            self.marked_range = None;
            cx.notify();
            return (true, VimSignal::None);
        }
        let Some(mut vim) = self.vim.take() else {
            return (false, VimSignal::None);
        };
        let before = self.content.to_string();
        let mut text = before.clone();
        let outcome = vim.handle_command(&mut text, command);
        let consumed = outcome.consumed;
        let signal = outcome.signal;
        self.vim = Some(vim);
        if text != before {
            self.invalidate_dictation();
            self.content = text.into();
        }
        self.apply_vim_outcome(outcome, cx);
        (consumed, signal)
    }

    fn execute_vim_command(&mut self, command: VimCommand, cx: &mut Context<Self>) -> bool {
        self.execute_vim_command_with_signal(command, cx).0
    }

    fn invoke_vim_leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handler) = self.on_vim_leave.take() {
            handler(window, cx);
            self.on_vim_leave = Some(handler);
        }
    }

    fn dispatch_vim_action(&mut self, command: VimCommand, cx: &mut Context<Self>) {
        if self.execute_vim_command(command, cx) {
            cx.stop_propagation();
        }
    }

    fn replace_range_with_kind(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        vim_kind: InsertEditKind,
        cx: &mut Context<Self>,
    ) {
        if self
            .vim_mode()
            .is_some_and(|mode| mode != VimMode::Disabled)
        {
            if self.vim_mode() != Some(VimMode::Insert) {
                return;
            }
            let Some(mut vim) = self.vim.take() else {
                return;
            };
            let before = self.content.to_string();
            let mut text = before.clone();
            let cursor_after = range.start.saturating_add(new_text.len());
            let outcome =
                vim.insert_edit(&mut text, range.clone(), new_text, cursor_after, vim_kind);
            self.vim = Some(vim);
            if text != before {
                self.install_edit(text, &range, new_text.len());
            }
            self.apply_vim_outcome(outcome, cx);
            return;
        }

        self.replace_range_standard(range, new_text, cx);
    }

    #[cfg(test)]
    fn replace_range(&mut self, range: Range<usize>, new_text: &str, cx: &mut Context<Self>) {
        let kind = if range.is_empty() {
            InsertEditKind::Text
        } else {
            InsertEditKind::SelectionReplacement
        };
        self.replace_range_with_kind(range, new_text, kind, cx);
    }

    // Standard typing, Vim and marked text all share the same ownership
    // rules. Only edits that touch the dictated span invalidate it.
    fn splice_text(&mut self, range: &Range<usize>, new_text: &str) {
        let mut text = self.content.to_string();
        text.replace_range(range.clone(), new_text);
        self.install_edit(text, range, new_text.len());
    }

    fn install_edit(&mut self, text: String, range: &Range<usize>, inserted: usize) {
        if let Some(p) = &mut self.provisional {
            if range.end < p.anchor {
                p.anchor = p.anchor - range.len() + inserted;
            } else {
                self.invalidate_dictation();
            }
        }
        self.content = text.into();
    }

    fn restore_vim_composition(&mut self, baseline: ImeBaseline) -> Range<usize> {
        let range = self
            .marked_range
            .take()
            .unwrap_or(baseline.range.start..baseline.range.start);
        self.install_edit(baseline.content, &range, baseline.range.len());
        baseline.range
    }

    /// The ordinary editor core: swap `range` for `new_text`, record the
    /// undo step, and refresh what old byte ranges pointed at.
    fn replace_range_standard(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        cx: &mut Context<Self>,
    ) {
        let normalized;
        let new_text = if self.segmented_code {
            let Some(value) = code::normalize(new_text, self.content.len() - range.len()) else {
                return;
            };
            normalized = value;
            normalized.as_str()
        } else {
            new_text
        };
        // An IME composition was already recorded when it started; a
        // single typed or deleted character continues the run the last
        // one started; anything else is its own undo step.
        let composing = self.marked_range.is_some();
        let kind = if composing {
            None
        } else if new_text.is_empty() && !range.is_empty() {
            Some(EditKind::Delete)
        } else if range.is_empty() && new_text.chars().count() == 1 && new_text != "\n" {
            Some(EditKind::Insert)
        } else {
            None
        };
        if !composing {
            let continues = match (kind, self.last_edit) {
                (Some(EditKind::Insert), Some(last)) => {
                    last.kind == EditKind::Insert && last.offset == range.start
                }
                (Some(EditKind::Delete), Some(last)) => {
                    last.kind == EditKind::Delete
                        && (last.offset == range.start || last.offset == range.end)
                }
                _ => false,
            };
            self.record_edit(continues);
        }

        self.cursor_affinity = CursorAffinity::Upstream;
        self.vertical_goal_x = None;
        self.splice_text(&range, new_text);
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.last_edit = kind.map(|kind| EditAnchor {
            kind,
            offset: self.selected_range.start,
        });
        self.marked_range.take();
        // Menu items hold ranges into the old text.
        self.spell_menu = None;
        self.popup.close(cx);
        self.keep_cursor_visible = true;
        self.refresh_spelling();
        cx.notify();
    }

    fn snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            content: self.content.clone(),
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
            cursor_affinity: self.cursor_affinity,
        }
    }

    /// Keep the text as it is now, so undo can come back to it. A step
    /// that continues the run the last edit started is folded into it;
    /// every recorded step drops the redo history.
    fn record_edit(&mut self, continues_run: bool) {
        if !continues_run {
            if self.undo_stack.len() == UNDO_DEPTH {
                self.undo_stack.pop_front();
            }
            self.undo_stack.push_back(self.snapshot());
        }
        self.redo_stack.clear();
    }

    /// Forget the edit history. For content that is replaced wholesale
    /// and must not come back, such as a sent composer message.
    fn forget_edits(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_edit = None;
    }

    fn restore(&mut self, snapshot: EditSnapshot, cx: &mut Context<Self>) {
        self.invalidate_dictation();
        self.content = snapshot.content;
        self.forget_text_positions(cx);
        self.selected_range = snapshot.selected_range;
        self.selection_reversed = snapshot.selection_reversed;
        self.cursor_affinity = snapshot.cursor_affinity;
        self.last_edit = None;
        self.keep_cursor_visible = true;
        self.refresh_spelling();
        cx.notify();
    }

    fn undo_last(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = self.undo_stack.pop_back() else {
            return;
        };
        self.redo_stack.push(self.snapshot());
        self.restore(previous, cx);
    }

    fn redo_last(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self.redo_stack.pop() else {
            return;
        };
        self.undo_stack.push_back(self.snapshot());
        self.restore(next, cx);
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if self
            .vim_mode()
            .is_some_and(|mode| mode != VimMode::Disabled)
        {
            self.execute_vim_command(VimCommand::Undo, cx);
        } else {
            self.undo_last(cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if self
            .vim_mode()
            .is_some_and(|mode| mode != VimMode::Disabled)
        {
            self.execute_vim_command(VimCommand::Redo, cx);
        } else {
            self.redo_last(cx);
        }
    }

    /// Shift+Enter inserts a newline. The chat composer continues a Markdown
    /// list on that newline; every other field keeps a plain line break.
    fn insert_shifted_newline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composer
            && let Some(edit) = list_continuation::edit(
                &self.content,
                self.selected_range.start,
                self.selected_range.end,
            )
        {
            let kind = if edit.range.is_empty() {
                InsertEditKind::Text
            } else {
                InsertEditKind::SelectionReplacement
            };
            if self
                .vim_mode()
                .is_some_and(|mode| mode != VimMode::Disabled)
            {
                let before = self.content.to_string();
                self.replace_range_with_kind(edit.range, &edit.replacement, kind, cx);
                if self.content.as_ref() != before {
                    return;
                }
            } else {
                // An empty-item exit deletes the marker. That must stay its
                // own undo step instead of folding into earlier backspaces.
                self.last_edit = None;
                self.replace_range_standard(edit.range, &edit.replacement, cx);
                return;
            }
        }
        self.replace_text_in_range(None, "\n", window, cx);
    }

    fn enter_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Hand the handler the current text so it never has to read this
        // entity while it is being updated.
        let text = self.text();
        if let Some(on_enter) = self.on_enter.take() {
            on_enter(text, window, cx);
            self.on_enter = Some(on_enter);
        }
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Left), cx);
            return;
        }
        if self.vim.is_none() && self.marked_range.is_some() {
            self.replace_text_in_range(None, "", window, cx);
            return;
        }
        let range = if self.selected_range.is_empty() {
            self.previous_boundary(self.cursor_offset())..self.cursor_offset()
        } else {
            self.selected_range.clone()
        };
        let _ = window;
        self.replace_range_with_kind(range, "", InsertEditKind::Backspace, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::DeleteChars, cx);
            return;
        }
        if self.vim.is_none() && self.marked_range.is_some() {
            self.replace_text_in_range(None, "", window, cx);
            return;
        }
        let range = if self.selected_range.is_empty() {
            self.cursor_offset()..self.next_boundary(self.cursor_offset())
        } else {
            self.selected_range.clone()
        };
        let _ = window;
        self.replace_range_with_kind(range, "", InsertEditKind::Delete, cx)
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Left), cx);
            return;
        }
        if self.selected_range.is_empty() {
            let offset = self.previous_boundary(self.cursor_offset());
            self.move_to(offset, cx);
            self.sync_insert_cursor(offset, cx);
        } else {
            let offset = self.selected_range.start;
            self.move_to(offset, cx);
            self.sync_insert_cursor(offset, cx);
        }
        self.cursor_affinity = CursorAffinity::Downstream;
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Right), cx);
            return;
        }
        if self.selected_range.is_empty() {
            let offset = self.next_boundary(self.selected_range.end);
            self.move_to(offset, cx);
            self.sync_insert_cursor(offset, cx);
        } else {
            let offset = self.selected_range.end;
            self.move_to(offset, cx);
            self.sync_insert_cursor(offset, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Left), cx);
            return;
        }
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
        self.sync_insert_cursor(self.cursor_offset(), cx);
        self.cursor_affinity = CursorAffinity::Downstream;
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Right), cx);
            return;
        }
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
        self.sync_insert_cursor(self.cursor_offset(), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.select_all_text(cx);
    }

    /// Whether the field's own right-click menu is open. Focus and presses
    /// in that menu still belong to the field.
    pub fn menu_open(&self) -> bool {
        self.popup.open_key().is_some()
    }

    /// Select the whole text, as a rename field opens with the old name
    /// ready to replace.
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx)
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::LineStart), cx);
        } else {
            let offset = self.line_target(false, window);
            self.move_to_offset(offset, cx);
            self.cursor_affinity = CursorAffinity::Downstream;
        }
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::LineEnd), cx);
        } else {
            let offset = self.line_target(true, window);
            self.move_to_offset(offset, cx);
        }
    }

    fn select_line_start(
        &mut self,
        _: &SelectLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_line_edge(false, window, cx);
    }

    fn select_line_end(&mut self, _: &SelectLineEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.select_line_edge(true, window, cx);
    }

    fn delete_to_line_start(
        &mut self,
        _: &DeleteToLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_to_line_edge(false, InsertEditKind::Backspace, window, cx);
    }

    fn delete_to_line_end(
        &mut self,
        _: &DeleteToLineEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_to_line_edge(true, InsertEditKind::Delete, window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_by_word(false, cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_by_word(true, cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_by_word(false, cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_by_word(true, cx);
    }

    fn delete_word_backward(
        &mut self,
        _: &DeleteWordBackward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_word(false, window, cx);
    }

    fn delete_word_forward(
        &mut self,
        _: &DeleteWordForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_word(true, window, cx);
    }

    /// Normal and Visual keep Vim's own motions. These shortcuts are for
    /// Vim off and Insert, which is where text is typed.
    fn standard_editing(&self) -> bool {
        !matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual))
    }

    fn move_to_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.move_to(offset, cx);
        self.sync_insert_cursor(offset, cx);
    }

    fn move_by_word(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        let offset = self.word_target(forward);
        self.move_to_offset(offset, cx);
        if !forward {
            self.cursor_affinity = CursorAffinity::Downstream;
        }
    }

    fn select_by_word(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        let offset = self.word_target(forward);
        self.select_to(offset, cx);
        self.sync_insert_cursor(self.cursor_offset(), cx);
        if !forward {
            self.cursor_affinity = CursorAffinity::Downstream;
        }
    }

    fn select_line_edge(&mut self, end: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        let offset = self.line_target(end, window);
        if cfg!(target_os = "macos") {
            self.extend_to_edge(offset, end, cx);
        } else {
            self.select_to(offset, cx);
            self.sync_insert_cursor(self.cursor_offset(), cx);
        }
        self.cursor_affinity = if end {
            CursorAffinity::Upstream
        } else {
            CursorAffinity::Downstream
        };
    }

    fn delete_word(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        if self.consume_marked_text(window, cx) {
            return;
        }
        let range = if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            let target = self.word_target(forward);
            if forward {
                cursor..target
            } else {
                target..cursor
            }
        } else {
            self.selected_range.clone()
        };
        if range.is_empty() {
            return;
        }
        let kind = if forward {
            InsertEditKind::Delete
        } else {
            InsertEditKind::Backspace
        };
        self.replace_range_with_kind(range, "", kind, cx);
    }

    fn delete_to_line_edge(
        &mut self,
        end: bool,
        kind: InsertEditKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.standard_editing() {
            return;
        }
        if self.consume_marked_text(window, cx) {
            return;
        }
        let range = if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            let mut target = self.line_target(end, window);
            if cfg!(target_os = "macos")
                && end
                && target == cursor
                && self.content[cursor..].starts_with('\n')
            {
                target += 1;
            }
            if target < cursor {
                target..cursor
            } else {
                cursor..target
            }
        } else {
            self.selected_range.clone()
        };
        if range.is_empty() {
            return;
        }
        self.replace_range_with_kind(range, "", kind, cx);
    }

    /// macOS line commands follow the rows the user sees. Paragraph commands
    /// and Vim motions continue to use explicit newline boundaries.
    fn line_target(&mut self, end: bool, window: &mut Window) -> usize {
        let (cursor, affinity) = if cfg!(target_os = "macos") && !self.selected_range.is_empty() {
            if end {
                (self.selected_range.end, CursorAffinity::Upstream)
            } else {
                (self.selected_range.start, CursorAffinity::Downstream)
            }
        } else {
            (self.cursor_offset(), self.cursor_affinity)
        };
        if cfg!(target_os = "macos") && self.multiline {
            self.ensure_navigation_layout(window);
            if let Some(layout) = self
                .last_layout
                .as_ref()
                .filter(|l| self.layout_is_current(l))
                && let Some(range) =
                    layout.visual_line_range(self.to_display_offset(cursor), affinity)
            {
                return self.content_offset_for_display(if end { range.end } else { range.start });
            }
        }
        if end {
            bounds::line_end(&self.content, cursor)
        } else {
            bounds::line_start(&self.content, cursor)
        }
    }

    /// Multiple key events can arrive before prepaint. Re-shape only when an
    /// edit made the last layout stale, using the field's actual font and width.
    fn ensure_navigation_layout(&mut self, window: &mut Window) {
        if self
            .last_layout
            .as_ref()
            .is_some_and(|l| self.layout_is_current(l))
        {
            return;
        }
        let Some(cache) = &self.shape_cache else {
            return;
        };
        let Some(base_run) = cache.runs.first() else {
            return;
        };
        let text = self.display_text();
        let run = TextRun {
            len: text.len(),
            ..base_run.clone()
        };
        if let Ok(lines) = window.text_system().shape_text(
            text.clone(),
            cache.font_size,
            &[run],
            cache.wrap_width,
            None,
        ) {
            self.last_layout = Some(TextLayout {
                lines: Arc::new(lines.into_vec()),
                line_height: self
                    .last_layout
                    .as_ref()
                    .map_or(window.line_height(), |l| l.line_height),
                text,
            });
        }
    }

    fn paragraph_start(&mut self, _: &ParagraphStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_paragraph(false, false, cx);
    }

    fn paragraph_end(&mut self, _: &ParagraphEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_paragraph(true, false, cx);
    }

    fn select_paragraph_start(
        &mut self,
        _: &SelectParagraphStart,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_paragraph(false, true, cx);
    }

    fn select_paragraph_end(
        &mut self,
        _: &SelectParagraphEnd,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_paragraph(true, true, cx);
    }

    fn move_paragraph(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        let cursor = self.cursor_offset();
        let mut offset = if !select && !self.selected_range.is_empty() {
            if forward {
                bounds::line_end(&self.content, self.selected_range.end)
            } else {
                bounds::line_start(&self.content, self.selected_range.start)
            }
        } else if forward && select {
            (bounds::line_end(&self.content, cursor) + 1).min(self.content.len())
        } else if forward {
            bounds::line_end(&self.content, self.next_boundary(cursor))
        } else {
            bounds::line_start(&self.content, self.previous_boundary(cursor))
        };
        if select && !self.selected_range.is_empty() {
            // Native paragraph selection stops at its anchor when reversing.
            if forward && self.selection_reversed {
                offset = offset.min(self.selected_range.end);
            } else if !forward && !self.selection_reversed {
                offset = offset.max(self.selected_range.start);
            }
        }
        self.move_standard(offset, select, cx);
        if select || !forward {
            self.cursor_affinity = CursorAffinity::Downstream;
        }
    }

    fn document_start(&mut self, _: &DocumentStart, _: &mut Window, cx: &mut Context<Self>) {
        self.move_standard(0, false, cx);
    }

    fn document_end(&mut self, _: &DocumentEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.move_standard(self.content.len(), false, cx);
    }

    fn select_document_start(
        &mut self,
        _: &SelectDocumentStart,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_to_edge(0, false, cx);
    }

    fn select_document_end(
        &mut self,
        _: &SelectDocumentEnd,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_to_edge(self.content.len(), true, cx);
    }

    /// Native line/document selection extends the corresponding end of the
    /// entire selection, unlike paragraph selection's anchored active head.
    fn extend_to_edge(&mut self, offset: usize, end: bool, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        self.selection_reversed = !end;
        self.move_standard(offset, true, cx);
    }

    fn move_standard(&mut self, offset: usize, select: bool, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        if select {
            self.select_to(offset, cx);
            let selection = self.selected_range.clone();
            let reversed = self.selection_reversed;
            self.sync_insert_cursor(self.cursor_offset(), cx);
            // These Shift commands retain a selection in Vim Insert mode.
            self.selected_range = selection;
            self.selection_reversed = reversed;
        } else {
            self.move_to_offset(offset, cx);
        }
        cx.stop_propagation();
    }

    fn word_target(&self, forward: bool) -> usize {
        let cursor = self.cursor_offset();
        if forward {
            bounds::word_right(&self.content, cursor, bounds::host_word_stop())
        } else {
            bounds::word_left(&self.content, cursor)
        }
    }

    /// An in-progress IME composition owns the next delete. Returns true
    /// when that composition was cleared.
    fn consume_marked_text(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.vim.is_none() && self.marked_range.is_some() {
            self.replace_text_in_range(None, "", window, cx);
            true
        } else {
            false
        }
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Up), cx);
            return;
        }
        self.ensure_navigation_layout(window);
        match self.vertical_neighbor(-1, None) {
            Some((offset, affinity)) => {
                self.move_to(offset, cx);
                self.sync_insert_cursor(offset, cx);
                self.cursor_affinity = affinity;
            }
            None => {
                self.move_to(0, cx);
                self.sync_insert_cursor(0, cx);
            }
        }
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.vim_mode(), Some(VimMode::Normal | VimMode::Visual)) {
            self.execute_vim_command(VimCommand::Motion(Motion::Down), cx);
            return;
        }
        self.ensure_navigation_layout(window);
        match self.vertical_neighbor(1, None) {
            Some((offset, affinity)) => {
                self.move_to(offset, cx);
                self.sync_insert_cursor(offset, cx);
                self.cursor_affinity = affinity;
            }
            None => {
                let offset = self.content.len();
                self.move_to(offset, cx);
                self.sync_insert_cursor(offset, cx);
            }
        }
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.select_vertical(-1, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.select_vertical(1, window, cx);
    }

    fn select_vertical(&mut self, direction: i32, window: &mut Window, cx: &mut Context<Self>) {
        if !self.standard_editing() {
            return;
        }
        self.ensure_navigation_layout(window);
        let goal_x = self.vertical_goal_x.or_else(|| {
            self.last_layout
                .as_ref()?
                .position_for_index_with_affinity(
                    self.to_display_offset(self.cursor_offset()),
                    self.cursor_affinity,
                )
                .map(|position| position.x)
        });
        let neighbor = self.vertical_neighbor(direction, goal_x);
        let (offset, affinity) = neighbor.unwrap_or_else(|| {
            if direction < 0 {
                (0, CursorAffinity::Downstream)
            } else {
                (self.content.len(), CursorAffinity::Upstream)
            }
        });
        self.move_standard(offset, true, cx);
        self.cursor_affinity = affinity;
        // Reaching a document boundary starts a new horizontal goal, unlike
        // temporarily clamping to the end of a shorter intervening row.
        self.vertical_goal_x = neighbor.and(goal_x);
    }

    fn sync_insert_cursor(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.vim_mode() != Some(VimMode::Insert) {
            return;
        }
        let Some(mut vim) = self.vim.take() else {
            return;
        };
        let outcome = vim.move_insert_cursor(&self.content, offset);
        self.vim = Some(vim);
        self.apply_vim_outcome(outcome, cx);
    }

    /// Whether the engine waits for a character after `f`, `t`, `r`, `i` or
    /// `a`. The field then reports `editor_vim_mode = waiting`, which turns
    /// the Normal and Visual bindings off so the key arrives as text.
    fn vim_awaiting_literal(&self) -> bool {
        self.vim.as_ref().is_some_and(VimState::awaiting_literal)
    }

    fn key_context(&self) -> &'static str {
        let waiting = self.vim_awaiting_literal();
        match (self.application_vim, self.is_composer, self.vim_mode()) {
            (true, true, Some(VimMode::Normal | VimMode::Visual)) if waiting => {
                "TextInput ApplicationVim input_role = composer editor_vim_mode = waiting"
            }
            (false, true, Some(VimMode::Normal | VimMode::Visual)) if waiting => {
                "TextInput input_role = composer editor_vim_mode = waiting"
            }
            (true, true, Some(VimMode::Normal)) => {
                "TextInput ApplicationVim input_role = composer editor_vim_mode = normal"
            }
            (true, true, Some(VimMode::Insert)) => {
                "TextInput ApplicationVim input_role = composer editor_vim_mode = insert"
            }
            (true, true, Some(VimMode::Visual)) => {
                "TextInput ApplicationVim input_role = composer editor_vim_mode = visual"
            }
            (true, true, Some(VimMode::Disabled) | None) => {
                "TextInput ApplicationVim input_role = composer editor_vim_mode = disabled"
            }
            (true, false, _) => {
                "TextInput ApplicationVim input_role = other editor_vim_mode = disabled"
            }
            (false, true, Some(VimMode::Normal)) => {
                "TextInput input_role = composer editor_vim_mode = normal"
            }
            (false, true, Some(VimMode::Insert)) => {
                "TextInput input_role = composer editor_vim_mode = insert"
            }
            (false, true, Some(VimMode::Visual)) => {
                "TextInput input_role = composer editor_vim_mode = visual"
            }
            (false, true, Some(VimMode::Disabled) | None) => {
                "TextInput input_role = composer editor_vim_mode = disabled"
            }
            (false, false, _) => "TextInput input_role = other editor_vim_mode = disabled",
        }
    }

    fn vim_motion(&mut self, action: &VimMotion, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Motion(action.motion), cx);
    }

    fn vim_begin_operator(
        &mut self,
        action: &VimBeginOperator,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_vim_action(VimCommand::BeginOperator(action.operator), cx);
    }

    fn vim_count_digit(&mut self, action: &VimCountDigit, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::CountDigit(action.digit), cx);
    }

    fn vim_contextual(&mut self, action: &VimContextual, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Contextual(action.token), cx);
    }

    fn vim_enter_insert(
        &mut self,
        action: &VimEnterInsert,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_vim_action(VimCommand::EnterInsert(action.placement), cx);
    }

    fn vim_open_line(&mut self, action: &VimOpenLine, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::OpenLine(action.placement), cx);
    }

    fn vim_toggle_visual(&mut self, _: &VimToggleVisual, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::ToggleVisual, cx);
    }

    fn vim_toggle_visual_line(
        &mut self,
        _: &VimToggleVisualLine,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_vim_action(VimCommand::ToggleVisualLine, cx);
    }

    fn vim_swap_visual_ends(
        &mut self,
        _: &VimSwapVisualEnds,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dispatch_vim_action(VimCommand::SwapVisualEnds, cx);
    }

    fn vim_begin_find(&mut self, action: &VimBeginFind, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::BeginFind(action.kind), cx);
    }

    fn vim_begin_replace(&mut self, _: &VimBeginReplace, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::BeginReplace, cx);
    }

    fn vim_shortcut(&mut self, action: &VimShortcut, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Shortcut(action.shortcut), cx);
    }

    fn vim_change_case(&mut self, action: &VimChangeCase, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::ChangeCase(action.change), cx);
    }

    fn vim_join_lines(&mut self, _: &VimJoinLines, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::JoinLines, cx);
    }

    fn vim_insert_delete_word(
        &mut self,
        _: &VimInsertDeleteWord,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_back_in_insert(vim::insert_word_start, cx);
    }

    fn vim_insert_delete_line(
        &mut self,
        _: &VimInsertDeleteLine,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_back_in_insert(vim::insert_line_start, cx);
    }

    /// Insert-mode `Ctrl-W` and `Ctrl-U`: delete back to where Vim stops,
    /// or the selection when there is one, as one recorded backspace.
    fn delete_back_in_insert(&mut self, stop: fn(&str, usize) -> usize, cx: &mut Context<Self>) {
        if self.vim_mode() != Some(VimMode::Insert) || self.marked_range.is_some() {
            return;
        }
        let range = if self.selected_range.is_empty() {
            let cursor = self.cursor_offset();
            stop(&self.content, cursor)..cursor
        } else {
            self.selected_range.clone()
        };
        if !range.is_empty() {
            self.replace_range_with_kind(range, "", InsertEditKind::Backspace, cx);
        }
    }

    fn vim_delete_chars(&mut self, _: &VimDeleteChars, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::DeleteChars, cx);
    }

    fn vim_paste(&mut self, action: &VimPaste, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Paste(action.placement), cx);
    }

    fn vim_undo(&mut self, _: &VimUndo, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Undo, cx);
    }

    fn vim_redo(&mut self, _: &VimRedo, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Redo, cx);
    }

    fn vim_repeat(&mut self, _: &VimRepeat, _: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_vim_action(VimCommand::Repeat, cx);
    }

    fn vim_cancel(&mut self, _: &VimCancel, window: &mut Window, cx: &mut Context<Self>) {
        let (consumed, signal) = self.execute_vim_command_with_signal(VimCommand::Cancel, cx);
        if signal == VimSignal::LeaveComposer {
            self.invoke_vim_leave(window, cx);
        }
        if consumed {
            cx.stop_propagation();
        }
    }

    fn application_escape(
        &mut self,
        _: &application_vim::Escape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handler) = self.on_application_escape.take() else {
            return;
        };
        handler(window, cx);
        self.on_application_escape = Some(handler);
        cx.stop_propagation();
    }

    /// Offset on the row above (-1) or below (+1) the cursor, keeping the
    /// horizontal position. None when there is no such row.
    fn vertical_neighbor(
        &self,
        direction: i32,
        goal_x: Option<Pixels>,
    ) -> Option<(usize, CursorAffinity)> {
        let layout = self.last_layout.as_ref()?;
        if !self.layout_is_current(layout) {
            return None;
        }
        let cursor = self.to_display_offset(self.cursor_offset());
        let position = layout.position_for_index_with_affinity(cursor, self.cursor_affinity)?;
        let target_y =
            position.y + layout.line_height * (direction as f32) + layout.line_height / 2.;
        if target_y < px(0.) || target_y > layout.height() {
            return None;
        }
        let target = point(goal_x.unwrap_or(position.x), target_y);
        let display = layout.closest_index_for_position(target);
        let affinity = layout.affinity_for_position(display, target);
        Some((self.content_offset_for_display(display), affinity))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup.close(cx);
        if self.provisional.is_some()
            && let (Some(bounds), Some(layout)) = (&self.last_bounds, &self.last_layout)
            && self.layout_is_current(layout)
            && layout.closest_index_for_position(event.position - bounds.origin)
                > self.content.len()
        {
            self.keep_preview(cx);
        }
        let index = self.index_for_mouse_position(event.position);
        let affinity = self.affinity_for_mouse_position(index, event.position);
        if self
            .vim_mode()
            .is_some_and(|mode| mode != VimMode::Disabled)
        {
            self.is_selecting = false;
            self.finish_vim_lifecycle(LifecycleEvent::MouseCaretMove { offset: index }, cx);
            if self.standard_editing() {
                self.cursor_affinity = affinity;
            }
            return;
        }
        match event.click_count {
            // A drag only follows a single click; jitter after a double
            // click must not collapse the word selection.
            2 => {
                self.is_selecting = false;
                self.select_word_at(index, cx);
            }
            count if count >= 3 => {
                self.is_selecting = false;
                self.move_to(0, cx);
                self.select_to(self.content.len(), cx);
            }
            _ => {
                self.is_selecting = true;
                if event.modifiers.shift {
                    self.select_to(index, cx);
                } else {
                    self.move_to(index, cx)
                }
                self.cursor_affinity = affinity;
            }
        }
    }

    /// Select the word (or run of spaces) that contains byte `index`.
    fn select_word_at(&mut self, index: usize, cx: &mut Context<Self>) {
        let index = index.min(self.content.len());
        let range = self
            .content
            .split_word_bound_indices()
            .map(|(start, word)| start..start + word.len())
            .find(|range| index < range.end)
            .or_else(|| {
                self.content
                    .split_word_bound_indices()
                    .next_back()
                    .map(|(start, word)| start..start + word.len())
            })
            .unwrap_or(0..0);
        self.move_to(range.start, cx);
        self.select_to(range.end, cx);
    }

    fn on_right_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;
        self.finish_vim_lifecycle(LifecycleEvent::PopupTakeover, cx);
        window.focus(&self.focus_handle, cx);
        let index = self.index_for_mouse_position(event.position);
        self.refresh_spelling();
        self.spell_menu = self
            .misspelled
            .iter()
            .find(|range| range.start <= index && index <= range.end)
            .cloned()
            .map(|range| {
                let suggestions = spell::suggestions(&self.content[range.clone()], 4);
                (range, suggestions)
            });
        self.popup.open(event.position, cx);
    }

    /// Right-click menu: spelling fixes for the word under the pointer,
    /// then cut, copy, paste, select all.
    fn render_context_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let position = *self.popup.open_key()?;
        let has_selection = !self.selected_range.is_empty();
        let mut menu = Menu::new("text-input-menu", px(240.))
            .label(super::i18n::tr("native-edit"))
            .application_vim(self.application_vim);
        if let Some((range, suggestions)) = &self.spell_menu {
            for (i, suggestion) in suggestions.iter().enumerate() {
                let range = range.clone();
                let replacement = suggestion.clone();
                menu = menu.item(MenuItem::new(
                    ElementId::NamedInteger("text-input-suggest".into(), i as u64),
                    suggestion.clone(),
                    move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        this.spell_menu = None;
                        this.apply_suggestion(range.clone(), &replacement, cx);
                    },
                ));
            }
            let range = range.clone();
            menu = menu
                .item(MenuItem::new(
                    "text-input-add-word",
                    super::i18n::tr("native-add-dictionary"),
                    move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        this.spell_menu = None;
                        if let Some(word) = this.content.get(range.clone()) {
                            spell::add_word(word);
                        }
                        this.refresh_spelling();
                        cx.notify();
                    },
                ))
                .separator();
        }
        let edit = |id: &'static str,
                    label: SharedString,
                    enabled: bool,
                    action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            MenuItem::new(
                id,
                label,
                move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.spell_menu = None;
                    action(this, window, cx);
                    cx.notify();
                },
            )
            .enabled(enabled)
        };
        let menu = menu
            .item(edit(
                "text-input-cut",
                super::i18n::tr("native-cut"),
                has_selection,
                |this, window, cx| this.cut(&Cut, window, cx),
            ))
            .item(edit(
                "text-input-copy",
                super::i18n::tr("native-copy"),
                has_selection,
                |this, window, cx| this.copy(&Copy, window, cx),
            ))
            .item(edit(
                "text-input-paste",
                super::i18n::tr("native-paste"),
                true,
                |this, window, cx| this.paste(&Paste, window, cx),
            ))
            .item(edit(
                "text-input-select-all",
                super::i18n::tr("native-select-all"),
                !self.content.is_empty(),
                |this, window, cx| this.select_all(&SelectAll, window, cx),
            ));
        Some(self.popup.render(menu, Placement::At(position), window, cx))
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            let index = self.index_for_mouse_position(event.position);
            let affinity = self.affinity_for_mouse_position(index, event.position);
            self.select_to(index, cx);
            self.cursor_affinity = affinity;
        }
    }

    /// Wheel-scroll a multi-line input whose text is taller than its box.
    /// The event is consumed only when there is something to scroll, so a
    /// wheel over a short input still reaches the surface behind it.
    fn on_scroll_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(layout), Some(bounds)) = (self.last_layout.as_ref(), self.last_bounds.as_ref())
        else {
            return;
        };
        let max_scroll = layout.height() - bounds.size.height;
        if max_scroll <= px(0.) {
            return;
        }
        cx.stop_propagation();
        let delta = event.delta.pixel_delta(layout.line_height).y;
        let next = (self.scroll_y - delta).min(max_scroll).max(px(0.));
        if next != self.scroll_y {
            self.scroll_y = next;
            cx.notify();
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] window: &mut Window,
        _: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if let Some(on_paste_image) = self.on_paste_image.take() {
            let image = item.entries().iter().find_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image.clone()),
                // File-list entries are not pastable text or pixels.
                _ => None,
            });
            if let Some(image) = image {
                on_paste_image(image, window, cx);
                self.on_paste_image = Some(on_paste_image);
                return;
            }
            self.on_paste_image = Some(on_paste_image);
        }
        if let Some(text) = item.text() {
            let text = if self.multiline {
                text.replace("\r\n", "\n")
            } else {
                text.replace('\n', " ")
            };
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.vertical_goal_x = None;
        self.cursor_affinity = CursorAffinity::Upstream;
        let offset = snap_to_char_boundary(&self.content, offset);
        self.selected_range = offset..offset;
        self.keep_cursor_visible = true;
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    /// Byte offset into the shaped display string for a content byte offset.
    fn to_display_offset(&self, offset: usize) -> usize {
        if self.mask {
            self.content[..offset.min(self.content.len())]
                .chars()
                .count()
        } else {
            offset
        }
    }

    /// Content byte offset for a display-string byte offset (mask aware).
    fn content_offset_for_display(&self, display: usize) -> usize {
        if self.mask {
            let chars = self.content.char_indices().collect::<Vec<_>>();
            chars
                .get(display)
                .map(|(i, _)| *i)
                .unwrap_or(self.content.len())
        } else {
            display.min(self.content.len())
        }
    }

    fn display_text(&self) -> SharedString {
        if self.mask {
            "*".repeat(self.content.chars().count()).into()
        } else if let Some(p) = &self.provisional
            && !p.words.is_empty()
        {
            format!("{}{}", self.content, self.speech_suffix(&p.words)).into()
        } else {
            self.content.clone()
        }
    }

    fn affinity_for_mouse_position(
        &self,
        index: usize,
        position: gpui::Point<Pixels>,
    ) -> CursorAffinity {
        if let (Some(layout), Some(bounds)) = (&self.last_layout, &self.last_bounds)
            && self.layout_is_current(layout)
        {
            return layout.affinity_for_position(
                self.to_display_offset(index),
                point(position.x - bounds.left(), position.y - bounds.top()),
            );
        }
        CursorAffinity::Upstream
    }

    fn index_for_mouse_position(&self, position: gpui::Point<Pixels>) -> usize {
        if self.segmented_code {
            return self.last_bounds.map_or(0, |bounds| {
                code::index_at(position.x - bounds.left(), self.content.len())
            });
        }
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(layout)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() || !self.layout_is_current(layout) {
            // Below the box, or the layout is from a frame before the text
            // changed: its offsets no longer describe `content`.
            return self.content.len();
        }
        let local = point(position.x - bounds.left(), position.y - bounds.top());
        let display = layout.closest_index_for_position(local);
        self.content_offset_for_display(display)
    }

    /// Whether `layout` was shaped from the current content. A masked
    /// input shapes one `*` per char, so only the lengths can be compared.
    fn layout_is_current(&self, layout: &TextLayout) -> bool {
        if self.mask {
            layout.text.len() == self.content.chars().count()
        } else {
            layout.text == self.display_text()
        }
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.vertical_goal_x = None;
        self.cursor_affinity = CursorAffinity::Upstream;
        let offset = snap_to_char_boundary(&self.content, offset);
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.keep_cursor_visible = true;
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn commit_vim_ime(&mut self, committed: &str, cx: &mut Context<Self>) -> bool {
        let Some(baseline) = self.vim_ime_baseline.take() else {
            return false;
        };
        let range = self.restore_vim_composition(baseline);
        self.replace_range_with_kind(range, committed, InsertEditKind::ImeCommit, cx);
        true
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.vim_ime_baseline.is_some() {
            let committed = self
                .marked_range
                .as_ref()
                .and_then(|range| self.content.get(range.clone()))
                .unwrap_or_default()
                .to_owned();
            self.commit_vim_ime(&committed, cx);
        } else {
            self.marked_range = None;
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vim_ime_baseline.is_some() {
            self.commit_vim_ime(new_text, cx);
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let kind = if self.marked_range.is_some() {
            InsertEditKind::ImeCommit
        } else if range.is_empty() {
            InsertEditKind::Text
        } else {
            InsertEditKind::SelectionReplacement
        };
        self.replace_range_with_kind(range, new_text, kind, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.vertical_goal_x = None;
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        let normalized;
        let new_text = if self.segmented_code {
            let Some(value) = code::normalize(new_text, self.content.len() - range.len()) else {
                return;
            };
            normalized = value;
            normalized.as_str()
        } else {
            new_text
        };

        if self
            .vim_mode()
            .is_some_and(|mode| mode != VimMode::Disabled)
        {
            if self.vim_mode() != Some(VimMode::Insert) {
                return;
            }
            if self.vim_ime_baseline.is_none() {
                self.vim_ime_baseline = Some(ImeBaseline {
                    content: self.content.to_string(),
                    range: range.clone(),
                });
            }
            self.cursor_affinity = CursorAffinity::Upstream;
            self.splice_text(&range, new_text);
            self.marked_range = (!new_text.is_empty())
                .then_some(range.start..range.start.saturating_add(new_text.len()));
            let len = self.content.len();
            self.selected_range = new_selected_range_utf16
                .as_ref()
                .map(|range_utf16| self.range_from_utf16(range_utf16))
                .map(|new_range| {
                    (new_range.start + range.start).min(len)..(new_range.end + range.start).min(len)
                })
                .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
            self.spell_menu = None;
            self.popup.close(cx);
            self.refresh_spelling();
            cx.notify();
            return;
        }

        // The whole composition is one undo step: record the text as it
        // was before the first marked update.
        if self.marked_range.is_none() {
            self.record_edit(false);
        }
        self.cursor_affinity = CursorAffinity::Upstream;
        self.last_edit = None;

        self.splice_text(&range, new_text);
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        // The IME reports the selection relative to the marked text.
        let len = self.content.len();
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .map(|new_range| {
                (new_range.start + range.start).min(len)..(new_range.end + range.start).min(len)
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.spell_menu = None;
        self.popup.close(cx);
        self.keep_cursor_visible = true;

        self.refresh_spelling();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.segmented_code {
            return Some(code::range_bounds(bounds, range_utf16));
        }
        let layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let caret_affinity = if range.is_empty() && range.start == self.cursor_offset() {
            self.cursor_affinity
        } else {
            CursorAffinity::Upstream
        };
        let start = layout.position_for_index_with_affinity(
            self.to_display_offset(range.start),
            caret_affinity,
        )?;
        let end = layout
            .position_for_index_with_affinity(self.to_display_offset(range.end), caret_affinity)?;
        Some(Bounds::from_corners(
            point(bounds.left() + start.x, bounds.top() + start.y),
            point(
                bounds.left() + end.x,
                bounds.top() + end.y + layout.line_height,
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        if self.segmented_code {
            return Some(code::index_at(point.x - bounds.left(), self.content.len()));
        }
        let layout = self.last_layout.as_ref()?;
        if !self.layout_is_current(layout) {
            // Layout is from a previous frame; report no hit instead of
            // slicing with stale offsets.
            return None;
        }
        let local = gpui::point(point.x - bounds.left(), point.y - bounds.top());
        let display = layout.closest_index_for_position(local);
        Some(self.offset_to_utf16(self.content_offset_for_display(display)))
    }
}

/// `offset` clamped to `text` and moved back to the nearest char boundary,
/// so a cursor from a stale layout or a mouse hit can never split a
/// multi-byte character.
/// Where Vim's redo leaves the cursor: on the first line the change
/// touched, at the column the change started from when it started on that
/// line, otherwise at the line's first non-blank.
fn redo_cursor(before: &str, before_cursor: usize, after: &str) -> usize {
    let common = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    let common = snap_to_char_boundary(after, common);
    let line_of = |text: &str, offset: usize| text[..offset].matches('\n').count();
    let line_start = |text: &str, line: usize| {
        if line == 0 {
            0
        } else {
            text.match_indices('\n')
                .nth(line - 1)
                .map_or(text.len(), |(newline, _)| newline + 1)
        }
    };
    let changed_line = line_of(after, common);
    let start = line_start(after, changed_line);
    let end = after[start..]
        .find('\n')
        .map_or(after.len(), |end| start + end);
    let before_cursor = snap_to_char_boundary(before, before_cursor);
    if line_of(before, before_cursor) == changed_line {
        let column = before_cursor - line_start(before, changed_line);
        snap_to_char_boundary(after, (start + column).min(end))
    } else {
        let line = &after[start..end];
        start + line.len() - line.trim_start_matches([' ', '\t']).len()
    }
}

fn snap_to_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The drawn height of a multi-line input that sizes to its text, and
/// the measure it eases under. Rows that change at the same width and
/// font came from the text and ease; anything else snaps.
struct Growth {
    /// Height in pixels, heading for `rows * line_height`.
    height: motion::Tween,
    /// The height layout drew this frame. While it differs from the
    /// target, prepaint asks for another frame and lays the text out for
    /// the target.
    drawn: f32,
    width: Pixels,
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
}

/// Everything `shape_text` was given last time, and what it returned.
/// A cursor move or a blink must not re-shape the text: prepaint runs
/// on every notify, and shaping is the expensive part of it.
struct ShapeCache {
    text: SharedString,
    wrap_width: Option<Pixels>,
    font_size: Pixels,
    /// Runs carry the font, color, and underline ranges, so a theme
    /// switch or a new misspelling misses the cache as it should.
    runs: Vec<TextRun>,
    lines: Arc<Vec<WrappedLine>>,
}

impl ShapeCache {
    fn matches(
        &self,
        text: &SharedString,
        wrap_width: Option<Pixels>,
        font_size: Pixels,
        runs: &[TextRun],
    ) -> bool {
        self.wrap_width == wrap_width
            && self.font_size == font_size
            && self.text == *text
            && self.runs == runs
    }
}

/// Shaped paragraphs of one input plus the offsets needed to map between
/// byte indices and pixel positions across newlines and wrap rows.
struct TextLayout {
    lines: Arc<Vec<WrappedLine>>,
    line_height: Pixels,
    text: SharedString,
}

impl TextLayout {
    fn height(&self) -> Pixels {
        self.lines
            .iter()
            .map(|line| line.size(self.line_height).height)
            .fold(px(0.), |acc, h| acc + h)
            .max(self.line_height)
    }

    fn position_for_index(&self, index: usize) -> Option<gpui::Point<Pixels>> {
        let mut y = px(0.);
        let mut start = 0;
        for line in self.lines.iter() {
            let end = start + line.len();
            if index <= end {
                let local = line.position_for_index(index - start, self.line_height)?;
                return Some(point(local.x, local.y + y));
            }
            y += line.size(self.line_height).height;
            start = end + 1;
        }
        Some(point(px(0.), y))
    }

    fn position_for_index_with_affinity(
        &self,
        index: usize,
        affinity: CursorAffinity,
    ) -> Option<gpui::Point<Pixels>> {
        let mut position = self.position_for_index(index)?;
        if affinity == CursorAffinity::Downstream
            && index > 0
            && self.text.as_bytes().get(index - 1) != Some(&b'\n')
            && self.visual_line_range(index, affinity)?.start == index
        {
            position = point(px(0.), position.y + self.line_height);
        }
        Some(position)
    }

    fn visual_line_range(&self, index: usize, affinity: CursorAffinity) -> Option<Range<usize>> {
        let mut start = 0;
        for line in self.lines.iter() {
            let end = start + line.len();
            if index <= end {
                let mut row_start = start;
                for row_end in line
                    .wrap_boundaries()
                    .iter()
                    .map(|boundary| {
                        start + line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index
                    })
                    .chain([end])
                {
                    if index < row_end
                        || (index == row_end
                            && (row_end == end || affinity == CursorAffinity::Upstream))
                    {
                        return Some(row_start..row_end);
                    }
                    row_start = row_end;
                }
            }
            start = end + 1;
        }
        None
    }

    fn affinity_for_position(&self, index: usize, position: gpui::Point<Pixels>) -> CursorAffinity {
        match self.position_for_index_with_affinity(index, CursorAffinity::Downstream) {
            Some(downstream) if position.y >= downstream.y => CursorAffinity::Downstream,
            _ => CursorAffinity::Upstream,
        }
    }

    fn closest_index_for_position(&self, position: gpui::Point<Pixels>) -> usize {
        let mut y = px(0.);
        let mut start = 0;
        let last = self.lines.len().saturating_sub(1);
        for (i, line) in self.lines.iter().enumerate() {
            let height = line.size(self.line_height).height;
            if position.y < y + height || i == last {
                let local = point(position.x, (position.y - y).max(px(0.)));
                let index = match line.closest_index_for_position(local, self.line_height) {
                    Ok(index) | Err(index) => index,
                };
                return start + index.min(line.len());
            }
            y += height;
            start += line.len() + 1;
        }
        self.text.len()
    }
}

/// Split one base run into pieces so each underlined range gets its own
/// run. Ranges must not overlap; they are sorted here.
fn split_runs(
    base: &TextRun,
    len: usize,
    mut underlined: Vec<(Range<usize>, UnderlineStyle)>,
) -> Vec<TextRun> {
    if underlined.is_empty() {
        return vec![base.clone()];
    }
    underlined.sort_by_key(|(range, _)| range.start);
    let mut runs = Vec::with_capacity(underlined.len() * 2 + 1);
    let mut at = 0;
    for (range, underline) in underlined {
        let start = range.start.max(at).min(len);
        let end = range.end.min(len);
        if end <= start {
            continue;
        }
        if start > at {
            runs.push(TextRun {
                len: start - at,
                ..base.clone()
            });
        }
        runs.push(TextRun {
            len: end - start,
            underline: Some(underline),
            ..base.clone()
        });
        at = end;
    }
    if at < len {
        runs.push(TextRun {
            len: len - at,
            ..base.clone()
        });
    }
    runs
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    layout: Option<TextLayout>,
    scroll_x: Pixels,
    scroll_y: Pixels,
    cursor: Option<PaintQuad>,
    selection: Vec<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let input = self.input.read(cx);
        if !input.multiline {
            style.size.height = window.line_height().into();
            return (window.request_layout(style, [], cx), ());
        }
        if input.fill_height {
            style.size.height = relative(1.).into();
            style.min_size.height = window.line_height().into();
            return (window.request_layout(style, [], cx), ());
        }
        // Grow with the wrapped content, one to `max_lines` rows. Layout
        // runs the measure outside this element's text style, so take the
        // style the text paints in now.
        let entity = self.input.clone();
        let text_style = window.text_style();
        let line_height = window.line_height();
        let layout = window.request_measured_layout(style, move |known, available, window, cx| {
            let input = entity.read(cx);
            let text = if input.content.is_empty() && input.display_text().is_empty() {
                input.placeholder()
            } else {
                input.display_text()
            };
            let width = known.width.or(match available.width {
                gpui::AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let cache_width = width.unwrap_or(px(0.));
            let style = &text_style;
            let font_size = style.font_size.to_pixels(window.rem_size());
            let font = style.font();
            let cached = input
                .measure_cache
                .as_ref()
                .filter(
                    |(
                        cached_text,
                        cached_width,
                        cached_font,
                        cached_font_size,
                        cached_line_height,
                        _,
                        limit,
                    )| {
                        *cached_text == text
                            && *cached_width == cache_width
                            && *cached_font == font
                            && *cached_font_size == font_size
                            && *cached_line_height == line_height
                            && *limit == input.visible_line_limit()
                    },
                )
                .map(|cache| cache.5);
            let rows = match cached {
                Some(rows) => rows,
                None => {
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: style.color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let rows = window
                        .text_system()
                        .shape_text(text.clone(), font_size, &[run], width, None)
                        .map(|lines| {
                            lines
                                .iter()
                                .map(|line| line.wrap_boundaries().len() + 1)
                                .sum::<usize>()
                        })
                        .unwrap_or(1)
                        .clamp(1, input.visible_line_limit());
                    let font = font.clone();
                    entity.update(cx, |input, _| {
                        input.measure_cache = Some((
                            text,
                            cache_width,
                            font,
                            font_size,
                            line_height,
                            rows,
                            input.visible_line_limit(),
                        ));
                    });
                    rows
                }
            };
            // An intrinsic-size probe has no width to wrap at; it is not
            // the box being drawn, so it leaves the eased height alone.
            let Some(width) = width else {
                return size(cache_width, line_height * rows as f32);
            };
            let reduced = cx.reduce_motion();
            let height = entity.update(cx, |input, _| {
                input.grow(rows, width, &font, font_size, line_height, reduced)
            });
            size(width, height)
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        {
            // Text set before the dictionary loaded has no ranges yet;
            // one atomic compare per frame, a re-check only on change.
            let input = self.input.read(cx);
            if input.spell_check && input.spell_generation != spell::generation() {
                self.input.update(cx, |input, _| input.refresh_spelling());
            }
        }
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let cursor_affinity = input.cursor_affinity;
        let vim_mode = input.vim_mode();
        let vim_head = input.vim.as_ref().map(VimState::cursor);
        let mask = input.mask;
        let style = window.text_style();

        // Typed text takes the theme's primary color, not whatever the
        // surrounding element happens to set: an input inside a caption
        // row or an unstyled container still reads in both themes.
        let (display_text, text_color) = if content.is_empty() && input.display_text().is_empty() {
            let shown = input.placeholder_shown(cx.reduce_motion());
            if shown < 1. {
                window.request_animation_frame();
            }
            let color = theme::placeholder();
            (
                input.placeholder(),
                gpui::Hsla {
                    a: color.a * shown,
                    ..color
                },
            )
        } else {
            (input.display_text(), rgb(theme::text_primary()).into())
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // Underlines: the IME marked range (plain) and misspelled words
        // (wavy red), except the word the cursor is still inside.
        let mut underlined: Vec<(Range<usize>, UnderlineStyle)> = Vec::new();
        if let Some(marked_range) = input.marked_range.as_ref() {
            underlined.push((
                marked_range.clone(),
                UnderlineStyle {
                    color: Some(run.color),
                    thickness: px(1.0),
                    wavy: false,
                },
            ));
        }
        if !content.is_empty() && !mask {
            let cursor_in = |range: &Range<usize>| {
                selected_range.is_empty() && range.start <= cursor && cursor <= range.end
            };
            underlined.extend(
                input
                    .misspelled
                    .iter()
                    .filter(|range| range.end <= content.len() && !cursor_in(range))
                    .map(|range| {
                        (
                            range.clone(),
                            UnderlineStyle {
                                color: Some(rgb(theme::spell_error()).into()),
                                thickness: px(1.0),
                                wavy: true,
                            },
                        )
                    }),
            );
        }
        let follow_speech = input
            .provisional
            .as_ref()
            .is_some_and(|p| !p.words.is_empty());
        let mut run = run;
        if follow_speech {
            run.len = content.len();
        }
        let mut runs = split_runs(&run, run.len, underlined);
        if follow_speech && display_text.len() > content.len() {
            let n = display_text.len() - content.len();
            runs.retain(|r| r.len != 0);
            runs.push(TextRun {
                len: n,
                color: rgb(theme::text_muted()).into(),
                ..run.clone()
            });
        }

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let multiline = input.multiline;
        let last_scroll_x = input.scroll_x;
        let last_scroll_y = input.scroll_y;
        let keep_cursor_visible = input.keep_cursor_visible;

        // While the box eases toward a new row count, lay the text out
        // for the height it is heading to and let the box clip the rest,
        // so following the cursor never scrolls on the way.
        let easing_to = input
            .growth
            .as_ref()
            .filter(|growth| {
                multiline && !input.fill_height && growth.drawn != growth.height.target()
            })
            .map(|growth| px(growth.height.target()));
        if easing_to.is_some() {
            window.request_animation_frame();
        }
        let wrap_width = multiline.then_some(bounds.size.width);
        // Reuse last frame's shaping when its inputs are unchanged. Lines
        // are Arc-backed, so the clone is a refcount per line.
        let cached = input
            .shape_cache
            .as_ref()
            .filter(|cache| cache.matches(&display_text, wrap_width, font_size, &runs))
            .map(|cache| cache.lines.clone());
        let lines = match cached {
            Some(lines) => lines,
            None => {
                let lines = Arc::new(
                    window
                        .text_system()
                        .shape_text(display_text.clone(), font_size, &runs, wrap_width, None)
                        .map(|lines| lines.into_vec())
                        .unwrap_or_default(),
                );
                self.input.update(cx, |input, _| {
                    input.shape_cache = Some(ShapeCache {
                        text: display_text.clone(),
                        wrap_width,
                        font_size,
                        runs,
                        lines: lines.clone(),
                    });
                });
                lines
            }
        };
        let layout = TextLayout {
            lines,
            line_height,
            text: display_text,
        };

        let display_cursor = if mask {
            content[..cursor.min(content.len())].chars().count()
        } else {
            cursor
        };
        // Single-line inputs do not wrap. Scroll so the cursor stays in
        // view and clip the paint to the box.
        let scroll_x = if multiline {
            px(0.)
        } else {
            let cursor_x = layout
                .position_for_index_with_affinity(display_cursor, cursor_affinity)
                .map(|p| p.x)
                .unwrap_or_default();
            let text_width = layout
                .lines
                .iter()
                .map(|line| line.size(line_height).width)
                .fold(px(0.), |acc, w| acc.max(w));
            let width = bounds.size.width;
            let mut sx = last_scroll_x;
            if cursor_x - sx > width - px(2.) {
                sx = cursor_x - width + px(2.);
            }
            if cursor_x - sx < px(0.) {
                sx = cursor_x;
            }
            sx.min((text_width - width + px(2.)).max(px(0.)))
                .max(px(0.))
        };
        // Multi-line inputs wrap instead. Scroll vertically: follow the
        // cursor after an edit or a cursor move, keep a wheel scroll put,
        // and clamp when the content shrinks.
        let scroll_y = if multiline {
            let viewport = easing_to.unwrap_or(bounds.size.height);
            let max_scroll = (layout.height() - viewport).max(px(0.));
            let mut sy = last_scroll_y.min(max_scroll).max(px(0.));
            if keep_cursor_visible {
                let follow = if follow_speech {
                    layout.text.len()
                } else {
                    display_cursor
                };
                let cursor_y = layout
                    .position_for_index_with_affinity(follow, cursor_affinity)
                    .map(|p| p.y)
                    .unwrap_or_default();
                if cursor_y + line_height - sy > viewport {
                    sy = cursor_y + line_height - viewport;
                }
                if cursor_y < sy {
                    sy = cursor_y;
                }
                sy = sy.min(max_scroll).max(px(0.));
            }
            sy
        } else {
            px(0.)
        };
        let text_bounds = Bounds::new(
            point(bounds.left() - scroll_x, bounds.top() - scroll_y),
            bounds.size,
        );
        let (selection, cursor) = if selected_range.is_empty() {
            let cursor_pos = layout
                .position_for_index_with_affinity(display_cursor, cursor_affinity)
                .unwrap_or_default();
            let modal_block = matches!(vim_mode, Some(VimMode::Normal | VimMode::Visual));
            let cursor_width = if modal_block {
                let next = content
                    .grapheme_indices(true)
                    .find_map(|(offset, _)| (offset > cursor).then_some(offset))
                    .unwrap_or(content.len());
                let display_next = if mask {
                    content[..next.min(content.len())].chars().count()
                } else {
                    next
                };
                let next_pos = layout
                    .position_for_index(display_next)
                    .unwrap_or(cursor_pos);
                if next_pos.y == cursor_pos.y {
                    (next_pos.x - cursor_pos.x).max(px(7.))
                } else {
                    px(7.)
                }
            } else {
                px(2.)
            };
            (
                Vec::new(),
                Some(fill(
                    Bounds::new(
                        point(
                            text_bounds.left() + cursor_pos.x,
                            text_bounds.top() + cursor_pos.y,
                        ),
                        size(cursor_width, line_height),
                    ),
                    if modal_block {
                        theme::text_selection()
                    } else {
                        rgb(theme::text_cursor())
                    },
                )),
            )
        } else {
            let start = if mask {
                content[..selected_range.start.min(content.len())]
                    .chars()
                    .count()
            } else {
                selected_range.start
            };
            let end = if mask {
                content[..selected_range.end.min(content.len())]
                    .chars()
                    .count()
            } else {
                selected_range.end
            };
            let start_pos = layout
                .position_for_index_with_affinity(start, CursorAffinity::Downstream)
                .unwrap_or_default();
            let end_pos = layout.position_for_index(end).unwrap_or_default();
            let color = theme::text_selection();
            let mut quads = Vec::new();
            if start_pos.y == end_pos.y {
                quads.push(fill(
                    Bounds::from_corners(
                        point(
                            text_bounds.left() + start_pos.x,
                            text_bounds.top() + start_pos.y,
                        ),
                        point(
                            text_bounds.left() + end_pos.x,
                            text_bounds.top() + start_pos.y + line_height,
                        ),
                    ),
                    color,
                ));
            } else {
                // First row to the right edge, full middle rows, then the
                // last row from the left edge.
                quads.push(fill(
                    Bounds::from_corners(
                        point(
                            text_bounds.left() + start_pos.x,
                            text_bounds.top() + start_pos.y,
                        ),
                        point(
                            text_bounds.right(),
                            text_bounds.top() + start_pos.y + line_height,
                        ),
                    ),
                    color,
                ));
                if start_pos.y + line_height < end_pos.y {
                    quads.push(fill(
                        Bounds::from_corners(
                            point(
                                text_bounds.left(),
                                text_bounds.top() + start_pos.y + line_height,
                            ),
                            point(text_bounds.right(), text_bounds.top() + end_pos.y),
                        ),
                        color,
                    ));
                }
                quads.push(fill(
                    Bounds::from_corners(
                        point(text_bounds.left(), text_bounds.top() + end_pos.y),
                        point(
                            text_bounds.left() + end_pos.x,
                            text_bounds.top() + end_pos.y + line_height,
                        ),
                    ),
                    color,
                ));
            }
            let visual_head = if vim_mode == Some(VimMode::Visual) {
                let head = vim_head.unwrap_or(cursor);
                let head = if mask {
                    content[..head.min(content.len())].chars().count()
                } else {
                    head
                };
                let head_pos = layout.position_for_index(head).unwrap_or_default();
                Some(fill(
                    Bounds::new(
                        point(
                            text_bounds.left() + head_pos.x,
                            text_bounds.top() + head_pos.y,
                        ),
                        size(px(2.), line_height),
                    ),
                    rgb(theme::text_cursor()),
                ))
            } else {
                None
            };
            (quads, visual_head)
        };
        if !multiline && last_scroll_x != scroll_x {
            self.input.update(cx, |input, _| input.scroll_x = scroll_x);
        }
        if multiline && (last_scroll_y != scroll_y || keep_cursor_visible) {
            self.input.update(cx, |input, _| {
                input.scroll_y = scroll_y;
                input.keep_cursor_visible = false;
            });
        }
        PrepaintState {
            layout: Some(layout),
            scroll_x,
            scroll_y,
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let layout = prepaint.layout.take().unwrap();
        let text_bounds = Bounds::new(
            point(
                bounds.left() - prepaint.scroll_x,
                bounds.top() - prepaint.scroll_y,
            ),
            bounds.size,
        );
        let focused = focus_handle.is_focused(window);
        let selection = std::mem::take(&mut prepaint.selection);
        let cursor = prepaint.cursor.take();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            for quad in selection {
                window.paint_quad(quad)
            }
            let mut origin = text_bounds.origin;
            for line in layout.lines.iter() {
                let height = line.size(layout.line_height).height;
                // A scrolled input shapes every line but paints only the
                // rows inside the box.
                if origin.y + height >= bounds.top() && origin.y <= bounds.bottom() {
                    line.paint(
                        origin,
                        layout.line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
                }
                origin.y += height;
            }
            if focused && let Some(cursor) = cursor {
                window.paint_quad(cursor);
            }
        });

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(layout);
            input.last_bounds = Some(text_bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.popup.sync_focus(window, cx);
        if self.vim.is_some() && self.focus_out_subscription.is_none() {
            let focus = self.focus_handle.clone();
            self.focus_out_subscription =
                Some(
                    cx.on_focus_out(&focus, window, |input, _event, _window, cx| {
                        if input.popup.open_key().is_some() {
                            input.focus_in_menu = true;
                            return;
                        }
                        input.finish_vim_lifecycle(LifecycleEvent::TaskOrScreenSwitch, cx);
                    }),
                );
        }
        if self.focus_in_menu && self.popup.open_key().is_none() {
            self.focus_in_menu = false;
            if !self.focus_handle.is_focused(window) {
                self.finish_vim_lifecycle(LifecycleEvent::TaskOrScreenSwitch, cx);
            }
        }
        let key_context = self.key_context();
        let input = div()
            .id(("text-input", cx.entity_id().as_u64()))
            .role(self.accessible_role())
            .aria_label(self.placeholder())
            .aria_placeholder(self.placeholder())
            .when_some(self.accessible_value(), |input, value| {
                input.aria_value(value)
            })
            .flex()
            .key_context(key_context)
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam);
        let field = vim_actions::attach_actions(input, cx)
            .on_action(cx.listener(Self::application_escape))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_line_start))
            .on_action(cx.listener(Self::select_line_end))
            .on_action(cx.listener(Self::delete_to_line_start))
            .on_action(cx.listener(Self::delete_to_line_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_backward))
            .on_action(cx.listener(Self::delete_word_forward))
            .on_action(cx.listener(Self::paragraph_start))
            .on_action(cx.listener(Self::paragraph_end))
            .on_action(cx.listener(Self::select_paragraph_start))
            .on_action(cx.listener(Self::select_paragraph_end))
            .on_action(cx.listener(Self::document_start))
            .on_action(cx.listener(Self::document_end))
            .on_action(cx.listener(Self::select_document_start))
            .on_action(cx.listener(Self::select_document_end))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let modal = matches!(this.vim_mode(), Some(VimMode::Normal | VimMode::Visual));
                if !modal && let Some(on_key) = this.on_key.take() {
                    let consumed = on_key(event, &this.content.clone(), window, cx);
                    this.on_key = Some(on_key);
                    if consumed {
                        cx.stop_propagation();
                        return;
                    }
                }
                let no_modifiers = !event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt
                    && !event.keystroke.modifiers.platform;
                if modal && this.vim_awaiting_literal() {
                    // Bindings are off while the engine waits, so the key
                    // lands here. One typed character answers `f`, `t`, `r`,
                    // `i` or `a` (Option characters included); anything else,
                    // Enter included, cancels instead of sending or moving.
                    let command = event
                        .keystroke
                        .key_char
                        .as_deref()
                        .filter(|_| {
                            !event.keystroke.modifiers.control
                                && !event.keystroke.modifiers.platform
                        })
                        .and_then(|typed| {
                            let mut characters = typed.chars();
                            characters
                                .next()
                                .filter(|character| !character.is_control())
                                .filter(|_| characters.next().is_none())
                        })
                        .map_or(VimCommand::Invalid, VimCommand::Literal);
                    this.execute_vim_command(command, cx);
                    cx.stop_propagation();
                    return;
                }
                if modal {
                    let visual_enter =
                        this.vim_mode() == Some(VimMode::Visual) && event.keystroke.key == "enter";
                    let forbidden_newline =
                        event.keystroke.key == "enter" && event.keystroke.modifiers.shift;
                    let unmatched_printable = no_modifiers
                        && !event.keystroke.key.eq_ignore_ascii_case("enter")
                        && !event.keystroke.key.eq_ignore_ascii_case("tab")
                        && event
                            .keystroke
                            .key_char
                            .as_deref()
                            .is_some_and(|text| !text.is_empty());
                    if visual_enter
                        || forbidden_newline
                        || event.keystroke.key.eq_ignore_ascii_case("tab")
                        || unmatched_printable
                    {
                        this.execute_vim_command(VimCommand::Invalid, cx);
                        cx.stop_propagation();
                        return;
                    }
                }
                if event.keystroke.key.eq_ignore_ascii_case("tab")
                    && no_modifiers
                    && this.marked_range.is_none()
                {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
                let is_enter = event.keystroke.key == "enter" && this.marked_range.is_none();
                if is_enter && no_modifiers && event.keystroke.modifiers.shift && this.multiline {
                    this.insert_shifted_newline(window, cx);
                    cx.stop_propagation();
                    return;
                }
                let plain_enter = is_enter && no_modifiers && !event.keystroke.modifiers.shift;
                if plain_enter {
                    this.enter_pressed(window, cx);
                    // Stop the platform text input from also inserting a
                    // newline for the unhandled Return keystroke.
                    cx.stop_propagation();
                }
            }))
            .when_some(self.tab_index, |el, index| el.tab_index(index))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(Self::on_right_click))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .when(self.multiline, |el| {
                el.on_scroll(cx.listener(Self::on_scroll_wheel))
            })
            .w_full()
            .when(self.multiline && self.fill_height, |el| el.h_full())
            .child(if self.segmented_code {
                code::render(self, window, cx).into_any_element()
            } else {
                TextElement { input: cx.entity() }.into_any_element()
            });
        // The right-click menu sits beside the field's key context, not in
        // it: while the menu has focus, keys it does not bind must not edit
        // the text or reach the field's Vim.
        let menu = self.render_context_menu(window, cx);
        div()
            .w_full()
            .when(self.multiline && self.fill_height, |el| el.h_full())
            .child(field)
            .children(menu)
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    #[gpui::test]
    fn assistive_technology_reads_plain_fields_but_never_masked_ones(cx: &mut TestAppContext) {
        let plain = cx.new(|cx| TextInput::new("Message", cx));
        let masked = cx.new(|cx| TextInput::new("Password", cx).masked());
        for input in [&plain, &masked] {
            input.update(cx, |input, cx| input.set_text("draft", cx));
        }
        plain.read_with(cx, |input, _| {
            assert_eq!(input.accessible_value().as_deref(), Some("draft"));
        });
        masked.read_with(cx, |input, _| {
            assert_eq!(input.accessible_value(), None);
        });
    }

    #[gpui::test]
    fn assistive_technology_role_matches_input_kind(cx: &mut TestAppContext) {
        let plain = cx.new(|cx| TextInput::new("Email", cx));
        let multiline = cx.new(|cx| TextInput::new("Notes", cx).multiline(4));
        let masked = cx.new(|cx| TextInput::new("Password", cx).masked());
        let masked_multiline = cx.new(|cx| TextInput::new("Passphrase", cx).multiline(4).masked());
        plain.read_with(cx, |input, _| {
            assert_eq!(input.accessible_role(), gpui::Role::TextInput);
        });
        multiline.read_with(cx, |input, _| {
            assert_eq!(input.accessible_role(), gpui::Role::MultilineTextInput);
        });
        masked.read_with(cx, |input, _| {
            assert_eq!(input.accessible_role(), gpui::Role::PasswordInput);
        });
        masked_multiline.read_with(cx, |input, _| {
            assert_eq!(input.accessible_role(), gpui::Role::PasswordInput);
        });
    }

    struct InputHost {
        input: Entity<TextInput>,
    }

    impl Render for InputHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(500.)).h(px(240.)).child(self.input.clone())
        }
    }

    struct ApplicationInputHost {
        input: Entity<TextInput>,
    }

    impl Render for ApplicationInputHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context("Settings ApplicationVim")
                .w(px(500.))
                .h(px(240.))
                .child(self.input.clone())
        }
    }

    #[test]
    fn snapping_clamps_and_respects_char_boundaries() {
        assert_eq!(snap_to_char_boundary("abc", 10), 3);
        assert_eq!(snap_to_char_boundary("abc", 1), 1);
        // "é" is two bytes; offset 1 is inside it.
        assert_eq!(snap_to_char_boundary("é", 1), 0);
        assert_eq!(snap_to_char_boundary("aé", 2), 1);
        assert_eq!(snap_to_char_boundary("", 5), 0);
    }

    #[test]
    fn shape_cache_hits_only_on_identical_inputs() {
        let run = |len: usize, underline: Option<UnderlineStyle>| TextRun {
            len,
            font: gpui::font("Sans"),
            color: gpui::black(),
            background_color: None,
            underline,
            strikethrough: None,
        };
        let text = SharedString::from("hello");
        let cache = ShapeCache {
            text: text.clone(),
            wrap_width: Some(px(200.)),
            font_size: px(14.),
            runs: vec![run(5, None)],
            lines: Arc::new(Vec::new()),
        };
        assert!(cache.matches(&text, Some(px(200.)), px(14.), &[run(5, None)]));
        assert!(!cache.matches(&"hellp".into(), Some(px(200.)), px(14.), &[run(5, None)]));
        assert!(!cache.matches(&text, Some(px(100.)), px(14.), &[run(5, None)]));
        assert!(!cache.matches(&text, None, px(14.), &[run(5, None)]));
        assert!(!cache.matches(&text, Some(px(200.)), px(16.), &[run(5, None)]));
        let wavy = UnderlineStyle {
            color: None,
            thickness: px(1.),
            wavy: true,
        };
        assert!(!cache.matches(
            &text,
            Some(px(200.)),
            px(14.),
            &[run(2, None), run(3, Some(wavy))]
        ));
    }

    #[gpui::test]
    fn localized_placeholder_setter_keeps_draft_and_selection(cx: &mut gpui::TestAppContext) {
        let _locale = super::super::i18n::TestLocalizationGuard::enable();
        let input = cx.new(|cx| TextInput::localized("flows-store-type-start-fresh", cx));
        input.update(cx, |input, cx| {
            input.set_text("ERASE draft", cx);
            let selection = input.selected_range.clone();
            input.set_placeholder_key("flows-store-type-erase", cx);
            for (locale, expected) in [("en", "Type ERASE"), ("es", "Escribe ERASE")] {
                super::super::i18n::apply_preference(Some(locale));
                assert_eq!(input.placeholder().as_ref(), expected);
                assert_eq!(input.text(), "ERASE draft");
                assert_eq!(input.selected_range, selection);
            }
        });
    }

    #[gpui::test]
    fn dictation_revises_only_its_own_words(cx: &mut TestAppContext) {
        let input = cx.new(|cx| TextInput::new("", cx).multiline(8));
        input.update(cx, |input, cx| {
            input.set_text("Café ☕\n", cx);
            input.update_dictation("buy", false, cx);
            input.update_dictation("buy tea", false, cx);
            assert_eq!(input.text(), "Café ☕\n");
            assert_eq!(input.display_text().as_ref(), "Café ☕\nbuy tea");
            input.replace_range(0..0, "At ", cx);
            input.update_dictation("buy coffee", true, cx);
            assert_eq!(input.draft_text(), "At Café ☕\nbuy coffee");
            input.undo_last(cx);
            assert_eq!(input.text(), "At Café ☕\n");
            assert_eq!(input.visible_line_limit(), 8);
        });
    }

    #[gpui::test]
    fn dictation_tracks_ime_and_vim_edits_on_both_sides(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        for vim in [false, true] {
            let input = cx.new(|cx| TextInput::new("", cx).composer_vim(vim).multiline(8));
            let (_host, cx) = cx.add_window_view(|_, _| InputHost {
                input: input.clone(),
            });
            cx.update(|window, app| {
                input.update(app, |input, cx| {
                    input.set_text("Tea", cx);
                    input.prepare_for_typing(cx);
                    input.update_dictation("today", false, cx);
                    input.replace_range(0..0, "A ", cx);
                    input.update_dictation("tomorrow", false, cx);
                    assert_eq!(input.text_ref(), "A Tea");
                    if vim {
                        assert_eq!(input.vim_mode(), Some(VimMode::Insert));
                    }
                    input.replace_and_mark_text_in_range(Some(0..1), "é", None, window, cx);
                    assert!(!input.dictation_edited());
                    input.replace_text_in_range(None, "熱", window, cx);
                    assert_eq!(input.draft_text(), "熱 Tea");
                    input.update_dictation("now", false, cx);
                    input.replace_and_mark_text_in_range(Some(0..0), "え", None, window, cx);
                    input.replace_and_mark_text_in_range(None, "", None, window, cx);
                    input.update_dictation("much later", false, cx);
                    input.unmark_text(window, cx);
                    assert_eq!(input.draft_text(), "熱 Tea");
                    input.update_dictation("later", true, cx);
                    assert_eq!(input.text_ref(), "熱 Tea later");
                })
            });
        }
    }

    #[gpui::test]
    fn dictation_repeated_words_never_claim_a_typed_line(cx: &mut TestAppContext) {
        let input = cx.new(|cx| TextInput::new("", cx).multiline(8).composer_vim(true));
        input.update(cx, |input, cx| {
            input.set_text("hello\n", cx);
            input.update_dictation("hello", false, cx);
            assert_eq!(input.text_ref(), "hello\n");
            assert_eq!(input.display_text().as_ref(), "hello\nhello");
            input.set_text("history", cx);
            input.update_dictation("later", true, cx);
            assert_eq!(input.text_ref(), "history");
        });
    }

    #[gpui::test]
    fn dictation_respects_corrections_and_undo(cx: &mut TestAppContext) {
        let input = cx.new(|cx| TextInput::new("", cx).multiline(8));
        input.update(cx, |input, cx| {
            input.set_text("Do this:", cx);
            input.update_dictation("call", false, cx);
            input.update_dictation("call Sarah", true, cx);
            input.undo_last(cx);
            assert_eq!(input.text(), "Do this:");
            input.update_dictation("call Sarah", false, cx);
            input.keep_preview(cx);
            let end = input.text_ref().len();
            input.replace_range(end - 5..end, "Sam", cx);
            assert!(input.dictation_edited());
            input.update_dictation("call Sarah later", true, cx);
            assert_eq!(input.text(), "Do this: call Sam");
        });
    }

    #[gpui::test]
    fn test_typing_undoes_as_one_step(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx));
        input.update(cx, |input, cx| {
            for (offset, letter) in ["h", "i"].iter().enumerate() {
                input.replace_range(offset..offset, letter, cx);
            }
            assert_eq!(input.text(), "hi");
            input.undo_last(cx);
            assert_eq!(input.text(), "");
            input.redo_last(cx);
            assert_eq!(input.text(), "hi");
            assert_eq!(input.selected_range, 2..2);
        });
    }

    #[gpui::test]
    fn test_a_new_run_starts_its_own_undo_step(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx));
        input.update(cx, |input, cx| {
            input.replace_range(0..0, "a", cx);
            // Typing away from the last cursor is a second step.
            input.replace_range(0..0, "b", cx);
            assert_eq!(input.text(), "ba");
            input.undo_last(cx);
            assert_eq!(input.text(), "a");
            input.undo_last(cx);
            assert_eq!(input.text(), "");
        });
    }

    #[gpui::test]
    fn test_delete_and_paste_are_their_own_steps(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx));
        input.update(cx, |input, cx| {
            input.set_text("word", cx);
            // A pasted run of characters never folds into typing.
            input.replace_range(4..4, " and more", cx);
            input.replace_range(3..13, "", cx);
            assert_eq!(input.text(), "wor");
            input.undo_last(cx);
            assert_eq!(input.text(), "word and more");
            input.undo_last(cx);
            assert_eq!(input.text(), "word");
            input.undo_last(cx);
            assert_eq!(input.text(), "");
        });
    }

    #[gpui::test]
    fn test_a_masked_input_takes_pasted_text(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.write_to_clipboard(ClipboardItem::new_string("synthetic-token".into()));
        let window = cx.add_window(|_, cx| TextInput::new("", cx).masked());
        window
            .update(cx, |input, window, cx| input.paste(&Paste, window, cx))
            .unwrap();
        window
            .read_with(cx, |input, _| assert_eq!(input.text(), "synthetic-token"))
            .unwrap();
    }

    #[gpui::test]
    fn test_an_edit_drops_the_redo_history(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx));
        input.update(cx, |input, cx| {
            input.set_text("one", cx);
            input.undo_last(cx);
            input.set_text("two", cx);
            input.redo_last(cx);
            assert_eq!(input.text(), "two");
        });
    }

    #[gpui::test]
    fn test_clear_forgets_the_history(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx));
        input.update(cx, |input, cx| {
            input.set_text("sent message", cx);
            input.clear(cx);
            input.undo_last(cx);
            assert_eq!(input.text(), "");
        });
    }

    #[gpui::test]
    fn test_multiline_text_taller_than_the_box_scrolls(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct Host {
            input: Entity<TextInput>,
        }
        impl Render for Host {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                // Fixed size: the harness does not apply the window bounds
                // to the root view.
                div()
                    .w(px(300.))
                    .h(px(400.))
                    .flex()
                    .flex_col()
                    .child(self.input.clone())
            }
        }

        let input = cx.new(|cx| TextInput::new("", cx).multiline(8));
        // Enough text to wrap far past eight rows in a 300 px box.
        input.update(cx, |input, cx| input.set_text(&"word ".repeat(400), cx));
        let (_host, cx) = cx.add_window_view(|_window, _cx| Host {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(300.), px(400.)));

        // The cursor sits at the end of the text, so the first draw must
        // scroll the view down to keep it visible.
        let scrolled = cx.update(|_window, app| input.read(app).scroll_y);
        assert!(
            scrolled > px(0.),
            "the view must follow the cursor to the bottom, got {scrolled:?}"
        );

        // A wheel over the input moves the view up and stays put: prepaint
        // must not snap back to the cursor without a new edit.
        cx.simulate_event(gpui::ScrollEvent {
            position: point(px(150.), px(10.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(50.))),
            ..Default::default()
        });
        let wheeled = cx.update(|_window, app| input.read(app).scroll_y);
        assert!(
            wheeled < scrolled,
            "the wheel must scroll the text up, got {wheeled:?} from {scrolled:?}"
        );

        // Typing pulls the cursor back into view; in test mode the dirty
        // window redraws at the end of the update.
        cx.update(|window, app| {
            input.update(app, |input, cx| {
                input.replace_text_in_range(None, "!", window, cx)
            })
        });
        let followed = cx.update(|_window, app| input.read(app).scroll_y);
        assert!(
            followed > wheeled,
            "an edit must scroll the cursor back into view, got {followed:?}"
        );
    }

    /// A column like the composer's, so a multi-line field sizes to its
    /// text at `width`.
    struct GrowHost {
        input: Entity<TextInput>,
        width: Pixels,
    }

    impl Render for GrowHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(self.width)
                .h(px(400.))
                .flex()
                .flex_col()
                .child(self.input.clone())
        }
    }

    /// A multi-line field holding `text`, drawn with the clock at `start`.
    fn growing_field<'a>(
        cx: &'a mut TestAppContext,
        text: &str,
        start: std::time::Instant,
    ) -> (
        Entity<TextInput>,
        Entity<GrowHost>,
        &'a mut gpui::VisualTestContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_reduce_motion(false));
        motion::set_test_now(Some(start));
        let input = cx.new(|cx| TextInput::new("", cx).multiline(8));
        input.update(cx, |input, cx| input.set_text(text, cx));
        let (host, cx) = cx.add_window_view(|_window, _cx| GrowHost {
            input: input.clone(),
            width: px(300.),
        });
        cx.run_until_parked();
        (input, host, cx)
    }

    fn drawn_height(input: &Entity<TextInput>, cx: &mut gpui::VisualTestContext) -> Pixels {
        cx.update(|_window, app| input.read(app).last_bounds.expect("drawn").size.height)
    }

    fn line_height(input: &Entity<TextInput>, cx: &mut gpui::VisualTestContext) -> Pixels {
        cx.update(|_window, app| {
            input
                .read(app)
                .growth
                .as_ref()
                .expect("measured")
                .line_height
        })
    }

    fn set_text_drawn(input: &Entity<TextInput>, text: &str, cx: &mut gpui::VisualTestContext) {
        cx.update(|_window, app| input.update(app, |input, cx| input.set_text(text, cx)));
        cx.run_until_parked();
    }

    /// Deliver the next frame with the clock at `at`; how many frame
    /// requests it answered.
    fn frame_at(at: std::time::Instant, cx: &mut gpui::VisualTestContext) -> usize {
        motion::set_test_now(Some(at));
        let requests = cx.update(|window, app| window.simulate_next_frame(app));
        cx.run_until_parked();
        requests
    }

    #[gpui::test]
    fn a_growing_field_eases_to_its_new_rows_and_settles(cx: &mut TestAppContext) {
        let start = std::time::Instant::now();
        let (input, _host, cx) = growing_field(cx, "one", start);
        let row = line_height(&input, cx);
        assert_eq!(drawn_height(&input, cx), row, "the first layout snaps");

        set_text_drawn(&input, "one\ntwo\nthree", cx);
        assert_eq!(
            drawn_height(&input, cx),
            row,
            "new rows ease in from the height on screen"
        );
        let duration = motion::resize(row * 2.).settle;
        assert!(
            frame_at(start + duration / 3, cx) > 0,
            "moving asks for frames"
        );
        let partway = drawn_height(&input, cx);
        assert!(partway > row && partway < row * 3., "partway: {partway:?}");
        assert_eq!(
            cx.update(|_window, app| input.read(app).scroll_y),
            px(0.),
            "the text is laid out for the height it heads to, so the cursor \
             on the third row does not scroll it"
        );

        frame_at(start + duration, cx);
        assert_eq!(drawn_height(&input, cx), row * 3.);
        assert_eq!(
            frame_at(start + duration * 2, cx),
            0,
            "settled asks for none"
        );
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn a_growing_field_turns_back_from_the_height_on_screen(cx: &mut TestAppContext) {
        let start = std::time::Instant::now();
        let (input, _host, cx) = growing_field(cx, "one", start);
        let row = line_height(&input, cx);

        set_text_drawn(&input, "1\n2\n3\n4\n5", cx);
        let half = motion::resize(row * 4.).settle / 2;
        frame_at(start + half, cx);
        let partway = drawn_height(&input, cx);
        assert!(partway > row && partway < row * 5., "partway: {partway:?}");

        // Clearing after a send while it still grows.
        set_text_drawn(&input, "", cx);
        assert_eq!(drawn_height(&input, cx), partway, "no jump on reversal");
        frame_at(start + half + std::time::Duration::from_millis(40), cx);
        let back = drawn_height(&input, cx);
        assert!(back < partway && back > row, "heading back: {back:?}");

        frame_at(start + motion::PANEL.settle * 4, cx);
        assert_eq!(drawn_height(&input, cx), row);
        assert_eq!(frame_at(start + motion::PANEL.settle * 5, cx), 0);
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn a_growing_field_snaps_to_a_new_width_and_under_reduced_motion(cx: &mut TestAppContext) {
        let start = std::time::Instant::now();
        let (input, host, cx) = growing_field(cx, &"word ".repeat(20), start);
        let row = line_height(&input, cx);
        let wide = drawn_height(&input, cx);

        // A window resize or the sidebar sliding rewraps the text.
        host.update(cx, |host, cx| {
            host.width = px(150.);
            cx.notify();
        });
        cx.run_until_parked();
        let narrow = drawn_height(&input, cx);
        assert!(narrow > wide, "narrower wraps to more rows");
        assert_eq!(frame_at(start, cx), 0, "a width change snaps");
        assert_eq!(drawn_height(&input, cx), narrow);

        cx.update(|_window, app| app.set_reduce_motion(true));
        set_text_drawn(&input, "one", cx);
        assert_eq!(drawn_height(&input, cx), row, "reduced motion snaps");
        assert_eq!(frame_at(start, cx), 0);
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn test_cursor_moves_never_leave_the_content(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx));
        input.update(cx, |input, cx| {
            input.set_text("héllo", cx);
            input.move_to(100, cx);
            assert_eq!(input.selected_range, 6..6);
            input.move_to(0, cx);
            input.select_to(2, cx);
            assert_eq!(input.selected_range, 0..1);
            input.select_to(99, cx);
            assert_eq!(input.selected_range, 0..6);
        });
    }

    /// The right-click menu takes the keyboard: disabled rows are skipped,
    /// Enter picks, and the field gets its focus back.
    #[gpui::test]
    fn the_right_click_menu_walks_picks_and_returns_focus(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx);
            input.set_text("hello world", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        cx.update(|window, _| window.activate_window());
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));
        cx.run_until_parked();

        let at = gpui::point(px(40.), px(10.));
        cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::default());
        assert_eq!(
            input.update(cx, |input, _| input.popup.open_key().copied()),
            Some(at)
        );
        // Keys the menu does not bind do not edit the text behind it.
        cx.simulate_keystrokes("backspace");
        assert_eq!(input.update(cx, |input, _| input.text()), "hello world");
        // Nothing is selected, so Cut and Copy are disabled: the first Down
        // lands on Paste, the next on Select all.
        cx.simulate_keystrokes("down down enter");
        input.update(cx, |input, _| {
            assert_eq!(input.popup.open_key(), None);
            assert_eq!(input.selected_range, 0..input.text_ref().len());
        });
        assert_eq!(cx.update(|window, app| window.focused(app)), Some(focus));
    }

    #[gpui::test]
    fn ordinary_input_keeps_standard_editing_with_vim_bindings_registered(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            TextInput::new("", cx)
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_input("hi");
        cx.simulate_keystrokes("left backspace");

        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "i");
            assert_eq!(input.vim_mode(), None);
            assert_eq!(
                input.key_context(),
                "TextInput input_role = other editor_vim_mode = disabled"
            );
        });
    }

    #[gpui::test]
    fn vim_off_task_switch_preserves_standard_undo_history(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| TextInput::new("", cx).composer_vim(false));

        input.update(cx, |input, cx| {
            input.replace_range(0..0, "draft", cx);
            input.reset_vim_context(cx);
            input.undo_last(cx);

            assert_eq!(input.text_ref(), "");
        });
    }

    #[gpui::test]
    fn non_vim_backspace_deletes_the_active_marked_range(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("a", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });

        cx.update(|window, app| {
            input.update(app, |input, cx| {
                input.replace_and_mark_text_in_range(None, "xy", None, window, cx);
                assert_eq!(input.marked_range, Some(1..3));

                input.backspace(&Backspace, window, cx);

                assert_eq!(input.text_ref(), "a");
                assert_eq!(input.marked_range, None);
            });
        });
    }

    #[gpui::test]
    fn non_vim_delete_deletes_the_active_marked_range(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text("a", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });

        cx.update(|window, app| {
            input.update(app, |input, cx| {
                input.replace_and_mark_text_in_range(None, "xy", None, window, cx);
                assert_eq!(input.marked_range, Some(1..3));

                input.delete(&Delete, window, cx);

                assert_eq!(input.text_ref(), "a");
                assert_eq!(input.marked_range, None);
            });
        });
    }

    #[gpui::test]
    fn disabled_composer_vim_never_overwrites_the_ordinary_selection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx).composer_vim(false);
            input.set_text("hello world", cx);
            input.selected_range = 6..11;
            input
        });

        input.update(cx, |input, cx| {
            assert_eq!(input.vim_mode(), None);
            assert_eq!(
                input.key_context(),
                "TextInput input_role = composer editor_vim_mode = disabled"
            );

            input.finish_vim_lifecycle(LifecycleEvent::PopupTakeover, cx);
            assert_eq!(input.selected_range, 6..11);
            input.set_vim_enabled(false, cx);
            assert_eq!(input.selected_range, 6..11);
            input.reset_vim_context(cx);
            assert_eq!(input.selected_range, 6..11);
        });
    }

    #[gpui::test]
    fn ordinary_input_escape_reaches_its_application_focus_handoff(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let leaves = Rc::new(Cell::new(0));
        let leaves_for_handler = leaves.clone();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            TextInput::new("", cx)
                .application_vim(true)
                .on_application_escape(move |_window, _cx| {
                    leaves_for_handler.set(leaves_for_handler.get() + 1)
                })
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| ApplicationInputHost {
            input: input.clone(),
        });
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_keystrokes("escape");
        assert_eq!(leaves.get(), 1);
    }

    #[gpui::test]
    fn dictation_during_vim_insert_is_one_undo_step(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).composer_vim(true).multiline(8);
            input.set_text("Tea", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_keystrokes("0 i");
        cx.simulate_input("A ");
        cx.update(|_, app| {
            input.update(app, |input, cx| {
                input.update_dictation("to", false, cx);
                input.update_dictation("today", true, cx);
            })
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(cx.update(|_, app| input.read(app).text()), "A Tea today");
        for _ in 0..2 {
            cx.simulate_keystrokes("u");
            assert_eq!(cx.update(|_, app| input.read(app).text()), "Tea");
        }
        cx.simulate_keystrokes("ctrl-r");
        assert_eq!(cx.update(|_, app| input.read(app).text()), "A Tea today");
    }

    #[gpui::test]
    fn composer_vim_bindings_dispatch_and_insert_uses_the_input_handler(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).composer_vim(true).multiline(8);
            input.set_text("one two", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        // Direct text input is a no-op in Normal (`Q` has no binding). The
        // following edits arrive through real, context-resolved GPUI
        // bindings and the normal input handler rather than by calling the
        // engine in the test.
        cx.simulate_input("Q");
        cx.simulate_keystrokes("0 d w");
        assert_eq!(cx.update(|_window, app| input.read(app).text()), "two");

        cx.simulate_keystrokes("i");
        assert_eq!(
            cx.update(|_window, app| input.read(app).vim_mode()),
            Some(VimMode::Insert)
        );
        cx.simulate_input("é🙂");
        cx.simulate_keystrokes("escape");
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "é🙂two");
            assert_eq!(input.vim_mode(), Some(VimMode::Normal));
        });

        // One Insert transaction is one undo/redo step.
        cx.simulate_keystrokes("u");
        assert_eq!(cx.update(|_window, app| input.read(app).text()), "two");
        cx.simulate_keystrokes("ctrl-r");
        assert_eq!(cx.update(|_window, app| input.read(app).text()), "é🙂two");
    }

    #[gpui::test]
    fn normal_backspace_moves_left_without_editing(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).composer_vim(true);
            input.set_text("abc", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_keystrokes("backspace");
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "abc");
            assert_eq!(input.selected_range, 1..1);
        });
    }

    #[gpui::test]
    fn vim_spelling_refreshes_after_edits_and_history_but_not_motions(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx).composer_vim(true).spell_check();
            input.set_text("abc", cx);
            input
        });

        input.update(cx, |input, cx| {
            let stale = input.content.len() + 10..input.content.len() + 11;
            input.misspelled = vec![stale.clone()];
            input.execute_vim_command(VimCommand::Motion(Motion::Left), cx);
            assert_eq!(input.misspelled.as_slice(), std::slice::from_ref(&stale));

            input.execute_vim_command(VimCommand::DeleteChars, cx);
            assert_eq!(input.text_ref(), "ac");
            assert!(
                input
                    .misspelled
                    .iter()
                    .all(|range| range.end <= input.content.len())
            );

            input.misspelled = vec![stale];
            input.execute_vim_command(VimCommand::Undo, cx);
            assert_eq!(input.text_ref(), "abc");
            assert!(
                input
                    .misspelled
                    .iter()
                    .all(|range| range.end <= input.content.len())
            );
        });
    }

    #[gpui::test]
    fn composer_normal_escape_notifies_the_application_synchronously(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let leaves = Rc::new(Cell::new(0));
        let leaves_for_handler = leaves.clone();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            TextInput::new("", cx)
                .composer_vim(true)
                .on_vim_leave(move |_window, _cx| {
                    leaves_for_handler.set(leaves_for_handler.get() + 1)
                })
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_keystrokes("escape");
        assert_eq!(leaves.get(), 1);

        // Insert and Visual Escape are editor-local mode transitions. Only
        // Escape from settled Normal asks the owning application to leave.
        cx.simulate_keystrokes("i escape v escape");
        assert_eq!(leaves.get(), 1);
        cx.simulate_keystrokes("escape");
        assert_eq!(leaves.get(), 2);
    }

    #[gpui::test]
    fn composer_vim_preserves_maple_enter_behavior(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
        let submitted_for_handler = submitted.clone();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx)
                .composer_vim(true)
                .multiline(8)
                .on_enter(move |text, _window, _cx| {
                    submitted_for_handler.borrow_mut().push(text);
                });
            input.set_text("draft", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        // Normal Enter sends; Shift-Enter is deliberately unavailable.
        cx.simulate_keystrokes("shift-enter enter");
        assert_eq!(submitted.borrow().as_slice(), &["draft"]);
        assert_eq!(cx.update(|_window, app| input.read(app).text()), "draft");

        // Insert keeps Maple's newline/send behavior.
        cx.simulate_keystrokes("A shift-enter enter");
        assert_eq!(cx.update(|_window, app| input.read(app).text()), "draft\n");
        assert_eq!(submitted.borrow().as_slice(), &["draft", "draft\n"]);

        // Visual Enter is consumed and never sends.
        cx.simulate_keystrokes("escape v enter");
        assert_eq!(submitted.borrow().len(), 2);
        assert_eq!(
            cx.update(|_window, app| input.read(app).vim_mode()),
            Some(VimMode::Visual)
        );
    }

    #[gpui::test]
    fn composer_shift_enter_continues_markdown_lists(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
        let submitted_for_handler = submitted.clone();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            TextInput::new("", cx)
                .composer_vim(false)
                .multiline(8)
                .on_enter(move |text, _window, _cx| {
                    submitted_for_handler.borrow_mut().push(text);
                })
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.update(|_window, app| input.update(app, |input, cx| input.set_text("- first", cx)));
        cx.simulate_keystrokes("shift-enter");
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "- first\n- ");
            assert_eq!(input.selected_range, 10..10);
        });
        cx.update(|_window, app| input.update(app, |input, cx| input.undo_last(cx)));
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "- first");
            assert_eq!(input.selected_range, 7..7);
        });
        cx.update(|_window, app| input.update(app, |input, cx| input.redo_last(cx)));
        cx.update(|_window, app| assert_eq!(input.read(app).text_ref(), "- first\n- "));

        cx.update(|_window, app| {
            input.update(app, |input, cx| {
                input.set_text("- item", cx);
                input.selected_range = 2..2;
            })
        });
        cx.simulate_keystrokes("shift-enter");
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "- \n- item");
            assert_eq!(input.selected_range, 5..5);
        });

        cx.update(|_window, app| input.update(app, |input, cx| input.set_text("First\n  - ", cx)));
        cx.simulate_keystrokes("shift-enter");
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "First\n  ");
            assert_eq!(input.selected_range, 8..8);
        });

        cx.update(|_window, app| input.update(app, |input, cx| input.set_text("- first", cx)));
        cx.simulate_keystrokes("enter");
        assert_eq!(submitted.borrow().as_slice(), &["- first"]);
        cx.update(|_window, app| assert_eq!(input.read(app).text_ref(), "- first"));

        cx.update(|_window, app| input.update(app, |input, cx| input.set_text("```\n- code", cx)));
        cx.simulate_keystrokes("shift-enter");
        cx.update(|_window, app| assert_eq!(input.read(app).text_ref(), "```\n- code\n"));

        cx.update(|_window, app| input.update(app, |input, cx| input.set_text("-not a list", cx)));
        cx.simulate_keystrokes("shift-enter");
        cx.update(|_window, app| assert_eq!(input.read(app).text_ref(), "-not a list\n"));
    }

    #[gpui::test]
    fn list_continuation_stays_on_the_composer_newline(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let plain = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).multiline(4);
            input.set_text("- first", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: plain.clone(),
        });
        let focus = cx.update(|_window, app| plain.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));
        cx.simulate_keystrokes("shift-enter");
        cx.update(|_window, app| assert_eq!(plain.read(app).text_ref(), "- first\n"));

        let composer = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).composer_vim(true).multiline(8);
            input.set_text("- first", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: composer.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| composer.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));
        cx.simulate_keystrokes("A shift-enter");
        cx.update(|_window, app| assert_eq!(composer.read(app).text_ref(), "- first\n- "));

        cx.update(|_window, app| composer.update(app, |input, cx| input.set_text("  - ", cx)));
        cx.simulate_keystrokes("A shift-enter");
        cx.update(|_window, app| assert_eq!(composer.read(app).text_ref(), "  "));
    }

    #[gpui::test]
    fn toggling_vim_cannot_reuse_state_across_standard_edits(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx).composer_vim(true);
            input.set_text("abc", cx);
            input
        });
        input.update(cx, |input, cx| {
            assert!(input.execute_vim_command(VimCommand::CountDigit(0), cx));
            assert!(input.execute_vim_command(VimCommand::DeleteChars, cx));
            assert_eq!(input.text_ref(), "bc");
            assert!(input.vim.as_ref().unwrap().last_change().is_some());
            assert!(input.vim.as_ref().unwrap().unnamed_register().is_some());

            input.set_vim_enabled(false, cx);
            assert_eq!(input.vim_mode(), None);
            let end = input.content.len();
            input.replace_range_standard(end..end, "z", cx);
            input.set_vim_enabled(true, cx);

            let vim = input.vim.as_ref().unwrap();
            assert_eq!(vim.mode(), VimMode::Normal);
            assert!(vim.last_change().is_none());
            assert!(vim.unnamed_register().is_none());
            assert_eq!(input.text_ref(), "bcz");
        });
    }

    fn word_left_key() -> &'static str {
        if cfg!(target_os = "macos") {
            "alt-left"
        } else {
            "ctrl-left"
        }
    }

    fn select_word_left_key() -> &'static str {
        if cfg!(target_os = "macos") {
            "alt-shift-left"
        } else {
            "ctrl-shift-left"
        }
    }

    fn delete_word_backward_key() -> &'static str {
        if cfg!(target_os = "macos") {
            "alt-backspace"
        } else {
            "ctrl-backspace"
        }
    }

    #[gpui::test]
    fn home_and_word_keys_edit_the_current_line(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).multiline(4);
            input.set_text("hello world\nsecond", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        // Home is the current line, not the start of the whole field.
        cx.simulate_keystrokes("home");
        cx.update(|_window, app| {
            assert_eq!(input.read(app).selected_range, 12..12);
        });
        cx.simulate_keystrokes("shift-end");
        cx.update(|_window, app| {
            assert_eq!(input.read(app).selected_range, 12..18);
        });

        // Step back onto the end of "hello world", then to the start of "world".
        cx.simulate_keystrokes("left");
        cx.simulate_keystrokes(word_left_key());
        cx.update(|_window, app| {
            assert_eq!(input.read(app).selected_range, 6..6);
        });
        cx.simulate_keystrokes(delete_word_backward_key());
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "world\nsecond");
            assert_eq!(input.selected_range, 0..0);
        });
    }

    #[gpui::test]
    fn select_word_extends_the_selection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx);
            input.set_text("hello world", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_keystrokes(select_word_left_key());
        cx.update(|_window, app| {
            assert_eq!(input.read(app).selected_range, 6..11);
        });
    }

    #[gpui::test]
    fn word_keys_run_in_insert_and_stay_out_of_normal(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).composer_vim(true);
            input.set_text("hello world", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        cx.simulate_keystrokes(word_left_key());
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.vim_mode(), Some(VimMode::Normal));
            // Normal mode sits on the last character, and the word key does not move it.
            assert_eq!(input.selected_range, 10..10);
        });

        cx.simulate_keystrokes("i");
        cx.simulate_keystrokes(word_left_key());
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.vim_mode(), Some(VimMode::Insert));
            assert_eq!(input.selected_range, 6..6);
        });
    }

    #[gpui::test]
    fn delete_to_line_start_removes_the_current_line_prefix(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx).multiline(4);
            input.set_text("keep\nremove me", cx);
            // Caret at the start of "me".
            input.selected_range = 12..12;
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.update(|window, app| {
            input.update(app, |input, cx| {
                input.delete_to_line_start(&DeleteToLineStart, window, cx);
            });
        });
        cx.update(|_window, app| {
            let input = input.read(app);
            assert_eq!(input.text_ref(), "keep\nme");
            assert_eq!(input.selected_range, 5..5);
        });
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn command_line_shortcuts_use_visible_rows(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let text = "alpha beta gamma delta ".repeat(12);
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).multiline(8);
            input.set_text(&text, cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_, _| InputHost {
            input: input.clone(),
        });
        let (start, end) = cx.update(|window, app| {
            window.focus(&input.read(app).focus_handle(app), app);
            let line = &input.read(app).last_layout.as_ref().unwrap().lines[0];
            let wrap = |n: usize| {
                let boundary = line.wrap_boundaries()[n];
                line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index
            };
            (wrap(0), wrap(1))
        });
        cx.update(|_, app| input.update(app, |input, cx| input.move_to(start + 2, cx)));
        cx.simulate_keystrokes("cmd-left cmd-left cmd-backspace");
        cx.update(|_, app| {
            assert_eq!(input.read(app).selected_range, start..start);
            assert_eq!(input.read(app).text_ref(), text);
        });
        cx.simulate_keystrokes("cmd-shift-right");
        cx.update(|_, app| assert_eq!(input.read(app).selected_range, start..end));
        cx.simulate_keystrokes("cmd-right cmd-backspace");
        cx.update(|_, app| {
            assert_eq!(
                input.read(app).text_ref(),
                format!("{}{}", &text[..start], &text[end..])
            )
        });
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn vertical_shortcuts_select_rows_paragraphs_and_document(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let mut input = TextInput::new("", cx).multiline(8).composer_vim(true);
            input.set_text("aaaaaaaaaa\na\naaaaaaaaaa\n\naaaaaaaaaa", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_, _| InputHost {
            input: input.clone(),
        });
        cx.update(|window, app| window.focus(&input.read(app).focus_handle(app), app));
        cx.simulate_keystrokes("i");
        cx.update(|_, app| input.update(app, |input, cx| input.move_to_offset(8, cx)));
        // Short and empty rows preserve the column; reversal preserves the anchor.
        for (key, heads) in [
            ("shift-down", [12, 21, 24, 33]),
            ("shift-up", [24, 21, 12, 8]),
        ] {
            for head in heads {
                cx.simulate_keystrokes(key);
                cx.update(|_, app| assert_eq!(input.read(app).selected_range, 8..head));
            }
        }
        for (key, range) in [
            ("alt-shift-down", 8..11),
            ("alt-shift-up", 8..8),
            ("alt-down", 10..10),
            ("alt-down", 12..12),
            ("alt-up", 11..11),
            ("cmd-shift-up", 0..11),
            ("cmd-shift-down", 0..35),
            ("cmd-up", 0..0),
            ("cmd-down", 35..35),
        ] {
            cx.simulate_keystrokes(key);
            cx.update(|_, app| assert_eq!(input.read(app).selected_range, range, "{key}"));
        }
    }

    #[gpui::test]
    fn a_pending_find_or_replace_reads_the_next_key_as_a_character(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let submitted = Rc::new(RefCell::new(Vec::<String>::new()));
        let leaves = Rc::new(Cell::new(0));
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            let submitted = submitted.clone();
            let leaves = leaves.clone();
            let mut input = TextInput::new("", cx)
                .composer_vim(true)
                .multiline(8)
                .on_enter(move |text, _window, _cx| submitted.borrow_mut().push(text))
                .on_vim_leave(move |_window, _cx| leaves.set(leaves.get() + 1));
            input.set_text("ab xyz", cx);
            input
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));
        let state = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| {
                let input = input.read(app);
                (
                    input.text(),
                    input.selected_range.start,
                    input.key_context(),
                    input.vim_mode(),
                )
            })
        };

        // While a key is awaited the Normal bindings are off, so `x` is the
        // target rather than a delete.
        cx.simulate_keystrokes("0 f");
        assert!(state(cx).2.ends_with("editor_vim_mode = waiting"));
        cx.simulate_keystrokes("x");
        let (text, cursor, context, _) = state(cx);
        assert_eq!((text.as_str(), cursor), ("ab xyz", 3));
        assert!(context.ends_with("editor_vim_mode = normal"));

        // `r` takes any typed character, Space and Option characters too.
        cx.simulate_keystrokes("r space");
        assert_eq!(state(cx).0, "ab  yz");
        cx.simulate_keystrokes("r é");
        assert_eq!(state(cx).0, "ab éyz");

        // Enter or a motion key cancels the pending command; Enter does not
        // send while a key is awaited.
        cx.simulate_keystrokes("t enter");
        let (text, cursor, context, _) = state(cx);
        assert_eq!((text.as_str(), cursor), ("ab éyz", 3));
        assert!(context.ends_with("editor_vim_mode = normal"));
        assert!(submitted.borrow().is_empty());
        cx.simulate_keystrokes("f left");
        assert_eq!(state(cx).1, 3);

        // Escape drops only the pending key: Visual survives and the
        // composer does not ask to be left.
        cx.simulate_keystrokes("v f escape");
        assert_eq!(state(cx).3, Some(VimMode::Visual));
        assert_eq!(leaves.get(), 0);
        cx.simulate_keystrokes("escape escape");
        assert_eq!(state(cx).3, Some(VimMode::Normal));
        assert_eq!(leaves.get(), 1);
    }

    /// A case recorded from Neovim by `scripts/record-vim-cases.lua`; `ˇ`
    /// in `text` marks the cursor.
    #[derive(serde::Deserialize)]
    struct NeovimCase {
        text: String,
        keys: String,
        expect: NeovimState,
    }

    #[derive(serde::Deserialize)]
    struct NeovimState {
        mode: String,
        text: String,
        cursor: usize,
        anchor: Option<usize>,
        register: String,
        register_linewise: bool,
    }

    /// Vim key notation as the keystrokes GPUI types for it.
    fn keystrokes_for_vim_keys(keys: &str) -> String {
        let mut strokes = Vec::new();
        let mut rest = keys;
        while let Some(character) = rest.chars().next() {
            if let Some(name) = rest
                .strip_prefix('<')
                .and_then(|after| after.split_once('>'))
                .map(|(name, _)| name)
            {
                strokes.push(match name {
                    "Esc" => "escape".to_owned(),
                    "CR" => "enter".to_owned(),
                    "BS" => "backspace".to_owned(),
                    "Tab" => "tab".to_owned(),
                    control => format!(
                        "ctrl-{}",
                        control
                            .strip_prefix("C-")
                            .unwrap_or_else(|| panic!("unknown key <{name}>"))
                    ),
                });
                rest = &rest[name.len() + 2..];
                continue;
            }
            strokes.push(match character {
                ' ' => "space".to_owned(),
                character => character.to_string(),
            });
            rest = &rest[character.len_utf8()..];
        }
        strokes.join(" ")
    }

    fn with_cursor(text: &str, cursor: usize) -> String {
        format!("{}ˇ{}", &text[..cursor], &text[cursor..])
    }

    /// Every recorded case through the real composer keymap, compared with
    /// what Neovim did: mode, text, cursor or selection, and the unnamed
    /// register. Re-record with `just vim-cases` after adding a case.
    #[gpui::test]
    fn composer_vim_matches_recorded_neovim_behavior(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let cases: Vec<NeovimCase> =
            serde_json::from_str(include_str!("text_input/vim_neovim_cases.json"))
                .expect("recorded Neovim cases");
        let input = cx.new(|cx| {
            crate::desktop::register_key_bindings(cx);
            TextInput::new("", cx).composer_vim(true).multiline(8)
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| InputHost {
            input: input.clone(),
        });
        cx.simulate_resize(gpui::size(px(500.), px(240.)));
        let focus = cx.update(|_window, app| input.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&focus, app));

        let mut failures = Vec::new();
        for case in &cases {
            let cursor = case.text.find('ˇ').expect("cursor marker");
            let text = case.text.replacen('ˇ', "", 1);
            input.update(cx, |input, cx| {
                input.set_text(&text, cx);
                input.vim = Some(VimState::at(&input.content, cursor));
                input.apply_vim_selection();
            });
            cx.simulate_keystrokes(&keystrokes_for_vim_keys(&case.keys));

            let expect = &case.expect;
            let (mode, actual_text, selection, reversed, register) = cx.update(|_window, app| {
                let input = input.read(app);
                let vim = input.vim.as_ref().expect("composer Vim");
                let mode = match (vim.mode(), vim.status().visual_linewise) {
                    (VimMode::Normal, _) => "normal",
                    (VimMode::Insert, _) => "insert",
                    (VimMode::Visual, false) => "visual",
                    (VimMode::Visual, true) => "visual_line",
                    (VimMode::Disabled, _) => "disabled",
                };
                (
                    mode,
                    input.content.to_string(),
                    input.selected_range.clone(),
                    input.selection_reversed,
                    vim.unnamed_register().cloned(),
                )
            });
            let expected_selection = match (expect.mode.as_str(), expect.anchor) {
                ("visual", Some(anchor)) => {
                    let far = anchor.max(expect.cursor);
                    let end = expect.text[far..]
                        .graphemes(true)
                        .next()
                        .map_or(far, |grapheme| far + grapheme.len());
                    anchor.min(expect.cursor)..end
                }
                ("visual_line", Some(anchor)) => {
                    let first = expect.text[..anchor.min(expect.cursor)]
                        .rfind('\n')
                        .map_or(0, |newline| newline + 1);
                    let far = anchor.max(expect.cursor);
                    let last = expect.text[far..]
                        .find('\n')
                        .map_or(expect.text.len(), |newline| far + newline + 1);
                    first..last
                }
                _ => expect.cursor..expect.cursor,
            };
            let expected_register = (!expect.register.is_empty()).then_some((
                expect.register.as_str(),
                if expect.register_linewise {
                    vim::RegisterKind::Linewise
                } else {
                    vim::RegisterKind::Characterwise
                },
            ));
            let actual_register = register
                .as_ref()
                .filter(|register| !register.text.is_empty())
                .map(|register| (register.text.as_str(), register.kind));
            let visual = expect.mode.starts_with("visual");
            if mode != expect.mode
                || actual_text != expect.text
                || selection != expected_selection
                || (visual && reversed != (expect.cursor < expect.anchor.unwrap_or_default()))
                || actual_register != expected_register
            {
                failures.push(format!(
                    "{:?} on {:?}\n    Neovim: {} {:?} {:?} register {:?}\n    Maple:  {} {:?} {:?} register {:?}",
                    case.keys,
                    case.text,
                    expect.mode,
                    with_cursor(&expect.text, expect.cursor),
                    expected_selection,
                    expected_register,
                    mode,
                    with_cursor(&actual_text, selection.start.min(actual_text.len())),
                    selection,
                    actual_register,
                ));
            }
            // Leave Insert or Visual so the next case starts from Normal.
            cx.simulate_keystrokes("escape escape");
        }
        assert!(
            failures.is_empty(),
            "{} of {} cases differ from Neovim:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
    }
}

#[cfg(test)]
#[gpui::test]
fn localized_placeholder_follows_language_without_replacing_text(cx: &mut gpui::TestAppContext) {
    let _locale = super::i18n::TestLocalizationGuard::enable();
    let input = cx.new(|cx| TextInput::localized("settings-account-current-password", cx));
    input.update(cx, |input, cx| input.set_text("typed value", cx));
    for (locale, expected) in [
        ("en", "Current password"),
        ("es", "Contraseña actual"),
        ("de", "Aktuelles Passwort"),
        ("ko", "현재 비밀번호"),
        ("en", "Current password"),
    ] {
        super::i18n::apply_preference(Some(locale));
        input.update(cx, |input, _| {
            assert_eq!(input.placeholder().as_ref(), expected);
            assert_eq!(input.text(), "typed value");
        });
    }
}

#[cfg(test)]
#[gpui::test]
fn native_edit_menu_locale_switch_keeps_selection_and_clipboard_actions(
    cx: &mut gpui::TestAppContext,
) {
    let _locale = super::i18n::TestLocalizationGuard::enable();
    let (input, cx) = cx.add_window_view(|_, cx| TextInput::new("", cx));
    input.update(cx, |input, cx| {
        input.set_text("user-owned text", cx);
        input.selected_range = 0..10;
    });
    for locale in ["es", "de", "ko", "en", "es"] {
        super::i18n::apply_preference(Some(locale));
        cx.update(|window, app| {
            input.update(app, |input, cx| {
                input.popup.open(gpui::point(px(20.), px(20.)), cx);
                assert!(input.render_context_menu(window, cx).is_some());
                assert_eq!(input.text_ref(), "user-owned text");
                assert_eq!(input.selected_range, 0..10);
                input.copy(&Copy, window, cx);
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("user-owned")
                );
            })
        });
    }
}
