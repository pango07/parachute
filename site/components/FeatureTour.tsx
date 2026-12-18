"use client";

import { Fragment, useEffect, useRef, useState } from "react";
import { Pointer } from "./Mark";
import { ShareButton } from "./ShareButton";
import { type P, ease, lerp, span, useTimeline, words } from "./motion";
import { THERMAL, createThermal } from "./thermal";

/* The hero: apps float around Parachute's mark, and one at a time it is asked
   to do something in each, comes forward, and Parachute's cursor does it.
   Everything is laid out on a 1000 × 560 stage that is scaled to fit. */

const STAGE = { w: 1000, h: 560 };
const FOCUS = { x: 500, y: 285 };
const STEP = 4.6;
const DAY = 34;
/** On a phone the stage stays legible and its outer apps run off the edges. */
const MIN_SCALE = 0.52;

type Box = { x: number; y: number; w: number; h: number; r: number; ry: number };
const LAYOUT: Record<string, Box> = {
  slides: { x: 60, y: 100, w: 210, h: 132, r: 4, ry: 14 },
  calendar: { x: 300, y: 52, w: 196, h: 126, r: -6, ry: 8 },
  sheets: { x: 600, y: 44, w: 262, h: 160, r: -4, ry: -10 },
  notes: { x: 120, y: 300, w: 222, h: 150, r: 3, ry: 12 },
  photo: { x: 724, y: 246, w: 214, h: 156, r: 5, ry: -14 },
  mail: { x: 640, y: 392, w: 244, h: 142, r: -3, ry: -8 },
};

type Key = { at: number; target: string | ((w: HTMLElement) => P); press?: boolean };
type Step = {
  app: keyof typeof LAYOUT;
  feature: string;
  say: string;
  reply: string;
  keys: Key[];
  /** Draws the app `lt` seconds into its step: 0 is untouched, past the end is done. */
  act: (w: HTMLElement, lt: number) => void;
  /** Where the cursor is while it draws, overriding its keys. */
  follow?: (w: HTMLElement, lt: number) => P | null;
};

const $ = (w: Element, s: string) => w.querySelector(s) as HTMLElement;
const typed = (text: string, k: number) => text.slice(0, Math.round(text.length * k));
const center = (el: Element): P => {
  const r = el.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
};
/** A point in the slide's drawing, in viewport coordinates. */
const onSlide = (w: HTMLElement, x: number, y: number): P => {
  const r = $(w, "[data-t=ink]").getBoundingClientRect();
  return { x: r.left + (x / 160) * r.width, y: r.top + (y / 70) * r.height };
};
const RING = { cx: 65, cy: 50, rx: 21, ry: 25 };
const ringAt = (w: HTMLElement, k: number) =>
  onSlide(w, RING.cx + RING.rx * Math.cos(2 * Math.PI * k), RING.cy + RING.ry * Math.sin(2 * Math.PI * k));
const ARROW = { from: { x: 128, y: 10 }, to: { x: 92, y: 38 } };

const MAIL_BODY = "Thursday works for me. See you at 2.";

