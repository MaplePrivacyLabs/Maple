import {
  keepPreviousData,
  useInfiniteQuery,
  useQuery,
  type QueryClient
} from "@tanstack/react-query";
import { getBillingService } from "./billingService";
import type { ApiCreditBalance } from "./billingApi";
import type { UsageQuery } from "./usageApi";

// Usage history is account-scoped, so every key carries the account id. These
// keys are deliberately not part of the per-chat-turn `billingStatus` refresh:
// history may lag a few seconds and the page refetches when it is opened.

const USAGE_STALE_MS = 60_000;
const REQUESTS_STALE_MS = 30_000;
const PRICES_STALE_MS = 60 * 60_000;
// Recent requests open short; each "Load more" fetches a larger page.
const REQUESTS_FIRST_PAGE_SIZE = 10;
const REQUESTS_MORE_PAGE_SIZE = 50;

export const usageKeys = {
  all: (accountId: string) => ["usage", accountId] as const,
  summary: (accountId: string, query: UsageQuery) =>
    [
      "usage",
      accountId,
      "summary",
      query.range,
      query.tz,
      query.periodStart ?? null,
      query.periodEnd ?? null,
      query.apiKeyId ?? null
    ] as const,
  requests: (accountId: string, apiKeyId?: string) =>
    ["usage", accountId, "requests", apiKeyId ?? null] as const,
  prices: ["usagePrices"] as const
};

/** Use the acknowledged account balance immediately, even if the subsequent
 * refresh is offline. Never add the pack amount locally on a replay. */
export function refreshAppleCreditBalance(
  queryClient: QueryClient,
  owner: string,
  balance: number | undefined
) {
  const queryKey = ["apiCreditBalance", owner];
  // A first load has no cached data. Invalidation alone would join the
  // pre-purchase request and let its old balance overwrite the grant.
  void queryClient.cancelQueries({ queryKey, exact: true });
  if (balance !== undefined && Number.isSafeInteger(balance)) {
    queryClient.setQueryData<ApiCreditBalance>(queryKey, (current) =>
      current ? { ...current, balance } : undefined
    );
  }
  void queryClient.invalidateQueries({ queryKey });
  void queryClient.invalidateQueries({ queryKey: usageKeys.all(owner) });
}

export function useUsageSummary(
  accountId: string | undefined,
  query: UsageQuery,
  { enabled = true, keepPrevious = true }: { enabled?: boolean; keepPrevious?: boolean } = {}
) {
  return useQuery({
    queryKey: usageKeys.summary(accountId ?? "signed-out", query),
    queryFn: () => getBillingService().getUsage(query),
    enabled: !!accountId && enabled,
    staleTime: USAGE_STALE_MS,
    placeholderData: keepPrevious ? keepPreviousData : undefined
  });
}

export function useUsageRequests(accountId: string | undefined, apiKeyId?: string) {
  return useInfiniteQuery({
    queryKey: usageKeys.requests(accountId ?? "signed-out", apiKeyId),
    queryFn: ({ pageParam }) =>
      getBillingService().getUsageRequests({
        cursor: pageParam,
        limit: pageParam ? REQUESTS_MORE_PAGE_SIZE : REQUESTS_FIRST_PAGE_SIZE,
        apiKeyId
      }),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (page) => page.next_cursor ?? undefined,
    enabled: !!accountId,
    staleTime: REQUESTS_STALE_MS
  });
}

export function useUsagePrices({ enabled = true }: { enabled?: boolean } = {}) {
  return useQuery({
    queryKey: usageKeys.prices,
    queryFn: () => getBillingService().getUsagePrices(),
    enabled,
    staleTime: PRICES_STALE_MS
  });
}
