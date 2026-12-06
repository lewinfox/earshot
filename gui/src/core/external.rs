//! Other DJ programs' libraries (Rekordbox, Serato, Mixxx, Rekordbox XML, USB
//! sticks): sources (`core::sources`) read through cratelib by the worker's
//! `python -m earshot_worker.libraries` (one short-lived process per read; see
//! worker/README.md, "Other libraries"), and importing from them.
//!
//! Importing (a playlist, crate, folder, track or the whole library) brings in
//! tracks whose files are on this machine (as tracks, linked to the source in
//! `track_sources`),
//! and the playlists and crates, in a folder named after the library. Importing
//! again updates what an earlier import made (`collections.external`) instead of
//! making copies. What else comes is [`ImportOptions`]:
//! - Metadata, as `track_meta` source `source:<id>`. It fills fields earshot has no value
//!   for; with `overwrite`, it replaces earshot's (the user's edits included).
//! - The beat grid, as a new grid (source `import`) made the active one.
//! - Hot cues, into empty pads (`overwrite`: over set ones too).
//! - Memory cues and loops (Rekordbox's), unless the same one is already there.
//!
//! The worker hands cues and grids over on our own decoder's timeline (it applies
//! cratelib's decoder offsets: an MP3 starts earlier for us than for Rekordbox).

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use earshot_engine::beatgrid::{Beatgrid, Constant, GridModel};
use serde::Deserialize;

use super::collections::Section;
use super::command::Command;
use super::drives::{Copied, Drive};
use super::sources::{NewSource, PathRules, Source, SourceConfig, SourceId, SourceKind};
use super::store::ScannedFile;
use super::track::TrackId;
use super::worker_env::WorkerEnv;

/// A library the worker found: what it is and where, before it's a source.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Found {
    /// cratelib's `Format`: rekordbox_db, rekordbox_xml, rekordbox_usb, serato, mixxx.
    pub format: String,
    /// Its file or folder.
    pub path: String,
    /// Serato only: the drive its paths are relative to.
    pub volume_root: Option<String>,
    /// For showing: "Rekordbox", "Rekordbox USB (STICK)" …
    pub name: String,
}

impl Found {
    pub fn kind(&self) -> Option<SourceKind> {
        let kind = SourceKind::parse(&self.format).filter(|k| k.is_library())?;
        // Serato relative to a drive that isn't the computer's own (`/`, `C:/`): a stick.
        let computer = |v: &str| v == "/" || (v.len() <= 3 && v.as_bytes().get(1) == Some(&b':'));
        match self.volume_root.as_deref() {
            Some(v) if kind == SourceKind::Serato && !computer(v) => Some(SourceKind::SeratoUsb),
            _ => Some(kind),
        }
    }

    /// The source it makes (`None`: a format earshot doesn't know).
    pub fn to_source(&self) -> Option<NewSource> {
        Some(NewSource {
            kind: self.kind()?,
            name: self.name.clone(),
            location: Some(PathBuf::from(&self.path)),
            config: SourceConfig {
                volume_root: self.volume_root.clone(),
                ..SourceConfig::default()
            },
        })
    }
}

/// A track as the other program has it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ExtTrack {
    /// Its id in that library.
    pub id: String,
    /// The path as the program stores it (maybe a Windows one).
    pub location: String,
    /// The file on this machine, if it was found.
    pub file: Option<PathBuf>,
    /// A streaming service's track (SoundCloud, Spotify...): there's no file to
    /// find, only the service's.
    #[serde(default)]
    pub stream: bool,
    /// The track's id on each service it's on, by service: `{"soundcloud":
    /// "1112985322"}`. A streaming track's own, and a downloaded copy's.
    #[serde(default)]
    pub stream_ids: BTreeMap<String, String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub comment: String,
    pub bpm: Option<f64>,
    /// Musical notation ("Am", "F#").
    pub key: Option<String>,
    /// 0-5 stars; 0 is none.
    pub rating: u8,
    /// 0xRRGGBB.
    pub colour: Option<u32>,
    pub duration_s: Option<f64>,
    /// Only when read for importing them ([`read`] with `cues`).
    #[serde(default)]
    pub cues: Vec<ExtCue>,
    /// Tempo markers, in order. Only when read with `cues`.
    #[serde(default)]
    pub grid: Vec<Marker>,
}

/// A cue point or loop, in seconds of our own decode.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ExtCue {
    /// cratelib's `CueRole`: cue, loop, main, intro, outro, fade_in, fade_out.
    pub role: String,
    pub start_s: f64,
    pub end_s: Option<f64>,
    /// The hot cue pad (0 = A); `None`: a memory cue or loop.
    pub slot: Option<u8>,
    pub name: String,
    /// 0xRRGGBB.
    pub colour: Option<u32>,
}

