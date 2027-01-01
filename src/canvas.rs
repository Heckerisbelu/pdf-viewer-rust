//! The document view: continuous pages, tools, annotation handles and form fields.

use crate::app::{Action, App, CommentEdit, CommentTarget, Stamp, want_text};
use crate::doc::{BoxEdit, Doc, Drag, Edit, FieldEdit};
use crate::live::{Band, Live};
use crate::logic::{Layout, PageMap, ZoomMode, anchored_offset, fit_zoom, resize_rect};
use crate::theme::{accent, canvas_bg};
use crate::tools::{Style, Tool};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Modifiers, Painter, PointerButton, Pos2,
    Rect as ERect, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2, pos2, vec2,
};
use pdf_core::{
    AnnotInfo, AnnotKind, FieldKind, FieldValue, FormWidget, LinkTarget, MarkupKind, NewAnnot, Pt, Rect, Rgb, TextLine,
};
use pdf_render::{Area, Request, Selection, Worker};

/// Largest page image: keeps memory bounded at high zoom.
const MAX_PIXELS: f32 = 24.0e6;
/// Device pixels drawn around the visible part at high zoom, so short scrolls stay sharp.
const DETAIL_MARGIN: f32 = 256.0;
const STAMP_WIDTH: f32 = 180.0;
const HANDLES: [(i8, i8); 8] = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];

pub fn show(app: &mut App, ui: &mut Ui) {
    let Some(mut doc) = app.doc.take() else { return };
    let bg = canvas_bg(ui.visuals().dark_mode);
    egui::CentralPanel::default().frame(egui::Frame::new().fill(bg)).show(ui, |ui| {
        scroll_view(app, &mut doc, ui);
    });
    app.doc = Some(doc);
}

