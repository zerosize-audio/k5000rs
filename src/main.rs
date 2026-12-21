//! Kawai K5000W OS v4.03 Hardware Emulator CLI
//! - Boots the actual Fujitsu FR30 firmware (`STMATE.SYS`)
//! - Emulates K018-FP (256-pt Radix-2 IFFT additive ASIC), K015-FP (32-voice TG + DCF/DCA),
//!   and 3× Panasonic MN19412A (Port 0x0015 bit-banged I2C capture + firmware-driven FX/EQ rack)
//! - Modes:
//!   - `k5000-rs <STMATE.SYS> <out.wav> [patch 0..63] [--dry] [--boot-rom <path>] [--pcm-rom <path>]`
//!   - `k5000-rs --render-all <STMATE.SYS> <out_dir> [--dry] [--boot-rom <path>] [--pcm-rom <path>]`
//!   - `k5000-rs --render-note <STMATE.SYS> <out.wav> <patch> <note> <vel> [hold] [total] [--dry]`
//!   - `k5000-rs --bench <STMATE.SYS> [--dry] [--boot-rom <path>] [--pcm-rom <path>]`
//!   - `k5000-rs --build-rom <STMATE.SYS> <out_dir> [--custom-wavs <wav_dir>]`

use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use k5000_rs::fx::K5000FxConfig;
use k5000_rs::rom_builder::build_cc0_rom;
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const CPU_HZ: f64 = 20_000_000.0;
const SAMPLE_RATE: u32 = 44100;
const PERIPH_BATCH_CYCLES: u32 = 4096;

struct MidiEvent {
    time_sec: f64,
    bytes: Vec<u8>,
}

struct RenderProfile {
    cpu_time: Duration,
    synth_time: Duration,
}