/// A beat from which `bpm` holds until the next marker. `beat` is its place in
/// the bar (1 = the downbeat); bars are 4/4.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, serde::Serialize)]
pub struct Marker {
    pub start_s: f64,
    pub bpm: f64,
    pub beat: u8,
}

/// A grid from tempo markers, over `0..=duration` seconds: one marker is a steady
/// grid; several give every beat (each marker's tempo up to the next). `None` if
/// there aren't two beats.
pub fn grid_of(markers: &[Marker], duration: f64) -> Option<Beatgrid> {
    let pos = |beat: u8, k: usize| ((beat.clamp(1, 4) as usize - 1 + k) % 4) as u8 + 1;
    match markers {
        [] => None,
        [m] => Beatgrid::from_model(
            GridModel::Constant(Constant {
                bpm: m.bpm,
                anchor: m.start_s,
                anchor_pos: m.beat.clamp(1, 4),
                meter: 4,
            }),
            duration,
        )
        .ok(),
        _ => {
            let (mut times, mut positions) = (vec![], vec![]);
            for (i, m) in markers.iter().enumerate() {
                let end = markers.get(i + 1).map_or(duration, |n| n.start_s);
                let period = 60.0 / m.bpm;
                let mut k = 0;
                // Stop short of the next marker: it's a beat of its own.
                while m.start_s + k as f64 * period < end - period / 4.0 {
                    times.push(m.start_s + k as f64 * period);
                    positions.push(pos(m.beat, k));
                    k += 1;
                }
            }
            Beatgrid::new(times, positions).ok()
        }
    }
}

/// A streaming service's track (rekordbox keeps SoundCloud's and Spotify's): no
/// file, only the service's id for it. earshot can't play one; it can only show it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Stream {
    /// "soundcloud", "spotify", ...: as the library names it.
    pub service: String,
    pub id: String,
}

impl Stream {
    /// The service's name, for showing.
    pub fn name(&self) -> &str {
        match self.service.as_str() {
            "soundcloud" => "SoundCloud",
            "spotify" => "Spotify",
            "beatport" => "Beatport",
            "tidal" => "TIDAL",
            other => other,
        }
    }

    /// A page in the browser that plays it, from its id alone: SoundCloud's embed
    /// player (its own page has a link to the track's). `None` for a service
    /// without one.
    pub fn web_url(&self) -> Option<String> {
        match self.service.as_str() {
            "soundcloud" if self.id.bytes().all(|b| b.is_ascii_digit()) => Some(format!(
                "https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/{}",
                self.id
            )),
            _ => None,
        }
    }
}

impl ExtTrack {
    /// It's a streaming service's track: the service, and its id there (the one
    /// its location gives: `soundcloud:tracks:1112985322`).
    pub fn own_stream(&self) -> Option<Stream> {
        if !self.stream {
            return None;
        }
        let service = self.location.split(':').next()?.to_lowercase();
        let id = self.stream_ids.get(&service)?.clone();
        Some(Stream { service, id })
    }

    /// It should be a file on this machine, but isn't: not found where the library
    /// says (a streaming track has no file to find).
    pub fn lost(&self) -> bool {
        self.file.is_none() && !self.stream
    }

    /// What it would put in `track_meta`, by field (empty values left out).
    pub fn meta(&self) -> Vec<(&'static str, String)> {
        let bpm = self.bpm.map(|b| format!("{b}"));
        [
            ("title", Some(&self.title)),
            ("artist", Some(&self.artist)),
            ("album", Some(&self.album)),
            ("genre", Some(&self.genre)),
            ("comment", Some(&self.comment)),
            ("bpm", bpm.as_ref()),
            ("key", self.key.as_ref()),
        ]
        .into_iter()
        .filter_map(|(f, v)| v.filter(|v| !v.trim().is_empty()).map(|v| (f, v.clone())))
        .collect()
    }

    /// For showing: "Artist - Title", or the file name.
    pub fn display(&self) -> String {
        match (self.artist.is_empty(), self.title.is_empty()) {
            (false, false) => format!("{} - {}", self.artist, self.title),
            (_, false) => self.title.clone(),
            _ => self
                .location
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&self.location)
                .to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Folder,
    /// Ordered, and a track may repeat.
    Playlist,
    /// Mixxx's and Serato's crates: a set.
    Crate,
}

impl NodeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            NodeKind::Folder => "folder",
            NodeKind::Playlist => "playlist",
            NodeKind::Crate => "crate",
        }
    }
}

/// A folder, playlist or crate.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Node {
    pub name: String,
    pub kind: NodeKind,
    /// A folder's.
    #[serde(default)]
    pub children: Vec<Node>,
    /// A playlist's or crate's, by [`ExtTrack::id`], in order.
    #[serde(default)]
    pub tracks: Vec<String>,
}

/// Where a node is in [`ExtLibrary::playlists`]: the index at each level.
pub type NodePath = Vec<usize>;