fn scroll_view(app: &mut App, d: &mut Doc, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let area = ui.available_rect_before_wrap();
    let now = ctx.input(|i| i.time);
    let ppp = ctx.pixels_per_point();
    let hovering = ui.rect_contains_pointer(area);

    // Zoom: wheel or pinch over the page, then fit modes.
    let factor = ctx.input(|i| i.zoom_delta());
    if hovering && factor != 1.0 {
        let anchor = ctx.input(|i| i.pointer.hover_pos()).map(|p| p - area.min);
        d.view.set_zoom(d.view.zoom * factor, anchor);
    }
    if d.view.mode != ZoomMode::Custom {
        let widest = d.sizes.iter().fold((1.0f32, 1.0f32), |m, s| (m.0.max(s.0), m.1.max(s.1)));
        if let Some(z) = fit_zoom(d.view.mode, widest, area.size()) {
            d.view.zoom = z;
        }
    }
    let first = d.view.layout.pages.is_empty();
    let zoomed = d.view.zoom != d.view.layout_zoom;
    let layout = Layout::new(&d.sizes, d.view.zoom, area.size());
    let mut target = d.view.jump.take();
    if zoomed || d.view.viewport != area.size() {
        // Another window size keeps the first line in view, and so does zooming at the top.
        let first_line = d.view.viewport != area.size() || d.view.offset.y <= 0.0;
        let anchor = d.view.anchor.take().unwrap_or(vec2(area.width() / 2.0, if first_line { 0.0 } else { area.height() / 3.0 }));
        if !first {
            target = Some(anchored_offset(&d.view.layout, &layout, d.view.offset, anchor));
        }
        d.view.zoom_changed_at = if first { -1.0 } else { now };
    }
    d.view.layout = layout;
    d.view.layout_zoom = d.view.zoom;
    d.view.viewport = area.size();
    if let Some(r) = d.view.go.take().and_then(|p| d.view.layout.pages.get(p)) {
        let x = target.unwrap_or(d.view.offset).x;
        target = Some(vec2(x, r.min.y - crate::logic::PAGE_GAP / 2.0));
    }

    let mut scroll = ScrollArea::both()
        .id_salt("document")
        .auto_shrink(false)
        .scroll_source(egui::scroll_area::ScrollSource { drag: egui::scroll_area::DragScroll::OnTouch, ..Default::default() });
    if let Some(t) = target {
        // Dragging adds to this, so it must be where the page is now, not where it was.
        d.view.offset = d.view.clamp(t);
        scroll = scroll.scroll_offset(d.view.offset);
    }
    let out = scroll.show_viewport(ui, |ui, _| {
        let (rect, resp) = ui.allocate_exact_size(d.view.layout.size, Sense::click_and_drag());
        let clip = ui.clip_rect();
        let top = clip.min.y - rect.min.y;
        d.view.visible = d.view.layout.visible(top, top + clip.height());
        let map = |i: usize, d: &Doc| {
            let r = d.view.layout.pages[i].translate(rect.min.to_vec2());
            // Whole device pixels, so page images are not resampled.
            let min = pos2((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp);
            PageMap { rect: ERect::from_min_size(min, r.size()), zoom: d.view.zoom }
        };
        request_images(app, d, &ctx, now, ppp);
        let maps: Vec<(usize, PageMap)> = d.view.visible.clone().map(|i| (i, map(i, d))).collect();
        request_details(app, d, &ctx, &maps, clip, now, ppp);

        interact(app, d, ui, &resp, &maps);
        for (i, m) in &maps {
            paint_page(app, d, ui, *i, *m);
        }
        live_previews(app, d, ui, &maps);
        for (i, m) in &maps {
            if matches!(app.tool, Tool::Select | Tool::Hand) && !d.session.read_only {
                form_fields(app, d, ui, *i, *m);
            }
        }
        box_editor(app, d, ui, &maps);
        context_menu(app, d, &resp);
    });
    d.view.offset = out.state.clamped_offset();
}

// ---------------------------------------------------------------- images

fn image_scale(size: (f32, f32), wanted: f32, max_side: f32) -> f32 {
    let by_side = max_side / size.0.max(size.1).max(1.0);
    let by_area = (MAX_PIXELS / (size.0 * size.1).max(1.0)).sqrt();
    wanted.min(by_side).min(by_area)
}

fn max_side(ctx: &egui::Context) -> f32 {
    ctx.input(|i| i.max_texture_side).min(8192) as f32
}

/// Whether the zoom has stopped changing.
fn settled(d: &Doc, now: f64) -> bool {
    now - d.view.zoom_changed_at > 0.15
}

/// Pages too large to be drawn whole at this zoom get a sharp picture of the part in view.
fn request_details(
    app: &App,
    d: &mut Doc,
    ctx: &egui::Context,
    maps: &[(usize, PageMap)],
    clip: ERect,
    now: f64,
    ppp: f32,
) {
    let (rev, scale, side) = (d.session.rev, d.view.zoom * ppp, max_side(ctx));
    let same = |s: f32| (s / scale - 1.0).abs() < 1e-5;
    let mut keep = vec![];
    for (page, m) in maps {
        let (w, h) = d.sizes[*page];
        let part = clip.intersect(m.rect);
        if image_scale((w, h), scale, side) >= scale || !part.is_positive() || d.broken.contains(page) {
            continue;
        }
        keep.push(*page);
        let full = vec2((w * scale).round(), (h * scale).round());
        let from = ((part.min - m.rect.min) * ppp).max(Vec2::ZERO);
        let to = ((part.max - m.rect.min) * ppp).min(full);
        let covers = |a: &Area| {
            let (x, y) = (a.x as f32, a.y as f32);
            x <= from.x + 1.0 && y <= from.y + 1.0 && x + a.width as f32 >= to.x - 1.0 && y + a.height as f32 >= to.y - 1.0
        };
        let have = d.details.get(page).is_some_and(|t| t.rev == rev && same(t.scale) && covers(&t.area));
        let coming = d.pending_detail.get(page).is_some_and(|(s, a)| same(*s) && covers(a));
        if have || coming || !settled(d, now) {
            continue;
        }
        let min = (from - Vec2::splat(DETAIL_MARGIN)).max(Vec2::ZERO).floor();
        let size = ((to + Vec2::splat(DETAIL_MARGIN)).min(full) - min).ceil().min(Vec2::splat(side));
        let area = Area { x: min.x as usize, y: min.y as usize, width: size.x as usize, height: size.y as usize };
        d.pending_detail.insert(*page, (scale, area));
        app.worker.request(Request::Detail { page: *page, scale, area });
    }
    d.details.retain(|p, _| keep.contains(p));
    d.pending_detail.retain(|p, _| keep.contains(p));
}

fn request_images(app: &App, d: &mut Doc, ctx: &egui::Context, now: f64, ppp: f32) {
    let vis = d.view.visible.clone();
    let near = vis.start.saturating_sub(1)..(vis.end + 1).min(d.page_count());
    let max_side = max_side(ctx);
    let settled = settled(d, now);
    if !settled {
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }
    let rev = d.session.rev;
    let scale_for = |p: usize, d: &Doc| image_scale(d.sizes[p], d.view.zoom * ppp, max_side);

    // Something queued that is no longer wanted: start the queue again.
    let stale = d
        .pending_page
        .iter()
        .any(|(p, s)| !near.contains(p) || (settled && (s - scale_for(*p, d)).abs() > 1e-4));
    if stale {
        app.worker.cancel_pages();
        d.pending_page.clear();
        d.pending_thumb.clear();
        d.pending_detail.clear();
    }
    // The last request is drawn first: neighbours, then visible pages bottom to top.
    let order = near.clone().filter(|p| !vis.contains(p)).chain(vis.clone().rev()).collect::<Vec<_>>();
    for page in order {
        let scale = scale_for(page, d);
        let ok = d.tex.get(&page).is_some_and(|t| t.rev == rev && (t.scale - scale).abs() < 1e-4);
        // While zooming, a stretched image is good enough; do not flood the queue.
        let have_current = d.tex.get(&page).is_some_and(|t| t.rev == rev);
        if ok || d.broken.contains(&page) || d.pending_page.contains_key(&page) || (!settled && have_current) {
            continue;
        }
        d.pending_page.insert(page, scale);
        app.worker.request(Request::Page { page, scale, thumbnail: false });
    }
    let keep = near.start.saturating_sub(2)..near.end + 2;
    d.tex.retain(|p, _| keep.contains(p));
    for page in vis {
        want_text(d, &app.worker, page);
    }
}

fn paint_page(app: &App, d: &mut Doc, ui: &Ui, i: usize, m: PageMap) {
    let p = ui.painter();
    let ppp = ui.ctx().pixels_per_point();
    let shadow = egui::Shadow { offset: [0, 2], blur: 10, spread: 0, color: Color32::from_black_alpha(60) };
    p.add(shadow.as_shape(m.rect, CornerRadius::ZERO));
    p.rect_filled(m.rect, 0.0, Color32::WHITE);
    let uv = ERect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    if let Some(t) = d.tex.get(&i).or_else(|| d.thumbs.get(&i)) {
        // At the final scale the image is drawn pixel for pixel.
        let natural = vec2(t.px[0] as f32, t.px[1] as f32) / ppp;
        let exact = (natural - m.rect.size()).abs().max_elem() < 1.5 / ppp;
        let r = if exact { ERect::from_min_size(m.rect.min, natural) } else { m.rect };
        p.image(t.handle.id(), r, uv, Color32::WHITE);
        // Never older than the page itself, or it would hide a change.
        if let Some(part) = d.details.get(&i).filter(|part| part.rev >= t.rev) {
            let px = |x: usize, y: usize| vec2(x as f32, y as f32) * (m.zoom / part.scale);
            let a = part.area;
            let r = ERect::from_min_size(m.rect.min + px(a.x, a.y), px(a.width, a.height));
            p.image(part.handle.id(), r, uv, Color32::WHITE);
        }
    } else if d.broken.contains(&i) {
        let size = (m.rect.width() / 24.0).clamp(6.0, 16.0);
        let text = "This page is damaged and cannot be displayed.";
        p.text(m.rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(size), Color32::from_gray(90));
    }
    if let Some((_, band)) = d.line_ghost.as_ref().filter(|g| g.0 == i) {
        paint_band(p, m, band);
    }
    let clipped = p.with_clip_rect(m.rect);

    let first = d.search.hits.partition_point(|h| h.page < i); // they are in page order
    for (n, hit) in d.search.hits.iter().enumerate().skip(first).take_while(|(_, h)| h.page == i) {
        let current = n == d.search.current && app.panel == crate::app::Panel::Search;
        let c = if current { Color32::from_rgba_unmultiplied(255, 120, 0, 120) } else { Color32::from_rgba_unmultiplied(255, 220, 0, 90) };
        for r in &hit.rects {
            clipped.rect_filled(m.rect_to_screen(r.expand(1.0)), 2.0, c);
        }
    }
    for (_, s) in d.text_sel.iter().filter(|s| s.0 == i) {
        for r in &s.rects {
            clipped.rect_filled(m.rect_to_screen(*r), 0.0, Color32::from_rgba_unmultiplied(20, 130, 200, 80));
        }
    }
    for (_, a) in d.ghosts.iter().filter(|g| g.0 == i) {
        paint_annot(&clipped, m, a, None);
    }
    let widgets = d.widgets(i);
    for (id, (page, text)) in &d.field_ghosts {
        if *page == i
            && let Some(w) = widgets.iter().find(|w| w.id == *id)
        {
            let r = m.rect_to_screen(w.rect);
            clipped.rect_filled(r.shrink(1.0), 0.0, Color32::WHITE);
            let password = matches!(w.kind, FieldKind::Text { password: true, .. });
            let shown = if password { "*".repeat(text.chars().count()) } else { text.clone() };
            clipped.with_clip_rect(r).text(
                pos2(r.min.x + 3.0, if r.height() > 40.0 { r.min.y + 3.0 } else { r.center().y }),
                if r.height() > 40.0 { Align2::LEFT_TOP } else { Align2::LEFT_CENTER },
                shown,
                field_font(w, m.zoom),
                Color32::BLACK,
            );
        }
    }
}

// ---------------------------------------------------------------- previews

fn color(c: Rgb, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], (alpha * 255.0) as u8)
}

