import { useEffect, type MutableRefObject } from "react";

/**
 * Starts checkout for a `selected_plan` handoff, at most once per launch.
 *
 * `product` is the selected plan once the page is ready for it, else
 * `undefined`. `start` may decline (for example while email verification is
 * pending) and is offered the plan again when it changes. Once a checkout has
 * actually launched, recorded in `launchedProductId`, the plan is never
 * started again: a checkout that failed must not relaunch itself.
 */
export function useSelectedPlanAutoCheckout<P extends { id: string }>(
  product: P | undefined,
  start: (product: P) => void,
  launchedProductId: MutableRefObject<string | null>
): void {
  useEffect(() => {
    if (product && launchedProductId.current !== product.id) {
      start(product);
    }
  }, [product, start, launchedProductId]);
}
