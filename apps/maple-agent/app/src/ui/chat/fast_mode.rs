//! Presentation state and billing-derived cost-multiplier formatting for
//! first-class Fast mode (`fast_variant` in `/v1/models/catalog`).

use gpui::SharedString;
use maple_agent::agent::{catalog_fast_variant, catalog_is_fast_variant_entry};

use crate::billing::UsagePrices;
use crate::ui::i18n::{MessageCache, tr};

/// Precomputed UI state for the composer's Fast toggle so `render_*` does zero
/// catalog scanning, price math, or string formatting per frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FastModePresentation {
    pub(super) base_model_id: String,
    pub(super) fast_model_id: String,
    pub(super) available: bool,
    pub(super) active: bool,
    pub(super) tooltip: SharedString,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FastCostMultiplier {
    Uniform(String),
    UniformWithCached { ratio: String, cached: String },
    Split { input: String, output: String },
}

pub(super) fn format_multiplier_number(ratio: f64) -> String {
    let rounded = ratio.round();
    if (ratio - rounded).abs() <= 0.05 {
        format!("{}x", rounded as i64)
    } else {
        let one_decimal = (ratio * 10.0).round() / 10.0;
        format!("{one_decimal:.1}x")
    }
}

/// Dynamically compute the usage cost multiplier between `base_id` and
/// `fast_id` from `GET /v1/maple/usage/prices`. Returns `None` when prices are
/// loading, missing, or invalid.
pub(super) fn compute_fast_cost_multiplier(
    base_id: &str,
    fast_id: &str,
    prices: Option<&UsagePrices>,
) -> Option<FastCostMultiplier> {
    let models = &prices?.models;
    let base = models.iter().find(|entry| entry.id == base_id)?;
    let fast = models.iter().find(|entry| entry.id == fast_id)?;

    let base_cached = base.cached_input.unwrap_or(base.input);
    let fast_cached = fast.cached_input.unwrap_or(fast.input);
    if !base.input.is_finite()
        || !base.output.is_finite()
        || !base_cached.is_finite()
        || !fast.input.is_finite()
        || !fast.output.is_finite()
        || !fast_cached.is_finite()
        || base.input <= 0.0
        || base.output <= 0.0
        || base_cached <= 0.0
        || fast.input <= 0.0
        || fast.output <= 0.0
        || fast_cached <= 0.0
    {
        return None;
    }

    let r_in = fast.input / base.input;
    let r_out = fast.output / base.output;
    let r_cached = fast_cached / base_cached;
    if !r_in.is_finite() || !r_out.is_finite() || !r_cached.is_finite() {
        return None;
    }

    let max_all = r_in.max(r_out).max(r_cached);
    let min_all = r_in.min(r_out).min(r_cached);
    if max_all - min_all <= 0.02 * max_all {
        return Some(FastCostMultiplier::Uniform(format_multiplier_number(r_out)));
    }

    let max_io = r_in.max(r_out);
    let min_io = r_in.min(r_out);
    if max_io - min_io <= 0.02 * max_io {
        let cached_diff = (r_cached - r_out).abs() / r_cached.max(r_out);
        if cached_diff > 0.15 {
            return Some(FastCostMultiplier::UniformWithCached {
                ratio: format_multiplier_number(r_out),
                cached: format_multiplier_number(r_cached),
            });
        }
        return Some(FastCostMultiplier::Uniform(format_multiplier_number(r_out)));
    }

    Some(FastCostMultiplier::Split {
        input: format_multiplier_number(r_in),
        output: format_multiplier_number(r_out),
    })
}

fn localized_cost(
    cost: Option<FastCostMultiplier>,
    messages: &MessageCache,
) -> Option<SharedString> {
    match cost? {
        FastCostMultiplier::Uniform(ratio) => {
            Some(messages.get("chat-fast-cost-uniform", [("ratio", ratio.into())]))
        }
        FastCostMultiplier::UniformWithCached { ratio, cached } => Some(messages.get(
            "chat-fast-cost-cached",
            [("ratio", ratio.into()), ("cached", cached.into())],
        )),
        FastCostMultiplier::Split { input, output } => Some(messages.get(
            "chat-fast-cost-split",
            [("input", input.into()), ("output", output.into())],
        )),
    }
}

