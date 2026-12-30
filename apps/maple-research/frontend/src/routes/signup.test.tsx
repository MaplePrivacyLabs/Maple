import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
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
const guestWarningDialog = await import("@/components/GuestSignupWarningDialog");
const guestCredentialsDialog = await import("@/components/GuestCredentialsDialog");
const sdk = await import("@mapleai/sdk");
const { initBillingService } = await import("@/billing/billingService");
const { initReferralsService } = await import("@/services/referralsService");
const { AlertDestructive } = await import("@/components/AlertDestructive");
const { Route: signupRoute } = await import("@/routes/signup");

// The route owns only the wiring between the form, the loader and the SDK, so
// the loader is a controllable stand-in; its own tests cover the widget.
let currentLoaderResult: TurnstileRunResult = { status: "not_configured" };
let currentLoaderAddedScript = false;
let loaderCalls: Array<{ container: unknown; options: TurnstileLoaderOptions }>;
let loaderHandles: Array<
  TurnstileHandle & {
    run: ReturnType<typeof mock>;
    reset: ReturnType<typeof mock>;
    dispose: ReturnType<typeof mock>;
  }
>;

// The guest dialogs gate their own buttons behind warnings and checkboxes that
// this ticket does not change; the stubs expose exactly the transitions the
// route depends on.
function StubGuestWarningDialog({ onAccept }: { onAccept: () => void }) {
  return (
    <button type="button" onClick={onAccept}>
      stub:accept-guest-warning
    </button>
  );
}

function StubGuestCredentialsDialog({ onContinue }: { onContinue: () => void }) {
  return (
    <button type="button" onClick={onContinue}>
      stub:continue-after-credentials
    </button>
  );
}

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

  createElement(): FakeScript {
    return { async: false, parentNode: null, src: "", setAttribute: () => {} };
  }
}

/** The signup form reads its inputs through FormData; the stub carries the values. */
class StubFormData {
  get(name: string): string {
    return submittedValues[name] ?? "";
  }
}

const originalGlobals = {
  document: Object.getOwnPropertyDescriptor(globalThis, "document"),
  localStorage: Object.getOwnPropertyDescriptor(globalThis, "localStorage"),
  sessionStorage: Object.getOwnPropertyDescriptor(globalThis, "sessionStorage"),
  window: Object.getOwnPropertyDescriptor(globalThis, "window"),
  scrollTo: Object.getOwnPropertyDescriptor(globalThis, "scrollTo"),
  FormData: Object.getOwnPropertyDescriptor(globalThis, "FormData"),
  HTMLElement: Object.getOwnPropertyDescriptor(globalThis, "HTMLElement")
};

const submittedValues: Record<string, string> = {};
const locationAssign = mock(() => {});
let currentOpenSecret: Record<string, unknown>;
let signUp: ReturnType<typeof mock>;
let signUpGuest: ReturnType<typeof mock>;
let renderer: ReactTestRenderer | null = null;
let originalConsoleError: typeof console.error;
const moduleSpies: Array<{ mockRestore(): void }> = [];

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

beforeEach(() => {
  originalConsoleError = console.error;
  console.error = mock(() => {});
  renderer = null;
  currentLoaderResult = { status: "not_configured" };
  currentLoaderAddedScript = false;
  loaderCalls = [];
  loaderHandles = [];
  locationAssign.mockClear();
  for (const key of Object.keys(submittedValues)) {
    delete submittedValues[key];
  }

  signUp = mock(async () => {});
  signUpGuest = mock(async () => ({
    id: "guest-id",
    access_token: "access-token",
    refresh_token: "refresh-token"
  }));
  currentOpenSecret = { auth: { user: undefined }, signUp, signUpGuest };
  initBillingService(currentOpenSecret as never);
  initReferralsService(currentOpenSecret as never);

  moduleSpies.splice(0).forEach((spy) => spy.mockRestore());
  moduleSpies.push(
    spyOn(sdk, "useOpenSecret").mockImplementation(() => currentOpenSecret as never),
    spyOn(turnstileModule, "createTurnstileLoader").mockImplementation((container, options) => {
      const handle = {
        run: mock(() => Promise.resolve(currentLoaderResult)),
        reset: mock(() => {}),
        dispose: mock(() => {}),
        addedScript: currentLoaderAddedScript
      };
      loaderCalls.push({ container, options });
      loaderHandles.push(handle);
      return handle;
    }),
    spyOn(guestWarningDialog, "GuestSignupWarningDialog").mockImplementation(
      StubGuestWarningDialog as never
    ),
    spyOn(guestCredentialsDialog, "GuestCredentialsDialog").mockImplementation(
      StubGuestCredentialsDialog as never
    )
  );

  const localStorage = new MemoryStorage();
  const sessionStorage = new MemoryStorage();
  const windowEvents = new EventTarget();
  const windowValue = {
    addEventListener: windowEvents.addEventListener.bind(windowEvents),
    removeEventListener: windowEvents.removeEventListener.bind(windowEvents),
    location: {
      href: "https://trymaple.ai/signup",
      origin: "https://trymaple.ai",
      protocol: "https:",
      assign: locationAssign
    },
    scrollTo: mock(() => {}),
    localStorage,
    sessionStorage
  };

  setGlobal(
    "scrollTo",
    mock(() => {})
  );
  setGlobal("document", new FakeDocument());
  setGlobal("localStorage", localStorage);
  setGlobal("sessionStorage", sessionStorage);
  setGlobal("window", windowValue);
  setGlobal("FormData", StubFormData);
  // The guest submit blurs the active element before showing the credentials
  // dialog; without a DOM there is nothing to blur.
  setGlobal("HTMLElement", class HTMLElement {});
});

