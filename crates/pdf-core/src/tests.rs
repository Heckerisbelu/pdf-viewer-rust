use crate::doc::*;
use crate::*;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

const RED: Rgb = [255, 0, 0];

fn content(doc: &mut Document, text: &str) -> Object {
    Object::Reference(doc.add_object(Stream::new(Dictionary::new(), text.as_bytes().to_vec())))
}

/// Root -> [page 0, node -> [page 1, page 2 (rotated, cropped)], page 3]; sizes and
/// resources are inherited. Page n's content holds the marker `PAGEn`.
fn nested() -> Document {
    let mut doc = Document::with_version("1.5");
    let root = doc.new_object_id();
    let node = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Roman" });
    let mut pages = vec![];
    for i in 0..4 {
        let c = content(&mut doc, &format!("BT /F1 12 Tf 50 50 Td (PAGE{i}) Tj ET"));
        let parent = if i == 1 || i == 2 { node } else { root };
        pages.push(doc.add_object(dictionary! { "Type" => "Page", "Parent" => parent, "Contents" => c }));
    }
    doc.get_dictionary_mut(pages[2]).unwrap().set("Rotate", 90);
    doc.set_object(node, dictionary! {
        "Type" => "Pages", "Parent" => root, "Count" => 2, "CropBox" => reals(&[10.0, 20.0, 190.0, 280.0]),
        "Kids" => vec![Object::Reference(pages[1]), Object::Reference(pages[2])],
    });
    doc.set_object(root, dictionary! {
        "Type" => "Pages", "Count" => 4, "MediaBox" => reals(&[0.0, 0.0, 200.0, 300.0]),
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        "Kids" => vec![Object::Reference(pages[0]), Object::Reference(node), Object::Reference(pages[3])],
    });
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
    doc.trailer.set("Root", catalog);
    doc
}

fn editor(mut doc: Document) -> Editor {
    let mut bytes = vec![];
    doc.save_to(&mut bytes).unwrap();
    Editor::open(&bytes).unwrap()
}

fn reopen(ed: &mut Editor) -> Editor {
    Editor::open(&ed.to_bytes().unwrap()).unwrap()
}

/// The `PAGEn` markers in page order, and a check that the tree is well formed.
fn order(ed: &Editor) -> Vec<String> {
    let root = get_dict(&ed.doc, ed.dict(catalog_id(&ed.doc).unwrap()).unwrap(), b"Pages").unwrap();
    assert_eq!(get_int(&ed.doc, root, b"Count"), Some(ed.pages.len() as i64));
    ed.pages.iter().map(|p| {
        let c = String::from_utf8_lossy(&ed.doc.get_page_content(*p)).into_owned();
        c.find("PAGE").map_or("blank".into(), |i| c[i + 4..i + 5].to_string())
    }).collect()
}

fn near(a: Rect, b: Rect) -> bool {
    [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 0.02)
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
    Rect { x0, y0, x1, y1 }
}

fn png(w: u32, h: u32, alpha: u8) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 30, alpha]));
    let mut out = std::io::Cursor::new(vec![]);
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn every_annotation() -> Vec<NewAnnot> {
    let r = rect(20.0, 30.0, 80.0, 60.0);
    let stroke = vec![Pt::new(20.0, 30.0), Pt::new(50.0, 60.0), Pt::new(80.0, 30.0)];
    vec![
        NewAnnot::Markup { kind: MarkupKind::Highlight, rects: vec![r, r.translate(0.0, 40.0)], color: RED, contents: "hé 你好".into() },
        NewAnnot::Markup { kind: MarkupKind::Underline, rects: vec![r], color: RED, contents: String::new() },
        NewAnnot::Markup { kind: MarkupKind::StrikeOut, rects: vec![r], color: RED, contents: String::new() },
        NewAnnot::Note { at: Pt::new(20.0, 30.0), contents: "note".into(), color: RED },
        NewAnnot::Text { rect: r, text: "Hello (wörld) — €5".into(), size: 10.0, color: RED },
        NewAnnot::Ink { strokes: vec![stroke.clone(), vec![Pt::new(30.0, 30.0)]], color: RED, width: 3.0, opacity: 0.5 },
        NewAnnot::Rectangle { rect: r, color: RED, fill: Some([0, 0, 255]), width: 2.0 },
        NewAnnot::Ellipse { rect: r, color: RED, fill: None, width: 2.0 },
        NewAnnot::Line { from: Pt::new(20.0, 30.0), to: Pt::new(80.0, 30.0), color: RED, width: 2.0, arrow: true },
        NewAnnot::Image { rect: r, data: png(4, 2, 128) },
        NewAnnot::Signature { rect: r, strokes: vec![vec![Pt::new(0.0, 1.0), Pt::new(0.5, 0.0), Pt::new(1.0, 1.0)]], color: RED, width: 1.5 },
    ]
}

fn form_content(ed: &Editor, id: ObjId) -> String {
    let form = ed.normal_appearance(ed.dict(id).unwrap()).expect("no appearance");
    let Object::Stream(s) = &ed.doc.objects[&form] else { panic!() };
    s.get_plain_content().unwrap().iter().map(|b| *b as char).collect()
}

#[test]
fn reads_inherited_geometry() {
    let ed = editor(nested());
    assert_eq!(ed.page_count(), 4);
    assert_eq!(order(&ed), ["0", "1", "2", "3"]);
    assert_eq!(ed.page_geom(0).unwrap().view_size(), (200.0, 300.0));
    let g = ed.page_geom(2).unwrap();
    assert_eq!((g.left, g.bottom, g.rotate, g.view_size()), (10.0, 20.0, 90, (260.0, 180.0)));
    assert!(ed.page_geom(4).is_err());
}

#[test]
fn every_annotation_round_trips_on_plain_and_rotated_pages() {
    for page in [0, 2] {
        for quarter in 0..4 {
            for a in every_annotation() {
                let mut ed = editor(nested());
                ed.rotate_pages(&[page], quarter).unwrap();
                let id = ed.add_annotation(page, &a).unwrap();
                let ed = reopen(&mut ed);
                let list = ed.annotations(page).unwrap();
                assert_eq!(list.len(), 1, "{a:?}");
                assert_eq!(list[0].id, id);
                let shown = list[0].rect;
                let expected = match &a {
                    NewAnnot::Markup { rects, .. } => rects.iter().copied().reduce(|a, b| a.union(&b)).unwrap(),
                    NewAnnot::Note { .. } => rect(20.0, 30.0, 40.0, 50.0),
                    NewAnnot::Ink { width, .. } => rect(20.0, 30.0, 80.0, 60.0).expand(width / 2.0 + 1.0),
                    NewAnnot::Line { .. } => rect(20.0, 30.0, 80.0, 30.0).expand(9.0),
                    NewAnnot::Text { .. } => rect(20.0, 30.0, 80.0, shown.y1),
                    _ => rect(20.0, 30.0, 80.0, 60.0),
                };
                assert!(near(shown, expected), "{shown:?} {expected:?} {a:?}");
                // The appearance box, turned by its matrix, has the proportions of /Rect.
                let d = ed.dict(id).unwrap();
                let form = ed.dict(ed.normal_appearance(d).unwrap()).unwrap();
                let bbox = get_nums(&ed.doc, form, b"BBox").unwrap();
                assert!((bbox[2] - shown.width()).abs() < 0.02 && (bbox[3] - shown.height()).abs() < 0.02);
                let m = get_nums(&ed.doc, form, b"Matrix").unwrap();
                let up = match ed.page_geom(page).unwrap().rotate { 90 => [0.0, 1.0], 180 => [-1.0, 0.0], 270 => [0.0, -1.0], _ => [1.0, 0.0] };
                assert_eq!(m[..2], up);
                assert_eq!(get_int(&ed.doc, d, b"F"), Some(4));
                assert!(d.has(b"NM") && d.has(b"M"));
            }
        }
    }
}

