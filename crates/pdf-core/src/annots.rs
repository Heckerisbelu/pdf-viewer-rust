//! Creating, listing and changing annotations.
//!
//! An annotation dictionary's own keys (QuadPoints, InkList, L, DA, ...) are the source
//! of truth; appearances are always rebuilt from them. Drawing happens in "local" space:
//! y-up, origin at the bottom-left of the annotation as it appears upright.

use crate::appearance::*;
use crate::doc::*;
use crate::fonts::{self, Typeset};
use crate::{AnnotInfo, AnnotKind, Editor, MarkupKind, NewAnnot, ObjId, PageGeom, Pt, Rect, Rgb};
use anyhow::{Result, bail};
use lopdf::{Dictionary, Object, text_string};
use std::collections::HashSet;

/// Normalised pen strokes of a drawn signature, kept so it can be redrawn sharply.
const SIGNATURE_KEY: &str = "PESignature";
const NOTE_SIZE: f32 = 20.0;
const TEXT_PADDING: f32 = 2.0;
const LINE_SPACING: f32 = 1.2;

const FLAG_HIDDEN: i64 = 1 << 1;
const FLAG_PRINT: i64 = 1 << 2;
const FLAG_NO_VIEW: i64 = 1 << 5;
const FLAG_READ_ONLY: i64 = 1 << 6;
const FLAG_LOCKED: i64 = 1 << 7;

fn finite(points: &[Pt]) -> bool {
    points.iter().all(|p| p.x.is_finite() && p.y.is_finite())
}

fn bounds(points: impl IntoIterator<Item = Pt>) -> Option<Rect> {
    points.into_iter().map(|p| Rect::from_points(p, p)).reduce(|a, b| a.union(&b))
}

fn is_hidden(flags: i64) -> bool {
    flags & (FLAG_HIDDEN | FLAG_NO_VIEW) != 0
}

/// `D:YYYYMMDDHHmmSSZ`
fn now() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, t) = ((secs / 86400) as i64, secs % 86400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("D:{year:04}{month:02}{day:02}{:02}{:02}{:02}Z", t / 3600, t / 60 % 60, t % 60)
}

fn unique_name() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("pdfviewer-{t:x}-{}", N.fetch_add(1, Ordering::Relaxed))
}

fn points_object(g: &PageGeom, pts: &[Pt]) -> Object {
    let v: Vec<f32> = pts.iter().flat_map(|p| <[f32; 2]>::from(g.to_pdf(*p))).collect();
    reals(&v)
}

fn arrow_size(width: f32) -> f32 {
    (width * 4.0).max(9.0)
}

fn line_padding(width: f32, arrow: bool) -> f32 {
    if arrow { arrow_size(width) } else { width / 2.0 + 1.0 }
}

/// Maps `p` from one rectangle to another; a flat source axis lands in the middle.
fn map_point(p: Pt, from: &Rect, to: &Rect) -> Pt {
    let axis = |v: f32, a0: f32, a1: f32, b0: f32, b1: f32| {
        if a1 - a0 < 1e-3 { (b0 + b1) / 2.0 } else { b0 + (v - a0) / (a1 - a0) * (b1 - b0) }
    };
    Pt::new(axis(p.x, from.x0, from.x1, to.x0, to.x1), axis(p.y, from.y0, from.y1, to.y0, to.y1))
}

fn shrink(r: &Rect, d: f32) -> Rect {
    let (dx, dy) = (d.min(r.width() / 2.0), d.min(r.height() / 2.0));
    Rect { x0: r.x0 + dx, y0: r.y0 + dy, x1: r.x1 - dx, y1: r.y1 - dy }
}

/// One annotation while its appearance is drawn: `geom` has the annotation's own
/// rotation, `rect` is its rectangle in that space.
struct Local {
    geom: PageGeom,
    rect: Rect,
}

impl Local {
    fn point(&self, x: f32, y: f32) -> Pt {
        let p = self.geom.to_view(x, y);
        Pt::new(p.x - self.rect.x0, self.rect.y1 - p.y)
    }

    fn points(&self, v: &[f32]) -> Vec<Pt> {
        v.as_chunks::<2>().0.iter().map(|c| self.point(c[0], c[1])).collect()
    }
}

impl Editor {
    fn kind_of(&self, d: &Dictionary) -> AnnotKind {
        match get_name(&self.doc, d, b"Subtype").unwrap_or_default() {
            b"Highlight" => AnnotKind::Markup(MarkupKind::Highlight),
            b"Underline" => AnnotKind::Markup(MarkupKind::Underline),
            b"StrikeOut" => AnnotKind::Markup(MarkupKind::StrikeOut),
            b"Text" => AnnotKind::Note,
            b"FreeText" => AnnotKind::Text,
            b"Ink" => AnnotKind::Ink,
            b"Square" => AnnotKind::Rectangle,
            b"Circle" => AnnotKind::Ellipse,
            b"Line" => AnnotKind::Line,
            b"Stamp" => AnnotKind::Stamp,
            _ => AnnotKind::Other,
        }
    }

