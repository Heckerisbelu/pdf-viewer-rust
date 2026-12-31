//! Runs against the real PDFium library in vendor/pdfium.

use lopdf::{Dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream, dictionary};
use pdf_core::{Editor, FieldValue, NewAnnot, Pt, Rect};
use pdf_render::*;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn load_library() {
    let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium");
    let dirs = ["missing", "win-x64/bin", "mac-arm64/lib", "mac-x64/lib", "mac-univ/lib"].map(|d| vendor.join(d));
    init(&dirs).unwrap();
}

struct Page {
    content: &'static str,
    rotate: i64,
    crop: Option<[i64; 4]>,
    annots: Vec<Dictionary>,
}

fn text_page(content: &'static str) -> Page {
    Page { content, rotate: 0, crop: None, annots: vec![] }
}

/// Pages are 200 x 300 pt with Helvetica as /F1 and a red 1 x 1 image as /Im1.
fn build(pages: Vec<Page>) -> Document {
    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });
    let image = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        vec![255, 0, 0],
    ));
    let resources = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font },
        "XObject" => dictionary! { "Im1" => image },
    });
    let mut kids: Vec<Object> = vec![];
    let mut fields: Vec<Object> = vec![];
    for p in pages {
        let content = doc.add_object(Stream::new(Dictionary::new(), p.content.as_bytes().to_vec()));
        let mut annots: Vec<Object> = vec![];
        for mut a in p.annots {
            if let Ok(Object::Stream(_)) = a.get(b"N") {
                let appearance = a.remove(b"N").unwrap();
                let id = doc.add_object(appearance);
                a.set("AP", dictionary! { "N" => id });
            }
            let widget = a.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Widget");
            let id = doc.add_object(a);
            annots.push(id.into());
            if widget {
                fields.push(id.into());
            }
        }
        let mut page = dictionary! {
            "Type" => "Page", "Parent" => tree, "Contents" => content, "Rotate" => p.rotate, "Annots" => annots,
        };
        if let Some(c) = p.crop {
            page.set("CropBox", c.map(Object::Integer).to_vec());
        }
        kids.push(doc.add_object(page).into());
    }
    let count = kids.len() as i64;
    let tree_dict = dictionary! {
        "Type" => "Pages", "Kids" => kids, "Count" => count, "Resources" => resources,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
    };
    doc.set_object(tree, tree_dict);
    let form = dictionary! { "Fields" => fields, "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } } };
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree, "AcroForm" => form });
    doc.trailer.set("Root", catalog);
    doc.trailer.set("ID", vec![Object::string_literal("0123456789abcdef"), Object::string_literal("0123456789abcdef")]);
    doc
}

fn bytes(mut doc: Document) -> Vec<u8> {
    let mut out = vec![];
    doc.save_to(&mut out).unwrap();
    out
}

fn worker_for(pages: Vec<Page>) -> Worker {
    show(bytes(build(pages)))
}

fn show(pdf: Vec<u8>) -> Worker {
    load_library();
    let worker = Worker::spawn(Box::new(|| {}));
    worker.set_document(7, Arc::new(pdf));
    worker
}

/// Collects replies until `n` have arrived.
fn wait(worker: &Worker, n: usize) -> Vec<Reply> {
    let start = Instant::now();
    let mut replies = vec![];
    while replies.len() < n {
        assert!(start.elapsed() < Duration::from_secs(30), "only {} of {n} replies", replies.len());
        replies.extend(worker.poll());
        std::thread::sleep(Duration::from_millis(2));
    }
    replies
}

struct Image {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Image {
    /// Colour at a view-space point of a page drawn at 1 pixel per point.
    fn at(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width + x) * 4;
        self.rgba[i..i + 4].try_into().unwrap()
    }
    fn dark_pixels(&self, r: Rect) -> usize {
        let mut n = 0;
        for y in r.y0 as usize..r.y1 as usize {
            for x in r.x0 as usize..r.x1 as usize {
                n += (self.at(x, y)[..3].iter().all(|c| *c < 128)) as usize;
            }
        }
        n
    }
}

fn render(worker: &Worker, page: usize, scale: f32) -> Image {
    worker.request(Request::Page { page, scale, thumbnail: false });
    match wait(worker, 1).pop() {
        Some(Reply::Page { rev: 7, page: p, scale: s, thumbnail: false, width, height, rgba }) if p == page => {
            assert_eq!(s, scale);
            assert_eq!(rgba.len(), width * height * 4);
            Image { width, height, rgba }
        }
        Some(Reply::Error { message, .. }) => panic!("{message}"),
        _ => panic!("unexpected reply"),
    }
}

fn text(worker: &Worker, page: usize) -> Arc<PageText> {
    worker.request(Request::Text { page });
    match wait(worker, 1).pop() {
        Some(Reply::Text { text, .. }) => text,
        _ => panic!("unexpected reply"),
    }
}

fn hits(worker: &Worker, query: &str) -> Vec<SearchHit> {
    worker.request(Request::Search { query: query.into() });
    match wait(worker, 1).pop() {
        Some(Reply::Search { query: q, hits, .. }) if q == query => hits,
        _ => panic!("unexpected reply"),
    }
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255; 4];

