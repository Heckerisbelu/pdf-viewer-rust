//! Pure helpers with no window or PDF state: page layout, coordinate mapping,
//! page ranges and reordering.

use eframe::egui::{Pos2, Rect as ERect, Vec2, pos2, vec2};
use pdf_core::{Pt, Rect};

/// Logical pixels per PDF point at 100 % (96 px per inch).
pub const ZOOM_100: f32 = 96.0 / 72.0;
pub const MIN_ZOOM: f32 = 0.08 * ZOOM_100;
pub const MAX_ZOOM: f32 = 32.0 * ZOOM_100;
pub const PAGE_GAP: f32 = 14.0;
pub const MARGIN: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomMode {
    Custom,
    FitWidth,
    FitPage,
}

/// Positions of all pages in scroll-content coordinates.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub pages: Vec<ERect>,
    pub size: Vec2,
}

impl Layout {
    pub fn new(sizes: &[(f32, f32)], zoom: f32, viewport: Vec2) -> Self {
        let widest = sizes.iter().map(|s| s.0 * zoom).fold(0.0, f32::max);
        let content_w = (widest + 2.0 * MARGIN).max(viewport.x);
        let mut y = MARGIN;
        let pages: Vec<ERect> = sizes
            .iter()
            .map(|&(w, h)| {
                let size = vec2(w * zoom, h * zoom);
                let r = ERect::from_min_size(pos2((content_w - size.x) / 2.0, y), size);
                y += size.y + PAGE_GAP;
                r
            })
            .collect();
        Self { pages, size: vec2(content_w, (y - PAGE_GAP + MARGIN).max(viewport.y)) }
    }

    /// Indices of pages overlapping the vertical span.
    pub fn visible(&self, y0: f32, y1: f32) -> std::ops::Range<usize> {
        let start = self.pages.partition_point(|r| r.max.y < y0);
        let end = self.pages.partition_point(|r| r.min.y <= y1);
        start..end.max(start)
    }

    /// The page under `y`, or the nearest one.
    pub fn page_at(&self, y: f32) -> usize {
        let i = self.pages.partition_point(|r| r.max.y + PAGE_GAP / 2.0 < y);
        i.min(self.pages.len().saturating_sub(1))
    }
}

/// Maps between one page's view space and the screen.
#[derive(Clone, Copy, Debug)]
pub struct PageMap {
    pub rect: ERect,
    pub zoom: f32,
}

impl PageMap {
    pub fn to_screen(self, p: Pt) -> Pos2 {
        self.rect.min + vec2(p.x, p.y) * self.zoom
    }
    pub fn to_page(self, p: Pos2) -> Pt {
        let v = (p - self.rect.min) / self.zoom;
        Pt::new(v.x, v.y)
    }
    /// Like `to_page`, limited to the page area.
    pub fn to_page_clamped(self, p: Pos2) -> Pt {
        self.to_page(self.rect.clamp(p))
    }
    pub fn rect_to_screen(self, r: Rect) -> ERect {
        ERect::from_min_max(self.to_screen(Pt::new(r.x0, r.y0)), self.to_screen(Pt::new(r.x1, r.y1)))
    }
}

/// Scroll offset that keeps the document point under `pointer` (relative to the
/// viewport) in place when the zoom changes. Page gaps do not scale, so the anchor
/// is expressed relative to its page.
pub fn anchored_offset(old: &Layout, new: &Layout, offset: Vec2, pointer: Vec2) -> Vec2 {
    if old.pages.is_empty() || old.pages.len() != new.pages.len() {
        return offset;
    }
    let content = pos2(offset.x + pointer.x, offset.y + pointer.y);
    let page = old.page_at(content.y);
    let (o, n) = (old.pages[page], new.pages[page]);
    let scale = n.height() / o.height().max(0.001);
    // Inside the page the offset scales; the fixed gap around it does not.
    let map = |c: f32, omin: f32, omax: f32, nmin: f32, nmax: f32| {
        if c < omin {
            nmin - (omin - c)
        } else if c > omax {
            nmax + (c - omax)
        } else {
            nmin + (c - omin) * scale
        }
    };
    vec2(
        map(content.x, o.min.x, o.max.x, n.min.x, n.max.x) - pointer.x,
        map(content.y, o.min.y, o.max.y, n.min.y, n.max.y) - pointer.y,
    )
}

pub fn fit_zoom(mode: ZoomMode, page: (f32, f32), viewport: Vec2) -> Option<f32> {
    let w = (viewport.x - 2.0 * MARGIN).max(20.0) / page.0.max(1.0);
    let h = (viewport.y - 2.0 * MARGIN).max(20.0) / page.1.max(1.0);
    match mode {
        ZoomMode::Custom => None,
        ZoomMode::FitWidth => Some(w.clamp(MIN_ZOOM, MAX_ZOOM)),
        ZoomMode::FitPage => Some(w.min(h).clamp(MIN_ZOOM, MAX_ZOOM)),
    }
}

