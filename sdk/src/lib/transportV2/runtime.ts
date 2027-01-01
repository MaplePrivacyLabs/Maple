import { isAccountCredentialMismatchError } from "../credentialIdentity";
import { serializePcrConfig, snapshotPcrConfig, type PcrConfig } from "../pcr";
import { TransportV2AuthorityChangedError } from "./auth";
import {
  TransportV2Client,
  canonicalizeTransportV2ApiUrl,
  type TransportV2ClientOptions
} from "./client";
import {
  MAX_REQUEST_BODY_BYTES,
  TransportV2ProtocolError,
  encodeCanonicalBase64,
  encodeRequestEnvelope,
  utf8,
  type TransportV2Request
} from "./protocol";
import {
  SERIALIZED_SESSION_VERSION,
  TransportV2RemoteError,
  TransportV2UntrustedRecoveryHint,
  type SerializedTransportV2Session,
  type TransportV2RecoveryCode,
  type TransportV2LogicalResponse
} from "./session";

const OAUTH_CONTINUATION_PREFIX = "opensecret:transport-v2:oauth-session:v1:";
const PASSKEY_STEP_UP_START_TARGET = "/protected/passkeys/step-up/start";
// OpenSecret keeps each passkey challenge in enclave memory bound to the
// transport session that started it, so the finish step only works on that
// same session and the start step needs one that will outlive the ceremony.
const PASSKEY_START_TARGETS = new Set([
  "/login/v2",
  "/protected/passkeys/register/start",
  PASSKEY_STEP_UP_START_TARGET
]);
const PASSKEY_FINISH_TARGETS = new Set([
  "/login/v2/passkey/finish",
  "/protected/passkeys/register/finish",
  "/protected/passkeys/step-up/finish"
]);
const PASSKEY_DELETE_TARGET_PATTERN = /^\/protected\/passkeys\/[^/]+$/u;
const ERROR_CONTRACT_HEADER = "x-opensecret-error-contract";
const ERROR_CODE_HEADER = "x-opensecret-error-code";
const ACCESS_TOKEN_EXPIRED = "access_token_expired";
const PASSKEY_STEP_UP_POST_SPEND_TARGETS = new Set([
  "/protected/passkeys/register/start",
  "/protected/change_password",
  "/protected/recovery-code/enroll",
  "/protected/recovery-code/rotate"
]);

/**
 * Logical target (path without any query string) starts a passkey ceremony.
 */
export function isPasskeyStartTarget(target: string): boolean {
  return PASSKEY_START_TARGETS.has(target.split("?", 1)[0]);
}

/**
 * Logical target (path without any query string) carries a passkey ceremony
 * finish. The challenge lives in the enclave memory of the session that
 * issued it, so a finish call can never succeed on a session that was
 * established after the ceremony started.
 */
export function isPasskeyFinishTarget(target: string): boolean {
  return PASSKEY_FINISH_TARGETS.has(target.split("?", 1)[0]);
}

function isPasskeyDeleteTarget(method: string, path: string): boolean {
  return method === "DELETE" && PASSKEY_DELETE_TARGET_PATTERN.test(path);
}

/**
 * Logical method and target (without any query string) can spend a single-use
 * passkey step-up grant.
 */
export function isPasskeyStepUpSpendTarget(method: string, target: string): boolean {
  const upperMethod = method.toUpperCase();
  const path = target.split("?", 1)[0];
  if (upperMethod === "POST") {
    return PASSKEY_STEP_UP_POST_SPEND_TARGETS.has(path);
  }
  if (upperMethod === "DELETE") {
    return path === "/protected/recovery-code" || isPasskeyDeleteTarget(upperMethod, path);
  }
  return false;
}

// The enclave challenge lives five minutes; one extra minute covers a slow
// authenticator prompt and clock drift between the SDK and the enclave.
export const PASSKEY_START_MIN_SESSION_REMAINING_MS = 6 * 60_000;
// A non-registration step-up holds a 5-minute challenge followed by a 2-minute
// grant on one transport, plus one minute of margin for prompt lag and skew.
export const PASSKEY_STEP_UP_MIN_SESSION_REMAINING_MS = 8 * 60_000;
// Adding a second passkey chains two prompts on one transport: a 5-minute
// step-up challenge, a 2-minute step-up grant, and a 5-minute registration
// challenge, plus one minute of margin per prompt.
export const PASSKEY_STEP_UP_REGISTER_MIN_SESSION_REMAINING_MS = 14 * 60_000;

function defaultMinSessionRemainingMs(path: string): number {
  if (path === PASSKEY_STEP_UP_START_TARGET) {
    return PASSKEY_STEP_UP_MIN_SESSION_REMAINING_MS;
  }
  if (PASSKEY_START_TARGETS.has(path)) {
    return PASSKEY_START_MIN_SESSION_REMAINING_MS;
  }
  return 0;
}

