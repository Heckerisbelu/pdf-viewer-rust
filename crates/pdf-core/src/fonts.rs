//! Text that needs more than the built-in Helvetica: finds installed fonts, lays text
//! out over several fonts, and embeds the characters used.

use crate::ObjId;
use crate::appearance::{Canvas, Font, win_ansi};
use crate::doc::{add_object, reals};
use anyhow::{Context, Result, anyhow, bail};
use lopdf::{Dictionary, Document, Object, Stream};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, OnceLock};
use subsetter::GlyphRemapper;
use ttf_parser::{Face, Permissions, RawFace, Tag, name_id};

/// Installed fonts in order of preference; the first one that has a character is used.
/// The second part picks one font of a collection by its PostScript name.
#[cfg(windows)]
const FONT_FILES: &[(&str, &str)] = &[
    ("msyh.ttc", "MicrosoftYaHei"),
    ("Deng.ttf", ""),
    ("simhei.ttf", ""),
    ("simsun.ttc", "SimSun"),
    ("msjh.ttc", "MicrosoftJhengHeiRegular"),
    ("malgun.ttf", ""),
    ("YuGothR.ttc", "YuGothic-Regular"),
    ("msgothic.ttc", "MS-Gothic"),
    ("segoeui.ttf", ""),
    ("seguisym.ttf", ""),
    ("simsunb.ttf", ""),
    ("SimsunExtG.ttf", ""),
];
#[cfg(target_os = "macos")]
const FONT_FILES: &[(&str, &str)] = &[
    ("/System/Library/Fonts/PingFang.ttc", "PingFangSC-Regular"),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", "HiraginoSansGB-W3"),
    ("/System/Library/Fonts/STHeiti Light.ttc", "STHeitiSC-Light"),
    ("/System/Library/Fonts/STHeiti Medium.ttc", "STHeitiSC-Medium"),
    ("/System/Library/Fonts/Supplemental/Songti.ttc", "STSongti-SC-Regular"),
    ("/System/Library/Fonts/AppleSDGothicNeo.ttc", "AppleSDGothicNeo-Regular"),
    ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", ""),
    ("/Library/Fonts/Arial Unicode.ttf", ""),
];
#[cfg(not(any(windows, target_os = "macos")))]
const FONT_FILES: &[(&str, &str)] = &[
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", "NotoSansCJKsc-Regular"),
    ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", ""),
];

pub(crate) struct SystemFont {
    path: PathBuf,
    index: u32,
    name: String,
    /// CFF outlines rather than TrueType ones.
    cff: bool,
    /// Code point, glyph, and advance width in 1/1000 em; sorted by code point.
    glyphs: Vec<(u32, u16, f32)>,
    ascent: f32,
    descent: f32,
    cap_height: f32,
    bbox: [f32; 4],
}

impl SystemFont {
    /// `None` if the file is missing, unusable, or may not be embedded.
    fn load(file: &str, wanted: &str) -> Option<Self> {
        let path = if cfg!(windows) {
            PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("Fonts").join(file)
        } else {
            PathBuf::from(file)
        };
        Self::load_path(path, wanted)
    }

