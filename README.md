# k5000-rs

A zero-dependency Rust hardware emulator for the **Kawai K5000W** Advanced Additive Synthesizer running the original **Fujitsu FR30 (MB91101) OS v4.03 firmware (`STMATE.SYS`)** headless (no LCD required) at **15.5×–22.1× realtime**.

Designed as a clean, embeddable Rust core intended to be wrapped into a native audio plugin (`nih-plug` + custom UI).

---

## Hardware Silicon Architecture

| K5000W Hardware IC | Module | Emulation Details |
|---|---|---|
| **Fujitsu MB91101 (FR30)** | [`src/fr30.rs`](src/fr30.rs) | Full 32-bit big-endian RISC ISA executing unmodified `STMATE.SYS` OS v4.03 (`0x00100410` entry, Reload Timer 0, UART0 MIDI RX, ExtIRQ1/2, Boot ROM flash-call traps, headless T6963C LCD ready stub). |
| **Kawai K018-FP** (Additive ASIC) | [`src/synth.rs`](src/synth.rs) | 128 KiB ASIC RAM (`0x00800000..0x0081FFFF`), real 256-point Radix-2 IFFT wavetable synthesis, exact `0x001999FC` log-to-linear LUT, 64 harmonics × 4-stage hardware envelopes (`rate_blk * 0x200`: 6-bit target level + 9-bit `0x195AFC` rate + loop flag), hardware **Morph Mode** (`regs[0]=0xAAAA`, `regs[3]\|=0x0300`), and 128-band Formant Filter (Modes `0/1/2` + live CPU `reg[5]` bias). |
| **Kawai K015-FP (×2)** (Tone Generator) | [`src/synth.rs`](src/synth.rs), [`src/bus.rs`](src/bus.rs) | 32-voice hardware register map (`0x00080000..0x000BFFFF`), live CPU-driven pitch, resonant 2-pole DCF (TPT SVF), DCA, active voice bitmask (`0x0900FC..0x0900FF`), ExtIRQ1/2, and external PCM Sample ROM reader (no synthetic PCM substitution). |
| **Panasonic MN19412A (×3)** (Effects DSPs) | [`src/bus.rs`](src/bus.rs), [`src/fx.rs`](src/fx.rs) | Bit-exact 3-channel I2C capture on MB91101 Port `0x0015` (slave addr `0x30`, 8-bit + 9th ACK clock) capturing all 512×32-bit PRAM instructions, 256×16-bit CRAM coefficients, and `0x507D/0x507C/0x507E` control states. Because the MN19412A 32-bit VLIW instruction set is undocumented proprietary silicon, `src/fx.rs` provides a firmware-driven FX/Reverb/7-Band EQ rack (bypassable via `--dry` for pure dry K018/K015 silicon output). |

---

## Required Firmware & Optional External Mask ROMs

> **Copyright Notice:** No Kawai firmware or ROM files are distributed in this repository. Place your own legally obtained firmware/ROM files into the `roms/` directory (ignored by `.gitignore`).

### Directory Layout

```text
k5000-rs/
└── roms/
    ├── STMATE.SYS     # Required: Kawai K5000W OS v4.03 Flash firmware (1,048,576 bytes)
    ├── boot_rom.bin   # Optional: 256 KiB Boot / 397-wave PCM descriptor Mask ROM (0x000C0000..0x000FFFFF)
    └── pcm_rom.bin    # Optional: External 16-bit PCM Sample Mask ROMs wired to K015-FP
```

### What to Download & Where to Put It

