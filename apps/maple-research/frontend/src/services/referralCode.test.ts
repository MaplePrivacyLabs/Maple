import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
  bindClaimUser,
  captureReferralFromLocation,
  clearHeldReferralCode,
  clearReferralCodeIfMatch,
  clearReferralSessionState,
  clearUnconfirmedAppliedClaim,
  consumeLastClaimResult,
  hasUnconfirmedAppliedClaim,
  holdReferralCode,
  markReferralClaimApplied,
  normalizeReferralCode,
  peekReferralCode,
  REFERRAL_CLAIM_APPLIED_STORAGE_KEY,
  REFERRAL_STORAGE_KEY,
  REFERRAL_TTL_MS,
  resetReferralCodeStateForTests,
  settleReferralClaim,
  subscribeLastClaimResult
} from "./referralCode";
import type { ReferralClaimResponse } from "./referralsApi";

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

beforeEach(() => {
  originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    value: createMemoryStorage(),
    configurable: true,
    writable: true
  });
  resetReferralCodeStateForTests();
});

afterEach(() => {
  resetReferralCodeStateForTests();
  if (originalLocalStorage) {
    Object.defineProperty(globalThis, "localStorage", originalLocalStorage);
  } else {
    delete (globalThis as Record<string, unknown>).localStorage;
  }
});

describe("normalizeReferralCode", () => {
  test("trims, uppercases, strips spaces and hyphens, and validates length", () => {
    expect(normalizeReferralCode(" k7qm-p4xa ")).toBe("K7QMP4XA");
    expect(normalizeReferralCode("k7qm p4xa")).toBe("K7QMP4XA");
    expect(normalizeReferralCode("tftc")).toBe("TFTC");
    expect(normalizeReferralCode("abc")).toBeNull();
    expect(normalizeReferralCode("abcdefghijk")).toBeNull();
    expect(normalizeReferralCode("K7QM_P4XA")).toBeNull();
    expect(normalizeReferralCode("")).toBeNull();
  });
});

describe("captureReferralFromLocation", () => {
  test("captures #ref= and strips only ref while preserving query and other hash segments", () => {
    const replaced: string[] = [];
    const loc = {
      pathname: "/signup",
      search: "?next=%2Fpricing&selected_plan=pro",
      hash: "#ref=k7qm-p4xa&section=top"
    };
    const hist = {
      state: { from: "test" },
      replaceState(_state: unknown, _title: string, url?: string | URL | null) {
        replaced.push(String(url));
      }
    };

    expect(captureReferralFromLocation(loc, hist)).toBe(true);
    expect(peekReferralCode()?.code).toBe("K7QMP4XA");
    expect(replaced).toEqual(["/signup?next=%2Fpricing&selected_plan=pro#section=top"]);
  });

  test("captures standalone #ref= and strips hash completely", () => {
    const replaced: string[] = [];
    const loc = {
      pathname: "/pricing",
      search: "?next=%2Fpricing",
      hash: "#ref=K7QMP4XA"
    };
    const hist = {
      state: null,
      replaceState(_state: unknown, _title: string, url?: string | URL | null) {
        replaced.push(String(url));
      }
    };

    expect(captureReferralFromLocation(loc, hist)).toBe(true);
    expect(peekReferralCode()?.code).toBe("K7QMP4XA");
    expect(replaced).toEqual(["/pricing?next=%2Fpricing"]);
  });

  test("leaves ?ref= marketing attribution alone: not captured, not stripped", () => {
    for (const search of ["?ref=twitter", "?ref=hn", "?ref=K7QMP4XA&next=%2Fpricing"]) {
      const replaced: string[] = [];
      const hist = {
        state: null,
        replaceState(_state: unknown, _title: string, url?: string | URL | null) {
          replaced.push(String(url));
        }
      };

      expect(captureReferralFromLocation({ pathname: "/signup", search, hash: "" }, hist)).toBe(
        false
      );
      expect(peekReferralCode()).toBeNull();
      expect(replaced).toEqual([]);
    }
  });

  test("captures #ref= and keeps a ?ref= attribution param in the URL", () => {
    const replaced: string[] = [];
    const hist = {
      state: null,
      replaceState(_state: unknown, _title: string, url?: string | URL | null) {
        replaced.push(String(url));
      }
    };

    expect(
      captureReferralFromLocation(
        { pathname: "/", search: "?ref=twitter", hash: "#ref=TFTC" },
        hist
      )
    ).toBe(true);
    expect(peekReferralCode()?.code).toBe("TFTC");
    expect(replaced).toEqual(["/?ref=twitter"]);
  });

  test("does nothing when no ref parameter is present", () => {
    const replaced: string[] = [];
    const loc = { pathname: "/pricing", search: "?selected_plan=pro", hash: "#faq" };
    const hist = {
      state: null,
      replaceState(_state: unknown, _title: string, url?: string | URL | null) {
        replaced.push(String(url));
      }
    };

    expect(captureReferralFromLocation(loc, hist)).toBe(false);
    expect(peekReferralCode()).toBeNull();
    expect(replaced).toEqual([]);
  });
});

