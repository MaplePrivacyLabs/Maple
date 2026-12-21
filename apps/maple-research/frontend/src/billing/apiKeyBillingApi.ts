import { parseBillingApiError } from "./zapriteUpgrade";

export const DEFAULT_CREDITS_PER_USD = 1000;
export const MAX_API_KEY_CAP_CREDITS = 1_000_000_000;

export type ApiKeyCapExceededReason =
  | "api_key_paused"
  | "api_key_total_cap_exceeded"
  | "api_key_monthly_cap_exceeded";

export type ApiKeyBillingItem = {
  api_key_id: string;
  last_used_at: string | null;
  spend: {
    total_credits: number;
    monthly_credits: number;
    total_requests: number;
  };
  caps: {
    total_credits: number | null;
    monthly_credits: number | null;
  };
  cap_exceeded_reason: ApiKeyCapExceededReason | null;
};

export type ApiKeyBillingListResponse = {
  credits_per_usd: number;
  window: {
    month_start: string;
    month_end: string;
  };
  api_keys: ApiKeyBillingItem[];
};

export type UpdateApiKeyCapsRequest = {
  total_credits: number | null;
  monthly_credits: number | null;
};

export function formatUsdFromCredits(
  credits: number,
  creditsPerUsd: number = DEFAULT_CREDITS_PER_USD
): string {
  const safeCredits = Math.max(0, Number.isFinite(credits) ? credits : 0);
  const usd = safeCredits / creditsPerUsd;
  if (safeCredits > 0 && usd < 0.01) {
    return "<$0.01";
  }
  return new Intl.NumberFormat("en-US", {
    style: "currency",
    currency: "USD",
    minimumFractionDigits: 2,
    maximumFractionDigits: 2
  }).format(usd);
}

export function formatCreditsAsUsdInput(
  credits: number | null,
  creditsPerUsd: number = DEFAULT_CREDITS_PER_USD
): string {
  if (credits === null) return "";
  if (credits === 0) return "0";
  const usd = credits / creditsPerUsd;
  return Number.isInteger(usd) ? String(usd) : usd.toFixed(2);
}

export function parseUsdInputToCredits(
  raw: string,
  creditsPerUsd: number = DEFAULT_CREDITS_PER_USD
): { ok: true; credits: number | null } | { ok: false; error: string } {
  const trimmed = raw.trim().replace(/^\$/, "");
  if (trimmed === "") {
    return { ok: true, credits: null };
  }
  if (!/^\d+(\.\d{1,2})?$/.test(trimmed)) {
    return {
      ok: false,
      error: "Enter a non-negative dollar amount with up to two decimal places (e.g. 50 or 12.50)."
    };
  }
  const [wholePart, fracPart = ""] = trimmed.split(".");
  const cents = Number(wholePart) * 100 + Number(fracPart.padEnd(2, "0"));
  if (!Number.isSafeInteger(cents)) {
    return { ok: false, error: "Amount is too large." };
  }
  const credits = Math.round((cents * creditsPerUsd) / 100);
  if (credits < 0 || credits > MAX_API_KEY_CAP_CREDITS) {
    return {
      ok: false,
      error: `Cap must be between $0 and $${(MAX_API_KEY_CAP_CREDITS / creditsPerUsd).toLocaleString("en-US")}.`
    };
  }
  return { ok: true, credits };
}

function billingUrl(path: string): URL {
  return new URL(`${import.meta.env.VITE_MAPLE_BILLING_API_URL}/v1/maple${path}`);
}

function authHeaders(thirdPartyToken: string): HeadersInit {
  return {
    Authorization: `Bearer ${thirdPartyToken}`,
    "Content-Type": "application/json"
  };
}

async function readJson<T>(response: Response, what: string): Promise<T> {
  if (!response.ok) {
    const errorText = await response.text();
    if (response.status === 401) {
      throw new Error("Unauthorized");
    }
    throw new Error(`Failed to ${what}: ${parseBillingApiError(errorText).error}`);
  }
  return response.json() as Promise<T>;
}

export async function fetchApiKeyBilling(
  thirdPartyToken: string
): Promise<ApiKeyBillingListResponse> {
  const response = await fetch(billingUrl("/api-keys").toString(), {
    headers: authHeaders(thirdPartyToken)
  });
  const body = await readJson<Partial<ApiKeyBillingListResponse>>(response, "load API key billing");
  return {
    credits_per_usd: body.credits_per_usd ?? DEFAULT_CREDITS_PER_USD,
    window: body.window ?? { month_start: "", month_end: "" },
    api_keys: body.api_keys ?? []
  };
}

export async function updateApiKeyCaps(
  thirdPartyToken: string,
  apiKeyId: string,
  caps: UpdateApiKeyCapsRequest
): Promise<ApiKeyBillingItem> {
  const response = await fetch(
    billingUrl(`/api-keys/${encodeURIComponent(apiKeyId)}/caps`).toString(),
    {
      method: "PUT",
      headers: authHeaders(thirdPartyToken),
      body: JSON.stringify(caps)
    }
  );
  return readJson<ApiKeyBillingItem>(response, "save API key limits");
}

export async function deleteApiKeyCaps(thirdPartyToken: string, apiKeyId: string): Promise<void> {
  const response = await fetch(
    billingUrl(`/api-keys/${encodeURIComponent(apiKeyId)}/caps`).toString(),
    {
      method: "DELETE",
      headers: authHeaders(thirdPartyToken)
    }
  );
  await readJson<{ success?: boolean }>(response, "clear API key limits");
}