/// Next step up or down from the current zoom, in familiar percentages.
pub fn zoom_step(zoom: f32, up: bool) -> f32 {
    const STEPS: [f32; 17] =
        [0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 16.0, 32.0];
    let pct = zoom / ZOOM_100;
    let next = if up {
        STEPS.iter().copied().find(|s| *s > pct * 1.01)
    } else {
        STEPS.iter().rev().copied().find(|s| *s < pct * 0.99)
    };
    next.unwrap_or(pct).clamp(MIN_ZOOM / ZOOM_100, MAX_ZOOM / ZOOM_100) * ZOOM_100
}

/// Parses "1-3, 5, 8-" (1-based, inclusive) into sorted 0-based page numbers.
pub fn parse_ranges(text: &str, count: usize) -> Result<Vec<usize>, String> {
    let number = |s: &str| -> Result<usize, String> {
        let n: usize = s.trim().parse().map_err(|_| format!("“{}” is not a page number", s.trim()))?;
        if n == 0 || n > count {
            return Err(format!("There is no page {n}; the document has {count}"));
        }
        Ok(n)
    };
    let mut pages = std::collections::BTreeSet::new();
    for part in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once(['-', '–']) {
            Some((a, b)) => (
                if a.trim().is_empty() { 1 } else { number(a)? },
                if b.trim().is_empty() { count } else { number(b)? },
            ),
            None => (number(part)?, number(part)?),
        };
        if a > b {
            return Err(format!("“{part}” runs backwards"));
        }
        pages.extend(a - 1..b);
    }
    if pages.is_empty() {
        return Err("Type page numbers such as 1-3, 5".into());
    }
    Ok(pages.into_iter().collect())
}

/// Formats sorted 0-based pages as "1-3, 5".
pub fn format_ranges(pages: &[usize]) -> String {
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < pages.len() {
        let mut j = i;
        while j + 1 < pages.len() && pages[j + 1] == pages[j] + 1 {
            j += 1;
        }
        out.push(if i == j { format!("{}", pages[i] + 1) } else { format!("{}-{}", pages[i] + 1, pages[j] + 1) });
        i = j + 1;
    }
    out.join(", ")
}

/// New order (as old indices) after dropping `selected` in front of old index `before`.
pub fn reorder(count: usize, selected: &[usize], before: usize) -> Vec<usize> {
    let is_sel = |i: &usize| selected.contains(i);
    let mut order: Vec<usize> = (0..before.min(count)).filter(|i| !is_sel(i)).collect();
    order.extend((0..count).filter(is_sel));
    order.extend((before.min(count)..count).filter(|i| !is_sel(i)));
    order
}

/// Bounding box of strokes, and the strokes scaled into 0..1 x 0..1.
pub fn normalise_strokes(strokes: &[Vec<Pos2>]) -> Option<(Vec<Vec<Pt>>, f32)> {
    let mut b = ERect::NOTHING;
    for p in strokes.iter().flatten() {
        b.extend_with(*p);
    }
    if !b.is_finite() || b.width().max(b.height()) < 4.0 {
        return None;
    }
    let (w, h) = (b.width().max(1.0), b.height().max(1.0));
    let out = strokes
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.iter().map(|p| Pt::new((p.x - b.min.x) / w, (p.y - b.min.y) / h)).collect())
        .collect();
    Some((out, w / h))
}

