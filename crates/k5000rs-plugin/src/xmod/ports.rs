//! Everything that the synth shares, and why it does not share the rest.
//!
//! The ports come from tables of the patch's bytes, so that none can be left out. Projects store the ids, so they never
//! change. `ids.txt` lists them.

use std::sync::LazyLock;

use k5000_rs::fx::FX_BUSES;
use k5000_rs::patchbay::{Socket, EFX_SLOTS, EQ_BANDS, SOURCES};
use nih_plug::prelude::Params;
use zerosize_xmod::{DestInfo, Fold, PortId, Ports, Rate, Scope, Share, SourceInfo, Unit};

use crate::params::K5000Params;
use crate::patch::{add_idx, src_idx, GEQ_BAND_LABELS};

/// What the others hear, by its place in [`TAPS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Source(usize);

/// What the others can move, by its place in [`DESTS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dest(usize);

/// Gives a port type every number from 0 to its count.
macro_rules! numbered {
    ($port:ident, $count:expr) => {
        impl Ports for $port {
            const ALL: &'static [Self] = &{
                let mut all = [Self(0); $count];
                let mut i = 0;
                while i < all.len() {
                    all[i] = Self(i);
                    i += 1;
                }
                all
            };

            fn index(self) -> usize {
                self.0
            }
        }
    };
}

numbered!(Source, SOURCES * VOICE_TAPS.len() + PLAYING.len());
numbered!(Dest, DEST_COUNT);

const DEST_COUNT: usize = (SOURCES + 1) * (SOCKETS.len() + SETTINGS.len())
    + SOURCES * (KEPT_BYTES.len() + KIT.len())
    + FX_BUSES
    + 1
    + EFX_SLOTS
    + EQ_BANDS
    + KEPT_FX.len()
    + COMMON.len()
    + HOST_PARAMS.len();

/// What a source port is connected to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tap {
    Voice(Signal, usize),
    Controller(Controller),
}

/// A signal of one source of the patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Signal {
    PitchEnv,
    FilterEnv,
    AmpEnv,
    FormantEnv,
    Lfo,
    Out,
}

/// What somebody plays with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Controller {
    Wheel,
    Bend,
    Pressure,
    Expression,
    Sustain,
}

/// Where a destination's offset goes. Without a source it goes to all six.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    Voice(Socket, Option<usize>),
    /// A byte of a source that the OS reads when a note starts, or a controller moves.
    Setting(usize, Option<usize>),
    Bus(usize),
    Reverb,
    Efx(usize),
    Eq(usize),
    /// Not shared.
    Nowhere,
}

// ---- sources ------------------------------------------------------------------

const VOICE_TAPS: [(Signal, &str, &str, bool); 6] = [
    (Signal::PitchEnv, "pitch_env", "PITCH ENV", true),
    (Signal::FilterEnv, "filter_env", "FILTER ENV", false),
    (Signal::AmpEnv, "amp_env", "AMP ENV", false),
    (Signal::FormantEnv, "formant_env", "FORMANT ENV", true),
    (Signal::Lfo, "lfo", "LFO", true),
    (Signal::Out, "out", "OUT", true),
];

const PLAYING: [(Controller, &str, &str); 5] = [
    (Controller::Wheel, "wheel", "MOD WHEEL"),
    (Controller::Bend, "bend", "PITCH BEND"),
    (Controller::Pressure, "pressure", "PRESSURE"),
    (Controller::Expression, "expression", "EXPRESSION"),
    (Controller::Sustain, "sustain", "SUSTAIN"),
];

/// Most of the OS's envelopes move on its timer, every 2 ms.
const TICK_MS: f32 = 2.0;

static TAPS: LazyLock<Vec<(Tap, SourceInfo)>> = LazyLock::new(|| {
    let voices = (0..SOURCES).flat_map(|s| {
        VOICE_TAPS.map(|(signal, id, name, bipolar)| {
            let audio = signal == Signal::Out;
            let info = SourceInfo {
                id: PortId(keep(format!("s{}.{id}", s + 1))),
                group: keep(source_group(Some(s))),
                name,
                rate: if audio { Rate::Audio } else { Rate::Control },
                scope: Scope::Voice,
                fold: if audio { Fold::Sum } else { Fold::Newest },
                glide_ms: if audio { 0.0 } else { TICK_MS },
                bipolar,
            };
            (Tap::Voice(signal, s), info)
        })
    });
    let playing = PLAYING.map(|(controller, id, name)| {
        let info = SourceInfo {
            id: PortId(id),
            group: "PLAYING",
            name,
            rate: Rate::Control,
            scope: Scope::Global,
            fold: Fold::Newest,
            glide_ms: 5.0,
            bipolar: controller == Controller::Bend,
        };
        (Tap::Controller(controller), info)
    });
    voices.chain(playing).collect()
});

