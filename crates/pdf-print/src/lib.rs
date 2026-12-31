//! Prints a document with the system's own print window.
//!
//! Windows: `choose` shows the window, then `Ticket::print` sends the pages, drawn by
//! PDFium, from any thread. macOS: `run` does both; the system draws the pages.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::run;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{Ticket, choose, has_printer};

use std::sync::Arc;

pub struct Document {
    pub bytes: Arc<Vec<u8>>,
    /// Shown in the list of print jobs.
    pub title: String,
    pub page_count: usize,
}
