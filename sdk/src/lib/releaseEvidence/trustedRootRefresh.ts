/*
 * Refreshing the Sigstore trusted root through TUF, on verification failure.
 *
 * The SDK ships a pinned trusted root. When a verification fails for a reason
 * a newer root can cure, the active root is refreshed through Sigstore's TUF
 * distribution and the bundle is verified once more against the new root.
 * Anything else fails without touching the network. This module owns the
 * refresh policy: a single attempt covers every concurrent failure, a
 * fifteen-minute cooldown from the start of each attempt covers every
 * outcome, and a refreshed root is installed only after it loads into the
 * managed-key verifier.
 *
 * The TUF fetch goes through one bounded wrapper: one deadline for the whole
 * refresh, a hard per-response byte cap, a hard cap on the number of
 * requests, and no cached or credentialed requests. Responses are read to
 * completion inside `fetch` and returned as buffered bytes, so a failure
 * rejects the `fetch` promise itself and never surfaces through a lazily read
 * body stream, where some engines rewrite it into a generic network error
 * that the TUF client reads as "no newer root". TUF caches live under the
 * `maple-sigstore-tuf-v1` namespace and are never cleared here; losing them
 * would discard rollback protection.
 */
import {
  ManagedKeyVerifier,
  STRICT_MANAGED_KEY_PROFILE,
  TrustedRootProvider,
  type TrustedRoot
} from "@freedomofpress/sigstore-browser";

import { embeddedTrustedRoot } from "./trustedRoot";
import { ensureEd25519Fallback } from "./verification";

/** The TUF refresh gets one shared deadline, matching the Rust SDK (4 s). */
export const TUF_REFRESH_DEADLINE_MS = 4_000;
/** Largest TUF response the refresh will hold in memory. */
export const TUF_MAX_RESPONSE_BYTES = 1024 * 1024;
/** Hard cap on requests per refresh, so a broken mirror cannot loop forever. */
export const TUF_MAX_REQUESTS = 32;
/** Minimum time between refresh attempts, whatever their outcome. */
export const ROOT_REFRESH_COOLDOWN_MS = 15 * 60 * 1000;
/** Dedicated storage namespace for this client's TUF cache. */
export const TUF_CACHE_NAMESPACE = "maple-sigstore-tuf-v1";

const DEFAULT_METADATA_URL = "https://tuf-repo-cdn.sigstore.dev/";
const DEFAULT_TARGET_BASE_URL = "https://tuf-repo-cdn.sigstore.dev/targets/";
/** The substring some engines put on network errors; must never appear here. */
const FORBIDDEN_MESSAGE = "Failed to fetch";

export type TufFetch = (input: string | URL | Request, init?: RequestInit) => Promise<Response>;

/** TUF repository wiring. Defaults point at Sigstore's production repository. */
export interface TufRefreshOptions {
  metadataUrl?: string;
  targetBaseUrl?: string;
  namespace?: string;
  /** Test seam for the shared deadline; defaults to TUF_REFRESH_DEADLINE_MS. */
  timeoutMs?: number;
  /** Test seam for the bootstrap root; production uses Sigstore's embedded one. */
  initialRoot?: string;
}

/** Test seams for the refresh; production callers pass nothing. */
export interface TrustedRootRefreshOptions {
  /** Inner fetch used for TUF requests; the wrapper bounds it. */
  tufFetchImpl?: TufFetch;
  tufOptions?: TufRefreshOptions;
  /** Clock for the cooldown; defaults to a monotonic performance clock. */
  now?: () => number;
}

function scrubMessage(message: string): string {
  if (message.toLowerCase().includes(FORBIDDEN_MESSAGE.toLowerCase())) {
    return "TUF request failed";
  }
  return message;
}

function toError(error: unknown): Error {
  if (error instanceof Error) {
    const message = scrubMessage(error.message);
    return message === error.message ? error : new Error(message);
  }
  return new Error("TUF request failed");
}

/**
 * Best-effort stream cancellation. A misbehaving stream may keep its
 * cancel() promise pending forever, so this never waits on it; the
 * rejection is swallowed the same way.
 */