/// Approximates how `a` will look once it is part of the page.
pub fn paint_annot(p: &Painter, m: PageMap, a: &NewAnnot, tex: Option<egui::TextureId>) {
    let z = m.zoom;
    match a {
        NewAnnot::Markup { kind, rects, color: c, .. } => {
            for r in rects {
                let s = m.rect_to_screen(*r);
                let st = Stroke::new((r.height() * 0.07).max(0.8) * z, color(*c, 1.0));
                match kind {
                    MarkupKind::Highlight => _ = p.rect_filled(s, 0.0, color(*c, 0.4)),
                    MarkupKind::Underline => _ = p.hline(s.x_range(), s.max.y - st.width, st),
                    MarkupKind::StrikeOut => _ = p.hline(s.x_range(), s.center().y, st),
                }
            }
        }
        NewAnnot::Note { at, color: c, .. } => {
            let r = ERect::from_min_size(m.to_screen(*at), Vec2::splat(18.0 * z));
            p.rect(r, 2.0 * z, color(*c, 1.0), Stroke::new(z, Color32::from_black_alpha(140)), StrokeKind::Inside);
        }
        NewAnnot::Text { rect, text, size, color: c } => {
            let r = m.rect_to_screen(*rect);
            let g = p.layout(text.clone(), FontId::proportional(size * z), color(*c, 1.0), r.width());
            p.galley(r.min + Vec2::splat(2.0 * z), g, color(*c, 1.0));
        }
        NewAnnot::Ink { strokes, color: c, width, opacity } => {
            for s in strokes {
                stroke_path(p, s.iter().map(|q| m.to_screen(*q)).collect(), Stroke::new(width * z, color(*c, *opacity)));
            }
        }
        NewAnnot::Rectangle { rect, color: c, fill, width } => {
            let f = fill.map_or(Color32::TRANSPARENT, |f| color(f, 1.0));
            p.rect(m.rect_to_screen(*rect), 0.0, f, Stroke::new(width * z, color(*c, 1.0)), StrokeKind::Inside);
        }
        NewAnnot::Ellipse { rect, color: c, fill, width } => {
            let r = m.rect_to_screen(*rect).shrink(width * z / 2.0);
            if let Some(f) = fill {
                p.add(Shape::ellipse_filled(r.center(), r.size() / 2.0, color(*f, 1.0)));
            }
            p.add(Shape::ellipse_stroke(r.center(), r.size() / 2.0, Stroke::new(width * z, color(*c, 1.0))));
        }
        NewAnnot::Line { from, to, color: c, width, arrow } => {
            let (a, b) = (m.to_screen(*from), m.to_screen(*to));
            let st = Stroke::new(width * z, color(*c, 1.0));
            p.line_segment([a, b], st);
            if *arrow && (b - a).length() > 0.1 {
                let len = (width * 4.5).max(8.0) * z;
                let back = (a - b).normalized() * len;
                for angle in [0.45f32, -0.45] {
                    p.line_segment([b, b + egui::emath::Rot2::from_angle(angle) * back], st);
                }
            }
        }
        NewAnnot::Image { rect, .. } => {
            let r = m.rect_to_screen(*rect);
            if let Some(t) = tex {
                p.image(t, r, ERect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(210));
            }
        }
        NewAnnot::Signature { rect, strokes, color: c, width } => {
            let r = m.rect_to_screen(*rect);
            for s in strokes {
                let pts = s.iter().map(|q| r.min + vec2(q.x * r.width(), q.y * r.height())).collect();
                stroke_path(p, pts, Stroke::new(width * z, color(*c, 1.0)));
            }
        }
    }
}

pub fn stroke_path(p: &Painter, pts: Vec<Pos2>, st: Stroke) {
    if let [only] = pts[..] {
        p.circle_filled(only, st.width / 2.0, st.color);
    } else if let (Some(a), Some(b)) = (pts.first().copied(), pts.last().copied()) {
        p.circle_filled(a, st.width / 2.0, st.color);
        p.circle_filled(b, st.width / 2.0, st.color);
        p.add(Shape::line(pts, st));
    }
}

/// The annotation a shape drag would create, or None while it is too small.
fn shape_annot(tool: Tool, from: Pt, to: Pt, s: &Style, shift: bool) -> Option<NewAnnot> {
    let (mut dx, mut dy) = (to.x - from.x, to.y - from.y);
    if dx.hypot(dy) < 3.0 {
        return None;
    }
    let line = matches!(tool, Tool::Line | Tool::Arrow);
    if shift && line {
        let step = std::f32::consts::FRAC_PI_4;
        let a = (dy.atan2(dx) / step).round() * step;
        let len = dx.hypot(dy);
        (dx, dy) = (len * a.cos(), len * a.sin());
    } else if shift {
        let side = dx.abs().max(dy.abs());
        (dx, dy) = (side.copysign(dx), side.copysign(dy));
    }
    let to = Pt::new(from.x + dx, from.y + dy);
    let rect = Rect::from_points(from, to);
    Some(match tool {
        Tool::Rectangle => NewAnnot::Rectangle { rect, color: s.color, fill: s.fill, width: s.width },
        Tool::Ellipse => NewAnnot::Ellipse { rect, color: s.color, fill: s.fill, width: s.width },
        Tool::Line | Tool::Arrow => {
            NewAnnot::Line { from, to, color: s.color, width: s.width, arrow: tool == Tool::Arrow }
        }
        _ => return None,
    })
}

fn stamp_rect(stamp: &Stamp, at: Pt, page: (f32, f32)) -> Rect {
    let mut w = STAMP_WIDTH.min(page.0 * 0.8);
    let mut h = w / stamp.aspect();
    if h > page.1 * 0.6 {
        h = page.1 * 0.6;
        w = h * stamp.aspect();
    }
    Rect { x0: at.x - w / 2.0, y0: at.y - h / 2.0, x1: at.x + w / 2.0, y1: at.y + h / 2.0 }
}

fn current_stamp(app: &App) -> Option<&Stamp> {
    match app.tool {
        Tool::Image => app.image.as_ref(),
        Tool::Sign => app.signature.as_ref(),
        _ => None,
    }
}

fn live_previews(app: &App, d: &mut Doc, ui: &Ui, maps: &[(usize, PageMap)]) {
    let acc = accent(ui.visuals().dark_mode);
    let shift = ui.input(|i| i.modifiers.shift);
    let on = |page: usize| maps.iter().find(|m| m.0 == page).map(|m| m.1);
    match &d.drag {
        Drag::Shape { page, from, to, tool } => {
            if let Some(m) = on(*page) {
                if *tool == Tool::Text {
                    let r = m.rect_to_screen(Rect::from_points(*from, *to));
                    ui.painter().rect_stroke(r, 0.0, Stroke::new(1.0, acc), StrokeKind::Middle);
                } else if let Some(a) = shape_annot(*tool, *from, *to, &app.styles.get(*tool), shift) {
                    paint_annot(ui.painter(), m, &a, None);
                }
            }
        }
        Drag::Ink { page, points } => {
            if let Some(m) = on(*page) {
                let s = app.styles.get(Tool::Draw);
                let a = NewAnnot::Ink { strokes: vec![points.clone()], color: s.color, width: s.width, opacity: 1.0 };
                paint_annot(ui.painter(), m, &a, None);
            }
        }
        _ => {}
    }

    // Selected annotation: outline, handles, and the moved or resized picture of it.
    if let Some((page, id)) = d.selected
        && let (Some(m), Some(a)) = (on(page), d.annot(page, id))
    {
        let shown = match &d.drag {
            Drag::Move { rect, from, to, .. } => rect.translate(to.x - from.x, to.y - from.y),
            Drag::Resize { now, .. } => *now,
            _ => a.rect,
        };
        let r = m.rect_to_screen(shown);
        if shown != a.rect
            && let Some(t) = d.tex.get(&page)
        {
            let full = m.rect.size();
            let src = m.rect_to_screen(a.rect);
            let uv = |p: Pos2| pos2((p.x - m.rect.min.x) / full.x, (p.y - m.rect.min.y) / full.y);
            let uv = ERect::from_min_max(uv(src.min), uv(src.max));
            ui.painter().image(t.handle.id(), r, uv, Color32::from_white_alpha(200));
        }
        ui.painter().rect_stroke(r.expand(2.0), 1.0, Stroke::new(1.5, acc), StrokeKind::Outside);
        if a.resizable && a.kind != AnnotKind::Other {
            for h in HANDLES {
                let c = handle_pos(r, h);
                ui.painter().rect(
                    ERect::from_center_size(c, Vec2::splat(8.0)),
                    2.0,
                    Color32::WHITE,
                    Stroke::new(1.5, acc),
                    StrokeKind::Middle,
                );
            }
        }
    }

    // Lines that can be changed, the one under the pointer more clearly.
    if app.tool == Tool::EditText && d.box_edit.is_none() {
        let pointer = ui.input(|i| i.pointer.hover_pos()).filter(|p| ui.clip_rect().contains(*p));
        let under = pointer.and_then(|pos| page_under(maps, pos).map(|(page, m)| (page, m.to_page(pos))));
        let hovered = under.and_then(|(page, p)| Some((page, d.line_at(page, p)?.0)));
        for (page, m) in maps {
            for (i, l) in d.lines(*page).iter().enumerate().filter(|(_, l)| l.problem.is_none()) {
                let r = m.rect_to_screen(l.rect).expand(1.0);
                if hovered == Some((*page, i)) {
                    ui.painter().rect(r, 2.0, acc.gamma_multiply(0.12), Stroke::new(1.5, acc), StrokeKind::Outside);
                } else if ui.is_rect_visible(r) {
                    ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, acc.gamma_multiply(0.3)), StrokeKind::Outside);
                }
            }
        }
    }

    // Picture or signature following the pointer.
    if let Some(s) = current_stamp(app)
        && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
        && ui.clip_rect().contains(pos)
        && ui.ctx().layer_id_at(pos).is_none_or(|l| l == ui.layer_id())
        && let Some((page, m)) = maps.iter().find(|m| m.1.rect.contains(pos))
    {
        let a = s.annot(stamp_rect(s, m.to_page(pos), d.sizes[*page]));
        let tex = match s {
            Stamp::Image { tex, .. } => Some(tex.id()),
            Stamp::Signature { .. } => None,
        };
        paint_annot(ui.painter(), *m, &a, tex);
    }
}

