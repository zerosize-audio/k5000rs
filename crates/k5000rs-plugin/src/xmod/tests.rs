use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nih_plug_egui::egui;
use zerosize_xmod::conformance::{id_list, Conformance, Player};
use zerosize_xmod::Address;

use super::*;
use crate::editor::{snapshot::SnapshotGui, Page};
use crate::engine::{self, apply_full_patch_to_machine, Control, EngineStatus, Shared};
use crate::os_files::{read_firmware_from_path, resolve_roms, PluginSettings};
use crate::params::K5000Params;
use crate::patch::{add_idx, parse_bank_a_catalog, src_idx, SinglePatch};

const CHUNK: usize = crate::engine::BLOCK_FRAMES;
const FORMAT: Format = Format {
    host_rate: 48_000.0,
    engine_rate: NATIVE_RATE,
    host_buffer: 128,
    engine_buffer: CHUNK,
};

const fn ms(n: usize) -> usize {
    n * 441 / 10 / CHUNK * CHUNK
}

fn os() -> Option<PathBuf> {
    let path = std::env::var_os("K5000_FW_PATH").map(PathBuf::from);
    let path = path.filter(|p| p.is_file());
    if path.is_none() {
        eprintln!("skipped: K5000_FW_PATH names no STMATE.SYS");
    }
    path
}

/// The instrument with an operating system, or without one and silent.
fn machine(os: Vec<u8>) -> (Fr30, K5000Bus, Vec<u8>) {
    let roms = resolve_roms(&os, &PluginSettings::default());
    let (mut cpu, mut bus) = (Fr30::new(), K5000Bus::new(os.clone(), NATIVE_SAMPLE_RATE));
    bus.load_boot_rom(&roms.boot_rom);
    bus.load_pcm_rom(&roms.pcm_rom);
    cpu.reset(0x0010_0410, 0x000F_FD00, 0x0037_FF00);
    step_cpu_cycles(&mut cpu, &mut bus, 25_000_000);
    bus.push_midi(&[0xB0, 0, 100, 0xB0, 32, 0, 0xC0, 0]);
    step_cpu_cycles(&mut cpu, &mut bus, 3_000_000);
    bus.sync_fx();
    (cpu, bus, os)
}

type Machine = (Fr30, K5000Bus, Vec<u8>);

/// The instrument after its start with a patch of six sources, if there is an operating system.
fn with(change: impl FnOnce(&mut SinglePatch)) -> Option<Machine> {
    static BOOTED: OnceLock<Option<Machine>> = OnceLock::new();
    let boot = || Some(machine(read_firmware_from_path(&os()?).unwrap()));
    let (mut cpu, mut bus, os) = BOOTED.get_or_init(boot).clone()?;
    let factory = parse_bank_a_catalog(&os);
    let mut before = factory[0].patch.clone();
    before.sync_from_work_ram(&*bus.work_ram);
    // An additive source that sustains, six times.
    let organ = &factory[1].patch;
    let mut patch = SinglePatch::init_patch();
    patch.sources.fill(organ.sources[0].clone());
    patch.add_kits.fill(organ.add_kits[0].clone());
    change(&mut patch);
    apply_full_patch_to_machine(&mut cpu, &mut bus, &before, &patch);
    // The OS has work left from so many edits.
    step_cpu_cycles(&mut cpu, &mut bus, 20_000_000);
    bus.synth.reset_voices();
    Some((cpu, bus, os))
}

/// Uses only the first source, or all of them.
fn sources(patch: &mut SinglePatch, n: u8) {
    patch.common.raw[11] = n;
    patch.common.raw[12] = (1 << n) - 1;
}

fn set(patch: &mut SinglePatch, values: &[(usize, u8)]) {
    for source in &mut patch.sources {
        for &(byte, value) in values {
            source.set(byte, value);
        }
    }
}

