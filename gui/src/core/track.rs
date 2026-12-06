//! The one canonical track: a library row with its metadata resolved, its effective
//! BPM and key, and a lowercase `search_text` worked out once. Everything outside the
//! Store (lists, suggestions, decks, queries) reads tracks as this.

use super::keys::{Camelot, parse_key};
use super::store::LibTrack;

pub use super::store::{AnalysisLevel, GridSource};

/// A track's id in the database. Stable across moves and renames.
pub type TrackId = i64;

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: TrackId,
    /// Where the track is now, for showing (lossy if the name isn't UTF-8).
    pub path: String,
    /// The file name when it has no title.
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub comment: String,
    pub duration: Option<f64>,
    /// The BPM to use: the active grid's, or the tag's when there's no grid.
    pub bpm: Option<f64>,
    /// The BPM in the metadata (tag, or what the user typed).
    pub tag_bpm: Option<f64>,
    pub key: Option<Camelot>,
    /// Where the active grid came from; `None`: no grid (not analysed).
    pub grid_source: Option<GridSource>,
    /// Stand-in energy as measured; only its order means anything.
    pub energy_raw: Option<f64>,
    /// Energy ranked across the library, 0..1 (see `LibraryIndex`). `None` until
    /// the track has been measured.
    pub energy: Option<f32>,
    /// A static analysis found the tempo seems to drift.
    pub drifts: bool,
    /// The user's say on whether it needs attention (`None`: up to analysis).
    pub needs_attention: Option<bool>,
    /// 0-5 stars.
    pub rating: Option<u8>,
    pub colour: Option<u32>,
    pub tags: Vec<String>,
    /// Times it counted as played, in any session.
    pub plays: u32,
    /// When it last started a counted play (unix seconds).
    pub last_played: Option<i64>,
    /// Its object in a bucket (`s3://bucket/key`), if it has one. Its `path` is that
    /// too, unless it's also a file on this computer (then that's its path, and what's
    /// played).
    pub remote: Option<String>,
    /// That object has been downloaded: it plays without a connection.
    pub downloaded: bool,
    /// A streaming service's track, from another library (an outside track): it's
    /// shown, greyed, but has no file, so it can't be played.
    pub stream: Option<super::external::Stream>,
    /// Title, artist, album, genre, comment, file name, tags: lowercase, one per
    /// line (see [`TextField`]).
    pub search_text: Box<str>,
}

/// The lines of `search_text`, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextField {
    Title,
    Artist,
    Album,
    Genre,
    Comment,
    FileName,
    Tags,
}

impl Track {
    /// It's in `folder`: a folder on this computer its file is in, or a bucket (or a
    /// folder in one) its object is in.
    pub fn in_folder(&self, folder: &str) -> bool {
        let inside = |path: &str| {
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with(std::path::is_separator))
        };
        inside(&self.path) || self.remote.as_deref().is_some_and(inside)
    }

    /// Where it is under `folder` ([`Track::in_folder`]): its path there, after the
    /// folder's own.
    pub fn path_in(&self, folder: &str) -> Option<&str> {
        [Some(self.path.as_str()), self.remote.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|p| {
                p.strip_prefix(folder)?
                    .strip_prefix(std::path::is_separator)
            })
    }

    pub fn new(l: LibTrack) -> Track {
        let file = l
            .path
            .rsplit(std::path::is_separator)
            .next()
            .unwrap_or(&l.path);
        let search_text = [
            l.title.as_str(),
            &l.artist,
            &l.album,
            &l.genre,
            &l.comment,
            file,
            &l.tags.join(" "),
        ]
        .map(|s| s.replace('\n', " ").to_lowercase())
        .join("\n")
        .into_boxed_str();
        Track {
            id: l.id,
            key: l.key.as_deref().and_then(parse_key),
            bpm: l.bpm.or(l.tag_bpm),
            tag_bpm: l.tag_bpm,
            grid_source: l.grid_source,
            energy_raw: l.energy,
            energy: None,
            drifts: l.drifts,
            needs_attention: l.needs_attention,
            rating: l.rating,
            colour: l.colour,
            duration: l.duration,
            search_text,
            title: l.title,
            artist: l.artist,
            album: l.album,
            genre: l.genre,
            comment: l.comment,
            tags: l.tags,
            plays: l.plays,
            last_played: l.last_played,
            remote: l.remote,
            downloaded: l.downloaded,
            stream: l.stream,
            path: l.path,
        }
    }

    /// Has a beatgrid of any kind, a quick one included.
    pub fn has_grid(&self) -> bool {
        self.grid_source.is_some()
    }

    /// How far it's been analysed: `None` with no grid.
    pub fn level(&self) -> Option<AnalysisLevel> {
        self.grid_source.map(GridSource::level)
    }

    /// Fully analysed: a grid from analysis, fixed by hand or imported (not just a
    /// quick one).
    pub fn analysed(&self) -> bool {
        self.level() == Some(AnalysisLevel::Full)
    }

    /// Has only a quick grid.
    pub fn quick(&self) -> bool {
        self.level() == Some(AnalysisLevel::Basic)
    }

    /// Analysis found something to look at: the tempo drifts on a static grid.
    pub fn analysis_attention(&self) -> bool {
        self.drifts && !self.dynamic()
    }

    /// Needs attention, by the user's say or else analysis's (a failed analysis
    /// aside: see `Status::of`).
    pub fn needs_attention(&self) -> bool {
        self.needs_attention
            .unwrap_or_else(|| self.analysis_attention())
    }

    /// The grid follows the tempo (dynamic analysis).
    pub fn dynamic(&self) -> bool {
        self.grid_source == Some(GridSource::AnalysisDynamic)
    }

    /// Energy on the 1-10 scale the chips show and queries use.
    pub fn energy_level(&self) -> Option<f64> {
        self.energy.map(|e| e as f64 * 9.0 + 1.0)
    }

    /// One line of `search_text`.
    pub fn text(&self, f: TextField) -> &str {
        self.search_text.split('\n').nth(f as usize).unwrap_or("")
    }
}

