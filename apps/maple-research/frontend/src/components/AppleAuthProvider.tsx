import { webOAuthCallbackUrl } from "@/utils/webOAuth";
import React, { useEffect, useRef, useState } from "react";
import { useOpenSecret, type SignupVerificationOptions } from "@mapleai/sdk";
import { Loader2 } from "lucide-react";
import { Button, type ButtonProps } from "./ui/button";
import { Apple } from "./icons/Apple";
import { HostedNativeSignInConfirmation } from "./HostedNativeSignInConfirmation";
import { getBillingService } from "@/billing/billingService";
import { getReferralsService } from "@/services/referralsService";
import { getSafeInternalRedirect } from "@/utils/internalRedirect";
import {
  createTurnstileLoader,
  runTurnstileVerification,
  type TurnstileHandle
} from "@/services/turnstile";
import {
  clearDesktopOAuthTransport,
  clearDesktopOAuthTarget,
  isCurrentDesktopOAuthTarget,
  readTransportV2DesktopOAuth,
  isNativeOAuthRedirect,
  type TransportV2DesktopOAuthState
} from "@/services/desktopOAuthTransport";

interface AppleAuthProviderProps {
  onSuccess?: () => void;
  onError?: (error: Error) => void;
  inviteCode?: string;
  redirectAfterLogin?: (plan?: string) => void;
  selectedPlan?: string;
  className?: string;
  buttonLabel?: string;
  buttonVariant?: ButtonProps["variant"];
  children?: React.ReactNode;
}

export interface AppleAuthorization {
  code: string;
  state: string;
  id_token?: string;
}

declare global {
  interface Window {
    AppleID: {
      auth: {
        init: (config: {
          clientId: string;
          scope: string;
          redirectURI: string;
          state: string;
          nonce: string;
          usePopup: boolean;
        }) => void;
        signIn: () => Promise<{
          authorization: AppleAuthorization;
        }>;
      };
    };
  }
}

function getAppleAuthError(value: unknown): Error {
  if (value instanceof Error) return value;
  if (value && typeof value === "object") {
    const error = (value as Record<string, unknown>).error;
    if (typeof error === "string" && error) return new Error(error);
  }

  return new Error("Apple authentication failed");
}

function isAppleAuthCancellation(error: Error): boolean {
  return error.message === "user_cancelled_authorize" || error.message === "popup_closed_by_user";
}

function getAppleAuthorizationNonce(authUrl: string): string {
  let url: URL;
  try {
    url = new URL(authUrl);
  } catch {
    throw new Error("Apple authorization response did not contain a valid nonce");
  }

  const nonces = url.searchParams.getAll("nonce");
  const nonce = nonces[0];
  if (nonces.length !== 1 || !nonce || !/^[0-9a-f]{64}$/u.test(nonce)) {
    throw new Error("Apple authorization response did not contain a valid nonce");
  }

  return nonce;
}

function getAppleAuthorizationClientId(authUrl: string): string {
  const invalid = () => new Error("Apple authorization response did not contain a valid client ID");
  let url: URL;
  try {
    url = new URL(authUrl);
  } catch {
    throw invalid();
  }
  const clientIds = url.searchParams.getAll("client_id");
  const clientId = clientIds[0];
  if (
    url.origin !== "https://appleid.apple.com" ||
    url.pathname !== "/auth/authorize" ||
    url.username ||
    url.password ||
    url.hash ||
    clientIds.length !== 1 ||
    !clientId ||
    !/^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+$/u.test(clientId)
  ) {
    throw invalid();
  }
  return clientId;
}

/** The same destination the in-page navigation uses, as a full-load URL. */
function appleSuccessPath(selectedPlan: string | undefined): string {
  if (selectedPlan) {
    return `/pricing?selected_plan=${encodeURIComponent(selectedPlan)}`;
  }
  const searchParams = new URLSearchParams(window.location.search);
  const safeNext = getSafeInternalRedirect(searchParams.get("next"));
  return safeNext ?? "/";
}

