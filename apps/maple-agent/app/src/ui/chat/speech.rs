//! Voice input and output for the chat screen: microphone capture that
//! uses TinyASR or Whisper, and text-to-speech playback of messages.

use crate::ui::motion::HoverBg as _;
use std::sync::Arc;

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

use crate::ui::i18n::{UiText, tr};

use super::{ChatScreen, SpeechState, composer_policy::SubmitTrigger};
use crate::ui::icons::{icon, spinner};
use crate::ui::theme;

// Only send the draft the user saw when pressing the arrow. A change
// during finalization (especially a slow Whisper response) leaves it editable.
#[derive(PartialEq)]
pub(super) struct DictationSend {
    op_id: u64,
    trigger: SubmitTrigger,
    draft: String,
    attachments: Vec<u64>,
    project: Option<String>,
    run: Option<String>,
}

impl ChatScreen {
    fn dictation_op_id(&self) -> Option<u64> {
        self.composer_view
            .dictation_session
            .as_ref()
            .map(|session| session.op_id)
    }

    fn reset_recording(&mut self) {
        self.recording_starting = false;
        self.dictation_downloading = false;
        self.recording = false;
        self.transcribing = false;
        self.composer_view.recording_since = None;
        self.local_stop = None;
    }

    pub(super) fn current_dictation(&self) -> Option<u64> {
        let session = self.composer_view.dictation_session.as_ref()?;
        (session.origin_session == self.sidebar_selection()
            && session.origin_queue_edit.as_deref()
                == self.queue_edit.as_ref().map(|edit| edit.queue_id.as_str()))
        .then_some(session.op_id)
    }

    fn dictation_send_target(
        &self,
        trigger: SubmitTrigger,
        cx: &gpui::App,
    ) -> Option<DictationSend> {
        Some(DictationSend {
            op_id: self.current_dictation()?,
            trigger,
            draft: self.composer.as_ref()?.read(cx).text(),
            attachments: self.draft_attachments.iter().map(|a| a.id).collect(),
            project: self.project_root.clone(),
            run: self
                .selected_session
                .as_ref()
                .and_then(|id| self.active_runs.get(id))
                .cloned(),
        })
    }

    pub(super) fn stop_and_send(&mut self, op_id: u64, cx: &mut Context<Self>) {
        self.finish_and_submit(op_id, SubmitTrigger::PrimaryButton, cx);
    }

    pub(super) fn finish_and_submit(
        &mut self,
        op_id: u64,
        trigger: SubmitTrigger,
        cx: &mut Context<Self>,
    ) {
        if self.recording && self.current_dictation() == Some(op_id) {
            self.composer_view.dictation_send = self.dictation_send_target(trigger, cx);
            self.finish_recording(cx);
        }
    }

    pub(super) fn preview_dictation(&mut self, op_id: u64, text: &str, cx: &mut Context<Self>) {
        if self.current_dictation() == Some(op_id)
            && let Some(composer) = self.composer.clone()
        {
            composer.update(cx, |input, cx| input.update_dictation(text, false, cx));
        }
    }

    pub(super) fn complete_dictation(
        &mut self,
        op_id: u64,
        result: Result<String, UiText>,
        cx: &mut Context<Self>,
    ) {
        if self.dictation_op_id() != Some(op_id) {
            return;
        }
        self.reset_recording();
        let send = self.composer_view.dictation_send.take().filter(|target| {
            self.dictation_send_target(target.trigger, cx).as_ref() == Some(target)
                && self
                    .composer
                    .as_ref()
                    .is_some_and(|c| !c.read(cx).dictation_edit_in_progress())
        });
        let same_target = self.current_dictation().is_some();
        let session = self.composer_view.dictation_session.take();
        if same_target
            && !result.as_ref().is_ok_and(|text| !text.trim().is_empty())
            && let Some(composer) = self.composer.clone()
        {
            composer.update(cx, |input, cx| input.discard_dictation(cx));
        }
        match result {
            Ok(text) if text.trim().is_empty() => self.notice = Some(UiText::key("chat-no-speech")),
            Ok(text) => {
                self.insert_transcript_for_session(session.as_ref(), &text, cx);
                if let Some(target) = send
                    && let Some(text) = self.composer_text(cx)
                {
                    self.send_text_with_trigger(text, target.trigger, cx);
                }
            }
            Err(message) => self.notice = Some(message),
        }
    }

