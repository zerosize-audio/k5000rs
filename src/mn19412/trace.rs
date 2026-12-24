//! Turns an effects program into straight lists of the operations that matter, to run it in a fraction of the
//! interpreter's time with the same result to the bit.
//!
//! Nearly all of what the interpreter works out per word is the same for every sample: where control goes, the data and
//! coefficient addresses, which external read has arrived. Only a conditional jump depends on the sound. So a program
//! becomes a graph of [`Block`]s that end at one, and a block is entered only in the one [`State`] it was made for.

use super::{
    Bus, Coef, Condition, Flow, Kind, Memory, Regs, StereoPorts, StoreCoef, Word, ACC_ONE, COEFS,
    DATA_HALF, EXT_READ_LATENCY, MAX_CYCLES, PROGRAM_WORDS,
};
use std::collections::HashMap;

const MAX_BLOCKS: usize = 1024;
const ACC_LIMIT: i64 = ACC_ONE << 8;
/// Largest product: Q23 data times a Q15 coefficient.
const PRODUCT_MAX: i64 = 1 << 38;
/// At most two products are under way when a third is issued.
const TEMPS: usize = 4;

/// Everything about a point in the program that does not depend on the sound.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct State {
    flow: Flow,
    addr: u8,
    last_coef: u8,
    /// External reads under way: cycles until ready, and the slot that holds the value
    ext: Vec<(u32, u8)>,
    ext_next: u8,
    taken: [u8; 2],
    given: [u8; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Factor {
    Data(u8),
    Latch,
    Half,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sum {
    Set,
    Add,
    Subtract,
}

/// A data word times a coefficient, shifted left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Term {
    a: u8,
    c: u8,
    shift: u8,
}

/// Any accumulator step that is not a plain multiply and add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AccStep {
    temp: u8,
    shift: u8,
    variable: bool,
    accumulate: bool,
    descend: u8,
    negate: bool,
    max: bool,
    clamp: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Set(Term),
    Add(Term),
    Subtract(Term),
    /// The same with half of full scale for the data word
    Half {
        c: u8,
        shift: u8,
        sum: Sum,
    },
    /// The result also goes to the latch
    SetLatch(Term),
    AddLatch(Term),
    /// The result also goes to the latch and from there to a data address
    SetStore(Term, u8),
    AddStore(Term, u8),
    /// Two at once
    SetAdd(Term, Term),
    AddAdd(Term, Term),
    SetAddLatch(Term, Term),
    AddAddLatch(Term, Term),
    SetAddStore(Term, Term, u8),
    AddAddStore(Term, Term, u8),
    /// Takes a product that was formed before
    Take {
        temp: u8,
        shift: u8,
        sum: Sum,
    },
    TakeLatch {
        temp: u8,
        shift: u8,
        sum: Sum,
    },
    Acc(AccStep),
    /// The accumulator goes to the latch
    Latch,
    /// A product that has to be formed before it is used
    Mul {
        temp: u8,
        by: Factor,
        coef: Coef,
        c: u8,
    },
    /// Puts the products under way where the next block expects them
    Settle(u8, u8),
    StoreLatch(u8),
    StoreWrapped(u8),
    TakeExternal(u8),
    StoreExternal(u8),
    /// Both in one
    PassExternal {
        slot: u8,
        a: u8,
    },
    Output {
        port: u8,
        side: u8,
    },
    Input {
        port: u8,
        side: u8,
        a: u8,
    },
    StoreCoef {
        c: u8,
        what: StoreCoef,
    },
    SetShift(i8),
    ShiftFromCoef(u8),
    ExtRead {
        c: u8,
        slot: u8,
    },
    ExtWrite {
        c: u8,
        a: u8,
    },
}

#[derive(Debug, Clone, Copy)]
enum End {
    /// Next block if the accumulator is negative, and if it is not
    Branch(u16, u16),
    Return {
        addr: u8,
        last_coef: u8,
    },
}

#[derive(Debug, Clone)]
struct Block {
    ops: Box<[Op]>,
    end: End,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Trace {
    blocks: Vec<Block>,
    /// First block for each data and coefficient address that a sample can start with
    entries: Vec<((u8, u8), u16)>,
}

struct Builder<'a> {
    code: &'a [Word; PROGRAM_WORDS],
    stop: usize,
    blocks: Vec<Option<Block>>,
    /// Block and longest way to the end in cycles; `None` while the block is being made
    known: HashMap<State, Option<(u16, u32)>>,
}

