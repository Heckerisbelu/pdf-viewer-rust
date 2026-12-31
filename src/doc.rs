//! The open document as the window sees it: session, view position, textures and
//! caches, plus the `Edit` commands that change it.

use crate::logic::{Layout, ZOOM_100, ZoomMode};
use crate::session::Session;
use crate::tools::Tool;
use anyhow::Result;
use eframe::egui::{TextureHandle, Vec2};
use pdf_core::{AnnotInfo, AnnotKind, Editor, FieldValue, FormWidget, Link, NewAnnot, ObjId, PageGeom, Pt, Rect, Rgb, TextLine};
use pdf_render::{Area, OutlineItem, PageText, Request, SearchHit, Selection, Worker};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::live::{Band, Live};

/// One undoable change. Kept as data so it can wait for a confirmation.
pub enum Edit {
    Add(Vec<(usize, NewAnnot)>),
    Move { page: usize, id: ObjId, dx: f32, dy: f32 },
    Resize { page: usize, id: ObjId, rect: Rect },
    SetText { page: usize, id: ObjId, text: String },
    SetColor { page: usize, id: ObjId, color: Rgb },
    DeleteAnnot { page: usize, id: ObjId },
    /// Changes a line of the page's own text, given its number and what it says now.
    ReplaceLine { page: usize, line: usize, old: String, new: String },
    SetField { id: ObjId, value: FieldValue },
    Rotate { pages: Vec<usize>, turns: i32 },
    DeletePages(Vec<usize>),
    /// New order as old page indices.
    Reorder(Vec<usize>),
    InsertBlank { at: usize, size: (f32, f32) },
    Insert { at: usize, docs: Vec<Editor> },
}

/// What a change means for cached images and text.
pub enum Impact {
    /// Only these pages look different; numbering is unchanged.
    Pages(Vec<usize>),
    /// The page's own text changed too; numbering is unchanged.
    Content(usize),
    /// Any page may look different; numbering is unchanged.
    Appearance,
    /// For each new page, the old page it shows unchanged, if any.
    Structure(Vec<Option<usize>>),
    /// Undo or redo: anything may have changed.
    Unknown,
}

impl Edit {
    /// Applies the edit; returns the id of a newly added annotation.
    pub fn apply(&self, e: &mut Editor) -> Result<Option<ObjId>> {
        let mut new_id = None;
        match self {
            Edit::Add(list) => {
                for (page, a) in list {
                    new_id = Some(e.add_annotation(*page, a)?);
                }
            }
            Edit::Move { page, id, dx, dy } => e.move_annotation(*page, *id, *dx, *dy)?,
            Edit::Resize { page, id, rect } => e.resize_annotation(*page, *id, *rect)?,
            Edit::SetText { page, id, text } => e.set_annotation_text(*page, *id, text)?,
            Edit::SetColor { page, id, color } => e.set_annotation_color(*page, *id, *color)?,
            Edit::DeleteAnnot { page, id } => e.delete_annotation(*page, *id)?,
            Edit::ReplaceLine { page, line, old, new } => e.replace_line(*page, *line, old, new)?,
            Edit::SetField { id, value } => e.set_field(*id, value)?,
            Edit::Rotate { pages, turns } => e.rotate_pages(pages, *turns)?,
            Edit::DeletePages(pages) => e.delete_pages(pages)?,
            Edit::Reorder(order) => e.reorder_pages(order)?,
            Edit::InsertBlank { at, size } => e.insert_blank_page(*at, size.0, size.1)?,
            Edit::Insert { at, docs } => {
                let mut at = *at;
                for d in docs {
                    at += e.insert_document(at, d)?;
                }
            }
        }
        Ok(new_id)
    }

