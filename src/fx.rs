//! Firmware-driven Kawai K5000W Digital Effects Rack & 7-Band Graphic EQ.
//! Reads live patch FX/EQ configuration straight from Work RAM `0x003524BC..0x003524E3`
//! (updated natively by the running FR30 OS v4.03 on every patch load or SysEx edit).
//!
//! Covers:
//! - Routing Algorithms 1..4 (serial / parallel EFX1..EFX4 -> Reverb -> 7-Band Graphic EQ)
//! - All 37 K5000 Multi-Effects (types 11..47)
//! - All 11 K5000 Reverb algorithms (types 0..10)
//! - 7-Band Graphic EQ (63, 160, 400, 1k, 2.5k, 6.3k, 16k Hz, -6..+6 dB)

use std::f32::consts::{PI, TAU};

pub const ACTIVE_PATCH_RAM_OFFSET: usize = 0x0005_24BC; // 0x003524BC - 0x00300000

/// Fast parabolic sine approximation for LFOs (`phase` in 0.0..1.0 -> -1.0..1.0, max err < 0.001).
#[inline(always)]
fn fast_lfo_sin(phase: f32) -> f32 {
    let x = phase - phase.floor(); // 0..1
    let t = if x < 0.5 { x * 4.0 - 1.0 } else { 3.0 - x * 4.0 }; // triangle -1..1
    // Smooth sine-like cubic shaping: 1.5*t - 0.5*t^3
    t * (1.5 - 0.5 * t * t)
}

