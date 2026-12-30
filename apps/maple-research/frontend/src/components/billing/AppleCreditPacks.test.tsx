import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { appleCreditPacks, creditOffers } from "@/billing/appleCreditPacks";
import { CREDIT_CONFIRMATION_PENDING } from "@/billing/appleBillingLifecycle";
import type { BillingStatus } from "@/billing/billingApi";
import { AppleBillingContext, type AppleBillingContextValue } from "@/billing/useAppleBilling";
import { mapleAppVariant, nativeCallbackScheme } from "@/config/mapleAppVariant";
import { storeKit, type StoreKitProduct } from "@/services/storeKitService";
import { AppleCreditPacks } from "./AppleCreditPacks";

const bundle = nativeCallbackScheme(mapleAppVariant());
const packs = [20000, 40000, 100000, 400000].map((credits) => ({
  product_id: `${bundle}.credits.${credits}`,
  credits
}));
const paid: BillingStatus = {
  product_id: "max",
  product_name: "Max",
  plan_group: "individual",
  is_subscribed: true,
  payment_provider: "stripe",
  subscription_status: "active",
  current_period_end: null,
  usage_reset_date: null,
  chats_remaining: null,
  total_tokens: null,
  used_tokens: null,
  can_chat: false,
  ios_iap_enabled: true,
  ios_sandbox_credits_enabled: mapleAppVariant() === "dev",
  ios_credit_packs: packs
};
function product(index: number, price: string): StoreKitProduct {
  return {
    productId: packs[index].product_id,
    isConsumable: true,
    appEnvironment: "Production",
    subscriptionPeriod: null,
    formattedPrice: price,
    priceCurrencyCode: "EUR",
    title: "Credits",
    description: ""
  };
}
const first = product(0, "22,90 €");
const second = product(1, "45,99 €");

describe("Apple credit catalog", () => {
  test("only review accounts can buy on the release bundle in Sandbox", () => {
    const release = { product_id: "cloud.opensecret.maple.credits.20000", credits: 20000 };
    const dev = { ...release, product_id: "cloud.opensecret.maple.dev.credits.20000" };
    const devStatus = { ...paid, ios_credit_packs: [dev], ios_sandbox_credits_enabled: false };
    expect(appleCreditPacks(devStatus, "dev")).toEqual([]);
    expect(appleCreditPacks({ ...devStatus, ios_sandbox_credits_enabled: true }, "dev")).toEqual([
      dev
    ]);
    const sandbox = { ...first, productId: release.product_id, appEnvironment: "Sandbox" };
    expect(creditOffers([release], [sandbox])).toEqual([]);
    expect(creditOffers([release], [sandbox], true)).toHaveLength(1);
    expect(creditOffers([release], [{ ...sandbox, appEnvironment: "Production" }])).toHaveLength(1);
    expect(creditOffers([release], [{ ...sandbox, appEnvironment: "Xcode" }], true)).toEqual([]);
    expect(creditOffers([release], [{ ...sandbox, appEnvironment: undefined }])).toEqual([]);
    expect(creditOffers([dev], [{ ...sandbox, productId: dev.product_id }], true)).toHaveLength(1);
    expect(creditOffers([dev], [{ ...sandbox, productId: dev.product_id }])).toEqual([]);
  });

  test("requires both gates, paid access and the right app, independently of plan provider", () => {
    for (const payment_provider of ["stripe", "apple", "zaprite", "subscription_pass"] as const) {
      expect(appleCreditPacks({ ...paid, payment_provider })).toEqual(packs);
    }
    expect(appleCreditPacks({ ...paid, plan_group: "team" })).toEqual(packs);
    expect(appleCreditPacks({ ...paid, ios_iap_enabled: false })).toEqual([]);
    expect(appleCreditPacks({ ...paid, ios_credit_packs: undefined })).toEqual([]);
    expect(appleCreditPacks({ ...paid, plan_group: "free" })).toEqual([]);
    expect(appleCreditPacks({ ...paid, is_subscribed: false })).toEqual([]);
    expect(appleCreditPacks(paid, mapleAppVariant() === "dev" ? "production" : "dev")).toEqual([]);
    expect(appleCreditPacks(paid, "bad-variant")).toEqual([]);
  });

  test("ignores duplicate, mismatched and unknown products while preserving the other packs", () => {
    const ios_credit_packs = [
      packs[3],
      packs[0],
      packs[0],
      { ...packs[1], credits: 40001 },
      { product_id: `${bundle}.credits.10`, credits: 10 },
      packs[2]
    ];
    expect(appleCreditPacks({ ...paid, ios_credit_packs })).toEqual(packs.slice(2));
    for (const products of [
      [first, first],
      [{ ...first, isConsumable: false }],
      [{ ...first, isConsumable: undefined }],
      [{ ...first, subscriptionPeriod: "P1M" }],
      [{ ...first, formattedPrice: " " }],
      [{ ...first, priceCurrencyCode: "?" }],
      []
    ])
      expect(creditOffers(packs, products)).toEqual([]);
  });
});

