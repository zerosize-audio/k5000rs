//! Kawai K5000W Audio Silicon Emulation:
//! - K018-FP Additive Synthesis ASIC (real 256-point Radix-2 IFFT wavetable frame synthesis,
//!   exact 0x1999FC log-to-linear table, 64 harmonics × 4-stage envelopes, 128-band Formant Filter
//!   with Formant LFO/Env Modes 0/1/2 + live CPU-driven reg 5 formant bias)
//! - K015-FP 32-voice Tone Generator ASIC (real-time CPU-driven pitch, resonant 2-pole DCF, DCA,
//!   active status bitmask, and optional external PCM Sample ROM reader)
//! - K016-FP 3× Effects DSP interface (bit-banged SPI PRAM/CRAM capture + firmware-driven FX/EQ rack)

use crate::fx::K5000EffectsRack;
use std::f32::consts::{PI, TAU};

pub const NUM_VOICES: usize = 64; // Dual K015-FP chips: Chip 0 = voices 0..32, Chip 1 = voices 32..64
pub const VOICES_PER_CHIP: usize = 32;
pub const NUM_HARMONICS: usize = 64;
pub const IFFT_SIZE: usize = 256;
pub const IFFT_HALF: usize = IFFT_SIZE / 2; // 128-point real-packed IFFT
pub const IFFT_MASK: usize = IFFT_SIZE - 1;
/// Update K018-FP IFFT wavetable frames every 64 audio samples (~1.45 ms at 44.1 kHz)
pub const IFFT_HOP: usize = 64;
/// Fixed K018-FP harmonic summing gain (one full-level harmonic -> this peak amplitude).
const K018_SUM_SCALE: f32 = 0.30;

/// K015-FP DCF cutoff byte -> Hz map (exponential) and filter order.
/// Slope: with DCF key scaling at +63 the OS adds exactly 36 cutoff steps per keyboard octave,
/// i.e. 36 steps = 1 octave for 1:1 tracking. Anchor (byte 0) fitted against hardware recordings.
const DCF_STEPS_PER_OCTAVE: f32 = 36.0;
const DCF_LO_HZ: f32 = 150.0;
const DCF_POLES: u8 = 2;

/// K018 formant filter band mapping (see `IfftTables::ff_band_per_st`).
const FF_BANDS_PER_SEMITONE: f32 = 1.0;
/// Fitted against hardware recordings (Squared notch, Vector/Melmaker passbands).
const FF_BAND_OFFSET: f32 = -22.0;

/// Exact 64-entry piecewise-exponential amplitude LUT from STMATE.SYS @ 0x001999FC!
const K018_EXP_LUT: [u16; 64] = [
    0x0000, 0x0020, 0x0040, 0x0060, 0x0080, 0x00a0, 0x00c0, 0x00e0, 0x0100, 0x0120, 0x0140, 0x0160,
    0x0180, 0x01a0, 0x01c0, 0x01e0, 0x0200, 0x0240, 0x0280, 0x02c0, 0x0300, 0x0340, 0x0380, 0x03c0,
    0x0400, 0x0480, 0x0500, 0x0580, 0x0600, 0x0680, 0x0700, 0x0780, 0x0800, 0x0900, 0x0a00, 0x0b00,
    0x0c00, 0x0d00, 0x0e00, 0x0f00, 0x1000, 0x1200, 0x1400, 0x1600, 0x1800, 0x1a00, 0x1c00, 0x1e00,
    0x2000, 0x2400, 0x2800, 0x2c00, 0x3000, 0x3400, 0x3800, 0x3c00, 0x4000, 0x4800, 0x5000, 0x5800,
    0x6000, 0x6800, 0x7000, 0x7800,
];

/// Precomputed 128-point real-packed Radix-2 IFFT tables + static hardware LUTs (zero runtime trig/powf).
struct IfftTables {
    bitrev128: [u8; IFFT_HALF],
    tw128_re: [f32; IFFT_HALF / 2],
    tw128_im: [f32; IFFT_HALF / 2],
    pack_cos: [f32; IFFT_HALF],
    pack_sin: [f32; IFFT_HALF],
    /// Precomputed 512-entry K018-FP 9-bit rate -> per-hop smoothing coeff LUT
    rate9_lut: [f32; 512],
    /// Precomputed 256-entry K015-FP DCF cutoff LUT (Hz)
    dcf_cutoff_lut: [f32; 256],
    /// Precomputed 128-entry K015-FP DCA gain LUT
    dca_gain_lut: [f32; 128],
    /// DCF order: 2 (one SVF) or 4 (two cascaded SVFs; resonance on the second)
    dcf_poles: u8,
    /// Formant band position = (K018 key/bias index + 12*log2(h)) * ff_band_per_st + ff_band_offset
    ff_band_per_st: f32,
    ff_band_offset: f32,
    /// Calibration aid: ignore the formant table (all bands at 0 dB)
    ff_flat: bool,
}

impl IfftTables {
    fn new(sample_rate: f32) -> Self {
        let mut bitrev128 = [0u8; IFFT_HALF];
        for (i, slot) in bitrev128.iter_mut().enumerate() {
            let mut x = i as u8;
            // 7-bit reversal for N/2 = 128
            let mut r = 0u8;
            for _ in 0..7 {
                r = (r << 1) | (x & 1);
                x >>= 1;
            }
            *slot = r;
        }
        let mut tw128_re = [0.0f32; IFFT_HALF / 2];
        let mut tw128_im = [0.0f32; IFFT_HALF / 2];
        for k in 0..(IFFT_HALF / 2) {
            let ang = TAU * (k as f32) / (IFFT_HALF as f32);
            tw128_re[k] = ang.cos();
            tw128_im[k] = ang.sin();
        }
        let mut pack_cos = [0.0f32; IFFT_HALF];
        let mut pack_sin = [0.0f32; IFFT_HALF];
        for k in 0..IFFT_HALF {
            let ang = TAU * (k as f32) / (IFFT_SIZE as f32);
            pack_cos[k] = ang.cos();
            pack_sin[k] = ang.sin();
        }
        let mut rate9_lut = [0.0f32; 512];
        for (r, slot) in rate9_lut.iter_mut().enumerate() {
            *slot = k018_rate9_to_frame_coeff(r as u16, sample_rate);
        }
        let mut dcf_cutoff_lut = [0.0f32; 256];
        let env_f = |k: &str, d: f32| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(d)
        };
        let lo = env_f("K5000_DCF_LO", DCF_LO_HZ);
        let hi = env_f("K5000_DCF_HI", lo * (255.0 / DCF_STEPS_PER_OCTAVE).exp2());
        for (i, slot) in dcf_cutoff_lut.iter_mut().enumerate() {
            let cut_norm = (i as f32) / 255.0;
            *slot = lo * (hi / lo).powf(cut_norm);
        }
        let dcf_poles = env_f("K5000_DCF_POLES", DCF_POLES as f32) as u8;
        let ff_band_per_st = env_f("K5000_FF_BPS", FF_BANDS_PER_SEMITONE);
        let ff_band_offset = env_f("K5000_FF_OFFSET", FF_BAND_OFFSET);
        let ff_flat = std::env::var_os("K5000_FF_FLAT").is_some();
        let mut dca_gain_lut = [0.0f32; 128];
        dca_gain_lut[0] = 0.0;
        for (i, slot) in dca_gain_lut.iter_mut().enumerate().skip(1) {
            let norm = (i as f32) / 127.0;
            *slot = 10.0f32.powf((norm - 1.0) * 1.8);
        }
        Self {
            bitrev128,
            tw128_re,
            tw128_im,
            pack_cos,
            pack_sin,
            rate9_lut,
            dcf_cutoff_lut,
            dca_gain_lut,
            dcf_poles,
            ff_band_per_st,
            ff_band_offset,
            ff_flat,
        }
    }

    /// Compute real time-domain 256-sample wavetable from 64 sine harmonic amplitudes
    /// `amps[0..64]` (`sum_{k=1..64} A_k * sin(2*pi*k*n/256)`) using an exact half-size
    /// 128-point real-packed Radix-2 IFFT (>2x faster than a 256-pt complex IFFT, identical to <1e-6).
    #[inline]
    fn synthesize_frame(
        &self,
        amps: &[f32; NUM_HARMONICS],
        max_h: usize,
        out: &mut [f32; IFFT_SIZE],
    ) {
        let mut re = [0.0f32; IFFT_HALF];
        let mut im = [0.0f32; IFFT_HALF];

        let lim = max_h.min(NUM_HARMONICS);
        // Pack purely-imaginary conjugate-symmetric 256-pt spectrum into 128-pt complex Z[k]:
        //   Z[k] = (X[k] + X[k+128]) + i * (X[k] - X[k+128]) * exp(+i * 2*pi*k/256)
        // Only k in 1..=lim and k in (128-lim)..128 are non-zero!
        for k in 1..=lim {
            let a = amps[k - 1];
            if a <= 1e-6 {
                continue;
            }
            let half = a * 0.5;
            if k < 64 {
                // Low bin k: u = -half, v = 0 -> u+v = -half, u-v = -half
                let br_lo = self.bitrev128[k] as usize;
                re[br_lo] = half * self.pack_cos[k];
                im[br_lo] = -half + half * self.pack_sin[k];

                // Mirror bin k2 = 128 - k: u = 0, v = +half -> u+v = +half, u-v = -half
                let k2 = IFFT_HALF - k;
                let br_hi = self.bitrev128[k2] as usize;
                re[br_hi] = half * self.pack_cos[k2];
                im[br_hi] = half + half * self.pack_sin[k2];
            } else {
                // k == 64: u = -half, v = +half -> u+v = 0, u-v = -2*half = -a
                // cos(pi/2)=0, sin(pi/2)=1 -> Re(Z[64]) = 0, Im(Z[64]) = +a
                let br = self.bitrev128[64] as usize;
                re[br] = 0.0;
                im[br] = a;
            }
        }

        // In-place 128-point Radix-2 Cooley-Tukey IFFT (7 stages, 64 butterflies/stage)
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
                    let wr = self.tw128_re[tw_idx];
                    let wi = self.tw128_im[tw_idx];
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

        // Unpack z[m] = y[2m] + i*y[2m+1] into 256 real samples
        for m in 0..IFFT_HALF {
            out[m * 2] = re[m];
            out[m * 2 + 1] = im[m];
        }
    }
}

