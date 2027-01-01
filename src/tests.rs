//! Drives the whole window without a screen: real pointer and key events in, real
//! PDF engine behind. Needs the PDFium library in `vendor/pdfium`.

use crate::app::{Action, App, Dialog, Next, Panel, SaveKind, Stamp};
use crate::doc::{Doc, Edit};
use crate::session::Session;
use crate::settings::Settings;
use crate::tools::Tool;
use eframe::egui::{
    self, Event, ImeEvent, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2, ViewportCommand, vec2,
};
use pdf_core::{AnnotKind, Editor, FieldValue, NewAnnot, Pt};
use std::path::{Path, PathBuf};

struct Robot {
    ctx: egui::Context,
    app: App,
    time: f64,
    size: Vec2,
    drops: Vec<PathBuf>,
    last: egui::FullOutput,
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// A folder of its own for one test, removed afterwards.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pdf-ui-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Robot {
    fn new(editor: Editor) -> Self {
        static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        INIT.get_or_init(|| pdf_render::init(&crate::pdfium_dirs()).expect("PDFium in vendor/pdfium"));
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, None, Settings { temporary: true, ..Default::default() });
        app.doc = Some(Doc::new(Session::blank(editor).unwrap(), &app.worker));
        let mut r = Self { ctx, app, time: 1.0, size: vec2(1200.0, 900.0), drops: vec![], last: Default::default() };
        r.settle();
        r
    }

    fn blank(pages: usize) -> Self {
        let mut e = Editor::new_blank(400.0, 500.0).unwrap();
        for i in 1..pages {
            e.insert_blank_page(i, 400.0, 500.0).unwrap();
        }
        Self::new(e)
    }

    fn step(&mut self, events: Vec<Event>) {
        self.time += 0.05;
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            max_texture_side: Some(8192),
            focused: true,
            events,
            dropped_files: self.drops.drain(..).map(|p| std::sync::Arc::new(Dropped(p)) as _).collect(),
            ..Default::default()
        };
        let app = &mut self.app;
        let ctx = self.ctx.clone();
        app.guard_composition(&ctx, &mut input);
        self.last = ctx.run_ui(input, |ui| app.frame(ui, None));
        self.last.textures_delta.clear(); // no graphics card to upload them to
    }

    /// Runs frames until every visible page shows the current revision.
    fn settle(&mut self) {
        for _ in 0..600 {
            self.step(vec![]);
            if self.app.doc.as_ref().is_none_or(|d| {
                d.pending_page.is_empty()
                    && d.pending_text.is_empty()
                    && d.pending_detail.is_empty()
                    && self.app.actions.is_empty()
                    && !d.view.visible.is_empty()
                    && d.view.visible.clone().all(|p| {
                        d.broken.contains(&p) || d.tex.get(&p).is_some_and(|t| t.rev == d.session.rev)
                    })
            }) {
                self.step(vec![]);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let d = self.doc();
        panic!("the window never finished drawing: {:?} {:?} {:?} {:?}", d.view.viewport, d.view.visible, d.view.zoom, d.pending_page);
    }

    /// Runs frames until `done` holds.
    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        for _ in 0..1000 {
            self.step(vec![]);
            if done(&self.app) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("never happened: {what}");
    }

    /// All text on screen with its place, in drawing order.
    fn labels(&self) -> Vec<(String, Rect)> {
        fn add(s: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
            match s {
                Shape::Vec(v) => v.iter().for_each(|s| add(s, clip, out)),
                Shape::Text(t) => {
                    let r = t.visual_bounding_rect();
                    if clip.intersects(r) {
                        out.push((t.galley.text().to_owned(), r));
                    }
                }
                _ => {}
            }
        }
        let mut out = vec![];
        for s in &self.last.shapes {
            add(&s.shape, s.clip_rect, &mut out);
        }
        out
    }

    #[track_caller]
    fn label(&self, text: &str) -> Pos2 {
        let all = self.labels();
        let found = all.iter().rev().find(|l| l.0 == text); // the topmost one
        found.unwrap_or_else(|| panic!("“{text}” is not on screen: {:?}", all.iter().map(|l| &l.0).collect::<Vec<_>>())).1.center()
    }

    fn sees(&self, part: &str) -> bool {
        self.labels().iter().any(|l| l.0.contains(part))
    }

    /// Clicks a button or label by its text.
    #[track_caller]
    fn press(&mut self, text: &str) {
        for _ in 0..3 {
            self.step(vec![]); // a new window is measured before it is shown
        }
        let p = self.label(text);
        self.click_at(p);
    }

    fn click_at(&mut self, p: Pos2) {
        self.time += 1.0;
        self.step(vec![Event::PointerMoved(p)]);
        self.button(p, true);
        self.button(p, false);
        self.step(vec![]);
    }

    fn preedit(&mut self, text: &str) {
        let active_range_chars = Some(text.chars().count()..text.chars().count());
        self.step(vec![Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars })]);
    }

    /// Composes `letters` and commits `word`, with the keys an input method uses on the way.
    fn compose(&mut self, letters: &str, word: &str) {
        for end in 1..=letters.len() {
            self.preedit(&letters[..end]);
        }
        for key in [Key::ArrowDown, Key::Enter, Key::Escape, Key::Space, Key::Num1, Key::Backspace] {
            let e = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            self.step(vec![e(true), e(false)]);
        }
        let enter = Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        self.step(vec![enter, Event::Ime(ImeEvent::Commit(word.into()))]);
        self.step(vec![]);
    }

    fn doc(&mut self) -> &mut Doc {
        self.app.doc.as_mut().unwrap()
    }

    /// Screen position of a point on a page.
    fn at(&mut self, page: usize, x: f32, y: f32) -> Pos2 {
        let size = self.size;
        let v = &self.doc().view;
        // The canvas fills the window to its right and bottom edges.
        let origin = size.to_pos2() - v.viewport;
        origin + (v.layout.pages[page].min.to_vec2() + vec2(x, y) * v.zoom - v.offset)
    }

    fn button(&mut self, pos: Pos2, pressed: bool) {
        self.step(vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ]);
    }

    fn click(&mut self, page: usize, x: f32, y: f32) {
        self.time += 1.0; // never a double click by accident
        let p = self.at(page, x, y);
        assert!(p.x < self.size.x && p.y < self.size.y, "{p:?} is outside the window");
        self.step(vec![Event::PointerMoved(p)]);
        self.button(p, true);
        self.button(p, false);
        self.settle();
    }

    fn double_click(&mut self, page: usize, x: f32, y: f32) {
        self.time += 1.0;
        let p = self.at(page, x, y);
        self.step(vec![Event::PointerMoved(p)]);
        for _ in 0..2 {
            self.button(p, true);
            self.button(p, false);
        }
        self.settle();
    }

    fn drag(&mut self, page: usize, from: (f32, f32), to: (f32, f32)) {
        self.time += 1.0;
        let (a, b) = (self.at(page, from.0, from.1), self.at(page, to.0, to.1));
        self.step(vec![Event::PointerMoved(a)]);
        self.button(a, true);
        for i in 1..=10 {
            self.step(vec![Event::PointerMoved(a + (b - a) * (i as f32 / 10.0))]);
        }
        self.button(b, false);
        self.settle();
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.step(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        self.step(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]);
        self.settle();
    }

    fn typed(&mut self, text: &str) {
        self.step(vec![Event::Text(text.into())]);
        self.step(vec![]);
    }

    fn tool(&mut self, t: Tool) {
        self.app.actions.push(Action::SetTool(t));
        self.settle();
    }

    fn annots(&mut self, page: usize) -> Vec<pdf_core::AnnotInfo> {
        self.doc().annots(page).to_vec()
    }

    #[track_caller]
    fn no_errors(&self) {
        let errors: Vec<_> = self.app.toasts.iter().filter(|t| t.error).map(|t| &t.text).collect();
        assert!(errors.is_empty(), "{errors:?}");
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 2.5
}

