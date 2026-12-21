//! Sidebar plan card data derived from the Maple billing status. The HTTP
//! client lives in the `maple-billing` crate.

// This module is the desktop frontend's boundary. A headless build (no
// `desktop` feature) uses only a few entry points, so the rest is unused
// there by design.
#![cfg_attr(not(feature = "desktop"), allow(dead_code))]

pub use maple_billing::{
    ApiKeyBillingItem, ApiKeyBillingList, BillingClient, BillingError, BillingStatus,
    CREDITS_PER_DOLLAR, CheckoutRequest, CreditPurchaseRequest, MAX_CREDIT_PURCHASE_DOLLARS,
    MIN_CREDIT_PURCHASE_DOLLARS, PaymentMethod, Product, UpdateApiKeyCapsRequest, UsagePrices,
    UsageQuery, UsageRequestsPage, UsageSummary,
};
/// Usage history rows, read only by the desktop Usage page.
#[cfg(feature = "desktop")]
pub use maple_billing::{
    UsageApiKeySummary, UsageCounts, UsageDayRow, UsageModelLabels, UsageMonthRow, UsageRequest,
};

/// Where checkout and the customer portal send the browser afterwards.
/// The desktop app has no URL scheme yet, so these are the web app's
/// pages on the compiled channel's web host.
pub use crate::profile::{CHECKOUT_CANCEL_URL, CHECKOUT_SUCCESS_URL, WEB_URL as PORTAL_RETURN_URL};
/// Where a credit checkout sends the browser: the web app, which shows the
/// confirmation in its API settings. The desktop app needs no callback; the
/// billing service credits the account from the payment provider's webhook.
pub use crate::profile::{CREDITS_CANCEL_URL, CREDITS_SUCCESS_URL};
/// The channel's web pricing page, for plans this app cannot start itself.
pub const PRICING_URL: &str = crate::profile::PRICING_URL;

/// The channel's web invite settings page.
pub fn invite_url() -> String {
    format!("{PORTAL_RETURN_URL}/settings/invite")
}

/// Plan tier derived from the product name, the way the web app gates
/// features (`hasProAccess`, `hasApiAccess`, tier ordering).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum PlanTier {
    Free,
    Pro,
    Max,
    Team,
}

impl PlanTier {
    pub fn from_product_name(name: Option<&str>) -> Self {
        let name = name.unwrap_or_default().to_ascii_lowercase();
        if name.contains("team") {
            Self::Team
        } else if name.contains("max") {
            Self::Max
        } else if name.contains("pro") {
            Self::Pro
        } else {
            Self::Free
        }
    }

    /// The tier of a plan billing described, or of its name when billing
    /// sent no description (an older server, or a product it does not
    /// recognize). Any described individual plan ranked at or above the
    /// second one reads as Max, the top individual tier this app tells apart.
    pub fn from_plan(group: Option<&str>, rank: Option<f64>, name: Option<&str>) -> Self {
        match group.map(str::trim).filter(|group| !group.is_empty()) {
            Some("free") => Self::Free,
            Some("team") => Self::Team,
            Some(_) if rank.is_some_and(|rank| rank >= 2.0) => Self::Max,
            Some(_) => Self::Pro,
            None => Self::from_product_name(name),
        }
    }

    /// API keys and credits need Pro or better (`hasApiAccess` on the web).
    pub fn has_api_access(self) -> bool {
        self >= Self::Pro
    }

    /// Plans the app lists for sale: Pro, Max, and Team, like the web
    /// pricing page. Unknown names read as Free.
    pub fn is_for_sale(self) -> bool {
        self >= Self::Pro
    }
}

/// What one billing reading means for Maple Work, which is not available
/// on the Free plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanAccess {
    /// The billing service names the Free plan.
    Blocked,
    /// Any other plan the billing service names, including one this build
    /// does not know.
    Allowed,
    /// No reading: offline, timed out, or an error. OpenSecret enforces
    /// access either way, so a billing outage never locks out a paid plan.
    Unknown,
}