fn handle_pos(r: ERect, h: (i8, i8)) -> Pos2 {
    let r = r.expand(2.0);
    let pick = |s: i8, a: f32, b: f32| match s {
        -1 => a,
        1 => b,
        _ => (a + b) / 2.0,
    };
    pos2(pick(h.0, r.min.x, r.max.x), pick(h.1, r.min.y, r.max.y))
}

// ---------------------------------------------------------------- pointer

/// Smallest annotation under the point, so small ones inside big ones stay reachable.
fn annot_at(d: &mut Doc, page: usize, p: Pt, zoom: f32) -> Option<AnnotInfo> {
    let slack = 3.0 / zoom;
    let list = d.annots(page);
    let area = |a: &AnnotInfo| a.rect.width() * a.rect.height();
    list.iter()
        .rev()
        .filter(|a| a.rect.expand(slack).contains(p))
        .min_by(|a, b| area(a).total_cmp(&area(b)))
        .cloned()
}

fn page_under(maps: &[(usize, PageMap)], p: Pos2) -> Option<(usize, PageMap)> {
    maps.iter().find(|m| m.1.rect.contains(p)).copied()
}

/// The page under the pointer, or the nearest visible one.
fn nearest_page(maps: &[(usize, PageMap)], p: Pos2) -> Option<(usize, PageMap)> {
    maps.iter().min_by(|a, b| a.1.rect.distance_sq_to_pos(p).total_cmp(&b.1.rect.distance_sq_to_pos(p))).copied()
}

/// Selected text between two places, which may be on different pages.
fn select_text(d: &mut Doc, worker: &Worker, a: (usize, Pt), b: (usize, Pt)) -> Vec<(usize, Selection)> {
    let (a, b) = if a.0 <= b.0 { (a, b) } else { (b, a) };
    let mut out = vec![];
    for page in a.0..=b.0 {
        want_text(d, worker, page);
        let Some(t) = d.texts.get(&page) else { continue };
        if t.chars.is_empty() {
            continue;
        }
        let (w, h) = d.sizes[page];
        let from = if page == a.0 { a.1 } else { Pt::new(0.0, 0.0) };
        let to = if page == b.0 { b.1 } else { Pt::new(w, h) };
        let s = t.select(from, to);
        if !s.rects.is_empty() {
            out.push((page, s));
        }
    }
    out
}

fn open_annot_text(app: &mut App, d: &mut Doc, page: usize, a: &AnnotInfo) {
    if a.kind == AnnotKind::Text {
        d.box_edit = Some(BoxEdit {
            page,
            id: Some(a.id),
            line: None,
            rect: a.rect,
            text: a.contents.clone(),
            original: a.contents.clone(),
            size: a.font_size.unwrap_or(12.0),
            color: a.color.unwrap_or([0, 0, 0]),
            focused: false,
            live: None,
        });
    } else {
        app.comment = Some(CommentEdit {
            page,
            target: CommentTarget::Existing(a.id),
            text: a.contents.clone(),
            original: a.contents.clone(),
            focused: false,
        });
    }
}

/// Where a click at `p` leads, unless a comment or shape lies on top.
fn link_at(d: &mut Doc, page: usize, p: Pt) -> Option<LinkTarget> {
    d.links(page).iter().rev().find(|l| l.rect.contains(p)).map(|l| l.target.clone())
}

fn follow(app: &mut App, target: LinkTarget) {
    match target {
        LinkTarget::Page(p) => app.actions.push(Action::GoTo(p)),
        // The address comes from the document, so the user sees it before anything opens.
        LinkTarget::Web(url) => app.dialog = Some(crate::app::Dialog::OpenLink(url)),
    }
}

fn new_box(app: &App, page: usize, size: (f32, f32), rect: Rect) -> BoxEdit {
    let s = app.styles.get(Tool::Text);
    let min_h = s.size * 1.5;
    let x0 = rect.x0.clamp(0.0, (size.0 - 40.0).max(0.0));
    let y0 = rect.y0.clamp(0.0, (size.1 - min_h).max(0.0));
    let w = if rect.width() < 20.0 { 220.0 } else { rect.width() };
    BoxEdit {
        page,
        id: None,
        line: None,
        rect: Rect { x0, y0, x1: (x0 + w).min(size.0).max(x0 + 40.0), y1: y0 + rect.height().max(min_h) },
        text: String::new(),
        original: String::new(),
        size: s.size,
        color: s.color,
        focused: false,
        live: None,
    }
}

/// For changing a line of the page's own text.
pub fn line_box(page: usize, line: usize, l: &TextLine) -> BoxEdit {
    BoxEdit {
        page,
        id: None,
        line: Some(line),
        rect: l.rect,
        text: l.text.clone(),
        original: l.text.clone(),
        size: l.size,
        color: l.color,
        focused: false,
        live: None,
    }
}

/// `App::may_edit` for code that holds the document outside `app`.
fn may_edit(app: &mut App, d: &Doc) -> bool {
    if d.session.read_only {
        return false;
    }
    if d.signed && !d.signed_ok {
        app.dialog = Some(crate::app::Dialog::Signed(None));
        return false;
    }
    true
}

