import { afterEach, expect, spyOn, test } from "bun:test";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import * as router from "@tanstack/react-router";
import * as sdk from "@mapleai/sdk";
import * as dialog from "@/components/ui/dialog";
import { ChatRuntimeProvider } from "@/contexts/ChatRuntimeContext";
import { waitForPlatform } from "@/utils/platform";
import { GuestPaymentWarningDialog } from "./GuestPaymentWarningDialog";

const spies: Array<{ mockRestore(): void }> = [];
let renderer: ReactTestRenderer | null = null;

afterEach(() => {
  if (renderer) act(() => renderer?.unmount());
  renderer = null;
  spies.splice(0).forEach((spy) => spy.mockRestore());
});

test("the subscription dialog does not block closing", async () => {
  await waitForPlatform();
  let content: Record<string, unknown> | null = null;
  spies.push(
    spyOn(router, "useNavigate").mockReturnValue((() => Promise.resolve()) as never),
    spyOn(sdk, "useOpenSecret").mockReturnValue({ auth: {} } as never),
    spyOn(dialog, "Dialog").mockImplementation(
      ((props: { children: never }) => props.children) as never
    ),
    spyOn(dialog, "DialogContent").mockImplementation(((props: Record<string, unknown>) => {
      content = props;
      return null;
    }) as never)
  );

  act(() => {
    renderer = create(
      <QueryClientProvider client={new QueryClient()}>
        <ChatRuntimeProvider>
          <GuestPaymentWarningDialog open onOpenChange={() => {}} />
        </ChatRuntimeProvider>
      </QueryClientProvider>
    );
  });

  expect(content).not.toBeNull();
  const props = content as unknown as Record<string, unknown>;
  // Radix closes on Escape, an outside click and its built-in X unless these block it.
  expect(props.onEscapeKeyDown).toBeUndefined();
  expect(props.onInteractOutside).toBeUndefined();
  expect(String(props.className)).not.toContain("[&>button]:hidden");
});