pub(super) fn tap(source: Source) -> Tap {
    TAPS[source.0].0
}

pub(super) fn source(source: Source) -> Share<SourceInfo> {
    Share::Shared(TAPS[source.0].1)
}

// ---- destinations -------------------------------------------------------------

/// What moves while a note sounds: id, name, rate, unit and depth.
#[rustfmt::skip]
const SOCKETS: [(Socket, &str, &str, Rate, Unit, f32); 18] = [
    (Socket::Cutoff, "cutoff", "CUTOFF", Rate::Audio, Unit::Octaves, 10.0),
    (Socket::Resonance, "resonance", "RESONANCE", Rate::Audio, Unit::Normalized, 1.0),
    (Socket::Pitch, "pitch", "PITCH", Rate::Audio, Unit::Semitones, 60.0),
    (Socket::Fm, "fm", "FM", Rate::Audio, Unit::LinearFm, 8.0),
    (Socket::Level, "level", "LEVEL", Rate::Audio, Unit::Gain, 1.0),
    (Socket::Am, "am", "AM", Rate::Audio, Unit::Gain, 1.0),
    (Socket::Pan, "pan", "PAN", Rate::Audio, Unit::Normalized, 1.0),
    (Socket::Formant, "formant", "FORMANT", Rate::Control, Unit::Semitones, 60.0),
    (Socket::FormantDepth, "formant_depth", "FORMANT DEPTH", Rate::Control, Unit::Normalized, 1.0),
    (Socket::FormantSpeed, "formant_rate", "FORMANT SPEED", Rate::Control, Unit::Octaves, 4.0),
    (Socket::Tilt, "tilt", "TILT", Rate::Control, Unit::Normalized, 1.0),
    (Socket::Even, "even", "EVEN HARMONICS", Rate::Control, Unit::Gain, 1.0),
    (Socket::Odd, "odd", "ODD HARMONICS", Rate::Control, Unit::Gain, 1.0),
    (Socket::HarmonicSpeed, "harmonic_rate", "HARMONIC ENV SPEED", Rate::Control, Unit::Octaves, 4.0),
    (Socket::LfoSpeed, "lfo_rate", "LFO SPEED", Rate::Control, Unit::Octaves, 4.0),
    (Socket::Vibrato, "vibrato", "VIBRATO", Rate::Control, Unit::Semitones, 12.0),
    (Socket::Growl, "growl", "GROWL", Rate::Control, Unit::Octaves, 4.0),
    (Socket::Tremolo, "tremolo", "TREMOLO", Rate::Control, Unit::Normalized, 1.0),
];

/// Tilt of 1 is 12 dB per octave.
pub(super) const TILT: f32 = 2.0;

