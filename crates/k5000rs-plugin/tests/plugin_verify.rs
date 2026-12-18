//! End-to-end integration tests for the `k5000rs` plugin engine, CC0 default ROM,
//! live Kawai K5000 SysEx editing, custom WAV ROM Builder hot-reload, and resampler.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use k5000rs_plugin::engine::{Control, Engine, EngineStatus, MidiEvent, Shared};
use k5000rs_plugin::os_files::{PluginSettings, RomMode};
use k5000rs_plugin::patch::{
    src_idx, sysex_formant, sysex_reverb, sysex_soft_harm, sysex_source, SinglePatch,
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
    assert_eq!(K5000Plugin::VENDOR, "k5000rs");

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
    let mut settings = PluginSettings::default();
    settings.firmware_path = Some(fw);
    settings.rom_mode = RomMode::Cc0Default;
    settings.enable_fx = true;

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
            if frames_collected % 256 == 0 {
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
    for s in 0..rand_patch.common.num_sources() as usize {
        rand_patch.sources[s].set(src_idx::DCF_CUTOFF, 24);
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
