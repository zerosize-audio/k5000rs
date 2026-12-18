//! Kawai K5000W Audio Silicon Emulation:
//! - K018-FP Additive Synthesis ASIC (real 256-point Radix-2 IFFT wavetable frame synthesis,
//!   exact 0x1999FC log-to-linear table, 64 harmonics × 4-stage envelopes, 128-band Formant Filter
//!   with Formant LFO/Env Modes 0/1/2 + live CPU-driven reg 5 formant bias)
//! - K015-FP 32-voice Tone Generator ASIC (real-time CPU-driven pitch, resonant 2-pole DCF, DCA,
//!   active status bitmask, and optional external PCM Sample ROM reader)
//! - K016-FP 3× Effects DSP interface (bit-banged SPI PRAM/CRAM capture + firmware-driven FX/EQ rack)

use crate::fx::K5000EffectsRack;
use std::f32::consts::{PI, TAU};

pub const NUM_VOICES: usize = 32;
pub const NUM_HARMONICS: usize = 64;
pub const IFFT_SIZE: usize = 256;
pub const IFFT_MASK: usize = IFFT_SIZE - 1;
/// Update K018-FP IFFT wavetable frames every 64 audio samples (~1.45 ms at 44.1 kHz)
pub const IFFT_HOP: usize = 64;

/// Exact 64-entry piecewise-exponential amplitude LUT from STMATE.SYS @ 0x001999FC!
const K018_EXP_LUT: [u16; 64] = [
    0x0000, 0x0020, 0x0040, 0x0060, 0x0080, 0x00a0, 0x00c0, 0x00e0,
    0x0100, 0x0120, 0x0140, 0x0160, 0x0180, 0x01a0, 0x01c0, 0x01e0,
    0x0200, 0x0240, 0x0280, 0x02c0, 0x0300, 0x0340, 0x0380, 0x03c0,
    0x0400, 0x0480, 0x0500, 0x0580, 0x0600, 0x0680, 0x0700, 0x0780,
    0x0800, 0x0900, 0x0a00, 0x0b00, 0x0c00, 0x0d00, 0x0e00, 0x0f00,
    0x1000, 0x1200, 0x1400, 0x1600, 0x1800, 0x1a00, 0x1c00, 0x1e00,
    0x2000, 0x2400, 0x2800, 0x2c00, 0x3000, 0x3400, 0x3800, 0x3c00,
    0x4000, 0x4800, 0x5000, 0x5800, 0x6000, 0x6800, 0x7000, 0x7800,
];

/// Precomputed 256-point Radix-2 IFFT tables (zero trig at runtime).
struct IfftTables {
    bitrev: [u8; IFFT_SIZE],
    tw_re: [f32; IFFT_SIZE / 2],
    tw_im: [f32; IFFT_SIZE / 2],
}

impl IfftTables {
    fn new() -> Self {
        let mut bitrev = [0u8; IFFT_SIZE];
        for i in 0..IFFT_SIZE {
            let mut x = i as u8;
            x = (x >> 4) | (x << 4);
            x = ((x & 0xCC) >> 2) | ((x & 0x33) << 2);
            x = ((x & 0xAA) >> 1) | ((x & 0x55) << 1);
            bitrev[i] = x;
        }
        let mut tw_re = [0.0f32; IFFT_SIZE / 2];
        let mut tw_im = [0.0f32; IFFT_SIZE / 2];
        for k in 0..(IFFT_SIZE / 2) {
            // IFFT uses +i*2*pi*k/N
            let ang = TAU * (k as f32) / (IFFT_SIZE as f32);
            tw_re[k] = ang.cos();
            tw_im[k] = ang.sin();
        }
        Self {
            bitrev,
            tw_re,
            tw_im,
        }
    }