/// The bytes of a source that the OS reads when a note starts. The depths of the controllers it reads when one of them
/// moves.
const SETTINGS: [(usize, &str, &str); 25] = [
    (src_idx::KEY_ON_DELAY, "key_on_delay", "KEY ON DELAY"),
    (
        src_idx::PITCH_ATK_TIME,
        "pitch_attack_time",
        "PITCH ENV ATTACK",
    ),
    (
        src_idx::PITCH_DEC_TIME,
        "pitch_decay_time",
        "PITCH ENV DECAY",
    ),
    (src_idx::DCF_ENV_DEPTH, "dcf_env_depth", "FILTER ENV DEPTH"),
    (
        src_idx::DCF_ATK_TIME,
        "dcf_attack_time",
        "FILTER ENV ATTACK",
    ),
    (
        src_idx::DCF_D1_TIME,
        "dcf_decay1_time",
        "FILTER ENV DECAY 1",
    ),
    (
        src_idx::DCF_D1_LVL,
        "dcf_decay1_level",
        "FILTER ENV LEVEL 1",
    ),
    (
        src_idx::DCF_REL_TIME,
        "dcf_release_time",
        "FILTER ENV RELEASE",
    ),
    (src_idx::DCA_ATK_TIME, "dca_attack_time", "AMP ENV ATTACK"),
    (src_idx::DCA_D1_TIME, "dca_decay1_time", "AMP ENV DECAY 1"),
    (src_idx::DCA_D1_LVL, "dca_decay1_level", "AMP ENV LEVEL 1"),
    (src_idx::DCA_D2_TIME, "dca_decay2_time", "AMP ENV DECAY 2"),
    (src_idx::DCA_D2_LVL, "dca_decay2_level", "AMP ENV LEVEL 2"),
    (src_idx::DCA_REL_TIME, "dca_release_time", "AMP ENV RELEASE"),
    (src_idx::LFO_DELAY, "lfo_delay", "LFO DELAY"),
    (src_idx::LFO_FADE_IN, "lfo_fade_in", "LFO FADE IN"),
    (src_idx::LFO_FADE_SPEED, "lfo_fade_speed", "LFO FADE SPEED"),
    (src_idx::PRESS_DEP1, "pressure_depth1", "PRESSURE DEPTH 1"),
    (src_idx::PRESS_DEP2, "pressure_depth2", "PRESSURE DEPTH 2"),
    (src_idx::WHEEL_DEP1, "wheel_depth1", "WHEEL DEPTH 1"),
    (src_idx::WHEEL_DEP2, "wheel_depth2", "WHEEL DEPTH 2"),
    (
        src_idx::EXPR_DEP1,
        "expression_depth1",
        "EXPRESSION DEPTH 1",
    ),
    (
        src_idx::EXPR_DEP2,
        "expression_depth2",
        "EXPRESSION DEPTH 2",
    ),
    (src_idx::ASSIGN1_DEP, "assign1_depth", "ASSIGN 1 DEPTH"),
    (src_idx::ASSIGN2_DEP, "assign2_depth", "ASSIGN 2 DEPTH"),
];

const MOVED: &str = "another port moves the same thing, and does so while notes sound";
const CHOICE: &str = "a choice, with nothing in between";
const PREPARED: &str =
    "the OS works out what it plays from it when the setting is changed, and not when it plays";
const NOTES: &str = "it decides which notes play and when, not how they sound";
const HARMONICS: &str = "TILT, EVEN HARMONICS and ODD HARMONICS move the 64 levels together";
const BANDS: &str = "FORMANT moves all 128 bands of the filter together";
const ENVELOPES: &str =
    "HARMONIC ENV SPEED and the ports of the harmonics move the 64 envelopes together";
const EFFECT: &str =
    "the OS works out coefficients from it for each effect; EFX DEPTH and the levels move the effects";
const SWITCHED: &str = "it chooses what the effect controllers do, and the effects are ports";
const HOST: &str = "it works on the host's thread, behind the synth, where no routes arrive";
const MACRO: &str = "it moves other things, and every synth's macros are sources already";

