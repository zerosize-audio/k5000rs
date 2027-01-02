//! Sockets on the emulated chips, for modulation from outside (XMOD).
//!
//! A cable adds to a value after a chip has read it from its registers. What only the OS can use, such as an envelope
//! time, it reads from Work RAM when a note starts: [`Patchbay::lend`] puts the moved value there for the time of one
//! CPU batch and [`Patchbay::take_back`] brings the old one back. The OS itself runs unmodified.
//!
//! Without cables nothing of this runs, and [`K5000Synth::render_block`] is what it was.
//!
//! [`K5000Synth::render_block`]: crate::synth::K5000Synth::render_block

use crate::fx::{ACTIVE_PATCH_RAM_OFFSET, FX_BUSES};
use crate::synth::{AdditiveVoice, NUM_VOICES};

/// Sources of a Single patch.
pub const SOURCES: usize = 6;
/// Bytes of one source in the edit buffer.
pub const SOURCE_BYTES: usize = 86;
/// First source in the edit buffer (Work RAM).
const SOURCE_BLOCKS: usize = 0x5_250E;
pub const EFX_SLOTS: usize = 4;
pub const EQ_BANDS: usize = 7;

/// What can be moved in the voices of a source while they sound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Socket {
    /// Semitones.
    Pitch,
    /// Ratio of the voice's own frequency, through zero.
    Fm,
    /// Octaves.
    Cutoff,
    /// 1 for the whole range.
    Resonance,
    /// Factor on the volume, less one.
    Level,
    /// Factor on the signal ahead of the filter, less one.
    Am,
    /// 1 from one side to the other.
    Pan,
    /// Bands of the formant filter, which are semitones.
    Formant,
    /// Depth of the formant envelope or LFO, 1 for its whole range.
    FormantDepth,
    /// Octaves on the speed of the formant envelope or LFO.
    FormantSpeed,
    /// 1 raises the harmonics by 6 dB per octave.
    Tilt,
    /// Factor on the harmonics 2, 4, 6 and so on, less one.
    Even,
    /// Factor on the harmonics 1, 3, 5 and so on, less one.
    Odd,
    /// Octaves on the speed of the harmonics' envelopes.
    HarmonicSpeed,
    /// Octaves.
    LfoSpeed,
    /// Semitones.
    Vibrato,
    /// Octaves.
    Growl,
    /// 1 for the whole range.
    Tremolo,
}

pub const SOCKETS: usize = 18;

/// Signal of one cable over a block.
#[derive(Clone, Default, Debug)]
pub struct Cable {
    pub plugged: bool,
    pub signal: Vec<f32>,
}

impl Cable {
    fn from(&self, frame: usize) -> Option<&[f32]> {
        if self.plugged {
            self.signal.get(frame..).filter(|s| !s.is_empty())
        } else {
            None
        }
    }
}

/// What the newest voice of a source does.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Signals {
    /// -1 to 1, which is 24 semitones.
    pub pitch_env: f32,
    /// 0 to 1.
    pub filter_env: f32,
    /// 0 to 1.
    pub amp_env: f32,
    /// -1 to 1.
    pub formant_env: f32,
    /// -1 to 1.
    pub lfo: f32,
}

/// Everything plugged in for one block, and what can be heard during it.
#[derive(Clone, Debug)]
pub struct Patchbay {
    pub sockets: [[Cable; SOURCES]; SOCKETS],
    /// Factor on each bus into the effects, less one.
    pub buses: [Cable; FX_BUSES],
    /// Wet level of the reverb, 1 for the whole range.
    pub reverb: Cable,
    /// Depth of each effect, 1 for the whole range.
    pub efx: [Cable; EFX_SLOTS],
    /// 1 for the whole range of 24 dB.
    pub eq: [Cable; EQ_BANDS],
    /// What is added to the bytes of each source when a note starts, 127 for the whole range.
    pub settings: [[f32; SOURCE_BYTES]; SOURCES],
    /// Whether any of the `settings` is not 0.
    pub lends: bool,
    /// Whether to record what each source plays.
    pub listen: bool,
    /// Each source after filter and volume, all its voices together.
    pub played: [Vec<f32>; SOURCES],
    /// The source that each voice plays.
    sources: [Option<u8>; NUM_VOICES],
    /// Effect settings as the OS has them.
    fx: [u8; 40],
    lent: Vec<Lent>,
}

/// A byte of Work RAM that has another value for a while.
#[derive(Clone, Copy, Debug)]
struct Lent {
    at: usize,
    old: u8,
    new: u8,
}