    fn load_path(path: PathBuf, wanted: &str) -> Option<Self> {
        let data = std::fs::read(&path).ok()?;
        let postscript_name = |f: &Face| {
            // Some Apple fonts only have names in the old Mac encoding, which `to_string`
            // leaves out. PostScript names are always ASCII, so the bytes can be used.
            let mac = |n: &ttf_parser::name::Name| {
                let ascii = n.platform_id == ttf_parser::PlatformId::Macintosh && n.name.is_ascii();
                ascii.then(|| String::from_utf8_lossy(n.name).into_owned())
            };
            let names = f.names().into_iter().filter(|n| n.name_id == name_id::POST_SCRIPT_NAME);
            names.clone().find_map(|n| n.to_string()).or_else(|| names.clone().find_map(|n| mac(&n)))
        };
        let count = ttf_parser::fonts_in_collection(&data).unwrap_or(1).min(64);
        let index = (0..count)
            .find(|i| Face::parse(&data, *i).is_ok_and(|f| postscript_name(&f).as_deref() == Some(wanted)))
            .unwrap_or(0);
        let face = Face::parse(&data, index).ok()?;
        let may_embed = matches!(face.permissions(), None | Some(Permissions::Installable | Permissions::Editable))
            && face.is_subsetting_allowed()
            && face.is_outline_embedding_allowed();
        // Subsetting would need the shape a variable font has at one of its settings.
        if !may_embed || face.is_variable() {
            return None;
        }
        let tables = face.tables();
        let cff = tables.cff.is_some();
        if !cff && tables.glyf.is_none() {
            return None;
        }
        let scale = 1000.0 / f32::from(face.units_per_em());
        let mut points = vec![];
        for table in tables.cmap?.subtables.into_iter().filter(|t| t.is_unicode()) {
            table.codepoints(|c| points.push(c));
        }
        points.sort_unstable();
        points.dedup();
        let glyphs = points
            .into_iter()
            .filter_map(|c| {
                let glyph = face.glyph_index(char::from_u32(c)?).filter(|g| g.0 != 0)?;
                Some((c, glyph.0, f32::from(face.glyph_hor_advance(glyph)?) * scale))
            })
            .collect();
        let b = face.global_bounding_box();
        let name: String = postscript_name(&face).unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
        Some(Self {
            index,
            name: if name.is_empty() { "Embedded".into() } else { name },
            cff,
            glyphs,
            ascent: f32::from(face.ascender()) * scale,
            descent: f32::from(face.descender()) * scale,
            cap_height: face.capital_height().map_or(700.0, |h| f32::from(h) * scale),
            bbox: [b.x_min, b.y_min, b.x_max, b.y_max].map(|v| f32::from(v) * scale),
            path,
        })
    }

    /// Glyph number and advance width in 1/1000 em.
    pub fn find(&self, c: char) -> Option<(u16, f32)> {
        let i = self.glyphs.binary_search_by_key(&(c as u32), |g| g.0).ok()?;
        Some((self.glyphs[i].1, self.glyphs[i].2))
    }
}

/// Compares font names without regard to case, spaces and punctuation.
fn plain_name(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn font_folders() -> Vec<PathBuf> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    if cfg!(windows) {
        let system = var("SystemRoot").unwrap_or("C:\\Windows".into()).join("Fonts");
        std::iter::once(system).chain(var("LOCALAPPDATA").map(|p| p.join("Microsoft\\Windows\\Fonts"))).collect()
    } else if cfg!(target_os = "macos") {
        let fixed = ["/System/Library/Fonts", "/System/Library/Fonts/Supplemental", "/Library/Fonts"].map(PathBuf::from);
        fixed.into_iter().chain(var("HOME").map(|p| p.join("Library/Fonts"))).collect()
    } else {
        ["/usr/share/fonts/truetype/dejavu", "/usr/share/fonts/truetype/liberation"].map(PathBuf::from).into()
    }
}

/// The names of every face in a font file, reading no more of it than needed:
/// PostScript name first, then other names it may be known by.
fn face_names(path: &std::path::Path) -> Option<Vec<(String, Vec<String>)>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut read = |at: u64, len: usize| -> Option<Vec<u8>> {
        let mut buf = vec![0; len];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut buf).ok()?;
        Some(buf)
    };
    let int = |b: &[u8]| b.iter().fold(0usize, |v, b| v << 8 | usize::from(*b));
    let head = read(0, 12)?;
    let starts: Vec<usize> = if head.starts_with(b"ttcf") {
        read(12, int(&head[8..12]).min(64) * 4)?.chunks(4).map(int).collect()
    } else {
        vec![0]
    };
    let mut out = vec![];
    for start in starts {
        let count = int(&read(start as u64 + 4, 2)?);
        let tables = read(start as u64 + 12, count * 16)?;
        let Some(t) = tables.chunks(16).find(|t| t.starts_with(b"name")) else { continue };
        let data = read(int(&t[8..12]) as u64, int(&t[12..16]).min(1 << 20))?;
        let Some(table) = ttf_parser::name::Table::parse(&data) else { continue };
        let all = |id: u16| table.names.into_iter().filter(move |n| n.name_id == id).filter_map(|n| n.to_string());
        let Some(postscript) = all(name_id::POST_SCRIPT_NAME).next() else { continue };
        let styles: Vec<String> = all(name_id::SUBFAMILY).collect();
        let mut names = vec![postscript.clone()];
        names.extend(all(name_id::FULL_NAME));
        for family in all(name_id::FAMILY) {
            names.extend(styles.iter().map(|s| format!("{family}{s}")));
            if styles.iter().any(|s| s == "Regular") {
                names.push(family);
            }
        }
        out.push((postscript, names));
    }
    Some(out)
}