/// A whole library, as read.
#[derive(Debug, Deserialize)]
pub struct ExtLibrary {
    /// cratelib's description of where it came from.
    #[allow(dead_code)] // for the log
    pub source: String,
    pub tracks: Vec<ExtTrack>,
    pub playlists: Vec<Node>,
    pub warnings: Vec<String>,
    /// The path rules that found its files (those given, and any new ones).
    #[serde(default)]
    pub paths: PathRules,
    /// [`ExtTrack::id`] → index in `tracks`.
    #[serde(skip)]
    by_id: HashMap<String, usize>,
}

impl ExtLibrary {
    /// A library as if read (for tests).
    #[cfg(test)]
    pub fn for_test(tracks: Vec<ExtTrack>, playlists: Vec<Node>) -> ExtLibrary {
        ExtLibrary {
            source: "test".into(),
            tracks,
            playlists,
            warnings: vec![],
            paths: PathRules::new(),
            by_id: HashMap::new(),
        }
        .index()
    }

    fn index(mut self) -> ExtLibrary {
        self.by_id = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id.clone(), i))
            .collect();
        self
    }

    pub fn track(&self, id: &str) -> Option<&ExtTrack> {
        self.by_id.get(id).map(|&i| &self.tracks[i])
    }

    pub fn node(&self, path: &[usize]) -> Option<&Node> {
        let (first, rest) = path.split_first()?;
        let mut n = self.playlists.get(*first)?;
        for &i in rest {
            n = n.children.get(i)?;
        }
        Some(n)
    }

    /// The tracks a node holds (everything inside a folder), each once, in order;
    /// `None`: the whole library.
    pub fn tracks_in(&self, path: Option<&[usize]>) -> Vec<&ExtTrack> {
        let Some(path) = path else {
            return self.tracks.iter().collect();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        let mut stack: Vec<&Node> = self.node(path).into_iter().collect();
        while let Some(n) = stack.pop() {
            stack.extend(n.children.iter().rev());
            for id in &n.tracks {
                if seen.insert(id.as_str())
                    && let Some(t) = self.track(id)
                {
                    out.push(t);
                }
            }
        }
        out
    }
}

/// The last line from `earshot_worker.libraries find` or `read`.
#[derive(Deserialize)]
struct Line {
    libraries: Option<Vec<Found>>,
    library: Option<ExtLibrary>,
}

/// Run `python -m earshot_worker.libraries <args>` and return its last line.
/// `progress` gets each progress message on the way.
fn run(args: Vec<OsString>, progress: impl FnMut(String)) -> Result<Line, String> {
    run_with(args, None, progress)
}

/// [`run`], with `input` on the worker's stdin (`write`'s spec).
pub(super) fn run_with<T: serde::de::DeserializeOwned>(
    args: Vec<OsString>,
    input: Option<String>,
    mut progress: impl FnMut(String),
) -> Result<T, String> {
    let env = WorkerEnv::find();
    if let Some(why) = env.problem() {
        return Err(why);
    }
    let python = &env.python;
    let mut child = super::process::background(python)
        .args(["-m", "earshot_worker.libraries"])
        .args(&args)
        .current_dir(&env.dir)
        .envs(env.envs.iter().map(|(k, v)| (k, v)))
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("starting {}: {e}", python.display()))?;
    // On a thread of its own, so a big spec can't fill the pipe while we wait.
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let stdout = child.stdout.take().expect("piped stdout");
    let mut last = None;
    for line in BufReader::new(stdout).lines() {
        let line = line.map_err(|e| format!("reading from the worker: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: serde_json::Value = serde_json::from_str(&line)
            .map_err(|e| format!("the worker sent something unreadable: {e}"))?;
        match msg.get("progress").and_then(|p| p.as_str()) {
            Some(p) => progress(p.to_owned()),
            None => last = Some(msg),
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let Some(last) = last else {
        return Err(format!("the library reader stopped ({status})"));
    };
    if let Some(e) = last.get("error").and_then(|e| e.as_str()) {
        return Err(e.to_owned());
    }
    serde_json::from_value(last).map_err(|e| format!("the worker sent something unreadable: {e}"))
}

/// The libraries in each program's usual place on this computer (`at: None`), or
/// in a file, folder or drive. Blocking: call from a background thread.
pub fn find(at: Option<&Path>) -> Result<Vec<Found>, String> {
    let mut args: Vec<OsString> = vec!["find".into()];
    args.extend(at.map(|p| p.as_os_str().to_owned()));
    run(args, |_| {})?
        .libraries
        .ok_or_else(|| "the worker sent no libraries".into())
}

/// Read a whole library. `roots` (earshot's music folders) and the folders picked
/// for the source are where to look for files the program stores under other paths
/// (it runs under Wine, or the library came from another computer), starting from
/// the source's path rules as found last time; never above them. `cues`: with
/// every track's cues and grid, which is slower (Serato keeps them in the audio
/// files, Rekordbox its grids in analysis files). Blocking: call from a background
/// thread.
pub fn read(
    source: &Source,
    roots: &[PathBuf],
    cues: bool,
    progress: impl FnMut(String),
) -> Result<ExtLibrary, String> {
    let Some(location) = &source.location else {
        return Err(format!("{}: where it is isn't set", source.name));
    };
    let paths = &source.config.paths;
    let mut args: Vec<OsString> = vec![
        "read".into(),
        source.kind.format().into(),
        location.as_os_str().to_owned(),
    ];
    if let Some(v) = &source.config.volume_root {
        args.extend(["--volume-root".into(), v.into()]);
    }
    for r in source.search_roots(roots) {
        args.extend(["--root".into(), r.into_os_string()]);
    }
    if cues {
        args.push("--cues".into());
    }
    if !paths.is_empty() {
        let rules = serde_json::to_string(paths).expect("rules serialise");
        args.extend(["--paths".into(), rules.into()]);
    }
    run(args, progress)?
        .library
        .map(ExtLibrary::index)
        .ok_or_else(|| "the worker sent no library".into())
}

// ---- importing ------------------------------------------------------------------------

/// What an import brings besides the tracks and playlists (chosen in the import
/// dialog).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportOptions {
    pub grid: bool,
    pub hot_cues: bool,
    /// Rekordbox only (`SourceKind::has_memory_cues`).
    pub memory_cues: bool,
    /// Imported metadata and hot cues replace what earshot has, instead of only
    /// filling gaps.
    pub overwrite: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        ImportOptions {
            grid: true,
            hot_cues: true,
            memory_cues: true,
            overwrite: false,
        }
    }
}

impl ImportOptions {
    /// The library has to be read again, with its cues and grids.
    pub fn needs_cues(&self) -> bool {
        self.grid || self.hot_cues || self.memory_cues
    }
}

/// What to import from a library.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Library,
    /// A folder (everything in it), playlist or crate.
    Node(NodePath),
    /// Some tracks, by [`ExtTrack::id`] (no playlist comes with them).
    Tracks(Vec<String>),
}

