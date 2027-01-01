import {
  assertExpectedAccountPrincipal,
  guardAccountResponse,
  isAccountCredentialMismatchError
} from "./credentialIdentity";
import { getApiClientApp, getApiPcrConfig, getApiUrl } from "./api";
import { snapshotClientApp, withClientAppHeader, type ClientApp } from "./clientApp";
import { getPlatformApiUrl, getPlatformPcrConfig } from "./platformApi";
import { snapshotPcrConfig, type PcrConfig } from "./pcr";
import {
  TransportV2AuthorityChangedError,
  canonicalizeTransportV2ApiOrigin,
  currentAuthorityEpoch,
  getOrCreateTransportV2CacheRoot,
  isAutoClearedPredecessor,
  readTransportV2Credentials,
  type TransportV2AuthSnapshot
} from "./transportV2/auth";
import {
  transportV2AuthRuntime,
  type TransportV2AuthRuntime,
  type TransportV2Authority
} from "./transportV2/authRuntime";
import { utf8, type TransportV2Credential, type TransportV2Header } from "./transportV2/protocol";
import {
  PASSKEY_STEP_UP_MIN_SESSION_REMAINING_MS,
  PASSKEY_STEP_UP_REGISTER_MIN_SESSION_REMAINING_MS,
  TransportV2PasskeyRestartRequired,
  isPasskeyFinishTarget,
  isPasskeyStartTarget,
  isPasskeyStepUpSpendTarget,
  transportV2LogicalTarget,
  transportV2Runtime,
  type TransportV2OAuthProvider,
  type TransportV2Runtime,
  type TransportV2StepUpAuthOwner
} from "./transportV2/runtime";

interface ApiResponse<T> {
  status: number;
  hasData: boolean;
  data?: T;
  error?: string;
  headers?: Headers;
}

/** @internal Exported for deterministic transport tests, not from the package entry point. */
export interface EncryptedApiDependencies {
  runtime: TransportV2Runtime;
  auth: TransportV2AuthRuntime;
  readCredentials: typeof readTransportV2Credentials;
  getApiPcrConfig: typeof getApiPcrConfig;
  getApiUrl: typeof getApiUrl;
  getApiClientApp?: typeof getApiClientApp;
  getPlatformApiUrl: typeof getPlatformApiUrl;
  getPlatformPcrConfig: typeof getPlatformPcrConfig;
}

const defaultDependencies: EncryptedApiDependencies = {
  runtime: transportV2Runtime,
  auth: transportV2AuthRuntime,
  readCredentials: readTransportV2Credentials,
  getApiPcrConfig: () => getApiPcrConfig(),
  getApiUrl: () => getApiUrl(),
  getApiClientApp: () => getApiClientApp(),
  getPlatformApiUrl: () => getPlatformApiUrl(),
  getPlatformPcrConfig: () => getPlatformPcrConfig()
};

function isPlatformUrl(url: string): boolean {
  return new URL(url).pathname.includes("/platform/");
}

function endpoint(url: string, dependencies: EncryptedApiDependencies): ApiEndpointSnapshot {
  const kind = isPlatformUrl(url) ? "platform" : "user";
  const apiUrl = kind === "platform" ? dependencies.getPlatformApiUrl() : dependencies.getApiUrl();
  return endpointFor(
    url,
    apiUrl,
    kind === "platform" ? dependencies.getPlatformPcrConfig() : dependencies.getApiPcrConfig(),
    kind,
    dependencies.getApiClientApp?.()
  );
}

interface ApiEndpointSnapshot {
  apiUrl: string;
  pcrConfig: PcrConfig;
  kind: "user" | "platform";
  target: string;
  clientApp?: ClientApp;
}

function endpointFor(
  url: string,
  apiUrl: string,
  pcrConfig: PcrConfig | undefined,
  kind: "user" | "platform",
  clientApp?: ClientApp
): ApiEndpointSnapshot {
  if ((kind === "platform") !== isPlatformUrl(url)) {
    throw new Error("Transport v2 authenticated request authority kind does not match its route.");
  }
  return {
    apiUrl,
    pcrConfig: snapshotPcrConfig(pcrConfig),
    kind,
    target: transportV2LogicalTarget(apiUrl, url),
    clientApp: kind === "user" ? snapshotClientApp(clientApp) : undefined
  };
}

