import { afterEach, beforeEach, describe, expect, mock, spyOn, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import * as sdk from "@mapleai/sdk";
import * as router from "@tanstack/react-router";
import * as themeContext from "@/contexts/ThemeContext";
import * as localState from "@/state/useLocalState";
import { AccountSettings } from "./AccountSettings";

function textContent(node: ReactTestInstance): string {
  return node.children
    .map((child) => (typeof child === "string" ? child : textContent(child)))
    .join("");
}

describe("AccountSettings", () => {
  let renderer: ReactTestRenderer | null = null;
  let verifyEmailMock: ReturnType<typeof mock>;
  let refetchUserMock: ReturnType<typeof mock>;
  let requestNewVerificationEmailMock: ReturnType<typeof mock>;
  let restores: Array<() => void> = [];

  function mockEnvironment(options: { emailVerified: boolean; loginMethod?: string }) {
    verifyEmailMock = mock(async () => {});
    refetchUserMock = mock(async () => {});
    requestNewVerificationEmailMock = mock(async () => {});

    const linkSpy = spyOn(router, "Link").mockImplementation((({
      children,
      to
    }: {
      children: React.ReactNode;
      to: string;
    }) => <a href={to}>{children}</a>) as unknown as typeof router.Link);

    const osSpy = spyOn(sdk, "useOpenSecret").mockReturnValue({
      auth: {
        user: {
          user: {
            id: "user-1",
            email: "stephen@maple.ai",
            email_verified: options.emailVerified,
            login_method: options.loginMethod ?? "email"
          }
        }
      },
      verifyEmail: verifyEmailMock,
      refetchUser: refetchUserMock,
      requestNewVerificationEmail: requestNewVerificationEmailMock
    } as unknown as ReturnType<typeof sdk.useOpenSecret>);

    const themeSpy = spyOn(themeContext, "useTheme").mockReturnValue({
      theme: "system",
      resolvedTheme: "light",
      setTheme: () => {}
    } as unknown as ReturnType<typeof themeContext.useTheme>);

    const billingSpy = spyOn(localState, "useBillingState").mockReturnValue({
      billingStatus: null
    } as unknown as ReturnType<typeof localState.useBillingState>);

    restores = [
      () => linkSpy.mockRestore(),
      () => osSpy.mockRestore(),
      () => themeSpy.mockRestore(),
      () => billingSpy.mockRestore()
    ];
  }

  beforeEach(() => {
    restores = [];
  });

  afterEach(() => {
    if (renderer) act(() => renderer?.unmount());
    renderer = null;
    for (const restore of restores) restore();
    restores = [];
  });

  test("omits inline verification code entry when dev mode input is disabled", () => {
    mockEnvironment({ emailVerified: false });

    act(() => {
      renderer = create(<AccountSettings showDevVerificationCodeInput={false} />);
    });

    expect(textContent(renderer!.root)).toContain("resend verification email");
    expect(renderer!.root.findAllByProps({ id: "settings-verification-code" })).toHaveLength(0);
  });

  test("submits a trimmed verification code and refetches user in dev mode", async () => {
    mockEnvironment({ emailVerified: false });

    act(() => {
      renderer = create(<AccountSettings showDevVerificationCodeInput />);
    });

    const codeInput = renderer!.root.findByProps({ id: "settings-verification-code" });
    await act(async () => {
      codeInput.props.onChange({
        target: { value: "  3f6c2d1e-8b4a-4c7e-9f21-5a0d7b6e4c19  " }
      });
    });

    const form = renderer!.root.findByType("form");
    await act(async () => {
      await form.props.onSubmit({ preventDefault() {} });
    });

    expect(verifyEmailMock).toHaveBeenCalledWith("3f6c2d1e-8b4a-4c7e-9f21-5a0d7b6e4c19");
    expect(refetchUserMock).toHaveBeenCalledTimes(1);
    expect(renderer!.root.findByProps({ id: "settings-verification-code" }).props.value).toBe("");
  });

  test("surfaces an error message when dev-mode verification fails", async () => {
    mockEnvironment({ emailVerified: false });
    verifyEmailMock.mockImplementationOnce(async () => {
      throw new Error("Invalid verification code");
    });

    act(() => {
      renderer = create(<AccountSettings showDevVerificationCodeInput />);
    });

    await act(async () => {
      renderer!.root
        .findByProps({ id: "settings-verification-code" })
        .props.onChange({ target: { value: "bad-code" } });
    });

    await act(async () => {
      await renderer!.root.findByType("form").props.onSubmit({ preventDefault() {} });
    });

    expect(refetchUserMock).not.toHaveBeenCalled();
    expect(textContent(renderer!.root)).toContain("Invalid verification code");
  });

  test("hides verification controls once the email is verified", () => {
    mockEnvironment({ emailVerified: true });

    act(() => {
      renderer = create(<AccountSettings showDevVerificationCodeInput />);
    });

    expect(renderer!.root.findAllByProps({ id: "settings-verification-code" })).toHaveLength(0);
    expect(textContent(renderer!.root)).not.toContain("resend verification email");
  });
});
