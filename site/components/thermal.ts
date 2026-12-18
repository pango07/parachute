/* The thermal from the app (src/ui/common.js): a column of rising air. It
   glows sky blue while you talk and canopy yellow, the colour of the agent's
   cursor, while Parachute speaks or works. The shader and its easing are the
   app's; only the clock is the page's, so it pauses with the animation. */

const VERTEX = `attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }`;
const FRAGMENT = `precision mediump float;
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

/** Energy, tone from 0 (sky) to 1 (canopy), and whether Parachute is working. */
export type ThermalTarget = [energy: number, tone: number, busy: boolean];

/** The app's notch states, as targets. A voice's loudness adds to the energy. */
export const THERMAL = {
  listening: (): ThermalTarget => [0.55, 0.5, false],
  hearing: (level: number): ThermalTarget => [0.8 + Math.min(1.2, level), 0, false],
  working: (): ThermalTarget => [0.85, 0.85, true],
  speaking: (level: number): ThermalTarget => [0.8 + Math.min(1.2, level), 1, false],
};

export type Thermal = {
  frame: (now: number, target: ThermalTarget) => void;
  /** Draws `target` settled, for reduced motion. */
  still: (target: ThermalTarget) => void;
};

/** A thermal on `canvas`, or null where WebGL is unavailable. */
export function createThermal(canvas: HTMLCanvasElement, x = 0.5): Thermal | null {
  const gl = canvas.getContext("webgl", { premultipliedAlpha: true, alpha: true, antialias: false });
  if (!gl) return null;
  const shader = (type: number, source: string) => {
    const s = gl.createShader(type)!;
    gl.shaderSource(s, source);
    gl.compileShader(s);
    return s;
  };
  const program = gl.createProgram()!;
  gl.attachShader(program, shader(gl.VERTEX_SHADER, VERTEX));
  gl.attachShader(program, shader(gl.FRAGMENT_SHADER, FRAGMENT));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
  gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  const at = gl.getAttribLocation(program, "p");
  gl.enableVertexAttribArray(at);
  gl.vertexAttribPointer(at, 2, gl.FLOAT, false, 0, 0);
  const [uRes, uTime, uEnergy, uTone, uX] = ["uRes", "uTime", "uEnergy", "uTone", "uX"].map((n) => gl.getUniformLocation(program, n));
  gl.uniform1f(uX, x);

  let energy = 0, tone = 0.5, rise = 0.5, last = 0, born = 0;
  const draw = () => {
    // The page's canvases are far larger than the notch's, so they render at
    // CSS pixels; soft air loses nothing.
    const scale = Math.min(devicePixelRatio || 1, 1);
    const w = Math.round(canvas.clientWidth * scale), h = Math.round(canvas.clientHeight * scale);
    if (w === 0 || h === 0) return;
    if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; gl.viewport(0, 0, w, h); }
    gl.uniform2f(uRes, w, h);
    gl.uniform1f(uTime, rise);
    gl.uniform1f(uEnergy, energy);
    gl.uniform1f(uTone, tone);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  };

  return {
    frame(now, [e, t, busy]) {
      if (!born) born = now;
      const dt = last ? Math.min(0.05, Math.max(0, now - last) / 1000) : 0;
      last = now;
      const entrance = Math.min(1, (now - born) / 1400);
      energy += (e * entrance * entrance - energy) * Math.min(1, dt * (e > energy ? 9 : 2.5));
      tone += (t - tone) * Math.min(1, dt * 2.2);
      rise += dt * (0.09 + (busy ? 0.12 : 0) + energy * 0.08);
      draw();
    },
    still([e, t]) {
      last = 0;
      energy = e;
      tone = t;
      draw();
    },
  };
}
