//! K5000 effects: three MN19412A DSPs running the OS's own microcode, then the analogue graphic EQ.
//!
//! Wiring, from the service manual's block diagram and the port words in the microcode:
//!
//! - K015 buses 0 and 1 feed the first chip (EFX 1 and 2), buses 2 and 3 the second (EFX 3 and 4).
//! - The first chip's second output returns through the K015 and joins bus 2 (algorithm 1's serial chain).
//! - Each effect chip has its own reverb input with its own wet and dry level.
//! - The second chip's third output is the individual output; with nothing plugged in there it joins the main output
//!   ahead of the EQ.
//! - The EQ is an LC7527 after the main DAC.

use crate::bus::Mn19412DspState;
use crate::mn19412::{DelayMap, Mn19412, StereoPorts};
use crate::patchbay::FxMoves;
use std::f32::consts::TAU;

pub const ACTIVE_PATCH_RAM_OFFSET: usize = 0x0005_24BC; // 0x003524BC - 0x00300000

/// Sample rate of the K015 and the effects DSPs.
const DSP_RATE: f64 = 44_100.0;
/// The chips send 20-bit words right-aligned in 24 bits to the DACs.
const DAC_ALIGN: f32 = 16.0;
/// Corner of each output coupling stage. Together they take away the offset that the reverb program
/// adds on purpose. Number and corner are read from the phases of low notes in 30 additive factory
/// presets; the recorder may have a share in them.
const COUPLING_HZ: f64 = 17.4;
/// Output coupling stages in a row; the last one also turns the signal upside down.
const COUPLING_STAGES: usize = 3;
/// Stereo send buses of the K015.
pub const FX_BUSES: usize = 4;
/// One frame of the send buses.
pub type BusFrame = [(f32, f32); FX_BUSES];

/// LC7527 band centres, from the capacitors on the service manual's schematic.
const GEQ_FREQS: [f32; 7] = [102.0, 180.0, 390.0, 930.0, 1800.0, 3900.0, 7700.0];
/// Resistance ahead of a band's resonator for 1 to 6 steps of 2 dB, from the LC7527 data sheet.
const GEQ_TAP_OHMS: [f32; 6] = [28_216.0, 12_073.0, 6_786.0, 4_211.0, 2_816.0, 1_866.0];
const GEQ_COIL_OHMS: f32 = 650.0;
const GEQ_COIL_Q: f32 = 4.064;
const GEQ_FEEDBACK_OHMS: f32 = 7_500.0;

const CHIP_REVERB: usize = 0;
const CHIP_EFX34: usize = 1;
const CHIP_EFX12: usize = 2;
/// The OS fades the effects out, then sends a new program and its coefficients in pages about 60 samples apart, with the
/// chip running. Halfway through, old and new code together can put out anything up to full scale, so a chip is held
/// silent until this long after the last page.
const LOADING_SAMPLES: u32 = 441;
/// Coefficients in one page of such a transfer; single changes while playing are shorter
const COEFFICIENT_PAGE: usize = 8;
/// First word of the per-sample loop in each chip's program.
const LOOP_START: [usize; 3] = [0, 14, 14];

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
    pub geq_raw: [u8; 7], // 0x3A..0x46, 2 dB per step around 0x40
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
        for (i, slot) in efx.iter_mut().enumerate() {
            let o = 8 + i * 6;
            *slot = EfxSlotConfig {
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
            .map(|&b| {
                if (32..127).contains(&b) {
                    b as char
                } else {
                    ' '
                }
            })
            .collect()
    }
}

/// One band's series resonator: capacitor, gyrator inductor and gain resistor, as the current it draws
/// relative to the 7.5 kohm resistor. A band-pass with both input and output across the same nodes.
#[derive(Clone, Copy, Default)]
struct GeqBand {
    gain: f32,
    a: [f32; 2],
    z: [[f32; 2]; 2],
    boost: bool,
}

