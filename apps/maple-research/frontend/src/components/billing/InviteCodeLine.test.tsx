import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import type { GetReferralResponse, ReferralClaimResponse } from "@/services/referralsApi";
import {
  holdReferralCode,
  resetReferralCodeStateForTests,
  settleReferralClaim
} from "@/services/referralCode";
import { inviteCodeErrorMessage, useRejectedClaimReason } from "@/services/useReferralStatus";
import { CheckoutVoucherAlert } from "./CheckoutVoucherAlert";
import { InviteCodeLineView, type InviteCodeLineViewProps } from "./InviteCodeLine";
import { RedeemInvitePointerView } from "./RedeemInvitePointer";

let renderer: ReactTestRenderer | undefined;

afterEach(async () => {
  if (renderer) {
    const toUnmount = renderer;
    renderer = undefined;
    await act(async () => {
      toUnmount.unmount();
    });
  }
});

function textContent(node: ReactTestInstance): string {
  return node.children
    .map((child) => (typeof child === "string" ? child : textContent(child)))
    .join("");
}

function unreferredStatus(discountPercent: number | null = 20): GetReferralResponse {
  return {
    code: null,
    disabled: false,
    joined: 0,
    pending_rewards: 0,
    rewards_earned: 0,
    discount_percent: discountPercent,
    incoming_referral: null
  };
}

function appliedStatus(discountPercent: number | null = 20): GetReferralResponse {
  return {
    ...unreferredStatus(discountPercent),
    incoming_referral: {
      referral_id: "ref_123",
      status: "pending",
      discount_eligible: true,
      claimed_on: "2026-12-17"
    }
  };
}

function renderLine(overrides: Partial<InviteCodeLineViewProps> = {}): ReactTestRenderer {
  const props: InviteCodeLineViewProps = {
    phoneBuild: false,
    eligibleQueryEnabled: true,
    referralStatus: unreferredStatus(20),
    isError: false,
    useBitcoin: false,
    sitewidePromoActive: false,
    onClaimCode: async () => ({ status: "applied", referral_id: "ref_1" }),
    onClaimApplied: () => {},
    onSwitchToCard: () => {},
    ...overrides
  };

  let created!: ReactTestRenderer;
  act(() => {
    created = create(<InviteCodeLineView {...props} />);
  });
  renderer = created;
  return created;
}

