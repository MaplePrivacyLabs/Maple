import { nativeCallbackScheme, parseMapleAppVariant } from "@/config/mapleAppVariant";
import type { StoreKitProduct } from "@/services/storeKitService";
import { isIOS, isMobile } from "@/utils/platform";
import type { AppleCreditPack, BillingStatus } from "./billingApi";
import { isPaidPlan } from "./plan";

const amounts = [20000, 40000, 100000, 400000];

export function isAppleCreditProduct(id: string): boolean {
  return amounts.some(
    (amount) =>
      id === `cloud.opensecret.maple.credits.${amount}` ||
      id === `cloud.opensecret.maple.dev.credits.${amount}`
  );
}

/** Only offer packs enabled for this app by billing. Neither subscription
 * conflicts nor the selected payment provider change who can use credits. */
export function appleCreditPacks(
  status: BillingStatus | null | undefined,
  variant: string | undefined = import.meta.env.VITE_MAPLE_APP_VARIANT
): AppleCreditPack[] {
  if (
    status?.ios_iap_enabled !== true ||
    status.is_subscribed !== true ||
    !isPaidPlan(status) ||
    !Array.isArray(status.ios_credit_packs)
  )
    return [];
  let bundle: string;
  try {
    bundle = nativeCallbackScheme(parseMapleAppVariant(variant));
  } catch {
    return [];
  }
  if (bundle === "cloud.opensecret.maple.dev" && status.ios_sandbox_credits_enabled !== true) {
    return [];
  }
  const listed = status.ios_credit_packs;
  return amounts.flatMap((credits) => {
    const id = `${bundle}.credits.${credits}`;
    const matches = listed.filter((pack) => pack?.product_id === id);
    return matches.length === 1 && matches[0].credits === credits ? matches : [];
  });
}

export function canBuyCredits(status: BillingStatus | null | undefined): boolean {
  return !isMobile() || (isIOS() && appleCreditPacks(status).length > 0);
}

export function creditOffers(
  packs: AppleCreditPack[],
  products: StoreKitProduct[],
  sandboxEnabled = false
) {
  return packs.flatMap((pack) => {
    const matches = products.filter((p) => p?.productId === pack.product_id);
    const product = matches.length === 1 ? matches[0] : undefined;
    const allowed = pack.product_id.startsWith("cloud.opensecret.maple.dev.")
      ? sandboxEnabled
      : product?.appEnvironment === "Production" ||
        (sandboxEnabled && product?.appEnvironment === "Sandbox");
    return allowed &&
      product?.isConsumable === true &&
      product.subscriptionPeriod === null &&
      typeof product.formattedPrice === "string" &&
      product.formattedPrice.trim() &&
      /^[A-Z]{3}$/.test(product.priceCurrencyCode)
      ? [{ ...pack, price: product.formattedPrice }]
      : [];
  });
}
