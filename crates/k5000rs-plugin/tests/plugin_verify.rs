//! End-to-end integration tests for the `k5000rs` plugin engine, CC0 default ROM,
//! live Kawai K5000 SysEx editing, custom WAV ROM Builder hot-reload, and resampler.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use k5000rs_plugin::engine::{
    apply_full_patch_to_machine, send_sysex_drained_paced, Control, Engine, EngineStatus,
    MidiEvent, Shared,
};
use k5000rs_plugin::os_files::{PluginSettings, RomMode};
use k5000rs_plugin::patch::{
    src_idx, sysex_common, sysex_formant, sysex_reverb, sysex_soft_harm, SinglePatch,
    ACTIVE_COMMON_WRAM_OFF, COMMON_SR_ONLY,
};
use k5000rs_plugin::resampler::StereoResampler;
use k5000rs_plugin::K5000Plugin;
use nih_plug::prelude::Plugin;

fn fw_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("K5000_FW_PATH") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    None
}

fn write_test_wav(path: &std::path::Path, freq_hz: f32, dur_sec: f32) {
    let sr = 44_100u32;
    let num_samples = (sr as f32 * dur_sec) as usize;
    let data_bytes = (num_samples * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_samples {
        let t = i as f32 / sr as f32;
        let env = (1.0 - t / dur_sec).max(0.0);
        let s = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * 0.65 * env;
        let i16s = (s * 32767.0).clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&i16s.to_le_bytes());
    }
    std::fs::write(path, out).expect("write test wav");
}

#[test]
fn plugin_identity_and_resampler() {
    assert_eq!(K5000Plugin::NAME, "k5000rs");
    assert_eq!(K5000Plugin::VENDOR, "Zerosize Audio");

    // 44.1 kHz exact passthrough
    let mut r44 = StereoResampler::new(44_100.0);
    let mut seq = 0usize;
    for _ in 0..32 {
        let got = r44.next_frame(|| {
            seq += 1;
            (seq as f32, -(seq as f32))
        });
        assert_eq!(got, (seq as f32, -(seq as f32)));
    }

    // 48 kHz & 96 kHz smooth resampling of DC = (0.5, -0.25)
    for &rate in &[48_000.0, 96_000.0] {
        let mut r = StereoResampler::new(rate);
        let mut last = (0.0, 0.0);
        for _ in 0..128 {
            last = r.next_frame(|| (0.5, -0.25));
        }
        assert!((last.0 - 0.5).abs() < 1e-4, "rate {rate} L={}", last.0);
        assert!((last.1 + 0.25).abs() < 1e-4, "rate {rate} R={}", last.1);
    }
}

#[test]
fn syx_patch_round_trip() {
    let mut p = SinglePatch::init_patch();
    p.set_name("K5000RS ");
    p.fx.algorithm = 2;
    p.fx.reverb_wet = 55;
    p.sources[0].set(src_idx::DCF_CUTOFF, 88);
    p.add_kits[0].soft_harm[0] = 120;
    p.add_kits[0].formant[64] = 99;

    let syx = p.to_sysex_dump();
    assert_eq!(syx[0], 0xF0);
    assert_eq!(*syx.last().unwrap(), 0xF7);

    let parsed = SinglePatch::from_sysex_dump(&syx).expect("parse syx");
    assert_eq!(parsed.name().trim(), "K5000RS");
    assert_eq!(parsed.fx.algorithm, 2);
    assert_eq!(parsed.fx.reverb_wet, 55);
    assert_eq!(parsed.sources[0].get(src_idx::DCF_CUTOFF), 88);
    assert_eq!(parsed.add_kits[0].soft_harm[0], 120);
    assert_eq!(parsed.add_kits[0].formant[64], 99);
}

