//! The whole app, started on a database in a temporary folder, a stand-in analysis
//! worker and a few generated tracks. Each test drives it through commands; with
//! `EARSHOT_SHOT=/tmp/shot.png` set, each also renders the window off-screen and
//! writes it next to that path (`/tmp/shot-perform.png`, …).
//!
//! Nothing in the app runs on its own here, so no test waits for anything or depends
//! on timing (`core::background`): the Store writes where it's asked, the stand-in
//! worker answers at once, and what the app would do on other threads (loads, scans,
//! analysis) waits until the test runs it. Audio is rendered only when the test
//! advances it. A test takes the app from one state to the next itself:
//!
//! - [`settle`] runs everything that's waiting, and whatever that starts, until
//!   nothing is left ([`settle_until`] then checks the state it should have reached);
//! - [`play`] renders so many seconds of audio;
//! - [`steps`] draws so many frames.

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::vec2;

use super::*;
use crate::core::background;
use crate::core::worker_client::WorkerConfig;
use crate::core::worker_client::testing::{stand_in, stand_in_old_grid};

pub(super) type H = egui_kittest::Harness<'static, EarshotApp>;

/// A folder of its own for one test: the database and the music.
pub(super) fn scratch(name: &str) -> PathBuf {
    let dir = scratch_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("music")).unwrap();
    dir
}

/// Where [`scratch`] puts one test's folder: under this run's folder in
/// `earshot-app-tests`.
pub(super) fn scratch_dir(name: &str) -> PathBuf {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    let root = std::env::temp_dir().join("earshot-app-tests");
    // A folder is left behind by every run (the harness outlives the test body):
    // the first test of a run clears out earlier runs' folders. One
    // untouched for an hour is from a run that's over.
    SWEPT.call_once(|| sweep(&root, std::time::Duration::from_secs(3600)));
    root.join(std::process::id().to_string()).join(name)
}

/// Delete the folders in `root` not changed for `age`.
fn sweep(root: &Path, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|d| d > age);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Write `seconds` of a four-to-the-floor beat at `bpm`: a decaying low thump on
/// every beat and a short tick off the beat. 16-bit stereo, 44.1 kHz.
fn write_track(path: &Path, bpm: f64, seconds: f64) {
    let rate = 44_100u32;
    let n = (seconds * rate as f64) as usize;
    let beat = 60.0 / bpm;
    let mut pcm = Vec::with_capacity(n * 4);
    for i in 0..n {
        let t = i as f64 / rate as f64;
        let since = t % beat;
        let kick = (-since * 18.0).exp() * (std::f64::consts::TAU * 55.0 * since).sin();
        let off = (t + beat / 2.0) % beat;
        let tick = if off < 0.01 {
            (-off * 400.0).exp() * if i % 2 == 0 { 0.3 } else { -0.3 }
        } else {
            0.0
        };
        let s = ((kick * 0.7 + tick) * i16::MAX as f64) as i16;
        for _ in 0..2 {
            pcm.extend_from_slice(&s.to_le_bytes());
        }
    }
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    std::fs::write(path, wav).unwrap();
}

/// The fixture library: a few short tracks at different tempos.
const TRACKS: [(&str, f64); 4] = [
    ("Basement Hum", 122.0),
    ("Night Bus", 124.0),
    ("Glass Steps", 126.0),
    ("Low Orbit", 128.0),
];

/// The fixture library's files, made once a run and shared by every test: each
/// test's music folder has links to them ([`link_tracks`]), not copies, so a run
/// doesn't write them out again for every test. They're read-only: a test that
/// would change a track's file must replace its link with a copy first.
fn fixture_tracks() -> &'static Path {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = scratch_dir("fixture-tracks");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (title, bpm) in TRACKS {
            let path = dir.join(format!("{title}.wav"));
            write_track(&path, bpm, 24.0);
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(true);
            std::fs::set_permissions(&path, perms).unwrap();
        }
        dir
    })
}

/// Put the fixture library's tracks in `music`: as hard links to the shared files
/// ([`fixture_tracks`]), or as copies where the folder can't link to them.
fn link_tracks(music: &Path) {
    for (title, _) in TRACKS {
        let name = format!("{title}.wav");
        let (from, to) = (fixture_tracks().join(&name), music.join(&name));
        if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

/// Where `EARSHOT_SHOT` asks for this test's picture, if it does.
fn shot_path(test: &str) -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("EARSHOT_SHOT")?);
    let stem = p.file_stem()?.to_string_lossy().into_owned();
    Some(p.with_file_name(format!("{stem}-{test}.png")))
}

/// Start the app on the fixture library, scan it and analyse every track (with the
/// stand-in worker). Renders with wgpu only when a picture is wanted.
pub(super) fn start(test: &str) -> H {
    let mut h = start_with(test, stand_in);
    let ids: Vec<i64> = h.state().index.tracks().iter().map(|t| t.id).collect();
    h.state_mut().dispatch(
        LibraryCmd::Analyse {
            tracks: ids,
            dynamic: false,
            asked: false,
        }
        .into(),
    );
    settle_until(&mut h, |a| a.index.tracks().iter().all(|t| t.analysed()));
    h
}

/// Start the app on the fixture library with this analysis worker, and scan it.
pub(super) fn start_with(test: &str, worker: fn(Role, usize) -> WorkerConfig) -> H {
    let dir = scratch(test);
    link_tracks(&dir.join("music"));
    let services = Services {
        folders: crate::core::folders::Folders::all_in(&dir),
        null_audio: true,
        worker,
        midi: false,
        secrets: std::sync::Arc::new(crate::core::bucket::MemorySecrets::default()),
    };
    let mut h = build(test, services);
    h.state_mut()
        .dispatch(LibraryCmd::AddRoots(vec![dir.join("music")]).into());
    settle_until(&mut h, |a| a.index.tracks().len() == TRACKS.len());
    h
}

/// The app with these services, with nothing running on its own (this thread steps
/// its background work from here on).
pub(super) fn build(test: &str, services: Services) -> H {
    background::step_this_thread();
    let mut b = egui_kittest::Harness::builder()
        .with_size(crate::ui::window::DEFAULT_SIZE)
        .with_step_dt(FRAME);
    if shot_path(test).is_some() {
        b = b.wgpu();
    }
    b.build_eframe(move |cc| EarshotApp::new(cc, services).expect("app"))
}

/// Frames in a block of audio, as the app's default buffer has them.
const BLOCK: usize = 256;

/// How long the app takes each frame drawn to have lasted, seconds: what it times
/// by frames (animations, saving a view that has held still) takes that many
/// frames here, however long they really take.
const FRAME: f32 = 0.25;

/// One round of the app: the background work that's waiting (and whatever it
/// starts), then `frames` of audio, then a frame drawn (which takes in what both
/// did). True if the app has more to do: it did background work, or the frame left
/// some waiting, or events it hasn't seen, or commands the engine hasn't taken.
fn round(h: &mut H, frames: usize) -> bool {
    let ran = background::run_pending();
    if let Some(e) = h.state().player.lock().unwrap().engine.as_mut() {
        e.advance(frames);
    }
    h.step();
    let app = h.state();
    // (The channel can't be looked into: what's in it is taken out and put back.)
    let waiting: Vec<Event> = app.rx.try_iter().collect();
    let events = !waiting.is_empty();
    for e in waiting {
        (app.sink)(e);
    }
    let engine = app.player.lock().unwrap();
    let commands = engine
        .engine
        .as_ref()
        .is_some_and(|e| e.pending_commands() > 0);
    ran > 0 || background::pending() > 0 || events || commands
}

/// Run everything the app has waiting until nothing is left: background work, the
/// events it sends, the commands the engine is to take (a block of audio a round),
/// and a frame after each. Fails if that never ends.
#[track_caller]
pub(super) fn settle(h: &mut H) {
    let mut quiet = 0;
    for _ in 0..10_000 {
        // Two quiet rounds: the first may be the frame that shows the last change.
        quiet = if round(h, BLOCK) { 0 } else { quiet + 1 };
        if quiet == 2 {
            return;
        }
    }
    panic!("the app never settles: it always has more to do");
}

/// [`settle`], then `ok` must hold: the state the test's last step leads to.
#[track_caller]
pub(super) fn settle_until(h: &mut H, ok: impl Fn(&EarshotApp) -> bool) {
    settle(h);
    assert!(ok(h.state()), "not so, with everything pending done");
}

/// Draw `n` frames (a block of audio each, as [`settle`] does).
pub(super) fn steps(h: &mut H, n: usize) {
    for _ in 0..n {
        round(h, BLOCK);
    }
}

/// Render `seconds` of audio, drawing a frame every few blocks.
pub(super) fn play(h: &mut H, seconds: f64) {
    let mut left = (seconds * 44_100.0).ceil() as usize;
    while left > 0 {
        let n = left.min(4 * BLOCK);
        round(h, n);
        left -= n;
    }
}

pub(super) fn ids(h: &H) -> Vec<i64> {
    h.state().index.tracks().iter().map(|t| t.id).collect()
}

pub(super) fn render(h: &mut H, test: &str) {
    if let Some(path) = shot_path(test) {
        h.render().expect("render").save(&path).expect("save");
        eprintln!("wrote {}", path.display());
    }
}

/// Perform: two tracks loaded and both playing. Also times building a frame (layout
/// and waveforms).
#[test]
fn perform() {
    let mut h = start("perform");
    let ids = ids(&h);
    let decks = h.state().prefs.decks();
    for (deck, id) in decks.iter().zip(&ids) {
        h.state_mut().load(Some(*deck), *id);
    }
    settle_until(&mut h, |a| {
        decks
            .iter()
            .all(|d| a.panels.decks[d.index()].wave.is_some())
    });
    let play = |d| Command::from((d, EngineCmd::Play(earshot_engine::Set::On)));
    h.state_mut()
        .dispatch(Command::Deck(decks[0], DeckCmd::SeekFraction(0.3)));
    h.state_mut().dispatch(play(decks[0]));
    h.state_mut().dispatch(ViewCmd::Browse(2).into());
    steps(&mut h, 30);
    h.state_mut().dispatch(play(decks[1]));
    // Playing decks keep the frames coming.
    assert!(h.state().moving());
    let t = Instant::now();
    let n = 100;
    let mut worst = 0f64;
    for _ in 0..n {
        let f = Instant::now();
        h.step();
        worst = worst.max(f.elapsed().as_secs_f64());
    }
    eprintln!(
        "frame build: {:.2} ms average, {:.2} ms worst over {n} frames",
        t.elapsed().as_secs_f64() * 1000.0 / n as f64,
        worst * 1000.0
    );
    // What follows the build each frame, before the GPU: turning the shapes into
    // triangles. (The GPU's own work isn't measured here.)
    let out = h.output();
    let (shapes, ppp) = (out.shapes.clone(), out.pixels_per_point);
    let t = Instant::now();
    let mut triangles = 0;
    for _ in 0..n {
        let prims = h.ctx.tessellate(shapes.clone(), ppp);
        triangles = prims
            .iter()
            .map(|p| match &p.primitive {
                egui::epaint::Primitive::Mesh(m) => m.indices.len() / 3,
                _ => 0,
            })
            .sum();
    }
    eprintln!(
        "tessellation: {:.2} ms average: {} shapes, {triangles} triangles",
        t.elapsed().as_secs_f64() * 1000.0 / n as f64,
        shapes.len()
    );
    render(&mut h, "perform");
    // With the mixer hidden (as with a controller): no tempo faders.
    h.state_mut().dispatch(ViewCmd::ShowMixer(false).into());
    steps(&mut h, 5);
    render(&mut h, "perform-no-mixer");
}

/// The UI size is egui's zoom, so everything grows together (the decks too); Ctrl -
/// steps back down, and sizes out of range are kept in it.
#[test]
fn ui_size() {
    let mut h = start("ui-size");
    h.state_mut().dispatch(ViewCmd::UiScale(1.2).into());
    steps(&mut h, 3);
    let ctx = h.ctx.clone();
    assert!(
        (ctx.zoom_factor() - 1.2).abs() < 0.001,
        "{}",
        ctx.zoom_factor()
    );
    render(&mut h, "ui-size");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Minus);
    steps(&mut h, 3);
    assert!((h.state().prefs.ui_scale - 1.1).abs() < 0.001);
    assert!((ctx.zoom_factor() - 1.1).abs() < 0.001);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num0);
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.ui_scale, 1.0);
    h.state_mut().dispatch(ViewCmd::UiScale(9.0).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.ui_scale, *crate::ui::prefs::UI_SCALES.end());
}

/// The Duplicates view lists tracks with the same audio; removing one from the
/// library (never the file) leaves none, and undo puts it back.
#[test]
fn duplicates() {
    let mut h = start("duplicates");
    let music = scratch_dir("duplicates").join("music");
    let copy = music.join("Night Bus (copy).wav");
    std::fs::copy(music.join("Night Bus.wav"), &copy).unwrap();
    h.state_mut().dispatch(LibraryCmd::Rescan.into());
    settle_until(&mut h, |a| a.index.tracks().len() == TRACKS.len() + 1);
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(crate::core::view::Source::AllTracks)).into());
    steps(&mut h, 2);
    h.get_by_label("Duplicates").click();
    steps(&mut h, 2);
    assert_eq!(
        *h.state().panels.library.main.browser.scope(),
        Scope::Duplicates
    );
    // The copy's audio hash was worked out after the scan, so it's found.
    let groups = |a: &EarshotApp| a.panels.library.main.browser.duplicates().map(<[_]>::len);
    settle(&mut h);
    assert_eq!(groups(h.state()), Some(1));
    let group = h.state().panels.library.main.browser.duplicates().unwrap()[0].clone();
    steps(&mut h, 3);
    render(&mut h, "duplicates");

    let gone = group[1];
    h.state_mut()
        .dispatch(crate::core::edit::EditCmd::RemoveFromLibrary(vec![gone]).into());
    settle_until(&mut h, |a| {
        a.index.get(gone).is_none() && groups(a) == Some(0)
    });
    assert!(copy.exists() && music.join("Night Bus.wav").exists());
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| {
        a.index.get(gone).is_some() && groups(a) == Some(1)
    });
}

/// A track played for 30 s is saved in the play history, in the session the app
/// opened, and stopping the deck ends the play.
#[test]
fn plays_are_saved() {
    let mut h = start("plays");
    let id = ids(&h)[0];
    let deck = DeckId::new(0).unwrap();
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    h.state_mut()
        .dispatch((deck, EngineCmd::Play(earshot_engine::Set::On)).into());
    settle_until(&mut h, |a| a.deck_now(deck).playing);
    // As if it started playing 31 s ago.
    let decks = h.state().decks_now();
    let ago = Instant::now() - crate::core::history::PLAYED_AFTER - Duration::from_secs(1);
    // (The frames so far saw it start just now: start it again, back then.)
    let stopped: Vec<DeckNow> = decks
        .iter()
        .map(|d| DeckNow {
            playing: false,
            ..*d
        })
        .collect();
    h.state_mut().history.tick(ago, &stopped);
    h.state_mut().history.tick(ago, &decks);
    h.state_mut().track_plays();
    assert!(h.state().history.was_played(id));
    let plays = |a: &EarshotApp| a.lib.store.reader.plays().unwrap();
    settle_until(&mut h, |a| plays(a).len() == 1);
    let p = &plays(h.state())[0];
    assert_eq!((p.track, p.deck, p.ended_at), (id, 0, None));
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        - p.started_at;
    assert!((30..=40).contains(&since), "{since}");
    h.state_mut()
        .dispatch((deck, EngineCmd::Play(earshot_engine::Set::Off)).into());
    settle_until(&mut h, |a| plays(a)[0].ended_at.is_some());
}

/// Prepare mode with a track on its player, a memory cue saved and the keys help
/// open.
#[test]
fn prepare() {
    let mut h = start("prepare");
    let id = ids(&h)[1];
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(LibraryCmd::Load(id).into());
    let prep = DeckId::new(0).unwrap().index();
    settle_until(&mut h, |a| a.panels.decks[prep].wave.is_some());
    let deck = DeckId::new(0).unwrap();
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::SeekFraction(0.25)));
    steps(&mut h, 5);
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::SaveMemory));
    settle_until(&mut h, |a| {
        a.cues.get(&id).is_some_and(|c| !c.memories.is_empty())
    });
    // The cue list opens from the right of the library: its tab closes it and opens
    // it again, and its edge drags it wider.
    h.state_mut().dispatch(ViewCmd::Tool(Tool::Cues).into());
    steps(&mut h, 5);
    h.get_by_label("MEMORY");
    render(&mut h, "prepare-cues");
    h.state_mut().dispatch(ViewCmd::CuesPane(false).into());
    steps(&mut h, 5);
    assert!(h.query_by_label("MEMORY").is_none());
    render(&mut h, "prepare-cues-closed");
    h.state_mut().dispatch(ViewCmd::CuesPane(true).into());
    h.state_mut()
        .dispatch(ViewCmd::Resize(crate::core::view::Region::Cues, 0.4).into());
    steps(&mut h, 5);
    h.get_by_label("MEMORY");
    assert_eq!(h.state().prefs.prepare.sizes.cues, 0.4);
    render(&mut h, "prepare-cues-wide");
    h.state_mut()
        .dispatch(ViewCmd::ToggleModal(crate::core::view::Modal::Keys).into());
    steps(&mut h, 5);
    render(&mut h, "prepare");
    // Nothing moving: no more frames asked for once it settles.
    steps(&mut h, (SETTLE.as_secs_f32() / FRAME).ceil() as usize + 1);
    assert!(!h.state().moving());
    assert!(h.state().settle_until.is_none());
}

/// CUE/LOOP CALL: ◀ / ▶ go to the memory cue before / after the playhead (or halve
/// / double a loop); with Shift, delete the one just called, or save one.
#[test]
fn cue_loop_call() {
    use crate::core::bus::{Control, DeckControl};
    let mut h = start_prepare("cue-call", 1);
    let deck = DeckId::new(0).unwrap();
    let id = ids(&h)[1];
    let press = |h: &mut H, c: DeckControl| {
        let cmd = Control::Deck(deck, c).command(1.0).unwrap();
        h.state_mut().dispatch(cmd);
        steps(h, 3);
    };
    let pos = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().deck(deck).position;
    let memories = |a: &EarshotApp| a.cues.get(&id).map_or(0, |c| c.memories.len());
    let duration = h.state().frame.snap.as_ref().unwrap().deck(deck).duration;
    // Memory cues at a quarter and half way.
    for (n, at) in [(1, 0.25), (2, 0.5)] {
        h.state_mut()
            .dispatch(Command::Deck(deck, DeckCmd::SeekFraction(at)));
        settle_until(&mut h, |a| (pos(a) - at * duration).abs() < 0.1);
        h.state_mut().dispatch(Command::Deck(deck, DeckCmd::SetCue));
        settle_until(&mut h, |a| {
            (a.frame.snap.as_ref().unwrap().deck(deck).cue_point - at * duration).abs() < 0.5
        });
        press(&mut h, DeckControl::SaveMemory);
        settle_until(&mut h, |a| memories(a) == n);
    }
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::SeekFraction(0.75)));
    settle_until(&mut h, |a| pos(a) > 0.7 * duration);
    // (Saved on the beat, so near those points, not at them.)
    let starts: Vec<f64> = h.state().cues[&id]
        .memories
        .iter()
        .map(|m| m.start)
        .collect();
    let (first, second) = (starts[0].min(starts[1]), starts[0].max(starts[1]));
    let near = |a: &EarshotApp, t: f64| (pos(a) - t).abs() < 0.01;
    press(&mut h, DeckControl::CueJumpPrev);
    settle_until(&mut h, |a| near(a, second));
    press(&mut h, DeckControl::CueJumpPrev);
    settle_until(&mut h, |a| near(a, first));
    press(&mut h, DeckControl::CueJumpPrev);
    steps(&mut h, 5);
    assert!(near(h.state(), first), "nothing before the first");
    press(&mut h, DeckControl::CueJumpNext);
    settle_until(&mut h, |a| near(a, second));
    // Shift ◀: the one just called goes.
    press(&mut h, DeckControl::CueDelete);
    settle_until(&mut h, |a| memories(a) == 1);
    assert_eq!(h.state().cues[&id].memories[0].start, first);
    // Looping: ▶ doubles the loop instead of moving.
    h.state_mut()
        .dispatch((deck, EngineCmd::BeatLoop(2.0)).into());
    settle_until(&mut h, |a| {
        a.frame.snap.as_ref().unwrap().deck(deck).loop_active
    });
    let len = |a: &EarshotApp| {
        let d = a.frame.snap.as_ref().unwrap().deck(deck);
        d.loop_out.unwrap() - d.loop_in.unwrap()
    };
    let before = len(h.state());
    press(&mut h, DeckControl::CueJumpNext);
    settle_until(&mut h, |a| (len(a) - 2.0 * before).abs() < 0.01);
    press(&mut h, DeckControl::CueJumpPrev);
    settle_until(&mut h, |a| (len(a) - before).abs() < 0.01);
}

/// SHIFT + RELOOP/EXIT makes the nearest memory loop the active loop; the deck then
/// starts it by itself when playback gets there. Pressed again, it stops being.
#[test]
fn active_loop() {
    use crate::core::bus::{Control, DeckControl};
    let mut h = start_prepare("active-loop", 1);
    let deck = DeckId::new(0).unwrap();
    let id = ids(&h)[1];
    let snap = |a: &EarshotApp| *a.frame.snap.as_ref().unwrap().deck(deck);
    let toggle = |h: &mut H| {
        let cmd = Control::Deck(deck, DeckControl::LoopActiveToggle)
            .command(1.0)
            .unwrap();
        h.state_mut().dispatch(cmd);
    };
    let active = |a: &EarshotApp| {
        a.cues
            .get(&id)
            .and_then(|c| c.memories.iter().find(|m| m.active).map(|m| m.id))
    };
    // A 4-beat loop a quarter of the way in, saved, and left.
    let duration = snap(h.state()).duration;
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::SeekFraction(0.25)));
    settle_until(&mut h, |a| (snap(a).position - 0.25 * duration).abs() < 0.1);
    h.state_mut()
        .dispatch((deck, EngineCmd::BeatLoop(4.0)).into());
    settle_until(&mut h, |a| snap(a).loop_active);
    let (start, end) = (
        snap(h.state()).loop_in.unwrap(),
        snap(h.state()).loop_out.unwrap(),
    );
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::SaveMemory));
    settle_until(&mut h, |a| {
        a.cues.get(&id).is_some_and(|c| c.memories.len() == 1)
    });
    h.state_mut()
        .dispatch((deck, EngineCmd::Reloop(earshot_engine::Set::Off)).into());
    settle_until(&mut h, |a| !snap(a).loop_active);
    // Made active: the engine has it.
    toggle(&mut h);
    settle_until(&mut h, |a| active(a).is_some());
    settle_until(&mut h, |a| snap(a).active_loop == Some((start, end)));
    // Played onto from before it: it turns on.
    h.state_mut().dispatch(Command::Deck(
        deck,
        DeckCmd::Engine(EngineCmd::Seek(start - 0.3)),
    ));
    h.state_mut()
        .dispatch((deck, EngineCmd::Play(earshot_engine::Set::On)).into());
    play(&mut h, 0.5);
    assert!(snap(h.state()).loop_active && snap(h.state()).loop_in == Some(start));
    // Pressed again (the loop playing is the one): no longer active.
    toggle(&mut h);
    settle_until(&mut h, |a| active(a).is_none());
    settle_until(&mut h, |a| snap(a).active_loop.is_none());
}

