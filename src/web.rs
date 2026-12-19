//! Web views for Parachute's windows (the notch and setup). Each page is told
//! everything through `parachute.receive(message)` and answers with
//! `postMessage` JSON. Messages sent before the page has loaded are held and
//! replayed once it says it is ready.


use base64::Engine;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSEvent, NSResponder, NSView};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSNumber, NSString, ns_string};
use objc2_web_kit::{WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView, WKWebViewConfiguration};
use serde_json::Value;

/// Messages held for a page that has not loaded yet.
const HELD: usize = 400;

type Handler = Box<dyn Fn(&Value)>;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParachuteWebBridge"]
    #[ivars = Handler]
    struct Bridge;

    unsafe impl NSObjectProtocol for Bridge {}

    unsafe impl WKScriptMessageHandler for Bridge {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _controller: &WKUserContentController, message: &WKScriptMessage) {
            let Ok(body) = unsafe { message.body() }.downcast::<NSString>() else { return };
            match serde_json::from_str::<Value>(&body.to_string()) {
                Ok(message) => (self.ivars())(&message),
                Err(e) => tracing::warn!("a page sent malformed JSON: {e}"),
            }
        }
    }
);

define_class!(
    /// Takes the first click even while its window is not key, so a control
    /// responds to the click that hits it rather than the one after.
    #[unsafe(super(WKWebView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParachuteWebView"]
    struct FirstClickWebView;

    impl FirstClickWebView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }
    }
);

/// A page and the messages waiting for it to load.
pub struct Page {
    pub view: Retained<WKWebView>,
    _bridge: Retained<Bridge>,
    ready: bool,
    held: Vec<String>,
}

impl Page {
    /// A transparent web view showing `html`, which calls `on_message` with
    /// every message it posts other than `ready`.
    pub fn new(mtm: MainThreadMarker, frame: CGRect, html: &str, on_message: impl Fn(&Value) + 'static) -> Self {
        let bridge = Bridge::alloc(mtm).set_ivars(Box::new(on_message) as Handler);
        let bridge: Retained<Bridge> = unsafe { msg_send![super(bridge), init] };
        let view = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            config.userContentController().addScriptMessageHandler_name(ProtocolObject::from_ref(&*bridge), ns_string!("parachute"));
            let view: Retained<FirstClickWebView> =
                msg_send![FirstClickWebView::alloc(mtm), initWithFrame: frame, configuration: &*config];
            let view = Retained::into_super(view);
            let _: () = msg_send![&view, setValue: &*NSNumber::new_bool(false), forKey: ns_string!("drawsBackground")];
            view.setInspectable(cfg!(debug_assertions));
            view.loadHTMLString_baseURL(&NSString::from_str(&assemble(html)), None);
            view
        };
        Self { view, _bridge: bridge, ready: false, held: Vec::new() }
    }

    /// Delivers `message` now, or once the page is ready. Level updates are
    /// only worth anything live, so they are never held.
    pub fn send(&mut self, message: &Value) {
        let script = format!("parachute.receive({message})");
        if self.ready {
            evaluate(&self.view, &script);
        } else if self.held.len() < HELD && message["t"] != "level" {
            self.held.push(script);
        }
    }

    /// The page has loaded; deliver what it missed.
    pub fn opened(&mut self) {
        self.ready = true;
        for script in std::mem::take(&mut self.held) {
            evaluate(&self.view, &script);
        }
    }
}

fn evaluate(view: &WKWebView, script: &str) {
    unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(script), None) };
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
        assert!(page.contains("THERMAL_FRAGMENT") && page.contains("gl_FragColor"), "{name} lacks the shader");
        assert!(page.contains("thermal($(\"plume\")"), "{name} does not start the thermal");
        assert!(page.contains("messageHandlers?.parachute"), "{name} cannot post to the app");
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
}
