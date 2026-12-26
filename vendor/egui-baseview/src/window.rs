use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use baseview::{
    Event, EventStatus, PhySize, Window, WindowHandle, WindowHandler, WindowOpenOptions,
    WindowScalePolicy,
};
use copypasta::ClipboardProvider;
use egui::{pos2, vec2, Pos2, Rect, Rgba, ViewportCommand};
use keyboard_types::Modifiers;
use raw_window_handle::HasRawWindowHandle;

use crate::{renderer::Renderer, GraphicsConfig};

/// Shared bridge allowing host plugin wrappers (e.g. VST3 `IPlugView::onKeyDown`) to query
/// whether egui currently wants keyboard input and inject translated keyboard events when a host
/// intercepts keys before the native view receives them.
#[derive(Default)]
pub struct KeyboardBridge {
    wants_keyboard: AtomicBool,
    events: Mutex<Vec<egui::Event>>,
    last_push: Mutex<Option<Instant>>,
}

impl KeyboardBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn wants_keyboard(&self) -> bool {
        self.wants_keyboard.load(Ordering::Acquire)
    }

    pub(crate) fn set_wants_keyboard(&self, wants: bool) {
        self.wants_keyboard.store(wants, Ordering::Release);
    }

    pub fn push_events(&self, mut new_events: Vec<egui::Event>) {
        if new_events.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.events.lock() {
            guard.append(&mut new_events);
        }
        if let Ok(mut ts) = self.last_push.lock() {
            *ts = Some(Instant::now());
        }
    }

    pub(crate) fn pushed_within(&self, window: Duration) -> bool {
        self.last_push
            .lock()
            .ok()
            .and_then(|ts| *ts)
            .is_some_and(|t| t.elapsed() < window)
    }

    pub(crate) fn drain(&self, out: &mut Vec<egui::Event>) -> bool {
        if let Ok(mut guard) = self.events.lock() {
            if guard.is_empty() {
                return false;
            }
            out.append(&mut guard);
            true
        } else {
            false
        }
    }
}

pub struct Queue<'a> {
    bg_color: &'a mut Rgba,
    close_requested: &'a mut bool,
    physical_size: &'a mut PhySize,
}

impl<'a> Queue<'a> {
    pub(crate) fn new(
        bg_color: &'a mut Rgba,
        close_requested: &'a mut bool,
        physical_size: &'a mut PhySize,
    ) -> Self {
        Self {
            bg_color,
            //renderer,
            //repaint_requested,
            close_requested,
            physical_size,
        }
    }

    /// Set the background color.
    pub fn bg_color(&mut self, bg_color: Rgba) {
        *self.bg_color = bg_color;
    }

    /// Set size of the window.
    pub fn resize(&mut self, physical_size: PhySize) {
        *self.physical_size = physical_size;
    }

    /// Close the window.
    pub fn close_window(&mut self) {
        *self.close_requested = true;
    }
}

struct OpenSettings {
    scale_policy: WindowScalePolicy,
    logical_width: f64,
    logical_height: f64,
    title: String,
}

impl OpenSettings {
    fn new(settings: &WindowOpenOptions) -> Self {
        // WindowScalePolicy does not implement copy/clone.
        let scale_policy = match &settings.scale {
            WindowScalePolicy::SystemScaleFactor => WindowScalePolicy::SystemScaleFactor,
            WindowScalePolicy::ScaleFactor(scale) => WindowScalePolicy::ScaleFactor(*scale),
        };

        Self {
            scale_policy,
            logical_width: settings.size.width,
            logical_height: settings.size.height,
            title: settings.title.clone(),
        }
    }
}

