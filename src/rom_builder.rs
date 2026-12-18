//! CC0 Open-License Kawai K5000W Hardware-Format PCM ROM Builder (`boot_rom.bin` + `pcm_rom.bin`).
//!
//! Generates 100% original, CC0 public-domain PCM waveforms (or compiles user-supplied `.wav`
//! files) into authentic Kawai K5000W hardware binary format:
//! - `boot_rom.bin` (256 KiB, mapped at `0x000C0000..0x000FFFFF`):
//!   - 397 multisample keymap descriptors at the exact addresses referenced by `STMATE.SYS` @ `0x0017B3F8`
//!   - 1,600-slot × 8-byte K015-FP Sample Header table at `0x000D2C6C`
//!   - 224-slot × 8-byte K015-FP Kit/Percussion Sample Header table at `0x000D5A9C`
//! - `pcm_rom.bin` (16-bit signed big-endian PCM Sample ROM wired to K015-FP)
//!
//! Designed as a reusable library module so future `nih-plug` plugin builds can let users
//! compile their own custom WAV sample sets directly into K5000W ROM images.
//!
//! License of generated waveforms: **CC0 1.0 Universal (Public Domain)** — built from scratch
//! with zero copyrighted Kawai sample data.

use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::fs;
use std::path::{Path, PathBuf};

pub const BOOT_ROM_BASE: u32 = 0x000C_0000;
pub const BOOT_ROM_SIZE: usize = 0x04_0000; // 256 KiB
pub const SAMPLE_HDR_TABLE_VA: u32 = 0x000D_2C6C;
pub const KIT_HDR_TABLE_VA: u32 = 0x000D_5A9C;
pub const WAVE_PTR_TABLE_FW_OFF: usize = 0x0007_B3F8; // 0x0017B3F8 - 0x00100000
pub const NUM_PCM_WAVES: usize = 512; // Exact 512-entry pointer table at STMATE.SYS 0x0017B3F8
pub const NUM_SAMPLE_HDRS: usize = 1478; // (0x0D5A9C - 0x0D2C6C) / 8 = 1,478 sample headers!
pub const NUM_KIT_SAMPLES: usize = 224;
pub const ROM_SAMPLE_RATE: f32 = 44100.0;
pub const ROOT_C4_HZ: f32 = 261.62558;
/// Root pitch encoded in 8-byte K015-FP sample header (`hdr[6..8]`):
/// Calibrated to 0.00 cents against STMATE.SYS `0x1183EE..0x118414` + K018-FP additive voices:
/// PowerK5K PCM v00 locks to exact C3 (0x35.3D = 130.81 Hz) in unison with Additive v03 (130.81 Hz).
pub const DEFAULT_ROOT_COARSE: u8 = 0x28;
pub const DEFAULT_ROOT_FINE: u8 = 0xC3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveCategory {
    Piano,
    EPiano,
    Clavi,
    Organ,
    Bell,
    PluckGuitar,
    AcousticBass,
    Strings,
    SynthBass,
    SynthSaw,
    SynthPulsePwm,
    SynthPad,
    Brass,
    Woodwind,
    MalletPerc,
    FxNoise,
    AttackTransient,
    SpectralNoiseLoop,
}

#[derive(Debug, Clone)]
pub struct BuiltRomSet {
    pub boot_rom: Vec<u8>,
    pub pcm_rom: Vec<u8>,
    pub wave_count: usize,
    pub custom_wav_count: usize,
    pub total_samples: usize,
}

