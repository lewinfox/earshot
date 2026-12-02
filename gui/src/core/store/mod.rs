//! The library database (`library.db`, SQLite) and the one thread that writes to it.
//!
//! - [`Store`] owns the only writing connection, on its own thread. Others send it
//!   [`StoreCmd`]s (the UI: never waits) or [`Store::call`] it (background threads
//!   that need the answer). What changed comes back as [`StoreEvent`]s. (Opened from
//!   a thread that steps its background work, `core::background`, it has no thread:
//!   each command is carried out at once, where it's sent.)
//! - [`Reader`] is a small pool of read-only connections for loaders and other
//!   background threads. WAL mode lets them read while the writer writes.
//! - The UI thread never runs SQL.
//!
//! The schema is made by the migrations in `gui/migrations/` ([`MIGRATIONS`]), run in
//! order when the database opens: a new one gets them all, an older one the ones it
//! hasn't had (after a backup copy). `000_init.sql` is the baseline; a database made
//! before an edit to it is refused (its fingerprint, [`init_fingerprint`], doesn't
//! match), so once it stops being edited in place, changes to the schema go in a
//! migration after it (`001_….sql`).

mod read;
mod write;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, RwLock};

use earshot_engine::HOTCUES;
use earshot_engine::media::Location;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

pub use read::{
    CueRow, JobRow, LibTrack, Memory, ObjectRow, PlaySession, Preview, ResultState, Sources,
    TrackCues,
};
pub use write::{AnalysisSave, GridSave, ScannedFile, ScannedObject, Writer, grid_bpm};

use super::background;
use super::collections::{Collection, CollectionKind, FlowGraph, NodeId, Section};
use super::edit::{Edit, EditCmd};
use super::embeddings::Embeddings;
use super::outside::{self, FileKey, Outside};
use super::sources::{NewSource, Source, SourceId};
use earshot_engine::loudness::Loudness;

/// Bump when `engine/src/waveform.rs` changes its output, so cached waveforms are redone.
pub const WAVEFORM_VERSION: i64 = 1;

/// The file name in the data folder. Not `earshot.db`: the schema was rebuilt from
/// scratch, and an old database is left alone rather than migrated.
pub const FILE_NAME: &str = "library.db";

/// The migrations, in order: a database's `user_version` is how many it has had.
/// Add one at the end to change the schema (once `000_init.sql` stops being edited
/// in place).
pub const MIGRATIONS: &[&str] = &[
    include_str!("../../../migrations/000_init.sql"),
    include_str!("../../../migrations/001_downloads.sql"),
];

/// `application_id` of a database made by [`MIGRATIONS`] (ASCII "ears"). Development
/// databases from before there were migrations don't have it, and are refused.
const APPLICATION_ID: i64 = 0x6561_7273;

/// The setting holding [`init_fingerprint`] as it was when the database was made.
const INIT_SETTING: &str = "schema.init";

/// A fingerprint of `000_init.sql`'s statements (comments and spacing left out), so
/// a database made before it was edited is refused rather than failing on a missing
/// table or column.
pub fn init_fingerprint(sql: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for line in sql.lines() {
        let code = line.split("--").next().unwrap_or("").trim();
        if !code.is_empty() {
            h.update(code.split_whitespace().collect::<Vec<_>>().join(" "));
            h.update(b"\n");
        }
    }
    crate::core::hash::to_hex(&h.finalize().into())
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("creating the database: {0}")]
    Create(rusqlite::Error),
    #[error("the database is from a newer earshot (schema {found}, this one knows {known})")]
    TooNew { found: i64, known: i64 },
    #[error(
        "the database is from an older development build (schema {found}); \
         delete {FILE_NAME} in the data folder to start a new library"
    )]
    TooOld { found: i64 },
    #[error(
        "the database was made before the schema (000_init.sql) last changed; \
         delete {FILE_NAME} in the data folder (make clean-db) to start a new library"
    )]
    InitChanged,
    #[error("no track {0}")]
    NoTrack(i64),
    #[error("{0}: not a file on this computer")]
    NotLocal(String),
    #[error("no Flow or folder {0}")]
    NoCollection(i64),
    #[error("track {track}'s beatgrid is unreadable: {reason}")]
    BadGrid { track: i64, reason: String },
    #[error("{0}")]
    Refused(&'static str),
    #[error("smart playlist: {0}")]
    BadQuery(String),
    #[error("the database thread has stopped")]
    Closed,
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Where a beatgrid came from. Stored as TEXT (with a CHECK in the schema).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridSource {
    /// Quick analysis (`audio::quick`): one steady tempo from signal processing, made
    /// when the track was added. The basic level; full analysis replaces it.
    Quick,
    /// Static (one tempo) analysis.
    Analysis,
    /// Dynamic analysis: follows the drift.
    AnalysisDynamic,
    /// Fixed by hand in the grid editor.
    User,
    /// tempo-lock's `<file>.beats.json`.
    Sidecar,
    /// From another library (cratelib, Rekordbox …).
    Import,
}

impl GridSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            GridSource::Quick => "quick",
            GridSource::Analysis => "analysis",
            GridSource::AnalysisDynamic => "analysis-dynamic",
            GridSource::User => "user",
            GridSource::Sidecar => "sidecar",
            GridSource::Import => "import",
        }
    }

    pub fn parse(s: &str) -> Option<GridSource> {
        Some(match s {
            "quick" => GridSource::Quick,
            "analysis" => GridSource::Analysis,
            "analysis-dynamic" => GridSource::AnalysisDynamic,
            "user" => GridSource::User,
            "sidecar" => GridSource::Sidecar,
            "import" => GridSource::Import,
            _ => return None,
        })
    }

    /// How the deck names it.
    pub const fn label(self) -> &'static str {
        match self {
            GridSource::Quick => "quick grid",
            GridSource::Analysis => "analysis",
            GridSource::AnalysisDynamic => "analysis (dynamic)",
            GridSource::User => "user",
            GridSource::Sidecar => "tempo-lock sidecar",
            GridSource::Import => "import",
        }
    }

    /// How far the track has been analysed, going by its grid.
    pub const fn level(self) -> AnalysisLevel {
        match self {
            GridSource::Quick => AnalysisLevel::Basic,
            _ => AnalysisLevel::Full,
        }
    }
}

