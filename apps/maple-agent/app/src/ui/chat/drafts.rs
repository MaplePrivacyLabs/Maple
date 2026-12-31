//! Per-session and new-chat composer text drafts, owned by the viewing
//! desktop. Switching chats reads and writes only in-memory state so it never
//! waits on IPC or disk; persistence to the local controller store runs
//! asynchronously in the background for restart recovery.

use super::*;
use crate::settings::{ComposerDraftKey, ComposerDraftTarget, ComposerDrafts};

impl ChatScreen {
    pub(super) fn computer_draft_key(&self, target: ComposerDraftTarget) -> ComposerDraftKey {
        ComposerDraftKey {
            computer: self.backend.remote_host().map(str::to_owned),
            target,
        }
    }

    /// Which draft slot the composer currently represents. Mirrors
    /// [`Self::sidebar_selection`], so clicking another task switches the
    /// composer immediately before its snapshot lands.
    pub(super) fn active_draft_target(&self) -> ComposerDraftTarget {
        match self.sidebar_selection() {
            Some(id) => ComposerDraftTarget::Session { id },
            None => ComposerDraftTarget::NewTask,
        }
    }

    /// Hydrate this computer's drafts from the controller's local account
    /// settings without blocking startup or overwriting live typing.
    pub(super) fn load_composer_drafts(&mut self, cx: &mut Context<Self>) {
        if let Some(drafts) = crate::settings::cached_composer_drafts(&self.user_id) {
            self.install_loaded_composer_drafts(drafts, cx);
            return;
        }
        let backend = self.backend.clone();
        let user = self.user_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<ComposerDrafts>("get_composer_drafts", (&user,))
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            |this, result, cx| match result {
                Ok(loaded) => {
                    let installed =
                        crate::settings::install_composer_drafts(this.user_id.clone(), loaded);
                    this.install_loaded_composer_drafts(installed, cx);
                }
                Err(error) => {
                    log::debug!("Could not load saved composer drafts: {error:?}");
                }
            },
        );
    }

    pub(super) fn install_loaded_composer_drafts(
        &mut self,
        drafts: ComposerDrafts,
        cx: &mut Context<Self>,
    ) {
        let computer = self.backend.remote_host();
        for (target, text) in drafts.entries_for_computer(computer) {
            if !self.edited_composer_drafts.contains(&target) {
                self.composer_drafts.insert(target, text);
            }
        }
        self.composer_drafts_loaded = true;
        // Propagate any edits made before the cold load finished.
        let edited: Vec<_> = self.edited_composer_drafts.iter().cloned().collect();
        for target in edited {
            let text = self.composer_drafts.get(&target).cloned();
            crate::settings::stage_composer_draft(
                self.backend.clone(),
                self.user_id.clone(),
                self.computer_draft_key(target),
                text,
                false,
            );
        }
        crate::settings::flush_composer_drafts_in_background();

        let current = self.composer_draft_target.clone();
        if !self.edited_composer_drafts.contains(&current)
            && self.queue_edit.is_none()
            && self.pending_first_send.is_none()
            && let Some(text) = self.composer_drafts.get(&current).cloned()
            && let Some(composer) = self.composer.clone()
            && composer.read(cx).text_ref().is_empty()
        {
            composer.update(cx, |input, cx| input.set_text(&text, cx));
            self.composer_changed(&composer, cx);
        }
    }

    /// Record live composer edits for the currently active target. Skipped
    /// while editing a queued message so the queued text never replaces the
    /// session's stashed draft, and skipped when the text already matches what
    /// was loaded during a draft switch.
    pub(super) fn sync_live_composer_draft(&mut self, text: &str, flush_now: bool) {
        if self.queue_edit.is_some() {
            return;
        }
        let target = self.composer_draft_target.clone();
        let stored = self
            .composer_drafts
            .get(&target)
            .map(String::as_str)
            .unwrap_or("");
        if text == stored {
            return;
        }
        self.set_composer_draft(target, text, flush_now);
    }

    pub(super) fn set_composer_draft(
        &mut self,
        target: ComposerDraftTarget,
        text: &str,
        flush_now: bool,
    ) {
        if text.is_empty() {
            self.composer_drafts.remove(&target);
        } else {
            self.composer_drafts.insert(target.clone(), text.to_owned());
        }
        self.edited_composer_drafts.insert(target.clone());
        if self.composer_drafts_loaded {
            crate::settings::stage_composer_draft(
                self.backend.clone(),
                self.user_id.clone(),
                self.computer_draft_key(target),
                (!text.is_empty()).then(|| text.to_owned()),
                flush_now,
            );
        }
    }

    /// Synchronously swap the composer from its current owning target to `to`
    /// using only in-memory state. Persistence of the outgoing draft happens
    /// off the UI thread in the background.
    pub(super) fn switch_composer_draft(
        &mut self,
        to: ComposerDraftTarget,
        cx: &mut Context<Self>,
    ) {
        if self.composer_draft_target == to {
            return;
        }
        if self.origin().is_some() {
            self.cancel_dictation(cx);
        }
        let from = std::mem::replace(&mut self.composer_draft_target, to.clone());
        if self.queue_edit.is_none()
            && let Some(composer) = &self.composer
        {
            composer.update(cx, |input, cx| input.discard_dictation(cx));
            let outgoing = composer.read(cx).text();
            let stored = self
                .composer_drafts
                .get(&from)
                .map(String::as_str)
                .unwrap_or("");
            if outgoing != stored {
                self.set_composer_draft(from, &outgoing, true);
            } else if !outgoing.is_empty() && self.composer_drafts_loaded {
                crate::settings::flush_composer_drafts_in_background();
            }
        }
        self.history_index = None;
        self.history_draft.clear();
        self.slash_selected = None;

        let next = self.composer_drafts.get(&to).cloned().unwrap_or_default();
        if let Some(composer) = self.composer.clone() {
            let current = composer.read(cx).text();
            if current != next {
                composer.update(cx, |input, cx| {
                    if next.is_empty() {
                        input.clear(cx);
                    } else {
                        input.set_text(&next, cx);
                    }
                });
            } else {
                composer.update(cx, |input, cx| input.reset_vim_context(cx));
            }
            self.composer_changed(&composer, cx);
        }
    }

    /// Move the in-flight first-send text from New Task to the newly created
    /// task so New Task does not keep a stale copy and the new task keeps any
    /// live edits made while creation was in flight.
    pub(super) fn transfer_new_task_draft_to_session(
        &mut self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.set_composer_draft(ComposerDraftTarget::NewTask, "", true);
        let target = ComposerDraftTarget::Session {
            id: session_id.to_owned(),
        };
        self.composer_draft_target = target.clone();
        let text = self
            .composer
            .as_ref()
            .map(|composer| composer.read(cx).draft_text())
            .unwrap_or_default();
        if !text.is_empty() {
            self.set_composer_draft(target, &text, false);
        }
    }

    /// Remove a deleted session's draft and clear the composer if that session
    /// currently owns it so leaving it cannot re-save deleted text.
    pub(super) fn discard_session_draft(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let target = ComposerDraftTarget::Session {
            id: session_id.to_owned(),
        };
        if self.composer_draft_target == target {
            self.abandon_queue_edit(cx);
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.clear(cx));
            }
        }
        self.set_composer_draft(target, "", true);
    }

    #[cfg(test)]
    pub(crate) fn composer_draft_for_test(&self, target: &ComposerDraftTarget) -> Option<&str> {
        self.composer_drafts.get(target).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use maple_agent::agent::{AgentPermissionMode, AgentSessionSummary, AgentTaskState};

    fn task(id: &str, title: &str) -> AgentSessionSummary {
        AgentSessionSummary {
            id: id.into(),
            title: title.into(),
            created_ms: 1,
            updated_ms: 1,
            message_count: 1,
            project_root: "/work/project".into(),
            state: AgentTaskState::Active,
            model: None,
            thinking_level: None,
            permission_mode: AgentPermissionMode::default(),
            web_enabled: false,
            acp: false,
            config_revision: None,
        }
    }

    fn mounted_screen(cx: &mut TestAppContext) -> Entity<ChatScreen> {
        cx.executor().allow_parking();
        let backend = Arc::new(
            AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).expect("backend"),
        );
        cx.new(|cx| ChatScreen::new_without_start(backend, "user".into(), cx))
    }

    #[gpui::test]
    fn drafts_are_remembered_individually_across_sessions_and_new_chat(cx: &mut TestAppContext) {
        let chat = mounted_screen(cx);
        let composer = chat.read_with(cx, |this, _| this.composer.clone().unwrap());

        chat.update(cx, |this, cx| {
            this.project_root = Some("/work/project".into());
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
        });
        composer.update(cx, |input, cx| input.set_text("Draft for session 1", cx));
        cx.run_until_parked();

        // Switching to another session clears the composer immediately when it has no draft.
        chat.update(cx, |this, cx| {
            this.set_active_session(task("s2", "Second"), Vec::new(), HashMap::new(), cx);
        });
        assert_eq!(composer.read_with(cx, |input, _| input.text()), "");
        composer.update(cx, |input, cx| input.set_text("Draft for session 2", cx));
        cx.run_until_parked();

        // Switching to New Task shows its own (initially empty) composer.
        chat.update(cx, |this, cx| this.new_session(cx));
        assert_eq!(composer.read_with(cx, |input, _| input.text()), "");
        composer.update(cx, |input, cx| input.set_text("Draft for new chat", cx));
        cx.run_until_parked();

        // Returning to each session and back to New Task restores each draft intact.
        chat.update(cx, |this, cx| {
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
        });
        assert_eq!(
            composer.read_with(cx, |input, _| input.text()),
            "Draft for session 1"
        );

        chat.update(cx, |this, cx| {
            this.set_active_session(task("s2", "Second"), Vec::new(), HashMap::new(), cx);
        });
        assert_eq!(
            composer.read_with(cx, |input, _| input.text()),
            "Draft for session 2"
        );

        chat.update(cx, |this, cx| this.new_session(cx));
        assert_eq!(
            composer.read_with(cx, |input, _| input.text()),
            "Draft for new chat"
        );

        // Sending clears only the active target's draft.
        chat.update(cx, |this, cx| {
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
            this.clear_composer_for_send(cx);
        });
        assert_eq!(composer.read_with(cx, |input, _| input.text()), "");
        chat.update(cx, |this, cx| {
            this.set_active_session(task("s2", "Second"), Vec::new(), HashMap::new(), cx);
        });
        assert_eq!(
            composer.read_with(cx, |input, _| input.text()),
            "Draft for session 2"
        );
        chat.update(cx, |this, cx| {
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
        });
        assert_eq!(composer.read_with(cx, |input, _| input.text()), "");
    }

    #[gpui::test]
    fn select_session_swaps_draft_immediately_before_snapshot_lands(cx: &mut TestAppContext) {
        let chat = mounted_screen(cx);
        let composer = chat.read_with(cx, |this, _| this.composer.clone().unwrap());

        chat.update(cx, |this, cx| {
            this.project_root = Some("/work/project".into());
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
        });
        composer.update(cx, |input, cx| input.set_text("Typing in s1", cx));
        cx.run_until_parked();

        // Clicking s2 swaps the composer synchronously before the async load finishes.
        chat.update(cx, |this, cx| {
            this.select_session("s2", cx);
            assert_eq!(this.loading_session.as_deref(), Some("s2"));
            assert_eq!(this.composer_text(cx).as_deref(), Some(""));
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::Session { id: "s1".into() }),
                Some("Typing in s1")
            );
        });
        // Typing while s2 is still loading belongs to s2.
        composer.update(cx, |input, cx| input.set_text("Early typing in s2", cx));
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            // Replicate the exact async `load_session` callback sequence:
            // `finish_loading` clears `loading_session` before `set_active_session`.
            this.finish_loading("s2");
            this.set_active_session(task("s2", "Second"), Vec::new(), HashMap::new(), cx);
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("Early typing in s2")
            );
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::Session { id: "s1".into() }),
                Some("Typing in s1"),
                "finish_loading before set_active_session must never overwrite the previous task's draft"
            );
            // Switching back to s1 and completing its load preserves both drafts.
            this.select_session("s1", cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Typing in s1"));
            this.finish_loading("s1");
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Typing in s1"));
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::Session { id: "s2".into() }),
                Some("Early typing in s2")
            );
        });
    }

    #[gpui::test]
    fn queue_edit_and_delete_and_first_send_preserve_draft_invariants(cx: &mut TestAppContext) {
        let chat = mounted_screen(cx);
        let composer = chat.read_with(cx, |this, _| this.composer.clone().unwrap());

        chat.update(cx, |this, cx| {
            this.project_root = Some("/work/project".into());
            this.sessions = vec![task("s1", "First"), task("s2", "Second")];
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
        });
        composer.update(cx, |input, cx| input.set_text("Real s1 draft", cx));
        cx.run_until_parked();

        // Simulate editing a queued message in s1; switching away must stash the
        // original draft, never the queued message's text.
        chat.update(cx, |this, cx| {
            this.queue_edit = Some(QueueEdit {
                queue_id: "q1".into(),
                draft: "Real s1 draft".into(),
            });
            composer.update(cx, |input, cx| input.set_text("Queued message edit", cx));
            this.set_active_session(task("s2", "Second"), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some(""));
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::Session { id: "s1".into() }),
                Some("Real s1 draft")
            );
        });

        // Deleting s1 discards its saved draft.
        chat.update(cx, |this, cx| {
            this.remove_session("s1", cx);
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::Session { id: "s1".into() }),
                None
            );
        });

        // First-send setup failure transfers New Task's text to the newly created
        // session without leaving a stale duplicate on New Task.
        chat.update(cx, |this, cx| {
            this.new_session(cx);
        });
        composer.update(cx, |input, cx| input.set_text("First prompt", cx));
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            let generation = this.selection_generation;
            this.pending_first_send = Some(FirstSend::Message {
                text: "First prompt".into(),
                steer: false,
            });
            this.fail_new_session_setup(
                task("created", "Created"),
                "mode failed".into(),
                generation,
                cx,
            );
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert_eq!(this.composer_text(cx).as_deref(), Some("First prompt"));
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::NewTask),
                None
            );
            assert_eq!(
                this.composer_draft_for_test(&ComposerDraftTarget::Session {
                    id: "created".into()
                }),
                Some("First prompt")
            );
        });
    }

    #[gpui::test]
    fn loaded_persisted_drafts_restore_without_overwriting_live_typing(cx: &mut TestAppContext) {
        let _guard = crate::settings::SETTINGS_IO_LOCK.lock();
        crate::settings::install_test_settings(crate::settings::AppSettings::default());
        let chat = mounted_screen(cx);
        let composer = chat.read_with(cx, |this, _| this.composer.clone().unwrap());

        // User starts typing in New Task before persisted drafts finish loading.
        composer.update(cx, |input, cx| input.set_text("Fresh new chat", cx));
        cx.run_until_parked();

        let mut persisted = ComposerDrafts::default();
        persisted.set(
            ComposerDraftKey {
                computer: None,
                target: ComposerDraftTarget::NewTask,
            },
            Some("Older persisted new chat".into()),
            10,
        );
        persisted.set(
            ComposerDraftKey {
                computer: None,
                target: ComposerDraftTarget::Session { id: "s1".into() },
            },
            Some("Recovered s1 draft".into()),
            20,
        );

        chat.update(cx, |this, cx| {
            this.install_loaded_composer_drafts(persisted, cx);
            // Live typing on New Task wins over the older persisted draft.
            assert_eq!(this.composer_text(cx).as_deref(), Some("Fresh new chat"));
            // Switching to s1 restores its persisted draft immediately.
            this.set_active_session(task("s1", "First"), Vec::new(), HashMap::new(), cx);
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("Recovered s1 draft")
            );
        });
        crate::settings::retire_sidebar_account("user");
    }
}