/// Six additive sources in which every modulator, envelope and effect is at work.
fn everything() -> Option<Patched> {
    let (cpu, bus, os) = with(|p| {
        sources(p, 6);
        let sound = [
            (src_idx::WAVE_MSB, 4),
            (src_idx::WAVE_LSB, 0),
            (src_idx::VOLUME, 90),
            (src_idx::DCF_CUTOFF, 60),
            (src_idx::DCF_RESONANCE, 3),
            (src_idx::KEY_ON_DELAY, 2),
        ];
        let controllers = [
            (src_idx::PRESS_DST1, 1),
            (src_idx::PRESS_DEP1, 80),
            (src_idx::PRESS_DST2, 2),
            (src_idx::PRESS_DEP2, 55),
            (src_idx::WHEEL_DST1, 3),
            (src_idx::WHEEL_DEP1, 80),
            (src_idx::WHEEL_DST2, 1),
            (src_idx::WHEEL_DEP2, 80),
            (src_idx::EXPR_DST1, 1),
            (src_idx::EXPR_DEP1, 70),
            (src_idx::EXPR_DST2, 2),
            (src_idx::EXPR_DEP2, 70),
            (src_idx::ASSIGN1_SRC, 6),
            (src_idx::ASSIGN1_DST, 0),
            (src_idx::ASSIGN1_DEP, 70),
            (src_idx::ASSIGN2_SRC, 7),
            (src_idx::ASSIGN2_DST, 1),
            (src_idx::ASSIGN2_DEP, 70),
        ];
        let envelopes = [
            (src_idx::PITCH_START, 80),
            (src_idx::PITCH_ATK_TIME, 20),
            (src_idx::PITCH_ATK_LVL, 50),
            (src_idx::PITCH_DEC_TIME, 30),
            (src_idx::DCF_ENV_DEPTH, 90),
            (src_idx::DCF_ATK_TIME, 8),
            (src_idx::DCF_D1_TIME, 12),
            (src_idx::DCF_D1_LVL, 100),
            (src_idx::DCF_D2_TIME, 30),
            (src_idx::DCF_D2_LVL, 60),
            (src_idx::DCF_REL_TIME, 30),
            (src_idx::DCA_ATK_TIME, 8),
            (src_idx::DCA_D1_TIME, 12),
            (src_idx::DCA_D1_LVL, 110),
            (src_idx::DCA_D2_TIME, 30),
            (src_idx::DCA_D2_LVL, 90),
            (src_idx::DCA_REL_TIME, 30),
        ];
        let lfo = [
            (src_idx::LFO_WAVE, 3),
            (src_idx::LFO_SPEED, 90),
            (src_idx::LFO_DELAY, 1),
            (src_idx::LFO_FADE_IN, 2),
            (src_idx::LFO_FADE_SPEED, 30),
            (src_idx::LFO_PITCH_DEP, 20),
            (src_idx::LFO_DCF_DEP, 20),
            (src_idx::LFO_DCA_DEP, 20),
        ];
        for values in [&sound[..], &controllers, &envelopes, &lfo] {
            set(p, values);
        }
        for (s, source) in p.sources.iter_mut().enumerate() {
            source.set(src_idx::ZONE_PATH, s as u8 % 4);
        }
        for kit in &mut p.add_kits {
            kit.params[add_idx::FF_ENV_DEPTH] = 100;
            let envelope = [
                (add_idx::FF_ENV_LFO_SEL, 0),
                (add_idx::FF_ATK_RATE, 70),
                (add_idx::FF_ATK_LVL, 110),
                (add_idx::FF_D1_RATE, 60),
                (add_idx::FF_D1_LVL, 20),
                (add_idx::FF_D2_RATE, 50),
                (add_idx::FF_D2_LVL, 100),
            ];
            for (i, value) in envelope {
                kit.params[i] = value;
            }
            for (i, band) in kit.formant.iter_mut().enumerate() {
                *band = 30 + (i as u8).wrapping_mul(7) % 80;
            }
        }
        p.fx.reverb_wet = 30;
        for (slot, kind) in p.fx.efx.iter_mut().zip([11, 21, 23, 25]) {
            (slot.fx_type, slot.depth) = (kind, 50);
            slot.p = [40, 30, 20, 10];
        }
    })?;
    let mut synth = Patched::new(cpu, bus, os);
    move_everything(&mut synth, 80);
    step_cpu_cycles(&mut synth.cpu, &mut synth.bus, 4_000_000);
    Some(synth)
}

/// Every controller that the patch listens to. The pedal stays on its upper half, where it lets go.
fn move_everything(m: &mut Patched, to: u8) {
    for cc in [1, 11, 16, 17] {
        m.midi([0xB0, cc, to], 3);
    }
    m.midi([0xB0, 64, 40], 3);
    m.midi([0xE0, 0, to], 3);
    m.midi([0xD0, to, 0], 2);
}

fn key(m: &mut Patched, key: u8, on: bool) {
    m.midi([if on { 0x90 } else { 0x80 }, key, 100], 3);
}

