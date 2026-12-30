//! The real-time part: decks, mixer and the render loop that runs on the audio thread.
//!
//! Rules for everything reachable from [`Renderer::process`]: no allocation, no locks,
//! no frees. Commands arrive on `rtrb` ring buffers (one per sending thread, since a
//! ring has one producer); replaced track data leaves on
//! another ring buffer to be dropped elsewhere; events go out on a third; state is
//! published as one [`EngineSnapshot`] per callback through a triple buffer.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use crate::beatgrid::Beatgrid;
use crate::command::{
    ChannelParam, Command, DeckCmd, DeckId, DeckState, EngineState, HOTCUES, HotcueMode,
    LoadedTrack, LoopState, MAX_DECKS, MasterParam, ParamId, Press, PreviewCmd, XfCurve, XfSide,
};
use crate::decode::TrackAudio;
use crate::dsp::{self, Limiter, Smoothed};
use crate::fx::{BeatClock, FALLBACK_BPM, FX_UNITS, FxCmd, FxTarget, FxUnit, FxUnitState};
use crate::keylock::KEY_SHIFT_MAX;
use crate::load::LoadWatch;
use crate::pad_fx::PadFxSlot;
use crate::processor::{Channel, KNOB_SECS, MasterChain};
use crate::sampler::{SampleSlot, Sampler};
use crate::snapshot::{
    DeckSnap, EngineEvent, EngineSnapshot, MixerSnap, Monitor, PreviewSnap, Stats,
};
use crate::stems::{self, StemAudio};
use crate::tempo::TempoRange;
use crate::transport::{JumpReason, LEAD_IN, Mix, Player, StemMix};

/// Largest block rendered in one go; bigger device buffers are rendered in chunks.
pub const MAX_BLOCK: usize = 4096;
/// Seconds for a level meter to fall back by a factor of e.
const VU_FALL_SECS: f64 = 0.25;
const COMMAND_SLOTS: usize = 1024;
/// Command rings: the main one plus spares for other threads (MIDI), each with one
/// sender, so no thread has to lock another's to send.
pub(crate) const COMMAND_RINGS: usize = 3;
const EVENT_SLOTS: usize = 256;
const GARBAGE_SLOTS: usize = 64;
/// The output tap's room, in samples: a few seconds of a 4-channel device.
const TAP_SAMPLES: usize = 1 << 20;
/// The master tap's room, in samples: about 10 s of stereo at 48 kHz, so a recorder's
/// disk can stall a while before anything is lost.
const MASTER_TAP_SAMPLES: usize = 1 << 20;

// ---- output routing ----------------------------------------------------------------

/// Where a stereo bus goes on the device. Channels are 0-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Out {
    Off,
    /// Left on this channel, right on the next.
    Stereo(u16),
    /// Left and right summed onto one channel (e.g. split cueing on a laptop).
    Mono(u16),
}

/// Master and headphone buses to device channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Routing {
    pub master: Out,
    pub phones: Out,
}

/// The headphones' routing, shared with their own device's stream (lock-free).
#[derive(Default)]
pub struct PhonesRoute(std::sync::atomic::AtomicU32);

impl PhonesRoute {
    pub fn set(&self, out: Out) {
        let v = match out {
            Out::Off => 0,
            Out::Stereo(c) => 1 << 16 | c as u32,
            Out::Mono(c) => 2 << 16 | c as u32,
        };
        self.0.store(v, Relaxed);
    }

    pub fn get(&self) -> Out {
        let v = self.0.load(Relaxed);
        let c = (v & 0xffff) as u16;
        match v >> 16 {
            1 => Out::Stereo(c),
            2 => Out::Mono(c),
            _ => Out::Off,
        }
    }
}

impl Routing {
    /// Master on 1/2, headphones on 3/4 when the device has them (DDJ-400 layout).
    pub fn default_for(channels: u16) -> Routing {
        Routing {
            master: Out::Stereo(0),
            phones: if channels >= 4 {
                Out::Stereo(2)
            } else {
                Out::Off
            },
        }
    }
}

impl Default for Routing {
    fn default() -> Routing {
        Routing::default_for(4)
    }
}

/// Add a stereo frame to `frame` as `out` says. Channels the device lacks are skipped.
#[inline]
pub(crate) fn route(frame: &mut [f32], out: Out, l: f32, r: f32) {
    let ch = frame.len();
    match out {
        Out::Off => {}
        Out::Stereo(c) if ch == 1 => {
            if c == 0 {
                frame[0] += 0.5 * (l + r);
            }
        }
        Out::Stereo(c) => {
            let c = c as usize;
            if c + 1 < ch {
                frame[c] += l;
                frame[c + 1] += r;
            }
        }
        Out::Mono(c) => {
            if (c as usize) < ch {
                frame[c as usize] += 0.5 * (l + r);
            }
        }
    }
}

// ---- wiring --------------------------------------------------------------------------

/// Things the audio thread must not free itself.
pub enum Garbage {
    Track(Arc<LoadedTrack>),
    Grid(Arc<Beatgrid>),
    Stems(Arc<StemAudio>),
    Audio(Arc<TrackAudio>),
    State(Box<EngineState>),
    Fx(Box<crate::fx::Program>),
}

/// The app's ends of the engine's rings.
pub(crate) struct AppEnds {
    pub commands: rtrb::Producer<Command>,
    /// The other rings' senders, handed out by [`crate::Engine::sender`].
    pub spare: Vec<rtrb::Producer<Command>>,
    pub events: rtrb::Consumer<EngineEvent>,
    pub garbage: rtrb::Consumer<Garbage>,
    pub monitor: Monitor,
    /// What goes to the device, copied (see [`crate::Engine::take_output_tap`]).
    pub tap: rtrb::Consumer<f32>,
    /// The master bus, copied (see [`crate::Engine::take_master_tap`]).
    pub master_tap: rtrb::Consumer<f32>,
    pub stats: Arc<Stats>,
}

/// The audio thread's ends, handed to [`Renderer::new`].
pub(crate) struct RendererEnds {
    commands: [rtrb::Consumer<Command>; COMMAND_RINGS],
    events: rtrb::Producer<EngineEvent>,
    garbage: rtrb::Producer<Garbage>,
    snapshots: triple_buffer::Input<EngineSnapshot>,
    stats: Arc<Stats>,
    tap: rtrb::Producer<f32>,
    master_tap: rtrb::Producer<f32>,
}

impl RendererEnds {
    pub fn stats(&self) -> &Arc<Stats> {
        &self.stats
    }
}

/// Make the rings and the snapshot buffer between the app and a renderer.
pub(crate) fn wire() -> (AppEnds, RendererEnds) {
    let mut senders = Vec::with_capacity(COMMAND_RINGS);
    let command_rx = std::array::from_fn(|_| {
        let (tx, rx) = rtrb::RingBuffer::new(COMMAND_SLOTS);
        senders.push(tx);
        rx
    });
    let commands = senders.remove(0);
    let (event_tx, events) = rtrb::RingBuffer::new(EVENT_SLOTS);
    let (garbage_tx, garbage) = rtrb::RingBuffer::new(GARBAGE_SLOTS);
    let (snap_in, snap_out) = triple_buffer::triple_buffer(&EngineSnapshot::default());
    let stats = Arc::new(Stats::default());
    let (tap_tx, tap) = rtrb::RingBuffer::new(TAP_SAMPLES);
    let (master_tap_tx, master_tap) = rtrb::RingBuffer::new(MASTER_TAP_SAMPLES);
    (
        AppEnds {
            commands,
            spare: senders,
            events,
            garbage,
            monitor: Monitor::new(snap_out, stats.clone()),
            tap,
            master_tap,
            stats: stats.clone(),
        },
        RendererEnds {
            commands: command_rx,
            events: event_tx,
            garbage: garbage_tx,
            snapshots: snap_in,
            stats,
            tap: tap_tx,
            master_tap: master_tap_tx,
        },
    )
}

/// Events on their way out. When the app falls behind they're counted and dropped.
struct Outbox {
    tx: rtrb::Producer<EngineEvent>,
    stats: Arc<Stats>,
}

impl Outbox {
    fn send(&mut self, e: EngineEvent) {
        if self.tx.push(e).is_err() {
            self.stats.dropped_events.fetch_add(1, Relaxed);
        }
    }
}

// ---- deck --------------------------------------------------------------------------

/// Holding cue or a hot cue to play from it, and back on release.
#[derive(Clone, Copy, PartialEq)]
enum Preview {
    None,
    Cue,
    Hotcue(usize),
}

struct Deck {
    id: DeckId,
    track: Option<Arc<LoadedTrack>>,
    /// The loaded track's grid, or an edited one ([`Command::SetGrid`]).
    grid: Option<Arc<Beatgrid>>,
    player: Player,
    rate: f64,
    range: TempoRange,
    /// The tempo fader's position and whether it's in control: see
    /// [`DeckSnap::fader`].
    fader: f64,
    fader_live: bool,
    nudge: f64,
    /// A jog wheel's bend: how fast it's turning (seconds of track a second), easing
    /// back to 0 over [`BEND_SECS`] when it stops.
    bend: f64,
    /// See [`DeckCmd::Vinyl`].
    vinyl: bool,
    sync: bool,
    quantize: bool,
    cue_point: f64,
    preview: Preview,
    /// Slip mode is on ([`DeckCmd::Slip`]).
    slip: bool,
    /// While slipping: where the track has got to underneath, playing on at the
    /// deck's tempo. `None`: not slipping.
    slip_pos: Option<f64>,
    /// The hot cue held down that is slipping.
    slip_hotcue: Option<usize>,
    /// Paused with slip on: the track plays on underneath until play.
    slip_paused: bool,
    /// What a hot cue does while stopped ([`Command::SetHotcueMode`]).
    hotcue_mode: HotcueMode,
    hotcues: [Option<f64>; HOTCUES],
    /// While synced: the smoothed tempo ratio to the leader, and the smoothed phase
    /// correction on top of it. 0 = not following yet.
    sync_ratio: f64,
    sync_correction: f64,
    /// The deck it's following this block.
    following: Option<DeckId>,
    /// See [`DeckSnap::tempo`].
    tempo: f64,
    /// Playing at the last publish, to send Started/Stopped.
    was_playing: bool,
    /// Nothing has played it, moved the playhead or set the cue since the track was
    /// loaded, so [`Command::InitialCue`] may still move both.
    untouched: bool,
    /// The cue point was set by hand since the track was loaded ([`DeckSnap::cue_by_hand`]).
    cue_by_hand: bool,
    /// The loaded track's stems, once worked out ([`Command::SetStems`]).
    stems: Option<Arc<StemAudio>>,
    /// Each stem's level, as set (muted is 0); and the gain it plays at now, which
    /// eases toward that over [`STEM_RAMP_SECS`].
    stem_level: [f64; stems::COUNT],
    stem_gain: [f32; stems::COUNT],
    /// Seconds of audio the deck stays quiet for after a search step (see
    /// [`SEARCH_QUIET_SECS`]), and its level now, eased over [`STEM_RAMP_SECS`].
    search_quiet: f64,
    search_gain: f32,
}

/// Quiet while searching: ease a deck's block toward silence while a search is on
/// (`quiet`: seconds of it left), and back up after; `gain` is its level now.
fn search_mute(quiet: &mut f64, gain: &mut f32, buf: &mut [f32], sr: f64) {
    let n = buf.len() / 2;
    let target = if *quiet > 0.0 { 0.0 } else { 1.0 };
    *quiet = (*quiet - n as f64 / sr).max(0.0);
    if *gain == 1.0 && target == 1.0 {
        return;
    }
    let step = (1.0 / (STEM_RAMP_SECS * sr)) as f32;
    for frame in buf.as_chunks_mut::<2>().0 {
        *gain += (target - *gain).clamp(-step, step);
        frame[0] *= *gain;
        frame[1] *= *gain;
    }
}

/// A search (SHIFT + jog) is silent: the deck goes quiet on its first step and comes
/// back this long after its last. A jog wheel turning steadily steps far more often.
const SEARCH_QUIET_SECS: f64 = 0.15;

/// How long a stem takes to go from silent to full (or back): short enough not to
/// hear as a fade, long enough not to click.
const STEM_RAMP_SECS: f64 = 0.008;

/// Sync follows the leader's tempo averaged over this many beats either side, so
/// beat-to-beat wobble in an analysed grid doesn't shake the follower.
const SYNC_TEMPO_BEATS: usize = 16;
/// Seconds for the followed tempo and the phase correction to settle.
const SYNC_TEMPO_SECS: f64 = 0.5;
const SYNC_PHASE_SECS: f64 = 0.25;
/// Phase errors smaller than this (beats; ~4 ms at 120 BPM) are left alone.
const SYNC_DEADBAND: f64 = 0.008;

/// A jog wheel's bend: turning it as fast as a record goes (1.8 s a turn at 33⅓ rpm)
/// speeds the deck up by this much (0.05 = 5%): a full turn moves the track 90 ms
/// against the others, however fast it's turned. The turning speed is measured over
/// [`BEND_SECS`], and springs back over it.
const BEND: f64 = 0.05;
/// On a stopped deck, the jog wheel moves the track this fraction of its turn.
const STOPPED_JOG: f64 = 0.2;
const BEND_SECS: f64 = 0.1;

/// The tempo fader picks the tempo up when it comes this close (in fader travel,
/// -1..1) or moves past it.
const PICKUP: f64 = 0.01;

/// A crossfader side's level at position `x` (-1..1) on `curve`. Sharp: both full
/// in the centre, each fading out (a quarter cosine) as the fader moves to the other
/// side. Constant power: a quarter cosine across the whole travel, so the two sides'
/// powers always add up to one.
fn xf_gain(curve: XfCurve, x: f64, side: usize) -> f64 {
    let away = if side == 0 { x } else { -x };
    let q = std::f64::consts::FRAC_PI_2;
    match curve {
        XfCurve::Sharp => (away.max(0.0) * q).cos(),
        XfCurve::ConstantPower => ((away + 1.0) / 2.0 * q).cos(),
    }
}

/// Without a grid, beat maths falls back to 120 BPM from zero.
const FALLBACK_BEAT: f64 = 0.5;

impl Deck {
    /// `keylock`: give it a pitch shifter (sample rate, largest block).
    fn new(id: DeckId, keylock: Option<(u32, usize)>) -> Self {
        let mut player = Player::new(LEAD_IN, keylock, id.index());
        player.keylock = true;
        Deck {
            id,
            track: None,
            grid: None,
            player,
            rate: 0.0,
            range: TempoRange::default(),
            fader: 0.0,
            fader_live: true,
            nudge: 0.0,
            bend: 0.0,
            vinyl: true,
            sync: false,
            quantize: true,
            cue_point: 0.0,
            preview: Preview::None,
            slip: false,
            slip_pos: None,
            slip_hotcue: None,
            slip_paused: false,
            hotcue_mode: HotcueMode::default(),
            hotcues: [None; HOTCUES],
            sync_ratio: 0.0,
            sync_correction: 0.0,
            following: None,
            tempo: 1.0,
            was_playing: false,
            untouched: false,
            cue_by_hand: false,
            stems: None,
            stem_level: [1.0; stems::COUNT],
            stem_gain: [1.0; stems::COUNT],
            search_quiet: 0.0,
            search_gain: 1.0,
        }
    }

    /// The stem gains for an `n`-frame block: where they are, and where they'll be at
    /// its end (eased toward the levels set).
    fn stem_ramp(&mut self, n: usize, sr: f64) -> ([f32; stems::COUNT], [f32; stems::COUNT]) {
        let from = self.stem_gain;
        let max = (n as f64 / (STEM_RAMP_SECS * sr)) as f32;
        let has_stems = self.stems.is_some();
        for ((gain, &level), &was) in self.stem_gain.iter_mut().zip(&self.stem_level).zip(&from) {
            let target = level as f32;
            let d = (target - was).clamp(-max, max);
            *gain = if has_stems { was + d } else { target };
        }
        (from, self.stem_gain)
    }

    fn generation(&self) -> u64 {
        self.track.as_ref().map_or(0, |t| t.generation)
    }

    fn pos(&self) -> f64 {
        self.player.transport.pos()
    }

    fn playing(&self) -> bool {
        self.player.transport.playing
    }

    /// Move the playhead. Loading and [`Command::InitialCue`] go to the transport
    /// directly; anything through here counts as the deck being moved.
    fn jump(&mut self, to: f64, why: JumpReason) {
        self.untouched = false;
        self.player.transport.jump(to, why);
    }

    /// Something that slips is starting: with slip on and the deck playing, the track
    /// carries on underneath from here (if it isn't already).
    fn slip_begin(&mut self) {
        if self.slip && self.playing() && self.slip_pos.is_none() {
            self.slip_pos = Some(self.pos());
        }
    }

    /// Anything slipping still going: a held hot cue, a hand on the record, a pause,
    /// a loop.
    fn slipping(&self) -> bool {
        self.slip_hotcue.is_some()
            || self.player.scratch.held()
            || self.slip_paused
            || self.player.transport.loop_.active
    }

    /// After a command or a block: once nothing slips any more, play on from where
    /// the track got to underneath. A loop that turned itself on (the track's active
    /// loop) starts slipping here.
    fn slip_settle(&mut self) {
        if self.player.transport.loop_.active {
            self.slip_begin();
        }
        if let Some(p) = self.slip_pos
            && !self.slipping()
        {
            self.slip_pos = None;
            self.jump(p, JumpReason::Slip);
        }
    }

    /// Stop slipping where the sound is (slip turned off, a new track).
    fn slip_stop(&mut self) {
        self.slip_pos = None;
        self.slip_hotcue = None;
        self.slip_paused = false;
    }

    /// The track underneath plays on through an `n`-frame block, at the deck's speed:
    /// while playing, or paused by slip.
    fn slip_advance(&mut self, n: usize, sr: f64) {
        if let Some(p) = &mut self.slip_pos
            && (self.player.transport.playing || self.slip_paused)
        {
            *p = (*p + self.player.speed * n as f64 / sr).min(self.player.transport.duration());
        }
    }

    fn loop_(&mut self) -> &mut LoopState {
        &mut self.player.transport.loop_
    }

    fn duration(&self) -> f64 {
        self.player.transport.duration()
    }

    fn beat_at(&self, t: f64) -> f64 {
        match &self.grid {
            Some(g) => g.beat_at(t),
            None => t / FALLBACK_BEAT,
        }
    }

    fn time_at(&self, b: f64) -> f64 {
        match &self.grid {
            Some(g) => g.time_at(b),
            None => b * FALLBACK_BEAT,
        }
    }

    /// Tempo for sync: the grid's tempo around the playhead, averaged widely (the
    /// grid's one tempo when it is straight).
    fn sync_bpm(&self) -> Option<f64> {
        self.grid
            .as_ref()
            .map(|g| g.bpm_at(self.pos(), SYNC_TEMPO_BEATS))
    }

    /// `t`, or the nearest beat when quantising ([`Beatgrid::nearest_beat`]): what
    /// every quantised action (cue, loop in and out, beat loops, hot cues) starts on.
    fn snap(&self, t: f64) -> f64 {
        match (&self.grid, self.quantize) {
            (Some(g), true) => g.nearest_beat(t),
            _ => t,
        }
    }

    /// After the tempo moved without the fader: the fader is in control again only
    /// if it's where the tempo now is.
    fn check_pickup(&mut self) {
        self.fader_live = (self.range.fader(self.rate) - self.fader).abs() < PICKUP;
    }

    fn base_speed(&self) -> f64 {
        (1.0 + self.rate) * self.bent()
    }

    /// A jog wheel turned `by` seconds of track at `at` (the engine's clock; heard of
    /// at `now`): see [`DeckCmd::Bend`].
    fn bend(&mut self, by: f64, at: f64, now: f64) {
        if self.track.is_none() || self.player.scratch.held() {
            return;
        }
        if self.playing() {
            self.bend += by / BEND_SECS;
        } else {
            self.untouched = false;
            self.player.scratch.nudge(by * STOPPED_JOG, at, now);
        }
    }

    /// The nudge and the jog wheel's bend, as a factor on the speed.
    fn bent(&self) -> f64 {
        (1.0 + self.nudge + BEND * self.bend).max(0.0)
    }

    /// Put `track` on the deck, stopped at its cue point (the grid's first beat if it
    /// has none). Tempo, sync, quantize and keylock stay as they were. Returns what it
    /// replaced, for the garbage ring.
    fn load(
        &mut self,
        track: Arc<LoadedTrack>,
    ) -> (Option<Arc<LoadedTrack>>, Option<Arc<Beatgrid>>) {
        let old_grid = std::mem::replace(&mut self.grid, track.grid.clone());
        let first_beat = self.grid.as_ref().map_or(0.0, |g| g.time_at(0.0).max(0.0));
        let cue = track.cues.main.unwrap_or(first_beat);
        let t = &mut self.player.transport;
        t.set_duration(track.audio.duration());
        t.playing = false;
        t.loop_ = LoopState::default();
        t.active_loop = None;
        t.jump(cue, JumpReason::Load);
        self.player.speed = 1.0;
        self.player.key_shift = 0.0;
        self.player.scratch.cancel();
        self.cue_point = cue;
        self.untouched = true;
        self.cue_by_hand = false;
        self.hotcues = track.cues.hot;
        self.nudge = 0.0;
        self.preview = Preview::None;
        self.slip_stop();
        self.sync_ratio = 0.0;
        self.sync_correction = 0.0;
        self.tempo = 1.0;
        self.stem_level = [1.0; stems::COUNT];
        self.stem_gain = [1.0; stems::COUNT];
        (self.track.replace(track), old_grid)
    }

    /// Everything but the track and the channel from `s`.
    fn restore(&mut self, s: &DeckState) {
        let loaded = self.track.is_some();
        self.jump(s.position, JumpReason::Restore);
        self.player.transport.playing = loaded && s.playing;
        self.player.transport.loop_ = s.loop_;
        self.player.keylock = s.keylock;
        self.set_key_shift(s.key_shift);
        self.vinyl = s.vinyl;
        if let Some(c) = s.cues.main {
            self.cue_point = c;
        }
        self.hotcues = s.cues.hot;
        self.range = s.range;
        let (lo, hi) = s.range.bounds();
        self.rate = s.rate.clamp(lo, hi);
        self.fader = s.fader.clamp(-1.0, 1.0);
        self.fader_live = s.fader_live;
        self.sync = s.sync;
        self.quantize = s.quantize;
    }

    /// [`Command::InitialCue`]: the cue point and the playhead to `at`, if the deck is
    /// still as it was loaded.
    fn initial_cue(&mut self, at: f64, out: &mut Outbox) {
        if !self.untouched || self.playing() || self.track.is_none() {
            return;
        }
        self.cue_point = at.max(-LEAD_IN);
        self.player.transport.jump(self.cue_point, JumpReason::Load);
        out.send(EngineEvent::CueSet {
            deck: self.id,
            generation: self.generation(),
            position: self.cue_point,
            by_hand: false,
        });
    }

    fn event_loop(&mut self, out: &mut Outbox) {
        out.send(EngineEvent::LoopSet {
            deck: self.id,
            generation: self.generation(),
            loop_: self.player.transport.loop_,
        });
    }