fn localized_speed(
    variant: &maple_sdk::CatalogFastVariant,
    messages: &MessageCache,
) -> SharedString {
    if let Some(label) = variant
        .speed_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        return messages.get(
            "chat-fast-speed-faster",
            [("speed", label.to_string().into())],
        );
    }
    if let Some(multiplier) = variant
        .speed_multiplier
        .filter(|value| value.is_finite() && *value > 0.0)
    {
        let label = format!("~{}", format_multiplier_number(multiplier));
        return messages.get("chat-fast-speed-faster", [("speed", label.into())]);
    }
    tr("chat-fast-speed-generic")
}

/// Build precomputed composer Fast toggle state from the current selection,
/// catalog metadata, and cached billing prices.
pub(super) fn build_presentation(
    selected_model: Option<&str>,
    catalog: Option<&maple_sdk::ModelCatalogResponse>,
    prices: Option<&UsagePrices>,
    messages: &MessageCache,
) -> Option<FastModePresentation> {
    let selected = selected_model?;
    let catalog = catalog?;
    let (base, variant) = catalog_fast_variant(catalog, selected)?;

    let active = variant.available
        && (selected == variant.model_id || catalog_is_fast_variant_entry(catalog, selected));
    let speed = localized_speed(variant, messages);
    let cost = localized_cost(
        compute_fast_cost_multiplier(&base.id, &variant.model_id, prices),
        messages,
    );
    let tooltip = if !variant.available {
        match cost {
            Some(cost) => messages.get(
                "chat-fast-tooltip-locked",
                [
                    ("speed", speed.to_string().into()),
                    ("cost", cost.to_string().into()),
                ],
            ),
            None => messages.get(
                "chat-fast-tooltip-locked-no-cost",
                [("speed", speed.to_string().into())],
            ),
        }
    } else {
        let cost = cost.unwrap_or_else(|| tr("chat-fast-cost-higher"));
        let key = match (active, variant.experimental) {
            (true, true) => "chat-fast-tooltip-on-experimental",
            (true, false) => "chat-fast-tooltip-on",
            (false, true) => "chat-fast-tooltip-off-experimental",
            (false, false) => "chat-fast-tooltip-off",
        };
        messages.get(
            key,
            [
                ("speed", speed.to_string().into()),
                ("cost", cost.to_string().into()),
            ],
        )
    };

    Some(FastModePresentation {
        base_model_id: base.id.clone(),
        fast_model_id: variant.model_id.clone(),
        available: variant.available,
        active,
        tooltip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_billing::UsagePrice;

    fn sample_prices() -> UsagePrices {
        UsagePrices {
            credits_per_usd: 1000.0,
            unit: "credits_per_million_tokens".into(),
            models: vec![
                UsagePrice {
                    id: "deepseek-v4-1-flash-1214".into(),
                    display_name: "DeepSeek 1214".into(),
                    input: 150.0,
                    cached_input: Some(7.0),
                    output: 800.0,
                    price_may_vary: false,
                },
                UsagePrice {
                    id: "deepseek-v4-1-flash-1214-fast".into(),
                    display_name: "DeepSeek 1214 Fast".into(),
                    input: 1200.0,
                    cached_input: Some(56.0),
                    output: 6400.0,
                    price_may_vary: false,
                },
            ],
        }
    }

    #[test]
    fn computes_uniform_split_and_cached_cost_multipliers() {
        let prices = sample_prices();
        assert_eq!(
            compute_fast_cost_multiplier(
                "deepseek-v4-1-flash-1214",
                "deepseek-v4-1-flash-1214-fast",
                Some(&prices)
            ),
            Some(FastCostMultiplier::Uniform("8x".into()))
        );
        assert_eq!(
            compute_fast_cost_multiplier(
                "deepseek-v4-1-flash-1214",
                "deepseek-v4-1-flash-1214-fast",
                None
            ),
            None
        );

        let uneven = UsagePrices {
            credits_per_usd: 1000.0,
            unit: "credits_per_million_tokens".into(),
            models: vec![
                UsagePrice {
                    id: "m".into(),
                    display_name: "M".into(),
                    input: 100.0,
                    cached_input: Some(10.0),
                    output: 400.0,
                    price_may_vary: false,
                },
                UsagePrice {
                    id: "m-fast".into(),
                    display_name: "M Fast".into(),
                    input: 500.0,
                    cached_input: Some(50.0),
                    output: 3200.0,
                    price_may_vary: false,
                },
            ],
        };
        assert_eq!(
            compute_fast_cost_multiplier("m", "m-fast", Some(&uneven)),
            Some(FastCostMultiplier::Split {
                input: "5x".into(),
                output: "8x".into(),
            })
        );
    }

    #[test]
    fn builds_available_locked_and_fallback_presentations() {
        let catalog: maple_sdk::ModelCatalogResponse = serde_json::from_value(serde_json::json!({
            "object": "list",
            "data": [
                {
                    "id": "deepseek-v4-1-flash-1214",
                    "fast_variant": {
                        "model_id": "deepseek-v4-1-flash-1214-fast",
                        "available": true,
                        "speed_multiplier": 3.0,
                        "speed_label": "~3x",
                        "required_plan": "max",
                        "experimental": true,
                        "badges": ["Experimental"]
                    }
                },
                {
                    "id": "deepseek-v4-1-flash-1214-fast",
                    "variant_of": "deepseek-v4-1-flash-1214",
                    "variant_kind": "fast"
                },
                {
                    "id": "glm-5-3"
                }
            ]
        }))
        .unwrap();
        let messages = MessageCache::default();
        let prices = sample_prices();

        let off = build_presentation(
            Some("deepseek-v4-1-flash-1214"),
            Some(&catalog),
            Some(&prices),
            &messages,
        )
        .expect("fast presentation");
        assert!(off.available && !off.active);
        assert_eq!(
            off.tooltip.as_ref(),
            "Fast mode · ~3x faster · 8x usage cost · Experimental"
        );

        let on = build_presentation(
            Some("deepseek-v4-1-flash-1214-fast"),
            Some(&catalog),
            Some(&prices),
            &messages,
        )
        .expect("fast presentation");
        assert!(on.available && on.active);
        assert_eq!(
            on.tooltip.as_ref(),
            "Fast mode on · ~3x faster · 8x usage cost · Experimental"
        );

        let fallback = build_presentation(
            Some("deepseek-v4-1-flash-1214"),
            Some(&catalog),
            None,
            &messages,
        )
        .expect("fallback presentation");
        assert_eq!(
            fallback.tooltip.as_ref(),
            "Fast mode · ~3x faster · Higher usage cost · Experimental"
        );

        assert!(
            build_presentation(Some("glm-5-3"), Some(&catalog), Some(&prices), &messages).is_none()
        );

        let locked_catalog: maple_sdk::ModelCatalogResponse =
            serde_json::from_value(serde_json::json!({
                "object": "list",
                "data": [{
                    "id": "deepseek-v4-1-flash-1214",
                    "fast_variant": {
                        "model_id": "deepseek-v4-1-flash-1214-fast",
                        "available": false,
                        "speed_multiplier": 3.0,
                        "speed_label": "~3x",
                        "required_plan": "max",
                        "experimental": true
                    }
                }]
            }))
            .unwrap();
        let locked = build_presentation(
            Some("deepseek-v4-1-flash-1214"),
            Some(&locked_catalog),
            Some(&prices),
            &messages,
        )
        .expect("locked presentation");
        assert!(!locked.available && !locked.active);
        assert_eq!(
            locked.tooltip.as_ref(),
            "Fast mode (Max) · ~3x faster · 8x usage cost · Upgrade to Max"
        );
    }
}
