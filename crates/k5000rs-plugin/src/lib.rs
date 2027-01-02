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
pub mod xmod;

use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nih_plug::midi::MidiResult;
use nih_plug::prelude::*;
use zerosize_xmod::{Format, LateInput, Later, Studio, Wait};

use crate::engine::{
    Engine, EngineStatus, MidiEvent, Shared, AUDIO_RING_CAP, BLOCK_FRAMES, NATIVE_SAMPLE_RATE,
    TARGET_LEAD_FRAMES,
};
use crate::params::K5000Params;
use crate::resampler::StereoResampler;
use crate::xmod::Moment;

const OFFLINE_WAIT_LIMIT: Duration = Duration::from_secs(10);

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
    /// Ring-buffer latency in host samples, without the wait.
    own_latency: u32,
    /// While a route moves the synth, it plays this much later, so that the route arrives on time.
    wait: Wait,
    /// Host samples so far.
    played: u64,
    late: Later<Late>,
    late_gain: LateInput,
    studio: fn() -> Studio,
}

/// What the plugin passes on without a MIDI event, and what has to wait as well.
#[derive(Clone, Copy, Debug)]
enum Late {
    Cutoff(i32),
    Resonance(i32),
    FormantBias(i32),
    Attack(i32),
    Decay(i32),
    Release(i32),
    Reverb(i32),
    FxEnable(bool),
    Program(u8),
}

impl Default for K5000Plugin {
    fn default() -> Self {
        Self::new(zerosize_xmod_link::studio)
    }
}

