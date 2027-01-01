//! Render a MIDI performance through the emulated K5000W OS v4.03 with any Single patch loaded.
//!
//! ```text
//! cargo run --release -p k5000rs-plugin --example render_patch -- \
//!     <STMATE.SYS> <boot_rom.bin> <pcm_rom.bin> <patch> <events.txt> <out.wav> [tail_sec]
//! ```
//!
//! `<patch>` selects the patch:
//! - `a:<n>`: `STMATE.SYS` Bank A slot `n` (0..63), loaded with Bank Select + Program Change.
//! - `sr:<K5000SR.SYS>:<n>`: K5000R OS Bank A slot `n` (0..99).
//! - `kaa:<file.KAA>:<n>`: slot `n` of a native `.KAA` bank.
//! - `ka1:<file.KA1>` or `syx:<file.syx>`: a single patch file.
//!
//! Non-native patches are applied over Bank A slot 0 with the same Single Parameter Change
//! SysEx stream the plugin uses (`apply_full_patch_to_machine`).
//!
//! `<events.txt>` holds one MIDI message per line: `<seconds> <hex byte> <hex byte> ...`.
//! Lines starting with `#` are ignored.
//!
//! Environment: `K5000_DRY=1` renders without FX, `K5000_NO_GEQ=1` without the
//! graphic EQ (the synthmania recordings do not have it), `K5000_BASE=<n>` picks the Bank A slot an
//! imported patch is applied over (default 0), `K5000_SHOW_DIFF=1` lists parameters the OS did
//! not take, `K5000_LEAD=<sec>` sets how long the machine runs before the first event (default 1; it
//! also sets where the free-running effect sweeps stand), and `K5000_SNAPSHOT=<sec>` prints each active voice's DCF/DCA state and K018 pages.

use std::env;
use std::fs;
use std::io::Write;

use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use k5000rs_plugin::engine::apply_full_patch_to_machine;
use k5000rs_plugin::patch::{parse_bank_a_catalog, parse_packed_bank, SinglePatch};

const CPU_HZ: f64 = 20_000_000.0;
const SR: u32 = 44_100;
const SR_BANK_A_START: usize = 0x000A_0E2C;

fn step(cpu: &mut Fr30, bus: &mut K5000Bus, cycles: u64) {
    let target = cpu.cycles + cycles;
    while cpu.cycles < target {
        let cap = (target - cpu.cycles).min(4096) as u32;
        let batch = bus.max_safe_batch_cycles(cap);
        let elapsed = cpu.run_batch(bus, batch);
        bus.tick_peripherals(cpu, elapsed);
    }
    if bus.fx_dirty {
        bus.sync_fx();
    }
}

fn load_patch(spec: &str) -> Result<(Option<u8>, Option<SinglePatch>), String> {
    let parts: Vec<&str> = spec.splitn(3, ':').collect();
    let idx = |s: &str| {
        s.parse::<usize>()
            .map_err(|e| format!("bad index '{s}': {e}"))
    };
    match parts.as_slice() {
        ["a", n] => Ok((Some(idx(n)?.min(63) as u8), None)),
        ["sr", file, n] => {
            let fw = fs::read(file).map_err(|e| e.to_string())?;
            let bank = parse_packed_bank(&fw, SR_BANK_A_START, 100);
            let e = bank.get(idx(n)?).ok_or("slot out of range")?;
            Ok((None, Some(e.patch.clone())))
        }
        ["kaa", file, n] => {
            let data = fs::read(file).map_err(|e| e.to_string())?;
            let want = idx(n)?;
            SinglePatch::parse_kaa_bank(&data)
                .into_iter()
                .find(|(i, _)| *i == want)
                .map(|(_, p)| (None, Some(p)))
                .ok_or_else(|| format!("slot {want} empty in {file}"))
        }
        ["ka1", file] => {
            let data = fs::read(file).map_err(|e| e.to_string())?;
            SinglePatch::from_ka1(&data)
                .map(|p| (None, Some(p)))
                .ok_or("not a KA1 file".into())
        }
        ["syx", file] => {
            let data = fs::read(file).map_err(|e| e.to_string())?;
            SinglePatch::parse_sysex_stream(&data)
                .into_iter()
                .next()
                .map(|p| (None, Some(p)))
                .ok_or("no single dump in file".into())
        }
        _ => Err(format!("unknown patch spec '{spec}'")),
    }
}