    /// Compute real time-domain 256-sample wavetable from 64 sine harmonic amplitudes
    /// `amps[0..64]` (where `amps[h]` is amplitude of harmonic `h+1`).
    /// For a pure sine sum sum_{k=1..64} A_k sin(2*pi*k*n/N):
    /// X[k] = -i * (A_k / 2), X[N-k] = +i * (A_k / 2) -> IFFT(X) = real sine sum!
    #[inline]
    fn synthesize_frame(&self, amps: &[f32; NUM_HARMONICS], max_h: usize, out: &mut [f32; IFFT_SIZE]) {
        let mut re = [0.0f32; IFFT_SIZE];
        let mut im = [0.0f32; IFFT_SIZE];

        // Load conjugate-symmetric spectrum in bit-reversed order directly!
        let lim = max_h.min(NUM_HARMONICS);
        for h in 0..lim {
            let a = amps[h];
            if a > 1e-6 {
                let k = h + 1;
                let half = a * 0.5;
                // X[k] = (0, -half), X[N-k] = (0, +half)
                im[self.bitrev[k] as usize] = -half;
                im[self.bitrev[IFFT_SIZE - k] as usize] = half;
            }
        }

        // In-place radix-2 Cooley-Tukey IFFT (8 stages for N=256)
        let mut step = 2usize;
        let mut half_step = 1usize;
        let mut tw_stride = IFFT_SIZE / 2;
        while step <= IFFT_SIZE {
            let mut base = 0usize;
            while base < IFFT_SIZE {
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

        out.copy_from_slice(&re);
    }
}

/// Precomputed `12.0 * log2(h + 1)` for h = 0..63 (eliminates runtime `log2()` in K018 Formant Filter).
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

/// Convert K018-FP harmonic level byte (`0x00` = silent, `0xFE` = max, verified on PowerEP/PsycDeli/NemeSys)
/// to linear amplitude using the exact hardware 0x001999FC LUT (`0x0000..0x7800`).
#[inline(always)]
fn k018_level_to_amp(raw: u8) -> f32 {
    let level = raw >> 1; // 0..127 (0x00 -> 0, 0xFE -> 127)
    if level == 0 {
        return 0.0;
    }
    let idx = (level >> 1).min(63) as usize;
    let v0 = K018_EXP_LUT[idx] as f32;
    let v1 = K018_EXP_LUT[(idx + 1).min(63)] as f32;
    let val = if (level & 1) != 0 { 0.5 * (v0 + v1) } else { v0 };
    val * (1.0 / 30720.0) // 0x7800 -> 1.0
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
    // Precomputed SVF coefficients (updated every 16 samples to cut tan() cost 16x!)
    svf_a1: f32,
    svf_a2: f32,
    svf_a3: f32,
    svf_k: f32,
    pub svf_ic1: f32,
    pub svf_ic2: f32,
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
    pub harm_loop: [bool; NUM_HARMONICS],
    pub harm_norm_scale: f32,
    pub max_active_harm: usize,
    pub last_ff_bias: f32,
    pub env_settled: bool,

    // K018-FP 128-Band Formant Filter + Modulation (Modes 0=LFO, 1=Env, 2=CPU-driven reg5)
    pub ff_table: [f32; 128], // 0.0..1.0 gain per formant band
    pub ff_bias_base: f32,    // From K018 reg 5 high byte (live updated by CPU!)
    pub ff_mod_mode: u8,      // 0 = LFO, 1 = Env, 2 = CPU-driven
    pub ff_mod_depth: f32,    // In formant bands (from reg 1 low byte)
    pub ff_lfo_phase: f32,
    pub ff_lfo_rate_hz: f32,
    pub ff_env_val: f32,
    pub ff_env_stage: u8, // 0=atk, 1=dec, 2=rel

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
            svf_a1: 0.0,
            svf_a2: 0.0,
            svf_a3: 0.0,
            svf_k: 1.414,
            svf_ic1: 0.0,
            svf_ic2: 0.0,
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
            harm_loop: [false; NUM_HARMONICS],
            harm_norm_scale: 1.0,
            max_active_harm: 0,
            last_ff_bias: -999.0,
            env_settled: false,
            ff_table: [1.0; 128],
            ff_bias_base: 64.0,
            ff_mod_mode: 2,
            ff_mod_depth: 0.0,
            ff_lfo_phase: 0.0,
            ff_lfo_rate_hz: 1.0,
            ff_env_val: 0.0,
            ff_env_stage: 0,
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
    }

    #[inline]
    fn sync_from_k015(&mut self, sr: f64) {
        // K015-FP pitch: vbytes[1] = semitones, vbytes[0] = 1/256 semitone.
        // Calibrated against PowerK5K Src 4 (coarse=0, fine=0, C4=MIDI 60 -> 0x41.3d = 65.23828125).
        let pitch_fp = (self.k015_voice[1] as f64) + (self.k015_voice[0] as f64) / 256.0;
        self.freq_hz = 440.0 * 2.0f64.powf((pitch_fp - 74.23828125) / 12.0);
        self.phase_inc = (self.freq_hz / sr) * (IFFT_SIZE as f64);

        // K015-FP DCF Cutoff (vbytes[3]: 0x00..0xFF), Highpass mode (keyon[9] bit 7),
        // & Resonance (keyon[9..10] bits 0..1 summed 0..6, or live vbytes[2] bits 0..4)
        let cut_norm = (self.k015_voice[3] as f32) / 255.0;
        self.dcf_target_hz = 50.0 * (18000.0f32 / 50.0).powf(cut_norm);
        self.dcf_highpass = (self.k015_keyon[9] & 0x80) != 0;
        let keyon_res = ((self.k015_keyon[9] & 0x03) + (self.k015_keyon[10] & 0x03)) as f32 / 6.0;
        let voice_res = ((self.k015_voice[2] & 0x1F) as f32) / 31.0;
        let res_norm = keyon_res.max(voice_res);
        self.dcf_q = 0.707 + res_norm * res_norm * 6.5;

        // K015-FP DCA Level (vbytes[5]: 0x00..0x7F -> exponential dB gain)
        let dca = self.k015_voice[5] & 0x7F;
        if dca == 0 {
            self.dca_target = 0.0;
        } else {
            let norm = (dca as f32) / 127.0;
            self.dca_target = 10.0f32.powf((norm - 1.0) * 1.8);
        }
    }

    /// Load 64-harmonic spectrum, 128-band Formant Filter, and 4-stage harmonic envelope rates
    /// directly from K018-FP shared RAM (`0x00800400..0x008183FF`) and `regs[0..9]`.
    fn load_k018_state(&mut self, k018_ram: &[u8], sr: f32, ifft: &IfftTables) {
        let page_soft = (self.k018_regs[0] & 0xFF) as usize;
        let page_loud = ((self.k018_regs[0] >> 8) & 0xFF) as usize;
        let page_ff = (self.k018_regs[2] & 0xFF) as usize;
        let rate_blk = (self.k018_regs[3] & 0x7F) as usize;

        let off_soft = page_soft * 0x80;
        let off_loud = page_loud * 0x80;
        let off_ff = page_ff * 0x80;
        let off_rates = rate_blk * 0x200;

        // Decode K018-FP Formant Filter Bias & Modulation Mode from regs[1, 5, 6, 7, 8]
        self.ff_bias_base = ((self.k018_regs[5] >> 8) & 0x7F) as f32;
        let reg1_lo = (self.k018_regs[1] & 0xFF) as f32;
        // Signed/depth formant modulation (in formant bands, ~±18 bands max)
        self.ff_mod_depth = if reg1_lo > 0.0 {
            (reg1_lo / 127.0) * 14.0
        } else {
            0.0
        };

        // Detect Mode 0 (Formant LFO), Mode 1 (Formant Env), Mode 2 (CPU-driven LFO via reg5)
        // from 0x1749FA..0x174AA6 disassembly:
        // Mode 2 sets reg6 = 0x81FF, reg7 = 0x02BF, reg8 = 0x01BF.
        // Mode 0 sets bit 15 on BOTH reg7 & reg8.
        // Mode 1 sets bit 15 on reg8 only.
        let r7 = self.k018_regs[7];
        let r8 = self.k018_regs[8];
        if (self.k018_regs[6] & 0x0FFF) == 0x01FF && r7 == 0x02BF {
            self.ff_mod_mode = 2;
        } else if (r7 & 0x8000) != 0 && (r8 & 0x8000) != 0 {
            self.ff_mod_mode = 0;
            let rate_byte = (r7 & 0xFF).max(1) as f32;
            self.ff_lfo_rate_hz = 0.15 + (rate_byte / 191.0).powi(2) * 8.0;
        } else {
            self.ff_mod_mode = 1;
        }
        self.ff_lfo_phase = 0.0;
        self.ff_env_val = 0.0;
        self.ff_env_stage = 0;

        // Load 128-band Formant Filter table (0x00 = cut, 0xFE = 0 dB pass)
        for b in 0..128 {
            let raw = k018_ram.get(off_ff + b).copied().unwrap_or(0xFE);
            let g = (raw as f32) * (1.0 / 254.0);
            // ~36 dB formant filter dynamic range
            self.ff_table[b] = g * g * g;
        }

        let vel_blend = ((self.k015_voice[5] & 0x7F) as f32 / 127.0).clamp(0.0, 1.0);
        // Hardware-verified K018-FP Morph Mode (STMATE.SYS 0x1744B0..0x1744EE):
        // When Harmonic Morph is active, CPU writes regs[0] = 0xAAAA and regs[3] |= 0x0300.
        // In this silicon mode, harmonic amplitudes come directly from the 4-stage harmonic
        // envelope target levels (w0..w3 bits 14..9 -> K018_EXP_LUT) rather than static Soft/Loud pages!
        let morph_mode =
            (page_soft == 0xAA && page_loud == 0xAA) || ((self.k018_regs[3] & 0x0300) == 0x0300);
        let mut max_h = 0usize;
        let mut energy = 0.0f32;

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
                let lvl_soft = (read_u16(off_soft, h) >> 8) as u8;
                let lvl_loud = (read_u16(off_loud, h) >> 8) as u8;
                let a_soft = k018_level_to_amp(lvl_soft);
                let a_loud = k018_level_to_amp(lvl_loud);
                a_soft * (1.0 - vel_blend) + a_loud * vel_blend
            };

            // Exact K018-FP 4-stage hardware envelope words from +0x200..+0x3FF (decoded from 0x175060..0x175376!):
            //   bits 14..9 = 6-bit target level (0..63 -> K018_EXP_LUT)
            //   bits  8..0 = 9-bit hardware rate code (0x1FF = HOLD)
            //   bit  15    = stage flag (w1 bit 15 = harmonic loop enable)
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
            let l1 = base_amp * l1_hw.max(0.05);
            let l2 = base_amp * l2_hw;
            let l3 = base_amp * l3_hw;
            let l4 = base_amp * l4_hw;

            self.harm_l1[h] = l1;
            self.harm_l2[h] = l2;
            self.harm_l3[h] = l3;
            self.harm_l4[h] = l4;
            self.harm_loop[h] = (w_d1 & 0x8000) != 0;

            let r_atk = k018_rate9_to_frame_coeff(w_atk, sr);
            let r_d1 = k018_rate9_to_frame_coeff(w_d1, sr);
            let r_d2 = k018_rate9_to_frame_coeff(w_d2, sr);
            let r_rel = k018_rate9_to_frame_coeff(w_rel, sr).max(0.015);
            self.harm_r_atk[h] = r_atk;
            self.harm_r_d1[h] = r_d1;
            self.harm_r_d2[h] = r_d2;
            self.harm_r_rel[h] = r_rel;

            // Instant attack if rate is at max, otherwise ramp smoothly from 0
            self.harm_raw[h] = if r_atk >= 0.8 { l1 } else { 0.0 };
            self.harm_stage[h] = HarmStage::Attack;

            let peak = l1.max(l2).max(l3);
            if peak > 1e-5 {
                max_h = h + 1;
                energy += peak * peak;
            }
        }

