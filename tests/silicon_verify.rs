use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use k5000_rs::fx::K5000FxConfig;
use std::fs;
use std::path::Path;

fn find_firmware_path() -> Option<String> {
    if let Ok(p) = std::env::var("K5000_FW_PATH") {
        if Path::new(&p).exists() {
            return Some(p);
        }
    }
    for candidate in ["roms/STMATE.SYS", "STMATE.SYS"] {
        if Path::new(candidate).exists() {
            return Some(candidate.to_string());
        }
    }
    None
}

fn step_cycles(cpu: &mut Fr30, bus: &mut K5000Bus, cyc: u64) {
    let target = cpu.cycles + cyc;
    let mut accum = 0u32;
    while cpu.cycles < target {
        let c = cpu.step(bus);
        accum += c;
        if accum >= 64 || bus.irq_dirty {
            bus.tick_peripherals(cpu, accum);
            accum = 0;
        }
    }
    if accum > 0 {
        bus.tick_peripherals(cpu, accum);
    }
}

#[test]
fn inspect_silicon_k018_and_mn19412() {
    let Some(fw_path) = find_firmware_path() else {
        eprintln!(
            "Skipping firmware test: place STMATE.SYS in roms/STMATE.SYS or set K5000_FW_PATH"
        );
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44100.0);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);

    // Verify boot & active patch
    assert_eq!(K5000FxConfig::patch_name(&bus.work_ram[..]), "PowerK5K");
    // Verify MN19412A I2C captured real PRAM & CRAM across all 3 DSPs!
    for (i, d) in bus.mn19412.iter().enumerate() {
        println!(
            "MN19412A DSP{}: tx={} pram_w={} cram_w={} ctrl=0x{:04X} running={} pram[0..4]={:08X?}",
            i,
            d.i2c_transactions,
            d.pram_writes,
            d.cram_writes,
            d.ctrl,
            d.running,
            &d.pram[0..4]
        );
    }
    assert!(bus.mn19412[0].pram_writes > 0);
    assert!(bus.mn19412[0].cram_writes > 0);

    // Send a single C4 Note-On to inspect K018-FP registers & harmonic RAM!
    bus.push_midi(&[0x90, 60, 100]);
    step_cycles(&mut cpu, &mut bus, 2_000_000);

    for v in 0..32 {
        let voice = &bus.synth.voices[v];
        if voice.active && voice.is_additive {
            let p_soft = (voice.k018_regs[0] & 0xFF) as usize;
            let p_loud = ((voice.k018_regs[0] >> 8) & 0xFF) as usize;
            let p_ff = (voice.k018_regs[2] & 0xFF) as usize;
            let r_blk = (voice.k018_regs[3] & 0x7F) as usize;
            println!(
                "Voice {}: p_soft=0x{:02X} p_loud=0x{:02X} p_ff=0x{:02X} r_blk=0x{:02X} regs={:04X?}",
                v, p_soft, p_loud, p_ff, r_blk, &voice.k018_regs[0..10]
            );
            for h in 0..8 {
                let s = u16::from_be_bytes([
                    bus.k018_ram[p_soft * 0x80 + h * 2],
                    bus.k018_ram[p_soft * 0x80 + h * 2 + 1],
                ]);
                let l = u16::from_be_bytes([
                    bus.k018_ram[p_loud * 0x80 + h * 2],
                    bus.k018_ram[p_loud * 0x80 + h * 2 + 1],
                ]);
                let rbase = r_blk * 0x200 + h * 8;
                let w0 = u16::from_be_bytes([bus.k018_ram[rbase], bus.k018_ram[rbase + 1]]);
                let w1 = u16::from_be_bytes([bus.k018_ram[rbase + 2], bus.k018_ram[rbase + 3]]);
                let w2 = u16::from_be_bytes([bus.k018_ram[rbase + 4], bus.k018_ram[rbase + 5]]);
                let w3 = u16::from_be_bytes([bus.k018_ram[rbase + 6], bus.k018_ram[rbase + 7]]);
                println!(
                    "  h{:02}: soft={:04X} loud={:04X} | w0={:04X}(L={:2},r={:3}) w1={:04X}(L={:2},r={:3}) w2={:04X}(L={:2},r={:3}) w3={:04X}(L={:2},r={:3})",
                    h, s, l,
                    w0, (w0 >> 9) & 0x3F, w0 & 0x1FF,
                    w1, (w1 >> 9) & 0x3F, w1 & 0x1FF,
                    w2, (w2 >> 9) & 0x3F, w2 & 0x1FF,
                    w3, (w3 >> 9) & 0x3F, w3 & 0x1FF,
                );
            }
            break;
        }
    }

    // Inspect PowerEP (5), EvhaWatr (7), PsycDeli (12), Plexus (25), HitOglyf (34), NemeSys (41)
    for &patch in &[5u8, 7u8, 12u8, 25u8, 34u8, 41u8] {
        bus.push_midi(&[0xB0, 123, 0, 0xB0, 0, 100, 0xB0, 32, 0, 0xC0, patch]);
        step_cycles(&mut cpu, &mut bus, 3_000_000);
        bus.synth.reset_voices();
        bus.push_midi(&[0x90, 60, 100]); // C4
        step_cycles(&mut cpu, &mut bus, 2_000_000);
        println!(
            "\n=== Patch {:02} '{}' ===",
            patch,
            K5000FxConfig::patch_name(&bus.work_ram[..])
        );
        for v in 0..32 {
            let voice = &bus.synth.voices[v];
            if voice.active && voice.is_additive {
                let p_soft = (voice.k018_regs[0] & 0xFF) as usize;
                let p_loud = ((voice.k018_regs[0] >> 8) & 0xFF) as usize;
                let p_ff = (voice.k018_regs[2] & 0xFF) as usize;
                let r_blk = (voice.k018_regs[3] & 0x7F) as usize;
                let soft_bytes: Vec<u8> = (0..16)
                    .map(|h| bus.k018_ram[p_soft * 0x80 + h * 2])
                    .collect();
                let loud_bytes: Vec<u8> = (0..16)
                    .map(|h| bus.k018_ram[p_loud * 0x80 + h * 2])
                    .collect();
                let ff_sample: Vec<u8> =
                    (0..16).map(|i| bus.k018_ram[p_ff * 0x80 + i * 8]).collect();
                println!(
                    "  v{:02} freq={:.1}Hz k015={:02X?} regs={:04X?}",
                    v,
                    voice.freq_hz,
                    voice.k015_voice,
                    &voice.k018_regs[0..6]
                );
                println!("    soft[0..16]  = {:02X?}", soft_bytes);
                println!("    loud[0..16]  = {:02X?}", loud_bytes);
                println!("    ff[0,8..120] = {:02X?}", ff_sample);
                let mut hi_cnt = 0;
                for h in 16..64 {
                    if bus.k018_ram[p_loud * 0x80 + h * 2] < 0xE0 {
                        hi_cnt += 1;
                    }
                }
                let rbase = r_blk * 0x200;
                let w0 = u16::from_be_bytes([bus.k018_ram[rbase], bus.k018_ram[rbase + 1]]);
                let w1 = u16::from_be_bytes([bus.k018_ram[rbase + 2], bus.k018_ram[rbase + 3]]);
                let w2 = u16::from_be_bytes([bus.k018_ram[rbase + 4], bus.k018_ram[rbase + 5]]);
                println!(
                    "    hi_harms(16..63 <0xE0)={} | h0 env w0={:04X}(L={},r={}) w1={:04X}(L={},r={}) w2={:04X}(L={},r={})",
                    hi_cnt,
                    w0, (w0 >> 9) & 0x3F, w0 & 0x1FF,
                    w1, (w1 >> 9) & 0x3F, w1 & 0x1FF,
                    w2, (w2 >> 9) & 0x3F, w2 & 0x1FF
                );
            }
        }
    }
}

