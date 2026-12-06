//! The library: one component, the same in both modes (and beside the Flow canvas).
//! An icon stack on the left picks the source (what we're operating on: earshot's
//! library, playlists, crates, Flows, other libraries), shown in the pane
//! beside it; the track table fills the middle; an icon stack on the right opens
//! side panes such as the suggestions.
//!
//! One list has focus at a time ([`LibraryPane::focused_pane`]), each with its own
//! selection: the keyboard and the controller's browse knob move through it, "load
//! selected" loads from it, and the suggestions' *Selected* follows it.
//!
//! The browse knob reaches every pane, left to right ([`Level`]): the sources (the
//! icon stack), the source's tree (its folders, playlists, crates and Flows), the
//! track list, then the suggestions. Turning it moves the highlight within one;
//! Next (pressing it) goes into what's highlighted (a source's tree, a folder's
//! contents, a playlist's tracks) and Prev comes back out (closing the folder).
//! Whatever is highlighted shows straight away. A Flow, Manage and the other
//! libraries' panes are as far as it goes: there only Prev does anything.
//!
//! Shared pieces for other panels: [`table::TrackTable`] (any list of tracks),
//! [`drag::DragPayload`] (dragging tracks and collections, with a ghost),
//! [`tracks::track_menu`] (the one right-click menu).
//!
//! The other sources (DJ programs' libraries, USB sticks, Manage) come after
//! [`VIEWS`], from `external::panes`. To add a view of earshot's library: a variant
//! of `core::view::Source`, an item in [`VIEWS`], and an arm in
//! [`LibraryPane::source`]. A side pane: a variant of `core::view::Aside`, an
//! item in [`ASIDES`] and an arm in [`LibraryPane::aside`].

pub mod browser;
pub mod buckets;
pub mod camelot;
pub mod collections;
pub mod drag;
pub mod external;
pub mod filters;
pub mod rows;
pub mod suggest;
pub mod table;
pub mod tracks;

use egui::{RichText, Ui};

use self::browser::{AllRow, LibraryUi, Scope};
use self::collections::{CollectionsUi, TreeCtx};
use self::external::{ExternalUi, Middle, NodeKey};
use self::filters::Filters;
use self::suggest::SuggestUi;
use self::table::{TableView, Tables};
use self::tracks::Media;
use super::flow::{FlowUi, GridFilter, GridList};
use super::{Cx, Panel, RightPanes, drag_to_resize};
use crate::core::collections::{CollectionCmd, CollectionId, CollectionKind, Collections, Section};
use crate::core::command::{Command, ViewCmd};
use crate::core::external::NodePath;
use crate::core::outside::is_outside;
use crate::core::sources::SourceId;
use crate::core::track::TrackId;
use crate::core::view::{Aside, Pane, Region, Source};
use crate::ui::flex::{self, Flex, Tui, leaf, row};
use crate::ui::layout::{
    ASIDE_MIN_W, BESIDE_MIN_W, Edge, PANE_MAX_SHARE, SOURCE_MIN_W, TABLE_MIN_W,
};
use crate::ui::widgets::{Opens, StackItem, icon_stack_with_menu};

/// The left icon stack's views of earshot's own library (the other sources follow).
const VIEWS: [StackItem<Source>; 4] = [
    StackItem::new(Source::AllTracks, "🎵", "earshot library"),
    StackItem::new(Source::Playlists, "☰", "Playlists and smart playlists"),
    StackItem::new(Source::Crates, "📦", "Crates"),
    StackItem::new(Source::Flows, "🔀", "Flows: sets planned on a canvas"),
];

/// The right icon stack.
const ASIDES: [StackItem<Aside>; 2] = [
    StackItem::new(
        Aside::Suggestions,
        "💡",
        "Suggestions: what could play next",
    ),
    StackItem::new(Aside::Camelot, "🎡", CAMELOT_TIP),
];

/// The Camelot pane's icon's tooltip.
pub const CAMELOT_TIP: &str = "Camelot wheel: the playing key, the mixes from it, and a key filter";

/// The list a track was loaded from, so "Show in library" can go back to it: the
/// same file can be in many lists.
#[derive(Clone, Debug, PartialEq)]
pub enum LoadedFrom {
    /// The track list: the left pane that was open, and what the list showed.
    List {
        source: Option<Source>,
        scope: Scope,
    },
    /// Another library's list (a DJ program's, or one on a USB stick): the left
    /// pane, the library and the playlist or folder in it (`None`: all its tracks).
    Elsewhere {
        pane: Source,
        library: SourceId,
        node: Option<NodePath>,
    },
}