#[test]
fn moving_and_resizing_keep_geometry_and_rect_together() {
    for page in [0, 2] {
        for a in every_annotation() {
            let mut ed = editor(nested());
            let id = ed.add_annotation(page, &a).unwrap();
            let before = ed.annotations(page).unwrap()[0].clone();
            ed.move_annotation(page, id, 7.0, -11.0).unwrap();
            let mut ed = reopen(&mut ed);
            let moved = ed.annotations(page).unwrap()[0].clone();
            assert!(near(moved.rect, before.rect.translate(7.0, -11.0)), "{a:?}");
            let g = ed.page_geom(page).unwrap();
            let points = |ed: &Editor, key: &[u8]| -> Vec<Pt> {
                let d = ed.dict(id).unwrap();
                let v = get_nums(&ed.doc, d, key).or_else(|| numbers(&ed.doc, &get_array(&ed.doc, d, key)?[0]));
                v.unwrap().chunks(2).map(|c| g.to_view(c[0], c[1])).collect()
            };
            let close = |a: Pt, x: f32, y: f32| assert!((a.x - x).abs() < 0.02 && (a.y - y).abs() < 0.02, "{a:?} {x} {y}");
            match &a {
                NewAnnot::Markup { .. } => close(points(&ed, b"QuadPoints")[0], 27.0, 19.0),
                NewAnnot::Ink { .. } => close(points(&ed, b"InkList")[1], 57.0, 49.0),
                NewAnnot::Line { .. } => close(points(&ed, b"L")[1], 87.0, 19.0),
                _ => {}
            }
            if !before.resizable {
                assert!(ed.resize_annotation(page, id, moved.rect).is_err());
                continue;
            }
            let target = rect(10.0, 10.0, 130.0, 110.0);
            ed.resize_annotation(page, id, target).unwrap();
            assert!(near(ed.annotations(page).unwrap()[0].rect, target), "{a:?}");
            if matches!(a, NewAnnot::Ink { .. }) {
                close(points(&ed, b"InkList")[0], 12.5, 12.5);
                close(points(&ed, b"InkList")[1], 70.0, 107.5);
            }
        }
    }
}

#[test]
fn text_boxes_wrap_grow_and_refuse_unsupported_characters() {
    let mut ed = editor(nested());
    let text = |t: &str| NewAnnot::Text { rect: rect(10.0, 10.0, 70.0, 20.0), text: t.into(), size: 10.0, color: RED };
    let err = ed.add_annotation(0, &text("שלום ok")).unwrap_err().to_string();
    assert!(err.contains('ש') && err.contains('ם'), "{err}");
    let id = ed.add_annotation(0, &text("one two three four five six")).unwrap();
    assert!(form_content(&ed, id).matches("Tj").count() >= 3);
    let r = ed.annotations(0).unwrap()[0].rect;
    assert!(r.height() > 30.0 && r.y0 == 10.0);
    assert!(ed.set_annotation_text(0, id, "नमस्ते").is_err());
    ed.set_annotation_text(0, id, "a (b) \\ c\nnext").unwrap();
    assert!(form_content(&ed, id).contains("(a \\(b\\) \\\\ c) Tj"));
    ed.set_annotation_color(0, id, [0, 0, 255]).unwrap();
    let info = reopen(&mut ed).annotations(0).unwrap()[0].clone();
    assert_eq!((info.color, info.font_size, info.contents.as_str()), (Some([0, 0, 255]), Some(10.0), "a (b) \\ c\nnext"));
}

#[test]
fn text_box_keeps_its_own_orientation_after_the_page_turns() {
    let mut ed = editor(nested());
    let id = ed.add_annotation(0, &NewAnnot::Text { rect: rect(10.0, 10.0, 150.0, 30.0), text: "hello".into(), size: 10.0, color: RED }).unwrap();
    ed.rotate_pages(&[0], 1).unwrap();
    let before = ed.annotations(0).unwrap()[0].rect;
    ed.set_annotation_text(0, id, "hallo").unwrap();
    assert!(near(ed.annotations(0).unwrap()[0].rect, before));
    assert!(before.height() > before.width());
}

#[test]
fn long_words_break_and_no_line_is_too_wide() {
    let mut set = crate::fonts::Typeset::new(crate::appearance::Font::helvetica());
    let text = set.shape("Supercalifragilisticexpialidocious and a few  more words\n\nend");
    let lines = crate::fonts::wrap(&text, 12.0, 60.0);
    for l in &lines {
        let l = if l.last().is_some_and(|g| g.ch == ' ') { &l[..l.len() - 1] } else { l };
        assert!(crate::fonts::width(l, 12.0) <= 60.0, "{l:?}");
    }
    assert!(lines[lines.len() - 2].is_empty());
    assert_eq!(crate::fonts::wrap(&[], 12.0, 60.0).len(), 1);
    assert_eq!(crate::fonts::wrap(&set.shape("wide"), 12.0, 0.0).len(), 4);
}

#[test]
fn deleting_removes_popups_replies_and_unused_objects_only() {
    let mut doc = nested();
    let page = doc.page_iter().next().unwrap();
    let ap = doc.add_object(Stream::new(dictionary! { "BBox" => reals(&[0.0, 0.0, 1.0, 1.0]) }, vec![]));
    let (a, popup, reply, other) = (doc.new_object_id(), doc.new_object_id(), doc.new_object_id(), doc.new_object_id());
    let r = || reals(&[10.0, 10.0, 30.0, 30.0]);
    let shared = || dictionary! { "N" => ap };
    doc.set_object(a, dictionary! { "Subtype" => "Text", "Rect" => r(), "Popup" => popup, "AP" => shared() });
    doc.set_object(popup, dictionary! { "Subtype" => "Popup", "Rect" => r(), "Parent" => a });
    doc.set_object(reply, dictionary! { "Subtype" => "Text", "Rect" => r(), "IRT" => a });
    doc.set_object(other, dictionary! { "Subtype" => "Square", "Rect" => r(), "AP" => shared() });
    let list = doc.add_object([a, popup, reply, other].map(Object::Reference).to_vec());
    // The array itself is shared with the last page.
    let last = doc.page_iter().last().unwrap();
    for p in [page, last] {
        doc.get_dictionary_mut(p).unwrap().set("Annots", list);
    }
    let mut ed = editor(doc);
    let on_last = ed.annotations(3).unwrap().len();
    assert_eq!(ed.annotations(0).unwrap().len(), 3);
    ed.delete_annotation(0, a).unwrap();
    let mut ed = reopen(&mut ed);
    let left = ed.annotations(0).unwrap();
    assert_eq!((left.len(), left[0].id), (1, other));
    assert!(ed.doc.objects.contains_key(&ap), "appearance is still used");
    assert_eq!(ed.annotations(3).unwrap().len(), on_last, "the other page is untouched");
    assert!(ed.delete_annotation(0, a).is_err());

    let count = ed.doc.objects.len();
    let id = ed.add_annotation(1, &NewAnnot::Image { rect: rect(10.0, 10.0, 50.0, 50.0), data: png(8, 8, 100) }).unwrap();
    ed.delete_annotation(1, id).unwrap();
    assert_eq!(ed.doc.objects.len(), count, "picture data is removed as well");
}

#[test]
fn inline_annotations_get_stable_ids() {
    let mut doc = nested();
    let page = doc.page_iter().next().unwrap();
    let a = dictionary! { "Subtype" => "Square", "Rect" => reals(&[50.0, 50.0, 10.0, 10.0]), "C" => reals(&[0.5]) };
    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Dictionary(a)]);
    let mut ed = editor(doc);
    let id = ed.annotations(0).unwrap()[0].id;
    assert!(near(ed.annotations(0).unwrap()[0].rect, rect(10.0, 250.0, 50.0, 290.0)));
    ed.set_annotation_color(0, id, RED).unwrap();
    let ed = reopen(&mut ed);
    assert_eq!(ed.annotations(0).unwrap()[0].id, id);
    assert_eq!(ed.annotations(0).unwrap()[0].color, Some(RED));
}