const STEPS: Step[] = [
  {
    app: "sheets",
    feature: "Spreadsheets",
    say: "Total up Q3 and chart it.",
    reply: "Q3 comes to $48,200. The chart’s next to it.",
    keys: [{ at: 1.3, target: "[data-t=total]", press: true }, { at: 2.8, target: "[data-t=chart]" }],
    act: (w, lt) => {
      const cell = $(w, "[data-t=total]");
      cell.textContent = lt < 1.45 ? "" : lt < 2.3 ? typed("=SUM(B2:B4)", span(lt, 1.45, 2.2)) : "48,200";
      cell.classList.toggle("editing", lt >= 1.3 && lt < 2.3);
      const k = ease(span(lt, 2.45, 3.2));
      w.querySelectorAll<HTMLElement>("[data-t=chart] i").forEach((bar) => (bar.style.transform = `scaleY(${k})`));
    },
  },
  {
    app: "notes",
    feature: "Notes",
    say: "Tick off what we’ve booked.",
    reply: "Flights, hotel and the car are checked.",
    keys: [0, 1, 2].map((i) => ({ at: 1.3 + i * 0.55, target: `[data-i="${i}"] .box`, press: true })),
    act: (w, lt) => w.querySelectorAll("[data-i]").forEach((row, i) => row.classList.toggle("done", lt >= 1.38 + i * 0.55)),
  },
  {
    app: "calendar",
    feature: "Calendar",
    say: "Move the review to Thursday.",
    reply: "Done. It’s Thursday at 2.",
    keys: [{ at: 1.3, target: "[data-t=event]", press: true }, { at: 2.6, target: "[data-t=event]", press: true }],
    act: (w, lt) => {
      const event = $(w, "[data-t=event]");
      event.style.transform = `translateX(${ease(span(lt, 1.45, 2.45)) * 2 * DAY}px)`;
      event.classList.toggle("lifted", lt >= 1.35 && lt < 2.6);
    },
  },
  {
    app: "photo",
    feature: "Photo editing",
    say: "Brighten this a little.",
    reply: "Exposure’s up a stop.",
    keys: [{ at: 1.3, target: "[data-t=knob]", press: true }, { at: 2.65, target: "[data-t=knob]" }],
    act: (w, lt) => {
      const k = ease(span(lt, 1.45, 2.5));
      const at = `${22 + 52 * k}%`;
      $(w, "[data-t=knob]").style.left = at;
      $(w, "[data-t=fill]").style.width = at;
      $(w, "[data-t=photo]").style.filter = `brightness(${0.62 + 0.55 * k})`;
    },
  },
  {
    app: "mail",
    feature: "Mail, with a countdown",
    say: "Tell Sam Thursday works.",
    reply: "Sent. Anything final waits three seconds first.",
    keys: [{ at: 1.1, target: "[data-t=body]", press: true }, { at: 2.6, target: "[data-t=send]", press: true }],
    act: (w, lt) => {
      $(w, "[data-t=text]").textContent = typed(MAIL_BODY, span(lt, 1.25, 2.3));
      const send = $(w, "[data-t=send]");
      const counting = lt >= 2.65 && lt < 3.7;
      send.classList.toggle("counting", counting);
      send.classList.toggle("sent", lt >= 3.7);
      send.style.setProperty("--k", String(span(lt, 2.65, 3.7)));
      send.textContent = lt < 2.65 ? "Send" : counting ? `Sending in ${3 - Math.min(2, Math.floor((lt - 2.65) / 0.35))}` : "Sent";
    },
  },
  {
    app: "slides",
    feature: "Drawing on your screen",
    say: "Where did signups drop?",
    reply: "Here, in March. I’ve circled it.",
    keys: [{ at: 1.2, target: (w) => ringAt(w, 0) }, { at: 3.1, target: "[data-t=low]" }],
    act: (w, lt) => {
      $(w, "[data-t=ring]").style.strokeDashoffset = String(1 - ease(span(lt, 1.25, 2.3)));
      $(w, "[data-t=arrow]").style.strokeDashoffset = String(1 - span(lt, 2.45, 2.85));
    },
    follow: (w, lt) => {
      if (lt >= 1.25 && lt < 2.3) return ringAt(w, ease(span(lt, 1.25, 2.3)));
      if (lt >= 2.45 && lt < 2.85) {
        const q = lerp(ARROW.from, ARROW.to, span(lt, 2.45, 2.85));
        return onSlide(w, q.x, q.y);
      }
      return null;
    },
  },
];
const LOOP = STEPS.length * STEP;
const KEYS = STEPS.flatMap((s, step) => s.keys.map((k) => ({ ...k, t: step * STEP + k.at, step })));
const total = `0:${Math.round(LOOP)}`;

function Win({ app, title, children }: { app: keyof typeof LAYOUT; title: string; children: React.ReactNode }) {
  const b = LAYOUT[app];
  return (
    <div className={`win win-${app}`} data-app={app} style={{ left: b.x, top: b.y, width: b.w, height: b.h }}>
      <div className="win-bar"><i /><i /><i /><span>{title}</span></div>
      <div className="win-body">{children}</div>
    </div>
  );
}

