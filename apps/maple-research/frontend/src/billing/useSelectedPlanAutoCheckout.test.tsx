import { afterEach, describe, expect, test } from "bun:test";
import { useRef } from "react";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { useSelectedPlanAutoCheckout } from "./useSelectedPlanAutoCheckout";

interface Plan {
  id: string;
}

let renderer: ReactTestRenderer | undefined;

afterEach(() => {
  act(() => renderer?.unmount());
  renderer = undefined;
});

/**
 * Mirrors the pricing page: `start` is rebuilt on every render, and `launches`
 * says whether it gets as far as launching checkout.
 */
function Page({
  product,
  launches,
  started
}: {
  product: Plan | undefined;
  launches: boolean;
  started: string[];
}) {
  const launched = useRef<string | null>(null);
  useSelectedPlanAutoCheckout(
    product,
    (plan) => {
      started.push(plan.id);
      if (launches) launched.current = plan.id;
    },
    launched
  );
  return null;
}

describe("useSelectedPlanAutoCheckout", () => {
  const pro: Plan = { id: "prod_pro" };

  test("a launched checkout is not started again when it fails and the page re-renders", () => {
    const started: string[] = [];
    act(() => {
      renderer = create(<Page product={pro} launches started={started} />);
    });
    expect(started).toEqual(["prod_pro"]);

    // Checkout in flight (page not ready), then failed and ready again, with a
    // rebuilt `start` each time: the old loop relaunched here.
    for (const product of [undefined, pro, pro, undefined, pro]) {
      act(() => renderer!.update(<Page product={product} launches started={started} />));
    }
    expect(started).toEqual(["prod_pro"]);
  });

  test("waits for the page to be ready, and retries a start that declined to launch", () => {
    const started: string[] = [];
    act(() => {
      renderer = create(<Page product={undefined} launches={false} started={started} />);
    });
    expect(started).toEqual([]);

    // Ready, but e.g. email verification is still pending.
    act(() => renderer!.update(<Page product={pro} launches={false} started={started} />));
    expect(started).toEqual(["prod_pro"]);

    // Verified: this time it launches, and then stays launched.
    act(() => renderer!.update(<Page product={pro} launches started={started} />));
    act(() => renderer!.update(<Page product={pro} launches started={started} />));
    expect(started).toEqual(["prod_pro", "prod_pro"]);
  });
});