impl PlanAccess {
    pub fn from_status(status: &Result<BillingStatus, String>) -> Self {
        match status {
            Ok(status) if names_free_plan(status) => Self::Blocked,
            Ok(_) => Self::Allowed,
            Err(_) => Self::Unknown,
        }
    }

    /// Whether the plan gate is up after this reading, given whether it
    /// was: only a Free reading raises it, and only a reading of another
    /// plan lowers it.
    pub fn gated(self, was_gated: bool) -> bool {
        match self {
            Self::Blocked => true,
            Self::Allowed => false,
            Self::Unknown => was_gated,
        }
    }
}

/// Plan requests in the order they started, the app's and Settings' alike.
static PLAN_REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A plan answer as the themes see it: the tier billing named, if any, and
/// when its request started. The app and Settings each ask, so answers can
/// land out of order; ordering them by request keeps an older answer, or a
/// failed one, from undoing a newer reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlanReading {
    pub(crate) tier: Option<PlanTier>,
    pub(crate) asked: u64,
}

impl PlanReading {
    /// The stamp for a plan request starting now.
    pub(crate) fn ask() -> u64 {
        PLAN_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// An answer that just arrived to a request made now.
    #[cfg(test)]
    pub(crate) fn now(tier: Option<PlanTier>) -> Self {
        Self {
            tier,
            asked: Self::ask(),
        }
    }

    /// Whether this answer replaces `held`: it names a plan, and nothing is
    /// held or its request started after the one `held` answered.
    pub(crate) fn replaces(self, held: Self) -> bool {
        self.tier.is_some() && (held.tier.is_none() || self.asked > held.asked)
    }
}

/// The tier a product name spells out as a whole word ("Max Plan", "Pro
/// (annual)"), for a status billing did not describe. Unlike
/// [`PlanTier::from_product_name`], a name that only contains one
/// ("Prototype", "Maximum") or names no plan this build knows is no
/// reading, so it can neither grant a theme nor take one away.
fn named_tier(name: &str) -> Option<PlanTier> {
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .collect();
    [
        ("team", PlanTier::Team),
        ("max", PlanTier::Max),
        ("pro", PlanTier::Pro),
        ("free", PlanTier::Free),
    ]
    .into_iter()
    .find(|(word, _)| words.iter().any(|named| named == word))
    .map(|(_, tier)| tier)
}

/// The billing service always names the Free plan "Free". Unlike
/// [`PlanTier::from_product_name`], a missing or unknown name is not Free
/// here: the gate needs a confirmed Free plan.
fn names_free_plan(status: &BillingStatus) -> bool {
    match status.plan_group.as_deref().map(str::trim) {
        Some(group) if !group.is_empty() => group == "free",
        _ => status
            .product_name
            .as_deref()
            .is_some_and(|name| name.trim().eq_ignore_ascii_case("free")),
    }
}

/// The plan name to show. Billing's display name can differ from
/// `product_name`, which older builds parse.
pub fn plan_display_name(status: &BillingStatus) -> Option<String> {
    [&status.plan_display_name, &status.product_name]
        .into_iter()
        .flatten()
        .map(|name| name.trim())
        .find(|name| !name.is_empty())
        .map(str::to_string)
}

/// The name to show for a product on sale.
pub fn product_display_name(product: &Product) -> &str {
    product
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(product.name.as_str())
}

/// The tier a product on sale belongs to.
pub fn product_tier(product: &Product) -> PlanTier {
    PlanTier::from_plan(
        product.plan_group.as_deref(),
        product.plan_rank,
        Some(&product.name),
    )
}

/// Preset credit purchases in whole dollars, as on the web.
pub const CREDIT_PACKAGES_DOLLARS: [u64; 4] = [20, 50, 100, 500];

/// Validation remains shared with the host; the UI formats these semantic errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreditAmountError {
    BelowMinimum,
    AboveMaximum,
    WholeDollarsRequired,
}
impl std::fmt::Display for CreditAmountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BelowMinimum => write!(f, "The minimum is ${MIN_CREDIT_PURCHASE_DOLLARS}"),
            Self::AboveMaximum => write!(
                f,
                "The maximum is ${}",
                format_count(MAX_CREDIT_PURCHASE_DOLLARS as i64)
            ),
            Self::WholeDollarsRequired => f.write_str("Enter a whole-dollar amount"),
        }
    }
}