function cancelBestEffort(stream: { cancel: () => Promise<void> } | null | undefined): void {
  if (!stream) {
    return;
  }
  try {
    void Promise.resolve(stream.cancel()).catch(() => {});
  } catch {
    // A synchronous throw from cancel() is equally ignorable.
  }
}

/** Cooldown clock; monotonic where available, matching the Rust SDK. */
function defaultNow(): number {
  const perf = globalThis.performance;
  if (perf && typeof perf.now === "function") {
    return perf.now();
  }
  return Date.now();
}

export interface BoundedTufFetchOptions {
  /** Inner fetch; defaults to the ambient fetch. */
  fetchImpl?: TufFetch;
  deadlineMs?: number;
  maxBytes?: number;
  maxRequests?: number;
}

/**
 * Builds the bounded fetch the TUF client uses. The deadline starts when the
 * fetch is created, so one instance covers one refresh. Every failure mode -
 * deadline, byte cap, request cap, network error - rejects the returned
 * promise, never a response body stream, and never with a message containing
 * "Failed to fetch". Non-2xx responses come back as empty responses so the
 * TUF client sees `ok: false` and stops its root walk on its own terms.
 */
export function createBoundedTufFetch(options: BoundedTufFetchOptions = {}): TufFetch {
  const inner = options.fetchImpl ?? ((input, init) => globalThis.fetch(input, init));
  const deadlineMs = options.deadlineMs ?? TUF_REFRESH_DEADLINE_MS;
  const maxBytes = options.maxBytes ?? TUF_MAX_RESPONSE_BYTES;
  const maxRequests = options.maxRequests ?? TUF_MAX_REQUESTS;

  const controller = new AbortController();
  const deadline = new Promise<never>((_resolve, reject) => {
    const fire = () => {
      const error = new Error(`TUF refresh exceeded the ${deadlineMs} ms deadline`);
      controller.abort(error);
      reject(error);
    };
    const timer = setTimeout(fire, deadlineMs);
    // Bun and Node return a Timeout with unref; browsers return a number.
    (timer as unknown as { unref?: () => void }).unref?.();
  });
  // Nobody may be awaiting `deadline` when it rejects; swallow it so the
  // process never reports an unhandled rejection.
  void deadline.catch(() => {});

  let requestCount = 0;

  const urlOf = (input: string | URL | Request): string => {
    if (typeof input === "string") {
      return input;
    }
    return input instanceof URL ? input.href : input.url;
  };

  const tooLarge = (limit: number) => new Error(`TUF response exceeded the ${limit}-byte limit`);

  async function readBody(response: Response): Promise<Uint8Array> {
    const body = response.body;
    if (!body || typeof body.getReader !== "function") {
      const buffer = new Uint8Array(await Promise.race([response.arrayBuffer(), deadline]));
      if (buffer.byteLength > maxBytes) {
        const error = tooLarge(maxBytes);
        controller.abort(error);
        throw error;
      }
      return buffer;
    }
    const reader = body.getReader();
    const chunks: Uint8Array[] = [];
    let total = 0;
    for (;;) {
      const chunk = await Promise.race([reader.read(), deadline]);
      if (chunk.done) {
        break;
      }
      total += chunk.value.byteLength;
      if (total > maxBytes) {
        const error = tooLarge(maxBytes);
        controller.abort(error);
        cancelBestEffort(reader);
        throw error;
      }
      chunks.push(chunk.value);
    }
    const bytes = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.byteLength;
    }
    return bytes;
  }

  return async function boundedTufFetch(input): Promise<Response> {
    requestCount += 1;
    if (requestCount > maxRequests) {
      const error = new Error(`TUF refresh exceeded the ${maxRequests}-request limit`);
      controller.abort(error);
      throw error;
    }
    if (controller.signal.aborted) {
      throw toError(controller.signal.reason ?? new Error("TUF refresh aborted"));
    }
    const url = urlOf(input);
    let response: Response;
    try {
      response = await Promise.race([
        inner(url, {
          method: "GET",
          credentials: "omit",
          redirect: "error",
          signal: controller.signal
        }),
        deadline
      ]);
    } catch (error) {
      throw toError(error);
    }
    if (!response.ok) {
      // Drain nothing: cancel and drop the body so a huge error page
      // cannot be buffered, and the TUF client sees a plain 4xx/5xx.
      cancelBestEffort(response.body);
      return new Response(null, { status: response.status, statusText: response.statusText });
    }
    let bytes: Uint8Array;
    try {
      bytes = await readBody(response);
    } catch (error) {
      throw toError(error);
    }
    return new Response(bytes as BodyInit, {
      status: response.status,
      statusText: response.statusText
    });
  };
}

