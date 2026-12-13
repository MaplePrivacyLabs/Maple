import { x25519 } from "@noble/curves/ed25519.js";
import awsRootCertDer from "../../assets/aws_root.der";
import {
  authenticateBytes,
  isLocalDevelopmentApiUrl,
  parseDocumentData,
  parseDocumentPayload,
  type AttestationDocument
} from "../attestation";
import {
  isStaticAllowlistPcrConfig,
  requireTrustedPcr0,
  snapshotPcrConfig,
  type PcrConfig
} from "../pcr";
import {
  observeReleaseEvidence,
  releaseEvidenceObservationFromPcrs,
  type ReleaseEvidenceObservation
} from "../releaseEvidence/observe";
import {
  attestationUserData,
  deriveTransportV2SessionKeys,
  type TransportV2SessionKeys
} from "./crypto";
import {
  CHALLENGE_BYTES,
  TRANSPORT_V2_VERSION,
  TransportV2ProtocolError,
  X25519_KEY_BYTES,
  encodeCanonicalBase64,
  hexToFixedBytes,
  type TransportV2Request
} from "./protocol";
import {
  TransportV2Session,
  type SerializedTransportV2Session,
  type TransportV2LogicalResponse
} from "./session";

const MAX_SESSION_RESPONSE_BYTES = 64 * 1024;
const EXPECTED_SESSION_LIFETIME_SECONDS = 60 * 60;
const SESSION_ESTABLISHMENT_TIMEOUT_MS = 30_000;

interface X25519KeyPair {
  publicKey: Uint8Array;
  secretKey: Uint8Array;
}

export interface TransportV2ClientOptions {
  apiUrl: string;
  pcrConfig?: PcrConfig;
  fetch?: typeof globalThis.fetch;
}

/** @internal Dependency boundary for deterministic protocol tests. */
export interface TransportV2ClientDependencies {
  randomBytes: (length: number) => Uint8Array;
  generateKeyPair: () => X25519KeyPair;
  verifyDocument: (
    encodedDocument: string,
    challenge: Uint8Array,
    clientPublicKey: Uint8Array,
    apiUrl: string,
    pcrConfig: PcrConfig
  ) => Promise<Uint8Array>;
  /** Test override; production establishment is independently bounded to 30 seconds. */
  establishmentTimeoutMs?: number;
}

function equalBytes(left: Uint8Array, right: Uint8Array): boolean {
  if (left.byteLength !== right.byteLength) return false;
  let difference = 0;
  for (let index = 0; index < left.byteLength; index += 1) {
    difference |= left[index] ^ right[index];
  }
  return difference === 0;
}

export function canonicalizeTransportV2ApiUrl(value: string): string {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new TransportV2ProtocolError("Transport v2 requires a valid API URL.");
  }
  if (
    (url.protocol !== "https:" && !isLocalDevelopmentApiUrl(url.toString())) ||
    url.username ||
    url.password ||
    url.search ||
    url.hash
  ) {
    throw new TransportV2ProtocolError(
      "Transport v2 requires HTTPS, except for an exact loopback development URL."
    );
  }
  const path = url.pathname === "/" ? "" : url.pathname.replace(/\/+$/, "");
  return `${url.origin}${path}`;
}

async function localDocument(encodedDocument: string): Promise<AttestationDocument> {
  const parsed = await parseDocumentData(encodedDocument);
  return parseDocumentPayload(parsed.payload);
}

type ReleaseEvidenceObserver = (observation: ReleaseEvidenceObservation) => Promise<unknown>;

/** @internal Dependency boundary for PCR-gate ordering tests. */
export interface TransportV2AttestationVerificationDependencies {
  isLocalDevelopmentApiUrl: typeof isLocalDevelopmentApiUrl;
  authenticateDocument: typeof authenticateBytes;
  parseLocalDocument: typeof localDocument;
  requireTrustedPcr0: typeof requireTrustedPcr0;
  /** Absent means no observation, as in the existing ordering tests. */
  observeReleaseEvidence?: ReleaseEvidenceObserver;
}

