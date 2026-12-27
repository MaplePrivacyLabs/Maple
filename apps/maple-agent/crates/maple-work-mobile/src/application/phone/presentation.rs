use super::*;
use crate::application::TaskList;

impl Model {
    pub(in crate::application) fn present_phone(
        &self,
        remote: Option<Chat>,
        mut list: TaskList,
    ) -> (Option<PhoneState>, Option<Chat>, TaskList) {
        let Some(home) = self.phone.view() else {
            return (None, remote, list);
        };
        let page = home.page();
        let notice = if home.catalog.is_none() && home.loading.is_none() {
            Some(PhoneNotice::Offline)
        } else {
            page.and_then(|p| p.notice)
        };
        let drafts = self.library.layout(HERE, LIBRARY);
        let review = home
            .active
            .as_ref()
            .and_then(|w| w.turn.as_ref())
            .and_then(Turn::review);
        list.rows = home
            .history
            .iter()
            .map(|entry| {
                let live = home.active.as_ref().filter(|t| t.page.id == entry.id);
                let waiting = live.is_some_and(|t| t.turn.is_none() || review.is_some());
                TaskSummary {
                    id: entry.id.clone(),
                    title: entry.title.clone(),
                    model: Some(entry.model.clone()),
                    project: String::new(),
                    updated_ms: entry.updated_ms,
                    working: live.is_some() && !waiting,
                    waiting,
                    draft: drafts.is_some_and(|l| l.drafts.contains_key(&entry.id)),
                    settled: false,
                    archived: false,
                    reopen: None,
                    pinned: false,
                }
            })
            .collect();
        let chat = page.map(|page| {
            let can_send = home.active.is_none() && home.models.contains(&page.model);
            let selected = matches!(home.selection, Selection::Active);
            Chat {
                id: page.id.clone(),
                project: String::new(),
                rows_epoch: 1,
                title: page.title.clone(),
                model: (!page.model.is_empty()).then(|| page.model.clone()),
                next_model: None,
                run: home.turn().map(|t| t.id.clone()),
                mode: Access::Auto,
                settings_revision: None,
                can_send,
                can_choose_model: can_send,
                earlier: false,
                history: None,
                editing: None,
                queue_revision: 0,
                queued: vec![],
                review: review.filter(|_| selected),
                editor: self.editor,
                draft_scope: self.draft_scope(),
                draft: self.text.to_string(),
                attachments: vec![],
                agents: None,
                aside: None,
                compacting: false,
            }
        });
        (
            Some(PhoneState {
                documents: page
                    .map(|page| {
                        let mut files = page.desk.documents().list();
                        if !files.is_empty() && home.active.is_none() {
                            let sent = page.users() as u32;
                            for file in &mut files {
                                file.pending = !file.generated && file.turn > sent;
                            }
                        }
                        files
                    })
                    .unwrap_or_default(),
                all_chats: self.phone.all_chats,
                notice,
            }),
            chat,
            list,
        )
    }
}
