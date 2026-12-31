use crate::lib_pdfium::{self, LoadError};
use pdf_core::Editor;
use std::sync::Arc;

#[derive(Debug)]
pub enum OpenError {
    PasswordRequired,
    WrongPassword,
    Damaged(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PasswordRequired => write!(f, "This file needs a password."),
            Self::WrongPassword => write!(f, "The password is not correct."),
            Self::Damaged(why) => write!(f, "This file cannot be opened: {why}."),
        }
    }
}

impl std::error::Error for OpenError {}

pub struct Normalized {
    pub bytes: Vec<u8>,
    /// `bytes`, already parsed.
    pub editor: Editor,
    /// The password was removed from `bytes`; saving will not restore it.
    pub was_encrypted: bool,
    /// The author's settings do not allow changes with the password that was used.
    pub changes_restricted: bool,
    /// Nor do they allow printing.
    pub printing_restricted: bool,
}

/// Turns any openable file into unencrypted bytes `pdf_core::Editor::open` accepts.
/// Unencrypted input that `Editor` can parse is returned unchanged.
pub fn normalize(bytes: Vec<u8>, password: Option<&str>) -> Result<Normalized, OpenError> {
    let damaged = |e: anyhow::Error| OpenError::Damaged(e.to_string());
    let bytes = Arc::new(bytes);
    let (rewritten, was_encrypted, changes_restricted, printing_restricted) = {
        let pdfium = lib_pdfium::lock().map_err(damaged)?;
        let doc = pdfium.open(bytes.clone(), password, false).map_err(|e| match e {
            LoadError::Password if password.is_none_or(str::is_empty) => OpenError::PasswordRequired,
            LoadError::Password => OpenError::WrongPassword,
            LoadError::Other(why) => OpenError::Damaged(why),
        })?;
        let encrypted = pdfium.is_encrypted(&doc);
        let restricted = encrypted && !pdfium.may_modify(&doc);
        let no_printing = encrypted && !pdfium.may_print(&doc);
        let rewritten = if pdfium.page_count(&doc) == 0 {
            Err(OpenError::Damaged("it has no pages".into()))
        } else if let Some(editor) = parse(&bytes).filter(|_| !encrypted) {
            Ok(Err(editor))
        } else {
            pdfium.save_without_security(&doc).map(Ok).map_err(damaged)
        };
        pdfium.close(doc);
        (rewritten?, encrypted, restricted, no_printing)
    };
    let (bytes, editor) = match rewritten {
        // PDFium has let go of the buffer, so this never copies.
        Err(editor) => (Arc::unwrap_or_clone(bytes), editor),
        Ok(b) => match parse(&b) {
            Some(editor) => (b, editor),
            None => return Err(OpenError::Damaged("its structure could not be repaired".into())),
        },
    };
    Ok(Normalized { bytes, editor, was_encrypted, changes_restricted, printing_restricted })
}

/// A parser panic on a malformed file counts as a refusal.
fn parse(bytes: &[u8]) -> Option<Editor> {
    std::panic::catch_unwind(|| Editor::open(bytes)).ok()?.ok().filter(|e| e.page_count() > 0)
}
