//! Scalable 1280 × 960 design grid & bottom-right aspect-locked resize grip via `zerosize-ui`.

use nih_plug_egui::egui::{self, Ui};
use nih_plug_egui::EguiState;

use crate::params::DESIGN_SIZE;

pub const DEFAULT_SCALE: f32 = 0.625; // 800 × 600 default window size

#[must_use]
pub fn size_for(scale: f32) -> (u32, u32) {
    zerosize_ui::window::scaled_size(DESIGN_SIZE, scale)
}

/// Zoom the design to fill the window. First in every pass.
pub fn apply_zoom(ctx: &egui::Context, state: &EguiState) {
    zerosize_ui::window::apply_zoom(ctx, state.size(), DESIGN_SIZE);
}

/// Draw the `zerosize-ui` corner resize grip and request updated window sizes from the host.
pub fn grip(ui: &mut Ui, state: &EguiState) {
    if let Some(size) = grip_request(ui, state.size()) {
        state.set_requested_size(size);
    }
}

/// The window size the grip asks for this frame.
fn grip_request(ui: &mut Ui, window: (u32, u32)) -> Option<(u32, u32)> {
    zerosize_ui::window::resize_grip(ui, window, DESIGN_SIZE, DEFAULT_SCALE).request
}

#[cfg(test)]
mod tests {
    use super::*;
    use nih_plug_egui::egui::{
        pos2, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, ViewportCommand,
    };

    /// The adapter in a window whose host grants every size, fed the way egui-baseview's
    /// `EguiWindow` and nih_plug_egui's editor feed egui.
    struct Window {
        ctx: egui::Context,
        /// The window, in logical points.
        size: (u32, u32),
        /// The display's pixels per logical point.
        native: f32,
        /// The size the grip asked the host for.
        requested: Option<(u32, u32)>,
        /// Screen size in points and pixels per point of the last pass.
        last: (Vec2, f32),
        events: Vec<Event>,
    }

    impl Window {
        fn new(native: f32) -> Self {
            let mut window = Self {
                ctx: egui::Context::default(),
                size: size_for(DEFAULT_SCALE),
                native,
                requested: None,
                last: (Vec2::ZERO, 0.0),
                events: Vec::new(),
            };
            window.frame();
            window
        }

        fn point(&self, logical: Pos2) -> Pos2 {
            logical / self.ctx.zoom_factor()
        }

        fn move_to(&mut self, logical: Pos2) {
            let pos = self.point(logical);
            self.events.push(Event::PointerMoved(pos));
        }

        fn button(&mut self, logical: Pos2, pressed: bool) {
            let pos = self.point(logical);
            self.events.push(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }

        fn frame(&mut self) {
            let logical = Vec2::new(self.size.0 as f32, self.size.1 as f32);
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    logical / self.ctx.zoom_factor(),
                )),
                events: std::mem::take(&mut self.events),
                ..RawInput::default()
            };
            let viewport = input.viewports.entry(input.viewport_id).or_default();
            viewport.native_pixels_per_point = Some(self.native);
            let (size, requested, last) = (&mut self.size, &mut self.requested, &mut self.last);
            let output = self.ctx.run_ui(input, |ui| {
                if let Some(granted) = requested.take() {
                    let zoomed =
                        Vec2::new(granted.0 as f32, granted.1 as f32) / ui.ctx().zoom_factor();
                    ui.ctx()
                        .send_viewport_cmd(ViewportCommand::InnerSize(zoomed));
                    *size = granted;
                }
                apply_zoom(ui.ctx(), &EguiState::from_size(size.0, size.1));
                *last = (ui.ctx().viewport_rect().size(), ui.ctx().pixels_per_point());
                if let Some(wanted) = grip_request(ui, *size) {
                    *requested = Some(wanted);
                }
            });
            let inner = output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .rev()
                .find_map(|command| match command {
                    ViewportCommand::InnerSize(size) => Some(*size * self.ctx.zoom_factor()),
                    _ => None,
                });
            output.drop_without_applying_deltas();
            if let Some(inner) = inner {
                self.size = (inner.x.round() as u32, inner.y.round() as u32);
            }
        }

        /// The last pass laid the design out to fill the window.
        #[track_caller]
        fn assert_fills(&self, size: (u32, u32)) {
            assert_eq!(self.size, size);
            let (points, ppp) = self.last;
            let design = Vec2::new(DESIGN_SIZE.0 as f32, DESIGN_SIZE.1 as f32);
            assert!(
                (points - design).abs().max_elem() < 1.0,
                "{points:?} points"
            );
            let pixels = Vec2::new(size.0 as f32, size.1 as f32) * self.native;
            assert!((points * ppp - pixels).abs().max_elem() < 1.0, "{ppp} ppp");
        }
    }

    #[test]
    fn the_grip_resizes_both_ways_in_the_same_frame_and_a_held_drag_leaves_the_window() {
        for native in [1.0, 2.0] {
            let mut window = Window::new(native);
            window.assert_fills((800, 600));
            let grip = pos2(796.0, 596.0);
            window.move_to(grip);
            window.frame();
            window.button(grip, true);
            window.frame();
            // Larger, past the window's edge, then smaller. The pointer keeps its 4 points.
            for size in [
                (960, 720),
                (1280, 960),
                (1600, 1200),
                (1024, 768),
                (800, 600),
            ] {
                window.events.push(Event::PointerGone);
                window.move_to(pos2(size.0 as f32 - 4.0, size.1 as f32 - 4.0));
                window.frame();
                // The host answers in the next frame, and then the mouse rests.
                for _ in 0..5 {
                    window.frame();
                    window.assert_fills(size);
                }
            }
            // Released outside the window.
            window.events.push(Event::PointerGone);
            window.button(pos2(900.0, 700.0), false);
            window.frame();
            window.move_to(pos2(400.0, 300.0));
            window.frame();
            window.frame();
            assert!(!window.ctx.input(|i| i.pointer.any_down()));
            window.assert_fills(window.size);
            let released_at = window.size;
            window.move_to(pos2(500.0, 400.0));
            window.frame();
            window.frame();
            window.assert_fills(released_at);
        }
    }

    #[test]
    fn a_window_opens_at_its_saved_size_and_stays_there() {
        for native in [1.0, 2.0] {
            for scale in [0.6, DEFAULT_SCALE, 1.0, 1.5] {
                let mut window = Window::new(native);
                window.size = size_for(scale);
                for _ in 0..20 {
                    window.frame();
                    window.assert_fills(size_for(scale));
                }
            }
        }
    }
}