fn with_text(text: &str) -> Editor {
    // Flattened, so it is ordinary page text.
    let mut e = Editor::new_blank(400.0, 500.0).unwrap();
    let rect = pdf_core::Rect { x0: 50.0, y0: 100.0, x1: 380.0, y1: 130.0 };
    e.add_annotation(0, &NewAnnot::Text { rect, text: text.into(), size: 16.0, color: [0, 0, 0] }).unwrap();
    e.flatten().unwrap();
    e
}

#[test]
fn draw_select_move_resize_delete_and_undo() {
    let mut r = Robot::blank(1);
    r.tool(Tool::Rectangle);
    r.drag(0, (50.0, 60.0), (150.0, 120.0));
    r.no_errors();
    let a = r.annots(0);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].kind, AnnotKind::Rectangle);
    assert!(near(a[0].rect.x0, 50.0) && near(a[0].rect.y1, 120.0), "{:?}", a[0].rect);

    r.tool(Tool::Select);
    r.drag(0, (100.0, 90.0), (180.0, 190.0));
    let moved = r.annots(0)[0].clone();
    assert!(near(moved.rect.x0, 130.0) && near(moved.rect.y0, 160.0), "{:?}", moved.rect);
    assert_eq!(r.doc().selected, Some((0, moved.id)));

    r.drag(0, (moved.rect.x1, moved.rect.y1), (moved.rect.x1 + 40.0, moved.rect.y1 + 20.0));
    let sized = r.annots(0)[0].clone();
    assert!(near(sized.rect.x0, moved.rect.x0) && near(sized.rect.x1, moved.rect.x1 + 40.0), "{:?}", sized.rect);

    r.key(Key::Delete, Modifiers::NONE);
    assert!(r.annots(0).is_empty());
    for expected in [sized.rect, moved.rect] {
        r.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(r.annots(0)[0].rect, expected);
    }
    r.key(Key::Y, Modifiers::COMMAND);
    assert_eq!(r.annots(0)[0].rect, sized.rect);
    r.no_errors();
}

#[test]
fn text_box_is_typed_edited_and_survives_errors() {
    let mut r = Robot::blank(1);
    r.tool(Tool::Text);
    r.click(0, 60.0, 80.0);
    r.typed("Hello there");
    assert!(r.app.has_unsaved());
    r.key(Key::Escape, Modifiers::NONE);
    let a = r.annots(0);
    assert_eq!((a.len(), a[0].contents.as_str()), (1, "Hello there"));
    assert_eq!(r.app.tool, Tool::Select);

    r.double_click(0, a[0].rect.x0 + 20.0, a[0].rect.y0 + 8.0);
    assert!(r.doc().box_edit.is_some());
    r.doc().box_edit.as_mut().unwrap().text = "Changed".into();
    r.click(0, 300.0, 250.0);
    assert_eq!(r.annots(0)[0].contents, "Changed");
    r.no_errors();

    // Unsupported characters: a message, and the text stays in the box.
    r.tool(Tool::Text);
    r.click(0, 60.0, 200.0);
    r.typed("\u{4f60}\u{597d}");
    r.key(Key::Escape, Modifiers::NONE);
    if r.app.toasts.iter().any(|t| t.error) {
        assert_eq!(r.doc().box_edit.as_ref().unwrap().text, "\u{4f60}\u{597d}");
        assert_eq!(r.annots(0).len(), 1);
    }
}

#[test]
fn selecting_highlighting_and_searching_text() {
    let mut r = Robot::new(with_text("The quick brown fox"));
    r.double_click(0, 62.0, 112.0);
    assert_eq!(r.doc().selected_text().trim(), "The");
    r.drag(0, (45.0, 112.0), (390.0, 114.0));
    assert_eq!(r.doc().selected_text().trim(), "The quick brown fox");
    r.step(vec![Event::Copy]);
    let copied = r.last.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t.contains("quick")));
    assert!(copied, "{:?}", r.last.platform_output.commands);

    r.tool(Tool::Highlight);
    let a = r.annots(0);
    assert_eq!(a.len(), 1, "choosing a marker marks the selected text");
    r.drag(0, (45.0, 112.0), (200.0, 114.0));
    assert_eq!(r.annots(0).len(), 2);

    r.key(Key::F, Modifiers::COMMAND);
    r.typed("BROWN");
    for _ in 0..200 {
        r.step(vec![]);
        if r.doc().search.done.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(r.doc().search.hits.len(), 1);
    // Text boxes are found too, although they are not page text.
    let rect = pdf_core::Rect { x0: 50.0, y0: 200.0, x1: 380.0, y1: 230.0 };
    let a = NewAnnot::Text { rect, text: "A brown box".into(), size: 14.0, color: [0, 0, 0] };
    r.app.actions.push(Action::Edit(Edit::Add(vec![(0, a)])));
    r.settle();
    r.doc().search.done = None;
    r.app.worker.request(pdf_render::Request::Search { query: "BROWN".into() });
    for _ in 0..200 {
        r.step(vec![]);
        if r.doc().search.done.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(r.doc().search.hits.len(), 2);
    r.no_errors();
}

#[test]
fn freehand_note_and_signature() {
    let mut r = Robot::blank(1);
    r.tool(Tool::Draw);
    r.drag(0, (50.0, 50.0), (150.0, 90.0));
    assert_eq!(r.annots(0)[0].kind, AnnotKind::Ink);

    r.tool(Tool::Note);
    r.click(0, 200.0, 200.0);
    r.typed("Check this");
    r.key(Key::Enter, Modifiers::COMMAND);
    let a = r.annots(0);
    assert_eq!((a.len(), a[1].kind, a[1].contents.as_str()), (2, AnnotKind::Note, "Check this"));

    r.app.signature =
        Some(Stamp::Signature { strokes: vec![vec![Pt::new(0.0, 0.0), Pt::new(1.0, 1.0)]], aspect: 3.0, color: [0, 0, 0] });
    r.tool(Tool::Sign);
    r.click(0, 200.0, 350.0);
    let a = r.annots(0);
    assert_eq!((a.len(), a[2].kind), (3, AnnotKind::Stamp));
    assert!(near(a[2].rect.x0, 110.0) && near(a[2].rect.width() / a[2].rect.height(), 3.0), "{:?}", a[2].rect);
    r.no_errors();
}

#[test]
fn pages_keep_their_images_when_reordered() {
    let mut r = Robot::blank(3);
    r.app.actions.push(Action::Edit(Edit::Rotate { pages: vec![2], turns: 1 }));
    r.settle();
    assert_eq!(r.doc().sizes[2], (500.0, 400.0));
    r.app.actions.push(Action::Edit(Edit::Reorder(vec![2, 0, 1])));
    r.settle();
    assert_eq!(r.doc().sizes, [(500.0, 400.0), (400.0, 500.0), (400.0, 500.0)]);
    r.app.actions.push(Action::Edit(Edit::DeletePages(vec![0, 1, 2])));
    r.step(vec![]);
    assert!(r.app.toasts.iter().any(|t| t.error), "deleting every page must be refused");
    assert_eq!(r.doc().page_count(), 3);
    r.app.actions.push(Action::Undo);
    r.settle();
    assert_eq!(r.doc().sizes[2], (500.0, 400.0));
}

#[test]
fn inserted_pages_are_shown_even_at_the_end() {
    let mut r = Robot::blank(3);
    r.app.actions.push(Action::Edit(Edit::InsertBlank { at: 3, size: (400.0, 500.0) }));
    r.settle();
    assert_eq!((r.doc().page_count(), r.doc().current_page()), (4, 3));
    r.app.actions.push(Action::ZoomTo(2.0));
    r.app.actions.push(Action::GoTo(1));
    r.settle();
    assert_eq!(r.doc().current_page(), 1);
}

#[test]
fn zoom_scroll_and_page_keys() {
    let mut r = Robot::blank(8);
    r.key(Key::End, Modifiers::NONE);
    assert_eq!(r.doc().view.visible.end, 8);
    r.key(Key::Home, Modifiers::NONE);
    assert_eq!(r.doc().current_page(), 0);
    r.key(Key::ArrowRight, Modifiers::NONE);
    assert_eq!(r.doc().current_page(), 1);

    r.key(Key::Num1, Modifiers::COMMAND);
    let p = r.at(1, 100.0, 120.0);
    r.step(vec![Event::PointerMoved(p)]);
    r.step(vec![Event::Zoom(3.0)]);
    r.settle();
    let after = r.at(1, 100.0, 120.0);
    assert!((after - p).length() < 1.5, "zoom moved the point under the pointer: {p:?} {after:?}");
    assert!(r.doc().tex.len() <= 7, "far pages keep no images");
}

#[test]
fn closing_with_changes_asks_first_and_saving_writes_the_file() {
    let mut r = Robot::blank(1);
    let path = std::env::temp_dir().join(format!("pdf-ui-test-ui-test-{}.pdf", std::process::id()));
    r.doc().session.path = Some(path.clone());
    r.tool(Tool::Ellipse);
    r.drag(0, (50.0, 50.0), (150.0, 90.0));
    r.app.actions.push(Action::Leave(Next::Close));
    r.step(vec![]);
    assert!(matches!(r.app.dialog, Some(crate::app::Dialog::Unsaved(Next::Close))));
    assert!(r.app.doc.is_some());
    r.app.dialog = None;
    let ctx = r.ctx.clone();
    assert!(r.app.write_doc(&ctx, None, false));
    r.settle();
    assert!(!r.app.has_unsaved());
    let saved = Editor::open(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(saved.annotations(0).unwrap().len(), 1);
    r.app.actions.push(Action::Leave(Next::Quit));
    r.step(vec![]);
    let quits = r.last.viewport_output.values().any(|v| v.commands.contains(&ViewportCommand::Close));
    assert!(quits);
}

#[test]
fn read_only_documents_cannot_be_changed_or_saved() {
    let mut r = Robot::new(with_text("Protected words"));
    r.doc().session.read_only = true;
    r.tool(Tool::Rectangle);
    assert_eq!(r.app.tool, Tool::Select);
    r.app.actions.push(Action::Edit(Edit::Rotate { pages: vec![0], turns: 1 }));
    r.settle();
    assert_eq!(r.doc().sizes[0], (400.0, 500.0));
    let ctx = r.ctx.clone();
    r.doc().session.path = Some(std::env::temp_dir().join("pdf-ui-test-must-not-exist.pdf"));
    assert!(!r.app.write_doc(&ctx, None, false));
    assert!(!std::env::temp_dir().join("pdf-ui-test-must-not-exist.pdf").exists());
    r.double_click(0, 62.0, 112.0);
    assert_eq!(r.doc().selected_text().trim(), "Protected");
}

#[test]
fn documents_that_may_not_be_printed_are_not() {
    let mut r = Robot::blank(1);
    r.doc().session.no_printing = true;
    r.key(Key::P, Modifiers::COMMAND);
    assert!(r.sees("does not allow printing"));
    assert!(r.app.printing.is_none());
}

/// Two text fields and a check box, written by hand.
fn form() -> Editor {
    Editor::open(&form_pdf(&[])).unwrap()
}

/// The same with more objects, numbered from 8.
fn form_pdf(more: &[&str]) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 7 0 R >> >> >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Annots [4 0 R 5 0 R 6 0 R] >>",
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [50 430 250 450] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>",
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (city) /Rect [50 390 250 410] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>",
        "<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree) /Rect [50 350 66 366] /P 3 0 R /F 4 /AS /Off /MK << /CA (4) >> >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ];
    raw_pdf(&[&objects[..], more].concat())
}

fn raw_pdf(objects: &[&str]) -> Vec<u8> {
    let mut pdf = String::from("%PDF-1.7\n");
    let mut at = vec![];
    for (i, o) in objects.iter().enumerate() {
        at.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
    for a in at {
        pdf.push_str(&format!("{a:010} 00000 n \n"));
    }
    pdf.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1));
    pdf.into_bytes()
}

