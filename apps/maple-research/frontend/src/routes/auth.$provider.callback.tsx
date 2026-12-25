import { createFileRoute, useNavigate, useRouter, Link } from "@tanstack/react-router";
import { useCallback, useEffect, useState, useRef } from "react";
import { useOpenSecret, type SignupVerificationOptions } from "@mapleai/sdk";
import { HostedNativeSignInConfirmation } from "@/components/HostedNativeSignInConfirmation";
import { AlertDestructive } from "@/components/AlertDestructive";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { getBillingService } from "@/billing/billingService";
import { getReferralsService } from "@/services/referralsService";
import { getSafeInternalRedirect, navigateToSafeInternalRedirect } from "@/utils/internalRedirect";
import { isTauri } from "@/utils/platform";
import {
  createTurnstileLoader,
  runTurnstileVerification,
  type TurnstileHandle
} from "@/services/turnstile";
import {
  clearDesktopOAuthTarget,
  isCurrentDesktopOAuthTarget,
  readTransportV2DesktopOAuth,
  isNativeOAuthRedirect,
  type TransportV2DesktopOAuthState,
  type DesktopOAuthProvider
} from "@/services/desktopOAuthTransport";

export const Route = createFileRoute("/auth/$provider/callback")({
  component: OAuthCallback
});

type CapturedCallbackParams = {
  code: string | null;
  state: string | null;
  appleData: unknown;
};

// Define the utility function within the file
function formatProviderName(provider: string): string {
  switch (provider.toLowerCase()) {
    case "github":
      return "GitHub";
    case "google":
      return "Google";
    case "apple":
      return "Apple";
    default:
      return provider.charAt(0).toUpperCase() + provider.slice(1);
  }
}

function asDesktopOAuthProvider(provider: string): DesktopOAuthProvider | null {
  return provider === "github" || provider === "google" || provider === "apple" ? provider : null;
}

function isTurnstileSiteKeyConfigured(): boolean {
  return Boolean(import.meta.env.VITE_TURNSTILE_SITE_KEY?.trim());
}

/** The same destination the in-page navigation uses, as a full-load URL. */
function callbackSuccessPath(
  selectedPlan: string | null,
  safePostAuthRedirect: string | undefined
): string {
  if (selectedPlan) {
    return `/pricing?selected_plan=${encodeURIComponent(selectedPlan)}`;
  }
  return safePostAuthRedirect ?? "/";
}

function readCallbackParams(provider: string): CapturedCallbackParams {
  const urlParams = new URLSearchParams(window.location.search);
  const code = urlParams.get("code");
  const state = urlParams.get("state");

  // For Apple, we might get form data instead of URL parameters
  // Apple uses form_post with POST request in some scenarios
  let appleData: unknown = null;
  if (provider === "apple" && !code) {
    // Check if we have Apple data in sessionStorage from form_post
    const appleFormData = sessionStorage.getItem("apple_form_data");
    if (appleFormData) {
      try {
        appleData = JSON.parse(appleFormData);
        sessionStorage.removeItem("apple_form_data");
      } catch (e) {
        console.error("Failed to parse Apple form data:", e);
      }
    }
  }

  return { code, state, appleData };
}

