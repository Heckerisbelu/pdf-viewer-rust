//! Left panel: page thumbnails, bookmarks, comments and search.

use crate::app::{Action, App, CommentEdit, CommentTarget, Panel};
use crate::bars::kind_name;
use crate::doc::{Doc, Edit};
use crate::icons::{self, Icon};
use crate::logic::{format_ranges, parse_ranges, reorder};
use crate::theme::accent;
use eframe::egui::{
    self, Align, Color32, CursorIcon, FontId, Key, Label, Rect as ERect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, Vec2, pos2, vec2,
};
use pdf_core::{AnnotInfo, AnnotKind};
use pdf_render::{OutlineItem, Request};

const THUMB: Vec2 = vec2(150.0, 168.0);
const ROW: f32 = THUMB.y + 34.0;

pub fn left(app: &mut App, ui: &mut Ui) {
    egui::Panel::left("rail").resizable(false).exact_size(44.0).show(ui, |ui| {
        ui.add_space(4.0);
        ui.vertical_centered(|ui| {
            for (p, icon, name) in [
                (Panel::Pages, Icon::Pages, "Pages"),
                (Panel::Bookmarks, Icon::Bookmarks, "Bookmarks"),
                (Panel::Comments, Icon::Comments, "Comments"),
                (Panel::Search, Icon::Search, "Search"),
            ] {
                let on = app.panel_open && app.panel == p;
                if icons::button(ui, icon, name, on, true).clicked() {
                    app.panel_open = !on;
                    app.panel = p;
                    app.focus_search = !on && p == Panel::Search;
                }
            }
        });
    });
    if !app.panel_open {
        return;
    }
    egui::Panel::left("side").resizable(true).default_size(232.0).size_range(210.0..=460.0).show(ui, |ui| {
        let Some(mut d) = app.doc.take() else { return };
        ui.add_space(2.0);
        match app.panel {
            Panel::Pages => pages(app, &mut d, ui),
            Panel::Bookmarks => bookmarks(app, &d, ui),
            Panel::Comments => comments(app, &mut d, ui),
            Panel::Search => search(app, &mut d, ui),
        }
        app.doc = Some(d);
    });
}