/// How far a track with a beatgrid has been analysed ([`GridSource::level`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisLevel {
    /// A quick grid only.
    Basic,
    /// Analysed by the worker, fixed by hand, or brought in with its grid.
    Full,
}

/// What a row in `cues` is. Stored as INTEGER.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueKind {
    /// A hot cue: `slot` is the pad (0-7).
    Hot,
    /// A memory cue: a point, no slot.
    Memory,
    /// A memory loop: `end_s` is set, no slot.
    Loop,
    /// The main cue: where the track loads, moved by the Cue button. One per track,
    /// always in slot 0, so `cues`' unique (track, kind, slot) keeps it to one.
    Main,
}

impl CueKind {
    pub const fn as_i64(self) -> i64 {
        match self {
            CueKind::Hot => 0,
            CueKind::Memory => 1,
            CueKind::Loop => 2,
            CueKind::Main => 3,
        }
    }
}

/// Where a Flow's canvas looks: `[left, top, right, bottom]` in canvas points. Kept
/// in the Flow's `collections.view_state` (as JSON), so it goes when the Flow does.
pub type FlowCamera = [f32; 4];

/// What the UI (or anything that doesn't need an answer) asks the Store to do.
/// Results and failures come back as [`StoreEvent`]s.
#[derive(Debug)]
pub enum StoreCmd {
    /// Answered with [`StoreEvent::Sources`].
    ListSources,
    /// A music folder, another library … Adding one that's there (a program's, of
    /// the same kind) sets it again and switches it on.
    AddSource(NewSource),
    /// Its name, location, settings, or switched on or off.
    UpdateSource(Source),
    /// A folder or added library goes (its tracks stay in the database, unlisted
    /// unless another source has them); a program's library is switched off, so
    /// looking in the usual places doesn't bring it back.
    RemoveSource(SourceId),
    /// A hand-edited grid: saved as a new grid row and made the active one.
    SaveUserGrid {
        track: i64,
        grid: Arc<earshot_engine::beatgrid::Beatgrid>,
    },
    /// A quick grid, and where its beats start. For a track that has no grid, else
    /// nothing is saved: unless `replace` (the user asked for it again), which takes
    /// the place of whatever grid there is.
    SaveQuickGrid {
        track: i64,
        grid: Arc<earshot_engine::beatgrid::Beatgrid>,
        first_beat: f64,
        replace: bool,
    },
    /// A waveform worked out on load (the track list shows its thumbnail).
    SaveWaveform {
        track: i64,
        data: Vec<u8>,
    },
    /// Numbers measured outside analysis (loudness on load).
    SaveFeatures {
        track: i64,
        features: Vec<(&'static str, f64)>,
    },
    /// Replace what's in the analysis queue for a track (it survives a restart).
    SaveJobs {
        track: i64,
        jobs: Vec<JobRow>,
    },
    SetSetting {
        key: String,
        value: String,
    },
    /// A field the user typed (`None` clears it, so the tag's value shows again).
    #[allow(dead_code)] // library management API, not wired to the UI yet (tests use it)
    SetMeta {
        track: i64,
        field: String,
        value: Option<String>,
    },
    /// A track's embedding from `model` (e.g. `embeddings::CLAP_MODEL`). Kept in the in-memory
    /// block too ([`Store::embeddings`]) when it's that model's.
    #[allow(dead_code)] // for the CLAP analyser to come; tests use it
    SaveEmbedding {
        track: i64,
        model: String,
        vector: Vec<f32>,
    },
    /// The audio hash of a file, worked out in the background.
    SetContentHash {
        file: i64,
        hash: [u8; 32],
    },
    /// A track's hot cue times (pad → seconds). A pad that stays set keeps its label;
    /// a cleared pad loses it. Answered with [`StoreEvent::Cues`].
    SaveHotcues {
        track: i64,
        cues: [Option<f64>; HOTCUES],
    },
    /// A track's main cue (seconds), set by hand on a deck.
    SaveMainCue {
        track: i64,
        at: f64,
    },
    /// Name a hot cue (`None` clears the name). Does nothing to a pad that isn't set.
    /// Answered with [`StoreEvent::Cues`].
    SetHotcueLabel {
        track: i64,
        slot: u8,
        label: Option<String>,
    },
    /// Save a memory cue (or loop, with `end`), unless the same one is already saved.
    /// Answered with [`StoreEvent::Cues`].
    AddMemory {
        track: i64,
        start: f64,
        end: Option<f64>,
    },
    /// Answered with [`StoreEvent::Cues`].
    DeleteMemory {
        track: i64,
        id: i64,
    },
    /// Name a memory cue or loop (`None` clears the name). Answered with
    /// [`StoreEvent::Cues`].
    SetMemoryLabel {
        track: i64,
        id: i64,
        label: Option<String>,
    },
    /// Colour a memory cue or loop (0xRRGGBB; `None`: the default). Answered with
    /// [`StoreEvent::Cues`].
    SetMemoryColor {
        track: i64,
        id: i64,
        color: Option<u32>,
    },
    /// Make a memory loop the track's active loop (the one it had stops being), or
    /// stop it being. Answered with [`StoreEvent::Cues`].
    SetLoopActive {
        track: i64,
        id: i64,
        active: bool,
    },
    /// A new play session (one run of the app): the plays saved from now on are
    /// its. An earlier session left open (the app didn't get to end it) is closed at
    /// its last play.
    StartSession,
    /// The waveform and loudness of a file outside the library (on this computer;
    /// never a stick's), for next time.
    SaveFileCache {
        key: FileKey,
        waveform: Vec<u8>,
        level: Loudness,
    },
    /// A track counted as played (`history::PLAYED_AFTER`) on deck `deck` (0-based),
    /// playing since `started_at` (unix seconds). Starts a session if none is open.
    SavePlay {
        track: i64,
        deck: usize,
        started_at: i64,
    },
    /// That deck's play ended (it stopped, or another track went on it).
    EndPlay {
        deck: usize,
    },
    /// Answered with [`StoreEvent::Sessions`]. On the writer thread, so it sees every
    /// play saved before it.
    ListSessions,
    ListCollections,
    /// Answered with [`StoreEvent::FlowLoaded`].
    LoadFlow(i64),
    /// A folder, crate, playlist, smart playlist or Flow. Ids come from
    /// [`Store::new_collection_id`], so the caller knows them at once.
    Create {
        id: i64,
        parent: Option<i64>,
        kind: CollectionKind,
        name: String,
        /// A smart playlist's query.
        query: Option<String>,
    },
    /// A folder in one section's tree. The UI sends the undoable form,
    /// `EditCmd::Create`.
    #[allow(dead_code)]
    CreateFolder {
        id: i64,
        parent: Option<i64>,
        section: Section,
        name: String,
    },
    /// The UI sends the undoable form, `EditCmd::Rename`.
    #[allow(dead_code)]
    Rename {
        id: i64,
        name: String,
    },
    /// Move a collection into a folder (`None`: top level). The UI sends the
    /// undoable form, `EditCmd::Move`.
    #[allow(dead_code)]
    Move {
        id: i64,
        parent: Option<i64>,
    },
    /// A collection, with everything in it. The UI sends the undoable form,
    /// `EditCmd::Delete`.
    #[allow(dead_code)]
    Delete(i64),
    /// A copy beside it, named "<name> copy". The UI sends the undoable form,
    /// `EditCmd::Duplicate`.
    #[allow(dead_code)]
    Duplicate {
        from: i64,
        to: i64,
    },
    SaveFlow {
        id: i64,
        graph: FlowGraph,
    },
    /// Where a Flow's canvas is looking (its `view_state`), so it opens there again.
    SaveFlowCamera {
        id: i64,
        camera: FlowCamera,
    },
    /// Add tracks to a crate (each once), the end of a playlist, or a Flow (as
    /// new starting cards). The UI sends the undoable form, `EditCmd::AddTracks`.
    #[allow(dead_code)]
    AddTracks {
        id: i64,
        tracks: Vec<i64>,
    },
    /// Take these tracks out of a crate, playlist or Flow, wherever they are in it.
    /// The UI sends the undoable form, `EditCmd::RemoveTracks`.
    #[allow(dead_code)]
    RemoveTracks {
        id: i64,
        tracks: Vec<i64>,
    },
    /// A smart playlist's query.
    SetQuery {
        id: i64,
        query: String,
    },
    /// An edit the user asked for: made, and reported (with what it replaced) as
    /// [`StoreEvent::Edited`] for the undo history.
    Edit(EditCmd),
    /// Undo or redo: make an edit exactly as it is. Not reported as `Edited`.
    ApplyEdit(Edit),
    /// Save one path through a Flow (card ids in order) as a new playlist.
    ExportPath {
        flow: i64,
        nodes: Vec<NodeId>,
        playlist: i64,
        name: String,
    },
}

/// A bucket object's cached copy was written (`StoreEvent::Unsent`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub url: String,
    /// What was written may be written again shortly (a BPM: a grid being fixed by
    /// hand changes it over and over), so the upload waits for it to settle.
    /// Anything else goes up straight away.
    pub settling: bool,
}