const defaultVerificationDependencies: TransportV2AttestationVerificationDependencies = {
  isLocalDevelopmentApiUrl,
  authenticateDocument: authenticateBytes,
  parseLocalDocument: localDocument,
  requireTrustedPcr0,
  observeReleaseEvidence
};

/**
 * Starts the report-only release-evidence observation and returns at once.
 * The session never waits for it, and whatever it throws or rejects with is
 * dropped here; the observer logs its own result. Starting it from a resolved
 * promise turns a synchronous throw into a rejection, so one catch covers both.
 */
function observeWithoutWaiting(
  observer: ReleaseEvidenceObserver,
  observation: ReleaseEvidenceObservation
): void {
  const observing = Promise.resolve().then(() => observer(observation));
  observing.catch(() => {
    // The observation cannot affect the session, and must not surface as an
    // unhandled rejection.
  });
}

/**
 * Verifies the complete Nitro document and PCR policy before returning the
 * attested server key. For a remote enclave that passes, it also starts the
 * report-only release-evidence observation, which may fetch the release
 * bundle in the background. A policy built from a static PCR0 allowlist runs
 * no such observation: it pins enclaves the caller supplied, which are not
 * Maple releases. Exported only for deterministic security tests.
 */
export async function verifyTransportV2AttestationDocumentWithDependencies(
  encodedDocument: string,
  challenge: Uint8Array,
  clientPublicKey: Uint8Array,
  apiUrl: string,
  pcrConfig: PcrConfig,
  dependencies: TransportV2AttestationVerificationDependencies = defaultVerificationDependencies
): Promise<Uint8Array> {
  const local = dependencies.isLocalDevelopmentApiUrl(apiUrl);
  const document = local
    ? await dependencies.parseLocalDocument(encodedDocument)
    : await dependencies.authenticateDocument(encodedDocument, awsRootCertDer, challenge);

  if (!document.nonce || !equalBytes(document.nonce, challenge)) {
    throw new TransportV2ProtocolError("Transport v2 attestation challenge does not match.");
  }
  if (!document.public_key || document.public_key.byteLength !== X25519_KEY_BYTES) {
    throw new TransportV2ProtocolError("Transport v2 attestation server key is invalid.");
  }
  const expectedUserData = attestationUserData(clientPublicKey);
  if (!document.user_data || !equalBytes(document.user_data, expectedUserData)) {
    throw new TransportV2ProtocolError("Transport v2 attestation client key binding is invalid.");
  }
  // A loopback development server's document is not authenticated, so it gets
  // neither the PCR gate nor a release-evidence observation.
  if (!local) {
    const pcrConfigSnapshot = snapshotPcrConfig(pcrConfig);
    await dependencies.requireTrustedPcr0(document.pcrs, pcrConfigSnapshot);
    if (!isStaticAllowlistPcrConfig(pcrConfigSnapshot)) {
      const observer = dependencies.observeReleaseEvidence;
      if (observer) {
        // The snapshot always names the environment; an unset one means production.
        const environment = pcrConfigSnapshot.environment ?? "production";
        const observation = releaseEvidenceObservationFromPcrs(document.pcrs, environment);
        observeWithoutWaiting(observer, observation);
      }
    }
  }
  return new Uint8Array(document.public_key);
}

const defaultDependencies: TransportV2ClientDependencies = {
  randomBytes: (length) => globalThis.crypto.getRandomValues(new Uint8Array(length)),
  generateKeyPair: () => x25519.keygen(),
  verifyDocument: verifyTransportV2AttestationDocumentWithDependencies
};

