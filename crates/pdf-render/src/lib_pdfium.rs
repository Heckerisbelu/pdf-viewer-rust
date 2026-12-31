//! Safe wrappers around the raw PDFium calls this crate needs.
//!
//! PDFium is not thread-safe, so every call goes through `Pdfium`, which can only
//! be reached by holding the global lock.

use crate::{Area, OutlineItem, PageText, TextChar};
use anyhow::{Context, Result, anyhow, bail};
use pdf_core::{PageGeom, Rect};
use pdfium_render::prelude as raw;
use pdfium_render::prelude::{Pdfium as Loader, PdfiumLibraryBindings};
use std::collections::HashSet;
use std::ffi::{c_int, c_ulong, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

const FPDF_ANNOT: c_int = 0x01;
const FPDF_REVERSE_BYTE_ORDER: c_int = 0x10;
const FPDF_PRINTING: c_int = 0x800;
const FPDFBITMAP_BGRX: c_int = 3;
const FPDF_NO_INCREMENTAL: u32 = 1 << 1;
const FPDF_REMOVE_SECURITY: u32 = 1 << 2;
const FPDF_ERR_PASSWORD: c_ulong = 4;
const FPDF_ERR_SECURITY: c_ulong = 5;
const RENDER_TO_BE_CONTINUED: c_int = 1;
const RENDER_DONE: c_int = 2;
const PDFACTION_GOTO: c_ulong = 1;
/// "Modify contents" bit of the PDF permission flags.
const PERMISSION_MODIFY: c_ulong = 1 << 3;
/// "Print" bit of the same flags.
const PERMISSION_PRINT: c_ulong = 1 << 2;

/// GPUs commonly limit textures to this many pixels a side.
const MAX_BITMAP_SIDE: f32 = 8192.0;
const MAX_BITMAP_PIXELS: f32 = 24_000_000.0;

const MAX_OUTLINE_DEPTH: usize = 32;
const MAX_OUTLINE_ITEMS: usize = 20_000;

pub struct Pdfium {
    api: Box<dyn PdfiumLibraryBindings>,
}

static LIBRARY: OnceLock<Mutex<Pdfium>> = OnceLock::new();

pub fn init(dirs: &[PathBuf]) -> Result<()> {
    static INIT: Mutex<()> = Mutex::new(());
    let _guard = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if LIBRARY.get().is_some() {
        return Ok(());
    }
    let name = Loader::pdfium_platform_library_name();
    let mut tried = String::new();
    for dir in dirs {
        // An absolute path stops the system loader from searching anywhere else.
        let path = std::path::absolute(dir.join(&name)).unwrap_or_else(|_| dir.join(&name));
        if !path.is_file() {
            tried += &format!("\n  {} (not there)", path.display());
            continue;
        }
        match Loader::bind_to_library(&path) {
            Ok(api) => {
                unsafe { api.FPDF_InitLibrary() };
                let _ = LIBRARY.set(Mutex::new(Pdfium { api }));
                return Ok(());
            }
            Err(e) => tried += &format!("\n  {} (could not be loaded: {e})", path.display()),
        }
    }
    bail!("The PDFium library ({}) was not found. Looked for:{tried}", name.to_string_lossy())
}

/// Waits for exclusive use of PDFium.
pub fn lock() -> Result<MutexGuard<'static, Pdfium>> {
    let library = LIBRARY.get().context("The PDFium library has not been loaded")?;
    Ok(library.lock().unwrap_or_else(|e| e.into_inner()))
}

#[derive(Debug)]
pub enum LoadError {
    Password,
    Other(String),
}

/// An open document. Close it with `Pdfium::close`; dropping it only leaks memory.
pub struct Document {
    handle: raw::FPDF_DOCUMENT,
    form: raw::FPDF_FORMHANDLE,
    // PDFium keeps pointers to both of these until the document is closed.
    _form_info: Option<Box<raw::FPDF_FORMFILLINFO>>,
    _bytes: Arc<Vec<u8>>,
}

/// What to draw of a page, and how.
struct Drawing {
    /// Size of the whole page in pixels, after turning it.
    full: (usize, usize),
    area: Area,
    /// Quarter turns clockwise.
    turns: c_int,
    flags: c_int,
}

