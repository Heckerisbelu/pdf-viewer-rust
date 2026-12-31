//! Application state, commands, and everything that can change or lose a document.
//! Drawing lives in `bars`, `canvas`, `panels` and `dialogs`; those push `Action`s
//! that run here once the frame is drawn.

use crate::doc::{Doc, Edit, Impact};
use crate::import::{Import, Purpose, Step};
use crate::logic::{ZoomMode, zoom_step};
use crate::session::{READ_ONLY, Session, write_atomic};
use crate::settings::{Settings, Theme};
use crate::tools::{Styles, Tool};
use eframe::egui::{self, ColorImage, Key, KeyboardShortcut, Modifiers, TextureHandle, TextureOptions, vec2};
use pdf_core::{Editor, FieldValue, NewAnnot, ObjId, Pt, Rect, Rgb};
use pdf_render::{Reply, Request, Worker};
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "PDFViewer";

pub const fn cmd(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND, key)
}
pub const fn cmd_shift(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), key)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Pages,
    Bookmarks,
    Comments,
    Search,
}

/// What to do once unsaved changes are dealt with.
#[derive(Clone, Debug, PartialEq)]
pub enum Next {
    New,
    Open(Option<PathBuf>),
    /// Join these files; without any, ask which.
    Combine(Vec<PathBuf>),
    Close,
    Quit,
}

pub enum Action {
    /// Asks about unsaved changes first.
    Leave(Next),
    Save,
    SaveAs,
    SaveFlattened,
    Print,
    Edit(Edit),
    Undo,
    Redo,
    Copy,
    Find,
    SetTool(Tool),
    Zoom(ZoomMode),
    ZoomTo(f32),
    ZoomStep(bool),
    GoTo(usize),
    ShowHit(usize),
    InsertFiles { at: usize },
    Extract(Vec<usize>),
    CommitBox,
    CommitField { next: Option<bool> },
    MarkSelection(Tool),
    PickImage,
    OpenFiles(Vec<PathBuf>),
    /// Opens the selected annotation's text for editing.
    EditSelected,
}

/// The ways to write the document to disk.
#[derive(Clone, Debug, PartialEq)]
pub enum SaveKind {
    Save,
    /// The same, although another program has changed the file.
    Replace,
    SaveAs,
    Flattened,
    /// Only these pages.
    Extract(Vec<usize>),
}

/// Choices made in a dialog; run with the window handle at hand.
pub enum After {
    Save(Next),
    Discard(Next),
    /// What the save had to ask about is settled.
    SaveNow { kind: SaveKind, next: Option<Next> },
}

pub enum Dialog {
    Unsaved(Next),
    Signed(Option<Edit>),
    /// The saved file will have no password.
    Encrypted { kind: SaveKind, next: Option<Next> },
    /// Another program has written the file since it was opened.
    Changed(Option<Next>),
    Combine(Vec<PathBuf>),
    /// A web link was clicked.
    OpenLink(String),
    About,
    Shortcuts,
}

/// Comment being written: a new note at a point, or an existing annotation's text.
pub struct CommentEdit {
    pub page: usize,
    pub target: CommentTarget,
    pub text: String,
    pub original: String,
    pub focused: bool,
}

pub enum CommentTarget {
    New(Pt),
    Existing(ObjId),
}

/// Something waiting to be placed with a click.
#[derive(Clone)]
pub enum Stamp {
    Image { data: Vec<u8>, aspect: f32, tex: TextureHandle },
    Signature { strokes: Vec<Vec<Pt>>, aspect: f32, color: Rgb },
}

impl Stamp {
    pub fn aspect(&self) -> f32 {
        match self {
            Stamp::Image { aspect, .. } | Stamp::Signature { aspect, .. } => aspect.clamp(0.02, 50.0),
        }
    }
    pub fn annot(&self, rect: Rect) -> NewAnnot {
        match self {
            Stamp::Image { data, .. } => NewAnnot::Image { rect, data: data.clone() },
            Stamp::Signature { strokes, color, .. } => {
                NewAnnot::Signature { rect, strokes: strokes.clone(), color: *color, width: 1.6 }
            }
        }
    }
}

pub struct SignPad {
    pub strokes: Vec<Vec<egui::Pos2>>,
    pub color: Rgb,
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub until: f64,
}

pub struct Shot {
    pub path: PathBuf,
    pub quiet_frames: u32,
    pub taken: bool,
    /// Apply PDFVIEWER_STAGE before the picture is taken.
    #[cfg(debug_assertions)]
    pub stage: bool,
}

pub struct App {
    pub doc: Option<Doc>,
    pub worker: Worker,
    pub settings: Settings,
    #[cfg(windows)]
    title_bar_dark: Option<bool>,
    pub actions: Vec<Action>,
    pub after: Vec<After>,
    pub tool: Tool,
    pub styles: Styles,
    pub panel: Panel,
    pub panel_open: bool,
    pub page_box: String,
    pub dialog: Option<Dialog>,
    pub comment: Option<CommentEdit>,
    pub sign_pad: Option<SignPad>,
    /// Last signature, for this session only; never written to disk.
    pub signature: Option<Stamp>,
    pub image: Option<Stamp>,
    pub import: Option<Import>,
    /// A document on its way to the printer.
    pub printing: Option<crate::printing::Printing>,
    pub toasts: Vec<Toast>,
    pub focus_search: bool,
    pub shot: Option<Shot>,
    /// An input method is composing text in the widget with this id.
    composing: Option<egui::Id>,
    quit_allowed: bool,
    last_title: String,
}

