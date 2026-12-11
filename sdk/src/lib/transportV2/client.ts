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
  deriveTransportV3SessionKeys,
  v3AttestationUserData,
  v3TranscriptHash,
  type TransportV2SessionKeys
} from "./crypto";
import {
  X25519MLKEM768_NAME,
  X25519MLKEM768_SERVER_SHARE_BYTES,
  x25519MlKem768,
  type X25519MlKem768ClientState
} from "./keyExchange";
import {
  CHALLENGE_BYTES,
  TRANSPORT_V3_VERSION,
  TransportV2ProtocolError,
  decodeCanonicalBase64,
  encodeCanonicalBase64,
  parseV3ServerHelloBytes,
  parseV3SessionResponse,
  utf8,
  type TransportV2Request
} from "./protocol";
import {
  TransportV2Session,
  type SerializedTransportV2Session,
  type TransportV2LogicalResponse
} from "./session";

const MAX_SESSION_RESPONSE_BYTES = 64 * 1024;
const SESSION_ESTABLISHMENT_TIMEOUT_MS = 30_000;

export interface TransportV2ClientOptions {
  apiUrl: string;
  pcrConfig?: PcrConfig;
  fetch?: typeof globalThis.fetch;
}

/** @internal Dependency boundary for deterministic protocol tests. */
export interface TransportV2ClientDependencies {
  randomBytes: (length: number) => Uint8Array;
  startKeyExchange: typeof x25519MlKem768.clientStart;
  finishKeyExchange: typeof x25519MlKem768.clientFinish;
  authenticateDocument: (
    encodedDocument: string,
    challenge: Uint8Array,
    apiUrl: string,
    pcrConfig: PcrConfig
  ) => Promise<{ document: AttestationDocument; observer?: ReleaseEvidenceObserver }>;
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

async function parseLocalDocument(encodedDocument: string): Promise<AttestationDocument> {
  const parsed = await parseDocumentData(encodedDocument);
  return parseDocumentPayload(parsed.payload);
}

type ReleaseEvidenceObserver = (observation: ReleaseEvidenceObservation) => Promise<unknown>;

/** @internal Dependency boundary for PCR-gate ordering tests. */
export interface TransportV3AttestationVerificationDependencies {
  isLocalDevelopmentApiUrl: typeof isLocalDevelopmentApiUrl;
  authenticateDocument: typeof authenticateBytes;
  parseLocalDocument: typeof parseLocalDocument;
  requireTrustedPcr0: typeof requireTrustedPcr0;
  /** Absent means no observation, as in the existing ordering tests. */
  observeReleaseEvidence?: ReleaseEvidenceObserver;
}

const defaultVerificationDependencies: TransportV3AttestationVerificationDependencies = {
  isLocalDevelopmentApiUrl,
  authenticateDocument: authenticateBytes,
  parseLocalDocument,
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

/** @internal Authenticates the document before the client reads the server hello. */
export async function authenticateTransportV3AttestationDocumentWithDependencies(
  encodedDocument: string,
  challenge: Uint8Array,
  apiUrl: string,
  pcrConfig: PcrConfig,
  dependencies: TransportV3AttestationVerificationDependencies = defaultVerificationDependencies
): Promise<{ document: AttestationDocument; observer?: ReleaseEvidenceObserver }> {
  if (dependencies.isLocalDevelopmentApiUrl(apiUrl)) {
    const document = await dependencies.parseLocalDocument(encodedDocument);
    return { document };
  }

  const document = await dependencies.authenticateDocument(
    encodedDocument,
    awsRootCertDer,
    challenge
  );
  await dependencies.requireTrustedPcr0(document.pcrs, pcrConfig);
  const observer = isStaticAllowlistPcrConfig(pcrConfig)
    ? undefined
    : dependencies.observeReleaseEvidence;
  return { document, observer };
}

const defaultDependencies: TransportV2ClientDependencies = {
  randomBytes: (length) => globalThis.crypto.getRandomValues(new Uint8Array(length)),
  startKeyExchange: x25519MlKem768.clientStart,
  finishKeyExchange: x25519MlKem768.clientFinish,
  authenticateDocument: authenticateTransportV3AttestationDocumentWithDependencies
};

async function readBoundedBody(response: Response, maximum: number): Promise<Uint8Array> {
  if (!response.body) {
    throw new TransportV2ProtocolError("Transport v3 session response has no body.");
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
        throw new TransportV2ProtocolError("Transport v3 session response is too large.");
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
    let clientShare: Uint8Array | undefined;
    let exchangeState: X25519MlKem768ClientState | undefined;
    let serverHelloBytes: Uint8Array | undefined;
    let serverKeyShare: Uint8Array | undefined;
    let sharedSecret: Uint8Array | undefined;
    let transcriptHash: Uint8Array | undefined;
    let expectedUserData: Uint8Array | undefined;
    let sessionKeys: TransportV2SessionKeys | undefined;
    const timeoutController = new AbortController();
    let timedOut = false;
    const timeout = setTimeout(() => {
      timedOut = true;
      timeoutController.abort();
    }, dependencies.establishmentTimeoutMs ?? SESSION_ESTABLISHMENT_TIMEOUT_MS);
    try {
      if (challenge.byteLength !== CHALLENGE_BYTES) {
        throw new TransportV2ProtocolError(
          "Transport v3 challenge generator returned wrong length."
        );
      }
      const routingKey = encodeCanonicalBase64(challenge);
      const exchange = dependencies.startKeyExchange();
      clientShare = exchange.clientShare;
      exchangeState = exchange.state;
      const requestBody = utf8(
        JSON.stringify({
          version: TRANSPORT_V3_VERSION,
          challenge: routingKey,
          key_shares: [
            {
              key_exchange: X25519MLKEM768_NAME,
              key_share: encodeCanonicalBase64(clientShare)
            }
          ]
        })
      );
      const response = await fetchImplementation(`${apiUrl}/v3/session`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "x-opensecret-routing-key": routingKey
        },
        body: requestBody as BufferSource,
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
          ?.cancel("unauthenticated transport-v3 session response")
          .catch(() => {});
        throw new TransportV2ProtocolError(
          "Transport v3 session establishment returned an unauthenticated outer response."
        );
      }
      const body = await readBoundedBody(response, MAX_SESSION_RESPONSE_BYTES);
      timeoutController.signal.throwIfAborted();
      const sessionResponse = parseV3SessionResponse(body);

      // Authenticate the enclave before decoding the hello, and authenticate
      // the exact hello bytes before parsing them or using the key share.
      const { document, observer } = await dependencies.authenticateDocument(
        sessionResponse.attestationDocument,
        challenge,
        apiUrl,
        policy
      );
      timeoutController.signal.throwIfAborted();
      serverHelloBytes = decodeCanonicalBase64(sessionResponse.serverHello);
      transcriptHash = await v3TranscriptHash(requestBody, serverHelloBytes);
      timeoutController.signal.throwIfAborted();
      expectedUserData = v3AttestationUserData(transcriptHash);
      if (!document.nonce || !equalBytes(document.nonce, challenge)) {
        throw new TransportV2ProtocolError("Transport v3 attestation challenge does not match.");
      }
      if (!document.user_data || !equalBytes(document.user_data, expectedUserData)) {
        throw new TransportV2ProtocolError(
          "Transport v3 attestation transcript binding is invalid."
        );
      }
      if (document.public_key !== null) {
        throw new TransportV2ProtocolError("Transport v3 attestation public key must be null.");
      }

      const serverHello = parseV3ServerHelloBytes(
        serverHelloBytes,
        [X25519MLKEM768_NAME],
        X25519MLKEM768_SERVER_SHARE_BYTES
      );
      serverKeyShare = serverHello.keyShare;
      sharedSecret = dependencies.finishKeyExchange(exchangeState, serverKeyShare);
      sessionKeys = await deriveTransportV3SessionKeys(sharedSecret, challenge, transcriptHash);
      timeoutController.signal.throwIfAborted();
      if (sessionKeys.sessionId !== sessionResponse.sessionId) {
        throw new TransportV2ProtocolError("Transport v3 derived session ID does not match.");
      }
      const session = new TransportV2Session(
        sessionKeys,
        routingKey,
        sessionResponse.expiresInSeconds,
        establishmentStartedAtMs
      );
      if (observer) {
        const environment = policy.environment ?? "production";
        const observation = releaseEvidenceObservationFromPcrs(document.pcrs, environment);
        observeWithoutWaiting(observer, observation);
      }
      return new TransportV2Client(apiUrl, fetchImplementation, session);
    } catch (error) {
      if (timedOut) {
        throw new TransportV2ProtocolError("Transport v3 session establishment timed out.");
      }
      throw error;
    } finally {
      clearTimeout(timeout);
      challenge.fill(0);
      clientShare?.fill(0);
      exchangeState?.wipe();
      serverHelloBytes?.fill(0);
      serverKeyShare?.fill(0);
      sharedSecret?.fill(0);
      transcriptHash?.fill(0);
      expectedUserData?.fill(0);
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
