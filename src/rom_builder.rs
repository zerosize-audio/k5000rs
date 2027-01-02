//! CC0 Open-License Kawai K5000W Hardware-Format PCM ROM Builder (`boot_rom.bin` + `pcm_rom.bin`).
//!
//! Generates 100% original, CC0 public-domain PCM waveforms (or compiles user-supplied `.wav`
//! files) into authentic Kawai K5000W hardware binary format, binary-verified against `STMATE.SYS`:
//! - `boot_rom.bin` (256 KiB, mapped at `0x000C0000..0x000FFFFF`):
//!   - 464 PCM wave keymap descriptors (`0x0017B3F8[0..464]`, matching Kawai waves `1..464`:
//!     `0..340` GM Bank B waves + `341..463` K5000 S/R/W Additive-Bank PCM waves), using real
//!     hardware `split_mode = 0x01` (7-zone octave bandlimited mip-maps, 92 bytes) whenever the
//!     firmware's Boot ROM slot has `>= 92` bytes, and `split_mode = 0x00` (14 bytes) otherwise.
//!   - 254 drum/kit expansion descriptors (`0x0017B3F8[464..718]`).
//!   - 1,478-slot × 8-byte K015-FP Sample Header table at `0x000D2C6C` (including explicit wiring
//!     for Flash-patched `wave[397]` = `398 MMBass Loop` at `0x0017D628`, `sample_id 1183/1184`).
//!   - 224-slot × 8-byte K015-FP Kit/Percussion Sample Header table at `0x000D5A9C`.
//! - `pcm_rom.bin` (16-bit signed big-endian PCM Sample ROM wired to K015-FP).
//!
//! Designed as a reusable library module so future `nih-plug` plugin builds can let users
//! compile their own custom WAV sample sets directly into K5000W ROM images.
//!
//! License of generated waveforms: **CC0 1.0 Universal (Public Domain)** — built from scratch
//! with zero copyrighted Kawai sample data.

use crate::cc0_loops::{measured_loop, root_above_c4, MEASURED_LOOPS, TAMBOURINE};
use crate::cc0_spectra::{
    COLOUR_BANDS, ENHANCER_NOISE_BANDS, FITTED_HARMONICS, FITTED_SPECTRA, WAVE_COLOUR,
};
use std::collections::{BTreeMap, HashMap};
use std::f32::consts::{PI, TAU};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

pub const BOOT_ROM_BASE: u32 = 0x000C_0000;
pub const BOOT_ROM_SIZE: usize = 0x04_0000; // 256 KiB
pub const SAMPLE_HDR_TABLE_VA: u32 = 0x000D_2C6C;
pub const KIT_HDR_TABLE_VA: u32 = 0x000D_5A9C;
pub const WAVE_PTR_TABLE_FW_OFF: usize = 0x0007_B3F8; // 0x0017B3F8 - 0x00100000
pub const NUM_PCM_WAVES: usize = 464; // Exact 464 K5000W PCM waves (0..340 GM + 341..463 S/R/W)
pub const NUM_TOTAL_PTRS: usize = 718; // 0..463 PCM waves + 464..717 drum/kit descriptors
pub const NUM_SAMPLE_HDRS: usize = 1478; // (0x0D5A9C - 0x0D2C6C) / 8 = 1,478 sample headers
pub const NUM_KIT_SAMPLES: usize = 224;
/// Flash-patched `wave[397]` (`398 MMBass Loop`) @ `0x0017D628` references 1-indexed sample IDs 1183 & 1184.
pub const FLASH_W397_SAMPLE_LO: usize = 1183;
pub const FLASH_W397_SAMPLE_HI: usize = 1184;

/// The K5000S/R counts the length of a sample in pages of this many samples.
pub(crate) const SAMPLE_PAGE: usize = 512;
/// Lengths up to this in a sample header count pages, longer ones count samples.
const MAX_PAGES: u16 = 256;

/// Length of a sample in samples from the length word of its header.
pub fn sample_len(word: u16) -> usize {
    if word <= MAX_PAGES {
        usize::from(word) * SAMPLE_PAGE
    } else {
        usize::from(word)
    }
}

/// Length word for a sample of `len` samples. Above 65,535 samples it covers whole pages only.
fn length_word(len: usize) -> u16 {
    u16::try_from(len).unwrap_or_else(|_| {
        let pages = (len / SAMPLE_PAGE) as u16;
        if pages <= MAX_PAGES && len.is_multiple_of(SAMPLE_PAGE) {
            pages
        } else {
            u16::MAX
        }
    })
}

/// A sample so short that its length would read as a number of pages: a loop is repeated, a one-shot
/// gets silence after it.
fn lengthen_tiny_sample(samples: &mut Vec<i16>, looped: bool) {
    let min = usize::from(MAX_PAGES) + 1;
    if samples.is_empty() || samples.len() >= min {
        return;
    }
    if looped {
        *samples = samples.repeat(min.div_ceil(samples.len()));
    } else {
        samples.resize(min, 0);
    }
}

pub const ROM_SAMPLE_RATE: f32 = 44100.0;
/// Pitch at which every built-in sample is rendered.
const C4_HZ: f32 = 261.6256;
/// Q of a colour filter whose bandwidth is the half-octave band spacing
const COLOUR_Q: f32 = 2.87;
pub const ROOT_C4_HZ: f32 = 261.62558;
/// Root pitch encoded in 8-byte K015-FP sample header (`hdr[6..8]`):
/// Calibrated to 0.00 cents against STMATE.SYS `0x1183EE..0x118414` + K018-FP additive voices:
/// PowerK5K PCM locks to exact unison with Additive voices.
pub const DEFAULT_ROOT_COARSE: u8 = 0x28;
pub const DEFAULT_ROOT_FINE: u8 = 0xC3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveCategory {
    Piano,
    EPiano,
    SoftEP,
    DigiEP,
    Clavi,
    Harpsichord,
    Organ,
    CheesyOrgan,
    Bandoneon,
    Bell,
    Crystal,
    PluckGuitar,
    AcousticBass,
    Strings,
    TextureStrings,
    SynthBass,
    BeefLoop,
    MmBass,
    BottomBass,
    SynthSaw,
    SynthSquare,
    SynthPulse,
    SynthPwm,
    MiniMax,
    NastySynth,
    RavoidSynth,
    HyperSynth,
    HighHarmonicShimmer,
    SynthPad,
    VocalPad,
    Brass,
    Woodwind,
    Oboe,
    MalletPerc,
    /// Tuned modal/spectral transient loop (e.g. Tabla Spectrum, Enhancer, Cave) — clean musical shimmer, NOT roaring static!
    SpectralModalLoop,
    /// Soft airy breath/chiff layered over warm tone (Organ Noise, Sax Breath, Violin/Pipe/Panflute Breath)
    BreathAirLoop,
    /// Dedicated white/filtered FX noise loop (White Noise Loop, Burner, Jet Engine)
    FxNoiseLoop,
    /// One-shot tonal/percussive attack transient (Inst Attacks, Techno Hit, Mallet/Pluck attacks)
    TonalAttack,
    /// One-shot crisp drum/percussion/noise attack (BD, SD, HH, Noise Attack, Pop Attack)
    PercAttack,
    /// Evolving rhythmic/metallic tonal synth loop (Omnibus Loops 1..8)
    OmnibusLoop,
}

impl WaveCategory {
    /// Whether this category benefits from multi-octave bandlimited mip-map zones (`split_mode = 1`).
    fn supports_mipmaps(self) -> bool {
        !matches!(
            self,
            WaveCategory::TonalAttack
                | WaveCategory::PercAttack
                | WaveCategory::FxNoiseLoop
                | WaveCategory::SpectralModalLoop
                | WaveCategory::BreathAirLoop
        )
    }

    /// Whether this category naturally loops (sustain/cyclic) vs plays once (one-shot attack/drum).
    pub fn default_looped(self) -> bool {
        !matches!(self, WaveCategory::TonalAttack | WaveCategory::PercAttack)
    }

    /// Target peak level in `pcm_rom`. 1.0 is one voice at digital full scale, the level at which
    /// the K018 saturates an additive voice.
    fn target_peak(self) -> f32 {
        match self {
            WaveCategory::SpectralModalLoop => 0.61,
            WaveCategory::BreathAirLoop => 0.64,
            WaveCategory::FxNoiseLoop => 0.62,
            WaveCategory::VocalPad => 0.86,
            WaveCategory::PercAttack => 0.89,
            WaveCategory::TonalAttack => 0.96,
            WaveCategory::TextureStrings | WaveCategory::BeefLoop => 0.93,
            _ => 1.0,
        }
    }
}

/// Whether Kawai K5000W wave slot `wave_id` (`0..463`) naturally loops (`true`) or is a one-shot (`false`).
pub fn default_wave_looped(wave_id: usize) -> bool {
    category_for_wave(wave_id).default_looped()
}

#[derive(Debug, Clone)]
pub struct BuiltRomSet {
    pub boot_rom: Vec<u8>,
    pub pcm_rom: Vec<u8>,
    pub wave_count: usize,
    pub custom_wav_count: usize,
    pub total_samples: usize,
    pub warnings: Vec<String>,
}

/// Exact 1-to-1 K5000W PCM wave map (`raw_w = 0..463` == Kawai 1-based waves `1..464`),
/// verified against `STMATE.SYS` @ `0x0017B3F8` descriptor sizes and the K5000W wave catalog.
pub fn category_for_wave(idx: usize) -> WaveCategory {
    match idx {
        // === Bank B GM / Workstation PCM Waves (`0..340` == Kawai #1..#341) ===
        0..=9 => WaveCategory::Piano,             // OldUprit1..E.Grand3
        10..=15 => WaveCategory::EPiano,          // Metallic1, E.Piano1..4
        16 => WaveCategory::Clavi,                // Clavi1
        17..=24 => WaveCategory::Organ,           // Drawbar1..ChrcOrg2
        25..=27 | 29 | 32 => WaveCategory::Bell,  // Celesta1, Vibe, Glocken1..2, TubulBel
        28 | 31 | 33 => WaveCategory::MalletPerc, // Marimba, Xylophon, Stl Drum
        30 => WaveCategory::SynthPad,             // NewAge1
        34..=35 => WaveCategory::PercAttack,      // Timpani1, CncertBD1
        36..=39 | 41 | 43..=52 | 54..=66 | 68..=78 => WaveCategory::PluckGuitar, // Guitars/Banjo/Sitar/Harp
        40 | 42 => WaveCategory::SynthPad, // Atmosphr1, Sci-Fi1
        53 => WaveCategory::SynthBass,     // TubeBass1
        67 => WaveCategory::Organ,         // RockOrgn1
        79..=86 | 88 | 90..=91 | 94..=96 => WaveCategory::AcousticBass, // Ac.Bass1..4, FngBass, PickBass, Fretless, SlapBas
        87 | 89 | 92..=93 => WaveCategory::PluckGuitar,                 // MutePlck1..2, FunkGtr1..2
        97..=103 => WaveCategory::SynthBass, // SynBass1..5, HouseBass1..2
        104..=116 | 119..=121 | 123 => WaveCategory::Strings, // Violin..Strings4, Pizzicto, SynStrg1..2
        117..=118 | 124 | 126..=127 => WaveCategory::SynthPad, // Atmosphr2, Sweep1, Poly Syn1, Soundtrk1..2
        122 => WaveCategory::Brass,                            // SynBras1
        125 => WaveCategory::Crystal,                          // Rain1
        128 => WaveCategory::SynthBass,                        // SynBass5
        129..=130 => WaveCategory::Strings,                    // SynStrg3..4
        131..=132 => WaveCategory::Brass,                      // SynBras2..3
        133..=137 | 140..=141 | 144 | 147..=149 | 152 | 154 => WaveCategory::SynthPad, // Chiff/Fifth/Sci-Fi2/Halo/Sweep2/NewAge2
        138..=139 | 142..=143 | 146 | 150..=151 | 153 | 155 => WaveCategory::VocalPad, // ChorAah/Voice1/Choir/Voi Ooh/SynVoice
        145 => WaveCategory::Organ,                                                    // RockOrgn2
        156 => WaveCategory::Strings,                                                  // Orchstra2
        157..=172 | 179 => WaveCategory::Brass, // Oct.Bras, BrasSect, Brass, Orch hit, Trumpet, Tuba, TromBone, FrenchHr1..2
        173..=178 | 180..=182 => WaveCategory::Woodwind, // Saxes, Bassoon, EnglHorn
        183 => WaveCategory::Oboe,              // Oboe
        184..=197 | 199 => WaveCategory::Woodwind, // Winds, Shanai, BagPipe, Clarinet, Flute, Piccolo, PanFlute, Calliope, Shakhach
        198 => WaveCategory::VocalPad,             // Voice2
        200 => WaveCategory::MalletPerc,           // Kalimba1
        201..=210 => WaveCategory::PercAttack, // Agogo, WoodBlok, Toms, Syn.Drum, E.Percus, Scratch, Castanet, TaikoDrm
        211 => WaveCategory::FxNoiseLoop,      // RevCymb1
        212 => WaveCategory::Crystal,          // WndChime
        213 => WaveCategory::BreathAirLoop,    // BrthNoiz
        214..=218 | 220..=222 => WaveCategory::Woodwind, // Flute3..4, Recorder1, PanFlute2, Ocarina1, Piccolo2, TenorSax2
        219 => WaveCategory::Organ,                      // DrawBar4
        223..=263 => WaveCategory::FxNoiseLoop, // SeaShore, Wind, FretNoiz, SFX, Omni1..2, Rain3
        264 | 270 => WaveCategory::PluckGuitar, // MuteGtr2, FeedbkGt2
        265 => WaveCategory::Bell,              // MusicBox1
        266 => WaveCategory::BottomBass,        // Sine (pure fundamental)
        267 => WaveCategory::Strings,           // Bowed1
        268 | 271 => WaveCategory::PercAttack,  // ConcrtBD2, Timpani2
        269 => WaveCategory::AcousticBass,      // FngBass3
        272..=283 => WaveCategory::SynthSaw, // SawLead / Dr.Solo / DistClav / Bass&Ld / Poly Syn2
        284..=289 => WaveCategory::SynthSquare, // SquarLd1..4, Dist.Sqr1..2
        290..=292 => WaveCategory::EPiano,   // E.Piano5..7
        293 => WaveCategory::Clavi,          // Clavi2
        294..=295 => WaveCategory::Harpsichord, // Hrpschrd1..2
        296..=300 | 302..=305 => WaveCategory::Organ, // PercOrg3..4, DrawBar5, DetunOr2..3, 60's Org, ChrcOrg3, ReedOrgn1..2
        301 => WaveCategory::CheesyOrgan,             // CheseOrg
        306..=312 => WaveCategory::Bandoneon,         // Accord.1..4, TangoAcd1..2, Harmnica
        313..=314 | 318..=319 => WaveCategory::Bell,  // Celesta2, MusicBox2, TnklBell1..2
        315..=316 => WaveCategory::Crystal,           // Crystal1..2
        317 => WaveCategory::MalletPerc,              // Kalimba2
        320..=323 => WaveCategory::PluckGuitar,       // JazzGtr2, MelowGt1..2, Hawaiian
        324..=326 => WaveCategory::SynthBass,         // SynBass6..8
        327..=328 => WaveCategory::Brass,             // SynBras4..5
        329..=330 | 332..=334 => WaveCategory::SynthPad, // Warm1..2, Sweep3..4, Goblns2
        331 => WaveCategory::Strings,                 // Bowed2
        335..=340 => WaveCategory::Woodwind, // Whistle1..2, Ocarina2, Recorder2, BagPipe2, Shanai2

        // === K5000 S/R/W Additive-Bank PCM Waves (`341..463` == Kawai #342..#464) ===
        // 341..348: #342 Piano Noise Attack .. #349 Zipper Noise Attack (8 one-shot noise/inst attacks)
        341..=348 => WaveCategory::TonalAttack,
        // 349..356: #350 Organ Noise Loop .. #357 Gorgo Noise Loop (airy tonal breath/chiff loops)
        349..=356 => WaveCategory::BreathAirLoop,
        // 357..359: #358 Enhancer Noise Loop, #359 Tabla Spect. Noise Loop (PowerK5K!), #360 Cave Spect. Noise Loop
        357..=359 => WaveCategory::SpectralModalLoop,
        // 360: #361 White Noise Loop
        360 => WaveCategory::FxNoiseLoop,
        // 361..390: #362 Clavi Attack .. #391 X-Piano Attack (instrument & synth attacks)
        361..=390 => WaveCategory::TonalAttack,
        // 391..392: #392 Noisy Voice Loop, #393 Noisy Human Loop
        391..=392 => WaveCategory::VocalPad,
        // 393: #394 Ravoid Loop
        393 => WaveCategory::RavoidSynth,
        // 394: #395 Hyper Loop
        394 => WaveCategory::HyperSynth,
        // 395: #396 Beef Loop (warm detuned analog poly-pad/string synth loop!)
        395 => WaveCategory::BeefLoop,
        // 396: #397 Texture Loop (PowerK5K, AttakStr, PowrGate, Wien, CalZone!)
        396 => WaveCategory::TextureStrings,
        // 397: #398 MMBass Loop (Flash 0x17D628, PWMbass, EvhaWatr, PBendMin, Fifth, Trolddom!)
        397 => WaveCategory::MmBass,
        // 398: #399 Syn PWM Cyc
        398 => WaveCategory::SynthPwm,
        // 399: #400 Harpsichord Cyc
        399 => WaveCategory::Harpsichord,
        // 400: #401 Digi EP Cyc
        400 => WaveCategory::DigiEP,
        // 401: #402 Soft EP Cyc
        401 => WaveCategory::SoftEP,
        // 402: #403 EP Bell Cyc
        402 => WaveCategory::Bell,
        // 403: #404 Bandoneon Cyc
        403 => WaveCategory::Bandoneon,
        // 404: #405 Cheesy Organ Cyc
        404 => WaveCategory::CheesyOrgan,
        // 405: #406 Organ Cyc
        405 => WaveCategory::Organ,
        // 406: #407 Oboe Cyc
        406 => WaveCategory::Oboe,
        // 407: #408 Crystal Cyc
        407 => WaveCategory::Crystal,
        // 408..409: #409 Syn Bass1 Cyc, #410 Syn Bass2 Cyc
        408..=409 => WaveCategory::SynthBass,
        // 410..412: #411 Syn Saw1 Cyc, #412 Syn Saw2 Cyc, #413 Syn Saw3 Cyc
        410..=412 => WaveCategory::SynthSaw,
        // 413..414: #414 Syn Square1 Cyc, #415 Syn Square2 Cyc
        413..=414 => WaveCategory::SynthSquare,
        // 415..418: #416 Syn Pulse1 Cyc, #417 Syn Pulse2 Cyc, #418 Pulse20 Cyc, #419 Pulse40 Cyc
        415..=418 => WaveCategory::SynthPulse,
        // 419: #420 Nasty Cyc
        419 => WaveCategory::NastySynth,
        // 420: #421 Mini Max Cyc
        420 => WaveCategory::MiniMax,
        // 421: #422 Bottom Cyc
        421 => WaveCategory::BottomBass,
        // 422..423: #423..#424 > 64th Harmonics Cyc
        422..=423 => WaveCategory::HighHarmonicShimmer,
        // 424..452: #425 BD Attack .. #453 Pop Attack (drums, bells, glass, metal, noise attacks)
        424..=452 => WaveCategory::PercAttack,
        // 453..455: #454 Crash Loop, #455 Burner Loop, #456 Jet Engine Loop
        453..=455 => WaveCategory::FxNoiseLoop,
        // 456..463: #457..#464 Omnibus Loop 1..8
        456..=463 => WaveCategory::OmnibusLoop,
        // 464+: Drum/Kit expansion
        _ => WaveCategory::PercAttack,
    }
}

