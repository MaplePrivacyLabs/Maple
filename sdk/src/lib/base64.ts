const STANDARD_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

function buildDecodeTable(alphabet: string): Int16Array {
  const table = new Int16Array(128).fill(-1);
  for (let i = 0; i < alphabet.length; i += 1) {
    table[alphabet.charCodeAt(i)] = i;
  }
  return table;
}

const STANDARD_DECODE_TABLE = buildDecodeTable(STANDARD_ALPHABET);
const URL_SAFE_DECODE_TABLE = buildDecodeTable(URL_SAFE_ALPHABET);

// Chunk encoded characters before joining to stay fast on multi-megabyte uploads
// without building giant intermediate strings or risking argument-count limits.
const ENCODE_CHUNK_BYTES = 24_576; // multiple of 3 -> 32,768 base64 chars

function encodeWithAlphabet(data: Uint8Array, alphabet: string): string {
  if (data.length === 0) {
    return "";
  }
  const chunks: string[] = [];
  for (let offset = 0; offset < data.length; offset += ENCODE_CHUNK_BYTES) {
    const end = Math.min(offset + ENCODE_CHUNK_BYTES, data.length);
    const sliceLen = end - offset;
    const out: string[] = new Array(Math.ceil(sliceLen / 3) * 4);
    let op = 0;
    let i = offset;
    const fullEnd = end - (sliceLen % 3);
    for (; i < fullEnd; i += 3) {
      const triple = (data[i] << 16) | (data[i + 1] << 8) | data[i + 2];
      out[op++] = alphabet[(triple >>> 18) & 63];
      out[op++] = alphabet[(triple >>> 12) & 63];
      out[op++] = alphabet[(triple >>> 6) & 63];
      out[op++] = alphabet[triple & 63];
    }
    const rem = end - i;
    if (rem === 1) {
      const triple = data[i] << 16;
      out[op++] = alphabet[(triple >>> 18) & 63];
      out[op++] = alphabet[(triple >>> 12) & 63];
      out[op++] = "=";
      out[op++] = "=";
    } else if (rem === 2) {
      const triple = (data[i] << 16) | (data[i + 1] << 8);
      out[op++] = alphabet[(triple >>> 18) & 63];
      out[op++] = alphabet[(triple >>> 12) & 63];
      out[op++] = alphabet[(triple >>> 6) & 63];
      out[op++] = "=";
    }
    chunks.push(out.join(""));
  }
  return chunks.join("");
}

function decodeChar(code: number, table: Int16Array): number {
  if (code >= 128) {
    return -1;
  }
  return table[code];
}

function decodeWithTable(input: string, table: Int16Array): Uint8Array {
  if (input.length === 0) {
    return new Uint8Array(0);
  }
  if (input.length % 4 !== 0) {
    throw new Error("Base64: invalid length");
  }

  let padding = 0;
  if (input.charCodeAt(input.length - 1) === 61 /* '=' */) {
    padding = 1;
    if (input.charCodeAt(input.length - 2) === 61 /* '=' */) {
      padding = 2;
    }
  }

  const outLength = (input.length / 4) * 3 - padding;
  const out = new Uint8Array(outLength);
  let op = 0;
  const fullQuartetsEnd = padding > 0 ? input.length - 4 : input.length;

  for (let i = 0; i < fullQuartetsEnd; i += 4) {
    const v0 = decodeChar(input.charCodeAt(i), table);
    const v1 = decodeChar(input.charCodeAt(i + 1), table);
    const v2 = decodeChar(input.charCodeAt(i + 2), table);
    const v3 = decodeChar(input.charCodeAt(i + 3), table);
    if ((v0 | v1 | v2 | v3) < 0) {
      throw new Error("Base64: invalid character");
    }
    const triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
    out[op++] = (triple >>> 16) & 0xff;
    out[op++] = (triple >>> 8) & 0xff;
    out[op++] = triple & 0xff;
  }

  if (padding === 1) {
    const i = fullQuartetsEnd;
    const v0 = decodeChar(input.charCodeAt(i), table);
    const v1 = decodeChar(input.charCodeAt(i + 1), table);
    const v2 = decodeChar(input.charCodeAt(i + 2), table);
    if ((v0 | v1 | v2) < 0) {
      throw new Error("Base64: invalid character");
    }
    if ((v2 & 0x03) !== 0) {
      throw new Error("Base64: non-canonical padding bits");
    }
    out[op++] = ((v0 << 2) | (v1 >>> 4)) & 0xff;
    out[op++] = ((v1 << 4) | (v2 >>> 2)) & 0xff;
  } else if (padding === 2) {
    const i = fullQuartetsEnd;
    const v0 = decodeChar(input.charCodeAt(i), table);
    const v1 = decodeChar(input.charCodeAt(i + 1), table);
    if ((v0 | v1) < 0) {
      throw new Error("Base64: invalid character");
    }
    if ((v1 & 0x0f) !== 0) {
      throw new Error("Base64: non-canonical padding bits");
    }
    out[op++] = ((v0 << 2) | (v1 >>> 4)) & 0xff;
  }

  return out;
}

export function encode(data: Uint8Array): string {
  return encodeWithAlphabet(data, STANDARD_ALPHABET);
}

export function decode(input: string): Uint8Array {
  return decodeWithTable(input, STANDARD_DECODE_TABLE);
}

export function encodeURLSafe(data: Uint8Array): string {
  return encodeWithAlphabet(data, URL_SAFE_ALPHABET);
}

export function decodeURLSafe(input: string): Uint8Array {
  return decodeWithTable(input, URL_SAFE_DECODE_TABLE);
}
