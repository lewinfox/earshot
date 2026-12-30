//! The library's track list and what it shows: every track, a folder on disk (the
//! Explorer tree, a source of its own), a collection, the duplicates, or what was
//! played in one session (the History). Filtered by the search box
//! (`core::query`) and the columns' filters, sorted by a column or the search's
//! `sort:`. Drawn by the one [`TrackTable`], so it multi-selects, drags, reorders a
//! playlist's rows and has the track menu.

use std::collections::HashMap;

use egui::{Align, RichText, Ui};

use super::drag::Origin;
use super::rows::{self, Among, Order};
use super::table::{ColumnId, Filter, TableState, TableView, TrackTable};
use super::tracks::Media;
use crate::core::collections::{CollectionCmd, CollectionId, CollectionKind, Rearranged, places};
use crate::core::command::Command;
use crate::core::index::LibraryCmd;
use crate::core::library::{self, Subdir};
use crate::core::query::{self, Expr, Query, Sort};
use crate::core::selection::{Row, Selection, tracks_of};
use crate::core::store::PlaySession;
use crate::core::track::{Status, Track, TrackId};
use crate::ui::panels::CoreView;
use crate::ui::theme::THEME;
use crate::ui::widgets::muted;

/// What the track list shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Scope {
    #[default]
    All,
    /// An Explorer (filesystem) folder.
    Folder(String),
    /// A crate, playlist, smart playlist, Flow, or everything in a folder of them.
    Collection(CollectionId),
    /// Tracks that share their audio with another, a group at a time.
    Duplicates,
    /// What a session (a run of the app) played, in order. `None`: the newest.
    History(Option<i64>),
}

/// How many tracks are in each folder shown (a music folder, a bucket, a folder in
/// either), for the Storage tree's counts: counted when first asked for, and again
/// only when the library changes.
#[derive(Default)]
pub struct FolderCounts {
    rev: u64,
    counts: HashMap<String, usize>,
}

impl FolderCounts {
    /// The tracks in `folder` and the folders inside it.
    pub fn of(&mut self, v: &CoreView, folder: &str) -> usize {
        self.count(v, folder, |t| t.in_folder(folder))
    }

    /// The tracks in any of `folders`, each counted once; kept as `key`.
    pub fn of_any(&mut self, v: &CoreView, key: &str, folders: &[String]) -> usize {
        self.count(v, key, |t| folders.iter().any(|f| t.in_folder(f)))
    }

    fn count(&mut self, v: &CoreView, key: &str, inside: impl Fn(&Track) -> bool) -> usize {
        if self.rev != v.lib.rev() {
            self.rev = v.lib.rev();
            self.counts.clear();
        }
        if let Some(n) = self.counts.get(key) {
            return *n;
        }
        let n = v.lib.tracks().iter().filter(|t| inside(t)).count();
        self.counts.insert(key.to_string(), n);
        n
    }
}

/// A row of All tracks' left pane, for the browse knob.
#[derive(Clone, Debug, PartialEq)]
pub enum AllRow {
    All,
    /// Only the tracks with this analysis status.
    Status(Status),
    Duplicates,
    /// The History: a folder of sessions.
    History,
    Session(i64),
}

/// The one status the list is filtered to, if it's filtered to just one.
fn only_status(table: &TableState) -> Option<Status> {
    match table.filters.iter().find(|(c, _)| *c == ColumnId::Status) {
        Some((_, Filter::Status(s))) if s.len() == 1 => s.first().copied(),
        _ => None,
    }
}

/// The order *By analysis* lists the statuses in.
const STATUSES: [Status; 5] = [
    Status::None,
    Status::Quick,
    Status::Busy,
    Status::Attention,
    Status::Done,
];

/// What a list was worked out for: (library, collections, pane) revisions, the
/// sort, and the filters (or why they don't parse).
type BuiltFor = ((u64, u64, u64), Sort, Result<Expr, String>);