pub struct Bitmap {
    /// The part of the page that was drawn.
    pub area: Area,
    pub rgba: Vec<u8>,
}

impl Pdfium {
    pub fn open(&self, bytes: Arc<Vec<u8>>, password: Option<&str>, with_forms: bool) -> Result<Document, LoadError> {
        if password.is_some_and(|p| p.contains('\0')) {
            return Err(LoadError::Password);
        }
        // SAFETY: `bytes` lives in the returned `Document`, which outlives the handle.
        let handle = unsafe { self.api.FPDF_LoadMemDocument64(&bytes, password) };
        if handle.is_null() {
            return Err(match unsafe { self.api.FPDF_GetLastError() } {
                FPDF_ERR_PASSWORD => LoadError::Password,
                FPDF_ERR_SECURITY => LoadError::Other("it uses an unsupported kind of encryption".into()),
                _ => LoadError::Other("it is damaged or is not a PDF".into()),
            });
        }
        let mut doc = Document { handle, form: std::ptr::null_mut(), _form_info: None, _bytes: bytes };
        if with_forms {
            // SAFETY: the struct is plain data; null callbacks and pointers mean "not provided".
            let mut info: Box<raw::FPDF_FORMFILLINFO> = Box::new(unsafe { std::mem::zeroed() });
            info.version = 2;
            doc.form = unsafe { self.api.FPDFDOC_InitFormFillEnvironment(handle, &mut *info) };
            doc._form_info = Some(info);
        }
        Ok(doc)
    }

    pub fn close(&self, doc: Document) {
        unsafe {
            if !doc.form.is_null() {
                self.api.FPDFDOC_ExitFormFillEnvironment(doc.form);
            }
            self.api.FPDF_CloseDocument(doc.handle);
        }
    }

    pub fn page_count(&self, doc: &Document) -> usize {
        unsafe { self.api.FPDF_GetPageCount(doc.handle) }.max(0) as usize
    }

    pub fn is_encrypted(&self, doc: &Document) -> bool {
        unsafe { self.api.FPDF_GetSecurityHandlerRevision(doc.handle) >= 0 }
    }

    /// Whether the password used gives permission to change the document.
    pub fn may_modify(&self, doc: &Document) -> bool {
        unsafe { self.api.FPDF_GetDocPermissions(doc.handle) & PERMISSION_MODIFY != 0 }
    }

    /// Whether the password used gives permission to print the document.
    pub fn may_print(&self, doc: &Document) -> bool {
        unsafe { self.api.FPDF_GetDocPermissions(doc.handle) & PERMISSION_PRINT != 0 }
    }

    pub fn save_without_security(&self, doc: &Document) -> Result<Vec<u8>> {
        #[repr(C)]
        struct Writer {
            base: raw::FPDF_FILEWRITE,
            out: Vec<u8>,
        }
        unsafe extern "C" fn write(this: *mut raw::FPDF_FILEWRITE, data: *const c_void, size: c_ulong) -> c_int {
            if size > 0 {
                // SAFETY: PDFium passes back the pointer given below, which is a `Writer`.
                unsafe {
                    let data = std::slice::from_raw_parts(data.cast::<u8>(), size as usize);
                    (*this.cast::<Writer>()).out.extend_from_slice(data);
                }
            }
            1
        }
        let mut writer = Writer { base: raw::FPDF_FILEWRITE { version: 1, WriteBlock: Some(write) }, out: vec![] };
        let target = (&raw mut writer).cast::<raw::FPDF_FILEWRITE>();
        let flags = FPDF_NO_INCREMENTAL | FPDF_REMOVE_SECURITY;
        let ok = unsafe { self.api.FPDF_SaveAsCopy(doc.handle, target, flags as raw::FPDF_DWORD) };
        if ok == 0 || writer.out.is_empty() {
            bail!("the file could not be rewritten");
        }
        Ok(writer.out)
    }

    fn with_page<T>(&self, doc: &Document, page: usize, f: impl FnOnce(raw::FPDF_PAGE) -> Result<T>) -> Result<T> {
        if page >= self.page_count(doc) {
            bail!("there is no such page");
        }
        let handle = unsafe { self.api.FPDF_LoadPage(doc.handle, page as c_int) };
        if handle.is_null() {
            bail!("the page is damaged");
        }
        let result = f(handle);
        unsafe { self.api.FPDF_ClosePage(handle) };
        result
    }

