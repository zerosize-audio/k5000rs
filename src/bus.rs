//! Kawai K5000W Memory Bus, MB91101 Peripherals & 3× Panasonic MN19412A (K016) I2C Capture.

use crate::fr30::{Fr30, MemoryBus};
use crate::synth::K5000Synth;
use std::collections::VecDeque;

/// CPU cycles from a K015 trigger to its "accepted" interrupt. The OS (0x1152CC) waits for that
/// interrupt before it keys the next voice, so this sets the offset between the sources of a note:
/// recordings of Squared and Pulse show 40 to 58 samples, 48 on average.
const K015_ACCEPT_CYCLES: u32 = 21_400;

/// Silicon-accurate state & bit-banged I2C receiver for one Panasonic MN19412A Effects DSP
/// (3 chips driven in parallel via MB91101 Port 0x0015 at I2C slave address 0x30).
#[derive(Debug, Clone)]
pub struct Mn19412DspState {
    pub pram: [u32; 512], // 512 × 32-bit DSP microcode instructions
    pub cram: [u16; 256], // 256 × 16-bit DSP coefficients
    pub ctrl: u16,        // 0x507D=stop, 0x507C=coeff load, 0x507E=run
    pub running: bool,
    pub i2c_transactions: u64,
    pub pram_writes: u64,
    pub cram_writes: u64,
    /// Program changed since the effects last took it over
    pub pram_dirty: bool,
    /// Coefficients the OS has written since; the running program changes its own copies of others
    pub cram_dirty: Vec<u8>,

    // Bit-banged I2C receiver state
    prev_scl: bool,
    prev_sda: bool,
    in_tx: bool,
    bit_count: u8,
    shift_byte: u8,
    tx_bytes: Vec<u8>,
}

impl Default for Mn19412DspState {
    fn default() -> Self {
        Self {
            pram: [0x00E3_0F80; 512], // MN19412A NOP instruction
            cram: [0u16; 256],
            ctrl: 0x507D,
            running: false,
            i2c_transactions: 0,
            pram_writes: 0,
            cram_writes: 0,
            pram_dirty: true,
            cram_dirty: (0..=255).collect(),
            prev_scl: true,
            prev_sda: true,
            in_tx: false,
            bit_count: 0,
            shift_byte: 0,
            tx_bytes: Vec::with_capacity(64),
        }
    }
}

impl Mn19412DspState {
    /// Update SDA/SCL pins from Port 0x0015; returns `true` if a DSP state/CRAM commit completed.
    #[inline]
    pub fn update_pins(&mut self, scl: bool, sda: bool) -> bool {
        let mut committed = false;

        // I2C START condition: SDA falling edge while SCL is HIGH
        if self.prev_scl && scl && self.prev_sda && !sda {
            self.in_tx = true;
            self.bit_count = 0;
            self.shift_byte = 0;
            self.tx_bytes.clear();
        }
        // I2C STOP condition: SDA rising edge while SCL is HIGH
        else if self.prev_scl && scl && !self.prev_sda && sda {
            if self.in_tx {
                committed = self.commit_transaction();
                self.in_tx = false;
            }
        }
        // Standard I2C: 8 data bits MSB-first + 9th ACK clock pulse (verified at 0x111994..0x111b52)
        else if self.in_tx && !self.prev_scl && scl {
            if self.bit_count < 8 {
                self.shift_byte = (self.shift_byte << 1) | (sda as u8);
                self.bit_count += 1;
                if self.bit_count == 8 {
                    self.tx_bytes.push(self.shift_byte);
                    self.shift_byte = 0;
                }
            } else {
                // 9th clock = ACK bit -> advance to next byte
                self.bit_count = 0;
            }
        }

        self.prev_scl = scl;
        self.prev_sda = sda;
        committed
    }