async function readBoundedBody(response: Response, maximum: number): Promise<Uint8Array> {
  if (!response.body) {
    throw new TransportV2ProtocolError("Transport v2 session response has no body.");
  }
  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!value) continue;
      length += value.byteLength;
      if (length > maximum) {
        await reader.cancel("session response too large");
        throw new TransportV2ProtocolError("Transport v2 session response is too large.");
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const body = new Uint8Array(length);
  let offset = 0;
  for (const chunk of chunks) {
    body.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return body;
}

function parseSessionResponse(body: Uint8Array) {
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(body));
  } catch {
    throw new TransportV2ProtocolError("Transport v2 session response is invalid JSON.");
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new TransportV2ProtocolError("Transport v2 session response is invalid.");
  }
  const object = value as Record<string, unknown>;
  const keys = Object.keys(object).sort();
  const expected = ["attestation_document", "expires_in_seconds", "session_id", "version"];
  if (keys.length !== expected.length || keys.some((key, index) => key !== expected[index])) {
    throw new TransportV2ProtocolError("Transport v2 session response has an unexpected shape.");
  }
  if (
    object.version !== TRANSPORT_V2_VERSION ||
    typeof object.session_id !== "string" ||
    typeof object.attestation_document !== "string" ||
    !Number.isSafeInteger(object.expires_in_seconds) ||
    object.expires_in_seconds !== EXPECTED_SESSION_LIFETIME_SECONDS
  ) {
    throw new TransportV2ProtocolError("Transport v2 session response is invalid.");
  }
  hexToFixedBytes(object.session_id, 16);
  return {
    sessionId: object.session_id,
    attestationDocument: object.attestation_document,
    expiresInSeconds: object.expires_in_seconds as number
  };
}

function isJsonContentType(value: string | null): boolean {
  return value?.split(";", 1)[0].trim().toLowerCase() === "application/json";
}

/**
 * Dormant Transport V2 client engine. It is deliberately absent from the
 * package entry point until the coordinated SDK cutover.
 */
export class TransportV2Client {
  #apiUrl: string;
  #fetch: typeof globalThis.fetch;
  #session: TransportV2Session;

  private constructor(
    apiUrl: string,
    fetchImplementation: typeof globalThis.fetch,
    session: TransportV2Session
  ) {
    this.#apiUrl = apiUrl;
    this.#fetch = fetchImplementation;
    this.#session = session;
  }

  static async establish(
    options: TransportV2ClientOptions,
    dependencies: TransportV2ClientDependencies = defaultDependencies
  ): Promise<TransportV2Client> {
    const establishmentStartedAtMs = Date.now();
    const apiUrl = canonicalizeTransportV2ApiUrl(options.apiUrl);
    const fetchImplementation = options.fetch ?? globalThis.fetch.bind(globalThis);
    const policy = snapshotPcrConfig(options.pcrConfig);
    const challenge = dependencies.randomBytes(CHALLENGE_BYTES);
    if (challenge.byteLength !== CHALLENGE_BYTES) {
      throw new TransportV2ProtocolError("Transport v2 challenge generator returned wrong length.");
    }
    const routingKey = encodeCanonicalBase64(challenge);
    const keyPair = dependencies.generateKeyPair();
    if (
      keyPair.publicKey.byteLength !== X25519_KEY_BYTES ||
      keyPair.secretKey.byteLength !== X25519_KEY_BYTES
    ) {
      keyPair.secretKey.fill(0);
      throw new TransportV2ProtocolError("Transport v2 X25519 key pair is invalid.");
    }

    const requestBody = JSON.stringify({
      version: TRANSPORT_V2_VERSION,
      challenge: routingKey,
      client_public_key: encodeCanonicalBase64(keyPair.publicKey)
    });
    let sessionKeys: TransportV2SessionKeys | undefined;
    let serverPublicKey: Uint8Array | undefined;
    let sharedSecret: Uint8Array | undefined;
    const timeoutController = new AbortController();
    let timedOut = false;
    const timeout = setTimeout(() => {
      timedOut = true;
      timeoutController.abort();
    }, dependencies.establishmentTimeoutMs ?? SESSION_ESTABLISHMENT_TIMEOUT_MS);
    try {
      const response = await fetchImplementation(`${apiUrl}/v2/session`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-opensecret-routing-key": routingKey
        },
        body: requestBody,
        credentials: "omit",
        redirect: "error",
        signal: timeoutController.signal
      });
      timeoutController.signal.throwIfAborted();
      if (
        response.status !== 200 ||
        response.redirected ||
        !isJsonContentType(response.headers.get("content-type"))
      ) {
        await response.body
          ?.cancel("unauthenticated transport-v2 session response")
          .catch(() => {});
        throw new TransportV2ProtocolError(
          "Transport v2 session establishment returned an unauthenticated outer response."
        );
      }
      const body = await readBoundedBody(response, MAX_SESSION_RESPONSE_BYTES);
      timeoutController.signal.throwIfAborted();
      const sessionResponse = parseSessionResponse(body);