function anonymousPath(kind: "user" | "platform", target: string): boolean {
  const path = target.split("?", 1)[0];
  if (kind === "platform") {
    return (
      path === "/platform/login" ||
      path === "/platform/register" ||
      path.startsWith("/platform/password-reset/") ||
      path === "/platform/logout"
    );
  }
  return (
    path === "/login" ||
    path === "/login/v2" ||
    path === "/login/v2/passkey/finish" ||
    path === "/register" ||
    path.startsWith("/password-reset/") ||
    path === "/auth/github" ||
    path === "/auth/github/callback" ||
    path === "/auth/google" ||
    path === "/auth/google/callback" ||
    path === "/auth/apple" ||
    path === "/auth/apple/callback" ||
    path === "/auth/apple/native" ||
    path === "/logout"
  );
}

function oauthProvider(target: string): TransportV2OAuthProvider | undefined {
  const match = target.split("?", 1)[0].match(/^\/auth\/(github|google|apple)(?:\/callback)?$/u);
  return match?.[1] as TransportV2OAuthProvider | undefined;
}

function oauthCallback(
  target: string,
  data: unknown
): { provider: TransportV2OAuthProvider; state: string } | undefined {
  if (!target.split("?", 1)[0].endsWith("/callback")) return undefined;
  const provider = oauthProvider(target);
  if (!provider || typeof data !== "object" || data === null || Array.isArray(data)) {
    throw new Error("OAuth callback requires its initiating Transport V2 state.");
  }
  const state = (data as Record<string, unknown>).state;
  if (typeof state !== "string" || state.length === 0) {
    throw new Error("OAuth callback requires its initiating Transport V2 state.");
  }
  return { provider, state };
}

function passkeyMinSessionRemainingMs(
  method: string,
  target: string,
  data: unknown
): number | undefined {
  const path = target.split("?", 1)[0];
  if (typeof data !== "object" || data === null || Array.isArray(data)) {
    return undefined;
  }
  const record = data as Record<string, unknown>;
  if (path === "/protected/passkeys/step-up/start") {
    if (record.action === "register_passkey") {
      return PASSKEY_STEP_UP_REGISTER_MIN_SESSION_REMAINING_MS;
    }
    return PASSKEY_STEP_UP_MIN_SESSION_REMAINING_MS;
  }
  if (isPasskeyStepUpSpendTarget(method, path) && typeof record.step_up_token === "string") {
    // The step-up grant is bound to the current transport session; replacing
    // it here would invalidate the grant. Step-up already budgeted the window.
    return 0;
  }
  return undefined;
}

function passkeyStepUpSpendToken(
  method: string,
  target: string,
  data: unknown
): string | undefined {
  if (!isPasskeyStepUpSpendTarget(method, target)) return undefined;
  const path = target.split("?", 1)[0];
  // Passkey deletion always spends a grant, while recovery disable and the
  // other spend endpoints also accept a current password instead.
  const isPasskeyDelete = method.toUpperCase() === "DELETE" && path !== "/protected/recovery-code";
  const record =
    typeof data === "object" && data !== null && !Array.isArray(data)
      ? (data as Record<string, unknown>)
      : undefined;
  const rawToken = record?.step_up_token;
  if (rawToken === undefined) {
    if (isPasskeyDelete) {
      throw new Error("Passkey deletion requires a non-empty step_up_token.");
    }
    return undefined;
  }
  if (typeof rawToken !== "string" || rawToken.length === 0) {
    throw new Error("Step-up requests require a non-empty step_up_token.");
  }
  return rawToken;
}

function passkeyStepUpIssuedGrant(
  target: string,
  value: unknown
): { stepUpToken: string; expiresInSeconds: number } | undefined {
  if (target.split("?", 1)[0] !== "/protected/passkeys/step-up/finish") return undefined;
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined;
  const record = value as Record<string, unknown>;
  if (typeof record.step_up_token !== "string" || record.step_up_token.length === 0) {
    return undefined;
  }
  const expiresInSeconds =
    typeof record.expires_in_seconds === "number" && Number.isFinite(record.expires_in_seconds)
      ? record.expires_in_seconds
      : 0;
  return { stepUpToken: record.step_up_token, expiresInSeconds };
}