    /// The commands that only need this deck. (Play and Sync need the others; see
    /// [`Renderer::deck_cmd`].)
    fn apply(&mut self, cmd: DeckCmd, out: &mut Outbox) {
        let generation = self.generation();
        match cmd {
            DeckCmd::Cue(press) => {
                if self.track.is_none() {
                    return;
                }
                // Every press sets the cue, plays or moves the playhead.
                self.untouched = false;
                let playing = self.playing();
                // Put the cue where the playhead is (on the beat, when quantising),
                // and the playhead on it.
                let mut set_here = |dk: &mut Self| {
                    dk.cue_point = dk.snap(dk.pos());
                    dk.cue_by_hand = true;
                    dk.jump(dk.cue_point, JumpReason::Cue);
                    out.send(EngineEvent::CueSet {
                        deck: dk.id,
                        generation,
                        position: dk.cue_point,
                        by_hand: true,
                    });
                };
                match press {
                    // A hand on the platter of a playing deck has found a place by
                    // ear: the cue goes there, as on a stopped deck, and the deck
                    // waits on it (letting go doesn't play on).
                    Press::Down
                        if playing
                            && self.preview == Preview::None
                            && self.player.scratch.held() =>
                    {
                        self.player.transport.playing = false;
                        set_here(self);
                    }
                    Press::Down if playing && self.preview == Preview::None => {
                        self.player.transport.playing = false;
                        self.jump(self.cue_point, JumpReason::Cue);
                    }
                    Press::Down if !playing => {
                        if (self.pos() - self.cue_point).abs() < 0.005 {
                            self.preview = Preview::Cue;
                            self.player.transport.playing = true;
                        } else {
                            set_here(self);
                        }
                    }
                    Press::Up if self.preview == Preview::Cue => {
                        self.player.transport.playing = false;
                        self.preview = Preview::None;
                        self.jump(self.cue_point, JumpReason::Cue);
                    }
                    _ => {}
                }
            }
            DeckCmd::Seek(t) => self.jump(t, JumpReason::Seek),
            DeckCmd::Search(by) => {
                // Silent from the first step: no fade-out to hear the jump through.
                if self.search_quiet == 0.0 {
                    self.search_gain = 0.0;
                }
                self.search_quiet = SEARCH_QUIET_SECS;
                self.jump(self.pos() + by, JumpReason::Seek)
            }
            DeckCmd::SetCue(at) => {
                self.untouched = false;
                self.cue_point = at.unwrap_or_else(|| self.snap(self.pos())).max(-LEAD_IN);
                self.cue_by_hand = true;
                out.send(EngineEvent::CueSet {
                    deck: self.id,
                    generation,
                    position: self.cue_point,
                    by_hand: true,
                });
            }
            DeckCmd::StemLevel { stem, level } => {
                if let Some(l) = self.stem_level.get_mut(stem as usize) {
                    *l = level.clamp(0.0, 1.0);
                }
            }
            DeckCmd::StemMute { stem, set } => {
                // Muted is level 0, unmuted level 1, so the level can be dragged
                // back up from a mute (and a stem already as asked keeps its level).
                if let Some(l) = self.stem_level.get_mut(stem as usize) {
                    let muted = *l <= 0.0;
                    let mute = set.apply(muted);
                    if mute != muted {
                        *l = if mute { 0.0 } else { 1.0 };
                    }
                }
            }
            DeckCmd::SetLoop { start, end } => {
                if end > start {
                    self.slip_begin();
                    *self.loop_() = LoopState {
                        start: Some(start),
                        end: Some(end),
                        active: true,
                    };
                    self.jump(start, JumpReason::Loop);
                    self.event_loop(out);
                }
            }
            DeckCmd::ActiveLoop(l) => {
                self.player.transport.active_loop = l.filter(|(s, e)| e > s);
            }
            DeckCmd::BeatJump(beats) => {
                let target = self.time_at(self.beat_at(self.pos()) + beats);
                let l = self.player.transport.loop_;
                if l.active
                    && let (Some(i), Some(o)) = (l.start, l.end)
                {
                    let start = Some(self.time_at(self.beat_at(i) + beats));
                    let end = Some(self.time_at(self.beat_at(o) + beats));
                    *self.loop_() = LoopState { start, end, ..l };
                    self.event_loop(out);
                }
                self.jump(target, JumpReason::BeatJump);
            }
            DeckCmd::BeatLoop(beats) => {
                let l = self.player.transport.loop_;
                if l.active
                    && let (Some(lin), Some(lout)) = (l.start, l.end)
                {
                    // The same size again ends the loop; another size resizes it from
                    // the same start.
                    let size = self.beat_at(lout) - self.beat_at(lin);
                    if (size - beats).abs() < 1e-6 {
                        self.loop_().active = false;
                    } else {
                        let end = self.time_at(self.beat_at(lin) + beats);
                        self.loop_().end = Some(end);
                        // Past the new end: to the same place in the shorter loop, so
                        // it plays on to the end of it, still on the beat.
                        let pos = self.pos();
                        if pos >= end {
                            self.jump(lin + (pos - lin) % (end - lin), JumpReason::Loop);
                        }
                    }
                } else if l.active {
                    self.loop_().active = false;
                } else {
                    self.slip_begin();
                    // The nearest beat, as for a cue: one just ahead is played on into.
                    let start = self.snap(self.pos());
                    let end = self.time_at(self.beat_at(start) + beats);
                    *self.loop_() = LoopState {
                        start: Some(start),
                        end: Some(end),
                        active: true,
                    };
                }
                self.event_loop(out);
            }
            DeckCmd::LoopIn => {
                let start = Some(self.snap(self.pos()));
                *self.loop_() = LoopState {
                    start,
                    end: None,
                    active: false,
                };
                self.event_loop(out);
            }
            DeckCmd::LoopOut => {
                let end = self.snap(self.pos());
                // From the loop in just set, or the loop playing; with neither (an
                // old loop left, or none), from the cue point, as rekordbox does.
                let l = self.player.transport.loop_;
                let start = match l.start {
                    Some(i) if l.active || l.end.is_none() => i,
                    _ => self.cue_point,
                };
                if end > start {
                    self.slip_begin();
                    let l = self.loop_();
                    l.start = Some(start);
                    l.end = Some(end);
                    l.active = true;
                    self.event_loop(out);
                }
            }
            DeckCmd::Reloop(set) => {
                let l = self.player.transport.loop_;
                let on = set.apply(l.active);
                if on == l.active {
                    return;
                }
                if !on {
                    self.loop_().active = false;
                } else if let (Some(i), Some(o)) = (l.start, l.end) {
                    self.slip_begin();
                    self.loop_().active = true;
                    if self.pos() > o {
                        self.jump(i, JumpReason::Loop);
                    }
                } else {
                    return;
                }
                self.event_loop(out);
            }
            DeckCmd::LoopScale(factor) => {
                let l = self.player.transport.loop_;
                if let (Some(i), Some(o)) = (l.start, l.end) {
                    let bi = self.beat_at(i);
                    let len = (self.beat_at(o) - bi) * factor;
                    if len > 1.0 / 64.0 {
                        let new_out = self.time_at(bi + len);
                        self.loop_().end = Some(new_out);
                        let pos = self.pos();
                        if l.active && pos >= new_out {
                            self.jump(i + (pos - i) % (new_out - i), JumpReason::Loop);
                        }
                        self.event_loop(out);
                    }
                }
            }
            DeckCmd::HotcueGate { slot, press } => {
                let slot = slot as usize;
                if self.track.is_none() || slot >= HOTCUES {
                    return;
                }
                match (press, self.hotcues[slot]) {
                    (Press::Down, Some(t)) => {
                        if self.slip && self.playing() && self.preview == Preview::None {
                            self.slip_begin();
                            self.slip_hotcue = Some(slot);
                        } else if self.slip_hotcue != Some(slot) {
                            self.preview = Preview::Hotcue(slot);
                        }
                        self.jump(t, JumpReason::Hotcue);
                        self.player.transport.playing = true;
                    }
                    (Press::Up, _) if self.slip_hotcue == Some(slot) => {
                        self.slip_hotcue = None;
                    }
                    (Press::Up, Some(t)) if self.preview == Preview::Hotcue(slot) => {
                        self.player.transport.playing = false;
                        self.preview = Preview::None;
                        self.jump(t, JumpReason::Hotcue);
                    }
                    _ => {}
                }
            }
            DeckCmd::Hotcue { slot, press } => {
                let slot = slot as usize;
                if self.track.is_none() || slot >= HOTCUES {
                    return;
                }
                match (press, self.hotcues[slot]) {
                    (Press::Down, None) => {
                        let t = self.snap(self.pos());
                        self.hotcues[slot] = Some(t);
                        out.send(EngineEvent::HotcueSet {
                            deck: self.id,
                            generation,
                            slot: slot as u8,
                            position: Some(t),
                        });
                    }
                    (Press::Down, Some(t)) => {
                        // Held on a playing deck with slip on: back to where the
                        // track got to when it's let go.
                        if self.slip && self.playing() {
                            self.slip_begin();
                            self.slip_hotcue = Some(slot);
                        }
                        self.jump(t, JumpReason::Hotcue);
                        if !self.playing() {
                            self.player.transport.playing = true;
                            // Held: it stops and goes back on release. Pressed: it
                            // just plays on.
                            if self.hotcue_mode == HotcueMode::PlayWhileHeld {
                                self.preview = Preview::Hotcue(slot);
                            }
                        }
                    }
                    (Press::Up, _) if self.slip_hotcue == Some(slot) => {
                        self.slip_hotcue = None;
                    }
                    (Press::Up, Some(t)) if self.preview == Preview::Hotcue(slot) => {
                        self.player.transport.playing = false;
                        self.preview = Preview::None;
                        self.jump(t, JumpReason::Hotcue);
                    }
                    _ => {}
                }
            }
            DeckCmd::HotcueClear(slot) => {
                if let Some(h) = self.hotcues.get_mut(slot as usize)
                    && h.take().is_some()
                {
                    out.send(EngineEvent::HotcueSet {
                        deck: self.id,
                        generation,
                        slot,
                        position: None,
                    });
                }
            }
            DeckCmd::Rate(value) => {
                let (lo, hi) = self.range.bounds();
                self.rate = value.clamp(lo, hi);
                self.check_pickup();
            }
            DeckCmd::TempoFader(position) => {
                let target = self.range.fader(self.rate);
                let was = self.fader;
                self.fader = position.clamp(-1.0, 1.0);
                if self.sync {
                    self.check_pickup();
                } else {
                    let crossed = (was - target) * (self.fader - target) <= 0.0;
                    if crossed || (self.fader - target).abs() < PICKUP {
                        self.fader_live = true;
                    }
                    if self.fader_live {
                        self.rate = self.range.rate(self.fader);
                    }
                }
            }
            DeckCmd::TempoRange(range) => self.set_range(range),
            DeckCmd::TempoRangeNext => self.set_range(self.range.next()),
            DeckCmd::Nudge(amount) => self.nudge = amount,
            // With the clock: the renderer does these.
            DeckCmd::Vinyl(_)
            | DeckCmd::Hand(_)
            | DeckCmd::HandMove { .. }
            | DeckCmd::Bend { .. } => {}
            DeckCmd::Quantize(set) => self.quantize = set.apply(self.quantize),
            DeckCmd::Slip(set) => {
                self.slip = set.apply(self.slip);
                if self.slip {
                    // Already looping or holding the record: that slips from now.
                    if self.slipping() {
                        self.slip_begin();
                    }
                } else {
                    self.slip_stop();
                }
            }
            DeckCmd::Keylock(set) => self.player.keylock = set.apply(self.player.keylock),
            DeckCmd::KeyShift(n) => self.set_key_shift(n),
            DeckCmd::KeyShiftBy(n) => self.set_key_shift(self.player.key_shift + n),
            // Handled by the renderer.
            DeckCmd::Play(_)
            | DeckCmd::Sync(_)
            | DeckCmd::Pfl(_)
            | DeckCmd::Crossfader(_)
            | DeckCmd::PadFx(_) => {}
        }
    }

    fn set_key_shift(&mut self, semitones: f64) {
        if semitones.is_finite() {
            self.player.key_shift = semitones.clamp(-KEY_SHIFT_MAX, KEY_SHIFT_MAX);
        }
    }

    fn set_range(&mut self, range: TempoRange) {
        let (lo, hi) = range.bounds();
        self.range = range;
        self.rate = self.rate.clamp(lo, hi);
        self.check_pickup();
    }

    fn snapshot(&self, ch: &Channel) -> DeckSnap {
        let l = self.player.transport.loop_;
        DeckSnap {
            track_id: self.track.as_ref().map(|t| t.track_id),
            generation: self.generation(),
            position: self.pos(),
            duration: self.duration(),
            playing: self.playing(),
            speed: if self.player.scratch.active() {
                self.player.scratch.speed()
            } else {
                self.player.speed
            },
            tempo: self.tempo,
            rate: self.rate,
            range: self.range,
            fader: self.fader,
            fader_live: self.fader_live,
            // The track's one tempo times the tempo fader: steady while playing, and
            // unmoved by nudges and sync's small phase corrections. A synced deck's
            // `rate` is set to match the leader, so it shows the leader's tempo.
            bpm: self.grid.as_ref().map(|g| g.mean_bpm() * (1.0 + self.rate)),
            sync: self.sync,
            following: self.following,
            quantize: self.quantize,
            keylock: self.player.keylock,
            key_shift: self.player.key_shift,
            // The renderer's: see `Renderer::publish`.
            pad_fx: None,
            vinyl: self.vinyl,
            loop_in: l.start,
            loop_out: l.end,
            loop_active: l.active,
            active_loop: self.player.transport.active_loop,
            cue_point: self.cue_point,
            cue_by_hand: self.cue_by_hand,
            hotcues: self.hotcues,
            volume: ch.get(ChannelParam::Volume),
            pfl: ch.pfl,
            pregain: ch.get(ChannelParam::Trim),
            auto_gain: ch.auto_gain(),
            eq: [0, 1, 2].map(|b| ch.get(ChannelParam::Eq(b))),
            filter: ch.get(ChannelParam::Filter),
            crossfader: ch.crossfader,
            vu: ch.vu as f64,
            stems: self.stems.is_some(),
            stem_level: self.stem_level,
            slip: self.slip,
            slip_position: self.slip_pos,
        }
    }
}

// ---- renderer (audio thread) -------------------------------------------------------

pub struct Renderer {
    commands: [rtrb::Consumer<Command>; COMMAND_RINGS],
    garbage: rtrb::Producer<Garbage>,
    outbox: Outbox,
    snapshots: triple_buffer::Input<EngineSnapshot>,
    stats: Arc<Stats>,
    /// A copy of what goes to the device, while [`Stats::tapping`].
    out_tap: rtrb::Producer<f32>,
    /// A copy of the master bus (stereo, after the limiter), while
    /// [`Stats::recording`].
    master_tap: rtrb::Producer<f32>,
    callbacks: u64,
    last_block_frames: u32,
    /// All [`MAX_DECKS`] exist, so a [`DeckId`] can always index them. Only the first
    /// `live` are rendered and take commands.
    decks: [Deck; MAX_DECKS],
    channels: [Channel; MAX_DECKS],
    live: usize,
    /// The decks effects can go on: the first `fx_decks` ([`Command::SetFxDecks`]).
    fx_decks: usize,
    /// The deck synced decks follow, if the app picked one.
    sync_leader: Option<DeckId>,
    sample_rate: f64,
    /// Per-deck stereo scratch, master and headphone buses (interleaved stereo).
    deck_buf: [Vec<f32>; MAX_DECKS],
    master: Vec<f32>,
    phones: Vec<f32>,
    preview_buf: Vec<f32>,
    routing: Routing,
    /// The headphones on their own device: their bus goes here instead
    /// ([`crate::phones_out`]), and their routing to [`PhonesRoute`].
    phones_tap: Option<(rtrb::Producer<f32>, Arc<PhonesRoute>)>,
    preview: Option<Arc<TrackAudio>>,
    preview_player: Player,
    preview_gain: f32,
    /// The sampler's slots, mixed into the master with the decks.
    sampler: Sampler,
    master_chain: MasterChain,
    /// Each channel after its fader and crossfader, where the effect units go.
    post: [Vec<f32>; MAX_DECKS],
    /// The headphone cue bus (before the head mix).
    cue: Vec<f32>,
    /// FX CUE: each unit's effect on its target, for the headphones.
    fx_cue: [Vec<f32>; FX_UNITS],
    /// What FX CUE adds to the headphones' cue side, this block.
    fx_phones: Vec<f32>,
    /// The crossfader's left and right gains, per frame of the block.
    xf_frames: Vec<[f32; 2]>,
    fx: [FxUnit; FX_UNITS],
    /// Per unit: seconds per beat when its target last moved (an echo's tail keeps
    /// its timing while the deck is stopped), and a free-running beat for when
    /// there's nothing to follow.
    fx_spb: [f64; FX_UNITS],
    fx_free_beat: [f64; FX_UNITS],
    /// Each unit's beat while tapped, from 0 at the last tap.
    fx_tap_beat: [f64; FX_UNITS],
    /// Each live deck's pad effect slot, straight after its channel, and the deck's
    /// seconds per beat when it last moved (as `fx_spb`).
    pad_fx: [Option<PadFxSlot>; MAX_DECKS],
    pad_spb: [f64; MAX_DECKS],
    crossfader: f64,
    xf_curve: XfCurve,
    /// Left and right crossfader gains, eased.
    xf_gain: [Smoothed; 2],
    head_gain: Smoothed,
    head_mix: Smoothed,
    /// Master cue ([`MasterParam::MasterCue`]).
    master_cue: bool,
    /// See [`Command::PhonesCueOnly`].
    phones_cue_only: bool,
    limiters: [Limiter; 2],
    limiting: f64,
    vu_main: [f32; 2],
    /// Per-sample easing for faders; see [`KNOB_SECS`].
    knob_ease: f64,
    /// The engine's clock: seconds of audio rendered. [`Renderer::clock_at`] places a
    /// moment (a hand's move on the mouse or a jog wheel) on it.
    frames: u64,
    epoch: Instant,
    /// The clock minus seconds since `epoch`, as of the last callback, smoothed:
    /// callbacks come a little unevenly.
    clock_offset: Option<f64>,
    /// Rendered only when asked, not as time passes ([`Renderer::set_stepped`]).
    stepped: bool,
    /// Nothing waits for the audio ([`Renderer::set_untimed`]).
    untimed: bool,
    /// Whether the audio is behind, from how long callbacks take.
    load: LoadWatch,
    /// Tests: the load each callback reports, in place of the time it really took
    /// (which depends on the machine running them).
    #[cfg(test)]
    test_load: f32,
    /// Tests render faster than real time: they set this to have callbacks come at the
    /// times they would in real time ([`Renderer::moment`]).
    #[cfg(test)]
    simulated_time: bool,
}

/// Deck `dk`'s beat clock for the block just rendered. `spb`: its seconds per beat
/// when it last moved, kept up here, so a tail keeps its timing while it's stopped.
fn deck_clock(dk: &Deck, spb: &mut f64, sr: f64) -> BeatClock {
    let bpm = dk.sync_bpm().unwrap_or(FALLBACK_BPM);
    let speed = dk.player.speed.abs();
    let moving = dk.track.is_some() && dk.playing() && speed > 0.05;
    if moving {
        *spb = 60.0 / (bpm * speed);
    }
    BeatClock {
        beat_end: dk.beat_at(dk.pos()),
        beats_per_frame: if moving { bpm * speed / 60.0 / sr } else { 0.0 },
        secs_per_beat: *spb,
    }
}

/// The decks in use: the first `live`.
fn slots(live: usize) -> impl Iterator<Item = usize> {
    0..live
}

/// A meter that jumps up to a block's peak and falls back slowly.
fn meter(level: f32, peak: f32, secs: f64) -> f32 {
    peak.max(level * (-secs / VU_FALL_SECS).exp() as f32)
}

impl Renderer {
    /// `decks`: how many decks are live (at most [`MAX_DECKS`]).
    pub(crate) fn new(ends: RendererEnds, sample_rate: u32, decks: usize) -> Self {
        let live = decks.min(MAX_DECKS);
        let sr = sample_rate as f64;
        let id = |i: usize| DeckId::new(i).expect("a deck");
        let mut r = Renderer {
            commands: ends.commands,
            garbage: ends.garbage,
            outbox: Outbox {
                tx: ends.events,
                stats: ends.stats.clone(),
            },
            snapshots: ends.snapshots,
            stats: ends.stats,
            out_tap: ends.tap,
            master_tap: ends.master_tap,
            callbacks: 0,
            last_block_frames: 0,
            decks: std::array::from_fn(|i| {
                let used = i < live;
                Deck::new(id(i), used.then_some((sample_rate, MAX_BLOCK)))
            }),
            channels: std::array::from_fn(|i| Channel::new(sr, XfSide::default_for(id(i)))),
            live,
            fx_decks: live,
            sync_leader: None,
            sample_rate: sr,
            deck_buf: std::array::from_fn(|_| vec![0.0; MAX_BLOCK * 2]),
            master: vec![0.0; MAX_BLOCK * 2],
            phones: vec![0.0; MAX_BLOCK * 2],
            preview_buf: vec![0.0; MAX_BLOCK * 2],
            routing: Routing::default(),
            phones_tap: None,
            preview: None,
            preview_player: Player::new(0.0, None, 0),
            preview_gain: 1.0,
            sampler: Sampler::new(sr),
            master_chain: MasterChain::new(sr),
            post: std::array::from_fn(|_| vec![0.0; MAX_BLOCK * 2]),
            cue: vec![0.0; MAX_BLOCK * 2],
            fx_cue: std::array::from_fn(|_| vec![0.0; MAX_BLOCK * 2]),
            fx_phones: vec![0.0; MAX_BLOCK * 2],
            xf_frames: vec![[0.0; 2]; MAX_BLOCK],
            fx: std::array::from_fn(|u| FxUnit::new(sr, FxUnitState::default_for(u))),
            fx_spb: [60.0 / FALLBACK_BPM; FX_UNITS],
            fx_free_beat: [0.0; FX_UNITS],
            fx_tap_beat: [0.0; FX_UNITS],
            pad_fx: std::array::from_fn(|i| (i < live).then(|| PadFxSlot::new(sr))),
            pad_spb: [60.0 / FALLBACK_BPM; MAX_DECKS],
            crossfader: 0.0,
            xf_curve: XfCurve::default(),
            xf_gain: [Smoothed::new(0.0); 2],
            head_gain: Smoothed::new(1.0),
            head_mix: Smoothed::new(0.5),
            master_cue: false,
            phones_cue_only: false,
            limiters: [Limiter::new(sr), Limiter::new(sr)],
            limiting: 0.0,
            vu_main: [0.0; 2],
            knob_ease: dsp::ease_per_sample(KNOB_SECS, sr),
            frames: 0,
            epoch: Instant::now(),
            clock_offset: None,
            stepped: false,
            untimed: false,
            load: LoadWatch::default(),
            #[cfg(test)]
            test_load: 0.0,
            #[cfg(test)]
            simulated_time: false,
        };
        r.set_crossfader(0.0);
        for g in &mut r.xf_gain {
            g.current = g.target;
        }
        r
    }

    /// Send the headphone bus to its own device from now on (`crate::phones_out`).
    pub(crate) fn tap_phones(&mut self, queue: rtrb::Producer<f32>, route: Arc<PhonesRoute>) {
        route.set(self.routing.phones);
        self.phones_tap = Some((queue, route));
    }

