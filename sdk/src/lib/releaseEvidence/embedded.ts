import type { PcrEnvironment } from "../pcr";
import development from "./published/development.sigstore.json?raw";
import production from "./published/production.sigstore.json?raw";

/*
 * Release bundles shipped with the SDK, so a session can verify its release
 * without network access. Each file under published/ is the exact text the
 * bundle host served, kept out of the formatter, with its SHA-256 in the
 * .sha256 file beside it; tests check both. A measurement that is not listed
 * here is still verified through a runtime fetch.
 */
export interface EmbeddedBundle {
  environment: PcrEnvironment;
  /** Lowercase hex PCR0, 96 characters. */
  pcr0: string;
  /** The published bundle text, verified as it is. */
  bundleText: string;
}

export const EMBEDDED_BUNDLES: readonly EmbeddedBundle[] = [
  {
    environment: "development",
    pcr0: "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce",
    bundleText: development
  },
  {
    environment: "production",
    pcr0: "1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05",
    bundleText: production
  }
];

export function findEmbeddedBundle(
  environment: PcrEnvironment,
  pcr0: string,
  bundles: readonly EmbeddedBundle[]
): EmbeddedBundle | undefined {
  return bundles.find((entry) => {
    const sameEnvironment = entry.environment === environment;
    const samePcr0 = entry.pcr0 === pcr0;
    return sameEnvironment && samePcr0;
  });
}