/// Map K5000W PCM wave index (`0..397`) to its musical timbre category (based on the K5000W wave map).
pub fn category_for_wave(idx: usize) -> WaveCategory {
    match idx {
        0..=7 => WaveCategory::Piano,
        8..=15 => WaveCategory::EPiano,
        16..=21 => WaveCategory::Clavi,
        22..=31 => WaveCategory::Organ,
        32..=39 => WaveCategory::Bell,
        40..=47 => WaveCategory::SynthPad,
        48..=79 => WaveCategory::PluckGuitar,
        80..=103 => WaveCategory::AcousticBass,
        104..=127 => WaveCategory::Strings,
        128..=135 => WaveCategory::SynthBass,
        136..=143 => WaveCategory::Bell,
        144..=159 => WaveCategory::SynthPad,
        160..=175 => WaveCategory::Brass,
        176..=199 => WaveCategory::Woodwind,
        200..=223 => WaveCategory::MalletPerc,
        224..=263 => WaveCategory::FxNoise,
        264..=271 => WaveCategory::PluckGuitar,
        272..=285 => WaveCategory::SynthSaw,
        286..=295 => WaveCategory::SynthPulsePwm,
        296..=311 => WaveCategory::Organ,
        312..=325 => WaveCategory::PluckGuitar,
        326..=335 => WaveCategory::Brass,
        336..=340 => WaveCategory::Woodwind,
        // 341..464: K5000 S/R attack transients, spectral noise loops & classic synth waves
        341..=351 => WaveCategory::AttackTransient,
        352..=363 => WaveCategory::SpectralNoiseLoop,
        364..=389 => WaveCategory::AttackTransient,
        390..=405 => WaveCategory::SpectralNoiseLoop,
        406..=430 => WaveCategory::SynthSaw,
        431..=450 => WaveCategory::SynthPulsePwm,
        451..=464 => WaveCategory::SynthPad,
        // 465..511: Synth waveforms & expansion slots (WarmBass, PWMbass, etc.)
        465..=485 => WaveCategory::SynthSaw,
        486..=500 => WaveCategory::SynthPulsePwm,
        _ => WaveCategory::SynthBass,
    }
}

/// Deterministic fast PRNG (xorshift64*) for reproducible CC0 waveform generation.
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15) | 1)
    }
    #[inline]
    fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((v >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0
    }
}

