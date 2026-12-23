//! Credential-free provider topology for completion routing.
//!
//! This registry is intentionally independent from executable credentials.
//! Completion routing consumes its route eligibility and weights for every
//! completion model.

use crate::model_config::{
    DECISION_LARGE_MODEL_ID, DECISION_MEDIUM_MODEL_ID, DECISION_SMALL_MODEL_ID,
    DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
    DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID, DEEPSEEK_V4_1_FLASH_MODEL_ID,
    GLM_5_3_FLASH_MODEL_ID, GLM_5_3_MODEL_ID, GPT_OSS_120B_MODEL_ID, INKLING_2_SMALL_MODEL_ID,
    INKLING_2_SMALL_UNCENSORED_MODEL_ID, KIMI_K3_1_PRO_MODEL_ID,
};

pub(crate) const SHADOW_ROUTING_POLICY_VERSION: &str = "routing-v2-weighted-v8";
pub(crate) const MAPLE_ROUTING_POLICY_VERSION: &str = "routing-v2-maple-instances-v25";

/// A backend-owned dedicated inference deployment. Its identity is internal to
/// routing; customer pricing and accounting continue to use the Maple family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum MapleInstanceId {
    I01,
    I02,
    I03,
    I04,
}

impl MapleInstanceId {
    pub(crate) const ALL: [Self; 4] = [Self::I01, Self::I02, Self::I03, Self::I04];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ProviderId {
    Tinfoil,
    Continuum,
    Maple(MapleInstanceId),
}

impl ProviderId {
    /// Internal route identity, including the Maple deployment when present.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Tinfoil => "tinfoil",
            Self::Continuum => "continuum",
            Self::Maple(MapleInstanceId::I01) => "maple-i01",
            Self::Maple(MapleInstanceId::I02) => "maple-i02",
            Self::Maple(MapleInstanceId::I03) => "maple-i03",
            Self::Maple(MapleInstanceId::I04) => "maple-i04",
        }
    }

    /// Stable logical provider for billing, request policy and cache namespaces.
    pub(crate) const fn family_name(self) -> &'static str {
        match self {
            Self::Maple(_) => "maple",
            _ => self.as_str(),
        }
    }

    pub(crate) const fn is_maple(self) -> bool {
        matches!(self, Self::Maple(_))
    }

    /// Parses only compiled internal identities, never an arbitrary endpoint.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "tinfoil" => Some(Self::Tinfoil),
            "continuum" => Some(Self::Continuum),
            "maple-i01" => Some(Self::Maple(MapleInstanceId::I01)),
            "maple-i02" => Some(Self::Maple(MapleInstanceId::I02)),
            "maple-i03" => Some(Self::Maple(MapleInstanceId::I03)),
            "maple-i04" => Some(Self::Maple(MapleInstanceId::I04)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteSelectionSource {
    StaticSplit,
    Fallback,
    /// Routing kept the account's remembered same-model provider instead of
    /// its weighted bucket while that provider stays eligible.
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProviderSpec {
    pub(crate) id: ProviderId,
    pub(crate) weight: u16,
    pub(crate) enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModelRouteSpec {
    pub(crate) provider: ProviderId,
    pub(crate) provider_model_id: &'static str,
    pub(crate) response_model_id: &'static str,
    pub(crate) weight: u16,
    pub(crate) enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompletionModelSpec {
    pub(crate) public_model_id: &'static str,
    pub(crate) routes: &'static [ModelRouteSpec],
}

const fn completion_model(
    public_model_id: &'static str,
    routes: &'static [ModelRouteSpec],
) -> CompletionModelSpec {
    CompletionModelSpec {
        public_model_id,
        routes,
    }
}

/// The routes of a typed-decision model. These serve System One only and never take part in
/// completion routing; they are here so route health covers them like every other route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecisionModelSpec {
    pub(crate) public_model_id: &'static str,
    pub(crate) routes: &'static [ModelRouteSpec],
}

#[derive(Debug)]
pub(crate) struct ProviderRegistry {
    providers: &'static [ProviderSpec],
    completion_models: &'static [CompletionModelSpec],
    decision_models: &'static [DecisionModelSpec],
}

impl ProviderRegistry {
    pub(crate) fn provider(&self, id: ProviderId) -> Option<&ProviderSpec> {
        self.providers.iter().find(|provider| provider.id == id)
    }

    pub(crate) fn providers(&self) -> &'static [ProviderSpec] {
        self.providers
    }

    pub(crate) fn completion_model(&self, public_model_id: &str) -> Option<&CompletionModelSpec> {
        self.completion_models
            .iter()
            .find(|model| model.public_model_id == public_model_id)
    }

    pub(crate) fn completion_models(&self) -> &'static [CompletionModelSpec] {
        self.completion_models
    }

    pub(crate) fn decision_model(&self, public_model_id: &str) -> Option<&DecisionModelSpec> {
        self.decision_models
            .iter()
            .find(|model| model.public_model_id == public_model_id)
    }

    pub(crate) fn decision_models(&self) -> &'static [DecisionModelSpec] {
        self.decision_models
    }
}