/// The installed font a PDF calls `name`, if it may be embedded.
pub(crate) fn installed(name: &str) -> Option<&'static SystemFont> {
    /// Where each font is, by all of its names.
    static NAMES: LazyLock<HashMap<String, (PathBuf, String)>> = LazyLock::new(|| {
        let mut out = HashMap::new();
        for entry in font_folders().iter().filter_map(|f| std::fs::read_dir(f).ok()).flatten().flatten() {
            let path = entry.path();
            let kind = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
            if !matches!(kind.as_str(), "ttf" | "ttc" | "otf" | "otc") {
                continue;
            }
            for (postscript, names) in face_names(&path).unwrap_or_default() {
                for n in names {
                    out.entry(plain_name(&n)).or_insert_with(|| (path.clone(), postscript.clone()));
                }
            }
        }
        out
    });
    static LOADED: LazyLock<Mutex<HashMap<String, Option<&'static SystemFont>>>> = LazyLock::new(Mutex::default);
    let (path, postscript) = NAMES.get(&plain_name(name))?;
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    // Kept until the program ends, like the fonts in `system_font`.
    *loaded.entry(postscript.clone()).or_insert_with(|| {
        SystemFont::load_path(path.clone(), postscript).map(|f| &*Box::leak(Box::new(f)))
    })
}

/// The best installed font for a character. Fonts are read when first needed and only
/// their character lists are kept in memory.
fn system_font(c: char) -> Option<&'static SystemFont> {
    static FONTS: LazyLock<Vec<OnceLock<Option<SystemFont>>>> =
        LazyLock::new(|| FONT_FILES.iter().map(|_| OnceLock::new()).collect());
    FONT_FILES
        .iter()
        .zip(FONTS.iter())
        .filter_map(|((file, name), font)| font.get_or_init(|| SystemFont::load(file, name)).as_ref())
        .find(|f| f.find(c).is_some())
}

/// Scripts whose letters join, stack or run right to left. Placing them one after the
/// other, as is done here, would give wrong text, so they are refused.
fn needs_shaping(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x0590..=0x109F | 0x1100..=0x11FF | 0x1700..=0x18AF | 0x1900..=0x1CFF | 0x200B..=0x200F
        | 0x202A..=0x202E | 0x2060..=0x206F | 0xA800..=0xABFF | 0xD7B0..=0xD7FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF
        | 0x10800..=0x11FFF | 0x1E800..=0x1EFFF)
}

/// Picks between variants of the character before it; invisible itself.
fn is_variation_selector(c: char) -> bool {
    matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF)
}

