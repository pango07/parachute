#!/usr/bin/env python3
"""Times the same typed tasks with each way of carrying out what GPT-Live delegates.

Runs the installed app once per configuration (delegation client or responses,
screen video on or off), muted, types each task into it and reads the timings
from its log. Each task's app must not be open beforehand: it is quit after
every run so the next one starts the same way.

    scripts/bench-delegation.py [--runs 3] [--out docs/benchmarks/delegation.md]
"""

import argparse
import datetime as dt
import os
import re
import signal
import statistics
import subprocess
import sys
import time

APP = "/Applications/Parachute.app/Contents/MacOS/parachute"
LOG = os.path.expanduser("~/Library/Logs/Parachute/parachute.log")

# (name, request, app it opens, a word the finished report should contain)
TASKS = [
    ("calculator", "Open Calculator and work out 128 times 46.", "Calculator", "5888"),
    ("two steps", "Open Calculator, work out 12 squared, then add 7 to the result.", "Calculator", "151"),
    ("dictionary", "Open Dictionary and look up the word parachute.", "Dictionary", "parachute"),
    ("activity monitor", "Open Activity Monitor and switch to its Memory tab.", "Activity Monitor", "memory"),
]
CONFIGS = [("client", "10"), ("responses", "10"), ("client", "off"), ("responses", "off")]
TASK_TIMEOUT = 120
STAMP = re.compile(r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z")


def stamp(line):
    m = STAMP.match(line)
    return dt.datetime.fromisoformat(m.group(1)).replace(tzinfo=dt.timezone.utc).timestamp() if m else None


class Log:
    """Lines appended to the app's log since it was opened."""

    def __init__(self):
        self.file = open(LOG, "a+", encoding="utf-8", errors="replace")
        self.file.seek(0, os.SEEK_END)

    def lines(self):
        while True:
            line = self.file.readline()
            if not line:
                return
            yield line.rstrip("\n")


def running(app):
    return subprocess.run(["pgrep", "-x", app], capture_output=True).returncode == 0


def quit_app(app):
    subprocess.run(["pkill", "-x", app], capture_output=True)
    for _ in range(50):
        if not running(app):
            return
        time.sleep(0.1)


def start(delegation, video, log):
    proc = subprocess.Popen(
        [APP, "--mute", "--delegation", delegation, "--video-fps", video],
        stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True,
        env={**os.environ, "RUST_LOG": "parachute=info"},
    )
    deadline = time.time() + 30
    while time.time() < deadline:
        for line in log.lines():
            if "GPT-Live session started" in line:
                time.sleep(1.5)
                return proc
        if proc.poll() is not None:
            break
        time.sleep(0.1)
    stop(proc)
    raise RuntimeError(f"the app did not start a session ({delegation}, video {video})")


def stop(proc):
    if proc.poll() is None:
        proc.send_signal(signal.SIGINT)
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def run_task(proc, log, request, expect):
    for _ in log.lines():
        pass
    asked = time.time()
    proc.stdin.write(request + "\n")
    proc.stdin.flush()
    result = {"delegated": None, "first_action": None, "ended": None, "steps": [], "report": "", "error": None}
    deadline = asked + TASK_TIMEOUT
    while time.time() < deadline and not result.get("closed"):
        for line in log.lines():
            at = stamp(line)
            if at is None:
                continue
            since = at - asked
            if "delegation created" in line and result["delegated"] is None:
                result["delegated"] = since
            elif " tool=" in line and result["first_action"] is None:
                result["first_action"] = since
            elif "worker step" in line:
                m = re.search(r"think_ms=(\d+)", line)
                if m:
                    result["steps"].append(int(m.group(1)) / 1000)
            elif "task carried out" in line and result["ended"] is None:
                result["ended"] = since
            elif "task ended" in line:
                result["ended"] = result["ended"] if result["ended"] is not None else since
                result["report"] = line.split("task ended", 1)[1]
                result["closed"] = True
            elif "worker failed" in line or "GPT-Live closed" in line:
                result["error"] = line[line.find(" ", 30) + 1:][:160]
        time.sleep(0.05)
    kind = re.search(r"report=(\w+)", result["report"])
    result["kind"] = kind.group(1) if kind else "timeout"
    result["ok"] = result["kind"] == "Finished" and expect.lower() in result["report"].lower().replace(",", "")
    return result


def median(values):
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


def fmt(value):
    return "–" if value is None else f"{value:.1f} s"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--out", default="docs/benchmarks/delegation.md")
    parser.add_argument("--tasks", help="only these tasks, comma-separated")
    parser.add_argument("--configs", help="only these, e.g. responses:10,client:off")
    args = parser.parse_args()
    global TASKS, CONFIGS
    if args.tasks:
        TASKS = [t for t in TASKS if t[0] in args.tasks.split(",")]
    if args.configs:
        CONFIGS = [tuple(c.split(":")) for c in args.configs.split(",")]

    for _, _, app, _ in TASKS:
        if running(app):
            sys.exit(f"{app} is open. Quit it first: the benchmark quits it after every task.")

    log = Log()
    results = []
    for run in range(1, args.runs + 1):
        for delegation, video in CONFIGS:
            proc = start(delegation, video, log)
            try:
                for name, request, app, expect in TASKS:
                    r = run_task(proc, log, request, expect)
                    r.update(run=run, delegation=delegation, video=video, task=name)
                    results.append(r)
                    print(f"run {run} {delegation:<9} video {video:<3} {name:<17} "
                          f"delegated {fmt(r['delegated'])}  first action {fmt(r['first_action'])}  "
                          f"done {fmt(r['ended'])}  steps {len(r['steps'])}  {'ok' if r['ok'] else r['kind']}",
                          flush=True)
                    time.sleep(2)
                    quit_app(app)
                    time.sleep(1)
            finally:
                stop(proc)
            time.sleep(2)
    write(results, args)


def write(results, args):
    rows = []
    for delegation, video in CONFIGS:
        rs = [r for r in results if r["delegation"] == delegation and r["video"] == video]
        steps = [s for r in rs for s in r["steps"]]
        rows.append((
            delegation, "on" if video != "off" else "off",
            fmt(median(r["delegated"] for r in rs)),
            fmt(median(r["first_action"] for r in rs)),
            fmt(median(r["ended"] for r in rs if r["ok"])),
            fmt(median(steps)),
            f"{sum(r['ok'] for r in rs)}/{len(rs)}",
        ))
    when = dt.datetime.now().strftime("%Y-%m-%d %H:%M")
    out = [
        "# Delegation benchmark",
        "",
        f"Run {when} with `scripts/bench-delegation.py --runs {args.runs}`: {len(TASKS)} typed tasks, "
        f"{args.runs} runs of each, per configuration. Times are medians from typing the request.",
        "",
        "| Delegation | Video | Handed off | First action | Done (successful) | Model time per step | Succeeded |",
        "|---|---|---|---|---|---|---|",
        *[f"| {' | '.join(row)} |" for row in rows],
        "",
        "Per task, median time to done:",
        "",
        "| Task | " + " | ".join(f"{d} / video {v}" for d, v in CONFIGS) + " |",
        "|---|" + "---|" * len(CONFIGS),
    ]
    for name, *_ in TASKS:
        cells = []
        for delegation, video in CONFIGS:
            rs = [r for r in results if r["task"] == name and r["delegation"] == delegation and r["video"] == video]
            cells.append(f"{fmt(median(r['ended'] for r in rs if r['ok']))} ({sum(r['ok'] for r in rs)}/{len(rs)})")
        out.append(f"| {name} | " + " | ".join(cells) + " |")
    out += ["", "Every run:", "", "| Run | Delegation | Video | Task | Handed off | First action | Done | Steps | Outcome |",
            "|---|---|---|---|---|---|---|---|---|"]
    for r in results:
        outcome = "ok" if r["ok"] else (r["error"] or r["kind"])
        out.append(f"| {r['run']} | {r['delegation']} | {r['video']} | {r['task']} | {fmt(r['delegated'])} | "
                   f"{fmt(r['first_action'])} | {fmt(r['ended'])} | {len(r['steps'])} | {outcome} |")
    os.makedirs(os.path.dirname(args.out), exist_ok=True)
    with open(args.out, "w") as f:
        f.write("\n".join(out) + "\n")
    print(f"\nWrote {args.out}")


if __name__ == "__main__":
    main()