    fn page_geom(&self, page: raw::FPDF_PAGE) -> Result<PageGeom> {
        let mut r = raw::FS_RECTF { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 };
        let ok = unsafe { self.api.FPDF_GetPageBoundingBox(page, &mut r) };
        let rotate = unsafe { self.api.FPDFPage_GetRotation(page) }.rem_euclid(4) as u16 * 90;
        let geom = PageGeom { left: r.left, bottom: r.bottom, right: r.right, top: r.top, rotate };
        let (w, h) = geom.view_size();
        if ok == 0 || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
            bail!("the page has no valid size");
        }
        Ok(geom)
    }

    /// Renders a page, or part of it, with annotations and form fields on white. Returns
    /// `None` if `abort` became true while drawing.
    pub fn render(
        &self,
        doc: &Document,
        page: usize,
        scale: f32,
        part: Option<Area>,
        abort: &AtomicBool,
    ) -> Result<Option<Bitmap>> {
        self.with_page(doc, page, |handle| {
            let (w, h) = self.page_geom(handle)?.view_size();
            let (full, area) = match part {
                None => {
                    let (width, height) = bitmap_size(w, h, scale);
                    ((width, height), Area { x: 0, y: 0, width, height })
                }
                Some(part) => {
                    let full = ((w * scale).round() as usize, (h * scale).round() as usize);
                    (full, clip_area(part, full).context("there is nothing to draw at this zoom level")?)
                }
            };
            let flags = FPDF_ANNOT | FPDF_REVERSE_BYTE_ORDER;
            let rgba = self.draw(doc, handle, &Drawing { full, area, turns: 0, flags }, abort)?;
            Ok(rgba.map(|rgba| Bitmap { area, rgba }))
        })
    }

    /// Size of a page in points, as it is displayed.
    pub fn page_size(&self, doc: &Document, page: usize) -> Result<(f32, f32)> {
        self.with_page(doc, page, |handle| Ok(self.page_geom(handle)?.view_size()))
    }

    /// Part of a page for paper, in BGRX order: only what the document wants printed.
    /// `full` is the size of the whole page after an optional quarter turn.
    pub fn render_print(
        &self,
        doc: &Document,
        page: usize,
        full: (usize, usize),
        turned: bool,
        area: Area,
    ) -> Result<Vec<u8>> {
        self.with_page(doc, page, |handle| {
            let area = clip_area(area, full).context("there is nothing to print")?;
            let what = Drawing { full, area, turns: turned.into(), flags: FPDF_ANNOT | FPDF_PRINTING };
            self.draw(doc, handle, &what, &AtomicBool::new(false))?.context("the page could not be drawn")
        })
    }

    /// Four bytes per pixel, on white. `None` if `abort` became true while drawing.
    fn draw(
        &self,
        doc: &Document,
        handle: raw::FPDF_PAGE,
        what: &Drawing,
        abort: &AtomicBool,
    ) -> Result<Option<Vec<u8>>> {
        unsafe extern "C" fn need_to_pause(this: *mut raw::IFSDK_PAUSE) -> c_int {
            // SAFETY: `user` points at the `abort` flag, alive for the whole render.
            unsafe { (*(*this).user.cast::<AtomicBool>()).load(Ordering::Relaxed) as c_int }
        }
        let &Drawing { full, area, turns, flags } = what;
        let Area { width, height, .. } = area;
        // PDFium draws the whole page at `full` size, moved so that the wanted part
        // falls on the bitmap.
        let (full_w, full_h) = (full.0 as c_int, full.1 as c_int);
        let (left, top) = (-(area.x as c_int), -(area.y as c_int));
        let mut pixels = vec![0xFFu8; width * height * 4];
        let (wi, hi) = (width as c_int, height as c_int);
        // SAFETY: the buffer is exactly `height` rows of `width * 4` bytes and
        // is not touched until the bitmap is destroyed.
        let bitmap = unsafe {
            self.api.FPDFBitmap_CreateEx(wi, hi, FPDFBITMAP_BGRX, pixels.as_mut_ptr().cast(), wi * 4)
        };
        if bitmap.is_null() {
            bail!("not enough memory to draw the page");
        }
        let mut pause = raw::IFSDK_PAUSE {
            version: 1,
            NeedToPauseNow: Some(need_to_pause),
            user: std::ptr::from_ref(abort).cast_mut().cast(),
        };
        let status = unsafe {
            if !doc.form.is_null() {
                self.api.FORM_OnAfterLoadPage(handle, doc.form);
            }
            let mut status =
                self.api.FPDF_RenderPageBitmap_Start(bitmap, handle, left, top, full_w, full_h, turns, flags, &mut pause);
            while status == RENDER_TO_BE_CONTINUED && !abort.load(Ordering::Relaxed) {
                status = self.api.FPDF_RenderPage_Continue(handle, &mut pause);
            }
            self.api.FPDF_RenderPage_Close(handle);
            if !doc.form.is_null() {
                if status == RENDER_DONE {
                    self.api.FPDF_FFLDraw(doc.form, bitmap, handle, left, top, full_w, full_h, turns, flags);
                }
                self.api.FORM_OnBeforeClosePage(handle, doc.form);
            }
            self.api.FPDFBitmap_Destroy(bitmap);
            status
        };
        match status {
            RENDER_DONE => {
                // The fourth byte is unused by PDFium's RGBx format.
                pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 0xFF);
                Ok(Some(pixels))
            }
            RENDER_TO_BE_CONTINUED => Ok(None),
            _ => Err(anyhow!("the page could not be drawn")),
        }
    }

    pub fn page_text(&self, doc: &Document, page: usize) -> Result<PageText> {
        self.with_page(doc, page, |handle| {
            let geom = self.page_geom(handle)?;
            let text = unsafe { self.api.FPDFText_LoadPage(handle) };
            if text.is_null() {
                bail!("the text could not be read");
            }
            let chars = self.read_chars(text, &geom);
            unsafe { self.api.FPDFText_ClosePage(text) };
            Ok(PageText { chars })
        })
    }

    fn read_chars(&self, text: raw::FPDF_TEXTPAGE, geom: &PageGeom) -> Vec<TextChar> {
        let count = unsafe { self.api.FPDFText_CountChars(text) }.max(0);
        let mut chars: Vec<TextChar> = Vec::with_capacity(count as usize);
        let mut high_surrogate = None;
        for i in 0..count {
            let mut code = unsafe { self.api.FPDFText_GetUnicode(text, i) };
            // Characters outside the basic plane arrive as two entries.
            match code {
                0xD800..=0xDBFF => {
                    high_surrogate = Some(code);
                    continue;
                }
                0xDC00..=0xDFFF => match high_surrogate.take() {
                    Some(high) => code = 0x10000 + ((high - 0xD800) << 10) + (code - 0xDC00),
                    None => continue,
                },
                _ => high_surrogate = None,
            }
            let ch = match char::from_u32(code) {
                None | Some('\0' | '\r' | '\u{FFFE}' | '\u{FFFF}') => continue,
                // PDFium marks a hyphen that splits a word at a line end with this code.
                Some('\u{2}') => '-',
                Some(c) => c,
            };
            if ch == '\n' {
                chars.push(TextChar { ch, rect: Rect::default() });
                continue;
            }
            let mut r = raw::FS_RECTF { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 };
            let ok = unsafe { self.api.FPDFText_GetLooseCharBox(text, i, &mut r) };
            let rect = if ok != 0 && [r.left, r.bottom, r.right, r.top].iter().all(|v| v.is_finite()) {
                geom.rect_to_view(r.left, r.bottom, r.right, r.top)
            } else {
                Rect::default()
            };
            let visible = rect.width() > 0.0 && rect.height() > 0.0;
            chars.push(TextChar { ch, rect: if visible { rect } else { Rect::default() } });
        }
        chars
    }

    pub fn outline(&self, doc: &Document) -> Vec<OutlineItem> {
        let mut seen = HashSet::new();
        self.outline_level(doc, std::ptr::null_mut(), 0, &mut seen)
    }

    fn outline_level(
        &self,
        doc: &Document,
        parent: raw::FPDF_BOOKMARK,
        depth: usize,
        seen: &mut HashSet<usize>,
    ) -> Vec<OutlineItem> {
        let mut items = vec![];
        if depth >= MAX_OUTLINE_DEPTH {
            return items;
        }
        let mut mark = unsafe { self.api.FPDFBookmark_GetFirstChild(doc.handle, parent) };
        while !mark.is_null() && seen.len() < MAX_OUTLINE_ITEMS && seen.insert(mark as usize) {
            items.push(OutlineItem {
                title: self.bookmark_title(mark),
                page: self.bookmark_page(doc, mark),
                children: self.outline_level(doc, mark, depth + 1, seen),
            });
            mark = unsafe { self.api.FPDFBookmark_GetNextSibling(doc.handle, mark) };
        }
        items
    }

    fn bookmark_title(&self, mark: raw::FPDF_BOOKMARK) -> String {
        let bytes = unsafe { self.api.FPDFBookmark_GetTitle(mark, std::ptr::null_mut(), 0) } as usize;
        let mut utf16 = vec![0u16; bytes.div_ceil(2)];
        if utf16.is_empty() {
            return String::new();
        }
        let size = (utf16.len() * 2) as c_ulong;
        unsafe { self.api.FPDFBookmark_GetTitle(mark, utf16.as_mut_ptr().cast(), size) };
        let title = String::from_utf16_lossy(&utf16);
        title.trim_end_matches('\0').split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn bookmark_page(&self, doc: &Document, mark: raw::FPDF_BOOKMARK) -> Option<usize> {
        unsafe {
            let mut dest = self.api.FPDFBookmark_GetDest(doc.handle, mark);
            if dest.is_null() {
                let action = self.api.FPDFBookmark_GetAction(mark);
                if !action.is_null() && self.api.FPDFAction_GetType(action) == PDFACTION_GOTO {
                    dest = self.api.FPDFAction_GetDest(doc.handle, action);
                }
            }
            if dest.is_null() {
                return None;
            }
            let page = self.api.FPDFDest_GetDestPageIndex(doc.handle, dest);
            usize::try_from(page).ok().filter(|p| *p < self.page_count(doc))
        }
    }
}