fn write_wav_stereo_16(
    path: &Path,
    sample_rate: u32,
    samples: &[(f32, f32)],
) -> std::io::Result<()> {
    let mut f = BufWriter::new(File::create(path)?);
    let num_frames = samples.len() as u32;
    let data_bytes = num_frames * 4;
    let riff_size = 36 + data_bytes;

    f.write_all(b"RIFF")?;
    f.write_all(&riff_size.to_le_bytes())?;
    f.write_all(b"WAVE")?;
    f.write_all(b"fmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&2u16.to_le_bytes())?;
    f.write_all(&sample_rate.to_le_bytes())?;
    f.write_all(&(sample_rate * 4).to_le_bytes())?;
    f.write_all(&4u16.to_le_bytes())?;
    f.write_all(&16u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_bytes.to_le_bytes())?;

    for &(l, r) in samples {
        let li = (l.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let ri = (r.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        f.write_all(&li.to_le_bytes())?;
        f.write_all(&ri.to_le_bytes())?;
    }
    f.flush()
}

/// Step the Fujitsu FR30 CPU for `run_cyc` cycles using tight register-resident batches
/// (flushing immediately whenever an IRQ-producing MMIO write occurs).
#[inline]
fn step_cpu_cycles(cpu: &mut Fr30, bus: &mut K5000Bus, run_cyc: u64) {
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

/// Emulate K5000W CPU + audio in exact lockstep for `duration_sec`, firing `events` over MIDI UART0.
fn render_sequence(
    cpu: &mut Fr30,
    bus: &mut K5000Bus,
    events: &[MidiEvent],
    duration_sec: f64,
    profile: bool,
) -> (Vec<(f32, f32)>, RenderProfile) {
    let total_samples = (duration_sec * SAMPLE_RATE as f64).round() as usize;
    let mut out = vec![(0.0f32, 0.0f32); total_samples];

    let block_samples = 32usize;
    let cycles_per_sample = CPU_HZ / (SAMPLE_RATE as f64);
    let mut cycle_accum = 0.0f64;
    let mut ev_idx = 0usize;

    let mut cpu_time = Duration::ZERO;
    let mut synth_time = Duration::ZERO;

    let mut rendered = 0usize;
    while rendered < total_samples {
        let n = block_samples.min(total_samples - rendered);
        let cur_time = (rendered as f64) / (SAMPLE_RATE as f64);

        while ev_idx < events.len() && events[ev_idx].time_sec <= cur_time {
            bus.push_midi(&events[ev_idx].bytes);
            ev_idx += 1;
        }

        cycle_accum += (n as f64) * cycles_per_sample;
        let run_cyc = cycle_accum as u64;
        cycle_accum -= run_cyc as f64;

        if profile {
            let t0 = Instant::now();
            step_cpu_cycles(cpu, bus, run_cyc);
            let t1 = Instant::now();
            bus.synth.render_block(&mut out[rendered..rendered + n]);
            let t2 = Instant::now();
            cpu_time += t1 - t0;
            synth_time += t2 - t1;
        } else {
            step_cpu_cycles(cpu, bus, run_cyc);
            bus.synth.render_block(&mut out[rendered..rendered + n]);
        }
        rendered += n;
    }

    (
        out,
        RenderProfile {
            cpu_time,
            synth_time,
        },
    )
}

fn note_on(t: f64, ch: u8, note: u8, vel: u8) -> MidiEvent {
    MidiEvent {
        time_sec: t,
        bytes: vec![0x90 | (ch & 0xF), note & 0x7F, vel & 0x7F],
    }
}

fn note_off(t: f64, ch: u8, note: u8) -> MidiEvent {
    MidiEvent {
        time_sec: t,
        bytes: vec![0x80 | (ch & 0xF), note & 0x7F, 0],
    }
}

fn all_notes_off(t: f64, ch: u8) -> MidiEvent {
    MidiEvent {
        time_sec: t,
        bytes: vec![0xB0 | (ch & 0xF), 123, 0],
    }
}

fn bank_pc(t: f64, ch: u8, msb: u8, lsb: u8, prog: u8) -> MidiEvent {
    MidiEvent {
        time_sec: t,
        bytes: vec![
            0xB0 | (ch & 0xF),
            0x00,
            msb & 0x7F,
            0xB0 | (ch & 0xF),
            0x20,
            lsb & 0x7F,
            0xC0 | (ch & 0xF),
            prog & 0x7F,
        ],
    }
}

fn boot_os(fw: Vec<u8>, boot_rom: Option<&[u8]>, pcm_rom: Option<&[u8]>) -> (Fr30, K5000Bus) {
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, SAMPLE_RATE as f32);
    if let Some(br) = boot_rom {
        bus.load_boot_rom(br);
    }
    if let Some(pr) = pcm_rom {
        bus.load_pcm_rom(pr);
    }
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);

    let t0 = Instant::now();
    step_cpu_cycles(&mut cpu, &mut bus, 25_000_000);
    bus.sync_fx();
    let i2c_total: u64 = bus.mn19412.iter().map(|d| d.i2c_transactions).sum();
    let pram_total: u64 = bus.mn19412.iter().map(|d| d.pram_writes).sum();
    let cram_total: u64 = bus.mn19412.iter().map(|d| d.cram_writes).sum();
    println!(
        "OS v4.03 booted in {:.2?} | Active patch: '{}' | MN19412A I2C: {} tx ({} PRAM, {} CRAM words)",
        t0.elapsed(),
        K5000FxConfig::patch_name(&bus.work_ram[..]),
        i2c_total,
        pram_total,
        cram_total
    );
    (cpu, bus)
}

fn build_demo_events(patch: Option<u8>) -> Vec<MidiEvent> {
    let mut events = Vec::new();
    if let Some(p) = patch {
        // Verified Kawai K5000W Bank A (Additive Single): CC0 = 100 (0x64), CC32 = 0, PC = 0..63
        events.push(bank_pc(0.01, 0, 100, 0, p));
    }
    let chords: &[(f64, f64, &[u8])] = &[
        (0.20, 2.20, &[48, 55, 58, 62, 63]),
        (2.40, 4.40, &[44, 51, 55, 60, 63]),
        (4.60, 6.60, &[41, 48, 51, 55, 56]),
        (6.80, 9.20, &[43, 50, 53, 55, 60]),
    ];
    for &(start, end, notes) in chords {
        for (i, &n) in notes.iter().enumerate() {
            events.push(note_on(start + (i as f64) * 0.025, 0, n, 102));
            events.push(note_off(end, 0, n));
        }
    }
    let melody: &[(f64, f64, u8)] = &[
        (0.80, 1.35, 74),
        (1.40, 1.95, 72),
        (3.00, 3.55, 70),
        (3.60, 4.20, 72),
        (5.20, 5.75, 67),
        (5.80, 6.40, 70),
        (7.40, 9.00, 72),
    ];
    for &(start, end, n) in melody {
        events.push(note_on(start, 0, n, 112));
        events.push(note_off(end, 0, n));
    }
    events.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
    events
}

fn build_patch_audition_events() -> Vec<MidiEvent> {
    // 4.5-second musical audition phrase: rich bass root + strummed minor9 chord + arpeggio + release tail
    let mut events = vec![
        note_on(0.05, 0, 48, 104), // C3
        note_on(0.10, 0, 55, 98),  // G3
        note_on(0.15, 0, 60, 100), // C4
        note_on(0.20, 0, 62, 96),  // D4
        note_on(0.25, 0, 67, 102), // G4
        note_off(1.65, 0, 48),
        note_off(1.65, 0, 55),
        note_off(1.65, 0, 60),
        note_off(1.65, 0, 62),
        note_off(1.65, 0, 67),
        // Second voicing: Abmaj7 + top melody
        note_on(1.85, 0, 44, 106), // Ab2
        note_on(1.90, 0, 56, 100), // Ab3
        note_on(1.95, 0, 60, 102), // C4
        note_on(2.00, 0, 63, 104), // Eb4
        note_on(2.05, 0, 67, 108), // G4
        note_on(2.45, 0, 72, 112), // C5 melody
        note_off(2.90, 0, 72),
        note_on(2.95, 0, 74, 110), // D5 melody
        note_off(3.45, 0, 74),
        note_off(3.45, 0, 44),
        note_off(3.45, 0, 56),
        note_off(3.45, 0, 60),
        note_off(3.45, 0, 63),
        note_off(3.45, 0, 67),
    ];
    events.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
    events
}

fn sanitize_filename(name: &str) -> String {
    let mut s = String::new();
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            s.push(ch);
        } else if ch == ' ' || ch == '-' || ch == '_' {
            s.push('_');
        }
    }
    if s.is_empty() {
        "Patch".to_string()
    } else {
        s
    }
}