function stepUpAuthOwner(
  apiUrl: string,
  kind: "user" | "platform",
  credentials: { apiOrigin: string; principalId: string } | null
): TransportV2StepUpAuthOwner {
  return {
    apiOrigin: credentials?.apiOrigin ?? canonicalizeTransportV2ApiOrigin(apiUrl),
    principalId: credentials?.principalId ?? null,
    authorityEpoch: currentAuthorityEpoch(kind)
  };
}

function resolveStepUpAuthOwner(
  stepUpToken: string | undefined,
  authority: TransportV2Authority | undefined,
  resolved: Pick<ApiEndpointSnapshot, "apiUrl" | "kind">,
  dependencies: EncryptedApiDependencies
): TransportV2StepUpAuthOwner | undefined {
  if (stepUpToken === undefined) return undefined;
  if (authority) {
    return {
      apiOrigin: authority.snapshot.apiOrigin,
      principalId: authority.credentials.principalId,
      authorityEpoch: authority.snapshot.authorityEpoch
    };
  }
  return stepUpAuthOwner(
    resolved.apiUrl,
    resolved.kind,
    dependencies.readCredentials(resolved.apiUrl, resolved.kind)
  );
}

function passkeyFinishChallengeId(target: string, data: unknown): string | undefined {
  if (!isPasskeyFinishTarget(target)) return undefined;
  if (typeof data !== "object" || data === null || Array.isArray(data)) return undefined;
  const challengeId = (data as Record<string, unknown>).challenge_id;
  return typeof challengeId === "string" && challengeId.length > 0 ? challengeId : undefined;
}

/**
 * A passkey finish request without a usable challenge can never succeed;
 * fail before anything reaches the network.
 */
function requirePasskeyFinishChallengeId(target: string, data: unknown): string {
  const challengeId = passkeyFinishChallengeId(target, data);
  if (challengeId === undefined) {
    throw new Error("Passkey finish requests require a non-empty challenge_id.");
  }
  return challengeId;
}

function passkeyStartChallengeId(target: string, value: unknown): string | undefined {
  const path = target.split("?", 1)[0];
  if (!isPasskeyStartTarget(path)) return undefined;
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined;
  const record = value as Record<string, unknown>;
  if (path === "/login/v2" && record.status !== "passkey_required") return undefined;
  const challengeId = record.challenge_id;
  return typeof challengeId === "string" && challengeId.length > 0 ? challengeId : undefined;
}

function logicalHeaders(body: Uint8Array | undefined): TransportV2Header[] | undefined {
  return body === undefined ? undefined : [{ name: "content-type", value: "application/json" }];
}

function streamEventError(value: unknown, fallback: string): Error {
  if (typeof value === "object" && value !== null) {
    const record = value as Record<string, unknown>;
    if (typeof record.message === "string") return new Error(record.message);
    if (typeof record.error === "object" && record.error !== null) {
      const error = record.error as Record<string, unknown>;
      if (typeof error.message === "string") return new Error(error.message);
    }
  }
  return new Error(fallback);
}

function completedResponseFromSse(text: string): unknown {
  for (const eventBlock of text.split(/\r?\n\r?\n/u)) {
    if (!eventBlock.trim()) continue;
    let eventName = "";
    const data: string[] = [];
    for (const line of eventBlock.split(/\r?\n/u)) {
      if (line.startsWith("event:")) eventName = line.slice(6).trim();
      else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /u, ""));
    }
    if (data.length === 0 || data.join("\n") === "[DONE]") continue;
    let value: unknown;
    try {
      value = JSON.parse(data.join("\n"));
    } catch {
      throw new Error("Transport v2 Responses stream contained invalid JSON.");
    }
    const type =
      typeof value === "object" &&
      value !== null &&
      typeof (value as Record<string, unknown>).type === "string"
        ? ((value as Record<string, unknown>).type as string)
        : eventName;
    if (type === "response.completed") {
      const completed = (value as Record<string, unknown>).response;
      if (typeof completed !== "object" || completed === null) {
        throw new Error("Transport v2 Responses completion contained no response.");
      }
      return completed;
    }
    if (type === "response.error" || type === "response.failed" || type === "error") {
      throw streamEventError(value, "The response failed.");
    }
    if (type === "response.cancelled") {
      throw streamEventError(value, "The response was cancelled.");
    }
  }
  throw new Error("Transport v2 Responses stream ended without a completed response.");
}

