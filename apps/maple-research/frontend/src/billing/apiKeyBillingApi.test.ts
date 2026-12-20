import { describe, expect, test } from "bun:test";
import {
  formatCreditsAsUsdInput,
  formatUsdFromCredits,
  MAX_API_KEY_CAP_CREDITS,
  parseUsdInputToCredits
} from "./apiKeyBillingApi";
import { buildApiKeyLabelMap, resolveApiKeyLabel } from "@/components/settings/api/useApiKeys";

describe("apiKeyBillingApi helpers", () => {
  test("parses dollar inputs cleanly into integer credits", () => {
    expect(parseUsdInputToCredits("")).toEqual({ ok: true, credits: null });
    expect(parseUsdInputToCredits("   ")).toEqual({ ok: true, credits: null });
    expect(parseUsdInputToCredits("0")).toEqual({ ok: true, credits: 0 });
    expect(parseUsdInputToCredits("$0.00")).toEqual({ ok: true, credits: 0 });
    expect(parseUsdInputToCredits("50")).toEqual({ ok: true, credits: 50_000 });
    expect(parseUsdInputToCredits("$12.50")).toEqual({ ok: true, credits: 12_500 });
    expect(parseUsdInputToCredits("0.01")).toEqual({ ok: true, credits: 10 });

    expect(parseUsdInputToCredits("-5").ok).toBe(false);
    expect(parseUsdInputToCredits("12.345").ok).toBe(false);
    expect(parseUsdInputToCredits("abc").ok).toBe(false);
    expect(parseUsdInputToCredits(String(MAX_API_KEY_CAP_CREDITS / 1000 + 1)).ok).toBe(false);
  });

  test("formats credits as USD display and input values", () => {
    expect(formatUsdFromCredits(0)).toBe("$0.00");
    expect(formatUsdFromCredits(1)).toBe("<$0.01");
    expect(formatUsdFromCredits(10)).toBe("$0.01");
    expect(formatUsdFromCredits(12_450)).toBe("$12.45");
    expect(formatUsdFromCredits(50_000)).toBe("$50.00");

    expect(formatCreditsAsUsdInput(null)).toBe("");
    expect(formatCreditsAsUsdInput(0)).toBe("0");
    expect(formatCreditsAsUsdInput(50_000)).toBe("50");
    expect(formatCreditsAsUsdInput(12_500)).toBe("12.50");
  });

  test("resolves active, soft-deleted, duplicate-name, and unknown API key labels", () => {
    const labels = buildApiKeyLabelMap([
      {
        public_id: "11111111-1111-1111-1111-111111111111",
        name: "prod-bot",
        created_at: "2026-12-19T12:00:00Z",
        revoked_at: null
      },
      {
        public_id: "22222222-2222-2222-2222-222222222222",
        name: "prod-bot",
        created_at: "2026-12-01T12:00:00Z",
        revoked_at: "2026-12-10T12:00:00Z"
      },
      {
        public_id: "33333333-3333-3333-3333-333333333333",
        name: "old-ci",
        created_at: "2026-11-01T12:00:00Z",
        revoked_at: "2026-11-15T12:00:00Z"
      }
    ]);

    expect(resolveApiKeyLabel("11111111-1111-1111-1111-111111111111", labels)).toEqual({
      name: "prod-bot",
      displayLabel: "prod-bot",
      revoked: false
    });
    expect(resolveApiKeyLabel("22222222-2222-2222-2222-222222222222", labels)).toEqual({
      name: "prod-bot",
      displayLabel: "prod-bot (deleted · 22222222)",
      revoked: true
    });
    expect(resolveApiKeyLabel("33333333-3333-3333-3333-333333333333", labels)).toEqual({
      name: "old-ci",
      displayLabel: "old-ci (deleted)",
      revoked: true
    });
    expect(resolveApiKeyLabel("99999999-9999-9999-9999-999999999999", labels)).toEqual({
      name: "Deleted key (99999999)",
      displayLabel: "Deleted key (99999999)",
      revoked: true
    });
    expect(resolveApiKeyLabel("99999999-9999-9999-9999-999999999999", null)).toEqual({
      name: "API key (99999999)",
      displayLabel: "API key (99999999)",
      revoked: false
    });
  });
});
