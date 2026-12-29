//! Fan out an explicit directory search to already connected computers.
//! Reuse the activity connections without acquiring focus or subscribing
//! to a transcript. A slow host cannot hide another computer's results.
use super::{Controller, Problem, catalog::Shelf};
use crate::{Issue, tasks};
use std::{collections::BTreeMap, time::Duration};

pub struct Query {
    pub text: String,
    pub cursors: BTreeMap<String, Option<String>>,
}

pub struct Results {
    pub text: String,
    pub pages: BTreeMap<String, Option<tasks::TaskPage>>,
}

impl Controller {
    pub(super) async fn search(&self, query: Query) -> Result<Results, Issue> {
        if !super::catalog::valid_text(&query.text) || query.cursors.len() > 64 {
            return Err(Problem::Changed.into());
        }
        let shelf = Shelf::Search {
            text: query.text.clone(),
        };
        let mut jobs = tokio::task::JoinSet::new();
        let mut pages = BTreeMap::new();
        for (host, cursor) in query.cursors {
            pages.insert(host.clone(), None);
            let Some(grant) = self.saved.peers().get(&host).and_then(|p| p.host_grant) else {
                continue;
            };
            let Some(client) = self.connections.reader(&host, grant) else {
                continue;
            };
            let request = shelf.request(&self.account, cursor.as_deref())?;
            jobs.spawn(async move {
                let page = tokio::time::timeout(Duration::from_secs(8), client.request(request))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .filter(|p| cursor.is_none() || p.next_cursor != cursor);
                (host, page)
            });
        }
        while let Some(job) = jobs.join_next().await {
            if let Ok((host, page)) = job {
                pages.insert(host, page);
            }
        }
        Ok(Results {
            text: query.text,
            pages,
        })
    }
}
