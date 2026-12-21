import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import * as platform from "@/utils/platform";
import { openSecretClientConfig } from "./openSecretClientConfig";

const PCR_ENV_VAR = "VITE_OPEN_SECRET_PCR_ENVIRONMENT";
const originalPcrEnv = process.env[PCR_ENV_VAR];

function setPcrEnv(value: string | undefined) {
  if (value === undefined) {
    delete process.env[PCR_ENV_VAR];
  } else {
    process.env[PCR_ENV_VAR] = value;
  }
}

function runIn(runtime: "web" | "ios" | "android" | "desktop") {
  spyOn(platform, "isIOS").mockReturnValue(runtime === "ios");
  spyOn(platform, "isAndroid").mockReturnValue(runtime === "android");
  spyOn(platform, "isTauriDesktop").mockReturnValue(runtime === "desktop");
}

beforeEach(() => {
  runIn("web");
});

afterEach(() => {
  setPcrEnv(originalPcrEnv);
  mock.restore();
});

describe("openSecretClientConfig", () => {
  test("identifies the host as Chat and defaults to fallback in Production", () => {
    setPcrEnv(undefined);

    const config = openSecretClientConfig();

    expect(config.clientApp).toBe("chat");
    expect(config.pcrConfig.environment).toBe("production");
    expect(config.pcrConfig.requireReleaseVerification).toBe(false);
  });

  test("keeps release verification in fallback for explicit production", () => {
    setPcrEnv("production");

    const config = openSecretClientConfig();

    expect(config.pcrConfig.environment).toBe("production");
    expect(config.pcrConfig.requireReleaseVerification).toBe(false);
  });

  test("keeps release verification in fallback for development", () => {
    setPcrEnv("development");

    const config = openSecretClientConfig();

    expect(config.pcrConfig.environment).toBe("development");
    expect(config.pcrConfig.requireReleaseVerification).toBe(false);
  });

  test.each([
    ["Tauri iOS", "ios"],
    ["Tauri Android", "android"],
    ["Tauri desktop", "desktop"],
    ["a browser", "web"]
  ] as const)("reports %s as clientPlatform %s", (_runtime, expected) => {
    runIn(expected);

    expect(openSecretClientConfig().clientPlatform).toBe(expected);
  });
});
