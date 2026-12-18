import { Fragment } from "react";
import { Mark, Pointer } from "./Mark";

/* Still pictures of Parachute's own interface, drawn in HTML so they stay sharp
   and match the page. */

function Cursor({ className }: { className?: string }) {
  return (
    <svg className={`panel-cursor ${className ?? ""}`} viewBox="-3 -3 22 24" aria-hidden="true">
      <Pointer />
    </svg>
  );
}

const STEPS = [
  ["done", "Opened Mail"],
  ["done", "Found the thread with Sam"],
  ["done", "Typed 36 characters"],
  ["now", "Sending in 2"],
] as const;

/** The notch opened: the request, the steps so far, and the request field. */
export function NotchPanel() {
  return (
    <figure className="figure">
      <div className="panel wallpaper" role="img" aria-label="Parachute's panel opened from the notch, sending an email">
        <div className="panel-menubar" />
        <div className="notch-open">
          <div className="notch-head">
            <Mark className="notch-mark" />
            <span>Parachute</span>
            <span className="meter on">{[5, 11, 8, 13, 6].map((h, i) => <i key={i} style={{ height: h }} />)}</span>
          </div>
          <p className="notch-you">Reply to Sam that Thursday works.</p>
          <ol className="notch-steps">
            {STEPS.map(([state, text]) => <li key={text} className={state}>{text}</li>)}
          </ol>
          <div className="notch-input"><span>Ask Parachute</span><MicIcon /></div>
        </div>
      </div>
      <figcaption>Point at the notch, or press Control-Space, to see what Parachute is doing.</figcaption>
    </figure>
  );
}

/** The first screen of setup. */
export function SetupPanel() {
  return (
    <figure className="figure">
      <div className="panel wallpaper" role="img" aria-label="Parachute's setup window asking for an OpenAI API key">
        <div className="setup-window">
          <Mark className="setup-mark" />
          <p className="setup-title">Add your OpenAI key</p>
          <p className="setup-text">Parachute checks it with OpenAI, then keeps it in your Keychain.</p>
          <div className="setup-field">sk-proj-••••••••••••••••</div>
          <span className="setup-button">Check and save<Cursor className="on-button" /></span>
        </div>
      </div>
    </figure>
  );
}

const DOCK = ["finder", "mail", "notes", "parachute", "sheets", "calendar"] as const;

/** The Dock, with Parachute in it. */
export function DockPanel() {
  return (
    <figure className="figure">
      <div className="panel wallpaper dock-scene" role="img" aria-label="Parachute's icon in the Dock">
        <div className="dock">
          {DOCK.map((app) => (
            <span key={app} className={`dock-icon ${app}`}>
              {app === "parachute" ? <><span className="dock-tip">Parachute</span><Mark className="dock-mark" /></> : <i />}
            </span>
          ))}
        </div>
      </div>
    </figure>
  );
}

function MicIcon() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true">
      <rect x="5.5" y="1.5" width="5" height="8.5" rx="2.5" />
      <path d="M3 7.5a5 5 0 0 0 10 0M8 12.5v2" />
    </svg>
  );
}

const LOOP = [
  ["Screenshot", "Take a screenshot"],
  ["Upload", "Send it"],
  ["Think", "Wait for the model"],
  ["Act", "Click or type"],
] as const;

/** The usual screenshot loop above, Parachute's streams below. */
export function BuiltDiagram() {
  return (
    <figure className="figure diagram" aria-label="How Parachute differs from the usual computer-use loop">
      <div className="diagram-card">
        <p className="diagram-title">The usual computer-use loop</p>
        <p className="diagram-sub">It sees the screen only when it stops to ask</p>
        <div className="loop">
          {LOOP.map(([name, note], i) => (
            <Fragment key={name}>
              {i > 0 && <span className="loop-arrow" aria-hidden="true">→</span>}
              <div className="loop-step">
                <span className={`chip-box ${name === "Act" ? "act" : ""}`}>{name}</span>
                <span className="loop-note">{note}</span>
              </div>
            </Fragment>
          ))}
        </div>
      </div>
      <div className="diagram-card">
        <p className="diagram-title">Parachute</p>
        <p className="diagram-sub">The voice hears you, and with video sees your screen, the whole time. The assistant looks again at each step and acts as it goes.</p>
        <div className="lanes">
          <span className="lane-name">Screen video</span>
          <span className="lane frames">{Array.from({ length: 12 }, (_, i) => <i key={i} />)}</span>
          <span className="lane-name">Your voice</span>
          <span className="lane wave">
            {Array.from({ length: 64 }, (_, i) => {
              const speaking = i < 24 || (i > 40 && i < 52);
              const h = speaking ? 4 + 14 * Math.abs(Math.sin(i * 1.3) * Math.sin(i * 0.37)) : 2;
              return <i key={i} style={{ height: Math.round(h) }} />;
            })}
          </span>
          <span className="lane-name">Assistant</span>
          <span className="lane actions">
            {["Open", "Find", "Type", "Send"].map((a) => <span key={a} className="chip-box act">{a}</span>)}
          </span>
        </div>
      </div>
    </figure>
  );
}