/// Prepare's Flow tab with two cards and the "+" suggestions open.
#[test]
fn flow() {
    let mut h = start("flow");
    let ids: Vec<i64> = ids(&h).into_iter().take(2).collect();
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut()
        .dispatch(ViewCmd::Tool(crate::core::view::Tool::Flow).into());
    h.state_mut().dispatch(FlowCmd::AddTracks(ids).into());
    h.state_mut().flow().fit();
    steps(&mut h, 10);
    h.state_mut().flow().open_first_suggestions();
    steps(&mut h, 5);
    render(&mut h, "flow");
    assert!(h.state().prefs.flow_tab());
}

/// Prepare mode with track `n` of the fixture on its player, its waveform drawn.
fn start_prepare(test: &str, n: usize) -> H {
    let mut h = start(test);
    let id = ids(&h)[n];
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(LibraryCmd::Load(id).into());
    let prep = DeckId::new(0).unwrap().index();
    // The app's waveform and grid, and the engine's own news that it has the track
    // (the app fills its side in before the engine has taken the load).
    settle_until(&mut h, |a| {
        let deck = DeckId::new(0).unwrap();
        let engine = a.frame.snap.as_ref().map(|s| s.deck(deck));
        a.panels.decks[prep].wave.is_some()
            && a.frame.deck(deck).grid.is_some()
            && engine.is_some_and(|d| d.track_id == Some(id) && d.duration > 0.0)
    });
    h
}

/// A key as the window sends it: pressed and let go, with `modifiers` held, the
/// physical key as well as the logical one (as winit gives them).
fn press(h: &mut H, modifiers: egui::Modifiers, key: Key) {
    for pressed in [true, false] {
        h.event_modifiers(
            egui::Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers,
            },
            modifiers,
        );
    }
    steps(h, 3);
}

/// Prepare's player's first grid line.
fn first_beat(a: &EarshotApp) -> f64 {
    let inner = a.player.lock().unwrap();
    inner
        .session(DeckId::new(0).unwrap())
        .grid
        .as_ref()
        .expect("a grid")
        .times()[0]
}

/// The track on Prepare's player.
fn prepared(a: &EarshotApp) -> Option<i64> {
    a.player
        .lock()
        .unwrap()
        .session(DeckId::new(0).unwrap())
        .track_id
}

/// Ctrl+← / → nudge Prepare's grid too (not a beat jump).
#[test]
fn ctrl_arrows_nudge_the_grid() {
    let mut h = start_prepare("nudge-ctrl", 1);
    let pos = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().decks[0].position;
    steps(&mut h, 20);
    let (before, at) = (first_beat(h.state()), pos(h.state()));
    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowRight);
    settle_until(&mut h, |a| (first_beat(a) - (before + 0.010)).abs() < 1e-6);
    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowLeft);
    settle_until(&mut h, |a| (first_beat(a) - before).abs() < 1e-6);
    assert!((pos(h.state()) - at).abs() < 0.1);
}

/// Shift+← / → nudge Prepare's grid 10 ms, through the real key events.
#[test]
fn shift_arrows_nudge_the_grid() {
    let mut h = start_prepare("nudge", 1);
    let id = prepared(h.state()).unwrap();
    let pos = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().decks[0].position;
    // The player settles on its first cue once the track is in.
    steps(&mut h, 20);
    let (before, at) = (first_beat(h.state()), pos(h.state()));
    press(&mut h, egui::Modifiers::SHIFT, Key::ArrowLeft);
    settle_until(&mut h, |a| (first_beat(a) - (before - 0.010)).abs() < 1e-6);
    press(&mut h, egui::Modifiers::SHIFT, Key::ArrowRight);
    press(&mut h, egui::Modifiers::SHIFT, Key::ArrowRight);
    settle_until(&mut h, |a| (first_beat(a) - (before + 0.010)).abs() < 1e-6);
    // Shift doesn't also beat jump (4 beats would be about 2 s).
    assert!(
        (pos(h.state()) - at).abs() < 0.1,
        "{} vs {at}",
        pos(h.state())
    );
    // What's drawn has it, it stays, and it's saved: loading the track again keeps it.
    steps(&mut h, 60);
    let drawn = |a: &EarshotApp| {
        a.frame
            .deck(DeckId::new(0).unwrap())
            .grid
            .as_ref()
            .unwrap()
            .times()[0]
    };
    assert!((drawn(h.state()) - (before + 0.010)).abs() < 1e-6);
    let other = ids(&h)[0];
    h.state_mut()
        .dispatch(Command::Deck(DeckId::new(0).unwrap(), DeckCmd::Load(other)));
    settle_until(&mut h, |a| prepared(a) == Some(other));
    h.state_mut()
        .dispatch(Command::Deck(DeckId::new(0).unwrap(), DeckCmd::Load(id)));
    settle_until(&mut h, |a| prepared(a) == Some(id));
    steps(&mut h, 30);
    assert!(
        (first_beat(h.state()) - (before + 0.010)).abs() < 1e-6,
        "{} vs {before}",
        first_beat(h.state())
    );
}

/// The rest of Prepare's keys, through real key events: Space plays, → / ← beat jump,
/// 6-9 loop (another size resizes the loop, the same key ends it), M saves to memory.
#[test]
fn prepare_keys() {
    let mut h = start_prepare("prepare-keys", 1);
    let id = prepared(h.state()).unwrap();
    let snap = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().decks[0];
    let grid = h
        .state()
        .frame
        .deck(DeckId::new(0).unwrap())
        .grid
        .clone()
        .unwrap();
    let beats = |a: &EarshotApp| grid.beat_at(snap(a).position);
    // A jump lands on a beat 4 on (from just before the first, the 1 after it).
    let start = beats(h.state());
    press(&mut h, egui::Modifiers::NONE, Key::ArrowRight);
    settle_until(&mut h, |a| beats(a) - start > 3.9);
    let there = beats(h.state());
    press(&mut h, egui::Modifiers::NONE, Key::ArrowLeft);
    settle_until(&mut h, |a| (there - beats(a) - 4.0).abs() < 0.01);

    press(&mut h, egui::Modifiers::NONE, Key::Space);
    settle_until(&mut h, |a| snap(a).playing);
    press(&mut h, egui::Modifiers::NONE, Key::Num6);
    let len = |a: &EarshotApp| {
        let s = snap(a);
        s.loop_active
            .then(|| grid.beat_at(s.loop_out.unwrap()) - grid.beat_at(s.loop_in.unwrap()))
    };
    settle_until(&mut h, |a| len(a).is_some_and(|l| (l - 4.0).abs() < 0.01));
    press(&mut h, egui::Modifiers::NONE, Key::Num7);
    settle_until(&mut h, |a| len(a).is_some_and(|l| (l - 8.0).abs() < 0.01));
    // M while looping saves the loop.
    press(&mut h, egui::Modifiers::NONE, Key::M);
    settle_until(&mut h, |a| {
        a.cues
            .get(&id)
            .is_some_and(|c| c.memories.iter().any(|m| m.end.is_some()))
    });
    press(&mut h, egui::Modifiers::NONE, Key::Num7);
    settle_until(&mut h, |a| !snap(a).loop_active);
    press(&mut h, egui::Modifiers::NONE, Key::Space);
    settle_until(&mut h, |a| !snap(a).playing);
}

/// Hot cues set on Prepare's player come back when the track is loaded again.
#[test]
fn hot_cues_are_kept_per_track() {
    let mut h = start_prepare("hot-cues", 1);
    let (id, other) = (prepared(h.state()).unwrap(), ids(&h)[0]);
    let deck = DeckId::new(0).unwrap();
    let snap = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().decks[0];
    h.state_mut().dispatch((deck, EngineCmd::Seek(3.0)).into());
    settle_until(&mut h, |a| (snap(a).position - 3.0).abs() < 0.01);
    for press in [earshot_engine::Press::Down, earshot_engine::Press::Up] {
        h.state_mut()
            .dispatch((deck, EngineCmd::Hotcue { slot: 2, press }).into());
    }
    settle_until(&mut h, |a| snap(a).hotcues[2].is_some());
    let at = snap(h.state()).hotcues[2].unwrap();
    steps(&mut h, 10);
    for track in [other, id] {
        h.state_mut()
            .dispatch(Command::Deck(deck, DeckCmd::Load(track)));
        settle_until(&mut h, |a| prepared(a) == Some(track));
    }
    settle_until(&mut h, |a| snap(a).hotcues[2] == Some(at));
}

/// The main cue moved with the Cue button comes back when the track is loaded again,
/// with the playhead on it.
#[test]
fn the_main_cue_is_kept_per_track() {
    let mut h = start_prepare("main-cue", 1);
    let (id, other) = (prepared(h.state()).unwrap(), ids(&h)[0]);
    let deck = DeckId::new(0).unwrap();
    let snap = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().decks[0];
    h.state_mut().dispatch((deck, EngineCmd::Seek(7.0)).into());
    settle_until(&mut h, |a| (snap(a).position - 7.0).abs() < 0.01);
    for press in [earshot_engine::Press::Down, earshot_engine::Press::Up] {
        h.state_mut().dispatch((deck, EngineCmd::Cue(press)).into());
    }
    settle_until(&mut h, |a| snap(a).cue_by_hand);
    let at = snap(h.state()).cue_point;
    assert!((at - 7.0).abs() < 1.0, "cued near the playhead: {at}");
    steps(&mut h, 10);
    for track in [other, id] {
        h.state_mut()
            .dispatch(Command::Deck(deck, DeckCmd::Load(track)));
        settle_until(&mut h, |a| prepared(a) == Some(track));
    }
    settle_until(&mut h, |a| {
        let s = snap(a);
        s.cue_point == at && (s.position - at).abs() < 1e-6
    });
}

/// Ctrl+↓ / ↑ load the next and previous track in the library into Prepare's player.
#[test]
fn ctrl_arrows_load_the_next_track() {
    let mut h = start_prepare("ctrl-load", 0);
    // The list as the library shows it, with the focus on the loaded track.
    h.state_mut().dispatch(ViewCmd::Browse(-100).into());
    let list: Vec<i64> = {
        let lib = &mut h.state_mut().panels.library.main.browser;
        let mut ids = vec![];
        for _ in 0..TRACKS.len() {
            ids.extend(lib.focused());
            lib.move_focus(1);
        }
        lib.move_focus(-100);
        ids
    };
    assert_eq!(list.len(), TRACKS.len());
    h.state_mut()
        .dispatch(ViewCmd::LoadSelected(DeckId::new(0).unwrap()).into());
    // Every load in, so an older one can't land after the next.
    let prep = DeckId::new(0).unwrap().index();
    settle_until(&mut h, |a| {
        prepared(a) == Some(list[0]) && a.panels.decks[prep].pending().is_none()
    });

    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowDown);
    settle_until(&mut h, |a| prepared(a) == Some(list[1]));
    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowDown);
    settle_until(&mut h, |a| prepared(a) == Some(list[2]));
    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowUp);
    settle_until(&mut h, |a| prepared(a) == Some(list[1]));
    // Plain ↓ only browses.
    press(&mut h, egui::Modifiers::NONE, Key::ArrowDown);
    steps(&mut h, 10);
    assert_eq!(prepared(h.state()), Some(list[1]));
    assert_eq!(
        h.state().panels.library.main.browser.focused(),
        Some(list[2])
    );
}

/// Two loads onto one player in quick succession: only the newer one lands, so the
/// player and the screen agree, whichever finishes decoding first.
#[test]
fn only_the_newest_load_lands() {
    let mut h = start_prepare("newest-load", 0);
    let prep = DeckId::new(0).unwrap();
    let ids = ids(&h);
    let shown = |a: &EarshotApp| a.panels.decks[prep.index()].pending().map(|p| p.track_id);

    // Two quick Ctrl+↓: the second track wins, not the first.
    h.state_mut().dispatch(ViewCmd::Browse(-100).into());
    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowDown);
    press(&mut h, egui::Modifiers::COMMAND, Key::ArrowDown);
    let want = h.state().panels.library.main.browser.focused();
    settle_until(&mut h, |a| shown(a).is_none() && prepared(a) == want);
    steps(&mut h, 30);
    assert_eq!(prepared(h.state()), want);

    // An older request finishing last, forced: it doesn't replace the newer track.
    let (old, new) = (ids[2], ids[3]);
    let player = h.state().player.clone();
    let lib = h.state().lib.clone();
    let first = player::request_load(&player, prep);
    let second = player::request_load(&player, prep);
    player::load_track(&player, &lib, prep, new, second).unwrap();
    assert_eq!(
        player::load_track(&player, &lib, prep, old, first),
        Err(player::SUPERSEDED.into())
    );
    assert_eq!(prepared(h.state()), Some(new));
}

/// C sets the cue on the beat (quantising) and the playhead goes there with it.
#[test]
fn c_puts_the_playhead_on_the_cue() {
    let mut h = start_prepare("set-cue", 1);
    let deck = DeckId::new(0).unwrap();
    let snap = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().decks[0];
    if !snap(h.state()).quantize {
        h.state_mut()
            .dispatch((deck, EngineCmd::Quantize(earshot_engine::Set::On)).into());
    }
    // Somewhere between two beats.
    let grid = h.state().frame.deck(deck).grid.clone().unwrap();
    let off_beat = grid.time_at(16.4);
    h.state_mut()
        .dispatch((deck, EngineCmd::Seek(off_beat)).into());
    settle_until(&mut h, |a| (snap(a).position - off_beat).abs() < 1e-6);
    press(&mut h, egui::Modifiers::NONE, Key::C);
    let beat = grid.time_at(16.0);
    settle_until(&mut h, |a| {
        let s = snap(a);
        (s.cue_point - beat).abs() < 1e-6 && (s.position - beat).abs() < 1e-6
    });
}

/// The 2 / 4 toggle shows four decks (and their mixer channels, and lets effects go
/// on them), saved in the preferences.
#[test]
fn four_decks() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("four-decks");
    let fx_decks = |h: &H| h.state().player.lock().unwrap().fx_decks;
    assert!(!h.state().prefs.four_decks());
    assert_eq!(fx_decks(&h), 2);
    h.get_by_label("4 decks").click();
    steps(&mut h, 3);
    assert!(h.state().prefs.four_decks());
    assert_eq!(h.state().prefs.decks().len(), 4);
    // Effects can go on all four.
    assert_eq!(fx_decks(&h), 4);
    // The engine runs four: deck 3 takes a track and plays.
    let ids = ids(&h);
    let d3 = DeckId::new(2).unwrap();
    for (i, d) in DeckId::first(4).enumerate() {
        h.state_mut().load(Some(d), ids[i]);
    }
    settle_until(&mut h, |a| {
        DeckId::first(4).all(|d| a.panels.decks[d.index()].wave.is_some())
    });
    h.state_mut()
        .dispatch((d3, EngineCmd::Play(earshot_engine::Set::On)).into());
    settle_until(&mut h, |a| a.frame.snap.as_ref().unwrap().deck(d3).playing);
    steps(&mut h, 3);
    // Not back to two while deck 3 plays out of sight.
    h.get_by_label("2 decks").click();
    steps(&mut h, 3);
    assert!(h.state().prefs.four_decks());
    // Times a frame with four decks shown and playing.
    for d in DeckId::first(4) {
        h.state_mut()
            .dispatch((d, EngineCmd::Play(earshot_engine::Set::On)).into());
    }
    steps(&mut h, 10);
    let t = Instant::now();
    let n = 100;
    let mut worst = 0f64;
    for _ in 0..n {
        let f = Instant::now();
        h.step();
        worst = worst.max(f.elapsed().as_secs_f64());
    }
    eprintln!(
        "four decks, frame build: {:.2} ms average, {:.2} ms worst over {n} frames",
        t.elapsed().as_secs_f64() * 1000.0 / n as f64,
        worst * 1000.0
    );
    render(&mut h, "perform4");
    // Suggestions can follow any of the four decks.
    let tip = |h: &H, t: &str| h.query_all_by_label(t).count() > 0;
    assert!(tip(&h, "C") && tip(&h, "D"), "decks C and D as sources");
    for d in DeckId::first(4) {
        h.state_mut()
            .dispatch((d, EngineCmd::Play(earshot_engine::Set::Off)).into());
    }
    settle_until(&mut h, |a| {
        a.frame
            .snap
            .as_ref()
            .unwrap()
            .live()
            .iter()
            .all(|d| !d.playing)
    });
    h.get_by_label("2 decks").click();
    steps(&mut h, 3);
    assert!(!h.state().prefs.four_decks());
}

/// Layout commands land in the preferences, per mode.
#[test]
fn layout_is_kept_per_mode() {
    let mut h = start("layout");
    let app = h.state_mut();
    app.dispatch(ViewCmd::Aside(None).into());
    app.dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    assert_eq!(
        app.prefs.layout().aside,
        Some(crate::core::view::Aside::Suggestions)
    );
    app.dispatch(ViewCmd::Source(None).into());
    app.dispatch(ViewCmd::SetMode(Mode::Perform).into());
    assert_eq!(app.prefs.layout().aside, None);
    assert!(app.prefs.layout().source.is_some());
    app.dispatch(ViewCmd::ToggleModal(crate::core::view::Modal::Settings).into());
    assert!(app.modals.is_open(crate::core::view::Modal::Settings));
    app.dispatch(ViewCmd::CloseModal(crate::core::view::Modal::Settings).into());
    assert!(!app.modals.is_open(crate::core::view::Modal::Settings));
    steps(&mut h, 3);
}

/// The effect unit is in Perform's top bar, mixer or not: picking an effect from its
/// picker puts that effect on, and prev/next flash the picker up.
#[test]
fn the_effect_unit_is_in_the_top_bar() {
    let mut h = start("fx");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 3);
    let fx = |h: &H| h.query_all_by_label("Effect level").count() > 0;
    assert!(fx(&h));
    h.state_mut().dispatch(ViewCmd::ShowMixer(false).into());
    steps(&mut h, 3);
    assert!(fx(&h), "not with the mixer");
    let program = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().mixer.fx[0].program;
    let name = |a: &EarshotApp| a.effects.by_program(program(a)).unwrap().patch.name.clone();
    assert_eq!(name(h.state()), "Echo");
    // The effect's picker: every effect, in columns.
    h.get_by_label("Echo").click();
    steps(&mut h, 3);
    assert!(
        h.query_by_label("Spiral").is_some(),
        "the picker shows them all"
    );
    h.get_by_label("Delay").click();
    settle_until(&mut h, |a| name(a) == "Delay");
    steps(&mut h, 3);
    assert!(
        h.query_by_label("Spiral").is_none(),
        "and closes once one's picked"
    );
    // A controller's next effect steps round the list, showing the picker.
    h.state_mut()
        .dispatch(Command::FxEffect(0, crate::core::effects::Pick::Prev));
    settle_until(&mut h, |a| name(a) == "Echo");
    steps(&mut h, 3);
    assert!(
        h.query_by_label("Spiral").is_some(),
        "prev shows the picker"
    );
    render(&mut h, "fx_picker");
    // On, then released: off, and the release echo rings.
    let unit = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().mixer.fx[0];
    h.get_by_label("ON").click();
    settle_until(&mut h, |a| unit(a).enabled);
    h.get_by_label("REL").click();
    settle_until(&mut h, |a| !unit(a).enabled);
    // Two taps half a second apart: 120 BPM, shown on the button; AUTO undoes it.
    let t0 = std::time::Instant::now();
    for at in [t0, t0 + std::time::Duration::from_millis(500)] {
        h.state_mut()
            .dispatch(Command::App(crate::core::command::AppCmd::FxTap {
                unit: 0,
                at,
            }));
    }
    settle_until(&mut h, |a| unit(a).tap_bpm == Some(120.0));
    steps(&mut h, 3);
    assert!(h.query_by_label("TAP 120").is_some());
    h.get_by_label("AUTO").click();
    settle_until(&mut h, |a| unit(a).tap_bpm.is_none());
}

/// However the mixer and effects are switched, both decks stay inside the window:
/// when full-size controls don't fit, a deck uses compact ones.
#[test]
fn decks_stay_inside_the_window() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("deck-fit");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 3);
    let inside = |h: &H| {
        let right = h.ctx.content_rect().right();
        let syncs: Vec<_> = h.query_all_by_label("SYNC").map(|n| n.rect()).collect();
        assert_eq!(syncs.len(), 2);
        syncs.iter().all(|r| r.right() <= right + 0.5)
    };
    assert!(inside(&h));
    for switch in ["Mixer", "Mixer"] {
        h.get_by_label(switch).click();
        steps(&mut h, 5);
        assert!(inside(&h), "after {switch}");
    }
}

/// With a controller (here a pretend one, from Menu > Debug) the player page shows the
/// controller's pads instead of the on-screen hot cues, loops and jumps, and the mixer
/// hides; without, they're back.
#[test]
fn a_controller_swaps_the_pads_for_its_own() {
    let mut h = start("pretend-controller");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 3);
    let on_screen = |h: &H| h.query_all_by_label("BEAT JUMP 4").count() > 0;
    let pads = |h: &H| h.query_all_by_label("Pad 1").count() > 0;
    let mixer = |h: &H| h.query_all_by_label("Gain").count() > 0;
    assert!(on_screen(&h) && !pads(&h) && mixer(&h));
    h.state_mut()
        .dispatch(ViewCmd::PretendController(true).into());
    steps(&mut h, 5);
    assert!(h.state().prefs.controller());
    assert!(!on_screen(&h) && !mixer(&h));
    render(&mut h, "controller-pads");
    // Its tabs switch in place too: CUE doesn't move.
    let cue = |h: &H| {
        h.get_all_by_label("CUE")
            .map(|n| n.rect())
            .collect::<Vec<_>>()
    };
    let before = cue(&h);
    for tab in ["Grid controls", "Stem controls", "Player controls"] {
        h.get_all_by_label(tab).next().unwrap().click();
        steps(&mut h, 5);
        assert_eq!(cue(&h), before, "{tab}");
    }
    h.state_mut()
        .dispatch(ViewCmd::PretendController(false).into());
    steps(&mut h, 5);
    assert!(on_screen(&h) && !pads(&h) && mixer(&h));
}