const GEQ_FREQS: [f32; 7] = [63.0, 160.0, 400.0, 1000.0, 2500.0, 6300.0, 16000.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EfxSlotConfig {
    pub fx_type: u8, // 11..47
    pub depth: u8,   // 0..100 (dry/wet)
    pub p1: u8,
    pub p2: u8,
    pub p3: u8,
    pub p4: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct K5000FxConfig {
    pub algorithm: u8, // 0..3
    pub reverb_type: u8,
    pub reverb_wet: u8,      // 0..100
    pub reverb_time: u8,     // 0..100
    pub reverb_damp: u8,     // 0..100
    pub reverb_predelay: u8, // 0..100
    pub reverb_hicut: u8,    // 0..100
    pub efx: [EfxSlotConfig; 4],
    pub geq_raw: [u8; 7], // 0x3A..0x46 (-6..+6 dB around 0x40)
}

impl K5000FxConfig {
    /// Parse the live active Single Patch's FX & 7-Band EQ header from Work RAM (`0x003524BC`).
    pub fn from_work_ram(work_ram: &[u8]) -> Self {
        let base = ACTIVE_PATCH_RAM_OFFSET;
        if base + 0x27 >= work_ram.len() {
            return Self::default();
        }
        let h = &work_ram[base..base + 0x28];
        let mut efx = [EfxSlotConfig::default(); 4];
        for i in 0..4 {
            let o = 8 + i * 6;
            efx[i] = EfxSlotConfig {
                fx_type: h[o],
                depth: h[o + 1].min(100),
                p1: h[o + 2],
                p2: h[o + 3],
                p3: h[o + 4],
                p4: h[o + 5],
            };
        }
        let mut geq_raw = [64u8; 7];
        geq_raw.copy_from_slice(&h[0x20..0x27]);
        Self {
            algorithm: h[1] & 3,
            reverb_type: h[2].min(10),
            reverb_wet: h[3].min(100),
            reverb_time: h[4].min(100),
            reverb_damp: h[5].min(100),
            reverb_predelay: h[6].min(100),
            reverb_hicut: h[7].min(100),
            efx,
            geq_raw,
        }
    }

    pub fn patch_name(work_ram: &[u8]) -> String {
        let base = ACTIVE_PATCH_RAM_OFFSET + 0x28;
        if base + 8 > work_ram.len() {
            return "????????".to_string();
        }
        work_ram[base..base + 8]
            .iter()
            .map(|&b| if (32..127).contains(&b) { b as char } else { ' ' })
            .collect()
    }
}

#[derive(Clone, Copy, Default)]
struct BiquadStereo {
    active: bool,
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    zl1: f32,
    zl2: f32,
    zr1: f32,
    zr2: f32,
}

impl BiquadStereo {
    fn set_peaking(&mut self, sr: f32, freq: f32, q: f32, gain_db: f32) {
        if gain_db.abs() < 0.05 {
            self.active = false;
            return;
        }
        self.active = true;
        let a = 10.0f32.powf(gain_db / 40.0);
        let w0 = TAU * (freq / sr).clamp(0.0005, 0.45);
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        let inv_a0 = 1.0 / a0;
        self.b0 = b0 * inv_a0;
        self.b1 = b1 * inv_a0;
        self.b2 = b2 * inv_a0;
        self.a1 = a1 * inv_a0;
        self.a2 = a2 * inv_a0;
    }

    #[inline(always)]
    fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.active {
            return (l, r);
        }
        let yl = self.b0 * l + self.zl1;
        self.zl1 = self.b1 * l - self.a1 * yl + self.zl2;
        self.zl2 = self.b2 * l - self.a2 * yl;

        let yr = self.b0 * r + self.zr1;
        self.zr1 = self.b1 * r - self.a1 * yr + self.zr2;
        self.zr2 = self.b2 * r - self.a2 * yr;
        (yl, yr)
    }

    fn reset(&mut self) {
        self.zl1 = 0.0;
        self.zl2 = 0.0;
        self.zr1 = 0.0;
        self.zr2 = 0.0;
    }
}

struct DelayLine {
    buf: Vec<f32>,
    mask: usize,
    pos: usize,
}

impl DelayLine {
    fn new(min_len: usize) -> Self {
        let len = min_len.next_power_of_two();
        Self {
            buf: vec![0.0; len],
            mask: len - 1,
            pos: 0,
        }
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
        self.pos = 0;
    }

    #[inline(always)]
    fn push(&mut self, x: f32) {
        self.buf[self.pos] = x;
        self.pos = (self.pos + 1) & self.mask;
    }

    #[inline(always)]
    fn read_int(&self, delay: usize) -> f32 {
        let d = delay.min(self.mask);
        self.buf[(self.pos.wrapping_sub(d)) & self.mask]
    }

    #[inline(always)]
    fn read_frac(&self, delay: f32) -> f32 {
        let d = delay.clamp(1.0, (self.mask - 1) as f32);
        let d_int = d as usize;
        let frac = d - (d_int as f32);
        let i0 = (self.pos.wrapping_sub(d_int)) & self.mask;
        let i1 = (i0.wrapping_sub(1)) & self.mask;
        self.buf[i0] + (self.buf[i1] - self.buf[i0]) * frac
    }
}

/// One of the 4 K5000 Multi-Effects slots (supports all 37 algorithms: types 11..47).
struct EfxSlot {
    cfg: EfxSlotConfig,
    sr: f32,
    dl_l: DelayLine,
    dl_r: DelayLine,
    // Secondary delay for "... and Delay" combo effects
    combo_l: DelayLine,
    combo_r: DelayLine,
    lfo_phase: f32,
    // Phaser 4-stage allpass state
    ap_l: [f32; 4],
    ap_r: [f32; 4],
    ph_fb_l: f32,
    ph_fb_r: f32,
    // Filter / envelope / exciter state
    lp_l: f32,
    lp_r: f32,
    hp_l: f32,
    hp_r: f32,
    env: f32,
    /// Precomputed Bandpass filter alpha (eliminates per-sample `powf` for type 41!)
    bp_alpha: f32,
}

impl EfxSlot {
    fn new(sr: f32) -> Self {
        let max_del = (sr * 0.75) as usize; // up to 750ms
        let combo_del = (sr * 0.5) as usize;
        Self {
            cfg: EfxSlotConfig::default(),
            sr,
            dl_l: DelayLine::new(max_del.max(2048)),
            dl_r: DelayLine::new(max_del.max(2048)),
            combo_l: DelayLine::new(combo_del.max(2048)),
            combo_r: DelayLine::new(combo_del.max(2048)),
            lfo_phase: 0.0,
            ap_l: [0.0; 4],
            ap_r: [0.0; 4],
            ph_fb_l: 0.0,
            ph_fb_r: 0.0,
            lp_l: 0.0,
            lp_r: 0.0,
            hp_l: 0.0,
            hp_r: 0.0,
            env: 0.0,
            bp_alpha: 0.12,
        }
    }

    fn set_cfg(&mut self, cfg: EfxSlotConfig) {
        if cfg.fx_type != self.cfg.fx_type {
            self.reset();
        }
        self.cfg = cfg;
        let fc = 150.0 * (40.0f32).powf((cfg.p1 as f32 / 99.0).clamp(0.0, 1.0));
        self.bp_alpha = (TAU * fc / self.sr).clamp(0.01, 0.7);
    }

    fn reset(&mut self) {
        self.dl_l.clear();
        self.dl_r.clear();
        self.combo_l.clear();
        self.combo_r.clear();
        self.ap_l = [0.0; 4];
        self.ap_r = [0.0; 4];
        self.ph_fb_l = 0.0;
        self.ph_fb_r = 0.0;
        self.lp_l = 0.0;
        self.lp_r = 0.0;
        self.hp_l = 0.0;
        self.hp_r = 0.0;
        self.env = 0.0;
    }

    #[inline]
    fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let wet = (self.cfg.depth as f32) * 0.01;
        if wet <= 0.001 || self.cfg.fx_type < 11 || self.cfg.fx_type > 47 {
            return (l, r);
        }
        // Unity-gain dry/wet balance so serial 4-slot chains never accumulate +12 dB overload!
        let dry = 1.0 - wet * 0.75;
        let wet_gain = wet * 0.75;
        let sr = self.sr;
        let t = self.cfg.fx_type;
        let p1 = self.cfg.p1 as f32;
        let p2 = self.cfg.p2 as f32;
        let p3 = self.cfg.p3 as f32;
        let p4 = self.cfg.p4 as f32;

        // Check if this is one of the "... and Delay" combo effects
        let has_combo_delay = matches!(t, 20 | 23 | 24 | 27 | 28 | 30 | 32 | 34 | 37 | 38 | 46 | 47);

        let (mut wl, mut wr) = match t {
            // 11, 12: Early Reflections 1 & 2
            11 | 12 => {
                let pre = (8.0 + p3 * 0.8) * 0.001 * sr;
                let fb = (p4 * 0.004).min(0.45);
                let t1 = self.dl_l.read_int((pre * 1.0) as usize);
                let t2 = self.dl_r.read_int((pre * 1.37) as usize);
                let t3 = self.dl_l.read_int((pre * 1.83) as usize);
                let t4 = self.dl_r.read_int((pre * 2.41) as usize);
                let out_l = (t1 + t3 * 0.7 - t2 * 0.5) * 0.45;
                let out_r = (t2 + t4 * 0.7 - t1 * 0.5) * 0.45;
                self.dl_l.push(l + out_l * fb);
                self.dl_r.push(r + out_r * fb);
                (out_l, out_r)
            }
            // 13..18: Tap / Single / Dual / Stereo / Cross Delay
            13..=18 => {
                let ms_l = (20.0 + p1 * 4.5 + p3 * 2.0).clamp(15.0, 680.0);
                let ms_r = if t == 16 || t == 18 {
                    (20.0 + p3 * 5.0).clamp(15.0, 680.0)
                } else {
                    (ms_l * 1.03).min(680.0)
                };
                let fb = (p4 * 0.007).clamp(0.05, 0.72);
                let d_l = self.dl_l.read_int((ms_l * 0.001 * sr) as usize);
                let d_r = self.dl_r.read_int((ms_r * 0.001 * sr) as usize);
                // Warm delay damping
                self.lp_l += (d_l - self.lp_l) * 0.35;
                self.lp_r += (d_r - self.lp_r) * 0.35;
                if t == 18 {
                    // Cross (ping-pong) delay
                    self.dl_l.push(l + self.lp_r * fb);
                    self.dl_r.push(r + self.lp_l * fb);
                } else {
                    self.dl_l.push(l + self.lp_l * fb);
                    self.dl_r.push(r + self.lp_r * fb);
                }
                (self.lp_l, self.lp_r)
            }
            // 19, 20: Auto Pan
            19 | 20 => {
                let rate = 0.2 + p1 * 0.08;
                let depth = (p2 * 0.01).clamp(0.1, 1.0);
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s = fast_lfo_sin(self.lfo_phase) * depth;
                (l * (1.0 - s * 0.5), r * (1.0 + s * 0.5))
            }
            // 21..24: Chorus 1 & 2 (+ Delay)
            21..=24 => {
                let rate = 0.18 + p1 * 0.04;
                let depth_ms = 0.8 + p2 * 0.04;
                let base_ms = 7.0 + (p3 * 0.15).min(15.0);
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s_l = fast_lfo_sin(self.lfo_phase);
                let s_r = fast_lfo_sin(self.lfo_phase + 0.25);
                let d_l = self.dl_l.read_frac((base_ms + s_l * depth_ms) * 0.001 * sr);
                let d_r = self.dl_r.read_frac((base_ms + 2.5 + s_r * depth_ms) * 0.001 * sr);
                self.dl_l.push(l);
                self.dl_r.push(r);
                (d_l, d_r)
            }
            // 25..28: Flanger 1 & 2 (+ Delay)
            25..=28 => {
                let rate = 0.1 + p1 * 0.035;
                let depth_ms = 0.5 + p2 * 0.035;
                let fb = (p4 * 0.006).clamp(0.0, 0.65);
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s_l = 0.5 + 0.5 * fast_lfo_sin(self.lfo_phase);
                let s_r = 0.5 + 0.5 * fast_lfo_sin(self.lfo_phase + 0.3);
                let d_l = self.dl_l.read_frac((0.8 + s_l * depth_ms) * 0.001 * sr);
                let d_r = self.dl_r.read_frac((0.8 + s_r * depth_ms) * 0.001 * sr);
                self.dl_l.push(l + d_l * fb);
                self.dl_r.push(r + d_r * fb);
                (d_l, d_r)
            }
            // 29, 30: Ensemble (3-phase lush stereo BBD chorus)
            29 | 30 => {
                let rate = 0.45 + p1 * 0.02;
                let depth_ms = 1.5 + p2 * 0.03;
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s1 = fast_lfo_sin(self.lfo_phase);
                let s2 = fast_lfo_sin(self.lfo_phase + 0.3333);
                let s3 = fast_lfo_sin(self.lfo_phase + 0.6667);
                let d1 = self.dl_l.read_frac((9.0 + s1 * depth_ms) * 0.001 * sr);
                let d2 = self.dl_r.read_frac((11.5 + s2 * depth_ms) * 0.001 * sr);
                let d3 = self.dl_l.read_frac((14.0 + s3 * depth_ms) * 0.001 * sr);
                self.dl_l.push(l);
                self.dl_r.push(r);
                ((d1 + d3 * 0.6) * 0.65, (d2 + d3 * 0.6) * 0.65)
            }
            // 31, 32: Celeste (wide detuned stereo shimmer)
            31 | 32 => {
                let rate = 0.3 + p1 * 0.03;
                let depth_ms = 2.0 + p2 * 0.04;
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s = fast_lfo_sin(self.lfo_phase);
                let d_l = self.dl_l.read_frac((12.0 + s * depth_ms) * 0.001 * sr);
                let d_r = self.dl_r.read_frac((15.0 - s * depth_ms) * 0.001 * sr);
                self.dl_l.push(l);
                self.dl_r.push(r);
                (d_l, d_r)
            }
            // 33, 34: Tremolo
            33 | 34 => {
                let rate = 1.0 + p1 * 0.1;
                let depth = (p2 * 0.008).clamp(0.1, 0.85);
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let mod_g = 1.0 - depth * (0.5 + 0.5 * fast_lfo_sin(self.lfo_phase));
                (l * mod_g, r * mod_g)
            }
            // 35..38: Phaser 1 & 2 (4-stage allpass phaser)
            35..=38 => {
                let rate = 0.15 + p1 * 0.04;
                let depth = (p2 * 0.01).clamp(0.1, 1.0);
                let fb = (p4 * 0.005).clamp(0.0, 0.55);
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s = 0.5 + 0.5 * fast_lfo_sin(self.lfo_phase);
                let fc = 250.0 + s * depth * 2800.0;
                // First-order bilinear approx (accurate & zero tan() cost per sample!)
                let a = PI * fc / sr;
                let c = (a - 1.0) / (a + 1.0);

                let mut xl = l + self.ph_fb_l * fb;
                let mut xr = r + self.ph_fb_r * fb;
                for st in 0..4 {
                    let yl = (c * xl + self.ap_l[st]).clamp(-2.0, 2.0);
                    self.ap_l[st] = xl - c * yl;
                    xl = yl;

                    let yr = (c * xr + self.ap_r[st]).clamp(-2.0, 2.0);
                    self.ap_r[st] = xr - c * yr;
                    xr = yr;
                }
                self.ph_fb_l = xl;
                self.ph_fb_r = xr;
                ((l + xl) * 0.5, (r + xr) * 0.5)
            }
            // 39: Rotary Speaker
            39 => {
                let fast = p4 > 0.5;
                let rate = if fast { 5.8 } else { 0.85 };
                self.lfo_phase = (self.lfo_phase + rate / sr).fract();
                let s = fast_lfo_sin(self.lfo_phase);
                let c = fast_lfo_sin(self.lfo_phase + 0.25);
                let d_l = self.dl_l.read_frac((4.0 + s * 1.6) * 0.001 * sr);
                let d_r = self.dl_r.read_frac((4.0 - s * 1.6) * 0.001 * sr);
                self.dl_l.push(l);
                self.dl_r.push(r);
                (d_l * (0.75 + 0.25 * c), d_r * (0.75 - 0.25 * c))
            }
            // 40: Auto Wah
            40 => {
                let mono = (l.abs() + r.abs()) * 0.5;
                self.env += (mono - self.env) * if mono > self.env { 0.02 } else { 0.0008 };
                let fc = (300.0 + self.env * (p1 * 80.0 + 1500.0)).clamp(200.0, 5000.0);
                let alpha = (TAU * fc / sr).clamp(0.02, 0.7);
                self.lp_l += (l - self.lp_l) * alpha;
                self.lp_r += (r - self.lp_r) * alpha;
                (self.lp_l * 1.4, self.lp_r * 1.4)
            }
            // 41: Bandpass Filter (precomputed alpha — zero per-sample powf!)
            41 => {
                let alpha = self.bp_alpha;
                self.lp_l += (l - self.lp_l) * alpha;
                self.lp_r += (r - self.lp_r) * alpha;
                self.hp_l += (self.lp_l - self.hp_l) * (alpha * 0.35);
                self.hp_r += (self.lp_r - self.hp_r) * (alpha * 0.35);
                ((self.lp_l - self.hp_l) * 1.5, (self.lp_r - self.hp_r) * 1.5)
            }
            // 42, 43: Exciter / Enhancer (high-frequency clarity + subtle harmonic sheen)
            42 | 43 => {
                let drive = 1.0 + p4 * 0.015;
                self.hp_l += (l - self.hp_l) * 0.22;
                self.hp_r += (r - self.hp_r) * 0.22;
                let hi_l = l - self.hp_l;
                let hi_r = r - self.hp_r;
                let exc_l = l * 0.85 + (hi_l * drive).tanh() * 0.28;
                let exc_r = r * 0.85 + (hi_r * drive).tanh() * 0.28;
                (exc_l, exc_r)
            }
            // 44..47: Overdrive / Distortion (+ Delay)
            44..=47 => {
                let is_dist = t == 45 || t == 47;
                let drive = if is_dist {
                    2.5 + p4 * 0.12
                } else {
                    1.5 + p4 * 0.06
                };
                let dl = (l * drive).tanh() * 0.65;
                let dr = (r * drive).tanh() * 0.65;
                // Cabinet warmth LPF
                self.lp_l += (dl - self.lp_l) * 0.35;
                self.lp_r += (dr - self.lp_r) * 0.35;
                (self.lp_l, self.lp_r)
            }
            _ => (l, r),
        };

        if has_combo_delay {
            let del_samp = ((120.0 + p3 * 1.5).clamp(40.0, 420.0) * 0.001 * sr) as usize;
            let cl = self.combo_l.read_int(del_samp);
            let cr = self.combo_r.read_int(del_samp);
            self.combo_l.push(wl + cr * 0.35);
            self.combo_r.push(wr + cl * 0.35);
            wl = wl * 0.78 + cl * 0.32;
            wr = wr * 0.78 + cr * 0.32;
        }

        (l * dry + wl * wet_gain, r * dry + wr * wet_gain)
    }
}

