//! The one set of things the app can be asked to do. Every input (on-screen controls,
//! the keymap, MIDI) produces [`Command`]s, and [`dispatch`] carries them out.
//!
//! Commands the engine can take as they are ([`direct`]) can go straight to it on a
//! thread's own ring ([`Lane`]): that's how MIDI reaches the engine without the player
//! lock. The rest need app state (a deck's beat jump step, the library's selection)
//! and run on the UI thread.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_engine::{
    Command as EngineCommand, CommandSender, DeckCmd as EngineCmd, DeckId, FxCmd, LEAD_IN, ParamId,
    Routing, Set,
};

use super::bus::{LOOP_SIZES, step_size};
use super::collections::{CollectionCmd, FlowCmd};
use super::edit::EditCmd;
use super::export::ExportCmd;
use super::external::ExternalCmd;
use super::index::LibraryCmd;
use super::player::{self, AudioSettings, GridOp, Player};
use super::store::{Memory, Store, StoreCmd};
use super::tempo_lock::TempoLockCmd;
use super::track::TrackId;

#[derive(Debug, Clone)]
pub enum Command {
    Deck(DeckId, DeckCmd),
    /// A knob or fader: EQ, volume, crossfader, …
    Param(ParamId, f64),
    /// An effect unit (0-based).
    Fx(usize, FxCmd),
    /// Which effect an effect unit runs (the UI builds it and hands it to the engine).
    FxEffect(usize, super::effects::Pick),
    /// Run this effect on an effect unit, numbered so (the lab's draft, as it's
    /// edited).
    FxPatch(usize, u32, Box<earshot_engine::Patch>),
    /// Save, delete or re-read the user's effects.
    Effects(super::effects::EffectsCmd),
    Mixer(MixerCmd),
    Audio(AudioCmd),
    /// The headphone preview of a library track.
    Preview(PreviewCmd),
    /// The sampler's slots (`core::sampler`): playing and stopping go straight to
    /// the engine; the UI runs the rest (it keeps the bank).
    Sampler(super::sampler::SamplerCmd),
    View(ViewCmd),
    App(AppCmd),
    /// Library tracks: load, analyse, library folders. Run by the UI, like `View`.
    Library(LibraryCmd),
    /// Crates, playlists, smart playlists, Flows and their folders.
    Collection(CollectionCmd),
    /// A new playlist, crate or folder, from the Browse pane's tree: shown and named
    /// there, not in the main browser.
    NewInBrowse(CollectionCmd),
    /// The Flow on the canvas.
    Flow(FlowCmd),
    /// Other DJ programs' libraries: find, read, import. Run by the UI, like `Library`.
    External(ExternalCmd),
    /// Writing to other DJ programs' libraries and sticks. Run by the UI, like `Library`.
    Export(ExportCmd),
    /// Bucket sources (`core::bucket`): add, read again, download. Run by the UI, like
    /// `Library`.
    Bucket(super::bucket::BucketCmd),
    /// The tempo lock tool (`TempoLock::run`). Run by the UI, like `Library`.
    TempoLock(TempoLockCmd),
    /// The stems tool (`Stems::run`). Run by the UI, like `Library`.
    Stems(crate::core::stems::StemsCmd),
    /// The Trim tool. Run by the UI, like `Library`.
    Trim(crate::core::trim::TrimCmd),
    /// Metadata, ratings, tags and collection edits, which can be undone. Run by the
    /// UI (it keeps the undo history), like `Library`.
    Edit(EditCmd),
    /// Take back the last edit (`core::edit::History`).
    Undo,
    Redo,
}