/// Credits bought by a whole-dollar amount, or why the amount is refused.
pub fn credits_for_dollars(dollars: u64) -> Result<u64, CreditAmountError> {
    if dollars < MIN_CREDIT_PURCHASE_DOLLARS {
        Err(CreditAmountError::BelowMinimum)
    } else if dollars > MAX_CREDIT_PURCHASE_DOLLARS {
        Err(CreditAmountError::AboveMaximum)
    } else {
        Ok(dollars * CREDITS_PER_DOLLAR)
    }
}

/// Whole dollars typed for a custom credit purchase, with an optional `$`.
/// None while the field is empty.
pub fn parse_custom_dollars(text: &str) -> Option<Result<u64, CreditAmountError>> {
    let text = text.trim();
    let digits = text.strip_prefix('$').unwrap_or(text).trim();
    if digits.is_empty() {
        return None;
    }
    Some(if digits.bytes().all(|byte| byte.is_ascii_digit()) {
        // Too many digits to parse is over the maximum either way.
        credits_for_dollars(digits.parse().unwrap_or(u64::MAX))
    } else {
        Err(CreditAmountError::WholeDollarsRequired)
    })
}

/// Plan-level readings of a billing status. An extension trait because
/// the status type lives in the `maple-billing` crate.
pub trait BillingStatusExt {
    fn tier(&self) -> PlanTier;
    fn known_tier(&self) -> Option<PlanTier>;
    fn has_portal(&self) -> bool;
}

impl BillingStatusExt for BillingStatus {
    fn tier(&self) -> PlanTier {
        PlanTier::from_plan(
            self.plan_group.as_deref(),
            self.plan_rank,
            self.product_name.as_deref(),
        )
    }

    /// The tier only when billing names it: a plan group, the Free plan,
    /// or a product name this build recognizes. A missing or unknown name
    /// is `None` rather than Free, so a plan this build cannot read never
    /// takes a theme away.
    fn known_tier(&self) -> Option<PlanTier> {
        match self.plan_group.as_deref().map(str::trim) {
            Some(group) if !group.is_empty() => Some(self.tier()),
            _ => self.product_name.as_deref().and_then(named_tier),
        }
    }

    /// Whether the Stripe customer portal can manage this subscription:
    /// paid through Stripe with a customer record. Bitcoin and pass
    /// subscriptions have no portal.
    fn has_portal(&self) -> bool {
        self.stripe_customer_id.is_some()
            && self.tier() >= PlanTier::Pro
            && !matches!(
                self.payment_provider.as_deref(),
                Some("zaprite") | Some("subscription_pass")
            )
    }
}

/// "100,000" with thousands separators, for exact balances.
pub fn format_count(value: i64) -> String {
    let digits = value.abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if value < 0 {
        out.insert(0, '-');
    }
    out
}

/// "$20/month" from a product's default price; None when it has no price.
pub fn price_label(product: &Product) -> Option<String> {
    let price = product.default_price.as_ref()?;
    let amount = if price.currency.eq_ignore_ascii_case("usd") {
        if price.unit_amount % 100 == 0 {
            format!("${}", price.unit_amount / 100)
        } else {
            format!("${:.2}", price.unit_amount as f64 / 100.0)
        }
    } else {
        format!(
            "{:.2} {}",
            price.unit_amount as f64 / 100.0,
            price.currency.to_ascii_uppercase()
        )
    };
    Some(
        match price.recurring.as_ref().map(|r| r.interval.as_str()) {
            Some(interval) => format!("{amount}/{interval}"),
            None => amount,
        },
    )
}

