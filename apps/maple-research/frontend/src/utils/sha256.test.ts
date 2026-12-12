import { describe, expect, test } from "bun:test";
import { sha256Hex } from "./sha256";

describe("sha256Hex", () => {
  test("matches standard NIST SHA-256 test vectors", async () => {
    expect(await sha256Hex("")).toBe(
      "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    expect(await sha256Hex("abc")).toBe(
      "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
  });

  test("produces lowercase 64-char hex digest for UUID nonces", async () => {
    const hash = await sha256Hex("550e8400-e29b-41d4-a716-446655440000");
    expect(hash).toBe("a3a9e1ed9732cab28868127be00f1ce921acaefdd5c3b23a6e9e0072bd9c1a34");
  });
});