#[derive(Debug, Clone)]
pub enum DeckCmd {
    /// Straight to the engine.
    Engine(EngineCmd),
    /// Beat jump by the deck's step.
    Jump {
        forward: bool,
    },
    /// The size the deck's beat jump buttons (and `beat_jump size`) jump by.
    SetJumpSize(f64),
    /// The loop button: end the loop (whatever its size by now), or start one of the
    /// deck's loop size.
    LoopButton,
    /// Scale the loop by this, or the next loop's size when not looping.
    ScaleLoop(f64),
    /// Go this far through the track (0..1; below 0 is the lead-in).
    SeekFraction(f64),
    Grid(GridOp),
    /// Put a library track on the deck. The UI runs it (it shows the track at once).
    Load(i64),
    /// Set the cue point at the playhead and put the playhead on it: snapped to the
    /// beat when quantising, so then the playhead moves to the beat.
    SetCue,
    /// Save the cue point (or the loop while looping) as a memory cue.
    SaveMemory,
    /// Go to a memory cue (it becomes the cue point) or start a memory loop.
    RecallMemory(Memory),
    /// CUE/LOOP CALL: go to the memory cue before (`forward` false) or after the
    /// playhead; while looping, halve (double) the loop instead. The UI finds the cue
    /// (it has the list).
    CallMemory {
        forward: bool,
    },
    /// Delete the memory cue or loop just called: the one at the cue point (or the
    /// loop playing). The UI finds it.
    DeleteCalledMemory,
    /// Forget one of the loaded track's memory cues.
    DeleteMemory(i64),
    /// Make one of the loaded track's memory loops its active loop, or not.
    SetLoopActive(i64, bool),
    /// SHIFT + RELOOP/EXIT: switch the active loop on or off for the memory loop just
    /// called (the one playing), or else the one nearest the playhead. The UI finds it.
    ToggleActiveLoop,
    /// Name one of the loaded track's memory cues (`None` clears it).
    SetMemoryLabel(i64, Option<String>),
    /// Colour one of the loaded track's memory cues (0xRRGGBB; `None`: the default).
    SetMemoryColor(i64, Option<u32>),
    /// Name a hot cue of the loaded track (`None` clears it).
    SetHotcueLabel(u8, Option<String>),
}

#[derive(Debug, Clone, Copy)]
pub enum MixerCmd {
    /// The deck synced decks follow (`None`: each picks one).
    SyncLeader(Option<DeckId>),
    /// Master cue: the master mix on the headphones' cue side.
    MasterCue(earshot_engine::Set),
    /// The headphones carry only the cued decks (the controller blends them).
    PhonesCueOnly(bool),
}

#[derive(Debug, Clone)]
pub enum AudioCmd {
    /// Restart audio with another device or buffer size. The UI runs it (it keeps the
    /// settings and shows the result).
    Restart(AudioSettings),
    /// Change where the master and headphone buses go, live.
    Route(Routing),
    /// The sound card stopped asking for audio for `quiet` (`core::audio_watch`):
    /// reopen it. `decks` is what they were doing, for the log.
    Stalled { quiet: Duration, decks: String },
}

#[derive(Debug, Clone, Copy)]
pub enum PreviewCmd {
    /// Play a track in the headphones, or pause / resume it if it's the one loaded.
    Toggle(i64),
    /// Move the preview of a track to this far in (0..1), starting it if needed.
    Seek(i64, f32),
    Stop(i64),
}

pub use super::view::ViewCmd;