#[test]
fn form_fields_are_filled_with_mouse_and_tab() {
    let mut r = Robot::new(form());
    let value = |r: &mut Robot, name: &str| {
        r.doc().widgets(0).iter().find(|w| w.name == name).unwrap().value.clone()
    };
    r.click(0, 100.0, 60.0);
    r.step(vec![]);
    r.typed("Ada");
    r.key(Key::Tab, Modifiers::NONE);
    assert_eq!(value(&mut r, "name"), FieldValue::Text("Ada".into()));
    r.typed("London");
    r.key(Key::Enter, Modifiers::NONE);
    assert_eq!(value(&mut r, "city"), FieldValue::Text("London".into()));
    r.click(0, 58.0, 142.0);
    assert_eq!(value(&mut r, "agree"), FieldValue::Checked(true));
    r.key(Key::Space, Modifiers::NONE);
    assert_eq!(value(&mut r, "agree"), FieldValue::Checked(false));
    r.no_errors();
    for _ in 0..3 {
        r.key(Key::Z, Modifiers::COMMAND);
    }
    assert_ne!(value(&mut r, "city"), FieldValue::Text("London".into()));
    assert_eq!(value(&mut r, "name"), FieldValue::Text("Ada".into()));
}

/// Writes a sample for looking at the window by eye.
#[test]
#[ignore = "only makes a file"]
fn write_sample() {
    let mut e = form();
    let text = "Quarterly planning notes\n\nThe team reviewed the schedule and agreed on the next steps. Budget questions are open until March.";
    let r = |x0, y0, x1, y1| pdf_core::Rect { x0, y0, x1, y1 };
    let color = [20, 20, 40];
    e.add_annotation(0, &NewAnnot::Text { rect: r(50.0, 180.0, 350.0, 260.0), text: text.into(), size: 13.0, color }).unwrap();
    let color = [220, 38, 38];
    e.add_annotation(0, &NewAnnot::Ellipse { rect: r(230.0, 300.0, 350.0, 360.0), color, fill: None, width: 2.0 }).unwrap();
    let contents = "Ask about the date".into();
    e.add_annotation(0, &NewAnnot::Note { at: Pt::new(330.0, 60.0), contents, color: [250, 204, 21] }).unwrap();
    if has_chinese() {
        let text = "会议记录：第一季度计划。\n今天天气很好，我们一起去公园散步，然后讨论 2025 年的预算和安排。";
        e.add_annotation(0, &NewAnnot::Text { rect: r(50.0, 400.0, 350.0, 450.0), text: text.into(), size: 14.0, color: [120, 20, 20] }).unwrap();
        e.add_annotation(0, &NewAnnot::Note { at: Pt::new(330.0, 90.0), contents: "请确认日期，谢谢！".into(), color: [34, 197, 94] }).unwrap();
        for (w, v) in e.form_widgets(0).unwrap().iter().zip(["张三丰", "北京 Beijing"]) {
            e.set_field(w.id, &FieldValue::Text(v.into())).unwrap();
        }
    }
    for i in 1..4 {
        e.insert_blank_page(i, 400.0, 500.0).unwrap();
    }
    std::fs::write(std::env::var("SAMPLE").unwrap(), e.to_bytes().unwrap()).unwrap();
}