describe("InviteCodeLineView", () => {
  test("hides on phone builds and whenever the referral query is not enabled", () => {
    expect(renderLine({ phoneBuild: true }).toJSON()).toBeNull();
    // Signed out, flag off, guest, or paid: nothing is promised.
    expect(renderLine({ eligibleQueryEnabled: false }).toJSON()).toBeNull();
    expect(
      renderLine({ eligibleQueryEnabled: false, referralStatus: undefined }).toJSON()
    ).toBeNull();
  });

  test("shows applied state dynamically for discount_percent, sitewide promo, and null discount", () => {
    const applied20 = renderLine({ referralStatus: appliedStatus(20) });
    expect(textContent(applied20.root)).toBe(
      "Invite code applied. 20% off your first month of Pro or Max."
    );

    const applied15 = renderLine({ referralStatus: appliedStatus(15) });
    expect(textContent(applied15.root)).toBe(
      "Invite code applied. 15% off your first month of Pro or Max."
    );

    const appliedSitewide = renderLine({
      referralStatus: appliedStatus(20),
      sitewidePromoActive: true
    });
    expect(textContent(appliedSitewide.root)).toBe("Invite code applied.");

    const appliedNull = renderLine({ referralStatus: appliedStatus(null) });
    expect(textContent(appliedNull.root)).toBe("Invite code applied.");
  });

  test("with Bitcoin selected, explains the card-only discount and offers Switch to card", () => {
    let switched = 0;
    const tree = renderLine({
      referralStatus: appliedStatus(20),
      useBitcoin: true,
      onSwitchToCard: () => {
        switched += 1;
      }
    });

    expect(textContent(tree.root)).toContain("Your invite discount needs a card.");
    expect(textContent(tree.root)).not.toContain("% off");
    const switchBtn = tree.root.findByType("button");
    expect(textContent(switchBtn)).toBe("Switch to card");
    act(() => {
      switchBtn.props.onClick();
    });
    expect(switched).toBe(1);
  });

  test("opens inline input, submits normalized code, handles errors, and invalidates on applied", async () => {
    let appliedCount = 0;
    const submitted: string[] = [];
    let nextResponse: () => Promise<ReferralClaimResponse> = async () => ({
      status: "not_found"
    });

    const tree = renderLine({
      onClaimCode: async (code) => {
        submitted.push(code);
        return nextResponse();
      },
      onClaimApplied: () => {
        appliedCount += 1;
      }
    });

    const openBtn = tree.root.findByType("button");
    expect(textContent(openBtn)).toContain("Have an invite code?");
    act(() => {
      openBtn.props.onClick();
    });

    const input = tree.root.findByType("input");
    const label = tree.root.findByType("label");
    expect(textContent(label)).toBe("Have an invite code?");
    expect(label.props.htmlFor).toBe(input.props.id);
    act(() => {
      input.props.onChange({ target: { value: "k7qm p4xa" } });
    });

    const form = tree.root.findByType("form");
    await act(async () => {
      await form.props.onSubmit({ preventDefault: () => {} });
    });
    expect(submitted).toEqual(["K7QMP4XA"]);
    expect(textContent(tree.root)).toContain(inviteCodeErrorMessage("not_found"));

    // Own code error
    nextResponse = async () => ({ status: "own_code" });
    await act(async () => {
      await form.props.onSubmit({ preventDefault: () => {} });
    });
    expect(textContent(tree.root)).toContain(inviteCodeErrorMessage("own_code"));

    // Network / 503 error
    nextResponse = async () => {
      throw new Error("503");
    };
    await act(async () => {
      await form.props.onSubmit({ preventDefault: () => {} });
    });
    expect(textContent(tree.root)).toContain(inviteCodeErrorMessage("network_error"));

    // Applied triggers onClaimApplied and closes input
    nextResponse = async () => ({ status: "applied", referral_id: "ref_9" });
    await act(async () => {
      await form.props.onSubmit({ preventDefault: () => {} });
    });
    expect(appliedCount).toBe(1);
    expect(tree.root.findAllByType("input")).toHaveLength(0);
  });

  test("maps all error statuses to clear copy and shows one-time rejected link reason", () => {
    expect(inviteCodeErrorMessage("already_used")).toContain("already used an invite code");
    expect(inviteCodeErrorMessage("account_not_eligible")).toContain("new customers");

    const tree = renderLine({ initialRejectedReason: "own_code" });
    expect(textContent(tree.root)).toContain(inviteCodeErrorMessage("own_code"));
  });
});

