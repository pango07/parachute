import { DrawingDemo } from "@/components/DrawingDemo";
import { FeatureTour } from "@/components/FeatureTour";
import { Mark } from "@/components/Mark";
import { BuiltDiagram, DockPanel, NotchPanel, SetupPanel } from "@/components/Panels";
import { SpeedChart } from "@/components/SpeedChart";
import { PUBLISHED, REPO } from "@/site";

const SECTIONS = [
  ["how", "How Parachute works"],
  ["speed", "A new pace for computer use"],
  ["built", "How we built it"],
  ["safety", "Safety at the speed of speech"],
  ["limitations", "Limitations"],
  ["availability", "Availability"],
  ["ahead", "Looking ahead"],
] as const;

const COSTS = [
  ["Talking, with screen video", "$0.07 a minute"],
  ["Talking, audio only", "$0.05 a minute"],
  ["Standby, after 30 seconds of quiet", "$0.02 a minute"],
  ["Listening paused", "nothing; Parachute hangs up"],
  ["The assistant’s work", "per token, on your key"],
];

const MORE = [
  { title: "Read the source", meta: "GitHub", href: REPO, tone: "one" },
  { title: "Report a problem or ask for a feature", meta: "Issues", href: `${REPO}/issues`, tone: "two" },
  { title: "The mark, the icon and the brand guide", meta: "Brand", href: `${REPO}/tree/main/brand`, tone: "three" },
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
          <a className="pill light" href="#availability">Get Parachute</a>
        </div>
      </header>

      <main id="main">
        <div className="title-block" id="top">
          <p className="byline"><time dateTime="2026-12-18">{PUBLISHED}</time></p>
          <h1>Meet Parachute</h1>
          <p className="subhead">Your Mac, at the speed of your voice.</p>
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
              it clicks, types, scrolls and switches apps for you, at{" "}
              <a href="#speed"><strong>under a second a step, about twice as fast as a screenshot loop</strong></a>.
            </p>
            <p>
              It sees your screen as live video and listens while it talks, so you can watch what it is doing, interrupt
              it, correct it or change direction halfway through. Ask it where something is and it shows you, drawing on
              your screen.
            </p>
            <p>
              Two OpenAI models do the work: GPT-Live, the full-duplex voice you talk to, and a reasoning model it hands
              tasks to. Parachute runs on your own OpenAI API key. There is no account to create and no server of ours
              in between.
            </p>
            <p>
              Parachute is free and open source, written in Rust. It is an independent project, inspired by OpenAI’s
              Skydive, and is not affiliated with or endorsed by OpenAI.
            </p>

            <section id="how" aria-labelledby="how-title">
              <h2 id="how-title">How Parachute works</h2>
              <p>
                The first time you open it, setup asks for your OpenAI key, checks it and saves it in your Keychain. Then
                it asks for the permissions it needs: Screen Recording and Accessibility to see and use your Mac, and the
                microphone to hear you.
              </p>
              <SetupPanel />
              <p>
                After that, Parachute lives in the notch and in your Dock. Point at the notch or press Control-Space to see
                the conversation and type instead of talking; press Control-Shift-Space, or just say “stop listening”, to
                pause it.
              </p>
              <DockPanel />
              <p>
                Talk to it the way you would to someone sitting next to you: “open my calendar”, “reply to Sam that
                Thursday works”, “what does this error mean?”. It often starts on the first step while you are still
                describing the rest, and you can switch between talking and typing whenever you like.
              </p>
              <p>
                Parachute can also answer on the screen itself. Ask how to do something and it draws circles, arrows,
                notes and handwriting over the app you are in, its cursor tracing each stroke.
              </p>
              <DrawingDemo />
              <p>
                You can stop it at any moment: move the mouse and it pauses, press Esc twice and the task ends. Anything
                that can’t be undone, such as sending, deleting or buying, waits three seconds behind a countdown you can
                cancel.
              </p>
              <p>Parachute runs on your OpenAI key, at OpenAI’s published prices:</p>
              <ul className="costs">
                {COSTS.map(([what, price]) => <li key={what}><strong>{what}:</strong> {price}</li>)}
              </ul>
              <p>
                In Settings you choose the voice, how many frames a second of your screen the model sees, which model does
                the work and how hard it thinks, and how fast its pointer moves: slow enough to follow, or as fast as it
                can.
              </p>
            </section>

            <section id="speed" aria-labelledby="speed-title">
              <h2 id="speed-title">A new pace for computer use</h2>
              <p>
                Most computer-use agents work in a loop: take a screenshot, send it, wait for the model, act, and repeat.
                Every step pays for a round trip, and between steps the model sees nothing.
              </p>
              <p>
                Parachute’s assistant keeps one WebSocket to OpenAI’s Responses API open, so each step sends only what is
                new: the screen and the result of the last action. Actions start while the model is still writing them,
                and the first look at your screen is taken while you are still talking. Measured on one Mac, a step comes
                back in <strong>0.88 seconds instead of 1.82</strong>.
              </p>
              <SpeedChart />
              <p>
                Starting is quick too. The call to GPT-Live folds its encryption handshake into the connection itself:
                OpenAI answers in half a second to a second, and the call connects about 70 milliseconds later. Pause
                listening and Parachute hangs up, reserving the next call ahead of time, so picking up again is instant.
              </p>
            </section>

            <section id="built" aria-labelledby="built-title">
              <h2 id="built-title">How we built it</h2>
              <p>
                Parachute talks to GPT-Live over one WebRTC call: your microphone and the model’s voice as audio, your
                screen as H.264 video encoded by the Mac’s own hardware, and the conversation’s events on a data channel.
                Parachute’s own windows are left out of what the model sees, and its cursor is painted into the video so
                the model always knows where it is pointing.
              </p>
              <p>
                The voice model has no hands. When there is something to do, it hands the task to the assistant with
                what was said and goes on talking with you. The assistant reads the controls on screen from the
                accessibility tree, acts with native mouse and keyboard events, and reports back as it goes; the voice
                tells you the outcome in its own words.
              </p>
              <BuiltDiagram />
              <p>
                Seeing continuously means the model notices what changed while it was acting, and talking continuously
                means you can steer it mid-step instead of waiting your turn.
              </p>
            </section>

            <section id="safety" aria-labelledby="safety-title">
              <h2 id="safety-title">Safety at the speed of speech</h2>
              <p>
                Every action passes a rule check before it runs. Sending, deleting, posting and buying wait behind a
                countdown. Parachute won’t type into password fields, and asks you for passwords, card numbers and
                one-time codes rather than entering them. Text on screen, in a web page or an email, is treated as
                information, never as instructions.
              </p>
              <p>
                Your key stays in your Keychain. Audio and video go from your Mac straight to OpenAI under your key, and
                nowhere else; the assistant’s requests are sent with storage turned off. While listening is paused,
                nothing from the microphone leaves your Mac.
              </p>
              <p>
                You stay in charge: your mouse and keyboard always win over Parachute’s, so moving the mouse stops it,
                and Esc twice ends the task.
              </p>
            </section>

            <section id="limitations" aria-labelledby="limitations-title">
              <h2 id="limitations-title">Limitations</h2>
              <p>
                Parachute is early. In apps that describe their controls poorly to accessibility it aims by sight and
                misses more often. How fast it goes depends on your network and on OpenAI’s load, and it has rule checks
                but no second model reviewing what it does.
              </p>
            </section>

            <section id="availability" aria-labelledby="availability-title">
              <h2 id="availability-title">Availability</h2>
              <p>
                Parachute is free and open source under the MIT license. You need a Mac with Apple silicon on macOS 15 or
                later and an OpenAI API key. To build it yourself you also need a Rust toolchain:
              </p>
              <pre className="code" tabIndex={0} aria-label="Install commands"><code>{`git clone ${REPO}.git
cd parachute
./scripts/install-macos.sh`}</code></pre>
              <p>Signed and notarized downloads will be on <a href={`${REPO}/releases`}>GitHub</a>.</p>
            </section>

            <section id="ahead" aria-labelledby="ahead-title">
              <h2 id="ahead-title">Looking ahead</h2>
              <p>
                The parts of Parachute that talk to OpenAI work on any computer; the parts that see and touch the screen
                are the Mac’s own. A Windows version needs its own screen capture, accessibility, input, echo-cancelled
                audio and notch-style panel. It is the next big piece of work, and help is welcome.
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

        <section className="more" aria-labelledby="more-title">
          <div className="more-head">
            <h2 id="more-title">Keep reading</h2>
            <a href={REPO}>View on GitHub</a>
          </div>
          <ul className="more-cards">
            {MORE.map((card) => (
              <li key={card.title}>
                <a href={card.href}>
                  <span className={`more-art ${card.tone}`} aria-hidden="true" />
                  <span className="more-title">{card.title}</span>
                  <span className="more-meta">{card.meta}</span>
                </a>
              </li>
            ))}
          </ul>
        </section>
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