/// What changed. The UI patches its copy of the library from these.
#[derive(Debug)]
pub enum StoreEvent {
    /// Every source (after any of them changes).
    Sources(Vec<Source>),
    /// Every track in the library (after a scan, or tracks merging).
    Library(Vec<LibTrack>),
    /// Tracks the library hadn't seen before (a scan or an import found them), that
    /// have no beatgrid: sent just after the [`StoreEvent::Library`] that has them.
    NewTracks(Vec<i64>),
    /// These tracks changed (analysis, a grid edit, metadata).
    TracksChanged(Vec<LibTrack>),
    /// Waveform thumbnails for the track list.
    Previews(Vec<Preview>),
    /// A track's hot cue labels, and its memory cues and loops in order through it.
    Cues {
        track: i64,
        cues: TrackCues,
    },
    /// Every collection (after any of them changes).
    Collections(Vec<Collection>),
    /// The play sessions with plays, newest first.
    Sessions(Vec<PlaySession>),
    /// The bucket objects whose cached copies have changes the bucket hasn't got yet
    /// (`all`: their URLs), whenever that changes. `written`: the one whose copy was
    /// just written, if that's why.
    Unsent {
        all: Vec<String>,
        written: Option<Written>,
    },
    /// What each metadata source says for these tracks (track → field → sources,
    /// strongest first): from [`Store::request_meta`].
    MetaSources(std::collections::HashMap<i64, std::collections::HashMap<String, Sources>>),
    /// (id, name, graph), or `None` if there's no such Flow; and where its canvas was
    /// looking, if that was saved.
    FlowLoaded(Option<(i64, String, FlowGraph)>, Option<FlowCamera>),
    /// Collections that no longer exist.
    Deleted(Vec<i64>),
    /// Two tracks turned out to be one (the same audio): `from` is gone, and
    /// everything of it is `into`'s. Sent after the [`StoreEvent::Library`] and
    /// [`StoreEvent::Collections`] that show it.
    Merged {
        from: i64,
        into: i64,
    },
    /// Bucket objects (their URLs) whose track turned out to be on this computer
    /// too: their downloaded copies aren't needed, as the local file is what's
    /// played.
    Redundant(Vec<String>),
    /// An edit was made (from [`StoreCmd::Edit`], or a hand-fixed grid): one step
    /// for the undo history.
    Edited(Edit),
    Error(StoreError),
}

