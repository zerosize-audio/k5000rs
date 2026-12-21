# Hardware comparison tools

Scripts used to compare k5000rs against recordings of a real K5000 (for example the
v4.04 factory-preset demos on synthmania.com). They need Python 3 with `numpy` and `scipy`;
decode MP3s to WAV first (`ffmpeg -i in.mp3 -ac 1 -ar 44100 out.wav`).

| Script | Use |
|---|---|
| `bank.py STMATE.SYS bank.json` | Decode all 64 Bank A patches (sources, additive kits, envelopes) from the firmware. |
| `ltas.py refdir emudir [idx,...]` | Long-term 1/3-octave spectrum of each emulator render minus the reference (`A001_*.wav` vs `00_*.wav`). |
| `harmseg.py ref.wav [thr]` | Find steady, single-pitch segments in a reference recording. |
| `peaks.py file.wav t0 t1 [n]` | Spectral peaks of a segment. |
| `hcmp.py ref.wav t0 t1 emu.wav e0 e1 f0 [nh]` | Per-harmonic level comparison at a known fundamental. |

Render the emulator side with the CLI:

```sh
k5000-rs --render-all STMATE.SYS emu/ --boot-rom boot_rom.bin --pcm-rom pcm_rom.bin
k5000-rs --render-note STMATE.SYS note.wav <patch 0..63> <note> <velocity> [hold_s] [total_s] [--dry]
```

`K5000_TRACE=1` prints each K018/K015 key-on (pitch, DCF cutoff, Q, formant mode).

The reference demos are polyphonic and include effects, so pick segments with
`harmseg.py` and check the fundamental with `peaks.py` before comparing harmonics.

## Full-performance A/B renders

Replays every synthmania recording through the emulator with its own patch loaded:

1. `transcribe.py out_dir ref/*.wav`: polyphonic transcription with Spotify basic-pitch
   (`pip install basic-pitch onnxruntime librosa`, then `pip install --no-deps basic-pitch`
   if TensorFlow will not install).
2. `perform.py notes.json events.txt`: drops overtone ghosts and fragments, maps note
   amplitude to velocity 40..127, and writes the event list `render_patch` reads.
3. `cargo run --release -p k5000rs-plugin --example render_patch -- STMATE.SYS boot_rom.bin
   pcm_rom.bin <patch> events.txt out.wav [tail]`, where `<patch>` is `a:<n>` (STMATE Bank A),
   `sr:K5000SR.SYS:<n>` (Bank A 65..100 only exist in the K5000R OS), or
   `kaa:<bank.KAA>:<n>` (D bank: `DBANKINT.KAA`; v3.00 A/D: `PowrEbnk.KAA` / `PowrFbnk.KAA`
   from Kawai's `supplement40r.zip`).
4. `compare.py jobs.txt out.json`: loudness-matched ref-then-emulator WAVs plus octave-band
   balance, chroma similarity and envelope correlation. It reads `EMU_DIR` / `AB_DIR` and
   expects a `jobs.txt` of `<id> <patch> <ref.mp3>` lines.

`K5000_DCF_LO`, `K5000_DCF_HI` (Hz at cutoff byte 0 / 255) and `K5000_DCF_POLES` (2 or 4)
override the K015 DCF model for calibration runs without rebuilding.