const PROVIDERS: &[ProviderSpec] = &[
    ProviderSpec {
        id: ProviderId::Tinfoil,
        weight: 70,
        enabled: true,
    },
    ProviderSpec {
        id: ProviderId::Continuum,
        weight: 30,
        enabled: true,
    },
    ProviderSpec {
        id: ProviderId::Maple(MapleInstanceId::I01),
        weight: 100,
        enabled: true,
    },
    ProviderSpec {
        id: ProviderId::Maple(MapleInstanceId::I02),
        weight: 100,
        enabled: true,
    },
    ProviderSpec {
        id: ProviderId::Maple(MapleInstanceId::I03),
        weight: 100,
        enabled: true,
    },
    ProviderSpec {
        id: ProviderId::Maple(MapleInstanceId::I04),
        weight: 100,
        enabled: true,
    },
];

const GPT_OSS_120B_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: GPT_OSS_120B_MODEL_ID,
    response_model_id: GPT_OSS_120B_MODEL_ID,
    weight: 100,
    enabled: true,
}];

const GEMMA4_31B_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: "gemma4-31b",
    response_model_id: "gemma4-31b",
    weight: 100,
    enabled: true,
}];

const KIMI_K3_1_PRO_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: KIMI_K3_1_PRO_MODEL_ID,
    response_model_id: KIMI_K3_1_PRO_MODEL_ID,
    weight: 100,
    enabled: true,
}];

// Combined with the provider weights, 30 * 693 : 70 * 3 allocates healthy
// GLM 5.3 account buckets 99% to Continuum and 1% to Tinfoil. The one Tinfoil
// bucket keeps that route's health and circuit state exercised, so it stays a
// proven fallback when Continuum is unavailable.
const GLM_5_3_ROUTES: &[ModelRouteSpec] = &[
    ModelRouteSpec {
        provider: ProviderId::Continuum,
        provider_model_id: "glm-5.3",
        response_model_id: GLM_5_3_MODEL_ID,
        weight: 693,
        enabled: true,
    },
    ModelRouteSpec {
        provider: ProviderId::Tinfoil,
        provider_model_id: GLM_5_3_MODEL_ID,
        response_model_id: GLM_5_3_MODEL_ID,
        weight: 3,
        enabled: true,
    },
];

// GLM 5.3 Flash is served exclusively by Continuum (PrivateMode).
const GLM_5_3_FLASH_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Continuum,
    provider_model_id: "glm-5.3-flash",
    response_model_id: GLM_5_3_FLASH_MODEL_ID,
    weight: 700,
    enabled: true,
}];

// DeepSeek V4.1 Flash (1017) routes 100% to shared Tinfoil.
const DEEPSEEK_V4_1_FLASH_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
    response_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
    weight: 100,
    enabled: true,
}];

// DeepSeek V4.1 Flash 1214 routes 100% to dedicated hardened Gen-2 4x B300
// DEP4 guest i04 (`titanium-5`, `v0.3.0`) while i02 (`titanium-7`) serves
// experimental ultra-low-latency Fast-tier `deepseek-v4-1-flash-1214-fast`.
// Shared Tinfoil serves the 1017 checkpoint, so cross-checkpoint fallback
// happens at the Auto tier (`auto:quick`, `auto:utility`, `auto:vision`)
// rather than mixing checkpoints under one ID.
const DEEPSEEK_V4_1_FLASH_1214_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Maple(MapleInstanceId::I04),
    provider_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
    response_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
    weight: 100,
    enabled: true,
}];

