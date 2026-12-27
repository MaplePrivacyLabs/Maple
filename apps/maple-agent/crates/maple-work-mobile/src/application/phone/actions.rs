use super::*;
use crate::application::model::PanelState;

/// Limit a single mobile paste, independent of the shared model's context
/// budgeting, compaction and configured generation limit.
const MAX_PASTE: usize = 96 * 1024;

impl Model {
    pub(in crate::application) fn on_phone(
        &mut self,
        intent: Intent,
    ) -> Result<Option<Request>, Issue> {
        if matches!(intent, Intent::ThisPhone)
            && self.stage == Stage::Computers
            && self.selected.is_none()
        {
            self.matches = None;
            self.enter_phone()?;
            return Ok(None);
        }
        if !self.phone.visible() {
            return Err(CHANGED);
        }
        if matches!(intent, Intent::Computers) {
            self.detach();
            self.leave_phone();
            self.stage = Stage::Computers;
            return Ok(Some(Request::Discover));
        }
        if matches!(
            intent,
            Intent::Connect { .. }
                | Intent::OpenWorkspaceTask { .. }
                | Intent::NewWorkspaceTask { .. }
                | Intent::OpenActivity { .. }
        ) {
            return self.open_workspace(intent);
        }
        if matches!(intent, Intent::ToolDetail { .. }) {
            return self.tools(intent);
        }
        if matches!(
            intent,
            Intent::Projects | Intent::OpenTask { .. } | Intent::NewPhoneChat
        ) {
            self.persist_editor();
        }
        let home = self.phone.mounted.as_mut().ok_or(CHANGED)?;
        if !(home.authorized)() {
            return Ok(Some(Request::Restore));
        }
        match intent {
            Intent::AllPhoneChats if matches!(home.selection, Selection::History) => {
                self.phone.all_chats = true;
            }
            Intent::Projects | Intent::OpenTask { .. } | Intent::NewPhoneChat => {
                home.selection = match intent {
                    Intent::OpenTask { id } => home.read(&id)?,
                    Intent::NewPhoneChat => Selection::Chat(Page::fresh(SessionManager::new_id())),
                    _ => Selection::History,
                };
                home.select_default();
                self.move_editor();
            }
            Intent::DeletePhoneChat {
                id,
                confirmed: true,
            } if matches!(home.selection, Selection::History)
                && home.history.iter().any(|s| s.id == id)
                && !home.active.as_ref().is_some_and(|a| a.page.id == id) =>
            {
                home.chats.delete(&id)?;
                self.phone.scratchpads.forget(&id);
                home.history.retain(|s| s.id != id);
                self.library.draft(HERE, LIBRARY, &id, "");
            }
            Intent::DismissPanel => self.panel = None,
            Intent::PhoneFiles { chat } if home.page().is_some_and(|page| page.id == chat) => {
                self.panel = Some(PanelState::PhoneFiles);
            }
            Intent::OpenPhoneFile { chat, id } => {
                let page = home.page().filter(|p| p.id == chat).ok_or(CHANGED)?;
                let document = page.desk.documents().by_id(&id).ok_or(CHANGED)?;
                self.panel = Some(PanelState::Preview(crate::remote::files::Download::local(
                    document,
                )));
            }
            Intent::PickPhoneFiles {
                chat,
                editor,
                files,
            } if editor == self.editor && !files.is_empty() => {
                home.change_files(&chat, |docs, turn| {
                    for file in files {
                        docs.add(file, false, turn)?;
                    }
                    Ok(())
                })?;
            }
            Intent::RemovePhoneFile { chat, id } => {
                home.change_files(&chat, |docs, _| {
                    docs.remove(&id).then_some(()).ok_or(CHANGED)
                })?;
                self.phone.scratchpads.forget(&chat);
            }
            Intent::ChooseModel { project: None }
                if home.active.is_none() && !home.models.is_empty() =>
            {
                let page = home.page().ok_or(CHANGED)?;
                self.panel = Some(PanelState::Models(
                    None,
                    home.models.clone(),
                    Some(page.model.clone()),
                ));
            }
            Intent::PickModel { model }
                if home.active.is_none()
                    && home.models.contains(&model)
                    && matches!(&self.panel, Some(PanelState::Models(None, choices, _)) if choices.contains(&model)) =>
            {
                let Selection::Chat(page) = &mut home.selection else {
                    return Err(CHANGED);
                };
                page.model = model;
                self.panel = None;
            }
            Intent::Submit {
                text,
                delivery: Delivery::Send,
            } if !text.trim().is_empty() => {
                if text.len() > MAX_PASTE {
                    if let Selection::Chat(page) = &mut home.selection {
                        page.notice = Some(PhoneNotice::Limit);
                    }
                    return Ok(None);
                }
                let key = home.page().ok_or(CHANGED)?.draft_key().to_owned();
                let keep = !self.text.is_empty() && *self.text != text;
                home.start(Some(Zeroizing::new(text.clone())), &self.phone.scratchpads)?;
                home.save_submit(&mut self.library, &key, text);
                home.remember(&mut self.library);
                self.editor += 1;
                if !keep {
                    self.text = Zeroizing::default();
                }
                self.persist_editor();
                self.panel = None;
            }
            Intent::ContinuePhone
                if home.page().is_some_and(|page| {
                    matches!(
                        page.notice,
                        Some(PhoneNotice::Failed | PhoneNotice::Interrupted)
                    ) && page.users() > 0
                }) =>
            {
                home.start(None, &self.phone.scratchpads)?
            }
            Intent::RetryPhoneSave if matches!(home.selection, Selection::Active) => {
                let active = home
                    .active
                    .as_mut()
                    .filter(|a| a.turn.is_none())
                    .ok_or(CHANGED)?;
                if let Some(chat) = active.unsaved.take() {
                    active.turn = Some(Turn::retry(*chat, active.outcome));
                    active.page.notice = None;
                } else {
                    home.commit();
                    self.recover_submit();
                }
            }
            Intent::Refresh => {
                let service = self
                    .account
                    .as_ref()
                    .and_then(|a| a.services.clone())
                    .ok_or(CHANGED)?;
                home.load(service);
            }
            Intent::Stop { run } => {
                let turn = home.turn().filter(|t| t.id == run).ok_or(CHANGED)?;
                turn.stop.cancel();
            }
            // No fall-through to a remote operation, even for a stale tap.
            _ => return Err(CHANGED),
        }
        Ok(None)
    }
}