fn pages(app: &mut App, d: &mut Doc, ui: &mut Ui) {
    let sel: Vec<usize> = d.page_sel.iter().copied().collect();
    // Without a selection the buttons act on the page in view.
    let acting = if sel.is_empty() { vec![d.current_page()] } else { sel.clone() };
    let what = if acting.len() == 1 {
        format!("page {}", acting[0] + 1)
    } else {
        format!("{} pages", acting.len())
    };
    let after = acting.last().map_or(0, |p| p + 1);
    let writable = !d.session.read_only;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        let size = 28.0;
        let b = |ui: &mut Ui, icon, tip: String, enabled| icons::sized_button(ui, icon, &tip, false, enabled && writable, size).clicked();
        if b(ui, Icon::RotateLeft, format!("Rotate {what} left"), true) {
            app.actions.push(Action::Edit(Edit::Rotate { pages: acting.clone(), turns: -1 }));
        }
        if b(ui, Icon::RotateRight, format!("Rotate {what} right"), true) {
            app.actions.push(Action::Edit(Edit::Rotate { pages: acting.clone(), turns: 1 }));
        }
        if b(ui, Icon::Delete, format!("Delete {what}"), acting.len() < d.page_count()) {
            app.actions.push(Action::Edit(Edit::DeletePages(acting.clone())));
        }
        if b(ui, Icon::AddPage, format!("Insert a blank page after page {after}"), true) {
            let size = d.sizes.get(after.saturating_sub(1)).copied().unwrap_or((595.0, 842.0));
            app.actions.push(Action::Edit(Edit::InsertBlank { at: after, size }));
        }
        if b(ui, Icon::InsertFile, format!("Insert pages from a file after page {after}"), true) {
            app.actions.push(Action::InsertFiles { at: after });
        }
        if b(ui, Icon::Extract, format!("Save {what} as a new file"), true) {
            app.actions.push(Action::Extract(acting.clone()));
        }
    });
    let box_id = egui::Id::unique("page range");
    if ui.memory(|m| !m.has_focus(box_id)) {
        d.range_text = format_ranges(&sel);
    }
    let resp = ui.add(
        egui::TextEdit::singleline(&mut d.range_text)
            .id(box_id)
            .hint_text("Select pages, e.g. 1-3, 5")
            .desired_width(f32::INFINITY),
    );
    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
        if d.range_text.trim().is_empty() {
            d.page_sel.clear();
        } else {
            match parse_ranges(&d.range_text, d.page_count()) {
                Ok(p) => d.page_sel = p.into_iter().collect(),
                Err(e) => app.toast(ui.ctx(), e, true),
            }
        }
    }
    ui.separator();

    let current = d.current_page();
    let follow_id = egui::Id::unique("thumbs follow");
    let last: Option<usize> = ui.data(|m| m.get_temp(follow_id));
    ui.data_mut(|m| m.insert_temp(follow_id, current));
    let count = d.page_count();
    let ppp = ui.ctx().pixels_per_point();
    let mut wanted = 0..0;
    let mut drop_at = None;
    ScrollArea::vertical().id_salt("thumbs").auto_shrink(false).show(ui, |ui| {
        let width = ui.available_width();
        let (area, _) = ui.allocate_exact_size(vec2(width, ROW * count as f32), Sense::hover());
        let clip = ui.clip_rect();
        let row_rect = |i: usize| ERect::from_min_size(area.min + vec2(0.0, ROW * i as f32), vec2(width, ROW));
        // Keep the current page's thumbnail in view while the document scrolls.
        if last != Some(current) && !d.page_drag && !ui.rect_contains_pointer(clip) {
            ui.scroll_to_rect(row_rect(current), None);
        }
        let from = (((clip.min.y - area.min.y) / ROW).floor().max(0.0)) as usize;
        let to = (((clip.max.y - area.min.y) / ROW).ceil().max(0.0) as usize).min(count);
        wanted = from.min(to)..to;
        for i in wanted.clone() {
            thumb(app, d, ui, i, row_rect(i), i == current);
        }
        if d.page_drag {
            if let Some(p) = ui.input(|i| i.pointer.latest_pos()) {
                let at = (((p.y - area.min.y) / ROW).round().max(0.0) as usize).min(count);
                drop_at = Some(at);
                let y = area.min.y + ROW * at as f32;
                ui.painter().hline(area.x_range().shrink(8.0), y, Stroke::new(3.0, accent(ui.visuals().dark_mode)));
                let near = 36.0;
                let push = (clip.min.y + near - p.y).max(0.0) - (p.y - clip.max.y + near).max(0.0);
                if push != 0.0 {
                    ui.scroll_with_delta(vec2(0.0, push * 0.4));
                    ui.ctx().request_repaint();
                }
            }
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
    });
    if d.page_drag && !ui.input(|i| i.pointer.any_down()) {
        d.page_drag = false;
        if let Some(at) = drop_at {
            let order = reorder(count, &d.page_sel.iter().copied().collect::<Vec<_>>(), at);
            if order.iter().enumerate().any(|(i, p)| i != *p) {
                app.actions.push(Action::Edit(Edit::Reorder(order)));
            }
        }
    }

    // Request images for the rows on screen; keep a margin of old ones.
    let rev = d.session.rev;
    for i in wanted.clone() {
        let (w, h) = d.sizes[i];
        let scale = (THUMB.x / w).min(THUMB.y / h) * ppp;
        let fresh = d.thumbs.get(&i).is_some_and(|t| t.rev == rev && (t.scale - scale).abs() < 1e-4);
        if !fresh && !d.broken.contains(&i) && d.pending_thumb.insert(i) {
            app.worker.request(Request::Page { page: i, scale, thumbnail: true });
        }
    }
    let keep = wanted.start.saturating_sub(40)..wanted.end + 40;
    d.thumbs.retain(|p, _| keep.contains(p));
}

fn thumb(app: &mut App, d: &mut Doc, ui: &mut Ui, i: usize, row: ERect, current: bool) {
    let resp = ui.interact(row, ui.scope_id().with(("thumb", i)), Sense::click_and_drag());
    let selected = d.page_sel.contains(&i);
    let v = ui.visuals();
    if selected {
        ui.painter().rect_filled(row.shrink2(vec2(4.0, 2.0)), 6.0, v.selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(row.shrink2(vec2(4.0, 2.0)), 6.0, v.widgets.hovered.weak_bg_fill);
    }
    let (w, h) = d.sizes[i];
    let s = (THUMB.x / w).min(THUMB.y / h);
    let centre = pos2(row.center().x, row.min.y + 7.0 + THUMB.y / 2.0);
    let r = ERect::from_center_size(centre, vec2(w * s, h * s));
    ui.painter().rect_filled(r, 0.0, Color32::WHITE);
    if let Some(t) = d.thumbs.get(&i) {
        let uv = ERect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(t.handle.id(), r, uv, Color32::WHITE);
    }
    let border = if current { Stroke::new(2.5, accent(v.dark_mode)) } else { Stroke::new(1.0, Color32::from_black_alpha(70)) };
    ui.painter().rect_stroke(r, 0.0, border, StrokeKind::Outside);
    let color = if selected { v.selection.stroke.color } else { v.text_color() };
    ui.painter().text(
        pos2(row.center().x, row.max.y - 14.0),
        egui::Align2::CENTER_CENTER,
        i + 1,
        FontId::proportional(12.5),
        color,
    );
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, format!("Page {}", i + 1)));

    if resp.drag_started() {
        if !selected {
            d.page_sel = [i].into();
            d.page_anchor = i;
        }
        d.page_drag = !d.session.read_only;
    } else if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        if m.shift {
            let (a, b) = (d.page_anchor.min(i), d.page_anchor.max(i));
            if !m.command {
                d.page_sel.clear();
            }
            d.page_sel.extend(a..=b);
        } else if m.command {
            if !d.page_sel.remove(&i) {
                d.page_sel.insert(i);
            }
            d.page_anchor = i;
        } else {
            d.page_sel = [i].into();
            d.page_anchor = i;
            app.actions.push(Action::GoTo(i));
        }
    }
}