// DeepSeek V4.1 Flash 1214 Fast routes 100% to dedicated hardened Gen-2
// 4x B300 TP4 guest i02 (`titanium-7`). Upstream vLLM serves the standard
// `deepseek-v4-1-flash-1214` model ID while responses and billing retain the
// `deepseek-v4-1-flash-1214-fast` public identity.
const DEEPSEEK_V4_1_FLASH_1214_FAST_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Maple(MapleInstanceId::I02),
    provider_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
    response_model_id: DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID,
    weight: 100,
    enabled: true,
}];

// Preserve coverage of the equal 50/50 dedicated HA split (i03 + i04) while i04
// is drained from production rotation.
#[cfg(test)]
const DEEPSEEK_1214_HA_TEST_ROUTES: &[ModelRouteSpec] = &[
    ModelRouteSpec {
        provider: ProviderId::Maple(MapleInstanceId::I03),
        provider_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        weight: 100,
        enabled: true,
    },
    ModelRouteSpec {
        provider: ProviderId::Maple(MapleInstanceId::I04),
        provider_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        weight: 100,
        enabled: true,
    },
];

#[cfg(test)]
pub(crate) static DEEPSEEK_1214_HA_TEST_REGISTRY: ProviderRegistry = ProviderRegistry {
    providers: PROVIDERS,
    completion_models: &[
        completion_model(
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            DEEPSEEK_1214_HA_TEST_ROUTES,
        ),
        completion_model(DEEPSEEK_V4_1_FLASH_MODEL_ID, DEEPSEEK_V4_1_FLASH_ROUTES),
        completion_model(GLM_5_3_FLASH_MODEL_ID, GLM_5_3_FLASH_ROUTES),
    ],
    decision_models: &[],
};

// Preserve coverage of the normal shared/dedicated split independently of the
// production maintenance topology. Provider multipliers allocate 1% shared and
// 99% dedicated: 70 * 10 : 100 * 693.
#[cfg(test)]
const STOCK_REPLICA_TEST_ROUTES: &[ModelRouteSpec] = &[
    ModelRouteSpec {
        provider: ProviderId::Tinfoil,
        provider_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        weight: 10,
        enabled: true,
    },
    ModelRouteSpec {
        provider: ProviderId::Maple(MapleInstanceId::I01),
        provider_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        weight: 693,
        enabled: true,
    },
];

#[cfg(test)]
pub(crate) static STOCK_REPLICA_TEST_REGISTRY: ProviderRegistry = ProviderRegistry {
    providers: PROVIDERS,
    completion_models: &[
        completion_model(DEEPSEEK_V4_1_FLASH_MODEL_ID, STOCK_REPLICA_TEST_ROUTES),
        completion_model(GLM_5_3_FLASH_MODEL_ID, GLM_5_3_FLASH_ROUTES),
    ],
    decision_models: &[],
};

// Dedicated hardened Gen-2 single-use DEP4 guest i03 (`titanium-5`, `v0.1.1`)
// serves Ben's DeepSeek V4.1 Flash 1214 Uncensored and nothing else.
const DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Maple(MapleInstanceId::I03),
    provider_model_id: DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
    response_model_id: DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
    weight: 100,
    enabled: true,
}];

// A test-only route table proves that Router V2 still supports two independent
// Maple replicas of one public model while production guests serve distinct models.
#[cfg(test)]
const DUAL_INSTANCE_TEST_ROUTES: &[ModelRouteSpec] = &[
    ModelRouteSpec {
        provider: ProviderId::Tinfoil,
        provider_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        weight: 20,
        enabled: true,
    },
    ModelRouteSpec {
        provider: ProviderId::Maple(MapleInstanceId::I01),
        provider_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        weight: 133,
        enabled: true,
    },
    ModelRouteSpec {
        provider: ProviderId::Maple(MapleInstanceId::I02),
        provider_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        response_model_id: DEEPSEEK_V4_1_FLASH_MODEL_ID,
        weight: 133,
        enabled: true,
    },
];

/// The two replicas in `DUAL_INSTANCE_TEST_ROUTES`. Guests outside this pair
/// serve other models and take no part in the synthetic registry.
#[cfg(test)]
pub(crate) const DUAL_INSTANCE_TEST_INSTANCES: [MapleInstanceId; 2] =
    [MapleInstanceId::I01, MapleInstanceId::I02];