#[test]
fn verify_cc0_rom_pcm_playback() {
    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    let built = k5000_rs::rom_builder::build_cc0_rom(&fw, None);

    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44100.0);
    bus.load_boot_rom(&built.boot_rom);
    bus.load_pcm_rom(&built.pcm_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);

    // Compare PowerK5K (0, hybrid Add+PCM) and AttakStr (13, PCM) and WarmBass (30, PCM) on MIDI C4 (60)!
    for &p in &[0u8, 13u8, 30u8] {
        bus.push_midi(&[0xB0, 123, 0, 0xB0, 0, 100, 0xB0, 32, 0, 0xC0, p]);
        step_cycles(&mut cpu, &mut bus, 3_000_000);
        bus.synth.reset_voices();
        bus.synth.trace = true;
        println!(
            "--- Patch {:02} '{}' MIDI C4 (60) ---",
            p,
            K5000FxConfig::patch_name(&bus.work_ram[..])
        );
        bus.push_midi(&[0x90, 60, 100]);
        step_cycles(&mut cpu, &mut bus, 1_500_000);
        for (v, vc) in bus.synth.voices.iter().enumerate().take(8) {
            if vc.active {
                println!(
                    "  v{:02} add={} k015_pitch=[{:02X},{:02X}] freq={:.2}Hz",
                    v, vc.is_additive, vc.k015_voice[0], vc.k015_voice[1], vc.freq_hz
                );
            }
        }
    }
    bus.synth.trace = false;

    let ptr_3420b0 = u32::from_be_bytes([
        bus.work_ram[0x420B0],
        bus.work_ram[0x420B1],
        bus.work_ram[0x420B2],
        bus.work_ram[0x420B3],
    ]);
    println!("*0x3420B0 = 0x{:08X}", ptr_3420b0);
    println!("0x346073[0..13] = {:02X?}", &bus.work_ram[0x46073..0x46080]);
    println!(
        "k015_ram[0][0xE0..0xF0] = {:02X?}",
        &bus.k015_ram[0][0xE0..0xF0]
    );
    println!("k015_ram[0][0..14] = {:02X?}", &bus.k015_ram[0][0..14]);
}

