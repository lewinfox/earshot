//! The library in memory: every [`Track`] under the library folders, by id, kept up
//! to date from the Store's events. Lists, suggestions and decks all read it.

use std::collections::HashMap;

use super::query::{self, Query};
use super::selection::Row;
use super::store::LibTrack;
use super::suggest::Candidate;
use super::track::{AnalysisState, Status, Track, TrackId};

#[derive(Default)]
pub struct LibraryIndex {
    /// In path order (as the Store lists them).
    tracks: Vec<Track>,
    by_id: HashMap<TrackId, usize>,
    /// Tracks queued, being analysed, or whose analysis failed.
    analysis: HashMap<TrackId, AnalysisState>,
    /// Outside tracks (`core::outside`, negative ids): found by [`LibraryIndex::get`]
    /// so lists, decks and menus can show them, but not part of [`LibraryIndex::tracks`]
    /// (the library).
    outside: HashMap<TrackId, Track>,
    /// The computer is offline: bucket tracks that aren't downloaded can't be
    /// played, and lists and suggestions leave them out ([`LibraryIndex::is_hidden`]).
    offline: bool,
    /// Bucket objects (their URLs) whose copy here has changes waiting to be
    /// uploaded (`files.unsent`).
    unsent: std::collections::HashSet<String>,
    /// Bumped whenever track data changes, so views built from it know to refresh.
    rev: u64,
}

/// The track's audio is in a bucket and nowhere on this computer but, perhaps, the
/// downloads.
fn only_in_bucket(t: &Track) -> bool {
    crate::core::bucket::in_bucket(&t.path)
}

/// Where a bucket track's audio is ([`LibraryIndex::bucket_copy`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BucketCopy {
    /// Only in its bucket: not downloaded.
    Away,
    /// Downloaded, and the same as the bucket's copy.
    Downloaded,
    /// A file on this computer too (the same audio), which is what's played: the
    /// bucket's copy is never downloaded.
    HereToo,
    /// What's here (the download, or the file) has changes waiting to be uploaded.
    Waiting,
}

