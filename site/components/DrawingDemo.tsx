"use client";

import { useRef, useState } from "react";
import { Mark, Pointer } from "./Mark";
import { type P, ease, lerp, span, useTimeline, words } from "./motion";
import { THERMAL, createThermal } from "./thermal";

/* You ask where something is. Parachute answers from the notch, and its cursor
   circles the button and writes “here” beside it; then you click. */

const USER_LINE = "Where do I export this as a PDF?";
const AGENT_LINE = "Top right, next to Share. I’ll circle it for you.";
const LOOP = 12.6;

export function DrawingDemo() {
  const root = useRef<HTMLElement>(null);
  const [paused, setPaused] = useState(false);

  const reduced = useTimeline(root, (el) => {
    const q = <T extends Element>(s: string) => el.querySelector(s) as T;
    const island = q<HTMLElement>(".island");
    const peekText = q<HTMLElement>(".peek-text");
    const meterBars = [...el.querySelectorAll<HTMLElement>(".meter i")];
    const exportButton = q<HTMLElement>(".tool.export");
    const strokes = q<SVGGElement>(".strokes");
    const agent = q<SVGGElement>(".cursor.agent");
    const user = q<SVGGElement>(".cursor.user");
    const thermal = createThermal(q<HTMLCanvasElement>(".thermal"));
    if (thermal) el.classList.add("has-gl");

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
    let shownLine: string | undefined, shownTone: string | null | undefined, shownMode: string | undefined;
    const place = (g: SVGGElement, p: P, opacity: number) => {
      g.setAttribute("transform", `translate(${p.x.toFixed(2)} ${p.y.toFixed(2)})`);
      g.style.opacity = String(opacity);
    };

    return {
      frame(t, now) {
        const userTalking = t >= 0.6 && t < 3.0;
        const agentTalking = t >= 3.2 && t < 5.8;
        const agentWorking = t >= 3.2 && t < 9.0;
        let mode = "compact", speaker: string | null = null, line = "";
        if (userTalking) { mode = "peek"; speaker = "you"; line = words(USER_LINE, span(t, 0.6, 2.7)); }
        else if (t >= 3.0 && t < 3.2) { mode = "peek"; speaker = "you"; line = USER_LINE; }
        else if (agentWorking) { mode = "peek"; speaker = "parachute"; line = words(AGENT_LINE, span(t, 3.2, 5.6)); }
        if (mode !== shownMode) { island.dataset.mode = mode; shownMode = mode; }
        if (speaker !== shownTone) { island.dataset.who = speaker ?? ""; shownTone = speaker; }
        if (line && line !== shownLine) { peekText.textContent = line; shownLine = line; }

        const talking = userTalking || agentTalking;
        let level = 0;
        meterBars.forEach((bar, i) => {
          const wave = talking ? Math.abs(Math.sin(now * 0.011 + i * 1.7) * Math.sin(now * 0.0047 + i * 0.9)) : 0;
          bar.style.setProperty("--h", `${(3 + wave * 11).toFixed(1)}px`);
          level += wave / meterBars.length;
        });
        thermal?.frame(now, userTalking ? THERMAL.hearing(level) : agentTalking ? THERMAL.speaking(level) : agentWorking ? THERMAL.working() : THERMAL.listening());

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
      },
      still() {
        shownLine = shownTone = shownMode = undefined;
        island.dataset.mode = "peek";
        island.dataset.who = "parachute";
        peekText.textContent = AGENT_LINE;
        [circle, word, arrow, head].forEach((s) => { s.path.style.strokeDasharray = ""; s.path.style.strokeDashoffset = ""; });
        strokes.style.opacity = "";
        exportButton.classList.remove("pressed");
        agent.setAttribute("transform", "translate(9 51)");
        agent.style.opacity = "";
        user.style.opacity = "";
        ["6px", "11px", "8px", "13px", "5px"].forEach((h, i) => meterBars[i].style.setProperty("--h", h));
        thermal?.still(THERMAL.speaking(0.3));
      },
    };
  }, LOOP, paused);

  return (
    <figure className="figure demo" ref={root}>
      <div className="screen">
        <canvas className="thermal" aria-hidden="true" />
        <div className="thermal-still" aria-hidden="true" />
        <div className="menubar" aria-hidden="true">
          <span className="menubar-app"><Mark className="menubar-mark" /> Parachute</span>
          <div className="island" data-mode="peek" data-who="parachute">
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
        <div className="window" aria-hidden="true">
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
        {!reduced && (
          <button className="play-chip" type="button" onClick={() => setPaused((p) => !p)}>
            <svg viewBox="0 0 16 16" aria-hidden="true">
              {paused ? <path d="M5 3.5v9l7.5-4.5z" /> : <path d="M4.5 3.5h2.5v9H4.5zM9 3.5h2.5v9H9z" />}
            </svg>
            {paused ? "Play" : "Pause"}
          </button>
        )}
      </div>
      <figcaption>
        Ask where something is and Parachute shows you: it circles the button and writes beside it, then you click.
      </figcaption>
    </figure>
  );
}