/// A track to bring in: its file is on this machine.
#[derive(Debug, Clone)]
pub struct ImportTrack {
    pub external_id: String,
    pub file: PathBuf,
    pub meta: Vec<(&'static str, String)>,
    /// 1-5 stars.
    pub rating: Option<u8>,
    pub colour: Option<u32>,
    /// Empty unless the options ask for the grid.
    pub grid: Vec<Marker>,
    /// Hot cues (points, by pad), if asked for.
    pub hot_cues: Vec<ExtCue>,
    /// Memory cues and loops, if asked for.
    pub memory_cues: Vec<ExtCue>,
}

/// A folder, playlist or crate to make (or update), in one section's tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportNode {
    pub name: String,
    pub kind: NodeKind,
    /// Who it is across imports: its section and the names down to it
    /// ([`external_key`]).
    pub external: String,
    pub children: Vec<ImportNode>,
    /// External track ids, in order.
    pub tracks: Vec<String>,
}

/// Everything one import writes, in one transaction (`Writer::import_external`).
#[derive(Debug)]
pub struct ImportSave {
    /// The source it's from.
    pub source: SourceId,
    pub options: ImportOptions,
    /// Files new to earshot, or changed since it last looked, with their tags.
    pub files: Vec<ScannedFile>,
    pub tracks: Vec<ImportTrack>,
    /// Top-level folders, one per section used: [`Section::Playlists`] and
    /// [`Section::Crates`].
    pub roots: Vec<(Section, ImportNode)>,
}

impl ImportSave {
    /// How many collections it could make, so ids can be handed out first.
    pub fn nodes(&self) -> usize {
        fn count(n: &ImportNode) -> usize {
            1 + n.children.iter().map(count).sum::<usize>()
        }
        self.roots.iter().map(|(_, n)| count(n)).sum()
    }
}

/// The tracks an import leaves out, as [`plan`] finds them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Left {
    /// Their files aren't on this machine.
    pub missing: usize,
    /// Streaming services' tracks: no file to import.
    pub streams: usize,
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Imported {
    /// Tracks brought in (new to earshot, or linked again).
    pub tracks: usize,
    /// Tracks left out: their files aren't on this machine.
    pub missing: usize,
    /// Tracks left out: streaming services' tracks, which have no file.
    pub streams: usize,
    /// Playlists and crates made or updated.
    pub collections: usize,
    /// Grids made active.
    pub grids: usize,
    /// Hot cues and memory cues saved.
    pub cues: usize,
    /// Where the import's playlists went: the collection it made for what was
    /// imported (a playlist, crate or folder), and its section. `None`: only tracks.
    pub shown_in: Option<(i64, Section)>,
    /// Files copied off a stick first (importing from one).
    pub copied: Option<super::drives::Copied>,
}

