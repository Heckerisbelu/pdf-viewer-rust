use crate::Document;
use anyhow::{Context, Result, bail};
use pdf_render::{Area, PrintSource};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_PRINT_CANCELLED, GetLastError, GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::UI::Controls::Dialogs::*;

/// Finer than this only makes print jobs larger.
const MAX_DPI: f32 = 300.0;
/// Longest side of a page in pixels; reduces the resolution of posters.
const MAX_SIDE: f32 = 8000.0;
/// A page is drawn and sent in strips of about this many pixels.
const STRIP_PIXELS: usize = 4_000_000;

/// What was chosen in the print window.
pub struct Ticket {
    printer: Vec<u16>,
    /// The printer's settings, a `DEVMODEW` with its private data. `u32` for its alignment.
    settings: Vec<u32>,
    /// 0-based, in the order to print.
    pages: Vec<usize>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().filter(|c| *c != 0).chain([0]).collect()
}

/// Copies movable memory filled by the print window, then frees it.
fn take_global(memory: HGLOBAL) -> Vec<u32> {
    if memory.is_null() {
        return vec![];
    }
    // SAFETY: the window hands over valid memory of this size, not used by anyone else.
    unsafe {
        let size = GlobalSize(memory);
        let mut copy = vec![0u32; size.div_ceil(4)];
        let from = GlobalLock(memory);
        if from.is_null() {
            copy.clear();
        } else {
            std::ptr::copy_nonoverlapping(from.cast::<u8>(), copy.as_mut_ptr().cast::<u8>(), size);
            GlobalUnlock(memory);
        }
        GlobalFree(memory);
        copy
    }
}

/// The printer's name out of a `DEVNAMES` block.
fn device_name(names: &[u32]) -> Option<Vec<u16>> {
    let units: Vec<u16> = names.iter().flat_map(|v| [*v as u16, (*v >> 16) as u16]).collect();
    let start = usize::from(*units.get(1)?); // wDeviceOffset, in characters
    let name: Vec<u16> = units.get(start..)?.iter().copied().take_while(|c| *c != 0).chain([0]).collect();
    (name.len() > 1).then_some(name)
}

/// Turns 1-based ranges as typed by the user into page indices.
fn pages_in(ranges: &[(u32, u32)], count: usize) -> Vec<usize> {
    let mut pages = vec![];
    for &(from, to) in ranges {
        let (from, to) = (from.max(1) as usize, (to as usize).min(count));
        pages.extend((from..=to).map(|p| p - 1));
    }
    pages
}

/// Shows the print window over `owner`. `None` if the user cancelled.
pub fn choose(owner: isize, doc: &Document, current_page: usize) -> Result<Option<Ticket>> {
    let mut ranges = [PRINTPAGERANGE { nFromPage: 0, nToPage: 0 }; 32];
    let last = doc.page_count.max(1) as u32;
    ranges[0] = PRINTPAGERANGE { nFromPage: 1, nToPage: last };
    let mut dialog = PRINTDLGEXW {
        lStructSize: size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner as HWND,
        // Copies are left to the printer's driver.
        Flags: PD_ALLPAGES | PD_NOSELECTION | PD_USEDEVMODECOPIESANDCOLLATE,
        nPageRanges: 1,
        nMaxPageRanges: ranges.len() as u32,
        lpPageRanges: ranges.as_mut_ptr(),
        nMinPage: 1,
        nMaxPage: last,
        nCopies: 1,
        nStartPage: START_PAGE_GENERAL,
        ..Default::default()
    };
    // SAFETY: the structure is filled in as documented and `ranges` outlives the call.
    let status = unsafe { PrintDlgExW(&mut dialog) };
    let settings = take_global(dialog.hDevMode);
    let names = take_global(dialog.hDevNames);
    if status < 0 {
        bail!("the print window could not be opened (error {status:#x})");
    }
    if dialog.dwResultAction != PD_RESULT_PRINT {
        return Ok(None);
    }
    let pages = if dialog.Flags & PD_CURRENTPAGE != 0 {
        vec![current_page]
    } else if dialog.Flags & PD_PAGENUMS != 0 {
        let n = (dialog.nPageRanges as usize).min(ranges.len());
        pages_in(&ranges[..n].iter().map(|r| (r.nFromPage, r.nToPage)).collect::<Vec<_>>(), doc.page_count)
    } else {
        (0..doc.page_count).collect()
    };
    if pages.is_empty() {
        bail!("the document does not have those pages");
    }
    Ok(Some(Ticket { printer: device_name(&names).context("no printer was chosen")?, settings, pages }))
}

/// Whether a printer of this name can be used.
pub fn has_printer(name: &str) -> bool {
    Device::open(&wide(name), &[]).is_ok()
}

