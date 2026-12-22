//! Bucket sources in the Sources pane (`core::bucket`): the S3-compatible buckets
//! added, each under the name the user gave it, and the window that adds one (or
//! changes one's name, service or key).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use egui::{RichText, TextEdit, Ui};

use super::browser::{FolderCounts, Scope};
use super::table::{ColumnId, TableState};
use crate::core::bucket::{Activity, BucketCmd, BucketForm, Scan};
use crate::core::command::Command;
use crate::core::index::LibraryCmd;
use crate::core::sources::{Source, SourceId};
use crate::core::track::Track;
use crate::core::view::Source as Pane;
use crate::ui::modals::show_fitted;
use crate::ui::panels::CoreView;
use crate::ui::theme::THEME;
use crate::ui::widgets::StackItem;
use crate::ui::widgets::{Button, Note, busy_line, muted};

/// The window's title: adding a bucket, or changing one.
const ADD: &str = "Add a bucket";
const EDIT: &str = "Edit bucket";

/// The window that adds or changes a bucket.
struct Dialog {
    /// The source being changed; `None`: a new one.
    source: Option<SourceId>,
    form: BucketForm,
    /// Sent, and waiting to hear whether the bucket could be listed.
    checking: bool,
    /// Why it couldn't be saved, last time.
    error: Option<String>,
}

/// What one browser shows of the buckets' panes. The buckets themselves
/// ([`BucketsUi`]) are shared by both browsers.
#[derive(Default)]
pub struct BucketView {
    /// The branches and folders open in each bucket's pane.
    open: HashSet<(SourceId, BucketRow)>,
    /// The row the browse knob is on, and whether it just moved (the pane brings it
    /// into view). A row clicked is the knob's too.
    pub nav_cursor: Option<(SourceId, BucketRow)>,
    pub nav_scroll: bool,
}

impl BucketView {
    /// Open or close a branch of a bucket's pane.
    pub fn set_open(&mut self, id: SourceId, row: BucketRow, open: bool) {
        match open {
            true => self.open.insert((id, row)),
            false => self.open.remove(&(id, row)),
        };
    }
}

#[derive(Default)]
pub struct BucketsUi {
    /// The bucket sources, by name.
    sources: Vec<Source>,
    dialog: Option<Dialog>,
    /// How each one's last read went: what it found, or why it failed.
    last: HashMap<SourceId, Result<Scan, String>>,
    /// The computer is offline: only downloaded tracks are listed.
    offline: bool,
    /// The folders of each bucket whose tree has been shown, as of a library
    /// revision ([`BucketsUi::folders`]).
    tree: HashMap<SourceId, (u64, std::rc::Rc<Vec<String>>)>,
    /// How many tracks each bucket and folder shown in the Storage tree has.
    counts: FolderCounts,
    /// The artists and genres of each bucket whose pane has been open, as of a
    /// library revision ([`BucketsUi::facets`]).
    facets: HashMap<SourceId, (u64, Rc<Facets>)>,
}

/// A row of a bucket's pane, for the browse knob. The branches (Artists, Genres,
/// Folders, and a folder with folders in it) open and close.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BucketRow {
    /// All its tracks.
    All,
    Artists,
    Artist(String),
    Genres,
    Genre(String),
    Folders,
    /// A folder, by its path under the bucket's root.
    Folder(String),
}

/// The browse knob in a bucket's folders ([`BucketsUi::folder_rows`]): which are
/// open, which it's on, and the ones whose arrow or name was clicked.
struct FolderNav<'a> {
    id: SourceId,
    open: &'a HashSet<(SourceId, BucketRow)>,
    cursor: Option<&'a BucketRow>,
    scroll: bool,
    toggled: &'a std::cell::RefCell<Vec<String>>,
}

/// What picking `pick` shows: the folder to list, with the column filters saying
/// which artist or genre (they show above the list, to be cleared there too).
fn apply(pick: Pick, root: &str, table: &mut TableState) -> Scope {
    table.pick_value(ColumnId::Artist, None);
    table.pick_value(ColumnId::Genre, None);
    Scope::Folder(match pick {
        Pick::Folder(f) => f,
        Pick::Artist(a) => {
            table.pick_value(ColumnId::Artist, Some(a));
            root.to_string()
        }
        Pick::Genre(g) => {
            table.pick_value(ColumnId::Genre, Some(g));
            root.to_string()
        }
    })
}