    pub(super) fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        if self.local_stop.is_none() && (self.recording || self.recording_starting) {
            self.audio.cancel_recording();
        }
        self.reset_recording();
        self.composer_view.dictation_session = None;
        self.composer_view.dictation_send = None;
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| input.discard_dictation(cx));
        }
        cx.notify();
    }

    // ----- Voice: microphone to editable draft -----

    /// Mic button: start a recording, or stop it and transcribe.
    pub(super) fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        if self.transcribing || self.recording_starting {
            return;
        }
        if self.recording {
            self.finish_recording(cx);
        } else {
            self.begin_recording(cx);
        }
    }

    fn begin_recording(&mut self, cx: &mut Context<Self>) {
        self.stop_speech(cx);
        self.notice = None;
        self.recording_starting = true;
        self.composer_view.dictation_op_seq = self.composer_view.dictation_op_seq.wrapping_add(1);
        let session = super::action_intents::DictationSession {
            op_id: self.composer_view.dictation_op_seq,
            origin_session: self.sidebar_selection(),
            origin_queue_edit: self.queue_edit.as_ref().map(|edit| edit.queue_id.clone()),
        };
        self.composer_view.dictation_session = Some(session.clone());
        if !self.whisper_dictation {
            self.begin_local_dictation(session, cx);
            return;
        }
        let audio = Arc::clone(&self.audio);
        let bridge = cx.spawn(async move |this, cx| {
            if this.read_with(cx, |this, _| this.dictation_op_id()).ok()
                != Some(Some(session.op_id))
            {
                return;
            }
            let result = audio.start_recording().await;
            this.update(cx, |this, cx| {
                if this.dictation_op_id() != Some(session.op_id) {
                    return;
                }
                this.recording_starting = false;
                match result {
                    Ok(()) => {
                        this.recording = true;
                        this.composer_view.recording_since = Some(crate::ui::motion::now());
                    }
                    Err(message) => {
                        this.composer_view.dictation_session = None;
                        this.composer_view.recording_since = None;
                        this.notice = Some(message.into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    fn begin_local_dictation(
        &mut self,
        session: super::action_intents::DictationSession,
        cx: &mut Context<Self>,
    ) {
        use crate::audio::local::{self, Error, Outcome, Progress};
        let (stop, receiver) = std::sync::mpsc::channel();
        let (preview, mut updates) = tokio::sync::watch::channel(Progress::Preparing);
        self.local_stop = Some(stop);
        cx.notify();
        let backend = self.backend.clone();
        let bridge = cx.spawn(async move |this, cx| {
            let worker = backend.spawn(local::dictate(receiver, preview));
            while updates.changed().await.is_ok() {
                let update = updates.borrow_and_update().clone();
                this.update(cx, |this, cx| {
                    if this.local_stop.is_none()
                        || this.transcribing
                        || this.dictation_op_id() != Some(session.op_id)
                    {
                        return;
                    }
                    let Progress::Listening(text) = update else {
                        this.dictation_downloading = matches!(update, Progress::Downloading);
                        cx.notify();
                        return;
                    };
                    if this.recording_starting {
                        this.recording_starting = false;
                        this.recording = true;
                        this.composer_view.recording_since = Some(crate::ui::motion::now());
                    }
                    this.preview_dictation(session.op_id, &text, cx);
                    cx.notify();
                })
                .ok();
            }
            let result = worker.await.unwrap_or(Err(Error::Model));
            this.update(cx, |this, cx| {
                let outcome = match result {
                    Ok(Outcome::Installed) => Err(UiText::key("chat-dictation-ready")),
                    Ok(Outcome::Transcript(text)) => Ok(text),
                    Err(Error::Model) => Err(UiText::key("chat-dictation-failed")),
                    Err(Error::Microphone(message)) => Err(message.into()),
                    Err(Error::Cancelled) => Err(UiText::key("chat-transcription-cancelled")),
                };
                this.complete_dictation(session.op_id, outcome, cx);
                cx.notify();
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    fn finish_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = false;
        self.composer_view.recording_since = None;
        self.transcribing = true;
        if let Some(stop) = &self.local_stop {
            let _ = stop.send(());
            cx.notify();
            return;
        }
        let session = self.composer_view.dictation_session.clone();
        cx.notify();
        let audio = Arc::clone(&self.audio);
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let bridge = cx.spawn(async move |this, cx| {
            let result = match audio.stop_recording().await {
                Ok(wav) => {
                    let task_backend = backend.clone();
                    crate::ui::task::completion(
                        backend
                            .spawn(
                                async move { task_backend.transcribe_audio(&user_id, wav).await },
                            )
                            .await,
                        "chat-transcription-cancelled",
                    )
                }
                Err(message) => Err(crate::ui::task::Failure::Backend(message)),
            };
            this.update(cx, |this, cx| {
                if let Some(session) = session {
                    this.complete_dictation(session.op_id, result.map_err(Into::into), cx);
                }
                cx.notify();
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    /// Schedule one 1-second repaint while recording so the listening elapsed
    /// counter stays live without polling when idle.
    pub(super) fn schedule_recording_tick(&self, cx: &mut Context<Self>) {
        if self.composer_view.recording_tick_pending.replace(true) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
            this.update(cx, |this, cx| {
                this.composer_view.recording_tick_pending.set(false);
                if this.recording {
                    cx.notify();
                }
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, task);
    }

    /// Append a transcript to the originating task/draft where dictation began
    /// so switching tasks mid-recording never pollutes another task's composer.
    pub(super) fn insert_transcript_for_session(
        &mut self,
        session: Option<&super::action_intents::DictationSession>,
        transcript: &str,
        cx: &mut Context<Self>,
    ) {
        let same_target = match session {
            Some(origin) => {
                origin.origin_session == self.sidebar_selection()
                    && origin.origin_queue_edit
                        == self.queue_edit.as_ref().map(|edit| edit.queue_id.clone())
            }
            None => true,
        };
        if same_target {
            let Some(composer) = self.composer.clone() else {
                return;
            };
            composer.update(cx, |input, cx| input.update_dictation(transcript, true, cx));
            return;
        }
        // If dictation began inside a queue edit that was since cancelled or
        // submitted, do not overwrite an unrelated task draft.
        if session
            .and_then(|origin| origin.origin_queue_edit.as_ref())
            .is_some()
        {
            return;
        }
        // User switched tasks while dictating: append directly to the
        // originating task's stored draft instead of clobbering the currently
        // visible composer.
        let origin_target = match session.and_then(|origin| origin.origin_session.as_ref()) {
            Some(session_id) => crate::settings::ComposerDraftTarget::Session {
                id: session_id.clone(),
            },
            None => crate::settings::ComposerDraftTarget::NewTask,
        };
        let existing = self
            .composer_drafts
            .get(&origin_target)
            .map(String::as_str)
            .unwrap_or("");
        let trimmed = existing.trim_end();
        let updated = if trimmed.is_empty() {
            transcript.to_string()
        } else {
            format!("{trimmed} {transcript}")
        };
        self.set_composer_draft(origin_target, &updated, false);
    }

    // ----- Voice: text-to-speech -----

    /// Speak button: read a message aloud, or stop when it is the one
    /// already playing.
    fn toggle_speech(&mut self, item_id: String, text: String, cx: &mut Context<Self>) {
        if self
            .speech
            .as_ref()
            .is_some_and(|speech| speech.item_id == item_id)
        {
            self.stop_speech(cx);
            return;
        }
        self.speak(item_id, text, cx);
    }

    pub(super) fn stop_speech(&mut self, cx: &mut Context<Self>) {
        self.speech_generation += 1;
        self.audio.stop_playback(self.speech_generation);
        if self.speech.take().is_some() {
            cx.notify();
        }
    }

    /// Synthesize `text` chunk by chunk and queue each one as it lands,
    /// so playback starts after the first chunk instead of the last.
    fn speak(&mut self, item_id: String, text: String, cx: &mut Context<Self>) {
        self.stop_speech(cx);
        let chunks = speech_chunks(&text);
        if chunks.is_empty() {
            self.notice = Some(UiText::key("chat-nothing-to-read"));
            cx.notify();
            return;
        }
        let generation = self.speech_generation;
        self.speech = Some(SpeechState {
            item_id,
            playing: false,
        });
        self.notice = None;
        cx.notify();

        let audio = Arc::clone(&self.audio);
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let voice = self.tts_voice.clone();
        let speed = self.tts_speed;
        let bridge = cx.spawn(async move |this, cx| {
            let is_current = |this: &gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
                this.read_with(cx, |this, _| this.speech_generation == generation)
                    .unwrap_or(false)
            };
            for (ix, chunk) in chunks.into_iter().enumerate() {
                let task_backend = backend.clone();
                let user_id = user_id.clone();
                let voice = voice.clone();
                let synthesized = crate::ui::task::completion(
                    backend
                        .spawn(async move {
                            task_backend
                                .synthesize_speech(&user_id, chunk, voice, speed)
                                .await
                        })
                        .await,
                    "chat-speech-cancelled",
                );
                if !is_current(&this, cx) {
                    return;
                }
                let played = match synthesized {
                    Ok(wav) => audio
                        .play(generation, wav)
                        .await
                        .map_err(crate::ui::task::Failure::Backend),
                    Err(message) => Err(message),
                };
                if let Err(message) = played {
                    log::warn!("speech chunk {} failed: {message:?}", ix + 1);
                    this.update(cx, |this, cx| {
                        if this.speech_generation == generation {
                            this.speech = None;
                            this.notice = Some(message.into());
                            cx.notify();
                        }
                    })
                    .ok();
                    return;
                }
                if ix == 0 {
                    this.update(cx, |this, cx| {
                        if let Some(speech) = this.speech.as_mut()
                            && this.speech_generation == generation
                        {
                            speech.playing = true;
                            cx.notify();
                        }
                    })
                    .ok();
                }
            }
            audio.await_idle(generation).await;
            this.update(cx, |this, cx| {
                if this.speech_generation == generation && this.speech.take().is_some() {
                    cx.notify();
                }
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }
}

/// Hover-revealed button that reads one message aloud; stays visible and
/// turns into Stop while that message plays.
pub(super) fn speak_message_button(
    item_id: &str,
    group: &SharedString,
    text: SharedString,
    speech: Option<&SpeechState>,
    chat: gpui::WeakEntity<ChatScreen>,
) -> crate::ui::motion::HoverBackground {
    let item_id = item_id.to_string();
    let (glyph, label) = match speech {
        None => (
            icon("volume-2", px(12.), theme::text_secondary()).into_any_element(),
            tr("chat-speak"),
        ),
        Some(SpeechState { playing: false, .. }) => (
            spinner(
                &format!("speak-{item_id}"),
                px(12.),
                theme::text_secondary(),
            ),
            tr("chat-preparing"),
        ),
        Some(SpeechState { playing: true, .. }) => (
            icon("square", px(12.), theme::text_secondary()).into_any_element(),
            tr("chat-stop"),
        ),
    };
    let active = speech.is_some();
    div()
        .id(SharedString::from(format!("speak-message-{item_id}")))
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded(theme::RADIUS_SM)
        .text_xs()
        .text_color(gpui::rgb(theme::text_muted()))
        .opacity(if active { 1. } else { 0. })
        .group_hover(group.clone(), |style| style.opacity(1.))
        .hover_bg(gpui::rgb(theme::bg_elevated()))
        .hover(|style| {
            style
                .text_color(gpui::rgb(theme::text_secondary()))
                .cursor_pointer()
        })
        .on_click(move |_event, _window, cx: &mut gpui::App| {
            cx.stop_propagation();
            let item_id = item_id.clone();
            let text = text.clone();
            chat.update(cx, |chat, cx| {
                chat.toggle_speech(item_id, text.to_string(), cx)
            })
            .ok();
        })
        .child(glyph)
        .child(label)
}

/// Longest chunk sent to text-to-speech, in words. Mirrors the Maple web
/// app; the model handles short passages best.
const SPEECH_CHUNK_MAX_WORDS: usize = 300;

/// Split markdown into plain-text chunks for text-to-speech: fenced code
/// and rules are dropped, inline markup is stripped, and paragraphs are
/// grouped up to [`SPEECH_CHUNK_MAX_WORDS`].
pub(crate) fn speech_chunks(text: &str) -> Vec<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let is_rule = compact.len() >= 3
            && (compact.chars().all(|c| c == '-')
                || compact.chars().all(|c| c == '*')
                || compact.chars().all(|c| c == '_'));
        let spoken = if is_rule {
            String::new()
        } else {
            strip_inline_markdown(trimmed)
        };
        if spoken.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&spoken);
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut chunk = String::new();
    let mut chunk_words = 0;
    for paragraph in paragraphs {
        let words = paragraph.split_whitespace().count();
        if chunk_words > 0 && chunk_words + words > SPEECH_CHUNK_MAX_WORDS {
            chunks.push(std::mem::take(&mut chunk));
            chunk_words = 0;
        }
        if words > SPEECH_CHUNK_MAX_WORDS {
            // One very long paragraph: split by sentence-ish boundaries.
            let mut piece = String::new();
            let mut piece_words = 0;
            for word in paragraph.split_whitespace() {
                if !piece.is_empty() {
                    piece.push(' ');
                }
                piece.push_str(word);
                piece_words += 1;
                let ends_sentence = word.ends_with(['.', '!', '?', ';', ':']);
                if piece_words >= SPEECH_CHUNK_MAX_WORDS
                    || (piece_words >= SPEECH_CHUNK_MAX_WORDS / 2 && ends_sentence)
                {
                    chunks.push(std::mem::take(&mut piece));
                    piece_words = 0;
                }
            }
            if !piece.is_empty() {
                chunk = piece;
                chunk_words = piece_words;
            }
            continue;
        }
        if !chunk.is_empty() {
            chunk.push(' ');
        }
        chunk.push_str(&paragraph);
        chunk_words += words;
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    split_first_chunk(chunks)
}

/// Words in the opening chunk before the first sentence end that closes
/// it. Synthesis takes seconds per chunk, so a short opener starts
/// playback sooner while the rest is still on the way.
const SPEECH_FIRST_CHUNK_WORDS: usize = 40;

fn split_first_chunk(mut chunks: Vec<String>) -> Vec<String> {
    let Some(first) = chunks.first() else {
        return chunks;
    };
    let words: Vec<&str> = first.split_whitespace().collect();
    if words.len() <= SPEECH_FIRST_CHUNK_WORDS * 2 {
        return chunks;
    }
    let Some(split_at) = words
        .iter()
        .enumerate()
        .skip(SPEECH_FIRST_CHUNK_WORDS)
        .take(SPEECH_FIRST_CHUNK_WORDS)
        .find(|(_, word)| word.ends_with(['.', '!', '?', ';', ':']))
        .map(|(ix, _)| ix + 1)
    else {
        return chunks;
    };
    let opener = words[..split_at].join(" ");
    let rest = words[split_at..].join(" ");
    chunks[0] = rest;
    chunks.insert(0, opener);
    chunks
}

/// Drop heading marks, list markers, emphasis, inline code ticks, and
/// link targets from one markdown line.
fn strip_inline_markdown(line: &str) -> String {
    let mut rest = line.trim_start_matches('#').trim_start();
    rest = rest.trim_start_matches('>').trim_start();
    if let Some(stripped) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        rest = stripped;
    } else if let Some(dot) = rest.find(". ")
        && dot <= 3
        && rest[..dot].chars().all(|c| c.is_ascii_digit())
    {
        rest = &rest[dot + 2..];
    }
    if let Some(stripped) = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
    {
        rest = stripped;
    }

    // Links: keep the label, drop the target. Images: drop entirely.
    let mut out = String::with_capacity(rest.len());
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '!' if chars.peek() == Some(&'[') => {
                let tail: String = chars.clone().skip(1).collect();
                if let Some((_, skip)) = link_span(&tail) {
                    // The `[` and the span behind it.
                    for _ in 0..=skip {
                        chars.next();
                    }
                }
            }
            '[' => {
                let tail: String = chars.clone().collect();
                match link_span(&tail) {
                    Some((label, skip)) => {
                        out.push_str(label);
                        for _ in 0..skip {
                            chars.next();
                        }
                    }
                    None => out.push(c),
                }
            }
            '*' | '_' | '`' | '~' => {}
            _ => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A link `label](target)` at the start of `tail` (the text after `[`):
/// the label and the number of characters through the closing `)`. The
/// count is in characters, since the caller advances a char iterator.
/// `None` when the first `]` is not followed by `(`, so an unrelated
/// bracket pair earlier in the line is left alone.
fn link_span(tail: &str) -> Option<(&str, usize)> {
    let close = tail.find(']')?;
    let rest = &tail[close..];
    if !rest.starts_with("](") {
        return None;
    }
    let end = rest.find(')')?;
    Some((&tail[..close], tail[..close + end + 1].chars().count()))
}

#[cfg(test)]
mod speech_tests {
    use super::*;

    #[test]
    fn chunks_drop_code_and_markup() {
        let text = "# Title\n\nSee [the docs](https://x.y) for **bold** `code`.\n\n```rs\nfn x() {}\n```\n\n---\n\n- item one\n1. item two\n![alt](img.png)";
        assert_eq!(
            speech_chunks(text),
            vec!["Title See the docs for bold code. item one item two".to_string()]
        );
    }

    #[test]
    fn links_strip_by_character_not_byte() {
        assert_eq!(strip_inline_markdown("[café](x) rest"), "café rest");
        assert_eq!(strip_inline_markdown("![ünï](p.png) after"), "after");
        assert_eq!(
            strip_inline_markdown("see [naïve](https://x.y/ü)!"),
            "see naïve!"
        );
    }

    #[test]
    fn unrelated_brackets_are_not_links() {
        assert_eq!(strip_inline_markdown("a [b] c [d](e) f"), "a [b] c d f");
        assert_eq!(
            strip_inline_markdown("see [x] then (y)"),
            "see [x] then (y)"
        );
        assert_eq!(strip_inline_markdown("![alt] no link"), "[alt] no link");
    }

    #[test]
    fn chunks_group_paragraphs_up_to_the_word_cap() {
        let paragraph = "word ".repeat(200).trim().to_string();
        let text = format!("{paragraph}\n\n{paragraph}\n\n{paragraph}");
        let chunks = speech_chunks(&text);
        // No sentence end in the opener, so it is not split off.
        assert_eq!(chunks.len(), 3);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.split_whitespace().count() == 200)
        );
    }

    #[test]
    fn a_short_opener_is_split_off_at_a_sentence() {
        let sentence = "one two three four five six seven eight nine ten. ";
        let chunks = speech_chunks(&sentence.repeat(12));
        assert_eq!(chunks[0].split_whitespace().count(), 50);
        assert!(chunks[0].ends_with("ten."));
        assert_eq!(chunks[1].split_whitespace().count(), 70);
    }

    #[test]
    fn a_long_paragraph_splits_at_sentences() {
        let sentence = "one two three four five six seven eight nine ten. ";
        let text = sentence.repeat(50);
        let chunks = speech_chunks(&text);
        assert!(chunks.len() >= 2);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.split_whitespace().count() <= SPEECH_CHUNK_MAX_WORDS)
        );
        assert!(chunks.iter().all(|chunk| chunk.ends_with('.')));
    }

    #[test]
    fn blank_text_has_no_chunks() {
        assert!(speech_chunks("```\ncode only\n```").is_empty());
        assert!(speech_chunks("   \n\n").is_empty());
    }
}
