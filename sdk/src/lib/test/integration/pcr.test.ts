import { expect, test, mock, afterAll } from "bun:test";
import {
  Pcr0ValidationError,
  isStaticAllowlistPcrConfig,
  requireTrustedPcr0,
  serializePcrConfig,
  snapshotPcrConfig,
  validatePcr0Hash,
  type PcrConfig
} from "../../pcr";

// Mock localStorage and other browser APIs
const storageMock = () => {
  const storage: Record<string, string> = {};
  return {
    getItem: (key: string) => storage[key] ?? null,
    setItem: (key: string, value: string) => {
      storage[key] = value;
    },
    removeItem: (key: string) => {
      delete storage[key];
    },
    clear: () => {
      Object.keys(storage).forEach((key) => delete storage[key]);
    },
    key: (i: number) => Object.keys(storage)[i] || null,
    length: Object.keys(storage).length
  } as Storage;
};

// Set up global mocks
global.localStorage = storageMock();
global.sessionStorage = storageMock();

// Sample PCR0 values for testing
const VALID_PCR0_PROD =
  "21d27bd19cdd02632485a6e8874753e42cf7f098f1335bb62a9c23e7f64da9100c02dba582da17ac68052fa6be16b7a9";
const VALID_PCR0_PROD_ROLLBACK =
  "643b3c293a4eac11ec14ab405d2405e46cb714263a12da6c62f485a0fa395cb3c3d5ef07b18d39a1f9715f25e7943b66";
const VALID_PCR0_DEV =
  "a95956c3fb9457e509be6d614ffefcddf98fe594f77bb6a56891fc1f5bdec41da2add13db22e0908363c8d0929c04def";
const CUSTOM_PCR0 = "ab".repeat(48);
const CUSTOM_PCR0_DEV = "cd".repeat(48);

// Verified PCR0 with matching signature
const VERIFIED_PCR0 =
  "cc88f0edbccb5c92a46a2c4ba542c624123a793b002d1150153def94e34f3daa288f70162a8d163c5d36b31269624cb7";
const VERIFIED_PCR1 =
  "e45de6f4e9809176f6adc68df999f87f32a602361247d5819d1edf11ac5a403cfbb609943705844251af85713a17c83a";
const VERIFIED_PCR2 =
  "7f3c7df92680edd708d19a25784d18883381cc34e16d3fe9079f7f117970ccb2eb4f403875f1340558f86a58edcdcea9";
const VERIFIED_SIGNATURE =
  "sWjjc3Plp+yYjVW45Cs7MlYjCvlx4JiYB/BKwdCLgFHqY3N+gWsGu4JNWj6PHG9FxsW1i3gGaAikh4KhYYS+ynx3wVts3HrYtsipuFkVwUVFi1BpC8foMhUFgDDPOvRa";

// Mock the fetch API for remote attestation with real values
const originalFetch = global.fetch;

// Create a more complete Response-like object for TypeScript
function createMockResponse(data: any, status = 200, ok = true, redirected = false): Response {
  return {
    ok,
    status,
    statusText: ok ? "OK" : "Not Found",
    headers: new Headers(),
    body: null,
    bodyUsed: false,
    redirected,
    type: "basic" as ResponseType,
    url: "",
    json: async () => data,
    text: async () => JSON.stringify(data),
    arrayBuffer: async () => new ArrayBuffer(0),
    blob: async () => new Blob(),
    formData: async () => new FormData(),
    clone: function () {
      return this;
    }
  } as Response;
}

// Use more precise typing for the mock function
global.fetch = mock(async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
  const url =
    typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;

  if (url.includes("pcr")) {
    return createMockResponse([
      {
        PCR0: VERIFIED_PCR0,
        PCR1: VERIFIED_PCR1,
        PCR2: VERIFIED_PCR2,
        timestamp: 1743710235,
        signature: VERIFIED_SIGNATURE
      }
    ]);
  }
  return createMockResponse(null, 404, false);
});