/// Where the browse knob is (see the module's notes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    /// The left icon stack.
    Sources,
    /// The source's tree, on [`LibraryPane::tree_cursor`].
    Tree,
    /// A list: [`LibraryPane::focused_pane`].
    #[default]
    List,
    /// Inside something it can't step through (a Flow, Manage, another library's
    /// pane): only Prev.
    Inside,
}

/// A row of a source's tree.
#[derive(Clone, Debug, PartialEq)]
pub enum TreeKey {
    /// A playlist, crate, Flow or folder of them.
    Collection(CollectionId),
    /// One of All tracks' lists.
    All(AllRow),
    /// Another library's All tracks, playlist or folder.
    Node(NodeKey),
    /// A row of a bucket's pane.
    Bucket(SourceId, buckets::BucketRow),
}

/// What Next does on a tree row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Into {
    /// Opens it, onto its first row.
    Folder,
    /// Into its track list.
    List,
    /// Into it, with only Prev to come back (a Flow).
    Inside,
}

#[derive(Clone, Debug)]
struct TreeRow {
    key: TreeKey,
    parent: Option<TreeKey>,
    into: Into,
}

/// The browse knob's highlight round a row: an outline, brought into view when it
/// has just moved.
pub(super) fn outline(ui: &Ui, r: &egui::Response, on: bool, scroll: bool) {
    if on {
        ui.painter().rect_stroke(
            r.rect.expand(1.0),
            3.0,
            crate::ui::theme::THEME.cursor_stroke(),
            egui::StrokeKind::Outside,
        );
        if scroll {
            r.scroll_to_me(None);
        }
    }
}

/// A move of the browse knob, done when the library is next drawn (it has the
/// sources and trees then).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    Turn(i32),
    Next,
    Prev,
}

pub struct LibraryPane {
    /// The track list and the Explorer tree.
    pub browser: LibraryUi,
    pub collections: CollectionsUi,
    /// Other DJ programs' libraries.
    pub external: ExternalUi,
    /// Bucket sources (`core::bucket`).
    pub buckets: buckets::BucketsUi,
    pub suggest: SuggestUi,
    pub camelot: camelot::CamelotUi,
    /// Waveform thumbnails and cover art for every list.
    pub media: Media,
    /// Every table's columns and sort, by view (saved in `UiPrefs`).
    pub tables: Tables,
    /// The list with focus.
    pub focused_pane: Pane,
    /// Where the browse knob is.
    pub level: Level,
    /// The tree row highlighted at [`Level::Tree`].
    pub tree_cursor: Option<TreeKey>,
    /// Moves waiting for the next draw.
    pub nav: Vec<Nav>,
    /// The knob just moved: bring its highlight into view.
    scroll: bool,
    /// The source open when last drawn.
    source: Option<Source>,
}

impl LibraryPane {
    pub fn new(tables: Tables) -> LibraryPane {
        LibraryPane {
            browser: LibraryUi::default(),
            collections: CollectionsUi::default(),
            external: ExternalUi::default(),
            buckets: buckets::BucketsUi::default(),
            suggest: SuggestUi::default(),
            camelot: camelot::CamelotUi::default(),
            media: Media::default(),
            tables,
            focused_pane: Pane::Library,
            level: Level::List,
            tree_cursor: None,
            nav: vec![],
            scroll: false,
            source: None,
        }
    }

    /// The middle lists another library's tracks (not earshot's list).
    fn external_list(&self) -> bool {
        self.source.and_then(|s| self.external.middle(s)) == Some(Middle::Tracks)
    }

    /// Into a list, onto its first track.
    #[allow(clippy::wrong_self_convention)] // "go into a list", not a conversion
    fn into_list(&mut self, pane: Pane) {
        self.focus(pane);
        match pane {
            Pane::Suggest => self.suggest.focus_top(),
            _ if self.external_list() => self.external.focus_top(),
            _ => self.browser.focus_top(),
        }
    }

    /// A list was picked (clicked, or reached by the knob): it has the knob.
    pub fn focus(&mut self, pane: Pane) {
        self.focused_pane = pane;
        self.level = Level::List;
    }