/// Four decks: the keyboard's hands play decks 1 and 2 until L or R in the top bar
/// switches a hand to deck 3 or 4 (the left shows 1, then 3). The decks they play are
/// outlined.
#[test]
fn l_and_r_switch_the_hands_between_decks() {
    let mut h = start("layers");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    h.state_mut().dispatch(ViewCmd::DeckCount(4).into());
    let id = ids(&h)[0];
    for d in [0, 2] {
        let deck = DeckId::new(d).unwrap();
        h.state_mut()
            .dispatch(Command::Deck(deck, DeckCmd::Load(id)));
    }
    settle_until(&mut h, |a| {
        [0, 2].iter().all(|&d| a.panels.decks[d].wave.is_some())
    });
    steps(&mut h, 3);
    let playing = |a: &EarshotApp, d: usize| {
        a.frame
            .snap
            .as_ref()
            .unwrap()
            .deck(DeckId::new(d).unwrap())
            .playing
    };
    assert!(h.state().panels.decks[0].active && !h.state().panels.decks[2].active);
    // The left hand's play key (S) plays deck 1.
    h.key_press(egui::Key::S);
    settle_until(&mut h, |a| playing(a, 0));
    h.key_press(egui::Key::S);
    settle_until(&mut h, |a| !playing(a, 0));
    // L: now it plays deck 3, which is outlined instead.
    h.get_by_label("Left hand's deck").click();
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.active_deck(0), DeckId::new(2).unwrap());
    render(&mut h, "layers");
    assert!(h.state().panels.decks[2].active && !h.state().panels.decks[0].active);
    h.key_press(egui::Key::S);
    settle_until(&mut h, |a| playing(a, 2));
    assert!(!playing(h.state(), 0));
    // G switches the left hand back, H the right hand (2 and 4); the controller's
    // route and its lights are told.
    let deck = |i: usize| DeckId::new(i).unwrap();
    h.key_press(egui::Key::G);
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.active_decks(), [deck(0), deck(1)]);
    h.key_press(egui::Key::H);
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.active_decks(), [deck(0), deck(3)]);
    assert_eq!(h.state().midi_route.layers.deck(1), deck(3));
    assert_eq!(h.state().midi_route.layers.deck(0), deck(0));
    // With a controller the switch is still there, and still works.
    h.state_mut()
        .dispatch(ViewCmd::PretendController(true).into());
    steps(&mut h, 3);
    h.get_by_label("Right hand's deck").click();
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.active_decks(), [deck(0), deck(1)]);
    h.state_mut()
        .dispatch(ViewCmd::PretendController(false).into());
    // Back to two decks: the left hand is on deck 1 again, and the keys do nothing.
    h.key_press(egui::Key::G);
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.active_deck(0), deck(2));
    h.state_mut().dispatch(ViewCmd::DeckCount(2).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.active_deck(0), deck(0));
    assert_eq!(h.state().midi_route.layers.deck(0), deck(0));
}

/// A controller's knob that hasn't reached its control's value yet (soft takeover) is
/// marked on the mixer where it is, until it has; a hand switching decks clears its
/// decks' marks.
#[test]
fn a_waiting_knob_is_marked_until_it_catches_up() {
    use crate::core::bus::{Control, DeckControl};
    use crate::ui::panels::mixer;
    let mut h = start("takeover-mark");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    h.state_mut().dispatch(ViewCmd::DeckCount(4).into());
    h.state_mut()
        .dispatch(ViewCmd::PretendController(true).into());
    h.state_mut().dispatch(ViewCmd::ShowMixer(true).into());
    steps(&mut h, 3);
    let volume = Control::Deck(DeckId::new(2).unwrap(), DeckControl::Volume);
    let waits = |at| {
        Command::App(AppCmd::ControllerWaits {
            control: volume,
            at,
        })
    };
    h.state_mut().dispatch(waits(Some(0.3)));
    steps(&mut h, 2);
    assert_eq!(mixer::waiting(&h.ctx, volume), Some(0.3));
    render(&mut h, "takeover-mark");
    h.state_mut().dispatch(waits(None));
    steps(&mut h, 2);
    assert_eq!(mixer::waiting(&h.ctx, volume), None);
    // Marked again, then the left hand switches to deck 3: the mark is the old
    // position's, so it goes (the route says where the knobs are now).
    h.state_mut().dispatch(waits(Some(0.3)));
    h.state_mut().dispatch(ViewCmd::SwitchLayer(0).into());
    steps(&mut h, 2);
    assert_eq!(mixer::waiting(&h.ctx, volume), None);
}

/// Perform's mixer hides from the top bar's Mixer switch, and while a controller is connected
/// (unless Settings says not to); it starts hidden each time one connects.
#[test]
fn the_mixer_hides_by_hand_and_for_a_controller() {
    let mut h = start("mixer");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 3);
    let mixer = |h: &H| h.query_all_by_label("Gain").count() > 0;
    assert!(mixer(&h));
    h.state_mut().dispatch(ViewCmd::ShowMixer(false).into());
    steps(&mut h, 3);
    assert!(!mixer(&h));
    h.state_mut().dispatch(ViewCmd::ShowMixer(true).into());

    // A controller connects: hidden, until shown by hand.
    h.state_mut().prefs.set_controller(true);
    steps(&mut h, 3);
    assert!(!mixer(&h));
    h.state_mut().dispatch(ViewCmd::ShowMixer(true).into());
    steps(&mut h, 3);
    assert!(mixer(&h));
    // Disconnected and connected again: hidden again; gone: the choice without one.
    h.state_mut().prefs.set_controller(false);
    h.state_mut().prefs.set_controller(true);
    assert!(!h.state().prefs.mixer_shown());
    h.state_mut().prefs.set_controller(false);
    assert!(h.state().prefs.mixer_shown());
    // Auto-hide off: a controller changes nothing.
    h.state_mut().dispatch(ViewCmd::AutoHideMixer(false).into());
    h.state_mut().prefs.set_controller(true);
    assert!(h.state().prefs.mixer_shown());
}

/// The settings window: the analysis tab changes the background worker cap at once
/// (and saves it), the keymap tab loads the user's keymap file or says why it didn't.
#[test]
fn settings() {
    use crate::core::view::{Modal, SettingsTab};
    let mut h = start("settings");
    h.state_mut()
        .dispatch(ViewCmd::Settings(SettingsTab::Analysis).into());
    assert!(h.state().modals.is_open(Modal::Settings));
    assert_eq!(h.state().modals.settings_tab(), SettingsTab::Analysis);
    steps(&mut h, 3);
    render(&mut h, "settings-analysis");
    h.state_mut().dispatch(AppCmd::BackgroundWorkers(1).into());
    assert_eq!(h.state().lib.analyser.background_workers(), 1);
    assert_eq!(h.state().background_workers, 1);
    settle_until(&mut h, |a| {
        a.lib
            .store
            .reader
            .setting(analysis::SETTING_BACKGROUND_WORKERS)
            .ok()
            .flatten()
            .as_deref()
            == Some("1")
    });
    // Kept to the cores.
    h.state_mut()
        .dispatch(AppCmd::BackgroundWorkers(10_000).into());
    assert_eq!(h.state().background_workers, analysis::cores());

    // The keymap: built in, then a copy to edit, then a broken file.
    let path = h.state().keymap_path.clone();
    assert_eq!(path.file_name().unwrap(), keymap::FILE_NAME);
    assert_eq!(h.state().keymap_origin, keymap::Origin::BuiltIn);
    h.state_mut().dispatch(AppCmd::CopyKeymap.into());
    assert_eq!(h.state().keymap_origin, keymap::Origin::File);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), keymap::BUILT_IN);
    std::fs::write(&path, "perform  P  deck_1_play\nperform  P  deck_2_play\n").unwrap();
    // Not over the user's file.
    h.state_mut().dispatch(AppCmd::CopyKeymap.into());
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .starts_with("perform  P")
    );
    assert!(matches!(h.state().keymap_origin, keymap::Origin::Broken(_)));
    assert!(
        h.state().keymap.find(Mode::Perform, "S", false).is_some(),
        "built in"
    );
    std::fs::write(&path, "perform  P  deck_1_play\n").unwrap();
    h.state_mut().dispatch(AppCmd::ReloadKeymap.into());
    assert_eq!(h.state().keymap_origin, keymap::Origin::File);
    assert!(h.state().keymap.find(Mode::Perform, "S", false).is_none());
    std::fs::write(&path, "perform  P  deck_1_play\nperform  P  deck_2_play\n").unwrap();
    h.state_mut().dispatch(AppCmd::ReloadKeymap.into());
    h.state_mut()
        .dispatch(ViewCmd::Settings(SettingsTab::Keymap).into());
    steps(&mut h, 3);
    render(&mut h, "settings-keymap");
    h.state_mut()
        .dispatch(ViewCmd::Settings(SettingsTab::Audio).into());
    steps(&mut h, 3);
    render(&mut h, "settings-audio");
}

/// A worker whose grid analyser isn't the app's version is refused: the tracks fail
/// with why, and the top bar says the worker is out of date.
#[test]
fn a_worker_with_another_grid_version_is_refused() {
    let mut h = start_with("old-worker", stand_in_old_grid);
    let id = ids(&h)[0];
    h.state_mut().dispatch(
        LibraryCmd::Analyse {
            tracks: vec![id],
            dynamic: false,
            asked: false,
        }
        .into(),
    );
    settle_until(&mut h, |a| a.analysis.worker_problem.is_some());
    let why = h.state().analysis.worker_problem.clone().unwrap();
    assert!(
        why.contains("grid analyser is version 2, this app's is 3"),
        "{why}"
    );
    assert!(!h.state().index.get(id).unwrap().analysed());
    steps(&mut h, 3);
    h.get_by_label("analysis worker out of date");
    render(&mut h, "old-worker");
}

/// The settings' analysis tab counts the tracks with stale analysis, and re-analyses
/// them.
#[test]
fn stale_tracks_are_counted_and_analysed_again() {
    use crate::ui::modals::settings::Stale;
    let mut h = start("stale");
    h.state_mut()
        .dispatch(ViewCmd::Settings(crate::core::view::SettingsTab::Analysis).into());
    // The tab asks for the count when it's drawn.
    settle_until(&mut h, |a| a.stale == Stale::Count(0));
    // A grid from an older analyser.
    let id = ids(&h)[2];
    let db = rusqlite::Connection::open(scratch_dir("stale").join(store::FILE_NAME)).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(
        "UPDATE analysis_results SET version = 0 WHERE track_id = ?1 AND analyser = 'grid'",
        [id],
    )
    .unwrap();
    h.state_mut().dispatch(AppCmd::CountStale.into());
    settle_until(&mut h, |a| a.stale == Stale::Count(1));
    steps(&mut h, 2);
    render(&mut h, "settings-stale");
    h.state_mut().dispatch(AppCmd::QueueStale.into());
    settle_until(&mut h, |a| a.stale == Stale::Queued(1));
    // Up to date now its new result is saved (the settling above ran the analysis).
    h.state_mut().dispatch(AppCmd::CountStale.into());
    settle_until(&mut h, |a| a.stale == Stale::Count(0));
}

/// Edits from the shell: metadata, the Flow canvas and a grid, each undone and
/// redone with `Command::Undo` / `Redo` (what Ctrl+Z, MIDI and the Edit menu send).
#[test]
fn edits_undo_and_redo() {
    use crate::core::edit::{EditCmd, Field, Value};
    let mut h = start("undo");
    let ids = ids(&h);
    let title = |a: &EarshotApp| a.index.get(ids[0]).unwrap().title.clone();
    let tag_title = title(h.state());

    // Metadata, through the editor's command.
    h.state_mut().dispatch(EditCmd::Editor(vec![ids[0]]).into());
    assert!(h.state().modals.is_open(crate::core::view::Modal::Metadata));
    h.state_mut().dispatch(
        EditCmd::Set {
            tracks: vec![ids[0]],
            values: vec![(Field::Title, Some(Value::Text("Renamed".into())))],
        }
        .into(),
    );
    settle_until(&mut h, |a| {
        title(a) == "Renamed" && a.edits.next_undo().is_some()
    });
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| title(a) == tag_title);
    h.state_mut().dispatch(Command::Redo);
    settle_until(&mut h, |a| title(a) == "Renamed");

    // The Flow canvas: adding two cards is one step.
    h.state_mut()
        .dispatch(FlowCmd::AddTracks(ids[..2].to_vec()).into());
    let cards = |a: &EarshotApp| {
        a.panels
            .flow
            .flow
            .and_then(|f| a.collections.get(f))
            .map_or(0, |c| c.tracks.len())
    };
    settle_until(&mut h, |a| cards(a) == 2);
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| cards(a) == 0);
    h.state_mut().dispatch(Command::Redo);
    settle_until(&mut h, |a| cards(a) == 2);

    // A grid edit on Prepare's player; undo puts the analysed grid back on it too.
    let deck = DeckId::new(0).unwrap();
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(LibraryCmd::Load(ids[1]).into());
    settle_until(&mut h, |a| a.panels.decks[deck.index()].wave.is_some());
    let bpm = |a: &EarshotApp| a.index.get(ids[1]).unwrap().bpm;
    let analysed = bpm(h.state());
    let on_deck = |a: &EarshotApp| {
        let inner = a.player.lock().unwrap();
        inner
            .session(deck)
            .grid
            .as_ref()
            .map(|g| g.mean_bpm().round())
    };
    h.state_mut().dispatch(Command::Deck(
        deck,
        DeckCmd::Grid(crate::core::player::GridOp::SetBpm(140.0)),
    ));
    settle_until(&mut h, |a| bpm(a) == Some(140.0));
    assert_eq!(on_deck(h.state()), Some(140.0));
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| bpm(a) == analysed && on_deck(a) != Some(140.0));
    assert_eq!(on_deck(h.state()), analysed.map(f64::round));

    // A playlist made from the track menu (with its tracks), then deleted: each undone.
    h.state_mut().dispatch(
        CollectionCmd::Create {
            kind: CollectionKind::Playlist,
            parent: None,
            tracks: ids[..2].to_vec(),
            query: None,
        }
        .into(),
    );
    let made = |a: &EarshotApp| {
        a.collections
            .children_in(Section::Playlists, None)
            .into_iter()
            .find(|c| c.kind == CollectionKind::Playlist)
            .map(|c| (c.id, c.tracks.clone()))
    };
    settle_until(&mut h, |a| made(a).is_some_and(|m| m.1 == ids[..2]));
    let (playlist, _) = made(h.state()).unwrap();
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| made(a).is_none());
    h.state_mut().dispatch(Command::Redo);
    settle_until(&mut h, |a| made(a).is_some_and(|m| m.1 == ids[..2]));
    h.state_mut()
        .dispatch(CollectionCmd::Delete(playlist).into());
    settle_until(&mut h, |a| made(a).is_none());
    assert_eq!(
        h.state().edits.next_undo().map(|e| e.label()).as_deref(),
        Some("delete playlist")
    );
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| made(a) == Some((playlist, ids[..2].to_vec())));
}

// ---- the library --------------------------------------------------------------------------

use egui::Pos2;
use egui_kittest::kittest::Queryable;

use crate::core::collections::Section;
use crate::core::view::Source;
use crate::ui::panels::library::drag::DragPayload;

/// A collection made straight in the Store (so nothing starts renaming it), once
/// the app has it.
fn make(h: &mut H, kind: CollectionKind, name: &str, tracks: Vec<i64>) -> i64 {
    let store = h.state().lib.store.clone();
    let id = store.new_collection_id();
    store.send(StoreCmd::Create {
        id,
        parent: None,
        kind,
        name: name.into(),
        query: None,
    });
    let n = tracks.len();
    if n > 0 {
        store.send(StoreCmd::AddTracks { id, tracks });
    }
    settle_until(h, |a| {
        a.collections.get(id).is_some_and(|c| c.tracks.len() == n)
    });
    id
}

fn title(h: &H, id: i64) -> String {
    h.state().index.get(id).unwrap().title.clone()
}

/// Where a label is drawn.
fn at(h: &H, label: &str) -> egui::Rect {
    h.get_by_label(label).rect()
}

/// Press at `from`, move to `to` in a few steps (calling `mid` on the way, the
/// button still down), and let go.
fn drag(h: &mut H, from: Pos2, to: Pos2, mid: impl FnOnce(&mut H)) {
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    for i in 1..=6 {
        h.hover_at(from + (to - from) * (i as f32 / 6.0));
        h.step();
    }
    mid(h);
    h.drop_at(to);
    h.step();
    h.step();
}

/// A column's edge follows the pointer as it's dragged, the first time as any other
/// (the first drag is what makes the column one sized by hand), and stays where
/// it's let go.
#[test]
fn a_columns_edge_follows_the_pointer_from_the_first_drag() {
    let mut h = start("column-drag");
    // (Only the library's list: the suggestions have columns of their own.)
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    steps(&mut h, 3);
    use crate::ui::panels::library::table::{ColumnId, TableView};
    let sized = |h: &H| {
        h.state().panels.library.main.tables.0[&TableView::Library]
            .sized
            .contains(&ColumnId::Title)
    };
    assert!(!sized(&h));
    // The edge between Title and Artist.
    let (title, artist) = (at(&h, "Title"), at(&h, "Artist"));
    let before = artist.left();
    let edge = Pos2::new(before - 4.0, title.center().y);
    let mut during = 0.0;
    drag(&mut h, edge, edge + egui::vec2(60.0, 0.0), |h| {
        during = at(h, "Artist").left();
    });
    // (A frame behind the pointer, and less the few points before a drag starts.)
    let moved = during - before;
    assert!(
        (40.0..=62.0).contains(&moved),
        "moved {moved} while dragged"
    );
    steps(&mut h, 3);
    let ended = at(&h, "Artist").left() - before;
    assert!((40.0..=62.0).contains(&ended), "ended {ended} over");
    assert!(
        (ended - moved).abs() < 12.0,
        "jumped from {moved} to {ended} when let go"
    );
    assert!(sized(&h));

    // Dragged wider than the pane has room for, the list scrolls across: the wheel
    // (sideways) brings the columns on the right into view.
    render(&mut h, "column-fits");
    let edge = Pos2::new(at(&h, "Artist").left() - 4.0, title.center().y);
    drag(&mut h, edge, edge + egui::vec2(900.0, 0.0), |_| {});
    steps(&mut h, 3);
    let list = at(&h, "Title");
    let before = list.left();
    h.hover_at(list.center() + egui::vec2(0.0, 60.0));
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(-300.0, 0.0),
        modifiers: Default::default(),
    });
    steps(&mut h, 20);
    render(&mut h, "column-scrolled");
    let moved = before - at(&h, "Title").left();
    assert!(moved > 100.0, "scrolled {moved} across");
}

/// Select two tracks in the library, drag them onto a crate in the Crates source
/// (with the ghost along the way), then drag a playlist's last row to its top.
#[test]
fn tracks_drag_into_collections_and_playlist_rows_reorder() {
    let mut h = start("library-drag");
    let ids = ids(&h);
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    let crate_id = make(&mut h, CollectionKind::Crate, "Disco", vec![]);
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Crates)).into());
    steps(&mut h, 3);

    // Click one, Shift-click another: both are selected.
    let (a, b) = (title(&h, ids[0]), title(&h, ids[1]));
    h.get_by_label(&a).click();
    steps(&mut h, 2);
    h.get_by_label(&b).click_modifiers(egui::Modifiers::SHIFT);
    steps(&mut h, 2);
    assert_eq!(h.state().panels.library.focused_pane, Pane::Library);

    let (from, to) = (at(&h, &a).center(), at(&h, "Disco").center());
    drag(&mut h, from, to, |h| {
        let p = drag::payload(&h.ctx).expect("dragging");
        assert!(
            matches!(p.as_ref(), DragPayload::Tracks { ids: d, .. } if d.len() == 2),
            "the whole selection"
        );
        render(h, "library-drag");
    });
    settle_until(&mut h, |a| {
        a.collections
            .get(crate_id)
            .is_some_and(|c| c.tracks.len() == 2)
    });

    // A playlist in its own order: drag the last row above the first.
    let list = make(&mut h, CollectionKind::Playlist, "Gig", ids[..3].to_vec());
    h.state_mut().dispatch(CollectionCmd::Show(list).into());
    steps(&mut h, 3);
    let last = at(&h, &title(&h, ids[2])).center();
    let first = at(&h, &title(&h, ids[0]));
    drag(
        &mut h,
        last,
        Pos2::new(first.center().x, first.top()),
        |_| {},
    );
    settle_until(&mut h, |a| {
        a.collections.get(list).unwrap().tracks == vec![ids[2], ids[0], ids[1]]
    });
    // One undo step puts the old order back.
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| {
        a.collections.get(list).unwrap().tracks == ids[..3].to_vec()
    });
}