impl LibraryIndex {
    /// The whole library (`StoreEvent::Library`, after a scan). Analysis states are
    /// kept for tracks still there.
    pub fn replace(&mut self, tracks: Vec<LibTrack>) {
        self.tracks = tracks.into_iter().map(Track::new).collect();
        self.by_id = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, i))
            .collect();
        self.analysis.retain(|id, _| self.by_id.contains_key(id));
        self.rank_energy();
        self.rev += 1;
    }

    /// Some tracks changed (`StoreEvent::TracksChanged`: analysis, a grid edit,
    /// metadata). Tracks the index doesn't hold (outside the library folders) are
    /// ignored. Energy is ranked again, since one new measurement moves the others.
    pub fn patch(&mut self, tracks: Vec<LibTrack>) {
        let mut changed = false;
        for l in tracks {
            if let Some(&i) = self.by_id.get(&l.id) {
                self.tracks[i] = Track::new(l);
                changed = true;
            }
        }
        if changed {
            self.rank_energy();
            self.rev += 1;
        }
    }

    /// Rank the measured energies across the library, 0..1, so the scorer and the
    /// chips see an even spread whatever the raw numbers are.
    fn rank_energy(&mut self) {
        let mut known: Vec<(f64, usize)> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.energy_raw.map(|e| (e, i)))
            .collect();
        known.sort_by(|a, b| a.0.total_cmp(&b.0));
        let n = known.len();
        for (rank, (_, i)) in known.into_iter().enumerate() {
            self.tracks[i].energy = Some(if n > 1 {
                rank as f32 / (n - 1) as f32
            } else {
                0.5
            });
        }
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// The computer went offline, or is online again.
    pub fn set_online(&mut self, online: bool) {
        if self.offline == online {
            self.offline = !online;
            self.rev += 1;
        }
    }

    /// Which bucket objects have changes here waiting to be uploaded.
    pub fn set_unsent(&mut self, unsent: std::collections::HashSet<String>) {
        if unsent != self.unsent {
            self.unsent = unsent;
            self.rev += 1;
        }
    }

    /// Every bucket object (its URL) with changes here waiting to be uploaded.
    #[cfg(test)]
    pub fn waiting(&self) -> &std::collections::HashSet<String> {
        &self.unsent
    }

    /// Where a bucket track's audio is, and whether the bucket has what's here: its
    /// mark in the track list. `None`: not a bucket's track.
    pub fn bucket_copy(&self, t: &Track) -> Option<BucketCopy> {
        let url = t.remote.as_deref()?;
        // In a bucket, and a file on this computer too (the same audio): it's played
        // from here, and needs no download.
        let here_too = url != t.path;
        Some(if self.unsent.contains(url) {
            BucketCopy::Waiting
        } else if here_too {
            BucketCopy::HereToo
        } else if t.downloaded {
            BucketCopy::Downloaded
        } else {
            BucketCopy::Away
        })
    }

    /// For a track in a bucket: whether it has been downloaded. `None`: a local file.
    pub fn downloaded(&self, id: TrackId) -> Option<bool> {
        let t = self.get(id)?;
        only_in_bucket(t).then_some(t.downloaded)
    }

    /// The track can't be played now (it's in a bucket, not downloaded, and the
    /// computer is offline): lists leave it out until it can.
    pub fn is_hidden(&self, id: TrackId) -> bool {
        self.offline
            && self
                .get(id)
                .is_some_and(|t| only_in_bucket(t) && !t.downloaded)
    }

    /// How many tracks are left out of the lists for that.
    pub fn hidden_count(&self) -> usize {
        match self.offline {
            true => self
                .tracks
                .iter()
                .filter(|t| only_in_bucket(t) && !t.downloaded)
                .count(),
            false => 0,
        }
    }

    pub fn get(&self, id: TrackId) -> Option<&Track> {
        match self.by_id.get(&id) {
            Some(&i) => Some(&self.tracks[i]),
            None => self.outside.get(&id),
        }
    }

    /// Outside tracks read (again) from another library.
    pub fn put_outside(&mut self, tracks: Vec<LibTrack>) {
        for t in tracks {
            self.outside.insert(t.id, Track::new(t));
        }
        self.rev += 1;
    }

    /// The outside tracks known this session.
    #[allow(dead_code)] // tests
    pub fn outside(&self) -> impl Iterator<Item = &Track> {
        self.outside.values()
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// From an analyser event: `None` once it's done.
    pub fn set_analysis(&mut self, id: TrackId, state: Option<AnalysisState>) {
        match state {
            Some(s) => self.analysis.insert(id, s),
            None => self.analysis.remove(&id),
        };
    }

    pub fn analysis(&self, id: TrackId) -> Option<&AnalysisState> {
        self.analysis.get(&id)
    }

    /// Every track, as the suggestion scorer sees it; with `outside`, other
    /// libraries' too.
    pub fn candidates(&self, outside: bool) -> Vec<Candidate> {
        let more = outside.then(|| self.outside.values()).into_iter().flatten();
        self.tracks
            .iter()
            .chain(more)
            // Not what can't be played now.
            .filter(|t| !self.is_hidden(t.id))
            .map(|t| Candidate {
                id: t.id,
                bpm: t.bpm,
                key: t.key,
            })
            .collect()
    }

    /// A track's analysis in one word (the status column).
    pub fn status(&self, t: &Track) -> Status {
        Status::of(t, self.analysis(t.id))
    }

    /// `cx` (collections), with this index's analysis queue for `status:`.
    pub fn context<'a>(&'a self, cx: &'a dyn query::Context) -> impl query::Context + 'a {
        WithAnalysis { ix: self, cx }
    }

    /// The tracks that match, from `within` (in its order, repeats kept) or the whole
    /// library, sorted by the query's sort (stable, so ties keep that order).
    pub fn query(
        &self,
        q: &Query,
        cx: &dyn query::Context,
        within: Option<&[TrackId]>,
    ) -> Vec<TrackId> {
        let found = match within {
            Some(ids) => {
                let there = ids.iter().filter_map(|id| self.get(*id));
                self.find(q, cx, there.enumerate())
            }
            None => self.find(q, cx, self.tracks.iter().enumerate()),
        };
        found.into_iter().map(|(_, t)| t.id).collect()
    }

    /// [`Self::query`] of a playlist's `entries`: the ones that match, each with its
    /// position in the playlist.
    pub fn query_entries(
        &self,
        q: &Query,
        cx: &dyn query::Context,
        entries: &[TrackId],
    ) -> Vec<Row> {
        let there = (entries.iter().enumerate()).filter_map(|(at, id)| Some((at, self.get(*id)?)));
        self.find(q, cx, there)
            .into_iter()
            .map(|(at, t)| Row {
                track: t.id,
                at: Some(at),
            })
            .collect()
    }

    /// The numbered tracks that match, sorted by the query's sort.
    fn find<'a>(
        &'a self,
        q: &Query,
        cx: &dyn query::Context,
        tracks: impl Iterator<Item = (usize, &'a Track)>,
    ) -> Vec<(usize, &'a Track)> {
        let cx = self.context(cx);
        let mut out: Vec<(usize, &Track)> = tracks
            .filter(|(_, t)| !self.is_hidden(t.id) && query::eval(&q.expr, t, &cx))
            .collect();
        if !q.sort.0.is_empty() {
            out.sort_by(|(_, a), (_, b)| query::compare(&q.sort, a, b, &cx));
        }
        out
    }
}

