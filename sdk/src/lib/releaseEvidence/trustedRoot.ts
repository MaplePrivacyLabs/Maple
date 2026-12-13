/*
 * Sigstore's production trusted root, pinned at build time.
 *
 * This is the same file the release pipeline pins
 * (scripts/ci/opensecret-release/trusted_root.json); a test asserts the two
 * stay byte-identical. It is loaded on its own, apart from the policy code.
 * trustedRootRefresh.ts installs a fresher root at runtime once Sigstore
 * rotates one; this file stays the pinned fallback it starts from.
 */
import type { TrustedRoot } from "@freedomofpress/sigstore-browser";
import trustedRootJson from "./trustedRoot.json";

export function embeddedTrustedRoot(): TrustedRoot {
  return trustedRootJson as unknown as TrustedRoot;
}
