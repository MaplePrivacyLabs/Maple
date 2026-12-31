import { afterEach, beforeEach, describe, expect, jest, mock, spyOn, test } from "bun:test";
import { act as reactAct, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider
} from "@tanstack/react-router";

import type {
  TurnstileHandle,
  TurnstileLoaderOptions,
  TurnstileRunResult
} from "@/services/turnstile";

const turnstileModule = await import("@/services/turnstile");
const platformModule = await import("@/utils/platform");
const sdk = await import("@mapleai/sdk");
const { initBillingService } = await import("@/billing/billingService");
const { initReferralsService } = await import("@/services/referralsService");
const { AlertDestructive } = await import("@/components/AlertDestructive");
const { Route: callbackRoute } = await import("@/routes/auth.$provider.callback");

const SITE_KEY = "site-key-fixture";
const REDIRECT_DELAY_MS = 2_000;
const SIGNUP_VERIFICATION_FAILED_MESSAGE = "We couldn't verify this sign-up. Please try again.";
const SIGNUP_VERIFICATION_UNAVAILABLE_MESSAGE =
  "Sign-up verification is temporarily unavailable. Please try again in a few minutes.";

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

/**
 * Minimal DOM host for exercising React 18's real StrictMode double-effect
 * cycle through react-dom/client (react-test-renderer does not run StrictMode
 * effect cleanup/remount).
 */
class MinimalDomNode {
  readonly nodeType: number;
  readonly nodeName: string;
  readonly tagName: string;
  readonly namespaceURI = "http://www.w3.org/1999/xhtml";
  readonly children: MinimalDomNode[] = [];
  readonly style: Record<string, string> = {};
  parentNode: MinimalDomNode | null = null;
  readonly ownerDocument: MinimalDomDocument;
  textContent = "";
  nodeValue = "";

  constructor(ownerDocument: MinimalDomDocument, nodeType: number, name: string) {
    this.ownerDocument = ownerDocument;
    this.nodeType = nodeType;
    this.nodeName = name;
    this.tagName = name;
  }

  get childNodes(): MinimalDomNode[] {
    return this.children;
  }

  get firstChild(): MinimalDomNode | null {
    return this.children[0] ?? null;
  }

  appendChild(child: MinimalDomNode): MinimalDomNode {
    if (child.parentNode) {
      child.parentNode.removeChild(child);
    }
    child.parentNode = this;
    this.children.push(child);
    return child;
  }

  insertBefore(child: MinimalDomNode, reference: MinimalDomNode | null): MinimalDomNode {
    if (!reference) {
      return this.appendChild(child);
    }
    if (child.parentNode) {
      child.parentNode.removeChild(child);
    }
    child.parentNode = this;
    const index = this.children.indexOf(reference);
    this.children.splice(index >= 0 ? index : this.children.length, 0, child);
    return child;
  }

  removeChild(child: MinimalDomNode): MinimalDomNode {
    const index = this.children.indexOf(child);
    if (index >= 0) {
      this.children.splice(index, 1);
    }
    child.parentNode = null;
    return child;
  }

  setAttribute(): void {}
  removeAttribute(): void {}
  setAttributeNS(): void {}
  addEventListener(): void {}
  removeEventListener(): void {}
}

class MinimalDomDocument {
  readonly nodeType = 9;
  readonly documentElement: MinimalDomNode;
  readonly body: MinimalDomNode;
  defaultView: unknown = null;

  constructor() {
    this.documentElement = new MinimalDomNode(this, 1, "HTML");
    this.body = new MinimalDomNode(this, 1, "BODY");
  }

  createElement(tag: string): MinimalDomNode {
    return new MinimalDomNode(this, 1, tag.toUpperCase());
  }

  createElementNS(_namespace: string, tag: string): MinimalDomNode {
    return new MinimalDomNode(this, 1, tag.toUpperCase());
  }

  createTextNode(text: string): MinimalDomNode {
    const node = new MinimalDomNode(this, 3, "#text");
    node.nodeValue = text;
    return node;
  }

  addEventListener(): void {}
  removeEventListener(): void {}
}