/// Collections for `in:`, and the index's analysis queue for `status:`.
struct WithAnalysis<'a> {
    ix: &'a LibraryIndex,
    cx: &'a dyn query::Context,
}

impl query::Context for WithAnalysis<'_> {
    fn contains(&self, collection: i64, track: TrackId) -> bool {
        self.cx.contains(collection, track)
    }

    fn status(&self, t: &Track) -> Status {
        self.ix.status(t)
    }
}

/// User actions on library tracks. (Loading onto a given deck is
/// `DeckCmd::Load`, and previews `PreviewCmd`.)
#[derive(Clone, Debug, PartialEq)]
pub enum LibraryCmd {
    /// Onto Prepare's player in Prepare mode, else the first deck that isn't
    /// playing (a double-click).
    Load(TrackId),
    /// The quick analysis of the tracks (`library::quick_analyse`: the grid and the
    /// key), in place of whatever grid and key they have.
    QuickAnalyse(Vec<TrackId>),
    /// The detailed analysis of the tracks (the worker's; again, if they have had
    /// it), with one steady tempo or (`dynamic`) following it. `asked`: one at a
    /// time, from a track menu, so they go ahead of background work, just after
    /// deck loads. Bulk requests (a folder's) are background work.
    Analyse {
        tracks: Vec<TrackId>,
        dynamic: bool,
        asked: bool,
    },
    /// Ask whether to remove the tracks from the library, and delete their files
    /// too (`ui::app::remove`).
    AskRemove(Vec<TrackId>),
    /// Remove the tracks from the library and delete their files, wherever they
    /// are: a file here goes to the bin, an object is deleted from its bucket.
    RemoveAndDelete(Vec<TrackId>),
    /// [`LibraryCmd::RemoveAndDelete`] is done: how many files went, and what
    /// couldn't be deleted.
    FilesDeleted { files: usize, failed: Vec<String> },
    /// Ask for music folders to add (a folder picker), then scan them.
    PickRoots,
    /// Add music folders to the library and scan them.
    AddRoots(Vec<std::path::PathBuf>),
    /// Stop scanning a library folder.
    RemoveRoot(String),
    /// Remove a source (a folder, another library; a program's is switched off).
    RemoveSource(crate::core::sources::SourceId),
    /// Look through the library folders again.
    Rescan,
    /// Show the track's file in the file manager.
    Reveal(TrackId),
    /// Find the tracks that share their audio (answered with `Event::Duplicates`).
    FindDuplicates,
    /// List the play sessions, for the History (answered with
    /// `StoreEvent::Sessions`).
    ListSessions,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::track::lib_track;

    fn lib(id: i64, title: &str, energy: Option<f64>) -> LibTrack {
        let mut l = lib_track(id, title, "x");
        l.energy = energy;
        l
    }

    #[test]
    fn patching_replaces_rows_and_reranks_energy() {
        let mut ix = LibraryIndex::default();
        ix.replace(vec![
            lib(1, "a", Some(3.0)),
            lib(2, "b", Some(1.0)),
            lib(3, "c", None),
        ]);
        let rev = ix.rev();
        assert_eq!(ix.get(1).unwrap().energy, Some(1.0));
        assert_eq!(ix.get(2).unwrap().energy, Some(0.0));
        assert_eq!(ix.get(3).unwrap().energy, None);

        // Track 3 gets measured above both: the others move down.
        ix.patch(vec![
            lib(3, "c (new)", Some(9.0)),
            lib(99, "not here", None),
        ]);
        assert!(ix.rev() > rev);
        assert_eq!(ix.get(3).unwrap().title, "c (new)");
        assert_eq!(ix.get(3).unwrap().energy, Some(1.0));
        assert_eq!(ix.get(1).unwrap().energy, Some(0.5));
        assert!(ix.get(99).is_none(), "unknown tracks are ignored");
        assert_eq!(ix.tracks().len(), 3);

        // Nothing it holds: nothing changes.
        let rev = ix.rev();
        ix.patch(vec![lib(98, "x", None)]);
        assert_eq!(ix.rev(), rev);
    }