impl GeqBand {
    fn set(&mut self, sr: f32, freq: f32, steps: i8) {
        let taps = usize::from(steps.unsigned_abs()).min(GEQ_TAP_OHMS.len());
        self.boost = steps > 0;
        if taps == 0 || freq >= 0.45 * sr {
            *self = Self::default();
            return;
        }
        let series = GEQ_TAP_OHMS[taps - 1] + GEQ_COIL_OHMS;
        let w = TAU * freq / sr;
        let alpha = w.sin() * series / (2.0 * GEQ_COIL_Q * GEQ_COIL_OHMS);
        let a0 = 1.0 + alpha;
        self.gain = GEQ_FEEDBACK_OHMS / series * alpha / a0;
        self.a = [-2.0 * w.cos() / a0, (1.0 - alpha) / a0];
    }

    /// Like [`set`](Self::set) between two steps, and up to the last one. What the band holds stays.
    fn set_between(&mut self, sr: f32, freq: f32, steps: f32) {
        self.boost = steps > 0.0;
        (self.gain, self.a) = (0.0, [0.0; 2]);
        let steps = steps.abs().min(GEQ_TAP_OHMS.len() as f32);
        if steps == 0.0 || freq >= 0.45 * sr {
            return;
        }
        // The current that a band draws grows from step to step.
        let drawn = |step: usize| {
            step.checked_sub(1)
                .map_or(0.0, |i| 1.0 / (GEQ_TAP_OHMS[i] + GEQ_COIL_OHMS))
        };
        let (below, above) = (steps.floor() as usize, steps.ceil() as usize);
        let series = 1.0 / (drawn(below) + (drawn(above) - drawn(below)) * steps.fract());
        let w = TAU * freq / sr;
        let alpha = w.sin() * series / (2.0 * GEQ_COIL_Q * GEQ_COIL_OHMS);
        let a0 = 1.0 + alpha;
        self.gain = GEQ_FEEDBACK_OHMS / series * alpha / a0;
        self.a = [-2.0 * w.cos() / a0, (1.0 - alpha) / a0];
    }

    /// Output for input `x`, given that its delayed part is already known.
    fn tick(&mut self, ch: usize, x: f32) -> f32 {
        let z = &mut self.z[ch];
        let y = self.gain * x + z[0];
        z[0] = z[1] - self.a[0] * y;
        z[1] = -self.gain * x - self.a[1] * y + 1e-20;
        y
    }
}

/// The LC7527 and its amplifier. All bands hang on the same two nodes: boosting ones shunt the
/// feedback, cutting ones the input, so neighbouring bands overlap less than filters in a row would.
#[derive(Clone, Copy, Default)]
struct GraphicEq([GeqBand; GEQ_FREQS.len()]);

impl GraphicEq {
    fn set(&mut self, sr: f32, steps: [i8; GEQ_FREQS.len()]) {
        for ((band, &freq), step) in self.0.iter_mut().zip(&GEQ_FREQS).zip(steps) {
            band.set(sr, freq, step);
        }
    }

    fn process(&mut self, x: [f32; 2]) -> [f32; 2] {
        std::array::from_fn(|ch| {
            let (mut held, mut load) = (0.0, 1.0);
            for band in self.0.iter().filter(|band| !band.boost) {
                held += band.z[ch][0];
                load += band.gain;
            }
            let node = (x[ch] - held) / load;
            let mut y = node;
            for band in &mut self.0 {
                let drawn = band.tick(ch, node);
                if band.boost {
                    y += drawn;
                }
            }
            y
        })
    }

    fn reset(&mut self) {
        for band in &mut self.0 {
            band.z = [[0.0; 2]; 2];
        }
    }
}

/// Wet and dry coefficient at depth 0, 25, 50, 75 and 100, as the OS sends them: both are square roots, so that the
/// powers add up. Most reverbs keep more of the dry signal.
const WET: [f32; 5] = [0.0, 16_049.0, 22_937.0, 28_187.0, 32_767.0];
const DRY: [f32; 5] = [32_767.0, 28_377.0, 23_170.0, 16_384.0, 0.0];
const REVERB_WET: [f32; 5] = [0.0, 16_134.0, 23_053.0, 28_330.0, 32_767.0];
const REVERB_DRY: [f32; 5] = [32_767.0, 31_760.0, 30_674.0, 29_548.0, 28_378.0];