/// Where the Store sends its events.
pub type EventSink = Arc<dyn Fn(StoreEvent) + Send + Sync>;

type Job = Box<dyn FnOnce(&mut Writer) + Send>;

/// Where the writing connection is.
#[derive(Clone)]
enum WriterAt {
    /// On its own thread, which takes jobs in the order they're sent.
    Thread(Sender<Job>),
    /// Here: a job runs at once on the thread that asks (and its events are sent
    /// before the call returns). For tests that step their background work.
    Inline(Arc<Mutex<Writer>>),
}

/// The handle to the writer thread, plus a read pool. Cheap to clone.
#[derive(Clone)]
pub struct Store {
    writer: WriterAt,
    pub reader: Reader,
    next_collection: Arc<AtomicI64>,
    embeddings: Arc<RwLock<Embeddings>>,
    /// The session's outside tracks (negative ids): nothing is saved for them.
    pub outside: Outside,
    /// Where answers for outside tracks go, as the writer's do.
    sink: EventSink,
}

impl Store {
    /// Open (creating and migrating if needed) and start the writer thread.
    pub fn open(path: &Path, sink: EventSink) -> Result<Store> {
        let answers = sink.clone();
        let conn = open_writer(path)?;
        let next = conn.query_row(
            "SELECT coalesce(max(id), 0) + 1 FROM collections",
            [],
            |r| r.get(0),
        )?;
        let mut writer = Writer::new(conn);
        let embeddings = writer.embeddings();
        let writer = if background::stepped() {
            WriterAt::Inline(Arc::new(Mutex::new(writer)))
        } else {
            let (tx, rx) = channel::<Job>();
            std::thread::Builder::new()
                .name("earshot-store".into())
                .spawn(move || {
                    for job in rx {
                        job(&mut writer);
                        for e in writer.take_events() {
                            sink(e);
                        }
                    }
                })
                .map_err(|e| StoreError::Io {
                    path: path.into(),
                    source: e,
                })?;
            WriterAt::Thread(tx)
        };
        Ok(Store {
            writer,
            reader: Reader::new(path),
            next_collection: Arc::new(AtomicI64::new(next)),
            embeddings,
            outside: Outside::default(),
            sink: answers,
        })
    }

