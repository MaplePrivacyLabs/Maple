import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import { createContext, useContext, useState, type ReactElement, type ReactNode } from "react";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  Outlet,
  RouterProvider
} from "@tanstack/react-router";

import type { AppleAuthorization } from "./AppleAuthProvider";
import type {
  TurnstileHandle,
  TurnstileLoaderOptions,
  TurnstileRunResult
} from "@/services/turnstile";

class MemoryStorage implements Storage {
  private readonly values = new Map<string, string>();

  get length(): number {
    return this.values.size;
  }

  clear(): void {
    this.values.clear();
  }

  getItem(key: string): string | null {
    return this.values.get(key) ?? null;
  }

  key(index: number): string | null {
    return [...this.values.keys()][index] ?? null;
  }

  removeItem(key: string): void {
    this.values.delete(key);
  }

  setItem(key: string, value: string): void {
    this.values.set(key, value);
  }
}

interface FakeScript {
  async: boolean;
  parentNode: FakeHead | null;
  src: string;
  setAttribute(name: string, value: string): void;
}

interface FakeHead {
  querySelector(): null;
  appendChild(script: FakeScript): FakeScript;
  removeChild(script: FakeScript): FakeScript;
}

class FakeDocument extends EventTarget {
  readonly addedEventTypes: string[] = [];
  readonly head: FakeHead = {
    querySelector: () => null,
    appendChild: (script) => {
      script.parentNode = this.head;
      return script;
    },
    removeChild: (script) => {
      script.parentNode = null;
      return script;
    }
  };

  override addEventListener(
    type: string,
    callback: EventListenerOrEventListenerObject | null,
    options?: AddEventListenerOptions | boolean
  ): void {
    this.addedEventTypes.push(type);
    super.addEventListener(type, callback, options);
  }

  createElement(): FakeScript {
    return { async: false, parentNode: null, src: "", setAttribute: () => {} };
  }
}

interface SignInControl {
  reject(error: unknown): void;
  resolve(result: { authorization: AppleAuthorization }): void;
}

function appleEvent(type: "AppleIDSignInOnSuccess" | "AppleIDSignInOnFailure", detail: unknown) {
  const event = new Event(type);
  Object.defineProperty(event, "detail", { value: detail });
  return event;
}

let currentOpenSecret: Record<string, unknown>;
let currentAuthority: { principalId: string; revision: number; credentials: object };
let useMockAuthority = false;
const TestOpenSecretContext = createContext<Record<string, unknown> | null>(null);
const realOpenSecret = await import("@mapleai/sdk");
const originalReadNativeUserAuth = realOpenSecret.readNativeUserAuth;
mock.module("@mapleai/sdk", () => ({
  ...realOpenSecret,
  useOpenSecret: () => useContext(TestOpenSecretContext) ?? currentOpenSecret,
  readNativeUserAuth: (apiUrl: string) =>
    useMockAuthority ? currentAuthority : originalReadNativeUserAuth(apiUrl)
}));

const { initBillingService } = await import("@/billing/billingService");
const { AlertDestructive } = await import("./AlertDestructive");
const { AppleAuthProvider } = await import("./AppleAuthProvider");
const { RootRuntimeLayout } = await import("./RootRuntimeLayout");
const turnstileModule = await import("@/services/turnstile");
const { Route: callbackRoute } = await import("@/routes/auth.$provider.callback");
const { Route: desktopRoute } = await import("@/routes/desktop-auth");
const { Route: loginRoute } = await import("@/routes/login");
const { Route: signupRoute } = await import("@/routes/signup");

const originalGlobals = {
  document: Object.getOwnPropertyDescriptor(globalThis, "document"),
  localStorage: Object.getOwnPropertyDescriptor(globalThis, "localStorage"),
  sessionStorage: Object.getOwnPropertyDescriptor(globalThis, "sessionStorage"),
  window: Object.getOwnPropertyDescriptor(globalThis, "window"),
  scrollTo: Object.getOwnPropertyDescriptor(globalThis, "scrollTo")
};

function setGlobal(name: string, value: unknown): void {
  Object.defineProperty(globalThis, name, {
    configurable: true,
    value,
    writable: true
  });
}

function restoreGlobal(name: string, descriptor: PropertyDescriptor | undefined): void {
  if (descriptor) {
    Object.defineProperty(globalThis, name, descriptor);
  } else {
    Reflect.deleteProperty(globalThis, name);
  }
}

