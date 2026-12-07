//! Output capping.

/// The first `max` bytes of `text` (cut at a character boundary), and
/// whether anything was cut.
#[must_use]
pub fn head_bytes(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// The last `max` bytes of `text` (cut at a character boundary, then at the
/// next line start when one is near), and whether anything was cut.
#[must_use]
pub fn tail_bytes(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let tail = &text[start..];
    // Start on a whole line when the first newline is close.
    let tail = match tail.find('\n') {
        Some(newline) if newline < 512 && newline + 1 < tail.len() => &tail[newline + 1..],
        _ => tail,
    };
    (tail.to_owned(), true)
}

/// `text` cut to `max` characters with an ellipsis.
#[must_use]
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_and_tail_respect_char_boundaries() {
        let text = "ééééé"; // 10 bytes
        let (head, cut) = head_bytes(text, 5);
        assert!(cut);
        assert_eq!(head, "éé");
        let (tail, cut) = tail_bytes(text, 5);
        assert!(cut);
        assert_eq!(tail, "éé");
        assert_eq!(head_bytes("abc", 10), ("abc".to_owned(), false));
    }

    #[test]
    fn tail_starts_on_a_line() {
        let text = format!("{}\nline two\nline three", "x".repeat(100));
        let (tail, cut) = tail_bytes(&text, 25);
        assert!(cut);
        assert_eq!(tail, "line two\nline three");
    }

    #[test]
    fn truncation_adds_an_ellipsis() {
        assert_eq!(truncate_chars("abcdef", 3), "abc…");
        assert_eq!(truncate_chars("abc", 3), "abc");
    }
}
