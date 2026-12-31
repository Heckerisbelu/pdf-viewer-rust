//! Hit-testing and selection over the characters of one page.

use pdf_core::{Pt, Rect, is_cjk};
use std::ops::Range;

#[derive(Clone, Debug)]
pub struct TextChar {
    pub ch: char,
    pub rect: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct PageText {
    /// Reading order as reported by PDFium, including line breaks (empty rects).
    pub chars: Vec<TextChar>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    pub text: String,
    /// One rect per selected line.
    pub rects: Vec<Rect>,
}

/// Characters that belong together on one line, excluding the line break.
struct Line {
    range: Range<usize>,
    rect: Rect,
    /// The text runs up or down the page as displayed.
    vertical: bool,
    /// The text runs right to left (or bottom to top).
    reversed: bool,
}

fn has_box(r: &Rect) -> bool {
    r.width() > 0.0 && r.height() > 0.0
}

/// Distance from `v` to the interval, zero inside it.
fn outside(v: f32, lo: f32, hi: f32) -> f32 {
    (lo - v).max(v - hi).max(0.0)
}

impl PageText {
    /// Text between the characters nearest two points (either order).
    pub fn select(&self, a: Pt, b: Pt) -> Selection {
        let lines = self.lines();
        let blocks = blocks(&lines);
        match (self.caret(&lines, &blocks, a), self.caret(&lines, &blocks, b)) {
            (Some(a), Some(b)) => self.selection_in(&lines, a.min(b)..a.max(b)),
            _ => Selection::default(),
        }
    }

    pub fn word_at(&self, p: Pt) -> Selection {
        let Some(hit) = self.chars.iter().position(|c| has_box(&c.rect) && c.rect.contains(p)) else {
            return Selection::default();
        };
        let lines = self.lines();
        let Some(line) = lines.iter().find(|l| l.range.contains(&hit)) else {
            return Selection::default();
        };
        let in_word = |i: usize| {
            let c = self.chars[i].ch;
            // Chinese has no spaces, so a run of it is selected, without Latin words in it.
            if is_cjk(c) != is_cjk(self.chars[hit].ch) {
                return false;
            }
            c.is_alphanumeric() || c == '_' || (matches!(c, '\'' | '\u{2019}') && i != line.range.start)
        };
        let (mut start, mut end) = (hit, hit + 1);
        if in_word(hit) {
            while start > line.range.start && in_word(start - 1) {
                start -= 1;
            }
            while end < line.range.end && in_word(end) {
                end += 1;
            }
            // Apostrophes belong inside words, not around them.
            while start < hit && !self.chars[start].ch.is_alphanumeric() && self.chars[start].ch != '_' {
                start += 1;
            }
            while end > hit + 1 && !self.chars[end - 1].ch.is_alphanumeric() && self.chars[end - 1].ch != '_' {
                end -= 1;
            }
        }
        self.selection_in(&lines, start..end)
    }

    pub fn is_over_text(&self, p: Pt) -> bool {
        self.chars.iter().any(|c| has_box(&c.rect) && c.rect.contains(p))
    }

    /// One rect per line for a range of characters.
    pub(crate) fn rects(&self, range: Range<usize>) -> Vec<Rect> {
        self.selection_in(&self.lines(), range).rects
    }

    fn selection_in(&self, lines: &[Line], range: Range<usize>) -> Selection {
        let rects = lines
            .iter()
            .filter_map(|l| {
                let (start, end) = (l.range.start.max(range.start), l.range.end.min(range.end));
                self.chars.get(start..end).and_then(bounds)
            })
            .collect();
        Selection { text: self.chars[range].iter().map(|c| c.ch).collect(), rects }
    }

    /// Position between characters closest to `p`, as an index into `chars`.
    fn caret(&self, lines: &[Line], blocks: &[Block], p: Pt) -> Option<usize> {
        let distance = |b: &Block| {
            let (dx, dy) = (outside(p.x, b.rect.x0, b.rect.x1), outside(p.y, b.rect.y0, b.rect.y1));
            dx * dx + dy * dy
        };
        let block = blocks.iter().min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
        let across_and_along = |l: &Line| {
            let dx = outside(p.x, l.rect.x0, l.rect.x1);
            let dy = outside(p.y, l.rect.y0, l.rect.y1);
            if l.vertical { (dx, dy) } else { (dy, dx) }
        };
        let line = lines[block.lines.clone()].iter().min_by(|a, b| {
            let (a, b) = (across_and_along(a), across_and_along(b));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        })?;
        // Passing the middle of a character moves the position behind it.
        let mut caret = line.range.start;
        for i in line.range.clone() {
            let r = &self.chars[i].rect;
            if !has_box(r) {
                continue;
            }
            let middle = if line.vertical { (r.y0 + r.y1) / 2.0 } else { (r.x0 + r.x1) / 2.0 };
            let at = if line.vertical { p.y } else { p.x };
            if (at > middle) != line.reversed {
                caret = i + 1;
            }
        }
        Some(caret)
    }

