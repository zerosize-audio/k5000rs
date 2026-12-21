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