#[derive(Default)]
pub struct LibraryUi {
    /// Its track table's id, unique on screen (there are two browsers).
    table_id: &'static str,
    /// The key the key strip measures moves from: the Camelot pane's reference.
    pub reference_key: Option<crate::core::keys::Camelot>,
    /// Where the key strip was last drawn.
    pub strip: Option<super::camelot::Strip>,
    /// *By analysis* is open, as of the last frame: its rows are the knob's then.
    analysis_open: bool,
    /// How many tracks each folder shown in the Storage tree has.
    counts: FolderCounts,
    /// The browse knob's highlight in All tracks' pane, and whether it just moved.
    pub nav_cursor: Option<AllRow>,
    pub nav_scroll: bool,
    /// Focus the first track once the list has rows ([`Self::focus_top`]).
    want_top: bool,
    /// The library folders (Explorer roots).
    pub folders: Vec<String>,
    /// The bucket sources: each one's URL (`s3://bucket/prefix`, the scope that
    /// lists its tracks) and the name the user gave it, for the list's heading.
    pub buckets: Vec<(String, String)>,
    scope: Scope,
    subdirs: HashMap<String, Vec<Subdir>>,
    pub search: String,
    /// The search as last parsed without a mistake.
    query: Query,
    /// What's wrong with the search as typed.
    error: Option<String>,
    /// The rows shown, in order.
    shown: Vec<Row>,
    /// The playlist `shown` is of, with its entries then.
    playlist: Option<(CollectionId, Vec<TrackId>)>,
    /// Its tracks that are in it more than once, and where.
    repeats: HashMap<TrackId, Vec<usize>>,
    /// How a playlist is about to change ([`Self::rearranged`]).
    rearranged: Option<(CollectionId, Rearranged)>,
    /// What `shown` was worked out for: (library, collections, this pane) revisions,
    /// and the table's sort and filters.
    built_for: Option<BuiltFor>,
    /// Bumped when the search or scope change.
    rev: u64,
    /// Unanalysed tracks among `shown`, for the header button.
    unanalysed: Vec<TrackId>,
    sel: Selection,
    scroll_to: Option<usize>,
    /// A track to select and scroll to, as soon as the list shows it ([`Self::reveal`]).
    reveal: Option<TrackId>,
    /// Groups of tracks with the same audio, as last found (`LibraryCmd::FindDuplicates`).
    duplicates: Option<Vec<Vec<TrackId>>>,
    /// The sessions that played something, newest first, as last listed
    /// (`LibraryCmd::ListSessions`).
    sessions: Option<Vec<PlaySession>>,
    pub scanning: bool,
    pub search_focus: bool,
}

