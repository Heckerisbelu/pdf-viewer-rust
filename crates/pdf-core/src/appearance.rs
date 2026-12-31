//! Building blocks for appearance streams: fonts, text layout, paths and images.

use crate::doc::{add_object, reals};
use crate::{ObjId, Pt, Rgb};
use anyhow::{Context, Result, anyhow};
use image::ImageDecoder;
use lopdf::{Dictionary, Document, Object, Stream};
use std::io::{Cursor, Write};

pub(crate) const ASCENT: f32 = 0.718;
pub(crate) const DESCENT: f32 = 0.207;

/// Advance widths of Helvetica for WinAnsi codes 32..=255 (0 = unused code).
#[rustfmt::skip]
const HELVETICA: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 0,
    556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0,
    0, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0, 500, 667,
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333,
    400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500,
];

/// WinAnsi codes 0x80..=0x9F.
const WIN_ANSI_HIGH: [char; 32] = [
    '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', '\0', '‘', '’', '“', '”', '•',
    '–', '—', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
];

/// Code of a character in the built-in font.
pub(crate) fn win_ansi(c: char) -> Option<u8> {
    match c {
        '\n' | ' '..='~' | '\u{a0}'..='ÿ' => Some(c as u32 as u8),
        '\t' => Some(b' '),
        '\0' => None,
        _ => WIN_ANSI_HIGH.iter().position(|h| *h == c).map(|i| 0x80 + i as u8),
    }
}

pub(crate) struct Font {
    pub name: String,
    /// Font dictionary or a reference to it.
    pub object: Object,
    /// Widths by character code, in 1/1000 em.
    pub widths: [f32; 256],
}

impl Font {
    pub fn helvetica() -> Self {
        let mut d = Dictionary::new();
        d.set("Type", "Font");
        d.set("Subtype", "Type1");
        d.set("BaseFont", "Helvetica");
        d.set("Encoding", "WinAnsiEncoding");
        Font { name: "Helv".into(), object: d.into(), widths: helvetica_widths() }
    }

    pub fn dingbats() -> Self {
        let mut d = Dictionary::new();
        d.set("Type", "Font");
        d.set("Subtype", "Type1");
        d.set("BaseFont", "ZapfDingbats");
        let mut widths = [788.0; 256];
        for (code, w) in [(b'4', 846.0), (b'8', 760.0), (b'l', 791.0), (b'n', 761.0), (b'H', 816.0)] {
            widths[code as usize] = w;
        }
        Font { name: "ZaDb".into(), object: d.into(), widths }
    }
}

pub(crate) fn helvetica_widths() -> [f32; 256] {
    let mut w = [0.0; 256];
    for (i, v) in HELVETICA.iter().enumerate() {
        w[i + 32] = *v as f32;
    }
    w
}

/// Compact number for content streams.
fn num(v: f32) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// Content stream under construction, in a y-up space with the origin bottom-left.
#[derive(Default)]
pub(crate) struct Canvas {
    pub out: Vec<u8>,
    pub resources: Dictionary,
}

impl Canvas {
    pub fn op(&mut self, args: &[f32], op: &str) {
        for a in args {
            self.out.extend(num(*a).bytes());
            self.out.push(b' ');
        }
        self.out.extend(op.bytes());
        self.out.push(b'\n');
    }

    pub fn raw(&mut self, s: &str) {
        self.out.extend(s.bytes());
        self.out.push(b'\n');
    }

    pub fn fill_color(&mut self, c: Rgb) {
        self.op(&c.map(|v| v as f32 / 255.0), "rg");
    }

    pub fn stroke_color(&mut self, c: Rgb) {
        self.op(&c.map(|v| v as f32 / 255.0), "RG");
    }

    pub fn resource(&mut self, category: &str, name: &str, value: Object) {
        if !self.resources.has(category.as_bytes()) {
            self.resources.set(category, Dictionary::new());
        }
        if let Ok(d) = self.resources.get_mut(category.as_bytes()).and_then(Object::as_dict_mut) {
            d.set(name, value);
        }
    }

    pub fn graphics_state(&mut self, opacity: f32, multiply: bool) {
        if opacity >= 1.0 && !multiply {
            return;
        }
        let mut gs = Dictionary::new();
        gs.set("Type", "ExtGState");
        gs.set("CA", opacity.clamp(0.0, 1.0));
        gs.set("ca", opacity.clamp(0.0, 1.0));
        if multiply {
            gs.set("BM", "Multiply");
        }
        self.resource("ExtGState", "GS0", gs.into());
        self.raw("/GS0 gs");
    }

