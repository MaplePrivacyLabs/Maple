import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import React from "react";
import * as api from "../api";
import { OpenSecretProvider, type OpenSecretContextType, type OpenSecretAuthState } from "../main";
import type { PcrConfig } from "../pcr";
import {
  installTransportV2Credentials,
  readTransportV2Credentials,
  subscribeTransportV2AuthInvalidation,
  TransportV2AuthorityChangedError
} from "../transportV2/auth";
import { transportV2Runtime, type TransportV2RuntimeRequest } from "../transportV2/runtime";

const API_URL = "https://provider.example.test/backend";
const PCR_CONFIG: PcrConfig = { environment: "development", remoteAttestation: false };
const CLIENT_ID = "00000000-0000-4000-8000-000000000001";
const RECOVERY_CODE =
  "MPLRC1-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-39YZ-VTQZ";
const USER_A = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const USER_B = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const API_KEY = "11111111-1111-4111-8111-111111111111";
const RESET_TARGET = "/password-reset/v2/complete";
const preserve = { mode: "preserve", recoveryCode: RECOVERY_CODE } as const;
const destructive = { mode: "destructive", acknowledgeDataLoss: true } as const;
const ASSERTION = {
  id: "credential",
  rawId: "credential",
  type: "public-key",
  response: { authenticatorData: "AA", clientDataJSON: "AA", signature: "AA" }
};

type Respond = (request: TransportV2RuntimeRequest["request"]) => Response | Promise<Response>;

let seen: TransportV2RuntimeRequest["request"][];
let respond: Respond;
let restoreRequest: () => void;
let cleanups: (() => void)[];
const originalApiUrl = api.getApiUrl();
const originalPcrConfig = api.getApiPcrConfig();

function base64Url(value: string | Uint8Array): string {
  return Buffer.from(value).toString("base64url");
}

/**
 * A refresh keeps the signed-in durable session; any other tag is a sign-in or
 * replacement that the server issues under a new session.
 */
function sessionFor(principalId: string, tag: string): string {
  return `${principalId}:${["", "existing", "refreshed"].includes(tag) ? "signed-in" : tag}`;
}

function userToken(purpose: "access" | "refresh", principalId: string, tag = ""): string {
  const audience = `urn:opensecret:internal:transport-v2:user:${purpose}-token`;
  return [
    base64Url(JSON.stringify({ alg: "ES256K", typ: "JWT" })),
    base64Url(
      JSON.stringify({
        aud: audience,
        sub: principalId,
        sid: sessionFor(principalId, tag),
        exp: 2_000_000_000,
        tf: 2,
        jti: tag
      })
    ),
    base64Url(new Uint8Array(64).fill(0x5a))
  ].join(".");
}

function tokens(principalId: string, tag: string) {
  return {
    access_token: userToken("access", principalId, tag),
    refresh_token: userToken("refresh", principalId, tag)
  };
}

