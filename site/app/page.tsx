import { Filmstrip } from "@/components/Filmstrip";
import { HeroScene } from "@/components/HeroScene";
import { Mark } from "@/components/Mark";
import { ShareButton } from "@/components/ShareButton";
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
  ["On standby, after 30 seconds of quiet", "$0.02 a minute"],
  ["Listening paused", "Nothing: Parachute hangs up"],
  ["The assistant’s work", "Per token, on your key"],
];

export default function Home() {
  return (
    <>
      <a className="skip" href="#main">Skip to content</a>
      <header className="site-header">
        <a className="brand" href="#top" aria-label="Parachute, back to top">
          <Mark className="brand-mark" />
          <span>Parachute</span>
        </a>
        <nav className="site-nav" aria-label="Main">
          <a className="wide-only" href="#how">How it works</a>
          <a className="wide-only" href="#speed">Speed</a>
          <a className="wide-only" href="#safety">Safety</a>
          <a className="wide-only" href={REPO}>Source</a>
          <a className="button" href="#availability">Get Parachute</a>
        </nav>
      </header>

      <main id="main">
        <div className="title-block" id="top">
          <p className="byline">Parachute <span aria-hidden="true">·</span> <time dateTime="2026-12-18">{PUBLISHED}</time></p>
          <h1>Meet Parachute</h1>
          <p className="subhead">A voice that works your Mac while you talk to it.</p>
          <div className="chips">
            <a className="chip dark" href="#availability">Use your Mac by voice</a>
            <ShareButton />
          </div>
        </div>

        <HeroScene />

        <div className="article">
          <nav className="toc" aria-label="On this page">
            <ol>
              {SECTIONS.map(([id, title]) => <li key={id}><a href={`#${id}`}>{title}</a></li>)}
            </ol>
          </nav>

          <div className="body">
            <p className="lede">
              Parachute is a voice for your Mac. Say what you want done and it does it on your screen, clicking, typing,
              scrolling and switching apps, while you watch or keep talking.
            </p>
            <p>
              It listens and speaks at the same time, so you can interrupt it, correct it or add to a request halfway
              through. Take the mouse and it stops; press Esc twice and the task ends.
            </p>
            <p>
              It is quick because it never stops to take a screenshot and wait. Your screen streams to the model as live
              video, and the assistant doing the work keeps one connection open, so each step takes{" "}
              <a href="#speed"><strong>under a second, about twice as fast</strong></a> as starting a new request every
              time.
            </p>
            <p>
              Two OpenAI models do the work: GPT-Live, the full-duplex voice you talk to, and a reasoning model it hands
              tasks to. Parachute runs on your own OpenAI API key. There is no account to create and no server of ours
              in between.
            </p>
            <p>
              Parachute is open source, written in Rust, and runs on macOS 15 or later. It is an independent alternative
              to OpenAI’s Skydive, and is not affiliated with or endorsed by OpenAI.
            </p>
            <p><a className="more" href={REPO}>Read the source on GitHub</a></p>

            <section id="how" aria-labelledby="how-title">
              <h2 id="how-title">How Parachute works</h2>
              <p>
                The first time you open it, setup asks for your OpenAI key, checks it with OpenAI and saves it in your
                Keychain. Then it asks for the permissions it needs: Screen Recording and Accessibility to see and use
                your Mac, and the microphone to hear you.
              </p>
              <figure className="figure">
                <div className="notch-figure" aria-hidden="true">
                  <div className="island tone-sky" data-mode="peek">
                    <i className="shoulder left" /><i className="shoulder right" />
                    <div className="island-bar">
                      <Mark className="island-mark" />
                      <span className="meter">
                        {["5px", "12px", "9px", "13px", "6px"].map((h, i) => <i key={i} style={{ "--h": h } as React.CSSProperties} />)}
                      </span>
                    </div>
                    <div className="peek"><div className="peek-inner"><span className="dot" /><p className="peek-text">Reply to Sam that Thursday works.</p></div></div>
                  </div>
                </div>
                <figcaption>Parachute lives in the notch. Blue is you; yellow is Parachute.</figcaption>
              </figure>
              <p>
                After that, Parachute lives in the notch. Point at it, or press Control-Space, to see the conversation
                and type a request instead of saying it. The ⋯ menu pauses listening and opens Settings.
              </p>
              <p>
                Talk to it the way you would to someone sitting next to you: “open my calendar”, “reply to Sam that
                Thursday works”, “what does this error mean?”. Ask where something is and it shows you, drawing circles,
                arrows, notes and handwriting on your screen, its yellow cursor tracing each stroke.
              </p>
              <p>
                While it works, the notch shows each step. Anything that can’t be undone, such as sending, deleting or
                buying, waits three seconds behind a countdown you can cancel. Move the mouse and it pauses.
              </p>
              <p>What it costs, at OpenAI’s published prices:</p>
              <ul className="costs">
                {COSTS.map(([what, price]) => <li key={what}><span>{what}</span><span>{price}</span></li>)}
              </ul>
              <p>
                In Settings you choose the voice, how many frames a second of your screen the model sees (2 to 15, or
                none), which model does the work and how hard it thinks, and how fast its pointer moves: Deliberate,
                Balanced or Fast.
              </p>
            </section>

            <section id="speed" aria-labelledby="speed-title">
              <h2 id="speed-title">A new pace for computer use</h2>
              <p>
                Most computer-use agents work in a loop: take a screenshot, send it, wait for the model, act, repeat.
                Every step pays for a round trip, and between steps the model sees nothing.
              </p>
              <p>
                Parachute’s assistant works over a single WebSocket to OpenAI’s Responses API, opened before you finish
                speaking. The connection holds the conversation in memory, so each step sends only what is new: the
                screen and the result of the last action. Actions start running while the model is still writing them.
              </p>
              <SpeedChart />
              <p>
                Getting started is quick too. The call to GPT-Live uses WARP, which folds the encryption handshake into
                the connection itself: OpenAI answers in half a second to a second, and the call connects about 70
                milliseconds later. Pause listening and Parachute hangs up, reserving the next call with Instant
                Connect, so listening again needs no new request.
              </p>
            </section>

            <section id="built" aria-labelledby="built-title">
              <h2 id="built-title">How we built it</h2>
              <p>
                Parachute talks to GPT-Live over one WebRTC call: your microphone and the model’s voice as Opus audio,
                your screen as H.264 video encoded by the Mac’s own hardware, and the conversation’s events on a data
                channel. Screen frames come from ScreenCaptureKit, with Parachute’s own windows left out.
              </p>
              <p>
                The voice model has no hands. When there is something to do, it hands the task to the assistant along
                with what was said, and goes on talking with you. The assistant reads the controls on screen from the
                accessibility tree, acts with native mouse and keyboard events, and reports back as it goes; the voice
                tells you the outcome in its own words.
              </p>
              <p>
                Because Parachute’s cursor is drawn in a window the capture leaves out, it is painted into the video as
                well, so the model always sees where it is pointing.
              </p>
              <Filmstrip />
            </section>

            <section id="safety" aria-labelledby="safety-title">
              <h2 id="safety-title">Safety at the speed of speech</h2>
              <p>
                Every action passes a rule check before it runs. Sending, deleting, posting and buying wait behind a
                countdown; Parachute won’t type into password fields, and asks you for passwords, card numbers and
                one-time codes rather than entering them. Text on screen, in a web page or an email, is treated as
                information, never as instructions.
              </p>
              <p>
                Your key stays in your Keychain. Audio and video go from your Mac straight to OpenAI under your key, and
                nowhere else. The assistant’s requests are sent with storage turned off, and while listening is paused,
                nothing from the microphone leaves your Mac.
              </p>
              <p>
                You can always take over: move the mouse and Parachute stops to ask whether to go on, press Esc twice to
                end the task, or say “stop”.
              </p>
            </section>

            <section id="limitations" aria-labelledby="limitations-title">
              <h2 id="limitations-title">Limitations</h2>
              <p>
                Parachute is early. It runs on macOS only. In apps that describe their controls poorly to accessibility,
                it aims by sight and misses more often. How fast it goes depends on your network and on OpenAI’s load,
                and it has rule checks but no second model reviewing what it does.
              </p>
            </section>

            <section id="availability" aria-labelledby="availability-title">
              <h2 id="availability-title">Availability</h2>
              <p>
                Parachute is free and open source. You need a Mac with Apple silicon on macOS 15 or later, an OpenAI
                API key, and, to build it yourself, a Rust toolchain:
              </p>
              <pre className="code" tabIndex={0} aria-label="Install commands"><code>{`git clone ${REPO}.git
cd parachute
./scripts/install-macos.sh
open /Applications/Parachute.app`}</code></pre>
              <p>
                Signed and notarized releases are published on <a href={`${REPO}/releases`}>GitHub</a> when available.
              </p>
            </section>

            <section id="ahead" aria-labelledby="ahead-title">
              <h2 id="ahead-title">Looking ahead</h2>
              <p>
                The parts of Parachute that talk to OpenAI work anywhere; the parts that see and touch the screen are the
                Mac’s own. Windows needs its own versions of those: screen capture, accessibility, input and echo
                cancellation. It is the next big piece of work, and help is welcome.
              </p>
            </section>

            <ul className="tags" aria-label="Topics">
              <li>macOS</li><li>Open source</li><li>Rust</li>
            </ul>
          </div>
        </div>
      </main>

      <footer className="site-footer">
        <div className="footer-columns">
          <div>
            <a className="brand" href="#top"><Mark className="brand-mark" /><span>Parachute</span></a>
          </div>
          <div>
            <h2>Parachute</h2>
            <ul>
              <li><a href="#how">How it works</a></li>
              <li><a href="#speed">Speed</a></li>
              <li><a href="#safety">Safety</a></li>
            </ul>
          </div>
          <div>
            <h2>Source</h2>
            <ul>
              <li><a href={REPO}>GitHub</a></li>
              <li><a href={`${REPO}/issues`}>Report a problem</a></li>
              <li><a href={`${REPO}/blob/main/LICENSE`}>License</a></li>
            </ul>
          </div>
        </div>
        <p className="legal">
          Parachute is an independent open-source project. It is not affiliated with or endorsed by OpenAI. OpenAI,
          GPT-Live and Skydive are OpenAI’s.
        </p>
      </footer>
    </>
  );
}