/// Precomputed `12.0 * log2(h + 1)` for h = 0..63 (eliminates runtime `log2()` in K018 Formant Filter).
#[allow(clippy::excessive_precision)]
const HARM_SEMITONES: [f32; NUM_HARMONICS] = [
    0.000000, 12.000000, 19.019550, 24.000000, 27.863137, 31.019550, 33.688259, 36.000000,
    38.039100, 39.863137, 41.513179, 43.019550, 44.405277, 45.688259, 46.882687, 48.000000,
    49.049554, 50.039100, 50.975130, 51.863137, 52.707809, 53.513179, 54.282743, 55.019550,
    55.726274, 56.405277, 57.058650, 57.688259, 58.295772, 58.882687, 59.450356, 60.000000,
    60.532729, 61.049554, 61.551396, 62.039100, 62.513440, 62.975130, 63.424827, 63.863137,
    64.290624, 64.707809, 65.115178, 65.513179, 65.902237, 66.282743, 66.655066, 67.019550,
    67.376518, 67.726274, 68.069104, 68.405277, 68.735046, 69.058650, 69.376316, 69.688259,
    69.994680, 70.295772, 70.591716, 70.882687, 71.168851, 71.450356, 71.727359, 72.000000,
];

/// Convert K018-FP 6-bit hardware target level (0..63, from bits 14..9 of envelope RAM word)
/// directly through the exact 0x001999FC LUT (`0x0000..0x7800` -> `0.0..1.0`).
#[inline(always)]
fn k018_lvl6_to_amp(lvl6: usize) -> f32 {
    (K018_EXP_LUT[lvl6 & 63] as f32) * (1.0 / 30720.0)
}

/// K018-FP 7-bit harmonic level (0..127) -> linear amplitude.
///
/// Measured against hardware recordings of the v4.0x factory patches (Squared, PsycDeli,
/// Organ X): one level step is ~0.75 dB, i.e. amplitude doubles every 8 steps, exactly the
/// slope of the 0x001999FC table but indexed by the full 7-bit level (not `level >> 1`,
/// which halved the dynamic range and made quiet harmonics ~2x too loud in dB).
#[inline(always)]
fn k018_level7_to_amp(level: f32) -> f32 {
    if level <= 0.0 {
        return 0.0;
    }
    (2.0f32).powf((level.min(127.0) - 127.0) * (1.0 / 8.0))
}

/// Convert K018-FP harmonic level byte (`0x00` = silent, `0xFE` = max) to its 7-bit level.
#[inline(always)]
fn k018_level_byte(raw: u8) -> f32 {
    (raw >> 1) as f32
}