/// The other bytes of a source, and why they are no ports.
const KEPT_BYTES: [(usize, &str, &str); 61] = [
    (src_idx::ZONE_LO, "zone_low", NOTES),
    (src_idx::ZONE_HI, "zone_high", NOTES),
    (src_idx::VELO_SW_CURVE, "velocity_switch", NOTES),
    (src_idx::ZONE_PATH, "effect_path", CHOICE),
    (src_idx::VOLUME, "volume", MOVED),
    (src_idx::BENDER_PITCH, "bender_pitch", MOVED),
    (src_idx::BENDER_CUTOFF, "bender_cutoff", MOVED),
    (src_idx::PRESS_DST1, "pressure_dest1", CHOICE),
    (src_idx::PRESS_DST2, "pressure_dest2", CHOICE),
    (src_idx::WHEEL_DST1, "wheel_dest1", CHOICE),
    (src_idx::WHEEL_DST2, "wheel_dest2", CHOICE),
    (src_idx::EXPR_DST1, "expression_dest1", CHOICE),
    (src_idx::EXPR_DST2, "expression_dest2", CHOICE),
    (src_idx::ASSIGN1_SRC, "assign1_source", CHOICE),
    (src_idx::ASSIGN1_DST, "assign1_dest", CHOICE),
    (src_idx::ASSIGN2_SRC, "assign2_source", CHOICE),
    (src_idx::ASSIGN2_DST, "assign2_dest", CHOICE),
    (src_idx::PAN_TYPE, "pan_type", CHOICE),
    (src_idx::PAN_VALUE, "panpot", MOVED),
    (src_idx::WAVE_MSB, "wave_high", CHOICE),
    (src_idx::WAVE_LSB, "wave_low", CHOICE),
    (src_idx::DCO_COARSE, "coarse", MOVED),
    (src_idx::DCO_FINE, "fine", MOVED),
    (src_idx::DCO_FIXED_KEY, "fixed_key", MOVED),
    (src_idx::DCO_KS_PITCH, "pitch_keyscale", MOVED),
    (src_idx::PITCH_START, "pitch_start_level", PREPARED),
    (src_idx::PITCH_ATK_LVL, "pitch_attack_level", PREPARED),
    (src_idx::PITCH_VELO_TIME, "pitch_velocity_time", PREPARED),
    (src_idx::PITCH_VELO_LVL, "pitch_velocity_level", PREPARED),
    (src_idx::DCF_ENABLE, "dcf_switch", CHOICE),
    (src_idx::DCF_MODE, "dcf_mode", CHOICE),
    (src_idx::DCF_VELO_CURVE, "dcf_velocity_curve", CHOICE),
    (src_idx::DCF_RESONANCE, "dcf_resonance", MOVED),
    (src_idx::DCF_LEVEL, "dcf_level", MOVED),
    (src_idx::DCF_CUTOFF, "dcf_cutoff", MOVED),
    (src_idx::DCF_KS_DEPTH, "dcf_keyscale", PREPARED),
    (src_idx::DCF_VELO_DEPTH, "dcf_velocity", PREPARED),
    (src_idx::DCF_D2_TIME, "dcf_decay2_time", PREPARED),
    (src_idx::DCF_D2_LVL, "dcf_decay2_level", PREPARED),
    (src_idx::DCF_KS_ATK, "dcf_keyscale_attack", PREPARED),
    (src_idx::DCF_KS_D1, "dcf_keyscale_decay", PREPARED),
    (src_idx::DCF_VELO_LVL, "dcf_velocity_env", PREPARED),
    (src_idx::DCF_VELO_ATK, "dcf_velocity_attack", PREPARED),
    (src_idx::DCF_VELO_D1, "dcf_velocity_decay", PREPARED),
    (src_idx::DCA_VELO_CURVE, "dca_velocity_curve", CHOICE),
    (src_idx::DCA_KS_LVL, "dca_keyscale_level", PREPARED),
    (src_idx::DCA_KS_ATK, "dca_keyscale_attack", PREPARED),
    (src_idx::DCA_KS_D1, "dca_keyscale_decay", PREPARED),
    (src_idx::DCA_KS_REL, "dca_keyscale_release", PREPARED),
    (src_idx::DCA_VELO_LVL, "dca_velocity_level", PREPARED),
    (src_idx::DCA_VELO_ATK, "dca_velocity_attack", PREPARED),
    (src_idx::DCA_VELO_D1, "dca_velocity_decay", PREPARED),
    (src_idx::DCA_VELO_REL, "dca_velocity_release", PREPARED),
    (src_idx::LFO_WAVE, "lfo_wave", CHOICE),
    (src_idx::LFO_SPEED, "lfo_speed", MOVED),
    (src_idx::LFO_PITCH_DEP, "lfo_pitch_depth", MOVED),
    (src_idx::LFO_PITCH_KS, "lfo_pitch_keyscale", PREPARED),
    (src_idx::LFO_DCF_DEP, "lfo_dcf_depth", MOVED),
    (src_idx::LFO_DCF_KS, "lfo_dcf_keyscale", PREPARED),
    (src_idx::LFO_DCA_DEP, "lfo_dca_depth", MOVED),
    (src_idx::LFO_DCA_KS, "lfo_dca_keyscale", PREPARED),
];

