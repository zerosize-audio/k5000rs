//! CC0 waves rebuilt from levels measured in recordings of the real synthesizer.
//!
//! The data files hold levels in whole dB, one signed byte each, and no audio. Dividing a recorded
//! note by what the same patch plays from a white-noise wave leaves the spectrum of the real wave
//! over time. Every sound here is made anew from sines and noise of those levels. The real waves
//! are struck tones over quiet hiss, so the tones are pure and start at once: levels smoothed over
//! time or spread over a band of noise sound blurred.

use crate::rom_builder::{add_sine, Rng, SAMPLE_PAGE};
use std::f64::consts::TAU;
use std::ops::Range;

/// "Cave Spect. Noise Loop" (Kawai #360), measured in Frogs (A067).
pub const CAVE_NOISE: usize = 359;
/// "Tambourine Attack" (Kawai #439), measured in Gruppen (A072).
pub const TAMBOURINE: usize = 438;
/// Omnibus Loop 4 (Kawai #460), measured in Gruppen (A072).
pub const OMNIBUS_4: usize = 459;
/// Omnibus Loop 8 (Kawai #464), measured in Trolddom (A058).
pub const OMNIBUS_8: usize = 463;

/// Slots with a measured loop.
pub const MEASURED_LOOPS: [usize; 4] = [CAVE_NOISE, TAMBOURINE, OMNIBUS_4, OMNIBUS_8];

/// The loop for slot `idx`, if it is one of the measured ones.
pub fn measured_loop(idx: usize) -> Option<Vec<i16>> {
    let signal = match idx {
        CAVE_NOISE => cave_noise(),
        TAMBOURINE => tambourine(),
        OMNIBUS_4 => omnibus_4(),
        OMNIBUS_8 => omnibus_8(),
        _ => return None,
    };
    let to_i16 = |s: &f32| (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
    Some(signal.iter().map(to_i16).collect())
}

/// Semitones by which the root of slot `idx` lies above C4.
pub fn root_above_c4(idx: usize) -> f32 {
    match idx {
        TAMBOURINE | OMNIBUS_8 => 12.0,
        OMNIBUS_4 => -1.24,
        _ => 0.0,
    }
}

/// Random phases make the loudness of short stretches vary by a few dB. Each wave therefore has the
/// seed that came closest to the measured levels out of 40, and the levels were fitted with it.
fn seeded(seed: u64) -> Rng {
    Rng::new(seed.wrapping_mul(0x517C_C1B7_2722_0A95))
}

fn gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Level of a tone in a step in which it does not sound.
const SILENT: i8 = i8::MIN;

/// Pitch steps per octave of the hiss levels.
const HISS_PER_OCTAVE: f32 = 48.0;

/// Levels of a loop over time: `steps` bytes per row, which belong to the middle of equal steps
/// over the loop. Rows of hiss come first (rising pitch, in dB against white noise of 0.1 RMS),
/// then one row per tone (its amplitude in dB below full scale).
struct LoopLevels {
    data: &'static [u8],
    steps: usize,
    /// Pitch of the first row of hiss in cycles per loop.
    hiss_from: f32,
    /// Pitch of each tone in cycles per loop.
    tones: &'static [u16],
}

impl LoopLevels {
    fn rows(&self) -> impl Iterator<Item = Vec<i8>> + '_ {
        self.data
            .chunks_exact(self.steps)
            .map(|row| row.iter().map(|&b| b.cast_signed()).collect())
    }

    fn render(&self, len: usize, rng: &mut Rng) -> Vec<f32> {
        let mut out = vec![0.0; len];
        let hiss_rows = self.data.len() / self.steps - self.tones.len();
        let hiss: Vec<Vec<i8>> = self.rows().take(hiss_rows).collect();
        for (pair, rows) in hiss.chunks(2).enumerate() {
            let band = |i: usize| {
                let edge = |k: f32| self.hiss_from * ((k - 0.5) / HISS_PER_OCTAVE).exp2();
                let k = (pair * 2 + i) as f32;
                (edge(k).ceil() as usize)..(edge(k + 1.0).ceil() as usize).min(len / 2)
            };
            let noise = noise_bands(len, [band(0), band(1)], rng);
            for (row, noise) in rows.iter().zip(noise) {
                add_with_levels(&mut out, &noise, |i| level_at(row, i, len));
            }
        }
        for (&cycles, row) in self.tones.iter().zip(self.rows().skip(hiss_rows)) {
            let mut tone = vec![0.0; len];
            let phase = TAU * f64::from(rng.next_f32());
            add_sine(&mut tone, 1.0, TAU * f64::from(cycles) / len as f64, phase);
            // A tone keeps its nearest level while it is silent, so that it starts at full level.
            let sounding: Vec<usize> = (0..self.steps).filter(|&s| row[s] != SILENT).collect();
            let held: Vec<i8> = (0..self.steps)
                .filter_map(|s| sounding.iter().min_by_key(|&&t| t.abs_diff(s)))
                .map(|&s| row[s])
                .collect();
            if held.is_empty() {
                continue;
            }
            let gate = smooth_gate(&row, len);
            for (x, g) in tone.iter_mut().zip(gate) {
                *x *= g;
            }
            add_with_levels(&mut out, &tone, |i| level_at(&held, i, len));
        }
        out
    }
}