function jsonResponse(value: unknown, init?: ResponseInit): Response {
  return new Response(JSON.stringify(value), {
    ...init,
    headers: { "content-type": "application/json", ...init?.headers }
  });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

function profile(principalId: string): api.UserResponse {
  return {
    user: {
      id: principalId,
      name: null,
      email: `${principalId}@example.test`,
      email_verified: true,
      login_method: "email",
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z"
    }
  };
}

/**
 * Serves sign-in and profile requests; `reset` answers refreshes and the reset
 * completion, and `routes` overrides any target.
 */
function server(reset: Respond, routes: Record<string, Respond> = {}): Respond {
  return (request) => {
    const route = routes[request.target];
    if (route) return route(request);
    switch (request.target) {
      case "/login":
        return jsonResponse({ id: USER_B, ...tokens(USER_B, "login") });
      case "/logout":
        return jsonResponse({});
      case "/protected/user":
        return jsonResponse(profile(readTransportV2Credentials(API_URL, "user")!.principalId));
      case "/refresh":
      case RESET_TARGET:
        return reset(request);
      default:
        throw new Error(`unexpected request to ${request.target}`);
    }
  };
}

function tokenlessReset(userId: string): Response {
  return jsonResponse({
    message: "Password reset.",
    passkey_login_required: true,
    user_id: userId
  });
}

function candidateTokenReset(userId: string): Response {
  return jsonResponse({ message: "Password reset.", ...tokens(userId, "reset"), user_id: userId });
}

/** Tokens as a server predating passkey 2FA returns them: no `user_id`. */
function masterTokenReset(userId: string): Response {
  return jsonResponse({ message: "Password reset.", ...tokens(userId, "reset") });
}

function unauthorized(status: 401 | 403 = 401): Response {
  return jsonResponse({ status, message: "Unauthorized" }, { status });
}

function refreshed(userId: string): Response {
  return jsonResponse(tokens(userId, "refreshed"));
}

const passkeyChallenge = () =>
  jsonResponse({
    status: "passkey_required",
    challenge_id: "challenge",
    public_key_options: { challenge: "AA" }
  });
const passwordLoginV2 = () =>
  jsonResponse({ status: "authenticated", id: USER_B, ...tokens(USER_B, "v2") });
const passkeyLoginFinish = () => jsonResponse({ id: USER_B, ...tokens(USER_B, "passkey") });

/** The ceremony's transport session is the runtime's concern, not the provider's. */
function skipPasskeySessionCheck(): void {
  const assertFinish = spyOn(transportV2Runtime, "assertPasskeyFinishSession");
  assertFinish.mockImplementation(() => {});
  cleanups.push(() => assertFinish.mockRestore());
}

/** Holds refresh and reset responses until the test releases each one. */
function gateRefreshAndReset() {
  const refresh = deferred<Response>();
  const reset = deferred<Response>();
  respond = server((request) => (request.target === "/refresh" ? refresh.promise : reset.promise));
  return { refresh, reset };
}

function profileRequests(): number {
  return seen.filter((request) => request.target === "/protected/user").length;
}

function upgradeRequired(): Response {
  return jsonResponse(
    { status: 426, error: "passkey_reset_upgrade_required", message: "Update required" },
    { status: 426, headers: { "x-opensecret-error-code": "passkey_reset_upgrade_required" } }
  );
}

function signInDirectly(principalId: string, tag = "existing"): void {
  const pair = tokens(principalId, tag);
  installTransportV2Credentials(API_URL, "user", pair.access_token, pair.refresh_token, undefined, {
    bumpAuthorityEpoch: true
  });
}

function resetSends() {
  return seen.filter((request) => request.target === RESET_TARGET);
}

async function settle(): Promise<void> {
  for (let turn = 0; turn < 20; turn += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
}

async function untilSent(target: string): Promise<void> {
  while (!seen.some((request) => request.target === target)) {
    await new Promise((resolve) => setImmediate(resolve));
  }
}

type Dispatcher = {
  useState<S>(initial: S | (() => S)): [S, (next: S | ((previous: S) => S)) => void];
  useRef<T>(initial: T): { current: T };
  useEffect(effect: () => void | (() => void), deps?: readonly unknown[]): void;
};

const { ReactCurrentDispatcher } = (
  React as unknown as {
    __SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED: {
      ReactCurrentDispatcher: { current: unknown };
    };
  }
).__SECRET_INTERNALS_DO_NOT_USE_OR_YOU_WILL_BE_FIRED;

/**
 * Renders the real provider with the three hooks it uses, re-rendering on
 * state changes and running effects after each render. The SDK has no React
 * renderer among its dependencies, and the provider's behavior lives in those
 * hooks, not in its output.
 */
function mountProvider() {
  const states: unknown[] = [];
  const refs: { current: unknown }[] = [];
  const effects: { deps?: readonly unknown[]; cleanup?: () => void }[] = [];
  let queuedEffects: (() => void)[] = [];
  let cursor = 0;
  let busy = false;
  let dirty = false;
  let value!: OpenSecretContextType;
  const published: OpenSecretAuthState[] = [];

  const dispatcher: Dispatcher = {
    useState<S>(initial: S | (() => S)) {
      const index = cursor++;
      if (!(index in states)) {
        states[index] = typeof initial === "function" ? (initial as () => S)() : initial;
      }
      const setState = (next: S | ((previous: S) => S)) => {
        const resolved =
          typeof next === "function" ? (next as (previous: S) => S)(states[index] as S) : next;
        if (Object.is(resolved, states[index])) return;
        states[index] = resolved;
        dirty = true;
        if (!busy) render();
      };
      return [states[index] as S, setState];
    },
    useRef<T>(initial: T) {
      const index = cursor++;
      refs[index] ??= { current: initial };
      return refs[index] as { current: T };
    },
    useEffect(effect, deps) {
      const index = cursor++;
      const previous = effects[index];
      const unchanged =
        previous?.deps !== undefined &&
        deps !== undefined &&
        deps.every((dep, position) => Object.is(dep, previous.deps![position]));
      if (unchanged) return;
      queuedEffects.push(() => {
        previous?.cleanup?.();
        effects[index] = { deps, cleanup: effect() ?? undefined };
      });
    }
  };

  function render(): void {
    busy = true;
    try {
      do {
        dirty = false;
        cursor = 0;
        const outer = ReactCurrentDispatcher.current;
        ReactCurrentDispatcher.current = dispatcher;
        try {
          const element = OpenSecretProvider({
            children: null,
            apiUrl: API_URL,
            clientId: CLIENT_ID,
            pcrConfig: PCR_CONFIG
          }) as React.ReactElement<{ value: OpenSecretContextType }>;
          value = element.props.value;
        } finally {
          ReactCurrentDispatcher.current = outer;
        }
        if (published.at(-1) !== value.auth) published.push(value.auth);
        const run = queuedEffects;
        queuedEffects = [];
        for (const effect of run) effect();
      } while (dirty);
    } finally {
      busy = false;
    }
  }

  render();
  cleanups.push(() => {
    for (const effect of effects) effect?.cleanup?.();
  });
  return {
    get context() {
      return value;
    },
    /** Every distinct `auth` value the provider published, in order. */
    published,
    /** The published principals since `start`, with `null` for signed out and `loading`. */
    principalsSince(start: number) {
      return published
        .slice(start)
        .map((auth) => (auth.loading ? "loading" : (auth.user?.user.id ?? null)));
    }
  };
}

type Provider = ReturnType<typeof mountProvider>;

async function mountSignedIn(principalId: string): Promise<Provider> {
  signInDirectly(principalId);
  const provider = mountProvider();
  await settle();
  expect(provider.context.auth.user?.user.id).toBe(principalId);
  return provider;
}

/** Signs User B in through the provider and gives them an API key. */
async function signInUserB(provider: Provider): Promise<void> {
  await provider.context.signIn("b@example.test", "password");
  provider.context.setApiKey(API_KEY);
  await settle();
  expect(provider.context.auth.user?.user.id).toBe(USER_B);
}

function countInvalidations(): () => number {
  let count = 0;
  cleanups.push(
    subscribeTransportV2AuthInvalidation(API_URL, "user", () => {
      count += 1;
    })
  );
  return () => count;
}

function reset(
  provider: Provider,
  completion: api.PasswordResetCompletion = preserve,
  options?: { passkeys_enrolled: boolean }
) {
  return provider.context.completePasswordReset(
    "a@example.test",
    "ABCD1234",
    "client-reset-secret",
    "new-password",
    completion,
    options
  );
}

/** User B stays signed in everywhere: storage, context, and the API key. */
function expectUserBKept(provider: Provider, publishedBefore: number): void {
  expect(readTransportV2Credentials(API_URL, "user")?.principalId).toBe(USER_B);
  expect(provider.context.auth).toMatchObject({ loading: false, user: profile(USER_B) });
  expect(provider.context.apiKey).toBe(API_KEY);
  expect(provider.principalsSince(publishedBefore)).toEqual([]);
  expect(seen.some((request) => request.target === "/logout")).toBe(false);
}

beforeEach(() => {
  globalThis.localStorage.clear();
  transportV2Runtime.clear();
  api.setApiUrl(API_URL, PCR_CONFIG);
  seen = [];
  cleanups = [];
  respond = server(() => jsonResponse({}));
  const request = spyOn(transportV2Runtime, "request").mockImplementation(async (input) => {
    input.beforeSend?.();
    seen.push(input.request);
    return { response: await respond(input.request), rememberOAuthContinuation() {} };
  });
  restoreRequest = () => request.mockRestore();
});

afterEach(() => {
  for (const cleanup of cleanups) cleanup();
  restoreRequest();
  transportV2Runtime.clear();
  api.setApiUrl(originalApiUrl, originalPcrConfig);
  globalThis.localStorage.clear();
});

describe("OpenSecretProvider password reset", () => {
  test("a token-bearing reset signs the reset account in and clears its API key", async () => {
    const provider = await mountSignedIn(USER_A);
    provider.context.setApiKey(API_KEY);
    respond = server(() => candidateTokenReset(USER_A));

    await expect(reset(provider, destructive)).resolves.toEqual({ status: "signed_in" });

    expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
      userToken("access", USER_A, "reset")
    );
    expect(provider.context.auth.user?.user.id).toBe(USER_A);
    expect(provider.context.apiKey).toBeUndefined();
  });

  test("a passkey account's reset signs out once and asks for a passkey sign-in", async () => {
    const provider = await mountSignedIn(USER_A);
    const publishedBefore = provider.published.length;
    respond = server(() => tokenlessReset(USER_A));

    await expect(reset(provider, preserve, { passkeys_enrolled: true })).resolves.toEqual({
      status: "passkey_login_required"
    });

    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    expect(provider.principalsSince(publishedBefore)).toEqual([null]);
    expect(resetSends()).toHaveLength(1);
  });

  test("lost-passkey recovery asks for a password sign-in", async () => {
    const provider = await mountSignedIn(USER_A);
    respond = server(() => jsonResponse({ message: "Password reset.", user_id: USER_A }));

    await expect(
      reset(provider, { mode: "recover_passkeys", recoveryCode: RECOVERY_CODE })
    ).resolves.toEqual({ status: "sign_in_required" });
    expect(provider.context.auth).toEqual({ loading: false, user: undefined });
  });

  test("passes the reset options through so a passkey reset is sent once", async () => {
    const provider = mountProvider();
    await settle();
    respond = server((request) =>
      new TextDecoder().decode(request.body).includes("allow_tokenless_completion")
        ? tokenlessReset(USER_A)
        : upgradeRequired()
    );

    await reset(provider, preserve, { passkeys_enrolled: true });

    expect(resetSends()).toHaveLength(1);
  });

  for (const [shape, tokenReset] of [
    ["an older server", masterTokenReset],
    ["a current server", candidateTokenReset]
  ] as const) {
    test(`User B signing in during User A's token-bearing reset from ${shape} stays signed in`, async () => {
      const provider = mountProvider();
      await settle();
      const gate = deferred<Response>();
      respond = server(() => gate.promise);
      const pending = reset(provider);
      await untilSent(RESET_TARGET);
      await signInUserB(provider);
      const publishedBefore = provider.published.length;
      const invalidations = countInvalidations();

      gate.resolve(tokenReset(USER_A));

      await expect(pending).resolves.toEqual({ status: "sign_in_changed", userId: USER_A });
      await settle();
      expectUserBKept(provider, publishedBefore);
      expect(invalidations()).toBe(0);
    });

    test(`User A's token-bearing reset from ${shape} leaves signed-in User B alone`, async () => {
      const provider = mountProvider();
      await settle();
      await signInUserB(provider);
      const publishedBefore = provider.published.length;
      const invalidations = countInvalidations();
      respond = server(() => tokenReset(USER_A));

      await expect(reset(provider, destructive)).resolves.toEqual({
        status: "sign_in_changed",
        userId: USER_A
      });
      await settle();
      expectUserBKept(provider, publishedBefore);
      expect(invalidations()).toBe(0);
    });
  }

  for (const [shape, tokenReset] of [
    ["an older server", masterTokenReset],
    ["a current server", candidateTokenReset]
  ] as const) {
    for (const completion of [preserve, destructive]) {
      test(`User B signing in over User A during A's ${completion.mode} reset from ${shape} stays signed in`, async () => {
        const provider = await mountSignedIn(USER_A);
        const gate = deferred<Response>();
        respond = server(() => gate.promise);
        const pending = reset(provider, completion);
        await untilSent(RESET_TARGET);
        await signInUserB(provider);
        const publishedBefore = provider.published.length;
        const invalidations = countInvalidations();

        gate.resolve(tokenReset(USER_A));

        await expect(pending).resolves.toEqual({ status: "sign_in_changed", userId: USER_A });
        await settle();
        expectUserBKept(provider, publishedBefore);
        expect(invalidations()).toBe(0);
      });
    }
  }

  test("User B signing in during User A's tokenless reset stays signed in", async () => {
    const provider = await mountSignedIn(USER_A);
    const gate = deferred<Response>();
    respond = server(() => gate.promise);
    const pending = reset(provider, preserve, { passkeys_enrolled: true });
    await untilSent(RESET_TARGET);
    await signInUserB(provider);
    const publishedBefore = provider.published.length;
    const invalidations = countInvalidations();

    gate.resolve(tokenlessReset(USER_A));

    await expect(pending).resolves.toEqual({ status: "passkey_login_required" });
    await settle();
    expectUserBKept(provider, publishedBefore);
    expect(invalidations()).toBe(0);
  });

  test("User A's tokenless reset leaves signed-in User B alone", async () => {
    const provider = mountProvider();
    await settle();
    await signInUserB(provider);
    const publishedBefore = provider.published.length;
    respond = server(() => tokenlessReset(USER_A));

    await expect(reset(provider, preserve, { passkeys_enrolled: true })).resolves.toEqual({
      status: "passkey_login_required"
    });
    await settle();
    expectUserBKept(provider, publishedBefore);
  });

  for (const [change, act, expectKept] of [
    ["User B signing in", signInUserB, expectUserBKept],
    [
      "signing out",
      (provider: Provider) => provider.context.signOut(),
      (provider: Provider, publishedBefore: number) => {
        expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
        expect(provider.context.auth).toEqual({ loading: false, user: undefined });
        expect(provider.principalsSince(publishedBefore)).toEqual([]);
      }
    ]
  ] as const) {
    test(`${change} during an upgrade refusal stops the retry`, async () => {
      const provider = await mountSignedIn(USER_A);
      const gate = deferred<Response>();
      respond = server(() => gate.promise);
      const pending = reset(provider);
      await untilSent(RESET_TARGET);
      await act(provider);
      const publishedBefore = provider.published.length;

      gate.resolve(upgradeRequired());

      await expect(pending).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      await settle();
      expect(resetSends()).toHaveLength(1);
      expectKept(provider, publishedBefore);
    });
  }

  for (const [shape, tokenReset] of [
    ["an older server", masterTokenReset],
    ["a current server", candidateTokenReset]
  ] as const) {
    test(`User B's rejected refresh never lets User A's reset from ${shape} sign in`, async () => {
      const provider = mountProvider();
      await settle();
      await signInUserB(provider);
      const gate = deferred<Response>();
      respond = server((request) =>
        request.target === "/refresh" ? unauthorized() : gate.promise
      );
      const pending = reset(provider);
      await untilSent(RESET_TARGET);
      await expect(api.refreshToken()).rejects.toThrow();
      await settle();
      const publishedBefore = provider.published.length;

      gate.resolve(tokenReset(USER_A));

      await expect(pending).resolves.toEqual({ status: "sign_in_changed", userId: USER_A });
      await settle();
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      expect(provider.context.auth).toEqual({ loading: false, user: undefined });
      expect(provider.principalsSince(publishedBefore)).toEqual([]);
    });
  }

  test("a rejected refresh of User A's own session still lets A's reset sign in", async () => {
    const provider = await mountSignedIn(USER_A);
    const gate = deferred<Response>();
    respond = server((request) => (request.target === "/refresh" ? unauthorized() : gate.promise));
    const pending = reset(provider);
    await untilSent(RESET_TARGET);
    await expect(api.refreshToken()).rejects.toThrow();
    await settle();
    expect(provider.context.auth.user).toBeUndefined();

    gate.resolve(masterTokenReset(USER_A));

    await expect(pending).resolves.toEqual({ status: "signed_in" });
    expect(provider.context.auth.user?.user.id).toBe(USER_A);
  });

  test("signing out during a token-bearing reset keeps the provider signed out", async () => {
    const provider = await mountSignedIn(USER_A);
    const gate = deferred<Response>();
    respond = server(() => gate.promise);
    const pending = reset(provider);
    await untilSent(RESET_TARGET);
    await provider.context.signOut();
    const publishedBefore = provider.published.length;

    gate.resolve(candidateTokenReset(USER_A));

    await expect(pending).resolves.toEqual({ status: "sign_in_changed", userId: USER_A });
    await settle();
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    expect(provider.context.auth).toEqual({ loading: false, user: undefined });
    expect(provider.principalsSince(publishedBefore)).toEqual([]);
  });
});

describe("OpenSecretProvider password reset racing a refresh", () => {
  for (const order of ["before", "after"] as const) {
    test(`a same-session refresh landing ${order} a tokenless reset still signs User A out`, async () => {
      const provider = await mountSignedIn(USER_A);
      const gates = gateRefreshAndReset();
      const publishedBefore = provider.published.length;
      const pendingReset = reset(provider, preserve, { passkeys_enrolled: true });
      const pendingRefresh = api.refreshToken();
      await untilSent(RESET_TARGET);
      await untilSent("/refresh");

      if (order === "before") {
        gates.refresh.resolve(refreshed(USER_A));
        await pendingRefresh;
        gates.reset.resolve(tokenlessReset(USER_A));
        await expect(pendingReset).resolves.toEqual({ status: "passkey_login_required" });
      } else {
        gates.reset.resolve(tokenlessReset(USER_A));
        await expect(pendingReset).resolves.toEqual({ status: "passkey_login_required" });
        gates.refresh.resolve(refreshed(USER_A));
        await expect(pendingRefresh).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      }
      await settle();

      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      expect(provider.principalsSince(publishedBefore)).toEqual([null]);
    });
  }

  for (const refreshOutcome of ["success", 401, 403] as const) {
    for (const order of ["before", "after"] as const) {
      test(`a refresh ${refreshOutcome === "success" ? "succeeding" : `rejected with ${refreshOutcome}`} ${order} a token-bearing reset leaves User A on the reset session`, async () => {
        const provider = await mountSignedIn(USER_A);
        const gates = gateRefreshAndReset();
        const refreshReply = () =>
          refreshOutcome === "success" ? refreshed(USER_A) : unauthorized(refreshOutcome);
        const pendingReset = reset(provider);
        const pendingRefresh = api.refreshToken();
        await untilSent(RESET_TARGET);
        await untilSent("/refresh");

        if (order === "before") {
          gates.refresh.resolve(refreshReply());
          await pendingRefresh.catch(() => {});
          gates.reset.resolve(candidateTokenReset(USER_A));
          await expect(pendingReset).resolves.toEqual({ status: "signed_in" });
        } else {
          gates.reset.resolve(candidateTokenReset(USER_A));
          await expect(pendingReset).resolves.toEqual({ status: "signed_in" });
          const publishedAfterReset = provider.published.length;
          gates.refresh.resolve(refreshReply());
          await expect(pendingRefresh).rejects.toThrow();
          await settle();
          expect(provider.principalsSince(publishedAfterReset)).toEqual([]);
        }
        await settle();

        expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
          userToken("access", USER_A, "reset")
        );
        expect(provider.context.auth).toMatchObject({ loading: false, user: profile(USER_A) });
      });
    }
  }

  for (const status of [401, 403] as const) {
    test(`signing out between a ${status} refresh rejection and the reset keeps the provider signed out`, async () => {
      const provider = await mountSignedIn(USER_A);
      const gates = gateRefreshAndReset();
      const pendingReset = reset(provider);
      const pendingRefresh = api.refreshToken();
      await untilSent(RESET_TARGET);
      await untilSent("/refresh");
      gates.refresh.resolve(unauthorized(status));
      await expect(pendingRefresh).rejects.toThrow();
      await provider.context.signOut();
      const publishedBefore = provider.published.length;

      gates.reset.resolve(masterTokenReset(USER_A));

      await expect(pendingReset).resolves.toEqual({ status: "sign_in_changed", userId: USER_A });
      await settle();
      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      expect(provider.context.auth).toEqual({ loading: false, user: undefined });
      expect(provider.principalsSince(publishedBefore)).toEqual([]);
    });
  }

  test("a sign-in and sign-out during a signed-out reset keeps the provider signed out", async () => {
    const provider = mountProvider();
    await settle();
    const gate = deferred<Response>();
    respond = server(() => gate.promise);
    const pending = reset(provider);
    await untilSent(RESET_TARGET);
    await signInUserB(provider);
    await provider.context.signOut();
    const publishedBefore = provider.published.length;

    gate.resolve(masterTokenReset(USER_A));

    await expect(pending).resolves.toEqual({ status: "sign_in_changed", userId: USER_A });
    await settle();
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    expect(provider.context.auth).toEqual({ loading: false, user: undefined });
    expect(provider.principalsSince(publishedBefore)).toEqual([]);
  });
});