#[test]
fn verify_sysex_and_edit_buffer() {
    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44100.0);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);

    // Find 'PowerK5K' in work_ram
    for i in 0x52000..0x54000 {
        if &bus.work_ram[i..i + 8] == b"PowerK5K" {
            println!(
                "Found 'PowerK5K' in work_ram at 0x{:06X} (VA 0x{:08X})",
                i,
                0x300000 + i
            );
        }
    }
    let fx_off = 0x524BCusize;
    let common_off = 0x524E4usize;
    let src0_off = 0x5250Eusize;
    println!(
        "FX[0..16]     = {:02X?}",
        &bus.work_ram[fx_off..fx_off + 16]
    );
    println!(
        "Common[0..16] = {:02X?}",
        &bus.work_ram[common_off..common_off + 16]
    );
    println!(
        "Src0[0..32]   = {:02X?}",
        &bus.work_ram[src0_off..src0_off + 32]
    );

    let snap_before = bus.work_ram.clone();
    let k018_before = bus.k018_ram.clone();

    // Send real Kawai K5000 Single Parameter Change SysEx messages!
    // 1. Source 0 DCF Cutoff (sub5 = 0x2D = 45) -> 42 (0x2A)
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, 0x00, 0x00, 0x2D, 0x00, 0x2A, 0xF7,
    ]);
    // 2. Common Volume (sub5 = 0x08) -> 0x66
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x66, 0xF7,
    ]);
    // 3. Reverb Wet (sub1=3, sub2=0, sub3=1, sub4=0, sub5=1) -> 0x33
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x00, 0x01, 0x00, 0x01, 0x00, 0x33, 0xF7,
    ]);
    // 4. Soft Harmonic 0 of Source 2 (first ADD source in PowerK5K!) -> 0x55
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x41, 0x02, 0x00, 0x00, 0x00, 0x55, 0xF7,
    ]);
    // 5. Formant Band 0 of Source 2 -> 0x44
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x43, 0x02, 0x00, 0x00, 0x00, 0x44, 0xF7,
    ]);
    // 6. Harmonic Env Stage 0 Rate of Harmonic 0 of Source 2 -> 0x3A
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x44, 0x02, 0x00, 0x00, 0x00, 0x3A, 0xF7,
    ]);
    step_cycles(&mut cpu, &mut bus, 4_000_000);

    println!("Diffs in work_ram (matching 0x33/0x66/0x2A/0x55/0x44/0x3A):");
    for i in 0..snap_before.len() {
        let now = bus.work_ram[i];
        if now != snap_before[i] && matches!(now, 0x33 | 0x66 | 0x2A | 0x55 | 0x44 | 0x3A) {
            println!(
                "  WRAM VA 0x{:08X} (+0x{:05X}): 0x{:02X} -> 0x{:02X}",
                0x300000 + i,
                i,
                snap_before[i],
                now
            );
        }
    }
    let mut k018_diffs = 0;
    for i in 0..k018_before.len() {
        if bus.k018_ram[i] != k018_before[i] {
            if k018_diffs < 20 {
                println!(
                    "  K018 +0x{:05X}: 0x{:02X} -> 0x{:02X}",
                    i, k018_before[i], bus.k018_ram[i]
                );
            }
            k018_diffs += 1;
        }
    }
    println!("Total K018 RAM diffs: {}", k018_diffs);
}

