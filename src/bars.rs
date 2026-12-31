//! Top bars (menus, page and zoom controls, tools, tool options) and the welcome screen.

use crate::app::{Action, App, Dialog, Next, Panel, Stamp, cmd, cmd_shift, doc_name};
use crate::doc::Edit;
use crate::icons::{self, Icon};
use crate::logic::{ZOOM_100, ZoomMode};
use crate::settings::Theme;
use crate::theme::primary;
use crate::tools::{SWATCHES, Tool};
use eframe::egui::{self, Align, Button, Color32, Key, KeyboardShortcut, Layout, RichText, Sense, Stroke, StrokeKind, Ui, vec2};
use pdf_core::{AnnotKind, Rgb};

fn item(ui: &mut Ui, text: &str, key: Option<KeyboardShortcut>, enabled: bool) -> bool {
    let mut b = Button::new(text);
    if let Some(k) = key {
        b = b.shortcut_text(ui.ctx().format_shortcut(&k));
    }
    let clicked = ui.add_enabled(enabled, b).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

pub fn top(app: &mut App, ui: &mut Ui) {
    egui::Panel::top("menu").show(ui, |ui| {
        ui.horizontal(|ui| {
            menus(app, ui);
            if let Some(d) = &app.doc {
                ui.separator();
                let name = doc_name(d);
                let dirty = d.session.is_dirty();
                ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
                if d.session.read_only {
                    ui.weak("(read-only)").on_hover_text(crate::session::READ_ONLY);
                } else if dirty {
                    ui.weak("(not saved)");
                }
            }
        });
    });
    if app.doc.is_none() {
        return;
    }
    egui::Panel::top("tools").show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let (undo, redo) = app.doc.as_ref().map_or((false, false), |d| {
                (d.session.can_undo() || d.box_edit.is_some() || d.field.is_some(), d.session.can_redo())
            });
            let printable = app.doc.as_ref().is_some_and(|d| !d.session.no_printing);
            if icons::button(ui, Icon::Print, "Print", false, printable).clicked() {
                app.actions.push(Action::Print);
            }
            ui.separator();
            if icons::button(ui, Icon::Undo, "Undo", false, undo).clicked() {
                app.actions.push(Action::Undo);
            }
            if icons::button(ui, Icon::Redo, "Redo", false, redo).clicked() {
                app.actions.push(Action::Redo);
            }
            let read_only = app.doc.as_ref().is_some_and(|d| d.session.read_only);
            for group in Tool::GROUPS {
                ui.separator();
                for t in group {
                    let usable = !read_only || matches!(t, Tool::Select | Tool::Hand);
                    if icons::button(ui, t.icon(), t.name(), app.tool == *t, usable).clicked() {
                        app.actions.push(Action::SetTool(*t));
                    }
                }
            }
            // In a small window these move to the next row.
            if ui.available_size_before_wrap().x < 310.0 {
                ui.end_row();
            }
            let size = vec2(ui.available_size_before_wrap().x, 30.0);
            ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| view_controls(app, ui));
        });
    });
    egui::Panel::top("options").resizable(false).exact_size(36.0).show(ui, |ui| {
        ui.horizontal_centered(|ui| options(app, ui));
    });
}