impl Home {
    fn change_files(
        &mut self,
        chat: &str,
        change: impl FnOnce(&mut crate::documents::Documents, u32) -> Result<(), Issue>,
    ) -> Result<(), Issue> {
        let Selection::Chat(page) = &mut self.selection else {
            return Err(CHANGED);
        };
        if !maple_work_python::Runtime::BUNDLED || page.id != chat || self.active.is_some() {
            return Err(CHANGED);
        }
        let mut docs = page.desk.documents();
        let previous = docs.handles().len();
        if let Err(err) = change(&mut docs, page.users() as u32 + 1) {
            if err == Issue::Storage {
                page.notice = Some(PhoneNotice::Files);
                return Ok(());
            }
            return Err(err);
        }
        if !page.title.is_empty() {
            if docs.handles().len() < previous {
                self.chats.reset_python(&page.id)?;
            }
            self.chats.save_documents(&page.id, &docs)?;
        }
        page.desk = Arc::new(engine::Desk::new(docs));
        if page.notice == Some(PhoneNotice::Files) {
            page.notice = None;
        }
        Ok(())
    }

    fn start(
        &mut self,
        text: Option<Zeroizing<String>>,
        scratchpads: &super::scratchpads::Scratchpads,
    ) -> Result<(), Issue> {
        let Selection::Chat(page) = &mut self.selection else {
            return Err(CHANGED);
        };
        if self.active.is_some() || !self.models.contains(&page.model) {
            return Err(CHANGED);
        }
        let catalog = self.catalog.clone().ok_or(Issue::Unavailable)?;
        let manager = if page.title.is_empty() {
            let prompt = text.as_ref().ok_or(CHANGED)?;
            let title = prompt
                .trim()
                .chars()
                .take(88)
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let store = self.chats.create(&page.id, &title, &page.model)?;
            let docs = page.desk.documents();
            if !docs.is_empty()
                && let Err(issue) = self.chats.save_documents(&page.id, &docs)
            {
                self.chats.delete(&page.id)?;
                return Err(issue);
            }
            page.title = title;
            store
        } else {
            let store = self.chats.open(&page.id)?;
            if text.is_none() {
                // Continue has no new user row. A new selection follows the
                // turn being resumed, never a future unrelated question.
                let mut docs = page.desk.documents();
                if docs.include_pending(page.users() as u32) {
                    self.chats.save_documents(&page.id, &docs)?;
                    page.desk = Arc::new(engine::Desk::new(docs));
                }
            }
            let saved = self
                .history
                .iter()
                .find(|s| s.id == page.id)
                .ok_or(CHANGED)?;
            self.chats
                .update(&page.id, &page.model, saved.interrupted)?;
            store
        };
        let workspace = if maple_work_python::Runtime::BUNDLED {
            Some(engine::Workspace {
                desk: page.desk.clone(),
                turn: page.users() as u32 + u32::from(text.is_some()),
                chats: self.chats.clone(),
                instance: self.chats.instance(&page.id)?,
                scratchpads: scratchpads.clone(),
            })
        } else {
            None
        };
        // The journal marks admission atomically with the user entry.
        page.notice = None;
        let id = page.id.clone();
        self.update_history(&id)?;
        let Selection::Chat(page) = std::mem::replace(&mut self.selection, Selection::Active)
        else {
            return Err(CHANGED);
        };
        let turn = Turn::start(self, catalog, manager, &page, text, workspace);
        self.active = Some(Active {
            page,
            turn: Some(turn),
            unsaved: None,
            outcome: None,
        });
        Ok(())
    }

    pub(super) fn turn(&self) -> Option<&Turn> {
        if !matches!(self.selection, Selection::Active) {
            return None;
        }
        self.active.as_ref()?.turn.as_ref()
    }
}
