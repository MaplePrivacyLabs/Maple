import type { OpenSecretContextType } from "@mapleai/sdk";
import { ThirdPartyTokenClient, type ThirdPartyIdentity } from "@/services/thirdPartyTokenClient";
import {
  fetchBillingStatus,
  fetchPortalUrl,
  fetchProducts,
  fetchDiscount,
  createCheckoutSession,
  createZapriteCheckoutSession,
  BillingStatus,
  BillingProduct,
  DiscountResponse,
  fetchTeamStatus,
  createTeam,
  inviteTeamMembers,
  fetchTeamMembers,
  checkTeamInvite,
  acceptTeamInvite,
  removeTeamMember,
  leaveTeam,
  revokeTeamInvite,
  updateTeamName,
  fetchApiCreditBalance,
  fetchApiCreditSettings,
  purchaseApiCredits,
  purchaseApiCreditsZaprite,
  updateApiCreditSettings,
  ApiCreditBalance,
  ApiCreditSettings,
  PurchaseCreditsRequest,
  PurchaseCreditsZapriteRequest,
  CheckoutResponse,
  UpdateCreditSettingsRequest,
  checkPassCode,
  redeemPassCode,
  PassCheckResponse,
  PassRedeemRequest,
  PassRedeemResponse,
  createZapriteUpgradeQuote,
  createZapriteUpgrade,
  fetchZapriteUpgradeStatus
} from "./billingApi";
import type {
  ZapriteUpgradeCreateResponse,
  ZapriteUpgradeQuote,
  ZapriteUpgradeStatusResponse
} from "./zapriteUpgrade";
import {
  deleteApiKeyCaps,
  fetchApiKeyBilling,
  updateApiKeyCaps,
  type ApiKeyBillingItem,
  type ApiKeyBillingListResponse,
  type UpdateApiKeyCapsRequest
} from "./apiKeyBillingApi";
import {
  fetchUsage,
  fetchUsagePrices,
  fetchUsageRequests,
  type UsagePricesResponse,
  type UsageQuery,
  type UsageRequestsPage,
  type UsageResponse
} from "./usageApi";
import type {
  TeamStatus,
  CreateTeamRequest,
  CreateTeamResponse,
  InviteMembersRequest,
  InviteMembersResponse,
  TeamMembersResponse,
  CheckInviteResponse,
  AcceptInviteRequest,
  UpdateTeamNameResponse
} from "@/types/team";

const TOKEN_STORAGE_KEY = "maple_billing_token";

export type BillingIdentity = ThirdPartyIdentity;

// Older builds persisted a token without an account or credential revision.
// Never adopt it. Keeping the replacement in memory also prevents a reload
// from accidentally trusting a revision from a previous SDK runtime.
function removeLegacyToken(): void {
  try {
    sessionStorage.removeItem(TOKEN_STORAGE_KEY);
  } catch {
    // Disabled browser storage must not prevent in-memory ownership cleanup.
  }
}

export class BillingSessionChangedError extends Error {
  constructor() {
    super("billing_session_changed");
    this.name = "BillingSessionChangedError";
  }
}

export class BillingService {
  private readonly tokens: ThirdPartyTokenClient;

  constructor(os: OpenSecretContextType, readIdentity?: () => BillingIdentity) {
    this.tokens = new ThirdPartyTokenClient(os, {
      audience: () => import.meta.env.VITE_MAPLE_BILLING_API_URL,
      sessionChanged: () => new BillingSessionChangedError(),
      unavailableMessage: "Billing authentication unavailable",
      readIdentity,
      onClear: removeLegacyToken
    });
    removeLegacyToken();
  }

  updateOpenSecret(os: OpenSecretContextType): void {
    this.tokens.updateOpenSecret(os);
  }

  private executeWithToken<T>(
    apiCall: (token: string, assertCurrent: () => void) => Promise<T>
  ): Promise<T> {
    return this.tokens.execute(apiCall);
  }

  /** Fence caller-owned effects that happen after an authenticated API result. */
  captureSessionGuard(): () => void {
    return this.tokens.captureSessionGuard();
  }

  async getBillingStatus(): Promise<BillingStatus> {
    return this.executeWithToken((token) => fetchBillingStatus(token));
  }

  async getPortalUrl(): Promise<string> {
    return this.executeWithToken((token) => fetchPortalUrl(token));
  }

  async getProducts(version?: string): Promise<BillingProduct[]> {
    return fetchProducts(version);
  }

  async getDiscount(): Promise<DiscountResponse> {
    return fetchDiscount();
  }

  async createCheckoutSession(
    email: string,
    productId: string,
    successUrl: string,
    cancelUrl: string,
    quantity?: number,
    discountToken?: string
  ): Promise<void> {
    return this.executeWithToken((token, assertCurrent) =>
      createCheckoutSession(
        token,
        email,
        productId,
        successUrl,
        cancelUrl,
        quantity,
        assertCurrent,
        discountToken
      )
    );
  }

  async createZapriteCheckoutSession(
    email: string,
    productId: string,
    successUrl: string,
    quantity?: number
  ): Promise<void> {
    return this.executeWithToken((token, assertCurrent) =>
      createZapriteCheckoutSession(token, email, productId, successUrl, quantity, assertCurrent)
    );
  }

