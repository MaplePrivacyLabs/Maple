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
const SCRIPT_TIMEOUT_MS = 15_000;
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
  "after-interactive-callback": () => void;
};

type TurnstileApi = {
  render(container: HTMLElement, options: TurnstileRenderOptions): string | undefined;
  execute(widgetId: string): void;
  reset(widgetId: string): void;
  remove(widgetId: string): void;
};

function turnstileApi(): TurnstileApi | undefined {
  return (window as { turnstile?: TurnstileApi }).turnstile;
}

// One download shared by every loader on the page, cleared once settled so
// a load that fails, stalls or finishes without the API never leaves the
// next loader waiting on a tag whose events already fired.
let scriptLoad: Promise<boolean> | undefined;

function ensureTurnstileScript(): Promise<boolean> {
  if (scriptLoad) {
    return scriptLoad;
  }
  if (turnstileApi()) {
    return Promise.resolve(true);
  }

  const script = document.createElement("script");
  script.src = TURNSTILE_SCRIPT_URL;
  script.async = true;
  scriptLoad = new Promise<boolean>((resolve) => {
    const timer = setTimeout(() => finish(false), SCRIPT_TIMEOUT_MS);

    function finish(loaded: boolean) {
      clearTimeout(timer);
      if (!loaded) {
        script.remove();
      }
      resolve(loaded);
    }

    script.addEventListener("load", () => finish(!!turnstileApi()));
    script.addEventListener("error", () => finish(false));
    document.head.appendChild(script);
  }).finally(() => {
    scriptLoad = undefined;
  });
  return scriptLoad;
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
  let scriptLoaded = false;
  // The most recent widget outcome. It stays after run() hands it out — the
  // token is spent — until reset() clears it and re-arms the widget.
  let outcome: TurnstileRunResult | null = null;
  // Concurrent callers share one challenge, including the wait for the script.
  const waiters: Array<(result: TurnstileRunResult) => void> = [];
  let timer: ReturnType<typeof setTimeout> | undefined;
  let waitingOnVisitor = false;

  function armTimer(): void {
    clearTimeout(timer);
    if (waiters.length && !waitingOnVisitor) {
      timer = setTimeout(() => deliver({ status: "timeout" }), TOKEN_TIMEOUT_MS);
    }
  }

  function deliver(result: TurnstileRunResult): void {
    if (disposed) {
      return;
    }
    clearTimeout(timer);
    outcome = result;
    for (const resolve of waiters.splice(0)) {
      resolve(result);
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
        clearTimeout(timer);
      },
      "after-interactive-callback": () => {
        waitingOnVisitor = false;
        armTimer();
      }
    };
  }

  async function loadWidget(): Promise<void> {
    scriptLoaded = await ensureTurnstileScript();
    if (disposed) {
      return;
    }
    if (!scriptLoaded) {
      deliver({ status: "script_error" });
      return;
    }
    try {
      const id = turnstileApi()?.render(container, renderOptions());
      if (typeof id !== "string" || !id) {
        deliver({ status: "widget_error" });
        return;
      }
      widgetId = id;
    } catch {
      deliver({ status: "widget_error" });
      return;
    }
    if (waiters.length && !outcome) {
      startChallenge();
    }
  }

  function startChallenge(): void {
    armTimer();
    if (options.execution === "execute") {
      try {
        const api = turnstileApi();
        if (!api || widgetId === null) {
          deliver({ status: "widget_error" });
          return;
        }
        api.execute(widgetId);
      } catch {
        deliver({ status: "widget_error" });
      }
    }
  }

  void loadWidget();

  function run(): Promise<TurnstileRunResult> {
    if (disposed) {
      return Promise.resolve({ status: "widget_error" });
    }
    if (outcome) {
      return Promise.resolve(outcome);
    }
    return new Promise((resolve) => {
      waiters.push(resolve);
      if (waiters.length === 1 && widgetId !== null) {
        startChallenge();
      }
    });
  }

  function reset(): void {
    if (disposed) {
      return;
    }
    const retryRender = widgetId === null && outcome !== null;
    outcome = null;
    waitingOnVisitor = false;
    if (retryRender) {
      void loadWidget();
    } else if (widgetId !== null) {
      try {
        turnstileApi()?.reset(widgetId);
      } catch {
        // A failed reset must not hide the signup error.
      }
    }
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    // Settle pending runs first; deliver() ignores calls after disposal.
    deliver({ status: "widget_error" });
    disposed = true;
    if (widgetId !== null) {
      try {
        turnstileApi()?.remove(widgetId);
      } catch {
        // Cleanup must not interrupt the OAuth callback.
      }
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
