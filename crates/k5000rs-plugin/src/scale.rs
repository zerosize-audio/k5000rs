//! Scalable 1280 × 960 design grid & bottom-right aspect-locked resize grip (matching Bluebox).

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

use nih_plug_egui::egui::{self, Color32, CursorIcon, Id, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use nih_plug_egui::EguiState;

use crate::params::DESIGN_SIZE;

pub const MIN_SCALE: f32 = 0.5;
pub const MAX_SCALE: f32 = 1.6;
pub const DEFAULT_SCALE: f32 = 0.625; // 800 × 600 (matching Bluebox)
const GRIP: f32 = 22.0;

#[must_use]
pub fn size_for(scale: f32) -> (u32, u32) {
    let s = scale.clamp(MIN_SCALE, MAX_SCALE);
    (
        (DESIGN_SIZE.0 as f32 * s).round() as u32,
        (DESIGN_SIZE.1 as f32 * s).round() as u32,
    )
}

#[must_use]
pub fn fit(window: (u32, u32)) -> f32 {
    let sx = window.0 as f32 / DESIGN_SIZE.0 as f32;
    let sy = window.1 as f32 / DESIGN_SIZE.1 as f32;
    sx.min(sy).max(0.1)
}

pub fn apply_zoom(ctx: &egui::Context, state: &EguiState) {
    let zoom = fit(state.size());
    if (ctx.zoom_factor() - zoom).abs() > 1e-4 {
        ctx.options_mut(|o| o.zoom_factor = zoom);
        ctx.request_discard("window scale changed");
    }
}

pub fn configure(ctx: &egui::Context) {
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}

fn pass_zoom(ctx: &egui::Context) -> f32 {
    let native = ctx.native_pixels_per_point().unwrap_or(1.0);
    (ctx.pixels_per_point() / native).max(0.1)
}

/// Draw the subtle 3-stroke diagonal resize grip in the bottom-right corner (crisp dark ink on silver).
pub fn grip(ui: &mut Ui, state: &EguiState) {
    let w = DESIGN_SIZE.0 as f32;
    let h = DESIGN_SIZE.1 as f32;
    let rect = Rect::from_min_size(Pos2::new(w - GRIP, h - GRIP), Vec2::splat(GRIP));
    let id = Id::new("k5000rs_resize_grip");
    let r = ui.interact(rect, id, Sense::click_and_drag());

    let color = if r.hovered() || r.dragged() {
        Color32::from_rgba_unmultiplied(0x10, 0x12, 0x16, 0xCC)
    } else {
        Color32::from_rgba_unmultiplied(0x10, 0x12, 0x16, 0x60)
    };
    let stroke = Stroke::new(1.1_f32, color);
    let corner = Pos2::new(w - 14.0, h - 14.0);
    for d in [4.0_f32, 8.0, 12.0] {
        ui.painter().line_segment(
            [
                Pos2::new(corner.x - d, corner.y),
                Pos2::new(corner.x, corner.y - d),
            ],
            stroke,
        );
    }

    if r.hovered() || r.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
    }
    if r.double_clicked() {
        state.set_requested_size(size_for(DEFAULT_SCALE));
        return;
    }
    if r.dragged() {
        if let Some(pos) = ui.ctx().pointer_latest_pos() {
            let zoom = pass_zoom(ui.ctx());
            let px = pos.x * zoom;
            let py = pos.y * zoom;
            let s = (px / w).max(py / h).clamp(MIN_SCALE, MAX_SCALE);
            state.set_requested_size(size_for(s));
        }
    }
}