#[test]
fn a_missing_library_is_reported_with_the_places_searched() {
    // `init` keeps an already loaded library, so look at the path list in a new process.
    if std::env::var_os("PDF_RENDER_NO_LIBRARY").is_some() {
        let e = init(&["no/such/dir".into(), "other".into()]).unwrap_err().to_string();
        assert!(e.contains("such") && e.contains("other") && e.contains("pdfium"), "{e}");
        assert!(matches!(normalize(vec![], None), Err(OpenError::Damaged(_))));
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_missing_library_is_reported_with_the_places_searched"])
        .env("PDF_RENDER_NO_LIBRARY", "1")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn colours_images_and_background_are_right() {
    // Blue square at the top left, red image at the bottom right.
    let w = worker_for(vec![text_page("0 0 1 rg 10 250 40 40 re f q 40 0 0 40 150 10 cm /Im1 Do Q")]);
    let i = render(&w, 0, 1.0);
    assert_eq!((i.width, i.height), (200, 300));
    assert_eq!((i.at(30, 30), i.at(170, 270), i.at(100, 150)), (BLUE, RED, WHITE));
    let i = render(&w, 0, 2.5);
    assert_eq!((i.width, i.height), (500, 750));
}

#[test]
fn extreme_zoom_is_limited() {
    let w = worker_for(vec![text_page("0 0 1 rg 10 250 40 40 re f")]);
    let i = render(&w, 0, 500.0);
    assert!(i.width * i.height < 25_000_000 && i.height <= 8192);
}

#[test]
fn part_of_a_page_matches_the_same_part_of_the_whole() {
    let square = dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4, "Rect" => vec![110.into(), 170.into(), 160.into(), 190.into()],
        "N" => Object::Stream(Stream::new(
            dictionary! { "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()] },
            b"1 0 0 rg 0 0 50 20 re f".to_vec(),
        )),
    };
    let content = "BT /F1 40 Tf 60 100 Td (Hg) Tj ET 0 0 1 rg 10 150 90 40 re f";
    for rotate in [0, 90] {
        let page = Page { content, rotate, crop: Some([10, 20, 190, 280]), annots: vec![square.clone()] };
        let w = worker_for(vec![page]);
        let whole = render(&w, 0, 4.0);
        let area = Area { x: 201, y: 333, width: 300, height: 5000 };
        w.request(Request::Detail { page: 0, scale: 4.0, area });
        let Some(Reply::Detail { rev: 7, page: 0, area: got, rgba, .. }) = wait(&w, 1).pop() else { panic!() };
        assert_eq!(got, Area { height: whole.height - 333, ..area });
        let part = Image { width: got.width, height: got.height, rgba };
        for y in 0..got.height {
            for x in 0..got.width {
                let (a, b) = (part.at(x, y), whole.at(x + 201, y + 333));
                assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2), "{x},{y}: {a:?} {b:?} rotation {rotate}");
            }
        }
    }
    // Far beyond what a whole page can be drawn at: inside the blue square.
    let w = worker_for(vec![text_page("0 0 1 rg 10 250 40 40 re f")]);
    let at = |v: f32| (v * 120.0) as usize;
    w.request(Request::Detail { page: 0, scale: 120.0, area: Area { x: at(49.0), y: at(30.0), width: 240, height: 100 } });
    let Some(Reply::Detail { area, rgba, .. }) = wait(&w, 1).pop() else { panic!() };
    let part = Image { width: area.width, height: area.height, rgba };
    assert_eq!((part.at(100, 50), part.at(140, 50)), (BLUE, WHITE), "the edge is sharp and in place");
}

#[test]
fn rotation_and_crop_box_apply_to_pixels_and_text_alike() {
    for (rotate, size) in [(0, (100, 200)), (90, (200, 100)), (180, (100, 200)), (270, (200, 100))] {
        let page = Page {
            content: "BT /F1 40 Tf 60 100 Td (H) Tj ET",
            rotate,
            crop: Some([50, 50, 150, 250]),
            annots: vec![],
        };
        let w = worker_for(vec![page]);
        let image = render(&w, 0, 1.0);
        assert_eq!((image.width, image.height), size, "rotation {rotate}");
        let t = text(&w, 0);
        let h = t.chars.iter().find(|c| c.ch == 'H').unwrap().rect;
        assert!(h.x0 >= 0.0 && h.y0 >= 0.0 && h.x1 <= size.0 as f32 && h.y1 <= size.1 as f32, "{h:?}");
        // Every dark pixel of the page lies inside the box reported for the letter.
        let all = Rect { x0: 0.0, y0: 0.0, x1: size.0 as f32, y1: size.1 as f32 };
        let inside = image.dark_pixels(h.expand(1.0));
        assert!(inside > 100 && inside == image.dark_pixels(all), "rotation {rotate}: {inside}");
    }
}

#[test]
fn form_fields_and_annotations_are_drawn() {
    let appearance = |content: &str| {
        let dict = dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()],
        };
        Object::Stream(Stream::new(dict, content.as_bytes().to_vec()))
    };
    let field = dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("name"),
        "V" => Object::string_literal("x"), "DA" => Object::string_literal("/Helv 12 Tf 0 g"), "F" => 4,
        "Rect" => vec![10.into(), 270.into(), 60.into(), 290.into()],
        "N" => appearance("0 0 1 rg 0 0 50 20 re f"),
    };
    let square = dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "F" => 4,
        "Rect" => vec![110.into(), 270.into(), 160.into(), 290.into()],
        "N" => appearance("1 0 0 rg 0 0 50 20 re f"),
    };
    let w = worker_for(vec![Page { content: "", rotate: 0, crop: None, annots: vec![field, square] }]);
    let i = render(&w, 0, 1.0);
    assert_eq!((i.at(35, 20), i.at(135, 20)), (BLUE, RED));
}

const LINES: &str = "BT /F1 12 Tf 20 250 Td (Hello brave world) Tj 0 -16 Td (second LINE here) Tj 0 -16 Td (last) Tj ET";

#[test]
fn text_can_be_selected_as_drawn() {
    let w = worker_for(vec![text_page(LINES)]);
    let t = text(&w, 0);
    let all: String = t.chars.iter().map(|c| c.ch).collect();
    assert_eq!(all.split_whitespace().collect::<Vec<_>>().join(" "), "Hello brave world second LINE here last");
    let of = |ch: char| t.chars.iter().find(|c| c.ch == ch).unwrap().rect;
    let h = of('H');
    // The baseline is 50 pt from the top and the text starts 20 pt from the left.
    assert!(h.contains(Pt::new(22.0, 46.0)) && (h.x0 - 20.0).abs() < 2.0, "{h:?}");
    let s = t.select(Pt::new(0.0, 46.0), Pt::new(190.0, 62.0));
    assert_eq!(s.text.trim_end(), "Hello brave world\nsecond LINE here");
    assert_eq!(s.rects.len(), 2);
    let b = of('b');
    assert_eq!(t.word_at(Pt::new(b.x0 + 1.0, b.y0 + 5.0)).text, "brave");
    assert!(t.is_over_text(Pt::new(b.x0 + 1.0, b.y0 + 5.0)) && !t.is_over_text(Pt::new(150.0, 200.0)));
}