fn audio_stats(samples: &[(f32, f32)]) -> (f32, f32, f32) {
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f64;
    let mut max_delta = 0.0f32;
    let mut prev_l = 0.0f32;
    let mut prev_r = 0.0f32;
    for &(l, r) in samples {
        peak = peak.max(l.abs()).max(r.abs());
        sum_sq += (l as f64) * (l as f64) + (r as f64) * (r as f64);
        max_delta = max_delta.max((l - prev_l).abs()).max((r - prev_r).abs());
        prev_l = l;
        prev_r = r;
    }
    let rms = (sum_sq / (samples.len().max(1) as f64 * 2.0)).sqrt() as f32;
    let rms_db = if rms > 1e-9 {
        20.0 * rms.log10()
    } else {
        -120.0
    };
    (peak, rms_db, max_delta)
}

fn run_render_all(
    fw_path: &str,
    out_dir: &str,
    dry: bool,
    boot_rom: Option<&[u8]>,
    pcm_rom: Option<&[u8]>,
) {
    let fw = fs::read(fw_path).expect("read firmware");
    fs::create_dir_all(out_dir).expect("create out_dir");
    let (mut cpu, mut bus) = boot_os(fw, boot_rom, pcm_rom);
    bus.synth.enable_fx = !dry;

    let audition = build_patch_audition_events();
    let duration_sec = 4.5;
    let mut showcase_samples: Vec<(f32, f32)> = Vec::new();
    let showcase_indices: &[u8] = &[0, 5, 13, 19, 25, 30, 31, 52, 63];

    let t_all = Instant::now();
    let mut additive_patches = 0usize;
    let mut pcm_only_patches = 0usize;
    let mut audible_patches = 0usize;

    println!(
        "\nRendering all 64 Bank A factory patches to '{}'...",
        out_dir
    );
    println!(
        "{:>3} {:<10} {:>5} {:>5} {:>6} {:>7} {:>7} {:>6}  FX Config",
        "Idx", "Name", "AddOn", "PcmOn", "Peak", "RMS_dB", "MaxDlt", "Speed"
    );

    for p in 0u8..64u8 {
        // Send MIDI Bank A select (CC0=100, CC32=0, PC=p) + All Notes Off and let OS load the patch
        bus.push_midi(&all_notes_off(0.0, 0).bytes);
        bus.push_midi(&bank_pc(0.0, 0, 100, 0, p).bytes);
        // Step 150ms of CPU time so FR30 finishes loading K018 RAM + MN19412A I2C PRAM/CRAM
        step_cpu_cycles(&mut cpu, &mut bus, (CPU_HZ * 0.15) as u64);
        bus.synth.reset_voices();
        bus.sync_fx();

        let name = K5000FxConfig::patch_name(&bus.work_ram[..]);
        let add_before = bus.synth.additive_keyons;
        let pcm_before = bus.synth.pcm_keyons;

        let t_p = Instant::now();
        let (samples, _) = render_sequence(&mut cpu, &mut bus, &audition, duration_sec, false);
        let dt = t_p.elapsed().as_secs_f64();

        let add_cnt = bus.synth.additive_keyons - add_before;
        let pcm_cnt = bus.synth.pcm_keyons - pcm_before;
        if add_cnt > 0 {
            additive_patches += 1;
        } else {
            pcm_only_patches += 1;
        }

        let (peak, rms_db, max_delta) = audio_stats(&samples);
        if peak > 1e-4 {
            audible_patches += 1;
        }
        let fname = format!("{:02}_{}.wav", p, sanitize_filename(&name));
        let fpath = Path::new(out_dir).join(&fname);
        write_wav_stereo_16(&fpath, SAMPLE_RATE, &samples).expect("write patch wav");

        let cfg = bus.synth.fx.cfg;
        println!(
            "{:3} {:<10} {:5} {:5} {:6.3} {:7.1} {:7.3} {:5.1}x  alg={} rev={}:{} efx=[{}:{},{}:{},{}:{},{}:{}]",
            p,
            name,
            add_cnt,
            pcm_cnt,
            peak,
            rms_db,
            max_delta,
            duration_sec / dt,
            cfg.algorithm + 1,
            cfg.reverb_type,
            cfg.reverb_wet,
            cfg.efx[0].fx_type,
            cfg.efx[0].depth,
            cfg.efx[1].fx_type,
            cfg.efx[1].depth,
            cfg.efx[2].fx_type,
            cfg.efx[2].depth,
            cfg.efx[3].fx_type,
            cfg.efx[3].depth,
        );

        if showcase_indices.contains(&p) {
            showcase_samples.extend_from_slice(&samples);
            // 0.25s silence gap between showcase clips
            showcase_samples.resize(
                showcase_samples.len() + (SAMPLE_RATE as usize / 4),
                (0.0, 0.0),
            );
        }
    }

    let showcase_path = Path::new(out_dir).join("showcase_k5000w.wav");
    write_wav_stereo_16(&showcase_path, SAMPLE_RATE, &showcase_samples)
        .expect("write showcase wav");

    let total_audio_sec = 64.0 * duration_sec;
    let total_wall_sec = t_all.elapsed().as_secs_f64();
    println!(
        "\nDone! Rendered 64 patches ({:.0}s audio) in {:.2}s ({:.2}x realtime average).",
        total_audio_sec,
        total_wall_sec,
        total_audio_sec / total_wall_sec
    );
    println!(
        "Summary: {}/64 patches rendered with audio ({} additive/hybrid, {} PCM-only).",
        audible_patches, additive_patches, pcm_only_patches
    );
    println!("Showcase reel written to '{}'", showcase_path.display());
}

