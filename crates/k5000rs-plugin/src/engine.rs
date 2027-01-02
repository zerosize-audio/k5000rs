//! Dedicated real-time Kawai K5000W hardware emulator worker thread & lock-free audio/MIDI bridge.
//!
//! Runs the unmodified Fujitsu FR30 OS v4.03 (`STMATE.SYS`), K018-FP additive ASIC, K015-FP
//! 32-voice tone generator + PCM ROM reader, and MN19412A FX/EQ rack off the DAW audio thread.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_queue::SegQueue;
use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::os_files::{locate_firmware, resolve_roms, PluginSettings};
use crate::patch::{
    add_idx, parse_bank_a_catalog, src_idx, sysex_add_common, sysex_common, sysex_reverb,
    sysex_source, sysex_source_wave, AdditiveKit, BankAEntry, HarmonicEnv, SinglePatch,
};
use crate::xmod::{Moment, Patched, Renderer, Seat};

pub const NATIVE_SAMPLE_RATE: f32 = 44_100.0;
pub const CPU_HZ: f64 = 20_000_000.0;
pub const BLOCK_FRAMES: usize = 32;
pub const PERIPH_BATCH_CYCLES: u32 = 4096;
pub const TARGET_LEAD_FRAMES: usize = 512; // ~11.6 ms low-latency ring lead
pub const AUDIO_RING_CAP: usize = 16_384;
pub const MIDI_RING_CAP: usize = 2_048;
/// Host blocks that the clock may be ahead of the worker, also while the synth waits for others.
const MOMENTS: usize = 1024;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineStatus {
    Idle = 0,
    NoFirmware = 1,
    Booting = 2,
    Running = 3,
    Failed = 4,
}

impl EngineStatus {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::NoFirmware,
            2 => Self::Booting,
            3 => Self::Running,
            4 => Self::Failed,
            _ => Self::Idle,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MidiEvent {
    pub stamp: u64,
    pub data: [u8; 3],
    pub len: u8,
}

pub enum Control {
    ReloadFirmware(PluginSettings),
    RebuildRom(PluginSettings),
    LoadBankAPatch(u8),
    RestoreProject {
        bank_a_idx: u8,
        patch: Box<SinglePatch>,
    },
    SendSysex(Vec<u8>),
    SendMidi([u8; 3]),
    ApplyFullPatch {
        prev: Box<SinglePatch>,
        next: Box<SinglePatch>,
    },
    SetEnableFx(bool),
    AuditionNote {
        note: u8,
        velocity: u8,
    },
    AuditionOff {
        note: u8,
    },
    Panic,
    Stop,
}

/// Power-of-two lock-free stereo audio ring buffer for the live `ANALYZER` tab
/// (16384 frames ≈ 341 ms at 48 kHz: covers 4096-pt FFT, 200 ms RMS/correlation, and scope trigger).
pub const ANALYZER_RING_LEN: usize = 16384;
const ANALYZER_RING_MASK: usize = ANALYZER_RING_LEN - 1;

pub struct AnalyzerRing {
    l: Box<[AtomicU32]>,
    r: Box<[AtomicU32]>,
    write_pos: AtomicU64,
    sample_rate_hz: AtomicU32,
}

impl Default for AnalyzerRing {
    fn default() -> Self {
        Self::new()
    }
}

impl AnalyzerRing {
    pub fn new() -> Self {
        let make = || {
            (0..ANALYZER_RING_LEN)
                .map(|_| AtomicU32::new(0))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        };
        Self {
            l: make(),
            r: make(),
            write_pos: AtomicU64::new(0),
            sample_rate_hz: AtomicU32::new(44_100),
        }
    }

    #[inline]
    pub fn set_sample_rate(&self, hz: f32) {
        let clamped = hz.round().clamp(8_000.0, 384_000.0) as u32;
        self.sample_rate_hz.store(clamped, Ordering::Relaxed);
    }

    #[inline]
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate_hz.load(Ordering::Relaxed).max(8_000) as f32
    }

    /// Lock-free single-producer push from the audio thread (`process()`).
    #[inline]
    pub fn push(&self, left: f32, right: f32) {
        let wp = self.write_pos.load(Ordering::Relaxed);
        let idx = (wp as usize) & ANALYZER_RING_MASK;
        self.l[idx].store(left.to_bits(), Ordering::Relaxed);
        self.r[idx].store(right.to_bits(), Ordering::Relaxed);
        self.write_pos.store(wp.wrapping_add(1), Ordering::Release);
    }

    /// Lock-free snapshot of the most recent `dst_l.len()` stereo samples in chronological order.
    pub fn snapshot_latest(&self, dst_l: &mut [f32], dst_r: &mut [f32]) -> u64 {
        let n = dst_l.len().min(dst_r.len()).min(ANALYZER_RING_LEN);
        let wp = self.write_pos.load(Ordering::Acquire);
        let start = wp.wrapping_sub(n as u64);
        for i in 0..n {
            let idx = (start.wrapping_add(i as u64) as usize) & ANALYZER_RING_MASK;
            dst_l[i] = f32::from_bits(self.l[idx].load(Ordering::Relaxed));
            dst_r[i] = f32::from_bits(self.r[idx].load(Ordering::Relaxed));
        }
        wp
    }
}