#[test]
fn page_operations_keep_order_and_geometry() {
    let mut ed = editor(nested());
    let g = |ed: &Editor, p| ed.page_geom(p).unwrap();
    let rotated = g(&ed, 2);
    ed.move_page(2, 0).unwrap();
    let mut ed = reopen(&mut ed);
    assert_eq!(order(&ed), ["2", "0", "1", "3"]);
    assert_eq!(g(&ed, 0), rotated);
    ed.move_page(0, 3).unwrap();
    assert_eq!(order(&ed), ["0", "1", "3", "2"]);
    ed.delete_pages(&[1, 1]).unwrap();
    assert_eq!(order(&ed), ["0", "3", "2"]);
    assert!(!String::from_utf8_lossy(&ed.to_bytes().unwrap()).contains("PAGE1"));
    ed.insert_blank_page(1, 100.0, 50.0).unwrap();
    assert_eq!(order(&reopen(&mut ed)), ["0", "blank", "3", "2"]);
    assert_eq!(g(&ed, 1).view_size(), (100.0, 50.0));
    assert_eq!(g(&ed, 3), rotated);
    ed.rotate_pages(&[3, 0], -1).unwrap();
    assert_eq!((g(&ed, 3).rotate, g(&ed, 0).rotate), (0, 270));
    assert!(ed.delete_pages(&[0, 1, 2, 3]).is_err());
    assert!(ed.delete_pages(&[]).is_err() && ed.move_page(0, 4).is_err() && ed.insert_blank_page(9, 10.0, 10.0).is_err());
    // Text still finds its font.
    assert_eq!(ed.doc.get_page_fonts(ed.pages[0]).unwrap().len(), 1);
}

#[test]
fn extraction_leaves_other_pages_behind() {
    let mut doc = nested();
    let ids: Vec<ObjId> = doc.page_iter().collect();
    // Both pages share one resource dictionary, and page 1 links to page 0.
    let pic = |doc: &mut Document, s: &str| {
        let d = dictionary! { "Subtype" => "Image", "Width" => 1, "Height" => 1 };
        doc.add_object(Stream::new(d, s.as_bytes().to_vec()))
    };
    let (p0, p1) = (pic(&mut doc, "PICTURE-ZERO"), pic(&mut doc, "PICTURE-ONE"));
    let res = doc.add_object(dictionary! { "XObject" => dictionary! { "A" => p0, "B" => p1 } });
    for (i, name) in [(0, "/A Do"), (1, "/#42 Do")] {
        let c = content(&mut doc, &format!("(PAGE{i}) Tj {name}"));
        let d = doc.get_dictionary_mut(ids[i]).unwrap();
        d.set("Resources", res);
        d.set("Contents", c);
    }
    let link = dictionary! { "Subtype" => "Link", "Rect" => reals(&[0.0, 0.0, 9.0, 9.0]), "Dest" => vec![ids[0].into(), "Fit".into()] };
    doc.get_dictionary_mut(ids[1]).unwrap().set("Annots", vec![Object::Dictionary(link)]);
    let ed = editor(doc);
    let mut out = ed.extract_pages(&[3, 1, 1]).unwrap();
    let text = String::from_utf8_lossy(&out.to_bytes().unwrap()).into_owned();
    assert!(!text.contains("PAGE0") && !text.contains("PAGE2") && !text.contains("PICTURE-ZERO"));
    assert!(text.contains("PICTURE-ONE"));
    let mut out = reopen(&mut out);
    assert_eq!(order(&out), ["3", "1", "1"]);
    assert_eq!(out.page_geom(1).unwrap(), ed.page_geom(1).unwrap());
    // The two copies are independent.
    out.add_annotation(1, &every_annotation()[6]).unwrap();
    assert_eq!((out.annotations(1).unwrap().len(), out.annotations(2).unwrap().len()), (1, 0));
    assert_eq!(order(&ed), ["0", "1", "2", "3"], "the source is unchanged");
}

/// Text (with inherited attributes), check box, two radio groups boxes, combo, list, comb.
fn form(two_pages: bool) -> Document {
    let mut doc = nested();
    let pages: Vec<ObjId> = doc.page_iter().collect();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let mut annots = vec![vec![], vec![]];
    let mut y = 280.0;
    let mut widget = |doc: &mut Document, page: usize, mut d: Dictionary| {
        y -= 20.0;
        d.set("Type", "Annot");
        d.set("Subtype", "Widget");
        d.set("F", 4);
        d.set("Rect", reals(&[20.0, y, 120.0, y + 16.0]));
        let id = doc.add_object(d);
        annots[page].push(Object::Reference(id));
        id
    };
    let parent = doc.new_object_id();
    let name = widget(&mut doc, 0, dictionary! { "Parent" => parent, "T" => Object::string_literal("name") });
    let locked = widget(&mut doc, 0, dictionary! { "Parent" => parent, "T" => Object::string_literal("locked"), "Ff" => 1 });
    doc.set_object(parent, dictionary! {
        "T" => Object::string_literal("person"), "FT" => "Tx", "MaxLen" => 12,
        "Kids" => vec![Object::Reference(name), locked.into()],
    });
    let split = doc.new_object_id();
    let s0 = widget(&mut doc, 0, dictionary! { "Parent" => split });
    let s1 = widget(&mut doc, usize::from(two_pages), dictionary! { "Parent" => split, "MK" => dictionary! { "R" => 90 } });
    doc.set_object(split, dictionary! {
        "T" => Object::string_literal("notes"), "FT" => "Tx", "Ff" => 1 << 12, "Q" => 1,
        "Kids" => vec![Object::Reference(s0), s1.into()],
    });
    let state = |doc: &mut Document| doc.add_object(Stream::new(dictionary! { "Subtype" => "Form", "BBox" => reals(&[0.0, 0.0, 9.0, 9.0]) }, vec![]));
    let check = widget(&mut doc, 0, dictionary! { "T" => Object::string_literal("agree"), "FT" => "Btn" });
    let radio = doc.new_object_id();
    let mut kids = vec![];
    for on in ["1", "2", "3"] {
        let (a, b) = (state(&mut doc), state(&mut doc));
        let ap = dictionary! { "N" => dictionary! { on => a, "Off" => b } };
        kids.push(Object::Reference(widget(&mut doc, 0, dictionary! { "Parent" => radio, "AS" => if on == "1" { "1" } else { "Off" }, "AP" => ap })));
    }
    doc.set_object(radio, dictionary! {
        "T" => Object::string_literal("size"), "FT" => "Btn", "Ff" => (1 << 15) | (1 << 14), "V" => "1", "Kids" => kids,
    });
    let opt: Vec<Object> = [("us", "United States"), ("fr", "France")].iter()
        .map(|(a, b)| vec![Object::string_literal(*a), Object::string_literal(*b)].into()).collect();
    let combo = widget(&mut doc, 0, dictionary! { "T" => Object::string_literal("country"), "FT" => "Ch", "Ff" => 1 << 17, "Opt" => opt.clone(), "V" => Object::string_literal("us") });
    let list = widget(&mut doc, 0, dictionary! { "T" => Object::string_literal("pick"), "FT" => "Ch", "Opt" => opt });
    let comb = widget(&mut doc, 0, dictionary! { "T" => Object::string_literal("zip"), "FT" => "Tx", "Ff" => 1 << 24, "MaxLen" => 5 });
    let fields: Vec<Object> = [parent, split, check, radio, combo, list, comb].map(Object::Reference).to_vec();
    let acro = doc.add_object(dictionary! {
        "Fields" => fields, "NeedAppearances" => true, "XFA" => Object::string_literal("<xml/>"),
        "DA" => Object::string_literal("/F0 0 Tf 0 0 1 rg"),
        "DR" => dictionary! { "Font" => dictionary! { "F0" => font } },
    });
    for (p, list) in annots.into_iter().enumerate() {
        doc.get_dictionary_mut(pages[p]).unwrap().set("Annots", list);
    }
    let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_dictionary_mut(root).unwrap().set("AcroForm", acro);
    doc
}

fn find(ed: &Editor, name: &str) -> Vec<FormWidget> {
    (0..ed.page_count()).flat_map(|p| ed.form_widgets(p).unwrap()).filter(|w| w.name == name).collect()
}