    /// `before` and `after` are the page counts around the edit.
    pub fn impact(&self, before: usize, after: usize) -> Impact {
        match self {
            Edit::Add(list) => Impact::Pages(list.iter().map(|a| a.0).collect()),
            Edit::Move { page, .. }
            | Edit::Resize { page, .. }
            | Edit::SetText { page, .. }
            | Edit::SetColor { page, .. }
            | Edit::DeleteAnnot { page, .. } => Impact::Pages(vec![*page]),
            Edit::ReplaceLine { page, .. } => Impact::Content(*page),
            Edit::SetField { .. } => Impact::Appearance,
            Edit::Rotate { pages, .. } => {
                Impact::Structure((0..before).map(|p| (!pages.contains(&p)).then_some(p)).collect())
            }
            Edit::DeletePages(pages) => {
                Impact::Structure((0..before).filter(|p| !pages.contains(p)).map(Some).collect())
            }
            Edit::Reorder(order) => Impact::Structure(order.iter().copied().map(Some).collect()),
            Edit::InsertBlank { at, .. } | Edit::Insert { at, .. } => {
                let added = after.saturating_sub(before);
                Impact::Structure(
                    (0..after)
                        .map(|p| match p {
                            p if p < *at => Some(p),
                            p if p < at + added => None,
                            p => Some(p - added),
                        })
                        .collect(),
                )
            }
        }
    }
}

pub struct Tex {
    pub handle: TextureHandle,
    pub px: [usize; 2],
    pub scale: f32,
    pub rev: u64,
}

/// Sharp picture of part of a page, for when the whole would be too large.
pub struct Detail {
    pub handle: TextureHandle,
    pub scale: f32,
    pub area: Area,
    pub rev: u64,
}

pub struct View {
    pub zoom: f32,
    pub mode: ZoomMode,
    pub offset: Vec2,
    pub viewport: Vec2,
    pub layout: Layout,
    /// Zoom the layout was made for.
    pub layout_zoom: f32,
    /// Pointer (relative to the viewport) to keep in place while zooming.
    pub anchor: Option<Vec2>,
    /// Scroll here on the next frame.
    pub jump: Option<Vec2>,
    /// Show the top of this page on the next frame, once its layout is known.
    pub go: Option<usize>,
    pub visible: Range<usize>,
    pub zoom_changed_at: f64,
}

impl View {
    pub fn set_zoom(&mut self, zoom: f32, anchor: Option<Vec2>) {
        self.zoom = zoom.clamp(crate::logic::MIN_ZOOM, crate::logic::MAX_ZOOM);
        self.mode = ZoomMode::Custom;
        self.anchor = anchor;
    }
    pub fn clamp(&self, o: Vec2) -> Vec2 {
        let max = (self.layout.size - self.viewport).max(Vec2::ZERO);
        o.max(Vec2::ZERO).min(max)
    }
}

#[derive(Default)]
pub struct Search {
    pub query: String,
    /// Query the hits belong to.
    pub done: Option<String>,
    pub hits: Vec<SearchHit>,
    /// The hits that are in the pages themselves, without those in text boxes.
    pub page_hits: Vec<SearchHit>,
    pub current: usize,
    /// Jump to the first hit when results arrive.
    pub jump: bool,
}

pub enum Drag {
    None,
    Pan,
    Text { from: (usize, Pt), to: (usize, Pt), tool: Option<Tool> },
    Shape { page: usize, from: Pt, to: Pt, tool: Tool },
    Ink { page: usize, points: Vec<Pt> },
    Move { page: usize, id: ObjId, rect: Rect, from: Pt, to: Pt },
    Resize { page: usize, id: ObjId, rect: Rect, handle: (i8, i8), from: Pt, now: Rect },
}

/// Text box being typed, new (`id` is None) or existing, or a line of the page itself.
pub struct BoxEdit {
    pub page: usize,
    pub id: Option<ObjId>,
    /// Number of the page's line that is being changed.
    pub line: Option<usize>,
    pub rect: Rect,
    pub text: String,
    pub original: String,
    pub size: f32,
    pub color: Rgb,
    pub focused: bool,
    /// For lines of the page, once they are on screen.
    pub live: Option<Live>,
}

pub struct FieldEdit {
    pub page: usize,
    pub id: ObjId,
    pub text: String,
    pub original: String,
    pub focused: bool,
    /// Check boxes, radio buttons and lists only show a focus ring.
    pub is_text: bool,
}

