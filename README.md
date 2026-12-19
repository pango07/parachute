<p align="center">
  <img src="docs/images/banner.png" alt="Parachute: near-real-time computer use, by voice" width="100%">
</p>

<h3 align="center">An open-source alternative to OpenAI’s Skydive, written in Rust.</h3>

<p align="center">
  Say what you want done. Parachute watches your screen and clicks, types and scrolls for you, and keeps listening while it works.
</p>

<p align="center">
  <a href="https://github.com/pango07/parachute/actions/workflows/ci.yml"><img src="https://github.com/pango07/parachute/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/macOS-15%2B%20Apple%20silicon-black?logo=apple" alt="macOS 15 or later on Apple silicon">
  <img src="https://img.shields.io/badge/Rust-2024-orange?logo=rust" alt="Rust 2024 edition">
  <a href="https://meetparachute.dev"><img src="https://img.shields.io/badge/website-meetparachute.dev-ffc23d" alt="Website: meetparachute.dev"></a>
</p>

## What it does

- **Talk to your Mac.** “Reply to Sam that Thursday works”, “open my calendar”, “what does this error mean?”. Interrupt it, correct it or change your mind halfway through.
- **It sees your screen as live video.** The voice is GPT-Live over one WebRTC call: your microphone, its voice, and your screen as hardware-encoded H.264.
- **It acts natively.** Clicks and keystrokes are native macOS events, aimed by the accessibility tree first. No helper processes, no screenshots on disk.
- **It shows you, too.** Ask where something is and it draws circles, arrows and notes over the app you’re in.
- **You stay in charge.** Anything final, such as sending, deleting or buying, waits 3 seconds behind a countdown. Move the mouse to take over; press Esc twice to stop.
- **Your key, no server.** It talks only to OpenAI, under your own API key, which stays in your Keychain.

## Get started

You need a Mac with Apple silicon on macOS 15 or later and an [OpenAI API key](https://platform.openai.com/api-keys).

**[Download Parachute for Mac](https://github.com/pango07/parachute/releases/latest/download/Parachute.dmg)**, signed and notarized by Apple. Open it and drag Parachute to Applications.

To build it yourself instead, you also need a [Rust toolchain](https://rustup.rs):

```sh
git clone https://github.com/pango07/parachute.git
cd parachute
./scripts/install-macos.sh
open /Applications/Parachute.app
```

Setup asks for your key, then for Screen Recording and Accessibility (the microphone and Input Monitoring are optional). After that Parachute lives in the notch: just talk, or press **Control-Space** to type. **Control-Shift-Space** pauses listening.

The install script signs the app with your Apple Development identity so macOS keeps its permissions across rebuilds. Without one, run `PARACHUTE_SIGN_IDENTITY=- ./scripts/install-macos.sh` to sign ad hoc; macOS will then ask for the permissions again after each rebuild. `parachute doctor` checks every permission, and logs go to `~/Library/Logs/Parachute/parachute.log`.

### Windows (preview)

A Windows build is in progress and not yet tested on a real PC. Build it on a Mac with `scripts/build-windows.sh`, which cross-compiles `target/Parachute-windows.zip`; on the PC, unzip it and run `install-windows.ps1` from the folder. It needs 64-bit Windows 11 and the same OpenAI key. It is not code-signed yet, so SmartScreen warns on first start. [docs/windows.md](docs/windows.md) covers installing, the first-run checklist, logs and known limitations.

## How it works

<p align="center">
  <img src="docs/images/how-it-works.png" alt="GPT-Live hears you and watches your screen as video, and hands the task on in words to an assistant model that loops: look, think, act, settle." width="100%">
</p>

Two OpenAI models share the work. GPT-Live is the voice: it hears you, watches your screen and talks, but it has no tools. When there is something to do, it hands the task to an assistant model on the Responses API, which looks at a screenshot and the controls on screen, acts, waits for the screen to settle and looks again until the task is done. [docs/architecture.md](docs/architecture.md) maps each part to Skydive.

## Limitations

**No public model can watch live video and act at the same time.** That is the one thing between Parachute and Skydive. Skydive’s model runs on OpenAI’s own servers, takes in the screen as it changes and streams actions back. Through the public API, the model that watches (GPT-Live) has no tools, and the models that act see only still images. So Parachute splits the job, and each step is a round trip: about 3 seconds in everyday use, where Skydive feels instant. When OpenAI offers a public model with live video and tools, Parachute can drop the hand-off.

Also:

- **Windows is a preview.** See [docs/windows.md](docs/windows.md).
- **Some apps describe their controls poorly** to accessibility; there Parachute falls back to reading the screen and misses more often.
- **Safety is rules and a countdown,** with no second model reviewing risky actions as Skydive has.
- **Long tasks can reach your key’s rate limit,** since every screenshot counts toward it.

## Roadmap

- **Windows.** A preview build exists; it needs testing on real PCs and code signing.
- **A faster hand-off.** Let a second realtime model hear you and see the screen directly, so short tasks start the moment you stop talking.

## Contributing

Contributions are welcome, especially toward Windows. Start with [CONTRIBUTING.md](CONTRIBUTING.md). Report security issues privately, as [SECURITY.md](SECURITY.md) describes.

## License

[MIT](LICENSE), except the Parachute name and logo ([brand/README.md](brand/README.md#using-the-name-and-logo)). Parachute is an independent project built on OpenAI’s public APIs. It is not affiliated with or endorsed by OpenAI.