    /// The open source's tree for the knob, top to bottom: each row, its folder, and
    /// what Next does on it. Empty when there's no tree (Manage, a stick, a library
    /// not read yet).
    fn tree_rows(&self, source: Source, collections: &Collections) -> Vec<TreeRow> {
        if let Some(section) = source.section() {
            return self
                .collections
                .visible(collections, section)
                .into_iter()
                .filter_map(|(id, parent)| {
                    let into = match collections.get(id)?.kind {
                        CollectionKind::Folder => Into::Folder,
                        CollectionKind::Flow => Into::Inside,
                        _ => Into::List,
                    };
                    Some(TreeRow {
                        key: TreeKey::Collection(id),
                        parent: parent.map(TreeKey::Collection),
                        into,
                    })
                })
                .collect();
        }
        match source {
            Source::AllTracks => self
                .browser
                .nav_rows()
                .into_iter()
                .map(|(row, parent)| TreeRow {
                    into: if row == AllRow::History {
                        Into::Folder
                    } else {
                        Into::List
                    },
                    key: TreeKey::All(row),
                    parent: parent.map(TreeKey::All),
                })
                .collect(),
            Source::Program(_) | Source::Library(_) => self
                .external
                .pane_library(source)
                .map_or(vec![], |id| self.external.nav_rows(id))
                .into_iter()
                .map(|(key, parent, folder)| TreeRow {
                    key: TreeKey::Node(key),
                    parent: parent.map(TreeKey::Node),
                    into: if folder { Into::Folder } else { Into::List },
                })
                .collect(),
            Source::Bucket(id) => self
                .buckets
                .nav_rows(id)
                .into_iter()
                .map(|(row, parent, branch)| TreeRow {
                    key: TreeKey::Bucket(id, row),
                    parent: parent.map(|p| TreeKey::Bucket(id, p)),
                    into: if branch { Into::Folder } else { Into::List },
                })
                .collect(),
            _ => vec![],
        }
    }

    /// Show what a tree row lists, as clicking it does.
    fn show_row(&mut self, key: &TreeKey, cx: &mut Cx) {
        match key {
            TreeKey::Collection(id) => {
                let flow = cx
                    .core
                    .collections
                    .get(*id)
                    .is_some_and(|c| c.kind == CollectionKind::Flow);
                cx.send(Command::Collection(if flow && cx.prefs.flow_tab() {
                    CollectionCmd::Open(*id)
                } else {
                    CollectionCmd::Show(*id)
                }));
            }
            TreeKey::All(row) => {
                let table = self.tables.get_mut(TableView::Library);
                self.browser.show_row(row, table, cx.out);
                self.browser.nav_cursor = Some(row.clone());
            }
            TreeKey::Node(node) => self.external.open_node(node, cx.out),
            TreeKey::Bucket(id, row) => {
                let table = self.tables.get_mut(TableView::Bucket);
                if let Some(scope) = self.buckets.show_row(*id, row, table) {
                    self.browser.set_scope(scope);
                    self.external.close();
                }
            }
        }
    }

    /// Open or close a folder row.
    fn set_folder_open(&mut self, key: &TreeKey, open: bool) {
        match key {
            TreeKey::Collection(id) => self.collections.set_open(*id, open),
            TreeKey::Node((id, Some(path))) => self.external.set_node_open(*id, path.clone(), open),
            TreeKey::Bucket(id, row) => self.buckets.set_open(*id, row.clone(), open),
            // The History's sessions show while it's listed.
            TreeKey::All(_) | TreeKey::Node(_) => {}
        }
    }

    /// Put the knob on a tree row and show it.
    fn tree_to(&mut self, key: TreeKey, cx: &mut Cx) {
        self.level = Level::Tree;
        self.show_row(&key, cx);
        self.tree_cursor = Some(key);
    }