/// A source's additive kit.
const KIT: [(Option<usize>, &str, &str); 32] = [
    (Some(add_idx::MORF_FLAG), "morph", CHOICE),
    (Some(add_idx::HARM_TOTAL_GAIN), "harmonic_gain", MOVED),
    (Some(add_idx::HARM_GROUP), "harmonic_group", CHOICE),
    (Some(add_idx::HARM_KS_GAIN), "harmonic_keyscale", PREPARED),
    (
        Some(add_idx::HARM_VELO_CURVE),
        "harmonic_velocity_curve",
        CHOICE,
    ),
    (
        Some(add_idx::HARM_VELO_DEPTH),
        "harmonic_velocity",
        PREPARED,
    ),
    (Some(add_idx::MORF_TIME1), "morph_time1", MOVED),
    (Some(add_idx::MORF_TIME2), "morph_time2", MOVED),
    (Some(add_idx::MORF_TIME3), "morph_time3", MOVED),
    (Some(add_idx::MORF_TIME4), "morph_time4", MOVED),
    (Some(add_idx::MORF_LOOP), "morph_loop", CHOICE),
    (Some(add_idx::FF_BIAS), "formant_bias", MOVED),
    (Some(add_idx::FF_ENV_LFO_SEL), "formant_mode", CHOICE),
    (Some(add_idx::FF_ENV_DEPTH), "formant_env_depth", MOVED),
    (Some(add_idx::FF_ATK_RATE), "formant_attack_rate", MOVED),
    (Some(add_idx::FF_ATK_LVL), "formant_attack_level", MOVED),
    (Some(add_idx::FF_D1_RATE), "formant_decay1_rate", MOVED),
    (Some(add_idx::FF_D1_LVL), "formant_decay1_level", MOVED),
    (Some(add_idx::FF_D2_RATE), "formant_decay2_rate", MOVED),
    (Some(add_idx::FF_D2_LVL), "formant_decay2_level", MOVED),
    (Some(add_idx::FF_REL_RATE), "formant_release_rate", MOVED),
    (Some(add_idx::FF_REL_LVL), "formant_release_level", MOVED),
    (Some(add_idx::FF_LOOP), "formant_loop", CHOICE),
    (Some(add_idx::FF_VELO_DEPTH), "formant_velocity", PREPARED),
    (Some(add_idx::FF_KS_DEPTH), "formant_keyscale", PREPARED),
    (Some(add_idx::FF_LFO_SPEED), "formant_lfo_speed", MOVED),
    (Some(add_idx::FF_LFO_SHAPE), "formant_lfo_shape", CHOICE),
    (Some(add_idx::FF_LFO_DEPTH), "formant_lfo_depth", MOVED),
    (None, "soft_harmonics", HARMONICS),
    (None, "loud_harmonics", HARMONICS),
    (None, "formant_bands", BANDS),
    (None, "harmonic_envelopes", ENVELOPES),
];

const KEPT_FX: [(&str, &str); 14] = [
    ("fx.algorithm", CHOICE),
    ("fx.reverb_type", CHOICE),
    ("fx.reverb_time", EFFECT),
    ("fx.reverb_damp", EFFECT),
    ("fx.reverb_predelay", EFFECT),
    ("fx.reverb_high_cut", EFFECT),
    ("fx.efx1_type", CHOICE),
    ("fx.efx2_type", CHOICE),
    ("fx.efx3_type", CHOICE),
    ("fx.efx4_type", CHOICE),
    ("fx.efx1_params", EFFECT),
    ("fx.efx2_params", EFFECT),
    ("fx.efx3_params", EFFECT),
    ("fx.efx4_params", EFFECT),
];

const COMMON: [(&str, &str); 10] = [
    ("common.volume", MOVED),
    ("common.poly_mode", CHOICE),
    ("common.sources", CHOICE),
    ("common.source_switches", CHOICE),
    ("common.am", CHOICE),
    ("common.effect_control1", SWITCHED),
    ("common.effect_control2", SWITCHED),
    ("common.portamento", CHOICE),
    ("common.portamento_speed", NOTES),
    ("common.name", "a name"),
];

/// The parameters of the plugin itself.
const HOST_PARAMS: [(&str, &str); 13] = [
    ("master_gain", HOST),
    ("macro_cutoff", MOVED),
    ("macro_reso", MOVED),
    ("macro_ff_bias", MOVED),
    ("macro_attack", MOVED),
    ("macro_decay", MOVED),
    ("macro_release", MOVED),
    ("macro_reverb", MOVED),
    ("fx_enable", CHOICE),
    ("macro1", MACRO),
    ("macro2", MACRO),
    ("macro3", MACRO),
    ("macro4", MACRO),
];

/// Text that stays. It is made once in a process.
fn keep(text: String) -> &'static str {
    text.leak()
}

fn source_group(source: Option<usize>) -> String {
    source.map_or("ALL SOURCES".into(), |s| format!("SOURCE {}", s + 1))
}

fn source_id(source: Option<usize>, id: &str) -> PortId {
    let source = source.map_or("all".into(), |s| format!("s{}", s + 1));
    PortId(keep(format!("{source}.{id}")))
}

