import { afterEach, describe, expect, test } from "bun:test";
import { getApiPcrConfig, getApiUrl, setApiUrl } from "../api";
import { getPlatformApiUrl, getPlatformPcrConfig, setPlatformApiUrl } from "../platformApi";

const CUSTOM_PCR0 = "ab".repeat(48);
const ENDPOINT_A = "https://a.example.test";
const ENDPOINT_B = "https://b.example.test";

const originalApiUrl = getApiUrl();
const originalApiPcrConfig = getApiPcrConfig();
const originalPlatformApiUrl = getPlatformApiUrl();
const originalPlatformPcrConfig = getPlatformPcrConfig();

afterEach(() => {
  setApiUrl(originalApiUrl, originalApiPcrConfig);
  setPlatformApiUrl(originalPlatformApiUrl, originalPlatformPcrConfig);
});

describe("configuration setters", () => {
  test("setApiUrl keeps the previous endpoint and policy when the update is rejected", () => {
    setApiUrl(ENDPOINT_A, { staticAllowlist: [CUSTOM_PCR0] });

    expect(() => setApiUrl(ENDPOINT_B, { staticAllowlist: [] })).toThrow(TypeError);

    expect(getApiUrl()).toBe(ENDPOINT_A);
    expect(getApiPcrConfig()).toEqual({
      staticAllowlist: [CUSTOM_PCR0],
      remoteAttestation: false
    });
  });

  test("setPlatformApiUrl keeps the previous endpoint and policy when the update is rejected", () => {
    setPlatformApiUrl(ENDPOINT_A, { staticAllowlist: [CUSTOM_PCR0] });

    expect(() => setPlatformApiUrl(ENDPOINT_B, { staticAllowlist: [] })).toThrow(TypeError);

    expect(getPlatformApiUrl()).toBe(ENDPOINT_A);
    expect(getPlatformPcrConfig()).toEqual({
      staticAllowlist: [CUSTOM_PCR0],
      remoteAttestation: false
    });
  });
});