        self.max_active_harm = max_h;
        self.harm_norm_scale = if energy > 1e-10 {
            (0.78 / energy.sqrt()).clamp(0.15, 24.0)
        } else {
            1.0
        };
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

        // Advance Formant Filter LFO / Envelope modulation
        let hop_dt = (IFFT_HOP as f32) / sr;
        let ff_mod = match self.ff_mod_mode {
            0 => {
                // Formant Filter LFO
                self.ff_lfo_phase = (self.ff_lfo_phase + self.ff_lfo_rate_hz * hop_dt).fract();
                (self.ff_lfo_phase * TAU).sin() * self.ff_mod_depth
            }
            1 => {
                // Formant Filter Envelope
                if !self.gate {
                    self.ff_env_stage = 2;
                }
                match self.ff_env_stage {
                    0 => {
                        self.ff_env_val += (1.0 - self.ff_env_val) * (hop_dt / 0.08).min(0.5);
                        if self.ff_env_val > 0.96 {
                            self.ff_env_stage = 1;
                        }
                    }
                    1 => {
                        self.ff_env_val += (0.35 - self.ff_env_val) * (hop_dt / 0.45).min(0.2);
                    }
                    _ => {
                        self.ff_env_val *= (1.0 - (hop_dt / 0.35).min(0.3)).max(0.0);
                    }
                }
                self.ff_env_val * self.ff_mod_depth
            }
            _ => 0.0, // Mode 2: FR30 CPU directly updates self.ff_bias_base via K018 reg 5!
        };

