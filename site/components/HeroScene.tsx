"use client";

import { useEffect, useRef, useState } from "react";
import { Mark, Pointer } from "./Mark";

/* The hero: you ask, Parachute answers from the notch, its cursor draws on the
   window, then you take the mouse. With reduced motion, or before the script
   runs, it shows the finished scene. */

const USER_LINE = "Where do I export this as a PDF?";
const AGENT_LINE = "Top right, next to Share. I’ll circle it for you.";
const LOOP = 12.6;

const THERMAL_VERTEX = `attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }`;
const THERMAL_FRAGMENT = `precision mediump float;
uniform vec2 uRes;
uniform float uTime, uEnergy, uTone;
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
  float x = (uv.x - 0.5) * uRes.x / uRes.y;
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
  vec3 c = mix(vec3(0.43, 0.78, 1.0), vec3(1.0, 0.76, 0.24), uTone);
  c = mix(c, vec3(1.0, 0.98, 0.92), smoothstep(0.45, 1.0, a) * 0.7);
  gl_FragColor = vec4(c * a, a * 0.55);
}`;

type Draw = (time: number, energy: number, tone: number) => void;

function createThermal(canvas: HTMLCanvasElement): Draw | null {
  const gl = canvas.getContext("webgl", { premultipliedAlpha: true, alpha: true, antialias: false });
  if (!gl) return null;
  const shader = (type: number, source: string) => {
    const s = gl.createShader(type)!;
    gl.shaderSource(s, source);
    gl.compileShader(s);
    return s;
  };
  const program = gl.createProgram()!;
  gl.attachShader(program, shader(gl.VERTEX_SHADER, THERMAL_VERTEX));
  gl.attachShader(program, shader(gl.FRAGMENT_SHADER, THERMAL_FRAGMENT));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
  gl.useProgram(program);
  gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  const at = gl.getAttribLocation(program, "p");
  gl.enableVertexAttribArray(at);
  gl.vertexAttribPointer(at, 2, gl.FLOAT, false, 0, 0);
  const [uRes, uTime, uEnergy, uTone] = ["uRes", "uTime", "uEnergy", "uTone"].map((n) => gl.getUniformLocation(program, n));
  return (time, energy, tone) => {
    // Half resolution is plenty for soft air, and much cheaper.
    const scale = Math.min(devicePixelRatio || 1, 2) * 0.5;
    const w = Math.round(canvas.clientWidth * scale), h = Math.round(canvas.clientHeight * scale);
    if (w === 0 || h === 0) return;
    if (canvas.width !== w || canvas.height !== h) { canvas.width = w; canvas.height = h; gl.viewport(0, 0, w, h); }
    gl.uniform2f(uRes, w, h);
    gl.uniform1f(uTime, time);
    gl.uniform1f(uEnergy, energy);
    gl.uniform1f(uTone, tone);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  };
}

const clamp01 = (v: number) => Math.min(1, Math.max(0, v));
const ease = (v: number) => (v < 0.5 ? 2 * v * v : 1 - (-2 * v + 2) ** 2 / 2);
const span = (t: number, start: number, end: number) => clamp01((t - start) / (end - start));
type P = { x: number; y: number };
const lerp = (a: P, b: P, k: number): P => ({ x: a.x + (b.x - a.x) * k, y: a.y + (b.y - a.y) * k });

