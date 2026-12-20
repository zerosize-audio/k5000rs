//! Scalable 1280 × 960 design grid & bottom-right aspect-locked resize grip via `zerosize-ui`.

use nih_plug_egui::egui::{self, Ui};
use nih_plug_egui::EguiState;

use crate::params::DESIGN_SIZE;

pub const DEFAULT_SCALE: f32 = 0.625; // 800 × 600 default window size

#[must_use]
pub fn size_for(scale: f32) -> (u32, u32) {
    zerosize_ui::window::scaled_size(DESIGN_SIZE, scale)
}

pub fn apply_zoom(ctx: &egui::Context, state: &EguiState) {
    zerosize_ui::window::apply_zoom(ctx, state.size(), DESIGN_SIZE);
}

pub fn configure(ctx: &egui::Context) {
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}

/// Draw the `zerosize-ui` corner resize grip and request updated window sizes from the host.
pub fn grip(ui: &mut Ui, state: &EguiState) {
    let ev = zerosize_ui::window::resize_grip(ui, state.size(), DESIGN_SIZE, DEFAULT_SCALE);
    if let Some(req) = ev.request {
        state.set_requested_size(req);
    }
}
