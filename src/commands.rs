//! The `act` tool's command language. One command per line (or `;`), each a
//! short verb and its arguments, so the model spends few tokens per action and
//! every command can run as soon as it has streamed in, before the model has
//! finished writing the rest.
//!
//! Commands map onto the toolbox's actions as `(action, args)`.

use anyhow::{Context as _, bail};
use serde_json::{Map, Value, json};

pub const FIELD: &str = "commands";

/// The decoded text of the `commands` string field so far, from JSON that may
/// be cut off anywhere. An escape sequence split across pieces is left for
/// the next call.
pub fn field_prefix(raw: &str) -> String {
    let Some(key) = raw.find(&format!("\"{FIELD}\"")) else { return String::new() };
    let rest = raw[key + FIELD.len() + 2..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else { return String::new() };
    let Some(body) = rest.trim_start().strip_prefix('"') else { return String::new() };

    let mut out = String::new();
    let mut chars = body.chars().peekable();
    let mut pending_high: Option<u16> = None;
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => {
                let Some(e) = chars.next() else { break };
                let simple = match e {
                    'n' => Some('\n'),
                    't' => Some('\t'),
                    'r' => Some('\r'),
                    'b' => Some('\u{8}'),
                    'f' => Some('\u{c}'),
                    'u' => None,
                    other => Some(other),
                };
                if let Some(s) = simple {
                    out.push(s);
                    continue;
                }
                let hex: String = chars.by_ref().take(4).collect();
                let Ok(unit) = u16::from_str_radix(&hex, 16).map_err(|_| ()).and_then(|u| if hex.len() == 4 { Ok(u) } else { Err(()) }) else {
                    break;
                };
                match pending_high.take() {
                    Some(high) => out.extend(char::decode_utf16([high, unit]).map(|r| r.unwrap_or('\u{fffd}'))),
                    None if (0xD800..0xDC00).contains(&unit) => pending_high = Some(unit),
                    None => out.push(char::from_u32(unit as u32).unwrap_or('\u{fffd}')),
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Cuts a growing command text into complete commands. A command ends at a
/// newline, or at a `;` outside double quotes; the last one ends with the
/// text. A newline ends one even inside quotes, so a stray quote cannot fold
/// the lines after it into typed text.
#[derive(Default)]
pub struct Splitter {
    scanned: usize,
    start: usize,
    in_quote: bool,
}

impl Splitter {
    /// Commands completed since the last call. `text` must extend the text
    /// given previously.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        let mut done = Vec::new();
        for (i, b) in text.bytes().enumerate().skip(self.scanned) {
            match b {
                b'"' => self.in_quote = !self.in_quote,
                b'\n' | b';' if b == b'\n' || !self.in_quote => {
                    let cmd = text[self.start..i].trim();
                    if !cmd.is_empty() {
                        done.push(cmd.to_string());
                    }
                    self.start = i + 1;
                    self.in_quote = false;
                }
                _ => {}
            }
        }
        self.scanned = text.len();
        done
    }

    /// Everything left once the text is complete.
    pub fn finish(&mut self, text: &str) -> Vec<String> {
        let mut done = self.push(text);
        let last = text.get(self.start..).unwrap_or_default().trim();
        if !last.is_empty() {
            done.push(last.to_string());
        }
        self.start = text.len();
        done
    }
}

/// Parses one command into the toolbox action it stands for.
pub fn parse(command: &str) -> anyhow::Result<(&'static str, Value)> {
    let command = command.trim();
    let (sensitive, command) = match command.strip_prefix('!') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, command),
    };
    let (verb, rest) = command.split_once(char::is_whitespace).map(|(v, r)| (v, r.trim())).unwrap_or((command, ""));
    let (action, mut args) = match verb.to_lowercase().as_str() {
        "c" | "click" => ("click", reference(rest, "")?),
        "dc" => ("click", with(reference(rest, "")?, "clicks", json!(2))),
        "rc" => ("click", with(reference(rest, "")?, "button", json!("right"))),
        "t" | "type" => ("type_text", object(json!({"text": unquote(rest)}))),
        "k" | "key" | "keys" => {
            if rest.is_empty() {
                bail!("`k` needs a key, e.g. `k cmd+t`");
            }
            ("press_keys", object(json!({"keys": rest})))
        }
        "s" | "scroll" => ("scroll", scroll(rest)?),
        "d" | "drag" => {
            let (from, to) = rest.split_once("->").context("drag as `d <from> -> <to>`")?;
            let mut args = reference(from.trim(), "from_")?;
            args.extend(reference(to.trim(), "to_")?);
            ("drag", args)
        }
        "w" | "wait" => {
            let seconds: f64 = rest.parse().context("wait as `w <seconds>`")?;
            ("wait", object(json!({"seconds": seconds})))
        }
        "o" | "open" => ("open_app", object(json!({"name": unquote(rest)}))),
        "u" | "url" => ("open_url", object(json!({"url": unquote(rest)}))),
        "p" | "point" => ("point", reference(rest, "")?),
        "box" | "circle" | "arrow" | "underline" | "highlight" | "note" | "draw" | "write" | "path" => {
            ("draw", drawing(verb, rest)?)
        }
        "clear" => ("clear", Map::new()),
        other => bail!("unknown command `{other}`"),
    };
    if sensitive {
        args.insert("sensitive".into(), json!(true));
    }
    Ok((action, Value::Object(args)))
}

fn object(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn with(mut args: Map<String, Value>, key: &str, value: Value) -> Map<String, Value> {
    args.insert(key.into(), value);
    args
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    match s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => inner.to_string(),
        None => s.to_string(),
    }
}

/// An element ID (`17`), a position on the 0..1000 grid (`420,615`) or a
/// visible name (`"Save"`), as action arguments prefixed with `prefix`.
fn reference(s: &str, prefix: &str) -> anyhow::Result<Map<String, Value>> {
    let s = s.trim();
    if s.is_empty() {
        bail!("say what to act on: an element id, x,y or a \"name\"");
    }
    let key = |k: &str| format!("{prefix}{k}");
    let mut args = Map::new();
    if s.starts_with('"') {
        let name = unquote(s);
        args.insert(key("text"), json!(name));
        args.insert(key("description"), json!(name));
    } else if let Some((x, y)) = s.split_once(',')
        && let (Ok(x), Ok(y)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>())
    {
        args.insert(key("x"), json!(x));
        args.insert(key("y"), json!(y));
        args.insert(key("description"), json!(format!("the control at {x},{y}")));
    } else if let Ok(id) = s.parse::<u64>() {
        args.insert(key("id"), json!(id));
    } else {
        args.insert(key("text"), json!(s));
        args.insert(key("description"), json!(s));
    }
    Ok(args)
}

/// `<shape> <target> [style…] [: note]`, where the target is what
/// `reference` takes or a box `x1,y1,x2,y2`, and the style words are a color,
/// `thin`, `thick`, `filled`, `size <points>` and, for `write`, a hand.
/// `arrow <from x,y> -> <target>` sets the tail; `draw x,y x,y …` is a
/// freehand line through grid points. After the `:`, `write` takes its text
/// and `path` its SVG path data; the target may be left out of both.
fn drawing(shape: &str, rest: &str) -> anyhow::Result<Map<String, Value>> {
    let shape = shape.to_lowercase();
    let (head, note) = split_note(rest);
    let mut words: Vec<&str> = head.split_whitespace().collect();
    let mut args = object(json!({"shape": shape}));
    loop {
        match words.as_slice() {
            [.., "size", n] if n.parse::<f64>().is_ok() => {
                args.insert("size".into(), json!(n.parse::<f64>().unwrap()));
                words.truncate(words.len() - 2);
            }
            [.., w] if crate::overlay::Color::parse(w).is_some() && !args.contains_key("color") => {
                args.insert("color".into(), json!(w));
                words.pop();
            }
            [.., w] if matches!(w.to_lowercase().as_str(), "thin" | "thick" | "bold") => {
                args.insert("weight".into(), json!(w.to_lowercase()));
                words.pop();
            }
            [.., w] if w.eq_ignore_ascii_case("filled") => {
                args.insert("filled".into(), json!(true));
                words.pop();
            }
            [.., w] if shape == "write" && crate::overlay::Hand::parse(w).is_some() => {
                args.insert("hand".into(), json!(w.to_lowercase()));
                words.pop();
            }
            _ => break,
        }
    }
    let target = words.join(" ");
    match shape.as_str() {
        "draw" => {
            let points = words
                .iter()
                .map(|w| grid_point(w).with_context(|| format!("`{w}` is not x,y")))
                .collect::<anyhow::Result<Vec<_>>>()?;
            anyhow::ensure!(points.len() >= 2, "draw as `draw x,y x,y …` with at least two points");
            args.insert("points".into(), json!(points));
            return Ok(args);
        }
        "write" => {
            let text = note.context("write as `write <where> [cursive] : text`")?;
            args.insert("text_to_write".into(), json!(text));
        }
        "path" => {
            let d = note.context("path as `path <where> [color] : <SVG path data>`")?;
            args.insert("d".into(), json!(d));
        }
        "note" if note.is_none() => bail!("note as `note <target> : text`"),
        _ => {
            if let Some(note) = note {
                args.insert("note".into(), json!(note));
            }
        }
    }
    let (from, target) = match target.split_once("->") {
        Some((from, to)) => (Some(from.trim()), to.trim()),
        None => (None, target.trim()),
    };
    if let Some(from) = from {
        let (x, y) = grid_point(from).context("an arrow's tail is x,y")?;
        args.insert("from_x".into(), json!(x));
        args.insert("from_y".into(), json!(y));
    }
    let corners: Vec<f64> = target.split(',').filter_map(|n| n.trim().parse().ok()).collect();
    if corners.len() == 4 && target.split(',').count() == 4 {
        args.insert("rect".into(), json!(corners));
    } else if !(target.is_empty() && matches!(shape.as_str(), "write" | "path")) {
        args.extend(reference(target, "")?);
    }
    Ok(args)
}

/// The text after the first `:` outside quotes.
fn split_note(s: &str) -> (&str, Option<String>) {
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => return (s[..i].trim(), Some(unquote(&s[i + 1..])).filter(|n| !n.is_empty())),
            _ => {}
        }
    }
    (s.trim(), None)
}

