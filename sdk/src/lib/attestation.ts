import { X509Certificate, X509ChainBuilder } from "@peculiar/x509";
import * as cbor from "cbor2";
import { fetchAttestationDocument, getApiUrl } from "./api";
import awsRootCertDer from "../assets/aws_root.der";
import { AttestationClockSkewError, isValidAtDeviceTime } from "./attestationClock";
import { decode, encode } from "@stablelib/base64";

// Assert that the root cert is not empty
if (!awsRootCertDer || awsRootCertDer.length === 0) {
  throw new Error("AWS root certificate is empty or not loaded correctly");
}

const MIN_ATTESTATION_TIMESTAMP = 1677721600;

export type AttestationDocument = {
  module_id: string;
  digest: "SHA384";
  timestamp: number;
  pcrs: Map<number, Uint8Array>;
  certificate: Uint8Array;
  cabundle: Uint8Array[];
  public_key: Uint8Array | null;
  user_data: Uint8Array | null;
  nonce: Uint8Array | null;
};

// Result shape of the providers' `getAttestation`. Transport V2 never exposes a
// traffic key, so `sessionKey` is always null; the field stays for consumers
// typed against the published context.
export interface Attestation {
  sessionKey: Uint8Array | null;
  sessionId: string | null;
}

type ParsedAttestationDocument = {
  protected: Uint8Array;
  // There's an "unprotected" header in the CBOR, but we never use it
  payload: Uint8Array;
  signature: Uint8Array;
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isNullableUint8Array(value: unknown): value is Uint8Array | null {
  return value === null || value instanceof Uint8Array;
}

function parseAttestationDocument(value: unknown): AttestationDocument {
  if (!isRecord(value)) {
    throw new Error("Attestation document payload must be an object.");
  }
  const {
    module_id,
    digest,
    timestamp,
    pcrs,
    certificate,
    cabundle,
    public_key,
    user_data,
    nonce
  } = value;

  if (typeof module_id !== "string" || module_id.length < 1) {
    throw new Error("Invalid attestation document module_id.");
  }
  if (digest !== "SHA384") {
    throw new Error("Invalid attestation document digest.");
  }
  if (!isFiniteNumber(timestamp) || timestamp < MIN_ATTESTATION_TIMESTAMP) {
    throw new Error("Invalid attestation document timestamp.");
  }
  if (!(pcrs instanceof Map)) {
    throw new Error("Invalid attestation document pcrs.");
  }
  const validatedPcrs = new Map<number, Uint8Array>();
  for (const [index, pcrValue] of pcrs.entries()) {
    if (!isFiniteNumber(index) || !(pcrValue instanceof Uint8Array)) {
      throw new Error("Invalid attestation document PCR entry.");
    }
    validatedPcrs.set(index, pcrValue);
  }
  if (!(certificate instanceof Uint8Array)) {
    throw new Error("Invalid attestation document certificate.");
  }
  if (!Array.isArray(cabundle) || !cabundle.every((item) => item instanceof Uint8Array)) {
    throw new Error("Invalid attestation document cabundle.");
  }
  if (!isNullableUint8Array(public_key)) {
    throw new Error("Invalid attestation document public_key.");
  }
  if (!isNullableUint8Array(user_data)) {
    throw new Error("Invalid attestation document user_data.");
  }
  if (!isNullableUint8Array(nonce)) {
    throw new Error("Invalid attestation document nonce.");
  }

  return {
    module_id,
    digest,
    timestamp,
    pcrs: validatedPcrs,
    certificate,
    cabundle: [...cabundle],
    public_key,
    user_data,
    nonce
  };
}

function parseParsedAttestationDocument(
  protectedHeader: unknown,
  payload: unknown,
  signature: unknown
): ParsedAttestationDocument {
  if (
    !(protectedHeader instanceof Uint8Array) ||
    !(payload instanceof Uint8Array) ||
    !(signature instanceof Uint8Array)
  ) {
    throw new Error("COSE_Sign1 fields must be Uint8Arrays.");
  }
  return {
    protected: protectedHeader,
    payload,
    signature
  };
}

export async function parseDocumentData(
  attestationDocumentBase64: string
): Promise<ParsedAttestationDocument> {
  try {
    if (!attestationDocumentBase64) {
      throw new Error("Attestation document is empty.");
    }
    const attestationDocumentBuffer = decode(attestationDocumentBase64);
    const cborAttestationDocument: unknown = cbor.decode(attestationDocumentBuffer);
    if (!Array.isArray(cborAttestationDocument)) {
      throw new Error("Attestation document CBOR is not an array.");
    }
    const protectedHeader = cborAttestationDocument[0];

    // There's an "unprotected" header in the CBOR, but we never use it
    // const unprotectedHeader = cborAttestationDocument[1];

    // The payload is another CBOR thing but we parse it later
    const payload = cborAttestationDocument[2];
    const signature = cborAttestationDocument[3];

    return parseParsedAttestationDocument(protectedHeader, payload, signature);
  } catch (error) {
    console.error("Error parsing document data:", error);
    throw new Error("Failed to parse document data.");
  }
}

// Parses the internal attestation document
export async function parseDocumentPayload(payload: Uint8Array): Promise<AttestationDocument> {
  try {
    const documentData = cbor.decode(payload);
    return parseAttestationDocument(documentData);
  } catch (error) {
    console.error("Error parsing document payload:", error);
    throw new Error("Failed to parse document payload.");
  }
}

// Creates and serializes a COSE Signature1 structure exactly matching the Rust implementation
export function createSigStructure(bodyProtected: Uint8Array, payload: Uint8Array): Uint8Array {
  // This exactly matches the Rust SigStructure::new_sign1 implementation
  const sig1 = [
    "Signature1", // Context string
    bodyProtected, // Protected headers
    new Uint8Array(0), // external_aad (empty ByteBuf in Rust)
    payload // payload
  ];

  // Encode to CBOR - equivalent to Rust's as_bytes()
  return cbor.encode(sig1);
}

// Creates a COSE_Sign1 thing and verifies its signature
async function verifySignature(
  documentData: ParsedAttestationDocument,
  publicKey: CryptoKey
): Promise<boolean> {
  try {
    console.log("SIGNATURE:");
    console.log(encode(documentData.signature));

    // Create signature bytes
    const signatureBytes = createSigStructure(documentData.protected, documentData.payload);

    // Hash the COSE_Sign1 with SHA-384 for debugging (crypto subtle will hash it as well);
    const hashBuffer = await crypto.subtle.digest("SHA-384", signatureBytes as BufferSource);

    console.log("SIGNATURE STRUCTURE DIGEST:");
    console.log(encode(new Uint8Array(hashBuffer)));

    // Verify the signature using Web Crypto API
    const verified = await crypto.subtle.verify(
      // TODO: these could be derived from the document, but we're hardcoding them for now
      {
        name: "ECDSA",
        hash: "SHA-384"
      },
      publicKey,
      documentData.signature as BufferSource,
      signatureBytes as BufferSource
    );

    return verified;
  } catch (error) {
    console.error("Error verifying signature:", error);
    if (error instanceof Error) {
      throw new Error(`Signature verification failed: ${error.message}`);
    } else {
      throw new Error(`Signature verification failed: ${error}`);
    }
  }
}

/**
 * Rejects the chain unless every certificate's validity window contains the
 * device time (with the notBefore leeway from attestationClock.ts).
 * `enclaveTime` is the document's signed timestamp, used only to explain a
 * failure in terms of the device clock.
 */
export function assertChainValidAt(
  certs: X509Certificate[],
  deviceTime: Date,
  enclaveTime: Date
): void {
  for (let i = 0; i < certs.length; i++) {
    const cert = certs[i];
    console.log("CERT: ", i);
    console.log(cert.subject);
    console.log("Not before:", cert.notBefore);
    console.log("Not after:", cert.notAfter);

    if (!isValidAtDeviceTime(cert.notBefore, cert.notAfter, deviceTime)) {
      throw new AttestationClockSkewError({
        deviceTime,
        enclaveTime,
        certificateIndex: i,
        notBefore: cert.notBefore,
        notAfter: cert.notAfter
      });
    }
    console.log(`Certificate ${i} is valid at device time ${deviceTime.toISOString()}.`);
  }
}

export async function authenticate(
  attestationDocumentBase64: string,
  trustedRootCert: Uint8Array,
  nonce: string
): Promise<AttestationDocument> {
  return authenticateWithNonceBytes(
    attestationDocumentBase64,
    trustedRootCert,
    new TextEncoder().encode(nonce)
  );
}

/**
 * Verifies a Nitro attestation document against a byte-exact nonce.
 *
 * Transport V2 challenges are arbitrary random bytes, while the original V1
 * entry point uses a textual UUID. Both paths share the complete certificate,
 * signature, timestamp, and nonce verification below.
 */
export async function authenticateBytes(
  attestationDocumentBase64: string,
  trustedRootCert: Uint8Array,
  nonce: Uint8Array
): Promise<AttestationDocument> {
  return authenticateWithNonceBytes(
    attestationDocumentBase64,
    trustedRootCert,
    new Uint8Array(nonce)
  );
}

async function authenticateWithNonceBytes(
  attestationDocumentBase64: string,
  trustedRootCert: Uint8Array,
  nonce: Uint8Array
): Promise<AttestationDocument> {
  try {
    // Following the steps here: https://docs.aws.amazon.com/enclaves/latest/user/verify-root.html
    // Step 1. Decode the CBOR object and map it to a COSE_Sign1 structure
    const parsedDocument = await parseDocumentData(attestationDocumentBase64);

    // Step 2. Extract the attestation document from the COSE_Sign1 structure
    const document = await parseDocumentPayload(parsedDocument.payload);

    // Step 2.5 Make sure the nonce matches
    if (!document.nonce) {
      throw new Error("Attestation document does not have a nonce.");
    }

    const documentNonce = document.nonce;
    if (
      nonce.length !== documentNonce.length ||
      nonce.some((byte, index) => byte !== documentNonce[index])
    ) {
      console.log("Nonce mismatch");
      throw new Error("Attestation document's nonce does not match the provided nonce.");
    }

    // Step 3. Verify the certificate's chain
    const certs = [];

    // Verify that the trusted root cert is the same as the first cert in the cabundle
    const firstCertBase64 = encode(document.cabundle[0]);
    if (firstCertBase64 !== encode(trustedRootCert)) {
      console.error("Root cert doesn't match first cert");
      console.log("First cert base64:", firstCertBase64);
      console.log("Trusted root cert base64:", encode(trustedRootCert));
      throw new Error("Root cert does not match first cert in attestation document.");
    }

    // Add the cabundle to the certs array... rust does this in reverse but it doesn't seem to matter
    for (let i = 0; i < document.cabundle.length; i++) {
      const cert = new X509Certificate(document.cabundle[i] as BufferSource);
      certs.push(cert);
    }

    // Add the document's cert as the "leaf" cert (the one that we're verifying)
    const leafCert = new X509Certificate(document.certificate as BufferSource);

    const chain = new X509ChainBuilder({
      certificates: certs
    });

    // `.build` checks each cert in the chain that it verifies with a pubkey of another cert in the chain
    // and only adds the ones that pass. If there's a failure there will be a length mismatch.
    // https://github.com/PeculiarVentures/x509/blob/1158bcbe2c5393196d66b9096b7b5e9c35901bce/src/x509_chain_builder.ts#L61
    const certChainItems = await chain.build(leafCert);
    console.log("Chain items:", certChainItems);

    // The chain should have the whole cabundle plus the leaf cert
    if (certChainItems.length !== document.cabundle.length + 1) {
      throw new Error("Certificate chain length does not match length of cabundle.");
    }

    // Step 4. Ensure the attestation document is properly signed

    // Get the webcrypto version of the public key (the raw bytes are the same fwiw)
    const publicKey = leafCert.publicKey;
    console.log("PUBLIC KEY:");
    console.log(encode(new Uint8Array(publicKey.rawData)));
    const pubEcKey = await publicKey.export();

    // Verify the signature!
    const verified = await verifySignature(parsedDocument, pubEcKey);

    console.log("Signature verified:", verified);

    if (!verified) {
      throw new Error("Signature verification failed.");
    }

    // Step 5. Check the validity window of every certificate in the chain
    // against the device clock, as AWS specifies. The chain builder checks
    // signatures but not validity periods. This runs after step 4 so the
    // document's signed `timestamp` is authenticated and can explain a
    // failure ("your clock is 3 days ahead") without being trusted for the
    // check itself; the per-handshake nonce already guarantees freshness.
    assertChainValidAt(certChainItems, new Date(), new Date(document.timestamp));

    return document;
  } catch (error) {
    console.error("Error verifying attestation document:", error);
    throw error;
  }
}

// For localhost we get a fake document and we only need the public key
type FakeAttestationDocument = {
  public_key: Uint8Array | null;
};

function parseFakeAttestationDocument(value: unknown): FakeAttestationDocument {
  if (!isRecord(value) || !isNullableUint8Array(value.public_key)) {
    throw new Error("Invalid fake attestation document payload.");
  }
  return {
    public_key: value.public_key
  };
}

const LOCAL_DEVELOPMENT_API_HOSTS = new Set(["127.0.0.1", "localhost", "0.0.0.0", "[::1]"]);

export function isLocalDevelopmentApiUrl(apiUrl: string): boolean {
  try {
    const url = new URL(apiUrl);
    return url.protocol === "http:" && LOCAL_DEVELOPMENT_API_HOSTS.has(url.hostname.toLowerCase());
  } catch {
    return false;
  }
}

async function fakeAuthenticate(
  attestationDocumentBase64: string
): Promise<FakeAttestationDocument> {
  const attestationDocumentBuffer = decode(attestationDocumentBase64);
  const cborAttestationDocument: unknown = cbor.decode(attestationDocumentBuffer);
  if (
    !Array.isArray(cborAttestationDocument) ||
    !(cborAttestationDocument[2] instanceof Uint8Array)
  ) {
    throw new Error("Invalid fake attestation document CBOR.");
  }
  const payload = cborAttestationDocument[2];
  const payloadDecoded = cbor.decode(payload);
  return parseFakeAttestationDocument(payloadDecoded);
}

// Fetches and verifies the public attestation document for `nonce`. Nothing in
// the SDK's Transport V2 path calls this: it stays for deployment checks that
// import this module directly to verify an enclave without opening a session.
export async function verifyAttestation(
  nonce: string,
  explicitApiUrl?: string
): Promise<AttestationDocument> {
  try {
    const attestationDocumentBase64 = await fetchAttestationDocument(nonce, explicitApiUrl);

    // Get the API URL from the API layer where it's already set
    // First check explicit URL, then check both possible APIs
    const apiUrl = explicitApiUrl || getApiUrl();

    // With a local backend we get a fake attestation document, so we'll just pretend to authenticate it
    if (apiUrl && isLocalDevelopmentApiUrl(apiUrl)) {
      console.log("DEV MODE: Using fake attestation document");
      const fakeDocument = await fakeAuthenticate(attestationDocumentBase64);
      return fakeDocument as AttestationDocument;
    }

    // The real thing!
    const verifiedDocument = await authenticate(attestationDocumentBase64, awsRootCertDer, nonce);
    return verifiedDocument;
  } catch (error) {
    if (error instanceof AttestationClockSkewError) {
      console.error("Error verifying attestation document:", error);
      throw error;
    }
    if (error instanceof Error) {
      console.error("Error verifying attestation document:", error);
      throw new Error(`Couldn't process attestation document: ${error.message}`);
    } else {
      console.error("Error verifying attestation document:", error);
      throw new Error("Couldn't process attestation document.");
    }
  }
}
