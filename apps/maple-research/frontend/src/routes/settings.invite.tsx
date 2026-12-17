import { createFileRoute } from "@tanstack/react-router";
import { InviteSettings } from "@/components/settings/InviteSettings";

export const Route = createFileRoute("/settings/invite")({
  component: InviteSettings
});