fn encrypted(text: &str, password: &str) -> Vec<u8> {
    use lopdf::{EncryptionState, EncryptionVersion, Object, Permissions};
    let mut doc = lopdf::Document::load_mem(&with_text(text).to_bytes().unwrap()).unwrap();
    let id = Object::String(vec![7; 16], lopdf::StringFormat::Hexadecimal);
    doc.trailer.set("ID", vec![id.clone(), id]);
    let version = EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner",
        user_password: password,
        key_length: 128,
        permissions: Permissions::all(),
    };
    let state = EncryptionState::try_from(version).unwrap();
    doc.encrypt(&state).unwrap();
    let mut out = vec![];
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn encrypted_files_ask_for_the_password_and_warn_before_losing_it() {
    let dir = Folder::new("password");
    let path = dir.file("locked.pdf", &encrypted("Hidden words", "s3cret"));
    let mut r = Robot::blank(1);
    let asks = |a: &App| a.import.is_some();

    // Escape gives up and keeps the open document.
    r.drops = vec![path.clone()];
    r.step(vec![]);
    r.until("the prompt", asks);
    while !r.sees("Password needed") {
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    r.key(Key::Escape, Modifiers::NONE);
    assert!(r.app.import.is_none() && r.doc().session.path.is_none());

    r.drops = vec![path.clone()];
    r.step(vec![]);
    while !r.sees("Password needed") {
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    r.step(vec![]);
    r.typed("wrong");
    r.step(vec![Event::Key { key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
    while !r.sees("That password is not right") {
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    r.step(vec![]);
    r.typed("s3cret");
    r.press("Open");
    r.until("the file", |a| a.doc.as_ref().is_some_and(|d| d.session.path.is_some()));
    r.settle();
    assert!(r.doc().session.was_encrypted && !r.doc().session.is_dirty());
    r.double_click(0, 62.0, 112.0);
    assert_eq!(r.doc().selected_text().trim(), "Hidden");
    r.no_errors();

    // Every way of writing a file says that the password will be gone.
    for (action, kind) in [
        (Action::Save, SaveKind::Save),
        (Action::SaveAs, SaveKind::SaveAs),
        (Action::SaveFlattened, SaveKind::Flattened),
        (Action::Extract(vec![0]), SaveKind::Extract(vec![0])),
    ] {
        r.app.actions.push(action);
        r.step(vec![]);
        assert!(matches!(&r.app.dialog, Some(Dialog::Encrypted { kind: k, next: None }) if *k == kind), "{kind:?}");
        r.press("Cancel");
        assert!(r.app.dialog.is_none());
    }
    assert!(std::fs::read(&path).unwrap() == encrypted("Hidden words", "s3cret") || lopdf::Document::load(&path).is_ok_and(|d| d.is_encrypted()));
    r.app.actions.push(Action::Save);
    r.step(vec![]);
    r.press("Replace original");
    r.no_errors();
    assert!(Editor::open(&std::fs::read(&path).unwrap()).is_ok(), "now without a password");
    assert!(!r.doc().session.was_encrypted);
}

#[test]
fn pages_from_a_protected_file_bring_the_warning_along() {
    let dir = Folder::new("combine");
    let a = dir.file("a.pdf", &with_text("Plain").to_bytes().unwrap());
    let b = dir.file("b.pdf", &encrypted("Locked", ""));
    let mut r = Robot::blank(1);
    r.drops = vec![a, b.clone()];
    r.step(vec![]);
    assert!(matches!(&r.app.dialog, Some(Dialog::Combine(f)) if f.len() == 2));
    r.press("Combine");
    r.until("the combined document", |a| a.doc.as_ref().is_some_and(|d| d.page_count() == 2));
    assert!(r.doc().session.was_encrypted && r.doc().session.is_dirty());

    let mut r = Robot::blank(1);
    r.app.import = Some(crate::import::Import::start(&r.ctx, crate::import::Purpose::Insert { at: 1 }, vec![b]));
    r.until("the inserted page", |a| a.doc.as_ref().is_some_and(|d| d.page_count() == 2));
    assert!(r.doc().session.was_encrypted);
    r.no_errors();
}

#[test]
fn signed_documents_warn_before_the_first_change() {
    let pdf = form_pdf(&[
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig) /Rect [0 0 0 0] /V 9 0 R >>",
        "<< /Type /Sig /Filter /Adobe.PPKLite /ByteRange [0 1 2 3] /Contents <00> >>",
    ]);
    let mut r = Robot::new(Editor::open(&pdf).unwrap());
    assert!(r.doc().signed);
    r.tool(Tool::Rectangle);
    r.drag(0, (50.0, 200.0), (150.0, 260.0));
    assert!(matches!(r.app.dialog, Some(Dialog::Signed(None))));
    r.press("Cancel");
    assert!(r.annots(0).is_empty() && !r.app.has_unsaved());

    // A change that was already made waits for the answer.
    r.app.actions.push(Action::Edit(Edit::Rotate { pages: vec![0], turns: 1 }));
    r.step(vec![]);
    assert_eq!(r.doc().sizes[0], (400.0, 500.0));
    r.press("Edit anyway");
    r.settle();
    assert_eq!(r.doc().sizes[0], (500.0, 400.0));
    r.app.actions.push(Action::Undo);
    r.settle();
    r.drag(0, (50.0, 200.0), (150.0, 260.0));
    assert_eq!(r.annots(0).len(), 1, "asked only once");
    r.no_errors();
}

#[test]
fn dragging_thumbnails_reorders_pages() {
    let mut e = Editor::new_blank(400.0, 500.0).unwrap();
    for i in 1..4 {
        e.insert_blank_page(i, 400.0 + 10.0 * i as f32, 500.0).unwrap();
    }
    let mut r = Robot::new(e);
    let widths = |r: &mut Robot| r.doc().sizes.iter().map(|s| s.0 as i32).collect::<Vec<_>>();
    let thumb = |r: &Robot, n: &str| {
        let l = r.labels().into_iter().find(|l| l.0 == n && l.1.min.x > 44.0 && l.1.max.x < 300.0 && l.1.min.y > 150.0);
        l.unwrap().1.center() - vec2(0.0, 60.0)
    };
    let (from, to) = (thumb(&r, "3"), thumb(&r, "1") - vec2(0.0, 80.0));
    r.step(vec![Event::PointerMoved(from)]);
    r.button(from, true);
    for i in 1..=8 {
        r.step(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 8.0))]);
    }
    assert!(r.doc().page_drag);
    r.button(to, false);
    r.settle();
    assert_eq!(widths(&mut r), [420, 400, 410, 430]);
    assert_eq!(r.doc().page_sel.iter().copied().collect::<Vec<_>>(), [0], "the moved page stays selected");
    r.key(Key::Z, Modifiers::COMMAND);
    assert_eq!(widths(&mut r), [400, 410, 420, 430]);
    r.no_errors();
}

#[test]
fn dropped_files_never_replace_unsaved_work_silently() {
    let dir = Folder::new("drop");
    let a = dir.file("a.pdf", &with_text("First").to_bytes().unwrap());
    let b = dir.file("b.PDF", &with_text("Second").to_bytes().unwrap());
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbImage::from_pixel(8, 4, image::Rgb([200, 0, 0])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let picture = dir.file("p.png", png.get_ref());
    let other = dir.file("notes.txt", b"hello");

    let mut r = Robot::blank(1);
    r.drops = vec![a.clone()];
    r.step(vec![]);
    r.until("the file", |x| x.doc.as_ref().is_some_and(|d| d.session.path.as_ref() == Some(&a)));
    r.settle();
    assert_eq!(r.app.settings.recent, std::slice::from_ref(&a));

    r.drops = vec![picture];
    r.step(vec![]);
    r.step(vec![]);
    assert_eq!(r.app.tool, Tool::Image);
    r.click(0, 200.0, 300.0);
    assert_eq!(r.annots(0).len(), 1);
    assert!(r.app.has_unsaved());

    for files in [vec![b.clone()], vec![a.clone(), b.clone()]] {
        r.drops = files.clone();
        r.step(vec![]);
        r.step(vec![]);
        assert!(matches!(r.app.dialog, Some(Dialog::Unsaved(_))), "{files:?}");
        r.press("Cancel");
        assert_eq!(r.annots(0).len(), 1);
    }
    r.drops = vec![other];
    r.step(vec![]);
    assert!(r.app.toasts.iter().any(|t| t.error && t.text.contains("Drop PDF files")));

    r.drops = vec![b.clone()];
    r.step(vec![]);
    r.press("Don't save");
    r.until("the other file", |x| x.doc.as_ref().is_some_and(|d| d.session.path.as_ref() == Some(&b)));
    assert!(!r.app.has_unsaved());
}

#[test]
fn a_file_changed_by_another_program_is_not_overwritten_silently() {
    let dir = Folder::new("changed");
    let path = dir.file("a.pdf", &with_text("Mine").to_bytes().unwrap());
    let mut r = Robot::blank(1);
    r.drops = vec![path.clone()];
    r.step(vec![]);
    r.until("the file", |a| a.doc.as_ref().is_some_and(|d| d.session.path.is_some()));
    r.settle();
    r.tool(Tool::Rectangle);
    r.drag(0, (50.0, 200.0), (150.0, 260.0));
    let theirs = with_text("Theirs, which is longer").to_bytes().unwrap();
    std::fs::write(&path, &theirs).unwrap();
    r.key(Key::S, Modifiers::COMMAND);
    assert!(matches!(r.app.dialog, Some(Dialog::Changed(None))));
    r.press("Cancel");
    assert!(std::fs::read(&path).unwrap() == theirs && r.app.has_unsaved());
    r.key(Key::S, Modifiers::COMMAND);
    r.press("Replace the file");
    assert!(!r.app.has_unsaved());
    r.key(Key::S, Modifiers::COMMAND);
    assert!(r.app.dialog.is_none(), "our own save is not a surprise");
    r.no_errors();
}

#[test]
fn typing_is_kept_when_pages_move_under_it() {
    let mut r = Robot::blank(3);
    r.tool(Tool::Text);
    r.click(0, 60.0, 80.0);
    r.typed("Still here");
    // Deleting another page, or the text's own page, must not strand the open text.
    r.app.actions.push(Action::Edit(Edit::Reorder(vec![1, 0, 2])));
    r.settle();
    assert!(r.doc().box_edit.is_none());
    assert!(r.annots(0).is_empty());
    assert_eq!(r.annots(1)[0].contents, "Still here");
    r.no_errors();

    let mut r = Robot::new(form());
    r.click(0, 100.0, 60.0);
    r.step(vec![]);
    r.typed("Ada");
    r.app.actions.push(Action::Edit(Edit::InsertBlank { at: 0, size: (400.0, 500.0) }));
    r.settle();
    assert_eq!(r.doc().widgets(1)[0].value, FieldValue::Text("Ada".into()));
    r.no_errors();
}

#[test]
fn a_text_box_out_of_focus_keeps_its_annotation() {
    let mut r = Robot::blank(1);
    r.tool(Tool::Text);
    r.click(0, 60.0, 80.0);
    r.typed("Words");
    r.key(Key::Escape, Modifiers::NONE);
    let a = r.annots(0)[0].clone();
    r.double_click(0, a.rect.x0 + 20.0, a.rect.y0 + 8.0);
    r.typed("!");
    r.ctx.memory_mut(|m| m.stop_text_input());
    r.key(Key::Backspace, Modifiers::NONE);
    r.key(Key::Delete, Modifiers::NONE);
    assert_eq!(r.annots(0).len(), 1);
    assert!(r.doc().box_edit.is_some());
}

#[test]
fn searching_and_editing_at_once_both_finish() {
    let mut e = with_text("findme here");
    for i in 1..60 {
        e.insert_document(i, &with_text("findme here")).unwrap();
    }
    let mut r = Robot::new(e);
    r.key(Key::F, Modifiers::COMMAND);
    r.step(vec![Event::Text("findme".into())]);
    for i in 0..3 {
        let rect = pdf_core::Rect { x0: 50.0, y0: 200.0 + 40.0 * i as f32, x1: 90.0, y1: 230.0 + 40.0 * i as f32 };
        let a = NewAnnot::Rectangle { rect, color: [0; 3], fill: None, width: 1.0 };
        r.app.actions.push(Action::Edit(Edit::Add(vec![(0, a)])));
        r.step(vec![]);
    }
    r.until("the search", |a| a.doc.as_ref().is_some_and(|d| d.search.done.is_some() && d.outline.is_some()));
    assert_eq!(r.doc().search.hits.len(), 60);
    // Text boxes added later are found without searching again.
    let rect = pdf_core::Rect { x0: 50.0, y0: 330.0, x1: 380.0, y1: 360.0 };
    let a = NewAnnot::Text { rect, text: "FindMe too".into(), size: 14.0, color: [0, 0, 0] };
    r.app.actions.push(Action::Edit(Edit::Add(vec![(0, a)])));
    r.settle();
    assert_eq!(r.doc().search.hits.len(), 61);
    r.no_errors();
}

#[test]
fn links_jump_or_show_their_address_first() {
    let pdf = raw_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 400 500] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [6 0 R 7 0 R] >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Annot /Subtype /Link /Rect [50 430 150 450] /Dest [5 0 R /Fit] >>",
        "<< /Type /Annot /Subtype /Link /Rect [50 390 150 410] /A << /S /URI /URI (https://example.com/a?b=1) >> >>",
    ]);
    let mut r = Robot::new(Editor::open(&pdf).unwrap());
    for tool in [Tool::Select, Tool::Hand] {
        r.tool(tool);
        r.app.actions.push(Action::GoTo(0));
        r.settle();
        r.click(0, 100.0, 100.0);
        assert!(matches!(&r.app.dialog, Some(Dialog::OpenLink(u)) if u == "https://example.com/a?b=1"));
        r.step(vec![]);
        assert!(r.sees("https://example.com/a?b=1"));
        let opened = |r: &Robot| {
            let mut c = r.last.platform_output.commands.iter();
            c.any(|c| matches!(c, egui::OutputCommand::OpenUrl(u) if u.url == "https://example.com/a?b=1"))
        };
        assert!(!opened(&r));
        r.press("Cancel");
        assert!(r.app.dialog.is_none() && !opened(&r));
        r.click(0, 100.0, 100.0);
        r.step(vec![]);
        let p = r.label("Open");
        r.step(vec![Event::PointerMoved(p)]);
        r.button(p, true);
        r.button(p, false);
        assert!(opened(&r) && r.app.dialog.is_none());

        r.click(0, 100.0, 60.0);
        assert_eq!(r.doc().current_page(), 2);
    }
    // Drawing over a link draws.
    r.app.actions.push(Action::GoTo(0));
    r.tool(Tool::Rectangle);
    r.drag(0, (55.0, 95.0), (120.0, 140.0));
    assert!(r.app.dialog.is_none());
    assert_eq!(r.annots(0).iter().filter(|a| a.kind == AnnotKind::Rectangle).count(), 1);
}

