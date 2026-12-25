//! Request a scoped billing token only when the person opens Usage.
//! A Local build without a billing origin stays offline for this feature.
use super::{AccountServices, OpenSecretClient};
use crate::Route;
use maple_billing::{
    BillingClient, BillingStatus, UsageQuery, UsageSummary,
    rollup::{Counts, Origin, summarize_days},
};
use std::{collections::BTreeMap, num::NonZeroU16};
use zeroize::Zeroizing;

const DEV_BILLING: &str = "https://billing-dev.opensecret.cloud";
const DEV_WEB: &str = "https://app-dev.maple.ai";

fn origin(route: Route, local: Option<&str>) -> Option<String> {
    match route {
        Route::Loopback(_) => {
            let addr = local?;
            let port = addr
                .strip_prefix("http://127.0.0.1:")?
                .parse::<NonZeroU16>()
                .ok()?;
            (addr == format!("http://127.0.0.1:{port}")).then(|| addr.to_owned())
        }
        Route::DevRelay => {
            let profiles: serde_json::Value =
                serde_json::from_str(include_str!("../../../../release-profiles.json")).ok()?;
            let dev = &profiles["dev"];
            (dev["billing_api_url"] == DEV_BILLING && dev["web_url"] == DEV_WEB)
                .then(|| DEV_BILLING.into())
        }
    }
}

async fn authorized(
    client: &OpenSecretClient,
    route: Route,
) -> Option<(BillingClient, Zeroizing<String>)> {
    let base = origin(route, option_env!("WORK_SIMULATOR_BILLING"))?;
    let billing = BillingClient::new(&base).ok()?;
    let token = client
        .generate_third_party_token(Some(base))
        .await
        .ok()?
        .token;
    Some((billing, Zeroizing::new(token)))
}

#[derive(Clone, uniffi::Record)]
pub struct PlanSummary {
    pub plan: Option<String>,
    pub subscribed: bool,
    pub status: Option<String>,
    pub period_end: Option<i64>,
    pub reset: Option<String>,
    pub percent: Option<u8>,
    pub limit: Option<i64>,
    pub used: Option<i64>,
    pub chats_remaining: Option<i64>,
    pub extra_credits: Option<i64>,
    pub provider: Option<String>,
    pub portal: bool,
}

fn plan(route: Route, s: BillingStatus) -> PlanSummary {
    let percent = s.percent_used();
    PlanSummary {
        plan: s.display_name(),
        subscribed: s.is_subscribed,
        status: s.subscription_status,
        period_end: s.current_period_end,
        reset: s.usage_reset_date,
        percent,
        limit: s.total_tokens.filter(|t| *t > 0),
        used: s.used_tokens.map(|t| t.max(0)),
        chats_remaining: s.chats_remaining,
        extra_credits: s.api_credit_balance,
        portal: route == Route::DevRelay
            && s.stripe_customer_id
                .as_ref()
                .is_some_and(|id| !id.is_empty())
            && s.payment_provider.as_ref().is_none_or(|v| v == "stripe"),
        provider: s.payment_provider,
    }
}