impl App {
    pub fn new(ctx: &egui::Context, file: Option<PathBuf>, settings: Settings) -> Self {
        let wake = ctx.clone();
        crate::theme::install(ctx, settings.theme);
        let mut app = Self {
            doc: None,
            worker: Worker::spawn(Box::new(move || wake.request_repaint())),
            settings,
            #[cfg(windows)]
            title_bar_dark: None,
            actions: vec![],
            after: vec![],
            tool: Tool::Select,
            styles: Styles::default(),
            panel: Panel::Pages,
            panel_open: true,
            page_box: String::new(),
            dialog: None,
            comment: None,
            sign_pad: None,
            signature: None,
            image: None,
            import: None,
            printing: None,
            toasts: vec![],
            focus_search: false,
            shot: None,
            composing: None,
            quit_allowed: false,
            last_title: String::new(),
        };
        if let Some(f) = file {
            app.import = Some(Import::start(ctx, Purpose::Open, vec![f]));
        }
        app
    }

    pub fn set_theme(&mut self, ctx: &egui::Context, theme: Theme) {
        self.settings.theme = theme;
        self.settings.save();
        crate::theme::install(ctx, theme);
    }

    pub fn toast(&mut self, ctx: &egui::Context, text: impl Into<String>, error: bool) {
        let text = text.into();
        self.toasts.retain(|t| t.text != text);
        let secs = if error { 9.0 } else { 4.0 };
        self.toasts.push(Toast { text, error, until: ctx.input(|i| i.time) + secs });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    /// One frame. `frame` is absent in headless tests.
    pub fn frame(&mut self, ui: &mut egui::Ui, frame: Option<&eframe::Frame>) {
        let ctx = ui.ctx().clone();
        self.receive(&ctx);
        self.poll_import(&ctx);
        self.poll_printing(&ctx);
        self.shortcuts(&ctx);

        crate::bars::top(self, ui);
        if self.doc.is_some() {
            crate::panels::left(self, ui);
            crate::canvas::show(self, ui);
        } else {
            crate::bars::welcome(self, ui);
        }
        crate::dialogs::show(self, &ctx);
        self.handle_drops(&ctx);
        self.handle_close(&ctx);

        for a in std::mem::take(&mut self.after) {
            self.run_after(&ctx, frame, a);
        }
        // Actions may queue follow-ups; those run in the same frame.
        let mut rounds = 0;
        while !self.actions.is_empty() && rounds < 8 {
            for a in std::mem::take(&mut self.actions) {
                self.run(&ctx, frame, a);
            }
            rounds += 1;
            ctx.request_repaint();
        }
        self.update_title(&ctx);
        self.screenshot(&ctx);
    }

    /// While an input method composes a word, the keys that steer it (Enter, Escape, arrows,
    /// digits) must not also act on the window. Systems usually hold them back; this makes sure.
    /// Runs before egui sees the input, since Escape would take the focus away.
    pub fn guard_composition(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let focused = ctx.memory(|m| m.focused());
        // Without its text field a composition is over, even if nothing said so.
        let before = self.composing.is_some() && self.composing == focused;
        let (mut now, mut any) = (before, before);
        for e in &input.events {
            match e {
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => now = !text.is_empty(),
                egui::Event::Ime(egui::ImeEvent::Commit(_)) => (now, any) = (false, true),
                _ => {}
            }
            any |= now;
        }
        if any {
            input.events.retain(|e| !matches!(e, egui::Event::Key { pressed: true, .. }));
        }
        self.composing = focused.filter(|_| now);
    }

    pub fn is_composing(&self) -> bool {
        self.composing.is_some()
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let mut errors = vec![];
        for reply in self.worker.poll() {
            let Some(d) = &mut self.doc else { continue };
            let current = d.session.rev;
            match reply {
                Reply::Page { rev, page, scale, thumbnail, width, height, rgba } if rev == current => {
                    if width == 0 || height == 0 || rgba.len() != width * height * 4 {
                        continue;
                    }
                    let image = ColorImage::from_rgba_premultiplied([width, height], &rgba);
                    let name = format!("page {page} {thumbnail}");
                    let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
                    d.broken.remove(&page);
                    let tex = crate::doc::Tex { handle, px: [width, height], scale, rev };
                    if thumbnail {
                        d.pending_thumb.remove(&page);
                        d.thumbs.insert(page, tex);
                    } else {
                        if d.pending_page.get(&page) == Some(&scale) {
                            d.pending_page.remove(&page);
                        }
                        d.ghosts.retain(|g| g.0 != page);
                        d.line_ghost.take_if(|g| g.0 == page);
                        d.field_ghosts.retain(|_, g| g.0 != page);
                        d.tex.insert(page, tex);
                    }
                }
                Reply::Detail { rev, page, scale, area, rgba } if rev == current => {
                    d.pending_detail.remove(&page);
                    let image = ColorImage::from_rgba_premultiplied([area.width, area.height], &rgba);
                    let handle = ctx.load_texture(format!("detail {page}"), image, TextureOptions::LINEAR);
                    d.details.insert(page, crate::doc::Detail { handle, scale, area, rev });
                }
                Reply::Text { rev, page, text } if rev == current => {
                    d.pending_text.remove(&page);
                    d.texts.insert(page, text);
                }
                Reply::Search { rev, query, hits } if rev == current => {
                    if query == d.search.query.trim() {
                        d.search.page_hits = hits;
                        d.merge_hits(&query);
                        d.search.done = Some(query);
                        let here = d.current_page();
                        let first = d.search.hits.iter().position(|h| h.page >= here).unwrap_or(0);
                        if std::mem::take(&mut d.search.jump) {
                            d.search.current = first;
                            if !d.search.hits.is_empty() {
                                self.actions.push(Action::ShowHit(first));
                            }
                        }
                    }
                }
                Reply::Outline { rev, items } if rev == current => d.outline = Some(items),
                Reply::Error { rev, page, message } if rev == current => {
                    // A page that was broken before the last edit was reported then.
                    if page.is_none_or(|p| d.broken.insert(p)) {
                        errors.push(message);
                    }
                    if let Some(p) = page {
                        d.pending_page.remove(&p);
                        d.pending_thumb.remove(&p);
                    }
                }
                _ => {}
            }
        }
        for m in errors {
            self.toast(ctx, m, true);
        }
    }

    fn poll_import(&mut self, ctx: &egui::Context) {
        let Some(import) = &mut self.import else { return };
        match import.poll(ctx) {
            Step::Busy | Step::Ask => {}
            Step::Failed(path, message) => {
                self.import = None;
                self.settings.recent.retain(|r| *r != path || path.exists());
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toast(ctx, format!("{name}: {message}"), true);
            }
            Step::Finished(purpose, mut sessions) => {
                self.import = None;
                match purpose {
                    Purpose::Open => {
                        if let Some(s) = sessions.pop() {
                            if let Some(p) = &s.path {
                                self.settings.add_recent(p);
                                self.settings.save();
                            }
                            let read_only = s.read_only;
                            self.show_doc(s);
                            if read_only {
                                self.toast(ctx, READ_ONLY, false);
                            }
                        }
                    }
                    Purpose::Insert { at } => {
                        // Its pages lose their protection as well, so saving has to say so.
                        if let Some(d) = &mut self.doc {
                            d.session.was_encrypted |= sessions.iter().any(|s| s.was_encrypted);
                        }
                        let docs = sessions.into_iter().map(|s| s.editor).collect();
                        self.actions.push(Action::Edit(Edit::Insert { at, docs }));
                    }
                    Purpose::Combine => {
                        let encrypted = sessions.iter().any(|s| s.was_encrypted);
                        let mut it = sessions.into_iter();
                        let Some(first) = it.next() else { return };
                        let mut all = first.editor;
                        let joined = it
                            .try_for_each(|s| {
                                let at = all.page_count();
                                all.insert_document(at, &s.editor).map(drop)
                            })
                            .and_then(|()| Session::unsaved(all));
                        match joined {
                            Ok(mut s) => {
                                s.was_encrypted = encrypted;
                                self.show_doc(s);
                            }
                            Err(e) => self.toast(ctx, format!("Could not combine the files: {e:#}"), true),
                        }
                    }
                }
            }
        }
    }

    fn show_doc(&mut self, session: Session) {
        self.doc = Some(Doc::new(session, &self.worker));
        self.comment = None;
        self.image = None;
        self.tool = Tool::Select;
    }

    fn close_doc(&mut self) {
        self.doc = None;
        self.comment = None;
        self.tool = Tool::Select;
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() || self.import.is_some() || self.sign_pad.is_some() || self.comment.is_some() {
            return;
        }
        let typing = ctx.text_edit_focused();
        let mut out = vec![];
        ctx.input_mut(|i| {
            let mut on = |s: KeyboardShortcut, a: Action| {
                if i.consume_shortcut(&s) {
                    out.push(a);
                }
            };
            on(cmd_shift(Key::S), Action::SaveAs);
            on(cmd(Key::S), Action::Save);
            on(cmd(Key::O), Action::Leave(Next::Open(None)));
            on(cmd(Key::N), Action::Leave(Next::New));
            on(cmd(Key::W), Action::Leave(Next::Close));
            on(cmd(Key::F), Action::Find);
            on(cmd(Key::P), Action::Print);
            if !typing {
                on(cmd_shift(Key::Z), Action::Redo);
                on(cmd(Key::Z), Action::Undo);
                on(cmd(Key::Y), Action::Redo);
            }
            on(cmd(Key::Plus), Action::ZoomStep(true));
            on(cmd(Key::Equals), Action::ZoomStep(true));
            on(cmd(Key::Minus), Action::ZoomStep(false));
            on(cmd(Key::Num0), Action::Zoom(ZoomMode::FitPage));
            on(cmd(Key::Num1), Action::ZoomTo(crate::logic::ZOOM_100));
            on(cmd(Key::Num2), Action::Zoom(ZoomMode::FitWidth));
        });
        self.actions.append(&mut out);
        // With a text box open, keys belong to it even when it is out of view.
        if typing || self.doc.as_ref().is_none_or(|d| d.box_edit.is_some()) || egui::Popup::is_any_open(ctx) {
            return;
        }
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
            self.actions.push(Action::Copy);
        }
        let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        let Some(d) = &mut self.doc else { return };
        let (page, last) = (d.current_page(), d.page_count().saturating_sub(1));
        let screen = d.view.viewport.y * 0.9;
        let mut scroll = 0.0;
        if pressed(Key::PageDown) {
            scroll = screen;
        }
        if pressed(Key::PageUp) {
            scroll = -screen;
        }
        if d.field.is_none() {
            if pressed(Key::ArrowDown) {
                scroll = 60.0;
            }
            if pressed(Key::ArrowUp) {
                scroll = -60.0;
            }
            if pressed(Key::ArrowRight) {
                self.actions.push(Action::GoTo((page + 1).min(last)));
            }
            if pressed(Key::ArrowLeft) {
                self.actions.push(Action::GoTo(page.saturating_sub(1)));
            }
        }
        if scroll != 0.0 {
            d.view.jump = Some(d.view.clamp(d.view.offset + vec2(0.0, scroll)));
        }
        if pressed(Key::Home) {
            self.actions.push(Action::GoTo(0));
        }
        if pressed(Key::End) {
            d.view.jump = Some(d.view.clamp(vec2(d.view.offset.x, f32::MAX)));
        }
        if let Some((page, id)) = d.selected
            && (pressed(Key::Delete) || pressed(Key::Backspace))
        {
            self.actions.push(Action::Edit(Edit::DeleteAnnot { page, id }));
        }
        if pressed(Key::Escape) {
            if d.selected.is_none() && d.text_sel.is_empty() {
                self.actions.push(Action::SetTool(Tool::Select));
            }
            d.selected = None;
            d.text_sel.clear();
            d.field = None;
            self.tool = if self.image.take().is_some() { Tool::Select } else { self.tool };
        }
    }

