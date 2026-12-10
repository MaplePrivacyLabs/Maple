import type { AttestationDocument } from "../../src/lib/attestation";
import {
  deriveTransportV3SessionKeys,
  v3AttestationUserData,
  v3TranscriptHash
} from "../../src/lib/transportV2/crypto";
import { x25519MlKem768 } from "../../src/lib/transportV2/keyExchange";
import {
  CHALLENGE_BYTES,
  decodeCanonicalBase64,
  decodeUtf8,
  encodeCanonicalBase64,
  utf8
} from "../../src/lib/transportV2/protocol";

export function mockV3AttestationDocument(
  nonce: Uint8Array,
  userData: Uint8Array,
  pcrs = new Map([[0, new Uint8Array(48).fill(0x41)]])
): AttestationDocument {
  return {
    module_id: "transport-v3-test",
    digest: "SHA384",
    timestamp: Date.now(),
    pcrs,
    certificate: new Uint8Array([1]),
    cabundle: [new Uint8Array([2])],
    public_key: null,
    user_data: userData,
    nonce
  };
}

interface MockV3SessionOptions {
  pcrs?: AttestationDocument["pcrs"];
  encodeServerHello?: (serverShare: Uint8Array) => Uint8Array;
  attestedRequestBody?: (requestBody: Uint8Array) => Uint8Array;
}

export async function mockV3Session(requestBody: Uint8Array, options: MockV3SessionOptions = {}) {
  const offer = JSON.parse(decodeUtf8(requestBody));
  const challenge = decodeCanonicalBase64(offer.challenge, CHALLENGE_BYTES);
  const clientShare = decodeCanonicalBase64(
    offer.key_shares[0].key_share,
    x25519MlKem768.CLIENT_SHARE_BYTES
  );
  const { serverShare, sharedSecret } = x25519MlKem768.serverRespondForTesting(clientShare);
  const serverHello =
    options.encodeServerHello?.(serverShare) ??
    utf8(
      JSON.stringify({
        key_exchange: x25519MlKem768.NAME,
        key_share: encodeCanonicalBase64(serverShare)
      })
    );
  const attestedRequestBody = options.attestedRequestBody?.(requestBody) ?? requestBody;
  const transcriptHash = await v3TranscriptHash(attestedRequestBody, serverHello);
  const keys = await deriveTransportV3SessionKeys(sharedSecret, challenge, transcriptHash);
  sharedSecret.fill(0);
  const document = mockV3AttestationDocument(
    challenge,
    v3AttestationUserData(transcriptHash),
    options.pcrs
  );
  const response = {
    version: 3,
    server_hello: encodeCanonicalBase64(serverHello),
    session_id: keys.sessionId,
    attestation_document: "mock-v3-document",
    expires_in_seconds: 3600
  };
  return { response, document, keys };
}
