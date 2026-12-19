// Reads the currently embedded release bundles for tests. The embedded
// bundles change on every release refresh, so nothing here pins their
// measurements; each helper reads them out of the bundle itself.
import type { PcrEnvironment } from "../pcr";
import { EMBEDDED_BUNDLES, type EmbeddedBundle } from "../releaseEvidence/embedded";

export interface EmbeddedRelease {
  environment: PcrEnvironment;
  pcr0: string;
  pcr1: string;
  pcr2: string;
}

export function embeddedBundle(environment: PcrEnvironment): EmbeddedBundle {
  const entry = EMBEDDED_BUNDLES.find((candidate) => candidate.environment === environment);
  if (!entry) {
    throw new Error(`no embedded bundle for ${environment}`);
  }
  return entry;
}

export function embeddedRelease(environment: PcrEnvironment): EmbeddedRelease {
  const entry = embeddedBundle(environment);
  const envelope = JSON.parse(entry.bundleText) as { dsseEnvelope: { payload: string } };
  const statement = JSON.parse(
    Buffer.from(envelope.dsseEnvelope.payload, "base64").toString("utf8")
  );
  const measurements = statement.predicate.measurements as Record<string, string>;
  return {
    environment,
    pcr0: measurements.PCR0,
    pcr1: measurements.PCR1,
    pcr2: measurements.PCR2
  };
}
