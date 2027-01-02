# k5000rs

An emulator of the Kawai K5000W Advanced Additive Synthesizer, written in Rust, and **k5000rs**, an instrument plugin (VST3, CLAP) built on it.

Kawai's own OS v4.03 firmware (`STMATE.SYS`) runs unmodified on emulated hardware:

- the **Fujitsu MB91101 (FR30)** 32-bit RISC CPU that runs the OS, MIDI, SysEx, envelopes and patch management;
- the **Kawai K018-FP** additive ASIC (128 KiB RAM, 256-point Radix-2 IFFT, 64 harmonics × 4-stage envelopes from partials 1-64 or 65-128, hardware Morph Mode, 128-band Formant Filter);
- the **Kawai K015-FP (×2)** 32-voice tone generator, two-stage resonant 24 dB/oct DCF, DCA and 16-bit PCM sample ROM reader;
- the **Panasonic MN19412A (×3)** effects DSPs, which run the microcode the OS uploads over I2C (four effect slots and the reverb), followed by the 7-band LC7527 graphic EQ (bypassable for dry K018/K015 silicon output).

**The K015, the K018 and the built-in ROM are guesses.** We have no K5000 to measure, Kawai never published documentation for its two custom chips, and we do not have the contents of its sample ROM.

- **K015 and K018:** what the OS writes to their registers was worked out from the firmware. How the chips turn that into sound (filter, volume, LFO, envelope and formant curves) is our best guess, tuned by comparing the emulator with recordings of K5000 patches found on the internet.
- **Built-in ROM:** every wave is our own stand-in, synthesised from scratch. Some were shaped to match those recordings; the others are guesses based on little more than the wave's name.

Expect a sound in the spirit of the hardware and often close to it, not an exact copy.

Every edit in the plugin sends real Kawai K5000 SysEx (`F0 40 00 10 00 0A … F7`) into the running FR30 OS. One instance runs at around 16–20× real time on a single Apple Silicon core.

![k5000rs, home screen](docs/screenshots/home.png)

> k5000rs ships without Kawai's operating system or factory sample ROMs. On first launch it asks for your `STMATE.SYS` (or `k5kw403.zip`), and builds our open CC0 1.0 PCM ROM automatically as the default so all 64 Bank A patches play right away. See [Getting the OS](#getting-the-os) and [PCM ROMs](#pcm-roms).

## Screens

| | |
|---|---|
| ![Programs](docs/screenshots/programs.png) **PROGRAMS**: all 64 Bank A factory patches read live from `STMATE.SYS`; import & browse native `.KAA` banks, `.KA1` singles, `.SYX` files (single patch dumps and whole-bank dumps) or `.ZIP` archives; load, init, revert, rename, export `.syx` | ![Source](docs/screenshots/source.png) **SOURCE**: per-source K018 additive or K015 PCM selection (all 123 S/R/W Single synth waves), 6-stage pitch envelope, key zones, poly/portamento, AM, clickable source map |
| ![Harmonics](docs/screenshots/harmonics.png) **HARMONICS**: 64-harmonic Soft & Loud drawpads, waveform generators, per-harmonic 4-stage envelopes for all 64 partials, Morph Mode | ![Formant](docs/screenshots/formant.png) **FORMANT**: 128-band spectral formant filter drawpad (1 band per semitone), vowel/comb presets, formant envelope and LFO |
| ![Filter](docs/screenshots/filter.png) **FILTER**: K015-FP 12 dB/oct LP/HP curve, cutoff, resonance, velocity/key scaling and 6-stage DCF envelope | ![Amp](docs/screenshots/amp.png) **AMP**: 6-stage DCA envelope, source level and pan, velocity curve and key-scaling rate/level modulation |
| ![Modulation](docs/screenshots/mod.png) **MOD**: per-source LFO (vibrato, growl, tremolo), controller matrix (aftertouch, mod wheel, expression, assignable 1–2) and the K5000S/R macro assignments 1–4 (kept in the patch; the K5000W OS does not use them) | ![Effects](docs/screenshots/fx.png) **FX**: routing algorithms 1–4, four EFX slots (37 algorithms), reverb (11 algorithms), 7-band graphic EQ and realtime FX control |
| ![Analyzer](docs/screenshots/analyzer.png) **ANALYZER**: live 1/3-oct & 4096-point Hann FFT spectrum, L/R peak meters, triggered oscilloscope and phase correlation bar | ![ROM Builder](docs/screenshots/rom.png) **ROM**: switch between the built-in CC0 1.0 ROM, build a custom ROM from your own `.wav` samples, or load external hardware ROM dumps |
| ![Setup](docs/screenshots/setup.png) **SETUP**: OS firmware selector, ROM mode, FX rack bypass, 3D K5000R background toggle, window scale and live FR30/K018/K015 telemetry | |

