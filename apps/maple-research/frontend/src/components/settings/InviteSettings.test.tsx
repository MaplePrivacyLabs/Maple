import { afterEach, describe, expect, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import type { GetReferralResponse } from "@/services/referralsApi";
import { InviteSettingsView, type InviteSettingsViewProps } from "./InviteSettings";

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

function renderView(overrides: Partial<InviteSettingsViewProps> = {}): ReactTestRenderer {
  const props: InviteSettingsViewProps = {
    data: {
      code: "K7QMP4XA",
      disabled: false,
      joined: 2,
      pending_rewards: 1,
      rewards_earned: 1,
      discount_percent: 20,
      incoming_referral: null
    },
    isLoading: false,
    isError: false,
    isFree: false,
    isMinting: false,
    mintError: null,
    onRetry: () => {},
    onMintCode: () => {},
    onSeePlans: () => {},
    onCopy: () => {},
    ...overrides
  };

  let created!: ReactTestRenderer;
  act(() => {
    created = create(<InviteSettingsView {...props} />);
  });
  renderer = created;
  return created;
}

function textContent(node: ReactTestInstance): string {
  return node.children
    .map((child) => (typeof child === "string" ? child : textContent(child)))
    .join("");
}

describe("InviteSettingsView", () => {
  test("shows explicit mint button when code is null and triggers onMintCode", () => {
    let minted = 0;
    const data: GetReferralResponse = {
      code: null,
      disabled: false,
      joined: 0,
      pending_rewards: 0,
      rewards_earned: 0,
      discount_percent: 20,
      incoming_referral: null
    };
    const tree = renderView({
      data,
      onMintCode: () => {
        minted += 1;
      }
    });

    const buttons = tree.root.findAllByType("button");
    const mintButton = buttons.find((b) => textContent(b).includes("Create your invite link"));
    expect(mintButton).toBeDefined();
    expect(tree.root.findAllByType("input")).toHaveLength(0);
    // No 0 / $0 stat cards before a link exists.
    expect(textContent(tree.root)).not.toContain("Friends joined");
    expect(textContent(tree.root)).not.toContain("Friends subscribed");
    expect(textContent(tree.root)).not.toContain("Extra usage earned");

    act(() => {
      mintButton!.props.onClick();
    });
    expect(minted).toBe(1);
  });

  test("hides share link and copy buttons when code is disabled", () => {
    const tree = renderView({
      data: {
        code: "K7QMP4XA",
        disabled: true,
        joined: 5,
        pending_rewards: 0,
        rewards_earned: 2,
        discount_percent: 20,
        incoming_referral: null
      }
    });

    expect(textContent(tree.root)).toContain("Your invite link is currently disabled.");
    expect(tree.root.findAllByType("input")).toHaveLength(0);
    expect(tree.root.findAllByType("button")).toHaveLength(0);
  });

  test("renders Pro state with one link row, compact code line, dollar headline, and inline terms", async () => {
    const copied: string[] = [];
    const tree = renderView({
      data: {
        code: "K7QMP4XA",
        disabled: false,
        joined: 3,
        pending_rewards: 1,
        rewards_earned: 2,
        discount_percent: 15,
        incoming_referral: null
      },
      onCopy: (value) => {
        copied.push(value);
      }
    });

    const allText = textContent(tree.root);
    expect(allText).toContain("Give a friend 15% off. Get $10 of extra usage.");
    expect(allText).toContain("Friends joined3Signed up with your link");
    expect(allText).toContain("Friends subscribed32 earned · 1 pending");
    expect(allText).toContain("Extra usage earned$20+$10 pending");
    expect(allText).toContain("Or share codeK7QMP4XA");
    expect(allText).not.toContain("See plans");
    expect(allText.toLowerCase()).not.toContain("credits");

    const inputs = tree.root.findAllByType("input");
    expect(inputs).toHaveLength(1);
    expect(inputs[0]?.props.value).toBe("maple.ai/invite#K7QMP4XA");

    const buttons = tree.root.findAllByType("button");
    const copyLinkBtn = buttons.find((b) => textContent(b).includes("Copy link"));
    const copyCodeBtn = buttons.find((b) => b.props["aria-label"] === "Copy code");
    expect(copyLinkBtn).toBeDefined();
    expect(copyCodeBtn).toBeDefined();

    await act(async () => {
      await copyLinkBtn!.props.onClick();
    });
    await act(async () => {
      await copyCodeBtn!.props.onClick();
    });
    expect(copied).toEqual(["https://maple.ai/invite#K7QMP4XA", "K7QMP4XA"]);

    const termsLink = tree.root.findByType("a");
    expect(termsLink.props.href).toBe("https://maple.ai/referral-terms");
  });

  test("renders the Free-plan waiting notice with a See plans action and neutral copy", () => {
    let seePlans = 0;
    const tree = renderView({
      isFree: true,
      onSeePlans: () => {
        seePlans += 1;
      },
      data: {
        code: "K7QMP4XA",
        disabled: false,
        joined: 1,
        pending_rewards: 0,
        rewards_earned: 1,
        discount_percent: null,
        incoming_referral: null
      }
    });

    const allText = textContent(tree.root);
    expect(allText).toContain("Invite a friend to Maple. Get $10 of extra usage.");
    expect(allText).not.toContain("% off");
    expect(allText).toContain("Your extra usage is waiting for a paid plan.");
    expect(allText).toContain("Extra usage earned$10");
    expect(allText).toContain("Waiting for a paid plan");
    expect(allText.toLowerCase()).not.toContain("credits");
    // The notice sits with the rewards, after the share card.
    expect(allText.indexOf("Your invite")).toBeLessThan(
      allText.indexOf("Your extra usage is waiting")
    );

    const seePlansBtn = tree.root
      .findAllByType("button")
      .find((b) => textContent(b).includes("See plans"));
    act(() => {
      seePlansBtn!.props.onClick();
    });
    expect(seePlans).toBe(1);
  });

  test("stat tiles clearly show joined, subscribed, and extra usage states for paid and Free accounts", () => {
    const sub = (
      joined: number,
      pending_rewards: number,
      rewards_earned: number,
      isFree = false
    ): string => {
      const tree = renderView({
        isFree,
        data: {
          code: "K7QMP4XA",
          disabled: false,
          joined,
          pending_rewards,
          rewards_earned,
          discount_percent: 20,
          incoming_referral: null
        }
      });
      const text = textContent(tree.root);
      act(() => tree.unmount());
      renderer = undefined;
      return text;
    };

    const empty = sub(0, 0, 0);
    expect(empty).toContain("Friends joined0Share your link to get started");
    expect(empty).toContain("Friends subscribed0On a paid Pro or Max plan");
    expect(empty).toContain("Extra usage earned$0$10 after their 2nd paid month");

    const joinedOnly = sub(2, 0, 0);
    expect(joinedOnly).toContain("Friends joined2Signed up with your link");
    expect(joinedOnly).toContain("Friends subscribed0On a paid Pro or Max plan");
    expect(joinedOnly).toContain("Extra usage earned$0$10 after their 2nd paid month");

    const pendingOnly = sub(2, 1, 0);
    expect(pendingOnly).toContain("Friends joined2Signed up with your link");
    expect(pendingOnly).toContain("Friends subscribed1Waiting on 2nd paid month");
    expect(pendingOnly).toContain("Extra usage earned$0+$10 pending");

    const mixed = sub(2, 1, 1);
    expect(mixed).toContain("Friends subscribed21 earned · 1 pending");
    expect(mixed).toContain("Extra usage earned$10+$10 pending");

    const settled = sub(3, 0, 2);
    expect(settled).toContain("Friends subscribed22 rewards earned");
    expect(settled).toContain("Extra usage earned$20Added to your usage balance");

    const freeSettled = sub(2, 0, 1, true);
    expect(freeSettled).toContain("Friends subscribed11 reward earned");
    expect(freeSettled).toContain("Extra usage earned$10Waiting for a paid plan");

    const freeMixed = sub(2, 1, 1, true);
    expect(freeMixed).toContain("Friends subscribed21 earned · 1 pending");
    expect(freeMixed).toContain("Extra usage earned$10Waiting · +$10 pending");
  });

  test("renders error state with retry callback", () => {
    let retried = 0;
    const tree = renderView({
      data: undefined,
      isError: true,
      onRetry: () => {
        retried += 1;
      }
    });

    expect(textContent(tree.root)).toContain("Couldn't load your invite. Try again.");
    const retryBtn = tree.root.findByType("button");
    act(() => {
      retryBtn.props.onClick();
    });
    expect(retried).toBe(1);
  });

  test("hides share-to-start cards and empty Free waiting notice when code is disabled with no activity", () => {
    const tree = renderView({
      isFree: true,
      data: {
        code: "K7QMP4XA",
        disabled: true,
        joined: 0,
        pending_rewards: 0,
        rewards_earned: 0,
        discount_percent: 20,
        incoming_referral: null
      }
    });

    const allText = textContent(tree.root);
    expect(allText).toContain("Your invite link is currently disabled.");
    expect(allText).not.toContain("Share your link to get started");
    expect(allText).not.toContain("Extra usage waits until you're on a paid plan.");
  });
});