pub struct Shared {
    pub status: AtomicU8,
    pub consumed: AtomicU64,
    pub underruns: AtomicU64,
    pub rt_speed_x100: AtomicU32,
    pub active_voices: AtomicU32,
    pub additive_voices: AtomicU32,
    pub pcm_voices: AtomicU32,
    pub peak_l_x1000: AtomicU32,
    pub peak_r_x1000: AtomicU32,
    pub mn19412_tx: AtomicU64,
    pub offline: AtomicBool,
    /// Dynamic ring lead in native 44.1 kHz frames (matches reported DAW PDC, >= max buffer size).
    pub lead_frames: AtomicU32,
    /// True once `Engine::spawn_with_state` has launched the worker thread.
    pub engine_spawned: AtomicBool,
    /// True while initial boot + optional initial `RestoreProject` are still completing.
    pub restoring_initial: AtomicBool,
    /// Lock-free reset signal set by `Plugin::reset()` so the worker flushes MIDI/voices/FX.
    pub pending_reset: AtomicBool,
    /// Set by `SavedProjectField::set()` so `process()` re-syncs cached DAW macro values
    /// without overwriting the restored patch's per-source parameters.
    pub macros_resync_needed: AtomicBool,
    /// Lock-free, allocation-free MIDI Program Change slot queued from `process()` (`-1` = none).
    pub pending_bank_a_pc: AtomicI32,
    pub patch_rev: AtomicU64,
    /// Bumped ONLY when a new program is loaded / booted (resets the editor's "reference" baseline).
    pub program_rev: AtomicU64,
    /// Bumped ONLY on DAW project/preset state restore so the editor unconditionally syncs User Bank.
    pub restore_rev: AtomicU64,
    pub current_bank_a_idx: AtomicU32,
    pub daw_macro_dirty: AtomicBool,
    pub daw_macro_cutoff: AtomicI32,
    pub daw_macro_reso: AtomicI32,
    pub daw_macro_ff_bias: AtomicI32,
    pub daw_macro_attack: AtomicI32,
    pub daw_macro_decay: AtomicI32,
    pub daw_macro_release: AtomicI32,
    pub daw_macro_reverb: AtomicI32,
    pub daw_fx_enable: AtomicI32,
    pub control: SegQueue<Control>,
    pub fw_label: Mutex<String>,
    pub rom_label: Mutex<String>,
    pub last_error: Mutex<Option<String>>,
    pub bank_a: RwLock<Vec<BankAEntry>>,
    pub active_patch: RwLock<SinglePatch>,
    pub firmware_bytes: RwLock<Option<Vec<u8>>>,
    pub analyzer: AnalyzerRing,
    /// The synth's place among all that modulate each other.
    pub xmod: Seat,
    wake_flag: AtomicBool,
    worker_thread: OnceLock<thread::Thread>,
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            status: AtomicU8::new(EngineStatus::Idle as u8),
            consumed: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            rt_speed_x100: AtomicU32::new(0),
            active_voices: AtomicU32::new(0),
            additive_voices: AtomicU32::new(0),
            pcm_voices: AtomicU32::new(0),
            peak_l_x1000: AtomicU32::new(0),
            peak_r_x1000: AtomicU32::new(0),
            mn19412_tx: AtomicU64::new(0),
            offline: AtomicBool::new(false),
            lead_frames: AtomicU32::new(TARGET_LEAD_FRAMES as u32),
            engine_spawned: AtomicBool::new(false),
            restoring_initial: AtomicBool::new(false),
            pending_reset: AtomicBool::new(false),
            macros_resync_needed: AtomicBool::new(false),
            pending_bank_a_pc: AtomicI32::new(-1),
            patch_rev: AtomicU64::new(1),
            program_rev: AtomicU64::new(1),
            restore_rev: AtomicU64::new(1),
            current_bank_a_idx: AtomicU32::new(0),
            daw_macro_dirty: AtomicBool::new(false),
            daw_macro_cutoff: AtomicI32::new(-1),
            daw_macro_reso: AtomicI32::new(-1),
            daw_macro_ff_bias: AtomicI32::new(-1),
            daw_macro_attack: AtomicI32::new(-1),
            daw_macro_decay: AtomicI32::new(-1),
            daw_macro_release: AtomicI32::new(-1),
            daw_macro_reverb: AtomicI32::new(-1),
            daw_fx_enable: AtomicI32::new(-1),
            control: SegQueue::new(),
            fw_label: Mutex::new("NOT LOADED".into()),
            rom_label: Mutex::new("CC0 1.0 DEFAULT (READY ON OS LOAD)".into()),
            last_error: Mutex::new(None),
            bank_a: RwLock::new(Vec::new()),
            active_patch: RwLock::new(SinglePatch::default()),
            firmware_bytes: RwLock::new(None),
            analyzer: AnalyzerRing::new(),
            xmod: Seat::default(),
            wake_flag: AtomicBool::new(false),
            worker_thread: OnceLock::new(),
        })
    }

    #[inline]
    pub fn status(&self) -> EngineStatus {
        EngineStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    pub fn push_control(&self, ctrl: Control) {
        self.control.push(ctrl);
        self.wake();
    }

    /// Lock-free, allocation-free wakeup via `Thread::unpark()` (zero mutexes, zero lost wakeups).
    #[inline]
    pub fn wake(&self) {
        self.wake_flag.store(true, Ordering::Release);
        if let Some(t) = self.worker_thread.get() {
            t.unpark();
        }
    }

    /// Non-blocking wakeup safe for the DAW audio thread (zero locks, allocations, or lost wakeups).
    #[inline]
    pub fn wake_try(&self) {
        self.wake();
    }

    fn wait_timeout(&self, dur: Duration) {
        if self.wake_flag.swap(false, Ordering::AcqRel) {
            return;
        }
        thread::park_timeout(dur);
        // Consume any wake token that woke us cleanly, without overwriting future wakeups if
        // another wake arrives after park_timeout returns (next iteration checks wake_flag).
        self.wake_flag.swap(false, Ordering::AcqRel);
    }
}