/// The app's own housekeeping. Run by the UI.
#[derive(Debug, Clone)]
pub enum AppCmd {
    /// Close and reopen every MIDI input, e.g. after plugging the controller in.
    ReconnectMidi,
    /// Use the MIDI device `0` (a `controllers::device_key`) as the controller from
    /// now on, of those plugged in, and remember it. Refused while a deck plays:
    /// changing controller moves the audio to its sound card.
    UseController(String),
    /// Use mapping `mapping` (a `controllers::MappingId::key`) for the MIDI device
    /// `device` (a `controllers::device_key`) from now on, and remember it.
    UseMapping { device: String, mapping: String },
    /// Make PipeWire let go of the controller's sound card (turn its profile off),
    /// and play to the card.
    TakeControllerAudio,
    /// A display-only knob on the controller moved (it acts on the sound itself):
    /// show `control` at `value`, and keep earshot's own at its default.
    ControllerShows {
        control: super::bus::Control,
        value: f64,
    },
    /// A knob or fader on the controller is at `at`, but `control` hasn't taken it up
    /// yet (soft takeover: it will once the knob passes the control's value); `None`
    /// once it has. For the mark on screen.
    ControllerWaits {
        control: super::bus::Control,
        at: Option<f64>,
    },
    /// A tap on effect unit `unit`'s TAP button, at `at` (when the message came in):
    /// from the second tap on, the unit runs on the tapped tempo.
    FxTap { unit: usize, at: std::time::Instant },
    /// Forget the analysis failures counted so far.
    DismissFailures,
    /// Stop all background analysis (a deck's track carries on).
    StopAnalysis,
    /// Stop a background job (`core::jobs`), if it can be stopped.
    CancelJob(u64),
    /// Let this many background analysis workers run at once (and save it).
    BackgroundWorkers(usize),
    /// The stems cache's limit, GB (and save it). Applies at the next start.
    StemsCacheGb(f64),
    /// What hot cues do on a stopped deck (and save it).
    HotcueMode(earshot_engine::HotcueMode),
    /// The crossfader's curve (and save it).
    XfCurve(earshot_engine::XfCurve),
    /// Cue newly loaded tracks on their first beat, else at their start (and save it).
    CueFirstBeat(bool),
    /// Let a track load onto a playing deck, else refuse it (and save it).
    LoadWhilePlaying(bool),
    /// Quick-analyse tracks new to the library, or leave them unanalysed (and save it).
    QuickAnalyseNew(bool),
    /// Look for new and changed tracks when the app starts, or don't (and save it).
    ScanAtStart(bool),
    /// List other libraries' streaming tracks, greyed out, or leave them out (and
    /// save it).
    ShowStreaming(bool),
    /// What removing tracks from the library does with their files (and save it).
    OnRemove(super::settings::OnRemove),
    /// Read the user's keymap file again (the built-in one if there's none).
    ReloadKeymap,
    /// Count the tracks with stale analysis (answered with `Event::Stale`).
    CountStale,
    /// Re-analyse every track with stale analysis (`Analyser::queue_stale`).
    QueueStale,
    /// Write the built-in keymap to the user's keymap file, to edit (not over one
    /// that's there).
    CopyKeymap,
    /// Close a message in the bottom bar.
    DismissNotice(u64),
    /// Start recording the set (the master) to a WAV file, or stop and finish it.
    ToggleRecording,
    /// Where recordings go; `None`: the default, `~/Music/earshot_recordings`
    /// (`~/earshot_recordings` without a Music folder), and save it.
    RecordingsFolder(Option<std::path::PathBuf>),
    /// Ask for a folder for recordings (answered with `RecordingsFolder`).
    PickRecordingsFolder,
}

impl From<(DeckId, EngineCmd)> for Command {
    fn from((deck, c): (DeckId, EngineCmd)) -> Command {
        Command::Deck(deck, DeckCmd::Engine(c))
    }
}

/// The engine command, for commands the engine can take as they are; otherwise the
/// command back, for [`dispatch`]. (The error is the command itself, handed back
/// whole: boxing it would only add an allocation per command.)
#[allow(clippy::result_large_err)]
pub fn direct(cmd: Command) -> Result<EngineCommand, Command> {
    match cmd {
        Command::Deck(deck, DeckCmd::Engine(c)) => Ok(EngineCommand::Deck(deck, c)),
        Command::Param(p, v) => Ok(EngineCommand::Param(p, v)),
        Command::Fx(unit, cmd) => Ok(EngineCommand::Fx { unit, cmd }),
        Command::Mixer(MixerCmd::MasterCue(s)) => Ok(EngineCommand::MasterCue(s)),
        Command::Mixer(MixerCmd::PhonesCueOnly(on)) => Ok(EngineCommand::PhonesCueOnly(on)),
        Command::Sampler(c) => c.direct().ok_or(Command::Sampler(c)),
        other => Err(other),
    }
}

/// A thread's own command ring into the engine (see `Engine::sender`). The lock is only
/// shared with an audio restart, which puts the new engine's ring in.
///
/// While there's no engine (before audio starts, or while it reopens) commands wait,
/// the latest [`LANE_WAITING`] of them, and go to the next engine: a controller tells
/// earshot where its knobs are before audio starts.
#[derive(Clone, Default)]
pub struct Lane(Arc<Mutex<LaneInner>>);

#[derive(Default)]
struct LaneInner {
    sender: Option<CommandSender>,
    waiting: std::collections::VecDeque<EngineCommand>,
}

/// How many commands a [`Lane`] keeps while there's no engine.
pub const LANE_WAITING: usize = 512;

impl Lane {
    pub fn send(&self, cmd: EngineCommand) -> Result<(), String> {
        let mut l = self.0.lock().unwrap();
        match l.sender.as_mut() {
            Some(s) => s.send(cmd),
            None => {
                if l.waiting.len() == LANE_WAITING {
                    l.waiting.pop_front();
                }
                l.waiting.push_back(cmd);
                Ok(())
            }
        }
    }

