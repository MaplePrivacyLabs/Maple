import { describe, expect, test } from "bun:test";
import type { UsagePricesResponse } from "@/billing/usageApi";
import type { OpenSecretModel, OpenSecretModelAlias } from "@/state/LocalStateContextDef";
import {
  formatFastCostMultiplier,
  formatFastModeBanner,
  formatFastModeTooltip,
  formatFastSpeedLabel,
  resolveBaseModelForFastMode,
  resolveEffectiveRequestModel,
  resolveFastVariant,
  shouldHideFastVariantInPicker
} from "./fastMode";

const BASE_1214: OpenSecretModel = {
  id: "deepseek-v4-1-flash-1214",
  object: "model",
  created: 0,
  owned_by: "opensecret",
  display_name: "DeepSeek V4.1 Flash 1214",
  short_name: "DeepSeek 1214",
  access: "free",
  enabled: true,
  deprecated: false,
  fast_variant: {
    model_id: "deepseek-v4-1-flash-1214-fast",
    available: true,
    speed_multiplier: 3,
    speed_label: "~3x",
    required_plan: "max",
    experimental: true,
    badges: ["Experimental"]
  }
};

const FAST_1214: OpenSecretModel = {
  id: "deepseek-v4-1-flash-1214-fast",
  object: "model",
  created: 0,
  owned_by: "opensecret",
  display_name: "DeepSeek V4.1 Flash 1214 Fast",
  short_name: "DeepSeek 1214 Fast",
  access: "pro",
  enabled: true,
  deprecated: false,
  variant_of: "deepseek-v4-1-flash-1214",
  variant_kind: "fast"
};

const GLM_5_3: OpenSecretModel = {
  id: "glm-5-3",
  object: "model",
  created: 0,
  owned_by: "opensecret",
  display_name: "GLM 5.3",
  short_name: "GLM 5.3",
  access: "pro",
  enabled: true,
  deprecated: false
};

const ALIASES: OpenSecretModelAlias[] = [
  {
    id: "auto:quick",
    label: "Quick",
    short_name: "Quick",
    description: "Fast, everyday responses",
    target_model: "deepseek-v4-1-flash-1214",
    access: "free"
  },
  {
    id: "auto:powerful",
    label: "Powerful",
    short_name: "Powerful",
    description: "Deeper thinking & analysis",
    target_model: "glm-5-3",
    access: "pro"
  }
];

const PRICES: UsagePricesResponse = {
  credits_per_usd: 1000,
  unit: "credits_per_million_tokens",
  models: [
    {
      id: "deepseek-v4-1-flash-1214",
      display_name: "DeepSeek 1214",
      input: 150,
      cached_input: 7,
      output: 800,
      price_may_vary: false
    },
    {
      id: "deepseek-v4-1-flash-1214-fast",
      display_name: "DeepSeek 1214 Fast",
      input: 1200,
      cached_input: 56,
      output: 6400,
      price_may_vary: false
    }
  ]
};

describe("fastMode catalog resolution", () => {
  test("resolves fast_variant through auto:quick alias and concrete base model", () => {
    const models = [BASE_1214, FAST_1214, GLM_5_3];

    expect(resolveFastVariant("auto:quick", models, ALIASES)?.fastVariant.model_id).toBe(
      "deepseek-v4-1-flash-1214-fast"
    );
    expect(
      resolveFastVariant("deepseek-v4-1-flash-1214", models, ALIASES)?.fastVariant.model_id
    ).toBe("deepseek-v4-1-flash-1214-fast");
    expect(resolveFastVariant("auto:powerful", models, ALIASES)).toBeNull();
    expect(resolveFastVariant("glm-5-3", models, ALIASES)).toBeNull();
  });

  test("resolves effective request model only when fastMode is enabled and available", () => {
    const models = [BASE_1214, FAST_1214, GLM_5_3];
    expect(resolveEffectiveRequestModel("auto:quick", false, models, ALIASES, "auto:quick")).toBe(
      "auto:quick"
    );
    expect(resolveEffectiveRequestModel("auto:quick", true, models, ALIASES, "auto:quick")).toBe(
      "deepseek-v4-1-flash-1214-fast"
    );
    expect(resolveEffectiveRequestModel("glm-5-3", true, models, ALIASES, "auto:quick")).toBe(
      "glm-5-3"
    );

    const lockedBase: OpenSecretModel = {
      ...BASE_1214,
      fast_variant: { ...BASE_1214.fast_variant!, available: false }
    };
    expect(
      resolveEffectiveRequestModel("auto:quick", true, [lockedBase, GLM_5_3], ALIASES, "auto:quick")
    ).toBe("auto:quick");
    // Downgraded user with legacy persisted fast ID still resolves back to base model.
    expect(
      resolveBaseModelForFastMode("deepseek-v4-1-flash-1214-fast", [lockedBase], ALIASES)?.id
    ).toBe("deepseek-v4-1-flash-1214");
  });

  test("hides fast variant in picker only when its base model is present", () => {
    expect(shouldHideFastVariantInPicker(FAST_1214, [BASE_1214, FAST_1214])).toBe(true);
    expect(shouldHideFastVariantInPicker(FAST_1214, [FAST_1214])).toBe(false);
    expect(shouldHideFastVariantInPicker(BASE_1214, [BASE_1214, FAST_1214])).toBe(false);
  });
});