impl LibraryUi {
    /// `table_id`: its track table's, unique on screen.
    pub fn new(table_id: &'static str) -> LibraryUi {
        LibraryUi {
            table_id,
            ..LibraryUi::default()
        }
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn set_scope(&mut self, scope: Scope) {
        if scope != self.scope {
            self.scope = scope;
            self.rev += 1;
        }
    }

    /// Select `track` and scroll to it. If the search or the table's filters hide
    /// it, they're cleared; if the list doesn't have it, All tracks is shown instead.
    pub fn reveal(&mut self, track: TrackId) {
        self.reveal = Some(track);
    }

    /// One step of [`Self::reveal`] a frame, with the list as it is now.
    fn reveal_step(&mut self, ui: &Ui, table: &mut TableState) {
        let Some(t) = self.reveal else { return };
        if let Some(i) = self.shown.iter().position(|r| r.track == t) {
            self.sel.select_only(self.shown[i]);
            self.scroll_to = Some(i);
            self.reveal = None;
            return;
        }
        if !self.search.is_empty() {
            self.search.clear();
            self.set_search();
        } else if table.has_filters() {
            table.filters.clear();
        } else if self.scope != Scope::All {
            self.set_scope(Scope::All);
        } else {
            self.reveal = None; // not in the library
            return;
        }
        ui.ctx().request_repaint();
    }

    /// The groups of tracks with the same audio, as last found.
    #[cfg(test)]
    pub fn duplicates(&self) -> Option<&[Vec<TrackId>]> {
        self.duplicates.as_deref()
    }

    /// The groups of tracks with the same audio, as found.
    pub fn set_duplicates(&mut self, groups: Vec<Vec<TrackId>>) {
        self.duplicates = Some(groups);
        self.rev += 1;
    }

    /// The tracks listed, in order, each once (a playlist can have one twice).
    pub fn tracks(&self) -> Vec<TrackId> {
        tracks_of(&self.shown)
    }

    /// The rows shown, in order.
    #[cfg(test)]
    pub fn shown(&self) -> Vec<TrackId> {
        self.shown.iter().map(|r| r.track).collect()
    }

    /// The selected rows' positions in the playlist listed.
    #[cfg(test)]
    pub fn selected_entries(&self) -> Vec<usize> {
        let rows = self.sel.in_order(&self.shown);
        rows.iter().filter_map(|r| r.at).collect()
    }

    /// The sessions as listed.
    pub fn set_sessions(&mut self, sessions: Vec<PlaySession>) {
        self.sessions = Some(sessions);
        self.rev += 1;
    }

    /// The earshot library's pane's rows top to bottom, each with its folder (a
    /// session's is the History, open while it shows). The statuses are last, and
    /// only while *By analysis* is open. (The Storage tree, between, isn't the
    /// knob's yet.)
    pub fn nav_rows(&self) -> Vec<(AllRow, Option<AllRow>)> {
        let mut rows = vec![
            (AllRow::All, None),
            (AllRow::Duplicates, None),
            (AllRow::History, None),
        ];
        if self.in_history() {
            for s in self.sessions.iter().flatten() {
                rows.push((AllRow::Session(s.id), Some(AllRow::History)));
            }
        }
        if self.analysis_open {
            rows.extend(STATUSES.map(|s| (AllRow::Status(s), None)));
        }
        rows
    }

    /// Show what a row of All tracks' pane lists, as clicking it does.
    pub fn show_row(&mut self, row: &AllRow, table: &mut TableState, out: &mut Vec<Command>) {
        match row {
            AllRow::All => {
                self.set_scope(Scope::All);
                table.filters.retain(|(c, _)| *c != ColumnId::Status);
            }
            AllRow::Status(s) => {
                self.set_scope(Scope::All);
                *table.filter_mut(ColumnId::Status) = Filter::Status([*s].into());
            }
            AllRow::Duplicates => {
                self.set_scope(Scope::Duplicates);
                // Found afresh each time.
                out.push(LibraryCmd::FindDuplicates.into());
            }
            AllRow::History => {
                self.set_scope(Scope::History(None));
                // Listed afresh each time.
                out.push(LibraryCmd::ListSessions.into());
            }
            AllRow::Session(id) => self.set_scope(Scope::History(Some(*id))),
        }
    }

    /// The History is showing.
    pub fn in_history(&self) -> bool {
        matches!(self.scope, Scope::History(_))
    }

    /// The session the History shows: the one picked, or the newest.
    fn session(&self) -> Option<&PlaySession> {
        let all = self.sessions.as_deref()?;
        match self.scope {
            Scope::History(Some(id)) => all.iter().find(|s| s.id == id),
            Scope::History(None) => all.first(),
            _ => None,
        }
    }

    /// The track with keyboard focus (for "load selected").
    pub fn focused(&self) -> Option<TrackId> {
        self.sel.focused()
    }

    /// The selected tracks, in the order the list shows them (each once).
    pub fn selected(&self) -> Vec<TrackId> {
        tracks_of(&self.sel.in_order(&self.shown))
    }

    /// A playlist is about to be changed this way: once it has been, the rows selected
    /// are the same entries, wherever they went.
    pub fn rearranged(&mut self, playlist: CollectionId, how: Rearranged) {
        self.rearranged = Some((playlist, how));
    }

    /// The rows were worked out again: keep the selection on what it was on.
    fn follow_selection(&mut self, now: Option<(CollectionId, Vec<TrackId>)>) {
        match (&self.playlist, &now) {
            (Some((a, old)), Some((b, new))) if a == b => {
                if old != new {
                    let how = match self.rearranged.take() {
                        Some((id, how)) if id == *b && how.tracks == *new => how,
                        _ => Rearranged::guess(old, new),
                    };
                    let mut went = vec![None; old.len()];
                    for (at, was) in how.was.iter().enumerate() {
                        if let Some(was) = *was {
                            went[was] = Some(at);
                        }
                    }
                    self.sel.map(|r| {
                        let at = went.get(r.at?).copied().flatten()?;
                        Some(Row { at: Some(at), ..r })
                    });
                }
            }
            (None, None) => {}
            // Into a playlist, out of one, or to another.
            _ => self.sel.move_to(&self.shown),
        }
        self.repeats = now.as_ref().map_or_else(HashMap::new, |(_, tracks)| {
            let mut p = places(tracks);
            p.retain(|_, at| at.len() > 1);
            p
        });
        self.playlist = now;
        self.sel.retain(&self.shown);
    }

    pub fn move_focus(&mut self, delta: i32) {
        self.scroll_to = self.sel.move_focus(delta, &self.shown);
    }

    /// Put the focus on the list's first track, once it has one (the list may be
    /// worked out again first).
    pub fn focus_top(&mut self) {
        self.want_top = true;
    }

    fn set_search(&mut self) {
        match query::parse(&self.search) {
            Ok(q) => {
                self.query = q;
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.rev += 1;
    }

    /// The kind of list the scope is, for its table's columns and sort.
    pub fn view(&self, v: &CoreView) -> TableView {
        match &self.scope {
            Scope::All => TableView::Library,
            Scope::Duplicates => TableView::Duplicates,
            Scope::History(_) => TableView::History,
            // A bucket, or a folder in one.
            Scope::Folder(f) if crate::core::bucket::in_bucket(f) => TableView::Bucket,
            Scope::Folder(_) => TableView::Explorer,
            Scope::Collection(id) => match v.collections.get(*id).map(|c| c.kind) {
                Some(CollectionKind::Playlist) => TableView::Playlist,
                Some(CollectionKind::Smart) => TableView::Smart,
                Some(CollectionKind::Crate) => TableView::Crate,
                Some(CollectionKind::Flow) => TableView::Flow,
                Some(CollectionKind::Folder) | None => TableView::Folder,
            },
        }
    }

    fn collection(&self) -> Option<CollectionId> {
        match self.scope {
            Scope::Collection(id) => Some(id),
            _ => None,
        }
    }

    /// Work the rows out again if the library, the collections, the search, the
    /// scope or the table's sort and filters changed.
    pub fn refresh(&mut self, v: &CoreView, table: &TableState) {
        let stamp = (v.lib.rev(), v.collections.rev(), self.rev);
        let (sort, filter) = (table.sort(), table.filter());
        if self
            .built_for
            .as_ref()
            .is_some_and(|b| b.0 == stamp && b.1 == sort && b.2 == filter)
        {
            return;
        }
        let mut q = self.query.clone();
        if let Ok(f) = &filter {
            q.expr = Expr::And(vec![q.expr, f.clone()]);
        }
        if q.sort.0.is_empty() {
            q.sort = sort.clone();
        }
        self.built_for = Some((stamp, sort, filter));
        let within: Option<Vec<TrackId>> = match &self.scope {
            Scope::All => None,
            // A group at a time, in the order found (unless sorted).
            Scope::Duplicates => Some(
                self.duplicates
                    .iter()
                    .flatten()
                    .flatten()
                    .copied()
                    .collect(),
            ),
            // In play order (unless sorted), repeats and all.
            Scope::History(_) => Some(self.session().map(|s| s.tracks.clone()).unwrap_or_default()),
            // (A bucket's too: a track is in it by its object there, even when it's
            // played from a file on this computer.)
            Scope::Folder(f) => Some(
                v.lib
                    .tracks()
                    .iter()
                    .filter(|t| t.in_folder(f))
                    .map(|t| t.id)
                    .collect(),
            ),
            Scope::Collection(id) => match v.collections.get(*id) {
                None => Some(vec![]),
                Some(c) if c.kind == CollectionKind::Smart => {
                    match query::parse(c.query.as_deref().unwrap_or("")) {
                        Ok(smart) => {
                            q.expr = Expr::And(vec![smart.expr, q.expr]);
                            if q.sort.0.is_empty() {
                                q.sort = smart.sort;
                            }
                            None
                        }
                        Err(_) => Some(vec![]),
                    }
                }
                Some(c) if c.kind == CollectionKind::Folder => {
                    Some(v.collections.tracks_inside(c.id))
                }
                Some(c) => Some(c.tracks.clone()),
            },
        };
        // A playlist's rows are its entries; any other list's, tracks.
        let playlist = self
            .collection()
            .and_then(|id| v.collections.get(id))
            .filter(|c| c.kind == CollectionKind::Playlist)
            .map(|c| (c.id, c.tracks.clone()));
        let among = match (&playlist, &within) {
            (Some((_, entries)), _) => Among::Entries(entries),
            (None, Some(tracks)) => Among::Tracks(tracks),
            (None, None) => Among::Library,
        };
        self.shown = rows::rows(v, among, &q.expr, &Order::from(q.sort));
        if self.scope == Scope::Duplicates {
            let found: Vec<TrackId> = self.shown.iter().map(|r| r.track).collect();
            let groups = self.duplicates.as_deref().unwrap_or(&[]);
            let together = keep_groups_together(&found, groups);
            self.shown = together.into_iter().map(Row::from).collect();
        }
        self.follow_selection(playlist);
        self.unanalysed = tracks_of(&self.shown)
            .into_iter()
            .filter(|id| v.lib.get(*id).is_some_and(|t| !t.has_grid()))
            .collect();
    }

    /// Whether the list's rows can be dragged to a new place: `None` if it isn't a
    /// playlist (it has no order of its own), `Some(Ok)` if it's a playlist in its own
    /// order (its rows are its entries), else why not, in words.
    fn reorder(&self, v: &CoreView, table: &TableState) -> Option<Result<(), String>> {
        let c = self
            .collection()
            .and_then(|id| v.collections.get(id))
            .filter(|c| c.kind == CollectionKind::Playlist)?;
        let mut why = Vec::new();
        // (Not while some of its tracks are left out: rows aren't its entries then.)
        if c.tracks.iter().any(|t| v.lib.is_hidden(*t)) {
            why.push("missing tracks that are only in a bucket, while offline".to_string());
        }
        if self.query != Query::default() {
            why.push("searched".to_string());
        }
        why.extend(table.out_of_order());
        Some(match why.is_empty() {
            true => Ok(()),
            false => Err(why.join(", ")),
        })
    }

    // ---- the Explorer -------------------------------------------------------------------

    /// The library folders on disk, as a tree.
    /// *Local* in the earshot library's Storage tree: the music folders on this
    /// computer inside it, each a tree of its own.
    pub fn storage_local(&mut self, ui: &mut Ui, v: &CoreView, out: &mut Vec<Command>) {
        let id = ui.make_persistent_id("storage-local");
        let state =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true);
        let mut clicked = false;
        // Every track in a music folder, once (the folders list changing changes
        // the library too, so the count is made again).
        let folders = self.folders.clone();
        let n = self.counts.of_any(v, "", &folders);
        let mut header = state.show_header(ui, |ui| {
            clicked = ui
                .selectable_label(false, RichText::new(format!("Local  ({n})")).strong())
                .on_hover_text("The music folders on this computer")
                .clicked();
        });
        if clicked {
            header.toggle();
        }
        header.body(|ui| self.folder_tree(ui, v, out));
    }

    /// The music folders, as a tree.
    fn folder_tree(&mut self, ui: &mut Ui, v: &CoreView, out: &mut Vec<Command>) {
        if self.folders.is_empty() {
            muted(ui, "No music folders yet: + (below) adds one.");
        }
        for root in self.folders.clone() {
            let name = root
                .rsplit(std::path::is_separator)
                .next()
                .unwrap_or(&root)
                .to_string();
            // No folders inside it: nothing to open, so no arrow.
            let has_children = !self
                .subdirs
                .entry(root.clone())
                .or_insert_with(|| library::list_subdirs(&root).unwrap_or_default())
                .is_empty();
            self.node(
                ui,
                &Subdir {
                    name,
                    path: root,
                    has_children,
                },
                true,
                v,
                out,
            );
        }
    }

    /// The + pane's button that adds a music folder. (They're listed in the earshot
    /// library, under Storage.)
    pub fn add_folder(&mut self, ui: &mut Ui, out: &mut Vec<Command>) {
        if ui.button("Add a folder…").clicked() {
            out.push(LibraryCmd::PickRoots.into());
        }
    }

    fn label(&mut self, ui: &mut Ui, d: &Subdir, root: bool, v: &CoreView, out: &mut Vec<Command>) {
        let selected = matches!(&self.scope, Scope::Folder(f) if *f == d.path);
        let text = format!("{}  ({})", d.name, self.counts.of(v, &d.path));
        let r = ui.selectable_label(selected, text).on_hover_text(&d.path);
        if r.clicked() {
            self.set_scope(Scope::Folder(d.path.clone()));
        }
        r.context_menu(|ui| folder_menu(ui, &d.path, root, v, out));
    }

    fn node(&mut self, ui: &mut Ui, d: &Subdir, root: bool, v: &CoreView, out: &mut Vec<Command>) {
        if !d.has_children {
            ui.horizontal(|ui| {
                ui.add_space(ui.spacing().indent);
                self.label(ui, d, root, v, out);
            });
            return;
        }
        let id = ui.make_persistent_id(("folder", &d.path));
        let state =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let header = state.show_header(ui, |ui| self.label(ui, d, root, v, out));
        header.body(|ui| {
            let kids = self
                .subdirs
                .entry(d.path.clone())
                .or_insert_with(|| library::list_subdirs(&d.path).unwrap_or_default())
                .clone();
            for k in &kids {
                self.node(ui, k, false, v, out);
            }
        });
    }

    // ---- all tracks ------------------------------------------------------------------------

    /// *By analysis*, at the foot of the earshot library's pane: a list that opens
    /// onto each analysis status and how many tracks have it. Picking one lists only
    /// those (it sets the status column's filter). True when one was clicked.
    pub fn by_analysis(
        &mut self,
        ui: &mut Ui,
        v: &CoreView,
        table: &mut TableState,
        out: &mut Vec<Command>,
    ) -> bool {
        let id = ui.make_persistent_id("library-by-analysis");
        let state =
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        let mut toggled = false;
        let mut header = state.show_header(ui, |ui| {
            toggled = ui
                .selectable_label(false, RichText::new("By analysis").strong())
                .on_hover_text("Only the tracks with one analysis status")
                .clicked();
        });
        if toggled {
            header.toggle();
        }
        self.analysis_open = header.is_open();
        let mut picked = None;
        header.body(|ui| {
            let mut count = [0usize; Status::ALL.len()];
            for t in v.lib.tracks() {
                count[v.lib.status(t) as usize] += 1;
            }
            let all = self.scope == Scope::All;
            let only = only_status(table);
            for s in STATUSES {
                let text = format!("{}  ({})", s.label(), count[s as usize]);
                let r = ui
                    .selectable_label(all && only == Some(s), text)
                    .on_hover_text(format!(
                        "Only tracks whose status is \"{}\" (in a search: status:{})",
                        s.label(),
                        s.name()
                    ));
                self.outline(ui, &r, &AllRow::Status(s));
                if r.clicked() {
                    picked = Some(AllRow::Status(s));
                }
            }
        });
        let Some(row) = picked else { return false };
        self.show_row(&row, table, out);
        self.nav_cursor = Some(row);
        true
    }

    /// The top of the earshot library's pane: every track, then the duplicates and
    /// the History. True when one was clicked.
    pub fn all_tracks(
        &mut self,
        ui: &mut Ui,
        v: &CoreView,
        table: &mut TableState,
        out: &mut Vec<Command>,
    ) -> bool {
        let mut clicked = false;
        let all = self.scope == Scope::All;
        let mut picked = None;
        let r = ui.selectable_label(
            all && only_status(table).is_none(),
            format!("All tracks  ({})", v.lib.tracks().len()),
        );
        self.outline(ui, &r, &AllRow::All);
        if r.clicked() {
            picked = Some(AllRow::All);
        }
        ui.add_space(4.0);
        ui.label(RichText::new("LIBRARY").size(10.0).color(THEME.muted));
        let dups = match (&self.duplicates, self.scope == Scope::Duplicates) {
            (Some(g), true) => format!("Duplicates  ({})", g.len()),
            _ => "Duplicates".to_string(),
        };
        let r = ui
            .selectable_label(self.scope == Scope::Duplicates, dups)
            .on_hover_text("Tracks whose audio is the same as another's");
        self.outline(ui, &r, &AllRow::Duplicates);
        if r.clicked() {
            picked = Some(AllRow::Duplicates);
        }
        let r = ui
            .selectable_label(self.in_history(), "History")
            .on_hover_text("What was played, one run of the app at a time");
        self.outline(ui, &r, &AllRow::History);
        if r.clicked() {
            picked = Some(AllRow::History);
        }
        if self.in_history() {
            clicked |= self.sessions_list(ui);
        }
        if let Some(row) = picked {
            self.show_row(&row, table, out);
            self.nav_cursor = Some(row);
            clicked = true;
        }
        clicked
    }

    /// The browse knob's highlight, if it's on `row`.
    fn outline(&self, ui: &Ui, r: &egui::Response, row: &AllRow) {
        super::outline(
            ui,
            r,
            self.nav_cursor.as_ref() == Some(row),
            self.nav_scroll,
        );
    }

    /// The sessions under "History", newest first: when each started, and how many
    /// plays. True when one was clicked.
    fn sessions_list(&mut self, ui: &mut Ui) -> bool {
        let Some(sessions) = &self.sessions else {
            return false;
        };
        if sessions.is_empty() {
            ui.label(RichText::new("  Nothing played yet").color(THEME.muted));
            return false;
        }
        let shown = self.session().map(|s| s.id);
        let mut picked = None;
        for s in sessions {
            ui.horizontal(|ui| {
                ui.add_space(ui.spacing().indent);
                let text = format!("{}  ({})", s.label, s.tracks.len());
                let r = ui
                    .selectable_label(shown == Some(s.id), text)
                    .on_hover_text(plays(s.tracks.len()));
                super::outline(
                    ui,
                    &r,
                    self.nav_cursor == Some(AllRow::Session(s.id)),
                    self.nav_scroll,
                );
                if r.clicked() {
                    picked = Some(s.id);
                }
            });
        }
        if let Some(id) = picked {
            self.set_scope(Scope::History(Some(id)));
            self.nav_cursor = Some(AllRow::Session(id));
        }
        picked.is_some()
    }

    // ---- the track list ---------------------------------------------------------------------

    fn title(&self, v: &CoreView) -> String {
        match &self.scope {
            Scope::All => "All tracks".into(),
            Scope::Duplicates => "Duplicates".into(),
            Scope::History(_) => match self.session() {
                Some(s) => format!("Played {}", s.label),
                None => "History".into(),
            },
            // A bucket goes by the name the user gave it, not its bucket's or prefix's.
            Scope::Folder(f) => match self.buckets.iter().find(|(url, _)| url == f) {
                Some((_, name)) => name.clone(),
                None => f.rsplit(std::path::is_separator).next().unwrap_or(f).into(),
            },
            Scope::Collection(id) => v
                .collections
                .get(*id)
                .map_or_else(|| "(deleted)".into(), |c| c.name.clone()),
        }
    }

    /// Returns true when a row was clicked (so the list takes keyboard focus).
    pub fn list(
        &mut self,
        ui: &mut Ui,
        v: &CoreView,
        media: &mut Media,
        table: &mut TableState,
        out: &mut Vec<Command>,
    ) -> bool {
        // With buckets, All tracks shows which of their tracks are downloaded.
        if !self.buckets.is_empty() && self.scope == Scope::All {
            table.offer_download();
        }
        // The duplicates show which source each copy is in.
        if self.scope == Scope::Duplicates {
            table.offer_source();
        }
        self.refresh(v, table);
        // A playlist or crate's title says how many tracks are listed and how long
        // they play: `my playlist (30) 01:03:04`.
        let listed = match &self.scope {
            Scope::Collection(id) => v.collections.get(*id).is_some_and(|c| {
                matches!(
                    c.kind,
                    CollectionKind::Playlist | CollectionKind::Crate | CollectionKind::Smart
                )
            }),
            _ => false,
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.title(v)).strong());
            if listed && !self.scanning {
                let tracks: Vec<TrackId> = self.shown.iter().map(|r| r.track).collect();
                ui.label(
                    RichText::new(crate::ui::util::count_and_length(v.lib, &tracks))
                        .color(THEME.muted),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let n = self.unanalysed.len();
                let label = if n == 0 {
                    "All analysed".to_string()
                } else {
                    format!("Analyse all ({n})")
                };
                if ui
                    .add_enabled(n > 0, egui::Button::new(label))
                    .on_hover_text(
                        "The quick analysis (grid and key) of every track in this list \
                         that has no grid",
                    )
                    .clicked()
                {
                    out.push(LibraryCmd::QuickAnalyse(self.unanalysed.clone()).into());
                }
                let count = if self.scanning {
                    Some("scanning…".into())
                } else {
                    // (A playlist's count is by its title.)
                    (!listed).then(|| format!("{} tracks", self.shown.len()))
                };
                if let Some(count) = count {
                    ui.label(RichText::new(count).color(THEME.muted));
                }
                // Why the lists are shorter than they were.
                if let n @ 1.. = v.lib.hidden_count() {
                    // (In a few words where the list is narrow, beside a tool.)
                    let text = match ui.available_width() > 420.0 {
                        true => format!("☁ {n} hidden"),
                        false => format!("☁ {n}"),
                    };
                    ui.label(RichText::new(text).color(THEME.warn))
                        .on_hover_text(format!(
                            "{n} track{} in a bucket and not downloaded, so {} couldn't \
                             be loaded while this computer is offline. Back when it's online.",
                            if n == 1 { " is" } else { "s are" },
                            if n == 1 { "it" } else { "they" },
                        ));
                }
                let mut edit = egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search   bpm:120-126  key:8A  -tag:x  sort:-bpm   ( / )")
                    .desired_width(f32::INFINITY);
                if self.error.is_some() {
                    edit = edit.text_color(THEME.bad);
                }
                let mut search = ui.add(edit);
                if let Some(e) = &self.error {
                    search = search.on_hover_text(e);
                }
                if std::mem::take(&mut self.search_focus) {
                    search.request_focus();
                }
                if search.changed() {
                    self.set_search();
                }
            });
        });
        // The keys, to filter by (as the Camelot wheel does).
        self.strip = Some(super::camelot::key_strip(ui, table, self.reference_key));
        if self.scope == Scope::Duplicates {
            let text = match &self.duplicates {
                None => "Looking for tracks with the same audio…".to_string(),
                Some(g) if g.is_empty() => "No two tracks have the same audio.".to_string(),
                Some(g) => format!(
                    "{} with the same audio, one group after another. Right-click a \
                     track to show its file, or remove it from the library (the file \
                     stays on disk).",
                    match g.len() {
                        1 => "One group of tracks".to_string(),
                        n => format!("{n} groups of tracks"),
                    }
                ),
            };
            ui.label(RichText::new(text).color(THEME.muted));
        }
        if self.in_history()
            && let Some(s) = self.session()
        {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{}, in the order they played.",
                        plays(s.tracks.len())
                    ))
                    .color(THEME.muted),
                );
                if ui
                    .button("Save as playlist")
                    .on_hover_text("A new playlist of these tracks, in this order")
                    .clicked()
                {
                    out.push(
                        CollectionCmd::SavePlaylist {
                            name: format!("Played {}", s.label),
                            tracks: s.tracks.clone(),
                        }
                        .into(),
                    );
                }
            });
        }
        if let Scope::Collection(id) = self.scope
            && let Some(c) = v
                .collections
                .get(id)
                .filter(|c| c.kind == CollectionKind::Smart)
        {
            ui.horizontal(|ui| {
                let q = c.query.as_deref().unwrap_or("");
                ui.label(RichText::new("Smart:").color(THEME.muted));
                ui.label(RichText::new(if q.is_empty() { "(every track)" } else { q }).monospace());
                if ui
                    .add_enabled(
                        self.error.is_none() && !self.search.trim().is_empty(),
                        egui::Button::new("Use the search"),
                    )
                    .on_hover_text("Save the search as this smart playlist's query")
                    .clicked()
                {
                    out.push(CollectionCmd::SetQuery(id, self.search.trim().to_string()).into());
                    self.search.clear();
                    self.set_search();
                }
            });
        }
        self.refresh(v, table);
        self.reveal_step(ui, table);
        // Nothing in the library at all (tracks imported from another library count,
        // wherever their files are).
        if self.folders.is_empty() && !self.scanning && v.lib.tracks().is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("No library folders yet. Menu > Import > Folder...")
                        .color(THEME.muted),
                )
            });
            return false;
        }

        let ctrl = ui.input(|i| i.modifiers.command);
        if ctrl && ui.input(|i| i.key_pressed(egui::Key::A)) && !ui.ctx().wants_keyboard_input() {
            self.sel.select_all(&self.shown);
        }
        let viewing = self.collection();
        let order = self.reorder(v, table);
        let reorder = matches!(order, Some(Ok(())));
        let no_reorder = order.and_then(Result::err);
        let takes_drops = viewing
            .and_then(|id| v.collections.get(id))
            .is_some_and(|c| c.kind.takes_tracks());
        let shown = std::mem::take(&mut self.shown);
        let res = TrackTable {
            id: self.table_id,
            rows: &shown,
            state: table,
            available: self.view(v).available(),
            sel: &mut self.sel,
            origin: viewing.map_or(Origin::Library, Origin::Collection),
            viewing,
            row_height: 26.0,
            reorder,
            no_reorder,
            takes_drops,
            repeats: Some(&self.repeats),
            scores: None,
            scroll_to: self.scroll_to.take(),
            show_selection: true,
        }
        .show(ui, v, media, out);
        self.shown = shown;
        if self.want_top && !self.shown.is_empty() {
            self.want_top = false;
            self.sel = Selection::default();
            self.scroll_to = self.sel.move_focus(0, &self.shown);
            ui.ctx().request_repaint();
        }
        if let (Some((from, to)), Some(playlist)) = (res.moved, viewing) {
            out.push(CollectionCmd::MoveEntries { playlist, from, to }.into());
        }
        if let (Some((tracks, at)), Some(to)) = (res.dropped, viewing) {
            drop_into(to, tracks, at.filter(|_| reorder), v, out);
        }
        res.clicked
    }
}

