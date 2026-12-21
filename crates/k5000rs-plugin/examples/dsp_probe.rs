//! Print what the OS writes to the three effects DSPs for a list of effect settings.
//!
//! ```text
//! dsp_probe <STMATE.SYS> <boot_rom.bin> <bank A slot> < settings.txt
//! ```
//!
//! Each input line is `label idx=val idx=val ...` with effect-header byte indices (0..38).
//! Settings apply to the slot's patch. Output per line: `label`, then per DSP the program
//! words (`pram`) and coefficients (`cram`) in hex.

use std::io::BufRead;
use std::{env, fs};

use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use k5000rs_plugin::engine::apply_full_patch_to_machine;
use k5000rs_plugin::patch::{parse_bank_a_catalog, FxSection};

fn step(cpu: &mut Fr30, bus: &mut K5000Bus, cycles: u64) {
    let target = cpu.cycles + cycles;
    while cpu.cycles < target {
        let cap = (target - cpu.cycles).min(4096) as u32;
        let batch = bus.max_safe_batch_cycles(cap);
        let elapsed = cpu.run_batch(bus, batch);
        bus.tick_peripherals(cpu, elapsed);
    }
}

/// Set one byte of the effect header (layout of the patch's first 39 bytes).
fn set_fx(fx: &mut FxSection, idx: usize, val: u8) {
    match idx {
        1 => fx.algorithm = val,
        2 => fx.reverb_type = val,
        3 => fx.reverb_wet = val,
        4..=7 => fx.reverb_p[idx - 4] = val,
        8..=31 => {
            let slot = &mut fx.efx[(idx - 8) / 6];
            match (idx - 8) % 6 {
                0 => slot.fx_type = val,
                1 => slot.depth = val,
                p => slot.p[p - 2] = val,
            }
        }
        32..=38 => fx.geq[idx - 32] = val,
        _ => panic!("effect index {idx} out of range"),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let fw = fs::read(&args[1]).expect("read firmware");
    let boot_rom = fs::read(&args[2]).expect("read boot ROM");
    let slot: u8 = args[3].parse().expect("slot");
    let base = parse_bank_a_catalog(&fw)[usize::from(slot)].patch.clone();
    let mut cpu = Fr30::new();
    let mut bus = K5000Bus::new(fw, 44_100.0);
    bus.load_boot_rom(&boot_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step(&mut cpu, &mut bus, 25_000_000);
    bus.push_midi(&[0xB0, 0, 100, 0xB0, 32, 0, 0xC0, slot]);
    step(&mut cpu, &mut bus, 3_000_000);

    let mut live = base.clone();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let mut it = line.split_whitespace();
        let Some(label) = it.next() else { continue };
        let mut next = base.clone();
        for kv in it {
            let (i, v) = kv.split_once('=').expect("idx=val");
            set_fx(
                &mut next.fx,
                i.parse().expect("index"),
                v.parse().expect("value"),
            );
        }
        apply_full_patch_to_machine(&mut cpu, &mut bus, &live, &next);
        // Program reloads are bit-banged and take a while
        step(&mut cpu, &mut bus, 40_000_000);
        live = next;
        println!("{label}");
        for d in &bus.mn19412 {
            let words: Vec<String> = d.pram.iter().map(|w| format!("{w:08x}")).collect();
            println!("pram {}", words.join(" "));
            let words: Vec<String> = d.cram.iter().map(|w| format!("{w:04x}")).collect();
            println!("cram {}", words.join(" "));
        }
    }
}