#[test]
fn search_covers_all_pages_and_replaces_earlier_searches() {
    let mut pages = vec![text_page(LINES)];
    pages.extend((0..30).map(|_| text_page("BT /F1 12 Tf 20 250 Td (nothing) Tj ET")));
    pages.push(text_page("BT /F1 12 Tf 20 250 Td (Line of the end) Tj ET"));
    let w = worker_for(pages);
    let found = hits(&w, "line");
    assert_eq!(found.iter().map(|h| h.page).collect::<Vec<_>>(), [0, 31]);
    let r = found[0].rects[0];
    assert!(found[0].rects.len() == 1 && r.contains(Pt::new((r.x0 + r.x1) / 2.0, 62.0)), "{r:?}");
    assert_eq!(hits(&w, "world second")[0].rects.len(), 2);
    assert!(hits(&w, "absent").is_empty());
    assert!(hits(&w, " ").is_empty());

    w.request(Request::Search { query: "nothing".into() });
    w.request(Request::Search { query: "END".into() });
    std::thread::sleep(Duration::from_millis(500));
    let last = w.poll().pop();
    assert!(matches!(last, Some(Reply::Search { query, hits, .. }) if query == "END" && hits.len() == 1));
}

#[test]
fn outline_survives_loops() {
    let mut doc = build(vec![text_page(""), text_page("")]);
    let pages: Vec<_> = doc.page_iter().collect();
    let (root, a, b, child) = (doc.new_object_id(), doc.new_object_id(), doc.new_object_id(), doc.new_object_id());
    let dest = |p: usize| vec![pages[p].into(), "Fit".into()];
    doc.set_object(root, dictionary! { "Type" => "Outlines", "First" => a, "Last" => b, "Count" => 2 });
    doc.set_object(a, dictionary! {
        "Title" => Object::string_literal("One"), "Parent" => root, "Next" => b, "Dest" => dest(0),
        "First" => child, "Last" => child, "Count" => 1,
    });
    doc.set_object(child, dictionary! { "Title" => Object::string_literal("Inner"), "Parent" => a, "First" => a });
    // The last item points back to the first.
    doc.set_object(b, dictionary! {
        "Title" => Object::string_literal("Two"), "Parent" => root, "Next" => a,
        "A" => dictionary! { "S" => "GoTo", "D" => dest(1) },
    });
    doc.catalog_mut().unwrap().set("Outlines", root);
    load_library();
    let w = Worker::spawn(Box::new(|| {}));
    w.set_document(1, Arc::new(bytes(doc)));
    w.request(Request::Outline);
    let Some(Reply::Outline { items, .. }) = wait(&w, 1).pop() else { panic!() };
    let list: Vec<_> = items.iter().map(|i| (i.title.as_str(), i.page)).collect();
    assert_eq!(list, [("One", Some(0)), ("Two", Some(1))]);
    assert_eq!((items[0].children[0].title.as_str(), items[0].children[0].page), ("Inner", None));
}

#[test]
fn only_wanted_work_is_done_and_in_the_right_order() {
    let w = worker_for((0..40).map(|_| text_page(LINES)).collect());
    for page in 0..20 {
        w.request(Request::Page { page, scale: 0.2, thumbnail: true });
        w.request(Request::Page { page, scale: 0.2, thumbnail: true });
    }
    w.request(Request::Page { page: 1, scale: 1.0, thumbnail: false });
    w.request(Request::Page { page: 1, scale: 2.0, thumbnail: false });
    w.request(Request::Page { page: 2, scale: 1.0, thumbnail: false });
    let replies = wait(&w, 22);
    let order: Vec<_> = replies
        .iter()
        .map(|r| match r {
            Reply::Page { page, thumbnail, .. } => (*page, *thumbnail),
            _ => panic!(),
        })
        .collect();
    let full: Vec<_> = order.iter().filter(|o| !o.1).map(|o| o.0).collect();
    assert!(full == [2, 1] || full == [1, 2], "{order:?}");
    // Queued thumbnails wait for the full pages (a few may finish before those are asked for).
    assert!(order.last().unwrap().1);
    std::thread::sleep(Duration::from_millis(100));
    assert!(w.poll().is_empty(), "duplicates were rendered");

    // Work for an old revision is never delivered after a switch.
    for page in 0..40 {
        w.request(Request::Page { page, scale: 3.0, thumbnail: false });
    }
    let _ = w.poll();
    w.set_document(8, Arc::new(bytes(build(vec![text_page("")]))));
    let _ = w.poll();
    w.request(Request::Page { page: 0, scale: 1.0, thumbnail: false });
    assert!(matches!(wait(&w, 1)[..], [Reply::Page { rev: 8, page: 0, .. }]));
}

#[test]
fn broken_pages_and_files_are_reported_once_and_do_not_stop_the_thread() {
    let w = worker_for(vec![text_page("0 0 1 rg 10 250 40 40 re f")]);
    w.request(Request::Page { page: 5, scale: 1.0, thumbnail: false });
    assert!(matches!(&wait(&w, 1)[..], [Reply::Error { rev: 7, page: Some(5), message }] if message.starts_with("Page 6")));
    w.request(Request::Page { page: 5, scale: 1.0, thumbnail: false });
    assert_eq!(render(&w, 0, 1.0).at(30, 30), BLUE);

    w.set_document(9, Arc::new(b"not a pdf".to_vec()));
    assert!(matches!(wait(&w, 1)[..], [Reply::Error { rev: 9, page: None, .. }]));
    w.set_document(7, Arc::new(bytes(build(vec![text_page("0 0 1 rg 10 250 40 40 re f")]))));
    assert_eq!(render(&w, 0, 1.0).at(30, 30), BLUE);
}