export function FeatureTour() {
  const root = useRef<HTMLElement>(null);
  const frame = useRef<HTMLDivElement>(null);
  const [paused, setPaused] = useState(false);

  useEffect(() => {
    const el = frame.current!;
    const fit = () => {
      const k = Math.max(el.clientWidth / STAGE.w, MIN_SCALE);
      el.style.setProperty("--k", String(k));
      el.style.setProperty("--dx", `${(el.clientWidth - STAGE.w * k) / 2}px`);
    };
    const observer = new ResizeObserver(fit);
    observer.observe(el);
    fit();
    return () => observer.disconnect();
  }, []);

  const reduced = useTimeline(root, (el) => {
    const stage = $(el, ".stage");
    const wins = STEPS.map((s) => $(el, `[data-app=${s.app}]`));
    const cursor = $(el, ".tour-cursor");
    const ripple = $(el, ".ripple");
    const say = $(el, ".say");
    const sayText = $(el, ".say-text");
    const feature = $(el, "[data-t=feature]");
    const orb = $(el, ".orb");
    const bars = [...el.querySelectorAll<HTMLElement>(".say .meter i")];
    const thermal = createThermal(el.querySelector<HTMLCanvasElement>(".thermal")!);
    if (thermal) el.classList.add("has-gl");

    const toStage = (p: P): P => {
      const r = stage.getBoundingClientRect();
      const k = r.width / STAGE.w || 1;
      return { x: (p.x - r.left) / k, y: (p.y - r.top) / k };
    };
    const pointOf = (key: (typeof KEYS)[number]) => {
      const w = wins[key.step];
      return toStage(typeof key.target === "string" ? center($(w, key.target)) : key.target(w));
    };
    const place = (w: HTMLElement, i: number, f: number, dim: number, now: number) => {
      const b = LAYOUT[STEPS[i].app];
      const dx = (FOCUS.x - (b.x + b.w / 2)) * 0.34 * f;
      const dy = (FOCUS.y - (b.y + b.h / 2)) * 0.34 * f;
      const bob = Math.sin(now / 1000 * 0.8 + i * 1.7) * 5 * (1 - f);
      w.style.transform = `translate(${dx}px, ${dy + bob}px) perspective(900px) rotateY(${b.ry * (1 - f)}deg) rotate(${b.r * (1 - f)}deg) scale(${1 + 0.42 * f})`;
      w.style.opacity = String(1 - 0.6 * dim);
      w.style.zIndex = f > 0.01 ? "6" : "2";
    };
    let shownStep = -1;

    return {
      frame(t, now) {
        const step = Math.min(STEPS.length - 1, Math.floor(t / STEP));
        const lt = t - step * STEP;
        const s = STEPS[step];
        if (step !== shownStep) {
          feature.textContent = `${s.feature} · ${step + 1} of ${STEPS.length}`;
          STEPS.forEach((other, i) => i !== step && other.act(wins[i], i < step ? 99 : 0));
          shownStep = step;
        }
        s.act(wins[step], lt);

        const f = ease(span(lt, 0.45, 1.05)) * (1 - ease(span(lt, 3.95, 4.5)));
        wins.forEach((w, i) => place(w, i, i === step ? f : 0, i === step ? 0 : f, now));

        const userTalking = lt < 1.25;
        const agentTalking = lt >= 3.3 && lt < 4.1;
        say.dataset.who = lt < 3.3 ? "you" : "parachute";
        sayText.textContent = lt < 3.3 ? `“${words(s.say, span(lt, 0.1, 1.1))}”` : words(s.reply, span(lt, 3.3, 4.0));
        const talking = userTalking || agentTalking;
        let level = 0;
        bars.forEach((bar, i) => {
          const wave = talking ? Math.abs(Math.sin(now * 0.011 + i * 1.7) * Math.sin(now * 0.0047 + i * 0.9)) : 0;
          bar.style.height = `${(3 + wave * 11).toFixed(1)}px`;
          level += wave / bars.length;
        });
        orb.style.setProperty("--glow", (talking ? 0.9 : 0.45 + 0.1 * Math.sin(now / 600)).toFixed(3));
        thermal?.frame(now, userTalking ? THERMAL.hearing(level) : agentTalking ? THERMAL.speaking(level) : lt < 3.3 ? THERMAL.working() : THERMAL.listening());

        let at = KEYS.length - 1;
        while (at >= 0 && KEYS[at].t > t) at--;
        const prev = at >= 0 ? KEYS[at] : { ...KEYS[KEYS.length - 1], t: KEYS[KEYS.length - 1].t - LOOP };
        const next = KEYS[at + 1] ?? { ...KEYS[0], t: KEYS[0].t + LOOP };
        const move = Math.min(0.55, next.t - prev.t);
        let p = lerp(pointOf(prev), pointOf(next), ease(span(t, next.t - move, next.t)));
        const traced = s.follow?.(wins[step], lt);
        if (traced) p = toStage(traced);
        const pressed = [prev, next].find((k) => k.press && t >= k.t && t < k.t + 0.16);
        cursor.style.transform = `translate(${p.x.toFixed(1)}px, ${p.y.toFixed(1)}px) scale(${pressed ? 0.86 : 1})`;
        const tap = prev.press ? span(t, prev.t, prev.t + 0.45) : 1;
        if (tap < 1) {
          const q = pointOf(prev);
          ripple.style.transform = `translate(${q.x}px, ${q.y}px) scale(${0.4 + tap * 1.2})`;
          ripple.style.opacity = String(0.7 * (1 - tap));
        } else ripple.style.opacity = "0";
      },
      still() {
        shownStep = -1;
        STEPS.forEach((s, i) => { s.act(wins[i], 99); place(wins[i], i, 0, 0, 0); });
        say.dataset.who = "parachute";
        sayText.textContent = "Six apps, six requests, one voice.";
        feature.textContent = `${STEPS.length} things Parachute can do`;
        const p = toStage(center($(wins[0], "[data-t=total]")));
        cursor.style.transform = `translate(${p.x}px, ${p.y}px)`;
        ripple.style.opacity = "0";
        thermal?.still(THERMAL.speaking(0.3));
      },
    };
  }, LOOP, paused);

  return (
    <section className="tour" ref={root} aria-label="What Parachute does">
      <div className="tour-frame" ref={frame}>
        <canvas className="thermal" aria-hidden="true" />
        <div className="thermal-still" aria-hidden="true" />
        <div className="stage" aria-hidden="true">
          <div className="orb"><div className="orb-glow" /><img className="orb-icon" src="/icon-512.png" alt="" /></div>

          <Win app="sheets" title="Q3 budget">
            <div className="sheet">
              <div className="cells">
                <span className="h" /><span className="h">Q3</span>
                {[["Ads", "12,400"], ["Events", "9,800"], ["Tools", "26,000"]].map(([k, v]) => (
                  <Fragment key={k}><span>{k}</span><span className="num">{v}</span></Fragment>
                ))}
                <span className="strong">Total</span><span className="num total" data-t="total">48,200</span>
              </div>
              <div className="chart" data-t="chart">
                {["45%", "36%", "92%"].map((h) => <i key={h} style={{ height: h }} />)}
              </div>
            </div>
          </Win>

          <Win app="notes" title="Notes">
            <p className="note-title">Lisbon trip</p>
            {["Flights", "Hotel in Alfama", "Rental car"].map((item, i) => (
              <p className="todo" data-i={i} key={item}><span className="box" />{item}</p>
            ))}
          </Win>

          <Win app="calendar" title="Calendar">
            <div className="days">{["Mon", "Tue", "Wed", "Thu", "Fri"].map((d) => <span key={d}>{d}</span>)}</div>
            <div className="week">
              {[0, 1, 2, 3, 4].map((d) => <i key={d} />)}
              <span className="event" data-t="event" style={{ left: DAY }}>Review</span>
              <span className="event quiet" style={{ left: 3 * DAY, top: 46 }}>1:1</span>
            </div>
          </Win>

          <Win app="photo" title="Harbour.jpg">
            <div className="photo" data-t="photo"><i className="sun" /><i className="hill one" /><i className="hill two" /></div>
            <div className="slider">
              <span>Exposure</span>
              <span className="track"><i className="fill" data-t="fill" /><i className="knob" data-t="knob" /></span>
            </div>
          </Win>

          <Win app="mail" title="New message">
            <p className="field"><span>To</span>Sam Rivera</p>
            <p className="field"><span>Subject</span>Thursday</p>
            <p className="mail-body" data-t="body"><span data-t="text">{MAIL_BODY}</span><i className="caret" /></p>
            <span className="send" data-t="send">Sent</span>
          </Win>

          <Win app="slides" title="Growth review">
            <p className="slide-title">Signups</p>
            <div className="bars">
              {[62, 74, 30, 70, 84, 92].map((h, i) => <i key={i} data-t={i === 2 ? "low" : undefined} style={{ height: `${h}%` }} />)}
              <svg className="ink" data-t="ink" viewBox="0 0 160 70" preserveAspectRatio="none">
                <ellipse data-t="ring" cx={RING.cx} cy={RING.cy} rx={RING.rx} ry={RING.ry} pathLength={1} />
                <path data-t="arrow" pathLength={1} d={`M${ARROW.from.x} ${ARROW.from.y}L${ARROW.to.x} ${ARROW.to.y}M${ARROW.to.x + 9} ${ARROW.to.y - 1}L${ARROW.to.x} ${ARROW.to.y}L${ARROW.to.x + 2} ${ARROW.to.y - 9}`} />
              </svg>
            </div>
          </Win>

          <div className="say" data-who="you">
            <span className="meter">{[0, 1, 2, 3, 4].map((i) => <i key={i} />)}</span>
            <span className="say-text" />
          </div>
          <span className="ripple" />
          <div className="tour-cursor"><svg viewBox="-3 -3 22 24"><Pointer /></svg></div>
        </div>
      </div>
      <p className="sr-only">
        A tour of Parachute working six apps: it totals a spreadsheet and charts it, ticks off a checklist, moves a
        calendar event, brightens a photo, sends an email after a three-second countdown, and circles a dip in a chart.
      </p>
      <div className="tour-bar">
        {!reduced && (
          <>
            <button type="button" className="round" onClick={() => setPaused((p) => !p)} aria-label={paused ? "Play the tour" : "Pause the tour"}>
              <svg viewBox="0 0 16 16" aria-hidden="true">
                {paused ? <path d="M5 3.5v9l7.5-4.5z" /> : <path d="M4.5 3.5h2.5v9H4.5zM9 3.5h2.5v9H9z" />}
              </svg>
            </button>
            <span className="tour-label">{paused ? "Play the tour" : "Pause the tour"}</span>
            <span className="tour-sep" />
          </>
        )}
        <span className="tour-feature" data-t="feature" aria-live="off" />
        {!reduced && <span className="tour-time">{total}</span>}
        <ShareButton />
      </div>
    </section>
  );
}
