//! The fonts of a page as needed to read its text and to write more of it.

use crate::appearance::{helvetica_widths, win_ansi};
use crate::doc::*;
use crate::fonts::{SystemFont, installed};
use lopdf::{Dictionary, Document, Encoding, Object};
use std::cell::OnceCell;
use std::collections::HashMap;
use ttf_parser::{Face, GlyphId, OutlineBuilder, PlatformId, cff};

const MAX_FONT_FILE: usize = 64 * 1024 * 1024;

enum Kind {
    /// One byte per character; widths by code.
    Simple(Box<[Option<f32>; 256]>),
    /// Two bytes per character; widths by character number, and the default one.
    Identity(HashMap<u16, f32>, f32),
    /// UTF-16 codes, whose characters come from a standard East Asian collection.
    Unicode(HashMap<u16, f32>, f32),
}

pub(crate) struct PageFont<'a> {
    doc: &'a Document,
    dict: &'a Dictionary,
    kind: Kind,
    encoding: Encoding<'a>,
    /// Name without the mark of a subset.
    pub name: String,
    pub ascent: f32,
    pub descent: f32,
    flags: i64,
    embedded: bool,
    program: OnceCell<Option<(Vec<u8>, bool)>>,
}

/// One character code of a string and what is known about it.
pub(crate) struct Code {
    pub bytes: Vec<u8>,
    pub text: String,
    /// In 1/1000 of the font size.
    pub width: f32,
}

/// Reads the `W` array of a composite font.
fn cid_widths(doc: &Document, font: &Dictionary) -> HashMap<u16, f32> {
    let mut out = HashMap::new();
    let Some(list) = get_array(doc, font, b"W") else { return out };
    let mut items = list.iter().filter_map(|o| resolve(doc, o));
    while let Some(first) = items.next().and_then(number) {
        let first = first as u32;
        match items.next() {
            Some(Object::Array(a)) => {
                for (cid, w) in (first..=0xFFFF).zip(a) {
                    if let Some(w) = resolve(doc, w).and_then(number) {
                        out.insert(cid as u16, w);
                    }
                }
            }
            Some(last) => {
                let (Some(last), Some(w)) = (number(last), items.next().and_then(number)) else { break };
                (first..=(last as u32).min(0xFFFF)).for_each(|cid| _ = out.insert(cid as u16, w));
            }
            None => break,
        }
    }
    out
}

/// Fonts every reader has are often used without giving their measurements.
fn standard_width(name: &str, c: char) -> Option<f32> {
    if let Some(f) = lookalike(name, 0, false) {
        return f.find(c).map(|g| g.1);
    }
    let plain_helvetica = matches!(name, "Helvetica" | "Helvetica-Oblique" | "ArialMT" | "Arial");
    win_ansi(c).filter(|_| plain_helvetica).map(|code| helvetica_widths()[usize::from(code)])
}

/// An installed font that looks like the one named, down to its style. Without `any`,
/// only for the fonts whose widths are the same.
fn lookalike(name: &str, flags: i64, any: bool) -> Option<&'static SystemFont> {
    let n = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let bold = has(&["bold", "black", "heavy", "demi", "cmb", "sfbx"]) || flags & 1 << 18 != 0;
    let italic = has(&["italic", "oblique", "cmti", "cmsl", "sfti"]) || flags & 1 << 6 != 0;
    let known = if has(&["courier"]) {
        1
    } else if has(&["times"]) {
        2
    } else if has(&["helvetica", "arial"]) && !has(&["narrow", "neue", "condensed", "light", "black"]) {
        3
    } else if !any {
        return None;
    } else if flags & 1 != 0 || has(&["mono", "consol", "typewriter"]) {
        1
    } else if flags & 2 != 0 || has(&["serif", "roman", "georgia", "garamond", "cambria", "minion", "cmr", "cmb"]) && !has(&["sans"]) {
        2
    } else {
        3
    };
    let names = match known {
        1 => ["CourierNewPSMT", "CourierNewPS-BoldMT", "CourierNewPS-ItalicMT", "CourierNewPS-BoldItalicMT"],
        2 => ["TimesNewRomanPSMT", "TimesNewRomanPS-BoldMT", "TimesNewRomanPS-ItalicMT", "TimesNewRomanPS-BoldItalicMT"],
        _ => ["ArialMT", "Arial-BoldMT", "Arial-ItalicMT", "Arial-BoldItalicMT"],
    };
    installed(names[usize::from(bold) + 2 * usize::from(italic)])
}