function isAccessTokenExpiredLogicalResponse(logical: TransportV2LogicalResponse): boolean {
  if (logical.status !== 401) return false;
  let contract = "";
  let code = "";
  for (const header of logical.headers) {
    const name = header.name.toLowerCase();
    if (name === ERROR_CONTRACT_HEADER) contract = header.value;
    else if (name === ERROR_CODE_HEADER) code = header.value;
  }
  return contract === "1" && code === ACCESS_TOKEN_EXPIRED;
}
const MAX_TRACKED_PASSKEY_CEREMONIES = 64;
const NON_REPLAYABLE_AUTH_TARGETS = new Set([
  "/auth/github/callback",
  "/auth/google/callback",
  "/auth/apple/callback",
  "/auth/native-handoff/redeem",
  ...PASSKEY_FINISH_TARGETS
]);

/** The transport session that held a passkey challenge is gone; the ceremony must start over. */
export class TransportV2PasskeyRestartRequired extends TransportV2UntrustedRecoveryHint {
  constructor(code: TransportV2RecoveryCode) {
    super(code);
    this.message =
      "The secure session ended during passkey verification. Start again from the password step.";
    this.name = "TransportV2PasskeyRestartRequired";
  }
}

export type TransportV2OAuthProvider = "github" | "google" | "apple";

export interface TransportV2SessionInfo {
  protocolVersion: 2;
  sessionId: string;
  expiresAtUnixSeconds: number;
}

export interface TransportV2PublicAttestation {
  sessionKey: null;
  sessionId: string;
}

export interface TransportV2StepUpAuthOwner {
  apiOrigin: string;
  principalId: string | null;
  authorityEpoch: number;
}

export interface TransportV2StepUpGrantRecord {
  stepUpToken: string;
  expiresInSeconds: number;
  apiOrigin: string;
  principalId: string;
  authorityEpoch: number;
}

export interface TransportV2RuntimeRequest {
  apiUrl: string;
  pcrConfig?: PcrConfig;
  request: TransportV2Request;
  signal?: AbortSignal | null;
  /** Synchronous authority fence run after encryption and immediately before fetch. */
  beforeSend?: () => void;
  /** Caller-owned replay budget, checked after repairing a recoverable session. */
  canReplay?: () => boolean;
  /** Minimum remaining transport lifetime required before sending; overrides target defaults. */
  minSessionRemainingMs?: number;
  /** Challenge ID for a passkey finish request, verified against the starting transport. */
  passkeyChallengeId?: string;
  /** Single-use step-up grant token, pinned to its issuing transport and auth owner. */
  passkeyStepUpToken?: string;
  /** Current auth owner snapshot used to verify a pinned step-up grant. */
  passkeyStepUpAuthOwner?: TransportV2StepUpAuthOwner;
  oauthCallback?: {
    provider: TransportV2OAuthProvider;
    state: string;
  };
}

export interface TransportV2RuntimeResponse {
  response: Response;
  rememberOAuthContinuation(provider: TransportV2OAuthProvider, state: string): void;
  /** Bind a started passkey challenge to the transport session that received it. */
  rememberPasskeyCeremony?: (challengeId: string) => void;
  /** Bind a step-up grant to the transport session and auth owner that received it. */
  rememberPasskeyStepUpGrant?: (grant: TransportV2StepUpGrantRecord) => void;
}

export interface TransportV2RuntimeDependencies {
  establish(options: TransportV2ClientOptions): Promise<TransportV2Client>;
  restore(
    options: Pick<TransportV2ClientOptions, "apiUrl" | "fetch">,
    state: SerializedTransportV2Session
  ): TransportV2Client;
  fetch?: typeof globalThis.fetch;
}

interface PendingEstablishment {
  generation: number;
  promise: Promise<TransportV2Client>;
}

interface TrackedStepUpGrant {
  scope: string;
  clientToken: symbol;
  apiOrigin: string;
  principalId: string;
  authorityEpoch: number;
  expiresAtMs: number;
}

function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException("The operation was aborted.", "AbortError");
}

function isAbortError(error: unknown, signal?: AbortSignal | null): boolean {
  if (signal?.aborted && error === signal.reason) return true;
  if (typeof error !== "object" || error === null) return false;
  return (error as { name?: unknown }).name === "AbortError";
}

/**
 * Only transport-level failures (dropped sessions, protocol/auth errors, or
 * ambiguous network drops) retire the shared Transport V2 client. Caller
 * cancellations and pre-send authority checks must leave an active ceremony
 * or step-up grant in the same tab untouched.
 */
