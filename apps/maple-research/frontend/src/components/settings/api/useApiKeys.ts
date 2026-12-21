import { useQuery } from "@tanstack/react-query";
import { useOpenSecret } from "@mapleai/sdk";
import { getBillingService } from "@/billing/billingService";
import type { ApiKeyBillingListResponse } from "@/billing/apiKeyBillingApi";

export type ApiKeySummary = {
  public_id?: string;
  name: string;
  created_at: string;
  revoked_at?: string | null;
};

export type ApiKeyLabelInfo = {
  name: string;
  displayLabel: string;
  revoked: boolean;
};

export function buildApiKeyLabelMap(keys: ApiKeySummary[]): Map<string, ApiKeyLabelInfo> {
  const nameCounts = new Map<string, number>();
  for (const key of keys) {
    nameCounts.set(key.name, (nameCounts.get(key.name) ?? 0) + 1);
  }

  const labels = new Map<string, ApiKeyLabelInfo>();
  for (const key of keys) {
    if (!key.public_id) continue;
    const revoked = Boolean(key.revoked_at);
    const hasDuplicateName = (nameCounts.get(key.name) ?? 0) > 1;
    let displayLabel = key.name;
    if (revoked) {
      displayLabel = hasDuplicateName
        ? `${key.name} (deleted · ${key.public_id.slice(0, 8)})`
        : `${key.name} (deleted)`;
    }
    labels.set(key.public_id, {
      name: key.name,
      displayLabel,
      revoked
    });
  }
  return labels;
}

export function resolveApiKeyLabel(
  apiKeyId: string,
  labels: Map<string, ApiKeyLabelInfo> | null | undefined
): ApiKeyLabelInfo {
  if (!labels) {
    return {
      name: `API key (${apiKeyId.slice(0, 8)})`,
      displayLabel: `API key (${apiKeyId.slice(0, 8)})`,
      revoked: false
    };
  }
  const matched = labels.get(apiKeyId);
  if (matched) return matched;
  return {
    name: `Deleted key (${apiKeyId.slice(0, 8)})`,
    displayLabel: `Deleted key (${apiKeyId.slice(0, 8)})`,
    revoked: true
  };
}

export function useApiKeys(options?: { includeRevoked?: boolean; enabled?: boolean }) {
  const { auth, listApiKeys } = useOpenSecret();
  const accountId = auth.user?.user.id ?? null;
  const includeRevoked = options?.includeRevoked ?? false;
  const enabled = options?.enabled ?? true;

  return useQuery<ApiKeySummary[]>({
    queryKey: ["apiKeys", accountId, includeRevoked ? "all" : "active"],
    queryFn: async () => {
      const response = await listApiKeys(includeRevoked ? { includeRevoked: true } : undefined);
      return response.keys.sort(
        (a, b) => new Date(b.created_at).getTime() - new Date(a.created_at).getTime()
      );
    },
    enabled: !!accountId && !auth.loading && enabled
  });
}

export function useApiKeyBilling(options?: { enabled?: boolean }) {
  const { auth } = useOpenSecret();
  const accountId = auth.user?.user.id ?? null;
  const enabled = options?.enabled ?? true;

  return useQuery<ApiKeyBillingListResponse>({
    queryKey: ["apiKeyBilling", accountId],
    queryFn: () => getBillingService().getApiKeyBilling(),
    enabled: !!accountId && !auth.loading && enabled,
    staleTime: 30_000
  });
}