fn empty(ui: &mut Ui, text: &str) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| ui.weak(text));
}

fn bookmarks(app: &mut App, d: &Doc, ui: &mut Ui) {
    ui.strong("Bookmarks");
    ui.separator();
    match &d.outline {
        None => _ = ui.spinner(),
        Some(items) if items.is_empty() => empty(ui, "This document has no bookmarks."),
        Some(items) => {
            ScrollArea::vertical().id_salt("bookmarks").auto_shrink(false).show(ui, |ui| outline(app, ui, items, 0));
        }
    }
}

fn outline(app: &mut App, ui: &mut Ui, items: &[OutlineItem], depth: usize) {
    for (n, it) in items.iter().enumerate() {
        ui.push_id(n, |ui| {
            let mut link = |ui: &mut Ui| {
                let title = if it.title.trim().is_empty() { "(untitled)" } else { it.title.trim() };
                let resp = ui.add_enabled(it.page.is_some(), egui::Button::selectable(false, title).truncate());
                if resp.on_hover_text(title).clicked()
                    && let Some(p) = it.page
                {
                    app.actions.push(Action::GoTo(p));
                }
            };
            if it.children.is_empty() {
                ui.horizontal(|ui| {
                    ui.add_space(ui.spacing().indent);
                    link(ui);
                });
            } else {
                let id = ui.make_persistent_id("open");
                egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, depth == 0)
                    .show_header(ui, link)
                    .body(|ui| outline(app, ui, &it.children, depth + 1));
            }
        });
    }
}

/// Height of a comment card before it has been on screen; close is good enough.
fn guess_height(a: &AnnotInfo, width: f32) -> f32 {
    let per_line = ((width - 16.0) / 6.5).max(8.0);
    let lines: f32 = a.contents.trim().lines().map(|l| (l.chars().count() as f32 / per_line).ceil().max(1.0)).sum();
    38.0 + if lines > 0.0 { 4.0 + 17.0 * lines } else { 0.0 }
}

fn comments(app: &mut App, d: &mut Doc, ui: &mut Ui) {
    let all: Vec<_> = (0..d.page_count()).map(|p| d.annots(p)).collect();
    let count: usize = all.iter().map(|l| l.len()).sum();
    ui.strong(format!("Comments ({count})"));
    ui.separator();
    if count == 0 {
        empty(ui, "No comments yet. Use the tools above to highlight, draw or add notes.");
        return;
    }
    const TITLE: f32 = 24.0;
    let gap = ui.spacing().item_spacing.y;
    let mut open = None;
    ScrollArea::vertical().id_salt("comments").auto_shrink(false).show_viewport(ui, |ui, view| {
        let width = ui.available_width();
        if (d.card_width - width).abs() > 0.5 {
            d.card_heights.clear();
            d.card_width = width;
        }
        // Only what is in view is laid out: a document can have thousands of comments.
        let origin = ui.min_rect().min;
        let mut y = 0.0;
        for (page, list) in all.iter().enumerate().filter(|(_, l)| !l.is_empty()) {
            if y + TITLE > view.min.y && y < view.max.y {
                let at = origin + vec2(0.0, y + TITLE - 4.0);
                let font = egui::TextStyle::Body.resolve(ui.style());
                ui.painter().text(at, egui::Align2::LEFT_BOTTOM, format!("Page {}", page + 1), font, ui.visuals().weak_text_color());
            }
            y += TITLE;
            for a in list.iter() {
                let mut height = d.card_heights.get(&a.id).copied().unwrap_or_else(|| guess_height(a, width));
                if y + height > view.min.y && y < view.max.y {
                    let r = ERect::from_min_size(origin + vec2(0.0, y), vec2(width, height));
                    let real = comment_card(app, d, ui, page, a, r, &mut open);
                    if (real - height).abs() > 0.5 {
                        ui.ctx().request_repaint();
                    }
                    height = real;
                    d.card_heights.insert(a.id, real);
                }
                y += height + gap;
            }
        }
        ui.allocate_rect(ERect::from_min_size(origin, vec2(width, y)), Sense::hover());
    });
    if let Some((page, a)) = open {
        d.reveal(page, a.rect);
        d.selected = Some((page, a.id));
        if d.session.read_only {
            // Nothing to edit; the comment is selected and in view.
        } else if d.signed && !d.signed_ok {
            app.dialog = Some(crate::app::Dialog::Signed(None));
        } else if a.kind == AnnotKind::Text {
            app.actions.push(Action::EditSelected);
        } else {
            app.comment = Some(CommentEdit {
                page,
                target: CommentTarget::Existing(a.id),
                text: a.contents.clone(),
                original: a.contents,
                focused: false,
            });
        }
    }
}

