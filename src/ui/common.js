"use strict";
const $ = (id) => document.getElementById(id);
// The app's end of the bridge: WebKit's message handler on macOS, WebView2's
// on Windows. Both take a JSON string; the app answers through `receive`.
const bridge = window.webkit?.messageHandlers?.parachute ?? window.chrome?.webview;
const post = (message) => bridge?.postMessage(JSON.stringify(message));
const onWindows = Boolean(bridge) && bridge === window.chrome?.webview;
// The shortcut that pauses listening, as each system writes it.
const pauseShortcut = onWindows ? "Ctrl+Shift+Space" : "⌃⇧Space";
// On Windows, words written for the Mac give way to their `data-windows` version.
if (onWindows) for (const el of document.querySelectorAll("[data-windows]")) el.innerHTML = el.dataset.windows;
const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)").matches;

// The web view's own menu offers Reload, which would wipe the page's state.
// Text fields and selected text keep theirs, for copy and paste.
document.addEventListener("contextmenu", (e) => {
  const editable = e.target.closest?.("input, textarea");
  if (!editable && !String(getSelection())) e.preventDefault();
});

// The thermal: a column of rising air. It glows sky blue while you talk and
// canopy yellow, the colour of the agent's cursor, while Parachute speaks or
// works. `target()` returns [energy, tone from 0 (sky) to 1 (canopy), busy].
const THERMAL_VERTEX = `attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }`;
const THERMAL_FRAGMENT = `precision mediump float;
uniform vec2 uRes;
uniform float uTime, uEnergy, uTone, uX;
float hash(vec2 p) { p = fract(p * vec2(123.34, 456.21)); p += dot(p, p + 45.32); return fract(p.x * p.y); }
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p), u = f * f * (3.0 - 2.0 * f);
  return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x), mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y);
}
float fbm(vec2 p) {
  float v = 0.0, a = 0.5;
  for (int i = 0; i < 5; i++) { v += a * noise(p); p = p * 2.03 + vec2(1.7, 9.2); a *= 0.5; }
  return v;
}
void main() {
  vec2 uv = gl_FragCoord.xy / uRes;
  float x = (uv.x - uX) * uRes.x / uRes.y;
  float y = uv.y;
  // Low frequency upward, high across: the noise stretches into rising wisps.
  vec2 q = vec2(x * 3.2, y * 0.7 - uTime);
  float bend = fbm(vec2(y * 1.4 - uTime * 0.6, 2.0)) - 0.5;
  float sway = bend * 0.55 * y;
  float width = mix(0.07, 0.5, pow(y, 1.1));
  float d = (x - sway) / width;
  float wisps = fbm(vec2(q.x - sway * 3.2, q.y) * vec2(1.0, 2.2) + fbm(q * 1.7) * 1.2);
  float column = exp(-d * d * 2.2) * (0.25 + 1.15 * smoothstep(0.4, 0.8, wisps));
  float halo = exp(-d * d * 0.25) * 0.16;
  float fade = smoothstep(1.0, 0.25, y) * smoothstep(-0.1, 0.2, y);
  float a = clamp((column + halo) * fade * uEnergy, 0.0, 1.0);
  vec3 cool = vec3(0.43, 0.78, 1.0), warm = vec3(1.0, 0.76, 0.24);
  vec3 c = mix(cool, warm, uTone);
  c = mix(c, vec3(1.0, 0.98, 0.92), smoothstep(0.45, 1.0, a) * 0.7);
  gl_FragColor = vec4(c * a, a * 0.55);
}`;

function thermal(canvas, { x = 0.5, target, onFrame }) {
  const gl = canvas.getContext("webgl", { premultipliedAlpha: true, alpha: true, antialias: false });
  if (!gl) return false;
  const shader = (type, src) => {
    const s = gl.createShader(type);
    gl.shaderSource(s, src);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) console.warn(gl.getShaderInfoLog(s));
    return s;
  };
  const program = gl.createProgram();
  gl.attachShader(program, shader(gl.VERTEX_SHADER, THERMAL_VERTEX));
  gl.attachShader(program, shader(gl.FRAGMENT_SHADER, THERMAL_FRAGMENT));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return false;
  gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  const at = gl.getAttribLocation(program, "p");
  gl.enableVertexAttribArray(at);
  gl.vertexAttribPointer(at, 2, gl.FLOAT, false, 0, 0);
  const [uRes, uTime, uEnergy, uTone, uX] = ["uRes", "uTime", "uEnergy", "uTone", "uX"].map((n) => gl.getUniformLocation(program, n));
  gl.uniform1f(uX, x);

  let energy = 0, tone = 0.5, rise = 0.5, last = performance.now();
  const born = last;

  function draw(now) {
    const dt = Math.min(0.05, (now - last) / 1000);
    last = now;
    const [e, t, busy] = target();
    const entrance = reducedMotion ? 1 : Math.min(1, (now - born) / 1400);
    energy += (e * entrance * entrance - energy) * (reducedMotion ? 1 : Math.min(1, dt * (e > energy ? 9 : 2.5)));
    tone += (t - tone) * (reducedMotion ? 1 : Math.min(1, dt * 2.2));
    if (!reducedMotion) rise += dt * (0.09 + (busy ? 0.12 : 0) + energy * 0.08);
    const scale = devicePixelRatio || 1;
    const w = Math.round(canvas.clientWidth * scale), h = Math.round(canvas.clientHeight * scale);
    if (w === 0 || h === 0) return;
    if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; gl.viewport(0, 0, w, h); }
    gl.uniform2f(uRes, w, h);
    gl.uniform1f(uTime, rise);
    gl.uniform1f(uEnergy, energy);
    gl.uniform1f(uTone, tone);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  // With reduced motion the column holds still and is redrawn only when
  // asked, through the returned function.
  if (reducedMotion) {
    const still = () => draw(performance.now());
    still();
    return still;
  }
  const loop = (now) => { draw(now); onFrame?.(now); requestAnimationFrame(loop); };
  requestAnimationFrame(loop);
  return () => {};
}