export type RefreshOutcome = "refreshed" | "failed" | "skipped";

let activeRoot: TrustedRoot = embeddedTrustedRoot();
let rootGeneration = 0;
let lastAttemptMs: number | undefined;
let inFlight: Promise<RefreshOutcome> | undefined;

/** The trusted root verifications should use right now. */
export function currentTrustedRoot(): TrustedRoot {
  return activeRoot;
}

/** Bumped every time a fetched root is installed. */
export function currentRootGeneration(): number {
  return rootGeneration;
}

/** Reset all refresh state; tests call this instead of relying on module order. */
export function resetTrustedRootState(initialRoot?: TrustedRoot): void {
  activeRoot = initialRoot ?? embeddedTrustedRoot();
  rootGeneration = 0;
  lastAttemptMs = undefined;
  inFlight = undefined;
}

async function fetchAndValidateTrustedRoot(
  options: TrustedRootRefreshOptions
): Promise<TrustedRoot> {
  const tufOptions = options.tufOptions ?? {};
  const boundedFetch = createBoundedTufFetch({
    fetchImpl: options.tufFetchImpl,
    deadlineMs: tufOptions.timeoutMs
  });
  const provider = new TrustedRootProvider({
    metadataUrl: tufOptions.metadataUrl ?? DEFAULT_METADATA_URL,
    targetBaseUrl: tufOptions.targetBaseUrl ?? DEFAULT_TARGET_BASE_URL,
    namespace: tufOptions.namespace ?? TUF_CACHE_NAMESPACE,
    initialRoot: tufOptions.initialRoot,
    fetch: boundedFetch as typeof globalThis.fetch
  });
  const fetched = await provider.getTrustedRoot();
  // The root only becomes active once it can build a verifier; a root that
  // cannot is treated as a failed attempt and the previous root stays.
  await ensureEd25519Fallback();
  const verifier = new ManagedKeyVerifier(STRICT_MANAGED_KEY_PROFILE);
  await verifier.loadTrustedRoot(fetched);
  return fetched;
}

/**
 * Attempt one refresh, shared by every concurrent caller. Resolves to
 * "refreshed" when a fetched root was installed, "skipped" when the cooldown
 * suppressed the attempt, and "failed" otherwise. Never rejects.
 */
export async function requestTrustedRootRefresh(
  options: TrustedRootRefreshOptions = {}
): Promise<RefreshOutcome> {
  if (inFlight) {
    return inFlight;
  }
  const now = (options.now ?? defaultNow)();
  const coolingDown = lastAttemptMs !== undefined && now - lastAttemptMs < ROOT_REFRESH_COOLDOWN_MS;
  if (coolingDown) {
    return "skipped";
  }
  lastAttemptMs = now;
  const pending = (async (): Promise<RefreshOutcome> => {
    try {
      const fetched = await fetchAndValidateTrustedRoot(options);
      activeRoot = fetched;
      rootGeneration += 1;
      return "refreshed";
    } catch {
      return "failed";
    } finally {
      inFlight = undefined;
    }
  })();
  inFlight = pending;
  return pending;
}

/** How a refreshable verification failure should proceed. */
export type RefreshDecision = "retry" | RefreshOutcome;

/**
 * What a refreshable verification failure should do next. If the root
 * advanced while the verification ran, retrying against it costs no request;
 * otherwise a single refresh is attempted, shared with concurrent failures.
 * The release-evidence observer makes this call when a verification fails.
 */
export async function decideRefreshAfterFailure(
  options: TrustedRootRefreshOptions,
  generationAtStart: number
): Promise<RefreshDecision> {
  const advanced = currentRootGeneration() !== generationAtStart;
  if (advanced) {
    return "retry";
  }
  return requestTrustedRootRefresh(options);
}
