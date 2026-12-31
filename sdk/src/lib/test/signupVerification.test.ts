import { afterEach, beforeEach, describe, expect, spyOn, test } from "bun:test";
import {
  fetchGuestSignUp,
  fetchSignUp,
  getApiPcrConfig,
  getApiUrl,
  handleAppleCallback,
  handleGitHubCallback,
  handleGoogleCallback,
  setApiUrl
} from "../api";
import {
  SIGNUP_VERIFICATION_FAILED_CODE,
  SIGNUP_VERIFICATION_UNAVAILABLE_CODE,
  type OpenSecretContextType,
  type SignupVerificationOptions
} from "../index";
import type { PcrConfig } from "../pcr";
import { clearTransportV2Credentials } from "../transportV2/auth";
import { transportV2Runtime, type TransportV2RuntimeRequest } from "../transportV2/runtime";

const API_URL = "https://signup-verification.example.test/backend";
const CLIENT_ID = "00000000-0000-4000-8000-000000000001";
const USER_ID = "00000000-0000-4000-8000-000000000002";
const EMAIL = "person@example.test";
const PASSWORD = "correct-horse-battery-staple";
const INVITE_CODE = "INVITE-123";
const USER_NAME = "Ada Lovelace";
const OAUTH_CODE = "provider-auth-code";
const OAUTH_STATE = "opaque-backend-state";
const TURNSTILE_TOKEN = "turnstile-response-token";
const CLIENT_STATUS_OK = "ok";
const CLIENT_STATUS_NOT_CONFIGURED = "not_configured";
const ERROR_CODE_HEADER = "x-opensecret-error-code";
const VERIFICATION_FAILED_MESSAGE = "We couldn't verify this sign-up. Please try again.";
const VERIFICATION_UNAVAILABLE_MESSAGE =
  "Sign-up verification is temporarily unavailable. Please try again in a few minutes.";
const ACCESS_AUDIENCE = "urn:opensecret:internal:transport-v2:user:access-token";
const REFRESH_AUDIENCE = "urn:opensecret:internal:transport-v2:user:refresh-token";

type SeenRequest = {
  apiUrl: string;
  request: TransportV2RuntimeRequest["request"];
  body: Record<string, unknown>;
};

type ErrorWithDetails = Error & {
  status?: number;
  code?: string;
  cause?: unknown;
  headers?: Headers;
};

type AccountCreationCase = {
  name: string;
  target: string;
  expectedBaseBody: Record<string, unknown>;
  invoke: (options?: SignupVerificationOptions) => Promise<unknown>;
};

type OAuthCallbackCase = {
  provider: "GitHub" | "Google" | "Apple";
  invoke: (options?: SignupVerificationOptions) => Promise<unknown>;
};

function base64Url(value: string | Uint8Array): string {
  return Buffer.from(value).toString("base64url");
}

function makeUserToken(audience: string, expiresAt: number): string {
  const header = base64Url(JSON.stringify({ alg: "ES256K", typ: "JWT" }));
  const payload = base64Url(
    JSON.stringify({
      aud: audience,
      sub: USER_ID,
      exp: expiresAt,
      tf: 2
    })
  );
  const signature = base64Url(new Uint8Array(64).fill(0x5a));
  return `${header}.${payload}.${signature}`;
}

function loginResponseFixture() {
  return {
    id: USER_ID,
    email: EMAIL,
    access_token: makeUserToken(ACCESS_AUDIENCE, 4_000_000_000),
    refresh_token: makeUserToken(REFRESH_AUDIENCE, 4_100_000_000)
  };
}

function jsonResponse(value: unknown, init?: ResponseInit): Response {
  return new Response(JSON.stringify(value), {
    ...init,
    headers: { "content-type": "application/json", ...init?.headers }
  });
}

async function catchRejection(promise: Promise<unknown>): Promise<ErrorWithDetails> {
  try {
    await promise;
  } catch (error) {
    expect(error).toBeInstanceOf(Error);
    return error as ErrorWithDetails;
  }
  throw new Error("Expected promise to reject");
}

