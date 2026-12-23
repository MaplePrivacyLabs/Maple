import type { SignupVerificationOptions } from "@mapleai/sdk";
import { isTauri } from "@/utils/platform";

/**
 * Loads Cloudflare's Turnstile widget for pages that create an account.
 *
 * The site key comes from `VITE_TURNSTILE_SITE_KEY` at build time. Without it,
 * and inside the native app's webview, the loader does nothing: no script, no
 * widget, and `run()` says why. A missing token never has to stop a signup;
 * the backend decides what a missing token means.
 */

const TURNSTILE_SCRIPT_URL =
  "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";
const TOKEN_TIMEOUT_MS = 15_000;

/** The page's own account of how the widget went, sent as `turnstile_client_status`. */
export type TurnstileClientStatus =
  | "ok"
  | "not_configured"
  | "native_webview"
  | "script_error"
  | "widget_error"
  | "unsupported"
  | "timeout";

/** What one `run()` resolved with: a token when there is one, and always a status. */
export type TurnstileRunResult = {
  token?: string;
  status: TurnstileClientStatus;
};

export type TurnstileLoaderOptions = {
  /** The label the backend expects from this page, such as `register`. */
  action: string;
  /** `render` runs the widget as soon as it appears; `execute` waits for `run()`. */
  execution: "render" | "execute";
};

export type TurnstileHandle = {
  /** Resolves exactly once per call, with a token or the reason there is none. */
  run(): Promise<TurnstileRunResult>;
  /** Clears the spent token and re-arms the widget so the next `run()` is fresh. */
  reset(): void;
  /** Removes the widget. Callbacks that arrive afterward do nothing. */
  dispose(): void;
  /**
   * Whether Cloudflare's script actually loaded on this page because a
   * loader put it there. False while the script is still loading and when it
   * failed, so a page that never got the script keeps its in-page navigation;
   * once loaded it is true for every later loader on the same page load.
   */
  addedScript: boolean;
};

type TurnstileRenderOptions = {
  sitekey: string;
  action: string;
  appearance: "interaction-only";
  retry: "never";
  "refresh-timeout": "manual";
  execution: "render" | "execute";
  callback: (token: string) => void;
  "error-callback": (errorCode: string) => boolean;
  "unsupported-callback": () => void;
  "timeout-callback": () => void;
  "before-interactive-callback": () => void;
};

type TurnstileApi = {
  render(container: HTMLElement, options: TurnstileRenderOptions): string;
  execute(widgetId: string): void;
  reset(widgetId: string): void;
  remove(widgetId: string): void;
};

function turnstileApi(): TurnstileApi | undefined {
  return (window as { turnstile?: TurnstileApi }).turnstile;
}

/**
 * Puts Cloudflare's script on the page, or waits for the copy that is already
 * loading, so the page never carries the script twice. Resolves false when the
 * script fails to load.
 */
function ensureTurnstileScript(): Promise<boolean> {
  if (turnstileApi()) {
    return Promise.resolve(true);
  }

  const selector = `script[src="${TURNSTILE_SCRIPT_URL}"]`;
  const existing = document.querySelector<HTMLScriptElement>(selector);
  if (existing) {
    return waitForScript(existing);
  }

  const script = document.createElement("script");
  script.src = TURNSTILE_SCRIPT_URL;
  script.async = true;
  document.head.appendChild(script);
  return waitForScript(script);
}

function waitForScript(script: HTMLScriptElement): Promise<boolean> {
  return new Promise((resolve) => {
    script.addEventListener("load", () => resolve(true));
    script.addEventListener("error", () => {
      // Drop the failed tag so a later loader can try a fresh one.
      script.remove();
      resolve(false);
    });
  });
}

function createInertHandle(status: TurnstileClientStatus): TurnstileHandle {
  return {
    run: () => Promise.resolve({ status }),
    reset: () => {},
    dispose: () => {},
    addedScript: false
  };
}

export function createTurnstileLoader(
  container: HTMLElement,
  options: TurnstileLoaderOptions
): TurnstileHandle {
  const siteKey = import.meta.env.VITE_TURNSTILE_SITE_KEY?.trim();
  if (!siteKey) {
    return createInertHandle("not_configured");
  }
  if (isTauri()) {
    return createInertHandle("native_webview");
  }
  return createActiveHandle(container, options, siteKey);
}