  clearToken(): void {
    this.tokens.clearToken();
  }

  // Team Management Methods
  async getTeamStatus(): Promise<TeamStatus> {
    return this.executeWithToken((token) => fetchTeamStatus(token));
  }

  async createTeam(data: CreateTeamRequest): Promise<CreateTeamResponse> {
    return this.executeWithToken((token) => createTeam(token, data));
  }

  async inviteTeamMembers(data: InviteMembersRequest): Promise<InviteMembersResponse> {
    return this.executeWithToken((token) => inviteTeamMembers(token, data));
  }

  async getTeamMembers(): Promise<TeamMembersResponse> {
    return this.executeWithToken((token) => fetchTeamMembers(token));
  }

  async checkTeamInvite(inviteId: string): Promise<CheckInviteResponse> {
    return this.executeWithToken((token) => checkTeamInvite(token, inviteId));
  }

  async acceptTeamInvite(inviteId: string, data: AcceptInviteRequest): Promise<TeamStatus> {
    return this.executeWithToken((token) => acceptTeamInvite(token, inviteId, data));
  }

  async removeTeamMember(userId: string): Promise<void> {
    return this.executeWithToken((token) => removeTeamMember(token, userId));
  }

  async leaveTeam(): Promise<void> {
    return this.executeWithToken((token) => leaveTeam(token));
  }

  async revokeTeamInvite(inviteId: string): Promise<void> {
    return this.executeWithToken((token) => revokeTeamInvite(token, inviteId));
  }

  async updateTeamName(name: string): Promise<UpdateTeamNameResponse> {
    return this.executeWithToken((token) => updateTeamName(token, name));
  }

  // API Credits methods
  async getApiCreditBalance(): Promise<ApiCreditBalance> {
    return this.executeWithToken((token) => fetchApiCreditBalance(token));
  }

  async getApiCreditSettings(): Promise<ApiCreditSettings> {
    return this.executeWithToken((token) => fetchApiCreditSettings(token));
  }

  async purchaseApiCredits(data: PurchaseCreditsRequest): Promise<CheckoutResponse> {
    return this.executeWithToken((token) => purchaseApiCredits(token, data));
  }

  async purchaseApiCreditsZaprite(data: PurchaseCreditsZapriteRequest): Promise<CheckoutResponse> {
    return this.executeWithToken((token) => purchaseApiCreditsZaprite(token, data));
  }

  async updateApiCreditSettings(data: UpdateCreditSettingsRequest): Promise<ApiCreditSettings> {
    return this.executeWithToken((token) => updateApiCreditSettings(token, data));
  }

  // Per-API-key billing & spend caps
  async getApiKeyBilling(): Promise<ApiKeyBillingListResponse> {
    return this.executeWithToken((token) => fetchApiKeyBilling(token));
  }

  async updateApiKeyCaps(
    apiKeyId: string,
    caps: UpdateApiKeyCapsRequest
  ): Promise<ApiKeyBillingItem> {
    return this.executeWithToken((token) => updateApiKeyCaps(token, apiKeyId, caps));
  }

  async deleteApiKeyCaps(apiKeyId: string): Promise<void> {
    return this.executeWithToken((token) => deleteApiKeyCaps(token, apiKeyId));
  }

  // Usage history
  async getUsage(query: UsageQuery): Promise<UsageResponse> {
    return this.executeWithToken((token) => fetchUsage(token, query));
  }

  async getUsageRequests(
    query: { cursor?: string; limit?: number; apiKeyId?: string } = {}
  ): Promise<UsageRequestsPage> {
    return this.executeWithToken((token) => fetchUsageRequests(token, query));
  }

  async getUsagePrices(): Promise<UsagePricesResponse> {
    return fetchUsagePrices();
  }

  // Subscription Pass methods
  async checkPassCode(passCode: string): Promise<PassCheckResponse> {
    return checkPassCode(passCode);
  }

  async redeemPassCode(data: PassRedeemRequest): Promise<PassRedeemResponse> {
    return this.executeWithToken((token) => redeemPassCode(token, data));
  }

  async createZapriteUpgradeQuote(targetProductId: string): Promise<ZapriteUpgradeQuote> {
    return this.executeWithToken((token) => createZapriteUpgradeQuote(token, targetProductId));
  }

  async createZapriteUpgrade(
    quoteId: string,
    idempotencyKey: string,
    successUrl?: string
  ): Promise<ZapriteUpgradeCreateResponse> {
    return this.executeWithToken((token) =>
      createZapriteUpgrade(token, quoteId, idempotencyKey, successUrl)
    );
  }

  async getZapriteUpgradeStatus(upgradeId: string): Promise<ZapriteUpgradeStatusResponse> {
    return this.executeWithToken((token) => fetchZapriteUpgradeStatus(token, upgradeId));
  }
}

// Singleton instance
let billingServiceInstance: BillingService | null = null;

export function initBillingService(os: OpenSecretContextType): BillingService {
  if (!billingServiceInstance) {
    billingServiceInstance = new BillingService(os);
  } else {
    billingServiceInstance.updateOpenSecret(os);
  }
  return billingServiceInstance;
}

export function getBillingService(): BillingService {
  if (!billingServiceInstance) {
    throw new Error("Billing service not initialized. Call initBillingService first.");
  }
  return billingServiceInstance;
}
