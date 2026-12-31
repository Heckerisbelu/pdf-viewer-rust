//! Modal windows and toasts.

use crate::app::{App, Dialog, Next, SaveKind, SignPad, Stamp, dialog};
use crate::canvas::stroke_path;
use crate::doc::Edit;
use crate::icons::{self, Icon};
use crate::logic::normalise_strokes;
use crate::theme::{dialog_frame, primary};
use crate::tools::Tool;
use eframe::egui::{
    self, Align, Align2, Color32, Context, Id, Key, Layout, Modal, Modifiers, RichText, Sense, Stroke, StrokeKind,
    Ui, vec2,
};
use std::path::PathBuf;

/// Work chosen in a dialog that needs the app, not just the dialog's own data.
enum Choice {
    Keep,
    Close,
    Save(Next),
    Discard(Next),
    ApplySigned(Option<Edit>),
    SaveNow { kind: SaveKind, next: Option<Next> },
    Combine(Vec<PathBuf>),
    Browse(String),
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(17.0).strong());
    ui.add_space(6.0);
}

fn buttons(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(12.0);
    ui.with_layout(Layout::right_to_left(Align::Center), add);
}

pub fn show(app: &mut App, ctx: &Context) {
    main_dialog(app, ctx);
    comment(app, ctx);
    sign_pad(app, ctx);
    importing(app, ctx);
    toasts(app, ctx);
}

