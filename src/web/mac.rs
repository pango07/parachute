//! macOS: pages in WKWebViews, posting through a script message handler.

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSEvent, NSResponder, NSView};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSNumber, NSString, ns_string};
use objc2_web_kit::{WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView, WKWebViewConfiguration};
use serde_json::Value;

use super::{Outbox, assemble, parse};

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
            if let Some(message) = parse(&body.to_string()) {
                (self.ivars())(&message);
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
    outbox: Outbox,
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
        Self { view, _bridge: bridge, outbox: Outbox::default() }
    }

    /// Delivers `message` now, or once the page is ready. Level updates are
    /// only worth anything live, so they are never held.
    pub fn send(&mut self, message: &Value) {
        if let Some(script) = self.outbox.send(message) {
            evaluate(&self.view, &script);
        }
    }

    /// The page has loaded; deliver what it missed.
    pub fn opened(&mut self) {
        for script in self.outbox.opened() {
            evaluate(&self.view, &script);
        }
    }
}

fn evaluate(view: &WKWebView, script: &str) {
    unsafe { view.evaluateJavaScript_completionHandler(&NSString::from_str(script), None) };
}
