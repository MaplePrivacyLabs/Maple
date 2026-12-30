import { useState } from "react";
import { Lock, X, Zap } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ComposerHoverTooltip } from "@/components/chat/ComposerHoverTooltip";
import { UpgradePromptDialog } from "@/components/UpgradePromptDialog";
import { useUsagePrices } from "@/billing/useUsage";
import { useModelState } from "@/state/useLocalState";
import { DEFAULT_MODEL_ID } from "@/state/LocalStateContext";
import {
  formatFastCostMultiplier,
  formatFastModeBanner,
  formatFastModeTooltip,
  formatFastSpeedLabel,
  resolveFastVariant
} from "@/services/fastMode";

type FastModeToggleProps = {
  disabled?: boolean;
};

/**
 * First-class composer toggle for models that advertise `fast_variant` in
 * `/v1/models/catalog`. Driven entirely by server catalog metadata and live
 * billing prices — zero hardcoded model IDs or multipliers.
 */
export function FastModeToggle({ disabled }: FastModeToggleProps) {
  const { model, fastMode, setFastMode, availableModels, modelAliases } = useModelState();
  const [upgradeDialogOpen, setUpgradeDialogOpen] = useState(false);

  const resolved = resolveFastVariant(model || DEFAULT_MODEL_ID, availableModels, modelAliases);
  const { data: usagePrices } = useUsagePrices({ enabled: Boolean(resolved) });
  if (!resolved) return null;

  const { baseModel, fastVariant } = resolved;
  const active = fastVariant.available && fastMode;
  const costLabel = formatFastCostMultiplier(baseModel.id, fastVariant.model_id, usagePrices);
  const speedLabel = formatFastSpeedLabel(fastVariant);
  const tooltipLabel = formatFastModeTooltip({ fastVariant, active, costLabel });
  const baseDisplayName = baseModel.short_name || baseModel.display_name || baseModel.id;

  const handleClick = () => {
    if (!fastVariant.available) {
      setUpgradeDialogOpen(true);
      return;
    }
    setFastMode(!fastMode);
  };

  return (
    <>
      <ComposerHoverTooltip label={tooltipLabel} enabled={!disabled}>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={disabled}
          onClick={handleClick}
          data-testid="fast-mode-toggle"
          aria-pressed={fastVariant.available ? active : undefined}
          aria-label={tooltipLabel}
          className={`h-8 gap-1 px-2 ${
            active
              ? "bg-maple-warning/15 text-[hsl(var(--maple-warning-foreground))] hover:bg-maple-warning/25 hover:text-[hsl(var(--maple-warning-foreground))] dark:text-maple-warning dark:hover:text-maple-warning"
              : "text-[hsl(var(--maple-secondary-700))] hover:bg-[hsl(var(--maple-primary-container))] hover:text-[hsl(var(--maple-secondary-700))]"
          }`}
        >
          <Zap
            className={`h-3.5 w-3.5 shrink-0 ${
              active ? "fill-current text-maple-warning" : fastVariant.available ? "" : "opacity-70"
            }`}
          />
          <span className="hidden text-xs font-medium sm:inline">Fast</span>
          {!fastVariant.available && <Lock className="h-3 w-3 shrink-0 opacity-50" />}
        </Button>
      </ComposerHoverTooltip>

      {!fastVariant.available && (
        <UpgradePromptDialog
          open={upgradeDialogOpen}
          onOpenChange={setUpgradeDialogOpen}
          feature="fast"
          modelName={baseDisplayName}
          fastSpeedLabel={speedLabel}
          fastCostLabel={costLabel}
          fastExperimental={fastVariant.experimental}
        />
      )}
    </>
  );
}

/**
 * Compact touch/mobile banner surfaced when Fast mode is active, since touch
 * screens do not show desktop hover tooltips.
 */
export function FastModeMobileNotice() {
  const { model, fastMode, availableModels, modelAliases } = useModelState();
  const [dismissedForModel, setDismissedForModel] = useState<string | null>(null);

  const resolved = resolveFastVariant(model || DEFAULT_MODEL_ID, availableModels, modelAliases);
  const active = Boolean(resolved && resolved.fastVariant.available && fastMode);
  const { data: usagePrices } = useUsagePrices({ enabled: active });
  if (!resolved || !active) return null;

  const { baseModel, fastVariant } = resolved;
  if (dismissedForModel === fastVariant.model_id) return null;

  const costLabel = formatFastCostMultiplier(baseModel.id, fastVariant.model_id, usagePrices);
  const text = formatFastModeBanner({ fastVariant, costLabel });

  return (
    <div
      role="status"
      data-testid="fast-mode-mobile-notice"
      className="mx-3 mt-2 flex items-center justify-between gap-2 rounded-lg border border-maple-warning/30 bg-maple-warning/10 px-2.5 py-1.5 text-xs text-[hsl(var(--maple-warning-foreground))] dark:text-maple-warning sm:hidden"
    >
      <span className="flex min-w-0 items-center gap-1.5 truncate">
        <Zap className="h-3.5 w-3.5 shrink-0 fill-current text-maple-warning" />
        <span className="truncate">{text}</span>
      </span>
      <button
        type="button"
        onClick={() => setDismissedForModel(fastVariant.model_id)}
        aria-label="Dismiss fast mode notice"
        className="shrink-0 rounded p-0.5 opacity-70 hover:opacity-100"
      >
        <X className="h-3.5 w-3.5" />
      </button>
    </div>
  );
}