export function AppleAuthProvider({
  onSuccess,
  onError,
  inviteCode = "",
  redirectAfterLogin,
  selectedPlan,
  className,
  buttonLabel = "Log in with Apple",
  buttonVariant,
  children
}: AppleAuthProviderProps) {
  const os = useOpenSecret();
  const appleScriptLoaded = useRef(false);
  const isSignInPending = useRef(false);
  const [isPending, setIsPending] = useState(false);
  const active = useRef(true);
  const ownedTarget = useRef<TransportV2DesktopOAuthState | null>(null);
  const turnstileContainerRef = useRef<HTMLDivElement | null>(null);
  const turnstileRef = useRef<TurnstileHandle | null>(null);
  const [nativeConfirmation, setNativeConfirmation] = useState<TransportV2DesktopOAuthState | null>(
    null
  );

  const disposeTurnstile = () => {
    turnstileRef.current?.dispose();
    turnstileRef.current = null;
  };

  useEffect(() => {
    if (appleScriptLoaded.current) return;
    if (window.location.protocol === "tauri:") return;

    const script = document.createElement("script");
    script.src =
      "https://appleid.cdn-apple.com/appleauth/static/jsapi/appleid/1/en_US/appleid.auth.js";
    script.async = true;
    document.head.appendChild(script);
    appleScriptLoaded.current = true;

    return () => {
      if (script.parentNode) {
        script.parentNode.removeChild(script);
      }
      appleScriptLoaded.current = false;
    };
  }, []);

  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
      disposeTurnstile();
      queueMicrotask(() => {
        if (!active.current && ownedTarget.current) clearDesktopOAuthTarget(ownedTarget.current);
      });
    };
  }, []);

  const initializeAppleAuth = async (target: TransportV2DesktopOAuthState | null) => {
    if (!window.AppleID) {
      throw new Error("Apple Sign In SDK not loaded");
    }

    if (!isNativeOAuthRedirect()) clearDesktopOAuthTransport();

    // A retry is a new authorization attempt, so it gets a fresh backend state and nonce.
    const redirectURI = webOAuthCallbackUrl("apple");
    const initiateResult = await os.initiateAppleAuth(inviteCode || "", redirectURI);
    if (!active.current || (target && !isCurrentDesktopOAuthTarget(target))) return;
    const nonce = getAppleAuthorizationNonce(initiateResult.auth_url);
    const clientId = getAppleAuthorizationClientId(initiateResult.auth_url);

    const state = initiateResult.state || "";
    sessionStorage.setItem("apple_auth_state", state);

    if (selectedPlan) {
      sessionStorage.setItem("selected_plan", selectedPlan);
    }

    window.AppleID.auth.init({
      clientId,
      scope: "name email",
      redirectURI,
      state,
      nonce,
      usePopup: true
    });
  };

  const completeAuthorization = async (
    authorization: AppleAuthorization,
    nativeFlow: boolean,
    target: TransportV2DesktopOAuthState | null
  ): Promise<boolean> => {
    sessionStorage.removeItem("apple_auth_state");
    disposeTurnstile();

    const container = turnstileContainerRef.current;
    const loader = container
      ? createTurnstileLoader(container, { action: "oauth_callback", execution: "render" })
      : null;
    turnstileRef.current = loader;

    let verification: SignupVerificationOptions | undefined;
    let scriptAdded = false;
    try {
      verification = await runTurnstileVerification(loader);
      scriptAdded = loader?.addedScript ?? false;
    } finally {
      // Dispose only our own loader: unmount or a retry may have already
      // disposed it or replaced it with a fresh one.
      if (turnstileRef.current === loader) {
        disposeTurnstile();
      }
    }

    if (!active.current || (target && !isCurrentDesktopOAuthTarget(target))) {
      return false;
    }

    if (verification) {
      await os.handleAppleCallback(
        authorization.code,
        authorization.state,
        inviteCode || "",
        verification
      );
    } else {
      await os.handleAppleCallback(authorization.code, authorization.state, inviteCode || "");
    }

    if (!active.current) return false;

    try {
      getBillingService().clearToken();
    } catch (billingError) {
      console.warn("Failed to clear billing token:", billingError);
    }
    try {
      getReferralsService().clearToken();
    } catch (referralsError) {
      console.warn("Failed to clear referrals token:", referralsError);
    }

    if (nativeFlow) {
      if (!target || !isCurrentDesktopOAuthTarget(target)) {
        throw new Error("Native sign-in changed or expired; please restart login in Maple.");
      }
      setNativeConfirmation(target);
      return true;
    }

    onSuccess?.();
    if (scriptAdded) {
      // Cloudflare's script must not stay loaded in the signed-in tab, so
      // leave the page completely instead of navigating within it.
      window.location.assign(appleSuccessPath(selectedPlan));
    } else {
      redirectAfterLogin?.(selectedPlan);
    }
    return true;
  };

  const handleAppleSignIn = async () => {
    if (isSignInPending.current || nativeConfirmation || !active.current) return;
    isSignInPending.current = true;
    setIsPending(true);
    let completed = false;
    const nativeFlow = isNativeOAuthRedirect();
    const target = nativeFlow ? readTransportV2DesktopOAuth("apple") : null;
    ownedTarget.current = target;

    try {
      if (nativeFlow && !target) {
        throw new Error("Native sign-in changed or expired; please restart login in Maple.");
      }
      await initializeAppleAuth(target);
      if (!active.current || (target && !isCurrentDesktopOAuthTarget(target))) return;

      // Programmatic Apple sign-in returns one promise that resolves on success and rejects on
      // failure. It is the only completion channel; document events are intentionally unused.
      const authResult = await window.AppleID.auth.signIn();
      if (!active.current || (target && !isCurrentDesktopOAuthTarget(target))) return;
      const authorization = authResult?.authorization;
      if (!authorization?.code || !authorization.state) {
        throw new Error("Missing required authentication data");
      }

      completed = await completeAuthorization(authorization, nativeFlow, target);
    } catch (error) {
      if (!active.current || (target && !isCurrentDesktopOAuthTarget(target))) return;
      const signInError = getAppleAuthError(error);
      console.error("[Apple Auth] Sign In failed:", signInError);

      if (!isAppleAuthCancellation(signInError)) {
        onError?.(signInError);
      }
    } finally {
      disposeTurnstile();
      // Successful sign-in stays busy until navigation or account confirmation replaces it.
      if (!completed) {
        isSignInPending.current = false;
        if (active.current) setIsPending(false);
      }
    }
  };

  if (window.location.protocol === "tauri:") {
    return null;
  }

  if (nativeConfirmation) {
    return <HostedNativeSignInConfirmation target={nativeConfirmation} />;
  }

  return (
    <div className="w-full">
      {children ? (
        <div onClick={handleAppleSignIn} className={className}>
          {children}
        </div>
      ) : (
        <Button
          type="button"
          onClick={handleAppleSignIn}
          variant={buttonVariant}
          className={className || "w-full"}
          disabled={isPending}
          aria-busy={isPending}
        >
          {isPending ? (
            <Loader2 className="mr-2 h-4 w-4 animate-spin" aria-hidden="true" />
          ) : (
            <Apple className="mr-2 h-4 w-4" />
          )}
          {isPending ? "Signing in…" : buttonLabel}
        </Button>
      )}
      {/* Cloudflare draws its checkbox here when it wants one. */}
      <div ref={turnstileContainerRef} />
    </div>
  );
}