const ACCOUNT_CREATION_CASES: readonly AccountCreationCase[] = [
  {
    name: "fetchSignUp",
    target: "/register",
    expectedBaseBody: {
      email: EMAIL,
      password: PASSWORD,
      inviteCode: INVITE_CODE.toLowerCase(),
      client_id: CLIENT_ID,
      name: USER_NAME
    },
    invoke: (options) => fetchSignUp(EMAIL, PASSWORD, INVITE_CODE, CLIENT_ID, USER_NAME, options)
  },
  {
    name: "fetchGuestSignUp",
    target: "/register",
    expectedBaseBody: {
      password: PASSWORD,
      inviteCode: INVITE_CODE.toLowerCase(),
      client_id: CLIENT_ID
    },
    invoke: (options) => fetchGuestSignUp(PASSWORD, INVITE_CODE, CLIENT_ID, options)
  },
  {
    name: "handleGitHubCallback",
    target: "/auth/github/callback",
    expectedBaseBody: {
      code: OAUTH_CODE,
      state: OAUTH_STATE,
      invite_code: INVITE_CODE
    },
    invoke: (options) => handleGitHubCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options)
  },
  {
    name: "handleGoogleCallback",
    target: "/auth/google/callback",
    expectedBaseBody: {
      code: OAUTH_CODE,
      state: OAUTH_STATE,
      invite_code: INVITE_CODE
    },
    invoke: (options) => handleGoogleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options)
  },
  {
    name: "handleAppleCallback",
    target: "/auth/apple/callback",
    expectedBaseBody: {
      code: OAUTH_CODE,
      state: OAUTH_STATE,
      invite_code: INVITE_CODE
    },
    invoke: (options) => handleAppleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options)
  }
];

const OAUTH_CALLBACK_CASES: readonly OAuthCallbackCase[] = [
  {
    provider: "GitHub",
    invoke: (options) => handleGitHubCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options)
  },
  {
    provider: "Google",
    invoke: (options) => handleGoogleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options)
  },
  {
    provider: "Apple",
    invoke: (options) => handleAppleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options)
  }
];

let seen: SeenRequest[];
let respond: () => Response;
let restoreRequest: () => void;
let restoreConsoleError: () => void;
let previousApiUrl: string;
let previousPcrConfig: PcrConfig;

beforeEach(() => {
  previousApiUrl = getApiUrl();
  previousPcrConfig = getApiPcrConfig();
  setApiUrl(API_URL, { environment: "development" });
  clearTransportV2Credentials(API_URL, "user");
  seen = [];
  respond = () => jsonResponse(loginResponseFixture());

  const requestSpy = spyOn(transportV2Runtime, "request").mockImplementation(async (input) => {
    // The production encrypted API clears these bytes after the call completes.
    const bodyBytes = input.request.body ? new Uint8Array(input.request.body) : undefined;
    const parsedBody = bodyBytes
      ? (JSON.parse(new TextDecoder().decode(bodyBytes)) as Record<string, unknown>)
      : {};
    seen.push({
      apiUrl: input.apiUrl,
      request: { ...input.request, body: bodyBytes },
      body: parsedBody
    });
    return {
      response: respond(),
      rememberOAuthContinuation() {}
    };
  });
  restoreRequest = () => requestSpy.mockRestore();

  const errorSpy = spyOn(console, "error").mockImplementation(() => {});
  restoreConsoleError = () => errorSpy.mockRestore();
});

afterEach(() => {
  restoreRequest();
  restoreConsoleError();
  clearTransportV2Credentials(API_URL, "user");
  setApiUrl(previousApiUrl, previousPcrConfig);
});