    /// Every library track's `embeddings::CLAP_MODEL` embedding, in one block in memory, for
    /// sound-alike search (`core::embeddings`). Loaded when the Store opened and kept
    /// up to date by the writer; read-lock it only for a search.
    #[allow(dead_code)] // for the Vibe suggestion feature to come; tests use it
    pub fn embeddings(&self) -> &Arc<RwLock<Embeddings>> {
        &self.embeddings
    }

    /// Give the writer a job: queued for its thread, or run here and now. False if
    /// the writer's thread has stopped.
    fn run(&self, job: Job) -> bool {
        match &self.writer {
            WriterAt::Thread(tx) => tx.send(job).is_ok(),
            WriterAt::Inline(writer) => {
                let events = {
                    let mut w = writer.lock().unwrap();
                    job(&mut w);
                    w.take_events()
                };
                // (Sent with the writer free again, as from its thread.)
                for e in events {
                    (self.sink)(e);
                }
                true
            }
        }
    }

    /// Queue a command. Never blocks; errors come back as [`StoreEvent::Error`].
    pub fn send(&self, cmd: StoreCmd) {
        // An outside track's: kept in memory (its cue edits) or dropped, never saved.
        if outside::touches_outside(&cmd) {
            if let Some(e) = self.outside.apply(cmd) {
                (self.sink)(e);
            }
            return;
        }
        self.run(Box::new(move |w: &mut Writer| {
            if let Err(e) = w.apply(cmd) {
                w.emit(StoreEvent::Error(e));
            }
        }));
    }

    /// Send an event as if the Store had (an answer about an outside track).
    pub fn tell(&self, e: StoreEvent) {
        (self.sink)(e);
    }

    /// Run `f` on the writer thread and wait for its answer. For background threads
    /// only: it blocks until everything queued before it has been written.
    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Writer) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let (tx, rx) = channel();
        let sent = self.run(Box::new(move |w: &mut Writer| {
            let _ = tx.send(f(w));
        }));
        if !sent {
            return Err(StoreError::Closed);
        }
        rx.recv().map_err(|_| StoreError::Closed)?
    }

    /// Bring in what an import found (`core::external`), handing out ids for the
    /// collections it may make. Blocking: call from a background thread.
    pub fn import(&self, save: super::external::ImportSave) -> Result<super::external::Imported> {
        let n = save.nodes() as i64;
        let first = self.next_collection.fetch_add(n, Ordering::Relaxed);
        self.call(move |w| w.import_external(save, first..first + n))
    }

    /// An id for a new collection. Only the writer inserts collections,
    /// so handing ids out here can't clash, and the caller can use the id straight away.
    pub fn new_collection_id(&self) -> i64 {
        self.next_collection.fetch_add(1, Ordering::Relaxed)
    }

    /// Load a track's hot cue labels and memory cues on a reader thread and send them
    /// as an event.
    pub fn request_cues(&self, track: i64, sink: EventSink) {
        if outside::is_outside(track) {
            if let Some(cues) = self.outside.cues(track) {
                sink(StoreEvent::Cues { track, cues });
            }
            return;
        }
        let reader = self.reader.clone();
        background::spawn("earshot-read-cues", move || {
            match reader.with(|c| read::cues(c, track)) {
                Ok(cues) => sink(StoreEvent::Cues { track, cues }),
                Err(e) => sink(StoreEvent::Error(e)),
            }
        });
    }

    /// Load what each metadata source says for these tracks on a reader thread, and
    /// send it as [`StoreEvent::MetaSources`].
    pub fn request_meta(&self, ids: Vec<i64>, sink: EventSink) {
        let reader = self.reader.clone();
        background::spawn("earshot-read-meta", move || {
            match reader.with(|c| read::meta_sources(c, &ids)) {
                Ok(m) => sink(StoreEvent::MetaSources(m)),
                Err(e) => sink(StoreEvent::Error(e)),
            }
        });
    }

    /// Load waveform thumbnails on a reader thread and send them as an event.
    pub fn request_previews(&self, ids: Option<Vec<i64>>, sink: EventSink) {
        let reader = self.reader.clone();
        background::spawn("earshot-read-previews", move || {
            match reader.with(|c| read::previews(c, ids.as_deref())) {
                Ok(p) => sink(StoreEvent::Previews(p)),
                Err(e) => sink(StoreEvent::Error(e)),
            }
        });
    }
}