#[test]
fn reads_and_fills_every_field_type() {
    let mut ed = editor(form(true));
    assert!(ed.annotations(0).unwrap().is_empty(), "widgets are not annotations");
    let name = &find(&ed, "person.name")[0];
    assert_eq!(name.kind, FieldKind::Text { multiline: false, password: false, max_len: Some(12) });
    assert!(find(&ed, "person.locked")[0].read_only && !name.read_only);
    assert_eq!(find(&ed, "country")[0].value, FieldValue::Choice("United States".into()));
    assert!(ed.acro_form().unwrap().has(b"XFA"));

    let text = |s: &str| FieldValue::Text(s.into());
    assert!(ed.set_field(name.id, &text("much too long text")).is_err());
    assert!(ed.set_field(name.id, &text("שלום")).is_err());
    assert!(ed.set_field(name.id, &FieldValue::Checked(true)).is_err());
    assert!(ed.set_field(find(&ed, "person.locked")[0].id, &text("x")).is_err());
    ed.set_field(name.id, &text("Zoë")).unwrap();
    assert!(form_content(&ed, name.id).contains("(Zo\u{eb}) Tj"));
    assert!(form_content(&ed, name.id).contains("/F0"), "uses the form's font");
    assert!(!ed.acro_form().unwrap().has(b"XFA") && !ed.acro_form().unwrap().has(b"NeedAppearances"));

    let notes = find(&ed, "notes");
    assert_eq!(notes.len(), 2);
    ed.set_field(notes[1].id, &text("two\nlines")).unwrap();
    ed.set_field(find(&ed, "country")[0].id, &FieldValue::Choice("France".into())).unwrap();
    assert!(ed.set_field(find(&ed, "country")[0].id, &FieldValue::Choice("Mars".into())).is_err());
    ed.set_field(find(&ed, "pick")[0].id, &FieldValue::Choice("United States".into())).unwrap();
    ed.set_field(find(&ed, "zip")[0].id, &text("12345")).unwrap();
    assert_eq!(form_content(&ed, find(&ed, "zip")[0].id).matches("Tj").count(), 5);

    let mut ed = reopen(&mut ed);
    assert_eq!(find(&ed, "person.name")[0].value, text("Zoë"));
    for w in find(&ed, "notes") {
        assert_eq!(w.value, text("two\nlines"));
        assert!(form_content(&ed, w.id).contains("(lines) Tj"));
    }
    assert_eq!(find(&ed, "country")[0].value, FieldValue::Choice("France".into()));
    assert!(form_content(&ed, find(&ed, "country")[0].id).contains("(France) Tj"));
    let d = ed.dict(find(&ed, "country")[0].id).unwrap();
    assert_eq!(get_text(&ed.doc, d, b"V").as_deref(), Some("fr"), "the export value is stored");
    ed.set_field(find(&ed, "person.name")[0].id, &text("")).unwrap();
    assert_eq!(find(&ed, "person.name")[0].value, text(""));
}

#[test]
fn buttons_switch_together_correctly() {
    let mut ed = editor(form(false));
    let checked = |ed: &Editor, name: &str| -> Vec<bool> {
        find(ed, name).iter().map(|w| w.value == FieldValue::Checked(true)).collect()
    };
    assert_eq!(checked(&ed, "size"), [true, false, false]);
    let radios = find(&ed, "size");
    assert_eq!(radios[0].kind, FieldKind::Radio);
    ed.set_field(radios[2].id, &FieldValue::Checked(true)).unwrap();
    let mut ed = reopen(&mut ed);
    assert_eq!(checked(&ed, "size"), [false, false, true]);
    assert!(ed.set_field(radios[2].id, &FieldValue::Checked(false)).is_err());

    // This one has no appearance of its own.
    let agree = find(&ed, "agree")[0].id;
    for on in [true, false, true] {
        ed.set_field(agree, &FieldValue::Checked(on)).unwrap();
        ed = reopen(&mut ed);
        assert_eq!(checked(&ed, "agree"), [on]);
        assert!(ed.normal_appearance(ed.dict(agree).unwrap()).is_some());
    }
}

#[test]
fn form_fields_follow_their_pages() {
    let ed = editor(form(true));
    let mut second = ed.extract_pages(&[1]).unwrap();
    let mut second = reopen(&mut second);
    assert_eq!(second.form_widgets(0).unwrap().len(), 1);
    let fields = get_array(&second.doc, second.acro_form().unwrap(), b"Fields").unwrap();
    assert_eq!(fields.len(), 1, "only the field on this page is left");
    second.set_field(find(&second, "notes")[0].id, &FieldValue::Text("ok".into())).unwrap();

    let mut first = editor(form(true));
    first.delete_pages(&[1]).unwrap();
    assert_eq!(find(&first, "notes").len(), 1);
    assert_eq!(get_array(&first.doc, first.acro_form().unwrap(), b"Fields").unwrap().len(), 7);
    first.delete_pages(&[0]).unwrap();
    assert!(get_array(&first.doc, first.acro_form().unwrap(), b"Fields").unwrap().is_empty());

    // Duplicated pages have independent fields.
    let mut twice = ed.extract_pages(&[0, 0]).unwrap();
    twice.set_field(find(&twice, "agree")[0].id, &FieldValue::Checked(true)).unwrap();
    assert_eq!(find(&twice, "agree").len(), 1);
    assert_eq!(find(&twice, "agree_2")[0].value, FieldValue::Checked(false));
}

#[test]
fn merging_renames_clashing_fields_and_keeps_both_working() {
    let mut ed = editor(form(false));
    let name = find(&ed, "person.name")[0].id;
    ed.set_field(name, &FieldValue::Text("first".into())).unwrap();
    let mut other = form(false);
    // Same font name, different font.
    let courier = other.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier" });
    let acro = other.objects.values_mut().filter_map(as_dict_mut).find(|d| d.has(b"DR")).unwrap();
    acro.set("DR", dictionary! { "Font" => dictionary! { "F0" => courier } });
    let other = editor(other);
    assert_eq!(ed.insert_document(1, &other).unwrap(), 4);
    let mut ed = reopen(&mut ed);
    assert_eq!(order(&ed), ["0", "0", "1", "2", "3", "1", "2", "3"]);
    assert_eq!(ed.page_geom(3).unwrap(), other.page_geom(2).unwrap());
    let second = find(&ed, "person_2.name")[0].id;
    ed.set_field(second, &FieldValue::Text("second".into())).unwrap();
    assert_eq!(find(&ed, "person.name")[0].value, FieldValue::Text("first".into()));
    assert!(form_content(&ed, second).contains("/F0_2"));
    // A document can be inserted into itself.
    let copy = reopen(&mut ed);
    assert_eq!(ed.insert_document(8, &copy).unwrap(), 8);
    assert_eq!(reopen(&mut ed).page_count(), 16);
    assert!(ed.insert_document(99, &copy).is_err());
}

#[test]
fn inserted_pages_do_not_inherit_from_the_new_tree() {
    let mut a = nested();
    let root = a.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    a.get_dictionary_mut(root).unwrap().set("Rotate", 180);
    let mut a = editor(a);
    let b = Editor::new_blank(400.0, 500.0).unwrap();
    a.insert_document(0, &b).unwrap();
    let g = a.page_geom(0).unwrap();
    assert_eq!((g.rotate, g.view_size()), (0, (400.0, 500.0)));
    assert_eq!(a.page_geom(1).unwrap().rotate, 180);
}

#[test]
fn flatten_bakes_everything_visible_and_keeps_links() {
    let mut ed = editor(form(true));
    ed.set_field(find(&ed, "person.name")[0].id, &FieldValue::Text("Baked".into())).unwrap();
    for a in every_annotation() {
        ed.add_annotation(2, &a).unwrap();
    }
    let hidden = ed.add_annotation(2, &every_annotation()[6]).unwrap();
    ed.doc.get_dictionary_mut(hidden).unwrap().set("F", 2);
    let page = ed.pages[2];
    let link = ed.doc.add_object(dictionary! { "Subtype" => "Link", "Rect" => reals(&[0.0, 0.0, 9.0, 9.0]) });
    ed.edit_annots(page, |l| l.push(link.into())).unwrap();
    ed.flatten().unwrap();
    let mut ed = reopen(&mut ed);
    assert!(ed.acro_form().is_none());
    assert_eq!(ed.annot_ids(ed.pages[2]), [link]);
    assert!(ed.annot_ids(ed.pages[0]).is_empty());
    let c = String::from_utf8_lossy(&ed.doc.get_page_content(page)).into_owned();
    assert_eq!(c.matches(" Do").count(), every_annotation().len());
    assert!(c.starts_with("q") && c.contains("PAGE2"));
    let bytes = String::from_utf8_lossy(&ed.to_bytes().unwrap()).into_owned();
    assert!(bytes.contains("(Baked)"));
    // Flattening again must not reuse resource names.
    ed.add_annotation(2, &every_annotation()[6]).unwrap();
    ed.flatten().unwrap();
    let res = get_dict(&ed.doc, get_dict(&ed.doc, ed.dict(page).unwrap(), b"Resources").unwrap(), b"XObject").unwrap();
    assert_eq!(res.len(), every_annotation().len() + 1);
}