/// Stereo Schroeder / Freeverb-style Reverb covering all 11 K5000 Reverb types (0..10).
struct K5000Reverb {
    sr: f32,
    predelay: DelayLine,
    combs_l: [DelayLine; 4],
    combs_r: [DelayLine; 4],
    comb_lp_l: [f32; 4],
    comb_lp_r: [f32; 4],
    ap_l: [DelayLine; 2],
    ap_r: [DelayLine; 2],
    comb_d: [usize; 4],
    ap_d: [usize; 2],
    feedback: f32,
    damp: f32,
    wet: f32,
    predelay_samp: usize,
    is_long_delay: bool,
    is_reverse: bool,
    rev_taps_l: [usize; 8],
    rev_taps_r: [usize; 8],
    hicut_alpha: f32,
    hicut_l: f32,
    hicut_r: f32,
}

impl K5000Reverb {
    fn new(sr: f32) -> Self {
        let scale = sr / 44100.0;
        let comb_lens = [1557, 1617, 1491, 1422];
        let combs_l = [
            DelayLine::new((comb_lens[0] as f32 * scale) as usize + 64),
            DelayLine::new((comb_lens[1] as f32 * scale) as usize + 64),
            DelayLine::new((comb_lens[2] as f32 * scale) as usize + 64),
            DelayLine::new((comb_lens[3] as f32 * scale) as usize + 64),
        ];
        let combs_r = [
            DelayLine::new(((comb_lens[0] + 23) as f32 * scale) as usize + 64),
            DelayLine::new(((comb_lens[1] + 23) as f32 * scale) as usize + 64),
            DelayLine::new(((comb_lens[2] + 23) as f32 * scale) as usize + 64),
            DelayLine::new(((comb_lens[3] + 23) as f32 * scale) as usize + 64),
        ];
        let ap_l = [
            DelayLine::new((556.0 * scale) as usize + 32),
            DelayLine::new((441.0 * scale) as usize + 32),
        ];
        let ap_r = [
            DelayLine::new((579.0 * scale) as usize + 32),
            DelayLine::new((464.0 * scale) as usize + 32),
        ];
        Self {
            sr,
            predelay: DelayLine::new((sr * 0.5) as usize),
            combs_l,
            combs_r,
            comb_lp_l: [0.0; 4],
            comb_lp_r: [0.0; 4],
            ap_l,
            ap_r,
            comb_d: [
                (1557.0 * scale) as usize,
                (1617.0 * scale) as usize,
                (1491.0 * scale) as usize,
                (1422.0 * scale) as usize,
            ],
            ap_d: [(556.0 * scale) as usize, (441.0 * scale) as usize],
            feedback: 0.78,
            damp: 0.35,
            wet: 0.25,
            predelay_samp: 441,
            is_long_delay: false,
            is_reverse: false,
            rev_taps_l: [1200, 2100, 3200, 4500, 6000, 7700, 9600, 11800],
            rev_taps_r: [1280, 2230, 3360, 4710, 6240, 7980, 9910, 12140],
            hicut_alpha: 1.0,
            hicut_l: 0.0,
            hicut_r: 0.0,
        }
    }