impl Trace {
    /// Block to start in, made on first use. `None` if the program needs the interpreter: it does something unknown or
    /// may not end.
    pub(super) fn entry(
        &mut self,
        code: &[Word; PROGRAM_WORDS],
        start: usize,
        stop: usize,
        regs: &Regs,
    ) -> Option<usize> {
        let key = (regs.addr, regs.last_coef);
        if let Some((_, block)) = self.entries.iter().find(|e| e.0 == key) {
            return Some(usize::from(*block));
        }
        let mut builder = Builder {
            code,
            stop,
            blocks: std::mem::take(&mut self.blocks)
                .into_iter()
                .map(Some)
                .collect(),
            known: HashMap::new(),
        };
        let (first, longest) = builder.block(State {
            flow: Flow::new(start),
            addr: regs.addr,
            last_coef: regs.last_coef,
            ext: Vec::new(),
            ext_next: 0,
            taken: [0; 2],
            given: [0; 3],
        })?;
        if longest > MAX_CYCLES {
            return None;
        }
        self.blocks = builder.blocks.into_iter().collect::<Option<_>>()?;
        self.entries.push((key, first));
        Some(usize::from(first))
    }

    pub(super) fn run(
        &self,
        first: usize,
        cram: &mut [i16; COEFS],
        mem: &mut Memory,
        regs: &mut Regs,
        ports: &mut StereoPorts,
    ) {
        let mut r = *regs;
        let mut temps = [r.products[1], r.products[2], 0, 0];
        let mut ext = [0i16; 16];
        let mut block = &self.blocks[first];
        loop {
            for op in &block.ops {
                match *op {
                    Op::Set(t) => {
                        r.acc = t.product(mem, cram);
                    }
                    Op::SetLatch(t) => {
                        r.acc = t.product(mem, cram);
                        r.latch = r.acc;
                    }
                    Op::SetStore(t, to) => {
                        r.acc = t.product(mem, cram);
                        r.latch = r.acc;
                        mem.write(to, r.latch_saturated() as i32);
                    }
                    Op::Add(t) => {
                        r.acc += t.product(mem, cram);
                    }
                    Op::AddLatch(t) => {
                        r.acc += t.product(mem, cram);
                        r.latch = r.acc;
                    }
                    Op::AddStore(t, to) => {
                        r.acc += t.product(mem, cram);
                        r.latch = r.acc;
                        mem.write(to, r.latch_saturated() as i32);
                    }
                    Op::Subtract(t) => {
                        r.acc -= t.product(mem, cram);
                    }
                    Op::SetAdd(t, u) => {
                        r.acc = t.product(mem, cram) + u.product(mem, cram);
                    }
                    Op::SetAddLatch(t, u) => {
                        r.acc = t.product(mem, cram) + u.product(mem, cram);
                        r.latch = r.acc;
                    }
                    Op::SetAddStore(t, u, to) => {
                        r.acc = t.product(mem, cram) + u.product(mem, cram);
                        r.latch = r.acc;
                        mem.write(to, r.latch_saturated() as i32);
                    }
                    Op::AddAdd(t, u) => {
                        r.acc += t.product(mem, cram) + u.product(mem, cram);
                    }
                    Op::AddAddLatch(t, u) => {
                        r.acc += t.product(mem, cram) + u.product(mem, cram);
                        r.latch = r.acc;
                    }
                    Op::AddAddStore(t, u, to) => {
                        r.acc += t.product(mem, cram) + u.product(mem, cram);
                        r.latch = r.acc;
                        mem.write(to, r.latch_saturated() as i32);
                    }
                    Op::Half { c, shift, sum } => {
                        let product = DATA_HALF * i64::from(cram[usize::from(c)]);
                        r.acc = sum.apply(r.acc, product << shift);
                    }
                    Op::Take { temp, shift, sum } => {
                        r.acc = sum.apply(r.acc, temps[usize::from(temp) % TEMPS] << shift);
                    }
                    Op::TakeLatch { temp, shift, sum } => {
                        r.acc = sum.apply(r.acc, temps[usize::from(temp) % TEMPS] << shift);
                        r.latch = r.acc;
                    }
                    Op::Acc(step) => {
                        r.acc =
                            step.apply(r.acc, temps[usize::from(step.temp) % TEMPS], r.var_shift)
                    }
                    Op::Latch => r.latch = r.acc,
                    Op::Mul { temp, by, coef, c } => {
                        let operand = match by {
                            Factor::Data(a) => i64::from(mem.read(a)),
                            Factor::Latch => r.latch_saturated(),
                            Factor::Half => DATA_HALF,
                        };
                        let coef = match coef {
                            Coef::Ram => i64::from(cram[usize::from(c)]),
                            _ => r.special_coef(coef, operand).unwrap_or(0),
                        };
                        temps[usize::from(temp) % TEMPS] = operand * coef;
                    }
                    Op::Settle(a, b) => {
                        (temps[0], temps[1]) =
                            (temps[usize::from(a) % TEMPS], temps[usize::from(b) % TEMPS]);
                    }
                    Op::StoreLatch(a) => mem.write(a, r.latch_saturated() as i32),
                    Op::StoreWrapped(a) => mem.write(a, r.latch_wrapped() as i32),
                    Op::TakeExternal(slot) => mem.ext_data = ext[usize::from(slot) % 16],
                    Op::PassExternal { slot, a } => {
                        mem.ext_data = ext[usize::from(slot) % 16];
                        mem.write(a, i32::from(mem.ext_data) << 8);
                    }
                    Op::StoreExternal(a) => mem.write(a, i32::from(mem.ext_data) << 8),
                    Op::Output { port, side } => {
                        ports.outputs[usize::from(port)][usize::from(side)] =
                            r.latch_saturated() as i32;
                    }
                    Op::Input { port, side, a } => {
                        let input = ports.inputs[usize::from(port)].get(usize::from(side));
                        mem.write(a, input.copied().unwrap_or(0));
                    }
                    Op::StoreCoef { c, what } => cram[usize::from(c)] = r.stored_coef(what),
                    Op::SetShift(by) => r.var_shift = by,
                    Op::ShiftFromCoef(c) => {
                        r.var_shift = super::sign_extend_6(cram[usize::from(c)].into())
                    }
                    Op::ExtRead { c, slot } => {
                        ext[usize::from(slot) % 16] =
                            mem.delay[mem.external_address(c, cram[usize::from(c)])];
                    }
                    Op::ExtWrite { c, a } => {
                        mem.external_write(mem.external_address(c, cram[usize::from(c)]), a)
                    }
                }
            }
            match block.end {
                End::Branch(negative, other) => {
                    let next = if r.is_negative() { negative } else { other };
                    block = &self.blocks[usize::from(next)];
                }
                End::Return { addr, last_coef } => {
                    (r.addr, r.last_coef) = (addr, last_coef);
                    break;
                }
            }
        }
        r.products = [0, temps[0], temps[1]];
        *regs = r;
    }
}

