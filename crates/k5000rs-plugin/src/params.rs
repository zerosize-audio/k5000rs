//! DAW-automatable parameters & persistent state for `k5000rs`.

use std::sync::{Arc, RwLock};

use nih_plug::prelude::*;
use nih_plug_egui::EguiState;

use crate::os_files::{load_settings, PluginSettings};
use crate::patch::SinglePatch;

/// Native design canvas size (identical 4:3 Swiss grid proportions to Bluebox).
pub const DESIGN_SIZE: (u32, u32) = (1280, 960);
/// Default logical window size when opened in a DAW (800 × 600, matching Bluebox so it fits comfortably in REAPER/Logic/Ableton without clipping; resizable via grip or SETUP).
pub const EDITOR_SIZE: (u32, u32) = (800, 600);

#[derive(Params)]
pub struct K5000Params {
    #[persist = "editor-state"]
    pub editor_state: Arc<EguiState>,

    #[persist = "settings"]
    pub settings: RwLock<PluginSettings>,

    #[persist = "saved-patch"]
    pub saved_patch: RwLock<SinglePatch>,

    #[id = "master_gain"]
    pub master_gain: FloatParam,

    #[id = "macro_cutoff"]
    pub macro_cutoff: IntParam,

    #[id = "macro_reso"]
    pub macro_reso: IntParam,

    #[id = "macro_ff_bias"]
    pub macro_ff_bias: IntParam,

    #[id = "macro_attack"]
    pub macro_attack: IntParam,

    #[id = "macro_decay"]
    pub macro_decay: IntParam,

    #[id = "macro_release"]
    pub macro_release: IntParam,

    #[id = "macro_reverb"]
    pub macro_reverb: IntParam,

    #[id = "fx_enable"]
    pub fx_enable: BoolParam,
}

impl K5000Params {
    pub fn new() -> Self {
        let settings = load_settings();
        let fx_en = settings.enable_fx;
        Self {
            editor_state: EguiState::from_size(EDITOR_SIZE.0, EDITOR_SIZE.1),
            settings: RwLock::new(settings),
            saved_patch: RwLock::new(SinglePatch::default()),
            master_gain: FloatParam::new(
                "Master Gain",
                util::db_to_gain(0.0),
                FloatRange::Skewed {
                    min: util::db_to_gain(-36.0),
                    max: util::db_to_gain(12.0),
                    factor: FloatRange::gain_skew_factor(-36.0, 12.0),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(20.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_gain_to_db(1))
            .with_string_to_value(formatters::s2v_f32_gain_to_db()),
            macro_cutoff: IntParam::new("DCF Cutoff", 64, IntRange::Linear { min: 0, max: 127 }),
            macro_reso: IntParam::new("DCF Resonance", 0, IntRange::Linear { min: 0, max: 7 }),
            macro_ff_bias: IntParam::new("Formant Bias", 64, IntRange::Linear { min: 0, max: 127 }),
            macro_attack: IntParam::new("DCA Attack", 0, IntRange::Linear { min: 0, max: 127 }),
            macro_decay: IntParam::new("DCA Decay", 40, IntRange::Linear { min: 0, max: 127 }),
            macro_release: IntParam::new("DCA Release", 48, IntRange::Linear { min: 0, max: 127 }),
            macro_reverb: IntParam::new("Reverb Wet", 28, IntRange::Linear { min: 0, max: 100 }),
            fx_enable: BoolParam::new("Effects Rack", fx_en),
        }
    }
}

impl Default for K5000Params {
    fn default() -> Self {
        Self::new()
    }
}
