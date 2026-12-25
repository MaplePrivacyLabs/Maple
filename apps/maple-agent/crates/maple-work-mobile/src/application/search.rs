use super::{
    model::Model,
    view::{Peer, Stage, TaskSummary},
};
use crate::{
    Issue, Request,
    remote::{
        Action, PairState, Problem,
        catalog::valid_text,
        search::{Query, Results},
    },
};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, uniffi::Record)]
pub struct Matches {
    pub text: String,
    pub hosts: Vec<HostMatches>,
}

#[derive(Clone, uniffi::Record)]
pub struct HostMatches {
    pub peer: Peer,
    pub tasks: Vec<TaskSummary>,
    pub more: bool,
    pub failed: bool,
}

impl Model {
    pub(super) fn find(
        &mut self,
        text: String,
        more: Option<String>,
    ) -> Result<Option<Request>, Issue> {
        let text = text.trim().to_owned();
        if self.stage != Stage::Computers {
            return Err(Problem::Changed.into());
        }
        if text.is_empty() && more.is_none() {
            self.matches = None;
            return Ok(None);
        }
        if !valid_text(&text) {
            return Err(Problem::Changed.into());
        }
        let cursors = if let Some(endpoint) = more {
            let old = self
                .matches
                .as_ref()
                .filter(|m| m.text == text)
                .ok_or(Problem::Changed)?;
            let cursor = old
                .pages
                .get(&endpoint)
                .and_then(|v| v.as_ref())
                .and_then(|p| p.next_cursor.clone())
                .ok_or(Problem::Changed)?;
            BTreeMap::from([(endpoint, Some(cursor))])
        } else {
            self.matches = None;
            self.peers
                .iter()
                .filter(|c| {
                    c.state == PairState::Paired
                        && self.activity.connected.iter().any(|h| h == c.endpoint())
                })
                .map(|c| (c.endpoint().into(), None))
                .collect()
        };
        Ok(Some(Request::Remote(Action::Search(Query {
            text,
            cursors,
        }))))
    }

    pub(super) fn found(&mut self, results: Results) {
        if let Some(existing) = self.matches.as_mut().filter(|m| m.text == results.text) {
            for (host, page) in results.pages {
                if let Some(Some(previous)) = existing.pages.get_mut(&host) {
                    let Some(more) = page else {
                        self.issue = Some(Problem::Offline.into());
                        continue;
                    };
                    let mut seen = previous
                        .tasks
                        .iter()
                        .map(|t| t.uuid.clone())
                        .collect::<HashSet<_>>();
                    previous.tasks.extend(
                        more.tasks
                            .into_iter()
                            .filter(|t| seen.insert(t.uuid.clone())),
                    );
                    previous.next_cursor = more.next_cursor;
                }
            }
        } else {
            self.matches = Some(results);
        }
    }

    pub(super) fn show_matches(&self) -> Option<Matches> {
        if self.stage != Stage::Computers {
            return None;
        }
        let results = self.matches.as_ref()?;
        let hosts = self
            .peers
            .iter()
            .filter(|p| p.state == PairState::Paired)
            .filter_map(|p| {
                let page = results.pages.get(p.endpoint())?.as_ref();
                Some(HostMatches {
                    peer: self.display(Peer::new(p, &self.peers)),
                    tasks: page
                        .into_iter()
                        .flat_map(|p| &p.tasks)
                        .map(|r| TaskSummary::summary(r, None))
                        .collect(),
                    more: page.is_some_and(|p| p.next_cursor.is_some()),
                    failed: page.is_none(),
                })
            })
            .collect();
        Some(Matches {
            text: results.text.clone(),
            hosts,
        })
    }

    pub(super) fn open_found(
        &mut self,
        endpoint: String,
        task: String,
    ) -> Result<Option<Request>, Issue> {
        if self.stage != Stage::Computers
            || !self
                .matches
                .as_ref()
                .and_then(|m| m.pages.get(&endpoint))
                .and_then(|p| p.as_ref())
                .is_some_and(|p| p.tasks.iter().any(|r| r.uuid == task))
        {
            return Err(Problem::Changed.into());
        }
        self.jump_to(endpoint, task)
    }
}
