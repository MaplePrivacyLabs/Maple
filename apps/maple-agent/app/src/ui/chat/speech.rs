//! Voice input and output for the chat screen: microphone capture that
//! routes through Whisper, and text-to-speech playback of messages.

use crate::ui::motion::HoverBg as _;
use std::sync::Arc;

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

use crate::ui::i18n::{UiText, tr};

use super::{ChatScreen, SpeechState};
use crate::ui::icons::{icon, spinner};
use crate::ui::theme;

impl ChatScreen {
    // ----- Voice: microphone to Whisper -----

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
            origin_session: self.selected_session.clone(),
            origin_queue_edit: self.queue_edit.as_ref().map(|edit| edit.queue_id.clone()),
        };
        self.composer_view.dictation_session = Some(session.clone());
        let audio = Arc::clone(&self.audio);
        let bridge = cx.spawn(async move |this, cx| {
            let result = audio.start_recording().await;
            this.update(cx, |this, cx| {
                this.recording_starting = false;
                let still_current = this
                    .composer_view
                    .dictation_session
                    .as_ref()
                    .is_some_and(|active| active.op_id == session.op_id);
                if !still_current {
                    return;
                }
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

    fn finish_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = false;
        self.composer_view.recording_since = None;
        self.transcribing = true;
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
                this.transcribing = false;
                if this
                    .composer_view
                    .dictation_session
                    .as_ref()
                    .map(|active| active.op_id)
                    == session.as_ref().map(|active| active.op_id)
                {
                    this.composer_view.dictation_session = None;
                }
                match result {
                    Ok(text) if text.is_empty() => {
                        this.notice = Some(UiText::key("chat-no-speech"));
                    }
                    Ok(text) => this.insert_transcript_for_session(session.as_ref(), &text, cx),
                    Err(message) => this.notice = Some(message.into()),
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
                origin.origin_session == self.selected_session
                    && origin.origin_queue_edit
                        == self.queue_edit.as_ref().map(|edit| edit.queue_id.clone())
            }
            None => true,
        };
        if same_target {
            let Some(composer) = self.composer.clone() else {
                return;
            };
            composer.update(cx, |input, cx| {
                let current = input.text_ref().trim_end().to_string();
                let text = if current.is_empty() {
                    transcript.to_string()
                } else {
                    format!("{current} {transcript}")
                };
                input.set_text(&text, cx);
            });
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
        let chunks = maple_work_voice::speech_chunks(&text);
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
