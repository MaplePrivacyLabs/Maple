import { webOAuthCallbackUrl } from "@/utils/webOAuth";
import { createFileRoute, Link, useNavigate, useRouter } from "@tanstack/react-router";
import { useOpenSecret } from "@mapleai/sdk";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { AlertDestructive } from "@/components/AlertDestructive";
import { Loader2, Github, Mail, UserCircle } from "lucide-react";
import { Google } from "@/components/icons/Google";
import { Apple } from "@/components/icons/Apple";
import { AUTH_METHOD_BUTTON_CLASS, AuthMain } from "@/components/AuthMain";
import { invoke } from "@tauri-apps/api/core";
import { uuidv4 } from "@/utils/uuid";
import type { AppleCredential } from "@/types/apple-sign-in";
import { sha256Hex } from "@/utils/sha256";
import { AppleAuthProvider } from "@/components/AppleAuthProvider";
import { getBillingService } from "@/billing/billingService";
import { getReferralsService } from "@/services/referralsService";
import { isIOS, isTauri } from "@/utils/platform";
import { appUrl } from "@/config/domains";
import { useRouteMeta } from "@/utils/routeMeta";
import { getSafeInternalRedirect, navigateToSafeInternalRedirect } from "@/utils/internalRedirect";
import { startNativeOAuth } from "@/services/nativeOAuthAttempt";
import { useOAuthProviderPending } from "@/services/useOAuthProviderPending";
import { clearDesktopOAuthTransport } from "@/services/desktopOAuthTransport";

type LoginSearchParams = {
  next?: string;
  selected_plan?: string;
  code?: string;
};

export const Route = createFileRoute("/login")({
  component: LoginPage,
  validateSearch: (search: Record<string, unknown>): LoginSearchParams => ({
    next: getSafeInternalRedirect(search.next),
    selected_plan: typeof search.selected_plan === "string" ? search.selected_plan : undefined,
    code: typeof search.code === "string" ? search.code : undefined
  })
});

type LoginMethod = "email" | "github" | "google" | "apple" | "guest" | null;
const loginCanonicalUrl = appUrl("/login");

