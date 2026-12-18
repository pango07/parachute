# How Parachute maps to Skydive

Skydive is OpenAI's own computer use, built into ChatGPT. Parachute follows its design wherever a public API allows. This is how each part lines up; the [README](../README.md#limitations) covers what no public API offers yet.

| Skydive (per OpenAI) | Parachute |
|---|---|
| Live video of the whole desktop, not a screenshot loop | With GPT-Live, the screen goes as H.264 video over WebRTC, as Skydive sends it: ScreenCaptureKit frames (Parachute's own windows left out) are encoded by VideoToolbox through LiveKit's libwebrtc, the same engine Skydive ships, at 10 fps by default (Settings → Models → Screen video). Other models get still frames when the screen changes. |
| Voice goes straight into the model as audio tokens | Native speech-to-speech models, chosen in Settings → Models: GPT-Live (`gpt-live-1.2`, default) or the Realtime API (`gpt-realtime-2.1`). No separate STT/TTS. |
| Full duplex: listens while it speaks | GPT-Live decides for itself when to listen and when to speak. It has no tools: it delegates, and each delegation goes to the worker with what the user said and the conversation around it. The worker's progress goes back as quiet thinking and its outcome as commentary the voice says in its own words. With screen video on, GPT-Live answers questions about the screen itself; with it off, it connects over WebSocket, audio only, and the worker does all the looking. |
| One WebRTC call for voice, screen and events | Microphone and reply as Opus, the screen as H.264, events on a data channel. The connection uses WARP, as Skydive does: DTLS inside the ICE handshake (SPED), SCTP without its own handshake (SNAP) and a data channel agreed in the offer, so a session is up within about a second. |
| Start acting before you finish speaking; interrupt any time | Server-side VAD. Voice Processing I/O echo-cancels the model's voice so you can talk over it. Speech turns the model's voice down rather than cutting it off; only a reply that replaces it cuts it off. |
| Tells when you're talking to it | The voice model calls `ignore` for speech not meant for it: you talking to someone else or on a call, other people, video audio. The notch shows such lines dimmed as "Not for Parachute". |
| Rebuilt the link between the model and the computer for speed | In-process CGEvent input and Accessibility lookups. No helper processes or screenshots on disk. The worker keeps one WebSocket to the Responses API open (`store: false`, the connection holds the context), so each step sends only the new screen and the last result: in our benchmark the model replies to a step in a median 0.88 s, against 1.82 s over HTTP. Actions run while the model is still writing them, and the first look at the screen is taken while you are still speaking. |
| Connects instantly | Pausing listening hangs up the call and reserves the next one with GPT-Live's Instant Connect: the offer is answered ahead of time and the ticket refreshed before it expires, so resuming is only applying the answer. After 30 seconds of quiet a live call drops to standby (`wake_policy: speech`), billed at the standby rate until you speak. |
| The model sees the agent's cursor | Parachute's cursor lives in an overlay window the capture leaves out, so it is also painted into each video frame where it is, and the model always sees where it is pointing. |
| You take control by moving the mouse | A session event tap watches physical input. Our own events carry a marker and are ignored. Any real input pauses the agent, and Esc twice stops the task. |
| Pauses for review before sending or deleting | A rule-based first-tier check runs before every action. Commit-like actions (Send, Delete, Return in a chat app or terminal, cmd+delete) wait 3 seconds behind a countdown you can cancel. Password fields and non-http URLs are refused. |
| Draws on the screen | `act` takes `box`, `circle`, `arrow`, `underline`, `highlight`, `note`, `write` (handwriting in a script font, revealed stroke by stroke), `path` (any SVG path, fitted to a target), `draw` (freehand through points) and `clear`, aimed at an element id, a name or grid coordinates, or the middle of the screen. Style words follow the shape in any order: a colour, `thin`/`thick`, `filled`, `size N`, and for `write` a hand (`cursive`, `script`, `brush`, `hand`, `marker`, `chalk`, `print`). The pointer traces each drawing as it appears. Drawings belong to the window in front: they hide when it isn't and follow it when it moves, and stay until cleared or dismissed with the × that appears on hover. The overlay is excluded from the frames the model sees. |
| Knows what "this" means | When you start speaking, the voice model is sent what is under the pointer, the focused field, any selected text and the front app, so "click this" or "rewrite that" resolve to what you're looking at. The worker gets the same note with each task. |

What isn't matched, because no public API offers it:
- **Encoder and network tuning.** Skydive encodes H.264 itself and sets two libwebrtc field trials (DTLS 1.3 and screen-share bandwidth probing) that LiveKit's Rust bindings do not expose. Parachute lets libwebrtc drive VideoToolbox, which puts the same codec on the wire.
- **Second-tier monitor.** Skydive escalates flagged actions to a reasoning model. Parachute has only the first-tier rules.

## The step loop

GPT-Live has no tools, so when there is something to do it delegates. Parachute hands the task to the assistant, a model on the Responses API, with what you said and the last few lines of the conversation. The assistant then loops until it calls `done` or `ask_user`:

1. **Look.** A screenshot, and the controls on screen read from the accessibility tree, each with an id that stays the same from step to step. After the first step it is sent only what changed.
2. **Think.** One request on a WebSocket that stays open (`store: false`). The connection keeps the last response in memory, so each step sends only what is new. If the connection is lost, Parachute sends the whole conversation to a new one.
3. **Act.** Commands run as their lines are written, while the model is still writing the rest. Clicks go by accessibility id first, then by a name found with Apple's text recognition, and only then by the model's own coordinates. Anything final waits 3 seconds behind a countdown.
4. **Settle.** Parachute waits for the screen to react (up to 300 ms), then to stay still (150 ms), for at most 800 ms, and looks again.

In everyday use a step takes about 3 seconds: about 1.9 waiting for the model, and about 1.2 acting, settling and looking again.
