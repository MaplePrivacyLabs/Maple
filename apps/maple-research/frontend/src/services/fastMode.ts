import type { UsagePricesResponse } from "@/billing/usageApi";
import type {
  ModelFastVariant,
  OpenSecretModel,
  OpenSecretModelAlias
} from "@/state/LocalStateContextDef";

export const FAST_MODE_STORAGE_KEY = "fastModeEnabled";

export type ResolvedFastVariant = {
  baseModel: OpenSecretModel;
  fastVariant: ModelFastVariant;
};

export function isFastVariantEntry(model: OpenSecretModel): boolean {
  return model.variant_kind === "fast";
}

/**
 * Resolves the concrete base catalog model behind `selectedModelId` — following
 * `auto:*` aliases, `variant_of` links on fast entries, and `fast_variant.model_id`
 * back-references (for users who downgraded off Max with a persisted fast id).
 */
export function resolveBaseModelForFastMode(
  selectedModelId: string,
  models: readonly OpenSecretModel[],
  aliases: readonly OpenSecretModelAlias[]
): OpenSecretModel | undefined {
  if (!selectedModelId) return undefined;

  const alias = aliases.find((candidate) => candidate.id === selectedModelId);
  const concreteId = alias?.target_model || selectedModelId;

  const direct = models.find((candidate) => candidate.id === concreteId);
  if (direct) {
    if (isFastVariantEntry(direct) && direct.variant_of) {
      return models.find((candidate) => candidate.id === direct.variant_of) ?? direct;
    }
    return direct;
  }

  return models.find((candidate) => candidate.fast_variant?.model_id === concreteId);
}

/**
 * Returns the catalog's `fast_variant` metadata for `selectedModelId`, if any.
 * Absent for models without a fast tier, Team plans (server omits it), and older servers.
 */
export function resolveFastVariant(
  selectedModelId: string,
  models: readonly OpenSecretModel[],
  aliases: readonly OpenSecretModelAlias[]
): ResolvedFastVariant | null {
  const baseModel = resolveBaseModelForFastMode(selectedModelId, models, aliases);
  const fastVariant = baseModel?.fast_variant;
  if (!baseModel || !fastVariant?.model_id) return null;

  return { baseModel, fastVariant };
}

/**
 * Effective model ID sent to OpenSecret for chat requests and reasoning-control
 * resolution. Only routes to `fastVariant.model_id` when `fastMode` is enabled
 * AND the server marked `fast_variant.available === true`.
 */
export function resolveEffectiveRequestModel(
  selectedModelId: string,
  fastMode: boolean,
  models: readonly OpenSecretModel[],
  aliases: readonly OpenSecretModelAlias[],
  fallbackModelId: string
): string {
  const effectiveSelected = selectedModelId || fallbackModelId;
  if (!fastMode) return effectiveSelected;

  const resolved = resolveFastVariant(effectiveSelected, models, aliases);
  if (resolved?.fastVariant.available) {
    return resolved.fastVariant.model_id;
  }

  return effectiveSelected;
}

/**
 * True when `model` is a fast variant whose base model is also listed, so new
 * clients can hide it from the model dropdown and bind it to the composer toggle.
 */
export function shouldHideFastVariantInPicker(
  model: OpenSecretModel,
  models: readonly OpenSecretModel[]
): boolean {
  if (!isFastVariantEntry(model) || !model.variant_of) return false;
  return models.some((candidate) => candidate.id === model.variant_of);
}

export function formatMultiplierNumber(ratio: number): string {
  const roundedInt = Math.round(ratio);
  if (Math.abs(ratio - roundedInt) <= 0.05) {
    return `${roundedInt}x`;
  }
  return `${Number(ratio.toFixed(1))}x`;
}

/**
 * Dynamically computes the usage cost multiplier between `baseModelId` and
 * `fastModelId` from `GET /v1/maple/usage/prices`. Returns `null` when prices
 * are still loading, unavailable, or invalid so callers degrade gracefully.
 */
