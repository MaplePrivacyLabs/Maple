// Bounded TUF fetch: the wrapper the trusted root refresh runs every TUF
// request through. The TUF client treats any error containing "Failed to
// fetch" as "no newer root" and stops the root walk, so nothing the wrapper
// rejects with may carry that text, and a failing body must surface as a
// rejected fetch promise — never as an erroring response stream.
import { describe, expect, test } from "bun:test";

import {
  TUF_MAX_REQUESTS,
  TUF_MAX_RESPONSE_BYTES,
  TUF_REFRESH_DEADLINE_MS,
  createBoundedTufFetch
} from "../releaseEvidence/trustedRootRefresh";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" }
  });
}

describe("bounded TUF fetch", () => {
  test("sends GET requests with credentials omitted and redirects as errors", async () => {
    let seen: { url: string; init?: RequestInit } | undefined;
    const bounded = createBoundedTufFetch({
      fetchImpl: (async (input: string | URL | Request, init?: RequestInit) => {
        seen = { url: String(input), init };
        return jsonResponse({ ok: true });
      }) as typeof fetch
    });

    const response = await bounded("https://tuf.test/timestamp.json");
    expect(response.status).toBe(200);
    expect(seen?.url).toBe("https://tuf.test/timestamp.json");
    expect(seen?.init?.method).toBe("GET");
    expect(seen?.init?.credentials).toBe("omit");
    expect(seen?.init?.redirect).toBe("error");
    expect(seen?.init?.signal).toBeInstanceOf(AbortSignal);
  });

  test("shares one deadline signal across requests of a refresh", async () => {
    const signals: AbortSignal[] = [];
    const bounded = createBoundedTufFetch({
      fetchImpl: (async (_input: string | URL | Request, init?: RequestInit) => {
        signals.push(init?.signal as AbortSignal);
        return jsonResponse({});
      }) as typeof fetch
    });

    await bounded("https://tuf.test/timestamp.json");
    await bounded("https://tuf.test/1.snapshot.json");
    expect(signals).toHaveLength(2);
    expect(signals[0]).toBe(signals[1]);
  });

  test("caps the number of requests per refresh", async () => {
    let calls = 0;
    const bounded = createBoundedTufFetch({
      maxRequests: 2,
      fetchImpl: (async () => {
        calls += 1;
        return jsonResponse({ ok: true });
      }) as typeof fetch
    });

    await bounded("https://tuf.test/1.root.json");
    await bounded("https://tuf.test/2.root.json");
    await expect(bounded("https://tuf.test/3.root.json")).rejects.toThrow(/request limit/);
    expect(calls).toBe(2);
    expect(TUF_MAX_REQUESTS).toBe(32);
  });

  test("rejects oversized streaming bodies from fetch itself, before any body read", async () => {
    const chunk = new Uint8Array(64).fill(1);
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        for (let i = 0; i < 32; i += 1) {
          controller.enqueue(chunk);
        }
        controller.close();
      }
    });
    const bounded = createBoundedTufFetch({
      maxBytes: 128,
      fetchImpl: (async () => new Response(stream, { status: 200 })) as typeof fetch
    });

    const rejection = await bounded("https://tuf.test/2.root.json").catch((error: Error) => error);
    expect(rejection).toBeInstanceOf(Error);
    expect(rejection.message).toMatch(/byte limit/);
    expect(rejection.message).not.toContain("Failed to fetch");
  });

  test("cancels the oversized stream instead of draining it", async () => {
    let cancelled = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(1024).fill(1));
        controller.enqueue(new Uint8Array(1024).fill(1));
      },
      cancel() {
        cancelled = true;
      }
    });
    const bounded = createBoundedTufFetch({
      maxBytes: 8,
      fetchImpl: (async () => new Response(stream, { status: 200 })) as typeof fetch
    });

    await expect(bounded("https://tuf.test/2.root.json")).rejects.toThrow(/byte limit/);
    expect(cancelled).toBe(true);
  });

  test("caps bodies read through arrayBuffer on streamless responses", async () => {
    const bytes = new Uint8Array(4096);
    const streamless = {
      ok: true,
      status: 200,
      statusText: "OK",
      body: null,
      arrayBuffer: async () =>
        bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)
    } as unknown as Response;
    const bounded = createBoundedTufFetch({
      maxBytes: 128,
      fetchImpl: (async () => streamless) as typeof fetch
    });

    await expect(bounded("https://tuf.test/1.snapshot.json")).rejects.toThrow(/byte limit/);
  });

  test("a stream error rejects fetch itself and never surfaces 'Failed to fetch'", async () => {
    const failing = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.error(new TypeError("Failed to fetch"));
      }
    });
    const bounded = createBoundedTufFetch({
      fetchImpl: (async () => new Response(failing, { status: 200 })) as typeof fetch
    });

    const rejection = await bounded("https://tuf.test/2.root.json").catch((error: Error) => error);
    expect(rejection).toBeInstanceOf(Error);
    expect(rejection.message).not.toContain("Failed to fetch");
  });

  test("scrubs 'Failed to fetch' out of inner fetch rejections", async () => {
    const bounded = createBoundedTufFetch({
      fetchImpl: (async () => {
        throw new TypeError("Failed to fetch");
      }) as typeof fetch
    });

    const rejection = await bounded("https://tuf.test/timestamp.json").catch(
      (error: Error) => error
    );
    expect(rejection).toBeInstanceOf(Error);
    expect(rejection.message).not.toContain("Failed to fetch");
  });

  test("a hanging response hits the shared deadline", async () => {
    const bounded = createBoundedTufFetch({
      deadlineMs: 20,
      fetchImpl: (() => new Promise<Response>(() => {})) as typeof fetch
    });

    const started = Date.now();
    const rejection = await bounded("https://tuf.test/2.root.json").catch((error: Error) => error);
    expect(Date.now() - started).toBeLessThan(1000);
    expect(rejection.message).toMatch(/deadline/);
    expect(rejection.message).not.toContain("Failed to fetch");
    expect(TUF_REFRESH_DEADLINE_MS).toBe(4000);
  });

  test("a stalled body read hits the same deadline", async () => {
    const hanging = new ReadableStream<Uint8Array>({
      start() {
        // never emits and never closes
      }
    });
    const bounded = createBoundedTufFetch({
      deadlineMs: 20,
      fetchImpl: (async () => new Response(hanging, { status: 200 })) as typeof fetch
    });

    const rejection = await bounded("https://tuf.test/1.targets.json").catch(
      (error: Error) => error
    );
    expect(rejection.message).toMatch(/deadline/);
  });

  test("non-2xx responses come back empty with their status, body cancelled", async () => {
    let cancelled = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(1024 * 1024).fill(7));
      },
      cancel() {
        cancelled = true;
      }
    });
    const bounded = createBoundedTufFetch({
      maxBytes: 8,
      fetchImpl: (async () =>
        new Response(stream, { status: 404, statusText: "Not Found" })) as typeof fetch
    });

    const response = await bounded("https://tuf.test/3.root.json");
    expect(response.ok).toBe(false);
    expect(response.status).toBe(404);
    expect(await response.text()).toBe("");
    expect(cancelled).toBe(true);
  });

  test("a non-2xx response resolves even when the body cancel never settles", async () => {
    let cancelled = false;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(16).fill(7));
      },
      cancel() {
        cancelled = true;
        return new Promise<void>(() => {});
      }
    });
    const bounded = createBoundedTufFetch({
      // Long deadline so only the response path can settle this test.
      deadlineMs: 10_000,
      fetchImpl: (async () =>
        new Response(stream, { status: 404, statusText: "Not Found" })) as typeof fetch
    });

    const outcome = await Promise.race([
      bounded("https://tuf.test/3.root.json").then((response) => response as Response | "stalled"),
      Bun.sleep(500).then(() => "stalled" as const)
    ]);
    expect(outcome).not.toBe("stalled");
    expect((outcome as Response).status).toBe(404);
    expect(cancelled).toBe(true);
  });

  test("an oversized 200 rejects even when the body cancel never settles", async () => {
    let cancelled = false;
    let signal: AbortSignal | undefined;
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(64).fill(1));
      },
      cancel() {
        cancelled = true;
        return new Promise<void>(() => {});
      }
    });
    const bounded = createBoundedTufFetch({
      // Long deadline so only the byte cap can settle this test.
      deadlineMs: 10_000,
      maxBytes: 8,
      fetchImpl: (async (_input: string | URL | Request, init?: RequestInit) => {
        signal = init?.signal ?? undefined;
        return new Response(stream, { status: 200 });
      }) as typeof fetch
    });

    const outcome = await Promise.race([
      bounded("https://tuf.test/2.root.json").then(
        () => "resolved" as const,
        (error: Error) => error
      ),
      Bun.sleep(500).then(() => "stalled" as const)
    ]);
    expect(outcome).not.toBe("stalled");
    expect(outcome).toBeInstanceOf(Error);
    expect((outcome as Error).message).toMatch(/byte limit/);
    expect(cancelled).toBe(true);
    expect(signal?.aborted).toBe(true);
  });

  test("successful responses carry the exact bytes through", async () => {
    const payload = new Uint8Array([0, 1, 250, 255, 0, 66]);
    const bounded = createBoundedTufFetch({
      fetchImpl: (async () =>
        new Response(payload, { status: 200, statusText: "OK" })) as typeof fetch
    });

    const response = await bounded("https://tuf.test/timestamp.json");
    const bytes = new Uint8Array(await response.arrayBuffer());
    expect(Array.from(bytes)).toEqual(Array.from(payload));
    expect(TUF_MAX_RESPONSE_BYTES).toBe(1024 * 1024);
  });
});