/// A collection's `external`: the source, its section, the names down to it and its
/// kind (a folder and a playlist may share a name), joined by a character no name
/// has.
pub fn external_key(source: SourceId, section: Section, names: &[&str], kind: NodeKind) -> String {
    let mut k = format!("{source}\u{1f}{}", section.as_str());
    for n in names {
        k.push('\u{1f}');
        k.push_str(n);
    }
    k.push('\u{1f}');
    k.push_str(kind.as_str());
    k
}

/// What importing `target` brings in, except the files' tags (read later, off
/// this thread); and how many of its tracks are left out (no file here). A crate
/// inside a playlist folder becomes a playlist, and the other way round: a folder
/// only holds its own section's things. Folders above a node come too, so
/// importing more of the library later puts things beside it.
pub fn plan(
    source: &Source,
    lib: &ExtLibrary,
    target: &Target,
    options: ImportOptions,
) -> (ImportSave, Left) {
    let library = source.id;
    let tracks_in = match target {
        Target::Library => lib.tracks_in(None),
        Target::Node(path) => lib.tracks_in(Some(path)),
        Target::Tracks(ids) => ids.iter().filter_map(|id| lib.track(id)).collect(),
    };
    let left = Left {
        missing: tracks_in.iter().filter(|t| t.lost()).count(),
        streams: tracks_in.iter().filter(|t| t.stream).count(),
    };
    let memory = options.memory_cues && source.kind.has_memory_cues();
    let tracks = tracks_in
        .iter()
        .filter_map(|t| {
            Some(ImportTrack {
                external_id: t.id.clone(),
                file: t.file.clone()?,
                meta: t.meta(),
                rating: (1..=5).contains(&t.rating).then_some(t.rating),
                colour: t.colour,
                grid: if options.grid { t.grid.clone() } else { vec![] },
                hot_cues: t
                    .cues
                    .iter()
                    .filter(|c| options.hot_cues && c.role == "cue" && c.slot.is_some())
                    .cloned()
                    .collect(),
                memory_cues: t
                    .cues
                    .iter()
                    .filter(|c| {
                        memory && matches!(c.role.as_str(), "cue" | "loop") && c.slot.is_none()
                    })
                    .cloned()
                    .collect(),
            })
        })
        .collect();

    // The nodes to bring: the whole tree, or the chosen one with its folders.
    let chosen: Vec<Node> = match target {
        Target::Library => lib.playlists.clone(),
        Target::Tracks(_) => vec![],
        Target::Node(path) => {
            let mut wrapped = lib.node(path).cloned();
            for depth in (1..path.len()).rev() {
                let folder = lib.node(&path[..depth]).expect("a folder above");
                wrapped = wrapped.map(|n| Node {
                    name: folder.name.clone(),
                    kind: NodeKind::Folder,
                    children: vec![n],
                    tracks: vec![],
                });
            }
            wrapped.into_iter().collect()
        }
    };
    let mut roots = vec![];
    for section in [Section::Playlists, Section::Crates] {
        let children: Vec<ImportNode> = chosen
            .iter()
            .filter(|n| node_section(n) == section)
            .map(|n| import_node(library, section, n, &mut vec![]))
            .collect();
        if !children.is_empty() {
            let root = ImportNode {
                name: source.name.clone(),
                kind: NodeKind::Folder,
                external: external_key(library, section, &[], NodeKind::Folder),
                children,
                tracks: vec![],
            };
            roots.push((section, root));
        }
    }
    let save = ImportSave {
        source: library,
        options,
        files: vec![],
        tracks,
        roots,
    };
    (save, left)
}

/// Crates go in Crates; playlists, and folders with any playlist in them, in
/// Playlists.
fn node_section(n: &Node) -> Section {
    fn has_playlist(n: &Node) -> bool {
        n.kind == NodeKind::Playlist || n.children.iter().any(has_playlist)
    }
    match n.kind {
        NodeKind::Crate => Section::Crates,
        NodeKind::Playlist => Section::Playlists,
        NodeKind::Folder if has_playlist(n) || n.children.is_empty() => Section::Playlists,
        NodeKind::Folder => Section::Crates,
    }
}

fn import_node<'a>(
    library: SourceId,
    section: Section,
    n: &'a Node,
    names: &mut Vec<&'a str>,
) -> ImportNode {
    names.push(&n.name);
    let kind = match (n.kind, section) {
        (NodeKind::Folder, _) => NodeKind::Folder,
        (_, Section::Crates) => NodeKind::Crate,
        _ => NodeKind::Playlist,
    };
    let out = ImportNode {
        name: n.name.clone(),
        kind,
        external: external_key(library, section, names, kind),
        children: n
            .children
            .iter()
            .map(|c| import_node(library, section, c, names))
            .collect(),
        tracks: n.tracks.clone(),
    };
    names.pop();
    out
}