export function HeroScene() {
  const root = useRef<HTMLElement>(null);
  const [paused, setPaused] = useState(false);
  const [reduced, setReduced] = useState(false);
  const pausedRef = useRef(paused);
  pausedRef.current = paused;
  const update = useRef<() => void>(() => {});

  useEffect(() => {
    const el = root.current!;
    const q = <T extends Element>(s: string) => el.querySelector(s) as T;
    const island = q<HTMLElement>(".island");
    const peekText = q<HTMLElement>(".peek-text");
    const meterBars = [...el.querySelectorAll<HTMLElement>(".meter i")];
    const exportButton = q<HTMLElement>(".tool.export");
    const strokes = q<SVGGElement>(".strokes");
    const agent = q<SVGGElement>(".cursor.agent");
    const user = q<SVGGElement>(".cursor.user");
    const motion = matchMedia("(prefers-reduced-motion: reduce)");

    const stroke = (name: string) => {
      const path = q<SVGPathElement>(`[data-stroke="${name}"]`);
      const length = path.getTotalLength();
      const dx = Number(path.dataset.dx || 0), dy = Number(path.dataset.dy || 0);
      return {
        path,
        at: (k: number): P => { const p = path.getPointAtLength(length * k); return { x: p.x + dx, y: p.y + dy }; },
        show: (k: number) => { path.style.strokeDasharray = `${length} ${length}`; path.style.strokeDashoffset = String(length * (1 - k)); },
      };
    };
    const circle = stroke("circle"), word = stroke("word"), arrow = stroke("arrow"), head = stroke("head");
    const agentEnter = { x: -150, y: 120 }, agentLeave = { x: 30, y: 120 };
    const userStart = { x: -60, y: 230 }, userEnd = { x: 30, y: 15 };

    const draw = createThermal(q<HTMLCanvasElement>(".thermal"));
    if (draw) el.classList.add("has-gl");

    let energy = 0.2, tone = 1, rise = 0;
    let shownLine: string | undefined, shownTone: string | null | undefined, shownMode: string | undefined;
    const words = (line: string, k: number) => {
      const all = line.split(" ");
      return all.slice(0, Math.max(1, Math.ceil(all.length * k))).join(" ");
    };
    const place = (g: SVGGElement, p: P, opacity: number) => {
      g.setAttribute("transform", `translate(${p.x.toFixed(2)} ${p.y.toFixed(2)})`);
      g.style.opacity = String(opacity);
    };

    function scene(t: number, now: number) {
      const userTalking = t >= 0.6 && t < 3.0;
      const agentTalking = t >= 3.2 && t < 5.8;
      const agentWorking = t >= 3.2 && t < 9.0;
      let mode = "compact", speaker: string | null = null, line = "";
      if (userTalking) { mode = "peek"; speaker = "sky"; line = words(USER_LINE, span(t, 0.6, 2.7)); }
      else if (t >= 3.0 && t < 3.2) { mode = "peek"; speaker = "sky"; line = USER_LINE; }
      else if (agentWorking) { mode = "peek"; speaker = "canopy"; line = words(AGENT_LINE, span(t, 3.2, 5.6)); }
      if (mode !== shownMode) { island.dataset.mode = mode; shownMode = mode; }
      if (speaker !== shownTone) {
        island.classList.toggle("tone-sky", speaker === "sky");
        island.classList.toggle("tone-canopy", speaker === "canopy");
        shownTone = speaker;
      }
      if (line && line !== shownLine) { peekText.textContent = line; shownLine = line; }

      const talking = userTalking || agentTalking;
      meterBars.forEach((bar, i) => {
        const wave = talking ? Math.abs(Math.sin(now * 0.011 + i * 1.7) * Math.sin(now * 0.0047 + i * 0.9)) : 0;
        bar.style.setProperty("--h", `${(3 + wave * 11).toFixed(1)}px`);
      });

      circle.show(ease(span(t, 4.3, 5.5)));
      word.show(span(t, 5.9, 7.7));
      arrow.show(ease(span(t, 7.9, 8.3)));
      head.show(span(t, 8.3, 8.5));
      let p = agentEnter, opacity = 0;
      if (t >= 3.6 && t < 4.3) { p = lerp(agentEnter, circle.at(0), ease(span(t, 3.6, 4.3))); opacity = span(t, 3.6, 3.9); }
      else if (t >= 4.3 && t < 5.5) { p = circle.at(ease(span(t, 4.3, 5.5))); opacity = 1; }
      else if (t >= 5.5 && t < 5.9) { p = lerp(circle.at(1), word.at(0), ease(span(t, 5.5, 5.9))); opacity = 1; }
      else if (t >= 5.9 && t < 7.7) { p = word.at(span(t, 5.9, 7.7)); opacity = 1; }
      else if (t >= 7.7 && t < 7.9) { p = lerp(word.at(1), arrow.at(0), ease(span(t, 7.7, 7.9))); opacity = 1; }
      else if (t >= 7.9 && t < 8.3) { p = arrow.at(ease(span(t, 7.9, 8.3))); opacity = 1; }
      else if (t >= 8.3 && t < 8.5) { p = head.at(span(t, 8.3, 8.5)); opacity = 1; }
      else if (t >= 8.5 && t < 9.0) { p = lerp(head.at(1), agentLeave, ease(span(t, 8.5, 9.0))); opacity = 1 - span(t, 8.6, 9.0); }
      place(agent, p, opacity);

      const userOpacity = span(t, 9.2, 9.4) * (1 - span(t, 10.9, 11.5));
      place(user, lerp(userStart, userEnd, ease(span(t, 9.2, 10.2))), userOpacity);
      exportButton.classList.toggle("pressed", t >= 10.3 && t < 10.55);
      strokes.style.opacity = String(1 - span(t, 10.9, 11.7));

      const target = talking ? 0.85 : agentWorking ? 0.55 : 0.18;
      const targetTone = userTalking ? 0 : agentWorking ? 1 : tone;
      energy += (target - energy) * 0.04;
      tone += (targetTone - tone) * 0.035;
      rise += 0.0016 + (agentWorking ? 0.0018 : 0) + energy * 0.0012;
      draw?.(rise, energy * 0.55, tone);
    }

    function still() {
      shownLine = shownTone = shownMode = undefined;
      island.dataset.mode = "peek";
      island.classList.remove("tone-sky");
      island.classList.add("tone-canopy");
      peekText.textContent = AGENT_LINE;
      [circle, word, arrow, head].forEach((s) => { s.path.style.strokeDasharray = ""; s.path.style.strokeDashoffset = ""; });
      strokes.style.opacity = "";
      exportButton.classList.remove("pressed");
      agent.setAttribute("transform", "translate(9 51)");
      agent.style.opacity = "";
      user.style.opacity = "";
      ["6px", "11px", "8px", "13px", "5px"].forEach((h, i) => meterBars[i].style.setProperty("--h", h));
      draw?.(0.8, 0.45, 1);
    }

    let playing = false, visible = true, frame = 0, clock = 0, last = 0;
    const loop = (now: number) => {
      clock += Math.min(0.05, (now - last) / 1000);
      last = now;
      scene(clock % LOOP, now);
      frame = requestAnimationFrame(loop);
    };
    update.current = () => {
      const shouldPlay = !motion.matches && !pausedRef.current && visible && !document.hidden;
      setReduced(motion.matches);
      if (shouldPlay && !playing) { last = performance.now(); frame = requestAnimationFrame(loop); }
      if (!shouldPlay && playing) cancelAnimationFrame(frame);
      if (motion.matches) still();
      playing = shouldPlay;
    };
    const onChange = () => update.current();
    motion.addEventListener("change", onChange);
    document.addEventListener("visibilitychange", onChange);
    const observer = new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; update.current(); });
    observer.observe(el);
    still();
    update.current();
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      motion.removeEventListener("change", onChange);
      document.removeEventListener("visibilitychange", onChange);
    };
  }, []);

  useEffect(() => update.current(), [paused]);

  return (
    <figure className="hero-media" ref={root}>
      <div className="screen" aria-hidden="true">
        <canvas className="thermal" />
        <div className="thermal-still" />
        <div className="menubar">
          <span className="menubar-app"><Mark className="menubar-mark" /> Parachute</span>
          <div className="island tone-canopy" data-mode="peek">
            <i className="shoulder left" /><i className="shoulder right" />
            <div className="island-bar">
              <Mark className="island-mark" />
              <span className="meter">
                {["6px", "11px", "8px", "13px", "5px"].map((h, i) => <i key={i} style={{ "--h": h } as React.CSSProperties} />)}
              </span>
            </div>
            <div className="peek">
              <div className="peek-inner">
                <span className="dot" />
                <p className="peek-text">{AGENT_LINE}</p>
              </div>
            </div>
          </div>
          <span className="menubar-clock">9:41</span>
        </div>
        <div className="window">
          <div className="titlebar">
            <span className="lights"><i /><i /><i /></span>
            <span className="title">Trip plan</span>
            <span className="tools">
              <span className="tool">Share</span>
              <span className="tool export">Export
                <svg className="ink" viewBox="0 0 72 28" overflow="visible">
                  <g className="strokes">
                    <path className="stroke" data-stroke="circle" d="M64 -3C44 -9 10 -8 -3 4C-13 14 -2 32 30 35C60 37 82 30 80 13C79 3 66 -3 46 -3" />
                    <path className="stroke" data-stroke="word" data-dx="-120" data-dy="40" transform="translate(-120 40)" d="M2 58C10 54 18 40 22 24C25 12 22 4 18 8C13 13 13 40 14 60C16 50 22 40 29 40C36 40 35 52 36 58C38 62 44 60 48 54C54 48 56 40 51 39C45 38 42 48 45 56C48 62 56 60 60 54C62 50 63 44 64 42C66 44 70 45 73 43C72 50 72 56 74 59C77 62 82 58 86 53C91 47 93 40 88 39C82 38 79 48 82 56C85 62 95 61 104 52" />
                    <path className="stroke" data-stroke="arrow" d="M-10 92C-4 78 -2 60 2 42" />
                    <path className="stroke" data-stroke="head" d="M-5 50L2.5 40.5L9 51" />
                  </g>
                  <g className="cursor user" transform="translate(-60 230)"><Pointer /></g>
                  <g className="cursor agent" transform="translate(9 51)"><Pointer /></g>
                </svg>
              </span>
            </span>
          </div>
          <div className="doc">
            <span className="doc-title">Lisbon</span>
            {["92%", "84%", "61%", null, "88%", "72%", "79%", "40%"].map((w, i) =>
              w ? <span key={i} className="line" style={{ "--w": w } as React.CSSProperties} /> : <span key={i} className="gap" />,
            )}
          </div>
        </div>
      </div>
      <figcaption>
        <span>
          You ask where to export a document. Parachute answers from the notch, and its yellow cursor circles the
          button and writes “here” beside it. Then you click.
        </span>
        {!reduced && (
          <button className="motion-toggle" type="button" onClick={() => setPaused((p) => !p)}>
            {paused ? "Play" : "Pause"}
          </button>
        )}
      </figcaption>
    </figure>
  );
}