/// Billing API base URL. Local builds allow `MAPLE_BILLING_API_URL`;
/// packaged builds use the compiled channel's public service.
pub fn configured_billing_api_url() -> String {
    let configured =
        crate::profile::runtime_value("MAPLE_BILLING_API_URL", crate::profile::BILLING_API_URL);
    let configured = configured.trim_end_matches('/');
    if configured.is_empty() {
        crate::profile::BILLING_API_URL.to_string()
    } else {
        configured.to_string()
    }
}

/// Plan quota shown in the sidebar footer: plan name, percent of the
/// quota used in the current period, the date the period resets, and the
/// extra credits that take over once the quota runs out.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PlanUsage {
    /// Semantic presentation inputs; optional for older hosts.
    #[serde(default)]
    pub product_name: Option<String>,
    #[serde(default)]
    pub reset_at: Option<String>,
    pub plan_label: String,
    pub percent_used: u8,
    pub resets_label: String,
    /// Extra credit balance; `None` from older hosts and when the billing
    /// API leaves it out.
    #[serde(default)]
    pub credit_balance: Option<i64>,
}

impl PlanUsage {
    /// Build the card data the same way the Maple web sidebar does. Returns
    /// `None` when the status has no usage meter.
    pub fn from_status(
        status: &BillingStatus,
        now: chrono::DateTime<chrono::Local>,
    ) -> Option<Self> {
        let total = status.total_tokens.filter(|total| *total > 0)?;
        let used = status.used_tokens?.max(0);
        let percent = ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
        Some(Self {
            // The name shown is billing's display name. `plan_label` keeps the
            // name every host parses to tell a paid plan, so it must not follow.
            product_name: plan_display_name(status),
            reset_at: status.usage_reset_date.clone(),
            plan_label: plan_name_label(status.product_name.as_deref()),
            // 100% means used up: just short of it reads 99%, so the
            // credits never look in use while allowance remains.
            percent_used: if used >= total {
                100
            } else {
                (percent.round() as u8).min(99)
            },
            resets_label: reset_label(status.usage_reset_date.as_deref(), now),
            credit_balance: status.api_credit_balance,
        })
    }

    /// Extra credits left to spend, when there are any.
    pub fn extra_credits(&self) -> Option<i64> {
        self.credit_balance.filter(|credits| *credits > 0)
    }

    /// The billing reading says the allowance is used up and extra credits
    /// remain, which they extend.
    pub fn on_extra_credits(&self) -> bool {
        self.percent_used >= 100 && self.extra_credits().is_some()
    }
}

fn plan_name_label(raw: Option<&str>) -> String {
    let cleaned = raw
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Pro");
    let has_plan_suffix = cleaned
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case("plan"));
    if has_plan_suffix {
        cleaned.to_string()
    } else {
        format!("{cleaned} Plan")
    }
}

