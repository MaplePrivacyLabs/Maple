import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import * as sdk from "@mapleai/sdk";
import * as platform from "@/utils/platform";
import * as billing from "@/billing/billingService";
import { AppleBillingContext, type AppleBillingContextValue } from "@/billing/useAppleBilling";
import { mapleAppVariant, nativeCallbackScheme } from "@/config/mapleAppVariant";
import { storeKit } from "@/services/storeKitService";
import { ApiCreditsSection } from "./ApiCreditsSection";

function textContent(node: ReactTestInstance): string {
  return node.children
    .map((child) => (typeof child === "string" ? child : textContent(child)))
    .join("");
}

describe("API credits platform policy", () => {
  let renderer: ReactTestRenderer | null = null;
  const cleanup: Array<() => void> = [];
  afterEach(() => {
    if (renderer) act(() => renderer?.unmount());
    renderer = null;
    cleanup
      .splice(0)
      .reverse()
      .forEach((restore) => restore());
  });

  const productId = nativeCallbackScheme(mapleAppVariant()) + ".credits.20000";
  async function mount(
    platformName: "ios" | "android" | "web" | "desktop",
    apple?: AppleBillingContextValue,
    pendingBalance?: Promise<{ balance: number }>
  ) {
    const iosSpy = spyOn(platform, "isIOS").mockReturnValue(platformName === "ios");
    const androidSpy = spyOn(platform, "isAndroid").mockReturnValue(platformName === "android");
    const mobileSpy = spyOn(platform, "isMobile").mockReturnValue(
      platformName === "ios" || platformName === "android"
    );
    const nativeSpy = spyOn(platform, "isTauri").mockReturnValue(platformName !== "web");
    const authSpy = spyOn(sdk, "useOpenSecret").mockReturnValue({
      auth: {
        user: {
          user: { id: "account-fixture", email: "test@example.invalid", login_method: "email" }
        },
        loading: false
      }
    } as ReturnType<typeof sdk.useOpenSecret>);
    cleanup.push(
      () => iosSpy.mockRestore(),
      () => androidSpy.mockRestore(),
      () => mobileSpy.mockRestore(),
      () => nativeSpy.mockRestore(),
      () => authSpy.mockRestore()
    );
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false, staleTime: Infinity, gcTime: 0 } }
    });
    const queryKey = ["apiCreditBalance", "account-fixture"];
    if (pendingBalance) {
      void client.prefetchQuery({ queryKey, queryFn: () => pendingBalance });
    } else {
      client.setQueryData(queryKey, { balance: 12345 });
    }
    client.setQueryData(["billingStatus", "account-fixture"], {
      plan_group: "individual",
      is_subscribed: true,
      payment_provider: "subscription_pass",
      ios_iap_enabled: true,
      ios_sandbox_credits_enabled: mapleAppVariant() === "dev",
      ios_credit_packs: [{ product_id: productId, credits: 20000 }]
    });
    cleanup.push(() => client.clear());
    await act(async () => {
      renderer = create(
        <QueryClientProvider client={client}>
          {apple ? (
            <AppleBillingContext.Provider value={apple}>
              <ApiCreditsSection />
            </AppleBillingContext.Provider>
          ) : (
            <ApiCreditsSection />
          )}
        </QueryClientProvider>
      );
    });
  }

  for (const platformName of ["ios", "android"] as const) {
    test(`${platformName} retains existing credit balance and consumption explanation without checkout`, async () => {
      await mount(platformName);
      expect(textContent(renderer!.root)).toContain("Extra Credit Balance");
      expect(textContent(renderer!.root)).toContain("12,345");
      expect(textContent(renderer!.root)).toContain(
        "Used after your plan credits run out. Credits don't expire and require an active subscription to use."
      );
      expect(textContent(renderer!.root)).not.toContain("Purchase Credits");
      expect(textContent(renderer!.root)).not.toContain("$1 per 1,000 credits");
      expect(renderer!.root.findAllByType("button")).toHaveLength(0);
    });
  }

  for (const platformName of ["ios", "android"] as const) {
    test(`${platformName} only mounts the Apple checkout on iOS with a ready billing owner`, async () => {
      const products = spyOn(storeKit, "getProducts").mockResolvedValue([
        {
          productId,
          title: "Maple credits",
          description: "",
          subscriptionPeriod: null,
          isConsumable: true,
          formattedPrice: "$23.00",
          priceCurrencyCode: "USD",
          appEnvironment: "Production"
        }
      ]);
      const listener = spyOn(storeKit, "onStorefront").mockResolvedValue(() => {});
      cleanup.push(
        () => products.mockRestore(),
        () => listener.mockRestore()
      );
      const purchases: string[] = [];
      let deliver!: (value: { balance: number }) => void;
      const balance = new Promise<{ balance: number }>((resolve) => {
        deliver = resolve;
      });
      await mount(
        platformName,
        {
          available: true,
          ready: true,
          ownerKey: "account-fixture-1",
          busy: false,
          creditBusy: false,
          recoveryError: null,
          creditRecoveryError: null,
          purchase: async (id) => {
            purchases.push(id);
            return { status: "cancelled" };
          },
          retry: async () => {},
          restore: async () => []
        },
        balance
      );
      expect(textContent(renderer!.root)).not.toContain("Extra Credit Balance");
      expect(textContent(renderer!.root).includes("20,000 credits for $23.00")).toBe(
        platformName === "ios"
      );
      await act(async () => {
        deliver({ balance: 12345 });
        await new Promise((resolve) => setTimeout(resolve, 5));
      });
      const content = textContent(renderer!.root);
      expect(content).toContain("12,345");
      expect(content).not.toMatch(/Pay with|Bitcoin|Stripe|per 1,000|Custom Amount/);
      if (platformName === "ios") {
        expect(content).toContain("20,000 credits for $23.00");
        const buy = renderer!.root
          .findAllByType("button")
          .find((node) => textContent(node) === "Buy for $23.00");
        await act(async () => {
          buy!.props.onClick();
        });
        expect(purchases).toEqual([productId]);
        expect(textContent(renderer!.root)).not.toContain("credits added");
      } else {
        expect(products).not.toHaveBeenCalled();
        expect(renderer!.root.findAllByType("button")).toHaveLength(0);
      }
    });
  }

  test("other clients preserve credit packages, custom amounts, and both payment methods", async () => {
    await mount("web");
    const content = textContent(renderer!.root);
    for (const text of [
      "12,345",
      "Purchase Credits",
      "Custom Amount",
      "Pay with Card",
      "Pay with Bitcoin",
      "$1 per 1,000 credits"
    ]) {
      expect(content).toContain(text);
    }
    expect(renderer!.root.findAllByType("button")).toHaveLength(7);
  });

  for (const [api, origin] of [
    ["https://billing-dev.opensecret.cloud", "https://app-dev.maple.ai"],
    ["https://billing.opensecret.cloud", "https://app.maple.ai"]
  ]) {
    test(`desktop credit checkout preserves its query and cancel path on ${origin}`, async () => {
      const previousApi = process.env.VITE_MAPLE_BILLING_API_URL;
      process.env.VITE_MAPLE_BILLING_API_URL = api;
      cleanup.push(() => {
        if (previousApi === undefined) delete process.env.VITE_MAPLE_BILLING_API_URL;
        else process.env.VITE_MAPLE_BILLING_API_URL = previousApi;
      });
      let payload: Parameters<billing.BillingService["purchaseApiCredits"]>[0] | undefined;
      const service = spyOn(billing, "getBillingService").mockReturnValue({
        purchaseApiCredits: async (
          request: Parameters<billing.BillingService["purchaseApiCredits"]>[0]
        ) => {
          payload = request;
          // Stop before the platform opener: no checkout or native process is created.
          throw new Error("Fixture stopped after recording checkout request");
        }
      } as unknown as billing.BillingService);
      const errors = spyOn(console, "error").mockImplementation(() => {});
      cleanup.push(
        () => service.mockRestore(),
        () => errors.mockRestore()
      );
      await mount("desktop");
      const button = renderer!.root
        .findAllByType("button")
        .find((node) => textContent(node).includes("Pay with Card"))!;
      await act(async () => {
        await button.props.onClick();
      });
      expect(payload).toMatchObject({
        credits: 20000,
        success_url: `${origin}/?credits_success=true`,
        cancel_url: `${origin}/`
      });
    });
  }
});
