//! One open document: editor, file path, revision counter and undo history.

use anyhow::{Context, Result};
use pdf_core::Editor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_UNDO_STEPS: usize = 100;
const MAX_UNDO_BYTES: usize = 512 * 1024 * 1024;

pub const READ_ONLY: &str = "The author of this document does not allow changes. You can read, search and copy it. To edit it, open it with its owner password.";

pub const NO_PRINTING: &str = "The author of this document does not allow printing. To print it, open it with its owner password.";

pub struct Session {
    pub editor: Editor,
    pub path: Option<PathBuf>,
    pub was_encrypted: bool,
    /// The author does not allow changes. Saving is refused too, since the copy
    /// would lose the protection.
    pub read_only: bool,
    /// The author does not allow printing.
    pub no_printing: bool,
    /// Current document bytes, for the renderer.
    pub bytes: Arc<Vec<u8>>,
    /// Unique per document state, across sessions; pass to `Worker::set_document`.
    pub rev: u64,
    saved: Option<Arc<Vec<u8>>>,
    /// Time and size of the file when it was last read or written.
    disk: Stamp,
    undo: Vec<Arc<Vec<u8>>>,
    redo: Vec<Arc<Vec<u8>>>,
}

fn next_rev() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static REV: AtomicU64 = AtomicU64::new(1);
    REV.fetch_add(1, Ordering::Relaxed)
}

pub type Stamp = Option<(std::time::SystemTime, u64)>;

/// Tells two versions of a file apart without reading it.
pub fn stamp(path: &Path) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

impl Session {
    /// A file that was read; `editor` is what `bytes` were parsed to.
    pub fn opened(editor: Editor, bytes: Vec<u8>, path: Option<PathBuf>, disk: Stamp) -> Self {
        let bytes = Arc::new(bytes);
        Self {
            editor,
            path,
            was_encrypted: false,
            read_only: false,
            no_printing: false,
            saved: Some(bytes.clone()),
            disk,
            bytes,
            rev: next_rev(),
            undo: vec![],
            redo: vec![],
        }
    }

    /// A new document; nothing is lost by closing it untouched.
    pub fn blank(mut editor: Editor) -> Result<Self> {
        let bytes = editor.to_bytes()?;
        Ok(Self::opened(editor, bytes, None, None))
    }

    /// A document that has never been saved (combined from others).
    pub fn unsaved(mut editor: Editor) -> Result<Self> {
        let bytes = Arc::new(editor.to_bytes()?);
        Ok(Self { editor, path: None, was_encrypted: false, read_only: false, no_printing: false, bytes, rev: next_rev(), saved: None, disk: None, undo: vec![], redo: vec![] })
    }

