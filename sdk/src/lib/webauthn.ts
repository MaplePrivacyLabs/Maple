import { decodeURLSafe, encodeURLSafe } from "@stablelib/base64";

/**
 * WebAuthn options and credentials as OpenSecret sends and accepts them: the
 * browser's own option and credential shapes, with every binary field as
 * unpadded Base64URL text.
 */

export type PasskeyCredentialDescriptorJSON = {
  type: "public-key";
  id: string;
  transports?: AuthenticatorTransport[];
};

export type PasskeyCreationOptionsJSON = {
  rp: { id?: string; name: string };
  user: { id: string; name: string; displayName: string };
  challenge: string;
  pubKeyCredParams: { type: "public-key"; alg: number }[];
  timeout?: number;
  excludeCredentials?: PasskeyCredentialDescriptorJSON[];
  authenticatorSelection?: AuthenticatorSelectionCriteria;
  attestation?: AttestationConveyancePreference;
  extensions?: AuthenticationExtensionsClientInputs;
};

export type PasskeyRequestOptionsJSON = {
  challenge: string;
  timeout?: number;
  rpId: string;
  /** Absent when the server does not restrict which credentials may be used. */
  allowCredentials?: PasskeyCredentialDescriptorJSON[];
  userVerification: UserVerificationRequirement;
  extensions?: AuthenticationExtensionsClientInputs;
};

export type PasskeyRegistrationCredentialJSON = {
  id: string;
  rawId: string;
  type: string;
  response: {
    attestationObject: string;
    clientDataJSON: string;
    transports?: string[];
  };
};

export type PasskeyAssertionCredentialJSON = {
  id: string;
  rawId: string;
  type: string;
  response: {
    authenticatorData: string;
    clientDataJSON: string;
    signature: string;
    userHandle?: string;
  };
};

export function encodeBase64Url(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  return encodeURLSafe(view).replace(/=+$/u, "");
}

export function decodeBase64Url(value: string): ArrayBuffer {
  const padding = "=".repeat((4 - (value.length % 4)) % 4);
  const bytes = decodeURLSafe(value + padding);
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

function decodeDescriptor(
  descriptor: PasskeyCredentialDescriptorJSON
): PublicKeyCredentialDescriptor {
  return { ...descriptor, id: decodeBase64Url(descriptor.id) };
}

/** Turns `public_key_options` from `register/start` into `navigator.credentials.create({ publicKey })` input. */
export function decodePasskeyCreationOptions(
  options: PasskeyCreationOptionsJSON
): PublicKeyCredentialCreationOptions {
  return {
    ...options,
    challenge: decodeBase64Url(options.challenge),
    user: { ...options.user, id: decodeBase64Url(options.user.id) },
    excludeCredentials: options.excludeCredentials?.map(decodeDescriptor)
  };
}

/** Turns `public_key_options` from `/login/v2` into `navigator.credentials.get({ publicKey })` input. */
export function decodePasskeyRequestOptions(
  options: PasskeyRequestOptionsJSON
): PublicKeyCredentialRequestOptions {
  return {
    ...options,
    challenge: decodeBase64Url(options.challenge),
    allowCredentials: options.allowCredentials?.map(decodeDescriptor)
  };
}

/**
 * Client extension results are left out: OpenSecret requests no extensions
 * whose outputs it reads.
 */
export function encodePasskeyRegistration(
  credential: PublicKeyCredential
): PasskeyRegistrationCredentialJSON {
  const response = credential.response as AuthenticatorAttestationResponse;
  return {
    id: credential.id,
    rawId: encodeBase64Url(credential.rawId),
    type: credential.type,
    response: {
      attestationObject: encodeBase64Url(response.attestationObject),
      clientDataJSON: encodeBase64Url(response.clientDataJSON),
      transports: response.getTransports?.()
    }
  };
}

export function encodePasskeyAssertion(
  credential: PublicKeyCredential
): PasskeyAssertionCredentialJSON {
  const response = credential.response as AuthenticatorAssertionResponse;
  const userHandle =
    response.userHandle && response.userHandle.byteLength > 0
      ? encodeBase64Url(response.userHandle)
      : undefined;
  return {
    id: credential.id,
    rawId: encodeBase64Url(credential.rawId),
    type: credential.type,
    response: {
      authenticatorData: encodeBase64Url(response.authenticatorData),
      clientDataJSON: encodeBase64Url(response.clientDataJSON),
      signature: encodeBase64Url(response.signature),
      userHandle
    }
  };
}