#[cfg(test)]
const DUAL_INSTANCE_TEST_MODELS: &[CompletionModelSpec] = &[completion_model(
    DEEPSEEK_V4_1_FLASH_MODEL_ID,
    DUAL_INSTANCE_TEST_ROUTES,
)];

#[cfg(test)]
pub(crate) static DUAL_INSTANCE_TEST_REGISTRY: ProviderRegistry = ProviderRegistry {
    providers: PROVIDERS,
    completion_models: DUAL_INSTANCE_TEST_MODELS,
    decision_models: &[],
};

const LLAMA3_3_70B_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: "llama3-3-70b",
    response_model_id: "llama3-3-70b",
    weight: 100,
    enabled: true,
}];

const GPT_OSS_SAFEGUARD_120B_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: "gpt-oss-safeguard-120b",
    response_model_id: "gpt-oss-safeguard-120b",
    weight: 100,
    enabled: true,
}];

const INKLING_2_SMALL_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Tinfoil,
    provider_model_id: INKLING_2_SMALL_MODEL_ID,
    response_model_id: INKLING_2_SMALL_MODEL_ID,
    weight: 100,
    enabled: true,
}];

// Dedicated hardened Gen-2 single-use TP4 guest i01 serves Ben v4 Inkling 2
// Small Uncensored and nothing else, draining legacy 0.14.17 i02 ahead of
// Stage B cross-host rotation. Stock Inkling 2 Small on shared Tinfoil is
// never a fallback for the uncensored model.
const INKLING_2_SMALL_UNCENSORED_ROUTES: &[ModelRouteSpec] = &[ModelRouteSpec {
    provider: ProviderId::Maple(MapleInstanceId::I01),
    provider_model_id: INKLING_2_SMALL_UNCENSORED_MODEL_ID,
    response_model_id: INKLING_2_SMALL_UNCENSORED_MODEL_ID,
    weight: 100,
    enabled: true,
}];

const COMPLETION_MODELS: &[CompletionModelSpec] = &[
    completion_model(GPT_OSS_120B_MODEL_ID, GPT_OSS_120B_ROUTES),
    completion_model("gemma4-31b", GEMMA4_31B_ROUTES),
    completion_model(KIMI_K3_1_PRO_MODEL_ID, KIMI_K3_1_PRO_ROUTES),
    completion_model(INKLING_2_SMALL_MODEL_ID, INKLING_2_SMALL_ROUTES),
    completion_model(
        INKLING_2_SMALL_UNCENSORED_MODEL_ID,
        INKLING_2_SMALL_UNCENSORED_ROUTES,
    ),
    completion_model(GLM_5_3_MODEL_ID, GLM_5_3_ROUTES),
    completion_model(GLM_5_3_FLASH_MODEL_ID, GLM_5_3_FLASH_ROUTES),
    completion_model(
        DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
        DEEPSEEK_V4_1_FLASH_1214_ROUTES,
    ),
    completion_model(
        DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID,
        DEEPSEEK_V4_1_FLASH_1214_FAST_ROUTES,
    ),
    completion_model(DEEPSEEK_V4_1_FLASH_MODEL_ID, DEEPSEEK_V4_1_FLASH_ROUTES),
    completion_model(
        DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
        DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_ROUTES,
    ),
    completion_model("llama3-3-70b", LLAMA3_3_70B_ROUTES),
    completion_model("gpt-oss-safeguard-120b", GPT_OSS_SAFEGUARD_120B_ROUTES),
];

// Tinfoil serves the decision models under the same names as our public IDs. They have no
// other provider.
const fn tinfoil_decision_route(model: &'static str) -> ModelRouteSpec {
    ModelRouteSpec {
        provider: ProviderId::Tinfoil,
        provider_model_id: model,
        response_model_id: model,
        weight: 100,
        enabled: true,
    }
}

const DECISION_SMALL_ROUTES: &[ModelRouteSpec] = &[tinfoil_decision_route(DECISION_SMALL_MODEL_ID)];
const DECISION_MEDIUM_ROUTES: &[ModelRouteSpec] =
    &[tinfoil_decision_route(DECISION_MEDIUM_MODEL_ID)];
const DECISION_LARGE_ROUTES: &[ModelRouteSpec] = &[tinfoil_decision_route(DECISION_LARGE_MODEL_ID)];