/// "1 play" or "12 plays".
fn plays(n: usize) -> String {
    match n {
        1 => "1 play".into(),
        n => format!("{n} plays"),
    }
}

/// Tracks dropped on a collection's list: added, and in a playlist shown in its own
/// order, moved to where they were dropped.
fn drop_into(
    to: CollectionId,
    tracks: Vec<TrackId>,
    at: Option<usize>,
    v: &CoreView,
    out: &mut Vec<Command>,
) {
    let end = v.collections.get(to).map_or(0, |c| c.tracks.len());
    let cmd = match at.filter(|&a| a < end) {
        Some(at) => CollectionCmd::Insert {
            playlist: to,
            tracks,
            at,
        },
        None => CollectionCmd::AddTracks { to, tracks },
    };
    out.push(cmd.into());
}

/// Right-click on an Explorer folder: analyse what's in it, or stop scanning it.
fn folder_menu(ui: &mut Ui, path: &str, root: bool, v: &CoreView, out: &mut Vec<Command>) {
    let inside: Vec<_> = v
        .lib
        .tracks()
        .iter()
        .filter(|t| t.in_folder(path))
        .collect();
    let fresh: Vec<TrackId> = inside
        .iter()
        .filter(|t| !t.has_grid())
        .map(|t| t.id)
        .collect();
    let drifting: Vec<TrackId> = inside.iter().filter(|t| t.drifts).map(|t| t.id).collect();
    let all: Vec<TrackId> = inside.iter().map(|t| t.id).collect();
    // `None`: the quick analysis. Else the detailed one, following the tempo or not.
    let mut analyse = |ui: &mut Ui, tracks: Vec<TrackId>, dynamic: Option<bool>| {
        out.push(match dynamic {
            None => LibraryCmd::QuickAnalyse(tracks).into(),
            Some(dynamic) => LibraryCmd::Analyse {
                tracks,
                dynamic,
                asked: false,
            }
            .into(),
        });
        ui.close();
    };
    if ui
        .add_enabled(
            !fresh.is_empty(),
            egui::Button::new(format!("Analyse {} unanalysed tracks", fresh.len())),
        )
        .clicked()
    {
        analyse(ui, fresh, None);
    }
    if ui
        .button(format!("Analyse all {} tracks again", all.len()))
        .clicked()
    {
        analyse(ui, all.clone(), None);
    }
    if ui
        .button(format!(
            "{}: all {} tracks",
            super::tracks::DETAILED_CONSTANT,
            all.len()
        ))
        .clicked()
    {
        analyse(ui, all, Some(false));
    }
    if ui
        .add_enabled(
            !drifting.is_empty(),
            egui::Button::new(format!(
                "{}: {} drifting tracks",
                super::tracks::DETAILED_VARIABLE,
                drifting.len()
            )),
        )
        .clicked()
    {
        analyse(ui, drifting, Some(true));
    }
    if root {
        ui.separator();
        if ui.button("Remove from library").clicked() {
            out.push(LibraryCmd::RemoveRoot(path.to_string()).into());
            ui.close();
        }
    }
}