describe("useRejectedClaimReason", () => {
  function Probe({ userId, enabled }: { userId: string | undefined; enabled: boolean }) {
    const reason = useRejectedClaimReason(userId, enabled);
    return (
      <InviteCodeLineView
        phoneBuild={false}
        eligibleQueryEnabled={enabled}
        referralStatus={unreferredStatus(20)}
        isError={false}
        useBitcoin={false}
        sitewidePromoActive={false}
        initialRejectedReason={reason}
        onClaimCode={async () => ({ status: "applied" })}
        onClaimApplied={() => {}}
        onSwitchToCard={() => {}}
      />
    );
  }

  beforeEach(resetReferralCodeStateForTests);
  afterEach(resetReferralCodeStateForTests);

  test("shows a rejection that settles after the line is enabled, only to the claiming account", async () => {
    holdReferralCode("K7QMP4XA");
    let rejectClaim!: (result: ReferralClaimResponse) => void;
    const claim = settleReferralClaim(
      "user-a",
      () =>
        new Promise<ReferralClaimResponse>((resolve) => {
          rejectClaim = resolve;
        })
    );

    let tree!: ReactTestRenderer;
    act(() => {
      tree = create(<Probe userId="user-a" enabled />);
    });
    renderer = tree;
    expect(tree.root.findAllByProps({ role: "alert" })).toHaveLength(0);

    // The slow /claim answers only now, long after `enabled` turned true.
    await act(async () => {
      rejectClaim({ status: "own_code" });
      await claim;
    });
    expect(textContent(tree.root)).toContain(inviteCodeErrorMessage("own_code"));

    // Another account signs in on the same page: the notice does not follow.
    act(() => {
      tree.update(<Probe userId="user-b" enabled />);
    });
    expect(tree.root.findAllByProps({ role: "alert" })).toHaveLength(0);

    // A late result for user-a is not shown to user-b either.
    holdReferralCode("ZZZZZZZZ");
    await act(async () => {
      await settleReferralClaim("user-a", async () => ({ status: "not_found" }));
    });
    expect(tree.root.findAllByProps({ role: "alert" })).toHaveLength(0);
  });

  test("picks up a rejection that settled before the line was enabled", async () => {
    holdReferralCode("K7QMP4XA");
    await settleReferralClaim("user-a", async () => ({ status: "not_found" }));

    let tree!: ReactTestRenderer;
    act(() => {
      tree = create(<Probe userId="user-a" enabled={false} />);
    });
    renderer = tree;
    expect(tree.toJSON()).toBeNull();

    act(() => {
      tree.update(<Probe userId="user-a" enabled />);
    });
    expect(textContent(tree.root)).toContain(inviteCodeErrorMessage("not_found"));
  });

  test("does not show Switch to card when Bitcoin is selected during a sitewide promo", () => {
    const tree = renderLine({
      useBitcoin: true,
      sitewidePromoActive: true,
      referralStatus: {
        code: null,
        disabled: false,
        joined: 0,
        pending_rewards: 0,
        rewards_earned: 0,
        discount_percent: 20,
        incoming_referral: {
          referral_id: "ref_1",
          status: "pending",
          discount_eligible: true,
          claimed_on: "2026-12-18"
        }
      }
    });

    const text = textContent(tree.root);
    expect(text).toContain("Invite code applied.");
    expect(text).not.toContain("Switch to card");
  });
});

describe("RedeemInvitePointerView", () => {
  test("hides when invisible", () => {
    let created!: ReactTestRenderer;
    act(() => {
      created = create(<RedeemInvitePointerView visible={false} />);
    });
    renderer = created;
    expect(created.toJSON()).toBeNull();
  });
});

describe("CheckoutVoucherAlert", () => {
  test("offers primary retry and secondary Continue at full price fallback", () => {
    let retried = 0;
    let continued = 0;
    let created!: ReactTestRenderer;
    act(() => {
      created = create(
        <CheckoutVoucherAlert
          message="Couldn't verify your invite discount — please try again."
          onRetry={() => {
            retried += 1;
          }}
          onContinueFullPrice={() => {
            continued += 1;
          }}
        />
      );
    });
    renderer = created;

    const buttons = created.root.findAllByType("button");
    const retryBtn = buttons.find((b) => textContent(b) === "Try again");
    const fullPriceBtn = buttons.find((b) => textContent(b) === "Continue at full price");
    expect(retryBtn).toBeDefined();
    expect(fullPriceBtn).toBeDefined();

    act(() => {
      retryBtn!.props.onClick();
      fullPriceBtn!.props.onClick();
    });
    expect(retried).toBe(1);
    expect(continued).toBe(1);
  });

  test("disables actions while checkout is in flight", () => {
    let created!: ReactTestRenderer;
    act(() => {
      created = create(
        <CheckoutVoucherAlert
          message="Couldn't verify your invite discount — please try again."
          disabled
          onRetry={() => {}}
          onContinueFullPrice={() => {}}
        />
      );
    });
    renderer = created;

    const buttons = created.root.findAllByType("button");
    expect(buttons).toHaveLength(2);
    for (const button of buttons) {
      expect(button.props.disabled).toBe(true);
    }
  });
});