// Basic tests for PCR validation
test("validates known production PCR0 values", async () => {
  const result = await validatePcr0Hash(VALID_PCR0_PROD);
  expect(result.isMatch).toBe(true);
  expect(result.text).toBe("PCR0 matches a known good value");
});

test("validates known development PCR0 values", async () => {
  const result = await validatePcr0Hash(VALID_PCR0_DEV, {
    environment: "development",
    remoteAttestation: false
  });
  expect(result.isMatch).toBe(true);
  expect(result.text).toBe("PCR0 matches development enclave");
});

test("defaults to production and rejects development PCR0 values", async () => {
  const result = await validatePcr0Hash(VALID_PCR0_DEV, { remoteAttestation: false });
  expect(result.isMatch).toBe(false);
});

test("development rejects production PCR0 values", async () => {
  const result = await validatePcr0Hash(VALID_PCR0_PROD, {
    environment: "development",
    remoteAttestation: false
  });
  expect(result.isMatch).toBe(false);
});

test("current and rollback approvals remain trusted without history only in their environment", async () => {
  const approvals = [
    {
      environment: "production",
      pcr0s: [VALID_PCR0_PROD, VALID_PCR0_PROD_ROLLBACK]
    },
    {
      environment: "development",
      pcr0s: [
        "a95956c3fb9457e509be6d614ffefcddf98fe594f77bb6a56891fc1f5bdec41da2add13db22e0908363c8d0929c04def",
        "e573a3ddc8a27f387e24cfb02a8fa594fe782674de6ee1fa9385126b9f8ec38f4a236e91c371bdd2b9444623c1c1cc34"
      ]
    }
  ] as const;

  for (const { environment, pcr0s } of approvals) {
    for (const pcr0 of pcr0s) {
      expect(
        (await validatePcr0Hash(pcr0, { environment, remoteAttestation: false })).isMatch
      ).toBe(true);
      const oppositeEnvironment = environment === "production" ? "development" : "production";
      expect(
        (
          await validatePcr0Hash(pcr0, {
            environment: oppositeEnvironment,
            remoteAttestation: false
          })
        ).isMatch
      ).toBe(false);
    }
  }
});

test("older approvals require signed history rather than bundled trust", async () => {
  expect(
    (
      await validatePcr0Hash(
        "eeddbb58f57c38894d6d5af5e575fbe791c5bf3bbcfb5df8da8cfcf0c2e1da1913108e6a762112444740b88c163d7f4b",
        { remoteAttestation: false }
      )
    ).isMatch
  ).toBe(false);
  expect(
    (
      await validatePcr0Hash(
        "62c0407056217a4c10764ed9045694c29fa93255d3cc04c2f989cdd9a1f8050c8b169714c71f1118ebce2fcc9951d1a9",
        { environment: "development", remoteAttestation: false }
      )
    ).isMatch
  ).toBe(false);
});

test("validates custom PCR0 values", async () => {
  const config: PcrConfig = {
    pcr0Values: [CUSTOM_PCR0]
  };
  const result = await validatePcr0Hash(CUSTOM_PCR0, config);
  expect(result.isMatch).toBe(true);
  expect(result.text).toBe("PCR0 matches a known good value");
});

test("additional PCR0 values are scoped to the selected environment", async () => {
  const config: PcrConfig = {
    pcr0Values: [CUSTOM_PCR0],
    pcr0DevValues: [CUSTOM_PCR0_DEV],
    remoteAttestation: false
  };

  expect((await validatePcr0Hash(CUSTOM_PCR0, config)).isMatch).toBe(true);
  expect((await validatePcr0Hash(CUSTOM_PCR0_DEV, config)).isMatch).toBe(false);
  expect(
    (
      await validatePcr0Hash(CUSTOM_PCR0_DEV, {
        ...config,
        environment: "development"
      })
    ).isMatch
  ).toBe(true);
  expect(
    (
      await validatePcr0Hash(CUSTOM_PCR0, {
        ...config,
        environment: "development"
      })
    ).isMatch
  ).toBe(false);
});

