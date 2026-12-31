//! The same credit, request and token totals for desktop and mobile Work.
//! Group by stable IDs before formatting any of the user-visible labels.
use crate::{UsageDayRow, UsageModelLabels};

/// Where usage came from: the app that sent it, or API-key usage that named
/// no app. An API key can run inside any app, so `Api` means only that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    Chat,
    Work,
    Proxy,
    Api,
}

impl Origin {
    pub const ALL: [Self; 4] = [Self::Chat, Self::Work, Self::Proxy, Self::Api];

    /// Requests from before apps reported their name count as Chat unless
    /// they used an API key, as on the web.
    pub fn of(source: &str, client_app: Option<&str>) -> Self {
        match client_app {
            Some("chat") => Self::Chat,
            Some("work") => Self::Work,
            Some("proxy") => Self::Proxy,
            _ if source == "api" => Self::Api,
            _ => Self::Chat,
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Metric {
    Credits,
    Requests,
    Tokens,
}

impl Metric {
    pub const ALL: [Self; 3] = [Self::Credits, Self::Requests, Self::Tokens];
}

/// Totals over any set of rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Counts {
    pub credits: f64,
    pub requests: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    /// Requests that reported a cached count; 0 means "not reported".
    pub cached_reported: u64,
}

impl Counts {
    pub fn add(&mut self, counts: &crate::UsageCounts) {
        self.credits += counts.credits;
        self.requests = self.requests.saturating_add(counts.requests);
        self.input = self.input.saturating_add(counts.uncached_input_tokens);
        self.cached = self.cached.saturating_add(counts.cached_input_tokens);
        self.output = self.output.saturating_add(counts.output_tokens);
        self.cached_reported = self
            .cached_reported
            .saturating_add(counts.cached_reported_requests);
    }

    pub fn tokens(&self) -> u64 {
        self.input
            .saturating_add(self.cached)
            .saturating_add(self.output)
    }

    pub fn metric(&self, metric: Metric) -> f64 {
        match metric {
            Metric::Credits => self.credits,
            Metric::Requests => self.requests as f64,
            Metric::Tokens => self.tokens() as f64,
        }
    }
}

pub fn model_label(model: &str, labels: &UsageModelLabels) -> String {
    labels
        .get(model)
        .and_then(|label| label.display_name.as_deref())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(model)
        .to_string()
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelSummary {
    pub model: String,
    pub label: String,
    pub counts: Counts,
    pub origins: [f64; 4],
    /// The top two origins of its credits as `(percent, origin)`, and how
    /// many more there are; see [`origin_mix`].
    pub mix: (Vec<(u32, Origin)>, usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RangeSummary {
    pub counts: Counts,
    /// Credits by origin.
    pub origins: [f64; 4],
    /// Credits through API keys in any app; overlaps `origins`.
    pub api: f64,
    pub plan: f64,
    pub extra: f64,
    /// Every model that ran, by credits (requests, then label, break ties).
    pub by_model: Vec<ModelSummary>,
}

pub fn summarize_days(rows: &[UsageDayRow], labels: &UsageModelLabels) -> RangeSummary {
    let mut summary = RangeSummary::default();
    let mut models: Vec<ModelSummary> = Vec::new();
    for row in rows {
        let credits = row.counts.credits;
        let origin = Origin::of(&row.source, row.client_app.as_deref());
        summary.counts.add(&row.counts);
        summary.origins[origin.index()] += credits;
        if row.source == "api" {
            summary.api += credits;
        }
        if row.pool == "extra" {
            summary.extra += credits;
        } else {
            summary.plan += credits;
        }
        let model = match models.iter_mut().find(|model| model.model == row.model) {
            Some(model) => model,
            None => {
                models.push(ModelSummary {
                    model: row.model.clone(),
                    label: model_label(&row.model, labels),
                    counts: Counts::default(),
                    origins: [0.0; 4],
                    mix: (Vec::new(), 0),
                });
                models.last_mut().expect("just pushed")
            }
        };
        model.counts.add(&row.counts);
        model.origins[origin.index()] += credits;
    }
    for model in &mut models {
        model.mix = origin_mix(&model.origins, model.counts.credits);
    }
    models.sort_by(|a, b| {
        b.counts
            .credits
            .total_cmp(&a.counts.credits)
            .then(b.counts.requests.cmp(&a.counts.requests))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.model.cmp(&b.model))
    });
    summary.by_model = models;
    summary
}

/// `80% Work · 10% Proxy · 2 more`: the top two origins of a model's
/// credits, as `(percent, origin)`, and how many more there are.
pub fn origin_mix(origins: &[f64; 4], total: f64) -> (Vec<(u32, Origin)>, usize) {
    let mut used: Vec<(f64, Origin)> = Origin::ALL
        .into_iter()
        .map(|origin| (origins[origin.index()], origin))
        .filter(|(credits, _)| *credits > 0.0)
        .collect();
    used.sort_by(|a, b| b.0.total_cmp(&a.0));
    let more = used.len().saturating_sub(2);
    let top = used
        .into_iter()
        .take(2)
        .map(|(credits, origin)| (percent(credits, total), origin))
        .collect();
    (top, more)
}

pub fn percent(part: f64, whole: f64) -> u32 {
    if whole <= 0.0 {
        0
    } else {
        (part / whole * 100.0).round().max(0.0) as u32
    }
}