    /// Do the knob's moves. `items`: the left icon stack.
    fn navigate(&mut self, items: &[StackItem<Source>], cx: &mut Cx) {
        let navs = std::mem::take(&mut self.nav);
        self.scroll = !navs.is_empty();
        for nav in navs {
            let source = cx.prefs.layout().source;
            let rows = source.map_or(vec![], |s| self.tree_rows(s, cx.core.collections));
            let at = self
                .tree_cursor
                .as_ref()
                .and_then(|c| rows.iter().position(|r| &r.key == c));
            match (self.level, nav) {
                (Level::List, Nav::Turn(n)) => self.browse(n),
                (Level::Sources, Nav::Turn(n)) => {
                    let ids: Vec<Source> =
                        items.iter().filter(|i| i.enabled).map(|i| i.id).collect();
                    let at = source.and_then(|s| ids.iter().position(|i| *i == s));
                    let to = match at {
                        Some(i) => (i as i32 + n).clamp(0, ids.len() as i32 - 1) as usize,
                        None => 0,
                    };
                    if let Some(s) = ids.get(to) {
                        cx.send(ViewCmd::Source(Some(*s)));
                        self.tree_cursor = None;
                    }
                }
                (Level::Sources, Nav::Next) => {
                    if let Some(first) = rows.first() {
                        self.tree_to(first.key.clone(), cx);
                    } else if !matches!(
                        source,
                        None | Some(Source::Program(_) | Source::Library(_) | Source::Bucket(_))
                    ) {
                        // Manage, a stick: nothing to step through. (A library not read
                        // yet: nothing until it has its tree.)
                        self.level = Level::Inside;
                    }
                }
                (Level::Sources, Nav::Prev) => {}
                (Level::Tree, Nav::Turn(n)) => {
                    let to = match at {
                        Some(i) => (i as i32 + n).clamp(0, rows.len() as i32 - 1) as usize,
                        None => 0,
                    };
                    if let Some(r) = rows.get(to) {
                        self.tree_to(r.key.clone(), cx);
                    }
                }
                (Level::Tree, Nav::Next) => {
                    let Some(i) = at else { continue };
                    let row = rows[i].clone();
                    match row.into {
                        // Open (its rows are showing): pressed, it closes, as a
                        // click on it does. The knob stays on it.
                        Into::Folder
                            if rows.iter().any(|r| r.parent.as_ref() == Some(&row.key)) =>
                        {
                            self.set_folder_open(&row.key, false);
                        }
                        Into::Folder => {
                            self.set_folder_open(&row.key, true);
                            self.show_row(&row.key, cx);
                            // Its first row, now it's open.
                            let rows = self.tree_rows(source.unwrap(), cx.core.collections);
                            let first = rows
                                .iter()
                                .find(|r| r.parent.as_ref() == Some(&row.key))
                                .map(|r| r.key.clone());
                            if let Some(k) = first {
                                self.tree_to(k, cx);
                            }
                        }
                        Into::Inside => self.level = Level::Inside,
                        Into::List => self.into_list(Pane::Library),
                    }
                }
                (Level::Tree, Nav::Prev) => match at.and_then(|i| rows[i].parent.clone()) {
                    Some(folder) => {
                        self.set_folder_open(&folder, false);
                        self.tree_to(folder, cx);
                    }
                    None => self.level = Level::Sources,
                },
                (Level::List, Nav::Next) => {
                    let suggestions =
                        cx.prefs.flow_tab() || cx.prefs.layout().aside == Some(Aside::Suggestions);
                    if self.focused_pane != Pane::Suggest && suggestions {
                        self.into_list(Pane::Suggest);
                    }
                }
                (Level::List, Nav::Prev) => match self.focused_pane {
                    Pane::Suggest => self.focus(Pane::Library),
                    Pane::Library | Pane::Flow => self.back_out(at.is_some(), &rows),
                },
                (Level::Inside, Nav::Prev) => self.back_out(at.is_some(), &rows),
                (Level::Inside, _) => {}
            }
        }
        // The sub-panes draw the highlight.
        let on = |k: &TreeKey| self.level == Level::Tree && self.tree_cursor.as_ref() == Some(k);
        self.browser.nav_cursor = match &self.tree_cursor {
            Some(k @ TreeKey::All(row)) if on(k) => Some(row.clone()),
            _ => None,
        };
        self.external.nav_cursor = match &self.tree_cursor {
            Some(k @ TreeKey::Node(node)) if on(k) => Some(node.clone()),
            _ => None,
        };
        self.buckets.nav_cursor = match &self.tree_cursor {
            Some(k @ TreeKey::Bucket(id, row)) if on(k) => Some((*id, row.clone())),
            _ => None,
        };
        self.browser.nav_scroll = self.scroll;
        self.external.nav_scroll = self.scroll;
        self.buckets.nav_scroll = self.scroll;
    }

    /// Out of a list or a Flow, one step up: to the source's tree, on the row it came
    /// from (`on_row`) or else its first; to the sources only if the source has no
    /// tree. The same for every source: sources, then its tree, then the list.
    fn back_out(&mut self, on_row: bool, rows: &[TreeRow]) {
        match (on_row, rows.first()) {
            (true, _) => self.level = Level::Tree,
            // (Not shown as the knob lands: the list stays what it was.)
            (false, Some(first)) => {
                self.level = Level::Tree;
                self.tree_cursor = Some(first.key.clone());
            }
            (false, None) => self.level = Level::Sources,
        }
    }

