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

mod analyzer;
mod pages_additive;
mod pages_main;
mod pages_rom_setup;
mod pages_synth;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use nih_plug::prelude::{BoolParam, Editor, IntParam, ParamSetter};
use nih_plug_egui::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind,
    UiBuilder,
};
use nih_plug_egui::{create_egui_editor, EguiState};
use zerosize_ui::{
    metrics,
    text::{paint_tracked, tracked_width, Type},
    Button, Capsule, Header, Knob, KnobSize, KnobStyle, Label, Node, NodeLayout, NodeState,
    Readout, Segment, Skin, Spread, TabBar,
};

use crate::bg3d::{Bg3d, BgParams, BgView};
use crate::engine::{Control, EngineStatus, Shared};
use crate::os_files::{
    import_custom_wav, import_firmware_file, save_settings, scan_wav_folder, wav_preview_peaks,
    PluginSettings, RomMode,
};
use crate::params::K5000Params;
use crate::patch::{
    add_idx, note_name, src_idx, sysex_add_common, sysex_common, sysex_efx, sysex_formant,
    sysex_fx_alg, sysex_geq, sysex_harm_env, sysex_loud_harm, sysex_reverb, sysex_soft_harm,
    sysex_source, sysex_source_wave, SinglePatch, COMMON_SR_ONLY,
};
use crate::scale;

// --------------------------------------------------------------------------- Silver & Black Palette (zerosize_ui::Skin::SILVER)

/// K5000RS satin silver skin from `zerosize-ui` (`#D6DAE0` ground, `#0D0F14` ink, `#C4381C` accent).
pub(crate) const SKIN: Skin = Skin::SILVER;
/// Satin aluminum silver background (`Skin::SILVER.ground`).
pub(crate) const BG: Color32 = SKIN.ground;
/// Recessed silver surface for input boxes & popups (`#C8CDD5`, 7% mix toward ink).
pub(crate) const BG_PANEL: Color32 = Color32::from_rgb(0xC8, 0xCD, 0xD5);
/// Crisp pitch-black primary ink & outlines (`Skin::SILVER.ink`).
pub(crate) const INK: Color32 = SKIN.ink;
/// Secondary charcoal ink (`Skin::SILVER.ink_2()` equivalent).
pub(crate) const INK2: Color32 = Color32::from_rgb(0x39, 0x3C, 0x41);
/// Muted technical caption ink (`Skin::SILVER.ink_3()` equivalent).
pub(crate) const MUTED: Color32 = Color32::from_rgb(0x45, 0x48, 0x4E);
/// Industrial drafting vermilion accent (`Skin::SILVER.accent`).
pub(crate) const ACCENT: Color32 = SKIN.accent;

/// Opaque blend `a` of the way from Silver `BG` toward Pitch Black `INK` via `zerosize_ui::Skin::mix`.
pub(crate) fn line_ink(a: f32) -> Color32 {
    SKIN.mix(a)
}

pub(crate) fn black_alpha(a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(INK.r(), INK.g(), INK.b(), (a.clamp(0.0, 1.0) * 255.0) as u8)
}

pub(crate) fn st(width: f32, color: Color32) -> Stroke {
    Stroke::new(width, color)
}

pub(crate) const W: f32 = metrics::CANVAS_W;
pub(crate) const H: f32 = metrics::CANVAS_H;
pub(crate) const HEADER: f32 = metrics::HEADER_H;
pub(crate) const TAB_BAR_Y: f32 = metrics::CANVAS_H - metrics::TABBAR_FROM_BOTTOM;
pub(crate) const BUTTON_H: f32 = metrics::BUTTON_H;
pub(crate) const CAP_DROP: f32 = 0.0;

const INTERACTION_HIGH_FPS_WINDOW: Duration = Duration::from_millis(250);

pub(crate) fn button_rect(rect: Rect) -> Rect {
    Rect::from_center_size(rect.center(), vec2(rect.width(), BUTTON_H))
}

pub(crate) fn shown_path(p: &std::path::Path) -> String {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .and_then(|h| {
            p.strip_prefix(&h)
                .ok()
                .map(|r| format!("~/{}", r.display()))
        })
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
    Xmod,
    Analyzer,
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
            Self::Xmod | Self::Analyzer => BgView::Analyzer,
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
            Self::Xmod => "xmod",
            Self::Analyzer => "analyzer",
            Self::Rom => "rom",
            Self::Setup => "setup",
        }
    }
}

pub const PAGES: [(Page, &str); 13] = [
    (Page::Home, "HOME"),
    (Page::Programs, "PROGRAMS"),
    (Page::Source, "SOURCE"),
    (Page::Harmonics, "HARMONICS"),
    (Page::Formant, "FORMANT"),
    (Page::Filter, "FILTER"),
    (Page::Amp, "AMP"),
    (Page::Mod, "MOD"),
    (Page::Fx, "FX"),
    (Page::Xmod, "XMOD"),
    (Page::Analyzer, "ANALYZER"),
    (Page::Rom, "ROM"),
    (Page::Setup, "SETUP"),
];

pub const PAGE_LABELS: [&str; 13] = [
    "HOME",
    "PROGRAMS",
    "SOURCE",
    "HARMONICS",
    "FORMANT",
    "FILTER",
    "AMP",
    "MOD",
    "FX",
    "XMOD",
    "ANALYZER",
    "ROM",
    "SETUP",
];

pub(crate) const SCOPES: [&str; 8] = [
    "ALL", "SRC", "HARM", "FORMANT", "FILTER", "AMP", "MOD", "FX",
];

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

pub(crate) type PickFuture =
    Pin<Box<dyn Future<Output = Option<zerosize_dialog::FileHandle>> + Send>>;

/// `zerosize-dialog` opens the dialog from the main queue on macOS, after the frame.
pub(crate) fn open_dialog(
    slot: &Arc<Mutex<Option<(PickKind, PickFuture)>>>,
    kind: PickKind,
    make: impl FnOnce() -> PickFuture,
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

pub(crate) type WavPreviewCache = (PathBuf, Option<Vec<(f32, f32)>>);

pub(crate) struct Gui {
    pub(crate) params: Arc<K5000Params>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) page: Page,
    pub(crate) patch: SinglePatch,
    pub(crate) reference: SinglePatch,
    pub(crate) last_patch_rev: u64,
    pub(crate) last_program_rev: u64,
    pub(crate) last_restore_rev: u64,

    // Active sub-selections
    pub(crate) src: usize,             // 0..5
    pub(crate) edit_all_sources: bool, // true = ALL sources on FILTER & AMP (default!)
    pub(crate) harm_loud: bool,        // false = Soft HC, true = Loud HC
    pub(crate) sel_harm: usize,        // 0..63 for per-harmonic envelope
    pub(crate) fx_slot: usize,         // 0..3 for EFX 1..4
    pub(crate) prog_page: usize,       // 0..N for active bank
    pub(crate) prog_sel: usize,        // selected slot in active bank
    pub(crate) imported_bank: Option<crate::patch::ImportedBank>,
    pub(crate) showing_imported_bank: bool,
    pub(crate) imported_loaded_idx: Option<usize>,
    pub(crate) renaming: Option<String>,
    pub(crate) rename_just_opened: bool,

    // Source PCM wave picker filter
    pub(crate) wave_search: String,
    pub(crate) wave_picker_open: bool,

    // Home randomizer
    pub(crate) rand_amt: f32,
    pub(crate) rand_scope: usize,
    pub(crate) undo_stack: Vec<SinglePatch>,

    // Audition button state (stores the exact MIDI note sent so AuditionOff / Drop releases it)
    pub(crate) audition_note: Option<u8>,

    // ROM Builder state
    pub(crate) rom_search: String,
    pub(crate) rom_group_filter: usize, // 0 = ALL, 1 = S/R/W (341..463), 2 = GM (0..340), 3 = CUSTOM ONLY
    pub(crate) rom_selected_slot: usize,
    pub(crate) rom_scroll_page: usize,
    pub(crate) rom_preview_cache: Option<WavPreviewCache>,
    pub(crate) rom_cc0_preview_cache: Option<(usize, Vec<(f32, f32)>)>,
    pub(crate) rom_msg: Option<String>,

    // Setup / Firmware state
    pub(crate) fw_msg: Option<String>,
    pub(crate) pick: Arc<Mutex<Option<(PickKind, PickFuture)>>>,

    // 3D background, live analyzer & timing
    pub(crate) bg3d: Bg3d,
    pub(crate) analyzer: analyzer::AnalyzerState,
    pub(crate) rng: Rng,
    pub(crate) last_interaction: Option<Instant>,
    pub(crate) last_pointer_pos: Option<Pos2>,
}