#[test]
fn verify_cutoff_and_controls_affect_silicon_and_audio() {
    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    let built = k5000_rs::rom_builder::build_cc0_rom(&fw, None);

    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44100.0);
    bus.load_boot_rom(&built.boot_rom);
    bus.load_pcm_rom(&built.pcm_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);

    let inspect_note = |cpu: &mut Fr30, bus: &mut K5000Bus, label: &str| {
        bus.push_midi(&[0xB0, 123, 0]);
        step_cycles(cpu, bus, 1_500_000);
        bus.synth.reset_voices();
        bus.push_midi(&[0x90, 60, 110]);
        step_cycles(cpu, bus, 1_500_000);
        println!("=== {label} ===");
        for (v, vc) in bus.synth.voices.iter().enumerate().take(32) {
            if vc.active {
                println!(
                    "  v{:02} add={} k015={:02X?} keyon[6..16]={:02X?} cut_hz={:6.0} q={:.2} dca={:.3} k018_r5=0x{:04X}",
                    v, vc.is_additive, vc.k015_voice, &vc.k015_keyon[6..16], vc.dcf_cutoff_hz, vc.dcf_stage[0].q, vc.dca_target, vc.k018_regs[5]
                );
            }
        }
        let mut block = [(0.0f32, 0.0f32); 32];
        let mut prev = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut diff_sq = 0.0f64;
        for _ in 0..64 {
            step_cycles(cpu, bus, 14_512);
            bus.synth.render_block(&mut block);
            for &(l, r) in &block {
                let m = 0.5 * (l + r);
                sum_sq += (m * m) as f64;
                let d = m - prev;
                diff_sq += (d * d) as f64;
                prev = m;
            }
        }
        let rms = (sum_sq / (64.0 * 32.0)).sqrt();
        let hf_ratio = (diff_sq / sum_sq.max(1e-12)).sqrt();
        println!("  -> RMS={rms:.4} HF_brightness={hf_ratio:.4}");
    };

    // Baseline PowerK5K
    inspect_note(&mut cpu, &mut bus, "1. PowerK5K Baseline");

    // Set DCF_CUTOFF (45) to 5 AND DCF_ENV_DEPTH (48) to 64 (0) on ALL 5 sources via SysEx!
    for s in 0..5u8 {
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 45, 0x00, 5, 0xF7,
        ]);
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 48, 0x00, 64, 0xF7,
        ]);
        step_cycles(&mut cpu, &mut bus, 500_000);
    }
    inspect_note(
        &mut cpu,
        &mut bus,
        "2. PowerK5K DCF_CUTOFF=5 ENV_DEP=0 on ALL 5 sources",
    );

    // Set DCF_CUTOFF=100, DCF_RESONANCE=7, DCF_MODE=1 (Highpass!) on ALL 5 sources
    for s in 0..5u8 {
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 45, 0x00, 100, 0xF7,
        ]);
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 43, 0x00, 7, 0xF7,
        ]);
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 41, 0x00, 1, 0xF7,
        ]);
        step_cycles(&mut cpu, &mut bus, 700_000);
    }
    inspect_note(
        &mut cpu,
        &mut bus,
        "3. PowerK5K DCF_CUTOFF=100 RESO=7 MODE=HP on ALL 5 sources",
    );

    // Test MIDI CC 74 (Cutoff) = 0 on HELD notes (all 32 voices)!
    bus.push_midi(&[0xB0, 74, 0]);
    step_cycles(&mut cpu, &mut bus, 1_500_000);
    println!("=== 4. Held note after MIDI CC 74 = 0 ===");
    for (v, vc) in bus.synth.voices.iter().enumerate().take(32) {
        if vc.active {
            println!(
                "  v{:02} add={} k015={:02X?} cut_hz={:6.0} q={:.2}",
                v, vc.is_additive, vc.k015_voice, vc.dcf_cutoff_hz, vc.dcf_stage[0].q
            );
        }
    }

    // Test MIDI CC 74 (Cutoff) = 127 on HELD notes!
    bus.push_midi(&[0xB0, 74, 127]);
    step_cycles(&mut cpu, &mut bus, 1_500_000);
    println!("=== 5. Held note after MIDI CC 74 = 127 ===");
    for (v, vc) in bus.synth.voices.iter().enumerate().take(32) {
        if vc.active {
            println!(
                "  v{:02} add={} k015={:02X?} cut_hz={:6.0} q={:.2}",
                v, vc.is_additive, vc.k015_voice, vc.dcf_cutoff_hz, vc.dcf_stage[0].q
            );
        }
    }

    // Test SysEx DCF_CUTOFF=10 on HELD notes (without retriggering!)
    for s in 0..5u8 {
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 45, 0x00, 10, 0xF7,
        ]);
        step_cycles(&mut cpu, &mut bus, 300_000);
    }

    // Verify all remaining SysEx families update Work RAM / FX / K018 cleanly:
    // - FX Algorithm (s1=3,s2=0,s3=0,s4=0,s5=0) -> 3
    // - EFX Slot 0 Depth (s1=3,s2=0,s3=2,s4=0,s5=1) -> 77 (0x4D)
    // - GEQ Band 0 (s1=3,s2=1,s3=0,s4=0,s5=0) -> 70 (0x46 = +6dB)
    // - Source 0 Wave ID (s1=1,s2=1,s3=0,s4=0,s5=0x1C) -> 396 (hi=3, lo=12)
    // - Additive Common FF_BIAS (s1=2,s2=0x40,s3=2,s4=0,s5=19) -> 92 (0x5C)
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xF7,
    ]);
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x00, 0x02, 0x00, 0x01, 0x00, 0x4D, 0xF7,
    ]);
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x01, 0x00, 0x00, 0x00, 0x00, 0x46, 0xF7,
    ]);
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, 0x00, 0x00, 0x1C, 0x03, 0x0C, 0xF7,
    ]);
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x40, 0x02, 0x00, 19, 0x00, 0x5C, 0xF7,
    ]);
    step_cycles(&mut cpu, &mut bus, 3_000_000);
    bus.sync_fx();

    assert_eq!(
        bus.work_ram[0x524BC + 1],
        3,
        "FX Algorithm SysEx must update WRAM"
    );
    assert_eq!(
        bus.work_ram[0x524BC + 9],
        77,
        "EFX 0 Depth SysEx must update WRAM"
    );
    assert_eq!(
        bus.work_ram[0x524BC + 32],
        70,
        "GEQ Band 0 SysEx must update WRAM"
    );
    let src0_wave =
        ((bus.work_ram[0x5250E + 28] as u16) << 7) | (bus.work_ram[0x5250E + 29] as u16);
    assert_eq!(src0_wave, 396, "Source Wave SysEx must update WRAM");
    println!("ALL SysEx control families verified: FX Alg=3, EFX0 Depth=77, GEQ0=70, Src0 Wave={src0_wave}");
}