struct Device(HDC);

impl Device {
    fn open(printer: &[u16], settings: &[u32]) -> Result<Self> {
        let settings = if settings.is_empty() { null() } else { settings.as_ptr().cast::<DEVMODEW>() };
        // SAFETY: the name ends with a zero; the settings are as the driver made them.
        let dc = unsafe { CreateDCW(null(), printer.as_ptr(), null(), settings) };
        if dc.is_null() {
            bail!("the printer is not available");
        }
        Ok(Self(dc))
    }

    fn cap(&self, index: u32) -> i32 {
        // SAFETY: the device is open.
        unsafe { GetDeviceCaps(self.0, index as i32) }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: created by `open` and not used afterwards.
        unsafe { DeleteDC(self.0) };
    }
}

/// The area a printer can print on, in its own dots.
#[derive(Clone, Copy)]
struct Paper {
    dpi: (f32, f32),
    size: (f32, f32),
}

/// Where a page goes on the paper.
#[derive(Debug, PartialEq)]
struct Place {
    turned: bool,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    /// Size at which the page is drawn, in pixels.
    drawn: (usize, usize),
}

/// Centres a page of this many points at its real size, reduced if the paper is too
/// small, and turned if only one of the two is wider than high.
fn place(page: (f32, f32), paper: Paper) -> Place {
    let sheet = (paper.size.0 / paper.dpi.0, paper.size.1 / paper.dpi.1);
    let turned = (page.0 > page.1 && sheet.0 < sheet.1) || (page.0 < page.1 && sheet.0 > sheet.1);
    let (w, h) = if turned { (page.1 / 72.0, page.0 / 72.0) } else { (page.0 / 72.0, page.1 / 72.0) };
    let scale = (sheet.0 / w).min(sheet.1 / h).min(1.0);
    let (w, h) = (w * scale, h * scale);
    let (width, height) = (w * paper.dpi.0, h * paper.dpi.1);
    let limit = MAX_SIDE / w.max(h);
    let pixels = |inches: f32, dpi: f32| (inches * dpi.min(MAX_DPI).min(limit)).round().max(1.0) as usize;
    Place {
        turned,
        left: ((paper.size.0 - width) / 2.0).round() as i32,
        top: ((paper.size.1 - height) / 2.0).round() as i32,
        width: (width.round() as i32).max(1),
        height: (height.round() as i32).max(1),
        drawn: (pixels(w, paper.dpi.0), pixels(h, paper.dpi.1)),
    }
}

impl Ticket {
    /// Prints with a printer's usual settings, without showing a window.
    pub fn new(printer: &str, pages: Vec<usize>) -> Self {
        Self { printer: wide(printer), settings: vec![], pages }
    }

    pub fn printer(&self) -> String {
        String::from_utf16_lossy(&self.printer).trim_end_matches('\0').to_owned()
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Sends the pages; may take a while. False if the user cancelled in a window of the
    /// printer's driver. `file` receives the output instead of the printer's port.
    pub fn print(&self, doc: &Document, file: Option<&Path>) -> Result<bool> {
        let source = PrintSource::open(doc.bytes.clone())?;
        let device = Device::open(&self.printer, &self.settings)?;
        let paper = Paper {
            dpi: (device.cap(LOGPIXELSX) as f32, device.cap(LOGPIXELSY) as f32),
            size: (device.cap(HORZRES) as f32, device.cap(VERTRES) as f32),
        };
        if [paper.dpi.0, paper.dpi.1, paper.size.0, paper.size.1].iter().any(|v| *v <= 0.0) {
            bail!("the printer does not say how large its paper is");
        }
        let title = wide(&doc.title);
        let file = file.map(|f| wide(&f.to_string_lossy()));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: title.as_ptr(),
            lpszOutput: file.as_ref().map_or(null(), |f| f.as_ptr()),
            lpszDatatype: null(),
            fwType: 0,
        };
        // SAFETY: the device is open and the strings outlive the call.
        if unsafe { StartDocW(device.0, &info) } <= 0 {
            return match unsafe { GetLastError() } {
                ERROR_CANCELLED | ERROR_PRINT_CANCELLED => Ok(false),
                code => bail!("the printer did not accept the job (error {code})"),
            };
        }
        let sent = self.pages.iter().try_for_each(|p| {
            print_page(&device, &source, paper, *p).with_context(|| format!("page {}", p + 1))
        });
        // SAFETY: a job was started on this device.
        match sent {
            Ok(()) if unsafe { EndDoc(device.0) } > 0 => Ok(true),
            Ok(()) => bail!("the printer did not finish the job"),
            Err(e) => {
                unsafe { AbortDoc(device.0) };
                Err(e)
            }
        }
    }
}