function compatibilityResponseShape(url: string, value: unknown): unknown {
  const path = new URL(url).pathname;
  if (
    (path.endsWith("/auth/github") || path.endsWith("/auth/google")) &&
    typeof value === "object" &&
    value !== null &&
    typeof (value as Record<string, unknown>).state === "string"
  ) {
    const { state, ...rest } = value as Record<string, unknown>;
    return { ...rest, csrf_token: state };
  }
  return value;
}

async function readError(response: Response, fallback?: string): Promise<string> {
  let text = "";
  try {
    text = await response.text();
    const value = JSON.parse(text) as { message?: unknown; error?: unknown };
    if (typeof value.message === "string") return value.message;
    if (typeof value.error === "string") return value.error;
  } catch {
    if (text.trim()) return text;
  }
  return fallback || `HTTP error! Status: ${response.status}`;
}

async function performTransportV2Call<T, U>(
  url: string,
  resolved: ReturnType<typeof endpoint>,
  method: string,
  data: T,
  credential: TransportV2Credential | undefined,
  authority: TransportV2Authority | undefined,
  cacheNamespaceRoot: Uint8Array | undefined,
  errorFallback: string | undefined,
  dependencies: EncryptedApiDependencies,
  extraBeforeSend?: () => void
): Promise<ApiResponse<U>> {
  const body = data === undefined ? undefined : utf8(JSON.stringify(data));
  const stepUpToken = passkeyStepUpSpendToken(method, resolved.target, data);
  const passkeyStepUpAuthOwner = resolveStepUpAuthOwner(
    stepUpToken,
    authority,
    resolved,
    dependencies
  );
  const beforeSend =
    authority || extraBeforeSend
      ? () => {
          authority?.assertCurrent();
          extraBeforeSend?.();
        }
      : undefined;
  try {
    const exchange = await dependencies.runtime.request({
      apiUrl: resolved.apiUrl,
      pcrConfig: resolved.pcrConfig,
      beforeSend,
      minSessionRemainingMs: passkeyMinSessionRemainingMs(method, resolved.target, data),
      passkeyChallengeId: passkeyFinishChallengeId(resolved.target, data),
      passkeyStepUpToken: stepUpToken,
      passkeyStepUpAuthOwner,
      oauthCallback: oauthCallback(resolved.target, data),
      request: {
        credential,
        cacheNamespaceRoot,
        method: method.toUpperCase(),
        target: resolved.target,
        headers: withClientAppHeader(logicalHeaders(body), resolved.clientApp),
        body
      }
    });
    const assertAccount = () => {
      if (authority) {
        const epochChanged =
          authority.snapshot.authorityEpoch !== undefined &&
          currentAuthorityEpoch(resolved.kind) !== authority.snapshot.authorityEpoch;
        if (epochChanged) {
          throw new TransportV2AuthorityChangedError();
        }
        const current =
          dependencies.readCredentials(resolved.apiUrl, resolved.kind)?.principalId ?? null;
        if (current === authority.credentials.principalId) return;
        // The exact predecessor was removed by an automatic 401/403 refresh
        // rejection while this request was in flight; the response is the
        // account's own replacement session, not a different account's.
        if (current === null && isAutoClearedPredecessor(authority.snapshot)) return;
        assertExpectedAccountPrincipal(authority.credentials.principalId, current);
      }
    };
    const response = authority
      ? guardAccountResponse(exchange.response, assertAccount)
      : exchange.response;
    if (authority) {
      if (resolved.clientApp !== undefined) {
        dependencies.auth.noteResponse(
          response,
          resolved.apiUrl,
          resolved.pcrConfig,
          resolved.kind,
          authority,
          resolved.clientApp
        );
      } else {
        dependencies.auth.noteResponse(
          response,
          resolved.apiUrl,
          resolved.pcrConfig,
          resolved.kind,
          authority
        );
      }
    }
    if (!response.ok) {
      const error = await readError(response, errorFallback);
      assertAccount();
      return { status: response.status, hasData: false, error, headers: response.headers };
    }

    const text = await response.text();
    assertAccount();
    if (method.toUpperCase() === "POST" && resolved.target.split("?", 1)[0] === "/v1/responses") {
      return {
        status: response.status,
        hasData: true,
        data: completedResponseFromSse(text) as U
      };
    }
    if (text.length === 0) {
      return { status: response.status, hasData: true, data: undefined as U };
    }
    let value: unknown;
    try {
      value = JSON.parse(text);
    } catch {
      return {
        status: 500,
        hasData: false,
        error: "Failed to parse the authenticated response"
      };
    }
    const challengeId = passkeyStartChallengeId(resolved.target, value);
    if (challengeId) {
      exchange.rememberPasskeyCeremony?.(challengeId);
    }
    const stepUpGrant = passkeyStepUpIssuedGrant(resolved.target, value);
    if (stepUpGrant && authority) {
      exchange.rememberPasskeyStepUpGrant?.({
        stepUpToken: stepUpGrant.stepUpToken,
        expiresInSeconds: stepUpGrant.expiresInSeconds,
        apiOrigin: authority.snapshot.apiOrigin,
        principalId: authority.credentials.principalId,
        authorityEpoch: authority.snapshot.authorityEpoch
      });
    }
    const provider = oauthProvider(resolved.target);
    if (
      provider &&
      !resolved.target.split("?", 1)[0].endsWith("/callback") &&
      typeof value === "object" &&
      value !== null &&
      typeof (value as Record<string, unknown>).state === "string"
    ) {
      exchange.rememberOAuthContinuation(
        provider,
        (value as Record<string, unknown>).state as string
      );
    }
    return {
      status: response.status,
      hasData: true,
      data: compatibilityResponseShape(url, value) as U
    };
  } catch (error) {
    if (isAccountCredentialMismatchError(error)) throw error;
    // A passkey ceremony cannot continue on a new session; callers need the
    // typed error to send the user back to the first step.
    if (error instanceof TransportV2PasskeyRestartRequired) throw error;
    return {
      status: 500,
      hasData: false,
      error: error instanceof Error ? error.message : "Unknown error occurred"
    };
  } finally {
    body?.fill(0);
    cacheNamespaceRoot?.fill(0);
  }
}