fn interact(app: &mut App, d: &mut Doc, ui: &Ui, resp: &egui::Response, maps: &[(usize, PageMap)]) {
    let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
    let (origin, shift, ptr_delta) =
        ui.input(|i| (i.pointer.press_origin(), i.modifiers.shift, i.pointer.delta()));

    // A press on the page finishes whatever is being typed there.
    if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.any_pressed()) {
        ui.memory_mut(|m| m.stop_text_input());
        if d.box_edit.is_some() {
            app.actions.push(Action::CommitBox);
            d.drag = Drag::Pan; // swallow this press
            return;
        }
        if d.field.is_some() {
            app.actions.push(Action::CommitField { next: None });
        }
    }

    // Panning works with the middle button in every tool.
    if resp.dragged_by(PointerButton::Middle) {
        d.view.jump = Some(d.view.clamp(d.view.offset - ptr_delta));
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        return;
    }

    if resp.drag_started_by(PointerButton::Primary)
        && let Some(o) = origin
        && !matches!(d.drag, Drag::Pan)
    {
        d.drag = start_drag(app, d, maps, o);
    }
    if resp.dragged_by(PointerButton::Primary)
        && let Some(pos) = pointer
    {
        continue_drag(app, d, ui, maps, pos, shift, ptr_delta);
    }
    if resp.drag_stopped_by(PointerButton::Primary) {
        finish_drag(app, d, shift);
    }

    if resp.clicked() || resp.double_clicked() {
        if let Some(pos) = pointer {
            click(app, ui.ctx(), d, maps, pos, resp.double_clicked());
        }
    } else if resp.secondary_clicked()
        && let Some(pos) = pointer
    {
        // The menu is about what is under the pointer, never about something out of view.
        d.selected = page_under(maps, pos)
            .and_then(|(page, m)| Some((page, annot_at(d, page, m.to_page(pos), m.zoom)?.id)));
    }
    if !ui.input(|i| i.pointer.any_down()) {
        d.drag = Drag::None;
    }

    cursor(app, d, ui, resp, maps);
}

fn start_drag(app: &mut App, d: &mut Doc, maps: &[(usize, PageMap)], o: Pos2) -> Drag {
    if app.tool == Tool::Hand {
        return Drag::Pan;
    }
    if app.tool == Tool::Select {
        if let Some((page, id)) = d.selected
            && let Some(m) = maps.iter().find(|m| m.0 == page).map(|m| m.1)
            && let Some(a) = d.annot(page, id)
            && a.resizable
        {
            let r = m.rect_to_screen(a.rect);
            if let Some(h) = HANDLES.into_iter().find(|h| (handle_pos(r, *h) - o).length() < 9.0) {
                if !may_edit(app, d) {
                    return Drag::None;
                }
                return Drag::Resize { page, id, rect: a.rect, handle: h, from: m.to_page(o), now: a.rect };
            }
        }
        if let Some((page, m)) = page_under(maps, o) {
            let p = m.to_page(o);
            if let Some(a) = annot_at(d, page, p, m.zoom).filter(|a| a.movable) {
                if !may_edit(app, d) {
                    return Drag::None;
                }
                d.selected = Some((page, a.id));
                d.text_sel.clear();
                return Drag::Move { page, id: a.id, rect: a.rect, from: p, to: p };
            }
        }
    }
    let Some((page, m)) = page_under(maps, o).or_else(|| {
        let text = app.tool == Tool::Select || app.tool.markup().is_some();
        if text { nearest_page(maps, o) } else { None }
    }) else {
        return Drag::None;
    };
    let p = m.to_page_clamped(o);
    if app.tool != Tool::Select && !may_edit(app, d) {
        return Drag::None;
    }
    match app.tool {
        Tool::Select => {
            d.selected = None;
            d.text_sel.clear();
            Drag::Text { from: (page, p), to: (page, p), tool: None }
        }
        t if t.markup().is_some() => {
            d.text_sel.clear();
            Drag::Text { from: (page, p), to: (page, p), tool: Some(t) }
        }
        Tool::Draw => Drag::Ink { page, points: vec![p] },
        t @ (Tool::Text | Tool::Rectangle | Tool::Ellipse | Tool::Line | Tool::Arrow) => {
            Drag::Shape { page, from: p, to: p, tool: t }
        }
        _ => Drag::None,
    }
}

fn continue_drag(app: &mut App, d: &mut Doc, ui: &Ui, maps: &[(usize, PageMap)], pos: Pos2, shift: bool, delta: Vec2) {
    let map_of = |page: usize| maps.iter().find(|m| m.0 == page).map(|m| m.1);
    let mut select = None;
    match &mut d.drag {
        Drag::None => {}
        Drag::Pan => {
            if app.tool == Tool::Hand {
                d.view.jump = Some(d.view.clamp(d.view.offset - delta));
            }
        }
        Drag::Text { from, to, .. } => {
            if let Some((page, m)) = nearest_page(maps, pos) {
                *to = (page, m.to_page_clamped(pos));
                select = Some((*from, *to));
            }
        }
        Drag::Shape { page, to, .. } => {
            if let Some(m) = map_of(*page) {
                *to = m.to_page_clamped(pos);
            }
        }
        Drag::Ink { page, points } => {
            if let Some(m) = map_of(*page) {
                // Use every reported position, not one per frame, for smooth curves.
                let moves: Vec<Pos2> = ui.input(|i| {
                    let it = i.events.iter();
                    it.filter_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None }).collect()
                });
                for p in moves.into_iter().chain([pos]).map(|p| m.to_page_clamped(p)) {
                    if points.last().is_none_or(|l| (l.x - p.x).hypot(l.y - p.y) > 0.6) {
                        points.push(p);
                    }
                }
            }
        }
        Drag::Move { page, to, .. } => {
            if let Some(m) = map_of(*page) {
                *to = m.to_page_clamped(pos);
            }
        }
        Drag::Resize { page, id, rect, handle, from, now } => {
            if let Some(m) = map_of(*page) {
                let p = m.to_page_clamped(pos);
                let (page, id) = (*page, *id);
                let (r, h, dx, dy) = (*rect, *handle, p.x - from.x, p.y - from.y);
                let stamp = d
                    .session
                    .editor
                    .annotations(page)
                    .is_ok_and(|l| l.iter().any(|a| a.id == id && a.kind == AnnotKind::Stamp));
                *now = resize_rect(r, h.0, h.1, dx, dy, stamp != shift);
            }
        }
    }
    if let Some((a, b)) = select {
        d.text_sel = select_text(d, &app.worker, a, b);
        // Keep going when the pointer leaves the window at the top or bottom.
        let clip = ui.clip_rect();
        let over = (pos.y - clip.max.y).max(0.0) - (clip.min.y - pos.y).max(0.0);
        if over != 0.0 {
            d.view.jump = Some(d.view.clamp(d.view.offset + vec2(0.0, over.clamp(-40.0, 40.0) * 0.5)));
            ui.ctx().request_repaint();
        }
    }
}

fn finish_drag(app: &mut App, d: &mut Doc, shift: bool) {
    match std::mem::replace(&mut d.drag, Drag::None) {
        Drag::None | Drag::Pan => {}
        Drag::Text { from, to, tool: Some(tool) } => {
            if !d.text_sel.is_empty() {
                app.actions.push(Action::MarkSelection(tool));
            } else if d.texts.get(&from.0).is_some_and(|t| t.chars.is_empty()) && from.0 == to.0 {
                // Scanned page without text: mark the dragged area instead.
                let r = Rect::from_points(from.1, to.1);
                if let Some(kind) = tool.markup().filter(|_| r.width() > 4.0 && r.height() > 3.0) {
                    let a = NewAnnot::Markup {
                        kind,
                        rects: vec![r],
                        color: app.styles.get(tool).color,
                        contents: String::new(),
                    };
                    app.actions.push(Action::Edit(Edit::Add(vec![(from.0, a)])));
                }
            }
        }
        Drag::Text { .. } => {}
        Drag::Shape { page, from, to, tool: Tool::Text } => {
            d.box_edit = Some(new_box(app, page, d.sizes[page], Rect::from_points(from, to)));
        }
        Drag::Shape { page, from, to, tool } => {
            if let Some(a) = shape_annot(tool, from, to, &app.styles.get(tool), shift) {
                app.actions.push(Action::Edit(Edit::Add(vec![(page, a)])));
            }
        }
        Drag::Ink { page, points } => {
            let s = app.styles.get(Tool::Draw);
            let a = NewAnnot::Ink { strokes: vec![points], color: s.color, width: s.width, opacity: 1.0 };
            app.actions.push(Action::Edit(Edit::Add(vec![(page, a)])));
        }
        Drag::Move { page, id, rect, from, to } => {
            let (w, h) = d.sizes[page];
            // Keep at least a corner on the page, so it can be grabbed again.
            let dx = (to.x - from.x).clamp(10.0 - rect.x1, (w - 10.0) - rect.x0);
            let dy = (to.y - from.y).clamp(10.0 - rect.y1, (h - 10.0) - rect.y0);
            if dx.hypot(dy) > 0.2 {
                app.actions.push(Action::Edit(Edit::Move { page, id, dx, dy }));
            }
        }
        Drag::Resize { page, id, rect, now, .. } => {
            if now != rect {
                app.actions.push(Action::Edit(Edit::Resize { page, id, rect: now }));
            }
        }
    }
}