fn menus(app: &mut App, ui: &mut Ui) {
    let open = app.doc.is_some();
    let writable = app.doc.as_ref().is_some_and(|d| !d.session.read_only);
    ui.menu_button("File", |ui| {
        if item(ui, "New blank document", Some(cmd(Key::N)), true) {
            app.actions.push(Action::Leave(Next::New));
        }
        if item(ui, "Open…", Some(cmd(Key::O)), true) {
            app.actions.push(Action::Leave(Next::Open(None)));
        }
        ui.add_enabled_ui(!app.settings.recent.is_empty(), |ui| {
            ui.menu_button("Open recent", |ui| {
                for r in &app.settings.recent {
                    let name = r.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if ui.button(name).on_hover_text(r.display().to_string()).clicked() {
                        app.actions.push(Action::Leave(Next::Open(Some(r.clone()))));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Clear this list").clicked() {
                    app.settings.recent.clear();
                    app.settings.save();
                    ui.close();
                }
            });
        });
        if item(ui, "Combine files…", None, true) {
            app.actions.push(Action::Leave(Next::Combine(vec![])));
        }
        ui.separator();
        if item(ui, "Save", Some(cmd(Key::S)), writable) {
            app.actions.push(Action::Save);
        }
        if item(ui, "Save as…", Some(cmd_shift(Key::S)), writable) {
            app.actions.push(Action::SaveAs);
        }
        if item(ui, "Save flattened copy…", None, writable) {
            app.actions.push(Action::SaveFlattened);
        }
        ui.separator();
        let printable = app.doc.as_ref().is_some_and(|d| !d.session.no_printing);
        if item(ui, "Print…", Some(cmd(Key::P)), printable) {
            app.actions.push(Action::Print);
        }
        ui.separator();
        if item(ui, "Close", Some(cmd(Key::W)), open) {
            app.actions.push(Action::Leave(Next::Close));
        }
        if item(ui, "Quit", None, true) {
            app.actions.push(Action::Leave(Next::Quit));
        }
    });
    ui.menu_button("Edit", |ui| {
        let (undo, redo, copy) = app.doc.as_ref().map_or((false, false, false), |d| {
            (d.session.can_undo() || d.box_edit.is_some() || d.field.is_some(), d.session.can_redo(), !d.text_sel.is_empty())
        });
        if item(ui, "Undo", Some(cmd(Key::Z)), undo) {
            app.actions.push(Action::Undo);
        }
        if item(ui, "Redo", Some(cmd_shift(Key::Z)), redo) {
            app.actions.push(Action::Redo);
        }
        ui.separator();
        if item(ui, "Copy", Some(cmd(Key::C)), copy) {
            app.actions.push(Action::Copy);
        }
        if item(ui, "Find…", Some(cmd(Key::F)), open) {
            app.actions.push(Action::Find);
        }
    });
    ui.menu_button("View", |ui| {
        if item(ui, "Zoom in", Some(cmd(Key::Plus)), open) {
            app.actions.push(Action::ZoomStep(true));
        }
        if item(ui, "Zoom out", Some(cmd(Key::Minus)), open) {
            app.actions.push(Action::ZoomStep(false));
        }
        if item(ui, "Actual size", Some(cmd(Key::Num1)), open) {
            app.actions.push(Action::ZoomTo(ZOOM_100));
        }
        if item(ui, "Fit width", Some(cmd(Key::Num2)), open) {
            app.actions.push(Action::Zoom(ZoomMode::FitWidth));
        }
        if item(ui, "Fit page", Some(cmd(Key::Num0)), open) {
            app.actions.push(Action::Zoom(ZoomMode::FitPage));
        }
        ui.separator();
        if ui.add_enabled(open, egui::Checkbox::new(&mut app.panel_open, "Side panel")).clicked() {
            ui.close();
        }
        ui.separator();
        for (t, name) in [(Theme::System, "Match system theme"), (Theme::Light, "Light"), (Theme::Dark, "Dark")] {
            if ui.radio(app.settings.theme == t, name).clicked() {
                app.set_theme(&ui.ctx().clone(), t);
                ui.close();
            }
        }
    });
    ui.menu_button("Help", |ui| {
        if item(ui, "Keyboard shortcuts", None, true) {
            app.dialog = Some(Dialog::Shortcuts);
        }
        if item(ui, "About", None, true) {
            app.dialog = Some(Dialog::About);
        }
    });
}

/// Laid out right to left.
fn view_controls(app: &mut App, ui: &mut Ui) {
    ui.spacing_mut().item_spacing.x = 2.0;
    zoom_controls(app, ui);
    ui.separator();
    page_controls(app, ui);
}

/// Laid out right to left.
fn zoom_controls(app: &mut App, ui: &mut Ui) {
    let Some(d) = &app.doc else { return };
    let (zoom, mode) = (d.view.zoom, d.view.mode);
    if icons::button(ui, Icon::FitPage, "Fit page", mode == ZoomMode::FitPage, true).clicked() {
        app.actions.push(Action::Zoom(ZoomMode::FitPage));
    }
    if icons::button(ui, Icon::FitWidth, "Fit width", mode == ZoomMode::FitWidth, true).clicked() {
        app.actions.push(Action::Zoom(ZoomMode::FitWidth));
    }
    if icons::button(ui, Icon::ZoomIn, "Zoom in", false, true).clicked() {
        app.actions.push(Action::ZoomStep(true));
    }
    ui.menu_button(format!("{:.0}%", zoom / ZOOM_100 * 100.0), |ui| {
        for p in [25, 50, 75, 100, 125, 150, 200, 400, 800] {
            if ui.button(format!("{p}%")).clicked() {
                app.actions.push(Action::ZoomTo(p as f32 / 100.0 * ZOOM_100));
                ui.close();
            }
        }
    });
    if icons::button(ui, Icon::ZoomOut, "Zoom out", false, true).clicked() {
        app.actions.push(Action::ZoomStep(false));
    }
}

/// Laid out right to left.
fn page_controls(app: &mut App, ui: &mut Ui) {
    let Some(d) = &app.doc else { return };
    let (page, count) = (d.current_page(), d.page_count());
    if icons::button(ui, Icon::Next, "Next page", false, page + 1 < count).clicked() {
        app.actions.push(Action::GoTo(page + 1));
    }
    if icons::button(ui, Icon::Prev, "Previous page", false, page > 0).clicked() {
        app.actions.push(Action::GoTo(page - 1));
    }
    ui.label(format!("/ {count}"));
    let resp = ui.add(
        egui::TextEdit::singleline(&mut app.page_box)
            .id(egui::Id::unique("page box"))
            .desired_width(38.0)
            .align(egui::Align2::CENTER_CENTER),
    );
    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
        && let Ok(n) = app.page_box.trim().parse::<usize>()
    {
        app.actions.push(Action::GoTo(n.clamp(1, count.max(1)) - 1));
    }
    if !resp.has_focus() {
        app.page_box = (page + 1).to_string();
    }
    resp.on_hover_text("Go to page");
}

/// A round spot in this colour, with an edge so that dark ones show on a dark background.
pub fn color_dot(ui: &Ui, center: egui::Pos2, radius: f32, c: Rgb) {
    let edge = Stroke::new(1.0, ui.visuals().weak_text_color());
    ui.painter().circle(center, radius, Color32::from_rgb(c[0], c[1], c[2]), edge);
}

/// Whether it was clicked.
fn swatch(ui: &mut Ui, c: Rgb, chosen: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
    color_dot(ui, rect.center(), 7.0, c);
    if chosen {
        let ring = ui.visuals().strong_text_color();
        ui.painter().circle_stroke(rect.center(), 9.0, Stroke::new(1.5, ring));
    }
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, true, chosen, format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
    });
    resp.clicked()
}

