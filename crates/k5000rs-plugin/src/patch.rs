//! Complete Kawai K5000W Single Patch data model, live Work RAM / Flash parser,
//! Kawai K5000 Single Parameter Change & Dump SysEx codec, and Scoped Randomizer.

use serde::{Deserialize, Serialize};

pub const ACTIVE_FX_WRAM_OFF: usize = 0x0005_24BC;
pub const ACTIVE_COMMON_WRAM_OFF: usize = 0x0005_24E4;
pub const ACTIVE_SOURCES_WRAM_OFF: usize = 0x0005_250E;
pub const BANK_A_FW_START: usize = 0x000C_0E2C; // 0x001C0E2C - 0x00100000

pub const REVERB_NAMES: [&str; 11] = [
    "Hall 1",
    "Hall 2",
    "Hall 3",
    "Room 1",
    "Room 2",
    "Room 3",
    "Plate 1",
    "Plate 2",
    "Plate 3",
    "Reverse",
    "Long Delay",
];

pub const EFX_NAMES: [&str; 37] = [
    "Early Ref 1",      // 11
    "Early Ref 2",      // 12
    "Tap Delay 1",      // 13
    "Tap Delay 2",      // 14
    "Single Delay",     // 15
    "Dual Delay",       // 16
    "Stereo Delay",     // 17
    "Cross Delay",      // 18
    "Auto Pan",         // 19
    "Auto Pan & Dly",   // 20
    "Chorus 1",         // 21
    "Chorus 2",         // 22
    "Chorus 1 & Dly",   // 23
    "Chorus 2 & Dly",   // 24
    "Flanger 1",        // 25
    "Flanger 2",        // 26
    "Flanger 1 & Dly",  // 27
    "Flanger 2 & Dly",  // 28
    "Ensemble",         // 29
    "Ensemble & Dly",   // 30
    "Celeste",          // 31
    "Celeste & Dly",    // 32
    "Tremolo",          // 33
    "Tremolo & Dly",    // 34
    "Phaser 1",         // 35
    "Phaser 2",         // 36
    "Phaser 1 & Dly",   // 37
    "Phaser 2 & Dly",   // 38
    "Rotary",           // 39
    "Auto Wah",         // 40
    "Bandpass Filter",  // 41
    "Exciter",          // 42
    "Enhancer",         // 43
    "Overdrive",        // 44
    "Distortion",       // 45
    "Overdrive & Dly",  // 46
    "Distortion & Dly", // 47
];

/// Patch values 0..=4, as the OS translates them to the K015 wave codes 1, 3, 4, 5 and 0.
pub const LFO_WAVE_NAMES: [&str; 5] = ["Triangle", "Square", "Sawtooth", "Sine", "Random"];
pub const POLY_MODE_NAMES: [&str; 3] = ["Poly", "Solo 1", "Solo 2"];
pub const AM_NAMES: [&str; 6] = ["Off", "1 + 2", "2 + 3", "3 + 4", "4 + 5", "5 + 6"];
pub const PAN_TYPE_NAMES: [&str; 4] = ["Normal", "Random", "Key Scale", "Neg KS"];
pub const DCF_MODE_NAMES: [&str; 2] = ["Lowpass", "Highpass"];
pub const FF_SEL_NAMES: [&str; 2] = ["Envelope", "LFO"];
pub const FF_LFO_SHAPE_NAMES: [&str; 3] = ["Triangle", "Sawtooth", "Random"];
pub const HARM_LOOP_NAMES: [&str; 3] = ["Off", "Loop 1", "Loop 2"];
pub const VELO_SW_NAMES: [&str; 3] = ["Off", "Loud", "Soft"];
pub const EFFECT_PATH_NAMES: [&str; 4] = ["Path 1", "Path 2", "Path 3", "Path 4"];

/// "Control source 1&2" list of Kawai's K5000 MIDI implementation, 0..13.
pub const ASSIGN_SRC_NAMES: [&str; 14] = [
    "Pitch Bend",
    "Aftertouch",
    "Mod Wheel",
    "Expression",
    "Volume",
    "Panpot",
    "General 1",
    "General 2",
    "General 3",
    "General 4",
    "General 5",
    "General 6",
    "General 7",
    "General 8",
];

/// Modulation destinations 0..19 in Kawai's K5000 MIDI implementation. The controllers of a source
/// use the same list as the K5000S/R macros.
pub const MOD_DEST_NAMES: [&str; 20] = [
    "Pitch",
    "Cutoff",
    "Level",
    "Vibrato Dep",
    "Growl Dep",
    "Tremolo Dep",
    "LFO Speed",
    "Attack",
    "Decay 1",
    "Release",
    "Velocity",
    "Resonance",
    "Pan",
    "FF Bias",
    "FF Dep",
    "FF Speed",
    "Harm Lo",
    "Harm Hi",
    "Harm Even",
    "Harm Odd",
];

pub const GEQ_BAND_LABELS: [&str; 7] = ["100", "200", "450", "1K", "2K", "4K", "8K"];

#[inline]
pub fn efx_name(fx_type: u8) -> &'static str {
    let idx = fx_type.saturating_sub(11) as usize;
    EFX_NAMES.get(idx).copied().unwrap_or("Thru")
}

#[inline]
pub fn reverb_name(rev_type: u8) -> &'static str {
    REVERB_NAMES
        .get(rev_type as usize)
        .copied()
        .unwrap_or("Hall 1")
}