impl Default for Patchbay {
    fn default() -> Self {
        Self {
            sockets: Default::default(),
            buses: Default::default(),
            reverb: Cable::default(),
            efx: Default::default(),
            eq: Default::default(),
            settings: [[0.0; SOURCE_BYTES]; SOURCES],
            lends: false,
            listen: false,
            played: Default::default(),
            sources: [None; NUM_VOICES],
            fx: [0; 40],
            lent: Vec::new(),
        }
    }
}

impl Patchbay {
    fn cables(&mut self) -> impl Iterator<Item = &mut Cable> {
        self.sockets
            .iter_mut()
            .flatten()
            .chain(&mut self.buses)
            .chain([&mut self.reverb])
            .chain(&mut self.efx)
            .chain(&mut self.eq)
    }

    /// Makes room for blocks of `frames`, so that nothing allocates later.
    pub fn reserve(&mut self, frames: usize) {
        for cable in self.cables() {
            cable.signal.resize(frames, 0.0);
        }
        for played in &mut self.played {
            played.resize(frames, 0.0);
        }
        self.lent.reserve(SOURCES * SOURCE_BYTES);
    }

    pub fn unplug(&mut self) {
        for cable in self.cables() {
            cable.plugged = false;
        }
        self.settings = [[0.0; SOURCE_BYTES]; SOURCES];
        self.lends = false;
    }

    pub fn cable(&mut self, socket: Socket, source: usize) -> &mut Cable {
        &mut self.sockets[socket as usize][source]
    }

    /// Adds the `settings` to what the OS reads when a note starts.
    pub fn lend(&mut self, work_ram: &mut [u8]) {
        self.take_back(work_ram);
        for (source, settings) in self.settings.iter().enumerate() {
            for (i, by) in settings.iter().enumerate() {
                let at = SOURCE_BLOCKS + source * SOURCE_BYTES + i;
                let Some(byte) = work_ram.get_mut(at) else {
                    return;
                };
                let old = *byte;
                // 0 is no value of a setting that is centred at 64, and nobody can tell 0 from 1 in a time.
                let lowest = old.min(1);
                let new = (f32::from(old) + by).round().clamp(0.0, 127.0) as u8;
                let new = new.max(lowest);
                if new != old {
                    *byte = new;
                    self.lent.push(Lent { at, old, new });
                }
            }
        }
    }

    /// Brings back what [`lend`](Self::lend) has changed, unless the OS has written something else since.
    pub fn take_back(&mut self, work_ram: &mut [u8]) {
        for Lent { at, old, new } in self.lent.drain(..) {
            if work_ram[at] == new {
                work_ram[at] = old;
            }
        }
    }

    /// Looks up which source each voice plays. Once after every CPU batch.
    pub fn follow(&mut self, work_ram: &[u8], voices: &[AdditiveVoice]) {
        for (v, (source, voice)) in self.sources.iter_mut().zip(voices).enumerate() {
            if !voice.active {
                *source = None;
            } else if voice.gate || source.is_none() {
                // While a voice that is taken over fades out, its record is already the next note's.
                *source = record(work_ram, v)
                    .map(|r| r[0])
                    .filter(|s| usize::from(*s) < SOURCES);
            }
        }
        if let Some(fx) = work_ram
            .get(ACTIVE_PATCH_RAM_OFFSET..)
            .and_then(|m| m.first_chunk())
        {
            self.fx = *fx;
        }
    }

    /// The source that voice `v` plays.
    #[must_use]
    pub fn source(&self, v: usize) -> Option<usize> {
        self.sources[v].map(usize::from)
    }

    /// What the newest voice of each source does now.
    #[must_use]
    pub fn signals(&self, work_ram: &[u8], voices: &[AdditiveVoice]) -> [Signals; SOURCES] {
        let mut newest: [Option<usize>; SOURCES] = [None; SOURCES];
        for (v, voice) in voices.iter().enumerate() {
            let Some(s) = self.source(v).filter(|_| voice.active) else {
                continue;
            };
            let key = |v: usize| (voices[v].gate, std::cmp::Reverse(voices[v].age_samples));
            if newest[s].is_none_or(|best| key(v) > key(best)) {
                newest[s] = Some(v);
            }
        }
        newest.map(|v| v.map_or_else(Signals::default, |v| signals(work_ram, v, &voices[v])))
    }

