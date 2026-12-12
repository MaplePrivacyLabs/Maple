import { describe, expect, test } from "bun:test";
import * as cbor from "cbor2";
import { parseDocumentData, parseDocumentPayload } from "../attestation";
import { encode } from "@stablelib/base64";

function validPayloadMap(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    module_id: "i-0123456789abcdef0-enc0123456789abcdef",
    digest: "SHA384",
    timestamp: 1700000000000,
    pcrs: new Map<number, Uint8Array>([[0, new Uint8Array(48).fill(0xaa)]]),
    certificate: new Uint8Array([1, 2, 3]),
    cabundle: [new Uint8Array([4, 5, 6])],
    public_key: new Uint8Array(32).fill(0x11),
    user_data: null,
    nonce: new Uint8Array(32).fill(0x22),
    ...overrides
  };
}

describe("attestation document validation", () => {
  test("parses a valid COSE_Sign1 envelope and attestation payload", async () => {
    const payloadBytes = cbor.encode(validPayloadMap({ extra_field: "ignored" }));
    const coseBytes = cbor.encode([
      new Uint8Array([0xa1, 0x01, 0x38, 0x22]),
      new Map(),
      payloadBytes,
      new Uint8Array(96).fill(0x55)
    ]);

    const parsed = await parseDocumentData(encode(coseBytes));
    expect(parsed.protected).toEqual(new Uint8Array([0xa1, 0x01, 0x38, 0x22]));
    expect(parsed.payload).toEqual(payloadBytes);
    expect(parsed.signature).toEqual(new Uint8Array(96).fill(0x55));

    const doc = await parseDocumentPayload(parsed.payload);
    expect(doc.module_id).toBe("i-0123456789abcdef0-enc0123456789abcdef");
    expect(doc.digest).toBe("SHA384");
    expect(doc.timestamp).toBe(1700000000000);
    expect(doc.pcrs.get(0)).toEqual(new Uint8Array(48).fill(0xaa));
    expect(doc.public_key).toEqual(new Uint8Array(32).fill(0x11));
    expect(doc.user_data).toBeNull();
    expect("extra_field" in doc).toBe(false);
  });

  test("rejects malformed COSE_Sign1 envelopes", async () => {
    await expect(parseDocumentData("")).rejects.toThrow("Failed to parse document data.");
    await expect(parseDocumentData("not-valid-base64!")).rejects.toThrow(
      "Failed to parse document data."
    );
    await expect(parseDocumentData(encode(cbor.encode({ not: "an-array" })))).rejects.toThrow(
      "Failed to parse document data."
    );
    await expect(
      parseDocumentData(
        encode(cbor.encode(["not-bytes", new Map(), new Uint8Array([1]), new Uint8Array([2])]))
      )
    ).rejects.toThrow("Failed to parse document data.");
  });

  test("rejects invalid attestation payload fields", async () => {
    const invalidPayloads: unknown[] = [
      null,
      [],
      validPayloadMap({ module_id: "" }),
      validPayloadMap({ digest: "SHA256" }),
      validPayloadMap({ timestamp: 1677721599 }),
      validPayloadMap({ timestamp: Number.NaN }),
      validPayloadMap({ pcrs: { 0: new Uint8Array(48) } }),
      validPayloadMap({ pcrs: new Map<unknown, unknown>([["0", new Uint8Array(48)]]) }),
      validPayloadMap({ pcrs: new Map<unknown, unknown>([[0, "not-bytes"]]) }),
      validPayloadMap({ certificate: "not-bytes" }),
      validPayloadMap({ cabundle: ["not-bytes"] }),
      validPayloadMap({ public_key: "not-bytes" }),
      validPayloadMap({ user_data: 123 }),
      validPayloadMap({ nonce: undefined })
    ];

    for (const invalid of invalidPayloads) {
      await expect(parseDocumentPayload(cbor.encode(invalid))).rejects.toThrow(
        "Failed to parse document payload."
      );
    }
  });
});