#[test]
fn wake_is_called_and_dropping_the_worker_ends_its_thread() {
    load_library();
    let (tx, rx) = std::sync::mpsc::channel();
    let w = Worker::spawn(Box::new(move || tx.send(()).unwrap()));
    w.request(Request::Outline); // no document yet: ignored
    w.set_document(1, Arc::new(bytes(build(vec![text_page(LINES)]))));
    w.request(Request::Text { page: 0 });
    rx.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(w.poll().len(), 1);
    drop(w);
    // The thread owned the sender, so it is gone once the thread has ended.
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_err_and(|e| e == std::sync::mpsc::RecvTimeoutError::Disconnected));
}

fn encrypted(user_password: &str, permissions: Permissions) -> Vec<u8> {
    let mut doc = build(vec![text_page(LINES)]);
    let state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner",
        user_password,
        key_length: 128,
        permissions,
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    bytes(doc)
}

#[test]
fn intact_files_are_returned_unchanged() {
    load_library();
    let original = bytes(build(vec![text_page(LINES)]));
    let n = normalize(original.clone(), None).unwrap();
    assert!(n.bytes == original && !n.was_encrypted && !n.changes_restricted);
}

#[test]
fn passwords_are_checked_and_removed() {
    load_library();
    let locked = encrypted("s3cret", Permissions::all());
    assert!(matches!(normalize(locked.clone(), None), Err(OpenError::PasswordRequired)));
    assert!(matches!(normalize(locked.clone(), Some("nope")), Err(OpenError::WrongPassword)));
    assert!(matches!(normalize(locked.clone(), Some("a\0b")), Err(OpenError::WrongPassword)));
    let n = normalize(locked, Some("s3cret")).unwrap();
    assert!(n.was_encrypted);
    let w = Worker::spawn(Box::new(|| {}));
    w.set_document(7, Arc::new(n.bytes));
    assert_eq!(hits(&w, "brave").len(), 1);
}

#[test]
fn author_restrictions_are_noticed() {
    load_library();
    let restricted = encrypted("", Permissions::PRINTABLE);
    let n = normalize(restricted.clone(), None).unwrap();
    assert!(n.was_encrypted && n.changes_restricted && !n.printing_restricted);
    assert!(!normalize(restricted, Some("owner")).unwrap().changes_restricted);

    let restricted = encrypted("", Permissions::MODIFIABLE);
    let n = normalize(restricted.clone(), None).unwrap();
    assert!(!n.changes_restricted && n.printing_restricted);
    assert!(!normalize(restricted, Some("owner")).unwrap().printing_restricted);
}

#[test]
fn damaged_files_are_repaired_or_refused() {
    load_library();
    assert!(matches!(normalize(b"hello".to_vec(), None), Err(OpenError::Damaged(_))));
    // Without its cross-reference table the file can only be read by scanning it.
    let mut cut = bytes(build(vec![text_page(LINES)]));
    let end = cut.windows(4).rposition(|w| w == b"xref").unwrap();
    cut.truncate(end);
    cut.extend(b"trailer\n<</Root 7 0 R>>\n");
    let root = {
        let doc = build(vec![text_page(LINES)]);
        doc.trailer.get(b"Root").unwrap().as_reference().unwrap().0
    };
    let fixed = String::from_utf8_lossy(&cut).replace("/Root 7 0 R", &format!("/Root {root} 0 R"));
    let n = normalize(fixed.into_bytes(), None).unwrap();
    assert!(!n.was_encrypted);
    let w = Worker::spawn(Box::new(|| {}));
    w.set_document(7, Arc::new(n.bytes));
    assert_eq!(hits(&w, "brave").len(), 1);
}

const BLACK: [u8; 3] = [0; 3];

/// Text boxes, one below the other, 40 pt apart.
fn with_boxes(lines: &[&str], size: f32, rotate: i32) -> anyhow::Result<Editor> {
    let mut e = Editor::new_blank(400.0, 40.0 * lines.len() as f32 + 20.0)?;
    e.rotate_pages(&[0], rotate)?;
    for (i, l) in lines.iter().enumerate() {
        let y0 = 10.0 + 40.0 * i as f32;
        let rect = Rect { x0: 10.0, y0, x1: 390.0, y1: y0 + 30.0 };
        e.add_annotation(0, &NewAnnot::Text { rect, text: (*l).into(), size, color: BLACK })?;
    }
    Ok(e)
}

/// Skips a test, visibly, on a computer without fonts for these characters.
fn has_fonts(sample: &str) -> bool {
    let found = with_boxes(&[sample], 12.0, 0).is_ok();
    if !found {
        println!("SKIPPED: no installed font has all of “{sample}”");
    }
    found
}

fn embedded_fonts(pdf: &[u8]) -> Vec<Dictionary> {
    let doc = Document::load_mem(pdf).unwrap();
    let all = doc.objects.values().filter_map(|o| o.as_dict().ok());
    all.filter(|d| d.get(b"Subtype").and_then(Object::as_name).is_ok_and(|n| n == b"Type0")).cloned().collect()
}

fn page_string(w: &Worker) -> String {
    text(w, 0).chars.iter().map(|c| c.ch).collect()
}

