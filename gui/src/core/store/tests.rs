use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use earshot_engine::beatgrid::{Beatgrid, Constant, GridModel};
use earshot_engine::decode::TrackTags;

use super::*;
use crate::core::collections::CollectionKind::{Crate, Flow, Folder, Playlist, Smart};
use crate::core::collections::{FlowGraph, FlowNode, Section};
use crate::core::sources::{NewSource, SourceId, SourceKind};
use write::save_features;

/// A fresh database in its own folder, which also serves as the library root.
fn setup(name: &str) -> (PathBuf, Writer) {
    let dir = std::env::temp_dir().join(format!("earshot-store-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("music")).unwrap();
    let w = Writer::new(open_writer(&dir.join(FILE_NAME)).unwrap());
    (dir, w)
}

fn tags(title: &str, artist: &str) -> TrackTags {
    TrackTags {
        title: Some(title.into()),
        artist: Some(artist.into()),
        album: None,
        genre: None,
        bpm: Some(124.0),
        key: Some("8A".into()),
        duration: Some(300.0),
    }
}

fn file(path: &Path, title: &str, hash: Option<u8>) -> ScannedFile {
    ScannedFile {
        path: path.into(),
        size: 1000,
        mtime_ns: 1,
        tags: tags(title, "Someone"),
        tag_hash: hash.map(|h| [h; 32]),
    }
}

/// Add a music folder.
fn add_folder(w: &mut Writer, path: &Path) -> SourceId {
    w.add_source(&NewSource::folder(path.into())).unwrap()
}

/// Scan these files (all of them changed) under `dir/music`.
fn scan(w: &mut Writer, dir: &Path, files: &[ScannedFile]) {
    let root = dir.join("music");
    let found: Vec<PathBuf> = files.iter().map(|f| f.path.clone()).collect();
    w.apply_scan(&[root], &found, files).unwrap();
}

fn library(w: &mut Writer) -> Vec<LibTrack> {
    read::tracks(w.conn(), None).unwrap()
}

fn grid(bpm: f64) -> Beatgrid {
    Beatgrid::constant(bpm, 0.0, 60.0).unwrap()
}

#[test]
fn an_old_development_database_is_refused() {
    let (dir, w) = setup("older");
    // Made before there were migrations: no application id.
    w.conn().pragma_update(None, "application_id", 0).unwrap();
    w.conn().pragma_update(None, "user_version", 2).unwrap();
    drop(w);
    let err = open_writer(&dir.join(FILE_NAME)).unwrap_err();
    assert!(matches!(err, StoreError::TooOld { found: 2 }));
    assert!(err.to_string().contains("delete library.db"), "{err}");
}

/// A steady grid is saved as its numbers (no beat list), a markers grid as its beats,
/// and both come back exactly. The track's BPM is a steady grid's own.
#[test]
fn grids_are_saved_as_their_models() {
    let (_dir, mut w, id) = one_track("models");
    let c = Constant {
        bpm: 128.37,
        anchor: 12.3456789,
        anchor_pos: 3,
        meter: 4,
    };
    let steady = Beatgrid::from_model(GridModel::Constant(c), 300.0).unwrap();
    let g = w.save_user_grid(id, &steady).unwrap();
    let row: (String, f64, Option<f64>, Option<Vec<u8>>) = w
        .conn()
        .query_row(
            "SELECT kind, bpm, anchor_s, beats FROM beatgrids WHERE id = ?1",
            [g],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(row, ("constant".into(), 128.37, Some(12.3456789), None));
    assert_eq!(library(&mut w)[0].bpm, Some(128.37));
    let (model, src) = read::grid(w.conn(), id).unwrap().unwrap();
    assert_eq!((model, src), (GridModel::Constant(c), GridSource::User));

    let markers = Beatgrid::new(vec![0.25, 0.75, 1.27, 1.76, 2.3], vec![4, 1, 2, 3, 4]).unwrap();
    w.save_user_grid(id, &markers).unwrap();
    let (model, _) = read::grid(w.conn(), id).unwrap().unwrap();
    assert_eq!(model, markers.model());
    assert_eq!(Beatgrid::from_model(model, 3.0).unwrap(), markers);
    assert_eq!(library(&mut w)[0].bpm, Some(117.07), "the average, to 0.01");

    // A row with the wrong columns for its kind can't be saved.
    assert!(
        w.conn()
            .execute(
                "INSERT INTO beatgrids(track_id, source, kind, bpm, beats, created_at)
                 VALUES (?1, 'user', 'constant', 120, x'00', 0)",
                [id],
            )
            .is_err()
    );
}

#[test]
fn opens_twice_and_is_strict() {
    let (dir, w) = setup("open");
    drop(w);
    let w = Writer::new(open_writer(&dir.join(FILE_NAME)).unwrap());
    let c = w.conn();
    let mode: String = c
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let sync: i64 = c
        .pragma_query_value(None, "synchronous", |r| r.get(0))
        .unwrap();
    assert_eq!(sync, 1, "NORMAL");
    // STRICT: a string in an INTEGER column is refused rather than stored.
    assert!(
        c.execute("INSERT INTO tracks(added_at) VALUES ('yesterday')", [])
            .is_err()
    );
}

#[test]
fn a_database_made_before_the_schema_changed_is_refused() {
    let (dir, w) = setup("init-changed");
    w.conn()
        .execute(
            "UPDATE settings SET value = 'old' WHERE key = 'schema.init'",
            [],
        )
        .unwrap();
    drop(w);
    let err = open_writer(&dir.join(FILE_NAME)).unwrap_err();
    assert!(matches!(err, StoreError::InitChanged), "{err}");
    assert!(err.to_string().contains("make clean-db"), "{err}");
}

#[test]
fn migrations_bring_a_database_up_to_date_after_a_backup() {
    let (dir, w) = setup("migrate");
    w.conn()
        .execute(
            "INSERT INTO settings(key, value) VALUES ('kept', 'yes')",
            [],
        )
        .unwrap();
    drop(w);
    let path = dir.join(FILE_NAME);
    let next = "CREATE TABLE added_later (x INTEGER) STRICT;";
    let now = MIGRATIONS.len() as i64;
    let with_next: Vec<&str> = MIGRATIONS.iter().copied().chain([next]).collect();
    let mut conn = Connection::open(&path).unwrap();
    super::migrate_with(&mut conn, &path, &with_next).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, now + 1);
    conn.execute("INSERT INTO added_later VALUES (1)", [])
        .unwrap();
    let kept: String = conn
        .query_row("SELECT value FROM settings WHERE key = 'kept'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(kept, "yes");
    // The backup is the database as it was, before the new migration.
    let bak = Connection::open(dir.join(format!("{FILE_NAME}.v{now}.bak"))).unwrap();
    let v: i64 = bak
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(v, now);
    // Up to date: nothing more to do, and no new backup.
    super::migrate_with(&mut conn, &path, &with_next).unwrap();
}

#[test]
fn the_init_fingerprint_ignores_comments_and_spacing() {
    let a = "-- a table\nCREATE TABLE t (\n  x  INTEGER -- the x\n);\n";
    let b = "CREATE TABLE t (\nx INTEGER\n);";
    assert_eq!(super::init_fingerprint(a), super::init_fingerprint(b));
    assert_ne!(
        super::init_fingerprint(a),
        super::init_fingerprint("CREATE TABLE t (y INTEGER);")
    );
}

#[test]
fn a_newer_database_is_refused() {
    let (dir, w) = setup("newer");
    w.conn().pragma_update(None, "user_version", 99).unwrap();
    drop(w);
    assert!(matches!(
        open_writer(&dir.join(FILE_NAME)),
        Err(StoreError::TooNew { found: 99, .. })
    ));
}

#[test]
fn rescans_keep_what_the_user_typed() {
    let (dir, mut w) = setup("meta");
    add_folder(&mut w, &dir.join("music"));
    let a = dir.join("music").join("a.mp3");
    scan(&mut w, &dir, &[file(&a, "Tag Title", None)]);
    let id = library(&mut w)[0].id;
    w.set_meta(id, "title", "user", Some("My Title")).unwrap();
    assert_eq!(library(&mut w)[0].title, "My Title");

    // The file is retagged: the tag value changes underneath, the user's stays on top.
    scan(&mut w, &dir, &[file(&a, "New Tag Title", None)]);
    let t = &library(&mut w)[0];
    assert_eq!((t.id, t.title.as_str()), (id, "My Title"));
    let tag: String = w
        .conn()
        .query_row(
            "SELECT value FROM track_meta WHERE track_id = ?1 AND field = 'title' AND source = 'tag'",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tag, "New Tag Title");

    // Clearing the user's value shows the tag's again; search follows.
    w.set_meta(id, "title", "user", None).unwrap();
    assert_eq!(library(&mut w)[0].title, "New Tag Title");
    assert_eq!(read::search(w.conn(), "new").unwrap(), vec![id]);
    assert!(read::search(w.conn(), "my").unwrap().is_empty());
}

#[test]
fn a_track_with_no_title_shows_its_file_name() {
    let (dir, mut w) = setup("stem");
    add_folder(&mut w, &dir.join("music"));
    let mut f = file(&dir.join("music").join("Some Song.mp3"), "", None);
    f.tags.title = None;
    scan(&mut w, &dir, &[f]);
    assert_eq!(library(&mut w)[0].title, "Some Song");
}

#[test]
fn a_tagged_album_and_genre_are_listed_and_searchable() {
    let (dir, mut w) = setup("genre");
    add_folder(&mut w, &dir.join("music"));
    let mut f = file(&dir.join("music").join("a.mp3"), "A", None);
    f.tags.album = Some("Night Record".into());
    f.tags.genre = Some("Deep House".into());
    scan(&mut w, &dir, &[f]);
    let t = &library(&mut w)[0];
    assert_eq!(t.album, "Night Record");
    assert_eq!(t.genre, "Deep House");
    assert_eq!(read::search(w.conn(), "deep").unwrap(), vec![t.id]);
    assert_eq!(read::search(w.conn(), "night").unwrap(), vec![t.id]);
}

#[test]
fn a_removed_folders_tracks_are_kept_but_not_listed() {
    let (dir, mut w) = setup("roots");
    add_folder(&mut w, &dir.join("music"));
    scan(
        &mut w,
        &dir,
        &[file(&dir.join("music").join("a.mp3"), "A", None)],
    );
    assert_eq!(library(&mut w).len(), 1);
    let music = read::sources(w.conn()).unwrap()[0].id;
    w.remove_source(music).unwrap();
    assert!(library(&mut w).is_empty());
    let n: i64 = w
        .conn()
        .query_row("SELECT count(*) FROM tracks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

/// A track with an analysis, a hand-fixed grid and a place in a Flow.
fn curated_track(w: &mut Writer, dir: &Path, path: &Path, hash: Option<u8>) -> i64 {
    add_folder(w, &dir.join("music"));
    scan(w, dir, &[file(path, "Moved", hash)]);
    let id = library(w)[0].id;
    w.save_user_grid(id, &grid(128.0)).unwrap();
    w.create_collection(500, None, Flow, "Set", None).unwrap();
    w.save_flow(500, &graph(&[(1, id)], &[])).unwrap();
    id
}

/// A Flow of (card, track) with these links.
fn graph(nodes: &[(u64, i64)], edges: &[(u64, u64)]) -> FlowGraph {
    FlowGraph::new(
        nodes
            .iter()
            .map(|&(id, track)| FlowNode {
                id,
                track,
                x: id as f32,
                y: 0.0,
            })
            .collect(),
        edges.to_vec(),
    )
}

#[test]
fn a_moved_file_with_a_stamped_hash_keeps_its_track() {
    let (dir, mut w) = setup("move-tag");
    let old = dir.join("music").join("old").join("a.mp3");
    let id = curated_track(&mut w, &dir, &old, Some(7));
    // Next scan: the file is somewhere else, with the same TXXX:AUDIO_SHA256.
    scan(
        &mut w,
        &dir,
        &[file(
            &dir.join("music").join("new").join("a.mp3"),
            "Moved",
            Some(7),
        )],
    );
    let lib = library(&mut w);
    assert_eq!(lib.len(), 1);
    assert_eq!(lib[0].id, id);
    assert!(Path::new(&lib[0].path).ends_with(Path::new("new").join("a.mp3")));
    assert_eq!(lib[0].bpm, Some(128.0), "kept its grid");
    let missing: Option<i64> = w
        .conn()
        .query_row(
            "SELECT missing_since FROM files WHERE path = ?1",
            [path_bytes(&old)],
            |r| r.get(0),
        )
        .unwrap();
    assert!(missing.is_some(), "the old location is marked missing");
    assert_eq!(
        read::flow(w.conn(), 500).unwrap().unwrap().2.nodes[0].track,
        id
    );
}

#[test]
fn a_moved_file_hashed_later_is_merged_back() {
    let (dir, mut w) = setup("move-hash");
    let id = curated_track(&mut w, &dir, &dir.join("music").join("a.mp3"), None);
    let old_file: i64 = w
        .conn()
        .query_row("SELECT id FROM files", [], |r| r.get(0))
        .unwrap();
    assert_eq!(w.set_content_hash(old_file, &[9; 32]).unwrap(), None);
    // Moved, no stamped hash: at first it looks like a new track.
    let new_path = dir.join("music").join("renamed.mp3");
    scan(&mut w, &dir, &[file(&new_path, "Moved", None)]);
    let lib = library(&mut w);
    assert_eq!(lib.len(), 1);
    let newcomer = lib[0].id;
    assert_ne!(newcomer, id);
    // The background hash finds it's the same audio.
    let (file_id, _) = read::files_without_hash(w.conn()).unwrap()[0].clone();
    assert_eq!(
        w.set_content_hash(file_id, &[9; 32]).unwrap(),
        Some((newcomer, id))
    );
    let lib = library(&mut w);
    assert_eq!(lib.len(), 1);
    assert_eq!((lib[0].id, lib[0].bpm), (id, Some(128.0)));
    assert_eq!(
        read::track_location(w.conn(), id).unwrap(),
        new_path.clone().into()
    );
    assert_eq!(
        read::flow(w.conn(), 500).unwrap().unwrap().2.nodes[0].track,
        id
    );
    assert!(
        w.take_events()
            .iter()
            .any(|e| matches!(e, StoreEvent::Library(l) if l.len() == 1))
    );
}

#[test]
fn copies_of_the_same_audio_are_duplicates() {
    let (dir, mut w) = setup("dupes");
    add_folder(&mut w, &dir.join("music"));
    scan(
        &mut w,
        &dir,
        &[
            file(&dir.join("music").join("a.mp3"), "A", Some(1)),
            file(&dir.join("music").join("copy of a.mp3"), "A", Some(1)),
            file(&dir.join("music").join("b.mp3"), "B", Some(2)),
        ],
    );
    let lib = library(&mut w);
    assert_eq!(
        lib.len(),
        3,
        "a copy whose original is present is its own track"
    );
    let dupes = read::duplicates(w.conn()).unwrap();
    assert_eq!(dupes.len(), 1);
    assert_eq!(dupes[0].len(), 2);

    // Removing one from the library (an undoable edit) leaves no duplicate; the file
    // stays, a rescan doesn't bring it back, and undo does.
    let copy = dupes[0][1];
    let job = |t: i64| JobRow {
        track: t,
        analyser: "grid".into(),
        want: "missing".into(),
        params: None,
    };
    w.save_jobs(copy, &[job(copy)]).unwrap();
    w.save_jobs(dupes[0][0], &[job(dupes[0][0])]).unwrap();
    let e = w
        .edit(crate::core::edit::EditCmd::RemoveFromLibrary(vec![
            copy, copy,
        ]))
        .unwrap()
        .unwrap();
    assert_eq!(
        e,
        crate::core::edit::Edit::Removal {
            tracks: vec![copy],
            removed: true
        }
    );
    assert!(
        w.take_events()
            .iter()
            .any(|e| matches!(e, StoreEvent::Library(l) if l.len() == 2))
    );
    assert!(read::duplicates(w.conn()).unwrap().is_empty());
    // Its saved analysis queue went with it; the other track's stays.
    let queued: Vec<i64> = read::queued_jobs(w.conn())
        .unwrap()
        .iter()
        .map(|j| j.track)
        .collect();
    assert_eq!(queued, [dupes[0][0]]);
    // (Every file found, the copy changed.)
    let music = dir.join("music");
    let found: Vec<PathBuf> = ["a.mp3", "copy of a.mp3", "b.mp3"]
        .iter()
        .map(|f| music.join(f))
        .collect();
    w.apply_scan(
        std::slice::from_ref(&music),
        &found,
        &[file(&found[1], "A", Some(1))],
    )
    .unwrap();
    assert_eq!(library(&mut w).len(), 2);
    // Removing it again changes nothing.
    assert_eq!(
        w.edit(crate::core::edit::EditCmd::RemoveFromLibrary(vec![copy]))
            .unwrap(),
        None
    );
    w.apply_edit(&e.inverse()).unwrap();
    assert_eq!(library(&mut w).len(), 3);
    assert_eq!(read::duplicates(w.conn()).unwrap().len(), 1);
}

fn analysis(track: i64, bpm: f64, expected: Option<i64>, force: bool) -> AnalysisSave {
    AnalysisSave {
        track,
        analyser: "static".into(),
        mode: "static",
        started_at: 0,
        error: None,
        features: vec![("energy", 0.5), ("drifts", 1.0)],
        waveform: Some(vec![10; 4 * 150]),
        grid: Some(GridSave {
            grid: grid(bpm),
            source: GridSource::Analysis,
            expected_active: expected,
            force,
        }),
        results: vec![("waveform", 1, None), ("grid", 2, None)],
    }
}

fn one_track(name: &str) -> (PathBuf, Writer, i64) {
    let (dir, mut w) = setup(name);
    add_folder(&mut w, &dir.join("music"));
    scan(
        &mut w,
        &dir,
        &[file(&dir.join("music").join("a.mp3"), "A", None)],
    );
    let id = library(&mut w)[0].id;
    (dir, w, id)
}

#[test]
fn the_first_beat_is_kept_with_the_track() {
    let (dir, mut w, id) = one_track("first-beat");
    // Not analysed yet, or by a grid analyser from before first_beat.
    w.save_analysis(analysis(id, 125.0, None, false)).unwrap();
    assert_eq!(read::first_beat(w.conn(), id).unwrap(), None);
    let mut s = analysis(id, 125.0, None, false);
    s.features.push(("first_beat", 12.3));
    w.save_analysis(s).unwrap();
    drop(w);
    // Read back after a restart, with no analysis.
    let c = open_writer(&dir.join(FILE_NAME)).unwrap();
    assert_eq!(read::first_beat(&c, id).unwrap(), Some(12.3));
}

#[test]
fn stale_analyser_results_are_one_query() {
    let (dir, mut w) = setup("stale");
    add_folder(&mut w, &dir.join("music"));
    scan(
        &mut w,
        &dir,
        &[
            file(&dir.join("music").join("a.mp3"), "A", None),
            file(&dir.join("music").join("b.mp3"), "B", None),
        ],
    );
    let ids: Vec<i64> = library(&mut w).iter().map(|t| t.id).collect();
    let (a, b) = (ids[0], ids[1]);
    let stale =
        |w: &Writer, analyser: &str, v: u32| read::stale_tracks(w.conn(), analyser, v).unwrap();
    w.save_analysis(analysis(a, 125.0, None, false)).unwrap();
    // Only the track never analysed…
    assert_eq!(stale(&w, "grid", 2), [b]);
    assert_eq!(stale(&w, "waveform", 1), [b]);
    // …until the analyser's version goes up.
    assert_eq!(stale(&w, "grid", 3), [a, b]);
    // Its file's hash, worked out later, is taken to be the audio it analysed.
    let file: i64 = w
        .conn()
        .query_row("SELECT id FROM files WHERE track_id = ?1", [a], |r| {
            r.get(0)
        })
        .unwrap();
    w.set_content_hash(file, &[7; 32]).unwrap();
    assert_eq!(stale(&w, "grid", 2), [b]);
    // Different audio under the same name (re-encoded, say): stale again.
    w.conn()
        .execute(
            "UPDATE files SET content_hash = ?1 WHERE id = ?2",
            rusqlite::params![vec![8u8; 32], file],
        )
        .unwrap();
    assert_eq!(stale(&w, "grid", 2), [a, b]);
    let r = read::analysis_results(w.conn(), a).unwrap();
    assert!(r.iter().all(|r| !r.same_audio && !r.failed));

    // Loudness measured on a deck load counts; a failed run doesn't.
    w.save_measured(b, &[("lufs", -9.0), ("peak", 0.9), ("energy", 0.4)])
        .unwrap();
    assert_eq!(
        (stale(&w, "loudness", 1), stale(&w, "energy", 1)),
        (vec![a], vec![a])
    );
    let mut failed = analysis(b, 125.0, None, false);
    (failed.grid, failed.results) = (None, vec![("grid", 2, Some("no beats".into()))]);
    w.save_analysis(failed).unwrap();
    assert!(stale(&w, "grid", 2).contains(&b));
}

#[test]
fn the_analysis_queue_and_settings_are_saved() {
    let (_dir, mut w, id) = one_track("jobs");
    let job = |analyser: &str, want: &str| JobRow {
        track: id,
        analyser: analyser.into(),
        want: want.into(),
        params: Some("dynamic".into()),
    };
    w.save_jobs(id, &[job("waveform", "missing"), job("grid", "force")])
        .unwrap();
    assert_eq!(
        read::queued_jobs(w.conn()).unwrap(),
        [job("waveform", "missing"), job("grid", "force")]
    );
    // Saving a track's jobs replaces them; none left clears them.
    w.save_jobs(id, &[job("grid", "stale")]).unwrap();
    assert_eq!(read::queued_jobs(w.conn()).unwrap(), [job("grid", "stale")]);
    w.save_jobs(id, &[]).unwrap();
    assert!(read::queued_jobs(w.conn()).unwrap().is_empty());
    // A track deleted meanwhile is skipped, not an error.
    w.save_jobs(
        9999,
        &[JobRow {
            track: 9999,
            ..job("grid", "stale")
        }],
    )
    .unwrap();
    assert!(read::queued_jobs(w.conn()).unwrap().is_empty());

    assert_eq!(
        read::setting(w.conn(), "analysis.background_workers").unwrap(),
        None
    );
    w.apply(StoreCmd::SetSetting {
        key: "analysis.background_workers".into(),
        value: "2".into(),
    })
    .unwrap();
    assert_eq!(
        read::setting(w.conn(), "analysis.background_workers")
            .unwrap()
            .as_deref(),
        Some("2")
    );
}

/// Plays are saved in the session open at the time; a new session closes an old one
/// left open at its last play.
#[test]
fn plays_are_saved_per_session() {
    let (_dir, mut w, id) = one_track("plays");
    // Before any session, the first play opens one.
    w.apply(StoreCmd::SavePlay {
        track: id,
        deck: 1,
        started_at: 100,
    })
    .unwrap();
    w.end_play(1, 300).unwrap();
    let first = read::plays(w.conn()).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(
        (
            first[0].track,
            first[0].deck,
            first[0].started_at,
            first[0].ended_at
        ),
        (id, 1, 100, Some(300))
    );
    // Ending again changes nothing: that play is over.
    w.end_play(1, 400).unwrap();
    assert_eq!(read::plays(w.conn()).unwrap()[0].ended_at, Some(300));

    let session = w.start_session().unwrap();
    assert_ne!(session, first[0].session);
    // (At its start, here: the plays above are dated before it.)
    let ended: Option<i64> = w
        .conn()
        .query_row(
            "SELECT ended_at FROM sessions WHERE id = ?1",
            [first[0].session],
            |r| r.get(0),
        )
        .unwrap();
    assert!(ended.is_some());
    w.apply(StoreCmd::SavePlay {
        track: id,
        deck: 0,
        started_at: 500,
    })
    .unwrap();
    // A track gone meanwhile isn't recorded.
    w.save_play(9999, 0, 600).unwrap();
    let plays = read::plays(w.conn()).unwrap();
    assert_eq!(plays.len(), 2);
    assert_eq!((plays[1].session, plays[1].ended_at), (session, None));
}

/// The History view's sessions: newest first, only those with plays, each in the
/// order its plays started. A track's play count and last play come with it, and a
/// saved play reports the track changed.
#[test]
fn sessions_list_their_plays_in_order() {
    let (dir, mut w, a) = one_track("sessions");
    scan(
        &mut w,
        &dir,
        &[
            file(&dir.join("music").join("a.mp3"), "A", None),
            file(&dir.join("music").join("b.mp3"), "B", None),
        ],
    );
    let b = library(&mut w).iter().find(|t| t.title == "B").unwrap().id;
    let first = w.start_session().unwrap();
    w.save_play(a, 0, 100).unwrap();
    // Started earlier, on the other deck: it comes first.
    w.save_play(b, 1, 50).unwrap();
    w.save_play(a, 0, 200).unwrap();
    // Nothing played in this one: not listed.
    w.start_session().unwrap();
    let last = w.start_session().unwrap();
    w.take_events();
    w.save_play(b, 0, 900).unwrap();
    let changed = w.take_events();
    assert!(matches!(&changed[..], [StoreEvent::TracksChanged(t)]
            if t[0].id == b && t[0].plays == 2 && t[0].last_played == Some(900)));

    w.apply(StoreCmd::ListSessions).unwrap();
    let Some(StoreEvent::Sessions(s)) = w.take_events().pop() else {
        panic!("no sessions event")
    };
    assert_eq!(
        s.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![last, first]
    );
    assert_eq!(s[0].tracks, vec![b]);
    assert_eq!(s[1].tracks, vec![b, a, a]);
    assert_eq!(s[1].label.len(), "2026-10-13 21:04".len());
    let ta = get(&mut w, a);
    assert_eq!((ta.plays, ta.last_played), (2, Some(200)));
}

/// What each source says for a field, strongest first: the editor's "edited" and
/// "back to the file's value".
#[test]
fn meta_sources_strongest_first() {
    let (_dir, mut w, a) = one_track("meta-sources");
    w.edit(EditCmd::Set {
        tracks: vec![a],
        values: vec![(Field::Title, text("Mine")), (Field::Genre, text("Disco"))],
    })
    .unwrap();
    let m = read::meta_sources(w.conn(), &[a, 9999]).unwrap();
    let pair = |s: &str, v: &str| (s.to_string(), v.to_string());
    assert_eq!(m[&a]["title"], vec![pair("user", "Mine"), pair("tag", "A")]);
    assert_eq!(m[&a]["genre"], vec![pair("user", "Disco")]);
    assert_eq!(m[&a]["artist"], vec![pair("tag", "Someone")]);
    assert!(m[&9999].is_empty());
}

/// The user's mark on whether a track needs attention outlasts analysis, and undoes.
#[test]
fn attention_mark_outlasts_analysis() {
    use crate::core::edit::{EditCmd, Field, Value};
    let (_dir, mut w, id) = one_track("attention");
    w.save_analysis(analysis(id, 125.0, None, false)).unwrap();
    assert_eq!(library(&mut w)[0].needs_attention, None);
    let edit = w
        .edit(EditCmd::Set {
            tracks: vec![id],
            values: vec![(Field::Attention, Some(Value::Flag(false)))],
        })
        .unwrap();
    assert_eq!(library(&mut w)[0].needs_attention, Some(false));
    let active = read::active_grid(w.conn(), id).unwrap().map(|g| g.0);
    w.save_analysis(analysis(id, 125.0, active, true)).unwrap();
    let t = &library(&mut w)[0];
    assert!(t.drifts, "analysis still says it drifts");
    assert_eq!(
        t.needs_attention,
        Some(false),
        "analysing again keeps the mark"
    );
    w.apply_edit(&edit.unwrap().inverse()).unwrap();
    assert_eq!(library(&mut w)[0].needs_attention, None);
}

/// Bug 1: a grid fixed by hand while analysis ran isn't overwritten.
/// Bug 4: and analysis doesn't change the BPM that came with it.
#[test]
fn analysis_keeps_a_grid_fixed_while_it_ran() {
    let (_dir, mut w, id) = one_track("cas");
    // The job starts: no grid yet (expected_active None). Meanwhile the user fixes it.
    let user = w.save_user_grid(id, &grid(126.0)).unwrap();
    let out = w.save_analysis(analysis(id, 125.0, None, false)).unwrap();
    assert!(!out.switched);
    assert_eq!((out.bpm, out.source), (Some(126.0), Some(GridSource::User)));
    let t = &library(&mut w)[0];
    assert_eq!(
        (t.bpm, t.grid_source),
        (Some(126.0), Some(GridSource::User))
    );
    assert!(t.drifts, "the rest of the analysis is still saved");
    assert_eq!(read::active_grid(w.conn(), id).unwrap().unwrap().0, user);

    // Even a forced re-analysis loses if the grid changed after it started…
    let out = w.save_analysis(analysis(id, 125.0, None, true)).unwrap();
    assert!(!out.switched);
    // …but wins when the user asked for it and nothing changed meanwhile. The hand
    // grid is still there to go back to.
    let out = w
        .save_analysis(analysis(id, 125.0, Some(user), true))
        .unwrap();
    assert!(out.switched);
    assert_eq!(out.bpm, Some(125.0));
    let grids: i64 = w
        .conn()
        .query_row(
            "SELECT count(*) FROM beatgrids WHERE track_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(grids, 4);
}

#[test]
fn analysis_of_a_new_track_sets_grid_bpm_and_thumbnail() {
    let (_dir, mut w, id) = one_track("analyse");
    w.take_events();
    let out = w.save_analysis(analysis(id, 125.0, None, false)).unwrap();
    assert!(out.switched);
    let events = w.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StoreEvent::Previews(p) if p[0].0 == id))
    );
    assert!(events.iter().any(
        |e| matches!(e, StoreEvent::TracksChanged(t) if t[0].bpm == Some(125.0) && t[0].energy == Some(0.5))
    ));
    let (g, src) = read::grid(w.conn(), id).unwrap().unwrap();
    assert_eq!((g, src), (grid(125.0).model(), GridSource::Analysis));
    assert!(
        read::waveform(w.conn(), id, earshot_engine::waveform::BINS_PER_SECOND)
            .unwrap()
            .is_some()
    );
}

/// A quick grid is for a track with none: it sets the BPM and the first beat, and
/// never replaces a grid that's there.
#[test]
fn a_quick_grid_is_saved_only_for_a_track_without_a_grid() {
    let (_dir, mut w, id) = one_track("quick");
    w.take_events();
    let saved = w.save_quick_grid(id, &grid(126.0), 1.5, false).unwrap();
    assert!(saved.is_some());
    assert!(w.take_events().iter().any(|e| matches!(
        e,
        StoreEvent::TracksChanged(t)
            if t[0].bpm == Some(126.0) && t[0].grid_source == Some(GridSource::Quick)
    )));
    let (g, src) = read::grid(w.conn(), id).unwrap().unwrap();
    assert_eq!((g, src), (grid(126.0).model(), GridSource::Quick));
    assert_eq!(read::first_beat(w.conn(), id).unwrap(), Some(1.5));
    // Not over another quick grid, an analysed one or a hand-fixed one.
    assert_eq!(
        w.save_quick_grid(id, &grid(100.0), 0.0, false).unwrap(),
        None
    );
    assert_eq!(library(&mut w)[0].bpm, Some(126.0));
    w.save_user_grid(id, &grid(127.0)).unwrap();
    assert_eq!(
        w.save_quick_grid(id, &grid(100.0), 0.0, false).unwrap(),
        None
    );
    assert_eq!(
        (library(&mut w)[0].bpm, library(&mut w)[0].grid_source),
        (Some(127.0), Some(GridSource::User))
    );
    // Asked for again, it takes the place of whatever grid there is.
    assert!(
        w.save_quick_grid(id, &grid(100.0), 0.5, true)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        (library(&mut w)[0].bpm, library(&mut w)[0].grid_source),
        (Some(100.0), Some(GridSource::Quick))
    );
    assert_eq!(read::first_beat(w.conn(), id).unwrap(), Some(0.5));
}

/// Full analysis replaces a quick grid: asked for or not, and even a quick grid
/// that was saved while the analysis ran (which a hand fix would survive).
#[test]
fn analysis_replaces_a_quick_grid() {
    let (_dir, mut w, id) = one_track("quick-replaced");
    let quick = w.save_quick_grid(id, &grid(126.0), 0.0, false).unwrap();
    let out = w.save_analysis(analysis(id, 125.0, quick, false)).unwrap();
    assert!(out.switched);
    assert_eq!(out.source, Some(GridSource::Analysis));

    let (_dir, mut w, id) = one_track("quick-raced");
    // The job started with no grid; the quick grid arrived before it saved.
    w.save_quick_grid(id, &grid(126.0), 0.0, false).unwrap();
    let out = w.save_analysis(analysis(id, 125.0, None, false)).unwrap();
    assert!(out.switched);
    assert_eq!(
        (out.bpm, out.source),
        (Some(125.0), Some(GridSource::Analysis))
    );
}

/// A quick grid fixed by hand becomes the user's, and undoing that goes back to it.
#[test]
fn a_quick_grid_fixed_by_hand_becomes_the_users() {
    let (_dir, mut w, id) = one_track("quick-fixed");
    let quick = w.save_quick_grid(id, &grid(126.0), 0.0, false).unwrap();
    w.take_events();
    let fixed = w.save_user_grid(id, &grid(126.5)).unwrap();
    assert_eq!(
        read::active_grid(w.conn(), id).unwrap(),
        Some((fixed, GridSource::User))
    );
    assert!(w.take_events().iter().any(|e| matches!(
        e,
        StoreEvent::Edited(Edit::Grid { old, new, .. }) if *old == quick && *new == Some(fixed)
    )));
}

/// A scan says which tracks it hadn't seen before, once: a rescan, a changed file
/// and a moved one aren't new.
#[test]
fn a_scan_reports_the_tracks_new_to_the_library() {
    let (dir, mut w) = setup("new-tracks");
    add_folder(&mut w, &dir.join("music"));
    let new = |w: &mut Writer| -> Vec<Vec<i64>> {
        w.take_events()
            .into_iter()
            .filter_map(|e| match e {
                StoreEvent::NewTracks(ids) => Some(ids),
                _ => None,
            })
            .collect()
    };
    w.take_events();
    let (a, b) = (
        dir.join("music").join("a.mp3"),
        dir.join("music").join("b.mp3"),
    );
    scan(&mut w, &dir, &[file(&a, "A", Some(1)), file(&b, "B", None)]);
    let ids: Vec<i64> = library(&mut w).iter().map(|t| t.id).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(new(&mut w), vec![ids.clone()]);
    // Scanned again, one of them changed on disk: nothing new.
    let mut changed = file(&b, "B", None);
    changed.mtime_ns = 2;
    w.apply_scan(&[dir.join("music")], &[a.clone(), b.clone()], &[changed])
        .unwrap();
    assert_eq!(new(&mut w), Vec::<Vec<i64>>::new());
    // A moved to another name: the same track, not a new one. C is new.
    let (moved, c) = (
        dir.join("music").join("a2.mp3"),
        dir.join("music").join("c.mp3"),
    );
    w.apply_scan(
        &[dir.join("music")],
        &[moved.clone(), b, c.clone()],
        &[file(&moved, "A", Some(1)), file(&c, "C", None)],
    )
    .unwrap();
    let lib = library(&mut w);
    assert_eq!(lib.len(), 3);
    let c = lib.iter().find(|t| t.title == "C").unwrap().id;
    assert_eq!(new(&mut w), vec![vec![c]]);
}

/// Bug 4: a grid edit changes the track's BPM, and the library hears about it.
#[test]
fn a_grid_edit_updates_the_bpm() {
    let (_dir, mut w, id) = one_track("edit");
    w.save_analysis(analysis(id, 125.0, None, false)).unwrap();
    w.take_events();
    w.save_user_grid(id, &grid(130.0)).unwrap();
    let events = w.take_events();
    assert!(events.iter().any(|e| matches!(
        e,
        StoreEvent::TracksChanged(t) if t[0].bpm == Some(130.0) && t[0].grid_source == Some(GridSource::User)
    )));
}

#[test]
fn the_main_cue_is_one_per_track_and_kept() {
    let (dir, mut w, id) = one_track("main-cue");
    assert_eq!(read::main_cue(w.conn(), id).unwrap(), None);
    w.save_main_cue(id, 12.5).unwrap();
    // Saving again replaces it.
    w.save_main_cue(id, 20.25).unwrap();
    assert_eq!(read::main_cue(w.conn(), id).unwrap(), Some(20.25));
    let n: i64 = w
        .conn()
        .query_row("SELECT count(*) FROM cues WHERE track_id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 1);
    // Not a hot cue, and not among the cues that go out to other programs.
    assert_eq!(
        read::hotcues(w.conn(), id).unwrap(),
        [None; earshot_engine::HOTCUES]
    );
    assert!(read::all_cues(w.conn(), id).unwrap().is_empty());
    drop(w);
    // Read back after a restart.
    let c = open_writer(&dir.join(FILE_NAME)).unwrap();
    assert_eq!(read::main_cue(&c, id).unwrap(), Some(20.25));
}

#[test]
fn hot_cues_and_memories_save_and_load() {
    let (_dir, mut w, id) = one_track("cues");
    let mut hot = [None; earshot_engine::HOTCUES];
    hot[0] = Some(1.5);
    hot[3] = Some(30.25);
    w.save_hotcues(id, &hot).unwrap();
    assert_eq!(read::hotcues(w.conn(), id).unwrap(), hot);
    // Saving again replaces them.
    hot[0] = None;
    hot[7] = Some(90.0);
    w.save_hotcues(id, &hot).unwrap();
    assert_eq!(read::hotcues(w.conn(), id).unwrap(), hot);

    w.take_events();
    w.add_memory(id, 40.0, Some(48.0)).unwrap();
    w.add_memory(id, 10.0, None).unwrap();
    w.add_memory(id, 10.001, None).unwrap(); // the same cue again: not saved twice
    let m = read::memories(w.conn(), id).unwrap();
    assert_eq!(
        m.iter().map(|m| (m.start, m.end)).collect::<Vec<_>>(),
        [(10.0, None), (40.0, Some(48.0))]
    );
    assert!(w.take_events().iter().all(
        |e| matches!(e, StoreEvent::Cues { track, cues } if *track == id && !cues.memories.is_empty())
    ));
    let kinds: Vec<i64> = w
        .conn()
        .prepare("SELECT kind FROM cues WHERE track_id = ?1 ORDER BY kind")
        .unwrap()
        .query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(kinds, [0, 0, 1, 2], "two hot cues, a memory cue and a loop");

    // Deleting a memory cue leaves the hot cues alone.
    w.delete_memory(id, m[0].id).unwrap();
    assert_eq!(read::memories(w.conn(), id).unwrap(), [m[1].clone()]);
    assert_eq!(read::hotcues(w.conn(), id).unwrap(), hot);
}

#[test]
fn hot_cue_labels_follow_their_pad() {
    let (_dir, mut w, id) = one_track("hot-labels");
    let mut hot = [None; earshot_engine::HOTCUES];
    hot[1] = Some(4.0);
    hot[2] = Some(8.0);
    w.save_hotcues(id, &hot).unwrap();
    w.set_hotcue_label(id, 1, Some("  Drop ")).unwrap();
    w.set_hotcue_label(id, 2, Some("Break")).unwrap();
    // A pad that isn't set has nothing to name.
    w.set_hotcue_label(id, 5, Some("Nope")).unwrap();
    let labels = |w: &Writer| read::hot_labels(w.conn(), id).unwrap();
    assert_eq!(labels(&w)[1].as_deref(), Some("Drop"), "trimmed");
    assert_eq!(labels(&w)[5], None);

    // Saving times (as the engine reports them) keeps the labels of pads still set,
    // even at a new time.
    w.take_events();
    hot[1] = Some(4.5);
    w.apply(StoreCmd::SaveHotcues {
        track: id,
        cues: hot,
    })
    .unwrap();
    assert_eq!(read::hotcues(w.conn(), id).unwrap(), hot);
    assert_eq!(labels(&w)[1].as_deref(), Some("Drop"));
    assert!(matches!(
        w.take_events().last(),
        Some(StoreEvent::Cues { track, cues }) if *track == id && cues.hot_labels[2].is_some()
    ));

    // Clearing a pad clears its label: set again, it comes back unnamed.
    hot[2] = None;
    w.save_hotcues(id, &hot).unwrap();
    hot[2] = Some(9.0);
    w.save_hotcues(id, &hot).unwrap();
    assert_eq!(labels(&w)[2], None);
    // And an empty name is no name.
    w.set_hotcue_label(id, 1, Some("")).unwrap();
    assert!(labels(&w).iter().all(Option::is_none));
}

#[test]
fn memory_labels_and_colours_round_trip() {
    let (_dir, mut w, id) = one_track("memory-labels");
    w.add_memory(id, 10.0, None).unwrap();
    w.add_memory(id, 20.0, Some(24.0)).unwrap();
    let m = read::memories(w.conn(), id).unwrap();
    assert_eq!((m[0].label.as_deref(), m[0].color), (None, None));

    w.take_events();
    w.set_memory_label(id, m[0].id, Some("Vocal in")).unwrap();
    w.set_memory_color(id, m[1].id, Some(0x30_5a_ff)).unwrap();
    let after = read::memories(w.conn(), id).unwrap();
    assert_eq!(after[0].label.as_deref(), Some("Vocal in"));
    assert_eq!(after[1].color, Some(0x30_5a_ff));
    // Each edit is answered with the track's cues as they now are.
    let events = w.take_events();
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events.last(),
        Some(StoreEvent::Cues { track, cues }) if *track == id && cues.memories == after
    ));

    // Hot cue saves leave memory cues alone, labels and colours included.
    let mut hot = [None; earshot_engine::HOTCUES];
    hot[0] = Some(1.0);
    w.save_hotcues(id, &hot).unwrap();
    assert_eq!(read::memories(w.conn(), id).unwrap(), after);

    // Clearing goes back to the defaults; deleting takes the row, name and colour.
    w.set_memory_label(id, m[0].id, None).unwrap();
    w.set_memory_color(id, m[1].id, None).unwrap();
    assert_eq!(read::memories(w.conn(), id).unwrap(), m);
    w.set_memory_label(id, m[1].id, Some("Loop")).unwrap();
    w.delete_memory(id, m[1].id).unwrap();
    assert_eq!(read::memories(w.conn(), id).unwrap(), [m[0].clone()]);
    // A memory cue's id can't be used to name a hot cue's row.
    let hot_row: i64 = w
        .conn()
        .query_row("SELECT id FROM cues WHERE kind = 0", [], |r| r.get(0))
        .unwrap();
    w.set_memory_label(id, hot_row, Some("x")).unwrap();
    let labels = read::hot_labels(w.conn(), id).unwrap();
    assert!(labels.iter().all(Option::is_none));
}

#[test]
fn flows_save_load_move_and_delete() {
    let (_dir, mut w, t) = one_track("flows");
    w.create_folder(1, None, Section::Flows, "Sets").unwrap();
    w.create_collection(2, Some(1), Folder, "Summer", None)
        .unwrap();
    assert!(
        matches!(w.move_to(1, Some(2)), Err(StoreError::Refused(_))),
        "no loops"
    );

    w.create_collection(3, Some(2), Flow, "Warm-up", None)
        .unwrap();
    // The same track twice is fine in a Flow.
    let g = graph(&[(1, t), (2, t)], &[(1, 2)]);
    w.save_flow(3, &g).unwrap();
    assert_eq!(read::flow(w.conn(), 3).unwrap().unwrap().2, g);
    // Saving again with one card moved writes only that (and still loads back).
    let mut moved = g.clone();
    moved.nodes[1].x = 50.0;
    w.save_flow(3, &moved).unwrap();
    assert_eq!(read::flow(w.conn(), 3).unwrap().unwrap().2, moved);

    w.duplicate(3, 4).unwrap();
    w.rename(4, "Peak").unwrap();
    w.move_to(4, None).unwrap();
    let all = read::collections(w.conn()).unwrap();
    assert_eq!(all.iter().filter(|c| c.kind == Folder).count(), 2);
    let peak = all.iter().find(|e| e.id == 4).unwrap();
    assert_eq!(
        (peak.name.as_str(), peak.parent, peak.tracks.len()),
        ("Peak", None, 2)
    );
    assert!(peak.linear);
    assert_eq!(read::flow(w.conn(), 4).unwrap().unwrap().2, moved, "copied");

    // Deleting a folder takes its subfolders and Flows with it; others stay.
    w.take_events();
    w.delete(1).unwrap();
    let mut gone = w
        .take_events()
        .into_iter()
        .find_map(|e| match e {
            StoreEvent::Deleted(ids) => Some(ids),
            _ => None,
        })
        .unwrap();
    gone.sort();
    assert_eq!(gone, vec![1, 2, 3]);
    let all = read::collections(w.conn()).unwrap();
    assert_eq!(all.iter().map(|e| e.id).collect::<Vec<_>>(), vec![4]);
    assert!(read::flow(w.conn(), 3).unwrap().is_none());
}

#[test]
fn a_flow_card_can_follow_several_but_not_loop() {
    let (_dir, mut w, t) = one_track("dag");
    w.create_collection(1, None, Flow, "F", None).unwrap();
    // 1 → 3 and 2 → 3: a join, which the old canvas couldn't keep.
    let join = graph(&[(1, t), (2, t), (3, t)], &[(1, 3), (2, 3)]);
    w.save_flow(1, &join).unwrap();
    assert_eq!(
        read::flow(w.conn(), 1).unwrap().unwrap().2.edges,
        join.edges
    );
    assert!(!read::collections(w.conn()).unwrap()[0].linear);
    let looped = graph(&[(1, t), (2, t)], &[(1, 2), (2, 1)]);
    assert!(matches!(
        w.save_flow(1, &looped),
        Err(StoreError::Refused(_))
    ));
    assert_eq!(
        read::flow(w.conn(), 1).unwrap().unwrap().2,
        join,
        "unchanged"
    );
}

#[test]
fn a_path_through_a_flow_exports_as_a_playlist() {
    let (dir, mut w, a) = one_track("export");
    scan(
        &mut w,
        &dir,
        &[file(&dir.join("music").join("b.mp3"), "B", None)],
    );
    let b = library(&mut w).iter().find(|t| t.id != a).unwrap().id;
    w.create_folder(1, None, Section::Flows, "Sets").unwrap();
    w.create_collection(2, Some(1), Flow, "F", None).unwrap();
    // a → b → a, and a branch a → a.
    let g = graph(&[(1, a), (2, b), (3, a), (4, a)], &[(1, 2), (2, 3), (1, 4)]);
    w.save_flow(2, &g).unwrap();
    assert!(matches!(
        w.export_path(2, &[1, 3], 3, "Not a path"),
        Err(StoreError::Refused(_))
    ));
    w.export_path(2, &[1, 2, 3], 3, "Set A").unwrap();
    assert_eq!(read::collection_tracks(w.conn(), 3).unwrap(), vec![a, b, a]);
    let (parent, source): (Option<i64>, Option<i64>) = w
        .conn()
        .query_row(
            "SELECT parent_id, source_flow_id FROM collections WHERE id = 3",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    // At the top of Playlists: the Flow's folder only holds Flows.
    assert_eq!((parent, source), (None, Some(2)));
    // A snapshot: deleting the Flow keeps the playlist, without its source.
    w.delete(2).unwrap();
    assert_eq!(read::collection_tracks(w.conn(), 3).unwrap(), vec![a, b, a]);
}

#[test]
fn a_crate_holds_each_track_once() {
    let (_dir, mut w, t) = one_track("crate");
    w.create_collection(1, None, Crate, "Disco", None).unwrap();
    w.add_tracks(1, &[t, t]).unwrap();
    w.add_tracks(1, &[t]).unwrap();
    assert_eq!(read::collection_tracks(w.conn(), 1).unwrap(), vec![t]);
    w.remove_tracks(1, &[t]).unwrap();
    assert!(read::collection_tracks(w.conn(), 1).unwrap().is_empty());
    assert!(matches!(
        w.add_tracks(99, &[t]),
        Err(StoreError::NoCollection(99))
    ));
}

#[test]
fn playlists_keep_order_and_repeats() {
    let (dir, mut w, a) = one_track("playlist");
    scan(
        &mut w,
        &dir,
        &[file(&dir.join("music").join("b.mp3"), "B", None)],
    );
    let b = library(&mut w).iter().find(|t| t.id != a).unwrap().id;
    w.create_collection(1, None, Playlist, "P", None).unwrap();
    w.add_tracks(1, &[a, b]).unwrap();
    w.add_tracks(1, &[a]).unwrap();
    assert_eq!(read::collection_tracks(w.conn(), 1).unwrap(), vec![a, b, a]);
    w.remove_tracks(1, &[a]).unwrap();
    assert_eq!(read::collection_tracks(w.conn(), 1).unwrap(), vec![b]);
    w.add_tracks(1, &[a]).unwrap();
    assert_eq!(read::collection_tracks(w.conn(), 1).unwrap(), vec![b, a]);
    let listed = read::collections(w.conn()).unwrap();
    assert_eq!(listed[0].tracks, vec![b, a]);
}

#[test]
fn each_section_has_its_own_folders() {
    let (_dir, mut w, _) = one_track("sections");
    let (crates, lists) = (Section::Crates, Section::Playlists);
    w.create_folder(1, None, crates, "Disco").unwrap();
    w.create_folder(2, Some(1), crates, "Italo").unwrap();
    w.create_folder(3, None, lists, "Gigs").unwrap();
    w.create_collection(4, Some(2), Crate, "A", None).unwrap();
    // A folder made with `create_collection` takes its parent's section.
    w.create_collection(5, Some(1), Folder, "B", None).unwrap();
    assert!(
        matches!(
            w.create_collection(6, Some(1), Playlist, "P", None),
            Err(StoreError::Refused(_))
        ),
        "a playlist in a crate folder"
    );
    w.create_collection(6, Some(3), Smart, "S", None).unwrap();
    assert!(matches!(w.move_to(6, Some(2)), Err(StoreError::Refused(_))));
    assert!(matches!(
        w.create_folder(7, Some(3), Section::Flows, "x"),
        Err(StoreError::Refused(_))
    ));
    w.move_to(4, Some(5)).unwrap();
    w.move_to(2, Some(5)).unwrap();
    w.rename(5, "Mixed").unwrap();
    let all = read::collections(w.conn()).unwrap();
    let get = |id| all.iter().find(|c| c.id == id).unwrap();
    assert_eq!(get(5).section, Section::Crates);
    assert_eq!((get(5).name.as_str(), get(2).parent), ("Mixed", Some(5)));
    assert_eq!(get(6).section, Section::Playlists);
    w.delete(1).unwrap();
    let left: Vec<i64> = read::collections(w.conn())
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(left, vec![3, 6], "the folder took everything in it");
}

#[test]
fn adding_to_a_flow_makes_starting_cards_and_removing_rejoins() {
    let (dir, mut w, a) = one_track("flow-add");
    scan(
        &mut w,
        &dir,
        &[file(&dir.join("music").join("b.mp3"), "B", None)],
    );
    let b = library(&mut w).iter().find(|t| t.id != a).unwrap().id;
    w.create_collection(1, None, Flow, "F", None).unwrap();
    // a → b → a
    w.save_flow(1, &graph(&[(1, a), (2, b), (3, a)], &[(1, 2), (2, 3)]))
        .unwrap();
    w.add_tracks(1, &[b]).unwrap();
    let g = read::flow_graph(w.conn(), 1).unwrap();
    assert_eq!(g.nodes.len(), 4);
    assert_eq!(g.parents(4).count(), 0, "a new starting card");
    // Taking b out removes both its cards; a → a is joined up.
    w.remove_tracks(1, &[b]).unwrap();
    let g = read::flow_graph(w.conn(), 1).unwrap();
    assert_eq!(g.nodes.iter().map(|n| n.id).collect::<Vec<_>>(), vec![1, 3]);
    assert_eq!(g.edges, vec![(1, 3)]);
}

#[test]
fn smart_playlists_run_their_query_in_sql_like_in_memory() {
    use crate::core::index::LibraryIndex;
    use crate::core::query;

    let (dir, mut w) = setup("smart");
    add_folder(&mut w, &dir.join("music"));
    let mut files = vec![];
    for (name, artist, genre, bpm, key) in [
        ("Deep Space", "Daft", "Deep House; Techno", 124.0, "Am"),
        ("Shallow", "Daft", "House", 128.0, "8A"),
        ("Other", "Someone;Guest", "Techno;Deep House", 140.0, "C"),
        ("Warm Up", "Someone", "", 122.0, "9A"),
    ] {
        let mut f = file(&dir.join("music").join(format!("{name}.mp3")), name, None);
        f.tags.artist = Some(artist.into());
        f.tags.genre = Some(genre.into());
        f.tags.bpm = Some(bpm);
        f.tags.key = Some(key.into());
        files.push(f);
    }
    scan(&mut w, &dir, &files);
    let lib = library(&mut w);
    let id = |title: &str| lib.iter().find(|t| t.title == title).unwrap().id;
    // A grid for one of them (so is:analysed and the grid's BPM count).
    w.save_user_grid(id("Other"), &grid(141.0)).unwrap();
    // And a quick grid for another: a BPM, but not "analysed".
    w.save_quick_grid(id("Warm Up"), &grid(123.0), 0.0, false)
        .unwrap();
    w.save_quick_grid(id("Deep Space"), &grid(125.0), 0.0, false)
        .unwrap();
    w.create_collection(9, None, Crate, "C", None).unwrap();
    w.add_tracks(9, &[id("Shallow"), id("Warm Up")]).unwrap();
    // Energy: Deep Space lowest, Warm Up highest.
    for (t, e) in [
        ("Deep Space", 1.0),
        ("Shallow", 2.0),
        ("Other", 3.0),
        ("Warm Up", 4.0),
    ] {
        save_features(w.conn(), id(t), &[("energy", e)], None).unwrap();
    }
    // Two drift, but Deep Space was marked OK; Warm Up was marked as needing attention.
    for t in ["Shallow", "Deep Space"] {
        save_features(w.conn(), id(t), &[("drifts", 1.0)], None).unwrap();
    }
    for (t, flag) in [("Deep Space", 0), ("Warm Up", 1)] {
        w.conn()
            .execute(
                "UPDATE tracks SET needs_attention = ?2 WHERE id = ?1",
                [id(t), flag],
            )
            .unwrap();
    }
    // Plays: Shallow twice (the last an hour ago), Other once, long ago.
    for (t, ago) in [
        ("Shallow", 3 * 86_400),
        ("Shallow", 3600),
        ("Other", 40 * 86_400),
    ] {
        w.save_play(id(t), 0, now() - ago).unwrap();
    }
    let mut ix = LibraryIndex::default();
    ix.replace(library(&mut w));
    let mut colls = crate::core::collections::Collections::default();
    colls.set(read::collections(w.conn()).unwrap());

    w.create_collection(1, None, Smart, "S", Some("")).unwrap();
    for q in [
        "",
        "daft",
        "\"deep space\"",
        "artist:someone",
        "title=shallow",
        "genre=house",
        "genre=techno",
        "artist=someone",
        "artist=guest",
        "artist=\"someone;guest\"",
        "genre=\"deep house\"",
        "genre:house",
        "-genre=techno",
        "bpm:120-126",
        "bpm>=128",
        "bpm:141",
        "key:8A",
        "key:C",
        "key:Cmaj",
        "key:9a",
        "-key:Am",
        "key:8B OR key:9A",
        "sort:key",
        "sort:-key",
        "is:analysed",
        "-is:analysed",
        "in:9",
        "-in:9 daft",
        "energy>=7",
        "rating>=1",
        "-rating>=1",
        "daft OR warm",
        "(daft | someone) bpm<130",
        "time:300",
        "path:shallow",
        "sort:-bpm",
        "sort:title",
        "daft sort:-energy",
        "plays>=1",
        "plays=2",
        "played<7",
        "-played<7",
        "played:0",
        "sort:-plays sort:title",
        "sort:played sort:title",
        "is:drifting",
        "-is:drifting",
        "status:attention",
        "-status:attention",
        "status:quick",
        "status:done",
        "status:none",
        "sort:status sort:title",
    ] {
        w.set_query(1, q).unwrap();
        let parsed = query::parse(q).unwrap();
        let sql = read::collection_tracks(w.conn(), 1).unwrap();
        let mem = ix.query(&parsed, &colls, None);
        if parsed.sort.0.is_empty() {
            let (mut a, mut b) = (sql.clone(), mem.clone());
            a.sort();
            b.sort();
            assert_eq!(a, b, "{q}");
        } else {
            assert_eq!(sql, mem, "{q}");
        }
    }
    // An exact genre or artist is one of a track's several, whole: "house" isn't
    // "deep house".
    for (q, want) in [
        ("genre=house", vec!["Shallow"]),
        ("genre=\"deep house\"", vec!["Deep Space", "Other"]),
        // An exact artist too: one of several.
        ("artist=someone", vec!["Other", "Warm Up"]),
        ("artist=guest", vec!["Other"]),
    ] {
        w.set_query(1, q).unwrap();
        let mut got: Vec<i64> = read::collection_tracks(w.conn(), 1).unwrap();
        got.sort();
        let mut want: Vec<i64> = want.into_iter().map(id).collect();
        want.sort();
        assert_eq!(got, want, "{q}");
    }
    assert!(matches!(
        w.set_query(1, "bpm:"),
        Err(StoreError::BadQuery(_))
    ));
}

/// A Flow's camera is kept with it and comes back with it; only Flows have one.
#[test]
fn a_flows_camera_round_trips_with_the_flow() {
    let (_dir, mut w) = setup("flow-camera");
    w.create_collection(4, None, Flow, "F", None).unwrap();
    w.create_collection(5, None, Crate, "C", None).unwrap();
    let loaded = |w: &mut Writer| {
        w.take_events();
        w.apply(StoreCmd::LoadFlow(4)).unwrap();
        w.take_events().into_iter().find_map(|e| match e {
            StoreEvent::FlowLoaded(f, camera) => Some((f.map(|f| f.0), camera)),
            _ => None,
        })
    };
    assert_eq!(loaded(&mut w), Some((Some(4), None)));
    let camera = [-100.5, -50.0, 900.0, 450.25];
    w.apply(StoreCmd::SaveFlowCamera { id: 4, camera }).unwrap();
    assert_eq!(loaded(&mut w), Some((Some(4), Some(camera))));
    assert!(matches!(
        w.save_flow_camera(5, camera),
        Err(StoreError::NoCollection(5))
    ));
}

/// The actor end to end: commands from "the UI", answers on the read pool and
/// events through the sink.
#[test]
fn the_store_thread_writes_and_reports() {
    let dir = std::env::temp_dir().join(format!("earshot-store-actor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("music")).unwrap();
    let events = Arc::new(Mutex::new(vec![]));
    let sink_events = events.clone();
    let store = Store::open(
        &dir.join(FILE_NAME),
        Arc::new(move |e| sink_events.lock().unwrap().push(e)),
    )
    .unwrap();
    store.send(StoreCmd::AddSource(NewSource::folder(dir.join("music"))));
    let roots = store.call(|w| w.folders()).unwrap();
    assert_eq!(roots, vec![dir.join("music")]);
    let f = file(&dir.join("music").join("a.mp3"), "A", None);
    let root = dir.join("music");
    store
        .call(move |w| {
            w.apply_scan(
                &[root],
                std::slice::from_ref(&f.path),
                std::slice::from_ref(&f),
            )
        })
        .unwrap();
    let id = store.reader.with(|c| read::tracks(c, None)).unwrap()[0].id;
    assert_eq!(store.reader.track(id).unwrap().title, "A");

    let flow = store.new_collection_id();
    store.send(StoreCmd::Create {
        id: flow,
        parent: None,
        kind: Flow,
        name: "F".into(),
        query: None,
    });
    store.send(StoreCmd::SaveFlow {
        id: flow,
        graph: graph(&[(1, id)], &[]),
    });
    store.send(StoreCmd::LoadFlow(flow));
    store.send(StoreCmd::Rename {
        id: 999,
        name: "nothing".into(),
    });
    store.call(|_| Ok(())).unwrap(); // wait for the queue
    let events = events.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StoreEvent::Sources(r) if r.len() == 1))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StoreEvent::Library(l) if l.len() == 1))
    );
    assert!(events.iter().any(
        |e| matches!(e, StoreEvent::FlowLoaded(Some((f, _, g)), _) if *f == flow && g.nodes.len() == 1)
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StoreEvent::Error(StoreError::NoCollection(999))))
    );
    assert_ne!(store.new_collection_id(), flow);
}