    /// Render into an interleaved device buffer with `channels` channels, routing the
    /// master and headphone buses as set by [`Command::SetRouting`].
    pub fn process(&mut self, out: &mut [f32], channels: usize) {
        let started = Instant::now();
        self.sync_clock(self.now(started));
        let channels = channels.max(1);
        let total = out.len() / channels;
        let mut done = 0;
        while done < total {
            let n = (total - done).min(MAX_BLOCK);
            self.render_block(n);
            if self.stats.recording.load(Relaxed) {
                self.copy_master(n);
            }
            let chunk = &mut out[done * channels..(done + n) * channels];
            let Routing { master, mut phones } = self.routing;
            if let Some((tap, _)) = &mut self.phones_tap {
                // On their own device: the bus goes over whole.
                phones = Out::Off;
                for s in &self.phones[..2 * n] {
                    if tap.push(*s).is_err() {
                        break;
                    }
                }
            }
            for (f, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                frame.fill(0.0);
                route(frame, master, self.master[2 * f], self.master[2 * f + 1]);
                route(frame, phones, self.phones[2 * f], self.phones[2 * f + 1]);
                if master != Out::Off && phones != Out::Off {
                    // Both buses may share channels (a laptop's only pair).
                    for s in frame.iter_mut() {
                        *s = s.clamp(-1.0, 1.0);
                    }
                }
            }
            if self.stats.tapping.load(Relaxed) {
                self.stats.tap_channels.store(channels as u64, Relaxed);
                match self.out_tap.write_chunk_uninit(chunk.len()) {
                    Ok(c) => {
                        c.fill_from_iter(chunk.iter().copied());
                    }
                    Err(_) => {
                        self.stats.tap_dropped.fetch_add(1, Relaxed);
                    }
                }
            }
            done += n;
            self.frames += n as u64;
        }
        self.callbacks += 1;
        self.last_block_frames = total as u32;
        self.publish();
        let elapsed = started.elapsed().as_nanos() as u64;
        let budget_ns = (total as f64 / self.sample_rate * 1e9) as u64;
        let s = &self.stats;
        s.max_callback_ns.fetch_max(elapsed, Relaxed);
        if elapsed * 10 > budget_ns * 8 {
            s.slow_callbacks.fetch_add(1, Relaxed);
        }
        let load = self.load_of(elapsed, budget_ns);
        let was = self.load.behind();
        let behind = self.load.callback(load, total as f64 / self.sample_rate);
        if behind != was {
            self.stats.behind.store(behind, Relaxed);
        }
    }

    /// The share of its time a callback used, for [`LoadWatch`]: nothing when no
    /// sound card is waiting for the audio.
    #[cfg(not(test))]
    fn load_of(&self, elapsed_ns: u64, budget_ns: u64) -> f32 {
        if self.untimed || self.stepped || budget_ns == 0 {
            0.0
        } else {
            (elapsed_ns as f64 / budget_ns as f64) as f32
        }
    }

    /// Tests say what the load is.
    #[cfg(test)]
    fn load_of(&self, _elapsed_ns: u64, _budget_ns: u64) -> f32 {
        let _ = self.untimed;
        self.test_load
    }

    /// The audio thread ran up against the real-time limit ([`crate::realtime`]):
    /// the audio is behind, without waiting to see the load. Called on the audio
    /// thread, before the callback's render.
    pub(crate) fn overran(&mut self) {
        self.load.overrun();
        self.stats.behind.store(self.load.behind(), Relaxed);
    }

    /// No sound card is waiting for the audio (the null output): how long a callback
    /// takes doesn't matter, and the audio is never behind.
    pub(crate) fn set_untimed(&mut self) {
        self.untimed = true;
    }

    /// The engine's clock now, seconds.
    fn clock(&self) -> f64 {
        self.frames as f64 / self.sample_rate
    }

    /// The moment a callback starts (`real`, unless a test is simulating time).
    fn now(&self, real: Instant) -> Instant {
        #[cfg(test)]
        if self.simulated_time {
            return self.moment(self.clock());
        }
        real
    }

    /// The moment the engine's clock reads `t` in simulated time (tests).
    #[cfg(test)]
    fn moment(&self, t: f64) -> Instant {
        self.epoch + std::time::Duration::from_secs_f64(t)
    }

    /// Line the clock up with real time at the start of a callback.
    fn sync_clock(&mut self, now: Instant) {
        let offset = self.clock() - now.duration_since(self.epoch).as_secs_f64();
        self.clock_offset = Some(match self.clock_offset {
            // Far out (the first callback, a stall): start again from here.
            Some(o) if (offset - o).abs() < 0.05 => o + (offset - o) * 0.02,
            _ => offset,
        });
    }

    /// Audio is rendered only when asked for, however much time passes between
    /// blocks: the engine's clock has nothing to do with the real one, so a hand's
    /// move counts as made when the block that hears of it starts.
    pub(crate) fn set_stepped(&mut self) {
        self.stepped = true;
    }

    /// Where moment `at` falls on the engine's clock.
    fn clock_at(&self, at: Instant) -> f64 {
        if self.stepped {
            return self.clock();
        }
        let secs = at.saturating_duration_since(self.epoch).as_secs_f64();
        secs + self.clock_offset.unwrap_or(0.0)
    }

    fn render_block(&mut self, n: usize) {
        for ring in 0..COMMAND_RINGS {
            while let Ok(cmd) = self.commands[ring].pop() {
                self.apply(cmd);
            }
        }
        self.update_speeds(n);

        let sr = self.sample_rate;
        let now = self.clock();
        let live = self.live;
        for d in slots(live) {
            let deck = &mut self.decks[d];
            let buf = &mut self.deck_buf[d][..n * 2];
            buf.fill(0.0);
            let (from, to) = deck.stem_ramp(n, sr);
            let Some(track) = &deck.track else {
                deck.player.idle();
                continue;
            };
            let unity = from.iter().chain(&to).all(|&g| g == 1.0);
            let mix = Mix {
                audio: &track.audio,
                stems: match &deck.stems {
                    Some(st) if !unity => Some(StemMix {
                        audio: st,
                        from,
                        to,
                    }),
                    _ => None,
                },
            };
            let generation = track.generation;
            let ended = deck.player.render(&mix, buf, sr, now);
            search_mute(&mut deck.search_quiet, &mut deck.search_gain, buf, sr);
            deck.slip_advance(n, sr);
            deck.slip_settle();
            if ended {
                deck.preview = Preview::None;
                self.outbox.send(EngineEvent::TrackEnded {
                    deck: deck.id,
                    generation,
                });
            }
        }

        // Channel chains: gain, EQ, filter. Their peaks, for the meters (read before
        // the faders, unless a pad effect is sounding: below).
        let secs = n as f64 / sr;
        let mut peaks = [0f32; MAX_DECKS];
        for d in slots(live) {
            peaks[d] = self.channels[d].process(&mut self.deck_buf[d][..n * 2]);
        }

        // Faders, crossfader and the cue bus. Prepare's player skips all three.
        let k = self.knob_ease;
        let any_pfl = self.channels[..live].iter().any(|c| c.pfl);
        for f in 0..n {
            self.xf_frames[f] = [
                self.xf_gain[0].next(k) as f32,
                self.xf_gain[1].next(k) as f32,
            ];
        }
        // A deck with an effect cued on it is heard in the headphones through the
        // effect, not as it is.
        let fx_cued = |d: usize| {
            self.fx.iter().any(|u| {
                let s = u.state();
                s.cue && s.target == FxTarget::Deck(DeckId::new(d).expect("a deck"))
            })
        };
        let fx_cued: [bool; MAX_DECKS] = std::array::from_fn(|d| d < live && fx_cued(d));
        let cue = &mut self.cue[..n * 2];
        cue.fill(0.0);
        for d in slots(live) {
            let (ch, buf) = (&mut self.channels[d], &self.deck_buf[d][..n * 2]);
            let post = &mut self.post[d][..n * 2];
            let to_cue = ch.pfl && !fx_cued[d];
            for f in 0..n {
                let v = ch.fader.next(k) as f32;
                let xf = self.xf_frames[f];
                let g = v
                    * v
                    * match ch.crossfader {
                        XfSide::Left => xf[0],
                        XfSide::Right => xf[1],
                        XfSide::Thru => 1.0,
                    };
                for c in 0..2 {
                    let s = buf[2 * f + c];
                    post[2 * f + c] = s * g;
                    if to_cue {
                        cue[2 * f + c] += s;
                    }
                }
            }
        }

        // The decks' pad effects, after the fader, so an echo or reverb rings on once
        // the fader is down (the headphone cue, before the fader, is without them).
        // While one sounds, the meter shows what it makes.
        for d in slots(live) {
            if let Some(slot) = &mut self.pad_fx[d] {
                let clock = deck_clock(&self.decks[d], &mut self.pad_spb[d], sr);
                let busy = slot.busy();
                let post = &mut self.post[d][..n * 2];
                slot.process(post, &clock);
                if busy {
                    peaks[d] = post.iter().fold(0.0, |m, s| m.max(s.abs()));
                }
            }
            let ch = &mut self.channels[d];
            ch.vu = meter(ch.vu, peaks[d], secs);
        }

        // Effect units on channels, after the fader so an echo rings on after it. With
        // FX CUE and the unit off, it runs on the channel before its fader, for the
        // headphones alone (a preview); on, it runs after the fader as ever, and the
        // headphones hear what the mix has.
        let clocks: [Option<BeatClock>; FX_UNITS] = std::array::from_fn(|u| self.fx_clock(u, n));
        let phones = &mut self.fx_phones[..n * 2];
        phones.fill(0.0);
        for (u, clock) in clocks.iter().enumerate() {
            let s = self.fx[u].state();
            let (FxTarget::Deck(id), Some(clock)) = (s.target, clock) else {
                continue;
            };
            let d = id.index();
            if d >= live {
                continue;
            }
            if s.cue && !s.enabled {
                let wet = &mut self.fx_cue[u][..n * 2];
                wet.copy_from_slice(&self.deck_buf[d][..n * 2]);
                self.fx[u].process(wet, clock);
                for (i, w) in wet.iter().enumerate() {
                    phones[i] += 0.8 * w;
                }
            } else if s.cue {
                let post = &mut self.post[d][..n * 2];
                self.fx[u].process(post, clock);
                for (i, w) in post.iter().enumerate() {
                    phones[i] += 0.8 * w;
                }
            } else {
                self.fx[u].process(&mut self.post[d][..n * 2], clock);
            }
        }

        // The master mix, then effects on it, then the headphones.
        for f in 0..n {
            let mut m = [0f32; 2];
            for d in slots(live) {
                m[0] += self.post[d][2 * f];
                m[1] += self.post[d][2 * f + 1];
            }
            self.master[2 * f] = 0.8 * m[0];
            self.master[2 * f + 1] = 0.8 * m[1];
        }
        // The sampler joins the mix here: under the master's effects and level, and
        // in the headphones wherever the master is.
        self.sampler.render(&mut self.master[..n * 2], n);
        for (u, clock) in clocks.iter().enumerate() {
            let s = self.fx[u].state();
            if let (FxTarget::Master, Some(clock)) = (s.target, clock) {
                if s.cue {
                    // On a copy, for the headphones; the mix has it only if it's on.
                    let wet = &mut self.fx_cue[u][..n * 2];
                    wet.copy_from_slice(&self.master[..n * 2]);
                    self.fx[u].process(wet, clock);
                    for (p, w) in self.fx_phones[..n * 2].iter_mut().zip(wet.iter()) {
                        *p += w;
                    }
                    if s.enabled {
                        self.master[..n * 2].copy_from_slice(wet);
                    }
                } else {
                    self.fx[u].process(&mut self.master[..n * 2], clock);
                }
            }
            if let Some(old) = self.fx[u].take_garbage() {
                self.trash(Garbage::Fx(old));
            }
        }
        let any_fx_cue = self.fx.iter().any(|u| u.state().cue);
        // The master through a cued effect takes the master's place on the cue side.
        let master_fx_cued = self
            .fx
            .iter()
            .any(|u| u.state().cue && u.state().target == FxTarget::Master);
        for f in 0..n {
            let head = self.head_gain.next(k) as f32;
            // As on a DJ mixer: the cue side is the cued channels, plus the master with
            // master cue on, all at full level; the head mix crossfades from it to the
            // master (constant power: -3 dB each in the middle). The master here is
            // before the master level. With nothing cued the headphones are silent.
            let mix = self.head_mix.next(k).clamp(0.0, 1.0);
            let angle = mix * std::f64::consts::FRAC_PI_2;
            let (to_cue, to_master) = (angle.cos() as f32, angle.sin() as f32);
            let cued = any_pfl || self.master_cue || any_fx_cue;
            for c in 0..2 {
                let m = self.master[2 * f + c];
                let mut cue = if any_pfl {
                    0.8 * self.cue[2 * f + c]
                } else {
                    0.0
                } + self.fx_phones[2 * f + c];
                let heard = if self.phones_cue_only {
                    cue
                } else {
                    if self.master_cue && !master_fx_cued {
                        cue += m;
                    }
                    if cued {
                        to_cue * cue + to_master * m
                    } else {
                        0.0
                    }
                };
                self.phones[2 * f + c] = head * heard;
            }
        }

        // The preview player plays at its own pace on the headphone bus, or on the main
        // mix (under its level) when the headphones go nowhere.
        if let Some(audio) = self.preview.as_deref() {
            let buf = &mut self.preview_buf[..n * 2];
            buf.fill(0.0);
            self.preview_player.render(&Mix::plain(audio), buf, sr, now);
            let (bus, g) = match self.routing.phones {
                Out::Off => (&mut self.master, 0.8 * self.preview_gain),
                _ => (
                    &mut self.phones,
                    0.8 * self.head_gain.current as f32 * self.preview_gain,
                ),
            };
            for (o, s) in bus.iter_mut().zip(buf.iter()) {
                *o += g * s;
            }
        }

        // Master level and balance, metered before the limiter so over 0 dB shows when
        // it's working.
        let master = &mut self.master[..n * 2];
        self.master_chain.process(master);
        let mut peaks = [0f32; 2];
        for frame in master.as_chunks::<2>().0 {
            peaks[0] = peaks[0].max(frame[0].abs());
            peaks[1] = peaks[1].max(frame[1].abs());
        }
        for (v, p) in self.vu_main.iter_mut().zip(peaks) {
            *v = meter(*v, p, secs);
        }
        let lowest = self.limiters[0].process(master);
        self.limiting = -20.0 * (lowest as f64).log10();

        // The headphones get their own limiter, after the preview is mixed in.
        self.limiters[1].process(&mut self.phones[..n * 2]);
    }

    /// Copy the block's master bus (`n` frames) to the master tap, or count it dropped
    /// if there's no room for all of it (a recording gets whole blocks or none).
    fn copy_master(&mut self, n: usize) {
        match self.master_tap.write_chunk_uninit(2 * n) {
            Ok(c) => {
                c.fill_from_iter(self.master[..2 * n].iter().copied());
            }
            Err(_) => {
                self.stats.record_dropped.fetch_add(n as u64, Relaxed);
            }
        }
    }

    /// The deck effects on the master mix follow: the sync leader if it's playing, else
    /// the first playing deck, else the first loaded one.
    fn master_deck(&self) -> Option<usize> {
        let loaded = |d: &usize| self.decks[*d].track.is_some();
        let playing = |d: &usize| loaded(d) && self.decks[*d].playing();
        self.sync_leader
            .map(|l| l.index())
            .filter(|d| *d < self.live && playing(d))
            .or_else(|| (0..self.live).find(playing))
            .or_else(|| (0..self.live).find(loaded))
    }

    /// Effect unit `u`'s beat clock for this block (just rendered, `n` frames), or
    /// `None` when its target isn't a live deck.
    fn fx_clock(&mut self, u: usize, n: usize) -> Option<BeatClock> {
        let sr = self.sample_rate;
        let deck = match self.fx[u].state().target {
            FxTarget::Deck(id) if self.fx_target_ok(FxTarget::Deck(id)) => Some(id.index()),
            FxTarget::Deck(_) => return None,
            FxTarget::Master => self.master_deck(),
        };
        // Tapped: a steady clock at the tapped tempo, its beats counted from the tap.
        if let Some(bpm) = self.fx[u].state().tap_bpm {
            let clock = BeatClock::steady(bpm, self.fx_tap_beat[u], sr);
            self.fx_tap_beat[u] = (clock.beat_end + n as f64 * clock.beats_per_frame) % 64.0;
            self.fx_spb[u] = clock.secs_per_beat;
            return Some(clock);
        }
        let Some(d) = deck.filter(|d| self.decks[*d].track.is_some()) else {
            // Nothing to follow: a steady fallback tempo.
            let clock = BeatClock::steady(FALLBACK_BPM, self.fx_free_beat[u], sr);
            self.fx_free_beat[u] = (clock.beat_end + n as f64 * clock.beats_per_frame) % 64.0;
            self.fx_spb[u] = clock.secs_per_beat;
            return Some(clock);
        };
        Some(deck_clock(&self.decks[d], &mut self.fx_spb[u], sr))
    }

    /// The deck `d` follows when synced: the app's chosen leader, or else the best
    /// loaded deck (one playing without sync, then one stopped without sync, then
    /// a playing synced one). `None` for the chosen leader itself.
    fn leader_for(&self, d: usize) -> Option<usize> {
        let ok = |l: usize| l != d && l < self.live && self.decks[l].track.is_some();
        if let Some(l) = self.sync_leader.map(DeckId::index) {
            if l == d {
                return None;
            }
            if ok(l) {
                return Some(l);
            }
        }
        (0..self.live).filter(|&l| ok(l)).min_by_key(|&l| {
            let dk = &self.decks[l];
            let rank = match (dk.playing(), dk.sync) {
                (true, false) => 0,
                (false, false) => 1,
                (true, true) => 2,
                (false, true) => 3,
            };
            (rank, l)
        })
    }

    /// Synced decks follow their leader's tempo and beat phase, block by block, so
    /// they keep up when the leader's tempo drifts. Both are smoothed: the tempo is
    /// averaged over many beats and eased in, and small phase errors are ignored, so
    /// the follower (and its BPM readout) stays steady when the grids wobble a little.
    ///
    /// A paused follower matches the leader's tempo (so its readout and waveform zoom
    /// are right when it starts) but doesn't correct phase: it isn't moving, so the
    /// error would just sweep round with every one of the leader's beats.
    fn update_speeds(&mut self, n: usize) {
        let fade = (-(n as f64 / self.sample_rate) / BEND_SECS).exp();
        for d in slots(self.live) {
            let dk = &mut self.decks[d];
            dk.bend *= fade;
            if dk.bend.abs() < 1e-4 {
                dk.bend = 0.0;
            }
            dk.player.speed = dk.base_speed();
            dk.tempo = 1.0 + dk.rate;
        }
        let secs = n as f64 / self.sample_rate;
        let ease = |tau: f64| 1.0 - (-secs / tau).exp();
        for d in 0..self.live {
            let leader = if self.decks[d].sync {
                self.leader_for(d)
            } else {
                None
            };
            self.decks[d].following = leader.and_then(DeckId::new);
            let Some(o) = leader else {
                self.decks[d].sync_ratio = 0.0;
                self.decks[d].sync_correction = 0.0;
                continue;
            };
            let (me, other) = (&self.decks[d], &self.decks[o]);
            let (Some(my_bpm), Some(leader_bpm)) = (me.sync_bpm(), other.sync_bpm()) else {
                continue;
            };
            // The leader's own sync correction is left out, so two synced decks don't
            // chase each other's corrections; so is its nudge and jog-wheel bend, so
            // nudging one deck leaves the others' speed (and waveform zoom) alone.
            let leader_speed =
                other.player.speed / ((1.0 + other.sync_correction) * other.bent().max(1e-9));
            let target = leader_bpm * leader_speed / my_bpm;
            // The readout shows the leader's readout: both tracks' one tempo, not the
            // local tempo the speed follows (they are the same for straight grids).
            let shown = match (&me.grid, &other.grid) {
                (Some(m), Some(l)) => l.mean_bpm() * (1.0 + other.rate) / m.mean_bpm(),
                _ => target,
            };
            let wanted = if me.playing() && other.playing() {
                let err = phase_error(other.beat_at(other.pos()), me.beat_at(me.pos()));
                if err.abs() < SYNC_DEADBAND {
                    0.0
                } else {
                    (err * 0.1).clamp(-0.02, 0.02)
                }
            } else {
                0.0
            };
            let me = &mut self.decks[d];
            let playing = me.playing();
            me.sync_ratio = if me.sync_ratio == 0.0 || !playing {
                target
            } else {
                me.sync_ratio + (target - me.sync_ratio) * ease(SYNC_TEMPO_SECS)
            };
            me.sync_correction = if playing {
                me.sync_correction + (wanted - me.sync_correction) * ease(SYNC_PHASE_SECS)
            } else {
                0.0
            };
            me.player.speed = me.sync_ratio * (1.0 + me.sync_correction) * me.bent();
            me.tempo = me.sync_ratio;
            me.rate = shown - 1.0;
            me.check_pickup();
        }
    }

    /// Jump deck `d` to the nearest position whose beat phase matches its leader.
    fn snap_phase(&mut self, d: usize) {
        let Some(o) = self.leader_for(d) else { return };
        let other = &self.decks[o];
        if self.decks[d].grid.is_none() {
            return;
        }
        let err = phase_error(
            other.beat_at(other.pos()),
            self.decks[d].beat_at(self.decks[d].pos()),
        );
        let me = &mut self.decks[d];
        let beat = me.beat_at(me.pos()) + err;
        let target = me.time_at(beat);
        me.jump(target, JumpReason::Sync);
    }

    fn trash(&mut self, g: Garbage) {
        if let Err(rtrb::PushError::Full(g)) = self.garbage.push(g) {
            // Leaking is better than freeing on the audio thread.
            std::mem::forget(g);
        }
    }

    fn trash_load(&mut self, old: (Option<Arc<LoadedTrack>>, Option<Arc<Beatgrid>>)) {
        if let Some(t) = old.0 {
            self.trash(Garbage::Track(t));
        }
        if let Some(g) = old.1 {
            self.trash(Garbage::Grid(g));
        }
    }

    /// The slot behind `id`, if it's in use.
    fn live(&self, id: DeckId) -> Option<usize> {
        (id.index() < self.live).then_some(id.index())
    }

    fn load(&mut self, d: usize, track: Arc<LoadedTrack>) {
        let generation = track.generation;
        self.channels[d].set_auto_gain(track.auto_gain);
        let old = self.decks[d].load(track);
        self.trash_load(old);
        if let Some(st) = self.decks[d].stems.take() {
            self.trash(Garbage::Stems(st));
        }
        self.outbox.send(EngineEvent::Loaded {
            deck: self.decks[d].id,
            generation,
        });
    }

