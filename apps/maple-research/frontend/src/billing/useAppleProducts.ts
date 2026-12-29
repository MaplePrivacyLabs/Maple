import { useCallback, useEffect, useState } from "react";
import { storeKit, type StoreKitBridge, type StoreKitProduct } from "@/services/storeKitService";
import {
  appleProductIds,
  monthlyAppleProducts,
  monthlyAppleSizeProducts
} from "./applePricingPolicy";

type CatalogState = {
  products: StoreKitProduct[];
  requestKey: string;
  loading: boolean;
  error: string | null;
};

const noSizes: readonly string[] = [];
const idle: CatalogState = { products: [], requestKey: "", loading: true, error: null };

interface CatalogEvents {
  visibility?: EventTarget & { visibilityState: DocumentVisibilityState };
  focus?: EventTarget;
}

const browserEvents: CatalogEvents = {
  visibility: typeof document === "undefined" ? undefined : document,
  focus: typeof window === "undefined" ? undefined : window
};

function stopListening(remove: (() => void) | undefined): void {
  try {
    // Native listener cleanup can return a Promise despite the bridge's void
    // callback type. A late unregister failure must not become unhandled.
    void Promise.resolve(remove?.()).catch(() => {});
  } catch {
    // Teardown is best effort; all callbacks are fenced by active/generation.
  }
}

export function useAppleProducts(
  variant: string | undefined,
  bridge: Pick<StoreKitBridge, "getProducts" | "onStorefront"> = storeKit,
  events: CatalogEvents = browserEvents,
  sizeIds: readonly string[] = noSizes
) {
  const ids = appleProductIds(variant);
  const catalog = useStoreKitCatalog(
    ids ? [...Object.values(ids), ...sizeIds] : [],
    bridge,
    events
  );
  const products = ids ? monthlyAppleProducts(catalog.products, ids) : {};
  return {
    products,
    sizes: monthlyAppleSizeProducts(catalog.products, sizeIds),
    loading: catalog.loading,
    error:
      catalog.error ??
      (!catalog.loading && Object.keys(products).length !== 2
        ? "Some plans are unavailable from the App Store. Try reloading prices."
        : null),
    retry: catalog.retry
  };
}

/** Prices are scoped to the exact request, storefront and latest refresh. */
export function useStoreKitCatalog(
  productIds: readonly string[],
  bridge: Pick<StoreKitBridge, "getProducts" | "onStorefront"> = storeKit,
  events: CatalogEvents = browserEvents
) {
  const [state, setState] = useState<CatalogState>(idle);
  const [attempt, setAttempt] = useState(0);
  const requestKey = JSON.stringify(productIds);

  useEffect(() => {
    let active = true;
    let generation = 0;
    let removeListener: (() => void) | undefined;
    let listening = false;
    const ids: string[] = JSON.parse(requestKey);
    const load = async () => {
      const request = ++generation;
      setState(idle);
      try {
        if (ids.length === 0) throw new Error("empty_catalog");
        const products = await bridge.getProducts(ids);
        if (!active || request !== generation) return;
        setState({ products, requestKey, loading: false, error: null });
      } catch {
        if (active && request === generation) {
          setState({
            products: [],
            requestKey,
            loading: false,
            error: "App Store prices could not be loaded. Try again when you are connected."
          });
        }
      }
    };
    const refreshOnResume = () => {
      if (active && listening && events.visibility?.visibilityState !== "hidden") void load();
    };
    events.visibility?.addEventListener("visibilitychange", refreshOnResume);
    events.focus?.addEventListener("focus", refreshOnResume);
    // Install the listener first so a storefront change cannot leave an old price
    // actionable between the initial request and event registration.
    void bridge
      .onStorefront(() => {
        if (active) void load();
      })
      .then((remove) => {
        if (!active) {
          stopListening(remove);
          return;
        }
        removeListener = remove;
        listening = true;
        void load();
      })
      .catch(() => {
        if (active) {
          setState({
            products: [],
            requestKey,
            loading: false,
            error: "Could not connect to the App Store."
          });
        }
      });
    return () => {
      active = false;
      generation++;
      events.visibility?.removeEventListener("visibilitychange", refreshOnResume);
      events.focus?.removeEventListener("focus", refreshOnResume);
      stopListening(removeListener);
    };
  }, [bridge, attempt, events, requestKey]);

  const retry = useCallback(() => setAttempt((value) => value + 1), []);
  return { ...(state.requestKey === requestKey ? state : idle), retry };
}