/// A bucket's artists and genres, each with how many of its tracks have it: its
/// pane's Artists and Genres branches.
#[derive(Debug, Default, PartialEq)]
struct Facets {
    artists: Vec<(String, usize)>,
    genres: Vec<(String, usize)>,
}

/// A track's genres or artists: several are joined with ";".
fn each(values: &str) -> impl Iterator<Item = &str> {
    values.split(';').map(str::trim).filter(|v| !v.is_empty())
}

/// [`Facets`] of `tracks`. Values that differ only in case are one, under the
/// spelling seen first.
fn facets<'a>(tracks: impl Iterator<Item = &'a Track>) -> Facets {
    let mut a: HashMap<String, (String, usize)> = HashMap::new();
    let mut g: HashMap<String, (String, usize)> = HashMap::new();
    let count = |map: &mut HashMap<String, (String, usize)>, value: &str| {
        map.entry(value.to_lowercase())
            .or_insert_with(|| (value.to_string(), 0))
            .1 += 1;
    };
    for t in tracks {
        // Each of a track's artists and genres; one tagged twice counts once.
        for (values, map) in [(&t.artist, &mut a), (&t.genre, &mut g)] {
            let mut seen = HashSet::new();
            for v in each(values) {
                if seen.insert(v.to_lowercase()) {
                    count(map, v);
                }
            }
        }
    }
    let sorted = |map: HashMap<String, (String, usize)>| {
        let mut v: Vec<(String, usize)> = map.into_values().collect();
        v.sort_by_cached_key(|(name, _)| name.to_lowercase());
        v
    };
    Facets {
        artists: sorted(a),
        genres: sorted(g),
    }
}

/// A row picked in a bucket's tree: one at a time.
enum Pick {
    /// Everything in a folder (the bucket's root: all its tracks).
    Folder(String),
    Artist(String),
    Genre(String),
}

/// A branch of the tree, `open` or not: its `title` (or its arrow) opens and closes
/// it. `cursor`: the browse knob is on it (and `scroll`: just got there). Returns
/// whether it was clicked: the caller keeps which are open.
fn branch(
    ui: &mut Ui,
    id: egui::Id,
    title: &str,
    open: bool,
    (cursor, scroll): (bool, bool),
    body: impl FnOnce(&mut Ui),
) -> bool {
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    state.set_open(open);
    let mut clicked = false;
    let header = state.show_header(ui, |ui| {
        let r = ui.selectable_label(false, title);
        super::outline(ui, &r, cursor, scroll);
        clicked = r.clicked();
    });
    let (arrow, _, _) = header.body(body);
    clicked || arrow.clicked()
}

/// A branch's rows: each of `values` with its count, `picked` (lowercased) shown
/// picked. `cursor`: the one the browse knob is on (and `scroll`: just got there).
/// Returns the one clicked.
fn value_rows(
    ui: &mut Ui,
    values: &[(String, usize)],
    picked: &HashSet<String>,
    (cursor, scroll): (Option<&str>, bool),
    none: &str,
) -> Option<String> {
    if values.is_empty() {
        muted(ui, none);
    }
    let mut out = None;
    for (value, n) in values {
        let on = picked.contains(&value.to_lowercase());
        let r = ui.selectable_label(on, format!("{value}  ({n})"));
        super::outline(ui, &r, cursor == Some(value.as_str()), scroll);
        if r.clicked() {
            out = Some(value.clone());
        }
    }
    out
}

impl BucketsUi {
    /// Every source, whenever they change: the buckets among them are listed.
    pub fn set_sources(&mut self, sources: &[Source]) {
        self.sources = sources
            .iter()
            .filter(|s| s.kind.is_bucket() && s.enabled)
            .cloned()
            .collect();
        // By the names the user gave them (not their URLs, as the Store lists them).
        self.sources.sort_by_key(|s| (s.name.to_lowercase(), s.id));
        self.last
            .retain(|id, _| self.sources.iter().any(|s| s.id == *id));
    }

    /// Whether there are any (the collections' menus then offer to keep them offline).
    pub fn any(&self) -> bool {
        !self.sources.is_empty()
    }

    /// The computer went offline, or is online again.
    pub fn set_online(&mut self, online: bool) {
        self.offline = !online;
    }

