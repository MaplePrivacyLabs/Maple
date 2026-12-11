import { deriveSessionKeys, type TransportV2SessionKeys } from "../src/lib/transportV2/crypto";
import {
  CHALLENGE_BYTES,
  TRAFFIC_KEY_BYTES,
  X25519_KEY_BYTES,
  TransportV2ProtocolError,
  concatBytes,
  utf8
} from "../src/lib/transportV2/protocol";

const HANDSHAKE_DOMAIN = utf8("opensecret/transport-v2/session/v1");
const ZERO = new Uint8Array([0]);

export interface TransportV2Transcript {
  challenge: Uint8Array;
  clientPublicKey: Uint8Array;
  serverPublicKey: Uint8Array;
}

function requireLength(value: Uint8Array, length: number, description: string): void {
  if (value.byteLength !== length) {
    throw new TransportV2ProtocolError(`${description} has an invalid length.`);
  }
}

async function digestTranscript(
  transcript: TransportV2Transcript,
  subtle: SubtleCrypto
): Promise<Uint8Array> {
  requireLength(transcript.challenge, CHALLENGE_BYTES, "Transport v2 challenge");
  requireLength(transcript.clientPublicKey, X25519_KEY_BYTES, "Transport v2 client public key");
  requireLength(transcript.serverPublicKey, X25519_KEY_BYTES, "Transport v2 server public key");
  return new Uint8Array(
    await subtle.digest(
      "SHA-256",
      concatBytes(
        HANDSHAKE_DOMAIN,
        ZERO,
        transcript.challenge,
        transcript.clientPublicKey,
        transcript.serverPublicKey
      )
    )
  );
}

/** Reproduces the legacy V2 key schedule so the backend's key and record vectors stay covered. */
export async function deriveTransportV2SessionKeysForTesting(
  sharedSecret: Uint8Array,
  transcript: TransportV2Transcript,
  subtle: SubtleCrypto = globalThis.crypto.subtle
): Promise<TransportV2SessionKeys> {
  requireLength(sharedSecret, TRAFFIC_KEY_BYTES, "Transport v2 shared secret");
  if (sharedSecret.every((byte) => byte === 0)) {
    throw new TransportV2ProtocolError("Transport v2 X25519 exchange is non-contributory.");
  }
  const digest = await digestTranscript(transcript, subtle);
  try {
    return await deriveSessionKeys(sharedSecret, transcript.challenge, digest, subtle);
  } finally {
    digest.fill(0);
  }
}
