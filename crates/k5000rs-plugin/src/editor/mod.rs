//! `k5000rs` Silver & Black Architectural UI (1280 × 960 scalable Bluebox-style Swiss grid).
//!
//! 11 screens covering 100% of Kawai K5000W editing + built-in CC0 / Custom WAV ROM Builder:
//! `HOME`, `PROGRAMS`, `SOURCE`, `HARMONICS`, `FORMANT`, `FILTER`, `AMP`, `MOD`, `FX`, `ROM`, `SETUP`.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::many_single_char_names,
    clippy::too_many_arguments,
    clippy::similar_names,
    clippy::too_many_lines
)]

mod pages_additive;
mod pages_main;
mod pages_rom_setup;
mod pages_synth;

use std::f32::consts::PI;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use nih_plug::prelude::{BoolParam, Editor, IntParam, ParamSetter};
use nih_plug_egui::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect,
    Sense, Shape, Stroke, StrokeKind, pos2, text::LayoutJob, vec2,
};
use nih_plug_egui::{create_egui_editor, EguiState};

use crate::bg3d::{Bg3d, BgParams, BgView};
use crate::engine::{Control, EngineStatus, Shared};
use crate::os_files::{
    import_custom_wav, import_firmware_file, save_settings, scan_wav_folder, wav_preview_peaks,
    PluginSettings, RomMode,
};
use crate::params::K5000Params;
use crate::patch::{
    add_idx, src_idx, sysex_add_common, sysex_common, sysex_efx, sysex_formant, sysex_fx_alg,
    sysex_geq, sysex_harm_env, sysex_loud_harm, sysex_reverb, sysex_soft_harm, sysex_source,
    sysex_source_wave, SinglePatch,
};
use crate::scale;

// --------------------------------------------------------------------------- Silver & Black Palette

/// Satin aluminum silver background (`#D6DAE0`).
pub(crate) const BG: Color32 = Color32::from_rgb(0xD6, 0xDA, 0xE0);
/// Slightly recessed silver surface for input boxes & popups (`#C8CDD5`).
pub(crate) const BG_PANEL: Color32 = Color32::from_rgb(0xC8, 0xCD, 0xD5);
/// Crisp pitch-black primary ink & outlines (`#0D0F14`).
pub(crate) const INK: Color32 = Color32::from_rgb(0x0D, 0x0F, 0x14);
/// Secondary charcoal ink (`#2B303A`).
pub(crate) const INK2: Color32 = Color32::from_rgb(0x2B, 0x30, 0x3A);
/// Muted technical caption ink (`#5A626F`).
pub(crate) const MUTED: Color32 = Color32::from_rgb(0x5A, 0x62, 0x6F);
/// Industrial drafting vermilion accent for active indicator dots & selected underlines (`#C4381C`).
pub(crate) const ACCENT: Color32 = Color32::from_rgb(0xC4, 0x38, 0x1C);

/// Opaque blend `a` of the way from Silver `BG` toward Pitch Black `INK` (crisp anti-aliased strokes!).
pub(crate) fn line_ink(a: f32) -> Color32 {
    let m = |b: u8, t: u8| (f32::from(b) + (f32::from(t) - f32::from(b)) * a).round() as u8;
    Color32::from_rgb(m(BG.r(), INK.r()), m(BG.g(), INK.g()), m(BG.b(), INK.b()))
}

pub(crate) fn black_alpha(a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(0x0D, 0x0F, 0x14, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

pub(crate) fn st(width: f32, color: Color32) -> Stroke {
    Stroke::new(width, color)
}

pub(crate) const W: f32 = 1280.0;
pub(crate) const H: f32 = 960.0;
pub(crate) const HEADER: f32 = 60.0;
pub(crate) const TAB_BAR_Y: f32 = 886.0;
pub(crate) const BUTTON_H: f32 = 34.0;
pub(crate) const CAP_DROP: f32 = 0.058;

const AMBIENT_BG_REPAINT_INTERVAL: Duration = Duration::from_millis(33);
const INTERACTION_HIGH_FPS_WINDOW: Duration = Duration::from_millis(250);

pub(crate) fn button_rect(rect: Rect) -> Rect {
    Rect::from_center_size(rect.center(), vec2(rect.width(), BUTTON_H))
}

pub(crate) fn shown_path(p: &std::path::Path) -> String {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .and_then(|h| p.strip_prefix(&h).ok().map(|r| format!("~/{}", r.display())))
        .unwrap_or_else(|| p.display().to_string())
}

// --------------------------------------------------------------------------- Pages

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Home,
    Programs,
    Source,
    Harmonics,
    Formant,
    Filter,
    Amp,
    Mod,
    Fx,
    Rom,
    Setup,
}

impl Page {
    pub const fn bg_view(self) -> BgView {
        match self {
            Self::Home => BgView::Home,
            Self::Programs => BgView::Programs,
            Self::Source => BgView::Source,
            Self::Harmonics => BgView::Harmonics,
            Self::Formant => BgView::Formant,
            Self::Filter => BgView::Filter,
            Self::Amp => BgView::Amp,
            Self::Mod => BgView::Mod,
            Self::Fx => BgView::Fx,
            Self::Rom => BgView::Rom,
            Self::Setup => BgView::Setup,
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Programs => "programs",
            Self::Source => "source",
            Self::Harmonics => "harmonics",
            Self::Formant => "formant",
            Self::Filter => "filter",
            Self::Amp => "amp",
            Self::Mod => "mod",
            Self::Fx => "fx",
            Self::Rom => "rom",
            Self::Setup => "setup",
        }
    }
}

pub const PAGES: [(Page, &str); 11] = [
    (Page::Home, "HOME"),
    (Page::Programs, "PROGRAMS"),
    (Page::Source, "SOURCE"),
    (Page::Harmonics, "HARMONICS"),
    (Page::Formant, "FORMANT"),
    (Page::Filter, "FILTER"),
    (Page::Amp, "AMP"),
    (Page::Mod, "MOD"),
    (Page::Fx, "FX"),
    (Page::Rom, "ROM"),
    (Page::Setup, "SETUP"),
];

pub(crate) const SCOPES: [&str; 8] = ["ALL", "SRC", "HARM", "FORMANT", "FILTER", "AMP", "MOD", "FX"];

// --------------------------------------------------------------------------- Non-blocking file dialogs

#[derive(Clone, Copy, Debug)]
pub(crate) enum PickKind {
    Firmware,
    CustomWavSlot(usize),
    CustomWavFolder,
    ExternalBootRom,
    ExternalPcmRom,
    ImportSysex,
    ExportSysex,
    ExportRomDir,
}

pub(crate) type PickFuture = Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>>;

#[cfg(target_os = "macos")]
pub(crate) fn open_dialog(
    slot: &Arc<Mutex<Option<(PickKind, PickFuture)>>>,
    kind: PickKind,
    make: impl FnOnce() -> PickFuture + Send + 'static,
) {
    let slot = Arc::clone(slot);
    // On macOS, `rfd::AsyncFileDialog::pick_file()` / `pick_folder()` / `save_file()` MUST be
    // called eagerly on the main queue AFTER baseview's `on_frame` returns (dropping its
    // RefCell borrow). Otherwise opening the NSOpenPanel inside `poll_pick` synchronously triggers
    // `-[NSWindow resignKeyWindow]` -> `baseview::macos::view::handle_notification` -> RefCell
    // re-entrancy panic (SIGABRT). Never wrap `pick_file()` in a lazy `async {}` block!
    dispatch2::DispatchQueue::main().exec_async(move || {
        let future = make();
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((kind, future));
    });
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn open_dialog(
    slot: &Arc<Mutex<Option<(PickKind, PickFuture)>>>,
    kind: PickKind,
    make: impl FnOnce() -> PickFuture + Send + 'static,
) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((kind, make()));
}

// --------------------------------------------------------------------------- Fast PRNG for scoped randomizer

pub(crate) struct Rng(u64);
impl Rng {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64);
        Self(seed | 1)
    }
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub(crate) fn range(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next() % u64::from((hi - lo + 1).unsigned_abs())) as i32
    }
}