/// Deterministic fast PRNG (xorshift64*) for reproducible CC0 waveform generation.
pub(crate) struct Rng(u64);
impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15) | 1)
    }
    #[inline]
    pub(crate) fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((v >> 40) as f32) * (2.0 / 16_777_216.0) - 1.0
    }
}

/// Fast zero-drift double-precision trig-recurrence sine adder (`out[i] += amp * sin(omega * i + phase)`).
/// ~15x faster than per-sample `f32::sin()` so long 256-cycle chorused loops build in milliseconds.
#[inline]
pub(crate) fn add_sine(out: &mut [f32], amp: f32, omega: f64, phase: f64) {
    let a = amp as f64;
    let dc = omega.cos();
    let ds = omega.sin();
    let mut s = phase.sin();
    let mut c = phase.cos();
    for x in out.iter_mut() {
        *x += (a * s) as f32;
        let ns = s * dc + c * ds;
        c = c * dc - s * ds;
        s = ns;
    }
}

/// Loops noise with the given power (-dB) in each band of `width` Hz: random partials, all of which
/// fit the loop a whole number of times.
fn add_shaped_noise(out: &mut [f32], bands: &[u8], width: f64, rng: &mut Rng) {
    const PARTIALS: usize = 30;
    let line = f64::from(ROM_SAMPLE_RATE) / out.len() as f64;
    for (band, &level) in bands.iter().enumerate() {
        let amp = 10f32.powf(-f32::from(level) / 20.0);
        for i in 0..PARTIALS {
            let place = (i as f64 + 0.5 + 0.5 * f64::from(rng.next_f32())) / PARTIALS as f64;
            let cycles = ((band as f64 + place) * width / line).round().max(1.0);
            let phase = std::f64::consts::PI * f64::from(rng.next_f32());
            let omega = std::f64::consts::TAU * cycles / out.len() as f64;
            add_sine(out, amp, omega, phase);
        }
    }
}

/// Mip-map tiers. Every CC0 sample is rendered at C4 pitch (168.56 samples/cycle @ 44.1 kHz) and
/// the K015-FP resamples it, so each zone gets as many harmonics as its highest note allows below
/// ~20 kHz. Hardware K5000 PCM samples are full-bandwidth recordings: the previous single
/// 28-harmonic base shared by every zone up to B4 left bass notes with nothing above ~1.8 kHz.
const TIER_BASE: u8 = 0; // zone 3 (C4..B4): <= 40 harmonics
const TIER_C5: u8 = 1; // zone 4 (C5..B5): <= 20
const TIER_C6: u8 = 2; // zone 5 (C6..B6): <= 10
const TIER_C7: u8 = 3; // zone 6 (C7+):    <= 5
const TIER_LOW: u8 = 4; // zones 0..2 (..B3): <= 80
const TIER_SINGLE: u8 = 5; // single-zone (non mip-mapped) waves: legacy 28-harmonic compromise
/// Low sample of #398 MMBass, which serves every key up to the OS's own zone split.
const TIER_MMBASS: u8 = 6;
/// F#3..B3 of a wave whose sound changes there, in a descriptor with 14 zones: <= 80 harmonics
const TIER_F3: u8 = 7;
/// Harmonics of the played key in that sample, which holds every half of them too. An isolated Taurus
/// C2 of a K5000W has them up to the 75th, level with the 41st, and nothing beyond but the
/// interpolation images of a C4 root sampled at 44.1 kHz.
const MMBASS_HARMONICS: usize = 75;

/// Whether `mip_tier` is one of the full-bandwidth low tiers (gets one-off layers such as breath air).
#[inline]
fn is_low_tier(mip_tier: u8) -> bool {
    matches!(
        mip_tier,
        TIER_BASE | TIER_LOW | TIER_F3 | TIER_SINGLE | TIER_MMBASS
    )
}

/// Harmonic count for a tier. `desired` is the brightness each generator was voiced with at the
/// legacy 28-harmonic base; it scales with the tier's bandwidth so the spectral shape (`1/h^tilt`
/// with a gentle top roll-off) extends up to the tier's alias-free limit instead of stopping early.
#[inline]
fn cap_harmonics(desired: usize, mip_tier: u8) -> usize {
    let limit = match mip_tier {
        TIER_BASE => 40,
        TIER_C5 => 20,
        TIER_C6 => 10,
        TIER_C7 => 5,
        TIER_LOW | TIER_F3 => 80,
        TIER_MMBASS => MMBASS_HARMONICS,
        _ => 28,
    };
    let scaled = if mip_tier == TIER_SINGLE {
        desired
    } else {
        (desired * limit).div_ceil(28)
    };
    scaled.min(limit).max(1)
}

/// Half-octave equaliser made of minimum-phase peaking filters, so attacks keep their onset.
fn colour_wave(buf: &mut [f32], gains_db: &[i8; COLOUR_BANDS.len()], looped: bool) {
    for (&freq, &db) in COLOUR_BANDS.iter().zip(gains_db) {
        if db == 0 {
            continue;
        }
        let a = 10f32.powf(f32::from(db) / 40.0);
        let w = std::f32::consts::TAU * freq / ROM_SAMPLE_RATE;
        let alpha = w.sin() / (2.0 * COLOUR_Q);
        let (a0, a1, a2) = (1.0 + alpha / a, -2.0 * w.cos(), 1.0 - alpha / a);
        let (b0, b2) = (1.0 + alpha * a, 1.0 - alpha * a);
        let (mut z1, mut z2) = (0.0f32, 0.0f32);
        // A loop is filtered twice so that its start continues from its end.
        for pass in 0..=u8::from(looped) {
            for s in buf.iter_mut() {
                let x = *s;
                let y = (b0 * x + z1) / a0;
                z1 = a1 * (x - y) + z2;
                z2 = b2 * x - a2 * y;
                if pass == u8::from(looped) {
                    *s = y;
                }
            }
        }
    }
}

/// Whether `idx` is a single-zone General MIDI wave with a fitted spectrum.
fn is_fitted_gm_wave(idx: usize) -> bool {
    idx < 341
        && FITTED_SPECTRA
            .binary_search_by_key(&idx, |&(wave, _)| wave)
            .is_ok()
}

/// Harmonics a fitted wave keeps in a tier (single-zone waves cover the whole keyboard).
fn fitted_harmonic_limit(mip_tier: u8) -> usize {
    cap_harmonics(FITTED_HARMONICS, mip_tier).min(if mip_tier == TIER_SINGLE {
        28
    } else {
        FITTED_HARMONICS
    })
}

/// Levels (-dB) of harmonics 65 to 84 of the > 64th Harmonics waves.
const HIGH_HARMONICS: [u8; 20] = [
    30, 33, 33, 34, 33, 35, 34, 35, 35, 34, 39, 36, 40, 36, 35, 39, 38, 38, 41, 42,
];

/// #423/#424 > 64th Harmonics Cyc: harmonic 65 and up, as far as the loop has room for them. In a
/// recording a held G#2 has none of the harmonics below 65. From C4 up they are at the edge of
/// hearing or above it, so those zones are silent.
fn generate_high_harmonics(idx: usize, mip_tier: u8) -> Vec<i16> {
    let mut rng = Rng::new((idx as u64 + 1).wrapping_mul(0x517C_C1B7_2722_0A95));
    let mut out = vec![0.0f32; 5_394];
    if mip_tier == TIER_LOW {
        let cycle = std::f64::consts::TAU * 32.0 / out.len() as f64;
        for (h, &level) in (65u32..).zip(&HIGH_HARMONICS) {
            let phase = std::f64::consts::PI * f64::from(rng.next_f32());
            let amp = 10f32.powf(-f32::from(level) / 20.0);
            add_sine(&mut out, amp, cycle * f64::from(h), phase);
        }
    }
    out.iter()
        .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
        .collect()
}

/// Common phase of all the harmonics of a synth cycle, in degrees, where recordings show one: they
/// line up into the sharp pulse per cycle of a real saw, square or organ wave. Read from the phases
/// of each harmonic in factory recordings that play the waves alone, and confirmed by the shape of
/// the recorded waveform over all eight multiples of 45 degrees. The saw and pulse waves without a
/// recording (#409 to #412, #415, #418, #419) follow the rest. Bandoneon (#404) and Nasty (#421)
/// have uneven phases, as do the other acoustic cycles; those keep arbitrary ones.
fn cycle_phase(idx: usize) -> Option<f64> {
    let degrees = match idx {
        398 => -45.0,
        412 => 180.0,
        421 => 45.0,
        401 | 404 | 405 | 408..=411 | 413 | 414 | 416..=418 => 0.0,
        _ => return None,
    };
    Some(f64::to_radians(degrees))
}

/// The one pad loop without detuned layers.
const BEEF_LOOP: usize = 395;

/// Synthesise a looped wave from its fitted harmonic levels. Every tier shares one gain, so a
/// harmonic keeps its level across the keyboard zones. The pad loops (#392..#398) are layered
/// recordings on the hardware: seven voices, each one loop cycle apart, and a little noise. Beef
/// Loop (#396) is one voice: its partials stay close to the note in a CREATURZ recording.
/// #393 lies about 20 cents sharp from C5 up, as single notes of two K5000S recordings show; the
/// other pad loop in recordings with visible keys, #392, is centred on the note.
fn generate_fitted_wave(
    idx: usize,
    levels: &[u8; FITTED_HARMONICS],
    colour: &[i8; COLOUR_BANDS.len()],
    target_peak: f32,
    mip_tier: u8,
) -> Vec<i16> {
    let texture = idx.checked_sub(391).and_then(|i| LOOP_NOISE.get(i));
    let (len, voices): (usize, Vec<(f64, f32)>) = if idx == MMBASS_LOOP {
        (MMBASS_LEN, MMBASS_VOICES.map(|v| (v.0, 1.0)).to_vec())
    } else if texture.is_some() {
        // One cycle more or less in the loop is 6.8 cents.
        let cycles = match (idx, mip_tier) {
            (BEEF_LOOP, _) => 256..=256,
            (BREATHY_LOOP, TIER_C5 | TIER_C6 | TIER_C7) => 256..=262,
            _ => 253..=259,
        };
        let gain = (1.605f32 / cycles.clone().count() as f32).sqrt();
        (43_152, cycles.map(|c| (f64::from(c), gain)).collect())
    } else {
        (5_394, vec![(32.0, 1.0)])
    };
    let mut kept = fitted_harmonic_limit(mip_tier);
    let mut fundamental = C4_HZ;
    let mut levels: Vec<f32> = levels.iter().map(|&db| f32::from(db)).collect();
    if idx == MMBASS_LOOP {
        // An octave lower, so there are twice as many harmonics below the same limit.
        kept *= 2;
        fundamental /= 2.0;
        levels = mmbass_levels(&levels);
    }
    let mut rng = Rng::new((idx as u64 + 1).wrapping_mul(0x517C_C1B7_2722_0A95));
    // The gain comes from the whole uncoloured wave, so the colour also sets the wave's level.
    // Every 16th sample is enough to find the peaks.
    let mut plain = vec![0.0f32; len / 16];
    let mut full = vec![0.0f32; len / 16];
    let mut buf = vec![0.0f32; len];
    let mut high = vec![0.0f32; if texture.is_some() { len } else { 0 }];
    let level_db = |h: usize, level: f32| {
        colour_at(colour, h as f32 * C4_HZ) + tier_harmonic_gain(idx, mip_tier, h) - level
    };
    // With random phases the bright zone of #416 would have to be 6 dB quieter to stay in range.
    let phases = (idx == PULSE_CYCLE && mip_tier == TIER_C5).then(|| {
        let powers: Vec<f64> = (1..)
            .zip(&levels)
            .map(|(h, &level)| 10f64.powf(f64::from(level_db(h, level)) / 10.0))
            .collect();
        low_peak_phases(&powers)
    });
    for (voice, (cycles, gain)) in voices.into_iter().enumerate() {
        for (h, &level) in (1usize..).zip(&levels) {
            let phase = std::f64::consts::PI * f64::from(rng.next_f32());
            let omega = std::f64::consts::TAU * cycles * h as f64 / len as f64;
            let amp = gain * 10f32.powf(-level / 20.0);
            let shape =
                colour_at(colour, h as f32 * fundamental) + tier_harmonic_gain(idx, mip_tier, h);
            let coloured = amp * 10f32.powf(shape / 20.0);
            add_sine(&mut plain, amp, 16.0 * omega, phase);
            let phase = match &phases {
                Some(low_peak) => low_peak[h - 1],
                None if idx == MMBASS_LOOP => {
                    let start = MMBASS_VOICES[voice].1;
                    std::f64::consts::TAU * h as f64 * start
                }
                None => cycle_phase(idx).unwrap_or(phase),
            };
            add_sine(&mut full, coloured, 16.0 * omega, phase);
            if h <= kept {
                let bright = texture.is_some() && h > 5;
                let out = if bright { &mut high } else { &mut buf };
                add_sine(out, coloured, omega, phase);
            }
        }
    }
    let peak = |x: &[f32]| x.iter().fold(1e-6f32, |pk, s| pk.max(s.abs()));
    let mut gain = (target_peak / peak(&plain)).min(0.95 / peak(&full)) * 32767.0;
    if let Some(&(low_noise, high_noise)) = texture {
        // Multiplying by slow noise fills the gaps between harmonics and follows their envelope.
        for (part, amount, seed) in [(&mut buf, low_noise, 1u64), (&mut high, high_noise, 2)] {
            let noise = looped_noise(len, idx as u64 * 7 + seed);
            let dry = (1.0 / (1.0 + amount * amount)).sqrt();
            for (s, n) in part.iter_mut().zip(noise) {
                *s *= dry * (1.0 + amount * n);
            }
        }
        for (s, h) in buf.iter_mut().zip(&high) {
            *s += h;
        }
        ease_loop_peaks(&mut buf);
        // The breathy zones of #393 need another pass or two.
        for _ in 0..4 {
            if idx != BREATHY_LOOP || crest(&buf) < MAX_LOOP_CREST {
                break;
            }
            ease_loop_peaks(&mut buf);
        }
    }
    if idx == MMBASS_LOOP {
        let rms = (buf.iter().map(|s| s * s).sum::<f32>() / len as f32).sqrt();
        gain = MMBASS_RMS * 32767.0 / rms;
    }
    // The gain comes from every 16th sample, which can miss the tip of a sharp pulse.
    let gain = gain.min(32767.0 / peak(&buf));
    buf.iter().map(|&s| (s * gain).round() as i16).collect()
}

/// The tallest peak that easing should leave in the breathy loop, relative to its RMS.
const MAX_LOOP_CREST: f32 = 3.25;

