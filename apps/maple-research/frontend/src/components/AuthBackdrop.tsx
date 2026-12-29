import { useEffect, useRef } from "react";
import { isTauri } from "@/utils/platform";

// Background for the signed-out screens: a grid of square dots under a soft, slowly drifting
// shell of coral light. Use the CSS gradient in native WebViews and whenever the browser
// can't run the shader or loses its context.

const VERTEX = `
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
`;

const FRAGMENT = `
precision highp float;
uniform vec2 u_res;      // CSS pixels
uniform float u_dpr;
uniform float u_time;
uniform float u_dark;    // 0 light, 1 dark
uniform vec3 u_pointer;  // xy in CSS pixels, z = presence

const float CELL = 9.0;

float hash(vec2 p) {
  p = fract(p * vec2(123.34, 456.21));
  p += dot(p, p + 45.32);
  return fract(p.x * p.y);
}
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  vec2 u = f * f * (3.0 - 2.0 * f);
  return mix(mix(hash(i), hash(i + vec2(1, 0)), u.x),
             mix(hash(i + vec2(0, 1)), hash(i + vec2(1, 1)), u.x), u.y);
}
float fbm(vec2 p) {
  float v = 0.0, a = 0.5;
  for (int i = 0; i < 4; i++) { v += a * noise(p); p = p * 2.03 + 17.1; a *= 0.5; }
  return v;
}

// On a tall phone the shell follows the height, so it shows above and below the card.
float fieldUnit() { return max(min(u_res.x, u_res.y), 0.75 * u_res.y); }

// Orange-led iridescence: rose, coral, amber, pale gold, and a thin lilac glint.
vec3 holo(float t) {
  t = fract(t) * 6.0;
  vec3 rose   = vec3(1.00, 0.42, 0.47);
  vec3 coral  = vec3(1.00, 0.59, 0.44);
  vec3 orange = vec3(1.00, 0.47, 0.24);
  vec3 amber  = vec3(1.00, 0.70, 0.40);
  vec3 pale   = vec3(1.00, 0.88, 0.78);
  vec3 lilac  = vec3(0.90, 0.68, 0.90);
  if (t < 1.0) return mix(rose, coral, t);
  if (t < 2.0) return mix(coral, orange, t - 1.0);
  if (t < 3.0) return mix(orange, coral, t - 2.0);
  if (t < 4.0) return mix(coral, amber, t - 3.0);
  if (t < 5.0) return mix(amber, pale, t - 4.0);
  return mix(pale, mix(lilac, rose, smoothstep(0.5, 1.0, t - 5.0)), smoothstep(0.0, 0.5, t - 5.0));
}

// x: light carried by the shell, y: colour phase, z: how far inside the shell (1 = centre)
vec3 field(vec2 px) {
  float unit = fieldUnit();
  vec2 q = (px - 0.5 * u_res) / unit;
  float t = u_time;

  float n = fbm(q * 1.7 + vec2(0.0, t * 0.035));
  float n2 = fbm(q * 3.4 + vec2(t * 0.02, -t * 0.015) + n * 1.5);

  float r = length(q * vec2(1.0, 1.12)) + (n - 0.5) * 0.34;
  float R = 0.43;
  float d = r - R;

  float rim = exp(-d * d / 0.007);
  float halo = exp(-abs(d) * 5.5);
  float bands = 0.5 + 0.5 * sin(d * 46.0 + n2 * 7.0 - t * 0.3);
  bands = pow(bands, 2.0) * exp(-abs(d) * 3.2);

  // A slow diagonal sheen, like light sliding over brushed metal.
  float s = dot(q, normalize(vec2(1.0, 0.55)));
  float sheen = pow(0.5 + 0.5 * sin(s * 3.2 + n * 3.0 + t * 0.11), 10.0);

  float pd = length(px - u_pointer.xy);
  float touch = u_pointer.z * exp(-pd * pd / 16000.0);
  float ripple = u_pointer.z * exp(-pd / 220.0) * (0.5 + 0.5 * sin(pd * 0.09 - t * 2.2));

  float light = rim * 0.24 + halo * 0.12 + bands * 0.1 + sheen * 0.12 * (0.35 + halo)
              + (n2 - 0.45) * 0.18 + touch * 0.3 + ripple * 0.07;
  float phase = 0.15 + d * 0.3 + n * 0.22 + q.x * 0.04 + touch * 0.05;
  float inside = 1.0 - smoothstep(-0.35, 0.05, d);
  return vec3(max(light, 0.0), phase, inside);
}

void main() {
  vec2 px = gl_FragCoord.xy / u_dpr;
  float unit = fieldUnit();
  vec2 q = (px - 0.5 * u_res) / unit;

  // Smooth layer
  vec3 f = field(px);
  vec3 tint = holo(f.y);

  // Dot layer: every dot takes one value from the centre of its cell.
  vec2 cell = floor(px / CELL);
  vec2 local = fract(px / CELL) - 0.5;
  vec3 g = field((cell + 0.5) * CELL);
  float seed = hash(cell);
  float twinkle = 0.5 + 0.5 * sin(u_time * (0.35 + seed * 1.3) + seed * 40.0);
  float patch = fbm(cell * 0.045 + vec2(u_time * 0.02, 0.0));
  float level = clamp(0.05 + g.x * 0.85 + (patch - 0.5) * 0.22, 0.0, 1.0);
  level *= mix(0.78, 1.0, twinkle);
  // The sealed interior idles: dimmer, with a slow breath.
  level *= 1.0 - g.z * (0.45 - 0.12 * sin(u_time * 0.5 + seed * 6.28));
  float half_ = 0.10 + 0.13 * level;
  float edge = max(abs(local.x), abs(local.y));
  float aa = 0.75 / (CELL * u_dpr);
  float dotMask = 1.0 - smoothstep(half_ - aa, half_ + aa, edge);
  vec3 dotTint = holo(g.y + seed * 0.06);

  float vignette = 1.0 - smoothstep(0.25, 1.15, length(q));
  vec3 col;
  if (u_dark > 0.5) {
    vec3 base = mix(vec3(0.030, 0.022, 0.020), vec3(0.070, 0.042, 0.034), vignette);
    col = base + tint * f.x * 0.22;
    col += dotTint * dotMask * level * 0.72;
  } else {
    vec3 base = mix(vec3(0.905, 0.870, 0.850), vec3(0.960, 0.940, 0.925), vignette);
    col = mix(base, mix(tint, vec3(1.0), 0.35), clamp(f.x * 0.45, 0.0, 0.8));
    vec3 ink = mix(vec3(0.62, 0.32, 0.22), tint * vec3(0.92, 0.62, 0.55), 0.55);
    col = mix(col, ink, dotMask * level * 0.65);
  }
  gl_FragColor = vec4(col, 1.0);
}
`;

