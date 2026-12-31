//! PDF structure editing. `Editor` is the source of truth for the open document;
//! `pdf-render` only displays the bytes it produces. All coordinates are view space
//! (see `geom`), all page numbers are 0-based.

mod annots;
mod appearance;
mod cleanup;
mod content;
mod doc;
mod fonts;
mod forms;
pub mod geom;
mod links;
mod pagefont;
mod pages;
mod text_edit;
#[cfg(test)]
mod tests;

pub use fonts::is_cjk;
pub use geom::{PageGeom, Pt, Rect};
pub use text_edit::TextLine;

/// PDF object number and generation. Stable across `to_bytes` / `open`.
pub type ObjId = (u32, u16);
pub type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkupKind {
    Highlight,
    Underline,
    StrikeOut,
}

/// An annotation to create. Every variant gets a real appearance stream.
#[derive(Clone, Debug)]
pub enum NewAnnot {
    /// One rect per text line.
    Markup { kind: MarkupKind, rects: Vec<Rect>, color: Rgb, contents: String },
    /// Sticky note icon with its top-left at `at`.
    Note { at: Pt, contents: String, color: Rgb },
    /// Editable text box. `rect` width wraps the text; height grows to fit. Characters the
    /// built-in font lacks are drawn with an installed font, embedded in the file.
    Text { rect: Rect, text: String, size: f32, color: Rgb },
    Ink { strokes: Vec<Vec<Pt>>, color: Rgb, width: f32, opacity: f32 },
    Rectangle { rect: Rect, color: Rgb, fill: Option<Rgb>, width: f32 },
    Ellipse { rect: Rect, color: Rgb, fill: Option<Rgb>, width: f32 },
    Line { from: Pt, to: Pt, color: Rgb, width: f32, arrow: bool },
    /// Picture stamp from encoded PNG or JPEG bytes; alpha is kept.
    Image { rect: Rect, data: Vec<u8> },
    /// Drawn signature: strokes in 0..1 x 0..1, scaled into `rect`.
    Signature { rect: Rect, strokes: Vec<Vec<Pt>>, color: Rgb, width: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnotKind {
    Markup(MarkupKind),
    Note,
    Text,
    Ink,
    Rectangle,
    Ellipse,
    Line,
    Stamp,
    /// Shown, listed and deletable, but not movable (links excluded entirely).
    Other,
}

#[derive(Clone, Debug)]
pub struct AnnotInfo {
    pub id: ObjId,
    pub kind: AnnotKind,
    pub rect: Rect,
    pub contents: String,
    pub author: String,
    pub color: Option<Rgb>,
    /// For `Text`.
    pub font_size: Option<f32>,
    pub movable: bool,
    pub resizable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(String),
    /// Checkbox or radio button widget on/off.
    Checked(bool),
    /// Selected option (combo or list box).
    Choice(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text { multiline: bool, password: bool, max_len: Option<usize> },
    CheckBox,
    Radio,
    Choice { options: Vec<String>, editable: bool },
    /// Push buttons and signature fields: displayed, not fillable.
    Unsupported,
}

/// One widget. A field with several widgets is reported once per widget.
#[derive(Clone, Debug)]
pub struct FormWidget {
    pub id: ObjId,
    pub name: String,
    pub rect: Rect,
    pub kind: FieldKind,
    pub value: FieldValue,
    pub read_only: bool,
}

/// Where a link on a page leads.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkTarget {
    Page(usize),
    /// An `http`, `https` or `mailto` address.
    Web(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub rect: Rect,
    pub target: LinkTarget,
}

/// The open document. See `doc`, `annots`, `forms` and `pages` for its methods.
pub struct Editor {
    pub(crate) doc: lopdf::Document,
    /// Page objects in display order, each listed once.
    pub(crate) pages: Vec<ObjId>,
}