/// Applies a resize handle drag. `hx`/`hy` are -1, 0 or 1 for the grabbed side.
pub fn resize_rect(r: Rect, hx: i8, hy: i8, dx: f32, dy: f32, keep_aspect: bool) -> Rect {
    const MIN: f32 = 6.0;
    let mut o = r;
    match hx {
        -1 => o.x0 = (r.x0 + dx).min(r.x1 - MIN),
        1 => o.x1 = (r.x1 + dx).max(r.x0 + MIN),
        _ => {}
    }
    match hy {
        -1 => o.y0 = (r.y0 + dy).min(r.y1 - MIN),
        1 => o.y1 = (r.y1 + dy).max(r.y0 + MIN),
        _ => {}
    }
    if keep_aspect && hx != 0 && hy != 0 && r.width() > 0.0 && r.height() > 0.0 {
        let s = (o.width() / r.width()).max(o.height() / r.height());
        let (w, h) = (r.width() * s, r.height() * s);
        if hx < 0 { o.x0 = o.x1 - w } else { o.x1 = o.x0 + w }
        if hy < 0 { o.y0 = o.y1 - h } else { o.y1 = o.y0 + h }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_centres_pages_and_finds_them() {
        let l = Layout::new(&[(100.0, 200.0), (300.0, 100.0)], 2.0, vec2(1000.0, 500.0));
        assert_eq!(l.size.x, 1000.0);
        assert_eq!(l.pages[0], ERect::from_min_size(pos2(400.0, MARGIN), vec2(200.0, 400.0)));
        assert_eq!(l.pages[1].min, pos2(200.0, MARGIN + 400.0 + PAGE_GAP));
        assert_eq!(l.visible(0.0, 100.0), 0..1);
        assert_eq!(l.visible(300.0, 500.0), 0..2);
        assert_eq!(l.visible(500.0, 600.0), 1..2);
        assert_eq!(l.page_at(0.0), 0);
        assert_eq!(l.page_at(1e6), 1);
        assert_eq!(Layout::new(&[], 1.0, vec2(10.0, 10.0)).page_at(5.0), 0);
    }

    #[test]
    fn page_map_round_trips() {
        let m = PageMap { rect: ERect::from_min_size(pos2(50.0, 80.0), vec2(200.0, 400.0)), zoom: 2.0 };
        assert_eq!(m.to_page(m.to_screen(Pt::new(12.5, 60.0))), Pt::new(12.5, 60.0));
        assert_eq!(m.to_page_clamped(pos2(0.0, 1000.0)), Pt::new(0.0, 200.0));
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer() {
        let sizes = vec![(612.0, 792.0); 20];
        let vp = vec2(900.0, 700.0);
        for (z0, z1) in [(1.0, 1.7), (2.0, 0.9), (3.0, 3.3)] {
            let (a, b) = (Layout::new(&sizes, z0, vp), Layout::new(&sizes, z1, vp));
            let offset = vec2(0.0, 5000.0);
            let pointer = vec2(450.0, 321.0);
            let new = anchored_offset(&a, &b, offset, pointer);
            let page = a.page_at(offset.y + pointer.y);
            let before = (pos2(offset.x, offset.y) + pointer - a.pages[page].min) / z0;
            let after = (pos2(new.x, new.y) + pointer - b.pages[page].min) / z1;
            assert!((before - after).length() < 0.05, "{before:?} {after:?}");
        }
    }

    #[test]
    fn fit_and_step_zoom() {
        let vp = vec2(636.0 * 1.0, 436.0);
        assert_eq!(fit_zoom(ZoomMode::FitWidth, (300.0, 400.0), vp), Some(2.0));
        assert_eq!(fit_zoom(ZoomMode::FitPage, (300.0, 400.0), vp), Some(1.0));
        assert_eq!(fit_zoom(ZoomMode::Custom, (300.0, 400.0), vp), None);
        assert!((zoom_step(ZOOM_100, true) / ZOOM_100 - 1.25).abs() < 1e-4);
        assert!((zoom_step(ZOOM_100, false) / ZOOM_100 - 0.9).abs() < 1e-4);
        assert!(zoom_step(MAX_ZOOM, true) <= MAX_ZOOM * 1.001);
    }

    #[test]
    fn page_ranges() {
        assert_eq!(parse_ranges("1-3, 5", 9).unwrap(), [0, 1, 2, 4]);
        assert_eq!(parse_ranges(" 7- ; 2,2", 9).unwrap(), [1, 6, 7, 8]);
        assert_eq!(parse_ranges("-2", 9).unwrap(), [0, 1]);
        for bad in ["", "0", "10", "3-1", "x", "1-99"] {
            assert!(parse_ranges(bad, 9).is_err(), "{bad}");
        }
        assert_eq!(format_ranges(&[0, 1, 2, 4, 6, 7]), "1-3, 5, 7-8");
        assert_eq!(format_ranges(&[]), "");
    }

    #[test]
    fn dropping_pages_gives_the_new_order() {
        assert_eq!(reorder(5, &[1, 3], 0), [1, 3, 0, 2, 4]);
        assert_eq!(reorder(5, &[1, 3], 5), [0, 2, 4, 1, 3]);
        assert_eq!(reorder(5, &[1], 2), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn strokes_are_scaled_to_the_unit_square() {
        let (s, aspect) = normalise_strokes(&[vec![pos2(10.0, 10.0), pos2(110.0, 60.0)]]).unwrap();
        assert_eq!(s[0], [Pt::new(0.0, 0.0), Pt::new(1.0, 1.0)]);
        assert_eq!(aspect, 2.0);
        assert!(normalise_strokes(&[]).is_none());
        assert!(normalise_strokes(&[vec![pos2(1.0, 1.0)]]).is_none());
    }

    #[test]
    fn resizing_respects_minimum_and_aspect() {
        let r = Rect { x0: 10.0, y0: 10.0, x1: 110.0, y1: 60.0 };
        assert_eq!(resize_rect(r, 1, 0, 20.0, 99.0, false).x1, 130.0);
        assert_eq!(resize_rect(r, -1, 0, 500.0, 0.0, false).x0, 104.0);
        let k = resize_rect(r, 1, 1, 100.0, 0.0, true);
        assert!((k.width() / k.height() - 2.0).abs() < 1e-4);
        let k = resize_rect(r, -1, -1, -100.0, 0.0, true);
        assert_eq!((k.x1, k.y1), (110.0, 60.0));
    }
}