fn open_writer(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| StoreError::Io {
            path: dir.into(),
            source: e,
        })?;
    }
    let mut conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    migrate(&mut conn, path)?;
    write::fill_keys(&conn)?;
    Ok(conn)
}

/// Bring the database at `path` up to date: run the [`MIGRATIONS`] it hasn't had
/// (all of them for a new one), backing up an existing one first. Refuses a
/// database from before migrations, from a newer earshot, or made before
/// `000_init.sql` was last edited.
fn migrate(conn: &mut Connection, path: &Path) -> Result<()> {
    migrate_with(conn, path, MIGRATIONS)
}

fn migrate_with(conn: &mut Connection, path: &Path, migrations: &[&str]) -> Result<()> {
    let found: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let app: i64 = conn.pragma_query_value(None, "application_id", |r| r.get(0))?;
    let known = migrations.len() as i64;
    if found != 0 && app != APPLICATION_ID {
        return Err(StoreError::TooOld { found });
    }
    if found > known {
        return Err(StoreError::TooNew { found, known });
    }
    let fingerprint = init_fingerprint(migrations[0]);
    if found > 0 {
        let made: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [INIT_SETTING],
                |r| r.get(0),
            )
            .optional()?;
        if made.as_deref() != Some(&fingerprint) {
            return Err(StoreError::InitChanged);
        }
    }
    if found == known {
        return Ok(());
    }
    if found > 0 {
        backup(conn, path, found)?;
    }
    // Foreign keys off while migrating (it can't be changed inside the transaction):
    // a migration that makes a table again drops the old one, which would otherwise
    // take the rows that refer to it along (ON DELETE CASCADE). What it leaves is
    // checked before it's committed.
    let enforced: bool = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
    conn.pragma_update(None, "foreign_keys", false)?;
    let done = run_migrations(
        conn,
        &migrations[found as usize..],
        found,
        known,
        &fingerprint,
    );
    conn.pragma_update(None, "foreign_keys", enforced)?;
    done
}

/// Run `migrations` (the ones a database at version `found` hasn't had) in one
/// transaction, leaving it at version `known`.
fn run_migrations(
    conn: &mut Connection,
    migrations: &[&str],
    found: i64,
    known: i64,
    fingerprint: &str,
) -> Result<()> {
    let tx = conn.transaction().map_err(StoreError::Create)?;
    for sql in migrations {
        tx.execute_batch(sql).map_err(StoreError::Create)?;
    }
    let broken: Option<String> = tx
        .query_row(
            "SELECT \"table\" FROM pragma_foreign_key_check LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::Create)?;
    if broken.is_some() {
        return Err(StoreError::Refused(
            "a migration left rows that refer to rows that aren't there",
        ));
    }
    if found == 0 {
        tx.pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(StoreError::Create)?;
        tx.execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2)",
            [INIT_SETTING, fingerprint],
        )
        .map_err(StoreError::Create)?;
    }
    tx.pragma_update(None, "user_version", known)
        .map_err(StoreError::Create)?;
    tx.commit().map_err(StoreError::Create)
}