    /// The focused list's focused track: what "load selected" loads and the
    /// suggestions' *Selected* is. `flow`: the Flow canvas, for its selected card.
    pub fn focused_track(&self, flow: &FlowUi) -> Option<TrackId> {
        match self.focused_pane {
            Pane::Library if self.external_list() => self.external.focused(),
            Pane::Library => self.browser.focused(),
            Pane::Suggest => self.suggest.focused(),
            Pane::Flow => flow.selected_track().or(self.browser.focused()),
        }
    }

    /// The list with focus, as where a track being loaded now comes from. `source`:
    /// the left pane open; `flow`: the Flow canvas. `None`: the suggestions, or a
    /// Flow not saved yet.
    pub fn here(&self, source: Option<Source>, flow: &FlowUi) -> Option<LoadedFrom> {
        match self.focused_pane {
            Pane::Library => match source.and_then(|s| Some((s, self.external.middle(s)?))) {
                Some((pane, Middle::Tracks)) => {
                    let (library, node) = self.external.open_list()?;
                    Some(LoadedFrom::Elsewhere {
                        pane,
                        library,
                        node,
                    })
                }
                // A stick's own page lists no tracks.
                Some((_, Middle::Stick)) => None,
                None => Some(LoadedFrom::List {
                    source,
                    scope: self.browser.scope().clone(),
                }),
            },
            Pane::Flow => flow.flow.map(|id| LoadedFrom::List {
                source: Some(Source::Flows),
                scope: Scope::Collection(id),
            }),
            Pane::Suggest => None,
        }
    }

    /// Go back to where `track` was loaded from (All tracks if not known) and
    /// select it there. `source`: the left pane, changed to the one to show. Returns
    /// what to tell the user, if it couldn't go back there.
    pub fn show_track(
        &mut self,
        track: TrackId,
        from: Option<LoadedFrom>,
        source: &mut Option<Source>,
        out: &mut Vec<Command>,
    ) -> Option<String> {
        let mut note = None;
        let (pane, scope) = match from {
            Some(LoadedFrom::Elsewhere {
                pane,
                library,
                node,
            }) => {
                if !self.external.pane_gone(pane) && self.external.reveal(library, node, track, out)
                {
                    *source = Some(pane);
                    self.focus(Pane::Library);
                    return None;
                }
                let what = match pane {
                    Source::Stick(_) => "The USB stick it was loaded from isn't plugged in",
                    _ => "The library it was loaded from isn't there any more",
                };
                // Only that library had it: nowhere else to show it.
                if is_outside(track) {
                    return Some(format!("{what}, so it can't be shown."));
                }
                note = Some(format!("{what}: showing it in the earshot library."));
                (Some(Source::AllTracks), Scope::All)
            }
            Some(LoadedFrom::List { source, scope }) => (source, scope),
            None => (Some(Source::AllTracks), Scope::All),
        };
        self.browser.set_scope(scope);
        self.browser.reveal(track);
        self.focus(Pane::Library);
        *source = pane;
        note
    }

    /// Move the focused list's selection (the keyboard, the browse knob).
    pub fn browse(&mut self, delta: i32) {
        match self.focused_pane {
            Pane::Library if self.external_list() => self.external.move_focus(delta),
            Pane::Library | Pane::Flow => self.browser.move_focus(delta),
            Pane::Suggest => self.suggest.move_focus(delta),
        }
    }