impl Sum {
    #[inline(always)]
    const fn apply(self, acc: i64, product: i64) -> i64 {
        match self {
            Self::Set => product,
            Self::Add => acc + product,
            Self::Subtract => acc - product,
        }
    }
}

impl Term {
    #[inline(always)]
    fn product(self, mem: &Memory, cram: &[i16; COEFS]) -> i64 {
        (i64::from(mem.read(self.a)) * i64::from(cram[usize::from(self.c)])) << self.shift
    }
}

impl AccStep {
    #[inline(always)]
    fn apply(self, acc: i64, product: i64, var_shift: i8) -> i64 {
        let product = if self.variable {
            super::shift_by(product, var_shift)
        } else {
            product << self.shift
        };
        let acc = if self.accumulate {
            acc >> self.descend
        } else {
            0
        };
        let next = if self.max {
            acc.max(product)
        } else if self.negate {
            acc.wrapping_sub(product)
        } else {
            acc.wrapping_add(product)
        };
        if self.clamp {
            next.clamp(-ACC_LIMIT, ACC_LIMIT)
        } else {
            next
        }
    }
}

impl Builder<'_> {
    /// Makes the block that starts in `state` and all that can follow it.
    fn block(&mut self, state: State) -> Option<(u16, u32)> {
        if let Some(known) = self.known.get(&state) {
            // One that is still being made leads back to itself
            return *known;
        }
        if self.blocks.len() == MAX_BLOCKS {
            return None;
        }
        let id = self.blocks.len();
        self.blocks.push(None);
        self.known.insert(state.clone(), None);

        let mut s = state.clone();
        let mut ops = Vec::new();
        // Temporaries that hold the products under way, older first
        let mut under_way = [0u8, 1];
        let mut next_temp = 2u8;
        let mut cycles = 0;
        let (end, after) = loop {
            cycles += 1;
            if cycles > MAX_CYCLES {
                return None;
            }
            s.flow.pc %= PROGRAM_WORDS;
            let w = &self.code[s.flow.pc];
            let by = s.bus_phase(w.bus, &mut ops);
            let c = s.last_coef;
            let mut jump = None;
            match w.kind {
                Kind::Alu => {
                    if w.coef == Coef::Unknown {
                        return None;
                    }
                    ops.push(Op::Mul {
                        temp: next_temp,
                        by,
                        coef: w.coef,
                        c,
                    });
                    ops.push(Op::Acc(AccStep {
                        temp: under_way[0],
                        shift: w.shift,
                        variable: w.variable,
                        accumulate: w.accumulate != 0,
                        descend: w.descend,
                        negate: w.negate != 0,
                        max: w.max,
                        clamp: true,
                    }));
                    if w.latch {
                        ops.push(Op::Latch);
                    }
                    under_way = [under_way[1], next_temp];
                    next_temp = (next_temp + 1) % TEMPS as u8;
                }
                Kind::StoreCoef(what) => ops.push(Op::StoreCoef { c, what }),
                Kind::SetShift(by) => ops.push(Op::SetShift(by)),
                Kind::ShiftFromCoef => ops.push(Op::ShiftFromCoef(c)),
                Kind::ExtRead => {
                    if s.ext.len() == 16 {
                        return None;
                    }
                    let slot = s.ext_next;
                    ops.push(Op::ExtRead { c, slot });
                    s.ext.push((EXT_READ_LATENCY, slot));
                    s.ext_next = (slot + 1) % 16;
                }
                Kind::ExtWrite => ops.push(Op::ExtWrite { c, a: s.addr }),
                Kind::Jump(Condition::Negative) => jump = Some(w.target),
                Kind::Plain | Kind::Jump(Condition::Always) | Kind::Call | Kind::Loop(_) => {}
                Kind::Unknown => return None,
            }
            s.last_coef = w.next_coef.apply(s.last_coef);
            s.addr = w.next_addr.apply(s.addr);
            for (wait, _) in &mut s.ext {
                *wait = wait.saturating_sub(1);
            }
            let Some(_) = jump else {
                if s.flow.advance(w, false, self.stop) {
                    continue;
                }
                let (addr, last_coef) = (s.addr, s.last_coef);
                break (End::Return { addr, last_coef }, 0);
            };
            let mut taken = s.clone();
            let taken_goes_on = taken.flow.advance(w, true, self.stop);
            // A jump that is also the last word of the sample is not worth a special case
            if !taken_goes_on || !s.flow.advance(w, false, self.stop) {
                return None;
            }
            let (negative, a) = self.block(taken)?;
            let (other, b) = self.block(s)?;
            break (End::Branch(negative, other), a.max(b));
        };
        if under_way != [0, 1] {
            ops.push(Op::Settle(under_way[0], under_way[1]));
        }
        self.blocks[id] = Some(Block {
            ops: optimize(ops).into(),
            end,
        });
        let made = (id as u16, cycles + after);
        self.known.insert(state, Some(made));
        Some(made)
    }
}

