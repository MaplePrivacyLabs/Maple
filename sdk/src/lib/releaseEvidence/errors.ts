/**
 * Maple release verification did not pass for a session whose PCR config sets
 * `requireReleaseVerification`, so the session was not established.
 * `category` is the verifier's failure category, such as `bundle-not-found`.
 */
export class ReleaseVerificationError extends Error {
  readonly category: string;

  constructor(category: string) {
    super(`Maple release verification failed: ${category}.`);
    this.name = "ReleaseVerificationError";
    this.category = category;
  }
}