fn copy(synth: &Patched) -> Patched {
    let mut copy = Patched::new(synth.cpu.clone(), synth.bus.clone(), vec![]);
    copy.controllers = synth.controllers;
    copy
}

/// The OS reads how much a controller does when it moves.
fn play(m: &mut Patched, k: u8, on: bool) {
    key(m, k, on);
    if on {
        move_everything(m, k);
    }
}

/// Checks every `of`th port. What the emulator alone plays is the baseline.
fn conforms(which: usize, of: usize) {
    let Some(base) = everything() else { return };
    let mut plain = copy(&base);
    let mut cycles = 0.0;
    let mut baseline = vec![(0.0, 0.0); ms(400)];
    let blocks = baseline.len() / CHUNK;
    for (n, block) in baseline.chunks_mut(CHUNK).enumerate() {
        for (i, k) in [48, 55, 64].into_iter().enumerate() {
            if n == i * blocks / 12 {
                play(&mut plain, k, true);
            }
            if n == blocks * 2 / 3 {
                play(&mut plain, k, false);
            }
        }
        cycles += CHUNK as f64 * (CPU_HZ / NATIVE_RATE);
        step_cpu_cycles(&mut plain.cpu, &mut plain.bus, cycles as u64);
        cycles = cycles.fract();
        plain.bus.synth.render_block(block);
    }
    let baseline: Vec<_> = baseline.into_iter().map(|(l, r)| [l, r]).collect();
    Conformance::<Patched>::new(move || copy(&base), play)
        .length(baseline.len(), CHUNK)
        .baseline(baseline)
        .ids(include_str!("ids.txt"))
        .share(which, of)
        .check()
        .unwrap_or_else(|problems| panic!("\n{problems}"));
}

#[test]
fn conforms_on_the_real_os_1() {
    conforms(0, 4);
}

#[test]
fn conforms_on_the_real_os_2() {
    conforms(1, 4);
}

#[test]
fn conforms_on_the_real_os_3() {
    conforms(2, 4);
}

#[test]
fn conforms_on_the_real_os_4() {
    conforms(3, 4);
}

/// What conformance says about the names, without the OS.
#[test]
fn every_parameter_is_a_port_and_no_id_changes() {
    let ids = id_list::<Patched>();
    if let Some(path) = std::env::var_os("XMOD_WRITE_IDS") {
        std::fs::write(path, &ids).unwrap();
    }
    let ids: Vec<&str> = ids.lines().collect();
    // By line: Git on Windows may check the file out with other line ends.
    let kept: Vec<_> = include_str!("ids.txt").lines().collect();
    assert_eq!(ids, kept, "projects store the ids");
    for id in ports::inventory() {
        assert!(ids.contains(&id.as_str()), "{id} is no port");
    }
}

/// A sustained sawtooth of one source, half closed and without effects or modulation, so that what moves comes from
/// elsewhere. It is additive, or a wave from the ROM.
fn saw(additive: bool) -> Option<Machine> {
    with(|p| {
        sources(p, 1);
        let still = [
            (src_idx::VOLUME, 115),
            (src_idx::DCF_CUTOFF, 70),
            (src_idx::DCF_RESONANCE, 0),
            (src_idx::DCF_ENV_DEPTH, 64),
            (src_idx::DCA_D1_LVL, 127),
            (src_idx::DCA_D2_LVL, 127),
            (src_idx::DCA_REL_TIME, 20),
            (src_idx::LFO_WAVE, 3),
            (src_idx::LFO_SPEED, 50),
            (src_idx::LFO_PITCH_DEP, 0),
            (src_idx::LFO_DCF_DEP, 0),
            (src_idx::LFO_DCA_DEP, 0),
        ];
        set(p, &still);
        p.sources[0].set_wave_id(if additive { 512 } else { 396 });
        p.fx.reverb_wet = 0;
        p.fx.efx.iter_mut().for_each(|slot| slot.depth = 0);
    })
}

/// A synth without a worker: the test renders it.
struct Slot {
    seat: Seat,
    renderer: Renderer,
    synth: Patched,
    frame: u64,
}

impl Slot {
    fn new(studio: &Studio, (cpu, bus, _): &Machine, saved: Option<&str>) -> Self {
        let seat = Seat::default();
        if let Some(saved) = saved {
            seat.set(saved.to_owned());
        }
        seat.prepare(|| studio.clone(), FORMAT);
        Self {
            seat,
            renderer: Renderer::default(),
            synth: Patched::new(cpu.clone(), bus.clone(), vec![]),
            frame: 0,
        }
    }