    #[test]
    fn analysis_state_survives_a_rescan_while_the_track_does() {
        let mut ix = LibraryIndex::default();
        ix.replace(vec![lib(1, "a", None), lib(2, "b", None)]);
        ix.set_analysis(1, Some(AnalysisState::Queued));
        ix.set_analysis(2, Some(AnalysisState::Failed("no".into())));
        ix.replace(vec![lib(1, "a", None)]);
        assert_eq!(ix.analysis(1), Some(&AnalysisState::Queued));
        assert_eq!(ix.analysis(2), None);
        ix.set_analysis(1, None);
        assert_eq!(ix.analysis(1), None);
    }

    #[test]
    fn bucket_tracks_that_cant_be_played_now_are_left_out() {
        let mut ix = LibraryIndex::default();
        // 2 and 3 are a bucket's; 2 is downloaded.
        let in_bucket = |id: i64, title: &str, downloaded: bool| {
            let mut l = lib(id, title, None);
            l.path = format!("s3://box/{title}.mp3");
            l.remote = Some(l.path.clone());
            l.downloaded = downloaded;
            l
        };
        ix.replace(vec![
            lib(1, "local", None),
            in_bucket(2, "here", true),
            in_bucket(3, "away", false),
        ]);
        let all = query::parse("").unwrap();
        assert_eq!(
            [ix.downloaded(1), ix.downloaded(2), ix.downloaded(3)],
            [None, Some(true), Some(false)]
        );
        assert_eq!(ix.query(&all, &(), None), vec![1, 2, 3]);
        // The bucket can't be reached: what isn't downloaded leaves every list and
        // the suggestions, and comes back when it can be.
        let rev = ix.rev();
        ix.set_online(false);
        assert!(ix.rev() > rev);
        assert_eq!(ix.query(&all, &(), None), vec![1, 2]);
        assert_eq!(ix.query(&all, &(), Some(&[3, 2, 3])), vec![2]);
        let ids: Vec<i64> = ix.candidates(false).iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(ix.hidden_count(), 1);
        assert!(ix.get(3).is_some(), "still a track: on a deck, in a Flow");
        let rev = ix.rev();
        ix.set_online(false);
        assert_eq!(ix.rev(), rev, "nothing changed");
        // Downloaded (the store says so of the track), it's back.
        ix.patch(vec![in_bucket(3, "away", true)]);
        assert_eq!(ix.query(&all, &(), None), vec![1, 2, 3]);
        ix.patch(vec![in_bucket(3, "away", false)]);
        ix.set_online(true);
        assert_eq!(ix.query(&all, &(), None), vec![1, 2, 3]);
    }

    #[test]
    fn query_filters_sorts_and_keeps_list_order() {
        let mut ix = LibraryIndex::default();
        ix.replace(vec![
            lib(1, "b deep", None),
            lib(2, "a deep", None),
            lib(3, "c", None),
        ]);
        let q = query::parse("deep").unwrap();
        assert_eq!(ix.query(&q, &(), None), vec![1, 2]);
        let q = query::parse("deep sort:title").unwrap();
        assert_eq!(ix.query(&q, &(), None), vec![2, 1]);
        // A playlist's order and repeats; ids not in the library are skipped.
        let q = query::parse("").unwrap();
        assert_eq!(ix.query(&q, &(), Some(&[3, 1, 3, 42])), vec![3, 1, 3]);
    }

    /// Three tracks, every field different, in the order 2, 3, 1 (low to high).
    fn every_field() -> LibraryIndex {
        use crate::core::track::GridSource;
        let mut ix = LibraryIndex::default();
        let row = |id: i64, rank: usize| {
            let w = ["b", "c", "a"][rank];
            let mut l = lib_track(id, &format!("{w} title"), &format!("{w} artist"));
            l.path = std::path::Path::new("music")
                .join(format!("{w}.mp3"))
                .to_string_lossy()
                .into_owned();
            l.album = format!("{w} album");
            l.genre = format!("{w} genre");
            l.comment = format!("{w} note");
            l.tags = vec![format!("{w}tag")];
            l.tag_bpm = Some([124.0, 126.0, 120.0][rank]);
            l.key = Some(["2A", "3A", "1A"][rank].into());
            l.energy = Some([2.0, 3.0, 1.0][rank]);
            l.rating = Some([3, 4, 2][rank]);
            l.colour = Some([0x20, 0x30, 0x10][rank]);
            l.duration = Some([200.0, 300.0, 100.0][rank]);
            l.grid_source = (rank != 2).then_some(GridSource::Analysis);
            l
        };
        // Track 1 lowest, then 2, then 3 by every field.
        ix.replace(vec![row(1, 2), row(2, 0), row(3, 1)]);
        // Status: 1 none, 2 done, 3 busy.
        ix.set_analysis(3, Some(AnalysisState::Queued));
        ix
    }

