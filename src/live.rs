//! Shows a line of the page as it will be while it is being changed: a small copy of the
//! page is changed and drawn in the background each time the text is.

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use pdf_core::Editor;
use pdf_render::{Area, PrintSource};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};

struct Job {
    text: String,
    scale: f32,
    area: Area,
}

/// Part of the page with the changed line.
pub struct Band {
    pub text: String,
    pub scale: f32,
    pub area: Area,
    pub handle: TextureHandle,
}

struct Drawn {
    text: String,
    /// Scale, part and pixels, or `None` if the line cannot read this.
    picture: Option<(f32, Area, Vec<u8>)>,
}

pub struct Live {
    jobs: Sender<Job>,
    drawn: Receiver<Drawn>,
    asked: Option<(String, f32, Area)>,
    pub band: Option<Band>,
    /// The last text that could not be drawn.
    failed: Option<String>,
    /// Where the letters stand, for the text they were last asked for.
    stops: Option<(String, Option<Vec<f32>>)>,
}

impl Live {
    pub fn start(ctx: &egui::Context, editor: &Editor, page: usize, line: usize, old: &str) -> Self {
        let (jobs, todo) = channel::<Job>();
        let (done, drawn) = channel();
        let (ctx, old) = (ctx.clone(), old.to_owned());
        // A damaged file may trip up the PDF code. Then the box shows the text by itself.
        let copy = catch_unwind(AssertUnwindSafe(|| editor.extract_pages(&[page]))).ok().and_then(Result::ok);
        let work = move || {
            while let Ok(mut job) = todo.recv() {
                // Only the latest text matters.
                while let Ok(newer) = todo.try_recv() {
                    job = newer;
                }
                let picture = catch_unwind(AssertUnwindSafe(|| draw(copy.as_ref()?, line, &old, &job))).ok().flatten();
                let picture = picture.map(|rgba| (job.scale, job.area, rgba));
                if done.send(Drawn { text: job.text, picture }).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        };
        // Without the thread nothing is ever drawn, which `usable` notices.
        _ = std::thread::Builder::new().name("line preview".into()).spawn(work);
        Self { jobs, drawn, asked: None, band: None, failed: None, stops: None }
    }

    /// Takes in what has been drawn and asks for what is missing.
    pub fn update(&mut self, ctx: &egui::Context, text: &str, original: &str, scale: f32, area: Area) {
        while let Ok(d) = self.drawn.try_recv() {
            match d.picture {
                Some((scale, area, rgba)) => {
                    let image = ColorImage::from_rgba_premultiplied([area.width, area.height], &rgba);
                    let handle = ctx.load_texture("line preview", image, TextureOptions::LINEAR);
                    self.band = Some(Band { text: d.text, scale, area, handle });
                }
                None => self.failed = Some(d.text),
            }
        }
        // The page itself already shows the original.
        let wanted = text != original || self.band.is_some();
        if wanted && self.asked.as_ref().is_none_or(|a| a.0 != text || a.1 != scale || a.2 != area) {
            self.asked = Some((text.to_owned(), scale, area));
            if self.jobs.send(Job { text: text.to_owned(), scale, area }).is_err() {
                self.failed = Some(text.to_owned());
            }
        }
    }

    /// Left edges of the letters of `text` on the page and the end of the last one, or
    /// `None` if this line cannot be shown on the page itself.
    pub fn stops(&mut self, editor: &Editor, page: usize, line: usize, old: &str, text: &str) -> Option<Vec<f32>> {
        if self.failed.as_deref() == Some(text) {
            return None;
        }
        if self.stops.as_ref().is_none_or(|s| s.0 != text) {
            let found = catch_unwind(AssertUnwindSafe(|| editor.line_stops(page, line, old, text)));
            let found = found.ok().and_then(Result::ok).flatten().filter(|s| s.len() == text.chars().count() + 1);
            self.stops = Some((text.to_owned(), found));
        }
        self.stops.as_ref()?.1.clone()
    }
}

fn draw(page: &Editor, line: usize, old: &str, job: &Job) -> Option<Vec<u8>> {
    let mut page = page.extract_pages(&[0]).ok()?;
    page.replace_line(0, line, old, &job.text).ok()?;
    let source = PrintSource::open(page.to_bytes().ok()?.into()).ok()?;
    source.draw_view(0, job.scale, job.area).ok()
}
