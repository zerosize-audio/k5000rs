//! DAW-automatable parameters & persistent state for `k5000rs`.

use std::sync::{Arc, RwLock};

use nih_plug::params::persist::PersistentField;
use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use serde::{Deserialize, Serialize};

use crate::engine::{Control, Shared};
use crate::os_files::{load_settings, PluginSettings};
use crate::patch::SinglePatch;
use crate::xmod::Seat;

/// Native design canvas size (identical 4:3 Swiss grid proportions to Bluebox).
pub const DESIGN_SIZE: (u32, u32) = (1280, 960);
/// Default logical window size when opened in a DAW (800 × 600, matching Bluebox so it fits comfortably in REAPER/Logic/Ableton without clipping; resizable via grip or SETUP).
pub const EDITOR_SIZE: (u32, u32) = (800, 600);

/// DAW project-persisted patch state: remembers the Bank A program slot, every
/// manual edit or randomization, and any imported User Bank (`.KAA`/`.SYX`/`.ZIP`)
/// so saving & reopening a project restores the exact sound and bank view.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedProjectState {
    pub bank_a_idx: u8,
    pub patch: Option<SinglePatch>,
    #[serde(default)]
    pub imported_bank_name: Option<String>,
    #[serde(default)]
    pub imported_bank: Vec<SinglePatch>,
    #[serde(default)]
    pub imported_idx: Option<usize>,
}

/// Custom `PersistentField` wrapper that immediately notifies the running FR30 emulator
/// whenever the DAW restores project state (whether before or after `initialize()`).
pub struct SavedProjectField {
    inner: RwLock<SavedProjectState>,
    shared: RwLock<Option<Arc<Shared>>>,
}

impl Default for SavedProjectField {
    fn default() -> Self {
        Self::new()
    }
}

impl SavedProjectField {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(SavedProjectState::default()),
            shared: RwLock::new(None),
        }
    }

    pub fn attach_shared(&self, shared: Arc<Shared>) {
        if let Ok(mut g) = self.shared.write() {
            *g = Some(shared);
        }
    }

    pub fn read_clone(&self) -> SavedProjectState {
        self.inner.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Narrow read of `(bank_a_idx, patch)` without cloning a potentially large User Bank.
    pub fn read_bank_and_patch(&self) -> (u8, Option<SinglePatch>) {
        self.inner
            .read()
            .map(|g| (g.bank_a_idx, g.patch.clone()))
            .unwrap_or((0, None))
    }

    /// Narrow read of `imported_idx` without cloning the User Bank patches.
    pub fn read_imported_idx(&self) -> Option<usize> {
        self.inner.read().ok().and_then(|g| g.imported_idx)
    }

    pub fn write_patch(&self, bank_a_idx: u8, patch: SinglePatch) {
        if let Ok(mut g) = self.inner.write() {
            g.bank_a_idx = bank_a_idx;
            g.patch = Some(patch);
        }
    }

    pub fn write_imported_bank(
        &self,
        name: Option<String>,
        patches: Vec<SinglePatch>,
        idx: Option<usize>,
    ) {
        if let Ok(mut g) = self.inner.write() {
            g.imported_bank_name = name;
            g.imported_bank = patches;
            g.imported_idx = idx;
        }
    }

    pub fn write_imported_idx(&self, idx: Option<usize>) {
        if let Ok(mut g) = self.inner.write() {
            g.imported_idx = idx;
        }
    }

    pub fn update_imported_patch(&self, idx: usize, patch: SinglePatch) {
        if let Ok(mut g) = self.inner.write() {
            if let Some(slot) = g.imported_bank.get_mut(idx) {
                *slot = patch;
            }
        }
    }
}

