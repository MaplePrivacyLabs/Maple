import { ChevronDown, Check, Lock, ChevronLeft, Sparkles, Brain } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  DropdownMenuSeparator
} from "@/components/ui/dropdown-menu";
import { useBillingState, useModelState } from "@/state/useLocalState";
import { hasApiAccess } from "@/billing/billingAccess";
import { useOpenSecret } from "@mapleai/sdk";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { UpgradePromptDialog } from "@/components/UpgradePromptDialog";
import { POWERFUL_MODEL_ALIAS, QUICK_MODEL_ALIAS } from "@/utils/utils";
import type {
  ModelAccessTier,
  OpenSecretModel,
  OpenSecretModelAlias,
  OpenSecretModelCatalog
} from "@/state/LocalStateContextDef";
import {
  isFastVariantEntry,
  resolveBaseModelForFastMode,
  shouldHideFastVariantInPicker
} from "@/services/fastMode";

const PRIMARY_MODELS = [
  {
    id: QUICK_MODEL_ALIAS,
    label: "Quick",
    icon: Sparkles,
    description: "Fast, everyday responses",
    access: "free" as ModelAccessTier,
    capabilities: { vision: false, reasoning: true }
  },
  {
    id: POWERFUL_MODEL_ALIAS,
    label: "Powerful",
    icon: Brain,
    description: "Deeper thinking & analysis",
    access: "pro" as ModelAccessTier,
    capabilities: { vision: true, reasoning: true }
  }
] as const;

type ModelCatalogClient = {
  fetchModelCatalog?: () => Promise<OpenSecretModelCatalog>;
  fetchModels?: () => Promise<OpenSecretModel[]>;
};

function isAutoModelAlias(modelId: string): boolean {
  return modelId === QUICK_MODEL_ALIAS || modelId === POWERFUL_MODEL_ALIAS;
}

function isSelectableChatModel(model: OpenSecretModel): boolean {
  return model.enabled !== false && model.deprecated !== true && model.capabilities?.chat !== false;
}

const FALLBACK_ALIAS_TARGETS = {
  [QUICK_MODEL_ALIAS]: "deepseek-v4-1-flash-1214",
  [POWERFUL_MODEL_ALIAS]: "glm-5-3"
} as const;

function buildFallbackModelAliases(models: OpenSecretModel[]): OpenSecretModelAlias[] {
  const modelById = new Map(models.map((availableModel) => [availableModel.id, availableModel]));

  return PRIMARY_MODELS.map((primaryModel) => {
    const targetModel = modelById.get(FALLBACK_ALIAS_TARGETS[primaryModel.id]);

    return {
      id: primaryModel.id,
      label: primaryModel.label,
      short_name: primaryModel.label,
      description: primaryModel.description,
      target_model: targetModel?.id || "",
      access: targetModel?.access || primaryModel.access,
      capabilities: targetModel?.capabilities || primaryModel.capabilities
    };
  });
}