/// Level in dB at sample `i` of a loop: straight lines between the middles of the steps.
fn level_at(row: &[i8], i: usize, len: usize) -> f32 {
    let steps = row.len();
    let pos = (i as f32 + 0.5) * steps as f32 / len as f32 + steps as f32 - 0.5;
    let (step, frac) = (pos as usize, pos.fract());
    let [a, b] = [step, step + 1].map(|s| f32::from(row[s % steps]));
    a + (b - a) * frac
}

/// Adds `signal` at the given level in dB. The level is exact every 16 samples.
fn add_with_levels(out: &mut [f32], signal: &[f32], level: impl Fn(usize) -> f32) {
    const STRIDE: usize = 16;
    let mut from = gain(level(0));
    for (k, (out, signal)) in out
        .chunks_mut(STRIDE)
        .zip(signal.chunks(STRIDE))
        .enumerate()
    {
        let to = gain(level((k + 1) * STRIDE));
        for (j, (o, s)) in out.iter_mut().zip(signal).enumerate() {
            *o += s * (from + (to - from) * j as f32 / STRIDE as f32);
        }
        from = to;
    }
}

/// 1 while the tone sounds and 0 while it is silent, with edges of about 2 ms.
fn smooth_gate(row: &[i8], len: usize) -> Vec<f32> {
    const HALF: usize = 45;
    let open = |i: usize| row[i * row.len() / len] != SILENT;
    let mut gate: Vec<f32> = (0..len).map(|i| f32::from(u8::from(open(i)))).collect();
    for step in 0..row.len() {
        let edge = step * len / row.len();
        let (before, after) = (open((edge + len - 1) % len), open(edge));
        if before == after {
            continue;
        }
        for j in 0..2 * HALF {
            let rise =
                0.5 - 0.5 * (std::f32::consts::PI * (j as f32 + 0.5) / (2 * HALF) as f32).cos();
            gate[(edge + len + j - HALF) % len] = if after { rise } else { 1.0 - rise };
        }
    }
    gate
}

/// Two bands of noise, each as loud as the same band of white noise of 0.1 RMS. Every partial fits
/// the loop a whole number of times. `len` is a power of two.
fn noise_bands(len: usize, bands: [Range<usize>; 2], rng: &mut Rng) -> [Vec<f32>; 2] {
    let amp = 0.1 / (len as f32).sqrt();
    let mut z = vec![(0.0f32, 0.0f32); len];
    // One complex transform makes two real signals: the second one is multiplied by i.
    for (second, band) in bands.into_iter().enumerate() {
        for k in band {
            let (sin, cos) = (std::f32::consts::TAU * rng.next_f32()).sin_cos();
            let (re, im) = (amp * cos, amp * sin);
            let [up, down] = if second == 0 {
                [(re, im), (re, -im)]
            } else {
                [(-im, re), (im, re)]
            };
            z[k].0 += up.0;
            z[k].1 += up.1;
            z[len - k].0 += down.0;
            z[len - k].1 += down.1;
        }
    }
    inverse_fft(&mut z);
    [
        z.iter().map(|c| c.0).collect(),
        z.iter().map(|c| c.1).collect(),
    ]
}

