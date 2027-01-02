//! Kawai K5000W Audio Silicon Emulation:
//! - K018-FP Additive Synthesis ASIC (real 256-point Radix-2 IFFT wavetable frame synthesis,
//!   exact 0x1999FC log-to-linear table, 64 harmonics × 4-stage envelopes, 128-band Formant Filter
//!   with Formant LFO/Env Modes 0/1/2 + live CPU-driven reg 5 formant bias)
//! - K015-FP 32-voice Tone Generator ASIC (real-time CPU-driven pitch, resonant 2-pole DCF, DCA,
//!   active status bitmask, and optional external PCM Sample ROM reader)
//! - K016-FP 3× Effects DSP interface (bit-banged SPI PRAM/CRAM capture + firmware-driven FX/EQ rack)

use crate::fx::{K5000EffectsRack, FX_BUSES};
use crate::patchbay::{factor, FxMoves, Moves, Patchbay, Socket};
use crate::rom_builder::sample_len;
use std::f32::consts::{PI, TAU};

pub const NUM_VOICES: usize = 64; // Dual K015-FP chips: Chip 0 = voices 0..32, Chip 1 = voices 32..64
pub const VOICES_PER_CHIP: usize = 32;
/// 20 MHz FR30 clock against the 44.1 kHz sample clock
const CPU_CYCLES_PER_SAMPLE: f64 = 20_000_000.0 / 44_100.0;
pub const NUM_HARMONICS: usize = 64;
/// Partials 1-64 or 65-128, chosen per source by the patch's harmonic group.
const NUM_PARTIALS: usize = 2 * NUM_HARMONICS;
/// K018 register 1: play the high group, partials 65-128.
const K018_HIGH_GROUP: u16 = 0x4000;
/// One waveform period. The K018 wave memory has room for 32 voices of two 512-word periods.
pub const IFFT_SIZE: usize = 512;
pub const IFFT_HALF: usize = IFFT_SIZE / 2; // half-size real-packed IFFT
pub const IFFT_MASK: usize = IFFT_SIZE - 1;
/// Fixed K018-FP harmonic summing gain (one full-level harmonic -> this peak amplitude).
const K018_SUM_SCALE: f32 = 1.0 / K018_CLIP_LEVEL;
/// Digital full scale of one voice. The K018 output saturates here, and so do both DCF stages at
/// filter level 0 (measured: limits from 0.35 to 0.7 and of 2.0 fit the resonant factory patches
/// worse).
const FULL_SCALE: f32 = 1.0;
/// K015 voice at volume code 127 -> effects bus, as a fraction of digital full scale. Only effects
/// that react to level show it: the two factory patches with Overdrive (Squared and Plexus) fit the
/// recordings best at 0.4 to 0.55, and 134 of the 140 patches do not change.
const BUS_GAIN: f32 = 0.45;

/// The K018 saturates the harmonic sum at this multiple of one full-level harmonic, before the
/// filter: patches with many harmonics at level 127 show the spectrum of a clipped waveform.
const K018_CLIP_LEVEL: f32 = 1.4;

/// K015-FP DCF cutoff in Hz per unit of the cutoff byte, which is a minifloat like every other rate
/// of the chip (3-bit exponent, 5-bit mantissa). Measured: per-harmonic levels of 12 filtered
/// additive patches fit best at 4.95 (4.4: +0.17 dB, 5.4: +0.21 dB, best exponential law: +0.05 dB),
/// i.e. 20 kHz for code 255.
const DCF_HZ_PER_UNIT: f32 = 4.95;
const DCF_STEPS_PER_OCTAVE: f32 = 32.0;
/// Per-sample smoothing of the K015 volume when the OS takes the voice over.
const DCA_SLEW: f32 = 0.015;
/// Per-sample smoothing when the volume code drops. Measured: over 258 note ends in the recordings of the
/// factory presets, the fastest 2 % take 13.9 ms to fall from -6 to -26 dB; this gives 14.9 ms.
const DCA_FALL: f32 = 1.0 / 256.0;
/// Q of one 2-pole DCF stage per 2-bit resonance code: Butterworth, then a factor `1 + sqrt(2)` per
/// code. Isolated notes give 0.71 (static filters), 1.71 (A049, A052), ~4 (A023) and 10..12 (A054).
const DCF_STAGE_Q: [f32; 4] = [0.707, 1.707, 4.121, 9.95];
/// Q of each stage and peak frequency against the cutoff when both stages have resonance code 3, i.e.
/// panel resonance 7. Measured on Cumos (A054), whose first layer holds the cutoff still: the recording
/// rings at 687 Hz where the cutoff code gives 871 Hz. The only other factory A patch with this setting
/// (A001) keeps the filter nearly open. With a single stage at code 3 (A050, A058, A068, A096) the peak
/// stays at the cutoff. Why the pair peaks lower is not known.
const DCF_FULL_RESONANCE: (f32, f32) = (20.0, 0.79);
/// Gain of one DCF stage per 2-bit level code: `1 - code / 4`. The OS spreads user levels 1..7 over
/// the two stages as (1,0) (1,1) (2,1) (2,2) (3,1) (3,2) (3,3); for level 5 to be below level 4 the
/// steps must grow in dB, and loudness across 46 patches gives -2.2 +/- 1.2 dB for the first ones.
const DCF_STAGE_LEVEL: [f32; 4] = [1.0, 0.75, 0.5, 0.25];
/// Saturation limit of a DCF stage per 2-bit level code, in units of full scale; the two stages'
/// factors multiply. Patches with a filter level above 0 (A052, A063, A068, A096) show none of the
/// clipping treble that a fixed limit gives, while patches at level 0 (A047, A059, A099) have it.
const DCF_STAGE_HEADROOM: [f32; 4] = [1.0, 2.0, 4.0, 8.0];
/// Above this cutoff the saturation limit rises in proportion to it, up to [`DCF_OPEN_HEADROOM`].
/// Fitted, not derived from the chip: with a fixed limit of 1 the notes of A016 (cutoff 3 to 4 kHz)
/// have false treble, 20 dB and more above the recording from 8 kHz up. A limit of 2 everywhere
/// removes it but takes real treble from A047, A059, A089 and A099, which clip at low cutoffs.
const DCF_HEADROOM_HZ: f32 = 2000.0;
const DCF_OPEN_HEADROOM: f32 = 2.0;
/// OS time base: reload timer 0 counts 5001 * 8 cycles of the 20 MHz peripheral clock (2.0004 ms).
/// Envelope times and the matching hardware ramp rates are in these ticks.
const OS_TICK_HZ: f32 = 20_000_000.0 / (5001.0 * 8.0);

/// Harmonic envelope speed: approach coefficient per chip frame = `float(rate) / 2^this`.
/// Measured on isolated notes of A056 and A066: 17.0 +/- 0.15.
const HARM_ENV_LOG2_SCALE: f32 = 17.0;
/// Formant shift in bands for full envelope level at full depth: level and depth are 10-bit
/// factors of at most 960, so the product of two full codes is 0.9375^2 of 128 bands. The LFO
/// sweeps of A060 and D038 measure 112 +/- 4 in hardware recordings.
const FF_MOD_BANDS: f32 = 112.5;

/// K018 formant filter band mapping (see `IfftTables::ff_band_per_st`).
const FF_BANDS_PER_SEMITONE: f32 = 1.0;
/// The owner's manual gives band 70 (counted from 1) = 440 Hz at bias 0, and register 5 holds
/// `key + bias` (A4 = 69), so the register is the band index of the fundamental.
const FF_BAND_OFFSET: f32 = 0.0;

/// Precomputed 128-point real-packed Radix-2 IFFT tables + static hardware LUTs (zero runtime trig/powf).
#[derive(Clone)]
struct IfftTables {
    bitrev: [u8; IFFT_HALF],
    tw_re: [f32; IFFT_HALF / 2],
    tw_im: [f32; IFFT_HALF / 2],
    pack_cos: [f32; IFFT_HALF],
    pack_sin: [f32; IFFT_HALF],
    /// Precomputed 512-entry K018-FP 9-bit rate -> per-hop smoothing coeff LUT
    rate9_lut: [f32; 512],
    ff_mod_bands: f32,
    /// Saturation level of the summed waveform, in units of one full-level harmonic
    clip_level: f32,
    bus_gain: f32,
    sum_scale: f32,
    /// Precomputed 256-entry K015-FP DCF cutoff LUT (Hz)
    dcf_cutoff_lut: [f32; 256],
    /// Precomputed 128-entry K015-FP DCA gain LUT
    dca_gain_lut: [f32; 128],
    /// Q and linear gain of one DCF stage per 2-bit code
    dcf_q: [f32; 4],
    dcf_level: [f32; 4],
    /// Formant band position = (K018 key/bias index + 12*log2(h)) * ff_band_per_st + ff_band_offset
    ff_band_per_st: f32,
    ff_band_offset: f32,
    /// Partial number in semitones above the fundamental, `12 * log2(k)`
    partial_semitones: [f32; NUM_PARTIALS],
    /// Calibration aid: ignore the formant table (all bands at 0 dB)
    ff_flat: bool,
}

impl IfftTables {
    fn new(sample_rate: f32) -> Self {
        let mut bitrev = [0u8; IFFT_HALF];
        for (i, slot) in bitrev.iter_mut().enumerate() {
            let mut x = i as u8;
            let mut r = 0u8;
            for _ in 0..IFFT_HALF.trailing_zeros() {
                r = (r << 1) | (x & 1);
                x >>= 1;
            }
            *slot = r;
        }
        let mut tw_re = [0.0f32; IFFT_HALF / 2];
        let mut tw_im = [0.0f32; IFFT_HALF / 2];
        for k in 0..(IFFT_HALF / 2) {
            let ang = TAU * (k as f32) / (IFFT_HALF as f32);
            tw_re[k] = ang.cos();
            tw_im[k] = ang.sin();
        }
        let mut pack_cos = [0.0f32; IFFT_HALF];
        let mut pack_sin = [0.0f32; IFFT_HALF];
        for k in 0..IFFT_HALF {
            let ang = TAU * (k as f32) / (IFFT_SIZE as f32);
            pack_cos[k] = ang.cos();
            pack_sin[k] = ang.sin();
        }
        let mut dcf_cutoff_lut = [0.0f32; 256];
        let env_f = |k: &str, d: f32| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(d)
        };
        let env_scale = env_f("K5000_HENV_LOG2", HARM_ENV_LOG2_SCALE);
        let mut rate9_lut = [0.0f32; 512];
        for (r, slot) in rate9_lut.iter_mut().enumerate() {
            *slot = k018_rate9_to_hop_coeff(r as u16, sample_rate, env_scale);
        }
        let ff_mod_bands = env_f("K5000_FF_MOD", FF_MOD_BANDS);
        let dcf_hz = env_f("K5000_DCF_HZ", DCF_HZ_PER_UNIT);
        for (code, slot) in dcf_cutoff_lut.iter_mut().enumerate() {
            *slot = k015_cutoff_units(code as u8) * dcf_hz;
        }
        // Calibration aids: comma-separated per-code tables
        let env_4 = |k: &str, d: [f32; 4]| {
            let mut t = d;
            if let Ok(v) = std::env::var(k) {
                for (slot, x) in t.iter_mut().zip(v.split(',')) {
                    *slot = x.trim().parse().unwrap_or(*slot);
                }
            }
            t
        };
        let dcf_q = env_4("K5000_DCF_Q", DCF_STAGE_Q);
        let dcf_level = env_4("K5000_DCF_LEVEL", DCF_STAGE_LEVEL);
        let ff_band_per_st = env_f("K5000_FF_BPS", FF_BANDS_PER_SEMITONE);
        let ff_band_offset = env_f("K5000_FF_OFFSET", FF_BAND_OFFSET);
        let ff_flat = std::env::var_os("K5000_FF_FLAT").is_some();
        let dca_gain_lut = std::array::from_fn(k015_volume_to_amp);
        Self {
            bitrev,
            tw_re,
            tw_im,
            pack_cos,
            pack_sin,
            rate9_lut,
            ff_mod_bands,
            bus_gain: env_f("K5000_BUS", BUS_GAIN),
            sum_scale: env_f("K5000_SUM", K018_SUM_SCALE),
            clip_level: env_f("K5000_CLIP", K018_CLIP_LEVEL),
            dcf_cutoff_lut,
            dca_gain_lut,
            dcf_q,
            dcf_level,
            ff_band_per_st,
            ff_band_offset,
            partial_semitones: std::array::from_fn(|h| (12.0 * ((h + 1) as f64).log2()) as f32),
            ff_flat,
        }
    }

    /// Compute one waveform period from 64 sine harmonic amplitudes, `sum A_k * sin(2*pi*k*n/N)`
    /// from partial `first + 1` up, using an exact half-size real-packed Radix-2 IFFT.
    #[inline]
    fn synthesize_frame(
        &self,
        amps: &[f32; NUM_HARMONICS],
        max_h: usize,
        first: usize,
        out: &mut [f32; IFFT_SIZE],
    ) {
        let mut re = [0.0f32; IFFT_HALF];
        let mut im = [0.0f32; IFFT_HALF];

        let lim = max_h.min(NUM_HARMONICS);
        // Pack the purely imaginary conjugate-symmetric N-point spectrum into H = N/2 complex Z[k]:
        //   Z[k] = (X[k] + X[k+H]) + i * (X[k] - X[k+H]) * exp(+i * 2*pi*k/N)
        // Only the partials' bins and their mirrors are non-zero; partial 128 is its own mirror.
        for (h, &a) in amps[..lim].iter().enumerate() {
            let k = first + h + 1;
            if a <= 1e-6 {
                continue;
            }
            let half = a * 0.5;
            // Low bin k: u = -half, v = 0 -> u+v = -half, u-v = -half
            let br_lo = self.bitrev[k] as usize;
            re[br_lo] += half * self.pack_cos[k];
            im[br_lo] += -half + half * self.pack_sin[k];

            // Mirror bin k2 = H - k: u = 0, v = +half -> u+v = +half, u-v = -half
            let k2 = IFFT_HALF - k;
            let br_hi = self.bitrev[k2] as usize;
            re[br_hi] += half * self.pack_cos[k2];
            im[br_hi] += half + half * self.pack_sin[k2];
        }

        // In-place Radix-2 Cooley-Tukey IFFT
        let mut step = 2usize;
        let mut half_step = 1usize;
        let mut tw_stride = IFFT_HALF / 2;
        while step <= IFFT_HALF {
            let mut base = 0usize;
            while base < IFFT_HALF {
                let mut tw_idx = 0usize;
                for j in 0..half_step {
                    let i0 = base + j;
                    let i1 = i0 + half_step;
                    let wr = self.tw_re[tw_idx];
                    let wi = self.tw_im[tw_idx];
                    tw_idx += tw_stride;

                    let xr = re[i1];
                    let xi = im[i1];
                    let tr = xr * wr - xi * wi;
                    let ti = xr * wi + xi * wr;

                    re[i1] = re[i0] - tr;
                    im[i1] = im[i0] - ti;
                    re[i0] += tr;
                    im[i0] += ti;
                }
                base += step;
            }
            half_step = step;
            step <<= 1;
            tw_stride >>= 1;
        }

        // Unpack z[m] = y[2m] + i*y[2m+1] into the real samples
        for m in 0..IFFT_HALF {
            out[m * 2] = re[m];
            out[m * 2 + 1] = im[m];
        }
    }
}

/// Reads a wave period in a straight line between two samples, as the chip does.
///
/// A recording of A057 holds ten of the image tones this leaves above the top harmonic, within
/// 2 Hz and 4 dB. A 4-point read makes them about 12 dB too quiet.
#[inline(always)]
fn read_wave(frame: &[f32; IFFT_SIZE], phase: f64) -> f32 {
    let i = phase as usize;
    let (a, b) = (frame[i & IFFT_MASK], frame[(i + 1) & IFFT_MASK]);
    a + (b - a) * (phase - i as f64) as f32
}

/// K018 envelope time base: one chip frame is 512 samples at 44.1 kHz. The OS period tables
/// 0x199A7C (2.0004 ms ticks) / 0x199B7C (chip frames) = 5.82 for every speed, i.e. 11.6 ms.
const K018_FRAME_SEC: f32 = 512.0 / 44_100.0;

/// Host samples per K018 frame. The chip recomputes envelopes, formant position and spectrum once
/// per frame and fades between frames. Fast formant LFOs show it: Frogs sweeps at 13.8 Hz, and its
/// recording repeats every 25 frames (0.2905 s) at every pitch, as such a sweep does when sampled
/// once per frame.
fn k018_hop(sample_rate: f32) -> usize {
    ((K018_FRAME_SEC * sample_rate).round() as usize).max(1)
}