#[test]
fn high_zoom_draws_the_visible_part_sharply() {
    let mut r = Robot::new(with_text("Sharp"));
    r.app.actions.push(Action::ZoomTo(20.0));
    r.settle();
    r.doc().reveal(0, pdf_core::Rect { x0: 50.0, y0: 100.0, x1: 60.0, y1: 110.0 });
    for _ in 0..5 {
        r.step(vec![]); // the zoom has to come to rest first
    }
    r.settle();
    let zoom = r.doc().view.zoom;
    let d = r.doc().details.get(&0).expect("a detail");
    assert!((d.scale - zoom).abs() < 1e-3);
    assert!(d.area.width * d.area.height < 4_000_000, "{:?}", d.area);
    let whole = r.doc().tex[&0].scale;
    assert!(whole < zoom, "the page alone is blurred: {whole}");
    // Changing the page replaces the picture; zooming out drops it.
    let rev = r.doc().session.rev;
    let rect = pdf_core::Rect { x0: 52.0, y0: 100.0, x1: 58.0, y1: 106.0 };
    r.app.actions.push(Action::Edit(Edit::Add(vec![(0, NewAnnot::Rectangle { rect, color: [0; 3], fill: None, width: 1.0 })])));
    r.settle();
    assert!(r.doc().details[&0].rev > rev);
    r.app.actions.push(Action::ZoomTo(1.0));
    r.settle();
    assert!(r.doc().details.is_empty());
    r.no_errors();
}