/// Inverse Fourier transform without scaling. The length is a power of two.
fn inverse_fft(z: &mut [(f32, f32)]) {
    let n = z.len();
    assert!(n.is_power_of_two() && n > 1);
    let shift = usize::BITS - n.ilog2();
    for i in 0..n {
        let j = i.reverse_bits() >> shift;
        if i < j {
            z.swap(i, j);
        }
    }
    let twiddles: Vec<(f32, f32)> = (0..n / 2)
        .map(|k| {
            let (sin, cos) = (TAU * k as f64 / n as f64).sin_cos();
            (cos as f32, sin as f32)
        })
        .collect();
    let mut half = 1;
    while half < n {
        let stride = n / (2 * half);
        for block in z.chunks_exact_mut(2 * half) {
            let (low, high) = block.split_at_mut(half);
            for (k, (a, b)) in low.iter_mut().zip(high).enumerate() {
                let (wr, wi) = twiddles[k * stride];
                let t = (b.0 * wr - b.1 * wi, b.0 * wi + b.1 * wr);
                *b = (a.0 - t.0, a.1 - t.1);
                *a = (a.0 + t.0, a.1 + t.1);
            }
        }
        half *= 2;
    }
}

/// Pitch of Omnibus Loop 8's tones in cycles per loop. Most of them belong to two harmonic series.
#[rustfmt::skip]
const OMNIBUS_8_TONES: [u16; 46] = [
    1218, 1241, 1846, 1986, 2435, 2470, 2586, 2644, 2950, 3010, 3063, 3148, 3505, 3576, 3654, 3777,
    3882, 4019, 4124, 4283, 4685, 4752, 4863, 4942, 5057, 5278, 5875, 6039, 6163, 6253, 7266, 7879,
    8003, 8808, 9338, 9493, 10488, 11756, 12463, 13078, 14698, 15598, 17602, 18312, 18633, 20555,
];

/// Omnibus Loop 8. Its sample header in the K5000S/R system file gives 256 pages and root C4. It
/// is kept at half that rate: nothing was heard above 9.3 kHz at E4.
fn omnibus_8() -> Vec<f32> {
    LoopLevels {
        data: include_bytes!("cc0_levels/omnibus_8.levels"),
        steps: 288,
        hiss_from: 60.0 * 2.359,
        tones: &OMNIBUS_8_TONES,
    }
    .render(128 * SAMPLE_PAGE, &mut seeded(39_463))
}

/// Pitch of Omnibus Loop 4's struck tones in cycles per loop.
#[rustfmt::skip]
const OMNIBUS_4_TONES: [u16; 86] = [
    755, 778, 781, 856, 864, 889, 949, 1000, 1008, 1118, 1173, 1201, 1271, 1297, 1336, 1359, 1415,
    1448, 1491, 1529, 1572, 1616, 1660, 1705, 1708, 1746, 1755, 1819, 1822, 2044, 2409, 2649, 2890,
    2960, 3072, 3184, 3329, 3467, 3508, 3564, 3720, 3869, 3944, 3973, 4081, 4089, 4562, 4647, 4759,
    4856, 4956, 5027, 5303, 5552, 5586, 5791, 5895, 5968, 6383, 6448, 6621, 6655, 6800, 6871, 7003,
    7168, 7317, 7660, 8293, 9261, 9395, 9966, 10311, 10345, 10900, 11034, 11276, 11365, 11443,
    12043, 12518, 12866, 13704, 13871, 14032, 14322,
];

/// The three pulses that open Omnibus Loop 4: start and end as parts of the loop, and the levels of
/// the harmonics in dB below full scale.
const OMNIBUS_4_PULSES: [(Range<f32>, [i8; 7]); 3] = [
    (0.00226..0.01373, [-32, -22, -50, -42, -54, -62, -69]),
    (0.01464..0.02611, [-32, -21, -51, -65, -68, -78, -69]),
    (0.02701..0.03840, [-29, -26, -45, -55, -62, -59, -85]),
];