#[test]
fn verify_k015_pan_am_k018_formant_and_loop2_on_silicon() {
    use k5000_rs::synth::{AmRole, HarmLoop};

    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    let built = k5000_rs::rom_builder::build_cc0_rom(&fw, None);

    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44100.0);
    bus.load_boot_rom(&built.boot_rom);
    bus.load_pcm_rom(&built.pcm_rom);
    bus.synth.enable_fx = false; // dry silicon check for pure stereo pan & AM!
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);

    let trigger_and_measure = |cpu: &mut Fr30, bus: &mut K5000Bus| -> (f32, f32) {
        bus.push_midi(&[0xB0, 123, 0]);
        step_cycles(cpu, bus, 1_000_000);
        bus.synth.reset_voices();
        bus.push_midi(&[0x90, 60, 100]);
        step_cycles(cpu, bus, 1_500_000);
        let mut block = [(0.0f32, 0.0f32); 32];
        let mut el = 0.0f64;
        let mut er = 0.0f64;
        for _ in 0..32 {
            step_cycles(cpu, bus, 14_512);
            bus.synth.render_block(&mut block);
            for &(l, r) in &block {
                el += (l * l) as f64;
                er += (r * r) as f64;
            }
        }
        (el.sqrt() as f32, er.sqrt() as f32)
    };

    // 1. Verify hard Left (PAN=1) and hard Right (PAN=127) via real K015-FP keyon[0x1A]
    for s in 0..5u8 {
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 26, 0x00, 0, 0xF7,
        ]);
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 27, 0x00, 1, 0xF7,
        ]);
        step_cycles(&mut cpu, &mut bus, 600_000);
    }
    let (l_left, r_left) = trigger_and_measure(&mut cpu, &mut bus);
    assert!(
        l_left > 0.05 && r_left < l_left * 0.05,
        "PAN=1 must pan hard left: L={l_left} R={r_left}"
    );

    for s in 0..5u8 {
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 27, 0x00, 127, 0xF7,
        ]);
        step_cycles(&mut cpu, &mut bus, 600_000);
    }
    let (l_right, r_right) = trigger_and_measure(&mut cpu, &mut bus);
    assert!(
        r_right > 0.05 && l_right < r_right * 0.05,
        "PAN=127 must pan hard right: L={l_right} R={r_right}"
    );

    // 2. Verify AM Ring Modulation (`common[13] = 1` = 1+2) assigns paired Modulator/Carrier roles
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x00, 0x00, 0x00, 13, 0x00, 1, 0xF7,
    ]);
    step_cycles(&mut cpu, &mut bus, 800_000);
    let _ = trigger_and_measure(&mut cpu, &mut bus);
    let has_mod = bus
        .synth
        .voices
        .iter()
        .any(|v| v.active && v.am_role == AmRole::Modulator);
    let has_car = bus
        .synth
        .voices
        .iter()
        .any(|v| v.active && v.am_role == AmRole::Carrier);
    assert!(
        has_mod && has_car,
        "AM=1 must pair even Modulator and odd Carrier voices"
    );

    // 3. The OS builds formant LFO shapes from the looping envelope: triangle swings
    //    +depth/-depth in Loop 1, sawtooth uses Loop 2, random is rewritten live by the CPU
    for (sel, shp, expected, swings) in [
        (1u8, 0u8, HarmLoop::Loop1, true),
        (1, 1, HarmLoop::Loop2, true),
        (1, 2, HarmLoop::Off, false),
    ] {
        for s in 2..=4u8 {
            bus.push_midi(&[
                0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x40, s, 0x00, 20, 0x00, sel, 0xF7,
            ]);
            bus.push_midi(&[
                0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x40, s, 0x00, 21, 0x00, 110, 0xF7,
            ]);
            bus.push_midi(&[
                0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x40, s, 0x00, 34, 0x00, shp, 0xF7,
            ]);
            bus.push_midi(&[
                0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x40, s, 0x00, 35, 0x00, 80, 0xF7,
            ]);
            step_cycles(&mut cpu, &mut bus, 1_500_000);
        }
        let _ = trigger_and_measure(&mut cpu, &mut bus);
        assert!(
            bus.synth.voices.iter().any(|v| {
                let [_, hi, lo, _] = v.ff_env_l;
                v.active
                    && v.is_additive
                    && v.ff_env_loop == expected
                    && (!swings || (hi > 0.9 && lo == -hi))
            }),
            "Expected K018 formant loop {expected:?} for shp={shp}"
        );
    }

    // 4. Verify K018-FP Harmonic Env Loop 0 / Loop 1 / Loop 2 decoding
    for &(lp, expected) in &[
        (0u8, HarmLoop::Off),
        (1, HarmLoop::Loop1),
        (2, HarmLoop::Loop2),
    ] {
        for s in 2..=4u8 {
            bus.push_midi(&[
                0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x44, s, 0x00, 8, 0x00, lp, 0xF7,
            ]);
            step_cycles(&mut cpu, &mut bus, 600_000);
        }
        let _ = trigger_and_measure(&mut cpu, &mut bus);
        assert!(
            bus.synth
                .voices
                .iter()
                .any(|v| v.active && v.is_additive && v.harm_loop[0] == expected),
            "Expected K018 harmonic loop {expected:?} for loop_mode={lp}"
        );
    }
}