impl Drop for Gui {
    fn drop(&mut self) {
        if let Some(note) = self.audition_note.take() {
            self.shared.push_control(Control::AuditionOff { note });
        }
    }
}

impl Gui {
    pub(crate) fn new(params: Arc<K5000Params>, shared: Arc<Shared>) -> Self {
        // Refresh machine-local settings from disk when opening the editor so changes made in
        // another plugin instance (OS/ROM paths, preferences) are always reflected immediately.
        let disk_settings = crate::os_files::load_settings();
        let bg_anim = disk_settings.bg_animation;
        if let Ok(mut g) = params.settings.write() {
            *g = disk_settings;
        }
        let patch = shared
            .active_patch
            .read()
            .map(|p| p.clone())
            .unwrap_or_default();
        let rev = shared.patch_rev.load(Ordering::Acquire);
        let prog_rev = shared.program_rev.load(Ordering::Acquire);
        let rest_rev = shared.restore_rev.load(Ordering::Acquire);
        let saved = params.saved_project.read_clone();
        let imported_bank = if !saved.imported_bank.is_empty() {
            Some(crate::patch::ImportedBank {
                title: saved
                    .imported_bank_name
                    .unwrap_or_else(|| "USER BANK".into()),
                patches: saved.imported_bank,
            })
        } else {
            None
        };
        let imported_loaded_idx = saved
            .imported_idx
            .filter(|&i| imported_bank.as_ref().is_some_and(|b| i < b.patches.len()));
        let showing_imported_bank = imported_loaded_idx.is_some();
        let prog_sel = imported_loaded_idx
            .unwrap_or_else(|| shared.current_bank_a_idx.load(Ordering::Relaxed) as usize);
        Self {
            params,
            shared,
            page: Page::Home,
            reference: patch.clone(),
            patch,
            last_patch_rev: rev,
            last_program_rev: prog_rev,
            last_restore_rev: rest_rev,
            src: 0,
            edit_all_sources: true,
            harm_loud: true,
            sel_harm: 0,
            fx_slot: 0,
            prog_page: prog_sel / 28,
            prog_sel,
            imported_bank,
            showing_imported_bank,
            imported_loaded_idx,
            renaming: None,
            rename_just_opened: false,
            wave_search: String::new(),
            wave_picker_open: false,
            rand_amt: 0.25,
            rand_scope: 0,
            undo_stack: Vec::new(),
            audition_note: None,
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
            analyzer: analyzer::AnalyzerState::new(),
            rng: Rng::new(),
            last_interaction: None,
            last_pointer_pos: None,
        }
    }

    pub(crate) fn release_audition(&mut self) {
        if let Some(note) = self.audition_note.take() {
            self.shared.push_control(Control::AuditionOff { note });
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
            if !COMMON_SR_ONLY.contains(&idx) {
                self.shared
                    .push_control(Control::SendSysex(sysex_common(idx as u8, v).to_vec()));
            }
            self.persist_patch();
        }
    }

    pub(crate) fn set_source_param(&mut self, src: usize, idx: usize, val: u8) {
        let v = val & 0x7F;
        if src < 6 && idx < 86 && self.patch.sources[src].raw[idx] != v {
            self.patch.sources[src].raw[idx] = v;
            self.shared.push_control(Control::SendSysex(
                sysex_source(src as u8, idx as u8, v).to_vec(),
            ));
            self.persist_patch();
        }
    }

