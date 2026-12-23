import { Link } from "@tanstack/react-router";
import { AuthBackdrop } from "@/components/AuthBackdrop";
import { AuthHeader } from "@/components/AuthHeader";
import { cn } from "@/utils/utils";

/** Sign-in method rows on the login and signup screens. */
export const AUTH_METHOD_BUTTON_CLASS =
  "w-full justify-start bg-white/50 px-4 dark:bg-white/[0.03]";

/** The signed-out page: backdrop, header, a centred slot for the card, and the legal line. */
export function AuthPage({ children }: { children: React.ReactNode }) {
  return (
    <div className="relative isolate flex min-h-dvh flex-col overflow-hidden text-[#221a18] dark:text-foreground">
      <AuthBackdrop />

      <div className="relative">
        <AuthHeader />
      </div>

      <main className="relative flex flex-1 items-center justify-center px-4 pb-2 pt-10 sm:px-6">
        {children}
      </main>

      {/* A scrim in the page colour, so the legal line never sits straight on the dots. */}
      <footer className="relative bg-gradient-to-t from-[#f3ebe6] via-[#f3ebe6]/85 to-transparent px-4 pb-6 pt-14 text-center text-xs font-medium text-[#5c504b] dark:from-[#070504] dark:via-[#070504]/85 dark:text-neutral-300">
        <div className="flex flex-wrap items-center justify-center gap-x-4 gap-y-2">
          <span>© {new Date().getFullYear()} Maple Privacy Labs Inc.</span>
          <Link to="/terms" className="hover:text-[#221a18] dark:hover:text-foreground">
            Terms
          </Link>
          <Link to="/privacy" className="hover:text-[#221a18] dark:hover:text-foreground">
            Privacy
          </Link>
        </div>
      </footer>
    </div>
  );
}

// The card has its own light: a lit top edge, a faint coral bloom under it, and a surface
// that falls off toward the bottom, so it reads as an object in front of the backdrop.
export function AuthCard({
  children,
  className
}: {
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <section
      className={cn(
        "relative w-full max-w-sm overflow-hidden rounded-xl border border-[#9e7469]/25 bg-gradient-to-b from-white/95 via-[#fffaf7]/90 to-[#f6e9e2]/85 p-6 shadow-[inset_0_1px_0_rgba(255,255,255,0.9),0_1px_2px_rgba(120,60,40,0.12),0_28px_80px_-24px_rgba(120,60,40,0.5)] backdrop-blur-xl dark:border-white/10 dark:from-[#2a1e1a]/90 dark:via-[#17110f]/90 dark:to-[#0b0807]/90 dark:shadow-[inset_0_1px_0_rgba(255,255,255,0.09),0_0_0_1px_rgba(0,0,0,0.6),0_30px_90px_-20px_rgba(255,151,113,0.3)] sm:p-7",
        className
      )}
    >
      <div
        aria-hidden="true"
        className="pointer-events-none absolute inset-x-0 top-0 h-40 bg-[radial-gradient(120%_100%_at_50%_0%,rgba(255,151,113,0.15),transparent_70%)]"
      />
      <div
        aria-hidden="true"
        className="pointer-events-none absolute inset-x-6 top-0 h-px bg-gradient-to-r from-transparent via-[hsl(var(--maple-primary))]/70 to-transparent"
      />
      <div className="relative">{children}</div>
    </section>
  );
}

type AuthMainProps = {
  children: React.ReactNode;
  title: string;
  description?: string;
};

export function AuthMain({ children, title, description }: AuthMainProps) {
  return (
    <AuthPage>
      <AuthCard>
        <div className="mb-5">
          <h1 className="text-2xl font-semibold leading-tight text-[#221a18] dark:text-foreground">
            {title}
          </h1>
          {description && (
            <p className="mt-2 text-sm leading-6 text-[#6f625d] dark:text-muted-foreground">
              {description}
            </p>
          )}
        </div>
        <div className="grid gap-4">{children}</div>
      </AuthCard>
    </AuthPage>
  );
}