/// A coefficient at `depth`, 0 to 1.
fn at_depth(table: &[f32; 5], depth: f32) -> f32 {
    let x = depth.clamp(0.0, 1.0) * 4.0;
    let i = (x as usize).min(3);
    let [a, b] = [table[i], table[i + 1]].map(|c| c * c);
    (a + (b - a) * (x - i as f32)).sqrt()
}

/// The coefficients that moved wet levels change: chip, cell and by how much.
fn wet_cells(moves: &FxMoves) -> impl Iterator<Item = (usize, usize, f32)> + '_ {
    let fx = moves.settings;
    let change = |table: &'static [f32; 5], depth: u8, by: Option<f32>| {
        let depth = f32::from(depth.min(100)) / 100.0;
        by.map_or(0.0, |by| {
            at_depth(table, depth + by) - at_depth(table, depth)
        })
    };
    let (wet, dry) = if fx[2] < 9 {
        (&REVERB_WET, &REVERB_DRY)
    } else {
        (&WET, &DRY)
    };
    let reverb = [
        (CHIP_REVERB, 0x20, change(wet, fx[3], moves.reverb)),
        (CHIP_REVERB, 0x21, change(dry, fx[3], moves.reverb)),
    ];
    let efx = (0..4).flat_map(move |slot| {
        let [kind, depth] = [fx[8 + slot * 6], fx[9 + slot * 6]];
        let chip = if slot < 2 { CHIP_EFX12 } else { CHIP_EFX34 };
        let (cell, has_dry) = match kind {
            11 | 12 => (0x20, true),
            13 | 14 => (0x20, false),
            15..=18 => (0x3F, false),
            _ => (0x28, true),
        };
        let cell = cell + 0x80 * (slot % 2);
        let by = moves.efx[slot];
        let dry = if has_dry {
            change(&DRY, depth, by)
        } else {
            0.0
        };
        [(chip, cell, change(&WET, depth, by)), (chip, cell + 1, dry)]
    });
    reverb.into_iter().chain(efx)
}

const SINC_TAPS: usize = 24;
const SINC_PHASES: usize = 128;

/// Streaming windowed-sinc interpolator for `N` channels.
#[derive(Clone)]
struct Resampler<const N: usize> {
    table: Vec<[f32; SINC_TAPS]>,
    history: [[f32; N]; SINC_TAPS],
    head: usize,
    /// Position of the next output, in input samples past the newest one.
    pos: f64,
    step: f64,
}

impl<const N: usize> Resampler<N> {
    fn new(from: f64, to: f64) -> Self {
        let cutoff = (to / from).min(1.0) * 0.95;
        let half = SINC_TAPS as f64 / 2.0;
        let table = (0..=SINC_PHASES)
            .map(|p| {
                let frac = p as f64 / SINC_PHASES as f64;
                let raw: [f64; SINC_TAPS] = std::array::from_fn(|k| {
                    let t = k as f64 - (half - 1.0) - frac;
                    let x = std::f64::consts::PI * t;
                    let sinc = if t.abs() < 1e-9 {
                        cutoff
                    } else {
                        (x * cutoff).sin() / x
                    };
                    sinc * (0.5 + 0.5 * (x / half).cos())
                });
                let sum: f64 = raw.iter().sum();
                raw.map(|v| (v / sum) as f32)
            })
            .collect();
        Self {
            table,
            history: [[0.0; N]; SINC_TAPS],
            head: 0,
            pos: 0.0,
            step: from / to,
        }
    }

    fn push(&mut self, x: [f32; N]) {
        self.history[self.head] = x;
        self.head = (self.head + 1) % SINC_TAPS;
        self.pos -= 1.0;
    }