    /// Update a source parameter across ALL active sources (`0..num_sources`) in the FR30 Edit Buffer.
    ///
    /// The matching performance CC (`CC 71..=75`) is not sent: the OS adds it (64 = none) to the
    /// patch's own value on every later note, which would count the edit twice.
    pub(crate) fn set_source_param_all(&mut self, idx: usize, val: u8) {
        let v = val & 0x7F;
        let n_src = (self.patch.common.num_sources() as usize).clamp(1, 6);
        let mut syx = Vec::with_capacity(n_src * 14);
        for (s, src) in self.patch.sources.iter_mut().enumerate().take(n_src) {
            if idx < 86 && src.raw[idx] != v {
                src.raw[idx] = v;
                syx.extend_from_slice(&sysex_source(s as u8, idx as u8, v));
            }
        }
        if !syx.is_empty() {
            self.shared.push_control(Control::SendSysex(syx));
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
            let was_pcm = !self.patch.sources[src].is_additive();
            if hw_wave == 512 && was_pcm {
                // Route PCM -> K018 Additive through apply_full_patch so STMATE.SYS performs
                // clean structural reallocation with All Notes Off + diffed AdditiveKit sync.
                let mut next = self.patch.clone();
                next.sources[src].set_wave_id(512);
                self.apply_full_patch(next, false);
            } else {
                self.patch.sources[src].set_wave_id(hw_wave);
                self.shared.push_control(Control::SendSysex(
                    sysex_source_wave(src as u8, hw_wave).to_vec(),
                ));
                self.persist_patch();
            }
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
        self.release_audition();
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
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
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
                            let peaks = wav_preview_peaks(&stored, 160);
                            self.rom_preview_cache = Some((stored.clone(), peaks));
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
                        Ok(bytes) => match crate::patch::import_patch_or_bank(&path, &bytes) {
                            Ok(crate::patch::ImportedPatches::Single(p)) => {
                                let nm = p.name().to_uppercase();
                                self.apply_full_patch(p, true);
                                self.imported_loaded_idx = None;
                                self.params.saved_project.write_imported_idx(None);
                                self.fw_msg = Some(format!("IMPORTED PATCH: {nm}"));
                            }
                            Ok(crate::patch::ImportedPatches::Bank(bank)) => {
                                let count = bank.patches.len();
                                let title = bank.title.clone();
                                if let Some(first) = bank.patches.first().cloned() {
                                    self.apply_full_patch(first, true);
                                }
                                self.params.saved_project.write_imported_bank(
                                    Some(bank.title.clone()),
                                    bank.patches.clone(),
                                    Some(0),
                                );
                                self.imported_bank = Some(bank);
                                self.showing_imported_bank = true;
                                self.prog_page = 0;
                                self.prog_sel = 0;
                                self.imported_loaded_idx = Some(0);
                                self.fw_msg =
                                    Some(format!("IMPORTED BANK: {title} ({count} PATCHES)"));
                            }
                            Err(err) => {
                                self.fw_msg = Some(err);
                            }
                        },
                        Err(e) => self.fw_msg = Some(format!("READ ERROR: {e}")),
                    },
                    PickKind::ExportSysex => {
                        let dump = self.patch.to_sysex_dump();
                        match std::fs::write(&path, dump) {
                            Ok(()) => {
                                self.fw_msg =
                                    Some(format!("EXPORTED .SYX TO {}", shown_path(&path)));
                            }
                            Err(e) => {
                                self.fw_msg = Some(format!("EXPORT FAILED: {e}"));
                            }
                        }
                    }
                    PickKind::ExportRomDir => {
                        if let Ok(fw_guard) = self.shared.firmware_bytes.read() {
                            if let Some(ref fw) = *fw_guard {
                                let settings = self.settings_clone();
                                let roms = crate::os_files::resolve_roms(fw, &settings);
                                let b_ok =
                                    std::fs::write(path.join("boot_rom.bin"), &roms.boot_rom)
                                        .is_ok();
                                let p_ok =
                                    std::fs::write(path.join("pcm_rom.bin"), &roms.pcm_rom).is_ok();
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
        let rest_rev = self.shared.restore_rev.load(Ordering::Acquire);
        if rev != self.last_patch_rev
            || prog_rev != self.last_program_rev
            || rest_rev != self.last_restore_rev
        {
            let new_program = prog_rev != self.last_program_rev;
            let project_restored = rest_rev != self.last_restore_rev;
            self.last_patch_rev = rev;
            self.last_program_rev = prog_rev;
            self.last_restore_rev = rest_rev;
            let active = self.shared.active_patch.read().ok().map(|p| p.clone());
            if let Some(p) = active {
                self.patch = p.clone();
                if new_program || project_restored {
                    self.release_audition();
                    self.renaming = None;
                    self.rename_just_opened = false;
                    self.reference = p.clone();
                    self.undo_stack.clear();
                    if project_restored {
                        // DAW project/preset recall: unconditionally sync or clear User Bank
                        let saved = self.params.saved_project.read_clone();
                        self.imported_bank = if !saved.imported_bank.is_empty() {
                            Some(crate::patch::ImportedBank {
                                title: saved
                                    .imported_bank_name
                                    .unwrap_or_else(|| "USER BANK".into()),
                                patches: saved.imported_bank,
                            })
                        } else {
                            None
                        };
                        let valid_imp = saved.imported_idx.filter(|&i| {
                            self.imported_bank
                                .as_ref()
                                .is_some_and(|b| i < b.patches.len())
                        });
                        if let Some(imp_i) = valid_imp {
                            self.imported_loaded_idx = Some(imp_i);
                            self.showing_imported_bank = true;
                            self.prog_sel = imp_i;
                            self.prog_page = imp_i / 28;
                        } else {
                            self.imported_loaded_idx = None;
                            self.showing_imported_bank = false;
                            self.prog_sel =
                                self.shared.current_bank_a_idx.load(Ordering::Relaxed) as usize;
                            self.prog_page = self.prog_sel / 28;
                        }
                    } else {
                        // Non-restore Bank A load (UI LoadBankAPatch or MIDI Program Change):
                        // clear User Bank loaded badge without deep-cloning imported_bank.
                        self.imported_loaded_idx = None;
                        self.params.saved_project.write_imported_idx(None);
                        self.prog_sel =
                            self.shared.current_bank_a_idx.load(Ordering::Relaxed) as usize;
                        self.prog_page = self.prog_sel / 28;
                    }
                    self.params.saved_project.write_patch(
                        self.shared.current_bank_a_idx.load(Ordering::Relaxed) as u8,
                        p,
                    );
                }
                // Ensure active source index points to an existing source
                let n = self.patch.common.num_sources() as usize;
                if self.src >= n {
                    self.src = 0;
                }
            }
        }
    }

    fn update_bg3d(&mut self) {
        let bg_anim = self.settings_clone().bg_animation;
        self.bg3d.set_enabled(bg_anim);

        let s = self.src.min(5);
        let cutoff = self.patch.sources[s].get(src_idx::DCF_CUTOFF) as f32 / 127.0;
        let reso = self.patch.sources[s].get(src_idx::DCF_RESONANCE) as f32 / 7.0;
        let ff_bias = self.patch.add_kits[s].params[add_idx::FF_BIAS] as f32 / 127.0;
        let pk = self
            .shared
            .peak_l_x1000
            .load(Ordering::Relaxed)
            .max(self.shared.peak_r_x1000.load(Ordering::Relaxed)) as f32
            / 1000.0;
        self.bg3d.set_params(BgParams {
            cutoff,
            resonance: reso,
            ff_bias,
            energy: (0.25 + pk * 0.75).clamp(0.0, 1.0),
            speed: 0.55,
            pointer_parallax: true,
        });
    }

    fn detect_active_interaction(&mut self, ctx: &egui::Context, page_changed: bool) -> bool {
        let (pointer_pos, has_input) = ctx.input(|i| {
            let active = i.pointer.any_down()
                || i.pointer.any_pressed()
                || i.pointer.any_released()
                || i.pointer.delta().length_sq() > 0.0
                || i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::MouseWheel { .. }))
                || !i.keys_down.is_empty();
            (i.pointer.hover_pos(), active)
        });
        let moved = pointer_pos != self.last_pointer_pos;
        self.last_pointer_pos = pointer_pos;
        let now = Instant::now();
        if has_input || moved || page_changed || ctx.dragged_id().is_some() || has_inline_edit(ctx)
        {
            self.last_interaction = Some(now);
            return true;
        }
        self.last_interaction
            .is_some_and(|t| now.saturating_duration_since(t) < INTERACTION_HIGH_FPS_WINDOW)
    }

    pub(crate) fn frame(&mut self, ui: &mut egui::Ui, setter: Option<&ParamSetter>) {
        let ctx = &ui.ctx().clone();
        let prev_page = self.page;
        let prev_src = self.src;
        let prev_prog = self.prog_sel;
        let prev_fx_slot = self.fx_slot;
        let prev_sel_harm = self.sel_harm;
        let prev_edit_all = self.edit_all_sources;
        let prev_wave_picker = self.wave_picker_open;
        self.sync_from_engine();
        self.update_bg3d();
        let state = self.params.editor_state.clone();
        scale::apply_zoom(ctx, &state);
        self.poll_pick(ctx);

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(SKIN.ground))
            .show(ui, |ui| {
                // `zerosize-ui` faceplate fills ground, steps + renders the 3D K5000R Backdrop,
                // schedules ambient repaints, and draws the 1 px architectural faceplate frame.
                let _plate =
                    zerosize_ui::faceplate_with(ui, self.page as usize, &mut [&mut self.bg3d]);
                let mut cx = Cx { ui, setter };
                self.draw_header(&mut cx);

                let needs_os = self.shared.status() == EngineStatus::NoFirmware;
                match self.page {
                    _ if needs_os && !matches!(self.page, Page::Setup | Page::Rom | Page::Xmod) => {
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
                    Page::Xmod => self.page_xmod(&mut cx),
                    Page::Analyzer => self.page_analyzer(&mut cx),
                    Page::Rom => self.page_rom(&mut cx),
                    Page::Setup => self.page_setup(&mut cx),
                }

                self.draw_tabs(&mut cx);
                scale::grip(cx.ui, &state);
            });

        let page_changed = self.page != prev_page;
        if page_changed
            || self.src != prev_src
            || self.prog_sel != prev_prog
            || self.fx_slot != prev_fx_slot
            || self.sel_harm != prev_sel_harm
            || self.edit_all_sources != prev_edit_all
            || (self.wave_picker_open && !prev_wave_picker)
        {
            clear_inline_edit(ctx);
        }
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
        let live_analyzer = self.page == Page::Analyzer && !self.analyzer.frozen;
        if live_analyzer {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.bg3d.is_visible() {
            if active {
                ctx.request_repaint();
            }
            // Otherwise `faceplate_with` already scheduled `Bg3d::repaint_after()` (16/33 ms).
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    // ------------------------------------------------------------------ Header & Tab Bar (`zerosize-ui`)

    fn draw_header(&mut self, cx: &mut Cx) {
        let prog_str = if let Some(idx) = self
            .imported_loaded_idx
            .filter(|_| self.imported_bank.is_some())
        {
            format!("U·{:02}", idx + 1)
        } else {
            let prog_idx = self.shared.current_bank_a_idx.load(Ordering::Relaxed);
            format!("A·{:02}", prog_idx + 1)
        };
        let voices = self.shared.active_voices.load(Ordering::Relaxed);
        let voices_str = format!("{voices:02}/64");
        let modified = self.patch != self.reference;

        let status_txt = match self.shared.status() {
            EngineStatus::Idle => "IDLE".to_string(),
            EngineStatus::Booting => "BOOTING FR30...".to_string(),
            EngineStatus::Running => {
                let rt = self.shared.rt_speed_x100.load(Ordering::Relaxed) as f32 / 100.0;
                if rt > 0.1 {
                    format!("RUNNING · {rt:.1}× RT")
                } else {
                    "RUNNING · READY".to_string()
                }
            }
            EngineStatus::NoFirmware => "NO OS — LOAD STMATE.SYS".to_string(),
            EngineStatus::Failed => "OS LOAD FAILED".to_string(),
        };

        let mut init_clicked = false;
        let mut aud_toggled = false;
        let mut fx_toggled = false;
        let mut panic_clicked = false;
        let mut aud_held = self.audition_note.is_some();
        let mut fx_on = self.params.fx_enable.value();
        let fx_lbl = if fx_on { "FX RACK" } else { "DRY ASIC" };
        let aud_lbl = if aud_held { "STOP NOTE" } else { "AUDITION" };

        let header_rect = metrics::header_rect(cx.ui.max_rect());
        // That page's readouts and buttons fill the header.
        let xmod = (self.page == Page::Xmod).then(|| self.shared.xmod.clone());
        let status_txt = if xmod.is_some() { "" } else { &status_txt };
        cx.ui
            .scope_builder(UiBuilder::new().max_rect(header_rect), |ui| {
                Header::new("K5000RS").status(status_txt).show(
                    ui,
                    |ui| {
                        if let Some(xmod) = &xmod {
                            return xmod.readouts(ui);
                        }
                        ui.add(Readout::new("PROG", &prog_str).accent(modified));
                        ui.add(Readout::new("VOICES", &voices_str));
                    },
                    |ui| {
                        if let Some(xmod) = &xmod {
                            return xmod.tools(ui);
                        }
                        if ui.add(Button::new("PANIC")).clicked() {
                            panic_clicked = true;
                        }
                        if ui.add(Capsule::new(&mut fx_on, fx_lbl)).changed() {
                            fx_toggled = true;
                        }
                        if ui.add(Capsule::new(&mut aud_held, aud_lbl)).changed() {
                            aud_toggled = true;
                        }
                        if ui.add(Button::new("INIT")).clicked() {
                            init_clicked = true;
                        }
                    },
                );
            });

        if init_clicked {
            clear_inline_edit(cx.ui.ctx());
            self.undo_stack.push(self.patch.clone());
            self.apply_full_patch(SinglePatch::init_patch(), false);
        }
        if aud_toggled {
            if let Some(note) = self.audition_note.take() {
                self.shared.push_control(Control::AuditionOff { note });
            } else {
                let note = crate::patch::audition_note_for_patch(&self.patch);
                self.audition_note = Some(note);
                self.shared.push_control(Control::AuditionNote {
                    note,
                    velocity: 105,
                });
            }
        }
        if fx_toggled {
            self.update_settings(|s| s.enable_fx = fx_on);
            cx.sync_bool_param(&self.params.fx_enable, fx_on);
            self.shared.push_control(Control::SetEnableFx(fx_on));
        }
        if panic_clicked {
            self.audition_note = None;
            self.shared.push_control(Control::Panic);
        }
    }

    /// Modulation between this synth and all others on this computer.
    fn page_xmod(&mut self, cx: &mut Cx) {
        let rect = metrics::content_rect(cx.ui.max_rect());
        if !self.shared.xmod.show(cx.ui, rect) {
            let text = Label::sub("XMOD starts when the host starts the synth.");
            cx.ui
                .scope_builder(UiBuilder::new().max_rect(rect), |ui| ui.add(text));
        }
    }

    fn draw_tabs(&mut self, cx: &mut Cx) {
        let mut idx = self.page as usize;
        let rect = metrics::tabbar_rect(cx.ui.max_rect());
        cx.ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            ui.add(TabBar::new(&mut idx, &PAGE_LABELS).spread(Spread::Edges));
        });
        if let Some(&(page, _)) = PAGES.get(idx) {
            self.page = page;
        }
    }
}

// --------------------------------------------------------------------------- Mouse wheel

/// How far the wheel turned this frame, in points (up is positive). A control steps once by its
/// sign. egui only offers the wheel smoothed over several frames, which would count one notch many
/// times, so this reads the events themselves, as the kit's own controls do.
pub(crate) fn wheel(ui: &egui::Ui) -> f32 {
    let options = ui.ctx().options(|o| o.input_options);
    ui.input_mut(|i| {
        i.smooth_scroll_delta.y = 0.0;
        let page = i.viewport_rect().height();
        i.events
            .iter()
            .filter_map(|event| match event {
                // Shift turns the wheel sideways, as it does in egui.
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    phase: egui::TouchPhase::Move,
                    modifiers,
                    ..
                } if !modifiers.matches_any(options.horizontal_scroll_modifier) => {
                    Some(match unit {
                        egui::MouseWheelUnit::Point => delta.y,
                        egui::MouseWheelUnit::Line => delta.y * options.line_scroll_speed,
                        egui::MouseWheelUnit::Page => delta.y * page,
                    })
                }
                _ => None,
            })
            .sum()
    })
}

// --------------------------------------------------------------------------- Background & Setup (`zerosize-ui`)

pub fn setup_context(ctx: &egui::Context) {
    zerosize_ui::install(ctx, Skin::SILVER);
}

// --------------------------------------------------------------------------- Typed Value Entry (`zerosize_ui::entry`)

pub(crate) fn has_inline_edit(ctx: &egui::Context) -> bool {
    ctx.egui_wants_keyboard_input()
}

pub(crate) fn clear_inline_edit(ctx: &egui::Context) {
    if let Some(id) = ctx.memory(|m| m.focused()) {
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
}

fn norm_label(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

fn strip_unit(s: &str) -> &str {
    let t = s.trim();
    if let Some(x) = t.strip_suffix('%') {
        x.trim()
    } else if t.len() >= 2 && t[t.len() - 2..].eq_ignore_ascii_case("DB") {
        t[..t.len() - 2].trim()
    } else {
        t
    }
}

fn name_part(l: &str) -> &str {
    let end = l.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
    if end > 0 && end < l.len() && l.as_bytes()[end] == b' ' {
        l[end..].trim_start()
    } else {
        l
    }
}

/// General label-inverting parser (identical rules to Bluebox's `table::parse`):
/// 1. Normalise (trim, drop trailing `%`/`dB`, collapse whitespace, uppercase).
/// 2. Exact label match wins first.
/// 3. Number: round to nearest integer; whole-number labels win over labels ending in a number
///    (or starting with a number like `5 SRC`); nearest wins so out-of-range input clamps.
/// 4. Unique prefix match (`tri` -> `Triangle`, ambiguous prefixes return `None`).
#[must_use]
pub(crate) fn parse_label_range(
    lo: i32,
    hi: i32,
    text: &str,
    format: impl Fn(i32) -> String,
) -> Option<i32> {
    let typed = norm_label(strip_unit(text));
    if typed.is_empty() {
        return None;
    }
    let labels: Vec<(i32, String)> = (lo..=hi)
        .map(|v| (v, norm_label(strip_unit(&format(v)))))
        .collect();
    if let Some((v, _)) = labels
        .iter()
        .find(|(_, l)| *l == typed || name_part(l) == typed)
    {
        return Some(*v);
    }
    if let Ok(x) = typed.replace(' ', "").parse::<f64>() {
        if x.is_finite() {
            let n = x.round();
            let whole = |l: &str| l.parse::<i32>().ok();
            let tail = |l: &str| {
                let start = l.rfind(|c: char| !c.is_ascii_digit()).map_or(0, |i| i + 1);
                if start < l.len() {
                    l[start..].parse::<i32>().ok()
                } else {
                    None
                }
            };
            let lead = |l: &str| {
                let end = l.find(|c: char| !c.is_ascii_digit()).unwrap_or(l.len());
                if end > 0 && end < l.len() && l.as_bytes()[end] == b' ' {
                    l[..end].parse::<i32>().ok()
                } else {
                    None
                }
            };
            for read in [whole, tail, lead] {
                let nearest = labels
                    .iter()
                    .filter_map(|(v, l)| read(l).map(|k| (*v, f64::from(k))))
                    .min_by(|a, b| (a.1 - n).abs().total_cmp(&(b.1 - n).abs()));
                if let Some((v, _)) = nearest {
                    return Some(v);
                }
            }
            return None;
        }
    }
    let mut starts = labels
        .iter()
        .filter(|(_, l)| l.starts_with(&typed) || name_part(l).starts_with(&typed));
    match (starts.next(), starts.next()) {
        (Some((v, _)), None) => Some(*v),
        _ => None,
    }
}

/// Label parser for MIDI note controls (`C-1..G9`, optional `0 = TRACK`).
/// Accepts note names (including enharmonic flats like `Bb2`), `TRACK`/`OFF`, unique prefixes,
/// and raw MIDI numbers (`0..=127` clamped to `lo..=hi`).
#[must_use]
pub(crate) fn parse_midi_note_range(
    lo: i32,
    hi: i32,
    zero_is_track: bool,
    text: &str,
) -> Option<i32> {
    let typed = norm_label(text);
    if typed.is_empty() {
        return None;
    }
    if zero_is_track && matches!(typed.as_str(), "TRACK" | "TRK" | "OFF" | "NONE" | "-") {
        return Some(0.clamp(lo, hi));
    }
    if let Ok(x) = typed.replace(' ', "").parse::<f64>() {
        if x.is_finite() {
            return Some((x.round() as i32).clamp(lo, hi));
        }
    }
    // Try musical note name (including sharps and flats, e.g. C4, F#3, Bb2, C-1)
    let mut chars = typed.chars().peekable();
    if let Some(base) = match chars.next() {
        Some('C') => Some(0),
        Some('D') => Some(2),
        Some('E') => Some(4),
        Some('F') => Some(5),
        Some('G') => Some(7),
        Some('A') => Some(9),
        Some('B') => Some(11),
        _ => None,
    } {
        let acc = match chars.peek().copied() {
            Some('#' | '♯') => {
                chars.next();
                1
            }
            Some('B' | '♭') => {
                chars.next();
                -1
            }
            _ => 0,
        };
        let rest: String = chars.collect();
        if let Ok(oct) = rest.trim().parse::<i32>() {
            let midi = (oct + 1) * 12 + base + acc;
            return Some(midi.clamp(lo, hi));
        }
    }
    // Fall back to unique prefix across the labels (e.g. "tr" -> TRACK)
    let fmt = |v: i32| {
        if zero_is_track && v == 0 {
            "TRACK".to_string()
        } else {
            note_name(v.clamp(0, 127) as u8)
        }
    };
    let mut starts = (lo..=hi).filter(|&v| norm_label(&fmt(v)).starts_with(&typed));
    match (starts.next(), starts.next()) {
        (Some(v), None) => Some(v),
        _ => None,
    }
}

pub(crate) fn format_dial_value(value: i32, min: i32, max: i32, bipolar: bool) -> String {
    if bipolar {
        let signed = value - (min + max) / 2;
        if signed > 0 {
            format!("+{signed}")
        } else {
            format!("{signed}")
        }
    } else {
        format!("{value}")
    }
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
        let style = Type {
            mono,
            size,
            tracking: spacing,
        };
        if !s.contains('\n') {
            return paint_tracked(self.painter(), pos, align, s, style, color);
        }
        let line_h = size * 1.45;
        let lines: Vec<&str> = s.split('\n').collect();
        let total_h = line_h * lines.len() as f32;
        let start_y = match align.y() {
            egui::Align::Min => pos.y,
            egui::Align::Center => pos.y - total_h * 0.5 + line_h * 0.5,
            egui::Align::Max => pos.y - total_h + line_h,
        };
        let mut bounds = Rect::NOTHING;
        for (i, line) in lines.iter().enumerate() {
            let r = paint_tracked(
                self.painter(),
                pos2(pos.x, start_y + i as f32 * line_h),
                align,
                line,
                style,
                color,
            );
            bounds = if bounds == Rect::NOTHING {
                r
            } else {
                bounds.union(r)
            };
        }
        bounds
    }

    pub(crate) fn text_width(&self, s: &str, size: f32, mono: bool, spacing: f32) -> f32 {
        tracked_width(
            self.painter(),
            Type {
                mono,
                size,
                tracking: spacing,
            },
            s,
        )
    }

    pub(crate) fn caption(&self, pos: Pos2, s: &str, color: Color32) -> Rect {
        paint_tracked(
            self.painter(),
            pos,
            Align2::LEFT_TOP,
            s,
            Type::CAPTION,
            color,
        )
    }

    pub(crate) fn hline(&self, y: f32) {
        self.painter()
            .line_segment([pos2(40.0, y), pos2(W - 40.0, y)], st(1.0, SKIN.line()));
    }

    pub(crate) fn vline(&self, x: f32, y0: f32, y1: f32) {
        self.painter()
            .line_segment([pos2(x, y0), pos2(x, y1)], st(1.0, SKIN.line()));
    }

    /// Outlined `zerosize_ui::Button` placed at an absolute rectangle.
    pub(crate) fn button(&mut self, rect: Rect, label: &str, strong: bool, id: &str) -> bool {
        let rect = button_rect(rect);
        self.ui
            .scope_builder(UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
                ui.add(
                    Button::new(label)
                        .strong(strong)
                        .width(rect.width())
                        .height(rect.height()),
                )
                .clicked()
            })
            .inner
    }

    /// Pill toggle with LED via `zerosize_ui::Capsule`.
    pub(crate) fn capsule(&mut self, rect: Rect, label: &str, on: bool, id: &str) -> bool {
        let rect = button_rect(rect);
        let mut state = on;
        self.ui
            .scope_builder(UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
                ui.centered_and_justified(|ui| ui.add(Capsule::new(&mut state, label)).changed())
                    .inner
            })
            .inner
    }

