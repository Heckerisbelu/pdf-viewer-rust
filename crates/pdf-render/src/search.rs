//! Case-insensitive search in the text of one page.

use crate::PageText;
use pdf_core::{Rect, is_cjk};
use std::ops::Range;

/// Lower case, plain quotes and hyphens, and ligatures spelled out, so that what people type
/// matches what documents contain.
fn fold(c: char, push: &mut dyn FnMut(char)) {
    match c {
        '\u{2018}' | '\u{2019}' => push('\''),
        '\u{201C}' | '\u{201D}' => push('"'),
        '\u{2010}' | '\u{2011}' => push('-'),
        // Full-width letters, digits and punctuation.
        '\u{FF01}'..='\u{FF5E}' => fold(char::from_u32(c as u32 - 0xFEE0).unwrap_or(c), push),
        '\u{FB00}' => "ff".chars().for_each(push),
        '\u{FB01}' => "fi".chars().for_each(push),
        '\u{FB02}' => "fl".chars().for_each(push),
        '\u{FB03}' => "ffi".chars().for_each(push),
        '\u{FB04}' => "ffl".chars().for_each(push),
        c => c.to_lowercase().for_each(push),
    }
}

/// Prepares a query; empty if there is nothing to look for.
pub fn fold_query(query: &str) -> Vec<char> {
    let mut out = vec![];
    let query: Vec<char> = query.trim().chars().collect();
    for (i, &c) in query.iter().enumerate() {
        if !c.is_whitespace() {
            fold(c, &mut |c| out.push(c));
        } else if out.last() != Some(&' ') && space_counts(query[..i].last(), query[i..].iter()) {
            out.push(' ');
        }
    }
    out
}

/// Chinese and Japanese are written without spaces. Those that line breaks and the
/// spacing of letters leave in a document are ignored.
fn space_counts<'a>(before: Option<&char>, mut after: impl Iterator<Item = &'a char>) -> bool {
    let spaceless = |c: &char| is_cjk(*c) && !matches!(*c, '\u{AC00}'..='\u{D7AF}');
    !before.is_some_and(spaceless) && !after.find(|c| !c.is_whitespace()).is_some_and(spaceless)
}

/// Whether `text` contains the query, compared like the text of a page.
pub fn contains(text: &str, query: &str) -> bool {
    let (text, query) = (fold_query(text), fold_query(query));
    !query.is_empty() && text.windows(query.len()).any(|w| w == query)
}

/// All places where the folded query occurs, one rect per line of each.
pub fn find(text: &PageText, query: &[char], limit: usize) -> Vec<Vec<Rect>> {
    if query.is_empty() {
        return vec![];
    }
    // A hyphen at a line end may belong to the word or only split it: accept both.
    let mut found = matches(text, query, false);
    if text.chars.windows(2).any(|w| w[0].ch == '-' && w[1].ch == '\n') {
        found.extend(matches(text, query, true));
        found.sort_by_key(|r| (r.start, r.end));
        found.dedup();
    }
    found.truncate(limit);
    found.into_iter().map(|r| text.rects(r)).filter(|r| !r.is_empty()).collect()
}

fn matches(text: &PageText, query: &[char], join_hyphenated: bool) -> Vec<Range<usize>> {
    // Folded characters, each with the index of the character it came from.
    let mut folded: Vec<(char, usize)> = Vec::with_capacity(text.chars.len());
    let mut i = 0;
    while i < text.chars.len() {
        let c = text.chars[i].ch;
        if c == '-' && text.chars.get(i + 1).is_some_and(|n| n.ch == '\n') {
            if !join_hyphenated {
                folded.push(('-', i));
            }
            i += 2;
            continue;
        }
        if c.is_whitespace() {
            let before = i.checked_sub(1).map(|i| &text.chars[i].ch);
            if folded.last().is_some_and(|l| l.0 != ' ') && space_counts(before, text.chars[i..].iter().map(|c| &c.ch)) {
                folded.push((' ', i));
            }
        } else if c != '\u{AD}' {
            fold(c, &mut |c| folded.push((c, i)));
        }
        i += 1;
    }
    let mut found = vec![];
    let mut at = 0;
    while at + query.len() <= folded.len() {
        let window = &folded[at..at + query.len()];
        if window.iter().map(|f| &f.0).eq(query) {
            found.push(window[0].1..window[window.len() - 1].1 + 1);
            at += query.len();
        } else {
            at += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextChar;

    fn page(lines: &[&str]) -> PageText {
        let mut chars = vec![];
        for (n, line) in lines.iter().enumerate() {
            if n > 0 {
                chars.push(TextChar { ch: '\n', rect: Rect::default() });
            }
            for (i, ch) in line.chars().enumerate() {
                let (x0, y0) = (i as f32 * 10.0, n as f32 * 14.0);
                chars.push(TextChar { ch, rect: Rect { x0, y0, x1: x0 + 10.0, y1: y0 + 12.0 } });
            }
        }
        PageText { chars }
    }

    fn count(lines: &[&str], query: &str) -> usize {
        find(&page(lines), &fold_query(query), 100).len()
    }

    #[test]
    fn ignores_case_and_finds_every_occurrence() {
        assert_eq!(count(&["The cat, the Dog, THE end"], "the"), 3);
        assert_eq!(count(&["ÉCOLE"], "école"), 1);
        assert_eq!(count(&["aaaa"], "aa"), 2);
        assert_eq!(count(&["abc"], "  "), 0);
        assert_eq!(count(&["abc"], "abcd"), 0);
    }

    #[test]
    fn matches_over_line_breaks_with_one_rect_per_line() {
        let hits = find(&page(&["one two", "three"]), &fold_query("two  three"), 100);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].len(), 2);
        assert_eq!(count(&["an exam-", "ple of a well-", "known word"], "example"), 1);
        assert_eq!(count(&["an exam-", "ple of a well-", "known word"], "well-known"), 1);
        assert_eq!(count(&["an exam-", "ple of a well-", "known word"], "word"), 1);
    }

    #[test]
    fn matches_ligatures_and_curly_quotes() {
        assert_eq!(count(&["the o\u{FB03}ce isn\u{2019}t open"], "office isn't"), 1);
        assert_eq!(count(&["at\u{2010}will"], "At-Will"), 1);
    }

    #[test]
    fn chinese_matches_over_line_breaks_and_stray_spaces() {
        assert_eq!(count(&["我们今天", "去公园"], "今天去公园"), 1);
        assert_eq!(count(&["我 们 今 天"], "我们今天"), 1);
        assert_eq!(count(&["我们今天"], "我们 今天"), 1);
        assert_eq!(count(&["打开 PDF 文件"], "pdf文件"), 1);
        assert_eq!(count(&["ＰＤＦ（一）"], "pdf(一)"), 1);
        assert_eq!(count(&["한국어 문서"], "한국어문서"), 0);
        assert_eq!(count(&["two  words"], "two words"), 1);
    }
}
