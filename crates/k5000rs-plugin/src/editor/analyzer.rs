//! Live audio-reactive `ANALYZER` tab (Spectrum + L/R Level Meters + Triggered Oscilloscope +
//! Stereo Correlation), implementing the DSP & visual design from `analyzer-handoff` in `k5000rs`'s
//! Silver & Black architectural blueprint language.

use std::f32::consts::PI;

use nih_plug_egui::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, Mesh, Rect, Shape, StrokeKind,
};

use super::{black_alpha, line_ink, st, Cx, Gui, ACCENT, BUTTON_H, INK, INK2, MUTED, W};
use crate::engine::ANALYZER_RING_LEN;

const NFFT: usize = 4096;
const HALF_FFT: usize = NFFT / 2 + 1;
const NPTS: usize = 220;
const SCOPE_SPAN: usize = 640;
const SCOPE_DRAW_PTS: usize = 500;
const DB_TOP: f32 = -6.0;
const DB_BOT: f32 = -84.0;

/// Standard ISO 31-band 1/3-octave center frequencies (20 Hz .. 20 kHz).
const OCT3_FREQS: [f32; 31] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0, 16000.0, 20000.0,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SpectrumMode {
    ThirdOct,
    Fft,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InputChannel {
    MonoSum,
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TriggerEdge {
    Rising,
    Falling,
}

/// Precomputed radix-2 Cooley-Tukey FFT tables for `NFFT = 4096` (zero allocations per frame).
struct Fft4096 {
    bitrev: [u16; NFFT],
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
    hann: [f32; NFFT],
}

impl Fft4096 {
    fn new() -> Self {
        let mut bitrev = [0u16; NFFT];
        let bits = NFFT.trailing_zeros();
        for (i, slot) in bitrev.iter_mut().enumerate() {
            *slot = (i.reverse_bits() >> (usize::BITS - bits)) as u16;
        }
        // Twiddles for stages len = 2, 4, ..., NFFT (total NFFT - 1 entries)
        let mut tw_re = Vec::with_capacity(NFFT);
        let mut tw_im = Vec::with_capacity(NFFT);
        let mut half = 1usize;
        while half < NFFT {
            let step = -PI / (half as f32);
            for k in 0..half {
                let ang = step * (k as f32);
                tw_re.push(ang.cos());
                tw_im.push(ang.sin());
            }
            half <<= 1;
        }
        let mut hann = [0.0f32; NFFT];
        let denom = (NFFT - 1) as f32;
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 - 0.5 * (2.0 * PI * (i as f32) / denom).cos();
        }
        Self {
            bitrev,
            tw_re,
            tw_im,
            hann,
        }
    }

    /// Computes power spectrum `|RFFT(seg * hann) / (NFFT / 4)|^2` into `power[0..HALF_FFT]`.
    fn power_spectrum(
        &self,
        input: &[f32; NFFT],
        re: &mut [f32; NFFT],
        im: &mut [f32; NFFT],
        power: &mut [f32; HALF_FFT],
    ) {
        for (i, &inp) in input.iter().enumerate() {
            let j = self.bitrev[i] as usize;
            re[j] = inp * self.hann[i];
            im[j] = 0.0;
        }
        let mut half = 1usize;
        let mut tw_off = 0usize;
        while half < NFFT {
            let step = half << 1;
            for base in (0..NFFT).step_by(step) {
                for k in 0..half {
                    let wr = self.tw_re[tw_off + k];
                    let wi = self.tw_im[tw_off + k];
                    let i0 = base + k;
                    let i1 = i0 + half;
                    let tr = wr * re[i1] - wi * im[i1];
                    let ti = wr * im[i1] + wi * re[i1];
                    re[i1] = re[i0] - tr;
                    im[i1] = im[i0] - ti;
                    re[i0] += tr;
                    im[i0] += ti;
                }
            }
            tw_off += half;
            half = step;
        }
        let inv_scale = 4.0 / (NFFT as f32);
        let inv_scale2 = inv_scale * inv_scale;
        for k in 0..HALF_FFT {
            power[k] = (re[k] * re[k] + im[k] * im[k]) * inv_scale2;
        }
    }
}

pub(crate) struct AnalyzerState {
    pub(crate) mode: SpectrumMode,
    pub(crate) channel: InputChannel,
    pub(crate) trigger: TriggerEdge,
    pub(crate) frozen: bool,

    // Precomputed FFT & display frequencies (20 Hz .. 20 kHz log)
    fft: Fft4096,
    f_at: [f32; NPTS],

    // Pre-allocated scratch buffers (zero per-frame heap allocations)
    snap_l: Vec<f32>,
    snap_r: Vec<f32>,
    mono: Vec<f32>,
    fft_in: [f32; NFFT],
    fft_re: [f32; NFFT],
    fft_im: [f32; NFFT],
    power: [f32; HALF_FFT],

    // Live smoothed display state (exact ballistics from render.py)
    spec: [f32; NPTS],
    hold: [f32; NPTS],
    oct3: [f32; 31],
    oct3_hold: [f32; 31],
    lv: [f32; 2],
    pk: [f32; 2],
    rms_disp: f32,
    corr: f32,
    scope_amp: f32,
    scope_wave: [f32; SCOPE_SPAN],
    scope_trig_frac: f32,
    dom_freq_idx: Option<usize>,
    sample_rate: f32,
    initialized: bool,
}

impl AnalyzerState {
    pub(crate) fn new() -> Self {
        let mut f_at = [0.0f32; NPTS];
        for (i, slot) in f_at.iter_mut().enumerate() {
            let t = i as f32 / (NPTS - 1) as f32;
            *slot = 20.0 * 1000.0_f32.powf(t);
        }
        Self {
            mode: SpectrumMode::Fft,
            channel: InputChannel::MonoSum,
            trigger: TriggerEdge::Rising,
            frozen: false,
            fft: Fft4096::new(),
            f_at,
            snap_l: vec![0.0; ANALYZER_RING_LEN],
            snap_r: vec![0.0; ANALYZER_RING_LEN],
            mono: vec![0.0; ANALYZER_RING_LEN],
            fft_in: [0.0; NFFT],
            fft_re: [0.0; NFFT],
            fft_im: [0.0; NFFT],
            power: [0.0; HALF_FFT],
            spec: [DB_BOT; NPTS],
            hold: [DB_BOT; NPTS],
            oct3: [DB_BOT; 31],
            oct3_hold: [DB_BOT; 31],
            lv: [-90.0; 2],
            pk: [-90.0; 2],
            rms_disp: -90.0,
            corr: 1.0,
            scope_amp: 0.25,
            scope_wave: [0.0; SCOPE_SPAN],
            scope_trig_frac: 0.25,
            dom_freq_idx: None,
            sample_rate: 44_100.0,
            initialized: false,
        }
    }

    pub(crate) fn reset_peaks(&mut self) {
        self.hold.fill(DB_BOT);
        self.oct3_hold.fill(DB_BOT);
        self.pk = [-90.0; 2];
    }

    /// Pull latest stereo audio from the lock-free ring and advance one display frame (~60 fps).
    pub(crate) fn update_from_ring(&mut self, ring: &crate::engine::AnalyzerRing) {
        self.sample_rate = ring.sample_rate();
        if self.frozen {
            return;
        }
        ring.snapshot_latest(&mut self.snap_l, &mut self.snap_r);
        self.process_buffers(self.sample_rate);
    }

    /// Pure DSP step operating on `self.snap_l` / `self.snap_r` (directly unit-testable!).
    pub(crate) fn process_buffers(&mut self, sr: f32) {
        self.sample_rate = sr.max(8_000.0);
        let n = self.snap_l.len();
        for i in 0..n {
            self.mono[i] = match self.channel {
                InputChannel::MonoSum => 0.5 * (self.snap_l[i] + self.snap_r[i]),
                InputChannel::Left => self.snap_l[i],
                InputChannel::Right => self.snap_r[i],
            };
        }

        // 1. 4096-point Hann FFT on the latest 4096 samples
        self.fft_in.copy_from_slice(&self.mono[n - NFFT..n]);
        self.fft.power_spectrum(
            &self.fft_in,
            &mut self.fft_re,
            &mut self.fft_im,
            &mut self.power,
        );

        let bin_hz = self.sample_rate / (NFFT as f32);
        let oct_lo_mul = 2.0_f32.powf(-1.0 / 7.0);
        let oct_hi_mul = 2.0_f32.powf(1.0 / 7.0);

        // 220 log-spaced display points with ±1/7-octave power average + +3 dB/oct tilt
        let mut raw_db = [DB_BOT; NPTS];
        for (i, slot) in raw_db.iter_mut().enumerate() {
            let f = self.f_at[i];
            let p = band_power(&self.power, bin_hz, f, f * oct_lo_mul, f * oct_hi_mul);
            let tilt = 3.0 * (f / 1000.0).log2();
            *slot = 10.0 * (p + 1e-12).log10() + tilt;
        }
        // 7-tap moving average across display points (edge-padded, matching render.py)
        let mut smooth_db = [DB_BOT; NPTS];
        for (i, slot) in smooth_db.iter_mut().enumerate() {
            let mut sum = 0.0f32;
            for k in -3..=3 {
                let idx = (i as isize + k).clamp(0, (NPTS - 1) as isize) as usize;
                sum += raw_db[idx];
            }
            *slot = sum / 7.0;
        }

        // 31-band 1/3-octave spectrum (±1/6 oct around each ISO center frequency)
        let oct3_lo_mul = 2.0_f32.powf(-1.0 / 6.0);
        let oct3_hi_mul = 2.0_f32.powf(1.0 / 6.0);
        let mut raw_oct3 = [DB_BOT; 31];
        for (b, &fc) in OCT3_FREQS.iter().enumerate() {
            let p = band_power(&self.power, bin_hz, fc, fc * oct3_lo_mul, fc * oct3_hi_mul);
            let tilt = 3.0 * (fc / 1000.0).log2();
            raw_oct3[b] = 10.0 * (p + 1e-12).log10() + tilt;
        }

        // Spectrum ballistics: rise 65%, fall 18%, peak-hold -0.35 dB/frame
        if !self.initialized {
            self.spec = smooth_db;
            self.hold = smooth_db;
            self.oct3 = raw_oct3;
            self.oct3_hold = raw_oct3;
        } else {
            for (i, &sm) in smooth_db.iter().enumerate() {
                let cur = self.spec[i];
                let d = sm - cur;
                self.spec[i] = if d > 0.0 {
                    cur + 0.65 * d
                } else {
                    cur + 0.18 * d
                };
                self.hold[i] = (self.hold[i] - 0.35).max(self.spec[i]);
            }
            for (b, &ro) in raw_oct3.iter().enumerate() {
                let cur = self.oct3[b];
                let d = ro - cur;
                self.oct3[b] = if d > 0.0 {
                    cur + 0.65 * d
                } else {
                    cur + 0.18 * d
                };
                self.oct3_hold[b] = (self.oct3_hold[b] - 0.35).max(self.oct3[b]);
            }
        }

        // Dominant frequency in 40 Hz .. 12 kHz
        let mut best_idx = None;
        let mut best_val = DB_BOT + 12.0;
        for i in 0..NPTS {
            let f = self.f_at[i];
            if f > 40.0 && f < 12_000.0 && self.spec[i] > best_val {
                best_val = self.spec[i];
                best_idx = Some(i);
            }
        }
        self.dom_freq_idx = best_idx;

        // 2. L/R level meters (±400 samples = 800 samples)
        let meter_n = 800usize.min(n);
        let l_slice = &self.snap_l[n - meter_n..n];
        let r_slice = &self.snap_r[n - meter_n..n];
        for (c, sl) in [l_slice, r_slice].iter().enumerate() {
            let lv = rms_db(sl);
            let pk = peak_db(sl);
            if !self.initialized {
                self.lv[c] = lv;
                self.pk[c] = pk;
            } else {
                self.lv[c] = if lv > self.lv[c] {
                    lv
                } else {
                    self.lv[c] + 0.12 * (lv - self.lv[c])
                };
                self.pk[c] = if pk > self.pk[c] {
                    pk
                } else {
                    self.pk[c] - 0.4
                };
            }
        }

        // Subtitle RMS (200 ms window smoothed 0.9 / 0.1) & stereo correlation (200 ms, smoothed 0.92 / 0.08)
        let win_200ms = ((self.sample_rate * 0.2).round() as usize).clamp(512, n);
        let rms_all = rms_db(&self.mono[n - win_200ms..n]);
        let corr = stereo_correlation(
            &self.snap_l[n - win_200ms..n],
            &self.snap_r[n - win_200ms..n],
        );
        if !self.initialized {
            self.rms_disp = rms_all;
            self.corr = corr;
        } else {
            self.rms_disp = self.rms_disp * 0.9 + rms_all * 0.1;
            self.corr = self.corr * 0.92 + corr * 0.08;
        }

        // 3. Triggered oscilloscope (640 samples, 24-tap LP trigger finder, 9-tap trace smoothing)
        let look_len = 2400usize.min(n - SCOPE_SPAN);
        let look_start = n - SCOPE_SPAN - look_len + SCOPE_SPAN / 4;
        let look_end = (look_start + look_len).min(n - (SCOPE_SPAN * 3) / 4);
        let look_n = look_end.saturating_sub(look_start);
        let mut trig = n.saturating_sub(SCOPE_SPAN);
        if look_n > 32 {
            // 24-tap boxcar low-pass for rock-steady trigger detection
            let mut lp = [0.0f32; 2400];
            let mut acc = 0.0f32;
            for (i, slot) in lp.iter_mut().enumerate().take(look_n) {
                acc += self.mono[look_start + i];
                if i >= 24 {
                    acc -= self.mono[look_start + i - 24];
                }
                *slot = acc / (i + 1).min(24) as f32;
            }
            let target = look_n / 2;
            let mut best_dist = usize::MAX;
            for i in 1..look_n {
                let crossed = match self.trigger {
                    TriggerEdge::Rising => lp[i - 1] <= 0.0 && lp[i] > 0.0,
                    TriggerEdge::Falling => lp[i - 1] >= 0.0 && lp[i] < 0.0,
                };
                if crossed {
                    let dist = i.abs_diff(target);
                    if dist < best_dist {
                        best_dist = dist;
                        trig = look_start + i;
                    }
                }
            }
        }
        let a0 = trig.saturating_sub(SCOPE_SPAN / 4).min(n - SCOPE_SPAN);
        let mut max_abs = 0.0f32;
        for i in 0..SCOPE_SPAN {
            let center = a0 + i;
            let lo = center.saturating_sub(4);
            let hi = (center + 4).min(n - 1);
            let mut sum = 0.0f32;
            for k in lo..=hi {
                sum += self.mono[k];
            }
            let v = sum / (hi - lo + 1) as f32;
            self.scope_wave[i] = v;
            max_abs = max_abs.max(v.abs());
        }
        let amp = (max_abs * 1.15).max(0.25);
        self.scope_amp = if !self.initialized {
            amp
        } else {
            amp.max(self.scope_amp * 0.97)
        };
        self.scope_trig_frac =
            ((trig.saturating_sub(a0)) as f32 / (SCOPE_SPAN as f32)).clamp(0.0, 1.0);
        self.initialized = true;
    }
}

fn band_power(power: &[f32; HALF_FFT], bin_hz: f32, fc: f32, f_lo: f32, f_hi: f32) -> f32 {
    let k_lo = (f_lo / bin_hz).ceil().max(1.0) as usize;
    let k_hi = (f_hi / bin_hz).floor().min((HALF_FFT - 1) as f32) as usize;
    if k_lo <= k_hi && k_lo < HALF_FFT {
        let mut sum = 0.0f32;
        for &p in &power[k_lo..=k_hi] {
            sum += p;
        }
        sum / (k_hi - k_lo + 1) as f32
    } else {
        // Linear interpolation between adjacent FFT bins (exact match to np.interp in render.py)
        let pos = (fc / bin_hz).clamp(0.0, (HALF_FFT - 1) as f32);
        let i0 = pos.floor() as usize;
        let i1 = (i0 + 1).min(HALF_FFT - 1);
        let frac = pos - i0 as f32;
        power[i0] * (1.0 - frac) + power[i1] * frac
    }
}

fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -90.0;
    }
    let sum_sq: f64 = samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    (20.0 * (rms + 1e-9).log10()) as f32
}