    /// A bucket has been read through, or couldn't be: what its pane says of that.
    /// (Whether one is being read now, and what's waiting to go up to it, are the
    /// app's to say: `bucket::Activity`, in the `CoreView`.)
    pub fn scanned(&mut self, source: SourceId, result: &Result<Scan, String>) {
        self.last.insert(source, result.clone());
    }

    /// The bucket in the window was saved (the window closes), or couldn't be (it
    /// says why).
    pub fn saved(&mut self, result: &Result<SourceId, String>) {
        match (result, &mut self.dialog) {
            (Ok(_), _) => self.dialog = None,
            (Err(e), Some(d)) => {
                d.checking = false;
                d.error = Some(e.clone());
            }
            (Err(_), None) => {}
        }
    }

    /// Open the window to add a bucket.
    pub fn add(&mut self) {
        self.dialog = Some(Dialog {
            source: None,
            form: BucketForm::default(),
            checking: false,
            error: None,
        });
    }

    #[cfg(test)]
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// The bucket sources' icons for the left icon stack: one each, by the first
    /// letters of the name the user gave it (as the DJ programs have "RB", "MX").
    pub fn stack_items(&self, now: &Activity) -> Vec<StackItem<Pane>> {
        self.sources
            .iter()
            .enumerate()
            .map(|(i, s)| StackItem {
                id: Pane::Bucket(s.id),
                icon: Cow::Owned(initials(&s.name)),
                tip: Cow::Owned(match now.waiting(s.id) {
                    0 => format!("{}: a bucket", s.name),
                    n => format!("{}: a bucket. {} waiting to be uploaded", s.name, tracks(n)),
                }),
                enabled: true,
                // Reading it through now; else, changes waiting to go up to it.
                light: match now.waiting(s.id) {
                    _ if now.is_scanning(s.id) => Some(THEME.warn),
                    0 => None,
                    _ => Some(THEME.accent),
                },
                gap: i == 0,
                menu: true,
            })
            .collect()
    }

    /// The bucket a pane shows is gone (removed).
    pub fn pane_gone(&self, id: SourceId) -> bool {
        !self.sources.iter().any(|s| s.id == id)
    }

    /// What can be done to a bucket: its icon's right-click menu.
    pub fn menu(&mut self, ui: &mut Ui, id: SourceId, out: &mut Vec<Command>) {
        let Some(s) = self.sources.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        if ui.button("Read again").clicked() {
            out.push(BucketCmd::Scan(s.id).into());
            ui.close();
        }
        if ui.button("Edit…").clicked() {
            self.edit(&s);
            ui.close();
        }
        ui.separator();
        if ui.button("Remove").on_hover_text(REMOVE_TIP).clicked() {
            out.push(LibraryCmd::RemoveSource(s.id).into());
            ui.close();
        }
    }

    /// Open the window to change a bucket's name, service or key.
    pub fn edit(&mut self, s: &Source) {
        self.dialog = Some(Dialog {
            source: Some(s.id),
            form: BucketForm::of(s),
            checking: false,
            error: None,
        });
    }

    /// The Manage pane's Buckets section: just the button that adds one. Each bucket
    /// added has an icon of its own in the stack.
    pub fn manage(&mut self, ui: &mut Ui) {
        if ui
            .button("Add a bucket…")
            .on_hover_text("Amazon S3, Cloudflare R2, Backblaze B2, Wasabi, MinIO")
            .clicked()
        {
            self.add();
        }
        muted(ui, "Each bucket gets an icon of its own on the left.");
    }

    /// The buckets in the earshot library's Storage tree, after *Local*: each by its
    /// name, with its folders inside it. Picking a bucket lists all its tracks, a
    /// folder those in it. Returns the scope picked, if one was.
    pub fn storage(&mut self, ui: &mut Ui, v: &CoreView, scope: &Scope) -> Option<Scope> {
        let mut picked = None;
        for s in self.sources.clone() {
            let Some(root) = s.bucket_url() else { continue };
            let whole = matches!(scope, Scope::Folder(f) if *f == root);
            let name = format!("{}  ({})", s.name, self.counts.of(v, &root));
            let folders = self.folders(&s, &root, v);
            let mut label = |ui: &mut Ui| {
                let r = ui
                    .selectable_label(whole, RichText::new(&name).strong())
                    .on_hover_text(format!("A bucket: {root}"));
                if r.clicked() {
                    picked = Some(Scope::Folder(root.clone()));
                }
            };
            // No folders in it: nothing to open, so no arrow.
            if folders.is_empty() {
                ui.horizontal(|ui| {
                    ui.add_space(ui.spacing().indent);
                    label(ui);
                });
                continue;
            }
            let id = ui.make_persistent_id(("storage-bucket", s.id));
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
                .show_header(ui, label)
                .body(|ui| {
                    let mut counts = std::mem::take(&mut self.counts);
                    let count = &mut |url: &str| Some(counts.of(v, url));
                    self.folder_rows(ui, &root, "", &folders, scope, count, &mut picked, None);
                    self.counts = counts;
                });
        }
        picked
    }