    /// The engine's ring (`None`: it's gone); what waited goes to a new one.
    pub fn set(&self, sender: Option<CommandSender>) {
        let mut l = self.0.lock().unwrap();
        l.sender = sender;
        let LaneInner { sender, waiting } = &mut *l;
        if let Some(s) = sender {
            for cmd in waiting.drain(..) {
                if let Err(e) = s.send(cmd) {
                    eprintln!("MIDI: {e}");
                }
            }
        }
    }
}

/// Carry out a command for the decks, mixer or engine. Returns the ones that belong
/// A loop length in beats, as one of the loop sizes when it's within 2% of one
/// (a hand-set loop keeps its own).
fn nearest_loop_size(beats: f64) -> f64 {
    LOOP_SIZES
        .iter()
        .copied()
        .find(|s| (beats / s - 1.0).abs() < 0.02)
        .unwrap_or(beats)
}

/// to the UI (views, loads, previews and audio restarts) for it to run.
pub fn dispatch(player: &Player, store: &Store, cmd: Command) -> Result<Option<Command>, String> {
    let cmd = match direct(cmd) {
        Ok(c) => return player.lock().unwrap().send(c).map(|_| None),
        Err(cmd) => cmd,
    };
    let (deck, cmd) = match cmd {
        Command::Deck(deck, c) => (deck, c),
        Command::Mixer(MixerCmd::SyncLeader(l)) => {
            return player
                .lock()
                .unwrap()
                .send(EngineCommand::SetSyncLeader(l))
                .map(|_| None);
        }
        Command::Audio(AudioCmd::Route(r)) => return player::set_routing(player, r).map(|_| None),
        other => return Ok(Some(other)),
    };
    let engine = |c| EngineCommand::Deck(deck, c);
    if let DeckCmd::Grid(op) = cmd {
        // Outside the lock: it takes it itself.
        return player::edit_grid(player, store, deck, op).map(|_| None);
    }
    let mut inner = player.lock().unwrap();
    let snap = inner.snapshot().map(|s| *s.deck(deck));
    let looping = snap.is_some_and(|s| s.loop_active);
    let session = inner.session(deck);
    let (jump_size, loop_size, track) = (session.jump_size, session.loop_size, session.track_id);
    let grid = session.grid.clone();
    // CUE/LOOP CALL scales the loop while looping; otherwise the UI finds the cue.
    let cmd = match cmd {
        DeckCmd::CallMemory { forward } if looping => {
            DeckCmd::ScaleLoop(if forward { 2.0 } else { 0.5 })
        }
        c => c,
    };
    match cmd {
        DeckCmd::Jump { forward } => {
            let beats = if forward { jump_size } else { -jump_size };
            inner.send(engine(EngineCmd::BeatJump(beats)))?;
        }
        DeckCmd::SetJumpSize(beats) if beats > 0.0 => inner.session_mut(deck).jump_size = beats,
        DeckCmd::SetJumpSize(_) => {}
        DeckCmd::LoopButton => {
            let c = if looping {
                EngineCmd::Reloop(Set::Off)
            } else {
                EngineCmd::BeatLoop(loop_size)
            };
            inner.send(engine(c))?;
        }
        DeckCmd::ScaleLoop(factor) => {
            let dir = if factor < 1.0 { -1 } else { 1 };
            let mut size = step_size(loop_size, dir);
            if looping {
                inner.send(engine(EngineCmd::LoopScale(factor)))?;
                // The loop's own new length (it may not have been the size shown):
                // the loop button shows it, and the next loop is that long.
                let beats = snap
                    .and_then(|d| Some((d.loop_in?, d.loop_out?)))
                    .zip(grid.as_ref())
                    .map(|((i, o), g)| (g.beat_at(o) - g.beat_at(i)) * factor);
                if let Some(b) = beats.filter(|b| *b > 0.0) {
                    size = nearest_loop_size(b);
                }
            }
            inner.session_mut(deck).loop_size = size;
        }
        DeckCmd::SeekFraction(at) => {
            let duration = snap.map_or(0.0, |s| s.duration);
            inner.send(engine(EngineCmd::Seek(at.min(1.0) * duration)))?;
        }
        DeckCmd::SetCue => {
            let Some(d) = snap else { return Ok(None) };
            match grid.filter(|_| d.quantize) {
                // Snapped to the beat: the playhead goes there too, so what you hear
                // next starts from the cue.
                Some(g) => {
                    let at = g.nearest_beat(d.position).max(-LEAD_IN);
                    inner.send(engine(EngineCmd::SetCue(Some(at))))?;
                    inner.send(engine(EngineCmd::Seek(at)))?;
                }
                // Already at the playhead: the engine takes its own exact position.
                None => inner.send(engine(EngineCmd::SetCue(None)))?,
            }
        }
        DeckCmd::SaveMemory => {
            let (Some(track), Some(d)) = (track, snap) else {
                return Ok(None);
            };
            let (start, end) = match (d.loop_active, d.loop_in, d.loop_out) {
                (true, Some(start), Some(end)) => (start, Some(end)),
                (true, _, _) => return Ok(None),
                (false, _, _) => (d.cue_point, None),
            };
            // The UI's list is updated from the `Cues` event that comes back.
            store.send(StoreCmd::AddMemory { track, start, end });
        }
        DeckCmd::RecallMemory(m) => match m.end {
            Some(end) => inner.send(engine(EngineCmd::SetLoop {
                start: m.start,
                end,
            }))?,
            None => {
                inner.send(engine(EngineCmd::SetCue(Some(m.start))))?;
                inner.send(engine(EngineCmd::Seek(m.start)))?;
            }
        },
        // These change what the UI shows from the `Cues` event that comes back.
        DeckCmd::DeleteMemory(id) => {
            if let Some(track) = track {
                store.send(StoreCmd::DeleteMemory { track, id });
            }
        }
        DeckCmd::SetMemoryLabel(id, label) => {
            if let Some(track) = track {
                store.send(StoreCmd::SetMemoryLabel { track, id, label });
            }
        }
        DeckCmd::SetMemoryColor(id, color) => {
            if let Some(track) = track {
                store.send(StoreCmd::SetMemoryColor { track, id, color });
            }
        }
        DeckCmd::SetLoopActive(id, active) => {
            if let Some(track) = track {
                store.send(StoreCmd::SetLoopActive { track, id, active });
            }
        }
        DeckCmd::SetHotcueLabel(slot, label) => {
            if let Some(track) = track {
                store.send(StoreCmd::SetHotcueLabel { track, slot, label });
            }
        }
        DeckCmd::Load(_)
        | DeckCmd::CallMemory { .. }
        | DeckCmd::DeleteCalledMemory
        | DeckCmd::ToggleActiveLoop => {
            return Ok(Some(Command::Deck(deck, cmd)));
        }
        DeckCmd::Engine(_) | DeckCmd::Grid(_) => unreachable!("handled above"),
    }
    Ok(None)
}

