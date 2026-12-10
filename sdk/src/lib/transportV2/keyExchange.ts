import { ml_kem768 } from "@noble/post-quantum/ml-kem.js";
import nacl from "tweetnacl";
import {
  TransportV2ProtocolError,
  concatBytes,
  X25519MLKEM768_NAME,
  X25519MLKEM768_SERVER_SHARE_BYTES
} from "./protocol";

export { X25519MLKEM768_NAME, X25519MLKEM768_SERVER_SHARE_BYTES } from "./protocol";

export const ML_KEM_768_PUBLIC_KEY_BYTES = 1184;
export const ML_KEM_768_CIPHERTEXT_BYTES = 1088;
export const ML_KEM_768_SECRET_KEY_BYTES = 2400;
export const X25519MLKEM768_CLIENT_SHARE_BYTES = 1216;
export const X25519MLKEM768_SHARED_SECRET_BYTES = 64;

const ZERO_X25519_SECRET = new Uint8Array(nacl.scalarMult.groupElementLength);

export class X25519MlKem768ClientState {
  constructor(
    readonly mlKemSecretKey: Uint8Array,
    readonly x25519SecretKey: Uint8Array
  ) {}

  wipe(): void {
    this.mlKemSecretKey.fill(0);
    this.x25519SecretKey.fill(0);
  }
}

export interface KeyExchange<State extends { wipe(): void }> {
  readonly NAME: string;
  readonly CLIENT_SHARE_BYTES: number;
  readonly SERVER_SHARE_BYTES: number;
  clientStart(): { clientShare: Uint8Array; state: State };
  clientFinish(state: State, serverShare: Uint8Array): Uint8Array;
}

interface ServerResponseOptions {
  encapsulationSeed?: Uint8Array;
  x25519SecretKey?: Uint8Array;
}

function x25519SharedSecret(secretKey: Uint8Array, peerPublicKey: Uint8Array): Uint8Array {
  const sharedSecret = nacl.scalarMult(secretKey, peerPublicKey);
  if (nacl.verify(sharedSecret, ZERO_X25519_SECRET)) {
    sharedSecret.fill(0);
    throw new TransportV2ProtocolError("Transport v3 X25519 exchange is non-contributory.");
  }
  return sharedSecret;
}

export const x25519MlKem768 = {
  NAME: X25519MLKEM768_NAME,
  CLIENT_SHARE_BYTES: X25519MLKEM768_CLIENT_SHARE_BYTES,
  SERVER_SHARE_BYTES: X25519MLKEM768_SERVER_SHARE_BYTES,

  clientStart(): { clientShare: Uint8Array; state: X25519MlKem768ClientState } {
    const clientShare = new Uint8Array(X25519MLKEM768_CLIENT_SHARE_BYTES);
    const x25519 = nacl.box.keyPair();
    try {
      const mlKem = ml_kem768.keygen();
      clientShare.set(mlKem.publicKey);
      clientShare.set(x25519.publicKey, ML_KEM_768_PUBLIC_KEY_BYTES);
      const state = new X25519MlKem768ClientState(mlKem.secretKey, x25519.secretKey);
      return { clientShare, state };
    } catch (error) {
      x25519.secretKey.fill(0);
      throw error;
    }
  },

  clientFinish(state: X25519MlKem768ClientState, serverShare: Uint8Array): Uint8Array {
    try {
      if (serverShare.byteLength !== X25519MLKEM768_SERVER_SHARE_BYTES) {
        throw new TransportV2ProtocolError("Transport v3 server key share has an invalid length.");
      }

      const ciphertext = serverShare.subarray(0, ML_KEM_768_CIPHERTEXT_BYTES);
      const peerPublicKey = serverShare.subarray(ML_KEM_768_CIPHERTEXT_BYTES);
      const x25519Secret = x25519SharedSecret(state.x25519SecretKey, peerPublicKey);
      try {
        const mlKemSecret = ml_kem768.decapsulate(ciphertext, state.mlKemSecretKey);
        try {
          return concatBytes(mlKemSecret, x25519Secret);
        } finally {
          mlKemSecret.fill(0);
        }
      } finally {
        x25519Secret.fill(0);
      }
    } finally {
      state.wipe();
    }
  },

  /** @internal Mock enclave response for tests. */
  serverRespondForTesting(
    clientShare: Uint8Array,
    options: ServerResponseOptions = {}
  ): { serverShare: Uint8Array; sharedSecret: Uint8Array } {
    if (clientShare.byteLength !== X25519MLKEM768_CLIENT_SHARE_BYTES) {
      throw new TransportV2ProtocolError("Transport v3 client key share has an invalid length.");
    }

    const mlKemPublicKey = clientShare.subarray(0, ML_KEM_768_PUBLIC_KEY_BYTES);
    const peerPublicKey = clientShare.subarray(ML_KEM_768_PUBLIC_KEY_BYTES);
    const x25519SecretKey = options.x25519SecretKey
      ? new Uint8Array(options.x25519SecretKey)
      : nacl.randomBytes(nacl.scalarMult.scalarLength);
    try {
      const x25519PublicKey = nacl.scalarMult.base(x25519SecretKey);
      const x25519Secret = x25519SharedSecret(x25519SecretKey, peerPublicKey);
      try {
        const mlKem = ml_kem768.encapsulate(mlKemPublicKey, options.encapsulationSeed);
        try {
          return {
            serverShare: concatBytes(mlKem.cipherText, x25519PublicKey),
            sharedSecret: concatBytes(mlKem.sharedSecret, x25519Secret)
          };
        } finally {
          mlKem.sharedSecret.fill(0);
        }
      } finally {
        x25519Secret.fill(0);
      }
    } finally {
      x25519SecretKey.fill(0);
    }
  }
} satisfies KeyExchange<X25519MlKem768ClientState> & {
  serverRespondForTesting(
    clientShare: Uint8Array,
    options?: ServerResponseOptions
  ): { serverShare: Uint8Array; sharedSecret: Uint8Array };
};