// --------------------------------------------------------------------------- GUI State

pub(crate) struct Gui {
    pub(crate) params: Arc<K5000Params>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) page: Page,
    pub(crate) patch: SinglePatch,
    pub(crate) reference: SinglePatch,
    pub(crate) last_patch_rev: u64,
    pub(crate) last_program_rev: u64,

    // Active sub-selections
    pub(crate) src: usize,             // 0..5
    pub(crate) edit_all_sources: bool, // true = ALL sources on FILTER & AMP (default!)
    pub(crate) harm_loud: bool,        // false = Soft HC, true = Loud HC
    pub(crate) sel_harm: usize,    // 0..63 for per-harmonic envelope
    pub(crate) fx_slot: usize,     // 0..3 for EFX 1..4
    pub(crate) prog_page: usize,   // 0..2 for 64 Bank A patches
    pub(crate) prog_sel: usize,    // 0..63
    pub(crate) renaming: Option<String>,

    // Source PCM wave picker filter
    pub(crate) wave_search: String,
    pub(crate) wave_picker_open: bool,

    // Home randomizer
    pub(crate) rand_amt: f32,
    pub(crate) rand_scope: usize,
    pub(crate) undo_stack: Vec<SinglePatch>,

    // Audition button toggle
    pub(crate) audition_held: bool,

    // ROM Builder state
    pub(crate) rom_search: String,
    pub(crate) rom_group_filter: usize, // 0 = ALL, 1 = S/R/W (341..463), 2 = GM (0..340), 3 = CUSTOM ONLY
    pub(crate) rom_selected_slot: usize,
    pub(crate) rom_scroll_page: usize,
    pub(crate) rom_preview_cache: Option<(PathBuf, Vec<(f32, f32)>)>,
    pub(crate) rom_cc0_preview_cache: Option<(usize, Vec<(f32, f32)>)>,
    pub(crate) rom_msg: Option<String>,

    // Setup / Firmware state
    pub(crate) fw_msg: Option<String>,
    pub(crate) pick: Arc<Mutex<Option<(PickKind, PickFuture)>>>,

    // 3D background & timing
    pub(crate) bg3d: Bg3d,
    pub(crate) rng: Rng,
    pub(crate) last_interaction: Option<Instant>,
    pub(crate) last_pointer_pos: Option<Pos2>,
}

impl Gui {
    pub(crate) fn new(params: Arc<K5000Params>, shared: Arc<Shared>) -> Self {
        let bg_anim = params
            .settings
            .read()
            .map(|s| s.bg_animation)
            .unwrap_or(true);
        let patch = shared
            .active_patch
            .read()
            .map(|p| p.clone())
            .unwrap_or_default();
        let rev = shared.patch_rev.load(Ordering::Acquire);
        let prog_rev = shared.program_rev.load(Ordering::Acquire);
        Self {
            params,
            shared,
            page: Page::Home,
            reference: patch.clone(),
            patch,
            last_patch_rev: rev,
            last_program_rev: prog_rev,
            src: 0,
            edit_all_sources: true,
            harm_loud: true,
            sel_harm: 0,
            fx_slot: 0,
            prog_page: 0,
            prog_sel: 0,
            renaming: None,
            wave_search: String::new(),
            wave_picker_open: false,
            rand_amt: 0.25,
            rand_scope: 0,
            undo_stack: Vec::new(),
            audition_held: false,
            rom_search: String::new(),
            rom_group_filter: 1, // Default to K5000 S/R/W Bank A waves (341..463) for immediate relevance!
            rom_selected_slot: 396, // Texture Loop
            rom_scroll_page: 0,
            rom_preview_cache: None,
            rom_cc0_preview_cache: None,
            rom_msg: None,
            fw_msg: None,
            pick: Arc::default(),
            bg3d: Bg3d::new(bg_anim),
            rng: Rng::new(),
            last_interaction: None,
            last_pointer_pos: None,
        }
    }

