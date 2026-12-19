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

#[cfg(target_os = "macos")]
const MESSAGING_APPS: &[&str] = &[
    "messages", "mail", "slack", "discord", "whatsapp", "telegram", "microsoft teams",
    "microsoft outlook", "outlook", "signal", "superhuman", "spark",
];

#[cfg(target_os = "macos")]
const TERMINALS: &[&str] = &["terminal", "iterm2", "ghostty", "warp", "alacritty", "kitty", "wezterm"];

/// Each app by its display name and its executable's, whichever the system reports.
#[cfg(windows)]
const MESSAGING_APPS: &[&str] = &[
    "mail", "outlook", "microsoft outlook", "olk", "thunderbird", "slack", "discord", "whatsapp",
    "telegram", "telegram desktop", "microsoft teams", "teams", "ms-teams", "signal", "superhuman",
    "spark", "messenger",
];

#[cfg(windows)]
const OUTLOOK: &[&str] = &["outlook", "microsoft outlook", "olk"];

#[cfg(windows)]
const TERMINALS: &[&str] = &[
    "terminal", "windows terminal", "windowsterminal", "command prompt", "cmd", "windows powershell",
    "powershell", "pwsh", "warp", "alacritty", "wezterm", "wezterm-gui", "mintty", "git bash",
];

/// Combos held before `return` is considered. Command-Delete moves to the
/// Trash, so it is held wherever it is pressed.
#[cfg(target_os = "macos")]
fn commits(combo: &KeyCombo, _app: &str) -> Option<String> {
    (combo.has("cmd") && combo.has("delete")).then(|| "Deleting".to_string())
}

/// Shift-Delete deletes for good, skipping the Recycle Bin, wherever it is
/// pressed; Alt-S sends in Outlook.
#[cfg(windows)]
fn commits(combo: &KeyCombo, app: &str) -> Option<String> {
    if combo.has("shift") && combo.has("forwarddelete") {
        Some("Deleting permanently".to_string())
    } else if combo.names == ["alt", "s"] && in_list(app, OUTLOOK) {
        Some(format!("Sending in {app}"))
    } else {
        None
    }
}