/// The Browse pane is a second library beside the first: its own source, list and
/// filters. With a playlist open in the main one, tracks dragged from it go in.
#[test]
fn the_browse_pane_is_a_second_library() {
    use crate::core::view::Aside;
    use crate::ui::panels::library::browser::Scope;
    use crate::ui::panels::library::table::TableView;
    let click_at = |h: &mut H, pos: Pos2| {
        h.hover_at(pos);
        h.step();
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.step();
        }
    };
    let mut h = start("browse");
    let ids = ids(&h);
    let set = make(&mut h, CollectionKind::Playlist, "Building", vec![]);
    let other = make(
        &mut h,
        CollectionKind::Playlist,
        "Other",
        ids[1..3].to_vec(),
    );
    // The main library on the playlist being built; Browse on All tracks.
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Playlists)).into());
    h.state_mut().dispatch(CollectionCmd::Show(set).into());
    h.state_mut()
        .dispatch(ViewCmd::Aside(Some(Aside::Browse)).into());
    h.state_mut()
        .dispatch(ViewCmd::BrowseSource(Some(Source::AllTracks)).into());
    steps(&mut h, 4);
    render(&mut h, "browse");
    let scopes = |h: &H| {
        let l = &h.state().panels.library;
        (
            l.main.browser.scope().clone(),
            l.browse.browser.scope().clone(),
        )
    };
    assert_eq!(scopes(&h), (Scope::Collection(set), Scope::All));
    assert_eq!(
        h.state().panels.library.browse.browser.shown().len(),
        ids.len()
    );

    // A track dragged from Browse into the playlist's (empty) list.
    let track = title(&h, ids[0]);
    let from = at(&h, &track).center();
    let list = h.state().panels.library.main.browser.strip.unwrap().rect;
    let to = Pos2::new(list.center().x, list.bottom() + 80.0);
    drag(&mut h, from, to, |_| {});
    settle_until(&mut h, |a| {
        a.collections.get(set).unwrap().tracks == vec![ids[0]]
    });
    assert_eq!(
        scopes(&h),
        (Scope::Collection(set), Scope::All),
        "both stay"
    );

    // Browse's own tree: a playlist picked there lists in Browse alone, with the focus.
    h.state_mut()
        .dispatch(ViewCmd::BrowseSource(Some(Source::Playlists)).into());
    steps(&mut h, 3);
    let rows: Vec<egui::Rect> = h.get_all_by_label("Other").map(|n| n.rect()).collect();
    assert_eq!(rows.len(), 2, "in both trees");
    let right = rows
        .iter()
        .max_by(|a, b| a.left().total_cmp(&b.left()))
        .unwrap();
    click_at(&mut h, right.center());
    steps(&mut h, 3);
    assert_eq!(
        scopes(&h),
        (Scope::Collection(set), Scope::Collection(other))
    );
    assert_eq!(h.state().panels.library.focused_pane, Pane::Browse);
    assert_eq!(
        h.state()
            .panels
            .library
            .focused_track(&h.state().panels.flow),
        None
    );

    // Its key strip filters its list, not the main one's. (The stand-in analysis
    // puts every track in 8A.)
    h.state_mut()
        .dispatch(ViewCmd::BrowseSource(Some(Source::AllTracks)).into());
    h.state_mut()
        .panels
        .library
        .browse
        .browser
        .set_scope(Scope::All);
    steps(&mut h, 3);
    let have = h.state().index.get(ids[0]).unwrap().key.expect("analysed");
    let other_key = crate::core::keys::Camelot {
        n: have.n % 12 + 1,
        minor: have.minor,
    };
    let click_key = |h: &mut H, k| {
        let chip = h
            .state()
            .panels
            .library
            .browse
            .browser
            .strip
            .unwrap()
            .cell(k);
        click_at(h, chip.center());
        steps(h, 3);
    };
    let browse_shown = |h: &H| h.state().panels.library.browse.browser.shown().len();
    click_key(&mut h, other_key);
    let lib = &mut h.state_mut().panels.library;
    assert_eq!(
        lib.browse.tables.get_mut(TableView::Library).keys(),
        [other_key].into()
    );
    assert!(
        lib.main
            .tables
            .get_mut(TableView::Library)
            .keys()
            .is_empty()
    );
    assert!(
        lib.main
            .tables
            .get_mut(TableView::Playlist)
            .keys()
            .is_empty()
    );
    assert_eq!(browse_shown(&h), 0, "none in {other_key:?}");
    click_key(&mut h, have);
    assert_eq!(browse_shown(&h), ids.len(), "all in {have:?}");
    // Clicked again: no key filter.
    click_key(&mut h, have);
    let lib = &mut h.state_mut().panels.library;
    assert!(
        lib.browse
            .tables
            .get_mut(TableView::Library)
            .keys()
            .is_empty()
    );
}

/// Hold what's being dragged at `pos` until `ok` (or fail after a couple of seconds).
fn hold_until(h: &mut H, pos: Pos2, ok: impl Fn(&EarshotApp) -> bool) {
    for _ in 0..200 {
        h.hover_at(pos);
        h.step();
        if ok(h.state()) {
            h.step();
            h.step();
            return;
        }
    }
    panic!("nothing opened under the drag");
}

/// One library: a dragged track held over an icon opens that source, over a closed
/// folder opens it, and over a playlist lists it, to drop into. It stays there after.
#[test]
fn a_held_drag_opens_sources_folders_and_playlists() {
    use crate::ui::panels::library::browser::Scope;
    let mut h = start("drag-spring");
    let ids = ids(&h);
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    let folder = make(&mut h, CollectionKind::Folder, "Box", vec![]);
    let inner = make(&mut h, CollectionKind::Playlist, "Inner", vec![ids[1]]);
    h.state_mut()
        .dispatch(CollectionCmd::Move(inner, Some(folder)).into());
    settle_until(&mut h, |a| {
        a.collections.get(inner).unwrap().parent == Some(folder)
    });
    h.state_mut()
        .panels
        .library
        .main
        .collections
        .set_open(folder, false);
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::AllTracks)).into());
    steps(&mut h, 4);

    let from = at(&h, &title(&h, ids[0])).center();
    let icon = at(&h, "Playlists and smart playlists").center();
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    h.hover_at(from + egui::vec2(-20.0, 0.0));
    h.step();
    h.hover_at(icon);
    h.step();
    h.step();
    render(&mut h, "drag-spring-icon");
    assert_eq!(h.state().prefs.layout().source, Some(Source::AllTracks));
    hold_until(&mut h, icon, |a| {
        a.prefs.layout().source == Some(Source::Playlists)
    });
    assert!(h.query_by_label("Inner").is_none(), "its folder is closed");
    let pos = at(&h, "Box").center();
    hold_until(&mut h, pos, |a| {
        let l = &a.panels.library.main.collections;
        l.visible(&a.collections, Section::Playlists).len() == 2
    });
    // (Let it unfold.)
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(
        *h.state().panels.library.main.browser.scope(),
        Scope::All,
        "the list is as it was"
    );
    let pos = at(&h, "Inner").center();
    hold_until(&mut h, pos, |a| {
        *a.panels.library.main.browser.scope() == Scope::Collection(inner)
    });
    assert_eq!(
        h.state().collections.get(inner).unwrap().tracks,
        vec![ids[1]],
        "nothing dropped yet"
    );
    let list = h.state().panels.library.main.browser.strip.unwrap().rect;
    let to = Pos2::new(list.center().x, list.bottom() + 120.0);
    h.hover_at(to);
    h.step();
    h.step();
    render(&mut h, "drag-spring-list");
    h.drop_at(to);
    h.step();
    settle_until(&mut h, |a| {
        a.collections.get(inner).unwrap().tracks == vec![ids[1], ids[0]]
    });
    assert_eq!(
        *h.state().panels.library.main.browser.scope(),
        Scope::Collection(inner)
    );
    // The list's columns are its own, not the ones dragged from.
    use crate::ui::panels::library::table::TableView;
    assert!(
        h.state().panels.library.main.tables.0[&TableView::Playlist]
            .sized
            .is_empty()
    );
}

/// Two libraries: the Browse pane has every source, with its own list of another
/// library; tracks go either way, and a crate held over opens in its own pane.
#[test]
fn both_libraries_have_every_source_and_tracks_drag_both_ways() {
    use crate::core::external::{ExtLibrary, ExtTrack, Node, NodeKind};
    use crate::core::sources::SourceKind;
    use crate::core::view::Aside;
    use crate::ui::panels::library::browser::Scope;
    let mut h = start("two-libraries");
    let ids = ids(&h);
    let dir = scratch_dir("two-libraries-files");
    std::fs::create_dir_all(&dir).unwrap();
    let theirs = dir.join("theirs.wav");
    std::fs::copy(&h.state().index.get(ids[0]).unwrap().path, &theirs).unwrap();
    let track = ExtTrack {
        id: "1".into(),
        location: theirs.to_string_lossy().into(),
        file: Some(theirs.clone()),
        stream: false,
        stream_ids: Default::default(),
        title: "Only in Mixxx".into(),
        artist: String::new(),
        album: String::new(),
        genre: String::new(),
        comment: String::new(),
        bpm: None,
        key: None,
        rating: 0,
        colour: None,
        duration_s: None,
        cues: vec![],
        grid: vec![],
    };
    let set = Node {
        name: "Mixxx set".into(),
        kind: NodeKind::Playlist,
        children: vec![],
        tracks: vec!["1".into()],
    };
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    let id = mixxx_showing(
        &mut h,
        "two-libraries-mixxx",
        ExtLibrary::for_test(vec![track], vec![set]),
    );
    let gig = make(&mut h, CollectionKind::Playlist, "Gig", ids[1..3].to_vec());
    let bin = make(&mut h, CollectionKind::Crate, "Bin", vec![]);

    // The main one on the playlist; Mixxx in Browse, opened by its own icon.
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Playlists)).into());
    h.state_mut().dispatch(CollectionCmd::Show(gig).into());
    h.state_mut()
        .dispatch(ViewCmd::Aside(Some(Aside::Browse)).into());
    steps(&mut h, 4);
    let right = |h: &H, label: &str| {
        h.get_all_by_label(label)
            .map(|n| n.rect())
            .max_by(|a, b| a.left().total_cmp(&b.left()))
            .unwrap()
    };
    let press = |h: &mut H, pos: Pos2| {
        h.hover_at(pos);
        h.step();
        h.drag_at(pos);
        h.step();
        h.drop_at(pos);
        steps(h, 3);
    };
    let manage = "Add a source: a music folder, a bucket, another library";
    assert_eq!(h.get_all_by_label(manage).count(), 2, "in both stacks");
    let icon = right(&h, "Mixxx: Mixxx").center();
    press(&mut h, icon);
    let mixxx = Some(Source::Program(SourceKind::Mixxx));
    assert_eq!(h.state().prefs.layout().browse_source, mixxx);
    assert_eq!(h.state().prefs.layout().source, Some(Source::Playlists));
    let node = right(&h, "☰ Mixxx set").center();
    press(&mut h, node);
    let l = &h.state().panels.library;
    assert_eq!(l.browse.external.open_list(), Some((id, Some(vec![0]))));
    assert_eq!(
        l.main.external.open_list(),
        Some((id, None)),
        "its own list, as it was"
    );
    render(&mut h, "two-libraries");

    // Its track dropped between the playlist's two: imported first, then put there.
    let row = at(&h, &title(&h, ids[2]));
    let from = right(&h, "Only in Mixxx").center();
    drag(
        &mut h,
        from,
        Pos2::new(row.center().x, row.top() + 2.0),
        |_| {},
    );
    steps(&mut h, 2);
    h.get_by_label("Import").click();
    settle_until(&mut h, |a| {
        let t = &a.collections.get(gig).unwrap().tracks;
        t.len() == 3 && t[0] == ids[1] && t[2] == ids[2] && t[1] > 0
    });

    // The other way: held over Browse's Crates icon, then its crate, then dropped in
    // its list. The main one stays on its playlist.
    let from = at(&h, &title(&h, ids[1])).center();
    let icon = right(&h, "Crates").center();
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    h.hover_at(from + egui::vec2(20.0, 0.0));
    h.step();
    hold_until(&mut h, icon, |a| {
        a.prefs.layout().browse_source == Some(Source::Crates)
    });
    let pos = right(&h, "Bin").center();
    hold_until(&mut h, pos, |a| {
        *a.panels.library.browse.browser.scope() == Scope::Collection(bin)
    });
    let list = h.state().panels.library.browse.browser.strip.unwrap().rect;
    let to = Pos2::new(list.center().x, list.bottom() + 80.0);
    h.hover_at(to);
    h.step();
    render(&mut h, "two-libraries-drop");
    h.drop_at(to);
    h.step();
    settle_until(&mut h, |a| {
        a.collections.get(bin).unwrap().tracks == vec![ids[1]]
    });
    assert_eq!(h.state().prefs.layout().source, Some(Source::Playlists));
    assert_eq!(
        *h.state().panels.library.main.browser.scope(),
        Scope::Collection(gig)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Browse pane's "+" makes a crate that opens there, named in its own tree; once
/// it's deleted, the pane is back on All tracks. The main browser stays as it was.
#[test]
fn a_crate_made_in_the_browse_pane_opens_there() {
    use crate::core::view::Aside;
    use crate::ui::panels::library::browser::Scope;
    let mut h = start("browse-new");
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::AllTracks)).into());
    h.state_mut()
        .dispatch(ViewCmd::Aside(Some(Aside::Browse)).into());
    h.state_mut()
        .dispatch(ViewCmd::BrowseSource(Some(Source::Crates)).into());
    steps(&mut h, 4);
    // (The tree's "+", the lowest: the decks have some too.)
    h.get_all_by_label("+")
        .max_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
        .unwrap()
        .click();
    steps(&mut h, 3);
    h.get_by_label("New crate").click();
    settle_until(&mut h, |a| a.collections.children(None).len() == 1);
    steps(&mut h, 3);
    render(&mut h, "browse-new");
    let id = h.state().collections.children(None)[0].id;
    let scopes = |h: &H| {
        let l = &h.state().panels.library;
        (
            l.main.browser.scope().clone(),
            l.browse.browser.scope().clone(),
        )
    };
    assert_eq!(scopes(&h), (Scope::All, Scope::Collection(id)));
    assert_eq!(h.state().prefs.layout().source, Some(Source::AllTracks));
    assert_eq!(h.state().panels.library.focused_pane, Pane::Browse);
    // Its name is being edited, in the tree that's showing.
    h.event(egui::Event::Text("Mine".into()));
    h.step();
    h.key_press(egui::Key::Enter);
    settle_until(&mut h, |a| a.collections.get(id).unwrap().name == "Mine");

    h.state_mut().dispatch(CollectionCmd::Delete(id).into());
    settle_until(&mut h, |a| a.collections.get(id).is_none());
    assert_eq!(scopes(&h), (Scope::All, Scope::All));
}

/// The suggestions have the key strip too: a click lists only that key's tracks, in
/// this pane alone, and another click on it lists them all again.
#[test]
fn the_suggestions_filter_by_key() {
    use crate::core::view::Aside;
    use crate::ui::panels::library::table::TableView;
    let mut h = start("suggest-keys");
    let id = ids(&h)[0];
    h.state_mut()
        .dispatch(ViewCmd::Aside(Some(Aside::Suggestions)).into());
    h.state_mut().load(Some(DeckId::new(0).unwrap()), id);
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    steps(&mut h, 4);
    render(&mut h, "suggest-keys");
    let count = |h: &H| h.state().panels.library.suggest.list.len();
    let all = count(&h);
    assert!(all > 0);
    // (The stand-in analysis puts every track in one key.)
    let have = h.state().index.get(id).unwrap().key.unwrap();
    let other = crate::core::keys::Camelot {
        n: have.n % 12 + 1,
        minor: have.minor,
    };
    let click = |h: &mut H, k| {
        let pos = h.state().panels.library.suggest.strip.unwrap().cell(k);
        let pos = pos.center();
        h.hover_at(pos);
        h.step();
        h.drag_at(pos);
        h.step();
        h.drop_at(pos);
        steps(h, 4);
    };
    click(&mut h, other);
    assert_eq!(count(&h), 0, "none in {other:?}");
    let tables = &mut h.state_mut().panels.library.main.tables;
    assert_eq!(tables.get_mut(TableView::Suggest).keys(), [other].into());
    assert!(tables.get_mut(TableView::Library).keys().is_empty());
    click(&mut h, have);
    assert_eq!(count(&h), all);
    click(&mut h, have);
    let tables = &mut h.state_mut().panels.library.main.tables;
    assert!(tables.get_mut(TableView::Suggest).keys().is_empty());
    assert_eq!(count(&h), all);
}

/// A playlist's rows reorder with the Browse pane open beside it (on Playlists).
#[test]
fn playlist_rows_reorder_beside_the_browse_pane() {
    use crate::core::view::Aside;
    let mut h = start("reorder-browse");
    let ids = ids(&h);
    let list = make(&mut h, CollectionKind::Playlist, "Gig", ids[..3].to_vec());
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Playlists)).into());
    h.state_mut()
        .dispatch(ViewCmd::Aside(Some(Aside::Browse)).into());
    h.state_mut()
        .dispatch(ViewCmd::BrowseSource(Some(Source::Playlists)).into());
    h.state_mut().dispatch(CollectionCmd::Show(list).into());
    steps(&mut h, 4);
    render(&mut h, "reorder-browse");
    let rows = |h: &H, id| {
        let mut r: Vec<egui::Rect> = h
            .get_all_by_label(&title(h, id))
            .map(|n| n.rect())
            .collect();
        r.sort_by(|a, b| a.left().total_cmp(&b.left()));
        r
    };
    let last = rows(&h, ids[2])[0].center();
    let first = rows(&h, ids[0])[0];
    drag(
        &mut h,
        last,
        Pos2::new(first.center().x, first.top()),
        |_| {},
    );
    settle_until(&mut h, |a| {
        a.collections.get(list).unwrap().tracks == vec![ids[2], ids[0], ids[1]]
    });

    // And in the Browse pane, on the same playlist.
    let other = make(&mut h, CollectionKind::Playlist, "Other", ids[..3].to_vec());
    h.state_mut().panels.library.browse.browser.set_scope(
        crate::ui::panels::library::browser::Scope::Collection(other),
    );
    steps(&mut h, 4);
    render(&mut h, "reorder-browse-right");
    let right = |h: &H, id| *rows(h, id).last().unwrap();
    let last = right(&h, ids[2]).center();
    let first = right(&h, ids[0]);
    assert!(last.x > 900.0, "in the Browse pane: {last:?}");
    drag(
        &mut h,
        last,
        Pos2::new(first.center().x, first.top()),
        |_| {},
    );
    settle_until(&mut h, |a| {
        a.collections.get(other).unwrap().tracks == vec![ids[2], ids[0], ids[1]]
    });

    // Filtered by key, even one every track is in: no new place, and a note says why.
    use crate::ui::panels::library::table::TableView;
    let key = h.state().index.get(ids[0]).unwrap().key.expect("analysed");
    h.state_mut()
        .panels
        .library
        .main
        .tables
        .get_mut(TableView::Playlist)
        .set_keys([key].into());
    steps(&mut h, 3);
    let before = h.state().collections.get(list).unwrap().tracks.clone();
    let last = rows(&h, before[2])[0].center();
    let first = rows(&h, before[0])[0];
    drag(
        &mut h,
        last,
        Pos2::new(first.center().x, first.top()),
        |h| {
            render(h, "reorder-filtered");
        },
    );
    steps(&mut h, 3);
    assert_eq!(h.state().collections.get(list).unwrap().tracks, before);
}

/// A playlist can have a track twice: adding one it has asks first, and then each copy
/// is selected, moved and removed on its own.
#[test]
fn a_playlists_copies_of_a_track_are_handled_apart() {
    use super::repeats::{ADD_AGAIN, ONLY_NEW};
    let mut h = start("playlist-repeats");
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    let ids = ids(&h);
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let list = make(&mut h, CollectionKind::Playlist, "Gig", vec![a, b]);
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Playlists)).into());
    h.state_mut().dispatch(CollectionCmd::Show(list).into());
    steps(&mut h, 4);
    let entries = |a: &EarshotApp| a.collections.get(list).unwrap().tracks.clone();
    let add = |h: &mut H, tracks: Vec<i64>| {
        h.state_mut()
            .dispatch(CollectionCmd::AddTracks { to: list, tracks }.into());
        steps(h, 3);
    };

    // One it has: asked, and Cancel leaves it alone.
    add(&mut h, vec![a]);
    render(&mut h, "playlist-repeats-ask");
    h.get_by_label("Already in \"Gig\". Add it again?");
    assert!(h.query_by_label(ONLY_NEW).is_none());
    h.get_by_label("Cancel").click();
    steps(&mut h, 3);
    assert!(h.state().asking_repeats.is_none());
    assert_eq!(entries(h.state()), [a, b]);

    // Some new: only those, if wanted. One it doesn't have isn't asked about.
    add(&mut h, vec![b, c]);
    h.get_by_label(ONLY_NEW).click();
    settle_until(&mut h, |s| entries(s) == [a, b, c]);
    add(&mut h, vec![ids[3]]);
    assert!(h.state().asking_repeats.is_none());
    settle_until(&mut h, |s| entries(s) == [a, b, c, ids[3]]);
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |s| entries(s) == [a, b, c]);

    // (The decks have buttons called that too.)
    let marks = |h: &H| h.query_all_by_label("×2").count();
    steps(&mut h, 3);
    let others = marks(&h);

    // Put in at a place, on purpose.
    h.state_mut().dispatch(
        CollectionCmd::Insert {
            playlist: list,
            tracks: vec![a],
            at: 2,
        }
        .into(),
    );
    steps(&mut h, 3);
    h.get_by_label(ADD_AGAIN).click();
    settle_until(&mut h, |s| entries(s) == [a, b, a, c]);
    steps(&mut h, 3);

    // A click takes one copy, not both.
    let rows = |h: &H, id| {
        let mut r: Vec<egui::Rect> = h
            .get_all_by_label(&title(h, id))
            .map(|n| n.rect())
            .filter(|r| r.left() < 1000.0)
            .collect();
        r.sort_by(|a, b| a.top().total_cmp(&b.top()));
        r
    };
    let picked = |h: &H| h.state().panels.library.main.browser.selected_entries();
    let copies = rows(&h, a);
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert_eq!(marks(&h), others + 2, "both are marked");
    // The second one dragged to the top: only it moves, and it stays selected.
    let to = Pos2::new(copies[0].center().x, copies[0].top());
    drag(&mut h, copies[1].center(), to, |h| {
        assert_eq!(picked(h), [2]);
    });
    settle_until(&mut h, |s| entries(s) == [a, a, b, c]);
    steps(&mut h, 3);
    assert_eq!(picked(&h), [0]);
    render(&mut h, "playlist-repeats");

    // Below the others again, then one is removed from the menu: the other stays.
    h.state_mut().dispatch(
        CollectionCmd::MoveEntries {
            playlist: list,
            from: vec![0],
            to: 3,
        }
        .into(),
    );
    settle_until(&mut h, |s| entries(s) == [a, b, a, c]);
    steps(&mut h, 3);
    assert_eq!(picked(&h), [2], "the same copy");
    let second = rows(&h, a)[1].center();
    h.hover_at(second);
    h.step();
    h.get_all_by_label(&title(&h, a))
        .max_by(|x, y| x.rect().top().total_cmp(&y.rect().top()))
        .unwrap()
        .click_secondary();
    steps(&mut h, 3);
    h.get_by_label("Remove from \"Gig\"").click();
    settle_until(&mut h, |s| entries(s) == [a, b, c]);
    steps(&mut h, 3);
    assert!(picked(&h).is_empty(), "the other copy isn't picked instead");
    assert_eq!(marks(&h), others);
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |s| entries(s) == [a, b, a, c]);
}