afterEach(async () => {
  if (renderer) {
    await act(async () => renderer?.unmount());
  }
  const globalNames = [
    "scrollTo",
    "document",
    "localStorage",
    "sessionStorage",
    "window",
    "FormData",
    "HTMLElement"
  ];
  for (const name of globalNames) {
    restoreGlobal(name, originalGlobals[name as keyof typeof originalGlobals]);
  }
  moduleSpies.splice(0).forEach((spy) => spy.mockRestore());
  console.error = originalConsoleError;
});

async function renderSignupRoute() {
  const rootRoute = createRootRoute();
  // Destinations the signup route can navigate to in-page; content does not
  // matter here, only that the path exists.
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
  const route = signupRoute.update({ getParentRoute: () => rootRoute, path: "/signup" } as never);
  const router = createRouter({
    routeTree: rootRoute.addChildren([homeRoute, pricingRoute, route]),
    history: createMemoryHistory({ initialEntries: ["/signup"] })
  });
  await router.load();
  let view!: ReactTestRenderer;
  await act(async () => {
    view = create(<RouterProvider router={router} />, {
      // Host-element refs receive whatever this returns; null by default.
      createNodeMock: (element) =>
        element.type === "canvas" ? { getContext: () => null } : { host: element.type }
    });
  });
  renderer = view;
  return { router, renderer: view };
}

function buttonByText(view: ReactTestRenderer, text: string) {
  const button = view.root
    .findAllByType("button")
    .find((node) =>
      node.children.some((child) => typeof child === "string" && child.includes(text))
    );
  if (!button) {
    throw new Error(`no button with text: ${text}`);
  }
  return button;
}

async function click(view: ReactTestRenderer, text: string): Promise<void> {
  await act(async () => {
    await buttonByText(view, text).props.onClick();
  });
}

function submit(view: ReactTestRenderer): Promise<void> {
  return view.root.findByType("form").props.onSubmit({
    preventDefault: () => {},
    currentTarget: {}
  });
}

async function submitForm(view: ReactTestRenderer): Promise<void> {
  await act(async () => {
    await submit(view);
  });
}