fn print_page(device: &Device, source: &PrintSource, paper: Paper, page: usize) -> Result<()> {
    let to = place(source.page_size(page)?, paper);
    let dc = device.0;
    // SAFETY: a job was started on this device.
    unsafe {
        if StartPage(dc) <= 0 {
            bail!("the printer stopped");
        }
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, null_mut());
    }
    let (width, height) = to.drawn;
    let rows = (STRIP_PIXELS / width).clamp(1, height);
    let mut y = 0;
    while y < height {
        let strip = Area { x: 0, y, width, height: rows.min(height - y) };
        let pixels = source.draw(page, to.drawn, to.turned, strip)?;
        // Both edges are rounded alike, so that strips neither overlap nor leave gaps.
        let edge = |row: usize| (row as f64 * f64::from(to.height) / height as f64).round() as i32;
        let (top, bottom) = (edge(y), edge(y + strip.height));
        y += strip.height;
        if bottom > top && pixels.as_chunks::<4>().0.iter().any(|p| p[..3] != [255; 3]) {
            send(dc, &pixels, strip, [to.left, to.top + top, to.width, bottom - top])?;
        }
    }
    // SAFETY: the page was started above.
    if unsafe { EndPage(dc) } <= 0 {
        bail!("the printer stopped");
    }
    Ok(())
}

/// Puts pixels (rows from the top) at a left, top, width and height on the paper.
fn send(dc: HDC, pixels: &[u8], size: Area, [left, top, width, height]: [i32; 4]) -> Result<()> {
    // Not every driver takes rows from the top, but all take them from the bottom.
    let flipped: Vec<u8> = pixels.chunks_exact(size.width * 4).rev().flatten().copied().collect();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.width as i32,
            biHeight: size.height as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let (w, h) = (size.width as i32, size.height as i32);
    // SAFETY: `flipped` holds exactly `h` rows of `w` four-byte pixels, as `info` says.
    let rows = unsafe {
        let bits = flipped.as_ptr().cast();
        StretchDIBits(dc, left, top, width, height, 0, 0, w, h, bits, &info, DIB_RGB_COLORS, SRCCOPY)
    };
    if rows <= 0 {
        bail!("the printer did not accept the picture of the page");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: (f32, f32) = (595.0, 842.0);

    fn paper(width: f32, height: f32, dpi: f32) -> Paper {
        Paper { dpi: (dpi, dpi), size: (width / 72.0 * dpi, height / 72.0 * dpi) }
    }

    #[test]
    fn a_page_that_fits_keeps_its_size() {
        let p = place((297.0, 420.0), paper(595.0, 842.0, 600.0));
        assert!(!p.turned);
        assert_eq!((p.width, p.height), (2475, 3500));
        assert_eq!((p.left, p.top), (1242, 1758), "centred");
        assert_eq!(p.drawn, (1238, 1750), "300 dots per inch are enough");
    }

    #[test]
    fn a_large_page_is_reduced_in_proportion() {
        let p = place((1190.0, 1684.0), paper(A4.0, A4.1, 300.0));
        assert_eq!((p.left, p.top), (0, 0));
        assert!((p.width - 2479).abs() <= 1 && (p.height - 3508).abs() <= 1, "{p:?}");
    }

    #[test]
    fn a_wide_page_is_turned_on_upright_paper_and_the_reverse() {
        let p = place((A4.1, A4.0), paper(A4.0, A4.1, 300.0));
        assert!(p.turned && p.height > p.width, "{p:?}");
        let p = place(A4, paper(A4.1, A4.0, 300.0));
        assert!(p.turned && p.width > p.height, "{p:?}");
        assert!(!place((400.0, 400.0), paper(A4.0, A4.1, 300.0)).turned);
    }

    #[test]
    fn posters_are_not_drawn_larger_than_memory_allows() {
        let p = place((7000.0, 14000.0), paper(7000.0, 14000.0, 600.0));
        assert_eq!(p.drawn, (4000, 8000));
    }

    #[test]
    fn page_ranges_stay_inside_the_document() {
        assert_eq!(pages_in(&[(2, 3), (1, 1), (5, 99)], 6), [1, 2, 0, 4, 5]);
        assert!(pages_in(&[(8, 9), (3, 2)], 6).is_empty());
    }

    #[test]
    fn printer_names_are_read_from_the_windows_block() {
        let mut units = vec![4u16, 6, 14, 0];
        units.extend("d\0Büro 1\0".encode_utf16());
        units.resize(20, 0);
        let block: Vec<u32> = units.chunks(2).map(|c| u32::from(c[0]) | u32::from(c[1]) << 16).collect();
        assert_eq!(device_name(&block), Some(wide("Büro 1")));
        assert_eq!(device_name(&[]), None);
    }
}
