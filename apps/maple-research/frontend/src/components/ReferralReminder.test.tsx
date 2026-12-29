import { afterAll, afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { flagsClient } from "@/services/flags";
import { useReferralReminder } from "./useReferralReminder";

const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
let view: ReactTestRenderer;
let send: (key: string) => void;
let enabled = true;

function Chat({ user = "first", chat = "a", open = true }) {
  const { onAccepted, reminder } = useReferralReminder(user, chat);
  send = onAccepted;
  return open ? reminder : null;
}

const flag = spyOn(flagsClient, "isEnabled");
afterAll(() => {
  flag.mockRestore();
});
beforeEach(() => {
  const seen = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => seen.get(key),
      setItem: (key: string, value: string) => seen.set(key, value)
    }
  });
  enabled = true;
  flag.mockImplementation(async () => enabled);
  act(() => {
    view = create(<Chat />);
  });
});

afterEach(() => {
  act(() => view.unmount());
  flag.mockClear();
  if (original) Object.defineProperty(globalThis, "localStorage", original);
  else Reflect.deleteProperty(globalThis, "localStorage");
});

async function accept(chat: string, times: number) {
  await act(async () => {
    for (let i = 0; i < times; i++) send(chat);
  });
}

test("waits for three live sends in one chat and an open sidebar", async () => {
  expect(view.toJSON()).toBeNull();
  await accept("a", 2);
  act(() => view.update(<Chat chat="b" open={false} />));
  await accept("b", 2);
  expect(flag).not.toHaveBeenCalled();
  await accept("b", 1);
  expect(flag).not.toHaveBeenCalled();
  await act(async () => {
    view.update(<Chat chat="b" />);
  });
  expect(view.root.findByType("a").props.href).toBe("/settings/invite");
  act(() => view.root.findByType("button").props.onClick());
  await accept("b", 1);
  expect(view.toJSON()).toBeNull();
});

test("an ignored impression persists for that account only", async () => {
  await accept("a", 3);
  expect(view.toJSON()).not.toBeNull();
  act(() => {
    view.unmount();
    view = create(<Chat />);
  });
  await accept("a", 3);
  expect(view.toJSON()).toBeNull();
  act(() => view.update(<Chat user="second" />));
  await accept("a", 3);
  expect(view.toJSON()).not.toBeNull();
  act(() => view.root.findByType("a").props.onClick());
  expect(view.toJSON()).toBeNull();
});

test("keeps the card hidden when referrals are disabled", async () => {
  enabled = false;
  await accept("a", 3);
  expect(view.toJSON()).toBeNull();
});