impl From<LibraryCmd> for Command {
    fn from(c: LibraryCmd) -> Command {
        Command::Library(c)
    }
}

impl From<CollectionCmd> for Command {
    fn from(c: CollectionCmd) -> Command {
        Command::Collection(c)
    }
}

impl From<FlowCmd> for Command {
    fn from(c: FlowCmd) -> Command {
        Command::Flow(c)
    }
}

impl From<EditCmd> for Command {
    fn from(c: EditCmd) -> Command {
        Command::Edit(c)
    }
}

impl Command {
    /// The same command with its tracks swapped through `f` (another library's,
    /// imported, become earshot's): for the commands that put tracks in a playlist,
    /// crate or Flow.
    pub fn map_tracks(self, f: impl Fn(TrackId) -> TrackId) -> Command {
        let map = |v: Vec<TrackId>| v.into_iter().map(&f).collect();
        match self {
            Command::Collection(CollectionCmd::AddTracks { to, tracks }) => {
                CollectionCmd::AddTracks {
                    to,
                    tracks: map(tracks),
                }
                .into()
            }
            Command::Collection(CollectionCmd::Insert {
                playlist,
                tracks,
                at,
            }) => CollectionCmd::Insert {
                playlist,
                tracks: map(tracks),
                at,
            }
            .into(),
            Command::Collection(CollectionCmd::SavePlaylist { name, tracks }) => {
                CollectionCmd::SavePlaylist {
                    name,
                    tracks: map(tracks),
                }
                .into()
            }
            Command::Flow(FlowCmd::AddTracks(tracks)) => FlowCmd::AddTracks(map(tracks)).into(),
            Command::Flow(FlowCmd::AddAt { tracks, x, y }) => FlowCmd::AddAt {
                tracks: map(tracks),
                x,
                y,
            }
            .into(),
            other => other,
        }
    }
}