describe("signup verification exports", () => {
  test("exports the backend wire error codes as constants", () => {
    expect(SIGNUP_VERIFICATION_FAILED_CODE).toBe("signup_verification_failed");
    expect(SIGNUP_VERIFICATION_UNAVAILABLE_CODE).toBe("signup_verification_unavailable");
  });

  test("OpenSecretContextType accepts trailing optional verification options on all five methods", () => {
    // Compile-time contract check for provider callers passing or omitting options.
    const checkProviderSignatures = (context: OpenSecretContextType) => {
      const options: SignupVerificationOptions = {
        turnstileToken: TURNSTILE_TOKEN,
        turnstileClientStatus: CLIENT_STATUS_OK
      };
      void context.signUp(EMAIL, PASSWORD, INVITE_CODE);
      void context.signUp(EMAIL, PASSWORD, INVITE_CODE, USER_NAME);
      void context.signUp(EMAIL, PASSWORD, INVITE_CODE, USER_NAME, options);
      void context.signUp(EMAIL, PASSWORD, INVITE_CODE, undefined, options);
      void context.signUpGuest(PASSWORD, INVITE_CODE);
      void context.signUpGuest(PASSWORD, INVITE_CODE, options);
      void context.handleGitHubCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE);
      void context.handleGitHubCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options);
      void context.handleGoogleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE);
      void context.handleGoogleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options);
      void context.handleAppleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE);
      void context.handleAppleCallback(OAUTH_CODE, OAUTH_STATE, INVITE_CODE, options);
    };
    expect(typeof checkProviderSignatures).toBe("function");
  });
});

describe.each(ACCOUNT_CREATION_CASES)("$name", ({ target, expectedBaseBody, invoke }) => {
  test("sends turnstile_token and turnstile_client_status when both are non-empty", async () => {
    await invoke({
      turnstileToken: TURNSTILE_TOKEN,
      turnstileClientStatus: CLIENT_STATUS_OK
    });

    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      apiUrl: API_URL,
      request: {
        method: "POST",
        target
      }
    });
    expect(seen[0].body).toEqual({
      ...expectedBaseBody,
      turnstile_token: TURNSTILE_TOKEN,
      turnstile_client_status: CLIENT_STATUS_OK
    });
  });

  test("omits verification fields when options are omitted, undefined, or empty strings", async () => {
    await invoke();
    await invoke(undefined);
    await invoke({});
    await invoke({ turnstileToken: undefined, turnstileClientStatus: undefined });
    await invoke({ turnstileToken: "", turnstileClientStatus: "" });

    expect(seen).toHaveLength(5);
    for (const entry of seen) {
      expect(entry.body).toEqual(expectedBaseBody);
      expect("turnstile_token" in entry.body).toBe(false);
      expect("turnstile_client_status" in entry.body).toBe(false);
    }
  });

  test("sends turnstile_client_status without a token", async () => {
    await invoke({ turnstileClientStatus: CLIENT_STATUS_NOT_CONFIGURED });

    expect(seen).toHaveLength(1);
    expect(seen[0].body).toEqual({
      ...expectedBaseBody,
      turnstile_client_status: CLIENT_STATUS_NOT_CONFIGURED
    });
    expect("turnstile_token" in seen[0].body).toBe(false);
  });

  test("sends turnstile_token without a client status", async () => {
    await invoke({ turnstileToken: TURNSTILE_TOKEN });

    expect(seen).toHaveLength(1);
    expect(seen[0].body).toEqual({
      ...expectedBaseBody,
      turnstile_token: TURNSTILE_TOKEN
    });
    expect("turnstile_client_status" in seen[0].body).toBe(false);
  });

  test("maps 403 signup_verification_failed with status, code, cause, and no headers", async () => {
    respond = () =>
      jsonResponse(
        { message: "Signup verification failed" },
        {
          status: 403,
          headers: { [ERROR_CODE_HEADER]: SIGNUP_VERIFICATION_FAILED_CODE }
        }
      );

    const error = await catchRejection(invoke({ turnstileToken: TURNSTILE_TOKEN }));

    expect(error.message).toBe(VERIFICATION_FAILED_MESSAGE);
    expect(error.status).toBe(403);
    expect(error.code).toBe(SIGNUP_VERIFICATION_FAILED_CODE);
    expect("headers" in error).toBe(false);
    expect(error.cause).toBeInstanceOf(Error);
    expect((error.cause as Error).message).toBe("Signup verification failed");
  });

  test("maps 503 signup_verification_unavailable with status, code, cause, and no headers", async () => {
    respond = () =>
      jsonResponse(
        { message: "Signup verification unavailable" },
        {
          status: 503,
          headers: { [ERROR_CODE_HEADER]: SIGNUP_VERIFICATION_UNAVAILABLE_CODE }
        }
      );

    const error = await catchRejection(invoke({ turnstileToken: TURNSTILE_TOKEN }));

    expect(error.message).toBe(VERIFICATION_UNAVAILABLE_MESSAGE);
    expect(error.status).toBe(503);
    expect(error.code).toBe(SIGNUP_VERIFICATION_UNAVAILABLE_CODE);
    expect("headers" in error).toBe(false);
    expect(error.cause).toBeInstanceOf(Error);
    expect((error.cause as Error).message).toBe("Signup verification unavailable");
  });
});

