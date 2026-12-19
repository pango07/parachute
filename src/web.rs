//! Web views for Parachute's windows (the notch and setup). Each page is told
//! everything through `parachute.receive(message)` and answers with
//! `postMessage` JSON. Messages sent before the page has loaded are held and
//! replayed once it says it is ready.

use base64::Engine;
use serde_json::Value;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::*;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

/// Messages held for a page that has not loaded yet.
const HELD: usize = 400;

/// The scripts for a page, held until it has loaded.
#[derive(Default)]
struct Outbox {
    ready: bool,
    held: Vec<String>,
}

impl Outbox {
    /// The script that delivers `message` now, or `None` if it was held for
    /// later. Level updates are only worth anything live, so they are never held.
    fn send(&mut self, message: &Value) -> Option<String> {
        let script = format!("parachute.receive({message})");
        if self.ready {
            return Some(script);
        }
        if self.held.len() < HELD && message["t"] != "level" {
            self.held.push(script);
        }
        None
    }

    /// The page has loaded: the scripts it missed, in order.
    fn opened(&mut self) -> Vec<String> {
        self.ready = true;
        std::mem::take(&mut self.held)
    }
}

/// A message a page posted, or `None` if it was not JSON.
fn parse(body: &str) -> Option<Value> {
    serde_json::from_str(body).map_err(|e| tracing::warn!("a page sent malformed JSON: {e}")).ok()
}

/// Fills in what every page shares: the common styles and script, the mark
/// and the app icon.
fn assemble(html: &str) -> String {
    let mut page = html
        .replace("/*PARACHUTE_CSS*/", include_str!("ui/common.css"))
        .replace("/*PARACHUTE_JS*/", include_str!("ui/common.js"))
        .replace("<!--MARK-->", include_str!("../brand/mark.svg"));
    if page.contains("{{ICON}}") {
        let icon = base64::engine::general_purpose::STANDARD.encode(include_bytes!("../brand/icon-512.png"));
        page = page.replace("{{ICON}}", &format!("data:image/png;base64,{icon}"));
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CSS: &str = include_str!("ui/common.css");
    const JS: &str = include_str!("ui/common.js");
    const MARK: &str = include_str!("../brand/mark.svg");
    const NOTCH: &str = include_str!("ui/notch.html");
    const SETUP: &str = include_str!("ui/setup.html");

    fn assert_complete(name: &str, page: &str) {
        for placeholder in ["/*PARACHUTE_CSS*/", "/*PARACHUTE_JS*/", "<!--MARK-->", "{{ICON}}"] {
            assert!(!page.contains(placeholder), "{name} still has {placeholder}");
        }
        assert!(page.contains(CSS), "{name} lacks the shared styles");
        assert!(page.contains(JS), "{name} lacks the shared script");
        // The thermal is drawn by a WebGL shader in the shared script.
        assert!(page.contains("THERMAL_FRAGMENT") && page.contains("gl_FragColor"), "{name} does not start the thermal");
        assert!(page.contains("thermal($(\"plume\")"), "{name} does not start the thermal");
        assert!(page.contains("messageHandlers?.parachute"), "{name} cannot post to the app on macOS");
        assert!(page.contains("chrome?.webview"), "{name} cannot post to the app on Windows");
        assert!(page.contains("receive(message)"), "{name} cannot be told anything");
    }

    #[test]
    fn the_notch_page_is_complete_and_carries_the_mark() {
        let page = assemble(NOTCH);
        assert_complete("notch", &page);
        assert!(page.contains(MARK));
        assert!(!page.contains("data:image/png;base64,"), "the notch has no use for the icon");
    }

    #[test]
    fn the_setup_page_is_complete_and_embeds_the_icon() {
        let page = assemble(SETUP);
        assert_complete("setup", &page);
        let icon = base64::engine::general_purpose::STANDARD.encode(include_bytes!("../brand/icon-512.png"));
        assert!(page.contains(&format!("<img src=\"data:image/png;base64,{icon}\"")));
    }

    #[test]
    fn shared_parts_go_where_their_placeholders_are() {
        let page = assemble("<style>/*PARACHUTE_CSS*/</style><script>/*PARACHUTE_JS*/</script><i><!--MARK--></i>");
        assert_eq!(page, format!("<style>{CSS}</style><script>{JS}</script><i>{MARK}</i>"));
    }

    #[test]
    fn a_page_without_placeholders_is_left_as_it_is() {
        assert_eq!(assemble("<p>{{other}}</p>"), "<p>{{other}}</p>");
    }

    #[test]
    fn messages_wait_for_the_page_and_arrive_in_order() {
        let mut outbox = Outbox::default();
        assert_eq!(outbox.send(&json!({"t": "phase", "v": "listening"})), None);
        assert_eq!(outbox.send(&json!({"t": "heard", "text": "hi"})), None);
        assert_eq!(
            outbox.opened(),
            [r#"parachute.receive({"t":"phase","v":"listening"})"#, r#"parachute.receive({"t":"heard","text":"hi"})"#]
        );
        assert_eq!(outbox.send(&json!({"t": "turn"})).as_deref(), Some(r#"parachute.receive({"t":"turn"})"#));
        assert!(outbox.opened().is_empty());
    }

    #[test]
    fn levels_are_dropped_until_the_page_is_ready_and_holding_is_bounded() {
        let mut outbox = Outbox::default();
        outbox.send(&json!({"t": "level", "mic": 0.5, "out": 0.0}));
        for _ in 0..HELD + 10 {
            outbox.send(&json!({"t": "step", "text": "x"}));
        }
        let held = outbox.opened();
        assert_eq!(held.len(), HELD);
        assert!(held.iter().all(|s| !s.contains("level")));
        assert!(outbox.send(&json!({"t": "level", "mic": 0.5, "out": 0.0})).is_some());
    }

    #[test]
    fn malformed_messages_are_rejected() {
        assert_eq!(parse(r#"{"t":"ready"}"#), Some(json!({"t": "ready"})));
        assert_eq!(parse("{not json"), None);
    }
}