    /// Runs one undoable edit. A failed edit leaves the document as it was.
    pub fn edit<T>(&mut self, f: impl FnOnce(&mut Editor) -> Result<T>) -> Result<T> {
        anyhow::ensure!(!self.read_only, READ_ONLY);
        // A damaged file may trip up the PDF code; that must not cost the user the document.
        let editor = &mut self.editor;
        let result = catch_unwind(AssertUnwindSafe(|| f(editor).and_then(|v| Ok((v, editor.to_bytes()?)))))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("This change failed because of an internal error. Nothing was changed.")));
        match result {
            Ok((v, bytes)) => {
                let before = std::mem::replace(&mut self.bytes, Arc::new(bytes));
                self.undo.push(before);
                self.redo.clear();
                self.trim_history();
                self.rev = next_rev();
                Ok(v)
            }
            Err(e) => {
                self.editor = Editor::open(&self.bytes).context("could not restore the document after a failed edit")?;
                Err(e)
            }
        }
    }

    fn trim_history(&mut self) {
        let mut total: usize = self.undo.iter().map(|b| b.len()).sum();
        while self.undo.len() > MAX_UNDO_STEPS || (total > MAX_UNDO_BYTES && self.undo.len() > 1) {
            total -= self.undo.remove(0).len();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> Result<()> {
        if let Some(b) = self.undo.last().cloned() {
            self.editor = Editor::open(&b)?;
            self.undo.pop();
            self.redo.push(std::mem::replace(&mut self.bytes, b));
            self.rev = next_rev();
        }
        Ok(())
    }

    pub fn redo(&mut self) -> Result<()> {
        if let Some(b) = self.redo.last().cloned() {
            self.editor = Editor::open(&b)?;
            self.redo.pop();
            self.undo.push(std::mem::replace(&mut self.bytes, b));
            self.rev = next_rev();
        }
        Ok(())
    }

    pub fn is_dirty(&self) -> bool {
        self.saved.as_ref().is_none_or(|s| !Arc::ptr_eq(s, &self.bytes))
    }

    /// Another program has written the file since; saving would undo its work.
    pub fn changed_on_disk(&self) -> bool {
        let now = self.path.as_deref().and_then(stamp);
        now.is_some() && now != self.disk
    }

    pub fn save_to(&mut self, path: &Path) -> Result<()> {
        anyhow::ensure!(!self.read_only, READ_ONLY);
        write_atomic(path, &self.bytes)?;
        self.path = Some(path.to_owned());
        self.disk = stamp(path);
        self.saved = Some(self.bytes.clone());
        self.was_encrypted = false;
        Ok(())
    }
}

/// Writes next to the target, then renames over it, so a failed save never
/// destroys the original file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    path.file_name().context("no file name")?;
    let shown = path.display();
    // Replace what a link points to, not the link.
    let is_link = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink());
    let target = if is_link { std::fs::canonicalize(path).unwrap_or_else(|_| path.into()) } else { path.into() };
    let old = std::fs::metadata(&target).ok();
    if old.as_ref().is_some_and(|m| m.permissions().readonly()) {
        anyhow::bail!("could not save {shown}: the file is marked as read-only");
    }
    let tmp = target.with_file_name(format!(".saving-{}.tmp", std::process::id()));
    let written = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        // Windows files take their access rights from the folder instead.
        #[cfg(unix)]
        if let Some(m) = &old {
            f.set_permissions(m.permissions())?;
        }
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &target)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(|| format!("could not save {shown}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank() -> Session {
        let mut editor = Editor::new_blank(100.0, 100.0).unwrap();
        let bytes = editor.to_bytes().unwrap();
        Session::opened(editor, bytes, None, None)
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pdfviewer-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn undoing_back_to_the_saved_state_is_not_a_change() {
        let mut s = blank();
        assert!(!s.is_dirty());
        s.edit(|e| e.rotate_pages(&[0], 1)).unwrap();
        assert!(s.is_dirty());
        s.undo().unwrap();
        assert!(!s.is_dirty() && !s.can_undo() && s.can_redo());
        s.redo().unwrap();
        assert!(s.is_dirty());
        let dir = folder("saved");
        s.save_to(&dir.join("a.pdf")).unwrap();
        assert!(!s.is_dirty() && !s.changed_on_disk());
        s.undo().unwrap();
        assert!(s.is_dirty(), "the saved file has the later state");
        s.redo().unwrap();
        assert!(!s.is_dirty());
        std::fs::write(dir.join("a.pdf"), "somebody else").unwrap();
        assert!(s.changed_on_disk());
        std::fs::remove_file(dir.join("a.pdf")).unwrap();
        assert!(!s.changed_on_disk(), "nothing to lose");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_and_crashing_edits_change_nothing() {
        let mut s = blank();
        let (rev, bytes) = (s.rev, s.bytes.clone());
        let r = s.edit(|e| -> Result<()> {
            e.rotate_pages(&[0], 1)?;
            anyhow::bail!("no")
        });
        assert!(r.is_err());
        let r = s.edit(|e| -> Result<()> {
            e.rotate_pages(&[0], 1)?;
            panic!("a bug")
        });
        assert!(r.is_err());
        assert_eq!((s.rev, s.editor.page_geom(0).unwrap().rotate), (rev, 0));
        assert!(Arc::ptr_eq(&s.bytes, &bytes) && !s.is_dirty() && !s.can_undo());
    }

    #[test]
    fn history_is_limited_but_always_has_one_step() {
        let mut s = blank();
        for _ in 0..MAX_UNDO_STEPS + 5 {
            s.edit(|e| e.rotate_pages(&[0], 1)).unwrap();
        }
        assert_eq!(s.undo.len(), MAX_UNDO_STEPS);
        s.undo = vec![Arc::new(vec![0; MAX_UNDO_BYTES + 1])];
        s.trim_history();
        assert!(s.can_undo());
    }

    #[test]
    fn a_failed_save_leaves_the_old_file_and_no_debris() {
        let dir = folder("failed");
        let file = dir.join("中文 file.pdf");
        std::fs::write(&file, "old").unwrap();
        let mut rights = std::fs::metadata(&file).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&file, rights.clone()).unwrap();
        let e = write_atomic(&file, b"new").unwrap_err().to_string();
        assert!(e.contains("read-only"), "{e}");
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        #[cfg(windows)]
        #[allow(clippy::permissions_set_readonly_false)]
        rights.set_readonly(false);
        #[cfg(unix)]
        std::os::unix::fs::PermissionsExt::set_mode(&mut rights, 0o640);
        std::fs::set_permissions(&file, rights).unwrap();
        write_atomic(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions()) & 0o777, 0o640);
        // A folder in the way, and a folder that does not exist.
        std::fs::create_dir(dir.join("d.pdf")).unwrap();
        assert!(write_atomic(&dir.join("d.pdf"), b"x").is_err());
        assert!(write_atomic(&dir.join("missing").join("x.pdf"), b"x").is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "temporary files were left behind");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_locked_by_another_program_is_reported_and_kept() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = folder("locked");
        let file = dir.join("a.pdf");
        std::fs::write(&file, "old").unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(1).open(&file).unwrap();
        assert!(write_atomic(&file, b"new").is_err());
        drop(lock);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