fn color_row(ui: &mut Ui, color: &mut Rgb) -> bool {
    let before = *color;
    ui.spacing_mut().item_spacing.x = 4.0;
    for s in SWATCHES {
        if swatch(ui, s, *color == s) {
            *color = s;
        }
    }
    ui.color_edit_button_srgb(color).on_hover_text("Any colour");
    *color != before
}

/// Style of the active tool, or actions for the selected annotation.
fn options(app: &mut App, ui: &mut Ui) {
    let selected = app.doc.as_mut().and_then(|d| {
        let (page, id) = d.selected?;
        d.annot(page, id).map(|a| (page, a))
    });
    if app.tool == Tool::Select
        && let Some((page, a)) = selected
    {
        ui.label(RichText::new(kind_name(a.kind)).strong());
        if !matches!(a.kind, AnnotKind::Stamp | AnnotKind::Other)
            && let Some(mut c) = a.color
        {
            ui.separator();
            let before = c;
            // The free colour picker changes every frame while dragging; only the
            // swatches here, so one click is one undo step.
            for s in SWATCHES {
                if swatch(ui, s, c == s) {
                    c = s;
                }
            }
            if c != before {
                app.actions.push(Action::Edit(Edit::SetColor { page, id: a.id, color: c }));
            }
        }
        ui.separator();
        if a.kind != AnnotKind::Other {
            let label = if a.kind == AnnotKind::Text { "Edit text" } else { "Comment…" };
            if ui.button(label).clicked() && app.may_edit() {
                crate::canvas::open_selected(app);
            }
        }
        if ui.button("Delete").clicked() {
            app.actions.push(Action::Edit(Edit::DeleteAnnot { page, id: a.id }));
        }
        if !a.contents.is_empty() && a.kind != AnnotKind::Text {
            ui.separator();
            ui.add(egui::Label::new(RichText::new(a.contents.replace('\n', " ")).weak()).truncate());
        }
        return;
    }

    let t = app.tool;
    ui.label(RichText::new(t.name()).strong());
    if t.has_color() {
        ui.separator();
        color_row(ui, &mut app.styles.get_mut(t).color);
    }
    if t.has_width() {
        ui.separator();
        ui.label("Width");
        ui.add(egui::Slider::new(&mut app.styles.get_mut(t).width, 0.5..=12.0).step_by(0.5).suffix(" pt"));
    }
    if t.has_fill() {
        ui.separator();
        let s = app.styles.get_mut(t);
        let mut on = s.fill.is_some();
        if ui.checkbox(&mut on, "Fill").changed() {
            s.fill = on.then_some([255, 255, 255]);
        }
        if let Some(f) = &mut s.fill {
            ui.color_edit_button_srgb(f);
        }
    }
    if t == Tool::Text {
        ui.separator();
        ui.label("Size");
        let s = app.styles.get_mut(t);
        ui.add(egui::DragValue::new(&mut s.size).range(4.0..=144.0).speed(0.25).max_decimals(1).suffix(" pt"));
        let (size, color) = (s.size, s.color);
        if let Some(b) = app.doc.as_mut().and_then(|d| d.box_edit.as_mut()).filter(|b| b.id.is_none()) {
            (b.size, b.color) = (size, color);
        }
    }
    if t == Tool::Image && ui.button("Choose another picture…").clicked() {
        app.actions.push(Action::PickImage);
    }
    if t == Tool::Sign {
        if ui.button(if app.signature.is_some() { "Change signature…" } else { "Create signature…" }).clicked() {
            app.sign_pad = Some(crate::app::SignPad { strokes: vec![], color: [17, 24, 39] });
        }
        if let Some(s @ Stamp::Signature { .. }) = &app.signature {
            let (rect, _) = ui.allocate_exact_size(vec2(60.0, 24.0), Sense::hover());
            ui.painter().rect(rect, 3.0, Color32::WHITE, Stroke::new(1.0, Color32::LIGHT_GRAY), StrokeKind::Inside);
            let w = (20.0 * s.aspect()).min(56.0);
            let r = egui::Rect::from_center_size(rect.center(), vec2(w, w / s.aspect()));
            let map = crate::logic::PageMap { rect: r, zoom: 1.0 };
            let full = pdf_core::Rect { x0: 0.0, y0: 0.0, x1: r.width(), y1: r.height() };
            crate::canvas::paint_annot(ui.painter(), map, &s.annot(full), None);
        }
    }
    ui.separator();
    ui.add(egui::Label::new(RichText::new(t.hint()).weak()).truncate());
}

