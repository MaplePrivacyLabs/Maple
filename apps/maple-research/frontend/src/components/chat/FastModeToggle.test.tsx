import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { TooltipProvider } from "@/components/ui/tooltip";
import {
  BillingStateContext,
  ModelStateContext,
  type ModelState,
  type OpenSecretModel,
  type OpenSecretModelAlias
} from "@/state/LocalStateContextDef";
import { usageKeys } from "@/billing/useUsage";
import { FastModeMobileNotice, FastModeToggle } from "./FastModeToggle";

const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
const originalDocument = Object.getOwnPropertyDescriptor(globalThis, "document");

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

const ALIASES: OpenSecretModelAlias[] = [
  {
    id: "auto:quick",
    label: "Quick",
    short_name: "Quick",
    description: "Fast, everyday responses",
    target_model: "deepseek-v4-1-flash-1214",
    access: "free"
  }
];

function renderWithProviders(
  modelState: ModelState,
  ui: React.ReactElement,
  seedPrices = true
): ReactTestRenderer {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } }
  });
  if (seedPrices) {
    queryClient.setQueryData(usageKeys.prices, {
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
    });
  }

  let renderer!: ReactTestRenderer;
  act(() => {
    renderer = create(
      <QueryClientProvider client={queryClient}>
        <TooltipProvider>
          <BillingStateContext.Provider value={{ billingStatus: null, setBillingStatus: () => {} }}>
            <ModelStateContext.Provider value={modelState}>{ui}</ModelStateContext.Provider>
          </BillingStateContext.Provider>
        </TooltipProvider>
      </QueryClientProvider>
    );
  });
  return renderer;
}

describe("FastModeToggle", () => {
  beforeEach(() => {
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: Object.assign(new EventTarget(), {
        setTimeout: globalThis.setTimeout,
        clearTimeout: globalThis.clearTimeout
      })
    });
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: Object.assign(new EventTarget(), { hasFocus: () => true })
    });
  });

  afterEach(() => {
    for (const [key, descriptor] of [
      ["window", originalWindow],
      ["document", originalDocument]
    ] as const) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  });

  test("renders nothing when selected model has no fast_variant (or Team omits it)", () => {
    const plainModel: OpenSecretModel = { ...BASE_1214, fast_variant: undefined };
    const renderer = renderWithProviders(
      {
        model: "auto:quick",
        fastMode: false,
        availableModels: [plainModel],
        modelAliases: ALIASES,
        setModel: () => {},
        setFastMode: () => {},
        setAvailableModels: () => {},
        setModelAliases: () => {},
        hasWhisperModel: true,
        setHasWhisperModel: () => {}
      },
      <FastModeToggle />
    );
    expect(renderer.toJSON()).toBeNull();
    act(() => renderer.unmount());
  });

  test("toggles fastMode for Max users and shows billing-derived tooltip", () => {
    const toggledTo: boolean[] = [];
    const renderer = renderWithProviders(
      {
        model: "auto:quick",
        fastMode: false,
        availableModels: [BASE_1214],
        modelAliases: ALIASES,
        setModel: () => {},
        setFastMode: (next) => {
          toggledTo.push(next);
        },
        setAvailableModels: () => {},
        setModelAliases: () => {},
        hasWhisperModel: true,
        setHasWhisperModel: () => {}
      },
      <FastModeToggle />
    );
    const button = renderer.root.findByProps({ "data-testid": "fast-mode-toggle" });
    expect(button.props["aria-pressed"]).toBe(false);
    expect(button.props["aria-label"]).toBe(
      "Fast mode · ~3x faster · 8x usage cost · Experimental"
    );

    act(() => button.props.onClick({ defaultPrevented: false }));
    expect(toggledTo).toEqual([true]);
    act(() => renderer.unmount());
  });

  test("shows locked Max upsell label and never enables fastMode when unavailable", () => {
    let toggled = false;
    const lockedBase: OpenSecretModel = {
      ...BASE_1214,
      fast_variant: { ...BASE_1214.fast_variant!, available: false }
    };
    const renderer = renderWithProviders(
      {
        model: "auto:quick",
        fastMode: false,
        availableModels: [lockedBase],
        modelAliases: ALIASES,
        setModel: () => {},
        setFastMode: () => {
          toggled = true;
        },
        setAvailableModels: () => {},
        setModelAliases: () => {},
        hasWhisperModel: true,
        setHasWhisperModel: () => {}
      },
      <FastModeToggle />
    );
    const button = renderer.root.findByProps({ "data-testid": "fast-mode-toggle" });
    expect(button.props["aria-pressed"]).toBeUndefined();
    expect(button.props["aria-label"]).toBe(
      "Fast mode (Max) · ~3x faster · 8x usage cost · Upgrade to Max"
    );
    expect(toggled).toBe(false);
    act(() => renderer.unmount());
  });

  test("renders dismissible mobile notice only while fast mode is active", () => {
    const renderer = renderWithProviders(
      {
        model: "auto:quick",
        fastMode: true,
        availableModels: [BASE_1214],
        modelAliases: ALIASES,
        setModel: () => {},
        setFastMode: () => {},
        setAvailableModels: () => {},
        setModelAliases: () => {},
        hasWhisperModel: true,
        setHasWhisperModel: () => {}
      },
      <FastModeMobileNotice />
    );
    const notice = renderer.root.findByProps({ "data-testid": "fast-mode-mobile-notice" });
    expect(notice).toBeDefined();
    expect(JSON.stringify(renderer.toJSON())).toContain(
      "Fast mode · ~3x faster · 8x usage cost · Experimental"
    );
    const dismissButton = renderer.root.findByProps({ "aria-label": "Dismiss fast mode notice" });
    act(() => dismissButton.props.onClick());
    expect(renderer.toJSON()).toBeNull();
    act(() => renderer.unmount());
  });
});