fn run_bench(fw_path: &str, dry: bool, boot_rom: Option<&[u8]>, pcm_rom: Option<&[u8]>) {
    let fw = fs::read(fw_path).expect("read firmware");
    let (mut cpu, mut bus) = boot_os(fw, boot_rom, pcm_rom);
    bus.synth.enable_fx = !dry;
    let events = build_demo_events(Some(0));
    let duration_sec = 10.5;

    let t0 = Instant::now();
    let (samples, prof) = render_sequence(&mut cpu, &mut bus, &events, duration_sec, true);
    let wall = t0.elapsed();
    let (peak, rms_db, max_delta) = audio_stats(&samples);

    let rt = duration_sec / wall.as_secs_f64();
    let cpu_pct = 100.0 * prof.cpu_time.as_secs_f64() / wall.as_secs_f64();
    let synth_pct = 100.0 * prof.synth_time.as_secs_f64() / wall.as_secs_f64();
    let mips = (cpu.cycles as f64) / wall.as_secs_f64() / 1e6;

    println!(
        "\n=== K5000W Emulator Benchmark (10.5s Polyphonic PowerK5K {}) ===",
        if dry { "DRY SILICON" } else { "+ FX Rack" }
    );
    println!(
        "Total wall:   {:.3}s  ->  {:.2}x REALTIME (target: >= 10.0x)",
        wall.as_secs_f64(),
        rt
    );
    println!(
        "  FR30 + Bus: {:.3}s ({:5.1}%)  [{:.1} M cycles/s]",
        prof.cpu_time.as_secs_f64(),
        cpu_pct,
        mips
    );
    println!(
        "  K018+K015+FX: {:.3}s ({:5.1}%)",
        prof.synth_time.as_secs_f64(),
        synth_pct
    );
    println!(
        "Audio QA: peak={:.3}, rms={:.1} dBFS, max_delta={:.4}, add_keyons={}, pcm_keyons={}",
        peak, rms_db, max_delta, bus.synth.additive_keyons, bus.synth.pcm_keyons
    );
}