/// Chinese PDFs may name fonts in Chinese, and older ones use Adobe's names for them.
fn alias(name: &str) -> Option<&'static str> {
    const SONG: &str = "SimSun";
    Some(match name {
        "宋体" | "STSong-Light" | "STSongStd-Light" | "AdobeSongStd-Light" => SONG,
        "黑体" => "SimHei",
        "微软雅黑" => "MicrosoftYaHei",
        "楷体" | "楷体_GB2312" => "KaiTi",
        "仿宋" | "仿宋_GB2312" => "FangSong",
        "等线" => "DengXian",
        _ => return None,
    })
}

fn font_name(raw: &[u8]) -> String {
    let raw = match raw.iter().position(|b| *b == b'+') {
        Some(6) => &raw[7..],
        _ => raw,
    };
    let name = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        // The usual fonts, named in the encoding of Chinese Windows.
        Err(_) => {
            const GBK: [(&[u8], &str); 5] = [
                (b"\xCB\xCE\xCC\xE5", "宋体"),
                (b"\xBA\xDA\xCC\xE5", "黑体"),
                (b"\xCE\xA2\xC8\xED\xD1\xC5\xBA\xDA", "微软雅黑"),
                (b"\xBF\xAC\xCC\xE5", "楷体"),
                (b"\xB7\xC2\xCB\xCE", "仿宋"),
            ];
            let known = GBK.iter().find(|(b, _)| raw.starts_with(b));
            known.map_or_else(|| String::from_utf8_lossy(raw).into_owned(), |k| k.1.to_owned())
        }
    };
    alias(&name).map_or(name, str::to_owned)
}

/// Finds out whether a glyph has any shape.
struct AnyOutline(bool);

impl OutlineBuilder for AnyOutline {
    fn move_to(&mut self, _: f32, _: f32) {}
    fn line_to(&mut self, _: f32, _: f32) {
        self.0 = true;
    }
    fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
        self.0 = true;
    }
    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
        self.0 = true;
    }
    fn close(&mut self) {}
}

/// The PostScript name of a character's glyph, for the ones worth looking up.
fn glyph_name(c: char) -> Option<String> {
    const NAMES: [(char, &str); 40] = [
        ('0', "zero"), ('1', "one"), ('2', "two"), ('3', "three"), ('4', "four"), ('5', "five"), ('6', "six"),
        ('7', "seven"), ('8', "eight"), ('9', "nine"), ('.', "period"), (',', "comma"), (':', "colon"),
        (';', "semicolon"), ('-', "hyphen"), ('!', "exclam"), ('?', "question"), ('(', "parenleft"),
        (')', "parenright"), ('/', "slash"), ('&', "ampersand"), ('%', "percent"), ('$', "dollar"), ('#', "numbersign"),
        ('@', "at"), ('*', "asterisk"), ('+', "plus"), ('=', "equal"), ('\'', "quotesingle"), ('"', "quotedbl"),
        ('’', "quoteright"), ('‘', "quoteleft"), ('“', "quotedblleft"), ('”', "quotedblright"), ('–', "endash"),
        ('—', "emdash"), ('_', "underscore"), ('[', "bracketleft"), (']', "bracketright"), ('€', "Euro"),
    ];
    if c.is_ascii_alphabetic() {
        return Some(c.to_string());
    }
    NAMES.iter().find(|n| n.0 == c).map(|n| n.1.to_owned())
}