impl<'a> PersistentField<'a, SavedProjectState> for SavedProjectField {
    fn set(&self, new_value: SavedProjectState) {
        let bank_a_idx = new_value.bank_a_idx;
        let to_restore = new_value.patch.clone();
        if let Ok(mut g) = self.inner.write() {
            *g = new_value;
        }
        if let Ok(sg) = self.shared.read() {
            if let Some(ref shared) = *sg {
                // Prevent the next process() call from interpreting restored DAW macro params
                // as live user tweaks and overwriting per-source patch parameters.
                shared
                    .macros_resync_needed
                    .store(true, std::sync::atomic::Ordering::Release);
                // Only push Control here if the worker thread is ALREADY running (DAW called
                // set_state() after initialize()). When set_state() runs before initialize(),
                // initialize() passes saved_project directly to spawn_with_state().
                if shared
                    .engine_spawned
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    if let Some(patch) = to_restore {
                        shared.push_control(Control::RestoreProject {
                            bank_a_idx,
                            patch: Box::new(patch),
                        });
                    } else {
                        shared
                            .restore_rev
                            .fetch_add(1, std::sync::atomic::Ordering::Release);
                        shared.push_control(Control::LoadBankAPatch(bank_a_idx));
                    }
                }
            }
        }
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&SavedProjectState) -> R,
    {
        let g = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Mirror live engine active_patch & bank_a_idx so headless DAW macro automation and
        // MIDI Program Changes persist accurately on project save even if the editor never opened.
        if let Ok(sg) = self.shared.read() {
            if let Some(ref shared) = *sg {
                if shared
                    .engine_spawned
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    if let Ok(live) = shared.active_patch.read() {
                        let snapshot = SavedProjectState {
                            bank_a_idx: shared
                                .current_bank_a_idx
                                .load(std::sync::atomic::Ordering::Relaxed)
                                as u8,
                            patch: Some(live.clone()),
                            imported_bank_name: g.imported_bank_name.clone(),
                            imported_bank: g.imported_bank.clone(),
                            imported_idx: g.imported_idx,
                        };
                        drop(live);
                        drop(g);
                        return f(&snapshot);
                    }
                }
            }
        }
        f(&g)
    }
}

#[derive(Params)]
pub struct K5000Params {
    #[persist = "editor-state"]
    pub editor_state: Arc<EguiState>,

    /// Machine-local OS/ROM/UI preferences backed by `settings.json` (intentionally NOT
    /// persisted inside DAW project chunks so reopening an older project never overwrites
    /// local `STMATE.SYS` or external `boot_rom.bin` / `pcm_rom.bin` paths with `"NOT SET"`).
    pub settings: RwLock<PluginSettings>,

    #[persist = "saved-project"]
    pub saved_project: SavedProjectField,

    /// The synth's id, name and routes.
    #[persist = "xmod"]
    pub xmod: Seat,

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

    #[id = "macro1"]
    pub macro1: FloatParam,
    #[id = "macro2"]
    pub macro2: FloatParam,
    #[id = "macro3"]
    pub macro3: FloatParam,
    #[id = "macro4"]
    pub macro4: FloatParam,
}

/// Moves nothing here; it is there for other synths to follow.
fn macro_param(name: &str) -> FloatParam {
    FloatParam::new(name, 0.0, FloatRange::Linear { min: 0.0, max: 1.0 })
        .with_unit(" %")
        .with_value_to_string(formatters::v2s_f32_percentage(0))
        .with_string_to_value(formatters::s2v_f32_percentage())
}

impl K5000Params {
    pub fn new() -> Self {
        Self::with_seat(Seat::default())
    }

    /// `xmod` is the seat of the synth that these belong to.
    pub fn with_seat(xmod: Seat) -> Self {
        let settings = load_settings();
        let fx_en = settings.enable_fx;
        Self {
            editor_state: EguiState::from_size(EDITOR_SIZE.0, EDITOR_SIZE.1),
            settings: RwLock::new(settings),
            saved_project: SavedProjectField::new(),
            xmod,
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
            macro1: macro_param("Macro 1"),
            macro2: macro_param("Macro 2"),
            macro3: macro_param("Macro 3"),
            macro4: macro_param("Macro 4"),
        }
    }

    pub fn macros(&self) -> [f32; 4] {
        [&self.macro1, &self.macro2, &self.macro3, &self.macro4].map(FloatParam::value)
    }
}

impl Default for K5000Params {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_project_state_roundtrips_with_user_bank_and_legacy_json() {
        // Legacy JSON without imported_bank* fields must still deserialize cleanly
        let legacy = r#"{"bank_a_idx":7,"patch":null}"#;
        let dec: SavedProjectState = serde_json::from_str(legacy).expect("legacy json");
        assert_eq!(dec.bank_a_idx, 7);
        assert!(dec.imported_bank.is_empty());
        assert_eq!(dec.imported_idx, None);

        // Full state with User Bank persists and restores cleanly
        let mut p = SinglePatch::default();
        p.set_name("USERPAD1");
        let full = SavedProjectState {
            bank_a_idx: 3,
            patch: Some(p.clone()),
            imported_bank_name: Some("PADS".into()),
            imported_bank: vec![p],
            imported_idx: Some(0),
        };
        let json = serde_json::to_string(&full).expect("serialize");
        let back: SavedProjectState = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.imported_bank_name.as_deref(), Some("PADS"));
        assert_eq!(back.imported_bank.len(), 1);
        assert_eq!(back.imported_bank[0].name(), "USERPAD1");
        assert_eq!(back.imported_idx, Some(0));
    }
}
