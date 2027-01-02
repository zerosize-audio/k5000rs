//! XMOD: modulation between all synths that run on this computer.
//!
//! [`Patched`] tells the others what there is to connect, and brings their signals to the emulated chips. [`Seat`] is the
//! synth's place in the studio: it is saved with the project and has the page.
//!
//! No route changes a patch. What only the OS can use it finds in its memory while it runs, and nobody else ever sees it.

mod ports;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crossbeam_queue::ArrayQueue;
use k5000_rs::bus::K5000Bus;
use k5000_rs::fr30::Fr30;
use k5000_rs::patchbay::{knows, Cable, Patchbay, Signals, Socket, SOURCES};
use nih_plug::params::persist::PersistentField;
use nih_plug::prelude::{nih_log, Transport};
use nih_plug_egui::egui::{Rect, Ui};
use zerosize_xmod::{
    Clock, DestInfo, Engine, Format, ModBlock, Modulate, Note, Panel, Ports, Share, SourceInfo,
    Studio, SynthInfo, Wait,
};
use zerosize_xmod_ui::Xmod;

use ports::{Controller, End, Signal, Tap};
pub use ports::{Dest, Source};

use crate::engine::{step_cpu_cycles, CPU_HZ, NATIVE_SAMPLE_RATE};

const INFO: SynthInfo = SynthInfo {
    name: "K5000RS",
    version: env!("CARGO_PKG_VERSION"),
};
const NATIVE_RATE: f64 = NATIVE_SAMPLE_RATE as f64;

/// The instrument with the signals that go to and come from other synths.
pub struct Patched {
    pub cpu: Fr30,
    pub bus: K5000Bus,
    /// What the OS came in.
    pub os: Vec<u8>,
    /// CPU cycles that are still due.
    cycles: f64,
    patch: Patchbay,
    /// Whether the patchbay knows this OS. Without that there is no modulation.
    known: bool,
    controllers: Controllers,
    frames: Vec<(f32, f32)>,
    /// One value for the whole block.
    held: Vec<f32>,
}

/// Positions as the instrument last got them, from 0 to 1, and the bender from -1 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Controllers {
    wheel: f32,
    bend: f32,
    pressure: f32,
    expression: f32,
    sustain: f32,
}

impl Default for Controllers {
    fn default() -> Self {
        Self {
            wheel: 0.0,
            bend: 0.0,
            pressure: 0.0,
            expression: 1.0,
            sustain: 0.0,
        }
    }
}

impl Controllers {
    fn take(&mut self, [status, a, b]: [u8; 3]) {
        let [x, y] = [a, b].map(|v| f32::from(v & 0x7F) / 127.0);
        match (status & 0xF0, a) {
            (0xB0, 1) => self.wheel = y,
            (0xB0, 11) => self.expression = y,
            (0xB0, 64) => self.sustain = y,
            (0xB0, 121) => *self = Self::default(),
            (0xD0, _) => self.pressure = x,
            (0xE0, _) => {
                let bend = f32::from(a & 0x7F) + 128.0 * f32::from(b & 0x7F) - 8192.0;
                self.bend = (bend / 8191.0).max(-1.0);
            }
            _ => {}
        }
    }
}

impl Patched {
    #[must_use]
    pub fn new(cpu: Fr30, bus: K5000Bus, os: Vec<u8>) -> Self {
        Self {
            known: knows(&*bus.flash),
            cpu,
            bus,
            os,
            cycles: 0.0,
            patch: Patchbay::default(),
            controllers: Controllers::default(),
            frames: vec![],
            held: vec![],
        }
    }

    /// Sends a message of `len` bytes to the instrument.
    pub fn midi(&mut self, message: [u8; 3], len: usize) {
        self.controllers.take(message);
        self.bus.push_midi(&message[..len.min(3)]);
    }