    fn handle_drops(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        {
            crate::mac_open::set_unsaved(self.has_unsaved());
            if crate::mac_open::take_quit() {
                self.actions.push(Action::Leave(Next::Quit));
            }
        }
        #[cfg(target_os = "macos")]
        if self.import.is_none() && self.dialog.is_none() {
            // A file given as an argument may be announced this way as well.
            let open = self.doc.as_ref().and_then(|d| d.session.path.clone());
            let files: Vec<PathBuf> = crate::mac_open::take().into_iter().filter(|f| Some(f) != open.as_ref()).collect();
            if !files.is_empty() {
                self.actions.push(Action::OpenFiles(files));
            }
        }
        let files: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        if !files.is_empty() && self.dialog.is_none() && self.import.is_none() {
            self.actions.push(Action::OpenFiles(files));
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.quit_allowed {
            if self.has_unsaved() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.actions.push(Action::Leave(Next::Quit));
            } else {
                self.quit_allowed = true;
            }
        }
    }

    /// Includes text still being typed on the page.
    pub fn has_unsaved(&self) -> bool {
        self.comment.as_ref().is_some_and(|c| c.text != c.original)
            || self.doc.as_ref().is_some_and(|d| {
                d.session.is_dirty()
                    || d.box_edit.as_ref().is_some_and(|b| b.text != b.original)
                    || d.field.as_ref().is_some_and(|f| f.text != f.original)
            })
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let title = match &self.doc {
            Some(d) => format!("{}{} - {APP_NAME}", if d.session.is_dirty() { "* " } else { "" }, doc_name(d)),
            None => APP_NAME.to_owned(),
        };
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
    }