| File | Required? | Size & Address | Where to Obtain | Destination |
|---|---|---|---|---|
| **`STMATE.SYS`** (inside `k5kw403.zip`) | **Required** | `1,048,576` bytes (`0x00100000..0x001FFFFF`) | Official Kawai legacy downloads:<br>• [Kawai UK Support Downloads](https://www.kawai.co.uk/support/downloads/) (search `K5000W` → `K5KW403.zip`)<br>• [Kawai US Software & Legacy Downloads](https://kawaius.com/software) (K5000W OS v4.03 `K5KW403.zip`)<br>Extract `STMATE.SYS` from `k5kw403.zip`. | `roms/STMATE.SYS` |
| **`boot_rom.bin`** | Optional (needed for PCM sources) | `262,144` bytes (`0x000C0000..0x000FFFFF`) | **Not included in `k5kw403.zip` and not publicly mirrored** on standard EPROM archives. Must be dumped from a physical K5000W mainboard Boot/Wave-Table Mask ROM IC (contains the 397 PCM keymap descriptors at `0x0C1914..0x0D00A9`). Check community archives such as [DBWBP Synth EPROM Archive](http://dbwbp.com/index.php/9-misc/37-synth-eprom-dumps) and identify the exact IC on the PCB using the Service Manual below. | `roms/boot_rom.bin` |
| **`pcm_rom.bin`** | Optional (needed for PCM sources) | External 16-bit PCM Mask ROMs (wired to K015-FP) | **Not included in `k5kw403.zip` and not publicly mirrored.** Must be dumped from the physical K5000W PCM Wave Mask ROM ICs on the mainboard (see Service Manual schematics for exact IC designators and pinouts). | `roms/pcm_rom.bin` |

> **What works with `STMATE.SYS` alone?**
> All **51 of 64** Bank A factory patches that contain K018-FP additive sources (including all 3 hardware Morph patches) run and render full audio natively. The **13 PCM-only** Bank A patches (`04 Droit`, `13 AttakStr`, `15 Solini`, `20 Craaazy`, `24 Stucco`, `29 Tocana`, `30 WarmBass`, `31 PWMbass`, `38 GasLeak`, `40 Smasher`, `43 KlikBass`, `57 Trolddom`, `60 Skeleton`) stay cleanly silent until `boot_rom.bin` and `pcm_rom.bin` are supplied — **no fake PCM oscillators are substituted**.

### Hardware Reference & Community Links

- **Kawai K5000 W/S/R Service Manual & Schematics (58-page PDF, PCB IC map & block diagrams):**
  - [SynthXL — Kawai K5000 W/S/R Service Manual](https://www.synthxl.com/kawai-k5000-w-s-r/)
  - [Elektrotanya — `KAWAI K5000-S-R-W SM.pdf`](https://elektrotanya.com/kawai_k5000-s-r-w_sm.pdf/download.html)
- **Synthesizer EPROM / Mask ROM Preservation:**
  - [DBWBP Synthesizer EPROM Dumps](http://dbwbp.com/index.php/9-misc/37-synth-eprom-dumps)
- **Open-Source K5000 SysEx & Patch Format References:**
  - [Edisyn (`KawaiK5000.java`)](https://github.com/eclab/edisyn) — complete K5000 SysEx, Bank Select (`CC 0 = 100, CC 32 = 0`), and 397 PCM wave list
  - [coniferprod/k5ktools](https://github.com/coniferprod/k5ktools) — `.KAA` / `.KA1` / `.KC1` ↔ `.syx` converters
  - [coniferprod/ksynth-rs](https://github.com/coniferprod/ksynth-rs) — Rust K5000 SysEx parser/encoder

---

## Building & Running

Requires Rust 1.75+ (zero external crate dependencies).

```bash
# Build optimized release binary (LTO enabled)
cargo build --release

# 1. Render a 10.5s polyphonic demo of Bank A Patch 00 (PowerK5K)
./target/release/k5000-rs roms/STMATE.SYS k5000_demo.wav 0

# 2. Render any specific Bank A patch (0..63), optionally dry (no HLE FX)
./target/release/k5000-rs roms/STMATE.SYS power_ep.wav 5
./target/release/k5000-rs roms/STMATE.SYS power_ep_dry.wav 5 --dry

# 3. Render ALL 64 Bank A factory patches + showcase_k5000w.wav
./target/release/k5000-rs --render-all roms/STMATE.SYS renders/

# 4. Run with external Boot + PCM Mask ROM dumps (enables all 64/64 patches)
./target/release/k5000-rs --render-all roms/STMATE.SYS renders/ \
  --boot-rom roms/boot_rom.bin \
  --pcm-rom roms/pcm_rom.bin

# 5. Benchmark CPU + ASIC + FX performance
./target/release/k5000-rs --bench roms/STMATE.SYS
./target/release/k5000-rs --bench roms/STMATE.SYS --dry

# 6. Run silicon verification test suite
K5000_FW_PATH=roms/STMATE.SYS cargo test --release -- --nocapture
```

---

## Performance

Measured on Apple Silicon (`cargo build --release`, `opt-level = 3`, `lto = "fat"`):

| Workload | Wall Time | Speed |
|---|---:|---:|
| OS v4.03 full cold boot (25M FR30 cycles) | ~60–75 ms | — |
| 10.5s polyphonic `PowerK5K` + FX Rack | 0.65 s | **16.0× realtime** (`~355 M cycles/s`) |
| 10.5s polyphonic `PowerK5K` (`--dry` silicon only) | 0.65 s | **16.1× realtime** (`~361 M cycles/s`) |
| All 64 Bank A patches (`288s` 44.1 kHz stereo WAV) | 14.75 s | **19.5× realtime average** (`16.7×–22.1×`) |

---

## Roadmap

- [x] Fujitsu FR30 (MB91101) cycle-accurate RISC CPU core booting real `STMATE.SYS` v4.03
- [x] K018-FP 256-pt Radix-2 IFFT ASIC, 4-stage harmonic envelopes, Morph Mode, 128-band Formant Filter
- [x] K015-FP 32-voice TG registers, live DCF/DCA, active voice mask, external PCM ROM interface
- [x] 3× Panasonic MN19412A bit-banged I2C PRAM/CRAM capture + firmware-driven FX/EQ rack
- [x] >15× realtime performance & overload-free 64-patch Bank A WAV renderer
- [ ] Reverse-engineer Panasonic MN19412A 32-bit VLIW microcode VM from captured PRAM/CRAM
- [ ] Integrate physical Boot/PCM Mask ROM wave-table descriptor decoding (`0x0C1914`) once dumped
- [ ] Wrap core into a `nih-plug` VST3/CLAP/AU plugin with a modern custom UI