    /// What moves in voice `v` from `frame` on.
    pub(crate) fn moves(&self, v: usize, frame: usize) -> Moves<'_> {
        let mut moves = Moves::default();
        if let Some(s) = self.source(v) {
            for (to, cables) in moves.0.iter_mut().zip(&self.sockets) {
                *to = cables[s].from(frame);
            }
        }
        moves
    }

    /// Records what voice `v` plays from `frame` on.
    pub(crate) fn hear(&mut self, v: usize, frame: usize, sound: &[f32]) {
        if let Some(s) = self.source(v) {
            for (to, x) in self.played[s].iter_mut().skip(frame).zip(sound) {
                *to += x;
            }
        }
    }

    /// What moves in the effects at `frame`.
    pub(crate) fn effects(&self, frame: usize) -> FxMoves {
        let at = |cable: &Cable| cable.from(frame).map(|s| s[0]);
        FxMoves {
            reverb: at(&self.reverb),
            efx: std::array::from_fn(|i| at(&self.efx[i])),
            eq: std::array::from_fn(|i| at(&self.eq[i])),
            settings: self.fx,
        }
    }

    /// The factor on bus `n` at `frame`.
    #[inline]
    pub(crate) fn bus(&self, n: usize, frame: usize) -> f32 {
        self.buses[n].from(frame).map_or(1.0, |s| factor(s[0]))
    }
}

/// What a cable makes of a level. It can silence or double it.
pub(crate) fn factor(x: f32) -> f32 {
    (1.0 + x).clamp(0.0, 2.0)
}

/// What moves in one voice during a chunk, by [`Socket`].
#[derive(Clone, Copy, Default)]
pub(crate) struct Moves<'a>([Option<&'a [f32]>; SOCKETS]);

impl Moves<'_> {
    #[inline]
    pub(crate) fn at(&self, socket: Socket, i: usize) -> Option<f32> {
        self.0[socket as usize].and_then(|s| s.get(i)).copied()
    }

    /// Whether a cable ends at any of these.
    pub(crate) fn any(&self, sockets: &[Socket]) -> bool {
        sockets.iter().any(|s| self.0[*s as usize].is_some())
    }

    /// 0 without a cable.
    #[inline]
    pub(crate) fn add(&self, socket: Socket, i: usize) -> f32 {
        self.at(socket, i).unwrap_or(0.0)
    }
}

/// What moves in the effects during a chunk.
#[derive(Clone, Copy)]
pub(crate) struct FxMoves {
    pub reverb: Option<f32>,
    pub efx: [Option<f32>; EFX_SLOTS],
    pub eq: [Option<f32>; EQ_BANDS],
    /// The effect section of the patch, from Work RAM.
    pub settings: [u8; 40],
}

impl FxMoves {
    pub(crate) fn any(&self) -> bool {
        self.reverb.is_some() || self.efx.iter().chain(&self.eq).any(Option::is_some)
    }
}

// ---- the OS's voices ----------------------------------------------------------

/// One record for each voice of the two chips, in their order. Byte 0 is the source that the voice plays.
const RECORDS: usize = 0x4_A4B4;
const RECORD: usize = 260;
/// Pitch of the note, in 1/256 semitones, without the pitch envelope and with it.
const NOTE_PITCH: usize = 0x32;
const MOVED_PITCH: usize = 0x46;

/// Where the OS has its voice and key handling in Flash, and the FNV-1a checksum of it in OS v4.03. Another version may
/// keep its voices in another way, so nothing is moved or read in it.
const CODE: std::ops::Range<usize> = 0x1_0000..0x7_8000;
const CODE_SUM: u64 = 0xE08E_53C9_A37C_4A5A;

fn record(work_ram: &[u8], voice: usize) -> Option<&[u8; RECORD]> {
    work_ram.get(RECORDS + voice * RECORD..)?.first_chunk()
}

fn signals(work_ram: &[u8], v: usize, voice: &AdditiveVoice) -> Signals {
    let pitch_env = record(work_ram, v).map_or(0.0, |r| {
        let word = |at: usize| f32::from(u16::from_be_bytes([r[at], r[at + 1]]));
        (word(MOVED_PITCH) - word(NOTE_PITCH)) / (256.0 * 24.0)
    });
    Signals {
        pitch_env: pitch_env.clamp(-1.0, 1.0),
        filter_env: voice.dcf_code / 255.0,
        amp_env: (voice.dca_gain * voice.attack_gain).clamp(0.0, 1.0),
        formant_env: if voice.is_additive {
            (voice.ff_env_val * voice.ff_mod_depth).clamp(-1.0, 1.0)
        } else {
            0.0
        },
        lfo: voice.lfo_value,
    }
}

/// Whether this is the OS whose voices are known.
#[must_use]
pub fn knows(flash: &[u8]) -> bool {
    checksum(flash) == Some(CODE_SUM)
}

fn checksum(flash: &[u8]) -> Option<u64> {
    Some(
        flash
            .get(CODE)?
            .iter()
            .fold(0xCBF2_9CE4_8422_2325, |sum, byte| {
                (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01B3)
            }),
    )
}