/// Folders in a section: made, nested and their contents listed; a playlist can't
/// go in a crate folder.
#[test]
fn folders_in_each_section() {
    let mut h = start("folders");
    let ids = ids(&h);
    h.state_mut().dispatch(
        CollectionCmd::CreateFolder {
            section: Section::Crates,
            parent: None,
        }
        .into(),
    );
    settle_until(&mut h, |a| a.collections.children(None).len() == 1);
    let folder = h.state().collections.children(None)[0].id;
    assert_eq!(
        h.state().collections.get(folder).unwrap().section,
        Section::Crates
    );
    let inner = make(&mut h, CollectionKind::Crate, "Inner", ids[..2].to_vec());
    h.state_mut()
        .dispatch(CollectionCmd::Move(inner, Some(folder)).into());
    settle_until(&mut h, |a| {
        a.collections.get(inner).unwrap().parent == Some(folder)
    });
    let list = make(&mut h, CollectionKind::Playlist, "P", vec![]);
    assert!(!h.state().collections.can_move(list, Some(folder)));
    // A folder lists everything inside it.
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Crates)).into());
    h.state_mut().dispatch(CollectionCmd::Show(folder).into());
    steps(&mut h, 3);
    for id in &ids[..2] {
        h.get_by_label(&title(&h, *id));
    }
    assert!(h.query_by_label(&title(&h, ids[2])).is_none());
    // A column filter shows as a chip; the rating and colour columns can be added.
    {
        use crate::ui::panels::library::table::{ColumnId, Filter, TableView};
        let t = h
            .state_mut()
            .panels
            .library
            .main
            .tables
            .get_mut(TableView::Folder);
        *t.filter_mut(ColumnId::Bpm) = Filter::Text(">=100".into());
        t.toggle_column(ColumnId::Rating);
        t.toggle_column(ColumnId::Colour);
    }
    steps(&mut h, 3);
    render(&mut h, "folders");
}

/// The browse knob reaches every pane: Next goes from the sources into a tree, into
/// a folder, into a crate's tracks; Prev comes back out (closing the folder) to the
/// sources, where turning picks another source. Whatever it's on shows at once.
#[test]
fn browsing_with_the_knob() {
    use crate::ui::panels::library::Level;
    let mut h = start("browse-knob");
    let ids = ids(&h);
    h.state_mut().dispatch(
        CollectionCmd::CreateFolder {
            section: Section::Crates,
            parent: None,
        }
        .into(),
    );
    settle_until(&mut h, |a| a.collections.children(None).len() == 1);
    let folder = h.state().collections.children(None)[0].id;
    let inner = make(&mut h, CollectionKind::Crate, "Inner", ids[..2].to_vec());
    h.state_mut()
        .dispatch(CollectionCmd::Move(inner, Some(folder)).into());
    settle_until(&mut h, |a| {
        a.collections.get(inner).unwrap().parent == Some(folder)
    });
    make(&mut h, CollectionKind::Crate, "Top", ids[2..3].to_vec());
    use crate::ui::panels::library::TreeKey;
    let lib = |h: &H| {
        let l = &h.state().panels.library;
        let id = match &l.tree_cursor {
            Some(TreeKey::Collection(id)) => Some(*id),
            _ => None,
        };
        (l.level, id)
    };
    let showing = |h: &H| h.state().panels.library.main.browser.scope().clone();
    let nav = |h: &mut H, cmd: ViewCmd| {
        h.state_mut().dispatch(cmd.into());
        steps(h, 3);
    };
    nav(&mut h, ViewCmd::Source(Some(Source::Crates)));
    assert_eq!(lib(&h).0, Level::Sources);
    // Into the tree: on its first row, shown.
    nav(&mut h, ViewCmd::PaneStep(1));
    let rows = {
        let a = h.state();
        a.panels
            .library
            .main
            .collections
            .visible(&a.collections, Section::Crates)
    };
    assert_eq!(lib(&h), (Level::Tree, Some(rows[0].0)));
    // Turn to the folder, and go into it: on the crate inside, its tracks listed.
    let at = rows.iter().position(|(id, _)| *id == folder).unwrap() as i32;
    nav(&mut h, ViewCmd::Browse(at));
    assert_eq!(lib(&h), (Level::Tree, Some(folder)));
    // (It's open: pressed, it closes, as a click on it does, and the knob stays.)
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(lib(&h), (Level::Tree, Some(folder)));
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(lib(&h), (Level::Tree, Some(inner)));
    assert_eq!(showing(&h), Scope::Collection(inner));
    render(&mut h, "browse-knob");
    // Into its tracks, on the first: the knob moves on through them.
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(lib(&h).0, Level::List);
    let focused = |h: &H| h.state().panels.library.main.browser.focused();
    let first = h.state().panels.library.main.browser.shown()[0];
    assert_eq!(focused(&h), Some(first));
    nav(&mut h, ViewCmd::Browse(1));
    assert_eq!(
        focused(&h),
        Some(h.state().panels.library.main.browser.shown()[1])
    );
    // Back out: the crate, then its folder (closed), then the sources.
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(lib(&h), (Level::Tree, Some(inner)));
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(lib(&h), (Level::Tree, Some(folder)));
    let a = h.state();
    let rows = a
        .panels
        .library
        .main
        .collections
        .visible(&a.collections, Section::Crates);
    assert!(rows.iter().all(|(id, _)| *id != inner), "the folder closed");
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(lib(&h).0, Level::Sources);
    // Turning there picks the next source, at once.
    nav(&mut h, ViewCmd::Browse(1));
    assert_eq!(h.state().prefs.layout().source, Some(Source::Flows));
    nav(&mut h, ViewCmd::Browse(-2));
    assert_eq!(h.state().prefs.layout().source, Some(Source::Playlists));
    // Manage goes no further than itself: Next stays, Prev comes back.
    nav(&mut h, ViewCmd::Source(Some(Source::Manage)));
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(lib(&h).0, Level::Inside);
    nav(&mut h, ViewCmd::Browse(1));
    assert_eq!(h.state().prefs.layout().source, Some(Source::Manage));
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(lib(&h).0, Level::Sources);
    // The earshot library: into its lists (all of them, the duplicates, the History,
    // then by analysis while that's open), not its tracks.
    use crate::ui::panels::library::browser::AllRow;
    nav(&mut h, ViewCmd::Source(Some(Source::AllTracks)));
    nav(&mut h, ViewCmd::PaneStep(1));
    let all = |h: &H| h.state().panels.library.tree_cursor.clone();
    assert_eq!(lib(&h).0, Level::Tree);
    assert_eq!(all(&h), Some(TreeKey::All(AllRow::All)));
    nav(&mut h, ViewCmd::Browse(1));
    assert_eq!(all(&h), Some(TreeKey::All(AllRow::Duplicates)));
    // By analysis is shut: the History is the last row.
    nav(&mut h, ViewCmd::Browse(5));
    assert_eq!(all(&h), Some(TreeKey::All(AllRow::History)));
    assert!(h.query_by_label_contains("Not analysed").is_none());
    h.get_by_label("By analysis").click();
    steps(&mut h, 3);
    h.get_by_label_contains("Not analysed");
    nav(&mut h, ViewCmd::Browse(1));
    assert!(matches!(all(&h), Some(TreeKey::All(AllRow::Status(_)))));
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(lib(&h).0, Level::List);
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert!(matches!(all(&h), Some(TreeKey::All(AllRow::Status(_)))));
}

/// Related tracks opens the suggestions with the knob on them; VIEW hides the decks.
#[test]
fn related_tracks_and_a_bigger_library() {
    let mut h = start("related");
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    steps(&mut h, 2);
    let cmd = |name: &str| {
        crate::core::bus::Control::parse(name, None)
            .unwrap()
            .0
            .command(1.0)
            .unwrap()
    };
    h.state_mut().dispatch(cmd("library_related_tracks_toggle"));
    steps(&mut h, 3);
    assert_eq!(
        h.state().prefs.layout().aside,
        Some(crate::core::view::Aside::Suggestions)
    );
    assert_eq!(h.state().panels.library.focused_pane, Pane::Suggest);
    // Again: closed, the knob back on the track list.
    h.state_mut().dispatch(cmd("library_related_tracks_toggle"));
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.layout().aside, None);
    assert_eq!(h.state().panels.library.focused_pane, Pane::Library);
    let decks = |h: &H| h.query_all_by_label("SYNC").count();
    assert_eq!(decks(&h), 2);
    h.state_mut().dispatch(cmd("ui_library_maximize_toggle"));
    steps(&mut h, 10);
    assert_eq!(decks(&h), 2, "the decks stay (the waveforms go)");
    assert!(!h.state().shell.waves);
}

/// The waveforms hidden in Perform (Space) still show in Prepare, where Space plays
/// and nothing could bring them back; and are hidden again back in Perform.
#[test]
fn prepare_always_shows_the_waveforms() {
    let mut h = start("prepare-waves");
    h.state_mut()
        .dispatch(ViewCmd::ToggleLibraryMaximized.into());
    steps(&mut h, 3);
    assert!(!h.state().shell.waves);
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    steps(&mut h, 3);
    assert!(h.state().shell.waves, "Prepare shows them");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 3);
    assert!(!h.state().shell.waves, "Perform keeps them hidden");
}

/// "Add to Flow ▸ <Flow>" in the track menu adds a card that follows nothing.
#[test]
fn add_to_flow_from_the_track_menu() {
    let mut h = start("add-to-flow");
    let ids = ids(&h);
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    let flow = make(&mut h, CollectionKind::Flow, "Warm-up", vec![ids[0]]);
    steps(&mut h, 2);
    h.get_by_label(&title(&h, ids[3])).click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Add to Flow ⏵").click();
    steps(&mut h, 2);
    h.get_by_label("Warm-up").click();
    settle_until(&mut h, |a| {
        a.collections.get(flow).unwrap().tracks.len() == 2
    });
    let c = h.state().collections.get(flow).unwrap();
    assert!(c.tracks.contains(&ids[3]));
    assert!(!c.linear, "two starting cards: not linked");
}

/// Add to Playlist ⏵ New playlist, from the track menu in All tracks: the library goes
/// to the Playlists tab with the new playlist open, picked, and its name ready to type.
#[test]
fn a_new_playlist_from_the_track_menu_opens_in_playlists() {
    use crate::ui::panels::library::browser::Scope;
    let mut h = start("new-playlist-from-menu");
    let ids = ids(&h);
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::AllTracks)).into());
    steps(&mut h, 2);
    h.get_by_label(&title(&h, ids[1])).click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Add to Playlist ⏵").click();
    steps(&mut h, 2);
    h.get_by_label("New playlist").click();
    let made = |a: &EarshotApp| {
        a.collections
            .children_in(Section::Playlists, None)
            .into_iter()
            .find(|c| c.kind == CollectionKind::Playlist)
            .map(|c| c.id)
    };
    settle_until(&mut h, |a| made(a).is_some());
    steps(&mut h, 3);
    let id = made(h.state()).unwrap();
    let a = h.state();
    assert_eq!(a.prefs.layout().source, Some(Source::Playlists));
    assert_eq!(
        a.panels.library.main.browser.scope(),
        &Scope::Collection(id)
    );
    assert_eq!(a.collections.get(id).unwrap().tracks, vec![ids[1]]);
    name_ready_to_type(&h, "New playlist");
    render(&mut h, "new-playlist-from-menu");
}

/// The focus is on a field holding `name`, all of it selected to type over.
fn name_ready_to_type(h: &H, name: &str) {
    let focused = h
        .ctx
        .memory(|m| m.focused())
        .expect("a field has the focus");
    let state = egui::TextEdit::load_state(&h.ctx, focused).expect("it's a text field");
    let range = state.cursor.char_range().expect("with a selection");
    let (a, b) = (range.primary.index, range.secondary.index);
    assert_eq!(
        (a.min(b), a.max(b)),
        (0, name.chars().count()),
        "all of {name:?} selected"
    );
}

/// Add to Playlist ⏵ New playlist from a deck's menu, in the FX lab's Lab tab: the
/// lab goes to its Library tab, with the new playlist holding the deck's track open,
/// and its name selected to type over.
#[test]
fn a_new_playlist_from_a_deck_menu_shows_the_library() {
    use crate::ui::panels::fx_lab::LabTab;
    use crate::ui::panels::library::browser::Scope;
    let mut h = start("new-playlist-from-deck");
    let track = ids(&h)[1];
    let deck = DeckId::new(0).unwrap();
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::Load(track)));
    let on = |a: &EarshotApp| a.player.lock().unwrap().session(deck).track_id;
    settle_until(&mut h, |a| on(a) == Some(track));
    h.state_mut().dispatch(ViewCmd::SetMode(Mode::FxLab).into());
    steps(&mut h, 2);
    assert_eq!(h.state().panels.fx_lab.tab, LabTab::Lab);
    // The deck's title (drawn before the library's rows).
    h.get_all_by_label(&title(&h, track))
        .next()
        .unwrap()
        .click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Add to Playlist ⏵").click();
    steps(&mut h, 2);
    h.get_by_label("New playlist").click();
    let made = |a: &EarshotApp| {
        a.collections
            .children_in(Section::Playlists, None)
            .into_iter()
            .find(|c| c.kind == CollectionKind::Playlist)
            .map(|c| c.id)
    };
    settle_until(&mut h, |a| made(a).is_some());
    steps(&mut h, 3);
    let id = made(h.state()).unwrap();
    let a = h.state();
    assert_eq!(a.panels.fx_lab.tab, LabTab::Library);
    assert_eq!(a.prefs.layout().source, Some(Source::Playlists));
    assert_eq!(
        a.panels.library.main.browser.scope(),
        &Scope::Collection(id)
    );
    assert_eq!(a.collections.get(id).unwrap().tracks, vec![track]);
    name_ready_to_type(&h, "New playlist");
    render(&mut h, "new-playlist-from-deck");
}

/// In Prepare, the suggestions' Auto is the deck loaded, and then playing, as in
/// Perform (before that, the selected track). Then the
/// suggestions take focus: browsing and "load selected" use them.
#[test]
fn auto_in_prepare_is_the_loaded_then_playing_deck() {
    let mut h = start("prepare-auto");
    let id = ids(&h)[1];
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    let auto = |h: &H| {
        let r = h.state().panels.library.suggest.reference;
        r.map(|r| (r.id, r.deck, r.playing))
    };
    steps(&mut h, 3);
    press(&mut h, egui::Modifiers::NONE, Key::ArrowDown);
    steps(&mut h, 3);
    let picked = h.state().panels.library.main.browser.focused();
    assert!(picked.is_some());
    assert_eq!(auto(&h), picked.map(|p| (p, None, false)), "nothing loaded");
    h.state_mut().dispatch(LibraryCmd::Load(id).into());
    let prep = DeckId::new(0).unwrap();
    settle_until(&mut h, |a| a.panels.decks[prep.index()].wave.is_some());
    steps(&mut h, 3);
    assert_eq!(auto(&h), Some((id, Some(prep.index()), false)));
    h.state_mut().dispatch(Command::from((
        prep,
        EngineCmd::Play(earshot_engine::Set::On),
    )));
    settle_until(&mut h, |a| {
        a.panels
            .library
            .suggest
            .reference
            .is_some_and(|r| r.id == id && r.deck == Some(prep.index()) && r.playing)
    });
    render(&mut h, "prepare-auto");

    let app = h.state_mut();
    app.dispatch(ViewCmd::FocusPane(Pane::Suggest).into());
    app.dispatch(ViewCmd::Browse(1).into());
    let pick = app.panels.library.suggest.focused().expect("a suggestion");
    assert_eq!(
        app.panels.library.focused_track(&app.panels.flow),
        Some(pick)
    );
    // Onto the other deck: deck 1 is playing.
    let a = DeckId::new(1).unwrap();
    app.dispatch(ViewCmd::LoadSelected(a).into());
    settle_until(&mut h, |app| app.panels.decks[a.index()].wave.is_some());
    assert_eq!(
        h.state().player.lock().unwrap().session(a).track_id,
        Some(pick)
    );
}

mod audio_watch;
mod bucket;
mod controller_hotplug;
mod cpu_strain;
mod external;
mod history;
mod metadata;
mod quick;
mod sampler;
mod tempo_lock;

/// The text columns fit their contents; clicking a row sizes nothing, and dragging
/// the edge between Title and Artist sizes Title only.
#[test]
fn library_columns_fit_their_contents_until_dragged() {
    use crate::ui::panels::library::table::{ColumnId, TableView, auto_widths};
    let mut h = start("columns");
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    steps(&mut h, 3);
    render(&mut h, "columns");
    let auto = auto_widths(&h.ctx, &h.state().index);
    let head = at(&h, "Title");
    let artist = at(&h, "Artist");
    // The text columns share the spare room: Title is wider than its fit, and the
    // last column ends near the pane's right edge.
    assert!(
        artist.left() - head.left() > auto[&ColumnId::Title] + 50.0,
        "{head:?} {artist:?} {auto:?}"
    );
    let pane = at(&h, "4 tracks");
    let time = h
        .get_all_by_label("Time")
        .map(|n| n.rect())
        .find(|r| r.top() > pane.bottom())
        .expect("the Time header");
    assert!(pane.right() - time.left() < 120.0, "{time:?} {pane:?}");
    let row = title(&h, ids(&h)[0]);
    h.get_by_label(&row).click();
    steps(&mut h, 3);
    let state = |h: &H| h.state().panels.library.main.tables.0[&TableView::Library].clone();
    assert!(state(&h).sized.is_empty());

    let edge = Pos2::new(artist.left() - 4.0, artist.center().y);
    drag(&mut h, edge, edge + egui::vec2(60.0, 0.0), |_| {});
    let s = state(&h);
    assert_eq!(
        s.sized.iter().copied().collect::<Vec<_>>(),
        [ColumnId::Title]
    );
    let w = s.columns.iter().find(|c| c.0 == ColumnId::Title).unwrap().1;
    assert!(w > auto[&ColumnId::Title] + 30.0, "{w}");
}

/// Keylock and quantise come back as they were after a restart, per player.
#[test]
fn deck_options_survive_a_restart() {
    use crate::core::settings::{self, DeckOptions};
    let mut h = start_with("deck-options", stand_in);
    let deck1 = DeckId::new(0).unwrap();
    h.state_mut()
        .dispatch((deck1, EngineCmd::Keylock(earshot_engine::Set::Off)).into());
    h.state_mut().dispatch(
        (
            DeckId::new(0).unwrap(),
            EngineCmd::Quantize(earshot_engine::Set::Off),
        )
            .into(),
    );
    let want = |o: &[DeckOptions]| {
        o.first().is_some_and(|d| !d.keylock)
            && o.get(DeckId::new(0).unwrap().index())
                .is_some_and(|d| !d.quantize)
    };
    settle_until(&mut h, |a| {
        settings::read::<Vec<DeckOptions>>(&a.lib.store.reader, settings::DECK_OPTIONS)
            .is_some_and(|o| want(&o))
    });
    drop(h);

    // The same database, a new app.
    let dir = scratch_dir("deck-options");
    let services = Services {
        folders: crate::core::folders::Folders::all_in(&dir),
        null_audio: true,
        worker: stand_in,
        midi: false,
        secrets: std::sync::Arc::new(crate::core::bucket::MemorySecrets::default()),
    };
    let mut h = build("deck-options", services);
    settle_until(&mut h, |a| {
        a.frame
            .snap
            .as_ref()
            .is_some_and(|s| !s.deck(deck1).keylock && !s.deck(DeckId::new(0).unwrap()).quantize)
    });
}

/// The deck's tabs switch between the player's controls and the grid editor without
/// moving anything: CUE and the tabs stay put.
#[test]
fn deck_pages_switch_in_place() {
    let mut h = start("deck-pages");
    let id = ids(&h)[0];
    h.state_mut().dispatch(LibraryCmd::Load(id).into());
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    steps(&mut h, 5);
    let place = |h: &H| {
        let first = |label: &str| h.get_all_by_label(label).next().unwrap().rect();
        (
            first("CUE"),
            first("Player controls"),
            first("Grid controls"),
            first("Stem controls"),
        )
    };
    let before = place(&h);
    h.get_all_by_label("Grid controls").next().unwrap().click();
    steps(&mut h, 5);
    assert!(
        h.query_all_by_label("Anchor 1 here").count() > 0,
        "the grid editor"
    );
    assert_eq!(place(&h), before);
    // Stems have a tab of their own.
    h.get_all_by_label("Stem controls").next().unwrap().click();
    steps(&mut h, 5);
    assert!(h.query_all_by_label("STEMS").count() > 0, "the stems page");
    assert_eq!(place(&h), before);
    render(&mut h, "deck-pages-stems");
    h.get_all_by_label("Player controls")
        .next()
        .unwrap()
        .click();
    steps(&mut h, 5);
    assert_eq!(place(&h), before);
    assert_eq!(
        h.query_all_by_label("STEMS").count(),
        0,
        "not on the player page"
    );
}

/// Vinyl mode turns on and off from its VINYL label only, not a click on the ring.
#[test]
fn only_the_vinyl_label_toggles_vinyl_mode() {
    let mut h = start("vinyl");
    steps(&mut h, 5);
    let deck = DeckId::new(0).unwrap();
    let vinyl = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().deck(deck).vinyl;
    let on = vinyl(h.state());
    // The middle of the ring (its BPM): nothing.
    let label = h.get_all_by_label("VINYL").next().unwrap().rect();
    let ring = label.center() + vec2(0.0, 25.0);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: ring,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    }
    steps(&mut h, 5);
    assert_eq!(vinyl(h.state()), on);
    h.get_all_by_label("VINYL").next().unwrap().click();
    settle_until(&mut h, |a| vinyl(a) != on);
}

/// SLIP, at the bottom of the jog ring, turns slip mode on and off.
#[test]
fn the_slip_label_toggles_slip_mode() {
    let mut h = start("slip");
    steps(&mut h, 5);
    let deck = DeckId::new(0).unwrap();
    let slip = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().deck(deck).slip;
    assert!(!slip(h.state()));
    // Under VINYL, inside the same ring.
    let vinyl = h.get_all_by_label("VINYL").next().unwrap().rect();
    let label = h.get_all_by_label("SLIP").next().unwrap().rect();
    assert!(label.top() > vinyl.bottom() && (label.center().x - vinyl.center().x).abs() < 1.0);
    h.get_all_by_label("SLIP").next().unwrap().click();
    settle_until(&mut h, slip);
    // Playing, in a loop: the track plays on underneath, a second playhead.
    let id = ids(&h)[0];
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    let cmd = |c| Command::from((deck, c));
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::SeekFraction(0.3)));
    h.state_mut()
        .dispatch(cmd(EngineCmd::Play(earshot_engine::Set::On)));
    steps(&mut h, 5);
    h.state_mut().dispatch(cmd(EngineCmd::BeatLoop(1.0)));
    settle_until(&mut h, |a| {
        a.frame
            .snap
            .as_ref()
            .unwrap()
            .deck(deck)
            .slip_position
            .is_some()
    });
    // A second on, the track is well past the one-beat loop underneath (which may
    // start on the beat just ahead: the nearest).
    play(&mut h, 1.0);
    let d = h.state().frame.snap.as_ref().unwrap().deck(deck);
    assert!(
        d.slip_position
            .zip(d.loop_out)
            .is_some_and(|(p, out)| p > out + 0.25),
        "{d:?}"
    );
    render(&mut h, "slip");
    h.get_all_by_label("SLIP").next().unwrap().click();
    settle_until(&mut h, |a| !slip(a));
}

