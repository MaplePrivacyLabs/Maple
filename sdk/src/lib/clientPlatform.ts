/** Self-reported host platform for release verification counts, never authorization. */
export type ClientPlatform = "web" | "desktop" | "ios" | "android";

/**
 * The coarse bucket the release verification report carries. A `web` or
 * missing hint becomes a browser-engine bucket, because the engine decides
 * which verification code paths run.
 */
export type ReportedPlatform =
  "web-chromium" | "web-safari" | "web-firefox" | "desktop" | "ios" | "android" | "other";

// Every browser on iOS runs WebKit, whatever its brand.
const IOS_BROWSER_TOKENS = ["CriOS/", "FxiOS/", "EdgiOS/"];
const FIREFOX_TOKEN = "Firefox/";
// Chromium browsers also send `Safari/`, so they are matched before Safari.
const CHROMIUM_TOKENS = ["Chrome/", "Chromium/"];
const WEBKIT_TOKEN = "AppleWebKit/";
const SAFARI_TOKEN = "Safari/";

/** @internal Validate JavaScript callers as well as the public TypeScript type. */
export function snapshotClientPlatform(
  clientPlatform: ClientPlatform | undefined
): ClientPlatform | undefined {
  if (
    clientPlatform !== undefined &&
    clientPlatform !== "web" &&
    clientPlatform !== "desktop" &&
    clientPlatform !== "ios" &&
    clientPlatform !== "android"
  ) {
    throw new Error("clientPlatform must be web, desktop, ios, android, or undefined.");
  }
  return clientPlatform;
}

/** @internal Map a `User-Agent` to a web bucket; the string itself is never reported. */
export function webPlatformFromUserAgent(userAgent: unknown): ReportedPlatform {
  if (typeof userAgent !== "string") return "other";

  const isIosBrowser = IOS_BROWSER_TOKENS.some((token) => userAgent.includes(token));
  if (isIosBrowser) return "web-safari";

  if (userAgent.includes(FIREFOX_TOKEN)) return "web-firefox";

  const isChromium = CHROMIUM_TOKENS.some((token) => userAgent.includes(token));
  if (isChromium) return "web-chromium";

  const isSafari = userAgent.includes(WEBKIT_TOKEN) && userAgent.includes(SAFARI_TOKEN);
  if (isSafari) return "web-safari";

  return "other";
}

/**
 * @internal Resolve the platform to report. The host app's hint wins for its
 * native shells, which the SDK cannot tell apart from browsers by itself.
 */
export function resolveReportedPlatform(
  clientPlatform: ClientPlatform | undefined,
  userAgent: unknown
): ReportedPlatform {
  const isNativeShell =
    clientPlatform === "desktop" || clientPlatform === "ios" || clientPlatform === "android";
  if (isNativeShell) return clientPlatform;
  return webPlatformFromUserAgent(userAgent);
}

/** @internal The running environment's `User-Agent`, if it has one. */
export function currentUserAgent(): unknown {
  return globalThis.navigator?.userAgent;
}

let reportedPlatform: ReportedPlatform = resolveReportedPlatform(undefined, currentUserAgent());

/** @internal Store the platform resolved when the SDK is configured. */
export function setReportedPlatform(platform: ReportedPlatform): void {
  reportedPlatform = platform;
}

/** @internal The configured platform, read when a session reports its verification. */
export function getReportedPlatform(): ReportedPlatform {
  return reportedPlatform;
}