/// Fundamental of those pulses in cycles per loop.
const OMNIBUS_4_PULSE_PITCH: f64 = 1024.6;

/// Omnibus Loop 4: 256 pages and root 58.76 in the K5000S/R system file. It is a sequence of 64
/// steps: three pulses, then struck tones. Steps 42 to 64 are never reached in the recording and
/// hold only its quiet background.
fn omnibus_4() -> Vec<f32> {
    let len = 256 * SAMPLE_PAGE;
    let mut out = LoopLevels {
        data: include_bytes!("cc0_levels/omnibus_4.levels"),
        steps: 256,
        hiss_from: 60.0 * 5.534,
        tones: &OMNIBUS_4_TONES,
    }
    .render(len, &mut seeded(32_459));
    // Sharper edges make the resonant filter of Gruppen ring, which it does not in the recording.
    const LEAD: f32 = 0.00054;
    const RISE: f32 = 0.00253;
    const FALL: f32 = 0.00217;
    for (time, harmonics) in &OMNIBUS_4_PULSES {
        let (start, end) = (time.start - LEAD, time.end + LEAD);
        let from = (start * len as f32) as usize;
        let mut pulse = vec![0.0; (end * len as f32) as usize - from];
        for (h, &level) in (1u8..).zip(harmonics) {
            let omega = TAU * OMNIBUS_4_PULSE_PITCH * f64::from(h) / len as f64;
            let phase = 2.4 * f64::from(h).powi(2);
            add_sine(&mut pulse, gain(f32::from(level)), omega, phase);
        }
        let edge = |x: f32| 0.5 - 0.5 * (std::f32::consts::PI * x.clamp(0.0, 1.0)).cos();
        for (i, (o, p)) in out[from..].iter_mut().zip(pulse).enumerate() {
            let t = (from + i) as f32 / len as f32;
            *o += p * edge((t - start) / RISE) * edge((end - t) / FALL);
        }
    }
    out
}

/// Tambourine: 11 pages and root C5 in the K5000S/R system file, of which the last page loops on.
/// The emulator always loops a sample as a whole, so that page is repeated for 6 s at C4.
fn tambourine() -> Vec<f32> {
    const FIRST_HARMONIC: usize = 52;
    const HARMONICS: usize = 204;
    const BURST_PAGES: usize = 11;
    const BURST_STEPS: usize = 22;
    /// Samples per step of the burst's levels
    const STEP: f32 = 232.0;
    /// Lowest row of the burst's levels in cycles per burst
    const BURST_FROM: f32 = 2_400.0 * (BURST_PAGES * SAMPLE_PAGE) as f32 / 22_050.0;

    let levels: Vec<i8> = include_bytes!("cc0_levels/tambourine.levels")
        .iter()
        .map(|&b| b.cast_signed())
        .collect();
    let (steady, burst) = levels.split_at(HARMONICS);
    let mut rng = seeded(30_438);
    let mut page = vec![0.0; SAMPLE_PAGE];
    for (h, &level) in (FIRST_HARMONIC..).zip(steady) {
        let omega = TAU * h as f64 / SAMPLE_PAGE as f64;
        let phase = TAU * f64::from(rng.next_f32());
        add_sine(&mut page, gain(f32::from(level)), omega, phase);
    }
    let mut out = page.repeat(256);
    let len = BURST_PAGES * SAMPLE_PAGE;
    for (row, levels) in burst.as_chunks::<BURST_STEPS>().0.iter().enumerate() {
        let edge = |k: f32| (BURST_FROM * ((k - 0.5) / HISS_PER_OCTAVE).exp2()).ceil() as usize;
        let mut band = vec![0.0; len];
        for k in edge(row as f32)..edge(row as f32 + 1.0).min(len / 2) {
            let phase = TAU * f64::from(rng.next_f32());
            add_sine(
                &mut band,
                0.2 / (len as f32).sqrt(),
                TAU * k as f64 / len as f64,
                phase,
            );
        }
        for (i, b) in band.iter_mut().enumerate() {
            *b *= ((len - i) as f32 / 300.0).min(1.0);
        }
        add_with_levels(&mut out[..len], &band, |i| {
            let pos = (i as f32 / STEP - 0.5).clamp(0.0, (BURST_STEPS - 1) as f32);
            let (step, frac) = (pos as usize, pos.fract());
            let [a, b] = [step, (step + 1).min(BURST_STEPS - 1)].map(|s| f32::from(levels[s]));
            a + (b - a) * frac
        });
    }
    out
}

