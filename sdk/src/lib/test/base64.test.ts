import { describe, expect, test } from "bun:test";
import { decode, decodeURLSafe, encode, encodeURLSafe } from "../base64";

const utf8 = (s: string) => new TextEncoder().encode(s);

describe("RFC 4648 base64 & base64url", () => {
  test("matches RFC 4648 section 10 test vectors", () => {
    const vectors: Array<[string, string]> = [
      ["", ""],
      ["f", "Zg=="],
      ["fo", "Zm8="],
      ["foo", "Zm9v"],
      ["foob", "Zm9vYg=="],
      ["fooba", "Zm9vYmE="],
      ["foobar", "Zm9vYmFy"]
    ];
    for (const [plain, b64] of vectors) {
      expect(encode(utf8(plain))).toBe(b64);
      expect(decode(b64)).toEqual(utf8(plain));
      expect(encodeURLSafe(utf8(plain))).toBe(b64);
      expect(decodeURLSafe(b64)).toEqual(utf8(plain));
    }
  });

  test("distinguishes standard (+/) and URL-safe (-_) alphabets", () => {
    const bytes = new Uint8Array([0xfb, 0xff, 0xbf, 0xfb, 0xef, 0xbf]);
    const std = encode(bytes);
    const url = encodeURLSafe(bytes);
    expect(std).toBe("+/+/+++/");
    expect(url).toBe("-_-_---_");
    expect(decode(std)).toEqual(bytes);
    expect(decodeURLSafe(url)).toEqual(bytes);
    expect(() => decode(url)).toThrow();
    expect(() => decodeURLSafe(std)).toThrow();
  });

  test("round-trips all byte values and large multi-chunk payloads", () => {
    const allBytes = new Uint8Array(256);
    for (let i = 0; i < 256; i += 1) {
      allBytes[i] = i;
    }
    expect(decode(encode(allBytes))).toEqual(allBytes);
    expect(decodeURLSafe(encodeURLSafe(allBytes))).toEqual(allBytes);

    // Larger than ENCODE_CHUNK_BYTES (24,576) and non-multiple of 3
    const large = new Uint8Array(200_005);
    for (let i = 0; i < large.length; i += 1) {
      large[i] = (i * 31) & 0xff;
    }
    expect(decode(encode(large))).toEqual(large);
    expect(decodeURLSafe(encodeURLSafe(large))).toEqual(large);
  });

  test("rejects invalid length, padding, characters, and non-canonical trailing bits", () => {
    const invalidInputs = [
      "Zg", // unpadded / length % 4 !== 0
      "Zm8", // length % 4 !== 0
      "====", // excessive padding
      "Z===", // excessive padding
      "Zm=v", // padding in middle
      "Zm9=", // non-zero trailing 2 bits (0x3d & 0x03 === 1)
      "Zh==", // non-zero trailing 4 bits (0x21 & 0x0f === 1)
      "Zm9v\n", // whitespace
      "Zm9 ", // space
      "Zm9v!", // punctuation
      "Zm9\u00e9" // non-ASCII
    ];
    for (const bad of invalidInputs) {
      expect(() => decode(bad)).toThrow();
      expect(() => decodeURLSafe(bad)).toThrow();
    }
  });
});