pub fn kind_name(k: AnnotKind) -> &'static str {
    use pdf_core::MarkupKind::*;
    match k {
        AnnotKind::Markup(Highlight) => "Highlight",
        AnnotKind::Markup(Underline) => "Underline",
        AnnotKind::Markup(StrikeOut) => "Strikethrough",
        AnnotKind::Note => "Note",
        AnnotKind::Text => "Text box",
        AnnotKind::Ink => "Drawing",
        AnnotKind::Rectangle => "Rectangle",
        AnnotKind::Ellipse => "Ellipse",
        AnnotKind::Line => "Line",
        AnnotKind::Stamp => "Picture or signature",
        AnnotKind::Other => "Annotation",
    }
}

pub fn welcome(app: &mut App, ui: &mut Ui) {
    egui::CentralPanel::default().show(ui, |ui| {
        let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
        let width = 520.0f32.min(ui.available_width() - 32.0);
        let top = ((ui.available_height() - 440.0) / 2.0).max(20.0);
        ui.add_space(top);
        ui.vertical_centered(|ui| {
            ui.set_max_width(width);
            ui.label(RichText::new(crate::app::APP_NAME).size(30.0).strong());
            ui.label(RichText::new("View, comment on, fill in, sign and organise PDF files").weak());
            ui.add_space(18.0);
            let (rect, _) = ui.allocate_exact_size(vec2(width, 120.0), Sense::hover());
            let st = if hovering {
                Stroke::new(2.0, crate::theme::accent(ui.visuals().dark_mode))
            } else {
                ui.visuals().widgets.noninteractive.bg_stroke
            };
            ui.painter().rect(rect, 10.0, ui.visuals().extreme_bg_color, st, StrokeKind::Inside);
            ui.painter().text(
                rect.center() - vec2(0.0, 28.0),
                egui::Align2::CENTER_CENTER,
                if hovering { "Drop to open" } else { "Drop PDF files here" },
                egui::FontId::proportional(15.0),
                ui.visuals().weak_text_color(),
            );
            let row = egui::Rect::from_center_size(rect.center() + vec2(0.0, 18.0), vec2(330.0, 34.0));
            // A child that does not move the cursor of the column around it.
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)));
            {
                let ui = &mut child;
                let size = vec2(104.0, 32.0);
                if ui.add(primary(ui, "Open…").min_size(size)).clicked() {
                    app.actions.push(Action::Leave(Next::Open(None)));
                }
                if ui.add(Button::new("Combine…").min_size(size)).clicked() {
                    app.actions.push(Action::Leave(Next::Combine(vec![])));
                }
                if ui.add(Button::new("New blank").min_size(size)).clicked() {
                    app.actions.push(Action::Leave(Next::New));
                }
            }
            ui.add_space(20.0);
            if !app.settings.recent.is_empty() {
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.label(RichText::new("Recent files").strong());
                    for r in &app.settings.recent {
                        let name = r.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let dir = r.parent().map(|p| p.display().to_string()).unwrap_or_default();
                        let b = Button::new((name, RichText::new(dir).weak().small())).frame(false).truncate();
                        if ui.add(b).clicked() {
                            app.actions.push(Action::Leave(Next::Open(Some(r.clone()))));
                        }
                    }
                });
            }
        });
    });
    app.panel = if app.panel == Panel::Search { Panel::Pages } else { app.panel };
}