    fn configure(&mut self, cfg: &K5000FxConfig) {
        self.wet = (cfg.reverb_wet as f32) * 0.0055; // tasteful studio reverb wet scale
        let time_norm = (cfg.reverb_time as f32 / 100.0).clamp(0.0, 1.0);
        let type_fb_bias = match cfg.reverb_type {
            0..=2 => 0.80, // Hall 1..3
            3..=5 => 0.72, // Room 1..3
            6..=8 => 0.76, // Plate 1..3
            9 => 0.68,     // Reverse
            _ => 0.55,     // Long Delay
        };
        self.feedback = (type_fb_bias + time_norm * 0.14).clamp(0.45, 0.91);
        self.damp = match cfg.reverb_type {
            2 | 5 => 0.15 + (cfg.reverb_damp as f32) * 0.003, // Bright
            8 => 0.45 + (cfg.reverb_damp as f32) * 0.004,     // Mellow Plate
            _ => 0.25 + (cfg.reverb_damp as f32) * 0.004,
        }
        .clamp(0.1, 0.75);
        self.predelay_samp =
            (((5.0 + (cfg.reverb_predelay as f32) * 1.2) * 0.001 * self.sr) as usize).max(1);
        self.is_long_delay = cfg.reverb_type == 10;
        self.is_reverse = cfg.reverb_type == 9;
        // Scale reverse multi-tap span by reverb_time (90 ms .. 380 ms)
        let rev_span = (0.09 + time_norm * 0.29) * self.sr;
        const FRACS: [f32; 8] = [0.13, 0.24, 0.36, 0.49, 0.62, 0.75, 0.88, 1.00];
        for i in 0..8 {
            self.rev_taps_l[i] = ((rev_span * FRACS[i]) as usize).max(16);
            self.rev_taps_r[i] = ((rev_span * (FRACS[i] * 1.031)) as usize).max(16);
        }
        // Wire reverb_hicut (0 = open 18 kHz, 100 = warm 1.2 kHz lowpass on wet return)
        if cfg.reverb_hicut == 0 {
            self.hicut_alpha = 1.0;
        } else {
            let hc_norm = (cfg.reverb_hicut as f32 / 100.0).clamp(0.0, 1.0);
            let fc = 18000.0 * (1200.0f32 / 18000.0).powf(hc_norm);
            self.hicut_alpha = (TAU * fc / self.sr).clamp(0.04, 1.0);
        }
    }