impl<'a> PageFont<'a> {
    /// `None` for fonts whose text cannot be read or measured.
    pub fn load(doc: &'a Document, dict: &'a Dictionary) -> Option<Self> {
        let name = font_name(get_name(doc, dict, b"BaseFont").unwrap_or_default());
        let subtype = get_name(doc, dict, b"Subtype")?;
        let encoding = dict.get_font_encoding_with_limit(doc, MAX_DECODED).ok()?;
        let composite = subtype == b"Type0";
        let descendant = match get_array(doc, dict, b"DescendantFonts") {
            Some(a) if composite => Some(resolve(doc, a.first()?).and_then(as_dict)?),
            _ if composite => return None,
            _ => None,
        };
        let descriptor = get_dict(doc, descendant.unwrap_or(dict), b"FontDescriptor");
        let measure = |key: &[u8]| descriptor.and_then(|d| get_num(doc, d, key));
        let flags = descriptor.and_then(|d| get_int(doc, d, b"Flags")).unwrap_or(0);
        let embedded = descriptor.is_some_and(|d| [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().any(|k| d.has(k)));
        let unicode_map = get(doc, dict, b"ToUnicode").is_some_and(|o| matches!(o, Object::Stream(_)));

        let kind = if let Some(d) = descendant {
            let widths = cid_widths(doc, d);
            let default = get_num(doc, d, b"DW").unwrap_or(1000.0);
            match get_name(doc, dict, b"Encoding")? {
                b"Identity-H" if unicode_map => Kind::Identity(widths, default),
                e if e.starts_with(b"Uni") && e.ends_with(b"-H") && !e.windows(2).any(|w| w == b"HW")
                    && e.windows(3).any(|w| w == b"UCS" || w == b"UTF") && !e.windows(5).any(|w| w == b"UTF32" || w == b"UTF8-") =>
                {
                    Kind::Unicode(widths, default)
                }
                _ => return None,
            }
        } else {
            if !matches!(subtype, b"Type1" | b"MMType1" | b"TrueType") {
                return None;
            }
            // Its own, unknown order of characters.
            if embedded && flags & 4 != 0 && !unicode_map && !dict.has(b"Encoding") {
                return None;
            }
            if matches!(name.as_str(), "Symbol" | "ZapfDingbats") {
                return None;
            }
            let mut widths = Box::new([None; 256]);
            if let Some(list) = get_array(doc, dict, b"Widths") {
                let first = usize::try_from(get_int(doc, dict, b"FirstChar").unwrap_or(0)).ok()?;
                let missing = measure(b"MissingWidth").unwrap_or(0.0);
                for (i, w) in widths.iter_mut().enumerate() {
                    let given = i.checked_sub(first).and_then(|i| list.get(i));
                    *w = Some(given.and_then(|o| resolve(doc, o)).and_then(number).unwrap_or(missing));
                }
            } else {
                for (i, w) in widths.iter_mut().enumerate() {
                    let c = encoding.bytes_to_string(&[i as u8]).ok().and_then(|s| s.chars().next());
                    *w = c.and_then(|c| standard_width(&name, c));
                }
                widths[32]?;
            }
            Kind::Simple(widths)
        };
        let within = |v: Option<f32>, usual: f32, lo: f32, hi: f32| v.filter(|v| (lo..=hi).contains(v)).unwrap_or(usual);
        Some(Self {
            doc,
            dict: descendant.unwrap_or(dict),
            kind,
            encoding,
            name,
            ascent: within(measure(b"Ascent"), 750.0, 500.0, 1200.0) / 1000.0,
            descent: within(measure(b"Descent").map(|d| -d.abs()), -220.0, -500.0, -50.0) / 1000.0,
            flags,
            embedded,
            program: OnceCell::new(),
        })
    }

    pub fn split(&self, text: &[u8]) -> Vec<Code> {
        let mut out = vec![];
        let mut rest = text;
        while !rest.is_empty() {
            let len = match &self.kind {
                Kind::Simple(_) => 1,
                Kind::Unicode(..) if (0xD8..0xDC).contains(&rest[0]) => 4,
                _ => 2,
            };
            let (code, after) = rest.split_at(len.min(rest.len()));
            rest = after;
            out.push(Code { bytes: code.to_vec(), text: self.decode(code), width: self.width(code) });
        }
        out
    }

    fn decode(&self, code: &[u8]) -> String {
        let text = self.encoding.bytes_to_string(code).unwrap_or_default();
        let clean = |c: char| match c {
            '\u{a0}' => ' ',
            '\u{ad}' => '-',
            c if c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&c) => '\u{fffd}',
            c => c,
        };
        if text.is_empty() { "\u{fffd}".into() } else { text.chars().map(clean).collect() }
    }

    fn width(&self, code: &[u8]) -> f32 {
        let number = code.iter().fold(0u32, |v, b| v << 8 | u32::from(*b));
        match &self.kind {
            Kind::Simple(w) => w[number as usize & 255].unwrap_or(0.0),
            Kind::Identity(w, default) => w.get(&(number as u16)).copied().unwrap_or(*default),
            Kind::Unicode(w, default) => match number {
                // All these collections begin with the ASCII characters.
                0x20..=0x7E => w.get(&(number as u16 - 31)).copied().unwrap_or(*default),
                _ => *default,
            },
        }
    }

