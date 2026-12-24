//! Panasonic MN19412A effects DSP: an interpreter for the microcode that the K5000 OS uploads.
//!
//! The chip has no public datasheet. The instruction set was worked out from the OS's own programs, whose known
//! mathematics (biquads with unity DC gain, a sine polynomial whose coefficients sum to one, delay times in
//! milliseconds) fixes the meaning of each field.
//!
//! One 32-bit word per cycle:
//!
//! | bits   | field | meaning |
//! |--------|-------|---------|
//! | 31..24 | op    | ALU step, or a transfer / control operation when it is `00`, `10` or `C0` and above |
//! | 23..20 | bus   | what happens at the data address set by the *previous* word |
//! | 17     | k     | the coefficient field is a special selector, not a coefficient address |
//! | 16..9  | c     | coefficient RAM address, special selector, or (with bit 17) 9-bit jump target |
//! | 8..0   | a     | data RAM address; with bit 8 set, a signed 6-bit step from the previous one |
//!
//! `E2` repeats the block that follows it; bit 28 marks the last word of a repeated block or of a subroutine.
//!
//! ALU words advance a multiply pipeline: the product of one ALU word reaches the accumulator three ALU words later.
//! Data and delay RAM are circular; the base moves up by one every sample, so what is at `a` now is at `a - 1` in the
//! next sample.

mod trace;

use trace::Trace;

const PROGRAM_WORDS: usize = 512;
const COEFS: usize = 256;
const DATA_WORDS: usize = 256;
/// Each chip has two MSM514256B DRAMs: 128K words of 16 bits.
const DELAY_WORDS: usize = 2 << 16;
/// Cycles from an external read request until its data can be taken.
const EXT_READ_LATENCY: u32 = 9;
const MAX_CYCLES: u32 = 1024;
const CALL_DEPTH: usize = 8;
/// Samples a new program is interpreted for before it is worth translating: the OS sends programs piece by piece.
const SETTLE_SAMPLES: u8 = 64;

/// How the 16-bit cells of the coefficient RAM reach the 128K words of delay memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DelayMap {
    /// One word per cell; the upper half of the coefficient RAM addresses the second 64K. Both effect slots of a chip
    /// get the same delay addresses from the OS, and one slot alone can fill 64K.
    #[default]
    Banks,
    /// Two words per cell, so a cell is two samples of delay. The reverb program lays its lines out over all 64K
    /// cells at 22 cells per millisecond of pre-delay, and its decay times come out right only this way. What
    /// switches the chip to it is not known.
    Pairs,
}

/// Accumulator values are Q38 (Q23 data times Q15 coefficient).
const ACC_ONE: i64 = 1 << 38;
const DATA_MAX: i64 = (1 << 23) - 1;
const DATA_MIN: i64 = -(1 << 23);
const DATA_HALF: i64 = 1 << 22;

/// The chip's serial audio ports for one sample: left words come first.
#[derive(Debug, Default)]
pub struct StereoPorts {
    inputs: [[i32; 2]; 2],
    taken: [usize; 2],
    outputs: [[i32; 2]; 3],
    given: [usize; 3],
}

impl StereoPorts {
    pub fn new(inputs: [(i32, i32); 2]) -> Self {
        Self {
            inputs: inputs.map(|(l, r)| [l, r]),
            ..Self::default()
        }
    }

    pub fn outputs(&self) -> [(i32, i32); 3] {
        self.outputs.map(|[l, r]| (l, r))
    }

    fn take(&mut self, port: usize) -> i32 {
        let i = self.taken[port];
        self.taken[port] += 1;
        self.inputs[port].get(i).copied().unwrap_or(0)
    }

    fn give(&mut self, port: usize, value: i32) {
        if let Some(slot) = self.outputs[port].get_mut(self.given[port]) {
            *slot = value;
        }
        self.given[port] += 1;
    }
}