    /// Horizontal underlined option strip via `zerosize_ui::Segment`.
    pub(crate) fn selector(
        &mut self,
        pos: Pos2,
        options: &[&str],
        selected: usize,
        size: f32,
        id: &str,
    ) -> Option<usize> {
        let mut sel = selected;
        let style = Type {
            mono: true,
            size,
            tracking: 2.0,
        };
        let gap = (size * 1.5).clamp(14.0, 24.0);
        let rect = Rect::from_min_size(pos2(pos.x, pos.y - 16.0), vec2(W - pos.x - 20.0, 32.0));
        let changed = self
            .ui
            .scope_builder(UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
                ui.add(Segment::new(&mut sel, options).style(style).gap(gap))
                    .changed()
            })
            .inner;
        changed.then_some(sel)
    }

    /// Whether Alt (Option) is held: Alt-click resets a control to its reference/default value.
    pub(crate) fn alt(&self) -> bool {
        self.ui.input(|i| i.modifiers.alt)
    }

    /// Shared typed-value field backed by `zerosize_ui::entry`.
    pub(crate) fn entry(
        &mut self,
        key: egui::Id,
        open: Option<String>,
        at: Rect,
        read: impl Fn(&str) -> Option<i32>,
    ) -> Option<i32> {
        if let Some(text) = open {
            zerosize_ui::entry::open(self.ui.ctx(), key, text);
            self.ui.ctx().request_repaint();
        }
        zerosize_ui::entry::show(self.ui, key, at, &read)
    }

    /// For press-to-set controls (sliders, GEQ bars): on the double-click frame, returns the value
    /// captured before the first press so the control can restore it before opening [`Cx::entry`].
    pub(crate) fn before_press(&self, resp: &egui::Response, v: i32) -> Option<i32> {
        let id = resp.id.with("before-press");
        let (pressed, now) = self.ui.input(|i| (i.pointer.primary_pressed(), i.time));
        if pressed && resp.hovered() {
            let last = self.ui.memory(|m| m.data.get_temp::<(i32, f64)>(id));
            if last.is_none_or(|(_, t)| now - t > 0.3) {
                self.ui.memory_mut(|m| m.data.insert_temp(id, (v, now)));
            }
        }
        if resp.double_clicked() {
            self.ui
                .memory(|m| m.data.get_temp::<(i32, f64)>(id))
                .map(|(v, _)| v)
        } else {
            None
        }
    }

    const fn knob_size_for_radius(radius: f32) -> KnobSize {
        if radius >= 50.0 {
            KnobSize::Large
        } else if radius >= 40.0 {
            KnobSize::Medium
        } else if radius >= 20.0 {
            KnobSize::Small
        } else {
            KnobSize::Mini
        }
    }

    /// Rotary value ring backed by `zerosize_ui::Knob` (`KnobStyle::Arc`, `Skin::SILVER`).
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
        if let Some(ov) = display_override {
            let ov_owned = ov.to_string();
            self.dial_knob(
                center,
                radius,
                label,
                sub_top,
                value,
                min,
                max,
                default_val,
                move |v| {
                    if v == value {
                        ov_owned.clone()
                    } else {
                        format_dial_value(v, min, max, bipolar)
                    }
                },
                id,
            )
        } else {
            self.dial_knob(
                center,
                radius,
                label,
                sub_top,
                value,
                min,
                max,
                default_val,
                move |v| format_dial_value(v, min, max, bipolar),
                id,
            )
        }
    }

    /// Rotary dial with a label formatter for every value in `min..=max` (e.g. `ENV LOOP`).
    pub(crate) fn dial_with_labels(
        &mut self,
        center: Pos2,
        radius: f32,
        label: &str,
        sub_top: Option<&str>,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        _bipolar: bool,
        format_fn: impl Fn(i32) -> String,
        id: &str,
    ) -> Option<i32> {
        self.dial_knob(
            center,
            radius,
            label,
            sub_top,
            value,
            min,
            max,
            default_val,
            format_fn,
            id,
        )
    }

    /// Rotary dial for a MIDI note parameter (`FIXED KEY`: `0 = TRACK`, `1..108 = note_name`).
    pub(crate) fn dial_midi(
        &mut self,
        center: Pos2,
        radius: f32,
        label: &str,
        sub_top: Option<&str>,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        zero_is_track: bool,
        id: &str,
    ) -> Option<i32> {
        self.dial_knob(
            center,
            radius,
            label,
            sub_top,
            value,
            min,
            max,
            default_val,
            move |v| {
                if zero_is_track && v == 0 {
                    "TRACK".to_string()
                } else {
                    note_name(v.clamp(0, 127) as u8)
                }
            },
            id,
        )
    }

    fn dial_knob(
        &mut self,
        center: Pos2,
        radius: f32,
        label: &str,
        sub_top: Option<&str>,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        format_fn: impl Fn(i32) -> String,
        id: &str,
    ) -> Option<i32> {
        let size = Self::knob_size_for_radius(radius);
        let dia = size.diameter();
        let mini = size == KnobSize::Mini;
        let slot = sub_top.unwrap_or("");
        let slot_h = if slot.is_empty() || mini {
            0.0
        } else {
            22.0 + Type::SUBLABEL.size * 0.5
        };
        let label_h = if label.is_empty() || mini {
            0.0
        } else {
            18.0 + Type::CAPTION.size * 0.5
        };
        let label_w = if mini {
            0.0
        } else {
            tracked_width(self.painter(), Type::CAPTION, label)
        };
        let w = dia.max(label_w) + 8.0;
        let h = slot_h + dia + label_h;
        let rect = Rect::from_min_size(
            pos2(center.x - w * 0.5, center.y - dia * 0.5 - slot_h),
            vec2(w, h),
        );
        let mut v = value;
        let resp = self
            .ui
            .scope_builder(UiBuilder::new().max_rect(rect), |ui| {
                ui.vertical_centered(|ui| {
                    let mut k = Knob::new(&mut v, min..=max)
                        .size(size)
                        .style(KnobStyle::Arc)
                        .label(label)
                        .default(default_val)
                        .stored(default_val)
                        .format(&format_fn)
                        .id_salt(id);
                    if !slot.is_empty() {
                        k = k.slot(slot);
                    }
                    ui.add(k)
                })
                .inner
            })
            .inner;
        (resp.changed() && v != value).then_some(v)
    }

    /// Inline stepper (`‹ VALUE ›`) with double-click typed entry (works for BOTH numeric and named
    /// list values via `format_fn`) and Alt/Option+Click reset to `default_val`.
    pub(crate) fn stepper(
        &mut self,
        pos: Pos2,
        width: f32,
        label: &str,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        format_fn: impl Fn(i32) -> String,
        id: &str,
    ) -> Option<i32> {
        let val_str = format_fn(value);
        self.stepper_custom(
            pos,
            width,
            label,
            &val_str,
            value,
            min,
            max,
            default_val,
            |t| parse_label_range(min, max, t, &format_fn),
            id,
        )
    }

    /// Inline stepper for MIDI note parameters (`ZONE LOW` / `ZONE HIGH`).
    pub(crate) fn stepper_midi(
        &mut self,
        pos: Pos2,
        width: f32,
        label: &str,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        id: &str,
    ) -> Option<i32> {
        let val_str = note_name(value.clamp(0, 127) as u8);
        self.stepper_custom(
            pos,
            width,
            label,
            &val_str,
            value,
            min,
            max,
            default_val,
            |t| parse_midi_note_range(min, max, false, t),
            id,
        )
    }

    fn stepper_custom(
        &mut self,
        pos: Pos2,
        width: f32,
        label: &str,
        value_text: &str,
        value: i32,
        min: i32,
        max: i32,
        default_val: i32,
        read: impl Fn(&str) -> Option<i32>,
        id: &str,
    ) -> Option<i32> {
        if !label.is_empty() {
            self.text(
                pos2(pos.x, pos.y - 18.0),
                Align2::LEFT_CENTER,
                label,
                10.5,
                MUTED,
                true,
                1.8,
            );
        }
        let rect = Rect::from_min_size(pos2(pos.x, pos.y - 12.0), vec2(width, 26.0));
        self.painter().rect_stroke(
            rect,
            CornerRadius::same(3),
            st(1.0, line_ink(0.38)),
            StrokeKind::Inside,
        );

        let left_r = Rect::from_min_size(rect.min, vec2(24.0, rect.height()));
        let right_r = Rect::from_min_size(
            pos2(rect.max.x - 24.0, rect.min.y),
            vec2(24.0, rect.height()),
        );
        let mid_r = Rect::from_min_max(
            pos2(left_r.max.x, rect.min.y),
            pos2(right_r.min.x, rect.max.y),
        );

        let lr = self
            .ui
            .interact(left_r, egui::Id::unique((id, "l")), Sense::click());
        let rr = self
            .ui
            .interact(right_r, egui::Id::unique((id, "r")), Sense::click());
        let mr = self
            .ui
            .interact(mid_r, egui::Id::unique((id, "m")), Sense::click());

        self.text(
            left_r.center(),
            Align2::CENTER_CENTER,
            "‹",
            16.0,
            if lr.hovered() { INK } else { INK2 },
            false,
            0.0,
        );
        self.text(
            right_r.center(),
            Align2::CENTER_CENTER,
            "›",
            16.0,
            if rr.hovered() { INK } else { INK2 },
            false,
            0.0,
        );
        self.text(
            mid_r.center() + vec2(0.0, 12.0 * CAP_DROP),
            Align2::CENTER_CENTER,
            value_text,
            12.0,
            INK,
            true,
            0.8,
        );

        // Shared Foreground typed-value entry on double-click
        let open = mr.double_clicked().then(|| value_text.to_string());
        if let Some(typed_v) = self.entry(egui::Id::unique((id, "entry")), open, mid_r, read) {
            return (typed_v != value).then_some(typed_v);
        }

        // Alt/Option-click resets to default_val (loaded program value on patch controls)
        if mr.clicked() && self.alt() {
            return (value != default_val).then_some(default_val);
        }

        let mut next = value;
        if lr.clicked() {
            next = (value - 1).clamp(min, max);
        } else if rr.clicked() {
            next = (value + 1).clamp(min, max);
        } else if mr.hovered() {
            let sc = wheel(self.ui);
            if sc.abs() > 0.5 {
                next = (value + if sc > 0.0 { 1 } else { -1 }).clamp(min, max);
            }
        }
        (next != value).then_some(next)
    }

    /// Draw a clean dot-matrix drafting background inside a plot rectangle (`Skin::SILVER.grid()`).
    pub(crate) fn plot_grid(&self, rect: Rect, cols: usize, rows: usize) {
        let dot = SKIN.grid();
        for r in 0..rows {
            let y = rect.min.y + rect.height() * (r as f32 / (rows - 1).max(1) as f32);
            for c in 0..cols {
                let x = rect.min.x + rect.width() * (c as f32 / (cols - 1).max(1) as f32);
                self.painter().circle_filled(pos2(x, y), 1.1, dot);
            }
        }
    }

    /// Signal-flow node backed by `zerosize_ui::Node` (`NodeLayout::Row` or `NodeLayout::Column`).
    pub(crate) fn flow_node(
        &mut self,
        center: Pos2,
        _r: f32,
        active: bool,
        title: &str,
        subtitle: &str,
        below: bool,
        id: &str,
    ) -> bool {
        let state = if active {
            NodeState::On
        } else {
            NodeState::Off
        };
        let layout = if below {
            NodeLayout::Column
        } else {
            NodeLayout::Row
        };
        let node = Node::new(title)
            .detail(subtitle)
            .state(state)
            .layout(layout);
        let d = metrics::NODE_D;
        let tw = tracked_width(self.painter(), Type::TAB, title).max(tracked_width(
            self.painter(),
            Type::SUBLABEL,
            subtitle,
        ));
        let rect = if below {
            let w = d.max(tw) + 4.0;
            let h = d + 14.0 + Type::TAB.size + 10.0 + Type::SUBLABEL.size + 4.0;
            Rect::from_min_size(pos2(center.x - w * 0.5, center.y - d * 0.5), vec2(w, h))
        } else {
            let w = d + 18.0 + tw + 4.0;
            Rect::from_min_size(pos2(center.x - d * 0.5, center.y - d * 0.5), vec2(w, d))
        };
        self.ui
            .scope_builder(UiBuilder::new().id_salt(id).max_rect(rect), |ui| {
                ui.add(node).clicked()
            })
            .inner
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
        },
        |ui, setter, gui| gui.frame(ui, Some(setter)),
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
            self.run_frame_events(time, native_ppp, Vec::new())
        }

        pub fn run_frame_events(
            &mut self,
            time: f64,
            native_ppp: f32,
            events: Vec<egui::Event>,
        ) -> egui::FullOutput {
            let size = self.gui.params.editor_state.size();
            let zoom = zerosize_ui::window::current_scale(size, crate::params::DESIGN_SIZE);
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    vec2(size.0 as f32 / zoom, size.1 as f32 / zoom),
                )),
                time: Some(time),
                focused: true,
                events,
                viewports: std::iter::once((
                    egui::ViewportId::ROOT,
                    egui::ViewportInfo {
                        native_pixels_per_point: Some(native_ppp),
                        focused: Some(true),
                        ..Default::default()
                    },
                ))
                .collect(),
                ..Default::default()
            };
            self.ctx.run_ui(raw, |ui| {
                self.gui.frame(ui, None);
            })
        }

        pub fn ctx(&self) -> &egui::Context {
            &self.ctx
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::{
        efx_name, reverb_name, AM_NAMES, ASSIGN_SRC_NAMES, EFFECT_PATH_NAMES, FX_CTRL_DEST_NAMES,
        HARM_LOOP_NAMES, LFO_WAVE_NAMES, MOD_DEST_NAMES, PAN_TYPE_NAMES, POLY_MODE_NAMES,
        VELO_SW_NAMES,
    };
    use nih_plug_egui::next_repaint;

    #[test]
    fn idle_background_keeps_painting_on_fast_displays() {
        // Each frame runs a pass that asks for a repaint in 33 ms, however short the frame is.
        for frame_ms in [4, 7, 15, 16] {
            let start = Instant::now();
            let (mut due, mut painted) = (Some(start), 0);
            for ms in (0..2000).step_by(frame_ms) {
                let now = start + Duration::from_millis(ms);
                let paint = due.is_some_and(|t| now >= t);
                painted += i32::from(paint);
                due = next_repaint(due, paint, now, Duration::from_millis(33));
            }
            assert!(
                (40..=61).contains(&painted),
                "{painted} in 2 s at {frame_ms} ms"
            );
        }
    }

    #[test]
    fn every_label_parses_back_to_its_first_value() {
        let check_list = |names: &[&str]| {
            let hi = (names.len() - 1) as i32;
            let fmt = |v: i32| names[v as usize].to_string();
            for v in 0..=hi {
                let lbl = fmt(v);
                let first = (0..=hi).find(|&w| fmt(w).eq_ignore_ascii_case(&lbl));
                assert_eq!(parse_label_range(0, hi, &lbl, fmt), first, "{lbl:?}");
                assert_eq!(parse_label_range(0, hi, &lbl.to_lowercase(), fmt), first);
            }
        };
        check_list(&AM_NAMES);
        check_list(&PAN_TYPE_NAMES);
        check_list(&VELO_SW_NAMES);
        check_list(&EFFECT_PATH_NAMES);
        check_list(&POLY_MODE_NAMES);
        check_list(&LFO_WAVE_NAMES);
        check_list(&HARM_LOOP_NAMES);
        check_list(&ASSIGN_SRC_NAMES);
        check_list(&MOD_DEST_NAMES);
        check_list(&FX_CTRL_DEST_NAMES);

        // EFX 11..47 & Reverb 0..10
        let efx_fmt = |v: i32| format!("{:02}  {}", v, efx_name(v as u8).to_uppercase());
        for v in 11..=47 {
            let lbl = efx_fmt(v);
            assert_eq!(parse_label_range(11, 47, &lbl, efx_fmt), Some(v));
            assert_eq!(
                parse_label_range(11, 47, &lbl.to_lowercase(), efx_fmt),
                Some(v)
            );
        }
        let rev_fmt = |v: i32| format!("{:02}  {}", v + 1, reverb_name(v as u8).to_uppercase());
        for v in 0..=10 {
            let lbl = rev_fmt(v);
            assert_eq!(parse_label_range(0, 10, &lbl, rev_fmt), Some(v));
            assert_eq!(
                parse_label_range(0, 10, &lbl.to_lowercase(), rev_fmt),
                Some(v)
            );
        }

        // MIDI notes C-1..G9 & FIXED KEY (0 = TRACK)
        for v in 0..=127 {
            let lbl = note_name(v as u8);
            assert_eq!(parse_midi_note_range(0, 127, false, &lbl), Some(v));
            assert_eq!(
                parse_midi_note_range(0, 127, false, &lbl.to_lowercase()),
                Some(v)
            );
        }
        assert_eq!(parse_midi_note_range(0, 108, true, "TRACK"), Some(0));
        assert_eq!(parse_midi_note_range(0, 108, true, "tr"), Some(0));
    }

    #[test]
    fn numbers_clamping_prefixes_and_ambiguity_match_bluebox() {
        // Bipolar signed (COARSE 40..88 center 64)
        let bip = |v: i32| format_dial_value(v, 40, 88, true);
        assert_eq!(parse_label_range(40, 88, "0", bip), Some(64));
        assert_eq!(parse_label_range(40, 88, "-12", bip), Some(52));
        assert_eq!(parse_label_range(40, 88, "+24", bip), Some(88));
        assert_eq!(parse_label_range(40, 88, "500", bip), Some(88));
        assert_eq!(parse_label_range(40, 88, "-500", bip), Some(40));
        assert_eq!(parse_label_range(40, 88, "12.6", bip), Some(77));
        assert_eq!(parse_label_range(40, 88, "loud", bip), None);

        // Tail/lead numeric labels: CURVE 1..12, HARM 01..64, 1..6 SRC
        assert_eq!(
            parse_label_range(0, 11, "5", |v| format!("CURVE {}", v + 1)),
            Some(4)
        );
        assert_eq!(
            parse_label_range(0, 11, "99", |v| format!("CURVE {}", v + 1)),
            Some(11)
        );
        assert_eq!(
            parse_label_range(0, 63, "16", |v| format!("HARM {:02}", v + 1)),
            Some(15)
        );
        assert_eq!(
            parse_label_range(1, 6, "4", |v| format!("{v} SRC")),
            Some(4)
        );

        // GEQ dB (-6..+6 -> 58..70) and percent (0..100%)
        let geq_fmt = |v: i32| format!("{:+}dB", 2 * (v - 64));
        assert_eq!(parse_label_range(58, 70, "-6dB", geq_fmt), Some(61));
        assert_eq!(parse_label_range(58, 70, "+12", geq_fmt), Some(70));
        assert_eq!(parse_label_range(58, 70, "-20", geq_fmt), Some(58));
        assert_eq!(
            parse_label_range(0, 100, "35%", |v| format!("{v}%")),
            Some(35)
        );

        // Unique prefix vs ambiguous prefix on word lists
        let loop_fmt = |v: i32| HARM_LOOP_NAMES[v as usize].to_string();
        assert_eq!(parse_label_range(0, 2, "o", loop_fmt), Some(0));
        assert_eq!(parse_label_range(0, 2, "loop 2", loop_fmt), Some(2));
        assert_eq!(parse_label_range(0, 2, "loop", loop_fmt), None); // ambiguous Loop 1 vs Loop 2

        let rev_fmt = |v: i32| format!("{:02}  {}", v + 1, reverb_name(v as u8).to_uppercase());
        assert_eq!(parse_label_range(0, 10, "rev", rev_fmt), Some(9)); // Reverse
        assert_eq!(parse_label_range(0, 10, "h", rev_fmt), None); // ambiguous Hall 1 / Hall 2 / Hall 3

        // MIDI note flats + numbers
        assert_eq!(parse_midi_note_range(0, 127, false, "Bb2"), Some(46));
        assert_eq!(parse_midi_note_range(0, 127, false, "F#3"), Some(54));
        assert_eq!(parse_midi_note_range(0, 127, false, "60"), Some(60));
    }

    #[test]
    fn bluebox_entry_dial_stepper_slider_and_alt_reset() {
        let ctx = egui::Context::default();
        setup_context(&ctx);
        let dial_c = pos2(100.0, 100.0);
        let step_p = pos2(220.0, 100.0);
        let step_mid = pos2(220.0 + 90.0, 101.0);
        let slider_rect = Rect::from_min_size(pos2(50.0, 210.0), vec2(320.0, 40.0));

        let mut time = 0.0_f64;
        let run = |t: &mut f64,
                   events: Vec<egui::Event>,
                   mods: egui::Modifiers,
                   dial_v: &mut i32,
                   step_v: &mut i32,
                   slider_v: &mut f32| {
            *t += 0.02;
            let mut events = events;
            events.insert(0, egui::Event::ModifiersChanged(mods));
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 400.0))),
                time: Some(*t),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let mut cx = Cx { ui, setter: None };
                    if let Some(v) = cx.dial(
                        dial_c, 44.0, "CUTOFF", None, *dial_v, 0, 127, 105, false, None, "t-dial",
                    ) {
                        *dial_v = v;
                    }
                    if let Some(v) = cx.stepper(
                        step_p,
                        180.0,
                        "REVERB",
                        *step_v,
                        0,
                        10,
                        3,
                        |v| format!("{:02}  {}", v + 1, reverb_name(v as u8).to_uppercase()),
                        "t-step",
                    ) {
                        *step_v = v;
                    }
                    cx.ui
                        .scope_builder(UiBuilder::new().max_rect(slider_rect), |ui| {
                            ui.add(zerosize_ui::AmountSlider::new(slider_v).track(140.0));
                        });
                });
            })
            .drop_without_applying_deltas();
        };

        let press = |pos: Pos2, pressed: bool, mods: egui::Modifiers| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: mods,
        };
        let key = |k: egui::Key| egui::Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };

        let (mut dv, mut sv, mut av) = (50, 0, 0.25);
        run(
            &mut time,
            vec![],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );

        // 1. Double-click dial -> opens field without changing value; type "42" + Enter sets 42
        run(
            &mut time,
            vec![egui::Event::PointerMoved(dial_c)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        for _ in 0..2 {
            run(
                &mut time,
                vec![press(dial_c, true, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
            run(
                &mut time,
                vec![press(dial_c, false, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
        }
        assert!(has_inline_edit(&ctx));
        assert_eq!(dv, 50);
        run(
            &mut time,
            vec![],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![egui::Event::Text("42".into())],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![key(egui::Key::Enter)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(dv, 42);
        assert!(!has_inline_edit(&ctx));

        // 2. Bad text ("loud") + Enter -> stays open, value unchanged; Escape closes it
        time += 0.5;
        for _ in 0..2 {
            run(
                &mut time,
                vec![press(dial_c, true, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
            run(
                &mut time,
                vec![press(dial_c, false, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
        }
        run(
            &mut time,
            vec![],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![egui::Event::Text("loud".into())],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![key(egui::Key::Enter)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(dv, 42);
        run(
            &mut time,
            vec![],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert!(has_inline_edit(&ctx), "bad text must keep the field open");
        run(
            &mut time,
            vec![key(egui::Key::Escape)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(dv, 42);
        assert!(!has_inline_edit(&ctx));

        // 3. Clicking elsewhere cancels (leaves value unchanged)
        time += 0.5;
        for _ in 0..2 {
            run(
                &mut time,
                vec![press(dial_c, true, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
            run(
                &mut time,
                vec![press(dial_c, false, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
        }
        run(
            &mut time,
            vec![],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![egui::Event::Text("99".into())],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        let away = pos2(450.0, 350.0);
        run(
            &mut time,
            vec![
                egui::Event::PointerMoved(away),
                press(away, true, egui::Modifiers::NONE),
            ],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![press(away, false, egui::Modifiers::NONE)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(dv, 42, "clicking elsewhere must cancel, not commit");
        assert!(!has_inline_edit(&ctx));

        // 4. Plain click doesn't reset; Alt-click resets dial to reference/default (105)
        time += 0.5;
        run(
            &mut time,
            vec![
                egui::Event::PointerMoved(dial_c),
                press(dial_c, true, egui::Modifiers::NONE),
            ],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![press(dial_c, false, egui::Modifiers::NONE)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(dv, 42);
        time += 0.5;
        run(
            &mut time,
            vec![press(dial_c, true, egui::Modifiers::ALT)],
            egui::Modifiers::ALT,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![press(dial_c, false, egui::Modifiers::ALT)],
            egui::Modifiers::ALT,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(
            dv, 105,
            "Alt-click should reset dial to loaded program value"
        );

        // 5. Double-click enum stepper and type lowercase prefix ("rev" -> Reverse = 9)
        time += 0.5;
        run(
            &mut time,
            vec![egui::Event::PointerMoved(step_mid)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        for _ in 0..2 {
            run(
                &mut time,
                vec![press(step_mid, true, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
            run(
                &mut time,
                vec![press(step_mid, false, egui::Modifiers::NONE)],
                egui::Modifiers::NONE,
                &mut dv,
                &mut sv,
                &mut av,
            );
        }
        assert!(has_inline_edit(&ctx));
        run(
            &mut time,
            vec![],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![egui::Event::Text("rev".into())],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![key(egui::Key::Enter)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert_eq!(
            sv, 9,
            "typing 'rev' on Reverb stepper should select Reverse (9)"
        );

        // 6. Click AmountSlider track -> updates amount cleanly via zerosize_ui::AmountSlider
        time += 0.5;
        let track_mid = pos2(200.0, 228.0);
        run(
            &mut time,
            vec![
                egui::Event::PointerMoved(track_mid),
                press(track_mid, true, egui::Modifiers::NONE),
            ],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        run(
            &mut time,
            vec![press(track_mid, false, egui::Modifiers::NONE)],
            egui::Modifiers::NONE,
            &mut dv,
            &mut sv,
            &mut av,
        );
        assert!(
            av > 0.30,
            "clicking AmountSlider track should advance amount above 0.30, got {av}"
        );
    }
}
