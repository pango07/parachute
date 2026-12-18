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
/// newline or a `;` outside double quotes; the last one ends with the text.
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
                b'\n' | b';' if !self.in_quote => {
                    let cmd = text[self.start..i].trim();
                    if !cmd.is_empty() {
                        done.push(cmd.to_string());
                    }
                    self.start = i + 1;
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
        "u" | "url" => ("open_url", object(json!({"url": rest}))),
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
    let direction = words.next().context("scroll as `s down 5`")?;
    if !matches!(direction, "up" | "down" | "left" | "right") {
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
}
