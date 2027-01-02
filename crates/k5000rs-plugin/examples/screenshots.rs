//! Headless OpenGL 3.2 Core screenshot renderer for `k5000rs`.
//!
//! Renders every single editor page (`home`, `programs`, `source`, `harmonics`, `formant`,
//! `filter`, `amp`, `mod`, `fx`, `rom`, `setup`) PLUS `onboarding` (first-launch OS prompt)
//! in an offscreen OpenGL 3.2 Core framebuffer (CGL on macOS; EGL without a window on Linux,
//! where Mesa's software renderer is enough) so both the 24-part 3D Kawai
//! K5000R architectural CAD wireframe AND the Silver & Black `egui` UI are captured pixel-for-pixel
//! as they appear in a DAW.
//!
//! Usage:
//!   K5000_FW_PATH=/path/to/STMATE.SYS cargo run --release -p k5000rs-plugin --example screenshots -- <out-dir>

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    eprintln!("screenshots example requires macOS (CGL) or Linux (EGL) offscreen OpenGL.");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod screenshots {
    use std::fs::File;
    use std::io::BufWriter;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use k5000rs_plugin::bg3d::SILVER_BG;
    use k5000rs_plugin::editor::snapshot::SnapshotGui;
    use k5000rs_plugin::editor::Page;
    use k5000rs_plugin::engine::{Engine, EngineStatus, MidiEvent, Shared};
    use k5000rs_plugin::os_files::RomMode;
    use k5000rs_plugin::params::{K5000Params, EDITOR_SIZE};
    use nih_plug_egui::egui::{self, ClippedPrimitive};
    use nih_plug_egui::egui_glow::{self, glow, glow::HasContext as _};

    const NATIVE_PPP: f32 = 2.0; // Retina 2x (1920x1440 output for crisp visual inspection)

    #[cfg(target_os = "macos")]
    mod context {
        use std::ffi::{c_char, c_int, c_void, CString};

        use super::glow;

        type CGLPixelFormatObj = *mut c_void;
        type CGLContextObj = *mut c_void;
        type CGLError = i32;

        const K_CGL_PFA_COLOR_SIZE: u32 = 8;
        const K_CGL_PFA_ALPHA_SIZE: u32 = 11;
        const K_CGL_PFA_DEPTH_SIZE: u32 = 12;
        const K_CGL_PFA_STENCIL_SIZE: u32 = 13;
        const K_CGL_PFA_ACCELERATED: u32 = 73;
        const K_CGL_PFA_ALLOW_OFFLINE_RENDERERS: u32 = 96;
        const K_CGL_PFA_OPENGL_PROFILE: u32 = 99;
        const K_CGL_OGLP_VERSION_3_2_CORE: u32 = 0x3200;

        #[link(name = "OpenGL", kind = "framework")]
        extern "C" {
            fn CGLChoosePixelFormat(
                attribs: *const u32,
                pix: *mut CGLPixelFormatObj,
                npix: *mut c_int,
            ) -> CGLError;
            fn CGLDestroyPixelFormat(pix: CGLPixelFormatObj) -> CGLError;
            fn CGLCreateContext(
                pix: CGLPixelFormatObj,
                share: CGLContextObj,
                ctx: *mut CGLContextObj,
            ) -> CGLError;
            fn CGLDestroyContext(ctx: CGLContextObj) -> CGLError;
            fn CGLSetCurrentContext(ctx: CGLContextObj) -> CGLError;
        }

        extern "C" {
            fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        }

        /// The current context, until it is dropped.
        pub struct Context(CGLContextObj);

        impl Context {
            /// Makes an OpenGL 3.2 core context, as the plugin's window has.
            pub fn new() -> (Self, glow::Context) {
                let attribs = [
                    K_CGL_PFA_OPENGL_PROFILE,
                    K_CGL_OGLP_VERSION_3_2_CORE,
                    K_CGL_PFA_COLOR_SIZE,
                    24,
                    K_CGL_PFA_ALPHA_SIZE,
                    8,
                    K_CGL_PFA_DEPTH_SIZE,
                    24,
                    K_CGL_PFA_STENCIL_SIZE,
                    8,
                    K_CGL_PFA_ACCELERATED,
                    K_CGL_PFA_ALLOW_OFFLINE_RENDERERS,
                    0,
                ];
                let mut pix: CGLPixelFormatObj = std::ptr::null_mut();
                let mut npix: c_int = 0;
                let err = unsafe { CGLChoosePixelFormat(attribs.as_ptr(), &mut pix, &mut npix) };
                assert!(
                    err == 0 && !pix.is_null(),
                    "CGLChoosePixelFormat failed: {err}"
                );

                let mut cgl_ctx: CGLContextObj = std::ptr::null_mut();
                let err = unsafe { CGLCreateContext(pix, std::ptr::null_mut(), &mut cgl_ctx) };
                unsafe {
                    CGLDestroyPixelFormat(pix);
                }
                assert!(
                    err == 0 && !cgl_ctx.is_null(),
                    "CGLCreateContext failed: {err}"
                );
                let err = unsafe { CGLSetCurrentContext(cgl_ctx) };
                assert!(err == 0, "CGLSetCurrentContext failed: {err}");

                let gl_lib_path =
                    CString::new("/System/Library/Frameworks/OpenGL.framework/OpenGL").unwrap();
                let handle = unsafe {
                    dlopen(gl_lib_path.as_ptr(), 1 /* RTLD_LAZY */)
                };
                assert!(!handle.is_null(), "dlopen OpenGL.framework failed");

                let gl = unsafe {
                    glow::Context::from_loader_function(|name| {
                        let c = CString::new(name).unwrap();
                        dlsym(handle, c.as_ptr()) as *const c_void
                    })
                };
                (Self(cgl_ctx), gl)
            }
        }

        impl Drop for Context {
            fn drop(&mut self) {
                unsafe {
                    CGLSetCurrentContext(std::ptr::null_mut());
                    CGLDestroyContext(self.0);
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    mod context {
        use khronos_egl as egl;

        use super::glow;

        /// `EGL_PLATFORM_SURFACELESS_MESA`: a display without a window system.
        const SURFACELESS: egl::Enum = 0x31DD;

        /// The current context, until it is dropped.
        pub struct Context {
            egl: egl::DynamicInstance<egl::EGL1_5>,
            display: egl::Display,
            surface: egl::Surface,
            context: egl::Context,
        }

        impl Context {
            /// Makes an OpenGL 3.2 core context, as the plugin's window has.
            pub fn new() -> (Self, glow::Context) {
                // SAFETY: the system's own library.
                let egl = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
                    .expect("libEGL 1.5");
                // SAFETY: this platform takes no native display.
                let display = unsafe {
                    egl.get_platform_display(SURFACELESS, egl::DEFAULT_DISPLAY, &[egl::ATTRIB_NONE])
                }
                .expect("Mesa's surfaceless EGL display");
                egl.initialize(display).expect("EGL initialised");
                let wanted = [
                    [egl::SURFACE_TYPE, egl::PBUFFER_BIT],
                    [egl::RENDERABLE_TYPE, egl::OPENGL_BIT],
                    [egl::RED_SIZE, 8],
                    [egl::GREEN_SIZE, 8],
                    [egl::BLUE_SIZE, 8],
                    [egl::ALPHA_SIZE, 8],
                ];
                let config = egl
                    .choose_first_config(display, &[wanted.as_flattened(), &[egl::NONE]].concat())
                    .expect("EGL configurations")
                    .expect("a fitting EGL configuration");
                // The pages are drawn into a framebuffer of their own.
                let surface = egl
                    .create_pbuffer_surface(
                        display,
                        config,
                        &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE],
                    )
                    .expect("an EGL surface");
                egl.bind_api(egl::OPENGL_API).expect("desktop OpenGL");
                let version = [
                    egl::CONTEXT_MAJOR_VERSION,
                    3,
                    egl::CONTEXT_MINOR_VERSION,
                    2,
                    egl::CONTEXT_OPENGL_PROFILE_MASK,
                    egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                    egl::NONE,
                ];
                let context = egl
                    .create_context(display, config, None, &version)
                    .expect("an OpenGL 3.2 core context");
                egl.make_current(display, Some(surface), Some(surface), Some(context))
                    .expect("the context is current");
                // SAFETY: the context is current.
                let gl = unsafe {
                    glow::Context::from_loader_function(|name| {
                        egl.get_proc_address(name)
                            .map_or(std::ptr::null(), |f| f as *const _)
                    })
                };
                let this = Self {
                    egl,
                    display,
                    surface,
                    context,
                };
                (this, gl)
            }
        }

        impl Drop for Context {
            fn drop(&mut self) {
                let _ = self.egl.make_current(self.display, None, None, None);
                let _ = self.egl.destroy_context(self.display, self.context);
                let _ = self.egl.destroy_surface(self.display, self.surface);
            }
        }
    }

    mod offscreen {
        use super::*;

        pub struct OffscreenGl {
            w: usize,
            h: usize,
            gl: Arc<glow::Context>,
            painter: egui_glow::Painter,
            fbo: glow::Framebuffer,
            color_tex: glow::Texture,
            depth_rbo: glow::Renderbuffer,
            /// Last, so that it outlives what it holds.
            _context: super::context::Context,
        }

        impl OffscreenGl {
            pub fn new(w: usize, h: usize) -> Self {
                let (context, gl) = super::context::Context::new();
                #[allow(clippy::arc_with_non_send_sync)]
                let gl = Arc::new(gl);

                // Create offscreen FBO with RGBA8 texture + DEPTH24_STENCIL8 renderbuffer
                let (fbo, color_tex, depth_rbo) = unsafe {
                    let fbo = gl.create_framebuffer().expect("create_framebuffer");
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));

                    let color_tex = gl.create_texture().expect("create_texture");
                    gl.bind_texture(glow::TEXTURE_2D, Some(color_tex));
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        w as i32,
                        h as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MIN_FILTER,
                        glow::LINEAR as i32,
                    );
                    gl.tex_parameter_i32(
                        glow::TEXTURE_2D,
                        glow::TEXTURE_MAG_FILTER,
                        glow::LINEAR as i32,
                    );
                    gl.framebuffer_texture_2d(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(color_tex),
                        0,
                    );

                    let depth_rbo = gl.create_renderbuffer().expect("create_renderbuffer");
                    gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth_rbo));
                    gl.renderbuffer_storage(
                        glow::RENDERBUFFER,
                        glow::DEPTH24_STENCIL8,
                        w as i32,
                        h as i32,
                    );
                    gl.framebuffer_renderbuffer(
                        glow::FRAMEBUFFER,
                        glow::DEPTH_STENCIL_ATTACHMENT,
                        glow::RENDERBUFFER,
                        Some(depth_rbo),
                    );

                    let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
                    assert_eq!(
                        status,
                        glow::FRAMEBUFFER_COMPLETE,
                        "FBO incomplete: 0x{status:x}"
                    );
                    (fbo, color_tex, depth_rbo)
                };

                let painter = egui_glow::Painter::new(gl.clone(), "", None, false)
                    .expect("egui_glow::Painter");

                Self {
                    w,
                    h,
                    gl,
                    painter,
                    fbo,
                    color_tex,
                    depth_rbo,
                    _context: context,
                }
            }

            pub fn paint_and_read(
                &mut self,
                prims: &[ClippedPrimitive],
                delta: &mut egui::TexturesDelta,
                ppp: f32,
            ) -> Vec<u8> {
                unsafe {
                    self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
                    self.gl.viewport(0, 0, self.w as i32, self.h as i32);
                    self.gl.disable(glow::SCISSOR_TEST);
                    self.gl
                        .clear_color(SILVER_BG[0], SILVER_BG[1], SILVER_BG[2], 1.0);
                    self.gl.clear_depth_f32(1.0);
                    self.gl.clear(
                        glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT | glow::STENCIL_BUFFER_BIT,
                    );
                }

                self.painter.paint_and_update_textures(
                    [self.w as u32, self.h as u32],
                    ppp,
                    prims,
                    delta,
                );

                // Re-bind FBO (in case anything touched bindings) and read pixels bottom-up -> top-down
                let mut raw = vec![0u8; self.w * self.h * 4];
                unsafe {
                    self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.fbo));
                    self.gl.finish();
                    self.gl.read_pixels(
                        0,
                        0,
                        self.w as i32,
                        self.h as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut raw)),
                    );
                }

                let row_bytes = self.w * 4;
                let mut flipped = vec![0u8; raw.len()];
                for y in 0..self.h {
                    let src = (self.h - 1 - y) * row_bytes;
                    let dst = y * row_bytes;
                    flipped[dst..dst + row_bytes].copy_from_slice(&raw[src..src + row_bytes]);
                }
                // Force opaque alpha for clean PNG viewing
                for px in flipped.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
                flipped
            }
        }

        impl Drop for OffscreenGl {
            fn drop(&mut self) {
                self.painter.destroy();
                unsafe {
                    self.gl.delete_framebuffer(self.fbo);
                    self.gl.delete_texture(self.color_tex);
                    self.gl.delete_renderbuffer(self.depth_rbo);
                }
            }
        }
    }

    fn save_png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
        let file = File::create(path).expect("create png");
        let mut enc = png::Encoder::new(BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer.write_image_data(rgba).expect("png write");
    }

    fn capture_page(
        gl: &mut offscreen::OffscreenGl,
        snap: &mut SnapshotGui,
        out_dir: &Path,
        filename: &str,
        time_s: f64,
    ) {
        // Run 3 warm-up frames so layout, font atlas & egui zoom settle completely
        let mut final_out = None;
        for i in 0..3 {
            let mut out = snap.run_frame(time_s + i as f64 * 0.016, NATIVE_PPP);
            let prims = snap.ctx().tessellate(out.shapes, out.pixels_per_point);
            if i == 2 {
                let rgba = gl.paint_and_read(&prims, &mut out.textures_delta, out.pixels_per_point);
                final_out = Some(rgba);
            } else {
                // Still upload textures/delta on warmup frames
                let _ = gl.paint_and_read(&prims, &mut out.textures_delta, out.pixels_per_point);
            }
        }
        let w = (EDITOR_SIZE.0 as f32 * NATIVE_PPP) as u32;
        let h = (EDITOR_SIZE.1 as f32 * NATIVE_PPP) as u32;
        let path = out_dir.join(filename);
        save_png(&path, w, h, final_out.as_ref().unwrap());
        println!("Saved {}", path.display());
    }

    pub fn main() {
        let out_dir = std::env::args()
            .nth(1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("screenshots"));
        std::fs::create_dir_all(&out_dir).expect("create out dir");

        let w = (EDITOR_SIZE.0 as f32 * NATIVE_PPP) as usize;
        let h = (EDITOR_SIZE.1 as f32 * NATIVE_PPP) as usize;
        let mut gl = offscreen::OffscreenGl::new(w, h);

        // 1. Capture first-launch OS onboarding prompt (NoFirmware state)
        {
            let params = Arc::new(K5000Params::new());
            let shared = Shared::new();
            shared
                .status
                .store(EngineStatus::NoFirmware as u8, Ordering::Release);
            let mut snap = SnapshotGui::new(params, shared);
            capture_page(&mut gl, &mut snap, &out_dir, "00_onboarding.png", 1.0);
        }

        // 2. Boot real FR30 OS v4.03 + CC0 1.0 Default ROM and render all 11 live tabs
        let fw_path = std::env::var("K5000_FW_PATH")
            .map(PathBuf::from)
            .expect("Set K5000_FW_PATH=/path/to/STMATE.SYS to render live plugin screenshots");

        // Import into the current HOME's data folder so SETUP displays a clean `~/Library/Application Support/k5000rs/STMATE.SYS` path
        let imported_fw =
            k5000rs_plugin::os_files::import_firmware_file(&fw_path).unwrap_or(fw_path);

        let params = Arc::new(K5000Params::new());
        {
            let mut s = params.settings.write().unwrap();
            s.firmware_path = Some(imported_fw);
            s.rom_mode = RomMode::Cc0Default;
            s.enable_fx = true;
        }
        let settings = params.settings.read().unwrap().clone();
        let shared = Shared::new();
        shared.offline.store(true, Ordering::Release);
        let mut engine = Engine::spawn(shared.clone(), settings);

        let deadline = Instant::now() + Duration::from_secs(10);
        while shared.status() != EngineStatus::Running {
            assert!(Instant::now() < deadline, "Engine boot timed out");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Trigger a live chord (C4 + E4 + G4) and feed 16384 real K5000W silicon frames into the analyzer ring!
        shared.analyzer.set_sample_rate(44_100.0);
        let cur = shared.consumed.load(Ordering::Relaxed);
        for &note in &[60u8, 64, 67] {
            let _ = engine.midi.push(MidiEvent {
                stamp: cur,
                data: [0x90, note, 108],
                len: 3,
            });
        }
        engine.wake();
        for _ in 0..16384 {
            loop {
                if let Ok((l, r)) = engine.audio.pop() {
                    shared.consumed.fetch_add(1, Ordering::Relaxed);
                    shared.analyzer.push(l, r);
                    break;
                }
                engine.wake();
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        let mut snap = SnapshotGui::new(params, shared.clone());
        snap.set_source(0);

        let only_slug = std::env::args().nth(2);
        let pages = [
            (Page::Home, "home.png"),
            (Page::Programs, "programs.png"),
            (Page::Source, "source.png"),
            (Page::Harmonics, "harmonics.png"),
            (Page::Formant, "formant.png"),
            (Page::Filter, "filter.png"),
            (Page::Amp, "amp.png"),
            (Page::Mod, "mod.png"),
            (Page::Fx, "fx.png"),
            (Page::Xmod, "xmod.png"),
            (Page::Analyzer, "analyzer.png"),
            (Page::Rom, "rom.png"),
            (Page::Setup, "setup.png"),
        ];

        for (idx, (page, name)) in pages.iter().enumerate() {
            if let Some(ref only) = only_slug {
                if page.slug() != only.as_str() {
                    continue;
                }
            }
            // Showcase an active K018 Additive source on Harmonics & Formant pages:
            // switch to A06 PowerEP (iconic electric piano harmonic & formant curves!) for Harmonics & Formant,
            // and keep A01 PowerK5K for the other tabs.
            if matches!(page, Page::Harmonics | Page::Formant) {
                shared.push_control(k5000rs_plugin::engine::Control::LoadBankAPatch(5));
                std::thread::sleep(Duration::from_millis(80));
                snap.set_source(0);
            } else {
                if idx == 5 {
                    shared.push_control(k5000rs_plugin::engine::Control::LoadBankAPatch(0));
                    std::thread::sleep(Duration::from_millis(80));
                }
                snap.set_source(0);
            }
            snap.set_page(*page);
            capture_page(&mut gl, &mut snap, &out_dir, name, 2.0 + idx as f64 * 0.5);
        }

        if only_slug.as_deref() == Some("entry") {
            snap.set_page(Page::Home);
            let p = nih_plug_egui::egui::pos2(261.0, 694.0); // E2 RESONANCE dial center
            let mut t = 10.0;
            let frames: Vec<Vec<nih_plug_egui::egui::Event>> = vec![
                vec![],
                vec![nih_plug_egui::egui::Event::PointerMoved(p)],
                vec![nih_plug_egui::egui::Event::PointerButton {
                    pos: p,
                    button: nih_plug_egui::egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: nih_plug_egui::egui::Modifiers::NONE,
                }],
                vec![nih_plug_egui::egui::Event::PointerButton {
                    pos: p,
                    button: nih_plug_egui::egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: nih_plug_egui::egui::Modifiers::NONE,
                }],
                vec![nih_plug_egui::egui::Event::PointerButton {
                    pos: p,
                    button: nih_plug_egui::egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: nih_plug_egui::egui::Modifiers::NONE,
                }],
                vec![nih_plug_egui::egui::Event::PointerButton {
                    pos: p,
                    button: nih_plug_egui::egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: nih_plug_egui::egui::Modifiers::NONE,
                }],
                vec![],
                vec![],
            ];
            let mut final_out = None;
            let last = frames.len() - 1;
            for (i, evs) in frames.into_iter().enumerate() {
                t += 0.04;
                let mut out = snap.run_frame_events(t, NATIVE_PPP, evs);
                let prims = snap.ctx().tessellate(out.shapes, out.pixels_per_point);
                let rgba = gl.paint_and_read(&prims, &mut out.textures_delta, out.pixels_per_point);
                if i == last {
                    final_out = Some(rgba);
                }
            }
            let w = (EDITOR_SIZE.0 as f32 * NATIVE_PPP) as u32;
            let h = (EDITOR_SIZE.1 as f32 * NATIVE_PPP) as u32;
            let path = out_dir.join("home_entry.png");
            save_png(&path, w, h, final_out.as_ref().unwrap());
            println!("Saved {}", path.display());
        }

        drop(engine);
        println!("Screenshots rendered cleanly to {}", out_dir.display());
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() {
    screenshots::main();
}