impl State {
    /// Adds what the bus does in this word and returns the operand that it leaves for a product.
    fn bus_phase(&mut self, bus: Bus, ops: &mut Vec<Op>) -> Factor {
        let a = self.addr;
        match bus {
            Bus::Read => {}
            Bus::StoreLatch => ops.push(Op::StoreLatch(a)),
            Bus::StoreWrapped => ops.push(Op::StoreWrapped(a)),
            Bus::StoreExternal => {
                let ready = self.ext.iter().take_while(|e| e.0 == 0).count();
                if let Some((_, slot)) = self.ext.drain(..ready).next_back() {
                    ops.push(Op::TakeExternal(slot));
                }
                ops.push(Op::StoreExternal(a));
            }
            Bus::UseLatch => return Factor::Latch,
            Bus::UseHalf => return Factor::Half,
            Bus::Output(port) => {
                let side = &mut self.given[usize::from(port)];
                if *side < 2 {
                    ops.push(Op::Output { port, side: *side });
                    *side += 1;
                }
            }
            Bus::Input(port) => {
                let side = &mut self.taken[usize::from(port)];
                ops.push(Op::Input {
                    port,
                    side: *side,
                    a,
                });
                *side = (*side + 1).min(2);
            }
        }
        Factor::Data(a)
    }
}