/**
 * Run the widget and turn its result into SDK signup verification options.
 * Omit options only when the build has no site key (`not_configured`); every
 * other token-less result — including `native_webview` — still sends its
 * status so the backend can record why no token arrived.
 */
export async function runTurnstileVerification(
  loader: TurnstileHandle | null
): Promise<SignupVerificationOptions | undefined> {
  if (!loader) {
    return undefined;
  }
  const result = await loader.run();
  if (result.status === "not_configured") {
    return undefined;
  }
  return { turnstileToken: result.token, turnstileClientStatus: result.status };
}

function createActiveHandle(
  container: HTMLElement,
  options: TurnstileLoaderOptions,
  siteKey: string
): TurnstileHandle {
  let disposed = false;
  let widgetId: string | null = null;
  // The most recent widget outcome. It stays after run() hands it out — the
  // token is spent — until reset() clears it and re-arms the widget.
  let outcome: TurnstileRunResult | null = null;
  // Set once Cloudflare says the visitor must interact, which hands the wait
  // from our 15 second timer to the widget's own callbacks.
  let waitingOnVisitor = false;
  // One entry per pending run(): its resolve and that run's own give-up timer,
  // so concurrent runs each settle exactly once.
  const waiters: Array<{
    resolve: (result: TurnstileRunResult) => void;
    timer: ReturnType<typeof setTimeout>;
  }> = [];

  function deliver(result: TurnstileRunResult): void {
    if (disposed) {
      return;
    }
    outcome = result;
    for (const waiter of waiters.splice(0)) {
      clearTimeout(waiter.timer);
      waiter.resolve(result);
    }
  }

  function renderOptions(): TurnstileRenderOptions {
    return {
      sitekey: siteKey,
      action: options.action,
      appearance: "interaction-only",
      retry: "never",
      "refresh-timeout": "manual",
      execution: options.execution,
      callback: (token) => deliver({ token, status: "ok" }),
      "error-callback": () => {
        deliver({ status: "widget_error" });
        return true;
      },
      "unsupported-callback": () => deliver({ status: "unsupported" }),
      "timeout-callback": () => deliver({ status: "timeout" }),
      "before-interactive-callback": () => {
        waitingOnVisitor = true;
      }
    };
  }

  let scriptLoaded = false;
  const scriptReady = ensureTurnstileScript().then((loaded) => {
    scriptLoaded = loaded;
    return loaded;
  });
  const widgetReady = scriptReady.then((loaded) => {
    const api = turnstileApi();
    if (!loaded || disposed || !api) {
      return false;
    }
    try {
      widgetId = api.render(container, renderOptions());
      return true;
    } catch {
      return false;
    }
  });

  async function run(): Promise<TurnstileRunResult> {
    if (disposed) {
      return { status: "widget_error" };
    }
    const loaded = await scriptReady;
    if (!loaded) {
      return { status: "script_error" };
    }
    const rendered = await widgetReady;
    if (!rendered) {
      // The loader was disposed, or the widget never rendered, while the
      // script loaded. Either way there is no widget to ask.
      return { status: "widget_error" };
    }
    if (outcome) {
      return outcome;
    }
    return new Promise<TurnstileRunResult>((resolve) => {
      const waiter = {
        resolve,
        timer: setTimeout(() => {
          if (waitingOnVisitor) {
            // The widget is waiting on the visitor; its own callbacks decide.
            return;
          }
          deliver({ status: "timeout" });
        }, TOKEN_TIMEOUT_MS)
      };
      waiters.push(waiter);
      if (options.execution === "execute") {
        const api = turnstileApi();
        if (api && widgetId !== null) {
          waitingOnVisitor = false;
          api.execute(widgetId);
        }
      }
    });
  }

  function reset(): void {
    if (disposed) {
      return;
    }
    outcome = null;
    waitingOnVisitor = false;
    if (widgetId !== null) {
      turnstileApi()?.reset(widgetId);
    }
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    outcome = null;
    for (const waiter of waiters.splice(0)) {
      clearTimeout(waiter.timer);
      waiter.resolve({ status: "widget_error" });
    }
    if (widgetId !== null) {
      turnstileApi()?.remove(widgetId);
      widgetId = null;
    }
  }

  return {
    run,
    reset,
    dispose,
    // Live on purpose: the signup reads it after run() settled the script.
    get addedScript(): boolean {
      return scriptLoaded;
    }
  };
}