/// Fails with a message naming the characters that cannot be shown.
pub(crate) fn check(text: &str) -> Result<()> {
    let mut bad: Vec<char> = vec![];
    for c in text.chars() {
        let shown = matches!(c, '\n' | '\r')
            || is_variation_selector(c)
            || win_ansi(c).is_some()
            || (!needs_shaping(c) && system_font(c).is_some());
        if !shown && !bad.contains(&c) {
            bad.push(c);
        }
    }
    if bad.is_empty() {
        return Ok(());
    }
    let shown: Vec<String> = bad.iter().take(5).map(|c| format!("“{}”", c.escape_debug())).collect();
    let more = if bad.len() > 5 { " and others" } else { "" };
    bail!("This text cannot be used because of {}{more}: no suitable installed font has these characters.", shown.join(", "))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Glyph {
    pub ch: char,
    /// Advance in 1/1000 em.
    pub width: f32,
    /// 0 is the simple font, others count from 1.
    pub font: usize,
    pub code: u16,
}

pub(crate) fn width(text: &[Glyph], size: f32) -> f32 {
    text.iter().map(|g| g.width).sum::<f32>() * size / 1000.0
}

/// East Asian characters and punctuation, which lines may be broken between.
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0xA4CF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Whether a line may end between two characters that are not spaces.
fn can_break(before: char, after: char) -> bool {
    const NOT_FIRST: &str = "、。，．・：；？！）］｝〉》」』】〕〗〙〛〟”’»›…‥—–～〜ー々〻ゝゞヽヾ％‰℃°\
        ぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶ｡､･｣ｰ,.;:!?)]}%";
    const NOT_LAST: &str = "（［｛〈《「『【〔〖〘〚〝“‘«‹｢￥＄$£([{";
    (is_cjk(before) || is_cjk(after)) && !NOT_FIRST.contains(after) && !NOT_LAST.contains(before)
}

/// Splits at line breaks and wraps; words wider than the line are broken.
pub(crate) fn wrap(text: &[Glyph], size: f32, max: f32) -> Vec<&[Glyph]> {
    let mut lines = vec![];
    for paragraph in text.split(|g| g.ch == '\n') {
        // `cut` is where the line can end and where the next one then starts.
        let (mut start, mut cut, mut used, mut i) = (0, None, 0.0, 0);
        while i < paragraph.len() {
            let g = &paragraph[i];
            used += width(&[*g], size);
            if matches!(g.ch, ' ' | '\u{3000}') {
                // Trailing spaces may hang over the edge.
                if i > start {
                    cut = Some((i, i + 1));
                }
            } else {
                if i > start && paragraph[i - 1].ch != ' ' && can_break(paragraph[i - 1].ch, g.ch) {
                    cut = Some((i, i));
                }
                if used > max && i > start {
                    let (end, next) = cut.take().unwrap_or((i, i));
                    lines.push(&paragraph[start..end]);
                    start = next;
                    used = width(&paragraph[start..i], size);
                    continue;
                }
            }
            i += 1;
        }
        lines.push(&paragraph[start..]);
    }
    lines
}

struct Used {
    font: &'static SystemFont,
    remapper: GlyphRemapper,
    /// Character and width of each glyph of the subset, from glyph 1.
    chars: Vec<(char, f32)>,
}

/// The fonts of one appearance stream: a simple one, plus parts of installed fonts for
/// the characters it lacks.
pub(crate) struct Typeset {
    pub base: Font,
    /// Installed fonts to try before the simple one.
    prefer: Vec<&'static SystemFont>,
    used: Vec<Used>,
}

impl Typeset {
    pub fn new(base: Font) -> Self {
        Self { base, prefer: vec![], used: vec![] }
    }

    /// Tries these before the simple font for the characters that follow.
    pub fn prefer(&mut self, fonts: Vec<&'static SystemFont>) {
        self.prefer = fonts;
    }

    pub fn glyph(&mut self, ch: char) -> Option<Glyph> {
        let preferred = self.prefer.iter().copied().find(|f| f.find(ch).is_some() && !needs_shaping(ch));
        if preferred.is_none() && let Some(code) = win_ansi(ch) {
            let ch = if ch == '\t' { ' ' } else { ch };
            return Some(Glyph { ch, width: self.base.widths[code as usize], font: 0, code: code.into() });
        }
        let font = preferred.or_else(|| system_font(ch).filter(|_| !needs_shaping(ch)))?;
        let (glyph, width) = font.find(ch)?;
        let i = self.used.iter().position(|u| std::ptr::eq(u.font, font)).unwrap_or_else(|| {
            self.used.push(Used { font, remapper: GlyphRemapper::new(), chars: vec![] });
            self.used.len() - 1
        });
        let used = &mut self.used[i];
        let code = used.remapper.remap(glyph);
        if usize::from(code) > used.chars.len() {
            used.chars.push((ch, width));
        }
        Some(Glyph { ch, width, font: i + 1, code })
    }

    /// Leaves out what no font can show; use `check` first to refuse it instead.
    pub fn shape(&mut self, text: &str) -> Vec<Glyph> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        text.chars().filter_map(|c| self.glyph(c)).collect()
    }

    /// Draws one line; must be inside `BT`/`ET` with the base font set to `size`.
    pub fn draw(&self, c: &mut Canvas, x: f32, y: f32, size: f32, line: &[Glyph]) {
        c.op(&[1.0, 0.0, 0.0, 1.0, x, y], "Tm");
        let mut font = 0;
        for run in line.chunk_by(|a, b| a.font == b.font) {
            if run[0].font != font {
                font = run[0].font;
                self.select(c, font, size);
            }
            if font == 0 {
                c.show(&run.iter().map(|g| g.code as u8).collect::<Vec<_>>());
            } else {
                let codes: String = run.iter().map(|g| format!("{:04X}", g.code)).collect();
                c.raw(&format!("<{codes}> Tj"));
            }
        }
        if font != 0 {
            self.select(c, 0, size);
        }
    }

    fn select(&self, c: &mut Canvas, font: usize, size: f32) {
        if font == 0 {
            c.font(&self.base, size);
        } else {
            c.raw(&format!("/PEU{font} {size} Tf"));
        }
    }

    /// Embeds the installed fonts' characters that were shaped, in order from font 1.
    pub fn embed_fonts(&self, doc: &mut Document) -> Result<Vec<ObjId>> {
        self.used.iter().map(|u| u.embed(doc)).collect()
    }

    /// Embeds the installed fonts' characters that were shaped. Call once, when drawing is done.
    pub fn embed(self, doc: &mut Document, c: &mut Canvas) -> Result<()> {
        for (i, used) in self.used.iter().enumerate() {
            let font = used.embed(doc)?;
            c.resource("Font", &format!("PEU{}", i + 1), Object::Reference(font));
        }
        Ok(())
    }
}

