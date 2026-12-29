import { expect, test } from "bun:test";
import type { BillingStatus } from "./billingApi";
import { bitcoinRenewalDue, bitcoinTermEnd, RENEWAL_WINDOW_MS } from "./subscriptionManagement";

const status: BillingStatus = {
  is_subscribed: true,
  product_id: "pro",
  product_name: "Pro",
  subscription_status: "active",
  current_period_end: "1800000000",
  can_chat: true,
  chats_remaining: null,
  payment_provider: "zaprite",
  total_tokens: null,
  used_tokens: null,
  usage_reset_date: "2026-12-29T00:00:00Z"
};

test("uses the prepaid term regardless of usage reset, meter or email", () => {
  expect(bitcoinTermEnd(status)).toBe(1_800_000_000_000);
  expect(bitcoinTermEnd({ ...status, current_period_end: 1800000000 })).toBe(1_800_000_000_000);
  expect(bitcoinTermEnd({ ...status, current_period_end: "invalid" })).toBeNull();
  expect(bitcoinTermEnd({ ...status, payment_provider: "stripe" })).toBeNull();
  expect(bitcoinTermEnd({ ...status, payment_provider: "subscription_pass" })).toBeNull();
  expect(bitcoinTermEnd({ ...status, subscription_status: "canceled" })).toBeNull();
  expect(bitcoinTermEnd({ ...status, is_subscribed: false })).toBeNull();
  expect(bitcoinTermEnd(null)).toBeNull();
});

test("starts seven days before expiry and stops at expiry", () => {
  const end = 1_800_000_000_000;
  expect(bitcoinRenewalDue(end, end - RENEWAL_WINDOW_MS - 1)).toBe(false);
  expect(bitcoinRenewalDue(end, end - RENEWAL_WINDOW_MS)).toBe(true);
  expect(bitcoinRenewalDue(end, end - 1)).toBe(true);
  expect(bitcoinRenewalDue(end, end)).toBe(false);
  expect(bitcoinRenewalDue(end, end + 1)).toBe(false);
});