fn main_dialog(app: &mut App, ctx: &Context) {
    let Some(mut dlg) = app.dialog.take() else { return };
    let mut choice = Choice::Keep;
    let resp = Modal::new(Id::unique("dialog")).frame(dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(400.0);
        match &mut dlg {
            Dialog::Unsaved(next) => {
                heading(ui, "Save your changes?");
                ui.label("The document has changes that are not saved. They will be lost if you do not save them.");
                buttons(ui, |ui| {
                    if ui.add(primary(ui, "Save")).clicked() {
                        choice = Choice::Save(next.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Choice::Close;
                    }
                    if ui.button("Don't save").clicked() {
                        choice = Choice::Discard(next.clone());
                    }
                });
            }
            Dialog::Signed(edit) => {
                heading(ui, "This document is digitally signed");
                ui.label("Any change makes the existing certificate signature invalid. To keep the signed version, save your changes under another name.");
                buttons(ui, |ui| {
                    if ui.add(primary(ui, "Edit anyway")).clicked() {
                        choice = Choice::ApplySigned(edit.take());
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
            Dialog::Encrypted { kind, next } => {
                heading(ui, "The password will be removed");
                ui.label("This document, or a file added to it, was protected with a password. It can only be saved without one, so anybody who gets the saved file can open it.");
                // Copies ask for a name anyway, and so does a document without a file.
                let replace = *kind == SaveKind::Save && app.doc.as_ref().is_some_and(|d| d.session.path.is_some());
                buttons(ui, |ui| {
                    if ui.add(primary(ui, "Save a copy…")).clicked() {
                        let kind = if *kind == SaveKind::Save { SaveKind::SaveAs } else { kind.clone() };
                        choice = Choice::SaveNow { kind, next: next.clone() };
                    }
                    if replace && ui.button("Replace original").clicked() {
                        choice = Choice::SaveNow { kind: SaveKind::Save, next: next.clone() };
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
            Dialog::Changed(next) => {
                heading(ui, "The file has changed");
                ui.label("Another program has changed this file since you opened it. Replacing it would lose those changes.");
                buttons(ui, |ui| {
                    if ui.add(primary(ui, "Save a copy…")).clicked() {
                        choice = Choice::SaveNow { kind: SaveKind::SaveAs, next: next.clone() };
                    }
                    if ui.button("Replace the file").clicked() {
                        choice = Choice::SaveNow { kind: SaveKind::Replace, next: next.clone() };
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
            Dialog::Combine(files) => {
                heading(ui, "Combine files");
                ui.label("The files are joined from top to bottom into a new document.");
                ui.add_space(6.0);
                combine_list(ui, files);
                if ui.button("Add files…").clicked()
                    && let Some(more) = dialog(None).add_filter("PDF files", &["pdf"]).pick_files()
                {
                    files.extend(more);
                }
                buttons(ui, |ui| {
                    if ui.add_enabled(files.len() > 1, primary(ui, "Combine")).clicked() {
                        choice = Choice::Combine(files.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
            Dialog::OpenLink(url) => {
                heading(ui, "Open this link?");
                ui.label(if url.to_ascii_lowercase().starts_with("mailto:") {
                    "The document wants to start an e-mail to:"
                } else {
                    "The document links to this web address. Open it only if you trust it."
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(url.as_str()).monospace()).wrap_mode(egui::TextWrapMode::Wrap));
                });
                buttons(ui, |ui| {
                    if ui.add(primary(ui, "Open")).clicked() {
                        choice = Choice::Browse(url.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
            Dialog::About => {
                heading(ui, crate::app::APP_NAME);
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.label("Pages are displayed with PDFium, the open-source engine used in Chromium.");
                buttons(ui, |ui| {
                    if ui.button("Close").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
            Dialog::Shortcuts => {
                heading(ui, "Keyboard shortcuts");
                let c = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
                egui::Grid::new("keys").num_columns(2).spacing(vec2(28.0, 5.0)).show(ui, |ui| {
                    for (k, what) in [
                        (format!("{c}+O, {c}+S, {c}+Shift+S"), "Open, save, save as"),
                        (format!("{c}+Z, {c}+Shift+Z or {c}+Y"), "Undo, redo"),
                        (format!("{c}+P"), "Print"),
                        (format!("{c}+F, then Enter"), "Find, next match"),
                        (format!("{c}+C"), "Copy selected text"),
                        (format!("{c}+wheel, {c}+Plus, {c}+Minus"), "Zoom"),
                        (format!("{c}+0, {c}+1, {c}+2"), "Fit page, actual size, fit width"),
                        ("Page Up/Down, Home, End".into(), "Move through the document"),
                        ("Tab, Shift+Tab".into(), "Next, previous form field"),
                        ("Delete".into(), "Delete the selected comment or shape"),
                        ("Esc".into(), "Finish typing, clear selection, Select tool"),
                    ] {
                        ui.strong(k);
                        ui.label(what);
                        ui.end_row();
                    }
                });
                buttons(ui, |ui| {
                    if ui.button("Close").clicked() {
                        choice = Choice::Close;
                    }
                });
            }
        }
    });
    if matches!(choice, Choice::Keep) && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        choice = Choice::Close;
    }
    if matches!(choice, Choice::Keep)
        && resp.backdrop_response.clicked()
        && matches!(dlg, Dialog::About | Dialog::Shortcuts)
    {
        choice = Choice::Close;
    }
    match choice {
        Choice::Keep => app.dialog = Some(dlg),
        Choice::Close => {}
        Choice::Save(next) => app.after.push(crate::app::After::Save(next)),
        Choice::Discard(next) => app.after.push(crate::app::After::Discard(next)),
        Choice::ApplySigned(edit) => {
            if let Some(d) = &mut app.doc {
                d.signed_ok = true;
            }
            if let Some(e) = edit {
                app.actions.push(crate::app::Action::Edit(e));
            }
        }
        Choice::SaveNow { kind, next } => {
            app.after.push(crate::app::After::SaveNow { kind, next });
        }
        Choice::Browse(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
        Choice::Combine(files) => {
            app.import = Some(crate::import::Import::start(ctx, crate::import::Purpose::Combine, files));
        }
    }
}

fn combine_list(ui: &mut Ui, files: &mut Vec<PathBuf>) {
    let (mut swap, mut remove) = (None, None);
    let n = files.len();
    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
        for (i, f) in files.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if icons::sized_button(ui, Icon::Prev, "Move up", false, i > 0, 22.0).clicked() {
                    swap = Some((i, i - 1));
                }
                if icons::sized_button(ui, Icon::Next, "Move down", false, i + 1 < n, 22.0).clicked() {
                    swap = Some((i, i + 1));
                }
                if icons::sized_button(ui, Icon::Close, "Remove from list", false, true, 22.0).clicked() {
                    remove = Some(i);
                }
                ui.add_space(6.0);
                let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.add(egui::Label::new(name).truncate()).on_hover_text(f.display().to_string());
            });
        }
    });
    if let Some((a, b)) = swap {
        files.swap(a, b);
    }
    if let Some(i) = remove {
        files.remove(i);
    }
}

fn comment(app: &mut App, ctx: &Context) {
    let Some(c) = &mut app.comment else { return };
    let (mut save, mut cancel) = (false, false);
    Modal::new(Id::unique("comment")).frame(dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(380.0);
        heading(ui, if matches!(c.target, crate::app::CommentTarget::New(_)) { "New note" } else { "Comment" });
        let r = ui.add(egui::TextEdit::multiline(&mut c.text).desired_rows(6).desired_width(f32::INFINITY).hint_text("Write a comment"));
        if !c.focused {
            r.request_focus();
            c.focused = true;
        }
        save = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        buttons(ui, |ui| {
            save |= ui.add(primary(ui, "Save")).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    // Unchanged text can be dismissed with Escape; written text needs a decision.
    if c.text == c.original && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        cancel = true;
    }
    if cancel {
        app.comment = None;
    } else if save {
        app.commit_comment(ctx);
    }
}

fn sign_pad(app: &mut App, ctx: &Context) {
    let Some(mut pad) = app.sign_pad.take() else { return };
    let (mut done, mut cancel, mut pick) = (false, false, false);
    Modal::new(Id::unique("sign")).frame(dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(520.0);
        heading(ui, "Your signature");
        ui.label("Draw with the mouse, pen or finger.");
        ui.add_space(4.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(520.0, 180.0), Sense::drag());
        let p = ui.painter_at(rect);
        p.rect(rect, 6.0, Color32::WHITE, Stroke::new(1.0, Color32::from_gray(170)), StrokeKind::Inside);
        p.hline(rect.x_range().shrink(24.0), rect.max.y - 44.0, Stroke::new(1.0, Color32::from_gray(205)));
        if resp.drag_started()
            && let Some(o) = ui.input(|i| i.pointer.press_origin())
        {
            pad.strokes.push(vec![o - rect.min.to_vec2()]);
        }
        if resp.dragged()
            && let Some(s) = pad.strokes.last_mut()
        {
            let moved: Vec<egui::Pos2> = ui.input(|i| {
                let it = i.events.iter();
                it.filter_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None }).collect()
            });
            for q in moved {
                let q = rect.clamp(q) - rect.min.to_vec2();
                if s.last().is_none_or(|l| l.distance(q) > 0.8) {
                    s.push(q);
                }
            }
        }
        let c = Color32::from_rgb(pad.color[0], pad.color[1], pad.color[2]);
        for s in &pad.strokes {
            stroke_path(&p, s.iter().map(|q| *q + rect.min.to_vec2()).collect(), Stroke::new(3.0, c));
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (col, name) in [([17, 24, 39], "Black"), ([30, 64, 175], "Blue")] {
                ui.radio_value(&mut pad.color, col, name);
            }
            if ui.add_enabled(!pad.strokes.is_empty(), egui::Button::new("Clear")).clicked() {
                pad.strokes.clear();
            }
            pick = ui.button("Use a picture…").clicked();
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new("This places a picture of your signature on the page. It is not a certificate-based digital signature and does not prove who signed. It is forgotten when you quit.")
                .weak()
                .small(),
        );
        buttons(ui, |ui| {
            done = ui.add_enabled(!pad.strokes.is_empty(), primary(ui, "Use signature")).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    cancel |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if pick {
        if let Some(path) = dialog(None).add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_file() {
            let kept = app.image.take();
            app.load_image(ctx, &path);
            if let Some(s) = std::mem::replace(&mut app.image, kept) {
                app.signature = Some(s);
                app.tool = Tool::Sign;
                return;
            }
        }
        app.sign_pad = Some(pad);
    } else if done {
        match normalise_strokes(&pad.strokes) {
            Some((strokes, aspect)) => {
                app.signature = Some(Stamp::Signature { strokes, aspect, color: pad.color });
                app.tool = Tool::Sign;
            }
            None => app.sign_pad = Some(SignPad { strokes: vec![], ..pad }),
        }
    } else if cancel {
        if app.signature.is_none() {
            app.tool = Tool::Select;
        }
    } else {
        app.sign_pad = Some(pad);
    }
}

fn importing(app: &mut App, ctx: &Context) {
    let Some(imp) = &mut app.import else { return };
    let name = imp.file_name();
    let (mut submit, mut cancel) = (false, false);
    Modal::new(Id::unique("import")).frame(dialog_frame(ctx)).show(ctx, |ui| {
        ui.set_width(360.0);
        if let Some((text, wrong)) = imp.password_prompt() {
            heading(ui, "Password needed");
            ui.label(format!("{name} is protected with a password."));
            if wrong {
                ui.colored_label(ui.visuals().error_fg_color, "That password is not right. Try again.");
            }
            ui.add_space(4.0);
            let r = ui.add(egui::TextEdit::singleline(text).password(true).desired_width(f32::INFINITY));
            submit = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !submit && ui.memory(|m| m.focused().is_none()) {
                r.request_focus();
            }
            buttons(ui, |ui| {
                submit |= ui.add(primary(ui, "Open")).clicked();
                cancel = ui.button("Cancel").clicked();
            });
            cancel |= ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        } else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add(egui::Label::new(format!("Opening {name}…")).truncate());
            });
            buttons(ui, |ui| cancel = ui.button("Cancel").clicked());
        }
    });
    if submit {
        imp.submit_password(ctx);
    } else if cancel {
        app.import = None;
    }
}

fn toasts(app: &mut App, ctx: &Context) {
    let now = ctx.input(|i| i.time);
    app.toasts.retain(|t| t.until > now);
    if app.toasts.is_empty() {
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    let mut closed = None;
    egui::Area::new(Id::unique("toasts")).order(egui::Order::Tooltip).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -20.0)).show(ctx, |ui| {
        for (i, t) in app.toasts.iter().enumerate() {
            let fill = if t.error { Color32::from_rgb(153, 27, 27) } else { Color32::from_rgb(31, 41, 55) };
            egui::Frame::new().fill(fill).corner_radius(8).inner_margin(egui::Margin::symmetric(14, 9)).show(ui, |ui| {
                ui.set_max_width(520.0);
                let label = egui::Label::new(RichText::new(&t.text).color(Color32::WHITE)).sense(Sense::click());
                if ui.add(label).on_hover_text("Click to dismiss").clicked() {
                    closed = Some(i);
                }
            });
        }
    });
    if let Some(i) = closed {
        app.toasts.remove(i);
    }
}
