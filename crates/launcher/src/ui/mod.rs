/// Global visual scale for the launcher UI (80% of the 750x474 reference).
/// Every UI module routes geometry/typography through [`px`], so scaling this
/// single constant scales each menu's window proportionally.
pub(crate) const UI_SCALE: f32 = 0.8;

/// Scaled pixel helper used by the GPUI surfaces. Keeping geometry in the
/// reference coordinate space and scaling only at the GPUI boundary lets
/// layout math stay independent of the display scale.
pub(crate) fn px(value: f32) -> gpui::Pixels {
    gpui::px(value * UI_SCALE)
}

mod keycaps;
mod launcher;
mod preview_image;
mod row_meta;
mod search_input;
mod service_backend;
mod service_preview;
mod state;
mod terminal_view;
mod theme;

pub use launcher::{
    Launcher, LauncherOptions, WebPreviewOptions, open_launcher, open_service_launcher,
};