describe("OpenSecretProvider passkey deletion racing a refresh", () => {
  const PASSKEY_ID = "8f0e7c55-0000-4000-8000-000000000001";
  const DELETE_TARGET = `/protected/passkeys/${PASSKEY_ID}`;

  // The step-up grant's transport session is the runtime's concern.
  beforeEach(() => {
    const assertStepUp = spyOn(transportV2Runtime, "assertPasskeyStepUpSession");
    assertStepUp.mockImplementation(() => {});
    cleanups.push(() => assertStepUp.mockRestore());
  });

  function deletion(currentSessionRevoked: boolean, replacement?: string): Response {
    return jsonResponse({
      deleted_id: PASSKEY_ID,
      remaining_passkeys: replacement ? 0 : 1,
      revoked_sessions: currentSessionRevoked ? 1 : 0,
      current_session_revoked: currentSessionRevoked,
      ...(replacement ? tokens(replacement, "replacement") : {})
    });
  }

  /** Holds refresh and delete responses until the test releases each one. */
  function gateRefreshAndDelete() {
    const refresh = deferred<Response>();
    const removal = deferred<Response>();
    respond = server(() => refresh.promise, { [DELETE_TARGET]: () => removal.promise });
    return { refresh, removal };
  }

  async function startRacing(provider: Provider) {
    const gates = gateRefreshAndDelete();
    const publishedBefore = provider.published.length;
    const pendingDelete = api.deletePasskey(PASSKEY_ID, "step-up-token");
    const pendingRefresh = api.refreshToken();
    await untilSent(DELETE_TARGET);
    await untilSent("/refresh");
    return { gates, publishedBefore, pendingDelete, pendingRefresh };
  }

  for (const order of ["before", "after"] as const) {
    test(`a same-session refresh landing ${order} removal of this session's key still signs User A out`, async () => {
      const provider = await mountSignedIn(USER_A);
      const { gates, publishedBefore, pendingDelete, pendingRefresh } = await startRacing(provider);

      if (order === "before") {
        gates.refresh.resolve(refreshed(USER_A));
        await pendingRefresh;
        gates.removal.resolve(deletion(true));
        await pendingDelete;
      } else {
        gates.removal.resolve(deletion(true));
        await pendingDelete;
        gates.refresh.resolve(refreshed(USER_A));
        await expect(pendingRefresh).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
      }
      await settle();

      expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
      expect(provider.context.auth).toEqual({ loading: false, user: undefined });
      expect(provider.principalsSince(publishedBefore)).toEqual([null]);
    });

    test(`a same-session refresh landing ${order} removal of another key keeps User A signed in`, async () => {
      const provider = await mountSignedIn(USER_A);
      const { gates, publishedBefore, pendingDelete, pendingRefresh } = await startRacing(provider);

      if (order === "before") {
        gates.refresh.resolve(refreshed(USER_A));
        await pendingRefresh;
        gates.removal.resolve(deletion(false));
        await pendingDelete;
      } else {
        gates.removal.resolve(deletion(false));
        await pendingDelete;
        gates.refresh.resolve(refreshed(USER_A));
        await pendingRefresh;
      }
      await settle();

      expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
        userToken("access", USER_A, "refreshed")
      );
      expect(provider.context.auth).toMatchObject({ loading: false, user: profile(USER_A) });
      expect(provider.principalsSince(publishedBefore)).toEqual([]);
    });
  }

  for (const refreshOutcome of ["success", 401, 403] as const) {
    for (const order of ["before", "after"] as const) {
      test(`a refresh ${refreshOutcome === "success" ? "succeeding" : `rejected with ${refreshOutcome}`} ${order} last-key removal leaves User A on the replacement`, async () => {
        const provider = await mountSignedIn(USER_A);
        const { gates, pendingDelete, pendingRefresh } = await startRacing(provider);
        const refreshReply = () =>
          refreshOutcome === "success" ? refreshed(USER_A) : unauthorized(refreshOutcome);

        if (order === "before") {
          gates.refresh.resolve(refreshReply());
          await pendingRefresh.catch(() => {});
          gates.removal.resolve(deletion(true, USER_A));
          await pendingDelete;
        } else {
          gates.removal.resolve(deletion(true, USER_A));
          await pendingDelete;
          const publishedAfterRemoval = provider.published.length;
          gates.refresh.resolve(refreshReply());
          await expect(pendingRefresh).rejects.toThrow();
          await settle();
          expect(provider.principalsSince(publishedAfterRemoval)).toEqual([]);
        }
        await settle();

        expect(readTransportV2Credentials(API_URL, "user")?.accessToken).toBe(
          userToken("access", USER_A, "replacement")
        );
        expect(provider.context.auth).toMatchObject({ loading: false, user: profile(USER_A) });
      });
    }
  }

  test("signing out before last-key removal returns keeps the provider signed out", async () => {
    const provider = await mountSignedIn(USER_A);
    const gate = deferred<Response>();
    respond = server(() => jsonResponse({}), { [DELETE_TARGET]: () => gate.promise });
    const pendingDelete = api.deletePasskey(PASSKEY_ID, "step-up-token");
    await untilSent(DELETE_TARGET);
    await provider.context.signOut();
    const publishedBefore = provider.published.length;

    gate.resolve(deletion(true, USER_A));

    await expect(pendingDelete).rejects.toThrow();
    await settle();
    expect(readTransportV2Credentials(API_URL, "user")).toBeNull();
    expect(provider.context.auth).toEqual({ loading: false, user: undefined });
    expect(provider.principalsSince(publishedBefore)).toEqual([]);
  });

  test("User B signing in while User A removes their session's key stays signed in", async () => {
    const provider = await mountSignedIn(USER_A);
    const gate = deferred<Response>();
    respond = server(() => jsonResponse({}), { [DELETE_TARGET]: () => gate.promise });
    const pendingDelete = api.deletePasskey(PASSKEY_ID, "step-up-token");
    await untilSent(DELETE_TARGET);
    await signInUserB(provider);
    const publishedBefore = provider.published.length;
    const invalidations = countInvalidations();

    gate.resolve(deletion(true));

    await expect(pendingDelete).rejects.toBeInstanceOf(TransportV2AuthorityChangedError);
    await settle();
    expectUserBKept(provider, publishedBefore);
    expect(invalidations()).toBe(0);
  });
});