fn optimize(mut ops: Vec<Op>) -> Vec<Op> {
    drop_unused(&mut ops);
    drop_needless_clamps(&mut ops);
    fuse_results(fuse_products(ops))
}

/// Removes products and accumulator steps whose result nothing takes.
fn drop_unused(ops: &mut Vec<Op>) {
    let (mut acc, mut latch) = (true, true);
    let mut temps = [true, true, false, false];
    let mut kept = Vec::with_capacity(ops.len());
    for &op in ops.iter().rev() {
        match op {
            Op::Acc(step) => {
                if !acc {
                    continue;
                }
                acc = step.accumulate;
                temps[usize::from(step.temp)] = true;
            }
            Op::Latch => {
                if !latch {
                    continue;
                }
                (acc, latch) = (true, false);
            }
            Op::Mul { temp, by, coef, .. } => {
                if !std::mem::take(&mut temps[usize::from(temp)]) {
                    continue;
                }
                latch |= by == Factor::Latch || matches!(coef, Coef::Latch | Coef::LatchWrapped);
            }
            Op::Settle(a, b) => {
                temps = [false; TEMPS];
                temps[usize::from(a)] = true;
                temps[usize::from(b)] = true;
            }
            Op::StoreLatch(_) | Op::StoreWrapped(_) | Op::Output { .. } | Op::StoreCoef { .. } => {
                latch = true;
            }
            _ => {}
        }
        kept.push(op);
    }
    kept.reverse();
    *ops = kept;
}

/// The accumulator is limited after every step, but it can only get there after many.
fn drop_needless_clamps(ops: &mut [Op]) {
    let mut bound = ACC_LIMIT;
    for op in ops {
        let Op::Acc(step) = op else { continue };
        let product = if step.variable {
            ACC_LIMIT
        } else {
            PRODUCT_MAX << step.shift
        };
        let acc = if step.accumulate {
            (bound >> step.descend) + 1
        } else {
            0
        };
        bound = acc + product;
        step.clamp = step.variable || bound > ACC_LIMIT;
        bound = bound.min(ACC_LIMIT);
    }
}

/// Forms a product where it is added, unless its data word or coefficient has changed by then.
fn fuse_products(mut ops: Vec<Op>) -> Vec<Op> {
    let mut fused = vec![false; ops.len()];
    for i in 0..ops.len() {
        let Op::Acc(step) = ops[i] else { continue };
        if step.variable || step.max || step.clamp || (step.accumulate && step.descend != 0) {
            continue;
        }
        let sum = match (step.accumulate, step.negate) {
            (false, false) => Sum::Set,
            (true, false) => Sum::Add,
            (true, true) => Sum::Subtract,
            (false, true) => continue,
        };
        let shift = step.shift;
        ops[i] = Op::Take {
            temp: step.temp,
            shift,
            sum,
        };
        // The temporary holds the product that was put there last
        let made = ops[..i]
            .iter()
            .rposition(|op| matches!(op, Op::Mul { temp, .. } if *temp == step.temp));
        let Some(m) = made else { continue };
        let (a, c) = match ops[m] {
            Op::Mul {
                by: Factor::Data(a),
                coef: Coef::Ram,
                c,
                ..
            } => (Some(a), c),
            Op::Mul {
                by: Factor::Half,
                coef: Coef::Ram,
                c,
                ..
            } => (None, c),
            _ => continue,
        };
        let changed = ops[m..i].iter().any(|op| match *op {
            Op::StoreLatch(to)
            | Op::StoreWrapped(to)
            | Op::StoreExternal(to)
            | Op::Input { a: to, .. } => Some(to) == a,
            Op::StoreCoef { c: to, .. } => to == c,
            _ => false,
        });
        // A block ends with its last products still under way
        let used_again = ops[i + 1..]
            .iter()
            .take_while(|op| !matches!(op, Op::Mul { temp, .. } if *temp == step.temp))
            .any(|op| match *op {
                Op::Acc(AccStep { temp, .. }) | Op::Take { temp, .. } => temp == step.temp,
                Op::Settle(x, y) => x == step.temp || y == step.temp,
                _ => false,
            });
        if !changed && !used_again {
            fused[m] = true;
            ops[i] = match (a, sum) {
                (None, _) => Op::Half { c, shift, sum },
                (Some(a), Sum::Set) => Op::Set(Term { a, c, shift }),
                (Some(a), Sum::Add) => Op::Add(Term { a, c, shift }),
                (Some(a), Sum::Subtract) => Op::Subtract(Term { a, c, shift }),
            };
        }
    }
    let mut fused = fused.into_iter();
    ops.retain(|_| !fused.next().unwrap_or(false));
    ops
}