/// What the UI asks for. Run by the UI (`EarshotApp::external_cmd`), which keeps
/// the results in the library pane.
#[derive(Debug, Clone)]
pub enum ExternalCmd {
    /// Look for libraries in each program's usual place (those found become sources).
    Find,
    /// Ask for a library file, folder or drive to look in (a picker).
    Pick,
    /// Look for libraries in this file, folder or drive (Add…); they become sources.
    Detect(PathBuf),
    /// Ask where this program's library is (a picker), and keep it.
    SetLocation {
        kind: SourceKind,
    },
    /// Look for this program's library here.
    Locate {
        kind: SourceKind,
        at: PathBuf,
    },
    Read(Source),
    /// Ask for a folder to look for a library's missing files in (a picker).
    PickFolder(Source),
    /// Look for a library's files in this folder too, from now on, and read it again.
    AddFolder {
        source: SourceId,
        folder: PathBuf,
    },
    /// Open the import window for these outside tracks (`core::outside`).
    AskImport(Vec<TrackId>),
    /// Import these tracks (some are another library's), asking first unless told
    /// not to, then carry out `then` with them as earshot's.
    ImportThen {
        tracks: Vec<TrackId>,
        then: Box<Command>,
    },
    /// Asked and answered: import, then `then`. `remember`: don't ask again.
    ImportNow {
        tracks: Vec<TrackId>,
        then: Box<Command>,
        remember: bool,
    },
    /// Bring this in. `read`: the library as already read, if it was (it's read
    /// again when the options need cues and grids). `copy_to`: a music folder to
    /// copy the files into first (a stick's, which won't stay plugged in).
    Import {
        source: Source,
        target: Target,
        options: ImportOptions,
        read: Option<Arc<ExtLibrary>>,
        copy_to: Option<PathBuf>,
    },
    /// Copy these files and folders off a stick into a music folder (then scan it).
    CopyIn {
        files: Vec<PathBuf>,
        drive: Drive,
        to: PathBuf,
    },
    /// Unmount a stick, so it can be pulled out.
    Eject(Drive),
    /// Erase a stick and make it one FAT32 partition called `label`
    /// (`drives::format`); `then`, an export to write to it once it's mounted again.
    Format {
        drive: Drive,
        label: String,
        then: Option<Box<super::export::Export>>,
    },
}

