/// How well `text` matches `query`, case-insensitively: 100 exact, 80 a whole
/// word or phrase inside it, 70 a prefix, 50 any substring of 3+ characters.
pub fn score(text: &str, query: &str) -> Option<i32> {
    let text = text.trim().to_lowercase();
    let query = query.trim().to_lowercase();
    if query.is_empty() || text.is_empty() {
        return None;
    }
    if text == query {
        return Some(100);
    }
    if let Some(i) = whole_word(&text, &query) {
        return Some(if i == 0 { 85 } else { 80 });
    }
    if text.starts_with(&query) {
        return Some(70);
    }
    (query.chars().count() >= 3 && text.contains(&query)).then_some(50)
}

/// Byte offset of `query` in `text` where it is not part of a longer word.
pub fn whole_word(text: &str, query: &str) -> Option<usize> {
    text.match_indices(query).map(|(i, _)| i).find(|&i| {
        let before = text[..i].chars().next_back();
        let after = text[i + query.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

const FILLER: &[&str] = &[
    "the", "a", "an", "of", "to", "in", "on", "at", "for", "and", "or", "with", "near", "icon", "button",
    "link", "field", "box", "item", "menu", "tab", "top", "bottom", "left", "right", "corner", "side",
    "middle", "center", "area", "bar", "next", "above", "below", "small", "large", "blue", "grey", "gray",
];

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 1 && !FILLER.contains(w))
        .map(|w| w.strip_suffix('s').filter(|s| s.len() > 2).unwrap_or(w).to_string())
        .collect()
}

/// How many meaningful words of `label` appear in `description`. Position
/// and styling words are ignored: they describe where, not what.
pub fn overlap(label: &str, description: &str) -> usize {
    let wanted = words(description);
    let mut label_words = words(label);
    label_words.dedup();
    label_words.iter().filter(|w| wanted.contains(w)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_meaningful_overlap() {
        assert_eq!(overlap("Toggle right sidebar", "the sidebar toggle icon at the top right"), 2);
        assert_eq!(overlap("Chat settings", "gear icon for settings"), 1);
        assert_eq!(overlap("New tab", "plus button at the top"), 0);
    }

    #[test]
    fn ranks_matches() {
        assert_eq!(score("Send", "send"), Some(100));
        assert_eq!(score("Send Later", "send"), Some(85));
        assert_eq!(score("Quick Send", "send"), Some(80));
        assert_eq!(score("Sender", "send"), Some(70));
        assert_eq!(score("Resend", "send"), Some(50));
        assert_eq!(score("Cancel", "send"), None);
    }
}