    fn commit_transaction(&mut self) -> bool {
        if self.tx_bytes.len() < 2 || self.tx_bytes[0] != 0x30 {
            return false;
        }
        self.i2c_transactions += 1;
        let cmd = self.tx_bytes[1];
        let payload = &self.tx_bytes[2..];

        match cmd {
            // 0x03: Control register (2 bytes: 0x507D stop, 0x507C coeff, 0x507E run)
            0x03 if payload.len() >= 2 => {
                self.ctrl = u16::from_be_bytes([payload[0], payload[1]]);
                self.running = (self.ctrl & 0x0003) == 0x0002; // 0x507E
                true
            }
            // 0x00: CRAM write (1 byte start addr + N × 16-bit words)
            0x00 if payload.len() >= 3 => {
                let mut addr = payload[0] as usize;
                for &chunk in payload[1..].as_chunks::<2>().0 {
                    if addr < self.cram.len() {
                        self.cram[addr] = u16::from_be_bytes(chunk);
                        self.cram_writes += 1;
                        self.cram_dirty.push(addr as u8);
                    }
                    addr = (addr + 1) & 0xFF;
                }
                true
            }
            // 0x05 / 0x0D: PRAM write (1 byte start addr + N × 32-bit instructions; 0x0D = upper 256)
            0x05 | 0x0D if payload.len() >= 5 => {
                let bank = if cmd == 0x0D { 256 } else { 0 };
                let mut addr = bank + (payload[0] as usize);
                for &chunk in payload[1..].as_chunks::<4>().0 {
                    if addr < self.pram.len() {
                        self.pram[addr] = u32::from_be_bytes(chunk);
                        self.pram_writes += 1;
                        self.pram_dirty = true;
                    }
                    addr = (addr + 1) & 0x1FF;
                }
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct K5000Bus {
    pub flash: Box<[u8; 0x10_0000]>, // 0x0010_0000 .. 0x001F_FFFF (1 MiB STMATE.SYS)
    pub flash_u16: Box<[u16; 0x8_0000]>, // Pre-byteswapped 512K × 16-bit Flash ROM (zero bounds check!)
    pub work_ram: Box<[u8; 0x10_0000]>, // 0x0030_0000 .. 0x003F_FFFF (1 MiB Work + User Patch SRAM)
    pub me1_ram: Box<[u8; 0x08_0000]>,  // 0x0020_0000 .. 0x0027_FFFF (512 KiB ME-1 Expansion RAM)
    pub boot_rom: Box<[u8; 0x04_0000]>, // 0x000C_0000 .. 0x000F_FFFF (256 KiB Mask ROM stub)
    pub style_rom: Box<[u8; 0x04_0000]>, // 0x0060_0000 .. 0x0063_FFFF (Demo/Style ROM stub)
    pub io: [u8; 0x800],                // 0x0000_0000 .. 0x0000_07FF (MB91101 internal I/O)
    pub k015_ram: [[u8; 0x100]; 2],     // 0x0009_0000 (Chip 0), 0x000B_0000 (Chip 1)
    pub k015_ctrl: [[u8; 4]; 2],        // 0x0008_0000 (Chip 0), 0x000A_0000 (Chip 1)
    pub k018_ram: Box<[u8; 0x02_0000]>, // 0x0080_0000 .. 0x0081_FFFF (128 KiB Additive ASIC)
    pub mn19412: [Mn19412DspState; 3],  // 3× Panasonic MN19412A Effects DSPs on Port 0x0015 I2C

    // Peripheral / Interrupt state
    pub midi_rx_queue: VecDeque<u8>,
    pub uart0_rdr: u8,
    pub uart0_rx_ready: bool,
    // Stateful MIDI parser tracking Note-On velocity in lockstep with FR30 UART0 RX consumption
    midi_running_status: u8,
    midi_in_sysex: bool,
    midi_data_expect: u8,
    midi_data_pos: u8,
    /// Cycles until each K015 reports its last trigger as accepted (ExtIRQ 1 and 2), 0 = idle
    k015_accept: [u32; 2],
    /// Triggers written during the current CPU batch, whose accept time starts at its end
    k015_triggered: [bool; 2],
    pub pending_ext_irq: u8, // bitmask for ExtIRQ 0..7 (mirrors EIRR 0x0094)
    pub timer0_pending: bool,
    pub timer0_cycles: u64,
    pub timer0_period_cycles: u64,
    /// Set whenever an immediate IRQ check is warranted (e.g. K015 trigger)
    pub irq_dirty: bool,
    /// Set when MN19412A I2C updates FX/CRAM so synth syncs from live Work RAM
    pub fx_dirty: bool,

    // Sound engine
    pub synth: K5000Synth,

    // Debug/instrumentation
    pub trace_io: bool,
    /// Writes to addresses no emulated device decodes (grouped by 256-byte page), for audits.
    pub unmapped_writes: std::collections::BTreeMap<u32, u64>,
    /// Full (addr, value) log of unmapped writes when `unmapped_log_on` is set.
    pub unmapped_log: Vec<(u32, u8)>,
    pub unmapped_log_on: bool,
    /// Debug tally of sound-chip writes: key -> (count, distinct values) (enabled by `chip_tally_on`).
    pub chip_tally: std::collections::BTreeMap<u32, (u64, std::collections::BTreeSet<u16>)>,
    pub chip_tally_on: bool,
    pub chip_log: Vec<(u32, u16, u32)>,
    pub last_fetch_pc: u32,
    pub k018_writes: u64,
    pub k015_writes: u64,
    pub lcd_writes: u64,
}

impl K5000Bus {
    pub fn new(firmware: Vec<u8>, sample_rate: f32) -> Self {
        assert_eq!(
            firmware.len(),
            0x10_0000,
            "STMATE.SYS must be exactly 1 MiB (1048576 bytes)"
        );
        let mut io = [0u8; 0x800];
        // Port 2/3 default high (active-low panel switches not pressed)
        io[0x002] = 0xFF;
        io[0x003] = 0xFF;
        // Port 0x15 I2C lines default idle HIGH
        io[0x015] = 0x3F;
        // UART0/1 TX ready (TDRE = bit 3 = 0x08)
        io[0x01C] = 0x08;
        io[0x020] = 0x08;

        let flash: Box<[u8; 0x10_0000]> = firmware.into_boxed_slice().try_into().unwrap();
        let flash_u16_vec: Vec<u16> = flash
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        let flash_u16: Box<[u16; 0x8_0000]> = flash_u16_vec.into_boxed_slice().try_into().unwrap();

        Self {
            flash,
            flash_u16,
            work_ram: vec![0u8; 0x10_0000].into_boxed_slice().try_into().unwrap(),
            me1_ram: vec![0u8; 0x08_0000].into_boxed_slice().try_into().unwrap(),
            boot_rom: vec![0u8; 0x04_0000].into_boxed_slice().try_into().unwrap(),
            style_rom: vec![0u8; 0x04_0000].into_boxed_slice().try_into().unwrap(),
            io,
            k015_ram: [[0u8; 0x100]; 2],
            k015_ctrl: [[0u8; 4]; 2],
            k018_ram: vec![0u8; 0x02_0000].into_boxed_slice().try_into().unwrap(),
            mn19412: [
                Mn19412DspState::default(),
                Mn19412DspState::default(),
                Mn19412DspState::default(),
            ],
            midi_rx_queue: VecDeque::new(),
            uart0_rdr: 0,
            uart0_rx_ready: false,
            midi_running_status: 0,
            midi_in_sysex: false,
            midi_data_expect: 0,
            midi_data_pos: 0,
            k015_accept: [0; 2],
            k015_triggered: [false; 2],
            pending_ext_irq: 0,
            timer0_pending: false,
            timer0_cycles: 0,
            // Reload timer 0 at reset; reprogrammed by `update_timer0_period`.
            timer0_period_cycles: 2 * 0x1_0000,
            irq_dirty: false,
            fx_dirty: true,
            synth: K5000Synth::new(sample_rate),
            trace_io: false,
            unmapped_writes: Default::default(),
            unmapped_log: Vec::new(),
            unmapped_log_on: false,
            chip_tally: std::collections::BTreeMap::new(),
            chip_tally_on: false,
            chip_log: Vec::new(),
            last_fetch_pc: 0,
            k018_writes: 0,
            k015_writes: 0,
            lcd_writes: 0,
        }
    }

    pub fn load_boot_rom(&mut self, data: &[u8]) {
        let len = data.len().min(self.boot_rom.len());
        self.boot_rom[..len].copy_from_slice(&data[..len]);
    }

    pub fn load_pcm_rom(&mut self, data: &[u8]) {
        self.synth.load_pcm_rom_bytes(data);
    }

    #[inline]
    pub fn push_midi(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.midi_rx_queue.push_back(b);
        }
        self.irq_dirty = true;
    }

    /// Track Note-On velocity in lockstep with bytes actually read by the FR30 from UART0 (`0x001D`),
    /// properly handling chords, multi-message buffers, running status, SysEx, and realtime bytes.
    #[inline]
    fn track_uart0_midi_byte(&mut self, b: u8) {
        if b >= 0xF8 {
            return;
        }
        if b == 0xF0 {
            self.midi_in_sysex = true;
            self.midi_running_status = 0;
            self.midi_data_expect = 0;
            self.midi_data_pos = 0;
            return;
        }
        if b == 0xF7 {
            self.midi_in_sysex = false;
            return;
        }
        if b >= 0x80 {
            self.midi_in_sysex = false;
            if b < 0xF0 {
                self.midi_running_status = b;
                self.midi_data_expect = match b & 0xF0 {
                    0xC0 | 0xD0 => 1,
                    _ => 2,
                };
            } else {
                self.midi_running_status = 0;
                self.midi_data_expect = match b {
                    0xF1 | 0xF3 => 1,
                    0xF2 => 2,
                    _ => 0,
                };
            }
            self.midi_data_pos = 0;
            return;
        }
        if self.midi_in_sysex || self.midi_data_expect == 0 {
            return;
        }
        if self.midi_data_pos == 0 {
            self.midi_data_pos = if self.midi_data_expect == 1 { 0 } else { 1 };
        } else {
            if (self.midi_running_status & 0xF0) == 0x90 && b > 0 {
                self.synth.last_midi_velocity = b;
            }
            self.midi_data_pos = 0;
        }
    }

    #[inline(always)]
    pub fn sync_fx(&mut self) {
        self.synth.fx.sync_from_work_ram(&*self.work_ram);
        self.synth.fx.sync_chips(&mut self.mn19412);
        self.fx_dirty = false;
    }

    /// Compute the maximum number of FR30 cycles that can safely execute before the next
    /// peripheral event (Reload Timer 0 edge, UART0 RX byte, or pending external IRQ),
    /// eliminating ~90% of redundant `tick_peripherals` calls while remaining cycle-exact!
    #[inline(always)]
    pub fn max_safe_batch_cycles(&self, cap: u32) -> u32 {
        let cap = self
            .k015_accept
            .iter()
            .filter(|&&c| c > 0)
            .fold(cap, |cap, &c| cap.min(c));
        if self.irq_dirty
            || self.timer0_pending
            || self.pending_ext_irq != 0
            || self.uart0_rx_ready
            || !self.midi_rx_queue.is_empty()
        {
            return cap.min(64);
        }
        let tmcsr0 = u16::from_be_bytes([self.io[0x036], self.io[0x037]]);
        if (tmcsr0 & 0x0002) != 0 {
            let rem = self.timer0_period_cycles.saturating_sub(self.timer0_cycles);
            (rem.max(1) as u32).min(cap)
        } else {
            cap
        }
    }

    /// Underflow period of reload timer 0 in peripheral clocks: `(TMRLR0 + 1) * prescaler`, with the
    /// prescaler from TMCSR0 bits 11..10 (2, 8 or 32). The OS (0x111E30) writes 5000 and /8, and its
    /// MIDI baud rate (U-TIMER 0 reload 19 = clock / 640) fixes the clock at 20 MHz: a 2.0004 ms tick.
    fn update_timer0_period(&mut self) {
        let reload = u64::from(u16::from_be_bytes([self.io[0x030], self.io[0x031]]));
        let prescaler = match (self.io[0x036] >> 2) & 3 {
            0 => 2,
            1 => 8,
            _ => 32,
        };
        self.timer0_period_cycles = (reload + 1) * prescaler;
    }

    /// Advance timers & deliver pending interrupts to the FR30 CPU.
    #[inline]
    pub fn tick_peripherals(&mut self, cpu: &mut Fr30, elapsed_cycles: u32) {
        self.synth.advance_cpu(elapsed_cycles);
        for (chip, left) in self.k015_accept.iter_mut().enumerate() {
            if std::mem::take(&mut self.k015_triggered[chip]) {
                *left = K015_ACCEPT_CYCLES;
            } else if *left > 0 {
                *left = left.saturating_sub(elapsed_cycles);
                if *left == 0 {
                    self.pending_ext_irq |= 0x02 << chip;
                    self.irq_dirty = true;
                }
            }
        }
        // 1. Reload Timer 0 (TMCSR0 at 0x036: bit 1 = CNTE, bit 3 = INTE)
        let tmcsr0 = u16::from_be_bytes([self.io[0x036], self.io[0x037]]);
        if (tmcsr0 & 0x0002) != 0 {
            self.timer0_cycles += elapsed_cycles as u64;
            if self.timer0_cycles >= self.timer0_period_cycles {
                self.timer0_cycles -= self.timer0_period_cycles;
                // Set UF (bit 2 = 0x0004)
                let new_csr = tmcsr0 | 0x0004;
                self.io[0x036] = (new_csr >> 8) as u8;
                self.io[0x037] = (new_csr & 0xFF) as u8;
                if (tmcsr0 & 0x0008) != 0 {
                    self.timer0_pending = true;
                }
            }
        }

        // 2. Feed next MIDI byte into UART0 RX if ready
        if !self.uart0_rx_ready {
            if let Some(b) = self.midi_rx_queue.pop_front() {
                self.uart0_rdr = b;
                self.uart0_rx_ready = true;
                // Set RDRF (bit 4 = 0x10) in SSR0 (0x01C)
                self.io[0x01C] |= 0x10;
            }
        }

        self.irq_dirty = false;

        // 3. Deliver highest-priority pending interrupt according to programmed MB91101 ICR levels
        // (lower ICR level = higher priority; ties broken by lower hardware vector number).
        if !cpu.i {
            return;
        }

        let mut best: Option<(u8, u8)> = None; // (icr_level, vector)
        let mut consider = |vec: u8, lvl: u8| {
            if lvl < cpu.ilm {
                let better = match best {
                    None => true,
                    Some((bl, bv)) => lvl < bl || (lvl == bl && vec < bv),
                };
                if better {
                    best = Some((lvl, vec));
                }
            }
        };

        let enir = self.io[0x095];
        let active_ext = self.pending_ext_irq & enir;
        if (active_ext & 0x02) != 0 {
            consider(19, self.io[0x403] & 0x1F);
        }
        if (active_ext & 0x04) != 0 {
            consider(20, self.io[0x404] & 0x1F);
        }
        if self.uart0_rx_ready && (self.io[0x01C] & 0x02) != 0 {
            consider(27, self.io[0x40B] & 0x1F);
        }
        if self.timer0_pending {
            consider(43, self.io[0x41B] & 0x1F);
        }

        if let Some((lvl, vec)) = best {
            if cpu.raise_irq(self, vec, lvl) && vec == 43 {
                self.timer0_pending = false;
            }
        }
    }

    #[inline(always)]
    fn handle_port15_write(&mut self, val: u8) {
        self.io[0x015] = val;
        // 3 parallel bit-banged I2C buses to Panasonic MN19412A DSPs (0x111994..0x111c2e):
        // DSP 0: SCL=bit0 (0x01), SDA=bit1 (0x02)
        // DSP 1: SCL=bit2 (0x04), SDA=bit3 (0x08)
        // DSP 2: SCL=bit4 (0x10), SDA=bit5 (0x20)
        let c0 = self.mn19412[0].update_pins((val & 0x01) != 0, (val & 0x02) != 0);
        let c1 = self.mn19412[1].update_pins((val & 0x04) != 0, (val & 0x08) != 0);
        let c2 = self.mn19412[2].update_pins((val & 0x10) != 0, (val & 0x20) != 0);
        if c0 || c1 || c2 {
            self.fx_dirty = true;
        }
    }

    #[cold]
    #[inline(never)]
    fn read_u8_slow(&mut self, addr: u32) -> u8 {
        match addr >> 20 {
            8 => {
                let off = (addr - 0x0080_0000) as usize;
                if off < 0x2_0000 {
                    self.k018_ram[off]
                } else {
                    0
                }
            }
            2 => {
                let off = (addr - 0x0020_0000) as usize;
                if off < 0x8_0000 {
                    self.me1_ram[off]
                } else {
                    0
                }
            }
            0 => match addr >> 16 {
                0 => {
                    let off = addr as usize;
                    if off >= 0x800 {
                        return 0;
                    }
                    match off {
                        0x0003 => 0xFF,
                        0x001A | 0x001B => 0x00,
                        0x001C => {
                            (self.io[0x01C] & 0x07)
                                | 0x08
                                | if self.uart0_rx_ready { 0x10 } else { 0 }
                        }
                        0x001D => {
                            self.uart0_rx_ready = false;
                            self.io[0x01C] &= !0x10;
                            let b = self.uart0_rdr;
                            self.track_uart0_midi_byte(b);
                            b
                        }
                        0x0020 => (self.io[0x020] & 0x07) | 0x08,
                        0x0094 => self.pending_ext_irq,
                        _ => self.io[off],
                    }
                }
                0x4 => 0x80,
                0x5 => 0x00,
                0x6 => {
                    if (addr & 1) == 1 {
                        0x0B
                    } else {
                        0x00
                    }
                }
                0x7 => 0x00,
                0x8 => {
                    if addr == 0x0008_009C {
                        0x00
                    } else {
                        self.k015_ctrl[0][(addr & 3) as usize]
                    }
                }
                0x9 => {
                    let off = (addr & 0xFF) as usize;
                    if off >= 0xFC {
                        let shift = (off - 0xFC) * 8;
                        ((self.synth.active_mask >> shift) & 0xFF) as u8
                    } else {
                        self.k015_ram[0][off]
                    }
                }
                0xA => self.k015_ctrl[1][(addr & 3) as usize],
                0xB => {
                    let off = (addr & 0xFF) as usize;
                    if off >= 0xFC {
                        let shift = (off - 0xFC) * 8;
                        (((self.synth.active_mask >> 32) >> shift) & 0xFF) as u8
                    } else {
                        self.k015_ram[1][off]
                    }
                }
                0xC..=0xF => self.boot_rom[(addr - 0x000C_0000) as usize],
                _ => 0x00,
            },
            6 => {
                let off = (addr - 0x0060_0000) as usize;
                if off < 0x4_0000 {
                    self.style_rom[off]
                } else {
                    0
                }
            }
            _ => 0x00,
        }
    }

    #[cold]
    #[inline(never)]
    fn read_u16_slow(&mut self, addr: u32) -> u16 {
        let o = (addr & 0xF_FFFF) as usize;
        if (addr >> 20) == 8 && o < 0x1_FFFF {
            return u16::from_be_bytes([self.k018_ram[o], self.k018_ram[o + 1]]);
        }
        let hi = self.read_u8(addr) as u16;
        let lo = self.read_u8(addr.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    #[cold]
    #[inline(never)]
    fn read_u32_slow(&mut self, addr: u32) -> u32 {
        let o = (addr & 0xF_FFFF) as usize;
        if (addr >> 20) == 8 && o <= 0x1_FFFC {
            let bytes: [u8; 4] = self.k018_ram[o..o + 4].try_into().unwrap();
            return u32::from_be_bytes(bytes);
        }
        let b0 = self.read_u8(addr) as u32;
        let b1 = self.read_u8(addr.wrapping_add(1)) as u32;
        let b2 = self.read_u8(addr.wrapping_add(2)) as u32;
        let b3 = self.read_u8(addr.wrapping_add(3)) as u32;
        (b0 << 24) | (b1 << 16) | (b2 << 8) | b3
    }

    #[cold]
    fn tally_chip(&mut self, addr: u32, val: u16, wide: bool) {
        // K018 control regs keep full address; K018 table area grouped per 0x100; K015 full address.
        // 16-bit writes are keyed with bit 30 set.
        let key = if (addr >> 20) == 8 && (addr & 0xF_FFFF) >= 0x300 {
            addr & !0xFF
        } else {
            addr
        };
        let key = if wide { key | 0x4000_0000 } else { key };
        if self.chip_log.len() < 4_000_000 {
            self.chip_log.push((
                if wide { addr | 0x4000_0000 } else { addr },
                val,
                self.last_fetch_pc,
            ));
        }
        let e = self.chip_tally.entry(key).or_default();
        e.0 += 1;
        if e.1.len() < 4096 {
            e.1.insert(val);
        }
    }

    fn note_unmapped(&mut self, addr: u32, val: u8) {
        *self.unmapped_writes.entry(addr & !0xFF).or_insert(0) += 1;
        if self.unmapped_log_on {
            self.unmapped_log.push((addr, val));
        }
    }

    #[cold]
    #[inline(never)]
    fn write_u8_slow(&mut self, addr: u32, val: u8) {
        if self.chip_tally_on && ((addr >> 20) == 8 || (0x8_0000..0xC_0000).contains(&addr)) {
            self.tally_chip(addr, val as u16, false);
        }
        match addr >> 20 {
            8 => {
                let off = (addr - 0x0080_0000) as usize;
                if off < 0x2_0000 {
                    self.k018_ram[off] = val;
                    self.k018_writes += 1;
                    if off < 0x300 {
                        self.synth.on_k018_ctrl_write(off & !1, &self.k018_ram[..]);
                    }
                }
            }
            2 => {
                let off = (addr - 0x0020_0000) as usize;
                if off < 0x8_0000 {
                    self.me1_ram[off] = val;
                }
            }
            0 => match addr >> 16 {
                0 => {
                    let off = addr as usize;
                    if off >= 0x800 {
                        return;
                    }
                    match off {
                        0x0015 => self.handle_port15_write(val),
                        0x0094 => {
                            self.pending_ext_irq &= val;
                            self.io[0x094] = self.pending_ext_irq;
                        }
                        0x0030 | 0x0031 => {
                            self.io[off] = val;
                            self.update_timer0_period();
                        }
                        0x0036 | 0x0037 => {
                            self.io[off] = val;
                            self.update_timer0_period();
                            if (self.io[0x037] & 0x04) == 0 {
                                self.timer0_pending = false;
                            }
                        }
                        _ => self.io[off] = val,
                    }
                }
                0x6 => {
                    self.lcd_writes += 1;
                }
                0x8 => {
                    if addr <= 0x0008_0003 {
                        let idx = (addr & 3) as usize;
                        self.k015_ctrl[0][idx] = val;
                        self.k015_writes += 1;
                        if idx == 3 {
                            let ctrl0 = self.k015_ctrl[0][0];
                            self.synth.on_k015_trigger(
                                0,
                                ctrl0,
                                val,
                                &self.k015_ram[0],
                                &self.k018_ram[..],
                            );
                            self.k015_triggered[0] = true;
                            self.irq_dirty = true;
                        }
                    }
                }
                0x9 => {
                    if addr <= 0x0009_00FF {
                        let off = (addr & 0xFF) as usize;
                        self.k015_ram[0][off] = val;
                        self.k015_writes += 1;
                        self.synth.on_k015_voice_write(0, off, val);
                    }
                }
                0xA => {
                    if addr <= 0x000A_0003 {
                        let idx = (addr & 3) as usize;
                        self.k015_ctrl[1][idx] = val;
                        self.k015_writes += 1;
                        if idx == 3 {
                            let ctrl0 = self.k015_ctrl[1][0];
                            self.synth.on_k015_trigger(
                                1,
                                ctrl0,
                                val,
                                &self.k015_ram[1],
                                &self.k018_ram[..],
                            );
                            self.k015_triggered[1] = true;
                            self.irq_dirty = true;
                        }
                    }
                }
                0xB if addr <= 0x000B_00FF => {
                    let off = (addr & 0xFF) as usize;
                    self.k015_ram[1][off] = val;
                    self.k015_writes += 1;
                    self.synth.on_k015_voice_write(1, off, val);
                }
                _ => self.note_unmapped(addr, val),
            },
            _ => self.note_unmapped(addr, val),
        }
    }

    #[cold]
    #[inline(never)]
    fn write_u16_slow(&mut self, addr: u32, val: u16) {
        if self.chip_tally_on && (addr >> 20) == 8 {
            self.tally_chip(addr, val, true);
        }
        if (addr >> 20) == 8 {
            let o = (addr - 0x0080_0000) as usize;
            if o < 0x1_FFFF {
                let b = val.to_be_bytes();
                self.k018_ram[o] = b[0];
                self.k018_ram[o + 1] = b[1];
                self.k018_writes += 2;
                if o < 0x300 {
                    self.synth.on_k018_ctrl_write(o & !1, &self.k018_ram[..]);
                }
                return;
            }
        }
        self.write_u8(addr, (val >> 8) as u8);
        self.write_u8(addr.wrapping_add(1), (val & 0xFF) as u8);
    }

    #[cold]
    #[inline(never)]
    fn write_u32_slow(&mut self, addr: u32, val: u32) {
        let b = val.to_be_bytes();
        self.write_u8(addr, b[0]);
        self.write_u8(addr.wrapping_add(1), b[1]);
        self.write_u8(addr.wrapping_add(2), b[2]);
        self.write_u8(addr.wrapping_add(3), b[3]);
    }
}

impl MemoryBus for K5000Bus {
    #[inline(always)]
    fn fetch_u16(&mut self, addr: u32) -> u16 {
        if self.chip_tally_on {
            self.last_fetch_pc = addr;
        }
        let off = addr.wrapping_sub(0x0010_0000);
        if off < 0x0010_0000 {
            self.flash_u16[((off >> 1) & 0x7_FFFF) as usize]
        } else {
            self.read_u16_slow(addr)
        }
    }

    #[inline(always)]
    fn irq_dirty(&self) -> bool {
        self.irq_dirty
    }

    #[cold]
    #[inline(never)]
    fn trap_call(&mut self, pc: u32, cpu: &mut Fr30) -> bool {
        match pc {
            0x000C_130C => {
                // Boot ROM Flash Sector Erase(R4 = addr) -> return 0 (OK) in R4
                let sector = cpu.r[4];
                if (0x0010_0000..0x0020_0000).contains(&sector) {
                    let off = (sector - 0x0010_0000) as usize;
                    let end = (off + 0x10000).min(self.flash.len());
                    self.flash[off..end].fill(0xFF);
                    self.flash_u16[off >> 1..end >> 1].fill(0xFFFF);
                }
                cpu.r[4] = 0;
                true
            }
            0x000C_13B6 => {
                // Boot ROM Flash Program(R4 = dst, R5 = src, R6 = len) -> return 0 (OK) in R4
                let dst = cpu.r[4];
                let src = cpu.r[5];
                let len = cpu.r[6];
                for i in 0..len {
                    let b = self.read_u8(src.wrapping_add(i));
                    let a = dst.wrapping_add(i);
                    if (0x0010_0000..0x0020_0000).contains(&a) {
                        let o = (a - 0x0010_0000) as usize;
                        self.flash[o] = b;
                        let wo = o & !1;
                        self.flash_u16[wo >> 1] =
                            u16::from_be_bytes([self.flash[wo], self.flash[wo + 1]]);
                    }
                }
                cpu.r[4] = 0;
                true
            }
            _ => false,
        }
    }

    #[inline(always)]
    fn read_u8(&mut self, addr: u32) -> u8 {
        let page = addr >> 20;
        if page == 3 {
            return self.work_ram[(addr & 0xF_FFFF) as usize];
        }
        if page == 1 {
            return self.flash[(addr & 0xF_FFFF) as usize];
        }
        self.read_u8_slow(addr)
    }

    #[inline(always)]
    fn read_u16(&mut self, addr: u32) -> u16 {
        let page = addr >> 20;
        let o = (addr & 0xF_FFFF) as usize;
        if page == 3 && o < 0xF_FFFF {
            return u16::from_be_bytes([self.work_ram[o], self.work_ram[o + 1]]);
        }
        if page == 1 && o < 0xF_FFFF {
            return if (o & 1) == 0 {
                self.flash_u16[o >> 1]
            } else {
                u16::from_be_bytes([self.flash[o], self.flash[o + 1]])
            };
        }
        self.read_u16_slow(addr)
    }

    #[inline(always)]
    fn read_u32(&mut self, addr: u32) -> u32 {
        let page = addr >> 20;
        let o = (addr & 0xF_FFFF) as usize;
        if page == 3 && o <= 0xF_FFFC {
            let bytes: [u8; 4] = self.work_ram[o..o + 4].try_into().unwrap();
            return u32::from_be_bytes(bytes);
        }
        if page == 1 && o <= 0xF_FFFC {
            let bytes: [u8; 4] = self.flash[o..o + 4].try_into().unwrap();
            return u32::from_be_bytes(bytes);
        }
        self.read_u32_slow(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        if (addr >> 20) == 3 {
            self.work_ram[(addr & 0xF_FFFF) as usize] = val;
            return;
        }
        self.write_u8_slow(addr, val);
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16) {
        if (addr >> 20) == 3 {
            let o = (addr & 0xF_FFFF) as usize;
            if o < 0xF_FFFF {
                let b = val.to_be_bytes();
                self.work_ram[o] = b[0];
                self.work_ram[o + 1] = b[1];
                return;
            }
        }
        self.write_u16_slow(addr, val);
    }

    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32) {
        if (addr >> 20) == 3 {
            let o = (addr & 0xF_FFFF) as usize;
            if o <= 0xF_FFFC {
                let b = val.to_be_bytes();
                self.work_ram[o..o + 4].copy_from_slice(&b);
                return;
            }
        }
        self.write_u32_slow(addr, val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_timer_setup_gives_a_2_ms_tick() {
        let mut bus = K5000Bus::new(vec![0; 0x10_0000], 44_100.0);
        // STMATE.SYS 0x111E48..0x111E56
        for (addr, val) in [(0x036, 0x041Bu16), (0x030, 5000)] {
            let [hi, lo] = val.to_be_bytes();
            bus.write_u8(addr, hi);
            bus.write_u8(addr + 1, lo);
        }
        assert_eq!(bus.timer0_period_cycles, 40_008); // 2.0004 ms at 20 MHz
    }

    #[test]
    fn k015_reports_a_trigger_as_accepted_after_its_latency() {
        let mut bus = K5000Bus::new(vec![0; 0x10_0000], 44_100.0);
        let mut cpu = Fr30::new();
        bus.write_u8(0x0008_0003, 5);
        bus.tick_peripherals(&mut cpu, 900); // the batch that ended in the trigger
        assert_eq!(bus.pending_ext_irq, 0);
        assert_eq!(
            bus.max_safe_batch_cycles(u32::MAX).max(64),
            K015_ACCEPT_CYCLES
        );
        bus.tick_peripherals(&mut cpu, K015_ACCEPT_CYCLES - 1);
        assert_eq!(bus.pending_ext_irq, 0);
        bus.tick_peripherals(&mut cpu, 1);
        assert_eq!(bus.pending_ext_irq, 0x02);
    }
}
