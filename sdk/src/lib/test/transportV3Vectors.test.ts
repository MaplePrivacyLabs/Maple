import { x25519 } from "@noble/curves/ed25519.js";
import { ml_kem768 } from "@noble/post-quantum/ml-kem.js";
import { ChaCha20Poly1305 } from "@stablelib/chacha20poly1305";
import { describe, expect, test } from "bun:test";
import { createHash, createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import sessionVector from "../../../test/fixtures/transport-v3/v3_session.json";
import exchangeVector from "../../../test/fixtures/transport-v3/x25519mlkem768.json";
import {
  createTransportV2ResponseOpener,
  deriveTransportV3SessionKeys,
  encryptTransportV2Request,
  encryptTransportV2ResponseForTesting,
  v3AttestationUserData,
  v3TranscriptHash
} from "../transportV2/crypto";
import {
  ML_KEM_768_CIPHERTEXT_BYTES,
  ML_KEM_768_SECRET_KEY_BYTES,
  X25519MLKEM768_CLIENT_SHARE_BYTES,
  X25519MLKEM768_SERVER_SHARE_BYTES,
  X25519MLKEM768_SHARED_SECRET_BYTES,
  X25519MlKem768ClientState,
  x25519MlKem768
} from "../transportV2/keyExchange";
import {
  RECORD_NONCE_BYTES,
  REQUEST_ID_BYTES,
  X25519_KEY_BYTES,
  bytesToHex,
  concatBytes,
  decodeCanonicalBase64,
  utf8
} from "../transportV2/protocol";

const FIXTURES = resolve(import.meta.dir, "../../../test/fixtures/transport-v3");
const ZERO = new Uint8Array([0]);
const ORDER_8_POINT = "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800";

function fromHex(hex: string): Uint8Array {
  return new Uint8Array(Buffer.from(hex, "hex"));
}

function vectorState(vector: typeof exchangeVector | typeof sessionVector) {
  return new X25519MlKem768ClientState(
    fromHex(vector.ml_kem_secret_key),
    fromHex(vector.client_x25519_secret)
  );
}

function expectWiped(state: X25519MlKem768ClientState) {
  expect(state.mlKemSecretKey).toEqual(new Uint8Array(ML_KEM_768_SECRET_KEY_BYTES));
  expect(state.x25519SecretKey).toEqual(new Uint8Array(X25519_KEY_BYTES));
}

describe("Transport V3 backend vectors", () => {
  test.each([
    ["x25519mlkem768.json", "eebc70273d44085f80757e132e229841cbdaa8250a293e8a95d964ec4afa2960"],
    ["v3_session.json", "5edc6c57f0a53be66336f50571118f64cc11f0af063f6478eff3be6b4dd75362"]
  ])("%s matches the backend fixture byte for byte", (file, expectedDigest) => {
    const bytes = readFileSync(resolve(FIXTURES, file));
    const digest = createHash("sha256").update(bytes).digest("hex");
    expect(digest).toBe(expectedDigest);
  });

  test("reproduces the ML-KEM key, both shares, and both parts of the shared secret", () => {
    const mlKem = ml_kem768.keygen(fromHex(exchangeVector.ml_kem_seed));
    const clientX25519 = x25519.getPublicKey(fromHex(exchangeVector.client_x25519_secret));
    const clientShare = concatBytes(mlKem.publicKey, clientX25519);
    expect(bytesToHex(mlKem.secretKey)).toBe(exchangeVector.ml_kem_secret_key);
    expect(bytesToHex(clientShare)).toBe(exchangeVector.client_share);

    const { serverShare, sharedSecret } = x25519MlKem768.serverRespondForTesting(clientShare, {
      encapsulationSeed: fromHex(exchangeVector.encapsulation_seed),
      x25519SecretKey: fromHex(exchangeVector.server_x25519_secret)
    });
    expect(bytesToHex(serverShare)).toBe(exchangeVector.server_share);
    expect(bytesToHex(sharedSecret.subarray(0, -X25519_KEY_BYTES))).toBe(
      exchangeVector.ml_kem_shared_secret
    );
    expect(bytesToHex(sharedSecret.subarray(-X25519_KEY_BYTES))).toBe(
      exchangeVector.x25519_shared_secret
    );
    expect(bytesToHex(sharedSecret)).toBe(exchangeVector.shared_secret);

    const state = new X25519MlKem768ClientState(
      mlKem.secretKey,
      fromHex(exchangeVector.client_x25519_secret)
    );
    const finished = x25519MlKem768.clientFinish(state, fromHex(exchangeVector.server_share));
    expect(finished).toEqual(sharedSecret);
  });

  test("reproduces the attestation binding and derives keys for V2 records", async () => {
    const mlKem = ml_kem768.keygen(fromHex(sessionVector.ml_kem_seed));
    expect(bytesToHex(mlKem.secretKey)).toBe(sessionVector.ml_kem_secret_key);
    const challenge = fromHex(sessionVector.challenge);
    const requestBody = utf8(sessionVector.request_body);
    const serverHello = utf8(sessionVector.server_hello);
    const transcriptHash = await v3TranscriptHash(requestBody, serverHello);
    expect(bytesToHex(transcriptHash)).toBe(sessionVector.transcript_hash);

    const userData = v3AttestationUserData(transcriptHash);
    expect(userData.byteLength).toBe(78);
    expect(bytesToHex(userData)).toBe(sessionVector.user_data);

    const [{ key_share: clientKeyShare }] = JSON.parse(sessionVector.request_body).key_shares;
    const { key_share: serverKeyShare } = JSON.parse(sessionVector.server_hello);
    const clientShare = decodeCanonicalBase64(clientKeyShare, X25519MLKEM768_CLIENT_SHARE_BYTES);
    const serverShare = decodeCanonicalBase64(serverKeyShare, X25519MLKEM768_SERVER_SHARE_BYTES);
    const server = x25519MlKem768.serverRespondForTesting(clientShare, {
      encapsulationSeed: fromHex(sessionVector.encapsulation_seed),
      x25519SecretKey: fromHex(sessionVector.server_x25519_secret)
    });
    const sharedSecret = x25519MlKem768.clientFinish(vectorState(sessionVector), serverShare);
    expect(server.serverShare).toEqual(serverShare);
    expect(server.sharedSecret).toEqual(sharedSecret);
    expect(bytesToHex(sharedSecret.subarray(0, -X25519_KEY_BYTES))).toBe(
      sessionVector.ml_kem_shared_secret
    );
    expect(bytesToHex(sharedSecret.subarray(-X25519_KEY_BYTES))).toBe(
      sessionVector.x25519_shared_secret
    );
    expect(bytesToHex(sharedSecret)).toBe(sessionVector.shared_secret);

    const keys = await deriveTransportV3SessionKeys(sharedSecret, challenge, transcriptHash);
    expect(keys.sessionId).toBe(sessionVector.session_id);
    expect(bytesToHex(keys.sessionIdBytes)).toBe(sessionVector.session_id);
    expect(bytesToHex(keys.requestKey)).toBe(sessionVector.request_key);
    expect(bytesToHex(keys.responseKey)).toBe(sessionVector.response_key);

    const requestId = new Uint8Array(REQUEST_ID_BYTES).fill(0x55);
    const requestPlaintext = utf8("vector request");
    const request = await encryptTransportV2Request(keys, requestId, requestPlaintext);
    expect(request.subarray(0, REQUEST_ID_BYTES)).toEqual(requestId);

    // Open the request as the enclave would, using the V2 record labels.
    const context = concatBytes(keys.sessionIdBytes, requestId);
    const requestInfo = concatBytes(
      utf8("opensecret/transport-v2/request-subkey/v1"),
      ZERO,
      context
    );
    const requestSubkey = createHmac("sha256", keys.requestKey)
      .update(requestInfo)
      .update(new Uint8Array([1]))
      .digest();
    const requestAad = concatBytes(
      utf8("opensecret/transport-v2/request-record/v1"),
      ZERO,
      context
    );
    const cipher = new ChaCha20Poly1305(requestSubkey);
    const opened = cipher.open(
      new Uint8Array(RECORD_NONCE_BYTES),
      request.subarray(REQUEST_ID_BYTES),
      requestAad
    );
    expect(opened).toEqual(requestPlaintext);
    cipher.clean();

    const responsePlaintext = utf8("vector response");
    const response = await encryptTransportV2ResponseForTesting(
      keys,
      requestId,
      0n,
      responsePlaintext
    );
    const opener = await createTransportV2ResponseOpener(keys, requestId);
    expect(opener.openNext(response)).toEqual(responsePlaintext);
    opener.dispose();
  });
});

describe("Transport V3 key exchange", () => {
  test("agrees on a fresh shared secret and wipes the client state", () => {
    const { clientShare, state } = x25519MlKem768.clientStart();
    expect(clientShare.byteLength).toBe(X25519MLKEM768_CLIENT_SHARE_BYTES);
    const { serverShare, sharedSecret } = x25519MlKem768.serverRespondForTesting(clientShare);
    expect(serverShare.byteLength).toBe(X25519MLKEM768_SERVER_SHARE_BYTES);
    const finished = x25519MlKem768.clientFinish(state, serverShare);
    expect(finished.byteLength).toBe(X25519MLKEM768_SHARED_SECRET_BYTES);
    expect(finished).toEqual(sharedSecret);
    expectWiped(state);
  });

  test.each([1119, 1121])("rejects a %i-byte server share and wipes the client state", (length) => {
    const state = vectorState(exchangeVector);
    expect(() => x25519MlKem768.clientFinish(state, new Uint8Array(length))).toThrow(
      /server key share has an invalid length/
    );
    expectWiped(state);
  });

  test.each([
    ["all-zero", new Uint8Array(X25519_KEY_BYTES)],
    ["non-zero order-8", fromHex(ORDER_8_POINT)]
  ])("rejects the %s X25519 peer key and wipes the client state", (_label, publicKey) => {
    const state = vectorState(exchangeVector);
    const serverShare = fromHex(exchangeVector.server_share);
    serverShare.set(publicKey, ML_KEM_768_CIPHERTEXT_BYTES);
    expect(() => x25519MlKem768.clientFinish(state, serverShare)).toThrow(/non-contributory/);
    expectWiped(state);
  });

  test("implicitly rejects a corrupted ML-KEM ciphertext", () => {
    const serverShare = fromHex(exchangeVector.server_share);
    serverShare[0] ^= 1;
    const state = vectorState(exchangeVector);
    const sharedSecret = x25519MlKem768.clientFinish(state, serverShare);
    expect(sharedSecret.byteLength).toBe(X25519MLKEM768_SHARED_SECRET_BYTES);
    expect(bytesToHex(sharedSecret.subarray(0, -X25519_KEY_BYTES))).not.toBe(
      exchangeVector.ml_kem_shared_secret
    );
    expect(bytesToHex(sharedSecret.subarray(-X25519_KEY_BYTES))).toBe(
      exchangeVector.x25519_shared_secret
    );
    expectWiped(state);
  });
});

describe("Transport V3 transcript and key schedule", () => {
  test("rejects an empty shared secret", async () => {
    const challenge = fromHex(sessionVector.challenge);
    const transcriptHash = fromHex(sessionVector.transcript_hash);
    await expect(
      deriveTransportV3SessionKeys(new Uint8Array(), challenge, transcriptHash)
    ).rejects.toThrow(/shared secret is empty/);
  });

  test("requires a 32-byte challenge and transcript hash", async () => {
    const sharedSecret = fromHex(sessionVector.shared_secret);
    const challenge = fromHex(sessionVector.challenge);
    const transcriptHash = fromHex(sessionVector.transcript_hash);
    const shortValue = new Uint8Array(31);
    await expect(
      deriveTransportV3SessionKeys(sharedSecret, shortValue, transcriptHash)
    ).rejects.toThrow(/challenge has an invalid length/);
    await expect(deriveTransportV3SessionKeys(sharedSecret, challenge, shortValue)).rejects.toThrow(
      /transcript hash has an invalid length/
    );
    expect(() => v3AttestationUserData(shortValue)).toThrow(
      /transcript hash has an invalid length/
    );
  });
});