describe("signup route", () => {
  test.each(["email", "guest"])(
    "leaving a pending %s signup cancels the submission",
    async (method) => {
      const { renderer: view } = await renderSignupRoute();
      if (method === "email") {
        await click(view, "Sign up with Email");
      } else {
        await click(view, "Sign up as Anonymous");
        await click(view, "stub:accept-guest-warning");
      }

      const loader = loaderHandles[0];
      let finish!: (result: TurnstileRunResult) => void;
      const verification = new Promise<TurnstileRunResult>((resolve) => {
        finish = resolve;
      });
      loader.run.mockReturnValue(verification);
      loader.dispose.mockImplementation(() => finish({ status: "widget_error" }));
      let submission!: Promise<void>;
      await act(async () => {
        submission = submit(view);
      });
      expect(buttonByText(view, "Back").props.disabled).toBe(true);
      await act(async () => view.unmount());
      renderer = null;
      await submission;

      expect(loader.dispose).toHaveBeenCalledTimes(1);
      expect(signUp).not.toHaveBeenCalled();
      expect(signUpGuest).not.toHaveBeenCalled();
    }
  );

  test("two immediate submits spend one token on one account", async () => {
    currentLoaderAddedScript = true;
    const { renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");

    await act(async () => {
      await Promise.all([submit(view), submit(view)]);
    });

    expect(loaderHandles[0].run).toHaveBeenCalledTimes(1);
    expect(signUp).toHaveBeenCalledTimes(1);
  });

  test("an auth update cannot navigate in-page once the browser is leaving", async () => {
    currentLoaderAddedScript = true;
    const { router, renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");
    await submitForm(view);
    expect(locationAssign).toHaveBeenCalledWith("/");

    currentOpenSecret.auth = { user: { id: "signed-in" } };
    await act(async () => {
      view.update(<RouterProvider router={router} />);
    });
    expect(router.state.location.pathname).toBe("/signup");
  });

  test("an email submit sends the loader's token and status with signUp", async () => {
    currentLoaderResult = { token: "token-one", status: "ok" };
    currentLoaderAddedScript = true;
    submittedValues.email = "new@example.test";
    submittedValues.password = "password-fixture";

    const { renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");
    await submitForm(view);

    expect(signUp).toHaveBeenCalledTimes(1);
    expect(signUp).toHaveBeenCalledWith("new@example.test", "password-fixture", "", "ANON", {
      turnstileToken: "token-one",
      turnstileClientStatus: "ok"
    });
    expect(loaderHandles[0].run).toHaveBeenCalledTimes(1);
    // The page loaded Cloudflare's script, so success leaves the page entirely.
    expect(locationAssign).toHaveBeenCalledWith("/");
  });

  test("an email submit without a token still calls signUp with the status", async () => {
    currentLoaderResult = { status: "timeout" };
    currentLoaderAddedScript = true;
    submittedValues.email = "new@example.test";
    submittedValues.password = "password-fixture";

    const { renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");
    await submitForm(view);

    expect(signUp).toHaveBeenCalledTimes(1);
    expect(signUp).toHaveBeenCalledWith("new@example.test", "password-fixture", "", "ANON", {
      turnstileToken: undefined,
      turnstileClientStatus: "timeout"
    });
  });

  test("inside the native webview the status travels with signUp and no token", async () => {
    currentLoaderResult = { status: "native_webview" };
    currentLoaderAddedScript = false;
    submittedValues.email = "new@example.test";
    submittedValues.password = "password-fixture";

    const { router, renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");
    await submitForm(view);
    // No script was added, so the unchanged in-page navigation runs.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 150));
    });

    expect(signUp).toHaveBeenCalledTimes(1);
    expect(signUp).toHaveBeenCalledWith("new@example.test", "password-fixture", "", "ANON", {
      turnstileToken: undefined,
      turnstileClientStatus: "native_webview"
    });
    expect(locationAssign).not.toHaveBeenCalled();
    expect(router.state.location.pathname).toBe("/");
  });

  test("without a site key the SDK call and the navigation stay as they were", async () => {
    currentLoaderResult = { status: "not_configured" };
    currentLoaderAddedScript = false;
    submittedValues.email = "new@example.test";
    submittedValues.password = "password-fixture";

    const { router, renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");
    await submitForm(view);
    // The unchanged path navigates in-page after a short delay.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 150));
    });

    expect(signUp).toHaveBeenCalledTimes(1);
    expect(signUp).toHaveBeenCalledWith(
      "new@example.test",
      "password-fixture",
      "",
      "ANON",
      undefined
    );
    expect(locationAssign).not.toHaveBeenCalled();
    expect(router.state.location.pathname).toBe("/");
  });

  test("a failed email submit shows the error and resets the widget", async () => {
    currentLoaderResult = { token: "token-one", status: "ok" };
    currentLoaderAddedScript = true;
    submittedValues.email = "new@example.test";
    submittedValues.password = "password-fixture";
    signUp.mockImplementationOnce(async () => {
      throw new Error("Email already registered");
    });

    const { renderer: view } = await renderSignupRoute();
    await click(view, "Sign up with Email");
    await submitForm(view);

    expect(signUp).toHaveBeenCalledTimes(1);
    expect(loaderHandles[0].reset).toHaveBeenCalledTimes(1);
    expect(view.root.findByType(AlertDestructive).props.description).toBe(
      "Email already registered"
    );
  });

  test("a guest submit sends the loader's token and status with signUpGuest", async () => {
    currentLoaderResult = { token: "token-two", status: "ok" };
    currentLoaderAddedScript = true;
    submittedValues.password = "password-fixture";

    const { renderer: view } = await renderSignupRoute();
    await click(view, "Sign up as Anonymous");
    await click(view, "stub:accept-guest-warning");
    await submitForm(view);

    expect(signUpGuest).toHaveBeenCalledTimes(1);
    expect(signUpGuest).toHaveBeenCalledWith("password-fixture", "", {
      turnstileToken: "token-two",
      turnstileClientStatus: "ok"
    });
    expect(locationAssign).not.toHaveBeenCalled();

    // The credentials dialog comes first; continuing leaves the page entirely.
    await click(view, "stub:continue-after-credentials");
    expect(locationAssign).toHaveBeenCalledWith("/pricing");
  });

  test("a guest submit without a site key keeps the in-page navigation", async () => {
    currentLoaderResult = { status: "not_configured" };
    currentLoaderAddedScript = false;
    submittedValues.password = "password-fixture";

    const { router, renderer: view } = await renderSignupRoute();
    await click(view, "Sign up as Anonymous");
    await click(view, "stub:accept-guest-warning");
    await submitForm(view);
    await click(view, "stub:continue-after-credentials");

    expect(signUpGuest).toHaveBeenCalledTimes(1);
    expect(signUpGuest).toHaveBeenCalledWith("password-fixture", "", undefined);
    expect(locationAssign).not.toHaveBeenCalled();
    expect(router.state.location.pathname).toBe("/pricing");
  });

  test("the loader is created for the form and disposed when it leaves", async () => {
    const { renderer: view } = await renderSignupRoute();
    expect(loaderHandles).toHaveLength(0);

    await click(view, "Sign up with Email");
    expect(loaderHandles).toHaveLength(1);
    expect(loaderCalls[0].options).toEqual({ action: "register", execution: "execute" });
    expect(loaderCalls[0].container).toBeDefined();

    await click(view, "Back");
    expect(loaderHandles[0].dispose).toHaveBeenCalledTimes(1);
  });
});
