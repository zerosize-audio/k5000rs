//! Fujitsu FR30 (MB91101) 32-bit big-endian RISC CPU emulator.
//! Semantics match the official Fujitsu FR30 / GNU binutils `fr30.cpu` specification.

pub trait MemoryBus {
    fn read_u8(&mut self, addr: u32) -> u8;
    fn read_u16(&mut self, addr: u32) -> u16;
    fn read_u32(&mut self, addr: u32) -> u32;
    fn write_u8(&mut self, addr: u32, val: u8);
    fn write_u16(&mut self, addr: u32, val: u16);
    fn write_u32(&mut self, addr: u32, val: u32);
    /// Fast instruction fetch hook (defaults to `read_u16`; Flash-backed buses override with 1-load slice lookup).
    #[inline(always)]
    fn fetch_u16(&mut self, addr: u32) -> u16 {
        self.read_u16(addr)
    }
    /// Returns true if a peripheral write raised an immediate interrupt requiring batch exit.
    #[inline(always)]
    fn irq_dirty(&self) -> bool {
        false
    }
    /// Optional trap hook for Boot ROM routines (e.g. Flash erase/write at 0x0C130C / 0x0C13B6).
    /// Returns true if handled (CPU executes an implicit RET).
    fn trap_call(&mut self, _pc: u32, _cpu: &mut Fr30) -> bool {
        false
    }
}

#[derive(Debug, Clone)]
pub struct Fr30 {
    pub r: [u32; 16], // R0..R15 (R15 mirrors active stack: SSP when s=0, USP when s=1)
    pub pc: u32,
    pub tbr: u32, // DR0: Table Base Register
    pub rp: u32,  // DR1: Return Pointer
    pub ssp: u32, // DR2: System Stack Pointer
    pub usp: u32, // DR3: User Stack Pointer
    pub mdh: u32, // DR4: Multiply/Divide High
    pub mdl: u32, // DR5: Multiply/Divide Low

    // Program Status (PS) fields
    pub c: bool,   // bit 0
    pub v: bool,   // bit 1
    pub z: bool,   // bit 2
    pub n: bool,   // bit 3
    pub i: bool,   // bit 4 (interrupt enable)
    pub s: bool,   // bit 5 (0 = SSP, 1 = USP)
    pub t: bool,   // bit 8 (trace)
    pub d0: bool,  // bit 9 (div step 0)
    pub d1: bool,  // bit 10 (div step 1)
    pub ilm: u8,   // bits 16..20 (interrupt level mask 0..31)

    // Delay slot pending target (0 = none)
    delay_target: u32,
    pub cycles: u64,
    pub halted: bool,
}

impl Default for Fr30 {
    fn default() -> Self {
        Self::new()
    }
}

impl Fr30 {
    pub fn new() -> Self {
        Self {
            r: [0; 16],
            pc: 0x0010_0410,
            tbr: 0x000F_FD00,
            rp: 0,
            ssp: 0x0037_FF00,
            usp: 0x0037_F000,
            mdh: 0,
            mdl: 0,
            c: false,
            v: false,
            z: false,
            n: false,
            i: false,
            s: false,
            t: false,
            d0: false,
            d1: false,
            ilm: 0x1F,
            delay_target: 0,
            cycles: 0,
            halted: false,
        }
    }

    pub fn reset(&mut self, entry_pc: u32, tbr: u32, ssp: u32) {
        *self = Self::new();
        self.pc = entry_pc;
        self.tbr = tbr;
        self.ssp = ssp;
        self.r[15] = ssp;
    }

    #[inline]
    pub fn get_ccr(&self) -> u8 {
        (self.c as u8)
            | ((self.v as u8) << 1)
            | ((self.z as u8) << 2)
            | ((self.n as u8) << 3)
            | ((self.i as u8) << 4)
            | ((self.s as u8) << 5)
    }

    #[inline]
    pub fn set_ccr(&mut self, val: u8) {
        self.c = (val & 0x01) != 0;
        self.v = (val & 0x02) != 0;
        self.z = (val & 0x04) != 0;
        self.n = (val & 0x08) != 0;
        self.i = (val & 0x10) != 0;
        let new_s = (val & 0x20) != 0;
        if new_s != self.s {
            if self.s {
                self.usp = self.r[15];
                self.r[15] = self.ssp;
            } else {
                self.ssp = self.r[15];
                self.r[15] = self.usp;
            }
            self.s = new_s;
        }
    }

    #[inline]
    pub fn get_ps(&self) -> u32 {
        (self.get_ccr() as u32)
            | ((self.t as u32) << 8)
            | ((self.d0 as u32) << 9)
            | ((self.d1 as u32) << 10)
            | (((self.ilm & 0x1F) as u32) << 16)
    }