/// What came of an [`ExternalCmd`].
#[derive(Debug)]
pub enum ExternalEvent {
    /// The libraries found in the usual places, or (`at`) in a file or folder.
    Found {
        at: Option<PathBuf>,
        result: Result<Vec<Found>, String>,
    },
    /// Where the user says a program's library is: found there, or not.
    Located {
        result: Result<Found, String>,
    },
    /// What a read is doing ("Reading Mixxx tracks 120/900").
    Progress {
        source: SourceId,
        message: String,
    },
    Read {
        source: SourceId,
        result: Result<Arc<ExtLibrary>, String>,
    },
    Imported {
        source: SourceId,
        result: Result<Imported, String>,
    },
    /// Tracks of this library were imported: list it again (they're earshot's now).
    Relist(SourceId),
    /// What copying files off a stick is doing.
    CopyProgress(String),
    Copied(Result<Copied, String>),
    /// A stick was ejected (it disappears from the drives), or couldn't be.
    Ejected {
        drive: PathBuf,
        result: Result<(), String>,
    },
    /// A stick was formatted (`result`: where it's mounted now), or wasn't. The app
    /// starts the export that was to follow (`then`) before the stick view hears.
    Formatted {
        drive: PathBuf,
        result: Result<PathBuf, String>,
        then: Option<Box<super::export::Export>>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Track `id`, as its program writes its location; its file (`file`, made up) in
    /// the folder `m`.
    fn track(id: &str, file: Option<&str>) -> ExtTrack {
        ExtTrack {
            id: id.into(),
            location: format!("C:/Music/{id}.mp3"),
            file: file.map(|f| Path::new("m").join(f)),
            stream: false,
            stream_ids: BTreeMap::new(),
            title: format!("T{id}"),
            artist: String::new(),
            album: String::new(),
            genre: String::new(),
            comment: " ".into(),
            bpm: Some(124.0),
            key: Some("Am".into()),
            rating: 0,
            colour: None,
            duration_s: None,
            cues: vec![
                cue("cue", 1.0, Some(0)),
                cue("cue", 2.0, None),
                cue("loop", 3.0, Some(1)),
                cue("main", 0.5, None),
            ],
            grid: vec![Marker {
                start_s: 0.1,
                bpm: 124.0,
                beat: 1,
            }],
        }
    }

    fn cue(role: &str, start_s: f64, slot: Option<u8>) -> ExtCue {
        ExtCue {
            role: role.into(),
            start_s,
            end_s: None,
            slot,
            name: String::new(),
            colour: None,
        }
    }

    fn leaf(name: &str, kind: NodeKind, tracks: &[&str]) -> Node {
        Node {
            name: name.into(),
            kind,
            children: vec![],
            tracks: tracks.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn library() -> ExtLibrary {
        ExtLibrary {
            source: "test".into(),
            tracks: vec![
                track("1", Some("1.mp3")),
                track("2", None),
                track("3", Some("3.mp3")),
            ],
            playlists: vec![
                Node {
                    name: "Sets".into(),
                    kind: NodeKind::Folder,
                    children: vec![
                        leaf("Friday", NodeKind::Playlist, &["3", "1", "3"]),
                        leaf("Saturday", NodeKind::Playlist, &["2"]),
                    ],
                    tracks: vec![],
                },
                leaf("Digging", NodeKind::Crate, &["1"]),
            ],
            warnings: vec![],
            paths: PathRules::new(),
            by_id: HashMap::new(),
        }
        .index()
    }

    fn source() -> Source {
        Source {
            id: 7,
            kind: SourceKind::RekordboxXml,
            name: "Rekordbox XML (rb.xml)".into(),
            location: Some(Path::new("x").join("rb.xml")),
            config: SourceConfig::default(),
            enabled: true,
        }
    }

    #[test]
    fn parses_what_the_worker_sends() {
        let line = r#"{"library": {"source": "s", "warnings": [],
            "tracks": [{"id": "rb:1", "location": "C:/a.mp3", "file": "a.mp3", "title": "A",
              "artist": "X", "album": "", "genre": "", "comment": "", "bpm": 124.0, "key": "Am",
              "rating": 3, "colour": 16711680, "duration_s": null}],
            "playlists": [{"name": "Sets", "kind": "folder", "children": [
              {"name": "Friday", "kind": "playlist", "tracks": ["rb:1"]}]},
              {"name": "C", "kind": "crate", "tracks": []}]}}"#;
        let l: Line = serde_json::from_str(line).unwrap();
        let lib = l.library.unwrap().index();
        assert_eq!(lib.track("rb:1").unwrap().colour, Some(0xFF0000));
        assert_eq!(lib.node(&[0, 0]).unwrap().name, "Friday");
        assert_eq!(lib.node(&[1]).unwrap().kind, NodeKind::Crate);
        assert!(lib.node(&[0, 1]).is_none());
        let found: Line = serde_json::from_str(
            r#"{"libraries": [{"format": "serato", "path": "_Serato_", "volume_root": "C:/", "name": "Serato"}]}"#,
        )
        .unwrap();
        let s = found.libraries.unwrap()[0].to_source().unwrap();
        assert_eq!(
            (s.kind, s.config.volume_root.as_deref()),
            (SourceKind::Serato, Some("C:/"))
        );
    }

    #[test]
    fn a_folders_tracks_are_everything_in_it_once() {
        let lib = library();
        let ids = |p: Option<&[usize]>| -> Vec<String> {
            lib.tracks_in(p).iter().map(|t| t.id.clone()).collect()
        };
        assert_eq!(ids(Some(&[0])), ["3", "1", "2"]);
        assert_eq!(ids(Some(&[0, 0])), ["3", "1"]);
        assert_eq!(ids(None), ["1", "2", "3"]);
    }

    #[test]
    fn meta_leaves_out_empty_fields() {
        let m = track("1", None).meta();
        assert_eq!(
            m,
            [
                ("title", "T1".to_string()),
                ("bpm", "124".into()),
                ("key", "Am".into())
            ]
        );
    }

    /// A SoundCloud track opens in SoundCloud's embed player, built from its id;
    /// other services have no page to open (yet).
    #[test]
    fn a_soundcloud_track_has_a_page_to_open() {
        let s = |service: &str, id: &str| Stream {
            service: service.into(),
            id: id.into(),
        };
        assert_eq!(
            s("soundcloud", "1112985322").web_url().as_deref(),
            Some(
                "https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/1112985322"
            )
        );
        assert_eq!(s("soundcloud", "12&x=1").web_url(), None, "only an id");
        assert_eq!(s("spotify", "1jRIILpPBwSVssnrXGV5hS").web_url(), None);
        assert_eq!(s("spotify", "x").name(), "Spotify");
    }

    /// A streaming service's track has no file: it's left out of an import as one,
    /// not as a file that wasn't found, and it was sent as one.
    #[test]
    fn a_streaming_track_is_left_out_but_not_lost() {
        let json = r#"{"id":"rbdb:9","location":"soundcloud:tracks:1112985322","file":null,
            "stream":true,"stream_ids":{"soundcloud":"1112985322"},"title":"Streamed",
            "artist":"","album":"","genre":"","comment":"","bpm":null,"key":null,
            "rating":0,"colour":null,"duration_s":210}"#;
        let stream: ExtTrack = serde_json::from_str(json).unwrap();
        assert!(stream.stream && !stream.lost());
        assert_eq!(stream.stream_ids["soundcloud"], "1112985322");
        assert!(track("2", None).lost() && !track("1", Some("1.mp3")).lost());
        let mut lib = library();
        lib.tracks.push(stream);
        let lib = lib.index();
        let (save, left) = plan(&source(), &lib, &Target::Library, ImportOptions::default());
        assert_eq!(
            left,
            Left {
                missing: 1,
                streams: 1
            }
        );
        assert_eq!(save.tracks.len(), 2);
    }

