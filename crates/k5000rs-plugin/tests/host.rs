//! Runs the whole plugin as a host does. The notes are skipped without the OS (`K5000_FW_PATH`).

use std::cell::Cell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use k5000rs_plugin::engine::EngineStatus;
use k5000rs_plugin::K5000Plugin;
use nih_plug::prelude::*;
use zerosize_xmod::{Address, Panel, Studio};

thread_local!(static STUDIO: Studio = Studio::loopback());

struct Host {
    events: VecDeque<NoteEvent<()>>,
    latency: Cell<u32>,
    transport: Transport,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            events: VecDeque::new(),
            latency: Cell::new(0),
            transport: Transport::new(48_000.0),
        }
    }
}

impl InitContext<K5000Plugin> for Host {
    fn plugin_api(&self) -> PluginApi {
        PluginApi::Clap
    }
    fn execute(&self, (): ()) {}
    fn set_latency_samples(&self, samples: u32) {
        self.latency.set(samples);
    }
    fn set_current_voice_capacity(&self, _: u32) {}
}

impl ProcessContext<K5000Plugin> for Host {
    fn plugin_api(&self) -> PluginApi {
        PluginApi::Clap
    }
    fn execute_background(&self, (): ()) {}
    fn execute_gui(&self, (): ()) {}
    fn process_mode(&self) -> ProcessMode {
        ProcessMode::Offline
    }
    fn transport(&self) -> &Transport {
        &self.transport
    }
    fn next_event(&mut self) -> Option<NoteEvent<()>> {
        self.events.pop_front()
    }
    fn send_event(&mut self, _: NoteEvent<()>) {}
    fn set_latency_samples(&self, samples: u32) {
        self.latency.set(samples);
    }
    fn set_current_voice_capacity(&self, _: u32) {}
}

const BLOCK: usize = 256;
const RATE: f32 = 48_000.0;

fn block(plugin: &mut K5000Plugin, host: &mut Host, audio: &mut [[f32; BLOCK]; 2]) {
    let mut buffer = Buffer::default();
    let [l, r] = audio;
    // SAFETY: the slices outlive the buffer and have BLOCK samples each.
    unsafe {
        buffer.set_slices(BLOCK, |s| {
            s.clear();
            s.extend([&mut l[..], &mut r[..]]);
        });
    }
    let mut aux = AuxiliaryBuffers {
        inputs: &mut [],
        outputs: &mut [],
    };
    plugin.process(&mut buffer, &mut aux, host);
}

/// The plugin as a host has it after loading, for a bounce: no sound is lost when the machine is slow.
fn start() -> (K5000Plugin, Host) {
    let mut plugin = K5000Plugin::new(|| STUDIO.with(Studio::clone));
    let mut host = Host::default();
    let config = BufferConfig {
        sample_rate: RATE,
        min_buffer_size: None,
        max_buffer_size: BLOCK as u32,
        process_mode: ProcessMode::Offline,
    };
    // nih-plug's wrappers start the smoothers before they initialize a plugin.
    let gain = &plugin.parameters().master_gain;
    gain.smoothed.reset(gain.value());
    assert!(plugin.initialize(&K5000Plugin::AUDIO_IO_LAYOUTS[0], &config, &mut host));
    plugin.reset();
    (plugin, host)
}

fn port(panel: &Panel, port: &str) -> Address {
    Address {
        instance: panel.id(),
        port: port.to_owned(),
    }
}

/// Whether there is an OS. If not, the plugin stays silent.
fn ready(plugin: &K5000Plugin) -> bool {
    let start = Instant::now();
    loop {
        match plugin.shared().status() {
            EngineStatus::Running => return true,
            EngineStatus::NoFirmware => {
                eprintln!("skipped: no firmware");
                return false;
            }
            _ => assert!(start.elapsed() < Duration::from_secs(20)),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Sample of the second note, when `moved` with a route to it, and the reported latency.
fn onset(moved: bool) -> Option<(usize, usize)> {
    let (mut from, mut from_host) = start();
    let (mut to, mut to_host) = start();
    if !ready(&from) || !ready(&to) {
        return None;
    }
    let panels = [&from, &to].map(|plugin| plugin.shared().xmod.panel().unwrap());
    let own = to_host.latency.get();
    if moved {
        let ends = (
            port(&panels[0], "xmod.audio"),
            port(&panels[1], "all.level"),
        );
        panels[1].connect(ends.0, ends.1, 0.0).unwrap();
    }
    let mut audio = [[0.0; BLOCK]; 2];
    let mut left = vec![];
    let event = |note: u8, on: bool| {
        let (timing, voice_id, channel, velocity) = (0, None, 0, 0.8);
        if on {
            NoteEvent::NoteOn {
                timing,
                voice_id,
                channel,
                note,
                velocity,
            }
        } else {
            NoteEvent::NoteOff {
                timing,
                voice_id,
                channel,
                note,
                velocity,
            }
        }
    };
    for n in 0..500 {
        for panel in &panels {
            panel.tick();
        }
        // The very first note of a patch starts slowly.
        match n {
            20 => to_host.events.push_back(event(60, true)),
            60 => to_host.events.push_back(event(60, false)),
            400 => to_host.events.push_back(event(60, true)),
            _ => {}
        }
        block(&mut from, &mut from_host, &mut audio);
        block(&mut to, &mut to_host, &mut audio);
        left.extend_from_slice(&audio[0]);
    }
    assert_eq!(from_host.latency.get(), own, "a source does not wait");
    let peak = |x: &[f32]| x.iter().fold(0.0f32, |a, x| a.max(x.abs()));
    let quiet = peak(&left[380 * BLOCK..400 * BLOCK]);
    let loud = peak(&left);
    assert!(quiet < loud / 10.0, "{quiet} against {loud}");
    let note = &left[400 * BLOCK..];
    let at = note.iter().position(|x| x.abs() > loud / 5.0);
    Some((at.expect("a note"), to_host.latency.get() as usize))
}

/// What modulates a synth arrives on time because its own notes are late, and the host knows.
#[test]
fn a_synth_with_a_route_to_it_waits() {
    let Some((at, latency)) = onset(false) else {
        return;
    };
    let (late, longer) = onset(true).unwrap();
    println!("onset {at}, latency {latency}; with a route {late} and {longer}");
    assert!(longer - latency >= BLOCK, "{latency}, {longer}");
    // The instrument answers within a few milliseconds, and never twice the same.
    assert!((late - at).abs_diff(longer - latency) < 300, "{at}, {late}");
}