pub fn note_name(midi: u8) -> String {
    const NOTES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let oct = (midi as i32 / 12) - 1;
    format!("{}{}", NOTES[(midi % 12) as usize], oct)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EfxSlot {
    pub fx_type: u8, // 11..47
    pub depth: u8,   // 0..100
    pub p: [u8; 4],  // 0..127
}

impl Default for EfxSlot {
    fn default() -> Self {
        Self {
            fx_type: 11,
            depth: 0,
            p: [0; 4],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxSection {
    pub algorithm: u8,     // 0..3 (Alg 1..4)
    pub reverb_type: u8,   // 0..10
    pub reverb_wet: u8,    // 0..100
    pub reverb_p: [u8; 4], // time, damp, predelay, hicut
    pub efx: [EfxSlot; 4], // EFX 1..4
    pub geq: [u8; 7],      // 58..70, 2 dB per step around 64
}

impl Default for FxSection {
    fn default() -> Self {
        Self {
            algorithm: 0,
            reverb_type: 0,
            reverb_wet: 28,
            reverb_p: [30, 20, 10, 0],
            efx: [
                EfxSlot {
                    fx_type: 21,
                    depth: 30,
                    p: [40, 30, 20, 0],
                },
                EfxSlot::default(),
                EfxSlot::default(),
                EfxSlot::default(),
            ],
            geq: [64; 7],
        }
    }
}

/// Common bytes of the K5000S/R User 1..4 macros (targets, depths) and SW/F.SW assignments.
///
/// The K5000W has none of these: its OS copies the bytes with a patch but never reads them, and
/// its SysEx handler drops Single Common parameter changes above 0x15 (`STMATE.SYS` 0x13168E;
/// Kawai's MIDI implementation: "Sub5=16h - 29h are ignored in K5000W"). They are kept in the
/// patch for `.syx` export and never sent to the OS.
pub const COMMON_SR_ONLY: std::ops::Range<usize> = 0x16..0x2A;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommonSection {
    pub raw: Vec<u8>, // 42 bytes matching Work RAM 0x3524E4..0x35250D
}

impl Default for CommonSection {
    fn default() -> Self {
        let mut raw = vec![0u8; 42];
        raw[0..8].copy_from_slice(b"Init K5K");
        raw[8] = 110; // volume
        raw[9] = 0; // poly
        raw[11] = 2; // 2 sources
        raw[12] = 0x03; // src 1+2 active
        raw[16] = 64; // efx ctrl 1 depth neutral
        raw[19] = 64; // efx ctrl 2 depth neutral
        raw[30..38].fill(64); // macro depths neutral
        Self { raw }
    }
}

impl CommonSection {
    pub fn name(&self) -> String {
        self.raw[0..8]
            .iter()
            .map(|&b| {
                if (32..127).contains(&b) {
                    b as char
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    pub fn set_name(&mut self, s: &str) {
        let mut buf = [b' '; 8];
        for (i, ch) in s.chars().take(8).enumerate() {
            let b = ch as u32;
            buf[i] = if (32..127).contains(&b) {
                b as u8
            } else {
                b' '
            };
        }
        self.raw[0..8].copy_from_slice(&buf);
    }

    #[inline]
    pub fn volume(&self) -> u8 {
        self.raw[8]
    }
    #[inline]
    pub fn poly_mode(&self) -> u8 {
        self.raw[9].min(2)
    }
    #[inline]
    pub fn num_sources(&self) -> u8 {
        self.raw[11].clamp(1, 6)
    }
    #[inline]
    pub fn src_enable_mask(&self) -> u8 {
        self.raw[12]
    }
    #[inline]
    pub fn is_src_enabled(&self, s: usize) -> bool {
        (self.raw[12] & (1 << s)) != 0
    }
    #[inline]
    pub fn am(&self) -> u8 {
        self.raw[13].min(5)
    }
    #[inline]
    pub fn portamento(&self) -> u8 {
        self.raw[20] & 1
    }
    #[inline]
    pub fn porta_speed(&self) -> u8 {
        self.raw[21]
    }
}

/// Source parameter indices inside the 86-byte K5000 Source block (`Work RAM 0x35250E + s*86`).
pub mod src_idx {
    pub const ZONE_LO: usize = 0;
    pub const ZONE_HI: usize = 1;
    pub const VELO_SW_CURVE: usize = 2; // bits 5..6 = velo sw, bits 0..4 = velo curve (0..11)
    pub const ZONE_PATH: usize = 3;
    pub const VOLUME: usize = 4;
    pub const BENDER_PITCH: usize = 5;
    pub const BENDER_CUTOFF: usize = 6;
    pub const PRESS_DST1: usize = 7;
    pub const PRESS_DEP1: usize = 8;
    pub const PRESS_DST2: usize = 9;
    pub const PRESS_DEP2: usize = 10;
    pub const WHEEL_DST1: usize = 11;
    pub const WHEEL_DEP1: usize = 12;
    pub const WHEEL_DST2: usize = 13;
    pub const WHEEL_DEP2: usize = 14;
    pub const EXPR_DST1: usize = 15;
    pub const EXPR_DEP1: usize = 16;
    pub const EXPR_DST2: usize = 17;
    pub const EXPR_DEP2: usize = 18;
    pub const ASSIGN1_SRC: usize = 19;
    pub const ASSIGN1_DST: usize = 20;
    pub const ASSIGN1_DEP: usize = 21;
    pub const ASSIGN2_SRC: usize = 22;
    pub const ASSIGN2_DST: usize = 23;
    pub const ASSIGN2_DEP: usize = 24;
    pub const KEY_ON_DELAY: usize = 25;
    pub const PAN_TYPE: usize = 26;
    pub const PAN_VALUE: usize = 27;
    pub const WAVE_MSB: usize = 28;
    pub const WAVE_LSB: usize = 29;
    pub const DCO_COARSE: usize = 30;
    pub const DCO_FINE: usize = 31;
    pub const DCO_FIXED_KEY: usize = 32;
    pub const DCO_KS_PITCH: usize = 33;
    pub const PITCH_START: usize = 34;
    pub const PITCH_ATK_TIME: usize = 35;
    pub const PITCH_ATK_LVL: usize = 36;
    pub const PITCH_DEC_TIME: usize = 37;
    pub const PITCH_VELO_TIME: usize = 38;
    pub const PITCH_VELO_LVL: usize = 39;
    pub const DCF_ENABLE: usize = 40;
    pub const DCF_MODE: usize = 41;
    pub const DCF_VELO_CURVE: usize = 42;
    pub const DCF_RESONANCE: usize = 43;
    pub const DCF_LEVEL: usize = 44;
    pub const DCF_CUTOFF: usize = 45;
    pub const DCF_KS_DEPTH: usize = 46;
    pub const DCF_VELO_DEPTH: usize = 47;
    pub const DCF_ENV_DEPTH: usize = 48;
    pub const DCF_ATK_TIME: usize = 49;
    pub const DCF_D1_TIME: usize = 50;
    pub const DCF_D1_LVL: usize = 51;
    pub const DCF_D2_TIME: usize = 52;
    pub const DCF_D2_LVL: usize = 53;
    pub const DCF_REL_TIME: usize = 54;
    pub const DCF_KS_ATK: usize = 55;
    pub const DCF_KS_D1: usize = 56;
    pub const DCF_VELO_LVL: usize = 57;
    pub const DCF_VELO_ATK: usize = 58;
    pub const DCF_VELO_D1: usize = 59;
    pub const DCA_VELO_CURVE: usize = 60;
    pub const DCA_ATK_TIME: usize = 61;
    pub const DCA_D1_TIME: usize = 62;
    pub const DCA_D1_LVL: usize = 63;
    pub const DCA_D2_TIME: usize = 64;
    pub const DCA_D2_LVL: usize = 65;
    pub const DCA_REL_TIME: usize = 66;
    pub const DCA_KS_LVL: usize = 67;
    pub const DCA_KS_ATK: usize = 68;
    pub const DCA_KS_D1: usize = 69;
    pub const DCA_KS_REL: usize = 70;
    pub const DCA_VELO_LVL: usize = 71;
    pub const DCA_VELO_ATK: usize = 72;
    pub const DCA_VELO_D1: usize = 73;
    pub const DCA_VELO_REL: usize = 74;
    pub const LFO_WAVE: usize = 75;
    pub const LFO_SPEED: usize = 76;
    pub const LFO_DELAY: usize = 77;
    pub const LFO_FADE_IN: usize = 78;
    pub const LFO_FADE_SPEED: usize = 79;
    pub const LFO_PITCH_DEP: usize = 80;
    pub const LFO_PITCH_KS: usize = 81;
    pub const LFO_DCF_DEP: usize = 82;
    pub const LFO_DCF_KS: usize = 83;
    pub const LFO_DCA_DEP: usize = 84;
    pub const LFO_DCA_KS: usize = 85;
}

/// Additive Kit Common parameter indices (`sub1=0x02, sub2=0x40, sub5=idx`).
pub mod add_idx {
    pub const MORF_FLAG: usize = 0;
    pub const HARM_TOTAL_GAIN: usize = 1;
    pub const HARM_GROUP: usize = 2;
    pub const HARM_KS_GAIN: usize = 3;
    pub const HARM_VELO_CURVE: usize = 4;
    pub const HARM_VELO_DEPTH: usize = 5;
    pub const MORF_TIME1: usize = 14;
    pub const MORF_TIME2: usize = 15;
    pub const MORF_TIME3: usize = 16;
    pub const MORF_TIME4: usize = 17;
    pub const MORF_LOOP: usize = 18;
    pub const FF_BIAS: usize = 19;
    pub const FF_ENV_LFO_SEL: usize = 20;
    pub const FF_ENV_DEPTH: usize = 21;
    pub const FF_ATK_RATE: usize = 22;
    pub const FF_ATK_LVL: usize = 23;
    pub const FF_D1_RATE: usize = 24;
    pub const FF_D1_LVL: usize = 25;
    pub const FF_D2_RATE: usize = 26;
    pub const FF_D2_LVL: usize = 27;
    pub const FF_REL_RATE: usize = 28;
    pub const FF_REL_LVL: usize = 29;
    pub const FF_LOOP: usize = 30;
    pub const FF_VELO_DEPTH: usize = 31;
    pub const FF_KS_DEPTH: usize = 32;
    pub const FF_LFO_SPEED: usize = 33;
    pub const FF_LFO_SHAPE: usize = 34;
    pub const FF_LFO_DEPTH: usize = 35;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSection {
    pub raw: Vec<u8>, // 86 bytes
}

impl Default for SourceSection {
    fn default() -> Self {
        let mut raw = vec![0u8; 86];
        raw[src_idx::ZONE_LO] = 0;
        raw[src_idx::ZONE_HI] = 127;
        raw[src_idx::VOLUME] = 115;
        raw[src_idx::BENDER_PITCH] = 2;
        for &i in &[
            src_idx::PRESS_DEP1,
            src_idx::PRESS_DEP2,
            src_idx::WHEEL_DEP1,
            src_idx::WHEEL_DEP2,
            src_idx::EXPR_DEP1,
            src_idx::EXPR_DEP2,
            src_idx::ASSIGN1_DEP,
            src_idx::ASSIGN2_DEP,
            src_idx::PAN_VALUE,
            src_idx::DCO_COARSE,
            src_idx::DCO_FINE,
            src_idx::DCO_KS_PITCH,
            src_idx::PITCH_START,
            src_idx::PITCH_ATK_LVL,
            src_idx::PITCH_VELO_TIME,
            src_idx::PITCH_VELO_LVL,
            src_idx::DCF_KS_DEPTH,
            src_idx::DCF_VELO_DEPTH,
            src_idx::DCF_ENV_DEPTH,
            src_idx::DCF_KS_ATK,
            src_idx::DCF_KS_D1,
            src_idx::DCF_VELO_LVL,
            src_idx::DCF_VELO_ATK,
            src_idx::DCF_VELO_D1,
            src_idx::DCA_KS_LVL,
            src_idx::DCA_KS_ATK,
            src_idx::DCA_KS_D1,
            src_idx::DCA_KS_REL,
            src_idx::DCA_VELO_LVL,
            src_idx::DCA_VELO_ATK,
            src_idx::DCA_VELO_D1,
            src_idx::DCA_VELO_REL,
            src_idx::LFO_PITCH_KS,
            src_idx::LFO_DCF_KS,
            src_idx::LFO_DCA_KS,
        ] {
            raw[i] = 64;
        }
        raw[src_idx::WAVE_MSB] = 4; // 512 = ADD
        raw[src_idx::WAVE_LSB] = 0;
        raw[src_idx::DCF_ENABLE] = 0; // 0 = active on K5000
        raw[src_idx::DCF_CUTOFF] = 105;
        raw[src_idx::DCF_LEVEL] = 7;
        raw[src_idx::DCF_D1_LVL] = 96;
        raw[src_idx::DCF_D2_LVL] = 96;
        raw[src_idx::DCF_REL_TIME] = 40;
        raw[src_idx::DCA_ATK_TIME] = 0;
        raw[src_idx::DCA_D1_TIME] = 40;
        raw[src_idx::DCA_D1_LVL] = 110;
        raw[src_idx::DCA_D2_TIME] = 64;
        raw[src_idx::DCA_D2_LVL] = 100;
        raw[src_idx::DCA_REL_TIME] = 48;
        raw[src_idx::LFO_SPEED] = 45;
        Self { raw }
    }
}

impl SourceSection {
    #[inline]
    pub fn wave_id(&self) -> u16 {
        ((self.raw[src_idx::WAVE_MSB] as u16) << 7) | (self.raw[src_idx::WAVE_LSB] as u16)
    }

    #[inline]
    pub fn is_additive(&self) -> bool {
        self.wave_id() == 512
    }

    pub fn set_wave_id(&mut self, w: u16) {
        self.raw[src_idx::WAVE_MSB] = ((w >> 7) & 0x07) as u8;
        self.raw[src_idx::WAVE_LSB] = (w & 0x7F) as u8;
    }

    #[inline]
    pub fn get(&self, idx: usize) -> u8 {
        self.raw.get(idx).copied().unwrap_or(0)
    }

    #[inline]
    pub fn set(&mut self, idx: usize, val: u8) {
        if idx < self.raw.len() {
            self.raw[idx] = val & 0x7F;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarmonicEnv {
    pub rate: [u8; 4],  // 0..127 (R1..R4)
    pub level: [u8; 4], // 0..127 (L1..L4, 64 = neutral)
    pub loop_mode: u8,  // 0=Off, 1=Loop1, 2=Loop2
}

impl Default for HarmonicEnv {
    fn default() -> Self {
        Self {
            rate: [127, 64, 64, 64],
            level: [63, 48, 40, 0],
            loop_mode: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdditiveKit {
    pub params: Vec<u8>,            // 36 bytes (addWaveKitParams[1..37])
    pub soft_harm: Vec<u8>,         // 64 bytes (0..127)
    pub loud_harm: Vec<u8>,         // 64 bytes (0..127)
    pub formant: Vec<u8>,           // 128 bytes (0..127)
    pub harm_env: Vec<HarmonicEnv>, // 64 envelopes
}

impl Default for AdditiveKit {
    fn default() -> Self {
        let mut params = vec![0u8; 36];
        params[add_idx::HARM_TOTAL_GAIN] = 100;
        params[add_idx::HARM_KS_GAIN] = 64;
        params[add_idx::HARM_VELO_DEPTH] = 64;
        params[add_idx::FF_BIAS] = 64;
        params[add_idx::FF_ENV_DEPTH] = 64;
        params[add_idx::FF_VELO_DEPTH] = 64;
        params[add_idx::FF_KS_DEPTH] = 64;
        params[add_idx::FF_LFO_SPEED] = 40;
        // Classic warm sawtooth harmonic profile
        let mut soft = vec![0u8; 64];
        let mut loud = vec![0u8; 64];
        for h in 0..64 {
            let hf = (h + 1) as f32;
            loud[h] = ((120.0 / hf.powf(0.55)).round() as u8).min(127);
            soft[h] = ((105.0 / hf.powf(0.85)).round() as u8).min(127);
        }
        Self {
            params,
            soft_harm: soft,
            loud_harm: loud,
            formant: vec![64u8; 128],
            harm_env: vec![HarmonicEnv::default(); 64],
        }
    }
}

impl AdditiveKit {
    /// Parse an 806-byte K5000 Additive Wave Kit block (checksum + 36 common + 64 soft + 64 loud + 128 formant + 64*8 env + padding).
    pub fn from_rom_block(block: &[u8]) -> Self {
        let mut kit = Self::default();
        if block.len() < 806 {
            return kit;
        }
        // Layout in K5000 ROM / SysEx (806 bytes):
        //   [0]        checksum
        //   [1..37]    36 common additive kit params
        //   [37..101]  64 soft harmonic levels
        //   [101..165] 64 loud harmonic levels
        //   [165..293] 128 formant filter band levels
        //   [293..805] 64 * 8 harmonic envelope bytes (r1, l1, r2, l2, r3, l3, r4, l4/loop)
        kit.params.copy_from_slice(&block[1..37]);
        kit.soft_harm.copy_from_slice(&block[37..101]);
        kit.loud_harm.copy_from_slice(&block[101..165]);
        kit.formant.copy_from_slice(&block[165..293]);
        for (h, env) in kit.harm_env.iter_mut().enumerate() {
            let o = 293 + h * 8;
            let r1 = block[o] & 0x7F;
            let l1 = block[o + 1] & 0x3F;
            let r2 = block[o + 2] & 0x7F;
            let l2 = block[o + 3] & 0x3F;
            let r3 = block[o + 4] & 0x7F;
            let l3 = block[o + 5] & 0x3F;
            let r4 = block[o + 6] & 0x7F;
            let l4 = block[o + 7] & 0x3F;
            let loop_mode = ((block[o + 3] >> 6) & 1) | (((block[o + 5] >> 6) & 1) << 1);
            *env = HarmonicEnv {
                rate: [r1, r2, r3, r4],
                level: [l1, l2, l3, l4],
                loop_mode: loop_mode.min(2),
            };
        }
        kit
    }

    pub fn to_rom_block(&self) -> Vec<u8> {
        let mut out = vec![0u8; 806];
        out[1..37].copy_from_slice(&self.params[..36]);
        out[37..101].copy_from_slice(&self.soft_harm[..64]);
        out[101..165].copy_from_slice(&self.loud_harm[..64]);
        out[165..293].copy_from_slice(&self.formant[..128]);
        for (h, &e) in self.harm_env.iter().enumerate() {
            let o = 293 + h * 8;
            let lp = e.loop_mode.min(2);
            out[o] = e.rate[0] & 0x7F;
            out[o + 1] = e.level[0] & 0x3F;
            out[o + 2] = e.rate[1] & 0x7F;
            out[o + 3] = (e.level[1] & 0x3F) | ((lp & 1) << 6);
            out[o + 4] = e.rate[2] & 0x7F;
            out[o + 5] = (e.level[2] & 0x3F) | (((lp >> 1) & 1) << 6);
            out[o + 6] = e.rate[3] & 0x7F;
            out[o + 7] = e.level[3] & 0x3F;
        }
        let sum: u32 = out[1..805].iter().map(|&b| b as u32).sum();
        out[0] = ((sum.wrapping_add(0xA5)) & 0x7F) as u8;
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinglePatch {
    pub fx: FxSection,
    pub common: CommonSection,
    pub sources: Vec<SourceSection>, // always len 6
    pub add_kits: Vec<AdditiveKit>,  // always len 6
}

impl Default for SinglePatch {
    fn default() -> Self {
        let mut sources = vec![SourceSection::default(); 6];
        sources[1].set_wave_id(396); // Texture Loop on Src 2
        Self {
            fx: FxSection::default(),
            common: CommonSection::default(),
            sources,
            add_kits: vec![AdditiveKit::default(); 6],
        }
    }
}

impl SinglePatch {
    pub fn init_patch() -> Self {
        Self::default()
    }

    pub fn name(&self) -> String {
        self.common.name()
    }

    pub fn set_name(&mut self, s: &str) {
        self.common.set_name(s);
    }

    pub fn source_summary(&self) -> String {
        let n = self.common.num_sources() as usize;
        let mut add = 0;
        let mut pcm = 0;
        for src in self.sources.iter().take(n) {
            if src.is_additive() {
                add += 1;
            } else {
                pcm += 1;
            }
        }
        match (add, pcm) {
            (a, 0) => format!("{a} ADD"),
            (0, p) => format!("{p} PCM"),
            (a, p) => format!("{a} ADD · {p} PCM"),
        }
    }

    /// Sync FX, Common, and Sources 1..6 directly from live FR30 Work RAM (`0x003524BC..0x00352712`).
    pub fn sync_from_work_ram(&mut self, work_ram: &[u8]) {
        if work_ram.len() < ACTIVE_SOURCES_WRAM_OFF + 6 * 86 {
            return;
        }
        // FX (40 bytes @ 0x524BC)
        let h = &work_ram[ACTIVE_FX_WRAM_OFF..ACTIVE_FX_WRAM_OFF + 40];
        self.fx.algorithm = h[1] & 3;
        self.fx.reverb_type = h[2].min(10);
        self.fx.reverb_wet = h[3].min(100);
        self.fx.reverb_p.copy_from_slice(&h[4..8]);
        for (i, slot) in self.fx.efx.iter_mut().enumerate() {
            let o = 8 + i * 6;
            *slot = EfxSlot {
                fx_type: h[o].clamp(11, 47),
                depth: h[o + 1].min(100),
                p: [h[o + 2], h[o + 3], h[o + 4], h[o + 5]],
            };
        }
        self.fx.geq.copy_from_slice(&h[32..39]);

        // Common (42 bytes @ 0x524E4)
        self.common
            .raw
            .copy_from_slice(&work_ram[ACTIVE_COMMON_WRAM_OFF..ACTIVE_COMMON_WRAM_OFF + 42]);

        // Sources 0..5 (6 * 86 bytes @ 0x5250E)
        for (s, src) in self.sources.iter_mut().enumerate().take(6) {
            let off = ACTIVE_SOURCES_WRAM_OFF + s * 86;
            src.raw.copy_from_slice(&work_ram[off..off + 86]);
        }
    }

    /// Export as a standard Kawai K5000 Single Tone SysEx dump (`F0 40 00 20 00 0A 00 00 ... F7`).
    pub fn to_sysex_dump(&self) -> Vec<u8> {
        let n_src = self.common.num_sources() as usize;
        let mut body = Vec::with_capacity(40 + 42 + n_src * 86 + n_src * 806);
        // FX block (40 bytes: checksum, alg, rev[6], efx[24], geq[7], drum_mark)
        let mut fx_bytes = [0u8; 40];
        fx_bytes[1] = self.fx.algorithm & 3;
        fx_bytes[2] = self.fx.reverb_type.min(10);
        fx_bytes[3] = self.fx.reverb_wet.min(100);
        fx_bytes[4..8].copy_from_slice(&self.fx.reverb_p);
        for (i, efx) in self.fx.efx.iter().enumerate() {
            let o = 8 + i * 6;
            fx_bytes[o] = efx.fx_type.clamp(11, 47);
            fx_bytes[o + 1] = efx.depth.min(100);
            fx_bytes[o + 2..o + 6].copy_from_slice(&efx.p);
        }
        fx_bytes[32..39].copy_from_slice(&self.fx.geq);
        body.extend_from_slice(&fx_bytes);
        body.extend_from_slice(&self.common.raw[..42]);
        for src in self.sources.iter().take(n_src) {
            body.extend_from_slice(&src.raw[..86]);
        }
        // Mask all SysEx payload bytes to 7-bit before checksum & framing
        for b in &mut body[1..] {
            *b &= 0x7F;
        }
        // Tone checksum at body[0]
        let sum: u32 = body[1..].iter().map(|&b| b as u32).sum();
        body[0] = ((sum.wrapping_add(0xA5)) & 0x7F) as u8;

        for s in 0..n_src {
            if self.sources[s].is_additive() {
                let mut blk = self.add_kits[s].to_rom_block();
                for b in &mut blk {
                    *b &= 0x7F;
                }
                body.extend_from_slice(&blk);
            }
        }

        let mut syx = Vec::with_capacity(body.len() + 10);
        syx.extend_from_slice(&[0xF0, 0x40, 0x00, 0x20, 0x00, 0x0A, 0x00, 0x00, 0x00]);
        syx.extend_from_slice(&body);
        syx.push(0xF7);
        syx
    }

    /// Parse the raw K5000 Single Tone binary body (40-byte FX + 42-byte Common +
    /// `n_src * 86`-byte Sources + `806`-byte Additive Kits for each additive source).
    /// This exact binary layout is shared by native `.KA1` single files and the payload
    /// inside a standard `.SYX` Single Tone dump.
    pub fn from_raw_body(body: &[u8]) -> Option<Self> {
        if body.len() < 40 + 42 + 86 {
            return None;
        }
        let n_src_raw = body[40 + 11];
        if !(1..=6).contains(&n_src_raw) {
            return None;
        }
        let n_src = n_src_raw as usize;
        if body.len() < 82 + n_src * 86 {
            return None;
        }
        let mut p = Self::default();
        let h = &body[0..40];
        p.fx.algorithm = h[1] & 3;
        p.fx.reverb_type = h[2].min(10);
        p.fx.reverb_wet = h[3].min(100);
        p.fx.reverb_p.copy_from_slice(&h[4..8]);
        for (i, slot) in p.fx.efx.iter_mut().enumerate() {
            let o = 8 + i * 6;
            *slot = EfxSlot {
                fx_type: h[o].clamp(11, 47),
                depth: h[o + 1].min(100),
                p: [h[o + 2], h[o + 3], h[o + 4], h[o + 5]],
            };
        }
        p.fx.geq.copy_from_slice(&h[32..39]);
        p.common.raw.copy_from_slice(&body[40..82]);
        let mut pos = 82usize;
        for src in p.sources.iter_mut().take(n_src) {
            src.raw.copy_from_slice(&body[pos..pos + 86]);
            pos += 86;
        }
        for s in 0..n_src {
            if p.sources[s].is_additive() && pos + 806 <= body.len() {
                p.add_kits[s] = AdditiveKit::from_rom_block(&body[pos..pos + 806]);
                pos += 806;
            }
        }
        Some(p)
    }

    /// Parse a native Kawai K5000 single patch (`.KA1`) file.
    pub fn from_ka1(data: &[u8]) -> Option<Self> {
        // Guard against misidentifying SysEx or KAA banks as KA1
        if data.first() == Some(&0xF0) {
            return None;
        }
        Self::from_raw_body(data)
    }

    /// Parse a Kawai K5000 Single Tone `.syx` dump into a `SinglePatch`.
    /// Validates the 9-byte K5000 Single Tone dump header (`F0 40 ch 20 00 0A 00 bank prog`)
    /// and requires a valid `0xF7` SysEx terminator.
    pub fn from_sysex_dump(data: &[u8]) -> Option<Self> {
        if data.len() < 100
            || data[0] != 0xF0
            || data[1] != 0x40
            || data[3] != 0x20
            || data[4] != 0x00
            || data[5] != 0x0A
            || data[6] != 0x00
        {
            return None;
        }
        let end = data.iter().position(|&b| b == 0xF7)?;
        if end <= 9 {
            return None;
        }
        Self::from_raw_body(&data[9..end])
    }

    /// Length of the first patch body in `data`, worked out from its source count and the
    /// number of additive sources. `None` if the body is invalid or cut short.
    fn body_len(data: &[u8], has_kits: bool) -> Option<usize> {
        const SOURCES: usize = 40 + 42;
        let n_src = usize::from(*data.get(40 + 11)?);
        if !(1..=6).contains(&n_src) {
            return None;
        }
        let tone_len = SOURCES + n_src * 86;
        let kits = data
            .get(SOURCES..tone_len)?
            .as_chunks::<86>()
            .0
            .iter()
            .filter(|src| {
                let msb = u16::from(src[src_idx::WAVE_MSB]);
                has_kits && (msb << 7) | u16::from(src[src_idx::WAVE_LSB]) == 512
            })
            .count();
        let len = tone_len + kits * 806;
        (len <= data.len()).then_some(len)
    }

    /// Check the tone checksum (first byte) of a complete patch body.
    fn tone_checksum_ok(body: &[u8]) -> bool {
        let tone_len = 82 + usize::from(body[40 + 11]) * 86;
        let sum: u32 = body[1..tone_len].iter().map(|&b| u32::from(b)).sum();
        (sum + 0xA5) & 0x7F == u32::from(body[0])
    }

    /// Parse one K5000 "block single dump" message (function `0x21`), which holds a whole bank.
    /// Returns `(slot, patch)` pairs with 0-based slots, in slot order.
    ///
    /// Layout (Kawai K5000W/S/R MIDI Implementation 2.0, section 3.1.1):
    /// - Banks A, D, E, F (`00`, `02`, `03`, `04`): `F0 40 ch 21 00 0A 00 bank`, a 19-byte tone
    ///   map (7 slots per byte, lowest bit first), the bodies of the marked slots, `F7`.
    /// - PCM bank B of the K5000W (`01`): no tone map. The bodies are B70 to B116, without
    ///   additive kits.
    ///
    /// Bodies vary in length and carry no length field, so one damaged body can misplace all
    /// that follow. If the bodies do not fill the message exactly as the map says, only the
    /// leading complete bodies with a correct checksum are returned.
    pub fn parse_block_dump(msg: &[u8]) -> Vec<(usize, Self)> {
        const MAP_LEN: usize = 19;
        let [0xF0, 0x40, _, 0x21, 0x00, 0x0A, 0x00, bank @ 0..=4, payload @ ..] = msg else {
            return Vec::new();
        };
        let is_pcm_bank = *bank == 1;
        let payload = payload.strip_suffix(&[0xF7]).unwrap_or(payload);
        let (slots, mut data): (Vec<usize>, &[u8]) = if is_pcm_bank {
            ((69..116).collect(), payload)
        } else {
            let Some((map, data)) = payload.split_at_checked(MAP_LEN) else {
                return Vec::new();
            };
            let marked = |slot: &usize| map[slot / 7] & (1 << (slot % 7)) != 0;
            ((0..128).filter(marked).collect(), data)
        };

        let mut bodies = Vec::new();
        while bodies.len() < slots.len() {
            let Some(len) = Self::body_len(data, !is_pcm_bank) else {
                break;
            };
            let (body, rest) = data.split_at(len);
            bodies.push(body);
            data = rest;
        }
        let intact = bodies.len() == slots.len() && data.is_empty();
        slots
            .into_iter()
            .zip(bodies)
            .take_while(|(_, body)| intact || Self::tone_checksum_ok(body))
            .filter_map(|(slot, body)| Some((slot, Self::from_raw_body(body)?)))
            .collect()
    }

    /// Parse all Kawai K5000 single dumps (function `0x20`) and block single dumps (`0x21`)
    /// in a `.syx` file, in file order.
    pub fn parse_sysex_stream(data: &[u8]) -> Vec<Self> {
        Self::parse_sysex_messages(data).0
    }

    /// Like [`Self::parse_sysex_stream`], and also tells whether any patch came from a
    /// block dump.
    fn parse_sysex_messages(data: &[u8]) -> (Vec<Self>, bool) {
        let mut out = Vec::new();
        let mut has_block = false;
        let mut rest = data;
        while let Some(start) = rest.iter().position(|&b| b == 0xF0) {
            let msg = &rest[start..];
            // A new F0 also ends the message, so a cut-off dump cannot swallow the next one.
            let len = match msg[1..].iter().position(|&b| b == 0xF7 || b == 0xF0) {
                Some(i) if msg[i + 1] == 0xF7 => i + 2,
                Some(i) => i + 1,
                None => msg.len(),
            };
            let (msg, next) = msg.split_at(len);
            if let Some(p) = Self::from_sysex_dump(msg) {
                out.push(p);
            } else {
                let block = Self::parse_block_dump(msg);
                has_block |= !block.is_empty();
                out.extend(block.into_iter().map(|(_, p)| p));
            }
            rest = next;
        }
        (out, has_block)
    }

    /// Parse a native Kawai K5000 `.KAA` bank file (up to 128 Single patches).
    ///
    /// Layout:
    /// - `0x0000..0x0E00`: 128 × 7 big-endian `u32` K5000 RAM pointers per patch slot:
    ///   `[common_and_sources_ptr, add_kit_0_ptr .. add_kit_5_ptr]`
    /// - `0x0E00..0x0E04`: bank RAM heap end pointer
    /// - `0x0E04..`: packed patch headers (40-byte FX + 42-byte Common + `n_src * 86` Sources)
    ///   and 806-byte Additive Kits referenced by each patch's slot-indexed pointers.
    pub fn parse_kaa_bank(data: &[u8]) -> Vec<(usize, Self)> {
        const TABLE_BYTES: usize = 128 * 7 * 4; // 0x0E00
        const DATA_START: usize = TABLE_BYTES + 4; // 0x0E04
        if data.len() < DATA_START + 82 + 86 {
            return Vec::new();
        }
        let read_u32 = |off: usize| -> u32 {
            u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
        };
        let mut min_ptr = u32::MAX;
        for slot in 0..128 {
            let p0 = read_u32(slot * 28);
            if p0 != 0 && p0 < min_ptr {
                min_ptr = p0;
            }
        }
        if min_ptr == u32::MAX || (min_ptr as usize) < DATA_START {
            return Vec::new();
        }
        let origin = min_ptr as usize - DATA_START;

        let mut patches = Vec::new();
        for slot in 0..128 {
            let p0 = read_u32(slot * 28) as usize;
            if p0 == 0 || p0 < origin {
                continue;
            }
            let off = p0 - origin;
            if off < DATA_START || off + 82 + 86 > data.len() {
                continue;
            }
            let n_src_raw = data[off + 40 + 11];
            if !(1..=6).contains(&n_src_raw) {
                continue;
            }
            let n_src = n_src_raw as usize;
            if off + 82 + n_src * 86 > data.len() {
                continue;
            }

            let mut p = Self::default();
            let h = &data[off..off + 40];
            p.fx.algorithm = h[1] & 3;
            p.fx.reverb_type = h[2].min(10);
            p.fx.reverb_wet = h[3].min(100);
            p.fx.reverb_p.copy_from_slice(&h[4..8]);
            for (i, efx_slot) in p.fx.efx.iter_mut().enumerate() {
                let o = 8 + i * 6;
                *efx_slot = EfxSlot {
                    fx_type: h[o].clamp(11, 47),
                    depth: h[o + 1].min(100),
                    p: [h[o + 2], h[o + 3], h[o + 4], h[o + 5]],
                };
            }
            p.fx.geq.copy_from_slice(&h[32..39]);
            p.common.raw.copy_from_slice(&data[off + 40..off + 82]);
            for (s, src) in p.sources.iter_mut().enumerate().take(n_src) {
                let soff = off + 82 + s * 86;
                src.raw.copy_from_slice(&data[soff..soff + 86]);
            }
            // Additive kit pointers in `.KAA` are directly slot-indexed (`ptrs[1 + s]`).
            // Ignore any stale non-zero pointers on PCM or inactive slots (`s >= n_src`).
            for s in 0..n_src {
                if p.sources[s].is_additive() {
                    let aptr = read_u32(slot * 28 + (1 + s) * 4) as usize;
                    if aptr >= origin {
                        let aoff = aptr - origin;
                        if aoff >= DATA_START && aoff + 806 <= data.len() {
                            p.add_kits[s] = AdditiveKit::from_rom_block(&data[aoff..aoff + 806]);
                        }
                    }
                }
            }
            patches.push((slot, p));
        }
        patches
    }

    /// Generate only the 14-byte Kawai K5000 Single Parameter Change SysEx messages for
    /// parameters that actually differ from `prev` (fast & glitch-free for Randomize / Undo).
    pub fn diff_sysex_stream(&self, prev: &SinglePatch) -> Vec<u8> {
        let mut out = Vec::with_capacity(2048);
        if self.fx.algorithm != prev.fx.algorithm {
            out.extend_from_slice(&sysex_fx_alg(self.fx.algorithm));
        }
        if self.fx.reverb_type != prev.fx.reverb_type {
            out.extend_from_slice(&sysex_reverb(0, self.fx.reverb_type));
        }
        if self.fx.reverb_wet != prev.fx.reverb_wet {
            out.extend_from_slice(&sysex_reverb(1, self.fx.reverb_wet));
        }
        for i in 0..4 {
            if self.fx.reverb_p[i] != prev.fx.reverb_p[i] {
                out.extend_from_slice(&sysex_reverb((i + 2) as u8, self.fx.reverb_p[i]));
            }
        }
        for slot in 0..4 {
            let e = self.fx.efx[slot];
            let pe = prev.fx.efx[slot];
            if e.fx_type != pe.fx_type {
                out.extend_from_slice(&sysex_efx(slot as u8, 0, e.fx_type));
            }
            if e.depth != pe.depth {
                out.extend_from_slice(&sysex_efx(slot as u8, 1, e.depth));
            }
            for p in 0..4 {
                if e.p[p] != pe.p[p] {
                    out.extend_from_slice(&sysex_efx(slot as u8, (p + 2) as u8, e.p[p]));
                }
            }
        }
        for b in 0..7 {
            if self.fx.geq[b] != prev.fx.geq[b] {
                out.extend_from_slice(&sysex_geq(b as u8, self.fx.geq[b]));
            }
        }
        for i in 0..42 {
            if !COMMON_SR_ONLY.contains(&i) && self.common.raw[i] != prev.common.raw[i] {
                out.extend_from_slice(&sysex_common(i as u8, self.common.raw[i]));
            }
        }
        let n_src = self.common.num_sources() as usize;
        for s in 0..n_src {
            if self.sources[s].wave_id() != prev.sources[s].wave_id() {
                out.extend_from_slice(&sysex_source_wave(s as u8, self.sources[s].wave_id()));
            }
            for idx in 0..86 {
                if idx == src_idx::WAVE_MSB || idx == src_idx::WAVE_LSB {
                    continue;
                }
                if self.sources[s].raw[idx] != prev.sources[s].raw[idx] {
                    out.extend_from_slice(&sysex_source(
                        s as u8,
                        idx as u8,
                        self.sources[s].raw[idx],
                    ));
                }
            }
            if self.sources[s].is_additive() {
                let kit = &self.add_kits[s];
                let pkit = &prev.add_kits[s];
                for i in 0..36 {
                    if kit.params[i] != pkit.params[i] {
                        out.extend_from_slice(&sysex_add_common(s as u8, i as u8, kit.params[i]));
                    }
                }
                for h in 0..64 {
                    if kit.soft_harm[h] != pkit.soft_harm[h] {
                        out.extend_from_slice(&sysex_soft_harm(s as u8, h as u8, kit.soft_harm[h]));
                    }
                    if kit.loud_harm[h] != pkit.loud_harm[h] {
                        out.extend_from_slice(&sysex_loud_harm(s as u8, h as u8, kit.loud_harm[h]));
                    }
                }
                for b in 0..128 {
                    if kit.formant[b] != pkit.formant[b] {
                        out.extend_from_slice(&sysex_formant(s as u8, b as u8, kit.formant[b]));
                    }
                }
                for h in 0..64 {
                    let e = kit.harm_env[h];
                    let pe = pkit.harm_env[h];
                    if e != pe {
                        for stg in 0..4 {
                            if e.rate[stg] != pe.rate[stg] {
                                out.extend_from_slice(&sysex_harm_env(
                                    s as u8,
                                    h as u8,
                                    (stg * 2) as u8,
                                    e.rate[stg],
                                ));
                            }
                            if e.level[stg] != pe.level[stg] {
                                out.extend_from_slice(&sysex_harm_env(
                                    s as u8,
                                    h as u8,
                                    (stg * 2 + 1) as u8,
                                    e.level[stg],
                                ));
                            }
                        }
                        if e.loop_mode != pe.loop_mode {
                            out.extend_from_slice(&sysex_harm_env(
                                s as u8,
                                h as u8,
                                8,
                                e.loop_mode,
                            ));
                        }
                    }
                }
            }
        }
        out
    }

    /// Generate a sequence of real Kawai K5000 Single Parameter Change SysEx messages to push
    /// every editable parameter of this patch into the live FR30 `STMATE.SYS` engine.
    pub fn to_param_sysex_stream(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8192);
        // FX
        out.extend_from_slice(&sysex_fx_alg(self.fx.algorithm));
        out.extend_from_slice(&sysex_reverb(0, self.fx.reverb_type));
        out.extend_from_slice(&sysex_reverb(1, self.fx.reverb_wet));
        for (i, &rp) in self.fx.reverb_p.iter().enumerate() {
            out.extend_from_slice(&sysex_reverb((i + 2) as u8, rp));
        }
        for (slot, &e) in self.fx.efx.iter().enumerate() {
            out.extend_from_slice(&sysex_efx(slot as u8, 0, e.fx_type));
            out.extend_from_slice(&sysex_efx(slot as u8, 1, e.depth));
            for (p, &ep) in e.p.iter().enumerate() {
                out.extend_from_slice(&sysex_efx(slot as u8, (p + 2) as u8, ep));
            }
        }
        for (b, &gb) in self.fx.geq.iter().enumerate() {
            out.extend_from_slice(&sysex_geq(b as u8, gb));
        }
        // Common
        for (i, &cb) in self.common.raw[..COMMON_SR_ONLY.start].iter().enumerate() {
            out.extend_from_slice(&sysex_common(i as u8, cb));
        }
        // Sources + Additive Kits
        let n_src = self.common.num_sources() as usize;
        for s in 0..n_src {
            out.extend_from_slice(&sysex_source_wave(s as u8, self.sources[s].wave_id()));
            for (idx, &sb) in self.sources[s].raw.iter().enumerate() {
                if idx == src_idx::WAVE_MSB || idx == src_idx::WAVE_LSB {
                    continue;
                }
                out.extend_from_slice(&sysex_source(s as u8, idx as u8, sb));
            }
            if self.sources[s].is_additive() {
                let kit = &self.add_kits[s];
                for (i, &kp) in kit.params.iter().enumerate() {
                    out.extend_from_slice(&sysex_add_common(s as u8, i as u8, kp));
                }
                for h in 0..64 {
                    out.extend_from_slice(&sysex_soft_harm(s as u8, h as u8, kit.soft_harm[h]));
                    out.extend_from_slice(&sysex_loud_harm(s as u8, h as u8, kit.loud_harm[h]));
                }
                for (b, &fb) in kit.formant.iter().enumerate() {
                    out.extend_from_slice(&sysex_formant(s as u8, b as u8, fb));
                }
                for (h, &e) in kit.harm_env.iter().enumerate() {
                    for stg in 0..4 {
                        out.extend_from_slice(&sysex_harm_env(
                            s as u8,
                            h as u8,
                            (stg * 2) as u8,
                            e.rate[stg],
                        ));
                        out.extend_from_slice(&sysex_harm_env(
                            s as u8,
                            h as u8,
                            (stg * 2 + 1) as u8,
                            e.level[stg],
                        ));
                    }
                    out.extend_from_slice(&sysex_harm_env(s as u8, h as u8, 8, e.loop_mode));
                }
            }
        }
        out
    }
}

// --------------------------------------------------------------------------- Kawai K5000 SysEx encoders

#[inline]
pub fn sysex_msg(s1: u8, s2: u8, s3: u8, s4: u8, s5: u8, hi: u8, lo: u8) -> [u8; 14] {
    [
        0xF0,
        0x40,
        0x00,
        0x10,
        0x00,
        0x0A,
        s1 & 0x7F,
        s2 & 0x7F,
        s3 & 0x7F,
        s4 & 0x7F,
        s5 & 0x7F,
        hi & 0x7F,
        lo & 0x7F,
        0xF7,
    ]
}

#[inline]
pub fn sysex_common(idx: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x01, 0x00, 0x00, 0x00, idx, 0x00, val)
}
#[inline]
pub fn sysex_source(src: u8, idx: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x01, 0x01, src, 0x00, idx, 0x00, val)
}
#[inline]
pub fn sysex_source_wave(src: u8, wave_id: u16) -> [u8; 14] {
    sysex_msg(
        0x01,
        0x01,
        src,
        0x00,
        0x1C,
        ((wave_id >> 7) & 0x07) as u8,
        (wave_id & 0x7F) as u8,
    )
}
#[inline]
pub fn sysex_fx_alg(alg: u8) -> [u8; 14] {
    sysex_msg(0x03, 0x00, 0x00, 0x00, 0x00, 0x00, alg & 3)
}
#[inline]
pub fn sysex_reverb(sub5: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x03, 0x00, 0x01, 0x00, sub5, 0x00, val)
}
#[inline]
pub fn sysex_efx(slot: u8, sub5: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x03, 0x00, slot + 2, 0x00, sub5, 0x00, val)
}
#[inline]
pub fn sysex_geq(band: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x03, 0x01, 0x00, 0x00, band, 0x00, val)
}
#[inline]
pub fn sysex_add_common(src: u8, sub5: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x02, 0x40, src, 0x00, sub5, 0x00, val)
}
#[inline]
pub fn sysex_soft_harm(src: u8, h: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x02, 0x41, src, h, 0x00, 0x00, val)
}
#[inline]
pub fn sysex_loud_harm(src: u8, h: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x02, 0x42, src, h, 0x00, 0x00, val)
}
#[inline]
pub fn sysex_formant(src: u8, band: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x02, 0x43, src, band, 0x00, 0x00, val)
}
#[inline]
pub fn sysex_harm_env(src: u8, h: u8, field: u8, val: u8) -> [u8; 14] {
    sysex_msg(0x02, 0x44, src, h, field, 0x00, val)
}

// --------------------------------------------------------------------------- Bank A Factory Catalog Parser

/// Summary entry for the 64 Bank A factory patches stored inside `STMATE.SYS`.
#[derive(Debug, Clone)]
pub struct BankAEntry {
    pub index: u8,
    pub name: String,
    pub summary: String,
    pub patch: SinglePatch,
}

/// Extract all 64 Bank A factory patches straight from `STMATE.SYS` (for instant browser display
/// and complete Additive Kit readback alongside live Work RAM sync).
pub fn parse_bank_a_catalog(firmware: &[u8]) -> Vec<BankAEntry> {
    if firmware.len() < 0xE0000 {
        return Vec::new();
    }
    parse_packed_bank(firmware, BANK_A_FW_START, 64)
}

/// Walk `count` packed Single patches whose first Common block starts at `start` (the Bank A
/// layout used by `STMATE.SYS`, and by `K5000SR.SYS` at `0xA0E2C` with 100 patches).
pub fn parse_packed_bank(firmware: &[u8], start: usize, count: usize) -> Vec<BankAEntry> {
    let mut entries = Vec::with_capacity(count);

    // In `STMATE.SYS` Bank A, each Single Patch is stored as:
    //   FX/EQ(40 bytes) IMMEDIATELY BEFORE Common(42 bytes), followed by
    //   Sources(num_src * 86 bytes) + AddKits(num_add * 806 bytes).
    // `BANK_A_FW_START` (0xC0E2C) points to Common of Patch 0 (`PowerK5K`),
    // so Patch 0's 40-byte FX block is at `BANK_A_FW_START - 40`.
    let mut pos = start;
    for idx in 0..count.min(256) as u8 {
        if pos < 40 || pos + 42 + 86 >= firmware.len() {
            break;
        }
        let num_src = firmware[pos + 11].clamp(1, 6) as usize;
        let mut p = SinglePatch::default();

        // 40-byte FX/EQ block precedes Common by 40 bytes
        let h = &firmware[pos - 40..pos];
        p.fx.algorithm = h[1] & 3;
        p.fx.reverb_type = h[2].min(10);
        p.fx.reverb_wet = h[3].min(100);
        p.fx.reverb_p.copy_from_slice(&h[4..8]);
        for (i, slot) in p.fx.efx.iter_mut().enumerate() {
            let o = 8 + i * 6;
            *slot = EfxSlot {
                fx_type: h[o].clamp(11, 47),
                depth: h[o + 1].min(100),
                p: [h[o + 2], h[o + 3], h[o + 4], h[o + 5]],
            };
        }
        p.fx.geq.copy_from_slice(&h[32..39]);

        // 42-byte Common block
        p.common.raw.copy_from_slice(&firmware[pos..pos + 42]);
        let mut cur = pos + 42;
        let mut add_sources = Vec::new();
        for (s, src) in p.sources.iter_mut().enumerate().take(num_src) {
            if cur + 86 > firmware.len() {
                break;
            }
            src.raw.copy_from_slice(&firmware[cur..cur + 86]);
            if src.is_additive() {
                add_sources.push(s);
            }
            cur += 86;
        }
        // Additive Wave Kits (806 bytes each) follow Sources directly
        for &s in &add_sources {
            if cur + 806 <= firmware.len() {
                p.add_kits[s] = AdditiveKit::from_rom_block(&firmware[cur..cur + 806]);
                cur += 806;
            }
        }
        let name = p.name();
        let summary = p.source_summary();
        entries.push(BankAEntry {
            index: idx,
            name,
            summary,
            patch: p,
        });

        // Next patch's 40-byte FX block begins at `cur`, so its Common starts at `cur + 40`
        let mut next = cur + 40;
        let is_valid_hdr = |o: usize| -> bool {
            if o < 40 || o + 42 >= firmware.len() {
                return false;
            }
            let ns = firmware[o + 11];
            let mask = firmware[o + 12];
            let ok_ascii = firmware[o..o + 4].iter().all(|&b| (32..127).contains(&b));
            ok_ascii && (1..=6).contains(&ns) && mask <= 0x3F && firmware[o + 8] <= 127
        };
        if (idx as usize) + 1 < count && !is_valid_hdr(next) {
            for delta in 0..256usize {
                if is_valid_hdr(cur + delta) {
                    next = cur + delta;
                    break;
                }
            }
        }
        pos = next;
    }

    entries
}

/// An imported user bank (loaded from a `.KAA`, multi-patch `.SYX`, or `.ZIP` archive).
#[derive(Debug, Clone)]
pub struct ImportedBank {
    pub title: String,
    pub patches: Vec<SinglePatch>,
}

/// Result of importing a K5000 patch or bank file (`.kaa`, `.ka1`, `.syx`, or `.zip`).
/// "Effect destination list" of Kawai's K5000 MIDI implementation, 0..9.
pub const FX_CTRL_DEST_NAMES: [&str; 10] = [
    "EFX1 Dry/Wet",
    "EFX1 Para",
    "EFX2 Dry/Wet",
    "EFX2 Para",
    "EFX3 Dry/Wet",
    "EFX3 Para",
    "EFX4 Dry/Wet",
    "EFX4 Para",
    "REV Dry/Wet 1",
    "REV Dry/Wet 2",
];

/// Choose a keyzone-aware MIDI note for the header `AUDITION` button:
/// uses middle C (`60`) if any active enabled source covers it, otherwise the midpoint
/// of the first active enabled source's keyzone (clamped to `24..=96`).
pub fn audition_note_for_patch(patch: &SinglePatch) -> u8 {
    let n_src = (patch.common.num_sources() as usize).clamp(1, 6);
    let mut first_mid: Option<u8> = None;
    for s in 0..n_src {
        if !patch.common.is_src_enabled(s) {
            continue;
        }
        let lo = patch.sources[s].get(src_idx::ZONE_LO).min(127);
        let hi = patch.sources[s].get(src_idx::ZONE_HI).min(127);
        let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        if (lo..=hi).contains(&60) {
            return 60;
        }
        if first_mid.is_none() {
            first_mid = Some(((u16::from(lo) + u16::from(hi)) / 2).clamp(24, 96) as u8);
        }
    }
    first_mid.unwrap_or(60)
}

/// Sanitize a patch name for safe cross-platform `.syx` export filenames.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            ' ' => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '_' || c == '.');
    if trimmed.is_empty() {
        "k5000_patch".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_macos_zip_junk(entry_name: &str) -> bool {
    let norm = entry_name.replace('\\', "/");
    if norm
        .split('/')
        .any(|seg| seg.eq_ignore_ascii_case("__MACOSX"))
    {
        return true;
    }
    norm.rsplit('/')
        .next()
        .is_some_and(|fname| fname.starts_with("._"))
}

#[derive(Debug, Clone)]
pub enum ImportedPatches {
    Single(SinglePatch),
    Bank(ImportedBank),
}

/// Parse a Kawai K5000 patch or bank from `.kaa`, `.ka1`, `.syx`, or `.zip` bytes.
pub fn import_patch_or_bank(
    path: &std::path::Path,
    bytes: &[u8],
) -> Result<ImportedPatches, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("IMPORTED")
        .to_uppercase();

    // 1. ZIP archive containing `.kaa`, `.ka1`, and/or `.syx` files
    if ext == "zip" || bytes.starts_with(b"PK\x03\x04") {
        let cursor = std::io::Cursor::new(bytes);
        let mut archive =
            zip::ZipArchive::new(cursor).map_err(|e| format!("INVALID ZIP ARCHIVE: {e}"))?;
        let mut all_patches: Vec<SinglePatch> = Vec::new();
        let mut kaa_title: Option<String> = None;

        // First pass: prefer any `.kaa` bank inside the zip (ignoring macOS `__MACOSX/` and `._*` junk)
        for i in 0..archive.len() {
            let Ok(mut entry) = archive.by_index(i) else {
                continue;
            };
            if entry.is_dir() || is_macos_zip_junk(entry.name()) {
                continue;
            }
            let name_lower = entry.name().to_ascii_lowercase();
            if name_lower.ends_with(".kaa") {
                let mut buf = Vec::new();
                if std::io::Read::read_to_end(&mut entry, &mut buf).is_ok() {
                    let parsed = SinglePatch::parse_kaa_bank(&buf);
                    if !parsed.is_empty() {
                        kaa_title = std::path::Path::new(entry.name())
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_uppercase());
                        all_patches.extend(parsed.into_iter().map(|(_, p)| p));
                    }
                }
            }
        }
        // Second pass: collect `.ka1` and `.syx` files inside the zip if no `.kaa` found
        if all_patches.is_empty() {
            let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
            for i in 0..archive.len() {
                let Ok(mut entry) = archive.by_index(i) else {
                    continue;
                };
                if entry.is_dir() || is_macos_zip_junk(entry.name()) {
                    continue;
                }
                let name = entry.name().to_string();
                let low = name.to_ascii_lowercase();
                if low.ends_with(".ka1") || low.ends_with(".syx") {
                    let mut buf = Vec::new();
                    if std::io::Read::read_to_end(&mut entry, &mut buf).is_ok() {
                        entries.push((name, buf));
                    }
                }
            }
            entries.sort_by_key(|a| a.0.to_ascii_lowercase());
            // Sound sets often ship a bank dump next to the same patches as single files.
            // List the banks first, then only those other patches that no bank contains.
            let mut others: Vec<SinglePatch> = Vec::new();
            for (name, buf) in entries {
                if name.to_ascii_lowercase().ends_with(".syx") {
                    let (patches, has_block) = SinglePatch::parse_sysex_messages(&buf);
                    if has_block {
                        all_patches.extend(patches);
                    } else {
                        others.extend(patches);
                    }
                } else if let Some(p) = SinglePatch::from_ka1(&buf) {
                    others.push(p);
                }
            }
            others.retain(|p| !all_patches.contains(p));
            all_patches.append(&mut others);
        }
        return match all_patches.len() {
            0 => Err("NO VALID K5000 .KAA / .KA1 / .SYX PATCHES IN ZIP".into()),
            1 => Ok(ImportedPatches::Single(all_patches.remove(0))),
            _ => Ok(ImportedPatches::Bank(ImportedBank {
                title: kaa_title.unwrap_or(stem),
                patches: all_patches,
            })),
        };
    }

    // 2. Native `.KAA` bank file
    if ext == "kaa" {
        let parsed = SinglePatch::parse_kaa_bank(bytes);
        if !parsed.is_empty() {
            return Ok(ImportedPatches::Bank(ImportedBank {
                title: stem,
                patches: parsed.into_iter().map(|(_, p)| p).collect(),
            }));
        }
        return Err("INVALID OR EMPTY K5000 .KAA BANK".into());
    }

    // 3. Standard `.SYX` file: single dumps and/or whole-bank block dumps
    if ext == "syx" || bytes.first() == Some(&0xF0) {
        let mut parsed = SinglePatch::parse_sysex_stream(bytes);
        return match parsed.len() {
            0 => Err("INVALID K5000 .SYX FILE".into()),
            1 => Ok(ImportedPatches::Single(parsed.remove(0))),
            _ => Ok(ImportedPatches::Bank(ImportedBank {
                title: stem,
                patches: parsed,
            })),
        };
    }

    // 4. Native `.KA1` single patch (or content-sniffed fallback for `.kaa` / `.ka1`)
    if ext == "ka1" {
        if let Some(p) = SinglePatch::from_ka1(bytes) {
            return Ok(ImportedPatches::Single(p));
        }
        return Err("INVALID K5000 .KA1 SINGLE PATCH".into());
    }

    // Content sniff fallback
    let kaa = SinglePatch::parse_kaa_bank(bytes);
    if !kaa.is_empty() {
        return Ok(ImportedPatches::Bank(ImportedBank {
            title: stem,
            patches: kaa.into_iter().map(|(_, p)| p).collect(),
        }));
    }
    if let Some(p) = SinglePatch::from_ka1(bytes) {
        return Ok(ImportedPatches::Single(p));
    }
    Err("UNRECOGNISED K5000 FILE (USE .KAA, .KA1, .SYX OR .ZIP)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harm_env_rom_block_sysex_dump_and_diff_roundtrip() {
        let p1 = SinglePatch::default();
        let mut p2 = p1.clone();
        p2.add_kits[0].harm_env[5] = HarmonicEnv {
            rate: [111, 55, 33, 22],
            level: [60, 42, 18, 5],
            loop_mode: 2,
        };
        p2.add_kits[0].harm_env[12] = HarmonicEnv {
            rate: [120, 70, 50, 10],
            level: [63, 30, 15, 0],
            loop_mode: 1,
        };

        // 1. ROM block roundtrip preserves 6-bit levels AND loop_mode 1/2!
        let blk = p2.add_kits[0].to_rom_block();
        let back = AdditiveKit::from_rom_block(&blk);
        assert_eq!(back.harm_env[5], p2.add_kits[0].harm_env[5]);
        assert_eq!(back.harm_env[12], p2.add_kits[0].harm_env[12]);

        // 2. Full .syx dump roundtrip preserves harmonic envelopes + loop modes!
        let syx = p2.to_sysex_dump();
        let parsed = SinglePatch::from_sysex_dump(&syx).expect("valid sysex dump");
        assert_eq!(parsed.add_kits[0].harm_env[5], p2.add_kits[0].harm_env[5]);
        assert_eq!(parsed.add_kits[0].harm_env[12], p2.add_kits[0].harm_env[12]);

        // 3. diff_sysex_stream emits sysex_harm_env (s1=0x02, s2=0x44) for changed envelopes!
        let diff = p2.diff_sysex_stream(&p1);
        let harm_env_msgs: Vec<&[u8; 14]> = diff
            .as_chunks::<14>()
            .0
            .iter()
            .filter(|m| m[6] == 0x02 && m[7] == 0x44)
            .collect();
        assert!(
            harm_env_msgs.len() >= 10,
            "diff_sysex_stream must emit harmonic env SysEx messages, got {}",
            harm_env_msgs.len()
        );
        // Verify loop_mode=2 message for h=5 (field 8)
        assert!(harm_env_msgs
            .iter()
            .any(|m| m[8] == 0 && m[9] == 5 && m[10] == 8 && m[12] == 2));
        // Verify loop_mode=1 message for h=12 (field 8)
        assert!(harm_env_msgs
            .iter()
            .any(|m| m[8] == 0 && m[9] == 12 && m[10] == 8 && m[12] == 1));
    }

    #[test]
    fn ka1_and_kaa_bank_parse_slot_indexed_additive_kits_and_ignore_stale_ptrs() {
        // Patch 0: 3 sources — src0=PCM(#397), src1=ADD(512), src2=PCM(#392)
        let mut p0 = SinglePatch::default();
        p0.set_name("AmbientK");
        p0.common.raw[11] = 3;
        p0.common.raw[12] = 0b0000_0111;
        p0.sources[0].set_wave_id(397);
        p0.sources[1].set_wave_id(512);
        p0.sources[2].set_wave_id(392);
        p0.add_kits[1].loud_harm[0] = 117;
        p0.add_kits[1].loud_harm[7] = 88;
        p0.add_kits[1].formant[64] = 99;

        // Patch 1: 2 PCM sources (no additive), with a stale non-zero pointer in slot ptr[3]
        let mut p1 = SinglePatch::default();
        p1.set_name("AnaPad 1");
        p1.common.raw[11] = 2;
        p1.common.raw[12] = 0b0000_0011;
        p1.sources[0].set_wave_id(396);
        p1.sources[1].set_wave_id(396);

        // Verify .KA1 round-trip (raw SysEx body without F0..prog / F7)
        let syx0 = p0.to_sysex_dump();
        let ka1_bytes = &syx0[9..syx0.len() - 1];
        let parsed_ka1 = SinglePatch::from_ka1(ka1_bytes).expect("valid KA1");
        assert_eq!(parsed_ka1.name(), "AmbientK");
        assert_eq!(parsed_ka1.sources[0].wave_id(), 397);
        assert!(parsed_ka1.sources[1].is_additive());
        assert_eq!(parsed_ka1.add_kits[1].loud_harm[0], 117);
        assert_eq!(parsed_ka1.add_kits[1].loud_harm[7], 88);
        assert_eq!(parsed_ka1.add_kits[1].formant[64], 99);

        // Build a genuine .KAA bank file matching K5000W RAM layout (0x0032407C base)
        const BASE: u32 = 0x0032_407C;
        const DATA_START: usize = 0x0E04;
        let mut kaa = vec![0u8; DATA_START];
        let write_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_be_bytes());
        };
        let to_ptr = |off: usize| BASE + (off - DATA_START) as u32;

        // Slot 0: p0 header (40+42+3*86 = 340 bytes) + add_kits[1] (806 bytes)
        let p0_off = kaa.len();
        kaa.extend_from_slice(&ka1_bytes[..82 + 3 * 86]);
        let p0_add1_off = kaa.len();
        kaa.extend_from_slice(&p0.add_kits[1].to_rom_block());

        // Slot 1: p1 header (40+42+2*86 = 254 bytes)
        let syx1 = p1.to_sysex_dump();
        let p1_body = &syx1[9..syx1.len() - 1];
        let p1_off = kaa.len();
        kaa.extend_from_slice(&p1_body[..82 + 2 * 86]);

        let heap_end = to_ptr(kaa.len());
        write_u32(&mut kaa, 0x0E00, heap_end);
        // Slot 0 pointers: pt[0]=p0_off, pt[2]=p0_add1_off (slot-indexed for src 1!)
        write_u32(&mut kaa, 0, to_ptr(p0_off));
        write_u32(&mut kaa, 2 * 4, to_ptr(p0_add1_off));
        // Slot 1 pointers: pt[0]=p1_off, plus stale ptr in pt[3] pointing to heap_end
        write_u32(&mut kaa, 28, to_ptr(p1_off));
        write_u32(&mut kaa, 28 + 3 * 4, heap_end);

        let parsed = SinglePatch::parse_kaa_bank(&kaa);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, 0);
        assert_eq!(parsed[0].1.name(), "AmbientK");
        assert_eq!(parsed[0].1.sources[0].wave_id(), 397);
        assert!(parsed[0].1.sources[1].is_additive());
        assert_eq!(parsed[0].1.add_kits[1].loud_harm[0], 117);
        assert_eq!(parsed[0].1.add_kits[1].formant[64], 99);
        assert_eq!(parsed[1].0, 1);
        assert_eq!(parsed[1].1.name(), "AnaPad 1");
        assert_eq!(parsed[1].1.sources[0].wave_id(), 396);
        assert_eq!(parsed[1].1.sources[1].wave_id(), 396);

        // Verify import_patch_or_bank dispatch on .kaa
        let imp = import_patch_or_bank(std::path::Path::new("pad1.kaa"), &kaa).expect("import kaa");
        match imp {
            ImportedPatches::Bank(b) => {
                assert_eq!(b.title, "PAD1");
                assert_eq!(b.patches.len(), 2);
            }
            _ => panic!("expected Bank for .kaa"),
        }
    }

    #[test]
    fn sysex_dump_validates_k5000_single_header_and_helpers() {
        let p = SinglePatch::default();
        let mut syx = p.to_sysex_dump();
        assert!(SinglePatch::from_sysex_dump(&syx).is_some());
        // Wrong function byte (0x10 param change instead of 0x20 single dump) must be rejected
        syx[3] = 0x10;
        assert!(SinglePatch::from_sysex_dump(&syx).is_none());
        // Wrong sub-ID byte (data[6] != 0x00) and missing 0xF7 terminator must be rejected
        let mut syx_bad_sub = p.to_sysex_dump();
        syx_bad_sub[6] = 0x20;
        assert!(SinglePatch::from_sysex_dump(&syx_bad_sub).is_none());
        let mut syx_no_f7 = p.to_sysex_dump();
        syx_no_f7.pop();
        assert!(SinglePatch::from_sysex_dump(&syx_no_f7).is_none());
        // Exported SysEx payload bytes between F0 and F7 must all be strictly 7-bit (< 0x80)
        let mut dirty = p.clone();
        dirty.common.raw[10] = 0xFF;
        let clean_syx = dirty.to_sysex_dump();
        assert!(clean_syx[1..clean_syx.len() - 1].iter().all(|&b| b < 0x80));

        // Keyzone-aware audition note
        let mut split = SinglePatch::default();
        split.common.raw[11] = 1;
        split.common.raw[12] = 0x01;
        split.sources[0].set(src_idx::ZONE_LO, 72);
        split.sources[0].set(src_idx::ZONE_HI, 96);
        assert_eq!(audition_note_for_patch(&split), 84);
        split.sources[0].set(src_idx::ZONE_LO, 36);
        assert_eq!(audition_note_for_patch(&split), 60);

        // Filename sanitization
        assert_eq!(sanitize_filename("Lead/Pad: *1*"), "Lead_Pad___1");
        assert_eq!(sanitize_filename("   "), "k5000_patch");
        assert!(is_macos_zip_junk("__MACOSX/bank/._patch.kaa"));
        assert!(!is_macos_zip_junk("bank/patch.kaa"));
    }

    fn test_patch(name: &str, additive: &[bool]) -> SinglePatch {
        let mut p = SinglePatch::default();
        p.set_name(name);
        p.common.raw[11] = additive.len() as u8;
        for (s, &add) in additive.iter().enumerate() {
            p.sources[s].set_wave_id(if add { 512 } else { 396 });
            if add {
                p.add_kits[s].loud_harm[0] = 100 + s as u8;
            }
        }
        // Go through a single dump, so that parts a dump does not hold have default values.
        SinglePatch::from_sysex_dump(&p.to_sysex_dump()).unwrap()
    }

    fn body(p: &SinglePatch) -> Vec<u8> {
        let syx = p.to_sysex_dump();
        syx[9..syx.len() - 1].to_vec()
    }

    fn block_dump(bank: u8, tones: &[(usize, &SinglePatch)]) -> Vec<u8> {
        let mut syx = vec![0xF0, 0x40, 0x00, 0x21, 0x00, 0x0A, 0x00, bank];
        if bank != 1 {
            let mut map = [0u8; 19];
            for (slot, _) in tones {
                map[slot / 7] |= 1 << (slot % 7);
            }
            syx.extend(map);
        }
        for (_, p) in tones {
            syx.extend(body(p));
        }
        syx.push(0xF7);
        syx
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn import_names(file: &str, bytes: &[u8]) -> Vec<String> {
        match import_patch_or_bank(std::path::Path::new(file), bytes).unwrap() {
            ImportedPatches::Single(p) => vec![p.name()],
            ImportedPatches::Bank(b) => b.patches.iter().map(SinglePatch::name).collect(),
        }
    }

    #[test]
    fn block_dump_keeps_slots_across_map_gaps() {
        let a = test_patch("One", &[true, false, true]);
        let b = test_patch("Two", &[false, false]);
        let c = test_patch("Three", &[true; 6]);
        let tones = [(0, &a), (6, &b), (7, &c), (127, &a)];
        for bank in [0, 2, 3, 4] {
            let parsed = SinglePatch::parse_block_dump(&block_dump(bank, &tones));
            assert_eq!(parsed.len(), tones.len());
            for ((slot, p), (want_slot, want)) in parsed.iter().zip(&tones) {
                assert_eq!((slot, p), (want_slot, *want));
            }
        }
        // Not a bank of single patches
        assert!(SinglePatch::parse_block_dump(&block_dump(5, &tones)).is_empty());
        let mut combi = block_dump(0, &tones);
        combi[6] = 0x20;
        assert!(SinglePatch::parse_block_dump(&combi).is_empty());
        assert_eq!(
            import_names("bank.syx", &block_dump(0, &tones)),
            ["One", "Two", "Three", "One"]
        );
    }

    #[test]
    fn block_dump_of_pcm_bank_b_has_no_map() {
        let p = test_patch("Pcm", &[false, false]);
        let tones: Vec<_> = (69..116).map(|slot| (slot, &p)).collect();
        let parsed = SinglePatch::parse_block_dump(&block_dump(1, &tones));
        assert_eq!(parsed.len(), 47);
        assert_eq!((parsed[0].0, parsed[46].0), (69, 115));
        assert!(parsed.iter().all(|(_, q)| *q == p));
    }

    #[test]
    fn sysex_stream_mixes_single_and_block_dumps() {
        let a = test_patch("Single A", &[true, false]);
        let b = test_patch("Block B", &[false, true]);
        let c = test_patch("Block C", &[false, false]);
        let mut syx = a.to_sysex_dump();
        syx.extend([0x00, 0xF0, 0x7E, 0x00, 0x06, 0x01, 0xF7]); // unrelated message
        syx.extend(block_dump(0, &[(3, &b), (90, &c)]));
        syx.extend(a.to_sysex_dump());
        let names = ["Single A", "Block B", "Block C", "Single A"];
        assert_eq!(import_names("mix.syx", &syx), names);

        // A dump cut off in the middle does not take the next message with it
        let mut cut = block_dump(0, &[(0, &b), (1, &c)]);
        cut.truncate(cut.len() - 20);
        cut.extend(a.to_sysex_dump());
        assert_eq!(import_names("cut.syx", &cut), ["Block B", "Single A"]);
    }

    #[test]
    fn damaged_block_dumps_keep_only_the_good_leading_patches() {
        let a = test_patch("One", &[true, false]);
        let b = test_patch("Two", &[false, true]);
        let c = test_patch("Three", &[false, false]);
        let tones = [(2, &a), (5, &b), (9, &c)];
        let good = block_dump(0, &tones);
        let ends = [body(&a).len(), body(&b).len(), body(&c).len()].map({
            let mut end = 27;
            move |len| {
                end += len;
                end
            }
        });
        for len in 0..good.len() {
            let parsed = SinglePatch::parse_block_dump(&good[..len]);
            assert_eq!(parsed.len(), ends.iter().filter(|&&e| e <= len).count());
            assert!(parsed
                .iter()
                .zip(&tones)
                .all(|((slot, p), (s, q))| slot == s && p == *q));
        }

        // Map marks one slot too many, or one too few
        let mut syx = good.clone();
        syx[8 + 18] |= 0b10;
        assert_eq!(SinglePatch::parse_block_dump(&syx).len(), 3);
        let mut syx = good.clone();
        syx[8 + 1] = 0; // slot 9
        assert_eq!(SinglePatch::parse_block_dump(&syx).len(), 2);

        // Wrong source count in the second body: what follows cannot be located
        for n_src in [0, 1, 3, 6, 7, 0x7F, 0xFF] {
            let mut syx = good.clone();
            syx[ends[0] + 51] = n_src;
            let parsed = SinglePatch::parse_block_dump(&syx);
            assert_eq!(parsed, [(2, a.clone())], "n_src {n_src}");
        }

        // Any byte value anywhere must not panic
        for i in 0..good.len() {
            for v in [0x00, 0x7F, 0xF0, 0xF7, 0xFF] {
                let mut syx = good.clone();
                syx[i] = v;
                SinglePatch::parse_sysex_stream(&syx);
            }
        }
    }

    #[test]
    fn zip_with_bank_dump_and_its_singles_lists_each_patch_once() {
        let a = test_patch("One", &[true, false]);
        let b = test_patch("Two", &[false, false]);
        let c = test_patch("Extra", &[false, true]);
        let bank = block_dump(0, &[(0, &a), (1, &b)]);
        let (sa, sb, sc) = (a.to_sysex_dump(), b.to_sysex_dump(), c.to_sysex_dump());
        let zip = zip_of(&[
            ("Singles/A01.syx", &sa),
            ("Singles/A02.syx", &sb),
            ("Singles/A03.syx", &sc),
            ("Singles/A02.ka1", &body(&b)),
            ("Whole set.syx", &bank),
        ]);
        assert_eq!(import_names("set.zip", &zip), ["One", "Two", "Extra"]);

        // Without a bank dump, all files are listed, also equal ones
        let zip = zip_of(&[("1.syx", &sa), ("2.syx", &sb), ("3.syx", &sa)]);
        assert_eq!(import_names("set.zip", &zip), ["One", "Two", "One"]);
    }

    #[test]
    fn name_shows_unprintable_bytes_as_spaces_and_keeps_raw_data() {
        let mut p = SinglePatch::default();
        p.common.raw[..8].copy_from_slice(b"Ab\x7Fc\x7F\x7F\x7F\x7F");
        let parsed = SinglePatch::from_sysex_dump(&p.to_sysex_dump()).unwrap();
        assert_eq!(parsed.name(), "Ab c");
        assert_eq!(parsed.common.raw, p.common.raw);
    }
}