test("snapshots a production default and rejects invalid runtime environments", () => {
  expect(snapshotPcrConfig().environment).toBe("production");
  expect(snapshotPcrConfig({ environment: "production" }).environment).toBe("production");
  expect(() => snapshotPcrConfig({ environment: "staging" } as unknown as PcrConfig)).toThrow(
    /environment/i
  );
});

test("serializes only the effective environment policy", () => {
  const productionPolicy = serializePcrConfig();
  expect(JSON.parse(productionPolicy).version).toBe("pcr0-environment-v1");
  expect(productionPolicy).toBe(serializePcrConfig({ environment: "production" }));
  expect(serializePcrConfig()).toBe(serializePcrConfig({ pcr0DevValues: [CUSTOM_PCR0_DEV] }));
  expect(productionPolicy).toBe(
    serializePcrConfig({
      remoteAttestationUrls: { dev: "https://unused.example.test/dev.json" }
    })
  );
  expect(serializePcrConfig()).not.toBe(serializePcrConfig({ environment: "development" }));
});

test("rejects an empty static allowlist", () => {
  expect(() => snapshotPcrConfig({ staticAllowlist: [] })).toThrow(/must not be empty/);
});

test("rejects a non-array static allowlist", () => {
  expect(() =>
    snapshotPcrConfig({ staticAllowlist: "not-an-array" } as unknown as PcrConfig)
  ).toThrow(/must be an array/);
});

test("rejects a static allowlist entry with the wrong length or characters", () => {
  const tooShort = "11".repeat(47);
  const notHex = "zz".repeat(48);
  expect(() => snapshotPcrConfig({ staticAllowlist: [tooShort] })).toThrow(TypeError);
  expect(() => snapshotPcrConfig({ staticAllowlist: [notHex] })).toThrow(TypeError);
});

test("rejects a non-string static allowlist entry", () => {
  expect(() => snapshotPcrConfig({ staticAllowlist: [42] } as unknown as PcrConfig)).toThrow(
    TypeError
  );
});

test("rejects an all-zero static allowlist entry", () => {
  expect(() => snapshotPcrConfig({ staticAllowlist: ["0".repeat(96)] })).toThrow(/all-zero/);
});

const mixedWithStaticAllowlist: Array<{ field: string; config: PcrConfig; message: RegExp }> = [
  {
    field: "environment",
    config: { staticAllowlist: [CUSTOM_PCR0], environment: "production" },
    message: /"environment"/
  },
  {
    field: "pcr0Values",
    config: { staticAllowlist: [CUSTOM_PCR0], pcr0Values: [CUSTOM_PCR0_DEV] },
    message: /"pcr0Values"/
  },
  {
    field: "pcr0DevValues",
    config: { staticAllowlist: [CUSTOM_PCR0], pcr0DevValues: [CUSTOM_PCR0_DEV] },
    message: /"pcr0DevValues"/
  },
  {
    field: "remoteAttestation",
    config: { staticAllowlist: [CUSTOM_PCR0], remoteAttestation: true },
    message: /"remoteAttestation"/
  },
  {
    field: "remoteAttestationUrls",
    config: {
      staticAllowlist: [CUSTOM_PCR0],
      remoteAttestationUrls: { prod: "https://example.test/prod.json" }
    },
    message: /"remoteAttestationUrls"/
  }
];

test.each(mixedWithStaticAllowlist)(
  "rejects a static allowlist combined with $field",
  ({ config, message }) => {
    expect(() => snapshotPcrConfig(config)).toThrow(message);
  }
);

test("allows remoteAttestation false in a static allowlist", () => {
  const snapshot = snapshotPcrConfig({ staticAllowlist: [CUSTOM_PCR0], remoteAttestation: false });
  expect(snapshot.staticAllowlist).toEqual([CUSTOM_PCR0]);
  expect(snapshot.remoteAttestation).toBe(false);
});