    #[inline]
    pub fn set_ps(&mut self, val: u32) {
        self.set_ccr(val as u8);
        self.t = (val & (1 << 8)) != 0;
        self.d0 = (val & (1 << 9)) != 0;
        self.d1 = (val & (1 << 10)) != 0;
        self.ilm = ((val >> 16) & 0x1F) as u8;
    }

    #[inline]
    fn get_dr(&self, idx: usize) -> u32 {
        match idx {
            0 => self.tbr,
            1 => self.rp,
            2 => {
                if !self.s {
                    self.r[15]
                } else {
                    self.ssp
                }
            }
            3 => {
                if self.s {
                    self.r[15]
                } else {
                    self.usp
                }
            }
            4 => self.mdh,
            5 => self.mdl,
            _ => 0,
        }
    }

    #[inline]
    fn set_dr(&mut self, idx: usize, val: u32) {
        match idx {
            0 => self.tbr = val,
            1 => self.rp = val,
            2 => {
                self.ssp = val;
                if !self.s {
                    self.r[15] = val;
                }
            }
            3 => {
                self.usp = val;
                if self.s {
                    self.r[15] = val;
                }
            }
            4 => self.mdh = val,
            5 => self.mdl = val,
            _ => {}
        }
    }

    #[inline(always)]
    fn set_zn(&mut self, val: u32) {
        self.z = val == 0;
        self.n = (val as i32) < 0;
    }

    #[inline(always)]
    fn add_flags(&mut self, a: u32, b: u32, carry_in: u32) -> u32 {
        let sum64 = (a as u64) + (b as u64) + (carry_in as u64);
        let res = sum64 as u32;
        self.c = (sum64 >> 32) != 0;
        self.v = ((!(a ^ b) & (a ^ res)) & 0x8000_0000) != 0;
        self.set_zn(res);
        res
    }

    #[inline(always)]
    fn sub_flags(&mut self, a: u32, b: u32, borrow_in: u32) -> u32 {
        let diff64 = (a as u64).wrapping_sub(b as u64).wrapping_sub(borrow_in as u64);
        let res = diff64 as u32;
        // FR30 C flag on sub = borrow (1 if unsigned a < b + borrow_in)
        self.c = (a as u64) < (b as u64) + (borrow_in as u64);
        self.v = (((a ^ b) & (a ^ res)) & 0x8000_0000) != 0;
        self.set_zn(res);
        res
    }

    /// Trigger a hardware interrupt (vector 16..63, priority level 16..31).
    /// Returns true if accepted.
    pub fn raise_irq<B: MemoryBus>(&mut self, bus: &mut B, vec_num: u8, level: u8) -> bool {
        if !self.i || self.delay_target != 0 {
            return false;
        }
        // On FR30, lower numeric ILM = higher priority; interrupt accepted if level < ILM
        if level >= self.ilm {
            return false;
        }
        let ps = self.get_ps();
        let ret_pc = self.pc;
        // Switch to SSP if currently in USP
        if self.s {
            self.usp = self.r[15];
            self.r[15] = self.ssp;
            self.s = false;
        }
        // Push PS, then push PC onto SSP
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write_u32(self.r[15], ps);
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write_u32(self.r[15], ret_pc);
        self.ssp = self.r[15];

        self.ilm = level & 0x1F;
        // Vector address = TBR + 0x3FC - 4 * vec_num
        let vec_addr = self.tbr.wrapping_add(0x3FC - (vec_num as u32) * 4);
        self.pc = bus.read_u32(vec_addr);
        self.cycles += 6;
        true
    }

    #[inline(always)]
    fn eval_cc(&self, cc: u8) -> bool {
        match cc & 0xF {
            0x0 => true,                              // BRA
            0x1 => false,                             // BNO
            0x2 => self.z,                            // BEQ
            0x3 => !self.z,                           // BNE
            0x4 => self.c,                            // BC
            0x5 => !self.c,                           // BNC
            0x6 => self.n,                            // BN
            0x7 => !self.n,                           // BP
            0x8 => self.v,                            // BV
            0x9 => !self.v,                           // BNV
            0xA => self.v ^ self.n,                   // BLT
            0xB => !(self.v ^ self.n),                // BGE
            0xC => (self.v ^ self.n) || self.z,       // BLE
            0xD => !((self.v ^ self.n) || self.z),    // BGT
            0xE => self.c || self.z,                  // BLS
            0xF => !(self.c || self.z),               // BHI
            _ => unreachable!(),
        }
    }