    /// Renders one block, through the plain path unless there are cables.
    fn play(&mut self, [left, right]: [&mut [f32]; 2], cables: bool) {
        self.frames.resize(left.len(), (0.0, 0.0));
        self.cycles += left.len() as f64 * (CPU_HZ / NATIVE_RATE);
        let cycles = self.cycles as u64;
        self.cycles -= cycles as f64;

        // Edits reach the OS between two blocks, so that they never meet a lent value.
        let lends = cables && self.patch.lends;
        if lends {
            self.patch.lend(&mut *self.bus.work_ram);
        }
        step_cpu_cycles(&mut self.cpu, &mut self.bus, cycles);
        if lends {
            self.patch.take_back(&mut *self.bus.work_ram);
        }
        if cables {
            let (memory, synth) = (&self.bus.work_ram, &mut self.bus.synth);
            self.patch.follow(&**memory, &synth.voices);
            synth.render_patched(&mut self.frames, &mut self.patch);
        } else {
            self.bus.synth.render_block(&mut self.frames);
        }
        for ((l, r), x) in left.iter_mut().zip(right).zip(&self.frames) {
            (*l, *r) = *x;
        }
    }

    /// Plugs `offsets` into every socket that `end` stands for.
    fn plug(&mut self, end: End, offsets: &[f32]) {
        let add = |cable: &mut Cable, unit: f32| {
            let signal = cable.signal.iter_mut().zip(offsets);
            if cable.plugged {
                signal.for_each(|(y, x)| *y += x * unit);
            } else {
                signal.for_each(|(y, x)| *y = x * unit);
                cable.plugged = true;
            }
        };
        let sources = |source: Option<usize>| source.map_or(0..SOURCES, |s| s..s + 1);
        match end {
            End::Voice(socket, source) => {
                let unit = if socket == Socket::Tilt {
                    ports::TILT
                } else {
                    1.0
                };
                sources(source).for_each(|s| add(self.patch.cable(socket, s), unit));
            }
            End::Setting(byte, source) => {
                let by = 127.0 * offsets.first().copied().unwrap_or(0.0);
                sources(source).for_each(|s| self.patch.settings[s][byte] += by);
                self.patch.lends = true;
            }
            End::Bus(n) => add(&mut self.patch.buses[n], 1.0),
            End::Reverb => add(&mut self.patch.reverb, 1.0),
            End::Efx(n) => add(&mut self.patch.efx[n], 1.0),
            End::Eq(n) => add(&mut self.patch.eq[n], 1.0),
            End::Nowhere => {}
        }
    }

    fn value(&self, tap: Tap, signals: &[Signals; SOURCES]) -> f32 {
        let c = &self.controllers;
        match tap {
            Tap::Voice(signal, s) => match signal {
                Signal::PitchEnv => signals[s].pitch_env,
                Signal::FilterEnv => signals[s].filter_env,
                Signal::AmpEnv => signals[s].amp_env,
                Signal::FormantEnv => signals[s].formant_env,
                Signal::Lfo => signals[s].lfo,
                Signal::Out => 0.0,
            },
            Tap::Controller(controller) => match controller {
                Controller::Wheel => c.wheel,
                Controller::Bend => c.bend,
                Controller::Pressure => c.pressure,
                Controller::Expression => c.expression,
                Controller::Sustain => c.sustain,
            },
        }
    }
}

impl Modulate for Patched {
    type Source = Source;
    type Dest = Dest;

    fn source(source: Source) -> Share<SourceInfo> {
        ports::source(source)
    }

    fn dest(dest: Dest) -> Share<DestInfo> {
        ports::dest(dest)
    }

    fn inventory(&self) -> Vec<String> {
        ports::inventory()
    }

    fn render(&mut self, block: &mut ModBlock<'_, Self>, out: [&mut [f32]; 2]) {
        let frames = block.frames();
        // Allocates for the first block only.
        if self.held.len() < frames {
            self.patch.reserve(frames);
            self.held.resize(frames, 0.0);
        }
        self.patch.unplug();
        let mut plugged = false;
        for dest in Dest::ALL {
            if let Some(offsets) = block.audio(*dest, None) {
                self.plug(ports::end(*dest), offsets);
                plugged = true;
            }
        }
        let (mut wanted, mut follows) = (false, false);
        self.patch.listen = false;
        for source in Source::ALL.iter().filter(|s| block.wanted(**s)) {
            wanted = true;
            if let Tap::Voice(signal, _) = ports::tap(*source) {
                follows = true;
                self.patch.listen |= signal == Signal::Out;
            }
        }
        self.play(out, self.known && (plugged || follows));
        if !wanted {
            return;
        }
        let signals = if self.known && follows {
            let (memory, synth) = (&self.bus.work_ram, &self.bus.synth);
            self.patch.signals(&**memory, &synth.voices)
        } else {
            Default::default()
        };
        for source in Source::ALL.iter().copied() {
            if !block.wanted(source) {
                continue;
            }
            // The voices are already one signal, so there is no voice to name.
            match ports::tap(source) {
                Tap::Voice(Signal::Out, s) if self.known => {
                    block.tap(source, None, 0, &self.patch.played[s][..frames]);
                }
                tap => {
                    let value = self.value(tap, &signals);
                    self.held.fill(value);
                    block.tap(source, None, 0, &self.held[..frames]);
                }
            }
        }
    }
}