test("rejects a malformed remoteAttestation in a static allowlist", () => {
  for (const remoteAttestation of [null, "false"]) {
    expect(() =>
      snapshotPcrConfig({
        staticAllowlist: [CUSTOM_PCR0],
        remoteAttestation
      } as unknown as PcrConfig)
    ).toThrow(TypeError);
  }
});

test("rejects a sparse static allowlist", () => {
  expect(() => snapshotPcrConfig({ staticAllowlist: Array(1) })).toThrow(TypeError);
  expect(() =>
    snapshotPcrConfig({ staticAllowlist: [CUSTOM_PCR0, ,] } as unknown as PcrConfig)
  ).toThrow(TypeError);
});

test("reads a staticAllowlist getter only once", () => {
  let reads = 0;
  const config = {} as PcrConfig;
  Object.defineProperty(config, "staticAllowlist", {
    enumerable: true,
    get() {
      reads += 1;
      return [CUSTOM_PCR0];
    }
  });
  const snapshot = snapshotPcrConfig(config);
  expect(snapshot.staticAllowlist).toEqual([CUSTOM_PCR0]);
  expect(reads).toBe(1);
});

test("normalizes a static allowlist and drops official policy fields", () => {
  const snapshot = snapshotPcrConfig({
    staticAllowlist: [`  ${CUSTOM_PCR0.toUpperCase()}  `, CUSTOM_PCR0_DEV, CUSTOM_PCR0]
  });
  expect(snapshot).toEqual({
    staticAllowlist: [CUSTOM_PCR0, CUSTOM_PCR0_DEV],
    remoteAttestation: false
  });
});

test("a static allowlist snapshot is idempotent", () => {
  const once = snapshotPcrConfig({ staticAllowlist: [CUSTOM_PCR0_DEV, CUSTOM_PCR0] });
  expect(snapshotPcrConfig(once)).toEqual(once);
});

test("a static allowlist snapshot isolates the caller's array", () => {
  const allowlist = [CUSTOM_PCR0];
  const snapshot = snapshotPcrConfig({ staticAllowlist: allowlist });
  allowlist.push(CUSTOM_PCR0_DEV);
  allowlist[0] = CUSTOM_PCR0_DEV;
  expect(snapshot.staticAllowlist).toEqual([CUSTOM_PCR0]);
});

test("a static allowlist accepts a listed hash and rejects unlisted built-in roots", async () => {
  const config: PcrConfig = { staticAllowlist: [CUSTOM_PCR0] };
  expect((await validatePcr0Hash(CUSTOM_PCR0, config)).isMatch).toBe(true);
  expect((await validatePcr0Hash(VALID_PCR0_PROD, config)).isMatch).toBe(false);
  expect((await validatePcr0Hash(VALID_PCR0_DEV, config)).isMatch).toBe(false);
});

test("a static allowlist never fetches remote PCR history", async () => {
  const historyFetch = mock(async (): Promise<Response> => createMockResponse([], 404, false));
  try {
    global.fetch = historyFetch as unknown as typeof fetch;
    const match = await validatePcr0Hash(CUSTOM_PCR0, { staticAllowlist: [CUSTOM_PCR0] });
    const miss = await validatePcr0Hash(VERIFIED_PCR0, { staticAllowlist: [CUSTOM_PCR0] });
    expect(match.isMatch).toBe(true);
    expect(miss.isMatch).toBe(false);
    expect(historyFetch).not.toHaveBeenCalled();
  } finally {
    global.fetch = originalFetch;
  }
});

test("requireTrustedPcr0 trusts only the static allowlist without fetching", async () => {
  const pcrsFor = (hex: string) => new Map([[0, Uint8Array.from(Buffer.from(hex, "hex"))]]);
  const historyFetch = mock(async (): Promise<Response> => createMockResponse([], 404, false));
  try {
    global.fetch = historyFetch as unknown as typeof fetch;
    const trusted = await requireTrustedPcr0(pcrsFor(CUSTOM_PCR0), {
      staticAllowlist: [CUSTOM_PCR0]
    });
    expect(trusted.hash).toBe(CUSTOM_PCR0);
    const failure = await requireTrustedPcr0(pcrsFor(VALID_PCR0_PROD), {
      staticAllowlist: [CUSTOM_PCR0]
    }).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(Pcr0ValidationError);
    expect((failure as Pcr0ValidationError).code).toBe("PCR0_UNTRUSTED");
    expect(historyFetch).not.toHaveBeenCalled();
  } finally {
    global.fetch = originalFetch;
  }
});