    #[test]
    fn importing_everything_splits_playlists_and_crates() {
        let (save, left) = plan(
            &source(),
            &library(),
            &Target::Library,
            ImportOptions::default(),
        );
        assert_eq!(left.missing, 1, "track 2 has no file here");
        let ids: Vec<_> = save.tracks.iter().map(|t| t.external_id.as_str()).collect();
        assert_eq!(ids, ["1", "3"]);
        assert_eq!(save.roots.len(), 2);
        let (s, playlists) = &save.roots[0];
        assert_eq!(*s, Section::Playlists);
        assert_eq!(playlists.name, "Rekordbox XML (rb.xml)");
        assert_eq!(playlists.children[0].children[0].tracks, ["3", "1", "3"]);
        assert_eq!(
            playlists.children[0].children[0].external,
            external_key(
                7,
                Section::Playlists,
                &["Sets", "Friday"],
                NodeKind::Playlist
            )
        );
        let (s, crates) = &save.roots[1];
        assert_eq!(*s, Section::Crates);
        assert_eq!(crates.children[0].kind, NodeKind::Crate);
        assert_eq!(save.nodes(), 6);
        // Rekordbox XML: everything the options ask for.
        let t = &save.tracks[0];
        assert_eq!(t.grid.len(), 1);
        assert_eq!(t.hot_cues.len(), 1, "a hot loop isn't a hot cue");
        assert_eq!(t.memory_cues.len(), 1, "the main cue isn't a memory cue");
    }

    #[test]
    fn options_and_formats_choose_what_comes() {
        let none = ImportOptions {
            grid: false,
            hot_cues: false,
            memory_cues: false,
            overwrite: false,
        };
        assert!(!none.needs_cues());
        let (save, _) = plan(&source(), &library(), &Target::Library, none);
        let t = &save.tracks[0];
        assert!(t.grid.is_empty() && t.hot_cues.is_empty() && t.memory_cues.is_empty());
        // Mixxx has no memory cues to bring.
        let mixxx = Source {
            kind: SourceKind::Mixxx,
            ..source()
        };
        let (save, _) = plan(
            &mixxx,
            &library(),
            &Target::Library,
            ImportOptions::default(),
        );
        assert!(save.tracks[0].memory_cues.is_empty());
        assert_eq!(save.tracks[0].hot_cues.len(), 1);
    }

    #[test]
    fn one_marker_is_a_steady_grid() {
        let m = |start_s, bpm, beat| Marker { start_s, bpm, beat };
        let g = grid_of(&[m(0.25, 120.0, 3)], 10.0).unwrap();
        let c = g.as_constant().unwrap();
        assert_eq!(
            (c.bpm, c.anchor, c.anchor_pos, c.meter),
            (120.0, 0.25, 3, 4)
        );
        assert!(grid_of(&[], 10.0).is_none());
    }

    #[test]
    fn several_markers_give_every_beat() {
        let m = |start_s, bpm, beat| Marker { start_s, bpm, beat };
        // 2 beats at 120 (0.5 s apart), then 60 bpm from 1.0 s to the end at 3.0 s.
        let g = grid_of(&[m(0.0, 120.0, 1), m(1.0, 60.0, 3)], 3.0).unwrap();
        assert_eq!(g.times(), [0.0, 0.5, 1.0, 2.0]);
        assert_eq!(g.positions(), [1, 2, 3, 4]);
        assert!(g.as_constant().is_none());
    }

    #[test]
    fn importing_a_track_makes_no_playlist() {
        let (save, left) = plan(
            &source(),
            &library(),
            &Target::Tracks(vec!["3".into()]),
            ImportOptions::default(),
        );
        assert_eq!(left.missing, 0);
        assert_eq!(save.tracks.len(), 1);
        assert!(save.roots.is_empty());
    }

    #[test]
    fn importing_one_playlist_brings_its_folders() {
        let (save, left) = plan(
            &source(),
            &library(),
            &Target::Node(vec![0, 1]),
            ImportOptions::default(),
        );
        assert_eq!(left.missing, 1);
        assert!(save.tracks.is_empty());
        let [(Section::Playlists, root)] = &save.roots[..] else {
            panic!("{:?}", save.roots)
        };
        assert_eq!(root.children.len(), 1);
        let sets = &root.children[0];
        assert_eq!((sets.name.as_str(), sets.kind), ("Sets", NodeKind::Folder));
        assert_eq!(sets.children.len(), 1, "only the chosen playlist");
        assert_eq!(sets.children[0].name, "Saturday");
        assert_eq!(
            sets.children[0].external,
            external_key(
                7,
                Section::Playlists,
                &["Sets", "Saturday"],
                NodeKind::Playlist
            )
        );
    }
}
