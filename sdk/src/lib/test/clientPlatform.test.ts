import { afterEach, describe, expect, test } from "bun:test";
import { setApiUrl } from "../api";
import {
  getReportedPlatform,
  resolveReportedPlatform,
  snapshotClientPlatform,
  webPlatformFromUserAgent,
  type ClientPlatform
} from "../clientPlatform";
import { SAMPLE_USER_AGENTS } from "./fixtures/userAgents";

afterEach(() => {
  setApiUrl("http://127.0.0.1:3000", { environment: "development" });
});

describe("the web bucket for a User-Agent", () => {
  test.each([
    ["desktop Chrome", SAMPLE_USER_AGENTS.desktopChrome, "web-chromium"],
    ["desktop Edge", SAMPLE_USER_AGENTS.desktopEdge, "web-chromium"],
    ["desktop Firefox", SAMPLE_USER_AGENTS.desktopFirefox, "web-firefox"],
    ["macOS Safari", SAMPLE_USER_AGENTS.macSafari, "web-safari"],
    ["iOS Safari", SAMPLE_USER_AGENTS.iosSafari, "web-safari"],
    ["iOS Chrome", SAMPLE_USER_AGENTS.iosChrome, "web-safari"],
    ["iOS Firefox", SAMPLE_USER_AGENTS.iosFirefox, "web-safari"],
    ["an unrecognized client", SAMPLE_USER_AGENTS.unmatched, "other"]
  ] as const)("maps %s to %s", (_name, userAgent, expected) => {
    expect(webPlatformFromUserAgent(userAgent)).toBe(expected);
  });

  test.each([undefined, null, 42])("maps a non-string User-Agent %p to other", (userAgent) => {
    expect(webPlatformFromUserAgent(userAgent)).toBe("other");
  });
});

describe("the reported platform", () => {
  test.each(["desktop", "ios", "android"] as const)(
    "reports the %s hint as given, whatever the User-Agent",
    (hint) => {
      expect(resolveReportedPlatform(hint, SAMPLE_USER_AGENTS.desktopChrome)).toBe(hint);
    }
  );

  test.each(["web", undefined] as const)("buckets the User-Agent for a %p hint", (hint) => {
    expect(resolveReportedPlatform(hint, SAMPLE_USER_AGENTS.desktopFirefox)).toBe("web-firefox");
  });

  test("reports other without a navigator", () => {
    const navigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
    Object.defineProperty(globalThis, "navigator", { value: undefined, configurable: true });
    try {
      setApiUrl("http://127.0.0.1:3000");
      expect(getReportedPlatform()).toBe("other");
    } finally {
      if (navigator) Object.defineProperty(globalThis, "navigator", navigator);
    }
  });
});

describe("client platform configuration", () => {
  test("accepts each known platform and no platform", () => {
    for (const platform of ["web", "desktop", "ios", "android", undefined] as const) {
      expect(snapshotClientPlatform(platform)).toBe(platform);
    }
  });

  test("rejects unsupported JavaScript configuration before changing the reported platform", () => {
    setApiUrl("http://127.0.0.1:3000", undefined, undefined, "ios");
    for (const value of ["", "IOS", "web-safari", "rust", "other", null]) {
      expect(() =>
        setApiUrl("http://127.0.0.1:3000", undefined, undefined, value as ClientPlatform)
      ).toThrow("clientPlatform must be");
      expect(getReportedPlatform()).toBe("ios");
    }
  });

  test("reconfiguration without a hint drops the previous hint", () => {
    setApiUrl("http://127.0.0.1:3000", undefined, undefined, "android");
    expect(getReportedPlatform()).toBe("android");
    setApiUrl("http://127.0.0.1:3000");
    expect(getReportedPlatform()).toBe(webPlatformFromUserAgent(globalThis.navigator?.userAgent));
  });
});