#[test]
fn east_asian_text_boxes_look_right_and_can_be_copied_without_the_font() {
    let lines = [
        "简体中文：你好，世界！",
        "繁體中文「測試」（一）",
        "Mixed 中文 and English 123",
        "日本語のテキスト、カタカナ",
        "한국어 문서",
        "𠀀𠀁 Ελληνικά Кириллица",
    ];
    let lines: Vec<&str> = lines.into_iter().filter(|l| has_fonts(l)).collect();
    if lines.is_empty() {
        return;
    }
    for rotate in 0..4 {
        let mut e = with_boxes(&lines, 16.0, rotate).unwrap();
        assert_eq!(e.annotations(0).unwrap()[0].contents, lines[0]);
        let pdf = e.to_bytes().unwrap();
        assert!(pdf.len() < 400_000, "{} bytes: whole fonts were embedded", pdf.len());
        for f in embedded_fonts(&pdf) {
            assert!(f.has(b"ToUnicode") && f.get(b"Encoding").unwrap().as_name().unwrap() == b"Identity-H");
        }
        // Text boxes are annotations; flattened, their text belongs to the page.
        let mut e = Editor::open(&pdf).unwrap();
        e.flatten().unwrap();
        let w = show(e.to_bytes().unwrap());
        let found = page_string(&w);
        for l in &lines {
            assert!(found.contains(l), "{l:?} is not in {found:?} (rotation {rotate})");
            assert_eq!(hits(&w, l).len(), 1, "{l}");
        }
    }
}

#[test]
fn east_asian_characters_are_drawn_not_replaced_by_boxes() {
    // Every character by itself: a missing-glyph box would look the same for several.
    let sample = "中文测试国龍，。「한あ";
    if !has_fonts(sample) {
        return;
    }
    let each: Vec<String> = sample.chars().map(String::from).collect();
    let mut e = with_boxes(&each.iter().map(String::as_str).collect::<Vec<_>>(), 24.0, 0).unwrap();
    let image = render(&show(e.to_bytes().unwrap()), 0, 1.0);
    let mut seen: Vec<Vec<[u8; 4]>> = vec![];
    for (i, c) in each.iter().enumerate() {
        let area = Rect { x0: 10.0, y0: 10.0 + 40.0 * i as f32, x1: 40.0, y1: 40.0 + 40.0 * i as f32 };
        assert!(image.dark_pixels(area) > 3, "{c} left no ink");
        let pixels = (area.y0 as usize..area.y1 as usize).flat_map(|y| (10..40).map(move |x| (x, y)));
        let pixels: Vec<_> = pixels.map(|(x, y)| image.at(x, y)).collect();
        assert!(!seen.contains(&pixels), "{c} looks like another character");
        seen.push(pixels);
    }
}

#[test]
fn changing_a_chinese_text_box_leaves_one_small_font_behind() {
    if !has_fonts("中文改后的字移动") {
        return;
    }
    let mut e = with_boxes(&["中文"], 16.0, 0).unwrap();
    let id = e.annotations(0).unwrap()[0].id;
    let objects = |e: &mut Editor| Document::load_mem(&e.to_bytes().unwrap()).unwrap().objects.len();
    let count = objects(&mut e);
    e.set_annotation_text(0, id, "改后的字").unwrap();
    e.move_annotation(0, id, 5.0, 3.0).unwrap();
    e.resize_annotation(0, id, Rect { x0: 20.0, y0: 5.0, x1: 200.0, y1: 50.0 }).unwrap();
    e.set_annotation_color(0, id, [200, 0, 0]).unwrap();
    let pdf = e.to_bytes().unwrap();
    assert_eq!((embedded_fonts(&pdf).len(), objects(&mut e)), (1, count));
    let mut flat = Editor::open(&pdf).unwrap();
    flat.flatten().unwrap();
    assert_eq!(page_string(&show(flat.to_bytes().unwrap())).trim(), "改后的字");
    // Text that no longer needs it drops the font; so does deleting.
    e.set_annotation_text(0, id, "plain").unwrap();
    assert!(embedded_fonts(&e.to_bytes().unwrap()).is_empty());
    e.set_annotation_text(0, id, "移动").unwrap();
    e.delete_annotation(0, id).unwrap();
    assert!(embedded_fonts(&e.to_bytes().unwrap()).is_empty());
}

#[test]
fn chinese_wraps_inside_its_box() {
    if !has_fonts("今天天气很好，我们一起去公园散步") {
        return;
    }
    let mut e = Editor::new_blank(200.0, 300.0).unwrap();
    let rect = Rect { x0: 20.0, y0: 20.0, x1: 104.0, y1: 30.0 };
    let long = "今天天气很好，我们一起去公园散步。".repeat(2);
    e.add_annotation(0, &NewAnnot::Text { rect, text: long.clone(), size: 16.0, color: BLACK }).unwrap();
    let grown = e.annotations(0).unwrap()[0].rect;
    // Five characters of 16 pt fit into the 80 pt between the margins.
    assert!(grown.height() > 7.0 * 16.0, "{grown:?}");
    e.flatten().unwrap();
    let w = show(e.to_bytes().unwrap());
    let t = text(&w, 0);
    let boxed = t.chars.iter().filter(|c| c.rect.width() > 0.0);
    assert!(boxed.clone().all(|c| c.rect.x0 >= 20.0 && c.rect.x1 <= 104.5 && c.rect.y1 <= grown.y1 + 2.0));
    let all: String = boxed.map(|c| c.ch).filter(|c| !c.is_whitespace()).collect();
    assert_eq!(all, long);
    for (a, b) in t.chars.iter().zip(&t.chars[1..]) {
        assert!(a.ch != '\n' || !"，。".contains(b.ch), "a line starts with {}", b.ch);
    }
    // The wrapped sentence is found although it spans lines.
    assert_eq!(hits(&w, "我们一起去公园").len(), 2);
    assert!(hits(&w, "我们一起去公园")[0].rects.len() >= 2);
    let c = t.chars.iter().find(|c| c.ch == '公').unwrap().rect;
    let word = t.word_at(Pt::new((c.x0 + c.x1) / 2.0, (c.y0 + c.y1) / 2.0)).text;
    assert!(word.contains('公') && !word.contains(['，', '。']), "{word}");
}

