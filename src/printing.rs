//! Printing the open document, as it is on the screen, with the system's print window.

use crate::app::{App, doc_name};
use crate::session::NO_PRINTING;
use eframe::egui;
use pdf_print::Document;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::thread::JoinHandle;

/// Pages being sent to the printer in the background.
pub struct Printing {
    /// What to tell the user in the end; nothing if they cancelled.
    result: Receiver<anyhow::Result<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Printing {
    /// Quitting must not cut off the last pages.
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl App {
    pub fn print(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>) {
        // Text still being typed belongs on the paper as well.
        if !self.commit_box(ctx) || !self.commit_field(ctx, None) || !self.commit_comment(ctx) {
            return;
        }
        let Some(d) = &self.doc else { return };
        if d.session.no_printing {
            return self.toast(ctx, NO_PRINTING, true);
        }
        if self.printing.is_some() {
            return self.toast(ctx, "The previous document is still being sent to the printer.", false);
        }
        let doc = Document { bytes: d.session.bytes.clone(), title: doc_name(d), page_count: d.page_count() };
        if let Err(e) = self.start_printing(ctx, frame, doc) {
            self.toast(ctx, format!("Could not print: {e:#}"), true);
        }
    }

    #[cfg(windows)]
    fn start_printing(&mut self, ctx: &egui::Context, frame: Option<&eframe::Frame>, doc: Document) -> anyhow::Result<()> {
        let owner = frame.and_then(crate::theme::window_id).ok_or_else(|| anyhow::anyhow!("there is no window"))?;
        let current = self.doc.as_ref().map_or(0, |d| d.current_page());
        if let Some(ticket) = pdf_print::choose(owner, &doc, current)? {
            self.send(ctx, ticket, doc)?;
        }
        Ok(())
    }

    #[cfg(windows)]
    fn send(&mut self, ctx: &egui::Context, ticket: pdf_print::Ticket, doc: Document) -> anyhow::Result<()> {
        let (printer, pages) = (ticket.printer(), ticket.page_count());
        self.toast(ctx, format!("Printing {pages} {}…", if pages == 1 { "page" } else { "pages" }), false);
        let (tx, result) = std::sync::mpsc::channel();
        let wake = ctx.clone();
        let thread = std::thread::Builder::new().name("print".into()).spawn(move || {
            let done = ticket.print(&doc, None).map(|sent| sent.then(|| format!("Sent to {printer}")));
            let _ = tx.send(done);
            wake.request_repaint();
        })?;
        self.printing = Some(Printing { result, thread: Some(thread) });
        Ok(())
    }

    /// The system's window does everything and returns once the job is on its way.
    #[cfg(target_os = "macos")]
    fn start_printing(&mut self, _: &egui::Context, _: Option<&eframe::Frame>, doc: Document) -> anyhow::Result<()> {
        pdf_print::run(&doc, None).map(drop)
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn start_printing(&mut self, _: &egui::Context, _: Option<&eframe::Frame>, _: Document) -> anyhow::Result<()> {
        anyhow::bail!("this is not supported on this system")
    }

    pub fn poll_printing(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.printing else { return };
        let done = match p.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("a page could not be drawn")),
            Ok(done) => done,
        };
        self.printing = None;
        match done {
            Ok(Some(message)) => self.toast(ctx, message, false),
            Ok(None) => {}
            Err(e) => self.toast(ctx, format!("Could not print: {e:#}"), true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn closing_waits_for_the_last_page() {
        static SENT: AtomicBool = AtomicBool::new(false);
        let (_tx, result) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            SENT.store(true, Ordering::Relaxed);
        });
        drop(Printing { result, thread: Some(thread) });
        assert!(SENT.load(Ordering::Relaxed));
    }
}
