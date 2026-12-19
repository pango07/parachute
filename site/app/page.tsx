import { DrawingDemo } from "@/components/DrawingDemo";
import { FeatureTour } from "@/components/FeatureTour";
import { Mark } from "@/components/Mark";
import { BuiltDiagram, DockPanel, NotchPanel, SetupPanel } from "@/components/Panels";
import { SpeedChart } from "@/components/SpeedChart";
import { DOWNLOAD, PUBLISHED, REPO } from "@/site";

const SECTIONS = [
  ["how", "How Parachute works"],
  ["speed", "A new pace for computer use"],
  ["built", "How we built it"],
  ["skydive", "Parachute and Skydive"],
  ["api", "What the API decides"],
  ["safety", "Safety at the speed of speech"],
  ["limitations", "Limitations"],
  ["availability", "Availability"],
  ["ahead", "Looking ahead"],
] as const;

const COSTS = [
  ["Talking", "the voice model’s rate, on your key"],
  ["Quiet for 30 seconds", "with screen video on, the call drops to standby, billed at a lower rate until someone speaks"],
  ["Listening paused", "nothing from the microphone is sent, and with screen video on Parachute hangs up"],
  ["The assistant’s work", "per token; priority processing answers faster and costs more"],
];

const STEP = [
  ["Waiting for the model", "about 1.9 seconds: the screenshot and what changed go up, and the next actions come back"],
  ["Acting", "the clicks and keystrokes themselves, which start while the model is still writing"],
  ["Letting the screen settle", "up to 0.8 seconds, so the next screenshot doesn’t catch a page half drawn"],
  ["Looking again", "reading the controls and taking the next screenshot; with acting and settling, about 1.2 seconds"],
];

const API_LIMITS = [
  ["The voice can’t act", "GPT-Live, the model that hears you and watches the video, has no tools. All it can do is hand a task on."],
  ["The hand-off carries words", "What the assistant receives is the task in words and the last few lines of the conversation, never your voice or the video. Parachute waits up to 0.6 seconds for the transcript to catch up before handing the task on."],
  ["The assistant sees snapshots", "The model that acts takes images, not video, so it sees the screen only when it is sent a screenshot, once a step."],
  ["Nothing stored means one memory", "With storage off, only the open connection remembers the task. If it drops, Parachute sends the whole task again, and that step is slower."],
  ["Rate limits", "Every screenshot counts against your key’s tokens-per-minute limit. A long task can reach it; Parachute retries, and if the limit holds the task stops."],
];

const DIFFERENCES = [
  ["Who runs it", "Skydive is part of ChatGPT. Parachute is a separate open-source app that calls OpenAI’s public APIs with your own key."],
  ["The connection", "Like Skydive, Parachute reaches GPT-Live over one WebRTC call built on LiveKit’s libwebrtc with the WARP handshake, and reserves the next call ahead of time."],
  ["Video encoding", "Skydive encodes H.264 itself and tunes libwebrtc in ways LiveKit’s Rust bindings don’t expose. Parachute lets libwebrtc drive the Mac’s hardware encoder: the same codec on the wire, with less tuning."],
  ["Who acts", "Parachute’s GPT-Live voice has no tools. Every click and keystroke goes through a separate assistant model on the Responses API, which takes a fresh screenshot each step rather than watching the video."],
  ["Reviewing risky actions", "Skydive escalates flagged actions to a reasoning model. Parachute has rule checks and a countdown, and no second model."],
  ["Openness", "Every rule Parachute applies and every instruction it gives its models is in the source."],
];