        let ff_bias = (self.ff_bias_base - 32.0) + ff_mod;
        // Fast path: if all harmonic envelopes have settled AND formant bias hasn't moved, reuse current frame!
        if self.env_settled && (ff_bias - self.last_ff_bias).abs() < 0.02 {
            return;
        }
        self.last_ff_bias = ff_bias;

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

            // Step authentic K018-FP 4-stage harmonic envelope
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
                        if (v - tgt).abs() < 0.001 {
                            self.harm_stage[h] = HarmStage::Decay1;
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
                        if (v - tgt).abs() < 0.001 {
                            self.harm_stage[h] = HarmStage::Sustain;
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
                        let diff = tgt - cur;
                        if diff.abs() < 0.0005 {
                            if self.harm_loop[h] {
                                self.harm_stage[h] = HarmStage::Attack;
                                all_settled = false;
                            }
                            tgt
                        } else {
                            all_settled = false;
                            cur + diff * r
                        }
                    }
                }
                HarmStage::Release => {
                    let tgt = self.harm_l4[h];
                    let diff = tgt - cur;
                    if diff.abs() < 0.0005 {
                        tgt
                    } else {
                        all_settled = false;
                        cur + diff * self.harm_r_rel[h]
                    }
                }
            };
            self.harm_raw[h] = next;

            // Apply K018-FP 128-Band Formant Filter (1 band per semitone, precomputed log2 table!)
            let band_f = ff_bias + HARM_SEMITONES[h];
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
    pub keyon_count: u64,
    pub keyoff_count: u64,
    pub additive_keyons: u64,
    pub pcm_keyons: u64,
    /// Active voice bitmask reported back to K015-FP 0x0900FC..0x0900FF
    pub active_mask: u32,
    /// Bitmask of voices with non-zero de-click tails
    pub tail_mask: u32,
}