/// Convert K018-FP 9-bit hardware envelope rate code (bits 8..0 from 0x195AFC table!)
/// to per-frame (IFFT_HOP samples) smoothing coefficient.
/// Hardware verified against STMATE.SYS 0x17503C..0x175354 & live k018_ram:
/// - `0x1FF` (511): Time=0 -> instant jump (`1.0`)
/// - `0x1FC` (508): Time=0 table entry -> ~1.5 ms
/// - `0x14E` (334): Time=32 -> ~620 ms
/// - `0x12B` (299): Time=64 -> ~2.1 s
/// - `0x0ED` (237): Time=127 -> ~17.9 s
#[inline(always)]
fn k018_rate9_to_frame_coeff(rate9: u16, sample_rate: f32) -> f32 {
    let r = rate9 & 0x01FF;
    if r == 0 {
        return 0.0; // Hardware HOLD
    }
    if r >= 0x01FD {
        return 1.0; // Instant transition (Time = 0 -> 0x1FF)
    }
    let hop_dt = (IFFT_HOP as f32) / sample_rate;
    let tau = 0.0015 * 2.0f32.powf((508.0 - (r as f32)) * (1.0 / 20.0));
    (hop_dt / tau.max(0.001)).clamp(0.00003, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmStage {
    Attack,
    Decay1,
    Sustain,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmLoop {
    Off,
    /// Loop 1 (`w1.b15=1, w2.b15=1`): D2 end loops back to Attack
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfModMode {
    /// Hardware K018 Triangle LFO (`r6.r9==0x1FF, r7.b15==1, r8.b15==1`)
    LfoTri,
    /// Hardware K018 Sawtooth LFO (`r6.r9==0x1FF, r7.b15==0, r8.b15==1`)
    LfoSaw,
    /// Hardware K018 4-stage Formant Envelope (`regs[6..10]` rates, levels & Loop 1/2)
    Env,
    /// FR30 CPU-driven live `regs[5]` bias (Random LFO / aftertouch / CC / macros)
    CpuDriven,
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

    // K015-FP real-time smoothed parameters (driven live by FR30 OS!)
    pub dca_gain: f32,
    pub dca_target: f32,
    pub dcf_cutoff_hz: f32,
    pub dcf_target_hz: f32,
    pub dcf_q: f32,
    pub dcf_highpass: bool,
    pub dcf_res_dirty: bool,
    // Precomputed SVF coefficients (updated every 16 samples to cut tan() cost 16x!)
    svf_a1: f32,
    svf_a2: f32,
    svf_a3: f32,
    svf_k: f32,
    svf_flat_coeffs: (f32, f32, f32, f32),
    pub svf_ic1: f32,
    pub svf_ic2: f32,
    pub svf_ic3: f32,
    pub svf_ic4: f32,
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
    pub harm_prog: [f32; NUM_HARMONICS],
    pub harm_loop: [HarmLoop; NUM_HARMONICS],
    pub harm_norm_scale: f32,
    pub max_active_harm: usize,
    pub last_ff_bias: f32,
    pub last_ifft_freq_hz: f64,
    pub env_settled: bool,
    /// Last pre-DCF K018 line spectrum (per-harmonic amplitude), for analysis tools.
    pub dbg_shaped: [f32; NUM_HARMONICS],

    // K018-FP 128-Band Formant Filter + Modulation (Hardware LFO Tri/Saw, 4-stage Env, or CPU reg5)
    pub ff_table: [f32; 128], // 0.0..1.0 gain per formant band
    pub ff_bias_base: f32,    // From K018 reg 5 high byte (live updated by CPU!)
    pub ff_mod_mode: FfModMode,
    pub ff_mod_depth: f32, // In formant bands (from reg 1 low byte)
    pub ff_lfo_phase: f32,
    pub ff_lfo_rate_hz: f32,
    pub ff_env_val: f32,
    pub ff_env_prog: f32,
    pub ff_env_stage: HarmStage,
    pub ff_env_loop: HarmLoop,
    pub ff_env_l: [f32; 4], // target levels (-1..+1) from regs[6..10]
    pub ff_env_r: [f32; 4], // per-hop smoothing coeffs from regs[6..10]

    // K015-FP AM Ring Modulation role (verified: keyon[0] bit 3 = Modulator 2k, bit 4 = Carrier 2k+1)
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
    pub silent_samples: u64,

    // Click-free de-click tail on voice steal / hard-off
    pub tail_l: f32,
    pub tail_r: f32,
    pub last_l: f32,
    pub last_r: f32,

    // K015-FP per-voice hardware LFO (decoded from STMATE.SYS register writes):
    //   voice byte 2 = pitch depth, byte 4 = speed, byte 6 = DCA depth (sign-magnitude, 0..32)
    //   key-on 0xF0 = DCF depth (0..63), 0xF5 = wave, 0xF6 = delay, 0xF7 = fade-in (bit 7 set)
    pub lfo_phase: f32,
    pub lfo_time: f32,
    pub lfo_rand: f32,
    /// Current LFO pitch multiplier (applied to the oscillator increment).
    pub lfo_pitch_mul: f64,
    /// Current LFO cutoff multiplier and DCA multiplier.
    pub lfo_cut_mul: f32,
    pub lfo_dca_mul: f32,
    lfo_cut_applied: bool,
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
            hop_pos: 0,
            dca_gain: 0.0,
            dca_target: 0.0,
            dcf_cutoff_hz: 12000.0,
            dcf_target_hz: 12000.0,
            dcf_q: 0.707,
            dcf_highpass: false,
            dcf_res_dirty: false,
            svf_a1: 0.0,
            svf_a2: 0.0,
            svf_a3: 0.0,
            svf_k: 1.414,
            svf_flat_coeffs: (1.0, 0.0, 0.0, 1.414),
            lfo_phase: 0.0,
            lfo_time: 0.0,
            lfo_rand: 0.0,
            lfo_pitch_mul: 1.0,
            lfo_cut_mul: 1.0,
            lfo_dca_mul: 1.0,
            lfo_cut_applied: false,
            svf_ic1: 0.0,
            svf_ic2: 0.0,
            svf_ic3: 0.0,
            svf_ic4: 0.0,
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
            harm_prog: [0.0; NUM_HARMONICS],
            harm_loop: [HarmLoop::Off; NUM_HARMONICS],
            harm_norm_scale: 1.0,
            max_active_harm: 0,
            last_ff_bias: -999.0,
            last_ifft_freq_hz: 0.0,
            env_settled: false,
            dbg_shaped: [0.0; NUM_HARMONICS],
            ff_table: [1.0; 128],
            ff_bias_base: 64.0,
            ff_mod_mode: FfModMode::CpuDriven,
            ff_mod_depth: 0.0,
            ff_lfo_phase: 0.0,
            ff_lfo_rate_hz: 1.0,
            ff_env_val: 0.0,
            ff_env_prog: 0.0,
            ff_env_stage: HarmStage::Attack,
            ff_env_loop: HarmLoop::Off,
            ff_env_l: [0.0; 4],
            ff_env_r: [0.1; 4],
            am_role: AmRole::None,
            pcm_addr: 0,
            pcm_len: 0,
            pcm_loop: false,
            pcm_pos: 0.0,
            k018_regs: [0; 12],
            k015_voice: [0; 7],
            k015_keyon: [0; 32],
            age_samples: 0,
            silent_samples: 0,
            tail_l: 0.0,
            tail_r: 0.0,
            last_l: 0.0,
            last_r: 0.0,
        }
    }
}

/// One TPT state-variable filter stage (lowpass, or highpass when `hp`).
/// Inverse of the OS's resonance split across the two K015-FP DCF stages (see `sync_res_from_k015`).
fn dcf_res_index(a: u8, b: u8) -> u8 {
    match (a, b) {
        (0, 0) => 0,
        (0, _) => 1,
        (1, _) => 2,
        (2, 1) | (2, 0) => 3,
        (2, _) => 4,
        (3, 0) | (3, 1) => 5,
        (3, 2) => 6,
        _ => 7,
    }
}

/// K015-FP LFO speed byte (0..127) -> Hz. Exponential fit to vibrato measured on hardware
/// recordings (speed 82..85 -> 3.05 Hz, 89 -> 4.2 Hz, 93 -> 5.0 Hz); about 0.04..30 Hz overall.
pub fn k015_lfo_hz(speed: u8) -> f32 {
    3.05 * ((speed as f32 - 83.5) / 13.3).exp2()
}

/// Cents of vibrato per unit of the K015-FP LFO pitch-depth byte (measured: byte 11..13 -> ~±10 c triangle).
const LFO_CENTS_PER_UNIT: f32 = 0.85;

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn svf_stage(
    x: f32,
    ic1: &mut f32,
    ic2: &mut f32,
    a1: f32,
    a2: f32,
    a3: f32,
    k: f32,
    hp: bool,
) -> f32 {
    let v3 = x - *ic2;
    let v1 = a1 * *ic1 + a2 * v3;
    let v2 = *ic2 + a2 * *ic1 + a3 * v3;
    *ic1 = 2.0 * v1 - *ic1;
    *ic2 = 2.0 * v2 - *ic2;
    if hp {
        x - k * v1 - v2
    } else {
        v2
    }
}

impl AdditiveVoice {
    #[inline]
    fn update_svf_coeffs(&mut self, sr: f32) {
        let fc = self.dcf_cutoff_hz.clamp(35.0, sr * 0.42);
        let q = self.dcf_q.clamp(0.707, 7.5);
        let g = (PI * fc / sr).tan();
        let k = 1.0 / q;
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        self.svf_a1 = a1;
        self.svf_a2 = a2;
        self.svf_a3 = a3;
        self.svf_k = k;
        let kb = std::f32::consts::SQRT_2;
        let b1 = 1.0 / (1.0 + g * (g + kb));
        self.svf_flat_coeffs = (b1, g * b1, g * g * b1, kb);
    }

    /// Advance the K015-FP hardware LFO by `dt` seconds and refresh its pitch/cutoff/DCA multipliers.
    fn tick_lfo(&mut self, dt: f32) {
        let wave = self.k015_keyon[0x15];
        let speed = self.k015_voice[4] & 0x7F;
        let pitch_dep = self.k015_voice[2] as f32;
        let dca_raw = self.k015_voice[6];
        let dcf_dep = (self.k015_keyon[0x10] & 0x7F) as f32;
        self.lfo_time += dt;
        if pitch_dep == 0.0 && dcf_dep == 0.0 && (dca_raw & 0x7F) == 0 {
            self.lfo_pitch_mul = 1.0;
            self.lfo_cut_mul = 1.0;
            self.lfo_dca_mul = 1.0;
            return;
        }
        let prev = self.lfo_phase;
        self.lfo_phase = (self.lfo_phase + k015_lfo_hz(speed) * dt).fract();
        let ph = self.lfo_phase;
        let l = match wave {
            1 => 1.0 - 4.0 * (ph - 0.5).abs(), // triangle
            3 => {
                if ph < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            } // square
            4 => 1.0 - 2.0 * ph,               // sawtooth
            5 => (ph * std::f32::consts::TAU).sin(), // sine
            _ => {
                // random: new value each cycle
                if ph < prev {
                    let x = (self.lfo_time * 12_345.679).sin() * 43_758.547;
                    self.lfo_rand = 2.0 * (x - x.floor()) - 1.0;
                }
                self.lfo_rand
            }
        };
        // Delay onset and fade-in (key-on 0xF6/0xF7, bit 7 = enable flag). Units are not yet
        // measured on hardware: 20 ms per step for delay, 30 ms per step for fade-in.
        let delay = (self.k015_keyon[0x16] & 0x7F) as f32 * 0.02;
        let fade = (self.k015_keyon[0x17] & 0x7F) as f32 * 0.03;
        let t = self.lfo_time - delay;
        let g = if t <= 0.0 {
            0.0
        } else if fade > 0.0 {
            (t / fade).min(1.0)
        } else {
            1.0
        };
        let lg = l * g;
        self.lfo_pitch_mul = ((pitch_dep * LFO_CENTS_PER_UNIT * lg / 1200.0) as f64).exp2();
        // DCF depth in cutoff-byte steps (36 steps per octave).
        self.lfo_cut_mul = (dcf_dep * lg / DCF_STEPS_PER_OCTAVE).exp2();
        let dca_dep = (dca_raw & 0x3F) as f32 / 32.0;
        let dca_l = if (dca_raw & 0x80) != 0 { -lg } else { lg };
        self.lfo_dca_mul = 1.0 - dca_dep.min(1.0) * 0.5 * (1.0 - dca_l);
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
    fn sync_res_from_k015(&mut self) {
        self.dcf_highpass = (self.k015_keyon[9] & 0x80) != 0;
        // Key-on bytes 9/10 are the two cascaded DCF stages; bits 0..1 of each carry a 2-bit Q.
        // The OS splits patch resonance 0..7 as (0,0)(0,1)(1,1)(2,1)(2,2)(3,1)(3,2)(3,3).
        let res = dcf_res_index(self.k015_keyon[9] & 3, self.k015_keyon[10] & 3);
        let res_norm = res as f32 * (1.0 / 7.0);
        let new_q = 0.707 + res_norm * res_norm * 4.8;
        if (new_q - self.dcf_q).abs() > 0.005 {
            self.dcf_q = new_q;
            self.dcf_res_dirty = true;
        }
    }

    #[inline]
    fn sync_from_k015(&mut self, sr: f64, tables: &IfftTables) {
        self.sync_pitch_from_k015(sr);
        self.dcf_target_hz = tables.dcf_cutoff_lut[self.k015_voice[3] as usize];
        self.sync_res_from_k015();
        self.dca_target = tables.dca_gain_lut[(self.k015_voice[5] & 0x7F) as usize];
    }

    /// Decode true K015-FP hardware stereo pan from `k015_keyon[0x1A]` (`0x00` = L, `0x7D..0x7F` = C, `0xFE` = R).
    #[inline]
    fn sync_pan_from_k015(&mut self) {
        let pan_norm = (self.k015_keyon[0x1A] as f32 * (1.0 / 254.0)).clamp(0.0, 1.0);
        let ang = pan_norm * (PI * 0.5);
        self.pan_l = ang.cos();
        self.pan_r = ang.sin();
    }

    /// Load 64-harmonic spectrum, 128-band Formant Filter, and 4-stage harmonic envelope rates
    /// directly from K018-FP shared RAM (`0x00800400..0x008183FF`) and `regs[0..10]`.
    fn load_k018_state(&mut self, k018_ram: &[u8], sr: f32, ifft: &IfftTables, midi_vel: u8) {
        let page_soft = (self.k018_regs[0] & 0xFF) as usize;
        let page_loud = ((self.k018_regs[0] >> 8) & 0xFF) as usize;
        let page_ff = (self.k018_regs[2] & 0xFF) as usize;
        let rate_blk = (self.k018_regs[3] & 0x7F) as usize;

        let off_soft = page_soft * 0x80;
        let off_loud = page_loud * 0x80;
        let off_ff = page_ff * 0x80;
        let off_rates = rate_blk * 0x200;

        // Decode K018-FP Formant Filter Bias & Modulation Mode from regs[1, 5, 6, 7, 8, 9]
        self.ff_bias_base = ((self.k018_regs[5] >> 8) & 0x7F) as f32;
        let reg1_lo = (self.k018_regs[1] & 0xFF) as f32;
        self.ff_mod_depth = if reg1_lo > 0.0 {
            (reg1_lo / 127.0) * 16.0
        } else {
            0.0
        };

        // Verified against STMATE.SYS live register probes:
        // - CPU-driven (Random LFO / macro / aftertouch): r6 & 0x0FFF == 0x01FF && r7 == 0x02BF
        // - Hardware Triangle LFO: (r6 & 0x01FF) == 0x01FF && r7.b15 == 1 && r8.b15 == 1
        // - Hardware Sawtooth LFO: (r6 & 0x01FF) == 0x01FF && r7.b15 == 0 && r8.b15 == 1
        // - Hardware 4-Stage Formant Envelope: regs[6..10] carry 6-bit levels (bits 14..9),
        //   9-bit rates (bits 8..0), and Loop 1 / Loop 2 flags (r7.b15, r8.b15)!
        let r6 = self.k018_regs[6];
        let r7 = self.k018_regs[7];
        let r8 = self.k018_regs[8];
        let r9 = self.k018_regs[9];
        if (r6 & 0x0FFF) == 0x01FF && r7 == 0x02BF {
            self.ff_mod_mode = FfModMode::CpuDriven;
        } else if (r6 & 0x01FF) == 0x01FF && (r7 & 0x8000) != 0 && (r8 & 0x8000) != 0 {
            self.ff_mod_mode = FfModMode::LfoTri;
            let rate_byte = (r7 & 0xFF).max(1) as f32;
            self.ff_lfo_rate_hz = 0.12 + (rate_byte / 191.0).powi(2) * 8.0;
        } else if (r6 & 0x01FF) == 0x01FF && (r8 & 0x8000) != 0 {
            self.ff_mod_mode = FfModMode::LfoSaw;
            let rate_byte = (r7 & 0xFF).max(1) as f32;
            self.ff_lfo_rate_hz = 0.12 + (rate_byte / 191.0).powi(2) * 8.0;
        } else {
            self.ff_mod_mode = FfModMode::Env;
            let lvl_of = |w: u16| -> f32 {
                let l6 = ((w >> 9) & 0x3F) as f32;
                (l6 - 32.0) * (1.0 / 32.0) // signed -1.0..+1.0
            };
            self.ff_env_l = [lvl_of(r6), lvl_of(r7), lvl_of(r8), lvl_of(r9)];
            self.ff_env_r = [
                ifft.rate9_lut[(r6 & 0x1FF) as usize],
                ifft.rate9_lut[(r7 & 0x1FF) as usize],
                ifft.rate9_lut[(r8 & 0x1FF) as usize],
                ifft.rate9_lut[(r9 & 0x1FF) as usize].max(0.00008),
            ];
            self.ff_env_loop = match ((r7 & 0x8000) != 0, (r8 & 0x8000) != 0) {
                (true, true) => HarmLoop::Loop1,
                (false, true) => HarmLoop::Loop2,
                _ => HarmLoop::Off,
            };
        }
        self.ff_lfo_phase = 0.0;
        self.ff_env_val = 0.0;
        self.ff_env_prog = 0.0;
        self.ff_env_stage = HarmStage::Attack;

        // Load 128-band Formant Filter table (0x00 = cut, 0xFE = 0 dB pass)
        for (b, slot) in self.ff_table.iter_mut().enumerate() {
            // STMATE.SYS stores band `b` at byte `b ^ 1` (16-bit word, low band in the low byte)
            let raw = if ifft.ff_flat {
                0xFE
            } else {
                k018_ram.get(off_ff + (b ^ 1)).copied().unwrap_or(0xFE)
            };
            let g = (raw as f32) * (1.0 / 254.0);
            // ~36 dB formant filter dynamic range
            *slot = g * g * g;
        }

        let vel_blend = (midi_vel as f32 / 127.0).clamp(0.0, 1.0);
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

            let base_amp = if morph_mode {
                1.0
            } else {
                let lvl_soft = k018_level_byte((read_u16(off_soft, h) >> 8) as u8);
                let lvl_loud = k018_level_byte((read_u16(off_loud, h) >> 8) as u8);
                // Soft/Loud velocity morph happens in the level (log) domain; a silent
                // endpoint stays silent rather than fading in from -95 dB.
                if lvl_soft <= 0.0 && lvl_loud <= 0.0 {
                    0.0
                } else if lvl_soft <= 0.0 || lvl_loud <= 0.0 {
                    k018_level7_to_amp(lvl_soft.max(lvl_loud))
                        * if lvl_soft <= 0.0 {
                            vel_blend
                        } else {
                            1.0 - vel_blend
                        }
                } else {
                    k018_level7_to_amp(lvl_soft + (lvl_loud - lvl_soft) * vel_blend)
                }
            };

            // Exact K018-FP 4-stage hardware envelope words from +0x200..+0x3FF (decoded from 0x175060..0x175376!):
            //   bits 14..9 = 6-bit target level (0..63 -> K018_EXP_LUT)
            //   bits  8..0 = 9-bit hardware rate code (0x1FF = instant/HOLD)
            //   bit  15    = loop flags: (w1.b15=1, w2.b15=1) = Loop 1; (w1.b15=0, w2.b15=1) = Loop 2
            let w_atk = read_u16(off_rates, h * 4);
            let w_d1 = read_u16(off_rates, h * 4 + 1);
            let w_d2 = read_u16(off_rates, h * 4 + 2);
            let w_rel = read_u16(off_rates, h * 4 + 3);

            // Envelope target multipliers from hardware 6-bit levels (normalized to full scale 0..1)
            let l1_hw = k018_lvl6_to_amp(((w_atk >> 9) & 0x3F) as usize);
            let l2_hw = k018_lvl6_to_amp(((w_d1 >> 9) & 0x3F) as usize);
            let l3_hw = k018_lvl6_to_amp(((w_d2 >> 9) & 0x3F) as usize);
            let l4_hw = k018_lvl6_to_amp(((w_rel >> 9) & 0x3F) as usize);

            // Scale harmonic base level by its per-harmonic hardware envelope curve
            // (keep exact 0.0 for MORF / silent-attack harmonics — no artificial 5% burst!)
            let l1 = base_amp * l1_hw;
            let l2 = base_amp * l2_hw;
            let l3 = base_amp * l3_hw;
            let l4 = base_amp * l4_hw;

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
            let r_rel = ifft.rate9_lut[(w_rel & 0x1FF) as usize].max(0.00008);
            self.harm_r_atk[h] = r_atk;
            self.harm_r_d1[h] = r_d1;
            self.harm_r_d2[h] = r_d2;
            self.harm_r_rel[h] = r_rel;

            // Instant attack if rate is at max, otherwise ramp smoothly from 0
            self.harm_raw[h] = if r_atk >= 0.8 { l1 } else { 0.0 };
            self.harm_prog[h] = if r_atk >= 0.8 { 1.0 } else { 0.0 };
            self.harm_stage[h] = HarmStage::Attack;

            let peak = l1.max(l2).max(l3);
            if peak > 1e-5 {
                max_h = h + 1;
            }
        }

        self.max_active_harm = max_h;
        // No per-voice loudness normalisation: the hardware sums harmonics at their absolute
        // levels, so sparse spectra are quieter than dense ones and source balance is kept.
        self.harm_norm_scale = K018_SUM_SCALE;
        self.last_ff_bias = -999.0;
        self.env_settled = false;

        // Synthesize initial IFFT wavetable frame immediately so frame_prev == frame_curr
        self.hop_pos = 0;
        self.compute_next_ifft_frame(sr, ifft);
        self.frame_prev.copy_from_slice(&self.frame_curr);
    }

    /// Advance per-harmonic envelopes & Formant Filter modulation by one K018-FP frame (`IFFT_HOP`
    /// samples) and run the 256-point Radix-2 IFFT to produce the next time-domain wavetable!
    #[inline]
    fn compute_next_ifft_frame(&mut self, sr: f32, ifft: &IfftTables) {
        self.frame_prev.copy_from_slice(&self.frame_curr);

        // Advance Formant Filter LFO / 4-Stage Hardware Envelope modulation
        let hop_dt = (IFFT_HOP as f32) / sr;
        let ff_mod = match self.ff_mod_mode {
            FfModMode::LfoTri => {
                // Hardware K018 Triangle LFO (-1..+1)
                self.ff_lfo_phase = (self.ff_lfo_phase + self.ff_lfo_rate_hz * hop_dt).fract();
                let tri = if self.ff_lfo_phase < 0.5 {
                    self.ff_lfo_phase * 4.0 - 1.0
                } else {
                    3.0 - self.ff_lfo_phase * 4.0
                };
                tri * self.ff_mod_depth
            }
            FfModMode::LfoSaw => {
                // Hardware K018 Sawtooth LFO (-1..+1)
                self.ff_lfo_phase = (self.ff_lfo_phase + self.ff_lfo_rate_hz * hop_dt).fract();
                (self.ff_lfo_phase * 2.0 - 1.0) * self.ff_mod_depth
            }
            FfModMode::Env => {
                // Authentic K018-FP 4-stage Formant Envelope (rates, levels & Loop 1 / Loop 2 from regs[6..10])
                if !self.gate && self.ff_env_stage != HarmStage::Release {
                    self.ff_env_stage = HarmStage::Release;
                    self.ff_env_prog = 0.0;
                }
                let stg_idx = match self.ff_env_stage {
                    HarmStage::Attack => 0,
                    HarmStage::Decay1 => 1,
                    HarmStage::Sustain => 2,
                    HarmStage::Release => 3,
                };
                let tgt = self.ff_env_l[stg_idx];
                let r = self.ff_env_r[stg_idx];
                if r > 0.0 {
                    let v = self.ff_env_val + (tgt - self.ff_env_val) * r;
                    self.ff_env_prog += (1.0 - self.ff_env_prog) * r;
                    if self.ff_env_prog >= 0.996 {
                        self.ff_env_val = tgt;
                        let next_stage = match self.ff_env_stage {
                            HarmStage::Attack => HarmStage::Decay1,
                            HarmStage::Decay1 => HarmStage::Sustain,
                            HarmStage::Sustain => match self.ff_env_loop {
                                HarmLoop::Loop1 => HarmStage::Attack,
                                HarmLoop::Loop2 => HarmStage::Decay1,
                                HarmLoop::Off => HarmStage::Sustain,
                            },
                            HarmStage::Release => HarmStage::Release,
                        };
                        if next_stage != self.ff_env_stage {
                            self.ff_env_stage = next_stage;
                            self.ff_env_prog = 0.0;
                        }
                    } else {
                        self.ff_env_val = v;
                    }
                }
                self.ff_env_val * self.ff_mod_depth
            }
            FfModMode::CpuDriven => 0.0, // FR30 CPU directly updates self.ff_bias_base via K018 reg 5!
        };

        let ff_bias = (self.ff_bias_base - 32.0) + ff_mod;
        // Fast path: if all harmonic envelopes have settled AND formant bias hasn't moved, reuse current frame!
        if self.env_settled && (ff_bias - self.last_ff_bias).abs() < 0.02 {
            return;
        }
        self.last_ff_bias = ff_bias;
        self.last_ifft_freq_hz = self.freq_hz;

        let nyquist = (sr as f64) * 0.44;
        let scale = self.harm_norm_scale;
        let max_h = self.max_active_harm;

        let mut shaped = [0.0f32; NUM_HARMONICS];
        let mut active_h = 0usize;
        let mut all_settled = true;

        for h in 0..max_h {
            // Exact frequency-domain brick-wall bandlimiting before IFFT -> ZERO aliasing!
            let h_freq = self.freq_hz * ((h + 1) as f64);
            if h_freq >= nyquist {
                break;
            }

            // Step authentic K018-FP 4-stage harmonic envelope with per-stage progress timer
            // so zero-delta stages (e.g. MORF l1=0 silent-attack delay) hold for their full duration.
            let cur = self.harm_raw[h];
            let next = match self.harm_stage[h] {
                HarmStage::Attack => {
                    all_settled = false;
                    let tgt = self.harm_l1[h];
                    let r = self.harm_r_atk[h];
                    if r == 0.0 {
                        cur // HOLD
                    } else {
                        let v = cur + (tgt - cur) * r;
                        self.harm_prog[h] += (1.0 - self.harm_prog[h]) * r;
                        if self.harm_prog[h] >= 0.996 {
                            self.harm_stage[h] = HarmStage::Decay1;
                            self.harm_prog[h] = 0.0;
                            tgt
                        } else {
                            v
                        }
                    }
                }
                HarmStage::Decay1 => {
                    all_settled = false;
                    let tgt = self.harm_l2[h];
                    let r = self.harm_r_d1[h];
                    if r == 0.0 {
                        cur
                    } else {
                        let v = cur + (tgt - cur) * r;
                        self.harm_prog[h] += (1.0 - self.harm_prog[h]) * r;
                        if self.harm_prog[h] >= 0.996 {
                            self.harm_stage[h] = HarmStage::Sustain;
                            self.harm_prog[h] = 0.0;
                            tgt
                        } else {
                            v
                        }
                    }
                }
                HarmStage::Sustain => {
                    let tgt = self.harm_l3[h];
                    let r = self.harm_r_d2[h];
                    if r == 0.0 {
                        cur
                    } else {
                        self.harm_prog[h] += (1.0 - self.harm_prog[h]) * r;
                        if self.harm_prog[h] >= 0.996 {
                            match self.harm_loop[h] {
                                HarmLoop::Loop1 => {
                                    self.harm_stage[h] = HarmStage::Attack;
                                    self.harm_prog[h] = 0.0;
                                    all_settled = false;
                                }
                                HarmLoop::Loop2 => {
                                    self.harm_stage[h] = HarmStage::Decay1;
                                    self.harm_prog[h] = 0.0;
                                    all_settled = false;
                                }
                                HarmLoop::Off => {}
                            }
                            tgt
                        } else {
                            all_settled = false;
                            cur + (tgt - cur) * r
                        }
                    }
                }
                HarmStage::Release => {
                    let tgt = self.harm_l4[h];
                    let r = self.harm_r_rel[h];
                    self.harm_prog[h] += (1.0 - self.harm_prog[h]) * r;
                    if self.harm_prog[h] >= 0.997 {
                        tgt
                    } else {
                        all_settled = false;
                        cur + (tgt - cur) * r
                    }
                }
            };
            self.harm_raw[h] = next;

            // Apply K018-FP 128-Band Formant Filter (1 band per semitone, precomputed log2 table!)
            let band_f = (ff_bias + HARM_SEMITONES[h]) * ifft.ff_band_per_st + ifft.ff_band_offset;
            let ff_gain = if band_f <= 0.0 {
                self.ff_table[0]
            } else if band_f >= 127.0 {
                self.ff_table[127]
            } else {
                let b0 = band_f as usize;
                let frac = band_f - (b0 as f32);
                self.ff_table[b0] + (self.ff_table[b0 + 1] - self.ff_table[b0]) * frac
            };

            let amp = next * ff_gain * scale;
            if amp > 1e-6 {
                shaped[h] = amp;
                active_h = h + 1;
            }
        }

        self.env_settled = all_settled;
        self.dbg_shaped = shaped;

        if active_h > 0 {
            ifft.synthesize_frame(&shaped, active_h, &mut self.frame_curr);
            // Respect K018-FP 16-bit fixed-point wavetable peak headroom (prevents coherent-phase spikes)
            let mut pk = 0.0f32;
            for &s in &self.frame_curr {
                pk = pk.max(s.abs());
            }
            if pk > 1.25 {
                let inv = 1.25 / pk;
                for s in &mut self.frame_curr {
                    *s *= inv;
                }
            }
        } else {
            self.frame_curr.fill(0.0);
        }
    }
}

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
            if voice.active {
                voice.tail_l += voice.last_l;
                voice.tail_r += voice.last_r;
                voice.last_l = 0.0;
                voice.last_r = 0.0;
                self.tail_mask |= 1u64 << v;
            }
            voice.gate = false;
            voice.active = false;
            voice.am_role = AmRole::None;
            self.active_mask &= !(1u64 << v);
            if self.trace {
                println!(
                    "[K015 ch{} v{:02}] HARD OFF ctrl0={:02x}",
                    chip, chip_v, ctrl0
                );
            }
            return;
        }

        self.keyon_count += 1;
        voice.k015_keyon.copy_from_slice(&k015_ram[0xE0..0x100]);

        // Bit 6 (0x40) of stage[0] (0x0900E0) = K018-FP Additive ASIC source (chip 0 only)!
        let is_additive = chip == 0 && (voice.k015_keyon[0] & 0x40) != 0;
        voice.is_additive = is_additive;

        // K015-FP AM Ring Modulation flags (verified on STMATE.SYS):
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
                //   stage[4..6]    = 16-bit sample/loop length
                voice.pcm_loop = (voice.k015_keyon[0] & 0x80) != 0;
                voice.pcm_addr = ((voice.k015_keyon[1] as u32) << 16)
                    | ((voice.k015_keyon[2] as u32) << 8)
                    | (voice.k015_keyon[3] as u32);
                voice.pcm_len = ((voice.k015_keyon[4] as u32) << 8) | (voice.k015_keyon[5] as u32);
                voice.pcm_pos = 0.0;
                voice.active = voice.pcm_len > 0;
                voice.gate = voice.active;
                voice.age_samples = 0;
                voice.silent_samples = 0;
                voice.lfo_phase = 0.0;
                voice.lfo_time = 0.0;
                voice.svf_ic1 = 0.0;
                voice.svf_ic2 = 0.0;
                voice.svf_ic3 = 0.0;
                voice.svf_ic4 = 0.0;
                voice.dca_gain = 0.0; // smooth 1 ms fade-in
                voice.sync_from_k015(self.sample_rate as f64, &self.ifft);
                voice.dcf_cutoff_hz = voice.dcf_target_hz;
                voice.update_svf_coeffs(self.sample_rate);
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
                        voice.dcf_target_hz,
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
        voice.lfo_phase = 0.0;
        voice.lfo_time = 0.0;
        voice.phase = 0.0;
        voice.svf_ic1 = 0.0;
        voice.svf_ic2 = 0.0;
        voice.svf_ic3 = 0.0;
        voice.svf_ic4 = 0.0;
        self.active_mask |= 1u64 << v;

        // Snapshot K018-FP per-voice control registers (`0x800000 + r*0x40 + v*2`)
        for (r, slot) in voice.k018_regs.iter_mut().enumerate() {
            let off = r * 0x40 + chip_v * 2;
            if off + 1 < k018_ram.len() {
                *slot = u16::from_be_bytes([k018_ram[off], k018_ram[off + 1]]);
            }
        }

        voice.sync_from_k015(self.sample_rate as f64, &self.ifft);
        voice.dca_gain = 0.0; // smooth 1 ms fade-in
        voice.dcf_cutoff_hz = voice.dcf_target_hz;
        voice.update_svf_coeffs(self.sample_rate);
        voice.load_k018_state(
            k018_ram,
            self.sample_rate,
            &self.ifft,
            self.last_midi_velocity,
        );
        voice.sync_pan_from_k015();

        if self.trace {
            println!(
                "[K018 v{:02}] ON  freq={:7.2}Hz dca={:3} cut={:5.0}Hz Q={:.2} harms={:2} ff_mode={:?} ff_bias={:.0} pan=0x{:02X} am={:?}",
                v,
                voice.freq_hz,
                voice.k015_voice[5],
                voice.dcf_target_hz,
                voice.dcf_q,
                voice.max_active_harm,
                voice.ff_mod_mode,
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
            3 => voice.dcf_target_hz = self.ifft.dcf_cutoff_lut[val as usize],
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
                        voice.harm_prog[h] = 0.0;
                    }
                }
            }
            // Reg 4 (`0x800100 + v*2`): bit 15 = K018 voice run/mute flag (cleared at 0x1742f6)
            4 => {
                let was_run = (old & 0x8000) != 0;
                let now_run = (val & 0x8000) != 0;
                if was_run && !now_run && voice.gate {
                    voice.gate = false;
                    voice.env_settled = false;
                    for h in 0..voice.max_active_harm {
                        voice.harm_stage[h] = HarmStage::Release;
                        voice.harm_prog[h] = 0.0;
                    }
                }
            }
            // Reg 5 (`0x800140 + v*2`): live CPU-driven Formant Filter Bias (LFO/aftertouch/CC)!
            5 => {
                voice.ff_bias_base = ((val >> 8) & 0x7F) as f32;
            }
            _ => {}
        }
    }

    /// Render a block of `n` stereo samples using voice-outer / sample-inner L1-cache-friendly
    /// sparse active-voice bitmask iteration, with hardware K015-FP AM ring modulation between
    /// paired even/odd voices (`2k` Modulator -> `2k+1` Carrier).
    pub fn render_block(&mut self, out: &mut [(f32, f32)]) {
        let sr = self.sample_rate;
        let inv_hop = 1.0f32 / (IFFT_HOP as f32);

        for chunk in out.chunks_mut(64) {
            let n = chunk.len();
            let mut buf_l = [0.0f32; 64];
            let mut buf_r = [0.0f32; 64];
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
                // even if its paired odd carrier (2k+1) decays before it!
                let is_am_mod_role = self.voices[v].am_role == AmRole::Modulator;
                let is_am_mod_active = is_am_mod_role
                    && (v + 1) < NUM_VOICES
                    && (active_snapshot & (1u64 << (v + 1))) != 0
                    && self.voices[v + 1].am_role == AmRole::Carrier;
                let is_am_car_role = self.voices[v].am_role == AmRole::Carrier;
                let has_am_mod = is_am_car_role && am_mod_voice == v.wrapping_sub(1);

                let voice = &mut self.voices[v];
                voice.tick_lfo(n as f32 / sr);
                let lfo_cut_active = voice.lfo_cut_mul != 1.0;

                // Update SVF coefficients when cutoff OR live resonance moved (or the LFO sweeps it)
                let cut_diff = voice.dcf_target_hz - voice.dcf_cutoff_hz;
                if cut_diff.abs() > 0.25
                    || voice.dcf_res_dirty
                    || voice.age_samples == 0
                    || lfo_cut_active
                    || voice.lfo_cut_applied
                {
                    voice.dcf_cutoff_hz += cut_diff * cut_alpha;
                    voice.dcf_res_dirty = false;
                    let base = voice.dcf_cutoff_hz;
                    voice.dcf_cutoff_hz = base * voice.lfo_cut_mul;
                    voice.update_svf_coeffs(sr);
                    voice.dcf_cutoff_hz = base;
                    voice.lfo_cut_applied = lfo_cut_active;
                }

                let a1 = voice.svf_a1;
                let a2 = voice.svf_a2;
                let a3 = voice.svf_a3;
                let svf_k = voice.svf_k;
                // Pre-stage of the 4-pole mode: same cutoff, Butterworth damping
                let (a1b, a2b, a3b, kb) = voice.svf_flat_coeffs;
                let is_hp = voice.dcf_highpass;
                // Resonant passband gain compensation so high-Q DCF sweeps never overload the summing bus
                let svf_in_gain = 1.0 / (1.0 + (voice.dcf_q - 0.707).max(0.0) * 0.45);
                let mut ic1 = voice.svf_ic1;
                let mut ic2 = voice.svf_ic2;
                let mut ic3 = voice.svf_ic3;
                let mut ic4 = voice.svf_ic4;
                let four_pole = self.ifft.dcf_poles >= 4;
                let mut dca = voice.dca_gain;
                let dca_tgt = voice.dca_target * voice.lfo_dca_mul;
                let pan_l = voice.pan_l;
                let pan_r = voice.pan_r;
                let mut last_l = voice.last_l;
                let mut last_r = voice.last_r;

                if voice.is_additive {
                    let mut phase = voice.phase;
                    let phase_inc = voice.phase_inc * voice.lfo_pitch_mul;

                    for i in 0..n {
                        if voice.hop_pos >= IFFT_HOP {
                            voice.hop_pos = 0;
                            voice.compute_next_ifft_frame(sr, &self.ifft);
                        }
                        let xfade = (voice.hop_pos as f32) * inv_hop;
                        voice.hop_pos += 1;

                        let i0 = (phase as usize) & IFFT_MASK;
                        let i1 = (i0 + 1) & IFFT_MASK;
                        let frac = (phase - (i0 as f64)) as f32;

                        let s_prev = voice.frame_prev[i0]
                            + (voice.frame_prev[i1] - voice.frame_prev[i0]) * frac;
                        let s_curr = voice.frame_curr[i0]
                            + (voice.frame_curr[i1] - voice.frame_curr[i0]) * frac;

                        phase += phase_inc;
                        if phase >= IFFT_SIZE as f64 {
                            phase = phase.rem_euclid(IFFT_SIZE as f64);
                        }

                        let mut raw_sample = (s_prev + (s_curr - s_prev) * xfade) * svf_in_gain;
                        if is_am_car_role {
                            raw_sample = if has_am_mod {
                                raw_sample * am_mod_buf[i] * 2.5
                            } else {
                                0.0
                            };
                        }

                        // K015-FP 2-pole Resonant TPT SVF (DCF Lowpass or Highpass)
                        let mut filt = raw_sample;
                        if four_pole {
                            filt = svf_stage(filt, &mut ic3, &mut ic4, a1b, a2b, a3b, kb, is_hp);
                        }
                        filt = svf_stage(filt, &mut ic1, &mut ic2, a1, a2, a3, svf_k, is_hp);

                        // K015-FP DCA & stereo pan (or AM modulator tap)
                        dca += (dca_tgt - dca) * 0.015;
                        let s = filt * dca;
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

                    for i in 0..n {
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
                                (s0 + (s1 - s0) * frac) * svf_in_gain
                            } else if pos < len_f - 1.0 {
                                let p0 = pos as usize;
                                let frac = (pos - (p0 as f64)) as f32;
                                let s0 = (rom[base + p0] as f32) * (1.0 / 32768.0);
                                let s1 = (rom[base + p0 + 1] as f32) * (1.0 / 32768.0);
                                (s0 + (s1 - s0) * frac) * svf_in_gain
                            } else {
                                0.0
                            }
                        } else {
                            0.0
                        };
                        pos += rate;

                        if is_am_car_role {
                            raw_sample = if has_am_mod {
                                raw_sample * am_mod_buf[i] * 2.5
                            } else {
                                0.0
                            };
                        }

                        let mut filt = raw_sample;
                        if four_pole {
                            filt = svf_stage(filt, &mut ic3, &mut ic4, a1b, a2b, a3b, kb, is_hp);
                        }
                        filt = svf_stage(filt, &mut ic1, &mut ic2, a1, a2, a3, svf_k, is_hp);

                        dca += (dca_tgt - dca) * 0.015;
                        let s = filt * dca;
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

                voice.svf_ic1 = ic1;
                voice.svf_ic2 = ic2;
                voice.svf_ic3 = ic3;
                voice.svf_ic4 = ic4;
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

            // 3. Hardware-calibrated 32-voice mix bus headroom + Effects + transparent soft-knee safety limiter
            const MIX_HEADROOM: f32 = 0.36;
            #[inline(always)]
            fn soft_clip_clean(x: f32) -> f32 {
                // 100% linear below ±0.75 (zero harmonic distortion), smooth asymptotic knee up to ±0.92
                let ax = x.abs();
                if ax <= 0.75 {
                    x
                } else {
                    let excess = ax - 0.75;
                    let shaped = 0.75 + 0.17 * (excess / (excess + 0.17));
                    shaped.copysign(x)
                }
            }

            if self.enable_fx {
                for i in 0..n {
                    let (l, r) = self
                        .fx
                        .process(buf_l[i] * MIX_HEADROOM, buf_r[i] * MIX_HEADROOM);
                    chunk[i] = (soft_clip_clean(l), soft_clip_clean(r));
                }
            } else {
                for i in 0..n {
                    chunk[i] = (
                        soft_clip_clean(buf_l[i] * MIX_HEADROOM),
                        soft_clip_clean(buf_r[i] * MIX_HEADROOM),
                    );
                }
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
    fn real_packed_128pt_ifft_matches_direct_sine_sum() {
        let ifft = IfftTables::new(44_100.0);
        let mut amps = [0.0f32; NUM_HARMONICS];
        for (h, slot) in amps.iter_mut().enumerate() {
            // Mix odd, even, fundamental, and Nyquist-edge harmonic 64!
            *slot = if h == 0 || h == 63 || h % 3 == 0 {
                0.7 / ((h + 1) as f32).sqrt()
            } else {
                0.0
            };
        }
        let mut out = [0.0f32; IFFT_SIZE];
        ifft.synthesize_frame(&amps, NUM_HARMONICS, &mut out);

        let mut max_err = 0.0f32;
        for (n, &sample) in out.iter().enumerate() {
            let mut exact = 0.0f64;
            for (h, &amp) in amps.iter().enumerate() {
                let k = (h + 1) as f64;
                exact += (amp as f64)
                    * (std::f64::consts::TAU * k * (n as f64) / (IFFT_SIZE as f64)).sin();
            }
            let err = (sample - exact as f32).abs();
            max_err = max_err.max(err);
        }
        assert!(
            max_err < 1e-4,
            "128-pt real-packed IFFT diverged from direct sine sum: max_err={max_err}"
        );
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
    fn k018_rate_zero_is_true_hold() {
        assert_eq!(k018_rate9_to_frame_coeff(0, 44_100.0), 0.0);
        assert!(k018_rate9_to_frame_coeff(1, 44_100.0) > 0.0);
        assert!(
            k018_rate9_to_frame_coeff(0x1FF, 44_100.0) > k018_rate9_to_frame_coeff(0x80, 44_100.0)
        );
    }

    #[test]
    fn k018_slow_attack_uses_midi_velocity_and_respects_zero_attack_and_long_release() {
        let mut synth = K5000Synth::new(44_100.0);
        // Set up K018 shared RAM:
        //   page 0 (0x000..0x07F): Soft harmonics = 0
        //   page 1 (0x080..0x0FF): Loud harmonics = max (0xFE00)
        //   page 2 (0x100..0x17F): Formant table = open (0xFE)
        //   rate_blk 1 (0x200..0x3FF): 4-stage envelopes
        let mut k018_ram = vec![0u8; 4096];
        // Formant page (page 2 = 0x100): all open
        for b in 0..128 {
            k018_ram[0x100 + b] = 0xFE;
        }
        let mut write_u16 = |off: usize, val: u16| {
            k018_ram[off] = (val >> 8) as u8;
            k018_ram[off + 1] = (val & 0xFF) as u8;
        };
        // Loud page (page 1 = 0x80): H0 & H1 loud = 0xFE00, Soft page (page 0 = 0x00) = 0x0000
        write_u16(0x80, 0xFE00);
        write_u16(0x82, 0xFE00);
        // Rate block 1 (0x200):
        //   H0: l1=63 r1=0x1FF, l2=63 r2=0, l3=63 r3=0, l4=0 r_rel=1 (very slow release!)
        write_u16(0x200, (63 << 9) | 0x1FF);
        write_u16(0x202, 63 << 9);
        write_u16(0x204, 63 << 9);
        write_u16(0x206, 1); // r_rel = 1, l4 = 0
                             //   H1: l1=0 (MORF silent attack!), r1=0x100, l2=63 r2=0x100
        write_u16(0x208, 0x100); // l1 = 0!
        write_u16(0x20A, (63 << 9) | 0x100);

        synth.voices[0].active = true;
        synth.voices[0].is_additive = true;
        synth.voices[0].k018_regs[0] = 1 << 8; // loud=page 1, soft=page 0
        synth.voices[0].k018_regs[2] = 2; // ff=page 2
        synth.voices[0].k018_regs[3] = 1; // rate_blk=1
                                          // Simulate slow-attack pad: live K015 DCA [5] == 0, MIDI velocity == 127!
        synth.voices[0].k015_voice = [0; 7];
        synth.voices[0].load_k018_state(&k018_ram, 44_100.0, &synth.ifft, 127);

        // Must pick Loud (not Soft=0) despite live DCA gain == 0!
        assert!(
            synth.voices[0].harm_l1[0] > 0.5,
            "Slow-attack pad fell back to Soft=0: {}",
            synth.voices[0].harm_l1[0]
        );
        // Harmonic 1 had l1 == 0 (MORF silent attack) — must NOT get a 0.05 floor burst,
        // and must remain in Attack stage on frame 1 (zero-delta stage progress timer holds!)
        assert_eq!(synth.voices[0].harm_l1[1], 0.0);
        assert_eq!(synth.voices[0].harm_stage[1], HarmStage::Attack);

        // Live pitch shift (>0.5%) must invalidate env_settled so Nyquist bandlimiting updates
        synth.voices[0].env_settled = true;
        synth.voices[0].k015_voice[1] = 80;
        synth.voices[0].sync_pitch_from_k015(44_100.0);
        assert!(
            !synth.voices[0].env_settled,
            "Live pitch change failed to invalidate env_settled"
        );

        // Verify slow harmonic release (r_rel=1) persists well past 500 ms (~172 frames)
        let mut cur = synth.voices[0].harm_l1[0];
        let r = synth.voices[0].harm_r_rel[0];
        let t = synth.voices[0].harm_l4[0];
        for _ in 0..172 {
            cur += (t - cur) * r;
        }
        assert!(
            cur > 0.5 * synth.voices[0].harm_l1[0],
            "Slow harmonic release truncated prematurely: cur={cur}"
        );
    }

    #[test]
    fn live_k015_lfo_depth_write_drives_vibrato_not_resonance_and_am_mod_never_leaks() {
        let mut synth = K5000Synth::new(44_100.0);
        // Voice byte 2 is the hardware LFO pitch depth (decoded from STMATE.SYS), not resonance.
        synth.voices[0].active = true;
        synth.voices[0].k015_keyon[0x15] = 1; // triangle
        synth.voices[0].k015_voice[4] = 90; // speed
        let q_before = synth.voices[0].dcf_q;
        synth.on_k015_voice_write(0, 2, 40);
        assert_eq!(synth.voices[0].dcf_q, q_before);
        let mut peak = 1.0f64;
        for _ in 0..200 {
            synth.voices[0].tick_lfo(0.005);
            peak = peak.max(synth.voices[0].lfo_pitch_mul);
        }
        let cents = 1200.0 * peak.log2();
        assert!(
            (cents - 40.0 * LFO_CENTS_PER_UNIT as f64).abs() < 2.0,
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

        // Mirror case: AM carrier voice (v=1) with inactive modulator (v=0) must stay silent, NOT burst!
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
            peak3 < 1e-6,
            "AM carrier voice burst unmodulated after modulator ended: peak={peak3}"
        );
    }
}
