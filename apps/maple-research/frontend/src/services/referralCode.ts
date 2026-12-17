import type { ReferralClaimResponse } from "./referralsApi";

export const REFERRAL_STORAGE_KEY = "maple_referral_code";
export const REFERRAL_TTL_MS = 24 * 60 * 60 * 1000;
export const REFERRAL_CLAIM_APPLIED_STORAGE_KEY = "maple_referral_claim_applied";

export interface HeldReferralCode {
  code: string;
  savedAt: number;
  claimUser: string | null;
}

function parseHeldReferralCode(raw: unknown): HeldReferralCode | null {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return null;
  }
  const candidate = raw as Record<string, unknown>;
  if (
    typeof candidate.code !== "string" ||
    typeof candidate.savedAt !== "number" ||
    !Number.isFinite(candidate.savedAt)
  ) {
    return null;
  }
  const code = normalizeReferralCode(candidate.code);
  if (!code) {
    return null;
  }
  return {
    code,
    savedAt: candidate.savedAt,
    claimUser: typeof candidate.claimUser === "string" ? candidate.claimUser : null
  };
}

// Same-tab fallback for when localStorage is unavailable or throws. While it
// holds an entry it is the source of truth.
let memoryEntry: HeldReferralCode | null = null;

function clearHeld(): void {
  memoryEntry = null;
  try {
    globalThis.localStorage?.removeItem(REFERRAL_STORAGE_KEY);
  } catch {
    // Storage may be disabled (e.g. private mode); the in-memory entry is already cleared.
  }
}

function writeHeld(entry: HeldReferralCode): void {
  try {
    globalThis.localStorage.setItem(REFERRAL_STORAGE_KEY, JSON.stringify(entry));
    memoryEntry = null;
  } catch {
    memoryEntry = entry;
  }
}

function readHeld(now: number): HeldReferralCode | null {
  let entry = memoryEntry;
  if (!entry) {
    try {
      const raw = globalThis.localStorage?.getItem(REFERRAL_STORAGE_KEY);
      entry = typeof raw === "string" ? parseHeldReferralCode(JSON.parse(raw)) : null;
    } catch {
      entry = null;
    }
  }
  if (entry && now - entry.savedAt > REFERRAL_TTL_MS) {
    clearHeld();
    return null;
  }
  return entry;
}

/**
 * Normalizes a raw referral code: trims outer whitespace, strips spaces and
 * `-`, uppercases ASCII characters, and validates /^[A-Z0-9]{4,10}$/.
 */
export function normalizeReferralCode(raw: string): string | null {
  const cleaned = raw.trim().replace(/[ -]/g, "");
  if (!/^[A-Za-z0-9]{4,10}$/.test(cleaned)) {
    return null;
  }
  return cleaned.toUpperCase();
}

export function holdReferralCode(raw: string, now: number = Date.now()): boolean {
  const normalized = normalizeReferralCode(raw);
  if (!normalized) {
    return false;
  }
  writeHeld({ code: normalized, savedAt: now, claimUser: null });
  return true;
}

export function peekReferralCode(now: number = Date.now()): HeldReferralCode | null {
  return readHeld(now);
}

export function bindClaimUser(userId: string, now: number = Date.now()): HeldReferralCode | null {
  const entry = readHeld(now);
  if (!entry) {
    return null;
  }
  if (entry.claimUser === userId) {
    return entry;
  }
  if (entry.claimUser !== null) {
    // Bound to a different account in this browser — drop to prevent cross-account bleed.
    clearHeld();
    return null;
  }
  const bound: HeldReferralCode = { ...entry, claimUser: userId };
  writeHeld(bound);
  return bound;
}

export function clearReferralCodeIfMatch(
  code: string,
  savedAt: number,
  now: number = Date.now()
): boolean {
  const entry = readHeld(now);
  if (!entry || entry.code !== code || entry.savedAt !== savedAt) {
    return false;
  }
  clearHeld();
  return true;
}

function stripRefFromHash(hash: string): { refValue: string | null; nextHash: string } {
  if (!hash || !hash.startsWith("#")) {
    return { refValue: null, nextHash: hash };
  }
  const body = hash.slice(1);
  if (!body) {
    return { refValue: null, nextHash: "" };
  }

  const segments = body.split("&");
  let refValue: string | null = null;
  const kept: string[] = [];

  for (const segment of segments) {
    const eqIndex = segment.indexOf("=");
    if (eqIndex !== -1) {
      const key = segment.slice(0, eqIndex);
      if (key === "ref") {
        if (refValue === null) {
          try {
            refValue = decodeURIComponent(segment.slice(eqIndex + 1));
          } catch {
            refValue = segment.slice(eqIndex + 1);
          }
        }
        continue;
      }
    }
    kept.push(segment);
  }

  if (refValue === null) {
    return { refValue: null, nextHash: hash };
  }
  return {
    refValue,
    nextHash: kept.length > 0 ? `#${kept.join("&")}` : ""
  };
}

/**
 * Captures `#ref=CODE` from the current URL, holds it with a 24-hour TTL, and
 * strips only that hash segment via history.replaceState. The query string is
 * never read or rewritten: `?ref=` belongs to marketing attribution.
 */