    /// The code that draws `c`, if this font surely has it.
    pub fn encode(&self, c: char) -> Option<Code> {
        let bytes = self.encoding.string_to_bytes(c.encode_utf8(&mut [0; 4]));
        let fits = match &self.kind {
            Kind::Simple(_) => bytes.len() == 1,
            Kind::Identity(..) => bytes.len() == 2,
            Kind::Unicode(..) => bytes.len() == 2 * c.len_utf16(),
        };
        let width = self.width(&bytes);
        let known = fits && width > 0.0 && self.decode(&bytes).chars().eq([c]);
        (known && (c == ' ' || self.draws(&bytes, c))).then(|| Code { bytes, text: c.into(), width })
    }

    /// Embedded fonts usually hold only the characters the document already used.
    fn draws(&self, code: &[u8], c: char) -> bool {
        if !self.embedded {
            return match self.kind {
                Kind::Simple(_) => win_ansi(c).is_some(),
                _ => true,
            };
        }
        let Some((data, truetype)) = self.program.get_or_init(|| self.read_program()) else { return false };
        let number = code.iter().fold(0u16, |v, b| v << 8 | u16::from(*b));
        let mut shape = AnyOutline(false);
        if *truetype {
            let Ok(face) = Face::parse(data, 0) else { return false };
            let glyph = match &self.kind {
                Kind::Simple(_) => self.truetype_glyph(&face, code[0], c),
                _ => self.mapped_glyph(number),
            };
            _ = glyph.filter(|g| g.0 != 0).and_then(|g| face.outline_glyph(g, &mut shape));
        } else {
            let Some(table) = cff::Table::parse(data) else { return false };
            let glyph = match &self.kind {
                Kind::Simple(_) => glyph_name(c).and_then(|n| table.glyph_index_by_name(&n)),
                _ if table.glyph_cid(GlyphId(0)).is_some() => {
                    (0..table.number_of_glyphs()).map(GlyphId).find(|g| table.glyph_cid(*g) == Some(number))
                }
                _ => Some(GlyphId(number)),
            };
            _ = glyph.filter(|g| g.0 != 0).and_then(|g| table.outline(g, &mut shape).ok());
        }
        shape.0
    }

    /// The font file and whether it has TrueType outlines.
    fn read_program(&self) -> Option<(Vec<u8>, bool)> {
        let d = get_dict(self.doc, self.dict, b"FontDescriptor")?;
        let read = |key: &[u8]| match get(self.doc, d, key)? {
            Object::Stream(s) => Some((s.get_plain_content_with_limit(MAX_FONT_FILE).ok()?, &s.dict)),
            _ => None,
        };
        if let Some((data, _)) = read(b"FontFile2") {
            return Some((data, true));
        }
        let (data, dict) = read(b"FontFile3")?;
        match get_name(self.doc, dict, b"Subtype")? {
            b"Type1C" | b"CIDFontType0C" => Some((data, false)),
            _ => None,
        }
    }

    fn mapped_glyph(&self, cid: u16) -> Option<GlyphId> {
        match get(self.doc, self.dict, b"CIDToGIDMap") {
            Some(Object::Stream(s)) => {
                let map = s.get_plain_content_with_limit(MAX_DECODED).ok()?;
                let at = usize::from(cid) * 2;
                Some(GlyphId(u16::from_be_bytes([*map.get(at)?, *map.get(at + 1)?])))
            }
            _ => Some(GlyphId(cid)),
        }
    }

    fn truetype_glyph(&self, face: &Face, code: u8, c: char) -> Option<GlyphId> {
        let tables = face.tables().cmap?.subtables;
        let table = |platform, encoding| {
            tables.into_iter().find(|t| t.platform_id == platform && t.encoding_id == encoding)
        };
        if let Some(t) = table(PlatformId::Windows, 1).filter(|_| self.dict.has(b"Encoding")) {
            return t.glyph_index(c as u32);
        }
        if let Some(t) = table(PlatformId::Windows, 0) {
            return t.glyph_index(0xF000 + u32::from(code)).or_else(|| t.glyph_index(code.into()));
        }
        // The first half of the old Mac encoding is ASCII; the rest differs.
        table(PlatformId::Macintosh, 0).filter(|_| c.is_ascii()).and_then(|t| t.glyph_index(code.into()))
    }

    /// Installed fonts to use for characters this one lacks: the same font, then a similar one.
    pub fn substitutes(&self) -> Vec<&'static SystemFont> {
        [installed(&self.name), lookalike(&self.name, self.flags, true)].into_iter().flatten().collect()
    }
}