/// Where the song is at one moment of the synth's input, and the macros.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    /// The native frame that the synth renders for it.
    pub frame: u64,
    /// Song position in host frames.
    song: f64,
    playing: bool,
    tempo: f64,
    macros: [f32; 4],
    /// The host bounces: then it waits for everybody.
    offline: bool,
}

impl Default for Moment {
    fn default() -> Self {
        Self {
            frame: 0,
            song: 0.0,
            playing: false,
            tempo: 120.0,
            macros: [0.0; 4],
            offline: false,
        }
    }
}

impl Moment {
    /// `frame` is what the synth renders for the start of this buffer.
    #[must_use]
    pub fn new(frame: u64, transport: &Transport, macros: [f32; 4], offline: bool) -> Self {
        let song = transport.pos_samples().filter(|_| transport.playing);
        Self {
            frame,
            song: song.unwrap_or(0) as f64,
            playing: song.is_some(),
            tempo: transport.tempo.unwrap_or(120.0),
            macros,
            offline,
        }
    }

    /// The clock at native frame `frame`, which may be before the moment.
    fn clock(&self, frame: u64, host_rate: f64) -> Clock {
        let since = frame as f64 - self.frame as f64;
        let passed = since * host_rate / NATIVE_RATE;
        Clock {
            song: self.song + if self.playing { passed } else { 0.0 },
            playing: self.playing,
            tempo: self.tempo,
        }
    }
}

/// What the worker needs to take part. It comes from the thread that prepares the plugin.
pub enum Wiring {
    Join(Box<Engine<Patched>>),
    Format(Format),
}

/// Renders for the worker, connected once there is something to connect to.
#[derive(Default)]
pub struct Renderer {
    engine: Option<Box<Engine<Patched>>>,
    format: Option<Format>,
    pub moment: Moment,
    notes: Vec<Note>,
    /// What others play on the instrument in the next block.
    played: Vec<[u8; 3]>,
}

impl Renderer {
    /// Takes over what the plugin has set up since.
    pub fn follow(&mut self, seat: &Seat) {
        while let Some(wiring) = seat.0.wiring.pop() {
            match wiring {
                Wiring::Join(engine) => self.engine = Some(engine),
                Wiring::Format(format) => self.format = Some(format),
            }
            if let (Some(engine), Some(format)) = (&mut self.engine, self.format) {
                engine.prepare(format);
            }
        }
    }

    /// Notes a key for the next block.
    pub fn midi(&mut self, message: [u8; 3]) {
        add(&mut self.notes, message);
    }

    /// Fetches what others play on the instrument in the block that starts at native frame `frame`.
    fn receive(&mut self, frame: u64, frames: usize) {
        let (Some(engine), Some(format)) = (&mut self.engine, self.format) else {
            return;
        };
        let clock = self.moment.clock(frame, format.host_rate);
        let played = &mut self.played;
        engine.set_offline(self.moment.offline);
        engine.notes(clock, frames, |note| played.push(message(note)));
    }

    /// Renders the block that starts at native frame `frame`.
    pub fn render(&mut self, synth: &mut Patched, frame: u64, [left, right]: [&mut [f32]; 2]) {
        self.receive(frame, left.len());
        // The instrument takes notes between two blocks, those of the host as well.
        for message in self.played.drain(..) {
            add(&mut self.notes, message);
            synth.midi(message, 3);
        }
        if let (Some(engine), Some(format)) = (&mut self.engine, self.format) {
            let clock = self.moment.clock(frame, format.host_rate);
            engine.render(synth, clock, &self.notes, self.moment.macros, [left, right]);
        } else {
            synth.play([left, right], false);
        }
        self.notes.clear();
    }
}