#[test]
fn chinese_form_values_are_stored_drawn_and_read_back() {
    if !has_fonts("张三丰北京市海淀区第一行上海") {
        return;
    }
    let field = |name: &str, y: i64, extra: Dictionary| {
        let mut d = dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "T" => Object::string_literal(name), "F" => 4,
            "DA" => Object::string_literal("/Helv 0 Tf 0 g"), "Rect" => vec![10.into(), y.into(), 190.into(), (y + 40).into()],
        };
        d.extend(&extra);
        d
    };
    let options = || -> Vec<Object> { ["北京", "上海", "Paris"].iter().map(|s| lopdf::text_string(s)).collect() };
    let annots = vec![
        field("name", 250, dictionary! { "FT" => "Tx" }),
        field("address", 200, dictionary! { "FT" => "Tx", "Ff" => 1 << 12 }),
        field("combo", 150, dictionary! { "FT" => "Ch", "Ff" => 1 << 17, "Opt" => options() }),
        field("list", 100, dictionary! { "FT" => "Ch", "Opt" => options() }),
    ];
    let mut e = Editor::open(&bytes(build(vec![Page { content: "", rotate: 0, crop: None, annots }]))).unwrap();
    let values = [
        FieldValue::Text("张三丰 Zhang".into()),
        FieldValue::Text("北京市海淀区\n第一行".into()),
        FieldValue::Choice("上海".into()),
        FieldValue::Choice("北京".into()),
    ];
    let ids: Vec<_> = e.form_widgets(0).unwrap().iter().map(|w| w.id).collect();
    for _ in 0..2 {
        for (id, v) in ids.iter().zip(&values) {
            e.set_field(*id, v).unwrap();
        }
    }
    let pdf = e.to_bytes().unwrap();
    assert_eq!(embedded_fonts(&pdf).len(), 4, "one per field, none left over");
    let raw = Document::load_mem(&pdf).unwrap();
    let stored = raw.get_dictionary(ids[0]).unwrap().get(b"V").unwrap().as_str().unwrap();
    assert!(stored.starts_with(b"\xFE\xFF\x5F\x20"), "UTF-16BE with its mark: {stored:?}");
    let mut e = Editor::open(&pdf).unwrap();
    let read: Vec<_> = e.form_widgets(0).unwrap().into_iter().map(|w| w.value).collect();
    assert_eq!(read, values);

    let image = render(&show(pdf), 0, 1.0);
    for y in [10.0, 60.0, 110.0, 160.0] {
        let r = Rect { x0: 10.0, y0: y, x1: 190.0, y1: y + 40.0 };
        assert!(image.dark_pixels(r) > 20, "the field at {y} is empty");
    }
    e.flatten().unwrap();
    let found = page_string(&show(e.to_bytes().unwrap()));
    for s in ["张三丰 Zhang", "北京市海淀区", "第一行", "上海"] {
        assert!(found.contains(s), "{s} is not in {found:?}");
    }
}

// ---------------------------------------------------------------- damaged files

/// Two pages that use everything the editor looks at.
fn rich() -> Vec<u8> {
    let widget = |name: &str, y: i64, extra: Dictionary| {
        let mut d = dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "T" => Object::string_literal(name), "F" => 4,
            "DA" => Object::string_literal("/Helv 12 Tf 0 g"), "Rect" => vec![10.into(), y.into(), 90.into(), (y + 20).into()],
        };
        d.extend(&extra);
        d
    };
    let s = Object::string_literal;
    let states = dictionary! { "Yes" => Stream::new(dictionary! {}, vec![]), "Off" => Stream::new(dictionary! {}, vec![]) };
    let annots = vec![
        widget("text", 250, dictionary! { "FT" => "Tx", "V" => s("old") }),
        widget("box", 220, dictionary! { "FT" => "Btn", "AS" => "Off", "AP" => dictionary! { "N" => states } }),
        widget("list", 190, dictionary! { "FT" => "Ch", "Ff" => 1 << 17, "Opt" => vec![s("a"), Object::Array(vec![s("b"), s("B")])] }),
        dictionary! { "Subtype" => "Link", "Rect" => vec![10.into(), 10.into(), 60.into(), 30.into()], "Dest" => s("there") },
        dictionary! {
            "Subtype" => "Square", "Rect" => vec![100.into(), 10.into(), 160.into(), 30.into()], "Contents" => s("hi"),
            "C" => vec![1.into(), 0.into(), 0.into()], "StructParent" => 1,
        },
        dictionary! {
            "Subtype" => "Ink", "Rect" => vec![100.into(), 50.into(), 160.into(), 80.into()],
            "InkList" => vec![Object::Array(vec![100.into(), 50.into(), 160.into(), 80.into()])],
        },
    ];
    let mut doc = build(vec![
        Page { content: "BT /F1 12 Tf 10 280 Td (Hello) Tj ET /Im1 Do", rotate: 90, crop: Some([0, 0, 190, 290]), annots },
        text_page("BT /F1 12 Tf 10 280 Td (World) Tj ET"),
        text_page(""),
    ]);
    let pages: Vec<_> = doc.page_iter().collect();
    let to = |p: usize| Object::Array(vec![pages[p].into(), "Fit".into()]);
    let (outlines, item, root) = (doc.new_object_id(), doc.new_object_id(), doc.new_object_id());
    doc.set_object(outlines, dictionary! { "First" => item, "Last" => item, "Count" => 1 });
    doc.set_object(item, dictionary! { "Title" => s("One"), "Parent" => outlines, "Dest" => to(1) });
    let leaf = doc.add_object(dictionary! { "Names" => vec![s("there"), to(2)], "Limits" => vec![s("there"), s("there")] });
    let elem = doc.add_object(dictionary! { "S" => "P", "P" => root, "Pg" => pages[0], "K" => vec![0.into(), 1.into()] });
    let parents = doc.add_object(dictionary! { "Nums" => vec![0.into(), Object::Array(vec![elem.into()]), 1.into(), elem.into()] });
    doc.set_object(root, dictionary! { "Type" => "StructTreeRoot", "K" => vec![elem.into()], "ParentTree" => parents });
    doc.get_dictionary_mut(pages[0]).unwrap().set("StructParents", 0);
    let labels = dictionary! { "Nums" => vec![0.into(), Object::Dictionary(dictionary! { "S" => "r" }), 1.into(), Object::Dictionary(dictionary! { "S" => "D" })] };
    let catalog = doc.catalog_mut().unwrap();
    catalog.set("Outlines", outlines);
    catalog.set("Names", dictionary! { "Dests" => dictionary! { "Kids" => vec![leaf.into()] } });
    catalog.set("StructTreeRoot", root);
    catalog.set("PageLabels", labels);
    bytes(doc)
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Damages a few places the way broken programs and hostile people do.
fn mutate(pdf: &[u8], r: &mut Random) -> Vec<u8> {
    const VALUES: [&str; 16] = [
        "0", "-1", "99999999999", "2147483648", "-2147483649", "1e38", "nan", "null", "[]", "<<>>", "()", "/X", "true", "3 0 R", "7 0 R", "1.5",
    ];
    let mut out = pdf.to_vec();
    for _ in 0..1 + r.below(4) {
        let at = r.below(out.len());
        match r.below(6) {
            0 => out[at] = r.below(256) as u8,
            1 => _ = out.drain(at..(at + 1 + r.below(40)).min(out.len())),
            2 => {
                let part = out[at..(at + 1 + r.below(200)).min(out.len())].to_vec();
                let to = r.below(out.len());
                out.splice(to..to, part);
            }
            _ => {
                // Another value for a number or reference: the damage that gets past parsers.
                let Some(from) = out[at..].iter().position(u8::is_ascii_digit).map(|p| p + at) else { continue };
                let len = out[from..].iter().take_while(|c| c.is_ascii_digit()).count();
                let new = if r.below(2) == 0 { r.below(30).to_string() } else { VALUES[r.below(VALUES.len())].to_owned() };
                out.splice(from..from + len, new.bytes());
            }
        }
    }
    out
}