const NO_LINE: &str = "There is no text here that can be changed. If you can see text, it is part of a picture (as in a \
    scan) or uses a special font.";

fn click(app: &mut App, ctx: &egui::Context, d: &mut Doc, maps: &[(usize, PageMap)], pos: Pos2, double: bool) {
    if matches!(d.drag, Drag::Pan) || d.box_edit.is_some() {
        return;
    }
    let Some((page, m)) = page_under(maps, pos) else {
        d.selected = None;
        d.text_sel.clear();
        return;
    };
    let p = m.to_page(pos);
    if !matches!(app.tool, Tool::Select | Tool::Hand) && !may_edit(app, d) {
        return;
    }
    match app.tool {
        Tool::Select => {
            d.text_sel.clear();
            match annot_at(d, page, p, m.zoom) {
                Some(a) => {
                    d.selected = Some((page, a.id));
                    if double && a.kind != AnnotKind::Other && may_edit(app, d) {
                        open_annot_text(app, d, page, &a);
                    }
                }
                None => {
                    d.selected = None;
                    if !double && let Some(target) = link_at(d, page, p) {
                        follow(app, target);
                    }
                    if double && let Some(t) = d.texts.get(&page).filter(|t| t.is_over_text(p)) {
                        let s = t.word_at(p);
                        if !s.rects.is_empty() {
                            d.text_sel = vec![(page, s)];
                        }
                    }
                }
            }
        }
        Tool::Note => {
            app.comment =
                Some(CommentEdit { page, target: CommentTarget::New(p), text: String::new(), original: String::new(), focused: false });
        }
        Tool::Hand => {
            if !double && let Some(target) = link_at(d, page, p) {
                follow(app, target);
            }
        }
        Tool::EditText => match d.line_at(page, p) {
            Some((i, l)) => match l.problem {
                None => d.box_edit = Some(line_box(page, i, &l)),
                Some(why) => app.toast(ctx, why, true),
            },
            // Text boxes are not part of the page, but are text all the same.
            None => match annot_at(d, page, p, m.zoom).filter(|a| a.kind == AnnotKind::Text) {
                Some(a) => open_annot_text(app, d, page, &a),
                None => app.toast(ctx, NO_LINE, true),
            },
        },
        Tool::Text => {
            let r = Rect { x0: p.x, y0: p.y, x1: p.x, y1: p.y };
            d.box_edit = Some(new_box(app, page, d.sizes[page], r));
        }
        Tool::Draw => {
            let s = app.styles.get(Tool::Draw);
            let dot = vec![vec![p, Pt::new(p.x + 0.1, p.y)]];
            let a = NewAnnot::Ink { strokes: dot, color: s.color, width: s.width, opacity: 1.0 };
            app.actions.push(Action::Edit(Edit::Add(vec![(page, a)])));
        }
        Tool::Image | Tool::Sign => match current_stamp(app) {
            Some(s) => {
                let a = s.annot(stamp_rect(s, p, d.sizes[page]));
                app.actions.push(Action::Edit(Edit::Add(vec![(page, a)])));
            }
            None => app.actions.push(Action::SetTool(app.tool)),
        },
        _ => {}
    }
}

fn cursor(app: &App, d: &mut Doc, ui: &Ui, resp: &egui::Response, maps: &[(usize, PageMap)]) {
    let Some(pos) = resp.hover_pos().filter(|_| resp.contains_pointer() || resp.dragged()) else { return };
    let mut link = None;
    if matches!(app.tool, Tool::Select | Tool::Hand)
        && !resp.dragged()
        && let Some((page, m)) = page_under(maps, pos)
        && (app.tool == Tool::Hand || annot_at(d, page, m.to_page(pos), m.zoom).is_none())
    {
        link = link_at(d, page, m.to_page(pos));
    }
    if let Some(LinkTarget::Web(url)) = &link {
        resp.clone().on_hover_text_at_pointer(url);
    }
    let icon = match app.tool {
        _ if link.is_some() => CursorIcon::PointingHand,
        Tool::Hand if resp.dragged() => CursorIcon::Grabbing,
        Tool::Hand => CursorIcon::Grab,
        Tool::Select => {
            let mut icon = CursorIcon::Default;
            if let Some((page, m)) = page_under(maps, pos) {
                let p = m.to_page(pos);
                if let Some(a) = annot_at(d, page, p, m.zoom) {
                    icon = if a.movable { CursorIcon::Move } else { CursorIcon::PointingHand };
                } else if d.texts.get(&page).is_some_and(|t| t.is_over_text(p)) {
                    icon = CursorIcon::Text;
                }
            }
            if let Some((page, id)) = d.selected
                && let Some(m) = maps.iter().find(|m| m.0 == page).map(|m| m.1)
                && let Some(a) = d.annot(page, id).filter(|a| a.resizable)
                && let Some(h) =
                    HANDLES.into_iter().find(|h| (handle_pos(m.rect_to_screen(a.rect), *h) - pos).length() < 9.0)
            {
                icon = match h {
                    (0, _) => CursorIcon::ResizeVertical,
                    (_, 0) => CursorIcon::ResizeHorizontal,
                    (a, b) if a == b => CursorIcon::ResizeNwSe,
                    _ => CursorIcon::ResizeNeSw,
                };
            }
            if matches!(d.drag, Drag::Text { .. }) { CursorIcon::Text } else { icon }
        }
        Tool::EditText => match page_under(maps, pos).and_then(|(page, m)| d.line_at(page, m.to_page(pos))) {
            Some((_, l)) if l.problem.is_none() => CursorIcon::Text,
            _ => CursorIcon::Default,
        },
        t if t.markup().is_some() => CursorIcon::Text,
        Tool::Image | Tool::Sign => CursorIcon::Copy,
        _ => CursorIcon::Crosshair,
    };
    ui.ctx().set_cursor_icon(icon);
}

fn context_menu(app: &mut App, d: &mut Doc, resp: &egui::Response) {
    if d.text_sel.is_empty() && d.selected.is_none() {
        return;
    }
    let mut open = None;
    resp.context_menu(|ui| {
        if !d.text_sel.is_empty() {
            if ui.button("Copy").clicked() {
                app.actions.push(Action::Copy);
                ui.close();
            }
            for t in [Tool::Highlight, Tool::Underline, Tool::Strike] {
                if ui.button(t.name()).clicked() {
                    app.actions.push(Action::MarkSelection(t));
                    ui.close();
                }
            }
        }
        if let Some((page, id)) = d.selected
            && let Some(a) = d.annot(page, id)
        {
            let label = if a.kind == AnnotKind::Text { "Edit text" } else { "Edit comment" };
            if a.kind != AnnotKind::Other && ui.button(label).clicked() {
                open = Some((page, a));
                ui.close();
            }
            if ui.button("Delete").clicked() {
                app.actions.push(Action::Edit(Edit::DeleteAnnot { page, id }));
                ui.close();
            }
        }
    });
    if let Some((page, a)) = open
        && may_edit(app, d)
    {
        open_annot_text(app, d, page, &a);
    }
}