function shouldRetireTransportSession(
  error: unknown,
  context: { signal?: AbortSignal | null; beforeSendThrew: boolean }
): boolean {
  if (context.beforeSendThrew) return false;
  if (isAbortError(error, context.signal)) return false;
  if (error instanceof TransportV2AuthorityChangedError) return false;
  if (isAccountCredentialMismatchError(error)) return false;
  if (error instanceof TransportV2RemoteError) return false;
  return true;
}

function waitForSharedEstablishment<T>(
  pending: Promise<T>,
  signal?: AbortSignal | null
): Promise<T> {
  if (!signal) return pending;
  if (signal.aborted) return Promise.reject(abortReason(signal));
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => {
      signal.removeEventListener("abort", onAbort);
      reject(abortReason(signal));
    };
    signal.addEventListener("abort", onAbort, { once: true });
    pending.then(resolve, reject).finally(() => signal.removeEventListener("abort", onAbort));
  });
}

/**
 * Resolve an application URL against the exact attested API base. The outer
 * request always goes to /v2/request; this relative target is authenticated
 * inside the record, including its query string.
 */
export function transportV2LogicalTarget(apiUrl: string, requestUrl: string): string {
  const canonicalApiUrl = canonicalizeTransportV2ApiUrl(apiUrl);
  const base = new URL(canonicalApiUrl);
  let requested: URL;
  try {
    requested = new URL(requestUrl, `${canonicalApiUrl}/`);
  } catch {
    throw new TransportV2ProtocolError("Transport v2 request URL is invalid.");
  }
  if (
    requested.origin !== base.origin ||
    requested.username ||
    requested.password ||
    requested.hash
  ) {
    throw new TransportV2ProtocolError(
      "Transport v2 request must remain inside its attested API origin."
    );
  }
  const basePath = base.pathname === "/" ? "" : base.pathname.replace(/\/+$/u, "");
  if (
    basePath &&
    requested.pathname !== basePath &&
    !requested.pathname.startsWith(`${basePath}/`)
  ) {
    throw new TransportV2ProtocolError(
      "Transport v2 request must remain inside its attested API base path."
    );
  }
  const pathname = requested.pathname.slice(basePath.length) || "/";
  return `${pathname}${requested.search}`;
}

// Bumped with SERIALIZED_SESSION_VERSION so continuations saved before
// `requireReleaseVerification` existed are rejected rather than restored.
const OAUTH_CONTINUATION_VERSION = 3;

interface OAuthContinuation {
  version: typeof OAUTH_CONTINUATION_VERSION;
  api_url: string;
  pcr_policy: string;
  provider: TransportV2OAuthProvider;
  state: string;
  session: SerializedTransportV2Session;
}

function sessionStorageOrUndefined(): Storage | undefined {
  try {
    return globalThis.sessionStorage;
  } catch {
    return undefined;
  }
}

function continuationStorageKey(apiUrl: string, provider: TransportV2OAuthProvider): string {
  const scope = encodeCanonicalBase64(utf8(`${apiUrl}\n${provider}`))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/u, "");
  return `${OAUTH_CONTINUATION_PREFIX}${scope}`;
}

function exactObject(value: unknown, expectedKeys: readonly string[]): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new TransportV2ProtocolError("Transport v2 OAuth continuation is invalid.");
  }
  const object = value as Record<string, unknown>;
  const actual = Object.keys(object).sort();
  const expected = [...expectedKeys].sort();
  if (actual.length !== expected.length || actual.some((key, index) => key !== expected[index])) {
    throw new TransportV2ProtocolError("Transport v2 OAuth continuation is invalid.");
  }
  return object;
}

function parseSerializedSession(value: unknown): SerializedTransportV2Session {
  const object = exactObject(value, [
    "version",
    "session_id",
    "routing_key",
    "request_key",
    "response_key",
    "expires_at_ms"
  ]);
  if (
    object.version !== SERIALIZED_SESSION_VERSION ||
    typeof object.session_id !== "string" ||
    typeof object.routing_key !== "string" ||
    typeof object.request_key !== "string" ||
    typeof object.response_key !== "string" ||
    typeof object.expires_at_ms !== "number"
  ) {
    throw new TransportV2ProtocolError("Transport v2 OAuth continuation session is invalid.");
  }
  return object as unknown as SerializedTransportV2Session;
}

function parseContinuation(raw: string): OAuthContinuation {
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    throw new TransportV2ProtocolError("Transport v2 OAuth continuation is invalid JSON.");
  }
  const object = exactObject(value, [
    "version",
    "api_url",
    "pcr_policy",
    "provider",
    "state",
    "session"
  ]);
  if (
    object.version !== OAUTH_CONTINUATION_VERSION ||
    typeof object.api_url !== "string" ||
    typeof object.pcr_policy !== "string" ||
    (object.provider !== "github" && object.provider !== "google" && object.provider !== "apple") ||
    typeof object.state !== "string" ||
    object.state.length === 0
  ) {
    throw new TransportV2ProtocolError("Transport v2 OAuth continuation is invalid.");
  }
  return {
    version: OAUTH_CONTINUATION_VERSION,
    api_url: object.api_url,
    pcr_policy: object.pcr_policy,
    provider: object.provider,
    state: object.state,
    session: parseSerializedSession(object.session)
  };
}