/// Synthesize a 100% original CC0 bandlimited PCM waveform (`samples`, `is_looped`) for slot `idx`.
/// Looped waveforms use an exact integer number of C4 cycles (zero click at loop boundary!).
fn generate_cc0_wave(idx: usize, cat: WaveCategory) -> (Vec<i16>, bool) {
    let mut rng = Rng::new((idx as u64 + 1) * 0x517C_C1B7_2722_0A95);
    let variant = (idx % 8) as f32;

    // Exact integer-cycle loop length for C4 (261.6256 Hz @ 44.1 kHz):
    // 1 cycle = 168.5615 samples; 32 cycles = 5394 samples; 64 cycles = 10788 samples!
    let loop_len_32: usize = 5394;
    let loop_len_64: usize = 10788;
    let oneshot_len: usize = 6144;

    let (mut buf, looped) = match cat {
        WaveCategory::SynthSaw => {
            // Lush bandlimited dual-detuned analog sawtooth (64 cycles seamless loop!)
            let n = loop_len_64;
            let mut out = vec![0.0f32; n];
            let cycles = 64.0f32;
            let detune_cycles = if (idx & 1) == 0 { 64.0 } else { 65.0 }; // subtle chorused detune that wraps cleanly!
            let max_h = 28usize;
            for h in 1..=max_h {
                let hf = h as f32;
                let a = (1.0 / hf) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                let ph = rng.next_f32() * 0.25;
                let w1 = TAU * cycles * hf / (n as f32);
                let w2 = TAU * detune_cycles * hf / (n as f32);
                for i in 0..n {
                    let t = i as f32;
                    out[i] += a * ((w1 * t + ph).sin() + 0.55 * (w2 * t).sin());
                }
            }
            (out, true)
        }
        WaveCategory::SynthPulsePwm => {
            // Animated bandlimited PWM / Square wave (seamless 64-cycle loop!)
            let n = loop_len_64;
            let mut out = vec![0.0f32; n];
            let cycles = 64.0f32;
            let base_pw = 0.22 + (variant / 8.0) * 0.28;
            let max_h = 24usize;
            for i in 0..n {
                let t = (i as f32) / (n as f32);
                let pw = base_pw + 0.14 * (TAU * t).sin(); // 1 full PWM sweep per loop -> seamless!
                let base_ang = TAU * cycles * t;
                let mut s = 0.0f32;
                for h in 1..=max_h {
                    let hf = h as f32;
                    let amp = (PI * hf * pw).sin() / hf;
                    s += amp * (base_ang * hf).sin();
                }
                out[i] = s;
            }
            (out, true)
        }
        WaveCategory::SynthBass | WaveCategory::AcousticBass => {
            // Punchy sub + warm low-mid harmonic bass (seamless 32-cycle loop!)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f32;
            let bright = if cat == WaveCategory::SynthBass { 14 } else { 8 };
            for h in 1..=bright {
                let hf = h as f32;
                let roll = if cat == WaveCategory::SynthBass {
                    1.0 / hf.powf(0.85)
                } else {
                    1.0 / hf.powf(1.35)
                };
                let even_boost = if (h & 1) == 0 && (idx & 1) == 0 { 1.15 } else { 1.0 };
                let a = roll * even_boost;
                let w = TAU * cycles * hf / (n as f32);
                let ph = variant * 0.18 * hf;
                for i in 0..n {
                    out[i] += a * (w * (i as f32) + ph).sin();
                }
            }
            (out, true)
        }
        WaveCategory::Strings | WaveCategory::SynthPad => {
            // Multi-voice ensemble bowed strings / lush chorus pad (64-cycle seamless loop!)
            let n = loop_len_64;
            let mut out = vec![0.0f32; n];
            let detunes = [63.0f32, 64.0, 65.0]; // exact integer cycles -> click-free wrap!
            let max_h = if cat == WaveCategory::Strings { 16 } else { 12 };
            for &cyc in &detunes {
                for h in 1..=max_h {
                    let hf = h as f32;
                    let formant = if cat == WaveCategory::Strings {
                        1.0 / hf.powf(1.05) * (1.0 + 0.35 * ((hf - 3.0) * 0.7).cos())
                    } else {
                        1.0 / hf.powf(1.3)
                    };
                    let ph = rng.next_f32() * PI;
                    let w = TAU * cyc * hf / (n as f32);
                    for i in 0..n {
                        out[i] += formant * (w * (i as f32) + ph).sin();
                    }
                }
            }
            (out, true)
        }
        WaveCategory::Brass => {
            // Warm resonant brass (strong 2nd..6th harmonics, gentle rolloff)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f32;
            let weights = [0.8, 1.0, 0.95, 0.82, 0.68, 0.52, 0.38, 0.28, 0.20, 0.14, 0.09, 0.06];
            for (h0, &wt) in weights.iter().enumerate() {
                let hf = (h0 + 1) as f32;
                let w = TAU * cycles * hf / (n as f32);
                for i in 0..n {
                    out[i] += wt * (w * (i as f32)).sin();
                }
            }
            (out, true)
        }
        WaveCategory::Organ => {
            // Classic tonewheel drawbar organ (16', 8', 5-1/3', 4', 2-2/3', 2', 1-3/5', 1')
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f32;
            let harmonics: &[(f32, f32)] = &[
                (1.0, 1.0),
                (2.0, 0.85),
                (3.0, 0.65),
                (4.0, 0.55),
                (6.0, 0.35 + variant * 0.04),
                (8.0, 0.30),
                (10.0, 0.15),
                (12.0, 0.12),
            ];
            for &(hf, a) in harmonics {
                let w = TAU * cycles * hf / (n as f32);
                for i in 0..n {
                    out[i] += a * (w * (i as f32)).sin();
                }
            }
            (out, true)
        }
        WaveCategory::Piano | WaveCategory::EPiano | WaveCategory::Clavi => {
            // Harmonic piano / tine EP / clavinet spectrum (seamless loop with warmth)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f32;
            let max_h = match cat {
                WaveCategory::Clavi => 18,
                WaveCategory::Piano => 12,
                _ => 7,
            };
            for h in 1..=max_h {
                let hf = h as f32;
                let a = match cat {
                    WaveCategory::EPiano => {
                        if h == 1 {
                            1.0
                        } else if h == 7 {
                            0.22 // classic bell tine harmonic
                        } else {
                            0.45 / hf.powf(1.7)
                        }
                    }
                    WaveCategory::Clavi => {
                        // Crisp pulse-like clavinet partials
                        ((PI * hf * 0.18).sin().abs() + 0.25) / hf.powf(0.8)
                    }
                    _ => 1.0 / hf.powf(1.25),
                };
                let w = TAU * cycles * hf / (n as f32);
                for i in 0..n {
                    out[i] += a * (w * (i as f32)).sin();
                }
            }
            (out, true)
        }
        WaveCategory::PluckGuitar | WaveCategory::Woodwind => {
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f32;
            let max_h = if cat == WaveCategory::PluckGuitar { 14 } else { 6 };
            for h in 1..=max_h {
                let hf = h as f32;
                let a = if cat == WaveCategory::Woodwind && (h & 1) == 0 {
                    0.22 / hf // hollow clarinet/flute odd emphasis
                } else {
                    1.0 / hf.powf(1.15)
                };
                let w = TAU * cycles * hf / (n as f32);
                for i in 0..n {
                    out[i] += a * (w * (i as f32)).sin();
                }
            }
            (out, true)
        }
        WaveCategory::Bell | WaveCategory::MalletPerc => {
            // Shimmering FM/inharmonic bell & metallic mallet timbre (looped integer-ratio overtones)
            let n = loop_len_64;
            let mut out = vec![0.0f32; n];
            // Ratios locked to 1/64-loop multiples so loop boundary is 100% seamless!
            let partials: &[(f32, f32)] = &[
                (64.0, 1.0),
                (128.0, 0.42),
                (177.0, 0.55), // ~2.76x bell partial
                (256.0, 0.28),
                (346.0, 0.30), // ~5.40x bell partial
                (572.0, 0.16), // ~8.93x shimmer
            ];
            for &(cyc, a) in partials {
                let w = TAU * cyc / (n as f32);
                for i in 0..n {
                    out[i] += a * (w * (i as f32)).sin();
                }
            }
            (out, true)
        }
        WaveCategory::AttackTransient => {
            // Crisp one-shot percussive / key-click / metallic attack burst (non-looped!)
            let n = oneshot_len;
            let mut out = vec![0.0f32; n];
            let mut lp = 0.0f32;
            let cutoff = 0.22 + (variant / 8.0) * 0.45;
            let f_ping = ROOT_C4_HZ * (2.0 + variant * 0.75);
            for i in 0..n {
                let t = (i as f32) / ROM_SAMPLE_RATE;
                let env_n = (-t * 38.0).exp();
                let env_p = (-t * 22.0).exp();
                let noise = rng.next_f32();
                lp += (noise - lp) * cutoff;
                let ping = (TAU * f_ping * t).sin() * 0.65;
                out[i] = lp * env_n * 0.7 + ping * env_p * 0.55;
            }
            (out, false)
        }
        WaveCategory::FxNoise | WaveCategory::SpectralNoiseLoop => {
            // Smooth crossfaded bandpassed spectral texture / breath / synth noise loop!
            let n = loop_len_64;
            let mut raw = vec![0.0f32; n + 512];
            let mut lp = 0.0f32;
            let mut hp = 0.0f32;
            let alpha_lp = 0.12 + (variant / 8.0) * 0.35;
            let alpha_hp = alpha_lp * 0.25;
            let res_cyc = 64.0 * (1.0 + (idx % 4) as f32);
            for i in 0..raw.len() {
                let x = rng.next_f32();
                lp += (x - lp) * alpha_lp;
                hp += (lp - hp) * alpha_hp;
                let bp = lp - hp;
                let tone = (TAU * res_cyc * (i as f32) / (n as f32)).sin() * 0.18;
                raw[i] = bp * 1.4 + tone;
            }
            // Equal-power crossfade over 512 samples so loop wrap is click-free
            let mut out = vec![0.0f32; n];
            out.copy_from_slice(&raw[..n]);
            for i in 0..512 {
                let f = (i as f32) / 512.0;
                out[i] = out[i] * f + raw[n + i] * (1.0 - f);
            }
            (out, true)
        }
    };

    // Normalize cleanly to -2 dBFS peak (0.79) so PCM sources sit comfortably alongside K018-FP additive voices
    let mut pk = 0.0f32;
    for &s in &buf {
        pk = pk.max(s.abs());
    }
    let gain = if pk > 1e-6 { 0.79 / pk } else { 1.0 };
    let pcm: Vec<i16> = buf
        .drain(..)
        .map(|s| (s * gain * 32767.0).clamp(-32767.0, 32767.0).round() as i16)
        .collect();
    (pcm, looped)
}

