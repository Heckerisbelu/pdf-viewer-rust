//! Background thread that draws pages and reads text.

use crate::lib_pdfium::{self, Document, LoadError, Pdfium};
use crate::{Area, PageText, Reply, Request, SearchHit, search};
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

const MAX_SEARCH_HITS: usize = 20_000;
/// Page text kept for repeated searches, in characters (about 20 bytes each).
const MAX_CACHED_CHARS: usize = 4_000_000;

#[derive(Default)]
struct Queue {
    shutdown: bool,
    /// Document to switch to, taken by the thread.
    new_document: Option<Arc<Vec<u8>>>,
    /// Revision the queued work is for; `None` until a document is set.
    rev: Option<u64>,
    /// Oldest first; the thread takes from the back.
    pages: Vec<(usize, f32)>,
    /// Sharper parts of pages, drawn after whole pages.
    details: Vec<(usize, f32, Area)>,
    thumbnails: VecDeque<(usize, f32)>,
    texts: VecDeque<usize>,
    outline: bool,
    search: Option<SearchJob>,
    /// The job being worked on, so that asking again does not repeat it.
    running: Option<Request>,
    /// Lets thumbnails and search pages take turns.
    search_went_last: bool,
}

struct SearchJob {
    query: String,
    folded: Vec<char>,
    next_page: usize,
    hits: Vec<SearchHit>,
}

enum Job {
    Request(Request),
    SearchPage(SearchJob),
}

impl Queue {
    fn drop_work(&mut self) {
        self.pages.clear();
        self.details.clear();
        self.thumbnails.clear();
        self.texts.clear();
        self.outline = false;
        self.search = None;
    }

    fn next(&mut self) -> Option<Job> {
        let page = |(page, scale), thumbnail| Job::Request(Request::Page { page, scale, thumbnail });
        if let Some(p) = self.pages.pop() {
            return Some(page(p, false));
        }
        if let Some((page, scale, area)) = self.details.pop() {
            return Some(Job::Request(Request::Detail { page, scale, area }));
        }
        if let Some(p) = self.texts.pop_front() {
            return Some(Job::Request(Request::Text { page: p }));
        }
        if std::mem::take(&mut self.outline) {
            return Some(Job::Request(Request::Outline));
        }
        if self.search.is_some() && (self.thumbnails.is_empty() || !self.search_went_last) {
            self.search_went_last = true;
            return self.search.take().map(Job::SearchPage);
        }
        self.search_went_last = false;
        self.thumbnails.pop_front().map(|p| page(p, true))
    }
}

struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
    /// Set when the page being drawn is no longer wanted.
    abort: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Background thread that owns PDFium, so the window never blocks.
pub struct Worker {
    shared: Arc<Shared>,
    replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// `wake` is called from the worker thread whenever a reply is ready.
    pub fn spawn(wake: Box<dyn Fn() + Send>) -> Self {
        let shared =
            Arc::new(Shared { queue: Mutex::default(), changed: Condvar::new(), abort: AtomicBool::new(false) });
        let (sender, replies) = mpsc::channel();
        let for_thread = shared.clone();
        let thread = std::thread::Builder::new()
            .name("pdf-render".into())
            .spawn(move || {
                let state = State {
                    shared: for_thread,
                    sender,
                    wake,
                    doc: None,
                    rev: 0,
                    texts: HashMap::new(),
                    cached: 0,
                    broken: HashSet::new(),
                };
                state.run()
            })
            .expect("the system refused to start a thread");
        Self { shared, replies, thread: Some(thread) }
    }

    /// Switches documents. Queued requests for older revisions are dropped.
    pub fn set_document(&self, rev: u64, bytes: Arc<Vec<u8>>) {
        let mut queue = self.shared.lock();
        queue.drop_work();
        queue.running = None;
        queue.rev = Some(rev);
        queue.new_document = Some(bytes);
        self.shared.abort.store(true, Ordering::Relaxed);
        self.shared.changed.notify_one();
    }