    /// The next output sample, once enough input has arrived.
    fn pull(&mut self) -> Option<[f32; N]> {
        if self.pos >= 0.0 {
            return None;
        }
        let phase = ((self.pos + 1.0) * SINC_PHASES as f64).clamp(0.0, SINC_PHASES as f64);
        let i = (phase as usize).min(SINC_PHASES - 1);
        let mix = (phase - i as f64) as f32;
        let mut out = [0.0; N];
        for k in 0..SINC_TAPS {
            let c = self.table[i][k] + (self.table[i + 1][k] - self.table[i][k]) * mix;
            let x = &self.history[(self.head + k) % SINC_TAPS];
            for (o, v) in out.iter_mut().zip(x) {
                *o += c * v;
            }
        }
        self.pos += self.step;
        Some(out)
    }
}

#[derive(Clone)]
pub struct K5000EffectsRack {
    pub cfg: K5000FxConfig,
    sr: f32,
    chips: [Mn19412; 3],
    running: [bool; 3],
    /// Samples for which a chip stays silent, because the OS is still replacing its program
    loading: [u32; 3],
    /// First effect chip's return into bus 2.
    chain: (i32, i32),
    /// Effect chips' outputs into the reverb chip.
    sends: [(i32, i32); 2],
    /// Buses at the DSP rate that are still to go through the chips, and what came out
    waiting: Vec<[(i32, i32); FX_BUSES]>,
    done: Vec<[f32; 2]>,
    /// When resampling: how many of them belong to each host frame and those before it
    due: Vec<usize>,
    geq: GraphicEq,
    to_dsp: Resampler<{ 2 * FX_BUSES }>,
    from_dsp: Resampler<2>,
    resample: bool,
    /// Offset that each output coupling stage holds back
    offset: [[f32; COUPLING_STAGES]; 2],
    last: [f32; 2],
    /// The analogue EQ; the reference recordings were made without it
    pub enable_geq: bool,
}

fn to_q23(x: f32) -> i32 {
    (x * 8_388_608.0).clamp(-8_388_608.0, 8_388_607.0) as i32
}

fn from_q23(x: i32) -> f32 {
    x as f32 / 8_388_608.0
}

impl K5000EffectsRack {
    pub fn new(sr: f32) -> Self {
        let cfg = K5000FxConfig {
            geq_raw: [64; 7],
            ..K5000FxConfig::default()
        };
        Self {
            cfg,
            sr,
            chips: std::array::from_fn(|chip| {
                Mn19412::new(if chip == CHIP_REVERB {
                    DelayMap::Pairs
                } else {
                    DelayMap::Banks
                })
            }),
            running: [false; 3],
            loading: [0; 3],
            chain: (0, 0),
            sends: [(0, 0); 2],
            waiting: Vec::new(),
            done: Vec::new(),
            due: Vec::new(),
            geq: GraphicEq::default(),
            to_dsp: Resampler::new(f64::from(sr), DSP_RATE),
            from_dsp: Resampler::new(DSP_RATE, f64::from(sr)),
            resample: (f64::from(sr) - DSP_RATE).abs() > 0.5,
            offset: [[0.0; COUPLING_STAGES]; 2],
            last: [0.0; 2],
            enable_geq: true,
        }
    }

    pub fn reset(&mut self) {
        for chip in &mut self.chips {
            chip.clear_audio();
        }
        self.chain = (0, 0);
        self.sends = [(0, 0); 2];
        self.geq.reset();
        self.to_dsp.history.fill([0.0; 2 * FX_BUSES]);
        self.from_dsp.history.fill([0.0; 2]);
        self.offset = [[0.0; COUPLING_STAGES]; 2];
        self.last = [0.0; 2];
    }