export function ModelSelector() {
  const {
    model,
    setModel,
    setFastMode,
    availableModels,
    setAvailableModels,
    modelAliases,
    setModelAliases,
    setHasWhisperModel
  } = useModelState();
  const { billingStatus } = useBillingState();
  const os = useOpenSecret();
  const isFetching = useRef(false);
  const hasFetched = useRef(false);
  const lastBillingScopeRef = useRef<string | null>(null);
  const lastUserIdRef = useRef<string | null | undefined>(undefined);
  const currentModelRef = useRef(model);
  const [upgradeDialogOpen, setUpgradeDialogOpen] = useState(false);
  const [selectedModelName, setSelectedModelName] = useState<string>("");
  const [showAdvanced, setShowAdvanced] = useState(false);

  useEffect(() => {
    currentModelRef.current = model;
  }, [model]);

  const modelById = useMemo(() => {
    return new Map(availableModels.map((availableModel) => [availableModel.id, availableModel]));
  }, [availableModels]);

  const aliasById = useMemo(() => {
    return new Map(modelAliases.map((alias) => [alias.id, alias]));
  }, [modelAliases]);

  const reconcileSelectedConcreteModel = useCallback(
    (models: OpenSecretModel[], aliases: OpenSecretModelAlias[] = []) => {
      const currentModel = currentModelRef.current;
      if (!currentModel) return;

      if (isAutoModelAlias(currentModel)) {
        const aliasTargetId = aliases.find((alias) => alias.id === currentModel)?.target_model;
        const targetModel = aliasTargetId
          ? models.find((availableModel) => availableModel.id === aliasTargetId)
          : undefined;
        if (targetModel && !targetModel.fast_variant?.available) {
          setFastMode(false);
        }
        return;
      }

      const selectedModel = models.find((availableModel) => availableModel.id === currentModel);
      if (selectedModel) {
        // Migrate legacy persisted `*-fast` selections into base model + Fast toggle.
        if (isFastVariantEntry(selectedModel) && selectedModel.variant_of) {
          const baseModel = models.find(
            (availableModel) => availableModel.id === selectedModel.variant_of
          );
          if (baseModel) {
            setModel(baseModel.id, baseModel);
            setFastMode(Boolean(baseModel.fast_variant?.available));
            return;
          }
        }
        if (!selectedModel.fast_variant?.available) {
          setFastMode(false);
        }
        setModel(currentModel, selectedModel);
      } else {
        // If a downgraded user (including Max -> Team where fast_variant is omitted)
        // had a persisted fast model ID, land cleanly on its base model.
        const strippedBase = currentModel.endsWith("-fast")
          ? currentModel.slice(0, -"-fast".length)
          : null;
        const baseForRemovedFast =
          models.find((availableModel) => availableModel.fast_variant?.model_id === currentModel) ??
          (strippedBase
            ? models.find((availableModel) => availableModel.id === strippedBase)
            : undefined);
        if (baseForRemovedFast) {
          setModel(baseForRemovedFast.id, baseForRemovedFast);
          setFastMode(false);
          return;
        }
        setFastMode(false);
        setModel(QUICK_MODEL_ALIAS);
      }
    },
    [setFastMode, setModel]
  );

  const fetchCatalog = useCallback(async () => {
    if (hasFetched.current || isFetching.current) return;

    isFetching.current = true;

    try {
      const modelClient = os as unknown as ModelCatalogClient;

      if (modelClient.fetchModelCatalog) {
        try {
          const catalog = await modelClient.fetchModelCatalog();
          const selectableModels = catalog.data.filter(isSelectableChatModel);
          const hasCatalogWhisperModel = catalog.data.some(
            (catalogModel) => catalogModel.id === "whisper-large-v3"
          );
          hasFetched.current = true;
          setAvailableModels(selectableModels);
          setModelAliases(catalog.aliases);
          setHasWhisperModel(catalog.audio?.transcription?.available ?? hasCatalogWhisperModel);
          reconcileSelectedConcreteModel(selectableModels, catalog.aliases);

          return;
        } catch (error) {
          if (import.meta.env.DEV) {
            console.warn("Failed to fetch model catalog, falling back to fetchModels:", error);
          }
        }
      }

      if (modelClient.fetchModels) {
        const models = await modelClient.fetchModels();
        const availableGenerateModels = models.filter((availableModel) => {
          const tasks = availableModel.tasks || [];
          if (tasks.length > 0) return tasks.includes("generate");
          const id = availableModel.id.toLowerCase();
          return !id.includes("whisper") && !id.includes("embed");
        });
        hasFetched.current = true;
        setHasWhisperModel(
          models.some((availableModel) => availableModel.id === "whisper-large-v3")
        );
        const fallbackAliases = buildFallbackModelAliases(availableGenerateModels);
        setAvailableModels(availableGenerateModels);
        setModelAliases(fallbackAliases);
        reconcileSelectedConcreteModel(availableGenerateModels, fallbackAliases);
      }
    } catch (error) {
      if (import.meta.env.DEV) {
        console.warn("Failed to fetch model metadata:", error);
      }
    } finally {
      isFetching.current = false;
    }
  }, [os, reconcileSelectedConcreteModel, setAvailableModels, setHasWhisperModel, setModelAliases]);

  const currentUserId = os.auth.user?.user.id ?? null;
  const billingPlanScope = billingStatus
    ? `${billingStatus.product_name ?? ""}|${billingStatus.subscription_status ?? ""}`
    : null;

  useEffect(() => {
    const userChanged =
      lastUserIdRef.current !== undefined && lastUserIdRef.current !== currentUserId;
    const planChanged =
      billingPlanScope !== null &&
      lastBillingScopeRef.current !== null &&
      lastBillingScopeRef.current !== billingPlanScope;

    lastUserIdRef.current = currentUserId;
    if (billingPlanScope !== null) {
      lastBillingScopeRef.current = billingPlanScope;
    }

    if (userChanged || planChanged) {
      hasFetched.current = false;
    }
    void fetchCatalog();
  }, [billingPlanScope, currentUserId, fetchCatalog]);

  const getAlias = useCallback(
    (modelId: string): OpenSecretModelAlias | undefined => {
      const alias = aliasById.get(modelId as OpenSecretModelAlias["id"]);
      if (alias) return alias;

      const fallback = PRIMARY_MODELS.find((primaryModel) => primaryModel.id === modelId);
      if (!fallback) return undefined;

      return {
        id: fallback.id,
        label: fallback.label,
        short_name: fallback.label,
        description: fallback.description,
        target_model: "",
        access: fallback.access,
        capabilities: fallback.capabilities
      };
    },
    [aliasById]
  );

  const getTargetModel = useCallback(
    (alias: OpenSecretModelAlias | undefined) => {
      if (!alias?.target_model) return undefined;
      return modelById.get(alias.target_model);
    },
    [modelById]
  );

  const getAccess = useCallback(
    (modelId: string): ModelAccessTier => {
      const alias = getAlias(modelId);
      if (alias) {
        return getTargetModel(alias)?.access || alias.access || "free";
      }
      return modelById.get(modelId)?.access || "free";
    },
    [getAlias, getTargetModel, modelById]
  );

  const hasAccessToModel = useCallback(
    (modelId: string) => {
      const access = getAccess(modelId);
      if (access === "free") return true;

      return hasApiAccess(billingStatus);
    },
    [billingStatus, getAccess]
  );

  const getDisplayLabel = (modelId: string): string => {
    const alias = getAlias(modelId);
    if (alias) return alias.short_name || alias.label;

    const selectedModel = modelById.get(modelId);
    return selectedModel?.short_name || selectedModel?.display_name || modelId;
  };

  const getDisplayNameText = (modelId: string): string => {
    const alias = getAlias(modelId);
    if (alias) return alias.label;

    const selectedModel = modelById.get(modelId);
    return selectedModel?.display_name || selectedModel?.short_name || modelId;
  };

  // Handle primary option selection
  const handlePrimarySelect = (targetModel: string) => {
    if (!hasAccessToModel(targetModel)) {
      setSelectedModelName(getDisplayNameText(targetModel));
      setUpgradeDialogOpen(true);
      return;
    }

    const currentBaseId = resolveBaseModelForFastMode(model, availableModels, modelAliases)?.id;
    const nextBaseId = resolveBaseModelForFastMode(targetModel, availableModels, modelAliases)?.id;
    if (targetModel !== model && (!nextBaseId || nextBaseId !== currentBaseId)) {
      setFastMode(false);
    }

    setModel(targetModel);
  };

  // Get dynamic badges for a model based on billing status
  const getModelBadges = (modelId: string): string[] => {
    const selectedModel = modelById.get(modelId);
    const badges = selectedModel?.badges || [];
    return badges.filter(
      (badge) =>
        badge !== "Pro" &&
        (selectedModel?.access === "free" || badge.toLowerCase() !== selectedModel?.access)
    );
  };

  const getDisplayName = (modelId: string, showLock = false) => {
    const selectedModel = modelById.get(modelId);
    const elements: React.ReactNode[] = [];

    if (selectedModel) {
      elements.push(
        <span key="name" className="truncate">
          {selectedModel.display_name || selectedModel.short_name || modelId}
        </span>
      );

      const badges = getModelBadges(modelId);
      if (badges && badges.length > 0) {
        badges.forEach((badge, index) => {
          let badgeClass =
            "shrink-0 whitespace-nowrap rounded-md px-1.5 py-0.5 text-[10px] font-medium leading-4";

          if (badge === "Coming Soon") {
            badgeClass += " bg-muted text-muted-foreground";
          } else if (badge === "Pro") {
            badgeClass +=
              " bg-gradient-to-r from-[hsl(var(--maple-primary))]/10 to-[hsl(var(--maple-tertiary))]/10 text-[hsl(var(--maple-primary))]";
          } else if (badge === "New") {
            badgeClass += " bg-maple-info/10 text-maple-info";
          } else if (badge === "Reasoning") {
            badgeClass += " bg-maple-error/10 text-maple-error";
          } else if (badge === "Beta") {
            badgeClass += " bg-maple-warning/10 text-maple-warning";
          } else {
            badgeClass += " bg-[hsl(var(--maple-primary))]/10 text-[hsl(var(--maple-primary))]";
          }

          elements.push(
            <span key={`badge-${index}`} className={badgeClass}>
              {badge}
            </span>
          );
        });
      }

      if (showLock && !hasAccessToModel(modelId)) {
        elements.push(<Lock key="lock" className="h-3 w-3 shrink-0 opacity-50" />);
      }
    } else {
      elements.push(getDisplayNameText(modelId));
    }

    return <span className="flex min-w-0 items-center gap-1">{elements}</span>;
  };

  // Show current category or model name in the collapsed view
  const modelDisplay = (
    <span className="truncate text-xs font-medium">{getDisplayLabel(model)}</span>
  );

  // Always show dropdown even with single model (it may be loading more)

  return (
    <>
      <DropdownMenu modal={false}>
        {/* The chip counts as 5rem when the composer row wraps, grows up to the
            full name when there is room, and truncates instead of pushing the
            other controls onto a new row. */}
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="sm"
            className="h-8 min-w-0 max-w-max grow basis-20 gap-1 px-2 text-[hsl(var(--maple-secondary-700))] hover:bg-[hsl(var(--maple-primary-container))] hover:text-[hsl(var(--maple-secondary-700))]"
            data-testid="model-selector-button"
            aria-label={`Current model: ${getDisplayNameText(model)}. Click to change model.`}
          >
            {modelDisplay}
            <ChevronDown className="h-3 w-3 shrink-0" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="w-80 p-0">
          {!showAdvanced ? (
            <div className="p-1 flex flex-col">
              {/* Primary options */}
              {PRIMARY_MODELS.map((primaryModel) => {
                const alias = getAlias(primaryModel.id);
                const Icon = primaryModel.icon;
                const targetModel = primaryModel.id;
                const isActive = model === targetModel;
                const hasAccess = hasAccessToModel(targetModel);
                const requiresUpgrade = !hasAccess;

                return (
                  <DropdownMenuItem
                    key={targetModel}
                    onClick={() => handlePrimarySelect(targetModel)}
                    className={`flex items-center gap-2 px-3 py-1.5 cursor-pointer ${
                      requiresUpgrade
                        ? "hover:bg-[hsl(var(--maple-primary-container))] dark:hover:bg-[hsl(var(--maple-primary))]/10"
                        : ""
                    }`}
                  >
                    <Icon className="h-4 w-4 opacity-70" />
                    <div className="flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="text-sm font-medium">
                          {alias?.label || primaryModel.label}
                        </span>
                        {requiresUpgrade && <Lock className="h-3 w-3 opacity-50" />}
                      </div>
                      <div className="text-xs text-muted-foreground">
                        {alias?.description || primaryModel.description}
                      </div>
                    </div>
                    {isActive && <Check className="h-4 w-4" />}
                  </DropdownMenuItem>
                );
              })}

              <DropdownMenuSeparator />

              {/* More models option */}
              <DropdownMenuItem
                onSelect={(e) => {
                  e.preventDefault();
                  void fetchCatalog();
                  setShowAdvanced(true);
                }}
                className="flex items-center gap-2 px-3 py-1.5 cursor-pointer"
              >
                <ChevronLeft className="h-4 w-4 opacity-70 rotate-180" />
                <div className="flex-1">
                  <span className="text-sm font-medium">More models</span>
                  <div className="text-xs text-muted-foreground">All models</div>
                </div>
              </DropdownMenuItem>
            </div>
          ) : (
            <div className="p-1 flex flex-col">
              {/* Back button */}
              <DropdownMenuItem
                onSelect={(e) => {
                  e.preventDefault();
                  setShowAdvanced(false);
                }}
                className="flex items-center gap-2 px-3 py-1.5 cursor-pointer mb-1"
              >
                <ChevronLeft className="h-4 w-4" />
                <span className="text-sm font-medium">Back</span>
              </DropdownMenuItem>

              <DropdownMenuSeparator />

              {/* Scrollable model list */}
              <div className="overflow-y-auto flex-1">
                {availableModels.length === 0 ? (
                  <DropdownMenuItem disabled className="px-3 py-2 text-sm text-muted-foreground">
                    Loading models...
                  </DropdownMenuItem>
                ) : (
                  [...availableModels]
                    .filter(isSelectableChatModel)
                    .filter((m) => !shouldHideFastVariantInPicker(m, availableModels))
                    // Remove duplicates by id
                    .filter(
                      (m, index, self) => self.findIndex((model) => model.id === m.id) === index
                    )
                    .sort((a, b) => {
                      const aDisabled = a.enabled === false;
                      const bDisabled = b.enabled === false;
                      const aRestricted = !hasAccessToModel(a.id);
                      const bRestricted = !hasAccessToModel(b.id);

                      // Disabled models go last
                      if (aDisabled && !bDisabled) return 1;
                      if (!aDisabled && bDisabled) return -1;

                      // Restricted models go after available but before disabled
                      if (aRestricted && !bRestricted) return 1;
                      if (!aRestricted && bRestricted) return -1;

                      return (a.sort_order ?? 999) - (b.sort_order ?? 999);
                    })
                    .map((availableModel) => {
                      const isDisabled = availableModel.enabled === false;
                      const hasAccess = hasAccessToModel(availableModel.id);
                      const isRestricted = !hasAccess;

                      const effectivelyDisabled = isDisabled;
                      const selectedAliasTarget = getAlias(model)?.target_model;
                      const isActive =
                        model === availableModel.id || selectedAliasTarget === availableModel.id;

                      return (
                        <DropdownMenuItem
                          key={`advanced-${availableModel.id}`}
                          onClick={() => {
                            if (effectivelyDisabled) return;
                            if (isRestricted) {
                              setSelectedModelName(
                                availableModel.display_name || availableModel.id
                              );
                              setUpgradeDialogOpen(true);
                            } else {
                              const currentBaseId = resolveBaseModelForFastMode(
                                model,
                                availableModels,
                                modelAliases
                              )?.id;
                              if (availableModel.id !== currentBaseId) {
                                setFastMode(false);
                              }
                              setModel(availableModel.id, availableModel);
                              setShowAdvanced(false);
                            }
                          }}
                          className={`flex items-center justify-between group ${
                            effectivelyDisabled ? "opacity-50 cursor-not-allowed" : ""
                          } ${
                            isRestricted
                              ? "hover:bg-[hsl(var(--maple-primary-container))] dark:hover:bg-[hsl(var(--maple-primary))]/10"
                              : ""
                          }`}
                          disabled={effectivelyDisabled}
                        >
                          <div className="flex min-w-0 flex-1 items-center gap-2">
                            <div className="min-w-0 text-sm">
                              {getDisplayName(availableModel.id, true)}
                            </div>
                          </div>
                          {isActive && <Check className="ml-2 h-4 w-4 shrink-0" />}
                        </DropdownMenuItem>
                      );
                    })
                )}
              </div>
            </div>
          )}
        </DropdownMenuContent>
      </DropdownMenu>

      <UpgradePromptDialog
        open={upgradeDialogOpen}
        onOpenChange={setUpgradeDialogOpen}
        feature="model"
        modelName={selectedModelName}
      />
    </>
  );
}