impl From<ExportCmd> for Command {
    fn from(c: ExportCmd) -> Command {
        Command::Export(c)
    }
}

impl From<super::bucket::BucketCmd> for Command {
    fn from(c: super::bucket::BucketCmd) -> Command {
        Command::Bucket(c)
    }
}

impl From<ExternalCmd> for Command {
    fn from(c: ExternalCmd) -> Command {
        Command::External(c)
    }
}

impl From<crate::core::trim::TrimCmd> for Command {
    fn from(c: crate::core::trim::TrimCmd) -> Command {
        Command::Trim(c)
    }
}

impl From<crate::core::stems::StemsCmd> for Command {
    fn from(c: crate::core::stems::StemsCmd) -> Command {
        Command::Stems(c)
    }
}

impl From<TempoLockCmd> for Command {
    fn from(c: TempoLockCmd) -> Command {
        Command::TempoLock(c)
    }
}

impl From<ViewCmd> for Command {
    fn from(c: ViewCmd) -> Command {
        Command::View(c)
    }
}

impl From<AppCmd> for Command {
    fn from(c: AppCmd) -> Command {
        Command::App(c)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::core::player::testing::{put_on, running, wait};
    use crate::core::store::FILE_NAME;

    fn store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("earshot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(&dir.join(FILE_NAME), Arc::new(|_| {})).unwrap()
    }

    #[test]
    fn deck_commands_use_the_sessions_sizes() {
        let (p, store) = (running(), store("dispatch"));
        let a = DeckId::new(0).unwrap();
        put_on(&p, a, 1);
        let run = |c: DeckCmd| dispatch(&p, &store, Command::Deck(a, c)).unwrap();
        wait(&p, |s| s.decks[0].track_id == Some(1));

        // Jumps move by the session's step (the fallback grid is 0.5 s a beat).
        assert!(run(DeckCmd::SetJumpSize(8.0)).is_none());
        run(DeckCmd::Jump { forward: true });
        wait(&p, |s| (s.decks[0].position - 4.0).abs() < 0.01);
        run(DeckCmd::Jump { forward: false });
        wait(&p, |s| s.decks[0].position.abs() < 0.01);

        // Not looping: ½ steps the next loop's size down; the loop button uses it.
        run(DeckCmd::ScaleLoop(0.5));
        assert_eq!(p.lock().unwrap().session(a).loop_size, 2.0);
        run(DeckCmd::LoopButton);
        let s = wait(&p, |s| s.decks[0].loop_active);
        assert_eq!(s.decks[0].loop_out, Some(1.0), "2 beats");
        // Looping: ×2 doubles the loop itself, and the size shown with it; the button
        // ends it, and the next loop is the new size.
        run(DeckCmd::ScaleLoop(2.0));
        wait(&p, |s| s.decks[0].loop_out == Some(2.0));
        assert_eq!(p.lock().unwrap().session(a).loop_size, 4.0);
        run(DeckCmd::LoopButton);
        wait(&p, |s| !s.decks[0].loop_active);
        run(DeckCmd::LoopButton);
        let s = wait(&p, |s| s.decks[0].loop_active);
        let (i, o) = (s.decks[0].loop_in.unwrap(), s.decks[0].loop_out.unwrap());
        assert!((o - i - 2.0).abs() < 1e-6, "4 beats: {i}..{o}");
        run(DeckCmd::LoopButton);
        wait(&p, |s| !s.decks[0].loop_active);

        run(DeckCmd::SeekFraction(0.5));
        wait(&p, |s| (s.decks[0].position - 15.0).abs() < 0.01);
    }

    #[test]
    fn ui_commands_come_back() {
        let (p, store) = (running(), store("dispatch-ui"));
        let a = DeckId::new(1).unwrap();
        for c in [
            Command::View(ViewCmd::Browse(1)),
            Command::Deck(a, DeckCmd::Load(5)),
            Command::Preview(PreviewCmd::Stop(5)),
        ] {
            assert!(dispatch(&p, &store, c).unwrap().is_some());
        }
        assert!(dispatch(&p, &store, Command::Undo).unwrap().is_some());
        let toggle = Command::from((a, EngineCmd::Keylock(Set::Toggle)));
        assert!(dispatch(&p, &store, toggle).unwrap().is_none());
        wait(&p, |s| !s.decks[1].keylock);
    }
}