    pub fn font(&mut self, font: &Font, size: f32) {
        self.resource("Font", &font.name, font.object.clone());
        self.out.push(b'/');
        for b in font.name.bytes() {
            if b.is_ascii_alphanumeric() || b"_-+.,".contains(&b) {
                self.out.push(b);
            } else {
                self.out.extend(format!("#{b:02X}").bytes());
            }
        }
        self.out.push(b' ');
        self.op(&[size], "Tf");
    }

    /// Shows encoded text; must be inside `BT`/`ET`.
    pub fn show(&mut self, text: &[u8]) {
        self.out.push(b'(');
        for b in text {
            match b {
                b'(' | b')' | b'\\' => self.out.extend([b'\\', *b]),
                b'\r' | b'\n' => self.out.push(b' '),
                _ => self.out.push(*b),
            }
        }
        self.out.extend(b") Tj\n");
    }

    pub fn polygon(&mut self, points: &[Pt], op: &str) {
        for (i, p) in points.iter().enumerate() {
            self.op(&[p.x, p.y], if i == 0 { "m" } else { "l" });
        }
        self.raw(op);
    }

    /// Smooth curve through a pen stroke.
    pub fn pen_stroke(&mut self, pts: &[Pt]) {
        let Some(first) = pts.first() else { return };
        self.op(&[first.x, first.y], "m");
        if pts.len() == 1 {
            // A round cap turns this into a dot.
            self.op(&[first.x + 0.01, first.y], "l");
            return;
        }
        let mut at = *first;
        for w in pts[1..].windows(2) {
            let end = Pt::new((w[0].x + w[1].x) / 2.0, (w[0].y + w[1].y) / 2.0);
            let c = w[0];
            let third = |a: f32, b: f32| a + (b - a) * 2.0 / 3.0;
            self.op(
                &[third(at.x, c.x), third(at.y, c.y), third(end.x, c.x), third(end.y, c.y), end.x, end.y],
                "c",
            );
            at = end;
        }
        let last = pts[pts.len() - 1];
        self.op(&[last.x, last.y], "l");
    }

    pub fn ellipse(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        const K: f32 = 0.552_284_8;
        let (cx, cy, rx, ry) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, (x1 - x0) / 2.0, (y1 - y0) / 2.0);
        self.op(&[x1, cy], "m");
        self.op(&[x1, cy + K * ry, cx + K * rx, y1, cx, y1], "c");
        self.op(&[cx - K * rx, y1, x0, cy + K * ry, x0, cy], "c");
        self.op(&[x0, cy - K * ry, cx - K * rx, y0, cx, y0], "c");
        self.op(&[cx + K * rx, y0, x1, cy - K * ry, x1, cy], "c");
        self.raw("h");
    }

    /// Finishes a form XObject of the given size, turned `rotate` degrees so that it
    /// is upright on a page displayed with that rotation.
    pub fn into_form(self, w: f32, h: f32, rotate: u16) -> Stream {
        let mut d = Dictionary::new();
        d.set("Type", "XObject");
        d.set("Subtype", "Form");
        d.set("BBox", reals(&[0.0, 0.0, w, h]));
        let m = match rotate {
            90 => [0, 1, -1, 0],
            180 => [-1, 0, 0, -1],
            270 => [0, -1, 1, 0],
            _ => [1, 0, 0, 1],
        };
        d.set("Matrix", m.into_iter().chain([0, 0]).map(Object::from).collect::<Vec<_>>());
        d.set("Resources", self.resources);
        let mut s = Stream::new(d, self.out);
        let _ = s.compress();
        s
    }
}

/// Number of colour components of a baseline or progressive JPEG.
fn jpeg_components(data: &[u8]) -> Option<u8> {
    let mut i = 2;
    loop {
        while *data.get(i)? == 0xFF && *data.get(i + 1)? == 0xFF {
            i += 1;
        }
        if data[i] != 0xFF {
            return None;
        }
        let marker = *data.get(i + 1)?;
        if (0xC0..=0xC2).contains(&marker) {
            // Precision must be 8 bits.
            return (*data.get(i + 4)? == 8).then_some(*data.get(i + 9)?);
        }
        if (0xC3..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            return None;
        }
        i += 2 + u16::from_be_bytes([*data.get(i + 2)?, *data.get(i + 3)?]) as usize;
    }
}