/// Everything the window may do with a file it managed to open.
fn exercise(editor: &Editor, bytes: &[u8]) {
    let again = || Editor::open(bytes).expect("opened a moment ago");
    let look = |e: &Editor| {
        e.is_signed();
        for p in 0..e.page_count().min(5) {
            let _ = (e.page_geom(p), e.annotations(p), e.links(p), e.form_widgets(p));
            for (i, l) in e.text_lines(p).unwrap_or_default().iter().enumerate().take(3) {
                _ = again().replace_line(p, i, &l.text, "Changed 改");
            }
        }
    };
    look(editor);
    let rect = Rect { x0: 5.0, y0: 5.0, x1: 90.0, y1: 40.0 };
    type Change<'a> = &'a dyn Fn(&mut Editor) -> anyhow::Result<()>;
    let edits: [Change; 8] = [
        &|e| e.delete_pages(&[0]),
        &|e| {
            let other = Editor::open(bytes)?;
            e.insert_document(1, &other).map(drop)
        },
        &|e| e.reorder_pages(&(0..e.page_count()).rev().collect::<Vec<_>>()),
        &|e| e.rotate_pages(&[0], 1),
        &|e| e.flatten(),
        &|e| {
            for w in e.form_widgets(0)? {
                let _ = e.set_field(w.id, &FieldValue::Text("new".into()));
                let _ = e.set_field(w.id, &FieldValue::Checked(true));
                let _ = e.set_field(w.id, &FieldValue::Choice("b".into()));
            }
            Ok(())
        },
        &|e| {
            for a in e.annotations(0)? {
                let _ = e.move_annotation(0, a.id, 3.0, 4.0);
                let _ = e.resize_annotation(0, a.id, rect);
                let _ = e.set_annotation_text(0, a.id, "new");
                let _ = e.set_annotation_color(0, a.id, BLACK);
            }
            e.add_annotation(0, &NewAnnot::Text { rect, text: "Hi".into(), size: 9.0, color: BLACK }).map(drop)
        },
        &|e| {
            for a in e.annotations(0)? {
                e.delete_annotation(0, a.id)?;
            }
            Ok(())
        },
    ];
    let mut results = vec![again().extract_pages(&[0]).and_then(|mut e| e.to_bytes())];
    for edit in edits {
        let mut e = again();
        results.push(edit(&mut e).and_then(|()| e.to_bytes()));
    }
    for (i, b) in results.into_iter().enumerate().filter_map(|(i, b)| Some((i, b.ok()?))) {
        match Editor::open(&b) {
            Ok(e) => look(&e),
            Err(e) => panic!("result {i} cannot be read: {e:#}"),
        }
    }
}

