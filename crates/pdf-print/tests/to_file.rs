//! Prints to a PDF file and looks at the result. Never uses a real printer.

use pdf_core::{Editor, NewAnnot, Rect};
use pdf_print::Document;
use pdf_render::{Area, PrintSource};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Three upright pages, the second one turned on its side; each says something else.
fn sample() -> Document {
    let mut e = Editor::new_blank(595.0, 842.0).unwrap();
    e.insert_blank_page(1, 595.0, 842.0).unwrap();
    e.insert_blank_page(2, 595.0, 842.0).unwrap();
    for (page, text) in ["First page", "Second page", "Third 第三页"].into_iter().enumerate() {
        let rect = Rect { x0: 60.0, y0: 60.0, x1: 400.0, y1: 100.0 };
        e.add_annotation(page, &NewAnnot::Text { rect, text: text.into(), size: 24.0, color: [200, 0, 0] }).unwrap();
    }
    e.rotate_pages(&[1], 1).unwrap();
    Document { bytes: Arc::new(e.to_bytes().unwrap()), title: "PDFViewer test 测试".into(), page_count: 3 }
}

/// The printed file, once the system has finished writing it.
fn wait_for(file: &Path) -> PrintSource {
    let end = Instant::now() + Duration::from_secs(40);
    loop {
        if let Ok(bytes) = std::fs::read(file)
            && let Ok(pdf) = PrintSource::open(Arc::new(bytes))
        {
            return pdf;
        }
        assert!(Instant::now() < end, "no printed file appeared");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Bounds of everything red on the page, as fractions of its size.
fn red_bounds(pdf: &PrintSource, page: usize) -> [f32; 4] {
    let (w, h) = pdf.page_size(page).unwrap();
    let (w, h) = (w.round() as usize, h.round() as usize);
    let pixels = pdf.draw(page, (w, h), false, Area { x: 0, y: 0, width: w, height: h }).unwrap();
    let mut b = [1.0f32, 1.0, 0.0, 0.0];
    for (i, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if p[2] > 120 && p[0] < 110 && p[1] < 110 {
            let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    assert!(b[0] < b[2], "nothing is printed on page {}", page + 1);
    b
}

fn main() {
    let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vendor/pdfium");
    let dirs: Vec<PathBuf> = ["win-x64/bin", "win-arm64/bin", "mac-univ/lib", "mac-arm64/lib", "mac-x64/lib"]
        .iter()
        .map(|d| vendor.join(d))
        .filter(|d| d.is_dir())
        .collect();
    pdf_render::init(&dirs).unwrap();
    let file = std::env::temp_dir().join(format!("pdfviewer-print-test-{}.pdf", std::process::id()));
    let doc = sample();
    let Some(pages) = print(&doc, &file) else {
        println!("SKIPPED: this system cannot print to a PDF file");
        return;
    };
    let printed = wait_for(&file);
    let _ = std::fs::remove_file(&file);
    assert_eq!(printed.page_count().unwrap(), pages.len());

    let original = PrintSource::open(doc.bytes.clone()).unwrap();
    for (i, page) in pages.iter().enumerate() {
        let (want, got) = (red_bounds(&original, *page), red_bounds(&printed, i));
        let (w, h) = printed.page_size(i).unwrap();
        println!("page {} on {w} x {h}: {want:.2?} printed at {got:.2?}", page + 1);
        // The paper may be another size, or the page may be turned to fit it. In both
        // cases the text stays in the same part of the sheet and is about as large.
        let area = |b: [f32; 4]| (b[2] - b[0]) * (b[3] - b[1]);
        let ratio = area(got) / area(want);
        assert!((0.6..1.5).contains(&ratio), "page {}: text has {ratio} times its size", page + 1);
        if original.page_size(*page).unwrap().0 < original.page_size(*page).unwrap().1 {
            assert!((want[0] - got[0]).abs() < 0.08 && (want[1] - got[1]).abs() < 0.08, "text has moved");
        }
    }
    println!("printing to a file: ok");
}

/// Prints without any window. The pages printed, or `None` if that is not possible here.
#[cfg(windows)]
fn print(doc: &Document, file: &Path) -> Option<Vec<usize>> {
    const PRINTER: &str = "Microsoft Print to PDF";
    let pages = vec![2, 0, 1];
    if !pdf_print::has_printer(PRINTER) {
        return None;
    }
    assert!(pdf_print::Ticket::new(PRINTER, pages.clone()).print(doc, Some(file)).unwrap());
    Some(pages)
}

#[cfg(target_os = "macos")]
fn print(doc: &Document, file: &Path) -> Option<Vec<usize>> {
    assert!(pdf_print::run(doc, Some(file)).unwrap());
    Some(vec![0, 1, 2])
}

#[cfg(not(any(windows, target_os = "macos")))]
fn print(_: &Document, _: &Path) -> Option<Vec<usize>> {
    None
}
