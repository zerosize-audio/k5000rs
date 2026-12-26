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

#[cfg(test)]
mod tests {
    use super::*;
    use nih_plug_egui::egui::{
        pos2, CentralPanel, Event, Frame, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2,
    };
    use nih_plug_egui::{restated_pointer, PointerHold};

    /// The grip in a window whose host grants every size, fed the way egui-baseview's
    /// `EguiWindow` feeds egui.
    struct Window {
        ctx: egui::Context,
        size: (u32, u32),
        pointer: Pos2,
        pointer_zoom: f32,
    }

    impl Window {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                size: size_for(DEFAULT_SCALE),
                pointer: Pos2::ZERO,
                pointer_zoom: 1.0,
            }
        }

        fn move_to(&mut self, native: Pos2) -> Event {
            self.pointer = native;
            self.pointer_zoom = self.ctx.zoom_factor();
            Event::PointerMoved(native / self.pointer_zoom)
        }

        fn frame(&mut self, mut events: Vec<Event>) {
            let zoom = self.ctx.zoom_factor();
            if let Some(pos) = restated_pointer(Some(self.pointer), self.pointer_zoom, zoom) {
                self.pointer_zoom = zoom;
                events.push(Event::PointerMoved(pos));
            }
            let window = Vec2::new(self.size.0 as f32, self.size.1 as f32);
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, window / zoom)),
                events,
                ..RawInput::default()
            };
            let viewport = input.viewports.entry(input.viewport_id).or_default();
            viewport.native_pixels_per_point = Some(1.0);
            self.ctx.begin_pass(input);
            let state = EguiState::from_size(self.size.0, self.size.1);
            apply_zoom(&self.ctx, &state);
            CentralPanel::default()
                .frame(Frame::NONE)
                .show(&self.ctx, |ui| {
                    let (now, default) = (self.size, DEFAULT_SCALE);
                    let ev = zerosize_ui::window::resize_grip(ui, now, DESIGN_SIZE, default);
                    self.size = ev.request.unwrap_or(now);
                });
            let _ = self.ctx.end_pass();
        }
    }

    #[test]
    fn a_grip_held_still_stays_at_the_size_it_was_dragged_to() {
        let mut window = Window::new();
        window.frame(vec![]);
        let grip = pos2(796.0, 596.0);
        let moved = window.move_to(grip);
        window.frame(vec![moved]);
        let press = Event::PointerButton {
            pos: grip / window.ctx.zoom_factor(),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        window.frame(vec![press]);
        // Outward, past the window's old edge; then the mouse rests with the button down.
        let moved = window.move_to(pos2(960.0, 720.0));
        window.frame(vec![moved]);
        for _ in 0..20 {
            window.frame(vec![]);
            assert_eq!(window.size, (960, 720));
        }
    }

    #[test]
    fn a_drag_out_of_the_window_keeps_its_pointer_until_the_last_release() {
        let mut hold = PointerHold::default();
        assert!(hold.cursor_left(), "no button held: the pointer is gone");

        hold.pressed();
        hold.pressed();
        assert!(!hold.cursor_left(), "the drag goes on outside the window");
        assert!(!hold.released(), "a button is still held");
        assert!(hold.released(), "released outside: gone now");
        assert!(!hold.released(), "a stray release changes nothing");

        hold.pressed();
        assert!(!hold.cursor_left());
        hold.entered();
        assert!(!hold.released(), "back inside: the pointer stays");
    }
}