test("a static allowlist serializes distinctly from the official policy for the same hashes", () => {
  const official = serializePcrConfig();
  const staticPolicy = serializePcrConfig({
    staticAllowlist: [VALID_PCR0_PROD_ROLLBACK, VALID_PCR0_PROD]
  });
  expect(staticPolicy).not.toBe(official);
  expect(JSON.parse(staticPolicy)).toEqual({
    version: "pcr0-static-allowlist-v1",
    staticAllowlist: [VALID_PCR0_PROD, VALID_PCR0_PROD_ROLLBACK]
  });
});

test("a static allowlist serializes identically regardless of input order, case, spacing and duplicates", () => {
  const upper = CUSTOM_PCR0.toUpperCase();
  const first = serializePcrConfig({
    staticAllowlist: [CUSTOM_PCR0_DEV, `  ${upper} `, CUSTOM_PCR0, CUSTOM_PCR0]
  });
  const second = serializePcrConfig({
    staticAllowlist: [CUSTOM_PCR0, CUSTOM_PCR0_DEV],
    remoteAttestation: false
  });
  expect(first).toBe(second);
});

test("different static allowlists serialize differently", () => {
  expect(serializePcrConfig({ staticAllowlist: [CUSTOM_PCR0] })).not.toBe(
    serializePcrConfig({ staticAllowlist: [CUSTOM_PCR0_DEV] })
  );
});

test("rejects unknown PCR0 values when remote attestation is disabled", async () => {
  const config: PcrConfig = {
    remoteAttestation: false
  };
  const result = await validatePcr0Hash(VERIFIED_PCR0, config);
  expect(result.isMatch).toBe(false);
  expect(
    (await validatePcr0Hash(VERIFIED_PCR0, { ...config, environment: "development" })).isMatch
  ).toBe(false);
});

test("validates PCR0 from only the selected production history by default", async () => {
  const historyFetch = mock(
    async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      const url =
        typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      expect(url).toBe(
        "https://raw.githubusercontent.com/MaplePrivacyLabs/Maple/master/services/opensecret/pcrProdHistory.json"
      );
      return createMockResponse([
        {
          PCR0: VERIFIED_PCR0,
          PCR1: VERIFIED_PCR1,
          PCR2: VERIFIED_PCR2,
          timestamp: 1743710235,
          signature: VERIFIED_SIGNATURE
        }
      ]);
    }
  );

  try {
    global.fetch = historyFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0);
    expect(result.isMatch).toBe(true);
    expect(result.text).toBe("PCR0 matches remotely attested value");
    expect(result.verifiedAt).toBeDefined();
    expect(historyFetch).toHaveBeenCalledTimes(1);
  } finally {
    global.fetch = originalFetch;
  }
});

test("validates PCR0 from only the selected development history", async () => {
  const historyFetch = mock(
    async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      const url =
        typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      expect(url).toBe(
        "https://raw.githubusercontent.com/MaplePrivacyLabs/Maple/master/services/opensecret/pcrDevHistory.json"
      );
      return createMockResponse([
        {
          PCR0: VERIFIED_PCR0,
          PCR1: VERIFIED_PCR1,
          PCR2: VERIFIED_PCR2,
          timestamp: 1743710235,
          signature: VERIFIED_SIGNATURE
        }
      ]);
    }
  );

  try {
    global.fetch = historyFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0, { environment: "development" });
    expect(result.isMatch).toBe(true);
    expect(result.text).toBe("PCR0 matches remotely attested value");
    expect(historyFetch).toHaveBeenCalledTimes(1);
  } finally {
    global.fetch = originalFetch;
  }
});