function OAuthCallback() {
  const [isProcessing, setIsProcessing] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [nativeConfirmation, setNativeConfirmation] = useState<TransportV2DesktopOAuthState | null>(
    null
  );
  const active = useRef(true);
  const redirectTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const navigate = useNavigate();
  const router = useRouter();
  const { handleGitHubCallback, handleGoogleCallback, handleAppleCallback } = useOpenSecret();
  const callbackParamsRef = useRef<CapturedCallbackParams | null>(null);
  const urlStrippedRef = useRef(false);
  const callbackStartedRef = useRef(false);
  const turnstileContainerRef = useRef<HTMLDivElement | null>(null);

  const { provider } = Route.useParams();
  const formattedProvider = formatProviderName(provider);
  const [nativeFlow] = useState(() => {
    const nativeProvider = asDesktopOAuthProvider(provider);
    return {
      requested: isNativeOAuthRedirect(),
      target: nativeProvider ? readTransportV2DesktopOAuth(nativeProvider) : null
    };
  });

  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
      if (redirectTimer.current) clearTimeout(redirectTimer.current);
      queueMicrotask(() => {
        if (!active.current && nativeFlow.target) clearDesktopOAuthTarget(nativeFlow.target);
      });
    };
  }, [nativeFlow]);

  // Helper functions for the callback process
  const handleSuccessfulAuth = useCallback(
    async (scriptAdded: boolean) => {
      if (!active.current) return;
      if (nativeFlow.requested) {
        if (!nativeFlow.target || !isCurrentDesktopOAuthTarget(nativeFlow.target)) {
          throw new Error("Native sign-in changed or expired; please restart login in Maple.");
        }
        setNativeConfirmation(nativeFlow.target);
        return;
      }

      // Handle web redirect
      const selectedPlan = sessionStorage.getItem("selected_plan");
      sessionStorage.removeItem("selected_plan");

      const postAuthRedirect = sessionStorage.getItem("post_auth_redirect");
      sessionStorage.removeItem("post_auth_redirect");
      const safePostAuthRedirect = getSafeInternalRedirect(postAuthRedirect);

      redirectTimer.current = setTimeout(() => {
        if (!active.current) return;
        if (scriptAdded) {
          // Cloudflare's script must not stay loaded in the signed-in tab, so
          // leave the page completely instead of navigating within it.
          window.location.assign(callbackSuccessPath(selectedPlan, safePostAuthRedirect));
          return;
        }
        if (selectedPlan) {
          navigate({
            to: "/pricing",
            search: { selected_plan: selectedPlan }
          });
        } else if (safePostAuthRedirect) {
          navigateToSafeInternalRedirect(router.history, safePostAuthRedirect);
        } else {
          navigate({ to: "/" });
        }
      }, 2000);
    },
    [nativeFlow, navigate, router]
  );

  const handleAuthError = useCallback(
    (error: unknown) => {
      if (!active.current) return;
      if (nativeFlow.target) clearDesktopOAuthTarget(nativeFlow.target);
      console.error(`Authentication callback error:`, error);
      if (error instanceof Error) {
        setError(error.message);
      } else {
        setError("Unknown error");
      }
      setIsProcessing(false);
    },
    [nativeFlow]
  );

  // Keep the latest SDK/router callbacks in a ref so auth context updates do
  // not tear down an in-progress Turnstile widget.
  const callbacksRef = useRef({
    handleGitHubCallback,
    handleGoogleCallback,
    handleAppleCallback,
    handleSuccessfulAuth,
    handleAuthError
  });
  callbacksRef.current = {
    handleGitHubCallback,
    handleGoogleCallback,
    handleAppleCallback,
    handleSuccessfulAuth,
    handleAuthError
  };

  useEffect(() => {
    // Captured once: after the query string is stripped below, StrictMode's
    // second effect run would read an empty search and lose code and state.
    if (!callbackParamsRef.current) {
      callbackParamsRef.current = readCallbackParams(provider);
    }
    const { code, state, appleData } = callbackParamsRef.current;

    const shouldStripQuery =
      !urlStrippedRef.current &&
      isTurnstileSiteKeyConfigured() &&
      !isTauri() &&
      Boolean(window.location.search);
    if (shouldStripQuery) {
      // Remove code and state from the address bar before Cloudflare's
      // script loads. The navigation-timing entry still holds the original
      // URL; Cloudflare's script is trusted here.
      urlStrippedRef.current = true;
      const cleanUrl = `${window.location.pathname}${window.location.hash}`;
      window.history.replaceState(window.history.state, "", cleanUrl);
    }

    const hasValidParams = Boolean((code && state) || (provider === "apple" && appleData));
    if (!hasValidParams) {
      if (!active.current) return;
      if (nativeFlow.target) clearDesktopOAuthTarget(nativeFlow.target);
      setError("Invalid callback parameters");
      setIsProcessing(false);
      return;
    }

    const supportedProvider = asDesktopOAuthProvider(provider);
    if (!supportedProvider) {
      callbacksRef.current.handleAuthError(new Error(`Unsupported provider: ${provider}`));
      return;
    }

    if (callbackStartedRef.current) {
      return;
    }

    let cancelled = false;
    const container = turnstileContainerRef.current;
    let loader: TurnstileHandle | null = container
      ? createTurnstileLoader(container, { action: "oauth_callback", execution: "render" })
      : null;

    const processCallback = async () => {
      let verification: SignupVerificationOptions | undefined;
      let scriptAdded = false;
      try {
        verification = await runTurnstileVerification(loader);
        scriptAdded = loader?.addedScript ?? false;
      } finally {
        loader?.dispose();
        loader = null;
      }

      // Under StrictMode the first mount is cancelled before this resolves;
      // the remount runs its own loader and claims callbackStartedRef.
      if (cancelled || callbackStartedRef.current) {
        return;
      }
      callbackStartedRef.current = true;

      try {
        const callbacks = callbacksRef.current;
        const onSuccess = callbacks.handleSuccessfulAuth;

        const providerCallbacks = {
          github: callbacks.handleGitHubCallback,
          google: callbacks.handleGoogleCallback,
          // Backup redirect flow for non-popup scenarios; popup Apple auth
          // runs in AppleAuthProvider.
          apple: callbacks.handleAppleCallback
        };
        const runProviderCallback = providerCallbacks[supportedProvider];
        const callbackCode = code || "";
        const callbackState = state || "";
        if (verification) {
          await runProviderCallback(callbackCode, callbackState, "", verification);
        } else {
          await runProviderCallback(callbackCode, callbackState, "");
        }

        if (!active.current) return;

        // Clear any existing billing token to prevent session mixing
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

        await onSuccess(scriptAdded);
      } catch (callbackError) {
        // Handle authentication error
        callbacksRef.current.handleAuthError(callbackError);
      } finally {
        if (active.current) setIsProcessing(false);
      }
    };

    void processCallback();

    return () => {
      cancelled = true;
      loader?.dispose();
      loader = null;
    };
  }, [nativeFlow, provider]);

  if (nativeConfirmation) {
    return (
      <Card className="max-w-md mx-auto mt-20">
        <CardHeader>
          <CardTitle>Confirm Maple sign-in</CardTitle>
        </CardHeader>
        <CardContent>
          <HostedNativeSignInConfirmation target={nativeConfirmation} />
        </CardContent>
      </Card>
    );
  }

  if (error) {
    return (
      <Card className="max-w-md mx-auto mt-20">
        <CardHeader>
          <CardTitle>Authentication Failed</CardTitle>
        </CardHeader>
        <CardContent>
          <AlertDestructive title="Error" description={error} />
          <div className="mt-4 flex justify-center">
            <Button asChild>
              <Link to="/">Try Again</Link>
            </Button>
          </div>
        </CardContent>
      </Card>
    );
  }

  // If this is a Tauri app auth flow (desktop or mobile), show processing UI
  if (nativeFlow.requested) {
    return (
      <Card className="max-w-md mx-auto mt-20">
        <CardHeader>
          <CardTitle>Processing {formattedProvider} Login</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col items-center">
          <p className="mb-4">Completing authentication...</p>
          <div className="flex justify-center">
            <Loader2 className="h-8 w-8 animate-spin" />
          </div>
          {/* Cloudflare draws its checkbox here when it wants one. */}
          <div ref={turnstileContainerRef} className="mt-4" />
        </CardContent>
      </Card>
    );
  }

  // Regular processing UI for web flow
  if (isProcessing) {
    return (
      <Card className="max-w-md mx-auto mt-20">
        <CardHeader>
          <CardTitle>Processing {formattedProvider} Login</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col items-center">
          <Loader2 className="h-8 w-8 animate-spin" />
          {/* Cloudflare draws its checkbox here when it wants one. */}
          <div ref={turnstileContainerRef} className="mt-4" />
        </CardContent>
      </Card>
    );
  }

  return (
    <Card className="max-w-md mx-auto mt-20">
      <CardHeader>
        <CardTitle>{formattedProvider} Authentication Successful</CardTitle>
      </CardHeader>
      <CardContent>
        You have successfully authenticated with {formattedProvider}.
        {sessionStorage.getItem("selected_plan")
          ? "Redirecting to complete your plan selection..."
          : "Redirecting to home page..."}
      </CardContent>
    </Card>
  );
}
