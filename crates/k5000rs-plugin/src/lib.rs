//! `k5000rs` — Kawai K5000W Additive & PCM Hardware Emulator Plugin (CLAP & VST3).
//!
//! Runs the unmodified Fujitsu FR30 OS v4.03 (`STMATE.SYS`), K018-FP additive ASIC,
//! K015-FP 32-voice tone generator & PCM ROM reader (defaulting to our built-in CC0 1.0
//! PCM ROM, with an integrated ROM Builder tab for custom WAVs or external dumps),
//! and MN19412A I2C effects & 7-band GEQ rack.

pub mod bg3d;
pub mod editor;
pub mod engine;
pub mod os_files;
pub mod params;
pub mod patch;
pub mod resampler;
pub mod scale;
pub mod wave_names;

use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nih_plug::midi::MidiResult;
use nih_plug::prelude::*;

use crate::engine::{Engine, EngineStatus, MidiEvent, Shared, NATIVE_SAMPLE_RATE, TARGET_LEAD_FRAMES};
use crate::params::{K5000Params, SavedProjectState};
use crate::resampler::StereoResampler;

const OFFLINE_WAIT_LIMIT: Duration = Duration::from_secs(2);

pub struct K5000Plugin {
    params: Arc<K5000Params>,
    shared: Arc<Shared>,
    engine: Option<Engine>,
    resampler: StereoResampler,
    host_rate: f32,
    offline: bool,
    // Cached DAW macro values for lock-free, allocation-free change detection in `process()`.
    last_cutoff: i32,
    last_reso: i32,
    last_ff_bias: i32,
    last_attack: i32,
    last_decay: i32,
    last_release: i32,
    last_reverb: i32,
    last_fx_enable: bool,
}

impl Default for K5000Plugin {
    fn default() -> Self {
        let params = Arc::new(K5000Params::new());
        let shared = Shared::new();
        params.saved_project.attach_shared(shared.clone());
        Self {
            last_cutoff: params.macro_cutoff.value(),
            last_reso: params.macro_reso.value(),
            last_ff_bias: params.macro_ff_bias.value(),
            last_attack: params.macro_attack.value(),
            last_decay: params.macro_decay.value(),
            last_release: params.macro_release.value(),
            last_reverb: params.macro_reverb.value(),
            last_fx_enable: params.fx_enable.value(),
            params,
            shared,
            engine: None,
            resampler: StereoResampler::new(NATIVE_SAMPLE_RATE as f64),
            host_rate: NATIVE_SAMPLE_RATE,
            offline: false,
        }
    }
}

impl K5000Plugin {
    fn wait_for_boot_if_offline(&self) {
        if !self.offline {
            return;
        }
        let start = Instant::now();
        while self.shared.status() == EngineStatus::Booting && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[inline]
    fn sync_daw_macros(&mut self) -> bool {
        let mut dirty = false;
        let cut = self.params.macro_cutoff.value();
        if cut != self.last_cutoff {
            self.last_cutoff = cut;
            self.shared.daw_macro_cutoff.store(cut, Ordering::Release);
            dirty = true;
        }
        let reso = self.params.macro_reso.value();
        if reso != self.last_reso {
            self.last_reso = reso;
            self.shared.daw_macro_reso.store(reso, Ordering::Release);
            dirty = true;
        }
        let ff_bias = self.params.macro_ff_bias.value();
        if ff_bias != self.last_ff_bias {
            self.last_ff_bias = ff_bias;
            self.shared.daw_macro_ff_bias.store(ff_bias, Ordering::Release);
            dirty = true;
        }
        let atk = self.params.macro_attack.value();
        if atk != self.last_attack {
            self.last_attack = atk;
            self.shared.daw_macro_attack.store(atk, Ordering::Release);
            dirty = true;
        }
        let dec = self.params.macro_decay.value();
        if dec != self.last_decay {
            self.last_decay = dec;
            self.shared.daw_macro_decay.store(dec, Ordering::Release);
            dirty = true;
        }
        let rel = self.params.macro_release.value();
        if rel != self.last_release {
            self.last_release = rel;
            self.shared.daw_macro_release.store(rel, Ordering::Release);
            dirty = true;
        }
        let rev = self.params.macro_reverb.value();
        if rev != self.last_reverb {
            self.last_reverb = rev;
            self.shared.daw_macro_reverb.store(rev, Ordering::Release);
            dirty = true;
        }
        let fx_en = self.params.fx_enable.value();
        if fx_en != self.last_fx_enable {
            self.last_fx_enable = fx_en;
            self.shared
                .daw_fx_enable
                .store(if fx_en { 1 } else { 0 }, Ordering::Release);
            dirty = true;
        }
        if dirty {
            self.shared.daw_macro_dirty.store(true, Ordering::Release);
        }
        dirty
    }
}

#[inline]
fn pull_frame(engine: Option<&mut Engine>, shared: &Shared, offline: bool) -> (f32, f32) {
    let Some(eng) = engine else {
        return (0.0, 0.0);
    };
    if let Ok(s) = eng.audio.pop() {
        shared.consumed.fetch_add(1, Ordering::Relaxed);
        return s;
    }
    if shared.status() != EngineStatus::Running {
        return (0.0, 0.0);
    }
    if !offline {
        shared.underruns.fetch_add(1, Ordering::Relaxed);
        return (0.0, 0.0);
    }
    // Offline bounce: wait briefly for worker thread to produce without dropping frames
    shared.wake_try();
    let start = Instant::now();
    let mut spins = 0u32;
    loop {
        if let Ok(s) = eng.audio.pop() {
            shared.consumed.fetch_add(1, Ordering::Relaxed);
            return s;
        }
        if shared.status() != EngineStatus::Running || start.elapsed() >= OFFLINE_WAIT_LIMIT {
            shared.underruns.fetch_add(1, Ordering::Relaxed);
            return (0.0, 0.0);
        }
        if spins < 8 {
            spins += 1;
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_micros(50));
        }
    }
}