/// Handles an egui-baseview application
pub struct EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    user_state: Option<State>,
    user_update: U,

    egui_ctx: egui::Context,
    viewport_id: egui::ViewportId,
    start_time: Instant,
    egui_input: egui::RawInput,
    /// The pointer in native points (before any zoom), or `None` outside the window. Kept unzoomed:
    /// egui holds the position it was given, which goes stale when the zoom changes, so it is
    /// given again at the new zoom (see `on_frame`).
    pointer_pos_logical: Option<Pos2>,
    /// The zoom the pointer position last given to egui was expressed in.
    pointer_zoom: f32,
    /// Held buttons, so a drag keeps its pointer outside the window.
    pointer_hold: PointerHold,
    current_cursor_icon: baseview::MouseCursor,

    renderer: Renderer,

    clipboard_ctx: Option<copypasta::ClipboardContext>,

    physical_size: PhySize,
    scale_policy: WindowScalePolicy,
    pixels_per_point: f32,
    points_per_pixel: f32,
    bg_color: Rgba,
    close_requested: bool,
    repaint_after: Option<Instant>,
    keyboard_bridge: Option<Arc<KeyboardBridge>>,
    had_keyboard_input: bool,
}

impl<State, U> EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    fn new<B>(
        window: &mut baseview::Window<'_>,
        open_settings: OpenSettings,
        graphics_config: GraphicsConfig,
        keyboard_bridge: Option<Arc<KeyboardBridge>>,
        mut build: B,
        update: U,
        mut state: State,
    ) -> EguiWindow<State, U>
    where
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        let renderer = Renderer::new(window, graphics_config).unwrap_or_else(|err| {
            // TODO: better error log and not panicking, but that's gonna require baseview changes
            log::error!("oops! the gpu backend couldn't initialize! \n {err}");
            panic!("gpu backend failed to initialize: \n {err}")
        });
        let egui_ctx = egui::Context::default();

        // Assume scale for now until there is an event with a new one.
        let pixels_per_point = match open_settings.scale_policy {
            WindowScalePolicy::ScaleFactor(scale) => scale,
            WindowScalePolicy::SystemScaleFactor => 1.0,
        } as f32;
        let points_per_pixel = pixels_per_point.recip();

        let screen_rect = Rect::from_min_size(
            Pos2::new(0f32, 0f32),
            vec2(
                open_settings.logical_width as f32,
                open_settings.logical_height as f32,
            ),
        );

        let viewport_info = egui::ViewportInfo {
            parent: None,
            title: Some(open_settings.title),
            native_pixels_per_point: Some(pixels_per_point),
            focused: Some(true),
            inner_rect: Some(screen_rect),
            ..Default::default()
        };
        let viewport_id = egui::ViewportId::default();

        let mut egui_input = egui::RawInput {
            max_texture_side: Some(renderer.max_texture_side()),
            screen_rect: Some(screen_rect),
            ..Default::default()
        };
        let _ = egui_input.viewports.insert(viewport_id, viewport_info);

        let mut physical_size = PhySize {
            width: (open_settings.logical_width * pixels_per_point as f64).round() as u32,
            height: (open_settings.logical_height * pixels_per_point as f64).round() as u32,
        };

        let mut bg_color = Rgba::BLACK;
        let mut close_requested = false;
        let mut queue = Queue::new(&mut bg_color, &mut close_requested, &mut physical_size);
        (build)(&egui_ctx, &mut queue, &mut state);

        let clipboard_ctx = match copypasta::ClipboardContext::new() {
            Ok(clipboard_ctx) => Some(clipboard_ctx),
            Err(e) => {
                log::error!("Failed to initialize clipboard: {}", e);
                None
            }
        };

        let start_time = Instant::now();

        Self {
            user_state: Some(state),
            user_update: update,

            egui_ctx,
            viewport_id,
            start_time,
            egui_input,
            pointer_pos_logical: None,
            pointer_zoom: 1.0,
            pointer_hold: PointerHold::default(),
            current_cursor_icon: baseview::MouseCursor::Default,

            renderer,

            clipboard_ctx,

            physical_size,
            pixels_per_point,
            points_per_pixel,
            scale_policy: open_settings.scale_policy,
            bg_color,
            close_requested,
            repaint_after: Some(start_time),
            keyboard_bridge,
            had_keyboard_input: false,
        }
    }

    /// Open a new child window.
    ///
    /// * `parent` - The parent window.
    /// * `settings` - The settings of the window.
    /// * `state` - The initial state of your application.
    /// * `build` - Called once before the first frame. Allows you to do setup code and to
    /// call `ctx.set_fonts()`. Optional.
    /// * `update` - Called before each frame. Here you should update the state of your
    /// application and build the UI.
    pub fn open_parented<P, B>(
        parent: &P,
        settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        state: State,
        build: B,
        update: U,
    ) -> WindowHandle
    where
        P: HasRawWindowHandle,
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        Self::open_parented_with_bridge(parent, settings, graphics_config, None, state, build, update)
    }

    /// Open a new child window with an optional [`KeyboardBridge`] for host-forwarded key events.
    pub fn open_parented_with_bridge<P, B>(
        parent: &P,
        #[allow(unused_mut)] mut settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        keyboard_bridge: Option<Arc<KeyboardBridge>>,
        state: State,
        build: B,
        update: U,
    ) -> WindowHandle
    where
        P: HasRawWindowHandle,
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        #[cfg(feature = "opengl")]
        if settings.gl_config.is_none() {
            settings.gl_config = Some(Default::default());
        }

        let open_settings = OpenSettings::new(&settings);

        Window::open_parented(
            parent,
            settings,
            move |window: &mut baseview::Window<'_>| -> EguiWindow<State, U> {
                EguiWindow::new(
                    window,
                    open_settings,
                    graphics_config,
                    keyboard_bridge,
                    build,
                    update,
                    state,
                )
            },
        )
    }

    /// Open a new window that blocks the current thread until the window is destroyed.
    ///
    /// * `settings` - The settings of the window.
    /// * `state` - The initial state of your application.
    /// * `build` - Called once before the first frame. Allows you to do setup code and to
    /// call `ctx.set_fonts()`. Optional.
    /// * `update` - Called before each frame. Here you should update the state of your
    /// application and build the UI.
    pub fn open_blocking<B>(
        #[allow(unused_mut)] mut settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        state: State,
        build: B,
        update: U,
    ) where
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        #[cfg(feature = "opengl")]
        if settings.gl_config.is_none() {
            settings.gl_config = Some(Default::default());
        }

        let open_settings = OpenSettings::new(&settings);

        Window::open_blocking(
            settings,
            move |window: &mut baseview::Window<'_>| -> EguiWindow<State, U> {
                EguiWindow::new(window, open_settings, graphics_config, None, build, update, state)
            },
        )
    }

    /// egui's zoom factor: the UI's scale over the display's own.
    fn zoom(&self) -> f32 {
        self.egui_ctx.zoom_factor()
    }

    /// The pointer in egui points at the current zoom, or `None` outside the window.
    fn pointer_in_points(&mut self) -> Option<Pos2> {
        let native = self.pointer_pos_logical?;
        self.pointer_zoom = self.zoom();
        Some(native / self.pointer_zoom)
    }

    /// Update the pressed key modifiers when a mouse event has sent a new set of modifiers.
    fn update_modifiers(&mut self, modifiers: &Modifiers) {
        self.egui_input.modifiers.alt = !(*modifiers & Modifiers::ALT).is_empty();
        self.egui_input.modifiers.shift = !(*modifiers & Modifiers::SHIFT).is_empty();
        self.egui_input.modifiers.ctrl = !(*modifiers & Modifiers::CONTROL).is_empty();
        #[cfg(target_os = "macos")]
        {
            let cmd = !(*modifiers & Modifiers::META).is_empty();
            self.egui_input.modifiers.mac_cmd = cmd;
            self.egui_input.modifiers.command = cmd;
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.egui_input.modifiers.command = self.egui_input.modifiers.ctrl;
        }
    }
}