export function captureReferralFromLocation(
  loc: Pick<Location, "pathname" | "search" | "hash"> | undefined = typeof window !== "undefined"
    ? window.location
    : undefined,
  hist: Pick<History, "state" | "replaceState"> | undefined = typeof window !== "undefined"
    ? window.history
    : undefined
): boolean {
  if (!loc) {
    return false;
  }

  const { refValue, nextHash } = stripRefFromHash(loc.hash);
  if (refValue === null) {
    return false;
  }

  const held = holdReferralCode(refValue);

  if (hist) {
    try {
      hist.replaceState(hist.state, "", `${loc.pathname}${loc.search}${nextHash}`);
    } catch {
      // Ignore History API errors in restricted environments.
    }
  }

  return held;
}

// Same-tab fallback, as for the held code.
let memoryAppliedClaimUser: string | null = null;

function readAppliedClaimUser(): string | null {
  if (memoryAppliedClaimUser !== null) {
    return memoryAppliedClaimUser;
  }
  try {
    const raw = globalThis.localStorage?.getItem(REFERRAL_CLAIM_APPLIED_STORAGE_KEY);
    const parsed: unknown = typeof raw === "string" ? JSON.parse(raw) : null;
    if (typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)) {
      const { userId } = parsed as Record<string, unknown>;
      return typeof userId === "string" && userId ? userId : null;
    }
  } catch {
    // Unreadable evidence is no evidence.
  }
  return null;
}

/**
 * Records that `userId`'s claim was applied, once the held code that showed a
 * discount was owed is gone. It stands in for that code until a
 * `GET /v1/referral` confirms the referral, so a checkout that cannot read the
 * referral still knows not to charge full price.
 */
export function markReferralClaimApplied(userId: string): void {
  try {
    globalThis.localStorage.setItem(REFERRAL_CLAIM_APPLIED_STORAGE_KEY, JSON.stringify({ userId }));
    memoryAppliedClaimUser = null;
  } catch {
    memoryAppliedClaimUser = userId;
  }
}

/** Whether `userId` has an applied claim no `GET /v1/referral` has confirmed. Never another account's. */
export function hasUnconfirmedAppliedClaim(userId: string): boolean {
  return readAppliedClaimUser() === userId;
}

/** Drops `userId`'s evidence: the referral was read, or the account signed out. */
export function clearUnconfirmedAppliedClaim(userId: string): void {
  if (readAppliedClaimUser() !== userId) {
    return;
  }
  memoryAppliedClaimUser = null;
  try {
    globalThis.localStorage?.removeItem(REFERRAL_CLAIM_APPLIED_STORAGE_KEY);
  } catch {
    // Storage may be disabled; the in-memory evidence is already cleared.
  }
}

/** Drops any held `#ref=` code (for example after a manual claim succeeds). */
export function clearHeldReferralCode(): void {
  clearHeld();
}

/**
 * Drops all local referral state on explicit sign-out or account deletion so
 * an unused `#ref=` link or notice cannot carry over to the next account on a
 * shared browser.
 */
export function clearReferralSessionState(userId?: string): void {
  clearHeld();
  if (userId) {
    clearUnconfirmedAppliedClaim(userId);
  }
  if (!userId || lastClaimResult?.userId === userId) {
    lastClaimResult = null;
  }
}

interface ScopedClaimResult {
  userId: string;
  result: ReferralClaimResponse;
}

let lastClaimResult: ScopedClaimResult | null = null;
const claimResultListeners = new Set<() => void>();
const claimsInFlight = new Map<string, Promise<ReferralClaimResponse>>();

/** Records a claim the server answered without applying, for that account's one-time notice. */
function setLastClaimResult(userId: string, result: ReferralClaimResponse): void {
  lastClaimResult = { userId, result };
  for (const listener of [...claimResultListeners]) listener();
}

/** Takes the pending notice for `userId`. Another account's result is never returned. */
export function consumeLastClaimResult(userId: string): ReferralClaimResponse | null {
  if (lastClaimResult?.userId !== userId) {
    return null;
  }
  const { result } = lastClaimResult;
  lastClaimResult = null;
  return result;
}

/** Notifies when a claim result is recorded, however late the claim settles. */
export function subscribeLastClaimResult(listener: () => void): () => void {
  claimResultListeners.add(listener);
  return () => {
    claimResultListeners.delete(listener);
  };
}

/**
 * Claims the held code for `userId`, at most once per held code however many
 * callers ask: concurrent callers share one request. Resolves to the server's
 * answer, or `null` when this account has nothing to claim. A transient
 * failure rejects and leaves the code held, so the next call retries it.
 */
export function settleReferralClaim(
  userId: string,
  claim: (code: string) => Promise<ReferralClaimResponse>
): Promise<ReferralClaimResponse | null> {
  // A code bound to another account in this browser is dropped here.
  const held = bindClaimUser(userId);
  if (!held) {
    return Promise.resolve(null);
  }

  const key = `${userId}:${held.code}:${held.savedAt}`;
  let request = claimsInFlight.get(key);
  if (!request) {
    request = (async () => {
      try {
        const result = await claim(held.code);
        if (result.status === "applied") {
          // Recorded before the code is dropped, so a discount is never unaccounted for.
          markReferralClaimApplied(userId);
        } else {
          setLastClaimResult(userId, result);
        }
        clearReferralCodeIfMatch(held.code, held.savedAt);
        return result;
      } finally {
        claimsInFlight.delete(key);
      }
    })();
    claimsInFlight.set(key, request);
  }
  return request;
}

export function resetReferralCodeStateForTests(): void {
  clearHeld();
  memoryAppliedClaimUser = null;
  try {
    globalThis.localStorage?.removeItem(REFERRAL_CLAIM_APPLIED_STORAGE_KEY);
  } catch {
    // Storage may be disabled.
  }
  lastClaimResult = null;
  claimResultListeners.clear();
  claimsInFlight.clear();
}