/// What a word does besides its bus phase and its address and coefficient fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Alu,
    /// Sets the data address, waits, or sets up the serial ports
    Plain,
    StoreCoef(StoreCoef),
    SetShift(i8),
    /// Takes the shift from the coefficient addressed last
    ShiftFromCoef,
    ExtRead,
    ExtWrite,
    Jump(Condition),
    Call,
    /// Runs the block after this word once more than the count
    Loop(u8),
    Unknown,
}

/// Coefficient of the previous ALU word's product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coef {
    Ram,
    HalfWithSign,
    Latch,
    LatchWrapped,
    Half,
    Operand,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreCoef {
    Immediate(i16),
    Latch,
    LatchLow,
    LatchWrapped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Condition {
    Always,
    Negative,
}

/// What happens at the data address set by the previous word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bus {
    Read,
    StoreLatch,
    StoreWrapped,
    StoreExternal,
    UseLatch,
    UseHalf,
    Output(u8),
    Input(u8),
}

/// A field update as `(old & keep) + add`, so that running a word needs no branch for it.
#[derive(Debug, Clone, Copy)]
struct Update {
    keep: u8,
    add: u8,
}

impl Update {
    const KEEP: Self = Self { keep: 0xFF, add: 0 };

    const fn set(value: u8) -> Self {
        Self {
            keep: 0,
            add: value,
        }
    }

    const fn step(by: i8) -> Self {
        Self {
            keep: 0xFF,
            add: by as u8,
        }
    }

    #[inline(always)]
    const fn apply(self, old: u8) -> u8 {
        (old & self.keep).wrapping_add(self.add)
    }
}

#[derive(Debug, Clone, Copy)]
struct Word {
    kind: Kind,
    bus: Bus,
    coef: Coef,
    /// Left shift of the product; the shift register applies when `variable` is set
    shift: u8,
    variable: bool,
    /// All ones to accumulate, zero to load
    accumulate: i8,
    /// Right shift of the accumulator before the product is added
    descend: u8,
    /// All ones to subtract the product
    negate: i8,
    max: bool,
    latch: bool,
    /// Last word of a repeated block or of a subroutine
    ends_block: bool,
    next_coef: Update,
    next_addr: Update,
    target: u16,
}