pub struct Engine {
    pub audio: Consumer<(f32, f32)>,
    pub midi: Producer<MidiEvent>,
    /// Where the song is, once for each host block.
    pub moments: Producer<Moment>,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn spawn(shared: Arc<Shared>, initial_settings: PluginSettings) -> Self {
        Self::spawn_with_state(shared, initial_settings, 0, None)
    }

    pub fn spawn_with_state(
        shared: Arc<Shared>,
        initial_settings: PluginSettings,
        saved_bank_a_idx: u8,
        saved_patch: Option<SinglePatch>,
    ) -> Self {
        let (audio_prod, audio_cons) = RingBuffer::<(f32, f32)>::new(AUDIO_RING_CAP);
        let (midi_prod, midi_cons) = RingBuffer::<MidiEvent>::new(MIDI_RING_CAP);
        let (moments, song) = RingBuffer::new(MOMENTS);

        // Mark Booting synchronously before spawning so offline bounces never race on Idle
        shared
            .status
            .store(EngineStatus::Booting as u8, Ordering::Release);
        shared.push_control(Control::ReloadFirmware(initial_settings));
        if let Some(patch) = saved_patch {
            shared.restoring_initial.store(true, Ordering::Release);
            shared.push_control(Control::RestoreProject {
                bank_a_idx: saved_bank_a_idx,
                patch: Box::new(patch),
            });
        } else if saved_bank_a_idx != 0 {
            shared.restoring_initial.store(true, Ordering::Release);
            shared.push_control(Control::LoadBankAPatch(saved_bank_a_idx));
        }

        let s_clone = shared.clone();
        let handle = thread::Builder::new()
            .name("k5000rs-emu".into())
            .spawn(move || worker_main(s_clone, audio_prod, midi_cons, song))
            .expect("spawn k5000rs emulator worker thread");

        Self {
            audio: audio_cons,
            midi: midi_prod,
            moments,
            shared,
            handle: Some(handle),
        }
    }

