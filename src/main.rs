#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod bars;
mod canvas;
mod dialogs;
mod doc;
mod icons;
mod import;
mod live;
mod logic;
#[cfg(target_os = "macos")]
mod mac_open;
mod panels;
mod printing;
mod session;
mod settings;
#[cfg(test)]
mod tests;
mod theme;
mod tools;

use eframe::egui;
use std::path::PathBuf;

/// Where the PDFium library may be, best place first.
fn pdfium_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![];
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
        dirs.push(dir.join("../Frameworks"));
        dirs.insert(0, dir);
    }
    if cfg!(any(debug_assertions, test)) {
        let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor/pdfium");
        let platforms: &[&str] = if cfg!(windows) {
            if cfg!(target_arch = "aarch64") { &["win-arm64"] } else { &["win-x64"] }
        } else if cfg!(target_os = "macos") {
            if cfg!(target_arch = "aarch64") { &["mac-univ", "mac-arm64"] } else { &["mac-univ", "mac-x64"] }
        } else {
            &["linux-x64"]
        };
        dirs.extend(platforms.iter().flat_map(|p| ["bin", "lib"].map(|sub| vendor.join(p).join(sub))));
    }
    dirs
}

/// Shown when the display library is missing, instead of silently not starting.
struct StartupError(String);

impl eframe::App for StartupError {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(12.0);
            ui.heading(format!("{} could not start", app::APP_NAME));
            ui.add_space(8.0);
            ui.label("The PDFium library that displays pages is missing or cannot be loaded. Reinstall the app, or put the library next to the program file.");
            ui.add_space(8.0);
            ui.weak(&self.0);
            ui.add_space(12.0);
            if ui.button("Close").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
}

fn main() -> eframe::Result {
    let file = std::env::args_os().skip(1).map(PathBuf::from).find(|a| !a.to_string_lossy().starts_with("-psn"));
    let ready = pdf_render::init(&pdfium_dirs());
    let size = if ready.is_ok() { [1280.0, 860.0] } else { [560.0, 260.0] };
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(app::APP_NAME)
            .with_app_id("PDFViewer")
            .with_inner_size(size)
            .with_min_inner_size([520.0, 240.0])
            .with_drag_and_drop(true)
            .with_icon(icon),
        system_font_fallback: false, // see theme::system_fonts
        ..Default::default()
    };
    let create: eframe::AppCreator<'static> =
        Box::new(move |cc| {
            #[cfg(target_os = "macos")]
            mac_open::wake_with(&cc.egui_ctx);
            theme::system_fonts(&cc.egui_ctx);
            Ok(match ready {
                Err(e) => Box::new(StartupError(format!("{e:#}"))) as Box<dyn eframe::App>,
                Ok(()) => {
                    let mut app = app::App::new(&cc.egui_ctx, file, settings::Settings::load());
                    app.settings.temporary = std::env::var_os("PDFVIEWER_SCREENSHOT").is_some();
                    if let Some(path) = std::env::var_os("PDFVIEWER_SCREENSHOT") {
                        app.shot = Some(app::Shot {
                            path: path.into(),
                            quiet_frames: 0,
                            taken: false,
                            #[cfg(debug_assertions)]
                            stage: true,
                        });
                    }
                    Box::new(app)
                }
            })
        });
    run(options, create)
}

#[cfg(not(target_os = "macos"))]
fn run(options: eframe::NativeOptions, create: eframe::AppCreator<'static>) -> eframe::Result {
    eframe::run_native(app::APP_NAME, options, create)
}

/// Builds the event loop here so that files opened from Finder can be received.
#[cfg(target_os = "macos")]
fn run(options: eframe::NativeOptions, create: eframe::AppCreator<'static>) -> eframe::Result {
    let events = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event().build()?;
    mac_open::install();
    let mut app = eframe::create_native(app::APP_NAME, options, create, &events);
    events.run_app(&mut app)?;
    Ok(())
}