fn grid_point(s: &str) -> Option<(f64, f64)> {
    let (x, y) = s.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// `s <direction> [amount] [@ <element or x,y>]`
fn scroll(rest: &str) -> anyhow::Result<Map<String, Value>> {
    let (head, at) = match rest.split_once('@') {
        Some((h, a)) => (h, Some(a)),
        None => (rest, None),
    };
    let mut words = head.split_whitespace();
    let direction = words.next().context("scroll as `s down 5`")?.to_lowercase();
    if !matches!(direction.as_str(), "up" | "down" | "left" | "right") {
        bail!("scroll direction is up, down, left or right");
    }
    let mut args = object(json!({"direction": direction}));
    if let Some(amount) = words.next() {
        args.insert("amount".into(), json!(amount.parse::<i64>().context("scroll amount is a number")?));
    }
    if let Some(at) = at {
        args.extend(reference(at, "")?);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_field_arriving_in_pieces() {
        let raw = r#"{"commands": "c 17\nt say \"hi\"é"#;
        assert_eq!(field_prefix(raw), "c 17\nt say \"hi\"é");
        assert_eq!(field_prefix(r#"{"commands": "c 1\"#), "c 1");
        assert_eq!(field_prefix(r#"{"comm"#), "");
    }

    #[test]
    fn emits_commands_as_they_complete() {
        let mut split = Splitter::default();
        assert!(split.push("c 17").is_empty());
        assert_eq!(split.push("c 17\nt \"a; b\"; k ret"), vec!["c 17", "t \"a; b\""]);
        assert_eq!(split.finish("c 17\nt \"a; b\"; k return"), vec!["k return"]);
        assert!(split.finish("c 17\nt \"a; b\"; k return").is_empty());
    }

    #[test]
    fn parses_each_verb() {
        assert_eq!(parse("c 17").unwrap(), ("click", json!({"id": 17})));
        assert_eq!(parse("c \"Save\"").unwrap().1["text"], "Save");
        assert_eq!(parse("c 420,615").unwrap().1["x"], 420.0);
        assert_eq!(parse("dc 3").unwrap().1["clicks"], 2);
        assert_eq!(parse("rc 3").unwrap().1["button"], "right");
        assert_eq!(parse("t \"a; b\"").unwrap(), ("type_text", json!({"text": "a; b"})));
        assert_eq!(parse("k cmd+t").unwrap(), ("press_keys", json!({"keys": "cmd+t"})));
        assert_eq!(parse("s down 3 @ 12").unwrap().1, json!({"direction": "down", "amount": 3, "id": 12}));
        assert_eq!(parse("d 4 -> 500,500").unwrap().1["from_id"], 4);
        assert_eq!(parse("!k return").unwrap().1["sensitive"], true);
        assert_eq!(parse("o Safari").unwrap(), ("open_app", json!({"name": "Safari"})));
        assert_eq!(parse("box 17 red : Click to export").unwrap().1, json!({"shape": "box", "id": 17, "color": "red", "note": "Click to export"}));
        assert_eq!(parse("circle \"Save: all\"").unwrap().1["text"], "Save: all");
        assert_eq!(parse("box 100,200,300,260").unwrap().1["rect"], json!([100.0, 200.0, 300.0, 260.0]));
        assert_eq!(parse("arrow 500,900 -> 12 : here").unwrap().1, json!({"shape": "arrow", "from_x": 500.0, "from_y": 900.0, "id": 12, "note": "here"}));
        assert_eq!(parse("draw 10,10 20,30 40,10 green").unwrap().1["points"], json!([[10.0, 10.0], [20.0, 30.0], [40.0, 10.0]]));
        assert!(parse("note 4").is_err());
        assert_eq!(
            parse("write 500,400 cursive blue size 90 : Sam Rivera").unwrap().1,
            json!({"shape": "write", "x": 500.0, "y": 400.0, "description": "the control at 500,400", "hand": "cursive", "color": "blue", "size": 90.0, "text_to_write": "Sam Rivera"})
        );
        assert_eq!(parse("write : Hi").unwrap().1, json!({"shape": "write", "text_to_write": "Hi"}));
        assert_eq!(
            parse("path 100,100,300,300 red thick filled : M0 0 L10 10 Z").unwrap().1,
            json!({"shape": "path", "rect": [100.0, 100.0, 300.0, 300.0], "color": "red", "weight": "thick", "filled": true, "d": "M0 0 L10 10 Z"})
        );
        assert!(parse("path 12").is_err());
        assert_eq!(parse("highlight 230,410,610,430 green").unwrap().1["color"], "green");
        assert_eq!(parse("p 9").unwrap(), ("point", json!({"id": 9})));
        assert_eq!(parse("clear").unwrap().0, "clear");
        assert!(parse("zz 1").is_err());
        assert!(parse("s sideways").is_err());
    }

    fn args(command: &str) -> Value {
        parse(command).unwrap_or_else(|e| panic!("`{command}`: {e:#}")).1
    }

    fn action(command: &str) -> &'static str {
        parse(command).unwrap_or_else(|e| panic!("`{command}`: {e:#}")).0
    }

    #[test]
    fn field_prefix_tolerates_whitespace_and_other_fields() {
        assert_eq!(field_prefix(r#"{"commands" :   "c 1"}"#), "c 1");
        assert_eq!(field_prefix(r#"{"why": "x", "commands":"k return"}"#), "k return");
        assert_eq!(field_prefix(r#"{"commands": 5}"#), "");
        assert_eq!(field_prefix(r#"{"commands""#), "");
        assert_eq!(field_prefix(r#"{"commands": "#), "");
        assert_eq!(field_prefix(""), "");
    }

    #[test]
    fn field_prefix_decodes_json_escapes() {
        assert_eq!(field_prefix(r#"{"commands": "a\nb\tc\\d\/e\"f\rg"}"#), "a\nb\tc\\d/e\"f\rg");
        assert_eq!(field_prefix(r#"{"commands": "café"}"#), "café");
        assert_eq!(field_prefix(r#"{"commands": "😀!"}"#), "😀!");
        assert_eq!(field_prefix(r#"{"commands": "\udc00"}"#), "\u{fffd}");
    }

    #[test]
    fn field_prefix_holds_back_a_split_escape() {
        assert_eq!(field_prefix(r#"{"commands": "ab\"#), "ab");
        assert_eq!(field_prefix(r#"{"commands": "ab\u00"#), "ab");
        assert_eq!(field_prefix(r#"{"commands": "ab\ud83d"#), "ab");
        assert_eq!(field_prefix(r#"{"commands": "ab\ud83d\ude"#), "ab");
    }

    #[test]
    fn field_prefix_only_grows_as_the_json_streams_in() {
        let raw = r#"{"commands": "c 17\nt \"a; b\" café 😀\nk cmd+t\\x"}"#;
        let full = field_prefix(raw);
        assert_eq!(full, "c 17\nt \"a; b\" café 😀\nk cmd+t\\x");
        let mut previous = String::new();
        for i in raw.char_indices().map(|(i, _)| i).chain([raw.len()]) {
            let now = field_prefix(&raw[..i]);
            assert!(now.starts_with(&previous), "cut at {i}: {previous:?} then {now:?}");
            assert!(full.starts_with(&now), "cut at {i}: {now:?}");
            previous = now;
        }
    }

    #[test]
    fn splits_on_newlines_and_semicolons_and_skips_blanks() {
        let text = "c 1\n\n  ;  ; k return  \r\n t hi;w 1";
        assert_eq!(Splitter::default().finish(text), vec!["c 1", "k return", "t hi", "w 1"]);
        assert!(Splitter::default().finish("").is_empty());
        assert!(Splitter::default().finish(" \n ; \n").is_empty());
    }

    #[test]
    fn quoted_text_keeps_semicolons_but_a_newline_always_ends_a_command() {
        let text = "t \"a; b\"\nk return";
        assert_eq!(Splitter::default().finish(text), vec!["t \"a; b\"", "k return"]);
        let stray = "t 5\" screen\nk return\nc 3";
        assert_eq!(Splitter::default().finish(stray), vec!["t 5\" screen", "k return", "c 3"]);
    }

    #[test]
    fn streaming_one_char_at_a_time_gives_the_same_commands() {
        let text = "c 17\nt \"x; y\";k cmd+t\nbox 4 red : naïve 😀\nw 1";
        let whole = Splitter::default().finish(text);
        let mut split = Splitter::default();
        let mut streamed = Vec::new();
        for (i, _) in text.char_indices() {
            streamed.extend(split.push(&text[..i]));
        }
        streamed.extend(split.finish(text));
        assert_eq!(streamed, whole);
        assert_eq!(whole, vec!["c 17", "t \"x; y\"", "k cmd+t", "box 4 red : naïve 😀", "w 1"]);
    }

    #[test]
    fn a_command_is_held_until_its_line_ends() {
        let mut split = Splitter::default();
        assert!(split.push("t hel").is_empty());
        assert!(split.push("t hello").is_empty());
        assert_eq!(split.push("t hello\n"), vec!["t hello"]);
        assert!(split.push("t hello\n").is_empty());
        assert_eq!(split.finish("t hello\nk tab"), vec!["k tab"]);
    }

    #[test]
    fn verbs_are_case_insensitive_and_have_long_forms() {
        assert_eq!(parse("C 17").unwrap(), ("click", json!({"id": 17})));
        assert_eq!(parse("click 17").unwrap(), ("click", json!({"id": 17})));
        assert_eq!(parse("type hi").unwrap(), ("type_text", json!({"text": "hi"})));
        assert_eq!(parse("key tab").unwrap(), ("press_keys", json!({"keys": "tab"})));
        assert_eq!(parse("keys tab").unwrap(), ("press_keys", json!({"keys": "tab"})));
        assert_eq!(parse("scroll up").unwrap(), ("scroll", json!({"direction": "up"})));
        assert_eq!(action("drag 1 -> 2"), "drag");
        assert_eq!(parse("wait 2").unwrap(), ("wait", json!({"seconds": 2.0})));
        assert_eq!(parse("open Notes").unwrap(), ("open_app", json!({"name": "Notes"})));
        assert_eq!(parse("url https://a.b").unwrap(), ("open_url", json!({"url": "https://a.b"})));
        assert_eq!(parse("point 3").unwrap(), ("point", json!({"id": 3})));
        assert_eq!(action("BOX 3"), "draw");
        assert_eq!(args("Circle 3")["shape"], "circle");
        assert_eq!(parse("CLEAR").unwrap(), ("clear", json!({})));
    }

    #[test]
    fn unknown_verbs_name_themselves() {
        let e = parse("tap 17").unwrap_err().to_string();
        assert!(e.contains("`tap`"), "{e}");
        assert!(parse("").is_err());
        assert!(parse("   ").is_err());
        assert!(parse("!").is_err());
    }

    #[test]
    fn click_targets_by_id_name_or_position() {
        assert_eq!(args("c   17  "), json!({"id": 17}));
        assert_eq!(args("c \"Save\""), json!({"text": "Save", "description": "Save"}));
        assert_eq!(args("c \"Save; all\""), json!({"text": "Save; all", "description": "Save; all"}));
        assert_eq!(args("c Save As"), json!({"text": "Save As", "description": "Save As"}));
        assert_eq!(args("c 420,615"), json!({"x": 420.0, "y": 615.0, "description": "the control at 420,615"}));
        assert_eq!(args("c 420, 615"), json!({"x": 420.0, "y": 615.0, "description": "the control at 420,615"}));
        assert_eq!(args("c 12.5,30"), json!({"x": 12.5, "y": 30.0, "description": "the control at 12.5,30"}));
    }

    #[test]
    fn a_quoted_number_is_a_name_not_an_id() {
        assert_eq!(args("c \"17\""), json!({"text": "17", "description": "17"}));
        assert_eq!(args("c 17.5"), json!({"text": "17.5", "description": "17.5"}));
        assert_eq!(args("c 1,two"), json!({"text": "1,two", "description": "1,two"}));
    }

    #[test]
    fn clicks_and_pointing_need_a_target() {
        for command in ["c", "c   ", "dc", "rc", "p"] {
            assert!(parse(command).is_err(), "{command}");
        }
    }

    #[test]
    fn double_and_right_clicks_take_every_target_form() {
        assert_eq!(args("dc \"File\""), json!({"text": "File", "description": "File", "clicks": 2}));
        assert_eq!(args("dc 10,20"), json!({"x": 10.0, "y": 20.0, "description": "the control at 10,20", "clicks": 2}));
        assert_eq!(args("rc \"File\""), json!({"text": "File", "description": "File", "button": "right"}));
        assert_eq!(args("rc 10,20")["button"], "right");
        assert_eq!(action("DC 1"), "click");
        assert_eq!(action("rc 1"), "click");
    }

    #[test]
    fn point_takes_every_target_form() {
        assert_eq!(args("p \"Save\""), json!({"text": "Save", "description": "Save"}));
        assert_eq!(args("p 1,2"), json!({"x": 1.0, "y": 2.0, "description": "the control at 1,2"}));
    }

    #[test]
    fn typed_text_is_kept_as_written() {
        assert_eq!(args("t Video Ideas"), json!({"text": "Video Ideas"}));
        assert_eq!(args("t \"  padded  \""), json!({"text": "  padded  "}));
        assert_eq!(args("t say \"hi\" now"), json!({"text": "say \"hi\" now"}));
        assert_eq!(args("t \"unclosed"), json!({"text": "\"unclosed"}));
        assert_eq!(args("t \"\""), json!({"text": ""}));
        assert_eq!(args("t"), json!({"text": ""}));
        assert_eq!(args("t CamelCase: ok"), json!({"text": "CamelCase: ok"}));
    }

    #[test]
    fn keys_pass_through_verbatim_and_must_be_given() {
        assert_eq!(args("k cmd+shift+n"), json!({"keys": "cmd+shift+n"}));
        assert_eq!(args("k Return"), json!({"keys": "Return"}));
        let e = parse("k").unwrap_err().to_string();
        assert!(e.contains("k cmd+t"), "{e}");
        assert!(parse("k   ").is_err());
    }

    #[test]
    fn scroll_takes_a_direction_an_amount_and_a_place() {
        for direction in ["up", "down", "left", "right"] {
            assert_eq!(args(&format!("s {direction}")), json!({"direction": direction}));
        }
        assert_eq!(args("s down 5"), json!({"direction": "down", "amount": 5}));
        assert_eq!(args("s up @ 500,300"), json!({"direction": "up", "x": 500.0, "y": 300.0, "description": "the control at 500,300"}));
        assert_eq!(args("s up 2 @ \"Inbox\""), json!({"direction": "up", "amount": 2, "text": "Inbox", "description": "Inbox"}));
        assert_eq!(args("s down@12"), json!({"direction": "down", "id": 12}));
    }

    #[test]
    fn malformed_scrolls_are_refused() {
        assert!(parse("s").is_err());
        assert!(parse("s @ 12").is_err());
        assert!(parse("s down lots").is_err());
        assert!(parse("s down 2.5").is_err());
        assert!(parse("s down 3 @").is_err());
    }

    #[test]
    fn drag_reads_both_ends() {
        assert_eq!(
            args("d 17 -> 420,615"),
            json!({"from_id": 17, "to_x": 420.0, "to_y": 615.0, "to_description": "the control at 420,615"})
        );
        assert_eq!(
            args("d \"Report.pdf\" -> \"Trash\""),
            json!({"from_text": "Report.pdf", "from_description": "Report.pdf", "to_text": "Trash", "to_description": "Trash"})
        );
        assert_eq!(args("d 1,2->3"), json!({"from_x": 1.0, "from_y": 2.0, "from_description": "the control at 1,2", "to_id": 3}));
        assert!(parse("d 17 420,615").is_err());
        assert!(parse("d 17 ->").is_err());
        assert!(parse("d -> 4").is_err());
    }

    #[test]
    fn wait_takes_seconds() {
        assert_eq!(args("w 1.5"), json!({"seconds": 1.5}));
        assert_eq!(args("w 3"), json!({"seconds": 3.0}));
        assert!(parse("w").is_err());
        assert!(parse("w soon").is_err());
        assert!(parse("w 1 s").is_err());
    }

    #[test]
    fn open_and_url_unquote_their_argument() {
        assert_eq!(args("o Visual Studio Code"), json!({"name": "Visual Studio Code"}));
        assert_eq!(args("o \"Visual Studio Code\""), json!({"name": "Visual Studio Code"}));
        assert_eq!(args("u https://example.com/a?b=c;d"), json!({"url": "https://example.com/a?b=c;d"}));
        assert_eq!(args("u \"https://example.com/a b\""), json!({"url": "https://example.com/a b"}));
    }

    #[test]
    fn scroll_direction_ignores_case() {
        assert_eq!(args("s Down 3"), json!({"direction": "down", "amount": 3}));
        assert_eq!(args("s UP"), json!({"direction": "up"}));
    }

    #[test]
    fn bang_marks_any_command_sensitive() {
        assert_eq!(parse("!c 42").unwrap(), ("click", json!({"id": 42, "sensitive": true})));
        assert_eq!(parse("! c 42").unwrap(), ("click", json!({"id": 42, "sensitive": true})));
        assert_eq!(parse("  !k return").unwrap(), ("press_keys", json!({"keys": "return", "sensitive": true})));
        for command in ["!t hello", "!dc 3", "!rc 3", "!s down", "!d 1 -> 2", "!o Mail", "!u https://a.b", "!box 3", "!w 1"] {
            assert_eq!(args(command)["sensitive"], true, "{command}");
        }
        assert_eq!(parse("!clear").unwrap(), ("clear", json!({"sensitive": true})));
        assert!(args("c 42").get("sensitive").is_none());
        assert_eq!(args("t !important"), json!({"text": "!important"}));
    }

    #[test]
    fn drawings_take_every_target_form() {
        assert_eq!(args("box 17"), json!({"shape": "box", "id": 17}));
        assert_eq!(args("circle \"Total\" red"), json!({"shape": "circle", "text": "Total", "description": "Total", "color": "red"}));
        assert_eq!(args("circle 500,400"), json!({"shape": "circle", "x": 500.0, "y": 400.0, "description": "the control at 500,400"}));
        assert_eq!(args("underline 230,410,610,430"), json!({"shape": "underline", "rect": [230.0, 410.0, 610.0, 430.0]}));
        assert_eq!(args("highlight 230, 410, 610, 430"), json!({"shape": "highlight", "rect": [230.0, 410.0, 610.0, 430.0]}));
        assert_eq!(args("arrow 17 : Click this"), json!({"shape": "arrow", "id": 17, "note": "Click this"}));
        assert_eq!(args("note 17 : Then pick PDF"), json!({"shape": "note", "id": 17, "note": "Then pick PDF"}));
    }

    #[test]
    fn drawings_need_a_target() {
        for command in ["box", "circle red", "arrow : here", "underline thick", "highlight"] {
            assert!(parse(command).is_err(), "{command}");
        }
    }

    #[test]
    fn style_words_come_in_any_order() {
        let expected = json!({"shape": "box", "id": 17, "color": "red", "weight": "thick", "filled": true, "size": 40.0});
        assert_eq!(args("box 17 red thick filled size 40"), expected);
        assert_eq!(args("box 17 size 40 filled thick red"), expected);
        assert_eq!(args("box 17 thick size 40 red filled"), expected);
    }

    #[test]
    fn style_words_are_read_whatever_their_case() {
        assert_eq!(args("box 17 THIN")["weight"], "thin");
        assert_eq!(args("box 17 bold")["weight"], "bold");
        assert_eq!(args("box 17 Filled")["filled"], true);
        assert_eq!(args("box 17 #FF00aa")["color"], "#FF00aa");
        for color in ["yellow", "blue", "red", "green", "orange", "purple", "pink", "white"] {
            assert_eq!(args(&format!("box 17 {color}"))["color"], color);
        }
    }

    #[test]
    fn words_that_are_not_style_stay_in_the_target() {
        assert_eq!(args("box Save As"), json!({"shape": "box", "text": "Save As", "description": "Save As"}));
        assert_eq!(args("box 17 #12345"), json!({"shape": "box", "text": "17 #12345", "description": "17 #12345"}));
        assert_eq!(args("box 17 size big")["text"], "17 size big");
        let boxed = args("box 17 cursive");
        assert!(boxed.get("hand").is_none());
        assert_eq!(boxed["text"], "17 cursive");
    }

    #[test]
    fn notes_split_at_the_first_colon_outside_quotes() {
        assert_eq!(args("box 17 : at 10:30")["note"], "at 10:30");
        assert_eq!(args("box 17 : \"a: b\"")["note"], "a: b");
        assert_eq!(
            args("box \"Time: now\" : here"),
            json!({"shape": "box", "text": "Time: now", "description": "Time: now", "note": "here"})
        );
        assert!(args("box 17 :").get("note").is_none());
        assert!(args("box 17 :   ").get("note").is_none());
    }

    #[test]
    fn a_note_needs_its_text() {
        assert!(parse("note 17").is_err());
        assert!(parse("note 17 :").is_err());
        assert!(parse("note 17 : \"\"").is_err());
    }

    #[test]
    fn arrows_take_a_tail_point() {
        assert_eq!(
            args("arrow 100,200 -> 300,400,500,600 blue"),
            json!({"shape": "arrow", "from_x": 100.0, "from_y": 200.0, "rect": [300.0, 400.0, 500.0, 600.0], "color": "blue"})
        );
        assert_eq!(
            args("arrow 500,900 -> \"Save\""),
            json!({"shape": "arrow", "from_x": 500.0, "from_y": 900.0, "text": "Save", "description": "Save"})
        );
        assert!(parse("arrow 17 -> 12").is_err());
        assert!(parse("arrow 500,900 ->").is_err());
    }

    #[test]
    fn write_takes_a_hand_and_needs_text() {
        for hand in ["cursive", "script", "brush", "hand", "marker", "chalk", "print"] {
            assert_eq!(args(&format!("write 500,400 {hand} : Sam"))["hand"], hand);
        }
        assert_eq!(args("write 1,2 Fancy : x")["hand"], "fancy");
        assert_eq!(
            args("write 100,100,400,200 : Sam Rivera"),
            json!({"shape": "write", "rect": [100.0, 100.0, 400.0, 200.0], "text_to_write": "Sam Rivera"})
        );
        assert_eq!(args("write \"Name\" : Sam")["text"], "Name");
        assert_eq!(args("write cursive : Hi"), json!({"shape": "write", "hand": "cursive", "text_to_write": "Hi"}));
        assert!(parse("write 500,400").is_err());
        assert!(parse("write 500,400 :").is_err());
    }

    #[test]
    fn path_takes_svg_data_after_the_colon() {
        assert_eq!(args("path : M0 0 L10 10"), json!({"shape": "path", "d": "M0 0 L10 10"}));
        assert_eq!(
            args("path 500,400 size 200 : M0 0 L1 1"),
            json!({"shape": "path", "x": 500.0, "y": 400.0, "description": "the control at 500,400", "size": 200.0, "d": "M0 0 L1 1"})
        );
        assert!(parse("path 300,200,700,600").is_err());
        assert!(parse("path :").is_err());
    }

    #[test]
    fn freehand_lines_need_two_grid_points() {
        assert_eq!(
            args("draw 100,100 140,160 thick red"),
            json!({"shape": "draw", "points": [[100.0, 100.0], [140.0, 160.0]], "weight": "thick", "color": "red"})
        );
        assert!(parse("draw 100,100").is_err());
        assert!(parse("draw").is_err());
        assert!(parse("draw 1,1 here 2,2").is_err());
        assert!(parse("draw 1,1 2").is_err());
    }

    #[test]
    fn clear_ignores_anything_after_it() {
        assert_eq!(parse("clear all").unwrap(), ("clear", json!({})));
    }
}