#[test]
fn damaged_and_hostile_structures_do_not_panic() {
    // Page tree and field tree with cycles, repeated pages, wrong types.
    let mut doc = nested();
    let root = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let pages: Vec<ObjId> = doc.page_iter().collect();
    let d = doc.get_dictionary_mut(root).unwrap();
    d.set("Parent", root);
    d.set("Rotate", Object::string_literal("x"));
    let kids = d.get_mut(b"Kids").unwrap().as_array_mut().unwrap();
    kids.extend([root.into(), pages[0].into(), Object::Null, 7.into(), Object::Reference((999, 0))]);
    kids.push(dictionary! { "Type" => "Page", "MediaBox" => vec![1.into(), "x".into()] }.into());
    let field = doc.new_object_id();
    doc.set_object(field, dictionary! {
        "Subtype" => "Widget", "FT" => "Tx", "Parent" => field, "Kids" => vec![Object::Reference(field)],
        "Rect" => reals(&[0.0, 0.0, 50.0, 20.0]), "DA" => Object::string_literal("Tf rg / 1e99 Tf"), "MaxLen" => -5,
    });
    let broken = dictionary! { "Subtype" => "Ink", "Rect" => reals(&[0.0, 0.0, 9.0, 9.0]), "InkList" => vec![3.into(), Object::Null] };
    doc.get_dictionary_mut(pages[0]).unwrap().set("Annots", vec![field.into(), pages[1].into(), 5.into(), Object::Reference((998, 0)), broken.into()]);
    let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_dictionary_mut(catalog).unwrap().set("AcroForm", dictionary! { "Fields" => vec![Object::Reference(field)] });
    let mut ed = editor(doc);
    assert_eq!(ed.page_count(), 6);
    // The repeated page became a separate one.
    ed.add_annotation(4, &every_annotation()[6]).unwrap();
    assert_eq!(ed.annotations(4).unwrap().len(), ed.annotations(0).unwrap().len() + 1);
    assert_eq!(ed.page_geom(5).unwrap().view_size(), (612.0, 792.0), "unusable box: default size");
    ed.set_field(field, &FieldValue::Text("hi".into())).unwrap();
    for a in ed.annotations(0).unwrap() {
        ed.move_annotation(0, a.id, 1.0, 1.0).unwrap();
        ed.resize_annotation(0, a.id, rect(1.0, 1.0, 1.0, 1.0)).unwrap();
    }
    ed.extract_pages(&[0, 5, 0]).unwrap();
    let copy = reopen(&mut ed);
    ed.insert_document(0, &copy).unwrap();
    ed.delete_pages(&[0]).unwrap();
    ed.flatten().unwrap();
    reopen(&mut ed);

    for bad in [&b""[..], b"hello", b"%PDF-1.4\ntrailer<</Root 1 0 R>>"] {
        assert!(Editor::open(bad).is_err());
    }
}

#[test]
fn rejects_bad_input_values() {
    let mut ed = editor(nested());
    let r = rect(0.0, 0.0, 10.0, 10.0);
    let bad = [
        NewAnnot::Image { rect: r, data: b"not a picture".to_vec() },
        NewAnnot::Ink { strokes: vec![vec![]], color: RED, width: 1.0, opacity: 1.0 },
        NewAnnot::Ink { strokes: vec![vec![Pt::new(f32::NAN, 0.0)]], color: RED, width: 1.0, opacity: 1.0 },
        NewAnnot::Rectangle { rect: r, color: RED, fill: None, width: f32::INFINITY },
        NewAnnot::Rectangle { rect: rect(0.0, 0.0, f32::NAN, 1.0), color: RED, fill: None, width: 1.0 },
        NewAnnot::Markup { kind: MarkupKind::Highlight, rects: vec![], color: RED, contents: String::new() },
        NewAnnot::Signature { rect: r, strokes: vec![], color: RED, width: 1.0 },
    ];
    for a in bad {
        assert!(ed.add_annotation(0, &a).is_err(), "{a:?}");
    }
    assert!(Editor::new_blank(f32::NAN, 10.0).is_err());
    assert!(ed.annotations(0).unwrap().is_empty());
}

#[test]
fn detects_digital_signatures() {
    let mut doc = form(false);
    assert!(!editor(doc.clone()).is_signed());
    let sig = doc.add_object(dictionary! { "Type" => "Sig", "ByteRange" => vec![0.into()], "Contents" => Object::string_literal("x") });
    doc.add_object(dictionary! { "FT" => "Sig", "V" => sig });
    assert!(editor(doc).is_signed());
}

#[test]
fn jpegs_are_embedded_as_they_are() {
    let mut data = std::io::Cursor::new(vec![]);
    image::RgbImage::from_pixel(16, 8, image::Rgb([1, 2, 3])).write_to(&mut data, image::ImageFormat::Jpeg).unwrap();
    let data = data.into_inner();
    let mut ed = editor(nested());
    ed.add_annotation(0, &NewAnnot::Image { rect: rect(0.0, 0.0, 20.0, 10.0), data: data.clone() }).unwrap();
    let ed = reopen(&mut ed);
    let found = ed.doc.objects.values().any(|o| matches!(o, Object::Stream(s)
        if s.content == data && get_name(&ed.doc, &s.dict, b"Filter") == Some(b"DCTDecode")
            && get_int(&ed.doc, &s.dict, b"Width") == Some(16)));
    assert!(found);
}

/// Everything a determined reader could find: names, strings and decoded streams of all objects.
fn all_text(ed: &mut Editor) -> String {
    fn walk(o: &Object, out: &mut String) {
        match o {
            Object::String(b, _) => {
                *out += &lopdf::decode_text_string(o).unwrap_or_default();
                *out += &String::from_utf8_lossy(b);
            }
            Object::Name(n) => *out += &String::from_utf8_lossy(n),
            Object::Array(a) => a.iter().for_each(|o| walk(o, out)),
            Object::Dictionary(d) => d.iter().for_each(|(k, o)| {
                *out += &String::from_utf8_lossy(k);
                walk(o, out)
            }),
            Object::Stream(s) => {
                s.dict.iter().for_each(|(_, o)| walk(o, out));
                *out += &String::from_utf8_lossy(&s.get_plain_content().unwrap_or_else(|_| s.content.clone()));
            }
            _ => {}
        }
        out.push('\n');
    }
    let bytes = ed.to_bytes().unwrap();
    let doc = Document::load_mem(&bytes).unwrap();
    let mut out = String::from_utf8_lossy(&bytes).into_owned();
    walk(&Object::Dictionary(doc.trailer.clone()), &mut out);
    doc.objects.values().for_each(|o| walk(o, &mut out));
    out
}