describe("AppleAuthProvider", () => {
  let documentTarget: FakeDocument;
  let renderer: ReactTestRenderer | null;
  let signInControls: SignInControl[];
  let initiateAppleAuth: ReturnType<typeof mock>;
  let handleAppleCallback: ReturnType<typeof mock>;
  let mintNativeHandoffGrant: ReturnType<typeof mock>;
  let onError: ReturnType<typeof mock>;
  let onSuccess: ReturnType<typeof mock>;
  let redirectAfterLogin: ReturnType<typeof mock>;
  let appleInit: ReturnType<typeof mock>;
  let appleSignIn: ReturnType<typeof mock>;
  let locationAssign: ReturnType<typeof mock>;
  let originalConsoleError: typeof console.error;

  beforeEach(() => {
    useMockAuthority = true;
    renderer = null;
    originalConsoleError = console.error;
    console.error = mock(() => {});
    documentTarget = new FakeDocument();
    signInControls = [];
    const states = ["state-one", "state-two", "state-three", "state-four"];
    const nonces = ["11", "22", "33", "44"].map((value) => value.repeat(32));

    initiateAppleAuth = mock(async () => ({
      auth_url: `https://appleid.apple.com/auth/authorize?client_id=cloud.opensecret.maple.services&nonce=${nonces.shift() ?? "55".repeat(32)}`,
      state: states.shift() ?? "unexpected-state"
    }));
    handleAppleCallback = mock(async () => {});
    mintNativeHandoffGrant = mock(async () => ({ grant: "aaa.bbb.ccc", expires_at: 42 }));
    onError = mock(() => {});
    onSuccess = mock(() => {});
    redirectAfterLogin = mock(() => {});
    appleInit = mock(() => {});
    appleSignIn = mock(
      () =>
        new Promise<{ authorization: AppleAuthorization }>((resolve, reject) => {
          signInControls.push({ resolve, reject });
        })
    );
    locationAssign = mock(() => {});

    currentAuthority = { principalId: "user-one", revision: 1, credentials: {} };
    currentOpenSecret = {
      auth: { user: { user: { id: "user-one", email: "alice@example.com" } } },
      apiUrl: "https://api.example.com",
      initiateAppleAuth,
      handleAppleCallback,
      mintNativeHandoffGrant
    };
    initBillingService(currentOpenSecret as never);

    const localStorage = new MemoryStorage();
    const sessionStorage = new MemoryStorage();
    const windowEvents = new EventTarget();
    const windowValue = {
      addEventListener: windowEvents.addEventListener.bind(windowEvents),
      removeEventListener: windowEvents.removeEventListener.bind(windowEvents),
      AppleID: {
        auth: {
          init: appleInit,
          signIn: appleSignIn
        }
      },
      localStorage,
      location: {
        href: "https://trymaple.ai/login",
        origin: "https://trymaple.ai",
        protocol: "https:",
        search: "",
        assign: locationAssign
      },
      sessionStorage
    };

    setGlobal(
      "scrollTo",
      mock(() => {})
    );
    setGlobal("document", documentTarget);
    setGlobal("localStorage", localStorage);
    setGlobal("sessionStorage", sessionStorage);
    setGlobal("window", windowValue);
  });

  afterEach(async () => {
    if (renderer) {
      await act(async () => renderer?.unmount());
    }
    restoreGlobal("scrollTo", originalGlobals.scrollTo);
    restoreGlobal("document", originalGlobals.document);
    restoreGlobal("localStorage", originalGlobals.localStorage);
    restoreGlobal("sessionStorage", originalGlobals.sessionStorage);
    restoreGlobal("window", originalGlobals.window);
    console.error = originalConsoleError;
    useMockAuthority = false;
  });

  async function startAttempt(): Promise<{ completion: Promise<void>; control: SignInControl }> {
    let completion: Promise<void> | undefined;
    await act(async () => {
      completion = renderer?.root.findByType("button").props.onClick();
      for (let index = 0; index < 5 && signInControls.length === 0; index += 1) {
        await Promise.resolve();
      }
    });

    const control = signInControls.shift();
    if (!completion || !control) throw new Error("Apple sign-in attempt did not start");
    return { completion, control };
  }

  function expectPending(pending: boolean): void {
    const button = renderer!.root.findByType("button");
    expect(button.props.disabled).toBe(pending);
    expect(button.props["aria-busy"]).toBe(pending);
    expect(button.children.includes("Signing in…")).toBe(pending);
    expect(
      button.findAllByType("svg").some((icon) => icon.props.className.includes("animate-spin"))
    ).toBe(pending);
  }

  test("shows pending from initiation through the closed popup's callback and navigation", async () => {
    let resolveInitiation!: (result: { auth_url: string; state: string }) => void;
    let resolveCallback!: () => void;
    initiateAppleAuth.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveInitiation = resolve;
        })
    );
    handleAppleCallback.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          resolveCallback = resolve;
        })
    );
    await act(async () => {
      renderer = create(
        <AppleAuthProvider onSuccess={onSuccess} redirectAfterLogin={redirectAfterLogin} />
      );
    });
    expectPending(false);

    let completion!: Promise<void>;
    await act(async () => {
      completion = renderer!.root.findByType("button").props.onClick();
    });
    expectPending(true);
    expect(appleSignIn).not.toHaveBeenCalled();

    await act(async () => {
      resolveInitiation({
        auth_url: `https://appleid.apple.com/auth/authorize?client_id=cloud.opensecret.maple.services&nonce=${"11".repeat(32)}`,
        state: "state-one"
      });
    });
    expectPending(true);
    expect(appleSignIn).toHaveBeenCalledTimes(1);

    await act(async () => {
      signInControls.shift()!.resolve({
        authorization: { code: "callback-code", state: "state-one" }
      });
    });
    expect(handleAppleCallback).toHaveBeenCalledTimes(1);
    expectPending(true);
    expect(redirectAfterLogin).not.toHaveBeenCalled();
    await act(async () => {
      await renderer!.root.findByType("button").props.onClick();
    });
    expect(initiateAppleAuth).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveCallback();
      await completion;
    });
    expect(onSuccess).toHaveBeenCalledTimes(1);
    expect(redirectAfterLogin).toHaveBeenCalledTimes(1);
    expectPending(true);
  });

  for (const origin of [
    "https://trymaple.ai",
    "https://app.maple.ai",
    "https://app-dev.trymaple.ai",
    "https://app-dev.maple.ai"
  ]) {
    test(`uses the same ${origin} callback for Apple initiation and popup`, async () => {
      Object.assign(window.location, { origin, href: `${origin}/login` });
      await act(async () => {
        renderer = create(<AppleAuthProvider onError={onError} />);
      });
      const attempt = await startAttempt();
      const callback = `${origin}/auth/apple/callback`;
      expect(initiateAppleAuth).toHaveBeenCalledWith("", callback);
      expect(appleInit.mock.calls[0]?.[0].redirectURI).toBe(callback);
      await act(async () => {
        attempt.control.reject({ error: "popup_closed_by_user" });
        await attempt.completion;
      });
    });
  }

  for (const clientId of [
    "cloud.opensecret.maple.services",
    "cloud.opensecret.maple.dev.services"
  ]) {
    test(`initializes the popup with the backend Services ID ${clientId}`, async () => {
      initiateAppleAuth.mockImplementationOnce(async () => ({
        auth_url: `https://appleid.apple.com/auth/authorize?client_id=${clientId}&nonce=${"11".repeat(32)}`,
        state: "state-one"
      }));
      await act(async () => {
        renderer = create(<AppleAuthProvider onError={onError} />);
      });
      const attempt = await startAttempt();
      expect(initiateAppleAuth).toHaveBeenCalledWith("", "https://trymaple.ai/auth/apple/callback");
      expect(appleInit).toHaveBeenCalledWith({
        clientId,
        scope: "name email",
        redirectURI: "https://trymaple.ai/auth/apple/callback",
        state: "state-one",
        nonce: "11".repeat(32),
        usePopup: true
      });
      await act(async () => {
        attempt.control.resolve({ authorization: { code: "fixture-code", state: "state-one" } });
        await attempt.completion;
      });
      expect(handleAppleCallback).toHaveBeenCalledWith("fixture-code", "state-one", "");
      expect(onError).not.toHaveBeenCalled();
    });
  }

  for (const [name, endpoint, query] of [
    ["HTTP provider", "http://appleid.apple.com/auth/authorize", "client_id=cloud.maple"],
    [
      "wrong provider",
      "https://appleid.apple.com.example.test/auth/authorize",
      "client_id=cloud.maple"
    ],
    ["credentials", "https://user:pass@appleid.apple.com/auth/authorize", "client_id=cloud.maple"],
    ["wrong port", "https://appleid.apple.com:8443/auth/authorize", "client_id=cloud.maple"],
    ["wrong path", "https://appleid.apple.com/auth/token", "client_id=cloud.maple"],
    ["missing client ID", "https://appleid.apple.com/auth/authorize", ""],
    ["empty client ID", "https://appleid.apple.com/auth/authorize", "client_id="],
    [
      "duplicate client IDs",
      "https://appleid.apple.com/auth/authorize",
      "client_id=cloud.maple&client_id=cloud.maple"
    ],
    ["malformed client ID", "https://appleid.apple.com/auth/authorize", "client_id=cloud%20maple"],
    ["fragment", "https://appleid.apple.com/auth/authorize", "client_id=cloud.maple#fragment"]
  ]) {
    test(`rejects ${name} before initializing or opening the Apple popup`, async () => {
      initiateAppleAuth.mockImplementationOnce(async () => ({
        auth_url: `${endpoint}?nonce=${"11".repeat(32)}&${query}`,
        state: "state-one"
      }));
      await act(async () => {
        renderer = create(<AppleAuthProvider onError={onError} />);
      });
      await act(async () => {
        await renderer?.root.findByType("button").props.onClick();
      });
      expect(onError).toHaveBeenCalledWith(
        new Error("Apple authorization response did not contain a valid client ID")
      );
      expect(appleInit).not.toHaveBeenCalled();
      expect(appleSignIn).not.toHaveBeenCalled();
      expect(handleAppleCallback).not.toHaveBeenCalled();
    });
  }

  test("uses only the signIn promise and retries with fresh state after cancellation or rejection", async () => {
    await act(async () => {
      renderer = create(
        <AppleAuthProvider
          inviteCode="invite-one"
          onError={onError}
          onSuccess={onSuccess}
          redirectAfterLogin={redirectAfterLogin}
          selectedPlan="pro"
        />
      );
    });

    expect(
      documentTarget.addedEventTypes.filter((type) => type.startsWith("AppleIDSignIn"))
    ).toEqual([]);

    const firstAttempt = await startAttempt();
    expectPending(true);
    await act(async () => {
      await renderer?.root.findByType("button").props.onClick();
    });
    expect(initiateAppleAuth).toHaveBeenCalledTimes(1);
    expect(appleSignIn).toHaveBeenCalledTimes(1);

    documentTarget.dispatchEvent(
      appleEvent("AppleIDSignInOnSuccess", {
        authorization: { code: "event-code", state: "state-one" }
      })
    );
    documentTarget.dispatchEvent(
      appleEvent("AppleIDSignInOnFailure", { error: "event-only-error" })
    );
    await Promise.resolve();

    expect(handleAppleCallback).toHaveBeenCalledTimes(0);
    expect(onError).toHaveBeenCalledTimes(0);

    await act(async () => {
      firstAttempt.control.reject({ error: "user_cancelled_authorize" });
      await firstAttempt.completion;
    });

    expect(onError).toHaveBeenCalledTimes(0);
    expect(handleAppleCallback).toHaveBeenCalledTimes(0);
    expectPending(false);

    const legacyCancellationAttempt = await startAttempt();
    expectPending(true);
    await act(async () => {
      legacyCancellationAttempt.control.reject({ error: "popup_closed_by_user" });
      await legacyCancellationAttempt.completion;
    });

    expect(onError).toHaveBeenCalledTimes(0);
    expect(handleAppleCallback).toHaveBeenCalledTimes(0);
    expectPending(false);

    const failedAttempt = await startAttempt();
    expectPending(true);
    await act(async () => {
      failedAttempt.control.reject({ error: "authorization_failed" });
      await failedAttempt.completion;
    });

    expect(onError).toHaveBeenCalledTimes(1);
    expect(onError.mock.calls[0]?.[0]).toEqual(new Error("authorization_failed"));
    expect(handleAppleCallback).toHaveBeenCalledTimes(0);
    expectPending(false);

    await act(async () => {
      renderer?.update(
        <AppleAuthProvider
          inviteCode="invite-two"
          onError={onError}
          onSuccess={onSuccess}
          redirectAfterLogin={redirectAfterLogin}
          selectedPlan="max"
        />
      );
    });

    const retry = await startAttempt();
    expectPending(true);
    documentTarget.dispatchEvent(
      appleEvent("AppleIDSignInOnSuccess", {
        authorization: { code: "promise-code", state: "state-two" }
      })
    );
    documentTarget.dispatchEvent(
      appleEvent("AppleIDSignInOnFailure", { error: "ignored-event-error" })
    );
    await Promise.resolve();
    expect(handleAppleCallback).toHaveBeenCalledTimes(0);
    expect(onError).toHaveBeenCalledTimes(1);

    await act(async () => {
      retry.control.resolve({
        authorization: { code: "promise-code", state: "state-four" }
      });
      await retry.completion;
    });

    expect(initiateAppleAuth).toHaveBeenCalledTimes(4);
    expect(initiateAppleAuth).toHaveBeenNthCalledWith(
      1,
      "invite-one",
      "https://trymaple.ai/auth/apple/callback"
    );
    expect(initiateAppleAuth).toHaveBeenNthCalledWith(
      2,
      "invite-one",
      "https://trymaple.ai/auth/apple/callback"
    );
    expect(initiateAppleAuth).toHaveBeenNthCalledWith(
      3,
      "invite-one",
      "https://trymaple.ai/auth/apple/callback"
    );
    expect(initiateAppleAuth).toHaveBeenNthCalledWith(
      4,
      "invite-two",
      "https://trymaple.ai/auth/apple/callback"
    );
    expect(appleInit).toHaveBeenCalledTimes(4);
    expect(appleInit.mock.calls[0]?.[0]).toMatchObject({
      nonce: "11".repeat(32),
      state: "state-one"
    });
    expect(appleInit.mock.calls[1]?.[0]).toMatchObject({
      nonce: "22".repeat(32),
      state: "state-two"
    });
    expect(appleInit.mock.calls[2]?.[0]).toMatchObject({
      nonce: "33".repeat(32),
      state: "state-three"
    });
    expect(appleInit.mock.calls[3]?.[0]).toMatchObject({
      nonce: "44".repeat(32),
      state: "state-four"
    });
    expect(handleAppleCallback).toHaveBeenCalledTimes(1);
    expect(handleAppleCallback).toHaveBeenCalledWith("promise-code", "state-four", "invite-two");
    expect(onError).toHaveBeenCalledTimes(1);
    expect(onSuccess).toHaveBeenCalledTimes(1);
    expect(redirectAfterLogin).toHaveBeenCalledTimes(1);
    expect(redirectAfterLogin).toHaveBeenCalledWith("max");
  });

  test("requires account approval before minting and keeps a manual Open Maple fallback", async () => {
    const { markTransportV2DesktopOAuth } = await import("@/services/desktopOAuthTransport");
    markTransportV2DesktopOAuth({
      provider: "apple",
      nativeSessionId: "01".repeat(16),
      nativeRequestId: "ab".repeat(16)
    });

    await act(async () => {
      renderer = create(<AppleAuthProvider onError={onError} />);
    });
    const attempt = await startAttempt();
    await act(async () => {
      attempt.control.resolve({
        authorization: { code: "native-code", state: "state-one" }
      });
      await attempt.completion;
    });

    expect(mintNativeHandoffGrant).not.toHaveBeenCalled();
    expect(JSON.stringify(renderer?.toJSON())).toContain("alice@example.com");
    await act(async () => {
      await renderer?.root
        .findAllByType("button")
        .find((button) => button.props.children === "Continue to Maple")
        ?.props.onClick();
    });
    expect(mintNativeHandoffGrant).toHaveBeenCalledWith("01".repeat(16), "ab".repeat(16));
    const fallback = renderer?.root
      .findAllByType("button")
      .find((button) => button.props.children === "Open Maple");
    expect(fallback?.props.children).toBe("Open Maple");
    act(() => fallback?.props.onClick());
    expect(window.location.href).toBe("cloud.opensecret.maple://auth?handoff_grant=aaa.bbb.ccc");
  });

  for (const action of ["cancel", "change account", "change target", "unmount"] as const) {
    test(`does not mint after ${action} at hosted confirmation`, async () => {
      const { markTransportV2DesktopOAuth } = await import("@/services/desktopOAuthTransport");
      markTransportV2DesktopOAuth({
        provider: "apple",
        nativeSessionId: "01".repeat(16),
        nativeRequestId: "ab".repeat(16)
      });
      await act(async () => {
        renderer = create(<AppleAuthProvider onError={onError} />);
      });
      const attempt = await startAttempt();
      await act(async () => {
        attempt.control.resolve({ authorization: { code: "native-code", state: "state-one" } });
        await attempt.completion;
      });
      const buttons = renderer!.root.findAllByType("button");
      const approve = buttons.find((button) => button.props.children === "Continue to Maple")!.props
        .onClick;
      await act(async () => {
        if (action === "cancel")
          buttons.find((button) => button.props.children === "Cancel")!.props.onClick();
        if (action === "change account")
          currentAuthority = { ...currentAuthority, revision: 2, principalId: "user-two" };
        if (action === "change target")
          markTransportV2DesktopOAuth({
            provider: "apple",
            nativeSessionId: "02".repeat(16),
            nativeRequestId: "cd".repeat(16)
          });
        if (action === "unmount") renderer!.unmount();
      });
      await act(async () => {
        await approve();
      });
      expect(mintNativeHandoffGrant).not.toHaveBeenCalled();
      expect(window.location.href).toBe("https://trymaple.ai/login");
    });
  }

  test("discards a late mint after cancelling the confirmation", async () => {
    const { markTransportV2DesktopOAuth } = await import("@/services/desktopOAuthTransport");
    markTransportV2DesktopOAuth({
      provider: "apple",
      nativeSessionId: "01".repeat(16),
      nativeRequestId: "ab".repeat(16)
    });
    let resolve!: (result: { grant: string }) => void;
    mintNativeHandoffGrant.mockImplementationOnce(
      () =>
        new Promise((done) => {
          resolve = done;
        })
    );
    await act(async () => {
      renderer = create(<AppleAuthProvider onError={onError} />);
    });
    const attempt = await startAttempt();
    await act(async () => {
      attempt.control.resolve({ authorization: { code: "native-code", state: "state-one" } });
      await attempt.completion;
    });
    let completion!: Promise<void>;
    await act(async () => {
      const approve = renderer!.root
        .findAllByType("button")
        .find((button) => button.props.children === "Continue to Maple")!.props.onClick;
      completion = approve();
      await approve();
    });
    expect(mintNativeHandoffGrant).toHaveBeenCalledTimes(1);
    await act(async () => {
      renderer!.root
        .findAllByType("button")
        .find((button) => button.props.children === "Cancel")!
        .props.onClick();
      resolve({ grant: "aaa.bbb.ccc" });
      await completion;
    });
    expect(window.location.href).toBe("https://trymaple.ai/login");
    expect(JSON.stringify(renderer?.toJSON())).not.toContain("Open Maple");
  });

  for (const provider of ["github", "google", "apple"] as const) {
    test(`${provider} redirect callback waits for hosted account approval`, async () => {
      const { markTransportV2DesktopOAuth } = await import("@/services/desktopOAuthTransport");
      markTransportV2DesktopOAuth({
        provider,
        nativeSessionId: "01".repeat(16),
        nativeRequestId: "ab".repeat(16)
      });
      let publish!: (value: Record<string, unknown>) => void;
      const confirmedAuth = currentOpenSecret.auth;
      currentOpenSecret.auth = { user: undefined };
      function SdkProvider({ children }: { children: ReactNode }) {
        const [value, setValue] = useState(currentOpenSecret);
        publish = setValue;
        return (
          <TestOpenSecretContext.Provider value={value}>{children}</TestOpenSecretContext.Provider>
        );
      }
      const callback = mock(async () => {
        await Promise.resolve();
        publish({ ...currentOpenSecret, auth: confirmedAuth });
      });
      currentOpenSecret.handleGitHubCallback = callback;
      currentOpenSecret.handleGoogleCallback = callback;
      currentOpenSecret.handleAppleCallback = callback;
      Object.assign(window.location, {
        search: "?code=provider-code&state=provider-state",
        pathname: `/auth/${provider}/callback`
      });
      const rootRoute = createRootRoute();
      const route = callbackRoute.update({
        getParentRoute: () => rootRoute,
        path: "/auth/$provider/callback"
      } as never);
      const router = createRouter({
        routeTree: rootRoute.addChildren([route]),
        history: createMemoryHistory({
          initialEntries: [`/auth/${provider}/callback?code=provider-code&state=provider-state`]
        })
      });
      await router.load();
      await act(async () => {
        renderer = create(
          <SdkProvider>
            <RouterProvider router={router} />
          </SdkProvider>
        );
      });
      expect(callback).toHaveBeenCalledWith("provider-code", "provider-state", "");
      expect(mintNativeHandoffGrant).not.toHaveBeenCalled();
      expect(JSON.stringify(renderer?.toJSON())).toContain("alice@example.com");
      await act(async () => {
        await renderer!.root
          .findAllByType("button")
          .find((button) => button.props.children === "Continue to Maple")!
          .props.onClick();
      });
      expect(mintNativeHandoffGrant).toHaveBeenCalledTimes(1);
      expect(window.location.href).toBe("cloud.opensecret.maple://auth?handoff_grant=aaa.bbb.ccc");
    });
  }

  for (const decision of ["approve", "cancel"] as const) {
    test(`Apple desktop confirmation survives authentication through the root layout and can ${decision}`, async () => {
      const { readTransportV2DesktopOAuth } = await import("@/services/desktopOAuthTransport");
      const confirmedAuth = currentOpenSecret.auth;
      currentOpenSecret.auth = { user: undefined };
      let publish!: (value: Record<string, unknown>) => void;
      handleAppleCallback.mockImplementation(async () => {
        await Promise.resolve();
        publish({ ...currentOpenSecret, auth: confirmedAuth });
      });
      function SdkProvider({ children }: { children: ReactNode }) {
        const [value, setValue] = useState(currentOpenSecret);
        publish = setValue;
        return (
          <TestOpenSecretContext.Provider value={value}>{children}</TestOpenSecretContext.Provider>
        );
      }
      function AuthRoot() {
        const value = useContext(TestOpenSecretContext)!;
        const auth = value.auth as { user?: { user: { id: string } } };
        return (
          <RootRuntimeLayout
            userId={auth.user?.user.id ?? null}
            pathname="/desktop-auth"
            authenticatedHome={null}
            accountScopedUi={null}
            routeContent={<Outlet />}
          />
        );
      }
      const rootRoute = createRootRoute({ component: AuthRoot });
      const route = desktopRoute.update({
        getParentRoute: () => rootRoute,
        path: "/desktop-auth"
      } as never);
      const router = createRouter({
        routeTree: rootRoute.addChildren([route]),
        history: createMemoryHistory({
          initialEntries: [
            `/desktop-auth?provider=apple&transport=v2&native_session_id=${"01".repeat(16)}&native_request_id=${"ab".repeat(16)}`
          ]
        })
      });
      await router.load();
      await act(async () => {
        renderer = create(
          <SdkProvider>
            <RouterProvider router={router} />
          </SdkProvider>
        );
      });
      const attempt = await startAttempt();
      await act(async () => {
        attempt.control.resolve({ authorization: { code: "native-code", state: "state-one" } });
        await attempt.completion;
      });
      expect(handleAppleCallback).toHaveBeenCalledTimes(1);
      expect(JSON.stringify(renderer?.toJSON())).toContain("alice@example.com");
      expect(readTransportV2DesktopOAuth()).not.toBeNull();
      expect(mintNativeHandoffGrant).not.toHaveBeenCalled();
      const approve = renderer!.root
        .findAllByType("button")
        .find((button) => button.props.children === "Continue to Maple")!.props.onClick;
      await act(async () => {
        if (decision === "approve") {
          await approve();
        } else {
          renderer!.root
            .findAllByType("button")
            .find((button) => button.props.children === "Cancel")!
            .props.onClick();
        }
        await approve();
      });
      expect(readTransportV2DesktopOAuth()).toBeNull();
      await act(async () => {
        publish({ ...currentOpenSecret, auth: confirmedAuth });
      });
      expect(readTransportV2DesktopOAuth()).toBeNull();
      if (decision === "approve") {
        expect(mintNativeHandoffGrant).toHaveBeenCalledTimes(1);
        expect(mintNativeHandoffGrant).toHaveBeenCalledWith("01".repeat(16), "ab".repeat(16));
        expect(window.location.href).toBe(
          "cloud.opensecret.maple://auth?handoff_grant=aaa.bbb.ccc"
        );
      } else {
        expect(mintNativeHandoffGrant).not.toHaveBeenCalled();
        expect(window.location.href).toBe("https://trymaple.ai/login");
      }
    });
  }

  for (const origin of ["https://trymaple.ai", "https://app-dev.maple.ai"]) {
    for (const provider of ["github", "google"] as const) {
      for (const path of ["/login", "/signup", "/desktop-auth"] as const) {
        test(`${path} initiates ${provider} on ${origin}`, async () => {
          Object.assign(window.location, { origin, href: `${origin}${path}` });
          currentOpenSecret.auth = { loading: false, user: undefined };
          const initiate = mock(async () => ({ auth_url: "https://provider.example/authorize" }));
          currentOpenSecret[provider === "github" ? "initiateGitHubAuth" : "initiateGoogleAuth"] =
            initiate;
          const rootRoute = createRootRoute();
          const sourceRoute =
            path === "/login" ? loginRoute : path === "/signup" ? signupRoute : desktopRoute;
          const route = sourceRoute.update({ getParentRoute: () => rootRoute, path } as never);
          const search =
            path === "/desktop-auth"
              ? `?provider=${provider}&transport=v2&native_session_id=${"01".repeat(16)}&native_request_id=${"ab".repeat(16)}`
              : "?next=%2Fsettings%2Fapi%3Ftab%3Dkeys%23balance";
          const router = createRouter({
            routeTree: rootRoute.addChildren([route]),
            history: createMemoryHistory({ initialEntries: [`${path}${search}`] })
          });
          await router.load();
          await act(async () => {
            renderer = create(<RouterProvider router={router} />);
          });
          if (path !== "/desktop-auth") {
            const name = provider === "github" ? "GitHub" : "Google";
            const button = renderer!.root
              .findAllByType("button")
              .find((button) =>
                button.children.some((child) => typeof child === "string" && child.includes(name))
              );
            expect(button).toBeDefined();
            await act(async () => {
              await button!.props.onClick();
            });
            expect(sessionStorage.getItem("post_auth_redirect")).toBe(
              "/settings/api?tab=keys#balance"
            );
          }
          expect(initiate).toHaveBeenCalledTimes(1);
          expect(initiate).toHaveBeenCalledWith("", `${origin}/auth/${provider}/callback`);
          expect(window.location.href).toBe("https://provider.example/authorize");
        });
      }
    }
  }

  for (const outcome of ["resolve", "reject"] as const) {
    test(`ignores a replaced desktop initiation's late ${outcome}`, async () => {
      const controls: Array<{
        resolve(value: { auth_url: string }): void;
        reject(error: Error): void;
      }> = [];
      const initiateGoogleAuth = mock(
        () =>
          new Promise<{ auth_url: string }>((resolve, reject) => {
            controls.push({ resolve, reject });
          })
      );
      currentOpenSecret.initiateGoogleAuth = initiateGoogleAuth;
      const rootRoute = createRootRoute();
      const route = desktopRoute.update({
        getParentRoute: () => rootRoute,
        path: "/desktop-auth"
      } as never);
      const router = createRouter({
        routeTree: rootRoute.addChildren([route]),
        history: createMemoryHistory({
          initialEntries: [
            `/desktop-auth?provider=google&transport=v2&native_session_id=${"01".repeat(16)}&native_request_id=${"ab".repeat(16)}`
          ]
        })
      });
      await router.load();
      await act(async () => {
        renderer = create(<RouterProvider router={router} />);
      });
      expect(initiateGoogleAuth).toHaveBeenCalledTimes(1);
      await act(async () => {
        await router.navigate({
          to: "/desktop-auth",
          search: {
            provider: "google",
            transport: "v2",
            native_session_id: "02".repeat(16),
            native_request_id: "cd".repeat(16)
          }
        });
      });
      expect(initiateGoogleAuth).toHaveBeenCalledTimes(2);
      await act(async () => {
        if (outcome === "resolve")
          controls[0]!.resolve({ auth_url: "https://example.com/old-oauth" });
        else controls[0]!.reject(new Error("old initiation failed"));
      });
      expect(window.location.href).toBe("https://trymaple.ai/login");
      expect(router.state.location.pathname).toBe("/desktop-auth");
      expect(router.state.location.search.native_request_id).toBe("cd".repeat(16));
    });
  }

  test("ignores an Apple popup rejection after its target was replaced", async () => {
    const { markTransportV2DesktopOAuth, readTransportV2DesktopOAuth } =
      await import("@/services/desktopOAuthTransport");
    markTransportV2DesktopOAuth({
      provider: "apple",
      nativeSessionId: "01".repeat(16),
      nativeRequestId: "ab".repeat(16)
    });
    await act(async () => {
      renderer = create(<AppleAuthProvider onError={onError} />);
    });
    const attempt = await startAttempt();
    const replacement = {
      provider: "apple" as const,
      nativeSessionId: "02".repeat(16),
      nativeRequestId: "cd".repeat(16)
    };
    markTransportV2DesktopOAuth(replacement);
    await act(async () => {
      attempt.control.reject(new Error("old popup failed"));
      await attempt.completion;
    });
    expect(onError).not.toHaveBeenCalled();
    expect(handleAppleCallback).not.toHaveBeenCalled();
    expect(mintNativeHandoffGrant).not.toHaveBeenCalled();
    expect(readTransportV2DesktopOAuth()).toMatchObject(replacement);
  });

  for (const [name, authUrl] of [
    ["a malformed authorization URL", "not a URL"],
    ["a missing nonce", "https://appleid.apple.com/auth/authorize"],
    ["an empty nonce", "https://appleid.apple.com/auth/authorize?nonce="],
    [
      "duplicate nonces",
      `https://appleid.apple.com/auth/authorize?nonce=${"11".repeat(32)}&nonce=${"22".repeat(32)}`
    ],
    ["a noncanonical nonce", "https://appleid.apple.com/auth/authorize?nonce=ABCDEF"]
  ] as const) {
    test(`fails closed when initiation returns ${name}`, async () => {
      initiateAppleAuth.mockImplementationOnce(async () => ({
        auth_url: authUrl,
        state: "state-one"
      }));

      await act(async () => {
        renderer = create(<AppleAuthProvider onError={onError} />);
      });
      await act(async () => {
        await renderer?.root.findByType("button").props.onClick();
      });

      expect(onError).toHaveBeenCalledTimes(1);
      expect(onError.mock.calls[0]?.[0]).toEqual(
        new Error("Apple authorization response did not contain a valid nonce")
      );
      expect(appleInit).not.toHaveBeenCalled();
      expect(appleSignIn).not.toHaveBeenCalled();
      expect(handleAppleCallback).not.toHaveBeenCalled();
    });
  }

  describe("Turnstile verification", () => {
    type StubLoaderHandle = TurnstileHandle & {
      run: ReturnType<typeof mock>;
      reset: ReturnType<typeof mock>;
      dispose: ReturnType<typeof mock>;
    };

    const SIGNUP_VERIFICATION_FAILED_MESSAGE = "We couldn't verify this sign-up. Please try again.";
    const SIGNUP_VERIFICATION_UNAVAILABLE_MESSAGE =
      "Sign-up verification is temporarily unavailable. Please try again in a few minutes.";

    let loaderCalls: Array<{ container: unknown; options: TurnstileLoaderOptions }>;
    let loaderHandles: StubLoaderHandle[];
    let loaderFactory: (container: unknown, options: TurnstileLoaderOptions) => StubLoaderHandle;
    let loaderSpy: { mockRestore(): void } | null = null;

    function createImmediateHandle(
      result: TurnstileRunResult,
      addedScript: boolean
    ): StubLoaderHandle {
      return {
        run: mock(() => Promise.resolve(result)),
        reset: mock(() => {}),
        dispose: mock(() => {}),
        addedScript
      };
    }

    beforeEach(() => {
      loaderCalls = [];
      loaderHandles = [];
      loaderFactory = () => createImmediateHandle({ token: "apple-token", status: "ok" }, true);
      loaderSpy = spyOn(turnstileModule, "createTurnstileLoader").mockImplementation(
        (container, options) => {
          const handle = loaderFactory(container, options);
          loaderCalls.push({ container, options });
          loaderHandles.push(handle);
          return handle;
        }
      );
    });

    afterEach(() => {
      loaderSpy?.mockRestore();
      loaderSpy = null;
    });

    function renderWithContainer(element: ReactElement): Promise<void> {
      return act(async () => {
        renderer = create(element, {
          createNodeMock: (element) =>
            element.type === "canvas" ? { getContext: () => null } : { host: element.type }
        });
      });
    }

    test("creates the loader only after signIn resolves, passes options to the SDK, and does a full load on script-loaded success", async () => {
      await renderWithContainer(
        <AppleAuthProvider
          onSuccess={onSuccess}
          onError={onError}
          redirectAfterLogin={redirectAfterLogin}
          selectedPlan="pro"
        />
      );

      expect(loaderCalls).toHaveLength(0);

      const attempt = await startAttempt();
      expect(loaderCalls).toHaveLength(0);

      await act(async () => {
        attempt.control.resolve({ authorization: { code: "apple-code", state: "state-one" } });
        await attempt.completion;
      });

      expect(loaderCalls).toHaveLength(1);
      expect(loaderCalls[0].options).toEqual({
        action: "oauth_callback",
        execution: "render"
      });
      expect(loaderCalls[0].container).toBeDefined();
      expect(handleAppleCallback).toHaveBeenCalledTimes(1);
      expect(handleAppleCallback).toHaveBeenCalledWith("apple-code", "state-one", "", {
        turnstileToken: "apple-token",
        turnstileClientStatus: "ok"
      });
      expect(loaderHandles[0].dispose).toHaveBeenCalledTimes(1);
      expect(onSuccess).toHaveBeenCalledTimes(1);
      expect(locationAssign).toHaveBeenCalledWith("/pricing?selected_plan=pro");
      expect(redirectAfterLogin).not.toHaveBeenCalled();
    });

    test("full-loads to the safe next redirect when no plan is selected", async () => {
      Object.assign(window.location, {
        href: "https://trymaple.ai/login?next=%2Fsettings%2Fapi%3Ftab%3Dkeys",
        search: "?next=%2Fsettings%2Fapi%3Ftab%3Dkeys"
      });
      await renderWithContainer(
        <AppleAuthProvider
          onSuccess={onSuccess}
          onError={onError}
          redirectAfterLogin={redirectAfterLogin}
        />
      );

      const attempt = await startAttempt();
      await act(async () => {
        attempt.control.resolve({ authorization: { code: "apple-code", state: "state-one" } });
        await attempt.completion;
      });

      expect(locationAssign).toHaveBeenCalledWith("/settings/api?tab=keys");
      expect(redirectAfterLogin).not.toHaveBeenCalled();
    });

    test("still calls handleAppleCallback with the status when the loader resolves without a token", async () => {
      loaderFactory = () => createImmediateHandle({ status: "timeout" }, true);
      await renderWithContainer(
        <AppleAuthProvider
          onSuccess={onSuccess}
          onError={onError}
          redirectAfterLogin={redirectAfterLogin}
        />
      );

      const attempt = await startAttempt();
      await act(async () => {
        attempt.control.resolve({ authorization: { code: "apple-code", state: "state-one" } });
        await attempt.completion;
      });

      expect(handleAppleCallback).toHaveBeenCalledWith("apple-code", "state-one", "", {
        turnstileToken: undefined,
        turnstileClientStatus: "timeout"
      });
      expect(locationAssign).toHaveBeenCalledWith("/");
    });

    test("without a site key omits options and keeps redirectAfterLogin", async () => {
      loaderFactory = () => createImmediateHandle({ status: "not_configured" }, false);
      await renderWithContainer(
        <AppleAuthProvider
          onSuccess={onSuccess}
          onError={onError}
          redirectAfterLogin={redirectAfterLogin}
          selectedPlan="pro"
        />
      );

      const attempt = await startAttempt();
      await act(async () => {
        attempt.control.resolve({ authorization: { code: "apple-code", state: "state-one" } });
        await attempt.completion;
      });

      expect(handleAppleCallback).toHaveBeenCalledWith("apple-code", "state-one", "");
      expect(locationAssign).not.toHaveBeenCalled();
      expect(redirectAfterLogin).toHaveBeenCalledWith("pro");
    });

    test("cancelling the popup creates no widget, and retrying after a failure disposes the first loader", async () => {
      handleAppleCallback.mockImplementationOnce(async () => {
        throw Object.assign(new Error(SIGNUP_VERIFICATION_FAILED_MESSAGE), {
          status: 403,
          code: "signup_verification_failed"
        });
      });

      await renderWithContainer(
        <AppleAuthProvider
          onSuccess={onSuccess}
          onError={onError}
          redirectAfterLogin={redirectAfterLogin}
        />
      );

      const cancelled = await startAttempt();
      await act(async () => {
        cancelled.control.reject({ error: "user_cancelled_authorize" });
        await cancelled.completion;
      });
      expect(loaderCalls).toHaveLength(0);
      expect(onError).not.toHaveBeenCalled();

      const failed = await startAttempt();
      await act(async () => {
        failed.control.resolve({ authorization: { code: "code-one", state: "state-two" } });
        await failed.completion;
      });
      expect(loaderHandles).toHaveLength(1);
      expect(loaderHandles[0].dispose).toHaveBeenCalledTimes(1);
      expect(onError).toHaveBeenCalledTimes(1);
      expectPending(false);

      const retry = await startAttempt();
      await act(async () => {
        retry.control.resolve({ authorization: { code: "code-two", state: "state-three" } });
        await retry.completion;
      });
      expect(loaderHandles).toHaveLength(2);
      expect(loaderHandles[0].dispose).toHaveBeenCalledTimes(1);
      expect(loaderHandles[1].dispose).toHaveBeenCalledTimes(1);
      expect(handleAppleCallback).toHaveBeenCalledTimes(2);
      expect(locationAssign).toHaveBeenCalledWith("/");
    });

    test("disposes an active loader and skips handleAppleCallback if unmounted while waiting on the widget", async () => {
      let resolveWidget!: (result: TurnstileRunResult) => void;
      loaderFactory = () => ({
        run: mock(
          () =>
            new Promise<TurnstileRunResult>((resolve) => {
              resolveWidget = resolve;
            })
        ),
        reset: mock(() => {}),
        dispose: mock(() => {
          resolveWidget({ status: "widget_error" });
        }),
        addedScript: true
      });

      await renderWithContainer(<AppleAuthProvider onError={onError} />);
      const attempt = await startAttempt();

      await act(async () => {
        attempt.control.resolve({ authorization: { code: "apple-code", state: "state-one" } });
        await Promise.resolve();
      });
      expect(loaderHandles).toHaveLength(1);
      expect(handleAppleCallback).not.toHaveBeenCalled();

      await act(async () => {
        renderer?.unmount();
        renderer = null;
        await attempt.completion;
      });

      expect(loaderHandles[0].dispose).toHaveBeenCalledTimes(1);
      expect(handleAppleCallback).not.toHaveBeenCalled();
    });

    for (const [label, status, code, message] of [
      [
        "verification failed",
        403,
        "signup_verification_failed",
        SIGNUP_VERIFICATION_FAILED_MESSAGE
      ],
      [
        "verification unavailable",
        503,
        "signup_verification_unavailable",
        SIGNUP_VERIFICATION_UNAVAILABLE_MESSAGE
      ]
    ] as const) {
      test(`displays the SDK's ${label} message on the signup page and allows starting over`, async () => {
        currentOpenSecret.auth = { loading: false, user: undefined };
        handleAppleCallback.mockImplementationOnce(async () => {
          throw Object.assign(new Error(message), { status, code });
        });

        const rootRoute = createRootRoute();
        const route = signupRoute.update({
          getParentRoute: () => rootRoute,
          path: "/signup"
        } as never);
        const router = createRouter({
          routeTree: rootRoute.addChildren([route]),
          history: createMemoryHistory({ initialEntries: ["/signup"] })
        });
        await router.load();
        await renderWithContainer(<RouterProvider router={router} />);

        const appleButton = renderer!.root
          .findAllByType("button")
          .find((button) =>
            button.children.some(
              (child) => typeof child === "string" && child.includes("Sign up with Apple")
            )
          );
        expect(appleButton).toBeDefined();

        let completion!: Promise<void>;
        await act(async () => {
          completion = appleButton!.props.onClick();
          for (let index = 0; index < 5 && signInControls.length === 0; index += 1) {
            await Promise.resolve();
          }
        });
        await act(async () => {
          signInControls.shift()!.resolve({
            authorization: { code: "apple-code", state: "state-one" }
          });
          await completion;
        });

        expect(renderer!.root.findByType(AlertDestructive).props.description).toBe(message);
        const retryButton = renderer!.root
          .findAllByType("button")
          .find((button) =>
            button.children.some(
              (child) => typeof child === "string" && child.includes("Sign up with Apple")
            )
          );
        expect(retryButton?.props.disabled).toBe(false);
      });
    }
  });
});