    fn lines(&self) -> Vec<Line> {
        let mut lines = vec![];
        let mut start = 0;
        for end in 0..=self.chars.len() {
            if end == self.chars.len() || self.chars[end].ch == '\n' {
                self.split_run(start..end, &mut lines);
                start = end + 1;
            }
        }
        lines
    }

    /// Splits text without line breaks wherever it visibly jumps to another line.
    fn split_run(&self, run: Range<usize>, lines: &mut Vec<Line>) {
        let vertical = self.is_vertical(run.clone());
        let mut start = run.start;
        let mut current: Option<Rect> = None;
        for i in run.clone() {
            let r = self.chars[i].rect;
            if !has_box(&r) {
                continue;
            }
            let same_line = current.is_none_or(|c| {
                if vertical {
                    r.x0 < c.x1 && r.x1 > c.x0
                } else {
                    r.y0 < c.y1 && r.y1 > c.y0
                }
            });
            if same_line {
                current = Some(current.map_or(r, |c| c.union(&r)));
            } else {
                self.push_line(start..i, vertical, lines);
                start = i;
                current = Some(r);
            }
        }
        self.push_line(start..run.end, vertical, lines);
    }

    fn push_line(&self, range: Range<usize>, vertical: bool, lines: &mut Vec<Line>) {
        let Some(rect) = bounds(&self.chars[range.clone()]) else { return };
        let mut boxes = self.chars[range.clone()].iter().map(|c| c.rect).filter(has_box);
        let first = boxes.next().unwrap_or(rect);
        let last = boxes.next_back().unwrap_or(first);
        let reversed = if vertical { last.y0 < first.y0 } else { last.x0 < first.x0 };
        lines.push(Line { range, rect, vertical, reversed });
    }