/// The rows of the Duplicates view with each group's copies next to each other: the
/// groups in the order their first copy comes in `shown` (so a sort orders the groups
/// by their best-placed copy), and the copies of a group in their order there too.
fn keep_groups_together(shown: &[TrackId], groups: &[Vec<TrackId>]) -> Vec<TrackId> {
    let group_of: HashMap<TrackId, usize> = groups
        .iter()
        .enumerate()
        .flat_map(|(g, ids)| ids.iter().map(move |id| (*id, g)))
        .collect();
    let mut order: Vec<usize> = Vec::new();
    let mut members: HashMap<usize, Vec<TrackId>> = HashMap::new();
    for id in shown {
        // (A track in no group, which can't happen, is a group of its own.)
        let g = group_of
            .get(id)
            .copied()
            .unwrap_or(usize::MAX - order.len());
        let m = members.entry(g).or_default();
        if m.is_empty() {
            order.push(g);
        }
        m.push(*id);
    }
    order
        .into_iter()
        .flat_map(|g| members.remove(&g).unwrap_or_default())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::keep_groups_together;

    #[test]
    fn a_sort_keeps_each_groups_copies_together() {
        let groups = vec![vec![1, 2], vec![3, 4, 5]];
        // Sorted so the groups interleave: 3 first, then 1, 5, 2, 4.
        assert_eq!(
            keep_groups_together(&[3, 1, 5, 2, 4], &groups),
            vec![3, 5, 4, 1, 2]
        );
        // A filter that leaves out some copies keeps the rest together.
        assert_eq!(keep_groups_together(&[4, 1, 3], &groups), vec![4, 3, 1]);
    }
}
