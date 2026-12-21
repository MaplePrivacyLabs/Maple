import { Link, useLocation } from "@tanstack/react-router";
import { AuthCard, AuthPage } from "@/components/AuthMain";
import { Button } from "@/components/ui/button";
import { getAppEntryRedirect } from "@/utils/internalRedirect";

export function AppEntryPage() {
  const location = useLocation();
  const next = getAppEntryRedirect(location.href);
  return (
    <AuthPage>
      <AuthCard className="text-center">
        <img src="/maple-research-icon.svg" alt="" className="mx-auto mb-4 h-14 w-14" />
        <h1 className="text-2xl font-semibold leading-tight text-[#221a18] dark:text-foreground">
          Maple Research
        </h1>
        <p className="mt-2 text-sm leading-6 text-[#6f625d] dark:text-muted-foreground">
          Log in or sign up to continue.
        </p>

        <div className="mt-6 grid gap-3">
          <Button asChild variant="primary" size="lg" className="h-12">
            <Link to="/login" search={next ? { next } : undefined}>
              Log in
            </Link>
          </Button>
          <Button
            asChild
            variant="outline"
            size="lg"
            className="h-12 bg-white/50 dark:bg-white/[0.03]"
          >
            <Link to="/signup" search={next ? { next } : undefined}>
              Sign up
            </Link>
          </Button>
        </div>
      </AuthCard>
    </AuthPage>
  );
}
