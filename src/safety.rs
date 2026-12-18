//! First-tier action screening. Runs synchronously before every action: cheap
//! rules that either let it through, hold it behind a cancellable countdown,
//! or refuse it outright.

use serde_json::Value;

use crate::input::KeyCombo;

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Confirm(String),
    Block(String),
}

const COMMIT_WORDS: &[&str] = &[
    "send", "post", "publish", "submit", "delete", "remove", "trash", "erase", "pay", "purchase",
    "buy", "checkout", "place order", "transfer", "confirm", "unsubscribe", "empty trash",
    "reply all", "share", "merge", "deploy", "approve",
];

const MESSAGING_APPS: &[&str] = &[
    "messages", "mail", "slack", "discord", "whatsapp", "telegram", "microsoft teams",
    "microsoft outlook", "outlook", "signal", "superhuman", "spark",
];

const TERMINALS: &[&str] = &["terminal", "iterm2", "ghostty", "warp", "alacritty", "kitty", "wezterm"];

fn mentions_commit(text: &str) -> Option<&'static str> {
    let text = text.to_lowercase();
    COMMIT_WORDS.iter().copied().find(|w| crate::text_match::whole_word(&text, w).is_some())
}

fn in_list(app: &str, list: &[&str]) -> bool {
    let app = app.to_lowercase();
    list.iter().any(|a| app == *a)
}

fn returns_commit(app: &str) -> Option<String> {
    if in_list(app, MESSAGING_APPS) {
        Some(format!("Sending in {app}"))
    } else if in_list(app, TERMINALS) {
        Some(format!("Running a command in {app}"))
    } else {
        None
    }
}

pub struct Context<'a> {
    pub front_app: &'a str,
    pub secure_field_focused: bool,
}

pub fn assess(tool: &str, args: &Value, ctx: &Context) -> Verdict {
    let str_arg = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default();
    let flagged = args.get("sensitive").and_then(Value::as_bool).unwrap_or(false);

    match tool {
        "type_text" if ctx.secure_field_focused => {
            return Verdict::Block(
                "The focused field is a password field. Ask the user to type it themselves.".into(),
            );
        }
        "open_url" => {
            let url = str_arg("url").to_lowercase();
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Verdict::Block("Only http and https links can be opened.".into());
            }
        }
        _ => {}
    }

    let reason = match tool {
        "click" => mentions_commit(str_arg("text"))
            .or_else(|| mentions_commit(str_arg("description")))
            .map(|w| format!("Clicking “{w}”")),
        "press_keys" => KeyCombo::parse(str_arg("keys")).ok().and_then(|combo| {
            let deletes = combo.has("cmd") && (combo.has("delete") || combo.has("backspace"));
            if deletes {
                Some("Deleting".to_string())
            } else if combo.has("return") || combo.has("enter") {
                returns_commit(ctx.front_app)
            } else {
                None
            }
        }),
        "type_text" if args.get("submit").and_then(Value::as_bool).unwrap_or(false) => {
            returns_commit(ctx.front_app)
        }
        _ => None,
    };

    match reason {
        Some(r) => Verdict::Confirm(r),
        None if flagged => Verdict::Confirm("Doing something that can't be undone".into()),
        None => Verdict::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx(app: &str) -> Context<'_> {
        Context { front_app: app, secure_field_focused: false }
    }

    #[test]
    fn holds_commit_actions() {
        assert!(matches!(assess("click", &json!({"description": "Send button"}), &ctx("Safari")), Verdict::Confirm(_)));
        assert_eq!(assess("click", &json!({"text": "Sender", "description": "filter chip"}), &ctx("Safari")), Verdict::Allow);
        assert!(matches!(assess("press_keys", &json!({"keys": "return"}), &ctx("Slack")), Verdict::Confirm(_)));
        assert_eq!(assess("press_keys", &json!({"keys": "return"}), &ctx("Safari")), Verdict::Allow);
        assert!(matches!(assess("press_keys", &json!({"keys": "cmd+delete"}), &ctx("Finder")), Verdict::Confirm(_)));
        assert!(matches!(assess("type_text", &json!({"text": "ls", "submit": true}), &ctx("Terminal")), Verdict::Confirm(_)));
        assert!(matches!(assess("click", &json!({"description": "x", "sensitive": true}), &ctx("Safari")), Verdict::Confirm(_)));
    }

    #[test]
    fn blocks_secrets_and_odd_schemes() {
        let secure = Context { front_app: "Safari", secure_field_focused: true };
        assert!(matches!(assess("type_text", &json!({"text": "hunter2"}), &secure), Verdict::Block(_)));
        assert!(matches!(assess("open_url", &json!({"url": "file:///etc/passwd"}), &ctx("")), Verdict::Block(_)));
        assert_eq!(assess("open_url", &json!({"url": "https://example.com"}), &ctx("")), Verdict::Allow);
    }
}
