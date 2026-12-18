/* Measured on one Mac: five chained steps of a task, each sending a fresh
   screenshot and getting an action back. Medians, in seconds. */

const ROWS = [
  { label: "First action back", before: 1.32, after: 0.8 },
  { label: "The model’s whole reply", before: 1.82, after: 0.88 },
];
const MAX = 2;

export function SpeedChart() {
  return (
    <figure className="figure">
      <div className="chart-table" role="table" aria-label="Seconds for the model to reply to a step, before and after">
        {ROWS.map((row) => (
          <div className="chart-group" role="rowgroup" key={row.label}>
            <p className="chart-label" role="rowheader">{row.label}</p>
            <div className="bar-row" role="row">
              <span className="bar-name" role="cell">A new request each step</span>
              <span className="bar before" role="cell" style={{ width: `${(row.before / MAX) * 100}%` }}>
                <b>{row.before.toFixed(2)} s</b>
              </span>
            </div>
            <div className="bar-row" role="row">
              <span className="bar-name" role="cell">Parachute, one open connection</span>
              <span className="bar after" role="cell" style={{ width: `${(row.after / MAX) * 100}%` }}>
                <b>{row.after.toFixed(2)} s</b>
              </span>
            </div>
          </div>
        ))}
      </div>
      <figcaption>
        Median of five chained steps with gpt-6.1-terra on the priority tier, each with a 1280-pixel screenshot.
        Measured December 2026; your network and OpenAI’s load will move these numbers.
      </figcaption>
    </figure>
  );
}