    #[test]
    fn every_column_sorts_and_filters() {
        let ix = every_field();
        let ids = |s: &str| ix.query(&query::parse(s).unwrap(), &(), None);
        for (field, filter) in [
            ("title", "title:c"),
            ("artist", "artist:c"),
            ("album", "album:c"),
            ("genre", "genre:\"c genre\""),
            ("comment", "comment:c"),
            ("path", "path:c.mp3"),
            ("tag", "tag:ctag"),
            ("bpm", "bpm>125"),
            ("key", "key:3A"),
            ("energy", "energy>9"),
            ("rating", "rating>=4"),
            ("colour", "colour=48"),
            ("time", "time>4:00"),
            ("status", "status:busy"),
        ] {
            assert_eq!(ids(&format!("sort:{field}")), vec![1, 2, 3], "sort:{field}");
            assert_eq!(
                ids(&format!("sort:-{field}")),
                vec![3, 2, 1],
                "sort:-{field}"
            );
            assert_eq!(ids(filter), vec![3], "{filter}");
        }
    }

    #[test]
    fn a_bucket_tracks_copy_is_away_downloaded_here_too_or_waiting() {
        let url = |name: &str| format!("s3://box/{name}.mp3");
        let music = |name: &str| {
            std::path::Path::new("music")
                .join(name)
                .to_string_lossy()
                .into_owned()
        };
        let mut ix = LibraryIndex::default();
        let row = |id: i64, path: String, remote: Option<String>, downloaded: bool| {
            let mut l = lib_track(id, "t", "a");
            l.path = path;
            l.remote = remote;
            l.downloaded = downloaded;
            l
        };
        ix.replace(vec![
            row(1, music("local.mp3"), None, false),
            row(2, url("away"), Some(url("away")), false),
            row(3, url("got"), Some(url("got")), true),
            row(4, music("both.mp3"), Some(url("both")), false),
        ]);
        let copy = |ix: &LibraryIndex, id: i64| ix.bucket_copy(ix.get(id).unwrap());
        assert_eq!(copy(&ix, 1), None);
        assert_eq!(copy(&ix, 2), Some(BucketCopy::Away));
        assert_eq!(copy(&ix, 3), Some(BucketCopy::Downloaded));
        assert_eq!(copy(&ix, 4), Some(BucketCopy::HereToo));
        assert_eq!(
            [1, 2, 3, 4].map(|id| ix.downloaded(id)),
            [None, Some(false), Some(true), None]
        );

        // One arriving is the track changing, as the store tells of it.
        ix.patch(vec![row(2, url("away"), Some(url("away")), true)]);
        assert_eq!(copy(&ix, 2), Some(BucketCopy::Downloaded));
        ix.patch(vec![row(2, url("away"), Some(url("away")), false)]);

        // Changes waiting to go up come first, for a download and for a file here.
        let rev = ix.rev();
        ix.set_unsent([url("got"), url("both")].into());
        assert!(ix.rev() > rev);
        assert_eq!(copy(&ix, 3), Some(BucketCopy::Waiting));
        assert_eq!(copy(&ix, 4), Some(BucketCopy::Waiting));
        assert_eq!(copy(&ix, 2), Some(BucketCopy::Away));
        // The same again changes nothing for the lists.
        let rev = ix.rev();
        ix.set_unsent([url("got"), url("both")].into());
        assert_eq!(ix.rev(), rev);
    }

    #[test]
    fn status_follows_the_analysis_queue() {
        let mut ix = every_field();
        let ids = |ix: &LibraryIndex, s: &str| ix.query(&query::parse(s).unwrap(), &(), None);
        assert_eq!(ids(&ix, "status:none"), vec![1]);
        assert_eq!(ids(&ix, "status:green"), vec![2]);
        assert_eq!(ids(&ix, "status:busy OR status:attention"), vec![3]);
        ix.set_analysis(3, Some(AnalysisState::Failed("no".into())));
        assert_eq!(ids(&ix, "status:attention"), vec![3]);
        ix.set_analysis(3, None);
        assert_eq!(ids(&ix, "status:done"), vec![2, 3]);
        assert!(ids(&ix, "status:attention").is_empty());
        assert!(query::parse("status:purple").is_err());
        assert!(query::parse("status>done").is_err());
    }
}
