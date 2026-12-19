# Parachute on Windows

The Windows version is a preview: it builds, but it has not yet been run on a
real PC. This page covers building it, installing it, a checklist for the
first run, collecting logs and what is known not to work.

You need 64-bit Windows 11 (Windows 10 may work but is untested), the
Microsoft Edge WebView2 Runtime, which Windows 11 already has, and an
[OpenAI API key](https://platform.openai.com/api-keys). A microphone is
optional: you can type requests instead.

## Build it (on the Mac)

```sh
scripts/build-windows.sh
```

This cross-compiles a release `parachute.exe` with
[cargo-xwin](https://github.com/rust-cross/cargo-xwin) and packages it as
`target/Parachute-windows.zip`, with the installer, these notes and the
license. It needs `cargo install --locked cargo-xwin`,
`rustup target add x86_64-pc-windows-msvc` and `brew install llvm`; the first
run also downloads the Windows SDK and libwebrtc.

The exe needs no DLLs beside it and no Visual C++ redistributable. libwebrtc
is linked statically and built against the static C runtime, so
`.cargo/config.toml` links Parachute against the static runtime too, and the
build script checks that the exe imports no Visual C++ runtime DLL. If a
dependency's build ever leaves a DLL beside the exe, the script packages it.

## Install it (on the PC)

1. Copy `Parachute-windows.zip` to the PC. If it came from a download or an
   email, right-click it, choose **Properties**, tick **Unblock** and click OK
   before you extract it, so Windows does not block the installer.
2. Extract it, open PowerShell in the extracted `Parachute-windows` folder and run:

   ```powershell
   powershell -ExecutionPolicy Bypass -File .\install-windows.ps1
   ```

   It copies Parachute to `%LOCALAPPDATA%\Programs\Parachute`, adds
   **Parachute** to the Start menu, checks for the WebView2 Runtime (and says
   where to get it if it is missing), offers to save your API key, and offers
   to start Parachute. The key is typed at a hidden prompt and handed to
   `parachute.exe auth` on its standard input, so it is never written to disk
   or to a command line. Run the installer again to update; it quits a
   running copy first.

### SmartScreen

Parachute is not code-signed yet, so the first time it starts Windows may say
**Windows protected your PC**. Click **More info**, then **Run anyway**.
Microsoft Defender may also scan it for a moment. Signing with Azure Trusted
Signing is the planned fix; until then each new build may show the warning
again.

### Where things are kept

| What | Where |
| --- | --- |
| The app | `%LOCALAPPDATA%\Programs\Parachute\parachute.exe` |
| Start menu shortcut | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Parachute.lnk` |
| Settings | `%APPDATA%\Parachute\prefs.json` (no secrets) |
| API key | Credential Manager → Windows Credentials → Generic Credentials → `Parachute/OpenAI` |

An `OPENAI_API_KEY` environment variable, if set, is used instead of the saved
key, as on macOS. `parachute.exe auth` saves a key typed or piped on its
standard input.

To uninstall, quit Parachute, delete the app folder and the shortcut, delete
`%APPDATA%\Parachute`, and remove the key in Credential Manager (or run
`cmdkey /delete:Parachute/OpenAI`).

## Permissions

Windows asks for no permission to see the screen, read controls (through UI
Automation) or notice your own mouse and keys, so setup shows those as
allowed. The microphone is the one that can be off. It needs all three
switches in **Settings → Privacy & security → Microphone**: **Microphone
access**, **Let apps access your microphone** and **Let desktop apps access
your microphone**. When one is off, setup's **Allow** opens that page.

## Keys

The assistant writes Windows key names: `ctrl`, `alt`, `shift` and `win`, as
in `k ctrl+t` or `k win+e`. `win` alone opens the Start menu, which is how it
opens an app it cannot find otherwise. macOS names are accepted too: `cmd`
presses Ctrl and `opt` presses Alt.

## First-run checklist

Work through these on the PC and note anything that fails, with the log
(see below).

**Install**

- [ ] The zip extracts and `install-windows.ps1` runs without errors.
- [ ] `%LOCALAPPDATA%\Programs\Parachute` holds `parachute.exe`.
- [ ] **Parachute** is in the Start menu and starts from there, after the SmartScreen prompt if one appears.
- [ ] The installer reports the WebView2 Runtime as installed.
- [ ] The key prompt hides what you type, and the key then shows in Credential Manager as `Parachute/OpenAI`.
- [ ] `%APPDATA%\Parachute\prefs.json`, once it exists, has no key in it.
- [ ] Running the installer again while Parachute runs quits it and replaces it.

**Doctor**

- [ ] `& "$env:LOCALAPPDATA\Programs\Parachute\parachute.exe" doctor 2>&1 | ForEach-Object { "$_" }` prints `ok` for every check and exits with 0 (`$LASTEXITCODE`).
- [ ] The frame it saves, `%TEMP%\parachute-doctor.jpg`, shows the screen without the overlay's pill and box.

**Setup and permissions**

- [ ] Setup opens on first start, accepts and tests the key, and shows Screen, Accessibility and Input as allowed.
- [ ] Turn off **Let desktop apps access your microphone**: within a few seconds setup shows the microphone as not allowed, and **Allow** opens the Microphone privacy page. Turn it back on and setup shows it allowed.
- [ ] With the switch off, `doctor` reports microphone access as blocked.

**Microphone and echo**

- [ ] It hears a spoken request and answers.
- [ ] On speakers, without headphones, a long reply does not make it hear itself or interrupt itself.
- [ ] Speaking over a reply interrupts it.
- [ ] Pausing listening (**Ctrl+Shift+Space**, or asking it to pause) stops it hearing you, and turning it back on works.

**Screen capture**

- [ ] It describes what is on screen correctly.
- [ ] At display scaling of 100%, 125% and 150%, clicks land where they should.
- [ ] Drawings and the panel never appear in what the model sees.

**Clicking and typing in apps**

- [ ] Notepad: "open Notepad and write a shopping list". It opens Notepad (by `o Notepad` or the Start menu) and types into it.
- [ ] Notepad: "save it to the desktop as list.txt". The save dialog is driven by keys and clicks.
- [ ] Edge: "search the web for the weather in Lisbon". It opens the page, clicks a result and scrolls.
- [ ] Edge: a form field, a link by name (`c "…"`) and a right-click menu.
- [ ] File Explorer: "open my Downloads folder", then "make a new folder called Test" and "rename it to Parachute test".
- [ ] File Explorer: double-click to open a file, and drag a file into another folder.
- [ ] The Settings app: "turn on dark mode" or another switch.
- [ ] A `!` action (sending, deleting) waits behind the countdown and can be cancelled.
- [ ] Moving the mouse during a task takes over; Esc twice stops the task.

**Overlay**

- [ ] "Where is the Start button?" draws a box or an arrow with a note on it.
- [ ] Circle, highlight, `write` in cursive and a `path` picture all draw where expected, and `clear` removes them.
- [ ] Clicks pass through drawings to the app underneath.
- [ ] Drawings sit above every window, including a full-screen browser.

**Panel**

- [ ] The panel appears at the top of the screen and shows listening, working and done.
- [ ] **Ctrl+Space** opens it for typing, and a typed request runs.
- [ ] Task progress and the result show in it.

**Tray**

- [ ] Parachute's icon is in the notification area, and its menu opens Settings and quits.
- [ ] After quitting, no `parachute.exe` is left in Task Manager.

**Settings**

- [ ] Settings opens from the tray and the panel.
- [ ] Changing the voice, the models, the speed, video and custom instructions restarts the session with the change.
- [ ] The changes, and whether replies are spoken, are still there after quitting and restarting.

**Tasks**

- [ ] A typed task completes.
- [ ] A spoken multi-step task completes, with progress spoken now and then.
- [ ] A follow-up ("now the next one") builds on the last task.
- [ ] A task that needs a password stops and asks you to type it.

## Logs

Run Parachute from PowerShell to see its log as it runs, with more detail if
needed:

```powershell
$env:RUST_LOG = 'parachute=debug'
& "$env:LOCALAPPDATA\Programs\Parachute\parachute.exe" 2>&1 | ForEach-Object { "$_" }
```

Started from the Start menu, it writes `parachute.log` instead. This finds it:

```powershell
Get-ChildItem $env:LOCALAPPDATA, $env:APPDATA, $env:USERPROFILE -Recurse -Depth 4 -Filter parachute.log -ErrorAction SilentlyContinue
```

`parachute.exe doctor` (above) is the quickest report to send with a bug.
Logs never contain the API key, but they do contain what you asked for and
the names of controls on screen, so read them before sharing.

## Known limitations

- **Unsigned.** SmartScreen warns on first start, as described above.
- **Windows with administrator rights can't be controlled.** Windows stops an
  ordinary app from sending clicks and keys to an elevated one, so Parachute
  cannot use apps run as administrator, UAC prompts, the sign-in screen or
  Ctrl+Alt+Del. Running Parachute itself as administrator lifts the first
  limit, at the cost of giving it that much power.
- **The primary display only,** as on macOS.
- **x64 only.** Windows on Arm runs the x64 build under emulation, untested.
- **No entry in Apps & features** and no automatic updates: run a new
  installer to update and uninstall by hand, as above.
- **The microphone check reads the Privacy settings switches.** A microphone
  blocked by group policy or by the device's own driver shows as allowed.
  `doctor`'s microphone check prints the level it hears; an RMS level of 0
  means no sound is coming through.
- **Echo cancellation varies with the hardware.** Headphones avoid it
  entirely.