    pub fn run(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, action: Action) {
        match action {
            Action::Leave(next) => {
                if self.import.is_some() {
                    return;
                }
                if self.has_unsaved() {
                    self.dialog = Some(Dialog::Unsaved(next));
                } else {
                    self.proceed(ctx, frame, next);
                }
            }
            Action::Save => self.save(ctx, frame, SaveKind::Save, None),
            Action::SaveAs => self.save(ctx, frame, SaveKind::SaveAs, None),
            Action::SaveFlattened => self.save(ctx, frame, SaveKind::Flattened, None),
            Action::Print => self.print(ctx, frame),
            Action::Edit(e) => {
                // Text still being typed belongs to a page that the edit may move or remove.
                let typing = self.doc.as_ref().and_then(|d| d.field.as_ref()).is_some_and(|f| f.is_text);
                if self.commit_box(ctx) && (!typing || self.commit_field(ctx, None)) {
                    self.edit(ctx, e);
                }
            }
            Action::Undo => self.undo_redo(ctx, false),
            Action::Redo => self.undo_redo(ctx, true),
            Action::Copy => {
                if let Some(d) = &self.doc {
                    let text = d.selected_text();
                    if !text.is_empty() {
                        ctx.copy_text(text);
                        self.toast(ctx, "Copied", false);
                    }
                }
            }
            Action::Find => {
                self.panel = Panel::Search;
                self.panel_open = true;
                self.focus_search = true;
            }
            Action::SetTool(t) => self.set_tool(ctx, t),
            Action::Zoom(mode) => {
                if let Some(d) = &mut self.doc {
                    d.view.mode = mode;
                }
            }
            Action::ZoomTo(z) => {
                if let Some(d) = &mut self.doc {
                    d.view.set_zoom(z, None);
                }
            }
            Action::ZoomStep(up) => {
                if let Some(d) = &mut self.doc {
                    d.view.set_zoom(zoom_step(d.view.zoom, up), None);
                }
            }
            Action::GoTo(p) => {
                if let Some(d) = &mut self.doc {
                    d.go_to_page(p);
                }
            }
            Action::ShowHit(i) => {
                if let Some(d) = &mut self.doc
                    && let Some(h) = d.search.hits.get(i).cloned()
                {
                    d.search.current = i;
                    if let Some(r) = h.rects.first() {
                        d.reveal(h.page, *r);
                    }
                }
            }
            Action::InsertFiles { at } => {
                if let Some(files) = dialog(frame).add_filter("PDF files", &["pdf"]).pick_files()
                    && !files.is_empty()
                {
                    self.import = Some(Import::start(ctx, Purpose::Insert { at }, files));
                }
            }
            Action::Extract(pages) => self.save(ctx, frame, SaveKind::Extract(pages), None),
            Action::CommitBox => {
                self.commit_box(ctx);
            }
            Action::CommitField { next } => {
                self.commit_field(ctx, next);
            }
            Action::MarkSelection(t) => self.mark_selection(ctx, t),
            Action::PickImage => {
                if let Some(p) = dialog(frame).add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_file() {
                    self.load_image(ctx, &p);
                } else if self.image.is_none() {
                    self.tool = Tool::Select;
                }
            }
            Action::OpenFiles(files) => self.open_dropped(ctx, files),
            Action::EditSelected => crate::canvas::open_selected(self),
        }
    }