impl Plugin for K5000Plugin {
    const NAME: &'static str = "k5000rs";
    const VENDOR: &'static str = "k5000rs";
    const URL: &'static str = "https://github.com/zerosize-audio/k5000rs";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: NonZeroU32::new(2),
        aux_input_ports: &[],
        aux_output_ports: &[],
        names: PortNames::const_default(),
    }];

    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        editor::create(self.params.clone(), self.shared.clone())
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        self.host_rate = buffer_config.sample_rate.max(8_000.0);
        self.shared.analyzer.set_sample_rate(self.host_rate);
        self.resampler = StereoResampler::new(self.host_rate as f64);
        self.offline = buffer_config.process_mode == ProcessMode::Offline;
        self.shared.offline.store(self.offline, Ordering::Release);

        // Report low ring-buffer latency to DAW for accurate PDC
        let latency_host = ((TARGET_LEAD_FRAMES as f64) * (self.host_rate as f64)
            / (NATIVE_SAMPLE_RATE as f64))
            .round() as u32;
        context.set_latency_samples(latency_host);

        let settings = self
            .params
            .settings
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let saved: SavedProjectState = self.params.saved_project.read_clone();

        if self.engine.is_none() {
            // Drain any RestoreProject queued by an earlier set_state() so ReloadFirmware runs first
            while self.shared.control.pop().is_some() {}
            self.engine = Some(Engine::spawn_with_state(
                self.shared.clone(),
                settings,
                saved.bank_a_idx,
                saved.patch,
            ));
        } else if let Some(ref eng) = self.engine {
            if let Some(p) = saved.patch {
                self.shared
                    .push_control(crate::engine::Control::RestoreProject {
                        bank_a_idx: saved.bank_a_idx,
                        patch: Box::new(p),
                    });
            }
            eng.wake();
        }
        self.wait_for_boot_if_offline();
        true
    }

    fn reset(&mut self) {
        self.resampler.reset();
        if let Some(ref mut eng) = self.engine {
            let mut drained = 0u64;
            while eng.audio.pop().is_ok() {
                drained += 1;
            }
            if drained > 0 {
                self.shared.consumed.fetch_add(drained, Ordering::Relaxed);
                eng.wake();
            }
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let frames = buffer.samples();
        let now_offline = context.process_mode() == ProcessMode::Offline;
        if now_offline != self.offline {
            self.offline = now_offline;
            self.shared.offline.store(now_offline, Ordering::Release);
        }
        if self.offline {
            self.wait_for_boot_if_offline();
        }

        let mut woke = self.sync_daw_macros() || !self.shared.control.is_empty();

        // Forward sample-accurate MIDI events to the FR30 UART0 MIDI queue (zero allocations)
        let base_stamp = self.shared.consumed.load(Ordering::Relaxed);
        let rate_ratio = (NATIVE_SAMPLE_RATE as f64) / (self.host_rate as f64);
        while let Some(event) = context.next_event() {
            if let Some(MidiResult::Basic(bytes)) = event.as_midi() {
                let offset_native = ((event.timing() as f64) * rate_ratio).round() as u64;
                let status = bytes[0];
                let len = match status & 0xF0 {
                    0xC0 | 0xD0 => 2,
                    _ => 3,
                };
                if let Some(ref mut eng) = self.engine {
                    let _ = eng.midi.push(MidiEvent {
                        stamp: base_stamp.saturating_add(offset_native),
                        data: bytes,
                        len,
                    });
                    woke = true;
                }
            }
        }

        if frames > 0 {
            if let Some(ref eng) = self.engine {
                if self.offline || eng.audio.slots() < frames {
                    woke = true;
                }
            }
        }
        if woke {
            self.shared.wake_try();
        }

        let engine_opt = &mut self.engine;
        let shared = &self.shared;
        let offline = self.offline;
        let resampler = &mut self.resampler;
        let master_gain = &self.params.master_gain;

        for mut channel_samples in buffer.iter_samples() {
            let gain = master_gain.smoothed.next();
            let (l, r) = resampler.next_frame(|| pull_frame(engine_opt.as_mut(), shared, offline));
            let ol = (l * gain).clamp(-2.0, 2.0);
            let or = (r * gain).clamp(-2.0, 2.0);
            shared.analyzer.push(ol, or);
            let mut it = channel_samples.iter_mut();
            if let Some(out_l) = it.next() {
                *out_l = ol;
            }
            if let Some(out_r) = it.next() {
                *out_r = or;
            }
        }

        if frames > 0 {
            self.shared.wake_try();
        }

        ProcessStatus::KeepAlive
    }
}

impl ClapPlugin for K5000Plugin {
    const CLAP_ID: &'static str = "com.k5000rs.k5000rs";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Kawai K5000W Additive & PCM Hardware Emulator (FR30 + K018-FP + K015-FP)");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Synthesizer,
        ClapFeature::Stereo,
    ];
}

impl Vst3Plugin for K5000Plugin {
    const VST3_CLASS_ID: [u8; 16] = *b"K5000RS_SYNTH_V1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Instrument,
        Vst3SubCategory::Synth,
        Vst3SubCategory::Stereo,
    ];
}

nih_export_clap!(K5000Plugin);

#[allow(
    unknown_lints,
    semicolon_in_expressions_from_macros,
    semicolon_in_expressions_from_non_local_macros
)]
mod vst3_export {
    use super::K5000Plugin;
    use nih_plug::nih_export_vst3;
    nih_export_vst3!(K5000Plugin);
}