/// `nested()` with everything that can repeat a page's content elsewhere. All of it for
/// page n contains `SECRETn`; page 2 is the one to delete.
fn tagged() -> Document {
    let mut doc = nested();
    let pages: Vec<ObjId> = doc.page_iter().collect();
    let text = |s: String| Object::string_literal(s);
    let pic = |doc: &mut Document, i: usize| {
        let d = dictionary! { "Subtype" => "Image", "Width" => 1, "Height" => 1 };
        doc.add_object(Stream::new(d, format!("SECRET{i} picture").into_bytes()))
    };
    // One resource dictionary for the whole document.
    let mut pictures = Dictionary::new();
    let mut properties = Dictionary::new();
    for i in 0..4 {
        let p = pic(&mut doc, i);
        pictures.set(format!("Im{i}"), p);
        properties.set(format!("MC{i}"), dictionary! { "ActualText" => text(format!("SECRET{i} property")) });
    }
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Roman" });
    let res = doc.add_object(dictionary! {
        "XObject" => pictures, "Properties" => properties, "Font" => dictionary! { "F1" => font },
    });
    let tree = doc.new_object_id();
    let (part, section) = (doc.new_object_id(), doc.new_object_id());
    let mut paragraphs = vec![];
    let mut parents = vec![];
    let mut ids = vec![];
    let mut marks = vec![];
    let outline = doc.new_object_id();
    let bead: Vec<ObjId> = (0..4).map(|_| doc.new_object_id()).collect();
    for (i, page) in pages.iter().enumerate() {
        let c = content(&mut doc, &format!("/P /MC{i} BDC BT /F1 12 Tf (PAGE{i} SECRET{i}) Tj ET EMC /Im{i} Do"));
        let elem = doc.new_object_id();
        let link = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link", "Rect" => reals(&[0.0, 0.0, 9.0, 9.0]), "StructParent" => 10 + i as i64,
            "Contents" => text(format!("SECRET{i} link")), "Dest" => vec![pages[2].into(), "Fit".into()],
        });
        doc.set_object(elem, dictionary! {
            "Type" => "StructElem", "S" => "P", "P" => section, "Pg" => *page, "ID" => text(format!("SECRET{i} id")),
            "ActualText" => text(format!("SECRET{i} tag")),
            "K" => vec![0.into(), dictionary! { "Type" => "OBJR", "Obj" => link, "Pg" => *page }.into()],
        });
        paragraphs.push(Object::Reference(elem));
        parents.extend([(i as i64).into(), vec![Object::Reference(elem)].into(), (10 + i as i64).into(), elem.into()]);
        ids.extend([text(format!("SECRET{i} id")), elem.into()]);
        let mark = doc.add_object(dictionary! { "Title" => text(format!("SECRET{i} bookmark")), "Parent" => outline, "Dest" => text(format!("SECRET{i} dest")) });
        marks.push(mark);
        let thumb = doc.add_object(Stream::new(Dictionary::new(), format!("SECRET{i} thumb").into_bytes()));
        let d = doc.get_dictionary_mut(*page).unwrap();
        d.set("Contents", c);
        d.set("Resources", res);
        d.set("StructParents", i as i64);
        d.set("Annots", vec![Object::Reference(link)]);
        d.set("Thumb", thumb);
        d.set("B", vec![Object::Reference(bead[i])]);
        doc.set_object(bead[i], dictionary! { "P" => *page, "N" => bead[(i + 1) % 4], "V" => bead[(i + 3) % 4] });
    }
    // Bookmark 3 is below bookmark 2, which goes to the page that will be deleted.
    let link = |doc: &mut Document, i: usize, k: &str, to: usize| doc.get_dictionary_mut(marks[i]).unwrap().set(k, marks[to]);
    for (i, k, to) in [(0, "Next", 1), (1, "Prev", 0), (1, "Next", 2), (2, "Prev", 1), (2, "First", 3), (2, "Last", 3), (3, "Parent", 2)] {
        link(&mut doc, i, k, to);
    }
    doc.get_dictionary_mut(marks[2]).unwrap().set("Count", 1);
    doc.set_object(outline, dictionary! { "Type" => "Outlines", "First" => marks[0], "Last" => marks[2], "Count" => 4 });
    doc.set_object(section, dictionary! {
        "Type" => "StructElem", "S" => "Sect", "P" => part, "K" => paragraphs, "Alt" => text("SECRET0 SECRET1 SECRET2 SECRET3".into()),
    });
    doc.set_object(part, dictionary! { "Type" => "StructElem", "S" => "Document", "P" => tree, "K" => section, "Lang" => text("en".into()) });
    doc.set_object(tree, dictionary! {
        "Type" => "StructTreeRoot", "K" => part, "ParentTree" => dictionary! { "Nums" => parents }, "ParentTreeNextKey" => 20,
        "IDTree" => dictionary! { "Names" => ids },
    });
    let names: Vec<Object> = (0..4).flat_map(|i| [text(format!("SECRET{i} dest")), dictionary! { "D" => vec![pages[i].into(), "Fit".into()] }.into()]).collect();
    let leaf = doc.add_object(dictionary! { "Names" => names, "Limits" => vec![text("SECRET0 dest".into()), text("SECRET3 dest".into())] });
    let mut old_names = Dictionary::new();
    (0..4).for_each(|i| old_names.set(format!("SECRET{i}old"), vec![pages[i].into(), "Fit".into()]));
    let thread = doc.add_object(dictionary! { "F" => bead[0], "I" => dictionary! { "Title" => text("SECRET2 article".into()) } });
    let meta = doc.add_object(Stream::new(Dictionary::new(), b"<xmpGImg:image>SECRET2 preview".to_vec()));
    let private = doc.add_object(Stream::new(Dictionary::new(), b"SECRET2 artwork".to_vec()));
    let c = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let c = doc.get_dictionary_mut(c).unwrap();
    c.set("StructTreeRoot", tree);
    c.set("MarkInfo", dictionary! { "Marked" => true });
    c.set("Outlines", outline);
    c.set("Names", dictionary! { "Dests" => dictionary! { "Kids" => vec![Object::Reference(leaf)] } });
    c.set("Dests", old_names);
    c.set("Threads", vec![Object::Reference(thread)]);
    c.set("Metadata", meta);
    c.set("PieceInfo", dictionary! { "Illustrator" => dictionary! { "Private" => private } });
    c.set("PageLabels", dictionary! { "Nums" => vec![
        0.into(), dictionary! { "S" => "r" }.into(), 2.into(), dictionary! { "S" => "D", "P" => text("A-".into()) }.into(),
    ] });
    doc
}

#[test]
fn nothing_of_a_deleted_page_stays_in_the_file() {
    let mut ed = editor(tagged());
    let before = all_text(&mut ed);
    assert!(before.matches("SECRET2").count() > 12);
    ed.delete_pages(&[2]).unwrap();
    let after = all_text(&mut ed);
    let left: Vec<&str> = after.lines().filter(|l| l.contains("SECRET2") || l.contains("PAGE2")).collect();
    assert!(left.is_empty(), "{left:?}");
    for i in [0, 1, 3] {
        for what in ["picture", "property", "link", "id", "tag", "bookmark", "dest", "thumb"] {
            assert!(after.contains(&format!("SECRET{i} {what}")), "lost SECRET{i} {what}");
        }
    }

    // What is left still hangs together.
    let ed = reopen(&mut ed);
    let get = |d: &Dictionary, k: &[u8]| ed.dict(d.get(k).unwrap().as_reference().unwrap()).unwrap().clone();
    let catalog = ed.catalog().unwrap();
    let outline = get(catalog, b"Outlines");
    let titles: Vec<String> = {
        let mut out = vec![];
        let mut m = Some(get(&outline, b"First"));
        while let Some(d) = m {
            out.push(get_text(&ed.doc, &d, b"Title").unwrap());
            m = d.get(b"Next").ok().map(|n| ed.dict(n.as_reference().unwrap()).unwrap().clone());
        }
        out
    };
    assert_eq!(titles, ["SECRET0 bookmark", "SECRET1 bookmark", "SECRET3 bookmark"], "the one below moves up");
    assert_eq!(get_int(&ed.doc, &outline, b"Count"), Some(3));
    let tree = get(catalog, b"StructTreeRoot");
    let parents = tree_entries(&ed.doc, tree.get(b"ParentTree").unwrap(), b"Nums");
    assert_eq!(parents.iter().map(|p| p.0.as_i64().unwrap()).collect::<Vec<_>>(), [0, 10, 1, 11, 3, 13]);
    assert_eq!(ed.named_dests().len(), 6);
}

#[test]
fn page_labels_follow_their_pages() {
    let labels = |ed: &Editor| -> Vec<String> {
        let entries = tree_entries(&ed.doc, ed.catalog().unwrap().get(b"PageLabels").unwrap(), b"Nums");
        entries.iter().map(|(k, v)| {
            let d = v.as_dict().unwrap();
            let style = get_name(&ed.doc, d, b"S").map(|s| String::from_utf8_lossy(s).into_owned()).unwrap_or_default();
            format!("{}:{}{style}{}", k.as_i64().unwrap(), get_text(&ed.doc, d, b"P").unwrap_or_default(), get_int(&ed.doc, d, b"St").unwrap_or(1))
        }).collect()
    };
    // Shown as i, ii, A-1, A-2.
    let mut ed = editor(tagged());
    ed.delete_pages(&[0]).unwrap();
    assert_eq!(labels(&ed), ["0:r2", "1:A-D1"]);
    ed.reorder_pages(&[2, 0, 1]).unwrap();
    assert_eq!(labels(&ed), ["0:A-D2", "1:r2", "2:A-D1"]);
    ed.insert_blank_page(3, 100.0, 100.0).unwrap();
    assert_eq!(labels(&reopen(&mut ed)), ["0:A-D2", "1:r2", "2:A-D1", "3:D4"]);
    assert!(ed.reorder_pages(&[0, 1]).is_err() && ed.reorder_pages(&[0, 1, 1, 2]).is_err());
}

