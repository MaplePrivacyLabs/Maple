import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

// The trusted-root refresh fetches Sigstore's TUF repository from the
// desktop shell, so the app's content security policy must allow it.
const TAURI_CONFIG = resolve(import.meta.dir, "../../src-tauri/tauri.conf.json");
const TUF_ORIGIN = "https://tuf-repo-cdn.sigstore.dev";
const REFERRALS_ORIGINS = ["https://referrals.maple.ai", "https://referrals-dev.maple.ai"];

function connectSrc(): string[] {
  const config = JSON.parse(readFileSync(TAURI_CONFIG, "utf8")) as {
    app?: { security?: { csp?: string } };
  };
  const csp = config.app?.security?.csp;
  if (typeof csp !== "string") {
    throw new Error("tauri.conf.json has no content security policy");
  }
  const directive = csp
    .split(";")
    .map((part) => part.trim())
    .find((part) => part.startsWith("connect-src "));
  if (!directive) {
    throw new Error("content security policy has no connect-src directive");
  }
  return directive.split(/\s+/).slice(1);
}

describe("Tauri content security policy", () => {
  test("connect-src allows the Sigstore TUF repository", () => {
    expect(connectSrc()).toContain(TUF_ORIGIN);
  });

  test("connect-src allows the referrals API origins", () => {
    const origins = connectSrc();
    for (const origin of REFERRALS_ORIGINS) {
      expect(origins).toContain(origin);
    }
  });
});