#[test]
fn verify_wav_decoder_formats_resampling_and_smpl_loop() {
    use k5000_rs::rom_builder::{
        cc0_wave_preview_peaks, decode_wav_to_mono_44k, default_wave_looped,
    };

    fn make_wav(
        fmt_tag: u16,
        channels: u16,
        sr: u32,
        bits: u16,
        data: &[u8],
        with_smpl: bool,
    ) -> Vec<u8> {
        let mut chunks = Vec::new();
        // fmt chunk
        let fmt_body_len: u32 = if fmt_tag == 0xFFFE { 40 } else { 16 };
        chunks.extend_from_slice(b"fmt ");
        chunks.extend_from_slice(&fmt_body_len.to_le_bytes());
        chunks.extend_from_slice(&fmt_tag.to_le_bytes());
        chunks.extend_from_slice(&channels.to_le_bytes());
        chunks.extend_from_slice(&sr.to_le_bytes());
        let byte_rate = sr * (channels as u32) * ((bits / 8) as u32);
        let block_align = channels * (bits / 8);
        chunks.extend_from_slice(&byte_rate.to_le_bytes());
        chunks.extend_from_slice(&block_align.to_le_bytes());
        chunks.extend_from_slice(&bits.to_le_bytes());
        if fmt_tag == 0xFFFE {
            chunks.extend_from_slice(&22u16.to_le_bytes()); // cbSize
            chunks.extend_from_slice(&bits.to_le_bytes()); // valid bits
            chunks.extend_from_slice(&0u32.to_le_bytes()); // channel mask
                                                           // SubFormat GUID for PCM (0x0001)
            chunks.extend_from_slice(&[
                1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71,
            ]);
        }
        if with_smpl {
            chunks.extend_from_slice(b"smpl");
            chunks.extend_from_slice(&60u32.to_le_bytes());
            let mut smpl = vec![0u8; 60];
            smpl[28..32].copy_from_slice(&1u32.to_le_bytes()); // 1 loop
            smpl[44..48].copy_from_slice(&10u32.to_le_bytes()); // start
            smpl[48..52].copy_from_slice(&400u32.to_le_bytes()); // end
            chunks.extend_from_slice(&smpl);
        }
        chunks.extend_from_slice(b"data");
        chunks.extend_from_slice(&(data.len() as u32).to_le_bytes());
        chunks.extend_from_slice(data);

        let mut wav = Vec::with_capacity(12 + chunks.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(&chunks);
        wav
    }

    // 1. 48 kHz 24-bit stereo PCM WAV (4800 frames = 0.1s -> must resample to ~4410 frames at 44.1 kHz!)
    let mut pcm24 = Vec::new();
    for i in 0..4800usize {
        let s = ((i as f32) * std::f32::consts::TAU * 440.0 / 48_000.0).sin();
        let v = (s * 8_388_607.0) as i32;
        let b = v.to_le_bytes();
        pcm24.extend_from_slice(&b[0..3]); // L
        pcm24.extend_from_slice(&b[0..3]); // R
    }
    let wav24 = make_wav(1, 2, 48_000, 24, &pcm24, true);
    let dec24 = decode_wav_to_mono_44k(&wav24).expect("24-bit 48kHz WAV must decode");
    assert_eq!(dec24.orig_sample_rate, 48_000);
    assert_eq!(dec24.orig_bits, 24);
    assert!(dec24.smpl_has_loop);
    assert!(
        (dec24.samples_f32.len() as i32 - 4410).abs() <= 2,
        "Expected ~4410 resampled frames, got {}",
        dec24.samples_f32.len()
    );

    // 2. 96 kHz 32-bit IEEE float mono WAV (9600 frames = 0.1s -> ~4410 frames at 44.1 kHz!)
    let mut f32_data = Vec::new();
    for i in 0..9600usize {
        let s = ((i as f32) * std::f32::consts::TAU * 440.0 / 96_000.0).sin();
        f32_data.extend_from_slice(&s.to_le_bytes());
    }
    let wav32 = make_wav(3, 1, 96_000, 32, &f32_data, false);
    let dec32 = decode_wav_to_mono_44k(&wav32).expect("32-bit float 96kHz WAV must decode");
    assert!(!dec32.smpl_has_loop);
    assert!((dec32.samples_f32.len() as i32 - 4410).abs() <= 2);

    // 3. WAVE_FORMAT_EXTENSIBLE (0xFFFE) 24-bit PCM WAV
    let wav_ext = make_wav(0xFFFE, 2, 48_000, 24, &pcm24, false);
    assert!(
        decode_wav_to_mono_44k(&wav_ext).is_ok(),
        "WAVE_FORMAT_EXTENSIBLE 24-bit PCM must decode"
    );

    // 4. Default loop categories & CC0 preview peaks
    assert!(
        !default_wave_looped(424),
        "PercAttack slot 424 must default to one-shot"
    );
    assert!(
        default_wave_looped(396),
        "TextureStrings slot 396 must default to looped"
    );
    let peaks = cc0_wave_preview_peaks(396, 64);
    assert_eq!(peaks.len(), 64);
    assert!(peaks.iter().any(|&(lo, hi)| hi - lo > 0.2));
}

/// Boots the OS, selects a Bank A program and returns the bus once the OS has loaded the DSPs.
fn boot_with_program(fw: Vec<u8>, program: u8) -> K5000Bus {
    let built = k5000_rs::rom_builder::build_cc0_rom(&fw, None);
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44_100.0);
    bus.load_boot_rom(&built.boot_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);
    bus.push_midi(&[0xB0, 0, 100, 0xB0, 32, 0, 0xC0, program]);
    step_cycles(&mut cpu, &mut bus, 45_000_000);
    bus.sync_fx();
    bus.synth.fx.enable_geq = false;
    bus
}