/// Draws one comment at the top of `r` and returns the height it needed.
fn comment_card(
    app: &mut App,
    d: &mut Doc,
    ui: &mut Ui,
    page: usize,
    a: &AnnotInfo,
    r: ERect,
    open: &mut Option<(usize, AnnotInfo)>,
) -> f32 {
    let selected = d.selected == Some((page, a.id));
    let fill = if selected { ui.visuals().selection.bg_fill } else { ui.visuals().extreme_bg_color };
    // The card itself senses clicks; its buttons sit on top of it.
    let card = egui::UiBuilder::new().id_salt(("comment", page, a.id)).max_rect(r).sense(Sense::click());
    let mut ui = ui.new_child(card);
    egui::Frame::new().fill(fill).corner_radius(6).inner_margin(8).show(&mut ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            if let Some(c) = a.color {
                let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                crate::bars::color_dot(ui, dot.center(), 5.0, c);
            }
            ui.strong(kind_name(a.kind));
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if icons::sized_button(ui, Icon::Delete, "Delete", false, true, 22.0).clicked() {
                    app.actions.push(Action::Edit(Edit::DeleteAnnot { page, id: a.id }));
                }
                if a.kind != AnnotKind::Other && icons::sized_button(ui, Icon::Edit, "Edit", false, true, 22.0).clicked() {
                    *open = Some((page, a.clone()));
                }
                if !a.author.is_empty() {
                    ui.add(Label::new(RichText::new(&a.author).weak()).truncate());
                }
            });
        });
        if !a.contents.trim().is_empty() {
            ui.label(a.contents.trim());
        }
    });
    if ui.response().clicked() {
        app.tool = crate::tools::Tool::Select;
        d.selected = Some((page, a.id));
        d.reveal(page, a.rect);
    }
    ui.min_rect().height()
}

fn search(app: &mut App, d: &mut Doc, ui: &mut Ui) {
    let id = egui::Id::unique("search box");
    let resp = ui.add(
        egui::TextEdit::singleline(&mut d.search.query)
            .id(id)
            .hint_text("Find in document")
            .desired_width(f32::INFINITY),
    );
    if std::mem::take(&mut app.focus_search) {
        resp.request_focus();
    }
    let query = d.search.query.trim().to_owned();
    let n = d.search.hits.len();
    let mut step = 0i32;
    if resp.changed() {
        d.search.hits.clear();
        d.search.done = None;
        // Letters still being composed by an input method are not a search yet.
        if !query.is_empty() && !app.is_composing() {
            d.search.jump = true;
            app.worker.request(Request::Search { query: query.clone() });
        }
    } else if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
        step = if ui.input(|i| i.modifiers.shift) { -1 } else { 1 };
        resp.request_focus();
    }
    let done = d.search.done.as_deref() == Some(query.as_str());
    ui.horizontal(|ui| {
        if query.is_empty() {
            ui.weak("Type to search");
        } else if !done {
            ui.spinner();
            ui.weak("Searching…");
        } else if n == 0 {
            ui.label("No matches");
        } else {
            ui.label(format!("{} of {n}", d.search.current + 1));
        }
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if icons::sized_button(ui, Icon::Next, "Next match (Enter)", false, n > 0, 24.0).clicked() {
                step = 1;
            }
            if icons::sized_button(ui, Icon::Prev, "Previous match (Shift+Enter)", false, n > 0, 24.0).clicked() {
                step = -1;
            }
        });
    });
    if step != 0 && n > 0 {
        let next = (d.search.current as i64 + i64::from(step)).rem_euclid(n as i64) as usize;
        app.actions.push(Action::ShowHit(next));
    }
    ui.separator();
    if !done || query.is_empty() {
        return;
    }
    let row = ui.spacing().interact_size.y;
    ScrollArea::vertical().id_salt("hits").auto_shrink(false).show_rows(ui, row, n, |ui, range| {
        for i in range {
            let page = d.search.hits[i].page;
            let nth = i - d.search.hits.partition_point(|h| h.page < page) + 1;
            if ui.selectable_label(i == d.search.current, format!("Page {}, match {nth}", page + 1)).clicked() {
                app.actions.push(Action::ShowHit(i));
            }
        }
    });
}