// ---------------------------------------------------------------- typing on the page

fn paint_band(p: &Painter, m: PageMap, band: &Band) {
    let px = |x: usize, y: usize| vec2(x as f32, y as f32) * (m.zoom / band.scale);
    let r = ERect::from_min_size(m.rect.min + px(band.area.x, band.area.y), px(band.area.width, band.area.height));
    p.image(band.handle.id(), r, ERect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

/// Edits a line where it stands. The page shows the letters, just as they will be; the text
/// box on top only adds the cursor and the selection. False if this line cannot be shown so.
fn line_editor(d: &mut Doc, ui: &mut Ui, m: PageMap, id: egui::Id) -> bool {
    let ctx = ui.ctx().clone();
    let settled = settled(d, ctx.input(|i| i.time));
    let size = d.box_edit.as_ref().map(|b| d.sizes[b.page]).unwrap_or_default();
    let Some(b) = &mut d.box_edit else { return false };
    let Some(line) = b.line else { return false };
    let editor = &d.session.editor;
    let live = b.live.get_or_insert_with(|| Live::start(&ctx, editor, b.page, line, &b.original));

    // The whole width of the page, as the text may grow, and room for tall letters.
    let scale = m.zoom * ctx.pixels_per_point();
    let full = vec2((size.0 * scale).round(), (size.1 * scale).round());
    let from = ((b.rect.y0 - b.size * 0.5) * scale).clamp(0.0, full.y - 1.0).floor();
    let to = ((b.rect.y1 + b.size * 0.5) * scale).clamp(from + 1.0, full.y).ceil();
    // Zoomed in far, only what is near the window, in steps so that scrolling is not all drawing.
    let (left, right) = if full.x > 6000.0 {
        let clip = ui.clip_rect();
        let x = |x: f32| (x - m.rect.min.x) * ctx.pixels_per_point() / 512.0;
        let left = ((x(clip.min.x).floor() - 1.0) * 512.0).clamp(0.0, full.x - 1.0);
        (left, ((x(clip.max.x).ceil() + 1.0) * 512.0).clamp(left + 1.0, full.x))
    } else {
        (0.0, full.x)
    };
    let area = Area { x: left as usize, y: from as usize, width: (right - left) as usize, height: (to - from) as usize };
    let Some(stops) = live.stops(editor, b.page, line, &b.original, &b.text) else { return false };
    if settled {
        live.update(&ctx, &b.text, &b.original, scale, area);
    }
    if let Some(band) = &live.band {
        paint_band(ui.painter(), m, band);
    }

    let r = m.rect_to_screen(b.rect);
    let start = m.rect.min.x + stops[0] * m.zoom;
    let end = m.rect.min.x + stops[stops.len() - 1] * m.zoom;
    let r = ERect::from_min_max(pos2(start, r.min.y), pos2(end.max(r.max.x) + b.size * m.zoom, r.max.y));
    let dark = b.color.iter().map(|v| u32::from(*v)).sum::<u32>() > 600; // light text sits on something dark
    let ink = if dark { Color32::WHITE } else { accent(false) };
    ui.painter().rect_stroke(r.expand(2.0), 2.0, Stroke::new(1.5, accent(false)), StrokeKind::Outside);
    if b.text.is_empty() {
        let font = FontId::proportional((b.size * m.zoom).min(r.height() * 0.8));
        let at = pos2(r.min.x + 4.0, r.center().y);
        ui.painter().text(at, Align2::LEFT_CENTER, "Nothing: the line is removed", font, Color32::from_gray(140));
    }

    let (page, original, height) = (b.page, b.original.clone(), r.height());
    let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _: f32| {
        let text = text.as_str();
        let format = egui::TextFormat {
            font_id: FontId::proportional(height * 0.7),
            color: Color32::TRANSPARENT,
            line_height: Some(height),
            ..Default::default()
        };
        let job = egui::text::LayoutJob::single_section(text.to_owned(), format);
        let mut galley = ui.fonts_mut(|f| f.layout_job(job));
        let stops = live.stops(editor, page, line, &original, text);
        if let Some(stops) = stops
            && let [row] = &mut std::sync::Arc::make_mut(&mut galley).rows[..]
            && row.row.glyphs.len() + 1 == stops.len()
        {
            let row = std::sync::Arc::make_mut(&mut row.row);
            for (g, w) in row.glyphs.iter_mut().zip(stops.windows(2)) {
                g.pos.x = (w[0] - stops[0]) * m.zoom;
                g.advance_width = (w[1] - w[0]) * m.zoom;
            }
            let width = (stops[stops.len() - 1] - stops[0]) * m.zoom;
            row.size.x = width;
            std::sync::Arc::make_mut(&mut galley).rect.max.x = width;
        }
        galley
    };
    let edit = TextEdit::singleline(&mut b.text)
        .id(id)
        .layouter(&mut layouter)
        .clip_text(false)
        .desired_width(r.width())
        .margin(Vec2::ZERO)
        .frame(egui::Frame::NONE);
    let before = ui.visuals().clone();
    let v = ui.visuals_mut();
    v.text_cursor.stroke.color = ink;
    v.selection.bg_fill = Color32::from_rgba_unmultiplied(20, 130, 200, 80);
    v.selection.stroke.color = Color32::TRANSPARENT;
    let resp = ui.put(r, edit);
    *ui.visuals_mut() = before;
    if !b.focused {
        resp.request_focus();
        b.focused = true;
    }
    true
}

fn box_editor(app: &mut App, d: &mut Doc, ui: &mut Ui, maps: &[(usize, PageMap)]) {
    let Some(b) = &mut d.box_edit else { return };
    let Some(m) = maps.iter().find(|m| m.0 == b.page).map(|m| m.1) else {
        b.focused = false; // scrolled away: take the keyboard again when it comes back
        return;
    };
    let id = egui::Id::unique("text box editor");
    // Escape finishes instead of discarding, so typed text is never lost.
    let done = !modal_open(app)
        && ui.input_mut(|i| {
            i.consume_key(Modifiers::NONE, Key::Escape) || i.consume_key(Modifiers::COMMAND, Key::Enter)
        });
    let enter = b.line.is_some()
        && !modal_open(app)
        && ui.memory(|m| m.has_focus(id))
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    if done || enter {
        app.actions.push(Action::CommitBox);
    }
    if b.line.is_some() && line_editor(d, ui, m, id) {
        return;
    }
    let Some(b) = &mut d.box_edit else { return };
    let c = color(b.color, 1.0);
    let mut font = FontId::proportional(b.size * m.zoom);
    let mut fill = Color32::WHITE;
    let mut r = m.rect_to_screen(b.rect);
    if b.line.is_some() {
        // Letters here are wider than in many fonts: use the size at which the line fits.
        let wide = |t: &str, f: &FontId| ui.painter().layout_no_wrap(t.to_owned(), f.clone(), c).size().x;
        font.size *= (r.width() / wide(&b.original, &font).max(1.0)).clamp(0.7, 1.15);
        let margin = 2.0 * m.zoom;
        r = r.expand2(vec2(margin, margin / 2.0));
        r.max.x = r.max.x.max(r.min.x + wide(&b.text, &font) + 2.0 * margin + font.size);
        // Light text sits on something dark.
        if b.color.iter().map(|v| u32::from(*v)).sum::<u32>() > 600 {
            fill = Color32::from_gray(60);
        }
    }
    let edit = if b.line.is_some() { TextEdit::singleline(&mut b.text) } else { TextEdit::multiline(&mut b.text) }
        .id(id)
        .font(font)
        .text_color(c)
        .hint_text(if b.line.is_some() { "Nothing: the line is removed" } else { "Type here" })
        .desired_width(r.width())
        .desired_rows(1)
        .margin(Vec2::splat(2.0 * m.zoom))
        .frame(egui::Frame::new().fill(fill).stroke(Stroke::new(1.5, accent(false))));
    // The box is light or dark like the page, whatever the window's theme.
    let cursor = ui.visuals().text_cursor.stroke.color;
    ui.visuals_mut().text_cursor.stroke.color = if fill == Color32::WHITE { accent(false) } else { Color32::WHITE };
    let resp = ui.put(r, edit);
    ui.visuals_mut().text_cursor.stroke.color = cursor;
    if !b.focused {
        resp.request_focus();
        b.focused = true;
    }
}

/// A window on top gets the keys first.
fn modal_open(app: &App) -> bool {
    app.dialog.is_some() || app.comment.is_some() || app.import.is_some() || app.sign_pad.is_some()
}

fn field_font(w: &FormWidget, zoom: f32) -> FontId {
    let multiline = matches!(w.kind, FieldKind::Text { multiline: true, .. });
    let pts = if multiline { 11.0 } else { (w.rect.height() * 0.62).clamp(5.0, 12.0) };
    FontId::proportional(pts * zoom)
}

pub fn activate_field(d: &mut Doc, page: usize, w: &FormWidget) {
    let text = match &w.value {
        FieldValue::Text(t) | FieldValue::Choice(t) => t.clone(),
        FieldValue::Checked(_) => String::new(),
    };
    let is_text = matches!(w.kind, FieldKind::Text { .. } | FieldKind::Choice { editable: true, .. });
    d.field = Some(FieldEdit { page, id: w.id, original: text.clone(), text, focused: false, is_text });
}

fn form_fields(app: &mut App, d: &mut Doc, ui: &mut Ui, page: usize, m: PageMap) {
    let list = d.widgets(page);
    for w in list.iter().filter(|w| !w.read_only && w.kind != FieldKind::Unsupported) {
        let r = m.rect_to_screen(w.rect);
        if !ui.is_rect_visible(r) {
            continue;
        }
        let id = ui.scope_id().with(("field", w.id));
        let active = d.field.as_ref().is_some_and(|f| f.id == w.id);
        if active && d.field.as_ref().is_some_and(|f| f.is_text) {
            text_field(app, d, ui, w, r, m.zoom);
            continue;
        }
        let resp = ui.interact(r, id, Sense::click()).on_hover_text(&w.name);
        ui.painter().rect_filled(r, 1.0, Color32::from_rgba_unmultiplied(70, 130, 220, if resp.hovered() { 50 } else { 26 }));
        if active {
            ui.painter().rect_stroke(r.expand(1.5), 2.0, Stroke::new(2.0, accent(false)), StrokeKind::Outside);
        }
        let space = active
            && !ui.ctx().text_edit_focused()
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space));
        let tab = active && !modal_open(app);
        if tab && let Some(back) = take_tab(ui) {
            app.actions.push(Action::CommitField { next: Some(back) });
        }
        let clicked = resp.clicked();
        match &w.kind {
            FieldKind::CheckBox | FieldKind::Radio => {
                if clicked || space {
                    let on = matches!(w.value, FieldValue::Checked(true));
                    if may_edit(app, d) {
                        if d.field.as_ref().is_none_or(|f| f.id != w.id) {
                            activate_field(d, page, w);
                        }
                        // A radio button is cleared by choosing another one.
                        if w.kind == FieldKind::CheckBox || !on {
                            let value = FieldValue::Checked(!on);
                            app.actions.push(Action::Edit(Edit::SetField { id: w.id, value }));
                        }
                    }
                }
            }
            FieldKind::Choice { options, editable: false } => {
                if clicked && !may_edit(app, d) {
                    continue;
                }
                egui::Popup::menu(&resp).width(r.width().max(120.0)).show(|ui| {
                    ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        let now = if let FieldValue::Choice(c) = &w.value { c.as_str() } else { "" };
                        for o in options {
                            if ui.selectable_label(o == now, o).clicked() {
                                let value = FieldValue::Choice(o.clone());
                                app.actions.push(Action::Edit(Edit::SetField { id: w.id, value }));
                                ui.close();
                            }
                        }
                    });
                });
            }
            _ => {
                if clicked && may_edit(app, d) {
                    if d.field.as_ref().is_some_and(|f| f.is_text && f.text != f.original) {
                        // Finish the other field first; this one opens on the next click.
                        app.actions.push(Action::CommitField { next: None });
                    } else {
                        activate_field(d, page, w);
                    }
                }
            }
        }
    }
}