/// The grid editor's BPM box: a BPM typed in is set on Enter.
#[test]
fn typing_a_bpm_in_the_grid_editor_sets_it() {
    let mut h = start("grid-bpm");
    let id = ids(&h)[0];
    h.state_mut().dispatch(LibraryCmd::Load(id).into());
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    steps(&mut h, 5);
    h.get_all_by_label("Grid controls").next().unwrap().click();
    steps(&mut h, 5);
    let bpm = |a: &EarshotApp| a.index.get(id).unwrap().bpm;
    let shown = format!("{:.2}", bpm(h.state()).unwrap());
    let field = h.get_all_by_value(&shown).next().unwrap();
    field.click();
    steps(&mut h, 2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.get_all_by_value(&shown)
        .next()
        .unwrap()
        .type_text("128.5");
    steps(&mut h, 2);
    h.key_press(egui::Key::Enter);
    settle_until(&mut h, |a| bpm(a) == Some(128.5));
}

/// Hot cues play on when pressed unless Settings > Decks says "Play while held"; the
/// choice is saved and reaches the player.
#[test]
fn hotcue_mode_setting() {
    use crate::core::settings;
    use crate::core::view::SettingsTab;
    use earshot_engine::HotcueMode;
    let mut h = start("hotcue-mode");
    assert_eq!(
        h.state().player.lock().unwrap().hotcue_mode,
        HotcueMode::PlayOnPress
    );
    h.state_mut()
        .dispatch(ViewCmd::Settings(SettingsTab::Decks).into());
    steps(&mut h, 3);
    render(&mut h, "settings-decks");
    h.get_by_label("Play while held").click();
    steps(&mut h, 3);
    assert_eq!(
        h.state().player.lock().unwrap().hotcue_mode,
        HotcueMode::PlayWhileHeld
    );
    settle_until(&mut h, |a| {
        settings::read::<HotcueMode>(&a.lib.store.reader, settings::HOTCUE_MODE)
            == Some(HotcueMode::PlayWhileHeld)
    });
}

/// Settings > Decks can cue new loads at the track's start instead of its first
/// beat; the choice is saved and reaches the player, and a load then cues at 0 s.
#[test]
fn cue_first_beat_setting() {
    use crate::core::settings;
    use crate::core::view::SettingsTab;
    let mut h = start("cue-first-beat");
    assert!(h.state().player.lock().unwrap().cue_first_beat);
    h.state_mut()
        .dispatch(ViewCmd::Settings(SettingsTab::Decks).into());
    steps(&mut h, 3);
    h.get_by_label("Automatically set initial cue to first detected beat")
        .click();
    steps(&mut h, 3);
    assert!(!h.state().player.lock().unwrap().cue_first_beat);
    settle_until(&mut h, |a| {
        settings::read::<bool>(&a.lib.store.reader, settings::CUE_FIRST_BEAT) == Some(false)
    });

    let id = ids(&h)[1];
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(LibraryCmd::Load(id).into());
    settle_until(&mut h, |a| {
        a.frame.deck(DeckId::new(0).unwrap()).grid.is_some()
    });
    let snap = h.state().frame.snap.as_ref().unwrap().decks[0];
    assert_eq!(snap.cue_point, 0.0);
}

/// A load onto a playing deck is refused, with a notice, unless the setting allows it.
#[test]
fn loading_onto_a_playing_deck() {
    use crate::core::settings;
    let mut h = start("load-while-playing");
    let deck = DeckId::new(0).unwrap();
    let ids = ids(&h);
    assert!(!h.state().settings.load_while_playing, "refused by default");
    h.state_mut().load(Some(deck), ids[0]);
    settle_until(&mut h, |a| a.frame.deck(deck).grid.is_some());
    h.state_mut()
        .dispatch((deck, EngineCmd::Play(Set::On)).into());
    settle(&mut h);
    assert!(h.state().panels.decks[0].playing());
    let loaded = |h: &H| h.state().frame.snap.as_ref().unwrap().deck(deck).track_id;

    let before = loaded(&h);
    assert_eq!(h.state_mut().load(Some(deck), ids[1]), None);
    settle(&mut h);
    assert_eq!(loaded(&h), before, "still the track on air");
    let notice = h
        .state()
        .notices
        .shown()
        .last()
        .expect("a notice")
        .text
        .clone();
    assert!(notice.contains("Deck A is playing"), "{notice}");

    h.state_mut()
        .dispatch(Command::App(AppCmd::LoadWhilePlaying(true)));
    settle_until(&mut h, |a| {
        settings::read::<bool>(&a.lib.store.reader, settings::LOAD_WHILE_PLAYING) == Some(true)
    });
    assert!(h.state_mut().load(Some(deck), ids[1]).is_some());
    settle_until(&mut h, |a| {
        a.frame.snap.as_ref().unwrap().deck(deck).track_id != before
    });
}

/// Prepare's Export tab draws: what to export on the left, where to on the right.
#[test]
fn export_tab() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("export_tab");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut()
        .dispatch(ViewCmd::Tool(crate::core::view::Tool::Export).into());
    steps(&mut h, 3);
    h.get_by_label("From");
    h.get_by_label("To");
    // The tab and its button.
    assert_eq!(h.query_all_by_label("Export").count(), 2);
    render(&mut h, "export_tab");
}

/// A stick plugged in gets an icon of its own, with its light; its pane shows the
/// stick in the middle with its files, and a job holding it turns the light red.
#[test]
fn usb_stick() {
    use egui_kittest::kittest::Queryable;
    let stick = scratch_dir("STICK");
    let _ = std::fs::remove_dir_all(&stick);
    let artist = stick.join("Contents").join("Artist");
    std::fs::create_dir_all(&artist).unwrap();
    std::fs::write(artist.join("a.mp3"), b"not audio").unwrap();
    std::fs::write(stick.join("notes.txt"), b"").unwrap();
    let drive = crate::core::drives::Drive {
        path: stick.clone(),
        label: "STICK".into(),
        device: String::new(),
        fstype: "vfat".into(),
        total_bytes: 32_000_000_000,
        free_bytes: 12_300_000_000,
        writable: true,
        libraries: vec![],
        empty: false,
    };
    let mut h = start("usb_stick");
    let id = drive.id();
    h.state_mut().drives_changed(vec![drive]);
    steps(&mut h, 2);
    h.get_by_label("STICK: safe to remove").click();
    steps(&mut h, 3);
    assert_eq!(
        h.state().prefs.layout().source,
        Some(crate::core::view::Source::Stick(id))
    );
    h.get_by_label("Safe to remove");
    h.get_by_label("📁 Contents").click();
    steps(&mut h, 3);
    h.get_by_label("📁 Artist");
    let hold = h.state().uses.hold(&stick);
    steps(&mut h, 2);
    h.get_by_label("In use");
    render(&mut h, "usb_stick");
    drop(hold);
    let _ = std::fs::remove_dir_all(&stick);
}

/// While tracks are analysed the status line along the bottom says so, with a bar,
/// and the top bar has a jobs pill; once they're done both are gone.
#[test]
fn the_status_line_shows_whats_running() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("status_line");
    let ids = ids(&h);
    h.state_mut().dispatch(
        LibraryCmd::Analyse {
            tracks: ids.clone(),
            dynamic: false,
            asked: false,
        }
        .into(),
    );
    // Every track is waiting, and stays so until the test runs the analysis: the
    // first is said to have got half way.
    (h.state().sink)(Event::Analysis(crate::core::analysis::AnalysisEvent {
        track_id: ids[0],
        state: Some(AnalysisState::Running {
            progress: 0.5,
            stage: "finding the tempo",
        }),
    }));
    h.step();
    assert!(h.state().jobs.list().iter().any(|j| j.progress.is_some()));
    h.step();
    let jobs = h.state().jobs.list();
    assert!(jobs[0].title.starts_with("Analysing "), "{jobs:?}");
    h.get_by_label_contains(&jobs[0].title);
    assert!(jobs.iter().all(|j| j.counted || j.title == "Analysis"));
    // Every track, the one running and those waiting.
    let n = crate::core::jobs::Jobs::count(&jobs).total();
    assert_eq!(n, ids.len() as u64, "{jobs:?}");
    h.get_by_label(&format!("{n} job{}", if n == 1 { "" } else { "s" }))
        .click();
    h.step();
    h.step();
    h.get_by_label("Stop analysis");
    render(&mut h, "status_line");
    settle_until(&mut h, |a| a.analysis.busy.is_empty());
    steps(&mut h, 2);
    assert!(h.state().jobs.list().is_empty());
    assert!(h.query_by_label_contains("job").is_none());
}

/// The top bar's groups never overlap: with a job running (its pill left of the
/// effect units) and the long no-audio pill, the effect units sit between the
/// two, clear of both, in a window narrower than the app allows.
#[test]
fn the_top_bar_keeps_its_groups_apart() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("top-bar");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    let _job = h.state().jobs.start("Exporting to STICK");
    h.set_size(vec2(1500.0, 900.0));
    steps(&mut h, 4);
    let rect = |h: &H, label: &str| h.get_by_label(label).rect();
    let fx_left = rect(&h, "FX").left();
    let fx_right = rect(&h, "REL").right();
    let job = rect(&h, "1 job");
    let audio = h.get_by_label_contains("no audio device").rect();
    assert!(
        job.right() < fx_left,
        "the jobs pill {job:?} is left of the FX ({fx_left})"
    );
    assert!(
        fx_right < audio.left(),
        "the FX ({fx_right}) are left of the audio pill {audio:?}"
    );
    render(&mut h, "top-bar");
}

/// A stick with files on it isn't ready for a library: its pane says so and offers
/// to format it; a playlist's "Send to" opens the add window, which offers to format
/// first, and the format window says what's lost. (The stick here has no device, so
/// formatting it fails, harmlessly.) Its icon's menu has Format and Eject.
// The format failure asserted here is the Linux udisks path; macOS routes through
// diskutil and fails with its own message.
#[cfg(target_os = "linux")]
#[test]
fn a_stick_with_files_is_formatted_first() {
    use egui_kittest::kittest::Queryable;
    let stick = scratch_dir("FILES");
    let _ = std::fs::remove_dir_all(&stick);
    std::fs::create_dir_all(&stick).unwrap();
    std::fs::write(stick.join("notes.txt"), b"").unwrap();
    let drive = crate::core::drives::Drive {
        path: stick.clone(),
        label: "Files".into(),
        device: String::new(),
        fstype: "vfat".into(),
        total_bytes: 32_000_000_000,
        free_bytes: 12_000_000_000,
        writable: true,
        libraries: vec![],
        empty: false,
    };
    let mut h = start("format_stick");
    let ids = ids(&h);
    let id = drive.id();
    make(&mut h, CollectionKind::Playlist, "Friday", vec![ids[0]]);
    h.state_mut().drives_changed(vec![drive.clone()]);
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Stick(id))).into());
    steps(&mut h, 3);
    // The pane's and the middle's.
    assert_eq!(
        h.query_all_by_label_contains("It has other files on it.")
            .count(),
        2
    );
    assert_eq!(h.query_all_by_label("Format this stick…").count(), 3);

    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Playlists)).into());
    steps(&mut h, 3);
    h.get_by_label("Friday").click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Send to Files ⏵").click();
    steps(&mut h, 2);
    h.get_by_label("as Rekordbox (format it first)…").click();
    steps(&mut h, 3);
    h.get_by_label_contains("Files isn't ready for a Rekordbox library.");
    h.get_by_label("Format…").click();
    steps(&mut h, 3);
    h.get_by_label_contains("Everything on it is erased (20.0 GB used now)");
    h.get_by_label("Then \"Friday\" is added to it.");
    render(&mut h, "format_stick");
    h.get_by_label("Erase and format").click();
    settle_until(&mut h, |a| {
        a.panels.library.external.format_result().is_some()
    });
    steps(&mut h, 2);
    h.get_by_label_contains("Formatting failed: earshot can't tell which device");
    h.get_by_label("Close").click();
    steps(&mut h, 2);
    assert!(h.query_by_label("Erase and format").is_none());

    // The real drives were listed after formatting: this stick isn't one.
    h.state_mut().drives_changed(vec![drive]);
    steps(&mut h, 2);
    h.get_by_label("Files: safe to remove").click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Eject");
    h.get_by_label("Format this stick…").click();
    steps(&mut h, 2);
    h.get_by_label("Erase and format");
    let _ = std::fs::remove_dir_all(&stick);
}

/// An outside track (another library's, not in earshot's) plays on a deck with its
/// library's grid and cues; edits to it last for the session, and nothing about it
/// is saved but its waveform (in the file cache).
#[test]
fn outside_track_on_a_deck() {
    use crate::core::external::{ExtCue, ExtTrack, Marker};
    let mut h = start("outside_track");
    let file = {
        let a = h.state();
        let id = ids(&h)[0];
        PathBuf::from(&a.index.get(id).unwrap().path)
    };
    let cue = |role: &str, start_s, slot| ExtCue {
        role: role.into(),
        start_s,
        end_s: None,
        slot,
        name: "drop".into(),
        colour: None,
    };
    let ext = ExtTrack {
        id: "mixxx:7".into(),
        location: file.to_string_lossy().into(),
        file: Some(file.clone()),
        stream: false,
        stream_ids: Default::default(),
        title: "From Mixxx".into(),
        artist: "Someone".into(),
        album: String::new(),
        genre: String::new(),
        comment: String::new(),
        bpm: Some(120.0),
        key: Some("Am".into()),
        rating: 0,
        colour: None,
        duration_s: None,
        cues: vec![cue("cue", 2.0, Some(0)), cue("cue", 3.0, None)],
        grid: vec![Marker {
            start_s: 0.25,
            bpm: 120.0,
            beat: 1,
        }],
    };
    let outside = h.state().lib.store.outside.clone();
    let id = outside.register(99, &ext, false, false).unwrap();
    assert!(id < 0);
    assert_eq!(
        outside.register(99, &ext, false, false),
        Some(id),
        "the same id each read"
    );

    let deck = h.state().prefs.decks()[0];
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[deck.index()].wave.is_some());
    {
        let inner = h.state().player.lock().unwrap();
        let s = inner.session(deck);
        assert_eq!(s.track_id, Some(id));
        assert_eq!(s.title, "From Mixxx");
    }
    let grid = h
        .state()
        .player
        .lock()
        .unwrap()
        .session(deck)
        .grid
        .clone()
        .unwrap();
    assert!(
        (grid.time_at(0.0) - 0.25).abs() < 1e-6,
        "the library's grid"
    );
    settle_until(&mut h, |a| {
        a.cues
            .get(&id)
            .is_some_and(|c| c.memories.len() == 1 && c.hot_labels[0].as_deref() == Some("drop"))
    });

    // An edit: kept for the session, not saved.
    h.state()
        .lib
        .store
        .send(crate::core::store::StoreCmd::AddMemory {
            track: id,
            start: 5.0,
            end: None,
        });
    settle_until(&mut h, |a| {
        a.cues.get(&id).is_some_and(|c| c.memories.len() == 2)
    });
    let reader = h.state().lib.store.reader.clone();
    let saved: i64 = reader
        .with(|c| {
            Ok(c.query_row(
                "SELECT (SELECT count(*) FROM cues WHERE track_id < 0)
                      + (SELECT count(*) FROM blobs WHERE track_id < 0)
                      + (SELECT count(*) FROM track_features WHERE track_id < 0)",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(saved, 0, "nothing saved for an outside track");
    let key = crate::core::player::file_key(&file).unwrap();
    settle_until(&mut h, |_| reader.file_cache(&key).unwrap().is_some());
}

/// Another library's tracks show in earshot's own track table: one earshot has is
/// that track, one it hasn't is an outside track, which loads onto a deck.
#[test]
fn library_tracks_in_the_table() {
    use std::sync::Arc;

    use crate::core::external::{ExtLibrary, ExtTrack, ExternalEvent, Node, NodeKind};
    use crate::core::sources::{Source as Src, SourceConfig, SourceKind};
    let mut h = start("library_tracks");
    let ours = ids(&h)[0];
    let ours_path = PathBuf::from(&h.state().index.get(ours).unwrap().path);
    // A file earshot hasn't got: a copy of one it has, elsewhere.
    let dir = scratch_dir("library_tracks");
    std::fs::create_dir_all(&dir).unwrap();
    let theirs = dir.join("theirs.wav");
    std::fs::copy(&ours_path, &theirs).unwrap();
    let t = |id: &str, file: &PathBuf, title: &str| ExtTrack {
        id: id.into(),
        location: file.to_string_lossy().into(),
        file: Some(file.clone()),
        stream: false,
        stream_ids: Default::default(),
        title: title.into(),
        artist: "Mixxx person".into(),
        album: String::new(),
        genre: String::new(),
        comment: String::new(),
        bpm: Some(126.0),
        key: Some("8A".into()),
        rating: 0,
        colour: None,
        duration_s: None,
        cues: vec![],
        grid: vec![],
    };
    let lib = ExtLibrary::for_test(
        vec![
            t("1", &ours_path, "Known"),
            t("2", &theirs, "Only in Mixxx"),
        ],
        vec![Node {
            name: "Set".into(),
            kind: NodeKind::Playlist,
            children: vec![],
            tracks: vec!["2".into()],
        }],
    );
    h.state()
        .lib
        .store
        .send(crate::core::store::StoreCmd::AddSource(
            crate::core::sources::NewSource {
                kind: SourceKind::Mixxx,
                name: "Mixxx".into(),
                location: Some(dir.clone()),
                config: SourceConfig::default(),
            },
        ));
    settle_until(&mut h, |a| {
        a.sources.iter().any(|s| s.kind == SourceKind::Mixxx)
    });
    let source: Src = h
        .state()
        .sources
        .iter()
        .find(|s| s.kind == SourceKind::Mixxx)
        .cloned()
        .unwrap();
    h.state_mut().external_event(ExternalEvent::Read {
        source: source.id,
        result: Ok(Arc::new(lib)),
    });
    let outside = h
        .state()
        .index
        .outside()
        .find(|t| t.title == "Only in Mixxx")
        .map(|t| t.id)
        .expect("an outside track");
    assert!(outside < 0);
    assert!(
        h.state().index.tracks().iter().all(|t| t.id >= 0),
        "the library itself has only earshot's tracks"
    );

    h.state_mut().dispatch(
        ViewCmd::Source(Some(crate::core::view::Source::Program(SourceKind::Mixxx))).into(),
    );
    steps(&mut h, 3);
    // The browse knob steps through Mixxx's tree as through earshot's: its All
    // tracks, then its playlist, listed as the knob lands on it.
    {
        use crate::ui::panels::library::TreeKey;
        let nav = |h: &mut H, cmd: ViewCmd| {
            h.state_mut().dispatch(cmd.into());
            steps(h, 3);
        };
        nav(&mut h, ViewCmd::PaneStep(1));
        let cursor = |h: &H| h.state().panels.library.tree_cursor.clone();
        assert_eq!(cursor(&h), Some(TreeKey::Node((source.id, None))));
        nav(&mut h, ViewCmd::Browse(1));
        assert_eq!(cursor(&h), Some(TreeKey::Node((source.id, Some(vec![0])))));
        assert_eq!(
            h.state().panels.library.main.external.open_list(),
            Some((source.id, Some(vec![0])))
        );
        // Into the playlist: on its (one) track, which is what "load" loads.
        nav(&mut h, ViewCmd::PaneStep(1));
        assert_eq!(
            h.state().panels.library.main.external.focused(),
            Some(outside)
        );
        let flow = &h.state().panels.flow;
        assert_eq!(h.state().panels.library.focused_track(flow), Some(outside));
        nav(&mut h, ViewCmd::PaneStep(-1));
        nav(&mut h, ViewCmd::PaneStep(-1));
    }
    h.get_by_label("All tracks (2)").click();
    steps(&mut h, 3);
    // In the list, and as what Suggestions follow: nothing's loaded, so the selection.
    assert_eq!(h.get_all_by_label("Only in Mixxx").count(), 2);
    // The one earshot has is earshot's track, under its own title.
    let title = h.state().index.get(ours).unwrap().title.clone();
    // (In the list, and suggested after the other.)
    assert_eq!(h.get_all_by_label(&title).count(), 2);
    render(&mut h, "library_tracks");

    let deck = h.state().prefs.decks()[0];
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::Load(outside)));
    settle_until(&mut h, |a| {
        a.player.lock().unwrap().session(deck).track_id == Some(outside)
            && a.panels.decks[deck.index()].wave.is_some()
    });

    // "Show in library" from elsewhere comes back to Mixxx's list, with it selected.
    let mixxx = crate::core::view::Source::Program(SourceKind::Mixxx);
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(crate::core::view::Source::AllTracks)).into());
    steps(&mut h, 2);
    h.state_mut().dispatch(ViewCmd::ShowInLibrary(deck).into());
    settle_until(&mut h, |a| {
        a.prefs.layout().source == Some(mixxx)
            && a.panels.library.main.external.focused() == Some(outside)
    });

    // Into a playlist: it asks, then imports it and the playlist has earshot's track.
    let save = Command::from(crate::core::collections::CollectionCmd::SavePlaylist {
        name: "From Mixxx".into(),
        tracks: vec![outside],
    });
    h.state_mut().dispatch(save.clone());
    steps(&mut h, 2);
    h.get_by_label("Don't ask again");
    h.state_mut().dispatch(
        crate::core::external::ExternalCmd::ImportNow {
            tracks: vec![outside],
            then: Box::new(save),
            remember: false,
        }
        .into(),
    );
    settle_until(&mut h, |a| {
        a.collections.children(None).iter().any(|c| {
            c.name == "From Mixxx"
                && c.tracks.len() == 1
                && c.tracks[0] > 0
                && a.index
                    .get(c.tracks[0])
                    .is_some_and(|t| t.path == theirs.to_string_lossy())
        })
    });

    // Mixxx switched off: its track can't be shown, and the bottom bar says why.
    h.state_mut()
        .dispatch(LibraryCmd::RemoveSource(source.id).into());
    settle_until(&mut h, |a| {
        a.sources.iter().all(|s| s.id != source.id || !s.enabled)
    });
    h.state_mut().dispatch(ViewCmd::ShowInLibrary(deck).into());
    steps(&mut h, 2);
    h.get_by_label_contains("isn't there any more, so it can't be shown.");
    render(&mut h, "notice");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Mixxx library (in a scratch folder, with no database: a real read fails)