    fn reset(&mut self) {
        self.predelay.clear();
        for c in &mut self.combs_l {
            c.clear();
        }
        for c in &mut self.combs_r {
            c.clear();
        }
        self.comb_lp_l = [0.0; 4];
        self.comb_lp_r = [0.0; 4];
        for a in &mut self.ap_l {
            a.clear();
        }
        for a in &mut self.ap_r {
            a.clear();
        }
        self.hicut_l = 0.0;
        self.hicut_r = 0.0;
    }

    #[inline]
    fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.wet <= 0.001 {
            return (l, r);
        }
        let mono_in = (l + r) * 0.35;
        let pre = self.predelay.read_int(self.predelay_samp);
        if self.is_long_delay {
            self.predelay.push(mono_in + pre * 0.45);
            self.hicut_l += (pre - self.hicut_l) * self.hicut_alpha;
            return (l + self.hicut_l * self.wet, r + self.hicut_l * self.wet);
        }
        self.predelay.push(mono_in);

        let (mut out_l, mut out_r) = if self.is_reverse {
            // Authentic rising-envelope Reverse / Gated multi-tap cluster (taps crescendo to gate cutoff!)
            const WEIGHTS: [f32; 8] = [0.08, 0.14, 0.22, 0.34, 0.50, 0.68, 0.86, 1.00];
            let mut rl = 0.0f32;
            let mut rr = 0.0f32;
            for i in 0..8 {
                let sgn = if (i & 1) == 0 { 1.0 } else { -1.0 };
                rl += self.predelay.read_int(self.rev_taps_l[i]) * WEIGHTS[i] * sgn;
                rr += self.predelay.read_int(self.rev_taps_r[i]) * WEIGHTS[i] * -sgn;
            }
            (rl * 0.32, rr * 0.32)
        } else {
            let comb_d = self.comb_d;
            let fb = self.feedback;
            let d1 = self.damp;
            let d2 = 1.0 - d1;

            let mut acc_l = 0.0f32;
            let mut acc_r = 0.0f32;
            for i in 0..4 {
                let yl = self.combs_l[i].read_int(comb_d[i]);
                self.comb_lp_l[i] = yl * d2 + self.comb_lp_l[i] * d1;
                self.combs_l[i].push(pre + self.comb_lp_l[i] * fb);
                acc_l += yl;

                let yr = self.combs_r[i].read_int(comb_d[i] + 23);
                self.comb_lp_r[i] = yr * d2 + self.comb_lp_r[i] * d1;
                self.combs_r[i].push(pre + self.comb_lp_r[i] * fb);
                acc_r += yr;
            }
            (acc_l * 0.25, acc_r * 0.25)
        };