describe("signup error details for unrelated backend failures", () => {
  test("a local signup failure preserves its message without claiming an HTTP status", async () => {
    respond = () => {
      throw new Error("Offline");
    };

    const error = await catchRejection(fetchGuestSignUp(PASSWORD, INVITE_CODE, CLIENT_ID));

    expect(error.message).toBe("Offline");
    expect(error.status).toBeUndefined();
  });

  test("fetchSignUp keeps the backend message and attaches status and code", async () => {
    respond = () =>
      jsonResponse(
        { message: "Email already registered" },
        {
          status: 409,
          headers: { [ERROR_CODE_HEADER]: "email_already_registered" }
        }
      );

    const error = await catchRejection(
      fetchSignUp(EMAIL, PASSWORD, INVITE_CODE, CLIENT_ID, USER_NAME)
    );

    expect(error.message).toBe("Email already registered");
    expect(error.status).toBe(409);
    expect(error.code).toBe("email_already_registered");
  });

  test("fetchGuestSignUp keeps the backend message and status when no error code header is sent", async () => {
    respond = () => jsonResponse({ message: "Too many requests" }, { status: 429 });

    const error = await catchRejection(fetchGuestSignUp(PASSWORD, INVITE_CODE, CLIENT_ID));

    expect(error.message).toBe("Too many requests");
    expect(error.status).toBe(429);
    expect(error.code).toBeUndefined();
  });
});

describe.each(OAUTH_CALLBACK_CASES)("$provider callback error mapping", ({ provider, invoke }) => {
  test("omits the synthetic 500 when the request fails before a response", async () => {
    respond = () => {
      throw new Error("Offline");
    };

    const error = await catchRejection(invoke());

    expect(error.status).toBeUndefined();
    expect(error.cause).toMatchObject({ message: "Offline", status: 500 });
  });

  test("keeps the generic message, preserves cause, omits headers, and attaches status for an unrelated backend error", async () => {
    respond = () =>
      jsonResponse(
        { message: "Provider token exchange failed" },
        {
          status: 502,
          headers: { [ERROR_CODE_HEADER]: "oauth_exchange_failed" }
        }
      );

    const error = await catchRejection(invoke());

    expect(error.message).toBe(`Failed to authenticate with ${provider}. Please try again.`);
    expect(error.status).toBe(502);
    expect(error.code).toBe("oauth_exchange_failed");
    expect("headers" in error).toBe(false);
    expect(error.cause).toBeInstanceOf(Error);
    expect((error.cause as Error).message).toBe("Provider token exchange failed");
  });

  test.each([
    {
      label: "User exists",
      backendMessage: "User exists",
      status: 409,
      expectedMessage:
        "An account with this email already exists. Please sign in using your existing account."
    },
    {
      label: "Email already registered",
      backendMessage: "Email already registered",
      status: 409,
      expectedMessage:
        "An account with this email already exists. Please sign in using your existing account."
    },
    {
      label: "Invalid invite code",
      backendMessage: "Invalid invite code",
      status: 400,
      expectedMessage: "Invalid invite code. Please try signing up with a valid invite code."
    },
    {
      label: "User not found",
      backendMessage: "User not found",
      status: 404,
      expectedMessage: `User not found. Please sign up first before attempting to log in with ${provider}.`
    }
  ])(
    "preserves existing message, sets cause, omits headers, and attaches status for $label",
    async ({ backendMessage, status, expectedMessage }) => {
      respond = () => jsonResponse({ message: backendMessage }, { status });

      const error = await catchRejection(invoke());

      expect(error.message).toBe(expectedMessage);
      expect(error.status).toBe(status);
      expect(error.code).toBeUndefined();
      expect("headers" in error).toBe(false);
      expect(error.cause).toBeInstanceOf(Error);
      expect((error.cause as Error).message).toBe(backendMessage);
    }
  );
});