function unwrapApiResponse<U>(response: ApiResponse<U>, missingDataMessage: string): U {
  if (response.error)
    throw Object.assign(new Error(response.error), {
      status: response.status,
      headers: response.headers
    });
  if (!response.hasData) throw new Error(missingDataMessage);
  return response.data as U;
}

export async function authenticatedApiCall<T, U>(
  url: string,
  method: string,
  data: T,
  errorMessage?: string,
  expectedUserId?: string
): Promise<U> {
  return authenticatedApiCallWithDependencies(
    url,
    method,
    data,
    errorMessage,
    defaultDependencies,
    expectedUserId
  );
}

export interface TransportV2AuthenticatedCallResult<U> {
  data: U;
  authority: TransportV2Authority;
  apiUrl: string;
  pcrConfig: PcrConfig;
  kind: "user" | "platform";
}

async function performAuthenticatedApiCall<T, U>(
  url: string,
  resolved: ReturnType<typeof endpoint>,
  method: string,
  data: T,
  errorFallback: string | undefined,
  dependencies: EncryptedApiDependencies,
  expectedUserId?: string
): Promise<TransportV2AuthenticatedCallResult<U>> {
  // Snapshot of the predecessor at call time, so the mid-flight fence can
  // recognize an exact auto-clear of it later. Built from the same reader the
  // guard itself uses so mocked-storage tests stay honest.
  const startedCredentials = dependencies.readCredentials(resolved.apiUrl, resolved.kind);
  const startedSnapshot: TransportV2AuthSnapshot | null = startedCredentials
    ? { ...startedCredentials, authorityEpoch: currentAuthorityEpoch(resolved.kind) }
    : null;
  const expectedPrincipal = expectedUserId ?? startedCredentials?.principalId;
  const assertAccount = () => {
    if (expectedPrincipal !== undefined) {
      const current =
        dependencies.readCredentials(resolved.apiUrl, resolved.kind)?.principalId ?? null;
      if (current === expectedPrincipal) return;
      // An automatic 401/403 refresh rejection removed the exact predecessor
      // while this request was in flight; the replacement may still land.
      if (current === null && startedSnapshot && isAutoClearedPredecessor(startedSnapshot)) {
        return;
      }
      assertExpectedAccountPrincipal(expectedPrincipal, current);
    }
  };
  assertAccount();
  if (isPasskeyFinishTarget(resolved.target)) {
    // Verify the starting transport is still live before auth.authority can
    // refresh an expiring access token and open a replacement transport.
    dependencies.runtime.assertPasskeyFinishSession(
      resolved.apiUrl,
      resolved.pcrConfig,
      requirePasskeyFinishChallengeId(resolved.target, data)
    );
  }
  const stepUpToken = passkeyStepUpSpendToken(method, resolved.target, data);
  if (stepUpToken !== undefined) {
    // Verify the grant's issuing transport, expiry, and auth owner before
    // auth.authority can refresh an expiring token or open a new transport.
    dependencies.runtime.assertPasskeyStepUpSession(
      resolved.apiUrl,
      resolved.pcrConfig,
      stepUpToken,
      stepUpAuthOwner(resolved.apiUrl, resolved.kind, startedCredentials)
    );
  }
  const authority =
    resolved.clientApp !== undefined
      ? await dependencies.auth.authority(
          resolved.apiUrl,
          resolved.pcrConfig,
          resolved.kind,
          resolved.clientApp
        )
      : await dependencies.auth.authority(resolved.apiUrl, resolved.pcrConfig, resolved.kind);
  assertAccount();
  if (expectedPrincipal !== undefined)
    assertExpectedAccountPrincipal(expectedPrincipal, authority.credentials.principalId);
  const response = await performTransportV2Call<T, U>(
    url,
    resolved,
    method,
    data,
    authority.credential,
    authority,
    undefined,
    errorFallback,
    dependencies
  );
  return {
    data: unwrapApiResponse(response, "No data received from the server"),
    authority,
    apiUrl: resolved.apiUrl,
    pcrConfig: resolved.pcrConfig,
    kind: resolved.kind
  };
}