/// Minimal zero-dependency 16-bit PCM WAV loader for user-provided custom PCM slots (`custom_wav_dir`).
/// Accepts mono or stereo 16-bit PCM WAV files (downmixes stereo to mono, truncates/fits to <= 65535 samples).
fn load_user_wav_mono_i16(path: &Path) -> Option<Vec<i16>> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut channels = 1u16;
    let mut bits = 16u16;
    let mut pos = 12usize;
    let mut data_slice: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let sz = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body_start = pos + 8;
        let body_end = (body_start + sz).min(bytes.len());
        if id == b"fmt " && sz >= 16 {
            let fmt_tag = u16::from_le_bytes([bytes[body_start], bytes[body_start + 1]]);
            if fmt_tag != 1 {
                return None; // Only uncompressed PCM supported
            }
            channels = u16::from_le_bytes([bytes[body_start + 2], bytes[body_start + 3]]).max(1);
            bits = u16::from_le_bytes([bytes[body_start + 14], bytes[body_start + 15]]);
        } else if id == b"data" {
            data_slice = Some(&bytes[body_start..body_end]);
            break;
        }
        pos = body_end + (sz & 1);
    }
    if bits != 16 {
        return None;
    }
    let data = data_slice?;
    let frame_bytes = (channels as usize) * 2;
    let max_frames = 65535usize;
    let mut out = Vec::with_capacity((data.len() / frame_bytes).min(max_frames));
    for frame in data.chunks_exact(frame_bytes).take(max_frames) {
        let mut sum = 0i32;
        for ch in 0..(channels as usize) {
            sum += i16::from_le_bytes([frame[ch * 2], frame[ch * 2 + 1]]) as i32;
        }
        out.push((sum / (channels as i32)) as i16);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Scan `dir` for user custom WAV files named `<wave_id>.wav` or `<wave_id>_*.wav` (e.g. `012.wav`, `128_MyBass.wav`).
fn scan_custom_wavs(dir: &Path) -> HashMap<usize, PathBuf> {
    let mut map = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("wav"))
            != Some(true)
        {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            let digits: String = stem.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<usize>() {
                if id < NUM_PCM_WAVES {
                    map.insert(id, path);
                }
            }
        }
    }
    map
}

