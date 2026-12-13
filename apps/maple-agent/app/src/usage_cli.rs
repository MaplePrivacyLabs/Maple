//! `maple-agent usage`: terminal summary and JSON output for the signed-in
//! account's billing plan, quota window, and credit balances.

use std::io::Write;

use chrono::{DateTime, Datelike, Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::billing::{BillingStatus, CREDITS_PER_DOLLAR, format_count, plan_display_name};

const PROGRESS_BAR_WIDTH: usize = 20;
const LABEL_WIDTH: usize = 16;

/// Structured usage snapshot emitted by `maple-agent usage --json`.
///
/// Modeled around quota windows and credit balances so external monitors (such
/// as Paseo usage-source plugins) can map accounts, plan labels, windows,
/// resets, and prepaid credits without guessing durations or parsing human
/// strings. Never includes credentials, tokens, or payment processor IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct UsageOutput {
    pub account: UsageAccount,
    pub plan: UsagePlan,
    pub observed_at: String,
    pub windows: Vec<UsageWindow>,
    pub balances: Vec<UsageBalance>,
    pub can_chat: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chats_remaining: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageAccount {
    /// Stable OpenSecret user ID (safe for external account keys).
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsagePlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub is_subscribed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct UsageWindow {
    pub id: String,
    pub label: String,
    pub short_label: String,
    pub used_pct: f64,
    pub remaining_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub period_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "id", rename_all = "snake_case")]
pub(crate) enum UsageBalance {
    PlanCredits {
        label: String,
        used: i64,
        remaining: i64,
        limit: i64,
        unit: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        resets_at: Option<String>,
    },
    ExtraCredits {
        label: String,
        remaining: i64,
        unit: String,
        credits_per_usd: u64,
        remaining_usd: f64,
        in_use: bool,
    },
}

impl UsageOutput {
    pub(crate) fn from_status(
        user_id: &str,
        email: Option<String>,
        status: &BillingStatus,
        observed_at: DateTime<Utc>,
    ) -> Self {
        let mut windows = Vec::new();
        let mut balances = Vec::new();
        let mut plan_exhausted = false;

        if let (Some(limit), Some(raw_used)) =
            (status.total_tokens.filter(|t| *t > 0), status.used_tokens)
        {
            let used = raw_used.max(0);
            let remaining = (limit - used).max(0);
            plan_exhausted = used >= limit;

            let used_pct = if plan_exhausted {
                100.0
            } else {
                let raw = (used as f64 / limit as f64) * 100.0;
                ((raw * 100.0).round() / 100.0).min(99.99)
            };
            let remaining_pct = ((100.0 - used_pct) * 100.0).round() / 100.0;

            let period_start = clean_opt(status.usage_period_start.as_deref());
            let resets_at = clean_opt(status.usage_reset_date.as_deref());
            let duration_seconds =
                compute_duration_seconds(period_start.as_deref(), resets_at.as_deref());
            let (id, label, short_label) = window_descriptor(duration_seconds);

            windows.push(UsageWindow {
                id: id.into(),
                label: label.into(),
                short_label: short_label.into(),
                used_pct,
                remaining_pct,
                period_start,
                resets_at: resets_at.clone(),
                duration_seconds,
            });
            balances.push(UsageBalance::PlanCredits {
                label: "Plan credits".into(),
                used,
                remaining,
                limit,
                unit: "credits".into(),
                resets_at,
            });
        }

        if let Some(balance) = status.api_credit_balance.filter(|credits| *credits > 0) {
            let remaining_usd =
                ((balance as f64 / CREDITS_PER_DOLLAR as f64) * 1000.0).round() / 1000.0;
            balances.push(UsageBalance::ExtraCredits {
                label: "Extra credits".into(),
                remaining: balance,
                unit: "credits".into(),
                credits_per_usd: CREDITS_PER_DOLLAR,
                remaining_usd,
                in_use: plan_exhausted,
            });
        }

        Self {
            account: UsageAccount {
                id: user_id.to_string(),
                email: clean_opt(email.as_deref()),
            },
            plan: UsagePlan {
                name: plan_display_name(status),
                product_name: clean_opt(status.product_name.as_deref()),
                key: clean_opt(status.plan_key.as_deref()),
                group: clean_opt(status.plan_group.as_deref()),
                is_subscribed: status.is_subscribed,
                subscription_status: clean_opt(status.subscription_status.as_deref()),
                payment_provider: clean_opt(status.payment_provider.as_deref()),
            },
            observed_at: observed_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            windows,
            balances,
            can_chat: status.can_chat,
            chats_remaining: status.chats_remaining,
        }
    }
}

pub(crate) fn write_json(output: &mut impl Write, usage: &UsageOutput) -> Result<(), String> {
    let json =
        serde_json::to_string_pretty(usage).map_err(|_| "Could not encode usage response")?;
    writeln!(output, "{json}").map_err(|_| "Could not write usage response".to_string())
}

pub(crate) fn write_human(
    output: &mut impl Write,
    usage: &UsageOutput,
    now: DateTime<Local>,
) -> Result<(), String> {
    write!(output, "{}", format_human(usage, now))
        .map_err(|_| "Could not write usage response".to_string())
}

pub(crate) fn format_human(usage: &UsageOutput, now: DateTime<Local>) -> String {
    let mut lines = Vec::new();

    let account = usage.account.email.as_deref().unwrap_or(&usage.account.id);
    lines.push(field_line("Account:", account));

    let plan_name = usage.plan.name.as_deref().unwrap_or("Unknown");
    let plan_value = match usage.plan.subscription_status.as_deref() {
        Some(status) => format!("{plan_name} ({status})"),
        None => plan_name.to_string(),
    };
    lines.push(field_line("Plan:", &plan_value));

    let plan_credits = usage.balances.iter().find_map(|balance| match balance {
        UsageBalance::PlanCredits {
            used,
            remaining,
            limit,
            ..
        } => Some((*used, *remaining, *limit)),
        UsageBalance::ExtraCredits { .. } => None,
    });

    for window in &usage.windows {
        let display_pct = display_percent(window.used_pct);
        let bar = progress_bar(display_pct);
        let heading = format!("{}:", window.label);
        if let Some((used, remaining, limit)) = plan_credits {
            lines.push(field_line(
                &heading,
                &format!(
                    "{bar} {display_pct}% used ({} / {} credits)",
                    format_count(used),
                    format_count(limit)
                ),
            ));
            let mut sub = format!("{} remaining", format_count(remaining));
            if let Some(reset) = format_reset(window.resets_at.as_deref(), now) {
                sub.push_str(&format!(" · Resets {reset}"));
            }
            lines.push(format!("{:LABEL_WIDTH$}{sub}", ""));
        } else {
            lines.push(field_line(&heading, &format!("{bar} {display_pct}% used")));
            if let Some(reset) = format_reset(window.resets_at.as_deref(), now) {
                lines.push(format!("{:LABEL_WIDTH$}Resets {reset}", ""));
            }
        }
    }

    for balance in &usage.balances {
        if let UsageBalance::ExtraCredits {
            remaining,
            remaining_usd,
            in_use,
            ..
        } = balance
        {
            let suffix = if *in_use { " (in use)" } else { "" };
            lines.push(field_line(
                "Extra credits:",
                &format!("{} (${remaining_usd:.2}){suffix}", format_count(*remaining)),
            ));
        }
    }

    if usage.windows.is_empty() {
        if let Some(chats) = usage.chats_remaining {
            lines.push(field_line("Chats left:", &format_count(chats)));
        } else if !usage.can_chat {
            lines.push(field_line("Chat access:", "Unavailable"));
        } else if usage.balances.is_empty() {
            lines.push(field_line("Usage:", "No quota meter for this plan"));
        }
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn field_line(label: &str, value: &str) -> String {
    if label.len() + 1 >= LABEL_WIDTH {
        format!("{label} {value}")
    } else {
        format!("{label:<LABEL_WIDTH$}{value}")
    }
}

fn display_percent(used_pct: f64) -> u8 {
    if used_pct >= 100.0 {
        100
    } else {
        (used_pct.clamp(0.0, 100.0).round() as u8).min(99)
    }
}

fn progress_bar(percent: u8) -> String {
    let clamped = percent.min(100) as usize;
    let filled = (clamped * PROGRESS_BAR_WIDTH + 50) / 100;
    let filled = if clamped < 100 {
        filled.min(PROGRESS_BAR_WIDTH - 1)
    } else {
        filled
    };
    let empty = PROGRESS_BAR_WIDTH - filled;
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

fn format_reset(iso: Option<&str>, now: DateTime<Local>) -> Option<String> {
    let reset = DateTime::parse_from_rfc3339(iso?)
        .ok()?
        .with_timezone(&Local);
    let remaining = reset - now;
    if remaining <= chrono::Duration::zero() {
        return None;
    }
    let date = if reset.year() == now.year() {
        reset.format("%b %-d").to_string()
    } else {
        reset.format("%b %-d, %Y").to_string()
    };
    let days = (reset.date_naive() - now.date_naive()).num_days();
    Some(match days {
        0 => match remaining.num_hours() {
            0 => "in less than 1 hour".to_string(),
            1 => "in 1 hour".to_string(),
            hours => format!("in {hours} hours"),
        },
        1 => format!("Tomorrow ({date})"),
        2..=7 => format!("in {days} days ({date})"),
        _ => date,
    })
}

fn clean_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn compute_duration_seconds(start: Option<&str>, end: Option<&str>) -> Option<i64> {
    let start = DateTime::parse_from_rfc3339(start?).ok()?;
    let end = DateTime::parse_from_rfc3339(end?).ok()?;
    let seconds = (end - start).num_seconds();
    (seconds > 0).then_some(seconds)
}

fn window_descriptor(duration_seconds: Option<i64>) -> (&'static str, &'static str, &'static str) {
    match duration_seconds {
        // 6 to 8 days (covers a 7-day window across DST transitions).
        Some(518_400..=691_200) => ("weekly", "Weekly", "wk"),
        // 27 to 33 days (covers 28-31 day calendar months across DST), or an
        // older server that omits usage_period_start on Maple's monthly plans.
        Some(2_332_800..=2_851_200) | None => ("monthly", "Monthly", "mo"),
        Some(_) => ("billing_period", "Billing period", ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now_utc() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 6, 18, 0, 0).unwrap()
    }

    fn now_local() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap()
    }

    fn paid_status() -> BillingStatus {
        BillingStatus {
            is_subscribed: true,
            stripe_customer_id: Some("cus_secret_123".into()),
            product_id: Some("prod_max".into()),
            product_name: Some("Max".into()),
            subscription_status: Some("active".into()),
            current_period_end: Some(1_798_761_600),
            can_chat: true,
            chats_remaining: None,
            payment_provider: Some("stripe".into()),
            total_tokens: Some(10_000),
            used_tokens: Some(4_250),
            usage_period_start: Some("2026-12-01T00:00:00Z".into()),
            usage_reset_date: Some("2027-01-01T00:00:00Z".into()),
            api_credit_balance: Some(100_000),
            plan_key: Some("max".into()),
            plan_group: Some("individual".into()),
            plan_rank: Some(2.0),
            plan_display_name: Some("Max".into()),
        }
    }

    #[test]
    fn json_output_maps_paid_plan_window_and_balances_without_stripe_id() {
        let output = UsageOutput::from_status(
            "550e8400-e29b-41d4-a716-446655440000",
            Some("ben@example.com".into()),
            &paid_status(),
            now_utc(),
        );
        let mut buf = Vec::new();
        write_json(&mut buf, &output).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.ends_with('\n'));
        assert!(!text.contains("cus_secret_123"));

        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            json["account"]["id"],
            "550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(json["account"]["email"], "ben@example.com");
        assert_eq!(json["plan"]["name"], "Max");
        assert_eq!(json["plan"]["subscription_status"], "active");
        assert_eq!(json["observed_at"], "2026-12-06T18:00:00Z");

        assert_eq!(json["windows"].as_array().unwrap().len(), 1);
        let window = &json["windows"][0];
        assert_eq!(window["id"], "monthly");
        assert_eq!(window["label"], "Monthly");
        assert_eq!(window["short_label"], "mo");
        assert_eq!(window["used_pct"], 42.5);
        assert_eq!(window["remaining_pct"], 57.5);
        assert_eq!(window["period_start"], "2026-12-01T00:00:00Z");
        assert_eq!(window["resets_at"], "2027-01-01T00:00:00Z");
        assert_eq!(window["duration_seconds"], 31 * 86_400);

        assert_eq!(json["balances"].as_array().unwrap().len(), 2);
        let plan = &json["balances"][0];
        assert_eq!(plan["id"], "plan_credits");
        assert_eq!(plan["used"], 4_250);
        assert_eq!(plan["remaining"], 5_750);
        assert_eq!(plan["limit"], 10_000);
        assert_eq!(plan["unit"], "credits");
        assert_eq!(plan["resets_at"], "2027-01-01T00:00:00Z");

        let extra = &json["balances"][1];
        assert_eq!(extra["id"], "extra_credits");
        assert_eq!(extra["remaining"], 100_000);
        assert_eq!(extra["unit"], "credits");
        assert_eq!(extra["credits_per_usd"], 1_000);
        assert_eq!(extra["remaining_usd"], 100.0);
        assert_eq!(extra["in_use"], false);
    }

    #[test]
    fn json_output_omits_missing_optional_fields() {
        let status = BillingStatus {
            product_name: None,
            plan_display_name: None,
            plan_key: None,
            plan_group: None,
            subscription_status: None,
            payment_provider: None,
            usage_period_start: None,
            usage_reset_date: None,
            ..paid_status()
        };

        let output = UsageOutput::from_status("user-1", None, &status, now_utc());
        let mut buf = Vec::new();
        write_json(&mut buf, &output).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&buf).unwrap();

        assert_eq!(json["account"], serde_json::json!({ "id": "user-1" }));
        assert_eq!(json["plan"], serde_json::json!({ "is_subscribed": true }));
        assert!(json.get("chats_remaining").is_none());

        let window = &json["windows"][0];
        assert!(window.get("period_start").is_none());
        assert!(window.get("resets_at").is_none());
        assert!(window.get("duration_seconds").is_none());
        assert!(json["balances"][0].get("resets_at").is_none());
    }

    #[test]
    fn json_output_omits_zero_extra_credits_and_caps_unexhausted_pct() {
        let mut status = paid_status();
        status.used_tokens = Some(99_999);
        status.total_tokens = Some(100_000);
        status.api_credit_balance = Some(0);

        let output = UsageOutput::from_status("user-1", None, &status, now_utc());
        assert_eq!(output.windows[0].used_pct, 99.99);
        assert_eq!(output.windows[0].remaining_pct, 0.01);
        assert_eq!(output.balances.len(), 1);
        assert!(matches!(
            output.balances[0],
            UsageBalance::PlanCredits { remaining: 1, .. }
        ));

        let human = format_human(&output, now_local());
        assert!(human.contains("99% used (99,999 / 100,000 credits)"));
        assert!(!human.contains("Extra credits:"));
    }

    #[test]
    fn progress_bar_keeps_one_segment_empty_near_exhaustion() {
        assert_eq!(progress_bar(98), "███████████████████░");
        assert_eq!(progress_bar(99), "███████████████████░");
    }

    #[test]
    fn exhausted_plan_marks_extra_credits_in_use() {
        let mut status = paid_status();
        status.used_tokens = Some(12_000);
        status.total_tokens = Some(10_000);
        status.api_credit_balance = Some(25_500);

        let output = UsageOutput::from_status("user-1", Some("a@b.c".into()), &status, now_utc());
        assert_eq!(output.windows[0].used_pct, 100.0);
        assert_eq!(output.windows[0].remaining_pct, 0.0);
        assert!(matches!(
            output.balances[0],
            UsageBalance::PlanCredits { remaining: 0, .. }
        ));
        assert!(matches!(
            output.balances[1],
            UsageBalance::ExtraCredits {
                in_use: true,
                remaining_usd,
                ..
            } if remaining_usd == 25.5
        ));

        let human = format_human(&output, now_local());
        assert!(human.contains("████████████████████ 100% used (12,000 / 10,000 credits)"));
        assert!(human.contains("Extra credits:  25,500 ($25.50) (in use)"));
    }

    #[test]
    fn human_output_renders_paid_plan_cleanly() {
        let reset = now_local() + chrono::Duration::days(5);
        let mut status = paid_status();
        status.usage_period_start = Some((reset - chrono::Duration::days(30)).to_rfc3339());
        status.usage_reset_date = Some(reset.to_rfc3339());
        let output =
            UsageOutput::from_status("user-1", Some("ben@example.com".into()), &status, now_utc());
        let human = format_human(&output, now_local());
        assert_eq!(
            human,
            concat!(
                "Account:        ben@example.com\n",
                "Plan:           Max (active)\n",
                "Monthly:        █████████░░░░░░░░░░░ 43% used (4,250 / 10,000 credits)\n",
                "                5,750 remaining · Resets in 5 days (Dec 11)\n",
                "Extra credits:  100,000 ($100.00)\n",
            )
        );
    }

    #[test]
    fn write_helpers_report_io_errors() {
        let output = UsageOutput::from_status("user-1", None, &paid_status(), now_utc());
        assert_eq!(
            write_json(&mut std::io::Cursor::new(&mut [][..]), &output).unwrap_err(),
            "Could not write usage response"
        );
        assert_eq!(
            write_human(&mut std::io::Cursor::new(&mut [][..]), &output, now_local()).unwrap_err(),
            "Could not write usage response"
        );
    }

    #[test]
    fn free_plan_without_quota_meter_shows_chats_remaining() {
        let status = BillingStatus {
            is_subscribed: false,
            product_name: Some("Free".into()),
            plan_key: Some("free".into()),
            plan_group: Some("free".into()),
            plan_display_name: Some("Free".into()),
            can_chat: true,
            chats_remaining: Some(5),
            ..BillingStatus::default()
        };
        let output = UsageOutput::from_status("guest-1", None, &status, now_utc());
        assert!(output.windows.is_empty());
        assert!(output.balances.is_empty());
        assert_eq!(output.chats_remaining, Some(5));

        let human = format_human(&output, now_local());
        assert_eq!(
            human,
            concat!(
                "Account:        guest-1\n",
                "Plan:           Free\n",
                "Chats left:     5\n",
            )
        );
    }

    #[test]
    fn non_monthly_window_durations_select_accurate_labels() {
        assert_eq!(
            window_descriptor(Some(7 * 86_400)),
            ("weekly", "Weekly", "wk")
        );
        assert_eq!(
            window_descriptor(Some(28 * 86_400)),
            ("monthly", "Monthly", "mo")
        );
        assert_eq!(
            window_descriptor(Some(31 * 86_400)),
            ("monthly", "Monthly", "mo")
        );
        assert_eq!(window_descriptor(None), ("monthly", "Monthly", "mo"));
        assert_eq!(
            window_descriptor(Some(90 * 86_400)),
            ("billing_period", "Billing period", "")
        );
    }

    #[test]
    fn invalid_or_inverted_period_bounds_yield_no_duration() {
        assert_eq!(
            compute_duration_seconds(Some("2026-12-10T00:00:00Z"), Some("2026-12-01T00:00:00Z")),
            None
        );
        assert_eq!(
            compute_duration_seconds(Some("2026-12-01T00:00:00Z"), Some("2026-12-01T00:00:00Z")),
            None
        );
        assert_eq!(
            compute_duration_seconds(Some("not-a-date"), Some("2026-12-01T00:00:00Z")),
            None
        );
    }
}