    fn open_dropped(&mut self, ctx: &egui::Context, files: Vec<PathBuf>) {
        let has_ext = |p: &Path, list: &[&str]| {
            p.extension().is_some_and(|e| list.iter().any(|x| e.eq_ignore_ascii_case(x)))
        };
        let pdfs: Vec<PathBuf> = files.iter().filter(|p| has_ext(p, &["pdf"])).cloned().collect();
        match (pdfs.len(), files.first()) {
            (0, Some(p)) if self.doc.is_some() && has_ext(p, &["png", "jpg", "jpeg"]) => {
                let p = p.clone();
                self.load_image(ctx, &p);
            }
            (0, _) => self.toast(ctx, "Drop PDF files here, or a PNG or JPEG picture onto an open document.", true),
            (1, _) => self.actions.push(Action::Leave(Next::Open(pdfs.into_iter().next()))),
            _ => self.actions.push(Action::Leave(Next::Combine(pdfs))),
        }
    }

    pub fn load_image(&mut self, ctx: &egui::Context, path: &Path) {
        let loaded = std::fs::read(path).map_err(|e| e.to_string()).and_then(|data| {
            let img = decode_upright(&data).map_err(|e| e.to_string())?;
            Ok((data, img))
        });
        match loaded {
            Ok((data, img)) => {
                let aspect = img.width() as f32 / img.height().max(1) as f32;
                let small = img.thumbnail(512, 512).to_rgba8();
                let size = [small.width() as usize, small.height() as usize];
                let pic = ColorImage::from_rgba_unmultiplied(size, small.as_raw());
                let tex = ctx.load_texture("stamp", pic, TextureOptions::LINEAR);
                self.image = Some(Stamp::Image { data, aspect, tex });
                self.tool = Tool::Image;
            }
            Err(e) => {
                self.toast(ctx, format!("Could not read this picture: {e}"), true);
                if self.image.is_none() {
                    self.tool = Tool::Select;
                }
            }
        }
    }

    fn set_tool(&mut self, ctx: &egui::Context, tool: Tool) {
        if self.doc.is_none() || !self.commit_box(ctx) || !self.commit_field(ctx, None) {
            return;
        }
        let read_only = self.doc.as_ref().is_some_and(|d| d.session.read_only);
        if read_only && !matches!(tool, Tool::Select | Tool::Hand) {
            self.toast(ctx, READ_ONLY, true);
            return;
        }
        self.tool = tool;
        if let Some(d) = &mut self.doc {
            d.selected = None;
        }
        match tool {
            Tool::Image => self.actions.push(Action::PickImage),
            Tool::Sign if self.signature.is_none() => {
                self.sign_pad = Some(SignPad { strokes: vec![], color: [17, 24, 39] });
            }
            t if t.markup().is_some() => self.mark_selection(ctx, t),
            _ => {}
        }
        if tool != Tool::Image {
            self.image = None;
        }
    }

    fn mark_selection(&mut self, ctx: &egui::Context, tool: Tool) {
        let (Some(kind), Some(d)) = (tool.markup(), &mut self.doc) else { return };
        let color = self.styles.get(tool).color;
        let list: Vec<(usize, NewAnnot)> = d
            .text_sel
            .iter()
            .filter(|s| !s.1.rects.is_empty())
            .map(|(p, s)| (*p, NewAnnot::Markup { kind, rects: s.rects.clone(), color, contents: String::new() }))
            .collect();
        if !list.is_empty() && self.edit(ctx, Edit::Add(list))
            && let Some(d) = &mut self.doc
        {
            d.text_sel.clear();
        }
    }

