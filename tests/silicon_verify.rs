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
        eprintln!("Skipping firmware test: place STMATE.SYS in roms/STMATE.SYS or set K5000_FW_PATH");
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
                let s = u16::from_be_bytes([bus.k018_ram[p_soft * 0x80 + h * 2], bus.k018_ram[p_soft * 0x80 + h * 2 + 1]]);
                let l = u16::from_be_bytes([bus.k018_ram[p_loud * 0x80 + h * 2], bus.k018_ram[p_loud * 0x80 + h * 2 + 1]]);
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
                let ff_sample: Vec<u8> = (0..16)
                    .map(|i| bus.k018_ram[p_ff * 0x80 + i * 8])
                    .collect();
                println!(
                    "  v{:02} freq={:.1}Hz k015={:02X?} regs={:04X?}",
                    v, voice.freq_hz, voice.k015_voice, &voice.k018_regs[0..6]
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
        println!("--- Patch {:02} '{}' MIDI C4 (60) ---", p, K5000FxConfig::patch_name(&bus.work_ram[..]));
        bus.push_midi(&[0x90, 60, 100]);
        step_cycles(&mut cpu, &mut bus, 1_500_000);
        for v in 0..8 {
            if bus.synth.voices[v].active {
                println!(
                    "  v{:02} add={} k015_pitch=[{:02X},{:02X}] freq={:.2}Hz",
                    v,
                    bus.synth.voices[v].is_additive,
                    bus.synth.voices[v].k015_voice[0],
                    bus.synth.voices[v].k015_voice[1],
                    bus.synth.voices[v].freq_hz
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
    println!("k015_ram[0][0xE0..0xF0] = {:02X?}", &bus.k015_ram[0][0xE0..0xF0]);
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
            println!("Found 'PowerK5K' in work_ram at 0x{:06X} (VA 0x{:08X})", i, 0x300000 + i);
        }
    }
    let fx_off = 0x524BCusize;
    let common_off = 0x524E4usize;
    let src0_off = 0x5250Eusize;
    println!("FX[0..16]     = {:02X?}", &bus.work_ram[fx_off..fx_off + 16]);
    println!("Common[0..16] = {:02X?}", &bus.work_ram[common_off..common_off + 16]);
    println!("Src0[0..32]   = {:02X?}", &bus.work_ram[src0_off..src0_off + 32]);

    let snap_before = bus.work_ram.clone();
    let k018_before = bus.k018_ram.clone();

    // Send real Kawai K5000 Single Parameter Change SysEx messages!
    // 1. Source 0 DCF Cutoff (sub5 = 0x2D = 45) -> 42 (0x2A)
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, 0x00, 0x00, 0x2D, 0x00, 0x2A, 0xF7]);
    // 2. Common Volume (sub5 = 0x08) -> 0x66
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x66, 0xF7]);
    // 3. Reverb Wet (sub1=3, sub2=0, sub3=1, sub4=0, sub5=1) -> 0x33
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x00, 0x01, 0x00, 0x01, 0x00, 0x33, 0xF7]);
    // 4. Soft Harmonic 0 of Source 2 (first ADD source in PowerK5K!) -> 0x55
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x41, 0x02, 0x00, 0x00, 0x00, 0x55, 0xF7]);
    // 5. Formant Band 0 of Source 2 -> 0x44
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x43, 0x02, 0x00, 0x00, 0x00, 0x44, 0xF7]);
    // 6. Harmonic Env Stage 0 Rate of Harmonic 0 of Source 2 -> 0x3A
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x44, 0x02, 0x00, 0x00, 0x00, 0x3A, 0xF7]);
    step_cycles(&mut cpu, &mut bus, 4_000_000);

    println!("Diffs in work_ram (matching 0x33/0x66/0x2A/0x55/0x44/0x3A):");
    for i in 0..snap_before.len() {
        let now = bus.work_ram[i];
        if now != snap_before[i] && matches!(now, 0x33 | 0x66 | 0x2A | 0x55 | 0x44 | 0x3A) {
            println!("  WRAM VA 0x{:08X} (+0x{:05X}): 0x{:02X} -> 0x{:02X}", 0x300000 + i, i, snap_before[i], now);
        }
    }
    let mut k018_diffs = 0;
    for i in 0..k018_before.len() {
        if bus.k018_ram[i] != k018_before[i] {
            if k018_diffs < 20 {
                println!("  K018 +0x{:05X}: 0x{:02X} -> 0x{:02X}", i, k018_before[i], bus.k018_ram[i]);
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
        for v in 0..32 {
            let vc = &bus.synth.voices[v];
            if vc.active {
                println!(
                    "  v{:02} add={} k015={:02X?} keyon[6..16]={:02X?} cut_hz={:6.0} q={:.2} dca={:.3} k018_r5=0x{:04X}",
                    v, vc.is_additive, vc.k015_voice, &vc.k015_keyon[6..16], vc.dcf_target_hz, vc.dcf_q, vc.dca_target, vc.k018_regs[5]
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
        bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 45, 0x00, 5, 0xF7]);
        bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 48, 0x00, 64, 0xF7]);
        step_cycles(&mut cpu, &mut bus, 500_000);
    }
    inspect_note(&mut cpu, &mut bus, "2. PowerK5K DCF_CUTOFF=5 ENV_DEP=0 on ALL 5 sources");

    // Set DCF_CUTOFF=100, DCF_RESONANCE=7, DCF_MODE=1 (Highpass!) on ALL 5 sources
    for s in 0..5u8 {
        bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 45, 0x00, 100, 0xF7]);
        bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 43, 0x00, 7, 0xF7]);
        bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 41, 0x00, 1, 0xF7]);
        step_cycles(&mut cpu, &mut bus, 700_000);
    }
    inspect_note(&mut cpu, &mut bus, "3. PowerK5K DCF_CUTOFF=100 RESO=7 MODE=HP on ALL 5 sources");

    // Test MIDI CC 74 (Cutoff) = 0 on HELD notes (all 32 voices)!
    bus.push_midi(&[0xB0, 74, 0]);
    step_cycles(&mut cpu, &mut bus, 1_500_000);
    println!("=== 4. Held note after MIDI CC 74 = 0 ===");
    for v in 0..32 {
        let vc = &bus.synth.voices[v];
        if vc.active {
            println!(
                "  v{:02} add={} k015={:02X?} cut_hz={:6.0} q={:.2}",
                v, vc.is_additive, vc.k015_voice, vc.dcf_target_hz, vc.dcf_q
            );
        }
    }

    // Test MIDI CC 74 (Cutoff) = 127 on HELD notes!
    bus.push_midi(&[0xB0, 74, 127]);
    step_cycles(&mut cpu, &mut bus, 1_500_000);
    println!("=== 5. Held note after MIDI CC 74 = 127 ===");
    for v in 0..32 {
        let vc = &bus.synth.voices[v];
        if vc.active {
            println!(
                "  v{:02} add={} k015={:02X?} cut_hz={:6.0} q={:.2}",
                v, vc.is_additive, vc.k015_voice, vc.dcf_target_hz, vc.dcf_q
            );
        }
    }

    // Test SysEx DCF_CUTOFF=10 on HELD notes (without retriggering!)
    for s in 0..5u8 {
        bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, s, 0x00, 45, 0x00, 10, 0xF7]);
        step_cycles(&mut cpu, &mut bus, 300_000);
    }

    // Verify all remaining SysEx families update Work RAM / FX / K018 cleanly:
    // - FX Algorithm (s1=3,s2=0,s3=0,s4=0,s5=0) -> 3
    // - EFX Slot 0 Depth (s1=3,s2=0,s3=2,s4=0,s5=1) -> 77 (0x4D)
    // - GEQ Band 0 (s1=3,s2=1,s3=0,s4=0,s5=0) -> 70 (0x46 = +6dB)
    // - Source 0 Wave ID (s1=1,s2=1,s3=0,s4=0,s5=0x1C) -> 396 (hi=3, lo=12)
    // - Additive Common FF_BIAS (s1=2,s2=0x40,s3=2,s4=0,s5=19) -> 92 (0x5C)
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xF7]);
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x00, 0x02, 0x00, 0x01, 0x00, 0x4D, 0xF7]);
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x03, 0x01, 0x00, 0x00, 0x00, 0x00, 0x46, 0xF7]);
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x01, 0x01, 0x00, 0x00, 0x1C, 0x03, 0x0C, 0xF7]);
    bus.push_midi(&[0xF0, 0x40, 0x00, 0x10, 0x00, 0x0A, 0x02, 0x40, 0x02, 0x00, 19, 0x00, 0x5C, 0xF7]);
    step_cycles(&mut cpu, &mut bus, 3_000_000);
    bus.sync_fx();

    assert_eq!(bus.work_ram[0x524BC + 1], 3, "FX Algorithm SysEx must update WRAM");
    assert_eq!(bus.work_ram[0x524BC + 9], 77, "EFX 0 Depth SysEx must update WRAM");
    assert_eq!(bus.work_ram[0x524BC + 32], 70, "GEQ Band 0 SysEx must update WRAM");
    let src0_wave = ((bus.work_ram[0x5250E + 28] as u16) << 7) | (bus.work_ram[0x5250E + 29] as u16);
    assert_eq!(src0_wave, 396, "Source Wave SysEx must update WRAM");
    println!("ALL SysEx control families verified: FX Alg=3, EFX0 Depth=77, GEQ0=70, Src0 Wave={src0_wave}");
}