type StubLoaderHandle = TurnstileHandle & {
  run: ReturnType<typeof mock>;
  reset: ReturnType<typeof mock>;
  dispose: ReturnType<typeof mock>;
};

const originalGlobals = {
  document: Object.getOwnPropertyDescriptor(globalThis, "document"),
  HTMLElement: Object.getOwnPropertyDescriptor(globalThis, "HTMLElement"),
  IS_REACT_ACT_ENVIRONMENT: Object.getOwnPropertyDescriptor(globalThis, "IS_REACT_ACT_ENVIRONMENT"),
  localStorage: Object.getOwnPropertyDescriptor(globalThis, "localStorage"),
  scrollTo: Object.getOwnPropertyDescriptor(globalThis, "scrollTo"),
  sessionStorage: Object.getOwnPropertyDescriptor(globalThis, "sessionStorage"),
  window: Object.getOwnPropertyDescriptor(globalThis, "window")
};

const originalSiteKey = process.env.VITE_TURNSTILE_SITE_KEY;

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

function createSdkError(message: string, status: number, code: string): Error {
  return Object.assign(new Error(message), { status, code });
}

let currentOpenSecret: Record<string, unknown>;
let handleGitHubCallback: ReturnType<typeof mock>;
let handleGoogleCallback: ReturnType<typeof mock>;
let handleAppleCallback: ReturnType<typeof mock>;
let locationAssign: ReturnType<typeof mock>;
let replaceState: ReturnType<typeof mock>;
let windowLocation: {
  href: string;
  origin: string;
  protocol: string;
  pathname: string;
  search: string;
  hash: string;
  assign: ReturnType<typeof mock>;
};
let renderer: ReactTestRenderer | null = null;
let domRoot: ReturnType<typeof createRoot> | null = null;
let originalConsoleError: typeof console.error;
let eventLog: string[];
let searchAtLoaderCreation: string[];
let loaderCalls: Array<{ container: unknown; options: TurnstileLoaderOptions }>;
let loaderHandles: StubLoaderHandle[];
let loaderFactory: (container: unknown, options: TurnstileLoaderOptions) => StubLoaderHandle;
const moduleSpies: Array<{ mockRestore(): void }> = [];

function createImmediateHandle(result: TurnstileRunResult, addedScript: boolean): StubLoaderHandle {
  return {
    run: mock(() => Promise.resolve(result)),
    reset: mock(() => {}),
    dispose: mock(() => {}),
    addedScript
  };
}

/**
 * Mirrors the real loader's dispose behavior: a pending run() resolves with
 * widget_error if disposed before its own token arrives.
 */
function createControllableHandle(addedScript: boolean): {
  handle: StubLoaderHandle;
  resolveRun: (result: TurnstileRunResult) => void;
} {
  let settled = false;
  let resolvePromise: ((result: TurnstileRunResult) => void) | null = null;
  let queuedResult: TurnstileRunResult | null = null;

  const finish = (result: TurnstileRunResult) => {
    if (settled) {
      return;
    }
    settled = true;
    if (resolvePromise) {
      resolvePromise(result);
    } else {
      queuedResult = result;
    }
  };

  const handle: StubLoaderHandle = {
    run: mock(
      () =>
        new Promise<TurnstileRunResult>((resolve) => {
          if (queuedResult) {
            resolve(queuedResult);
          } else {
            resolvePromise = resolve;
          }
        })
    ),
    reset: mock(() => {}),
    dispose: mock(() => {
      finish({ status: "widget_error" });
    }),
    addedScript
  };

  return { handle, resolveRun: finish };
}