pub struct Doc {
    pub session: Session,
    pub geoms: Vec<PageGeom>,
    pub sizes: Vec<(f32, f32)>,
    pub signed: bool,
    pub signed_ok: bool,
    pub view: View,
    pub tex: HashMap<usize, Tex>,
    pub thumbs: HashMap<usize, Tex>,
    pub details: HashMap<usize, Detail>,
    /// Pages that cannot be drawn.
    pub broken: HashSet<usize>,
    pub texts: HashMap<usize, Arc<PageText>>,
    pub pending_page: HashMap<usize, f32>,
    pub pending_detail: HashMap<usize, (f32, Area)>,
    pub pending_thumb: HashSet<usize>,
    pub pending_text: HashSet<usize>,
    annots: HashMap<usize, Rc<Vec<AnnotInfo>>>,
    widgets: HashMap<usize, Rc<Vec<FormWidget>>>,
    links: HashMap<usize, Rc<Vec<Link>>>,
    lines: HashMap<usize, Rc<Vec<TextLine>>>,
    /// Measured heights in the Comments panel, valid for `card_width`.
    pub card_heights: HashMap<ObjId, f32>,
    pub card_width: f32,
    pub outline: Option<Vec<OutlineItem>>,
    pub search: Search,
    pub text_sel: Vec<(usize, Selection)>,
    pub selected: Option<(usize, ObjId)>,
    pub drag: Drag,
    /// Just-added annotations, painted until their page image includes them.
    pub ghosts: Vec<(usize, NewAnnot)>,
    pub field_ghosts: HashMap<ObjId, (usize, String)>,
    pub box_edit: Option<BoxEdit>,
    /// The line changed last, painted until the page image includes the change.
    pub line_ghost: Option<(usize, Band)>,
    pub field: Option<FieldEdit>,
    pub page_sel: BTreeSet<usize>,
    pub page_anchor: usize,
    pub page_drag: bool,
    pub range_text: String,
}

impl Doc {
    pub fn new(session: Session, worker: &Worker) -> Self {
        let mut d = Self {
            signed: session.editor.is_signed(),
            session,
            geoms: vec![],
            sizes: vec![],
            signed_ok: false,
            view: View {
                zoom: ZOOM_100,
                mode: ZoomMode::FitWidth,
                offset: Vec2::ZERO,
                viewport: Vec2::ZERO,
                layout: Layout::default(),
                layout_zoom: ZOOM_100,
                anchor: None,
                jump: Some(Vec2::ZERO),
                go: None,
                visible: 0..0,
                zoom_changed_at: -1.0,
            },
            tex: HashMap::new(),
            thumbs: HashMap::new(),
            details: HashMap::new(),
            broken: HashSet::new(),
            texts: HashMap::new(),
            pending_page: HashMap::new(),
            pending_detail: HashMap::new(),
            pending_thumb: HashSet::new(),
            pending_text: HashSet::new(),
            annots: HashMap::new(),
            widgets: HashMap::new(),
            links: HashMap::new(),
            lines: HashMap::new(),
            card_heights: HashMap::new(),
            card_width: 0.0,
            outline: None,
            search: Search::default(),
            text_sel: vec![],
            selected: None,
            drag: Drag::None,
            ghosts: vec![],
            field_ghosts: HashMap::new(),
            box_edit: None,
            line_ghost: None,
            field: None,
            page_sel: BTreeSet::new(),
            page_anchor: 0,
            page_drag: false,
            range_text: String::new(),
        };
        d.read_geometry();
        worker.set_document(d.session.rev, d.session.bytes.clone());
        worker.request(Request::Outline);
        d
    }

    pub fn page_count(&self) -> usize {
        self.sizes.len()
    }

    fn read_geometry(&mut self) {
        let letter = PageGeom { left: 0.0, bottom: 0.0, right: 612.0, top: 792.0, rotate: 0 };
        self.geoms =
            (0..self.session.editor.page_count()).map(|p| self.session.editor.page_geom(p).unwrap_or(letter)).collect();
        self.sizes = self.geoms.iter().map(|g| g.view_size()).collect();
    }

    pub fn annots(&mut self, page: usize) -> Rc<Vec<AnnotInfo>> {
        let editor = &self.session.editor;
        self.annots.entry(page).or_insert_with(|| Rc::new(editor.annotations(page).unwrap_or_default())).clone()
    }

    pub fn widgets(&mut self, page: usize) -> Rc<Vec<FormWidget>> {
        let editor = &self.session.editor;
        self.widgets.entry(page).or_insert_with(|| Rc::new(editor.form_widgets(page).unwrap_or_default())).clone()
    }

    pub fn links(&mut self, page: usize) -> Rc<Vec<Link>> {
        let editor = &self.session.editor;
        self.links.entry(page).or_insert_with(|| Rc::new(editor.links(page).unwrap_or_default())).clone()
    }