impl<State, U> WindowHandler for EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    fn on_frame(&mut self, window: &mut Window) {
        let Some(state) = &mut self.user_state else {
            return;
        };

        self.egui_input.time = Some(self.start_time.elapsed().as_secs_f64());
        // Drain any host-forwarded keyboard events (e.g. VST3 IPlugView::onKeyDown).
        if let Some(bridge) = &self.keyboard_bridge {
            if bridge.drain(&mut self.egui_input.events) {
                self.repaint_after = Some(Instant::now());
            }
        }
        // A pointer held still while the zoom changed (the resize grip) is given again in this
        // pass's points. egui would read the old position at the new zoom, and the window would
        // grow on every frame.
        let zoom = self.egui_ctx.zoom_factor();
        if let Some(pos) = restated_pointer(self.pointer_pos_logical, self.pointer_zoom, zoom) {
            self.pointer_zoom = zoom;
            self.egui_input.events.push(egui::Event::PointerMoved(pos));
        }
        // In zoomed points: egui lays out at native pixels per point times its zoom factor.
        self.egui_input.screen_rect = Some(calculate_screen_rect(
            self.physical_size,
            self.points_per_pixel / zoom,
        ));

        self.egui_ctx.begin_pass(self.egui_input.take());

        //let mut repaint_requested = false;
        let mut queue = Queue::new(
            &mut self.bg_color,
            &mut self.close_requested,
            &mut self.physical_size,
        );

