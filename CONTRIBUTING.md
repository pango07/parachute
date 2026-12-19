# Contributing to Parachute

Thanks for helping. Parachute is small enough to read in an afternoon, and most of it is plain Rust talking to macOS.

## Where help is wanted

- **Windows.** The model side (`provider/`, `worker.rs`, `session.rs`, `safety.rs`, `commands.rs`) is portable. A Windows version needs its own screen capture (Windows.Graphics.Capture), accessibility tree (UI Automation), input (SendInput), input watching for takeover (low-level hooks), echo-cancelled audio, the overlay and notch windows (WebView2) and a credential store (Credential Manager). These would sit behind a platform layer the macOS code does not have yet; open an issue to agree on its shape before writing a lot of code.
- **Apps Parachute misses in.** If it clicks the wrong thing, `parachute inspect` shows what it can see in the frontmost app. An issue with that output (with anything private removed) is very useful.
- **Bugs.** Include your macOS version, the models chosen in Settings, and the relevant lines of `~/Library/Logs/Parachute/parachute.log`. The log holds what you asked Parachute to do, so remove anything private first.

## Building and testing

You need macOS 15 or later on Apple silicon and a Rust toolchain.

```sh
cargo build                     # debug build
cargo test                      # unit tests; no key or permissions needed
./scripts/install-macos.sh      # build, sign and install to /Applications
```

Test changes in the installed app, not just with `cargo run`. Screen Recording, Accessibility and the microphone are granted to the signed app, and a binary run from a terminal is checked against the terminal's permissions instead. The install script signs with your Apple Development identity when it finds one; `PARACHUTE_SIGN_IDENTITY=-` signs ad hoc, and macOS then asks for permissions again after every rebuild.

Some commands help while working on one part:

```sh
parachute doctor                 # check every permission and subsystem
parachute inspect                # what Parachute sees in the frontmost app
parachute act 'c "Save"'         # run act commands without a model
parachute task "open Notes"      # one task with the assistant alone, no voice
parachute bench                  # how accurately each locating method hits controls
```

`parachute task` and the app itself call OpenAI with your key and cost money. The `OPENAI_API_KEY` environment variable overrides the Keychain, and `parachute --help` lists the options that override Settings for one run.

## How changes get in

Parachute has one maintainer, [@pango07](https://github.com/pango07), who reviews every pull request and decides what the project takes on. For anything bigger than a fix, open an issue first so we can agree on the approach before you spend time on it.

The `main` branch only changes through reviewed pull requests, and CI must pass. CI on a pull request from a fork waits until the maintainer approves the run, and it never sees the project's secrets. Releases are built only from the maintainer's tags, and each one waits for the maintainer's approval before it can sign anything. `scripts/github-settings.sh` applies these settings to the repository.

## Pull requests

- Keep each pull request to one change, and say what you tested by hand.
- `cargo test` must pass; CI runs it on macOS for every pull request, and builds the website.
- Follow the patterns around the code you change. Comments explain what isn't obvious from the code, not what it does.
- The notch panel lists each step but never what was typed. Keep it that way: it is visible during screen shares.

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

`docs/architecture.md` explains how the parts fit together and how each maps to Skydive.

## The website

`site/` is the project page, built with Next.js as a static export: `cd site && pnpm install && pnpm dev`. Set the repository address in `site/site.ts`.

## Releases

Bump `CFBundleShortVersionString` in `packaging/Info.plist`, then push a matching tag:

```sh
git tag v0.2.0 && git push origin v0.2.0
```

The Release workflow builds the disk image on macOS and attaches it to a GitHub release. Running the workflow by hand only builds the image, as an artifact.

Without signing secrets, the image is signed ad hoc: macOS asks to open it anyway the first time, and asks for permissions again with each version. To sign with a Developer ID and notarize, set these as secrets of the repository's `release` environment, not as repository secrets, so only an approved release run can read them:

| Secret | What it is |
|---|---|
| `MACOS_CERTIFICATE` | The Developer ID Application certificate and its private key, exported from Keychain Access as a .p12 and base64-encoded (`base64 -i Certificates.p12 \| pbcopy`) |
| `MACOS_CERTIFICATE_PASSWORD` | The password chosen when exporting the .p12 |
| `APPLE_ID` | The Apple Account of the developer team |
| `APPLE_TEAM_ID` | The team's ten-character ID |
| `APPLE_APP_PASSWORD` | An app-specific password for that account, made at account.apple.com |

`scripts/release-macos.sh` does the same on your own Mac with the identity in your keychain; given `PARACHUTE_NOTARY_PROFILE`, the name of a profile saved with `xcrun notarytool store-credentials`, it also notarizes the image, staples the ticket and checks it with Gatekeeper.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE). The Parachute name and logo are not part of that license; see [brand/README.md](brand/README.md#using-the-name-and-logo).