/// Tallest peak of `x` relative to its RMS.
fn crest(x: &[f32]) -> f32 {
    let rms = (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
    x.iter().fold(0.0f32, |peak, s| peak.max(s.abs())) / rms
}

/// Turns the rare tall peaks of a loop down to about `LOOP_CREST` times its RMS, which stays the
/// same, with a gain that changes over about 12 ms and runs on across the loop point. The detuned voices of the pad loops
/// add up to such peaks a few times per loop; a resonant patch (EvhaWatr, A008) then drives the
/// K015 filter into saturation there, which crackles once per loop. Recordings do not.
fn ease_loop_peaks(buf: &mut [f32]) {
    const LOOP_CREST: f32 = 2.7;
    const HALF: usize = 264; // samples to either side
    const WIDTH: usize = 2 * HALF + 1;
    let len = buf.len();
    let rms = |x: &[f32]| (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
    let level = rms(buf);
    let limit = LOOP_CREST * level;
    // Every peak holds its gain down over the whole window that the smoothing below averages.
    let mut held = vec![1.0f32; len];
    for (i, s) in buf.iter().enumerate().filter(|(_, s)| s.abs() > limit) {
        let gain = limit / s.abs();
        for j in 0..WIDTH {
            let slot = &mut held[(i + len + j - HALF) % len];
            *slot = slot.min(gain);
        }
    }
    let window: Vec<f32> = (1..=WIDTH)
        .map(|j| 0.5 - 0.5 * (std::f32::consts::TAU * j as f32 / (WIDTH + 1) as f32).cos())
        .collect();
    let sum: f32 = window.iter().sum();
    for (i, s) in buf.iter_mut().enumerate() {
        let cut: f32 = (0..WIDTH)
            .map(|j| (1.0 - held[(i + len + j - HALF) % len]) * window[j])
            .sum();
        *s *= 1.0 - cut / sum;
    }
    let restore = level / rms(buf);
    buf.iter_mut().for_each(|s| *s *= restore);
}

/// Noise modulation of the pad loops #392..=#397, as (up to the 5th harmonic, above it). Most have
/// none: a clean recording of a real K5000W (Taurus) shows 80 to 90 dB below full scale between
/// the overtones. The factory demo recordings carry noise of their own that
/// follows the signal, also in purely additive patches, and must not be copied into the waves.
const LOOP_NOISE: [(f32, f32); 6] = [
    (0.05, 0.25),
    (0.15, 0.4),
    (0.0, 0.0),
    (0.0, 0.0),
    (0.0, 0.0),
    (0.0, 0.0),
];

/// Unit-RMS noise up to about 130 Hz whose end continues into its start.
fn looped_noise(len: usize, seed: u64) -> Vec<f32> {
    let mut rng = Rng::new(seed.wrapping_mul(0x517C_C1B7_2722_0A95));
    let white: Vec<f32> = (0..len).map(|_| rng.next_f32()).collect();
    let mut out = white.clone();
    let (mut a, mut b) = (0.0f32, 0.0f32);
    for pass in 0..2 {
        for (o, &w) in out.iter_mut().zip(&white) {
            a += (w - a) * 0.0185;
            b += (a - b) * 0.0185;
            if pass == 1 {
                *o = b;
            }
        }
    }
    let rms = (out.iter().map(|x| x * x).sum::<f32>() / len as f32).sqrt();
    out.iter_mut().for_each(|x| *x /= rms);
    out
}

/// Colour of a wave at one frequency, interpolated between the bands.
fn colour_at(gains_db: &[i8; COLOUR_BANDS.len()], freq: f32) -> f32 {
    let last = COLOUR_BANDS.len() - 1;
    let above = COLOUR_BANDS.partition_point(|&band| band <= freq);
    if above == 0 || above > last {
        return f32::from(gains_db[above.min(last)]);
    }
    let (lo, hi) = (COLOUR_BANDS[above - 1], COLOUR_BANDS[above]);
    let t = (freq / lo).ln() / (hi / lo).ln();
    f32::from(gains_db[above - 1]) * (1.0 - t) + f32::from(gains_db[above]) * t
}

/// The pad loop with breath noise at the top (#393).
const BREATHY_LOOP: usize = 392;

/// Gains of [`BREATHY_LOOP`] for C4 to B4, in dB on top of its fitted spectrum, one value a
/// harmonic; the last one goes on. Measured on single melody notes of a K5000S recording whose keys
/// can be seen: the difference follows the harmonic number from key to key, so it belongs to the
/// wave and not to a filter. The 6th harmonic is about as weak in A034's recording. The first
/// recording also has a 2nd harmonic about 8 dB weaker, which is left out here: a factory preset with
/// the same wave gets further away from its recording with it.
const BREATHY_C4: [i8; 32] = [
    0, 0, 8, 3, 0, 10, 3, 0, 0, 1, 0, 3, 6, 11, 8, 11, 9, 13, 13, 14, 9, 11, 11, 11, 12, 11, 9, 12,
    14, 13, 14, 13,
];

/// The same for C5 to B5, where the loop ends at the 20th harmonic. The 2nd harmonic measures about
/// 5 dB weaker; 3 dB is as much as every factory preset with the wave agrees on.
const BREATHY_C5: [i8; 20] = [
    0, -3, 3, 2, 0, 0, 0, 0, 14, 16, 16, 14, 12, 13, 16, 20, 22, 22, 24, 24,
];

/// "Techno Hit" in the attack list, one of the few one-shots that patches play far below its root.
const TECHNO_HIT: usize = 388;

/// Length of the real "Techno Hit" sample according to its header: 24 pages of 512 samples.
const TECHNO_HIT_LEN: usize = 24 * 512;

/// Extend the "Techno Hit" one-shot to its real length and add noise that fades with a time constant
/// of 0.1 s. Smasher plays the wave two octaves down through a resonant high-pass filter, where its
/// recording has noise that the chord stab alone lacks; HitOglyf, the other user in Bank A, gets
/// closer to its recording too.
fn with_noise_tail(stab: &[i16], seed: u64) -> Vec<i16> {
    let mut rng = Rng::new(seed.wrapping_mul(0x517C_C1B7_2722_0A95));
    (0..TECHNO_HIT_LEN)
        .map(|i| {
            let fade = (-(i as f32) / ROM_SAMPLE_RATE / 0.1).exp();
            let end = ((TECHNO_HIT_LEN - i) as f32 / 256.0).min(1.0);
            // Uniform noise with an RMS of 0.13
            let noise = rng.next_f32() * 0.225 * fade * end;
            let tone = stab.get(i).map_or(0.0, |&s| f32::from(s));
            (tone + noise * 32767.0).clamp(-32767.0, 32767.0).round() as i16
        })
        .collect()
}

/// "Syn Square2" in the wave list; it is no square wave, see [`FITTED_SPECTRA`].
const SQUARE_CYCLE: usize = 414;

/// Gains of [`SQUARE_CYCLE`] for C5 to B5, in dB on top of its fitted spectrum, one value a harmonic;
/// the last one goes on. The spectrum comes from a low note and fits below C4. The keys from C4 to
/// D5 of a K5000S recording whose keys can be seen have a much stronger 2nd and 3rd harmonic. A
/// second recording with the same wave, not used for the measurement, comes closer with these too,
/// and both get further away if the gains also apply below C4.
/// The falling top half comes from the second recording, and the level from additive sources that
/// sound together with the wave in the first.
const SQUARE_C5: [i8; 20] = [
    -3, 13, 8, -1, 2, -2, 4, 3, 1, -1, -3, -4, -6, -6, -8, -9, -9, -10, -11, -12,
];

/// The same for C4 to B4. The overtones from the 20th up were still 7 to 10 dB too strong there, on
/// single notes of the second recording.
const SQUARE_C4: [i8; 32] = [
    -3, 15, 8, -1, 2, -2, 7, 8, 1, -1, -3, -4, -6, -6, -8, -9, -11, -14, -16, -19, -20, -21, -21,
    -22, -23, -24, -24, -24, -24, -25, -25, -27,
];

/// The same for F#3 to B3. Kawai's wave has a sample for every half octave, and in the second
/// recording this one is already as soft as those above it, 13 dB below the lower ones at the top.
const SQUARE_F3: [i8; 32] = [
    -3, 5, 3, -2, -1, -3, 1, 0, -1, -1, -3, -4, -6, -6, -8, -9, -9, -10, -11, -12, -13, -14, -14,
    -15, -16, -17, -17, -17, -17, -18, -18, -18,
];

/// "Nasty" in the wave list.
const NASTY_CYCLE: usize = 420;

/// Gains of [`NASTY_CYCLE`] for C5 to B5, in dB on top of its fitted spectrum, one value a harmonic.
/// Measured on six melody notes over five keys of a K5000S recording whose keys can be seen: the
/// difference follows the harmonic number from key to key. The fundamental measures 12 dB and is
/// set to 9, which suits a second version of the notes and a factory preset better. From C4 to B4
/// only the fundamental is raised, by 5 dB, which both recordings with that zone ask for. The 2nd
/// harmonic and up are 3 dB weaker than first measured: with them a second reading on five keys still
/// showed nearly all of them about 5 dB too strong.
const NASTY_C5: [i8; 16] = [9, 1, -4, -6, -3, -2, 0, -9, -6, 8, -3, -2, -1, -9, -8, -11];

/// "Syn Saw2" in the wave list.
const SAW2_CYCLE: usize = 411;

/// Gains of [`SAW2_CYCLE`] below F#3, like [`BREATHY_C4`], from four keys of a K5000S recording.
const SAW2_LOW: [i8; 25] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 5, 4, 0, 5, 0, 0, 4, 0, 0, 6, 5, 0,
];

/// The same from C4 to B4, from five keys.
const SAW2_C4: [i8; 21] = [
    0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 4, 8, 10, 8, 4, 5, 0, 4, 0, 4, 0,
];

/// #422 Bottom Cyc, index 421.
const BOTTOM_CYCLE: usize = 421;

/// Correction of [`BOTTOM_CYCLE`] from C4 to B4 in dB, harmonic 1 first; the last value holds for the
/// harmonics above. The wave's spectrum comes from very low notes. In a recording of held notes from
/// C4 up, the harmonics fall away much faster.
const BOTTOM_C4: [i8; 17] = [
    0, 0, 0, -2, -2, -4, -8, -14, -12, -16, -14, -16, -20, -28, -30, -30, -40,
];

/// The same correction from C5 up.
const BOTTOM_C5: [i8; 13] = [0, -1, -5, -17, -17, -22, -19, -27, -26, -26, -33, -34, -40];

/// "Syn Pulse1" in the wave list. Below C4 its fundamental measures 4 dB weaker than fitted: two
/// K5000S recordings whose keys can be seen and a factory preset all come closer to it.
const PULSE_CYCLE: usize = 415;

/// #402 Soft EP Cyc, index 401. It is 3 dB weaker than fitted, except from C6 to B6. A K5000S
/// recording whose keys can be seen and the factory preset NemeSys (A042) both come closest at -3 to
/// -4 dB, and none of the three other factory presets with the wave gets further away. Its 5th
/// harmonic is another 10 dB weaker: two factory presets show that note by note, and every sound with
/// the wave comes closer or stays level.
const SOFT_EP_CYCLE: usize = 401;

/// #405 Cheesy Organ Cyc, index 404. The fit took part of the level heard in the recordings for the
/// wave's own: its first two harmonics are weaker. Both factory presets with the wave (A040 and
/// A089) come closer to their recordings, whatever the random phases of the wave.
const CHEESY_ORGAN_CYCLE: usize = 404;

/// Corrections of waves #408, #411 and #413 (index 407, 410 and 412), found by moving one harmonic at
/// a time and checked with six different sets of random phases. Each brings every factory preset that
/// uses the wave closer to its recording (A070; A009 and A016; A016, A031 and A099). For #408, with a
/// single preset, both halves of the recording come closer.
const WAVE_410: [i8; 17] = [0, -5, 3, 4, 3, 3, 0, 0, 0, -5, -5, -5, -5, -5, -5, -5, 0];
const WAVE_412_THIRD: f32 = 4.0;
const WAVE_407_THIRD: f32 = 5.0;

/// #396 Beef Loop (index 395): every overtone against the fundamental, in all samples. A chord held
/// while the mod wheel opens the filter shows it in Creaturz: with the filter open the overtones
/// stand out too much. GasLeak, another recording, comes closer too (4.17 to 3.5 dB).
const BEEF_OVERTONES_DB: f32 = -6.0;

/// The samples of #396 from C4 up are duller still. Kawai's own wave directory gives the keys below
/// C4 one sample and starts another at C4 and at C5. The second harmonic is weaker there, and the
/// ones above the 4th fall off by this much per octave.
const BEEF_SECOND_C4_DB: f32 = -5.0;
const BEEF_SECOND_C5_DB: f32 = -10.0;
const BEEF_UPPER_DB_PER_OCTAVE: f32 = -5.0;

fn beef_loop_gain(tier: u8, h: usize) -> f32 {
    let upper_samples = match (tier, h) {
        (_, ..=1) => return 0.0,
        (TIER_BASE, 2) => BEEF_SECOND_C4_DB,
        (TIER_C5 | TIER_C6 | TIER_C7, 2) => BEEF_SECOND_C5_DB,
        (TIER_BASE | TIER_C5 | TIER_C6 | TIER_C7, 5..) => {
            BEEF_UPPER_DB_PER_OCTAVE * (h as f32 / 4.0).log2()
        }
        _ => 0.0,
    };
    BEEF_OVERTONES_DB + upper_samples
}

/// Wave #401 Digi EP Cyc (index 400) is an FM spectrum with a ratio of 7: the harmonics next to a
/// multiple of 7 (6, 8, 13, 15, 20, 22 up to 41 and 43) stand out. They are measured on single notes
/// of the factory preset A045; the table has most of them 10 to 60 dB too weak. Ginza agrees.
const DIGI_EP_CYCLE: usize = 400;

/// Gains of [`PULSE_CYCLE`] for C5 to B5, like [`BREATHY_C4`]. Five keys of a K5000S recording agree
/// on them. The 2nd and 3rd harmonics measure 10 dB stronger; the smaller gains here leave the whole
/// wave louder, which fits that recording better.
const PULSE_C5: [i8; 16] = [0, 4, 7, 7, -4, 0, 1, 8, 6, 3, 7, 7, 7, 9, 4, 2];

/// #398 MMBass Loop, index 397.
const MMBASS_LOOP: usize = 397;

/// Oscillators of the MMBass loop (#398) as (cycles per loop, start as part of a cycle). Stacking
/// the cycles of an isolated K5000W note (Taurus) shows three saws of the same level, 9.4 cents
/// apart around the pitch of the note. Neighbours are one cycle per loop apart. All overtones start
/// at phase 0: plain saws come closest to the real waveform and, unlike saws with turned phases, fit
/// into 16 bits at this loudness. Cut tips filled the gaps between the overtones with a haze 12 dB
/// above the real note's, which sounded like a low-rate MP3.
const MMBASS_VOICES: [(f64, f64); 3] = [(185.0, 0.485), (184.0, -0.035), (183.0, 0.105)];
/// 184 cycles at C3: the sample sounds an octave below its key. Taurus shows it, whose additive
/// layers give away the key, and the factory presets tune the wave up to make up for it: PBendMin
/// by 19 semitones in a chord of 0, 4 and 7, Fifth by 12 next to layers at 7 and -5.
const MMBASS_LEN: usize = 62_031;
/// The fundamental is this much stronger than the next harmonic, in dB.
const MMBASS_FUNDAMENTAL: f32 = 4.0;
/// Loudness of the loop.
const MMBASS_RMS: f32 = 0.288;

/// Levels of all harmonics of the bass, in -dB, from a table that holds every second one.
fn mmbass_levels(even: &[f32]) -> Vec<f32> {
    let mut below = even[0];
    let mut all: Vec<f32> = (even.iter())
        .flat_map(|&level| [(std::mem::replace(&mut below, level) + level) / 2.0, level])
        .collect();
    all[0] -= MMBASS_FUNDAMENTAL;
    all
}

/// Phases that keep the peak of a sum of sines with these powers low (Schroeder, 1970).
fn low_peak_phases(powers: &[f64]) -> Vec<f64> {
    let total: f64 = powers.iter().sum();
    // Each phase step is the power of all the harmonics below it.
    let (mut phase, mut below) = (0.0, 0.0);
    powers
        .iter()
        .map(|power| {
            let this = phase;
            below += power / total;
            phase -= std::f64::consts::TAU * below;
            this
        })
        .collect()
}

/// Gain in dB of harmonic `h` in one tier of a fitted wave, on top of its fitted spectrum. The
/// samples of #396 for C6 and above have a weak fundamental: the top voice of PowerK5K (A001),
/// two octaves above the keys, has almost none in the recording. Derived from that preset, and
/// checked on the ten other factory presets that use the wave: eight come closer to their
/// recordings, one gets further away.
///
/// #393 has more breath noise and a stronger 3rd harmonic from C4 to B5; see [`BREATHY_C4`]. Below
/// C4 the breath is clear from held low notes of the same recording, and the 2nd harmonic is weaker
/// in four recordings whose keys are known.
fn tier_harmonic_gain(idx: usize, mip_tier: u8, h: usize) -> f32 {
    let measured = |gains: &[i8]| {
        gains
            .get(h - 1)
            .or(gains.last())
            .map_or(0.0, |&db| f32::from(db))
    };
    match (idx, mip_tier, h) {
        (BREATHY_LOOP, TIER_BASE, _) => measured(&BREATHY_C4),
        (BREATHY_LOOP, TIER_C5, _) => measured(&BREATHY_C5),
        (BREATHY_LOOP, TIER_LOW, 2) => -5.0,
        (BREATHY_LOOP, TIER_LOW, 17..) => 16.0,
        (SQUARE_CYCLE, TIER_F3, _) => measured(&SQUARE_F3),
        (SQUARE_CYCLE, TIER_BASE, _) => measured(&SQUARE_C4),
        (SQUARE_CYCLE, TIER_C5, _) => measured(&SQUARE_C5),
        // The wave is 3 dB weaker in every zone, next to additive sources in the same sound.
        (SQUARE_CYCLE, _, _) => -3.0,
        (NASTY_CYCLE, TIER_C5, _) => measured(&NASTY_C5),
        (NASTY_CYCLE, TIER_BASE, 1) => 5.0,
        (SAW2_CYCLE, TIER_LOW, _) => measured(&SAW2_LOW),
        (SAW2_CYCLE, TIER_BASE, _) => measured(&SAW2_C4),
        (BOTTOM_CYCLE, TIER_BASE, _) => measured(&BOTTOM_C4),
        (BOTTOM_CYCLE, TIER_C5 | TIER_C6 | TIER_C7, _) => measured(&BOTTOM_C5),
        (PULSE_CYCLE, TIER_LOW, 1) => -4.0,
        (PULSE_CYCLE, TIER_C5, _) => measured(&PULSE_C5),
        (SOFT_EP_CYCLE, TIER_C6, _) => 0.0,
        (SOFT_EP_CYCLE, TIER_LOW | TIER_F3 | TIER_BASE | TIER_C5, 5) => -13.0,
        (SOFT_EP_CYCLE, ..) => -3.0,
        (CHEESY_ORGAN_CYCLE, _, 1) => -6.0,
        (CHEESY_ORGAN_CYCLE, _, 2) => -4.0,
        (DIGI_EP_CYCLE, _, 2) => -12.0,
        (DIGI_EP_CYCLE, _, 3) => -8.0,
        (DIGI_EP_CYCLE, _, 6) => 14.0,
        (DIGI_EP_CYCLE, _, 7) => -18.0,
        (DIGI_EP_CYCLE, _, 8) => 5.0,
        (DIGI_EP_CYCLE, _, 11) => -20.0,
        (DIGI_EP_CYCLE, _, 13) => 17.0,
        (DIGI_EP_CYCLE, _, 15) => 39.0,
        (DIGI_EP_CYCLE, _, 20) => 35.0,
        (DIGI_EP_CYCLE, _, 22) => 45.0,
        (DIGI_EP_CYCLE, _, 27) => 52.0,
        (DIGI_EP_CYCLE, _, 29) => 49.0,
        (DIGI_EP_CYCLE, _, 34) => 29.0,
        (DIGI_EP_CYCLE, _, 36) => 35.0,
        (DIGI_EP_CYCLE, _, 41) => 60.0,
        (DIGI_EP_CYCLE, _, 43) => 64.0,
        (410, ..) => measured(&WAVE_410),
        (BEEF_LOOP, ..) => beef_loop_gain(mip_tier, h),
        (412, _, 3) => WAVE_412_THIRD,
        (407, _, 3) => WAVE_407_THIRD,
        (396, TIER_C6 | TIER_C7, 1) => -12.0,
        (396, TIER_C6 | TIER_C7, 4..) => -6.0,
        (396, TIER_BASE | TIER_C5, 1) => -4.0,
        (396, ..) => -3.0,
        _ => 0.0,
    }
}

/// Synthesize a 100% original CC0 bandlimited PCM waveform (`samples`, `is_looped`) for slot `idx`
/// and mip-map tier `mip_tier` (`0` = low/mid, `1` = C5, `2` = C6+).
/// Looped waveforms use an exact integer number of C4 cycles (zero click at loop boundary!).
fn generate_cc0_wave(idx: usize, cat: WaveCategory, mip_tier: u8) -> (Vec<i16>, bool) {
    // The drum kits share the sample of the tambourine's slot and need it as a one-shot.
    if let Some(wave) = Some(idx)
        .filter(|&w| w != TAMBOURINE)
        .and_then(measured_loop)
    {
        return (wave, true);
    }
    let colour = WAVE_COLOUR
        .binary_search_by_key(&idx, |&(wave, _)| wave)
        .map_or([0; COLOUR_BANDS.len()], |row| WAVE_COLOUR[row].1);
    if let Ok(row) = FITTED_SPECTRA.binary_search_by_key(&idx, |&(wave, _)| wave) {
        let levels = &FITTED_SPECTRA[row].1;
        return (
            generate_fitted_wave(idx, levels, &colour, cat.target_peak(), mip_tier),
            true,
        );
    }

    let mut rng =
        Rng::new((idx as u64 + 1).wrapping_mul(0x517C_C1B7_2722_0A95) ^ (mip_tier as u64));
    let variant = (idx % 8) as f32;

    // Exact integer-cycle loop lengths for C4 (261.6256 Hz @ 44.1 kHz):
    // 1 cycle = 168.56154 samples:
    //   32 cycles =  5,394 samples (0.1223 s) — pure static single-cycle waves
    //  128 cycles = 21,576 samples (0.4893 s) — breath/spectral/noise/omnibus loops (no loop flutter!)
    //  256 cycles = 43,152 samples (0.9785 s) — lush 1 Hz chorus & smooth PWM loops (zero beating roughness!)
    let loop_len_32: usize = 5394;
    let loop_len_128: usize = 21576;
    let loop_len_256: usize = 43152;
    let oneshot_len: usize = 5120;
    let is_srw = idx >= 341;

    let (mut buf, looped) = match cat {
        WaveCategory::SynthSaw => {
            // Pure bandlimited single-cycle analog sawtooths (#411 classic, #412 bright, #413 warm)
            // Zero built-in beating so multi-source patches (SynStrng, Fairl001, PsySymph) tune cleanly!
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let (desired_h, tilt) = match idx {
                410 => (26, 1.00f32), // Syn Saw1: classic analog saw
                411 => (28, 0.92f32), // Syn Saw2: bright crisp analog saw
                412 => (20, 1.18f32), // Syn Saw3: warm mellow saw
                _ => (24, 1.00f32),
            };
            let max_h = cap_harmonics(desired_h, mip_tier);
            for h in 1..=max_h {
                let hf = h as f32;
                let a = (1.0 / hf.powf(tilt)) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::SynthSquare => {
            // Syn Square1: hollow odd-harmonic analog square wave (Syn Square2 has a fitted spectrum)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let max_h = cap_harmonics(19, mip_tier);
            for h in (1..=max_h).step_by(2) {
                let hf = h as f32;
                let a = (1.0 / hf) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::SynthPulse => {
            // Bandlimited fixed-duty analog pulse wave (Pulse1=25%, Pulse2=15%, Pulse20=3/16, Pulse40=35%)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let pw = match idx {
                415 => 0.25,
                416 => 0.15,
                // A recording keeps harmonics 10, 15 and 20 and lacks the 16th, so it is 3/16, not 20%.
                417 => 3.0 / 16.0,
                // A recording fits 35% better than 40%, with a weaker fundamental and more top.
                418 => 0.35,
                _ => 0.25,
            };
            let (harmonics, fundamental) = if idx == 418 { (32, 0.71) } else { (24, 1.0) };
            let max_h = cap_harmonics(harmonics, mip_tier);
            for h in 1..=max_h {
                let hf = h as f32;
                let level = if h == 1 { fundamental } else { 1.0 };
                let a = level
                    * ((PI * hf * pw).sin() / hf)
                    * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::SynthPwm => {
            // Lush silky animated analog PWM cycle (1 smooth 1.02 Hz sweep per 256-cycle loop — zero buzz!)
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let cycles = 256.0f64;
            let max_h = cap_harmonics(20, mip_tier);
            // Synthesize PWM via exact phase-difference of two counter-drifting bandlimited sawtooths:
            //   pulse(t, pw(t)) = saw(t) - saw(t - pw(t))
            // Smoothly varying pw(t) = 0.34 + 0.15 * sin(2pi*t/n) -> exact, alias-free, click-free!
            let base_w = std::f64::consts::TAU * cycles / (n as f64);
            let lfo_w = std::f64::consts::TAU / (n as f64);
            let mut amp_tbl = [0.0f32; 32];
            for (h, slot) in amp_tbl.iter_mut().enumerate().take(max_h + 1).skip(1) {
                let hf = h as f32;
                *slot = (1.0 / hf) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
            }
            for (i, sample) in out.iter_mut().enumerate() {
                let ang = base_w * (i as f64);
                let pw = 0.34 + 0.15 * (lfo_w * (i as f64)).sin();
                let dphi = std::f64::consts::TAU * pw;
                // Recurrence across harmonics h=1..=max_h for sin(h*ang) - sin(h*(ang - dphi))
                let ca = ang.cos();
                let sa = ang.sin();
                let ang2 = ang - dphi;
                let cb = ang2.cos();
                let sb = ang2.sin();
                let (mut s1, mut c1) = (sa, ca);
                let (mut s2, mut c2) = (sb, cb);
                let mut sum = 0.0f64;
                for &amp in amp_tbl.iter().take(max_h + 1).skip(1) {
                    sum += (amp as f64) * (s1 - s2);
                    let ns1 = s1 * ca + c1 * sa;
                    c1 = c1 * ca - s1 * sa;
                    s1 = ns1;
                    let ns2 = s2 * cb + c2 * sb;
                    c2 = c2 * cb - s2 * sb;
                    s2 = ns2;
                }
                *sample = sum as f32;
            }
            (out, true)
        }
        WaveCategory::MmBass => {
            // Fat Minimoog / smooth analog synth bass+pad loop (#398 MMBass Loop: Oceanic, Oceanblu, Big Bob, PWMbass!)
            // 256-cycle (0.98s, 1.02 Hz) lush saw + slow PWM blend — zero fast buzzing or AM ringing!
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let cycles = 256.0f64;
            let max_h = cap_harmonics(18, mip_tier);
            let base_w = std::f64::consts::TAU * cycles / (n as f64);
            let lfo_w = std::f64::consts::TAU / (n as f64);
            let mut saw_tbl = [0.0f64; 32];
            let mut pwm_tbl = [0.0f64; 32];
            for h in 1..=max_h {
                let hf = h as f64;
                let roll = 1.0 - (hf / (max_h as f64 + 2.0)).powi(2);
                saw_tbl[h] = 0.68 * roll / hf.powf(1.0);
                pwm_tbl[h] = 0.42 * roll / hf.powf(0.95);
            }
            for (i, sample) in out.iter_mut().enumerate() {
                let ang = base_w * (i as f64);
                let pw = 0.32 + 0.14 * (lfo_w * (i as f64)).sin();
                let ang2 = ang - std::f64::consts::TAU * pw;
                let (ca, sa) = (ang.cos(), ang.sin());
                let (cb, sb) = (ang2.cos(), ang2.sin());
                let (mut s1, mut c1) = (sa, ca);
                let (mut s2, mut c2) = (sb, cb);
                let mut sum = 0.0f64;
                for h in 1..=max_h {
                    sum += saw_tbl[h] * s1 + pwm_tbl[h] * (s1 - s2);
                    let ns1 = s1 * ca + c1 * sa;
                    c1 = c1 * ca - s1 * sa;
                    s1 = ns1;
                    let ns2 = s2 * cb + c2 * sb;
                    c2 = c2 * cb - s2 * sb;
                    s2 = ns2;
                }
                *sample = sum as f32;
            }
            (out, true)
        }
        WaveCategory::BeefLoop => {
            // Thick, warm detuned analog poly-synth loop (#396 Beef Loop: Lush Pad, WheelPad, FarStrg, MilkyWay, Pad_V!)
            // 256-cycle ±6.75-cent silky chorus (1.02 Hz) — warm fundamental + lush poly saw/pulse blend!
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(16, mip_tier);
            let voices: &[(f64, f32)] = &[(255.0, 0.65), (256.0, 1.00), (257.0, 0.65)];
            for &(cyc, vg) in voices {
                for h in 1..=max_h {
                    let hf = h as f32;
                    let even_warmth = if (h & 1) == 0 { 0.85 } else { 1.08 };
                    let roll = 1.0 - (hf / (max_h as f32 + 2.0)).powi(2);
                    let a = vg * even_warmth * roll / hf.powf(1.12);
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    add_sine(&mut out, a, w, ph);
                }
            }
            (out, true)
        }
        WaveCategory::MiniMax => {
            // Fat Minimoog-style triple-oscillator saw stack (#421 Mini Max Cyc) — smooth ±6.75c 256-cycle chorus!
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(22, mip_tier);
            let detunes: &[(f64, f32)] = &[(255.0, 0.50), (256.0, 1.00), (257.0, 0.50)];
            for (di, &(cyc, g)) in detunes.iter().enumerate() {
                for h in 1..=max_h {
                    let hf = h as f32;
                    let a = g * (1.0 / hf.powf(0.95)) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    add_sine(&mut out, a, w, (di as f64) * 0.7);
                }
            }
            (out, true)
        }
        WaveCategory::NastySynth => {
            // Edgy resonant sync-like formant wave (#420 Nasty Cyc)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let max_h = cap_harmonics(24, mip_tier);
            for h in 1..=max_h {
                let hf = h as f32;
                let peak_boost = 1.0 + 1.4 * (-((hf - 7.0) / 2.8).powi(2)).exp();
                let a = (peak_boost / hf.powf(0.9)) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::RavoidSynth => {
            // Pure tonal detuned rave synth fifth/unison chord loop (#394 Ravoid Loop — smooth 256-cycle unison!)
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(16, mip_tier);
            let voices: &[(f64, f32)] = &[
                (254.0, 0.38),
                (255.0, 0.62),
                (256.0, 1.00),
                (257.0, 0.62),
                (258.0, 0.38),
                (384.0, 0.24), // pure fifth shimmer
            ];
            for &(cyc, vg) in voices {
                for h in 1..=max_h {
                    let hf = h as f32;
                    if cyc * (h as f64) > 256.0 * (max_h as f64) {
                        continue;
                    }
                    let a =
                        vg * (1.0 / hf.powf(1.05)) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    add_sine(&mut out, a, w, ph);
                }
            }
            (out, true)
        }
        WaveCategory::HyperSynth => {
            // Pure tonal bright animated 5-voice hypersaw (#395 Hyper Loop — smooth ±13.5c 256-cycle spread!)
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(18, mip_tier);
            let detunes: &[(f64, f32)] = &[
                (254.0, 0.38),
                (255.0, 0.68),
                (256.0, 1.00),
                (257.0, 0.68),
                (258.0, 0.38),
            ];
            for &(cyc, vg) in detunes {
                for h in 1..=max_h {
                    let hf = h as f32;
                    let a = vg * (1.0 / hf.powf(1.0)) * (1.0 - (hf / (max_h as f32 + 2.0)).powi(2));
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    add_sine(&mut out, a, w, ph);
                }
            }
            (out, true)
        }
        WaveCategory::TextureStrings => {
            // Lush silky bowed-string / atmospheric synth-ensemble texture (#397 Texture Loop)!
            // Used in PowerK5K, Oceanic, AttakStr, CalZone, GlassPad, Boreal, JPN8K!!!, JunoFlow.
            // 256-cycle ±6.75-cent chorus (1.02 Hz) — zero ±16..33 Hz rough sidebands even with reso=7 at C5!
            let n = loop_len_256;
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(14, mip_tier);
            let detunes: &[(f64, f32)] = &[
                (255.0, 0.72),
                (256.0, 1.00),
                (257.0, 0.72),
                (512.0, 0.14), // delicate silky upper-octave air
            ];
            for &(cyc, vg) in detunes {
                for h in 1..=max_h {
                    let hf = h as f32;
                    if cyc * (h as f64) > 256.0 * (max_h as f64) {
                        continue;
                    }
                    let body = 1.0 + 0.28 * (-((hf - 3.0) / 2.2).powi(2)).exp();
                    let a = vg * body / hf.powf(1.24);
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    add_sine(&mut out, a, w, ph);
                }
            }
            (out, true)
        }
        WaveCategory::BottomBass => {
            // Deep sub-fundamental warm bass (#422 Bottom Cyc) or pure Sine (#267 Sine)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let weights: &[f32] = if idx == 266 {
                &[1.0]
            } else {
                &[1.0, 0.48, 0.18, 0.08, 0.03]
            };
            let max_h = cap_harmonics(weights.len(), mip_tier);
            for (h0, &weight) in weights.iter().enumerate().take(max_h) {
                let w = std::f64::consts::TAU * cycles * ((h0 + 1) as f64) / (n as f64);
                add_sine(&mut out, weight, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::SynthBass | WaveCategory::AcousticBass => {
            // Punchy sub + warm low-mid harmonic bass
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let bright = cap_harmonics(
                if cat == WaveCategory::SynthBass {
                    14
                } else {
                    8
                },
                mip_tier,
            );
            for h in 1..=bright {
                let hf = h as f32;
                let roll = if cat == WaveCategory::SynthBass {
                    1.0 / hf.powf(0.92)
                } else {
                    1.0 / hf.powf(1.40)
                };
                let even_boost = if (h & 1) == 0 && (idx & 1) == 0 {
                    1.15
                } else {
                    1.0
                };
                let a = roll * even_boost;
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, (variant * 0.18 * hf) as f64);
            }
            (out, true)
        }
        WaveCategory::Strings | WaveCategory::SynthPad => {
            // Multi-voice ensemble bowed strings / lush chorus pad (smooth ±13.5c 128-cycle chorus)
            let n = loop_len_128;
            let mut out = vec![0.0f32; n];
            let detunes = [127.0f64, 128.0, 129.0];
            let max_h = cap_harmonics(if cat == WaveCategory::Strings { 15 } else { 11 }, mip_tier);
            for &cyc in &detunes {
                for h in 1..=max_h {
                    let hf = h as f32;
                    let formant = if cat == WaveCategory::Strings {
                        1.0 / hf.powf(1.12) * (1.0 + 0.30 * ((hf - 3.0) * 0.7).cos())
                    } else {
                        1.0 / hf.powf(1.35)
                    };
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    add_sine(&mut out, formant, w, ph);
                }
            }
            (out, true)
        }
        WaveCategory::VocalPad => {
            // Lush vocal/choir formant pad (#392 Noisy Voise Loop, #393 Noisy Human Loop, GM Choirs)!
            // 256-cycle ±6.75c silky choir chorus on S/R/W + delicate Fairlight breath air (-22 dB).
            let (n, detunes): (usize, &[f64]) = if is_srw {
                (loop_len_256, &[255.0, 256.0, 257.0])
            } else {
                (loop_len_128, &[127.0, 128.0, 129.0])
            };
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(14, mip_tier);
            // idx 391 (#392 Noisy Voise) = open "aah", idx 392 (#393 Noisy Human) = warm "ooh/mmm"
            let (f1, f2) = if (idx & 1) == 1 {
                (2.9f32, 5.4f32)
            } else {
                (1.9f32, 4.0f32)
            };
            for &cyc in detunes {
                for h in 1..=max_h {
                    let hf = h as f32;
                    let v1 = (-((hf - f1) / 1.1).powi(2)).exp();
                    let v2 = 0.62 * (-((hf - f2) / 1.3).powi(2)).exp();
                    let a = (0.32 / hf + v1 + v2) / hf.powf(0.68);
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    let w = std::f64::consts::TAU * cyc * (h as f64) / (n as f64);
                    add_sine(&mut out, a, w, ph);
                }
            }
            if is_srw && is_low_tier(mip_tier) {
                // Ultra-silky Fairlight vocal breath layer (-22 dB, smooth 1024-sample loop crossfade)
                let xfade = 1024usize;
                let mut air = vec![0.0f32; n + xfade];
                let (mut lp1, mut lp2, mut hp) = (0.0f32, 0.0f32, 0.0f32);
                let a_lp = if idx == 391 { 0.20 } else { 0.14 };
                for x in &mut air {
                    let r = rng.next_f32();
                    lp1 += (r - lp1) * a_lp;
                    lp2 += (lp1 - lp2) * a_lp;
                    hp += (lp2 - hp) * 0.05;
                    *x = (lp2 - hp) * 0.16;
                }
                for i in 0..n {
                    out[i] += air[i];
                }
                for i in 0..xfade {
                    let f = (i as f32) / (xfade as f32);
                    out[i] += (air[n + i] - air[i]) * (1.0 - f);
                }
            }
            (out, true)
        }
        WaveCategory::Brass => {
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let weights = [
                0.8, 1.0, 0.95, 0.82, 0.68, 0.52, 0.38, 0.28, 0.20, 0.14, 0.09, 0.06,
            ];
            let max_h = cap_harmonics(weights.len(), mip_tier);
            for (h0, &weight) in weights.iter().enumerate().take(max_h) {
                let w = std::f64::consts::TAU * cycles * ((h0 + 1) as f64) / (n as f64);
                add_sine(&mut out, weight, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::Organ | WaveCategory::CheesyOrgan => {
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let harmonics: &[(usize, f32)] = if cat == WaveCategory::CheesyOrgan {
                &[
                    (1, 0.9),
                    (2, 0.75),
                    (3, 0.95),
                    (4, 0.65),
                    (5, 0.55),
                    (7, 0.40),
                    (9, 0.28),
                ]
            } else {
                &[
                    (1, 1.0),
                    (2, 0.85),
                    (3, 0.65),
                    (4, 0.55),
                    (6, 0.38),
                    (8, 0.28),
                    (10, 0.14),
                    (12, 0.10),
                ]
            };
            let max_h = cap_harmonics(12, mip_tier);
            for &(h, a) in harmonics {
                if h > max_h {
                    continue;
                }
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::Bandoneon | WaveCategory::Oboe => {
            // Reedy nasal formant spectrum (bandoneon / double-reed oboe)
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let max_h = cap_harmonics(14, mip_tier);
            let peak_h = if cat == WaveCategory::Oboe { 4.2 } else { 3.0 };
            for h in 1..=max_h {
                let hf = h as f32;
                let reed = 0.45 + 0.9 * (-((hf - peak_h) / 1.8).powi(2)).exp();
                let a = reed / hf.powf(0.95);
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::Piano
        | WaveCategory::EPiano
        | WaveCategory::SoftEP
        | WaveCategory::DigiEP => {
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let max_h = cap_harmonics(
                match cat {
                    WaveCategory::SoftEP => 6,
                    WaveCategory::DigiEP => 14,
                    WaveCategory::Piano => 12,
                    _ => 8,
                },
                mip_tier,
            );
            for h in 1..=max_h {
                let hf = h as f32;
                let a = match cat {
                    WaveCategory::SoftEP => {
                        if h == 1 {
                            1.0
                        } else if h == 2 {
                            0.32
                        } else if h == 3 {
                            0.14
                        } else {
                            0.06 / hf
                        }
                    }
                    WaveCategory::DigiEP => {
                        if h == 1 {
                            1.0
                        } else if h == 7 || h == 11 {
                            0.24
                        } else {
                            0.35 / hf.powf(1.5)
                        }
                    }
                    WaveCategory::EPiano => {
                        if h == 1 {
                            1.0
                        } else if h == 7 {
                            0.20
                        } else {
                            0.42 / hf.powf(1.7)
                        }
                    }
                    _ => 1.0 / hf.powf(1.30),
                };
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::Clavi | WaveCategory::Harpsichord => {
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let max_h = cap_harmonics(18, mip_tier);
            let pluck_pos = if cat == WaveCategory::Harpsichord {
                0.12
            } else {
                0.20
            };
            for h in 1..=max_h {
                let hf = h as f32;
                let a = ((PI * hf * pluck_pos).sin().abs() + 0.22) / hf.powf(0.88);
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::PluckGuitar | WaveCategory::Woodwind => {
            let n = loop_len_32;
            let mut out = vec![0.0f32; n];
            let cycles = 32.0f64;
            let max_h = cap_harmonics(
                if cat == WaveCategory::PluckGuitar {
                    13
                } else {
                    6
                },
                mip_tier,
            );
            for h in 1..=max_h {
                let hf = h as f32;
                let a = if cat == WaveCategory::Woodwind && (h & 1) == 0 {
                    0.22 / hf
                } else {
                    1.0 / hf.powf(1.18)
                };
                let w = std::f64::consts::TAU * cycles * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::Bell | WaveCategory::Crystal | WaveCategory::MalletPerc => {
            // Shimmering crystalline FM/bell overtones (exact integer cycles -> click-free loop!)
            let n = loop_len_128;
            let mut out = vec![0.0f32; n];
            let partials: &[(f64, f32)] = if cat == WaveCategory::Crystal {
                &[
                    (128.0, 0.90),
                    (256.0, 0.52),
                    (384.0, 0.38),
                    (640.0, 0.28),
                    (896.0, 0.18),
                ]
            } else {
                &[
                    (128.0, 1.00),
                    (256.0, 0.40),
                    (354.0, 0.42),
                    (512.0, 0.24),
                    (692.0, 0.20),
                ]
            };
            let max_cyc = 128.0 * (cap_harmonics(12, mip_tier) as f64);
            for &(cyc, a) in partials {
                if cyc > max_cyc {
                    continue;
                }
                let w = std::f64::consts::TAU * cyc / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            (out, true)
        }
        WaveCategory::HighHarmonicShimmer => {
            return (generate_high_harmonics(idx, mip_tier), true);
        }
        WaveCategory::SpectralModalLoop => {
            // Smooth spectral/modal breath loops (#358 Enhancer, #359 Tabla Spect., #360 Cave Spect.)
            // 128-cycle (0.49s) with 1024-sample crossfade -> zero loop flutter, zero harsh ringing!
            let n = loop_len_128;
            let mut out = vec![0.0f32; n];
            if idx == 357 {
                add_shaped_noise(&mut out, &ENHANCER_NOISE_BANDS, 250.0, &mut rng);
            } else {
                let (modes, a_lp, a_hp, air_gain): (&[(f64, f32)], f32, f32, f32) = match idx {
                    // #359 Tabla Spect. Noise Loop: resonant tabla body + skin air (PowerK5K!). The recording
                    // of PowerK5K has little of its fundamental and more above the fourth harmonic.
                    358 => (
                        &[
                            (128.0, 0.40),
                            (256.0, 0.30),
                            (384.0, 0.32),
                            (306.0, 0.22),
                            (512.0, 0.25),
                            (640.0, 0.15),
                            (768.0, 0.10),
                            (1024.0, 0.05),
                        ],
                        0.14,
                        0.04,
                        0.24,
                    ),
                    // #360 Cave Spect. Noise Loop: noise only. The Frogs recording has a noise floor under
                    // its notes but no steady tone.
                    _ => (&[], 0.10, 0.025, 0.32),
                };
                for &(cyc, a) in modes {
                    let w = std::f64::consts::TAU * cyc / (n as f64);
                    let ph = (rng.next_f32() as f64) * std::f64::consts::PI;
                    add_sine(&mut out, a, w, ph);
                }
                let xfade = 1024usize;
                let mut air = vec![0.0f32; n + xfade];
                let (mut lp1, mut lp2, mut hp) = (0.0f32, 0.0f32, 0.0f32);
                for x in &mut air {
                    let r = rng.next_f32();
                    lp1 += (r - lp1) * a_lp;
                    lp2 += (lp1 - lp2) * a_lp;
                    hp += (lp2 - hp) * a_hp;
                    *x = (lp2 - hp) * air_gain;
                }
                for i in 0..n {
                    out[i] += air[i];
                }
                for i in 0..xfade {
                    let f = (i as f32) / (xfade as f32);
                    out[i] += (air[n + i] - air[i]) * (1.0 - f);
                }
            }
            (out, true)
        }
        WaveCategory::BreathAirLoop => {
            // Instrument-tailored spectral breath/chiff/bow/motor noise residuals (#350..#357, #214 BrthNoiz)!
            // On the real K5000, these are sculpted air/friction residuals layered with ADD sources
            // (used in EvilNoiz, SciFi, ScrmNoyz, BladeRun, Boreal, CalZone, GlassPad, Breath).
            // Sculpted bandpassed air leads with a subtle (-10 dB) ghostly tonal core; 128-cycle + 1024-sample xfade.
            let n = loop_len_128;
            let mut out = vec![0.0f32; n];
            let (harms, a_lp, a_hp, air_gain): (&[(usize, f32)], f32, f32, f32) = match idx {
                // #350 Organ Noise Loop (EvilNoiz, CalZone, GlassPad, BritLite): blower air + faint drawbar whisper
                349 => (&[(1, 0.14), (2, 0.09), (3, 0.06)], 0.20, 0.06, 0.95),
                // #351 Violin Noise Loop (SciFi, ScrmNoyz, BladeRun, Celleadd): silky rosin bow noise + soft string body
                350 => (&[(1, 0.12), (2, 0.10), (3, 0.07)], 0.28, 0.10, 0.95),
                // #352 Crystal Noise Loop (KitaroLd, Micron): airy high-band shimmer + delicate glassy partials
                351 => (&[(2, 0.14), (4, 0.12), (6, 0.08)], 0.36, 0.16, 0.95),
                // #353 Sax Breath Loop (SciFi, Ancient, BladeRun): warm mid-band breathy sax reed air
                352 => (&[(1, 0.14), (2, 0.09), (3, 0.07)], 0.21, 0.07, 0.95),
                // #354 Panflute Noise Loop (Boreal, Breath): classic hollow flute chiff air + gentle odd whisper
                353 => (&[(1, 0.18), (3, 0.08)], 0.24, 0.08, 0.95),
                // #355 Pipe Noise Loop (@Vocodor, DaMachin): smooth hollow tube wind + faint pipe fundamental
                354 => (&[(1, 0.16), (2, 0.06)], 0.17, 0.05, 0.95),
                // #356 Saw Noise Loop (NoyxHit1): bright raspy filtered saw-chiff noise
                355 => (
                    &[(1, 0.16), (2, 0.12), (3, 0.09), (4, 0.06)],
                    0.34,
                    0.09,
                    0.95,
                ),
                // #357 Gorgo Noise Loop (NoyxHit1) & #214 BrthNoiz: dark guttural formant breath
                _ => (&[(1, 0.15), (2, 0.11), (3, 0.08)], 0.14, 0.04, 0.95),
            };
            for &(h, a) in harms {
                let w = std::f64::consts::TAU * 128.0 * (h as f64) / (n as f64);
                add_sine(&mut out, a, w, 0.0);
            }
            let xfade = 1024usize;
            let mut air = vec![0.0f32; n + xfade];
            let (mut lp1, mut lp2, mut hp) = (0.0f32, 0.0f32, 0.0f32);
            for x in &mut air {
                let r = rng.next_f32();
                lp1 += (r - lp1) * a_lp;
                lp2 += (lp1 - lp2) * a_lp;
                hp += (lp2 - hp) * a_hp;
                *x = (lp2 - hp) * air_gain;
            }
            for i in 0..n {
                out[i] += air[i];
            }
            for i in 0..xfade {
                let f = (i as f32) / (xfade as f32);
                out[i] += (air[n + i] - air[i]) * (1.0 - f);
            }
            (out, true)
        }
        WaveCategory::TonalAttack => {
            // Tailored crisp one-shot noise/instrument/synth attack transients (non-looped!)
            let n = oneshot_len;
            let mut out = vec![0.0f32; n];
            let mut lp = 0.0f32;
            let mut hp = 0.0f32;
            let mut hammer = [0.0f32; 2];
            let f0 = ROOT_C4_HZ;
            for (i, sample) in out.iter_mut().enumerate() {
                let t = (i as f32) / ROM_SAMPLE_RATE;
                let fade_end = if i + 128 > n {
                    ((n - i) as f32) / 128.0
                } else {
                    1.0
                };
                let r = rng.next_f32();
                let s = match idx {
                    // 341..348: Noise Attacks (Piano hammer, EP tine, Percus, Dist Gtr, Orch bow, Flanged, Saw, Zipper)
                    341..=348 => {
                        let a_lp = 0.18 + ((idx - 341) as f32) * 0.06;
                        lp += (r - lp) * a_lp;
                        hp += (lp - hp) * 0.06;
                        let env = (-t * if idx == 348 { 22.0 } else { 38.0 }).exp();
                        let mod_z = if idx == 348 {
                            0.55 + 0.45 * (TAU * 42.0 * t).sin() // Zipper ratchet
                        } else if idx == 346 {
                            0.65 + 0.35 * (TAU * 14.0 * t).sin() // Flanged sweep
                        } else {
                            1.0
                        };
                        let thump = (TAU * f0 * t).sin() * (-t * 55.0).exp() * 0.35;
                        // The piano hammer has almost no treble: in the Fantapol recording it is
                        // 27 dB below plain filtered noise from 7 kHz up.
                        let noise = if idx == 341 {
                            hammer[0] += (lp - hp - hammer[0]) * 0.35;
                            hammer[1] += (hammer[0] - hammer[1]) * 0.35;
                            hammer[1]
                        } else {
                            lp - hp
                        };
                        (noise * 1.4 * env * mod_z) + thump
                    }
                    // 366: Org Key Click — ultra-short 18 ms Hammond percussion click!
                    366 => {
                        lp += (r - lp) * 0.45;
                        hp += (lp - hp) * 0.18;
                        let env = (-t * 140.0).exp();
                        ((TAU * f0 * 3.0 * t).sin() * 0.6 + (lp - hp) * 0.8) * env
                    }
                    // 376..382: Doo / Brass / Horn / Flute / Sax breathy onset attacks
                    376..=382 => {
                        lp += (r - lp) * 0.24;
                        hp += (lp - hp) * 0.08;
                        let env_t = (-t * 24.0).exp();
                        let env_b = (-t * 34.0).exp();
                        let tone = if idx == 381 {
                            (TAU * f0 * t).sin() + 0.25 * (TAU * f0 * 3.0 * t).sin()
                        // Flute chiff
                        } else {
                            (TAU * f0 * t).sin()
                                + 0.55 * (TAU * f0 * 2.0 * t).sin()
                                + 0.32 * (TAU * f0 * 3.0 * t).sin()
                        };
                        tone * env_t * 0.65 + (lp - hp) * env_b * 0.75
                    }
                    // 384..387: Voltage / BBDigi / BBDX / BBBlip — crisp FM/digital synth blip transients
                    384..=387 => {
                        let env = (-t * 44.0).exp();
                        let fm = (TAU * f0 * (3.0 + (idx - 384) as f32) * t).sin()
                            * 1.8
                            * (-t * 60.0).exp();
                        (TAU * f0 * t + fm).sin() * env
                    }
                    // 388..389: Techno Hit / Techno Attack — punchy fifth+octave synth chord stab
                    388..=389 => {
                        let env = (-t * 16.0).exp();
                        let tone = (TAU * f0 * t).sin()
                            + 0.70 * (TAU * f0 * 1.5 * t).sin()
                            + 0.55 * (TAU * f0 * 2.0 * t).sin()
                            + 0.35 * (TAU * f0 * 3.0 * t).sin();
                        lp += (r - lp) * 0.30;
                        tone * env * 0.82 + lp * (-t * 65.0).exp() * 0.22
                    }
                    // 363..365: Glocken / Vibe / Marimba mallet attacks
                    363..=365 => {
                        let env = (-t * 30.0).exp();
                        let m = if idx == 365 { 4.0 } else { 2.76 };
                        ((TAU * f0 * t).sin() + 0.45 * (TAU * f0 * m * t).sin()) * env
                    }
                    // Other pitched instrument pluck/bow/hammer attacks (Clavi, Digi EP, Guitars, Strings, X-Piano)
                    _ => {
                        let env_tone = (-t * 28.0).exp();
                        let env_click = (-t * 72.0).exp();
                        let h2 = 2.0 + (variant % 3.0);
                        let tone = (TAU * f0 * t).sin()
                            + 0.52 * (TAU * f0 * h2 * t).sin()
                            + 0.24 * (TAU * f0 * (h2 + 1.0) * t).sin();
                        lp += (r - lp) * 0.26;
                        tone * env_tone * 0.82 + lp * env_click * 0.28
                    }
                };
                *sample = s * fade_end;
            }
            (out, false)
        }
        WaveCategory::PercAttack => {
            // Tailored crisp one-shot drum / metallic / bell / glass / noise attacks (#425..#453)!
            let n = oneshot_len;
            let mut out = vec![0.0f32; n];
            let mut lp = 0.0f32;
            let mut hp = 0.0f32;
            let mut ph = 0.0f32;
            for (i, sample) in out.iter_mut().enumerate() {
                let t = (i as f32) / ROM_SAMPLE_RATE;
                let fade_end = if i + 128 > n {
                    ((n - i) as f32) / 128.0
                } else {
                    1.0
                };
                let r = rng.next_f32();
                let s = match idx {
                    // 424..425: BD Attack, Ana Kick — tight punchy analog kick (190 Hz -> 48 Hz)
                    424..=425 | 34..=35 => {
                        let f = 48.0 + 145.0 * (-t * 42.0).exp();
                        ph += TAU * f / ROM_SAMPLE_RATE;
                        let env = (-t * 18.0).exp();
                        let click = r * (-t * 180.0).exp() * 0.25;
                        ph.sin() * env * 0.95 + click
                    }
                    // 426..428: SD Attack, Tiny SD, Ana SD — snappy snare body + wire burst
                    426..=428 => {
                        let f = 175.0 + 90.0 * (-t * 55.0).exp();
                        ph += TAU * f / ROM_SAMPLE_RATE;
                        lp += (r - lp) * 0.52;
                        hp += (lp - hp) * 0.14;
                        ph.sin() * (-t * 32.0).exp() * 0.55 + (lp - hp) * (-t * 28.0).exp() * 0.95
                    }
                    // 429, 431, 438: Ana HHO, Ride Cup, Tambourine — bright metallic cymbal/hat shimmer (NO low sine!)
                    429 | 431 | 438 => {
                        hp += (r - hp) * 0.35;
                        let hi_noise = r - hp;
                        let decay = if idx == 431 { 18.0 } else { 26.0 };
                        let metal = (TAU * 3140.0 * t).sin() * 0.25
                            + (TAU * 4680.0 * t).sin() * 0.22
                            + (TAU * 6290.0 * t).sin() * 0.18;
                        (hi_noise * 0.72 + metal) * (-t * decay).exp()
                    }
                    // 432, 435, 439..441, 449..450: Cowbell, Agogo, JingleBell, BellTree, WindowChime, Glass, Metal
                    432 | 435 | 439..=441 | 449..=450 => {
                        let f1 = match idx {
                            432 => 545.0,  // Cowbell
                            435 => 780.0,  // Agogo
                            449 => 1560.0, // Glass Attack
                            450 => 1120.0, // Metal Attack
                            _ => 1880.0,   // JingleBell / BellTree / WindowChime
                        };
                        let env = (-t * if idx == 432 || idx == 435 { 26.0 } else { 19.0 }).exp();
                        let chime = (TAU * f1 * t).sin()
                            + 0.65 * (TAU * f1 * 1.48 * t).sin()
                            + 0.42 * (TAU * f1 * 2.34 * t).sin()
                            + 0.24 * (TAU * f1 * 3.17 * t).sin();
                        chime * env * 0.48
                    }
                    // 436..437: Castanet, Claves — tight resonant wood click
                    436..=437 => {
                        let f = if idx == 436 { 1450.0 } else { 2250.0 };
                        ((TAU * f * t).sin() + 0.4 * (TAU * f * 1.62 * t).sin()) * (-t * 68.0).exp()
                    }
                    // 442, 446..448: AtariGame, Voice Ou, HighQ, Super Q — classic synth zap / resonant Q sweep
                    442 | 446..=448 => {
                        let f = 220.0 + 1800.0 * (-t * 36.0).exp();
                        ph += TAU * f / ROM_SAMPLE_RATE;
                        ph.sin() * (-t * 24.0).exp()
                    }
                    // 451..452: Noise Attack, Pop Attack — crisp broadband burst / short pop transient
                    451..=452 => {
                        lp += (r - lp) * if idx == 451 { 0.62 } else { 0.35 };
                        let decay = if idx == 451 { 34.0 } else { 95.0 };
                        lp * (-t * decay).exp()
                    }
                    // 430, 433..434, 443..445 & kit slots: Tom / Conga / Rama / Udo / TablaNa tuned skin drum
                    _ => {
                        let base_f = 135.0 + (variant % 4.0) * 52.0;
                        let f = base_f * (1.0 + 0.75 * (-t * 48.0).exp());
                        ph += TAU * f / ROM_SAMPLE_RATE;
                        lp += (r - lp) * 0.28;
                        ph.sin() * (-t * 24.0).exp() * 0.80 + lp * (-t * 60.0).exp() * 0.24
                    }
                };
                *sample = s * fade_end;
            }
            (out, false)
        }
        WaveCategory::OmnibusLoop => {
            // 8 genuinely distinct evolving electronic/rhythmic synth loops (#457..#464 Omnibus Loop 1..8)!
            // Used in ElectHvn (#459), Steel & Thumper (#464), Gate4_#1/#2/#4 (#461/#458), Cyber@FX (#463), Gruppen (#460).
            let n = loop_len_128;
            let mut out = vec![0.0f32; n];
            let max_h = cap_harmonics(10, mip_tier);
            let (partials, beats, mod_depth): (&[(f64, f32)], f32, f32) = match idx {
                // Omnibus 1 (#457): bright rhythmic fifth arpeggio pulse
                456 => (
                    &[(128.0, 0.85), (192.0, 0.58), (256.0, 0.45), (384.0, 0.30)],
                    4.0,
                    0.48,
                ),
                // Omnibus 2 (#458, Gate4_#4): punchy gated octave-chord pulse
                457 => (
                    &[
                        (128.0, 0.90),
                        (256.0, 0.65),
                        (384.0, 0.42),
                        (512.0, 0.32),
                        (640.0, 0.22),
                    ],
                    4.0,
                    0.58,
                ),
                // Omnibus 3 (#459, ElectHvn): ethereal shimmering bell-pad texture
                458 => (
                    &[
                        (128.0, 0.72),
                        (256.0, 0.48),
                        (384.0, 0.42),
                        (512.0, 0.32),
                        (768.0, 0.22),
                    ],
                    2.0,
                    0.30,
                ),
                // Omnibus 4 (#460, Gruppen): metallic FM-clang rhythmic sequence
                459 => (
                    &[
                        (128.0, 0.80),
                        (180.0, 0.52),
                        (256.0, 0.40),
                        (360.0, 0.32),
                        (512.0, 0.20),
                    ],
                    3.0,
                    0.52,
                ),
                // Omnibus 5 (#461, Gate4_#1/#2): syncopated harmonic synth gate
                460 => (
                    &[
                        (128.0, 0.88),
                        (192.0, 0.55),
                        (320.0, 0.44),
                        (448.0, 0.28),
                        (512.0, 0.22),
                    ],
                    3.0,
                    0.56,
                ),
                // Omnibus 6 (#462): sweeping hollow odd-harmonic pulse
                461 => (
                    &[(128.0, 0.90), (384.0, 0.55), (640.0, 0.34), (896.0, 0.18)],
                    2.0,
                    0.45,
                ),
                // Omnibus 7 (#463, Cyber@FX): sci-fi crystalline FM pulse
                462 => (
                    &[
                        (128.0, 0.75),
                        (256.0, 0.48),
                        (354.0, 0.44),
                        (512.0, 0.30),
                        (692.0, 0.22),
                    ],
                    4.0,
                    0.50,
                ),
                _ => unreachable!("Omnibus Loops 4 and 8 have their own generator"),
            };
            for (pi, &(cyc, a)) in partials.iter().take(max_h).enumerate() {
                let w = std::f64::consts::TAU * cyc / (n as f64);
                add_sine(&mut out, a, w, (pi as f64) * 0.55 + (variant as f64) * 0.4);
            }
            for (i, x) in out.iter_mut().enumerate() {
                let t = (i as f32) / (n as f32);
                let pulse = (1.0 - mod_depth) + mod_depth * (0.5 + 0.5 * (TAU * beats * t).sin());
                *x *= pulse;
            }
            (out, true)
        }
        WaveCategory::FxNoiseLoop => {
            // Tailored smooth crossfaded FX noise loops (#361 White Noise, #454 Crash, #455 Burner, #456 Jet Engine)
            let n = loop_len_128;
            let xfade = 1024usize;
            let mut raw = vec![0.0f32; n + xfade];
            let (mut lp, mut hp) = (0.0f32, 0.0f32);
            let (alpha_lp, alpha_hp) = match idx {
                360 => (0.68f32, 0.015f32), // #361 White Noise Loop: crisp flat broadband white noise
                453 => (0.78f32, 0.32f32),  // #454 Crash Loop: shimmering high-shelf cymbal air
                454 => (0.20f32, 0.02f32),  // #455 Burner Loop: warm roaring low-mid flame rumble
                455 => (0.36f32, 0.04f32),  // #456 Jet Engine Loop: broadband turbine whoosh
                _ => {
                    let a = 0.16 + (variant / 8.0) * 0.24;
                    (a, a * 0.25)
                }
            };
            for x in &mut raw {
                let r = rng.next_f32();
                lp += (r - lp) * alpha_lp;
                hp += (lp - hp) * alpha_hp;
                *x = lp - hp;
            }
            let mut out = vec![0.0f32; n];
            out.copy_from_slice(&raw[..n]);
            for i in 0..xfade {
                let f = (i as f32) / (xfade as f32);
                out[i] = out[i] * f + raw[n + i] * (1.0 - f);
            }
            (out, true)
        }
    };

    // Normalize cleanly to category's target peak so PCM sits seamlessly with K018-FP additive voices
    let mut pk = 0.0f32;
    for &s in &buf {
        pk = pk.max(s.abs());
    }
    let target_pk = cat.target_peak();
    let mut gain = if pk > 1e-6 { target_pk / pk } else { 1.0 };
    if colour != [0; COLOUR_BANDS.len()] {
        colour_wave(&mut buf, &colour, looped);
        let peak = buf.iter().fold(1e-6f32, |pk, s| pk.max(s.abs()));
        gain = gain.min(0.99 / peak);
    }
    let pcm: Vec<i16> = buf
        .drain(..)
        .map(|s| (s * gain * 32767.0).clamp(-32767.0, 32767.0).round() as i16)
        .collect();
    if idx == TECHNO_HIT {
        return (with_noise_tail(&pcm, idx as u64), looped);
    }
    (pcm, looped)
}

/// Decoded, mono-downmixed, 44.1 kHz-resampled user WAV ready for K015-FP PCM ROM compilation.
#[derive(Debug, Clone)]
pub struct DecodedWav {
    /// Mono float samples at 44,100 Hz (in roughly `-1.0..1.0`, full length before 65,535-sample ROM cap).
    pub samples_f32: Vec<f32>,
    /// Original WAV sample rate in Hz.
    pub orig_sample_rate: u32,
    /// Original bit depth (8, 16, 24, 32, or 64).
    pub orig_bits: u16,
    /// True if a RIFF `smpl` chunk declared at least one valid loop region.
    pub smpl_has_loop: bool,
    /// True if the 44.1 kHz sample exceeds K015-FP's 16-bit hardware limit (65,535 samples / ~1.486 s).
    pub truncated: bool,
}

#[inline]
fn hermite_f32(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

/// Zero-phase (forward + backward) 1-pole lowpass filter for clean anti-aliasing before downsampling
/// or generating K015-FP upper-octave mip-map tiers.
fn lowpass_zero_phase(buf: &mut [f32], cutoff_hz: f32, sr: f32) {
    if buf.len() < 4 || cutoff_hz >= sr * 0.45 {
        return;
    }
    let a = (TAU * cutoff_hz / sr).clamp(0.01, 0.92);
    let mut y = buf[0];
    for s in buf.iter_mut() {
        y += (*s - y) * a;
        *s = y;
    }
    let mut y2 = buf[buf.len() - 1];
    for s in buf.iter_mut().rev() {
        y2 += (*s - y2) * a;
        *s = y2;
    }
}

/// Resample mono `f32` audio from `src_sr` Hz to `dst_sr` Hz using anti-aliased cubic-Hermite interpolation.
fn resample_mono_f32(src: &[f32], src_sr: u32, dst_sr: u32) -> Vec<f32> {
    if src.is_empty() || src_sr == 0 || src_sr == dst_sr {
        return src.to_vec();
    }
    let mut filtered = src.to_vec();
    if src_sr > dst_sr {
        // Anti-alias below destination Nyquist (~0.42 * dst_sr) before decimation
        lowpass_zero_phase(&mut filtered, (dst_sr as f32) * 0.42, src_sr as f32);
    }
    let ratio = (src_sr as f64) / (dst_sr as f64);
    let out_len = (((filtered.len() as f64) / ratio).round() as usize).max(1);
    let last = filtered.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx = (pos.floor() as usize).min(last);
        let t = (pos - idx as f64) as f32;
        let y0 = filtered[idx.saturating_sub(1)];
        let y1 = filtered[idx];
        let y2 = filtered[(idx + 1).min(last)];
        let y3 = filtered[(idx + 2).min(last)];
        out.push(hermite_f32(y0, y1, y2, y3, t));
    }
    out
}

/// Zero-dependency WAV decoder supporting 8/16/24/32-bit PCM, 32/64-bit IEEE float, and
/// `WAVE_FORMAT_EXTENSIBLE` (`0xFFFE`), with mono downmix, RIFF `smpl` loop detection,
/// and anti-aliased resampling to 44,100 Hz.
pub fn decode_wav_to_mono_44k(bytes: &[u8]) -> Result<DecodedWav, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Not a valid RIFF/WAVE file".into());
    }
    let mut fmt_tag = 0u16;
    let mut channels = 1u16;
    let mut sample_rate = 44_100u32;
    let mut bits = 16u16;
    let mut smpl_has_loop = false;
    let mut data_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let sz = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body_start = pos + 8;
        let body_end = (body_start.saturating_add(sz)).min(bytes.len());
        if id == b"fmt " && body_end >= body_start + 16 {
            let raw_tag = u16::from_le_bytes([bytes[body_start], bytes[body_start + 1]]);
            channels = u16::from_le_bytes([bytes[body_start + 2], bytes[body_start + 3]]).max(1);
            sample_rate = u32::from_le_bytes([
                bytes[body_start + 4],
                bytes[body_start + 5],
                bytes[body_start + 6],
                bytes[body_start + 7],
            ]);
            bits = u16::from_le_bytes([bytes[body_start + 14], bytes[body_start + 15]]);
            if raw_tag == 0xFFFE && body_end >= body_start + 40 {
                // WAVE_FORMAT_EXTENSIBLE: SubFormat GUID starts at offset 24 (first 2 bytes = base tag)
                fmt_tag = u16::from_le_bytes([bytes[body_start + 24], bytes[body_start + 25]]);
            } else {
                fmt_tag = raw_tag;
            }
        } else if id == b"smpl" && body_end >= body_start + 36 {
            let num_loops = u32::from_le_bytes([
                bytes[body_start + 28],
                bytes[body_start + 29],
                bytes[body_start + 30],
                bytes[body_start + 31],
            ]);
            if num_loops > 0 && body_end >= body_start + 36 + 24 {
                let lp_start = u32::from_le_bytes([
                    bytes[body_start + 44],
                    bytes[body_start + 45],
                    bytes[body_start + 46],
                    bytes[body_start + 47],
                ]);
                let lp_end = u32::from_le_bytes([
                    bytes[body_start + 48],
                    bytes[body_start + 49],
                    bytes[body_start + 50],
                    bytes[body_start + 51],
                ]);
                if lp_end > lp_start {
                    smpl_has_loop = true;
                }
            }
        } else if id == b"data" {
            data_slice = Some(&bytes[body_start..body_end]);
        }
        pos = body_end + (sz & 1);
    }

    if !(4_000..=384_000).contains(&sample_rate) {
        return Err(format!("Unsupported WAV sample rate: {sample_rate} Hz"));
    }
    let bytes_per_sample = match (fmt_tag, bits) {
        (1, 8) => 1usize,
        (1, 16) => 2usize,
        (1, 24) => 3usize,
        (1, 32) => 4usize,
        (3, 32) => 4usize,
        (3, 64) => 8usize,
        _ => {
            return Err(format!(
                "Unsupported WAV format (tag=0x{fmt_tag:04X}, {bits}-bit); expected 8/16/24/32-bit PCM or 32/64-bit float"
            ));
        }
    };
    let data = data_slice.ok_or_else(|| "WAV file has no 'data' chunk".to_string())?;
    let ch = channels as usize;
    let frame_bytes = ch * bytes_per_sample;
    if frame_bytes == 0 {
        return Err("Invalid WAV channel count".into());
    }
    let total_frames = data.len() / frame_bytes;
    if total_frames == 0 {
        return Err("WAV file contains zero audio frames".into());
    }

    // Cap raw read to ~12 seconds to stay fast & bounded even if someone drops a 5-minute track
    let max_in_frames = ((sample_rate as usize) * 12).min(total_frames);
    let mut mono = Vec::with_capacity(max_in_frames);
    let inv_ch = 1.0f32 / (ch as f32);

    for frame in data.chunks_exact(frame_bytes).take(max_in_frames) {
        let mut sum = 0.0f32;
        for c in 0..ch {
            let o = c * bytes_per_sample;
            let s = match (fmt_tag, bits) {
                (1, 8) => ((frame[o] as f32) - 128.0) * (1.0 / 128.0),
                (1, 16) => i16::from_le_bytes([frame[o], frame[o + 1]]) as f32 * (1.0 / 32768.0),
                (1, 24) => {
                    let sign_ext = if (frame[o + 2] & 0x80) != 0 {
                        0xFF
                    } else {
                        0x00
                    };
                    let v = i32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], sign_ext]);
                    (v as f32) * (1.0 / 8_388_608.0)
                }
                (1, 32) => {
                    let v =
                        i32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]]);
                    (v as f32) * (1.0 / 2_147_483_648.0)
                }
                (3, 32) => {
                    let v =
                        f32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]]);
                    if v.is_finite() {
                        v
                    } else {
                        0.0
                    }
                }
                (3, 64) => {
                    let v = f64::from_le_bytes([
                        frame[o],
                        frame[o + 1],
                        frame[o + 2],
                        frame[o + 3],
                        frame[o + 4],
                        frame[o + 5],
                        frame[o + 6],
                        frame[o + 7],
                    ]);
                    if v.is_finite() {
                        v as f32
                    } else {
                        0.0
                    }
                }
                _ => 0.0,
            };
            sum += s;
        }
        mono.push(sum * inv_ch);
    }

    let resampled = resample_mono_f32(&mono, sample_rate, ROM_SAMPLE_RATE as u32);
    let truncated = resampled.len() > 65_535 || total_frames > max_in_frames;

    Ok(DecodedWav {
        samples_f32: resampled,
        orig_sample_rate: sample_rate,
        orig_bits: bits,
        smpl_has_loop,
        truncated,
    })
}

/// Convert normalized `f32` samples to 16-bit PCM matched to `target_peak` (so custom WAVs sit at
/// the same headroom as built-in CC0 & K018-FP voices, without over-amplifying quiet tails).
fn normalize_f32_to_i16(samples: &[f32], target_peak: f32) -> Vec<i16> {
    let take = samples.len().min(65_535);
    let mut pk = 0.0f32;
    for &s in &samples[..take] {
        pk = pk.max(s.abs());
    }
    let gain = if pk > 1e-5 {
        (target_peak / pk).min(4.0)
    } else {
        1.0
    };
    samples[..take]
        .iter()
        .map(|&s| (s * gain * 32767.0).clamp(-32767.0, 32767.0).round() as i16)
        .collect()
}

/// Generate a bandlimited lower-Nyquist mip-map tier from a custom WAV (`cutoff_hz` at 44.1 kHz).
fn bandlimit_custom_tier(base_f32: &[f32], cutoff_hz: f32, target_peak: f32) -> Vec<i16> {
    let take = base_f32.len().min(65_535);
    let mut buf = base_f32[..take].to_vec();
    lowpass_zero_phase(&mut buf, cutoff_hz, ROM_SAMPLE_RATE);
    normalize_f32_to_i16(&buf, target_peak)
}

/// Compute downsampled min/max preview peaks (`-1.0..1.0`) for a built-in CC0 waveform slot (`0..463`).
pub fn cc0_wave_preview_peaks(wave_id: usize, n_bins: usize) -> Vec<(f32, f32)> {
    if n_bins == 0 {
        return Vec::new();
    }
    let w = wave_id.min(NUM_PCM_WAVES - 1);
    let cat = category_for_wave(w);
    let (pcm, _looped) = generate_cc0_wave(w, cat, 0);
    if pcm.is_empty() {
        return vec![(0.0, 0.0); n_bins];
    }
    // Show first ~1,200 samples for cyclic loops (clearly reveals the harmonic waveshape) or full attack transient
    let show_len = if cat.default_looped() {
        pcm.len().min(1024)
    } else {
        pcm.len()
    };
    let mut pk = 1.0f32;
    for &s in &pcm[..show_len] {
        pk = pk.max((s as f32).abs());
    }
    let inv = 0.88 / pk;
    let mut peaks = Vec::with_capacity(n_bins);
    for b in 0..n_bins {
        let f0 = b * show_len / n_bins;
        let f1 = ((b + 1) * show_len / n_bins).max(f0 + 1).min(show_len);
        let mut lo = 1.0f32;
        let mut hi = -1.0f32;
        for &s in &pcm[f0..f1] {
            let v = (s as f32) * inv;
            lo = lo.min(v);
            hi = hi.max(v);
        }
        peaks.push((lo.min(0.0), hi.max(0.0)));
    }
    peaks
}

/// Scan `dir` for user custom WAV files named `<wave_id>.wav` or `<wave_id>_*.wav` (e.g. `012.wav`, `396_MyStrings.wav`).
fn scan_custom_wavs(dir: &Path) -> BTreeMap<usize, PathBuf> {
    let mut map = BTreeMap::new();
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

#[inline]
fn write_sample_header(
    boot_rom: &mut [u8],
    table_va: u32,
    slot_zero_based: usize,
    start_sample: u32,
    len_u16: u16,
    looped: bool,
) {
    let hdr_off = (table_va - BOOT_ROM_BASE) as usize + slot_zero_based * 8;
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

/// The measured loops take longest to make, so each has its own thread beside the builder.
struct MeasuredLoops(HashMap<usize, JoinHandle<Option<Vec<i16>>>>);

impl MeasuredLoops {
    fn start() -> Self {
        let spawn = |w| (w, thread::spawn(move || measured_loop(w)));
        Self(MEASURED_LOOPS.into_iter().map(spawn).collect())
    }

    /// Waits for the loop of slot `w`. Each loop can be taken once.
    fn take(&mut self, w: usize) -> Option<Vec<i16>> {
        let wave = self.0.remove(&w)?.join();
        wave.expect("measured loops are made from constant tables")
    }
}

/// Moves the root of a sample (1-indexed id) up from C4.
fn raise_sample_root(boot_rom: &mut [u8], sample_id: u16, semitones: f32) {
    let c4 = u16::from_be_bytes([DEFAULT_ROOT_COARSE, DEFAULT_ROOT_FINE]);
    let root = c4.wrapping_add_signed((semitones * 256.0).round() as i16);
    let hdr = (SAMPLE_HDR_TABLE_VA - BOOT_ROM_BASE) as usize + (usize::from(sample_id) - 1) * 8;
    boot_rom[hdr + 6..hdr + 8].copy_from_slice(&root.to_be_bytes());
}

#[inline]
fn write_zone_entry(boot_rom: &mut [u8], off: usize, sample_id: u16) {
    boot_rom[off] = (sample_id >> 8) as u8;
    boot_rom[off + 1] = (sample_id & 0xFF) as u8;
    for b in &mut boot_rom[off + 2..off + 13] {
        *b = 0x80; // Neutral per-zone tuning/level offsets (STMATE.SYS 0x112718..0x112726)
    }
}

/// Build a complete, 100% hardware-compatible CC0 K5000W `boot_rom.bin` + `pcm_rom.bin` pair.
/// Reads the exact 718 Boot ROM pointer addresses straight from `firmware` (`STMATE.SYS` @ `0x0017B3F8`),
/// and writes authentic single-zone (`split_mode=0`), 7-zone octave-mip-mapped (`split_mode=1`) and
/// 14-zone half-octave (`split_mode=2`) hardware descriptors into `boot_rom.bin`.
pub fn build_cc0_rom(firmware: &[u8], custom_wav_dir: Option<&Path>) -> BuiltRomSet {
    let custom_map = custom_wav_dir.map(scan_custom_wavs).unwrap_or_default();
    let no_overrides = BTreeMap::new();
    build_cc0_rom_with_slots(firmware, &custom_map, &no_overrides)
}

/// Build a K5000W `boot_rom.bin` + `pcm_rom.bin` pair from explicit slot->WAV mappings and optional
/// per-slot loop overrides (`true` = looped, `false` = one-shot).
pub fn build_cc0_rom_with_slots(
    firmware: &[u8],
    custom_map: &BTreeMap<usize, PathBuf>,
    loop_overrides: &BTreeMap<usize, bool>,
) -> BuiltRomSet {
    assert!(
        firmware.len() >= WAVE_PTR_TABLE_FW_OFF + NUM_TOTAL_PTRS * 4,
        "Invalid STMATE.SYS firmware size"
    );

    // Read all 718 descriptor pointers from STMATE.SYS @ 0x0017B3F8 and compute exact available byte space per slot
    let mut all_ptrs = Vec::with_capacity(NUM_TOTAL_PTRS);
    let mut boot_ptrs = Vec::with_capacity(NUM_TOTAL_PTRS);
    for i in 0..NUM_TOTAL_PTRS {
        let ptr_off = WAVE_PTR_TABLE_FW_OFF + i * 4;
        let va = u32::from_be_bytes([
            firmware[ptr_off],
            firmware[ptr_off + 1],
            firmware[ptr_off + 2],
            firmware[ptr_off + 3],
        ]);
        all_ptrs.push(va);
        if (BOOT_ROM_BASE..SAMPLE_HDR_TABLE_VA).contains(&va) {
            boot_ptrs.push(va);
        }
    }
    boot_ptrs.sort_unstable();
    boot_ptrs.dedup();
    let mut slot_space: HashMap<u32, usize> = HashMap::with_capacity(boot_ptrs.len());
    for i in 0..boot_ptrs.len() {
        let va = boot_ptrs[i];
        let next_va = if i + 1 < boot_ptrs.len() {
            boot_ptrs[i + 1]
        } else {
            SAMPLE_HDR_TABLE_VA
        };
        slot_space.insert(va, (next_va - va) as usize);
    }

    let mut boot_rom = vec![0u8; BOOT_ROM_SIZE];
    let mut pcm_samples: Vec<i16> = Vec::with_capacity(6_000_000);
    let mut custom_wav_count = 0usize;
    let mut warnings: Vec<String> = Vec::new();
    let mut wave_spans: Vec<(u32, u16, bool)> = Vec::with_capacity(NUM_PCM_WAVES);

    // Extra sample header allocator for multi-zone bandlimited mip-maps (slots 464..1478, reserving 1182 & 1183 for Flash w397!)
    // Guard against K015-FP's 24-bit sample address limit (`0x00FF_FFFF` = 16,777,215 samples).
    const MAX_K015_SAMPLES: usize = 0x00FF_FFFF;
    let mut next_extra_slot: usize = NUM_PCM_WAVES;
    let mut rom_full_warned = false;
    let mut alloc_extra_slot = |pcm_samples: &mut Vec<i16>,
                                boot_rom: &mut [u8],
                                warnings: &mut Vec<String>,
                                rom_full_warned: &mut bool,
                                mut samples: Vec<i16>,
                                looped: bool|
     -> Option<u16> {
        while next_extra_slot == FLASH_W397_SAMPLE_LO - 1
            || next_extra_slot == FLASH_W397_SAMPLE_HI - 1
        {
            next_extra_slot += 1;
        }
        if next_extra_slot >= NUM_SAMPLE_HDRS {
            return None;
        }
        lengthen_tiny_sample(&mut samples, looped);
        let len_u16 = length_word(samples.len());
        let len = sample_len(len_u16);
        if pcm_samples.len().saturating_add(len) > MAX_K015_SAMPLES {
            if !*rom_full_warned {
                *rom_full_warned = true;
                warnings.push(
                    "PCM ROM reached K015-FP 24-bit limit (16.7M samples); skipping extra mip-map tiers"
                        .into(),
                );
            }
            return None;
        }
        let slot = next_extra_slot;
        next_extra_slot += 1;
        let start = pcm_samples.len() as u32;
        pcm_samples.extend_from_slice(&samples[..len]);
        write_sample_header(boot_rom, SAMPLE_HDR_TABLE_VA, slot, start, len_u16, looped);
        Some((slot + 1) as u16) // 1-indexed sample_id
    };

    let mut measured = MeasuredLoops::start();

    // 1. Populate all 464 PCM Waves (`0..463` == Kawai #1..#464)
    for (w, &desc_va) in all_ptrs.iter().enumerate().take(NUM_PCM_WAVES) {
        let cat = category_for_wave(w);
        let base_sample_id = (w + 1) as u16; // 1-indexed (STMATE.SYS 0x1123F6..0x112408)
                                             // CC0 waves that will get a 7-zone mip-map use the zone-3 (C4..B4) tier as their base
                                             // sample; single-zone waves keep the legacy compromise bandwidth.
        let desc_mip_capable = w >= 341
            && (BOOT_ROM_BASE..SAMPLE_HDR_TABLE_VA).contains(&desc_va)
            && slot_space.get(&desc_va).copied().unwrap_or(14) >= 92
            && ((desc_va - BOOT_ROM_BASE) as usize) + 92 <= BOOT_ROM_SIZE;
        let base_tier = if w == 397 {
            TIER_MMBASS
        } else if desc_mip_capable && cat.supports_mipmaps() || is_fitted_gm_wave(w) {
            TIER_BASE
        } else {
            TIER_SINGLE
        };

        let mut custom_f32: Option<Vec<f32>> = None;
        let (mut samples_lo, looped) = if let Some(path) = custom_map.get(&w) {
            match fs::read(path)
                .map_err(|e| format!("{e}"))
                .and_then(|b| decode_wav_to_mono_44k(&b))
            {
                Ok(decoded) => {
                    custom_wav_count += 1;
                    if decoded.truncated {
                        warnings.push(format!(
                            "Wave #{:03} truncated to 1.48s (K015-FP 65,535-sample limit)",
                            w + 1
                        ));
                    }
                    let is_loop = loop_overrides
                        .get(&w)
                        .copied()
                        .unwrap_or_else(|| decoded.smpl_has_loop || cat.default_looped());
                    let pcm_i16 = normalize_f32_to_i16(&decoded.samples_f32, cat.target_peak());
                    custom_f32 = Some(decoded.samples_f32);
                    (pcm_i16, is_loop)
                }
                Err(err) => {
                    warnings.push(format!("Wave #{:03} skipped ({err}) — using CC0", w + 1));
                    generate_cc0_wave(w, cat, base_tier)
                }
            }
        } else if let Some(wave) = (w != TAMBOURINE).then(|| measured.take(w)).flatten() {
            (wave, true)
        } else {
            generate_cc0_wave(w, cat, base_tier)
        };

        lengthen_tiny_sample(&mut samples_lo, looped);
        let len_lo = length_word(samples_lo.len());
        let (start_lo, actual_len_lo) =
            if pcm_samples.len().saturating_add(sample_len(len_lo)) <= MAX_K015_SAMPLES {
                let st = pcm_samples.len() as u32;
                pcm_samples.extend_from_slice(&samples_lo[..sample_len(len_lo)]);
                (st, len_lo)
            } else {
                if !rom_full_warned {
                    rom_full_warned = true;
                    warnings.push(
                    "PCM ROM reached K015-FP 24-bit limit (16.7M samples); reusing earlier span"
                        .into(),
                );
                }
                wave_spans
                    .first()
                    .map(|&(st, ln, _)| (st, ln))
                    .unwrap_or((0, 0))
            };
        wave_spans.push((start_lo, actual_len_lo, looped));
        write_sample_header(
            boot_rom.as_mut_slice(),
            SAMPLE_HDR_TABLE_VA,
            w,
            start_lo,
            actual_len_lo,
            looped,
        );

        if custom_f32.is_none() && w != TAMBOURINE {
            raise_sample_root(&mut boot_rom, base_sample_id, root_above_c4(w));
        }

        // Special case: wave[397] (#398 MMBass Loop) lives in Flash @ 0x0017D628 and references
        // 1-indexed sample_ids 1183 (zones 0..8) and 1184 (zones 9..13)!
        if w == 397 {
            write_sample_header(
                boot_rom.as_mut_slice(),
                SAMPLE_HDR_TABLE_VA,
                FLASH_W397_SAMPLE_LO - 1,
                start_lo,
                actual_len_lo,
                looped,
            );
            let (mut samples_hi, looped_hi) = if let Some(ref cf32) = custom_f32 {
                (
                    bandlimit_custom_tier(cf32, 5200.0, cat.target_peak()),
                    looped,
                )
            } else {
                generate_cc0_wave(w, cat, TIER_C5)
            };
            lengthen_tiny_sample(&mut samples_hi, looped_hi);
            let len_hi = length_word(samples_hi.len());
            let (start_hi, actual_len_hi) =
                if pcm_samples.len().saturating_add(sample_len(len_hi)) <= MAX_K015_SAMPLES {
                    let st = pcm_samples.len() as u32;
                    pcm_samples.extend_from_slice(&samples_hi[..sample_len(len_hi)]);
                    (st, len_hi)
                } else {
                    (start_lo, actual_len_lo)
                };
            write_sample_header(
                boot_rom.as_mut_slice(),
                SAMPLE_HDR_TABLE_VA,
                FLASH_W397_SAMPLE_HI - 1,
                start_hi,
                actual_len_hi,
                looped_hi,
            );
            continue;
        }

        if (BOOT_ROM_BASE..SAMPLE_HDR_TABLE_VA).contains(&desc_va) {
            let off = (desc_va - BOOT_ROM_BASE) as usize;
            let avail = slot_space.get(&desc_va).copied().unwrap_or(14);

            // Use genuine 7-zone octave-bandlimited hardware descriptors (`split_mode = 0x01`, 92 bytes)
            // for K5000 S/R/W multi-zone tonal waves (`w >= 341`, `avail >= 92`) — including looped
            // custom WAVs — so high-octave notes play alias-free through real K015-FP linear interp!
            let can_mipmap = w >= 341
                && avail >= 92
                && off + 92 <= boot_rom.len()
                && if custom_f32.is_some() {
                    looped
                } else {
                    cat.supports_mipmaps()
                };

            if can_mipmap {
                // Tier samples for zones 0..2 (low), 4 (C5), 5 (C6) and 6 (C7+); zone 3 uses the base.
                let tiers: [(Vec<i16>, bool); 4] = if let Some(ref cf32) = custom_f32 {
                    [
                        (samples_lo.clone(), looped),
                        (
                            bandlimit_custom_tier(cf32, 5200.0, cat.target_peak()),
                            looped,
                        ),
                        (
                            bandlimit_custom_tier(cf32, 2600.0, cat.target_peak()),
                            looped,
                        ),
                        (
                            bandlimit_custom_tier(cf32, 1300.0, cat.target_peak()),
                            looped,
                        ),
                    ]
                } else {
                    [
                        generate_cc0_wave(w, cat, TIER_LOW),
                        generate_cc0_wave(w, cat, TIER_C5),
                        generate_cc0_wave(w, cat, TIER_C6),
                        generate_cc0_wave(w, cat, TIER_C7),
                    ]
                };
                let mut ids = [base_sample_id; 4];
                let mut fallback = base_sample_id;
                for (i, (smp, lp)) in tiers.into_iter().enumerate() {
                    // Custom WAVs are already full-band: the low tier is the base sample itself.
                    if i == 0 && custom_f32.is_some() {
                        continue;
                    }
                    ids[i] = alloc_extra_slot(
                        &mut pcm_samples,
                        &mut boot_rom,
                        &mut warnings,
                        &mut rom_full_warned,
                        smp,
                        lp,
                    )
                    .unwrap_or(fallback);
                    if i > 0 {
                        fallback = ids[i];
                    }
                }
                let [low_id, mid_id, hi_id, top_id] = ids;

                // split_mode = 0x01 (STMATE.SYS 0x11231E..0x112344):
                //   zones 0..2 (..B3) -> low_id (full band), zone 3 (C4..B4) -> base,
                //   zone 4 (C5..B5) -> mid_id, zone 5 (C6..B6) -> hi_id, zone 6 (C7+) -> top_id
                boot_rom[off] = 0x01;
                let zone_ids = [
                    low_id,
                    low_id,
                    low_id,
                    base_sample_id,
                    mid_id,
                    hi_id,
                    top_id,
                ];
                for (z, &sid) in zone_ids.iter().enumerate() {
                    write_zone_entry(&mut boot_rom, off + 1 + z * 13, sid);
                }

                // split_mode = 0x02 (STMATE.SYS 0x112346..0x11236E): two zones an octave, the
                // sixth one F#3..B3
                if w == SQUARE_CYCLE && custom_f32.is_none() && avail >= 183 {
                    let (smp, lp) = generate_cc0_wave(w, cat, TIER_F3);
                    let own = alloc_extra_slot(
                        &mut pcm_samples,
                        &mut boot_rom,
                        &mut warnings,
                        &mut rom_full_warned,
                        smp,
                        lp,
                    );
                    boot_rom[off] = 0x02;
                    for z in 0..14 {
                        let sid = own.filter(|_| z == 5).unwrap_or(zone_ids[z / 2]);
                        write_zone_entry(&mut boot_rom, off + 1 + z * 13, sid);
                    }
                }
            } else if off + 14 <= boot_rom.len() {
                // Single-zone descriptor (`split_mode = 0x00`, 14 bytes)
                let own = Some(w)
                    .filter(|&w| w == TAMBOURINE && custom_f32.is_none())
                    .and_then(|w| measured.take(w))
                    .and_then(|samples| {
                        alloc_extra_slot(
                            &mut pcm_samples,
                            &mut boot_rom,
                            &mut warnings,
                            &mut rom_full_warned,
                            samples,
                            true,
                        )
                    });
                if let Some(id) = own {
                    raise_sample_root(&mut boot_rom, id, root_above_c4(w));
                }
                boot_rom[off] = 0x00;
                write_zone_entry(&mut boot_rom, off + 1, own.unwrap_or(base_sample_id));
            }
        }
    }

    // 2. Populate drum/kit expansion descriptors (`464..718`) safely with single-zone percussion hits
    for (w, &desc_va) in all_ptrs
        .iter()
        .enumerate()
        .take(NUM_TOTAL_PTRS)
        .skip(NUM_PCM_WAVES)
    {
        if (BOOT_ROM_BASE..SAMPLE_HDR_TABLE_VA).contains(&desc_va) {
            let off = (desc_va - BOOT_ROM_BASE) as usize;
            if off + 14 <= boot_rom.len() {
                let perc_id = (425 + ((w - NUM_PCM_WAVES) % 28)) as u16; // 1-indexed #425..#452
                boot_rom[off] = 0x00;
                write_zone_entry(&mut boot_rom, off + 1, perc_id);
            }
        }
    }

    // Fill any still-unused sample header slots (skipping already-allocated extra slots and 1183/1184)
    for s in next_extra_slot..NUM_SAMPLE_HDRS {
        if s == FLASH_W397_SAMPLE_LO - 1 || s == FLASH_W397_SAMPLE_HI - 1 {
            continue;
        }
        let (start_sample, len_u16, looped) = wave_spans[s % NUM_PCM_WAVES];
        write_sample_header(
            &mut boot_rom,
            SAMPLE_HDR_TABLE_VA,
            s,
            start_sample,
            len_u16,
            looped,
        );
    }

    // 3. Populate 224-slot Drum/Kit table at `0x000D5A9C` with CC0 percussion transients
    // Reuse already-packed percussion spans (`424..453`) when available so the 24-bit ROM budget is never exceeded.
    for k in 0..NUM_KIT_SAMPLES {
        let perc_idx = 424 + (k % 29);
        let (start_sample, len_u16, looped) = wave_spans[perc_idx];
        write_sample_header(
            &mut boot_rom,
            KIT_HDR_TABLE_VA,
            k,
            start_sample,
            len_u16,
            looped,
        );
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
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Level of harmonic `h` in a loop of `cycles` cycles.
    fn harmonic(pcm: &[i16], cycles: usize, h: usize) -> f64 {
        let w = std::f64::consts::TAU * (cycles * h) as f64 / pcm.len() as f64;
        let (re, im) = pcm
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(re, im), (n, &s)| {
                let (sin, cos) = (w * n as f64).sin_cos();
                (re + f64::from(s) * cos, im + f64::from(s) * sin)
            });
        2.0 * re.hypot(im) / pcm.len() as f64
    }

    #[test]
    fn low_peak_phases_keep_a_bright_wave_under_twice_its_rms() {
        let phases = low_peak_phases(&[1.0; 32]);
        let wave: Vec<f64> = (0..4096)
            .map(|i| {
                let turn = std::f64::consts::TAU * f64::from(i) / 4096.0;
                (1u8..)
                    .zip(&phases)
                    .map(|(h, phase)| (turn * f64::from(h) + phase).sin())
                    .sum()
            })
            .collect();
        let rms = (wave.iter().map(|s| s * s).sum::<f64>() / 4096.0).sqrt();
        let peak = wave.iter().fold(0.0f64, |pk, s| pk.max(s.abs()));
        assert!(peak < 2.0 * rms, "crest factor {}", peak / rms);
    }

    #[test]
    fn harmonics_of_synth_cycles_line_up() {
        let flat = [0; COLOUR_BANDS.len()];
        for (idx, levels) in FITTED_SPECTRA.iter().filter(|w| w.0 == 412 || w.0 == 413) {
            let wave = generate_fitted_wave(*idx, levels, &flat, 0.5, TIER_BASE);
            let sign = cycle_phase(*idx).unwrap().cos();
            for h in 1..=8 {
                let turn = std::f64::consts::TAU * (32 * h) as f64 / wave.len() as f64;
                let (sin, cos) =
                    (wave.iter().enumerate()).fold((0.0, 0.0), |(sin, cos), (i, &x)| {
                        let (s, c) = (turn * i as f64).sin_cos();
                        (sin + f64::from(x) * s, cos + f64::from(x) * c)
                    });
                assert!(sign * sin > 20.0 * cos.abs(), "wave {idx}, harmonic {h}");
            }
        }
    }

    #[test]
    fn mmbass_loop_is_a_train_of_pulses() {
        let (_, levels) = FITTED_SPECTRA.iter().find(|w| w.0 == MMBASS_LOOP).unwrap();
        let colour = WAVE_COLOUR.iter().find(|w| w.0 == MMBASS_LOOP);
        let colour = colour.map_or([0; COLOUR_BANDS.len()], |w| w.1);
        for tier in [TIER_MMBASS, TIER_C5] {
            let wave = generate_fitted_wave(MMBASS_LOOP, levels, &colour, 1.0, tier);
            let wave: Vec<f32> = wave.iter().map(|&s| f32::from(s) / 32767.0).collect();
            // Overtones with arbitrary phases stay near 3.
            let steps: Vec<f32> = wave.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(crest(&steps) > 4.5, "zone {tier}: {}", crest(&steps));
            let rms = (wave.iter().map(|s| s * s).sum::<f32>() / wave.len() as f32).sqrt();
            assert!((rms / MMBASS_RMS - 1.0).abs() < 0.03, "zone {tier}: {rms}");
        }
    }

    #[test]
    fn fitted_waves_are_never_cut_at_full_scale() {
        for (row, (idx, levels)) in FITTED_SPECTRA.iter().enumerate() {
            let tiers = if *idx == MMBASS_LOOP {
                vec![TIER_MMBASS, TIER_C5]
            } else {
                vec![[TIER_BASE, TIER_C6, TIER_C7][row % 3]]
            };
            for tier in tiers {
                let colour = [0; COLOUR_BANDS.len()];
                let wave = generate_fitted_wave(*idx, levels, &colour, 0.95, tier);
                let full = wave.iter().filter(|s| s.unsigned_abs() >= 32767).count();
                // A few equal peaks may round to full scale; the cut bass loop had 0.2 %.
                assert!(
                    full * 1000 < wave.len(),
                    "wave {idx}, zone {tier}: {full} samples"
                );
            }
        }
    }

    #[test]
    fn pad_loops_have_no_tall_peaks() {
        for (idx, levels) in FITTED_SPECTRA
            .iter()
            .filter(|w| (391..MMBASS_LOOP).contains(&w.0))
        {
            let flat = [0; COLOUR_BANDS.len()];
            let wave = generate_fitted_wave(*idx, levels, &flat, 0.5, TIER_BASE);
            for tier in [TIER_BASE, TIER_C5] {
                let zone = generate_fitted_wave(*idx, levels, &flat, 0.5, tier);
                let crest = crest(&zone.iter().map(|&s| f32::from(s)).collect::<Vec<_>>());
                assert!(crest < 3.3, "wave {idx}, zone {tier}: crest {crest}");
            }
            // The loop point must be as smooth as the rest.
            let step = |a: i16, b: i16| (i32::from(a) - i32::from(b)).abs();
            let steepest = wave.windows(2).map(|w| step(w[0], w[1])).max().unwrap();
            assert!(step(wave[0], *wave.last().unwrap()) <= steepest);
        }
    }

    #[test]
    fn beef_loop_is_a_single_undetuned_voice() {
        let row = FITTED_SPECTRA.binary_search_by_key(&BEEF_LOOP, |&(wave, _)| wave);
        let levels = &FITTED_SPECTRA[row.unwrap()].1;
        // Level of the second harmonic one loop cycle off the note, against the one on it
        let layer = |idx| {
            let wave = generate_fitted_wave(idx, levels, &[0; COLOUR_BANDS.len()], 0.5, TIER_BASE);
            harmonic(&wave, 257, 2) / harmonic(&wave, 256, 2)
        };
        assert!(layer(BEEF_LOOP) < 0.2);
        assert!(layer(BEEF_LOOP + 1) > 0.5);
    }

    #[test]
    fn beef_loop_is_duller_from_c4_up() {
        let gain = |tier, h| tier_harmonic_gain(BEEF_LOOP, tier, h);
        for h in [2, 4, 16] {
            assert_eq!(gain(TIER_LOW, h), BEEF_OVERTONES_DB);
        }
        for tier in [TIER_BASE, TIER_C5, TIER_C6, TIER_C7] {
            assert_eq!(gain(tier, 1), 0.0);
            assert!(gain(tier, 2) < gain(TIER_LOW, 2));
            assert_eq!(gain(tier, 4), BEEF_OVERTONES_DB);
            assert_eq!(gain(tier, 8), BEEF_OVERTONES_DB - 5.0);
            assert_eq!(gain(tier, 16), BEEF_OVERTONES_DB - 10.0);
        }
    }

    #[test]
    fn tables_are_sorted_by_wave() {
        assert!(FITTED_SPECTRA.is_sorted_by_key(|&(wave, _)| wave));
        assert!(WAVE_COLOUR.is_sorted_by_key(|&(wave, _)| wave));
    }

    #[test]
    fn fitted_wave_has_its_table_levels_in_every_tier() {
        // #410 (index 409) has no gains of its own in `tier_harmonic_gain`.
        let mut levels = [90u8; FITTED_HARMONICS];
        (levels[0], levels[1], levels[4]) = (0, 6, 12);
        let colour = [0; COLOUR_BANDS.len()];
        let tiers = [TIER_LOW, TIER_BASE, TIER_C5, TIER_C6, TIER_C7]
            .map(|tier| generate_fitted_wave(409, &levels, &colour, 0.5, tier));
        for pcm in &tiers {
            let first = harmonic(pcm, 32, 1);
            assert!((first / harmonic(&tiers[0], 32, 1) - 1.0).abs() < 0.01);
            for (h, db) in [(2, 6.0), (5, 12.0)] {
                let measured = 20.0 * (first / harmonic(pcm, 32, h)).log10();
                assert!((measured - db).abs() < 0.1, "harmonic {h}: {measured} dB");
            }
        }
    }

    #[test]
    fn half_octave_tier_is_softer_than_the_low_tier() {
        let gain = |tier| tier_harmonic_gain(SQUARE_CYCLE, tier, 40);
        assert!(gain(TIER_F3) + 10.0 < gain(TIER_LOW));
        let (pcm, looped) = generate_cc0_wave(SQUARE_CYCLE, WaveCategory::SynthPad, TIER_F3);
        assert!(looped && pcm.len() == 5_394);
        // The tier keeps harmonics that the one above it has no room for, and ends at the 80th
        assert!(harmonic(&pcm, 32, 60) > 10.0 * harmonic(&pcm, 32, 85));
    }

    #[test]
    fn techno_hit_fades_out_in_noise_over_its_real_length() {
        let (pcm, looped) = generate_cc0_wave(TECHNO_HIT, WaveCategory::TonalAttack, 0);
        assert!(!looped && pcm.len() == TECHNO_HIT_LEN);
        let rms = |part: &[i16]| {
            let power = part.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>();
            (power / part.len() as f32).sqrt() / 32767.0
        };
        // Past the stab only the noise is left: 0.13 * exp(-t / 0.1 s) around 0.16 s
        assert!((rms(&pcm[6_800..7_300]) - 0.026).abs() < 0.004);
        assert!(rms(&pcm[TECHNO_HIT_LEN - 32..]) < 0.002);
    }

    #[test]
    fn loop_noise_has_unit_level_and_joins_its_ends() {
        let noise = looped_noise(43_152, 5);
        let power = noise.iter().map(|n| n * n).sum::<f32>() / noise.len() as f32;
        assert!((power - 1.0).abs() < 0.01, "power {power}");
        let steepest = noise
            .windows(2)
            .fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!((noise[0] - noise[noise.len() - 1]).abs() <= steepest);
    }

    #[test]
    fn colour_raises_one_band_and_keeps_the_loop_seamless() {
        let cycles = 32;
        let len = 5_394;
        let tone = |h: f64| {
            (0..len)
                .map(move |n| {
                    (std::f64::consts::TAU * f64::from(cycles) * h * n as f64 / len as f64).sin()
                        as f32
                        * 0.1
                })
                .collect::<Vec<_>>()
        };
        let mut gains = [0i8; COLOUR_BANDS.len()];
        gains[8] = 6; // 896 Hz
        for (h, expected) in [(896.0 / 261.63, 6.0), (0.25, 0.0), (32.0, 0.0)] {
            let h = (h * f64::from(cycles)).round() / f64::from(cycles);
            let mut buf = tone(h);
            colour_wave(&mut buf, &gains, true);
            let peak = buf.iter().fold(0.0f32, |pk, s| pk.max(s.abs()));
            let db = 20.0 * (peak / 0.1).log10();
            assert!((db - expected).abs() < 0.3, "{h}: {db} dB");
            assert!((buf[0] - buf[len - 1]).abs() < 0.1);
        }
    }

    #[test]
    fn header_lengths_cover_short_and_long_samples() {
        for len in [257, 5_394, 65_535, 128 * 512, 256 * 512] {
            assert_eq!(sample_len(length_word(len)), len);
        }
        assert_eq!(sample_len(length_word(70_001)), 65_535);
        let mut cycle = vec![1, 2, 3];
        lengthen_tiny_sample(&mut cycle, true);
        assert!(cycle.len() > 256 && cycle.len() % 3 == 0 && cycle.ends_with(&[1, 2, 3]));
        let mut hit = vec![5; 10];
        lengthen_tiny_sample(&mut hit, false);
        assert_eq!((hit.len(), hit[10]), (257, 0));
    }
}