// The field drifts slowly, so 30 frames a second looks the same as 60 for half the GPU work.
const FRAME_INTERVAL_MS = 1000 / 30;

function compile(gl: WebGLRenderingContext, type: number, source: string) {
  const shader = gl.createShader(type);
  if (!shader) return null;
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (gl.getShaderParameter(shader, gl.COMPILE_STATUS)) return shader;
  gl.deleteShader(shader);
  return null;
}

export function AuthBackdrop() {
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const gl = canvas.getContext("webgl", {
      antialias: false,
      alpha: false,
      failIfMajorPerformanceCaveat: true,
      powerPreference: "low-power"
    });
    if (!gl) return;
    const vertex = compile(gl, gl.VERTEX_SHADER, VERTEX);
    const fragment = compile(gl, gl.FRAGMENT_SHADER, FRAGMENT);
    const program = gl.createProgram();
    const buffer = gl.createBuffer();
    const dispose = () => {
      canvas.style.visibility = "hidden";
      gl.useProgram(null);
      gl.deleteBuffer(buffer);
      gl.deleteProgram(program);
      gl.deleteShader(vertex);
      gl.deleteShader(fragment);
      canvas.width = 0;
      canvas.height = 0;
    };
    if (!vertex || !fragment || !program || !buffer) return dispose();
    gl.attachShader(program, vertex);
    gl.attachShader(program, fragment);
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return dispose();
    gl.useProgram(program);

    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const position = gl.getAttribLocation(program, "a_pos");
    gl.enableVertexAttribArray(position);
    gl.vertexAttribPointer(position, 2, gl.FLOAT, false, 0, 0);

    const uRes = gl.getUniformLocation(program, "u_res");
    const uDpr = gl.getUniformLocation(program, "u_dpr");
    const uTime = gl.getUniformLocation(program, "u_time");
    const uDark = gl.getUniformLocation(program, "u_dark");
    const uPointer = gl.getUniformLocation(program, "u_pointer");

    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
    // Phones report 3x screens; the dots stay crisp well below that.
    const maxDpr = window.matchMedia("(pointer: coarse)").matches ? 1.5 : 2;
    const pointer = { x: 0, y: 0, target: 0, presence: 0 };
    let width = 0;
    let height = 0;
    let dpr = 1;
    let raf = 0;
    let last = 0;
    let lost = false;
    let shown = false;

    const resize = () => {
      dpr = Math.min(window.devicePixelRatio || 1, maxDpr);
      width = canvas.clientWidth;
      height = canvas.clientHeight;
      const pixelWidth = Math.round(width * dpr);
      const pixelHeight = Math.round(height * dpr);
      // Assigning a size clears the drawing buffer, even to the same value.
      if (canvas.width === pixelWidth && canvas.height === pixelHeight) return;
      canvas.width = pixelWidth;
      canvas.height = pixelHeight;
      gl.viewport(0, 0, pixelWidth, pixelHeight);
    };

    const draw = (now: number) => {
      const dt = Math.min(Math.max(now - last, 0) / 1000, 0.1);
      last = now;
      const still = reducedMotion.matches;
      pointer.presence += (pointer.target - pointer.presence) * Math.min(1, dt * 5);

      gl.uniform2f(uRes, width, height);
      gl.uniform1f(uDpr, dpr);
      // The page clock, so the field carries on across the entry, login and signup screens.
      gl.uniform1f(uTime, still ? 20 : now / 1000);
      gl.uniform1f(uDark, document.documentElement.classList.contains("dark") ? 1 : 0);
      gl.uniform3f(uPointer, pointer.x, height - pointer.y, still ? 0 : pointer.presence);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      // The canvas is opaque, so it stays hidden over the CSS gradient until it has a frame.
      if (!shown) {
        shown = true;
        canvas.style.visibility = "visible";
      }
    };

    const loop = (now: number) => {
      if (lost || document.hidden || reducedMotion.matches) return;
      if (now - last >= FRAME_INTERVAL_MS - 1) draw(now);
      raf = requestAnimationFrame(loop);
    };
    // Draws now, in the caller's frame, so a resize or theme change never shows a cleared
    // buffer. With reduced motion this is the only frame.
    const restart = () => {
      cancelAnimationFrame(raf);
      if (lost || document.hidden) return;
      resize();
      draw(performance.now());
      if (!reducedMotion.matches) raf = requestAnimationFrame(loop);
    };

    const onMove = (event: PointerEvent) => {
      const rect = canvas.getBoundingClientRect();
      pointer.x = event.clientX - rect.left;
      pointer.y = event.clientY - rect.top;
      pointer.target = event.pointerType === "mouse" ? 1 : 0;
    };
    const onLeave = () => {
      pointer.target = 0;
    };
    const onContextLost = () => {
      lost = true;
      cancelAnimationFrame(raf);
      // Reveal the CSS gradient behind the canvas.
      canvas.style.visibility = "hidden";
    };

    const resizeObserver = new ResizeObserver(restart);
    resizeObserver.observe(canvas);
    // The theme is a class on <html>.
    const themeObserver = new MutationObserver(restart);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class"]
    });
    canvas.addEventListener("webglcontextlost", onContextLost);
    window.addEventListener("pointermove", onMove);
    document.documentElement.addEventListener("pointerleave", onLeave);
    document.addEventListener("visibilitychange", restart);
    reducedMotion.addEventListener("change", restart);
    restart();

    return () => {
      cancelAnimationFrame(raf);
      resizeObserver.disconnect();
      themeObserver.disconnect();
      canvas.removeEventListener("webglcontextlost", onContextLost);
      window.removeEventListener("pointermove", onMove);
      document.documentElement.removeEventListener("pointerleave", onLeave);
      document.removeEventListener("visibilitychange", restart);
      reducedMotion.removeEventListener("change", restart);
      dispose();
    };
  }, []);

  return (
    <div
      aria-hidden="true"
      className="pointer-events-none absolute inset-0 bg-[radial-gradient(ellipse_at_center,#f5f0ec,#e7ded9)] dark:bg-[radial-gradient(ellipse_at_center,#1a0f0c,#080605)]"
    >
      {!isTauri() && <canvas ref={canvasRef} className="invisible block h-full w-full" />}
    </div>
  );
}