function LoginPage() {
  useRouteMeta({
    title: "Log In | Maple Chat",
    description: "Log in to Maple Chat, your private AI workspace.",
    canonicalUrl: loginCanonicalUrl
  });

  const navigate = useNavigate();
  const router = useRouter();
  const os = useOpenSecret();
  const { next, selected_plan, code } = Route.useSearch();
  // Set right before a full-page handoff so the authenticated-redirect
  // effect doesn't navigate in-page after the browser is already leaving.
  const leavingPageRef = useRef(false);
  const [loginMethod, setLoginMethod] = useState<LoginMethod>(null);
  const [error, setError] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const { pendingProvider, beginProvider, clearPendingProvider } = useOAuthProviderPending();

  // Use platform detection functions
  const isIOSPlatform = isIOS();
  const isTauriEnv = isTauri();

  // Redirect if already logged in
  useEffect(() => {
    if (os.auth.user && !leavingPageRef.current) {
      if (selected_plan) {
        navigate({
          to: "/pricing",
          search: { selected_plan }
        });
      } else if (next === "/redeem" && code) {
        navigate({
          to: "/redeem",
          search: { code }
        });
      } else {
        if (!navigateToSafeInternalRedirect(router.history, next)) {
          navigate({ to: "/" });
        }
      }
    }
  }, [os.auth.user, navigate, next, selected_plan, code, router]);

  const handleSubmit = async (e: React.FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setIsLoading(true);
    setError(null);
    const formData = new FormData(e.currentTarget);
    const email = formData.get("email") as string;
    const password = formData.get("password") as string;

    try {
      await os.signIn(email, password);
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
      setTimeout(() => {
        if (selected_plan) {
          navigate({
            to: "/pricing",
            search: { selected_plan }
          });
        } else {
          if (!navigateToSafeInternalRedirect(router.history, next)) {
            navigate({ to: "/" });
          }
        }
        window.scrollTo(0, 0);
      }, 100);
    } catch (error) {
      console.error(error);
      if (error instanceof Error) {
        setError(`${error.message}`);
      } else {
        setError("Something went wrong. Please try again.");
      }
    } finally {
      setIsLoading(false);
    }
  };

  const handleGitHubLogin = async () => {
    if (!beginProvider("github")) return;
    setError(null);
    try {
      console.log("[OAuth] Using", isTauriEnv ? "Tauri" : "web", "flow");

      if (isTauriEnv) {
        await startNativeOAuth("github", import.meta.env.VITE_OPEN_SECRET_API_URL, {
          selectedPlan: selected_plan,
          next,
          redemptionCode: code
        });
      } else {
        // Keep the callback on the browser origin holding this sign-in state.
        clearDesktopOAuthTransport();
        const { auth_url } = await os.initiateGitHubAuth("", webOAuthCallbackUrl("github"));
        sessionStorage.removeItem("selected_plan");
        if (selected_plan) {
          sessionStorage.setItem("selected_plan", selected_plan);
        }
        if (code) {
          sessionStorage.setItem("redeem_code", code);
        }
        sessionStorage.removeItem("post_auth_redirect");
        if (next) {
          sessionStorage.setItem("post_auth_redirect", next);
        }
        window.location.href = auth_url;
      }
    } catch (error) {
      console.error("Failed to initiate GitHub login:", error);
      clearPendingProvider();
      setError("Failed to initiate GitHub login. Please try again.");
    } finally {
      // Opening the browser does not wait for its callback or dismissal.
      if (isTauriEnv) clearPendingProvider();
    }
  };

  const handleGoogleLogin = async () => {
    if (!beginProvider("google")) return;
    setError(null);
    try {
      console.log("[OAuth] Using", isTauriEnv ? "Tauri" : "web", "flow");

      if (isTauriEnv) {
        await startNativeOAuth("google", import.meta.env.VITE_OPEN_SECRET_API_URL, {
          selectedPlan: selected_plan,
          next,
          redemptionCode: code
        });
      } else {
        // Keep the callback on the browser origin holding this sign-in state.
        clearDesktopOAuthTransport();
        const { auth_url } = await os.initiateGoogleAuth("", webOAuthCallbackUrl("google"));
        sessionStorage.removeItem("selected_plan");
        if (selected_plan) {
          sessionStorage.setItem("selected_plan", selected_plan);
        }
        if (code) {
          sessionStorage.setItem("redeem_code", code);
        }
        sessionStorage.removeItem("post_auth_redirect");
        if (next) {
          sessionStorage.setItem("post_auth_redirect", next);
        }
        window.location.href = auth_url;
      }
    } catch (error) {
      console.error("Failed to initiate Google login:", error);
      clearPendingProvider();
      setError("Failed to initiate Google login. Please try again.");
    } finally {
      // Opening the browser does not wait for its callback or dismissal.
      if (isTauriEnv) clearPendingProvider();
    }
  };

  const handleGuestSubmit = async (e: React.FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setIsLoading(true);
    setError(null);
    const formData = new FormData(e.currentTarget);
    const uuid = formData.get("uuid") as string;
    const password = formData.get("password") as string;

    try {
      await os.signInGuest(uuid, password);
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
      setTimeout(() => {
        if (selected_plan) {
          navigate({
            to: "/pricing",
            search: { selected_plan }
          });
        } else if (next === "/redeem" && code) {
          navigate({
            to: "/redeem",
            search: { code }
          });
        } else {
          if (!navigateToSafeInternalRedirect(router.history, next)) {
            navigate({ to: "/" });
          }
        }
        window.scrollTo(0, 0);
      }, 100);
    } catch (error) {
      console.error(error);
      if (error instanceof Error) {
        setError(`${error.message}`);
      } else {
        setError("Something went wrong. Please try again.");
      }
    } finally {
      setIsLoading(false);
    }
  };

  const handleAppleLogin = async () => {
    try {
      if (isTauriEnv && isIOSPlatform) {
        // Native iOS implementation using Apple Sign In plugin
        console.log("[OAuth] Initiating native Sign in with Apple for iOS");

        try {
          // Generate random UUIDs for state and nonce
          const state = uuidv4();
          const rawNonce = uuidv4();

          // SHA-256 hash the nonce before sending to Apple
          // Apple requires the nonce to be hashed with SHA-256
          const hashedNonce = await sha256Hex(rawNonce);

          // Invoke the Apple Sign in plugin
          // This will show the native Apple authentication UI
          const result = await invoke<AppleCredential>(
            "plugin:sign-in-with-apple|get_apple_id_credential",
            {
              payload: {
                scope: ["email", "fullName"],
                state,
                nonce: hashedNonce, // Send the hashed nonce to Apple
                // Disable debug mode in production
                options: {
                  debug: false
                }
              }
            }
          );

          console.log("[OAuth] Apple Sign-In completed");

          // Format the response for the API
          const appleUser = {
            user_identifier: result.user,
            identity_token: result.identityToken,
            email: result.email,
            given_name: result.fullName?.givenName,
            family_name: result.fullName?.familyName,
            nonce: rawNonce // Pass the original raw nonce to backend
          };

          // Send to backend via SDK
          try {
            await os.handleAppleNativeSignIn(appleUser, "");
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
            // Redirect after successful login
            if (selected_plan) {
              navigate({
                to: "/pricing",
                search: { selected_plan }
              });
            } else if (next === "/redeem" && code) {
              navigate({
                to: "/redeem",
                search: { code }
              });
            } else {
              if (!navigateToSafeInternalRedirect(router.history, next)) {
                navigate({ to: "/" });
              }
            }
          } catch (backendError) {
            console.error("[OAuth] Backend processing failed:", backendError);
            setError(
              backendError instanceof Error
                ? backendError.message
                : "Failed to process Apple authentication"
            );
          }
        } catch (error) {
          console.error("[OAuth] Failed to authenticate with Apple:", error);
          const errorMessage =
            error instanceof Error
              ? `Apple Sign In error: ${error.message}`
              : "Failed to authenticate with Apple. Please try again.";
          setError(errorMessage);
        }
      } else if (isTauriEnv) {
        await startNativeOAuth("apple", import.meta.env.VITE_OPEN_SECRET_API_URL, {
          selectedPlan: selected_plan,
          next,
          redemptionCode: code
        });
      } else {
        // Web flow - use AppleAuthProvider component which will initiate the flow
        console.log("[OAuth] Using web flow for Apple Sign In (Web only)");
        // Store redemption code in sessionStorage for AppleAuthProvider
        if (code) {
          sessionStorage.setItem("redeem_code", code);
        }
        // The AppleAuthProvider component handles everything for web
        // It will be triggered by the onClick event on the button
      }
    } catch (error) {
      console.error("Failed to initiate Apple login:", error);
      setError("Failed to initiate Apple login. Please try again.");
    }
  };

  if (!loginMethod) {
    return (
      <AuthMain title="Log In" description="Choose your preferred login method">
        {error && <AlertDestructive title="Note" description={error} />}
        <Button
          onClick={() => setLoginMethod("email")}
          variant="outline"
          className={AUTH_METHOD_BUTTON_CLASS}
        >
          <Mail className="mr-2 h-4 w-4" />
          Log in with Email
        </Button>
        <Button
          onClick={handleGitHubLogin}
          disabled={pendingProvider !== null}
          aria-busy={pendingProvider === "github"}
          variant="outline"
          className={AUTH_METHOD_BUTTON_CLASS}
        >
          {pendingProvider === "github" ? (
            <Loader2 className="mr-2 h-4 w-4 animate-spin" aria-hidden="true" />
          ) : (
            <Github className="mr-2 h-4 w-4" />
          )}
          {pendingProvider === "github" ? "Signing in…" : "Log in with GitHub"}
        </Button>
        <Button
          onClick={handleGoogleLogin}
          disabled={pendingProvider !== null}
          aria-busy={pendingProvider === "google"}
          variant="outline"
          className={AUTH_METHOD_BUTTON_CLASS}
        >
          {pendingProvider === "google" ? (
            <Loader2 className="mr-2 h-4 w-4 animate-spin" aria-hidden="true" />
          ) : (
            <Google className="mr-2 h-4 w-4" />
          )}
          {pendingProvider === "google" ? "Signing in…" : "Log in with Google"}
        </Button>
        {isTauriEnv ? (
          <Button onClick={handleAppleLogin} variant="outline" className={AUTH_METHOD_BUTTON_CLASS}>
            <Apple className="mr-2 h-4 w-4" />
            Log in with Apple
          </Button>
        ) : (
          <AppleAuthProvider
            onSuccess={() => {
              leavingPageRef.current = true;
            }}
            onError={(error) => setError(error.message)}
            redirectAfterLogin={(plan) => {
              if (plan) {
                navigate({ to: "/pricing", search: { selected_plan: plan } });
              } else {
                if (!navigateToSafeInternalRedirect(router.history, next)) {
                  navigate({ to: "/" });
                }
              }
            }}
            selectedPlan={selected_plan}
            inviteCode=""
            buttonVariant="outline"
            className={AUTH_METHOD_BUTTON_CLASS}
          />
        )}
        <Button
          onClick={() => setLoginMethod("guest")}
          variant="outline"
          className={AUTH_METHOD_BUTTON_CLASS}
        >
          <UserCircle className="mr-2 h-4 w-4" />
          Log in as Anonymous
        </Button>
        <div className="text-center text-sm">
          Need an account?{" "}
          <Link to="/signup" search={next ? { next } : undefined} className="underline">
            Sign Up
          </Link>
        </div>
      </AuthMain>
    );
  }

  if (loginMethod === "guest") {
    return (
      <form onSubmit={handleGuestSubmit}>
        <AuthMain title="Log In as Anonymous" description="Enter your Account ID and password.">
          {error && <AlertDestructive title="Error" description={error} />}
          <div className="grid gap-2">
            <Label htmlFor="uuid">Account ID</Label>
            <Input
              id="uuid"
              name="uuid"
              type="text"
              placeholder="Your Account ID"
              required
              autoComplete="username"
              className="font-mono"
            />
          </div>
          <div className="grid gap-2">
            <Label htmlFor="password">Password</Label>
            <Input
              id="password"
              name="password"
              type="password"
              required
              autoComplete="current-password"
            />
          </div>
          <Button type="submit" variant="primary" className="w-full" disabled={isLoading}>
            {isLoading ? (
              <>
                <Loader2 className="mr-2 h-4 w-4 animate-spin" />
                Please wait
              </>
            ) : (
              "Log In"
            )}
          </Button>
          <Button
            type="button"
            variant="outline"
            onClick={() => setLoginMethod(null)}
            className="w-full"
          >
            Back
          </Button>
          <div className="text-center text-sm">
            Need an account?{" "}
            <Link to="/signup" search={next ? { next } : undefined} className="underline">
              Sign up
            </Link>
          </div>
        </AuthMain>
      </form>
    );
  }

  return (
    <form onSubmit={handleSubmit}>
      <AuthMain title="Log In with Email" description="Enter your email and password to log in.">
        {error && <AlertDestructive title="Error" description={error} />}
        <div className="grid gap-2">
          <Label htmlFor="email">Email</Label>
          <Input
            id="email"
            name="email"
            type="email"
            placeholder="email@example.com"
            required
            autoComplete="email"
          />
        </div>
        <div className="grid gap-2">
          <Label htmlFor="password">Password</Label>
          <Input
            id="password"
            name="password"
            type="password"
            required
            autoComplete="current-password"
          />
        </div>
        <Button type="submit" variant="primary" className="w-full" disabled={isLoading}>
          {isLoading ? (
            <>
              <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              Please wait
            </>
          ) : (
            "Log In"
          )}
        </Button>
        <Button
          type="button"
          variant="outline"
          onClick={() => setLoginMethod(null)}
          className="w-full"
        >
          Back
        </Button>
        <div className="space-y-2 mt-2">
          <div className="text-center text-sm">
            Need an account?{" "}
            <Link to="/signup" search={next ? { next } : undefined} className="underline">
              Sign up
            </Link>
          </div>
          <div className="text-center text-sm">
            <Link to="/password-reset" className="hover:underline">
              Forgot password?
            </Link>
          </div>
        </div>
      </AuthMain>
    </form>
  );
}