const DECISION_MODELS: &[DecisionModelSpec] = &[
    DecisionModelSpec {
        public_model_id: DECISION_SMALL_MODEL_ID,
        routes: DECISION_SMALL_ROUTES,
    },
    DecisionModelSpec {
        public_model_id: DECISION_MEDIUM_MODEL_ID,
        routes: DECISION_MEDIUM_ROUTES,
    },
    DecisionModelSpec {
        public_model_id: DECISION_LARGE_MODEL_ID,
        routes: DECISION_LARGE_ROUTES,
    },
];

pub(crate) static PROVIDER_REGISTRY: ProviderRegistry = ProviderRegistry {
    providers: PROVIDERS,
    completion_models: COMPLETION_MODELS,
    decision_models: DECISION_MODELS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_config::{
        enabled_routable_completion_model_ids, AUTO_POWERFUL_MODEL_ID, AUTO_QUICK_MODEL_ID,
        DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID,
    };
    use std::collections::BTreeSet;

    #[test]
    fn retired_1017_uncensored_has_no_route_and_each_maple_guest_serves_one_distinct_model() {
        assert!(PROVIDER_REGISTRY
            .completion_model(DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID)
            .is_none());
        let i01 = ProviderId::Maple(MapleInstanceId::I01);
        let i02 = ProviderId::Maple(MapleInstanceId::I02);
        let i03 = ProviderId::Maple(MapleInstanceId::I03);
        let i04 = ProviderId::Maple(MapleInstanceId::I04);
        for model in PROVIDER_REGISTRY.completion_models() {
            if model.public_model_id != DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID {
                assert!(
                    model.routes.iter().all(|route| route.provider != i02),
                    "i02 must serve only deepseek-v4-1-flash-1214-fast, not {}",
                    model.public_model_id
                );
            }
            if model.public_model_id != INKLING_2_SMALL_UNCENSORED_MODEL_ID {
                assert!(
                    model.routes.iter().all(|route| route.provider != i01),
                    "i01 must serve only inkling-2-small-uncensored, not {}",
                    model.public_model_id
                );
            }
            if model.public_model_id != DEEPSEEK_V4_1_FLASH_1214_MODEL_ID {
                assert!(
                    model.routes.iter().all(|route| route.provider != i04),
                    "i04 must serve only deepseek-v4-1-flash-1214, not {}",
                    model.public_model_id
                );
            }
            if model.public_model_id != DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID {
                assert!(
                    model.routes.iter().all(|route| route.provider != i03),
                    "i03 must serve only deepseek-v4-1-flash-1214-uncensored, not {}",
                    model.public_model_id
                );
            }
        }
        assert!(PROVIDER_REGISTRY.provider(i02).is_some());
        assert!(PROVIDER_REGISTRY.provider(i04).is_some());
        let fast = PROVIDER_REGISTRY
            .completion_model(DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID)
            .unwrap();
        assert_eq!(
            fast.routes
                .iter()
                .map(|route| (
                    route.provider,
                    route.provider_model_id,
                    route.response_model_id,
                    route.weight,
                    route.enabled,
                ))
                .collect::<Vec<_>>(),
            vec![(
                i02,
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID,
                100,
                true,
            )]
        );
        let inkling = PROVIDER_REGISTRY
            .completion_model(INKLING_2_SMALL_UNCENSORED_MODEL_ID)
            .unwrap();
        assert_eq!(
            inkling
                .routes
                .iter()
                .map(|route| (route.provider, route.weight, route.enabled))
                .collect::<Vec<_>>(),
            vec![(i01, 100, true)]
        );
        for route in PROVIDER_REGISTRY
            .completion_model(DEEPSEEK_V4_1_FLASH_MODEL_ID)
            .unwrap()
            .routes
        {
            assert_ne!(route.provider, i01);
            assert_ne!(route.provider, i02);
            assert_ne!(route.provider, i03);
            assert_ne!(route.provider, i04);
            assert_eq!(route.provider_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        }
    }

    #[test]
    fn retired_ergo_has_no_route_i04_serves_1214_while_i02_drains_i03_serves_1214_uncensored_and_kimi_uses_shared_tinfoil(
    ) {
        let i03 = ProviderId::Maple(MapleInstanceId::I03);
        let i04 = ProviderId::Maple(MapleInstanceId::I04);
        assert!(PROVIDER_REGISTRY.completion_model("ergo").is_none());

        let kimi = PROVIDER_REGISTRY
            .completion_model(KIMI_K3_1_PRO_MODEL_ID)
            .unwrap();
        assert_eq!(
            kimi.routes
                .iter()
                .map(|route| (route.provider, route.weight, route.enabled))
                .collect::<Vec<_>>(),
            vec![(ProviderId::Tinfoil, 100, true)]
        );
        assert_eq!(kimi.routes[0].provider_model_id, KIMI_K3_1_PRO_MODEL_ID);
        assert_eq!(kimi.routes[0].response_model_id, KIMI_K3_1_PRO_MODEL_ID);

        let ds1214 = PROVIDER_REGISTRY
            .completion_model(DEEPSEEK_V4_1_FLASH_1214_MODEL_ID)
            .unwrap();
        assert_eq!(
            ds1214
                .routes
                .iter()
                .map(|route| (
                    route.provider,
                    route.provider_model_id,
                    route.response_model_id,
                    route.weight,
                    route.enabled,
                ))
                .collect::<Vec<_>>(),
            vec![(
                i04,
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                100,
                true,
            )]
        );
        // i04 serves 100% of stock DeepSeek V4.1 Flash 1214 while i02 drains for R&D,
        // and i03 serves only Ben's DeepSeek V4.1 Flash 1214 Uncensored (`v0.1.1`).
        let ds1214_uncensored = PROVIDER_REGISTRY
            .completion_model(DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID)
            .unwrap();
        assert_eq!(
            ds1214_uncensored
                .routes
                .iter()
                .map(|route| (
                    route.provider,
                    route.provider_model_id,
                    route.response_model_id,
                    route.weight,
                    route.enabled,
                ))
                .collect::<Vec<_>>(),
            vec![(
                i03,
                DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
                100,
                true,
            )]
        );
        for model in PROVIDER_REGISTRY.completion_models() {
            if model.public_model_id != DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID {
                assert!(
                    model.routes.iter().all(|route| route.provider != i03),
                    "{}",
                    model.public_model_id
                );
            }
            if model.public_model_id != DEEPSEEK_V4_1_FLASH_1214_MODEL_ID {
                assert!(
                    model.routes.iter().all(|route| route.provider != i04),
                    "{}",
                    model.public_model_id
                );
            }
        }
    }

    #[test]
    fn internal_instance_identity_is_distinct_from_logical_provider_family() {
        let mut names = BTreeSet::new();
        for instance in MapleInstanceId::ALL {
            let provider = ProviderId::Maple(instance);
            assert!(provider.is_maple());
            assert_eq!(provider.family_name(), "maple");
            assert_eq!(ProviderId::from_name(provider.as_str()), Some(provider));
            assert_ne!(provider.as_str(), provider.family_name());
            assert!(names.insert(provider.as_str()));
            assert!(PROVIDER_REGISTRY.provider(provider).is_some());
        }
        assert_eq!(
            names,
            BTreeSet::from(["maple-i01", "maple-i02", "maple-i03", "maple-i04"])
        );
        assert_ne!(
            ProviderId::Maple(MapleInstanceId::I01),
            ProviderId::Maple(MapleInstanceId::I02)
        );
        for provider in [ProviderId::Tinfoil, ProviderId::Continuum] {
            assert!(!provider.is_maple());
            assert_eq!(provider.family_name(), provider.as_str());
            assert_eq!(ProviderId::from_name(provider.as_str()), Some(provider));
        }
        assert_eq!(
            ProviderId::from_name("maple-i03"),
            Some(ProviderId::Maple(MapleInstanceId::I03))
        );
        assert_eq!(
            ProviderId::from_name("maple-i04"),
            Some(ProviderId::Maple(MapleInstanceId::I04))
        );
        // There is no i05 guest; a name is valid only when a guest is compiled in.
        for name in [
            "maple",
            "maple-i05",
            "maple-i3",
            "maple-i01.evil",
            "maple-i03.evil",
            "maple-i04.evil",
            "MAPLE-I01",
            "MAPLE-I03",
            "MAPLE-I04",
            "https://i01.tfinf.maple.ai",
            "i03.tfinf.maple.ai",
            "i04.tfinf.maple.ai",
        ] {
            assert_eq!(ProviderId::from_name(name), None);
        }
    }

    #[test]
    fn registry_is_structurally_valid_and_deterministic() {
        let registry = &PROVIDER_REGISTRY;
        let provider_ids = registry
            .providers()
            .iter()
            .map(|provider| provider.id)
            .collect::<BTreeSet<_>>();
        assert_eq!(provider_ids.len(), registry.providers().len());

        let model_ids = registry
            .completion_models()
            .iter()
            .map(|model| model.public_model_id)
            .collect::<BTreeSet<_>>();
        assert_eq!(model_ids.len(), registry.completion_models().len());

        for model in registry.completion_models() {
            assert!(!model.public_model_id.trim().is_empty());
            assert!(!model.routes.is_empty(), "{}", model.public_model_id);
            assert_ne!(model.public_model_id, AUTO_QUICK_MODEL_ID);
            assert_ne!(model.public_model_id, AUTO_POWERFUL_MODEL_ID);

            let mut route_providers = BTreeSet::new();
            for route in model.routes {
                assert!(registry.provider(route.provider).is_some());
                assert!(route_providers.insert(route.provider));
                assert!(!route.provider_model_id.trim().is_empty());
                assert!(!route.response_model_id.trim().is_empty());
                assert_eq!(route.response_model_id, model.public_model_id);
            }
        }

        let ordered_model_ids = registry
            .completion_models()
            .iter()
            .map(|model| model.public_model_id)
            .collect::<Vec<_>>();
        assert_eq!(
            ordered_model_ids,
            vec![
                GPT_OSS_120B_MODEL_ID,
                "gemma4-31b",
                KIMI_K3_1_PRO_MODEL_ID,
                INKLING_2_SMALL_MODEL_ID,
                INKLING_2_SMALL_UNCENSORED_MODEL_ID,
                GLM_5_3_MODEL_ID,
                GLM_5_3_FLASH_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
                "llama3-3-70b",
                "gpt-oss-safeguard-120b",
            ]
        );
    }

    #[test]
    fn registry_covers_exactly_enabled_routable_completion_models() {
        let expected = enabled_routable_completion_model_ids().collect::<BTreeSet<_>>();
        let registered = PROVIDER_REGISTRY
            .completion_models()
            .iter()
            .map(|model| model.public_model_id)
            .collect::<BTreeSet<_>>();

        assert_eq!(registered, expected);
    }

    #[test]
    fn registry_pins_every_provider_model_translation() {
        let routes = PROVIDER_REGISTRY
            .completion_models()
            .iter()
            .flat_map(|model| {
                model.routes.iter().map(move |route| {
                    (
                        model.public_model_id,
                        route.provider,
                        route.provider_model_id,
                        route.response_model_id,
                    )
                })
            })
            .collect::<Vec<_>>();

        assert_eq!(
            routes,
            vec![
                (
                    GPT_OSS_120B_MODEL_ID,
                    ProviderId::Tinfoil,
                    GPT_OSS_120B_MODEL_ID,
                    GPT_OSS_120B_MODEL_ID
                ),
                (
                    "gemma4-31b",
                    ProviderId::Tinfoil,
                    "gemma4-31b",
                    "gemma4-31b"
                ),
                (
                    KIMI_K3_1_PRO_MODEL_ID,
                    ProviderId::Tinfoil,
                    KIMI_K3_1_PRO_MODEL_ID,
                    KIMI_K3_1_PRO_MODEL_ID
                ),
                (
                    INKLING_2_SMALL_MODEL_ID,
                    ProviderId::Tinfoil,
                    INKLING_2_SMALL_MODEL_ID,
                    INKLING_2_SMALL_MODEL_ID
                ),
                (
                    INKLING_2_SMALL_UNCENSORED_MODEL_ID,
                    ProviderId::Maple(MapleInstanceId::I01),
                    INKLING_2_SMALL_UNCENSORED_MODEL_ID,
                    INKLING_2_SMALL_UNCENSORED_MODEL_ID
                ),
                (
                    GLM_5_3_MODEL_ID,
                    ProviderId::Continuum,
                    "glm-5.3",
                    GLM_5_3_MODEL_ID
                ),
                (
                    GLM_5_3_MODEL_ID,
                    ProviderId::Tinfoil,
                    GLM_5_3_MODEL_ID,
                    GLM_5_3_MODEL_ID
                ),
                (
                    GLM_5_3_FLASH_MODEL_ID,
                    ProviderId::Continuum,
                    "glm-5.3-flash",
                    GLM_5_3_FLASH_MODEL_ID
                ),
                (
                    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                    ProviderId::Maple(MapleInstanceId::I04),
                    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
                ),
                (
                    DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID,
                    ProviderId::Maple(MapleInstanceId::I02),
                    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                    DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID
                ),
                (
                    DEEPSEEK_V4_1_FLASH_MODEL_ID,
                    ProviderId::Tinfoil,
                    DEEPSEEK_V4_1_FLASH_MODEL_ID,
                    DEEPSEEK_V4_1_FLASH_MODEL_ID
                ),
                (
                    DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
                    ProviderId::Maple(MapleInstanceId::I03),
                    DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
                    DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID
                ),
                (
                    "llama3-3-70b",
                    ProviderId::Tinfoil,
                    "llama3-3-70b",
                    "llama3-3-70b"
                ),
                (
                    "gpt-oss-safeguard-120b",
                    ProviderId::Tinfoil,
                    "gpt-oss-safeguard-120b",
                    "gpt-oss-safeguard-120b"
                ),
            ]
        );
    }

    #[test]
    fn glm_flash_has_only_the_continuum_route() {
        let flash = PROVIDER_REGISTRY
            .completion_model(GLM_5_3_FLASH_MODEL_ID)
            .expect("Flash model");
        assert_eq!(flash.routes.len(), 1);
        assert_eq!(flash.routes[0].provider, ProviderId::Continuum);
        assert_eq!(flash.routes[0].provider_model_id, "glm-5.3-flash");
        assert!(flash.routes[0].enabled);
    }

    #[test]
    fn stock_deepseek_routes_exclusively_to_shared_tinfoil_under_one_public_identity() {
        let model = PROVIDER_REGISTRY
            .completion_model(DEEPSEEK_V4_1_FLASH_MODEL_ID)
            .expect("canonical DeepSeek model");
        assert_eq!(model.routes.len(), 1);
        let route = model.routes[0];
        assert_eq!(route.provider, ProviderId::Tinfoil);
        assert_eq!(route.weight, 100);
        assert_eq!(route.provider_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        assert_eq!(route.response_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        assert!(route.enabled);
        assert!(PROVIDER_REGISTRY
            .completion_model("deepseek-v4-1-flash-1017")
            .is_none());
    }

    #[test]
    fn deepseek_unification_preserves_auto_defaults_and_candidates() {
        use crate::inference::auto_model::auto_model_candidates;
        use crate::inference::ModelSelectionMode;
        use crate::model_config::{ModelAliasTargets, ModelPlan};
        let paid = ModelAliasTargets::for_plan(ModelPlan::Paid);
        assert_eq!(
            paid.resolve("auto:quick"),
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
        );
        assert_eq!(paid.resolve("auto:powerful"), GLM_5_3_MODEL_ID);
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoQuick, ModelPlan::Paid).unwrap(),
            [
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
                GLM_5_3_FLASH_MODEL_ID,
            ]
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoQuick, ModelPlan::Free).unwrap(),
            [
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
            ]
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoPowerful, ModelPlan::Paid).unwrap(),
            [GLM_5_3_MODEL_ID, KIMI_K3_1_PRO_MODEL_ID]
        );
    }

    #[test]
    fn decision_models_have_one_tinfoil_route_each_and_are_not_completion_models() {
        use crate::model_config::decision_models;
        let registered: Vec<&str> = PROVIDER_REGISTRY
            .decision_models()
            .iter()
            .map(|model| model.public_model_id)
            .collect();
        let configured: Vec<&str> = decision_models().iter().map(|model| model.id).collect();
        assert_eq!(registered, configured);
        for id in configured {
            let model = PROVIDER_REGISTRY.decision_model(id).expect("registered");
            assert_eq!(model.routes.len(), 1, "{id}");
            let route = model.routes[0];
            assert_eq!(route.provider, ProviderId::Tinfoil);
            assert_eq!(route.provider_model_id, id);
            assert_eq!(route.response_model_id, id);
            assert!(route.enabled);
            assert!(PROVIDER_REGISTRY.completion_model(id).is_none(), "{id}");
        }
        assert!(PROVIDER_REGISTRY
            .decision_model(GLM_5_3_FLASH_MODEL_ID)
            .is_none());
        assert!(DUAL_INSTANCE_TEST_REGISTRY.decision_models().is_empty());
    }
}