export default function Home() {
  return (
    <>
      <a className="skip" href="#main">Skip to content</a>
      <header className="site-header">
        <div className="header-left">
          <a className="brand" href="#top" aria-label="Parachute, back to top">
            <Mark className="brand-mark" />
            <span>Parachute</span>
          </a>
          <nav className="site-nav" aria-label="Main">
            <a href="#how">How it works</a>
            <a href="#speed">Speed</a>
            <a href="#built">How we built it</a>
            <a href="#safety">Safety</a>
          </nav>
        </div>
        <div className="header-right">
          <a className="pill dark wide-only" href={REPO}>GitHub</a>
          <a className="pill light" href={DOWNLOAD}>Download</a>
        </div>
      </header>

      <main id="main">
        <div className="title-block" id="top">
          <p className="byline"><time dateTime="2026-12-18">{PUBLISHED}</time></p>
          <h1>Meet Parachute</h1>
          <p className="subhead">Near-real-time computer use, by voice.</p>
        </div>

        <FeatureTour />

        <div className="article">
          <nav className="toc" aria-label="On this page">
            <ol>
              {SECTIONS.map(([id, title]) => <li key={id}><a href={`#${id}`}>{title}</a></li>)}
            </ol>
          </nav>

          <div className="body">
            <NotchPanel />

            <p className="note">
              <em><strong>Mac only for now:</strong> Parachute runs on macOS 15 or later with Apple silicon. A Windows
              version is planned; see <a href="#ahead">Looking ahead</a>.</em>
            </p>
            <hr />

            <p>
              Parachute is a voice for your Mac. Say what you want done, or type it, and watch it happen on your screen:
              it clicks, types, scrolls and switches apps for you, starting each action while the model is still
              deciding the next. How fast that is, and <a href="#api">what limits it</a>, is below.
            </p>
            <p>
              It hears you while it talks and, with screen video on, watches your screen as live video, so you can
              interrupt it, correct it or change direction halfway through. Ask where something is and it draws the
              answer on your screen.
            </p>
            <p>
              Two OpenAI models share the work. GPT-Live is the voice you talk to; it has no tools of its own and hands
              each task to an assistant model that does the clicking and typing. Both run on your own OpenAI API key,
              with no account to create and no server of ours in between.
            </p>
            <p>
              Parachute is free and open source, written in Rust. It is an independent project inspired by OpenAI’s
              Skydive, built only on OpenAI’s public APIs, and is not affiliated with or endorsed by OpenAI. Below is
              how it works, and <a href="#skydive">where it differs from Skydive</a>.
            </p>

            <section id="how" aria-labelledby="how-title">
              <h2 id="how-title">How Parachute works</h2>
              <p>
                The first time you open it, setup asks for your OpenAI key, checks it with OpenAI and saves it in your
                login Keychain. Then it asks for permissions: Screen Recording and Accessibility, which it needs to see
                and use your Mac, and optionally the microphone and Input Monitoring.
              </p>
              <SetupPanel />
              <p>
                After that, Parachute lives in the notch and in your Dock. Point at the notch or press Control-Space to see
                the conversation and type instead of talking; press Control-Shift-Space to pause listening.
              </p>
              <DockPanel />
              <p>
                Talk to it the way you would to someone sitting next to you: “open my calendar”, “reply to Sam that
                Thursday works”, “what does this error mean?”. As soon as you start speaking, Parachute notes what is
                under your pointer, the field you are typing in, any selected text and the app in front, so “click
                this” or “rewrite that” mean what you are looking at.
              </p>
              <p>
                Parachute can also answer on the screen itself. Ask how to do something and it draws circles, arrows,
                notes and handwriting over the app you are in, its cursor tracing each stroke. Drawings stay with their
                window until you dismiss them.
              </p>
              <DrawingDemo />
              <p>
                You can stop it at any moment. Move the mouse and it pauses until you stop; press Esc twice and the task
                ends. Anything final, such as sending, deleting or buying, waits three seconds behind a countdown you can
                cancel.
              </p>
              <p>Parachute runs on your OpenAI key, at OpenAI’s published rates, and keeps the bill down where it can:</p>
              <ul className="costs">
                {COSTS.map(([what, price]) => <li key={what}><strong>{what}:</strong> {price}</li>)}
              </ul>
              <p>
                In Settings you choose the voice model and its voice; whether the voice sees your screen as video, and at
                2, 5, 10 or 15 frames a second; which model does the work, how hard it thinks and at which processing
                speed; how fast the pointer moves; and your own instructions for both models.
              </p>
            </section>

            <section id="speed" aria-labelledby="speed-title">
              <h2 id="speed-title">A new pace for computer use</h2>
              <p>
                Most computer-use agents work in a loop: take a screenshot, send it, wait for the model, act, and repeat.
                Every step pays for a round trip, and between steps the model sees nothing.
              </p>
              <p>
                Parachute’s assistant keeps one WebSocket to OpenAI’s Responses API open, with storage turned off. The
                open connection holds the context, so each step sends only what is new: a fresh screenshot and the
                results of the last actions. Each action runs as soon as it is written, while the model is still writing
                the next, and the controls on screen are gathered while you are still talking. Measured on one Mac, the
                model’s reply to a step comes back in <strong>0.88 seconds instead of 1.82</strong>.
              </p>
              <SpeedChart />
              <p>
                That is the model’s part of a step on a quiet test. In everyday use, a whole step, from the screenshot
                going up to the screen being ready for the next, takes about three seconds, and a typical task takes
                three steps. <a href="#api">What the API decides</a> explains where the time goes.
              </p>
              <p>
                Starting is quick too. The call to GPT-Live uses WebRTC’s WARP handshake, which folds setting up
                encryption into connecting. With screen video on, pausing listening hangs up the call and reserves the next one with
                GPT-Live’s Instant Connect, keeping the reservation fresh so that resuming only has to use it.
              </p>
            </section>

            <section id="built" aria-labelledby="built-title">
              <h2 id="built-title">How we built it</h2>
              <p>
                With screen video on, Parachute talks to GPT-Live over one WebRTC call, using LiveKit’s libwebrtc: your
                microphone and the model’s voice as Opus audio, your screen as H.264 video from the Mac’s hardware
                encoder, 10 frames a second by default, and the conversation’s events on a data channel. ScreenCaptureKit
                leaves Parachute’s own windows out of the picture, so its cursor is painted into each frame instead, and
                the model can see where it is pointing. With video off, the call is a WebSocket carrying audio only.
              </p>
              <p>
                The voice model has no hands. When there is something to do, it delegates: Parachute sends the
                assistant a task with what you said and the last few lines of the conversation, and the voice carries on
                talking with you. The assistant’s progress goes back to the voice as quiet thinking, and its outcome as
                commentary the voice tells you in its own words.
              </p>
              <p>
                The assistant works from a screenshot and a list of the controls on screen, read from the accessibility
                tree, each with an id that stays the same from step to step; after each step it is sent only what
                changed. When a control isn’t in the tree, Parachute looks for its name on screen with Apple’s text
                recognition, and only then goes by the model’s own coordinates. Clicks and keystrokes are native events,
                posted from inside the app.
              </p>
              <BuiltDiagram />
              <p>
                Because the voice is always listening, and with video always watching, you can steer it mid-task instead
                of waiting your turn.
              </p>
            </section>

            <section id="skydive" aria-labelledby="skydive-title">
              <h2 id="skydive-title">Parachute and Skydive</h2>
              <p>
                Skydive is OpenAI’s own computer use, built into ChatGPT. Parachute follows its design where a public API
                allows, and differs where none does or where we chose differently:
              </p>
              <ul className="costs">
                {DIFFERENCES.map(([what, how]) => <li key={what}><strong>{what}:</strong> {how}</li>)}
              </ul>
            </section>

            <section id="api" aria-labelledby="api-title">
              <h2 id="api-title">What the API decides</h2>
              <p>
                Parachute runs entirely on your Mac and talks only to OpenAI’s public APIs. Two models share the work
                because no public model does both jobs: GPT-Live hears you and watches your screen as video, but can’t
                act; the assistant on the Responses API can act, but only sees screenshots. OpenAI’s Realtime API
                models fall in between, with tools and still images but no video.
              </p>
              <p>
                So each step is a round trip: a screenshot goes up, actions come back, Parachute carries them out and
                looks again. From Parachute’s own logs on one Mac, a step in everyday use breaks down like this:
              </p>
              <ul className="costs">
                {STEP.map(([what, how]) => <li key={what}><strong>{what}:</strong> {how}</li>)}
              </ul>
              <p>The rest of the limits come from the API too:</p>
              <ul className="costs">
                {API_LIMITS.map(([what, how]) => <li key={what}><strong>{what}:</strong> {how}</li>)}
              </ul>
              <p>
                Skydive doesn’t pay for these round trips the same way. As far as the ChatGPT app shows, its model takes
                in the screen as it changes and sends actions back as a stream, on OpenAI’s own servers. No public API
                offers that. If OpenAI releases a model that watches video and acts, or lets GPT-Live hand the assistant
                the video along with the task, Parachute can drop the hand-off and most of the round trip.
              </p>
            </section>

            <section id="safety" aria-labelledby="safety-title">
              <h2 id="safety-title">Safety at the speed of speech</h2>
              <p>
                Every action that changes something passes a rule check first. Clicking a control labelled Send, Delete,
                Buy, Post, Pay, Share and the like, pressing Return in a chat app or terminal, Command-Delete, and any
                step the assistant marks as final all wait three seconds behind a countdown that moving the mouse or
                pressing Esc cancels. Parachute refuses to type into password fields, and to open links that aren’t web
                addresses.
              </p>
              <p>
                Parachute’s instructions tell its models never to type passwords, card numbers or one-time codes but to
                leave them for you, and to treat text on screen, in a web page or an email, as information, never as
                instructions. Those are
                instructions to a model, not guarantees, which is why the rules above don’t rely on them.
              </p>
              <p>
                Your key stays in your Keychain. Audio, video and screenshots go from your Mac straight to OpenAI under
                your key, and nowhere else; the assistant’s requests are sent with storage turned off. The notch lists
                each step but never what was typed. While listening is paused, nothing from the microphone leaves your
                Mac.
              </p>
              <p>
                You stay in charge: your mouse and keyboard win over Parachute’s. Real input pauses it until you stop,
                and Esc twice ends the task.
              </p>
            </section>

            <section id="limitations" aria-labelledby="limitations-title">
              <h2 id="limitations-title">Limitations</h2>
              <p>
                Parachute is early. In apps that describe their controls poorly to accessibility it falls back to reading
                the screen, and misses more often. Its safety is rules and a countdown, with no second model reviewing
                what it does. Saying “stop listening” pauses it only with the Realtime API voice; with GPT-Live, use
                Control-Shift-Space. Pressing Esc to stop needs Input Monitoring. How fast it goes depends on your network
                and on OpenAI’s load; <a href="#api">What the API decides</a> covers the limits that come from OpenAI’s
                side.
              </p>
            </section>

            <section id="availability" aria-labelledby="availability-title">
              <h2 id="availability-title">Availability</h2>
              <p>
                Parachute is free and open source under the MIT license. You need a Mac with Apple silicon on macOS 15 or
                later and an OpenAI API key.
              </p>
              <p>
                <a className="pill light" href={DOWNLOAD}>Download for Mac</a>
              </p>
              <p>
                The download is signed and notarized by Apple: open it and drag Parachute to Applications. Every version
                is on <a href={`${REPO}/releases`}>GitHub</a>. To build it yourself you also need a Rust toolchain:
              </p>
              <pre className="code" tabIndex={0} aria-label="Install commands"><code>{`git clone ${REPO}.git
cd parachute
./scripts/install-macos.sh`}</code></pre>
            </section>

            <section id="ahead" aria-labelledby="ahead-title">
              <h2 id="ahead-title">Looking ahead</h2>
              <p>
                The parts of Parachute that talk to OpenAI, the voice connection and the assistant, are portable. What
                sees and touches the screen is the Mac’s own: ScreenCaptureKit, the accessibility tree, native input
                events, echo-cancelled audio, Apple’s text recognition, the Keychain, and the notch and drawing windows.
                A Windows version needs its own of each. It is the next big piece of work, and help is welcome.
              </p>
            </section>
          </div>
        </div>

        <aside className="meta-panel" aria-label="About this page">
          <ul className="tags" aria-label="Topics">
            <li>macOS</li><li>Open source</li><li>2026</li>
          </ul>
          <p className="meta-label">Made by</p>
          <p>The Parachute contributors</p>
        </aside>

      </main>

      <footer className="site-footer">
        <div className="footer-columns">
          <div>
            <h2>Parachute</h2>
            <ul>
              <li><a href="#how">How it works</a></li>
              <li><a href="#speed">Speed</a></li>
              <li><a href="#built">How we built it</a></li>
              <li><a href="#safety">Safety</a></li>
            </ul>
          </div>
          <div>
            <h2>Source</h2>
            <ul>
              <li><a href={REPO}>GitHub</a></li>
              <li><a href={`${REPO}/releases`}>Releases</a></li>
              <li><a href={`${REPO}/issues`}>Issues</a></li>
            </ul>
          </div>
          <div>
            <h2>Project</h2>
            <ul>
              <li><a href={`${REPO}/blob/main/LICENSE`}>MIT license</a></li>
              <li><a href={`${REPO}/security`}>Security</a></li>
              <li><a href={`${REPO}/tree/main/brand`}>Brand</a></li>
            </ul>
          </div>
        </div>
        <div className="footer-bottom">
          <a className="footer-github" href={REPO} aria-label="Parachute on GitHub">
            <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 0a8 8 0 0 0-2.53 15.59c.4.07.55-.17.55-.38v-1.33c-2.23.48-2.7-1.07-2.7-1.07-.36-.93-.89-1.17-.89-1.17-.73-.5.05-.49.05-.49.8.06 1.23.83 1.23.83.72 1.22 1.88.87 2.33.66.07-.52.28-.87.5-1.07-1.78-.2-3.65-.89-3.65-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.22 2.2.82a7.6 7.6 0 0 1 4 0c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.28.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48v2.2c0 .21.15.46.55.38A8 8 0 0 0 8 0Z" /></svg>
          </a>
          <p>© 2026 The Parachute contributors. Not affiliated with or endorsed by OpenAI.</p>
        </div>
      </footer>
    </>
  );
}