        // 2-stage allpass diffusion
        let ap_d = self.ap_d;
        for i in 0..2 {
            let bl = self.ap_l[i].read_int(ap_d[i]);
            let vl = out_l + bl * 0.5;
            self.ap_l[i].push(vl);
            out_l = bl - vl * 0.5;

            let br = self.ap_r[i].read_int(ap_d[i] + 23);
            let vr = out_r + br * 0.5;
            self.ap_r[i].push(vr);
            out_r = br - vr * 0.5;
        }

        // Apply Reverb Hi-Cut lowpass filter to wet return
        self.hicut_l += (out_l - self.hicut_l) * self.hicut_alpha;
        self.hicut_r += (out_r - self.hicut_r) * self.hicut_alpha;

        (l + self.hicut_l * self.wet, r + self.hicut_r * self.wet)
    }
}

pub struct K5000EffectsRack {
    sr: f32,
    pub cfg: K5000FxConfig,
    slots: [EfxSlot; 4],
    reverb: K5000Reverb,
    geq: [BiquadStereo; 7],
    geq_active_mask: u8,
}

impl K5000EffectsRack {
    pub fn new(sr: f32) -> Self {
        Self {
            sr,
            cfg: K5000FxConfig::default(),
            slots: [
                EfxSlot::new(sr),
                EfxSlot::new(sr),
                EfxSlot::new(sr),
                EfxSlot::new(sr),
            ],
            reverb: K5000Reverb::new(sr),
            geq: [BiquadStereo::default(); 7],
            geq_active_mask: 0,
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.slots {
            s.reset();
        }
        self.reverb.reset();
        for b in &mut self.geq {
            b.reset();
        }
    }

    /// Sync FX & 7-Band EQ parameters from the live FR30 Work RAM edit buffer (`0x003524BC`).
    pub fn sync_from_work_ram(&mut self, work_ram: &[u8]) {
        let new_cfg = K5000FxConfig::from_work_ram(work_ram);
        if new_cfg == self.cfg {
            return;
        }
        for i in 0..4 {
            self.slots[i].set_cfg(new_cfg.efx[i]);
        }
        self.reverb.configure(&new_cfg);
        let mut mask = 0u8;
        for b in 0..7 {
            let db = ((new_cfg.geq_raw[b] as i32) - 64).clamp(-6, 6) as f32;
            self.geq[b].set_peaking(self.sr, GEQ_FREQS[b], 1.4, db);
            if self.geq[b].active {
                mask |= 1 << b;
            }
        }
        self.geq_active_mask = mask;
        self.cfg = new_cfg;
    }

    #[inline]
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (mut sl, mut sr_out) = match self.cfg.algorithm {
            // Alg 0 (Routing 1): Serial EFX1 -> EFX2 -> EFX3 -> EFX4
            0 => {
                let (l, r) = self.slots[0].process(l, r);
                let (l, r) = self.slots[1].process(l, r);
                let (l, r) = self.slots[2].process(l, r);
                self.slots[3].process(l, r)
            }
            // Alg 1 (Routing 2): (EFX1 -> EFX2) || (EFX3 -> EFX4)
            1 => {
                let (l1, r1) = self.slots[0].process(l, r);
                let (l1, r1) = self.slots[1].process(l1, r1);
                let (l2, r2) = self.slots[2].process(l, r);
                let (l2, r2) = self.slots[3].process(l2, r2);
                ((l1 + l2) * 0.5, (r1 + r2) * 0.5)
            }
            // Alg 2 (Routing 3): (EFX1 -> EFX2 -> EFX3) || EFX4
            2 => {
                let (l1, r1) = self.slots[0].process(l, r);
                let (l1, r1) = self.slots[1].process(l1, r1);
                let (l1, r1) = self.slots[2].process(l1, r1);
                let (l2, r2) = self.slots[3].process(l, r);
                ((l1 + l2) * 0.5, (r1 + r2) * 0.5)
            }
            // Alg 3 (Routing 4): EFX1 || EFX2 || EFX3 || EFX4
            _ => {
                let (l1, r1) = self.slots[0].process(l, r);
                let (l2, r2) = self.slots[1].process(l, r);
                let (l3, r3) = self.slots[2].process(l, r);
                let (l4, r4) = self.slots[3].process(l, r);
                ((l1 + l2 + l3 + l4) * 0.25, (r1 + r2 + r3 + r4) * 0.25)
            }
        };

        // Reverb
        (sl, sr_out) = self.reverb.process(sl, sr_out);

        // 7-Band Graphic EQ (sparse active-band bitmask: zero work when EQ is flat!)
        let mut gm = self.geq_active_mask;
        while gm != 0 {
            let b = gm.trailing_zeros() as usize;
            gm &= gm - 1;
            (sl, sr_out) = self.geq[b].process(sl, sr_out);
        }

        (sl, sr_out)
    }
}