    /// Execute up to `max_cycles` FR30 cycles in a tight register-resident loop,
    /// returning exact cycles elapsed (exiting immediately on `bus.irq_dirty()`).
    #[inline]
    pub fn run_batch<B: MemoryBus>(&mut self, bus: &mut B, max_cycles: u32) -> u32 {
        if self.halted {
            self.cycles += max_cycles as u64;
            return max_cycles;
        }
        let mut elapsed = 0u32;
        while elapsed < max_cycles {
            elapsed += self.step_unchecked(bus);
            if bus.irq_dirty() {
                break;
            }
        }
        self.cycles += elapsed as u64;
        elapsed
    }

    #[inline(always)]
    pub fn step<B: MemoryBus>(&mut self, bus: &mut B) -> u32 {
        if self.halted {
            return 1;
        }
        let cyc = self.step_unchecked(bus);
        self.cycles += cyc as u64;
        cyc
    }

    #[cold]
    #[inline(never)]
    fn unimplemented_opcode(w: u16, pc: u32) -> ! {
        panic!("Unimplemented FR30 opcode 0x{:04x} at PC=0x{:08x}", w, pc)
    }

    #[cold]
    #[inline(never)]
    fn exec_int<B: MemoryBus>(&mut self, bus: &mut B, b1: u8, next_pc: u32) -> u32 {
        let ps = self.get_ps();
        if self.s {
            self.usp = self.r[15];
            self.r[15] = self.ssp;
            self.s = false;
        }
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write_u32(self.r[15], ps);
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write_u32(self.r[15], next_pc);
        self.ssp = self.r[15];
        self.i = false;
        let vec_addr = self.tbr.wrapping_add(0x3FC - (b1 as u32) * 4);
        bus.read_u32(vec_addr)
    }

    #[cold]
    #[inline(never)]
    fn exec_reti<B: MemoryBus>(&mut self, bus: &mut B) -> u32 {
        let sp = if !self.s { self.r[15] } else { self.usp };
        let new_pc = bus.read_u32(sp);
        let new_ps = bus.read_u32(sp.wrapping_add(4));
        let new_sp = sp.wrapping_add(8);
        if !self.s {
            self.r[15] = new_sp;
            self.ssp = new_sp;
        } else {
            self.usp = new_sp;
            self.r[15] = new_sp;
        }
        self.set_ps(new_ps);
        new_pc
    }