    fn panel(&self) -> Panel {
        self.seat.panel().unwrap()
    }

    fn port(&self, port: &str) -> Address {
        Address {
            instance: self.panel().id(),
            port: port.to_owned(),
        }
    }

    fn save(&self) -> String {
        self.seat.map(String::clone)
    }

    fn key(&mut self, k: u8, on: bool) {
        key(&mut self.synth, k, on);
        self.renderer.midi([if on { 0x90 } else { 0x80 }, k, 100]);
    }

    fn block(&mut self) -> Vec<[f32; 2]> {
        self.renderer.follow(&self.seat);
        self.panel().tick();
        let [mut l, mut r] = [[0.0; CHUNK]; 2];
        self.renderer
            .render(&mut self.synth, self.frame, [&mut l, &mut r]);
        self.frame += CHUNK as u64;
        l.iter().zip(r).map(|(l, r)| [*l, r]).collect()
    }
}

/// Plays all of them in step and returns what each played.
fn run<const N: usize>(slots: &mut [Slot; N], frames: usize) -> [Vec<[f32; 2]>; N] {
    let mut out = [const { vec![] }; N];
    for _ in 0..frames / CHUNK {
        for (slot, out) in slots.iter_mut().zip(&mut out) {
            out.extend(slot.block());
        }
    }
    out
}

fn power(x: &[[f32; 2]]) -> f32 {
    x.iter().flatten().map(|x| x * x).sum::<f32>() / x.len() as f32
}

/// Share of the power in the highs, whatever the volume.
fn brightness(x: &[[f32; 2]]) -> f32 {
    let steps: Vec<_> = x
        .windows(4)
        .map(|w| [w[3][0] - w[0][0], w[3][1] - w[0][1]])
        .collect();
    power(&steps) / power(x)
}

/// Strength of the sine of `hz`.
fn tone(x: &[[f32; 2]], hz: f32) -> f32 {
    use std::f64::consts::TAU;
    let (len, mut re, mut im) = (x.len() as f64, 0.0, 0.0);
    for (i, x) in x.iter().enumerate() {
        let window = 0.5 - 0.5 * (TAU * i as f64 / len).cos();
        let turn = TAU * f64::from(hz) * i as f64 / NATIVE_RATE;
        re += window * f64::from(x[0] + x[1]) * turn.cos();
        im += window * f64::from(x[0] + x[1]) * turn.sin();
    }
    (re.hypot(im) / x.len() as f64) as f32
}

fn correlation(a: &[f32], b: &[f32]) -> f32 {
    let mean = |x: &[f32]| x.iter().sum::<f32>() / x.len() as f32;
    let (a0, b0) = (mean(a), mean(b));
    let sum = |f: fn(f32, f32) -> f32| {
        let pairs = a.iter().zip(b);
        pairs.map(|(a, b)| f(a - a0, b - b0)).sum::<f32>()
    };
    sum(|a, b| a * b) / (sum(|a, _| a * a) * sum(|_, b| b * b)).sqrt()
}

/// The filter of the second synth follows the LFO of the first, and goes on doing so when the project is opened again.
#[test]
fn an_lfo_moves_the_filter_of_another_synth_and_the_project_remembers_it() {
    let (Some(from), Some(to)) = (saw(true), saw(true)) else {
        return;
    };
    let window = 42 * CHUNK;
    // What the LFO does, and how bright the other synth is meanwhile.
    let listen = |slots: &mut [Slot; 2]| {
        slots[0].key(48, true);
        slots[1].key(48, true);
        run(slots, ms(300));
        let (mut lfo, mut bright) = (vec![], vec![]);
        for _ in 0..50 {
            let [_, heard] = run(slots, window);
            let synth = &slots[0].synth;
            lfo.push(
                synth
                    .patch
                    .signals(&*synth.bus.work_ram, &synth.bus.synth.voices)[0]
                    .lfo,
            );
            bright.push(brightness(&heard).ln());
        }
        (lfo, bright)
    };
    let range = |x: &[f32]| {
        let ends = x
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
        ends.1 - ends.0
    };
    let studio = Studio::loopback();
    let mut slots = [&from, &to].map(|m| Slot::new(&studio, m, None));
    let still = range(&listen(&mut slots).1);

    let studio = Studio::loopback();
    let mut slots = [&from, &to].map(|m| Slot::new(&studio, m, None));
    run(&mut slots, 2 * CHUNK);
    let route = (slots[0].port("s1.lfo"), slots[1].port("all.cutoff"));
    slots[1].panel().connect(route.0, route.1, 2.0).unwrap();
    let saved = [&slots[0], &slots[1]].map(Slot::save);
    let (lfo, bright) = listen(&mut slots);
    assert!(
        range(&lfo) > 1.0,
        "the LFO turns, also if its patch does not use it"
    );
    let (moved, follows) = (range(&bright), correlation(&lfo, &bright));
    println!("brightness moves by {still} alone and {moved} routed, correlation {follows}");
    assert!(moved > 4.0 * still && follows > 0.8);
    drop(slots);

    let studio = Studio::loopback();
    let mut slots =
        [(&from, &saved[0]), (&to, &saved[1])].map(|(m, s)| Slot::new(&studio, m, Some(s)));
    run(&mut slots, 2 * CHUNK);
    let (lfo, bright) = listen(&mut slots);
    let follows = correlation(&lfo, &bright);
    assert!(range(&bright) > 4.0 * still && follows > 0.8, "{follows}");
    assert_eq!([&slots[0], &slots[1]].map(Slot::save), saved);
}