    pub(crate) fn settings_clone(&self) -> PluginSettings {
        self.params
            .settings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn update_settings(&self, f: impl FnOnce(&mut PluginSettings)) -> PluginSettings {
        let mut g = self
            .params
            .settings
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        f(&mut g);
        save_settings(&g);
        g.clone()
    }

    /// Push a single parameter edit into our live `SinglePatch` AND transmit the real 14-byte
    /// Kawai K5000 SysEx directly to the running FR30 `STMATE.SYS` CPU!
    pub(crate) fn set_common(&mut self, idx: usize, val: u8) {
        let v = val & 0x7F;
        if idx < self.patch.common.raw.len() && self.patch.common.raw[idx] != v {
            self.patch.common.raw[idx] = v;
            self.shared
                .push_control(Control::SendSysex(sysex_common(idx as u8, v).to_vec()));
            self.persist_patch();
        }
    }

    pub(crate) fn set_source_param(&mut self, src: usize, idx: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && idx < 86 && self.patch.sources[src].raw[idx] != v {
            self.patch.sources[src].raw[idx] = v;
            self.shared
                .push_control(Control::SendSysex(sysex_source(src as u8, idx as u8, v).to_vec()));
            self.persist_patch();
        }
    }

    /// Update a source parameter across ALL active sources (`0..num_sources`), and emit the
    /// matching real-time Kawai K5000 performance MIDI CC (`CC 74/71/73/75/72`) so currently held
    /// voices sweep immediately in addition to updating the FR30 Edit Buffer!
    pub(crate) fn set_source_param_all(&mut self, idx: usize, val: u8) {
        let v = val & 0x7F;
        let n_src = (self.patch.common.num_sources() as usize).clamp(1, 6);
        let mut syx = Vec::with_capacity(n_src * 14);
        for s in 0..n_src {
            if idx < 86 && self.patch.sources[s].raw[idx] != v {
                self.patch.sources[s].raw[idx] = v;
                syx.extend_from_slice(&sysex_source(s as u8, idx as u8, v));
            }
        }
        if !syx.is_empty() {
            self.shared.push_control(Control::SendSysex(syx));
            // Real-time K5000 MIDI CCs sweep already-held voices immediately:
            let live_cc = match idx {
                src_idx::DCF_CUTOFF => Some((74u8, v)),
                src_idx::DCF_RESONANCE => Some((71u8, ((v as u16 * 127) / 7).min(127) as u8)),
                src_idx::DCA_ATK_TIME => Some((73u8, v)),
                src_idx::DCA_D1_TIME => Some((75u8, v)),
                src_idx::DCA_REL_TIME => Some((72u8, v)),
                _ => None,
            };
            if let Some((cc, cc_val)) = live_cc {
                self.shared.push_control(Control::SendMidi([0xB0, cc, cc_val]));
            }
            self.persist_patch();
        }
    }

    /// Update an Additive Kit common parameter (e.g. Formant Bias) across ALL active Additive sources.
    pub(crate) fn set_add_common_all(&mut self, idx: usize, val: u8) {
        let v = val & 0x7F;
        let n_src = (self.patch.common.num_sources() as usize).clamp(1, 6);
        let mut syx = Vec::with_capacity(n_src * 14);
        for s in 0..n_src {
            if self.patch.sources[s].is_additive()
                && idx < 36
                && self.patch.add_kits[s].params[idx] != v
            {
                self.patch.add_kits[s].params[idx] = v;
                syx.extend_from_slice(&sysex_add_common(s as u8, idx as u8, v));
            }
        }
        if !syx.is_empty() {
            self.shared.push_control(Control::SendSysex(syx));
            self.persist_patch();
        }
    }

    pub(crate) fn set_source_wave(&mut self, src: usize, wave_id: u16) {
        // Kawai K5000W OS v4.03 (STMATE.SYS @ 0x00138762) restricts Single Patch PCM waves to
        // the 123 S/R/W Synthesizer waves (341..=463, Kawai #342..#464) plus 512 (ADDITIVE).
        // Waves 0..=340 are GM Bank B only and are clamped to 341 by STMATE.SYS.
        let hw_wave = if wave_id == 512 {
            512
        } else {
            wave_id.clamp(341, 463)
        };
        if src < 6 && self.patch.sources[src].wave_id() != hw_wave {
            self.patch.sources[src].set_wave_id(hw_wave);
            self.shared
                .push_control(Control::SendSysex(sysex_source_wave(src as u8, hw_wave).to_vec()));
            self.persist_patch();
        }
    }

    pub(crate) fn set_add_common(&mut self, src: usize, idx: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && idx < 36 && self.patch.add_kits[src].params[idx] != v {
            self.patch.add_kits[src].params[idx] = v;
            self.shared.push_control(Control::SendSysex(
                sysex_add_common(src as u8, idx as u8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    pub(crate) fn set_harm_level(&mut self, src: usize, loud: bool, h: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && h < 64 {
            let slot = if loud {
                &mut self.patch.add_kits[src].loud_harm[h]
            } else {
                &mut self.patch.add_kits[src].soft_harm[h]
            };
            if *slot != v {
                *slot = v;
                let msg = if loud {
                    sysex_loud_harm(src as u8, h as u8, v)
                } else {
                    sysex_soft_harm(src as u8, h as u8, v)
                };
                self.shared.push_control(Control::SendSysex(msg.to_vec()));
                self.persist_patch();
            }
        }
    }

    pub(crate) fn set_formant_band(&mut self, src: usize, band: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && band < 128 && self.patch.add_kits[src].formant[band] != v {
            self.patch.add_kits[src].formant[band] = v;
            self.shared.push_control(Control::SendSysex(
                sysex_formant(src as u8, band as u8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    pub(crate) fn set_harm_env_rate(&mut self, src: usize, h: usize, stage: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && h < 64 && stage < 4 && self.patch.add_kits[src].harm_env[h].rate[stage] != v {
            self.patch.add_kits[src].harm_env[h].rate[stage] = v;
            self.shared.push_control(Control::SendSysex(
                sysex_harm_env(src as u8, h as u8, (stage * 2) as u8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    pub(crate) fn set_harm_env_level(&mut self, src: usize, h: usize, stage: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && h < 64 && stage < 4 && self.patch.add_kits[src].harm_env[h].level[stage] != v
        {
            self.patch.add_kits[src].harm_env[h].level[stage] = v;
            self.shared.push_control(Control::SendSysex(
                sysex_harm_env(src as u8, h as u8, (stage * 2 + 1) as u8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    pub(crate) fn set_harm_env_loop(&mut self, src: usize, h: usize, val: u8) {
        let v = val.min(2);
        if src < 6 && h < 64 && self.patch.add_kits[src].harm_env[h].loop_mode != v {
            self.patch.add_kits[src].harm_env[h].loop_mode = v;
            self.shared.push_control(Control::SendSysex(
                sysex_harm_env(src as u8, h as u8, 8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    pub(crate) fn set_fx_alg(&mut self, alg: u8) {
        let v = alg & 3;
        if self.patch.fx.algorithm != v {
            self.patch.fx.algorithm = v;
            self.shared
                .push_control(Control::SendSysex(sysex_fx_alg(v).to_vec()));
            self.persist_patch();
        }
    }

    pub(crate) fn set_reverb(&mut self, field: usize, val: u8) {
        let changed = match field {
            0 => {
                let v = val.min(10);
                let c = self.patch.fx.reverb_type != v;
                self.patch.fx.reverb_type = v;
                c
            }
            1 => {
                let v = val.min(100);
                let c = self.patch.fx.reverb_wet != v;
                self.patch.fx.reverb_wet = v;
                c
            }
            2..=5 => {
                let v = val.min(100);
                let c = self.patch.fx.reverb_p[field - 2] != v;
                self.patch.fx.reverb_p[field - 2] = v;
                c
            }
            _ => false,
        };
        if changed {
            let v = match field {
                0 => self.patch.fx.reverb_type,
                1 => self.patch.fx.reverb_wet,
                _ => self.patch.fx.reverb_p[field - 2],
            };
            self.shared
                .push_control(Control::SendSysex(sysex_reverb(field as u8, v).to_vec()));
            self.persist_patch();
        }
    }

    pub(crate) fn set_efx(&mut self, slot: usize, field: usize, val: u8) {
        if slot >= 4 {
            return;
        }
        let changed = match field {
            0 => {
                let v = val.clamp(11, 47);
                let c = self.patch.fx.efx[slot].fx_type != v;
                self.patch.fx.efx[slot].fx_type = v;
                c
            }
            1 => {
                let v = val.min(100);
                let c = self.patch.fx.efx[slot].depth != v;
                self.patch.fx.efx[slot].depth = v;
                c
            }
            2..=5 => {
                let v = val & 0x7F;
                let c = self.patch.fx.efx[slot].p[field - 2] != v;
                self.patch.fx.efx[slot].p[field - 2] = v;
                c
            }
            _ => false,
        };
        if changed {
            let v = match field {
                0 => self.patch.fx.efx[slot].fx_type,
                1 => self.patch.fx.efx[slot].depth,
                _ => self.patch.fx.efx[slot].p[field - 2],
            };
            self.shared.push_control(Control::SendSysex(
                sysex_efx(slot as u8, field as u8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    pub(crate) fn set_geq(&mut self, band: usize, val: u8) {
        let v = val.clamp(58, 70);
        if band < 7 && self.patch.fx.geq[band] != v {
            self.patch.fx.geq[band] = v;
            self.shared
                .push_control(Control::SendSysex(sysex_geq(band as u8, v).to_vec()));
            self.persist_patch();
        }
    }

    pub fn persist_patch(&self) {
        let bank_a_idx = self.shared.current_bank_a_idx.load(Ordering::Relaxed) as u8;
        self.params
            .saved_project
            .write_patch(bank_a_idx, self.patch.clone());
        if let Ok(mut ap) = self.shared.active_patch.write() {
            *ap = self.patch.clone();
        }
    }

    pub(crate) fn apply_full_patch(&mut self, next: SinglePatch, set_as_ref: bool) {
        let prev = std::mem::replace(&mut self.patch, next.clone());
        if set_as_ref {
            self.reference = next.clone();
        }
        self.persist_patch();
        self.shared.push_control(Control::ApplyFullPatch {
            prev: Box::new(prev),
            next: Box::new(next),
        });
    }

    pub(crate) fn poll_pick(&mut self, ctx: &egui::Context) {
        let mut slot = self.pick.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((kind, future)) = slot.as_mut() else {
            return;
        };
        let kind = *kind;
        match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Pending => {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
            Poll::Ready(picked) => {
                *slot = None;
                drop(slot);
                let Some(handle) = picked else { return };
                let path = handle.path().to_path_buf();
                match kind {
                    PickKind::Firmware => match import_firmware_file(&path) {
                        Ok(dst) => {
                            let s = self.update_settings(|st| {
                                st.firmware_path = Some(dst.clone());
                            });
                            self.fw_msg = Some(format!("IMPORTED OS TO {}", shown_path(&dst)));
                            self.shared.push_control(Control::ReloadFirmware(s));
                        }
                        Err(err) => {
                            self.fw_msg = Some(format!("ERROR: {}", err.to_uppercase()));
                        }
                    },
                    PickKind::CustomWavSlot(w) => match import_custom_wav(w, &path) {
                        Ok((stored, info)) => {
                            if let Some(p) = wav_preview_peaks(&stored, 160) {
                                self.rom_preview_cache = Some((stored.clone(), p));
                            }
                            self.update_settings(|st| {
                                st.custom_wav_slots.insert(w, stored.clone());
                                st.rom_mode = RomMode::CustomBuilt;
                            });
                            self.rom_msg = Some(format!(
                                "ASSIGNED {} -> WAVE #{:03} ({info}) · CLICK BUILD & LOAD",
                                path.file_name().and_then(|n| n.to_str()).unwrap_or("WAV"),
                                w + 1
                            ));
                        }
                        Err(err) => {
                            self.rom_msg = Some(format!("WAV ERROR: {}", err.to_uppercase()));
                        }
                    },
                    PickKind::CustomWavFolder => {
                        let scanned = scan_wav_folder(&path);
                        let mut imported = 0usize;
                        let mut skipped = 0usize;
                        let mut pairs = Vec::new();
                        for (k, v) in scanned {
                            match import_custom_wav(k, &v) {
                                Ok((stored, _)) => {
                                    pairs.push((k, stored));
                                    imported += 1;
                                }
                                Err(_) => skipped += 1,
                            }
                        }
                        if imported == 0 {
                            self.rom_msg = Some(if skipped > 0 {
                                format!("SKIPPED {skipped} UNSUPPORTED WAV FILES IN FOLDER")
                            } else {
                                "NO <ID>.WAV OR <ID>_NAME.WAV FILES FOUND IN FOLDER".into()
                            });
                        } else {
                            let s = self.update_settings(|st| {
                                for (k, v) in pairs {
                                    st.custom_wav_slots.insert(k, v);
                                }
                                st.rom_mode = RomMode::CustomBuilt;
                            });
                            self.rom_msg = Some(if skipped > 0 {
                                format!("IMPORTED {imported} WAVS ({skipped} SKIPPED) — REBUILDING ROM...")
                            } else {
                                format!("IMPORTED {imported} WAV SLOTS — REBUILDING ROM...")
                            });
                            self.shared.push_control(Control::RebuildRom(s));
                        }
                    }
                    PickKind::ExternalBootRom => {
                        let s = self.update_settings(|st| {
                            st.external_boot_rom = Some(path.clone());
                            if st.external_pcm_rom.is_some() {
                                st.rom_mode = RomMode::ExternalDump;
                            }
                        });
                        self.rom_msg = Some(format!("BOOT ROM: {}", shown_path(&path)));
                        if s.rom_mode == RomMode::ExternalDump {
                            self.shared.push_control(Control::RebuildRom(s));
                        }
                    }
                    PickKind::ExternalPcmRom => {
                        let s = self.update_settings(|st| {
                            st.external_pcm_rom = Some(path.clone());
                            if st.external_boot_rom.is_some() {
                                st.rom_mode = RomMode::ExternalDump;
                            }
                        });
                        self.rom_msg = Some(format!("PCM ROM: {}", shown_path(&path)));
                        if s.rom_mode == RomMode::ExternalDump {
                            self.shared.push_control(Control::RebuildRom(s));
                        }
                    }
                    PickKind::ImportSysex => match std::fs::read(&path) {
                        Ok(bytes) => {
                            if let Some(p) = SinglePatch::from_sysex_dump(&bytes) {
                                self.apply_full_patch(p, true);
                                self.fw_msg = Some("IMPORTED .SYX SINGLE PATCH".into());
                            } else {
                                self.fw_msg = Some("INVALID K5000 SINGLE .SYX FILE".into());
                            }
                        }
                        Err(e) => self.fw_msg = Some(format!("READ ERROR: {e}")),
                    },
                    PickKind::ExportSysex => {
                        let dump = self.patch.to_sysex_dump();
                        if std::fs::write(&path, dump).is_ok() {
                            self.fw_msg = Some(format!("EXPORTED .SYX TO {}", shown_path(&path)));
                        }
                    }
                    PickKind::ExportRomDir => {
                        if let Ok(fw_guard) = self.shared.firmware_bytes.read() {
                            if let Some(ref fw) = *fw_guard {
                                let settings = self.settings_clone();
                                let roms = crate::os_files::resolve_roms(fw, &settings);
                                let b_ok = std::fs::write(path.join("boot_rom.bin"), &roms.boot_rom).is_ok();
                                let p_ok = std::fs::write(path.join("pcm_rom.bin"), &roms.pcm_rom).is_ok();
                                if b_ok && p_ok {
                                    self.rom_msg = Some(format!(
                                        "EXPORTED boot_rom.bin + pcm_rom.bin TO {}",
                                        shown_path(&path)
                                    ));
                                } else {
                                    self.rom_msg = Some("FAILED TO WRITE ROM FILES".into());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn sync_from_engine(&mut self) {
        let rev = self.shared.patch_rev.load(Ordering::Acquire);
        let prog_rev = self.shared.program_rev.load(Ordering::Acquire);
        if rev != self.last_patch_rev || prog_rev != self.last_program_rev {
            let new_program = prog_rev != self.last_program_rev;
            self.last_patch_rev = rev;
            self.last_program_rev = prog_rev;
            if let Ok(p) = self.shared.active_patch.read() {
                self.patch = p.clone();
                if new_program {
                    self.reference = p.clone();
                    self.undo_stack.clear();
                    self.prog_sel = self.shared.current_bank_a_idx.load(Ordering::Relaxed) as usize;
                    self.params
                        .saved_project
                        .write_patch(self.prog_sel as u8, p.clone());
                }
                // Ensure active source index points to an existing source
                let n = self.patch.common.num_sources() as usize;
                if self.src >= n {
                    self.src = 0;
                }
            }
        }
    }

    fn update_bg3d(&mut self, ctx: &egui::Context) {
        let bg_anim = self.settings_clone().bg_animation;
        self.bg3d.set_enabled(bg_anim);
        let native_ppp = ctx.native_pixels_per_point().unwrap_or(1.0);
        self.bg3d.set_backing_scale(native_ppp);

        let s = self.src.min(5);
        let cutoff = self.patch.sources[s].get(src_idx::DCF_CUTOFF) as f32 / 127.0;
        let reso = self.patch.sources[s].get(src_idx::DCF_RESONANCE) as f32 / 7.0;
        let ff_bias = self.patch.add_kits[s].params[add_idx::FF_BIAS] as f32 / 127.0;
        let pk = self.shared.peak_l_x1000.load(Ordering::Relaxed).max(
            self.shared.peak_r_x1000.load(Ordering::Relaxed),
        ) as f32
            / 1000.0;
        self.bg3d.set_params(BgParams {
            cutoff,
            resonance: reso,
            ff_bias,
            energy: (0.25 + pk * 0.75).clamp(0.0, 1.0),
            speed: 0.55,
            pointer_parallax: true,
        });

        if let Some(p) = ctx.input(|i| i.pointer.hover_pos()) {
            self.bg3d.set_pointer((p.x / W) * 2.0 - 1.0, (p.y / H) * 2.0 - 1.0);
        } else {
            self.bg3d.set_pointer(0.0, 0.0);
        }
        self.bg3d.step_realtime();
    }

    fn detect_active_interaction(&mut self, ctx: &egui::Context, page_changed: bool) -> bool {
        let (pointer_pos, has_input) = ctx.input(|i| {
            let active = i.pointer.any_down()
                || i.pointer.any_pressed()
                || i.pointer.any_released()
                || i.pointer.delta().length_sq() > 0.0
                || i.raw_scroll_delta.length_sq() > 0.0
                || !i.keys_down.is_empty();
            (i.pointer.hover_pos(), active)
        });
        let moved = pointer_pos != self.last_pointer_pos;
        self.last_pointer_pos = pointer_pos;
        let now = Instant::now();
        if has_input || moved || page_changed || ctx.dragged_id().is_some() {
            self.last_interaction = Some(now);
            return true;
        }
        self.last_interaction
            .is_some_and(|t| now.saturating_duration_since(t) < INTERACTION_HIGH_FPS_WINDOW)
    }

    pub(crate) fn frame(&mut self, ctx: &egui::Context, setter: Option<&ParamSetter>) {
        let prev_page = self.page;
        self.sync_from_engine();
        self.update_bg3d(ctx);
        let state = self.params.editor_state.clone();
        scale::apply_zoom(ctx, &state);
        self.poll_pick(ctx);

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG))
            .show(ctx, |ui| {
                let mut cx = Cx { ui, setter };
                draw_background(&cx, &self.bg3d);
                self.draw_header(&mut cx);

                let needs_os = self.shared.status() == EngineStatus::NoFirmware;
                match self.page {
                    _ if needs_os && !matches!(self.page, Page::Setup | Page::Rom) => {
                        self.page_firmware_prompt(&mut cx);
                    }
                    Page::Home => self.page_home(&mut cx),
                    Page::Programs => self.page_programs(&mut cx),
                    Page::Source => self.page_source(&mut cx),
                    Page::Harmonics => self.page_harmonics(&mut cx),
                    Page::Formant => self.page_formant(&mut cx),
                    Page::Filter => self.page_filter(&mut cx),
                    Page::Amp => self.page_amp(&mut cx),
                    Page::Mod => self.page_mod(&mut cx),
                    Page::Fx => self.page_fx(&mut cx),
                    Page::Rom => self.page_rom(&mut cx),
                    Page::Setup => self.page_setup(&mut cx),
                }

                self.draw_tabs(&mut cx);
                scale::grip(cx.ui, &state);
            });

        let page_changed = self.page != prev_page;
        if page_changed {
            self.bg3d.set_view(self.page.bg_view());
            self.wave_picker_open = false;
            // When navigating to HARMONICS or FORMANT, automatically focus an active Additive
            // source if the currently selected source is PCM so edits are immediately audible!
            if matches!(self.page, Page::Harmonics | Page::Formant) {
                let n = (self.patch.common.num_sources() as usize).clamp(1, 6);
                if self.src >= n || !self.patch.sources[self.src].is_additive() {
                    if let Some(add_s) = (0..n).find(|&i| self.patch.sources[i].is_additive()) {
                        self.src = add_s;
                    }
                }
            }
        }
        let active = self.detect_active_interaction(ctx, page_changed);
        if self.bg3d.is_visible() {
            if active || self.bg3d.is_transitioning() {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(AMBIENT_BG_REPAINT_INTERVAL);
            }
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    // ------------------------------------------------------------------ Header & Tab Bar

    fn draw_header(&mut self, cx: &mut Cx) {
        let y = HEADER / 2.0;
        let top = y - BUTTON_H / 2.0;

        cx.text(pos2(36.0, y), Align2::LEFT_CENTER, "K5000RS", 16.0, INK, true, 5.0);

        let prog_idx = self.shared.current_bank_a_idx.load(Ordering::Relaxed);
        let prog_str = format!("A·{:02}", prog_idx + 1);
        let r = cx.caption(pos2(190.0, y - 7.0), "PROG", MUTED);
        cx.text(pos2(r.max.x + 10.0, y), Align2::LEFT_CENTER, &prog_str, 17.0, INK, true, 1.5);

        let voices = self.shared.active_voices.load(Ordering::Relaxed);
        let r = cx.caption(pos2(325.0, y - 7.0), "VOICES", MUTED);
        cx.text(
            pos2(r.max.x + 10.0, y),
            Align2::LEFT_CENTER,
            &format!("{voices:02}/64"),
            16.0,
            INK,
            true,
            1.0,
        );

        let (status_txt, status_col) = match self.shared.status() {
            EngineStatus::Idle => ("IDLE".to_string(), MUTED),
            EngineStatus::Booting => ("BOOTING FR30 OS...".to_string(), INK),
            EngineStatus::Running => {
                let rt = self.shared.rt_speed_x100.load(Ordering::Relaxed) as f32 / 100.0;
                if rt > 0.1 {
                    (format!("FR30 RUNNING · {rt:.1}× RT"), INK2)
                } else {
                    ("FR30 RUNNING · READY".to_string(), INK2)
                }
            }
            EngineStatus::NoFirmware => ("NO OS — LOAD STMATE.SYS".to_string(), ACCENT),
            EngineStatus::Failed => ("OS LOAD FAILED".to_string(), ACCENT),
        };
        cx.text(pos2(490.0, y), Align2::LEFT_CENTER, &status_txt, 12.0, status_col, true, 2.0);

        // Header action buttons (right-aligned, matching Bluebox layout)
        if cx.button(Rect::from_min_size(pos2(834.0, top), vec2(66.0, BUTTON_H)), "INIT", false, "hdr-init") {
            self.undo_stack.push(self.patch.clone());
            self.apply_full_patch(SinglePatch::init_patch(), false);
        }

        let aud_rect = Rect::from_min_size(pos2(912.0, top), vec2(120.0, BUTTON_H));
        if cx.capsule(aud_rect, if self.audition_held { "STOP NOTE" } else { "AUDITION" }, self.audition_held, "hdr-aud") {
            self.audition_held = !self.audition_held;
            if self.audition_held {
                self.shared.push_control(Control::AuditionNote { note: 60, velocity: 105 });
            } else {
                self.shared.push_control(Control::AuditionOff { note: 60 });
            }
        }

        let fx_on = self.params.fx_enable.value();
        if cx.capsule(Rect::from_min_size(pos2(1044.0, top), vec2(112.0, BUTTON_H)), if fx_on { "FX RACK" } else { "DRY ASIC" }, fx_on, "hdr-fx") {
            let next = !fx_on;
            self.update_settings(|s| s.enable_fx = next);
            cx.sync_bool_param(&self.params.fx_enable, next);
            self.shared.push_control(Control::SetEnableFx(next));
        }

        if cx.button(Rect::from_min_size(pos2(1168.0, top), vec2(76.0, BUTTON_H)), "PANIC", false, "hdr-panic") {
            self.audition_held = false;
            self.shared.push_control(Control::Panic);
        }
    }

    fn draw_tabs(&mut self, cx: &mut Cx) {
        let bar_top = TAB_BAR_Y;
        cx.painter().line_segment([pos2(12.0, bar_top), pos2(W - 12.0, bar_top)], st(1.0, line_ink(0.35)));

        let n = PAGES.len() as f32;
        let span = W - 80.0;
        let step = span / n;
        let y = (bar_top + H - 12.0) * 0.5 + 3.0;

        for (i, &(page, label)) in PAGES.iter().enumerate() {
            let x = 40.0 + step * (i as f32 + 0.5);
            let active = self.page == page;
            let hit = Rect::from_center_size(pos2(x, y), vec2(step - 4.0, 48.0));
            let resp = cx.ui.interact(hit, egui::Id::new(("tab", i)), Sense::click());
            let col = if active {
                INK
            } else if resp.hovered() {
                INK2
            } else {
                MUTED
            };
            if active {
                cx.painter().circle_filled(pos2(x, bar_top + 14.0), 3.6, ACCENT);
            }
            cx.text(pos2(x, y + 4.0), Align2::CENTER_CENTER, label, 12.5, col, true, 2.2);
            if resp.clicked() {
                self.page = page;
            }
        }
    }
}

// --------------------------------------------------------------------------- Background & Setup

pub fn setup_context(ctx: &egui::Context) {
    scale::configure(ctx);
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "geist".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/Geist-VariableFont_wght.ttf"
        ))),
    );
    fonts.font_data.insert(
        "geist-mono".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../assets/fonts/GeistMono-VariableFont_wght.ttf"
        ))),
    );
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "geist".into());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "geist-mono".into());
    ctx.set_fonts(fonts);
    ctx.style_mut(|s| {
        s.visuals = egui::Visuals::light();
        s.visuals.panel_fill = BG;
        s.visuals.window_fill = BG;
        s.visuals.override_text_color = Some(INK);
        s.visuals.extreme_bg_color = BG_PANEL;
        s.visuals.selection.bg_fill = ACCENT.linear_multiply(0.35);
        s.visuals.text_cursor.stroke = st(1.5, INK);
    });
}

fn draw_background(cx: &Cx, bg3d: &Bg3d) {
    let full = Rect::from_min_size(Pos2::ZERO, vec2(W, H));
    cx.painter().rect_filled(full, 0.0, BG);
    if bg3d.is_visible() {
        cx.painter().add(bg3d.paint_callback(full));
    }
    // Outer architectural blueprint hairline frame (12px inset, below 60px header)
    let frame = Rect::from_min_max(pos2(12.0, HEADER), pos2(W - 12.0, H - 12.0));
    cx.painter().rect_stroke(frame, CornerRadius::same(4), st(1.0, line_ink(0.38)), StrokeKind::Inside);
}

// --------------------------------------------------------------------------- Drawing Context & Reusable Widgets

pub(crate) struct Cx<'a> {
    pub(crate) ui: &'a mut egui::Ui,
    #[allow(dead_code)]
    pub(crate) setter: Option<&'a ParamSetter<'a>>,
}

impl Cx<'_> {
    pub(crate) fn sync_int_param(&self, param: &IntParam, val: i32) {
        if let Some(setter) = self.setter {
            if param.value() != val {
                setter.begin_set_parameter(param);
                setter.set_parameter(param, val);
                setter.end_set_parameter(param);
            }
        }
    }

    pub(crate) fn sync_bool_param(&self, param: &BoolParam, val: bool) {
        if let Some(setter) = self.setter {
            if param.value() != val {
                setter.begin_set_parameter(param);
                setter.set_parameter(param, val);
                setter.end_set_parameter(param);
            }
        }
    }

    pub(crate) fn painter(&self) -> &egui::Painter {
        self.ui.painter()
    }

    pub(crate) fn text(
        &self,
        pos: Pos2,
        align: Align2,
        s: &str,
        size: f32,
        color: Color32,
        mono: bool,
        spacing: f32,
    ) -> Rect {
        let mut job = LayoutJob::default();
        job.append(
            s,
            0.0,
            egui::TextFormat {
                font_id: if mono {
                    FontId::monospace(size)
                } else {
                    FontId::proportional(size)
                },
                color,
                extra_letter_spacing: spacing,
                ..Default::default()
            },
        );
        let galley = self.ui.fonts(|f| f.layout_job(job));
        let rect = align.anchor_size(pos, galley.size());
        self.painter().galley(rect.min, galley, color);
        rect
    }

    pub(crate) fn text_width(&self, s: &str, size: f32, mono: bool, spacing: f32) -> f32 {
        let mut job = LayoutJob::default();
        job.append(
            s,
            0.0,
            egui::TextFormat {
                font_id: if mono {
                    FontId::monospace(size)
                } else {
                    FontId::proportional(size)
                },
                extra_letter_spacing: spacing,
                ..Default::default()
            },
        );
        self.ui.fonts(|f| f.layout_job(job)).size().x
    }

    pub(crate) fn caption(&self, pos: Pos2, s: &str, color: Color32) -> Rect {
        self.text(pos, Align2::LEFT_TOP, s, 12.0, color, true, 2.6)
    }

    pub(crate) fn hline(&self, y: f32) {
        self.painter()
            .line_segment([pos2(40.0, y), pos2(W - 40.0, y)], st(1.0, line_ink(0.24)));
    }

    pub(crate) fn vline(&self, x: f32, y0: f32, y1: f32) {
        self.painter()
            .line_segment([pos2(x, y0), pos2(x, y1)], st(1.0, line_ink(0.24)));
    }

    /// Architectural rectangular button (crisp black outline on silver).
    pub(crate) fn button(&mut self, rect: Rect, label: &str, strong: bool, id: &str) -> bool {
        let rect = button_rect(rect);
        let r = self.ui.interact(rect, egui::Id::new(id), Sense::click());
        let border = if r.hovered() {
            INK
        } else if strong {
            line_ink(0.75)
        } else {
            line_ink(0.45)
        };
        if r.is_pointer_button_down_on() {
            self.painter().rect_filled(rect, CornerRadius::same(3), black_alpha(0.10));
        } else if r.hovered() {
            self.painter().rect_filled(rect, CornerRadius::same(3), black_alpha(0.04));
        }
        self.painter().rect_stroke(rect, CornerRadius::same(3), st(1.0, border), StrokeKind::Inside);
        self.text(
            rect.center() + vec2(0.0, 12.0 * CAP_DROP),
            Align2::CENTER_CENTER,
            label,
            12.0,
            if strong || r.hovered() { INK } else { INK2 },
            true,
            2.4,
        );
        r.clicked()
    }

    /// Rounded on/off capsule with indicator dot (matching Bluebox).
    pub(crate) fn capsule(&mut self, rect: Rect, label: &str, on: bool, id: &str) -> bool {
        const DOT_R: f32 = 3.8;
        const GAP: f32 = 9.0;
        let rect = button_rect(rect);
        let r = self.ui.interact(rect, egui::Id::new(id), Sense::click());
        let border = if r.hovered() {
            INK
        } else if on {
            line_ink(0.70)
        } else {
            line_ink(0.42)
        };
        if r.hovered() {
            self.painter().rect_filled(rect, CornerRadius::same((BUTTON_H / 2.0) as u8), black_alpha(0.04));
        }
        self.painter().rect_stroke(
            rect,
            CornerRadius::same((BUTTON_H / 2.0) as u8),
            st(1.0, border),
            StrokeKind::Inside,
        );
        let lw = self.text_width(label, 11.5, true, 1.8);
        let left = rect.center().x - (2.0 * DOT_R + GAP + lw) / 2.0;
        let dot = pos2(left + DOT_R, rect.center().y + 11.5 * CAP_DROP);
        if on {
            self.painter().circle_filled(dot, DOT_R, ACCENT);
        } else {
            self.painter().circle_stroke(dot, DOT_R, st(1.0, MUTED));
        }
        self.text(
            pos2(left + 2.0 * DOT_R + GAP, rect.center().y + 11.5 * CAP_DROP),
            Align2::LEFT_CENTER,
            label,
            11.5,
            if on { INK } else { INK2 },
            true,
            1.8,
        );
        r.clicked()
    }

    /// Horizontal underlined tab/mode selector (matching Bluebox).
    pub(crate) fn selector(
        &mut self,
        pos: Pos2,
        options: &[&str],
        selected: usize,
        size: f32,
        id: &str,
    ) -> Option<usize> {
        let mut x = pos.x;
        let mut out = None;
        for (i, o) in options.iter().enumerate() {
            let color = if i == selected { INK } else { MUTED };
            let r = self.text(pos2(x, pos.y), Align2::LEFT_CENTER, o, size, color, true, 1.8);
            let hit = self.ui.interact(r.expand(6.0), egui::Id::new((id, i)), Sense::click());
            if i == selected {
                self.painter().line_segment(
                    [pos2(r.min.x, r.max.y + 4.0), pos2(r.max.x, r.max.y + 4.0)],
                    st(2.0, ACCENT),
                );
            } else if hit.hovered() {
                self.text(pos2(x, pos.y), Align2::LEFT_CENTER, o, size, INK2, true, 1.8);
            }
            if hit.clicked() {
                out = Some(i);
            }
            x = r.max.x + size * 1.65;
        }
        out
    }

    /// Crisp circular architectural rotary dial (matching Bluebox's iconic ring + active arc + rim dot!).
    /// Returns `Some(new_val)` whenever dragged, scrolled, or double-clicked to reset.
    pub(crate) fn dial(
        &mut self,
        center: Pos2,
        radius: f32,
        label: &str,
        sub_top: Option<&str>,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        bipolar: bool,
        display_override: Option<&str>,
        id: &str,
    ) -> Option<i32> {
        let hit = Rect::from_center_size(center, vec2(radius * 2.25, radius * 2.25));
        let resp = self.ui.interact(hit, egui::Id::new(id), Sense::click_and_drag());

        let norm = if max > min {
            ((value - min) as f32 / (max - min) as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let changed = value != default_val;

        // Top tag (e.g. E1..E8)
        if let Some(top) = sub_top {
            self.text(
                pos2(center.x, center.y - radius - 14.0),
                Align2::CENTER_CENTER,
                top,
                11.0,
                MUTED,
                true,
                2.0,
            );
        }

        // Base thin circle ring (black hairline on silver)
        let ring_col = if resp.hovered() || resp.dragged() {
            INK
        } else {
            line_ink(0.48)
        };
        self.painter().circle_stroke(center, radius, st(1.1, ring_col));

        // Active sweep arc (270° sweep: from 135° bottom-left to 405° bottom-right)
        let a_start = 0.75 * PI; // bottom-left (in screen coords, +Y down)
        let a_sweep = 1.5 * PI;
        let a_val = a_start + norm * a_sweep;
        let a_zero = if bipolar {
            a_start + 0.5 * a_sweep
        } else {
            a_start
        };
        let (arc_a, arc_b) = if a_val >= a_zero {
            (a_zero, a_val)
        } else {
            (a_val, a_zero)
        };
        if (arc_b - arc_a).abs() > 0.015 {
            let steps = ((arc_b - arc_a) * radius * 0.45).clamp(8.0, 48.0) as usize;
            let pts: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let ang = arc_a + (arc_b - arc_a) * (i as f32 / steps as f32);
                    pos2(center.x + ang.cos() * radius, center.y + ang.sin() * radius)
                })
                .collect();
            self.painter().add(Shape::line(pts, st(2.2, INK)));
        }

        // Outer rim indicator dot
        let dot_pos = pos2(center.x + a_val.cos() * radius, center.y + a_val.sin() * radius);
        let dot_col = if resp.dragged() { ACCENT } else if changed { INK } else { INK2 };
        self.painter().circle_filled(dot_pos, if radius >= 42.0 { 4.2 } else { 3.3 }, dot_col);

        // Value text inside circle
        let val_str = if let Some(s) = display_override {
            s.to_string()
        } else if bipolar {
            let signed = value - (min + max) / 2;
            if signed > 0 { format!("+{signed}") } else { format!("{signed}") }
        } else {
            format!("{value}")
        };
        let font_sz = if val_str.len() > 5 {
            (radius * 0.28).max(10.5)
        } else if radius >= 44.0 {
            21.0
        } else if radius >= 34.0 {
            16.0
        } else {
            13.5
        };
        self.text(
            center + vec2(0.0, font_sz * CAP_DROP),
            Align2::CENTER_CENTER,
            &val_str,
            font_sz,
            INK,
            true,
            0.5,
        );

        // Bottom caption label
        self.text(
            pos2(center.x, center.y + radius + 18.0),
            Align2::CENTER_CENTER,
            label,
            if radius >= 40.0 { 11.5 } else { 10.5 },
            if resp.hovered() || resp.dragged() { INK } else { INK2 },
            true,
            1.8,
        );

        // Interaction: vertical drag, scroll wheel, double-click reset
        if resp.double_clicked() && value != default_val {
            return Some(default_val);
        }
        if resp.dragged() {
            let dy = -resp.drag_delta().y;
            let span = (max - min).max(1) as f32;
            let fine = if self.ui.input(|i| i.modifiers.shift) { 0.25 } else { 1.0 };
            let delta = dy * fine * (span / 140.0).max(0.25);
            // Accumulate fractional drag smoothly in egui temp memory
            let mem_id = egui::Id::new((id, "drag_acc"));
            let prev_f = self.ui.memory(|m| m.data.get_temp::<f32>(mem_id)).unwrap_or(value as f32);
            let next_f = (prev_f + delta).clamp(min as f32, max as f32);
            self.ui.memory_mut(|m| m.data.insert_temp(mem_id, next_f));
            let next_i = next_f.round() as i32;
            if next_i != value {
                return Some(next_i);
            }
        } else {
            let mem_id = egui::Id::new((id, "drag_acc"));
            self.ui.memory_mut(|m| m.data.insert_temp(mem_id, value as f32));
            if resp.hovered() {
                let scroll = self.ui.input(|i| i.raw_scroll_delta.y);
                if scroll.abs() > 0.5 {
                    let step = if scroll > 0.0 { 1 } else { -1 };
                    let next_i = (value + step).clamp(min, max);
                    if next_i != value {
                        return Some(next_i);
                    }
                }
            }
        }
        None
    }

    /// Minimal inline stepper (`‹ VALUE ›`), returning `Some(new_val)` on click or scroll.
    pub(crate) fn stepper(
        &mut self,
        pos: Pos2,
        width: f32,
        label: &str,
        value_text: &str,
        value: i32,
        min: i32,
        max: i32,
        id: &str,
    ) -> Option<i32> {
        if !label.is_empty() {
            self.text(pos2(pos.x, pos.y - 18.0), Align2::LEFT_CENTER, label, 10.5, MUTED, true, 1.8);
        }
        let rect = Rect::from_min_size(pos2(pos.x, pos.y - 12.0), vec2(width, 26.0));
        self.painter().rect_stroke(rect, CornerRadius::same(3), st(1.0, line_ink(0.38)), StrokeKind::Inside);

        let left_r = Rect::from_min_size(rect.min, vec2(24.0, rect.height()));
        let right_r = Rect::from_min_size(pos2(rect.max.x - 24.0, rect.min.y), vec2(24.0, rect.height()));
        let mid_r = Rect::from_min_max(pos2(left_r.max.x, rect.min.y), pos2(right_r.min.x, rect.max.y));

        let lr = self.ui.interact(left_r, egui::Id::new((id, "l")), Sense::click());
        let rr = self.ui.interact(right_r, egui::Id::new((id, "r")), Sense::click());
        let mr = self.ui.interact(mid_r, egui::Id::new((id, "m")), Sense::click());

        self.text(left_r.center(), Align2::CENTER_CENTER, "‹", 16.0, if lr.hovered() { INK } else { INK2 }, false, 0.0);
        self.text(right_r.center(), Align2::CENTER_CENTER, "›", 16.0, if rr.hovered() { INK } else { INK2 }, false, 0.0);
        self.text(
            mid_r.center() + vec2(0.0, 12.0 * CAP_DROP),
            Align2::CENTER_CENTER,
            value_text,
            12.0,
            INK,
            true,
            0.8,
        );

        let mut next = value;
        if lr.clicked() {
            next = (value - 1).clamp(min, max);
        } else if rr.clicked() {
            next = (value + 1).clamp(min, max);
        } else if mr.hovered() {
            let sc = self.ui.input(|i| i.raw_scroll_delta.y);
            if sc.abs() > 0.5 {
                next = (value + if sc > 0.0 { 1 } else { -1 }).clamp(min, max);
            }
        }
        (next != value).then_some(next)
    }

    /// Horizontal slider bar (`0.0..1.0`) matching Bluebox's home AMOUNT slider.
    pub(crate) fn slider_h(&mut self, pos: Pos2, width: f32, val: f32, id: &str) -> Option<f32> {
        let hit = Rect::from_min_size(pos2(pos.x, pos.y - 12.0), vec2(width, 24.0));
        let resp = self.ui.interact(hit, egui::Id::new(id), Sense::click_and_drag());
        let x_fill = pos.x + val.clamp(0.0, 1.0) * width;
        self.painter().line_segment([pos, pos2(pos.x + width, pos.y)], st(1.5, line_ink(0.32)));
        self.painter().line_segment([pos, pos2(x_fill, pos.y)], st(2.2, ACCENT));
        self.painter().circle_filled(pos2(x_fill, pos.y), 5.0, INK);
        if resp.clicked() || resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let n = ((p.x - pos.x) / width).clamp(0.0, 1.0);
                return Some(n);
            }
        }
        None
    }

    /// Draw a clean dot-matrix drafting background inside a plot rectangle (matching Bluebox).
    pub(crate) fn plot_grid(&self, rect: Rect, cols: usize, rows: usize) {
        for r in 0..rows {
            let y = rect.min.y + rect.height() * (r as f32 / (rows - 1).max(1) as f32);
            for c in 0..cols {
                let x = rect.min.x + rect.width() * (c as f32 / (cols - 1).max(1) as f32);
                self.painter().circle_filled(pos2(x, y), 1.1, line_ink(0.30));
            }
        }
    }

    /// Signal-flow node circle (matching Bluebox HOME & FX signal chain diagrams).
    pub(crate) fn flow_node(
        &mut self,
        center: Pos2,
        r: f32,
        active: bool,
        title: &str,
        subtitle: &str,
        below: bool,
        id: &str,
    ) -> bool {
        let hit = Rect::from_center_size(center, vec2(r * 2.2, r * 2.2));
        let resp = self.ui.interact(hit, egui::Id::new(id), Sense::click());
        self.painter().circle_filled(center, r, BG);
        self.painter().circle_stroke(
            center,
            r,
            st(if resp.hovered() { 1.8 } else { 1.2 }, if active { INK } else { line_ink(0.45) }),
        );
        self.painter().circle_filled(
            center,
            4.5,
            if active { ACCENT } else { line_ink(0.35) },
        );
        if below {
            self.text(pos2(center.x, center.y + r + 14.0), Align2::CENTER_CENTER, title, 11.5, INK, true, 2.0);
            self.text(pos2(center.x, center.y + r + 30.0), Align2::CENTER_CENTER, subtitle, 10.5, MUTED, true, 1.0);
        } else {
            self.text(pos2(center.x + r + 14.0, center.y - 7.0), Align2::LEFT_CENTER, title, 12.0, INK, true, 2.0);
            self.text(pos2(center.x + r + 14.0, center.y + 10.0), Align2::LEFT_CENTER, subtitle, 10.5, MUTED, true, 1.0);
        }
        resp.clicked()
    }
}

// --------------------------------------------------------------------------- Entrypoint for nih-plug

pub fn create(params: Arc<K5000Params>, shared: Arc<Shared>) -> Option<Box<dyn Editor>> {
    let state: Arc<EguiState> = params.editor_state.clone();
    let gui = Gui::new(params, shared);
    create_egui_editor(
        state,
        gui,
        |ctx, gui| {
            gui.bg3d.reset_gl_context();
            setup_context(ctx);
            scale::apply_zoom(ctx, &gui.params.editor_state);
        },
        |ctx, setter, gui| gui.frame(ctx, Some(setter)),
    )
}

// --------------------------------------------------------------------------- Headless Snapshot API (for visual QA screenshots)

pub mod snapshot {
    use super::*;

    pub struct SnapshotGui {
        gui: Gui,
        ctx: egui::Context,
    }

    impl SnapshotGui {
        pub fn new(params: Arc<K5000Params>, shared: Arc<Shared>) -> Self {
            let ctx = egui::Context::default();
            setup_context(&ctx);
            let gui = Gui::new(params, shared);
            Self { gui, ctx }
        }

        pub fn set_page(&mut self, page: Page) {
            self.gui.page = page;
            self.gui.bg3d.snap_to_view(page.bg_view());
        }

        pub fn set_source(&mut self, s: usize) {
            self.gui.src = s.min(5);
        }

        pub fn run_frame(&mut self, time: f64, native_ppp: f32) -> egui::FullOutput {
            let size = self.gui.params.editor_state.size();
            let zoom = (size.0 as f32 / W).min(size.1 as f32 / H).max(0.25);
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    vec2(size.0 as f32 / zoom, size.1 as f32 / zoom),
                )),
                time: Some(time),
                viewports: std::iter::once((
                    egui::ViewportId::ROOT,
                    egui::ViewportInfo {
                        native_pixels_per_point: Some(native_ppp),
                        ..Default::default()
                    },
                ))
                .collect(),
                ..Default::default()
            };
            self.ctx.run(raw, |c| {
                self.gui.frame(c, None);
            })
        }

        pub fn ctx(&self) -> &egui::Context {
            &self.ctx
        }
    }
}