    /// The page's own text, line by line.
    pub fn lines(&mut self, page: usize) -> Rc<Vec<TextLine>> {
        let editor = &self.session.editor;
        self.lines.entry(page).or_insert_with(|| Rc::new(editor.text_lines(page).unwrap_or_default())).clone()
    }

    /// The line of the page's own text at a point.
    pub fn line_at(&mut self, page: usize, p: Pt) -> Option<(usize, TextLine)> {
        let lines = self.lines(page);
        let near = lines.iter().enumerate().filter(|(_, l)| l.rect.expand(1.5).contains(p));
        // Where lines overlap, the one whose middle is closest.
        let far = |l: &TextLine| ((l.rect.y0 + l.rect.y1) / 2.0 - p.y).abs();
        near.min_by(|a, b| far(a.1).total_cmp(&far(b.1))).map(|(i, l)| (i, l.clone()))
    }

    /// Joins `search.page_hits` with matching text boxes, which PDFium does not count as page text.
    pub fn merge_hits(&mut self, query: &str) {
        let mut hits = self.search.page_hits.clone();
        for page in 0..self.page_count() {
            for a in self.annots(page).iter().filter(|a| a.kind == AnnotKind::Text) {
                if pdf_render::contains(&a.contents, query) {
                    hits.push(SearchHit { page, rects: vec![a.rect] });
                }
            }
        }
        hits.sort_by_key(|h| h.page); // stable, so page text keeps its order
        self.search.hits = hits;
        self.search.current = self.search.current.min(self.search.hits.len().saturating_sub(1));
    }

    pub fn annot(&mut self, page: usize, id: ObjId) -> Option<AnnotInfo> {
        self.annots(page).iter().find(|a| a.id == id).cloned()
    }

    /// Page nearest the top third of the window.
    pub fn current_page(&self) -> usize {
        self.view.layout.page_at(self.view.offset.y + self.view.viewport.y / 3.0)
    }

    pub fn go_to_page(&mut self, page: usize) {
        self.view.go = Some(page);
    }

    /// Scrolls so that `rect` on `page` is comfortably visible, if it is not already.
    pub fn reveal(&mut self, page: usize, rect: Rect) {
        let Some(p) = self.view.layout.pages.get(page) else { return };
        let z = self.view.zoom;
        let (x0, y0) = (p.min.x + rect.x0 * z, p.min.y + rect.y0 * z);
        let (x1, y1) = (p.min.x + rect.x1 * z, p.min.y + rect.y1 * z);
        let (o, v) = (self.view.jump.unwrap_or(self.view.offset), self.view.viewport);
        let mut t = o;
        if y0 < o.y + 20.0 || y1 > o.y + v.y - 20.0 {
            t.y = y0 - v.y / 3.0;
        }
        if x0 < o.x || x1 > o.x + v.x {
            t.x = (x0 + x1 - v.x) / 2.0;
        }
        self.view.jump = Some(self.view.clamp(t));
    }