/// Steps of the formant envelope per K018 frame, one every 64 samples. A ramp stops on its target
/// and the next one starts with the next step. Each half sweep of Frogs then lasts 3.125 frames,
/// which gives the 25 frames of its recording; 4, 6, 7, 9, 10 and 12 steps all miss its pattern.
const K018_ENV_STEPS: u8 = 8;

/// Smallest step of the fade between two frames, as a power of two below the largest difference
/// between them (rounded up to a power of two). The recording of Frogs has white hiss of this level
/// in just those frames in which the spectrum changes.
const K018_FADE_BITS: f32 = 8.5;

/// The K018's unsigned minifloat: `mant_bits` of mantissa with a hidden one, exponent above.
/// The OS encoder at 0x1749A4..0x1749F4 builds rate bytes in exactly this format.
#[inline]
const fn k018_float(code: u32, mant_bits: u32) -> u32 {
    let mant = code & ((1 << mant_bits) - 1);
    match code >> mant_bits {
        0 => mant,
        e => (mant | (1 << mant_bits)) << (e - 1),
    }
}

/// 6-bit envelope level (bits 14..9) -> 0..1 (3-bit exponent, 3-bit mantissa; OS table 0x1999FC).
#[inline]
fn k018_lvl6_to_amp(lvl6: usize) -> f32 {
    k018_float(lvl6 as u32 & 63, 3) as f32 * (1.0 / 960.0)
}

/// 7-bit signed formant level/depth (OS table 0x199D10) -> -1..1. Negative codes are the
/// two's-complement mirror of the positive ones, with bit 3 as the sign.
fn k018_signed7(code: u16) -> f32 {
    let (exp, step) = (u32::from(code >> 4) & 7, u32::from(code) & 7);
    let mag = if code & 8 == 0 {
        k018_float(exp << 3 | step, 3) as f32
    } else {
        -(k018_float((exp << 3) + 8 - step, 3) as f32)
    };
    mag * (1.0 / 960.0)
}

/// K015 volume code -> linear amplitude. The same 7-bit float as the K018 levels, so 8 codes double
/// the amplitude (0.75 dB per code). The OS moves the code linearly in time: the final fades of
/// 20 factory patches fall by a median 0.6..0.85 dB per code from code 112 to 32, and the lone first
/// note of Moover (D038) follows this curve within 4 dB through its 50 dB attack. The 16 codes per
/// octave of OS table 0x179B01 (velocity, volume and attack) therefore square the value.
fn k015_volume_to_amp(code: usize) -> f32 {
    k018_level7_to_amp(code as f32)
}

/// 7-bit harmonic / formant-band level -> linear amplitude (4-bit exponent, 3-bit mantissa).
/// Amplitude doubles every 8 steps, which is also what hardware recordings of the factory
/// patches measure (~0.75 dB per step). Fractional levels interpolate between codes.
#[inline]
fn k018_level7_to_amp(level: f32) -> f32 {
    const FULL: f32 = k018_float(127, 3) as f32;
    let level = level.clamp(0.0, 127.0);
    let lo = level as u32;
    let a = k018_float(lo, 3) as f32;
    let b = k018_float((lo + 1).min(127), 3) as f32;
    (a + (b - a) * (level - lo as f32)) * (1.0 / FULL)
}

/// Convert K018-FP harmonic level byte (`0x00` = silent, `0xFE` = max) to its 7-bit level.
#[inline(always)]
fn k018_level_byte(raw: u8) -> f32 {
    (raw >> 1) as f32
}

/// Formant band byte (`0x00` = cut, `0xFE` = pass) -> amplitude, as 3-bit exponent + 4-bit
/// mantissa (~0.38 dB per step). The mantissa width is inferred from recordings: rendering 34
/// factory patches with steeper laws, this one and 1.3 times its dB per step fit equally well,
/// while the harmonic levels' law (twice the dB per step) is worse.
#[inline]
fn k018_formant_band_to_amp(raw: u8) -> f32 {
    const FULL: f32 = k018_float(127, 4) as f32;
    k018_float(u32::from(raw >> 1), 4) as f32 * (1.0 / FULL)
}

/// Envelope stages end once they are within one unit of the 0x1999FC scale of their target.
const K018_ENV_EPS: f32 = 1.0 / 30_720.0;

/// 9-bit harmonic envelope rate (4-bit exponent, 5-bit mantissa) -> per-hop approach coefficient.
///
/// The OS rate table 0x195AFC, indexed by [level difference][time], fits
/// `duration = ln(difference / eps) / rate` to 0.8 % rms over all 63x128 entries, so segments
/// are exponential approaches in linear amplitude. `log2_scale` sets the absolute speed.
fn k018_rate9_to_hop_coeff(rate9: u16, sample_rate: f32, log2_scale: f32) -> f32 {
    let r = u32::from(rate9 & 0x01FF);
    if r == 0x01FF {
        return 1.0;
    }
    let k = (k018_float(r, 5) as f32 * (-log2_scale).exp2()).min(1.0);
    let hops = k018_hop(sample_rate) as f32 / sample_rate / K018_FRAME_SEC;
    1.0 - (1.0 - k).powf(hops)
}

/// 8-bit formant envelope rate (4-bit exponent, 4-bit mantissa) -> linear full-scale units per
/// second. The OS derives LFO rates as `level span / period`, so these segments are linear.
fn k018_rate8_to_slope(rate8: u16) -> f32 {
    k018_float(u32::from(rate8 & 0xFF), 4) as f32 / (16.0 * 960.0 * K018_FRAME_SEC)
}

/// Highest formant rate the OS's rate tables reach. It writes a higher one only for the random LFO.
const K018_TOP_RATE: u16 = 0xBF;

/// Slope of the formant envelope while stage Decay 2 has a rate above [`K018_TOP_RATE`]: 128 of the
/// 960 level units a frame. The envelope then bounces between the levels of Decay 1 and Decay 2
/// without any loop bit. Creaturz on a real K5000 shows it: an open band bouncing that fast meets
/// a harmonic only every 3, 5, 7, 9 or 15 frames, and the pings one frame apart lie 15 semitones
/// apart. Symmetric bounces of other slopes, sawtooths and other turning points all fit worse.
const K018_BOUNCE_SLOPE: f32 = 128.0 / (960.0 * K018_FRAME_SEC);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmStage {
    Attack,
    Decay1,
    Sustain,
    Release,
}