impl Word {
    fn decode(w: u32) -> Self {
        let [op, ..] = w.to_be_bytes();
        let special = w & (1 << 17) != 0;
        let c = (w >> 9) as u8;
        let alu = op < 0xC0 && op != 0 && op != 0x10;
        let external = matches!(op, 0xE6 | 0xE7);
        let bus = match (w >> 20) & 15 {
            _ if op >= 0xC0 && !external => Bus::Read,
            0x9 => Bus::StoreLatch,
            0xB => Bus::StoreWrapped,
            0x7 => Bus::StoreExternal,
            0x8 => Bus::UseLatch,
            0xE => Bus::UseHalf,
            port @ 0x4..=0x6 if w & (1 << 19) != 0 => Bus::Output(port as u8 - 4),
            0x3 if op != 0xE6 => Bus::Input(0),
            0x5 if op != 0xE6 => Bus::Input(1),
            _ => Bus::Read,
        };
        let coef = match c {
            _ if !special => Coef::Ram,
            0x00 | 0x01 => Coef::Ram,
            0x80 => Coef::Operand,
            0x82 => Coef::HalfWithSign,
            0x84 => Coef::Latch,
            0x86 => Coef::LatchWrapped,
            0x87 => Coef::Half,
            _ => Coef::Unknown,
        };
        let kind = match op {
            _ if alu => Kind::Alu,
            0x00 | 0x10 | 0xE5 | 0xEF => Kind::Plain,
            0xE2 => Kind::Loop(w as u8),
            0xE0 | 0xF0 if special && (w >> 20) & 15 == 14 => match c {
                0x84 => Kind::StoreCoef(StoreCoef::Latch),
                0x85 => Kind::StoreCoef(StoreCoef::LatchLow),
                0x86 => Kind::StoreCoef(StoreCoef::LatchWrapped),
                _ => Kind::Unknown,
            },
            0xE0 | 0xF0 => Kind::StoreCoef(StoreCoef::Immediate(w as u16 as i16)),
            0xE4 if special => Kind::ShiftFromCoef,
            0xE4 => Kind::SetShift(sign_extend_6(w as i32)),
            0xE6 => Kind::ExtWrite,
            0xE7 => Kind::ExtRead,
            0xC0 | 0xCD | 0xCE => Kind::Jump(Condition::Always),
            // The ensemble's LFO needs the same sense for all three: only then do its cells hold two sets of three phases
            0xC2 | 0xC3 | 0xC6 => Kind::Jump(Condition::Negative),
            0xD0 => Kind::Call,
            _ => Kind::Unknown,
        };
        let next_addr = match w & 511 {
            _ if !(alu || external || matches!(op, 0x00 | 0x10)) => Update::KEEP,
            a @ 0..256 => Update::set(a as u8),
            a @ 0x100..0x140 => Update::step(sign_extend_6(a as i32)),
            _ => Update::KEEP,
        };
        Self {
            kind,
            bus,
            coef,
            shift: match op & 3 {
                1 => 1,
                // Makes the emphasis filters of the reverb, chorus and phaser have unity gain at DC
                2 => 4,
                _ => 0,
            },
            variable: op & 3 == 3,
            accumulate: if op & 8 != 0 { -1 } else { 0 },
            descend: if op & 4 != 0 { 15 } else { 0 },
            negate: if op >> 6 == 1 { -1 } else { 0 },
            max: op >> 6 == 0,
            latch: op & 0x20 != 0,
            ends_block: op & 0x10 != 0 && (op < 0xC0 || op == 0xF0),
            next_coef: match c {
                _ if !(alu || external) => Update::KEEP,
                _ if !special => Update::set(c),
                1 if alu => Update::step(1),
                _ => Update::KEEP,
            },
            next_addr,
            target: ((w >> 9) & 511) as u16,
        }
    }
}

const fn shift_by(product: i64, by: i8) -> i64 {
    if by >= 0 {
        product << by
    } else {
        product >> -by
    }
}

const fn sign_extend_6(v: i32) -> i8 {
    ((v << 26) >> 26) as i8
}

#[derive(Debug, Clone, Copy, Default)]
struct Regs {
    acc: i64,
    latch: i64,
    products: [i64; 3],
    last_coef: u8,
    addr: u8,
    var_shift: i8,
}

impl Regs {
    #[inline(always)]
    fn latch_saturated(&self) -> i64 {
        (self.latch >> 15).clamp(DATA_MIN, DATA_MAX)
    }

    #[inline(always)]
    fn latch_coef(&self) -> i16 {
        (self.latch >> 23).clamp(-32768, 32767) as i16
    }

    const fn latch_coef_wrapped(&self) -> i16 {
        (self.latch >> 23) as i16
    }

    const fn latch_wrapped(&self) -> i64 {
        ((self.latch >> 15) << 40) >> 40
    }

    /// The sign is that of the wrapped data word.
    const fn is_negative(&self) -> bool {
        (self.acc >> 38) & 1 != 0
    }

    /// Coefficient that does not come from the coefficient RAM.
    #[inline(always)]
    fn special_coef(&self, coef: Coef, operand: i64) -> Option<i64> {
        Some(match coef {
            Coef::HalfWithSign if operand < 0 => -0x4000,
            Coef::HalfWithSign | Coef::Half => 0x4000,
            Coef::Latch => i64::from(self.latch_coef()),
            Coef::LatchWrapped => i64::from(self.latch_coef_wrapped()),
            Coef::Operand => operand >> 8,
            Coef::Ram | Coef::Unknown => return None,
        })
    }