    /// Queues work for the current revision; duplicates of queued work are ignored.
    /// Asking for a page at another scale replaces the older request for it.
    pub fn request(&self, r: Request) {
        let mut queue = self.shared.lock();
        if queue.rev.is_none() || queue.running.as_ref() == Some(&r) {
            return;
        }
        match r {
            Request::Page { page, scale, thumbnail: false } => {
                queue.pages.retain(|p| p.0 != page);
                queue.pages.push((page, scale));
            }
            Request::Page { page, scale, thumbnail: true } => {
                match queue.thumbnails.iter_mut().find(|p| p.0 == page) {
                    Some(p) => p.1 = scale,
                    None => queue.thumbnails.push_back((page, scale)),
                }
            }
            Request::Detail { page, scale, area } => {
                queue.details.retain(|d| d.0 != page);
                queue.details.push((page, scale, area));
            }
            Request::Text { page } => {
                if !queue.texts.contains(&page) {
                    queue.texts.push_back(page);
                }
            }
            Request::Search { query } => {
                if queue.search.as_ref().is_none_or(|s| s.query != query) {
                    let folded = search::fold_query(&query);
                    // A page of the previous search that is under way must not put it back.
                    queue.running = None;
                    queue.search = Some(SearchJob { query, folded, next_page: 0, hits: vec![] });
                }
            }
            Request::Outline => queue.outline = true,
        }
        self.shared.changed.notify_one();
    }

    /// Drops queued (not running) page renders, e.g. after scrolling or zooming.
    pub fn cancel_pages(&self) {
        let mut queue = self.shared.lock();
        queue.pages.clear();
        queue.details.clear();
        queue.thumbnails.clear();
    }