    /// The left pane: the source picked in the icon stack.
    fn source(&mut self, ui: &mut Ui, source: Source, cx: &mut Cx) {
        if let Some(section) = source.section() {
            // The Flow on the canvas, while the Flow editor is showing.
            let open = if cx.prefs.flow_tab() {
                cx.core.open_flow
            } else {
                match self.browser.scope() {
                    Scope::Collection(id) => Some(*id),
                    _ => None,
                }
            };
            let search = self.browser.search.clone();
            let sends = std::cell::RefCell::new(vec![]);
            let tree = TreeCtx {
                collections: cx.core.collections,
                open,
                cursor: match (&self.tree_cursor, self.level) {
                    (Some(TreeKey::Collection(id)), Level::Tree) => Some(*id),
                    _ => None,
                },
                scroll: self.scroll,
                search: &search,
                sticks: cx.core.drives,
                sends: &sends,
                offline: self.buckets.any().then_some(cx.core.offline),
            };
            let mut cmds: Vec<CollectionCmd> = vec![];
            self.collections.show(ui, section, &tree, &mut cmds);
            for (id, drive, kind) in sends.into_inner() {
                let what = crate::ui::panels::library::external::Sending::Earshot(id);
                self.external.send_to_stick(&drive, what, kind);
            }
            cx.out.extend(cmds.into_iter().map(Command::Collection));
            // Another library's playlist dropped here: import it.
            if section != Section::Flows {
                self.external.import_drop(ui, ui.max_rect());
            }
            return;
        }
        match source {
            Source::AllTracks => {
                let table = self.tables.get_mut(TableView::Library);
                let before = self.browser.scope().clone();
                // More views than the pane is tall: they scroll.
                let clicked = egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let mut clicked = self.browser.all_tracks(ui, &cx.core, table, cx.out);
                        // Where the tracks are kept: this computer's music folders,
                        // then each bucket, with its folders inside it.
                        ui.add_space(4.0);
                        heading(ui, cx, "Storage");
                        self.browser.storage_local(ui, &cx.core, cx.out);
                        if let Some(scope) = self.buckets.storage(ui, &cx.core, &before) {
                            self.browser.set_scope(scope);
                        }
                        ui.add_space(4.0);
                        clicked |= self.browser.by_analysis(ui, &cx.core, table, cx.out);
                        clicked
                    })
                    .inner;
                // A folder was picked: it's what the middle lists now.
                if *self.browser.scope() != before
                    && matches!(self.browser.scope(), Scope::Folder(_))
                {
                    self.external.close();
                }
                if clicked && let Some(row) = self.browser.nav_cursor.clone() {
                    // Clicked: the knob is there.
                    self.level = Level::Tree;
                    self.tree_cursor = Some(TreeKey::All(row));
                }
            }
            Source::Manage => self.manage(ui, cx),
            Source::Bucket(id) => {
                if self.buckets.pane_gone(id) {
                    cx.send(ViewCmd::Source(None));
                    return;
                }
                let scope = self.browser.scope().clone();
                let table = self.tables.get_mut(TableView::Bucket);
                let before = self.buckets.nav_cursor.clone();
                if let Some(picked) = self.buckets.pane(ui, id, &cx.core, &scope, table, cx.out) {
                    self.browser.set_scope(picked);
                    self.external.close();
                }
                // A row clicked: the knob is there.
                if let Some((id, row)) = self
                    .buckets
                    .nav_cursor
                    .clone()
                    .filter(|c| Some(c) != before.as_ref())
                {
                    self.level = Level::Tree;
                    self.tree_cursor = Some(TreeKey::Bucket(id, row));
                }
            }
            Source::Program(_) | Source::Library(_) | Source::Stick(_) => {
                if self.external.pane_gone(source) {
                    cx.send(ViewCmd::Source(None));
                    return;
                }
                let before = self.external.nav_cursor.clone();
                self.external.pane(ui, source, &cx.core, cx.out);
                // A row clicked: the knob is there.
                if let Some(node) = self
                    .external
                    .nav_cursor
                    .clone()
                    .filter(|n| Some(n) != before.as_ref())
                {
                    self.level = Level::Tree;
                    self.tree_cursor = Some(TreeKey::Node(node));
                }
            }
            Source::Playlists | Source::Crates | Source::Flows => {
                unreachable!("sections are drawn above")
            }
        }
    }

    /// Adding sources: a music folder, a bucket, another library. Nothing is listed
    /// here: the music folders and the buckets are in the earshot library, under
    /// Storage, and each bucket and library has an icon of its own.
    fn manage(&mut self, ui: &mut Ui, cx: &mut Cx) {
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                heading(ui, cx, "Music folders");
                self.browser.add_folder(ui, cx.out);
                ui.add_space(10.0);
                heading(ui, cx, "Buckets");
                self.buckets.manage(ui);
                ui.add_space(10.0);
                heading(ui, cx, "Other libraries");
                self.external.manage(ui, cx.out);
            });
    }

    /// The Camelot pane. Its filters ([`camelot::CamelotUi::filters`]) go to the
    /// track list in the middle (another library's, while one is shown there).
    pub fn camelot(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let source = cx.prefs.layout().source;
        if let Some(Middle::Stick) = source.and_then(|s| self.external.middle(s)) {
            ui.label(RichText::new("No track list to filter").color(crate::ui::theme::THEME.muted));
            return;
        }
        self.camelot.show(ui, &cx.core, cx.out);
    }

    /// The Camelot pane over the track list it filters, in one column (Prepare's
    /// Flow tab, where the two share a tab). The pane is as tall as its share of the
    /// column as last dragged (its bottom edge drags), and the wheel fits it: a
    /// shorter pane makes the wheel narrower too, however wide the column.
    pub fn camelot_over_list(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let total = ui.available_height();
        let share = cx.prefs.layout().sizes.camelot;
        // Room for its controls and a small wheel; and for a few rows of the list.
        let h = (total * share)
            .min(total - CAMELOT_LIST_MIN_H)
            .max(CAMELOT_MIN_H);
        let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), h));
        let mut pane = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        pane.set_clip_rect(rect.intersect(ui.clip_rect()));
        self.camelot(&mut pane, cx);
        drag_to_resize(&mut pane, Edge::Bottom, Region::CamelotWheel, total, cx);
        ui.advance_cursor_after_rect(rect);
        ui.separator();
        let filters = self.camelot.filters();
        self.middle(ui, cx, &filters);
    }

    /// What a pane lists now, for the Flow's "+" grid: the Suggestions pane's rows
    /// (with their scores), or the Camelot pane's (the library's list through the
    /// wheel's filters).
    pub fn grid_list(&self, from: GridFilter, cx: &Cx) -> GridList {
        let v = &cx.core;
        // (A table not made yet: as a new one is.)
        let table = |view: TableView| {
            self.tables
                .0
                .get(&view)
                .cloned()
                .unwrap_or_else(|| view.default_state())
        };
        match from {
            GridFilter::None => GridList::default(),
            GridFilter::Suggested => {
                let table = table(TableView::Suggest);
                GridList {
                    tracks: self.suggest.rows(v, &table),
                    scores: self.suggest.list.iter().map(|s| (s.id, s.total)).collect(),
                }
            }
            GridFilter::Camelot => {
                let table = table(self.browser.view(v));
                GridList {
                    tracks: self.browser.rows_for(v, &table, &self.camelot.filters()),
                    scores: Default::default(),
                }
            }
        }
    }

    /// A pane on the right, opened from its icon stack.
    fn aside(&mut self, ui: &mut Ui, aside: Aside, cx: &mut Cx) {
        match aside {
            Aside::Camelot => self.camelot(ui, cx),
            Aside::Suggestions => {
                let focus = self.focused_pane == Pane::Suggest;
                let table = self.tables.get_mut(TableView::Suggest);
                if self
                    .suggest
                    .show(ui, &cx.core, focus, &mut self.media, table, cx.out)
                {
                    cx.send(ViewCmd::FocusPane(Pane::Suggest));
                }
            }
        }
    }

    /// The middle: the track list (another library's, while one is picked there),
    /// filtered by `extra` too (a pane's filters).
    fn middle(&mut self, ui: &mut Ui, cx: &mut Cx, extra: &Filters) {
        match cx
            .prefs
            .layout()
            .source
            .and_then(|s| self.external.middle(s))
        {
            Some(Middle::Stick) => return self.external.stick_view(ui, &cx.core, cx.out),
            Some(Middle::Tracks) => {
                let table = self.tables.get_mut(TableView::External);
                if self
                    .external
                    .list(ui, &cx.core, &mut self.media, table, extra, cx.out)
                {
                    cx.send(ViewCmd::FocusPane(Pane::Library));
                }
                return;
            }
            None => {}
        }
        let table = self.tables.get_mut(self.browser.view(&cx.core));
        if self
            .browser
            .list(ui, &cx.core, &mut self.media, table, extra, cx.out)
        {
            cx.send(ViewCmd::FocusPane(Pane::Library));
        }
    }

    /// Draw it on the left of a Prepare tool (Flow, Tempo lock), without its own side
    /// panes: a part of the tool's row, at its share of the row as last dragged. One
    /// share for every tool, so the library stays put when switching.
    pub fn show_beside(&mut self, t: &mut Tui, cx: &mut Cx) {
        // The row its share is of (as laid out last frame).
        let row = t.taffy_container().full_container().width();
        let share = cx.prefs.prepare.sizes.flow_library.min(PANE_MAX_SHARE);
        let style = leaf().basis_pct(share).min_w(BESIDE_MIN_W);
        flex::pane(t, style, |ui| {
            let frame = egui::Frame::new().fill(cx.theme.bg);
            flex::boxed(ui, frame, |ui| self.show(ui, cx, false));
            drag_to_resize(ui, Edge::Right, Region::FlowLibrary, row, cx);
        });
    }

    /// Draw it, with or without the right icon stack and its panes (`asides`; the
    /// Flow editor has its own): `| stack | source | track list | aside | stack |`.
    /// The source and the aside start at their shares of the row as last dragged; the
    /// track list takes the rest.
    pub fn show(&mut self, ui: &mut Ui, cx: &mut Cx, asides: bool) {
        let layout = cx.prefs.layout().clone();
        self.source = layout.source;
        // The import and add-to-stick windows, wherever their drop was.
        self.external.set_music(&self.browser.folders);
        self.external.windows(ui.ctx(), &cx.core, cx.out);
        self.buckets.window(ui.ctx(), cx.out);
        let mut items: Vec<StackItem<Source>> = VIEWS.into_iter().collect();
        items.extend(self.external.stack_items(&cx.core));
        // The buckets, before Manage (the last, which adds sources).
        let manage = items.len() - 1;
        items.splice(manage..manage, self.buckets.stack_items(cx.core.buckets));
        self.navigate(&items, cx);
        let width = ui.available_width();
        let stack_w = cx.theme.spacing.stack_w;
        let stack_frame = egui::Frame::new()
            .fill(cx.theme.bg)
            .inner_margin(egui::Margin::symmetric(3, 6));
        let side_frame = egui::Frame::side_top_panel(ui.style());
        // Room on the right: right against a pane's drag handle, the list's scroll
        // bar and the handle would take the hover in turns.
        let middle_frame = egui::Frame::central_panel(ui.style()).inner_margin(egui::Margin {
            left: 8,
            right: 8 + HANDLE_GAP,
            top: 8,
            bottom: 8,
        });
        let share = |s: f32| s.min(PANE_MAX_SHARE);
        // The Camelot pane, while it's open, filters the list.
        let extra = match asides && layout.aside == Some(Aside::Camelot) {
            true => self.camelot.filters(),
            false => Filters::NONE,
        };
        let id = ("library", cx.prefs.mode, asides);
        flex::root(ui, egui::Id::new(id), row(), |t| {
            flex::pane(t, leaf().w(stack_w), |ui| {
                flex::boxed(ui, stack_frame, |ui| {
                    let (external, core, out) = (&mut self.external, &cx.core, &mut *cx.out);
                    let buckets = &mut self.buckets;
                    let cursor = self.level == Level::Sources;
                    let picked = icon_stack_with_menu(
                        ui,
                        &items,
                        layout.source,
                        Opens::Right,
                        cursor,
                        |ui, s| match s {
                            Source::Stick(id) => external.stick_menu(ui, id, core, out),
                            Source::Bucket(id) => buckets.menu(ui, id, out),
                            _ => {}
                        },
                    );
                    if let Some(s) = picked {
                        cx.send(ViewCmd::Source(s));
                    }
                });
            });
            if let Some(source) = layout.source {
                let style = leaf()
                    .basis_pct(share(layout.sizes.source))
                    .min_w(SOURCE_MIN_W);
                flex::pane(t, style, |ui| {
                    flex::boxed(ui, side_frame, |ui| self.source(ui, source, cx));
                    drag_to_resize(ui, Edge::Right, Region::Source, width, cx);
                });
            }
            flex::pane(t, leaf().grow().min_w(TABLE_MIN_W), |ui| {
                flex::boxed(ui, middle_frame, |ui| self.middle(ui, cx, &extra));
            });
            let panes = RightPanes {
                items: &ASIDES,
                open: layout.aside,
                shown: asides,
                share: layout.sizes.aside,
                min_w: ASIDE_MIN_W,
                region: Region::Aside,
                row: width,
            };
            if let Some(a) = panes.show(t, cx, |ui, aside, cx| self.aside(ui, aside, cx)) {
                cx.send(ViewCmd::Aside(a));
            }
        });
    }
}

/// The least the Camelot pane over its list is tall (its controls and a small
/// wheel), and the least it leaves the list.
const CAMELOT_MIN_H: f32 = 200.0;
const CAMELOT_LIST_MIN_H: f32 = 120.0;

/// How far the list's scroll bar keeps from the resize handle on its right: more
/// than the handle's grab radius plus the pointer's search radius.
const HANDLE_GAP: i8 = 4;

/// A section's heading in a pane.
fn heading(ui: &mut Ui, cx: &Cx, title: &str) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(10.0)
            .color(cx.theme.muted),
    );
    ui.add_space(2.0);
}

impl Panel for LibraryPane {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        self.show(ui, cx, true);
    }
}