fn peak_db(samples: &[f32]) -> f32 {
    let pk = samples.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()));
    20.0 * (pk + 1e-9).log10()
}

fn stereo_correlation(l: &[f32], r: &[f32]) -> f32 {
    let n = l.len().min(r.len());
    if n < 16 {
        return 1.0;
    }
    let mean_l = l[..n].iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
    let mean_r = r[..n].iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
    let (mut num, mut dl, mut dr) = (0.0f64, 0.0f64, 0.0f64);
    for i in 0..n {
        let a = f64::from(l[i]) - mean_l;
        let b = f64::from(r[i]) - mean_r;
        num += a * b;
        dl += a * a;
        dr += b * b;
    }
    let denom = (dl * dr).sqrt();
    if denom > 1e-12 {
        (num / denom).clamp(-1.0, 1.0) as f32
    } else {
        1.0
    }
}

fn meter_x(db: f32, x0: f32, x1: f32) -> f32 {
    let clamped = db.clamp(-60.0, 0.0);
    let t = ((clamped + 60.0) / 60.0).powf(1.6);
    x0 + t * (x1 - x0)
}

fn draw_dashed_v(painter: &egui::Painter, x: f32, y0: f32, y1: f32, color: Color32) {
    let mut y = y0;
    while y < y1 {
        let y_end = (y + 4.0).min(y1);
        painter.line_segment([pos2(x, y), pos2(x, y_end)], st(1.0, color));
        y += 8.0;
    }
}

