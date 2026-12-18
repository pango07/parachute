/* Two timelines on one clock. Above, the usual computer-use loop: take a
   screenshot, upload it, wait for the model, act, and only then look again.
   Below, Parachute: the screen streams as video and the voice as audio the
   whole time, and the assistant acts while you are still talking. */

const SECONDS = 9;
const X0 = 150;
const WIDTH = 940;
const PX = (WIDTH - X0 - 20) / SECONDS;
const x = (s: number) => X0 + s * PX;

const LOOP = [
  { label: "Screenshot", seconds: 0.25, kind: "look" },
  { label: "Upload", seconds: 0.45, kind: "wait" },
  { label: "Model thinks", seconds: 1.4, kind: "wait" },
  { label: "Act", seconds: 0.5, kind: "act" },
] as const;

function loopBlocks() {
  const blocks: { start: number; seconds: number; kind: string; label: string; first: boolean }[] = [];
  for (let t = 0, round = 0; t < SECONDS; round++) {
    for (const step of LOOP) {
      if (t >= SECONDS) break;
      const seconds = Math.min(step.seconds, SECONDS - t);
      blocks.push({ start: t, seconds, kind: step.kind, label: step.label, first: round === 0 });
      t += step.seconds;
    }
  }
  return blocks;
}

const STEP = { think: 0.8, act: 0.35 };
function streamSteps() {
  const steps: { start: number; think: number; act: number }[] = [];
  for (let t = 1.0; t + STEP.think < SECONDS; t += STEP.think + STEP.act) steps.push({ start: t, ...STEP });
  return steps;
}

export function Filmstrip() {
  const blocks = loopBlocks();
  const steps = streamSteps();
  const frames = Array.from({ length: Math.floor(SECONDS * 10) }, (_, i) => i / 10);
  const wave = Array.from({ length: 180 }, (_, i) => {
    const s = (i / 180) * SECONDS;
    const speaking = s < 2.4 || (s > 5.2 && s < 6.6);
    const a = speaking ? 7 * Math.abs(Math.sin(i * 1.3) * Math.sin(i * 0.37)) + 1.5 : 0.8;
    return `${x(s).toFixed(1)},${(258 - a).toFixed(1)} `;
  });
  const waveDown = wave.map((p) => p.replace(/,(\S+) $/, (_, y) => `,${(516 - Number(y)).toFixed(1)} `)).reverse();

  return (
    <figure className="figure wide">
      <div className="scroll" tabIndex={0} role="region" aria-label="Timeline, scrolls sideways on small screens">
      <svg className="filmstrip" viewBox={`0 0 ${WIDTH} 330`} role="img" aria-labelledby="filmstrip-title">
        <title id="filmstrip-title">
          Over nine seconds, a screenshot loop looks at the screen three times and acts three times. Parachute streams
          the screen continuously and acts seven times, starting while the user is still speaking.
        </title>

        <text className="lane-title" x="0" y="44">Screenshot loop</text>
        <text className="lane-note" x="0" y="64">Sees the screen only</text>
        <text className="lane-note" x="0" y="80">when it asks</text>
        {blocks.map((b, i) => (
          <g key={i}>
            <rect className={`block ${b.kind}`} x={x(b.start) + 1} y="34" width={Math.max(b.seconds * PX - 2, 1)} height="34" rx="6" />
            {b.first && b.seconds * PX > 50 && (
              <text className="block-label" x={x(b.start) + 8} y="56">{b.label}</text>
            )}
          </g>
        ))}

        <text className="lane-title" x="0" y="184">Parachute</text>
        <text className="lane-note" x="0" y="204">Watches and listens</text>
        <text className="lane-note" x="0" y="220">the whole time</text>
        {frames.map((s) => (
          <rect key={s} className="frame" x={x(s) + 1} y="160" width={PX / 10 - 2} height="22" rx="2" />
        ))}
        {steps.map((s, i) => (
          <g key={i}>
            <rect className="block wait" x={x(s.start) + 1} y="196" width={s.think * PX - 2} height="26" rx="6" />
            <rect className="block act" x={x(s.start + s.think) + 1} y="196" width={s.act * PX - 2} height="26" rx="6" />
          </g>
        ))}
        <polygon className="wave" points={[...wave, ...waveDown].join("")} />
        <text className="lane-note" x={x(0)} y="290">You speak</text>
        <text className="lane-note" x={x(5.2)} y="290">You speak again</text>

        {Array.from({ length: SECONDS + 1 }, (_, s) => (
          <g key={s}>
            <line className="tick" x1={x(s)} x2={x(s)} y1="300" y2="306" />
            <text className="tick-label" x={x(s)} y="322">{s} s</text>
          </g>
        ))}
      </svg>
      </div>
      <figcaption>
        <span className="legend">
          <span className="key look">Looks at the screen</span>
          <span className="key wait">Waits for the model</span>
          <span className="key act">Acts</span>
        </span>
        Illustrative timing: the step times match our measurements in the chart above.
      </figcaption>
    </figure>
  );
}