    /// Takes over what the OS has sent to the DSPs since the last call.
    pub fn sync_chips(&mut self, sent: &mut [Mn19412DspState; 3]) {
        let flags = self.running.iter_mut().zip(&mut self.loading);
        for ((chip, (running, loading)), state) in self.chips.iter_mut().zip(flags).zip(sent) {
            if std::mem::take(&mut state.pram_dirty) {
                chip.load_program(&state.pram);
                *loading = LOADING_SAMPLES;
            } else if *loading > 0 && state.cram_dirty.len() >= COEFFICIENT_PAGE {
                *loading = LOADING_SAMPLES;
            }
            for i in state.cram_dirty.drain(..) {
                chip.cram[usize::from(i)] = state.cram[usize::from(i)] as i16;
            }
            *running = state.running;
        }
    }

    pub fn sync_from_work_ram(&mut self, work_ram: &[u8]) {
        self.cfg = K5000FxConfig::from_work_ram(work_ram);
        let steps = self.cfg.geq_raw.map(|raw| match raw {
            58..=70 => raw as i8 - 64,
            _ => 0,
        });
        self.geq.set(self.sr, steps);
    }

    fn run_chip(&mut self, chip: usize, inputs: [(i32, i32); 2]) -> [(i32, i32); 3] {
        if !self.running[chip] {
            return [(0, 0); 3];
        }
        let mut ports = StereoPorts::new(inputs);
        self.chips[chip].run(LOOP_START[chip], LOOP_START[chip], &mut ports);
        self.chips[chip].next_sample();
        if self.loading[chip] > 0 {
            self.loading[chip] -= 1;
            return [(0, 0); 3];
        }
        ports.outputs()
    }

    /// Runs the chips for all waiting samples. A chip hears another one only a sample later, so each can go through them
    /// in one stretch, which is much faster than taking turns.
    fn run_chips(&mut self) {
        let mut waiting = std::mem::take(&mut self.waiting);
        for q in &mut waiting {
            let first = self.run_chip(CHIP_EFX12, [q[0], q[1]]);
            let limit = |a: i32, b: i32| (a + b).clamp(-8_388_608, 8_388_607);
            let third = (limit(q[2].0, self.chain.0), limit(q[2].1, self.chain.1));
            self.chain = first[1];
            // The buses make room for what the other chips need
            (q[0], q[2]) = (first[0], third);
        }
        for q in &mut waiting {
            let second = self.run_chip(CHIP_EFX34, [q[2], q[3]]);
            (q[1], q[2]) = (second[1], second[2]);
        }
        let rate = (std::f64::consts::TAU * COUPLING_HZ / DSP_RATE) as f32;
        self.done.clear();
        for q in &waiting {
            let main = self.run_chip(CHIP_REVERB, self.sends)[0];
            self.sends = [q[0], q[1]];
            let individual = q[2];
            let mut out = [
                (from_q23(main.0) + from_q23(individual.0)) * DAC_ALIGN,
                (from_q23(main.1) + from_q23(individual.1)) * DAC_ALIGN,
            ];
            for (x, offsets) in out.iter_mut().zip(&mut self.offset) {
                for offset in offsets {
                    *offset += rate * (*x - *offset);
                    *x -= *offset;
                }
                *x = -*x;
            }
            self.done.push(out);
        }
        waiting.clear();
        self.waiting = waiting;
    }

    /// Processes a block with other wet levels and another EQ. The next block has its own again.
    pub(crate) fn process_moved(
        &mut self,
        buses: &[BusFrame],
        out: &mut [(f32, f32)],
        moves: &FxMoves,
    ) {
        let mut old = [None; 10];
        for (slot, (chip, cell, by)) in old.iter_mut().zip(wet_cells(moves)) {
            if by != 0.0 {
                let coefficient = &mut self.chips[chip].cram[cell];
                *slot = Some((chip, cell, *coefficient));
                *coefficient = (f32::from(*coefficient) + by).round().clamp(0.0, 32_767.0) as i16;
            }
        }
        let plain = self.geq;
        for (i, by) in moves.eq.iter().enumerate() {
            if let Some(by) = by {
                let step = match self.cfg.geq_raw[i] {
                    raw @ 58..=70 => f32::from(raw) - 64.0,
                    _ => 0.0,
                };
                let to = (step + by * 12.0).clamp(-6.0, 6.0);
                self.geq.0[i].set_between(self.sr, GEQ_FREQS[i], to);
            }
        }
        self.process_block(buses, out);
        for (band, plain) in self.geq.0.iter_mut().zip(plain.0) {
            *band = GeqBand { z: band.z, ..plain };
        }
        for (chip, cell, coefficient) in old.into_iter().flatten() {
            self.chips[chip].cram[cell] = coefficient;
        }
    }