/// Bug 6: editing a grid doesn't wait for the database (it used to write while
/// holding the player lock, on the UI thread).
#[test]
fn a_grid_edit_doesnt_wait_for_the_database() {
    use crate::core::player::{self, GridOp};
    use earshot_engine::OutputOptions;
    use earshot_engine::decode::TrackAudio;

    let dir = std::env::temp_dir().join(format!("earshot-store-gridlock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("music")).unwrap();
    let store = Store::open(&dir.join(FILE_NAME), Arc::new(|_| {})).unwrap();
    let root = dir.join("music");
    let f = file(&root.join("a.mp3"), "A", None);
    store
        .call(move |w| {
            w.add_source(&NewSource::folder(root.clone()))?;
            w.apply_scan(
                &[root],
                std::slice::from_ref(&f.path),
                std::slice::from_ref(&f),
            )
        })
        .unwrap();
    let id = store.reader.with(|c| read::tracks(c, None)).unwrap()[0].id;

    let p = player::new_player();
    player::start_engine(
        &p,
        &OutputOptions {
            device: None,
            buffer_frames: Some(256),
            null: true,
            phones_device: None,
            stepped: false,
        },
    )
    .unwrap();
    {
        let mut inner = p.lock().unwrap();
        inner.decks[0].track_id = Some(id);
        inner.decks[0].audio = Some(Arc::new(TrackAudio {
            samples: vec![0.0; 2 * 44100 * 20],
            sample_rate: 44100,
        }));
    }
    // Keep the writer busy, as if a big scan were being written.
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let busy = store.clone();
    let blocker = std::thread::spawn(move || {
        busy.call(move |_| {
            let _ = wait.recv();
            Ok(())
        })
    });
    std::thread::sleep(std::time::Duration::from_millis(50));
    let t = std::time::Instant::now();
    let deck = earshot_engine::DeckId::new(0).unwrap();
    player::edit_grid(&p, &store, deck, GridOp::SetBpm(127.0)).unwrap();
    assert!(t.elapsed() < std::time::Duration::from_millis(500));
    assert!(p.try_lock().is_ok(), "the player lock isn't held");
    release.send(()).unwrap();
    blocker.join().unwrap().unwrap();
    store.call(|_| Ok(())).unwrap();
    let t = store.reader.track(id).unwrap();
    assert_eq!(
        (t.bpm, t.grid_source),
        (Some(127.0), Some(GridSource::User))
    );
    // Saved as a steady grid's numbers: the new tempo, the 1 where it was.
    let (model, _) = store.reader.grid(id).unwrap().unwrap();
    assert!(matches!(model, GridModel::Constant(c) if c.bpm == 127.0));
    // Nudged and anchored: the anchor moves, the tempo stays exactly as typed.
    player::edit_grid(&p, &store, deck, GridOp::Nudge(-10.0)).unwrap();
    player::edit_grid(&p, &store, deck, GridOp::AnchorHere).unwrap();
    store.call(|_| Ok(())).unwrap();
    let (model, _) = store.reader.grid(id).unwrap().unwrap();
    let GridModel::Constant(c) = model else {
        panic!("{model:?}")
    };
    assert_eq!((c.bpm, c.anchor_pos), (127.0, 1));
}

// ---- edits and undo (core::edit) ------------------------------------------------------

use crate::core::edit::{Edit, EditCmd, Field, Value};

/// The edit the last command reported (and forget the other events).
fn edited(w: &mut Writer) -> Edit {
    let mut found = None;
    for e in w.take_events() {
        if let StoreEvent::Edited(e) = e {
            found = Some(e);
        }
    }
    found.expect("an Edited event")
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

/// Two tracks, scanned with tag titles "A" and "B".
fn two_tracks(name: &str) -> (PathBuf, Writer, i64, i64) {
    let (dir, mut w) = setup(name);
    add_folder(&mut w, &dir.join("music"));
    let (fa, fb) = (
        dir.join("music").join("a.mp3"),
        dir.join("music").join("b.mp3"),
    );
    scan(&mut w, &dir, &[file(&fa, "A", None), file(&fb, "B", None)]);
    let lib = library(&mut w);
    let id = |title: &str| lib.iter().find(|t| t.title == title).unwrap().id;
    let (a, b) = (id("A"), id("B"));
    (dir, w, a, b)
}

fn get(w: &mut Writer, id: i64) -> LibTrack {
    library(w).into_iter().find(|t| t.id == id).unwrap()
}

#[test]
fn a_metadata_edit_undoes_back_to_the_tag_and_redoes() {
    let (_dir, mut w, a) = one_track("edit-meta");
    w.edit(EditCmd::Set {
        tracks: vec![a],
        values: vec![(Field::Title, text("Mine")), (Field::Key, text("5A"))],
    })
    .unwrap();
    let e = edited(&mut w);
    let t = get(&mut w, a);
    assert_eq!((t.title.as_str(), t.key.as_deref()), ("Mine", Some("5A")));
    assert_eq!(e.label(), "edit metadata");

    w.apply_edit(&e.inverse()).unwrap();
    let t = get(&mut w, a);
    assert_eq!(
        (t.title.as_str(), t.key.as_deref()),
        ("A", Some("8A")),
        "the tags again"
    );
    assert!(read::search(w.conn(), "mine").unwrap().is_empty());
    w.apply_edit(&e).unwrap();
    assert_eq!(get(&mut w, a).title, "Mine");
    assert_eq!(read::search(w.conn(), "mine").unwrap(), vec![a]);

    // Typing what's already there changes nothing, and isn't an undo step.
    w.take_events();
    let same = EditCmd::Set {
        tracks: vec![a],
        values: vec![(Field::Title, text("Mine"))],
    };
    assert_eq!(w.edit(same).unwrap(), None);
    assert!(
        !w.take_events()
            .iter()
            .any(|e| matches!(e, StoreEvent::Edited(_)))
    );
}

fn key_cols(w: &Writer, id: i64) -> (Option<i64>, Option<i64>) {
    w.conn()
        .query_row(
            "SELECT key_pc, key_minor FROM tracks WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

/// `key_pc` / `key_minor` follow the key that wins: the tag's, the user's over it,
/// the tag's again when the user's is cleared; nothing for a key that doesn't read.
#[test]
fn the_key_columns_follow_the_resolved_key() {
    let (dir, mut w, a) = one_track("key-cols");
    assert_eq!(key_cols(&w, a), (Some(9), Some(1)), "the tag's 8A: A minor");
    w.edit(EditCmd::Set {
        tracks: vec![a],
        values: vec![(Field::Key, text("F#"))],
    })
    .unwrap();
    let e = edited(&mut w);
    assert_eq!(key_cols(&w, a), (Some(6), Some(0)));
    w.apply_edit(&e.inverse()).unwrap();
    assert_eq!(key_cols(&w, a), (Some(9), Some(1)), "undo: the tag's again");
    w.set_meta(a, "key", "user", Some("not a key")).unwrap();
    assert_eq!(key_cols(&w, a), (None, None));
    w.set_meta(a, "key", "user", None).unwrap();
    // A rescan with a new tag.
    let mut f = file(&dir.join("music").join("a.mp3"), "A", None);
    f.size = 2000;
    f.tags.key = Some("Ebm".into());
    scan(&mut w, &dir, &[f]);
    assert_eq!(key_cols(&w, a), (Some(3), Some(1)));

    // A database from before the columns were kept gets them on opening.
    w.conn()
        .execute("UPDATE tracks SET key_pc = NULL, key_minor = NULL", [])
        .unwrap();
    drop(w);
    let w = Writer::new(open_writer(&dir.join(FILE_NAME)).unwrap());
    assert_eq!(key_cols(&w, a), (Some(3), Some(1)));
}

/// A bulk edit only changes the fields it lists: tracks keep their own (mixed)
/// values of the others, and undo puts back each track's own.
#[test]
fn a_bulk_edit_changes_only_the_touched_fields() {
    let (_dir, mut w, a, b) = two_tracks("edit-bulk");
    w.edit(EditCmd::Set {
        tracks: vec![a],
        values: vec![
            (Field::Artist, text("Artist A")),
            (Field::Genre, text("Disco")),
        ],
    })
    .unwrap();
    w.take_events();
    w.edit(EditCmd::Set {
        tracks: vec![a, b],
        values: vec![
            (Field::Genre, text("House")),
            (Field::Rating, Some(Value::Rating(4))),
        ],
    })
    .unwrap();
    let bulk = edited(&mut w);
    let (ta, tb) = (get(&mut w, a), get(&mut w, b));
    assert_eq!(
        (ta.artist.as_str(), tb.artist.as_str()),
        ("Artist A", "Someone")
    );
    assert_eq!((ta.title.as_str(), tb.title.as_str()), ("A", "B"));
    assert_eq!((ta.genre.as_str(), tb.genre.as_str()), ("House", "House"));
    assert_eq!((ta.rating, tb.rating), (Some(4), Some(4)));
    assert_eq!(bulk.label(), "edit metadata of 2 tracks");

    w.apply_edit(&bulk.inverse()).unwrap();
    let (ta, tb) = (get(&mut w, a), get(&mut w, b));
    assert_eq!((ta.genre.as_str(), tb.genre.as_str()), ("Disco", ""));
    assert_eq!((ta.rating, tb.rating), (None, None));
    assert_eq!(ta.artist, "Artist A");
}

#[test]
fn ratings_colours_and_tags_undo_and_redo() {
    let (_dir, mut w, a, b) = two_tracks("edit-tags");
    w.edit(EditCmd::Set {
        tracks: vec![a],
        values: vec![
            (Field::Rating, Some(Value::Rating(3))),
            (Field::Colour, Some(Value::Colour(0xFF8800))),
            (Field::Tags, Some(Value::tags(["warm", " vocal ", "warm"]))),
        ],
    })
    .unwrap();
    let set = edited(&mut w);
    let t = get(&mut w, a);
    assert_eq!((t.rating, t.colour), (Some(3), Some(0xFF8800)));
    assert_eq!(t.tags, ["vocal", "warm"]);

    // Add a tag to both: a keeps its others.
    w.edit(EditCmd::AddTag {
        tracks: vec![a, b],
        tag: "peak".into(),
    })
    .unwrap();
    let add = edited(&mut w);
    assert_eq!(get(&mut w, a).tags, ["peak", "vocal", "warm"]);
    assert_eq!(get(&mut w, b).tags, ["peak"]);
    w.edit(EditCmd::RemoveTag {
        tracks: vec![a],
        tag: "warm".into(),
    })
    .unwrap();
    let remove = edited(&mut w);
    assert_eq!(get(&mut w, a).tags, ["peak", "vocal"]);

    for e in [&remove, &add, &set] {
        w.apply_edit(&e.inverse()).unwrap();
    }
    let t = get(&mut w, a);
    assert_eq!((t.rating, t.colour, t.tags.len()), (None, None, 0));
    assert!(get(&mut w, b).tags.is_empty());
    for e in [&set, &add, &remove] {
        w.apply_edit(e).unwrap();
    }
    let t = get(&mut w, a);
    assert_eq!((t.rating, t.colour), (Some(3), Some(0xFF8800)));
    assert_eq!(t.tags, ["peak", "vocal"]);
}

#[test]
fn a_rescan_keeps_what_the_editor_set() {
    let (dir, mut w, a) = one_track("edit-rescan");
    w.edit(EditCmd::Set {
        tracks: vec![a],
        values: vec![
            (Field::Title, text("Mine")),
            (Field::Album, text("LP")),
            (Field::Rating, Some(Value::Rating(5))),
            (Field::Tags, Some(Value::tags(["dub"]))),
        ],
    })
    .unwrap();
    // The file is retagged and scanned again.
    scan(
        &mut w,
        &dir,
        &[file(&dir.join("music").join("a.mp3"), "Retagged", None)],
    );
    let t = get(&mut w, a);
    assert_eq!((t.title.as_str(), t.album.as_str()), ("Mine", "LP"));
    assert_eq!((t.rating, t.tags), (Some(5), vec!["dub".to_string()]));
}

#[test]
fn grid_edits_undo_to_the_grid_before() {
    let (_dir, mut w, a) = one_track("edit-grid");
    w.save_analysis(analysis(a, 120.0, None, false)).unwrap();
    let analysed = read::active_grid(w.conn(), a).unwrap().unwrap().0;
    w.take_events();
    w.save_user_grid(a, &grid(124.0)).unwrap();
    let first = edited(&mut w);
    w.save_user_grid(a, &grid(126.0)).unwrap();
    let second = edited(&mut w);
    assert_eq!(get(&mut w, a).bpm, Some(126.0));

    w.apply_edit(&second.inverse()).unwrap();
    assert_eq!(get(&mut w, a).bpm, Some(124.0));
    w.apply_edit(&first.inverse()).unwrap();
    let t = get(&mut w, a);
    assert_eq!(
        (t.bpm, t.grid_source),
        (Some(120.0), Some(GridSource::Analysis))
    );
    assert_eq!(read::active_grid(w.conn(), a).unwrap().unwrap().0, analysed);
    w.apply_edit(&first).unwrap();
    w.apply_edit(&second).unwrap();
    let t = get(&mut w, a);
    assert_eq!(
        (t.bpm, t.grid_source),
        (Some(126.0), Some(GridSource::User))
    );

    // A track with no grid before: undo leaves it with none.
    let (_dir, mut w, b) = one_track("edit-grid-none");
    w.save_user_grid(b, &grid(124.0)).unwrap();
    let e = edited(&mut w);
    w.apply_edit(&e.inverse()).unwrap();
    let t = get(&mut w, b);
    assert_eq!((t.bpm, t.grid_source), (None, None));
}

#[test]
fn collection_edits_undo_and_redo() {
    let (_dir, mut w, a, b) = two_tracks("edit-coll");
    w.create_collection(1, None, Crate, "C", None).unwrap();
    w.create_collection(2, None, Playlist, "P", None).unwrap();
    w.create_collection(3, None, Folder, "F", None).unwrap();
    let tracks = |w: &Writer, id| read::collection_tracks(w.conn(), id).unwrap();

    // Crate: a track already in it stays when the add is undone.
    w.add_tracks(1, &[a]).unwrap();
    w.edit(EditCmd::AddTracks {
        to: 1,
        tracks: vec![a, b],
    })
    .unwrap();
    let add = edited(&mut w);
    assert_eq!(tracks(&w, 1).len(), 2);
    w.apply_edit(&add.inverse()).unwrap();
    assert_eq!(tracks(&w, 1), vec![a]);
    w.apply_edit(&add).unwrap();
    w.edit(EditCmd::RemoveTracks {
        from: 1,
        tracks: vec![a],
    })
    .unwrap();
    let remove = edited(&mut w);
    assert_eq!(tracks(&w, 1), vec![b]);
    w.apply_edit(&remove.inverse()).unwrap();
    assert_eq!(tracks(&w, 1).len(), 2);

    // Playlist: add, reorder, remove (every place), each undone in turn.
    w.edit(EditCmd::AddTracks {
        to: 2,
        tracks: vec![a, b, a],
    })
    .unwrap();
    let add = edited(&mut w);
    w.edit(EditCmd::SetTracks {
        collection: 2,
        tracks: vec![b, a, a],
    })
    .unwrap();
    let reorder = edited(&mut w);
    assert_eq!(reorder.label(), "reorder");
    w.edit(EditCmd::RemoveTracks {
        from: 2,
        tracks: vec![a],
    })
    .unwrap();
    let remove = edited(&mut w);
    assert_eq!(tracks(&w, 2), vec![b]);
    w.apply_edit(&remove.inverse()).unwrap();
    assert_eq!(tracks(&w, 2), vec![b, a, a]);
    w.apply_edit(&reorder.inverse()).unwrap();
    assert_eq!(tracks(&w, 2), vec![a, b, a]);
    w.apply_edit(&add.inverse()).unwrap();
    assert!(tracks(&w, 2).is_empty());
    w.apply_edit(&add).unwrap();
    w.apply_edit(&reorder).unwrap();
    assert_eq!(tracks(&w, 2), vec![b, a, a]);

    // Into a folder and back out; a rename.
    w.edit(EditCmd::Move {
        collection: 2,
        parent: Some(3),
    })
    .unwrap();
    let moved = edited(&mut w);
    w.edit(EditCmd::Rename {
        collection: 2,
        name: "Warm-up".into(),
    })
    .unwrap();
    let renamed = edited(&mut w);
    let row = |w: &Writer| {
        read::collections(w.conn())
            .unwrap()
            .into_iter()
            .find(|c| c.id == 2)
            .map(|c| (c.parent, c.name))
            .unwrap()
    };
    assert_eq!(row(&w), (Some(3), "Warm-up".to_string()));
    w.apply_edit(&renamed.inverse()).unwrap();
    w.apply_edit(&moved.inverse()).unwrap();
    assert_eq!(row(&w), (None, "P".to_string()));

    // A smart playlist has no track list to set.
    w.create_collection(4, None, Smart, "S", Some("bpm:>100"))
        .unwrap();
    let set = EditCmd::SetTracks {
        collection: 4,
        tracks: vec![a],
    };
    assert!(w.edit(set).is_err());
}

/// Making, duplicating and deleting collections undo and redo, a folder with
/// everything in it.
#[test]
fn creating_and_deleting_collections_undo_and_redo() {
    let (_dir, mut w, a, b) = two_tracks("edit-create");
    let all = |w: &Writer| {
        let mut v: Vec<(i64, Option<i64>, String, Vec<i64>)> = read::collections(w.conn())
            .unwrap()
            .into_iter()
            .map(|c| (c.id, c.parent, c.name, c.tracks))
            .collect();
        v.sort();
        v
    };
    let create = |id, parent, kind, section, tracks: Vec<i64>| EditCmd::Create {
        id,
        parent,
        kind,
        section,
        name: format!("N{id}"),
        query: None,
        tracks,
    };
    // A crate made with its tracks is one step.
    w.edit(create(1, None, Crate, None, vec![a, b, a])).unwrap();
    let made = edited(&mut w);
    assert_eq!(made.label(), "new crate");
    assert_eq!(all(&w), vec![(1, None, "N1".into(), vec![a, b])]);
    w.apply_edit(&made.inverse()).unwrap();
    assert!(all(&w).is_empty());
    w.apply_edit(&made).unwrap();
    assert_eq!(all(&w), vec![(1, None, "N1".into(), vec![a, b])]);

    // A folder in Crates with a folder and a crate inside; a Flow and a playlist.
    w.edit(create(2, None, Folder, Some(Section::Crates), vec![]))
        .unwrap();
    edited(&mut w);
    w.edit(create(3, Some(2), Folder, None, vec![])).unwrap();
    edited(&mut w);
    w.edit(create(4, Some(3), Crate, None, vec![b])).unwrap();
    edited(&mut w);
    w.edit(create(5, None, Flow, None, vec![a, b])).unwrap();
    edited(&mut w);
    w.edit(create(6, None, Playlist, None, vec![b, a, b]))
        .unwrap();
    edited(&mut w);
    let before = all(&w);
    let graph = read::flow_graph(w.conn(), 5).unwrap();
    assert_eq!(graph.nodes.len(), 2);

    // Duplicating a playlist, undone.
    w.edit(EditCmd::Duplicate { from: 6, to: 7 }).unwrap();
    let dup = edited(&mut w);
    assert!(all(&w).contains(&(7, None, "N6 copy".into(), vec![b, a, b])));
    w.apply_edit(&dup.inverse()).unwrap();
    assert_eq!(all(&w), before);
    assert!(
        w.edit(EditCmd::Duplicate { from: 2, to: 8 }).is_err(),
        "not folders"
    );
    w.take_events();

    // Deleting the folder takes what's in it; undo puts it all back.
    w.edit(EditCmd::Delete(2)).unwrap();
    let events = w.take_events();
    let deleted = events
        .iter()
        .find_map(|e| match e {
            StoreEvent::Deleted(ids) => Some(ids.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(deleted, vec![2, 3, 4]);
    let gone = events
        .into_iter()
        .find_map(|e| match e {
            StoreEvent::Edited(e) => Some(e),
            _ => None,
        })
        .unwrap();
    assert_eq!(gone.label(), "delete folder");
    assert!(all(&w).iter().all(|c| ![2, 3, 4].contains(&c.0)));
    w.apply_edit(&gone.inverse()).unwrap();
    assert_eq!(all(&w), before);
    w.apply_edit(&gone).unwrap();

    // A Flow, with its cards and links.
    w.save_flow(5, &{
        let mut g = graph.clone();
        g.edges.push((g.nodes[0].id, g.nodes[1].id));
        g
    })
    .unwrap();
    let linked = read::flow_graph(w.conn(), 5).unwrap();
    w.edit(EditCmd::Delete(5)).unwrap();
    let gone = edited(&mut w);
    w.apply_edit(&gone.inverse()).unwrap();
    assert_eq!(read::flow_graph(w.conn(), 5).unwrap(), linked);
}

#[test]
fn flow_edits_from_the_library_undo_exactly() {
    let (_dir, mut w, a, b) = two_tracks("edit-flow");
    w.create_collection(1, None, Flow, "F", None).unwrap();
    // a → b → a
    let start = graph(&[(1, a), (2, b), (3, a)], &[(1, 2), (2, 3)]);
    w.save_flow(1, &start).unwrap();
    let flow = |w: &Writer| {
        let mut g = read::flow_graph(w.conn(), 1).unwrap();
        g.edges.sort();
        g
    };

    w.edit(EditCmd::AddTracks {
        to: 1,
        tracks: vec![b],
    })
    .unwrap();
    let add = edited(&mut w);
    assert_eq!(flow(&w).nodes.len(), 4);
    w.edit(EditCmd::RemoveTracks {
        from: 1,
        tracks: vec![b],
    })
    .unwrap();
    let remove = edited(&mut w);
    assert_eq!(flow(&w).edges, vec![(1, 3)], "a → a joined up");

    w.apply_edit(&remove.inverse()).unwrap();
    assert_eq!(flow(&w).nodes.len(), 4);
    assert_eq!(
        flow(&w).edges,
        vec![(1, 2), (2, 3)],
        "the join is taken away"
    );
    w.apply_edit(&add.inverse()).unwrap();
    assert_eq!(flow(&w), start);
    w.apply_edit(&add).unwrap();
    w.apply_edit(&remove).unwrap();
    let ids: Vec<_> = flow(&w).nodes.iter().map(|n| n.id).collect();
    assert_eq!(ids, vec![1, 3]);
}

/// A made-up vector: track `t`'s sound, nearest track `t + 1000`'s.
fn vector(t: i64, dim: usize) -> Vec<f32> {
    // Pseudo-random from t % 1000 (xorshift), so unrelated tracks point every which
    // way; t / 1000 nudges it a little.
    let mut x = (t % 1000) as u64 * 0x9E37_79B9_7F4A_7C15 + 1;
    (0..dim)
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / (1u64 << 24) as f32 - 0.5
                + (t / 1000) as f32 * 0.01 * (i as f32 * 0.5).cos()
        })
        .collect()
}

/// The in-memory block follows the database: loaded on opening, added to as vectors
/// are saved, without a removed track's (and with it again after undo).
#[test]
fn embeddings_are_loaded_once_and_kept_in_step() {
    use crate::core::embeddings::{CLAP_DIM, CLAP_MODEL};
    let (dir, mut w, a, b) = two_tracks("embeddings");
    let block = w.embeddings();
    assert!(block.read().unwrap().is_empty());
    w.save_embedding(a, CLAP_MODEL, &vector(1, CLAP_DIM))
        .unwrap();
    w.save_embedding(b, CLAP_MODEL, &vector(1001, CLAP_DIM))
        .unwrap();
    w.save_embedding(b, "other", &[1.0, 2.0]).unwrap();
    assert!(w.save_embedding(b, CLAP_MODEL, &[f32::NAN]).is_err());
    {
        let e = block.read().unwrap();
        assert_eq!(e.len(), 2);
        let near = e.like_track(a, 5, |_| false);
        assert_eq!(near.len(), 1);
        assert_eq!(near[0].0, b);
        assert!(near[0].1 > 0.999, "the same sound");
    }

    let removal = w
        .edit(EditCmd::RemoveFromLibrary(vec![b]))
        .unwrap()
        .unwrap();
    assert!(block.read().unwrap().get(b).is_none());
    w.apply_edit(&removal.inverse()).unwrap();
    assert!(block.read().unwrap().get(b).is_some());

    // A new run loads them all at once, as one block.
    drop(w);
    let w = Writer::new(open_writer(&dir.join(FILE_NAME)).unwrap());
    let e = w.embeddings();
    let e = e.read().unwrap();
    assert_eq!(e.len(), 2);
    assert_eq!(e.like_track(b, 1, |_| false)[0].0, a);
}

/// Sound-alike search, before (every vector read from the database for each search)
/// and after (one scan over the block in memory). 5,000 tracks of 512 floats.
/// `cargo test --release -p earshot-gui -- --ignored embedding_search_speed --nocapture`
#[test]
#[ignore]
fn embedding_search_speed() {
    use std::time::Instant;

    use crate::core::embeddings::{self, CLAP_DIM, CLAP_MODEL};
    const N: i64 = 5000;
    const SEARCHES: u32 = 20;
    let (dir, w) = setup("embedding-speed");
    {
        let tx = w.conn();
        tx.execute_batch("BEGIN").unwrap();
        for t in 1..=N {
            tx.execute("INSERT INTO tracks(id, added_at) VALUES (?1, 0)", [t])
                .unwrap();
            tx.execute(
                "INSERT INTO embeddings(track_id, model, dim, vector) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    t,
                    CLAP_MODEL,
                    CLAP_DIM as i64,
                    embeddings::to_blob(&vector(t, CLAP_DIM))
                ],
            )
            .unwrap();
        }
        tx.execute_batch("COMMIT").unwrap();
    }

    // Before: read and normalise every vector, then score, for each search.
    let from_db = |q: i64| {
        let rows = read::embeddings(w.conn(), CLAP_MODEL, None).unwrap();
        let query = embeddings::normalised(&rows.iter().find(|r| r.0 == q).unwrap().1).unwrap();
        let mut scored: Vec<(i64, f32)> = rows
            .iter()
            .filter(|r| r.0 != q)
            .map(|(id, v)| {
                (
                    *id,
                    embeddings::dot(&embeddings::normalised(v).unwrap(), &query),
                )
            })
            .collect();
        scored.sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(20);
        scored
    };
    let t = Instant::now();
    let mut before = vec![];
    for i in 0..SEARCHES {
        before = from_db(1 + i as i64);
    }
    let db_ms = t.elapsed().as_secs_f64() * 1000.0 / SEARCHES as f64;

    let t = Instant::now();
    let block = Writer::new(open_writer(&dir.join(FILE_NAME)).unwrap()).embeddings();
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    let block = block.read().unwrap();
    assert_eq!(block.len(), N as usize);
    let t = Instant::now();
    let mut after = vec![];
    for i in 0..SEARCHES {
        after = block.like_track(1 + i as i64, 20, |_| false);
    }
    let mem_ms = t.elapsed().as_secs_f64() * 1000.0 / SEARCHES as f64;
    let ids = |v: &[(i64, f32)]| v.iter().map(|x| x.0).collect::<Vec<_>>();
    assert_eq!(ids(&before)[0], ids(&after)[0]);
    assert_eq!(
        ids(&after)[0],
        SEARCHES as i64 + 1000,
        "its own sound, 1000 on"
    );
    eprintln!(
        "{N} x {CLAP_DIM}: from the database {db_ms:.2} ms per search; \
         loading the block {load_ms:.1} ms once, then {mem_ms:.3} ms per search"
    );
}

mod import {
    use super::*;
    use crate::core::external::{
        ExtCue, ImportNode, ImportOptions, ImportSave, ImportTrack, Marker, NodeKind, external_key,
    };

    /// The library imported from: the first source each test adds ([`library_source`]).
    const LIB: SourceId = 1;

    fn library_source(w: &mut Writer) {
        let id = w
            .add_source(&NewSource {
                kind: SourceKind::RekordboxXml,
                name: "Rekordbox XML".into(),
                location: Some(Path::new("x").join("rb.xml")),
                config: Default::default(),
            })
            .unwrap();
        assert_eq!(id, LIB);
    }

    fn cue(start_s: f64, end_s: Option<f64>, slot: Option<u8>, name: &str) -> ExtCue {
        ExtCue {
            role: if end_s.is_some() { "loop" } else { "cue" }.into(),
            start_s,
            end_s,
            slot,
            name: name.into(),
            colour: Some(0x00FF00),
        }
    }

    fn track(id: &str, file: &Path, title: &str) -> ImportTrack {
        ImportTrack {
            external_id: id.into(),
            file: file.into(),
            meta: vec![("title", title.into()), ("genre", "House".into())],
            rating: Some(4),
            colour: None,
            grid: vec![Marker {
                start_s: 0.1,
                bpm: 120.0,
                beat: 1,
            }],
            hot_cues: vec![cue(1.0, None, Some(0), "drop"), cue(2.0, None, Some(1), "")],
            memory_cues: vec![cue(3.0, None, None, ""), cue(4.0, Some(5.0), None, "")],
        }
    }

    fn playlist(name: &str, tracks: &[&str]) -> ImportNode {
        ImportNode {
            name: name.into(),
            kind: NodeKind::Playlist,
            external: external_key(LIB, Section::Playlists, &[name], NodeKind::Playlist),
            children: vec![],
            tracks: tracks.iter().map(|t| t.to_string()).collect(),
        }
    }

    fn save(
        files: Vec<ScannedFile>,
        tracks: Vec<ImportTrack>,
        friday: &[&str],
        overwrite: bool,
    ) -> ImportSave {
        ImportSave {
            source: LIB,
            options: ImportOptions {
                overwrite,
                ..ImportOptions::default()
            },
            files,
            tracks,
            roots: vec![(
                Section::Playlists,
                ImportNode {
                    name: "Rekordbox XML".into(),
                    kind: NodeKind::Folder,
                    external: external_key(LIB, Section::Playlists, &[], NodeKind::Folder),
                    children: vec![playlist("Friday", friday)],
                    tracks: vec![],
                },
            )],
        }
    }

    fn by_title(w: &mut Writer, title: &str) -> LibTrack {
        library(w)
            .into_iter()
            .find(|t| t.title == title)
            .expect(title)
    }

    fn playlist_tracks(w: &mut Writer) -> Vec<i64> {
        let id: i64 = w
            .conn()
            .query_row(
                "SELECT id FROM collections WHERE kind = 'playlist'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        read::collection_tracks(w.conn(), id).unwrap()
    }

    #[test]
    fn brings_in_tracks_metadata_grids_cues_and_playlists() {
        let (dir, mut w) = setup("import");
        library_source(&mut w);
        let a = dir.join("music").join("a.mp3");
        scan(&mut w, &dir, &[file(&a, "Tag A", None)]);
        // B is outside the library folders: imported, it's listed all the same.
        let b = dir.join("elsewhere").join("b.mp3");
        let tracks = vec![track("1", &a, "RB A"), track("2", &b, "RB B")];
        let files = vec![file(&b, "Tag B", None)];
        let done = w
            .import_external(
                save(files, tracks.clone(), &["2", "1", "2"], false),
                100..110,
            )
            .unwrap();
        assert_eq!(
            (done.tracks, done.collections, done.grids, done.cues),
            (2, 1, 2, 8)
        );
        // Where "Show it" goes: the playlist, not the folder made to hold it.
        let friday: i64 = w
            .conn()
            .query_row(
                "SELECT id FROM collections WHERE name = 'Friday'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(done.shown_in, Some((friday, Section::Playlists)));

        // Without overwrite, the file's title stays; the genre it lacked comes in.
        let ta = by_title(&mut w, "Tag A");
        assert_eq!((ta.genre.as_str(), ta.rating), ("House", Some(4)));
        assert_eq!(
            (ta.bpm, ta.grid_source),
            (Some(120.0), Some(GridSource::Import))
        );
        let tb = by_title(&mut w, "Tag B");
        assert_eq!(playlist_tracks(&mut w), [tb.id, ta.id, tb.id]);
        let hot = read::hotcues(w.conn(), ta.id).unwrap();
        assert_eq!((hot[0], hot[1], hot[2]), (Some(1.0), Some(2.0), None));
        let cues = read::cues(w.conn(), ta.id).unwrap();
        assert_eq!(cues.hot_labels[0].as_deref(), Some("drop"));
        assert_eq!(
            cues.memories
                .iter()
                .map(|m| (m.start, m.end))
                .collect::<Vec<_>>(),
            [(3.0, None), (4.0, Some(5.0))]
        );

        // The user changes things in earshot, the playlist changes in Rekordbox, and
        // it's imported again without overwrite: theirs stays, the playlist follows,
        // nothing is doubled.
        let mut pads = hot;
        pads[0] = Some(9.0);
        w.save_hotcues(ta.id, &pads).unwrap();
        w.set_meta(ta.id, "title", "user", Some("Mine")).unwrap();
        w.import_external(save(vec![], tracks.clone(), &["1"], false), 110..120)
            .unwrap();
        let ta = by_title(&mut w, "Mine");
        assert_eq!(read::hotcues(w.conn(), ta.id).unwrap()[0], Some(9.0));
        assert_eq!(read::memories(w.conn(), ta.id).unwrap().len(), 2);
        assert_eq!(playlist_tracks(&mut w), [ta.id]);
        let n: i64 = w
            .conn()
            .query_row("SELECT count(*) FROM collections", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2, "the folder and the playlist, updated in place");

        // With overwrite, the library's values win, the user's typing included.
        w.import_external(save(vec![], tracks, &["1"], true), 120..130)
            .unwrap();
        let ta = by_title(&mut w, "RB A");
        assert_eq!(read::hotcues(w.conn(), ta.id).unwrap()[0], Some(1.0));
    }

    #[test]
    fn a_track_whose_file_was_unreadable_is_skipped() {
        let (dir, mut w) = setup("import-missing");
        library_source(&mut w);
        let gone = dir.join("music").join("gone.mp3");
        let done = w
            .import_external(
                save(vec![], vec![track("1", &gone, "X")], &["1"], false),
                1..3,
            )
            .unwrap();
        assert_eq!(done.tracks, 0);
        assert_eq!(playlist_tracks(&mut w), Vec::<i64>::new());
    }
}

mod sources {
    use super::*;
    use crate::core::sources::{NewSource, SourceKind};

    /// Rekordbox's library at `folder`'s `master.db` (made up: never opened).
    fn rekordbox(folder: &str) -> NewSource {
        NewSource {
            kind: SourceKind::RekordboxDb,
            name: "Rekordbox".into(),
            location: Some(Path::new(folder).join("master.db")),
            config: Default::default(),
        }
    }

    #[test]
    fn a_program_has_one_library_and_removing_it_switches_it_off() {
        let (_dir, mut w) = setup("sources-program");
        let a = w.add_source(&rekordbox("a")).unwrap();
        // Set somewhere else: the same source, moved.
        let b = w.add_source(&rekordbox("b")).unwrap();
        assert_eq!(a, b);
        let s = read::sources(w.conn()).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].location, Some(Path::new("b").join("master.db")));
        // Removed: kept, switched off, so looking in the usual places won't bring it back.
        w.remove_source(a).unwrap();
        let s = read::sources(w.conn()).unwrap();
        assert_eq!((s.len(), s[0].enabled), (1, false));
        // Set again: on again.
        w.add_source(&rekordbox("c")).unwrap();
        assert!(read::sources(w.conn()).unwrap()[0].enabled);
    }

    #[test]
    fn a_folder_lists_its_files_until_switched_off_or_removed() {
        let (dir, mut w) = setup("sources-folder");
        let music = add_folder(&mut w, &dir.join("music"));
        scan(
            &mut w,
            &dir,
            &[file(&dir.join("music").join("a.mp3"), "A", None)],
        );
        assert_eq!(library(&mut w).len(), 1);
        let mut s = read::sources(w.conn()).unwrap()[0].clone();
        s.enabled = false;
        w.update_source(&s).unwrap();
        assert!(library(&mut w).is_empty(), "switched off");
        s.enabled = true;
        w.update_source(&s).unwrap();
        assert_eq!(library(&mut w).len(), 1);
        // Not a folder: refused.
        assert!(w.add_source(&NewSource::folder(dir.join("nope"))).is_err());
        w.remove_source(music).unwrap();
        assert!(library(&mut w).is_empty());
        assert!(read::sources(w.conn()).unwrap().is_empty());
    }

    #[test]
    fn removing_a_library_takes_what_it_said_about_tracks() {
        let (dir, mut w) = setup("sources-meta");
        add_folder(&mut w, &dir.join("music"));
        scan(
            &mut w,
            &dir,
            &[file(&dir.join("music").join("a.mp3"), "Tag", None)],
        );
        let id = library(&mut w)[0].id;
        let xml = w
            .add_source(&NewSource {
                kind: SourceKind::RekordboxXml,
                name: "XML".into(),
                location: Some(PathBuf::from("x.xml")),
                config: Default::default(),
            })
            .unwrap();
        w.set_meta(id, "genre", &format!("source:{xml}"), Some("House"))
            .unwrap();
        assert_eq!(library(&mut w)[0].genre, "House");
        w.remove_source(xml).unwrap();
        let t = library(&mut w);
        assert_eq!(
            (t.len(), t[0].genre.as_str()),
            (1, ""),
            "still in its folder"
        );
    }
}

#[test]
fn an_imported_playlist_deleted_and_undone_is_still_updated_by_importing_again() {
    use crate::core::edit::EditCmd;
    let (_dir, mut w) = setup("import-undo");
    w.create_collection(1, None, Playlist, "P", None).unwrap();
    w.conn()
        .execute("UPDATE collections SET external = 'x' WHERE id = 1", [])
        .unwrap();
    let external = |w: &mut Writer, id: i64| -> Option<String> {
        w.conn()
            .query_row(
                "SELECT external FROM collections WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    };
    // A duplicate is the user's own.
    w.edit(EditCmd::Duplicate { from: 1, to: 2 }).unwrap();
    assert_eq!(external(&mut w, 2), None);
    let deleted = w.edit(EditCmd::Delete(1)).unwrap().unwrap();
    w.apply_edit(&deleted.inverse()).unwrap();
    assert_eq!(external(&mut w, 1).as_deref(), Some("x"));
}

/// A migration that makes `sources` again (SQLite can't alter a CHECK, so that's
/// how a kind of source is added): what was in it, and the rows that refer to it,
/// come through, and foreign keys are enforced again afterwards.
#[test]
fn a_migration_that_remakes_sources_keeps_them_and_their_tracks() {
    let dir = std::env::temp_dir().join(format!("earshot-store-remake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(FILE_NAME);
    let mut conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    super::migrate_with(&mut conn, &path, MIGRATIONS).unwrap();
    conn.execute_batch(
        "INSERT INTO sources(id, kind, name, location, added_at)
           VALUES (7, 'folder', 'Music', x'2f6d', 1);
         INSERT INTO tracks(id, added_at) VALUES (3, 1);
         INSERT INTO files(track_id, path, size, mtime_ns) VALUES (3, x'2f6d2f61', 10, 1);
         INSERT INTO track_sources(source_id, external_id, track_id, synced_at)
           VALUES (7, '/m/a', 3, 1);",
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO sources(kind, name, added_at) VALUES ('tape', 'B', 1)",
            []
        )
        .is_err(),
        "no tapes before the migration"
    );

    // (Migrations run with foreign keys off, so dropping the old table leaves
    // `track_sources` as it is.)
    let tapes = "CREATE TABLE sources_new (
           id INTEGER PRIMARY KEY,
           kind TEXT NOT NULL CHECK (kind IN ('folder', 's3', 'tape')),
           name TEXT NOT NULL,
           location BLOB,
           config TEXT NOT NULL DEFAULT '{}',
           enabled INTEGER NOT NULL DEFAULT 1,
           added_at INTEGER NOT NULL,
           UNIQUE (kind, location)
         ) STRICT;
         INSERT INTO sources_new(id, kind, name, location, config, enabled, added_at)
           SELECT id, kind, name, location, config, enabled, added_at FROM sources;
         DROP TABLE sources;
         ALTER TABLE sources_new RENAME TO sources;";
    let with_tapes: Vec<&str> = MIGRATIONS.iter().copied().chain([tapes]).collect();
    super::migrate_with(&mut conn, &path, &with_tapes).unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        count("SELECT count(*) FROM sources WHERE id = 7 AND name = 'Music'"),
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM track_sources WHERE source_id = 7"),
        1
    );
    // A file starts with no ETag and nothing waiting to be uploaded.
    assert_eq!(
        count("SELECT count(*) FROM files WHERE etag IS NULL AND unsent = 0"),
        1
    );
    // A tape is a source now, as a bucket is; other kinds are still refused.
    conn.execute_batch(
        "INSERT INTO sources(kind, name, location, added_at) VALUES ('s3', 'B', x'73', 1);
         INSERT INTO sources(kind, name, location, added_at) VALUES ('tape', 'T', x'74', 1);",
    )
    .unwrap();
    assert!(
        conn.execute(
            "INSERT INTO sources(kind, name, added_at) VALUES ('ftp', 'B', 1)",
            []
        )
        .is_err()
    );
    // Foreign keys are on again, and still point at the table made again.
    assert_eq!(count("PRAGMA foreign_keys"), 1);
    conn.execute("DELETE FROM sources WHERE id = 7", [])
        .unwrap();
    assert_eq!(count("SELECT count(*) FROM track_sources"), 0);
    assert!(
        conn.execute(
            "INSERT INTO track_sources(source_id, external_id, track_id, synced_at)
             VALUES (99, 'x', 3, 1)",
            []
        )
        .is_err()
    );
}

/// A key found by analysis is the track's key where its metadata has none; what its
/// tags, another library or the user says wins, and comes back when that's cleared.
#[test]
fn an_analysed_key_shows_unless_the_metadata_has_one() {
    let (dir, mut w) = setup("analysed-key");
    add_folder(&mut w, &dir.join("music"));
    let mut untagged = file(&dir.join("music").join("a.mp3"), "A", None);
    untagged.tags.key = None;
    scan(
        &mut w,
        &dir,
        &[untagged, file(&dir.join("music").join("b.mp3"), "B", None)],
    );
    let key = |w: &mut Writer, title: &str| {
        let t = library(w).into_iter().find(|t| t.title == title).unwrap();
        let cols: (Option<i64>, Option<i64>) = w
            .conn()
            .query_row(
                "SELECT key_pc, key_minor FROM tracks WHERE id = ?1",
                [t.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        (t.id, t.key, cols)
    };
    let (a, none, cols) = key(&mut w, "A");
    assert_eq!((none, cols), (None, (None, None)));

    // A minor, found by analysis (on a deck load, say): Camelot 8A.
    let found = [("key_pc", 9.0), ("key_minor", 1.0), ("key_confidence", 0.3)];
    w.save_measured(a, &found).unwrap();
    assert!(
        w.take_events()
            .iter()
            .any(|e| matches!(e, StoreEvent::TracksChanged(t) if t[0].id == a)),
        "the list hears of it"
    );
    assert_eq!(key(&mut w, "A").1.as_deref(), Some("8A"));
    assert_eq!(key(&mut w, "A").2, (Some(9), Some(1)));
    assert_eq!(
        read::analysed_key(w.conn(), a)
            .unwrap()
            .map(|k| (k.n, k.minor)),
        Some((8, true))
    );
    // It counts as the key analyser having run.
    let ran: Vec<String> = read::analysis_results(w.conn(), a)
        .unwrap()
        .into_iter()
        .map(|r| r.analyser)
        .collect();
    assert!(ran.contains(&"key".to_string()), "{ran:?}");

    // The user says otherwise: theirs shows; cleared, the analysed one is back.
    w.set_meta(a, "key", "user", Some("5B")).unwrap();
    assert_eq!(key(&mut w, "A").1.as_deref(), Some("5B"));
    assert_eq!(key(&mut w, "A").2, (Some(3), Some(0)), "Eb major");
    w.set_meta(a, "key", "user", None).unwrap();
    assert_eq!(key(&mut w, "A").1.as_deref(), Some("8A"));
    assert_eq!(key(&mut w, "A").2, (Some(9), Some(1)));

    // A tagged track keeps its tag's key whatever analysis finds.
    let (b, tagged, _) = key(&mut w, "B");
    assert_eq!(tagged.as_deref(), Some("8A"));
    w.save_measured(
        b,
        &[("key_pc", 0.0), ("key_minor", 0.0), ("key_confidence", 0.2)],
    )
    .unwrap();
    assert_eq!(key(&mut w, "B").1.as_deref(), Some("8A"));
}

/// A bucket object's file row, as a scan records it: `url`, with these tags.
fn object(url: &str, title: &str) -> ScannedObject {
    ScannedObject {
        url: url.into(),
        key: url.rsplit_once('/').unwrap().1.into(),
        size: 1000,
        modified_ns: 1,
        etag: Some("\"e1\"".into()),
        tags: tags(title, "Cloud"),
        tag_hash: None,
    }
}

fn file_id(w: &Writer, path: &[u8]) -> i64 {
    w.conn()
        .query_row("SELECT id FROM files WHERE path = ?1", [path], |r| r.get(0))
        .unwrap()
}

/// The same audio in a bucket and on this computer is one track, played from the
/// local file. Found when the bucket's copy is hashed (it was downloaded): the
/// bucket's track is the one kept (it's the one in use), with the local one's cues,
/// grid, rating, crates and what the user typed.
#[test]
fn a_bucket_track_with_the_audio_of_a_local_one_becomes_it() {
    let (dir, mut w) = setup("twin");
    add_folder(&mut w, &dir.join("music"));
    let local_path = dir.join("music").join("a.mp3");
    scan(&mut w, &dir, &[file(&local_path, "Local title", None)]);
    let local = library(&mut w)[0].id;
    // The local track is the one with history.
    w.set_meta(local, "comment", "user", Some("mine")).unwrap();
    w.save_user_grid(local, &grid(124.0)).unwrap();
    w.save_hotcues(
        local,
        &[Some(1.5), None, None, None, None, None, None, None],
    )
    .unwrap();
    w.conn()
        .execute("UPDATE tracks SET rating = 4 WHERE id = ?1", [local])
        .unwrap();
    w.create_collection(50, None, Crate, "Box", None).unwrap();
    w.add_tracks(50, &[local]).unwrap();
    w.set_content_hash(file_id(&w, &path_bytes(&local_path)), &[7; 32])
        .unwrap();

    // The bucket has it too: two tracks, until the bucket's is hashed.
    let source = w
        .add_source(&NewSource {
            kind: SourceKind::S3,
            name: "Gig box".into(),
            location: Some("s3://tunes".into()),
            config: Default::default(),
        })
        .unwrap();
    let url = "s3://tunes/a.mp3";
    w.record_objects(source, &[object(url, "Cloud title")])
        .unwrap();
    assert_eq!(library(&mut w).len(), 2);
    let cloud = library(&mut w)
        .into_iter()
        .find(|t| t.path == url)
        .unwrap()
        .id;
    // (On a deck it got a hot cue of its own in another slot, and the same slot.)
    w.save_hotcues(
        cloud,
        &[Some(9.0), Some(3.0), None, None, None, None, None, None],
    )
    .unwrap();
    w.take_events();

    let merged = w
        .set_content_hash(file_id(&w, url.as_bytes()), &[7; 32])
        .unwrap();
    assert_eq!(merged, Some((local, cloud)), "the one being hashed is kept");
    let events = w.take_events();
    assert!(events.iter().any(
        |e| matches!(e, StoreEvent::Merged { from, into } if (*from, *into) == (local, cloud))
    ));
    // Its downloaded copy isn't needed any more.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StoreEvent::Redundant(urls) if urls == &[url.to_string()]))
    );

    // One track: at the local file, in the bucket too, with the local one's own.
    let lib = library(&mut w);
    assert_eq!(lib.len(), 1);
    let t = &lib[0];
    assert_eq!(t.id, cloud);
    assert_eq!(t.path, local_path.to_string_lossy());
    assert_eq!(t.remote.as_deref(), Some(url));
    assert_eq!(
        (t.title.as_str(), t.artist.as_str()),
        ("Local title", "Someone")
    );
    assert_eq!(
        (t.comment.as_str(), t.rating, t.bpm),
        ("mine", Some(4), Some(124.0))
    );
    assert_eq!(
        read::track_location(w.conn(), cloud).unwrap(),
        Location::File(local_path.clone())
    );
    // The local track's cue where both had one; the bucket track's in its own slot.
    let cues = read::hotcues(w.conn(), cloud).unwrap();
    assert_eq!((cues[0], cues[1]), (Some(1.5), Some(3.0)));
    assert_eq!(read::collection_tracks(w.conn(), 50).unwrap(), [cloud]);

    // The bucket's object changing doesn't change the track's tags: the local file's
    // are the track's.
    let mut changed = object(url, "Renamed in the bucket");
    changed.etag = Some("\"e2\"".into());
    w.record_objects(source, &[changed]).unwrap();
    assert_eq!(library(&mut w)[0].title, "Local title");

    // The local file gone (a drive unplugged): it's the bucket's track again.
    w.apply_scan(&[dir.join("music")], &[], &[]).unwrap();
    let lib = library(&mut w);
    assert_eq!((lib.len(), lib[0].path.as_str()), (1, url));
    assert_eq!(
        read::track_location(w.conn(), cloud).unwrap(),
        Location::Url(url.into())
    );
}

/// The other way round: the bucket's copy was hashed first (it carries its hash in
/// its tags, or was downloaded before the file was here), and the local file's hash
/// comes later. The local file's track is kept, and keeps its own.
#[test]
fn a_local_file_with_the_audio_of_a_bucket_track_takes_it_in() {
    let (dir, mut w) = setup("twin-local");
    let source = w
        .add_source(&NewSource {
            kind: SourceKind::S3,
            name: "Gig box".into(),
            location: Some("s3://tunes".into()),
            config: Default::default(),
        })
        .unwrap();
    let url = "s3://tunes/a.mp3";
    let mut stamped = object(url, "Cloud title");
    stamped.tag_hash = Some([7; 32]);
    w.record_objects(source, &[stamped]).unwrap();
    let cloud = library(&mut w)[0].id;
    w.save_user_grid(cloud, &grid(126.0)).unwrap();

    add_folder(&mut w, &dir.join("music"));
    let local_path = dir.join("music").join("a.mp3");
    scan(&mut w, &dir, &[file(&local_path, "Local title", None)]);
    assert_eq!(library(&mut w).len(), 2);
    let local = library(&mut w)
        .into_iter()
        .find(|t| t.path != url)
        .unwrap()
        .id;
    let merged = w
        .set_content_hash(file_id(&w, &path_bytes(&local_path)), &[7; 32])
        .unwrap();
    assert_eq!(merged, Some((cloud, local)));
    let lib = library(&mut w);
    assert_eq!(lib.len(), 1);
    // Its own title; the grid it didn't have, from the bucket's track.
    assert_eq!((lib[0].id, lib[0].title.as_str()), (local, "Local title"));
    assert_eq!(lib[0].bpm, Some(126.0));
    assert_eq!(lib[0].remote.as_deref(), Some(url));
    assert_eq!(lib[0].path, local_path.to_string_lossy());

    // Two local files with the same audio stay two tracks (the Duplicates view's).
    let other = dir.join("music").join("b.mp3");
    scan(
        &mut w,
        &dir,
        &[
            file(&local_path, "Local title", None),
            file(&other, "Copy", None),
        ],
    );
    assert_eq!(
        w.set_content_hash(file_id(&w, &path_bytes(&other)), &[7; 32])
            .unwrap(),
        None
    );
    assert_eq!(library(&mut w).len(), 2);
}

/// What's waiting to be uploaded: a copy that's written is, until it has been sent.
/// One written again while it was being sent is still waiting (that upload may not
/// have had the second write in it); the bucket's copy changing drops what waited.
/// It's only said (`StoreEvent::Unsent`) when it changes, or a copy is written.
#[test]
fn an_upload_only_clears_what_it_sent() {
    let (_dir, mut w) = setup("unsent");
    let source = w
        .add_source(&NewSource {
            kind: SourceKind::S3,
            name: "Gig box".into(),
            location: Some("s3://tunes".into()),
            config: Default::default(),
        })
        .unwrap();
    let (a, b) = ("s3://tunes/a.mp3", "s3://tunes/b.mp3");
    w.record_objects(source, &[object(a, "A"), object(b, "B")])
        .unwrap();
    let said = |w: &mut Writer| -> Vec<(Vec<String>, Option<Written>)> {
        w.take_events()
            .into_iter()
            .filter_map(|e| match e {
                StoreEvent::Unsent { all, written } => Some((all, written)),
                _ => None,
            })
            .collect()
    };
    let waiting = |w: &Writer, url: &str| read::object(w.conn(), url).unwrap().unwrap().unsent;
    // Nothing is waiting: said once, to begin with.
    assert_eq!(said(&mut w), [(vec![], None)]);

    // Written: waiting, and said with the copy that was written.
    let wrote = Written {
        url: a.to_string(),
        settling: false,
    };
    w.mark_unsent(a, false).unwrap();
    assert_eq!(said(&mut w), [(vec![a.to_string()], Some(wrote.clone()))]);
    let reading = waiting(&w, a);
    assert_ne!(reading, 0);

    // Written again while that was going up: said again (its wait starts again),
    // and the upload, done, leaves it waiting, with the object's new ETag and size.
    w.mark_unsent(a, false).unwrap();
    assert_eq!(said(&mut w), [(vec![a.to_string()], Some(wrote.clone()))]);
    w.sent(a, Some("\"e2\"".into()), 1200, reading).unwrap();
    assert_eq!(said(&mut w), [], "what's waiting hasn't changed");
    assert_ne!(waiting(&w, a), 0);
    assert_eq!(
        read::objects(w.conn(), "s3://tunes").unwrap()[a],
        (1200, Some("\"e2\"".into()))
    );

    // The next upload has it all: nothing is waiting.
    let reading = waiting(&w, a);
    w.sent(a, Some("\"e3\"".into()), 1200, reading).unwrap();
    assert_eq!(said(&mut w), [(vec![], None)]);
    assert_eq!(waiting(&w, a), 0);

    // A scan that finds nothing waiting changed says nothing; one that finds an
    // object changed in the bucket drops what was waiting for it.
    w.mark_unsent(b, true).unwrap();
    said(&mut w);
    let mut changed = object(a, "A");
    changed.etag = Some("\"e4\"".into());
    w.record_objects(source, &[changed]).unwrap();
    assert_eq!(said(&mut w), []);
    let mut changed = object(b, "Theirs");
    changed.etag = Some("\"e5\"".into());
    w.record_objects(source, &[changed]).unwrap();
    assert_eq!(said(&mut w), [(vec![], None)]);

    // An upload given up on: nothing is waiting for it any more.
    w.mark_unsent(b, true).unwrap();
    w.mark_unsent(b, true).unwrap();
    said(&mut w);
    w.drop_unsent(b).unwrap();
    assert_eq!(said(&mut w), [(vec![], None)]);
    assert_eq!(waiting(&w, b), 0);
}

/// A file is in a folder by `/` after the folder's path, and on Windows by `\` too
/// (its own paths' separator).
#[test]
fn a_path_is_under_its_folder_by_the_platforms_separators() {
    assert!(read::under(b"/m/a.mp3", b"/m"));
    assert!(read::under(b"/m", b"/m/"));
    assert!(!read::under(b"/music/a.mp3", b"/m"));
    assert_eq!(read::under(br"C:\m\a.mp3", br"C:\m"), cfg!(windows));
    assert_eq!(read::under(br"C:\m\a.mp3", br"C:\m\"), cfg!(windows));
    assert!(!read::under(br"C:\music\a.mp3", br"C:\m"));
    let [slash, native] = read::inside_prefixes(b"/m/");
    assert_eq!(slash, b"/m/");
    assert_eq!(native, if cfg!(windows) { &b"/m\\"[..] } else { b"/m/" });
}
