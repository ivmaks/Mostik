//! The words of a message field whose spelling Mostik checks itself (#99): words of letters, with
//! a hyphen or an apostrophe between letters (`кто-то`, `don't`). What is not prose is left out:
//! a mention or tag (`@ivan`, `#news`), an emoji code (`:smile:`), and any token with digits,
//! dots, slashes or other signs inside it, such as an address, a file name, a time or `snake_case`.

use std::ops::Range;

/// The longest word sent for checking, in characters: a longer one is not a word.
pub const WORD_MAX: usize = 64;

/// Byte ranges of the words of `text` to check, in order.
pub fn words(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    for token in text.split(|c: char| c.is_whitespace() || c == '\u{200B}') {
        let start = at;
        at += token.len() + text[start + token.len()..].chars().next().map_or(0, char::len_utf8);
        if let Some(word) = word_of(token) {
            out.push(start + word.start..start + word.end);
        }
    }
    out
}

/// The word of a whitespace-separated token, without the punctuation around it, if it is one.
fn word_of(token: &str) -> Option<Range<usize>> {
    let start = token.find(char::is_alphanumeric)?;
    let end = token
        .rfind(char::is_alphanumeric)
        .map(|i| i + token[i..].chars().next().map_or(0, char::len_utf8))?;
    let (lead, core) = (&token[..start], &token[start..end]);
    // A mention, a tag or an emoji code.
    if lead.ends_with(['@', '#', ':']) {
        return None;
    }
    let mut prev = None;
    for c in core.chars() {
        let joint = matches!(c, '-' | '\'' | '’');
        if !(c.is_alphabetic() || joint && prev.is_some_and(char::is_alphabetic)) {
            return None;
        }
        prev = Some(c);
    }
    (core.chars().count() <= WORD_MAX).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> Vec<&str> {
        words(text).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn words_go_without_the_punctuation_around_them() {
        assert_eq!(
            list("Привет, мир! «Ёлка» (и) слово…"),
            ["Привет", "мир", "Ёлка", "и", "слово"]
        );
        assert_eq!(list("  hello\nworld\u{200B}again  "), ["hello", "world", "again"]);
        assert_eq!(list(""), Vec::<&str>::new());
    }

    #[test]
    fn a_hyphen_or_an_apostrophe_between_letters_stays_in_the_word() {
        assert_eq!(
            list("кто-то don't it’s -- - 'quoted'"),
            ["кто-то", "don't", "it’s", "quoted"]
        );
        assert_eq!(list("пол--слова"), Vec::<&str>::new());
    }

    #[test]
    fn mentions_codes_and_technical_tokens_are_not_checked() {
        let text = "@ivan #news :smile: example.com 10:30 a/b snake_case v2 3d 50% ok";
        assert_eq!(list(text), ["ok"]);
    }

    #[test]
    fn a_very_long_run_of_letters_is_not_a_word() {
        let long = "а".repeat(WORD_MAX + 1);
        assert!(list(&long).is_empty());
        assert_eq!(list(&"а".repeat(WORD_MAX)).len(), 1);
    }

    #[test]
    fn ranges_point_into_the_text() {
        let text = "ёж и «кот»";
        assert_eq!(words(text), [0..4, 5..7, 10..16]);
    }
}