describe("TTL, localStorage fallback, and cross-account isolation", () => {
  test("expires held codes after 24 hours", () => {
    const t0 = 1_700_000_000_000;
    expect(holdReferralCode("K7QMP4XA", t0)).toBe(true);
    expect(peekReferralCode(t0 + REFERRAL_TTL_MS)?.code).toBe("K7QMP4XA");
    expect(peekReferralCode(t0 + REFERRAL_TTL_MS + 1)).toBeNull();
    expect(globalThis.localStorage.getItem(REFERRAL_STORAGE_KEY)).toBeNull();
  });

  test("falls back to in-memory storage when localStorage throws", () => {
    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem() {
          throw new Error("blocked");
        },
        setItem() {
          throw new Error("blocked");
        },
        removeItem() {
          throw new Error("blocked");
        }
      },
      configurable: true,
      writable: true
    });

    const t0 = 1_700_000_000_000;
    expect(holdReferralCode("k7qm-p4xa", t0)).toBe(true);
    expect(peekReferralCode(t0)).toEqual({ code: "K7QMP4XA", savedAt: t0, claimUser: null });
    expect(clearReferralCodeIfMatch("K7QMP4XA", t0, t0)).toBe(true);
    expect(peekReferralCode(t0)).toBeNull();
  });

  test("bindClaimUser prevents cross-account code theft", () => {
    const t0 = 1_700_000_000_000;
    holdReferralCode("K7QMP4XA", t0);

    const bound = bindClaimUser("user-a", t0);
    expect(bound).toEqual({ code: "K7QMP4XA", savedAt: t0, claimUser: "user-a" });
    expect(bindClaimUser("user-a", t0)?.claimUser).toBe("user-a");

    expect(bindClaimUser("user-b", t0)).toBeNull();
    expect(peekReferralCode(t0)).toBeNull();
  });

  test("clearReferralCodeIfMatch preserves newer codes", () => {
    const t1 = 1_700_000_000_000;
    const t2 = t1 + 5000;
    holdReferralCode("AAAAAAAA", t1);
    holdReferralCode("BBBBBBBB", t2);

    expect(clearReferralCodeIfMatch("AAAAAAAA", t1, t2)).toBe(false);
    expect(peekReferralCode(t2)?.code).toBe("BBBBBBBB");
    expect(clearReferralCodeIfMatch("BBBBBBBB", t2, t2)).toBe(true);
    expect(peekReferralCode(t2)).toBeNull();
  });
});