function headersFromLogical(response: TransportV2LogicalResponse): Headers {
  const headers = new Headers();
  for (const { name, value } of response.headers) headers.append(name, value);
  return headers;
}

async function requireEmptyBody(body: ReadableStream<Uint8Array>): Promise<void> {
  const bytes = new Uint8Array(await new Response(body).arrayBuffer());
  if (bytes.byteLength !== 0) {
    bytes.fill(0);
    throw new TransportV2ProtocolError("Transport v2 bodyless response contained a body.");
  }
}

async function toFetchResponse(logical: TransportV2LogicalResponse): Promise<Response> {
  const headers = headersFromLogical(logical);
  if (logical.status === 204 || logical.status === 205 || logical.status === 304) {
    await requireEmptyBody(logical.body);
    return new Response(null, { status: logical.status, headers });
  }
  return new Response(logical.body, { status: logical.status, headers });
}

function defaultDependencies(): TransportV2RuntimeDependencies {
  return {
    establish: (options) => TransportV2Client.establish(options),
    restore: (options, state) => TransportV2Client.restore(options, state)
  };
}

function snapshotRequest(request: TransportV2Request): TransportV2Request {
  if (request.body && request.body.byteLength > MAX_REQUEST_BODY_BYTES) {
    throw new TransportV2ProtocolError("Transport v2 request body is too large.");
  }
  // Reuse the envelope's metadata bounds before cloning, without allocating
  // a second body-sized buffer just for validation.
  encodeRequestEnvelope({ ...request, body: undefined }).fill(0);
  return {
    method: request.method,
    target: request.target,
    credential: request.credential ? { ...request.credential } : undefined,
    cacheNamespaceRoot: request.cacheNamespaceRoot
      ? new Uint8Array(request.cacheNamespaceRoot)
      : undefined,
    headers: request.headers?.map(({ name, value }) => ({ name, value })),
    body: request.body === undefined ? undefined : new Uint8Array(request.body)
  };
}

/**
 * Process-local owner of attested cryptographic sessions. Authentication is
 * deliberately not session state: each credential remains inside its own
 * whole-request AEAD envelope.
 */
export class TransportV2Runtime {
  #clients = new Map<string, TransportV2Client>();
  #establishing = new Map<string, PendingEstablishment>();
  #generations = new Map<string, number>();
  #active = new WeakMap<TransportV2Client, number>();
  #retired = new WeakSet<TransportV2Client>();
  #clientTokens = new WeakMap<TransportV2Client, symbol>();
  #passkeyCeremonies = new Map<string, symbol>();
  #passkeyStepUpGrants = new Map<string, TrackedStepUpGrant>();
  #dependencies: TransportV2RuntimeDependencies;

  constructor(dependencies: TransportV2RuntimeDependencies = defaultDependencies()) {
    this.#dependencies = dependencies;
  }