#[test]
fn engine_boots_cc0_rom_plays_audio_edits_sysex_and_hot_rebuilds_custom_wav_rom() {
    let Some(fw) = fw_path() else {
        eprintln!("Skipping live firmware test (set K5000_FW_PATH to run)");
        return;
    };

    let shared = Shared::new();
    shared.offline.store(true, Ordering::Release);
    let mut settings = PluginSettings {
        firmware_path: Some(fw),
        rom_mode: RomMode::Cc0Default,
        enable_fx: true,
        ..PluginSettings::default()
    };

    let mut engine = Engine::spawn(shared.clone(), settings.clone());

    // Wait for boot (up to 10s in debug mode, <200ms in release)
    let deadline = Instant::now() + Duration::from_secs(15);
    while shared.status() != EngineStatus::Running {
        assert!(
            Instant::now() < deadline,
            "Engine did not boot in time (status={:?})",
            shared.status()
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // 1. Verify all 64 Bank A patches were parsed from STMATE.SYS
    {
        let bank_a = shared.bank_a.read().unwrap();
        assert_eq!(bank_a.len(), 64, "Expected 64 Bank A patches");
        assert!(!bank_a[0].name.trim().is_empty());
    }

    // 2. Verify CC0 default ROM label is active
    {
        let rom_lbl = shared.rom_label.lock().unwrap().clone();
        assert!(
            rom_lbl.contains("CC0"),
            "Expected CC0 default ROM label, got: {rom_lbl}"
        );
    }

    // 3. Play C4 Note-On via MIDI ringbuffer and collect 0.35s of stereo audio
    let cur = shared.consumed.load(Ordering::Relaxed);
    engine
        .midi
        .push(MidiEvent {
            stamp: cur,
            data: [0x90, 60, 112],
            len: 3,
        })
        .expect("push note on");
    engine.wake();

    let mut max_abs = 0.0f32;
    let mut frames_collected = 0usize;
    let target_frames = 15_000usize;
    let pull_deadline = Instant::now() + Duration::from_secs(15);
    while frames_collected < target_frames {
        if let Ok((l, r)) = engine.audio.pop() {
            shared.consumed.fetch_add(1, Ordering::Relaxed);
            max_abs = max_abs.max(l.abs()).max(r.abs());
            frames_collected += 1;
            if frames_collected.is_multiple_of(256) {
                engine.wake();
            }
        } else {
            assert!(Instant::now() < pull_deadline, "Timed out pulling audio");
            engine.wake();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(
        max_abs > 0.01 && max_abs <= 1.5,
        "Expected clean audible signal from CC0 ROM + K018/K015, got peak={max_abs}"
    );

    // 4. Send genuine live Kawai K5000 SysEx edits + ApplyFullPatch diff + DAW macro automation
    let before_patch = shared.active_patch.read().unwrap().clone();
    let mut rand_patch = before_patch.clone();
    let n_src = rand_patch.common.num_sources() as usize;
    for src in rand_patch.sources.iter_mut().take(n_src) {
        src.set(src_idx::DCF_CUTOFF, 24);
    }
    rand_patch.fx.reverb_wet = 77;
    assert!(
        !rand_patch.diff_sysex_stream(&before_patch).is_empty(),
        "diff_sysex_stream must emit SysEx messages for changed parameters"
    );
    shared.push_control(Control::ApplyFullPatch {
        prev: Box::new(before_patch),
        next: Box::new(rand_patch.clone()),
    });
    shared.push_control(Control::SendSysex(sysex_soft_harm(2, 0, 115).to_vec()));
    shared.push_control(Control::SendSysex(sysex_formant(2, 32, 90).to_vec()));
    shared.push_control(Control::SendSysex(sysex_reverb(1, 45).to_vec()));
    shared.daw_macro_cutoff.store(72, Ordering::Release);
    shared.daw_macro_dirty.store(true, Ordering::Release);
    engine.wake();

    // Wait briefly for worker to process controls
    std::thread::sleep(Duration::from_millis(100));

    // 5. Build a custom WAV ROM on the fly (slot 396) and hot-reload into live engine
    let tmp_wav = std::env::temp_dir().join("k5000rs_test_slot396.wav");
    write_test_wav(&tmp_wav, 440.0, 0.25);

    let mut custom_slots = BTreeMap::new();
    custom_slots.insert(396usize, tmp_wav.clone());
    settings.rom_mode = RomMode::CustomBuilt;
    settings.custom_wav_slots = custom_slots;
    shared.push_control(Control::RebuildRom(settings));
    engine.wake();

    let rebuild_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let lbl = shared.rom_label.lock().unwrap().clone();
        if lbl.contains("CUSTOM") {
            break;
        }
        assert!(
            Instant::now() < rebuild_deadline,
            "Custom ROM rebuild did not finish (label={lbl})"
        );
        std::thread::sleep(Duration::from_millis(15));
    }

    let _ = std::fs::remove_file(&tmp_wav);
    drop(engine);
}

#[test]
fn apply_full_patch_switches_5src_to_2src_pcm_zero_drop() {
    let Some(fw_path) = fw_path() else {
        eprintln!("Skipping silicon zero-drop patch test: STMATE.SYS not found");
        return;
    };
    let fw = std::fs::read(&fw_path).expect("read firmware");
    let rom = k5000_rs::rom_builder::build_cc0_rom(&fw, None);
    assert!(
        rom.total_samples < 16_000_000,
        "CC0 ROM must stay below K015-FP 24-bit sample address limit (got {})",
        rom.total_samples
    );

    let mut cpu = k5000_rs::fr30::Fr30::new();
    let mut bus = k5000_rs::bus::K5000Bus::new(fw.clone(), 44_100.0);
    bus.load_boot_rom(&rom.boot_rom);
    bus.load_pcm_rom(&rom.pcm_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    let boot_target = cpu.cycles + 25_000_000;
    while cpu.cycles < boot_target {
        let cap = (boot_target - cpu.cycles).min(4096) as u32;
        let batch = bus.max_safe_batch_cycles(cap);
        let elapsed = cpu.run_batch(&mut bus, batch);
        bus.tick_peripherals(&mut cpu, elapsed);
    }

    // PowerK5K (5 sources: 2 PCM + 3 ADD) is loaded in Work RAM after boot.
    let mut cur = k5000rs_plugin::patch::SinglePatch::default();
    cur.sync_from_work_ram(&*bus.work_ram);
    assert_eq!(cur.common.num_sources(), 5);

    // Patch 1: 2-source PCM pad (w=397 MMBass Loop + w=396 Texture Loop +12st, reso=7)
    let mut p1 = k5000rs_plugin::patch::SinglePatch::init_patch();
    p1.set_name("OCEANIC");
    p1.common.raw[11] = 2;
    p1.common.raw[12] = 0b0000_0011;
    p1.sources[0].set_wave_id(397);
    p1.sources[0].set(src_idx::DCF_CUTOFF, 40);
    p1.sources[0].set(src_idx::DCF_RESONANCE, 1);
    p1.sources[0].set(src_idx::DCO_COARSE, 64);
    p1.sources[0].set(src_idx::VOLUME, 126);
    p1.sources[1].set_wave_id(396);
    p1.sources[1].set(src_idx::DCF_CUTOFF, 46);
    p1.sources[1].set(src_idx::DCF_RESONANCE, 7);
    p1.sources[1].set(src_idx::DCO_COARSE, 76);
    p1.sources[1].set(src_idx::VOLUME, 121);

    // Patch 2: 2-source PCM pad (w=414 Syn Square2 +12st + w=398 Syn PWM)
    let mut p2 = k5000rs_plugin::patch::SinglePatch::init_patch();
    p2.set_name("P800 S31");
    p2.common.raw[11] = 2;
    p2.common.raw[12] = 0b0000_0011;
    p2.sources[0].set_wave_id(414);
    p2.sources[0].set(src_idx::DCF_CUTOFF, 10);
    p2.sources[0].set(src_idx::DCF_RESONANCE, 0);
    p2.sources[0].set(src_idx::DCO_COARSE, 76);
    p2.sources[0].set(src_idx::VOLUME, 126);
    p2.sources[1].set_wave_id(398);
    p2.sources[1].set(src_idx::DCF_CUTOFF, 83);
    p2.sources[1].set(src_idx::DCF_RESONANCE, 0);
    p2.sources[1].set(src_idx::DCO_COARSE, 64);
    p2.sources[1].set(src_idx::VOLUME, 126);

    for next in [&p1, &p2] {
        k5000rs_plugin::engine::apply_full_patch_to_machine(&mut cpu, &mut bus, &cur, next);
        let mut wr = k5000rs_plugin::patch::SinglePatch::default();
        wr.sync_from_work_ram(&*bus.work_ram);
        assert_eq!(
            wr.common.num_sources(),
            2,
            "source count mismatch for {}",
            next.name()
        );
        for s in 0..2 {
            assert_eq!(
                wr.sources[s].wave_id(),
                next.sources[s].wave_id(),
                "src {s} wave mismatch for {}",
                next.name()
            );
            assert_eq!(
                wr.sources[s].get(src_idx::DCF_CUTOFF),
                next.sources[s].get(src_idx::DCF_CUTOFF),
                "src {s} cutoff mismatch for {}",
                next.name()
            );
            assert_eq!(
                wr.sources[s].get(src_idx::DCF_RESONANCE),
                next.sources[s].get(src_idx::DCF_RESONANCE),
                "src {s} resonance mismatch for {}",
                next.name()
            );
            assert_eq!(
                wr.sources[s].get(src_idx::DCO_COARSE),
                next.sources[s].get(src_idx::DCO_COARSE),
                "src {s} coarse pitch mismatch for {}",
                next.name()
            );
        }
        cur = next.clone();
    }
}

/// A patch with every K5000S/R macro and switch assigned.
fn patch_with_macros() -> SinglePatch {
    let mut p = SinglePatch::init_patch();
    p.set_name("MacroTst");
    p.common.raw[8] = 101;
    p.common.raw[21] = 77;
    p.common.raw[22..30].copy_from_slice(&[1, 19, 11, 6, 13, 16, 9, 7]);
    p.common.raw[30..38].copy_from_slice(&[95, 33, 70, 50, 90, 40, 80, 60]);
    p.common.raw[38..42].copy_from_slice(&[1, 6, 12, 15]);
    p
}

#[test]
fn macro_assignments_stay_in_the_patch_and_are_not_sent() {
    let p = patch_with_macros();
    let back = SinglePatch::from_sysex_dump(&p.to_sysex_dump()).expect("parse syx");
    assert_eq!(back.common.raw, p.common.raw);

    let is_sr_only =
        |m: &[u8]| m[6..10] == [1, 0, 0, 0] && COMMON_SR_ONLY.contains(&(m[10] as usize));
    for stream in [
        p.diff_sysex_stream(&SinglePatch::init_patch()),
        p.to_param_sysex_stream(),
    ] {
        assert!(!stream.is_empty());
        assert!(!stream.chunks(14).any(is_sr_only));
    }
}

/// The K5000W OS drops Single Common parameter changes 0x16..=0x29 (K5000S/R macros and
/// switches) and takes the other Common parameters of an imported patch.
#[test]
fn k5000w_os_ignores_macro_assignments_and_takes_the_other_common_parameters() {
    let Some(fw) = fw_path() else {
        eprintln!("Skipping live firmware test (set K5000_FW_PATH to run)");
        return;
    };
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(std::fs::read(fw).expect("read firmware"), 44_100.0);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    let boot_end = cpu.cycles + 25_000_000;
    while cpu.cycles < boot_end {
        let batch = bus.max_safe_batch_cycles(4096);
        let elapsed = cpu.run_batch(&mut bus, batch);
        bus.tick_peripherals(&mut cpu, elapsed);
    }
    let common = |bus: &K5000Bus| -> Vec<u8> {
        bus.work_ram[ACTIVE_COMMON_WRAM_OFF..ACTIVE_COMMON_WRAM_OFF + 42].to_vec()
    };

    let before = common(&bus);
    for idx in COMMON_SR_ONLY {
        let val = if before[idx] == 5 { 6 } else { 5 };
        let msg = sysex_common(idx as u8, val);
        send_sysex_drained_paced(&mut cpu, &mut bus, &msg, 200_000);
    }
    assert_eq!(common(&bus), before, "the OS took a K5000S/R parameter");

    let next = patch_with_macros();
    apply_full_patch_to_machine(&mut cpu, &mut bus, &SinglePatch::init_patch(), &next);
    let live = common(&bus);
    assert_eq!(live[..COMMON_SR_ONLY.start], next.common.raw[..22]);
    assert_eq!(live[COMMON_SR_ONLY], before[COMMON_SR_ONLY]);
}

/// Loading a patch as SysEx (User Bank, Undo, Init, Revert) must recentre the performance CCs, as
/// a Program Change does: the OS adds them to every patch's own values. Needs no firmware: a
/// machine with blank memory never reads its MIDI port, so the bytes sent stay in the queue.
#[test]
fn full_patch_load_recentres_the_performance_ccs() {
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(vec![0; 1 << 20], 44_100.0);
    let mut live = SinglePatch::default();
    live.sync_from_work_ram(&*bus.work_ram);
    apply_full_patch_to_machine(&mut cpu, &mut bus, &live, &live);
    let sent: Vec<u8> = bus.midi_rx_queue.iter().copied().collect();
    for cc in [74, 71, 73, 75, 72] {
        assert!(
            sent.chunks(3).any(|m| m == [0xB0, cc, 64]),
            "CC {cc} keeps the previous patch's offset (sent {sent:02X?})"
        );
    }
}

/// Play C4 on the live engine and return how long it stays above -30 dB after its Note Off, in ms.
fn audible_release_ms(engine: &mut Engine, shared: &Shared) -> f32 {
    const WINDOW: usize = 640;
    let mut windows = |midi: Option<[u8; 3]>, count: usize| -> Vec<f32> {
        if let Some(data) = midi {
            let stamp = shared.consumed.load(Ordering::Relaxed);
            let ev = MidiEvent {
                stamp,
                data,
                len: 3,
            };
            engine.midi.push(ev).expect("push midi");
        }
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut energy = vec![0.0f32; count];
        let mut n = 0;
        while n < count * WINDOW {
            if let Ok((l, r)) = engine.audio.pop() {
                shared.consumed.fetch_add(1, Ordering::Relaxed);
                energy[n / WINDOW] += l * l + r * r;
                n += 1;
            } else {
                assert!(Instant::now() < deadline, "Timed out pulling audio");
                engine.wake();
                std::thread::sleep(Duration::from_micros(200));
            }
        }
        energy
    };
    windows(Some([0xB0, 123, 0]), 8);
    let held = windows(Some([0x90, 60, 100]), 35);
    let level = held[25..].iter().sum::<f32>() / 10.0;
    assert!(level > 0.0, "the held note is silent");
    let tail = windows(Some([0x80, 60, 0]), 500);
    let len = tail.iter().position(|&e| e < level * 1e-3);
    len.unwrap_or(tail.len()) as f32 * WINDOW as f32 / 44.1
}

/// After every way of changing patch, the audible release is the new patch's own, and a RELEASE
/// set on HOME sounds like the same number stored in a patch.
#[test]
fn audible_release_follows_the_patch_on_every_patch_change() {
    let Some(fw) = fw_path() else {
        eprintln!("Skipping live firmware test (set K5000_FW_PATH to run)");
        return;
    };
    let shared = Shared::new();
    shared.offline.store(true, Ordering::Release);
    let settings = PluginSettings {
        firmware_path: Some(fw),
        rom_mode: RomMode::Cc0Default,
        enable_fx: false,
        ..PluginSettings::default()
    };
    let mut engine = Engine::spawn(shared.clone(), settings);
    let boot_deadline = Instant::now() + Duration::from_secs(30);
    while shared.status() != EngineStatus::Running {
        assert!(Instant::now() < boot_deadline, "Engine did not boot");
        std::thread::sleep(Duration::from_millis(10));
    }

    // User Bank patches made from a sustaining factory patch, differing only in RELEASE.
    const BANK_A: u8 = 9;
    let with_release = |rel: u8| {
        let mut p = shared.bank_a.read().unwrap()[BANK_A as usize].patch.clone();
        for src in &mut p.sources {
            src.set(src_idx::DCA_REL_TIME, rel);
        }
        Box::new(p)
    };
    let (short, long) = (with_release(40), with_release(80));
    let wait_program = |engine: &Engine, before: u64| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while shared.program_rev.load(Ordering::Acquire) == before {
            assert!(Instant::now() < deadline, "patch change did not happen");
            engine.wake();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let load_bank_a = |engine: &Engine| {
        let before = shared.program_rev.load(Ordering::Acquire);
        shared.push_control(Control::LoadBankAPatch(BANK_A));
        wait_program(engine, before);
    };
    let load_user = |next: &SinglePatch| {
        shared.push_control(Control::ApplyFullPatch {
            prev: Box::new(shared.active_patch.read().unwrap().clone()),
            next: Box::new(next.clone()),
        });
    };
    // A controller's CC 72, which the OS keeps as an offset on the patch's release.
    let stretch = || shared.push_control(Control::SendMidi([0xB0, 72, 100]));
    let near = |a: f32, b: f32| (a - b).abs() <= 0.15 * a.max(b) + 15.0;

    load_bank_a(&engine);
    let factory_ms = audible_release_ms(&mut engine, &shared);
    load_user(&short);
    let short_ms = audible_release_ms(&mut engine, &shared);
    load_bank_a(&engine);
    load_user(&long);
    let long_ms = audible_release_ms(&mut engine, &shared);
    println!("factory {factory_ms:.0} ms, short {short_ms:.0} ms, long {long_ms:.0} ms");
    assert!(long_ms > 2.0 * short_ms, "{long_ms} vs {short_ms}");

    // RELEASE changed through the host parameter: the same sound as the patch with that number.
    load_user(&short);
    let rev = shared.patch_rev.load(Ordering::Acquire);
    shared.daw_macro_release.store(80, Ordering::Release);
    shared.daw_macro_dirty.store(true, Ordering::Release);
    while shared.patch_rev.load(Ordering::Acquire) == rev {
        engine.wake();
        std::thread::sleep(Duration::from_millis(2));
    }
    let edited_ms = audible_release_ms(&mut engine, &shared);
    assert!(near(edited_ms, long_ms), "edit {edited_ms} vs {long_ms}");

    // User Bank select, prev/next, Undo, Init and Revert.
    stretch();
    let stretched_ms = audible_release_ms(&mut engine, &shared);
    assert!(stretched_ms > 1.5 * long_ms, "CC 72 did nothing");
    load_user(&short);
    let ms = audible_release_ms(&mut engine, &shared);
    assert!(near(ms, short_ms), "user bank {ms} vs {short_ms}");

    // Factory bank select and prev/next.
    stretch();
    load_bank_a(&engine);
    let ms = audible_release_ms(&mut engine, &shared);
    assert!(near(ms, factory_ms), "bank A {ms} vs {factory_ms}");

    // MIDI Program Change from the host.
    stretch();
    let before = shared.program_rev.load(Ordering::Acquire);
    shared
        .pending_bank_a_pc
        .store(BANK_A as i32, Ordering::Release);
    wait_program(&engine, before);
    let ms = audible_release_ms(&mut engine, &shared);
    assert!(near(ms, factory_ms), "program change {ms} vs {factory_ms}");

    // A restored project brings back the edited release.
    stretch();
    let before = shared.program_rev.load(Ordering::Acquire);
    shared.push_control(Control::RestoreProject {
        bank_a_idx: BANK_A,
        patch: long.clone(),
    });
    wait_program(&engine, before);
    let ms = audible_release_ms(&mut engine, &shared);
    assert!(near(ms, long_ms), "restore {ms} vs {long_ms}");
    let restored = shared.active_patch.read().unwrap().sources[0].get(src_idx::DCA_REL_TIME);
    assert_eq!(restored, 80);
}