    fn color_at(&self, d: &Dictionary, key: &[u8]) -> Option<Rgb> {
        components_to_rgb(&get_nums(&self.doc, d, key)?)
    }

    fn border_width(&self, d: &Dictionary) -> Option<f32> {
        let bs = get_dict(&self.doc, d, b"BS").and_then(|b| get_num(&self.doc, b, b"W"));
        let border = || get_array(&self.doc, d, b"Border")?.get(2).and_then(|o| resolve(&self.doc, o)).and_then(number);
        bs.or_else(border).map(|w| w.clamp(0.0, 200.0))
    }

    fn text_style(&self, d: &Dictionary) -> DefaultAppearance {
        let da = get(&self.doc, d, b"DA").and_then(|o| o.as_str().ok()).unwrap_or_default();
        let mut da = DefaultAppearance::parse(da);
        if da.size == 0.0 {
            da.size = 12.0;
        }
        da
    }

    pub fn annotations(&self, page: usize) -> Result<Vec<AnnotInfo>> {
        let page = self.page_id(page)?;
        let geom = self.geom_of(page);
        let mut out = vec![];
        for id in self.annot_ids(page) {
            let Some(d) = self.dict(id) else { continue };
            let subtype = get_name(&self.doc, d, b"Subtype").unwrap_or_default();
            if matches!(subtype, b"Link" | b"Popup" | b"Widget") || d.has(b"StateModel") {
                continue;
            }
            let Some(r) = d.get(b"Rect").ok().and_then(|o| numbers(&self.doc, o)).filter(|r| r.len() >= 4) else { continue };
            let kind = self.kind_of(d);
            let locked = get_int(&self.doc, d, b"F").unwrap_or(0) & (FLAG_LOCKED | FLAG_READ_ONLY) != 0;
            let movable = !locked && !matches!(kind, AnnotKind::Other | AnnotKind::Markup(_));
            let style = (kind == AnnotKind::Text).then(|| self.text_style(d));
            out.push(AnnotInfo {
                id,
                kind,
                rect: geom.rect_to_view(r[0], r[1], r[2], r[3]),
                contents: get_text(&self.doc, d, b"Contents").unwrap_or_default(),
                author: get_text(&self.doc, d, b"T").unwrap_or_default(),
                color: style.as_ref().map(|s| s.color).or_else(|| self.color_at(d, b"C")),
                font_size: style.map(|s| s.size),
                movable,
                resizable: movable && kind != AnnotKind::Note,
            });
        }
        Ok(out)
    }

