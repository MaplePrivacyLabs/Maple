import { afterEach, describe, expect, test } from "bun:test";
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

afterEach(() => {
  setPcrEnv(originalPcrEnv);
});

describe("openSecretClientConfig", () => {
  test("identifies the host as Chat and defaults to report-only Production", () => {
    setPcrEnv(undefined);

    const config = openSecretClientConfig();

    expect(config.clientApp).toBe("chat");
    expect(config.pcrConfig.environment).toBe("production");
    expect(config.pcrConfig.requireReleaseVerification).toBe(false);
  });

  test("keeps release verification report-only for explicit production", () => {
    setPcrEnv("production");

    const config = openSecretClientConfig();

    expect(config.pcrConfig.environment).toBe("production");
    expect(config.pcrConfig.requireReleaseVerification).toBe(false);
  });

  test("enforces release verification for development", () => {
    setPcrEnv("development");

    const config = openSecretClientConfig();

    expect(config.pcrConfig.environment).toBe("development");
    expect(config.pcrConfig.requireReleaseVerification).toBe(true);
  });
});
