use crate::Document;
use anyhow::{Context, Result};
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSPrintInfo, NSPrintJobSavingURL, NSPrintSaveJob};
use objc2_foundation::{NSCopying, NSData, NSString, NSURL};
use objc2_pdf_kit::{PDFDocument, PDFPrintScalingMode};
use std::path::Path;

/// Shows the print window and prints. False if the user cancelled. Main thread only.
/// With `file`, prints everything to a PDF file there without showing anything.
pub fn run(doc: &Document, file: Option<&Path>) -> Result<bool> {
    let main = MainThreadMarker::new().context("printing has to be started from the main thread")?;
    let data = NSData::with_bytes(&doc.bytes);
    // SAFETY: standard calls on the main thread with valid objects.
    unsafe {
        let pdf = PDFDocument::initWithData(PDFDocument::alloc(), &data).context("the document could not be read")?;
        // A copy, so that nothing chosen here changes later jobs.
        let info: objc2::rc::Retained<NSPrintInfo> = NSPrintInfo::sharedPrintInfo().copy();
        if let Some(file) = file {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
            info.setJobDisposition(NSPrintSaveJob);
            let settings = info.dictionary();
            let _: () = objc2::msg_send![&*settings, setObject: &*url, forKey: NSPrintJobSavingURL];
        }
        let job = pdf
            .printOperationForPrintInfo_scalingMode_autoRotate(
                Some(&info),
                PDFPrintScalingMode::PageScaleDownToFit,
                true,
                main,
            )
            .context("the document could not be prepared for printing")?;
        job.setJobTitle(Some(&NSString::from_str(&doc.title)));
        job.setShowsPrintPanel(file.is_none());
        job.setShowsProgressPanel(file.is_none());
        Ok(job.runOperation())
    }
}
