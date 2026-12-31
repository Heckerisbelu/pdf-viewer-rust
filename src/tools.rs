//! The tool strip: which tools exist and their current style options.

use crate::icons::Icon;
use pdf_core::{MarkupKind, Rgb};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Select, Hand, Highlight, Underline, Strike, Note, EditText, Text, Draw, Rectangle, Ellipse, Line, Arrow, Image, Sign,
}

impl Tool {
    /// Toolbar order; the inner slices are separated by dividers.
    pub const GROUPS: [&'static [Tool]; 4] = [
        &[Tool::Select, Tool::Hand],
        &[Tool::Highlight, Tool::Underline, Tool::Strike, Tool::Note],
        &[Tool::EditText, Tool::Text, Tool::Draw, Tool::Rectangle, Tool::Ellipse, Tool::Line, Tool::Arrow],
        &[Tool::Image, Tool::Sign],
    ];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Hand => "Hand",
            Tool::Highlight => "Highlight",
            Tool::Underline => "Underline",
            Tool::Strike => "Strikethrough",
            Tool::Note => "Note",
            Tool::EditText => "Edit text",
            Tool::Text => "Text box",
            Tool::Draw => "Draw",
            Tool::Rectangle => "Rectangle",
            Tool::Ellipse => "Ellipse",
            Tool::Line => "Line",
            Tool::Arrow => "Arrow",
            Tool::Image => "Image",
            Tool::Sign => "Sign",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Tool::Select => "Drag over text to select it. Click a comment, shape or picture to move, resize or delete it.",
            Tool::Hand => "Drag to move around the document.",
            Tool::Highlight | Tool::Underline | Tool::Strike => "Drag over text to mark it.",
            Tool::Note => "Click where the note should go.",
            Tool::EditText => "Click a line of the document to change it. Press Enter when done.",
            Tool::Text => "Click or drag a box, then type.",
            Tool::Draw => "Drag to draw freehand.",
            Tool::Rectangle | Tool::Ellipse => "Drag to draw the shape. Hold Shift for equal sides.",
            Tool::Line | Tool::Arrow => "Drag from start to end. Hold Shift for straight angles.",
            Tool::Image => "Click where the picture should go.",
            Tool::Sign => "Click where the signature should go.",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Tool::Select => Icon::Select,
            Tool::Hand => Icon::Hand,
            Tool::Highlight => Icon::Highlight,
            Tool::Underline => Icon::Underline,
            Tool::Strike => Icon::Strike,
            Tool::Note => Icon::Note,
            Tool::EditText => Icon::EditText,
            Tool::Text => Icon::Text,
            Tool::Draw => Icon::Draw,
            Tool::Rectangle => Icon::Rectangle,
            Tool::Ellipse => Icon::Ellipse,
            Tool::Line => Icon::Line,
            Tool::Arrow => Icon::Arrow,
            Tool::Image => Icon::Image,
            Tool::Sign => Icon::Sign,
        }
    }

    pub fn markup(self) -> Option<MarkupKind> {
        match self {
            Tool::Highlight => Some(MarkupKind::Highlight),
            Tool::Underline => Some(MarkupKind::Underline),
            Tool::Strike => Some(MarkupKind::StrikeOut),
            _ => None,
        }
    }

    pub fn has_color(self) -> bool {
        !matches!(self, Tool::Select | Tool::Hand | Tool::EditText | Tool::Image | Tool::Sign)
    }
    pub fn has_width(self) -> bool {
        matches!(self, Tool::Draw | Tool::Rectangle | Tool::Ellipse | Tool::Line | Tool::Arrow)
    }
    pub fn has_fill(self) -> bool {
        matches!(self, Tool::Rectangle | Tool::Ellipse)
    }
}

pub const SWATCHES: [Rgb; 8] = [
    [17, 24, 39],
    [220, 38, 38],
    [234, 88, 12],
    [250, 204, 21],
    [22, 163, 74],
    [14, 165, 233],
    [37, 99, 235],
    [147, 51, 234],
];

#[derive(Clone, Debug)]
pub struct Style {
    pub color: Rgb,
    pub width: f32,
    pub size: f32,
    pub fill: Option<Rgb>,
}

/// Each tool remembers its own style.
pub struct Styles(std::collections::HashMap<Tool, Style>);

impl Default for Styles {
    fn default() -> Self {
        Self(Tool::GROUPS.iter().flat_map(|g| g.iter()).map(|t| (*t, Self::initial(*t))).collect())
    }
}

impl Styles {
    fn initial(t: Tool) -> Style {
        let color = match t {
            Tool::Highlight | Tool::Note => [250, 204, 21],
            Tool::Underline => [22, 163, 74],
            Tool::Text => [17, 24, 39],
            Tool::Draw => [37, 99, 235],
            _ => [220, 38, 38],
        };
        Style { color, width: 2.0, size: 14.0, fill: None }
    }
    pub fn get(&self, t: Tool) -> Style {
        self.0.get(&t).cloned().unwrap_or_else(|| Self::initial(t))
    }
    pub fn get_mut(&mut self, t: Tool) -> &mut Style {
        self.0.entry(t).or_insert_with(|| Self::initial(t))
    }
}