/// Level of each partial of the Cave noise in dB below full scale, per twelfth of an octave from
/// 28 Hz up. Above the last one it goes on falling by 12 dB per octave, up to 10.8 kHz.
#[rustfmt::skip]
const CAVE_LEVELS: [i8; 75] = [
    -78, -78, -79, -82, -81, -81, -84, -80, -83, -77, -76, -75, -76, -77, -75, -79, -75, -73, -81,
    -80, -73, -71, -75, -76, -73, -73, -69, -65, -70, -67, -65, -70, -65, -69, -70, -75, -74, -73,
    -72, -71, -70, -69, -68, -72, -72, -73, -73, -73, -70, -73, -71, -68, -65, -66, -65, -61, -55,
    -51, -53, -54, -53, -50, -49, -43, -48, -50, -48, -45, -51, -55, -56, -57, -58, -59, -60,
];

/// Cave noise: a static noise with a strong band around 1 to 1.4 kHz at C4.
fn cave_noise() -> Vec<f32> {
    const LEN: usize = 15_200;
    const TOP_HZ: f64 = 10_800.0;
    let mut rng = seeded(5_359);
    let mut out = vec![0.0; LEN];
    for k in 1.. {
        let hz = f64::from(k) * 44_100.0 / LEN as f64;
        if hz > TOP_HZ {
            break;
        }
        let pos = (hz / 28.0).log2() as f32 * 12.0;
        if pos < 0.0 {
            continue;
        }
        let last = CAVE_LEVELS.len() - 1;
        let level = f32::from(CAVE_LEVELS[(pos as usize).min(last)]) - (pos - last as f32).max(0.0);
        let phase = TAU * f64::from(rng.next_f32());
        add_sine(
            &mut out,
            gain(level),
            TAU * f64::from(k) / LEN as f64,
            phase,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_loops_are_seamless_and_below_full_scale() {
        for (idx, pages) in [(OMNIBUS_4, 256), (OMNIBUS_8, 128), (TAMBOURINE, 256)] {
            let wave = measured_loop(idx).unwrap();
            assert_eq!(wave.len(), pages * SAMPLE_PAGE);
            let peak = wave.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!((1_000..32_767).contains(&peak), "#{idx}: {peak}");
            let steepest = wave.windows(2).map(|w| w[0].abs_diff(w[1])).max().unwrap();
            assert!(wave[0].abs_diff(wave[wave.len() - 1]) <= steepest);
        }
        assert!(measured_loop(OMNIBUS_4 + 1).is_none());
    }

    #[test]
    fn noise_bands_have_the_level_of_white_noise() {
        let len = 4_096;
        let [low, high] = noise_bands(len, [100..200, 1_000..1_400], &mut Rng::new(1));
        for (band, partials) in [(low, 100.0), (high, 400.0)] {
            let power = band.iter().map(|x| x * x).sum::<f32>() / len as f32;
            let expected = 0.01 * partials / (len / 2) as f32;
            assert!((power / expected - 1.0).abs() < 0.01, "{power} {expected}");
        }
    }

    #[test]
    fn struck_tones_start_at_once_and_end() {
        // One tone, silent for the first and last quarter
        static ROW: [u8; 4] = [0x80, 0, 0, 0x80];
        let levels = LoopLevels {
            data: &ROW,
            steps: 4,
            hiss_from: 1.0,
            tones: &[200],
        };
        let out = levels.render(8_192, &mut Rng::new(1));
        let peak = |r: Range<usize>| out[r].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert_eq!(peak(0..2_000), 0.0);
        assert!(peak(2_100..2_200) > 0.95);
        assert_eq!(peak(6_200..8_192), 0.0);
    }
}