    pub fn poll(&self) -> Vec<Reply> {
        self.replies.try_iter().collect()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.drop_work();
        queue.shutdown = true;
        self.shared.abort.store(true, Ordering::Relaxed);
        self.shared.changed.notify_one();
        drop(queue);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Everything the thread keeps to itself.
struct State {
    shared: Arc<Shared>,
    sender: Sender<Reply>,
    wake: Box<dyn Fn() + Send>,
    doc: Option<Document>,
    rev: u64,
    texts: HashMap<usize, Arc<PageText>>,
    cached: usize,
    /// Pages already reported as broken.
    broken: HashSet<usize>,
}

impl State {
    fn run(mut self) {
        loop {
            let shared = self.shared.clone();
            let mut queue = shared.lock();
            if queue.shutdown {
                break;
            }
            if let Some(bytes) = queue.new_document.take() {
                let rev = queue.rev.unwrap_or_default();
                shared.abort.store(false, Ordering::Relaxed);
                drop(queue);
                self.switch_document(rev, bytes);
                continue;
            }
            let Some(job) = queue.next() else {
                drop(shared.changed.wait(queue).unwrap_or_else(|e| e.into_inner()));
                continue;
            };
            queue.running = Some(match &job {
                Job::Request(r) => r.clone(),
                Job::SearchPage(s) => Request::Search { query: s.query.clone() },
            });
            drop(queue);
            match job {
                Job::Request(r) => self.serve(r),
                Job::SearchPage(s) => self.search_page(s),
            }
            shared.lock().running = None;
        }
        self.close_document();
    }

    /// Runs `f` with PDFium, turning a panic into an error so the thread survives.
    fn with_pdfium<T>(&self, f: impl FnOnce(&Pdfium) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let pdfium = lib_pdfium::lock()?;
        catch_unwind(AssertUnwindSafe(|| f(&pdfium))).unwrap_or_else(|_| Err(anyhow::anyhow!("an internal error occurred")))
    }

    /// Delivers a reply unless the document has changed in the meantime.
    fn send(&self, reply: Reply) {
        if self.shared.lock().rev == Some(self.rev) && self.sender.send(reply).is_ok() {
            (self.wake)();
        }
    }

    fn close_document(&mut self) {
        if let (Some(doc), Ok(pdfium)) = (self.doc.take(), lib_pdfium::lock()) {
            pdfium.close(doc);
        }
    }

    fn switch_document(&mut self, rev: u64, bytes: Arc<Vec<u8>>) {
        self.close_document();
        self.rev = rev;
        self.texts.clear();
        self.cached = 0;
        self.broken.clear();
        let opened = self.with_pdfium(|pdfium| {
            pdfium.open(bytes, None, true).map_err(|e| match e {
                LoadError::Password => anyhow::anyhow!("it needs a password"),
                LoadError::Other(why) => anyhow::anyhow!(why),
            })
        });
        match opened {
            Ok(doc) => self.doc = Some(doc),
            Err(e) => self.send(Reply::Error { rev, page: None, message: format!("The document cannot be displayed: {e}.") }),
        }
    }

    fn page_failed(&mut self, page: usize, e: anyhow::Error) {
        if self.broken.insert(page) {
            let message = format!("Page {} cannot be displayed: {e}.", page + 1);
            self.send(Reply::Error { rev: self.rev, page: Some(page), message });
        }
    }

    fn serve(&mut self, r: Request) {
        let rev = self.rev;
        let Some(doc) = &self.doc else { return };
        match r {
            Request::Page { page, .. } if self.broken.contains(&page) => {}
            Request::Page { page, scale, thumbnail } => {
                match self.with_pdfium(|p| p.render(doc, page, scale, None, &self.shared.abort)) {
                    Ok(Some(b)) => {
                        let (width, height, rgba) = (b.area.width, b.area.height, b.rgba);
                        self.send(Reply::Page { rev, page, scale, thumbnail, width, height, rgba });
                    }
                    Ok(None) => {}
                    Err(e) => self.page_failed(page, e),
                }
            }
            Request::Detail { page, scale, area } => {
                // The whole page is on screen already, so a failure only leaves it less sharp.
                if let Ok(Some(b)) = self.with_pdfium(|p| p.render(doc, page, scale, Some(area), &self.shared.abort)) {
                    self.send(Reply::Detail { rev, page, scale, area: b.area, rgba: b.rgba });
                }
            }
            Request::Text { page } => {
                // Unreadable text must not stop the page from being shown.
                let text = self.text(page).unwrap_or_default();
                self.send(Reply::Text { rev, page, text });
            }
            Request::Outline => {
                let items = self.with_pdfium(|p| Ok(p.outline(doc))).unwrap_or_default();
                self.send(Reply::Outline { rev, items });
            }
            Request::Search { .. } => unreachable!("searches run page by page"),
        }
    }

    fn text(&mut self, page: usize) -> Option<Arc<PageText>> {
        if let Some(text) = self.texts.get(&page) {
            return Some(text.clone());
        }
        let doc = self.doc.as_ref()?;
        let text = Arc::new(self.with_pdfium(|p| p.page_text(doc, page)).ok()?);
        self.cached += text.chars.len();
        if self.cached > MAX_CACHED_CHARS {
            self.texts.clear();
            self.cached = text.chars.len();
        }
        self.texts.insert(page, text.clone());
        Some(text)
    }

    /// Searches one page, then goes back to the queue so that drawing can go first.
    fn search_page(&mut self, mut job: SearchJob) {
        let pages = self.doc.as_ref().map_or(0, |doc| self.with_pdfium(|p| Ok(p.page_count(doc))).unwrap_or(0));
        if !job.folded.is_empty() && job.next_page < pages && job.hits.len() < MAX_SEARCH_HITS {
            let page = job.next_page;
            if let Some(text) = self.text(page) {
                let found = search::find(&text, &job.folded, MAX_SEARCH_HITS - job.hits.len());
                job.hits.extend(found.into_iter().map(|rects| SearchHit { page, rects }));
            }
            job.next_page += 1;
            let mut queue = self.shared.lock();
            let still_wanted = matches!(&queue.running, Some(Request::Search { query }) if *query == job.query);
            if still_wanted && queue.new_document.is_none() && !queue.shutdown {
                queue.search = Some(job);
            }
            return;
        }
        self.send(Reply::Search { rev: self.rev, query: job.query, hits: job.hits });
    }
}