/** @internal Selects one authority and uses it for the send, final fence, and caller CAS. */
export async function authenticatedApiCallWithAuthority<T, U>(
  url: string,
  method: string,
  data: T,
  errorFallback: string | undefined,
  scope: { apiUrl: string; pcrConfig?: PcrConfig; kind: "user" | "platform" },
  expectedUserId?: string
): Promise<TransportV2AuthenticatedCallResult<U>> {
  return performAuthenticatedApiCall(
    url,
    endpointFor(url, scope.apiUrl, scope.pcrConfig, scope.kind, getApiClientApp()),
    method,
    data,
    errorFallback,
    defaultDependencies,
    expectedUserId
  );
}

/** @internal Deterministic dependency boundary for Transport V2 tests. */
export async function authenticatedApiCallWithAuthorityAndDependencies<T, U>(
  url: string,
  method: string,
  data: T,
  errorFallback: string | undefined,
  scope: { apiUrl: string; pcrConfig?: PcrConfig; kind: "user" | "platform" },
  dependencies: EncryptedApiDependencies,
  expectedUserId?: string
): Promise<TransportV2AuthenticatedCallResult<U>> {
  return performAuthenticatedApiCall(
    url,
    endpointFor(url, scope.apiUrl, scope.pcrConfig, scope.kind, dependencies.getApiClientApp?.()),
    method,
    data,
    errorFallback,
    dependencies,
    expectedUserId
  );
}

/** @internal Sends with an authority already selected for the exact captured endpoint policy. */
export async function authenticatedApiCallWithSelectedAuthority<T, U>(
  url: string,
  method: string,
  data: T,
  errorFallback: string | undefined,
  scope: {
    apiUrl: string;
    pcrConfig?: PcrConfig;
    kind: "user" | "platform";
    authority: TransportV2Authority;
  }
): Promise<U> {
  const resolved = endpointFor(url, scope.apiUrl, scope.pcrConfig, scope.kind, getApiClientApp());
  if (
    scope.authority.snapshot.kind !== resolved.kind ||
    scope.authority.snapshot.apiOrigin !== new URL(resolved.apiUrl).origin
  ) {
    throw new Error("Transport v2 authenticated request authority does not match its endpoint.");
  }
  const response = await performTransportV2Call<T, U>(
    url,
    resolved,
    method,
    data,
    scope.authority.credential,
    scope.authority,
    undefined,
    errorFallback,
    defaultDependencies
  );
  return unwrapApiResponse(response, "No data received from the server");
}

/** @internal Exported for deterministic transport tests, not from the package entry point. */
export async function authenticatedApiCallWithDependencies<T, U>(
  url: string,
  method: string,
  data: T,
  errorFallback: string | undefined,
  dependencies: EncryptedApiDependencies,
  expectedUserId?: string
): Promise<U> {
  const resolved = endpoint(url, dependencies);
  return (
    await performAuthenticatedApiCall<T, U>(
      url,
      resolved,
      method,
      data,
      errorFallback,
      dependencies,
      expectedUserId
    )
  ).data;
}