/// The part of `area` inside a page of `full` pixels; `None` if there is none or it is
/// unreasonably large.
fn clip_area(area: Area, full: (usize, usize)) -> Option<Area> {
    const MAX_FULL_SIDE: usize = 1 << 28;
    let width = full.0.checked_sub(area.x)?.min(area.width).min(MAX_BITMAP_SIDE as usize);
    let height = full.1.checked_sub(area.y)?.min(area.height).min(MAX_BITMAP_SIDE as usize);
    let fits = width > 0 && height > 0 && (width * height) as f32 <= 2.0 * MAX_BITMAP_PIXELS;
    (fits && full.0.max(full.1) <= MAX_FULL_SIDE).then_some(Area { width, height, ..area })
}

/// Pixel size of a page, reduced if needed so that extreme zoom cannot use up memory.
fn bitmap_size(w: f32, h: f32, scale: f32) -> (usize, usize) {
    let mut scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    scale = scale.min(MAX_BITMAP_SIDE / w.max(h)).min((MAX_BITMAP_PIXELS / w / h).sqrt());
    let side = |v: f32| (v * scale).round().clamp(1.0, MAX_BITMAP_SIDE) as usize;
    (side(w), side(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_size_is_exact_normally_and_capped_at_extreme_zoom() {
        assert_eq!(bitmap_size(200.0, 300.0, 1.5), (300, 450));
        for (w, h) in [(612.0, 792.0), (10.0, 14400.0), (14400.0, 14400.0)] {
            let (pw, ph) = bitmap_size(w, h, 1000.0);
            assert!(pw <= 8192 && ph <= 8192 && pw * ph <= 24_100_000, "{pw}x{ph}");
        }
        let (w, h) = bitmap_size(612.0, 792.0, 1000.0);
        assert!((w as f32 / h as f32 - 612.0 / 792.0).abs() < 0.001);
        assert_eq!(bitmap_size(100.0, 100.0, f32::NAN), (100, 100));
    }
}
