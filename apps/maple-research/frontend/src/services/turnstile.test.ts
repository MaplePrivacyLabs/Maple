import { afterEach, beforeEach, describe, expect, jest, mock, spyOn, test } from "bun:test";

import type { TurnstileHandle, TurnstileRunResult } from "@/services/turnstile";

let platformIsTauri = false;
const platform = await import("@/utils/platform");
const { createTurnstileLoader, runTurnstileVerification } = await import("@/services/turnstile");

// spyOn keeps the replacement scoped to this file; a module mock would leak
// into every other test file in the same run.
const platformSpies: Array<{ mockRestore(): void }> = [];

const SITE_KEY = "site-key-fixture";
const TURNSTILE_SCRIPT_URL =
  "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";

class FakeScript {
  async = false;
  src = "";
  readonly listeners: Record<string, Array<() => void>> = {};
  private parent: FakeHead | null = null;

  addEventListener(type: string, listener: () => void): void {
    this.listeners[type] = [...(this.listeners[type] ?? []), listener];
  }

  fire(type: string): void {
    for (const listener of this.listeners[type] ?? []) {
      listener();
    }
  }

  attachTo(head: FakeHead): void {
    this.parent = head;
  }

  remove(): void {
    this.parent?.detach(this);
    this.parent = null;
  }
}

class FakeHead {
  readonly scripts: FakeScript[] = [];

  appendChild(script: FakeScript): FakeScript {
    script.attachTo(this);
    this.scripts.push(script);
    return script;
  }

  detach(script: FakeScript): void {
    const index = this.scripts.indexOf(script);
    if (index >= 0) {
      this.scripts.splice(index, 1);
    }
  }
}

class FakeDocument {
  readonly head = new FakeHead();

  createElement(tag: string): FakeScript {
    if (tag !== "script") {
      throw new Error(`unexpected element: ${tag}`);
    }
    return new FakeScript();
  }

  querySelector(selector: string): FakeScript | null {
    if (!selector.startsWith('script[src="') || !selector.endsWith('"]')) {
      return null;
    }
    const src = selector.slice('script[src="'.length, -2);
    return this.head.scripts.find((script) => script.src === src) ?? null;
  }
}

type StubRenderOptions = {
  sitekey: string;
  action: string;
  appearance: string;
  retry: string;
  "refresh-timeout": string;
  execution: string;
  callback: (token: string) => void;
  "error-callback": (errorCode: string) => boolean;
  "unsupported-callback": () => void;
  "timeout-callback": () => void;
  "before-interactive-callback": () => void;
  "after-interactive-callback": () => void;
};

type StubWidget = {
  id: string;
  container: unknown;
  options: StubRenderOptions;
};

const originalGlobals = {
  document: Object.getOwnPropertyDescriptor(globalThis, "document"),
  window: Object.getOwnPropertyDescriptor(globalThis, "window")
};

function restoreGlobal(name: string, descriptor: PropertyDescriptor | undefined): void {
  if (descriptor) {
    Object.defineProperty(globalThis, name, descriptor);
  } else {
    Reflect.deleteProperty(globalThis, name);
  }
}

let fakeDocument: FakeDocument;
let windowValue: { turnstile?: unknown };
let widgets: StubWidget[];
const turnstileStub = {
  render: mock((container: unknown, options: StubRenderOptions): string | undefined => {
    const widget = { id: `widget-${widgets.length + 1}`, container, options };
    widgets.push(widget);
    return widget.id;
  }),
  execute: mock(() => {}),
  reset: mock(() => {}),
  remove: mock(() => {})
};

function newContainer(): HTMLElement {
  return {} as HTMLElement;
}

/** Let the loader's script-load and render promise chains run to completion. */
async function flush(): Promise<void> {
  for (let index = 0; index < 10; index += 1) {
    await Promise.resolve();
  }
}

/** Simulate Cloudflare's script loading and installing window.turnstile. */
function loadCloudflareScript(): void {
  windowValue.turnstile = turnstileStub;
  for (const script of [...fakeDocument.head.scripts]) {
    script.fire("load");
  }
}

function failCloudflareScript(): void {
  for (const script of [...fakeDocument.head.scripts]) {
    script.fire("error");
  }
}