#[test]
fn a_page_that_cannot_be_drawn_is_reported_once() {
    let mut r = Robot::blank(2);
    for _ in 0..2 {
        r.app.worker.request(pdf_render::Request::Page { page: 9, scale: 1.0, thumbnail: false });
        r.until("the report", |a| a.doc.as_ref().is_some_and(|d| d.broken.contains(&9)));
    }
    assert_eq!(r.app.toasts.iter().filter(|t| t.error).count(), 1);
    r.doc().broken.insert(0);
    r.doc().tex.remove(&0);
    r.doc().thumbs.remove(&0);
    r.settle();
    assert!(r.sees("cannot be displayed") && r.doc().pending_page.is_empty());
}

#[test]
fn right_click_is_about_what_is_under_the_pointer() {
    let mut r = Robot::blank(1);
    r.tool(Tool::Rectangle);
    r.drag(0, (50.0, 60.0), (150.0, 120.0));
    r.tool(Tool::Select);
    r.click(0, 100.0, 90.0);
    assert!(r.doc().selected.is_some());
    let p = r.at(0, 300.0, 300.0);
    r.step(vec![Event::PointerMoved(p)]);
    for pressed in [true, false] {
        r.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
    }
    r.step(vec![]);
    assert!(r.doc().selected.is_none() && !r.sees("Edit comment"));
}

#[test]
fn an_unchanged_comment_is_not_a_change_and_a_cleared_one_is() {
    let mut r = Robot::blank(1);
    r.app.actions.push(Action::Edit(Edit::Add(vec![(0, NewAnnot::Note { at: Pt::new(50.0, 50.0), contents: "Hi".into(), color: [255, 200, 0] })])));
    r.settle();
    let ctx = r.ctx.clone();
    let rev = r.doc().session.rev;
    r.double_click(0, 58.0, 58.0);
    assert!(r.app.comment.is_some());
    r.press("Save");
    assert_eq!(r.doc().session.rev, rev);

    r.doc().session.path = Some(std::env::temp_dir().join(format!("pdf-ui-test-{}-comment.pdf", std::process::id())));
    assert!(r.app.write_doc(&ctx, None, false));
    let _ = std::fs::remove_file(r.doc().session.path.clone().unwrap());
    r.double_click(0, 58.0, 58.0);
    assert!(!r.app.has_unsaved());
    r.app.comment.as_mut().unwrap().text.clear();
    assert!(r.app.has_unsaved());
    r.no_errors();
}

#[test]
fn thousands_of_comments_are_listed_without_laying_them_all_out() {
    let mut r = Robot::blank(3);
    let square = |i: usize| {
        let x = (i % 30) as f32 * 10.0;
        let y = (i / 30) as f32 * 10.0;
        let rect = pdf_core::Rect { x0: x, y0: y, x1: x + 8.0, y1: y + 8.0 };
        NewAnnot::Rectangle { rect, color: [0, 0, 200], fill: None, width: 1.0 }
    };
    r.app.actions.push(Action::Edit(Edit::Add((0..900).map(|i| (i / 300, square(i % 300))).collect())));
    r.settle();
    r.app.panel = Panel::Comments;
    r.step(vec![]);
    r.step(vec![]);
    assert!(r.sees("Comments (900)") && r.sees("Page 1"));
    assert!(r.labels().iter().filter(|l| l.0 == "Rectangle").count() < 60);
    let p = r.label("Comments (900)") + vec2(0.0, 300.0);
    for _ in 0..200 {
        r.step(vec![
            Event::PointerMoved(p),
            Event::MouseWheel { unit: egui::MouseWheelUnit::Page, source: egui::MouseWheelSource::Wheel, delta: vec2(0.0, -1.0), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE },
        ]);
    }
    for _ in 0..30 {
        r.step(vec![]);
    }
    assert!(!r.sees("Page 1"), "scrolled");
    let last = r.labels().into_iter().rfind(|l| l.0 == "Rectangle").unwrap().1;
    assert!(last.max.y < 900.0, "the end can be reached: {last:?}");
    r.click_at(last.center());
    let id = r.annots(2).last().unwrap().id;
    assert_eq!(r.doc().selected, Some((2, id)));
}

#[test]
fn odd_page_sizes_and_small_windows_work() {
    let mut e = Editor::new_blank(400.0, 500.0).unwrap();
    e.insert_blank_page(1, 14400.0, 14400.0).unwrap();
    e.insert_blank_page(2, 3.0, 3.0).unwrap();
    e.insert_blank_page(3, 10.0, 14400.0).unwrap();
    let mut r = Robot::new(e);
    for (width, below) in [(520.0, true), (760.0, true), (1000.0, false)] {
        r.size = vec2(width, 700.0);
        r.step(vec![]);
        r.step(vec![]);
        // The drop-down with the zoom stands next to the tools only if there is room.
        let (zoom, tool) = (r.labels().into_iter().rfind(|l| l.0.ends_with('%')).unwrap().1, r.label("Select"));
        assert!(zoom.max.x < width && zoom.min.x > 0.0 && zoom.max.y < tool.y);
        assert_eq!(zoom.min.y > 65.0, below, "{width}: {zoom:?}");
    }
    r.app.actions.push(Action::GoTo(0));
    for width in [600.0, 1500.0, 900.0] {
        r.size = vec2(width, 700.0);
        r.step(vec![]);
        r.settle();
        assert!(r.doc().view.offset.y <= crate::logic::MARGIN, "the top of the page scrolled away");
    }
    for size in [vec2(520.0, 240.0), vec2(3000.0, 1800.0)] {
        r.size = size;
        for mode in [crate::logic::ZoomMode::FitPage, crate::logic::ZoomMode::FitWidth] {
            for page in 0..4 {
                r.app.actions.push(Action::Zoom(mode));
                r.app.actions.push(Action::GoTo(page));
                r.settle();
            }
        }
        for zoom in [0.01, 100.0] {
            r.app.actions.push(Action::ZoomTo(zoom));
            r.settle();
        }
        for panel in [Panel::Pages, Panel::Bookmarks, Panel::Comments, Panel::Search] {
            r.app.panel = panel;
            r.step(vec![]);
        }
    }
    r.size = vec2(200.0, 100.0); // no room for pages at all
    for _ in 0..5 {
        r.step(vec![]);
    }
    r.no_errors();
}

// ---------------------------------------------------------------- Chinese

/// Skips a test, visibly, on a computer without Chinese fonts.
fn has_chinese() -> bool {
    let rect = pdf_core::Rect { x0: 0.0, y0: 0.0, x1: 100.0, y1: 30.0 };
    let a = NewAnnot::Text { rect, text: "你好中文".into(), size: 12.0, color: [0; 3] };
    let found = Editor::new_blank(100.0, 100.0).unwrap().add_annotation(0, &a).is_ok();
    if !found {
        println!("SKIPPED: no installed font has Chinese characters");
    }
    found
}

#[test]
fn an_input_method_can_be_used_in_a_text_box() {
    if !has_chinese() {
        return;
    }
    let mut r = Robot::blank(1);
    r.tool(Tool::Text);
    r.click(0, 60.0, 80.0);
    r.step(vec![]);
    r.compose("nihao", "你好");
    assert_eq!(r.doc().box_edit.as_ref().expect("still open").text, "你好");
    assert_eq!((r.app.tool, r.doc().session.can_undo()), (Tool::Text, false));
    r.compose("zhongwen", "中文");
    r.typed(" ok");
    r.key(Key::Escape, Modifiers::NONE);
    assert_eq!(r.annots(0)[0].contents, "你好中文 ok");
    r.no_errors();

    // A composition given up with Escape leaves nothing behind and the box open.
    r.tool(Tool::Text);
    r.click(0, 60.0, 200.0);
    r.step(vec![]);
    r.typed("a");
    r.preedit("ni");
    r.step(vec![
        Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE },
        Event::Ime(ImeEvent::Preedit { text: String::new(), active_range_chars: None }),
    ]);
    r.step(vec![]);
    assert_eq!(r.doc().box_edit.as_ref().expect("still open").text, "a");
    r.key(Key::Escape, Modifiers::NONE);
    assert_eq!(r.annots(0).len(), 2);
}