        (self.user_update)(&self.egui_ctx, &mut queue, state);

        if self.close_requested {
            window.close();
        }

        // Prevent data from being allocated every frame by storing this
        // in a member field.
        let mut full_output = self.egui_ctx.end_pass();

        let Some(viewport_output) = full_output.viewport_output.get(&self.viewport_id) else {
            // The main window was closed by egui.
            window.close();
            return;
        };

        for command in viewport_output.commands.iter() {
            match command {
                ViewportCommand::Close => {
                    window.close();
                }
                ViewportCommand::InnerSize(size) => window.resize(baseview::Size {
                    width: size.x.max(1.0) as f64,
                    height: size.y.max(1.0) as f64,
                }),
                _ => {}
            }
        }

        let now = Instant::now();
        // Never drop `full_output.textures_delta` (e.g. font-atlas rebuilds on zoom changes or
        // newly rasterized glyphs): `egui` drains its delta queue inside `end_pass()`, so
        // skipping `renderer.render()` when `textures_delta` is non-empty would leave the GL
        // font atlas permanently out of sync with egui's glyph UVs.
        let has_texture_updates = !full_output.textures_delta.is_empty();
        let do_repaint_now = has_texture_updates
            || if let Some(t) = self.repaint_after {
                now >= t || viewport_output.repaint_delay.is_zero()
            } else {
                viewport_output.repaint_delay.is_zero()
            };
        self.repaint_after = next_repaint(
            self.repaint_after,
            do_repaint_now,
            now,
            viewport_output.repaint_delay,
        );

        if do_repaint_now {
            self.renderer.render(
                #[cfg(feature = "opengl")]
                window,
                self.bg_color,
                self.physical_size,
                full_output.pixels_per_point,
                &mut self.egui_ctx,
                &mut full_output,
            );
        }

        for command in full_output.platform_output.commands {
            match command {
                egui::OutputCommand::CopyText(text) => {
                    if let Some(clipboard_ctx) = &mut self.clipboard_ctx {
                        if let Err(err) = clipboard_ctx.set_contents(text) {
                            log::error!("Copy/Cut error: {}", err);
                        }
                    }
                }
                egui::OutputCommand::CopyImage(_) => {
                    log::warn!("Copying images is not supported in egui_baseview.");
                }
                egui::OutputCommand::OpenUrl(open_url) => {
                    if let Err(err) = open::that_detached(&open_url.url) {
                        log::error!("Open error: {}", err);
                    }
                }
            }
        }