  #retain(client: TransportV2Client): void {
    this.#active.set(client, (this.#active.get(client) ?? 0) + 1);
  }

  #release(client: TransportV2Client): void {
    const remaining = (this.#active.get(client) ?? 1) - 1;
    if (remaining > 0) {
      this.#active.set(client, remaining);
      return;
    }
    this.#active.delete(client);
    if (this.#retired.has(client)) client.dispose();
  }

  #bumpGeneration(scope: string): void {
    const generation = this.#generation(scope);
    if (generation >= Number.MAX_SAFE_INTEGER) {
      throw new TransportV2ProtocolError("Transport v2 session generation is exhausted.");
    }
    this.#generations.set(scope, generation + 1);
  }

  #retire(scope: string, client: TransportV2Client): void {
    if (this.#clients.get(scope) === client) {
      this.#clients.delete(scope);
      // Advance the generation so a delayed waiter from this client's shared
      // establishment never treats the retired client as current.
      this.#bumpGeneration(scope);
    }
    if (this.#retired.has(client)) return;
    this.#retired.add(client);
    if ((this.#active.get(client) ?? 0) === 0) client.dispose();
  }

  #generation(scope: string): number {
    return this.#generations.get(scope) ?? 0;
  }

  #usableClient(
    identity: { scope: string },
    minRemainingMs: number
  ): TransportV2Client | undefined {
    const current = this.#clients.get(identity.scope);
    if (!current) return undefined;
    if (current.isUsable(Date.now() + minRemainingMs)) return current;
    this.#retire(identity.scope, current);
    return undefined;
  }

  #clientToken(client: TransportV2Client): symbol {
    let token = this.#clientTokens.get(client);
    if (!token) {
      token = Symbol("transport-v2-session");
      this.#clientTokens.set(client, token);
    }
    return token;
  }

  #ceremonyKey(scope: string, challengeId: string): string {
    return `${scope}\n${challengeId}`;
  }

  #rememberPasskeyCeremony(client: TransportV2Client, scope: string, challengeId: string): void {
    if (!challengeId) return;
    const key = this.#ceremonyKey(scope, challengeId);
    this.#passkeyCeremonies.delete(key);
    this.#passkeyCeremonies.set(key, this.#clientToken(client));
    while (this.#passkeyCeremonies.size > MAX_TRACKED_PASSKEY_CEREMONIES) {
      const oldest = this.#passkeyCeremonies.keys().next().value;
      if (oldest === undefined) break;
      this.#passkeyCeremonies.delete(oldest);
    }
  }

  #requirePasskeyCeremonyClient(
    identity: { scope: string },
    challengeId?: string
  ): TransportV2Client {
    const current = this.#usableClient(identity, 0);
    if (!current) {
      if (challengeId !== undefined) {
        this.#passkeyCeremonies.delete(this.#ceremonyKey(identity.scope, challengeId));
      }
      throw new TransportV2PasskeyRestartRequired("session_not_found");
    }
    if (challengeId !== undefined) {
      const key = this.#ceremonyKey(identity.scope, challengeId);
      const expectedToken = this.#passkeyCeremonies.get(key);
      const matchesStartingSession =
        expectedToken !== undefined && this.#clientToken(current) === expectedToken;
      if (!matchesStartingSession) {
        this.#passkeyCeremonies.delete(key);
        throw new TransportV2PasskeyRestartRequired("session_not_found");
      }
    }
    return current;
  }

  /**
   * Verifies that the transport session holding a passkey ceremony is still
   * the active usable session for this scope, without refreshing or opening a
   * new transport. Callers run this before any token refresh on finish paths.
   */
  assertPasskeyFinishSession(
    apiUrl: string,
    pcrConfig: PcrConfig | undefined,
    challengeId?: string
  ): void {
    const identity = this.#identity(apiUrl, pcrConfig);
    this.#requirePasskeyCeremonyClient(identity, challengeId);
  }

  #rememberPasskeyStepUpGrant(
    client: TransportV2Client,
    scope: string,
    grant: TransportV2StepUpGrantRecord
  ): void {
    if (!grant.stepUpToken) return;
    // A missing or non-positive expiry makes the grant unusable immediately;
    // the server always sends expires_in_seconds for a real grant.
    const ttlMs =
      Number.isFinite(grant.expiresInSeconds) && grant.expiresInSeconds > 0
        ? grant.expiresInSeconds * 1000
        : 0;
    this.#passkeyStepUpGrants.delete(grant.stepUpToken);
    this.#passkeyStepUpGrants.set(grant.stepUpToken, {
      scope,
      clientToken: this.#clientToken(client),
      apiOrigin: grant.apiOrigin,
      principalId: grant.principalId,
      authorityEpoch: grant.authorityEpoch,
      expiresAtMs: Date.now() + ttlMs
    });
    while (this.#passkeyStepUpGrants.size > MAX_TRACKED_PASSKEY_CEREMONIES) {
      const oldest = this.#passkeyStepUpGrants.keys().next().value;
      if (oldest === undefined) break;
      this.#passkeyStepUpGrants.delete(oldest);
    }
  }

  #requirePasskeyStepUpClient(
    identity: { scope: string },
    stepUpToken?: string,
    authOwner?: TransportV2StepUpAuthOwner
  ): TransportV2Client {
    if (stepUpToken !== undefined) {
      const grant = this.#passkeyStepUpGrants.get(stepUpToken);
      if (!grant) {
        throw new TransportV2PasskeyRestartRequired("session_not_found");
      }
      if (authOwner !== undefined) {
        const sameOwner =
          authOwner.principalId !== null &&
          authOwner.apiOrigin === grant.apiOrigin &&
          authOwner.principalId === grant.principalId &&
          authOwner.authorityEpoch === grant.authorityEpoch;
        if (!sameOwner) {
          throw new TransportV2AuthorityChangedError();
        }
      }
      if (grant.scope !== identity.scope) {
        throw new TransportV2AuthorityChangedError();
      }
      if (Date.now() >= grant.expiresAtMs) {
        this.#passkeyStepUpGrants.delete(stepUpToken);
        throw new TransportV2PasskeyRestartRequired("session_not_found");
      }
      const current = this.#usableClient(identity, 0);
      const matchesIssuingClient =
        current !== undefined && this.#clientToken(current) === grant.clientToken;
      if (!matchesIssuingClient) {
        this.#passkeyStepUpGrants.delete(stepUpToken);
        throw new TransportV2PasskeyRestartRequired("session_not_found");
      }
      return current;
    }

    const current = this.#usableClient(identity, 0);
    if (!current) {
      throw new TransportV2PasskeyRestartRequired("session_not_found");
    }
    return current;
  }

  /**
   * Verifies that a single-use step-up grant is unexpired and still belongs to
   * the current auth owner and active transport session before any token
   * refresh or spend request runs.
   */
  assertPasskeyStepUpSession(
    apiUrl: string,
    pcrConfig: PcrConfig | undefined,
    stepUpToken: string,
    authOwner?: TransportV2StepUpAuthOwner
  ): void {
    const identity = this.#identity(apiUrl, pcrConfig);
    this.#requirePasskeyStepUpClient(identity, stepUpToken, authOwner);
  }

  #invalidateScope(scope: string): void {
    this.#bumpGeneration(scope);
    const client = this.#clients.get(scope);
    if (client) {
      this.#clients.delete(scope);
      this.#retire(scope, client);
    }
  }

  #identity(apiUrl: string, pcrConfig?: PcrConfig) {
    const canonicalApiUrl = canonicalizeTransportV2ApiUrl(apiUrl);
    const policy = snapshotPcrConfig(pcrConfig);
    const serializedPolicy = serializePcrConfig(policy);
    return {
      apiUrl: canonicalApiUrl,
      policy,
      serializedPolicy,
      scope: `${canonicalApiUrl}\n${serializedPolicy}`
    };
  }

  async #clientFor(
    apiUrl: string,
    pcrConfig?: PcrConfig,
    signal?: AbortSignal | null,
    minRemainingMs = 0
  ): Promise<TransportV2Client> {
    signal?.throwIfAborted();
    const identity = this.#identity(apiUrl, pcrConfig);
    const current = this.#clients.get(identity.scope);
    const usableUntil = Date.now() + minRemainingMs;
    if (current?.isUsable(usableUntil)) return current;
    if (current) this.#retire(identity.scope, current);

    const generation = this.#generation(identity.scope);
    let pending = this.#establishing.get(identity.scope);
    if (!pending || pending.generation !== generation) {
      let created!: PendingEstablishment;
      const promise = this.#dependencies
        .establish({
          apiUrl: identity.apiUrl,
          pcrConfig: identity.policy,
          fetch: this.#dependencies.fetch
        })
        .then(
          (client) => {
            if (this.#generation(identity.scope) === generation) {
              this.#clients.set(identity.scope, client);
            } else {
              this.#retire(identity.scope, client);
            }
            if (this.#establishing.get(identity.scope) === created) {
              this.#establishing.delete(identity.scope);
            }
            return client;
          },
          (error: unknown) => {
            if (this.#establishing.get(identity.scope) === created) {
              this.#establishing.delete(identity.scope);
            }
            throw error;
          }
        );
      created = { generation, promise };
      pending = created;
      this.#establishing.set(identity.scope, created);
      // The shared operation outlives individual aborting waiters. Its error
      // is still observed here when every waiter has detached.
      void created.promise.catch(() => {});
    }
    const client = await waitForSharedEstablishment(pending.promise, signal);
    const superseded =
      this.#generation(identity.scope) !== pending.generation ||
      this.#retired.has(client) ||
      this.#clients.get(identity.scope) !== client;
    if (superseded) {
      this.#retire(identity.scope, client);
      return this.#clientFor(identity.apiUrl, identity.policy, signal, minRemainingMs);
    }
    return client;
  }

  #rememberOAuth(
    client: TransportV2Client,
    apiUrl: string,
    serializedPolicy: string,
    provider: TransportV2OAuthProvider,
    state: string
  ): void {
    if (!state) throw new TransportV2ProtocolError("Transport v2 OAuth state is missing.");
    const storage = sessionStorageOrUndefined();
    if (!storage) {
      throw new TransportV2ProtocolError("Transport v2 OAuth requires same-tab session storage.");
    }
    const continuation: OAuthContinuation = {
      version: OAUTH_CONTINUATION_VERSION,
      api_url: apiUrl,
      pcr_policy: serializedPolicy,
      provider,
      state,
      session: client.serializeSession()
    };
    try {
      storage.setItem(continuationStorageKey(apiUrl, provider), JSON.stringify(continuation));
    } catch {
      throw new TransportV2ProtocolError(
        "Transport v2 OAuth could not preserve its attested continuation."
      );
    }
  }

  #takeOAuth(
    apiUrl: string,
    serializedPolicy: string,
    provider: TransportV2OAuthProvider,
    state: string
  ): TransportV2Client {
    const storage = sessionStorageOrUndefined();
    if (!storage) {
      throw new TransportV2ProtocolError("Transport v2 OAuth requires same-tab session storage.");
    }
    const key = continuationStorageKey(apiUrl, provider);
    const raw = storage.getItem(key);
    storage.removeItem(key);
    if (!raw) {
      throw new TransportV2ProtocolError("Transport v2 OAuth continuation is missing.");
    }
    const continuation = parseContinuation(raw);
    if (
      continuation.api_url !== apiUrl ||
      continuation.pcr_policy !== serializedPolicy ||
      continuation.provider !== provider ||
      continuation.state !== state
    ) {
      throw new TransportV2ProtocolError("Transport v2 OAuth continuation does not match.");
    }
    return this.#dependencies.restore(
      { apiUrl, fetch: this.#dependencies.fetch },
      continuation.session
    );
  }

  async request(input: TransportV2RuntimeRequest): Promise<TransportV2RuntimeResponse> {
    const identity = this.#identity(input.apiUrl, input.pcrConfig);
    // Freeze every logical value and authority callback before establishment
    // or a compatibility repair can await. Only transport keys and IDs change.
    const request = snapshotRequest(input.request);
    const { signal, beforeSend, canReplay } = input;
    const oauthCallback = input.oauthCallback ? { ...input.oauthCallback } : undefined;
    const method = request.method.toUpperCase();
    const path = request.target.split("?", 1)[0];
    const passkeyFinish = PASSKEY_FINISH_TARGETS.has(path);
    const passkeyStepUpToken = input.passkeyStepUpToken;
    const passkeyStepUpAuthOwner = input.passkeyStepUpAuthOwner
      ? { ...input.passkeyStepUpAuthOwner }
      : undefined;
    const passkeyStepUpSpend =
      passkeyStepUpToken !== undefined || isPasskeyDeleteTarget(method, path);
    const sessionBound =
      oauthCallback !== undefined || NON_REPLAYABLE_AUTH_TARGETS.has(path) || passkeyStepUpSpend;
    const minRemainingMs = input.minSessionRemainingMs ?? defaultMinSessionRemainingMs(path);
    const passkeyChallengeId = input.passkeyChallengeId;
    // Only a pooled client may be re-acquired after retirement; ceremony, grant,
    // and OAuth clients are pinned to the session that issued them.
    const canReacquireClient = !oauthCallback && !passkeyFinish && !passkeyStepUpSpend;
    try {
      signal?.throwIfAborted();
      let client: TransportV2Client;
      if (oauthCallback) {
        client = this.#takeOAuth(
          identity.apiUrl,
          identity.serializedPolicy,
          oauthCallback.provider,
          oauthCallback.state
        );
        this.#invalidateScope(identity.scope);
        this.#clients.set(identity.scope, client);
      } else if (passkeyFinish) {
        // The ceremony's challenge lives in enclave memory on the session that
        // issued it; a missing or replacement session can never satisfy it.
        client = this.#requirePasskeyCeremonyClient(identity, passkeyChallengeId);
      } else if (passkeyStepUpSpend) {
        // A step-up grant is pinned to the issuing transport and auth owner;
        // losing or rotating the transport requires restarting step-up.
        client = this.#requirePasskeyStepUpClient(
          identity,
          passkeyStepUpToken,
          passkeyStepUpAuthOwner
        );
      } else {
        client = await this.#clientFor(identity.apiUrl, identity.policy, signal, minRemainingMs);
      }

      let logical: TransportV2LogicalResponse;
      for (let attempt = 0; ; attempt += 1) {
        if (canReacquireClient && this.#retired.has(client)) {
          client = await this.#clientFor(identity.apiUrl, identity.policy, signal, minRemainingMs);
        }
        let recoveryError: TransportV2UntrustedRecoveryHint;
        let beforeSendThrew = false;
        const guardedBeforeSend = beforeSend
          ? () => {
              try {
                beforeSend();
              } catch (error) {
                beforeSendThrew = true;
                throw error;
              }
            }
          : undefined;
        this.#retain(client);
        try {
          logical = await client.request(request, signal, guardedBeforeSend);
          // A response settles the ceremony: the enclave consumes the one-time
          // challenge, so the binding is released. A 401 on the anonymous login
          // finish means the challenge is spent as well, so that path requires
          // a fresh sign-in start; authenticated finishes keep the binding on
          // 401 so a repaired session may retry.
          const mayRetryAfter401 = logical.status === 401 && path !== "/login/v2/passkey/finish";
          if (passkeyFinish && passkeyChallengeId !== undefined && !mayRetryAfter401) {
            this.#passkeyCeremonies.delete(this.#ceremonyKey(identity.scope, passkeyChallengeId));
          }
          if (passkeyStepUpToken !== undefined && !isAccessTokenExpiredLogicalResponse(logical)) {
            this.#passkeyStepUpGrants.delete(passkeyStepUpToken);
          }
          break;
        } catch (error) {
          const retireClient = shouldRetireTransportSession(error, { signal, beforeSendThrew });
          if (retireClient) {
            this.#retire(identity.scope, client);
          }
          if (passkeyFinish && error instanceof TransportV2UntrustedRecoveryHint) {
            if (passkeyChallengeId !== undefined) {
              this.#passkeyCeremonies.delete(this.#ceremonyKey(identity.scope, passkeyChallengeId));
            }
            throw new TransportV2PasskeyRestartRequired(error.code);
          }
          if (passkeyStepUpSpend && error instanceof TransportV2UntrustedRecoveryHint) {
            if (passkeyStepUpToken !== undefined) {
              this.#passkeyStepUpGrants.delete(passkeyStepUpToken);
            }
            throw new TransportV2PasskeyRestartRequired(error.code);
          }
          if (passkeyStepUpSpend && retireClient && passkeyStepUpToken !== undefined) {
            this.#passkeyStepUpGrants.delete(passkeyStepUpToken);
          }
          if (
            attempt !== 0 ||
            sessionBound ||
            !(error instanceof TransportV2UntrustedRecoveryHint)
          ) {
            throw error;
          }
          recoveryError = error;
          // One V1-compatible repair is allowed for an exact outer hint. The
          // hint is untrusted: this trades duplicate-execution risk for recovery.
          // Network, response authentication, and stream failures never enter it.
        } finally {
          this.#release(client);
        }
        signal?.throwIfAborted();
        client = await this.#clientFor(identity.apiUrl, identity.policy, signal);
        // Keep the repaired session for future calls, but do not let a nested
        // session replay exceed the caller's logical inference send ceiling.
        if (canReplay && !canReplay()) throw recoveryError;
      }
      const response = await toFetchResponse(logical);
      return {
        response,
        rememberOAuthContinuation: (provider, state) =>
          this.#rememberOAuth(client, identity.apiUrl, identity.serializedPolicy, provider, state),
        rememberPasskeyCeremony: (challengeId) =>
          this.#rememberPasskeyCeremony(client, identity.scope, challengeId),
        rememberPasskeyStepUpGrant: (grant) =>
          this.#rememberPasskeyStepUpGrant(client, identity.scope, grant)
      };
    } finally {
      request.body?.fill(0);
      request.cacheNamespaceRoot?.fill(0);
    }
  }

  async sessionInfo(apiUrl: string, pcrConfig?: PcrConfig): Promise<TransportV2SessionInfo> {
    const client = await this.#clientFor(apiUrl, pcrConfig);
    return {
      protocolVersion: 2,
      sessionId: client.sessionId,
      expiresAtUnixSeconds: Math.floor(client.expiresAtMs / 1000)
    };
  }

  clearScope(apiUrl: string, pcrConfig?: PcrConfig): void {
    const identity = this.#identity(apiUrl, pcrConfig);
    this.#invalidateScope(identity.scope);
  }

  clear(apiUrl?: string): void {
    if (apiUrl === undefined) {
      const scopes = new Set([...this.#clients.keys(), ...this.#establishing.keys()]);
      for (const scope of scopes) this.#invalidateScope(scope);
      return;
    }
    const canonical = canonicalizeTransportV2ApiUrl(apiUrl);
    const scopes = new Set([...this.#clients.keys(), ...this.#establishing.keys()]);
    for (const scope of scopes) {
      if (scope.startsWith(`${canonical}\n`)) {
        this.#invalidateScope(scope);
      }
    }
  }
}

/** @internal Preserves the provider's legacy public shape without exporting V2 traffic keys. */
export async function getTransportV2PublicAttestation(
  runtime: Pick<TransportV2Runtime, "clearScope" | "sessionInfo">,
  apiUrl: string,
  pcrConfig: PcrConfig,
  forceRefresh?: boolean,
  explicitApiUrl?: string,
  explicitPcrConfig?: PcrConfig
): Promise<TransportV2PublicAttestation> {
  const targetApiUrl = explicitApiUrl ?? apiUrl;
  const targetPcrConfig = snapshotPcrConfig(explicitPcrConfig ?? pcrConfig);
  if (forceRefresh) runtime.clearScope(targetApiUrl, targetPcrConfig);
  const session = await runtime.sessionInfo(targetApiUrl, targetPcrConfig);
  return { sessionKey: null, sessionId: session.sessionId };
}

export const transportV2Runtime = new TransportV2Runtime();