#[test]
fn an_input_method_can_be_used_in_notes_search_and_fields() {
    let mut r = Robot::new(form());
    r.click(0, 100.0, 60.0);
    r.step(vec![]);
    r.compose("zhang", "张");
    assert_eq!(r.doc().field.as_ref().expect("still open").text, "张");
    if has_chinese() {
        r.key(Key::Tab, Modifiers::NONE);
        assert_eq!(r.doc().widgets(0)[0].value, FieldValue::Text("张".into()));
        r.no_errors();
    } else {
        r.key(Key::Escape, Modifiers::NONE);
    }

    r.tool(Tool::Note);
    r.click(0, 300.0, 300.0);
    r.step(vec![]);
    r.compose("beizhu", "备注");
    assert_eq!(r.app.comment.as_ref().expect("still open").text, "备注");
    r.key(Key::Enter, Modifiers::COMMAND);
    let note = r.annots(0).into_iter().find(|a| a.kind == AnnotKind::Note).unwrap();
    assert_eq!(note.contents, "备注");
    let raw = r.doc().session.bytes.clone();
    let raw = lopdf::Document::load_mem(&raw).unwrap();
    let stored = raw.get_dictionary(note.id).unwrap().get(b"Contents").unwrap().as_str().unwrap();
    assert_eq!(stored, b"\xFE\xFF\x59\x07\x6C\xE8", "UTF-16BE");

    r.key(Key::F, Modifiers::COMMAND);
    r.compose("beizhu", "备注");
    assert_eq!(r.doc().search.query, "备注");
    r.until("the search", |a| a.doc.as_ref().is_some_and(|d| d.search.done.as_deref() == Some("备注")));
}

#[test]
fn chinese_names_titles_and_text_work_in_the_window() {
    if !has_chinese() {
        return;
    }
    let dir = Folder::new("中文");
    let path = dir.file("合同 草稿.pdf", &with_text("今天天气很好。Hello 世界").to_bytes().unwrap());
    let mut r = Robot::blank(1);
    r.drops = vec![path.clone()];
    r.step(vec![]);
    r.until("the file", |a| a.doc.as_ref().is_some_and(|d| d.session.path.is_some()));
    let titled = r.last.viewport_output.values().flat_map(|v| &v.commands).any(|c| matches!(c, ViewportCommand::Title(t) if t.contains("合同 草稿.pdf")));
    assert!(titled && r.sees("合同 草稿.pdf"));
    r.settle();
    r.drag(0, (45.0, 112.0), (390.0, 114.0));
    r.step(vec![Event::Copy]);
    let copied = r.last.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t.trim() == "今天天气很好。Hello 世界"));
    assert!(copied, "{:?}", r.last.platform_output.commands);
    r.tool(Tool::Highlight);
    r.key(Key::S, Modifiers::COMMAND);
    r.no_errors();
    let saved = Editor::open(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.annotations(0).unwrap().len(), 1);
}


/// A document written by hand: every page has text, `annots` square comments, and
/// `filler` bytes of picture data of its own.
fn big_pdf(pages: usize, annots: usize, filler: usize) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut at = vec![];
    let mut obj = |out: &mut Vec<u8>, body: &[u8]| {
        at.push(out.len());
        let n = at.len();
        out.extend(format!("{n} 0 obj\n").bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
        n
    };
    let per = 3 + annots;
    let page_id = |p: usize| 4 + p * per;
    let kids: Vec<String> = (0..pages).map(|p| format!("{} 0 R", page_id(p))).collect();
    obj(&mut out, b"<< /Type /Catalog /Pages 2 0 R >>");
    obj(&mut out, format!("<< /Type /Pages /Count {pages} /Kids [{}] >>", kids.join(" ")).as_bytes());
    obj(&mut out, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let mut seed = 1u32;
    for p in 0..pages {
        let id = page_id(p);
        let list: Vec<String> = (0..annots).map(|a| format!("{} 0 R", id + 3 + a)).collect();
        let n = obj(&mut out, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> /XObject << /Im {} 0 R >> >> /Annots [{}] >>", id + 1, id + 2, list.join(" ")).as_bytes());
        assert_eq!(n, id);
        let lines: String = (0..45).map(|l| format!("(Page {p} line {l}: the quick brown fox jumps over the lazy dog again) Tj 0 -15 Td\n")).collect();
        let c = format!("q 40 0 0 40 560 10 cm /Im Do Q BT /F1 11 Tf 50 740 Td\n{lines}ET");
        obj(&mut out, format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()).as_bytes());
        let side = ((filler / 3) as f64).sqrt().ceil().max(1.0) as usize;
        let mut img = format!("<< /Type /XObject /Subtype /Image /Width {side} /Height {side} /BitsPerComponent 8 /ColorSpace /DeviceRGB /Length {} >>\nstream\n", side * side * 3).into_bytes();
        for _ in 0..side * side * 3 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            img.push((seed >> 24) as u8);
        }
        img.extend(b"\nendstream");
        obj(&mut out, &img);
        for a in 0..annots {
            let y = 700 - a * 30;
            obj(&mut out, format!("<< /Type /Annot /Subtype /Square /Rect [300 {y} 400 {}] /C [1 0 0] /Contents (Comment {a} on page {p}) /T (Reviewer) /F 4 /P {id} 0 R >>", y + 20).as_bytes());
        }
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).bytes());
    for a in &at {
        out.extend(format!("{a:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", at.len() + 1).bytes());
    out
}

/// Timings for documents large enough to notice.
#[test]
#[ignore = "prints timings; run with --release --nocapture"]
fn performance() {
    use std::time::Instant;
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| pdf_render::init(&crate::pdfium_dirs()).expect("PDFium in vendor/pdfium"));
    for (name, pages, annots, filler) in [("600 pages, 10 comments each", 600, 10, 300), ("200 pages, 52 MB", 200, 2, 260_000), ("3000 pages, 10 comments each", 3000, 10, 300)] {
        let bytes = big_pdf(pages, annots, filler);
        println!("\n== {name}: {:.1} MB", bytes.len() as f64 / 1e6);
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let n = pdf_render::normalize(bytes, None).unwrap();
        let session = Session::opened(n.editor, n.bytes, None, None);
        println!("load (background)      {:8.1} ms", ms(t));
        let mut r = Robot::blank(1);
        let t = Instant::now();
        r.app.doc = Some(Doc::new(session, &r.app.worker));
        println!("Doc::new (window)      {:8.1} ms", ms(t));
        let t = Instant::now();
        r.settle();
        println!("first pages shown      {:8.1} ms", ms(t));
        let mut worst = 0f64;
        let frame = |r: &mut Robot, a: Option<Action>| {
            r.app.actions.extend(a);
            let t = Instant::now();
            r.step(vec![]);
            ms(t)
        };
        for _ in 0..20 {
            worst = worst.max(frame(&mut r, None));
        }
        println!("idle frame, worst      {worst:8.1} ms");
        let rect = pdf_core::Rect { x0: 50.0, y0: 50.0, x1: 150.0, y1: 90.0 };
        let add = || Edit::Add(vec![(0, NewAnnot::Rectangle { rect, color: [255, 0, 0], fill: None, width: 1.0 })]);
        println!("add a rectangle        {:8.1} ms", frame(&mut r, Some(Action::Edit(add()))));
        println!("frame after            {:8.1} ms", frame(&mut r, None));
        let t = Instant::now();
        r.settle();
        println!("page redrawn after     {:8.1} ms", ms(t));
        println!("undo                   {:8.1} ms", frame(&mut r, Some(Action::Undo)));
        println!("redo                   {:8.1} ms", frame(&mut r, Some(Action::Redo)));
        println!("delete a page          {:8.1} ms", frame(&mut r, Some(Action::Edit(Edit::DeletePages(vec![5])))));
        println!("rotate a page          {:8.1} ms", frame(&mut r, Some(Action::Edit(Edit::Rotate { pages: vec![5], turns: 1 }))));
        let n = r.doc().page_count();
        let odd: Vec<usize> = (0..n).filter(|i| i % 2 == 1).collect();
        let order = crate::logic::reorder(n, &odd, 0);
        println!("move every second page {:8.1} ms", frame(&mut r, Some(Action::Edit(Edit::Reorder(order)))));
        r.settle();
        r.app.panel = crate::app::Panel::Comments;
        println!("Comments, first frame  {:8.1} ms", frame(&mut r, None));
        println!("Comments, later frame  {:8.1} ms", frame(&mut r, None));
        r.app.panel = crate::app::Panel::Search;
        for query in ["lazy dog", "line 44"] {
            r.doc().search.query = query.into();
            r.app.worker.request(pdf_render::Request::Search { query: query.into() });
            r.doc().search.done = None;
            let t = Instant::now();
            let mut worst = 0f64;
            while r.doc().search.done.is_none() {
                worst = worst.max(frame(&mut r, None));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            println!("search {query:9} {:5} hits {:8.1} ms, slowest frame {worst:.1} ms", r.doc().search.hits.len(), ms(t));
        }
        r.no_errors();
    }
}

