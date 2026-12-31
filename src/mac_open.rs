//! Files opened from Finder. macOS sends them as an application event, not as
//! arguments. winit owns the application delegate and does not forward that event,
//! so the missing method is added to winit's delegate class before the app runs.
//! The same goes for quitting with Cmd+Q or from the Dock, which would otherwise end
//! the app without asking about unsaved changes.

use eframe::egui;
use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSArray, NSURL};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static FILES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<egui::Context>> = Mutex::new(None);
static UNSAVED: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);

unsafe extern "C-unwind" fn open_urls(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject, urls: *mut NSArray<NSURL>) {
    // SAFETY: AppKit passes a valid array of URLs, or nil.
    let Some(urls) = (unsafe { urls.as_ref() }) else { return };
    let paths = urls.iter().filter(|u| u.isFileURL()).filter_map(|u| u.path()).map(|p| PathBuf::from(p.to_string()));
    if let Ok(mut files) = FILES.lock() {
        files.extend(paths);
    }
    wake();
}

/// Returns an `NSApplicationTerminateReply`: 1 to quit now, 0 to stay and ask first.
unsafe extern "C-unwind" fn should_terminate(_this: *mut AnyObject, _cmd: Sel, _app: *mut AnyObject) -> usize {
    if !UNSAVED.load(Ordering::Relaxed) {
        return 1;
    }
    QUIT.store(true, Ordering::Relaxed);
    wake();
    0
}

/// Has the app handle what just arrived, and shows its window: hidden or in the Dock, nobody
/// would see the opened file or the question about unsaved changes. Main thread only.
fn wake() {
    if let Ok(wake) = WAKE.lock()
        && let Some(ctx) = &*wake
    {
        // SAFETY: a standard AppKit call on the main thread, where AppKit runs the functions above.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, unhide: std::ptr::null_mut::<AnyObject>()];
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }
}

/// Call on the main thread after the event loop is created and before it runs.
pub fn install() {
    // SAFETY: standard AppKit calls on the main thread; the functions above have the
    // signatures that `application:openURLs:` ("v@:@@") and
    // `applicationShouldTerminate:` ("Q@:@") declare.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let delegate: *mut AnyObject = msg_send![app, delegate];
        let Some(object) = delegate.as_ref() else { return };
        let class = std::ptr::from_ref(object.class()).cast_mut();
        let imp = std::mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSArray<NSURL>),
            Imp,
        >(open_urls);
        let _ = class_addMethod(class, sel!(application:openURLs:), imp, c"v@:@@".as_ptr());
        let imp = std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize, Imp>(
            should_terminate,
        );
        let _ = class_addMethod(class, sel!(applicationShouldTerminate:), imp, c"Q@:@".as_ptr());
        // AppKit looks at what a delegate can do when it is set, so set it again.
        let _: () = msg_send![app, setDelegate: std::ptr::null_mut::<AnyObject>()];
        let _: () = msg_send![app, setDelegate: delegate];
    }
}

pub fn wake_with(ctx: &egui::Context) {
    if let Ok(mut wake) = WAKE.lock() {
        *wake = Some(ctx.clone());
    }
}

/// Whether quitting now would lose something; kept up to date every frame.
pub fn set_unsaved(unsaved: bool) {
    UNSAVED.store(unsaved, Ordering::Relaxed);
}

/// True once after a request to quit was held back because of unsaved changes.
pub fn take_quit() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

pub fn take() -> Vec<PathBuf> {
    FILES.lock().map(|mut f| std::mem::take(&mut *f)).unwrap_or_default()
}
