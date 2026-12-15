import type { PcrEnvironment } from "../pcr";
import development from "./published/development.sigstore.json?raw";
import developmentPcr0 from "./published/development.pcr0?raw";
import production from "./published/production.sigstore.json?raw";
import productionPcr0 from "./published/production.pcr0?raw";

/*
 * Release bundles shipped with the SDK, so a session can verify its release
 * without network access. Each file under published/ is the exact text the
 * bundle host served, kept out of the formatter, with its SHA-256 in the
 * .sha256 file beside it; tests check both. The .pcr0 file beside each bundle
 * carries the measurement it approves, so a refresh replaces data files only.
 * A measurement that is not listed here is still verified through a runtime
 * fetch.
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
    pcr0: developmentPcr0.trim(),
    bundleText: development
  },
  {
    environment: "production",
    pcr0: productionPcr0.trim(),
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