/// A source at audio rate on the frequency of another synth gives the sidebands of frequency modulation, between the
/// partials of the note. Both kinds of voices can do it.
#[test]
fn a_source_modulates_the_frequency_of_another_synth() {
    for additive in [true, false] {
        let (Some(from), Some(to)) = (saw(true), saw(additive)) else {
            return;
        };
        // 130.8 and 311.1 Hz.
        let (carrier, modulator) = (130.81, 311.13);
        let heard = |depth: Option<f32>| {
            let studio = Studio::loopback();
            let mut slots = [&from, &to].map(|m| Slot::new(&studio, m, None));
            run(&mut slots, 2 * CHUNK);
            if let Some(depth) = depth {
                let route = (slots[0].port("s1.out"), slots[1].port("s1.fm"));
                slots[1].panel().connect(route.0, route.1, depth).unwrap();
            }
            slots[0].key(63, true);
            slots[1].key(48, true);
            run(&mut slots, ms(200));
            let [_, x] = run(&mut slots, ms(600));
            let side = [carrier + modulator, 2.0 * carrier + modulator].map(|hz| tone(&x, hz));
            (side[0] + side[1]) / power(&x).sqrt()
        };
        let (plain, routed) = (heard(None), heard(Some(8.0)));
        println!("sidebands {plain} alone, {routed} routed");
        assert!(routed > 0.01 && routed > 10.0 * plain, "{additive}");
    }
}

/// What only the OS can use is moved for its notes and nowhere else: the patch in its memory stays.
#[test]
fn a_note_starts_with_a_moved_setting_and_the_patch_stays() {
    let Some(machine) = saw(true) else { return };
    let studio = Studio::loopback();
    let mut slots = [Slot::new(&studio, &machine, None)];
    run(&mut slots, 2 * CHUNK);
    let patch = |slot: &Slot| slot.synth.bus.work_ram[0x5_24BC..0x5_2712].to_vec();
    let before = patch(&slots[0]);
    let onset = |slots: &mut [Slot; 1]| {
        slots[0].key(60, true);
        let [x] = run(slots, ms(60));
        slots[0].key(60, false);
        let [_] = run(slots, ms(600));
        power(&x)
    };
    // The very first note of a patch starts slowly.
    onset(&mut slots);
    let hard = onset(&mut slots);
    let panel = slots[0].panel();
    let (one, attack) = (
        slots[0].port("xmod.macro1"),
        slots[0].port("s1.dca_attack_time"),
    );
    panel.connect(one, attack, 1.0).unwrap();
    slots[0].renderer.moment.macros[0] = 0.8;
    run(&mut slots, ms(50));
    let soft = onset(&mut slots);
    assert!(soft < hard / 10.0, "{soft} against {hard}");
    assert!(patch(&slots[0]) == before, "the patch is as it was");
    slots[0].renderer.moment.macros[0] = 0.0;
    run(&mut slots, ms(50));
    let again = onset(&mut slots);
    assert!(
        (0.5..2.0).contains(&(again / hard)),
        "{again} against {hard}"
    );
}