/// Where a track's analysis is, while it's queued or running, or after it failed;
/// what the analyser reports (`AnalysisEvent`). Kept beside the index (not in
/// [`Track`]): it's transient and comes from the analyser, not the Store.
#[derive(Clone, Debug, PartialEq)]
pub enum AnalysisState {
    Queued,
    Running { progress: f64, stage: &'static str },
    Failed(String),
}

/// A track's analysis in one word: none, quick, detailed (or a grid fixed by hand
/// or imported), on its way, or needs attention. The status column shows quick and
/// detailed alike, green. Sorts in that order.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum Status {
    /// Not analysed.
    None,
    /// Has a quick grid only (`AnalysisLevel::Basic`).
    Quick,
    /// Fully analysed (analysed, fixed by hand or imported).
    Done,
    /// Queued or being analysed.
    Busy,
    /// The analysis failed, the user marked it, or (unless the user marked it OK)
    /// the tempo drifts but the grid is a static one.
    Attention,
}

impl Status {
    pub const ALL: [Status; 5] = [
        Status::None,
        Status::Quick,
        Status::Done,
        Status::Busy,
        Status::Attention,
    ];

    /// From the track and where its analysis is (`LibraryIndex::analysis`).
    pub fn of(t: &Track, state: Option<&AnalysisState>) -> Status {
        match state {
            Some(AnalysisState::Failed(_)) => Status::Attention,
            Some(AnalysisState::Queued | AnalysisState::Running { .. }) => Status::Busy,
            None if t.needs_attention() => Status::Attention,
            None => match t.level() {
                Some(AnalysisLevel::Full) => Status::Done,
                Some(AnalysisLevel::Basic) => Status::Quick,
                None => Status::None,
            },
        }
    }

    /// As typed after `status:`.
    pub const fn name(self) -> &'static str {
        match self {
            Status::None => "none",
            Status::Quick => "quick",
            Status::Done => "done",
            Status::Busy => "busy",
            Status::Attention => "attention",
        }
    }

    /// For menus and tooltips.
    pub const fn label(self) -> &'static str {
        match self {
            Status::None => "Not analysed",
            Status::Quick => "Analysed (quick)",
            Status::Done => "Analysed (detailed)",
            Status::Busy => "Analysing",
            Status::Attention => "Needs attention",
        }
    }

    /// A name, or another spelling of it (the colours the column shows, too).
    pub fn parse(s: &str) -> Option<Status> {
        Some(match s.to_lowercase().as_str() {
            "none" | "blank" | "new" | "unanalysed" | "unanalyzed" => Status::None,
            "quick" | "basic" | "amber" => Status::Quick,
            "done" | "green" | "analysed" | "analyzed" | "ok" | "full" => Status::Done,
            "busy" | "orange" | "analysing" | "analyzing" | "queued" | "running" => Status::Busy,
            "attention" | "needs" | "red" | "failed" | "drifting" => Status::Attention,
            _ => return None,
        })
    }
}

