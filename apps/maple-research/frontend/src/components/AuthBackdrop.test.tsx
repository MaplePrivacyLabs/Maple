import { afterEach, expect, mock, spyOn, test } from "bun:test";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import * as platform from "@/utils/platform";
import { AuthBackdrop } from "./AuthBackdrop";

let renderer: ReactTestRenderer | undefined;
let tauri: { mockRestore(): void };

function renderBackdrop(native: boolean, getContext: () => unknown) {
  tauri = spyOn(platform, "isTauri").mockReturnValue(native);
  const canvas = { getContext, style: {}, width: 300, height: 150 };
  act(() => {
    renderer = create(<AuthBackdrop />, {
      createNodeMock: (element) => (element.type === "canvas" ? canvas : null)
    });
  });
  return canvas;
}

afterEach(() => {
  act(() => renderer?.unmount());
  renderer = undefined;
  tauri.mockRestore();
});

test("Tauri keeps the CSS backdrop without creating a canvas", () => {
  const getContext = mock(() => null);
  renderBackdrop(true, getContext);
  expect(renderer?.root.findAllByType("canvas")).toHaveLength(0);
  expect(getContext).not.toHaveBeenCalled();
});

test("web accepts a refused low-power context without retrying on a slower renderer", () => {
  const getContext = mock(() => null);
  renderBackdrop(false, getContext);
  expect(getContext).toHaveBeenCalledTimes(1);
  expect(getContext).toHaveBeenCalledWith(
    "webgl",
    expect.objectContaining({ failIfMajorPerformanceCaveat: true, powerPreference: "low-power" })
  );
});

test("a failed program link releases the partially initialized backdrop", () => {
  const gl = {
    createShader: () => ({}),
    shaderSource: mock(),
    compileShader: mock(),
    getShaderParameter: () => true,
    createProgram: () => ({}),
    createBuffer: () => ({}),
    attachShader: mock(),
    linkProgram: mock(),
    getProgramParameter: () => false,
    useProgram: mock(),
    deleteShader: mock(),
    deleteProgram: mock(),
    deleteBuffer: mock()
  };
  const canvas = renderBackdrop(false, () => gl);
  expect(gl.deleteShader).toHaveBeenCalledTimes(2);
  expect(gl.deleteProgram).toHaveBeenCalledTimes(1);
  expect(gl.deleteBuffer).toHaveBeenCalledTimes(1);
  expect([canvas.width, canvas.height]).toEqual([0, 0]);
});
