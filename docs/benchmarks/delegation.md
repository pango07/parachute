# Delegation benchmark

Client delegation (Parachute's own worker on its own socket) against Responses
delegation (GPT-Live runs the worker model as its backend), with the screen
sent as video at 10 fps and with no video. Four tasks per session, typed and
muted, timed from the request in `~/Library/Logs/Parachute/parachute.log` by
`scripts/bench-delegation.py`. Medians are over successful runs.

Run of 2026-12-19 on commit 4db00d6, stopped after 23 of 48 tasks:

| Delegation | Video | Handed off | First action | Done | Succeeded |
|---|---|---|---|---|---|
| client | on | 3.0 s | 5.0 s | 10.6 s | 8/8 |
| client | off | 2.6 s | 4.9 s | 8.5 s | 4/4 |
| responses | on | 1.5 s | 2.1 s | 10.5 s | 3/7 |
| responses | off | 3.0 s | 3.4 s | 7.8 s | 4/4 |

What held across every run, including earlier full runs on this branch:

- Responses delegation acts sooner. Its first action comes 0.3 to 0.8 s after
  the hand-off; client delegation's comes about 2 s after, the time its worker
  takes to brief itself and make a first request.
- End to end it is 1 to 2 s faster per task without video.
- With video on, GPT-Live often starts a second delegation about 0.4 s after
  one finishes, unprompted. It restates the last result, and while it runs the
  user's next request waits. That is every failure in the table. Prompt rules
  did not stop it, and GPT-Live has no way to refuse or cancel a delegation.
- Without video, after the fixes on this branch, delegations matched requests
  one for one in every session measured.

Client delegation stays the default. Responses delegation is worth it without
video once these results hold over a longer run.