    /// Brings caches in line after `session` changed, keeping old images on screen
    /// until the new ones arrive.
    pub fn after_change(&mut self, impact: Impact, worker: &Worker) {
        let rev = self.session.rev;
        self.line_ghost = None;
        self.pending_page.clear();
        self.pending_text.clear();
        self.pending_thumb.clear();
        self.pending_detail.clear();
        self.widgets.clear();
        worker.set_document(rev, self.session.bytes.clone());
        let impact = match impact {
            Impact::Content(page) => {
                self.texts.remove(&page);
                self.lines.remove(&page);
                self.text_sel.clear();
                self.search.done = None;
                Impact::Pages(vec![page])
            }
            other => other,
        };
        match impact {
            Impact::Content(_) => {}
            Impact::Pages(pages) => {
                for t in [&mut self.tex, &mut self.thumbs] {
                    for (p, t) in t.iter_mut() {
                        if !pages.contains(p) {
                            t.rev = rev;
                        }
                    }
                }
                for (_, d) in self.details.iter_mut().filter(|(p, _)| !pages.contains(p)) {
                    d.rev = rev;
                }
                for p in &pages {
                    self.annots.remove(p);
                }
            }
            Impact::Appearance => self.annots.clear(),
            Impact::Structure(map) => {
                for t in [&mut self.tex, &mut self.thumbs] {
                    let mut old = std::mem::take(t);
                    for (new, from) in map.iter().enumerate() {
                        if let Some(mut x) = from.and_then(|f| old.remove(&f)) {
                            x.rev = rev;
                            t.insert(new, x);
                        }
                    }
                }
                let mut old = std::mem::take(&mut self.texts);
                for (new, from) in map.iter().enumerate() {
                    if let Some(x) = from.and_then(|f| old.remove(&f)) {
                        self.texts.insert(new, x);
                    }
                }
                let old = std::mem::take(&mut self.broken);
                self.broken = (0..map.len()).filter(|n| map[*n].is_some_and(|f| old.contains(&f))).collect();
                let sel = std::mem::take(&mut self.page_sel);
                self.page_sel = (0..map.len())
                    .filter(|n| map[*n].map_or(sel.contains(n), |f| sel.contains(&f)))
                    .collect();
                self.renumbered(worker);
            }
            Impact::Unknown => {
                let old = self.sizes.clone();
                self.renumbered(worker);
                if self.sizes != old {
                    self.tex.clear();
                    self.thumbs.clear();
                    self.page_sel.retain(|p| *p < self.sizes.len());
                }
                self.texts.clear();
                self.broken.clear();
            }
        }
        // Switching documents dropped whatever the worker had not finished.
        if self.outline.is_none() {
            worker.request(Request::Outline);
        }
        let query = self.search.query.trim().to_owned();
        if self.search.done.as_ref() == Some(&query) {
            self.merge_hits(&query);
        } else if !query.is_empty() {
            worker.request(Request::Search { query });
        }
        if let Some((page, id)) = self.selected
            && (page >= self.page_count() || self.annot(page, id).is_none())
        {
            self.selected = None;
        }
    }

    fn renumbered(&mut self, worker: &Worker) {
        self.read_geometry();
        self.annots.clear();
        self.links.clear();
        self.lines.clear();
        self.details.clear();
        self.text_sel.clear();
        self.selected = None;
        self.ghosts.clear();
        self.field_ghosts.clear();
        self.field = None;
        self.drag = Drag::None;
        self.page_anchor = self.page_anchor.min(self.page_count().saturating_sub(1));
        worker.request(Request::Outline);
        self.search.done = None;
        self.search.hits.clear();
        self.search.page_hits.clear();
    }

    pub fn selected_text(&self) -> String {
        self.text_sel.iter().map(|s| s.1.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    /// Next or previous fillable field after (page, id), wrapping around.
    pub fn neighbour_field(&mut self, page: usize, id: ObjId, back: bool) -> Option<(usize, FormWidget)> {
        let n = self.page_count();
        let usable = |w: &FormWidget| !w.read_only && w.kind != pdf_core::FieldKind::Unsupported;
        for step in 0..=n {
            let p = if back { (page + n - step % n) % n } else { (page + step) % n };
            let list = self.widgets(p);
            let at = if step == 0 { list.iter().position(|w| w.id == id) } else { None };
            let found = match (back, at) {
                (false, Some(i)) => list[i + 1..].iter().find(|w| usable(w)),
                (true, Some(i)) => list[..i].iter().rev().find(|w| usable(w)),
                (false, None) => list.iter().find(|w| usable(w)),
                (true, None) => list.iter().rev().find(|w| usable(w)),
            };
            if let Some(w) = found {
                return Some((p, w.clone()));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(i: Impact) -> Vec<Option<usize>> {
        match i {
            Impact::Structure(m) => m,
            _ => panic!("expected a structural change"),
        }
    }

    #[test]
    fn structural_edits_say_where_pages_came_from() {
        assert_eq!(map(Edit::DeletePages(vec![1]).impact(3, 2)), [Some(0), Some(2)]);
        assert_eq!(map(Edit::Rotate { pages: vec![0], turns: 1 }.impact(2, 2)), [None, Some(1)]);
        assert_eq!(
            map(Edit::InsertBlank { at: 1, size: (1.0, 1.0) }.impact(2, 3)),
            [Some(0), None, Some(1)]
        );
        assert_eq!(map(Edit::Reorder(vec![2, 0, 1]).impact(3, 3)), [Some(2), Some(0), Some(1)]);
    }
}