/// Adds an encoded PNG or JPEG as an image XObject, upright and with transparency.
pub(crate) fn add_image(doc: &mut Document, data: &[u8]) -> Result<ObjId> {
    let err = || "the picture could not be read; use a PNG or JPEG file";
    let reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let format = reader.format().with_context(err)?;
    let mut decoder = reader.into_decoder().with_context(err)?;
    let (w, h) = decoder.dimensions();
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);

    let image_dict = |w: u32, h: u32, space: &str| {
        let mut d = Dictionary::new();
        d.set("Type", "XObject");
        d.set("Subtype", "Image");
        d.set("Width", w as i64);
        d.set("Height", h as i64);
        d.set("BitsPerComponent", 8);
        d.set("ColorSpace", space);
        d
    };

    if format == image::ImageFormat::Jpeg && orientation == image::metadata::Orientation::NoTransforms {
        let space = match jpeg_components(data) {
            Some(1) => Some("DeviceGray"),
            Some(3) => Some("DeviceRGB"),
            _ => None,
        };
        if let Some(space) = space {
            // Decode once so that a damaged file is reported now, not when displayed.
            image::DynamicImage::from_decoder(decoder).with_context(err)?;
            let mut d = image_dict(w, h, space);
            d.set("Filter", "DCTDecode");
            return add_object(doc, Stream::new(d, data.to_vec()).with_compression(false));
        }
    }

    let mut img = image::DynamicImage::from_decoder(decoder).with_context(err)?;
    img.apply_orientation(orientation);
    let (w, h) = (img.width(), img.height());
    if format == image::ImageFormat::Jpeg {
        let mut out = vec![];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92)
            .encode_image(&img.to_rgb8())
            .map_err(|e| anyhow!("the picture could not be converted: {e}"))?;
        let mut d = image_dict(w, h, "DeviceRGB");
        d.set("Filter", "DCTDecode");
        return add_object(doc, Stream::new(d, out).with_compression(false));
    }
    let rgba = img.to_rgba8();
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    let mut alpha = Vec::with_capacity(rgba.len() / 4);
    for p in rgba.pixels() {
        rgb.write_all(&p.0[..3])?;
        alpha.push(p.0[3]);
    }
    let mut d = image_dict(w, h, "DeviceRGB");
    if alpha.iter().any(|a| *a != 255) {
        let mut mask = Stream::new(image_dict(w, h, "DeviceGray"), alpha);
        mask.compress()?;
        d.set("SMask", add_object(doc, mask)?);
    }
    let mut s = Stream::new(d, rgb);
    s.compress()?;
    add_object(doc, s)
}

/// Font, size and colour from a default appearance string such as `/Helv 12 Tf 0 g`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DefaultAppearance {
    pub font: String,
    pub size: f32,
    pub color: Rgb,
}

impl DefaultAppearance {
    pub fn parse(da: &[u8]) -> Self {
        let mut r = DefaultAppearance { font: "Helv".into(), size: 0.0, color: [0, 0, 0] };
        let text = String::from_utf8_lossy(da);
        let tokens: Vec<&str> = text.split_ascii_whitespace().collect();
        for (i, t) in tokens.iter().enumerate() {
            let args = |n: usize| -> Option<Vec<f32>> {
                let v: Vec<f32> = tokens[i.checked_sub(n)?..i].iter().filter_map(|t| t.parse().ok()).collect();
                (v.len() == n && v.iter().all(|x| x.is_finite())).then_some(v)
            };
            match *t {
                "Tf" if i >= 2 => {
                    if let Some(name) = tokens[i - 2].strip_prefix('/') {
                        r.font = name.into();
                    }
                    if let Some(v) = args(1) {
                        r.size = v[0].abs().min(1000.0);
                    }
                }
                "g" => r.color = args(1).map_or(r.color, |v| components_to_rgb(&v).unwrap_or(r.color)),
                "rg" => r.color = args(3).map_or(r.color, |v| components_to_rgb(&v).unwrap_or(r.color)),
                "k" => r.color = args(4).map_or(r.color, |v| components_to_rgb(&v).unwrap_or(r.color)),
                _ => {}
            }
        }
        r
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let [r, g, b] = self.color.map(|v| num(v as f32 / 255.0));
        format!("/{} {} Tf {r} {g} {b} rg", self.font, num(self.size)).into_bytes()
    }
}

/// Grey, RGB or CMYK components as used in `/C`, `/IC`, `/BG` and `/BC`.
pub(crate) fn components_to_rgb(v: &[f32]) -> Option<Rgb> {
    let byte = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    match *v {
        [g] => Some([byte(g); 3]),
        [r, g, b] => Some([byte(r), byte(g), byte(b)]),
        [c, m, y, k] => Some([c, m, y].map(|x| byte((1.0 - x) * (1.0 - k)))),
        _ => None,
    }
}

pub(crate) fn rgb_object(c: Rgb) -> Object {
    reals(&c.map(|v| v as f32 / 255.0))
}