/// A copy of the database as it is, before migrating it: `library.db.v<n>.bak` next
/// to it (`n`: its schema version then).
fn backup(conn: &Connection, path: &Path, version: i64) -> Result<()> {
    let to = path.with_file_name(format!(
        "{}.v{version}.bak",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = std::fs::remove_file(&to);
    conn.execute("VACUUM INTO ?1", [to.to_string_lossy()])?;
    Ok(())
}

/// Read-only connections, opened as needed and kept for reuse. The mutex is only
/// held to take or return a connection, never while a query runs.
#[derive(Clone)]
pub struct Reader {
    path: PathBuf,
    pool: Arc<Mutex<Vec<Connection>>>,
}

/// Connections kept in the pool; more are opened (and closed after) when busy.
const POOL: usize = 4;

impl Reader {
    fn new(path: &Path) -> Reader {
        Reader {
            path: path.into(),
            pool: Arc::default(),
        }
    }

    pub fn with<R>(&self, f: impl FnOnce(&Connection) -> Result<R>) -> Result<R> {
        let taken = self.pool.lock().unwrap().pop();
        let conn = match taken {
            Some(c) => c,
            None => {
                let c = Connection::open_with_flags(
                    &self.path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                c.busy_timeout(std::time::Duration::from_secs(5))?;
                c
            }
        };
        let out = f(&conn);
        let mut pool = self.pool.lock().unwrap();
        if pool.len() < POOL {
            pool.push(conn);
        }
        out
    }

    pub fn track(&self, id: i64) -> Result<LibTrack> {
        self.with(|c| {
            read::tracks(c, Some(&[id]))?
                .pop()
                .ok_or(StoreError::NoTrack(id))
        })
    }

    /// Every track in the library, as `StoreEvent::Library` lists them.
    pub fn library(&self) -> Result<Vec<LibTrack>> {
        self.with(|c| read::tracks(c, None))
    }

    /// The bucket objects that are downloaded, the copy used least recently first.
    pub fn downloads(&self) -> Result<Vec<read::Download>> {
        self.with(read::downloads)
    }

    /// Every bucket object's URL.
    pub fn object_urls(&self) -> Result<Vec<String>> {
        self.with(read::object_urls)
    }

    /// Every file a track's audio is in: on this computer, and in a bucket. Also for
    /// a track removed from the library.
    pub fn track_files(&self, id: i64) -> Result<Vec<Location>> {
        self.with(|c| {
            let mut q = c.prepare_cached(
                "SELECT path FROM files WHERE track_id = ?1 AND missing_since IS NULL ORDER BY id",
            )?;
            let rows = q.query_map([id], |r| r.get::<_, Vec<u8>>(0))?;
            rows.map(|r| Ok(Location::from_bytes(r?))).collect()
        })
    }

    /// Where a track's audio is now.
    pub fn track_location(&self, id: i64) -> Result<Location> {
        self.with(|c| read::track_location(c, id))
    }

    /// One track's `track_meta` fields as each source has them: field → sources,
    /// strongest first.
    pub fn meta(&self, id: i64) -> Result<std::collections::HashMap<String, Sources>> {
        self.with(|c| {
            Ok(read::meta_sources(c, &[id])?
                .remove(&id)
                .unwrap_or_default())
        })
    }

    /// A track's local file, for what needs one (the tempo lock tool, revealing it
    /// in the file manager); an error for audio that's elsewhere.
    pub fn track_path(&self, id: i64) -> Result<PathBuf> {
        match self.track_location(id)? {
            Location::File(p) => Ok(p),
            Location::Url(u) => Err(StoreError::NotLocal(u)),
        }
    }

    /// The active grid's model and where it came from.
    pub fn grid(
        &self,
        id: i64,
    ) -> Result<Option<(earshot_engine::beatgrid::GridModel, GridSource)>> {
        self.with(|c| read::grid(c, id))
    }

    /// The active grid's row id and source, without decoding it.
    pub fn active_grid(&self, id: i64) -> Result<Option<(i64, GridSource)>> {
        self.with(|c| read::active_grid(c, id))
    }

    pub fn waveform(&self, id: i64, bins_per_s: f64) -> Result<Option<Vec<u8>>> {
        self.with(|c| read::waveform(c, id, bins_per_s))
    }

    pub fn loudness(&self, id: i64) -> Result<Option<earshot_engine::loudness::Loudness>> {
        self.with(|c| read::loudness(c, id))
    }

    /// Where analysis found the track's beats start (s): the initial cue goes on the
    /// grid line nearest it. `None` if it hasn't (or analysed it before grid 3).
    pub fn first_beat(&self, id: i64) -> Result<Option<f64>> {
        self.with(|c| read::first_beat(c, id))
    }

    /// The key analysis found for a track, if it has.
    pub fn analysed_key(&self, id: i64) -> Result<Option<crate::core::keys::Camelot>> {
        self.with(|c| read::analysed_key(c, id))
    }

    /// A track's saved hot cues, by pad.
    pub fn hotcues(&self, id: i64) -> Result<[Option<f64>; HOTCUES]> {
        self.with(|c| read::hotcues(c, id))
    }

    /// A track's saved main cue, if it has one (set by hand on a deck).
    pub fn main_cue(&self, id: i64) -> Result<Option<f64>> {
        self.with(|c| read::main_cue(c, id))
    }

    /// A file of earshot's with this audio, if there's one.
    pub fn file_with_hash(&self, hash: &crate::core::hash::Hash) -> Result<Option<PathBuf>> {
        self.with(|c| read::file_with_hash(c, hash))
    }

    /// The waveform and loudness kept for a file outside the library, as it is now.
    pub fn file_cache(&self, key: &FileKey) -> Result<Option<(Vec<u8>, Loudness)>> {
        self.with(|c| read::file_cache(c, key))
    }

    /// The track a file is, if earshot has it.
    pub fn track_at(&self, path: &Path) -> Result<Option<i64>> {
        self.with(|c| read::track_at(c, path))
    }

    /// Every cue a track has, of every kind.
    pub fn all_cues(&self, id: i64) -> Result<Vec<CueRow>> {
        self.with(|c| read::all_cues(c, id))
    }

    /// A track's saved analyser results.
    pub fn analysis_results(&self, id: i64) -> Result<Vec<ResultState>> {
        self.with(|c| read::analysis_results(c, id))
    }

    /// Tracks needing `analyser` (at `version`) run again: no result, a failed one,
    /// an older version, or other audio.
    pub fn stale_tracks(&self, analyser: &str, version: u32) -> Result<Vec<i64>> {
        self.with(|c| read::stale_tracks(c, analyser, version))
    }

    /// The analysis queue as saved, oldest first.
    pub fn queued_jobs(&self) -> Result<Vec<JobRow>> {
        self.with(read::queued_jobs)
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.with(|c| read::setting(c, key))
    }

    /// Every source (`core::sources`).
    pub fn sources(&self) -> Result<Vec<Source>> {
        self.with(read::sources)
    }

    /// Where a Flow's canvas was looking, as saved. (The app gets it with the Flow:
    /// `StoreEvent::FlowLoaded`.)
    #[cfg(test)]
    pub fn flow_camera(&self, id: i64) -> Result<Option<FlowCamera>> {
        self.with(|c| read::flow_camera(c, id))
    }

    /// Every saved play, oldest first.
    #[cfg(test)]
    pub fn plays(&self) -> Result<Vec<read::Play>> {
        self.with(read::plays)
    }

    /// This track's files whose audio hash hasn't been worked out.
    pub fn track_files_without_hash(&self, track: i64) -> Result<Vec<(i64, Location)>> {
        self.with(|c| read::track_files_without_hash(c, track))
    }

    /// Files whose audio hash hasn't been worked out: (file id, where it is).
    pub fn files_without_hash(&self) -> Result<Vec<(i64, Location)>> {
        self.with(read::files_without_hash)
    }

    /// The objects known under a bucket source's URL: URL → (size, ETag).
    pub fn objects(
        &self,
        root: &str,
    ) -> Result<std::collections::HashMap<String, (i64, Option<String>)>> {
        self.with(|c| read::objects(c, root))
    }

    /// The bucket objects whose cached copies have changes the bucket hasn't got
    /// yet: their URLs.
    pub fn unsent(&self) -> Result<Vec<String>> {
        self.with(read::unsent)
    }

    /// A bucket object as the library last saw it: its track, its ETag, its audio
    /// hash, and the changes to its cached copy not uploaded yet.
    pub fn object(&self, url: &str) -> Result<Option<ObjectRow>> {
        self.with(|c| read::object(c, url))
    }

    /// The audio hash of the file at `path` (or the object at that URL), if known.
    pub fn file_hash(&self, path: &[u8]) -> Result<Option<[u8; 32]>> {
        self.with(|c| {
            let hash: Option<Vec<u8>> = c
                .query_row(
                    "SELECT content_hash FROM files WHERE path = ?1",
                    [path],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            Ok(hash.and_then(|h| h.try_into().ok()))
        })
    }

    /// A file's (size, mtime in ns) as the library last saw it.
    pub fn file_stamp(&self, path: &std::path::Path) -> Result<Option<(i64, i64)>> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT size, mtime_ns FROM files WHERE path = ?1",
                [path_bytes(path)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })
    }

    /// Every file the library knows: path bytes → (size, mtime in ns).
    pub fn known_files(&self) -> Result<std::collections::HashMap<Vec<u8>, (i64, i64)>> {
        self.with(read::known_files)
    }

    /// Tracks whose title, artist, album, genre or comment match (FTS5 syntax).
    #[allow(dead_code)] // library management API, not wired to the UI yet (tests use it)
    pub fn search(&self, query: &str) -> Result<Vec<i64>> {
        self.with(|c| read::search(c, query))
    }

    /// A collection's tracks (a smart playlist's found by its query).
    pub fn collection_tracks(&self, id: i64) -> Result<Vec<i64>> {
        self.with(|c| read::collection_tracks(c, id))
    }

    /// Groups of tracks with the same audio, each sorted, for the Duplicates view.
    pub fn duplicates(&self) -> Result<Vec<Vec<i64>>> {
        self.with(read::duplicates)
    }
}

// ---- paths as bytes -------------------------------------------------------------------

/// A path as it is stored: the OS's bytes, so names that aren't UTF-8 survive.
pub fn path_bytes(p: &Path) -> Vec<u8> {
    earshot_engine::media::path_to_bytes(p)
}

pub fn bytes_path(b: Vec<u8>) -> PathBuf {
    earshot_engine::media::path_from_bytes(b)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests;