export function formatFastCostMultiplier(
  baseModelId: string,
  fastModelId: string,
  prices?: UsagePricesResponse | null
): string | null {
  if (!prices?.models?.length) return null;

  const base = prices.models.find((entry) => entry.id === baseModelId);
  const fast = prices.models.find((entry) => entry.id === fastModelId);
  if (!base || !fast) return null;

  const baseCached = base.cached_input ?? base.input;
  const fastCached = fast.cached_input ?? fast.input;
  if (
    !Number.isFinite(base.input) ||
    !Number.isFinite(base.output) ||
    !Number.isFinite(baseCached) ||
    !Number.isFinite(fast.input) ||
    !Number.isFinite(fast.output) ||
    !Number.isFinite(fastCached) ||
    base.input <= 0 ||
    base.output <= 0 ||
    baseCached <= 0 ||
    fast.input <= 0 ||
    fast.output <= 0 ||
    fastCached <= 0
  ) {
    return null;
  }

  const rIn = fast.input / base.input;
  const rOut = fast.output / base.output;
  const rCached = fastCached / baseCached;
  if (!Number.isFinite(rIn) || !Number.isFinite(rOut) || !Number.isFinite(rCached)) {
    return null;
  }

  const maxRatio = Math.max(rIn, rOut, rCached);
  const minRatio = Math.min(rIn, rOut, rCached);
  if (maxRatio - minRatio <= 0.02 * maxRatio) {
    return `${formatMultiplierNumber(rOut)} usage cost`;
  }

  const maxInOut = Math.max(rIn, rOut);
  const minInOut = Math.min(rIn, rOut);
  if (maxInOut - minInOut <= 0.02 * maxInOut) {
    const cachedDiff = Math.abs(rCached - rOut) / Math.max(rCached, rOut);
    if (cachedDiff > 0.15) {
      return `${formatMultiplierNumber(rOut)} usage cost (${formatMultiplierNumber(rCached)} cached)`;
    }
    return `${formatMultiplierNumber(rOut)} usage cost`;
  }

  return `${formatMultiplierNumber(rIn)} input / ${formatMultiplierNumber(rOut)} output cost`;
}

export function formatFastSpeedLabel(fastVariant: ModelFastVariant): string {
  const explicit = fastVariant.speed_label?.trim();
  if (explicit) return explicit;
  if (
    typeof fastVariant.speed_multiplier === "number" &&
    Number.isFinite(fastVariant.speed_multiplier) &&
    fastVariant.speed_multiplier > 0
  ) {
    return `~${formatMultiplierNumber(fastVariant.speed_multiplier)}`;
  }
  return "Faster";
}

export function formatFastModeTooltip({
  fastVariant,
  active,
  costLabel
}: {
  fastVariant: ModelFastVariant;
  active: boolean;
  costLabel: string | null;
}): string {
  const speedLabel = formatFastSpeedLabel(fastVariant);
  const speedPart = speedLabel === "Faster" ? "Faster responses" : `${speedLabel} faster`;

  if (!fastVariant.available) {
    const parts = ["Fast mode (Max)", speedPart];
    if (costLabel) parts.push(costLabel);
    parts.push("Upgrade to Max");
    return parts.join(" · ");
  }

  const parts = [
    active ? "Fast mode on" : "Fast mode",
    speedPart,
    costLabel ?? "Higher usage cost"
  ];
  if (fastVariant.experimental) {
    parts.push("Experimental");
  }
  return parts.join(" · ");
}

export function formatFastModeBanner({
  fastVariant,
  costLabel
}: {
  fastVariant: ModelFastVariant;
  costLabel: string | null;
}): string {
  const speedLabel = formatFastSpeedLabel(fastVariant);
  const speedPart = speedLabel === "Faster" ? "Faster responses" : `${speedLabel} faster`;
  const parts = ["Fast mode", speedPart, costLabel ?? "Higher usage cost"];
  if (fastVariant.experimental) {
    parts.push("Experimental");
  }
  return parts.join(" · ");
}