    /// Fails with a readable message if text has characters no usable font can show.
    pub fn add_annotation(&mut self, page: usize, a: &NewAnnot) -> Result<ObjId> {
        let page_id = self.page_id(page)?;
        let g = self.geom_of(page_id);
        let mut d = Dictionary::new();
        d.set("Type", "Annot");
        d.set("P", Object::Reference(page_id));
        d.set("F", FLAG_PRINT);
        d.set("NM", text_string(&unique_name()));
        d.set("CreationDate", Object::string_literal(now()));
        let mut picture = None;
        let set_border = |d: &mut Dictionary, width: f32| {
            let mut bs = Dictionary::new();
            bs.set("W", width);
            bs.set("S", "S");
            d.set("BS", bs);
        };
        let rect = match a {
            NewAnnot::Markup { kind, rects, color, contents } => {
                let rects: Vec<Rect> = rects.iter().filter(|r| r.width() > 0.0 && r.height() > 0.0).copied().collect();
                let Some(all) = rects.iter().copied().reduce(|a, b| a.union(&b)) else { bail!("no text is selected") };
                d.set(
                    "Subtype",
                    match kind {
                        MarkupKind::Highlight => "Highlight",
                        MarkupKind::Underline => "Underline",
                        MarkupKind::StrikeOut => "StrikeOut",
                    },
                );
                let quads: Vec<Pt> = rects
                    .iter()
                    .flat_map(|r| [(r.x0, r.y0), (r.x1, r.y0), (r.x0, r.y1), (r.x1, r.y1)].map(|(x, y)| Pt::new(x, y)))
                    .collect();
                d.set("QuadPoints", points_object(&g, &quads));
                d.set("C", rgb_object(*color));
                d.set("CA", 1.0f32);
                d.set("Contents", text_string(contents));
                all
            }
            NewAnnot::Note { at, contents, color } => {
                d.set("Subtype", "Text");
                d.set("Name", "Comment");
                d.set("C", rgb_object(*color));
                d.set("CA", 1.0f32);
                d.set("Contents", text_string(contents));
                Rect { x0: at.x, y0: at.y, x1: at.x + NOTE_SIZE, y1: at.y + NOTE_SIZE }
            }
            NewAnnot::Text { rect, text, size, color } => {
                fonts::check(text)?;
                if !(1.0..=1000.0).contains(size) {
                    bail!("the font size must be between 1 and 1000");
                }
                d.set("Subtype", "FreeText");
                d.set("IT", "FreeTextTypeWriter");
                d.set("Contents", text_string(text));
                let da = DefaultAppearance { font: "Helv".into(), size: *size, color: *color };
                d.set("DA", Object::string_literal(da.to_bytes()));
                d.set("Q", 0);
                d.set("CA", 1.0f32);
                d.set("Rotate", g.rotate as i64);
                set_border(&mut d, 0.0);
                Rect { x1: rect.x1.max(rect.x0 + size + 2.0 * TEXT_PADDING), ..*rect }
            }
            NewAnnot::Ink { strokes, color, width, opacity } => {
                let strokes: Vec<&Vec<Pt>> = strokes.iter().filter(|s| !s.is_empty()).collect();
                let Some(b) = bounds(strokes.iter().flat_map(|s| s.iter().copied())) else { bail!("nothing was drawn") };
                if !strokes.iter().all(|s| finite(s)) {
                    bail!("the drawing has invalid coordinates");
                }
                d.set("Subtype", "Ink");
                d.set("InkList", strokes.iter().map(|s| points_object(&g, s)).collect::<Vec<_>>());
                d.set("C", rgb_object(*color));
                d.set("CA", opacity.clamp(0.0, 1.0));
                set_border(&mut d, *width);
                b.expand(width / 2.0 + 1.0)
            }
            NewAnnot::Rectangle { rect, color, fill, width } | NewAnnot::Ellipse { rect, color, fill, width } => {
                d.set("Subtype", if matches!(a, NewAnnot::Rectangle { .. }) { "Square" } else { "Circle" });
                d.set("C", rgb_object(*color));
                if let Some(f) = fill {
                    d.set("IC", rgb_object(*f));
                }
                d.set("CA", 1.0f32);
                set_border(&mut d, *width);
                *rect
            }
            NewAnnot::Line { from, to, color, width, arrow } => {
                d.set("Subtype", "Line");
                d.set("L", points_object(&g, &[*from, *to]));
                d.set("C", rgb_object(*color));
                if *arrow {
                    d.set("LE", vec!["None".into(), "ClosedArrow".into()]);
                    d.set("IC", rgb_object(*color));
                }
                d.set("CA", 1.0f32);
                set_border(&mut d, *width);
                Rect::from_points(*from, *to).expand(line_padding(*width, *arrow))
            }
            NewAnnot::Image { rect, data } => {
                d.set("Subtype", "Stamp");
                picture = Some(data);
                *rect
            }
            NewAnnot::Signature { rect, strokes, color, width } => {
                let strokes: Vec<Object> = strokes
                    .iter()
                    .filter(|s| !s.is_empty() && finite(s))
                    .map(|s| reals(&s.iter().flat_map(|p| [p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0)]).collect::<Vec<_>>()))
                    .collect();
                if strokes.is_empty() {
                    bail!("the signature is empty");
                }
                d.set("Subtype", "Stamp");
                d.set(SIGNATURE_KEY, strokes);
                d.set("C", rgb_object(*color));
                set_border(&mut d, *width);
                *rect
            }
        };
        if ![rect.x0, rect.y0, rect.x1, rect.y1].iter().all(|v| v.is_finite()) {
            bail!("the position is invalid");
        }
        if let Some(w) = get_dict(&self.doc, &d, b"BS").and_then(|b| b.get(b"W").ok())
            && number(w).is_none_or(|w| !(0.0..=200.0).contains(&w))
        {
            bail!("the line width must be between 0 and 200");
        }
        if matches!(a, NewAnnot::Image { .. } | NewAnnot::Signature { .. } | NewAnnot::Rectangle { .. } | NewAnnot::Ellipse { .. })
            && (rect.width() < 1.0 || rect.height() < 1.0)
        {
            bail!("the area is too small");
        }
        d.set("Rect", reals(&g.rect_to_pdf(rect)));
        let picture = picture.map(|data| add_image(&mut self.doc, data)).transpose()?;
        let id = add_object(&mut self.doc, d)?;
        if let Some(image) = picture {
            let (w, h) = (rect.width(), rect.height());
            let mut c = Canvas::default();
            c.resource("XObject", "Im0", Object::Reference(image));
            c.raw("q");
            c.op(&[w, 0.0, 0.0, h, 0.0, 0.0], "cm");
            c.raw("/Im0 Do\nQ");
            self.set_normal_appearance(id, c.into_form(w, h, g.rotate))?;
        } else {
            self.redraw(page_id, id)?;
        }
        self.edit_annots(page_id, |l| l.push(Object::Reference(id)))?;
        self.touch(id)?;
        Ok(id)
    }

    fn touch(&mut self, id: ObjId) -> Result<()> {
        dict_mut(&mut self.doc, id)?.set("M", Object::string_literal(now()));
        self.drop_usage_rights();
        Ok(())
    }

    /// Replaces all appearances with one stream and returns the old streams, which
    /// may now be unused.
    pub(crate) fn set_normal_appearance(&mut self, id: ObjId, form: lopdf::Stream) -> Result<Vec<ObjId>> {
        let form = add_object(&mut self.doc, form)?;
        let d = dict_mut(&mut self.doc, id)?;
        let mut old = vec![];
        if let Some(ap) = d.remove(b"AP") {
            visit_refs(&ap, &mut |r| old.push(r));
        }
        d.remove(b"AS");
        let mut ap = Dictionary::new();
        ap.set("N", Object::Reference(form));
        d.set("AP", ap);
        Ok(old)
    }

    /// The stream that is displayed, honouring `/AS`.
    pub(crate) fn normal_appearance(&self, d: &Dictionary) -> Option<ObjId> {
        let ap = get_dict(&self.doc, d, b"AP")?;
        let stream = |o: &Object| match self.doc.dereference(o) {
            Ok((Some(id), Object::Stream(_))) => Some(id),
            _ => None,
        };
        let n = ap.get(b"N").ok()?;
        match resolve(&self.doc, n)? {
            Object::Dictionary(states) => stream(states.get(get_name(&self.doc, d, b"AS")?).ok()?),
            _ => stream(n),
        }
    }

    /// How the annotation is turned on the page, taken from its current appearance.
    fn orientation(&self, page: ObjId, d: &Dictionary) -> u16 {
        let Some(form) = self.normal_appearance(d).and_then(|id| self.dict(id)) else { return self.rotation_of(page) };
        match get_nums(&self.doc, form, b"Matrix").as_deref() {
            Some(&[a, b, ..]) if a.abs() < b.abs() => if b > 0.0 { 90 } else { 270 },
            Some(&[a, ..]) if a < 0.0 => 180,
            _ => 0,
        }
    }

    /// Rebuilds the appearance from the annotation's keys. Returns false for kinds this
    /// editor cannot draw (picture stamps and foreign types), which are left as they are.
    pub(crate) fn redraw(&mut self, page: ObjId, id: ObjId) -> Result<bool> {
        let Some(d) = self.dict(id) else { bail!("the annotation no longer exists") };
        let geom = PageGeom { rotate: self.orientation(page, d), ..self.geom_of(page) };
        let Some(r) = get_nums(&self.doc, d, b"Rect").filter(|r| r.len() >= 4) else { return Ok(false) };
        let mut at = Local { geom, rect: geom.rect_to_view(r[0], r[1], r[2], r[3]) };
        let color = self.color_at(d, b"C");
        let fill = self.color_at(d, b"IC");
        let width = self.border_width(d).unwrap_or(1.0);
        let opacity = get_num(&self.doc, d, b"CA").unwrap_or(1.0);
        let kind = self.kind_of(d);
        let mut c = Canvas::default();
        let mut grown = false;
        let mut set = Typeset::new(Font::helvetica());
        c.graphics_state(opacity, kind == AnnotKind::Markup(MarkupKind::Highlight));
        match kind {
            AnnotKind::Markup(markup) => {
                let quads = get_nums(&self.doc, d, b"QuadPoints").unwrap_or_else(|| {
                    let (l, b, r, t) = (r[0], r[1], r[2], r[3]);
                    vec![l, t, r, t, l, b, r, b]
                });
                let color = color.unwrap_or([0, 0, 0]);
                c.fill_color(color);
                c.stroke_color(color);
                for q in quads.as_chunks::<8>().0 {
                    let p = at.points(q);
                    let (tl, tr, bl, br) = (p[0], p[1], p[2], p[3]);
                    if markup == MarkupKind::Highlight {
                        c.polygon(&[tl, tr, br, bl], "f");
                        continue;
                    }
                    let height = (tl.x - bl.x).hypot(tl.y - bl.y);
                    let f = if markup == MarkupKind::Underline { 0.08 } else { 0.42 };
                    let up = |lo: Pt, hi: Pt| Pt::new(lo.x + (hi.x - lo.x) * f, lo.y + (hi.y - lo.y) * f);
                    c.op(&[(height * 0.06).max(0.5)], "w");
                    c.polygon(&[up(bl, tl), up(br, tr)], "S");
                }
            }
            AnnotKind::Note => {
                let (w, h) = (at.rect.width(), at.rect.height());
                c.op(&[w / NOTE_SIZE, 0.0, 0.0, h / NOTE_SIZE, 0.0, 0.0], "cm");
                c.fill_color(color.unwrap_or([255, 209, 0]));
                c.stroke_color([60, 60, 60]);
                c.raw("1 w 1 j 1 J");
                c.polygon(&[(1.5, 18.5), (18.5, 18.5), (18.5, 6.0), (10.0, 6.0), (5.0, 1.5), (5.0, 6.0), (1.5, 6.0)].map(|(x, y)| Pt::new(x, y)), "b");
                for (y, x1) in [(15.0, 15.0), (12.25, 15.0), (9.5, 11.0)] {
                    c.polygon(&[Pt::new(5.0, y), Pt::new(x1, y)], "S");
                }
            }
            AnnotKind::Text => {
                let style = self.text_style(d);
                let text = get_text(&self.doc, d, b"Contents").unwrap_or_default();
                fonts::check(&text)?;
                let text = set.shape(&text);
                let border = if d.has(b"BS") || d.has(b"Border") { width } else { 0.0 };
                let pad = TEXT_PADDING + border;
                let lines = fonts::wrap(&text, style.size, at.rect.width() - 2.0 * pad);
                let needed = lines.len() as f32 * style.size * LINE_SPACING + 2.0 * pad;
                if needed > at.rect.height() + 0.01 {
                    at.rect.y1 = at.rect.y0 + needed;
                    grown = true;
                }
                let (w, h) = (at.rect.width(), at.rect.height());
                // For text boxes /C is the background.
                if let Some(bg) = color {
                    c.fill_color(bg);
                    c.op(&[0.0, 0.0, w, h], "re");
                    c.raw("f");
                }
                if border > 0.0 {
                    c.stroke_color(style.color);
                    c.op(&[border], "w");
                    c.op(&[border / 2.0, border / 2.0, w - border, h - border], "re");
                    c.raw("S");
                }
                let align = get_int(&self.doc, d, b"Q").unwrap_or(0);
                c.raw("BT");
                c.fill_color(style.color);
                c.font(&set.base, style.size);
                for (i, line) in lines.iter().enumerate() {
                    let free = w - 2.0 * pad - fonts::width(line, style.size);
                    let x = pad + match align { 1 => free / 2.0, 2 => free, _ => 0.0 };
                    let y = h - pad - style.size * (0.85 + i as f32 * LINE_SPACING);
                    set.draw(&mut c, x, y, style.size, line);
                }
                c.raw("ET");
            }
            AnnotKind::Ink => {
                let Some(list) = get_array(&self.doc, d, b"InkList") else { return Ok(false) };
                c.stroke_color(color.unwrap_or([0, 0, 0]));
                c.op(&[width], "w");
                c.raw("1 J 1 j");
                for stroke in list {
                    c.pen_stroke(&at.points(&numbers(&self.doc, stroke).unwrap_or_default()));
                }
                c.raw("S");
            }
            AnnotKind::Rectangle | AnnotKind::Ellipse => {
                let (w, h) = (at.rect.width(), at.rect.height());
                let stroke = color.filter(|_| width > 0.0);
                if let Some(s) = stroke {
                    c.stroke_color(s);
                    c.op(&[width], "w");
                }
                if let Some(f) = fill {
                    c.fill_color(f);
                }
                let inset = if stroke.is_some() { (width / 2.0).min(w / 2.0).min(h / 2.0) } else { 0.0 };
                if kind == AnnotKind::Rectangle {
                    c.op(&[inset, inset, w - 2.0 * inset, h - 2.0 * inset], "re");
                } else {
                    c.ellipse(inset, inset, w - inset, h - inset);
                }
                c.raw(match (stroke, fill) {
                    (Some(_), Some(_)) => "B",
                    (None, Some(_)) => "f",
                    (Some(_), None) => "S",
                    (None, None) => "n",
                });
            }
            AnnotKind::Line => {
                let Some(l) = get_nums(&self.doc, d, b"L").filter(|l| l.len() >= 4) else { return Ok(false) };
                let p = at.points(&l[..4]);
                let color = color.unwrap_or([0, 0, 0]);
                c.stroke_color(color);
                c.fill_color(fill.unwrap_or(color));
                c.op(&[width], "w");
                c.raw("1 j");
                let ends = get_array(&self.doc, d, b"LE");
                let has_arrow = |i: usize| {
                    ends.and_then(|e| resolve(&self.doc, e.get(i)?)?.as_name().ok())
                        .is_some_and(|n| matches!(n, b"ClosedArrow" | b"OpenArrow"))
                };
                let length = (p[1].x - p[0].x).hypot(p[1].y - p[0].y);
                let size = arrow_size(width).min(length);
                let mut shaft = [p[0], p[1]];
                for (i, tip, tail) in [(0, p[0], p[1]), (1, p[1], p[0])] {
                    if !has_arrow(i) || length < 0.01 {
                        continue;
                    }
                    let (ux, uy) = ((tail.x - tip.x) / length, (tail.y - tip.y) / length);
                    let base = Pt::new(tip.x + ux * size, tip.y + uy * size);
                    let half = size * 0.4;
                    c.polygon(&[tip, Pt::new(base.x - uy * half, base.y + ux * half), Pt::new(base.x + uy * half, base.y - ux * half)], "h f");
                    // Stop inside the head so the blunt shaft does not poke out of the tip.
                    shaft[i] = Pt::new(tip.x + ux * size * 0.9, tip.y + uy * size * 0.9);
                }
                c.polygon(&shaft, "S");
            }
            AnnotKind::Stamp => {
                let Some(strokes) = get_array(&self.doc, d, SIGNATURE_KEY.as_bytes()) else { return Ok(false) };
                let inset = width / 2.0;
                let (w, h) = ((at.rect.width() - width).max(0.0), (at.rect.height() - width).max(0.0));
                c.stroke_color(color.unwrap_or([0, 0, 0]));
                c.op(&[width], "w");
                c.raw("1 J 1 j");
                for s in strokes {
                    let v = numbers(&self.doc, s).unwrap_or_default();
                    let pts: Vec<Pt> =
                        v.as_chunks::<2>().0.iter().map(|p| Pt::new(inset + p[0] * w, inset + (1.0 - p[1]) * h)).collect();
                    c.pen_stroke(&pts);
                }
                c.raw("S");
            }
            AnnotKind::Other => return Ok(false),
        }
        set.embed(&mut self.doc, &mut c)?;
        if grown {
            let r = reals(&geom.rect_to_pdf(at.rect));
            dict_mut(&mut self.doc, id)?.set("Rect", r);
        }
        let form = c.into_form(at.rect.width(), at.rect.height(), geom.rotate);
        let old = self.set_normal_appearance(id, form)?;
        drop_orphans(&mut self.doc, old);
        Ok(true)
    }

    /// Checks that the annotation is on the page and may be changed.
    fn editable(&self, page: usize, id: ObjId) -> Result<(ObjId, AnnotKind)> {
        let page = self.page_id(page)?;
        let Some(d) = self.dict(id).filter(|_| self.annot_ids(page).contains(&id)) else {
            bail!("the annotation is not on this page")
        };
        if get_int(&self.doc, d, b"F").unwrap_or(0) & (FLAG_LOCKED | FLAG_READ_ONLY) != 0 {
            bail!("the annotation is locked");
        }
        Ok((page, self.kind_of(d)))
    }

    /// Applies `f` (in PDF user space) to every coordinate key of the annotation.
    fn map_geometry(&mut self, id: ObjId, f: impl Fn(f32, f32) -> (f32, f32)) -> Result<()> {
        let map = |v: Vec<f32>| -> Vec<f32> {
            v.as_chunks::<2>().0.iter().flat_map(|c| <[f32; 2]>::from(f(c[0], c[1]))).collect()
        };
        let Some(d) = self.dict(id) else { bail!("the annotation no longer exists") };
        let mut changes: Vec<(&str, Object)> = vec![];
        for key in ["QuadPoints", "L", "Vertices", "CL"] {
            if let Some(v) = get_nums(&self.doc, d, key.as_bytes()) {
                changes.push((key, reals(&map(v))));
            }
        }
        if let Some(list) = get_array(&self.doc, d, b"InkList") {
            let list: Vec<Object> = list.iter().map(|s| reals(&map(numbers(&self.doc, s).unwrap_or_default()))).collect();
            changes.push(("InkList", list.into()));
        }
        let d = dict_mut(&mut self.doc, id)?;
        for (k, v) in changes {
            d.set(k, v);
        }
        Ok(())
    }

    pub fn move_annotation(&mut self, page: usize, id: ObjId, dx: f32, dy: f32) -> Result<()> {
        let (page, kind) = self.editable(page, id)?;
        if kind == AnnotKind::Other {
            bail!("this kind of annotation cannot be moved");
        }
        if !dx.is_finite() || !dy.is_finite() {
            bail!("the position is invalid");
        }
        let g = self.geom_of(page);
        let (o, p) = (g.to_pdf(Pt::new(0.0, 0.0)), g.to_pdf(Pt::new(dx, dy)));
        let (ux, uy) = (p.0 - o.0, p.1 - o.1);
        let Some(r) = self.dict(id).and_then(|d| get_nums(&self.doc, d, b"Rect")).filter(|r| r.len() >= 4) else {
            bail!("the annotation has no position")
        };
        self.map_geometry(id, |x, y| (x + ux, y + uy))?;
        // The appearance is placed relative to /Rect, so it moves along.
        dict_mut(&mut self.doc, id)?.set("Rect", reals(&[r[0] + ux, r[1] + uy, r[2] + ux, r[3] + uy]));
        self.touch(id)
    }

    pub fn resize_annotation(&mut self, page: usize, id: ObjId, rect: Rect) -> Result<()> {
        let (page, kind) = self.editable(page, id)?;
        if matches!(kind, AnnotKind::Other | AnnotKind::Note | AnnotKind::Markup(_)) {
            bail!("this kind of annotation cannot be resized");
        }
        if ![rect.x0, rect.y0, rect.x1, rect.y1].iter().all(|v| v.is_finite()) {
            bail!("the size is invalid");
        }
        let g = self.geom_of(page);
        let Some(d) = self.dict(id) else { bail!("the annotation no longer exists") };
        let width = self.border_width(d).unwrap_or(1.0);
        let (points, pad) = match kind {
            AnnotKind::Line => (get_nums(&self.doc, d, b"L").unwrap_or_default(), line_padding(width, d.has(b"LE"))),
            AnnotKind::Ink => {
                let list = get_array(&self.doc, d, b"InkList").cloned().unwrap_or_default();
                (list.iter().filter_map(|s| numbers(&self.doc, s)).flatten().collect(), width / 2.0 + 1.0)
            }
            _ => (vec![], 0.0),
        };
        let min = if kind == AnnotKind::Text { self.text_style(d).size + 2.0 * TEXT_PADDING } else { (2.0 * pad).max(4.0) };
        let rect = Rect { x1: rect.x1.max(rect.x0 + min), y1: rect.y1.max(rect.y0 + min), ..rect };
        if let Some(from) = bounds(points.as_chunks::<2>().0.iter().map(|c| g.to_view(c[0], c[1]))) {
            let to = shrink(&rect, pad);
            self.map_geometry(id, |x, y| g.to_pdf(map_point(g.to_view(x, y), &from, &to)))?;
        }
        dict_mut(&mut self.doc, id)?.set("Rect", reals(&g.rect_to_pdf(rect)));
        // Picture stamps stretch to the new rectangle by themselves.
        self.redraw(page, id)?;
        self.touch(id)
    }

    /// Changes the comment, or the visible text of a `Text` box.
    pub fn set_annotation_text(&mut self, page: usize, id: ObjId, text: &str) -> Result<()> {
        let (page, kind) = self.editable(page, id)?;
        if kind == AnnotKind::Text {
            fonts::check(text)?;
        }
        let d = dict_mut(&mut self.doc, id)?;
        let mut old = vec![];
        // `RC` is a formatted copy of the old text.
        for key in ["Contents", "RC"] {
            if let Some(o) = d.remove(key.as_bytes()) {
                visit_refs(&o, &mut |r| old.push(r));
            }
        }
        d.set("Contents", text_string(text));
        drop_orphans(&mut self.doc, old);
        if kind == AnnotKind::Text {
            self.redraw(page, id)?;
        }
        self.touch(id)
    }

    pub fn set_annotation_color(&mut self, page: usize, id: ObjId, color: Rgb) -> Result<()> {
        let (page, kind) = self.editable(page, id)?;
        let Some(d) = self.dict(id) else { bail!("the annotation no longer exists") };
        if kind == AnnotKind::Other || (kind == AnnotKind::Stamp && !d.has(SIGNATURE_KEY.as_bytes())) {
            bail!("the color of this annotation cannot be changed");
        }
        let da = (kind == AnnotKind::Text).then(|| DefaultAppearance { color, ..self.text_style(d) }.to_bytes());
        let d = dict_mut(&mut self.doc, id)?;
        if let Some(da) = da {
            d.set("DA", Object::string_literal(da));
            d.remove(b"DS");
            d.remove(b"RC");
        } else {
            d.set("C", rgb_object(color));
            if kind == AnnotKind::Line && d.has(b"IC") {
                d.set("IC", rgb_object(color));
            }
        }
        self.redraw(page, id)?;
        self.touch(id)
    }

    pub fn delete_annotation(&mut self, page: usize, id: ObjId) -> Result<()> {
        let page = self.page_id(page)?;
        let ids = self.annot_ids(page);
        if !ids.contains(&id) {
            bail!("the annotation is not on this page");
        }
        if self.dict(id).and_then(|d| get_name(&self.doc, d, b"Subtype")) == Some(b"Widget") {
            bail!("form fields cannot be deleted as annotations");
        }
        // Replies go with the comment they answer, popups with their parent.
        let mut gone = HashSet::from([id]);
        let reference = |d: &Dictionary, key: &[u8]| d.get(key).and_then(Object::as_reference).ok();
        loop {
            let before = gone.len();
            for a in &ids {
                let Some(d) = self.dict(*a) else { continue };
                let is_popup = get_name(&self.doc, d, b"Subtype") == Some(b"Popup");
                if reference(d, b"IRT").is_some_and(|r| gone.contains(&r))
                    || (is_popup && reference(d, b"Parent").is_some_and(|r| gone.contains(&r)))
                {
                    gone.insert(*a);
                }
            }
            for a in gone.clone() {
                if let Some(p) = self.dict(a).and_then(|d| reference(d, b"Popup"))
                    && self.dict(p).is_some_and(|d| get_name(&self.doc, d, b"Subtype") == Some(b"Popup"))
                {
                    gone.insert(p);
                }
            }
            if gone.len() == before {
                break;
            }
        }
        // Everything they used: appearances, attached files, sounds, formatted text.
        let mut parts = vec![];
        for (_, o) in gone.iter().filter_map(|a| self.dict(*a)).flat_map(|d| d.iter()) {
            visit_refs(o, &mut |r| parts.push(r));
        }
        if gone.iter().any(|a| self.dict(*a).is_some_and(|d| d.has(b"StructParent"))) {
            self.prune_structure(&gone)?;
        }
        self.edit_annots(page, |l| l.retain(|o| !o.as_reference().is_ok_and(|r| gone.contains(&r))))?;
        remove_objects(&mut self.doc, &gone);
        drop_orphans(&mut self.doc, parts);
        self.drop_usage_rights();
        Ok(())
    }

    /// Bakes annotations and form widgets on every page into the page content.
    pub fn flatten(&mut self) -> Result<()> {
        self.ensure_field_appearances()?;
        let mut removed = HashSet::new();
        for page in self.pages.clone() {
            let ids = self.annot_ids(page);
            let mut content = Canvas::default();
            let mut forms: Vec<ObjId> = vec![];
            for id in ids {
                let Some(d) = self.dict(id) else { continue };
                let subtype = get_name(&self.doc, d, b"Subtype").unwrap_or_default().to_vec();
                if subtype == b"Link" {
                    continue;
                }
                removed.insert(id);
                if subtype == b"Popup" || is_hidden(get_int(&self.doc, d, b"F").unwrap_or(0)) {
                    continue;
                }
                if self.normal_appearance(d).is_none() && subtype != b"Widget" {
                    // Text that no font can show would vanish, so report it.
                    self.redraw(page, id)?;
                }
                let Some(d) = self.dict(id) else { continue };
                let Some(form_id) = self.normal_appearance(d) else { continue };
                let Some(m) = self.placement(d, form_id) else { continue };
                let layer = d.get(b"OC").ok().cloned();
                let form_id = match layer {
                    Some(oc) => self.wrap_in_layer(form_id, oc)?,
                    None => form_id,
                };
                if let Some(form) = self.doc.objects.get_mut(&form_id).and_then(as_dict_mut) {
                    form.set("Type", "XObject");
                    form.set("Subtype", "Form");
                }
                content.raw("q");
                content.op(&m, "cm");
                content.raw(&format!("/PEFlat{} Do\nQ", forms.len()));
                forms.push(form_id);
            }
            if !forms.is_empty() {
                self.append_forms(page, content.out, &forms)?;
            }
            self.edit_annots(page, |l| l.retain(|o| o.as_reference().is_ok_and(|r| !removed.contains(&r))))?;
        }
        remove_objects(&mut self.doc, &removed);
        let catalog = catalog_id(&self.doc)?;
        let c = dict_mut(&mut self.doc, catalog)?;
        c.remove(b"AcroForm");
        c.remove(b"Perms");
        collect_garbage(&mut self.doc);
        Ok(())
    }

    /// The area a form covers after its own matrix is applied.
    fn form_extent(&self, form: &Dictionary) -> Option<Rect> {
        let b = get_box(&self.doc, form.get(b"BBox").ok()?)?;
        let m = get_nums(&self.doc, form, b"Matrix").filter(|m| m.len() == 6);
        let m = m.unwrap_or(vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        bounds(
            [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])]
                .map(|(x, y)| Pt::new(m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])),
        )
    }

    /// Matrix that maps the appearance's extent onto the annotation's rectangle.
    fn placement(&self, annot: &Dictionary, form: ObjId) -> Option<[f32; 6]> {
        let t = self.form_extent(self.dict(form)?)?;
        let r = get_box(&self.doc, annot.get(b"Rect").ok()?)?;
        if t.width() < 1e-6 || t.height() < 1e-6 {
            return None;
        }
        let (sx, sy) = ((r[2] - r[0]) / t.width(), (r[3] - r[1]) / t.height());
        Some([sx, 0.0, 0.0, sy, r[0] - t.x0 * sx, r[1] - t.y0 * sy])
    }

    /// A form that draws `form` only while the optional content `oc` is visible.
    fn wrap_in_layer(&mut self, form: ObjId, oc: Object) -> Result<ObjId> {
        let mut c = Canvas::default();
        c.resource("XObject", "F", Object::Reference(form));
        c.raw("/F Do");
        let mut s = c.into_form(1.0, 1.0, 0);
        if let Some(t) = self.dict(form).and_then(|f| self.form_extent(f)) {
            s.dict.set("BBox", reals(&[t.x0, t.y0, t.x1, t.y1]));
        }
        s.dict.set("OC", oc);
        add_object(&mut self.doc, s)
    }

    /// Adds content that uses `forms` (as `/PEFlat0`, `/PEFlat1`, ...) on top of the page.
    fn append_forms(&mut self, page: ObjId, content: Vec<u8>, forms: &[ObjId]) -> Result<()> {
        // Names from an earlier flatten must not be reused.
        let used = self.own_resources(page, "XObject")?;
        let mut prefix = String::from("PEFlat");
        while used.iter().any(|(k, _)| k.starts_with(prefix.as_bytes())) {
            prefix.push('x');
        }
        for (i, f) in forms.iter().enumerate() {
            used.set(format!("{prefix}{i}"), Object::Reference(*f));
        }
        let content = String::from_utf8_lossy(&content).replace("/PEFlat", &format!("/{prefix}"));
        let old = self.dict(page).and_then(|d| d.get(b"Contents").ok()).cloned();
        let mut parts = match old {
            Some(o) => match self.doc.dereference(&o) {
                Ok((_, Object::Array(a))) => a.clone(),
                Ok((Some(id), Object::Stream(_))) => vec![Object::Reference(id)],
                _ => vec![],
            },
            None => vec![],
        };
        // Isolate our drawing from whatever state the page leaves behind.
        let before = add_object(&mut self.doc, lopdf::Stream::new(Dictionary::new(), b"q\n".to_vec()))?;
        let after = add_object(&mut self.doc, lopdf::Stream::new(Dictionary::new(), format!("\nQ\n{content}").into_bytes()))?;
        parts.insert(0, Object::Reference(before));
        parts.push(Object::Reference(after));
        dict_mut(&mut self.doc, page)?.set("Contents", parts);
        Ok(())
    }
}