impl Gui {
    // ========================================================================= ANALYZER

    pub(crate) fn page_analyzer(&mut self, cx: &mut Cx) {
        self.analyzer.update_from_ring(&self.shared.analyzer);

        // Top Control Row: Mode (1/3-OCT | FFT) · Channel (L+R | L | R) · SR · Reset · LIVE pill
        let mode_idx = match self.analyzer.mode {
            SpectrumMode::ThirdOct => 0,
            SpectrumMode::Fft => 1,
        };
        if let Some(m) = cx.selector(
            pos2(48.0, 94.0),
            &["1/3-OCT", "FFT"],
            mode_idx,
            12.5,
            "an-mode",
        ) {
            self.analyzer.mode = if m == 0 {
                SpectrumMode::ThirdOct
            } else {
                SpectrumMode::Fft
            };
        }

        cx.text(
            pos2(280.0, 94.0),
            Align2::LEFT_CENTER,
            "IN",
            11.5,
            MUTED,
            true,
            2.2,
        );
        let ch_idx = match self.analyzer.channel {
            InputChannel::MonoSum => 0,
            InputChannel::Left => 1,
            InputChannel::Right => 2,
        };
        if let Some(c) = cx.selector(pos2(316.0, 94.0), &["L+R", "L", "R"], ch_idx, 12.0, "an-ch") {
            self.analyzer.channel = match c {
                1 => InputChannel::Left,
                2 => InputChannel::Right,
                _ => InputChannel::MonoSum,
            };
        }

        let sr_khz = self.analyzer.sample_rate / 1000.0;
        let sr_txt = if (sr_khz - sr_khz.round()).abs() < 0.05 {
            format!("{:.0}K", sr_khz)
        } else {
            format!("{:.1}K", sr_khz)
        };
        cx.text(
            pos2(516.0, 94.0),
            Align2::LEFT_CENTER,
            "SR",
            11.5,
            MUTED,
            true,
            2.2,
        );
        cx.text(
            pos2(552.0, 94.0),
            Align2::LEFT_CENTER,
            &sr_txt,
            13.0,
            INK,
            true,
            1.0,
        );

        if cx.button(
            Rect::from_min_size(pos2(986.0, 77.0), vec2(126.0, BUTTON_H)),
            "RESET PEAKS",
            false,
            "an-rst",
        ) {
            self.analyzer.reset_peaks();
        }
        let live = !self.analyzer.frozen;
        if cx.capsule(
            Rect::from_min_size(pos2(1124.0, 77.0), vec2(108.0, BUTTON_H)),
            if live { "LIVE" } else { "HOLD" },
            live,
            "an-live",
        ) {
            self.analyzer.frozen = !self.analyzer.frozen;
        }

        // Title + live DSP readout subtitle
        cx.text(
            pos2(48.0, 124.0),
            Align2::LEFT_TOP,
            "SPECTRUM",
            34.0,
            INK,
            false,
            1.0,
        );
        let pk_all = self.analyzer.pk[0].max(self.analyzer.pk[1]);
        let mode_str = match self.analyzer.mode {
            SpectrumMode::Fft => "FFT 4096 · HANN",
            SpectrumMode::ThirdOct => "1/3-OCT 31-BAND · HANN",
        };
        let sub = format!(
            "{mode_str} · RMS {:.1} DB · PEAK {:.1}",
            self.analyzer.rms_disp.max(-90.0),
            pk_all.max(-90.0)
        );
        cx.text(
            pos2(50.0, 170.0),
            Align2::LEFT_TOP,
            &sub,
            11.5,
            INK2,
            true,
            2.0,
        );

        // Spectrum Plot (20 Hz .. 20 kHz log, -84 .. -6 dB)
        let sp_r = Rect::from_min_max(pos2(48.0, 204.0), pos2(W - 48.0, 408.0));
        cx.painter().rect_stroke(
            sp_r,
            CornerRadius::same(3),
            st(1.0, line_ink(0.32)),
            StrokeKind::Inside,
        );
        let inner = sp_r.shrink2(vec2(6.0, 8.0));
        cx.plot_grid(inner, 25, 5);

        let ymap = |db: f32| -> f32 {
            let t = ((db.clamp(DB_BOT, DB_TOP) - DB_BOT) / (DB_TOP - DB_BOT)).clamp(0.0, 1.0);
            inner.max.y - t * inner.height()
        };

        // Subtle horizontal dB scale marks cleanly inside left edge
        for &db in &[-6.0f32, -24.0, -48.0, -72.0] {
            let y = ymap(db);
            let y_lbl = if db > -10.0 { y + 7.0 } else { y - 5.0 };
            cx.text(
                pos2(inner.min.x + 6.0, y_lbl),
                Align2::LEFT_CENTER,
                &format!("{db:.0}"),
                9.5,
                MUTED,
                true,
                0.5,
            );
        }

        match self.analyzer.mode {
            SpectrumMode::Fft => {
                let mut pts = Vec::with_capacity(NPTS);
                let mut hold_pts = Vec::with_capacity(NPTS);
                for i in 0..NPTS {
                    let x = inner.min.x + inner.width() * (i as f32 / (NPTS - 1) as f32);
                    pts.push(pos2(x, ymap(self.analyzer.spec[i])));
                    hold_pts.push(pos2(x, ymap(self.analyzer.hold[i])));
                }
                // Concave-safe filled area beneath the spectrum curve
                let fill_col = black_alpha(0.08);
                let mut mesh = Mesh::default();
                for w in pts.windows(2) {
                    let p0 = w[0];
                    let p1 = w[1];
                    let b0 = pos2(p0.x, inner.max.y);
                    let b1 = pos2(p1.x, inner.max.y);
                    let base = mesh.vertices.len() as u32;
                    for p in [p0, p1, b1, b0] {
                        mesh.colored_vertex(p, fill_col);
                    }
                    mesh.add_triangle(base, base + 1, base + 2);
                    mesh.add_triangle(base, base + 2, base + 3);
                }
                cx.painter().add(Shape::mesh(mesh));
                cx.painter().add(Shape::line(hold_pts, st(1.0, MUTED)));
                cx.painter().add(Shape::line(pts, st(2.0, INK)));
            }
            SpectrumMode::ThirdOct => {
                let bw = inner.width() / 31.0;
                for b in 0..31 {
                    let x0 = inner.min.x + b as f32 * bw + 3.0;
                    let x1 = inner.min.x + (b + 1) as f32 * bw - 3.0;
                    let y = ymap(self.analyzer.oct3[b]);
                    let yh = ymap(self.analyzer.oct3_hold[b]);
                    let bar = Rect::from_min_max(pos2(x0, y), pos2(x1, inner.max.y));
                    cx.painter()
                        .rect_filled(bar, CornerRadius::same(1), black_alpha(0.16));
                    cx.painter().rect_stroke(
                        bar,
                        CornerRadius::same(1),
                        st(1.0, line_ink(0.60)),
                        StrokeKind::Inside,
                    );
                    cx.painter()
                        .line_segment([pos2(x0, y), pos2(x1, y)], st(2.0, INK));
                    cx.painter()
                        .line_segment([pos2(x0, yh), pos2(x1, yh)], st(1.6, ACCENT));
                }
            }
        }

        // Dominant frequency dashed marker + vermilion label (40 Hz .. 12 kHz)
        if let Some(j) = self.analyzer.dom_freq_idx {
            let fx = inner.min.x + inner.width() * (j as f32 / (NPTS - 1) as f32);
            draw_dashed_v(
                cx.painter(),
                fx,
                inner.min.y - 4.0,
                inner.max.y + 4.0,
                MUTED,
            );
            let fr = self.analyzer.f_at[j];
            let lab = if fr >= 1000.0 {
                format!("{:.1}K", fr / 1000.0)
            } else {
                format!("{:.0} HZ", fr)
            };
            let right_side = fx < inner.max.x - 90.0;
            cx.text(
                pos2(fx + if right_side { 8.0 } else { -8.0 }, sp_r.min.y - 12.0),
                if right_side {
                    Align2::LEFT_CENTER
                } else {
                    Align2::RIGHT_CENTER
                },
                &lab,
                11.0,
                ACCENT,
                true,
                1.6,
            );
        }

        // Log frequency axis labels
        for &(f, lab, align) in &[
            (20.0f32, "20 HZ", Align2::LEFT_CENTER),
            (50.0, "50", Align2::CENTER_CENTER),
            (100.0, "100", Align2::CENTER_CENTER),
            (200.0, "200", Align2::CENTER_CENTER),
            (500.0, "500", Align2::CENTER_CENTER),
            (1000.0, "1K", Align2::CENTER_CENTER),
            (2000.0, "2K", Align2::CENTER_CENTER),
            (5000.0, "5K", Align2::CENTER_CENTER),
            (10000.0, "10K", Align2::CENTER_CENTER),
            (20000.0, "20K", Align2::RIGHT_CENTER),
        ] {
            let x = inner.min.x + inner.width() * (f / 20.0).log10() / 3.0;
            cx.text(
                pos2(x, sp_r.max.y + 15.0),
                align,
                lab,
                10.5,
                INK2,
                true,
                1.5,
            );
        }

        // L / R Level Meters (exponent 1.6 scale, peak dot turns ACCENT above -6 dB)
        let mx0 = 84.0;
        let mx1 = W - 134.0;
        for (c, y, ch_lbl) in [(0usize, 468.0, "L"), (1usize, 504.0, "R")] {
            cx.text(
                pos2(48.0, y),
                Align2::LEFT_CENTER,
                ch_lbl,
                12.0,
                INK,
                true,
                2.0,
            );
            cx.painter()
                .line_segment([pos2(mx0, y), pos2(mx1, y)], st(2.0, line_ink(0.32)));
            let xl = meter_x(self.analyzer.lv[c], mx0, mx1);
            if xl > mx0 + 1.0 {
                cx.painter()
                    .line_segment([pos2(mx0, y), pos2(xl, y)], st(4.5, INK));
            }
            let xp = meter_x(self.analyzer.pk[c], mx0, mx1);
            let pcol = if self.analyzer.pk[c] > -6.0 {
                ACCENT
            } else {
                INK
            };
            cx.painter().circle_filled(pos2(xp, y), 4.5, pcol);
            cx.text(
                pos2(W - 48.0, y),
                Align2::RIGHT_CENTER,
                &format!("{:5.1} DB", self.analyzer.lv[c].max(-90.0)),
                11.5,
                INK2,
                true,
                0.8,
            );
        }
        for &(db, lab) in &[
            (-60.0f32, "-60"),
            (-40.0, "-40"),
            (-24.0, "-24"),
            (-12.0, "-12"),
            (-6.0, "-6"),
            (0.0, "0"),
        ] {
            let x = meter_x(db, mx0, mx1);
            cx.painter()
                .line_segment([pos2(x, 522.0), pos2(x, 528.0)], st(1.0, MUTED));
            cx.text(
                pos2(x, 540.0),
                Align2::CENTER_CENTER,
                lab,
                10.0,
                MUTED,
                true,
                1.0,
            );
        }

        cx.hline(564.0);

        // Triggered Oscilloscope section
        let span_ms = (SCOPE_SPAN as f32 / self.analyzer.sample_rate) * 1000.0;
        cx.caption(pos2(48.0, 580.0), "OSCILLOSCOPE", INK);
        cx.text(
            pos2(W - 48.0, 586.0),
            Align2::RIGHT_CENTER,
            &format!("{span_ms:.1} MS"),
            11.5,
            MUTED,
            true,
            1.8,
        );

        let sc_r = Rect::from_min_max(pos2(48.0, 608.0), pos2(W - 48.0, 796.0));
        cx.painter().rect_stroke(
            sc_r,
            CornerRadius::same(3),
            st(1.0, line_ink(0.32)),
            StrokeKind::Inside,
        );
        let sc_in = sc_r.shrink2(vec2(6.0, 8.0));
        cx.plot_grid(sc_in, 25, 3);
        let mid = sc_in.center().y;
        cx.painter().line_segment(
            [pos2(sc_in.min.x, mid), pos2(sc_in.max.x, mid)],
            st(1.0, line_ink(0.28)),
        );

        let half = sc_in.height() * 0.5 - 4.0;
        let inv_amp = 1.0 / self.analyzer.scope_amp.max(0.25);
        let mut wpts = Vec::with_capacity(SCOPE_DRAW_PTS);
        for i in 0..SCOPE_DRAW_PTS {
            let t = i as f32 / (SCOPE_DRAW_PTS - 1) as f32;
            let s_idx = ((t * (SCOPE_SPAN - 1) as f32).round() as usize).min(SCOPE_SPAN - 1);
            let y = mid - (self.analyzer.scope_wave[s_idx] * inv_amp).clamp(-1.0, 1.0) * half;
            wpts.push(pos2(sc_in.min.x + t * sc_in.width(), y));
        }
        cx.painter().add(Shape::line(wpts, st(2.0, INK)));

        // Vermilion trigger marker dot on center line
        let tx = sc_in.min.x + self.analyzer.scope_trig_frac * sc_in.width();
        cx.painter().circle_filled(pos2(tx, mid), 4.0, ACCENT);

        // Bottom Scope Controls & Stereo Correlation Footer (matching render.py's TRIG/CH + L/R/CORR)
        let fy = 834.0;
        cx.text(
            pos2(48.0, fy),
            Align2::LEFT_CENTER,
            "TRIG",
            11.0,
            MUTED,
            true,
            2.2,
        );
        let trig_idx = match self.analyzer.trigger {
            TriggerEdge::Rising => 0,
            TriggerEdge::Falling => 1,
        };
        if let Some(t) = cx.selector(
            pos2(106.0, fy),
            &["RISE", "FALL"],
            trig_idx,
            11.5,
            "an-trig",
        ) {
            self.analyzer.trigger = if t == 0 {
                TriggerEdge::Rising
            } else {
                TriggerEdge::Falling
            };
        }

        // Stereo correlation mini-bar (-1 .. 0 .. +1) + live L / R / CORR readouts
        let corr = self.analyzer.corr;
        let corr_r = Rect::from_min_size(pos2(420.0, fy - 5.0), vec2(180.0, 10.0));
        cx.text(
            pos2(364.0, fy),
            Align2::LEFT_CENTER,
            "PHASE",
            11.0,
            MUTED,
            true,
            2.0,
        );
        cx.painter().rect_stroke(
            corr_r,
            CornerRadius::same(2),
            st(1.0, line_ink(0.35)),
            StrokeKind::Inside,
        );
        let cx_mid = corr_r.center().x;
        cx.painter().line_segment(
            [pos2(cx_mid, corr_r.min.y), pos2(cx_mid, corr_r.max.y)],
            st(1.0, MUTED),
        );
        let cx_val = cx_mid + corr.clamp(-1.0, 1.0) * (corr_r.width() * 0.5);
        let fill_c = Rect::from_min_max(
            pos2(cx_mid.min(cx_val), corr_r.min.y + 1.5),
            pos2(cx_mid.max(cx_val), corr_r.max.y - 1.5),
        );
        cx.painter().rect_filled(
            fill_c,
            CornerRadius::same(1),
            if corr < 0.0 { ACCENT } else { INK },
        );
        cx.painter().circle_filled(
            pos2(cx_val, corr_r.center().y),
            3.5,
            if corr < 0.0 { ACCENT } else { INK },
        );

        let cells = [
            ("L", format!("{:.1}", self.analyzer.lv[0].max(-90.0))),
            ("R", format!("{:.1}", self.analyzer.lv[1].max(-90.0))),
            ("CORR", format!("{:+.2}", corr)),
        ];
        let mut rx = 772.0;
        for (lab, val) in &cells {
            let lw = cx.text_width(lab, 11.5, true, 2.2);
            cx.text(
                pos2(rx, fy),
                Align2::LEFT_CENTER,
                lab,
                11.5,
                MUTED,
                true,
                2.2,
            );
            cx.text(
                pos2(rx + lw + 12.0, fy),
                Align2::LEFT_CENTER,
                val,
                12.5,
                if *lab == "CORR" && corr < 0.0 {
                    ACCENT
                } else {
                    INK
                },
                true,
                1.2,
            );
            rx += lw + 12.0 + 104.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_detects_1khz_sine_peak_and_stereo_correlation() {
        let sr = 48_000.0f32;
        let mut st = AnalyzerState::new();
        for i in 0..ANALYZER_RING_LEN {
            let s = 0.5 * (2.0 * PI * 1000.0 * (i as f32) / sr).sin();
            st.snap_l[i] = s;
            st.snap_r[i] = s;
        }
        st.process_buffers(sr);
        let dom = st
            .dom_freq_idx
            .expect("1 kHz sine should produce a dominant frequency");
        let hz = st.f_at[dom];
        assert!(
            (hz - 1000.0).abs() < 40.0,
            "expected ~1000 Hz, got {hz:.1} Hz"
        );
        assert!(
            st.corr > 0.99,
            "identical L/R should have correlation ~+1.0, got {}",
            st.corr
        );
        assert!(
            st.lv[0] > -10.0 && st.lv[0] < -8.0,
            "0.5 amp sine RMS should be ~-9 dB, got {}",
            st.lv[0]
        );

        // Invert R channel -> correlation should drop to ~-1.0
        let mut inv = AnalyzerState::new();
        for i in 0..ANALYZER_RING_LEN {
            let s = 0.5 * (2.0 * PI * 440.0 * (i as f32) / sr).sin();
            inv.snap_l[i] = s;
            inv.snap_r[i] = -s;
        }
        inv.process_buffers(sr);
        assert!(
            inv.corr < -0.99,
            "inverted L/R should have correlation ~-1.0, got {}",
            inv.corr
        );
    }
}
