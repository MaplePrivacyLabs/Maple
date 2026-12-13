type CryptoLike = {
  randomUUID?: () => string;
  getRandomValues?: <T extends ArrayBufferView>(array: T) => T;
};

export function formatUuidV4FromBytes(bytes: Uint8Array): string {
  if (bytes.length !== 16) {
    throw new Error(`Expected 16 random bytes for UUID v4, got ${bytes.length}`);
  }

  const copy = Uint8Array.from(bytes);
  // Set RFC 4122 version 4 and variant 1 bits.
  copy[6] = (copy[6] & 0x0f) | 0x40;
  copy[8] = (copy[8] & 0x3f) | 0x80;

  const hex = Array.from(copy, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export function uuidv4(cryptoImpl: CryptoLike | null = globalThis.crypto): string {
  if (typeof cryptoImpl?.randomUUID === "function") {
    return cryptoImpl.randomUUID();
  }

  if (typeof cryptoImpl?.getRandomValues === "function") {
    const bytes = new Uint8Array(16);
    cryptoImpl.getRandomValues(bytes);
    return formatUuidV4FromBytes(bytes);
  }

  throw new Error("Cryptographically secure random UUID generation is unavailable");
}