function content(node: ReactTestInstance): string {
  return node.children
    .map((child) => (typeof child === "string" ? child : content(child)))
    .join("");
}

describe("one-time Apple purchases", () => {
  const cleanup: Array<() => void> = [];

  afterEach(() => {
    cleanup
      .splice(0)
      .reverse()
      .forEach((fn) => fn());
  });

  async function mount(
    overrides: Partial<AppleBillingContextValue> = {},
    status = paid,
    guest = false
  ) {
    let renderer: ReactTestRenderer;
    const client = new QueryClient({
      defaultOptions: { queries: { staleTime: Infinity, retry: false, gcTime: 0 } }
    });
    client.setQueryData(["billingStatus", "owner"], status);
    const purchases: string[] = [];
    let retryCalls = 0;
    let storefront: (country: string | null) => void = () => {};
    const fetch = spyOn(storeKit, "getProducts").mockResolvedValue([second, first]);
    const listen = spyOn(storeKit, "onStorefront").mockImplementation(async (callback) => {
      storefront = callback;
      return () => {};
    });
    const value: AppleBillingContextValue = {
      available: true,
      ready: true,
      ownerKey: "owner-1",
      busy: false,
      creditBusy: false,
      recoveryError: null,
      creditRecoveryError: null,
      retry: async () => {
        retryCalls++;
      },
      restore: async () => [],
      purchase: async (id) => {
        purchases.push(id);
        return {
          status: "success",
          acknowledgement: {
            ...status,
            acknowledged_transaction_id: "17",
            credit_purchase: packs.find((pack) => pack.product_id === id)
          }
        };
      },
      ...overrides
    };
    function view(context: AppleBillingContextValue) {
      return (
        <QueryClientProvider client={client}>
          <AppleBillingContext.Provider value={context}>
            <AppleCreditPacks userId="owner" isGuest={guest} />
          </AppleBillingContext.Provider>
        </QueryClientProvider>
      );
    }
    cleanup.push(
      () => client.clear(),
      () => fetch.mockRestore(),
      () => listen.mockRestore()
    );
    await act(async () => {
      renderer = create(view(value));
    });
    cleanup.push(() => act(() => renderer.unmount()));
    const button = (label: string) =>
      renderer.root.findAllByType("button").find((b) => content(b) === label)!;
    return {
      client,
      button,
      alerts: () => renderer.root.findAllByProps({ role: "alert" }),
      purchases,
      fetch,
      get retries() {
        return retryCalls;
      },
      text: () => content(renderer.root),
      refresh: async (items: StoreKitProduct[]) => {
        fetch.mockResolvedValue(items);
        await act(async () => {
          storefront("CAN");
        });
      },
      update: async (changes: Partial<AppleBillingContextValue>) => {
        await act(async () => {
          renderer.update(view({ ...value, ...changes }));
        });
      },
      click: async (label: string) => {
        await act(async () => {
          button(label).props.onClick();
        });
      }
    };
  }

  test("uses StoreKit prices and exact SKU, protects double taps, clears old account feedback", async () => {
    const screen = await mount({}, paid, true);
    expect(screen.fetch).toHaveBeenCalledWith(packs.map((p) => p.product_id));
    expect(screen.text()).toContain("Save your Maple Account ID");
    expect(screen.text()).toContain("20,000 credits for 22,90 €");
    expect(screen.text()).not.toMatch(/15%|Bitcoin|Stripe|commission|per 1,000/);
    await screen.click("40,000 credits for 45,99 €");
    const buy = screen.button("Buy for 45,99 €");
    await act(async () => {
      buy.props.onClick();
      buy.props.onClick();
    });
    expect(screen.purchases).toEqual([packs[1].product_id]);
    expect(screen.text()).toContain("40,000 credits added");
    await screen.update({ ownerKey: "owner-2" });
    expect(screen.text()).not.toContain("credits added");
    expect(screen.button("Buy for 22,90 €").props.disabled).toBe(false);
  });

  for (const clear of [false, true]) {
    test(`accepts a tap during the StoreKit scan and never queues it behind another payment (clear=${clear})`, async () => {
      let scanned!: (result: boolean) => void;
      const creditScan = new Promise<boolean>((resolve) => {
        scanned = resolve;
      });
      const screen = await mount({ busy: true, creditBusy: true, creditScan });
      await screen.click("40,000 credits for 45,99 €");
      const buy = "Buy for 45,99 €";
      expect(screen.button(buy).props.disabled).toBe(false);
      await screen.click(buy);
      await screen.click(buy);
      expect(screen.purchases).toEqual([]);
      await act(async () => {
        scanned(clear);
      });
      await screen.update({ busy: false, creditBusy: false, creditScan: undefined });
      expect(screen.purchases).toEqual(clear ? [packs[1].product_id] : []);
    });
  }

  test("selects packs during recovery and buys while only a subscription check remains", async () => {
    const screen = await mount({ busy: true, creditBusy: true });
    const pack = "40,000 credits for 45,99 €";
    expect(screen.button(pack).props.disabled).toBe(false);
    await screen.click(pack);
    const buy = "Buy for 45,99 €";
    expect(screen.button(buy).props.disabled).toBe(true);
    await screen.click(buy);
    expect(screen.purchases).toEqual([]);
    await screen.update({ busy: true, creditBusy: false });
    expect(screen.button(buy).props.disabled).toBe(false);
    await screen.click(buy);
    expect(screen.purchases).toEqual([packs[1].product_id]);
  });

  for (const result of [
    "eligible",
    "revoked",
    "new owner",
    "different storefront",
    "late credit"
  ] as const) {
    test(`accepts a tap during a billing refresh and checks the final offer (${result})`, async () => {
      const screen = await mount();
      let resolve!: (status: BillingStatus) => void;
      const pending = new Promise<BillingStatus>((done) => {
        resolve = done;
      });
      let refresh!: Promise<BillingStatus>;
      await act(async () => {
        refresh = screen.client.fetchQuery({
          queryKey: ["billingStatus", "owner"],
          staleTime: 0,
          queryFn: () => pending
        });
        await new Promise((done) => setTimeout(done, 0));
      });
      expect(screen.button("40,000 credits for 45,99 €").props.disabled).toBe(false);
      await screen.click("40,000 credits for 45,99 €");
      const buy = "Buy for 45,99 €";
      expect(screen.button(buy).props.disabled).toBe(false);
      await screen.click(buy);
      await screen.click(buy);
      expect(screen.purchases).toEqual([]);
      if (result === "new owner") await screen.update({ ownerKey: "owner-2" });
      if (result === "late credit") await screen.update({ lastCreditPurchase: packs[1] });
      if (result === "different storefront") await screen.refresh([first, product(1, "CA$61")]);
      await act(async () => {
        resolve(result === "revoked" ? { ...paid, ios_credit_packs: [packs[0]] } : paid);
        await refresh;
        await new Promise((done) => setTimeout(done, 0));
      });
      expect(screen.purchases).toEqual(result === "eligible" ? [packs[1].product_id] : []);
    });
  }

  test("removes a stale price on storefront change and handles an empty catalog", async () => {
    const screen = await mount();
    await screen.refresh([{ ...first, priceCurrencyCode: "CAD", formattedPrice: "CA$31.00" }]);
    expect(screen.text()).toContain("20,000 credits for CA$31.00");
    expect(screen.text()).not.toContain("€");
    await screen.refresh([]);
    expect(screen.text()).toContain("Reload prices");
    expect(screen.text()).not.toContain("Buy for");
    screen.fetch.mockResolvedValue([first]);
    await screen.click("Reload prices");
    expect(screen.text()).toContain("Buy for 22,90 €");
  });

  test("never substitutes a different pack when the selected one disappears", async () => {
    const screen = await mount();
    await screen.click("20,000 credits for 22,90 €");
    await screen.refresh([second]);
    expect(screen.button("Select a credit pack").props.disabled).toBe(true);
    await screen.click("Select a credit pack");
    expect(screen.purchases).toEqual([]);
    await screen.click("40,000 credits for 45,99 €");
    await screen.click("Buy for 45,99 €");
    expect(screen.purchases).toEqual([packs[1].product_id]);
  });

  test("an unrelated subscription conflict leaves credit checkout available on a paid plan", async () => {
    for (const payment_provider of ["stripe", "apple"] as const) {
      const screen = await mount(
        { recoveryError: "Subscription belongs to another account" },
        { ...paid, payment_provider }
      );
      expect(screen.text()).not.toContain("another account");
      expect(screen.text()).not.toContain("Retry confirmation");
      expect(screen.button("Buy for 22,90 €").props.disabled).toBe(false);
      await screen.click("Buy for 22,90 €");
      expect(screen.purchases).toEqual([packs[0].product_id]);
      expect(screen.text()).toContain("20,000 credits added");
    }
  });

  test("prevents a second purchase until recovery finishes and lets users retry without paying", async () => {
    const screen = await mount({
      recoveryError: "Subscription belongs to another account",
      creditRecoveryError: "Confirmation pending"
    });
    expect(screen.text()).toContain("Confirmation pending");
    expect(screen.text()).not.toContain("another account");
    expect(screen.button("Buy for 22,90 €").props.disabled).toBe(true);
    await screen.click("Buy for 22,90 €");
    await screen.click("Retry confirmation");
    expect(screen.retries).toBe(1);
    expect(screen.purchases).toEqual([]);
    await screen.update({ creditRecoveryError: null });
    expect(screen.button("Buy for 22,90 €").props.disabled).toBe(false);
  });

  test("delayed confirmation is a status and blocks another order until recovery", async () => {
    const screen = await mount({ creditRecoveryError: CREDIT_CONFIRMATION_PENDING });
    expect(screen.alerts()).toHaveLength(0);
    expect(screen.text()).toContain("You don’t need to buy again");
    expect(screen.button("Buy for 22,90 €").props.disabled).toBe(true);
    await screen.click("Buy for 22,90 €");
    expect(screen.purchases).toEqual([]);
    await screen.update({ creditRecoveryError: null, lastCreditPurchase: packs[0] });
    expect(screen.text()).not.toContain("Retry confirmation");
    expect(screen.button("Buy for 22,90 €").props.disabled).toBe(false);
    await screen.update({ creditRecoveryError: "Different account" });
    expect(screen.alerts()).toHaveLength(1);
  });

  test("only a new matching credit confirmation replaces Ask to Buy feedback", async () => {
    const screen = await mount({
      purchase: async () => ({ status: "pending" }),
      lastCreditPurchase: packs[0]
    });
    await screen.click("Buy for 22,90 €");
    expect(screen.text()).toContain("Purchase pending");
    await screen.update({ lastCreditPurchase: packs[1] });
    expect(screen.text()).toContain("Purchase pending");
    await screen.update({ lastCreditPurchase: { ...packs[0] } });
    expect(screen.text()).not.toContain("Purchase pending");
    expect(screen.text()).toContain("balance has been updated");
    expect(screen.text()).not.toContain("credits added");
  });

  for (const status of ["pending", "cancelled", "reconciled"] as const) {
    test(`${status} does not claim credits were added`, async () => {
      const screen = await mount({ purchase: async () => ({ status }) });
      await screen.click("Buy for 22,90 €");
      expect(screen.text().includes("Purchase pending")).toBe(status === "pending");
      expect(screen.text().includes("Apple purchases checked")).toBe(status === "reconciled");
      expect(screen.text()).not.toContain("credits added");
    });
  }

  test("does not load prices while billing is unavailable or there is no active paid plan", async () => {
    const screen = await mount({ ready: false });
    expect(screen.fetch).not.toHaveBeenCalled();
    expect(screen.text()).toBe("");
    await screen.update({ available: false });
    expect(screen.text()).toBe("");
  });

  test("Free accounts do not load prices", async () => {
    const free = await mount({}, { ...paid, plan_group: "free" });
    expect(free.fetch).not.toHaveBeenCalled();
    expect(free.text()).toBe("");
  });
});