#[derive(Clone, Default, uniffi::Record)]
pub struct UsageTotal {
    pub requests: u64,
    pub credits: f64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub cached_reported: bool,
}
impl From<Counts> for UsageTotal {
    fn from(c: Counts) -> Self {
        Self {
            requests: c.requests,
            input: c.input,
            cached: c.cached,
            output: c.output,
            credits: c.credits,
            cached_reported: c.cached_reported > 0,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct UsageGroup {
    pub key: String,
    pub label: String,
    pub total: UsageTotal,
}

#[derive(Clone, uniffi::Record)]
pub struct UsageReport {
    pub start: String,
    pub end: String,
    pub total: UsageTotal,
    pub models: Vec<UsageGroup>,
    pub days: Vec<UsageGroup>,
    pub apps: Vec<UsageGroup>,
    pub extra: f64,
    pub included: f64,
}

#[derive(Clone, uniffi::Record)]
pub struct UsageScreen {
    pub plan: Option<PlanSummary>,
    pub report: Option<UsageReport>,
}

fn groups(values: BTreeMap<String, Counts>) -> Vec<UsageGroup> {
    values
        .into_iter()
        .map(|(key, total)| UsageGroup {
            label: key.clone(),
            key,
            total: total.into(),
        })
        .collect()
}

fn summarize(summary: UsageSummary) -> UsageReport {
    let totals = summarize_days(&summary.days, &summary.models);
    let mut days = BTreeMap::<String, Counts>::new();
    let mut apps = BTreeMap::<String, Counts>::new();
    for row in summary.days {
        days.entry(row.date).or_default().add(&row.counts);
        let origin = match Origin::of(&row.source, row.client_app.as_deref()) {
            Origin::Chat => "chat",
            Origin::Work => "work",
            Origin::Proxy => "proxy",
            Origin::Api => "api",
        };
        apps.entry(origin.to_string()).or_default().add(&row.counts);
    }
    let models = totals
        .by_model
        .into_iter()
        .map(|model| UsageGroup {
            key: model.model,
            label: model.label,
            total: model.counts.into(),
        })
        .collect();
    UsageReport {
        start: summary.range.start_date,
        end: summary.range.end_date,
        total: totals.counts.into(),
        models,
        days: groups(days),
        apps: groups(apps),
        extra: totals.extra,
        included: totals.plan,
    }
}

fn range(month: Option<String>) -> Option<String> {
    let Some(value) = month else {
        return Some("last_30_days".into());
    };
    let (year, month) = value.split_once('-')?;
    (year.len() == 4
        && year.bytes().all(|c| c.is_ascii_digit())
        && month.len() == 2
        && month.bytes().all(|c| c.is_ascii_digit())
        && (1..=12).contains(&month.parse::<u8>().ok()?))
    .then(|| format!("month:{value}"))
}

fn portal_allowed(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    raw.starts_with("https://billing.stripe.com/")
        && url.scheme() == "https"
        && url.host_str() == Some("billing.stripe.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() != "/"
        && !raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
}

#[uniffi::export]
impl AccountServices {
    pub async fn usage(&self, month: Option<String>, time_zone: String) -> Option<UsageScreen> {
        let range = range(month)?;
        if time_zone.is_empty() || time_zone.len() > 100 || time_zone.chars().any(char::is_control)
        {
            return None;
        }
        let route = self.route;
        self.run(48, move |client| async move {
            let (billing, token) = authorized(&client, route).await?;
            let query = UsageQuery {
                range,
                tz: time_zone,
                ..Default::default()
            };
            let (status, summary) = tokio::join!(
                billing.subscription_status(&token),
                billing.usage(&token, &query)
            );
            Some(UsageScreen {
                plan: status.ok().map(|s| plan(route, s)),
                report: summary.ok().map(summarize),
            })
        })
        .await
        .flatten()
    }

    pub async fn billing_portal(&self, confirmed: bool) -> Option<String> {
        if !confirmed || self.route != Route::DevRelay {
            return None;
        }
        let route = self.route;
        self.run(50, move |client| async move {
            let (billing, token) = authorized(&client, route).await?;
            if !plan(route, billing.subscription_status(&token).await.ok()?).portal {
                return None;
            }
            let url = billing.portal_url(&token, DEV_WEB).await.ok()?;
            portal_allowed(&url).then_some(url)
        })
        .await
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_billing::{UsageCounts, UsageDayRow, UsageModelLabel};

    fn local() -> Route {
        Route::Loopback(1234.try_into().unwrap())
    }

    #[test]
    fn local_billing_fails_closed_and_does_not_change_dev() {
        assert!(origin(local(), None).is_none());
        for url in [
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:3/",
            "http://127.0.0.1:3@elsewhere.test",
            "http://localhost:8888",
            DEV_BILLING,
        ] {
            assert!(origin(local(), Some(url)).is_none());
        }
        let billing = Some("http://127.0.0.1:60001");
        assert_eq!(origin(local(), billing).as_deref(), billing);
        assert_eq!(
            origin(Route::DevRelay, billing).as_deref(),
            Some(DEV_BILLING)
        );
    }

    #[test]
    fn no_arbitrary_billing_destinations_or_unconfirmed_management() {
        assert!(portal_allowed(
            "https://billing.stripe.com/p/session/example"
        ));
        for bad in [
            "http://billing.stripe.com/p/",
            "https://billing.stripe.com.evil.test/s",
            "https://billing.stripe.com@other.test/s",
            "https://billing.stripe.com:4000/p/",
            "https://billing.stripe.com/",
            "https://billing.stripe.com/\\example",
            "https://billing.stripe.com/p/ x",
        ] {
            assert!(!portal_allowed(bad));
        }
        let mut status = BillingStatus::default();
        let blank = plan(local(), status.clone());
        assert!(!blank.portal);
        assert_eq!(blank.percent, None);
        status.stripe_customer_id = Some("example".into());
        status.total_tokens = Some(1000);
        status.used_tokens = Some(999);
        status.plan_display_name = Some(" Example ".into());
        let partial = plan(local(), status.clone());
        assert_eq!(partial.percent, Some(99));
        assert!(!partial.portal);
        assert_eq!(partial.plan.as_deref(), Some("Example"));
        assert!(plan(Route::DevRelay, status.clone()).portal);
        status.used_tokens = Some(1000);
        status.payment_provider = Some("zaprite".into());
        let other = plan(Route::DevRelay, status);
        assert!(!other.portal);
        assert_eq!(other.percent, Some(100));
    }

    #[test]
    fn usage_rollups_count_each_bucket_once_and_do_not_infer_unreported_cache() {
        let row = |date: &str, model: &str, pool: &str, app: &str, credits: f64| UsageDayRow {
            date: date.to_owned(),
            model: model.to_owned(),
            pool: pool.to_owned(),
            client_app: Some(app.to_owned()),
            counts: UsageCounts {
                requests: 1,
                uncached_input_tokens: 100,
                cached_input_tokens: if app == "work" { 12 } else { 0 },
                cached_reported_requests: u64::from(app == "work"),
                output_tokens: 3,
                credits,
            },
            ..Default::default()
        };
        let report = summarize(UsageSummary {
            days: vec![
                row("2026-02-10", "a", "plan", "work", 2.0),
                row("2026-02-09", "b", "extra", "chat", 1.5),
                row("2026-02-10", "a", "extra", "work", 2.5),
            ],
            models: BTreeMap::from([(
                "a".into(),
                UsageModelLabel {
                    display_name: Some("Example".into()),
                },
            )]),
            ..Default::default()
        });
        assert_eq!(
            (
                report.total.input,
                report.total.output,
                report.total.cached,
                report.total.requests
            ),
            (300, 9, 24, 3)
        );
        assert_eq!(report.total.credits, 6.0);
        assert_eq!((report.included, report.extra), (2.0, 4.0));
        assert_eq!(report.days.len(), 2);
        assert_eq!(report.days[0].key, "2026-02-09");
        assert_eq!(report.apps[1].total.requests, 2);
        assert_eq!(report.models[0].label, "Example");
        assert!(report.models[0].total.cached_reported);
        assert!(!report.models[1].total.cached_reported);
    }

    #[test]
    fn range_is_only_a_supported_calendar_month_or_rolling_window() {
        assert_eq!(range(None).as_deref(), Some("last_30_days"));
        assert_eq!(
            range(Some("2026-02".into())).as_deref(),
            Some("month:2026-02")
        );
        for bad in [
            "2026-2",
            "2026-00",
            "2026-13",
            "2026-12-01",
            "2026-12&tz=test",
        ] {
            assert!(range(Some(bad.to_string())).is_none());
        }
    }
}
