import { readNativeUserAuth, type OpenSecretContextType } from "@mapleai/sdk";

/** Credential identity only; never retain the SDK's credentials or cache root. */
export interface ThirdPartyIdentity {
  apiOrigin: string;
  principalId: string | null;
  revision: number;
}

interface TokenOwner extends ThirdPartyIdentity {
  mintToken: OpenSecretContextType["generateThirdPartyToken"];
  token?: string;
  tokenRequest?: Promise<string>;
}

export interface ThirdPartyTokenClientOptions {
  /** Audience the token is minted for. Read at mint time. */
  audience: () => string | undefined;
  /** Error thrown when the account or credential revision changed. */
  sessionChanged: () => Error;
  /** Message for a token that could not be minted. */
  unavailableMessage: string;
  readIdentity?: () => ThirdPartyIdentity;
  /** Runs on every token clear, including a revoked owner. */
  onClear?: () => void;
}

/**
 * Mints and caches an OpenSecret third-party token for one audience, bound to
 * the account and credential revision that requested it. Every async boundary
 * re-checks that owner, so a late result never reaches another account.
 */
export class ThirdPartyTokenClient {
  private os: OpenSecretContextType;
  private owner: TokenOwner | undefined;
  private readonly options: ThirdPartyTokenClientOptions;
  private readonly readIdentity: () => ThirdPartyIdentity;

  constructor(os: OpenSecretContextType, options: ThirdPartyTokenClientOptions) {
    this.os = os;
    this.options = options;
    this.readIdentity =
      options.readIdentity ??
      (() => {
        const { apiOrigin, principalId, revision } = readNativeUserAuth(this.os.apiUrl);
        return { apiOrigin, principalId, revision };
      });
  }

  updateOpenSecret(os: OpenSecretContextType): void {
    this.os = os;
    if (this.owner) {
      try {
        this.assertOwner(this.owner);
      } catch {
        // React may update the context during logout or a credential refresh.
        // The revoked owner's pending operations fail at their next boundary.
      }
    }
  }

  clearToken(): void {
    if (this.owner) {
      this.owner.token = undefined;
      this.owner.tokenRequest = undefined;
    }
    this.owner = undefined;
    this.options.onClear?.();
  }

  /** Fence caller-owned effects that happen after an authenticated API result. */
  captureSessionGuard(): () => void {
    const owner = this.currentOwner();
    return () => this.assertOwner(owner);
  }

  async execute<T>(apiCall: (token: string, assertCurrent: () => void) => Promise<T>): Promise<T> {
    const owner = this.currentOwner();
    let token = await this.token(owner);
    for (let attempt = 0; attempt < 2; attempt++) {
      this.assertOwner(owner);
      try {
        const result = await apiCall(token, () => this.assertOwner(owner));
        this.assertOwner(owner);
        return result;
      } catch (error) {
        this.assertOwner(owner);
        if (
          attempt !== 0 ||
          !(error instanceof Error) ||
          !/unauthorized|Invalid JWT token|401/i.test(error.message)
        ) {
          throw error;
        }
        // A concurrent request may already have replaced this rejected token.
        // A late 401 must not clear that replacement or start another mint.
        if (owner.token === token) owner.token = undefined;
        token = await this.token(owner);
      }
    }
    throw new Error(this.options.unavailableMessage);
  }

  private identity(): ThirdPartyIdentity {
    try {
      const { apiOrigin, principalId, revision } = this.readIdentity();
      if (
        !principalId ||
        principalId !== this.os.auth.user?.user.id ||
        apiOrigin !== new URL(this.os.apiUrl).origin ||
        !Number.isSafeInteger(revision) ||
        revision < 0
      ) {
        throw this.options.sessionChanged();
      }
      return { apiOrigin, principalId, revision };
    } catch {
      throw this.options.sessionChanged();
    }
  }

  private matches(owner: TokenOwner, identity: ThirdPartyIdentity): boolean {
    return (
      owner.apiOrigin === identity.apiOrigin &&
      owner.principalId === identity.principalId &&
      owner.revision === identity.revision
    );
  }

  private currentOwner(): TokenOwner {
    let identity: ThirdPartyIdentity;
    try {
      identity = this.identity();
    } catch (error) {
      this.clearToken();
      throw error;
    }
    if (!this.owner || !this.matches(this.owner, identity)) {
      this.clearToken();
      this.owner = {
        ...identity,
        mintToken: this.os.generateThirdPartyToken.bind(this.os)
      };
    }
    return this.owner;
  }

  private assertOwner(owner: TokenOwner): void {
    try {
      if (this.owner === owner && this.matches(owner, this.identity())) return;
    } catch {
      // A failed authority read revokes the owner just like an account change.
    }
    if (this.owner === owner) this.clearToken();
    throw this.options.sessionChanged();
  }

  private token(owner: TokenOwner): Promise<string> {
    this.assertOwner(owner);
    if (owner.token) return Promise.resolve(owner.token);
    if (owner.tokenRequest) return owner.tokenRequest;
    const request = this.generateToken(owner);
    owner.tokenRequest = request;
    void request
      .finally(() => {
        if (owner.tokenRequest === request) owner.tokenRequest = undefined;
      })
      .catch(() => {});
    return request;
  }

  private async generateToken(owner: TokenOwner): Promise<string> {
    this.assertOwner(owner);
    let result: { token: string };
    try {
      result = await owner.mintToken(this.options.audience());
    } catch {
      this.assertOwner(owner);
      throw new Error(this.options.unavailableMessage);
    }
    this.assertOwner(owner);
    if (typeof result.token !== "string" || !result.token) {
      throw new Error(this.options.unavailableMessage);
    }
    owner.token = result.token;
    return result.token;
  }
}