impl Used {
    /// Adds a composite font whose character codes are the glyph numbers of the subset.
    fn embed(&self, doc: &mut Document) -> Result<ObjId> {
        let f = self.font;
        let data = std::fs::read(&f.path).with_context(|| format!("could not read the font {}", f.path.display()))?;
        let subset = subsetter::subset(&data, f.index, &self.remapper)
            .map_err(|e| anyhow!("the font {} could not be embedded: {e}", f.name))?;
        // Six letters that tell this subset from others of the same font.
        let mut hash = self.chars.iter().fold(5381u64, |h, c| h.wrapping_mul(33) ^ u64::from(c.0 as u32));
        let tag: String = std::iter::repeat_with(|| {
            let letter = (b'A' + (hash % 26) as u8) as char;
            hash /= 26;
            letter
        })
        .take(6)
        .collect();
        let name = format!("{tag}+{}", f.name);

        let mut file = Dictionary::new();
        let program = if f.cff {
            file.set("Subtype", "CIDFontType0C");
            let table = RawFace::parse(&subset, 0).ok().and_then(|r| r.table(Tag::from_bytes(b"CFF ")).map(<[u8]>::to_vec));
            table.with_context(|| format!("the font {} could not be embedded", f.name))?
        } else {
            file.set("Length1", subset.len() as i64);
            subset
        };
        let mut file = Stream::new(file, program);
        file.compress()?;
        let file = add_object(doc, file)?;

        let mut descriptor = Dictionary::new();
        descriptor.set("Type", "FontDescriptor");
        descriptor.set("FontName", name.as_str());
        descriptor.set("Flags", 4); // characters beyond the standard Latin set
        descriptor.set("FontBBox", reals(&f.bbox));
        descriptor.set("ItalicAngle", 0);
        descriptor.set("Ascent", f.ascent);
        descriptor.set("Descent", f.descent);
        descriptor.set("CapHeight", f.cap_height);
        descriptor.set("StemV", 80);
        descriptor.set(if f.cff { "FontFile3" } else { "FontFile2" }, file);
        let descriptor = add_object(doc, descriptor)?;

        let mut info = Dictionary::new();
        info.set("Registry", Object::string_literal("Adobe"));
        info.set("Ordering", Object::string_literal("Identity"));
        info.set("Supplement", 0);
        let mut cid = Dictionary::new();
        cid.set("Type", "Font");
        cid.set("Subtype", if f.cff { "CIDFontType0" } else { "CIDFontType2" });
        cid.set("BaseFont", name.as_str());
        cid.set("CIDSystemInfo", info);
        cid.set("FontDescriptor", descriptor);
        cid.set("DW", 1000);
        let widths = reals(&self.chars.iter().map(|c| c.1).collect::<Vec<_>>());
        cid.set("W", vec![Object::from(1), widths]);
        if !f.cff {
            cid.set("CIDToGIDMap", "Identity");
        }
        let cid = add_object(doc, cid)?;

        let mut map = Stream::new(Dictionary::new(), self.to_unicode().into_bytes());
        map.compress()?;
        let map = add_object(doc, map)?;
        let mut font = Dictionary::new();
        font.set("Type", "Font");
        font.set("Subtype", "Type0");
        font.set("BaseFont", if f.cff { format!("{name}-Identity-H") } else { name }.as_str());
        font.set("Encoding", "Identity-H");
        font.set("DescendantFonts", vec![Object::Reference(cid)]);
        font.set("ToUnicode", map);
        add_object(doc, font)
    }