impl HarmStage {
    /// Stage that follows once this one reaches its target
    fn next(self, looping: HarmLoop) -> Self {
        match (self, looping) {
            (Self::Attack, _) => Self::Decay1,
            (Self::Decay1, _) => Self::Sustain,
            // The OS programs the triangle LFO as Loop 1; only a return to Decay 1 gives it the
            // period of the speed table (and of the Frogs recording). The sawtooth is Loop 2.
            (Self::Sustain, HarmLoop::Loop1 | HarmLoop::Loop2) => Self::Decay1,
            (stage, _) => stage,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmLoop {
    Off,
    /// Loop 1 (`w1.b15=1, w2.b15=1`): D2 end loops back to Decay1
    Loop1,
    /// Loop 2 (`w1.b15=0, w2.b15=1`): D2 end loops back to Decay1
    Loop2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmRole {
    None,
    /// Even hardware voice `2k` (`keyon[0] & 0x08 != 0`): modulates voice `2k+1` (muted from direct mix)
    Modulator,
    /// Odd hardware voice `2k+1` (`keyon[0] & 0x10 != 0`): ring-modulated by voice `2k` before DCF/DCA
    Carrier,
}

#[derive(Debug, Clone)]
pub struct AdditiveVoice {
    pub active: bool,
    pub is_additive: bool,
    pub gate: bool,
    pub chip_voice: usize,

    // Wavetable oscillator phase (0.0 .. IFFT_SIZE as f64)
    pub phase: f64,
    pub phase_inc: f64,
    pub freq_hz: f64,

    // Dual-buffered K018-FP 256-sample IFFT frames with crossfade
    pub frame_prev: [f32; IFFT_SIZE],
    pub frame_curr: [f32; IFFT_SIZE],
    pub hop_pos: usize,
    /// Step to which the fade between the frames is rounded (0: no fade)
    frame_fade_step: f32,

    // K015-FP real-time smoothed parameters (driven live by FR30 OS!)
    pub dca_gain: f32,
    pub dca_target: f32,
    dca_ramp: DcaRamp,
    /// Hardware attack ramp, 0 to 1, applied ahead of the filter.
    pub(crate) attack_gain: f32,
    /// Cutoff currently applied, in Hz (after ramp, smoothing and LFO).
    pub dcf_cutoff_hz: f32,
    /// Smoothed cutoff register value (0..255) and the hardware ramp state.
    pub dcf_code: f32,
    pub dcf_ramp: DcfRamp,
    pub dcf_highpass: bool,
    /// The two cascaded filter stages (key-on bytes 9 and 10).
    pub dcf_stage: [DcfStage; 2],
    /// Smoothing of a falling volume; a voice the OS takes over fades faster.
    dca_fall: f32,
    pub pan_l: f32,
    pub pan_r: f32,

    // K018-FP 64-harmonic raw envelope state (before Formant Filter!)
    pub harm_raw: [f32; NUM_HARMONICS],
    pub harm_l1: [f32; NUM_HARMONICS],
    pub harm_l2: [f32; NUM_HARMONICS],
    pub harm_l3: [f32; NUM_HARMONICS],
    pub harm_l4: [f32; NUM_HARMONICS],
    pub harm_r_atk: [f32; NUM_HARMONICS],
    pub harm_r_d1: [f32; NUM_HARMONICS],
    pub harm_r_d2: [f32; NUM_HARMONICS],
    pub harm_r_rel: [f32; NUM_HARMONICS],
    pub harm_stage: [HarmStage; NUM_HARMONICS],
    /// Static level from the soft/loud pages, key scaling and total gain (0..1)
    pub harm_base: [f32; NUM_HARMONICS],
    pub harm_loop: [HarmLoop; NUM_HARMONICS],
    pub harm_norm_scale: f32,
    pub max_active_harm: usize,
    /// Partials below this source's first one: 0, or 64 for the high group
    pub harm_first: usize,
    pub last_ff_bias: f32,
    pub last_ifft_freq_hz: f64,
    pub env_settled: bool,
    /// Last pre-DCF K018 line spectrum (per-harmonic amplitude), for analysis tools.
    pub dbg_shaped: [f32; NUM_HARMONICS],

    // K018-FP 128-Band Formant Filter + Modulation (Hardware LFO Tri/Saw, 4-stage Env, or CPU reg5)
    pub ff_table: [f32; 128], // 0.0..1.0 gain per formant band
    pub ff_bias_base: f32,    // reg 5, 8.8 fixed point (live updated by CPU!)
    pub ff_mod_depth: f32,    // reg 4 bits 14..8, -1..+1
    pub ff_env_val: f32,
    pub ff_env_stage: HarmStage,
    pub ff_env_loop: HarmLoop,
    pub ff_env_l: [f32; 4], // target levels (-1..+1) from regs[6..10]
    /// Envelope steps to let pass before the first one of this note
    ff_env_wait: u8,
    pub ff_env_r: [f32; 4], // linear slopes per second from regs[6..10]

    // K015-FP amplitude modulation role (verified: keyon[0] bit 3 = Modulator 2k, bit 4 = Carrier 2k+1)
    pub am_role: AmRole,

    // K015-FP external PCM Sample ROM playback state
    pub pcm_addr: u32,
    pub pcm_len: u32,
    pub pcm_loop: bool,
    pub pcm_pos: f64,

    // Raw hardware register snapshots
    pub k018_regs: [u16; 12],
    pub k015_voice: [u8; 7],
    pub k015_keyon: [u8; 32],
    pub age_samples: u64,
    /// Samples of the next render block that pass before this voice's trigger is written.
    start_delay: usize,
    pub silent_samples: u64,

    // Click-free de-click tail on voice steal / hard-off
    pub tail_l: f32,
    pub tail_r: f32,
    pub last_l: f32,
    pub last_r: f32,
    /// Effect bus this voice is sent to (key-on byte 0, bits 0..1)
    pub fx_bus: usize,

    // K015-FP per-voice hardware LFO (decoded from STMATE.SYS register writes):
    //   voice byte 2 = pitch depth, byte 4 = speed, byte 6 = DCA depth (sign-magnitude, 0..32)
    //   key-on 0xF0 = DCF depth (0..63), 0xF5 = wave, 0xF6 = delay, 0xF7 = fade-in (bit 7 set)
    pub lfo_phase: f32,
    pub lfo_time: f32,
    /// Value the random LFO wave holds for this cycle
    pub lfo_rand: f32,
    /// Generator state of the random wave; it runs on across notes
    lfo_noise: u32,
    /// Current LFO pitch multiplier (applied to the oscillator increment).
    pub lfo_pitch_mul: f64,
    /// Current LFO cutoff offset (register steps) and DCA multiplier.
    pub lfo_cut_steps: f32,
    pub lfo_dca_mul: f32,
    /// The LFO itself, and its phase while nothing in the patch uses it. Only known while others listen.
    pub(crate) lfo_value: f32,
    lfo_idle_phase: f32,
}

/// What moves a voice's LFO.
struct LfoMoves {
    /// Factor.
    speed: f32,
    cents: f32,
    /// Cutoff code.
    growl: f32,
    /// 1 for the whole range.
    tremolo: f32,
    /// Let the LFO run even if the patch does not use it, for those who listen.
    listen: bool,
}

impl LfoMoves {
    const NONE: Self = Self {
        speed: 1.0,
        cents: 0.0,
        growl: 0.0,
        tremolo: 0.0,
        listen: false,
    };

    fn of(moves: &Moves, listen: bool) -> Self {
        Self {
            speed: moves.add(Socket::LfoSpeed, 0).clamp(-8.0, 8.0).exp2(),
            cents: moves.add(Socket::Vibrato, 0) * 100.0,
            growl: moves.add(Socket::Growl, 0) * DCF_STEPS_PER_OCTAVE,
            tremolo: moves.add(Socket::Tremolo, 0),
            listen,
        }
    }
}

/// What moves a voice's harmonics, for one frame of them.
struct HarmonicMoves {
    /// Highest factor on the pitch.
    raise: f64,
    /// Bands.
    formant: f32,
    formant_depth: f32,
    formant_speed: f32,
    /// Exponent of the number of the harmonic.
    tilt: f32,
    even: f32,
    odd: f32,
    speed: f32,
}

impl HarmonicMoves {
    const SOCKETS: [Socket; 9] = [
        Socket::Pitch,
        Socket::Fm,
        Socket::Formant,
        Socket::FormantDepth,
        Socket::FormantSpeed,
        Socket::Tilt,
        Socket::Even,
        Socket::Odd,
        Socket::HarmonicSpeed,
    ];

    fn of(moves: &Moves, i: usize) -> Self {
        let speed = |socket| moves.add(socket, i).clamp(-8.0, 8.0).exp2();
        Self {
            raise: pitch_factor(moves, i).max(1.0) + f64::from(moves.add(Socket::Fm, i).abs()),
            formant: moves.add(Socket::Formant, i).clamp(-128.0, 128.0),
            formant_depth: moves.add(Socket::FormantDepth, i),
            formant_speed: speed(Socket::FormantSpeed),
            tilt: moves.add(Socket::Tilt, i).clamp(-4.0, 4.0),
            even: factor(moves.add(Socket::Even, i)),
            odd: factor(moves.add(Socket::Odd, i)),
            speed: speed(Socket::HarmonicSpeed),
        }
    }

    /// Factor on partial `n`, counted from 1. Where the harmonics fall, the first one stays; where they rise, the
    /// fourth. None gets louder than four times.
    fn level(&self, n: usize) -> f32 {
        let level = if n.is_multiple_of(2) {
            self.even
        } else {
            self.odd
        };
        let tilt = if self.tilt == 0.0 {
            1.0
        } else {
            let still = if self.tilt > 0.0 { 4.0 } else { 1.0 };
            (n as f32 / still).powf(self.tilt).min(4.0)
        };
        level * tilt
    }
}

/// Factor on the rate of a voice; negative is backwards.
#[inline]
fn turn(moves: &Moves, i: usize) -> f64 {
    pitch_factor(moves, i) + f64::from(moves.add(Socket::Fm, i))
}

fn pitch_factor(moves: &Moves, i: usize) -> f64 {
    moves.at(Socket::Pitch, i).map_or(1.0, |semitones| {
        f64::from((semitones.clamp(-120.0, 120.0) / 12.0).exp2())
    })
}

/// What moves a voice's two filter stages. They take a new cutoff every [`Self::STEP`] samples.
struct FilterMoves {
    hz: f32,
    q: [f32; 2],
    sr: f32,
}

impl FilterMoves {
    const STEP: usize = 4;

    /// Nothing if neither the cutoff nor the resonance moves.
    fn of(moves: &Moves, voice: &AdditiveVoice, sr: f32) -> Option<Self> {
        moves
            .at(Socket::Cutoff, 0)
            .or(moves.at(Socket::Resonance, 0))?;
        Some(Self {
            hz: voice.dcf_cutoff_hz,
            q: voice.dcf_stage.map(|stage| stage.q),
            sr,
        })
    }

    fn apply(&self, moves: &Moves, i: usize, stages: [&mut DcfStage; 2]) {
        let cutoff = self.hz * moves.add(Socket::Cutoff, i).clamp(-16.0, 16.0).exp2();
        // The whole range of the stages' Q is a little less than five octaves.
        let resonance = (moves.add(Socket::Resonance, i) * 5.0)
            .clamp(-5.0, 5.0)
            .exp2();
        for (stage, q) in stages.into_iter().zip(self.q) {
            stage.q = (q * resonance).clamp(0.5, 20.0);
            let hz = (cutoff * stage.tune).clamp(20.0, self.sr * 0.45);
            stage.set_cutoff((PI * hz / self.sr).tan());
            stage.set_limit(hz);
        }
    }

    /// The voice keeps its own resonance and works out its cutoff again.
    fn take_back(&self, voice: &mut AdditiveVoice) {
        for (stage, q) in voice.dcf_stage.iter_mut().zip(self.q) {
            stage.q = q;
        }
        voice.dcf_cutoff_hz = f32::NAN;
    }
}

impl Default for AdditiveVoice {
    fn default() -> Self {
        Self {
            active: false,
            is_additive: false,
            gate: false,
            chip_voice: 0,
            phase: 0.0,
            phase_inc: 1.0,
            freq_hz: 261.6256,
            frame_prev: [0.0; IFFT_SIZE],
            frame_curr: [0.0; IFFT_SIZE],
            frame_fade_step: 0.0,
            hop_pos: 0,
            dca_gain: 0.0,
            dca_target: 0.0,
            dca_ramp: DcaRamp::Off,
            attack_gain: 1.0,
            dcf_cutoff_hz: 12000.0,
            dcf_code: 255.0,
            dcf_ramp: DcfRamp::Off,
            dcf_highpass: false,
            dcf_stage: [DcfStage::default(); 2],
            lfo_phase: 0.0,
            lfo_time: 0.0,
            lfo_rand: 0.0,
            lfo_noise: 0x2545_F491,
            lfo_pitch_mul: 1.0,
            lfo_cut_steps: 0.0,
            lfo_dca_mul: 1.0,
            lfo_value: 0.0,
            lfo_idle_phase: 0.0,
            dca_fall: DCA_FALL,
            pan_l: 0.707,
            pan_r: 0.707,
            harm_raw: [0.0; NUM_HARMONICS],
            harm_l1: [0.0; NUM_HARMONICS],
            harm_l2: [0.0; NUM_HARMONICS],
            harm_l3: [0.0; NUM_HARMONICS],
            harm_l4: [0.0; NUM_HARMONICS],
            harm_r_atk: [0.1; NUM_HARMONICS],
            harm_r_d1: [0.01; NUM_HARMONICS],
            harm_r_d2: [0.005; NUM_HARMONICS],
            harm_r_rel: [0.02; NUM_HARMONICS],
            harm_stage: [HarmStage::Attack; NUM_HARMONICS],
            harm_loop: [HarmLoop::Off; NUM_HARMONICS],
            harm_base: [0.0; NUM_HARMONICS],
            harm_norm_scale: 1.0,
            max_active_harm: 0,
            harm_first: 0,
            last_ff_bias: -999.0,
            last_ifft_freq_hz: 0.0,
            env_settled: false,
            dbg_shaped: [0.0; NUM_HARMONICS],
            ff_table: [1.0; 128],
            ff_bias_base: 64.0,
            ff_mod_depth: 0.0,
            ff_env_val: 0.0,
            ff_env_stage: HarmStage::Attack,
            ff_env_loop: HarmLoop::Off,
            ff_env_l: [0.0; 4],
            ff_env_r: [0.1; 4],
            ff_env_wait: 0,
            am_role: AmRole::None,
            pcm_addr: 0,
            pcm_len: 0,
            pcm_loop: false,
            pcm_pos: 0.0,
            k018_regs: [0; 12],
            k015_voice: [0; 7],
            k015_keyon: [0; 32],
            age_samples: 0,
            start_delay: 0,
            silent_samples: 0,
            tail_l: 0.0,
            tail_r: 0.0,
            last_l: 0.0,
            last_r: 0.0,
            fx_bus: 0,
        }
    }
}

/// Hardware cutoff ramp for attacks (and first decays) too fast for the OS envelope service.
/// Key-on bytes: 11 = start, 12/13 = rate/target of the attack, 14/15 = rate/target of decay 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DcfRamp {
    /// Cutoff follows the live register (voice byte 3).
    Off,
    /// Fraction covered of the attack or decay-1 segment.
    Attack(f32),
    Decay1(f32),
}

/// Hardware volume ramp for attacks (and first decays) too fast for the OS envelope service.
/// Key-on bytes: 17 = attack rate (bit 7 enables the ramp), 18 = peak, 19/20 = rate/target of
/// the first decay. Slower attacks leave bit 7 clear and the CPU writes voice byte 5 itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DcaRamp {
    /// Volume follows the live register (voice byte 5).
    Off,
    /// Fraction covered of the attack or decay segment.
    Attack(f32),
    Decay(f32),
}

/// Fraction of a volume ramp covered per OS tick: rates are 3-bit-exponent, 4-bit-mantissa
/// minifloats, and `float(rate) * ticks` is 2048 for the OS's rate table 0x17B176 against its
/// tick table 0x17AB34.
fn k015_dca_ramp_per_tick(rate: u8) -> f32 {
    k018_float(u32::from(rate & 0x7F), 4) as f32 * (1.0 / 2048.0)
}

/// Fraction of a cutoff ramp covered per OS tick: rates are 3-bit-exponent, 5-bit-mantissa
/// minifloats, and `float(rate) * ticks` is 4096 in the OS's rate table 0x17A97E, whatever the
/// distance between start and target.
fn k015_ramp_per_tick(rate: u8) -> f32 {
    k018_float(u32::from(rate), 5) as f32 * (1.0 / 4096.0)
}

/// One K015-FP filter stage: a TPT state-variable filter with its own resonance and level.
#[derive(Clone, Copy, Debug)]
pub struct DcfStage {
    pub bypass: bool,
    pub highpass: bool,
    pub q: f32,
    /// Peak frequency relative to the cutoff
    pub tune: f32,
    pub gain: f32,
    /// Level at which the registers and the output saturate
    /// Saturation limit at a low cutoff, in units of full scale.
    headroom: f32,
    limit: f32,
    ic1: f32,
    ic2: f32,
    a1: f32,
    a2: f32,
    a3: f32,
}

impl Default for DcfStage {
    fn default() -> Self {
        Self {
            bypass: false,
            highpass: false,
            q: std::f32::consts::FRAC_1_SQRT_2,
            tune: 1.0,
            gain: 1.0,
            headroom: 1.0,
            limit: FULL_SCALE,
            ic1: 0.0,
            ic2: 0.0,
            a1: 1.0,
            a2: 0.0,
            a3: 0.0,
        }
    }
}

/// Stage resonance codes the OS writes for the panel resonance values 0..7.
const DCF_RESONANCE_STAGES: [[usize; 2]; 8] = [
    [0, 0],
    [0, 1],
    [1, 1],
    [2, 1],
    [2, 2],
    [3, 1],
    [3, 2],
    [3, 3],
];

/// K015 cutoff byte -> units of `DCF_HZ_PER_UNIT` (3-bit exponent, 5-bit mantissa).
///
/// The filter never closes completely. A real K5000W note (Gorgizmo) keeps its 65 Hz fundamental
/// while the envelope takes the code to the bottom: without a floor it is up to 27 dB too weak, and
/// of the floors tried, 50 to 55 Hz comes closest. Keeping the hidden one at exponent 0, as the
/// chip's LFO speed does, gives a floor of 79 Hz and a boomy bass.
fn k015_cutoff_units(code: u8) -> f32 {
    const LOWEST: f32 = 11.0;
    (k018_float(u32::from(code), 5) as f32).max(LOWEST)
}

/// Cutoff in Hz for a panel cutoff value 0..127; the OS doubles it into the 8-bit chip code.
pub fn dcf_panel_cutoff_hz(cutoff: u8) -> f32 {
    k015_cutoff_units(cutoff.min(127) * 2) * DCF_HZ_PER_UNIT
}

/// Magnitude of the two-stage DCF at `hz` for panel settings, without envelope or key tracking.
pub fn dcf_panel_magnitude(highpass: bool, cutoff: u8, resonance: u8, hz: f32) -> f32 {
    let r = hz / dcf_panel_cutoff_hz(cutoff).max(1.0);
    let codes = DCF_RESONANCE_STAGES[usize::from(resonance & 7)];
    codes
        .iter()
        .map(|&code| {
            let (q, tune) = if codes == [3, 3] {
                DCF_FULL_RESONANCE
            } else {
                (DCF_STAGE_Q[code], 1.0)
            };
            let r = r / tune;
            let den = (1.0 - r * r).hypot(r / q);
            if highpass {
                r * r / den
            } else {
                1.0 / den
            }
        })
        .product()
}

impl DcfStage {
    /// Decode a stage byte: bits 0..1 resonance, 2..3 level, 5 bypass, 7 highpass.
    /// Bit 6 (first stage only) enables the cutoff ramp and is handled by the voice.
    fn from_register(byte: u8, tables: &IfftTables) -> Self {
        Self {
            bypass: (byte & 0x20) != 0,
            highpass: (byte & 0x80) != 0,
            q: tables.dcf_q[usize::from(byte & 3)],
            gain: tables.dcf_level[usize::from((byte >> 2) & 3)],
            ..Self::default()
        }
    }

    /// Decode both stage bytes; two stages at full resonance act on each other.
    fn pair_from_registers(bytes: [u8; 2], tables: &IfftTables) -> [Self; 2] {
        let mut stages = bytes.map(|b| Self::from_register(b, tables));
        if bytes.iter().all(|b| b & 0x23 == 3) {
            for stage in &mut stages {
                (stage.q, stage.tune) = DCF_FULL_RESONANCE;
            }
        }
        let headroom = bytes
            .iter()
            .map(|b| DCF_STAGE_HEADROOM[usize::from((b >> 2) & 3)])
            .product::<f32>();
        for stage in &mut stages {
            stage.headroom = headroom;
            stage.limit = headroom * FULL_SCALE;
        }
        stages
    }

    /// Saturation limit at cutoff `hz`.
    fn set_limit(&mut self, hz: f32) {
        let open = (hz / DCF_HEADROOM_HZ).clamp(1.0, DCF_OPEN_HEADROOM);
        self.limit = self.headroom.max(open) * FULL_SCALE;
    }

    /// `g` = tan(pi * cutoff / sample rate)
    fn set_cutoff(&mut self, g: f32) {
        self.a1 = 1.0 / (1.0 + g * (g + 1.0 / self.q));
        self.a2 = g * self.a1;
        self.a3 = g * self.a2;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        if self.bypass {
            return x;
        }
        let x = x * self.gain;
        let v3 = x - self.ic2;
        // The chip's band and low registers saturate, so resonance peaks clip.
        let limit = self.limit;
        let v1 = (self.a1 * self.ic1 + self.a2 * v3).clamp(-limit, limit);
        let v2 = (self.ic2 + self.a2 * self.ic1 + self.a3 * v3).clamp(-limit, limit);
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        let y = if self.highpass {
            x - v1 / self.q - v2
        } else {
            v2
        };
        y.clamp(-limit, limit)
    }
}

/// Chip sample clock: every K015 phase and time counter advances once per output sample.
const K015_CLOCK_HZ: f32 = 44_100.0;

/// K015-FP LFO speed byte -> Hz. The byte is a minifloat (3-bit exponent, 4-bit mantissa) added
/// to a 22-bit phase counter every sample. Vibrato on hardware recordings agrees within 0.5 %:
/// speed 90 -> 4.37 Hz (measured 4.36), 91 -> 4.54 (4.53), 93 -> 4.88 (4.88).
///
/// The mantissa keeps its hidden one at exponent 0 too, so the slowest cycle takes 11.9 s. Held
/// notes of two pads at speed 5 fit a cycle of 9.06 s, 10.5 units; a plain mantissa gives 19 s.
pub fn k015_lfo_hz(speed: u8) -> f32 {
    let (exp, mant) = (speed >> 4 & 7, f32::from(speed & 0x0F));
    let units = 0.5 * (16.0 + mant) * f32::from(1u8 << exp);
    units * (K015_CLOCK_HZ / (1u32 << 22) as f32)
}

/// K015-FP LFO pitch-depth byte -> peak swing in cents, as measured on hardware recordings.
///
/// Small depths are linear at 3 steps of the 1/256-semitone pitch register (24 factory presets,
/// codes 7..18). Larger ones grow much faster: the Creaturz patch swings about 205 cents at code
/// 60 and 610 at code 107, and code 127 is one octave (its sawtooth climbs 1060 cents/s at speed
/// 37). Code 24 is a weaker reading, from Raphael. Between points the swing is interpolated on a
/// log scale; how the chip derives it is not known.
const LFO_CENTS: [(f32, f32); 5] = [
    (16.0, 18.75),
    (24.0, 43.0),
    (60.0, 205.0),
    (107.0, 610.0),
    (127.0, 1200.0),
];

fn k015_lfo_cents(depth: u8) -> f32 {
    let d = f32::from(depth.min(127));
    let (d0, c0) = LFO_CENTS[0];
    if d <= d0 {
        return d * c0 / d0;
    }
    LFO_CENTS
        .windows(2)
        .find(|w| d <= w[1].0)
        .map_or(LFO_CENTS[4].1, |w| {
            let ((d0, c0), (d1, c1)) = (w[0], w[1]);
            c0 * (c1 / c0).powf((d - d0) / (d1 - d0))
        })
}

/// The LFO at phase `ph`, or `None` for the random wave.
fn lfo_wave(wave: u8, ph: f32) -> Option<f32> {
    Some(match wave {
        1 => 1.0 - 4.0 * ((ph + 0.25).fract() - 0.5).abs(), // triangle
        // Square: Modula flips by one octave at full depth, half the travel of the sawtooth.
        // Whether the played pitch is the lower end, the upper or the middle is not known;
        // the lower end is assumed.
        3 => f32::from(u8::from(ph < 0.5)),
        4 => 2.0 * ph - 1.0,                     // sawtooth, rising
        5 => (ph * std::f32::consts::TAU).sin(), // sine
        _ => return None,
    })
}

impl AdditiveVoice {
    /// Load both filter stages and the cutoff ramp from the key-on bytes.
    fn start_dcf(&mut self, sr: f32, tables: &IfftTables) {
        let ko = &self.k015_keyon;
        self.dcf_stage = DcfStage::pair_from_registers([ko[9], ko[10]], tables);
        self.dcf_highpass = self.dcf_stage[0].highpass;
        (self.dcf_ramp, self.dcf_code) = if (ko[9] & 0x40) != 0 {
            (DcfRamp::Attack(0.0), f32::from(ko[11]))
        } else {
            (DcfRamp::Off, f32::from(self.k015_voice[3]))
        };
        self.dcf_cutoff_hz = f32::NAN; // new stages: force a coefficient update
        self.update_dcf_coeffs(sr, tables);
    }

    /// Advance the cutoff by `n` samples: hardware ramp, or smoothing towards the live register.
    fn advance_dcf(&mut self, n: usize, smooth: f32, sr: f32, tables: &IfftTables) {
        let ticks = n as f32 * OS_TICK_HZ / sr;
        let ko = &self.k015_keyon;
        let lerp = |a: u8, b: u8, t: f32| f32::from(a) + (f32::from(b) - f32::from(a)) * t;
        match self.dcf_ramp {
            DcfRamp::Attack(p) => {
                let p = p + k015_ramp_per_tick(ko[12]) * ticks;
                self.dcf_code = lerp(ko[11], ko[13], p.min(1.0));
                self.dcf_ramp = if p < 1.0 {
                    DcfRamp::Attack(p)
                } else {
                    DcfRamp::Decay1(0.0)
                };
            }
            DcfRamp::Decay1(p) => {
                let p = p + k015_ramp_per_tick(ko[14]) * ticks;
                self.dcf_code = lerp(ko[13], ko[15], p.min(1.0));
                self.dcf_ramp = if p < 1.0 {
                    DcfRamp::Decay1(p)
                } else {
                    DcfRamp::Off
                };
            }
            DcfRamp::Off => {
                let live = f32::from(self.k015_voice[3]);
                self.dcf_code += (live - self.dcf_code) * smooth;
            }
        }
        self.update_dcf_coeffs(sr, tables);
    }

    fn update_dcf_coeffs(&mut self, sr: f32, tables: &IfftTables) {
        let code = (self.dcf_code + self.lfo_cut_steps).clamp(0.0, 255.0);
        let i = code as usize;
        let (a, b) = (
            tables.dcf_cutoff_lut[i],
            tables.dcf_cutoff_lut[(i + 1).min(255)],
        );
        let hz = a + (b - a) * code.fract();
        if hz == self.dcf_cutoff_hz {
            return;
        }
        self.dcf_cutoff_hz = hz;
        for stage in &mut self.dcf_stage {
            let hz = (hz * stage.tune).clamp(20.0, sr * 0.45);
            stage.set_cutoff((PI * hz / sr).tan());
            stage.set_limit(hz);
        }
    }

    /// Restart the volume from silence, on the hardware ramp when key-on byte 17 enables it.
    fn start_dca(&mut self) {
        self.dca_gain = 0.0;
        self.attack_gain = 1.0;
        self.dca_ramp = if (self.k015_keyon[0x11] & 0x80) != 0 {
            DcaRamp::Attack(0.0)
        } else {
            DcaRamp::Off
        };
    }

    /// Volume to reach by the end of the next `n` samples, including the LFO tremolo.
    ///
    /// The hardware attack ramp acts ahead of the filter as `attack_gain`, in steps, while the volume
    /// itself sits at the peak behind the filter. In the recordings the start of a note clicks where
    /// the filter is bypassed (A074) and hardly does behind a low cutoff (A038, A044), yet a resonant
    /// filter is driven just as hard whatever the volume (A054).
    fn advance_dca(&mut self, n: usize, sr: f32, tables: &IfftTables) -> f32 {
        let ticks = n as f32 * OS_TICK_HZ / sr;
        let gain = |code: u8| tables.dca_gain_lut[usize::from(code & 0x7F)];
        let [rate, peak, decay_rate, decay_level] =
            [0x11, 0x12, 0x13, 0x14].map(|i: usize| self.k015_keyon[i]);
        match self.dca_ramp {
            DcaRamp::Attack(p) => {
                let p = p + k015_dca_ramp_per_tick(rate) * ticks;
                self.dca_ramp = if p < 1.0 {
                    DcaRamp::Attack(p)
                } else {
                    DcaRamp::Decay(0.0)
                };
                self.attack_gain = p.min(1.0);
                self.dca_gain = gain(peak) * self.lfo_dca_mul;
                self.dca_gain
            }
            DcaRamp::Decay(p) => {
                let p = p + k015_dca_ramp_per_tick(decay_rate) * ticks;
                self.dca_ramp = if p < 1.0 {
                    DcaRamp::Decay(p)
                } else {
                    DcaRamp::Off
                };
                (gain(peak) + (gain(decay_level) - gain(peak)) * p.min(1.0)) * self.lfo_dca_mul
            }
            DcaRamp::Off => {
                // An attack cut short goes on from the level it had reached
                self.dca_gain *= self.attack_gain;
                self.attack_gain = 1.0;
                self.dca_target * self.lfo_dca_mul
            }
        }
    }

    /// Advance the K015-FP hardware LFO by `dt` seconds and refresh its pitch/cutoff/DCA multipliers.
    ///
    /// The oscillator restarts from phase 0 at key-on, waits for the onset delay, then depth fades
    /// in linearly while the speed rises from `1 - fade_speed / 64` of its setting. The fade-in
    /// counts units of 2048 samples and the delay units of 4096. The delay is measured on two
    /// K5000S pads at code 36, and agrees with a held Lumino note at code 83 whose tremolo starts
    /// 7.5 to 7.8 s after key-down. Short codes are too short to tell in the recordings.
    fn tick_lfo(&mut self, dt: f32, moves: &LfoMoves) {
        const DELAY_SECONDS: f32 = 4096.0 / K015_CLOCK_HZ;
        const FADE_SECONDS: f32 = 2048.0 / K015_CLOCK_HZ;
        let wave = self.k015_keyon[0x15];
        let speed = self.k015_voice[4] & 0x7F;
        let cents = (k015_lfo_cents(self.k015_voice[2]) + moves.cents).max(0.0);
        let dca_raw = self.k015_voice[6];
        let dcf_dep = (f32::from(self.k015_keyon[0x10] & 0x7F) + moves.growl).max(0.0);
        let dca_dep = (f32::from(dca_raw & 0x3F) / 32.0 + moves.tremolo).max(0.0);
        // Key-on bytes 0xF6..0xF8: bit 7 enables, bits 0..6 are the value
        let [delay, fade, fade_speed] =
            [0x16, 0x17, 0x18].map(|i: usize| u32::from(self.k015_keyon[i] & 0x7F));
        let (delay, fade) = (delay as f32, fade as f32);
        self.lfo_time += dt;
        let t = self.lfo_time - delay * DELAY_SECONDS;
        let unused = cents == 0.0 && dcf_dep == 0.0 && (dca_raw & 0x7F) == 0 && dca_dep == 0.0;
        if t <= 0.0 || unused {
            if moves.listen {
                let hz = k015_lfo_hz(speed) * moves.speed;
                let prev = self.lfo_idle_phase;
                self.lfo_idle_phase = (prev + hz * dt).fract();
                let ph = self.lfo_idle_phase;
                self.lfo_value = if t <= 0.0 {
                    self.lfo_idle_phase = 0.0;
                    0.0
                } else {
                    lfo_wave(wave, ph).unwrap_or_else(|| {
                        if ph < prev {
                            -0.7 * self.lfo_value - 0.5 * (ph * 97.0).sin()
                        } else {
                            self.lfo_value
                        }
                    })
                };
            }
            self.lfo_pitch_mul = 1.0;
            self.lfo_cut_steps = 0.0;
            self.lfo_dca_mul = 1.0;
            return;
        }
        let fade_in = if fade > 0.0 {
            (t / (fade * FADE_SECONDS)).min(1.0)
        } else {
            1.0
        };
        let start_speed = 1.0 - fade_speed as f32 / 64.0;
        let hz = moves.speed * k015_lfo_hz(speed) * (start_speed + (1.0 - start_speed) * fade_in);
        let prev = self.lfo_phase;
        self.lfo_phase = (self.lfo_phase + hz * dt.min(t)).fract();
        let ph = self.lfo_phase;
        let l = lfo_wave(wave, ph).unwrap_or_else(|| {
            // Random: one value per cycle, the first drawn at key-on. In the Meltonin
            // recording notes start off their semitone and hold that pitch for a cycle.
            // The generator itself is not decoded: the first four notes measured all sit
            // about half a semitone flat, later ones differ, so the chip's sequence may
            // not be random at key-on, and scores do not tell the variants apart.
            if ph < prev {
                self.draw_lfo_rand();
            }
            self.lfo_rand
        });
        let lg = l * fade_in;
        self.lfo_value = lg;
        self.lfo_pitch_mul = f64::from(cents * lg / 1200.0).exp2();
        // DCF depth in cutoff-byte steps (32 steps per octave).
        self.lfo_cut_steps = dcf_dep * lg;
        let dca_l = if (dca_raw & 0x80) != 0 { -lg } else { lg };
        // The wave swings the volume between full and, at full depth, silence. Held notes of two
        // pads follow this through the trough, 20 to 27 dB down; a wave whose rising half leaves
        // the volume alone fits them worse. That the volume is full during the delay is assumed.
        let dip = 0.5 * (fade_in - dca_l);
        self.lfo_dca_mul = 1.0 - dca_dep.min(1.0) * dip.clamp(0.0, 1.0);
    }

    fn restart_lfo(&mut self) {
        self.lfo_phase = 0.0;
        self.lfo_time = 0.0;
        self.draw_lfo_rand();
    }

    fn draw_lfo_rand(&mut self) {
        let mut x = self.lfo_noise ^ (self.chip_voice as u32).wrapping_mul(0x9E37_79B9);
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.lfo_noise = x;
        self.lfo_rand = (x >> 8) as f32 / 8_388_608.0 - 1.0;
    }

    #[inline]
    fn sync_pitch_from_k015(&mut self, sr: f64) {
        // K015-FP pitch: vbytes[1] = semitones, vbytes[0] = 1/256 semitone.
        // Calibrated against PowerK5K Src 4 (coarse=0, fine=0, C4=MIDI 60 -> 0x41.3d = 65.23828125).
        let pitch_fp = (self.k015_voice[1] as f64) + (self.k015_voice[0] as f64) / 256.0;
        self.freq_hz = 440.0 * 2.0f64.powf((pitch_fp - 74.23828125) / 12.0);
        self.phase_inc = (self.freq_hz / sr) * (IFFT_SIZE as f64);
        // Re-evaluate Nyquist harmonic bandlimiting whenever live pitch bend/vibrato/portamento shifts >0.5%
        if self.is_additive
            && (self.freq_hz - self.last_ifft_freq_hz).abs() > self.last_ifft_freq_hz * 0.005
        {
            self.env_settled = false;
        }
    }

    #[inline]
    fn sync_from_k015(&mut self, sr: f64, tables: &IfftTables) {
        self.sync_pitch_from_k015(sr);
        self.dca_target = tables.dca_gain_lut[(self.k015_voice[5] & 0x7F) as usize];
    }

    /// Decode true K015-FP hardware stereo pan from `k015_keyon[0x1A]` (`0x00` = L, `0x7D..0x7F` = C, `0xFE` = R).
    /// The code shares out the power linearly: off-centre voices in 16 recorded presets sit 1.8 dB rms from
    /// this law and 3.5 dB from a sine/cosine one.
    #[inline]
    fn sync_pan_from_k015(&mut self) {
        let pan_norm = (self.k015_keyon[0x1A] as f32 * (1.0 / 254.0)).clamp(0.0, 1.0);
        self.pan_l = (1.0 - pan_norm).sqrt();
        self.pan_r = pan_norm.sqrt();
    }

    /// Decode the formant registers. LFO shapes need no special case: the OS programs them as
    /// looping envelopes (triangle: +depth/-depth with Loop 1; sawtooth: Loop 2 with an instant
    /// return; random: the CPU rewrites the D2 level live).
    fn sync_formant_regs(&mut self) {
        let r = &self.k018_regs;
        self.ff_bias_base = f32::from(r[5] as i16) * (1.0 / 256.0);
        self.ff_mod_depth = k018_signed7((r[4] >> 8) & 0x7F);
        for i in 0..4 {
            self.ff_env_l[i] = k018_signed7((r[6 + i] >> 8) & 0x7F);
            self.ff_env_r[i] = k018_rate8_to_slope(r[6 + i]);
        }
        self.ff_env_loop = match ((r[7] & 0x8000) != 0, (r[8] & 0x8000) != 0) {
            (true, true) => HarmLoop::Loop1,
            (false, true) => HarmLoop::Loop2,
            _ => HarmLoop::Off,
        };
        // The OS gives the random LFO this rate and rewrites the level of Decay 2 on its timer.
        if (r[8] & 0xFF) > K018_TOP_RATE {
            self.ff_env_loop = HarmLoop::Loop1;
            self.ff_env_r[HarmStage::Decay1 as usize] = K018_BOUNCE_SLOPE;
            self.ff_env_r[HarmStage::Sustain as usize] = K018_BOUNCE_SLOPE;
        }
    }

    /// Load 64-harmonic spectrum, 128-band Formant Filter, and 4-stage harmonic envelope rates
    /// directly from K018-FP shared RAM (`0x00800400..0x008183FF`) and `regs[0..10]`.
    fn load_k018_state(&mut self, k018_ram: &[u8], sr: f32, ifft: &IfftTables) {
        let page_soft = (self.k018_regs[0] & 0xFF) as usize;
        let page_loud = ((self.k018_regs[0] >> 8) & 0xFF) as usize;
        let page_ff = (self.k018_regs[2] & 0xFF) as usize;
        let rate_blk = (self.k018_regs[3] & 0x7F) as usize;

        let off_soft = page_soft * 0x80;
        let off_loud = page_loud * 0x80;
        let off_ff = page_ff * 0x80;
        let off_rates = rate_blk * 0x200;

        self.sync_formant_regs();
        self.ff_env_val = 0.0;
        self.ff_env_stage = HarmStage::Attack;

        // Load 128-band Formant Filter table (0x00 = cut, 0xFE = 0 dB pass)
        for (b, slot) in self.ff_table.iter_mut().enumerate() {
            // STMATE.SYS stores band `b` at byte `b ^ 1` (16-bit word, low band in the low byte)
            let raw = if ifft.ff_flat {
                0xFE
            } else {
                k018_ram.get(off_ff + (b ^ 1)).copied().unwrap_or(0xFE)
            };
            *slot = k018_formant_band_to_amp(raw);
        }

        // Reg 1: high byte = total gain (6-bit level), low byte = soft->loud morph amount, which
        // the OS computes from velocity and the patch's harmonic velocity depth.
        let vel_blend = (f32::from(self.k018_regs[1] & 0xFF) / 127.0).min(1.0);
        let total_gain = k018_lvl6_to_amp(usize::from(self.k018_regs[1] >> 8) & 63);
        // Reg 4 low byte: key-scaled level, same 7-bit code as the harmonic levels
        let ks_gain = k018_level7_to_amp(k018_level_byte((self.k018_regs[4] & 0xFF) as u8));
        // Hardware-verified K018-FP Morph Mode (STMATE.SYS 0x1744B0..0x1744EE):
        // When Harmonic Morph is active, CPU writes regs[0] = 0xAAAA and regs[3] |= 0x0300.
        // In this silicon mode, harmonic amplitudes come directly from the 4-stage harmonic
        // envelope target levels (w0..w3 bits 14..9 -> K018_EXP_LUT) rather than static Soft/Loud pages!
        let morph_mode =
            (page_soft == 0xAA && page_loud == 0xAA) || ((self.k018_regs[3] & 0x0300) == 0x0300);
        let mut max_h = 0usize;

        for h in 0..NUM_HARMONICS {
            let read_u16 = |base: usize, idx: usize| -> u16 {
                let p = base + idx * 2;
                if p + 1 < k018_ram.len() {
                    u16::from_be_bytes([k018_ram[p], k018_ram[p + 1]])
                } else {
                    0x0000
                }
            };

            // Soft/loud morph is a linear amplitude crossfade: in the Squared recording harmonic 15
            // (soft 43, loud 92) sits at -31..-38 dB, where a crossfade in dB would give <= -44.
            let base_amp = if morph_mode {
                1.0
            } else {
                let soft = k018_level7_to_amp(k018_level_byte((read_u16(off_soft, h) >> 8) as u8));
                let loud = k018_level7_to_amp(k018_level_byte((read_u16(off_loud, h) >> 8) as u8));
                soft + (loud - soft) * vel_blend
            };

            // Exact K018-FP 4-stage hardware envelope words from +0x200..+0x3FF (decoded from 0x175060..0x175376!):
            //   bits 14..9 = 6-bit target level (0..63 -> K018_EXP_LUT)
            //   bits  8..0 = 9-bit hardware rate code (0x1FF = instant/HOLD)
            //   bit  15    = loop flags: (w1.b15=1, w2.b15=1) = Loop 1; (w1.b15=0, w2.b15=1) = Loop 2
            let w_atk = read_u16(off_rates, h * 4);
            let w_d1 = read_u16(off_rates, h * 4 + 1);
            let w_d2 = read_u16(off_rates, h * 4 + 2);
            let w_rel = read_u16(off_rates, h * 4 + 3);

            self.harm_base[h] = base_amp * total_gain * ks_gain;
            let l1 = k018_lvl6_to_amp(((w_atk >> 9) & 0x3F) as usize);
            let l2 = k018_lvl6_to_amp(((w_d1 >> 9) & 0x3F) as usize);
            let l3 = k018_lvl6_to_amp(((w_d2 >> 9) & 0x3F) as usize);
            let l4 = k018_lvl6_to_amp(((w_rel >> 9) & 0x3F) as usize);

            self.harm_l1[h] = l1;
            self.harm_l2[h] = l2;
            self.harm_l3[h] = l3;
            self.harm_l4[h] = l4;
            self.harm_loop[h] = match ((w_d1 & 0x8000) != 0, (w_d2 & 0x8000) != 0) {
                (true, true) => HarmLoop::Loop1,
                (false, true) => HarmLoop::Loop2,
                _ => HarmLoop::Off,
            };

            let r_atk = ifft.rate9_lut[(w_atk & 0x1FF) as usize];
            let r_d1 = ifft.rate9_lut[(w_d1 & 0x1FF) as usize];
            let r_d2 = ifft.rate9_lut[(w_d2 & 0x1FF) as usize];
            let r_rel = ifft.rate9_lut[(w_rel & 0x1FF) as usize];
            self.harm_r_atk[h] = r_atk;
            self.harm_r_d1[h] = r_d1;
            self.harm_r_d2[h] = r_d2;
            self.harm_r_rel[h] = r_rel;

            self.harm_raw[h] = 0.0;
            self.harm_stage[h] = HarmStage::Attack;

            let peak = l1.max(l2).max(l3);
            if peak * self.harm_base[h] > 0.0 {
                max_h = h + 1;
            }
        }

        self.max_active_harm = max_h;
        self.harm_first = if self.k018_regs[1] & K018_HIGH_GROUP != 0 {
            NUM_HARMONICS
        } else {
            0
        };
        // No per-voice loudness normalisation: the hardware sums harmonics at their absolute
        // levels, so sparse spectra are quieter than dense ones and source balance is kept.
        self.harm_norm_scale = ifft.sum_scale;
        self.last_ff_bias = -999.0;
        self.env_settled = false;

        // Synthesize initial IFFT wavetable frame immediately so frame_prev == frame_curr
        self.hop_pos = 0;
        self.compute_next_ifft_frame(sr, ifft, None);
        self.frame_prev.copy_from_slice(&self.frame_curr);
    }

    /// Step to which the chip rounds the fade from the previous frame to the current one.
    fn fade_step(&self) -> f32 {
        let pairs = self.frame_prev.iter().zip(&self.frame_curr);
        let largest = pairs.fold(0.0f32, |max, (prev, curr)| max.max((curr - prev).abs()));
        if largest > 1e-9 {
            (largest.log2().ceil() - K018_FADE_BITS).exp2()
        } else {
            0.0
        }
    }

    /// Advance per-harmonic envelopes & Formant Filter modulation by one K018-FP frame (`k018_hop`
    /// samples) and run the 256-point Radix-2 IFFT to produce the next time-domain wavetable!
    #[inline]
    fn compute_next_ifft_frame(
        &mut self,
        sr: f32,
        ifft: &IfftTables,
        moves: Option<&HarmonicMoves>,
    ) {
        self.frame_prev.copy_from_slice(&self.frame_curr);

        // Advance Formant Filter LFO / 4-Stage Hardware Envelope modulation
        let hop_dt = k018_hop(sr) as f32 / sr;
        // A looping envelope, which is how the OS programs the formant LFO, goes on after key-off:
        // every released note of Frogs (A067) keeps pulsing until it has faded.
        if !self.gate && self.ff_env_loop == HarmLoop::Off {
            self.ff_env_stage = HarmStage::Release;
        }
        let step_dt = hop_dt / f32::from(K018_ENV_STEPS);
        let step_dt = moves.map_or(step_dt, |m| step_dt * m.formant_speed);
        let wait = std::mem::take(&mut self.ff_env_wait);
        for _ in wait..K018_ENV_STEPS {
            let stage = self.ff_env_stage;
            let delta = self.ff_env_l[stage as usize] - self.ff_env_val;
            let step = self.ff_env_r[stage as usize] * step_dt;
            // The margin keeps rounding errors from adding a step to a ramp of whole steps.
            if delta.abs() > step * 1.0001 {
                self.ff_env_val += step.copysign(delta);
            } else {
                self.ff_env_val += delta;
                self.ff_env_stage = stage.next(self.ff_env_loop);
            }
        }
        let depth = moves.map_or(self.ff_mod_depth, |m| {
            (self.ff_mod_depth + m.formant_depth).clamp(-1.0, 1.0)
        });
        let ff_mod = self.ff_env_val * depth * ifft.ff_mod_bands;

        let mut ff_bias = self.ff_bias_base + ff_mod;
        if let Some(moves) = moves {
            ff_bias += moves.formant;
            self.env_settled = false;
        }
        // Fast path: if all harmonic envelopes have settled AND formant bias hasn't moved, reuse current frame!
        if self.env_settled && (ff_bias - self.last_ff_bias).abs() < 0.02 {
            return;
        }
        self.last_ff_bias = ff_bias;
        self.last_ifft_freq_hz = self.freq_hz;

        let nyquist = (sr as f64) * 0.44;
        let scale = self.harm_norm_scale;
        let max_h = self.max_active_harm;
        let first = self.harm_first;

        let mut shaped = [0.0f32; NUM_HARMONICS];
        let mut active_h = 0usize;
        let mut all_settled = true;

        for (h, slot) in shaped.iter_mut().enumerate().take(max_h) {
            // Exact frequency-domain brick-wall bandlimiting before IFFT -> ZERO aliasing!
            let mut h_freq = self.freq_hz * ((first + h + 1) as f64);
            if let Some(moves) = moves {
                h_freq *= moves.raise;
            }
            if h_freq >= nyquist {
                break;
            }

            // Exponential approach; a stage ends within one LSB of its target.
            let stage = self.harm_stage[h];
            let (tgt, r) = match stage {
                HarmStage::Attack => (self.harm_l1[h], self.harm_r_atk[h]),
                HarmStage::Decay1 => (self.harm_l2[h], self.harm_r_d1[h]),
                HarmStage::Sustain => (self.harm_l3[h], self.harm_r_d2[h]),
                HarmStage::Release => (self.harm_l4[h], self.harm_r_rel[h]),
            };
            let r = moves.map_or(r, |m| (r * m.speed).min(1.0));
            let mut next = self.harm_raw[h] + (tgt - self.harm_raw[h]) * r;
            if (tgt - next).abs() <= K018_ENV_EPS {
                next = tgt;
                self.harm_stage[h] = stage.next(self.harm_loop[h]);
            }
            if next != self.harm_raw[h] || self.harm_stage[h] != stage {
                all_settled = false;
            }
            self.harm_raw[h] = next;

            // Apply K018-FP 128-Band Formant Filter (1 band per semitone, precomputed log2 table!)
            let band_f = (ff_bias + ifft.partial_semitones[first + h]) * ifft.ff_band_per_st
                + ifft.ff_band_offset;
            // Below band 0 the first band holds; above band 127 the harmonic is cut. Recordings of
            // Power Bass and Plastic show the resulting fixed-frequency band limit.
            let ff_gain = if band_f >= 128.0 {
                0.0
            } else if band_f <= 0.0 {
                self.ff_table[0]
            } else if band_f >= 127.0 {
                self.ff_table[127]
            } else {
                let b0 = band_f as usize;
                let frac = band_f - (b0 as f32);
                self.ff_table[b0] + (self.ff_table[b0 + 1] - self.ff_table[b0]) * frac
            };

            let mut amp = next * self.harm_base[h] * ff_gain * scale;
            if let Some(moves) = moves {
                amp *= moves.level(first + h + 1);
            }
            if amp > 1e-6 {
                *slot = amp;
                active_h = h + 1;
            }
        }

        // Without the moves the harmonics have to be worked out once more.
        self.env_settled = all_settled && moves.is_none();
        self.dbg_shaped = shaped;

        if active_h > 0 {
            ifft.synthesize_frame(&shaped, active_h, first, &mut self.frame_curr);
            // The chip sums the harmonics in fixed point and saturates.
            let limit = ifft.clip_level * scale;
            for s in &mut self.frame_curr {
                *s = s.clamp(-limit, limit);
            }
        } else {
            self.frame_curr.fill(0.0);
        }
    }
}

#[derive(Clone)]
pub struct K5000Synth {
    pub sample_rate: f32,
    pub voices: Vec<AdditiveVoice>,
    ifft: IfftTables,
    pub fx: K5000EffectsRack,
    pub enable_fx: bool,
    /// Optional external PCM Sample ROM (16-bit signed big-endian samples, wired to K015-FP)
    pub pcm_rom: Option<Vec<i16>>,
    pub trace: bool,
    pub last_midi_velocity: u8,
    pub keyon_count: u64,
    pub keyoff_count: u64,
    pub additive_keyons: u64,
    pub pcm_keyons: u64,
    /// Active voice bitmask reported back to K015-FP Chip 0 (bits 0..31 -> 0x0900FC..FF)
    /// and Chip 1 (bits 32..63 -> 0x0B00FC..FF).
    pub active_mask: u64,
    /// Voices triggered since the CPU clock was last advanced
    new_keyons: u64,
    /// Samples since the start of the K018's current frame. Its clock runs freely: in the recording
    /// of Frogs, notes show two different pulse patterns, as they start on an even or an odd step.
    k018_clock: usize,
    /// CPU cycles executed since the last rendered block
    block_cycles: u64,
    /// Bitmask of voices with non-zero de-click tails
    pub tail_mask: u64,
}

impl K5000Synth {
    pub fn new(sample_rate: f32) -> Self {
        let mut voices = Vec::with_capacity(NUM_VOICES);
        for v in 0..NUM_VOICES {
            voices.push(AdditiveVoice {
                chip_voice: v,
                ..AdditiveVoice::default()
            });
        }
        Self {
            sample_rate,
            voices,
            ifft: IfftTables::new(sample_rate),
            fx: K5000EffectsRack::new(sample_rate),
            enable_fx: true,
            pcm_rom: None,
            trace: false,
            last_midi_velocity: 100,
            keyon_count: 0,
            keyoff_count: 0,
            additive_keyons: 0,
            pcm_keyons: 0,
            active_mask: 0,
            new_keyons: 0,
            block_cycles: 0,
            k018_clock: 0,
            tail_mask: 0,
        }
    }

    pub fn load_pcm_rom_bytes(&mut self, bytes: &[u8]) {
        let samples: Vec<i16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| i16::from_be_bytes(c))
            .collect();
        self.pcm_rom = Some(samples);
    }

    pub fn reset_voices(&mut self) {
        for v in &mut self.voices {
            v.active = false;
            v.gate = false;
            v.am_role = AmRole::None;
            v.tail_l = 0.0;
            v.tail_r = 0.0;
            v.last_l = 0.0;
            v.last_r = 0.0;
        }
        self.active_mask = 0;
        self.tail_mask = 0;
        self.fx.reset();
    }

    /// Called when CPU writes to K015-FP trigger port `0x080003` (chip 0) or `0x0A0003` (chip 1).
    pub fn on_k015_trigger(
        &mut self,
        chip: usize,
        ctrl0: u8,
        val: u8,
        k015_ram: &[u8; 0x100],
        k018_ram: &[u8],
    ) {
        if chip >= 2 {
            return;
        }
        let chip_v = (val & 0x1F) as usize;
        let v = chip * VOICES_PER_CHIP + chip_v;
        let is_off = (val & 0x80) != 0;

        let voice = &mut self.voices[v];
        let voff = chip_v * 7;
        voice.k015_voice.copy_from_slice(&k015_ram[voff..voff + 7]);

        if is_off {
            self.keyoff_count += 1;
            // The voice fades out through the smoothed volume. When the OS takes over a sounding voice
            // it writes volume 0, triggers this, and waits 3 to 4 ms before the new key-on.
            voice.gate = false;
            voice.dca_fall = DCA_SLEW;
            voice.dca_ramp = DcaRamp::Off;
            voice.dca_target = 0.0;
            if self.trace {
                println!(
                    "[K015 ch{} v{:02}] HARD OFF ctrl0={:02x}",
                    chip, chip_v, ctrl0
                );
            }
            return;
        }

        self.keyon_count += 1;
        self.new_keyons |= 1u64 << v;
        let steps = usize::from(K018_ENV_STEPS);
        voice.ff_env_wait = (self.k018_clock * steps / k018_hop(self.sample_rate)) as u8;
        voice.dca_fall = DCA_FALL;
        voice.start_delay = 0;
        voice.k015_keyon.copy_from_slice(&k015_ram[0xE0..0x100]);
        voice.fx_bus = usize::from(voice.k015_keyon[0] & 3);

        // Bit 6 (0x40) of stage[0] (0x0900E0) = K018-FP Additive ASIC source (chip 0 only)!
        let is_additive = chip == 0 && (voice.k015_keyon[0] & 0x40) != 0;
        voice.is_additive = is_additive;

        // K015-FP amplitude modulation flags (verified on STMATE.SYS):
        //   bit 3 (0x08) on even voice 2k   = AM Modulator
        //   bit 4 (0x10) on odd voice  2k+1 = AM Carrier
        voice.am_role = if (voice.k015_keyon[0] & 0x08) != 0 && (v & 1) == 0 {
            AmRole::Modulator
        } else if (voice.k015_keyon[0] & 0x10) != 0 && (v & 1) == 1 {
            AmRole::Carrier
        } else {
            AmRole::None
        };

        if voice.active {
            voice.tail_l += voice.last_l;
            voice.tail_r += voice.last_r;
            voice.last_l = 0.0;
            voice.last_r = 0.0;
            self.tail_mask |= 1u64 << v;
        }

        if !is_additive {
            self.pcm_keyons += 1;
            if self.pcm_rom.is_some() {
                // K015-FP hardware PCM key-on staging (copied from 0x0D2C6C/0x0D5A9C by STMATE.SYS @ 0x115046..0x115092):
                //   stage[0] bit 7 = loop enable
                //   stage[1..4]    = 24-bit sample start index in PCM ROM
                //   stage[4..6]    = 16-bit sample/loop length (see `sample_len`)
                voice.pcm_loop = (voice.k015_keyon[0] & 0x80) != 0;
                voice.pcm_addr = ((voice.k015_keyon[1] as u32) << 16)
                    | ((voice.k015_keyon[2] as u32) << 8)
                    | (voice.k015_keyon[3] as u32);
                let length = u16::from_be_bytes([voice.k015_keyon[4], voice.k015_keyon[5]]);
                voice.pcm_len = sample_len(length) as u32;
                voice.pcm_pos = 0.0;
                voice.active = voice.pcm_len > 0;
                voice.gate = voice.active;
                voice.age_samples = 0;
                voice.silent_samples = 0;
                voice.restart_lfo();
                voice.start_dca();
                voice.sync_from_k015(self.sample_rate as f64, &self.ifft);
                voice.start_dcf(self.sample_rate, &self.ifft);
                voice.sync_pan_from_k015();
                if voice.active {
                    self.active_mask |= 1u64 << v;
                } else {
                    voice.am_role = AmRole::None;
                    self.active_mask &= !(1u64 << v);
                }
                if self.trace {
                    println!(
                        "[K015 ch{} PCM v{:02}] ON  freq={:7.2}Hz dca={:3} cut={:5.0}Hz addr=0x{:06X} len={} loop={} pan=0x{:02X} am={:?}",
                        chip,
                        chip_v,
                        voice.freq_hz,
                        voice.k015_voice[5],
                        voice.dcf_cutoff_hz,
                        voice.pcm_addr,
                        voice.pcm_len,
                        voice.pcm_loop,
                        voice.k015_keyon[0x1A],
                        voice.am_role
                    );
                }
            } else {
                // Authentic silicon: no external PCM ROM loaded -> keep PCM source silent
                voice.active = false;
                voice.gate = false;
                voice.am_role = AmRole::None;
                self.active_mask &= !(1u64 << v);
            }
            return;
        }

        self.additive_keyons += 1;
        voice.active = true;
        voice.gate = true;
        voice.age_samples = 0;
        voice.silent_samples = 0;
        voice.restart_lfo();
        voice.phase = 0.0;
        self.active_mask |= 1u64 << v;

        // Snapshot K018-FP per-voice control registers (`0x800000 + r*0x40 + v*2`)
        for (r, slot) in voice.k018_regs.iter_mut().enumerate() {
            let off = r * 0x40 + chip_v * 2;
            if off + 1 < k018_ram.len() {
                *slot = u16::from_be_bytes([k018_ram[off], k018_ram[off + 1]]);
            }
        }

        voice.sync_from_k015(self.sample_rate as f64, &self.ifft);
        voice.start_dca();
        voice.start_dcf(self.sample_rate, &self.ifft);
        voice.load_k018_state(k018_ram, self.sample_rate, &self.ifft);
        voice.sync_pan_from_k015();

        if self.trace {
            println!(
                "[K018 v{:02}] ON  freq={:7.2}Hz dca={:3} cut={:5.0}Hz Q={:.2} harms={:2} ff_depth={:.2} ff_bias={:.0} pan=0x{:02X} am={:?}",
                v,
                voice.freq_hz,
                voice.k015_voice[5],
                voice.dcf_cutoff_hz,
                voice.dcf_stage[0].q,
                voice.max_active_harm,
                voice.ff_mod_depth,
                voice.ff_bias_base,
                voice.k015_keyon[0x1A],
                voice.am_role
            );
        }
    }

    /// Update live per-voice K015-FP registers (pitch, DCF cutoff/res, DCA volume) with
    /// O(1) per-register dispatch and static LUTs (zero redundant `powf()` calls!).
    #[inline]
    pub fn on_k015_voice_write(&mut self, chip: usize, offset: usize, val: u8) {
        if chip >= 2 || offset >= VOICES_PER_CHIP * 7 {
            return;
        }
        let v = chip * VOICES_PER_CHIP + (offset / 7);
        let reg = offset % 7;
        let voice = &mut self.voices[v];
        if voice.k015_voice[reg] == val {
            return;
        }
        voice.k015_voice[reg] = val;
        if !voice.active {
            return;
        }
        match reg {
            0 | 1 => voice.sync_pitch_from_k015(self.sample_rate as f64),
            5 => voice.dca_target = self.ifft.dca_gain_lut[(val & 0x7F) as usize],
            _ => {}
        }
    }

    /// Called when FR30 CPU writes K018-FP control registers (`0x800000..0x8002FF`).
    #[inline]
    pub fn on_k018_ctrl_write(&mut self, offset: usize, k018_ram: &[u8]) {
        if offset >= 0x300 {
            return;
        }
        let reg = offset / 0x40;
        let v = (offset % 0x40) / 2;
        if reg >= 12 || v >= VOICES_PER_CHIP {
            return;
        }
        let word_off = reg * 0x40 + v * 2;
        if word_off + 1 >= k018_ram.len() {
            return;
        }
        let val = u16::from_be_bytes([k018_ram[word_off], k018_ram[word_off + 1]]);
        let voice = &mut self.voices[v];
        let old = voice.k018_regs[reg];
        voice.k018_regs[reg] = val;

        if !voice.active {
            return;
        }

        match reg {
            // Reg 3 (`0x8000C0 + v*2`): bit 7 = Gate!
            3 => {
                let was_gate = (old & 0x0080) != 0;
                let now_gate = (val & 0x0080) != 0;
                if was_gate && !now_gate {
                    voice.gate = false;
                    voice.env_settled = false;
                    for h in 0..voice.max_active_harm {
                        voice.harm_stage[h] = HarmStage::Release;
                    }
                }
            }
            // Reg 4 (`0x800100 + v*2`): bit 15 = K018 voice run/mute flag (cleared at 0x1742f6)
            4 => {
                voice.sync_formant_regs();
                let was_run = (old & 0x8000) != 0;
                let now_run = (val & 0x8000) != 0;
                if was_run && !now_run && voice.gate {
                    voice.gate = false;
                    voice.env_settled = false;
                    for h in 0..voice.max_active_harm {
                        voice.harm_stage[h] = HarmStage::Release;
                    }
                }
            }
            // Regs 5..9: formant bias and envelope, rewritten live by LFO / aftertouch / CC
            5..=9 => voice.sync_formant_regs(),
            _ => {}
        }
    }

    /// Advance the CPU clock inside the current block. A voice starts on the sample its trigger was
    /// written, so the sources of one note keep the sub-millisecond offset the OS gives them.
    #[inline]
    pub fn advance_cpu(&mut self, cycles: u32) {
        self.block_cycles += u64::from(cycles);
        let mut keyed = std::mem::take(&mut self.new_keyons);
        while keyed != 0 {
            let v = keyed.trailing_zeros() as usize;
            keyed &= keyed - 1;
            self.voices[v].start_delay =
                (self.block_cycles as f64 / CPU_CYCLES_PER_SAMPLE) as usize;
        }
    }

    /// Render a block of `n` stereo samples using voice-outer / sample-inner L1-cache-friendly
    /// sparse active-voice bitmask iteration, with hardware K015-FP amplitude modulation between
    /// paired even/odd voices (`2k` Modulator -> `2k+1` Carrier).
    pub fn render_block(&mut self, out: &mut [(f32, f32)]) {
        self.render::<false>(out, None);
    }

    /// Renders like [`render_block`](Self::render_block), with what is plugged into the patchbay.
    ///
    /// [`Patchbay::follow`] has to know the voices, and the cables have to be as long as the block.
    pub fn render_patched(&mut self, out: &mut [(f32, f32)], bay: &mut Patchbay) {
        for played in &mut bay.played {
            played.fill(0.0);
        }
        self.render::<true>(out, Some(bay));
    }

    /// `PATCHED` is whether there is a patchbay, and leaves its code out of the plain renderer.
    fn render<const PATCHED: bool>(
        &mut self,
        out: &mut [(f32, f32)],
        mut bay: Option<&mut Patchbay>,
    ) {
        self.block_cycles = 0;
        let sr = self.sample_rate;
        let hop = k018_hop(sr);
        let inv_hop = 1.0 / hop as f32;

        let out_len = out.len();
        self.k018_clock = (self.k018_clock + out_len) % hop;
        for (part, chunk) in out.chunks_mut(64).enumerate() {
            let first = part * 64;
            let n = chunk.len();
            let mut bus_l = [[0.0f32; 64]; FX_BUSES];
            let mut bus_r = [[0.0f32; 64]; FX_BUSES];
            let mut am_mod_buf = [0.0f32; 64];
            let mut am_mod_voice: usize = usize::MAX;
            // Precompute cutoff smoothing factor once per chunk (avoids per-voice `powi`)
            let cut_alpha = if n == 64 {
                0.401_942_2_f32 // 1.0 - 0.992^64
            } else if n == 32 {
                0.226_654_8_f32 // 1.0 - 0.992^32
            } else {
                1.0 - 0.992f32.powi(n as i32)
            };

            // 1. Drain active de-click tails via bitmask
            let mut tm = self.tail_mask;
            while tm != 0 {
                let v = tm.trailing_zeros() as usize;
                tm &= tm - 1;
                let voice = &mut self.voices[v];
                let (buf_l, buf_r) = (&mut bus_l[voice.fx_bus], &mut bus_r[voice.fx_bus]);
                let mut tl = voice.tail_l;
                let mut tr = voice.tail_r;
                for i in 0..n {
                    buf_l[i] += tl;
                    buf_r[i] += tr;
                    tl *= 0.985;
                    tr *= 0.985;
                }
                if tl.abs() <= 1e-6 && tr.abs() <= 1e-6 {
                    voice.tail_l = 0.0;
                    voice.tail_r = 0.0;
                    self.tail_mask &= !(1u64 << v);
                } else {
                    voice.tail_l = tl;
                    voice.tail_r = tr;
                }
            }

            // 2. Render each active voice in ascending index order (ensures AM modulator 2k runs before carrier 2k+1!)
            let active_snapshot = self.active_mask;
            let mut am = active_snapshot;
            while am != 0 {
                let v = am.trailing_zeros() as usize;
                am &= am - 1;

                // Hardware K015-FP AM modulator (even voice 2k) is ALWAYS muted from direct mix,
                // even if its paired odd carrier (2k+1) decays before it. The carrier stays audible:
                // Nilfisk plays through a modulator at volume 0, and DaLead and FFBass keep the
                // carrier's own spectrum and pan.
                let is_am_mod_role = self.voices[v].am_role == AmRole::Modulator;
                let is_am_mod_active = is_am_mod_role
                    && (v + 1) < NUM_VOICES
                    && (active_snapshot & (1u64 << (v + 1))) != 0
                    && self.voices[v + 1].am_role == AmRole::Carrier;
                let has_am_mod =
                    self.voices[v].am_role == AmRole::Carrier && am_mod_voice == v.wrapping_sub(1);

                let voice = &mut self.voices[v];
                let start = voice.start_delay;
                if start >= n {
                    // Triggered while no audio was being rendered, or in a later chunk
                    voice.start_delay = if start < out_len { start - n } else { 0 };
                    continue;
                }
                voice.start_delay = 0;
                let (buf_l, buf_r) = (&mut bus_l[voice.fx_bus], &mut bus_r[voice.fx_bus]);
                let moves = match bay.as_deref() {
                    Some(bay) if PATCHED => bay.moves(v, first),
                    _ => Moves::default(),
                };
                let lfo_moves = if PATCHED {
                    LfoMoves::of(&moves, true)
                } else {
                    LfoMoves::NONE
                };
                let turned = PATCHED && moves.any(&[Socket::Pitch, Socket::Fm]);
                let shaped = PATCHED && moves.any(&HarmonicMoves::SOCKETS);
                let mut heard = [0.0f32; 64];
                voice.tick_lfo(n as f32 / sr, &lfo_moves);
                voice.advance_dcf(n, cut_alpha, sr, &self.ifft);
                let filter = if PATCHED {
                    FilterMoves::of(&moves, voice, sr)
                } else {
                    None
                };
                let [mut stage1, mut stage2] = voice.dcf_stage;
                let dca_tgt = voice.advance_dca(n, sr, &self.ifft);
                let mut dca = voice.dca_gain;
                let attack = voice.attack_gain;
                // A rising volume moves in a straight line across the chunk. Smoothing it by 0.015 per
                // sample made sampled hits take 3.5 ms from -14 to -3 dB against 2.0 ms in the recordings,
                // and jumping at every chunk clicks above 6 kHz.
                let rise = (dca_tgt - dca) / n as f32;
                let dca_fall = voice.dca_fall;
                let pan_l = voice.pan_l;
                let pan_r = voice.pan_r;
                let mut last_l = voice.last_l;
                let mut last_r = voice.last_r;

                if voice.is_additive {
                    let mut phase = voice.phase;
                    let phase_inc = voice.phase_inc * voice.lfo_pitch_mul;

                    for i in start..n {
                        if voice.hop_pos >= hop {
                            voice.hop_pos = 0;
                            let moves = shaped.then(|| HarmonicMoves::of(&moves, i));
                            voice.compute_next_ifft_frame(sr, &self.ifft, moves.as_ref());
                            voice.frame_fade_step = voice.fade_step();
                        }
                        let xfade = (voice.hop_pos as f32) * inv_hop;
                        voice.hop_pos += 1;

                        let s_prev = read_wave(&voice.frame_prev, phase);
                        let s_curr = read_wave(&voice.frame_curr, phase);

                        if turned {
                            phase += phase_inc * turn(&moves, i);
                            if phase < 0.0 {
                                phase = phase.rem_euclid(IFFT_SIZE as f64);
                            }
                        } else {
                            phase += phase_inc;
                        }
                        if phase >= IFFT_SIZE as f64 {
                            phase = phase.rem_euclid(IFFT_SIZE as f64);
                        }

                        let mut fade = (s_curr - s_prev) * xfade;
                        if voice.frame_fade_step > 0.0 {
                            fade = (fade / voice.frame_fade_step).round() * voice.frame_fade_step;
                        }
                        let mut raw_sample = s_prev + fade;
                        if has_am_mod {
                            raw_sample *= 1.0 + am_mod_buf[i];
                        }
                        if PATCHED {
                            if let Some(by) = moves.at(Socket::Am, i) {
                                raw_sample *= 1.0 + by;
                            }
                            if let Some(filter) =
                                filter.as_ref().filter(|_| i % FilterMoves::STEP == 0)
                            {
                                filter.apply(&moves, i, [&mut stage1, &mut stage2]);
                            }
                        }

                        // K015-FP 2-pole Resonant TPT SVF (DCF Lowpass or Highpass)
                        let filt = stage2.process(stage1.process(raw_sample * attack));

                        // K015-FP DCA & stereo pan (or AM modulator tap)
                        dca = if rise >= 0.0 {
                            (dca + rise).min(dca_tgt)
                        } else {
                            dca + (dca_tgt - dca) * dca_fall
                        };
                        let mut s = filt * dca;
                        let (mut pan_l, mut pan_r) = (pan_l, pan_r);
                        if PATCHED {
                            if let Some(level) = moves.at(Socket::Level, i) {
                                s *= factor(level);
                            }
                            if let Some(by) = moves.at(Socket::Pan, i) {
                                // The sides' powers add up to one.
                                let right = (pan_r * pan_r + by).clamp(0.0, 1.0);
                                (pan_l, pan_r) = ((1.0 - right).sqrt(), right.sqrt());
                            }
                            heard[i] = s;
                        }
                        if is_am_mod_role {
                            if is_am_mod_active {
                                am_mod_buf[i] = s;
                            }
                            last_l = 0.0;
                            last_r = 0.0;
                        } else {
                            last_l = s * pan_l;
                            last_r = s * pan_r;
                            buf_l[i] += last_l;
                            buf_r[i] += last_r;
                        }
                    }
                    voice.phase = phase;
                } else if let Some(ref rom) = self.pcm_rom {
                    // K015-FP hardware linearly-interpolated 16-bit PCM ROM playback with seamless loop wrap
                    let rate =
                        (voice.freq_hz / 261.62558) * (44100.0 / (sr as f64)) * voice.lfo_pitch_mul;
                    let base = voice.pcm_addr as usize;
                    let len = voice.pcm_len as usize;
                    let len_f = len as f64;
                    let looped = voice.pcm_loop;
                    let mut pos = voice.pcm_pos;
                    let rom_len = rom.len();

                    for i in start..n {
                        let mut raw_sample = if len > 1 && base + len <= rom_len {
                            if looped {
                                if pos >= len_f {
                                    pos = pos.rem_euclid(len_f);
                                }
                                let p0 = pos as usize;
                                let p1 = if p0 + 1 < len { p0 + 1 } else { 0 };
                                let frac = (pos - (p0 as f64)) as f32;
                                let s0 = (rom[base + p0] as f32) * (1.0 / 32768.0);
                                let s1 = (rom[base + p1] as f32) * (1.0 / 32768.0);
                                s0 + (s1 - s0) * frac
                            } else if pos < len_f - 1.0 {
                                let p0 = pos as usize;
                                let frac = (pos - (p0 as f64)) as f32;
                                let s0 = (rom[base + p0] as f32) * (1.0 / 32768.0);
                                let s1 = (rom[base + p0 + 1] as f32) * (1.0 / 32768.0);
                                s0 + (s1 - s0) * frac
                            } else {
                                0.0
                            }
                        } else {
                            0.0
                        };
                        if turned {
                            pos += rate * turn(&moves, i);
                            // Backwards past the start: into the end of a loop, or nowhere
                            pos = if looped && pos < 0.0 {
                                pos.rem_euclid(len_f)
                            } else {
                                pos.max(0.0)
                            };
                        } else {
                            pos += rate;
                        }

                        if has_am_mod {
                            raw_sample *= 1.0 + am_mod_buf[i];
                        }
                        if PATCHED {
                            if let Some(by) = moves.at(Socket::Am, i) {
                                raw_sample *= 1.0 + by;
                            }
                            if let Some(filter) =
                                filter.as_ref().filter(|_| i % FilterMoves::STEP == 0)
                            {
                                filter.apply(&moves, i, [&mut stage1, &mut stage2]);
                            }
                        }

                        let filt = stage2.process(stage1.process(raw_sample * attack));

                        dca = if rise >= 0.0 {
                            (dca + rise).min(dca_tgt)
                        } else {
                            dca + (dca_tgt - dca) * dca_fall
                        };
                        let mut s = filt * dca;
                        let (mut pan_l, mut pan_r) = (pan_l, pan_r);
                        if PATCHED {
                            if let Some(level) = moves.at(Socket::Level, i) {
                                s *= factor(level);
                            }
                            if let Some(by) = moves.at(Socket::Pan, i) {
                                // The sides' powers add up to one.
                                let right = (pan_r * pan_r + by).clamp(0.0, 1.0);
                                (pan_l, pan_r) = ((1.0 - right).sqrt(), right.sqrt());
                            }
                            heard[i] = s;
                        }
                        if is_am_mod_role {
                            if is_am_mod_active {
                                am_mod_buf[i] = s;
                            }
                            last_l = 0.0;
                            last_r = 0.0;
                        } else {
                            last_l = s * pan_l;
                            last_r = s * pan_r;
                            buf_l[i] += last_l;
                            buf_r[i] += last_r;
                        }
                    }
                    voice.pcm_pos = pos;
                }

                if is_am_mod_active {
                    am_mod_voice = v;
                }

                voice.dcf_stage = [stage1, stage2];
                if let Some(filter) = filter {
                    filter.take_back(voice);
                }
                if let Some(bay) = bay.as_deref_mut().filter(|bay| bay.listen) {
                    bay.hear(v, first, &heard[..n]);
                }
                voice.dca_gain = dca;
                voice.last_l = last_l;
                voice.last_r = last_r;
                voice.age_samples += n as u64;

                if !voice.gate && dca < 1e-4 && dca_tgt < 1e-4 {
                    voice.silent_samples += n as u64;
                    if voice.silent_samples > 256 {
                        voice.active = false;
                        voice.am_role = AmRole::None;
                        self.active_mask &= !(1u64 << v);
                    }
                } else {
                    voice.silent_samples = 0;
                }
            }

            // 3. Mix buses into the effects DSPs, which saturate at digital full scale
            let bus_gain = self.ifft.bus_gain;
            let mut frames = [[(0.0f32, 0.0f32); FX_BUSES]; 64];
            let frames = &mut frames[..n];
            for (i, frame) in frames.iter_mut().enumerate() {
                *frame = std::array::from_fn(|b| (bus_l[b][i] * bus_gain, bus_r[b][i] * bus_gain));
            }
            let bay = bay.as_deref().filter(|_| PATCHED);
            if let Some(bay) = bay {
                for (i, frame) in frames.iter_mut().enumerate() {
                    for (b, x) in frame.iter_mut().enumerate() {
                        let gain = bay.bus(b, first + i);
                        *x = (x.0 * gain, x.1 * gain);
                    }
                }
            }
            if self.enable_fx {
                let moves = bay.map(|bay| bay.effects(first)).filter(FxMoves::any);
                if let Some(moves) = moves {
                    self.fx.process_moved(frames, chunk, &moves);
                } else {
                    self.fx.process_block(frames, chunk);
                }
            } else {
                for (slot, frame) in chunk.iter_mut().zip(frames) {
                    *slot = frame.iter().fold((0.0, 0.0), |a, x| (a.0 + x.0, a.1 + x.1));
                }
            }
            for slot in chunk {
                *slot = (slot.0.clamp(-1.0, 1.0), slot.1.clamp(-1.0, 1.0));
            }
        }
    }

    #[inline]
    pub fn render_sample(&mut self) -> (f32, f32) {
        let mut tmp = [(0.0f32, 0.0f32); 1];
        self.render_block(&mut tmp);
        tmp[0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_never_closes_completely() {
        let hz = |code| k015_cutoff_units(code) * DCF_HZ_PER_UNIT;
        assert!((50.0..60.0).contains(&hz(0)), "{}", hz(0));
        assert_eq!(hz(11), hz(0));
        assert!((11..=254).all(|code| hz(code) < hz(code + 1)));
    }

    #[test]
    fn real_packed_ifft_matches_direct_sine_sum() {
        let ifft = IfftTables::new(44_100.0);
        // Odd, even, first and last partial of the group
        let amps: [f32; NUM_HARMONICS] = std::array::from_fn(|h| {
            if h == 63 || h % 3 == 0 {
                0.7 / ((h + 1) as f32).sqrt()
            } else {
                0.0
            }
        });
        for first in [0, NUM_HARMONICS] {
            let mut out = [0.0f32; IFFT_SIZE];
            ifft.synthesize_frame(&amps, NUM_HARMONICS, first, &mut out);
            for (n, &sample) in out.iter().enumerate() {
                let exact: f64 = amps
                    .iter()
                    .enumerate()
                    .map(|(h, &amp)| {
                        let k = (first + h + 1) as f64;
                        let turn = k * n as f64 / IFFT_SIZE as f64;
                        f64::from(amp) * (std::f64::consts::TAU * turn).sin()
                    })
                    .sum();
                let err = (f64::from(sample) - exact).abs();
                assert!(err < 1e-4, "group from {first}, sample {n}: off by {err}");
            }
        }
    }

    #[test]
    fn linear_wave_reading_leaves_the_chips_image_tones() {
        let table: [f32; IFFT_SIZE] =
            std::array::from_fn(|n| (TAU * 64.0 * n as f32 / IFFT_SIZE as f32).sin());
        // Level of one frequency in the read-back wave, over whole periods at 16 reads a sample
        let level = |h: f64| {
            let n = IFFT_SIZE * 16;
            let (re, im) = (0..n).fold((0.0, 0.0), |(re, im), i| {
                let phase = i as f64 / 16.0;
                let y = f64::from(read_wave(&table, phase));
                let w = std::f64::consts::TAU * h * phase / IFFT_SIZE as f64;
                (re + y * w.cos(), im + y * w.sin())
            });
            20.0 * (2.0 * f64::hypot(re, im) / n as f64).log10()
        };
        let (own, image) = (level(64.0), level(IFFT_SIZE as f64 - 64.0));
        assert!(
            (own + 0.45).abs() < 0.05,
            "harmonic 64 reads back at {own} dB"
        );
        let expected = 40.0 * (64.0f64 / 448.0).log10();
        assert!(
            (image - own - expected).abs() < 0.3,
            "image tone at {image} dB"
        );
    }

    #[test]
    fn a_voice_taken_over_by_the_os_fades_out_instead_of_being_cut() {
        let mut synth = K5000Synth::new(44_100.0);
        synth.voices[0].is_additive = true;
        synth.voices[0].active = true;
        synth.voices[0].gate = true;
        synth.voices[0].dca_gain = 0.5;
        synth.voices[0].dca_target = 0.5;
        synth.active_mask = 1;
        synth.on_k015_trigger(0, 0, 0x80, &[0; 0x100], &[]);
        // The OS waits 3 to 4 ms before it keys the voice on again.
        synth.render_block(&mut [(0.0, 0.0); 64]);
        assert!(synth.voices[0].active);
        assert!((0.15..0.25).contains(&synth.voices[0].dca_gain));
        synth.render_block(&mut [(0.0, 0.0); 1024]);
        assert!(!synth.voices[0].active);
        assert_eq!(synth.active_mask, 0);
    }

    #[test]
    fn a_released_volume_falls_with_the_measured_time_constant() {
        let mut synth = K5000Synth::new(44_100.0);
        let voice = &mut synth.voices[0];
        voice.is_additive = true;
        voice.active = true;
        voice.gate = true;
        voice.dca_gain = 0.5;
        voice.dca_target = 0.0;
        synth.active_mask = 1;
        for _ in 0..4 {
            synth.render_block(&mut [(0.0, 0.0); 64]);
        }
        let gain = synth.voices[0].dca_gain;
        assert!((gain - 0.5 * (-1.0f32).exp()).abs() < 0.002, "{gain}");
    }

    #[test]
    fn pan_shares_out_power_linearly() {
        let mut synth = K5000Synth::new(44_100.0);
        let voice = &mut synth.voices[0];
        for (code, left, right) in [(0, 1.0, 0.0), (127, 0.5, 0.5), (254, 0.0, 1.0)] {
            voice.k015_keyon[0x1A] = code;
            voice.sync_pan_from_k015();
            assert!((voice.pan_l.powi(2) - left).abs() < 1e-6);
            assert!((voice.pan_r.powi(2) - right).abs() < 1e-6);
        }
    }

    #[test]
    fn voices_start_on_the_sample_their_trigger_was_written() {
        // The OS keys the two sources of a note about 4300 CPU cycles (0.21 ms) apart.
        let mut synth = K5000Synth::new(44_100.0);
        for (v, cycles) in [(0, 3_000), (1, 4_300)] {
            synth.new_keyons = 1 << v;
            synth.advance_cpu(cycles);
            synth.voices[v].is_additive = true;
            synth.voices[v].active = true;
            synth.voices[v].gate = true;
            synth.voices[v].phase_inc = 1.0;
        }
        synth.active_mask = 0b11;
        synth.render_block(&mut [(0.0, 0.0); 32]);
        assert_eq!(synth.voices[0].phase, 32.0 - 6.0);
        assert_eq!(synth.voices[1].phase, 32.0 - 16.0);
        synth.render_block(&mut [(0.0, 0.0); 32]);
        assert_eq!(synth.voices[1].phase, 64.0 - 16.0);
    }

    #[test]
    fn k018_harmonic_level_is_0_75_db_per_step() {
        // Measured on hardware recordings: amplitude halves every 8 level steps.
        assert_eq!(k018_level7_to_amp(0.0), 0.0);
        assert!((k018_level7_to_amp(127.0) - 1.0).abs() < 1e-6);
        assert!((k018_level7_to_amp(119.0) - 0.5).abs() < 1e-6);
        let db_63 = 20.0 * k018_level7_to_amp(63.0).log10();
        assert!((db_63 + 48.2).abs() < 0.1, "level 63 = {db_63} dB");
    }

    #[test]
    fn k018_level_codes_match_os_tables() {
        // Entries of the OS tables 0x1999FC (6-bit, scaled by 32) and 0x199D10 (signed 7-bit).
        for (lvl, want) in [(0, 0), (7, 0xE0), (17, 0x240), (40, 0x1000), (63, 0x7800)] {
            assert_eq!(k018_float(lvl, 3) * 32, want, "level {lvl}");
        }
        for (code, want) in [(0x01, 1.0), (0x0F, -1.0), (0x40, 64.0), (0x38, -64.0)] {
            assert_eq!(k018_signed7(code) * 960.0, want, "code {code:#04x}");
        }
        assert_eq!(k018_signed7(0x77), 1.0);
        assert_eq!(k018_signed7(0x79), -1.0);
    }

    #[test]
    fn k015_volume_doubles_every_eight_codes() {
        assert_eq!(k015_volume_to_amp(0), 0.0);
        assert_eq!(k015_volume_to_amp(127), 1.0);
        for code in 16..=119 {
            let ratio = k015_volume_to_amp(code + 8) / k015_volume_to_amp(code);
            assert!((ratio - 2.0).abs() < 1e-5, "code {code}: {ratio}");
        }
    }

    #[test]
    fn k018_harmonic_rates_give_equal_times_for_any_level_difference() {
        // Row/column samples of OS rate table 0x195AFC: [difference code - 1][time = 32].
        let frames =
            |diff: f32, rate: u32| (diff / 960.0 / K018_ENV_EPS).ln() / k018_float(rate, 5) as f32;
        let full = frames(k018_float(61, 3) as f32, 333);
        for (code, rate) in [(1, 285), (7, 304), (31, 322)] {
            let t = frames(k018_float(code, 3) as f32, rate);
            assert!((t / full - 1.0).abs() < 0.05, "code {code}: {t} vs {full}");
        }
        assert_eq!(
            k018_rate9_to_hop_coeff(0, 44_100.0, HARM_ENV_LOG2_SCALE),
            0.0
        );
        assert_eq!(
            k018_rate9_to_hop_coeff(0x1FF, 44_100.0, HARM_ENV_LOG2_SCALE),
            1.0
        );
    }

    #[test]
    fn random_lfo_draws_a_value_at_key_on_and_holds_it_for_a_cycle() {
        let mut voice = AdditiveVoice::default();
        voice.k015_voice[2] = 0x7F; // vibrato depth
        voice.k015_voice[4] = 60; // speed: 1.18 Hz
        voice.k015_keyon[0x15] = 0; // random wave
        let mut first = Vec::new();
        for _ in 0..8 {
            voice.restart_lfo();
            voice.tick_lfo(0.01, &LfoMoves::NONE);
            let start = voice.lfo_pitch_mul;
            first.push(start);
            for _ in 0..80 {
                voice.tick_lfo(0.01, &LfoMoves::NONE);
                assert_eq!(voice.lfo_pitch_mul, start);
            }
            for _ in 0..10 {
                voice.tick_lfo(0.01, &LfoMoves::NONE);
            }
            assert_ne!(voice.lfo_pitch_mul, start);
        }
        first.dedup();
        assert_eq!(first.len(), 8, "every note draws its own value");
    }

    #[test]
    fn k018_formant_lfo_rate_keeps_period_for_any_depth() {
        // Rate bytes the OS writes for triangle speed 64 at depths 16 / 32 / 63: the OS times the
        // random wave of the same speed at 379 timer ticks (table 0x199A7C) = 0.758 s.
        for (level, rate) in [(0x20, 0x10), (0x40, 0x30), (0x77, 0x6E)] {
            let period = 4.0 * k018_signed7(level) / k018_rate8_to_slope(rate);
            assert!(
                (period - 0.758).abs() < 0.06,
                "level {level:#x}: {period} s"
            );
        }
    }

    #[test]
    fn triangle_formant_lfo_sweeps_at_the_programmed_rate() {
        // Registers the OS writes for Frogs (triangle, speed 117), whose recording sweeps at 13.8 Hz
        let mut voice = AdditiveVoice::default();
        voice.k018_regs[6..10].copy_from_slice(&[0x8FFF, 0xE692, 0xEA92, 0x00BF]);
        voice.sync_formant_regs();
        voice.gate = true;
        let ifft = IfftTables::new(44_100.0);
        let frames = 2_000;
        let (mut upward, mut last) = (0, 0.0f32);
        for _ in 0..frames {
            voice.compute_next_ifft_frame(44_100.0, &ifft, None);
            upward += u32::from(last < 0.0 && voice.ff_env_val >= 0.0);
            last = voice.ff_env_val;
        }
        let hz = upward as f32 / (frames as f32 * K018_FRAME_SEC);
        assert!((hz - 13.8).abs() < 0.2, "{hz} Hz");
        // Key-off does not stop the sweep
        voice.gate = false;
        let swing = (0..100).map(|_| {
            voice.compute_next_ifft_frame(44_100.0, &ifft, None);
            voice.ff_env_val
        });
        let (low, high) = swing.fold((0.0f32, 0.0f32), |(l, h), v| (l.min(v), h.max(v)));
        assert!(low < -0.4 && high > 0.4, "{low} {high}");
    }

    #[test]
    fn random_formant_lfo_bounces_and_meets_a_band_every_few_frames() {
        // Registers the OS writes for the random shape (Creaturz), and the frames between two
        // visits of the same position for three of the levels it writes into Decay 2
        let ifft = IfftTables::new(44_100.0);
        for (level, frames) in [(0x66u16, 7usize), (0x54, 3), (0x67, 15)] {
            let mut voice = AdditiveVoice {
                gate: true,
                ..Default::default()
            };
            voice.k018_regs[6..10].copy_from_slice(&[0x81FF, 0x02BF, level << 8 | 0xFE, 0x00BF]);
            voice.sync_formant_regs();
            let path: Vec<f32> = (0..120)
                .map(|_| {
                    voice.compute_next_ifft_frame(44_100.0, &ifft, None);
                    voice.ff_env_val
                })
                .collect();
            let settled = &path[40..];
            let period = (1..40).find(|&p| {
                settled
                    .iter()
                    .zip(&settled[p..])
                    .all(|(a, b)| (a - b).abs() < 1e-4)
            });
            assert_eq!(period, Some(frames), "level {level:#x}");
        }
    }

    #[test]
    fn formant_envelope_moves_in_eight_steps_and_stops_on_its_targets() {
        let mut voice = AdditiveVoice::default();
        voice.k018_regs[6..10].copy_from_slice(&[0x8FFF, 0xE692, 0xEA92, 0x00BF]);
        voice.sync_formant_regs();
        voice.gate = true;
        voice.ff_env_loop = HarmLoop::Off;
        voice.ff_env_l = [0.25, 1.0, 1.0, 0.0];
        // 0.1 per step: the first ramp ends on 0.25 in its third step
        voice.ff_env_r = [0.8 / k018_hop(44_100.0) as f32 * 44_100.0; 4];
        voice.ff_env_wait = 4;
        let ifft = IfftTables::new(44_100.0);
        voice.compute_next_ifft_frame(44_100.0, &ifft, None);
        assert!((voice.ff_env_val - 0.35).abs() < 1e-4);
        voice.compute_next_ifft_frame(44_100.0, &ifft, None);
        assert!((voice.ff_env_val - 1.0).abs() < 1e-4);
    }

    #[test]
    fn frame_fade_step_follows_the_largest_change() {
        let mut voice = AdditiveVoice::default();
        assert_eq!(voice.fade_step(), 0.0);
        voice.frame_curr[7] = -0.75;
        assert!((voice.fade_step() - (-K018_FADE_BITS).exp2()).abs() < 1e-7);
        voice.frame_prev[7] = -0.5;
        assert!((voice.fade_step() - (-2.0 - K018_FADE_BITS).exp2()).abs() < 1e-7);
    }

    #[test]
    fn k018_saturates_the_harmonic_sum() {
        // 6 full-level harmonics (soft page) through an open formant filter
        let mut ram = vec![0u8; 4096];
        for h in 0..6 {
            ram[h * 2] = 0xFE;
        }
        ram[0x100..0x180].fill(0xFE);
        for h in 0..64 {
            for (stage, word) in [(63u16 << 9) | 0x1FF, 63 << 9, 63 << 9, 1]
                .into_iter()
                .enumerate()
            {
                ram[0x200 + h * 8 + stage * 2..][..2].copy_from_slice(&word.to_be_bytes());
            }
        }
        let mut synth = K5000Synth::new(44_100.0);
        let voice = &mut synth.voices[0];
        voice.freq_hz = 100.0;
        voice.k018_regs[..5].copy_from_slice(&[0x0000, 0x3F00, 2, 1, 0x00FE]);
        voice.load_k018_state(&ram, 44_100.0, &synth.ifft);
        let peak = voice.frame_curr.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let limit = K018_CLIP_LEVEL * K018_SUM_SCALE;
        assert!((peak - limit).abs() < 1e-6, "{peak}");
        let flat = voice.frame_curr.iter().filter(|s| s.abs() >= limit).count();
        assert!(flat > 4, "peaks are cut, not scaled: {flat}");
    }

    #[test]
    fn dcf_panel_cutoff_spans_the_audio_band() {
        assert!((dcf_panel_cutoff_hz(0) - 54.5).abs() < 0.1);
        assert!((dcf_panel_cutoff_hz(127) - 19_642.0).abs() < 1.0);
        // 16 panel steps per octave
        assert_eq!(dcf_panel_cutoff_hz(80), 2.0 * dcf_panel_cutoff_hz(64));
        // -3 dB per stage at the cutoff without resonance, the product of the stage Qs with it
        let at_cutoff = |res| dcf_panel_magnitude(false, 64, res, dcf_panel_cutoff_hz(64));
        assert!((at_cutoff(0) - 0.5).abs() < 1e-3);
        // One stage at code 3 peaks at the cutoff, two peak below it
        assert!((at_cutoff(5) - DCF_STAGE_Q[1] * DCF_STAGE_Q[3]).abs() < 1e-2);
        let (q, tune) = DCF_FULL_RESONANCE;
        let peak = dcf_panel_magnitude(false, 64, 7, tune * dcf_panel_cutoff_hz(64));
        assert!((peak - q * q).abs() < 1.0, "{peak}");
        assert!(peak > 10.0 * at_cutoff(7));
    }

    #[test]
    fn dcf_resonance_peak_saturates_at_full_scale() {
        // Both stages at maximum resonance, full-scale sine right at the cutoff
        let tables = IfftTables::new(44_100.0);
        let mut stages = [DcfStage::from_register(3, &tables); 2];
        let step = std::f32::consts::PI * 1000.0 / 44_100.0;
        let mut peak = 0.0f32;
        for n in 0..4410 {
            let mut x = (2.0 * step * n as f32).sin();
            for stage in &mut stages {
                stage.set_cutoff(step.tan());
                x = stage.process(x);
            }
            peak = peak.max(x.abs());
        }
        assert_eq!(peak, FULL_SCALE);
    }

    #[test]
    fn k018_formant_position_is_signed_and_cuts_above_the_last_band() {
        // 6 full-level harmonics (soft page) through an open formant filter
        let mut ram = vec![0u8; 4096];
        for h in 0..6 {
            ram[h * 2] = 0xFE;
        }
        ram[0x100..0x180].fill(0xFE);
        for h in 0..64 {
            for (stage, word) in [(63u16 << 9) | 0x1FF, 63 << 9, 63 << 9, 1]
                .into_iter()
                .enumerate()
            {
                ram[0x200 + h * 8 + stage * 2..][..2].copy_from_slice(&word.to_be_bytes());
            }
        }
        let audible = |reg5: u16| {
            let mut synth = K5000Synth::new(44_100.0);
            let voice = &mut synth.voices[0];
            voice.freq_hz = 100.0;
            voice.k018_regs[..6].copy_from_slice(&[0x0000, 0x3F00, 2, 1, 0x00FE, reg5]);
            voice.load_k018_state(&ram, 44_100.0, &synth.ifft);
            voice.dbg_shaped.iter().filter(|a| **a > 0.0).count()
        };
        // Crawlers, key 54: -21.1 bands -> below the table, where the first band holds
        assert_eq!(audible(0xEAEC), 6);
        // Fundamental in band 108: +12 and +19 fit the table, +24 semitones does not
        assert_eq!(audible(108 << 8), 3);
    }

    #[test]
    fn k018_soft_loud_crossfade_and_gains_come_from_registers() {
        // page 0: soft (H0 = 0), page 1: loud (H0 = max), page 2: formant (open), rates at 0x200
        let mut ram = vec![0u8; 4096];
        ram[0x80] = 0xFE;
        ram[0x100..0x180].fill(0xFE);
        for (stage, word) in [(63u16 << 9) | 0x1FF, 63 << 9, 63 << 9, 1]
            .into_iter()
            .enumerate()
        {
            ram[0x200 + stage * 2..][..2].copy_from_slice(&word.to_be_bytes());
        }
        let mut synth = K5000Synth::new(44_100.0);
        let voice = &mut synth.voices[0];
        voice.active = true;
        voice.is_additive = true;
        voice.k018_regs[0] = 0x0100;
        voice.k018_regs[2] = 2;
        voice.k018_regs[3] = 1;
        let mut base = |reg1: u16, reg4: u16| {
            voice.k018_regs[1] = reg1;
            voice.k018_regs[4] = reg4;
            voice.load_k018_state(&ram, 44_100.0, &synth.ifft);
            voice.harm_base[0]
        };
        assert_eq!(base(0x3F7F, 0x00FE), 1.0);
        assert_eq!(base(0x3F00, 0x00FE), 0.0);
        assert!((base(0x3F40, 0x00FE) - 64.0 / 127.0).abs() < 1e-6);
        assert!((base(0x377F, 0x00FE) - 0.5).abs() < 1e-6); // 8 gain steps = 6 dB
        assert!((base(0x3F7F, 0x00EE) - 0.5).abs() < 1e-6); // 8 key-scale steps = 6 dB
        assert_eq!(voice.harm_first, 0);
        voice.k018_regs[1] = 0x3F7F | K018_HIGH_GROUP;
        voice.load_k018_state(&ram, 44_100.0, &synth.ifft);
        assert_eq!(voice.harm_first, 64);

        // Live pitch shift (>0.5%) must invalidate env_settled so Nyquist bandlimiting updates
        voice.env_settled = true;
        voice.k015_voice[1] = 80;
        voice.sync_pitch_from_k015(44_100.0);
        assert!(!voice.env_settled);
    }

    #[test]
    fn only_two_stages_at_full_resonance_peak_below_the_cutoff() {
        let t = IfftTables::new(44_100.0);
        for (bytes, tuned) in [
            ([3, 3], true),
            ([1, 3], false),
            ([3, 2], false),
            ([3, 0x23], false),
        ] {
            let [a, b] = DcfStage::pair_from_registers(bytes, &t);
            assert_eq!((a.tune < 1.0, b.tune < 1.0), (tuned, tuned), "{bytes:?}");
            assert_eq!(a.q == t.dcf_q[3], bytes[0] & 3 == 3 && !tuned, "{bytes:?}");
        }
    }

    #[test]
    fn dcf_headroom_follows_the_level_codes_of_both_stages() {
        let t = IfftTables::new(44_100.0);
        for (bytes, limit) in [([3, 3], 1.0), ([4, 0], 2.0), ([4, 4], 4.0), ([12, 8], 32.0)] {
            let stages = DcfStage::pair_from_registers(bytes, &t);
            assert_eq!(stages.map(|s| s.limit), [limit; 2], "{bytes:?}");
        }
    }

    #[test]
    fn dcf_headroom_rises_with_the_cutoff_only_at_level_zero() {
        let t = IfftTables::new(44_100.0);
        for (bytes, hz, limit) in [
            ([1, 1], 500.0, 1.0),
            ([1, 1], 3000.0, 1.5),
            ([1, 1], 12_000.0, 2.0),
            ([4, 4], 500.0, 4.0),
            ([4, 4], 12_000.0, 4.0),
        ] {
            let [mut stage, _] = DcfStage::pair_from_registers(bytes, &t);
            stage.set_limit(hz);
            assert_eq!(stage.limit, limit, "{bytes:?} {hz}");
        }
    }

    #[test]
    fn dcf_stage_bytes_decode_resonance_level_bypass_and_mode() {
        let t = IfftTables::new(44_100.0);
        let s = DcfStage::from_register(0x80 | (2 << 2) | 3, &t);
        assert!(s.highpass && !s.bypass);
        assert_eq!((s.q, s.gain), (t.dcf_q[3], t.dcf_level[2]));
        // Bit 6 only starts the cutoff ramp; it must not change the stage itself.
        let r = DcfStage::from_register(0x40, &t);
        assert!(!r.highpass && !r.bypass && r.q == t.dcf_q[0] && r.gain == t.dcf_level[0]);
        // Bit 5: the OS sets it on both stages when the patch's filter is switched off.
        let mut b = DcfStage::from_register(0x2F, &t);
        b.set_cutoff(0.001);
        assert_eq!(b.process(0.5), 0.5);
    }

    #[test]
    fn dcf_ramp_takes_the_os_attack_time_for_any_depth() {
        let t = IfftTables::new(44_100.0);
        // Rate codes of OS table 0x17A97E for 1, 2 and 3 envelope ticks.
        for (rate, ticks) in [(255u8, 1.0f32), (223, 2.0), (201, 3.0)] {
            for start in [0u8, 150] {
                let mut v = AdditiveVoice::default();
                v.k015_keyon[9] = 0x40;
                v.k015_keyon[11..16].copy_from_slice(&[start, rate, 200, 255, 90]);
                v.k015_voice[3] = 90;
                v.start_dcf(44_100.0, &t);
                assert_eq!(v.dcf_code, f32::from(start));
                let mut n = 0;
                while matches!(v.dcf_ramp, DcfRamp::Attack(_)) {
                    v.advance_dcf(1, 0.01, 44_100.0, &t);
                    n += 1;
                }
                assert_eq!(v.dcf_code, 200.0);
                let got = n as f32 / 44_100.0 * OS_TICK_HZ;
                assert!(
                    (got / ticks - 1.0).abs() < 0.06,
                    "{got} ticks, want {ticks}"
                );
                while v.dcf_ramp != DcfRamp::Off {
                    v.advance_dcf(1, 0.01, 44_100.0, &t);
                }
                assert_eq!(v.dcf_code, 90.0);
            }
        }
    }

    #[test]
    fn k015_lfo_depth_curve_hits_the_measured_points() {
        for (depth, cents) in LFO_CENTS {
            assert!((k015_lfo_cents(depth as u8) - cents).abs() < 0.01);
        }
        assert_eq!(k015_lfo_cents(0), 0.0);
        assert!((1..=127).all(|d| k015_lfo_cents(d) > k015_lfo_cents(d - 1)));
        assert_eq!(k015_lfo_cents(255), 1200.0);
    }

    #[test]
    fn k015_lfo_speed_keeps_its_hidden_one_at_exponent_zero() {
        let seconds = |speed| 1.0 / k015_lfo_hz(speed);
        assert!((seconds(5) - 9.06).abs() < 0.01);
        assert!((k015_lfo_hz(90) - 4.37).abs() < 0.01);
        assert!((1..=127).all(|s| k015_lfo_hz(s) > k015_lfo_hz(s - 1)));
        assert_eq!(k015_lfo_hz(0x80 | 5), k015_lfo_hz(5));
    }

    #[test]
    fn full_tremolo_falls_from_a_quarter_cycle_to_silence_at_three_quarters() {
        let mut synth = K5000Synth::new(44_100.0);
        let voice = &mut synth.voices[0];
        voice.active = true;
        voice.k015_keyon[0x15] = 5; // sine
        voice.k015_voice[4] = 5;
        voice.k015_voice[6] = 32;
        let gains: Vec<f32> = (0..9060)
            .map(|_| {
                voice.tick_lfo(0.001, &LfoMoves::NONE);
                voice.lfo_dca_mul
            })
            .collect();
        assert!(gains[2265] > 0.999 && gains[6795] < 0.001);
        assert!(gains[2270..6790].windows(2).all(|g| g[1] <= g[0]));
    }

    #[test]
    fn lfo_delay_counts_4096_samples_per_code() {
        for (code, seconds) in [(20u8, 1.858f32), (83, 7.709)] {
            let mut synth = K5000Synth::new(44_100.0);
            let voice = &mut synth.voices[0];
            voice.k015_keyon[0x15] = 5;
            voice.k015_keyon[0x16] = 0x80 | code;
            voice.k015_voice[4] = 90;
            voice.k015_voice[6] = 32;
            let start = (0..20_000).find(|_| {
                voice.tick_lfo(0.001, &LfoMoves::NONE);
                voice.lfo_dca_mul < 1.0
            });
            let start = start.expect("the LFO starts") as f32 * 0.001;
            assert!((start - seconds).abs() < 0.02, "code {code}: {start} s");
        }
    }

    #[test]
    fn tremolo_only_lowers_the_volume_and_starts_without_a_jump() {
        for wave in [0, 1, 3, 4, 5] {
            let mut synth = K5000Synth::new(44_100.0);
            let voice = &mut synth.voices[0];
            voice.active = true;
            voice.k015_keyon[0x15] = wave;
            voice.k015_keyon[0x16] = 0x80 | 10; // delay, 0.93 s
            voice.k015_keyon[0x17] = 0x80 | 15; // fade-in, 0.70 s
            voice.k015_voice[4] = 60;
            voice.k015_voice[6] = 32; // full depth
            let (mut last, mut lowest) = (1.0f32, 1.0f32);
            for i in 0..4000 {
                voice.tick_lfo(0.001, &LfoMoves::NONE);
                let gain = voice.lfo_dca_mul;
                assert!((0.0..=1.0).contains(&gain), "wave {wave}: gain {gain}");
                if i < 1000 {
                    assert!((gain - last).abs() < 0.11, "wave {wave}: jump at {i} ms");
                }
                last = gain;
                lowest = lowest.min(gain);
            }
            if wave != 0 {
                assert!(lowest < 0.51, "wave {wave}: lowest {lowest}");
            }
        }
    }

    #[test]
    fn live_k015_lfo_depth_write_drives_vibrato_not_resonance_and_am_mod_never_leaks() {
        let mut synth = K5000Synth::new(44_100.0);
        // Voice byte 2 is the hardware LFO pitch depth (decoded from STMATE.SYS), not resonance.
        synth.voices[0].active = true;
        synth.voices[0].k015_keyon[0x15] = 1; // triangle
        synth.voices[0].k015_voice[4] = 90; // speed
        let q_before = synth.voices[0].dcf_stage[0].q;
        synth.on_k015_voice_write(0, 2, 40);
        assert_eq!(synth.voices[0].dcf_stage[0].q, q_before);
        let mut peak = 1.0f64;
        for _ in 0..200 {
            synth.voices[0].tick_lfo(0.005, &LfoMoves::NONE);
            peak = peak.max(synth.voices[0].lfo_pitch_mul);
        }
        let cents = 1200.0 * peak.log2();
        assert!(
            (cents - f64::from(k015_lfo_cents(40))).abs() < 2.0,
            "peak {cents} c"
        );

        // AM modulator voice (v=0) with inactive carrier (v=1) must NEVER leak directly into output!
        let mut synth2 = K5000Synth::new(44_100.0);
        synth2.enable_fx = false;
        synth2.voices[0].active = true;
        synth2.voices[0].is_additive = true;
        synth2.voices[0].am_role = AmRole::Modulator;
        synth2.voices[0].dca_gain = 1.0;
        synth2.voices[0].pan_l = 1.0;
        synth2.voices[0].pan_r = 1.0;
        synth2.voices[0].frame_prev.fill(0.8);
        synth2.voices[0].frame_curr.fill(0.8);
        synth2.voices[0].freq_hz = 440.0;
        synth2.active_mask = 1u64 << 0;
        synth2.voices[1].active = false; // carrier finished!
        let mut blk = [(0.0f32, 0.0f32); 32];
        synth2.render_block(&mut blk);
        let peak = blk
            .iter()
            .fold(0.0f32, |acc, &(l, r)| acc.max(l.abs()).max(r.abs()));
        assert!(
            peak < 1e-6,
            "AM modulator voice leaked raw signal after carrier ended: peak={peak}"
        );

        // Mirror case: a carrier (v=1) whose modulator (v=0) has ended plays on unmodulated
        let mut synth3 = K5000Synth::new(44_100.0);
        synth3.enable_fx = false;
        synth3.voices[0].active = false; // modulator finished first!
        synth3.voices[1].active = true;
        synth3.voices[1].is_additive = true;
        synth3.voices[1].am_role = AmRole::Carrier;
        synth3.voices[1].dca_gain = 1.0;
        synth3.voices[1].pan_l = 1.0;
        synth3.voices[1].pan_r = 1.0;
        synth3.voices[1].frame_prev.fill(0.8);
        synth3.voices[1].frame_curr.fill(0.8);
        synth3.voices[1].freq_hz = 440.0;
        synth3.active_mask = 1u64 << 1;
        let mut blk3 = [(0.0f32, 0.0f32); 32];
        synth3.render_block(&mut blk3);
        let peak3 = blk3
            .iter()
            .fold(0.0f32, |acc, &(l, r)| acc.max(l.abs()).max(r.abs()));
        assert!(
            peak3 > 0.01,
            "AM carrier went silent after its modulator ended: peak={peak3}"
        );
    }
}
