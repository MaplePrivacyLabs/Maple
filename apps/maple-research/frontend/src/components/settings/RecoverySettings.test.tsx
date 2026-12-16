import { afterEach, expect, mock, test } from "bun:test";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";
import { RecoverySettings } from "./RecoverySettings";
import { RecoveryCodeSettings } from "./RecoveryCodeSettings";

const CODE = "MPLRC1-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-0000-39YZ-VTQZ";
let view: ReactTestRenderer;
afterEach(() => {
  if (view) act(() => view.unmount());
});
function api() {
  return {
    getRecoveryCodeStatus: mock(async () => ({
      enrolled: false,
      issued_at: null,
      last_used_at: null,
      use_count: 0
    })),
    enrollRecoveryCode: mock(async () => ({ recovery_code: CODE })),
    rotateRecoveryCode: mock(async () => ({ recovery_code: CODE })),
    disableRecoveryCode: mock(async () => {})
  };
}
function text(node: ReactTestInstance): string {
  return node.children.map((child) => (typeof child === "string" ? child : text(child))).join("");
}
async function click(label: string) {
  await act(async () => {
    await view.root
      .findAllByType("button")
      .find((node) => text(node) === label)!
      .props.onClick();
  });
}

test("mounts recovery code management directly and forwards lock changes", async () => {
  const service = api();
  const lock = mock((value: boolean) => {
    void value;
  });
  await act(async () => {
    view = create(<RecoverySettings api={service} disabled={false} onLockChange={lock} />);
  });
  expect(view.root.findAllByType(RecoveryCodeSettings)).toHaveLength(1);
  expect(service.getRecoveryCodeStatus).toHaveBeenCalledTimes(1);

  await click("Enable recovery");
  await act(async () => {
    view.root
      .findByProps({ id: "recovery-password" })
      .props.onChange({ target: { value: "password-fixture" } });
  });
  await act(async () => {
    await view.root.findByType("form").props.onSubmit({ preventDefault() {} });
  });
  expect(view.root.findByProps({ id: "recovery-code" }).props.value).toBe(CODE);
  expect(lock.mock.calls.at(-1)).toEqual([true]);

  await act(async () => {
    view.root
      .findByProps({ id: "recovery-confirmation" })
      .props.onChange({ target: { value: CODE } });
  });
  await click("Done");
  expect(lock.mock.calls.at(-1)).toEqual([false]);
});
