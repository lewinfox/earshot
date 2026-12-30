//! earshot's real-time audio engine: decks, mixer and output.
//!
//! [`Engine`] is the control-side handle: it owns the output stream, sends
//! [`Command`]s to the audio thread, collects [`EngineEvent`]s from it, and hands out
//! a [`Monitor`] for reading the latest [`EngineSnapshot`].

pub mod command;
pub mod dsp;
pub mod engine;
pub mod fx;
pub mod keylock;
pub mod load;
pub mod output;
pub mod pad_fx;
pub mod phones_out;
pub mod processor;
pub mod realtime;
pub mod sampler;
pub mod scratch;
pub mod snapshot;
pub mod tempo;
pub mod transport;

// The offline code moved to `earshot-audio`. Re-exported so existing imports keep
// working; new code should use `earshot_audio` directly.
pub use earshot_audio::{
    beatgrid, decode, demo, energy, key, loudness, media, quick, stems, waveform,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread;
use std::time::Duration;

pub use command::{
    ChannelParam, ChannelState, Command, CueSet, DeckCmd, DeckId, DeckState, EQ_HIGH, EQ_LOW,
    EQ_MID, EngineState, HOTCUES, HotcueMode, LoadedTrack, LoopState, MAX_DECKS, MasterParam,
    MixerState, ParamId, Press, PreviewCmd, Set, XfCurve, XfSide,
};
pub use engine::{Out, Routing};
pub use fx::param::beats_text;
pub use fx::patch::{MAX_BLOCKS, MAX_MAPS};
pub use fx::{
    BeatRange, BlockKind, BlockSpec, FX_UNITS, FxCmd, FxRelease, FxTarget, FxUnitState, KnobMap,
    MIX_BLOCK, MIX_PARAMS, ParamDef, Patch, Place, Program, Shape, Unit, factory, step_beats,
};
pub use keylock::KEY_SHIFT_MAX;
pub use output::{OutputInfo, OutputOptions};
pub use pad_fx::{PadFx, PadFxKind};
pub use sampler::{SAMPLER_SLOTS, SampleSlot, SampleSnap, SampleState, SamplerCmd};
pub use snapshot::{DeckSnap, EngineEvent, EngineSnapshot, MixerSnap, Monitor, PreviewSnap, Stats};
pub use tempo::TempoRange;
pub use transport::LEAD_IN;

use engine::Renderer;

pub struct Engine {
    commands: rtrb::Producer<Command>,
    spare: Vec<rtrb::Producer<Command>>,
    events: rtrb::Consumer<EngineEvent>,
    monitor: Monitor,
    tap: Option<rtrb::Consumer<f32>>,
    master_tap: Option<rtrb::Consumer<f32>>,
    stats: Arc<Stats>,
    decks: usize,
    info: OutputInfo,
    gc_stop: Arc<AtomicBool>,
    /// A stepped engine's renderer ([`OutputOptions::stepped`]).
    stepped: Option<Stepped>,
    // Dropped last: stops the audio thread.
    _output: Option<output::OutputHandle>,
}

/// The renderer of an engine with no output, and the buffer it renders into.
struct Stepped {
    renderer: Renderer,
    /// Frames in a block, as a sound card would ask for them.
    block: usize,
    buf: Vec<f32>,
}

/// The channels a stepped engine renders (master and headphones).
const STEPPED_CHANNELS: usize = 4;

impl Engine {
    /// Start audio with `decks` live decks (at most [`MAX_DECKS`]).
    pub fn start(opts: &OutputOptions, decks: usize) -> Result<Engine, String> {
        let decks = decks.min(MAX_DECKS);
        let (app, ends) = engine::wire();
        let mut garbage_rx = app.garbage;

        let gc_stop = Arc::new(AtomicBool::new(false));
        let stop = gc_stop.clone();
        thread::Builder::new()
            .name("earshot-gc".into())
            .spawn(move || {
                while !stop.load(Relaxed) {
                    while let Ok(g) = garbage_rx.pop() {
                        drop(g);
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            })
            .map_err(|e| e.to_string())?;

        let (output, info, stepped) = if opts.stepped {
            let block = opts.buffer_frames.unwrap_or(256).max(1);
            let mut renderer = Renderer::new(ends, output::NULL_RATE, decks);
            renderer.set_stepped();
            let stepped = Stepped {
                renderer,
                block: block as usize,
                buf: vec![0.0; block as usize * STEPPED_CHANNELS],
            };
            (None, output::stepped_info(block), Some(stepped))
        } else {
            let stats = ends.stats().clone();
            let make = move |rate| Renderer::new(ends, rate, decks);
            let (output, info) = output::start(opts, stats, make)?;
            (Some(output), info, None)
        };
        Ok(Engine {
            commands: app.commands,
            spare: app.spare,
            events: app.events,
            monitor: app.monitor,
            tap: Some(app.tap),
            master_tap: Some(app.master_tap),
            stats: app.stats,
            decks,
            info,
            gc_stop,
            stepped,
            _output: output,
        })
    }

    /// Render `frames` of audio now, a block at a time, as a sound card would have
    /// asked for them. Only a stepped engine ([`OutputOptions::stepped`]) does
    /// anything: commands sent to it take effect in the next block rendered, and its
    /// snapshot and events are as of the last one.
    pub fn advance(&mut self, frames: usize) {
        let Some(s) = &mut self.stepped else {
            return;
        };
        let mut left = frames;
        while left > 0 {
            let n = left.min(s.block);
            s.renderer
                .process(&mut s.buf[..n * STEPPED_CHANNELS], STEPPED_CHANNELS);
            left -= n;
        }
    }

    /// How many commands sent with [`Engine::send`] the audio thread hasn't taken yet
    /// (a stepped engine takes them all in its next block).
    pub fn pending_commands(&self) -> usize {
        self.commands.buffer().capacity() - self.commands.slots()
    }

    /// Whether audio is rendered only when [`Engine::advance`] asks.
    pub fn is_stepped(&self) -> bool {
        self.stepped.is_some()
    }

    /// Queue a command for the audio thread. Fails only if the queue is full.
    pub fn send(&mut self, cmd: Command) -> Result<(), String> {
        self.commands
            .push(cmd)
            .map_err(|_| "engine command queue is full".to_string())
    }

    /// A command ring of its own for another thread (e.g. MIDI), so it can send
    /// without sharing [`Engine::send`]'s. There are a few; `None` once they're gone.
    pub fn sender(&mut self) -> Option<CommandSender> {
        self.spare.pop().map(CommandSender)
    }

    /// How many decks are live.
    pub fn decks(&self) -> usize {
        self.decks
    }

    /// Deck `index`, if it's live.
    pub fn deck(&self, index: usize) -> Option<DeckId> {
        DeckId::new(index).filter(|_| index < self.decks)
    }

    /// The next thing that happened on the audio thread, oldest first.
    pub fn next_event(&mut self) -> Option<EngineEvent> {
        self.events.pop().ok()
    }

    pub fn monitor(&self) -> &Monitor {
        &self.monitor
    }

    /// The state as of the most recent callback.
    pub fn snapshot(&self) -> EngineSnapshot {
        self.monitor.snapshot()
    }

    pub fn info(&self) -> &OutputInfo {
        &self.info
    }

    /// A copy of everything this engine sends to the device, from now on (once: `None`
    /// after the first call). Nothing is copied until it's taken.
    pub fn take_output_tap(&mut self) -> Option<OutputTap> {
        let samples = self.tap.take()?;
        self.stats.tapping.store(true, Relaxed);
        Some(OutputTap {
            samples,
            stats: self.stats.clone(),
            sample_rate: self.info.sample_rate,
        })
    }

    /// A copy of the master bus (stereo, interleaved, after the master level and the
    /// limiter: what the room hears), for recording (once: `None` after the first
    /// call). Nothing is copied until [`MasterTap::set_recording`] turns it on.
    pub fn take_master_tap(&mut self) -> Option<MasterTap> {
        let samples = self.master_tap.take()?;
        Some(MasterTap {
            samples,
            stats: self.stats.clone(),
            sample_rate: self.info.sample_rate,
        })
    }
}

/// The master bus, copied while recording ([`Engine::take_master_tap`]): interleaved
/// stereo at `sample_rate`. Read it often: when it's full, blocks are dropped (and
/// counted, [`MasterTap::dropped`]).
pub struct MasterTap {
    pub samples: rtrb::Consumer<f32>,
    stats: Arc<Stats>,
    pub sample_rate: u32,
}

impl MasterTap {
    /// Start or stop copying the master into the tap.
    pub fn set_recording(&self, on: bool) {
        self.stats.recording.store(on, Relaxed);
    }

    /// Frames dropped so far because the tap was full.
    pub fn dropped(&self) -> u64 {
        self.stats.record_dropped.load(Relaxed)
    }

    /// Whether the engine it came from has stopped (nothing more will come).
    pub fn is_abandoned(&self) -> bool {
        self.samples.is_abandoned()
    }
}

impl Drop for MasterTap {
    /// The engine stops copying once nobody reads.
    fn drop(&mut self) {
        self.stats.recording.store(false, Relaxed);
    }
}

/// What an engine sends to its device, copied ([`Engine::take_output_tap`]): the
/// interleaved samples, as many channels as the device has. Read it often: when it's
/// full, blocks are dropped (and counted in [`Stats::tap_dropped`]).
pub struct OutputTap {
    pub samples: rtrb::Consumer<f32>,
    stats: Arc<Stats>,
    pub sample_rate: u32,
}

impl OutputTap {
    /// The device's channels (0 until the first block).
    pub fn channels(&self) -> usize {
        self.stats.tap_channels.load(Relaxed) as usize
    }

    /// Blocks dropped so far because the tap was full.
    pub fn dropped(&self) -> u64 {
        self.stats.tap_dropped.load(Relaxed)
    }

    /// Underruns and overruns the sound card has reported so far.
    pub fn xruns(&self) -> u64 {
        self.stats.xruns.load(Relaxed)
    }
}

/// One thread's own ring into the engine (see [`Engine::sender`]). Commands from one
/// ring arrive in order; rings are drained one after another each block.
pub struct CommandSender(rtrb::Producer<Command>);

impl CommandSender {
    /// Queue a command. Fails if the queue is full or the engine has stopped.
    pub fn send(&mut self, cmd: Command) -> Result<(), String> {
        if self.0.is_abandoned() {
            return Err("audio is not running".into());
        }
        self.0
            .push(cmd)
            .map_err(|_| "engine command queue is full".to_string())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.gc_stop.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing is copied until the tap is taken; then every channel of every block.
    #[test]
    fn the_output_tap_copies_what_goes_to_the_device() {
        let opts = OutputOptions {
            stepped: true,
            buffer_frames: Some(256),
            ..OutputOptions::default()
        };
        let mut e = Engine::start(&opts, 2).unwrap();
        e.advance(512);
        let tap = e.take_output_tap().expect("a tap");
        assert!(e.take_output_tap().is_none(), "only once");
        assert_eq!(tap.samples.slots(), 0, "nothing before it was taken");
        e.advance(1024);
        assert_eq!(tap.channels(), STEPPED_CHANNELS);
        assert_eq!(tap.samples.slots(), 1024 * STEPPED_CHANNELS);
        assert_eq!(tap.dropped(), 0);
    }

    /// The master tap copies stereo frames only while recording is on, and stops
    /// when it's dropped.
    #[test]
    fn the_master_tap_copies_the_master_while_recording() {
        let opts = OutputOptions {
            stepped: true,
            buffer_frames: Some(256),
            ..OutputOptions::default()
        };
        let mut e = Engine::start(&opts, 2).unwrap();
        let tap = e.take_master_tap().expect("a tap");
        assert!(e.take_master_tap().is_none(), "only once");
        assert_eq!(tap.sample_rate, e.info().sample_rate);
        e.advance(512);
        assert_eq!(tap.samples.slots(), 0, "nothing until recording");
        tap.set_recording(true);
        e.advance(1024);
        assert_eq!(tap.samples.slots(), 1024 * 2, "stereo, every frame");
        tap.set_recording(false);
        e.advance(512);
        assert_eq!(tap.samples.slots(), 1024 * 2);
        assert_eq!(tap.dropped(), 0);
        tap.set_recording(true);
        let stats = e.stats.clone();
        drop(tap);
        assert!(!stats.recording.load(Relaxed), "nobody reads: off");
        drop(e);
        // (The engine gone, a tap taken before would say so.)
        let mut e = Engine::start(&opts, 2).unwrap();
        let tap = e.take_master_tap().unwrap();
        assert!(!tap.is_abandoned());
        drop(e);
        assert!(tap.is_abandoned());
    }
}