    #[inline(always)]
    fn stored_coef(&self, what: StoreCoef) -> i16 {
        match what {
            StoreCoef::Immediate(v) => v,
            StoreCoef::Latch => self.latch_coef(),
            StoreCoef::LatchLow => ((self.latch >> 8) & 0x7FFF) as i16,
            StoreCoef::LatchWrapped => self.latch_coef_wrapped(),
        }
    }

    /// Feeds one product into the pipeline and takes the one that arrives into the accumulator.
    #[inline(always)]
    fn step(&mut self, w: &Word, issued: i64) {
        self.products = [self.products[1], self.products[2], issued];
        let mut product = self.products[0] << w.shift;
        if w.variable {
            product = shift_by(self.products[0], self.var_shift);
        }
        let acc = (self.acc & i64::from(w.accumulate)) >> w.descend;
        let negate = i64::from(w.negate);
        // A large variable shift can push a product out of range
        let sum = acc.wrapping_add((product ^ negate).wrapping_sub(negate));
        let next = if w.max { acc.max(product) } else { sum };
        self.acc = next.clamp(-(ACC_ONE << 8), ACC_ONE << 8);
        self.latch = if w.latch { self.acc } else { self.latch };
    }
}

/// Where the program is and where it will go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Flow {
    pc: usize,
    /// Target of a jump: one word after it still runs
    pending: Option<usize>,
    stack: [usize; CALL_DEPTH],
    depth: usize,
    /// First word of the block being repeated and how often it is still to run again
    repeat: Option<(usize, u8)>,
}

impl Flow {
    const fn new(pc: usize) -> Self {
        Self {
            pc,
            pending: None,
            stack: [0; CALL_DEPTH],
            depth: 0,
            repeat: None,
        }
    }

    /// Moves on from `w`; false at the end of the sample.
    #[inline(always)]
    fn advance(&mut self, w: &Word, negative: bool, stop: usize) -> bool {
        let next = self.pending.take();
        match w.kind {
            Kind::Jump(condition) if condition == Condition::Always || negative => {
                self.pending = Some(usize::from(w.target));
            }
            Kind::Call => {
                self.stack[self.depth % CALL_DEPTH] = self.pc + 2;
                self.depth += 1;
                self.pending = Some(usize::from(w.target));
            }
            Kind::Loop(times) => self.repeat = Some((self.pc + 1, times)),
            _ => {}
        }
        // There is no delay word after a return
        if w.ends_block {
            if let Some((first, left)) = self.repeat {
                self.pc = if left == 0 { self.pc + 1 } else { first };
                self.repeat = left.checked_sub(1).map(|left| (first, left));
                return true;
            }
            if self.depth == 0 {
                return false;
            }
            self.depth -= 1;
            self.pc = self.stack[self.depth % CALL_DEPTH];
        } else if let Some(next) = next {
            if next == stop {
                return false;
            }
            self.pc = next;
        } else {
            self.pc += 1;
        }
        true
    }
}

/// Everything the program can address.
#[derive(Clone)]
struct Memory {
    data: [i32; DATA_WORDS],
    delay: Vec<i16>,
    base: u32,
    delay_map: DelayMap,
    /// External reads under way: ready cycle and value, a ring from `ext_first` to `ext_next`
    ext: [(u32, i16); 16],
    ext_first: usize,
    ext_next: usize,
    ext_data: i16,
}

impl Memory {
    #[inline(always)]
    const fn read(&self, a: u8) -> i32 {
        self.data[(self.base as u8).wrapping_add(a) as usize]
    }

    #[inline(always)]
    const fn write(&mut self, a: u8, v: i32) {
        self.data[(self.base as u8).wrapping_add(a) as usize] = v;
    }