#[cfg(test)]
pub(crate) fn lib_track(id: TrackId, title: &str, artist: &str) -> LibTrack {
    LibTrack {
        id,
        path: std::path::Path::new("music")
            .join(format!("{title}.mp3"))
            .to_string_lossy()
            .into_owned(),
        title: title.into(),
        artist: artist.into(),
        album: String::new(),
        genre: String::new(),
        comment: String::new(),
        duration: Some(300.0),
        bpm: None,
        tag_bpm: None,
        key: None,
        grid_source: None,
        energy: None,
        drifts: false,
        needs_attention: None,
        rating: None,
        colour: None,
        tags: vec![],
        plays: 0,
        last_played: None,
        remote: None,
        downloaded: false,
        stream: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quick_grid_is_the_basic_level() {
        let track = |source: Option<GridSource>| {
            let mut l = lib_track(1, "A", "x");
            l.grid_source = source;
            l.bpm = source.map(|_| 124.0);
            Track::new(l)
        };
        let quick = track(Some(GridSource::Quick));
        assert_eq!(quick.level(), Some(AnalysisLevel::Basic));
        assert!(quick.has_grid() && quick.quick() && !quick.analysed());
        assert_eq!(Status::of(&quick, None), Status::Quick);
        // Every other source is the full level.
        for source in [
            GridSource::Analysis,
            GridSource::AnalysisDynamic,
            GridSource::User,
            GridSource::Sidecar,
            GridSource::Import,
        ] {
            let t = track(Some(source));
            assert_eq!(t.level(), Some(AnalysisLevel::Full), "{source:?}");
            assert!(t.analysed() && !t.quick());
            assert_eq!(Status::of(&t, None), Status::Done);
        }
        let none = track(None);
        assert_eq!(
            (none.level(), Status::of(&none, None)),
            (None, Status::None)
        );
        // Queued and running keep their marks, and red wins over amber.
        assert_eq!(
            Status::of(&quick, Some(&AnalysisState::Queued)),
            Status::Busy
        );
        assert_eq!(
            Status::of(&quick, Some(&AnalysisState::Failed("x".into()))),
            Status::Attention
        );
        let mut marked = quick.clone();
        marked.needs_attention = Some(true);
        assert_eq!(Status::of(&marked, None), Status::Attention);
        // As typed after `status:`, and stored.
        assert_eq!(Status::parse("quick"), Some(Status::Quick));
        assert_eq!(Status::parse("amber"), Some(Status::Quick));
        for s in Status::ALL {
            assert_eq!(Status::parse(s.name()), Some(s));
        }
        for g in [GridSource::Quick, GridSource::Analysis, GridSource::User] {
            assert_eq!(GridSource::parse(g.as_str()), Some(g));
        }
    }

    #[test]
    fn resolves_bpm_key_and_search_text() {
        let mut l = lib_track(1, "Deep Space", "Some\nOne");
        l.tag_bpm = Some(124.0);
        l.key = Some("Am".into());
        l.tags = vec!["warm".into(), "vocal".into()];
        let t = Track::new(l.clone());
        assert_eq!(t.bpm, Some(124.0), "the tag's BPM without a grid");
        assert_eq!(t.key, parse_key("8A"));
        assert!(!t.analysed());
        assert_eq!(t.text(TextField::Title), "deep space");
        assert_eq!(t.text(TextField::Artist), "some one");
        assert_eq!(t.text(TextField::FileName), "deep space.mp3");
        assert_eq!(t.text(TextField::Tags), "warm vocal");

        l.bpm = Some(125.0);
        l.grid_source = Some(GridSource::AnalysisDynamic);
        let t = Track::new(l);
        assert_eq!(t.bpm, Some(125.0), "the grid's BPM wins");
        assert!(t.analysed() && t.dynamic());
        assert_eq!(Status::of(&t, None), Status::Done);
        assert_eq!(Status::of(&t, Some(&AnalysisState::Queued)), Status::Busy);
    }

    #[test]
    fn status_in_one_word() {
        let mut l = lib_track(1, "x", "y");
        let t = Track::new(l.clone());
        assert_eq!(Status::of(&t, None), Status::None);
        let failed = AnalysisState::Failed("no".into());
        assert_eq!(Status::of(&t, Some(&failed)), Status::Attention);
        l.grid_source = Some(GridSource::Analysis);
        l.drifts = true;
        let t = Track::new(l.clone());
        assert_eq!(
            Status::of(&t, None),
            Status::Attention,
            "drifts on a static grid"
        );
        l.needs_attention = Some(false);
        assert_eq!(
            Status::of(&Track::new(l.clone()), None),
            Status::Done,
            "marked OK"
        );
        assert_eq!(
            Status::of(&Track::new(l.clone()), Some(&failed)),
            Status::Attention,
            "a failure still shows"
        );
        l.drifts = false;
        l.needs_attention = Some(true);
        assert_eq!(
            Status::of(&Track::new(l.clone()), None),
            Status::Attention,
            "marked"
        );
        l.needs_attention = None;
        l.drifts = true;
        l.grid_source = Some(GridSource::AnalysisDynamic);
        assert_eq!(Status::of(&Track::new(l), None), Status::Done);
        for s in Status::ALL {
            assert_eq!(Status::parse(s.name()), Some(s));
        }
        assert_eq!(Status::parse("orange"), Some(Status::Busy));
    }
}