    /// A bucket's own pane: what it is, how much of it is downloaded, what can be
    /// done to it, and its folders (picking one narrows the list to it). Returns
    /// the scope picked, if one was.
    #[allow(clippy::too_many_arguments)]
    pub fn pane(
        &mut self,
        view: &mut BucketView,
        ui: &mut Ui,
        id: SourceId,
        v: &CoreView,
        scope: &Scope,
        table: &mut TableState,
        out: &mut Vec<Command>,
    ) -> Option<Scope> {
        let s = self.sources.iter().find(|s| s.id == id).cloned()?;
        let root = s.bucket_url()?;
        let mut picked = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.label(RichText::new(&s.name).strong().size(14.0));
                let endpoint = s
                    .config
                    .s3
                    .as_ref()
                    .and_then(|c| c.endpoint.clone())
                    .unwrap_or_else(|| "Amazon S3".into());
                muted(ui, &root).on_hover_text(endpoint);
                // Its tracks, and how many of them are downloaded.
                // (One that's also a file on this computer is played from there, and
                // needs no download.)
                let (mut all, mut here, mut local) = (0, 0, 0);
                for t in v.lib.tracks().iter().filter(|t| t.in_folder(&root)) {
                    all += 1;
                    match v.lib.downloaded(t.id) {
                        Some(true) => here += 1,
                        Some(false) => {}
                        None => local += 1,
                    }
                }
                muted(
                    ui,
                    match local {
                        0 => format!("{}, {here} downloaded", tracks(all)),
                        n => format!(
                            "{}, {here} downloaded, {n} on this computer too",
                            tracks(all)
                        ),
                    },
                );
                if let n @ 1.. = v.buckets.waiting(s.id) {
                    muted(ui, format!("{} waiting to be uploaded", tracks(n))).on_hover_text(
                        "earshot wrote their tags here; each goes up to the bucket once \
                         it has been left alone for half a minute and is off the decks",
                    );
                }
                ui.add_space(4.0);
                if self.offline {
                    ui.add(
                        Note::warning(
                            "This computer is offline: only the tracks already downloaded \
                             are listed. The rest are back when it's online.",
                        )
                        .small(),
                    );
                }
                if v.buckets.is_scanning(s.id) {
                    busy_line(ui, "", "Reading…");
                } else {
                    match self.last.get(&s.id) {
                        Some(Err(e)) => {
                            ui.add(Note::danger(e).small());
                        }
                        Some(Ok(scan)) if scan.failed > 0 => {
                            ui.add(
                                Note::warning(format!(
                                    "{} couldn't be read; Read again to try them",
                                    tracks(scan.failed)
                                ))
                                .small(),
                            );
                        }
                        _ => {}
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("Read again")
                        .on_hover_text("List the bucket, and read what's new or changed")
                        .clicked()
                    {
                        out.push(BucketCmd::Scan(s.id).into());
                    }
                    if ui.button("Edit…").clicked() {
                        self.edit(&s);
                    }
                    if ui.button("Remove").on_hover_text(REMOVE_TIP).clicked() {
                        out.push(LibraryCmd::RemoveSource(s.id).into());
                    }
                });
                ui.add_space(8.0);
                // One tree, one row picked at a time: all its tracks, an artist's, a
                // genre's, or a folder's.
                let lower = |c| -> HashSet<String> {
                    table.values(c).iter().map(|v| v.to_lowercase()).collect()
                };
                let (artists, genres) = (lower(ColumnId::Artist), lower(ColumnId::Genre));
                let by_value = !artists.is_empty() || !genres.is_empty();
                let whole = matches!(scope, Scope::Folder(f) if *f == root);
                // Picked by artist or genre, the folders show nothing picked.
                let (none, folder_scope) = (HashSet::new(), Scope::All);
                let (artists, genres, scope) = if by_value && whole {
                    (&artists, &genres, &folder_scope)
                } else {
                    (&none, &none, scope)
                };
                let facets = self.facets(&s, &root, v);
                let folders = self.folders(&s, &root, v);
                let mut pick: Option<(BucketRow, Pick)> = None;
                // The knob's row, and the branches open (and those clicked).
                let cursor = view.nav_cursor.clone().filter(|c| c.0 == s.id).map(|c| c.1);
                let scroll = view.nav_scroll;
                let on = |row: &BucketRow| (cursor.as_ref() == Some(row), scroll);
                let open = |row: BucketRow| view.open.contains(&(s.id, row));
                let mut toggled: Vec<BucketRow> = vec![];
                let r = ui.selectable_label(whole && !by_value, format!("All tracks  ({all})"));
                let (here, _) = on(&BucketRow::All);
                super::outline(ui, &r, here, scroll);
                if r.clicked() {
                    pick = Some((BucketRow::All, Pick::Folder(root.clone())));
                }
                let artist = match &cursor {
                    Some(BucketRow::Artist(a)) => Some(a.as_str()),
                    _ => None,
                };
                if branch(
                    ui,
                    ui.make_persistent_id(("bucket-artists", s.id)),
                    &format!("Artists  ({})", facets.artists.len()),
                    open(BucketRow::Artists),
                    on(&BucketRow::Artists),
                    |ui| {
                        let none = "None of its tracks are tagged with an artist.";
                        let at = (artist, scroll);
                        if let Some(a) = value_rows(ui, &facets.artists, artists, at, none) {
                            pick = Some((BucketRow::Artist(a.clone()), Pick::Artist(a)));
                        }
                    },
                ) {
                    toggled.push(BucketRow::Artists);
                }
                let genre = match &cursor {
                    Some(BucketRow::Genre(g)) => Some(g.as_str()),
                    _ => None,
                };
                if branch(
                    ui,
                    ui.make_persistent_id(("bucket-genres", s.id)),
                    &format!("Genres  ({})", facets.genres.len()),
                    open(BucketRow::Genres),
                    on(&BucketRow::Genres),
                    |ui| {
                        let none = "None of its tracks are tagged with a genre.";
                        let at = (genre, scroll);
                        if let Some(g) = value_rows(ui, &facets.genres, genres, at, none) {
                            pick = Some((BucketRow::Genre(g.clone()), Pick::Genre(g)));
                        }
                    },
                ) {
                    toggled.push(BucketRow::Genres);
                }
                if !folders.is_empty() {
                    let mut folder = None;
                    let clicked = std::cell::RefCell::new(vec![]);
                    let nav = FolderNav {
                        id: s.id,
                        open: &view.open,
                        cursor: cursor.as_ref(),
                        scroll,
                        toggled: &clicked,
                    };
                    if branch(
                        ui,
                        ui.make_persistent_id(("bucket-folders", s.id)),
                        "Folders",
                        open(BucketRow::Folders),
                        on(&BucketRow::Folders),
                        |ui| {
                            self.folder_rows(
                                ui,
                                &root,
                                "",
                                &folders,
                                scope,
                                &mut |_| None,
                                &mut folder,
                                Some(&nav),
                            )
                        },
                    ) {
                        toggled.push(BucketRow::Folders);
                    }
                    toggled.extend(clicked.into_inner().into_iter().map(BucketRow::Folder));
                    if let Some(Scope::Folder(f)) = folder {
                        let under = f.strip_prefix(&format!("{root}/")).unwrap_or(&f);
                        pick = Some((BucketRow::Folder(under.to_string()), Pick::Folder(f)));
                    }
                }
                for row in toggled {
                    let key = (s.id, row);
                    if !view.open.remove(&key) {
                        view.open.insert(key);
                    }
                }
                // A row clicked shows what it lists, and the knob is there.
                if let Some((row, p)) = pick {
                    picked = Some(apply(p, &root, table));
                    view.nav_cursor = Some((s.id, row));
                }
            });
        picked
    }

    /// A bucket's pane's rows for the browse knob, top to bottom: each with the
    /// branch it's in, and whether it's a branch itself (it opens onto its rows).
    /// As the pane last drew them: none before it has.
    pub fn nav_rows(
        &self,
        view: &BucketView,
        id: SourceId,
    ) -> Vec<(BucketRow, Option<BucketRow>, bool)> {
        let Some((_, facets)) = self.facets.get(&id) else {
            return vec![];
        };
        let open = |row: &BucketRow| view.open.contains(&(id, row.clone()));
        let mut rows = vec![(BucketRow::All, None, false)];
        let branches = [
            (
                BucketRow::Artists,
                &facets.artists,
                BucketRow::Artist as fn(String) -> BucketRow,
            ),
            (BucketRow::Genres, &facets.genres, BucketRow::Genre),
        ];
        for (branch, values, row) in branches {
            rows.push((branch.clone(), None, true));
            if open(&branch) {
                let inside = values
                    .iter()
                    .map(|(v, _)| (row(v.clone()), Some(branch.clone()), false));
                rows.extend(inside);
            }
        }
        let folders = self.tree.get(&id).map(|t| t.1.clone()).unwrap_or_default();
        if !folders.is_empty() {
            rows.push((BucketRow::Folders, None, true));
            if open(&BucketRow::Folders) {
                // (Sorted, so a folder's own come straight after it.)
                for f in folders.iter() {
                    let parent = f.rsplit_once('/').map(|(p, _)| p);
                    // Shown only if every folder above it is open.
                    let mut above = parent;
                    let mut shown = true;
                    while let Some(p) = above {
                        shown &= open(&BucketRow::Folder(p.to_string()));
                        above = p.rsplit_once('/').map(|(p, _)| p);
                    }
                    if !shown {
                        continue;
                    }
                    let prefix = format!("{f}/");
                    let has_children = folders.iter().any(|o| o.starts_with(&prefix));
                    let within = parent.map_or(BucketRow::Folders, |p| BucketRow::Folder(p.into()));
                    rows.push((BucketRow::Folder(f.clone()), Some(within), has_children));
                }
            }
        }
        rows
    }

    /// Show what a row of a bucket's pane lists, as clicking it does: the scope to
    /// list, if it lists anything (a branch only opens).
    pub fn show_row(&self, id: SourceId, row: &BucketRow, table: &mut TableState) -> Option<Scope> {
        let root = self.sources.iter().find(|s| s.id == id)?.bucket_url()?;
        let pick = match row {
            BucketRow::All => Pick::Folder(root.clone()),
            BucketRow::Artist(a) => Pick::Artist(a.clone()),
            BucketRow::Genre(g) => Pick::Genre(g.clone()),
            BucketRow::Folder(f) => Pick::Folder(format!("{root}/{f}")),
            BucketRow::Artists | BucketRow::Genres | BucketRow::Folders => return None,
        };
        Some(apply(pick, &root, table))
    }

    /// The bucket's [`Facets`]: worked out again only when the library changes.
    fn facets(&mut self, s: &Source, root: &str, v: &CoreView) -> Rc<Facets> {
        let rev = v.lib.rev();
        if let Some((at, f)) = self.facets.get(&s.id)
            && *at == rev
        {
            return f.clone();
        }
        let f = Rc::new(facets(v.lib.tracks().iter().filter(|t| t.in_folder(root))));
        self.facets.insert(s.id, (rev, f.clone()));
        f
    }

    /// The folders in a bucket (each key's, and their parents'), relative to its
    /// root and sorted: worked out again only when the library changes.
    fn folders(&mut self, s: &Source, root: &str, v: &CoreView) -> std::rc::Rc<Vec<String>> {
        let rev = v.lib.rev();
        if let Some((at, folders)) = self.tree.get(&s.id)
            && *at == rev
        {
            return folders.clone();
        }
        let mut set = std::collections::BTreeSet::new();
        for t in v.lib.tracks() {
            let Some(key) = t.path_in(root) else {
                continue;
            };
            // Every folder above the file.
            let mut dir = key;
            while let Some((parent, _)) = dir.rsplit_once('/') {
                if !set.insert(parent.to_string()) {
                    break;
                }
                dir = parent;
            }
        }
        let folders = std::rc::Rc::new(set.into_iter().collect::<Vec<_>>());
        self.tree.insert(s.id, (rev, folders.clone()));
        folders
    }

    /// The folders directly in `parent` ("" for the bucket's root), each with its own
    /// inside it, and with how many tracks it has where `count` says (by its URL).
    #[allow(clippy::too_many_arguments)]
    fn folder_rows(
        &self,
        ui: &mut Ui,
        root: &str,
        parent: &str,
        folders: &[String],
        scope: &Scope,
        count: &mut dyn FnMut(&str) -> Option<usize>,
        picked: &mut Option<Scope>,
        nav: Option<&FolderNav>,
    ) {
        let children = folders.iter().filter(|f| match f.rsplit_once('/') {
            Some((p, _)) => p == parent,
            None => parent.is_empty(),
        });
        for f in children {
            let name = f.rsplit('/').next().unwrap_or(f);
            let url = format!("{root}/{f}");
            let selected = matches!(scope, Scope::Folder(s) if *s == url);
            let prefix = format!("{f}/");
            let has_children = folders.iter().any(|o| o.starts_with(&prefix));
            let text = match count(&url) {
                Some(n) => format!("{name}  ({n})"),
                None => name.to_string(),
            };
            let row = BucketRow::Folder(f.clone());
            let mut label = |ui: &mut Ui| {
                let r = ui.selectable_label(selected, &text).on_hover_text(&url);
                if let Some(nav) = nav {
                    super::outline(ui, &r, nav.cursor == Some(&row), nav.scroll);
                }
                if r.clicked() {
                    *picked = Some(Scope::Folder(url.clone()));
                }
            };
            if !has_children {
                ui.horizontal(|ui| {
                    ui.add_space(ui.spacing().indent);
                    label(ui);
                });
                continue;
            }
            let id = ui.make_persistent_id(("bucket-folder", &url));
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                false,
            );
            // In a bucket's pane, which are open is kept here (the knob opens them
            // too); in the Storage tree, by the tree itself.
            if let Some(nav) = nav {
                state.set_open(nav.open.contains(&(nav.id, row.clone())));
            }
            let (arrow, _, _) = state
                .show_header(ui, label)
                .body(|ui| self.folder_rows(ui, root, f, folders, scope, count, picked, nav));
            if let Some(nav) = nav
                && arrow.clicked()
            {
                nav.toggled.borrow_mut().push(f.clone());
            }
        }
    }

    /// The window that adds or changes a bucket, while it's open.
    pub fn window(&mut self, ctx: &egui::Context, out: &mut Vec<Command>) {
        let Some(d) = &mut self.dialog else { return };
        let new = d.source.is_none();
        let mut open = true;
        let mut close = false;
        show_fitted(
            ctx,
            egui::Window::new(if new { ADD } else { EDIT })
                // In the middle of the app, clear of the pane it was opened from.
                .pivot(egui::Align2::CENTER_CENTER)
                .default_pos(ctx.content_rect().center())
                .open(&mut open)
                .resizable(false)
                .collapsible(false),
            |ui| {
                ui.set_width(420.0);
                ui.add_enabled_ui(!d.checking, |ui| {
                    fields(ui, &mut d.form, new);
                    ui.add_space(6.0);
                    ui.checkbox(&mut d.form.writable, WRITABLE).on_hover_text(
                        "Off: earshot only lists the bucket and downloads from it. On: \
                         what earshot writes into a downloaded track's tags (its key, \
                         BPM, what you set in Edit metadata…, and its audio hash, so \
                         another computer knows the track without downloading it) is \
                         uploaded over the track in the bucket, by itself.",
                    );
                });
                ui.add_space(6.0);
                muted(
                    ui,
                    if d.form.writable {
                        "This needs a key that can write (put and delete objects); it's \
                         checked when you save. Tracks are replaced in the bucket: \
                         there's no undo there unless the bucket keeps versions. The key \
                         is kept in the system keychain, not in earshot's library."
                    } else {
                        "A read-only key is enough: earshot only lists and downloads. The \
                         key is kept in the system keychain, not in earshot's library."
                    },
                );
                if let Some(e) = &d.error {
                    ui.add_space(4.0);
                    ui.add(Note::danger(e));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let problem = d.form.problem(new);
                    let go = ui
                        .add_enabled(
                            !d.checking && problem.is_none(),
                            Button::new(if new { "Add" } else { "Save" }),
                        )
                        .on_disabled_hover_text(problem.unwrap_or("Checking…"));
                    if go.clicked() {
                        d.checking = true;
                        d.error = None;
                        out.push(
                            BucketCmd::Save {
                                form: d.form.clone(),
                                source: d.source,
                            }
                            .into(),
                        );
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    if d.checking {
                        busy_line(ui, "", "Checking the bucket…");
                    }
                });
            },
        );
        if !open || close {
            self.dialog = None;
        }
    }
}