test("prioritizes local PCR0 values over remote ones", async () => {
  // Add VERIFIED_PCR0 to the local values and ensure it uses local validation
  const config: PcrConfig = {
    pcr0Values: [VERIFIED_PCR0]
  };

  const result = await validatePcr0Hash(VERIFIED_PCR0, config);

  // Should match the local value, not the remote one
  expect(result.isMatch).toBe(true);
  expect(result.text).toBe("PCR0 matches a known good value");
  // No verification timestamp since it used local validation
  expect(result.verifiedAt).toBeUndefined();
});

test("handles fetch errors gracefully", async () => {
  // Mock a failing fetch call
  const failingFetch = mock(
    async (_input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      throw new Error("Network error");
    }
  );

  try {
    global.fetch = failingFetch;
    const result = await validatePcr0Hash("unknown-pcr-value");

    // Should fall back to rejecting the PCR0
    expect(result.isMatch).toBe(false);
    expect(result.text).toBe("PCR0 does not match a known good value");
    expect(failingFetch).toHaveBeenCalledTimes(1);
  } finally {
    // Restore the working fetch mock
    global.fetch = originalFetch;
  }
});

test("supports custom remote attestation URLs", async () => {
  const customFetch = mock(
    async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      const url =
        typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;

      if (url === "https://custom.example.com/prod.json") {
        return createMockResponse([
          {
            PCR0: VERIFIED_PCR0,
            PCR1: VERIFIED_PCR1,
            PCR2: VERIFIED_PCR2,
            timestamp: 1743710235,
            signature: VERIFIED_SIGNATURE
          }
        ]);
      }
      return createMockResponse(null, 404, false);
    }
  );

  try {
    global.fetch = customFetch;

    const config: PcrConfig = {
      remoteAttestationUrls: {
        prod: "https://custom.example.com/prod.json",
        dev: "https://custom.example.com/dev.json"
      }
    };

    const result = await validatePcr0Hash(VERIFIED_PCR0, config);
    expect(result.isMatch).toBe(true);
    expect(result.text).toBe("PCR0 matches remotely attested value");
    expect(customFetch).toHaveBeenCalledTimes(1);
    expect(String(customFetch.mock.calls[0]?.[0])).toContain("/prod.json");
  } finally {
    global.fetch = originalFetch;
  }
});

test("selects the custom development history without requesting production", async () => {
  const customFetch = mock(
    async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      const url =
        typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      expect(url).toBe("https://custom.example.com/dev.json");
      return createMockResponse([
        {
          PCR0: VERIFIED_PCR0,
          PCR1: VERIFIED_PCR1,
          PCR2: VERIFIED_PCR2,
          timestamp: 1743710235,
          signature: VERIFIED_SIGNATURE
        }
      ]);
    }
  );

  try {
    global.fetch = customFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0, {
      environment: "development",
      remoteAttestationUrls: {
        prod: "https://custom.example.com/prod.json",
        dev: "https://custom.example.com/dev.json"
      }
    });
    expect(result.isMatch).toBe(true);
    expect(customFetch).toHaveBeenCalledTimes(1);
  } finally {
    global.fetch = originalFetch;
  }
});

test("does not fall back to the opposite environment's signed history", async () => {
  const historyFetch = mock(
    async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      const url =
        typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.includes("pcrDevHistory.json")) {
        return createMockResponse([
          {
            PCR0: VERIFIED_PCR0,
            PCR1: VERIFIED_PCR1,
            PCR2: VERIFIED_PCR2,
            timestamp: 1743710235,
            signature: VERIFIED_SIGNATURE
          }
        ]);
      }
      return createMockResponse([
        {
          PCR0: CUSTOM_PCR0,
          PCR1: VERIFIED_PCR1,
          PCR2: VERIFIED_PCR2,
          timestamp: 1743710235,
          signature: VERIFIED_SIGNATURE
        }
      ]);
    }
  );

  try {
    global.fetch = historyFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0);
    expect(result.isMatch).toBe(false);
    expect(historyFetch).toHaveBeenCalledTimes(1);
    expect(String(historyFetch.mock.calls[0]?.[0])).toContain("pcrProdHistory.json");
  } finally {
    global.fetch = originalFetch;
  }
});

