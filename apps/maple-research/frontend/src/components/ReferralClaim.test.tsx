import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { StrictMode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import type { ReferralClaimResponse } from "@/services/referralsApi";
import {
  bindClaimUser,
  consumeLastClaimResult,
  holdReferralCode,
  peekReferralCode,
  resetReferralCodeStateForTests
} from "@/services/referralCode";
import { REFERRAL_QUERY_KEY } from "@/services/referralsService";
import { ReferralClaimEffect } from "./ReferralClaim";

function createMemoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear() {
      map.clear();
    },
    getItem(key: string) {
      return map.has(key) ? map.get(key)! : null;
    },
    key(index: number) {
      return Array.from(map.keys())[index] ?? null;
    },
    removeItem(key: string) {
      map.delete(key);
    },
    setItem(key: string, value: string) {
      map.set(key, String(value));
    }
  };
}

let originalLocalStorage: PropertyDescriptor | undefined;
let renderer: ReactTestRenderer | undefined;

async function flush(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
}

beforeEach(() => {
  originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    value: createMemoryStorage(),
    configurable: true,
    writable: true
  });
  resetReferralCodeStateForTests();
});

afterEach(async () => {
  if (renderer) {
    const toUnmount = renderer;
    renderer = undefined;
    await act(async () => {
      toUnmount.unmount();
    });
  }
  resetReferralCodeStateForTests();
  if (originalLocalStorage) {
    Object.defineProperty(globalThis, "localStorage", originalLocalStorage);
  } else {
    delete (globalThis as Record<string, unknown>).localStorage;
  }
});

function mountClaimEffect(
  queryClient: QueryClient,
  props: {
    userId: string | undefined;
    referralsEnabled: boolean | undefined;
    isGuestUser?: boolean;
    claimReferralCode: (code: string) => Promise<ReferralClaimResponse>;
  },
  strict = false
): ReactTestRenderer {
  const tree = (
    <QueryClientProvider client={queryClient}>
      <ReferralClaimEffect isGuestUser={false} {...props} />
    </QueryClientProvider>
  );
  let created!: ReactTestRenderer;
  act(() => {
    created = create(strict ? <StrictMode>{tree}</StrictMode> : tree);
  });
  renderer = created;
  return created;
}

describe("ReferralClaimEffect", () => {
  test("does not claim when referrals flag is off", async () => {
    holdReferralCode("K7QMP4XA");
    const calls: string[] = [];

    mountClaimEffect(new QueryClient(), {
      userId: "user-1",
      referralsEnabled: false,
      claimReferralCode: async (code) => {
        calls.push(code);
        return { status: "applied", referral_id: "ref_1" };
      }
    });
    await flush();

    expect(calls).toEqual([]);
    expect(peekReferralCode()?.code).toBe("K7QMP4XA");
  });

  test("does not auto-claim for a guest account", async () => {
    holdReferralCode("K7QMP4XA");
    const calls: string[] = [];

    mountClaimEffect(new QueryClient(), {
      userId: "guest-1",
      referralsEnabled: true,
      isGuestUser: true,
      claimReferralCode: async (code) => {
        calls.push(code);
        return { status: "applied", referral_id: "ref_1" };
      }
    });
    await flush();

    expect(calls).toEqual([]);
    expect(peekReferralCode()).toMatchObject({ code: "K7QMP4XA", claimUser: null });
  });

  test("claims held code once in StrictMode, clears storage, and invalidates referral query", async () => {
    holdReferralCode("K7QMP4XA");
    const calls: string[] = [];
    let resolveClaim!: (res: ReferralClaimResponse) => void;

    const queryClient = new QueryClient();
    const invalidated: unknown[] = [];
    queryClient.invalidateQueries = (async (filters?: { queryKey?: unknown }) => {
      invalidated.push(filters?.queryKey);
    }) as typeof queryClient.invalidateQueries;

    mountClaimEffect(
      queryClient,
      {
        userId: "user-1",
        referralsEnabled: true,
        claimReferralCode: (code) => {
          calls.push(code);
          return new Promise((resolve) => {
            resolveClaim = resolve;
          });
        }
      },
      true
    );
    await flush();

    expect(calls).toEqual(["K7QMP4XA"]);
    resolveClaim({ status: "applied", referral_id: "ref_strict" });
    await flush();

    expect(peekReferralCode()).toBeNull();
    expect(consumeLastClaimResult("user-1")).toBeNull();
    expect(invalidated).toContainEqual(REFERRAL_QUERY_KEY);
  });

  test("stores non-applied claim statuses for that account's one-time banner and clears storage", async () => {
    holdReferralCode("ZZZZZZZZ");

    mountClaimEffect(new QueryClient(), {
      userId: "user-1",
      referralsEnabled: true,
      claimReferralCode: async () => ({ status: "not_found" })
    });
    await flush();

    expect(peekReferralCode()).toBeNull();
    expect(consumeLastClaimResult("user-1")).toEqual({ status: "not_found" });
  });

  test("keeps bound code on transient error so same user can retry", async () => {
    holdReferralCode("K7QMP4XA");

    mountClaimEffect(new QueryClient(), {
      userId: "user-1",
      referralsEnabled: true,
      claimReferralCode: async () => {
        throw new Error("503 Service Unavailable");
      }
    });
    await flush();

    const retained = peekReferralCode();
    expect(retained?.code).toBe("K7QMP4XA");
    expect(retained?.claimUser).toBe("user-1");
  });

  test("drops code bound to a different account without calling referrals API", async () => {
    holdReferralCode("K7QMP4XA");
    bindClaimUser("other-user");

    const calls: string[] = [];
    mountClaimEffect(new QueryClient(), {
      userId: "user-1",
      referralsEnabled: true,
      claimReferralCode: async (code) => {
        calls.push(code);
        return { status: "applied", referral_id: "ref_1" };
      }
    });
    await flush();

    expect(calls).toEqual([]);
    expect(peekReferralCode()).toBeNull();
  });
});