    /// Lets other programs search and copy the text.
    fn to_unicode(&self) -> String {
        let mut out = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let entries: Vec<String> = self
            .chars
            .iter()
            .enumerate()
            .map(|(i, (c, _))| {
                let utf16: String = c.encode_utf16(&mut [0; 2]).iter().map(|u| format!("{u:04X}")).collect();
                format!("<{:04X}> <{utf16}>\n", i + 1)
            })
            .collect();
        for part in entries.chunks(100) {
            out += &format!("{} beginbfchar\n{}endbfchar\n", part.len(), part.concat());
        }
        out + "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_fonts_load_with_the_wanted_face() {
        let mut found = 0;
        for (file, name) in FONT_FILES {
            match SystemFont::load(file, name) {
                None => println!("{file}: not installed or may not be embedded"),
                Some(f) => {
                    found += 1;
                    println!("{file}: {} ({} characters, CFF {})", f.name, f.glyphs.len(), f.cff);
                    let wanted: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
                    assert!(name.is_empty() || f.name == wanted, "{file}: {} is not {wanted}", f.name);
                }
            }
        }
        if found == 0 {
            println!("SKIPPED: none of the fonts is installed");
        }
    }

    #[test]
    fn installed_fonts_are_found_by_the_names_pdfs_use() {
        if cfg!(not(any(windows, target_os = "macos"))) {
            return;
        }
        for (name, wanted) in [
            ("ArialMT", "ArialMT"),
            ("Arial,Bold", "ArialBoldMT"),
            ("TimesNewRoman", "TimesNewRomanPSMT"),
            ("TimesNewRomanPS-BoldItalicMT", "TimesNewRomanPSBoldItalicMT"),
        ] {
            assert_eq!(installed(name).map(|f| f.name.as_str()), Some(wanted), "{name}");
        }
        assert!(installed("No Such Font").is_none());
    }

    #[test]
    fn chinese_lines_break_by_its_rules() {
        // Every character is one em wide, whatever fonts are installed.
        let text = |s: &str| -> Vec<Glyph> { s.chars().map(|ch| Glyph { ch, width: 1000.0, font: 0, code: 0 }).collect() };
        let lines = |s: &str, max: f32| -> Vec<String> {
            wrap(&text(s), 10.0, max).iter().map(|l| l.iter().map(|g| g.ch).collect()).collect()
        };
        assert_eq!(lines("今天天气很好", 40.0), ["今天天气", "很好"]);
        assert_eq!(lines("今天天气，很好", 40.0), ["今天天", "气，很好"], "no comma at the start of a line");
        assert_eq!(lines("一二三四。」五", 40.0), ["一二三", "四。」五"], "closing marks stay together");
        assert_eq!(lines("一二三（四）五", 40.0), ["一二三", "（四）五"], "no opening bracket at the end of a line");
        assert_eq!(lines("用PDF文件", 40.0), ["用PDF", "文件"]);
        assert_eq!(lines("一二PDF文件", 40.0), ["一二", "PDF文", "件"], "words stay whole");
        assert_eq!(lines("한국어 문서", 40.0), ["한국어", "문서"]);
        assert_eq!(lines("第一\n\n第二", 40.0), ["第一", "", "第二"]);
    }

    #[test]
    fn text_that_needs_shaping_is_refused() {
        for s in ["नमस्ते", "سلام", "שלום"] {
            let e = check(s).unwrap_err().to_string();
            assert!(e.contains(s.chars().next().unwrap()), "{e}");
        }
        assert!(check("plain “quotes” — €5\r\nnext").is_ok());
        // Not a character at all, so no font has it.
        assert!(check("a\u{10FFFF}b").is_err());
    }
}