beforeEach(() => {
  originalConsoleError = console.error;
  console.error = mock(() => {});
  renderer = null;
  eventLog = [];
  searchAtLoaderCreation = [];
  loaderCalls = [];
  loaderHandles = [];
  process.env.VITE_TURNSTILE_SITE_KEY = SITE_KEY;

  handleGitHubCallback = mock(async () => {});
  handleGoogleCallback = mock(async () => {});
  handleAppleCallback = mock(async () => {});
  locationAssign = mock(() => {});

  windowLocation = {
    href: "https://app.maple.ai/auth/google/callback?code=provider-code&state=provider-state",
    origin: "https://app.maple.ai",
    protocol: "https:",
    pathname: "/auth/google/callback",
    search: "?code=provider-code&state=provider-state",
    hash: "",
    assign: locationAssign
  };

  replaceState = mock((_state: unknown, _unused: string, url?: string | URL | null) => {
    eventLog.push("replaceState");
    if (typeof url === "string") {
      const parsed = new URL(url, windowLocation.origin);
      windowLocation.pathname = parsed.pathname;
      windowLocation.search = parsed.search;
      windowLocation.hash = parsed.hash;
      windowLocation.href = parsed.toString();
    }
  });

  currentOpenSecret = {
    auth: { user: undefined },
    handleGitHubCallback,
    handleGoogleCallback,
    handleAppleCallback
  };
  initBillingService(currentOpenSecret as never);
  initReferralsService(currentOpenSecret as never);

  loaderFactory = () => createImmediateHandle({ token: "token-one", status: "ok" }, true);

  moduleSpies.splice(0).forEach((spy) => spy.mockRestore());
  moduleSpies.push(
    spyOn(sdk, "useOpenSecret").mockImplementation(() => currentOpenSecret as never),
    spyOn(platformModule, "isTauri").mockImplementation(() => false),
    spyOn(turnstileModule, "createTurnstileLoader").mockImplementation((container, options) => {
      eventLog.push("createTurnstileLoader");
      searchAtLoaderCreation.push(windowLocation.search);
      const handle = loaderFactory(container, options);
      loaderCalls.push({ container, options });
      loaderHandles.push(handle);
      return handle;
    })
  );

  const localStorage = new MemoryStorage();
  const sessionStorage = new MemoryStorage();
  const domDocument = new MinimalDomDocument();
  const windowValue = {
    document: domDocument,
    event: undefined,
    HTMLIFrameElement: class HTMLIFrameElement {},
    addEventListener: () => {},
    removeEventListener: () => {},
    history: {
      state: { routerKey: "initial" },
      replaceState
    },
    location: windowLocation,
    localStorage,
    sessionStorage
  };
  domDocument.defaultView = windowValue;

  setGlobal("document", domDocument);
  setGlobal("HTMLElement", MinimalDomNode);
  setGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  setGlobal("localStorage", localStorage);
  setGlobal(
    "scrollTo",
    mock(() => {})
  );
  setGlobal("sessionStorage", sessionStorage);
  setGlobal("window", windowValue);
});

afterEach(async () => {
  jest.useRealTimers();
  if (domRoot) {
    const activeRoot = domRoot;
    domRoot = null;
    await reactAct(async () => activeRoot.unmount());
  }
  if (renderer) {
    await act(async () => renderer?.unmount());
  }
  restoreGlobal("document", originalGlobals.document);
  restoreGlobal("HTMLElement", originalGlobals.HTMLElement);
  restoreGlobal("IS_REACT_ACT_ENVIRONMENT", originalGlobals.IS_REACT_ACT_ENVIRONMENT);
  restoreGlobal("localStorage", originalGlobals.localStorage);
  restoreGlobal("scrollTo", originalGlobals.scrollTo);
  restoreGlobal("sessionStorage", originalGlobals.sessionStorage);
  restoreGlobal("window", originalGlobals.window);
  moduleSpies.splice(0).forEach((spy) => spy.mockRestore());
  if (originalSiteKey === undefined) {
    delete process.env.VITE_TURNSTILE_SITE_KEY;
  } else {
    process.env.VITE_TURNSTILE_SITE_KEY = originalSiteKey;
  }
  console.error = originalConsoleError;
});