    /// See [`Command::InstantDouble`]. Done between blocks, so both decks render the
    /// next block from the same place at the same speed.
    fn instant_double(&mut self, f: usize, t: usize, generation: u64) {
        let same = match (&self.decks[f].track, &self.decks[t].track) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a.audio, &b.audio),
            _ => false,
        };
        if f == t || !same || self.decks[t].generation() != generation {
            return;
        }
        let src = &self.decks[f];
        let (pos, playing, rate, range) = (src.pos(), src.playing(), src.rate, src.range);
        let (keylock, key_shift) = (src.player.keylock, src.player.key_shift);
        let loop_ = src.player.transport.loop_;
        let stems = src.stems.clone();
        // Each deck's key-lock shifter has a state of its own, which can't be copied:
        // both start afresh here instead, so they stay sample for sample alike. (Out
        // of step by a few milliseconds, the two copies would sound like a flanger.)
        // (The double takes the original's place in the shifters' cycle for this: the
        // decks' are staggered otherwise.)
        self.decks[f].player.restart_keylock();
        let (from, to) = if f < t {
            let (a, b) = self.decks.split_at_mut(t);
            (&a[f], &mut b[0])
        } else {
            let (a, b) = self.decks.split_at_mut(f);
            (&b[0], &mut a[t])
        };
        to.player.restart_keylock_with(&from.player);
        let dk = &mut self.decks[t];
        dk.range = range;
        dk.rate = rate;
        dk.check_pickup();
        dk.player.keylock = keylock;
        dk.set_key_shift(key_shift);
        dk.jump(pos, JumpReason::Seek);
        *dk.loop_() = loop_;
        dk.preview = Preview::None;
        dk.player.transport.playing = playing;
        if let Some(old) = std::mem::replace(&mut dk.stems, stems) {
            self.trash(Garbage::Stems(old));
        }
    }

    fn apply(&mut self, cmd: Command) {
        match cmd {
            Command::Deck(id, c) => self.deck_cmd(id, c),
            Command::Param(p, v) => self.set_param(p, v),
            Command::Load { deck, track } => match self.live(deck) {
                Some(d) => self.load(d, track),
                None => self.trash(Garbage::Track(track)),
            },
            Command::SetGrid {
                deck,
                generation,
                grid,
            } => {
                let old = match self.live(deck) {
                    Some(d) if self.decks[d].generation() == generation => {
                        std::mem::replace(&mut self.decks[d].grid, grid)
                    }
                    // Stale or for no deck: the new grid is the garbage.
                    _ => grid,
                };
                if let Some(g) = old {
                    self.trash(Garbage::Grid(g));
                }
            }
            Command::SetStems {
                deck,
                generation,
                stems,
            } => {
                let old = match self.live(deck) {
                    Some(d) if self.decks[d].generation() == generation => {
                        std::mem::replace(&mut self.decks[d].stems, stems)
                    }
                    _ => stems,
                };
                if let Some(st) = old {
                    self.trash(Garbage::Stems(st));
                }
            }
            Command::InitialCue {
                deck,
                generation,
                at,
            } => {
                if let Some(d) = self.live(deck)
                    && self.decks[d].generation() == generation
                {
                    self.decks[d].initial_cue(at, &mut self.outbox);
                }
            }
            Command::InstantDouble {
                from,
                to,
                generation,
            } => {
                if let (Some(f), Some(t)) = (self.live(from), self.live(to)) {
                    self.instant_double(f, t, generation);
                }
            }
            Command::SetSyncLeader(l) => {
                self.sync_leader = l.filter(|l| l.index() < self.live);
            }
            Command::MasterCue(set) => self.master_cue = set.apply(self.master_cue),
            Command::PhonesCueOnly(on) => self.phones_cue_only = on,
            Command::SetXfCurve(c) => {
                self.xf_curve = c;
                self.set_crossfader(self.crossfader);
            }
            Command::SetHotcueMode(m) => {
                for d in &mut self.decks {
                    d.hotcue_mode = m;
                }
            }
            Command::SetFxDecks(n) => {
                self.fx_decks = n.clamp(1, self.live);
                for u in 0..self.fx.len() {
                    if self.fx_target_ok(self.fx[u].state().target) {
                        continue;
                    }
                    let default = FxUnitState::default_for(u).target;
                    let to = if self.fx_target_ok(default) {
                        default
                    } else {
                        FxTarget::Master
                    };
                    self.fx[u].apply(FxCmd::Target(to));
                }
            }
            Command::SetRouting(r) => {
                self.routing = r;
                if let Some((_, route)) = &self.phones_tap {
                    route.set(r.phones);
                }
            }
            Command::Preview(p) => self.preview_cmd(p),
            Command::Fx { unit, cmd } => self.fx_cmd(unit, cmd),
            Command::FxProgram { unit, program } => match self.fx.get_mut(unit) {
                Some(u) => {
                    if let Some(old) = u.load(program) {
                        self.trash(Garbage::Fx(old));
                    }
                }
                None => self.trash(Garbage::Fx(program)),
            },
            Command::Sampler(cmd) => {
                if let Some(old) = self.sampler.apply(cmd) {
                    self.trash(Garbage::Audio(old));
                }
            }
            Command::Restore(st) => self.restore(st),
        }
    }

    fn deck_cmd(&mut self, id: DeckId, cmd: DeckCmd) {
        let Some(d) = self.live(id) else { return };
        match cmd {
            DeckCmd::Play(set) => {
                let dk = &mut self.decks[d];
                if dk.track.is_none() {
                    return;
                }
                dk.preview = Preview::None;
                let was = dk.playing();
                let on = set.apply(was);
                // Paused with slip on: the track plays on underneath until play.
                if !on && was && dk.slip {
                    dk.slip_begin();
                    dk.slip_paused = true;
                }
                if on {
                    dk.slip_paused = false;
                }
                dk.player.transport.playing = on;
                if on {
                    dk.untouched = false;
                }
                if on && !was && dk.sync {
                    self.snap_phase(d);
                }
            }
            DeckCmd::Sync(set) => {
                // Prepare's player doesn't sync.
                let on = set.apply(self.decks[d].sync);
                self.decks[d].sync = on;
                // Line the beats up now if both are playing; the tempo follows in
                // `update_speeds` (only a loaded track is needed for that).
                let leader_playing = self.leader_for(d).is_some_and(|l| self.decks[l].playing());
                if on && self.decks[d].playing() && leader_playing {
                    self.snap_phase(d);
                }
            }
            DeckCmd::Pfl(set) => {
                let ch = &mut self.channels[d];
                ch.pfl = set.apply(ch.pfl);
            }
            DeckCmd::Crossfader(side) => self.channels[d].crossfader = side,
            DeckCmd::Vinyl(set) => {
                let now = self.clock();
                let dk = &mut self.decks[d];
                dk.vinyl = set.apply(dk.vinyl);
                if !dk.vinyl && dk.player.scratch.held() {
                    dk.player.hand(false, now);
                }
            }
            DeckCmd::Hand(on) => {
                let now = self.clock();
                let dk = &mut self.decks[d];
                // Out of vinyl mode a touch does nothing; letting go always counts.
                if dk.track.is_some() && (dk.vinyl || !on) {
                    dk.untouched = false;
                    dk.preview = Preview::None;
                    if on {
                        dk.slip_begin();
                    }
                    dk.player.hand(on, now);
                }
            }
            DeckCmd::HandMove { by, at } => {
                let now = self.clock();
                let at = self.clock_at(at).min(now);
                let dk = &mut self.decks[d];
                if dk.player.scratch.held() {
                    dk.player.scratch.moved(by, at, now);
                } else {
                    dk.bend(by, at, now);
                }
            }
            DeckCmd::Bend { by, at } => {
                let now = self.clock();
                let at = self.clock_at(at).min(now);
                self.decks[d].bend(by, at, now);
            }
            DeckCmd::PadFx(fx) => {
                if let Some(slot) = &mut self.pad_fx[d] {
                    slot.set(fx);
                }
            }
            other => self.decks[d].apply(other, &mut self.outbox),
        }
        self.decks[d].slip_settle();
    }

    fn set_crossfader(&mut self, v: f64) {
        self.crossfader = v.clamp(-1.0, 1.0);
        for (side, g) in self.xf_gain.iter_mut().enumerate() {
            g.target = xf_gain(self.xf_curve, self.crossfader, side);
        }
    }

    fn set_param(&mut self, p: ParamId, v: f64) {
        match p {
            ParamId::Channel(id, cp) => {
                if let Some(d) = self.live(id) {
                    self.channels[d].set(cp, v);
                }
            }
            ParamId::Master(mp) => {
                if self.master_chain.set(mp, v) {
                    return;
                }
                match mp {
                    MasterParam::Crossfader => self.set_crossfader(v),
                    MasterParam::HeadGain => self.head_gain.target = v.clamp(0.0, 1.0),
                    MasterParam::HeadMix => self.head_mix.target = v.clamp(0.0, 1.0),
                    MasterParam::MasterCue => self.master_cue = v > 0.5,
                    MasterParam::Gain | MasterParam::Balance => {}
                }
            }
        }
    }

    /// Whether an effect can go on `t`: the master mix, or one of the first
    /// [`Self::fx_decks`] decks (not Prepare's player).
    fn fx_target_ok(&self, t: FxTarget) -> bool {
        match t {
            FxTarget::Deck(id) => id.index() < self.fx_decks,
            FxTarget::Master => true,
        }
    }

    fn fx_cmd(&mut self, unit: usize, cmd: FxCmd) {
        if let FxCmd::Target(t) = cmd
            && !self.fx_target_ok(t)
        {
            return;
        }
        let fx_decks = self.fx_decks;
        if let Some(fx) = self.fx.get_mut(unit) {
            match cmd {
                FxCmd::NextTarget => {
                    let next = fx.state().target.next(fx_decks);
                    fx.apply(FxCmd::Target(next));
                }
                FxCmd::TapBpm(_) => {
                    // The tap is a beat.
                    self.fx_tap_beat[unit] = 0.0;
                    fx.apply(cmd);
                }
                cmd => fx.apply(cmd),
            }
        }
    }

    fn preview_cmd(&mut self, p: PreviewCmd) {
        let t = &mut self.preview_player.transport;
        match p {
            PreviewCmd::Start { audio, start, gain } => {
                self.preview_gain = gain.clamp(0.05, 8.0) as f32;
                t.set_duration(audio.duration());
                t.jump(start, JumpReason::Seek);
                t.playing = true;
                if let Some(old) = self.preview.replace(audio) {
                    self.trash(Garbage::Audio(old));
                }
            }
            PreviewCmd::Stop => {
                t.playing = false;
                if let Some(old) = self.preview.take() {
                    self.trash(Garbage::Audio(old));
                }
            }
            PreviewCmd::Play(set) => {
                if self.preview.is_some() {
                    let on = set.apply(t.playing);
                    // Resuming at the very end starts again.
                    if on && t.pos() >= t.duration() {
                        t.jump(0.0, JumpReason::Seek);
                    }
                    t.playing = on;
                }
            }
            PreviewCmd::Seek(at) => {
                if self.preview.is_some() {
                    t.jump(at, JumpReason::Seek);
                }
            }
        }
    }

    fn restore(&mut self, mut st: Box<EngineState>) {
        for id in DeckId::first(MAX_DECKS) {
            let Some(track) = st.deck_mut(id).track.take() else {
                continue;
            };
            match self.live(id) {
                Some(d) => self.load(d, track),
                None => self.trash(Garbage::Track(track)),
            }
        }
        for id in DeckId::first(self.live) {
            let (d, ds) = (id.index(), st.deck_mut(id));
            self.decks[d].restore(ds);
            self.channels[d].restore(&ds.channel);
            // A pad held across a restore is let go.
            if let Some(slot) = &mut self.pad_fx[d] {
                slot.set(None);
            }
        }
        let m = st.mixer;
        self.set_crossfader(m.crossfader);
        self.master_chain.set(MasterParam::Gain, m.master_gain);
        self.master_chain.set(MasterParam::Balance, m.balance);
        self.set_param(ParamId::Master(MasterParam::HeadGain), m.head_gain);
        self.set_param(ParamId::Master(MasterParam::HeadMix), m.head_mix);
        self.master_cue = m.master_cue;
        for (u, s) in m.fx.into_iter().enumerate() {
            let target_ok = self.fx_target_ok(s.target);
            self.fx[u].set(if target_ok {
                s
            } else {
                FxUnitState {
                    target: FxTarget::Master,
                    ..s
                }
            });
        }
        self.apply(Command::SetSyncLeader(st.sync_leader));
        self.apply(Command::SetHotcueMode(st.hotcue_mode));
        self.apply(Command::SetXfCurve(st.xf_curve));
        for slot in SampleSlot::all() {
            if let Some(old) = self.sampler.restore(slot, &mut st.sampler[slot.index()]) {
                self.trash(Garbage::Audio(old));
            }
        }
        // Its tracks are out; the box itself is freed elsewhere.
        self.trash(Garbage::State(st));
    }

    fn publish(&mut self) {
        let mut decks = [DeckSnap::default(); MAX_DECKS];
        for d in slots(self.live) {
            let dk = &mut self.decks[d];
            decks[d] = dk.snapshot(&self.channels[d]);
            decks[d].pad_fx = self.pad_fx[d].as_ref().and_then(PadFxSlot::held);
            let playing = dk.playing();
            if playing != dk.was_playing {
                dk.was_playing = playing;
                let (deck, generation) = (dk.id, dk.generation());
                self.outbox.send(if playing {
                    EngineEvent::Started { deck, generation }
                } else {
                    EngineEvent::Stopped { deck, generation }
                });
            }
        }
        let pt = &self.preview_player.transport;
        let snap = EngineSnapshot {
            decks,
            decks_live: self.live,
            mixer: MixerSnap {
                crossfader: self.crossfader,
                master_gain: self.master_chain.get(MasterParam::Gain),
                balance: self.master_chain.get(MasterParam::Balance),
                head_gain: self.head_gain.target,
                head_mix: self.head_mix.target,
                master_cue: self.master_cue,
                vu_main: self.vu_main.map(|v| v as f64),
                limiting: self.limiting,
                sync_leader: self.sync_leader,
                fx: self.fx.each_ref().map(|u| u.state()),
                fx_busy: self.fx.each_ref().map(|u| u.busy()),
            },
            preview: PreviewSnap {
                playing: self.preview.is_some() && pt.playing,
                position: pt.pos(),
                duration: self.preview.as_ref().map_or(0.0, |a| a.duration()),
            },
            sampler: self.sampler.snapshot(),
            sample_rate: self.sample_rate as u32,
            last_block_frames: self.last_block_frames,
            callbacks: self.callbacks,
        };
        self.snapshots.write(snap);
    }
}