export async function openAiAuthenticatedApiCall<T, U>(
  url: string,
  method: string,
  data: T,
  errorMessage?: string,
  apiKey?: string
): Promise<U> {
  return openAiAuthenticatedApiCallWithDependencies(
    url,
    method,
    data,
    errorMessage,
    apiKey,
    defaultDependencies
  );
}

/** @internal Exported for deterministic transport tests, not from the package entry point. */
export async function openAiAuthenticatedApiCallWithDependencies<T, U>(
  url: string,
  method: string,
  data: T,
  errorFallback: string | undefined,
  apiKey: string | undefined,
  dependencies: EncryptedApiDependencies
): Promise<U> {
  const resolved = endpoint(url, dependencies);
  let credential: TransportV2Credential;
  let authority: TransportV2Authority | undefined;
  if (apiKey !== undefined) {
    if (!apiKey) throw new Error("API key cannot be empty");
    credential = { kind: "api_key", value: apiKey };
  } else {
    authority =
      resolved.clientApp !== undefined
        ? await dependencies.auth.authority(
            resolved.apiUrl,
            resolved.pcrConfig,
            "user",
            resolved.clientApp
          )
        : await dependencies.auth.authority(resolved.apiUrl, resolved.pcrConfig, "user");
    credential = authority.credential;
  }
  const root = getOrCreateTransportV2CacheRoot(resolved.apiUrl);
  const response = await performTransportV2Call<T, U>(
    url,
    resolved,
    method,
    data,
    credential,
    authority,
    root,
    errorFallback,
    dependencies
  );
  return unwrapApiResponse(response, errorFallback || `Request to ${url} failed`);
}

export async function encryptedApiCall<T, U>(
  url: string,
  method: string,
  data: T,
  accessToken?: string,
  errorMessage?: string,
  beforeSend?: () => void
): Promise<U> {
  return encryptedApiCallWithDependencies(
    url,
    method,
    data,
    accessToken,
    errorMessage,
    defaultDependencies,
    beforeSend
  );
}

/** @internal Exported for deterministic transport tests, not from the package entry point. */
export async function encryptedApiCallWithDependencies<T, U>(
  url: string,
  method: string,
  data: T,
  accessToken: string | undefined,
  errorFallback: string | undefined,
  dependencies: EncryptedApiDependencies,
  beforeSend?: () => void
): Promise<U> {
  const resolved = endpoint(url, dependencies);
  if (isPasskeyFinishTarget(resolved.target)) {
    dependencies.runtime.assertPasskeyFinishSession(
      resolved.apiUrl,
      resolved.pcrConfig,
      requirePasskeyFinishChallengeId(resolved.target, data)
    );
  }
  const stepUpToken = passkeyStepUpSpendToken(method, resolved.target, data);
  if (stepUpToken !== undefined) {
    dependencies.runtime.assertPasskeyStepUpSession(
      resolved.apiUrl,
      resolved.pcrConfig,
      stepUpToken,
      stepUpAuthOwner(
        resolved.apiUrl,
        resolved.kind,
        dependencies.readCredentials(resolved.apiUrl, resolved.kind)
      )
    );
  }
  let credential: TransportV2Credential | undefined;
  let authority: TransportV2Authority | undefined;
  if (accessToken !== undefined) {
    if (!accessToken) throw new Error("Access token cannot be empty");
    credential = { kind: "bearer", value: accessToken };
  } else if (!anonymousPath(resolved.kind, resolved.target)) {
    const stored = dependencies.readCredentials(resolved.apiUrl, resolved.kind);
    if (stored) {
      authority =
        resolved.clientApp !== undefined
          ? await dependencies.auth.authority(
              resolved.apiUrl,
              resolved.pcrConfig,
              resolved.kind,
              resolved.clientApp
            )
          : await dependencies.auth.authority(resolved.apiUrl, resolved.pcrConfig, resolved.kind);
      credential = authority.credential;
    }
  }
  const response = await performTransportV2Call<T, U>(
    url,
    resolved,
    method,
    data,
    credential,
    authority,
    undefined,
    errorFallback,
    dependencies,
    beforeSend
  );
  return unwrapApiResponse(response, "No data received from the server");
}