describe("OpenSecretProvider sign-in", () => {
  const signIns = {
    "direct password loginV2": async () => {
      await api.loginV2("b@example.test", "password", CLIENT_ID);
    },
    "direct finishPasskeyLogin": async () => {
      respond = server(() => jsonResponse({}), { "/login/v2": passkeyChallenge });
      const challenge = await api.loginV2("b@example.test", "password", CLIENT_ID);
      if (challenge.status !== "passkey_required") throw new Error("expected a challenge");
      respond = server(() => jsonResponse({}), { "/login/v2/passkey/finish": passkeyLoginFinish });
      await api.finishPasskeyLogin(challenge, ASSERTION);
    }
  };

  for (const [name, signIn] of Object.entries(signIns)) {
    test(`a ${name} loads the new account into the provider once`, async () => {
      skipPasskeySessionCheck();
      const provider = mountProvider();
      await settle();
      provider.context.setApiKey(API_KEY);
      const publishedBefore = provider.published.length;
      respond = server(() => jsonResponse({}), { "/login/v2": passwordLoginV2 });

      await signIn();
      await settle();

      expect(provider.principalsSince(publishedBefore)).toEqual(["loading", USER_B]);
      expect(provider.context.apiKey).toBeUndefined();
    });
  }

  test("the provider's password loginV2 loads the account once", async () => {
    const provider = mountProvider();
    await settle();
    const publishedBefore = provider.published.length;
    respond = server(() => jsonResponse({}), { "/login/v2": passwordLoginV2 });

    const response = await provider.context.loginV2("b@example.test", "password");

    expect(response.status).toBe("authenticated");
    expect(provider.context.auth.user?.user.id).toBe(USER_B);
    expect(provider.principalsSince(publishedBefore)).toEqual(["loading", USER_B]);
  });

  test("the provider's passkey sign-in loads the account once it finishes", async () => {
    skipPasskeySessionCheck();
    const provider = mountProvider();
    await settle();
    const publishedBefore = provider.published.length;
    respond = server(() => jsonResponse({}), {
      "/login/v2": passkeyChallenge,
      "/login/v2/passkey/finish": passkeyLoginFinish
    });

    const challenge = await provider.context.loginV2("b@example.test", "password");
    if (challenge.status !== "passkey_required") throw new Error("expected a passkey challenge");
    expect(provider.principalsSince(publishedBefore)).toEqual([]);

    await provider.context.finishPasskeyLogin(challenge, ASSERTION);

    expect(provider.context.auth.user?.user.id).toBe(USER_B);
    expect(provider.principalsSince(publishedBefore)).toEqual(["loading", USER_B]);
  });

  const providerSignIns: [string, boolean, (provider: Provider) => Promise<unknown>][] = [
    ["signIn", false, (provider) => provider.context.signIn("b@example.test", "password")],
    ["loginV2", false, (provider) => provider.context.loginV2("b@example.test", "password")],
    [
      "finishPasskeyLogin",
      false,
      async (provider) => {
        respond = server(() => jsonResponse({}), { "/login/v2": passkeyChallenge });
        const challenge = await provider.context.loginV2("b@example.test", "password");
        if (challenge.status !== "passkey_required") throw new Error("expected a challenge");
        respond = server(() => jsonResponse({}), {
          "/login/v2/passkey/finish": passkeyLoginFinish
        });
        return provider.context.finishPasskeyLogin(challenge, ASSERTION);
      }
    ],
    ["a token-bearing reset from signed out", false, (provider) => reset(provider, destructive)],
    [
      "a token-bearing reset of the signed-in account",
      true,
      (provider) => reset(provider, destructive)
    ]
  ];
  for (const [name, startSignedIn, signIn] of providerSignIns) {
    test(`${name} fetches the signed-in profile once`, async () => {
      skipPasskeySessionCheck();
      const provider = startSignedIn ? await mountSignedIn(USER_B) : mountProvider();
      await settle();
      respond = server(() => candidateTokenReset(USER_B), { "/login/v2": passwordLoginV2 });
      const before = profileRequests();

      await signIn(provider);
      await settle();

      expect(profileRequests() - before).toBe(1);
      expect(provider.context.auth.user?.user.id).toBe(USER_B);
    });
  }
});