#[test]
fn typing_works_right_after_opening_the_search() {
    let mut r = Robot::blank(1);
    // The magnifier at the bottom of the rail; no idle frames in between.
    let origin = r.size.to_pos2() - r.doc().view.viewport;
    r.click_at(egui::pos2(22.0, origin.y + 4.0 + 3.5 * 36.0));
    assert_eq!(r.app.panel, Panel::Search);
    r.step(vec![Event::Text("a".into())]);
    r.step(vec![Event::Text("b".into())]);
    assert_eq!(r.doc().search.query, "ab");
}

#[test]
fn a_line_of_the_page_can_be_changed() {
    let mut r = Robot::new(with_text("The quick brown fox"));
    r.tool(Tool::EditText);
    let l = r.doc().lines(0)[0].clone();
    let (x, y) = (l.rect.x0 + 10.0, (l.rect.y0 + l.rect.y1) / 2.0);
    r.click(0, x, y);
    assert_eq!(r.doc().box_edit.as_ref().unwrap().text, "The quick brown fox");
    // Nothing typed, nothing changed.
    r.key(Key::Enter, Modifiers::NONE);
    assert!(r.doc().box_edit.is_none() && !r.app.has_unsaved());

    r.click(0, x, y);
    r.doc().box_edit.as_mut().unwrap().text = "The slow brown fox sleeps".into();
    r.key(Key::Enter, Modifiers::NONE);
    r.no_errors();
    assert!(r.app.has_unsaved());
    assert_eq!(r.doc().lines(0)[0].text, "The slow brown fox sleeps");
    assert_eq!(r.app.tool, Tool::EditText, "ready for the next line");
    // Copying and searching see the new words.
    r.app.actions.push(Action::SetTool(Tool::Select));
    r.until("the new text", |a| a.doc.as_ref().is_some_and(|d| d.texts.contains_key(&0)));
    r.double_click(0, x, y);
    assert_eq!(r.doc().selected_text().trim(), "The");

    r.app.actions.push(Action::Undo);
    r.until("the old text", |a| a.doc.as_ref().is_some_and(|d| !d.session.can_undo()));
    assert_eq!(r.doc().lines(0)[0].text, "The quick brown fox");

    // Where there is no text, a message says so.
    r.tool(Tool::EditText);
    r.click(0, 200.0, 250.0);
    assert!(r.doc().box_edit.is_none());
    assert!(r.app.toasts.iter().any(|t| t.error));
}

#[test]
fn a_line_looks_the_same_while_it_is_changed() {
    let mut r = Robot::new(with_text("The quick brown fox"));
    r.tool(Tool::EditText);
    let l = r.doc().lines(0)[0].clone();
    let y = (l.rect.y0 + l.rect.y1) / 2.0;
    r.click(0, l.rect.x0 + 10.0, y);
    r.step(vec![]);
    let shown = |a: &crate::app::App, text: &str| {
        let b = a.doc.as_ref().and_then(|d| d.box_edit.as_ref()).expect("still open");
        b.live.as_ref().and_then(|l| l.band.as_ref()).is_some_and(|b| b.text == text)
    };
    // The page itself shows the old text, so nothing is drawn until something is typed.
    assert!(r.doc().box_edit.as_ref().unwrap().live.as_ref().unwrap().band.is_none());
    r.step(vec![Event::Text(" 你好".into())]);
    r.until("the typed text", |a| shown(a, "The quick brown fox 你好"));

    // A click between two letters of the page puts the cursor there.
    let stops = r.doc().session.editor.line_stops(0, 0, &l.text, "The quick brown fox 你好").unwrap().unwrap();
    r.click(0, stops[10] + 0.3, y);
    r.step(vec![Event::Text("very ".into())]);
    let now = "The quick very brown fox 你好";
    assert_eq!(r.doc().box_edit.as_ref().unwrap().text, now);
    r.until("the second change", |a| shown(a, now));

    // The new words stay in view while the page is drawn again.
    r.key(Key::Enter, Modifiers::NONE);
    r.no_errors();
    assert_eq!(r.doc().lines(0)[0].text, now);
    r.until("the page", |a| a.doc.as_ref().is_some_and(|d| d.line_ghost.is_none() && d.tex.get(&0).is_some_and(|t| t.rev == d.session.rev)));

    // Emptied and filled again.
    r.click(0, l.rect.x0 + 10.0, y);
    r.key(Key::A, Modifiers::COMMAND);
    r.key(Key::Backspace, Modifiers::NONE);
    r.until("an empty line", |a| shown(a, ""));
    r.step(vec![Event::Text("New".into())]);
    r.key(Key::Enter, Modifiers::NONE);
    assert_eq!(r.doc().lines(0)[0].text, "New");
    r.no_errors();
}

#[test]
fn dragging_with_the_hand_moves_the_page_with_the_pointer() {
    let mut r = Robot::blank(4);
    for button in [PointerButton::Primary, PointerButton::Middle] {
        r.tool(if button == PointerButton::Primary { Tool::Hand } else { Tool::Select });
        r.app.actions.push(Action::ZoomTo(3.0 * crate::logic::ZOOM_100));
        r.settle();
        r.app.actions.push(Action::GoTo(1));
        r.settle();
        let origin = r.size.to_pos2() - r.doc().view.viewport;
        let mut at = origin + vec2(300.0, 300.0);
        r.time += 1.0;
        r.step(vec![Event::PointerMoved(at)]);
        let press = |pos, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
        r.step(vec![press(at, true)]);
        // Past the distance that tells a drag from a click.
        at += vec2(-10.0, -10.0);
        r.step(vec![Event::PointerMoved(at)]);
        r.step(vec![]);
        let start = r.doc().view.offset;
        let mut before = start;
        let mut moved = Vec2::ZERO;
        for i in 0..12 {
            // Uneven steps and pauses, as by hand.
            let step = [vec2(-9.0, -14.0), vec2(-2.0, -5.0), Vec2::ZERO][i % 3];
            at += step;
            moved += step;
            r.step(if step == Vec2::ZERO { vec![] } else { vec![Event::PointerMoved(at)] });
            let now = r.doc().view.offset;
            assert!(now.y >= before.y && now.x >= before.x, "{button:?}: went back from {before:?} to {now:?}");
            before = now;
        }
        r.step(vec![]);
        let off = r.doc().view.offset - start + moved;
        assert!(off.abs().max_elem() < 1.0, "{button:?}: the page is {off:?} away from the pointer");
        r.step(vec![press(at, false)]);
        r.settle();
    }
}
