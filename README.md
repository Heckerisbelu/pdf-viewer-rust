# PDFViewer

A desktop PDF viewer and editor for Windows and macOS, written in Rust. Everything runs on
your computer; files are never uploaded.

## Download

Get the app for Windows or Mac from the
[latest release](https://github.com/Heckerisbelu/pdf-viewer-rust/releases/latest), which
also says how to start it the first time.

## What it does

- **Read:** continuous scrolling, zoom, page thumbnails, bookmarks, search, and
  selecting and copying text. Links inside the document jump; web links show their
  full address and ask before they open. Opens password-protected files if you have
  the password.
- **Mark up:** highlight, underline, strike out, sticky notes, freehand drawing,
  rectangles, ellipses, lines and arrows.
- **Edit text** that is already in the document, one line at a time: choose the tool, click
  a line, change it and press Enter. The new words use the font of the old ones where
  possible, and the old words are removed from the page.
- **Add:** text boxes, pictures and a drawn signature. You can move, resize or
  delete them afterwards.
- **Forms:** fill text fields, check boxes, radio buttons and drop-down lists.
- **Pages:** rotate, delete, reorder, insert blank pages, merge in other PDFs,
  and extract pages to a new file.
- **Flatten:** bake annotations and form fields into the page.
- **Print** (Ctrl+P, or Cmd+P on a Mac) with the system's print window: all pages, the
  current page or a range. Pages keep their real size unless the paper is too small.
- **Undo and redo**, up to 100 steps.
- **Chinese, Japanese and Korean:** in text boxes, comments, form fields, search and
  file names, typed directly or with an input method. The characters used are embedded
  in the PDF, so it looks the same on computers without the font.

Annotations are saved as standard PDF annotations, so other PDF readers show them too.

## Build and run

You need [Rust](https://rustup.rs) and an internet connection for the first build.
The scripts download a fixed version of PDFium and check its SHA-256.

### Windows (10/11, x64)

Also needs the Visual Studio Build Tools with the C++ workload.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
```

The app is `dist\windows\PDFViewer\PDFViewer.exe`. Keep `pdfium.dll` next to it.
It is not signed, so Windows may warn when it is started on another PC.

### macOS (13 or newer)

Also needs the Xcode Command Line Tools (`xcode-select --install`).

```sh
bash scripts/build-mac.sh              # for this Mac's processor
bash scripts/build-mac.sh --universal  # Apple Silicon and Intel in one app
```

The app is `dist/mac/PDFViewer.app`. A Mac app can only be built on a Mac. Without
one, use GitHub: `.github/workflows/build.yml` builds both versions on every push and
attaches them to the workflow run. Pushing a tag such as `v0.1.0`, equal to the version in
`Cargo.toml`, also publishes them as a release.

The app is not signed with an Apple Developer ID, so macOS warns when it is opened
on a Mac other than the one that built it. `scripts/build-mac.sh` explains the fix.

### While developing

```sh
bash scripts/fetch-pdfium.sh   # Windows: powershell -ExecutionPolicy Bypass -File scripts\fetch-pdfium.ps1
cargo run
cargo test --workspace
python scripts/make-licenses.py   # after changing dependencies
```

Tests that need fonts for Chinese, Japanese or Korean print `SKIPPED` where none are
installed (`cargo test -- --nocapture` shows it).

## Layout

| Path | Contents |
|---|---|
| `src/` | The app: window, tools, undo history |
| `crates/pdf-core/` | Edits the PDF file structure, using `lopdf` |
| `crates/pdf-render/` | Draws pages, reads text and searches, using PDFium |
| `crates/pdf-print/` | Prints with the system's print window |
| `scripts/` | Build scripts, PDFium download, icon generator |
| `assets/` | App icon, licences of the Rust libraries |
| `vendor/pdfium/` | Downloaded PDFium (not kept in version control) |

## Limits

- Text is edited line by line. Words do not flow on to the next line, so a longer line can
  run past the margin. Underlines and boxes drawn around text do not move with it. Text in
  scans, from right to left, or in some special fonts cannot be changed; the app says so.
  If the document's font lacks a letter and is not installed, a similar font is used.
- No text recognition (OCR) for scanned pages.
- **No redaction.** Drawing a filled box over text hides it from view, but the text is
  still in the file and can be copied out.
- Signatures are drawings, not certificate-based digital signatures. Editing a
  digitally signed PDF invalidates its signature.
- Saving a password-protected file removes the password from the saved copy. The app
  says so first.
- Text boxes and form fields cannot hold scripts that need shaping or run from right to
  left, such as Arabic, Hebrew, Hindi or Thai, or colour emoji. Comments can hold any
  text. Chinese, Japanese and Korean need a font on the computer that allows embedding;
  current Windows and macOS include some.
- On Windows the print window shows no preview, and pages are printed as pictures at up to
  300 dots per inch.
- The Mac version has not been tested on a real Mac yet.

## Licences

PDFium comes from [bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries).
Its licence and those of its components are included with the built app, as are the
licences of the Rust libraries (`assets/rust-libraries.txt`).
