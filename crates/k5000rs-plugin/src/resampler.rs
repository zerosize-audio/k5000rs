//! Allocation-free stereo cubic-Hermite resampler for converting K5000W native 44.1 kHz
//! audio to arbitrary DAW host sample rates (44.1 / 48 / 88.2 / 96 / 192 kHz).

pub const NATIVE_RATE: f64 = 44_100.0;

#[inline]
fn hermite(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

pub struct StereoResampler {
    host_rate: f64,
    step: f64, // native samples per host sample
    frac: f64,
    hist: [(f32, f32); 4],
    passthrough: bool,
}

impl StereoResampler {
    pub fn new(host_rate: f64) -> Self {
        let hr = if host_rate.is_finite() && host_rate >= 8000.0 {
            host_rate
        } else {
            NATIVE_RATE
        };
        let passthrough = (hr - NATIVE_RATE).abs() < 0.5;
        Self {
            host_rate: hr,
            step: NATIVE_RATE / hr,
            frac: 0.0,
            hist: [(0.0, 0.0); 4],
            passthrough,
        }
    }

    pub fn set_host_rate(&mut self, host_rate: f64) {
        if (host_rate - self.host_rate).abs() > 0.5 {
            *self = Self::new(host_rate);
        }
    }

    pub fn reset(&mut self) {
        self.frac = 0.0;
        self.hist = [(0.0, 0.0); 4];
    }

    #[inline]
    pub fn step(&self) -> f64 {
        self.step
    }

    /// Produce one stereo host frame by pulling native 44.1 kHz samples via `next_native`.
    #[inline]
    pub fn next_frame<F>(&mut self, mut next_native: F) -> (f32, f32)
    where
        F: FnMut() -> (f32, f32),
    {
        if self.passthrough {
            return next_native();
        }
        while self.frac >= 1.0 {
            self.frac -= 1.0;
            self.hist[0] = self.hist[1];
            self.hist[1] = self.hist[2];
            self.hist[2] = self.hist[3];
            self.hist[3] = next_native();
        }
        let t = self.frac as f32;
        let l = hermite(
            self.hist[0].0,
            self.hist[1].0,
            self.hist[2].0,
            self.hist[3].0,
            t,
        );
        let r = hermite(
            self.hist[0].1,
            self.hist[1].1,
            self.hist[2].1,
            self.hist[3].1,
            t,
        );
        self.frac += self.step;
        (l, r)
    }
}