#[test]
fn extracted_files_hold_nothing_of_the_other_pages() {
    let ed = editor(tagged());
    let text = all_text(&mut ed.extract_pages(&[1, 3]).unwrap());
    let left: Vec<&str> = text.lines().filter(|l| l.contains("SECRET0") || l.contains("SECRET2")).collect();
    assert!(left.is_empty(), "{left:?}");
    assert!(text.contains("SECRET1 picture") && text.contains("SECRET3 link"));
}

#[test]
fn nothing_of_a_deleted_annotation_or_old_value_stays_in_the_file() {
    let mut doc = tagged();
    let page = doc.page_iter().next().unwrap();
    let stream = |doc: &mut Document, s: &str| doc.add_object(Stream::new(Dictionary::new(), s.as_bytes().to_vec()));
    let (file, rich) = (stream(&mut doc, "GONE file"), stream(&mut doc, "GONE rich"));
    let words = doc.add_object(Object::string_literal("GONE words"));
    let elem = doc.new_object_id();
    let a = doc.add_object(dictionary! {
        "Subtype" => "FileAttachment", "Rect" => reals(&[0.0, 0.0, 20.0, 20.0]), "Contents" => words, "RC" => rich, "P" => page,
        "FS" => dictionary! { "F" => Object::string_literal("GONE name"), "EF" => dictionary! { "F" => file } }, "StructParent" => 15,
    });
    let root = doc.catalog().unwrap().get(b"StructTreeRoot").unwrap().as_reference().unwrap();
    let part = doc.get_dictionary(root).unwrap().get(b"K").unwrap().as_reference().unwrap();
    doc.set_object(elem, dictionary! {
        "Type" => "StructElem", "S" => "Annot", "P" => part, "Pg" => page, "Alt" => Object::string_literal("GONE alt"),
        "K" => dictionary! { "Type" => "OBJR", "Obj" => a },
    });
    let k = doc.get_dictionary(part).unwrap().get(b"K").unwrap().clone();
    doc.get_dictionary_mut(part).unwrap().set("K", vec![k, elem.into()]);
    let note_text = doc.add_object(Object::string_literal("GONE note"));
    let note = doc.add_object(dictionary! { "Subtype" => "Text", "Rect" => reals(&[0.0, 0.0, 20.0, 20.0]), "Contents" => note_text });
    let old_value = doc.add_object(Object::string_literal("GONE value"));
    let field = doc.add_object(dictionary! {
        "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("f"), "V" => old_value, "Rect" => reals(&[0.0, 50.0, 90.0, 70.0]),
    });
    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![a.into(), note.into(), field.into()]);
    let c = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_dictionary_mut(c).unwrap().set("AcroForm", dictionary! { "Fields" => vec![Object::Reference(field)] });

    let mut ed = editor(doc);
    assert!(all_text(&mut ed).matches("GONE").count() >= 7);
    ed.delete_annotation(0, a).unwrap();
    ed.set_annotation_text(0, note, "new").unwrap();
    ed.set_field(field, &FieldValue::Text("new".into())).unwrap();
    let text = all_text(&mut ed);
    let left: Vec<&str> = text.lines().filter(|l| l.contains("GONE")).collect();
    assert!(left.is_empty(), "{left:?}");
    assert!((0..4).all(|i| text.contains(&format!("SECRET{i} tag"))), "other tags stay");
}

#[test]
fn links_lead_to_pages_and_plain_web_addresses_only() {
    let mut doc = tagged();
    let page = doc.page_iter().next().unwrap();
    let mut list = vec![];
    let mut add = |doc: &mut Document, a: Dictionary| {
        let mut d = dictionary! { "Subtype" => "Link", "Rect" => reals(&[10.0, 10.0, 60.0, 30.0]) };
        d.extend(&a);
        list.push(Object::Reference(doc.add_object(d)));
    };
    let s = |s: &str| Object::string_literal(s);
    add(&mut doc, dictionary! { "Dest" => s("SECRET3 dest") });
    add(&mut doc, dictionary! { "Dest" => "SECRET1old" });
    add(&mut doc, dictionary! { "A" => dictionary! { "S" => "GoTo", "D" => vec![2.into(), "Fit".into()] } });
    add(&mut doc, dictionary! { "Dest" => s("nowhere") });
    for u in ["https://example.com/a?b=1", "MAILTO:a@b.c", "javascript:alert(1)", "file:///C:/x.exe", "https://good.com\u{202e}/x", "https://a b", "x"] {
        add(&mut doc, dictionary! { "A" => dictionary! { "S" => "URI", "URI" => Object::String(u.as_bytes().to_vec(), lopdf::StringFormat::Literal) } });
    }
    add(&mut doc, dictionary! { "A" => dictionary! { "S" => "Launch", "F" => s("calc.exe") } });
    doc.get_dictionary_mut(page).unwrap().set("Annots", list);
    let ed = editor(doc);
    let links = ed.links(0).unwrap();
    let targets: Vec<LinkTarget> = links.iter().map(|l| l.target.clone()).collect();
    let web = |s: &str| LinkTarget::Web(s.into());
    assert_eq!(targets, [LinkTarget::Page(3), LinkTarget::Page(1), LinkTarget::Page(2), web("https://example.com/a?b=1"), web("MAILTO:a@b.c")]);
    assert_eq!(links[0].rect, rect(10.0, 270.0, 60.0, 290.0));
}

fn texts(ed: &Editor, page: usize) -> Vec<String> {
    ed.text_lines(page).unwrap().into_iter().map(|l| l.text).collect()
}

fn change(ed: &mut Editor, page: usize, old: &str, new: &str) {
    let i = texts(ed, page).iter().position(|t| t == old).unwrap_or_else(|| panic!("{old}: {:?}", texts(ed, page)));
    ed.replace_line(page, i, old, new).unwrap();
}

#[test]
fn changing_a_line_leaves_all_other_text_in_place() {
    // Every operator that shows or places text, each depending on the one before.
    let mut doc = nested();
    let c = content(&mut doc, "BT /F1 12 Tf 14 TL 20 250 Td (First line) Tj 5 Tc 0 Tc (, more) Tj T* (Second) Tj \
        (Third one)' 1 0 (Fourth of all)\" 0 Tw 0 -20 TD [(Fi) 20 (fth) -300 (item)] TJ (!) Tj T* (Sixth) Tj ET \
        q 0 1 -1 0 150 50 cm BT /F1 10 Tf 1 0 0 1 0 0 Tm (Turned) Tj ET Q 1 0 0 rg BT /F1 9 Tf 20 100 Td (Red) Tj ET");
    let pages: Vec<ObjId> = doc.page_iter().collect();
    doc.get_dictionary_mut(pages[0]).unwrap().set("Contents", c.clone());
    doc.get_dictionary_mut(pages[1]).unwrap().set("Contents", c);
    let original = editor(doc);
    let lines = original.text_lines(0).unwrap();
    let all: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    for t in ["First line, more", "Second", "Third one", "Fourth of all", "Fifth item!", "Sixth", "Turned", "Red"] {
        assert!(all.contains(&t), "{t}: {all:?}");
    }
    assert_eq!(lines.iter().find(|l| l.text == "Red").unwrap().color, RED);
    for (i, l) in lines.iter().enumerate() {
        for new in ["X", "", "A much longer line than before", &format!("New {}", l.text), &l.text.replace('i', "oo")] {
            let mut ed = Editor::open(&editor_bytes(&original)).unwrap();
            ed.replace_line(0, i, &l.text, new).unwrap();
            let ed = reopen(&mut ed);
            let now = ed.text_lines(0).unwrap();
            for other in lines.iter().filter(|o| o.text != l.text) {
                let same = now.iter().any(|n| n.text == other.text && near(n.rect, other.rect) && n.color == other.color);
                assert!(same, "{} -> {new}: {other:?} is not in {now:?}", l.text);
            }
            let changed: Vec<_> = now.iter().filter(|n| !lines.iter().any(|o| o.text == n.text)).collect();
            if !new.is_empty() && new != l.text {
                assert_eq!(changed.len(), 1, "{now:?}");
                assert_eq!((changed[0].text.as_str(), changed[0].color), (new, l.color));
                let (a, b) = (changed[0].rect, l.rect);
                let start = if l.text == "Turned" { a.y1 - b.y1 } else { a.x0 - b.x0 };
                assert!(start.abs() < 0.02, "{} -> {new}: starts at {a:?}, not {b:?}", l.text);
            }
            // The other page drew the same content.
            assert_eq!(texts(&ed, 1), texts(&original, 1));
        }
    }
    let mut ed = Editor::open(&editor_bytes(&original)).unwrap();
    assert!(ed.replace_line(0, 0, "something else", "x").is_err());
    assert!(ed.replace_line(0, 99, "x", "y").is_err());
}