/// An OS that is not v4.03 may keep its voices elsewhere.
#[test]
fn an_unknown_os_plays_without_modulation() {
    let Some((cpu, mut bus, _)) = saw(true) else {
        return;
    };
    bus.flash[0x7_7000] ^= 1;
    let machine = (cpu, bus, vec![]);
    let heard = |route: bool| {
        let studio = Studio::loopback();
        let mut slots = [Slot::new(&studio, &machine, None)];
        run(&mut slots, 2 * CHUNK);
        if route {
            let ends = (slots[0].port("xmod.audio"), slots[0].port("all.pitch"));
            slots[0].panel().connect(ends.0, ends.1, 24.0).unwrap();
        }
        slots[0].key(60, true);
        run(&mut slots, ms(200))
    };
    assert!(power(&heard(false)[0]) > 1e-6);
    assert!(heard(true) == heard(false));
}

/// Two synths that move each other and themselves with everything at once.
/// Once the routes are gone, both play as if there had been none.
#[test]
fn two_synths_in_a_loop_stay_within_limits_and_recover() {
    let Some(base) = everything() else { return };
    let machine = (base.cpu, base.bus, vec![]);
    let studio = Studio::loopback();
    let mut slots = [(); 2].map(|()| Slot::new(&studio, &machine, None));
    run(&mut slots, 2 * CHUNK);
    for (from, to) in [(0, 1), (1, 0), (0, 0), (1, 1)] {
        for (source, dest) in [
            ("xmod.audio", "all.pitch"),
            ("s1.out", "all.cutoff"),
            ("s2.amp_env", "all.resonance"),
            ("xmod.audio", "all.fm"),
            ("s3.out", "all.level"),
            ("s4.lfo", "fx.reverb_wet"),
            ("s5.pitch_env", "all.dca_attack_time"),
        ] {
            let mut dests = Dest::ALL.iter().filter_map(|d| ports::dest(*d).shared());
            let depth = dests.find(|d| d.id.0 == dest).unwrap().max_depth;
            let (a, b) = (slots[from].port(source), slots[to].port(dest));
            slots[to].panel().connect(a, b, depth).unwrap();
        }
    }
    for slot in &mut slots {
        for k in [36, 48, 55, 64] {
            slot.key(k, true);
        }
    }
    let loud = run(&mut slots, ms(1000));
    let peak = |x: &[[f32; 2]]| x.iter().flatten().fold(0.0f32, |a, x| a.max(x.abs()));
    for x in &loud {
        assert!(x.iter().flatten().all(|x| x.is_finite()));
        println!("peak in the loop {}", peak(x));
        assert!((0.001..8.0).contains(&peak(x)), "{}", peak(x));
    }
    for route in slots[0].panel().routes() {
        slots[0].panel().remove(route.id);
        slots[1].panel().remove(route.id);
    }
    for slot in &mut slots {
        for k in [36, 48, 55, 64] {
            slot.key(k, false);
        }
        for cc in [64, 120] {
            slot.synth.midi([0xB0, cc, 0], 3);
        }
    }
    let rest = run(&mut slots, ms(4000));
    let mut alone = [Slot::new(&Studio::loopback(), &machine, None)];
    for cc in [64, 120] {
        alone[0].synth.midi([0xB0, cc, 0], 3);
    }
    let [alone_rest] = run(&mut alone, ms(4000));
    alone[0].key(60, true);
    let [reference] = run(&mut alone, ms(700));
    for (slot, rest) in slots.iter_mut().zip(&rest) {
        let end = |x: &[[f32; 2]]| peak(&x[x.len() - ms(500)..]);
        assert!(end(rest) <= 2.0 * end(&alone_rest) + 1e-4, "{}", end(rest));
        slot.key(60, true);
    }
    for x in run(&mut slots, ms(700)) {
        let ratio = power(&x) / power(&reference);
        let colour = brightness(&x) / brightness(&reference);
        println!("after the loop: power {ratio}, brightness {colour}");
        assert!((0.4..2.5).contains(&ratio) && (0.4..2.5).contains(&colour));
    }
}

#[test]
fn undo_in_the_host_goes_back_and_a_new_audio_format_keeps_the_place() {
    let studio = Studio::loopback();
    let seat = Seat::default();
    let prepare = |host_rate: f64| {
        let format = Format {
            host_rate,
            ..FORMAT
        };
        seat.prepare(|| studio.clone(), format);
    };
    prepare(48_000.0);
    let save = || seat.map(String::clone);
    let port = |port: &str| Address {
        instance: seat.panel().unwrap().id(),
        port: port.to_owned(),
    };
    let (bare, id) = (save(), seat.panel().unwrap().id());
    let (from, to) = (port("s1.amp_env"), port("s2.pan"));
    seat.panel().unwrap().connect(from, to, 0.5).unwrap();
    let routed = save();
    prepare(96_000.0);
    assert_eq!((seat.panel().unwrap().id(), save()), (id, routed));
    seat.set(bare.clone());
    assert_eq!(save(), bare, "the host may save before it prepares again");
    prepare(96_000.0);
    assert_eq!((seat.panel().unwrap().id(), save()), (id, bare));
    // A damaged project still opens.
    seat.set("nonsense".to_owned());
    prepare(96_000.0);
    assert_eq!(seat.panel().unwrap().routes().len(), 0);
    let never = Seat::default();
    assert_eq!(never.map(String::clone), "", "it has never played");
}

