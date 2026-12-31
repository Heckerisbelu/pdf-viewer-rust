//! Changing text that is already on a page. The page's drawing commands are followed to
//! learn where each character stands; a changed line then has its characters taken out
//! and drawn again, while everything else in the content stays byte for byte as it was.

use crate::appearance::{Font, components_to_rgb};
use crate::content::{Op, Operand, for_each_op};
use crate::doc::*;
use crate::fonts::{self, Typeset};
use crate::pagefont::{Code, PageFont};
use crate::{Editor, ObjId, PageGeom, Rect, Rgb};
use anyhow::{Context, Result, bail};
use lopdf::{Dictionary, Document, Object, Stream};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

const MAX_GLYPHS: usize = 300_000;

/// A line of text on the page (or part of one: columns and table cells are separate).
#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    pub rect: Rect,
    pub text: String,
    /// Height of the letters as shown, in points.
    pub size: f32,
    pub color: Rgb,
    /// Why the line cannot be changed, if so.
    pub problem: Option<&'static str>,
}

type Matrix = [f64; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// First `a`, then `b`.
fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn apply(m: &Matrix, x: f64, y: f64) -> (f64, f64) {
    (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5])
}

fn invert(m: &Matrix) -> Option<Matrix> {
    let d = m[0] * m[3] - m[1] * m[2];
    if !d.is_normal() {
        return None;
    }
    let (a, b, c, e) = (m[3] / d, -m[1] / d, -m[2] / d, m[0] / d);
    let out = [a, b, c, e, -(m[4] * a + m[5] * c), -(m[4] * b + m[5] * e)];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Graphics state as far as text needs it.
#[derive(Clone)]
struct State<'a> {
    ctm: Matrix,
    font: Option<(Vec<u8>, Rc<PageFont<'a>>)>,
    size: f64,
    char_space: f64,
    word_space: f64,
    /// Horizontal scaling, 1 = normal.
    stretch: f64,
    leading: f64,
    mode: i64,
    color: Rgb,
}

enum Element {
    /// Move back by this many thousandths of the font size.
    Shift(f64),
    Glyph(usize),
}

/// One text-showing operator.
struct Run<'a> {
    start: usize,
    end: usize,
    /// What to do before showing, for the operators that also move to the next line.
    prefix: String,
    state: State<'a>,
    line_matrix: Matrix,
    /// How far the text position has moved from the line matrix when done.
    after: f64,
    elements: Vec<Element>,
    /// Marked content around this operator, as indices into `Content::marks`.
    marks: Vec<usize>,
}

struct Glyph {
    run: usize,
    code: Code,
    /// Advance in text space.
    advance: f64,
    /// Where it stands along the baseline, and the baseline's distance from the origin.
    u0: f64,
    u1: f64,
    v: f64,
    dir: (f64, f64),
    em: f64,
}

struct Mark {
    start: usize,
    end: usize,
    /// Replacement without the text spelled out for copying and reading aloud.
    without_text: Option<String>,
    mcid: Option<i64>,
    /// Name of the property list that spells it out, if it is not written in place.
    list: Option<Vec<u8>>,
}

/// Where a content stream belongs.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    Page,
    /// Resource name and object of a form, and whether the page draws it only once.
    Form { name: Vec<u8>, id: ObjId, once: bool },
}

struct Content<'a> {
    place: Place,
    data: Vec<u8>,
    resources: Option<&'a Dictionary>,
    runs: Vec<Run<'a>>,
    glyphs: Vec<Glyph>,
    marks: Vec<Mark>,
    forms: Vec<(Vec<u8>, State<'a>)>,
}

/// A character of a line as shown to the user.
struct Item {
    text: String,
    /// More than one if letters were drawn twice to look bolder; none for a gap.
    glyphs: Vec<usize>,
    u0: f64,
    u1: f64,
}

struct Line {
    items: Vec<Item>,
    /// Usual distance between letters that are set apart, else 0.
    tracking: f64,
    /// Spaces after the end, which have to stay after it.
    trailing: Vec<usize>,
}