    #[inline]
    pub fn wake(&self) {
        self.shared.wake();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.push_control(Control::Stop);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[inline]
pub(crate) fn step_cpu_cycles(cpu: &mut Fr30, bus: &mut K5000Bus, run_cyc: u64) {
    let target = cpu.cycles + run_cyc;
    while cpu.cycles < target {
        let cap = (target - cpu.cycles).min(PERIPH_BATCH_CYCLES as u64) as u32;
        let batch = bus.max_safe_batch_cycles(cap);
        let elapsed = cpu.run_batch(bus, batch);
        bus.tick_peripherals(cpu, elapsed);
    }
    if bus.fx_dirty {
        bus.sync_fx();
    }
}

/// Returns true if a 14-byte Kawai K5000 Single Parameter Change SysEx message triggers
/// internal edit-buffer / additive-kit reallocation in `STMATE.SYS` (`common[11]` source count
/// or `source[0x1C]` wave select), which requires extra FR30 main-loop cycles to complete.
#[inline]
fn is_structural_sysex(msg: &[u8]) -> bool {
    msg.len() >= 14
        && msg[0] == 0xF0
        && msg[1] == 0x40
        && msg[3] == 0x10
        && msg[6] == 0x01
        && ((msg[7] == 0x00 && msg[10] == 11) || (msg[7] == 0x01 && msg[10] == 0x1C))
}

/// Feed a stream of 14-byte Kawai K5000 SysEx messages into UART0 one message at a time,
/// stepping the FR30 CPU until UART0 has drained every byte + processed the SysEx handler so
/// `STMATE.SYS`'s internal RX ringbuffer never overflows (even across source-count/wave reallocs).
pub fn send_sysex_drained_paced(
    cpu: &mut Fr30,
    bus: &mut K5000Bus,
    bytes: &[u8],
    normal_settle_cycles: u64,
) {
    if bytes.is_empty() {
        return;
    }
    let chunk_sz = if bytes.len().is_multiple_of(14) {
        14
    } else {
        56
    };
    for chunk in bytes.chunks(chunk_sz) {
        bus.push_midi(chunk);
        // 31,250 baud @ 20 MHz = 6,400 cycles/byte; drain UART0 FIFO + give main loop headroom
        let mut guard = 0usize;
        while !bus.midi_rx_queue.is_empty() && guard < 200 {
            step_cpu_cycles(cpu, bus, 32_000);
            guard += 1;
        }
        let settle = if is_structural_sysex(chunk) {
            450_000
        } else {
            normal_settle_cycles
        };
        step_cpu_cycles(cpu, bus, settle);
    }
    bus.sync_fx();
}

#[inline]
fn send_sysex_drained(cpu: &mut Fr30, bus: &mut K5000Bus, bytes: &[u8]) {
    send_sysex_drained_paced(cpu, bus, bytes, 100_000);
}

/// Apply a complete `SinglePatch` (e.g. `.KAA` bank patch, `.KA1` / `.SYX` import, Randomize,
/// Undo, Init, or DAW project restore) into unmodified `STMATE.SYS` using genuine Kawai K5000
/// SysEx messages, with two-phase structural reallocation + live Work RAM verification so zero
/// source/filter/amp/FX parameters are ever dropped.
pub fn apply_full_patch_to_machine(
    cpu: &mut Fr30,
    bus: &mut K5000Bus,
    prev: &SinglePatch,
    next: &SinglePatch,
) {
    // The OS keeps the performance CCs as offsets (64 = none) on top of whatever patch is loaded.
    // Only a Program Change clears them, so the last patch's offsets must be recentred here.
    bus.push_midi(&[
        0xB0, 74, 64, 0xB0, 71, 64, 0xB0, 73, 64, 0xB0, 75, 64, 0xB0, 72, 64,
    ]);

    // Phase 1: Inspect live Work RAM and send structural changes (`num_sources`, `source_wave`)
    // first so `STMATE.SYS` reallocates source slots & additive kit pointers before parameter writes.
    let mut live_before = SinglePatch::default();
    live_before.sync_from_work_ram(&*bus.work_ram);
    let prev_live_nsrc = live_before.common.num_sources() as usize;
    let next_nsrc = next.common.num_sources() as usize;

    let mut phase1 = Vec::with_capacity(7 * 14);
    if prev_live_nsrc != next_nsrc {
        phase1.extend_from_slice(&sysex_common(11, next_nsrc as u8));
    }
    let mut force_add_kit = [false; 6];
    for (s, force_slot) in force_add_kit.iter_mut().enumerate().take(next_nsrc) {
        let was_active = s < prev_live_nsrc;
        let prev_wave = live_before.sources[s].wave_id();
        let next_wave = next.sources[s].wave_id();
        if !was_active || prev_wave != next_wave {
            phase1.extend_from_slice(&sysex_source_wave(s as u8, next_wave));
        }
        // Whenever a source newly becomes Additive (or newly activates as Additive), `STMATE.SYS`
        // initializes its Work RAM kit buffer — force sending the full additive kit in Phase 2.
        if next.sources[s].is_additive() && (!was_active || prev_wave < 512) {
            *force_slot = true;
        }
    }
    if !phase1.is_empty() {
        bus.push_midi(&[0xB0, 123, 0]);
        send_sysex_drained_paced(cpu, bus, &phase1, 450_000);
        bus.synth.reset_voices();
    }

    // Phase 2: Re-read live Work RAM after reallocation and send the exact parameter diff.
    let mut base = prev.clone();
    base.sync_from_work_ram(&*bus.work_ram);
    for (s, &force) in force_add_kit.iter().enumerate().take(next_nsrc) {
        if force {
            // Sentinel invalid bytes guarantee `diff_sysex_stream` emits every additive kit byte.
            base.add_kits[s] = AdditiveKit {
                params: vec![0xFF; 36],
                soft_harm: vec![0xFF; 64],
                loud_harm: vec![0xFF; 64],
                formant: vec![0xFF; 128],
                harm_env: vec![
                    HarmonicEnv {
                        rate: [0xFF; 4],
                        level: [0xFF; 4],
                        loop_mode: 0xFF,
                    };
                    64
                ],
            };
        }
    }
    let phase2 = next.diff_sysex_stream(&base);
    if !phase2.is_empty() {
        send_sysex_drained_paced(cpu, bus, &phase2, 100_000);
    }

    // Phase 3: Verify FX, Common, and Sources in live Work RAM; retry any bytes dropped during
    // `STMATE.SYS` timer interrupts (up to 3 short passes, stopping immediately on convergence).
    let mut last_rem_msgs = usize::MAX;
    for _pass in 0..3 {
        let mut verify = next.clone();
        verify.sync_from_work_ram(&*bus.work_ram);
        let rem = next.diff_sysex_stream(&verify);
        let rem_msgs = rem.len() / 14;
        if rem_msgs == 0 || rem_msgs >= last_rem_msgs {
            break;
        }
        last_rem_msgs = rem_msgs;
        send_sysex_drained_paced(cpu, bus, &rem, 200_000);
    }
    bus.sync_fx();
}

fn boot_machine(shared: &Arc<Shared>, settings: &PluginSettings) -> Option<Patched> {
    shared
        .status
        .store(EngineStatus::Booting as u8, Ordering::Release);
    if let Ok(mut e) = shared.last_error.lock() {
        *e = None;
    }

    let Some((fw_path, fw_bytes)) = locate_firmware(settings) else {
        shared
            .status
            .store(EngineStatus::NoFirmware as u8, Ordering::Release);
        if let Ok(mut s) = shared.fw_label.lock() {
            *s = "MISSING — SELECT STMATE.SYS OR K5KW403.ZIP".into();
        }
        return None;
    };

    // Parse all 64 Bank A factory patches straight from firmware
    let catalog = parse_bank_a_catalog(&fw_bytes);
    if let Ok(mut bank_a) = shared.bank_a.write() {
        *bank_a = catalog;
    }
    if let Ok(mut fw_store) = shared.firmware_bytes.write() {
        *fw_store = Some(fw_bytes.clone());
    }

    // Build / load ROM pair (CC0 Default built in ~132 ms unless user selected Custom or External)
    let roms = resolve_roms(&fw_bytes, settings);
    if let Ok(mut s) = shared.rom_label.lock() {
        *s = roms.status_label;
    }
    if let Ok(mut e) = shared.last_error.lock() {
        *e = roms.warning;
    }
    if let Ok(mut s) = shared.fw_label.lock() {
        *s = format!(
            "OS v4.03 · {}",
            fw_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("STMATE.SYS")
        );
    }

    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw_bytes.clone(), NATIVE_SAMPLE_RATE);
    bus.load_boot_rom(&roms.boot_rom);
    bus.load_pcm_rom(&roms.pcm_rom);
    bus.synth.enable_fx = settings.enable_fx;

    // Cold boot unmodified FR30 OS v4.03 (~58 ms wall time)
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cpu_cycles(&mut cpu, &mut bus, 25_000_000);
    bus.sync_fx();

    // Sync initial patch 0 (PowerK5K) from Bank A catalog + live Work RAM
    if let Ok(bank_a) = shared.bank_a.read() {
        if let Some(first) = bank_a.first() {
            let mut p = first.patch.clone();
            p.sync_from_work_ram(&*bus.work_ram);
            if let Ok(mut ap) = shared.active_patch.write() {
                *ap = p;
            }
        }
    }
    shared.current_bank_a_idx.store(0, Ordering::Relaxed);
    shared.program_rev.fetch_add(1, Ordering::Release);
    shared.patch_rev.fetch_add(1, Ordering::Release);
    shared.mn19412_tx.store(
        bus.mn19412.iter().map(|d| d.i2c_transactions).sum(),
        Ordering::Relaxed,
    );
    shared
        .status
        .store(EngineStatus::Running as u8, Ordering::Release);

    Some(Patched::new(cpu, bus, fw_bytes))
}

fn worker_main(
    shared: Arc<Shared>,
    mut audio_out: Producer<(f32, f32)>,
    mut midi_in: Consumer<MidiEvent>,
    mut song: Consumer<Moment>,
) {
    let _ = shared.worker_thread.set(thread::current());
    let mut machine: Option<Patched> = None;
    let mut xmod = Renderer::default();
    let mut produced_frames: u64 = 0;
    let mut pending_midi: Option<MidiEvent> = None;
    let (mut left, mut right) = ([0.0f32; BLOCK_FRAMES], [0.0f32; BLOCK_FRAMES]);

    // Rolling speed telemetry window (debounced to 500 ms so the RT readout stays steady)
    let mut speed_wall = Duration::ZERO;
    let mut speed_frames: u64 = 0;
    let mut speed_last_pub = Instant::now();
    let mut telem_frames: u64 = 0;

    loop {
        // 1. Drain control queue (SysEx, program load, ROM rebuild, firmware reload)
        while let Some(ctrl) = shared.control.pop() {
            match ctrl {
                Control::Stop => return,
                Control::ReloadFirmware(settings) => {
                    machine = boot_machine(&shared, &settings);
                    pending_midi = None;
                    if machine.is_none() {
                        shared.restoring_initial.store(false, Ordering::Release);
                    }
                }
                Control::RebuildRom(settings) => {
                    if let Some(Patched {
                        ref mut bus,
                        os: ref fw_bytes,
                        ..
                    }) = machine
                    {
                        let roms = resolve_roms(fw_bytes, &settings);
                        bus.synth.reset_voices();
                        bus.load_boot_rom(&roms.boot_rom);
                        bus.load_pcm_rom(&roms.pcm_rom);
                        if let Ok(mut s) = shared.rom_label.lock() {
                            *s = roms.status_label;
                        }
                        if let Ok(mut e) = shared.last_error.lock() {
                            *e = roms.warning;
                        }
                    } else {
                        machine = boot_machine(&shared, &settings);
                    }
                }
                Control::LoadBankAPatch(idx) => {
                    if let Some(Patched {
                        ref mut cpu,
                        ref mut bus,
                        ..
                    }) = machine
                    {
                        let idx = idx.min(63);
                        // Real MIDI All Notes Off + reset performance CCs + Bank Select A + Program Change
                        bus.push_midi(&[
                            0xB0, 123, 0, 0xB0, 74, 64, 0xB0, 71, 64, 0xB0, 73, 64, 0xB0, 75, 64,
                            0xB0, 72, 64, 0xB0, 0, 100, 0xB0, 32, 0, 0xC0, idx,
                        ]);
                        step_cpu_cycles(cpu, bus, 3_000_000);
                        bus.synth.reset_voices();
                        bus.sync_fx();
                        if let Ok(bank_a) = shared.bank_a.read() {
                            if let Some(entry) = bank_a.get(idx as usize) {
                                let mut p = entry.patch.clone();
                                p.sync_from_work_ram(&*bus.work_ram);
                                if let Ok(mut ap) = shared.active_patch.write() {
                                    *ap = p;
                                }
                            }
                        }
                        shared
                            .current_bank_a_idx
                            .store(idx as u32, Ordering::Relaxed);
                        shared.program_rev.fetch_add(1, Ordering::Release);
                        shared.patch_rev.fetch_add(1, Ordering::Release);
                    }
                    shared.restoring_initial.store(false, Ordering::Release);
                }
                Control::RestoreProject { bank_a_idx, patch } => {
                    if let Some(Patched {
                        ref mut cpu,
                        ref mut bus,
                        ..
                    }) = machine
                    {
                        let idx = bank_a_idx.min(63);
                        // First load the base Bank A program so all K018/K015 kit pointers & source counts match
                        bus.push_midi(&[
                            0xB0, 123, 0, 0xB0, 74, 64, 0xB0, 71, 64, 0xB0, 73, 64, 0xB0, 75, 64,
                            0xB0, 72, 64, 0xB0, 0, 100, 0xB0, 32, 0, 0xC0, idx,
                        ]);
                        step_cpu_cycles(cpu, bus, 3_000_000);
                        bus.synth.reset_voices();

                        // Then apply only the SysEx delta between the base Bank A patch and the saved project patch!
                        let base_patch = shared
                            .bank_a
                            .read()
                            .ok()
                            .and_then(|b| b.get(idx as usize).map(|e| e.patch.clone()))
                            .unwrap_or_default();
                        apply_full_patch_to_machine(cpu, bus, &base_patch, &patch);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            *ap = *patch;
                        }
                        shared
                            .current_bank_a_idx
                            .store(idx as u32, Ordering::Relaxed);
                        shared.restore_rev.fetch_add(1, Ordering::Release);
                        shared.program_rev.fetch_add(1, Ordering::Release);
                        shared.patch_rev.fetch_add(1, Ordering::Release);
                    }
                    shared.restoring_initial.store(false, Ordering::Release);
                }
                Control::SendSysex(bytes) => {
                    if let Some(Patched {
                        ref mut cpu,
                        ref mut bus,
                        ..
                    }) = machine
                    {
                        send_sysex_drained(cpu, bus, &bytes);
                    }
                }
                Control::SendMidi(msg) => {
                    if let Some(synth) = &mut machine {
                        synth.midi(msg, 3);
                        xmod.midi(msg);
                    }
                }
                Control::ApplyFullPatch { prev, next } => {
                    if let Some(Patched {
                        ref mut cpu,
                        ref mut bus,
                        ..
                    }) = machine
                    {
                        apply_full_patch_to_machine(cpu, bus, &prev, &next);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            *ap = *next;
                        }
                        // Note: do NOT bump `program_rev` or `patch_rev` here — this change
                        // originated from the UI (e.g. Randomize / Undo / Init / Import), so the
                        // UI already has the authoritative patch and keeps `self.reference` intact
                        // for accurate MODIFIED / UNCHANGED status!
                    }
                }
                Control::SetEnableFx(en) => {
                    if let Some(Patched { ref mut bus, .. }) = machine {
                        bus.synth.enable_fx = en;
                    }
                }
                Control::AuditionNote { note, velocity } => {
                    if let Some(synth) = &mut machine {
                        let message = [0x90, note & 0x7F, velocity & 0x7F];
                        synth.midi(message, 3);
                        xmod.midi(message);
                    }
                }
                Control::AuditionOff { note } => {
                    if let Some(synth) = &mut machine {
                        let message = [0x80, note & 0x7F, 0];
                        synth.midi(message, 3);
                        xmod.midi(message);
                    }
                }
                Control::Panic => {
                    xmod.midi([0xB0, 123, 0]);
                    if let Some(Patched {
                        ref mut cpu,
                        ref mut bus,
                        ..
                    }) = machine
                    {
                        bus.push_midi(&[0xB0, 123, 0, 0xB0, 120, 0]);
                        step_cpu_cycles(cpu, bus, 500_000);
                        bus.synth.reset_voices();
                    }
                }
            }
        }