/// read as `lib`, its pane open on All tracks. Returns its source id.
fn mixxx_showing(
    h: &mut H,
    name: &str,
    lib: crate::core::external::ExtLibrary,
) -> crate::core::sources::SourceId {
    use std::sync::Arc;

    use crate::core::external::ExternalEvent;
    use crate::core::sources::{NewSource, SourceConfig, SourceKind};
    let dir = scratch_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    h.state()
        .lib
        .store
        .send(crate::core::store::StoreCmd::AddSource(NewSource {
            kind: SourceKind::Mixxx,
            name: "Mixxx".into(),
            location: Some(dir),
            config: SourceConfig::default(),
        }));
    settle_until(h, |a| a.sources.iter().any(|s| s.kind == SourceKind::Mixxx));
    let id = h
        .state()
        .sources
        .iter()
        .find(|s| s.kind == SourceKind::Mixxx)
        .unwrap()
        .id;
    let n = lib.tracks.len();
    h.state_mut().external_event(ExternalEvent::Read {
        source: id,
        result: Ok(Arc::new(lib)),
    });
    h.state_mut().dispatch(
        ViewCmd::Source(Some(crate::core::view::Source::Program(SourceKind::Mixxx))).into(),
    );
    steps(h, 3);
    h.get_by_label(&format!("All tracks ({n})")).click();
    steps(h, 3);
    id
}

/// An outside library's list has Refresh, which reads the library again: what's
/// changed in its program since.
#[test]
fn refresh_reads_a_library_again() {
    use crate::core::external::ExtLibrary;
    use crate::ui::panels::library::external::Status;
    let mut h = start("refresh_library");
    let id = mixxx_showing(
        &mut h,
        "refresh_library",
        ExtLibrary::for_test(vec![], vec![]),
    );
    h.get_by_label("Refresh").click();
    steps(&mut h, 2);
    // Read again: the test's folder has no Mixxx database, so the new read fails,
    // at once or soon.
    assert!(matches!(
        h.state().panels.library.external.status(id),
        Some(Status::Reading(_) | Status::Failed(_))
    ));
}

/// A streaming service's track (rekordbox's SoundCloud and Spotify ones) has no
/// file: the list counts it as streaming, not as a file that wasn't found, and
/// shows it greyed out. It can't load; a SoundCloud one opens in SoundCloud's
/// player in the browser. Settings can leave streaming tracks out of the lists.
#[test]
fn streaming_tracks_are_shown_but_not_played() {
    use crate::core::external::{ExtLibrary, ExtTrack};
    let mut h = start("streaming_tracks");
    let t = |id: &str, location: &str, stream: bool| ExtTrack {
        id: id.into(),
        location: location.into(),
        file: None,
        stream,
        stream_ids: location
            .strip_prefix("soundcloud:tracks:")
            .map(|n| [("soundcloud".to_string(), n.to_string())].into())
            .unwrap_or_default(),
        title: id.into(),
        artist: "Melt.".into(),
        album: String::new(),
        genre: String::new(),
        comment: String::new(),
        bpm: Some(87.0),
        key: Some("Dbm".into()),
        rating: 0,
        colour: None,
        duration_s: Some(210.0),
        cues: vec![],
        grid: vec![],
    };
    let lib = ExtLibrary::for_test(
        vec![
            t("streamed", "soundcloud:tracks:1112985322", true),
            t("gone", "/nowhere/gone.mp3", false),
        ],
        vec![],
    );
    mixxx_showing(&mut h, "streaming_tracks", lib);
    h.get_by_label("2 tracks, 1 not on this computer, 1 streaming");
    h.get_by_label("1 track's file wasn't found where the library says.");

    // Listed (greyed), as an outside track with nothing to play.
    let id = h
        .state()
        .index
        .outside()
        .find(|t| t.title == "streamed")
        .map(|t| t.id)
        .expect("listed");
    h.get_by_label("streamed");
    render(&mut h, "streaming_tracks");
    let player = h.state().player.clone();
    let lib = h.state().lib.clone();
    let deck = DeckId::new(0).unwrap();
    let ticket = player::request_load(&player, deck);
    assert_eq!(
        player::load_track(&player, &lib, deck, id, ticket),
        Err("that's a SoundCloud track: it plays only in SoundCloud".into())
    );

    // Right-click: open it in SoundCloud's player, in the browser.
    h.get_by_label("streamed").click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Open in SoundCloud").click();
    h.step();
    let opened: Vec<String> = h
        .output()
        .platform_output
        .commands
        .iter()
        .filter_map(|c| match c {
            egui::OutputCommand::OpenUrl(u) => Some(u.url.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        opened,
        ["https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/1112985322"]
    );

    // Settings: not shown. The count of streaming tracks stays.
    h.state_mut()
        .dispatch(Command::App(crate::core::command::AppCmd::ShowStreaming(
            false,
        )));
    steps(&mut h, 3);
    assert!(h.query_by_label("streamed").is_none());
    h.get_by_label("2 tracks, 1 not on this computer, 1 streaming");
}

/// Switching between two and four decks, or showing and hiding the mixer, changes the
/// layout in one frame: where things are after the first frame is where they stay.
#[test]
fn a_new_layout_lands_in_one_frame() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("one-frame");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 5);
    let places = |h: &H| {
        ["CUE", "SYNC", "Player controls", "BEAT JUMP 4"]
            .iter()
            .flat_map(|l| {
                h.query_all_by_label(l)
                    .map(|n| n.rect())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let changes: [Command; 6] = [
        ViewCmd::DeckCount(4).into(),
        ViewCmd::ShowMixer(false).into(),
        ViewCmd::DeckCount(2).into(),
        ViewCmd::ShowMixer(true).into(),
        ViewCmd::DeckCount(4).into(),
        ViewCmd::DeckCount(2).into(),
    ];
    for (i, change) in changes.into_iter().enumerate() {
        h.state_mut().dispatch(change);
        steps(&mut h, 1);
        let first = places(&h);
        assert!(!first.is_empty());
        steps(&mut h, 6);
        assert_eq!(
            first,
            places(&h),
            "change {i}: things moved after its first frame"
        );
    }
}

/// Every deck's controls are as big as one of four's, so two decks look as they do
/// in four: the same controls at the same size, with and without the mixer. (A deck
/// beside the mixer can be taller than that: its overview takes the rest.)
#[test]
fn two_decks_are_as_big_as_four() {
    use egui_kittest::kittest::Queryable;
    let mut h = start("as-big-as-four");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    // The decks' CUE buttons: the biggest called CUE (the mixer's are smaller).
    let cue = |h: &H| {
        let sizes: Vec<egui::Vec2> = h
            .query_all_by_label("CUE")
            .map(|n| n.rect().size())
            .collect();
        let big = sizes.iter().map(|s| s.x).fold(0.0, f32::max);
        sizes
            .into_iter()
            .filter(|s| s.x > big - 0.5)
            .collect::<Vec<_>>()
    };
    // The controls row's height: its page tabs span it.
    let rows = |h: &H| -> Vec<f32> {
        h.query_all_by_label("Player controls")
            .map(|n| n.rect().height())
            .collect()
    };
    for size in [vec2(1280.0, 720.0), vec2(1920.0, 1080.0)] {
        h.set_size(size);
        for mixer in [true, false] {
            h.state_mut().dispatch(ViewCmd::ShowMixer(mixer).into());
            h.state_mut().dispatch(ViewCmd::DeckCount(4).into());
            steps(&mut h, 6);
            let four = cue(&h);
            let four_rows = rows(&h);
            h.state_mut().dispatch(ViewCmd::DeckCount(2).into());
            steps(&mut h, 6);
            let two = cue(&h);
            let two_rows = rows(&h);
            let what = format!("{size:?}, mixer {mixer}");
            assert_eq!((four.len(), two.len()), (4, 2), "{what}");
            assert!(
                (two[0].x - four[0].x).abs() < 0.5,
                "{what}: CUE is {:?} with two decks, {:?} with four",
                two[0],
                four[0]
            );
            assert_eq!((four_rows.len(), two_rows.len()), (4, 2), "{what}");
            assert!(
                (two_rows[0] - four_rows[0]).abs() < 0.5,
                "{what}: the controls are {} tall with two decks, {} with four",
                two_rows[0],
                four_rows[0]
            );
        }
    }
}

/// The windows over the app (settings, the keymap, the sampler) fit inside the
/// smallest app window: what's too long for them scrolls.
#[test]
fn modals_fit_the_smallest_window() {
    use crate::core::view::SettingsTab;
    let mut h = start("modals-fit");
    h.set_size(crate::ui::window::MIN_SIZE);
    steps(&mut h, 2);
    let inside = |h: &H, title: &str| {
        let screen = h.ctx.content_rect();
        let rect = h
            .ctx
            .memory(|m| m.area_rect(egui::Id::new(title)))
            .unwrap_or_else(|| panic!("{title} isn't open"));
        assert!(
            screen.expand(0.5).contains_rect(rect),
            "{title} is at {rect:?}, outside the window {screen:?}"
        );
    };
    for (modal, title) in [
        (Modal::Keys, crate::ui::modals::keys::TITLE),
        (Modal::Sampler, crate::ui::modals::sampler::TITLE),
    ] {
        h.state_mut().dispatch(ViewCmd::ToggleModal(modal).into());
        steps(&mut h, 4);
        inside(&h, title);
        render(&mut h, &format!("modal-{title}"));
        h.state_mut().dispatch(ViewCmd::ToggleModal(modal).into());
        steps(&mut h, 2);
    }
    for tab in [
        SettingsTab::Audio,
        SettingsTab::Decks,
        SettingsTab::Analysis,
        SettingsTab::Keymap,
        SettingsTab::Display,
    ] {
        h.state_mut().dispatch(ViewCmd::Settings(tab).into());
        steps(&mut h, 4);
        inside(&h, crate::ui::modals::settings::TITLE);
    }
    render(&mut h, "modal-settings-display");
}

/// Every view lays out in every window, from the smallest the app allows to a big
/// screen, at normal and large UI sizes: nothing goes off the window's edges, and
/// nothing but the status bar's own widgets is in the status bar's place. Add a mode,
/// a tool or a pane, and this is the test that says whether it fits.
#[test]
fn every_view_fits_every_window() {
    use crate::core::view::Tool;
    use egui::accesskit;
    use egui_kittest::kittest::{NodeT, Queryable, by};
    let mut h = start("fits");
    let ids = ids(&h);
    for (i, d) in DeckId::first(4).enumerate() {
        h.state_mut().load(Some(d), ids[i]);
    }
    settle_until(&mut h, |a| {
        DeckId::first(4).all(|d| a.panels.decks[d.index()].wave.is_some())
    });
    let min = crate::ui::window::MIN_SIZE;
    let sizes = [
        min,
        vec2(1280.0, 720.0),
        vec2(1440.0, 900.0),
        vec2(1920.0, 1080.0),
    ];
    let views: [(&str, Mode, usize, Option<Tool>); 7] = [
        ("perform", Mode::Perform, 2, None),
        ("perform4", Mode::Perform, 4, None),
        ("prepare-cues", Mode::Prepare, 1, Some(Tool::Cues)),
        ("prepare-tempo", Mode::Prepare, 2, Some(Tool::TempoLock)),
        ("prepare-flow", Mode::Prepare, 2, Some(Tool::Flow)),
        ("prepare-export", Mode::Prepare, 4, Some(Tool::Export)),
        ("controller", Mode::Controller, 2, None),
    ];
    for zoom in [1.0, 1.25] {
        h.state_mut().dispatch(ViewCmd::UiScale(zoom).into());
        // (The new size takes a frame to be applied.)
        steps(&mut h, 3);
        for size in sizes {
            // The window in pixels; the layout gets it in points, fewer at a bigger
            // UI size (but never fewer than the smallest window's).
            let points = size / zoom;
            if points.x < min.x - 0.5 || points.y < min.y - 0.5 {
                continue;
            }
            // (The harness's size is in points.)
            h.set_size(points);
            for (name, mode, decks, tool) in views {
                h.state_mut().dispatch(ViewCmd::SetMode(mode).into());
                h.state_mut().dispatch(ViewCmd::DeckCount(decks).into());
                if let Some(t) = tool {
                    h.state_mut().dispatch(ViewCmd::Tool(t).into());
                }
                for mixer in [true, false] {
                    h.state_mut().dispatch(ViewCmd::ShowMixer(mixer).into());
                    steps(&mut h, 12);
                    let what = format!(
                        "{name}, mixer {mixer}, {}x{} at UI size {zoom}",
                        size.x, size.y
                    );
                    if zoom == 1.0 && mixer {
                        render(&mut h, &format!("{name}-{}x{}", size.x, size.y));
                    }
                    let window = h.ctx.content_rect();
                    assert!(
                        (window.width() - points.x).abs() < 1.0,
                        "{what}: the window is {window:?}"
                    );
                    let status_top = h.state().shell_bottom();
                    let boxes: Vec<(String, egui::Rect)> = h
                        .query_all(by())
                        // Text runs are left out: a right-aligned label's is reported
                        // further right than it's drawn.
                        .filter(|n| n.accesskit_node().role() != accesskit::Role::TextRun)
                        .filter(|n| n.accesskit_node().role() != accesskit::Role::Window)
                        // Nor what has no role: egui's own drag handles (a table's
                        // column edges reach a few points past its last row).
                        .filter(|n| n.accesskit_node().role() != accesskit::Role::Unknown)
                        .filter_map(|n| {
                            let b = n.accesskit_node().bounding_box()?;
                            let r = egui::Rect::from_min_max(
                                egui::pos2(b.x0 as f32, b.y0 as f32),
                                egui::pos2(b.x1 as f32, b.y1 as f32),
                            );
                            (r.width() > 0.0 && r.height() > 0.0).then(|| (format!("{n:?}"), r))
                        })
                        .collect();
                    assert!(boxes.len() > 20, "{what}: nothing drawn?");
                    // Past the right edge: nothing scrolls sideways but the tables,
                    // whose cells aren't widgets.
                    let px = h.ctx.pixels_per_point();
                    let past: Vec<_> = boxes
                        .iter()
                        .map(|(n, r)| (n, *r / px))
                        .filter(|(_, r)| r.right() > window.right() + 0.5)
                        .collect();
                    assert!(past.is_empty(), "{what}: past the window's edge: {past:#?}");
                    // Over the status bar: by what's painted (a list longer than its
                    // pane is cut off at the pane's edge, and that's fine). Anything
                    // that starts above the bar and still shows inside it is not.
                    let over: Vec<_> = h
                        .output()
                        .shapes
                        .iter()
                        .filter_map(|s| {
                            let all = s.shape.visual_bounding_rect();
                            let seen = all.intersect(s.clip_rect);
                            (all.is_positive()
                                && seen.is_positive()
                                && all.top() < status_top - 1.0
                                && seen.bottom() > status_top + 1.5)
                                .then(|| format!("{all:?} clipped to {:?}", s.clip_rect))
                        })
                        .take(5)
                        .collect();
                    assert!(over.is_empty(), "{what}: over the status bar: {over:#?}");
                }
            }
        }
    }
}

/// "Show in library" goes back to the list a deck's track was loaded from (the same
/// file can be in many) and selects it there; once that list no longer has it, it's
/// shown in All tracks.
#[test]
fn show_in_library_goes_back_to_where_it_came_from() {
    use crate::ui::panels::library::browser::Scope;
    let mut h = start_with("show-in-library", stand_in);
    let track = ids(&h)[1];
    let boxed = make(&mut h, CollectionKind::Crate, "Box", vec![track]);
    let deck = DeckId::new(0).unwrap();
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Crates)).into());
    let lib = &mut h.state_mut().panels.library;
    lib.main.browser.set_scope(Scope::Collection(boxed));
    lib.focused_pane = crate::core::view::Pane::Library;
    h.state_mut()
        .dispatch(Command::Deck(deck, DeckCmd::Load(track)));
    let on = |a: &EarshotApp| a.player.lock().unwrap().session(deck).track_id;
    settle_until(&mut h, |a| on(a) == Some(track));

    // Looking somewhere else meanwhile.
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::AllTracks)).into());
    h.state_mut()
        .panels
        .library
        .main
        .browser
        .set_scope(Scope::All);
    steps(&mut h, 2);
    h.state_mut().dispatch(ViewCmd::ShowInLibrary(deck).into());
    let shown_in = |a: &EarshotApp, scope: &Scope, source| {
        let lib = &a.panels.library;
        lib.main.browser.scope() == scope
            && lib.main.browser.focused() == Some(track)
            && a.prefs.layout().source == Some(source)
    };
    settle_until(&mut h, |a| {
        shown_in(a, &Scope::Collection(boxed), Source::Crates)
    });

    // Taken out of the crate: All tracks has it.
    h.state().lib.store.send(StoreCmd::RemoveTracks {
        id: boxed,
        tracks: vec![track],
    });
    settle_until(&mut h, |a| {
        a.collections
            .get(boxed)
            .is_some_and(|c| c.tracks.is_empty())
    });
    h.state_mut().dispatch(ViewCmd::ShowInLibrary(deck).into());
    settle_until(&mut h, |a| shown_in(a, &Scope::All, Source::AllTracks));
}

/// Every mode has the same decks: switching modes while a deck plays leaves it
/// playing. Closing the window while a deck plays asks first, in any mode.
#[test]
fn mode_switches_leave_the_decks_and_quitting_asks() {
    let mut h = start_with("mode-switch", stand_in);
    let id = ids(&h)[0];
    let deck = h.state().prefs.decks()[0];
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[deck.index()].wave.is_some());
    let play =
        |d, on: bool| Command::from((d, EngineCmd::Play(earshot_engine::Set::from_bool(on))));
    let playing = |a: &EarshotApp, d| a.frame.snap.as_ref().is_some_and(|sh| sh.deck(d).playing);
    let position = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().deck(deck).position;
    h.state_mut().dispatch(play(deck, true));
    settle_until(&mut h, |a| playing(a, deck));

    // Leaving Perform while a deck plays is refused, with a note in the bottom bar.
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.mode, Mode::Perform);
    assert!(playing(h.state(), deck));
    h.get_by_label_contains("Stop the playing decks before switching to Prepare.");

    // Any other switch pauses the deck, leaving its track loaded where it was.
    h.state_mut().dispatch(play(deck, false));
    settle_until(&mut h, |a| !playing(a, deck));
    for mode in [Mode::Prepare, Mode::Controller, Mode::Perform] {
        h.state_mut().dispatch(ViewCmd::SetMode(mode).into());
        steps(&mut h, 3);
        assert_eq!(h.state().prefs.mode, mode);
        h.state_mut().dispatch(play(deck, true));
        settle_until(&mut h, |a| playing(a, deck));
        if mode == Mode::Perform {
            break;
        }
        let next = if mode == Mode::Prepare {
            Mode::Controller
        } else {
            Mode::Perform
        };
        h.state_mut().dispatch(ViewCmd::SetMode(next).into());
        settle_until(&mut h, |a| !playing(a, deck));
        let at = position(h.state());
        assert!(at > 0.0, "kept its place in {next:?}");
        assert_eq!(
            h.state().player.lock().unwrap().session(deck).track_id,
            Some(id),
            "still loaded in {next:?}"
        );
        steps(&mut h, 3);
        assert_eq!(position(h.state()), at, "stays paused in {next:?}");
    }

    // Closing the window while a deck plays: asked, and Cancel keeps it open.
    h.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    steps(&mut h, 2);
    h.get_by_label("Do you really want to quit?");
    h.get_by_label("Cancel").click();
    steps(&mut h, 2);
    assert!(h.query_by_label("Do you really want to quit?").is_none());
}

/// Prepare's tools follow the target deck, picked in the top bar: deck 1 to begin
/// with, and back to deck 1 when the deck count hides the one picked.
#[test]
fn the_target_deck_is_picked_in_prepare() {
    let mut h = start("prepare-target");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    steps(&mut h, 3);
    let deck = |i| DeckId::new(i).unwrap();
    assert_eq!(h.state().prefs.target(), deck(0));
    h.state_mut().dispatch(ViewCmd::Target(deck(1)).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.target(), deck(1));
    // A double-click load in Prepare goes to the target.
    let id = ids(&h)[2];
    h.state_mut().load(None, id);
    settle_until(&mut h, |a| a.panels.decks[1].wave.is_some());
    assert_eq!(
        h.state().player.lock().unwrap().session(deck(1)).track_id,
        Some(id)
    );
    // One deck: deck 2 is hidden, so the tools are on deck 1 again.
    h.state_mut().dispatch(ViewCmd::DeckCount(1).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.decks().len(), 1);
    assert_eq!(h.state().prefs.target(), deck(0));
    // One deck is for Prepare only: Perform shows two and offers 2 or 4, and Prepare
    // goes back to one.
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.decks().len(), 2);
    assert!(h.query_by_label("1 deck").is_none());
    h.get_by_label("2 decks");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.decks().len(), 1);
    h.get_by_label("1 deck");
}

/// The controller's pad mode buttons change what each deck's pads show: hot cues
/// (letter and time), loops, or beat jumps in pairs; a pad clicked does the same.
#[test]
fn pad_modes_label_the_pads() {
    use crate::core::bus::{Control, DeckControl};
    use crate::core::view::PadMode;
    let mut h = start("pad-modes");
    h.state_mut().prefs.pretend_controller = true;
    let deck = DeckId::new(0).unwrap();
    let id = ids(&h)[0];
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    steps(&mut h, 3);
    let set = |h: &mut H, m| {
        let (c, _) = Control::parse(
            Control::Deck(deck, DeckControl::SetPadMode(m))
                .name()
                .0
                .as_str(),
            None,
        )
        .unwrap();
        h.state_mut().dispatch(c.command(1.0).unwrap());
        steps(h, 3);
    };
    // Hot cue mode (the start): letters; a set cue shows its time.
    assert!(h.query_all_by_label("A").count() >= 2, "both decks");
    assert!(h.query_all_by_label("H").count() >= 2);
    h.state_mut().dispatch(
        (
            deck,
            EngineCmd::Hotcue {
                slot: 0,
                press: earshot_engine::Press::Down,
            },
        )
            .into(),
    );
    h.state_mut().dispatch(
        (
            deck,
            EngineCmd::Hotcue {
                slot: 0,
                press: earshot_engine::Press::Up,
            },
        )
            .into(),
    );
    settle_until(&mut h, |a| {
        a.frame.snap.as_ref().unwrap().deck(deck).hotcues[0].is_some()
    });
    steps(&mut h, 3);
    assert!(
        h.query_all_by_label_contains("A 00:0").count() > 0,
        "A and its time"
    );
    render(&mut h, "pad-modes-hot-cue");

    set(&mut h, PadMode::BeatLoop);
    assert_eq!(h.state().panels.decks[0].pad_mode, PadMode::BeatLoop);
    h.get_by_label("1/4");
    h.get_by_label("32");

    set(&mut h, PadMode::BeatJump);
    h.get_by_label("◀ 1");
    h.get_by_label("8 ▶");
    render(&mut h, "pad-modes-beat-jump");
    // Pad 6 jumps forward 4 beats.
    let before = h.state().frame.snap.as_ref().unwrap().deck(deck).position;
    h.get_by_label("4 ▶").click();
    settle_until(&mut h, |a| {
        a.frame.snap.as_ref().unwrap().deck(deck).position > before + 0.5
    });

    // Deck 2 keeps its own mode.
    assert_eq!(h.state().panels.decks[1].pad_mode, PadMode::HotCue);
}