fn parse_events(text: &str) -> Vec<(f64, Vec<u8>)> {
    let mut ev: Vec<(f64, Vec<u8>)> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let t = it.next()?.parse::<f64>().ok()?;
            let bytes: Vec<u8> = it.filter_map(|b| u8::from_str_radix(b, 16).ok()).collect();
            (!bytes.is_empty()).then_some((t, bytes))
        })
        .collect();
    ev.sort_by(|a, b| a.0.total_cmp(&b.0));
    ev
}

/// Writes 32-bit float samples: patches are often quiet, and 16 bits would leave them only about 12.
fn write_wav(path: &str, samples: &[(f32, f32)]) -> std::io::Result<()> {
    let mut f = std::io::BufWriter::new(fs::File::create(path)?);
    let data_len = (samples.len() * 8) as u32;
    f.write_all(b"RIFF")?;
    f.write_all(&(36 + data_len).to_le_bytes())?;
    f.write_all(b"WAVEfmt ")?;
    f.write_all(&16u32.to_le_bytes())?;
    f.write_all(&3u16.to_le_bytes())?;
    f.write_all(&2u16.to_le_bytes())?;
    f.write_all(&SR.to_le_bytes())?;
    f.write_all(&(SR * 8).to_le_bytes())?;
    f.write_all(&8u16.to_le_bytes())?;
    f.write_all(&32u16.to_le_bytes())?;
    f.write_all(b"data")?;
    f.write_all(&data_len.to_le_bytes())?;
    for &(l, r) in samples {
        for x in [l, r] {
            f.write_all(&x.clamp(-1.0, 1.0).to_le_bytes())?;
        }
    }
    f.flush()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 7 {
        eprintln!(
            "usage: render_patch <STMATE.SYS> <boot_rom> <pcm_rom> <patch> <events.txt> <out.wav> [tail_sec]"
        );
        std::process::exit(2);
    }
    let fw = fs::read(&args[1]).expect("read firmware");
    let boot_rom = fs::read(&args[2]).expect("read boot ROM");
    let pcm_rom = fs::read(&args[3]).expect("read PCM ROM");
    let (native, imported) = load_patch(&args[4]).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    // The effect DSPs only run while audio is rendered, so their fade-in and sweeps need a lead-in.
    let lead = env::var("K5000_LEAD")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.0);
    let mut events = parse_events(&fs::read_to_string(&args[5]).expect("read events"));
    for (t, _) in &mut events {
        *t += lead;
    }
    let tail: f64 = args.get(7).and_then(|s| s.parse().ok()).unwrap_or(3.0);

    let catalog = parse_bank_a_catalog(&fw);
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, SR as f32);
    bus.load_boot_rom(&boot_rom);
    bus.load_pcm_rom(&pcm_rom);
    bus.synth.enable_fx = env::var_os("K5000_DRY").is_none();
    bus.synth.fx.enable_geq = env::var_os("K5000_NO_GEQ").is_none();
    bus.unmapped_log_on = env::var_os("K5000_UNMAPPED").is_some();
    if env::var_os("K5000_TALLY").is_some() {
        bus.chip_tally_on = true;
    }
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step(&mut cpu, &mut bus, 25_000_000);
    if env::var_os("K5000_IODUMP").is_some() {
        for a in (0..0x800).step_by(16) {
            if bus.io[a..a + 16].iter().any(|&b| b != 0) {
                println!("{a:03x}: {:02x?}", &bus.io[a..a + 16]);
            }
        }
    }
    bus.sync_fx();

    let base_slot = native.unwrap_or_else(|| {
        env::var("K5000_BASE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    });
    bus.push_midi(&[0xB0, 123, 0, 0xB0, 0, 100, 0xB0, 32, 0, 0xC0, base_slot]);
    step(&mut cpu, &mut bus, 20_000_000); // let the OS fade the effects back in
    bus.synth.reset_voices();
    bus.sync_fx();

    // K5000_POKE="src,idx,val;..." edits source parameters (src 0..5, raw index per patch::src_idx).
    let imported = match env::var("K5000_POKE") {
        Ok(spec) if !spec.is_empty() => {
            let mut p = imported.unwrap_or_else(|| {
                catalog
                    .get(base_slot as usize)
                    .map(|e| e.patch.clone())
                    .unwrap_or_default()
            });
            // Items: "src,idx,val" (source raw), "k,kit,idx,val" (additive kit params),
            // "s,kit,h,val" / "l,kit,h,val" (soft / loud harmonic level).
            for item in spec.split(';').filter(|s| !s.is_empty()) {
                let mut it = item.split(',');
                let head = it.next().unwrap().trim();
                let f: Vec<usize> = it.map(|x| x.trim().parse().unwrap()).collect();
                match head {
                    "k" => p.add_kits[f[0]].params[f[1]] = f[2] as u8,
                    "s" => p.add_kits[f[0]].soft_harm[f[1]] = f[2] as u8,
                    "l" => p.add_kits[f[0]].loud_harm[f[1]] = f[2] as u8,
                    "er" => p.add_kits[f[0]].harm_env[f[1]].rate[f[2]] = f[3] as u8,
                    "el" => p.add_kits[f[0]].harm_env[f[1]].level[f[2]] = f[3] as u8,
                    "ff" => p.add_kits[f[0]].formant[f[1]] = f[2] as u8,
                    "lp" => p.add_kits[f[0]].harm_env[f[1]].loop_mode = f[2] as u8,
                    src => p.sources[src.parse::<usize>().unwrap()].raw[f[0]] = f[1] as u8,
                }
            }
            Some(p)
        }
        _ => imported,
    };
    let mut name = catalog
        .get(base_slot as usize)
        .map(|e| e.name.clone())
        .unwrap_or_default();
    if let Some(next) = imported {
        let base = catalog
            .get(base_slot as usize)
            .map(|e| e.patch.clone())
            .unwrap_or_default();
        apply_full_patch_to_machine(&mut cpu, &mut bus, &base, &next);
        let mut live = next.clone();
        live.sync_from_work_ram(&*bus.work_ram);
        let rem = next.diff_sysex_stream(&live);
        let left = rem.len() / 14;
        if env::var_os("K5000_SHOW_DIFF").is_some() {
            for m in rem.chunks(14) {
                eprintln!("  differs: {m:02x?}");
            }
        }
        name = next.name();
        eprintln!("applied '{}' ({} params still differ)", name, left);
        step(&mut cpu, &mut bus, 20_000_000);
        bus.synth.reset_voices();
        bus.sync_fx();
    }

    if let Some(path) = env::var_os("K5000_DSPDUMP") {
        let mut txt = String::new();
        for (i, d) in bus.mn19412.iter().enumerate() {
            txt += &format!(
                "dsp {i} ctrl {:04x} running {} pram_writes {} cram_writes {}\n",
                d.ctrl, d.running, d.pram_writes, d.cram_writes
            );
            txt += "pram";
            for w in d.pram.iter() {
                txt += &format!(" {w:08x}");
            }
            txt += "\ncram";
            for w in d.cram.iter() {
                txt += &format!(" {w:04x}");
            }
            txt += "\n";
        }
        fs::write(path, txt).unwrap();
    }
    if env::var_os("K5000_SHOW_FX").is_some() {
        eprintln!(
            "{:?}",
            k5000_rs::fx::K5000FxConfig::from_work_ram(&*bus.work_ram)
        );
    }
    let end = events.last().map(|e| e.0).unwrap_or(lead) + tail;
    let total = (end * SR as f64).round() as usize;
    let mut out = vec![(0.0f32, 0.0f32); total];
    let cps = CPU_HZ / SR as f64;
    let mut acc = 0.0f64;
    let mut ei = 0usize;
    let mut done = 0usize;
    let snap_at = env::var("K5000_SNAPSHOT")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .map(|t| ((t + lead) * SR as f64) as usize);
    while done < total {
        if snap_at.is_some_and(|t| t >= done && t < done + 32) {
            for (i, v) in bus
                .synth
                .voices
                .iter()
                .enumerate()
                .filter(|(_, v)| v.active)
            {
                let top: f32 = v.dbg_shaped[16..].iter().map(|x| x * x).sum();
                let all: f32 = v.dbg_shaped.iter().map(|x| x * x).sum::<f32>().max(1e-20);
                eprintln!(
                    "snap v{i} add {} f {:.1} cut {} res {} k9 {:02x} k10 {:02x} hp {} fc {:.0} q {:.2} dca {:.4} h17+ {:.1}dB",
                    v.is_additive as u8, v.freq_hz, v.k015_voice[3], v.k015_voice[2], v.k015_keyon[9],
                    v.k015_keyon[10], v.dcf_highpass as u8, v.dcf_cutoff_hz, v.dcf_stage[0].q, v.dca_gain,
                    10.0 * (top / all).log10()
                );
                let mut idx: Vec<usize> = (0..v.dbg_shaped.len()).collect();
                idx.sort_by(|a, b| v.dbg_shaped[*b].total_cmp(&v.dbg_shaped[*a]));
                if v.is_additive {
                    let r = &v.k018_regs;
                    let ram = &bus.k018_ram[..];
                    let page = |pg: usize| -> String {
                        (0..64)
                            .map(|h| format!("{:02x}", ram[pg * 0x80 + h * 2]))
                            .collect::<Vec<_>>()
                            .join("")
                    };
                    let ff = (r[2] & 0xFF) as usize * 0x80;
                    eprintln!("     ffpage {:02x?}", &ram[ff..ff + 0x100]);
                    eprintln!(
                        "     regs {:04x?}\n     softpg {}\n     loudpg {}",
                        r,
                        page((r[0] & 0xFF) as usize),
                        page((r[0] >> 8) as usize)
                    );
                }
                eprintln!(
                    "     top harmonics {:?}",
                    idx[..6]
                        .iter()
                        .map(|&h| (h + 1, v.dbg_shaped[h]))
                        .collect::<Vec<_>>()
                );
            }
        }
        let n = 32.min(total - done);
        let now = done as f64 / SR as f64;
        while ei < events.len() && events[ei].0 <= now {
            bus.push_midi(&events[ei].1);
            ei += 1;
        }
        acc += n as f64 * cps;
        let run = acc as u64;
        acc -= run as f64;
        step(&mut cpu, &mut bus, run);
        bus.synth.render_block(&mut out[done..done + n]);
        done += n;
    }
    let skip = ((lead * SR as f64).round() as usize).min(total);
    write_wav(&args[6], &out[skip..]).expect("write wav");
    if env::var_os("K5000_TALLY").is_some() {
        let mut t = String::new();
        for (k, (n, vals)) in &bus.chip_tally {
            let v: Vec<String> = vals.iter().take(24).map(|x| format!("{x:x}")).collect();
            t += &format!("{k:08x} n={n} distinct={} [{}]\n", vals.len(), v.join(" "));
        }
        fs::write(format!("{}.tally.txt", args[6]), t).unwrap();
        let mut lg = String::new();
        for (a, v, pc) in &bus.chip_log {
            lg += &format!("{a:08x} {v:04x} {pc:06x}\n");
        }
        fs::write(format!("{}.chiplog.txt", args[6]), lg).unwrap();
    }
    if env::var_os("K5000_UNMAPPED").is_some() {
        for (page, n) in &bus.unmapped_writes {
            eprintln!("unmapped write page {page:08x}: {n}");
        }
        let mut f = fs::File::create(format!("{}.unmapped.txt", args[6])).unwrap();
        for (a, v) in &bus.unmapped_log {
            writeln!(f, "{a:08x} {v:02x}").unwrap();
        }
    }
    println!("{} -> {} ({:.1}s)", name, args[6], end - lead);
}