describe("settleReferralClaim", () => {
  test("shares one request between concurrent callers and clears the held code", async () => {
    holdReferralCode("K7QMP4XA");
    const calls: string[] = [];
    let resolveClaim!: (result: ReferralClaimResponse) => void;
    const claim = (code: string) => {
      calls.push(code);
      return new Promise<ReferralClaimResponse>((resolve) => {
        resolveClaim = resolve;
      });
    };

    const first = settleReferralClaim("user-a", claim);
    const second = settleReferralClaim("user-a", claim);
    expect(calls).toEqual(["K7QMP4XA"]);
    expect(peekReferralCode()?.claimUser).toBe("user-a");

    resolveClaim({ status: "applied", referral_id: "ref_1" });
    expect(await first).toEqual({ status: "applied", referral_id: "ref_1" });
    expect(await second).toEqual({ status: "applied", referral_id: "ref_1" });
    expect(peekReferralCode()).toBeNull();
    expect(consumeLastClaimResult("user-a")).toBeNull();

    // Nothing left to claim: no further request.
    expect(await settleReferralClaim("user-a", claim)).toBeNull();
    expect(calls).toHaveLength(1);
  });

  test("a transient failure rejects, keeps the code held, and the next call retries", async () => {
    holdReferralCode("K7QMP4XA");
    let attempts = 0;
    const claim = async (): Promise<ReferralClaimResponse> => {
      attempts += 1;
      if (attempts === 1) throw new Error("Failed to claim referral code (503)");
      return { status: "applied", referral_id: "ref_retry" };
    };

    await expect(settleReferralClaim("user-a", claim)).rejects.toThrow("503");
    expect(peekReferralCode()).toMatchObject({ code: "K7QMP4XA", claimUser: "user-a" });

    expect(await settleReferralClaim("user-a", claim)).toEqual({
      status: "applied",
      referral_id: "ref_retry"
    });
    expect(attempts).toBe(2);
    expect(peekReferralCode()).toBeNull();
  });

  test("drops a code bound to another account without calling the API", async () => {
    holdReferralCode("K7QMP4XA");
    bindClaimUser("user-a");
    let called = false;

    const result = await settleReferralClaim("user-b", async () => {
      called = true;
      return { status: "applied" };
    });

    expect(result).toBeNull();
    expect(called).toBe(false);
    expect(peekReferralCode()).toBeNull();
  });

  test("a rejection is announced to subscribers and readable only by the claiming account", async () => {
    holdReferralCode("ZZZZZZZZ");
    let notified = 0;
    const unsubscribe = subscribeLastClaimResult(() => {
      notified += 1;
    });

    await settleReferralClaim("user-a", async () => ({ status: "own_code" }));
    expect(notified).toBe(1);
    expect(consumeLastClaimResult("user-b")).toBeNull();
    expect(consumeLastClaimResult("user-a")).toEqual({ status: "own_code" });
    expect(consumeLastClaimResult("user-a")).toBeNull();

    unsubscribe();
    holdReferralCode("YYYYYYYY");
    await settleReferralClaim("user-a", async () => ({ status: "not_found" }));
    expect(notified).toBe(1);
  });
});

describe("unconfirmed applied claim", () => {
  test("an applied claim leaves account-scoped evidence after the held code is cleared", async () => {
    holdReferralCode("K7QMP4XA");
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(false);

    await settleReferralClaim("user-a", async () => ({ status: "applied", referral_id: "ref_1" }));

    expect(peekReferralCode()).toBeNull();
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(true);
    expect(hasUnconfirmedAppliedClaim("user-b")).toBe(false);

    // Another account can neither read nor clear it.
    clearUnconfirmedAppliedClaim("user-b");
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(true);

    clearUnconfirmedAppliedClaim("user-a");
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(false);
    expect(globalThis.localStorage.getItem(REFERRAL_CLAIM_APPLIED_STORAGE_KEY)).toBeNull();
  });

  test("a rejected or failed claim leaves no evidence", async () => {
    holdReferralCode("K7QMP4XA");
    await settleReferralClaim("user-a", async () => ({ status: "own_code" }));
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(false);

    holdReferralCode("K7QMP4XA");
    await expect(
      settleReferralClaim("user-a", async () => {
        throw new Error("Failed to claim referral code (503)");
      })
    ).rejects.toThrow("503");
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(false);
  });

  test("survives a reload, and falls back to memory when storage throws", () => {
    markReferralClaimApplied("user-a");
    expect(
      JSON.parse(globalThis.localStorage.getItem(REFERRAL_CLAIM_APPLIED_STORAGE_KEY)!)
    ).toEqual({ userId: "user-a" });
    clearUnconfirmedAppliedClaim("user-a");

    Object.defineProperty(globalThis, "localStorage", {
      value: {
        getItem() {
          throw new Error("denied");
        },
        setItem() {
          throw new Error("denied");
        },
        removeItem() {
          throw new Error("denied");
        }
      },
      configurable: true,
      writable: true
    });
    markReferralClaimApplied("user-a");
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(true);
    expect(hasUnconfirmedAppliedClaim("user-b")).toBe(false);
    clearUnconfirmedAppliedClaim("user-a");
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(false);
  });

  test("clearHeldReferralCode drops a held code without touching applied evidence", () => {
    holdReferralCode("K7QMP4XA");
    markReferralClaimApplied("user-a");
    clearHeldReferralCode();
    expect(peekReferralCode()).toBeNull();
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(true);
  });

  test("clearReferralSessionState drops held code, applied evidence, and rejected notice", async () => {
    holdReferralCode("K7QMP4XA");
    await settleReferralClaim("user-a", async () => ({ status: "already_used" }));
    holdReferralCode("M9R2W5NB");
    markReferralClaimApplied("user-a");

    clearReferralSessionState("user-a");

    expect(peekReferralCode()).toBeNull();
    expect(hasUnconfirmedAppliedClaim("user-a")).toBe(false);
    expect(consumeLastClaimResult("user-a")).toBeNull();
  });
});