function buildCallbackRouter(provider: "github" | "google" | "apple", search: string) {
  windowLocation.pathname = `/auth/${provider}/callback`;
  windowLocation.search = search;
  windowLocation.hash = "";
  windowLocation.href = `${windowLocation.origin}${windowLocation.pathname}${search}`;

  const rootRoute = createRootRoute();
  const homeRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/",
    component: () => null
  });
  const pricingRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/pricing",
    component: () => null
  });
  const settingsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/settings/api",
    component: () => null
  });
  const route = callbackRoute.update({
    getParentRoute: () => rootRoute,
    path: "/auth/$provider/callback"
  } as never);
  return createRouter({
    routeTree: rootRoute.addChildren([homeRoute, pricingRoute, settingsRoute, route]),
    history: createMemoryHistory({
      initialEntries: [`/auth/${provider}/callback${search}`]
    })
  });
}

async function renderCallbackRoute(
  provider: "github" | "google" | "apple",
  { search = "?code=provider-code&state=provider-state" }: { search?: string } = {}
) {
  const router = buildCallbackRouter(provider, search);
  await router.load();

  let view!: ReactTestRenderer;
  await act(async () => {
    view = create(<RouterProvider router={router} />, {
      // Host-element refs receive whatever this returns; null by default.
      createNodeMock: (element) => ({ host: element.type })
    });
  });
  renderer = view;
  return { router, renderer: view };
}

async function renderCallbackRouteInStrictMode(
  provider: "github" | "google" | "apple",
  { search = "?code=provider-code&state=provider-state" }: { search?: string } = {}
) {
  const router = buildCallbackRouter(provider, search);
  await router.load();

  const container = document.createElement("div");
  const root = createRoot(container as unknown as HTMLElement);
  domRoot = root;
  await reactAct(async () => {
    root.render(
      <StrictMode>
        <RouterProvider router={router} />
      </StrictMode>
    );
  });
  return { router };
}