#[test]
fn a_space_after_the_line_stays_after_it() {
    let mut doc = nested();
    let c = content(&mut doc, "BT /F1 12 Tf 20 250 Td (Both sides) Tj ( ) Tj ET BT /F1 12 Tf 150 250 Td (Next) Tj ET");
    let page = doc.page_iter().next().unwrap();
    doc.get_dictionary_mut(page).unwrap().set("Contents", c);
    let mut ed = editor(doc);
    change(&mut ed, 0, "Both sides", "On both sides");
    change(&mut ed, 0, "On both sides", "On both sides of it");
    change(&mut ed, 0, "On both sides of it", "Both");
    change(&mut ed, 0, "Both", "Both of them");
    assert_eq!(texts(&reopen(&mut ed), 0), ["Both of them", "Next"]);
}

#[test]
fn the_places_of_typed_letters_are_known() {
    let mut doc = nested();
    let c = content(&mut doc, "BT /F1 12 Tf 20 250 Td (Both sides) Tj ET BT /F1 12 Tf 0 1 -1 0 150 50 Tm (Upwards) Tj ET");
    let page = doc.page_iter().next().unwrap();
    doc.get_dictionary_mut(page).unwrap().set("Contents", c);
    let mut ed = editor(doc);
    for (old, new) in [("Both sides", "Both sides"), ("Both sides", "Both three sides, 你好"), ("Both three sides, 你好", "sides"), ("sides", "")] {
        let line = ed.text_lines(0).unwrap().iter().position(|l| l.text == old).unwrap();
        let stops = ed.line_stops(0, line, old, new).unwrap().unwrap();
        assert_eq!(stops.len(), new.chars().count() + 1);
        assert!(stops.is_sorted() && (stops[0] - 20.0).abs() < 0.1, "{stops:?}");
        change(&mut ed, 0, old, new);
        if let Some(l) = ed.text_lines(0).unwrap().iter().find(|l| l.text == new) {
            assert!((l.rect.x1 - stops.last().unwrap()).abs() < 0.1, "{new}: {} {stops:?}", l.rect.x1);
        }
    }
    let line = ed.text_lines(0).unwrap().iter().position(|l| l.text == "Upwards").unwrap();
    assert_eq!(ed.line_stops(0, line, "Upwards", "Up").unwrap(), None);
}

fn editor_bytes(ed: &Editor) -> Vec<u8> {
    let mut out = vec![];
    ed.doc.clone().save_to(&mut out).unwrap();
    out
}

#[test]
fn nothing_of_the_old_words_stays_in_the_file() {
    let mut doc = nested();
    let c = content(&mut doc, "/P <</MCID 0 /ActualText (Secret spoken) /Lang (en)>> BDC BT /F1 12 Tf 20 250 Td (Secret) Tj ET EMC \
        /Span /M1 BDC BT /F1 12 Tf 20 200 Td (Secret again) Tj ET EMC");
    let page = doc.page_iter().next().unwrap();
    let root = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let elem = doc.add_object(dictionary! { "S" => "P", "ActualText" => Object::string_literal("Secret element"), "Pg" => page, "K" => 0 });
    let tree = doc.add_object(dictionary! {
        "Type" => "StructTreeRoot", "K" => elem,
        "ParentTree" => dictionary! { "Nums" => vec![0.into(), vec![Object::Reference(elem)].into()] },
    });
    doc.catalog_mut().unwrap().set("StructTreeRoot", tree);
    let mut res = doc.get_dictionary(root).unwrap().get(b"Resources").unwrap().as_dict().unwrap().clone();
    res.set("Properties", dictionary! { "M1" => dictionary! { "ActualText" => Object::string_literal("Secret property") } });
    let thumb = doc.add_object(Stream::new(Dictionary::new(), b"Secret picture".to_vec()));
    let d = doc.get_dictionary_mut(page).unwrap();
    d.set("Contents", c);
    d.set("Resources", res);
    d.set("StructParents", 0);
    d.set("Thumb", thumb);
    let mut ed = editor(doc);
    assert!(all_text(&mut ed).contains("Secret property"));
    change(&mut ed, 0, "Secret", "Public");
    change(&mut ed, 0, "Secret again", "Open");
    assert_eq!(texts(&ed, 0), ["Public", "Open"]);
    let all = all_text(&mut ed);
    assert!(!all.contains("Secret"), "{all}");
    let hex = |s: &str| s.bytes().map(|b| format!("{b:02X}")).collect::<String>();
    assert!(!all.contains(&hex("Secret")) && all.contains(&hex("Public")), "{all}");
}

#[test]
fn text_in_forms_and_new_characters_can_be_changed() {
    let mut ed = Editor::new_blank(400.0, 300.0).unwrap();
    let text = |s: &str, y: f32| NewAnnot::Text { rect: rect(20.0, y, 380.0, y + 20.0), text: s.into(), size: 14.0, color: RED };
    ed.add_annotation(0, &text("Total: 100 pounds", 20.0)).unwrap();
    ed.flatten().unwrap();
    change(&mut ed, 0, "Total: 100 pounds", "Total: 250 euros and 7 cents");
    let mut ed = reopen(&mut ed);
    assert_eq!(texts(&ed, 0), ["Total: 250 euros and 7 cents"]);
    if fonts::check("你好").is_err() {
        println!("SKIPPED: no Chinese font installed");
        return;
    }
    change(&mut ed, 0, "Total: 250 euros and 7 cents", "Total: 250 欧元");
    let mut ed = reopen(&mut ed);
    // The font put in for those characters lacks others, which come from a second one.
    change(&mut ed, 0, "Total: 250 欧元", "合计：250 欧元整 only");
    let ed = reopen(&mut ed);
    let l = &ed.text_lines(0).unwrap()[0];
    assert_eq!((l.text.as_str(), l.color), ("合计：250 欧元整 only", RED));
    assert!((l.size - 14.0).abs() < 0.01);
}

#[test]
fn text_that_cannot_be_changed_says_why() {
    let mut doc = nested();
    let form = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => reals(&[0.0, 0.0, 99.0, 99.0]) },
        b"BT /F1 9 Tf (Stamp) Tj ET".to_vec(),
    ));
    let c = content(&mut doc, "/X Do 1 0 0 1 50 50 cm /X Do BT /F1 12 Tf 3 Tr 5 200 Td (Hidden) Tj ET");
    let page = doc.page_iter().next().unwrap();
    let root = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
    let mut res = doc.get_dictionary(root).unwrap().get(b"Resources").unwrap().as_dict().unwrap().clone();
    res.set("XObject", dictionary! { "X" => form });
    let d = doc.get_dictionary_mut(page).unwrap();
    d.set("Contents", c);
    d.set("Resources", res);
    let mut ed = editor(doc);
    let lines = ed.text_lines(0).unwrap();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines.iter().all(|l| l.text == "Stamp" && l.problem.is_some()));
    assert!(ed.replace_line(0, 0, "Stamp", "x").is_err());
    let e = ed.replace_line(1, 0, "PAGE1", "नमस्ते").unwrap_err().to_string();
    assert!(e.contains("cannot be used"), "{e}");
}