    /// Processes one host-rate frame of the send buses.
    pub fn process(&mut self, bus: BusFrame) -> (f32, f32) {
        let mut out = [(0.0, 0.0)];
        self.process_block(&[bus], &mut out);
        out[0]
    }

    /// Processes host-rate frames of the send buses.
    pub fn process_block(&mut self, buses: &[BusFrame], out: &mut [(f32, f32)]) {
        let to_chips = |bus: BusFrame| bus.map(|(l, r)| (to_q23(l), to_q23(r)));
        if self.resample {
            for bus in buses {
                self.to_dsp.push(std::array::from_fn(|i| {
                    let (l, r) = bus[i / 2];
                    if i % 2 == 0 {
                        l
                    } else {
                        r
                    }
                }));
                while let Some(x) = self.to_dsp.pull() {
                    let bus = std::array::from_fn(|b| (x[2 * b], x[2 * b + 1]));
                    self.waiting.push(to_chips(bus));
                }
                self.due.push(self.waiting.len());
            }
        } else {
            self.waiting.extend(buses.iter().copied().map(to_chips));
        }
        self.run_chips();
        let mut taken = 0;
        for (i, slot) in out.iter_mut().enumerate().take(buses.len()) {
            let mut y = if self.resample {
                for &x in &self.done[taken..self.due[i]] {
                    self.from_dsp.push(x);
                }
                taken = self.due[i];
                if let Some(y) = self.from_dsp.pull() {
                    self.last = y;
                }
                self.last
            } else {
                self.done[i]
            };
            if self.enable_geq {
                y = self.geq.process(y);
            }
            *slot = y.into();
        }
        self.due.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gain in dB of the graphic EQ for a sine.
    fn geq_gain(steps: [i8; 7], freq: f32) -> f32 {
        let mut eq = GraphicEq::default();
        eq.set(44_100.0, steps);
        let mut peak = 0.0f32;
        for n in 0..20_000 {
            let y = eq.process([(TAU * freq * n as f32 / 44_100.0).sin(); 2])[0];
            if n > 10_000 {
                peak = peak.max(y.abs());
            }
        }
        20.0 * peak.log10()
    }

    #[test]
    fn geq_band_gives_two_db_per_step_at_its_centre() {
        for steps in -6i8..=6 {
            let gain = geq_gain([0, 0, 0, steps, 0, 0, 0], 930.0);
            let want = 2.0 * f32::from(steps);
            assert!((gain - want).abs() < 0.15, "{steps} steps gave {gain}");
        }
    }

    /// The data sheet's plot has 13 to 14.6 dB with all bands at +12 dB; its bands are a little
    /// further apart than the K5000's.
    #[test]
    fn geq_bands_share_one_amplifier() {
        for sign in [-1i8, 1] {
            for freq in [180.0, 390.0, 1300.0, 3900.0] {
                let gain = geq_gain([6 * sign; 7], freq) * f32::from(sign);
                assert!((13.0..17.0).contains(&gain), "{freq} Hz: {gain}");
            }
        }
    }

    #[test]
    fn resampling_there_and_back_keeps_level_and_never_starves() {
        for sr in [48_000.0f64, 96_000.0, 32_000.0] {
            let mut down = Resampler::<1>::new(sr, DSP_RATE);
            let mut up = Resampler::<1>::new(DSP_RATE, sr);
            let (mut e_in, mut e_out, mut missing) = (0.0f64, 0.0f64, 0);
            for n in 0..40_000 {
                let x = (2.0 * std::f64::consts::PI * 1000.0 * f64::from(n) / sr).sin() as f32;
                down.push([x]);
                while let Some(y) = down.pull() {
                    up.push(y);
                }
                let y = up.pull();
                if n > 2_000 {
                    missing += usize::from(y.is_none());
                    e_in += f64::from(x * x);
                    e_out += f64::from(y.map_or(0.0, |v| v[0] * v[0]));
                }
            }
            assert_eq!(missing, 0, "{sr} Hz");
            assert!(
                (e_out / e_in - 1.0).abs() < 0.01,
                "{sr} Hz: {}",
                e_out / e_in
            );
        }
    }

    #[test]
    fn a_chip_is_silent_while_its_program_is_replaced() {
        let mut rack = K5000EffectsRack::new(DSP_RATE as f32);
        let mut sent: [Mn19412DspState; 3] = std::array::from_fn(|_| Mn19412DspState::default());
        for state in &mut sent {
            state.running = true;
        }
        rack.sync_chips(&mut sent);
        assert_eq!(rack.loading, [LOADING_SAMPLES; 3]);
        rack.process_block(&[[(0.0, 0.0); FX_BUSES]; 100], &mut [(0.0, 0.0); 100]);
        assert_eq!(rack.loading, [LOADING_SAMPLES - 100; 3]);

        // A page of coefficients prolongs the silence, a single one does not
        sent[0].cram_dirty.extend(0x20..0x28);
        sent[1].cram_dirty.push(0x20);
        rack.sync_chips(&mut sent);
        let left = LOADING_SAMPLES - 100;
        assert_eq!(rack.loading, [LOADING_SAMPLES, left, left]);

        // Once it is over, coefficients do not start it again
        rack.process_block(
            &[[(0.0, 0.0); FX_BUSES]; LOADING_SAMPLES as usize],
            &mut [(0.0, 0.0); LOADING_SAMPLES as usize],
        );
        sent[0].cram_dirty.extend(0x20..0x28);
        rack.sync_chips(&mut sent);
        assert_eq!(rack.loading, [0; 3]);
    }

    #[test]
    fn frames_sound_the_same_one_by_one_and_in_blocks() {
        for sr in [32_000.0f32, 44_100.0, 48_000.0, 96_000.0] {
            let mut alone = K5000EffectsRack::new(sr);
            alone.running = [true; 3];
            for (chip, start) in alone.chips.iter_mut().zip(LOOP_START) {
                // Both inputs come in, are stored and go out one sample late
                let mut code = [0x10E3_0F80u32; 512];
                let loop_code = [
                    0x0000_0000,
                    0x0030_0001,
                    0x0030_0002,
                    0x0050_0003,
                    0x0050_0000,
                    0x40E3_0F80,
                    0x6800_0001,
                    0x6800_0002,
                    0x6800_0003,
                    0x2048_0000,
                    0x2048_0000,
                    0x2058_0000,
                    0x2058_0000,
                    0x2068_0000,
                    0x2068_0000,
                ];
                code[start..][..loop_code.len()].copy_from_slice(&loop_code);
                chip.load_program(&code);
                chip.cram[0] = 0x3000;
            }
            let mut blocks = alone.clone();
            let frames: Vec<BusFrame> = (0..4000)
                .map(|n| {
                    std::array::from_fn(|b| ((n as f32 * 0.03 * (b + 1) as f32).sin() * 0.3, 0.1))
                })
                .collect();
            let mut one = vec![(0.0, 0.0); frames.len()];
            let mut many = one.clone();
            for (&frame, out) in frames.iter().zip(&mut one) {
                *out = alone.process(frame);
            }
            for (frame, out) in frames.chunks(37).zip(many.chunks_mut(37)) {
                blocks.process_block(frame, out);
            }
            assert_eq!(one, many, "{sr} Hz");
            assert!(one.iter().any(|x| x.0.abs() > 0.01), "{sr} Hz: silent");
        }
    }
}