      // Full Nitro verification and PCR policy enforcement happen before any
      // key derived from this response is trusted or returned to a caller.
      serverPublicKey = await dependencies.verifyDocument(
        sessionResponse.attestationDocument,
        challenge,
        keyPair.publicKey,
        apiUrl,
        policy
      );
      timeoutController.signal.throwIfAborted();
      if (serverPublicKey.byteLength !== X25519_KEY_BYTES) {
        throw new TransportV2ProtocolError("Transport v2 attested server key is invalid.");
      }
      try {
        sharedSecret = x25519.getSharedSecret(keyPair.secretKey, serverPublicKey);
      } catch {
        throw new TransportV2ProtocolError("Transport v2 X25519 exchange is non-contributory.");
      }
      sessionKeys = await deriveTransportV2SessionKeys(sharedSecret, {
        challenge,
        clientPublicKey: keyPair.publicKey,
        serverPublicKey
      });
      timeoutController.signal.throwIfAborted();
      if (sessionKeys.sessionId !== sessionResponse.sessionId) {
        throw new TransportV2ProtocolError("Transport v2 derived session ID does not match.");
      }
      const session = new TransportV2Session(
        sessionKeys,
        routingKey,
        sessionResponse.expiresInSeconds,
        establishmentStartedAtMs
      );
      return new TransportV2Client(apiUrl, fetchImplementation, session);
    } catch (error) {
      if (timedOut) {
        throw new TransportV2ProtocolError("Transport v2 session establishment timed out.");
      }
      throw error;
    } finally {
      clearTimeout(timeout);
      challenge.fill(0);
      keyPair.publicKey.fill(0);
      keyPair.secretKey.fill(0);
      serverPublicKey?.fill(0);
      sharedSecret?.fill(0);
      sessionKeys?.sessionIdBytes.fill(0);
      sessionKeys?.requestKey.fill(0);
      sessionKeys?.responseKey.fill(0);
    }
  }

  static restore(
    options: Pick<TransportV2ClientOptions, "apiUrl" | "fetch">,
    state: SerializedTransportV2Session,
    nowMs?: () => number
  ): TransportV2Client {
    return new TransportV2Client(
      canonicalizeTransportV2ApiUrl(options.apiUrl),
      options.fetch ?? globalThis.fetch.bind(globalThis),
      TransportV2Session.restore(state, nowMs)
    );
  }

  get sessionId(): string {
    return this.#session.sessionId;
  }

  get expiresAtMs(): number {
    return this.#session.expiresAtMs;
  }

  isUsable(nowMs = Date.now()): boolean {
    return this.#session.isUsable(nowMs);
  }

  serializeSession(): SerializedTransportV2Session {
    return this.#session.serialize();
  }

  async request(
    request: TransportV2Request,
    signal?: AbortSignal | null,
    beforeSend?: () => void
  ): Promise<TransportV2LogicalResponse> {
    signal?.throwIfAborted();
    const outer = await this.#session.sealRequest(request);
    outer.init.signal = signal;
    signal?.throwIfAborted();
    this.#session.assertUsableForSend();
    // No await may be inserted between this fence and fetch. Authentication
    // can change while session establishment or AEAD sealing is in flight;
    // the final synchronous check prevents an old principal's credential from
    // leaving after logout or an account switch.
    beforeSend?.();
    const response = await this.#fetch(`${this.#apiUrl}${outer.path}`, outer.init);
    return this.#session.openResponse(response, outer.requestId);
  }

  dispose(): void {
    this.#session.dispose();
  }
}