fn main() {
    let raw_args: Vec<String> = env::args().collect();
    let mut dry = false;
    let mut boot_rom_path: Option<String> = None;
    let mut pcm_rom_path: Option<String> = None;
    let mut custom_wavs_path: Option<String> = None;
    let mut args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "--dry" => dry = true,
            "--boot-rom" => {
                i += 1;
                boot_rom_path = raw_args.get(i).cloned();
            }
            "--pcm-rom" => {
                i += 1;
                pcm_rom_path = raw_args.get(i).cloned();
            }
            "--custom-wavs" => {
                i += 1;
                custom_wavs_path = raw_args.get(i).cloned();
            }
            _ => args.push(raw_args[i].clone()),
        }
        i += 1;
    }

    if args.len() >= 2 && args[1] == "--build-rom" {
        let fw_path = args.get(2).map(|s| s.as_str()).unwrap_or("roms/STMATE.SYS");
        let out_dir = args.get(3).map(|s| s.as_str()).unwrap_or("roms");
        let fw = fs::read(fw_path).unwrap_or_else(|e| {
            eprintln!("Failed to read firmware '{}': {}", fw_path, e);
            std::process::exit(1);
        });
        fs::create_dir_all(out_dir).expect("create rom output dir");
        let t0 = Instant::now();
        let built = build_cc0_rom(&fw, custom_wavs_path.as_deref().map(Path::new));
        let boot_out = Path::new(out_dir).join("boot_rom.bin");
        let pcm_out = Path::new(out_dir).join("pcm_rom.bin");
        fs::write(&boot_out, &built.boot_rom).expect("write boot_rom.bin");
        fs::write(&pcm_out, &built.pcm_rom).expect("write pcm_rom.bin");
        println!(
            "Built CC0 K5000W ROM set in {:.2?}: {} waves ({} custom WAVs, {} total 16-bit samples)",
            t0.elapsed(),
            built.wave_count,
            built.custom_wav_count,
            built.total_samples
        );
        println!(
            "  {} ({} bytes)\n  {} ({} bytes)",
            boot_out.display(),
            built.boot_rom.len(),
            pcm_out.display(),
            built.pcm_rom.len()
        );
        return;
    }

    let boot_rom_data = boot_rom_path
        .as_deref()
        .map(|p| fs::read(p).unwrap_or_else(|e| panic!("Failed to read boot ROM '{}': {}", p, e)));
    let pcm_rom_data = pcm_rom_path
        .as_deref()
        .map(|p| fs::read(p).unwrap_or_else(|e| panic!("Failed to read PCM ROM '{}': {}", p, e)));

    if args.len() >= 2 && args[1] == "--render-all" {
        let fw = args.get(2).map(|s| s.as_str()).unwrap_or("roms/STMATE.SYS");
        let out_dir = args.get(3).map(|s| s.as_str()).unwrap_or("renders");
        run_render_all(
            fw,
            out_dir,
            dry,
            boot_rom_data.as_deref(),
            pcm_rom_data.as_deref(),
        );
        return;
    }
    if args.len() >= 2 && args[1] == "--render-note" {
        // k5000-rs --render-note <STMATE.SYS> <out.wav> <patch> <note> <vel> [hold_sec] [total_sec]
        let fw_path = args.get(2).map(|s| s.as_str()).unwrap_or("roms/STMATE.SYS");
        let out_wav = args.get(3).map(|s| s.as_str()).unwrap_or("note.wav");
        let parse = |i: usize, d: f64| args.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(d);
        let patch = parse(4, 0.0) as u8;
        let note = parse(5, 60.0) as u8;
        let vel = parse(6, 100.0) as u8;
        let hold = parse(7, 2.0);
        let total = parse(8, hold + 2.0);
        let fw = fs::read(fw_path).expect("read firmware");
        let (mut cpu, mut bus) = boot_os(fw, boot_rom_data.as_deref(), pcm_rom_data.as_deref());
        bus.synth.enable_fx = !dry;
        bus.push_midi(&bank_pc(0.0, 0, 100, 0, patch).bytes);
        step_cpu_cycles(&mut cpu, &mut bus, (CPU_HZ * 0.15) as u64);
        bus.synth.reset_voices();
        bus.sync_fx();
        bus.synth.trace = env::var_os("K5000_TRACE").is_some();
        let events = vec![note_on(0.0, 0, note, vel), note_off(hold, 0, note)];
        // Optional analysis snapshot: K5000_SNAPSHOT=<seconds> writes `<out.wav>.voices.txt` with
        // each active voice's pitch, K015 DCF/DCA bytes and pre-DCF K018 line spectrum.
        let snap_t = env::var("K5000_SNAPSHOT")
            .ok()
            .and_then(|s| s.parse::<f64>().ok());
        let (samples, _) = if let Some(t) = snap_t.filter(|&t| t < total) {
            let (mut a, _) = render_sequence(&mut cpu, &mut bus, &events, t, false);
            let mut txt = String::new();
            for (i, v) in bus.synth.voices.iter().enumerate() {
                if !v.active {
                    continue;
                }
                txt.push_str(&format!(
                    "voice {} add {} freq {:.4} dca {:.6} cut {} res {} keyon9 {} keyon10 {} hp {} pan {:.4} {:.4} am {:?} spec",
                    i,
                    v.is_additive as u8,
                    v.freq_hz,
                    v.dca_gain,
                    v.k015_voice[3],
                    v.k015_voice[2],
                    v.k015_keyon[9],
                    v.k015_keyon[10],
                    v.dcf_highpass as u8,
                    v.pan_l,
                    v.pan_r,
                    v.am_role
                ));
                for &x in &v.dbg_shaped {
                    txt.push_str(&format!(" {x:.6e}"));
                }
                if v.is_additive {
                    let r = &v.k018_regs;
                    let ram = &bus.k018_ram[..];
                    let page = |pg: usize| -> String {
                        (0..64)
                            .map(|h| format!("{:02x}", ram[pg * 0x80 + h * 2]))
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    txt.push_str(&format!(
                        " regs {:04x?} soft {} loud {}",
                        r,
                        page((r[0] & 0xFF) as usize),
                        page((r[0] >> 8) as usize)
                    ));
                }
                txt.push('\n');
            }
            fs::write(format!("{out_wav}.voices.txt"), txt).expect("write snapshot");
            let rest: Vec<MidiEvent> = events
                .iter()
                .filter(|e| e.time_sec > t)
                .map(|e| MidiEvent {
                    time_sec: e.time_sec - t,
                    bytes: e.bytes.clone(),
                })
                .collect();
            let (b, p) = render_sequence(&mut cpu, &mut bus, &rest, total - t, false);
            a.extend_from_slice(&b);
            (a, p)
        } else {
            render_sequence(&mut cpu, &mut bus, &events, total, false)
        };
        write_wav_stereo_16(Path::new(out_wav), SAMPLE_RATE, &samples).expect("write wav");
        let (peak, rms_db, _) = audio_stats(&samples);
        println!(
            "patch {} '{}' note {} vel {} -> {} (peak {:.3}, rms {:.1} dBFS)",
            patch,
            K5000FxConfig::patch_name(&bus.work_ram[..]),
            note,
            vel,
            out_wav,
            peak,
            rms_db
        );
        return;
    }
    if args.len() >= 2 && args[1] == "--bench" {
        let fw = args.get(2).map(|s| s.as_str()).unwrap_or("roms/STMATE.SYS");
        run_bench(fw, dry, boot_rom_data.as_deref(), pcm_rom_data.as_deref());
        return;
    }

    let fw_path = args.get(1).map(|s| s.as_str()).unwrap_or("roms/STMATE.SYS");
    let out_wav = args.get(2).map(|s| s.as_str()).unwrap_or("k5000_demo.wav");
    let patch_arg: Option<u8> = args.get(3).and_then(|s| s.parse::<u8>().ok());

    let fw = fs::read(fw_path).unwrap_or_else(|e| {
        eprintln!("Failed to read firmware '{}': {}", fw_path, e);
        std::process::exit(1);
    });

    let (mut cpu, mut bus) = boot_os(fw, boot_rom_data.as_deref(), pcm_rom_data.as_deref());
    bus.synth.enable_fx = !dry;
    bus.synth.trace = true;

    let events = build_demo_events(patch_arg);
    let duration_sec = 10.5;
    let t_render = Instant::now();
    let (samples, prof) = render_sequence(&mut cpu, &mut bus, &events, duration_sec, true);
    let elapsed = t_render.elapsed();

    let (peak, rms_db, max_delta) = audio_stats(&samples);
    write_wav_stereo_16(Path::new(out_wav), SAMPLE_RATE, &samples).expect("write wav");
    println!(
        "\nRendered {:.1}s stereo audio (patch '{}') to '{}' in {:.2?} ({:.2}x realtime!)",
        duration_sec,
        K5000FxConfig::patch_name(&bus.work_ram[..]),
        out_wav,
        elapsed,
        duration_sec / elapsed.as_secs_f64()
    );
    println!(
        "Profile: CPU={:.3}s, Synth+FX={:.3}s | Stats: add_on={}, pcm_on={}, peak={:.3}, rms={:.1} dBFS, max_delta={:.4}",
        prof.cpu_time.as_secs_f64(),
        prof.synth_time.as_secs_f64(),
        bus.synth.additive_keyons,
        bus.synth.pcm_keyons,
        peak,
        rms_db,
        max_delta
    );
}
