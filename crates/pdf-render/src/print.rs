use crate::Area;
use crate::lib_pdfium::{self, Document, LoadError};
use anyhow::{Result, anyhow};
use std::sync::Arc;

/// A document opened for printing, apart from the one on the screen. Other threads can
/// use PDFium between two calls, so the window stays usable.
pub struct PrintSource {
    /// `None` only while it is being dropped.
    doc: Option<Document>,
}

impl PrintSource {
    pub fn open(bytes: Arc<Vec<u8>>) -> Result<Self> {
        let doc = lib_pdfium::lock()?.open(bytes, None, true).map_err(|e| match e {
            LoadError::Password => anyhow!("it needs a password"),
            LoadError::Other(why) => anyhow!(why),
        })?;
        Ok(Self { doc: Some(doc) })
    }

    fn doc(&self) -> Result<&Document> {
        self.doc.as_ref().ok_or_else(|| anyhow!("the document is closed"))
    }

    pub fn page_count(&self) -> Result<usize> {
        Ok(lib_pdfium::lock()?.page_count(self.doc()?))
    }

    /// Width and height in points, as displayed.
    pub fn page_size(&self, page: usize) -> Result<(f32, f32)> {
        lib_pdfium::lock()?.page_size(self.doc()?, page)
    }

    /// Draws `area` of a page whose whole size is `full` pixels, after a quarter turn
    /// clockwise if `turned`. Rows from the top, four bytes per pixel: blue, green, red, unused.
    pub fn draw(&self, page: usize, full: (usize, usize), turned: bool, area: Area) -> Result<Vec<u8>> {
        lib_pdfium::lock()?.render_print(self.doc()?, page, full, turned, area)
    }
}

impl Drop for PrintSource {
    fn drop(&mut self) {
        if let (Some(doc), Ok(pdfium)) = (self.doc.take(), lib_pdfium::lock()) {
            pdfium.close(doc);
        }
    }
}