    /// Runs the bus phase and returns the operand of the previous ALU word's product.
    #[inline(always)]
    fn bus_phase(&mut self, r: &Regs, bus: Bus, cycle: u32, ports: &mut StereoPorts) -> i64 {
        match bus {
            Bus::Read => i64::from(self.read(r.addr)),
            Bus::StoreLatch => {
                let v = r.latch_saturated();
                self.write(r.addr, v as i32);
                v
            }
            Bus::StoreWrapped => {
                let v = r.latch_wrapped();
                self.write(r.addr, v as i32);
                v
            }
            Bus::StoreExternal => {
                while self.ext_first != self.ext_next && self.ext[self.ext_first % 16].0 <= cycle {
                    self.ext_data = self.ext[self.ext_first % 16].1;
                    self.ext_first += 1;
                }
                let v = i32::from(self.ext_data) << 8;
                self.write(r.addr, v);
                i64::from(v)
            }
            Bus::UseLatch => r.latch_saturated(),
            Bus::UseHalf => DATA_HALF,
            Bus::Output(port) => {
                ports.give(usize::from(port), r.latch_saturated() as i32);
                i64::from(self.read(r.addr))
            }
            Bus::Input(port) => {
                let v = ports.take(usize::from(port));
                self.write(r.addr, v);
                i64::from(v)
            }
        }
    }

    fn external_address(&self, coef: u8, cell: i16) -> usize {
        let cell = cell as u16;
        match self.delay_map {
            DelayMap::Banks => {
                usize::from(coef >> 7) << 16 | usize::from((self.base as u16).wrapping_add(cell))
            }
            DelayMap::Pairs => self.base.wrapping_add(u32::from(cell) << 1) as usize % DELAY_WORDS,
        }
    }

    #[inline(never)]
    fn external_read(&mut self, at: usize, cycle: u32) {
        self.ext[self.ext_next % 16] = (cycle + EXT_READ_LATENCY, self.delay[at]);
        self.ext_next += 1;
    }

    #[inline(never)]
    fn external_write(&mut self, at: usize, addr: u8) {
        let v = (self.read(addr) + 128) >> 8;
        self.delay[at] = v.min(32767) as i16;
    }
}

#[derive(Clone)]
pub struct Mn19412 {
    code: [Word; PROGRAM_WORDS],
    pub cram: [i16; COEFS],
    mem: Memory,
    regs: Regs,
    /// Program addresses of words that were run but not understood
    pub unknown: Vec<u16>,
    /// `None` when only the interpreter can run the program
    trace: Option<Trace>,
    settling: u8,
}

impl Default for Mn19412 {
    fn default() -> Self {
        Self {
            code: [Word::decode(0x00E3_0F80); PROGRAM_WORDS],
            cram: [0; COEFS],
            mem: Memory {
                data: [0; DATA_WORDS],
                delay: vec![0; DELAY_WORDS],
                base: 0,
                delay_map: DelayMap::default(),
                ext: [(0, 0); 16],
                ext_first: 0,
                ext_next: 0,
                ext_data: 0,
            },
            regs: Regs::default(),
            unknown: Vec::new(),
            trace: Some(Trace::default()),
            settling: SETTLE_SAMPLES,
        }
    }
}

#[cold]
fn note(unknown: &mut Vec<u16>, pc: usize) {
    let pc = pc as u16;
    if !unknown.contains(&pc) {
        unknown.push(pc);
    }
}

impl Mn19412 {
    pub fn new(delay_map: DelayMap) -> Self {
        let mut chip = Self::default();
        chip.mem.delay_map = delay_map;
        chip
    }

    pub const fn read(&self, a: u8) -> i32 {
        self.mem.read(a)
    }

    pub const fn write(&mut self, a: u8, v: i32) {
        self.mem.write(a, v);
    }

    pub const fn next_sample(&mut self) {
        self.mem.base = self.mem.base.wrapping_add(1);
    }

    pub fn load_program(&mut self, words: &[u32; PROGRAM_WORDS]) {
        self.code = words.map(Word::decode);
        self.unknown.clear();
        self.trace = Some(Trace::default());
        self.settling = SETTLE_SAMPLES;
    }

