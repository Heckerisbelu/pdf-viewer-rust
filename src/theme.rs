use crate::settings::Theme;
use eframe::egui::{self, Color32, CornerRadius, Stroke, ThemePreference, Visuals};

pub fn install(ctx: &egui::Context, theme: Theme) {
    ctx.set_theme(match theme {
        Theme::System => ThemePreference::System,
        Theme::Light => ThemePreference::Light,
        Theme::Dark => ThemePreference::Dark,
    });
    ctx.set_visuals_of(egui::Theme::Light, visuals(false));
    ctx.set_visuals_of(egui::Theme::Dark, visuals(true));
    ctx.all_styles_mut(|s| {
        s.interaction.selectable_labels = false;
        // Shading the edge of the view would tint the page itself.
        s.spacing.scroll.fade.strength = 0.0;
        // The spring works with last frame's content size, so it pulls back jumps made
        // together with a zoom or an added page.
        s.spacing.scroll.kinetic.rubber_band = false;
        s.spacing.button_padding = egui::vec2(9.0, 5.0);
        s.spacing.item_spacing = egui::vec2(7.0, 6.0);
    });
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}

/// Fonts of the system for characters that the built-in ones lack. The same Chinese character
/// has Chinese, Japanese and Korean fonts. If the system's language does not decide, a
/// Simplified Chinese one is used throughout; asking for each character mixes them.
pub fn system_fonts(ctx: &egui::Context) {
    let mut provider = egui_system_font_provider::SystemFontProvider::new();
    let locale = sys_locale::get_locale().unwrap_or_default();
    if !["zh", "ja", "ko"].iter().any(|l| locale.starts_with(l)) {
        provider = provider.with_locale(Some("zh-Hans"));
    }
    ctx.add_font_provider(std::sync::Arc::new(provider));
}

/// The window library changes the title bar in a way that the active window ignores on
/// Windows 11, which leaves white text on a pale bar.
#[cfg(windows)]
pub fn title_bar(window: &impl raw_window_handle::HasWindowHandle, dark: bool) {
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(window: isize, attribute: u32, value: *const i32, size: u32) -> i32;
    }
    const USE_IMMERSIVE_DARK_MODE: u32 = 20;
    if let Some(window) = window_id(window) {
        let value = i32::from(dark);
        // Safety: the handle is that of our open window, the value is a 4 byte BOOL.
        unsafe { DwmSetWindowAttribute(window, USE_IMMERSIVE_DARK_MODE, &value, 4) };
    }
}

/// The system's handle of our window.
#[cfg(windows)]
pub fn window_id(window: &impl raw_window_handle::HasWindowHandle) -> Option<isize> {
    match window.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

fn visuals(dark: bool) -> Visuals {
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    if dark {
        v.panel_fill = Color32::from_rgb(34, 37, 43);
        v.window_fill = Color32::from_rgb(40, 43, 50);
        v.selection.bg_fill = Color32::from_rgb(15, 98, 104);
        v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(214, 250, 247));
        v.hyperlink_color = Color32::from_rgb(94, 210, 205);
        v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(205);
        v.widgets.inactive.fg_stroke.color = Color32::from_gray(215);
    } else {
        v.panel_fill = Color32::from_rgb(242, 244, 246);
        v.window_fill = Color32::WHITE;
        v.selection.bg_fill = Color32::from_rgb(190, 232, 229);
        v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(6, 78, 84));
        v.hyperlink_color = Color32::from_rgb(13, 116, 122);
        v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(45);
        v.widgets.inactive.fg_stroke.color = Color32::from_gray(45);
    }
    v.window_corner_radius = CornerRadius::same(10);
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = CornerRadius::same(5);
    }
    v
}

pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style()).inner_margin(20)
}

/// Main accent, for primary buttons and selection outlines.
pub fn accent(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(45, 170, 168) } else { Color32::from_rgb(13, 116, 122) }
}

pub fn canvas_bg(dark: bool) -> Color32 {
    if dark { Color32::from_rgb(24, 26, 30) } else { Color32::from_rgb(222, 226, 231) }
}

pub fn primary(ui: &egui::Ui, text: &str) -> egui::Button<'static> {
    let fill = if ui.visuals().dark_mode { Color32::from_rgb(18, 122, 126) } else { accent(false) };
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(fill)
}