describe("OAuth callback route", () => {
  test("strips code and state from the URL before creating the loader and still passes them to the SDK", async () => {
    await renderCallbackRoute("google", {
      search: "?code=secret-code&state=secret-state"
    });

    expect(replaceState).toHaveBeenCalledTimes(1);
    expect(replaceState).toHaveBeenCalledWith(
      { routerKey: "initial" },
      "",
      "/auth/google/callback"
    );
    expect(eventLog).toEqual(["replaceState", "createTurnstileLoader"]);
    expect(searchAtLoaderCreation).toEqual([""]);
    expect(windowLocation.search).toBe("");
    expect(loaderCalls).toHaveLength(1);
    expect(loaderCalls[0].options).toEqual({
      action: "oauth_callback",
      execution: "render"
    });
    expect(loaderCalls[0].container).toBeDefined();
    expect(handleGoogleCallback).toHaveBeenCalledTimes(1);
    expect(handleGoogleCallback).toHaveBeenCalledWith("secret-code", "secret-state", "", {
      turnstileToken: "token-one",
      turnstileClientStatus: "ok"
    });
  });

  test("calls the provider callback once under StrictMode with the surviving loader's token", async () => {
    const first = createControllableHandle(true);
    const second = createControllableHandle(true);
    let index = 0;
    loaderFactory = () => {
      index += 1;
      return index === 1 ? first.handle : second.handle;
    };

    await renderCallbackRouteInStrictMode("github", {
      search: "?code=strict-code&state=strict-state"
    });

    expect(loaderHandles).toHaveLength(2);
    expect(first.handle.dispose).toHaveBeenCalledTimes(1);
    expect(handleGitHubCallback).not.toHaveBeenCalled();

    await reactAct(async () => {
      second.resolveRun({ token: "strict-token", status: "ok" });
      await Promise.resolve();
    });

    expect(handleGitHubCallback).toHaveBeenCalledTimes(1);
    expect(handleGitHubCallback).toHaveBeenCalledWith("strict-code", "strict-state", "", {
      turnstileToken: "strict-token",
      turnstileClientStatus: "ok"
    });
    expect(second.handle.dispose).toHaveBeenCalledTimes(1);
  });

  test("a widget exception reaches the SDK and leaves the spinner for the error view", async () => {
    // OAuth starts the challenge in render(), without a separate execute() call.
    const render = mock(() => {
      throw new Error("widget failed");
    });
    Object.assign(window, { turnstile: { render } });
    spyOn(turnstileModule, "createTurnstileLoader").mockRestore();
    handleGoogleCallback.mockImplementationOnce(async () => {
      throw createSdkError(SIGNUP_VERIFICATION_FAILED_MESSAGE, 403, "signup_verification_failed");
    });

    const { renderer: view } = await renderCallbackRoute("google");

    expect(render).toHaveBeenCalledTimes(1);
    expect(handleGoogleCallback.mock.calls[0][3]).toEqual({
      turnstileToken: undefined,
      turnstileClientStatus: "widget_error"
    });
    expect(view.root.findByType(AlertDestructive).props.description).toBe(
      SIGNUP_VERIFICATION_FAILED_MESSAGE
    );
  });

  test("still calls the SDK with the status when the loader resolves without a token", async () => {
    loaderFactory = () => createImmediateHandle({ status: "timeout" }, true);

    await renderCallbackRoute("github", {
      search: "?code=github-code&state=github-state"
    });

    expect(handleGitHubCallback).toHaveBeenCalledTimes(1);
    expect(handleGitHubCallback).toHaveBeenCalledWith("github-code", "github-state", "", {
      turnstileToken: undefined,
      turnstileClientStatus: "timeout"
    });
  });

  test("uses window.location.assign after success when Cloudflare's script loaded", async () => {
    jest.useFakeTimers();
    sessionStorage.setItem("post_auth_redirect", "/settings/api?tab=keys#balance");

    const { router } = await renderCallbackRoute("google");

    await act(async () => {
      jest.advanceTimersByTime(REDIRECT_DELAY_MS);
    });

    expect(locationAssign).toHaveBeenCalledTimes(1);
    expect(locationAssign).toHaveBeenCalledWith("/settings/api?tab=keys#balance");
    expect(router.state.location.pathname).toBe("/auth/google/callback");
  });

  test("uses window.location.assign to the pricing destination when a plan was selected", async () => {
    jest.useFakeTimers();
    sessionStorage.setItem("selected_plan", "pro");

    await renderCallbackRoute("google");

    await act(async () => {
      jest.advanceTimersByTime(REDIRECT_DELAY_MS);
    });

    expect(locationAssign).toHaveBeenCalledTimes(1);
    expect(locationAssign).toHaveBeenCalledWith("/pricing?selected_plan=pro");
  });

  test("without a site key leaves the URL alone and keeps in-page navigation", async () => {
    delete process.env.VITE_TURNSTILE_SITE_KEY;
    loaderFactory = () => createImmediateHandle({ status: "not_configured" }, false);
    jest.useFakeTimers();

    const { router } = await renderCallbackRoute("google", {
      search: "?code=plain-code&state=plain-state"
    });

    expect(replaceState).not.toHaveBeenCalled();
    expect(windowLocation.search).toBe("?code=plain-code&state=plain-state");
    expect(handleGoogleCallback).toHaveBeenCalledTimes(1);
    expect(handleGoogleCallback).toHaveBeenCalledWith("plain-code", "plain-state", "");

    await act(async () => {
      jest.advanceTimersByTime(REDIRECT_DELAY_MS);
    });

    expect(locationAssign).not.toHaveBeenCalled();
    expect(router.state.location.pathname).toBe("/");
  });

  for (const [label, status, code, message] of [
    ["verification failed", 403, "signup_verification_failed", SIGNUP_VERIFICATION_FAILED_MESSAGE],
    [
      "verification unavailable",
      503,
      "signup_verification_unavailable",
      SIGNUP_VERIFICATION_UNAVAILABLE_MESSAGE
    ]
  ] as const) {
    test(`displays the SDK's ${label} message with a way to start sign-in again`, async () => {
      handleGoogleCallback.mockImplementationOnce(async () => {
        throw createSdkError(message, status, code);
      });

      const { renderer: view } = await renderCallbackRoute("google");

      expect(view.root.findByType(AlertDestructive).props.description).toBe(message);
      const tryAgainLink = view.root
        .findAllByType("a")
        .find((node) => node.children.includes("Try Again"));
      expect(tryAgainLink?.props.href).toBe("/");
    });
  }
});