[`examples/screenshots.rs`](crates/k5000rs-plugin/examples/screenshots.rs) renders these from the real plugin editor while the emulator is running, using an offscreen OpenGL 3.2 Core framebuffer so the 3D K5000R wireframe background appears as it does in a DAW.

## Getting the OS

k5000rs runs the Kawai K5000W OS v4.03 update (`STMATE.SYS`, 1,048,576 bytes). Kawai still hosts the update archive on its legacy support pages:

| File | What it is | Where |
|------|------------|-------|
| `STMATE.SYS` (inside `k5kw403.zip`) | K5000W OS v4.03 firmware, **required** | [Kawai Downloads](https://www.kawai.co.uk/support/downloadcenter/k5000r/) or [Kawai US K5000 FAQ](https://kawaius.com/faq/what-software-sound-banks-and-os-updates-are-available-for-the-kawai-k5000-synthesizer-series) |

### Loading it into k5000rs

1. Download `k5kw403.zip` (you don't even have to unzip it).
2. Insert **k5000rs** on an instrument track. Without an OS it prompts to load `STMATE.SYS`.
3. Click **CHOOSE STMATE.SYS / K5KW403.ZIP…** and pick either the zip or the extracted `STMATE.SYS`.
4. The plugin copies `STMATE.SYS` into its data folder, compiles the default CC0 ROM (~0.2 s), boots the FR30 CPU (~57 ms), and is ready to play.

Every instance and DAW project shares the same saved OS file:

| OS | Data folder |
|----|-------------|
| macOS | `~/Library/Application Support/k5000rs` |
| Windows | `%APPDATA%\k5000rs` |
| Linux | `$XDG_DATA_HOME/k5000rs` (`~/.local/share/k5000rs`) |

## PCM ROMs

Kawai's OS updates do not include the physical K5000W Boot/Wave-Table and PCM Mask ROM chips, and those dumps are copyrighted hardware data. Because the FR30 OS and K015-FP silicon read standard binary wave descriptors and 16-bit PCM tables, k5000rs gives you three ways to supply them:

1. **Use the built-in CC0 1.0 ROM (default).** Built automatically by [`src/rom_builder.rs`](src/rom_builder.rs) whenever an OS is loaded, with no extra downloads. It reads the firmware's 718-entry Boot ROM pointer table (`0x0017B3F8`) and compiles all 464 K5000W PCM wave slots (341 GM Bank B + 123 S/R/W waves, plus 254 drum/kit slots) into 7-zone octave-bandlimited keymaps in the format the hardware reads (`boot_rom.bin`, 256 KiB) and pitch-calibrated 16-bit PCM (`pcm_rom.bin`, ~14.5 MB). Every built-in waveform is synthesized from scratch in Rust — exact integer-cycle bandlimited Fourier loops (saws, pulses, PWM, basses, strings, choirs, organs, EPs, brass, bells), modal harmonic resonators (`Tabla`, `Cave`, `Enhancer`), filtered breath loops and crisp one-shot attack transients — with zero third-party packs and zero Kawai sample data. **They are guesses at Kawai's waves, not copies:** where the levels were fitted ([`src/cc0_spectra.rs`](src/cc0_spectra.rs), [`src/cc0_loops.rs`](src/cc0_loops.rs)), they were estimated from K5000 recordings found on the internet. All built-in waveforms and generated ROMs are released under **[CC0 1.0 Public Domain](https://creativecommons.org/publicdomain/zero/1.0/)**.
2. **Build your own ROM from WAV samples.** Open the **ROM** tab, browse or search any of the 464 slots, preview waveforms, and load your own 16-bit `.wav` files one slot at a time or in bulk from a folder (`<id>.wav` or `<id>_name.wav`). Click **BUILD & HOT-LOAD ROM** to compile and swap it live into K015-FP, or **EXPORT .BIN ROMS…** to save `boot_rom.bin` + `pcm_rom.bin` to disk. Your custom samples keep their own licenses.
3. **Use your own physical hardware ROM dump.** If you own a K5000W and have dumped its Boot and PCM Mask ROM chips yourself, switch to **EXTERNAL DUMP** on the **ROM** tab and pick your `boot_rom.bin` and `pcm_rom.bin`. The emulator plays them directly with zero conversion.

## The plugin

- **Formats:** VST3 and CLAP (`k5000rs.vst3`, `k5000rs.clap`).
- **Editing:** drag dials vertically (hold `Shift` for fine adjustment), scroll over any control, **double-click** any dial, stepper, slider or GEQ bar to type an exact value (numbers, `%`/`dB`, MIDI notes like `C4`, `TRACK`, or unique enum prefixes like `rev` → `Reverse`), and **Alt/Option-click** to reset to the loaded program value.
- **Window:** resizable from the bottom-right corner grip or via `50% / 75% / 100% / 125%` presets on SETUP; size persists with the project.
- **Settings vs project state:** firmware path, ROM mode, custom WAV slot mappings, FX toggle and 3D background toggle live in `settings.json` in the data folder. DAW projects save your edited patch and window size.
- **Audition & Panic:** hold or toggle **AUDITION** in the top bar to play C4 directly into the FR30 MIDI UART; **PANIC** sends All Notes Off and resets K015 voices.
- **Latency & resampling:** ~11.6 ms ring lead (512 frames @ 44.1 kHz) reported for host PDC, with cubic-Hermite stereo resampling at non-44.1 kHz DAW sample rates and sample-accurate MIDI.

### XMOD

The XMOD page connects k5000rs to every other synth with [XMOD](https://github.com/zerosize-audio/mod) that runs on the same computer, also in another DAW, and to other instances of k5000rs. It shows them all, with everything that each one sends and takes.

Press **+ ROUTE** to connect a source to a destination. What arrives is added where the OS and the sound chips read a value. The patch, its SysEx and the pages know nothing of it, and without routes the sound is the same to the last bit.

- **k5000rs sends** for each of the six sources its pitch, filter, amp and formant envelopes, its LFO and its output, and for the whole instrument the wheel, pitch bend, pressure, expression, pedal, and gate, key and velocity of the notes.
- **k5000rs takes while a note sounds**, for one source or for all: cutoff, resonance, pitch, FM, level, amp, pan, the formant filter (position, depth, speed), the harmonics (tilt, even, odd, envelope speed) and the LFO (speed, vibrato, growl, tremolo). In the effects it takes the reverb, the four EFX depths, the buses and the seven EQ bands.
- **k5000rs takes when a note starts** most times and levels of the pitch, filter and amp envelopes, the key on delay and the LFO's fade. The depths of the controllers count when the controller moves.
- **k5000rs takes notes** too, which play like notes from your DAW.

Choices, such as the wave of a source or an effect algorithm, are no destinations, because the OS would have to load them anew.

Routes are saved with the project. Four macros, which your DAW can automate, are sources for all synths.

While a route moves k5000rs, it adds a little latency, a host buffer and about 4 ms, and reports it to your DAW, so notes and modulation are on time when the song plays. Played live, it answers that much later. Without such a route nothing changes. Routes in a loop, such as two synths that move each other, stay about a buffer late, and the page shows it. Logic Pro and GarageBand may need the plugin reloaded after the first route is added or the last one removed.

## Building

Requires Rust 1.95 or newer.

```sh
# Bundle CLAP and VST3 plugins (target/bundled/k5000rs.{clap,vst3})
cargo xtask bundle k5000rs-plugin --release

# Install on macOS
cp -R target/bundled/k5000rs.vst3 ~/Library/Audio/Plug-Ins/VST3/
cp -R target/bundled/k5000rs.clap ~/Library/Audio/Plug-Ins/CLAP/
```

The core emulator also builds as a standalone zero-dependency CLI for batch rendering and offline ROM compilation:

```sh
cargo build --release
./target/release/k5000-rs --build-rom roms/STMATE.SYS roms/
./target/release/k5000-rs --build-rom roms/STMATE.SYS roms/ --custom-wavs roms/custom_wavs/
./target/release/k5000-rs --render-all roms/STMATE.SYS renders/ \
  --boot-rom roms/boot_rom.bin --pcm-rom roms/pcm_rom.bin
```

Tests that exercise the live FR30 OS read `$K5000_FW_PATH` (and skip if unset):

```sh
K5000_FW_PATH=/path/to/STMATE.SYS cargo test --workspace --release
```

To regenerate the README screenshots on macOS or Linux (OpenGL 3.2 Core offscreen FBO; on Linux through EGL, where Mesa's software renderer is enough):

```sh
cargo build --release -p k5000rs-plugin --example screenshots
HOME=$(mktemp -d) K5000_FW_PATH=/path/to/STMATE.SYS \
  ./target/release/examples/screenshots docs/screenshots
```

## Repository layout

| Path | What it does |
|------|--------------|
| [`src/`](src) | Standalone zero-dependency emulator core: `fr30.rs` (MB91101 CPU), `bus.rs` (memory map & I2C), `synth.rs` (K018-FP + K015-FP), `fx.rs` (FX/EQ rack), `rom_builder.rs` (CC0 + custom WAV ROM compiler) |
| [`crates/k5000rs-plugin`](crates/k5000rs-plugin) | CLAP/VST3 plugin: lock-free worker engine, Kawai SysEx patch codec, OS/ROM manager, 12-tab Silver & Black `egui` editor (including live FFT/vectorscope Analyzer) and OpenGL 3.2 Core 3D K5000R wireframe renderer |
| [`xtask`](xtask) | `nih-plug` plugin bundler (`cargo xtask bundle`) |
| [`vendor/`](vendor) | Patched `nih_plug`, `nih_plug_egui`, `egui-baseview` and `baseview` for HiDPI scaling, corner-grip resizing, keyboard focus on macOS and Linux, VST3 `onKeyDown` routing and file dialogs that open inside a frame |

## Reference links

- **Service Manual & Schematics:** [SynthXL — Kawai K5000 W/S/R](https://www.synthxl.com/kawai-k5000-w-s-r/) · [Elektrotanya SM PDF](https://elektrotanya.com/kawai_k5000-s-r-w_sm.pdf/download.html)
- **EPROM Archive:** [DBWBP Synthesizer EPROM Dumps](http://dbwbp.com/index.php/9-misc/37-synth-eprom-dumps)
- **Open-Source K5000 SysEx References:** [Edisyn (`KawaiK5000.java`)](https://github.com/eclab/edisyn) · [coniferprod/k5ktools](https://github.com/coniferprod/k5ktools) · [coniferprod/ksynth-rs](https://github.com/coniferprod/ksynth-rs)

## Legal

k5000rs is an independent open-source project and is not affiliated with or endorsed by Kawai Musical Instruments Mfg. Co., Ltd. No Kawai firmware, factory ROMs, or schematics are included in this repository or in the plugin binaries — you supply your own `STMATE.SYS`.

Our procedural PCM waveforms and generated CC0 ROMs ([`src/rom_builder.rs`](src/rom_builder.rs)) are dedicated to the public domain under **CC0 1.0 Universal**. UI controls and embedded Geist / Geist Mono fonts (SIL Open Font License 1.1) are provided by [`zerosize-ui`](https://github.com/zerosize-audio/ui).