test("development does not fall back to the production signed history", async () => {
  const historyFetch = mock(
    async (input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
      const url =
        typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.includes("pcrProdHistory.json")) {
        return createMockResponse([
          {
            PCR0: VERIFIED_PCR0,
            PCR1: VERIFIED_PCR1,
            PCR2: VERIFIED_PCR2,
            timestamp: 1743710235,
            signature: VERIFIED_SIGNATURE
          }
        ]);
      }
      return createMockResponse([
        {
          PCR0: CUSTOM_PCR0_DEV,
          PCR1: VERIFIED_PCR1,
          PCR2: VERIFIED_PCR2,
          timestamp: 1743710235,
          signature: VERIFIED_SIGNATURE
        }
      ]);
    }
  );

  try {
    global.fetch = historyFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0, {
      environment: "development"
    });
    expect(result.isMatch).toBe(false);
    expect(historyFetch).toHaveBeenCalledTimes(1);
    expect(String(historyFetch.mock.calls[0]?.[0])).toContain("pcrDevHistory.json");
  } finally {
    global.fetch = originalFetch;
  }
});

test("rejects a matching remote PCR0 whose pinned-key signature is tampered", async () => {
  const tamperedHistoryFetch = mock(async (): Promise<Response> => {
    return createMockResponse([
      {
        PCR0: VERIFIED_PCR0,
        PCR1: VERIFIED_PCR1,
        PCR2: VERIFIED_PCR2,
        timestamp: 1743710235,
        signature: `${VERIFIED_SIGNATURE.slice(0, -2)}AA`
      }
    ]);
  });

  try {
    global.fetch = tamperedHistoryFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0);
    expect(result.isMatch).toBe(false);
    expect(tamperedHistoryFetch).toHaveBeenCalledTimes(1);
  } finally {
    global.fetch = originalFetch;
  }
});

test("rejects and cancels PCR history streams larger than one MiB", async () => {
  let cancelCount = 0;
  const oversizedHistoryFetch = mock(async (): Promise<Response> => {
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(1024 * 1024).fill(0x20));
        controller.enqueue(new Uint8Array([0x20]));
      },
      cancel() {
        cancelCount += 1;
      }
    });
    return new Response(stream, { status: 200 });
  });

  try {
    global.fetch = oversizedHistoryFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0);
    expect(result.isMatch).toBe(false);
    expect(oversizedHistoryFetch).toHaveBeenCalledTimes(1);
    expect(cancelCount).toBe(1);
  } finally {
    global.fetch = originalFetch;
  }
});

test("rejects signed PCR history with a malformed schema", async () => {
  const malformedHistoryFetch = mock(async (): Promise<Response> => {
    return createMockResponse([{ PCR0: VERIFIED_PCR0 }]);
  });

  try {
    global.fetch = malformedHistoryFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0);
    expect(result.isMatch).toBe(false);
    expect(malformedHistoryFetch).toHaveBeenCalledTimes(1);
  } finally {
    global.fetch = originalFetch;
  }
});

test("rejects redirected signed PCR history responses", async () => {
  const redirectedHistoryFetch = mock(async (): Promise<Response> => {
    return createMockResponse([], 200, true, true);
  });

  try {
    global.fetch = redirectedHistoryFetch;
    const result = await validatePcr0Hash(VERIFIED_PCR0);
    expect(result.isMatch).toBe(false);
    expect(redirectedHistoryFetch).toHaveBeenCalledTimes(1);
  } finally {
    global.fetch = originalFetch;
  }
});

// Restore the original fetch
afterAll(() => {
  global.fetch = originalFetch;
});