fn mentions_commit(text: &str) -> Option<&'static str> {
    let text = text.to_lowercase();
    COMMIT_WORDS
        .iter()
        .copied()
        .filter(|w| crate::text_match::whole_word(&text, w).is_some())
        .max_by_key(|w| w.len())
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
            commits(&combo, ctx.front_app)
                .or_else(|| if combo.has("return") { returns_commit(ctx.front_app) } else { None })
        }),
        "type_text"
            if args.get("submit").and_then(Value::as_bool).unwrap_or(false)
                || str_arg("text").contains('\n') =>
        {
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
    #[cfg(target_os = "macos")]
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

    fn click(label: &str) -> Verdict {
        assess("click", &json!({"text": label, "description": label}), &ctx("Safari"))
    }

    fn keys(keys: &str, app: &str) -> Verdict {
        assess("press_keys", &json!({"keys": keys}), &ctx(app))
    }

    fn confirm(reason: &str) -> Verdict {
        Verdict::Confirm(reason.into())
    }

    #[test]
    fn every_commit_word_holds_a_click() {
        for word in COMMIT_WORDS {
            assert!(matches!(click(word), Verdict::Confirm(r) if r.starts_with("Clicking “")), "{word}");
            assert!(matches!(click(&word.to_uppercase()), Verdict::Confirm(_)), "{word}");
        }
        assert_eq!(click("Send"), confirm("Clicking “send”"));
    }

    #[test]
    fn commit_labels_are_found_inside_longer_labels_whatever_their_case() {
        for label in ["SEND", "Send now", "Delete Account", "Buy Now", "Post…", "Pay $12.00", "Share…", "Place Order", "Move to Trash", "Apple Pay"] {
            assert!(matches!(click(label), Verdict::Confirm(_)), "{label}");
        }
        assert_eq!(click("Place Order"), confirm("Clicking “place order”"));
        assert_eq!(click("Reply All"), confirm("Clicking “reply all”"));
    }

    #[test]
    fn words_merely_containing_a_commit_word_pass() {
        for label in ["Sender", "Resend", "Posts", "Deleted Items", "PayPal", "Shared with me", "Buyer guide", "Removed", "Confirmation", "Cancel", "Save", ""] {
            assert_eq!(click(label), Verdict::Allow, "{label}");
        }
    }

    #[test]
    fn a_click_is_held_if_either_its_text_or_description_commits() {
        let held = |args: Value| assess("click", &args, &ctx("Safari"));
        assert!(matches!(held(json!({"text": "Cancel", "description": "the Send button"})), Verdict::Confirm(_)));
        assert!(matches!(held(json!({"text": "Submit", "description": "blue button"})), Verdict::Confirm(_)));
        assert_eq!(held(json!({"text": "Delete", "description": "Send"})), confirm("Clicking “delete”"));
        assert_eq!(held(json!({"id": 12})), Verdict::Allow);
        assert_eq!(held(json!({"x": 1.0, "y": 2.0, "description": "the control at 1,2"})), Verdict::Allow);
    }

    #[test]
    fn commit_words_only_matter_for_clicks() {
        let app = ctx("Safari");
        assert_eq!(assess("type_text", &json!({"text": "please send and delete"}), &app), Verdict::Allow);
        assert_eq!(assess("scroll", &json!({"direction": "down", "text": "Send"}), &app), Verdict::Allow);
        assert_eq!(assess("open_app", &json!({"name": "Send Anywhere"}), &app), Verdict::Allow);
        assert_eq!(assess("drag", &json!({"to_text": "Trash", "to_description": "Trash"}), &app), Verdict::Allow);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn return_sends_in_every_messaging_app() {
        for app in MESSAGING_APPS {
            assert_eq!(keys("return", app), confirm(&format!("Sending in {app}")), "{app}");
        }
        assert_eq!(keys("return", "Slack"), confirm("Sending in Slack"));
        assert_eq!(keys("Return", "Microsoft Outlook"), confirm("Sending in Microsoft Outlook"));
        assert_eq!(keys("enter", "Discord"), confirm("Sending in Discord"));
        assert_eq!(keys("cmd+return", "Mail"), confirm("Sending in Mail"));
        assert_eq!(keys("shift+return", "Messages"), confirm("Sending in Messages"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn return_runs_a_command_in_every_terminal() {
        for app in TERMINALS {
            assert_eq!(keys("return", app), confirm(&format!("Running a command in {app}")), "{app}");
        }
        assert_eq!(keys("return", "iTerm2"), confirm("Running a command in iTerm2"));
        assert_eq!(keys("enter", "Ghostty"), confirm("Running a command in Ghostty"));
    }

    #[test]
    fn return_elsewhere_passes() {
        for app in ["Safari", "Finder", "Notes", "Mailchimp", "Slack Helper", "Terminal Pro", ""] {
            assert_eq!(keys("return", app), Verdict::Allow, "{app}");
        }
    }

    #[test]
    fn other_keys_in_chat_apps_pass() {
        for combo in ["tab", "escape", "cmd+k", "a", "down", "shift+tab"] {
            assert_eq!(keys(combo, "Slack"), Verdict::Allow, "{combo}");
            assert_eq!(keys(combo, "Terminal"), Verdict::Allow, "{combo}");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn cmd_delete_is_held_everywhere() {
        for combo in ["cmd+delete", "cmd+backspace", "Cmd+Delete", "cmd+shift+delete", "cmd+opt+backspace"] {
            assert_eq!(keys(combo, "Finder"), confirm("Deleting"), "{combo}");
        }
        assert_eq!(keys("cmd+delete", "Slack"), confirm("Deleting"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn delete_without_cmd_passes() {
        for combo in ["delete", "backspace", "opt+delete", "ctrl+backspace", "cmd+d"] {
            assert_eq!(keys(combo, "Finder"), Verdict::Allow, "{combo}");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn every_spelling_of_a_held_combo_is_held() {
        for combo in ["command+delete", "meta+backspace", "super+delete", "cmd+shift+backspace"] {
            assert_eq!(keys(combo, "Finder"), confirm("Deleting"), "{combo}");
        }
        for combo in ["enter", "shift+enter", "control+return"] {
            assert_eq!(keys(combo, "Slack"), confirm("Sending in Slack"), "{combo}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn shift_delete_is_held_everywhere() {
        for combo in ["shift+delete", "Shift+Del", "shift+forwarddelete", "ctrl+shift+delete", "cmd+shift+del"] {
            assert_eq!(keys(combo, "File Explorer"), confirm("Deleting permanently"), "{combo}");
            assert_eq!(keys(combo, "explorer"), confirm("Deleting permanently"), "{combo}");
        }
        assert_eq!(keys("shift+delete", "Notepad"), confirm("Deleting permanently"));
    }

    #[test]
    #[cfg(windows)]
    fn other_deletes_pass() {
        for combo in ["delete", "del", "backspace", "shift+backspace", "ctrl+delete", "alt+delete", "ctrl+d", "cmd+delete"] {
            assert_eq!(keys(combo, "File Explorer"), Verdict::Allow, "{combo}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn return_sends_in_every_messaging_app_and_runs_in_every_terminal() {
        for app in MESSAGING_APPS {
            assert_eq!(keys("return", app), confirm(&format!("Sending in {app}")), "{app}");
            assert_eq!(keys("ctrl+enter", app), confirm(&format!("Sending in {app}")), "{app}");
        }
        for app in TERMINALS {
            assert_eq!(keys("enter", app), confirm(&format!("Running a command in {app}")), "{app}");
        }
        assert_eq!(keys("Ctrl+Enter", "Outlook"), confirm("Sending in Outlook"));
        assert_eq!(keys("cmd+return", "Thunderbird"), confirm("Sending in Thunderbird"));
        assert_eq!(keys("enter", "Windows PowerShell"), confirm("Running a command in Windows PowerShell"));
        assert_eq!(keys("ctrl+enter", "Notepad"), Verdict::Allow);
    }

    #[test]
    #[cfg(windows)]
    fn alt_s_sends_only_in_outlook() {
        for app in OUTLOOK {
            assert_eq!(keys("alt+s", app), confirm(&format!("Sending in {app}")), "{app}");
        }
        assert_eq!(keys("Option+S", "Outlook"), confirm("Sending in Outlook"));
        for (combo, app) in [("alt+s", "Thunderbird"), ("alt+s", "Notepad"), ("alt+shift+s", "Outlook"), ("ctrl+s", "Outlook"), ("s", "Outlook")] {
            assert_eq!(keys(combo, app), Verdict::Allow, "{combo} in {app}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn parsed_commands_are_screened_on_windows() {
        let screen = |command: &str, app: &str| {
            let (tool, args) = crate::commands::parse(command).unwrap();
            assess(tool, &args, &ctx(app))
        };
        assert_eq!(screen("k shift+delete", "File Explorer"), confirm("Deleting permanently"));
        assert_eq!(screen("k alt+s", "Outlook"), confirm("Sending in Outlook"));
        assert_eq!(screen("k ctrl+enter", "Outlook"), confirm("Sending in Outlook"));
        assert_eq!(screen("k delete", "File Explorer"), Verdict::Allow);
    }

    #[test]
    fn typing_a_newline_is_held_where_return_commits() {
        let typed = |text: &str, app: &str| assess("type_text", &json!({"text": text}), &ctx(app));
        assert_eq!(typed("hi\nthere", "Slack"), confirm("Sending in Slack"));
        assert_eq!(typed("rm -rf build\n", "Terminal"), confirm("Running a command in Terminal"));
        assert_eq!(typed("line one\nline two", "Notes"), Verdict::Allow);
    }

    #[test]
    fn the_longest_commit_word_names_the_hold() {
        assert_eq!(click("Empty Trash"), confirm("Clicking “empty trash”"));
        assert_eq!(click("Place order"), confirm("Clicking “place order”"));
        assert_eq!(click("Reply All"), confirm("Clicking “reply all”"));
    }

    #[test]
    fn unparsable_keys_are_not_judged_here() {
        assert_eq!(keys("hyper+return", "Slack"), Verdict::Allow);
        assert_eq!(keys("", "Slack"), Verdict::Allow);
        assert_eq!(assess("press_keys", &json!({}), &ctx("Slack")), Verdict::Allow);
    }

    #[test]
    fn typing_with_submit_is_held_only_where_return_would_be() {
        let typed = |submit: Value, app: &str| assess("type_text", &json!({"text": "hi", "submit": submit}), &ctx(app));
        assert_eq!(typed(json!(true), "Slack"), confirm("Sending in Slack"));
        assert_eq!(typed(json!(true), "Terminal"), confirm("Running a command in Terminal"));
        assert_eq!(typed(json!(true), "Notes"), Verdict::Allow);
        assert_eq!(typed(json!(false), "Slack"), Verdict::Allow);
        assert_eq!(typed(json!("yes"), "Slack"), Verdict::Allow);
        assert_eq!(assess("type_text", &json!({"text": "hi"}), &ctx("Slack")), Verdict::Allow);
    }

    #[test]
    fn marked_steps_are_held_whatever_they_are() {
        let marked = |tool: &str| assess(tool, &json!({"sensitive": true}), &ctx("Safari"));
        for tool in ["click", "type_text", "press_keys", "scroll", "drag", "open_app"] {
            assert_eq!(marked(tool), confirm("Doing something that can't be undone"), "{tool}");
        }
        assert_eq!(assess("open_url", &json!({"url": "https://a.b", "sensitive": true}), &ctx("")), confirm("Doing something that can't be undone"));
    }

    #[test]
    fn a_specific_reason_wins_over_the_mark() {
        assert_eq!(assess("click", &json!({"text": "Send", "sensitive": true}), &ctx("Safari")), confirm("Clicking “send”"));
        assert_eq!(assess("press_keys", &json!({"keys": "return", "sensitive": true}), &ctx("Slack")), confirm("Sending in Slack"));
    }

    #[test]
    fn only_a_true_mark_counts() {
        for mark in [json!(false), json!("true"), json!(1), json!(null)] {
            assert_eq!(assess("click", &json!({"id": 3, "sensitive": mark}), &ctx("Safari")), Verdict::Allow, "{mark}");
        }
    }

    #[test]
    fn password_fields_block_typing_even_when_marked() {
        let secure = Context { front_app: "Slack", secure_field_focused: true };
        let blocked = Verdict::Block("The focused field is a password field. Ask the user to type it themselves.".into());
        assert_eq!(assess("type_text", &json!({"text": "hunter2"}), &secure), blocked);
        assert_eq!(assess("type_text", &json!({"text": "hunter2", "sensitive": true, "submit": true}), &secure), blocked);
    }

    #[test]
    fn password_fields_only_block_typing() {
        let secure = Context { front_app: "Safari", secure_field_focused: true };
        assert_eq!(assess("press_keys", &json!({"keys": "return"}), &secure), Verdict::Allow);
        assert_eq!(assess("click", &json!({"text": "Sign in"}), &secure), Verdict::Allow);
    }

    #[test]
    fn only_web_links_open() {
        let blocked = Verdict::Block("Only http and https links can be opened.".into());
        for url in ["file:///etc/passwd", "javascript:alert(1)", "ssh://host", "x-apple.systempreferences:", "mailto:a@b.c", "ftp://a.b", "example.com", "", " https://a.b", "https:/a.b"] {
            assert_eq!(assess("open_url", &json!({"url": url}), &ctx("")), blocked, "{url}");
        }
        assert_eq!(assess("open_url", &json!({}), &ctx("")), blocked);
        assert_eq!(assess("open_url", &json!({"url": "file:///x", "sensitive": true}), &ctx("")), blocked);
        for url in ["https://example.com", "http://localhost:3000", "HTTPS://EXAMPLE.COM/Path"] {
            assert_eq!(assess("open_url", &json!({"url": url}), &ctx("")), Verdict::Allow, "{url}");
        }
    }

    #[test]
    fn plain_actions_pass() {
        let app = ctx("Slack");
        assert_eq!(assess("click", &json!({"text": "General"}), &app), Verdict::Allow);
        assert_eq!(assess("type_text", &json!({"text": "hello"}), &app), Verdict::Allow);
        assert_eq!(assess("scroll", &json!({"direction": "down"}), &app), Verdict::Allow);
        assert_eq!(assess("open_app", &json!({"name": "Notes"}), &app), Verdict::Allow);
        assert_eq!(assess("wait", &json!({"seconds": 1.0}), &app), Verdict::Allow);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn parsed_commands_are_screened_as_the_act_tool_runs_them() {
        let screen = |command: &str, app: &str| {
            let (tool, args) = crate::commands::parse(command).unwrap();
            assess(tool, &args, &ctx(app))
        };
        assert!(matches!(screen("c \"Send\"", "Safari"), Verdict::Confirm(_)));
        assert!(matches!(screen("dc \"Delete\"", "Finder"), Verdict::Confirm(_)));
        assert!(matches!(screen("k return", "Slack"), Verdict::Confirm(_)));
        assert!(matches!(screen("k cmd+delete", "Finder"), Verdict::Confirm(_)));
        assert!(matches!(screen("!c 42", "Safari"), Verdict::Confirm(_)));
        assert!(matches!(screen("u file:///etc/passwd", "Safari"), Verdict::Block(_)));
        assert_eq!(screen("c 42", "Safari"), Verdict::Allow);
        assert_eq!(screen("k return", "Safari"), Verdict::Allow);
        assert_eq!(screen("u https://example.com", "Safari"), Verdict::Allow);
    }
}