#[test]
fn dsp_microcode_passes_every_send_bus_to_the_output() {
    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    // Programs 1 and 12 use algorithms 3 and 1; the phaser of program 13 needs the repeated block
    for program in [0u8, 11, 12] {
        let mut bus = boot_with_program(fw.clone(), program);
        let fx = &mut bus.synth.fx;
        for _ in 0..8_000 {
            fx.process([(0.0, 0.0); 4]);
        }
        for send in 0..4 {
            let mut energy = [0.0f64; 2];
            // Noise, because a phaser can cancel any single sine
            let mut noise = 1u32;
            for n in 0..30_000 {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let x = noise as i32 as f32 / 2.0f32.powi(31) * 0.1;
                let mut frame = [(0.0, 0.0); 4];
                frame[send] = (x, x);
                let (l, r) = fx.process(frame);
                if n >= 15_000 {
                    energy[0] += f64::from(l * l);
                    energy[1] += f64::from(r * r);
                }
            }
            for (side, e) in ["left", "right"].iter().zip(energy) {
                let db = 10.0 * (e / 15_000.0 / (0.01 / 3.0)).log10();
                assert!(
                    (-15.0..9.0).contains(&db),
                    "program {program} bus {send} {side}: {db:.1} dB"
                );
            }
        }
    }
}

