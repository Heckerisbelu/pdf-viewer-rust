//! PDFium-backed display: rendering, text, search and outline. Never edits.
//! Coordinates are view space and pages 0-based, as in `pdf_core`.

mod lib_pdfium;
mod normalize;
mod print;
mod search;
mod text;
mod worker;

pub use normalize::{Normalized, OpenError, normalize};
pub use print::PrintSource;
pub use search::contains;
pub use text::{PageText, Selection, TextChar};
pub use worker::Worker;

use pdf_core::Rect;
use std::path::PathBuf;
use std::sync::Arc;

/// Loads the PDFium library from the first directory that has it. Call once, first.
/// Further calls do nothing once the library is loaded.
pub fn init(dirs: &[PathBuf]) -> anyhow::Result<()> {
    lib_pdfium::init(dirs)
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub page: usize,
    /// One rect per line the hit spans.
    pub rects: Vec<Rect>,
}

#[derive(Clone, Debug)]
pub struct OutlineItem {
    pub title: String,
    pub page: Option<usize>,
    pub children: Vec<OutlineItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// `scale` is pixels per point. `thumbnail` requests run after full pages.
    /// Very large bitmaps are reduced, so check `width` and `height` in the reply.
    Page { page: usize, scale: f32, thumbnail: bool },
    /// Part of a page, for zoom levels at which the whole page would be too large.
    Detail { page: usize, scale: f32, area: Area },
    Text { page: usize },
    /// Case-insensitive; replaces any search still running.
    Search { query: String },
    Outline,
}

/// Part of a page in pixels of the whole page at some scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

pub enum Reply {
    /// `scale` is the one requested, even if the bitmap had to be smaller.
    Page { rev: u64, page: usize, scale: f32, thumbnail: bool, width: usize, height: usize, rgba: Vec<u8> },
    /// `area` may be smaller than asked for at the edges of the page.
    Detail { rev: u64, page: usize, scale: f32, area: Area, rgba: Vec<u8> },
    Text { rev: u64, page: usize, text: Arc<PageText> },
    /// Sent once, when the whole document has been searched.
    Search { rev: u64, query: String, hits: Vec<SearchHit> },
    Outline { rev: u64, items: Vec<OutlineItem> },
    /// Sent once per broken page; later requests for that page are ignored. Without a page
    /// the whole document cannot be displayed.
    Error { rev: u64, page: Option<usize>, message: String },
}