impl K5000Plugin {
    /// `studio` is where the other synths are; it is asked for when the host starts the plugin.
    #[must_use]
    pub fn new(studio: fn() -> Studio) -> Self {
        let shared = Shared::new();
        let params = Arc::new(K5000Params::with_seat(shared.xmod.clone()));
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
            own_latency: 0,
            wait: Wait::default(),
            played: 0,
            late: Later::new(1024),
            late_gain: LateInput::new(),
            studio,
        }
    }

    #[must_use]
    pub fn parameters(&self) -> &K5000Params {
        &self.params
    }

    #[must_use]
    pub fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    #[inline]
    fn sync_cached_macros(&mut self) {
        self.last_cutoff = self.params.macro_cutoff.value();
        self.last_reso = self.params.macro_reso.value();
        self.last_ff_bias = self.params.macro_ff_bias.value();
        self.last_attack = self.params.macro_attack.value();
        self.last_decay = self.params.macro_decay.value();
        self.last_release = self.params.macro_release.value();
        self.last_reverb = self.params.macro_reverb.value();
        self.last_fx_enable = self.params.fx_enable.value();
    }

    fn wait_for_boot_if_offline(&self) {
        if !self.offline {
            return;
        }
        let start = Instant::now();
        while (matches!(
            self.shared.status(),
            EngineStatus::Idle | EngineStatus::Booting
        ) || self.shared.restoring_initial.load(Ordering::Acquire))
            && start.elapsed() < OFFLINE_WAIT_LIMIT
        {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Passes on the DAW macros that were moved, after `wait` host samples. Returns whether any is due now.
    #[inline]
    fn sync_daw_macros(&mut self, wait: u32) -> bool {
        let due = self.played + u64::from(wait);
        let (params, late) = (&self.params, &mut self.late);
        let mut note = |last: &mut i32, now: i32, change: fn(i32) -> Late| {
            if *last != now && late.push(due, change(now)).is_ok() {
                *last = now;
            }
        };
        note(
            &mut self.last_cutoff,
            params.macro_cutoff.value(),
            Late::Cutoff,
        );
        note(
            &mut self.last_reso,
            params.macro_reso.value(),
            Late::Resonance,
        );
        note(
            &mut self.last_ff_bias,
            params.macro_ff_bias.value(),
            Late::FormantBias,
        );
        note(
            &mut self.last_attack,
            params.macro_attack.value(),
            Late::Attack,
        );
        note(
            &mut self.last_decay,
            params.macro_decay.value(),
            Late::Decay,
        );
        note(
            &mut self.last_release,
            params.macro_release.value(),
            Late::Release,
        );
        note(
            &mut self.last_reverb,
            params.macro_reverb.value(),
            Late::Reverb,
        );
        let fx_enable = params.fx_enable.value();
        if fx_enable != self.last_fx_enable && late.push(due, Late::FxEnable(fx_enable)).is_ok() {
            self.last_fx_enable = fx_enable;
        }
        self.pass_on_late(self.played + 1)
    }

    /// Passes on what is due before host sample `end`.
    fn pass_on_late(&mut self, end: u64) -> bool {
        let shared = &self.shared;
        let (mut dirty, mut any) = (false, false);
        while let Some((_, change)) = self.late.pop_before(end) {
            any = true;
            let (slot, value) = match change {
                Late::Cutoff(v) => (&shared.daw_macro_cutoff, v),
                Late::Resonance(v) => (&shared.daw_macro_reso, v),
                Late::FormantBias(v) => (&shared.daw_macro_ff_bias, v),
                Late::Attack(v) => (&shared.daw_macro_attack, v),
                Late::Decay(v) => (&shared.daw_macro_decay, v),
                Late::Release(v) => (&shared.daw_macro_release, v),
                Late::Reverb(v) => (&shared.daw_macro_reverb, v),
                Late::FxEnable(on) => (&shared.daw_fx_enable, i32::from(on)),
                Late::Program(n) => {
                    shared.pending_bank_a_pc.store(n.into(), Ordering::Release);
                    continue;
                }
            };
            slot.store(value, Ordering::Release);
            dirty = true;
        }
        if dirty {
            shared.daw_macro_dirty.store(true, Ordering::Release);
        }
        any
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
    const VENDOR: &'static str = "Zerosize Audio";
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

        // Size ring-buffer lead to cover the host's max buffer size + 128-frame scheduling headroom
        // without underruns (512 native frames / ~11.6 ms for <=384 buffers, scaling cleanly for 512/1024/2048).
        let max_buf_native = ((buffer_config.max_buffer_size as f64) * (NATIVE_SAMPLE_RATE as f64)
            / (self.host_rate as f64))
            .ceil() as usize;
        let lead_native = ((max_buf_native + 128)
            .max(TARGET_LEAD_FRAMES)
            .div_ceil(BLOCK_FRAMES)
            * BLOCK_FRAMES)
            .min(AUDIO_RING_CAP / 2);
        self.shared
            .lead_frames
            .store(lead_native as u32, Ordering::Release);

        // Report exact ring-buffer latency to DAW for accurate realtime & offline PDC
        let latency_host = ((lead_native as f64) * (self.host_rate as f64)
            / (NATIVE_SAMPLE_RATE as f64))
            .round() as u32;
        self.own_latency = latency_host;
        let format = Format {
            host_rate: self.host_rate.into(),
            engine_rate: NATIVE_SAMPLE_RATE.into(),
            host_buffer: buffer_config.max_buffer_size.max(1) as usize,
            engine_buffer: BLOCK_FRAMES,
        };
        self.wait = self.shared.xmod.prepare(self.studio, format);
        context.set_latency_samples(self.own_latency + self.wait.frames());

        // Snapshot restored DAW macro values so the first process() call does not treat
        // project-restored parameter values as live automation and overwrite per-source edits.
        self.pass_on_late(u64::MAX);
        self.sync_cached_macros();
        self.shared
            .macros_resync_needed
            .store(false, Ordering::Release);

        let mut settings = self
            .params
            .settings
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        // Always honor the DAW-persisted fx_enable parameter on cold boot and re-init
        let fx_en = self.params.fx_enable.value();
        settings.enable_fx = fx_en;
        let (saved_bank_a_idx, saved_patch) = self.params.saved_project.read_bank_and_patch();

        if self.engine.is_none() {
            // Drain any stale Control items queued before first spawn
            while self.shared.control.pop().is_some() {}
            self.engine = Some(Engine::spawn_with_state(
                self.shared.clone(),
                settings,
                saved_bank_a_idx,
                saved_patch,
            ));
            self.shared.engine_spawned.store(true, Ordering::Release);
        } else if let Some(ref eng) = self.engine {
            // Re-initialization (e.g. host sample-rate / buffer-size change or preset recall):
            // keep live patch intact while ensuring fx_enable matches restored param state.
            self.shared
                .push_control(crate::engine::Control::SetEnableFx(fx_en));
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
            }
            // Signal worker lock-free to flush stale MIDI, silence voices, and clear FX tails
            self.shared.pending_reset.store(true, Ordering::Release);
            self.shared.wake_try();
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

        if self
            .shared
            .macros_resync_needed
            .swap(false, Ordering::AcqRel)
        {
            // What was moved before the project came belongs to the old one.
            self.late.clear();
            self.sync_cached_macros();
            let fx_en = self.params.fx_enable.value();
            self.shared
                .daw_fx_enable
                .store(if fx_en { 1 } else { 0 }, Ordering::Release);
            self.shared.daw_macro_dirty.store(true, Ordering::Release);
        }
        let wait = self.wait.frames();
        // The host hears of it only when it changes.
        context.set_latency_samples(self.own_latency + wait);
        let mut woke = self.sync_daw_macros(wait) || !self.shared.control.is_empty();

        // Forward sample-accurate MIDI events to the FR30 UART0 MIDI queue (zero locks/allocations).
        // Stamp relative to `consumed + lead_frames` so sub-block offsets align with the worker's
        // current `produced_frames` frontier (and match reported DAW PDC).
        let base_stamp = self.shared.consumed.load(Ordering::Relaxed);
        let lead_native = self.shared.lead_frames.load(Ordering::Acquire) as u64;
        let rate_ratio = (NATIVE_SAMPLE_RATE as f64) / (self.host_rate as f64);
        let now = base_stamp + lead_native + (f64::from(wait) * rate_ratio).round() as u64;
        if let Some(eng) = &mut self.engine {
            let macros = self.params.macros();
            let moment = Moment::new(now, context.transport(), macros, self.offline);
            let _ = eng.moments.push(moment);
        }
        while let Some(event) = context.next_event() {
            let offset_native = ((event.timing() as f64) * rate_ratio).round() as u64;
            let stamp = now.saturating_add(offset_native);
            let midi_bytes: Option<([u8; 3], u8)> = match event {
                NoteEvent::NoteOn { note, velocity, .. } => {
                    if note > 127 {
                        None
                    } else {
                        let vel = ((velocity * 127.0).round() as i32).clamp(1, 127) as u8;
                        Some(([0x90, note, vel], 3))
                    }
                }
                NoteEvent::NoteOff { note, velocity, .. } => {
                    if note > 127 {
                        // CLAP wildcard key = -1 -> All Notes Off
                        Some(([0xB0, 123, 0], 3))
                    } else {
                        let vel = ((velocity * 127.0).round() as i32).clamp(0, 127) as u8;
                        Some(([0x80, note, vel], 3))
                    }
                }
                NoteEvent::Choke { note, .. } => {
                    if note > 127 {
                        // CLAP wildcard choke all -> All Notes Off
                        Some(([0xB0, 123, 0], 3))
                    } else {
                        Some(([0x80, note, 0], 3))
                    }
                }
                NoteEvent::PolyPressure { note, pressure, .. } => {
                    let val = ((pressure * 127.0).round() as i32).clamp(0, 127) as u8;
                    if note > 127 {
                        // CLAP wildcard poly pressure -> Channel Pressure
                        Some(([0xD0, val, 0], 2))
                    } else {
                        Some(([0xA0, note, val], 3))
                    }
                }
                NoteEvent::MidiProgramChange { program, .. } => {
                    let due = self.played + u64::from(wait);
                    if self.late.push(due, Late::Program(program & 63)).is_ok() {
                        woke |= self.pass_on_late(self.played + 1);
                    }
                    None
                }
                other => match other.as_midi() {
                    Some(MidiResult::Basic(mut bytes)) => {
                        let status = bytes[0];
                        // Map channel voice messages to MIDI Ch 1 (omni receive in K5000W Single Mode)
                        // and mask data bytes to 7-bit so CLAP wildcard values never become 0xFF Reset.
                        if (0x80..0xF0).contains(&status) {
                            bytes[0] = status & 0xF0;
                            bytes[1] &= 0x7F;
                            bytes[2] &= 0x7F;
                        } else if status == 0xFF {
                            continue;
                        }
                        let len = match bytes[0] & 0xF0 {
                            0xC0 | 0xD0 => 2,
                            _ => 3,
                        };
                        Some((bytes, len))
                    }
                    _ => None,
                },
            };
            if let Some((data, len)) = midi_bytes {
                if let Some(ref mut eng) = self.engine {
                    let _ = eng.midi.push(MidiEvent { stamp, data, len });
                    woke = true;
                }
            }
        }

        self.played += frames as u64;
        if frames > 0 {
            if let Some(ref eng) = self.engine {
                if self.offline || eng.audio.slots() <= frames {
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
        let late_gain = &mut self.late_gain;

        for mut channel_samples in buffer.iter_samples() {
            let gain = master_gain.smoothed.next();
            let [gain, _] = late_gain.next([gain; 2], wait);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macros_and_programs_wait_as_long_as_the_notes() {
        for wait in [0, 512] {
            let mut plugin = K5000Plugin::new(Studio::loopback);
            let moved = |plugin: &K5000Plugin| {
                let shared = &plugin.shared;
                (
                    shared.daw_macro_cutoff.load(Ordering::Relaxed),
                    shared.daw_fx_enable.load(Ordering::Relaxed),
                    shared.pending_bank_a_pc.load(Ordering::Relaxed),
                )
            };
            // As if the host had just moved them.
            plugin.last_cutoff = 1;
            plugin.last_fx_enable = !plugin.last_fx_enable;
            plugin.late.push(wait, Late::Program(7)).unwrap();
            let now = (
                plugin.params.macro_cutoff.value(),
                i32::from(plugin.params.fx_enable.value()),
                7,
            );
            for block in 0..4 {
                plugin.sync_daw_macros(wait as u32);
                let due = block * 256 >= wait;
                let want = if due { now } else { (-1, -1, -1) };
                assert_eq!(moved(&plugin), want, "{wait} {block}");
                assert_eq!(
                    plugin.shared.daw_macro_dirty.load(Ordering::Relaxed),
                    due,
                    "{wait} {block}"
                );
                plugin.played += 256;
            }
        }
    }
}