/// Text after "Resets" in the card, matching `formatResetDate` in the web app.
fn reset_label(iso: Option<&str>, now: chrono::DateTime<chrono::Local>) -> String {
    let Some(reset) = iso
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&chrono::Local))
    else {
        return "Monthly".to_string();
    };
    let remaining = reset - now;
    if remaining < chrono::Duration::zero() {
        return "Monthly".to_string();
    }
    let days = (reset.date_naive() - now.date_naive()).num_days();
    match days {
        0 => match remaining.num_hours() {
            0 => "in less than 1 hour".to_string(),
            1 => "in 1 hour".to_string(),
            hours => format!("in {hours} hours"),
        },
        1 => "Tomorrow".to_string(),
        2..=7 => format!("in {days} days"),
        _ => reset.format("%b %-d").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_billing_destinations_use_the_compiled_web_profile() {
        assert_eq!(PORTAL_RETURN_URL, crate::profile::WEB_URL);
        assert_eq!(PRICING_URL, format!("{PORTAL_RETURN_URL}/pricing"));
        assert_eq!(invite_url(), format!("{PORTAL_RETURN_URL}/settings/invite"));
        assert_eq!(CHECKOUT_SUCCESS_URL, format!("{PRICING_URL}?success=true"));
        assert_eq!(CHECKOUT_CANCEL_URL, format!("{PRICING_URL}?canceled=true"));
        if crate::profile::PROFILE == "dev" {
            assert_eq!(PORTAL_RETURN_URL, "https://app-dev.maple.ai");
        } else {
            assert_eq!(PORTAL_RETURN_URL, "https://app.maple.ai");
        }
    }

    #[test]
    fn credit_purchases_return_to_the_web_app() {
        assert_eq!(
            CREDITS_SUCCESS_URL,
            format!("{PORTAL_RETURN_URL}/?credits_success=true")
        );
        assert_eq!(CREDITS_CANCEL_URL, format!("{PORTAL_RETURN_URL}/"));
    }

    #[test]
    fn credit_amounts_are_whole_dollars_in_range() {
        assert_eq!(credits_for_dollars(20), Ok(20_000));
        assert_eq!(credits_for_dollars(1_000), Ok(1_000_000));
        assert!(credits_for_dollars(9).is_err());
        assert!(credits_for_dollars(1_001).is_err());
        assert_eq!(parse_custom_dollars("  "), None);
        assert_eq!(parse_custom_dollars("$ 25"), Some(Ok(25_000)));
        assert_eq!(parse_custom_dollars("10"), Some(Ok(10_000)));
        assert!(matches!(parse_custom_dollars("12.5"), Some(Err(_))));
        assert!(matches!(parse_custom_dollars("-5"), Some(Err(_))));
        assert!(matches!(
            parse_custom_dollars("99999999999999999999999"),
            Some(Err(_))
        ));
        for dollars in CREDIT_PACKAGES_DOLLARS {
            assert!(credits_for_dollars(dollars).is_ok());
        }
    }

    #[test]
    fn only_pro_max_and_team_are_for_sale() {
        for (name, for_sale) in [
            ("Free", false),
            ("Unexpected", false),
            ("Pro", true),
            ("Max", true),
            ("Team", true),
        ] {
            assert_eq!(
                PlanTier::from_product_name(Some(name)).is_for_sale(),
                for_sale,
                "{name}"
            );
        }
    }

    fn reading(product: Option<&str>) -> Result<BillingStatus, String> {
        Ok(BillingStatus {
            is_subscribed: true,
            product_name: product.map(str::to_string),
            ..BillingStatus::default()
        })
    }

    #[test]
    fn only_a_free_reading_blocks_maple_work() {
        // Guests start on Free and get the same reading as any account.
        for name in ["Free", "free", " Free "] {
            assert_eq!(
                PlanAccess::from_status(&reading(Some(name))),
                PlanAccess::Blocked,
                "{name}"
            );
        }
        for name in ["Pro", "Max", "Team", "Team Plan", "Unexpected"] {
            assert_eq!(
                PlanAccess::from_status(&reading(Some(name))),
                PlanAccess::Allowed,
                "{name}"
            );
        }
        // No plan name is not a confirmed Free plan.
        assert_eq!(PlanAccess::from_status(&reading(None)), PlanAccess::Allowed);
        assert_eq!(
            PlanAccess::from_status(&Err("billing request timed out".into())),
            PlanAccess::Unknown
        );
    }

    #[test]
    fn the_gate_moves_only_on_a_definite_reading() {
        let free = PlanAccess::from_status(&reading(Some("Free")));
        let pro = PlanAccess::from_status(&reading(Some("Pro")));
        let offline = PlanAccess::from_status(&Err("offline".into()));
        assert!(free.gated(false));
        assert!(free.gated(true));
        assert!(!pro.gated(true));
        assert!(!pro.gated(false));
        // An error never blocks, and never reopens a gated account either.
        assert!(!offline.gated(false));
        assert!(offline.gated(true));
    }

    #[test]
    fn a_described_plan_overrides_what_its_name_suggests() {
        let described = |group: &str, rank: Option<f64>, name: &str| BillingStatus {
            product_name: Some(name.into()),
            plan_group: Some(group.into()),
            plan_rank: rank,
            ..Default::default()
        };
        for (status, tier) in [
            (described("individual", Some(1.0), "Max"), PlanTier::Pro),
            (described("individual", Some(2.0), "Pro"), PlanTier::Max),
            (described("individual", Some(3.0), "Studio"), PlanTier::Max),
            (described("individual", None, "Studio"), PlanTier::Pro),
            (described("team", None, "Studio"), PlanTier::Team),
            (described("free", Some(0.0), "Max"), PlanTier::Free),
            // A group this build has never seen is still a paid plan.
            (described("enterprise", None, "Studio"), PlanTier::Pro),
        ] {
            assert_eq!(status.tier(), tier, "{status:?}");
        }
        // No description: the name decides, as before.
        let named = BillingStatus {
            product_name: Some("Max".into()),
            plan_group: Some(" ".into()),
            ..Default::default()
        };
        assert_eq!(named.tier(), PlanTier::Max);

        let free = described("free", Some(0.0), "Max");
        assert_eq!(PlanAccess::from_status(&Ok(free)), PlanAccess::Blocked);
        let paid = described("individual", Some(1.0), "Free");
        assert_eq!(PlanAccess::from_status(&Ok(paid)), PlanAccess::Allowed);
    }

    #[test]
    fn display_names_come_from_billing_and_fall_back_to_the_plan_name() {
        let mut status = BillingStatus {
            product_name: Some("Max Studio".into()),
            plan_display_name: Some("Studio".into()),
            total_tokens: Some(100),
            used_tokens: Some(10),
            ..Default::default()
        };
        assert_eq!(plan_display_name(&status).as_deref(), Some("Studio"));
        let usage = PlanUsage::from_status(&status, now()).unwrap();
        assert_eq!(usage.product_name.as_deref(), Some("Studio"));
        // Hosts tell a paid plan from this label, so it keeps the parsed name.
        assert_eq!(usage.plan_label, "Max Studio Plan");

        status.plan_display_name = Some("  ".into());
        assert_eq!(plan_display_name(&status).as_deref(), Some("Max Studio"));
        status.product_name = None;
        assert_eq!(plan_display_name(&status), None);

        let product = Product {
            id: "p".into(),
            name: "Max Studio".into(),
            active: true,
            plan_group: Some("individual".into()),
            plan_rank: Some(3.0),
            display_name: Some("Studio".into()),
            ..Default::default()
        };
        assert_eq!(product_display_name(&product), "Studio");
        assert_eq!(product_tier(&product), PlanTier::Max);
        let named = Product {
            name: "Team".into(),
            ..Default::default()
        };
        assert_eq!(product_display_name(&named), "Team");
        assert_eq!(product_tier(&named), PlanTier::Team);
    }

    #[test]
    fn tiers_come_from_the_product_name() {
        assert_eq!(PlanTier::from_product_name(None), PlanTier::Free);
        assert_eq!(
            PlanTier::from_product_name(Some("Maple Pro")),
            PlanTier::Pro
        );
        assert_eq!(PlanTier::from_product_name(Some("Max Plan")), PlanTier::Max);
        assert_eq!(PlanTier::from_product_name(Some("Team")), PlanTier::Team);
        assert!(PlanTier::Pro.has_api_access());
        assert!(!PlanTier::Free.has_api_access());
    }

    /// Only a plan billing names is known: an unknown or missing product
    /// name is no reading at all, never the Free plan.
    #[test]
    fn a_tier_is_known_only_when_billing_names_the_plan() {
        let named = |group: Option<&str>, name: Option<&str>| BillingStatus {
            plan_group: group.map(Into::into),
            plan_rank: Some(2.0),
            product_name: name.map(Into::into),
            ..BillingStatus::default()
        };
        assert_eq!(
            named(None, Some("Max Plan")).known_tier(),
            Some(PlanTier::Max)
        );
        assert_eq!(named(None, Some("Free")).known_tier(), Some(PlanTier::Free));
        assert_eq!(
            named(Some("free"), Some("Starter")).known_tier(),
            Some(PlanTier::Free)
        );
        assert_eq!(
            named(Some("individual"), Some("Studio")).known_tier(),
            Some(PlanTier::Max),
            "a described plan needs no recognized name"
        );
        assert_eq!(
            named(None, Some("Studio")).known_tier(),
            None,
            "an unknown name is not Free"
        );
        assert_eq!(named(None, None).known_tier(), None, "no name is not Free");
        assert_eq!(
            named(None, Some("Pro (annual)")).known_tier(),
            Some(PlanTier::Pro)
        );
        for unnamed in ["Prototype", "Maximum", "Teamwork", "Freebie"] {
            assert_eq!(
                named(None, Some(unnamed)).known_tier(),
                None,
                "{unnamed} only contains a plan's name"
            );
        }
    }

    #[test]
    fn portal_needs_a_stripe_customer_on_a_paid_plan() {
        let mut status = BillingStatus {
            product_name: Some("Pro".into()),
            stripe_customer_id: Some("cus".into()),
            payment_provider: Some("stripe".into()),
            ..BillingStatus::default()
        };
        assert!(status.has_portal());
        status.payment_provider = Some("zaprite".into());
        assert!(!status.has_portal());
        status.payment_provider = Some("stripe".into());
        status.product_name = Some("Free".into());
        assert!(!status.has_portal());
    }

    #[test]
    fn counts_get_thousands_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(100_000), "100,000");
        assert_eq!(format_count(-1_234_567), "-1,234,567");
    }

    #[test]
    fn price_labels_are_compact() {
        let product = |amount, interval: Option<&str>| Product {
            id: "p".into(),
            name: "Pro".into(),
            description: None,
            active: true,
            default_price: Some(maple_billing::Price {
                id: "price".into(),
                currency: "usd".into(),
                unit_amount: amount,
                recurring: interval.map(|interval| maple_billing::Recurring {
                    interval: interval.into(),
                    interval_count: None,
                }),
            }),
            is_available: None,
            ..Default::default()
        };
        assert_eq!(
            price_label(&product(2000, Some("month"))).unwrap(),
            "$20/month"
        );
        assert_eq!(price_label(&product(1999, None)).unwrap(), "$19.99");
    }
    use chrono::TimeZone;

    fn now() -> chrono::DateTime<chrono::Local> {
        chrono::Local
            .with_ymd_and_hms(2026, 8, 26, 12, 0, 0)
            .unwrap()
    }

    fn status(product: &str, used: i64, total: i64, reset: &str) -> BillingStatus {
        BillingStatus {
            product_name: Some(product.to_string()),
            total_tokens: Some(total),
            used_tokens: Some(used),
            usage_reset_date: Some(reset.to_string()),
            ..BillingStatus::default()
        }
    }

    #[test]
    fn builds_card_from_status() {
        let reset = (now() + chrono::Duration::days(11)).to_rfc3339();
        let plan = PlanUsage::from_status(&status("Max", 17, 100, &reset), now()).unwrap();
        assert_eq!(plan.plan_label, "Max Plan");
        assert_eq!(plan.percent_used, 17);
        assert_eq!(plan.resets_label, "Sep 6");
    }

    #[test]
    fn keeps_existing_plan_suffix_and_clamps() {
        let plan =
            PlanUsage::from_status(&status("Pro Plan", 500, 100, "2026-08-28T12:00:00Z"), now())
                .unwrap();
        assert_eq!(plan.plan_label, "Pro Plan");
        assert_eq!(plan.percent_used, 100);
        assert_eq!(plan.resets_label, "in 2 days");
    }

    #[test]
    fn reads_one_hundred_percent_only_once_used_up() {
        let percent = |used| {
            PlanUsage::from_status(&status("Max", used, 1_000, "2026-09-06T00:00:00Z"), now())
                .unwrap()
                .percent_used
        };
        assert_eq!(percent(994), 99);
        // Rounding alone would say 100 while allowance remains.
        assert_eq!(percent(996), 99);
        assert_eq!(percent(999), 99);
        assert_eq!(percent(1_000), 100);
        assert_eq!(percent(1_200), 100);
    }

    #[test]
    fn relative_reset_labels() {
        let label =
            |reset: chrono::DateTime<chrono::Local>| reset_label(Some(&reset.to_rfc3339()), now());
        assert_eq!(
            label(now() + chrono::Duration::minutes(30)),
            "in less than 1 hour"
        );
        assert_eq!(label(now() + chrono::Duration::hours(1)), "in 1 hour");
        assert_eq!(label(now() + chrono::Duration::hours(3)), "in 3 hours");
        assert_eq!(label(now() + chrono::Duration::days(1)), "Tomorrow");
        assert_eq!(label(now() + chrono::Duration::days(5)), "in 5 days");
        assert_eq!(label(now() + chrono::Duration::days(20)), "Sep 15");
        assert_eq!(label(now() - chrono::Duration::days(1)), "Monthly");
        assert_eq!(reset_label(None, now()), "Monthly");
        assert_eq!(reset_label(Some("garbage"), now()), "Monthly");
    }

    #[test]
    fn no_meter_without_totals() {
        let mut s = status("Max", 1, 0, "2026-09-06T00:00:00Z");
        assert!(PlanUsage::from_status(&s, now()).is_none());
        s.total_tokens = Some(10);
        s.used_tokens = None;
        assert!(PlanUsage::from_status(&s, now()).is_none());
    }
    #[test]
    fn plan_usage_accepts_older_hosts_without_semantic_display_fields() {
        let plan: PlanUsage = serde_json::from_value(serde_json::json!({
            "plan_label": "Pro Plan", "percent_used": 25, "resets_label": "Tomorrow"
        }))
        .unwrap();
        assert_eq!(plan.percent_used, 25);
        assert!(plan.product_name.is_none());
        assert!(plan.reset_at.is_none());
        assert!(plan.credit_balance.is_none());
        let status = BillingStatus {
            product_name: Some("Max".into()),
            total_tokens: Some(100),
            used_tokens: Some(25),
            usage_reset_date: Some("2027-01-02T00:00:00Z".into()),
            ..Default::default()
        };
        let plan = PlanUsage::from_status(&status, chrono::Local::now()).unwrap();
        assert_eq!(plan.product_name, status.product_name);
        assert_eq!(plan.reset_at, status.usage_reset_date);
    }

    #[test]
    fn extra_credits_take_over_once_the_allowance_is_used_up() {
        let reset = "2026-09-06T00:00:00Z";
        let with = |used, credits| {
            let mut status = status("Max", used, 100, reset);
            status.api_credit_balance = credits;
            PlanUsage::from_status(&status, now()).unwrap()
        };
        // Allowance left: credits wait their turn.
        let fresh = with(40, Some(984_534));
        assert_eq!(fresh.extra_credits(), Some(984_534));
        assert!(!fresh.on_extra_credits());
        // Used up with credits: tasks keep going on them.
        let covered = with(100, Some(984_534));
        assert!(covered.on_extra_credits());
        // Used up with none, an empty balance, or none reported: no credits.
        for credits in [None, Some(0), Some(-5)] {
            let stopped = with(100, credits);
            assert_eq!(stopped.extra_credits(), None);
            assert!(!stopped.on_extra_credits());
        }
    }
}