    /// False (and a warning shown) if the document is digitally signed and the user
    /// has not yet agreed to invalidate that.
    pub fn may_edit(&mut self) -> bool {
        match &self.doc {
            Some(d) if d.session.read_only => false,
            Some(d) if d.signed && !d.signed_ok => {
                if self.dialog.is_none() {
                    self.dialog = Some(Dialog::Signed(None));
                }
                false
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Runs an undoable edit. On failure nothing changed and a message is shown.
    pub fn edit(&mut self, ctx: &egui::Context, edit: Edit) -> bool {
        let Some(d) = &mut self.doc else { return false };
        if d.session.read_only {
            self.toast(ctx, READ_ONLY, true);
            return false;
        }
        if d.signed && !d.signed_ok {
            self.dialog = Some(Dialog::Signed(Some(edit)));
            return false;
        }
        let before = d.page_count();
        match d.session.edit(|e| edit.apply(e)) {
            Err(e) => {
                // The editor was reloaded, so nothing cached is out of date.
                self.toast(ctx, format!("{e:#}"), true);
                false
            }
            Ok(new_id) => {
                let after = d.session.editor.page_count();
                d.after_change(edit.impact(before, after), &self.worker);
                match edit {
                    Edit::Add(list) => {
                        let keep_tool = list.first().is_none_or(|a| {
                            !matches!(a.1, NewAnnot::Text { .. } | NewAnnot::Image { .. } | NewAnnot::Signature { .. } | NewAnnot::Note { .. })
                        });
                        if !keep_tool {
                            self.tool = Tool::Select;
                            self.image = None;
                            d.selected = list.last().map(|a| a.0).zip(new_id);
                        }
                        d.ghosts.extend(list);
                    }
                    Edit::InsertBlank { at, .. } | Edit::Insert { at, .. } => {
                        d.page_sel = (at..at + after.saturating_sub(before)).collect();
                        self.actions.push(Action::GoTo(at));
                    }
                    _ => {}
                }
                true
            }
        }
    }

    fn undo_redo(&mut self, ctx: &egui::Context, redo: bool) {
        // Text still being typed becomes its own step first, so undo removes it.
        if !self.commit_box(ctx) || !self.commit_field(ctx, None) {
            return;
        }
        let Some(d) = &mut self.doc else { return };
        if !(if redo { d.session.can_redo() } else { d.session.can_undo() }) {
            return;
        }
        let r = if redo { d.session.redo() } else { d.session.undo() };
        d.ghosts.clear();
        d.field_ghosts.clear();
        d.field = None;
        d.drag = crate::doc::Drag::None;
        match r {
            Ok(()) => d.after_change(Impact::Unknown, &self.worker),
            Err(e) => self.toast(ctx, format!("{e:#}"), true),
        }
    }

    /// Finishes the open text box. False if it could not be applied; it stays open.
    pub fn commit_box(&mut self, ctx: &egui::Context) -> bool {
        let Some(b) = self.doc.as_mut().and_then(|d| d.box_edit.take()) else { return true };
        let edit = match b.id {
            _ if b.line.is_some() && b.text == b.original => return true,
            None if let Some(line) = b.line => {
                Edit::ReplaceLine { page: b.page, line, old: b.original.clone(), new: b.text.clone() }
            }
            None if b.text.trim().is_empty() => return true,
            None => Edit::Add(vec![(
                b.page,
                NewAnnot::Text { rect: b.rect, text: b.text.clone(), size: b.size, color: b.color },
            )]),
            Some(_) if b.text == b.original => return true,
            Some(id) if b.text.trim().is_empty() => Edit::DeleteAnnot { page: b.page, id },
            Some(id) => Edit::SetText { page: b.page, id, text: b.text.clone() },
        };
        let ok = self.edit(ctx, edit);
        if let Some(d) = &mut self.doc {
            if ok {
                let band = b.live.and_then(|l| l.band).filter(|band| band.text == b.text);
                d.line_ghost = band.map(|band| (b.page, band));
            } else {
                d.box_edit = Some(crate::doc::BoxEdit { focused: false, ..b });
            }
        }
        ok
    }

    /// Finishes the active form field, then optionally moves on (`Some(true)` = back).
    pub fn commit_field(&mut self, ctx: &egui::Context, next: Option<bool>) -> bool {
        let Some(f) = self.doc.as_mut().and_then(|d| d.field.take()) else { return true };
        if f.is_text && f.text != f.original {
            let widgets = self.doc.as_mut().map(|d| d.widgets(f.page));
            let choice = widgets.is_some_and(|w| {
                w.iter().any(|w| w.id == f.id && matches!(w.kind, pdf_core::FieldKind::Choice { .. }))
            });
            let value = if choice { FieldValue::Choice(f.text.clone()) } else { FieldValue::Text(f.text.clone()) };
            if !self.edit(ctx, Edit::SetField { id: f.id, value }) {
                if let Some(d) = &mut self.doc {
                    d.field = Some(crate::doc::FieldEdit { focused: false, ..f });
                }
                return false;
            }
            if let Some(d) = &mut self.doc {
                d.field_ghosts.insert(f.id, (f.page, f.text.clone()));
            }
        }
        if let (Some(back), Some(d)) = (next, &mut self.doc)
            && let Some((page, w)) = d.neighbour_field(f.page, f.id, back)
        {
            crate::canvas::activate_field(d, page, &w);
            d.reveal(page, w.rect);
        }
        true
    }

    fn save(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, kind: SaveKind, next: Option<Next>) {
        let Some(d) = &self.doc else { return };
        if d.session.read_only {
            self.toast(ctx, READ_ONLY, true);
            return;
        }
        if d.session.was_encrypted {
            self.dialog = Some(Dialog::Encrypted { kind, next });
            return;
        }
        self.write(ctx, frame, kind, next);
    }

    fn write(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, kind: SaveKind, next: Option<Next>) {
        if kind == SaveKind::Save && self.doc.as_ref().is_some_and(|d| d.session.changed_on_disk()) {
            self.dialog = Some(Dialog::Changed(next));
            return;
        }
        let done = match kind {
            SaveKind::Save | SaveKind::Replace => self.write_doc(ctx, frame, false),
            SaveKind::SaveAs => self.write_doc(ctx, frame, true),
            SaveKind::Flattened => return self.save_flattened(ctx, frame),
            SaveKind::Extract(pages) => return self.extract(ctx, frame, &pages),
        };
        if done && let Some(n) = next {
            self.proceed(ctx, frame, n);
        }
    }

    /// Writes the document, asking for a name if it has none. True only once it is on disk.
    pub fn write_doc(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, save_as: bool) -> bool {
        if !self.commit_box(ctx) || !self.commit_field(ctx, None) || !self.commit_comment(ctx) {
            return false;
        }
        let Some(d) = &mut self.doc else { return false };
        let path = match (&d.session.path, save_as) {
            (Some(p), false) => p.clone(),
            _ => match save_dialog(frame, d, "") {
                Some(p) => p,
                None => return false,
            },
        };
        match d.session.save_to(&path) {
            Ok(()) => {
                self.settings.add_recent(&path);
                self.settings.save();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toast(ctx, format!("Saved {name}"), false);
                true
            }
            Err(e) => {
                self.toast(
                    ctx,
                    format!("{e:#}. The file may be open in another program or read-only; try Save As. Your changes are still here."),
                    true,
                );
                false
            }
        }
    }

    fn save_flattened(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>) {
        if !self.commit_box(ctx) || !self.commit_field(ctx, None) {
            return;
        }
        let Some(d) = &self.doc else { return };
        let Some(path) = save_dialog(frame, d, " (flattened)") else { return };
        if d.session.path.as_deref() == Some(path.as_path()) {
            self.toast(ctx, "Choose another name, so the editable original is kept.", true);
            return;
        }
        let result = Editor::open(&d.session.bytes).and_then(|mut e| {
            e.flatten()?;
            write_atomic(&path, &e.to_bytes()?)
        });
        self.report_copy(ctx, result, &path);
    }

    fn extract(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, pages: &[usize]) {
        if !self.commit_box(ctx) || !self.commit_field(ctx, None) {
            return;
        }
        let Some(d) = &self.doc else { return };
        let suffix = format!(" (pages {})", crate::logic::format_ranges(pages).chars().take(40).collect::<String>());
        let Some(path) = save_dialog(frame, d, &suffix) else { return };
        if d.session.path.as_deref() == Some(path.as_path()) {
            self.toast(ctx, "Choose another name, so the original document is kept.", true);
            return;
        }
        let result =
            d.session.editor.extract_pages(pages).and_then(|mut e| write_atomic(&path, &e.to_bytes()?));
        self.report_copy(ctx, result, &path);
    }

    fn report_copy(&mut self, ctx: &egui::Context, result: anyhow::Result<()>, path: &Path) {
        match result {
            Ok(()) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toast(ctx, format!("Saved {name}"), false);
            }
            Err(e) => self.toast(ctx, format!("{e:#}"), true),
        }
    }

    /// Saves the comment window's text. False if it could not be applied.
    pub fn commit_comment(&mut self, ctx: &egui::Context) -> bool {
        let Some(c) = self.comment.take() else { return true };
        let edit = match c.target {
            CommentTarget::New(_) if c.text.trim().is_empty() => return true,
            CommentTarget::Existing(_) if c.text == c.original => return true,
            CommentTarget::New(at) => {
                let color = self.styles.get(Tool::Note).color;
                Edit::Add(vec![(c.page, NewAnnot::Note { at, contents: c.text.clone(), color })])
            }
            CommentTarget::Existing(id) => Edit::SetText { page: c.page, id, text: c.text.clone() },
        };
        let ok = self.edit(ctx, edit);
        if !ok {
            self.comment = Some(c);
        }
        ok
    }

    pub fn run_after(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, a: After) {
        match a {
            After::Save(next) => self.save(ctx, frame, SaveKind::Save, Some(next)),
            After::Discard(next) => self.proceed(ctx, frame, next),
            After::SaveNow { kind, next } => self.write(ctx, frame, kind, next),
        }
    }

    pub fn proceed(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, next: Next) {
        match next {
            Next::New => match Editor::new_blank(595.0, 842.0).and_then(Session::blank) {
                Ok(s) => self.show_doc(s),
                Err(e) => self.toast(ctx, format!("{e:#}"), true),
            },
            // The current document stays until the new one has loaded.
            Next::Open(path) => {
                let path = path.or_else(|| dialog(frame).add_filter("PDF files", &["pdf"]).pick_file());
                if let Some(p) = path {
                    self.import = Some(Import::start(ctx, Purpose::Open, vec![p]));
                }
            }
            Next::Combine(files) if !files.is_empty() => self.dialog = Some(Dialog::Combine(files)),
            Next::Combine(_) => {
                if let Some(files) = dialog(frame).add_filter("PDF files", &["pdf"]).pick_files() {
                    self.dialog = Some(Dialog::Combine(files));
                }
            }
            Next::Close => self.close_doc(),
            Next::Quit => {
                self.quit_allowed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Automated check: saves a picture of the window once everything is drawn.
    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        if shot.taken {
            return;
        }
        if ctx.input(|i| i.time) > 30.0 {
            eprintln!("screenshot: the document did not finish loading");
            std::process::exit(1);
        }
        let ready = self.import.is_none()
            && self.printing.is_none()
            && self.doc.as_ref().is_none_or(|d| {
                d.pending_page.is_empty()
                    && d.pending_thumb.is_empty()
                    && !d.view.visible.is_empty()
                    && d.pending_detail.is_empty()
                    && d.view.visible.clone().all(|p| {
                        d.broken.contains(&p) || d.tex.get(&p).is_some_and(|t| t.rev == d.session.rev)
                    })
            });
        shot.quiet_frames = if ready { shot.quiet_frames + 1 } else { 0 };
        #[cfg(debug_assertions)]
        if shot.quiet_frames == 5 && std::mem::take(&mut shot.stage) {
            self.stage(ctx);
            return;
        }
        if shot.quiet_frames > 30 {
            shot.taken = true;
            let path = shot.path.clone();
            ctx.request_screenshot(move |img| {
                let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                let saved = image::save_buffer(
                    &path,
                    &bytes,
                    img.width() as u32,
                    img.height() as u32,
                    image::ExtendedColorType::Rgba8,
                );
                if let Err(e) = &saved {
                    eprintln!("screenshot: {e}");
                }
                std::process::exit(i32::from(saved.is_err()));
            });
        }
    }
}

/// Decodes a picture turned the way its EXIF data says, as the engine places it.
fn decode_upright(data: &[u8]) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?.into_decoder()?;
    let turn = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(turn);
    Ok(img)
}

#[cfg(debug_assertions)]
impl App {
    /// Puts the window in a state worth looking at, e.g. "dark,comments,select=1".
    fn stage(&mut self, ctx: &egui::Context) {
        for word in std::env::var("PDFVIEWER_STAGE").unwrap_or_default().split(',') {
            let (key, value) = word.split_once('=').unwrap_or((word, ""));
            match key {
                "dark" => crate::theme::install(ctx, Theme::Dark),
                "light" => crate::theme::install(ctx, Theme::Light),
                "comments" => self.panel = Panel::Comments,
                "bookmarks" => self.panel = Panel::Bookmarks,
                "search" => {
                    self.panel = Panel::Search;
                    if let Some(d) = &mut self.doc {
                        d.search.query = value.into();
                        self.worker.request(Request::Search { query: value.into() });
                    }
                }
                "select" => {
                    if let Some(d) = &mut self.doc {
                        d.selected = d.annots(0).get(value.parse::<usize>().unwrap_or(0)).map(|a| (0, a.id));
                    }
                }
                "tool" => {
                    let all = Tool::GROUPS.iter().flat_map(|g| g.iter());
                    self.tool = all.copied().find(|t| t.name() == value).unwrap_or(self.tool);
                }
                "zoom" => self.actions.push(Action::ZoomTo(value.parse::<f32>().unwrap_or(1.0) * crate::logic::ZOOM_100)),
                // "change=old>new" changes these words where they first occur.
                "change" => {
                    if let (Some(d), Some((old, new))) = (&mut self.doc, value.split_once('>'))
                        && let Some((line, l)) = d.lines(0).iter().enumerate().find(|l| l.1.text.contains(old))
                    {
                        let (old, new) = (l.text.clone(), l.text.replace(old, new));
                        self.edit(ctx, Edit::ReplaceLine { page: 0, line, old, new });
                    }
                }
                // The same change, but still being typed.
                "typing" => {
                    if let (Some(b), Some((old, new))) = (self.doc.as_mut().and_then(|d| d.box_edit.as_mut()), value.split_once('>')) {
                        b.text = b.text.replace(old, new);
                    }
                }
                // The first line that starts with these words.
                "line" => {
                    if let Some(d) = &mut self.doc {
                        let lines = d.lines(0);
                        self.tool = Tool::EditText;
                        let found = lines.iter().enumerate().find(|l| l.1.text.starts_with(value));
                        d.box_edit = found.map(|(i, l)| crate::canvas::line_box(0, i, l));
                    }
                }
                "page" => self.actions.push(Action::GoTo(value.parse().unwrap_or(0))),
                "sign" => self.sign_pad = Some(SignPad { strokes: vec![], color: [17, 24, 39] }),
                "unsaved" => self.dialog = Some(Dialog::Unsaved(Next::Close)),
                "signed" => self.dialog = Some(Dialog::Signed(None)),
                "changed" => self.dialog = Some(Dialog::Changed(None)),
                "link" => self.dialog = Some(Dialog::OpenLink("https://example.com/a/page?with=details".into())),
                "print" => self.actions.push(Action::Print),
                "encrypted" => self.dialog = Some(Dialog::Encrypted { kind: SaveKind::Save, next: None }),
                "keys" => self.dialog = Some(Dialog::Shortcuts),
                "combine" => {
                    let f = ["One.pdf", "A second file.pdf", "Three.pdf"].map(PathBuf::from);
                    self.dialog = Some(Dialog::Combine(f.to_vec()));
                }
                "toast" => {
                    self.toast(ctx, "Saved sample.pdf", false);
                    self.toast(ctx, "Something went wrong, and this explains what to do about it.", true);
                }
                _ => {}
            }
        }
    }
}

pub fn doc_name(d: &Doc) -> String {
    d.session
        .path
        .as_ref()
        .and_then(|p| p.file_name())
        .map_or_else(|| "Untitled.pdf".into(), |n| n.to_string_lossy().into_owned())
}

pub fn dialog(frame: Option<&eframe::Frame>) -> rfd::FileDialog {
    let d = rfd::FileDialog::new();
    match frame {
        Some(f) => d.set_parent(f),
        None => d,
    }
}

fn save_dialog(frame: Option<&eframe::Frame>, d: &Doc, suffix: &str) -> Option<PathBuf> {
    let name = doc_name(d);
    let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name);
    let mut dlg = dialog(frame).add_filter("PDF files", &["pdf"]).set_file_name(format!("{stem}{suffix}.pdf"));
    if let Some(dir) = d.session.path.as_ref().and_then(|p| p.parent()) {
        dlg = dlg.set_directory(dir);
    }
    // The system asks before replacing the name it was given, not one changed here.
    dlg.save_file().map(|p| match p.with_extension("pdf") {
        with if p.extension().is_none() && !with.exists() => with,
        _ => p,
    })
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.guard_composition(ctx, input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(windows)]
        if self.title_bar_dark != Some(ui.visuals().dark_mode) {
            self.title_bar_dark = Some(ui.visuals().dark_mode);
            crate::theme::title_bar(frame, ui.visuals().dark_mode);
        }
        self.frame(ui, Some(frame));
    }
}

/// Request text for a page once.
pub fn want_text(d: &mut Doc, worker: &Worker, page: usize) {
    if !d.texts.contains_key(&page) && d.pending_text.insert(page) {
        worker.request(Request::Text { page });
    }
}