    #[cold]
    #[inline(never)]
    fn exec_ldm_stm<B: MemoryBus>(&mut self, bus: &mut B, b0: u8, b1: u8) {
        match b0 {
            0x8C => {
                for bit in 0..8 {
                    if (b1 & (1 << bit)) != 0 {
                        self.r[bit] = bus.read_u32(self.r[15]);
                        self.r[15] = self.r[15].wrapping_add(4);
                    }
                }
            }
            0x8D => {
                for bit in 0..8 {
                    if (b1 & (1 << bit)) != 0 {
                        let val = bus.read_u32(self.r[15]);
                        self.r[8 + bit] = val;
                        if bit != 7 {
                            self.r[15] = self.r[15].wrapping_add(4);
                        }
                    }
                }
            }
            0x8E => {
                for bit in 0..8 {
                    if (b1 & (1 << bit)) != 0 {
                        self.r[15] = self.r[15].wrapping_sub(4);
                        bus.write_u32(self.r[15], self.r[7 - bit]);
                    }
                }
            }
            _ => {
                for bit in 0..8 {
                    if (b1 & (1 << bit)) != 0 {
                        let val = self.r[15 - bit];
                        self.r[15] = self.r[15].wrapping_sub(4);
                        bus.write_u32(self.r[15], val);
                    }
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn exec_div_op(&mut self, rj: usize, ri: usize) {
        match rj {
            0x4 => {
                self.d0 = (self.mdl as i32) < 0;
                self.d1 = self.d0 ^ ((self.r[ri] as i32) < 0);
                self.mdh = if self.d0 { 0xFFFF_FFFF } else { 0 };
            }
            0x5 => {
                self.d0 = false;
                self.d1 = false;
                self.mdh = 0;
            }
            0x6 => {
                let mut mdh = self.mdh << 1;
                if (self.mdl as i32) < 0 {
                    mdh |= 1;
                }
                let mut mdl = self.mdl << 1;
                let ri_val = self.r[ri];
                let (tmp, carry) = if self.d1 {
                    let s = (mdh as u64) + (ri_val as u64);
                    (s as u32, (s >> 32) != 0)
                } else {
                    let c = (mdh as u64) < (ri_val as u64);
                    (mdh.wrapping_sub(ri_val), c)
                };
                self.c = carry;
                if !((self.d0 ^ self.d1) ^ self.c) {
                    mdh = tmp;
                    mdl |= 1;
                }
                self.mdh = mdh;
                self.mdl = mdl;
                self.z = mdh == 0;
            }
            _ => {
                let ri_val = self.r[ri];
                let (tmp, carry) = if self.d1 {
                    let s = (self.mdh as u64) + (ri_val as u64);
                    (s as u32, (s >> 32) != 0)
                } else {
                    let c = (self.mdh as u64) < (ri_val as u64);
                    (self.mdh.wrapping_sub(ri_val), c)
                };
                self.c = carry;
                if tmp == 0 {
                    self.z = true;
                    self.mdh = 0;
                } else {
                    self.z = false;
                }
            }
        }
    }

    #[inline(always)]
    fn step_unchecked<B: MemoryBus>(&mut self, bus: &mut B) -> u32 {
        let pc = self.pc;
        // Check Boot ROM call traps before fetching
        if pc < 0x0010_0000 && bus.trap_call(pc, self) {
            self.pc = self.rp;
            return 4;
        }

        let w = bus.fetch_u16(pc);
        let b0 = (w >> 8) as u8;
        let b1 = (w & 0xFF) as u8;
        let rj = ((b1 >> 4) & 0xF) as usize;
        let ri = (b1 & 0xF) as usize;

        // If we are executing a delay slot instruction, remember the pending jump
        let pending_jump = self.delay_target;
        self.delay_target = 0;

        let mut next_pc = pc.wrapping_add(2);
        let mut cyc: u32 = 1;

        match b0 {
            0x00 => self.r[ri] = bus.read_u32(self.r[rj].wrapping_add(self.r[13])), // LD @(R13,Rj),Ri
            0x01 => self.r[ri] = bus.read_u16(self.r[rj].wrapping_add(self.r[13])) as u32, // LDUH
            0x02 => self.r[ri] = bus.read_u8(self.r[rj].wrapping_add(self.r[13])) as u32, // LDUB
            0x03 => self.r[ri] = bus.read_u32(self.r[15].wrapping_add((rj as u32) * 4)), // LD @(R15,u4*4),Ri
            0x04 => self.r[ri] = bus.read_u32(self.r[rj]), // LD @Rj,Ri
            0x05 => self.r[ri] = bus.read_u16(self.r[rj]) as u32, // LDUH @Rj,Ri
            0x06 => self.r[ri] = bus.read_u8(self.r[rj]) as u32, // LDUB @Rj,Ri
            0x07 => match rj {
                0x0 => {
                    let v = bus.read_u32(self.r[15]);
                    if ri != 15 {
                        self.r[15] = self.r[15].wrapping_add(4);
                    }
                    self.r[ri] = v;
                }
                0x1 => {
                    let v = self.r[ri];
                    self.set_ps(v);
                }
                0x8 => {
                    let v = bus.read_u32(self.r[15]);
                    self.r[15] = self.r[15].wrapping_add(4);
                    self.set_dr(ri, v);
                }
                0x9 => {
                    let v = bus.read_u32(self.r[15]);
                    self.r[15] = self.r[15].wrapping_add(4);
                    self.set_ps(v);
                }
                _ => panic!("Unimplemented FR30 opcode 0x{:04x} at PC=0x{:08x}", w, pc),
            },
            0x08 => self.r[13] = bus.read_u32((b1 as u32) * 4),
            0x09 => self.r[13] = bus.read_u16((b1 as u32) * 2) as u32,
            0x0A => self.r[13] = bus.read_u8(b1 as u32) as u32,
            0x0B => {
                let v = bus.read_u32((b1 as u32) * 4);
                self.r[15] = self.r[15].wrapping_sub(4);
                bus.write_u32(self.r[15], v);
            }
            0x0C => {
                let v = bus.read_u32((b1 as u32) * 4);
                bus.write_u32(self.r[13], v);
                self.r[13] = self.r[13].wrapping_add(4);
            }
            0x0D => {
                let v = bus.read_u16((b1 as u32) * 2);
                bus.write_u16(self.r[13], v);
                self.r[13] = self.r[13].wrapping_add(2);
            }
            0x0E => {
                let v = bus.read_u8(b1 as u32);
                bus.write_u8(self.r[13], v);
                self.r[13] = self.r[13].wrapping_add(1);
            }
            0x0F => {
                // ENTER #u10
                let u10 = (b1 as u32) * 4;
                let tmp = self.r[15].wrapping_sub(4);
                bus.write_u32(tmp, self.r[14]);
                self.r[14] = tmp;
                self.r[15] = self.r[15].wrapping_sub(u10);
                cyc = 2;
            }
            0x10 => bus.write_u32(self.r[rj].wrapping_add(self.r[13]), self.r[ri]),
            0x11 => bus.write_u16(self.r[rj].wrapping_add(self.r[13]), self.r[ri] as u16),
            0x12 => bus.write_u8(self.r[rj].wrapping_add(self.r[13]), self.r[ri] as u8),
            0x13 => bus.write_u32(self.r[15].wrapping_add((rj as u32) * 4), self.r[ri]),
            0x14 => bus.write_u32(self.r[rj], self.r[ri]),
            0x15 => bus.write_u16(self.r[rj], self.r[ri] as u16),
            0x16 => bus.write_u8(self.r[rj], self.r[ri] as u8),
            0x17 => match rj {
                0x0 => {
                    let tmp = self.r[ri];
                    self.r[15] = self.r[15].wrapping_sub(4);
                    bus.write_u32(self.r[15], tmp);
                }
                0x1 => self.r[ri] = self.get_ps(),
                0x8 => {
                    let tmp = self.get_dr(ri);
                    self.r[15] = self.r[15].wrapping_sub(4);
                    bus.write_u32(self.r[15], tmp);
                }
                0x9 => {
                    let tmp = self.get_ps();
                    self.r[15] = self.r[15].wrapping_sub(4);
                    bus.write_u32(self.r[15], tmp);
                }
                _ => panic!("Unimplemented FR30 opcode 0x{:04x} at PC=0x{:08x}", w, pc),
            },
            0x18 => bus.write_u32((b1 as u32) * 4, self.r[13]),
            0x19 => bus.write_u16((b1 as u32) * 2, self.r[13] as u16),
            0x1A => bus.write_u8(b1 as u32, self.r[13] as u8),
            0x1B => {
                let v = bus.read_u32(self.r[15]);
                bus.write_u32((b1 as u32) * 4, v);
                self.r[15] = self.r[15].wrapping_add(4);
            }
            0x1C => {
                let v = bus.read_u32(self.r[13]);
                bus.write_u32((b1 as u32) * 4, v);
                self.r[13] = self.r[13].wrapping_add(4);
            }
            0x1D => {
                let v = bus.read_u16(self.r[13]);
                bus.write_u16((b1 as u32) * 2, v);
                self.r[13] = self.r[13].wrapping_add(2);
            }
            0x1E => {
                let v = bus.read_u8(self.r[13]);
                bus.write_u8(b1 as u32, v);
                self.r[13] = self.r[13].wrapping_add(1);
            }
            0x1F => {
                next_pc = self.exec_int(bus, b1, next_pc);
                cyc = 6;
            }
            // R14-relative loads/stores (0x20..=0x7F)
            0x20..=0x2F => {
                let disp = (((b0 << 4) | (rj as u8)) as i8 as i32) * 4;
                self.r[ri] = bus.read_u32(self.r[14].wrapping_add(disp as u32));
            }
            0x30..=0x3F => {
                let disp = (((b0 << 4) | (rj as u8)) as i8 as i32) * 4;
                bus.write_u32(self.r[14].wrapping_add(disp as u32), self.r[ri]);
            }
            0x40..=0x4F => {
                let disp = (((b0 << 4) | (rj as u8)) as i8 as i32) * 2;
                self.r[ri] = bus.read_u16(self.r[14].wrapping_add(disp as u32)) as u32;
            }
            0x50..=0x5F => {
                let disp = (((b0 << 4) | (rj as u8)) as i8 as i32) * 2;
                bus.write_u16(self.r[14].wrapping_add(disp as u32), self.r[ri] as u16);
            }
            0x60..=0x6F => {
                let disp = ((b0 << 4) | (rj as u8)) as i8 as i32;
                self.r[ri] = bus.read_u8(self.r[14].wrapping_add(disp as u32)) as u32;
            }
            0x70..=0x7F => {
                let disp = ((b0 << 4) | (rj as u8)) as i8 as i32;
                bus.write_u8(self.r[14].wrapping_add(disp as u32), self.r[ri] as u8);
            }
            0x80 => {
                let addr = self.r[ri];
                let v = bus.read_u8(addr) & ((rj as u8) | 0xF0);
                bus.write_u8(addr, v);
            }
            0x81 => {
                let addr = self.r[ri];
                let v = bus.read_u8(addr) & (((rj as u8) << 4) | 0x0F);
                bus.write_u8(addr, v);
            }
            0x82 => {
                let res = self.r[ri] & self.r[rj];
                self.r[ri] = res;
                self.set_zn(res);
            }
            0x83 => {
                let ccr = self.get_ccr() & b1;
                self.set_ccr(ccr);
            }
            0x84 => {
                let addr = self.r[ri];
                let res = bus.read_u32(addr) & self.r[rj];
                self.set_zn(res);
                bus.write_u32(addr, res);
            }
            0x85 => {
                let addr = self.r[ri];
                let res = (bus.read_u16(addr) & (self.r[rj] as u16)) as i16 as i32 as u32;
                self.set_zn(res);
                bus.write_u16(addr, res as u16);
            }
            0x86 => {
                let addr = self.r[ri];
                let res = (bus.read_u8(addr) & (self.r[rj] as u8)) as i8 as i32 as u32;
                self.set_zn(res);
                bus.write_u8(addr, res as u8);
            }
            0x87 => self.ilm = b1 & 0x1F,
            0x88 => {
                let tmp = bus.read_u8(self.r[ri]) & (rj as u8);
                self.z = tmp == 0;
                self.n = false;
            }
            0x89 => {
                let tmp = (bus.read_u8(self.r[ri]) & ((rj as u8) << 4)) as i8;
                self.z = tmp == 0;
                self.n = tmp < 0;
            }
            0x8A => {
                let tmp = self.r[ri] as u8;
                self.r[ri] = bus.read_u8(self.r[rj]) as u32;
                bus.write_u8(self.r[rj], tmp);
            }
            0x8B => self.r[ri] = self.r[rj],
            0x8C..=0x8F => {
                self.exec_ldm_stm(bus, b0, b1);
                cyc = 4;
            }
            0x90 => {
                let addr = self.r[ri];
                let v = bus.read_u8(addr) | (rj as u8);
                bus.write_u8(addr, v);
            }
            0x91 => {
                let addr = self.r[ri];
                let v = bus.read_u8(addr) | ((rj as u8) << 4);
                bus.write_u8(addr, v);
            }
            0x92 => {
                let res = self.r[ri] | self.r[rj];
                self.r[ri] = res;
                self.set_zn(res);
            }
            0x93 => {
                let ccr = self.get_ccr() | b1;
                self.set_ccr(ccr);
            }
            0x94 => {
                let addr = self.r[ri];
                let res = bus.read_u32(addr) | self.r[rj];
                self.set_zn(res);
                bus.write_u32(addr, res);
            }
            0x95 => {
                let addr = self.r[ri];
                let res = (bus.read_u16(addr) | (self.r[rj] as u16)) as i16 as i32 as u32;
                self.set_zn(res);
                bus.write_u16(addr, res as u16);
            }
            0x96 => {
                let addr = self.r[ri];
                let res = (bus.read_u8(addr) | (self.r[rj] as u8)) as i8 as i32 as u32;
                self.set_zn(res);
                bus.write_u8(addr, res as u8);
            }
            0x97 => match rj {
                0x0 => next_pc = self.r[ri],
                0x1 => {
                    self.rp = next_pc;
                    next_pc = self.r[ri];
                }
                0x2 => next_pc = self.rp,
                0x3 => {
                    next_pc = self.exec_reti(bus);
                    cyc = 4;
                }
                0x4..=0x7 => self.exec_div_op(rj, ri),
                0x8 => self.r[ri] = (self.r[ri] as i8) as i32 as u32,
                0x9 => self.r[ri] = (self.r[ri] as u8) as u32,
                0xA => self.r[ri] = (self.r[ri] as i16) as i32 as u32,
                0xB => self.r[ri] = (self.r[ri] as u16) as u32,
                _ => Self::unimplemented_opcode(w, pc),
            },
            0x98 => {
                let addr = self.r[ri];
                let v = bus.read_u8(addr) ^ (rj as u8);
                bus.write_u8(addr, v);
            }
            0x99 => {
                let addr = self.r[ri];
                let v = bus.read_u8(addr) ^ ((rj as u8) << 4);
                bus.write_u8(addr, v);
            }
            0x9A => {
                let res = self.r[ri] ^ self.r[rj];
                self.r[ri] = res;
                self.set_zn(res);
            }
            0x9B => {
                // LDI:20 #i20, Ri
                let lo = bus.fetch_u16(pc.wrapping_add(2)) as u32;
                self.r[ri] = ((rj as u32) << 16) | lo;
                next_pc = pc.wrapping_add(4);
                cyc = 2;
            }
            0x9C => {
                let addr = self.r[ri];
                let res = bus.read_u32(addr) ^ self.r[rj];
                self.set_zn(res);
                bus.write_u32(addr, res);
            }
            0x9D => {
                let addr = self.r[ri];
                let res = (bus.read_u16(addr) ^ (self.r[rj] as u16)) as i16 as i32 as u32;
                self.set_zn(res);
                bus.write_u16(addr, res as u16);
            }
            0x9E => {
                let addr = self.r[ri];
                let res = (bus.read_u8(addr) ^ (self.r[rj] as u8)) as i8 as i32 as u32;
                self.set_zn(res);
                bus.write_u8(addr, res as u8);
            }
            0x9F => match rj {
                0x0 => self.delay_target = self.r[ri],
                0x1 => {
                    self.rp = pc.wrapping_add(4);
                    self.delay_target = self.r[ri];
                }
                0x2 => self.delay_target = self.rp,
                0x6 => {
                    if self.z {
                        self.mdl = self.mdl.wrapping_add(1);
                    }
                }
                0x7 => {
                    if self.d1 {
                        self.mdl = self.mdl.wrapping_neg();
                    }
                }
                0x8 => {
                    // LDI:32 #i32, Ri (2 fast Flash halfword fetches!)
                    let hi = bus.fetch_u16(pc.wrapping_add(2)) as u32;
                    let lo = bus.fetch_u16(pc.wrapping_add(4)) as u32;
                    self.r[ri] = (hi << 16) | lo;
                    next_pc = pc.wrapping_add(6);
                    cyc = 3;
                }
                0x9 => {
                    // LEAVE
                    self.r[15] = self.r[14].wrapping_add(4);
                    self.r[14] = bus.read_u32(self.r[15].wrapping_sub(4));
                }
                0xA => {} // NOP
                _ => panic!("Unimplemented FR30 opcode 0x{:04x} at PC=0x{:08x}", w, pc),
            },
            0xA0 => self.r[ri] = self.r[ri].wrapping_add(rj as u32),
            0xA1 => self.r[ri] = self.r[ri].wrapping_add(((rj as i32) - 16) as u32),
            0xA2 => self.r[ri] = self.r[ri].wrapping_add(self.r[rj]),
            0xA3 => {
                let s10 = (b1 as i8 as i32) * 4;
                self.r[15] = self.r[15].wrapping_add(s10 as u32);
            }
            0xA4 => self.r[ri] = self.add_flags(self.r[ri], rj as u32, 0),
            0xA5 => self.r[ri] = self.add_flags(self.r[ri], ((rj as i32) - 16) as u32, 0),
            0xA6 => self.r[ri] = self.add_flags(self.r[ri], self.r[rj], 0),
            0xA7 => {
                let cin = self.c as u32;
                self.r[ri] = self.add_flags(self.r[ri], self.r[rj], cin);
            }
            0xA8 => {
                let _ = self.sub_flags(self.r[ri], rj as u32, 0);
            }
            0xA9 => {
                let _ = self.sub_flags(self.r[ri], ((rj as i32) - 16) as u32, 0);
            }
            0xAA => {
                let _ = self.sub_flags(self.r[ri], self.r[rj], 0);
            }
            0xAB => {
                let prod = (self.r[rj] as u64) * (self.r[ri] as u64);
                self.mdl = prod as u32;
                self.mdh = (prod >> 32) as u32;
                self.n = (self.mdh as i32) < 0;
                self.z = prod == 0;
                self.v = self.mdh != 0;
                cyc = 5;
            }
            0xAC => self.r[ri] = self.sub_flags(self.r[ri], self.r[rj], 0),
            0xAD => {
                let bin = self.c as u32;
                self.r[ri] = self.sub_flags(self.r[ri], self.r[rj], bin);
            }
            0xAE => self.r[ri] = self.r[ri].wrapping_sub(self.r[rj]),
            0xAF => {
                let prod = (self.r[rj] as i32 as i64) * (self.r[ri] as i32 as i64);
                self.mdl = prod as u32;
                self.mdh = ((prod as u64) >> 32) as u32;
                self.n = (self.mdl as i32) < 0;
                self.z = prod == 0;
                self.v = prod > 0x7FFF_FFFF || prod < -0x8000_0000;
                cyc = 5;
            }
            0xB0 => {
                let sh = rj as u32;
                if sh != 0 {
                    self.c = (self.r[ri] & (1 << (sh - 1))) != 0;
                    self.r[ri] >>= sh;
                } else {
                    self.c = false;
                }
                self.set_zn(self.r[ri]);
            }
            0xB1 => {
                let sh = (rj as u32) + 16;
                self.c = (self.r[ri] & (1 << (sh - 1))) != 0;
                self.r[ri] >>= sh;
                self.set_zn(self.r[ri]);
            }
            0xB2 => {
                let sh = self.r[rj] & 0x1F;
                if sh != 0 {
                    self.c = (self.r[ri] & (1 << (sh - 1))) != 0;
                    self.r[ri] >>= sh;
                } else {
                    self.c = false;
                }
                self.set_zn(self.r[ri]);
            }
            0xB3 => {
                let v = self.r[ri];
                self.set_dr(rj, v);
            }
            0xB4 => {
                let sh = rj as u32;
                if sh != 0 {
                    self.c = (self.r[ri] & (1 << (32 - sh))) != 0;
                    self.r[ri] <<= sh;
                } else {
                    self.c = false;
                }
                self.set_zn(self.r[ri]);
            }
            0xB5 => {
                let sh = (rj as u32) + 16;
                self.c = (self.r[ri] & (1 << (32 - sh))) != 0;
                self.r[ri] <<= sh;
                self.set_zn(self.r[ri]);
            }
            0xB6 => {
                let sh = self.r[rj] & 0x1F;
                if sh != 0 {
                    self.c = (self.r[ri] & (1 << (32 - sh))) != 0;
                    self.r[ri] <<= sh;
                } else {
                    self.c = false;
                }
                self.set_zn(self.r[ri]);
            }
            0xB7 => self.r[ri] = self.get_dr(rj),
            0xB8 => {
                let sh = rj as u32;
                if sh != 0 {
                    self.c = (self.r[ri] & (1 << (sh - 1))) != 0;
                    self.r[ri] = ((self.r[ri] as i32) >> sh) as u32;
                } else {
                    self.c = false;
                }
                self.set_zn(self.r[ri]);
            }
            0xB9 => {
                let sh = (rj as u32) + 16;
                self.c = (self.r[ri] & (1 << (sh - 1))) != 0;
                self.r[ri] = ((self.r[ri] as i32) >> sh) as u32;
                self.set_zn(self.r[ri]);
            }
            0xBA => {
                let sh = self.r[rj] & 0x1F;
                if sh != 0 {
                    self.c = (self.r[ri] & (1 << (sh - 1))) != 0;
                    self.r[ri] = ((self.r[ri] as i32) >> sh) as u32;
                } else {
                    self.c = false;
                }
                self.set_zn(self.r[ri]);
            }
            0xBB => {
                let prod = (self.r[rj] & 0xFFFF) * (self.r[ri] & 0xFFFF);
                self.mdl = prod;
                self.n = (self.mdl as i32) < 0;
                self.z = self.mdl == 0;
                cyc = 3;
            }
            0xBC | 0xBD => self.r[ri] = self.r[ri].wrapping_add(4),
            0xBF => {
                let prod = ((self.r[rj] as i16) as i32) * ((self.r[ri] as i16) as i32);
                self.mdl = prod as u32;
                self.n = (self.mdl as i32) < 0;
                self.z = self.mdl == 0;
                cyc = 3;
            }
            0xBE => panic!("Unimplemented FR30 opcode 0x{:04x} at PC=0x{:08x}", w, pc),
            0xC0..=0xCF => {
                // LDI:8 #i8, Ri
                self.r[ri] = (((b0 & 0xF) << 4) | (rj as u8)) as u32;
            }
            0xD0..=0xDF => {
                // CALL / CALL:D rel12
                let raw11 = (((b0 & 0x07) as u16) << 8) | (b1 as u16);
                let disp = (((raw11 << 5) as i16) >> 5) as i32 * 2;
                let target = pc.wrapping_add(2).wrapping_add(disp as u32);
                if (b0 & 0x08) == 0 {
                    self.rp = pc.wrapping_add(2);
                    next_pc = target;
                } else {
                    self.rp = pc.wrapping_add(4);
                    self.delay_target = target;
                }
            }
            0xE0..=0xEF => {
                // Bcc rel9 (no delay slot)
                if self.eval_cc(b0) {
                    let disp = (b1 as i8 as i32) * 2;
                    next_pc = pc.wrapping_add(2).wrapping_add(disp as u32);
                }
            }
            0xF0..=0xFF => {
                // Bcc:D rel9 (with delay slot)
                if self.eval_cc(b0) {
                    let disp = (b1 as i8 as i32) * 2;
                    self.delay_target = pc.wrapping_add(2).wrapping_add(disp as u32);
                }
            }
        }

        // If this instruction was a delay slot, apply the pending jump now
        self.pc = if pending_jump != 0 {
            pending_jump
        } else {
            next_pc
        };
        cyc
    }
}