/// Every destination: first what one reaches for first, last what is not shared.
static DESTS: LazyLock<Vec<(End, Share<DestInfo>)>> = LazyLock::new(|| {
    let mut ports = Vec::with_capacity(DEST_COUNT);
    let sources = || std::iter::once(None).chain((0..SOURCES).map(Some));
    for source in sources() {
        let group = keep(source_group(source));
        for (socket, id, name, rate, unit, max_depth) in SOCKETS {
            let info = DestInfo {
                id: source_id(source, id),
                group,
                name,
                rate,
                scope: Scope::Voice,
                unit,
                max_depth,
            };
            ports.push((End::Voice(socket, source), Share::Shared(info)));
        }
    }
    let effect = |id: String, name: String, unit| DestInfo {
        id: PortId(keep(id)),
        group: "EFFECTS",
        name: keep(name),
        rate: Rate::Control,
        scope: Scope::Global,
        unit,
        max_depth: 1.0,
    };
    let mut fx = |end, info| ports.push((end, Share::Shared(info)));
    let wet = effect(
        "fx.reverb_wet".into(),
        "REVERB WET".into(),
        Unit::Normalized,
    );
    fx(End::Reverb, wet);
    for n in 0..EFX_SLOTS {
        let (id, name) = (
            format!("fx.efx{}_depth", n + 1),
            format!("EFX {} DEPTH", n + 1),
        );
        fx(End::Efx(n), effect(id, name, Unit::Normalized));
    }
    for n in 0..FX_BUSES {
        let (id, name) = (format!("fx.bus{}", n + 1), format!("PATH {} LEVEL", n + 1));
        let info = effect(id, name, Unit::Gain);
        let rate = Rate::Audio;
        fx(End::Bus(n), DestInfo { rate, ..info });
    }
    for (n, label) in GEQ_BAND_LABELS.iter().enumerate() {
        let (id, name) = (format!("fx.eq{}", n + 1), format!("EQ {label}"));
        fx(End::Eq(n), effect(id, name, Unit::Normalized));
    }
    for source in sources() {
        let group = keep(format!("{} START", source_group(source)));
        for (byte, id, name) in SETTINGS {
            let info = DestInfo {
                id: source_id(source, id),
                group,
                name,
                rate: Rate::Control,
                scope: Scope::Global,
                unit: Unit::Normalized,
                max_depth: 1.0,
            };
            ports.push((End::Setting(byte, source), Share::Shared(info)));
        }
    }
    let mut kept = |id, why| ports.push((End::Nowhere, Share::NotShared { id, why }));
    for source in 0..SOURCES {
        for (_, id, why) in KEPT_BYTES {
            kept(source_id(Some(source), id), why);
        }
        for (_, id, why) in KIT {
            kept(source_id(Some(source), id), why);
        }
    }
    for (id, why) in KEPT_FX.into_iter().chain(COMMON).chain(HOST_PARAMS) {
        kept(PortId(id), why);
    }
    assert_eq!(ports.len(), DEST_COUNT);
    ports
});

pub(super) fn end(dest: Dest) -> End {
    DESTS[dest.0].0
}

pub(super) fn dest(dest: Dest) -> Share<DestInfo> {
    DESTS[dest.0].1
}

/// Every parameter that there is: the plugin's own, and the bytes of a patch. A byte that no table has is reported by
/// its number.
pub(super) fn inventory() -> Vec<String> {
    let own = K5000Params::new().param_map();
    let byte = |i: usize| {
        let mut ports = SETTINGS.iter().chain(&KEPT_BYTES);
        let known = ports.find(|(byte, ..)| *byte == i);
        known.map_or(format!("byte{i}"), |(_, id, _)| (*id).to_owned())
    };
    // The bytes of a kit in between have no meaning in Kawai's documents.
    let kit = |i: usize| {
        let known = KIT.iter().find(|(byte, ..)| *byte == Some(i));
        known.map_or(format!("kit{i}"), |(_, id, _)| (*id).to_owned())
    };
    let documented = (0..6).chain(14..36).map(kit);
    let bytes: Vec<String> = (0..k5000_rs::patchbay::SOURCE_BYTES)
        .map(byte)
        .chain(documented)
        .collect();
    let patch = (0..SOURCES).flat_map(|s| bytes.iter().map(move |id| format!("s{}.{id}", s + 1)));
    own.into_iter().map(|(id, ..)| id).chain(patch).collect()
}