describe("createTurnstileLoader", () => {
  beforeEach(() => {
    process.env.VITE_TURNSTILE_SITE_KEY = SITE_KEY;
    platformIsTauri = false;
    platformSpies.splice(0).forEach((spy) => spy.mockRestore());
    platformSpies.push(spyOn(platform, "isTauri").mockImplementation(() => platformIsTauri));
    widgets = [];
    turnstileStub.render.mockClear();
    turnstileStub.execute.mockClear();
    turnstileStub.reset.mockClear();
    turnstileStub.remove.mockClear();
    fakeDocument = new FakeDocument();
    windowValue = {};
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: fakeDocument,
      writable: true
    });
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: windowValue,
      writable: true
    });
  });

  afterEach(() => {
    restoreGlobal("document", originalGlobals.document);
    restoreGlobal("window", originalGlobals.window);
    delete process.env.VITE_TURNSTILE_SITE_KEY;
    jest.useRealTimers();
    platformSpies.splice(0).forEach((spy) => spy.mockRestore());
  });

  test("without a site key run() resolves not_configured and no script is added", async () => {
    delete process.env.VITE_TURNSTILE_SITE_KEY;
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });

    expect(await loader.run()).toEqual({ status: "not_configured" });
    expect(loader.addedScript).toBe(false);
    expect(fakeDocument.head.scripts).toHaveLength(0);
  });

  test("inside the native webview run() resolves native_webview and no script is added", async () => {
    // The key is set on purpose: the webview must stay quiet even for a build
    // that carries a site key.
    platformIsTauri = true;
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });

    expect(await loader.run()).toEqual({ status: "native_webview" });
    expect(loader.addedScript).toBe(false);
    expect(fakeDocument.head.scripts).toHaveLength(0);
  });

  test("two loaders share one script element from Cloudflare's exact URL", async () => {
    const containerOne = newContainer();
    const containerTwo = newContainer();
    createTurnstileLoader(containerOne, { action: "register", execution: "execute" });
    createTurnstileLoader(containerTwo, { action: "register", execution: "execute" });

    expect(fakeDocument.head.scripts).toHaveLength(1);
    expect(fakeDocument.head.scripts[0].src).toBe(TURNSTILE_SCRIPT_URL);

    loadCloudflareScript();
    await flush();

    expect(turnstileStub.render).toHaveBeenCalledTimes(2);
    expect(widgets[0].container).toBe(containerOne);
    expect(widgets[1].container).toBe(containerTwo);
    expect(fakeDocument.head.scripts).toHaveLength(1);
  });

  test("the widget renders with the site key, the action and no automatic retries", async () => {
    createTurnstileLoader(newContainer(), { action: "register", execution: "execute" });
    loadCloudflareScript();
    await flush();

    expect(widgets).toHaveLength(1);
    expect(widgets[0].options.sitekey).toBe(SITE_KEY);
    expect(widgets[0].options.action).toBe("register");
    expect(widgets[0].options.appearance).toBe("interaction-only");
    expect(widgets[0].options.retry).toBe("never");
    expect(widgets[0].options["refresh-timeout"]).toBe("manual");
    expect(widgets[0].options.execution).toBe("execute");
  });

  test("run() resolves ok with the token from the widget callback", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    loadCloudflareScript();
    await flush();

    const pending = loader.run();
    await flush();
    widgets[0].options.callback("token-one");

    expect(await pending).toEqual({ token: "token-one", status: "ok" });
    expect(turnstileStub.execute).toHaveBeenCalledWith("widget-1");
  });

  test("run() resolves script_error when the script fails to load", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    failCloudflareScript();

    expect(await loader.run()).toEqual({ status: "script_error" });
    expect(loader.addedScript).toBe(false);
    expect(turnstileStub.render).not.toHaveBeenCalled();
    expect(fakeDocument.head.scripts).toHaveLength(0);
  });

  function signupLoader() {
    return createTurnstileLoader(newContainer(), { action: "register", execution: "execute" });
  }

  test("a stalled script times out for every loader sharing the download", async () => {
    jest.useFakeTimers();
    const first = signupLoader().run();
    const second = signupLoader().run();
    jest.advanceTimersByTime(15_000);

    expect(await first).toEqual({ status: "script_error" });
    expect(await second).toEqual({ status: "script_error" });
    expect(fakeDocument.head.scripts).toHaveLength(0);
  });

  test("a load without the API leaves the next loader free to download a new script", async () => {
    const first = signupLoader().run();
    const script = fakeDocument.head.scripts[0];
    script.fire("load");
    expect(await first).toEqual({ status: "script_error" });

    const retry = signupLoader().run();
    expect(fakeDocument.head.scripts).toHaveLength(1);
    expect(fakeDocument.head.scripts[0]).not.toBe(script);
    loadCloudflareScript();
    await flush();
    widgets[0].options.callback("fresh");
    expect(await retry).toEqual({ status: "ok", token: "fresh" });
  });

  test("reset retries a failed download on the same form", async () => {
    const loader = signupLoader();
    failCloudflareScript();
    expect(await loader.run()).toEqual({ status: "script_error" });

    loader.reset();
    const retry = loader.run();
    expect(fakeDocument.head.scripts).toHaveLength(1);
    loadCloudflareScript();
    await flush();
    widgets[0].options.callback("fresh");
    expect(await retry).toEqual({ status: "ok", token: "fresh" });
  });

  test("disposing during the download releases the caller and skips rendering", async () => {
    const loader = signupLoader();
    const pending = loader.run();
    loader.dispose();
    expect(await pending).toEqual({ status: "widget_error" });

    loadCloudflareScript();
    await flush();
    expect(turnstileStub.render).not.toHaveBeenCalled();
  });

  test("render without a widget ID settles without executing", async () => {
    turnstileStub.render.mockReturnValueOnce(undefined);
    const loader = signupLoader();
    loadCloudflareScript();

    expect(await loader.run()).toEqual({ status: "widget_error" });
    expect(turnstileStub.execute).not.toHaveBeenCalled();
  });

  test("an execute exception settles the run and cleanup tolerates a broken widget", async () => {
    function fail() {
      throw new Error("widget failed");
    }
    turnstileStub.execute.mockImplementationOnce(fail);
    turnstileStub.reset.mockImplementationOnce(fail);
    turnstileStub.remove.mockImplementationOnce(fail);
    const loader = signupLoader();
    loadCloudflareScript();

    expect(await loader.run()).toEqual({ status: "widget_error" });
    loader.reset();
    loader.dispose();
    expect(turnstileStub.reset).toHaveBeenCalledTimes(1);
    expect(turnstileStub.remove).toHaveBeenCalledTimes(1);
  });

  test("addedScript turns true only once the script actually loaded", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    expect(loader.addedScript).toBe(false);

    loadCloudflareScript();
    await flush();
    expect(loader.addedScript).toBe(true);
  });

  test("error-callback resolves widget_error and reports the error handled", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    loadCloudflareScript();
    await flush();

    const pending = loader.run();
    await flush();
    expect(widgets[0].options["error-callback"]("300030")).toBe(true);

    expect(await pending).toEqual({ status: "widget_error" });
  });

  test("unsupported-callback resolves unsupported", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    loadCloudflareScript();
    await flush();

    const pending = loader.run();
    await flush();
    widgets[0].options["unsupported-callback"]();

    expect(await pending).toEqual({ status: "unsupported" });
  });

  test("timeout-callback resolves timeout", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    loadCloudflareScript();
    await flush();

    const pending = loader.run();
    await flush();
    widgets[0].options["timeout-callback"]();

    expect(await pending).toEqual({ status: "timeout" });
  });

  describe("the 15 second give-up timer", () => {
    beforeEach(() => {
      jest.useFakeTimers();
    });

    test("run() resolves timeout after 15 seconds with no callback", async () => {
      const loader = createTurnstileLoader(newContainer(), {
        action: "register",
        execution: "execute"
      });
      loadCloudflareScript();
      await flush();

      const pending = loader.run();
      await flush();
      jest.advanceTimersByTime(15_000);

      expect(await pending).toEqual({ status: "timeout" });
    });

    test("run() keeps waiting at 15 seconds once the widget needs the visitor", async () => {
      const loader = createTurnstileLoader(newContainer(), {
        action: "register",
        execution: "execute"
      });
      loadCloudflareScript();
      await flush();

      const pending = loader.run();
      await flush();
      widgets[0].options["before-interactive-callback"]();
      jest.advanceTimersByTime(15_000);

      let resolved: TurnstileRunResult | undefined;
      pending.then((result) => {
        resolved = result;
      });
      await flush();
      expect(resolved).toBeUndefined();

      widgets[0].options["timeout-callback"]();
      await flush();
      expect(resolved).toEqual({ status: "timeout" });
    });

    test("the token timer restarts after the visitor finishes the challenge", async () => {
      const pending = signupLoader().run();
      loadCloudflareScript();
      await flush();
      const options = widgets[0].options;
      options["before-interactive-callback"]();
      jest.advanceTimersByTime(15_000);
      options["after-interactive-callback"]();
      jest.advanceTimersByTime(15_000);

      expect(await pending).toEqual({ status: "timeout" });
    });

    test("a token arriving after the timeout waits for the next run()", async () => {
      const loader = createTurnstileLoader(newContainer(), {
        action: "register",
        execution: "execute"
      });
      loadCloudflareScript();
      await flush();

      const pending = loader.run();
      await flush();
      jest.advanceTimersByTime(15_000);
      expect(await pending).toEqual({ status: "timeout" });

      widgets[0].options.callback("late-token");
      expect(await loader.run()).toEqual({ token: "late-token", status: "ok" });
    });

    test("two concurrent run() calls share one token and no stale timer fires", async () => {
      const loader = createTurnstileLoader(newContainer(), {
        action: "register",
        execution: "execute"
      });
      loadCloudflareScript();
      await flush();

      const first = loader.run();
      const second = loader.run();
      await flush();
      widgets[0].options.callback("shared-token");

      expect(await first).toEqual({ token: "shared-token", status: "ok" });
      expect(await second).toEqual({ token: "shared-token", status: "ok" });

      // Every give-up timer was cleared by the delivery, so advancing the
      // clock cannot overwrite the spent token with a late timeout.
      jest.advanceTimersByTime(15_000);
      expect(await loader.run()).toEqual({ token: "shared-token", status: "ok" });
    });
  });

  test("after reset() the next run() resolves with a fresh token", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    loadCloudflareScript();
    await flush();

    const first = loader.run();
    await flush();
    widgets[0].options.callback("token-one");
    expect(await first).toEqual({ token: "token-one", status: "ok" });

    loader.reset();
    expect(turnstileStub.reset).toHaveBeenCalledWith("widget-1");

    const second = loader.run();
    await flush();
    widgets[0].options.callback("token-two");
    expect(await second).toEqual({ token: "token-two", status: "ok" });
  });

  test("dispose() removes the widget and later callbacks resolve nothing", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "register",
      execution: "execute"
    });
    loadCloudflareScript();
    await flush();

    const pending = loader.run();
    await flush();
    loader.dispose();
    expect(turnstileStub.remove).toHaveBeenCalledWith("widget-1");
    expect(await pending).toEqual({ status: "widget_error" });

    widgets[0].options.callback("token-after-dispose");
    expect(await loader.run()).toEqual({ status: "widget_error" });
  });

  test("a loader created after dispose works with one widget and one script", async () => {
    // StrictMode mounts, unmounts and remounts the signup form's effect; this
    // is that sequence on one container.
    const container = newContainer();
    const first = createTurnstileLoader(container, { action: "register", execution: "execute" });
    loadCloudflareScript();
    await flush();
    first.dispose();
    expect(turnstileStub.remove).toHaveBeenCalledWith("widget-1");

    const second = createTurnstileLoader(container, { action: "register", execution: "execute" });
    await flush();
    expect(fakeDocument.head.scripts).toHaveLength(1);
    expect(widgets).toHaveLength(2);

    const pending = second.run();
    await flush();
    widgets[1].options.callback("token-two");
    expect(await pending).toEqual({ token: "token-two", status: "ok" });
  });

  test("in render mode a token that arrives before run() is kept for it", async () => {
    const loader = createTurnstileLoader(newContainer(), {
      action: "oauth_callback",
      execution: "render"
    });
    loadCloudflareScript();
    await flush();

    widgets[0].options.callback("early-token");
    expect(turnstileStub.execute).not.toHaveBeenCalled();
    expect(await loader.run()).toEqual({ token: "early-token", status: "ok" });
  });
});

describe("runTurnstileVerification", () => {
  function stubHandle(result: TurnstileRunResult): TurnstileHandle {
    return {
      run: () => Promise.resolve(result),
      reset: () => {},
      dispose: () => {},
      addedScript: false
    };
  }

  test("returns undefined when no loader is present", async () => {
    expect(await runTurnstileVerification(null)).toBeUndefined();
  });

  test("omits SDK options when the build is not_configured", async () => {
    const loader = stubHandle({ status: "not_configured" });
    expect(await runTurnstileVerification(loader)).toBeUndefined();
  });

  test("sends both token and status when the widget resolves ok", async () => {
    const loader = stubHandle({ token: "token-one", status: "ok" });
    expect(await runTurnstileVerification(loader)).toEqual({
      turnstileToken: "token-one",
      turnstileClientStatus: "ok"
    });
  });

  test("sends the status without a token for token-less outcomes like native_webview", async () => {
    const loader = stubHandle({ status: "native_webview" });
    expect(await runTurnstileVerification(loader)).toEqual({
      turnstileToken: undefined,
      turnstileClientStatus: "native_webview"
    });
  });
});