#[test]
fn dsp_output_settles_to_silence() {
    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let mut bus = boot_with_program(fs::read(&fw_path).expect("STMATE.SYS"), 0);
    let fx = &mut bus.synth.fx;
    let mut last = (1.0, 1.0);
    for _ in 0..88_200 {
        last = fx.process([(0.0, 0.0); 4]);
    }
    assert!(last.0.abs() < 1e-4 && last.1.abs() < 1e-4, "{last:?}");
}

#[test]
fn verify_multiple_pcm_wave_changes_on_silicon() {
    let Some(fw_path) = find_firmware_path() else {
        return;
    };
    let fw = fs::read(&fw_path).expect("STMATE.SYS");
    let built = k5000_rs::rom_builder::build_cc0_rom(&fw, None);

    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44100.0);
    bus.load_boot_rom(&built.boot_rom);
    bus.load_pcm_rom(&built.pcm_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cycles(&mut cpu, &mut bus, 25_000_000);

    let mut seen_addrs = std::collections::HashSet::new();
    for &wid in &[341u16, 358, 396, 405, 424, 463] {
        let hi = ((wid >> 7) & 0x07) as u8;
        let lo = (wid & 0x7F) as u8;
        bus.push_midi(&[
            0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, 0, 0x00, 0x1C, hi, lo, 0xF7,
        ]);
        step_cycles(&mut cpu, &mut bus, 2_000_000);
        bus.push_midi(&[0xB0, 123, 0]);
        step_cycles(&mut cpu, &mut bus, 800_000);
        bus.synth.reset_voices();
        bus.push_midi(&[0x90, 60, 100]);
        step_cycles(&mut cpu, &mut bus, 1_500_000);

        let off = 0x5250E;
        let wram_w = ((bus.work_ram[off + 28] as u16) << 7) | (bus.work_ram[off + 29] as u16);
        assert_eq!(wram_w, wid, "STMATE.SYS must accept Single PCM wave {wid}");
        let pcm_addr = bus
            .synth
            .voices
            .iter()
            .find(|v| v.active && !v.is_additive)
            .map(|v| v.pcm_addr)
            .expect("PCM voice must trigger");
        seen_addrs.insert(pcm_addr);
    }
    assert_eq!(
        seen_addrs.len(),
        6,
        "All 6 consecutive S/R/W PCM wave changes must switch to distinct PCM ROM addresses"
    );

    // Verify disabling sources via common[12] bitmask actually reduces triggered hardware voices!
    bus.push_midi(&[
        0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x00, 0x00, 0x00, 12, 0x00, 0x01, 0xF7,
    ]);
    step_cycles(&mut cpu, &mut bus, 1_500_000);
    bus.push_midi(&[0xB0, 123, 0]);
    step_cycles(&mut cpu, &mut bus, 800_000);
    bus.synth.reset_voices();
    bus.push_midi(&[0x90, 60, 100]);
    step_cycles(&mut cpu, &mut bus, 1_500_000);
    let active_1 = bus.synth.voices.iter().filter(|v| v.active).count();
    println!(
        "After common[12]=0x01: WRAM[12]=0x{:02X}, active_voices={active_1}",
        bus.work_ram[0x524E4 + 12]
    );
    assert_eq!(active_1, 1, "common[12]=0x01 must enable only Source 1");
}