impl K5000Synth {
    pub fn new(sample_rate: f32) -> Self {
        let mut voices = Vec::with_capacity(NUM_VOICES);
        for v in 0..NUM_VOICES {
            let mut av = AdditiveVoice::default();
            av.chip_voice = v;
            voices.push(av);
        }
        Self {
            sample_rate,
            voices,
            ifft: IfftTables::new(),
            fx: K5000EffectsRack::new(sample_rate),
            enable_fx: true,
            pcm_rom: None,
            trace: false,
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
            .chunks_exact(2)
            .map(|c| i16::from_be_bytes([c[0], c[1]]))
            .collect();
        self.pcm_rom = Some(samples);
    }

    pub fn reset_voices(&mut self) {
        for v in &mut self.voices {
            v.active = false;
            v.gate = false;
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
        let v = (val & 0x1F) as usize;
        let is_off = (val & 0x80) != 0;

        if chip != 0 {
            return;
        }

        let voice = &mut self.voices[v];
        let voff = v * 7;
        voice.k015_voice.copy_from_slice(&k015_ram[voff..voff + 7]);

        if is_off {
            self.keyoff_count += 1;
            if voice.active {
                voice.tail_l += voice.last_l;
                voice.tail_r += voice.last_r;
                voice.last_l = 0.0;
                voice.last_r = 0.0;
                self.tail_mask |= 1u32 << v;
            }
            voice.gate = false;
            voice.active = false;
            self.active_mask &= !(1u32 << v);
            if self.trace {
                println!("[K015 ch0 v{:02}] HARD OFF ctrl0={:02x}", v, ctrl0);
            }
            return;
        }

        self.keyon_count += 1;
        voice.k015_keyon.copy_from_slice(&k015_ram[0xE0..0x100]);

        // Bit 6 (0x40) of stage[0] (0x0900E0) = K018-FP Additive ASIC source!
        let is_additive = (voice.k015_keyon[0] & 0x40) != 0;
        voice.is_additive = is_additive;

        if voice.active {
            voice.tail_l += voice.last_l;
            voice.tail_r += voice.last_r;
            voice.last_l = 0.0;
            voice.last_r = 0.0;
            self.tail_mask |= 1u32 << v;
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
                voice.pcm_len =
                    ((voice.k015_keyon[4] as u32) << 8) | (voice.k015_keyon[5] as u32);
                voice.pcm_pos = 0.0;
                voice.active = voice.pcm_len > 0;
                voice.gate = voice.active;
                voice.age_samples = 0;
                voice.silent_samples = 0;
                voice.svf_ic1 = 0.0;
                voice.svf_ic2 = 0.0;
                voice.dca_gain = 0.0; // smooth 1 ms fade-in
                voice.sync_from_k015(self.sample_rate as f64);
                voice.dcf_cutoff_hz = voice.dcf_target_hz;
                voice.update_svf_coeffs(self.sample_rate);
                let pan_byte = voice.k015_keyon[0x19] as i32;
                let pan = (((v as i32 % 5) - 2) as f32 * 0.14
                    + ((pan_byte - 96) as f32 * 0.002))
                    .clamp(-0.6, 0.6);
                let ang = (pan + 1.0) * 0.25 * PI;
                voice.pan_l = ang.cos();
                voice.pan_r = ang.sin();
                if voice.active {
                    self.active_mask |= 1u32 << v;
                }
                if self.trace {
                    println!(
                        "[K015 PCM v{:02}] ON  freq={:7.2}Hz dca={:3} cut={:5.0}Hz addr=0x{:06X} len={} loop={}",
                        v,
                        voice.freq_hz,
                        voice.k015_voice[5],
                        voice.dcf_target_hz,
                        voice.pcm_addr,
                        voice.pcm_len,
                        voice.pcm_loop
                    );
                }
            } else {
                // Authentic silicon: no external PCM ROM loaded -> keep PCM source silent
                voice.active = false;
                voice.gate = false;
            }
            return;
        }

        self.additive_keyons += 1;
        voice.active = true;
        voice.gate = true;
        voice.age_samples = 0;
        voice.silent_samples = 0;
        voice.phase = 0.0;
        voice.svf_ic1 = 0.0;
        voice.svf_ic2 = 0.0;
        self.active_mask |= 1u32 << v;

        // Snapshot K018-FP per-voice control registers (`0x800000 + r*0x40 + v*2`)
        for r in 0..12 {
            let off = r * 0x40 + v * 2;
            if off + 1 < k018_ram.len() {
                voice.k018_regs[r] = u16::from_be_bytes([k018_ram[off], k018_ram[off + 1]]);
            }
        }

        voice.sync_from_k015(self.sample_rate as f64);
        voice.dca_gain = 0.0; // smooth 1 ms fade-in
        voice.dcf_cutoff_hz = voice.dcf_target_hz;
        voice.update_svf_coeffs(self.sample_rate);
        voice.load_k018_state(k018_ram, self.sample_rate, &self.ifft);

        // Stereo voice pan from K015 staging + subtle source spread
        let pan_byte = voice.k015_keyon[0x19] as i32;
        let pan = (((v as i32 % 5) - 2) as f32 * 0.14 + ((pan_byte - 96) as f32 * 0.002))
            .clamp(-0.6, 0.6);
        let ang = (pan + 1.0) * 0.25 * PI;
        voice.pan_l = ang.cos();
        voice.pan_r = ang.sin();

        if self.trace {
            println!(
                "[K018 v{:02}] ON  freq={:7.2}Hz dca={:3} cut={:5.0}Hz Q={:.2} harms={:2} ff_mode={} ff_bias={:.0}",
                v,
                voice.freq_hz,
                voice.k015_voice[5],
                voice.dcf_target_hz,
                voice.dcf_q,
                voice.max_active_harm,
                voice.ff_mod_mode,
                voice.ff_bias_base
            );
        }
    }

    /// Update live per-voice K015-FP registers (pitch, DCF cutoff/res, DCA volume).
    #[inline]
    pub fn on_k015_voice_write(&mut self, chip: usize, offset: usize, val: u8) {
        if chip != 0 || offset >= NUM_VOICES * 7 {
            return;
        }
        let v = offset / 7;
        let reg = offset % 7;
        let voice = &mut self.voices[v];
        voice.k015_voice[reg] = val;
        if voice.active {
            voice.sync_from_k015(self.sample_rate as f64);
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
        if reg >= 12 || v >= NUM_VOICES {
            return;
        }
        let word_off = reg * 0x40 + v * 2;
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
            // Reg 5 (`0x800140 + v*2`): live CPU-driven Formant Filter Bias (LFO/aftertouch/CC)!
            5 => {
                voice.ff_bias_base = ((val >> 8) & 0x7F) as f32;
            }
            _ => {}
        }
    }

    /// Render a block of `n` stereo samples using voice-outer / sample-inner L1-cache-friendly
    /// sparse active-voice bitmask iteration.
    pub fn render_block(&mut self, out: &mut [(f32, f32)]) {
        let sr = self.sample_rate;
        let inv_hop = 1.0f32 / (IFFT_HOP as f32);

        for chunk in out.chunks_mut(64) {
            let n = chunk.len();
            let mut buf_l = [0.0f32; 64];
            let mut buf_r = [0.0f32; 64];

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
                    self.tail_mask &= !(1u32 << v);
                } else {
                    voice.tail_l = tl;
                    voice.tail_r = tr;
                }
            }

            // 2. Render each active voice across the entire chunk (L1-resident IFFT tables & register-resident SVF!)
            let mut am = self.active_mask;
            while am != 0 {
                let v = am.trailing_zeros() as usize;
                am &= am - 1;
                let voice = &mut self.voices[v];

                // Update SVF coefficients once per chunk if cutoff is moving
                voice.dcf_cutoff_hz +=
                    (voice.dcf_target_hz - voice.dcf_cutoff_hz) * (1.0 - 0.992f32.powi(n as i32));
                if (voice.dcf_cutoff_hz - voice.dcf_target_hz).abs() > 0.25
                    || voice.age_samples == 0
                {
                    voice.update_svf_coeffs(sr);
                }

                let a1 = voice.svf_a1;
                let a2 = voice.svf_a2;
                let a3 = voice.svf_a3;
                let svf_k = voice.svf_k;
                let is_hp = voice.dcf_highpass;
                // Resonant passband gain compensation so high-Q DCF sweeps never overload the summing bus
                let svf_in_gain = 1.0 / (1.0 + (voice.dcf_q - 0.707).max(0.0) * 0.45);
                let mut ic1 = voice.svf_ic1;
                let mut ic2 = voice.svf_ic2;
                let mut dca = voice.dca_gain;
                let dca_tgt = voice.dca_target;
                let pan_l = voice.pan_l;
                let pan_r = voice.pan_r;
                let mut last_l = voice.last_l;
                let mut last_r = voice.last_r;

                if voice.is_additive {
                    let mut phase = voice.phase;
                    let phase_inc = voice.phase_inc;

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
                            phase -= IFFT_SIZE as f64;
                        }

                        let raw_sample = (s_prev + (s_curr - s_prev) * xfade) * svf_in_gain;

                        // K015-FP 2-pole Resonant TPT SVF (DCF Lowpass or Highpass)
                        let v3 = raw_sample - ic2;
                        let v1 = a1 * ic1 + a2 * v3;
                        let v2 = ic2 + a2 * ic1 + a3 * v3;
                        ic1 = 2.0 * v1 - ic1;
                        ic2 = 2.0 * v2 - ic2;
                        let filt = if is_hp { raw_sample - svf_k * v1 - v2 } else { v2 };

                        // K015-FP DCA & stereo pan
                        dca += (dca_tgt - dca) * 0.015;
                        let s = filt * dca;
                        last_l = s * pan_l;
                        last_r = s * pan_r;
                        buf_l[i] += last_l;
                        buf_r[i] += last_r;
                    }
                    voice.phase = phase;
                } else if let Some(ref rom) = self.pcm_rom {
                    // K015-FP hardware linearly-interpolated 16-bit PCM ROM playback with seamless loop wrap
                    let rate = (voice.freq_hz / 261.62558) * (44100.0 / (sr as f64));
                    let base = voice.pcm_addr as usize;
                    let len = voice.pcm_len as usize;
                    let len_f = len as f64;
                    let looped = voice.pcm_loop;
                    let mut pos = voice.pcm_pos;
                    let rom_len = rom.len();

                    for i in 0..n {
                        let raw_sample = if len > 1 && base + len <= rom_len {
                            if looped {
                                while pos >= len_f {
                                    pos -= len_f;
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

                        let v3 = raw_sample - ic2;
                        let v1 = a1 * ic1 + a2 * v3;
                        let v2 = ic2 + a2 * ic1 + a3 * v3;
                        ic1 = 2.0 * v1 - ic1;
                        ic2 = 2.0 * v2 - ic2;
                        let filt = if is_hp { raw_sample - svf_k * v1 - v2 } else { v2 };

                        dca += (dca_tgt - dca) * 0.015;
                        let s = filt * dca;
                        last_l = s * pan_l;
                        last_r = s * pan_r;
                        buf_l[i] += last_l;
                        buf_r[i] += last_r;
                    }
                    voice.pcm_pos = pos;
                }

                voice.svf_ic1 = ic1;
                voice.svf_ic2 = ic2;
                voice.dca_gain = dca;
                voice.last_l = last_l;
                voice.last_r = last_r;
                voice.age_samples += n as u64;

                if !voice.gate && dca < 1e-4 && dca_tgt < 1e-4 {
                    voice.silent_samples += n as u64;
                    if voice.silent_samples > 256 {
                        voice.active = false;
                        self.active_mask &= !(1u32 << v);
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