    /// Whether most steps from one character to the next go up or down.
    fn is_vertical(&self, run: Range<usize>) -> bool {
        let (mut across, mut down, mut last) = (0.0f32, 0.0f32, None::<Rect>);
        for c in self.chars[run].iter().filter(|c| has_box(&c.rect)) {
            if let Some(l) = last {
                // Limit each step so a jump to a new line does not decide the matter.
                let limit = l.height().max(l.width());
                across += ((c.rect.x0 + c.rect.x1) - (l.x0 + l.x1)).abs().min(limit);
                down += ((c.rect.y0 + c.rect.y1) - (l.y0 + l.y1)).abs().min(limit);
            }
            last = Some(c.rect);
        }
        down > across
    }
}

/// Neighbouring lines of one column or paragraph, so that pointing beside a short
/// line still picks that line rather than a longer one above it.
struct Block {
    lines: Range<usize>,
    rect: Rect,
}

fn blocks(lines: &[Line]) -> Vec<Block> {
    let mut blocks: Vec<Block> = vec![];
    for (i, line) in lines.iter().enumerate() {
        if let Some(block) = blocks.last_mut() {
            let last = &lines[i - 1];
            let r = &line.rect;
            // The gap and thickness are measured across the direction of reading.
            let (overlaps, gap, thickness) = if line.vertical {
                let gap = outside(r.x0, last.rect.x0, last.rect.x1).min(outside(r.x1, last.rect.x0, last.rect.x1));
                (r.y0 < block.rect.y1 && r.y1 > block.rect.y0, gap, r.width().max(last.rect.width()))
            } else {
                let gap = if r.y1 > last.rect.y0 { r.y0 - last.rect.y1 } else { f32::MAX };
                (r.x0 < block.rect.x1 && r.x1 > block.rect.x0, gap, r.height().max(last.rect.height()))
            };
            if line.vertical == last.vertical && overlaps && gap < thickness {
                block.rect = block.rect.union(r);
                block.lines.end = i + 1;
                continue;
            }
        }
        blocks.push(Block { lines: i..i + 1, rect: line.rect });
    }
    blocks
}

fn bounds(chars: &[TextChar]) -> Option<Rect> {
    chars.iter().map(|c| c.rect).filter(has_box).reduce(|a, b| a.union(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lays out lines of 10 x 12 pt characters starting at the given positions.
    fn page(lines: &[(f32, f32, &str)]) -> PageText {
        let mut chars = vec![];
        for (n, (x, y, s)) in lines.iter().enumerate() {
            if n > 0 {
                chars.push(TextChar { ch: '\n', rect: Rect::default() });
            }
            for (i, ch) in s.chars().enumerate() {
                let x0 = x + 10.0 * i as f32;
                chars.push(TextChar { ch, rect: Rect { x0, y0: *y, x1: x0 + 10.0, y1: y + 12.0 } });
            }
        }
        PageText { chars }
    }

    #[test]
    fn selects_part_of_a_line_in_either_direction() {
        let t = page(&[(0.0, 0.0, "hello world")]);
        let s = t.select(Pt::new(1.0, 6.0), Pt::new(49.0, 6.0));
        assert_eq!(s.text, "hello");
        assert_eq!(s.rects, [Rect { x0: 0.0, y0: 0.0, x1: 50.0, y1: 12.0 }]);
        assert_eq!(t.select(Pt::new(49.0, 6.0), Pt::new(1.0, 6.0)), s);
        assert_eq!(t.select(Pt::new(3.0, 6.0), Pt::new(4.0, 6.0)), Selection::default());
    }

    #[test]
    fn selects_across_lines_with_one_rect_each() {
        let t = page(&[(0.0, 0.0, "first line"), (0.0, 14.0, "second"), (0.0, 28.0, "third line")]);
        let s = t.select(Pt::new(61.0, 5.0), Pt::new(49.0, 33.0));
        assert_eq!(s.text, "line\nsecond\nthird");
        assert_eq!(s.rects.len(), 3);
        // Far to the right of the short second line: that line, not a longer neighbour.
        let s = t.select(Pt::new(0.0, 5.0), Pt::new(99.0, 20.0));
        assert_eq!(s.text, "first line\nsecond");
        // Above the first and below the last line.
        assert_eq!(t.select(Pt::new(0.0, -50.0), Pt::new(500.0, 500.0)).text, "first line\nsecond\nthird line");
    }

    #[test]
    fn a_drag_in_one_column_stays_in_it() {
        let t = page(&[(0.0, 0.0, "aaaa"), (0.0, 14.0, "bbbb"), (200.0, 0.0, "cccc"), (200.0, 14.0, "dddd")]);
        assert_eq!(t.select(Pt::new(0.0, 5.0), Pt::new(60.0, 20.0)).text, "aaaa\nbbbb");
        assert_eq!(t.select(Pt::new(201.0, 5.0), Pt::new(239.0, 20.0)).text, "cccc\ndddd");
    }

    #[test]
    fn double_click_picks_a_word() {
        let t = page(&[(0.0, 0.0, "say 'don't' now, ok")]);
        assert_eq!(t.word_at(Pt::new(65.0, 6.0)).text, "don't");
        assert_eq!(t.word_at(Pt::new(125.0, 6.0)).text, "now");
        assert_eq!(t.word_at(Pt::new(155.0, 6.0)).text, ",");
        assert_eq!(t.word_at(Pt::new(65.0, 60.0)), Selection::default());
        let t = page(&[(0.0, 0.0, "用PDF文件，好")]);
        assert_eq!(t.word_at(Pt::new(25.0, 6.0)).text, "PDF");
        assert_eq!(t.word_at(Pt::new(45.0, 6.0)).text, "文件");
    }

    #[test]
    fn right_to_left_and_vertical_lines_select_naturally() {
        let mut rtl = page(&[(0.0, 0.0, "abcd")]);
        for (i, c) in rtl.chars.iter_mut().enumerate() {
            c.rect = Rect { x0: 30.0 - 10.0 * i as f32, y0: 0.0, x1: 40.0 - 10.0 * i as f32, y1: 12.0 };
        }
        assert_eq!(rtl.select(Pt::new(39.0, 6.0), Pt::new(21.0, 6.0)).text, "ab");
        let mut down = page(&[(0.0, 0.0, "abcd")]);
        for (i, c) in down.chars.iter_mut().enumerate() {
            c.rect = Rect { x0: 50.0, y0: 10.0 * i as f32, x1: 62.0, y1: 10.0 * i as f32 + 10.0 };
        }
        let s = down.select(Pt::new(55.0, 1.0), Pt::new(55.0, 29.0));
        assert_eq!((s.text.as_str(), s.rects.len()), ("abc", 1));
    }

    #[test]
    fn empty_pages_select_nothing() {
        let t = PageText::default();
        assert_eq!(t.select(Pt::new(0.0, 0.0), Pt::new(9.0, 9.0)), Selection::default());
        assert!(!t.is_over_text(Pt::new(0.0, 0.0)));
    }
}