/// Beat-phase difference `leader - follower`, wrapped to -0.5..0.5 beats.
fn phase_error(leader_beat: f64, follower_beat: f64) -> f64 {
    let e = leader_beat.rem_euclid(1.0) - follower_beat.rem_euclid(1.0);
    e - e.round()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{CueSet, EQ_HIGH, EQ_LOW, EQ_MID, Set};
    use crate::demo::{DemoSpec, generate};

    const SR: u32 = 44_100;

    fn id(d: usize) -> DeckId {
        DeckId::new(d).unwrap()
    }

    fn track(audio: TrackAudio, grid: Option<Arc<Beatgrid>>, generation: u64) -> Arc<LoadedTrack> {
        Arc::new(LoadedTrack {
            track_id: generation as i64 * 10,
            generation,
            audio: Arc::new(audio),
            grid,
            cues: CueSet::default(),
            auto_gain: 1.0,
        })
    }

    fn demo(bpm0: f64, bpm1: f64, seconds: f64, seed: u64) -> (TrackAudio, Beatgrid) {
        generate(
            &DemoSpec {
                start_bpm: bpm0,
                end_bpm: bpm1,
                key: "8A".into(),
                seconds,
                seed,
            },
            SR,
        )
    }

    struct Rig {
        tx: rtrb::Producer<Command>,
        spare: Vec<rtrb::Producer<Command>>,
        events: rtrb::Consumer<EngineEvent>,
        garbage: rtrb::Consumer<Garbage>,
        monitor: Monitor,
        r: Renderer,
        out: Vec<f32>,
    }

    impl Rig {
        fn new() -> Self {
            Rig::with_decks(2)
        }
        fn with_decks(n: usize) -> Self {
            let (app, ends) = wire();
            Rig {
                tx: app.commands,
                spare: app.spare,
                events: app.events,
                garbage: app.garbage,
                monitor: app.monitor,
                r: Renderer::new(ends, SR, n),
                out: vec![0.0; 256 * 4],
            }
        }
        fn send(&mut self, c: Command) {
            assert!(self.tx.push(c).is_ok());
        }
        fn deck(&mut self, d: usize, c: DeckCmd) {
            self.send(Command::Deck(id(d), c));
        }
        fn param(&mut self, p: ParamId, v: f64) {
            self.send(Command::Param(p, v));
        }
        fn master(&mut self, p: MasterParam, v: f64) {
            self.param(ParamId::Master(p), v);
        }
        fn channel(&mut self, d: usize, p: ChannelParam, v: f64) {
            self.param(ParamId::Channel(id(d), p), v);
        }
        fn load(&mut self, deck: usize, bpm0: f64, bpm1: f64) -> Arc<Beatgrid> {
            let (audio, grid) = demo(bpm0, bpm1, 60.0, 3);
            let grid = Arc::new(grid);
            self.send(Command::Load {
                deck: id(deck),
                track: track(audio, Some(grid.clone()), 1),
            });
            grid
        }
        fn run(&mut self, seconds: f64) {
            let blocks = (seconds * SR as f64 / 256.0) as usize;
            for _ in 0..blocks.max(1) {
                self.r.process(&mut self.out, 4);
            }
        }
        fn snap(&self) -> EngineSnapshot {
            self.monitor.snapshot()
        }
        fn pos(&self, d: usize) -> f64 {
            self.snap().decks[d].position
        }
        fn events(&mut self) -> Vec<EngineEvent> {
            std::iter::from_fn(|| self.events.pop().ok()).collect()
        }
    }

    /// Load a made-up track (stereo, `secs` long, sample `f(t)` at time t) without a grid.
    fn load_fn(rig: &mut Rig, deck: usize, secs: f64, f: impl Fn(f64) -> f32) {
        let n = (secs * SR as f64) as usize;
        let samples = (0..n)
            .flat_map(|i| {
                let v = f(i as f64 / SR as f64);
                [v, v]
            })
            .collect();
        let audio = TrackAudio {
            samples,
            sample_rate: SR,
        };
        rig.send(Command::Load {
            deck: id(deck),
            track: track(audio, None, 1),
        });
    }

    fn peak(v: &[f32]) -> f32 {
        v.iter().fold(0f32, |m, s| m.max(s.abs()))
    }

    /// A playing deck A of steady tone at full fader, with effect unit 1 (on deck A)
    /// set to `kind`.
    fn fx_rig(effect: &str) -> Rig {
        use crate::fx::FxCmd;
        let mut rig = Rig::new();
        // Deck 1 at full level with the crossfader in the middle, so the tone's level
        // is the master's.
        rig.send(Command::SetXfCurve(XfCurve::Sharp));
        load_fn(&mut rig, 0, 30.0, |t| {
            (t * 440.0 * std::f64::consts::TAU).sin() as f32 * 0.5
        });
        rig.channel(0, ChannelParam::Volume, 1.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        let patch = crate::fx::factory::get(effect).unwrap();
        let id = crate::fx::factory::program_id(&crate::fx::factory::key(effect));
        let program = crate::fx::Program::new(&patch, SR as f64, &Default::default(), id, 1.0);
        rig.send(Command::FxProgram {
            unit: 0,
            program: Box::new(program.unwrap()),
        });
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Beats(1.0),
        });
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Level(1.0),
        });
        rig
    }

    /// Tapped, a unit runs on the tapped tempo, its beat starting at the tap, whatever
    /// the deck's tempo; AUTO goes back to the deck's.
    #[test]
    fn a_tapped_tempo_replaces_the_decks() {
        use crate::fx::FxCmd;
        let mut rig = fx_rig("trans");
        rig.run(0.5);
        let spb = |rig: &mut Rig| rig.r.fx_clock(0, 256).unwrap().secs_per_beat;
        // The test track has no grid: the deck runs at the fallback tempo.
        assert!((spb(&mut rig) - 60.0 / crate::fx::FALLBACK_BPM).abs() < 1e-9);
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::TapBpm(90.0),
        });
        rig.run(0.01);
        assert_eq!(rig.snap().mixer.fx[0].tap_bpm, Some(90.0));
        let clock = rig.r.fx_clock(0, 256).unwrap();
        assert!((clock.secs_per_beat - 60.0 / 90.0).abs() < 1e-9);
        // About 10 ms after the tap: just past a beat.
        assert!(clock.beat_end > 0.0 && clock.beat_end < 0.05, "{clock:?}");
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::TempoAuto,
        });
        rig.run(0.01);
        assert_eq!(rig.snap().mixer.fx[0].tap_bpm, None);
        assert!((spb(&mut rig) - 60.0 / crate::fx::FALLBACK_BPM).abs() < 1e-9);
    }

    #[test]
    fn an_echo_rings_on_after_the_fader_comes_down() {
        use crate::fx::FxCmd;
        // Without the echo, the fader down is silence.
        let mut rig = fx_rig("echo");
        rig.run(1.0);
        rig.channel(0, ChannelParam::Volume, 0.0);
        rig.run(0.05);
        assert!(peak(&record(&mut rig, 0.3)) < 1e-4);

        // With it on, the repeats go on.
        let mut rig = fx_rig("echo");
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Enabled(Set::On),
        });
        rig.run(1.0);
        rig.channel(0, ChannelParam::Volume, 0.0);
        rig.run(0.05);
        assert!(peak(&record(&mut rig, 0.3)) > 0.05);
        assert!(rig.snap().mixer.fx_busy[0]);
        assert!(rig.snap().mixer.fx[0].enabled);
    }

    /// A pad effect is on while its pad is held, on its own deck: a brake takes the
    /// sound to a stop while the track plays on underneath, and it's back when the pad
    /// is let go.
    #[test]
    fn a_pad_effect_is_on_while_its_pad_is_held() {
        use crate::pad_fx::{PadFx, PadFxKind};
        let mut rig = fx_rig("echo");
        rig.run(0.5);
        assert_eq!(rig.snap().decks[0].pad_fx, None);
        // One beat, at the fallback 120 BPM: stopped half a second on.
        let brake = PadFx::new(PadFxKind::Brake, 1.0);
        rig.deck(0, DeckCmd::PadFx(Some(brake)));
        rig.deck(1, DeckCmd::PadFx(None));
        let before = rig.pos(0);
        rig.run(0.6);
        assert_eq!(rig.snap().decks[0].pad_fx, Some(brake));
        assert_eq!(rig.snap().decks[1].pad_fx, None);
        assert!(peak(&record(&mut rig, 0.2)) < 1e-4, "braked to silence");
        assert!(rig.pos(0) - before > 0.7, "the track played on");
        // The tone peaks at 0.5; the meter has been falling since the sound stopped.
        assert!(rig.snap().decks[0].vu < 0.25, "the meter shows the effect");
        assert!(
            !rig.snap().mixer.fx[0].enabled,
            "the effect unit is its own"
        );
        rig.deck(0, DeckCmd::PadFx(None));
        rig.run(0.1);
        assert_eq!(rig.snap().decks[0].pad_fx, None);
        assert!(
            peak(&record(&mut rig, 0.2)) > 0.3,
            "let go: the track again"
        );
    }

    /// A pad echo rings on after the pad is let go, even with the deck stopped, and
    /// after the fader comes down: the slot is after the fader (an echo out).
    #[test]
    fn a_pad_echo_rings_out_after_the_fader() {
        use crate::pad_fx::{PadFx, PadFxKind};
        let mut rig = fx_rig("echo");
        rig.deck(0, DeckCmd::PadFx(Some(PadFx::new(PadFxKind::Echo, 0.5))));
        rig.run(1.0);
        rig.deck(0, DeckCmd::PadFx(None));
        rig.deck(0, DeckCmd::Play(Set::Off));
        rig.run(0.05);
        assert!(peak(&record(&mut rig, 0.3)) > 0.05, "the tail");
        rig.channel(0, ChannelParam::Volume, 0.0);
        rig.run(0.05);
        assert!(
            peak(&record(&mut rig, 0.2)) > 0.02,
            "the fader is before it"
        );
        // Given long enough the tail is over; a deck that isn't live takes no pad.
        rig.run(12.0);
        assert!(!rig.r.pad_fx[0].as_ref().unwrap().busy());
        assert!(rig.r.pad_fx.iter().filter(|s| s.is_some()).count() == rig.r.live);
    }

    /// An effect cued to the headphones and on rings on after the fader too, in the
    /// mix and the headphones alike.
    #[test]
    fn a_cued_echo_that_is_on_rings_on_after_the_fader() {
        use crate::fx::FxCmd;
        let mut rig = fx_rig("echo");
        for cmd in [FxCmd::Enabled(Set::On), FxCmd::Cue(Set::On)] {
            rig.send(Command::Fx { unit: 0, cmd });
        }
        rig.run(1.0);
        rig.channel(0, ChannelParam::Volume, 0.0);
        rig.run(0.05);
        assert!(peak(&record(&mut rig, 0.3)) > 0.05, "the mix has the tail");
    }

    /// With two decks shown, an effect goes on A, B or the master mix only, and a unit on
    /// a hidden deck goes back to its own.
    #[test]
    fn effects_go_only_on_the_decks_shown() {
        use crate::fx::{FxCmd, FxTarget};
        let deck = |i| FxTarget::Deck(DeckId::new(i).unwrap());
        let mut rig = Rig::with_decks(4);
        let target = |rig: &Rig, u: usize| rig.snap().mixer.fx[u].target;
        let next = |rig: &mut Rig, u: usize| {
            rig.send(Command::Fx {
                unit: u,
                cmd: FxCmd::NextTarget,
            });
            rig.run(0.01);
        };
        // Four shown: the unit (on A, its own) goes B, C, D, main, A.
        for t in [deck(1), deck(2), deck(3), FxTarget::Master, deck(0)] {
            next(&mut rig, 0);
            assert_eq!(target(&rig, 0), t);
        }
        // On D, then two shown: back to its own, A.
        for _ in 0..3 {
            next(&mut rig, 0);
        }
        assert_eq!(target(&rig, 0), deck(3));
        rig.send(Command::SetFxDecks(2));
        rig.run(0.01);
        assert_eq!(target(&rig, 0), deck(0));
        // And on round B, main, A.
        for t in [deck(1), FxTarget::Master, deck(0)] {
            next(&mut rig, 0);
            assert_eq!(target(&rig, 0), t);
        }
        // Not put on C by hand either.
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Target(deck(2)),
        });
        rig.run(0.01);
        assert_eq!(target(&rig, 0), deck(0));
    }

    #[test]
    fn trans_cuts_in_time_with_the_deck() {
        use crate::fx::{FxCmd, FxTarget};
        // No grid: the deck counts beats at 120 BPM from the start, so a 1-beat Trans
        // is open for the first quarter second of each half second, cut for the next.
        let mut rig = fx_rig("trans");
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Enabled(Set::On),
        });
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Target(FxTarget::Master),
        });
        rig.run(0.2);
        let start = rig.pos(0);
        let out = record(&mut rig, 2.0);
        let sr = SR as f64;
        // A window of the output around track time `t`.
        let at = |t: f64| {
            let i = ((t - start) * sr) as usize;
            peak(&out[i - 200..i + 200])
        };
        let first = (start / 0.5).ceil() * 0.5;
        for k in 0..3 {
            let beat = first + k as f64 * 0.5;
            assert!(at(beat + 0.12) > 0.1, "open after the beat at {beat}");
            assert!(at(beat + 0.37) < 1e-3, "cut in the second half at {beat}");
        }
    }

    /// FX CUE: with the unit off, only the headphones hear the effect (here Trans,
    /// cutting the second half of each beat) and the master plays on as it is; with
    /// it on as well, both do.
    #[test]
    fn fx_cue_puts_the_effect_in_the_headphones() {
        use crate::fx::FxCmd;
        let mut rig = fx_rig("trans");
        rig.master(MasterParam::HeadMix, 0.0); // the cue side only
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Cue(Set::On),
        });
        rig.run(0.2);
        // Both outputs, a block at a time: master left and phones left.
        let both = |rig: &mut Rig, seconds: f64| {
            let (mut m, mut p) = (vec![], vec![]);
            for _ in 0..(seconds * SR as f64 / 256.0) as usize {
                rig.r.process(&mut rig.out, 4);
                for f in rig.out.as_chunks::<4>().0 {
                    m.push(f[0]);
                    p.push(f[2]);
                }
            }
            m.into_iter().zip(p).collect::<Vec<(f32, f32)>>()
        };
        let start = rig.pos(0);
        let sr = SR as f64;
        let check = |out: &[(f32, f32)], start: f64, master_cut: bool| {
            let at = |t: f64, phones: bool| {
                let i = ((t - start) * sr) as usize;
                let w = &out[i - 200..i + 200];
                w.iter()
                    .map(|(m, p)| if phones { p.abs() } else { m.abs() })
                    .fold(0.0, f32::max)
            };
            let first = (start / 0.5).ceil() * 0.5;
            for k in 0..2 {
                let beat = first + k as f64 * 0.5;
                assert!(at(beat + 0.12, true) > 0.1, "phones open at {beat}");
                assert!(at(beat + 0.37, true) < 1e-3, "phones cut at {beat}");
                assert!(at(beat + 0.12, false) > 0.1, "master plays at {beat}");
                let m = at(beat + 0.37, false);
                if master_cut {
                    assert!(m < 1e-3, "master cut at {beat}: {m}");
                } else {
                    assert!(m > 0.1, "master not cut at {beat}: {m}");
                }
            }
        };
        let out = both(&mut rig, 1.5);
        check(&out, start, false);
        rig.send(Command::Fx {
            unit: 0,
            cmd: FxCmd::Enabled(Set::On),
        });
        rig.run(0.2);
        let start = rig.pos(0);
        let out = both(&mut rig, 1.5);
        check(&out, start, true);
        assert!(rig.snap().mixer.fx[0].cue);
    }

    /// Run for `seconds`, keeping the master's left channel.
    fn record(rig: &mut Rig, seconds: f64) -> Vec<f32> {
        let blocks = (seconds * SR as f64 / 256.0) as usize;
        let mut out = vec![];
        for _ in 0..blocks {
            rig.r.process(&mut rig.out, 4);
            out.extend(rig.out.as_chunks::<4>().0.iter().map(|f| f[0]));
        }
        out
    }

    /// Frequency of a steady tone from its upward zero crossings.
    fn frequency(x: &[f32]) -> f64 {
        let ups: Vec<usize> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .collect();
        (ups.len() - 1) as f64 * SR as f64 / (ups[ups.len() - 1] - ups[0]) as f64
    }

    fn sine(hz: f64) -> impl Fn(f64) -> f32 {
        move |t| 0.5 * (std::f64::consts::TAU * hz * t).sin() as f32
    }

    /// Measurement, not a test: what a block costs. `cargo test --release -p
    /// earshot-engine cost_of_a_block -- --ignored --nocapture`
    ///
    /// As it is, blocks run back to back, which keeps the CPU busy: a power-saving
    /// system then raises its clock, as it wouldn't for real playback (where the
    /// audio thread works for a tenth of each block and sleeps the rest). With
    /// `EARSHOT_PACED=1` each block waits for its time, as the sound card's callback
    /// does: slower to run (about 8 s a row), and nearer what a set costs.
    /// `EARSHOT_NO_STAGGER=1` measures as it was before the decks' shifters were
    /// staggered (`keylock`), for a before and after on the same machine.
    #[test]
    #[ignore]
    fn cost_of_a_block() {
        use crate::pad_fx::{PadFx, PadFxKind};
        fn time(rig: &mut Rig, what: &str) {
            rig.run(2.0);
            let paced = std::env::var_os("EARSHOT_PACED").is_some();
            let block = std::time::Duration::from_secs_f64(256.0 / SR as f64);
            let start = std::time::Instant::now();
            let mut t: Vec<f64> = (0..if paced { 1500u32 } else { 6000 })
                .map(|i| {
                    if paced {
                        let due = start + block * i;
                        std::thread::sleep(
                            due.saturating_duration_since(std::time::Instant::now()),
                        );
                    }
                    let t0 = std::time::Instant::now();
                    rig.r.process(&mut rig.out, 4);
                    t0.elapsed().as_secs_f64() * 1e6
                })
                .collect();
            t.sort_by(|a, b| a.total_cmp(b));
            let mean = t.iter().sum::<f64>() / t.len() as f64;
            let budget = 256.0 / SR as f64 * 1e6;
            // The mean, then how the slow blocks go: the 99th and 99.9th percentiles
            // (the worst block in a hundred, in a thousand) and the worst of all,
            // which on a busy machine is mostly the machine's own hiccups.
            println!(
                "{what:<44} mean {mean:7.1} us ({:4.1} %)  p99 {:7.1} ({:4.1} %)  p99.9 {:7.1}  max {:7.1} ({:4.1} %)",
                100.0 * mean / budget,
                t[t.len() * 99 / 100],
                100.0 * t[t.len() * 99 / 100] / budget,
                t[t.len() * 999 / 1000],
                t[t.len() - 1],
                100.0 * t[t.len() - 1] / budget
            );
        }
        let noise = |t: f64| {
            (0.3 * (t * 440.0 * std::f64::consts::TAU).sin()
                + 0.2
                    * ((t * 48_000.0) as u64)
                        .wrapping_mul(2654435761)
                        .rem_euclid(1000) as f64
                    / 1000.0
                - 0.1) as f32
        };
        for decks in [2usize, 4] {
            let mut rig = Rig::with_decks(decks);
            for d in 0..decks {
                // Long enough for every row below (about 40 s each at these speeds).
                load_fn(&mut rig, d, 300.0, noise);
            }
            time(&mut rig, &format!("{decks} decks loaded, stopped"));
            for d in 0..decks {
                rig.deck(d, DeckCmd::Keylock(Set::Off));
                rig.deck(d, DeckCmd::Play(Set::On));
            }
            time(&mut rig, "  playing at 1.0");
            for d in 0..decks {
                rig.deck(d, DeckCmd::Rate(0.08));
            }
            time(&mut rig, "  playing at 1.08, no keylock");
            for d in 0..decks {
                rig.deck(d, DeckCmd::Keylock(Set::On));
            }
            time(&mut rig, "  + keylock");
            rig.r.fx[0].apply(FxCmd::Enabled(Set::On));
            time(&mut rig, "  + the effect unit");
            for d in 0..decks {
                rig.deck(d, DeckCmd::PadFx(Some(PadFx::new(PadFxKind::Reverb, 1.0))));
            }
            time(&mut rig, "  + pad reverb on every deck");
        }
    }

    #[test]
    fn keylock_keeps_the_key_at_another_tempo() {
        for (keylock, want) in [(false, 440.0 * 1.08), (true, 440.0)] {
            let mut rig = Rig::new();
            load_fn(&mut rig, 0, 20.0, sine(440.0));
            rig.deck(0, DeckCmd::Keylock(Set::from_bool(keylock)));
            rig.deck(0, DeckCmd::Rate(0.08));
            rig.deck(0, DeckCmd::Play(Set::On));
            rig.run(0.5);
            let start = rig.pos(0);
            let f = frequency(&record(&mut rig, 1.0));
            assert!(
                (f - want).abs() < 2.0,
                "keylock {keylock}: {f:.1} Hz, want {want:.1}"
            );
            // The tempo moves either way.
            assert!(
                (rig.pos(0) - start - 1.08).abs() < 0.02,
                "tempo with keylock {keylock}"
            );
        }
    }

    #[test]
    fn key_shift_moves_the_key_but_not_the_tempo() {
        // (keylock, rate, semitones, want): alone, on top of keylock, and on top of
        // the tempo's own pitch change.
        for (keylock, rate, shift, want) in [
            (false, 0.0, 12.0, 880.0),
            (false, 0.0, -5.0, 440.0 * (-5.0f64 / 12.0).exp2()),
            (true, 0.08, -12.0, 220.0),
            (false, 0.08, 7.0, 440.0 * 1.08 * (7.0f64 / 12.0).exp2()),
        ] {
            let mut rig = Rig::new();
            load_fn(&mut rig, 0, 20.0, sine(440.0));
            rig.deck(0, DeckCmd::Keylock(Set::from_bool(keylock)));
            rig.deck(0, DeckCmd::Rate(rate));
            rig.deck(0, DeckCmd::KeyShift(shift));
            rig.deck(0, DeckCmd::Play(Set::On));
            rig.run(0.5);
            let start = rig.pos(0);
            let f = frequency(&record(&mut rig, 1.0));
            let what = format!("keylock {keylock}, rate {rate}, shift {shift}");
            assert!(
                (f - want).abs() < want * 0.005,
                "{what}: {f:.1} Hz, want {want:.1}"
            );
            assert!(
                (rig.pos(0) - start - (1.0 + rate)).abs() < 0.02,
                "tempo, {what}"
            );
        }
    }

    #[test]
    fn key_shift_steps_stay_in_range_and_a_load_clears_them() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 20.0, sine(440.0));
        rig.deck(0, DeckCmd::KeyShiftBy(2.0));
        rig.deck(0, DeckCmd::KeyShiftBy(-3.0));
        rig.run(0.01);
        assert_eq!(rig.snap().decks[0].key_shift, -1.0);
        rig.deck(0, DeckCmd::KeyShift(100.0));
        rig.run(0.01);
        assert_eq!(rig.snap().decks[0].key_shift, KEY_SHIFT_MAX);
        load_fn(&mut rig, 0, 20.0, sine(440.0));
        rig.run(0.01);
        assert_eq!(rig.snap().decks[0].key_shift, 0.0);
    }

    /// Times (s) where clicks start in `x`.
    fn clicks(x: &[f32]) -> Vec<f64> {
        let mut out = vec![];
        let mut quiet_until = 0;
        for (i, v) in x.iter().enumerate() {
            if i >= quiet_until && v.abs() > 0.1 {
                out.push(i as f64 / SR as f64);
                quiet_until = i + SR as usize / 10;
            }
        }
        out
    }

    /// A short burst every half second of track time.
    fn click_track(t: f64) -> f32 {
        let phase = t % 0.5;
        if phase < 0.01 {
            (0.8 * (std::f64::consts::TAU * 1000.0 * phase).sin()) as f32
        } else {
            0.0
        }
    }

    #[test]
    fn keylock_sounds_in_time_with_the_playhead() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 30.0, click_track);
        rig.deck(0, DeckCmd::Keylock(Set::On));
        rig.deck(0, DeckCmd::Rate(0.08));
        rig.deck(0, DeckCmd::Seek(0.25));
        rig.deck(0, DeckCmd::Play(Set::On));
        let heard = clicks(&record(&mut rig, 3.0));
        // Click k (at 0.5 k s of track) should sound when the playhead gets there.
        assert!(heard.len() >= 5, "{heard:?}");
        for h in &heard {
            let track_time = 0.25 + h * 1.08;
            let off = (track_time / 0.5 - (track_time / 0.5).round()) * 0.5 / 1.08;
            assert!(
                off.abs() < 0.008,
                "click at {h:.3}s is {:.1} ms off the playhead",
                off * 1000.0
            );
        }

        // After a jump the new place sounds straight away: no smear of the old one.
        rig.deck(0, DeckCmd::Seek(10.4));
        let heard = clicks(&record(&mut rig, 0.5));
        let first = heard.first().copied().unwrap_or(f64::NAN);
        assert!(
            (first - 0.1 / 1.08).abs() < 0.008,
            "first click after the jump at {first:.3}s"
        );
    }

    /// Instant doubles: the copy plays from the same place, at the same tempo and key,
    /// in step from then on; a copy of other audio is left alone.
    #[test]
    fn instant_double_copies_place_tempo_and_key() {
        let mut rig = Rig::new();
        let (audio, grid) = demo(124.0, 124.0, 60.0, 3);
        let first = track(audio, Some(Arc::new(grid)), 1);
        let copy = Arc::new(LoadedTrack {
            generation: 2,
            audio: first.audio.clone(),
            grid: first.grid.clone(),
            ..*first
        });
        rig.send(Command::Load {
            deck: id(0),
            track: first,
        });
        rig.deck(0, DeckCmd::Rate(0.04));
        rig.deck(0, DeckCmd::Keylock(Set::On));
        rig.deck(0, DeckCmd::KeyShift(2.0));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(1.0);
        let before = rig.pos(0);
        rig.send(Command::Load {
            deck: id(1),
            track: copy,
        });
        rig.send(Command::InstantDouble {
            from: id(0),
            to: id(1),
            generation: 2,
        });
        rig.run(0.5);
        let s = rig.snap();
        let (a, b) = (&s.decks[0], &s.decks[1]);
        assert!(b.playing);
        assert_eq!((b.rate, b.keylock, b.key_shift), (0.04, true, 2.0));
        assert!(
            (a.position - b.position).abs() < 1e-9,
            "{} vs {}",
            a.position,
            b.position
        );
        assert!(a.position > before + 0.4);

        // Other audio on deck 2: nothing copied.
        rig.load(1, 100.0, 100.0);
        rig.send(Command::InstantDouble {
            from: id(0),
            to: id(1),
            generation: 1,
        });
        rig.run(0.1);
        assert!(!rig.snap().decks[1].playing);
    }

    /// Instant doubles play the same samples on both decks, key lock or not: two
    /// copies a few milliseconds apart would sound like a flanger.
    #[test]
    fn an_instant_double_sounds_the_same_as_its_original() {
        for (keylock, rate) in [(false, 0.04), (true, 0.0), (true, 0.04), (true, -0.06)] {
            // Doubled, then only deck `heard` in the mix.
            let mk = |heard: usize| {
                let mut rig = Rig::new();
                rig.send(Command::SetXfCurve(XfCurve::Sharp));
                let (audio, grid) = demo(124.0, 124.0, 60.0, 3);
                let first = track(audio, Some(Arc::new(grid)), 1);
                let copy = Arc::new(LoadedTrack {
                    generation: 2,
                    audio: first.audio.clone(),
                    grid: first.grid.clone(),
                    ..*first
                });
                rig.send(Command::Load {
                    deck: id(0),
                    track: first,
                });
                rig.deck(0, DeckCmd::Rate(rate));
                rig.deck(
                    0,
                    DeckCmd::Keylock(if keylock { Set::On } else { Set::Off }),
                );
                rig.deck(0, DeckCmd::Play(Set::On));
                rig.run(1.0);
                rig.send(Command::Load {
                    deck: id(1),
                    track: copy,
                });
                rig.send(Command::InstantDouble {
                    from: id(0),
                    to: id(1),
                    generation: 2,
                });
                rig.channel(1 - heard, ChannelParam::Volume, 0.0);
                rig.run(0.5);
                record(&mut rig, 1.0)
            };
            let (x, y) = (mk(0), mk(1));
            assert!(peak(&x) > 0.1, "heard");
            let err = x
                .iter()
                .zip(&y)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(err < 1e-6, "keylock {keylock}, rate {rate}: off by {err}");
        }
    }

    /// A machine that can't keep up is noticed and the app told; the sound is left
    /// as it is (keylock, the effects).
    #[test]
    fn sustained_load_is_reported_as_behind_and_changes_nothing_in_the_sound() {
        use crate::pad_fx::{PadFx, PadFxKind};
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 60.0, sine(440.0));
        rig.deck(0, DeckCmd::Keylock(Set::On));
        rig.deck(0, DeckCmd::Rate(0.08));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.r.fx[0].apply(FxCmd::Enabled(Set::On));
        rig.run(1.0);
        let behind = |rig: &Rig| rig.monitor.stats().behind.load(Relaxed);
        assert!(!behind(&rig), "room to spare");

        // One slow callback, then a few: not sustained.
        rig.r.test_load = 0.95;
        rig.run(0.05);
        rig.r.test_load = 0.2;
        rig.run(1.0);
        assert!(!behind(&rig));

        rig.r.test_load = 0.9;
        rig.run(1.0);
        assert!(behind(&rig));
        rig.deck(1, DeckCmd::PadFx(Some(PadFx::new(PadFxKind::Reverb, 1.0))));
        rig.run(0.5);
        assert!(rig.snap().mixer.fx[0].enabled, "the effect unit stays on");
        assert!(rig.snap().decks[1].pad_fx.is_some(), "and the pad effect");
        rig.r.fx[0].apply(FxCmd::Enabled(Set::Off));
        rig.deck(1, DeckCmd::PadFx(None));
        rig.run(3.0);
        let f = frequency(&record(&mut rig, 1.0));
        assert!((f - 440.0).abs() < 2.0, "keylock as ever: {f:.1} Hz");

        // Room for long enough: no longer behind.
        rig.r.test_load = 0.1;
        rig.run(crate::load::RECOVER_SECS + 0.5);
        assert!(!behind(&rig));

        // The real-time limit: behind at once.
        rig.r.overran();
        assert!(behind(&rig));
    }

    #[test]
    fn sync_matches_a_stopped_deck_and_the_fader_picks_up_after() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.load(1, 126.0, 126.0);
        rig.run(0.05);
        // Neither deck is playing: sync still matches deck 1's tempo to deck 0's.
        rig.deck(1, DeckCmd::Sync(Set::On));
        rig.run(0.05);
        let rate = rig.snap().decks[1].rate;
        assert!((126.0 * (1.0 + rate) - 120.0).abs() < 0.01, "rate {rate}");
        assert_eq!(rig.snap().decks[1].following, Some(id(0)));
        // Off again: the tempo stays matched, the fader (still at 0) isn't in control.
        rig.deck(1, DeckCmd::Sync(Set::Off));
        rig.run(0.05);
        assert!((rig.snap().decks[1].rate - rate).abs() < 1e-9);
        assert!(!rig.snap().decks[1].fader_live);
        assert_eq!(rig.snap().decks[1].following, None);

        // The tempo (-4.8 %) is below the fader (0); moving the fader up but not past
        // it does nothing.
        let at = TempoRange::Ten.fader(rate);
        rig.deck(1, DeckCmd::TempoFader(0.2));
        rig.deck(1, DeckCmd::TempoFader(at + 0.05));
        rig.run(0.05);
        assert!(
            (rig.snap().decks[1].rate - rate).abs() < 1e-9,
            "not picked up yet"
        );
        // Past it: picked up, and the fader moves the tempo from then on.
        rig.deck(1, DeckCmd::TempoFader(at - 0.05));
        rig.run(0.05);
        assert!(rig.snap().decks[1].fader_live);
        let want = TempoRange::Ten.rate(at - 0.05);
        assert!((rig.snap().decks[1].rate - want).abs() < 1e-9);
        rig.deck(1, DeckCmd::TempoFader(0.3));
        rig.run(0.05);
        assert!((rig.snap().decks[1].rate - 0.03).abs() < 1e-9);
    }

    #[test]
    fn plays_from_before_the_start_on_the_grid() {
        let mut rig = Rig::new();
        let grid = rig.load(0, 120.0, 120.0);
        rig.run(0.01);
        // Two seconds early, snapped to the beat (cue points can go there too).
        rig.deck(0, DeckCmd::Seek(-2.1));
        rig.deck(0, DeckCmd::Cue(Press::Down));
        rig.deck(0, DeckCmd::Cue(Press::Up));
        rig.run(0.01);
        let cue = rig.snap().decks[0].cue_point;
        assert!(cue < -1.9, "cue at {cue}");
        assert!(
            (grid.beat_at(cue) - grid.beat_at(cue).round()).abs() < 1e-6,
            "on a beat"
        );
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.5);
        assert!(
            rig.out.iter().all(|&s| s == 0.0),
            "silence before the track"
        );
        rig.run(2.0);
        assert!(rig.pos(0) > 0.0);
        assert!(rig.out.iter().any(|&s| s.abs() > 0.01), "then the track");
        // Never further back than the lead-in.
        rig.deck(0, DeckCmd::Seek(-100.0));
        rig.run(0.01);
        assert!(rig.pos(0) >= -LEAD_IN - 0.02);
    }

    #[test]
    fn search_moves_the_playhead_by_its_seconds_within_the_track() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Seek(10.0));
        rig.deck(0, DeckCmd::Search(5.0));
        rig.run(0.0);
        assert!((rig.pos(0) - 15.0).abs() < 1e-6, "{}", rig.pos(0));
        rig.deck(0, DeckCmd::Search(-3.0));
        rig.run(0.0);
        assert!((rig.pos(0) - 12.0).abs() < 1e-6, "{}", rig.pos(0));
        rig.deck(0, DeckCmd::Search(-100.0));
        rig.run(0.0);
        assert!(
            rig.pos(0) >= -LEAD_IN - 1e-6,
            "no further back than the lead-in"
        );
    }

    #[test]
    fn a_search_is_silent_and_the_sound_comes_back_after() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 20.0, sine(330.0));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.2);
        assert!(peaks(&rig.out, 4)[0] > 0.1, "playing");
        // Steps every 50 ms: silent throughout.
        for _ in 0..4 {
            rig.deck(0, DeckCmd::Search(1.0));
            rig.run(0.05);
            assert!(peaks(&rig.out, 4)[0] < 1e-6, "searching");
        }
        // Still quiet just after the last step; back once the quiet is over.
        rig.run(0.05);
        assert!(peaks(&rig.out, 4)[0] < 1e-6, "just after");
        rig.run(0.2);
        rig.run(0.1);
        assert!(peaks(&rig.out, 4)[0] > 0.1, "back");
    }

    #[test]
    fn loops_set_resize_and_end_while_playing() {
        let mut rig = Rig::new();
        let grid = rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Seek(10.2));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.3);
        // A 4-beat (2 s) loop while playing: the playhead stays inside it.
        rig.deck(0, DeckCmd::BeatLoop(4.0));
        rig.run(0.05);
        let lin = rig.snap().decks[0].loop_in.unwrap();
        assert!(rig.snap().decks[0].loop_active);
        rig.run(5.0);
        let pos = rig.pos(0);
        assert!(
            pos >= lin - 0.01 && pos < lin + 2.0 + 0.01,
            "pos {pos} loop from {lin}"
        );
        // Another size resizes it from the same start.
        rig.deck(0, DeckCmd::BeatLoop(2.0));
        rig.run(3.0);
        let want = grid.time_at(grid.beat_at(lin) + 2.0);
        assert!((rig.snap().decks[0].loop_out.unwrap() - want).abs() < 1e-6);
        assert!(rig.pos(0) < lin + 1.0 + 0.01);
        // The same size again ends it, and play carries on past the end.
        rig.deck(0, DeckCmd::BeatLoop(2.0));
        rig.run(2.0);
        assert!(!rig.snap().decks[0].loop_active);
        assert!(rig.pos(0) > lin + 1.0);
        // IN then OUT while playing makes a loop; reloop/exit ends it.
        rig.deck(0, DeckCmd::LoopIn);
        rig.run(1.0);
        rig.deck(0, DeckCmd::LoopOut);
        rig.run(0.05);
        assert!(rig.snap().decks[0].loop_active);
        rig.deck(0, DeckCmd::Reloop(Set::Toggle));
        rig.run(0.05);
        assert!(!rig.snap().decks[0].loop_active);
        // A loop set outright jumps to its start; a cue set outright stays put.
        rig.deck(
            0,
            DeckCmd::SetLoop {
                start: 20.0,
                end: 22.0,
            },
        );
        rig.deck(0, DeckCmd::SetCue(Some(3.0)));
        rig.run(0.05);
        let s = rig.snap().decks[0];
        assert!(s.loop_active && (s.position - 20.05).abs() < 0.01, "{s:?}");
        assert_eq!(s.cue_point, 3.0);
    }

    /// Quantised, a beat loop starts on the nearest beat, as a cue or a loop in does:
    /// pressed late in a beat, on the next one (played on into), not back on the
    /// one before.
    #[test]
    fn a_beat_loop_starts_on_the_nearest_beat() {
        let mut rig = Rig::new();
        let grid = rig.load(0, 120.0, 120.0);
        let beat = |b: f64| grid.time_at(b);
        let loop_at = |rig: &mut Rig, at: f64| {
            rig.deck(0, DeckCmd::Reloop(Set::Off));
            rig.deck(0, DeckCmd::Seek(at));
            rig.deck(0, DeckCmd::BeatLoop(4.0));
            rig.run(0.01);
            let s = rig.snap().decks[0];
            assert!(s.loop_active, "{s:?}");
            (s.loop_in.unwrap(), s.loop_out.unwrap())
        };
        // 80% of the way from beat 20 to 21: from 21.
        let (lin, lout) = loop_at(&mut rig, beat(20.0) + 0.8 * (beat(21.0) - beat(20.0)));
        assert!((lin - beat(21.0)).abs() < 1e-6, "{lin} vs {}", beat(21.0));
        assert!((lout - beat(25.0)).abs() < 1e-6);
        // 20% of the way: from 20.
        let (lin, _) = loop_at(&mut rig, beat(30.0) + 0.2 * (beat(31.0) - beat(30.0)));
        assert!((lin - beat(30.0)).abs() < 1e-6, "{lin} vs {}", beat(30.0));
        // Playing, just before a beat: it plays on into the loop and stays in it.
        rig.deck(0, DeckCmd::Reloop(Set::Off));
        rig.deck(0, DeckCmd::Seek(beat(40.0) - 0.05));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(0, DeckCmd::BeatLoop(1.0));
        rig.run(0.01);
        assert!((rig.snap().decks[0].loop_in.unwrap() - beat(40.0)).abs() < 1e-6);
        rig.run(3.0);
        let pos = rig.pos(0);
        assert!(pos >= beat(40.0) - 0.01 && pos < beat(41.0) + 0.01, "{pos}");
        // Without quantise: where the playhead is.
        rig.deck(0, DeckCmd::Play(Set::Off));
        rig.deck(0, DeckCmd::Quantize(Set::Off));
        let at = beat(50.0) + 0.3;
        let (lin, _) = loop_at(&mut rig, at);
        assert!((lin - at).abs() < 1e-6, "{lin} vs {at}");
    }

    /// OUT with no loop in set (nothing yet, or only an old loop) loops from the cue
    /// point; with a loop in just set, from there.
    #[test]
    fn loop_out_without_a_loop_in_loops_from_the_cue() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::SetCue(Some(4.0)));
        rig.deck(0, DeckCmd::Seek(8.0));
        rig.deck(0, DeckCmd::LoopOut);
        rig.run(0.05);
        let s = rig.snap().decks[0];
        assert!(s.loop_active, "{s:?}");
        assert_eq!(s.loop_in, Some(4.0));
        assert!((s.loop_out.unwrap() - 8.0).abs() < 0.01, "{s:?}");
        // Leave it, and OUT again further on: from the cue, not the old loop's in.
        rig.deck(0, DeckCmd::Reloop(Set::Off));
        rig.deck(0, DeckCmd::SetCue(Some(10.0)));
        rig.deck(0, DeckCmd::Seek(12.0));
        rig.deck(0, DeckCmd::LoopOut);
        rig.run(0.05);
        let s = rig.snap().decks[0];
        assert!(s.loop_active && s.loop_in == Some(10.0), "{s:?}");
        // IN then OUT still loops from the IN.
        rig.deck(0, DeckCmd::Reloop(Set::Off));
        rig.deck(0, DeckCmd::Seek(14.0));
        rig.deck(0, DeckCmd::LoopIn);
        rig.deck(0, DeckCmd::Seek(16.0));
        rig.deck(0, DeckCmd::LoopOut);
        rig.run(0.05);
        let s = rig.snap().decks[0];
        assert!(
            s.loop_active && (s.loop_in.unwrap() - 14.0).abs() < 0.01,
            "{s:?}"
        );
        // Behind the cue: nothing.
        rig.deck(0, DeckCmd::Reloop(Set::Off));
        rig.deck(0, DeckCmd::SetCue(Some(30.0)));
        rig.deck(0, DeckCmd::Seek(20.0));
        rig.deck(0, DeckCmd::LoopOut);
        rig.run(0.05);
        assert!(!rig.snap().decks[0].loop_active);
    }

    /// Shortening a loop with the playhead past the new end keeps its place in the
    /// beat: it goes to the same point in the shorter loop and plays on to its end,
    /// not back to the start. By a loop size (a pad) and by halving.
    #[test]
    fn shortening_a_loop_keeps_the_playhead_in_step() {
        for halve in [false, true] {
            let mut rig = Rig::new();
            let grid = rig.load(0, 120.0, 120.0);
            rig.deck(0, DeckCmd::Seek(10.0));
            rig.deck(0, DeckCmd::BeatLoop(8.0));
            let lin = rig.snap().decks[0].loop_in.unwrap_or(10.0);
            let lin = grid.nearest_beat(lin);
            rig.run(0.05);
            let lin = rig.snap().decks[0].loop_in.unwrap_or(lin);
            // 3.25 beats in (half a second a beat), then cut to 2 beats.
            rig.deck(0, DeckCmd::Seek(lin + 1.625));
            rig.run(0.01);
            let before = rig.pos(0);
            if halve {
                rig.deck(0, DeckCmd::LoopScale(0.25));
            } else {
                rig.deck(0, DeckCmd::BeatLoop(2.0));
            }
            rig.run(0.01);
            let s = rig.snap().decks[0];
            assert!((s.loop_out.unwrap() - (lin + 1.0)).abs() < 1e-6, "{s:?}");
            // 1.25 beats in: 0.625 s past the start.
            let want = lin + (before - lin) % 1.0;
            assert!(
                (s.position - want).abs() < 0.02,
                "halve {halve}: {} vs {want}",
                s.position
            );
        }
    }

    /// An active loop turns itself on when playback reaches its start, not when the
    /// playhead is put inside it, and not again once exited until played onto again.
    #[test]
    fn active_loop_turns_on_when_reached() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::ActiveLoop(Some((11.0, 12.0))));
        rig.deck(0, DeckCmd::Seek(10.0));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.5);
        assert!(!rig.snap().decks[0].loop_active, "not there yet");
        rig.run(2.0);
        let s = rig.snap().decks[0];
        assert!(s.loop_active && s.loop_in == Some(11.0) && s.loop_out == Some(12.0));
        assert!(s.position >= 11.0 && s.position < 12.0);
        assert_eq!(s.active_loop, Some((11.0, 12.0)));
        // Exited: it plays on past the end.
        rig.deck(0, DeckCmd::Reloop(Set::Off));
        rig.run(1.5);
        assert!(!rig.snap().decks[0].loop_active);
        assert!(rig.pos(0) > 12.0);
        // Put inside it: nothing.
        rig.deck(0, DeckCmd::Seek(11.5));
        rig.run(0.2);
        assert!(!rig.snap().decks[0].loop_active);
        // A load clears it.
        rig.load(0, 120.0, 120.0);
        rig.run(0.05);
        assert_eq!(rig.snap().decks[0].active_loop, None);
    }

    /// Scratch deck `d` forward by `by` seconds over `secs`, reporting every block.
    fn scratch(rig: &mut Rig, d: usize, by: f64, secs: f64) -> Vec<f32> {
        rig.r.simulated_time = true;
        let n = (secs * SR as f64 / 256.0) as usize;
        let mut out = vec![];
        for _ in 0..n {
            let at = rig.r.moment(rig.r.clock());
            rig.deck(
                d,
                DeckCmd::HandMove {
                    by: by / n as f64,
                    at,
                },
            );
            rig.r.process(&mut rig.out, 4);
            out.extend(rig.out.as_chunks::<4>().0.iter().map(|f| f[0]));
        }
        out
    }

    #[test]
    fn scratching_a_stopped_deck_plays_what_passes() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 20.0, sine(440.0));
        rig.run(0.05);
        let start = rig.pos(0);
        rig.deck(0, DeckCmd::Hand(true));
        let fwd = scratch(&mut rig, 0, 1.0, 1.0);

        assert!(fwd.iter().any(|s| s.abs() > 0.05), "makes sound");
        // Forward at about normal speed: the tone at about its own pitch.
        let f = frequency(&fwd[fwd.len() / 4..fwd.len() * 3 / 4]);
        assert!((f - 440.0).abs() < 25.0, "{f}");
        let back = scratch(&mut rig, 0, -1.0, 1.0);
        assert!(back.iter().any(|s| s.abs() > 0.05), "backwards too");
        rig.run(0.1);
        assert!((rig.pos(0) - start).abs() < 0.01, "back where it started");
        rig.deck(0, DeckCmd::Hand(false));
        rig.run(0.1);
        assert!(!rig.snap().decks[0].playing);
        assert!((rig.pos(0) - start).abs() < 0.01, "and stays there");
    }

    #[test]
    fn a_hand_on_a_playing_deck_holds_it_and_letting_go_plays_on() {
        let mut rig = Rig::new();
        rig.load(0, 124.0, 124.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.5);
        rig.deck(0, DeckCmd::Hand(true));
        rig.run(0.1);
        let held = rig.pos(0);
        rig.run(0.5);
        assert!((rig.pos(0) - held).abs() < 0.001, "held still");
        assert!(rig.snap().decks[0].playing, "still a playing deck");
        rig.deck(0, DeckCmd::Hand(false));
        rig.run(1.0);
        assert!((rig.pos(0) - held - 1.0).abs() < 0.02, "plays on");
    }

    #[test]
    fn out_of_vinyl_mode_the_jog_wheel_only_bends() {
        let mut rig = Rig::new();
        rig.load(0, 124.0, 124.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.2);
        rig.deck(0, DeckCmd::Vinyl(Set::Off));
        rig.run(0.01);
        assert!(!rig.snap().decks[0].vinyl);
        // A touch doesn't hold it, and turning the top speeds it up while it turns.
        rig.deck(0, DeckCmd::Hand(true));
        let start = rig.pos(0);
        for _ in 0..50 {
            rig.deck(
                0,
                DeckCmd::HandMove {
                    by: 0.01,
                    at: Instant::now(),
                },
            );
            rig.run(0.01);
        }
        // 50 blocks, the wheel turning 0.01 s a block: about 1.7 times as fast as a
        // record, so about a twelfth faster.
        let secs = 50.0 * 256.0 / SR as f64;
        let moved = (rig.pos(0) - start) / secs;
        assert!(moved > 1.05 && moved < 1.1, "{moved}");
        // Then it springs back to normal speed.
        rig.run(0.5);
        let t = rig.pos(0);
        rig.run(1.0);
        assert!((rig.pos(0) - t - 1.0).abs() < 0.01);
    }

    /// In vinyl mode, a hand on the jog wheel moves the track as far as the wheel turns
    /// (a record's worth: 1.8 s a turn), playing or stopped: the bend's strength has
    /// nothing to do with it.
    #[test]
    fn a_scratch_moves_the_track_as_far_as_the_hand() {
        for playing in [false, true] {
            let mut rig = Rig::new();
            rig.load(0, 124.0, 124.0);
            if playing {
                rig.deck(0, DeckCmd::Play(Set::On));
            }
            rig.run(0.2);
            assert!(rig.snap().decks[0].vinyl);
            rig.deck(0, DeckCmd::Hand(true));
            rig.run(0.05);
            let start = rig.pos(0);
            // Half a second of track, over 50 blocks.
            for _ in 0..50 {
                rig.deck(
                    0,
                    DeckCmd::HandMove {
                        by: 0.01,
                        at: Instant::now(),
                    },
                );
                rig.run(0.01);
            }
            // Still held, the hand still: the record catches up with it.
            rig.run(1.0);
            let moved = rig.pos(0) - start;
            assert!(
                (moved - 0.5).abs() < 0.05,
                "playing {playing}: moved {moved}"
            );
        }
    }

    /// Turning the jog wheel out of vinyl mode bends the speed smoothly, with keylock
    /// or a key shift too: no clicks where the speed changes, block to block.
    #[test]
    fn a_jog_bend_is_smooth() {
        // The largest jump from one sample to the next, beyond what a 440 Hz tone at
        // its level has (0.5 * TAU * 440 / SR, about 0.031).
        let roughness = |x: &[f32]| {
            x.windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0, f32::max)
        };
        for (keylock, shift) in [(false, 0.0), (true, 0.0), (false, 3.0)] {
            let mut rig = Rig::new();
            load_fn(&mut rig, 0, 20.0, sine(440.0));
            rig.deck(0, DeckCmd::Keylock(Set::from_bool(keylock)));
            rig.deck(0, DeckCmd::KeyShift(shift));
            rig.deck(0, DeckCmd::Vinyl(Set::Off));
            rig.deck(0, DeckCmd::Play(Set::On));
            rig.run(0.5);
            let steady = roughness(&record(&mut rig, 0.3));
            let mut bent = vec![];
            for _ in 0..60 {
                rig.deck(
                    0,
                    DeckCmd::HandMove {
                        by: 0.005,
                        at: Instant::now(),
                    },
                );
                bent.extend(record(&mut rig, 0.006));
            }
            let bent = roughness(&bent);
            assert!(
                bent < steady * 1.3,
                "keylock {keylock}, shift {shift}: steady {steady}, bent {bent}"
            );
        }
    }

    #[test]
    fn turning_the_jog_wheel_moves_a_stopped_deck_a_little() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 20.0, sine(440.0));
        rig.r.simulated_time = true;
        rig.run(0.05);
        let start = rig.pos(0);
        // A tenth of a turn (0.18 s of record): the deck moves a fifth of that.
        let mut out = vec![];
        for _ in 0..18 {
            let at = rig.r.moment(rig.r.clock());
            rig.deck(0, DeckCmd::Bend { by: 0.01, at });
            out.extend(record(&mut rig, 0.01));
        }
        rig.run(0.3);
        assert!(
            (rig.pos(0) - start - 0.036).abs() < 0.001,
            "{}",
            rig.pos(0) - start
        );
        assert!(out.iter().any(|s| s.abs() > 0.01), "you hear it");
        assert!(!rig.snap().decks[0].playing);
    }

    #[test]
    fn plays_and_advances_in_real_time() {
        let mut rig = Rig::new();
        rig.load(0, 124.0, 124.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        let start = rig.pos(0);
        rig.run(2.0);
        assert!((rig.pos(0) - start - 2.0).abs() < 0.01);
        assert!(rig.out.iter().any(|&s| s.abs() > 0.01), "makes sound");
    }

    #[test]
    fn beat_jump_moves_whole_beats() {
        let mut rig = Rig::new();
        let grid = rig.load(0, 120.0, 120.0);
        rig.run(0.01);
        let b0 = grid.beat_at(rig.pos(0));
        rig.deck(0, DeckCmd::BeatJump(16.0));
        rig.run(0.01);
        assert!((grid.beat_at(rig.pos(0)) - b0 - 16.0).abs() < 1e-6);
    }

    #[test]
    fn beat_loop_stays_inside_loop() {
        let mut rig = Rig::new();
        let grid = rig.load(0, 128.0, 128.0);
        rig.deck(0, DeckCmd::Seek(10.1));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(0, DeckCmd::BeatLoop(4.0));
        rig.run(0.01);
        let s = rig.snap().decks[0];
        let (lin, lout) = (s.loop_in.unwrap(), s.loop_out.unwrap());
        assert!((grid.beat_at(lout) - grid.beat_at(lin) - 4.0).abs() < 1e-6);
        assert!(
            (grid.beat_at(lin) - grid.beat_at(lin).round()).abs() < 1e-6,
            "starts on a beat"
        );
        // The nearest beat may be just ahead: played on into, then never left.
        let mut inside = false;
        for _ in 0..50 {
            rig.run(0.1);
            let p = rig.pos(0);
            inside |= p >= lin - 1e-9;
            assert!(
                p < lout + 1e-9 && (!inside || p >= lin - 1e-9),
                "{p} outside {lin}..{lout}"
            );
        }
        assert!(inside, "reached the loop");
    }

    #[test]
    fn sync_follows_a_drifting_leader() {
        let mut rig = Rig::new();
        let leader = rig.load(0, 120.0, 130.0); // drifts by 10 BPM over a minute
        let follower = rig.load(1, 125.0, 125.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(5.0);
        rig.deck(1, DeckCmd::Sync(Set::On));
        rig.deck(1, DeckCmd::Play(Set::On));
        rig.run(40.0);
        let s = rig.snap();
        // Playing at the leader's local tempo…
        let lb = leader.bpm_at(s.decks[0].position, 4) * s.decks[0].speed;
        let fb = follower.bpm_at(s.decks[1].position, 4) * s.decks[1].speed;
        assert!((lb - fb).abs() < 0.3, "tempo {lb} vs {fb}");
        // …while showing the leader's one steady tempo.
        let (lr, fr) = (s.decks[0].bpm.unwrap(), s.decks[1].bpm.unwrap());
        assert!((lr - fr).abs() < 1e-9, "readout {lr} vs {fr}");
        let err = phase_error(
            leader.beat_at(s.decks[0].position),
            follower.beat_at(s.decks[1].position),
        );
        assert!(err.abs() < 0.02, "phase error {err} beats");
    }

    #[test]
    fn sync_from_the_first_beat_snaps_forward() {
        let mut rig = Rig::new();
        let leader = rig.load(0, 124.0, 124.0);
        let follower = rig.load(1, 126.0, 126.0);
        rig.deck(0, DeckCmd::Seek(10.5)); // leader 0.7 of the way through a beat
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Sync(Set::On));
        rig.deck(1, DeckCmd::Play(Set::On)); // follower still at its first beat
        rig.run(0.05);
        let err = phase_error(leader.beat_at(rig.pos(0)), follower.beat_at(rig.pos(1)));
        assert!(err.abs() < 0.01, "phase error {err} beats right after play");
    }

    #[test]
    fn cue_sets_returns_and_previews() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Seek(5.1));
        rig.deck(0, DeckCmd::Cue(Press::Down)); // sets cue (quantised to 5.0)
        rig.deck(0, DeckCmd::Cue(Press::Up));
        rig.run(0.01);
        assert!((rig.snap().decks[0].cue_point - 5.0).abs() < 1e-3);
        rig.deck(0, DeckCmd::Cue(Press::Down)); // preview while held
        rig.run(1.0);
        assert!(rig.snap().decks[0].playing);
        rig.deck(0, DeckCmd::Cue(Press::Up));
        rig.run(0.01);
        assert!(!rig.snap().decks[0].playing);
        assert!((rig.pos(0) - 5.0).abs() < 1e-3);
    }

    #[test]
    fn cue_with_a_hand_on_a_playing_decks_platter_sets_the_cue_there() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Seek(2.0));
        rig.deck(0, DeckCmd::Cue(Press::Down)); // the cue, at 2.0
        rig.deck(0, DeckCmd::Cue(Press::Up));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(3.2);
        assert!(rig.snap().decks[0].playing);
        // A hand on the platter (it holds the track where it is), then Cue: the cue
        // goes where the hand has it (on the nearest beat: it's quantising), and the
        // deck waits there.
        rig.deck(0, DeckCmd::Hand(true));
        rig.run(0.05);
        let held = rig.pos(0);
        assert!(held > 5.0, "{held}");
        rig.deck(0, DeckCmd::Cue(Press::Down));
        rig.deck(0, DeckCmd::Cue(Press::Up));
        rig.run(0.05);
        let cue = rig.snap().decks[0].cue_point;
        assert!((cue - held).abs() < 0.26, "cue {cue}, the hand at {held}");
        assert!((cue - 2.0).abs() > 1.0, "not the old cue");
        assert!((rig.pos(0) - cue).abs() < 1e-3);
        // Letting go doesn't play on.
        rig.deck(0, DeckCmd::Hand(false));
        rig.run(0.2);
        assert!(!rig.snap().decks[0].playing);
        assert!((rig.pos(0) - cue).abs() < 1e-3);

        // Without a hand on it, Cue on a playing deck goes back to the cue and stops,
        // as ever.
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(1.0);
        rig.deck(0, DeckCmd::Cue(Press::Down));
        rig.deck(0, DeckCmd::Cue(Press::Up));
        rig.run(0.05);
        assert!(!rig.snap().decks[0].playing);
        assert!((rig.pos(0) - cue).abs() < 1e-3);
        assert!(
            (rig.snap().decks[0].cue_point - cue).abs() < 1e-9,
            "the cue stays"
        );
    }

    #[test]
    fn a_track_loads_at_its_cue() {
        let mut rig = Rig::new();
        let (audio, grid) = demo(120.0, 120.0, 60.0, 3);
        rig.send(Command::Load {
            deck: id(0),
            track: Arc::new(LoadedTrack {
                track_id: 1,
                generation: 1,
                audio: Arc::new(audio),
                grid: Some(Arc::new(grid)),
                cues: CueSet {
                    main: Some(8.0),
                    hot: [None; HOTCUES],
                },
                auto_gain: 1.0,
            }),
        });
        rig.run(0.01);
        let s = rig.snap().decks[0];
        assert_eq!((s.cue_point, s.position), (8.0, 8.0));
        // No cue: the grid's first beat, as before.
        let first = rig.load(1, 120.0, 120.0).time_at(0.0);
        rig.run(0.01);
        let s = rig.snap().decks[1];
        assert_eq!((s.cue_point, s.position), (first, first));
    }

    #[test]
    fn initial_cue_moves_only_a_deck_as_it_was_loaded() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.load(1, 120.0, 120.0);
        rig.deck(1, DeckCmd::Play(Set::On));
        rig.run(0.1);
        rig.deck(1, DeckCmd::Play(Set::Off));
        rig.run(0.01);
        let (played_at, played_cue) = (rig.pos(1), rig.snap().decks[1].cue_point);
        rig.events();
        let initial = |deck, generation, at| Command::InitialCue {
            deck: id(deck),
            generation,
            at,
        };
        // For a track the deck no longer has: ignored.
        rig.send(initial(0, 7, 4.0));
        rig.run(0.01);
        assert_ne!(rig.snap().decks[0].cue_point, 4.0);
        rig.send(initial(0, 1, 4.0));
        rig.send(initial(1, 1, 4.0));
        rig.run(0.01);
        let s = rig.snap();
        assert_eq!((s.decks[0].cue_point, s.decks[0].position), (4.0, 4.0));
        assert!(rig.events().iter().any(|e| matches!(e,
            EngineEvent::CueSet { deck, position, .. } if *deck == id(0) && *position == 4.0)));
        // Played since it was loaded: left alone.
        assert_eq!(
            (s.decks[1].cue_point, s.decks[1].position),
            (played_cue, played_at)
        );
        // A cue set by hand is never moved.
        rig.deck(0, DeckCmd::SetCue(Some(6.0)));
        rig.send(initial(0, 1, 2.0));
        rig.run(0.01);
        assert_eq!(rig.snap().decks[0].cue_point, 6.0);
        // Nor is a deck that was only moved.
        rig.load(1, 120.0, 120.0);
        rig.deck(1, DeckCmd::Seek(20.0));
        rig.send(initial(1, 1, 2.0));
        rig.run(0.01);
        let s = rig.snap().decks[1];
        assert!(s.cue_point != 2.0 && (s.position - 20.0).abs() < 1e-9);
    }

    #[test]
    fn headphones_get_only_cued_decks() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Pfl(Set::On));
        rig.master(MasterParam::HeadMix, 0.0); // cue bus only
        rig.run(0.5);
        let phones_peak = rig.out.chunks(4).map(|f| f[2].abs()).fold(0.0, f32::max);
        let master_peak = rig.out.chunks(4).map(|f| f[0].abs()).fold(0.0, f32::max);
        assert!(master_peak > 0.01 && phones_peak == 0.0);
    }

    #[test]
    fn sync_ignores_wobble_in_the_leaders_grid() {
        let mut rig = Rig::new();
        let follower = rig.load(1, 125.0, 125.0);
        // A 124 BPM leader whose analysed beats are each up to 8 ms off.
        let (audio, _) = demo(124.0, 124.0, 60.0, 9);
        let mut seed = 12345u64;
        let times: Vec<f64> = (0..120)
            .map(|i| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let jitter = ((seed >> 33) as f64 / (1u64 << 31) as f64 - 0.5) * 0.016;
                i as f64 * 60.0 / 124.0 + 0.1 + jitter
            })
            .collect();
        let positions = (0..120).map(|i| (i % 4 + 1) as u8).collect();
        let leader = Arc::new(Beatgrid::new(times, positions).unwrap());
        rig.send(Command::Load {
            deck: id(0),
            track: track(audio, Some(leader.clone()), 2),
        });
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(2.0);
        rig.deck(1, DeckCmd::Sync(Set::On));
        rig.deck(1, DeckCmd::Play(Set::On));
        rig.run(5.0); // settle
        let (mut lo, mut hi) = (f64::MAX, f64::MIN);
        let (mut slo, mut shi) = (f64::MAX, f64::MIN);
        for _ in 0..400 {
            rig.run(0.05);
            let s = rig.snap().decks[1];
            let bpm = s.bpm.unwrap();
            (lo, hi) = (lo.min(bpm), hi.max(bpm));
            (slo, shi) = (slo.min(s.speed), shi.max(s.speed));
        }
        assert!(hi - lo < 0.05, "BPM readout wanders {lo:.3}..{hi:.3}");
        assert!(shi / slo - 1.0 < 0.004, "speed wanders {slo:.4}..{shi:.4}");
        let err = phase_error(leader.beat_at(rig.pos(0)), follower.beat_at(rig.pos(1)));
        assert!(err.abs() < 0.03, "phase error {err} beats");
    }

    /// A paused synced deck must hold still while the leader plays (it used to swing
    /// its speed with every leader beat, and its waveform pulsed), and a playing one
    /// must show a steady tempo while it corrects phase.
    #[test]
    fn synced_follower_tempo_is_steady() {
        let mut rig = Rig::new();
        rig.load(0, 124.0, 124.0);
        rig.load(1, 126.0, 126.0);
        rig.deck(1, DeckCmd::Seek(10.3)); // off the leader's phase, so playing needs correcting
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Sync(Set::On));
        let range = |rig: &mut Rig, f: fn(&DeckSnap) -> f64| {
            let (mut lo, mut hi) = (f64::MAX, f64::MIN);
            for _ in 0..100 {
                rig.run(0.01);
                let v = f(&rig.snap().decks[1]);
                (lo, hi) = (lo.min(v), hi.max(v));
            }
            hi - lo
        };
        rig.run(0.5);
        let r = range(&mut rig, |d| d.speed);
        // (It used to swing by up to 4 %; what's left is beat times rounded to samples.)
        assert!(r < 1e-5, "paused speed moves by {r}");
        assert!(range(&mut rig, |d| d.tempo) < 1e-5, "paused tempo moves");
        assert!((rig.snap().decks[1].tempo - 124.0 / 126.0).abs() < 1e-5);
        rig.deck(1, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Nudge(0.01));
        rig.run(0.2);
        assert!(range(&mut rig, |d| d.tempo) < 1e-5, "playing tempo moves");
    }

    /// Nudging the leader (button or jog wheel) moves only the leader: a follower's
    /// speed and tempo (its waveform zoom) stay put.
    #[test]
    fn nudging_the_leader_leaves_followers_alone() {
        let mut rig = Rig::new();
        rig.load(0, 124.0, 124.0);
        rig.load(1, 126.0, 126.0);
        rig.deck(1, DeckCmd::Sync(Set::On));
        rig.run(0.5);
        let before = rig.snap().decks[1];
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(0, DeckCmd::Nudge(0.04));
        rig.run(0.5);
        let d = rig.snap().decks[1];
        assert!(
            (d.speed - before.speed).abs() < 1e-6,
            "follower speed {}",
            d.speed
        );
        assert!(
            (d.tempo - before.tempo).abs() < 1e-6,
            "follower tempo {}",
            d.tempo
        );
        rig.deck(0, DeckCmd::Nudge(0.0));
        rig.deck(
            0,
            DeckCmd::Bend {
                by: 0.05,
                at: Instant::now(),
            },
        );
        rig.run(0.05);
        let d = rig.snap().decks[1];
        assert!(
            (d.speed - before.speed).abs() < 1e-6,
            "follower speed {}",
            d.speed
        );
        assert!(
            (d.tempo - before.tempo).abs() < 1e-6,
            "follower tempo {}",
            d.tempo
        );
    }

    fn peaks(out: &[f32], channels: usize) -> Vec<f32> {
        (0..channels)
            .map(|c| out.chunks(channels).map(|f| f[c].abs()).fold(0.0, f32::max))
            .collect()
    }

    #[test]
    fn preview_plays_on_headphones_only() {
        let mut rig = Rig::new();
        let (audio, _) = demo(124.0, 124.0, 10.0, 5);
        rig.send(Command::Preview(PreviewCmd::Start {
            audio: Arc::new(audio),
            start: 1.0,
            gain: 1.0,
        }));
        rig.run(0.5);
        let p = peaks(&rig.out, 4);
        assert!(p[0] == 0.0 && p[1] == 0.0, "master silent: {p:?}");
        assert!(p[2] > 0.01 && p[3] > 0.01, "phones play: {p:?}");
        assert!(rig.snap().preview.playing);
        assert!((rig.snap().preview.position - 1.5).abs() < 0.02);
        rig.send(Command::Preview(PreviewCmd::Play(Set::Off)));
        rig.run(0.1);
        assert_eq!(peaks(&rig.out, 4)[2], 0.0, "paused");
        assert!(
            (rig.snap().preview.position - 1.5).abs() < 0.02,
            "keeps its place"
        );
        rig.send(Command::Preview(PreviewCmd::Seek(0.25)));
        rig.send(Command::Preview(PreviewCmd::Play(Set::On)));
        rig.run(0.25);
        assert!(peaks(&rig.out, 4)[2] > 0.01, "resumed");
        assert!(
            (rig.snap().preview.position - 0.5).abs() < 0.02,
            "from the seek"
        );
        rig.send(Command::Preview(PreviewCmd::Stop));
        rig.run(0.1);
        assert_eq!(peaks(&rig.out, 4)[2], 0.0);
        assert!(!rig.snap().preview.playing);
    }

    /// With the headphones going nowhere (a laptop's one pair), the preview plays on
    /// the main output instead, under the main level.
    #[test]
    fn preview_plays_on_main_when_headphones_are_off() {
        let mut rig = Rig::new();
        rig.send(Command::SetRouting(Routing::default_for(2)));
        let (audio, _) = demo(124.0, 124.0, 10.0, 5);
        rig.send(Command::Preview(PreviewCmd::Start {
            audio: Arc::new(audio),
            start: 1.0,
            gain: 1.0,
        }));
        let mut out = vec![0.0; 256 * 2];
        for _ in 0..40 {
            rig.r.process(&mut out, 2);
        }
        let p = peaks(&out, 2);
        assert!(p[0] > 0.01 && p[1] > 0.01, "main plays: {p:?}");
        rig.master(MasterParam::Gain, 0.0);
        for _ in 0..40 {
            rig.r.process(&mut out, 2);
        }
        assert_eq!(peaks(&out, 2), vec![0.0, 0.0], "under the main level");
    }

    #[test]
    fn meters_follow_gain_and_eq() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.5);
        let flat = rig.snap().decks[0].vu;
        assert!(flat > 0.01, "meter moves: {flat}");
        assert!(rig.snap().mixer.vu_main[0] > 0.01);
        // Killing all three bands silences the channel; its meter falls away.
        for band in [EQ_LOW, EQ_MID, EQ_HIGH] {
            rig.channel(0, ChannelParam::Eq(band), 0.0);
        }
        rig.run(3.0);
        assert!(rig.snap().decks[0].vu < flat * 0.01);
        assert!(peaks(&rig.out, 4)[0] < 0.001);
        assert_eq!(rig.snap().decks[0].eq[EQ_MID], 0.0);
    }

    #[test]
    fn head_mix_at_master_plays_the_master_with_another_deck_cued() {
        // Deck 1 on air; deck 2 cued with its fader down; the mix all the way to master.
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 5.0, sine(330.0));
        load_fn(&mut rig, 1, 5.0, sine(550.0));
        rig.channel(1, ChannelParam::Volume, 0.0);
        rig.deck(1, DeckCmd::Pfl(Set::On));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Play(Set::On));
        rig.master(MasterParam::HeadMix, 1.0);
        rig.run(0.5);
        let p = peaks(&rig.out, 4);
        assert!(p[0] > 0.1, "the master has deck 1: {p:?}");
        assert!(
            (p[2] - p[0]).abs() < 0.02,
            "the headphones hear the master: {p:?}"
        );
    }

    /// A DDJ-400 blends the headphones itself: earshot's headphones carry only the
    /// cued deck, whatever its own head mix and master cue say, and the master only
    /// what's on air.
    #[test]
    fn phones_cue_only_carries_just_the_cued_decks() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 5.0, sine(330.0));
        load_fn(&mut rig, 1, 5.0, sine(550.0));
        rig.send(Command::PhonesCueOnly(true));
        // Deck 1 on air; deck 2 cued with its fader down; a mix and master cue left
        // on from before.
        rig.channel(1, ChannelParam::Volume, 0.0);
        rig.deck(1, DeckCmd::Pfl(Set::On));
        rig.master(MasterParam::HeadMix, 1.0);
        rig.send(Command::MasterCue(Set::On));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Play(Set::On));
        rig.run(0.5);
        let both = peaks(&rig.out, 4);
        assert!(both[0] > 0.1, "the master has deck 1: {both:?}");
        assert!(both[2] > 0.1, "the headphones have deck 2: {both:?}");
        // Deck 2 alone in the headphones: they stay as loud with deck 1 stopped, and
        // go silent with deck 2's cue off.
        rig.deck(0, DeckCmd::Play(Set::Off));
        rig.run(0.5);
        let alone = peaks(&rig.out, 4);
        assert!(alone[0] < 0.001, "nothing on air: {alone:?}");
        assert!(
            (alone[2] - both[2]).abs() < 0.02,
            "deck 2 only: {both:?} then {alone:?}"
        );
        rig.deck(1, DeckCmd::Pfl(Set::Off));
        rig.run(0.5);
        assert!(peaks(&rig.out, 4)[2] < 0.001, "nothing cued: silent");
    }

    #[test]
    fn master_cue_adds_the_master_to_the_cue_side() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.master(MasterParam::HeadMix, 1.0); // all master side
        rig.run(0.3);
        assert_eq!(
            peaks(&rig.out, 4)[2],
            0.0,
            "nothing cued: silent, whatever the mix"
        );
        rig.master(MasterParam::HeadMix, 0.0); // the cue side only
        // Over a second, so each reading spans two beats of the track.
        let heard = |rig: &mut Rig| {
            rig.run(1.0);
            peaks(&rig.out, 4)[2]
        };
        rig.deck(0, DeckCmd::Pfl(Set::On));
        let channel = heard(&mut rig);
        rig.deck(0, DeckCmd::Pfl(Set::Off));
        rig.send(Command::MasterCue(Set::On));
        let master = heard(&mut rig);
        assert!(rig.snap().mixer.master_cue);
        rig.deck(0, DeckCmd::Pfl(Set::On));
        let both = heard(&mut rig);
        assert!(channel > 0.01 && master > 0.01, "{channel} {master}");
        // As on a DJ mixer, both add up at full level.
        assert!(
            both > channel.max(master) * 1.2,
            "{both} vs {channel} / {master}"
        );
        rig.send(Command::MasterCue(Set::Toggle));
        rig.run(0.05);
        assert!(!rig.snap().mixer.master_cue);
    }

    #[test]
    fn master_gain_balance_and_head_mix() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Pfl(Set::On)); // cue bus silent
        rig.master(MasterParam::Balance, 1.0); // right only
        rig.master(MasterParam::HeadMix, 0.0); // cue bus only
        rig.run(0.5);
        let p = peaks(&rig.out, 4);
        assert!(p[0] == 0.0 && p[1] > 0.01, "balance: {p:?}");
        assert_eq!(p[2], 0.0, "headphones hear only the (silent) cue bus");
        // Head mix fully to main: the headphones hear the master mix.
        rig.master(MasterParam::HeadMix, 1.0);
        rig.run(0.2);
        assert!(peaks(&rig.out, 4)[2] > 0.01);
        // Main gain 0 silences the main output but not the headphones.
        rig.master(MasterParam::Gain, 0.0);
        rig.run(0.2);
        let p = peaks(&rig.out, 4);
        assert!(p[0] == 0.0 && p[1] == 0.0 && p[2] > 0.01, "{p:?}");
        assert_eq!(rig.snap().mixer.master_gain, 0.0);
    }

    #[test]
    fn routing_moves_and_splits_buses() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(1, DeckCmd::Pfl(Set::On)); // headphones hear nothing
        rig.master(MasterParam::HeadMix, 0.0); // cue bus only
        // A laptop's one stereo pair, split: master on the right, headphones on the left.
        rig.send(Command::SetRouting(Routing {
            master: Out::Mono(1),
            phones: Out::Mono(0),
        }));
        let mut out = vec![0.0; 256 * 2];
        for _ in 0..80 {
            rig.r.process(&mut out, 2);
        }
        let p = peaks(&out, 2);
        assert!(p[0] == 0.0 && p[1] > 0.01, "{p:?}");
        // Off means silent; a pair the device lacks is skipped.
        rig.send(Command::SetRouting(Routing {
            master: Out::Stereo(2),
            phones: Out::Off,
        }));
        for _ in 0..4 {
            rig.r.process(&mut out, 2);
        }
        assert_eq!(peaks(&out, 2), vec![0.0, 0.0]);
    }

    // ---- N decks, ids, events, snapshots, restore ---------------------------------

    /// Master level (left) of a steady tone once it has settled.
    fn level(rig: &mut Rig) -> f32 {
        rig.run(0.2);
        peaks(&rig.out, 4)[0]
    }

    #[test]
    fn the_sharp_crossfader_is_full_both_sides_in_the_centre() {
        let g = |x, side| xf_gain(XfCurve::Sharp, x, side);
        assert_eq!((g(0.0, 0), g(0.0, 1)), (1.0, 1.0));
        assert_eq!((g(-1.0, 0), g(1.0, 1)), (1.0, 1.0));
        assert!(g(1.0, 0).abs() < 1e-12 && g(-1.0, 1).abs() < 1e-12);
        assert!(
            (g(0.5, 0) - 0.5f64.sqrt()).abs() < 1e-12,
            "halfway over: -3 dB"
        );
    }

    #[test]
    fn the_constant_power_crossfader_keeps_the_total_power() {
        let g = |x, side| xf_gain(XfCurve::ConstantPower, x, side);
        let h = 0.5f64.sqrt();
        assert!(
            (g(0.0, 0) - h).abs() < 1e-12 && (g(0.0, 1) - h).abs() < 1e-12,
            "-3 dB each"
        );
        assert!((g(-1.0, 0) - 1.0).abs() < 1e-12 && g(-1.0, 1).abs() < 1e-12);
        assert!((g(1.0, 1) - 1.0).abs() < 1e-12 && g(1.0, 0).abs() < 1e-12);
        for x in [-0.8, -0.3, 0.2, 0.7] {
            assert!((g(x, 0).powi(2) + g(x, 1).powi(2) - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn four_decks_mix_through_their_crossfader_sides() {
        let mut rig = Rig::with_decks(4);
        // Tones on decks 3 (on the left by default) and 4 (set to thru).
        load_fn(&mut rig, 2, 5.0, sine(330.0));
        load_fn(&mut rig, 3, 5.0, sine(550.0));
        rig.deck(3, DeckCmd::Crossfader(XfSide::Thru));
        for d in [2, 3] {
            rig.channel(d, ChannelParam::Volume, 0.0);
            rig.deck(d, DeckCmd::Play(Set::On));
        }
        assert_eq!(level(&mut rig), 0.0, "faders down");
        assert_eq!(rig.snap().decks[2].crossfader, XfSide::Left);
        assert_eq!(rig.snap().decks[3].crossfader, XfSide::Thru);

        // Deck 3 alone: heard in the middle, full hard left, gone hard right.
        rig.channel(2, ChannelParam::Volume, 1.0);
        let middle = level(&mut rig);
        assert!(middle > 0.1, "{middle}");
        rig.master(MasterParam::Crossfader, -1.0);
        let full = level(&mut rig);
        assert!(full > middle, "{full} vs {middle}");
        rig.master(MasterParam::Crossfader, 1.0);
        assert!(level(&mut rig) < 1e-4);
        // Deck 4 on thru ignores the crossfader: as loud as deck 3 at full, either way.
        rig.channel(2, ChannelParam::Volume, 0.0);
        rig.channel(3, ChannelParam::Volume, 1.0);
        let thru = level(&mut rig);
        assert!((thru - full).abs() < 0.01, "{thru} vs {full}");
        rig.master(MasterParam::Crossfader, -1.0);
        assert!((level(&mut rig) - thru).abs() < 0.01);
    }

    #[test]
    fn hot_cues_on_a_stopped_deck_play_on_or_while_held() {
        let press = |rig: &mut Rig, press| rig.deck(0, DeckCmd::Hotcue { slot: 0, press });
        for (mode, plays_on) in [
            (HotcueMode::PlayOnPress, true),
            (HotcueMode::PlayWhileHeld, false),
        ] {
            let mut rig = Rig::new();
            rig.load(0, 120.0, 120.0);
            rig.send(Command::SetHotcueMode(mode));
            rig.deck(0, DeckCmd::Seek(1.0));
            press(&mut rig, Press::Down); // sets it at 1 s
            press(&mut rig, Press::Up);
            rig.deck(0, DeckCmd::Seek(0.0));
            rig.run(0.01);
            press(&mut rig, Press::Down);
            rig.run(0.2);
            assert!(rig.snap().decks[0].playing, "{mode:?}: plays while held");
            press(&mut rig, Press::Up);
            rig.run(0.05);
            let d = rig.snap().decks[0];
            assert_eq!(d.playing, plays_on, "{mode:?}: after letting go");
            if !plays_on {
                assert!(
                    (d.position - 1.0).abs() < 0.01,
                    "back to the cue: {}",
                    d.position
                );
            }
        }
    }

    /// A deck playing from 10 s with slip on.
    fn slipping_rig() -> Rig {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        // Hot cue 1 at 1 s.
        rig.deck(0, DeckCmd::Seek(1.0));
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Down,
            },
        );
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Up,
            },
        );
        rig.deck(0, DeckCmd::Slip(Set::On));
        rig.deck(0, DeckCmd::Seek(10.0));
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.01);
        rig
    }

    fn near(a: f64, b: f64, what: &str) {
        assert!((a - b).abs() < 0.03, "{what}: {a} isn't {b}");
    }

    #[test]
    fn slip_a_held_hot_cue_comes_back_to_where_the_track_got_to() {
        let mut rig = slipping_rig();
        let from = rig.pos(0);
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Down,
            },
        );
        rig.run(1.0);
        let d = rig.snap().decks[0];
        near(d.position, 2.0, "plays from the hot cue");
        near(d.slip_position.unwrap(), from + 1.0, "the track underneath");
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Up,
            },
        );
        rig.run(0.01);
        let d = rig.snap().decks[0];
        assert!(d.playing && d.slip_position.is_none(), "{d:?}");
        near(d.position, from + 1.0, "back where the track got to");
        // Slip off: a hot cue plays on from where it was pressed.
        rig.deck(0, DeckCmd::Slip(Set::Off));
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Down,
            },
        );
        rig.run(0.5);
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Up,
            },
        );
        rig.run(0.01);
        near(rig.pos(0), 1.5, "plays on from the hot cue");
    }

    #[test]
    fn slip_a_loop_a_pause_and_a_scratch_carry_on_underneath() {
        // A loop: on its exit, from where the track got to.
        let mut rig = slipping_rig();
        let from = rig.pos(0);
        rig.deck(0, DeckCmd::BeatLoop(1.0));
        rig.run(2.0);
        let d = rig.snap().decks[0];
        assert!(d.loop_active && d.position < from + 0.6, "{d:?}");
        rig.deck(0, DeckCmd::BeatLoop(1.0));
        rig.run(0.01);
        near(rig.pos(0), from + 2.0, "out of the loop");
        assert!(rig.snap().decks[0].slip_position.is_none());
        // A pause: on play, from where the track got to.
        let from = rig.pos(0);
        rig.deck(0, DeckCmd::Play(Set::Off));
        rig.run(1.0);
        let d = rig.snap().decks[0];
        assert!(!d.playing, "paused");
        near(d.position, from, "the sound stays");
        near(d.slip_position.unwrap(), from + 1.0, "the track plays on");
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(0.01);
        near(rig.pos(0), from + 1.0, "plays on from there");
        // A hand on the record.
        let from = rig.pos(0);
        rig.deck(0, DeckCmd::Hand(true));
        rig.run(1.0);
        rig.deck(0, DeckCmd::Hand(false));
        rig.run(0.01);
        near(rig.pos(0), from + 1.0, "let go");
        // A beat jump doesn't slip.
        let from = rig.pos(0);
        rig.deck(0, DeckCmd::BeatJump(4.0));
        rig.run(0.01);
        assert!(rig.snap().decks[0].slip_position.is_none());
        near(rig.pos(0), from + 2.0, "jumped");
    }

    #[test]
    fn slip_turned_off_stays_where_it_sounds_and_needs_a_playing_deck() {
        let mut rig = slipping_rig();
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Down,
            },
        );
        rig.run(0.5);
        rig.deck(0, DeckCmd::Slip(Set::Off));
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Up,
            },
        );
        rig.run(0.01);
        near(rig.pos(0), 1.5, "stays");
        // Paused: a held hot cue is a preview, as without slip.
        rig.deck(0, DeckCmd::Slip(Set::On));
        rig.deck(0, DeckCmd::Play(Set::Off));
        rig.deck(0, DeckCmd::Slip(Set::Off));
        rig.deck(0, DeckCmd::Slip(Set::On));
        rig.deck(0, DeckCmd::Seek(20.0));
        rig.run(0.01);
        assert!(rig.snap().decks[0].slip_position.is_none());
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 0,
                press: Press::Down,
            },
        );
        rig.run(0.5);
        assert!(rig.snap().decks[0].slip_position.is_none());
    }

    #[test]
    fn a_gated_hot_cue_plays_only_while_held() {
        let gate = |rig: &mut Rig, press| rig.deck(0, DeckCmd::HotcueGate { slot: 0, press });
        // Playing: back to the hot cue, waiting there.
        let mut rig = slipping_rig();
        rig.deck(0, DeckCmd::Slip(Set::Off));
        gate(&mut rig, Press::Down);
        rig.run(0.5);
        let d = rig.snap().decks[0];
        assert!(d.playing, "{d:?}");
        near(d.position, 1.5, "from the hot cue");
        // Again while held (another pad): from the hot cue again.
        gate(&mut rig, Press::Down);
        rig.run(0.25);
        near(rig.pos(0), 1.25, "again");
        gate(&mut rig, Press::Up);
        rig.run(0.25);
        let d = rig.snap().decks[0];
        assert!(!d.playing, "{d:?}");
        near(d.position, 1.0, "back to the hot cue");
        // Stopped: the same.
        gate(&mut rig, Press::Down);
        rig.run(0.5);
        assert!(rig.snap().decks[0].playing);
        gate(&mut rig, Press::Up);
        rig.run(0.05);
        assert!(!rig.snap().decks[0].playing);
        near(rig.pos(0), 1.0, "back to the hot cue");
        // Slip on and playing: on from where the track got to.
        let mut rig = slipping_rig();
        let from = rig.pos(0);
        gate(&mut rig, Press::Down);
        rig.run(0.5);
        gate(&mut rig, Press::Down);
        rig.run(0.5);
        near(rig.pos(0), 1.5, "again, slipping");
        gate(&mut rig, Press::Up);
        rig.run(0.01);
        let d = rig.snap().decks[0];
        assert!(d.playing && d.slip_position.is_none(), "{d:?}");
        near(d.position, from + 1.0, "where the track got to");
        // An empty hot cue: nothing.
        rig.deck(
            0,
            DeckCmd::HotcueGate {
                slot: 5,
                press: Press::Down,
            },
        );
        rig.run(0.01);
        assert_eq!(rig.snap().decks[0].hotcues[5], None);
    }

    #[test]
    fn muting_a_stem_sets_its_level_to_zero_and_unmuting_to_one() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        let level = |rig: &mut Rig| {
            rig.run(0.01);
            rig.snap().decks[0].stem_level[2]
        };
        rig.deck(
            0,
            DeckCmd::StemLevel {
                stem: 2,
                level: 0.4,
            },
        );
        assert_eq!(level(&mut rig), 0.4);
        // Already unmuted: the level stays.
        rig.deck(
            0,
            DeckCmd::StemMute {
                stem: 2,
                set: Set::Off,
            },
        );
        assert_eq!(level(&mut rig), 0.4);
        rig.deck(
            0,
            DeckCmd::StemMute {
                stem: 2,
                set: Set::Toggle,
            },
        );
        assert_eq!(level(&mut rig), 0.0);
        // Dragging the level back up is an unmute.
        rig.deck(
            0,
            DeckCmd::StemLevel {
                stem: 2,
                level: 0.3,
            },
        );
        assert_eq!(level(&mut rig), 0.3);
        rig.deck(
            0,
            DeckCmd::StemMute {
                stem: 2,
                set: Set::On,
            },
        );
        rig.deck(
            0,
            DeckCmd::StemMute {
                stem: 2,
                set: Set::Toggle,
            },
        );
        assert_eq!(level(&mut rig), 1.0);
    }

    #[test]
    fn decks_past_the_live_count_are_ignored() {
        assert!(DeckId::new(MAX_DECKS).is_none());
        assert_eq!(DeckId::first(9).count(), MAX_DECKS);
        let mut rig = Rig::new(); // decks 3 and 4 exist but aren't live
        let (audio, _) = demo(120.0, 120.0, 5.0, 1);
        rig.send(Command::Load {
            deck: id(3),
            track: track(audio, None, 5),
        });
        rig.deck(3, DeckCmd::Play(Set::On));
        rig.deck(
            3,
            DeckCmd::Hotcue {
                slot: 200,
                press: Press::Down,
            },
        );
        rig.deck(2, DeckCmd::BeatJump(4.0));
        rig.channel(3, ChannelParam::Eq(9), 0.0);
        rig.send(Command::SetSyncLeader(Some(id(3))));
        rig.run(0.1);
        let s = rig.snap();
        assert_eq!(s.decks_live, 2);
        assert_eq!(s.live().len(), 2);
        assert_eq!(s.decks[3], DeckSnap::default());
        assert_eq!(s.mixer.sync_leader, None);
        // The track went to the garbage ring, not freed on the audio thread.
        assert!(matches!(rig.garbage.pop(), Ok(Garbage::Track(_))));
        // A bad hot cue slot or EQ band on a live deck is ignored too.
        rig.load(0, 120.0, 120.0);
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: HOTCUES as u8,
                press: Press::Down,
            },
        );
        rig.deck(0, DeckCmd::HotcueClear(250));
        rig.channel(0, ChannelParam::Eq(3), 0.0);
        rig.run(0.01);
        assert_eq!(rig.snap().decks[0].hotcues, [None; HOTCUES]);
        assert_eq!(rig.snap().decks[0].eq, [1.0; 3]);
    }

    #[test]
    fn sync_follows_the_chosen_leader() {
        let mut rig = Rig::with_decks(3);
        rig.load(0, 120.0, 120.0);
        rig.load(1, 126.0, 126.0);
        rig.load(2, 130.0, 130.0);
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.deck(2, DeckCmd::Sync(Set::On));
        rig.run(0.1);
        // Left to itself it follows the deck that's playing without sync.
        assert_eq!(rig.snap().decks[2].following, Some(id(0)));
        assert!((rig.snap().decks[2].bpm.unwrap() - 120.0).abs() < 0.01);
        // Choose deck 2 (stopped) as leader: deck 3 follows it instead.
        rig.send(Command::SetSyncLeader(Some(id(1))));
        rig.run(0.1);
        let s = rig.snap();
        assert_eq!(s.mixer.sync_leader, Some(id(1)));
        assert_eq!(s.decks[2].following, Some(id(1)));
        assert!((s.decks[2].bpm.unwrap() - 126.0).abs() < 0.01);
        // The leader itself follows nobody, even with sync on.
        rig.deck(1, DeckCmd::Sync(Set::On));
        rig.run(0.1);
        assert_eq!(rig.snap().decks[1].following, None);
        assert!((rig.snap().decks[1].bpm.unwrap() - 126.0).abs() < 0.01);
    }

    #[test]
    fn toggles_resolve_on_the_audio_thread() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        // Two quick presses land in the same block: back where it started.
        for _ in 0..2 {
            rig.deck(0, DeckCmd::Keylock(Set::Toggle));
            rig.deck(0, DeckCmd::Pfl(Set::Toggle));
        }
        rig.deck(0, DeckCmd::Quantize(Set::Toggle));
        rig.deck(0, DeckCmd::Play(Set::Toggle));
        rig.run(0.01);
        let s = rig.snap().decks[0];
        assert!(s.keylock && !s.pfl && !s.quantize && s.playing);
        rig.deck(0, DeckCmd::TempoRangeNext);
        rig.deck(0, DeckCmd::TempoRangeNext);
        rig.run(0.01);
        assert_eq!(
            rig.snap().decks[0].range,
            TempoRange::default().next().next()
        );
    }

    #[test]
    fn every_command_ring_is_drained() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0);
        assert_eq!(rig.spare.len(), COMMAND_RINGS - 1);
        // Another thread's ring (MIDI's, say) alongside the main one.
        let c = Command::Deck(id(0), DeckCmd::Keylock(Set::Off));
        assert!(rig.spare[0].push(c).is_ok());
        rig.deck(0, DeckCmd::Pfl(Set::On));
        rig.run(0.01);
        let s = rig.snap().decks[0];
        assert!(!s.keylock && s.pfl);
    }

    #[test]
    fn events_carry_the_tracks_generation() {
        let mut rig = Rig::new();
        load_fn(&mut rig, 0, 0.5, sine(440.0));
        rig.deck(0, DeckCmd::Seek(0.1));
        rig.deck(
            0,
            DeckCmd::Hotcue {
                slot: 2,
                press: Press::Down,
            },
        );
        rig.deck(0, DeckCmd::BeatLoop(1.0));
        rig.deck(0, DeckCmd::BeatLoop(1.0)); // and off again
        rig.deck(0, DeckCmd::Play(Set::On));
        rig.run(1.0);
        let ev = rig.events();
        assert!(
            ev.iter().all(|e| e.deck() == id(0) && e.generation() == 1),
            "{ev:?}"
        );
        assert_eq!(
            ev[0],
            EngineEvent::Loaded {
                deck: id(0),
                generation: 1
            }
        );
        assert!(ev.iter().any(|e| matches!(
            e,
            EngineEvent::HotcueSet { slot: 2, position: Some(p), .. } if (p - 0.1).abs() < 1e-9
        )));
        assert!(ev.iter().any(|e| matches!(e, EngineEvent::LoopSet { .. })));
        let at = |want: fn(&EngineEvent) -> bool| ev.iter().position(want).unwrap();
        let started = at(|e| matches!(e, EngineEvent::Started { .. }));
        let ended = at(|e| matches!(e, EngineEvent::TrackEnded { .. }));
        let stopped = at(|e| matches!(e, EngineEvent::Stopped { .. }));
        assert!(started < ended && ended < stopped, "{ev:?}");
    }

    #[test]
    fn stale_grids_are_ignored() {
        let mut rig = Rig::new();
        rig.load(0, 120.0, 120.0); // generation 1
        let other = Arc::new(Beatgrid::constant(90.0, 0.0, 60.0).unwrap());
        rig.send(Command::SetGrid {
            deck: id(0),
            generation: 0,
            grid: Some(other.clone()),
        });
        rig.run(0.01);
        assert!((rig.snap().decks[0].bpm.unwrap() - 120.0).abs() < 1e-6);
        rig.send(Command::SetGrid {
            deck: id(0),
            generation: 1,
            grid: Some(other),
        });
        rig.run(0.01);
        assert!((rig.snap().decks[0].bpm.unwrap() - 90.0).abs() < 1e-6);
    }

    /// Each snapshot describes one track: its generation, id and length agree, even
    /// while loads keep landing.
    #[test]
    fn snapshots_never_mix_two_tracks() {
        let mut rig = Rig::new();
        let silent = |secs: f64, generation: u64| {
            let audio = TrackAudio {
                samples: vec![0.0; (secs * SR as f64) as usize * 2],
                sample_rate: SR,
            };
            track(audio, None, generation)
        };
        let reader = rig.monitor.clone();
        for generation in 1..100u64 {
            let secs = generation as f64 / 10.0;
            rig.send(Command::Load {
                deck: id(0),
                track: silent(secs, generation),
            });
            rig.r.process(&mut rig.out, 4);
            while rig.garbage.pop().is_ok() {}
            let s = reader.snapshot().decks[0];
            assert_eq!(s.generation, generation);
            assert_eq!(s.track_id, Some(generation as i64 * 10));
            assert!((s.duration - secs).abs() < 1e-4);
        }
    }

    #[test]
    fn restore_puts_everything_back() {
        let mut rig = Rig::with_decks(3);
        let (audio, grid) = demo(120.0, 120.0, 60.0, 4);
        let loaded = Arc::new(LoadedTrack {
            track_id: 77,
            generation: 9,
            audio: Arc::new(audio),
            grid: Some(Arc::new(grid)),
            cues: CueSet {
                main: Some(2.0),
                hot: [Some(1.0), None, None, Some(8.0), None, None, None, None],
            },
            auto_gain: 0.5,
        });
        rig.send(Command::Load {
            deck: id(1),
            track: loaded.clone(),
        });
        rig.load(0, 124.0, 124.0);
        rig.load(2, 126.0, 126.0);
        rig.deck(1, DeckCmd::Seek(20.0));
        rig.deck(
            1,
            DeckCmd::Hotcue {
                slot: 5,
                press: Press::Down,
            },
        );
        rig.deck(1, DeckCmd::BeatLoop(8.0));
        rig.deck(1, DeckCmd::Keylock(Set::On));
        rig.deck(1, DeckCmd::TempoRange(TempoRange::Sixteen));
        rig.deck(1, DeckCmd::Rate(0.05));
        rig.deck(1, DeckCmd::Pfl(Set::On));
        rig.deck(1, DeckCmd::Crossfader(XfSide::Thru));
        rig.channel(1, ChannelParam::Eq(EQ_LOW), 0.0);
        rig.channel(1, ChannelParam::Filter, 0.4);
        rig.channel(1, ChannelParam::Trim, 1.5);
        rig.channel(1, ChannelParam::Volume, 0.7);
        rig.deck(2, DeckCmd::Quantize(Set::Off));
        rig.deck(2, DeckCmd::Sync(Set::On));
        rig.master(MasterParam::Crossfader, 0.3);
        rig.master(MasterParam::HeadMix, 0.2);
        rig.send(Command::SetSyncLeader(Some(id(1))));
        rig.run(0.1);
        let before = rig.snap();
        assert_eq!(before.decks[1].hotcues[0], Some(1.0), "the track's cues");
        assert!(before.decks[1].hotcues[5].is_some());

        // A new renderer (as after an audio device restart) gets it all back, except
        // deck 1, whose track isn't sent.
        let mut state = before.state();
        state.decks[1].track = Some(loaded);
        let (audio, grid) = demo(126.0, 126.0, 60.0, 3);
        state.decks[2].track = Some(track(audio, Some(Arc::new(grid)), 1));
        let mut fresh = Rig::with_decks(3);
        fresh.send(Command::Restore(Box::new(state)));
        fresh.run(0.1);
        let after = fresh.snap();
        let same = |s: &DeckSnap| DeckSnap { vu: 0.0, ..*s };
        for d in 1..3 {
            assert_eq!(same(&after.decks[d]), same(&before.decks[d]), "deck {d}");
        }
        assert_eq!(after.decks[1].auto_gain, 0.5);
        assert_eq!(after.decks[0].track_id, None);
        let mixer = |m: MixerSnap| MixerSnap {
            vu_main: [0.0; 2],
            limiting: 0.0,
            ..m
        };
        assert_eq!(mixer(after.mixer), mixer(before.mixer));
        // The state box went to the garbage ring.
        assert!(
            std::iter::from_fn(|| fresh.garbage.pop().ok()).any(|g| matches!(g, Garbage::State(_)))
        );
    }

    /// `secs` of a constant `level` on both channels.
    fn flat(level: f32, secs: f64) -> Arc<TrackAudio> {
        Arc::new(TrackAudio {
            samples: vec![level; 2 * (secs * SR as f64) as usize],
            sample_rate: SR,
        })
    }

    fn sample(i: usize) -> crate::sampler::SampleSlot {
        crate::sampler::SampleSlot::new(i).unwrap()
    }

    #[test]
    fn the_sampler_plays_into_the_master_with_the_decks() {
        use crate::sampler::SamplerCmd;
        let mut rig = Rig::new();
        rig.send(Command::Sampler(SamplerCmd::Load {
            slot: sample(0),
            audio: Some(flat(0.3, 1.0)),
        }));
        rig.send(Command::Sampler(SamplerCmd::Load {
            slot: sample(8),
            audio: Some(flat(0.2, 1.0)),
        }));
        rig.run(0.05);
        assert!(
            peaks(&rig.out, 4).iter().all(|p| *p == 0.0),
            "loaded, not played"
        );
        assert!(rig.snap().sampler[0].loaded && !rig.snap().sampler[0].playing);
        // One slot, with no deck loaded at all: on the master, not the headphones.
        rig.send(Command::Sampler(SamplerCmd::Play(sample(0))));
        rig.run(0.1);
        let one = peaks(&rig.out, 4);
        assert!(
            (one[0] - 0.3).abs() < 0.01 && (one[1] - 0.3).abs() < 0.01,
            "{one:?}"
        );
        assert!(one[2] == 0.0 && one[3] == 0.0, "nothing cued: {one:?}");
        assert!(rig.snap().sampler[0].playing);
        // Two at once add up.
        rig.send(Command::Sampler(SamplerCmd::Play(sample(8))));
        rig.run(0.1);
        let two = peaks(&rig.out, 4);
        assert!((two[0] - 0.5).abs() < 0.01, "{two:?}");
        // With the master in the headphones, they're there too.
        rig.send(Command::MasterCue(Set::On));
        rig.master(MasterParam::HeadMix, 1.0);
        rig.run(0.1);
        assert!(peaks(&rig.out, 4)[2] > 0.3);
        // Under the master level.
        rig.master(MasterParam::Gain, 0.0);
        rig.run(0.2);
        assert!(peaks(&rig.out, 4)[0] < 1e-3);
        // SHIFT + pad stops it; the other plays out its second.
        rig.send(Command::Sampler(SamplerCmd::Stop(sample(0))));
        rig.run(0.05);
        assert!(!rig.snap().sampler[0].playing && rig.snap().sampler[8].playing);
        rig.run(1.0);
        assert!(!rig.snap().sampler[8].playing, "once through");
    }

    #[test]
    fn a_replaced_sample_is_freed_off_the_audio_thread() {
        use crate::sampler::SamplerCmd;
        let mut rig = Rig::new();
        let first = flat(0.3, 0.5);
        for audio in [Some(first.clone()), Some(flat(0.1, 0.5)), None] {
            rig.send(Command::Sampler(SamplerCmd::Load {
                slot: sample(15),
                audio,
            }));
        }
        rig.run(0.01);
        // Both sounds that were taken out came back on the garbage ring.
        assert!(matches!(rig.garbage.pop(), Ok(Garbage::Audio(a)) if Arc::ptr_eq(&a, &first)));
        assert!(matches!(rig.garbage.pop(), Ok(Garbage::Audio(_))));
        assert!(rig.garbage.pop().is_err());
        assert_eq!(Arc::strong_count(&first), 1, "the renderer let go of it");
        assert!(!rig.snap().sampler[15].loaded);
    }

    #[test]
    fn restore_puts_the_sampler_back() {
        use crate::sampler::{SampleState, SamplerCmd};
        let mut rig = Rig::new();
        rig.send(Command::Sampler(SamplerCmd::Volume(sample(2), 0.5)));
        rig.send(Command::Sampler(SamplerCmd::Loop(sample(2), Set::On)));
        rig.run(0.01);
        // The settings come from the snapshot; the sound is put back in.
        let mut st = rig.snap().state();
        assert!(st.sampler[2].looping && st.sampler[2].volume == 0.5);
        assert!(st.sampler[2].audio.is_none());
        st.sampler[2].audio = Some(flat(0.4, 0.02));
        st.sampler[3] = SampleState {
            audio: Some(flat(0.1, 1.0)),
            ..SampleState::default()
        };
        let mut fresh = Rig::new();
        fresh.send(Command::Restore(Box::new(st)));
        fresh.send(Command::Sampler(SamplerCmd::Play(sample(2))));
        fresh.run(0.2);
        let s = fresh.snap().sampler;
        assert!(
            s[2].loaded && s[2].looping && s[2].playing,
            "still going round"
        );
        assert!((s[2].volume - 0.5).abs() < 1e-9);
        assert!(s[3].loaded && !s[3].looping && s[3].volume == 1.0);
        // 0.4 at half volume: a quarter gain.
        let p = peaks(&fresh.out, 4);
        assert!((p[0] - 0.1).abs() < 0.01, "{p:?}");
    }
}