/// `FUZZ_ROUNDS=20000 FUZZ_SEED=2 cargo test --release -p pdf-render mutated` for a long run.
#[test]
fn mutated_files_never_crash_or_hang() {
    load_library();
    let env = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (rounds, seed) = (env("FUZZ_ROUNDS", 250), env("FUZZ_SEED", 1));
    let base = rich();
    exercise(&normalize(base.clone(), None).unwrap().editor, &base);
    let worker = Worker::spawn(Box::new(|| {}));
    let mut opened = 0;
    for round in 0..rounds {
        let mut r = Random((seed << 32 | round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let pdf = mutate(&base, &mut r);
        let start = Instant::now();
        let result = std::panic::catch_unwind(|| {
            normalize(pdf.clone(), None).ok().map(|n| {
                exercise(&n.editor, &n.bytes);
                n.bytes
            })
        });
        let ok = match result {
            Ok(bytes) => bytes,
            Err(_) => {
                let path = std::env::temp_dir().join(format!("pdf-fuzz-{seed}-{round}.pdf"));
                std::fs::write(&path, &pdf).unwrap();
                panic!("round {round} of seed {seed} failed; the file is {}", path.display());
            }
        };
        if let Some(bytes) = ok {
            opened += 1;
            worker.set_document(round + 1, Arc::new(bytes));
            worker.request(Request::Outline);
            worker.request(Request::Text { page: 0 });
            worker.request(Request::Page { page: 0, scale: 0.5, thumbnail: false });
            // The outline comes last; whatever happened before, the thread is still there.
            while !worker.poll().iter().any(|r| matches!(r, Reply::Outline { .. })) {
                assert!(start.elapsed() < Duration::from_secs(20), "round {round} of seed {seed} hangs");
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        assert!(start.elapsed() < Duration::from_secs(20), "round {round} of seed {seed} takes too long");
    }
    println!("{opened} of {rounds} damaged files could still be opened");
    assert!(opened > rounds / 4);
}
/// The window's own thread has 1 MB of stack on Windows.
#[test]
fn deep_nesting_does_not_overflow_the_stack() {
    load_library();
    let mut files = vec![];
    // Arrays in arrays.
    let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    for n in [90, 20_000] {
        let pdf = String::from_utf8_lossy(&bytes(build(vec![text_page("")]))).replace("/Rotate 0", &format!("/X{}", deep(n)));
        files.push(pdf.into_bytes());
    }
    // Chains of objects: page tree, bookmarks, fields and structure.
    const DEPTH: usize = 5000;
    let mut doc = build(vec![text_page(""), text_page("")]);
    let pages: Vec<_> = doc.page_iter().collect();
    let mut chain = |key: &str, extra: Dictionary| {
        let ids: Vec<_> = (0..DEPTH).map(|_| doc.new_object_id()).collect();
        for (i, id) in ids.iter().enumerate() {
            let mut d = extra.clone();
            if let Some(next) = ids.get(i + 1) {
                d.set(key, if key == "First" { Object::Reference(*next) } else { vec![Object::Reference(*next)].into() });
            }
            if i > 0 {
                d.set("Parent", ids[i - 1]);
                d.set("P", ids[i - 1]);
            }
            doc.set_object(*id, d);
        }
        (ids[0], ids[DEPTH - 1])
    };
    let outline = chain("First", dictionary! { "Title" => Object::string_literal("x"), "Count" => 1 });
    let field = chain("Kids", dictionary! { "T" => Object::string_literal("f") });
    let elem = chain("K", dictionary! { "S" => "P", "Pg" => pages[0] });
    let nodes = chain("Kids", dictionary! { "Type" => "Pages", "Count" => 1 });
    doc.get_dictionary_mut(nodes.1).unwrap().set("Kids", vec![pages[0].into(), pages[1].into()]);
    let catalog = doc.catalog_mut().unwrap();
    catalog.set("Outlines", outline.0);
    catalog.set("AcroForm", dictionary! { "Fields" => vec![field.0.into()] });
    catalog.set("StructTreeRoot", elem.0);
    let mut deep_pages = doc.clone();
    files.push(bytes(doc));
    deep_pages.catalog_mut().unwrap().set("Pages", nodes.0);
    files.push(bytes(deep_pages));

    let run = move || {
        for f in files {
            let _ = Editor::open(&f).map(|e| exercise(&e, &f));
            let w = show(f);
            w.request(Request::Outline);
            wait(&w, 1);
        }
    };
    std::thread::Builder::new().stack_size(1 << 20).spawn(run).unwrap().join().unwrap();
}

/// Page text as PDFium reads it, which must agree with what the editor believes.
fn text_of(bytes: &[u8], page: usize) -> String {
    let w = show(bytes.to_vec());
    text(&w, page).chars.iter().map(|c| c.ch).collect()
}

fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect()
}

/// Tries text changes on the PDF files of the folder in `PDF_SAMPLES` and prints what is
/// found: `cargo test -p pdf-render -- --ignored --nocapture samples`.
#[test]
#[ignore = "needs a folder of sample files"]
fn samples_can_be_changed() {
    load_library();
    let folder = PathBuf::from(std::env::var("PDF_SAMPLES").expect("PDF_SAMPLES is set"));
    let started = Instant::now();
    for entry in std::fs::read_dir(folder).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "pdf")) {
        println!("\n=== {}", entry.file_name().to_string_lossy());
        let Ok(n) = normalize(std::fs::read(entry.path()).unwrap(), None) else { continue };
        let Ok(ed) = Editor::open(&n.bytes) else { continue };
        for page in 0..ed.page_count().min(3) {
            let at = Instant::now();
            let lines = ed.text_lines(page).unwrap();
            let time = at.elapsed();
            let before = squeeze(&text_of(&n.bytes, page));
            let unknown = lines.iter().filter(|l| !before.contains(&squeeze(&l.text))).count();
            println!("page {}: {} lines in {time:?}, {unknown} not as PDFium reads them", page + 1, lines.len());
            for (i, l) in lines.iter().enumerate().take(40) {
                if let Some(p) = l.problem {
                    println!("  - {:?}: {p}", l.text);
                    continue;
                }
                // Something in the middle, and more at the end.
                let mut chars: Vec<char> = l.text.chars().collect();
                let half = chars.len() / 2;
                chars[half] = 'Q';
                let new = chars.into_iter().collect::<String>() + " 7新Z";
                let mut e = Editor::open(&n.bytes).unwrap();
                let result = e.replace_line(page, i, &l.text, &new).map(|()| e.to_bytes().unwrap());
                let verdict = match result {
                    Err(e) => format!("REFUSED {e:#}"),
                    Ok(bytes) => {
                        let now = squeeze(&text_of(&bytes, page));
                        let letters = |parts: [&str; 3]| {
                            let mut c: Vec<char> = squeeze(&parts.concat()).chars().collect();
                            c.sort_unstable();
                            c
                        };
                        // Text that now runs into its neighbour is read in mixed order.
                        let again = Editor::open(&bytes).unwrap().text_lines(page).unwrap();
                        if !again.iter().any(|l| l.text.contains(&new)) {
                            println!("  READ BACK DIFFERENTLY: {new:?}");
                        }
                        match (now.contains(&squeeze(&new)), letters([&now, &l.text, ""]) == letters([&before, &new, ""])) {
                            (true, true) => "ok".into(),
                            (false, true) => "ok, but overlaps".into(),
                            (_, false) => "WRONG".to_owned(),
                        }
                    }
                };
                println!("  {verdict}: {:?} {:.1}pt {:?}", l.text, l.size, l.color);
            }
            if started.elapsed() > Duration::from_secs(50) {
                println!("stopped: time is up");
                return;
            }
        }
    }
}