#[test]
fn the_song_runs_on_between_two_messages_from_the_host() {
    let moment = Moment {
        frame: 1000,
        song: 48_000.0,
        playing: true,
        ..Moment::default()
    };
    let at = |moment: &Moment, frame| moment.clock(frame, 48_000.0).song;
    assert!((at(&moment, 1441) - 48_480.0).abs() < 1e-6);
    assert!((at(&moment, 559) - 47_520.0).abs() < 1e-6);
    let stopped = Moment {
        playing: false,
        ..moment
    };
    assert!((at(&stopped, 1441) - 48_000.0).abs() < 1e-6);
}

/// The worker takes the synth's place along when it starts the instrument again.
#[test]
fn every_instrument_that_the_worker_starts_gets_the_cables() {
    let Some(os) = os() else { return };
    let settings = PluginSettings {
        firmware_path: Some(os),
        ..PluginSettings::default()
    };
    let shared = Shared::new();
    shared.xmod.prepare(Studio::loopback, FORMAT);
    let panel = shared.xmod.panel().unwrap();
    let mut engine = engine::Engine::spawn(shared.clone(), settings.clone());
    for tempo in [97.0, 98.0] {
        let start = Instant::now();
        while panel.clock() != Some((tempo as f32, true)) {
            // Long, because the start is slow without optimisation on a busy machine.
            assert!(start.elapsed() < Duration::from_secs(300), "{tempo}");
            if shared.status() == EngineStatus::Running {
                let _ = engine.moments.push(Moment {
                    tempo,
                    playing: true,
                    ..Moment::default()
                });
                while engine.audio.pop().is_ok() {
                    shared.consumed.fetch_add(1, Ordering::Relaxed);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        shared.push_control(Control::ReloadFirmware(settings.clone()));
    }
}

/// Both synths are on the page, also before there is an operating system.
#[test]
fn the_page_shows_the_synths_and_a_route() {
    let shared = Shared::new();
    let studio = Studio::loopback();
    shared.xmod.prepare(|| studio.clone(), FORMAT);
    let other = Seat::default();
    other.prepare(|| studio.clone(), FORMAT);
    let [here, there] = [&shared.xmod, &other].map(|seat| seat.panel().unwrap());
    [&here, &there].into_iter().for_each(Panel::tick);
    let port = |panel: &Panel, port: &str| Address {
        instance: panel.id(),
        port: port.to_owned(),
    };
    let (from, to) = (port(&there, "s1.lfo"), port(&here, "all.cutoff"));
    here.connect(from, to, 2.0).unwrap();
    [&here, &there].into_iter().for_each(Panel::tick);
    let params = Arc::new(K5000Params::with_seat(shared.xmod.clone()));
    let mut ui = SnapshotGui::new(params, shared);
    ui.set_page(Page::Xmod);
    let mut words = String::new();
    for n in 0..3 {
        words.clear();
        let mut frame = ui.run_frame(f64::from(n), 1.0);
        frame.textures_delta.clear();
        for clipped in frame.shapes {
            collect(&clipped.shape, &mut words);
        }
    }
    for want in [here.name(), there.name(), "CUTOFF".into(), "LFO".into()] {
        let want: String = want.split_whitespace().collect();
        assert!(words.contains(&want), "{want} is not in {words}");
    }
}

fn collect(shape: &egui::Shape, words: &mut String) {
    match shape {
        egui::Shape::Text(text) => {
            // Spaced lettering is one text for each letter.
            words.extend(text.galley.text().split_whitespace());
        }
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, words)),
        _ => {}
    }
}

/// Plays a key through XMOD from the host's block 40 to 240. `each` gets the
/// worker's blocks, and how many host frames the instrument waits.
fn play_through_xmod(
    studio: &Studio,
    seat: &Seat,
    renderer: &mut Renderer,
    mut each: impl FnMut(&mut Renderer, u64, u32),
) {
    let host_block = FORMAT.host_buffer;
    let to_native = NATIVE_RATE / FORMAT.host_rate;
    let panel = seat.panel().unwrap();
    let wait = panel.wait(&FORMAT);
    let mut player = Player::new(studio, FORMAT.host_rate, host_block);
    player.play_on(&panel);
    renderer.follow(seat);
    let mut frame = 0;
    for block in 0..400 {
        player.panel().tick();
        panel.tick();
        let song = (block * host_block) as f64;
        let (at, key, channel) = (10, 60, 1);
        let on = Note::On {
            frame: at,
            key,
            channel,
            velocity: 100.0 / 127.0,
        };
        let off = Note::Off {
            frame: at,
            key,
            channel,
        };
        let notes: &[Note] = match block {
            40 => &[on],
            240 => &[off],
            _ => &[],
        };
        let clock = Clock {
            song,
            playing: true,
            tempo: 120.0,
        };
        player.render(clock, host_block, notes);
        renderer.moment = Moment {
            frame: (song * to_native).round() as u64,
            song: song - f64::from(wait.frames()),
            playing: true,
            ..Moment::default()
        };
        let end = ((song + host_block as f64) * to_native) as u64;
        while frame + CHUNK as u64 <= end {
            each(renderer, frame, wait.frames());
            frame += CHUNK as u64;
        }
    }
}

#[test]
fn notes_that_come_through_xmod_are_midi_for_the_instrument() {
    let (studio, seat, mut renderer) = (Studio::loopback(), Seat::default(), Renderer::default());
    seat.prepare(|| studio.clone(), FORMAT);
    // It has no operating system: here it only has to let time pass.
    let (cpu, bus) = (
        Fr30::new(),
        K5000Bus::new(vec![0; 1 << 20], NATIVE_SAMPLE_RATE),
    );
    let (mut synth, mut got) = (Patched::new(cpu, bus, vec![]), vec![]);
    play_through_xmod(&studio, &seat, &mut renderer, |renderer, frame, wait| {
        renderer.receive(frame, CHUNK);
        got.extend(renderer.played.drain(..).map(|m| (frame, m, wait)));
        // Time goes on.
        let engine = renderer.engine.as_mut().unwrap();
        let clock = renderer.moment.clock(frame, FORMAT.host_rate);
        let [mut l, mut r] = [[0.0; CHUNK]; 2];
        engine.render(&mut synth, clock, &[], [0.0; 4], [&mut l, &mut r]);
    });
    // The instrument listens to the first channel, whichever the note was on.
    let messages: Vec<[u8; 3]> = got.iter().map(|(_, message, _)| *message).collect();
    assert_eq!(messages, [[0x90, 60, 100], [0x80, 60, 0]]);
    for ((frame, _, wait), block) in got.into_iter().zip([40, 240]) {
        assert!(wait > 0, "the instrument waits for the one that plays it");
        let played = (block * FORMAT.host_buffer + 10) as f64 + f64::from(wait);
        let early = played * NATIVE_RATE / FORMAT.host_rate - frame as f64;
        assert!(
            (-2.0..CHUNK as f64 + 2.0).contains(&early),
            "{early} frames early"
        );
    }
}

#[test]
fn the_instrument_plays_a_note_that_came_through_xmod() {
    let Some((cpu, bus, os)) = saw(true) else {
        return;
    };
    let (studio, seat, mut renderer) = (Studio::loopback(), Seat::default(), Renderer::default());
    seat.prepare(|| studio.clone(), FORMAT);
    let mut synth = Patched::new(cpu, bus, os);
    let (mut out, mut wait) = (vec![], 0);
    play_through_xmod(&studio, &seat, &mut renderer, |renderer, frame, waits| {
        let [mut l, mut r] = [[0.0; CHUNK]; 2];
        renderer.render(&mut synth, frame, [&mut l, &mut r]);
        out.extend(l.into_iter().zip(r).map(|(l, r)| [l, r]));
        wait = waits;
    });
    let at = |block: usize| {
        let frame = (block * FORMAT.host_buffer) as f64 + f64::from(wait);
        (frame * NATIVE_RATE / FORMAT.host_rate) as usize
    };
    let held = power(&out[at(100)..at(200)]);
    assert!(held > 1e-6, "{held}");
    assert!(
        power(&out[..at(39)]) < held / 100.0,
        "silent before the key"
    );
    assert!(power(&out[at(390)..]) < held / 30.0, "silent after it");
}