        // 1.0 Handle lock-free audio-thread reset (transport seek / start_processing / offline start):
        // flush queued MIDI, stop hanging voices, and clear FX reverb/delay tails.
        if shared.pending_reset.swap(false, Ordering::AcqRel) {
            pending_midi = None;
            while midi_in.pop().is_ok() {}
            xmod.midi([0xB0, 123, 0]);
            if let Some(Patched {
                ref mut cpu,
                ref mut bus,
                ..
            }) = machine
            {
                bus.push_midi(&[0xB0, 123, 0, 0xB0, 120, 0]);
                step_cpu_cycles(cpu, bus, 500_000);
                bus.synth.reset_voices();
                bus.synth.fx.reset();
            }
        }

        // 1a. Handle lock-free MIDI Program Change queued from the audio thread
        let pc = shared.pending_bank_a_pc.swap(-1, Ordering::AcqRel);
        if pc >= 0 {
            if let Some(Patched {
                ref mut cpu,
                ref mut bus,
                ..
            }) = machine
            {
                let idx = (pc as u8).min(63);
                bus.push_midi(&[
                    0xB0, 123, 0, 0xB0, 74, 64, 0xB0, 71, 64, 0xB0, 73, 64, 0xB0, 75, 64, 0xB0, 72,
                    64, 0xB0, 0, 100, 0xB0, 32, 0, 0xC0, idx,
                ]);
                step_cpu_cycles(cpu, bus, 3_000_000);
                bus.synth.reset_voices();
                bus.sync_fx();
                if let Ok(bank_a) = shared.bank_a.read() {
                    if let Some(entry) = bank_a.get(idx as usize) {
                        let mut p = entry.patch.clone();
                        p.sync_from_work_ram(&*bus.work_ram);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            *ap = p;
                        }
                    }
                }
                shared
                    .current_bank_a_idx
                    .store(idx as u32, Ordering::Relaxed);
                shared.program_rev.fetch_add(1, Ordering::Release);
                shared.patch_rev.fetch_add(1, Ordering::Release);
            }
        }

        // 1b. Drain lock-free DAW macro automation updates -> genuine Kawai K5000 SysEx
        if shared.daw_macro_dirty.swap(false, Ordering::AcqRel) {
            if let Some(Patched {
                ref mut cpu,
                ref mut bus,
                ..
            }) = machine
            {
                let mut sent = false;
                let num_src = shared
                    .active_patch
                    .read()
                    .map(|p| p.common.num_sources().clamp(1, 6))
                    .unwrap_or(6);

                let cut = shared.daw_macro_cutoff.swap(-1, Ordering::AcqRel);
                if cut >= 0 {
                    let v = (cut as u8).min(127);
                    let already = shared.active_patch.read().is_ok_and(|ap| {
                        (0..num_src as usize).all(|s| ap.sources[s].get(src_idx::DCF_CUTOFF) == v)
                    });
                    if !already {
                        let mut syx = Vec::with_capacity(num_src as usize * 14);
                        for s in 0..num_src {
                            syx.extend_from_slice(&sysex_source(s, src_idx::DCF_CUTOFF as u8, v));
                        }
                        send_sysex_drained(cpu, bus, &syx);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            for src in ap.sources.iter_mut().take(num_src as usize) {
                                src.set(src_idx::DCF_CUTOFF, v);
                            }
                        }
                        sent = true;
                    }
                }
                let reso = shared.daw_macro_reso.swap(-1, Ordering::AcqRel);
                if reso >= 0 {
                    let v = (reso as u8).min(7);
                    let already = shared.active_patch.read().is_ok_and(|ap| {
                        (0..num_src as usize)
                            .all(|s| ap.sources[s].get(src_idx::DCF_RESONANCE) == v)
                    });
                    if !already {
                        let mut syx = Vec::with_capacity(num_src as usize * 14);
                        for s in 0..num_src {
                            syx.extend_from_slice(&sysex_source(
                                s,
                                src_idx::DCF_RESONANCE as u8,
                                v,
                            ));
                        }
                        send_sysex_drained(cpu, bus, &syx);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            for src in ap.sources.iter_mut().take(num_src as usize) {
                                src.set(src_idx::DCF_RESONANCE, v);
                            }
                        }
                        sent = true;
                    }
                }
                let ff_bias = shared.daw_macro_ff_bias.swap(-1, Ordering::AcqRel);
                if ff_bias >= 0 {
                    let v = (ff_bias as u8).min(127);
                    let already = shared.active_patch.read().is_ok_and(|ap| {
                        (0..num_src as usize)
                            .filter(|&s| ap.sources[s].is_additive())
                            .all(|s| ap.add_kits[s].params[add_idx::FF_BIAS] == v)
                    });
                    if !already {
                        let add_srcs: Vec<usize> = shared
                            .active_patch
                            .read()
                            .map(|ap| {
                                (0..num_src as usize)
                                    .filter(|&s| ap.sources[s].is_additive())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !add_srcs.is_empty() {
                            let mut syx = Vec::with_capacity(add_srcs.len() * 14);
                            for &s in &add_srcs {
                                syx.extend_from_slice(&sysex_add_common(
                                    s as u8,
                                    add_idx::FF_BIAS as u8,
                                    v,
                                ));
                            }
                            send_sysex_drained(cpu, bus, &syx);
                            if let Ok(mut ap) = shared.active_patch.write() {
                                for &s in &add_srcs {
                                    ap.add_kits[s].params[add_idx::FF_BIAS] = v;
                                }
                            }
                            sent = true;
                        }
                    }
                }
                let atk = shared.daw_macro_attack.swap(-1, Ordering::AcqRel);
                if atk >= 0 {
                    let v = (atk as u8).min(127);
                    let already = shared.active_patch.read().is_ok_and(|ap| {
                        (0..num_src as usize).all(|s| ap.sources[s].get(src_idx::DCA_ATK_TIME) == v)
                    });
                    if !already {
                        let mut syx = Vec::with_capacity(num_src as usize * 14);
                        for s in 0..num_src {
                            syx.extend_from_slice(&sysex_source(s, src_idx::DCA_ATK_TIME as u8, v));
                        }
                        send_sysex_drained(cpu, bus, &syx);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            for src in ap.sources.iter_mut().take(num_src as usize) {
                                src.set(src_idx::DCA_ATK_TIME, v);
                            }
                        }
                        sent = true;
                    }
                }
                let dec = shared.daw_macro_decay.swap(-1, Ordering::AcqRel);
                if dec >= 0 {
                    let v = (dec as u8).min(127);
                    let already = shared.active_patch.read().is_ok_and(|ap| {
                        (0..num_src as usize).all(|s| ap.sources[s].get(src_idx::DCA_D1_TIME) == v)
                    });
                    if !already {
                        let mut syx = Vec::with_capacity(num_src as usize * 14);
                        for s in 0..num_src {
                            syx.extend_from_slice(&sysex_source(s, src_idx::DCA_D1_TIME as u8, v));
                        }
                        send_sysex_drained(cpu, bus, &syx);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            for src in ap.sources.iter_mut().take(num_src as usize) {
                                src.set(src_idx::DCA_D1_TIME, v);
                            }
                        }
                        sent = true;
                    }
                }
                let rel = shared.daw_macro_release.swap(-1, Ordering::AcqRel);
                if rel >= 0 {
                    let v = (rel as u8).min(127);
                    let already = shared.active_patch.read().is_ok_and(|ap| {
                        (0..num_src as usize).all(|s| ap.sources[s].get(src_idx::DCA_REL_TIME) == v)
                    });
                    if !already {
                        let mut syx = Vec::with_capacity(num_src as usize * 14);
                        for s in 0..num_src {
                            syx.extend_from_slice(&sysex_source(s, src_idx::DCA_REL_TIME as u8, v));
                        }
                        send_sysex_drained(cpu, bus, &syx);
                        if let Ok(mut ap) = shared.active_patch.write() {
                            for src in ap.sources.iter_mut().take(num_src as usize) {
                                src.set(src_idx::DCA_REL_TIME, v);
                            }
                        }
                        sent = true;
                    }
                }
                let rev = shared.daw_macro_reverb.swap(-1, Ordering::AcqRel);
                if rev >= 0 {
                    let v = (rev as u8).min(100);
                    let already = shared
                        .active_patch
                        .read()
                        .is_ok_and(|ap| ap.fx.reverb_wet == v);
                    if !already {
                        send_sysex_drained(cpu, bus, &sysex_reverb(1, v));
                        if let Ok(mut ap) = shared.active_patch.write() {
                            ap.fx.reverb_wet = v;
                        }
                        sent = true;
                    }
                }
                let fx_en = shared.daw_fx_enable.swap(-1, Ordering::AcqRel);
                if fx_en >= 0 {
                    bus.synth.enable_fx = fx_en != 0;
                }
                if sent {
                    step_cpu_cycles(cpu, bus, 400_000);
                    bus.sync_fx();
                    shared.patch_rev.fetch_add(1, Ordering::Release);
                }
            }
        }

        // 2. If firmware isn't booted yet, sleep cleanly until woken by Control
        let Some(synth) = &mut machine else {
            // Drain stale MIDI so queue never fills
            while midi_in.pop().is_ok() {}
            while song.pop().is_ok() {}
            shared.wait_timeout(Duration::from_millis(16));
            continue;
        };

        // 3. Decide how many frames to render ahead into the lock-free ringbuffer.
        // Use the exact same lead in both realtime & offline modes so offline bounce alignment
        // matches the DAW PDC reported in `initialize()`.
        let target_lead = (shared.lead_frames.load(Ordering::Acquire) as usize)
            .clamp(TARGET_LEAD_FRAMES, AUDIO_RING_CAP / 2);
        let queued = AUDIO_RING_CAP - audio_out.slots();
        if queued >= target_lead || audio_out.slots() < BLOCK_FRAMES {
            shared.wait_timeout(Duration::from_millis(2));
            continue;
        }

        // 4. Render one 32-sample lockstep CPU + K018 + K015 + MN19412A block
        let t0 = Instant::now();
        let block_end_stamp = produced_frames + BLOCK_FRAMES as u64;
        while song.peek().is_ok_and(|m| m.frame < block_end_stamp) {
            xmod.moment = song.pop().unwrap_or_default();
        }

        // Dispatch all MIDI events due in this block
        loop {
            let ev = match pending_midi.take() {
                Some(e) => e,
                None => match midi_in.pop() {
                    Ok(e) => e,
                    Err(_) => break,
                },
            };
            if ev.stamp <= block_end_stamp {
                synth.midi(ev.data, ev.len.into());
                xmod.midi(ev.data);
            } else {
                pending_midi = Some(ev);
                break;
            }
        }

        xmod.follow(&shared.xmod);
        xmod.render(synth, produced_frames, [&mut left, &mut right]);
        let bus = &synth.bus;

        // Push stereo samples to audio consumer
        let mut pk_l = 0.0f32;
        let mut pk_r = 0.0f32;
        for (&l, &r) in left.iter().zip(&right) {
            pk_l = pk_l.max(l.abs());
            pk_r = pk_r.max(r.abs());
            let _ = audio_out.push((l, r));
        }
        produced_frames += BLOCK_FRAMES as u64;

        // Accumulate RT speed over a 500 ms window (with an immediate initial reading once 256 frames finish)
        speed_wall += t0.elapsed();
        speed_frames += BLOCK_FRAMES as u64;
        telem_frames += BLOCK_FRAMES as u64;

        let rt_unset = shared.rt_speed_x100.load(Ordering::Relaxed) == 0;
        if (rt_unset && speed_frames >= 256)
            || (speed_frames >= 256 && speed_last_pub.elapsed() >= Duration::from_millis(500))
        {
            let audio_secs = speed_frames as f64 / NATIVE_SAMPLE_RATE as f64;
            let wall_secs = speed_wall.as_secs_f64().max(1e-6);
            let rt = ((audio_secs / wall_secs) * 100.0).min(9999.0) as u32;
            shared.rt_speed_x100.store(rt, Ordering::Relaxed);
            speed_wall = Duration::ZERO;
            speed_frames = 0;
            speed_last_pub = Instant::now();
        }

        // Update voice/peak/I2C telemetry every ~8 blocks (~5.8 ms)
        if telem_frames >= 256 {
            let mut add_v = 0u32;
            let mut pcm_v = 0u32;
            for v in &bus.synth.voices {
                if v.active {
                    if v.is_additive {
                        add_v += 1;
                    } else {
                        pcm_v += 1;
                    }
                }
            }
            shared.active_voices.store(add_v + pcm_v, Ordering::Relaxed);
            shared.additive_voices.store(add_v, Ordering::Relaxed);
            shared.pcm_voices.store(pcm_v, Ordering::Relaxed);
            shared
                .peak_l_x1000
                .store((pk_l * 1000.0).min(1500.0) as u32, Ordering::Relaxed);
            shared
                .peak_r_x1000
                .store((pk_r * 1000.0).min(1500.0) as u32, Ordering::Relaxed);
            shared.mn19412_tx.store(
                bus.mn19412.iter().map(|d| d.i2c_transactions).sum(),
                Ordering::Relaxed,
            );

            telem_frames = 0;
        }
    }
}