    /// Clears the data and delay memories.
    pub fn clear_audio(&mut self) {
        self.mem.data.fill(0);
        self.mem.delay.fill(0);
        self.mem.ext_data = 0;
        self.regs = Regs::default();
    }

    /// Runs one sample from `start`, until the program returns from its outermost level or jumps back to `stop`.
    /// Both have to stay the same for as long as the program does.
    pub fn run(&mut self, start: usize, stop: usize, ports: &mut StereoPorts) {
        if self.settling > 0 {
            self.settling -= 1;
        } else if let Some(trace) = &mut self.trace {
            if let Some(first) = trace.entry(&self.code, start, stop, &self.regs) {
                trace.run(first, &mut self.cram, &mut self.mem, &mut self.regs, ports);
                return;
            }
            self.trace = None;
        }
        self.interpret(start, stop, ports);
    }

    /// The reference for what a program does, one word at a time.
    fn interpret(&mut self, start: usize, stop: usize, ports: &mut StereoPorts) {
        let Self {
            code,
            cram,
            mem,
            regs,
            unknown,
            ..
        } = self;
        // In a local the registers can stay in machine registers
        let mut r = *regs;
        let mut flow = Flow::new(start);
        (mem.ext_first, mem.ext_next) = (0, 0);
        for cycle in 0..=MAX_CYCLES {
            if cycle == MAX_CYCLES {
                note(unknown, flow.pc);
                break;
            }
            flow.pc %= PROGRAM_WORDS;
            let w = &code[flow.pc];
            let operand = mem.bus_phase(&r, w.bus, cycle, ports);
            match w.kind {
                Kind::Alu => {
                    let coef = match w.coef {
                        Coef::Ram => i64::from(cram[usize::from(r.last_coef)]),
                        special => r.special_coef(special, operand).unwrap_or_else(|| {
                            note(unknown, flow.pc);
                            0
                        }),
                    };
                    r.step(w, operand * coef);
                }
                Kind::StoreCoef(what) => cram[usize::from(r.last_coef)] = r.stored_coef(what),
                Kind::SetShift(by) => r.var_shift = by,
                Kind::ShiftFromCoef => {
                    r.var_shift = sign_extend_6(i32::from(cram[usize::from(r.last_coef)]))
                }
                Kind::ExtRead => {
                    let at = mem.external_address(r.last_coef, cram[usize::from(r.last_coef)]);
                    mem.external_read(at, cycle);
                }
                Kind::ExtWrite => {
                    let at = mem.external_address(r.last_coef, cram[usize::from(r.last_coef)]);
                    mem.external_write(at, r.addr);
                }
                Kind::Plain | Kind::Jump(_) | Kind::Call | Kind::Loop(_) => {}
                Kind::Unknown => note(unknown, flow.pc),
            }
            r.last_coef = w.next_coef.apply(r.last_coef);
            r.addr = w.next_addr.apply(r.addr);
            if !flow.advance(w, r.is_negative(), stop) {
                break;
            }
        }
        *regs = r;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETURN: u32 = 0x10E3_0F80;
    const KEEP: u32 = 0x180;

    const fn alu(op: u32, coef: u32, addr: u32) -> u32 {
        op << 24 | coef << 9 | addr
    }

    fn run(chip: &mut Mn19412, words: &[u32], inputs: [(i32, i32); 2]) -> StereoPorts {
        let mut program = [RETURN; PROGRAM_WORDS];
        program[..words.len()].copy_from_slice(words);
        chip.load_program(&program);
        let mut ports = StereoPorts::new(inputs);
        chip.run(0, usize::MAX, &mut ports);
        assert!(chip.unknown.is_empty(), "{:?}", chip.unknown);
        ports
    }

    #[test]
    fn product_reaches_the_accumulator_three_alu_words_later() {
        let mut chip = Mn19412::default();
        chip.cram[1] = 0x4000;
        chip.write(5, 1000);
        // m5 * c1, two words to pass the pipeline, latch, store at m7
        run(
            &mut chip,
            &[
                5,
                alu(0x80, 1, KEEP),
                alu(0x80, 0, KEEP),
                alu(0x80, 0, KEEP),
                alu(0xA0, 0, 7),
                0x1090_0180,
            ],
            [(0, 0); 2],
        );
        assert_eq!(chip.read(7), 500);
    }

    #[test]
    fn repeated_block_runs_count_plus_one_times_with_relative_addresses() {
        let mut chip = Mn19412::default();
        chip.cram[1] = 0x4000;
        chip.write(5, 1000);
        run(
            &mut chip,
            &[
                5,
                alu(0x80, 1, KEEP),
                alu(0x80, 0, KEEP),
                alu(0x80, 0, KEEP),
                alu(0xA0, 0, 0x10),
                0xE2E0_0003,
                0x1090_0102, // store the latch, step the address by two, end of block
                RETURN,
            ],
            [(0, 0); 2],
        );
        let cells: Vec<i32> = (0x10..0x1A).map(|a| chip.read(a)).collect();
        assert_eq!(cells, [500, 0, 500, 0, 500, 0, 500, 0, 0, 0]);
    }

    #[test]
    fn both_halves_of_the_coefficient_ram_address_their_own_dram() {
        let mut chip = Mn19412::default();
        (chip.cram[1], chip.cram[0x81]) = (100, 100);
        chip.write(5, 77 << 8);
        let mut words = vec![
            5,
            alu(0x80, 1, KEEP),
            alu(0xE6, 1, KEEP),
            alu(0xE7, 0x81, KEEP),
            alu(0xE7, 0, KEEP),
        ];
        words.extend([0x00E3_0F80; 6]);
        // The first read is ready one word before the second
        words.extend([0x0000_0010, 0x0070_0011, 0x1070_0180]);
        run(&mut chip, &words, [(0, 0); 2]);
        assert_eq!((chip.read(0x10), chip.read(0x11)), (77 << 8, 0));
    }

    #[test]
    fn a_cell_is_one_sample_of_delay_in_banks_and_two_in_pairs() {
        for (map, samples) in [(DelayMap::Banks, 100), (DelayMap::Pairs, 200)] {
            let mut chip = Mn19412::new(map);
            // Across the end of the address range
            (chip.cram[1], chip.cram[2]) = (40, -60);
            let mut words = vec![
                5,
                alu(0x80, 1, KEEP),
                alu(0xE6, 2, KEEP),
                alu(0xE7, 0, KEEP),
            ];
            words.extend([0x00E3_0F80; 7]);
            words.extend([0x0000_0010, 0x1070_0180]);
            let heard = (0..300).find(|&n| {
                chip.write(5, if n == 0 { 77 << 8 } else { 0 });
                run(&mut chip, &words, [(0, 0); 2]);
                let out = chip.read(0x10);
                chip.next_sample();
                out != 0
            });
            assert_eq!(heard, Some(samples), "{map:?}");
        }
    }

    #[test]
    fn data_and_delay_memory_move_down_one_cell_per_sample() {
        let mut chip = Mn19412::default();
        chip.write(9, 42);
        chip.next_sample();
        assert_eq!(chip.read(8), 42);
    }

    #[test]
    fn conditional_jumps_follow_the_sign_of_the_accumulator() {
        for op in [0xC2, 0xC3, 0xC6] {
            for (value, result) in [(-1000, 0), (1000, 500)] {
                let mut chip = Mn19412::default();
                chip.cram[1] = 0x4000;
                chip.write(5, value);
                run(
                    &mut chip,
                    &[
                        5,
                        alu(0x80, 1, KEEP),
                        alu(0x80, 0, KEEP),
                        alu(0x80, 0, KEEP),
                        alu(0xA0, 0, 7),
                        alu(op, 8, 0) | 0x00E2_0000,
                        0x00E3_0F80, // delay word
                        0x1090_0180, // stores the latch when the jump is not taken
                        RETURN,
                    ],
                    [(0, 0); 2],
                );
                assert_eq!(chip.read(7), result, "{op:x} with {value}");
            }
        }
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        fn pick<T: Copy>(&mut self, from: &[T]) -> T {
            from[self.next() as usize % from.len()]
        }

        /// A word that means something; jumps go forward to `label`.
        fn word(&mut self, label: u32) -> u32 {
            // Few addresses, so that words get in each other's way
            let addr = self.pick(&[KEEP, 0x101, 0x13F, 0, 1, 2, 3, 250]);
            let coef = match self.next() % 4 {
                0 => 1 << 17 | self.pick(&[0u32, 1, 0x80, 0x82, 0x84, 0x86, 0x87]) << 9,
                _ => (self.next() % 6) << 9,
            };
            let bus = self.pick(&[0u32, 0, 0, 0, 0x9, 0x9, 0xB, 0x7, 0x8, 0xE, 3, 5]) << 20;
            let port = self.pick(&[4u32, 5, 6]) << 20 | 1 << 19;
            match self.next() % 24 {
                0 => 0xE700_0000 | (self.next() % 6) << 9 | addr,
                1 => 0xE600_0000 | (self.next() % 6) << 9 | addr,
                2 => 0xE040_0000 | self.next() & 0xFFFF,
                3 => 0xE0E2_0000 | self.pick(&[0x84u32, 0x85, 0x86]) << 9,
                4 => 0xE400_0000 | self.next() & 0x3F,
                5 => 0xE402_0000,
                6 => 0xC200_0000 | label << 9,
                7 => 0xC000_0000 | label << 9,
                8 | 9 => bus | coef | addr,
                10 => port | addr,
                _ => {
                    let op = self.pick(&[0x40u32, 0x80]) | self.next() & 0x2F;
                    let op = if self.next().is_multiple_of(8) {
                        op & 0x2F | 0x20
                    } else {
                        op
                    };
                    op << 24 | bus | coef | addr
                }
            }
        }
    }

    #[test]
    fn translated_programs_do_exactly_what_the_interpreter_does() {
        let mut random = Random(1);
        let mut translated = 0;
        for program in 0..400 {
            let mut code = [RETURN; PROGRAM_WORDS];
            for i in 0..150u32 {
                let label = i + 2 + random.next() % 12;
                code[i as usize] = random.word(label);
            }
            code[60] = 0xE200_0000 | (random.next() % 4);
            let map = random.pick(&[DelayMap::Banks, DelayMap::Pairs]);
            let mut fast = Mn19412::new(map);
            fast.load_program(&code);
            for c in &mut fast.cram {
                *c = random.next() as i16;
            }
            let mut slow = fast.clone();
            for sample in 0..300 {
                let mut input = || (random.next() << 8) as i32 >> 8;
                let inputs = [(input(), input()), (input(), input())];
                let (mut a, mut b) = (StereoPorts::new(inputs), StereoPorts::new(inputs));
                fast.run(0, 511, &mut a);
                slow.interpret(0, 511, &mut b);
                let at = format!("program {program}, sample {sample}");
                assert_eq!(a.outputs(), b.outputs(), "{at}");
                assert_eq!(fast.cram, slow.cram, "{at}");
                assert_eq!(fast.mem.data, slow.mem.data, "{at}");
                assert_eq!(fast.mem.ext_data, slow.mem.ext_data, "{at}");
                let state = |r: &Regs| (r.acc, r.latch, r.products[1], r.products[2], r.var_shift);
                assert_eq!(state(&fast.regs), state(&slow.regs), "{at}");
                fast.next_sample();
                slow.next_sample();
            }
            assert_eq!(fast.mem.delay, slow.mem.delay, "program {program}");
            translated += usize::from(fast.trace.is_some());
        }
        assert!(translated > 200, "only {translated} were translated");
    }
}
