import { describe, expect, test } from "bun:test";
import { formatUuidV4FromBytes, uuidv4 } from "./uuid";

const UUID_V4_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

describe("uuidv4", () => {
  test("returns a valid RFC 4122 v4 UUID using Web Crypto", () => {
    const id1 = uuidv4();
    const id2 = uuidv4();

    expect(id1).toMatch(UUID_V4_RE);
    expect(id2).toMatch(UUID_V4_RE);
    expect(id1).not.toBe(id2);
  });

  test("falls back to crypto.getRandomValues when randomUUID is unavailable", () => {
    const id = uuidv4({
      getRandomValues<T extends ArrayBufferView>(array: T): T {
        const view = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
        for (let i = 0; i < view.length; i += 1) {
          view[i] = i;
        }
        return array;
      }
    });

    expect(id).toBe("00010203-0405-4607-8809-0a0b0c0d0e0f");
    expect(id).toMatch(UUID_V4_RE);
  });

  test("sets version 4 and RFC 4122 variant bits regardless of input bytes", () => {
    const allZero = formatUuidV4FromBytes(new Uint8Array(16).fill(0x00));
    const allOnes = formatUuidV4FromBytes(new Uint8Array(16).fill(0xff));

    expect(allZero).toBe("00000000-0000-4000-8000-000000000000");
    expect(allOnes).toBe("ffffffff-ffff-4fff-bfff-ffffffffffff");
  });

  test("throws when no CSPRNG is available instead of falling back to Math.random", () => {
    expect(() => uuidv4({})).toThrow(
      "Cryptographically secure random UUID generation is unavailable"
    );
    expect(() => uuidv4(null)).toThrow(
      "Cryptographically secure random UUID generation is unavailable"
    );
  });
});
