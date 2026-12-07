//! Non-overlapping case-insensitive matches expressed in original UTF-8 byte offsets.
use std::ops::Range;

pub fn ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let lower = text.to_lowercase();
    let needle = query.to_lowercase();
    // Matches arrive in order. Walk original characters only as far as the
    // current match, including the whole character when lowercasing expanded it.
    let mut chars = text.char_indices();
    let (mut source_start, mut source_end, mut lower_end) = (0, 0, 0);
    let mut advance = |source_start: &mut usize, source_end: &mut usize, lower_end: &mut usize| {
        let (offset, ch) = chars
            .next()
            .expect("lowercase offset must belong to the original text");
        *source_start = offset;
        *source_end = offset + ch.len_utf8();
        *lower_end += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
    };
    let mut result = Vec::new();
    let mut consumed = 0;
    for (index, _) in lower.match_indices(&needle) {
        while lower_end <= index {
            advance(&mut source_start, &mut source_end, &mut lower_end);
        }
        let start = source_start.max(consumed);
        while lower_end < index + needle.len() {
            advance(&mut source_start, &mut source_end, &mut lower_end);
        }
        if source_end > consumed {
            result.push(start..source_end);
            consumed = source_end;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn matches<'a>(text: &'a str, query: &str) -> Vec<&'a str> {
        ranges(text, query)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }
    #[test]
    fn literal_non_overlapping_matches_preserve_original_content() {
        assert_eq!(matches("AaAa <B>&", "aa"), ["Aa", "Aa"]);
        assert_eq!(matches("<B>&", "<b>"), ["<B>"]);
        assert_eq!(matches("aaaa", "aaa"), ["aaa"]);
        assert!(ranges("text", "").is_empty());
        assert!(ranges("text", "missing").is_empty());
    }
    #[test]
    fn unicode_expansion_and_context_preserve_byte_boundaries() {
        assert_eq!(matches("😀İ中文İ", "i"), ["İ", "İ"]);
        assert_eq!(matches("İi", "\u{307}"), ["İ"]);
        assert_eq!(matches("😀中文😀", "😀"), ["😀", "😀"]);
        assert_eq!(matches("ΟΣ", "ος"), ["ΟΣ"]);
        assert_eq!(matches("中文中文", "中文"), ["中文", "中文"]);
        assert_eq!(matches("İAİB", "aİ"), ["Aİ"]);
    }
}