        let cursor_icon =
            crate::translate::translate_cursor_icon(full_output.platform_output.cursor_icon);
        if self.current_cursor_icon != cursor_icon {
            self.current_cursor_icon = cursor_icon;

            // TODO: Set mouse cursor for MacOS once baseview supports it.
            #[cfg(not(target_os = "macos"))]
            window.set_mouse_cursor(cursor_icon);
        }

        let wants_kb =
            self.egui_ctx.wants_keyboard_input() || full_output.platform_output.ime.is_some();
        if let Some(bridge) = &self.keyboard_bridge {
            bridge.set_wants_keyboard(wants_kb);
        }

        // On macOS, baseview's mouseDown does not call makeFirstResponder, so clicking back into
        // an embedded plugin view inside a DAW (e.g. REAPER's FX chain) leaves the host view as
        // firstResponder and drops all keystrokes. Claim firstResponder whenever a text field
        // becomes active, and keep Windows' existing focus workaround as well.
        #[cfg(target_os = "macos")]
        if wants_kb && !self.had_keyboard_input {
            window.focus();
            if let Some(vp) = self.egui_input.viewports.get_mut(&self.viewport_id) {
                vp.focused = Some(true);
            }
        }
        #[cfg(all(target_os = "windows", feature = "windows_keyboard_workaround"))]
        if !full_output.platform_output.events.is_empty() || wants_kb {
            window.focus();
        }
        self.had_keyboard_input = wants_kb;
    }

    #[allow(unused_variables)]
    fn on_event(&mut self, window: &mut Window, event: Event) -> EventStatus {
        match &event {
            baseview::Event::Mouse(event) => match event {
                baseview::MouseEvent::CursorMoved {
                    position,
                    modifiers,
                } => {
                    self.update_modifiers(modifiers);

                    self.pointer_pos_logical = Some(pos2(position.x as f32, position.y as f32));
                    if let Some(pos) = self.pointer_in_points() {
                        self.egui_input.events.push(egui::Event::PointerMoved(pos));
                    }
                }
                baseview::MouseEvent::ButtonPressed { button, modifiers } => {
                    self.update_modifiers(modifiers);
                    self.pointer_hold.pressed();

                    // Ensure our embedded NSView reclaims firstResponder on click in macOS DAWs
                    // (e.g. REAPER FX chain), so text fields receive keyDown and show their caret.
                    #[cfg(target_os = "macos")]
                    if !window.has_focus() {
                        window.focus();
                        if let Some(vp) = self.egui_input.viewports.get_mut(&self.viewport_id) {
                            vp.focused = Some(true);
                        }
                        self.egui_input
                            .events
                            .push(egui::Event::WindowFocused(true));
                    }

                    if let Some(pos) = self.pointer_in_points() {
                        if let Some(button) = crate::translate::translate_mouse_button(*button) {
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button,
                                pressed: true,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                }
                baseview::MouseEvent::ButtonReleased { button, modifiers } => {
                    self.update_modifiers(modifiers);

                    if let Some(pos) = self.pointer_in_points() {
                        if let Some(button) = crate::translate::translate_mouse_button(*button) {
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button,
                                pressed: false,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                    if self.pointer_hold.released() {
                        self.pointer_pos_logical = None;
                        self.egui_input.events.push(egui::Event::PointerGone);
                    }
                }
                baseview::MouseEvent::WheelScrolled {
                    delta: scroll_delta,
                    modifiers,
                } => {
                    self.update_modifiers(modifiers);

                    #[allow(unused_mut)]
                    let (unit, mut delta) = match scroll_delta {
                        baseview::ScrollDelta::Lines { x, y } => {
                            (egui::MouseWheelUnit::Line, egui::vec2(*x, *y))
                        }

                        baseview::ScrollDelta::Pixels { x, y } => (
                            egui::MouseWheelUnit::Point,
                            egui::vec2(*x, *y) * self.points_per_pixel / self.zoom(),
                        ),
                    };

                    if cfg!(target_os = "macos") {
                        // This is still buggy in winit despite
                        // https://github.com/rust-windowing/winit/issues/1695 being closed
                        //
                        // TODO: See if this is an issue in baseview as well.
                        delta.x *= -1.0;
                    }

                    self.egui_input.events.push(egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers: self.egui_input.modifiers,
                    });
                }
                baseview::MouseEvent::CursorEntered => self.pointer_hold.entered(),
                baseview::MouseEvent::CursorLeft => {
                    if self.pointer_hold.cursor_left() {
                        self.pointer_pos_logical = None;
                        self.egui_input.events.push(egui::Event::PointerGone);
                    }
                }
                _ => {}
            },
            baseview::Event::Keyboard(event) => {
                use keyboard_types::Code;

                let pressed = event.state == keyboard_types::KeyState::Down;

                match event.code {
                    Code::ShiftLeft | Code::ShiftRight => self.egui_input.modifiers.shift = pressed,
                    Code::ControlLeft | Code::ControlRight => {
                        self.egui_input.modifiers.ctrl = pressed;

                        #[cfg(not(target_os = "macos"))]
                        {
                            self.egui_input.modifiers.command = pressed;
                        }
                    }
                    Code::AltLeft | Code::AltRight => self.egui_input.modifiers.alt = pressed,
                    Code::MetaLeft | Code::MetaRight => {
                        #[cfg(target_os = "macos")]
                        {
                            self.egui_input.modifiers.mac_cmd = pressed;
                            self.egui_input.modifiers.command = pressed;
                        }
                        // prevent `rustfmt` from breaking this
                    }
                    _ => (),
                }

                if !self.egui_ctx.wants_keyboard_input() {
                    // Let unhandled keys (e.g. Spacebar transport, DAW shortcuts) bubble up to
                    // the host window when no text field is focused.
                    return EventStatus::Ignored;
                }

                // If the host already delivered this key via VST3 IPlugView::onKeyDown within the
                // same event tick, avoid double-inserting the character.
                if self
                    .keyboard_bridge
                    .as_ref()
                    .is_some_and(|b| b.pushed_within(Duration::from_millis(8)))
                {
                    return EventStatus::Captured;
                }

                if let Some(key) = crate::translate::translate_virtual_key(&event.key) {
                    self.egui_input.events.push(egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: event.repeat,
                        modifiers: self.egui_input.modifiers,
                    });
                }

                if pressed {
                    // VirtualKeyCode::Paste etc in winit are broken/untrustworthy,
                    // so we detect these things manually:
                    //
                    // TODO: See if this is an issue in baseview as well.
                    if is_cut_command(self.egui_input.modifiers, event.code) {
                        self.egui_input.events.push(egui::Event::Cut);
                    } else if is_copy_command(self.egui_input.modifiers, event.code) {
                        self.egui_input.events.push(egui::Event::Copy);
                    } else if is_paste_command(self.egui_input.modifiers, event.code) {
                        if let Some(clipboard_ctx) = &mut self.clipboard_ctx {
                            match clipboard_ctx.get_contents() {
                                Ok(contents) => {
                                    self.egui_input.events.push(egui::Event::Text(contents))
                                }
                                Err(err) => {
                                    log::error!("Paste error: {}", err);
                                }
                            }
                        }
                    } else if let keyboard_types::Key::Character(written) = &event.key {
                        if !self.egui_input.modifiers.ctrl && !self.egui_input.modifiers.command {
                            self.egui_input
                                .events
                                .push(egui::Event::Text(written.clone()));
                        }
                    }
                }
                self.repaint_after = Some(Instant::now());
            }
            baseview::Event::Window(event) => match event {
                baseview::WindowEvent::Resized(window_info) => {
                    self.pixels_per_point = match self.scale_policy {
                        WindowScalePolicy::ScaleFactor(scale) => scale,
                        WindowScalePolicy::SystemScaleFactor => window_info.scale(),
                    } as f32;
                    self.points_per_pixel = self.pixels_per_point.recip();

                    self.physical_size = window_info.physical_size();

                    let screen_rect = calculate_screen_rect(
                        self.physical_size,
                        self.points_per_pixel / self.zoom(),
                    );

                    self.egui_input.screen_rect = Some(screen_rect);

                    let viewport_info = self
                        .egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap();
                    viewport_info.native_pixels_per_point = Some(self.pixels_per_point);
                    viewport_info.inner_rect = Some(screen_rect);

                    // Schedule to repaint on the next frame.
                    self.repaint_after = Some(Instant::now());
                }
                baseview::WindowEvent::Focused => {
                    self.egui_input
                        .events
                        .push(egui::Event::WindowFocused(true));
                    self.egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap()
                        .focused = Some(true);
                }
                baseview::WindowEvent::Unfocused => {
                    self.egui_input
                        .events
                        .push(egui::Event::WindowFocused(false));
                    self.egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap()
                        .focused = Some(false);
                }
                baseview::WindowEvent::WillClose => {}
            },
        }

        EventStatus::Captured
    }
}

/// Keeps the pointer while a drag leaves the window (from VXT). macOS reports the cursor leaving
/// even while a button is held, and egui takes `PointerGone` as the end of the pointer, so a resize
/// grip pulled outward stopped at once and a button released outside stayed down in egui. While
/// buttons are held the pointer is kept; it goes when the last one is released outside the window.
#[derive(Debug, Default)]
pub struct PointerHold {
    /// Mouse buttons down now.
    buttons: u8,
    /// The cursor left the window during the current hold and has not come back.
    left: bool,
}

impl PointerHold {
    pub fn pressed(&mut self) {
        self.buttons = self.buttons.saturating_add(1);
    }

    /// A button was released; `true` when the pointer is gone now (the last one came up outside).
    pub fn released(&mut self) -> bool {
        self.buttons = self.buttons.saturating_sub(1);
        let gone = self.buttons == 0 && self.left;
        if self.buttons == 0 {
            self.left = false;
        }
        gone
    }

    /// The cursor left the window; `true` when the pointer is gone now (no button held).
    pub fn cursor_left(&mut self) -> bool {
        self.left = self.buttons > 0;
        !self.left
    }

    pub fn entered(&mut self) {
        self.left = false;
    }
}

/// The `native` pointer position in points at `zoom`, when egui has to be given it again: it was
/// last given at another zoom, `reported_zoom`.
pub fn restated_pointer(native: Option<Pos2>, reported_zoom: f32, zoom: f32) -> Option<Pos2> {
    native
        .filter(|_| (reported_zoom - zoom).abs() > 1e-6)
        .map(|pos| pos / zoom)
}

/// When the next repaint is due, given the one already `pending` and the `delay` this pass asked
/// for. Counted from the last painted pass: every frame runs a pass that asks anew, so starting
/// over each time would keep moving the repaint out of reach, and an animation would stand still.
pub fn next_repaint(
    pending: Option<Instant>,
    painted: bool,
    now: Instant,
    delay: Duration,
) -> Option<Instant> {
    let asked = now.checked_add(delay);
    if painted {
        asked
    } else {
        pending.into_iter().chain(asked).min()
    }
}

fn is_cut_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyX)
        || (cfg!(target_os = "windows")
            && modifiers.shift
            && keycode == keyboard_types::Code::Delete)
}

fn is_copy_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyC)
        || (cfg!(target_os = "windows")
            && modifiers.ctrl
            && keycode == keyboard_types::Code::Insert)
}

fn is_paste_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyV)
        || (cfg!(target_os = "windows")
            && modifiers.shift
            && keycode == keyboard_types::Code::Insert)
}

/// Calculate screen rectangle in logical size.
fn calculate_screen_rect(physical_size: PhySize, points_per_pixel: f32) -> Rect {
    let logical_size = (
        physical_size.width as f32 * points_per_pixel,
        physical_size.height as f32 * points_per_pixel,
    );
    Rect::from_min_size(Pos2::new(0f32, 0f32), vec2(logical_size.0, logical_size.1))
}