fn is_right_to_left(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFE | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

fn is_blank(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

fn name_token(name: &[u8]) -> String {
    let mut out = String::from("/");
    for b in name {
        if b.is_ascii_alphanumeric() || b"_-+.,".contains(b) {
            out.push(*b as char);
        } else {
            out += &format!("#{b:02X}");
        }
    }
    out
}

fn num(v: f64) -> String {
    let s = format!("{v:.5}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

fn matrix_op(m: &Matrix) -> String {
    m.map(num).join(" ") + " Tm\n"
}

/// The operand of a `TJ`: strings and the distances between them.
#[derive(Default)]
struct Shown {
    out: String,
    shift: f64,
    open: bool,
}

impl Shown {
    fn shift(&mut self, thousandths: f64) {
        self.shift += thousandths;
    }

    fn text(&mut self, code: &[u8]) {
        if self.shift.abs() >= 0.0005 {
            self.flush();
        }
        if !self.open {
            self.out.push('<');
            self.open = true;
        }
        code.iter().for_each(|b| self.out += &format!("{b:02X}"));
    }

    fn flush(&mut self) {
        if std::mem::take(&mut self.open) {
            self.out.push('>');
        }
        let shift = std::mem::take(&mut self.shift);
        if shift.abs() >= 0.0005 {
            self.out += &format!(" {} ", num(shift));
        }
    }

    /// Like `finish`, where the position afterwards does not matter.
    fn finish_text(mut self) -> String {
        self.shift = 0.0;
        self.finish()
    }

    /// The whole operation, or nothing if it would do nothing.
    fn finish(mut self) -> String {
        self.flush();
        if self.out.is_empty() { String::new() } else { format!("[{}] TJ\n", self.out.trim()) }
    }
}

impl Run<'_> {
    /// Text space units per thousandth of the font size, along the line.
    fn unit(&self) -> f64 {
        self.state.size * self.state.stretch / 1000.0
    }

    fn advance(&self, width: f32, is_space_byte: bool) -> f64 {
        let word = if is_space_byte { self.state.word_space } else { 0.0 };
        (f64::from(width) / 1000.0 * self.state.size + self.state.char_space + word) * self.state.stretch
    }

    /// Page units per text space unit, along the line.
    fn scale(&self) -> f64 {
        let m = mul(&self.line_matrix, &self.state.ctm);
        m[0].hypot(m[1])
    }

    /// The text matrix that puts the next character at `at` on the page.
    fn matrix_at(&self, at: (f64, f64)) -> Matrix {
        let back = invert(&self.state.ctm).unwrap_or(IDENTITY);
        let (x, y) = apply(&back, at.0, at.1);
        let m = &self.line_matrix;
        [m[0], m[1], m[2], m[3], x, y]
    }
}

struct Reader<'a> {
    doc: &'a Document,
    fonts: HashMap<(usize, Vec<u8>), Option<Rc<PageFont<'a>>>>,
}

fn numbers_of(args: &[Operand]) -> Vec<f64> {
    args.iter().filter_map(|a| if let Operand::Number(n) = a { Some(*n) } else { None }).collect()
}

impl<'a> Reader<'a> {
    fn font(&mut self, resources: Option<&'a Dictionary>, name: &[u8]) -> Option<Rc<PageFont<'a>>> {
        let resources = resources?;
        let key = (std::ptr::from_ref(resources) as usize, name.to_vec());
        if let Some(f) = self.fonts.get(&key) {
            return f.clone();
        }
        let dict = get_dict(self.doc, resources, b"Font").and_then(|f| get_dict(self.doc, f, name));
        let font = dict.and_then(|d| PageFont::load(self.doc, d)).map(Rc::new);
        self.fonts.insert(key, font.clone());
        font
    }

    fn mark(&self, op: &Op, resources: Option<&Dictionary>) -> Mark {
        let mut mark = Mark { start: op.start, end: op.end, without_text: None, mcid: None, list: None };
        let tag = match op.args.first() {
            Some(Operand::Name(n)) => name_token(n),
            _ => "/Span".into(),
        };
        match op.args.get(1) {
            Some(Operand::Dict(entries)) => {
                let value = |key: &[u8]| entries.iter().find(|e| e.0 == key).map(|e| &e.1);
                mark.mcid = value(b"MCID").and_then(|v| std::str::from_utf8(v).ok()?.trim().parse().ok());
                if value(b"ActualText").is_some() {
                    let mut kept = String::new();
                    for (k, v) in entries.iter().filter(|e| e.0 != b"ActualText") {
                        kept += &format!("{} {} ", name_token(k), String::from_utf8_lossy(v));
                    }
                    mark.without_text = Some(format!("{tag} <<{kept}>> BDC"));
                }
            }
            Some(Operand::Name(n)) => {
                let list = resources.and_then(|r| get_dict(self.doc, r, b"Properties"));
                if let Some(d) = list.and_then(|l| get_dict(self.doc, l, n)) {
                    mark.mcid = get_int(self.doc, d, b"MCID");
                    if d.has(b"ActualText") {
                        mark.list = Some(n.clone());
                        let id = mark.mcid.map_or(String::new(), |m| format!("/MCID {m}"));
                        mark.without_text = Some(format!("{tag} <<{id}>> BDC"));
                    }
                }
            }
            _ => {}
        }
        mark
    }

    fn read(&mut self, place: Place, data: Vec<u8>, resources: Option<&'a Dictionary>, start: State<'a>) -> Result<Content<'a>> {
        let mut out = Content { place, data: vec![], resources, runs: vec![], glyphs: vec![], marks: vec![], forms: vec![] };
        let mut s = start;
        let mut saved: Vec<State> = vec![];
        let mut open: Vec<usize> = vec![];
        let mut lm = IDENTITY;
        // `None` once the position is lost, until the next line starts.
        let mut moved = Some(0.0);
        for_each_op(&data, |op| {
            let n = numbers_of(op.args);
            let arg = |i: usize| n.get(i).copied().unwrap_or(0.0);
            let next_line = |lm: &mut Matrix, x: f64, y: f64| *lm = mul(&[1.0, 0.0, 0.0, 1.0, x, y], lm);
            match op.name {
                b"q" if saved.len() < 512 => saved.push(s.clone()),
                b"Q" => s = saved.pop().unwrap_or_else(|| s.clone()),
                b"cm" => {
                    if let Ok(m) = Matrix::try_from(n) {
                        s.ctm = mul(&m, &s.ctm);
                    }
                }
                b"BT" => (lm, moved) = (IDENTITY, Some(0.0)),
                b"Tf" => {
                    s.font = match op.args.first() {
                        Some(Operand::Name(name)) => self.font(resources, name).map(|f| (name.clone(), f)),
                        _ => None,
                    };
                    s.size = arg(0);
                }
                b"Tc" => s.char_space = arg(0),
                b"Tw" => s.word_space = arg(0),
                b"Tz" => s.stretch = arg(0) / 100.0,
                b"TL" => s.leading = arg(0),
                b"Tr" => s.mode = arg(0) as i64,
                b"Td" | b"TD" => {
                    if op.name == b"TD" {
                        s.leading = -arg(1);
                    }
                    next_line(&mut lm, arg(0), arg(1));
                    moved = Some(0.0);
                }
                b"Tm" => {
                    if let Ok(m) = Matrix::try_from(n) {
                        (lm, moved) = (m, Some(0.0));
                    }
                }
                b"T*" => {
                    next_line(&mut lm, 0.0, -s.leading);
                    moved = Some(0.0);
                }
                b"g" | b"rg" | b"k" | b"sc" | b"scn" => {
                    let v: Vec<f32> = n.iter().map(|v| *v as f32).collect();
                    s.color = components_to_rgb(&v).unwrap_or([0, 0, 0]);
                }
                b"cs" => s.color = [0, 0, 0],
                b"gs" => {
                    let name = if let Some(Operand::Name(n)) = op.args.first() { n.as_slice() } else { b"" };
                    let list = resources.and_then(|r| get_dict(self.doc, r, b"ExtGState"));
                    // A rare way to choose a font, not followed here.
                    if list.and_then(|l| get_dict(self.doc, l, name)).is_some_and(|d| d.has(b"Font")) {
                        s.font = None;
                    }
                }
                b"BMC" | b"BDC" => {
                    open.push(out.marks.len());
                    out.marks.push(self.mark(&op, resources));
                }
                b"EMC" => _ = open.pop(),
                b"Do" => {
                    if let Some(Operand::Name(name)) = op.args.first() {
                        out.forms.push((name.clone(), s.clone()));
                    }
                }
                b"Tj" | b"TJ" | b"'" | b"\"" => {
                    let mut prefix = String::new();
                    if op.name == b"\"" {
                        (s.word_space, s.char_space) = (arg(0), arg(1));
                        prefix = format!("{} Tw {} Tc ", num(arg(0)), num(arg(1)));
                    }
                    if matches!(op.name, b"'" | b"\"") {
                        next_line(&mut lm, 0.0, -s.leading);
                        moved = Some(0.0);
                        prefix += "T* ";
                    }
                    let one;
                    let parts: &[Operand] = match op.args.last() {
                        Some(Operand::Array(a)) => a,
                        Some(o @ Operand::Text(_)) => {
                            one = [o.clone()];
                            &one
                        }
                        _ => &[],
                    };
                    let (Some((_, font)), Some(before)) = (s.font.clone(), moved) else {
                        moved = None;
                        return;
                    };
                    let mut run = Run {
                        start: op.start,
                        end: op.end,
                        prefix,
                        state: s.clone(),
                        line_matrix: lm,
                        after: before,
                        elements: vec![],
                        marks: open.clone(),
                    };
                    let m = mul(&lm, &s.ctm);
                    let sign = if s.size * s.stretch < 0.0 { -1.0 } else { 1.0 };
                    let length = m[0].hypot(m[1]) * sign;
                    let dir = (m[0] / length, m[1] / length);
                    let em = m[2].hypot(m[3]) * s.size.abs();
                    // Hidden text belongs to a scanned picture, and changing it would show nothing.
                    let usable = (0..=2).contains(&s.mode)
                        && invert(&m).is_some()
                        && run.unit().is_normal()
                        && dir.0.is_finite()
                        && dir.1.is_finite()
                        && em > 0.1;
                    for part in parts {
                        match part {
                            Operand::Number(v) => {
                                run.after -= v * run.unit();
                                run.elements.push(Element::Shift(*v));
                            }
                            Operand::Text(t) => {
                                for code in font.split(t) {
                                    let advance = run.advance(code.width, code.bytes == [32]);
                                    let at = apply(&m, run.after, 0.0);
                                    let u0 = at.0 * dir.0 + at.1 * dir.1;
                                    run.after += advance;
                                    run.elements.push(Element::Glyph(out.glyphs.len()));
                                    out.glyphs.push(Glyph {
                                        run: if usable { out.runs.len() } else { usize::MAX },
                                        code,
                                        advance,
                                        u0,
                                        u1: u0 + advance * length,
                                        v: at.1 * dir.0 - at.0 * dir.1,
                                        dir,
                                        em,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                    moved = Some(run.after).filter(|v| v.is_finite());
                    out.runs.push(run);
                }
                _ => {}
            }
        });
        if out.glyphs.len() > MAX_GLYPHS {
            bail!("this page has too much text to change");
        }
        out.data = data;
        Ok(out)
    }
}

impl Content<'_> {
    /// Joins characters that stand on one line and close to each other, whatever
    /// order and pieces the file draws them in.
    fn lines(&self) -> Vec<Line> {
        // Rows first: characters on nearly the same baseline. Large text comes first,
        // so that small raised or lowered marks join the line they belong to.
        struct Row {
            v: f64,
            em: f64,
            glyphs: Vec<usize>,
        }
        let mut order: Vec<usize> = (0..self.glyphs.len()).filter(|i| self.glyphs[*i].run != usize::MAX).collect();
        order.sort_by(|a, b| self.glyphs[*b].em.total_cmp(&self.glyphs[*a].em));
        let largest = order.first().map_or(0.0, |i| self.glyphs[*i].em);
        let mut rows: Vec<Row> = vec![];
        let mut index: BTreeMap<((i32, i32), i64), Vec<usize>> = BTreeMap::new();
        let key = |v: f64| (v * 100.0) as i64;
        for i in order {
            let g = &self.glyphs[i];
            let dir = ((g.dir.0 * 100.0).round() as i32, (g.dir.1 * 100.0).round() as i32);
            let exact = g.em * 0.05;
            let near = |reach: f64| {
                index
                    .range((dir, key(g.v - reach) - 1)..=(dir, key(g.v + reach) + 1))
                    .flat_map(|(_, r)| r)
                    .copied()
                    .filter(|r| {
                        let d = (rows[*r].v - g.v).abs();
                        d <= exact || d < 0.45 * rows[*r].em.min(g.em * 1.5)
                    })
                    .min_by(|a, b| (rows[*a].v - g.v).abs().total_cmp(&(rows[*b].v - g.v).abs()))
            };
            match near(exact).or_else(|| near(0.45 * largest.min(g.em * 1.5))) {
                Some(r) => rows[r].glyphs.push(i),
                None => {
                    index.entry((dir, key(g.v))).or_default().push(rows.len());
                    rows.push(Row { v: g.v, em: g.em, glyphs: vec![i] });
                }
            }
        }
        let mut lines = vec![];
        for mut row in rows {
            row.glyphs.sort_by(|a, b| self.glyphs[*a].u0.total_cmp(&self.glyphs[*b].u0));
            let mut distances: Vec<f64> = (row.glyphs.windows(2))
                .map(|w| (&self.glyphs[w[0]], &self.glyphs[w[1]]))
                .filter(|(a, b)| !is_blank(&a.code.text) && !is_blank(&b.code.text))
                .map(|(a, b)| (b.u0 - a.u1) / a.em.max(b.em))
                .collect();
            distances.sort_by(f64::total_cmp);
            let usual = distances.get(distances.len() / 2).copied().unwrap_or(0.0);
            let spread = if distances.len() > 2 && (0.08..1.0).contains(&usual) { usual } else { 0.0 };
            let tracking = spread * row.em;
            let mut items: Vec<Item> = vec![];
            let mut blanks: Vec<Item> = vec![];
            for i in row.glyphs {
                let g = &self.glyphs[i];
                let item = Item { text: g.code.text.clone(), glyphs: vec![i], u0: g.u0, u1: g.u1 };
                if is_blank(&item.text) {
                    blanks.push(item);
                    continue;
                }
                if let Some(last) = items.last_mut() {
                    // The same letter again, a hair to the side: a way to draw bold text.
                    if last.text == item.text && (g.u0 - last.u0).abs() < 0.12 * g.em && (g.u1 - g.u0) > 0.15 * g.em {
                        last.glyphs.push(i);
                        continue;
                    }
                    let em = g.em.max(self.glyphs[last.glyphs[0]].em);
                    let gap = g.u0 - last.u1;
                    if gap < 0.03 * em {
                        blanks.clear(); // spaces drawn under letters separate nothing
                    }
                    if gap > em * if blanks.len() == 1 { 3.0 } else { 1.2 } {
                        let trailing = blanks.drain(..).flat_map(|b| b.glyphs).collect();
                        lines.push(Line { items: std::mem::take(&mut items), tracking, trailing });
                    } else if blanks.is_empty() {
                        let both_cjk = |a: &str, b: &str| a.chars().chain(b.chars()).all(fonts::is_cjk);
                        if gap > em * (spread + if both_cjk(&last.text, &item.text) { 0.5 } else { 0.18 }) {
                            items.push(Item { text: " ".into(), glyphs: vec![], u0: item.u0 - gap, u1: item.u0 });
                        }
                    }
                }
                if items.is_empty() {
                    blanks.clear(); // blanks before a line are not part of it
                }
                items.append(&mut blanks);
                items.push(item);
            }
            lines.push(Line { items, tracking, trailing: blanks.into_iter().flat_map(|b| b.glyphs).collect() });
        }
        lines.retain(|l| !l.items.is_empty());
        lines
    }

    fn describe(&self, line: &Line, geom: &PageGeom) -> TextLine {
        let glyphs = || line.items.iter().flat_map(|i| &i.glyphs).map(|g| &self.glyphs[*g]);
        let biggest = glyphs().max_by(|a, b| a.em.total_cmp(&b.em)).expect("lines have characters");
        let run = &self.runs[biggest.run];
        let (up, down) = run.state.font.as_ref().map_or((0.75, -0.22), |f| (f.1.ascent, f.1.descent));
        let (dx, dy) = biggest.dir;
        // Mirrored text has its top on the other side of the baseline.
        let m = mul(&run.line_matrix, &run.state.ctm);
        let side = if (m[0] * m[3] - m[1] * m[2]) < 0.0 { -1.0 } else { 1.0 };
        let point = |u: f64, v: f64| {
            let v = biggest.v + v * side * biggest.em;
            geom.to_view((u * dx - v * dy) as f32, (u * dy + v * dx) as f32)
        };
        let u0 = glyphs().map(|g| g.u0).fold(f64::MAX, f64::min);
        let u1 = glyphs().map(|g| g.u1).fold(f64::MIN, f64::max);
        let rect = Rect::from_points(point(u0, down.into()), point(u1, up.into()))
            .union(&Rect::from_points(point(u0, up.into()), point(u1, down.into())));
        let text: String = line.items.iter().map(|i| i.text.as_str()).collect();
        let once = !matches!(self.place, Place::Form { once: false, .. });
        let problem = if text.chars().all(|c| c == '\u{fffd}' || c.is_whitespace()) {
            Some("This text cannot be changed: the PDF does not say which letters it is made of.")
        } else if text.chars().any(is_right_to_left) {
            Some("Text that runs from right to left cannot be changed yet.")
        } else if !once {
            Some("This text cannot be changed on its own: the PDF draws the same piece in several places.")
        } else {
            None
        };
        TextLine { rect, text, size: biggest.em as f32, color: run.state.color, problem }
    }
}

/// How a line turns into its new text, from left to right.
#[derive(Debug, PartialEq)]
enum Step {
    /// These items stay.
    Keep(Range<usize>),
    /// These items (perhaps none) give way to this text (perhaps empty).
    Swap(Range<usize>, String),
}

/// Keeps as much as possible, so that letters in other fonts and colours stay as they are.
fn compare(items: &[Item], new: &str) -> Vec<Step> {
    let mut rest = new;
    let mut head = 0;
    while let Some(r) = items.get(head).and_then(|i| rest.strip_prefix(i.text.as_str())) {
        (rest, head) = (r, head + 1);
    }
    let mut tail = items.len();
    while tail > head
        && let Some(r) = rest.strip_suffix(items[tail - 1].text.as_str())
    {
        (rest, tail) = (r, tail - 1);
    }
    // The longest common part of what is left.
    let middle = &items[head..tail];
    let cuts: Vec<usize> = rest.char_indices().map(|c| c.0).chain([rest.len()]).collect();
    let (n, m) = (middle.len(), cuts.len());
    let mut kept: Vec<(usize, usize, usize)> = vec![]; // item, byte, bytes
    if n * m <= 4_000_000 {
        let mut best = vec![0u32; (n + 1) * m];
        let step = |i: usize, j: usize| {
            let t = middle[i].text.as_str();
            rest[cuts[j]..].starts_with(t).then(|| j + t.chars().count())
        };
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                let skip = best[(i + 1) * m + j].max(if j + 1 < m { best[i * m + j + 1] } else { 0 });
                best[i * m + j] = step(i, j).map_or(skip, |k| skip.max(best[(i + 1) * m + k] + 1));
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && best[i * m + j] > 0 {
            match step(i, j) {
                Some(k) if best[i * m + j] == best[(i + 1) * m + k] + 1 => {
                    kept.push((head + i, cuts[j], cuts[k] - cuts[j]));
                    (i, j) = (i + 1, k);
                }
                _ if best[i * m + j] == best[(i + 1) * m + j] => i += 1,
                _ => j += 1,
            }
        }
        // A letter or two in common is chance.
        kept = kept
            .chunk_by(|a, b| a.0 + 1 == b.0 && a.1 + a.2 == b.1)
            .filter(|run| run.len() > 2 || run.iter().any(|k| items[k.0].text.contains('\u{fffd}')))
            .flatten()
            .copied()
            .collect();
    }
    let mut out = vec![];
    let keep = |out: &mut Vec<Step>, range: Range<usize>| match out.last_mut() {
        _ if range.is_empty() => {}
        Some(Step::Keep(r)) => r.end = range.end,
        _ => out.push(Step::Keep(range)),
    };
    keep(&mut out, 0..head);
    let (mut item, mut byte) = (head, 0);
    for (i, b, len) in kept.into_iter().chain([(tail, rest.len(), 0)]) {
        if item < i || byte < b {
            out.push(Step::Swap(item..i, rest[byte..b].to_owned()));
        }
        keep(&mut out, if len == 0 { tail..items.len() } else { i..i + 1 });
        (item, byte) = (i + 1, b + len);
    }
    out
}

/// Text by font (none for the one of the old text) and what to show in it.
type Pieces = Vec<(Option<usize>, Shown)>;

/// New text and where it goes.
struct Insert {
    /// The character whose style it takes.
    model: usize,
    start: f64,
    pieces: Pieces,
}

/// The new content and what it needs.
struct Plan {
    content: Vec<u8>,
    typeset: Typeset,
    /// Names given to the fonts of `typeset`; the first is its simple font.
    names: Vec<String>,
    mcids: Vec<i64>,
    /// Property lists that are no longer used.
    lists: Vec<Vec<u8>>,
    /// Where each character of the new line begins along it, then where the last one ends.
    stops: Vec<f64>,
}

impl Content<'_> {
    /// Shapes `text` in the font of `model` as far as that has the characters, and says
    /// how far each character reaches on the page.
    fn shape(&self, text: &str, model: usize, line: &Line, typeset: &mut Typeset) -> Result<(Pieces, Vec<f64>)> {
        let run = &self.runs[self.glyphs[model].run];
        let (_, font) = run.state.font.as_ref().context("this text has no font")?;
        let used: HashMap<&str, &Code> = (self.glyphs.iter())
            .filter(|g| g.run != usize::MAX && g.code.width > 0.0)
            .filter(|g| self.runs[g.run].state.font.as_ref().is_some_and(|f| Rc::ptr_eq(&f.1, font)))
            .map(|g| (g.code.text.as_str(), &g.code))
            .collect();
        // Some files leave out spaces and only move on; this line's own gaps show how far.
        let gaps: Vec<f64> =
            line.items.iter().filter(|i| i.glyphs.is_empty()).map(|i| (i.u1 - i.u0) / run.scale()).collect();
        let tracking = line.tracking / run.scale();
        let mut pieces: Pieces = vec![(None, Shown::default())];
        let mut width = 0.0;
        let mut reach = vec![];
        typeset.prefer(font.substitutes());
        for c in text.chars() {
            let c = if c.is_whitespace() && c != '\u{3000}' { ' ' } else { c };
            let own = || match used.get(c.encode_utf8(&mut [0; 4]) as &str) {
                Some(code) => Some((code.bytes.clone(), code.width)),
                None => font.encode(c).map(|code| (code.bytes, code.width)),
            };
            let (which, bytes, advance) = if c == ' ' && !gaps.is_empty() {
                (None, vec![], gaps.iter().sum::<f64>() / gaps.len() as f64)
            } else if let Some((bytes, width)) = own() {
                let advance = run.advance(width, bytes == [32]);
                (None, bytes, advance)
            } else if c == ' ' {
                (None, vec![], run.unit() * 250.0)
            } else {
                let g = typeset.glyph(c).with_context(|| format!("no installed font has the character “{c}”"))?;
                let bytes = if g.font == 0 { vec![g.code as u8] } else { g.code.to_be_bytes().to_vec() };
                (Some(g.font), bytes, run.advance(g.width, false))
            };
            width += advance;
            if bytes.is_empty() {
                reach.push(width * run.scale());
                pieces.last_mut().expect("never empty").1.shift(-advance / run.unit());
                continue;
            }
            if pieces.last().is_none_or(|p| p.0 != which) {
                pieces.push((which, Shown::default()));
            }
            let shown = &mut pieces.last_mut().expect("never empty").1;
            shown.text(&bytes);
            if tracking > 0.0 {
                shown.shift(-tracking / run.unit());
                width += tracking;
            }
            reach.push(width * run.scale());
        }
        Ok((pieces, reach))
    }

    fn plan(&self, doc: &Document, line: &Line, new: &str) -> Result<Plan> {
        let items = &line.items;
        let mut typeset = Typeset::new(Font::helvetica());
        let mut gone = HashSet::new();
        // By how much characters move along the line.
        let mut moved: HashMap<usize, f64> = HashMap::new();
        let mut inserts: Vec<Insert> = vec![];
        let mut shift = 0.0f64;
        let mut stops = vec![];
        for step in compare(items, new) {
            match step {
                Step::Keep(range) => {
                    for i in &items[range.clone()] {
                        let n = i.text.chars().count();
                        stops.extend((0..n).map(|k| i.u0 + (i.u1 - i.u0) * k as f64 / n as f64 + shift));
                    }
                    if shift.abs() > 0.001 {
                        moved.extend(items[range].iter().flat_map(|i| &i.glyphs).map(|g| (*g, shift)));
                    }
                }
                Step::Swap(range, text) => {
                    if text.contains('\u{fffd}') {
                        bail!("Letters shown as \u{fffd} are not known to the PDF, so they can stay or be deleted, but not moved.");
                    }
                    gone.extend(items[range.clone()].iter().flat_map(|i| i.glyphs.iter().copied()));
                    let first = |i: &Item| i.glyphs.first().copied();
                    let model = (items[range.clone()].iter().find_map(first))
                        .or_else(|| items[..range.start].iter().rev().find_map(first))
                        .or_else(|| items[range.end..].iter().find_map(first))
                        .context("there is no text here")?;
                    let start = match items.get(range.start) {
                        Some(i) => i.u0,
                        None => items[range.start - 1].u1,
                    } + shift;
                    let mut width = 0.0;
                    if !text.is_empty() {
                        let (pieces, reach) = self.shape(&text, model, line, &mut typeset)?;
                        width = reach.last().copied().unwrap_or(0.0);
                        stops.extend([0.0].iter().chain(&reach).take(reach.len()).map(|r| start + r));
                        inserts.push(Insert { model, start, pieces });
                    }
                    let old_end = items.get(range.end).or(items.last()).map_or(start, |i| if range.end < items.len() { i.u0 } else { i.u1 });
                    shift = start + width - old_end;
                }
            }
        }
        if shift.abs() > 0.001 {
            moved.extend(line.trailing.iter().map(|g| (*g, shift)));
        }
        stops.push(items.last().map_or(0.0, |i| i.u1) + shift);

        // Names for more fonts that the content does not use yet.
        let taken = self.resources.and_then(|r| get_dict(doc, r, b"Font"));
        let fonts_used = inserts.iter().flat_map(|i| &i.pieces).filter_map(|p| p.0).max().map_or(0, |n| n + 1);
        let names: Vec<String> = (0..)
            .map(|i| format!("PEE{i}"))
            .filter(|n| taken.is_none_or(|t| !t.has(n.as_bytes())))
            .take(fonts_used)
            .collect();

        let mut touched: Vec<usize> =
            gone.iter().chain(moved.keys()).chain(inserts.iter().map(|i| &i.model)).map(|g| self.glyphs[*g].run).collect();
        touched.sort_unstable();
        touched.dedup();
        let mut edits: Vec<(usize, usize, String)> = vec![];
        let mut marks = HashSet::new();
        for r in touched {
            marks.extend(self.runs[r].marks.iter().copied());
            let (here, later) = inserts.into_iter().partition(|i| self.glyphs[i.model].run == r);
            inserts = later;
            edits.push((self.runs[r].start, self.runs[r].end, self.redraw(r, &gone, &moved, here, &names)));
        }
        let (mut mcids, mut lists) = (vec![], vec![]);
        for m in marks.into_iter().map(|m| &self.marks[m]) {
            mcids.extend(m.mcid);
            lists.extend(m.list.clone());
            edits.extend(m.without_text.clone().map(|t| (m.start, m.end, t)));
        }
        edits.sort_unstable();

        let mut content = Vec::with_capacity(self.data.len() + 1024);
        let mut at = 0;
        for (start, end, text) in edits {
            content.extend(&self.data[at..start]);
            // The old text may have followed other commands without a space.
            content.push(b'\n');
            content.extend(text.bytes());
            content.push(b'\n');
            at = end;
        }
        content.extend(&self.data[at..]);
        let mut mentioned = HashSet::new();
        crate::pages::collect_names(&content, &mut mentioned);
        lists.retain(|l| !mentioned.contains(l));
        Ok(Plan { content, typeset, names, mcids, lists, stops })
    }

    /// What takes the place of one text-showing operator.
    fn redraw(&self, run: usize, gone: &HashSet<usize>, moved: &HashMap<usize, f64>, inserts: Vec<Insert>, names: &[String]) -> String {
        let run = &self.runs[run];
        // A point on the page `along` the baseline of a glyph.
        let point = |g: &Glyph, along: f64| (along * g.dir.0 - g.v * g.dir.1, along * g.dir.1 + g.v * g.dir.0);
        let mut kept = Shown::default();
        let mut extra = String::new();
        // Characters that move by the same distance, being collected.
        let mut group: Option<(f64, Shown)> = None;
        for e in &run.elements {
            match e {
                Element::Shift(v) => {
                    kept.shift(*v);
                    if let Some((_, s)) = &mut group {
                        s.shift(*v);
                    }
                }
                Element::Glyph(i) => {
                    let g = &self.glyphs[*i];
                    let skip = -g.advance / run.unit();
                    if gone.contains(i) || moved.contains_key(i) {
                        kept.shift(skip);
                    } else {
                        kept.text(&g.code.bytes);
                    }
                    if let Some(by) = moved.get(i) {
                        if group.as_ref().is_none_or(|(d, _)| (d - by).abs() > 0.001) {
                            extra += &group.take().map_or(String::new(), |(_, s)| s.finish_text());
                            extra += &matrix_op(&run.matrix_at(point(g, g.u0 + by)));
                            group = Some((*by, Shown::default()));
                        }
                        if let Some((_, s)) = &mut group {
                            s.text(&g.code.bytes);
                        }
                    } else if let Some((_, s)) = &mut group {
                        s.shift(skip);
                    }
                }
            }
        }
        extra += &group.map_or(String::new(), |(_, s)| s.finish_text());
        let size = num(run.state.size);
        let own = run.state.font.as_ref().map_or(String::new(), |f| name_token(&f.0));
        for insert in inserts {
            let model = &self.glyphs[insert.model];
            extra += &matrix_op(&run.matrix_at(point(model, insert.start)));
            let mut current = None;
            for (which, shown) in insert.pieces {
                let text = shown.finish();
                if which != current && !text.is_empty() {
                    let name = which.map_or_else(|| own.clone(), |i| format!("/{}", names[i]));
                    extra += &format!("{name} {size} Tf\n");
                    current = which;
                }
                extra += &text;
            }
            if current.is_some() {
                extra += &format!("{own} {size} Tf\n");
            }
        }
        if extra.is_empty() {
            return format!("{}{}", run.prefix, kept.finish()).trim_end().into();
        }
        // Whatever is shown next continues from where it did before.
        let mut back = Shown::default();
        back.shift(-run.after / run.unit());
        format!("{}{}{extra}{}{}", run.prefix, kept.finish_text(), matrix_op(&run.line_matrix), back.finish()).trim_end().into()
    }
}

impl Editor {
    /// The page's own content and the forms it draws.
    fn page_contents(&self, page: ObjId) -> Result<Vec<Content<'_>>> {
        let doc = &self.doc;
        let parts = match self.dict(page).and_then(|d| d.get(b"Contents").ok()).and_then(|o| resolve(doc, o)) {
            Some(Object::Array(a)) => a.iter().collect(),
            Some(s @ Object::Stream(_)) => vec![s],
            _ => vec![],
        };
        let mut data = vec![];
        for p in parts {
            if let Some(Object::Stream(s)) = resolve(doc, p) {
                data.extend(s.get_plain_content_with_limit(MAX_DECODED).context("the page could not be read")?);
                data.push(b'\n');
                if data.len() > MAX_DECODED {
                    bail!("this page is too large to change");
                }
            }
        }
        let resources = self.inherited(page, b"Resources").and_then(|o| resolve(doc, o)).and_then(as_dict);
        let mut reader = Reader { doc, fonts: HashMap::new() };
        let start = State {
            ctm: IDENTITY,
            font: None,
            size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            stretch: 1.0,
            leading: 0.0,
            mode: 0,
            color: [0, 0, 0],
        };
        let main = reader.read(Place::Page, data, resources, start)?;
        let mut forms = vec![];
        let mut total = main.glyphs.len();
        let objects = resources.and_then(|r| get_dict(doc, r, b"XObject"));
        let object = |name: &[u8]| objects.and_then(|x| x.get(name).ok()).and_then(|o| o.as_reference().ok());
        for (name, state) in &main.forms {
            let Some(id) = object(name) else { continue };
            let Some(Object::Stream(s)) = doc.objects.get(&id) else { continue };
            if get_name(doc, &s.dict, b"Subtype") != Some(b"Form") {
                continue;
            }
            let Ok(data) = s.get_plain_content_with_limit(MAX_DECODED) else { continue };
            let once = main.forms.iter().filter(|f| object(&f.0) == Some(id)).count() == 1;
            let mut state = state.clone();
            if let Some(m) = get_nums(doc, &s.dict, b"Matrix")
                && let Ok(m) = <[f32; 6]>::try_from(m)
            {
                state.ctm = mul(&m.map(f64::from), &state.ctm);
            }
            let own = get_dict(doc, &s.dict, b"Resources").or(resources);
            let content = reader.read(Place::Form { name: name.clone(), id, once }, data, own, state)?;
            total += content.glyphs.len();
            if total > MAX_GLYPHS {
                bail!("this page has too much text to change");
            }
            forms.push(content);
        }
        Ok(std::iter::once(main).chain(forms).collect())
    }

    /// The lines of text on a page that may be changed with `replace_line`.
    pub fn text_lines(&self, page: usize) -> Result<Vec<TextLine>> {
        let id = self.page_id(page)?;
        let geom = self.geom_of(id);
        let contents = self.page_contents(id)?;
        Ok(contents.iter().flat_map(|c| c.lines().into_iter().map(|l| c.describe(&l, &geom)).collect::<Vec<_>>()).collect())
    }

    /// Line number `line` of `text_lines`, which must still read `old`, and its content.
    fn find_line<'c, 'd>(contents: &'c [Content<'d>], geom: &PageGeom, line: usize, old: &str) -> Result<(&'c Content<'d>, Line)> {
        let mut index = line;
        for c in contents {
            let mut lines = c.lines();
            if index < lines.len() {
                let line = lines.swap_remove(index);
                let shown = c.describe(&line, geom);
                if shown.text != old {
                    break;
                }
                if let Some(problem) = shown.problem {
                    bail!(problem);
                }
                return Ok((c, line));
            }
            index -= lines.len();
        }
        bail!("this text is no longer there")
    }

    /// Where the characters of a line would stand if it read `new`: the left edge of each
    /// on the displayed page, then the right edge of the last one. `None` for lines that do
    /// not run from left to right there.
    pub fn line_stops(&self, page: usize, line: usize, old: &str, new: &str) -> Result<Option<Vec<f32>>> {
        let id = self.page_id(page)?;
        let geom = self.geom_of(id);
        let contents = self.page_contents(id)?;
        let (content, line) = Self::find_line(&contents, &geom, line, old)?;
        let plan = content.plan(&self.doc, &line, new)?;
        let Some(g) = line.items.iter().find_map(|i| i.glyphs.first()).map(|g| &content.glyphs[*g]) else { return Ok(None) };
        let at = |u: f64| geom.to_view((u * g.dir.0 - g.v * g.dir.1) as f32, (u * g.dir.1 + g.v * g.dir.0) as f32);
        let (a, b) = (at(g.u0), at(g.u0 + 100.0));
        if (a.y - b.y).abs() > 0.5 || b.x < a.x {
            return Ok(None);
        }
        Ok(Some(plan.stops.iter().map(|u| at(*u).x).collect()))
    }

    /// Changes line number `line` of `text_lines`, which must still read `old`. The rest of
    /// the line moves to make room. An empty `new` removes the line.
    pub fn replace_line(&mut self, page: usize, line: usize, old: &str, new: &str) -> Result<()> {
        let id = self.page_id(page)?;
        let new: String = new.trim_end().chars().filter(|c| !matches!(c, '\r')).map(|c| if c == '\n' { ' ' } else { c }).collect();
        if new == old {
            return Ok(());
        }
        let geom = self.geom_of(id);
        let contents = self.page_contents(id)?;
        let (content, line) = Self::find_line(&contents, &geom, line, old)?;
        // Unknown characters may stay, but not be typed.
        let known: String = new.chars().filter(|c| *c != '\u{fffd}' && !old.contains(*c)).collect();
        fonts::check(&known)?;
        let plan = content.plan(&self.doc, &line, &new)?;
        let place = content.place.clone();
        self.store(id, place, plan)
    }

    fn store(&mut self, page: ObjId, place: Place, plan: Plan) -> Result<()> {
        let mut added: Vec<(String, Object)> = vec![];
        if !plan.names.is_empty() {
            let objects = plan.typeset.embed_fonts(&mut self.doc)?;
            let all = std::iter::once(plan.typeset.base.object.clone()).chain(objects.into_iter().map(Object::Reference));
            added = plan.names.into_iter().zip(all).collect();
        }
        let mut old = vec![];
        let parents = match place {
            Place::Page => {
                if !added.is_empty() {
                    let fonts = self.own_resources(page, "Font")?;
                    added.into_iter().for_each(|(n, o)| fonts.set(n, o));
                }
                if !plan.lists.is_empty() {
                    let lists = self.own_resources(page, "Properties")?;
                    for l in &plan.lists {
                        if let Some(o) = lists.remove(l) {
                            visit_refs(&o, &mut |r| old.push(r));
                        }
                    }
                }
                let mut stream = Stream::new(Dictionary::new(), plan.content);
                stream.compress()?;
                let stream = add_object(&mut self.doc, stream)?;
                let d = dict_mut(&mut self.doc, page)?;
                if let Ok(o) = d.get(b"Contents") {
                    visit_refs(o, &mut |r| old.push(r));
                }
                d.set("Contents", Object::Reference(stream));
                self.dict(page).and_then(|d| get_int(&self.doc, d, b"StructParents"))
            }
            Place::Form { name, id, .. } => {
                let Some(Object::Stream(form)) = self.doc.objects.get(&id) else { bail!("this text is no longer there") };
                let mut dict = form.dict.clone();
                for key in [&b"Filter"[..], b"DecodeParms", b"Length", b"PieceInfo"] {
                    dict.remove(key);
                }
                if !added.is_empty() {
                    let own = get_dict(&self.doc, &dict, b"Resources").cloned();
                    let inherited = || self.inherited(page, b"Resources").and_then(|o| resolve(&self.doc, o)).and_then(as_dict).cloned();
                    let mut resources = own.or_else(inherited).unwrap_or_default();
                    let mut fonts = get_dict(&self.doc, &resources, b"Font").cloned().unwrap_or_default();
                    added.into_iter().for_each(|(n, o)| fonts.set(n, o));
                    resources.set("Font", fonts);
                    dict.set("Resources", resources);
                }
                let parents = get_int(&self.doc, &dict, b"StructParents");
                let mut form = Stream::new(dict, plan.content);
                form.compress()?;
                // Other pages may draw the same form, so this page gets its own.
                let new = add_object(&mut self.doc, form)?;
                self.own_resources(page, "XObject")?.set(name, Object::Reference(new));
                old.push(id);
                parents
            }
        };
        // Pictures of the page and other programs' private copies still show the old text.
        let d = dict_mut(&mut self.doc, page)?;
        for key in [&b"Thumb"[..], b"PieceInfo"] {
            if let Some(o) = d.remove(key) {
                visit_refs(&o, &mut |r| old.push(r));
            }
        }
        if let Some(parents) = parents {
            self.forget_spoken_text(parents, &plan.mcids);
        }
        drop_orphans(&mut self.doc, old);
        self.drop_usage_rights();
        Ok(())
    }

    /// Tagged files may spell out what a piece of the page says; that no longer holds.
    fn forget_spoken_text(&mut self, parents: i64, mcids: &[i64]) {
        let doc = &self.doc;
        let tree = self.catalog().and_then(|c| get_dict(doc, c, b"StructTreeRoot")).and_then(|r| r.get(b"ParentTree").ok());
        let Some(tree) = tree.filter(|_| !mcids.is_empty()) else { return };
        let entry = tree_entries(doc, tree, b"Nums").into_iter().find(|(k, _)| k.as_i64().ok() == Some(parents));
        let Some(Object::Array(list)) = entry.as_ref().and_then(|e| resolve(doc, &e.1)) else { return };
        let mut stale = vec![];
        for id in mcids.iter().filter_map(|m| usize::try_from(*m).ok()) {
            let mut next = list.get(id).and_then(|o| o.as_reference().ok());
            for _ in 0..MAX_TREE_DEPTH {
                let Some((id, d)) = next.and_then(|id| Some((id, self.dict(id)?))) else { break };
                if d.has(b"ActualText") {
                    stale.push(id);
                }
                next = d.get(b"P").ok().and_then(|p| p.as_reference().ok());
            }
        }
        for id in stale {
            if let Ok(d) = dict_mut(&mut self.doc, id) {
                d.remove(b"ActualText");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(old: &[&str], new: &str) -> Vec<Step> {
        let items: Vec<Item> =
            old.iter().map(|t| Item { text: t.to_string(), glyphs: vec![0], u0: 0.0, u1: 0.0 }).collect();
        compare(&items, new)
    }

    #[test]
    fn only_what_changed_is_replaced() {
        let letters = |s: &'static str| -> Vec<&'static str> { s.split("").filter(|c| !c.is_empty()).collect() };
        let swap = |r: Range<usize>, s: &str| Step::Swap(r, s.into());
        assert_eq!(steps(&letters("price 10"), "price 12"), [Step::Keep(0..7), swap(7..8, "2")]);
        assert_eq!(steps(&letters("ab"), "ab"), [Step::Keep(0..2)]);
        assert_eq!(steps(&letters("ab"), ""), [swap(0..2, "")]);
        assert_eq!(steps(&letters("ab"), "xab"), [swap(0..0, "x"), Step::Keep(0..2)]);
        assert_eq!(steps(&letters("ab"), "abc"), [Step::Keep(0..2), swap(2..2, "c")]);
        assert_eq!(
            steps(&letters("1 middle 2"), "3 middle 4"),
            [swap(0..1, "3"), Step::Keep(1..9), swap(9..10, "4")]
        );
        // One drawn piece may stand for several letters.
        assert_eq!(steps(&["o", "ffi", "ce"], "office s"), [Step::Keep(0..3), swap(3..3, " s")]);
        assert_eq!(steps(&["o", "ffi", "ce"], "ofce"), [Step::Keep(0..1), swap(1..2, "f"), Step::Keep(2..3)]);
        // Letters shared by chance do not chop up a new word.
        assert_eq!(steps(&letters("table"), "chairs"), [swap(0..5, "chairs")]);
    }

    #[test]
    fn steps_always_give_the_new_text() {
        let old = "The quick brown 狐狸 jumps over 13 lazy dogs";
        let items: Vec<String> = old.chars().map(String::from).collect();
        let refs: Vec<&str> = items.iter().map(String::as_str).collect();
        for new in ["", "x", "The brown 狐 jumps", "over over over", "13 lazy dogs The quick brown", "A quick, brown 狐狸 jumped over 14 lazy dogs!"] {
            let mut at = 0;
            let mut got = String::new();
            for s in steps(&refs, new) {
                let (Step::Keep(r) | Step::Swap(r, _)) = &s;
                assert_eq!(r.start, at);
                at = r.end;
                match &s {
                    Step::Keep(r) => got += &refs[r.clone()].concat(),
                    Step::Swap(_, t) => got += t,
                }
            }
            assert_eq!((got.as_str(), at), (new, refs.len()));
        }
    }
}