/// The switch that lets earshot write to a bucket (`S3Config::writable`).
pub const WRITABLE: &str = "Let earshot change this bucket";

/// What removing a bucket does, for its buttons' hover text.
const REMOVE_TIP: &str = "Its tracks leave the library, its downloads are deleted and its \
                          access key is forgotten. Nothing in the bucket is touched.";

/// A bucket's icon: the first letters of the first two words of its name ("Gig box":
/// "GB"), or of its one word ("Archive": "AR").
fn initials(name: &str) -> String {
    let mut words = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    let letters: String = match (words.next(), words.next()) {
        (Some(a), Some(b)) => a.chars().take(1).chain(b.chars().take(1)).collect(),
        (Some(a), None) => a.chars().take(2).collect(),
        _ => "S3".into(),
    };
    letters.to_uppercase()
}

/// "1 track", "3 tracks".
fn tracks(n: usize) -> String {
    format!("{n} track{}", if n == 1 { "" } else { "s" })
}

/// The window's fields. A bucket being changed keeps its bucket and prefix (another
/// would be another source), and its key unless a new one is typed.
fn fields(ui: &mut Ui, f: &mut BucketForm, new: bool) {
    let row = |ui: &mut Ui, label: &str, add: &mut dyn FnMut(&mut Ui)| {
        ui.label(label);
        add(ui);
        ui.end_row();
    };
    let text = |ui: &mut Ui, value: &mut String, hint: &str| {
        ui.add(
            TextEdit::singleline(value)
                .hint_text(hint)
                .desired_width(280.0),
        );
    };
    egui::Grid::new("bucket-form")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            row(ui, "Name", &mut |ui| {
                text(ui, &mut f.name, "what to call it here (the bucket's name)")
            });
            row(ui, "Endpoint", &mut |ui| {
                text(
                    ui,
                    &mut f.endpoint,
                    "blank for Amazon S3; else the service's URL",
                )
            });
            row(ui, "Region", &mut |ui| {
                text(ui, &mut f.region, "us-east-1; auto for Cloudflare R2")
            });
            row(ui, "Bucket", &mut |ui| {
                ui.add_enabled_ui(new, |ui| text(ui, &mut f.bucket, "its name"));
            });
            row(ui, "Prefix", &mut |ui| {
                ui.add_enabled_ui(new, |ui| {
                    text(ui, &mut f.prefix, "a folder in it (optional)")
                });
            });
            row(ui, "Access key ID", &mut |ui| {
                text(ui, &mut f.access_key_id, if new { "" } else { "unchanged" })
            });
            row(ui, "Secret access key", &mut |ui| {
                ui.add(
                    TextEdit::singleline(&mut f.secret_access_key)
                        .password(true)
                        .hint_text(if new { "" } else { "unchanged" })
                        .desired_width(280.0),
                );
            });
        });
    muted(
        ui,
        "Cloudflare R2's endpoint is https://<account id>.r2.cloudflarestorage.com.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::track::lib_track;

    fn track(id: i64, artist: &str, genre: &str) -> Track {
        let mut l = lib_track(id, &format!("t{id}"), artist);
        l.genre = genre.into();
        Track::new(l)
    }

    #[test]
    fn facets_count_artists_and_genres() {
        // (Several artists or genres on a track are each counted.)
        let tracks = [
            track(1, "Daft", "House; Techno"),
            track(2, "daft", "house"),
            track(3, "Someone", "Techno;Ambient; Techno"),
            track(4, "", ""),
            track(5, "Someone;Guest; someone", ""),
        ];
        let owned = |v: &[(&str, usize)]| {
            v.iter()
                .map(|(s, n)| (s.to_string(), *n))
                .collect::<Vec<_>>()
        };
        // Case folded, under the first spelling; untagged left out; a genre tagged
        // twice on one track counts once.
        let f = facets(tracks.iter());
        assert_eq!(
            f.artists,
            owned(&[("Daft", 2), ("Guest", 1), ("Someone", 2)])
        );
        assert_eq!(
            f.genres,
            owned(&[("Ambient", 1), ("House", 2), ("Techno", 2)])
        );
    }
}