describe("fastMode pricing and labels", () => {
  test("formats uniform billing cost multiplier dynamically", () => {
    expect(
      formatFastCostMultiplier("deepseek-v4-1-flash-1214", "deepseek-v4-1-flash-1214-fast", PRICES)
    ).toBe("8x usage cost");
    expect(
      formatFastCostMultiplier("deepseek-v4-1-flash-1214", "deepseek-v4-1-flash-1214-fast", null)
    ).toBeNull();
  });

  test("formats uneven input/output and cached multipliers without inventing a blend", () => {
    const uneven: UsagePricesResponse = {
      credits_per_usd: 1000,
      unit: "credits_per_million_tokens",
      models: [
        {
          id: "m",
          display_name: "M",
          input: 100,
          cached_input: 10,
          output: 400,
          price_may_vary: false
        },
        {
          id: "m-fast",
          display_name: "M Fast",
          input: 500,
          cached_input: 50,
          output: 3200,
          price_may_vary: false
        }
      ]
    };
    expect(formatFastCostMultiplier("m", "m-fast", uneven)).toBe("5x input / 8x output cost");

    const cachedDiverges: UsagePricesResponse = {
      credits_per_usd: 1000,
      unit: "credits_per_million_tokens",
      models: [
        {
          id: "m",
          display_name: "M",
          input: 100,
          cached_input: 10,
          output: 400,
          price_may_vary: false
        },
        {
          id: "m-fast",
          display_name: "M Fast",
          input: 500,
          cached_input: 80,
          output: 2000,
          price_may_vary: false
        }
      ]
    };
    expect(formatFastCostMultiplier("m", "m-fast", cachedDiverges)).toBe(
      "5x usage cost (8x cached)"
    );
  });

  test("builds tooltips and mobile banners for available, locked, and loading price states", () => {
    const variant = BASE_1214.fast_variant!;
    expect(formatFastSpeedLabel(variant)).toBe("~3x");
    expect(
      formatFastModeTooltip({ fastVariant: variant, active: false, costLabel: "8x usage cost" })
    ).toBe("Fast mode · ~3x faster · 8x usage cost · Experimental");
    expect(
      formatFastModeTooltip({ fastVariant: variant, active: true, costLabel: "8x usage cost" })
    ).toBe("Fast mode on · ~3x faster · 8x usage cost · Experimental");
    expect(formatFastModeTooltip({ fastVariant: variant, active: false, costLabel: null })).toBe(
      "Fast mode · ~3x faster · Higher usage cost · Experimental"
    );
    expect(
      formatFastModeTooltip({
        fastVariant: { ...variant, available: false },
        active: false,
        costLabel: "8x usage cost"
      })
    ).toBe("Fast mode (Max) · ~3x faster · 8x usage cost · Upgrade to Max");
    expect(formatFastModeBanner({ fastVariant: variant, costLabel: "8x usage cost" })).toBe(
      "Fast mode · ~3x faster · 8x usage cost · Experimental"
    );
  });
});
