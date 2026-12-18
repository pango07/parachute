# Parachute

Realtime voice computer use for macOS, written in Rust. You talk; it watches a live feed of your screen and clicks, types and navigates while you're still talking. It is an attempt to get as close to OpenAI's Skydive as today's public APIs allow, and runs entirely on OpenAI's realtime models with your own API key. It is not affiliated with or endorsed by OpenAI.

## How it maps to Skydive

| Skydive (per OpenAI) | Parachute |
|---|---|
| Live video of the whole desktop, not a screenshot loop | With GPT-Live, the screen goes as H.264 video over WebRTC, as Skydive sends it: ScreenCaptureKit frames (Parachute's own windows left out) are encoded by VideoToolbox through LiveKit's libwebrtc, the same engine Skydive ships, at 10 fps by default (Settings → Models → Screen video). Other models get still frames when the screen changes. |
| Voice goes straight into the model as audio tokens | Native speech-to-speech models, chosen in Settings → Models: GPT-Live (`gpt-live-1.2`, default) or the Realtime API (`gpt-realtime-2.1`). No separate STT/TTS. |
| Full duplex: listens while it speaks | GPT-Live decides for itself when to listen and when to speak. It has no tools: it delegates, and each delegation goes to the worker with what the user said and the conversation around it. The worker's progress goes back as quiet thinking and its outcome as commentary the voice says in its own words. With screen video on, GPT-Live answers questions about the screen itself; with it off, it connects over WebSocket, audio only, and the worker does all the looking. |
| One WebRTC call for voice, screen and events | Microphone and reply as Opus, the screen as H.264, events on a data channel. The connection uses WARP, as Skydive does: DTLS inside the ICE handshake (SPED), SCTP without its own handshake (SNAP) and a data channel agreed in the offer, so a session is up within about a second. |
| Start acting before you finish speaking; interrupt any time | Server-side VAD. Voice Processing I/O echo-cancels the model's voice so you can talk over it. Speech turns the model's voice down rather than cutting it off; only a reply that replaces it cuts it off. |
| Tells when you're talking to it | The voice model calls `ignore` for speech not meant for it: you talking to someone else or on a call, other people, video audio. The notch shows such lines dimmed as "Not for Parachute". |
| Rebuilt the link between the model and the computer for speed | In-process CGEvent input and Accessibility lookups. No helper processes or screenshots on disk. The worker keeps one WebSocket to the Responses API open (`store: false`, the connection holds the context), so each step sends only the new screen and the last result: a median step of 0.88 s against 1.82 s over HTTP in our measurement. Actions run while the model is still writing them, and the first look at the screen is taken while you are still speaking. |
| Connects instantly | Pausing listening hangs up the call and reserves the next one with GPT-Live's Instant Connect: the offer is answered ahead of time and the ticket refreshed before it expires, so resuming is only applying the answer. After 30 seconds of quiet a live call drops to standby (`wake_policy: speech`), billed at the standby rate until you speak. |
| The model sees the agent's cursor | Parachute's cursor lives in an overlay window the capture leaves out, so it is also painted into each video frame where it is, and the model always sees where it is pointing. |
| You take control by moving the mouse | A session event tap watches physical input. Our own events carry a marker and are ignored. Any real input pauses the agent, and Esc twice stops the task. |
| Pauses for review before sending or deleting | A rule-based first-tier check runs before every action. Commit-like actions (Send, Delete, Return in a chat app or terminal, cmd+delete) wait 3 seconds behind a countdown you can cancel. Password fields and non-http URLs are refused. |
| Draws on the screen | `act` takes `box`, `circle`, `arrow`, `underline`, `highlight`, `note`, `write` (handwriting in a script font, revealed stroke by stroke), `path` (any SVG path, fitted to a target), `draw` (freehand through points) and `clear`, aimed at an element id, a name or grid coordinates, or the middle of the screen. Style words follow the shape in any order: a colour, `thin`/`thick`, `filled`, `size N`, and for `write` a hand (`cursive`, `script`, `brush`, `hand`, `marker`, `chalk`, `print`). The pointer traces each drawing as it appears. Drawings belong to the window in front: they hide when it isn't and follow it when it moves, and stay until cleared or dismissed with the × that appears on hover. The overlay is excluded from the frames the model sees. |
| Knows what "this" means | When you start speaking, the voice model is sent what is under the pointer, the focused field, any selected text and the front app, so "click this" or "rewrite that" resolve to what you're looking at. The worker gets the same note with each task. |

What isn't matched, because no public API offers it:
- **Encoder and network tuning.** Skydive encodes H.264 itself and sets two libwebrtc field trials (DTLS 1.3 and screen-share bandwidth probing) that LiveKit's Rust bindings do not expose. Parachute lets libwebrtc drive VideoToolbox, which puts the same codec on the wire.
- **Second-tier monitor.** Skydive escalates flagged actions to a reasoning model. Parachute has only the first-tier rules.
- **Click accuracy.** Grounding depends on the realtime model. Element ids from the accessibility tree are the precise path; only things that respond to a click are listed, so text that repeats a button's name is never taken for the button. Chrome-family browsers expose their pages only to a screen reader, so Parachute sets `AXEnhancedUserInterface` on them.

## Setup

Requires macOS 15+ on Apple silicon, and a Rust toolchain.

```sh
./scripts/install-macos.sh
open /Applications/Parachute.app          # logs: ~/Library/Logs/Parachute/parachute.log
```

The first launch opens setup. It asks for your OpenAI API key and tests it before saving it to your login Keychain. It then walks through the permissions (Screen Recording and Accessibility are required; Microphone and Input Monitoring are optional) and asks how fast the pointer should move. Afterwards, **Settings…** in the ⋯ menu, the app menu or the model chip in the notch opens Settings: shortcuts and speed; the voice model and voice; screen video; the assistant model with its thinking effort and processing speed (checked with a test request when you pick one); your own instructions for both models; the key and permissions. Model lists come from OpenAI's catalogue. Changing a model, voice or instructions reconnects the session.

Screen Recording only takes effect in a new process, so setup offers to reopen Parachute once you've allowed it.

When you run the binary from a terminal, macOS checks the terminal's permissions instead of Parachute's. The `OPENAI_API_KEY` environment variable overrides the Keychain. `parachute auth` stores a key without the setup window, and `parachute doctor` checks every permission and subsystem.

Keys saved before the rename were kept under the Keychain service `updraft`. Parachute moves the key to `parachute` the first time it reads it, which macOS asks you to allow once.

Without a code-signing identity, set `PARACHUTE_SIGN_IDENTITY=-` to sign ad hoc. macOS then asks for the permissions again after each rebuild.

## Using it

Parachute lives in the notch at the top of the screen. While it listens, the notch shows its mark and a sound meter. While it speaks or works, the notch shows a line beneath it: what it is saying, the step it is on, or a countdown before a risky action. Point at the notch, or press **Control-Space**, to open the conversation: the task and its steps, a request field with a microphone switch, and a switch for spoken replies.

Press **Control-Shift-Space**, use the microphone switch, choose **Pause Listening** in the ⋯ menu, or just say "stop listening" to pause: nothing from the mic is sent until you resume. Ask "where is…" or "show me how to…" and Parachute draws on the screen instead of doing it.

Move the mouse to take over, and press Esc twice to stop a task.

## Options

```
--model <id>                 the voice model: gpt-live-* or gpt-realtime-*
--voice <name>               its voice
--speed deliberate|balanced|fast   pointer and typing speed (default: the choice made in setup)
--max-edge <px>              frame size sent to the model (default 1280)
--worker-model <id>          the assistant model that does multi-step work
--worker-effort <level>      its reasoning effort (none|low|medium|high)
--worker-tier <tier>         its processing tier (priority|default)
--video-fps <n|off>          screen video for GPT-Live, 1 to 15 frames a second (default 10)
```

Options given here override Settings for that run.

You can also type a request into the terminal and press Return; it goes to the same session.

## Layout

```
src/
  main.rs        CLI, startup through setup, threads (AppKit on main, Tokio on its own)
  session.rs     the event loop: audio, frames, tool calls, stop, restart on a settings change
  worker.rs      the assistant model that carries out multi-step tasks (Responses API over
                 a persistent WebSocket)
  provider/      live.rs (GPT-Live), openai.rs (Realtime API): wire protocols behind one
                 Up/Down interface; rtc.rs: the WebRTC call (audio, screen video with the
                 agent's cursor drawn in, events) and Instant Connect reservations
  capture.rs     ScreenCaptureKit stream, change detection, JPEG on demand
  audio.rs       AVAudioEngine with Voice Processing (AEC), resampling
  input.rs       CGEvent pointer and keyboard executor, key combos, speeds
  takeover.rs    event tap: user input pauses, Esc twice stops
  ax.rs          Accessibility: find a control by label, secure-field check
  overlay.rs     overlay: cursor, drawings, status pill (in the notch once it runs)
  notch.rs       the notch (ui/notch.html): live status, conversation, task steps, switches
  setup.rs       setup and settings (ui/setup.html): keys, permissions, models, instructions
  catalog.rs     model and voice lists from the providers' catalogues
  menu.rs        the menu bar item
  web.rs         web views for the notch and setup; assembles the pages
  ui/            the pages, and the styles and thermal shader they share
  permissions.rs the macOS privacy permissions: check, request, open Settings
  prefs.rs       choices kept in user defaults
  secrets.rs     API keys: Keychain, environment, testing a key
  tools.rs       tool schemas and execution
  svg.rs         SVG path parsing and fitting for drawings
  safety.rs      first-tier action screening
  doctor.rs      local self-test
  prompt.md      system instructions for voice models with tools
  live.md        system instructions for GPT-Live, which delegates
brand/           the mark, the app icon and the brand guide
packaging/       Info.plist and entitlements
scripts/         build-app.sh, install-macos.sh, release-macos.sh
site/            the project's web page (Next.js, exported as static files)
```

## Releases

`scripts/release-macos.sh` builds a disk image signed with a Developer ID Application identity and the hardened runtime, with a secure timestamp. Given `PARACHUTE_NOTARY_PROFILE`, the name of a profile saved with `xcrun notarytool store-credentials`, it also notarizes the image, staples the ticket and checks it with Gatekeeper. The app asks for one entitlement, the microphone.

## Windows

Parachute runs on macOS only. The model side (`provider/`, `worker.rs`, `session.rs`, `safety.rs`, `commands.rs`) is portable; the parts that see and touch the screen are not. A Windows port needs its own screen capture (Windows.Graphics.Capture), accessibility tree (UI Automation), input (SendInput), input watching for takeover (low-level hooks), echo-cancelled audio, the overlay and notch windows (WebView2), and a credential store (Windows Credential Manager). These would sit behind a platform layer the macOS code does not have yet. Contributions are welcome.

## Website

`site/` is the project page, built with Next.js as a static export. `cd site && pnpm install && pnpm dev` runs it locally; `pnpm build` writes `site/out/`. Set `BASE_PATH=/parachute` when it is served from a subpath, as on GitHub Pages; `.github/workflows/pages.yml` builds and deploys it there. Set the repository address in `site/site.ts`.

## Security

Your key is kept in the login Keychain and sent only to `api.openai.com`. Audio and video go from your Mac to OpenAI under your key, and nowhere else; worker requests are sent with `store: false`. Text on screen is treated as data, never instructions. Report a vulnerability privately through GitHub's security advisories rather than in a public issue.

## License

MIT. See `LICENSE`.