/// Joins neighbours that often come together, to have fewer operations to tell apart.
fn fuse_results(ops: Vec<Op>) -> Vec<Op> {
    let mut joined: Vec<Op> = Vec::with_capacity(ops.len());
    for mut op in ops {
        if let Some(sum) = joined.pop_if(|sum| can_go_after(sum, &op)) {
            push_joined(&mut joined, op);
            op = sum;
        }
        push_joined(&mut joined, op);
    }
    joined
}

fn push_joined(ops: &mut Vec<Op>, mut op: Op) {
    while let Some(both) = ops.last().and_then(|last| join(*last, op)) {
        ops.pop();
        op = both;
    }
    ops.push(op);
}

/// Whether a sum may be formed after an external access that follows it, to be next to the rest of the sum.
fn can_go_after(sum: &Op, op: &Op) -> bool {
    let reads = |a| match sum {
        Op::Set(t) | Op::Add(t) | Op::Subtract(t) => t.a == a,
        Op::SetAdd(t, u) | Op::AddAdd(t, u) => t.a == a || u.a == a,
        _ => true,
    };
    let is_sum = matches!(
        sum,
        Op::Set(_) | Op::Add(_) | Op::Subtract(_) | Op::SetAdd(..) | Op::AddAdd(..)
    );
    is_sum
        && match *op {
            Op::ExtRead { .. } | Op::ExtWrite { .. } | Op::TakeExternal(_) => true,
            Op::StoreExternal(a) | Op::PassExternal { a, .. } => !reads(a),
            _ => false,
        }
}

fn join(first: Op, second: Op) -> Option<Op> {
    Some(match (first, second) {
        (Op::Set(t), Op::Add(u)) => Op::SetAdd(t, u),
        (Op::Set(t), Op::AddLatch(u)) => Op::SetAddLatch(t, u),
        (Op::Set(t), Op::AddStore(u, to)) => Op::SetAddStore(t, u, to),
        (Op::Add(t), Op::Add(u)) => Op::AddAdd(t, u),
        (Op::Add(t), Op::AddLatch(u)) => Op::AddAddLatch(t, u),
        (Op::Add(t), Op::AddStore(u, to)) => Op::AddAddStore(t, u, to),
        (Op::Set(t), Op::Latch) => Op::SetLatch(t),
        (Op::Add(t), Op::Latch) => Op::AddLatch(t),
        (Op::SetAdd(t, u), Op::Latch) => Op::SetAddLatch(t, u),
        (Op::AddAdd(t, u), Op::Latch) => Op::AddAddLatch(t, u),
        (Op::SetLatch(t), Op::StoreLatch(to)) => Op::SetStore(t, to),
        (Op::AddLatch(t), Op::StoreLatch(to)) => Op::AddStore(t, to),
        (Op::SetAddLatch(t, u), Op::StoreLatch(to)) => Op::SetAddStore(t, u, to),
        (Op::AddAddLatch(t, u), Op::StoreLatch(to)) => Op::AddAddStore(t, u, to),
        (Op::Take { temp, shift, sum }, Op::Latch) => Op::TakeLatch { temp, shift, sum },
        (Op::TakeExternal(slot), Op::StoreExternal(a)) => Op::PassExternal { slot, a },
        _ => return None,
    })
}