/// Keyboard mode: a pad picks a hot cue (an empty one is set at the playhead), then
/// each pad plays it with the key shifted by its semitones from the deck's key, while
/// it's held (on a
/// playing deck too), and the deck's key comes back when it's let go; SHIFT + pad 7
/// turns to
/// the page with +12. Key shift mode: a pad sets the key.
#[test]
fn keyboard_and_key_shift_pads() {
    use crate::core::bus::Control;
    use crate::core::view::{PadMode, ViewCmd};
    let mut h = start("keyboard-pads");
    h.state_mut().prefs.pretend_controller = true;
    let deck = DeckId::new(0).unwrap();
    let id = ids(&h)[0];
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    let snap = |h: &H| *h.state().frame.snap.as_ref().unwrap().deck(deck);
    let pad = |h: &mut H, mode, pad: u8, shift| {
        for down in [true, false] {
            h.state_mut().dispatch(Command::View(ViewCmd::ModePad {
                deck,
                mode,
                pad,
                shift,
                down,
            }));
        }
        settle(h);
    };
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::Keyboard)));
    settle(&mut h);
    // Picking: the pads show the hot cues' letters.
    assert_eq!(h.state().panels.decks[0].pads.keyboard_cue(&snap(&h)), None);
    assert!(
        h.query_all_by_label("C").count() >= 2,
        "and deck 2's hot cues"
    );

    // Pad 3: hot cue C, empty, so set here (2 s in).
    h.state_mut().dispatch((deck, EngineCmd::Seek(2.0)).into());
    settle(&mut h);
    pad(&mut h, PadMode::Keyboard, 2, false);
    let cue = snap(&h).hotcues[2].expect("hot cue C set");
    assert_eq!(
        h.state().panels.decks[0].pads.keyboard_cue(&snap(&h)),
        Some(2)
    );
    h.get_by_label("±0");
    h.get_by_label("+7");
    render(&mut h, "keyboard-pads");

    // SHIFT held on the controller: the pads show their SHIFT actions.
    let (shift, _) = Control::parse("deck_1_shift", None).unwrap();
    h.state_mut().dispatch(shift.command(1.0).unwrap());
    settle(&mut h);
    assert_eq!(h.query_all_by_label("PICK").count(), 6);
    h.get_by_label("◀ PAGE");
    h.get_by_label("PAGE ▶");
    render(&mut h, "keyboard-pads-shift");
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::HotCue)));
    settle(&mut h);
    h.get_by_label("✕ C");
    h.state_mut().dispatch(shift.command(0.0).unwrap());
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::Keyboard)));
    settle(&mut h);
    assert_eq!(h.query_all_by_label("PICK").count(), 0, "SHIFT let go");

    let hold = |h: &mut H, pad: u8, down| {
        h.state_mut().dispatch(Command::View(ViewCmd::ModePad {
            deck,
            mode: PadMode::Keyboard,
            pad,
            shift: false,
            down,
        }));
        settle(h);
    };

    // Pad 2 (+5) from elsewhere: back to C, a fourth up while held; let go, the
    // track's own key comes back.
    h.state_mut().dispatch((deck, EngineCmd::Seek(10.0)).into());
    settle(&mut h);
    hold(&mut h, 1, true);
    assert_eq!(snap(&h).key_shift, 5.0);
    hold(&mut h, 1, false);
    assert_eq!(snap(&h).key_shift, 0.0, "the key back when let go");
    assert!((snap(&h).position - cue).abs() < 0.05, "at the hot cue");

    // On a playing deck too, a pad plays only while it's held: let go, the deck
    // waits at the hot cue (slip is off). With the track shifted +2, the pads count
    // from there (+5 plays +7), and +2 comes back when let go.
    h.state_mut()
        .dispatch((deck, EngineCmd::KeyShift(2.0)).into());
    h.state_mut().dispatch((deck, EngineCmd::Seek(10.0)).into());
    h.state_mut()
        .dispatch((deck, EngineCmd::Play(earshot_engine::Set::On)).into());
    settle(&mut h);
    hold(&mut h, 1, true);
    assert!(snap(&h).playing && snap(&h).position < cue + 1.0);
    assert_eq!(snap(&h).key_shift, 7.0, "+5 on the track's +2");
    hold(&mut h, 1, false);
    assert!(!snap(&h).playing, "stopped when let go");
    assert!((snap(&h).position - cue).abs() < 0.05, "at the hot cue");
    assert_eq!(snap(&h).key_shift, 2.0, "the deck's key back when let go");

    // SHIFT + pad 7: page 1, whose pad 1 is an octave up (from the track's +2).
    pad(&mut h, PadMode::Keyboard, 6, true);
    hold(&mut h, 0, true);
    assert_eq!(snap(&h).key_shift, 14.0);
    hold(&mut h, 0, false);
    assert_eq!(snap(&h).key_shift, 2.0);

    // Key shift mode, page 2: pad 8 is +3; the key stays when the mode changes.
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::KeyShift)));
    settle(&mut h);
    assert_eq!(snap(&h).key_shift, 2.0);
    pad(&mut h, PadMode::KeyShift, 7, false);
    assert_eq!(snap(&h).key_shift, 3.0);
    render(&mut h, "key-shift-pads");
}

/// Pad FX modes: the pads show their bank's effects, and SHIFT its other 8. An effect
/// is on its deck while its pad is held, and off when it's let go, or when the pads
/// change mode under it.
#[test]
fn pad_fx_pads() {
    use crate::core::bus::Control;
    use crate::core::pads::PAD_FX_BANKS;
    use crate::core::view::{PadMode, ViewCmd};
    let mut h = start("pad-fx-pads");
    h.state_mut().prefs.pretend_controller = true;
    let deck = DeckId::new(0).unwrap();
    let id = ids(&h)[0];
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[0].wave.is_some());
    let snap = |h: &H| *h.state().frame.snap.as_ref().unwrap().deck(deck);
    let pad = |h: &mut H, name: &str, pad: u8, down: bool| {
        let (control, _) = Control::parse(name, Some(&(pad + 1).to_string())).unwrap();
        h.state_mut()
            .dispatch(control.command(if down { 1.0 } else { 0.0 }).unwrap());
        settle(h);
    };
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::PadFx1)));
    settle(&mut h);
    // Bank 1's first 8, each with its letter.
    h.get_by_label("ECHO 1/4");
    h.get_by_label("ROLL 1");
    assert_eq!(snap(&h).pad_fx, None);

    // Pad 1 held: effect A on the deck (and not the other), until it's let go.
    pad(&mut h, "deck_1_pad_fx_1_pad", 0, true);
    assert_eq!(snap(&h).pad_fx, Some(PAD_FX_BANKS[0][0]));
    assert_eq!(h.state().frame.snap.as_ref().unwrap().decks[1].pad_fx, None);
    assert_eq!(
        h.state().panels.decks[0].pads.fx_held,
        Some((PadMode::PadFx1, 0, false))
    );
    render(&mut h, "pad-fx-pads");
    pad(&mut h, "deck_1_pad_fx_1_pad", 0, false);
    assert_eq!(snap(&h).pad_fx, None);

    // SHIFT held on the controller: the bank's other 8.
    let (shift, _) = Control::parse("deck_1_shift", None).unwrap();
    h.state_mut().dispatch(shift.command(1.0).unwrap());
    settle(&mut h);
    h.get_by_label("TRANS 1/8");
    h.get_by_label("V.BRAKE 3/4");
    h.get_by_label("BACK SPIN 1/2");
    assert_eq!(h.query_all_by_label("ECHO 1/4").count(), 0);
    pad(&mut h, "deck_1_pad_fx_1_pad_shift", 7, true);
    assert_eq!(snap(&h).pad_fx, Some(PAD_FX_BANKS[0][15]));
    pad(&mut h, "deck_1_pad_fx_1_pad_shift", 7, false);
    assert_eq!(snap(&h).pad_fx, None);
    h.state_mut().dispatch(shift.command(0.0).unwrap());

    // Bank 2; a pad still held when the pads change mode is let go.
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::PadFx2)));
    settle(&mut h);
    h.get_by_label("REVERB 1");
    pad(&mut h, "deck_1_pad_fx_2_pad", 4, true);
    assert_eq!(snap(&h).pad_fx, Some(PAD_FX_BANKS[1][4]));
    h.state_mut()
        .dispatch(Command::View(ViewCmd::PadMode(deck, PadMode::HotCue)));
    settle(&mut h);
    assert_eq!(snap(&h).pad_fx, None);
    assert_eq!(h.state().panels.decks[0].pads.fx_held, None);
}

/// Controller mode: Perform's decks, then the Mapping, History and Library tabs. MIDI
/// messages reach the Mapping tab's list and the History.
#[test]
fn controller_mode_has_the_decks_and_its_tabs() {
    use crate::core::midi::MidiMsg;
    let mut h = start("controller-mode");
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Controller).into());
    steps(&mut h, 5);
    assert!(h.query_all_by_label("CUE").count() >= 2, "the decks");
    assert!(
        h.query_all_by_label("Show file").count() > 0,
        "the Mapping tab"
    );
    // A mapping of the user's, to edit (a built-in one can't be).
    let (store, dir) = crate::core::controllers::test_store("controller-mode");
    let id = store.create("Test", "Pad", None, None).unwrap();
    let c = &mut h.state_mut().panels.controller;
    c.mine = Some(dir.clone());
    c.set_active(store.get(&id));
    h.state_mut().panels.controller.on_midi(MidiMsg {
        port: 0,
        bytes: vec![0x90, 0x0B, 0x7F],
        at: std::time::Instant::now(),
        did: None,
        pressed: None,
    });
    // The message joins the list, to map to a command; one mapped, for the picture.
    let crossfader = crate::core::bus::Control::Master(earshot_engine::MasterParam::Crossfader);
    h.state().panels.controller.learned.set(
        (0xB6, 0x1F),
        crate::core::midi::Learn {
            control: crossfader,
            arg: None,
            input: crate::core::midi::Input::Cc,
            display_only: false,
        },
    );
    steps(&mut h, 3);
    assert!(h.query_all_by_label_contains("90 0B").count() > 0);
    render(&mut h, "controller-mode");
    // Pick a command for the message pressed: open its list, search, click.
    h.query_by_label("—")
        .or_else(|| h.query_by_value("—"))
        .expect("the row's command list")
        .click();
    steps(&mut h, 3);
    h.get_by_role(egui::accesskit::Role::TextInput)
        .type_text("deck_2_pl");
    steps(&mut h, 3);
    h.get_by_label("deck_2_play").click();
    steps(&mut h, 3);
    let l = h
        .state()
        .panels
        .controller
        .learned
        .get((0x90, 0x0B))
        .expect("mapped");
    assert_eq!(
        l.control,
        crate::core::bus::Control::Deck(
            DeckId::new(1).unwrap(),
            crate::core::bus::DeckControl::Play
        )
    );
    assert!(
        h.query_by_label("deck_2_play")
            .or_else(|| h.query_by_value("deck_2_play"))
            .is_some(),
        "shown in its row"
    );
    h.get_all_by_label("History").next().unwrap().click();
    steps(&mut h, 3);
    assert!(h.query_all_by_label_contains("not mapped").count() > 0);
    h.get_all_by_label("Library").next().unwrap().click();
    steps(&mut h, 5);
    assert!(h.query_all_by_label("Show file").count() == 0);
    assert_eq!(h.state().prefs.mode, Mode::Controller);
}

/// Instant doubles: deck B gets deck A's track at the same place, playing in step;
/// LOAD pressed twice quickly does it too.
#[test]
fn instant_doubles() {
    let mut h = start("instant-doubles");
    let (a, b) = (DeckId::new(0).unwrap(), DeckId::new(1).unwrap());
    let ids = ids(&h);
    h.state_mut().load(Some(a), ids[0]);
    settle_until(&mut h, |app| app.frame.deck(a).grid.is_some());
    h.state_mut().dispatch((a, EngineCmd::Play(Set::On)).into());
    h.state_mut().dispatch(ViewCmd::InstantDouble(b).into());
    settle_until(&mut h, |app| {
        let s = app.frame.snap.as_ref().unwrap();
        let (x, y) = (s.deck(a), s.deck(b));
        y.track_id == Some(ids[0])
            && y.playing
            && x.position > 0.0
            && (x.position - y.position).abs() < 1e-6
    });
    assert!(
        h.state().panels.decks[1].pending().is_none(),
        "nothing left loading"
    );
}

/// Two presses closer than [`super::DOUBLE_TAP`] are a double tap; a third starts
/// again, and a slow second press isn't one.
#[test]
fn double_tap_on_load() {
    use super::{DOUBLE_TAP, double_tap};
    let t0 = std::time::Instant::now();
    let soon = t0 + DOUBLE_TAP / 2;
    let mut last = None;
    assert!(!double_tap(&mut last, t0));
    assert!(double_tap(&mut last, soon));
    assert!(
        !double_tap(&mut last, soon + DOUBLE_TAP / 4),
        "a third press starts again"
    );
    assert!(!double_tap(&mut last, soon + DOUBLE_TAP * 2), "too slow");
}

/// The music folders are browsed in the earshot library, under Storage › Local; the
/// + pane only adds sources, and lists none of them.
#[test]
fn folders_are_in_the_librarys_storage() {
    use crate::core::view::Source;
    use crate::ui::panels::library::browser::Scope;
    let mut h = start("storage");
    let all = h.state().index.tracks().len();
    let music = h.state().panels.library.main.browser.folders[0].clone();
    let name = std::path::Path::new(&music)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::Manage)).into());
    steps(&mut h, 3);
    h.get_by_label("Add a folder…");
    let row = format!("{name}  ({all})");
    assert!(h.query_by_label(&row).is_none(), "+ lists no folders");

    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Source::AllTracks)).into());
    steps(&mut h, 3);
    assert!(h.query_by_label("Add a folder…").is_none());
    h.get_by_label(&format!("Local  ({all})"));
    h.get_by_label(&row).click();
    steps(&mut h, 3);
    let browser = &h.state().panels.library.main.browser;
    assert_eq!(*browser.scope(), Scope::Folder(music));
    assert_eq!(browser.shown().len(), all);
    render(&mut h, "storage");
}

/// FX Lab: it opens on the unit's effect; a copy with a block added plays on the
/// unit as it's edited, and Save writes it as JSON and lists it.
#[test]
fn the_fx_lab_builds_plays_and_saves_an_effect() {
    let mut h = start("fx_lab");
    h.state_mut().dispatch(ViewCmd::SetMode(Mode::FxLab).into());
    steps(&mut h, 3);
    assert!(h.query_by_label("Save as new…").is_some(), "the lab's bar");
    assert!(h.query_by_label("Add block").is_some(), "the editor");
    let program = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().mixer.fx[0].program;
    h.get_by_label("Duplicate").click();
    steps(&mut h, 2);
    let blocks = |a: &EarshotApp| a.panels.fx_lab.draft().map_or(0, |d| d.blocks.len());
    assert_eq!(blocks(h.state()), 1);
    // It's at the foot of the chain: scrolled to first.
    h.get_by_label("Add block").scroll_to_me();
    steps(&mut h, 3);
    h.get_by_label("Add block").click();
    settle_until(&mut h, |a| blocks(a) == 2);
    let draft = earshot_engine::factory::program_id("lab/draft");
    settle_until(&mut h, |a| program(a) == draft);
    h.get_by_label("Save").click();
    let saved = earshot_engine::factory::program_id("user/echo-copy");
    settle_until(&mut h, |a| program(a) == saved);
    steps(&mut h, 3);
    render(&mut h, "fx_lab");
    let app = h.state();
    let e = app.effects.get("user/echo-copy").expect("listed");
    assert_eq!(e.patch.name, "Echo copy");
    assert_eq!(e.patch.blocks.len(), 2, "the delay added");
    let file = app.effects.dir().unwrap().join("echo-copy.json");
    let back = earshot_engine::Patch::from_json(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(back, e.patch);
    // Headphones: FX CUE, from the lab's strip (scrolled back to the top).
    let unit = |a: &EarshotApp| a.frame.snap.as_ref().unwrap().mixer.fx[0];
    h.get_by_label("Headphones").scroll_to_me();
    steps(&mut h, 3);
    h.get_by_label("Headphones").click();
    settle_until(&mut h, |a| unit(a).cue && !unit(a).enabled);
    // And the FX CUE control (the top bar's CUE, a controller's button).
    let cmd = crate::core::bus::Control::Fx(0, crate::core::bus::FxControl::Cue).command(1.0);
    h.state_mut().dispatch(cmd.unwrap());
    settle_until(&mut h, |a| !unit(a).cue);
    // The Library tab: the songs, to load and try effects on; the editor's gone.
    let title = h.state().index.tracks()[0].title.clone();
    h.get_by_label("Library").click();
    steps(&mut h, 3);
    assert!(h.query_by_label("Add block").is_none());
    render(&mut h, "fx_lab_library");
    assert!(
        h.query_all_by_label_contains(&title).count() > 0,
        "{title} listed"
    );
    h.get_by_label("Lab").click();
    steps(&mut h, 3);
    assert!(h.query_by_label("Add block").is_some());
}

/// The Camelot pane: the playing track's key in the middle of the wheel. A click on a
/// key shows only that key's tracks in the list; Ctrl+click adds another; "BPM ±10%"
/// filters by the playing track's tempo too.
#[test]
fn the_camelot_wheel_filters_the_list() {
    use crate::core::history::RefSource;
    use crate::core::keys::{Camelot, key_name};
    use crate::core::view::Aside;
    use crate::ui::panels::library::table::ColumnId;
    let mut h = start("camelot");
    let deck = h.state().prefs.decks()[0];
    let id = *ids(&h).first().unwrap();
    h.state_mut().load(Some(deck), id);
    settle_until(&mut h, |a| a.panels.decks[deck.index()].wave.is_some());
    h.state_mut().dispatch(Command::from((
        deck,
        EngineCmd::Play(earshot_engine::Set::On),
    )));
    h.state_mut()
        .dispatch(ViewCmd::Aside(Some(Aside::Camelot)).into());
    settle_until(&mut h, |a| a.panels.library.camelot.reference.is_some());
    steps(&mut h, 3);
    render(&mut h, "camelot");
    let key = h
        .state()
        .panels
        .library
        .camelot
        .reference
        .as_ref()
        .unwrap()
        .key;

    let shown = |h: &H| -> Vec<Option<Camelot>> {
        let a = h.state();
        a.panels
            .library
            .main
            .browser
            .shown()
            .iter()
            .map(|id| a.index.get(*id).and_then(|t| t.key))
            .collect()
    };
    let all = shown(&h).len();
    let click = |h: &mut H, k: Camelot, modifiers: egui::Modifiers| {
        let pos = h.state().panels.library.camelot.key_pos(k).unwrap();
        // Held on the keyboard, as the window says, as well as on the click.
        h.input_mut().modifiers = modifiers;
        h.event(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers,
            });
        }
        steps(h, 3);
        h.input_mut().modifiers = egui::Modifiers::NONE;
    };
    let k = |s: &str| crate::core::keys::parse_key(s).unwrap();
    let a = key.unwrap_or(k("8A"));
    let b = Camelot {
        n: a.n % 12 + 1,
        ..a
    };
    click(&mut h, a, egui::Modifiers::NONE);
    assert!(
        shown(&h).iter().all(|x| *x == Some(a)),
        "only {}",
        key_name(a)
    );
    assert!(!shown(&h).is_empty());
    click(&mut h, b, egui::Modifiers::CTRL);
    let keys = shown(&h);
    assert!(keys.iter().all(|x| *x == Some(a) || *x == Some(b)));
    // The list shows All tracks.
    let table = |h: &H| {
        h.state().panels.library.main.tables.0
            [&crate::ui::panels::library::table::TableView::Library]
            .clone()
    };
    assert_eq!(table(&h).keys(), [a, b].into());
    render(&mut h, "camelot_picked");
    // A key no track is in: none shown.
    let none = Camelot {
        n: (a.n + 5) % 12 + 1,
        minor: !a.minor,
    };
    click(&mut h, none, egui::Modifiers::NONE);
    assert!(shown(&h).is_empty());
    // Clicked again alone: only it; then once more, no key filter.
    click(&mut h, a, egui::Modifiers::NONE);
    click(&mut h, a, egui::Modifiers::NONE);
    assert!(table(&h).keys().is_empty());
    assert_eq!(shown(&h).len(), all);

    // BPM within ±5 % (the default): the playing track's range.
    h.get_by_label("BPM within").click();
    steps(&mut h, 3);
    let want = h.state().panels.library.camelot.bpm_filter();
    assert!(want.is_some());
    assert_eq!(table(&h).text_filter(ColumnId::Bpm), want.as_deref());
    // A wider range (the box's, shared with Suggestions) widens the filter; too wide
    // is held to 25 %.
    h.state_mut().dispatch(ViewCmd::BpmRange(10.0).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.bpm_range, 10.0);
    let wider = h.state().panels.library.camelot.bpm_filter();
    assert_ne!(wider, want);
    assert_eq!(table(&h).text_filter(ColumnId::Bpm), wider.as_deref());
    h.state_mut().dispatch(ViewCmd::BpmRange(90.0).into());
    assert_eq!(h.state().prefs.bpm_range, 25.0);
    h.state_mut().dispatch(ViewCmd::BpmRange(5.0).into());
    steps(&mut h, 3);
    h.get_by_label("BPM within").click();
    steps(&mut h, 3);
    assert_eq!(table(&h).text_filter(ColumnId::Bpm), None);

    // Its own Auto / A / B / Selected, as Suggestions has: B is empty...
    let wheel = |h: &H| h.state().panels.library.camelot.reference.map(|r| r.id);
    h.state_mut().panels.library.camelot.source = RefSource::Deck(1);
    steps(&mut h, 3);
    assert_eq!(wheel(&h), None);
    h.get_by_label("Nothing on deck B");
    // ...and Selected follows the list's selected track.
    h.state_mut().panels.library.camelot.source = RefSource::Selected;
    press(&mut h, egui::Modifiers::NONE, Key::ArrowDown);
    steps(&mut h, 3);
    let focused = h.state().panels.library.main.browser.focused();
    assert!(focused.is_some());
    assert_eq!(wheel(&h), focused);
    render(&mut h, "camelot_selected");
}