/// Adds what a message says about keys.
fn add(notes: &mut Vec<Note>, [status, key, velocity]: [u8; 3]) {
    let (frame, channel, key) = (0, status & 0x0F, key & 0x7F);
    match (status & 0xF0, velocity) {
        (0x90, 1..) => notes.push(Note::On {
            frame,
            key,
            channel,
            velocity: f32::from(velocity) / 127.0,
        }),
        (0x80 | 0x90, _) => notes.push(Note::Off {
            frame,
            key,
            channel,
        }),
        // All notes off
        (0xB0, _) if key == 123 => notes.extend((0..128).map(|key| Note::Off {
            frame,
            key,
            channel,
        })),
        _ => {}
    }
}

/// A note as the instrument gets it from a host: always on the first channel.
fn message(note: Note) -> [u8; 3] {
    match note {
        Note::On { key, velocity, .. } => {
            let velocity = (velocity * 127.0).round().clamp(1.0, 127.0) as u8;
            [0x90, key & 0x7F, velocity]
        }
        Note::Off { key, .. } => [0x80, key & 0x7F, 0],
    }
}

/// The synth's place in the studio. It has none until the host prepares the plugin, so that a host
/// that only looks for plugins starts nothing.
#[derive(Clone, Default)]
pub struct Seat(Arc<Inner>);

struct Inner {
    /// For the worker.
    wiring: ArrayQueue<Wiring>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The page, with the panel behind it.
    joined: Option<(Panel, Xmod)>,
    /// What the project says, until the synth takes its place.
    loaded: Option<String>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            wiring: ArrayQueue::new(32),
            state: Mutex::default(),
        }
    }
}

impl Seat {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the synth's place in the studio, or goes back to the one that a project remembers. Both may
    /// come after the host has started the plugin, or never.
    ///
    /// Returns how long the plugin has to delay its input, so that its routes arrive on time.
    pub fn prepare(&self, studio: impl FnOnce() -> Studio, format: Format) -> Wait {
        let mut state = self.state();
        let loaded = state.loaded.take();
        let stays = state
            .joined
            .as_ref()
            .is_some_and(|(panel, _)| loaded.as_ref().is_none_or(|saved| panel.restore(saved)));
        if !stays {
            // The old one leaves first: its id may be the one that the project remembers.
            state.joined = None;
            let (engine, panel) = studio().join::<Patched>(&INFO, loaded.as_deref());
            if let Some(problem) = panel.problem() {
                nih_log!("XMOD: {problem}");
            }
            panel.accept_notes();
            state.joined = Some((panel.clone(), Xmod::new(panel)));
            self.0.wiring.force_push(Wiring::Join(Box::new(engine)));
        }
        self.0.wiring.force_push(Wiring::Format(format));
        let panel = state.joined.as_ref().map(|(panel, _)| panel);
        panel.map(|panel| panel.wait(&format)).unwrap_or_default()
    }

    /// The panel, once the synth has its place.
    #[must_use]
    pub fn panel(&self) -> Option<Panel> {
        self.state().joined.as_ref().map(|(panel, _)| panel.clone())
    }

    /// Draws the page. Returns whether there is one.
    pub fn show(&self, ui: &mut Ui, rect: Rect) -> bool {
        let mut state = self.state();
        let Some((_, page)) = &mut state.joined else {
            return false;
        };
        page.show(ui, rect);
        true
    }

    /// The page's readouts, for the header.
    pub fn readouts(&self, ui: &mut Ui) {
        if let Some((_, page)) = &self.state().joined {
            page.readouts(ui);
        }
    }

    /// The page's buttons, for the header.
    pub fn tools(&self, ui: &mut Ui) {
        if let Some((_, page)) = &self.state().joined {
            page.tools(ui);
        }
    }
}

/// The host saves the synth's id, name and routes with the project.
impl PersistentField<'_, String> for Seat {
    fn set(&self, saved: String) {
        self.state().loaded = Some(saved);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let state = self.state();
        // A state that the synth has not taken over yet is newer than what the synth has.
        let joined = || state.joined.as_ref().map(|(panel, _)| panel.save());
        f(&state.loaded.clone().or_else(joined).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests;