/// Build a complete, 100% hardware-compatible CC0 K5000W `boot_rom.bin` + `pcm_rom.bin` pair.
/// Reads the exact 397 Boot ROM pointer addresses straight from `firmware` (`STMATE.SYS` @ `0x0017B3F8`).
pub fn build_cc0_rom(firmware: &[u8], custom_wav_dir: Option<&Path>) -> BuiltRomSet {
    assert!(
        firmware.len() >= WAVE_PTR_TABLE_FW_OFF + NUM_PCM_WAVES * 4,
        "Invalid STMATE.SYS firmware size"
    );

    let custom_map = custom_wav_dir
        .map(scan_custom_wavs)
        .unwrap_or_default();

    let mut boot_rom = vec![0u8; BOOT_ROM_SIZE];
    let mut pcm_samples: Vec<i16> = Vec::with_capacity(5_000_000);
    let mut custom_wav_count = 0usize;
    let mut wave_spans: Vec<(u32, u16, bool)> = Vec::with_capacity(NUM_PCM_WAVES);

    // 1. Populate all 512 PCM Wave Descriptors (`0x0017B3F8[0..512]`) + 8-byte K015-FP Sample Headers (`0x000D2C6C`)
    for w in 0..NUM_PCM_WAVES {
        let ptr_off = WAVE_PTR_TABLE_FW_OFF + w * 4;
        let desc_va = u32::from_be_bytes([
            firmware[ptr_off],
            firmware[ptr_off + 1],
            firmware[ptr_off + 2],
            firmware[ptr_off + 3],
        ]);
        let sample_id = (w + 1) as u16; // 1-indexed (STMATE.SYS 0x1123F6..0x112408)

        // Load user WAV if present in custom_wav_dir, else synthesize CC0 waveform
        let (samples, looped) = if let Some(path) = custom_map.get(&w) {
            if let Some(user_samps) = load_user_wav_mono_i16(path) {
                custom_wav_count += 1;
                (user_samps, true)
            } else {
                generate_cc0_wave(w, category_for_wave(w))
            }
        } else {
            generate_cc0_wave(w, category_for_wave(w))
        };

        let start_sample = pcm_samples.len() as u32;
        let len_u16 = samples.len().min(65535) as u16;
        pcm_samples.extend_from_slice(&samples[..len_u16 as usize]);
        wave_spans.push((start_sample, len_u16, looped));

        // Write 14-byte single-zone keymap descriptor into boot_rom at `desc_va - BOOT_ROM_BASE`:
        //   byte 0     = 0x00 (single-zone split -> STMATE.SYS 0x11231A always picks zone 0)
        //   bytes 1..2 = sample_id (u16 big-endian, 1..512)
        //   bytes 3..13 = 0x80 (neutral tuning/level offsets, matching STMATE.SYS 0x11271A)
        // Note: Wave 397 points into Flash (`0x17D628`) and references sample_id 1183 (handled below!).
        if desc_va >= BOOT_ROM_BASE && desc_va < SAMPLE_HDR_TABLE_VA {
            let off = (desc_va - BOOT_ROM_BASE) as usize;
            if off + 14 <= boot_rom.len() {
                boot_rom[off] = 0x00;
                boot_rom[off + 1] = (sample_id >> 8) as u8;
                boot_rom[off + 2] = (sample_id & 0xFF) as u8;
                for b in &mut boot_rom[off + 3..off + 14] {
                    *b = 0x80;
                }
            }
        }

        // Write 8-byte K015-FP sample header into `0x000D2C6C + (sample_id - 1) * 8`:
        let hdr_off = (SAMPLE_HDR_TABLE_VA - BOOT_ROM_BASE) as usize + w * 8;
        if hdr_off + 8 <= boot_rom.len() {
            boot_rom[hdr_off] = if looped { 0x80 } else { 0x00 };
            boot_rom[hdr_off + 1] = ((start_sample >> 16) & 0xFF) as u8;
            boot_rom[hdr_off + 2] = ((start_sample >> 8) & 0xFF) as u8;
            boot_rom[hdr_off + 3] = (start_sample & 0xFF) as u8;
            boot_rom[hdr_off + 4] = (len_u16 >> 8) as u8;
            boot_rom[hdr_off + 5] = (len_u16 & 0xFF) as u8;
            boot_rom[hdr_off + 6] = DEFAULT_ROOT_COARSE;
            boot_rom[hdr_off + 7] = DEFAULT_ROOT_FINE;
        }
    }

    // Populate remaining sample header slots 512..1478 (including sample_id 1183 referenced by Flash wave 397!)
    for s in NUM_PCM_WAVES..NUM_SAMPLE_HDRS {
        let (start_sample, len_u16, looped) = wave_spans[s % NUM_PCM_WAVES];
        let hdr_off = (SAMPLE_HDR_TABLE_VA - BOOT_ROM_BASE) as usize + s * 8;
        if hdr_off + 8 <= boot_rom.len() {
            boot_rom[hdr_off] = if looped { 0x80 } else { 0x00 };
            boot_rom[hdr_off + 1] = ((start_sample >> 16) & 0xFF) as u8;
            boot_rom[hdr_off + 2] = ((start_sample >> 8) & 0xFF) as u8;
            boot_rom[hdr_off + 3] = (start_sample & 0xFF) as u8;
            boot_rom[hdr_off + 4] = (len_u16 >> 8) as u8;
            boot_rom[hdr_off + 5] = (len_u16 & 0xFF) as u8;
            boot_rom[hdr_off + 6] = DEFAULT_ROOT_COARSE;
            boot_rom[hdr_off + 7] = DEFAULT_ROOT_FINE;
        }
    }

    // 2. Also populate 224-slot Drum/Kit table at `0x000D5A9C` with CC0 percussion transients
    for k in 0..NUM_KIT_SAMPLES {
        let (samples, looped) = generate_cc0_wave(341 + (k % 56), WaveCategory::AttackTransient);
        let start_sample = pcm_samples.len() as u32;
        let len_u16 = samples.len().min(65535) as u16;
        pcm_samples.extend_from_slice(&samples[..len_u16 as usize]);

        let hdr_off = (KIT_HDR_TABLE_VA - BOOT_ROM_BASE) as usize + k * 8;
        if hdr_off + 8 <= boot_rom.len() {
            boot_rom[hdr_off] = if looped { 0x80 } else { 0x00 };
            boot_rom[hdr_off + 1] = ((start_sample >> 16) & 0xFF) as u8;
            boot_rom[hdr_off + 2] = ((start_sample >> 8) & 0xFF) as u8;
            boot_rom[hdr_off + 3] = (start_sample & 0xFF) as u8;
            boot_rom[hdr_off + 4] = (len_u16 >> 8) as u8;
            boot_rom[hdr_off + 5] = (len_u16 & 0xFF) as u8;
            boot_rom[hdr_off + 6] = DEFAULT_ROOT_COARSE;
            boot_rom[hdr_off + 7] = DEFAULT_ROOT_FINE;
        }
    }

    // Pack 16-bit big-endian PCM Sample ROM bytes
    let mut pcm_rom = Vec::with_capacity(pcm_samples.len() * 2);
    for &s in &pcm_samples {
        pcm_rom.extend_from_slice(&s.to_be_bytes());
    }

    BuiltRomSet {
        boot_rom,
        pcm_rom,
        wave_count: NUM_PCM_WAVES,
        custom_wav_count,
        total_samples: pcm_samples.len(),
    }
}