/// Consumes Tab before egui uses it to move focus. True means Shift+Tab.
fn take_tab(ui: &Ui) -> Option<bool> {
    ui.input_mut(|i| {
        if i.consume_key(Modifiers::SHIFT, Key::Tab) {
            Some(true)
        } else if i.consume_key(Modifiers::NONE, Key::Tab) {
            Some(false)
        } else {
            None
        }
    })
}

fn text_field(app: &mut App, d: &mut Doc, ui: &mut Ui, w: &FormWidget, r: ERect, zoom: f32) {
    let Some(f) = &mut d.field else { return };
    let modal = modal_open(app);
    let tab = if modal { None } else { take_tab(ui) };
    let (multiline, password, max_len) = match w.kind {
        FieldKind::Text { multiline, password, max_len } => (multiline, password, max_len),
        _ => (false, false, None),
    };
    let escape = !modal && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    let id = egui::Id::unique(("form field editor", w.id));
    let mut edit = if multiline { TextEdit::multiline(&mut f.text) } else { TextEdit::singleline(&mut f.text) };
    edit = edit
        .id(id)
        .font(field_font(w, zoom))
        .text_color(Color32::BLACK)
        .password(password)
        .desired_width(r.width())
        .margin(vec2(3.0, 1.0))
        .align(if multiline { Align2::LEFT_TOP } else { Align2::LEFT_CENTER })
        .frame(egui::Frame::new().fill(Color32::WHITE).stroke(Stroke::new(1.5, accent(false))));
    if let Some(n) = max_len {
        edit = edit.char_limit(n);
    }
    if multiline {
        edit = edit.min_size(r.size());
    }
    let resp = ui.put(r, edit);
    if !f.focused {
        resp.request_focus();
        f.focused = true;
        // Start with the old value selected, as in other form fillers.
        if let Some(mut st) = TextEdit::load_state(ui.ctx(), id) {
            use egui::text::{CCursor, CCursorRange};
            st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(f.text.chars().count()))));
            TextEdit::store_state(ui.ctx(), id, st);
        }
        ui.ctx().request_repaint();
        return;
    }
    if escape {
        d.field = None;
    } else if let Some(back) = tab {
        app.actions.push(Action::CommitField { next: Some(back) });
    } else if resp.lost_focus() {
        app.actions.push(Action::CommitField { next: None });
    }
}

/// Opens the text or comment of the selected annotation for editing.
pub fn open_selected(app: &mut App) {
    if let Some(mut d) = app.doc.take() {
        if let Some((page, id)) = d.selected
            && let Some(a) = d.annot(page, id)
        {
            open_annot_text(app, &mut d, page, &a);
        }
        app.doc = Some(d);
    }
}
