//! The one track table, for the library, collections and the suggestions: columns
//! from [`COLUMNS`] ([`ColumnDef`]), picked, ordered and sized per view
//! ([`TableState`], saved in `UiPrefs`); sort by any column with a field, filter by
//! any of them (status and colour by picking, the rest by typing what follows
//! `field:` in a search); multi-select by row ([`Row`]: a track, or a playlist's entry); drag the selection anywhere
//! ([`DragPayload`]); drag rows to a new place in a playlist.
//!
//! The table draws rows it's given; the owner works them out (filters, sort) from
//! [`TableState::sort`] and [`TableState::filter`], again when [`TableOut::changed`].

use std::collections::{BTreeSet, HashMap};

use egui::{Align, Color32, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};
use serde::{Deserialize, Serialize};

use super::drag::{self, DragPayload, Origin};
use super::tracks::{Media, MenuAt, status_mark, title_cell, track_menu};
use crate::core::collections::CollectionId;
use crate::core::command::Command;
use crate::core::edit::{self, EditCmd};
use crate::core::index::LibraryCmd;
use crate::core::keys::{Camelot, key_name};
use crate::core::query::{self, Dir, Expr, Field, Op, Sort, Value};
use crate::core::selection::{Mods, Row, Selection, tracks_of};
use crate::core::sources::Source;
use crate::core::suggest::Scored;
use crate::core::track::{Status, Track, TrackId};
use crate::ui::panels::CoreView;
use crate::ui::theme::{CUE_PALETTE, THEME, rgb};
use crate::ui::util;
use crate::ui::widgets::{Intent, Pill, key_chip};

// ---- columns --------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ColumnId {
    /// The row's place in the list; in a playlist, its position there.
    Index,
    Status,
    /// For a track in a bucket: whether it has been downloaded.
    Download,
    Wave,
    Title,
    Artist,
    Album,
    Genre,
    Bpm,
    Key,
    Time,
    Energy,
    Rating,
    Colour,
    Tags,
    Comment,
    File,
    /// The source (music folder, bucket…) each of its copies is in.
    Source,
    /// Times played, in any session.
    Plays,
    /// How long ago it last played.
    LastPlayed,
    /// Suggestions: the tempo change needed.
    Change,
    /// Was the suggestions' score. Not shown any more, only kept so that saved tables
    /// with it still load (`UiPrefs::migrate` takes it out).
    Score,
    /// Suggestions: the Camelot move from the reference's key (`core::suggest::Move`).
    /// Was a bar per part of the score, saved as "Parts".
    #[serde(alias = "Parts")]
    Mix,
}

/// What a cell draws from.
pub struct Cell<'a> {
    pub t: &'a Track,
    pub v: CoreView<'a>,
    pub media: &'a mut Media,
    /// How the row compares with the reference, in the suggestions.
    pub score: Option<&'a Scored>,
    /// The row's place in the list.
    pub row: usize,
    /// Rows are tall enough for the artist under the title.
    pub two_lines: bool,
    /// The list's selection and rows, for an edit made in a cell (it applies to
    /// the selection when the row is in it).
    pub sel: &'a Selection,
    pub rows: &'a [Row],
    /// Where else its track is in the playlist listed, and here: its positions, if
    /// it's there more than once.
    pub copies: &'a [usize],
    pub out: &'a mut Vec<Command>,
}

impl Cell<'_> {
    /// The tracks an edit in this cell applies to.
    pub fn targets(&self) -> Vec<TrackId> {
        if self.sel.contains(self.rows[self.row]) {
            tracks_of(&self.sel.in_order(self.rows))
        } else {
            vec![self.t.id]
        }
    }
}

/// One column: its header, the field it sorts and filters by, its size and how a
/// cell is drawn.
pub struct ColumnDef {
    pub id: ColumnId,
    /// In the header (may be empty).
    pub title: &'static str,
    /// In the columns menu.
    pub name: &'static str,
    /// Sorts and filters by this (`None`: neither, by field).
    pub field: Option<Field>,
    /// Starting width.
    pub width: f32,
    /// Always this wide (not resizable).
    pub fixed: bool,
    pub cell: fn(&mut Ui, &mut Cell<'_>),
}

const fn col(
    id: ColumnId,
    title: &'static str,
    name: &'static str,
    field: Option<Field>,
    width: f32,
    fixed: bool,
    cell: fn(&mut Ui, &mut Cell<'_>),
) -> ColumnDef {
    ColumnDef {
        id,
        title,
        name,
        field,
        width,
        fixed,
        cell,
    }
}

/// Every column, in the columns menu's order.
pub const COLUMNS: [ColumnDef; 22] = [
    col(
        ColumnId::Index,
        "#",
        "# (list order)",
        None,
        30.0,
        true,
        index_cell,
    ),
    col(
        ColumnId::Status,
        "",
        "Analysis status",
        Some(Field::Status),
        34.0,
        true,
        |ui, c| status_mark(ui, c.t, c.v.lib.analysis(c.t.id)),
    ),
    col(
        ColumnId::Download,
        "",
        "Downloaded (bucket tracks)",
        None,
        22.0,
        true,
        download_cell,
    ),
    col(ColumnId::Wave, "", "Waveform", None, 100.0, true, wave_cell),
    col(
        ColumnId::Title,
        "Title",
        "Title",
        Some(Field::Title),
        200.0,
        false,
        |ui, c| {
            let played = c.v.history.was_played(c.t.id);
            if c.copies.len() < 2 {
                return title_cell(ui, c.t, played, c.two_lines);
            }
            // In the playlist more than once: how many times, at the right.
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let n = c.copies.len();
                let at: Vec<String> = c.copies.iter().map(|i| (i + 1).to_string()).collect();
                let mark = RichText::new(format!("×{n}")).small().color(THEME.warn);
                ui.add(
                    egui::Label::new(mark)
                        .selectable(false)
                        .sense(Sense::hover()),
                )
                .on_hover_text(format!(
                    "In this playlist {n} times: numbers {}",
                    at.join(", ")
                ));
                ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                    title_cell(ui, c.t, played, c.two_lines)
                });
            });
        },
    ),
    col(
        ColumnId::Artist,
        "Artist",
        "Artist",
        Some(Field::Artist),
        200.0,
        false,
        |ui, c| muted_cell(ui, &c.t.artist),
    ),
    col(
        ColumnId::Album,
        "Album",
        "Album",
        Some(Field::Album),
        160.0,
        false,
        |ui, c| muted_cell(ui, &c.t.album),
    ),
    col(
        ColumnId::Genre,
        "Genre",
        "Genre",
        Some(Field::Genre),
        110.0,
        false,
        |ui, c| muted_cell(ui, &c.t.genre),
    ),
    col(
        ColumnId::Bpm,
        "BPM",
        "BPM",
        Some(Field::Bpm),
        56.0,
        false,
        bpm_cell,
    ),
    col(
        ColumnId::Key,
        "Key",
        "Key",
        Some(Field::Key),
        40.0,
        false,
        |ui, c| {
            if let Some(k) = c.t.key {
                key_chip(ui, k);
            }
        },
    ),
    col(
        ColumnId::Time,
        "Time",
        "Time",
        Some(Field::Duration),
        44.0,
        false,
        |ui, c| muted_cell(ui, &c.t.duration.map(util::mmss).unwrap_or_default()),
    ),
    col(
        ColumnId::Energy,
        "Energy",
        "Energy (1-10)",
        Some(Field::Energy),
        50.0,
        false,
        |ui, c| {
            muted_cell(
                ui,
                &c.t.energy_level()
                    .map_or(String::new(), |e| format!("{e:.0}")),
            )
        },
    ),
    col(
        ColumnId::Rating,
        "Rating",
        "Rating",
        Some(Field::Rating),
        64.0,
        false,
        rating_cell,
    ),
    col(
        ColumnId::Colour,
        "",
        "Colour",
        Some(Field::Colour),
        22.0,
        true,
        colour_cell,
    ),
    col(
        ColumnId::Tags,
        "Tags",
        "Tags",
        Some(Field::Tag),
        140.0,
        false,
        |ui, c| muted_cell(ui, &c.t.tags.join(", ")),
    ),
    col(
        ColumnId::Comment,
        "Comment",
        "Comment",
        Some(Field::Comment),
        160.0,
        false,
        |ui, c| muted_cell(ui, &c.t.comment),
    ),
    col(
        ColumnId::File,
        "File",
        "File name",
        Some(Field::Path),
        160.0,
        false,
        |ui, c| {
            // The name, and the whole path on hover (the Duplicates view's copies
            // often share a name).
            let name =
                c.t.path
                    .rsplit(std::path::is_separator)
                    .next()
                    .unwrap_or(&c.t.path);
            ui.add(
                egui::Label::new(RichText::new(name).color(THEME.muted))
                    .truncate()
                    .selectable(false),
            )
            .on_hover_text(&c.t.path);
        },
    ),
    col(
        ColumnId::Source,
        "Source",
        "Source (music folder, bucket…)",
        None,
        140.0,
        false,
        |ui, c| {
            let text = source_text(c.t, c.v.sources);
            let r = ui.add(
                egui::Label::new(RichText::new(&text).color(THEME.muted))
                    .truncate()
                    .selectable(false)
                    .sense(Sense::hover()),
            );
            let full = match &c.t.remote {
                Some(url) if *url != c.t.path => format!("{}\n{url}", c.t.path),
                _ => c.t.path.clone(),
            };
            r.on_hover_text(full);
        },
    ),
    col(
        ColumnId::Plays,
        "Plays",
        "Plays",
        Some(Field::Plays),
        44.0,
        false,
        |ui, c| {
            let n = c.t.plays;
            right(ui, &if n == 0 { String::new() } else { n.to_string() })
        },
    ),
    col(
        ColumnId::LastPlayed,
        "Last played",
        "Last played",
        Some(Field::LastPlayed),
        90.0,
        false,
        |ui, c| muted_cell(ui, &c.t.last_played.map(ago).unwrap_or_default()),
    ),
    col(
        ColumnId::Change,
        "",
        "Tempo change",
        None,
        48.0,
        true,
        change_cell,
    ),
    col(ColumnId::Mix, "Mix", "Mix", None, 64.0, true, mix_cell),
];

/// A bucket track's mark: a cloud while it's only in its bucket, a tick once it's
/// downloaded and the same as the bucket's copy, a clock while its copy here has
/// changes waiting to be uploaded, a dot if it's a file on this computer too. Nothing
/// for a local file. (Which it is: `LibraryIndex::bucket_copy`.)
fn download_cell(ui: &mut Ui, c: &mut Cell<'_>) {
    use crate::core::index::BucketCopy;
    let Some(copy) = c.v.lib.bucket_copy(c.t) else {
        return;
    };
    let (rect, r) = ui.allocate_exact_size(egui::vec2(16.0, 12.0), egui::Sense::hover());
    let p = ui.painter();
    if copy == BucketCopy::Waiting {
        // A clock: a face and two hands.
        let (at, stroke) = (rect.center(), egui::Stroke::new(1.3_f32, THEME.warn));
        p.circle_stroke(at, 5.0, stroke);
        p.line_segment([at, at + egui::vec2(0.0, -3.2)], stroke);
        p.line_segment([at, at + egui::vec2(2.4, 1.2)], stroke);
        r.on_hover_text(
            "Changed on this computer (its tags): waiting to be uploaded to its bucket",
        );
    } else if copy == BucketCopy::HereToo {
        // A dot: here already.
        p.circle_filled(rect.center(), 3.0, THEME.ok);
        r.on_hover_text(
            "On this computer too: it's played from there, so the bucket's copy \
             is never downloaded",
        );
    } else if copy == BucketCopy::Downloaded {
        // A tick.
        let (a, b, d) = (
            rect.left_center() + egui::vec2(3.0, 0.5),
            rect.center_bottom() + egui::vec2(-1.5, -2.5),
            rect.right_top() + egui::vec2(-2.5, 2.5),
        );
        let stroke = egui::Stroke::new(1.6_f32, THEME.ok);
        p.line_segment([a, b], stroke);
        p.line_segment([b, d], stroke);
        r.on_hover_text(
            "Downloaded, and the same as the bucket's copy: plays without a connection",
        );
    } else {
        // A cloud, drawn (the fonts' own is a blob at this size): three bumps on a
        // flat base.
        let colour = THEME.muted;
        let base = rect.bottom() - 2.5;
        let c0 = rect.center();
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(rect.left() + 3.0, base - 3.0),
                egui::pos2(rect.right() - 3.0, base),
            ),
            1.5,
            colour,
        );
        p.circle_filled(egui::pos2(c0.x - 3.2, base - 2.6), 2.6, colour);
        p.circle_filled(egui::pos2(c0.x + 0.4, base - 4.4), 3.4, colour);
        p.circle_filled(egui::pos2(c0.x + 3.6, base - 2.4), 2.4, colour);
        r.on_hover_text(
            "In its bucket, not on this computer: downloaded when it's loaded or \
             analysed (right-click > Download to fetch it now)",
        );
    }
}

pub fn def(id: ColumnId) -> &'static ColumnDef {
    COLUMNS
        .iter()
        .find(|c| c.id == id)
        .expect("every column has a def")
}

/// The columns any library list can show.
pub const LIBRARY_COLUMNS: [ColumnId; 20] = [
    ColumnId::Index,
    ColumnId::Status,
    ColumnId::Download,
    ColumnId::Wave,
    ColumnId::Colour,
    ColumnId::Title,
    ColumnId::Artist,
    ColumnId::Album,
    ColumnId::Genre,
    ColumnId::Bpm,
    ColumnId::Key,
    ColumnId::Time,
    ColumnId::Energy,
    ColumnId::Rating,
    ColumnId::Tags,
    ColumnId::Comment,
    ColumnId::File,
    ColumnId::Source,
    ColumnId::Plays,
    ColumnId::LastPlayed,
];

/// The suggestions' columns: the library's, the tempo change and the mix.
pub const SUGGEST_COLUMNS: [ColumnId; 21] = [
    ColumnId::Status,
    ColumnId::Download,
    ColumnId::Wave,
    ColumnId::Colour,
    ColumnId::Title,
    ColumnId::Artist,
    ColumnId::Album,
    ColumnId::Genre,
    ColumnId::Bpm,
    ColumnId::Key,
    ColumnId::Time,
    ColumnId::Energy,
    ColumnId::Rating,
    ColumnId::Tags,
    ColumnId::Comment,
    ColumnId::File,
    ColumnId::Source,
    ColumnId::Plays,
    ColumnId::LastPlayed,
    ColumnId::Change,
    ColumnId::Mix,
];

// ---- per-view state --------------------------------------------------------------------

/// The kinds of list a table can show; each keeps its own columns and sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TableView {
    /// All tracks.
    Library,
    /// A folder on disk.
    Explorer,
    /// A bucket source's tracks.
    Bucket,
    Playlist,
    Smart,
    Crate,
    /// A Flow's tracks, as a list.
    Flow,
    /// Everything in a collection folder.
    Folder,
    Suggest,
    /// Tracks that share their audio, a group at a time.
    Duplicates,
    /// What a session played, in order.
    History,
    /// Another library's tracks (or a playlist's there).
    External,
}

impl TableView {
    pub fn available(self) -> &'static [ColumnId] {
        match self {
            TableView::Suggest => &SUGGEST_COLUMNS,
            _ => &LIBRARY_COLUMNS,
        }
    }

    /// How a new view starts.
    pub fn default_state(self) -> TableState {
        use ColumnId::*;
        let ids: &[ColumnId] = match self {
            TableView::Suggest => &[Title, Bpm, Change, Key, Mix],
            TableView::Playlist | TableView::Flow | TableView::History => {
                &[Index, Status, Wave, Title, Artist, Bpm, Key, Time]
            }
            TableView::Duplicates => &[Status, Title, Artist, Bpm, Time, Source],
            TableView::Bucket => &[Status, Download, Wave, Title, Artist, Genre, Bpm, Key, Time],
            _ => &[Status, Wave, Title, Artist, Bpm, Key, Time],
        };
        TableState {
            columns: ids.iter().map(|&id| (id, def(id).width)).collect(),
            sort: None,
            filters: vec![],
            sized: BTreeSet::new(),
            fitted: 0,
            download_offered: false,
            // A new table starts with the columns it should have.
            source_for_file: true,
        }
    }
}

/// A filter on one column.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// What would follow `field:` in a search ("deep", "120-126", ">=4").
    Text(String),
    /// Any of these statuses.
    Status(BTreeSet<Status>),
    /// Any of these colours (`None`: no colour).
    Colour(BTreeSet<Option<u32>>),
    /// Any of these values, whole (as a bucket pane's Artist and Genre lists pick
    /// them); a genre or artist matches one of a track's several.
    Values(BTreeSet<String>),
    /// Any of these keys (as the Camelot wheel picks them).
    Keys(BTreeSet<Camelot>),
}

impl Filter {
    fn is_empty(&self) -> bool {
        match self {
            Filter::Text(s) => s.trim().is_empty(),
            Filter::Status(s) => s.is_empty(),
            Filter::Colour(s) => s.is_empty(),
            Filter::Values(s) => s.is_empty(),
            Filter::Keys(s) => s.is_empty(),
        }
    }

    /// As a query term on `field`.
    fn expr(&self, field: Field) -> Result<Expr, query::ParseError> {
        Ok(match self {
            Filter::Text(s) => {
                let s = s.trim();
                // Comparisons go straight after the name ("bpm>=128"); anything else
                // after a colon.
                let sep = if s.starts_with(['<', '>', '=']) {
                    ""
                } else {
                    ":"
                };
                let quoted = if s.contains(char::is_whitespace) && !s.starts_with('"') {
                    format!("\"{s}\"")
                } else {
                    s.to_string()
                };
                query::parse(&format!("{}{sep}{quoted}", field.name()))?.expr
            }
            Filter::Status(set) => Expr::Or(
                set.iter()
                    .map(|s| Expr::Cmp(Field::Status, Op::Eq, Value::Status(*s)))
                    .collect(),
            ),
            Filter::Colour(set) => Expr::Or(
                set.iter()
                    .map(|c| match c {
                        Some(c) => Expr::Cmp(Field::Colour, Op::Eq, Value::Num(*c as f64)),
                        None => {
                            Expr::Not(Box::new(Expr::Cmp(Field::Colour, Op::Ge, Value::Num(0.0))))
                        }
                    })
                    .collect(),
            ),
            Filter::Values(set) => Expr::Or(
                set.iter()
                    .map(|s| Expr::Cmp(field, Op::Eq, Value::Text(s.to_lowercase())))
                    .collect(),
            ),
            Filter::Keys(set) => Expr::Or(
                set.iter()
                    .map(|k| Expr::Cmp(Field::Key, Op::Eq, Value::Key(*k)))
                    .collect(),
            ),
        })
    }

    /// For the chip above the table.
    fn summary(&self) -> String {
        match self {
            Filter::Text(s) => s.trim().to_string(),
            Filter::Status(set) => set
                .iter()
                .map(|s| s.label())
                .collect::<Vec<_>>()
                .join(" or "),
            Filter::Colour(set) => set
                .iter()
                .map(|c| colour_name(*c))
                .collect::<Vec<_>>()
                .join(" or "),
            Filter::Values(set) => set.iter().cloned().collect::<Vec<_>>().join(" or "),
            Filter::Keys(set) => set
                .iter()
                .map(|k| key_name(*k))
                .collect::<Vec<_>>()
                .join(" or "),
        }
    }
}

/// One table's columns, sort and filters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TableState {
    /// The columns shown, in order, with their widths (points).
    pub columns: Vec<(ColumnId, f32)>,
    /// Sorted by this column (`None`: the list's own order).
    pub sort: Option<(ColumnId, Dir)>,
    /// Filters by column, all of which must match. Not kept between runs.
    #[serde(skip)]
    pub filters: Vec<(ColumnId, Filter)>,
    /// Columns sized by hand. The text columns not in it fit the library's longest
    /// value ([`auto_widths`]).
    pub sized: BTreeSet<ColumnId>,
    /// Bumped by "Fit columns to contents", so egui forgets the dragged widths.
    #[serde(skip)]
    pub fitted: u32,
    /// The download column was put in once, when the library first had bucket
    /// tracks ([`TableState::offer_download`]): taken out since, it stays out.
    pub download_offered: bool,
    /// The source column took the file name's place once
    /// ([`TableState::offer_source`]). False when missing from a kept table (not
    /// [`TableState::default`]'s, which is a new table's), so one kept from before
    /// is offered it.
    #[serde(default)]
    pub source_for_file: bool,
}

impl Default for TableState {
    fn default() -> TableState {
        TableView::Library.default_state()
    }
}

impl TableState {
    /// The duplicates: show which source each copy is in (its path on hover), in
    /// place of the file name. Once, for a table kept from before: the user may
    /// change it back.
    pub fn offer_source(&mut self) {
        if std::mem::replace(&mut self.source_for_file, true) {
            return;
        }
        let file = self.columns.iter().position(|c| c.0 == ColumnId::File);
        if self.shows(ColumnId::Source) {
            if let Some(at) = file {
                self.columns.remove(at);
            }
            return;
        }
        let source = (ColumnId::Source, def(ColumnId::Source).width);
        match file {
            Some(at) => self.columns[at] = source,
            None => self.columns.push(source),
        }
    }

    /// The library has bucket tracks: show which are downloaded, by putting the
    /// download column in (after the status, or first) if it isn't there. Once: the
    /// user may take it out again.
    pub fn offer_download(&mut self) {
        if std::mem::replace(&mut self.download_offered, true) {
            return;
        }
        if self.columns.iter().any(|c| c.0 == ColumnId::Download) {
            return;
        }
        let at = self
            .columns
            .iter()
            .position(|c| c.0 == ColumnId::Status)
            .map_or(0, |i| i + 1);
        self.columns
            .insert(at, (ColumnId::Download, def(ColumnId::Download).width));
    }

    /// Its sort as a list's order: a ranked list's own column's, or its field's.
    pub fn order(&self) -> super::rows::Order {
        super::rows::Order::of(self.sort, self.sort())
    }

    /// The sort for `core::query` (empty: the list's own order).
    pub fn sort(&self) -> Sort {
        match self.sort {
            Some((c, dir)) => match def(c).field {
                Some(f) => Sort(vec![(f, dir)]),
                None => Sort::default(),
            },
            None => Sort::default(),
        }
    }

    /// Every column filter as one query term, or what's wrong with one of them.
    pub fn filter(&self) -> Result<Expr, String> {
        let mut all = vec![];
        for (c, f) in &self.filters {
            let d = def(*c);
            let Some(field) = d.field else { continue };
            if f.is_empty() {
                continue;
            }
            all.push(f.expr(field).map_err(|e| format!("{}: {e}", d.name))?);
        }
        Ok(Expr::And(all))
    }

    /// What keeps the list out of its own order, in words: its sort and filters
    /// ("sorted by BPM", "filtered by key 8A"). `None`: nothing.
    pub fn out_of_order(&self) -> Option<String> {
        let mut why = Vec::new();
        if let Some((c, _)) = self.sort {
            why.push(format!("sorted by {}", def(c).name));
        }
        let filters: Vec<String> = self
            .filters
            .iter()
            .filter(|(_, f)| !f.is_empty())
            .map(|(c, f)| match f {
                Filter::Keys(keys) => {
                    let names: Vec<String> = keys.iter().map(|k| key_name(*k)).collect();
                    format!("key {}", names.join(", "))
                }
                Filter::Text(t) => format!("{} {}", def(*c).name, t.trim()),
                _ => def(*c).name.to_string(),
            })
            .collect();
        if !filters.is_empty() {
            why.push(format!("filtered by {}", filters.join(" and ")));
        }
        (!why.is_empty()).then(|| why.join(", "))
    }

    pub fn has_filters(&self) -> bool {
        self.filters.iter().any(|(_, f)| !f.is_empty())
    }

    fn filter_of(&self, c: ColumnId) -> Option<&Filter> {
        self.filters
            .iter()
            .find(|(id, f)| *id == c && !f.is_empty())
            .map(|(_, f)| f)
    }

    /// The values a column's [`Filter::Values`] picks (empty: it hasn't one).
    pub fn values(&self, c: ColumnId) -> BTreeSet<String> {
        match self.filter_of(c) {
            Some(Filter::Values(set)) => set.clone(),
            _ => BTreeSet::new(),
        }
    }

    /// Show only the rows whose column is `value`, whole (`None`: stop filtering by it).
    pub fn pick_value(&mut self, c: ColumnId, value: Option<String>) {
        self.filters.retain(|(id, _)| *id != c);
        if let Some(v) = value {
            self.filters.push((c, Filter::Values([v].into())));
        }
    }

    /// The keys the Key column's [`Filter::Keys`] picks (empty: it hasn't one).
    pub fn keys(&self) -> BTreeSet<Camelot> {
        match self.filter_of(ColumnId::Key) {
            Some(Filter::Keys(set)) => set.clone(),
            _ => BTreeSet::new(),
        }
    }

    /// Show only the rows in one of `keys` (none: stop filtering by key).
    pub fn set_keys(&mut self, keys: BTreeSet<Camelot>) {
        self.filters.retain(|(id, _)| *id != ColumnId::Key);
        if !keys.is_empty() {
            self.filters.push((ColumnId::Key, Filter::Keys(keys)));
        }
    }

    /// What's typed in a column's filter, if anything.
    pub fn text_filter(&self, c: ColumnId) -> Option<&str> {
        match self.filter_of(c) {
            Some(Filter::Text(s)) => Some(s.trim()),
            _ => None,
        }
    }

    /// Filter a column by text, as if typed in (`None`: stop filtering by it).
    pub fn set_text_filter(&mut self, c: ColumnId, text: Option<String>) {
        self.filters.retain(|(id, _)| *id != c);
        if let Some(t) = text {
            self.filters.push((c, Filter::Text(t)));
        }
    }

    /// The column's filter, made (empty, of the right kind) if it hasn't one.
    pub fn filter_mut(&mut self, c: ColumnId) -> &mut Filter {
        // Values or keys all let go of: the column's own kind again, to type in.
        self.filters.retain(|(id, f)| {
            !(*id == c
                && matches!(f, Filter::Values(s) if s.is_empty())
                    | matches!(f, Filter::Keys(s) if s.is_empty()))
        });
        if let Some(i) = self.filters.iter().position(|(id, _)| *id == c) {
            return &mut self.filters[i].1;
        }
        let f = match def(c).field {
            Some(Field::Status) => Filter::Status(BTreeSet::new()),
            Some(Field::Colour) => Filter::Colour(BTreeSet::new()),
            _ => Filter::Text(String::new()),
        };
        self.filters.push((c, f));
        &mut self.filters.last_mut().unwrap().1
    }

    /// A header click: up, down, then back to the list's own order. The "#" column
    /// goes straight back to it.
    pub fn click_sort(&mut self, c: ColumnId) {
        if def(c).field.is_none() {
            self.sort = None;
            return;
        }
        self.sort = match self.sort {
            Some((s, Dir::Asc)) if s == c => Some((c, Dir::Desc)),
            Some((s, Dir::Desc)) if s == c => None,
            _ => Some((c, Dir::Asc)),
        };
    }

    /// Show or hide a column (shown: at the end, at its default width).
    pub fn toggle_column(&mut self, c: ColumnId) {
        if let Some(i) = self.columns.iter().position(|(id, _)| *id == c) {
            if self.columns.len() > 1 {
                self.columns.remove(i);
                self.filters.retain(|(id, _)| *id != c);
                if self.sort.is_some_and(|(s, _)| s == c) {
                    self.sort = None;
                }
            }
        } else {
            self.columns.push((c, def(c).width));
        }
    }

    fn shows(&self, c: ColumnId) -> bool {
        self.columns.iter().any(|(id, _)| *id == c)
    }
}

/// Every view's table state, kept in `UiPrefs`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tables(pub HashMap<TableView, TableState>);

impl Tables {
    pub fn get_mut(&mut self, v: TableView) -> &mut TableState {
        self.0.entry(v).or_insert_with(|| v.default_state())
    }
}

// ---- the table ---------------------------------------------------------------------

/// One frame of a track table. Build it, then [`TrackTable::show`].
pub struct TrackTable<'a> {
    /// Unique among tables on screen.
    pub id: &'static str,
    pub rows: &'a [Row],
    pub state: &'a mut TableState,
    /// Which columns it can show.
    pub available: &'static [ColumnId],
    pub sel: &'a mut Selection,
    /// Where drags from it come from.
    pub origin: Origin,
    /// The crate, playlist or Flow listed, for the track menu's "Remove from".
    pub viewing: Option<CollectionId>,
    pub row_height: f32,
    /// Rows can be dragged to a new place (a playlist shown in its own order).
    pub reorder: bool,
    /// Why they can't, where they could otherwise (a playlist sorted, searched or
    /// filtered): shown by the pointer when they're dragged over it.
    pub no_reorder: Option<String>,
    /// Tracks from elsewhere can be dropped on it (a crate, playlist or Flow).
    pub takes_drops: bool,
    /// A playlist's tracks that are in it more than once, and where.
    pub repeats: Option<&'a HashMap<TrackId, Vec<usize>>>,
    /// Suggestions by track, for the tempo change and mix columns.
    pub scores: Option<&'a HashMap<TrackId, Scored>>,
    pub scroll_to: Option<usize>,
    /// Highlight the selected rows (the suggestions only do while focused).
    pub show_selection: bool,
}

/// What happened in the table this frame.
#[derive(Default, Debug)]
pub struct TableOut {
    /// A row was clicked: the list takes focus.
    pub clicked: bool,
    /// The sort or a filter changed: work the rows out again.
    pub changed: bool,
    /// Rows at these places were dragged to before this place.
    pub moved: Option<(Vec<usize>, usize)>,
    /// Tracks from another list were dropped, before this place (`None`: not over a
    /// row, so at the end).
    pub dropped: Option<(Vec<TrackId>, Option<usize>)>,
}

/// What a row asked for, carried out after the table is drawn.
enum RowAct {
    Click(Row, Mods),
    RightClick(Row),
    Drag(Row),
}

impl TrackTable<'_> {
    pub fn show(
        self,
        ui: &mut Ui,
        v: &CoreView,
        media: &mut Media,
        out: &mut Vec<Command>,
    ) -> TableOut {
        let TrackTable {
            id,
            rows,
            state,
            available,
            sel,
            origin,
            viewing,
            row_height,
            reorder,
            no_reorder,
            takes_drops,
            repeats,
            scores,
            scroll_to,
            show_selection,
        } = self;
        let mut res = TableOut::default();
        res.changed |= filter_chips(ui, state);

        // A solid scroll bar: it takes its own room inside the pane (a floating one
        // overlaps the pane's edge, where it fights a resize handle for the hover),
        // and it's always there to grab.
        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
        let auto = auto_widths(ui.ctx(), v.lib);
        // Hand-sized columns keep their width; the text ones fit their contents and
        // the rest start at their usual width. Then the text columns not sized by
        // hand take up the spare room, or give some up, so the table fits the pane.
        let natural: Vec<(ColumnId, f32)> = state
            .columns
            .iter()
            .map(|&(c, w)| {
                let w = match auto.get(&c) {
                    _ if state.sized.contains(&c) => w,
                    Some(&a) => a,
                    None => def(c).width,
                };
                (c, w)
            })
            .collect();
        let gaps = ui.spacing().item_spacing.x * natural.len() as f32
            + ui.spacing().scroll.allocated_width();
        let filled = fill(&natural, ui.available_width() - gaps, |c| {
            auto.contains_key(&c) && !state.sized.contains(&c)
        });
        // Kept as they are while a column is dragged: a new layout would end the drag.
        // So is which columns are sized by hand, for what the table is to egui
        // (below): the first drag of a column makes it one, and a table that became
        // another one halfway would lose the drag.
        // (Not while tracks are dragged: the list under them can become another one,
        // with columns of its own.)
        let keep = ui.id().with((id, "filled"));
        let dragging = ui.input(|i| i.pointer.primary_down()) && drag::payload(ui.ctx()).is_none();
        type Kept = (Vec<(ColumnId, f32)>, BTreeSet<ColumnId>);
        let (shown, sized): Kept = match ui.data(|d| d.get_temp::<Kept>(keep)) {
            Some(old) if dragging => old,
            _ => {
                let now = (filled, state.sized.clone());
                ui.data_mut(|d| d.insert_temp(keep, now.clone()));
                now
            }
        };
        // A different set of columns is a different table to egui (its saved widths
        // are by position), and so are new fitted widths, so they take effect.
        let salt: Vec<(ColumnId, u32)> = shown
            .iter()
            .map(|&(c, w)| (c, if sized.contains(&c) { 0 } else { w as u32 }))
            .collect();
        let mut header_click: Option<ColumnId> = None;
        let mut widths: Vec<(ColumnId, f32)> = vec![];
        let mut acts: Vec<RowAct> = vec![];
        let mut row_rects: Vec<(usize, egui::Rect)> = vec![];
        let mut outlines: Vec<(egui::Rect, Color32)> = vec![];
        let two_lines = row_height > 30.0;
        let state_now = state.clone();
        let mut menu_state: Option<TableState> = None;
        // Wider than its pane (columns dragged out, or more of them than fit at
        // their narrowest), it scrolls across, with a bar along the bottom.
        let area = egui::ScrollArea::horizontal()
            .id_salt((id, "across"))
            .auto_shrink(false)
            .show(ui, |ui| {
                let mut table = TableBuilder::new(ui)
                    .id_salt((id, salt, state.fitted))
                    .striped(true)
                    .sense(Sense::click_and_drag())
                    .cell_layout(egui::Layout::left_to_right(Align::Center));
                for &(c, w) in &shown {
                    let d = def(c);
                    table = table.column(if d.fixed {
                        Column::exact(d.width)
                    } else {
                        Column::initial(w).at_least(24.0).resizable(true).clip(true)
                    });
                }
                if let Some(r) = scroll_to {
                    table = table.scroll_to_row(r, Some(Align::Center));
                }

                let body = table
                    .header(20.0, |mut h| {
                        for &(c, _) in &shown {
                            // The column's width (not the header's contents').
                            let mut col_w = 0.0;
                            h.col(|ui| {
                                col_w = ui.max_rect().width();
                                let r = ui.interact(
                                    ui.max_rect(),
                                    ui.id().with(("header", c)),
                                    Sense::click(),
                                );
                                header_label(ui, c, &state_now);
                                if r.clicked() {
                                    header_click = Some(c);
                                }
                                r.on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .context_menu(|ui| {
                                        let s = menu_state.get_or_insert_with(|| state_now.clone());
                                        header_menu(ui, c, s, available, v);
                                    });
                            });
                            widths.push((c, col_w));
                        }
                    })
                    .body(|body| {
                        body.rows(row_height, rows.len(), |mut row| {
                            let i = row.index();
                            let entry = rows[i];
                            let tid = entry.track;
                            let Some(t) = v.lib.get(tid) else { return };
                            row.set_selected(show_selection && sel.contains(entry));
                            // No highlight for the row under the mouse: it flickers down the
                            // list as the pointer crosses it, and says nothing (the selection
                            // and the tracks on the decks have their own marks).
                            row.set_hovered(false);
                            let loaded_on = v.loaded.iter().find(|l| l.0 == tid).map(|l| l.1);
                            // A streaming service's track: shown, greyed, as it can't play.
                            let stream = t.stream.is_some();
                            for &(c, _) in &shown {
                                row.col(|ui| {
                                    // Scrolled out of the pane sideways: nothing to
                                    // draw (nor a widget where it can't be seen).
                                    if !ui.is_rect_visible(ui.max_rect()) {
                                        return;
                                    }
                                    if stream {
                                        ui.multiply_opacity(STREAM_OPACITY);
                                    }
                                    let mut cell = Cell {
                                        t,
                                        v: *v,
                                        media: &mut *media,
                                        score: scores.and_then(|s| s.get(&tid)),
                                        row: i,
                                        two_lines,
                                        sel,
                                        rows,
                                        copies: repeats
                                            .and_then(|r| r.get(&tid))
                                            .map_or(&[], Vec::as_slice),
                                        out: &mut *out,
                                    };
                                    (def(c).cell)(ui, &mut cell);
                                });
                            }
                            let resp = row.response();
                            row_rects.push((i, resp.rect));
                            if let Some(d) = loaded_on {
                                outlines.push((resp.rect, THEME.deck_colour(d)));
                            }
                            if resp.clicked() {
                                let m = resp.ctx.input(|i| i.modifiers);
                                acts.push(RowAct::Click(
                                    entry,
                                    Mods {
                                        shift: m.shift,
                                        command: m.command,
                                    },
                                ));
                            }
                            if resp.double_clicked() && !stream {
                                out.push(LibraryCmd::Load(tid).into());
                            }
                            if resp.secondary_clicked() {
                                acts.push(RowAct::RightClick(entry));
                            }
                            if resp.drag_started() && !stream {
                                acts.push(RowAct::Drag(entry));
                            }
                            if resp.dragged() {
                                resp.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                            }
                            resp.context_menu(|ui| {
                                let on = if sel.contains(entry) {
                                    sel.in_order(rows)
                                } else {
                                    vec![entry]
                                };
                                let entries = if entry.at.is_some() { &on[..] } else { &[] };
                                let at = MenuAt { viewing, entries };
                                track_menu(ui, &tracks_of(&on), v, at, out);
                            });
                        });
                    });
                body.inner_rect
            })
            .inner;
        // The tracks on a player: outlined in its colour, over the rows.
        let p = ui.painter().with_clip_rect(area);
        for (rect, colour) in outlines {
            p.rect_stroke(rect, 2.0, Stroke::new(1.5_f32, colour), StrokeKind::Inside);
        }

        // The header's changes.
        if let Some(s) = menu_state.filter(|s| *s != state_now) {
            *state = s;
            res.changed = true;
        }
        if let Some(c) = header_click {
            state.click_sort(c);
            res.changed = true;
        }
        // Widths as dragged (not as a new table first lays itself out).
        for (c, w) in widths.into_iter().filter(|_| dragging) {
            // Dragged: its width moved from what it was given.
            let given = shown.iter().find(|e| e.0 == c).map_or(w, |e| e.1);
            if (given - w).abs() <= 0.5 {
                continue;
            }
            if let Some(e) = state.columns.iter_mut().find(|e| e.0 == c)
                && !def(c).fixed
            {
                e.1 = w;
                state.sized.insert(c);
            }
        }

        // The rows'.
        for a in acts {
            match a {
                RowAct::Click(row, m) => {
                    sel.click(row, rows, m);
                    res.clicked = true;
                }
                RowAct::RightClick(row) => {
                    sel.right_click(row);
                    res.clicked = true;
                }
                RowAct::Drag(row) => {
                    // The list takes focus, so a load from the drag knows where from.
                    res.clicked = true;
                    if !sel.contains(row) {
                        sel.select_only(row);
                    }
                    let picked = sel.in_order(rows);
                    let payload = DragPayload::Tracks {
                        ids: picked.iter().map(|r| r.track).collect(),
                        origin,
                        entries: picked.iter().filter_map(|r| r.at).collect(),
                    };
                    egui::DragAndDrop::set_payload(ui.ctx(), payload);
                }
            }
        }

        // Dropping on the table: reorder our own rows, or take others'.
        if let Some(p) = drag::payload(ui.ctx())
            && let DragPayload::Tracks {
                ids,
                origin: from,
                entries,
            } = p.as_ref()
            && let Some(at) = ui.ctx().pointer_hover_pos().filter(|p| area.contains(*p))
        {
            let ours = *from == origin;
            if ours
                && !reorder
                && let Some(why) = &no_reorder
            {
                cant_reorder(ui, at, why);
            }
            if (ours && reorder) || (!ours && takes_drops) {
                let place = drop_place(&row_rects, at.y);
                let line_y = match place {
                    Some(p) => row_rects
                        .iter()
                        .find(|(i, _)| *i == p)
                        .map(|(_, r)| r.top())
                        .or_else(|| row_rects.last().map(|(_, r)| r.bottom())),
                    None => row_rects.last().map(|(_, r)| r.bottom()),
                };
                let painter = ui.painter_at(area);
                if ours || place.is_some() {
                    if let Some(y) = line_y {
                        painter.line_segment(
                            [pos2(area.left(), y), pos2(area.right(), y)],
                            Stroke::new(2.0_f32, THEME.accent),
                        );
                    }
                } else {
                    painter.rect_stroke(
                        area,
                        3,
                        Stroke::new(1.0_f32, THEME.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                if ui.input(|i| i.pointer.any_released()) {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    if ours {
                        // (Its rows are its entries, in order: a row's place is a
                        // position.)
                        let to = place.unwrap_or(rows.len());
                        res.moved = Some((entries.clone(), to));
                    } else {
                        res.dropped = Some((ids.clone(), place));
                    }
                }
            }
        }
        res
    }
}

/// A note by the pointer (at `at`): the rows dragged over their own list can't go in
/// a new place, and why.
fn cant_reorder(ui: &Ui, at: egui::Pos2, why: &str) {
    let text = format!("Can't reorder: the list is {why}");
    let layer = egui::LayerId::new(egui::Order::Tooltip, ui.id().with("cant-reorder"));
    let painter = ui.ctx().layer_painter(layer);
    let galley = painter.layout(
        text,
        egui::FontId::proportional(13.0),
        Color32::from_gray(20),
        320.0,
    );
    // Above the pointer: the dragged tracks' label is below it.
    let pad = vec2(8.0, 5.0);
    let size = galley.size() + 2.0 * pad;
    let min = at + vec2(12.0, -size.y - 12.0);
    let rect = egui::Rect::from_min_size(min, size);
    painter.rect_filled(rect, 4.0, THEME.warn);
    painter.galley(min + pad, galley, Color32::from_gray(20));
}

/// The place a drop at height `y` goes before: the row whose top half it's over, the
/// one after for the bottom half. `None` below the last row drawn.
fn drop_place(rows: &[(usize, egui::Rect)], y: f32) -> Option<usize> {
    for (i, r) in rows {
        if y < r.center().y {
            return Some(*i);
        }
        if y < r.bottom() {
            return Some(i + 1);
        }
    }
    None
}

/// The header's text: the name, a sort arrow, in the accent colour when filtered.
fn header_label(ui: &mut Ui, c: ColumnId, s: &TableState) {
    let d = def(c);
    let arrow = match s.sort {
        Some((sc, Dir::Asc)) if sc == c => " ⏶",
        Some((sc, Dir::Desc)) if sc == c => " ⏷",
        _ => "",
    };
    let colour = if s.filter_of(c).is_some() {
        THEME.accent
    } else {
        THEME.muted
    };
    let text = RichText::new(format!("{}{arrow}", d.title))
        .size(11.0)
        .color(colour);
    let tip = match d.field {
        Some(_) => format!(
            "{}: click to sort, right-click to filter or pick columns",
            d.name
        ),
        None => format!("{}: right-click to pick columns", d.name),
    };
    ui.add(egui::Label::new(text).selectable(false).truncate())
        .on_hover_text(tip);
}

/// Right-click on a header: sort, filter by this column, pick the columns.
fn header_menu(ui: &mut Ui, c: ColumnId, s: &mut TableState, available: &[ColumnId], v: &CoreView) {
    let d = def(c);
    if let Some(field) = d.field {
        ui.horizontal(|ui| {
            for (label, dir) in [("Sort up", Dir::Asc), ("Sort down", Dir::Desc)] {
                if ui
                    .selectable_label(s.sort == Some((c, dir)), label)
                    .clicked()
                {
                    s.sort = Some((c, dir));
                }
            }
            if ui
                .selectable_label(s.sort.is_none(), "List order")
                .clicked()
            {
                s.sort = None;
            }
        });
        ui.separator();
        ui.label(
            RichText::new(format!("Show only, by {}", d.name.to_lowercase())).color(THEME.muted),
        );
        match s.filter_mut(c) {
            Filter::Text(text) => {
                let hint = match field {
                    Field::Bpm => "120-126  or  >=128",
                    Field::Key => "8A  or  Am",
                    Field::Duration => "<5:00",
                    Field::Energy => "7-10",
                    Field::Rating => ">=4",
                    Field::Plays => ">=3",
                    Field::LastPlayed => "<7  (days ago)",
                    _ => "words",
                };
                let r = ui.add(
                    egui::TextEdit::singleline(text)
                        .hint_text(hint)
                        .desired_width(180.0),
                );
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    ui.close();
                }
            }
            Filter::Status(set) => {
                for st in Status::ALL {
                    let mut on = set.contains(&st);
                    if ui.checkbox(&mut on, st.label()).changed() {
                        if on {
                            set.insert(st);
                        } else {
                            set.remove(&st);
                        }
                    }
                }
            }
            Filter::Colour(set) => {
                let mut colours: BTreeSet<Option<u32>> =
                    v.lib.tracks().iter().map(|t| t.colour).collect();
                colours.insert(None);
                for col in colours {
                    let mut on = set.contains(&col);
                    ui.horizontal(|ui| {
                        swatch(ui, col);
                        if ui.checkbox(&mut on, colour_name(col)).changed() {
                            if on {
                                set.insert(col);
                            } else {
                                set.remove(&col);
                            }
                        }
                    });
                }
            }
            Filter::Values(set) => {
                // Picked in the bucket's pane: here they can only be let go of.
                for value in set.clone() {
                    let mut on = true;
                    if ui.checkbox(&mut on, &value).changed() {
                        set.remove(&value);
                    }
                }
            }
            Filter::Keys(set) => {
                // Picked on the Camelot wheel: here they can only be let go of.
                for k in set.clone() {
                    let mut on = true;
                    if ui.checkbox(&mut on, key_name(k)).changed() {
                        set.remove(&k);
                    }
                }
            }
        }
        if s.filter_of(c).is_some() && ui.button("Clear this filter").clicked() {
            s.filters.retain(|(id, _)| *id != c);
            ui.close();
        }
        ui.separator();
    } else if c == ColumnId::Index && ui.button("List order").clicked() {
        s.sort = None;
        ui.close();
    }
    ui.menu_button("Columns", |ui| {
        for &a in available {
            let mut on = s.shows(a);
            if ui.checkbox(&mut on, def(a).name).changed() {
                s.toggle_column(a);
            }
        }
    });
    if !s.sized.is_empty() && ui.button("Fit columns to contents").clicked() {
        s.sized.clear();
        s.fitted += 1;
        ui.close();
    }
    if s.has_filters() && ui.button("Clear all filters").clicked() {
        s.filters.clear();
        ui.close();
    }
    // An empty filter is made each frame the menu shows one; don't keep it.
    s.filters.retain(|(_, f)| !f.is_empty());
}

/// The filters in use, as chips over the table; clicking one clears it. True if
/// one was cleared.
fn filter_chips(ui: &mut Ui, s: &mut TableState) -> bool {
    if !s.has_filters() {
        return false;
    }
    let error = s.filter().err();
    let mut clear: Option<ColumnId> = None;
    ui.horizontal_wrapped(|ui| {
        crate::ui::widgets::muted(ui, "Only:");
        for (c, f) in &s.filters {
            if f.is_empty() {
                continue;
            }
            let text = format!("{} {}  x", def(*c).name, f.summary());
            if ui
                .add(Pill::new(&text, Intent::Info))
                .on_hover_text("Click to clear (right-click the column's header to change it)")
                .clicked()
            {
                clear = Some(*c);
            }
        }
        if let Some(e) = &error {
            ui.label(RichText::new(e).size(11.0).color(THEME.bad));
        }
    });
    if let Some(c) = clear {
        s.filters.retain(|(id, _)| *id != c);
        return true;
    }
    false
}

// ---- cells ---------------------------------------------------------------------------

/// Fit the columns into `room`: the ones `grows` picks share what's spare, or
/// give up width when there's too little, each by its share of their width but not
/// below [`FIT_MIN`]. The rest keep theirs.
fn fill(
    natural: &[(ColumnId, f32)],
    room: f32,
    grows: impl Fn(ColumnId) -> bool,
) -> Vec<(ColumnId, f32)> {
    let fixed: f32 = natural.iter().filter(|c| !grows(c.0)).map(|c| c.1).sum();
    let growing: f32 = natural.iter().filter(|c| grows(c.0)).map(|c| c.1).sum();
    if growing <= 0.0 {
        return natural.to_vec();
    }
    let scale = (room - fixed).max(0.0) / growing;
    natural
        .iter()
        .map(|&(c, w)| match grows(c) {
            true => (c, (w * scale).floor().max(FIT_MIN.min(w))),
            false => (c, w),
        })
        .collect()
}

/// The narrowest [`fill`] squeezes a column to.
const FIT_MIN: f32 = 60.0;

/// The widest a column grows to fit its contents.
const AUTO_MAX: f32 = 420.0;

/// The columns that fit their contents.
const AUTO: [ColumnId; 6] = [
    ColumnId::Title,
    ColumnId::Artist,
    ColumnId::Album,
    ColumnId::Genre,
    ColumnId::Comment,
    ColumnId::File,
];

/// The text an [`AUTO`] column shows.
fn cell_text(c: ColumnId, t: &Track) -> &str {
    match c {
        ColumnId::Title => &t.title,
        ColumnId::Artist => &t.artist,
        ColumnId::Album => &t.album,
        ColumnId::Genre => &t.genre,
        ColumnId::Comment => &t.comment,
        ColumnId::File => t
            .path
            .rsplit(std::path::is_separator)
            .next()
            .unwrap_or(&t.path),
        _ => "",
    }
}

/// Each [`AUTO`] column's width to fit the library's longest value in it (and its
/// header), up to [`AUTO_MAX`]. Worked out again when the library changes.
pub fn auto_widths(
    ctx: &egui::Context,
    lib: &crate::core::index::LibraryIndex,
) -> HashMap<ColumnId, f32> {
    let id = egui::Id::new("table-auto-widths");
    if let Some((rev, w)) = ctx.data(|d| d.get_temp::<(u64, HashMap<ColumnId, f32>)>(id))
        && rev == lib.rev()
    {
        return w;
    }
    let font = egui::TextStyle::Body.resolve(&ctx.style());
    let width = |s: &str| {
        ctx.fonts_mut(|f| {
            f.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE)
                .size()
                .x
        })
    };
    let mut out = HashMap::new();
    for c in AUTO {
        // The longest few by characters: in a proportional font the widest is one of
        // those, near enough.
        let mut texts: Vec<&str> = lib.tracks().iter().map(|t| cell_text(c, t)).collect();
        texts.sort_unstable_by_key(|t| std::cmp::Reverse(t.chars().count()));
        texts.dedup();
        let widest = texts.iter().take(20).map(|t| width(t)).fold(0.0, f32::max);
        // Room for the sort arrow beside the header, and the cell's margins.
        let header = width(def(c).title) + 24.0;
        out.insert(c, (widest + 12.0).max(header).clamp(40.0, AUTO_MAX));
    }
    ctx.data_mut(|d| d.insert_temp(id, (lib.rev(), out.clone())));
    out
}

/// Which sources a track's copies are in, by name ("Music", "My bucket"): the
/// source holding its file on this computer, then the bucket holding its object.
/// A copy in no source's folder (imported from another program's library, say)
/// shows its folder instead.
fn source_text(t: &Track, sources: &[Source]) -> String {
    if let Some(stream) = &t.stream {
        return stream.name().to_string();
    }
    let named = |path: &str| {
        sources
            .iter()
            .filter_map(|s| {
                let loc = s.location.as_ref()?.to_string_lossy();
                let loc = loc.trim_end_matches(['/', '\\']);
                let rest = path.strip_prefix(loc)?;
                rest.starts_with(['/', '\\'])
                    .then(|| (loc.len(), s.name.clone()))
            })
            .max_by_key(|(n, _)| *n)
            .map(|(_, name)| name)
    };
    let folder = |path: &str| {
        path.rsplit_once(['/', '\\'])
            .map_or(path, |(dir, _)| dir)
            .to_string()
    };
    let mut parts = vec![];
    if !crate::core::bucket::in_bucket(&t.path) {
        parts.push(named(&t.path).unwrap_or_else(|| folder(&t.path)));
    }
    if let Some(url) = &t.remote {
        parts.push(named(url).unwrap_or_else(|| {
            // s3://bucket/key: the bucket.
            let mut it = url.splitn(4, '/');
            it.by_ref().take(3).collect::<Vec<_>>().join("/")
        }));
    }
    parts.join(" + ")
}

/// How visible a streaming track's row is: greyed, as earshot can't play it.
const STREAM_OPACITY: f32 = 0.4;

/// A grey cell, cut short to fit.
fn muted_cell(ui: &mut Ui, s: &str) {
    ui.add(
        egui::Label::new(RichText::new(s).color(THEME.muted))
            .truncate()
            .selectable(false),
    );
}

/// Muted, against the cell's right edge (numbers).
fn right(ui: &mut Ui, s: &str) {
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        muted_cell(ui, s)
    });
}

/// How long ago a unix time was, roughly: "3 days ago".
pub fn ago(unix: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let mins = (now - unix).max(0) / 60;
    let (n, unit) = match mins {
        0 => return "just now".into(),
        1..60 => (mins, "minute"),
        60..1440 => (mins / 60, "hour"),
        1440..20160 => (mins / 1440, "day"),
        20160..86400 => (mins / 10080, "week"),
        86400..525600 => (mins / 43200, "month"),
        _ => (mins / 525600, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn index_cell(ui: &mut Ui, c: &mut Cell) {
    // A playlist's own number, however it's sorted.
    let at = c.rows[c.row].at.unwrap_or(c.row);
    muted_cell(ui, &(at + 1).to_string());
}

fn wave_cell(ui: &mut Ui, c: &mut Cell) {
    if let Some(tex) = c.media.thumb(ui.ctx(), c.t.id) {
        ui.add(egui::Image::new((tex, vec2(96.0, 18.0))));
    }
}

fn bpm_cell(ui: &mut Ui, c: &mut Cell) {
    let t = c.t;
    let bpm = t
        .bpm
        .map(|b| format!("{b:.2}"))
        .unwrap_or_else(|| "-".into());
    let text = RichText::new(bpm).color(THEME.muted);
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        ui.add(
            egui::Label::new(if t.has_grid() { text } else { text.italics() }).selectable(false),
        )
        .on_hover_text(if t.analysed() {
            "From the detailed analysis, or a grid fixed by hand or imported"
        } else if t.quick() {
            "From the quick grid"
        } else {
            "From the file's tag (not analysed)"
        });
    });
}

fn change_cell(ui: &mut Ui, c: &mut Cell) {
    let Some(s) = c.score else { return };
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
        let ch = s
            .tempo_change
            .map(|c| match c * 100.0 {
                // No "-0.0%" for a change too small to show.
                p if p.abs() < 0.05 => "0.0%".to_string(),
                p => format!("{p:+.1}%"),
            })
            .unwrap_or_default();
        ui.add(egui::Label::new(RichText::new(ch).size(11.0).color(THEME.muted)).selectable(false))
            .on_hover_text("Tempo change needed (allowing half or double time)");
    });
}

fn colour_cell(ui: &mut Ui, c: &mut Cell) {
    if c.t.colour.is_some() {
        swatch(ui, c.t.colour);
    }
}

/// A small square of the track's colour (an outline for none).
fn swatch(ui: &mut Ui, c: Option<u32>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    match c {
        Some(c) => ui.painter().rect_filled(rect, 2, rgb(c)),
        None => ui.painter().rect_stroke(
            rect.shrink(0.5),
            2,
            Stroke::new(1.0_f32, THEME.line),
            egui::StrokeKind::Inside,
        ),
    };
    resp.on_hover_text(colour_name(c));
}

/// A colour's name in the cue palette, else its hex.
fn colour_name(c: Option<u32>) -> String {
    match c {
        None => "No colour".into(),
        Some(c) => CUE_PALETTE
            .iter()
            .find(|(p, _)| *p == c)
            .map_or_else(|| format!("#{c:06x}"), |(_, n)| n.to_string()),
    }
}

/// The stars; a click rates the track (or the selection, when it's in it), as an
/// undoable edit.
fn rating_cell(ui: &mut Ui, c: &mut Cell) {
    if let Some(n) = stars(ui, c.t.rating.unwrap_or(0)) {
        let tracks = c.targets();
        let value = (n > 0).then_some(edit::Value::Rating(n));
        c.out.push(
            EditCmd::Set {
                tracks,
                values: vec![(edit::Field::Rating, value)],
            }
            .into(),
        );
    }
}

/// Five stars, `n` of them filled.
/// Clicking star k returns k (1-5), or 0 for the one already set (to clear it).
pub fn stars(ui: &mut Ui, n: u8) -> Option<u8> {
    let size = 11.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(size * 5.0 + 4.0, 16.0), Sense::click());
    let p = ui.painter();
    for i in 0..5u8 {
        let c = pos2(rect.left() + size * (i as f32 + 0.5), rect.center().y);
        let pts: Vec<egui::Pos2> = (0..10)
            .map(|k| {
                let r = if k % 2 == 0 { size * 0.48 } else { size * 0.2 };
                let a = std::f32::consts::PI * (k as f32 / 5.0) - std::f32::consts::FRAC_PI_2;
                c + vec2(a.cos(), a.sin()) * r
            })
            .collect();
        if i < n {
            // A star is convex from its centre: a fan of triangles fills it.
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(c, THEME.warn);
            for q in &pts {
                mesh.colored_vertex(*q, THEME.warn);
            }
            for k in 0..10u32 {
                mesh.add_triangle(0, 1 + k, 1 + (k + 1) % 10);
            }
            p.add(mesh);
        } else {
            p.add(egui::Shape::closed_line(
                pts,
                Stroke::new(1.0_f32, THEME.line),
            ));
        }
    }
    let resp = resp.on_hover_text(match n {
        0 => "No rating (click a star to rate)".to_string(),
        n => format!("{n} of 5 (click a star to change it)"),
    });
    let at = resp.interact_pointer_pos().filter(|_| resp.clicked())?;
    let k = (((at.x - rect.left()) / size).floor() as i32 + 1).clamp(1, 5) as u8;
    Some(if k == n { 0 } else { k })
}

/// The Camelot move from the reference's key: plain for a safe one, coloured for a
/// bold one, muted for a clash. What it is on hover.
fn mix_cell(ui: &mut Ui, c: &mut Cell) {
    let Some(m) = c.score.and_then(|s| s.mix) else {
        return;
    };
    let text = RichText::new(m.label()).size(11.0);
    let text = match m {
        crate::core::suggest::Move::Clash => text.color(THEME.muted),
        m if m.safe() => text,
        _ => text.color(THEME.warn),
    };
    ui.add(egui::Label::new(text).selectable(false))
        .on_hover_text(m.describe());
}

#[cfg(test)]
mod tests {
    /// What keeps a list out of its own order, in words.
    #[test]
    fn out_of_order_says_why() {
        use crate::core::keys::parse_key;
        let mut t = TableView::Playlist.default_state();
        assert_eq!(t.out_of_order(), None);
        t.set_keys([parse_key("8A").unwrap(), parse_key("9A").unwrap()].into());
        assert_eq!(t.out_of_order().as_deref(), Some("filtered by key 8A, 9A"));
        t.set_text_filter(ColumnId::Bpm, Some(" 120-126 ".into()));
        t.sort = Some((ColumnId::Title, query::Dir::Asc));
        assert_eq!(
            t.out_of_order().as_deref(),
            Some("sorted by Title, filtered by key 8A, 9A and BPM 120-126")
        );
        // An empty filter is none.
        t.set_keys(Default::default());
        t.set_text_filter(ColumnId::Bpm, Some("  ".into()));
        t.sort = None;
        assert_eq!(t.out_of_order(), None);
    }

    use super::*;

    #[test]
    fn spare_room_goes_to_the_growing_columns_by_their_width() {
        use ColumnId::*;
        let natural = [(Title, 200.0), (Artist, 100.0), (Bpm, 56.0)];
        let grows = |c| c != Bpm;
        assert_eq!(
            fill(&natural, 656.0, grows),
            [(Title, 400.0), (Artist, 200.0), (Bpm, 56.0)]
        );
        // Too little room: they give up width by their shares, down to FIT_MIN.
        assert_eq!(
            fill(&natural, 206.0, grows),
            [(Title, 100.0), (Artist, 60.0), (Bpm, 56.0)]
        );
        assert_eq!(
            fill(&natural, 0.0, grows),
            [(Title, 60.0), (Artist, 60.0), (Bpm, 56.0)]
        );
        // Nothing to grow: left as it is.
        assert_eq!(fill(&natural, 900.0, |_| false), natural);
    }

    #[test]
    fn picked_values_filter_whole_and_can_be_let_go_of() {
        let mut s = TableView::Bucket.default_state();
        s.pick_value(ColumnId::Genre, Some("Deep House".into()));
        s.pick_value(ColumnId::Artist, Some("Daft".into()));
        assert_eq!(s.values(ColumnId::Genre), ["Deep House".to_string()].into());
        let is = |f, v: &str| Expr::Or(vec![Expr::Cmp(f, Op::Eq, Value::Text(v.into()))]);
        let want = Expr::And(vec![
            is(Field::Genre, "deep house"),
            is(Field::Artist, "daft"),
        ]);
        assert_eq!(s.filter(), Ok(want));
        // Picking another replaces it; "Any" drops it.
        s.pick_value(ColumnId::Artist, Some("Someone".into()));
        assert_eq!(s.values(ColumnId::Artist), ["Someone".to_string()].into());
        s.pick_value(ColumnId::Artist, None);
        assert!(s.values(ColumnId::Artist).is_empty());
        // Unticked in the header: typing a filter there works again.
        if let Filter::Values(set) = s.filter_mut(ColumnId::Genre) {
            set.clear();
        }
        assert!(matches!(s.filter_mut(ColumnId::Genre), Filter::Text(_)));
    }

    #[test]
    fn column_filters_become_query_terms() {
        let mut s = TableView::Library.default_state();
        assert_eq!(s.filter(), Ok(Expr::And(vec![])));
        *s.filter_mut(ColumnId::Bpm) = Filter::Text("120-126".into());
        *s.filter_mut(ColumnId::Rating) = Filter::Text(">=4".into());
        *s.filter_mut(ColumnId::Artist) = Filter::Text("daft punk".into());
        if let Filter::Status(set) = s.filter_mut(ColumnId::Status) {
            set.extend([Status::Busy, Status::Attention]);
        }
        let want = query::parse(
            "bpm:120-126 rating>=4 artist:\"daft punk\" (status:busy OR status:attention)",
        )
        .unwrap()
        .expr;
        assert_eq!(s.filter(), Ok(want));
        assert!(s.has_filters());
        *s.filter_mut(ColumnId::Key) = Filter::Text("H".into());
        assert!(s.filter().unwrap_err().starts_with("Key"));
    }

    #[test]
    fn colour_filter_and_sort_clicks() {
        let mut s = TableView::Library.default_state();
        if let Filter::Colour(set) = s.filter_mut(ColumnId::Colour) {
            set.insert(None);
            set.insert(Some(0x10));
        }
        let cx = ();
        let mut l = crate::core::track::lib_track(1, "a", "b");
        let e = s.filter().unwrap();
        assert!(query::eval(&e, &Track::new(l.clone()), &cx), "no colour");
        l.colour = Some(0x10);
        assert!(query::eval(&e, &Track::new(l.clone()), &cx));
        l.colour = Some(0x20);
        assert!(!query::eval(&e, &Track::new(l), &cx));

        s.click_sort(ColumnId::Bpm);
        assert_eq!(s.sort(), Sort(vec![(Field::Bpm, Dir::Asc)]));
        s.click_sort(ColumnId::Bpm);
        assert_eq!(s.sort(), Sort(vec![(Field::Bpm, Dir::Desc)]));
        s.click_sort(ColumnId::Bpm);
        assert_eq!(s.sort(), Sort::default());
        s.click_sort(ColumnId::Status);
        assert_eq!(s.sort(), Sort(vec![(Field::Status, Dir::Asc)]));
        s.click_sort(ColumnId::Index);
        assert_eq!(s.sort, None, "# is the list's own order");
    }

    #[test]
    fn columns_come_and_go() {
        let mut s = TableView::Library.default_state();
        assert!(!s.shows(ColumnId::Rating));
        s.toggle_column(ColumnId::Rating);
        assert_eq!(
            s.columns.last(),
            Some(&(ColumnId::Rating, def(ColumnId::Rating).width))
        );
        s.sort = Some((ColumnId::Rating, Dir::Asc));
        *s.filter_mut(ColumnId::Rating) = Filter::Text("4".into());
        s.toggle_column(ColumnId::Rating);
        assert!(!s.shows(ColumnId::Rating) && s.sort.is_none() && !s.has_filters());
        // Every column a view can show has a def, and the defaults are among them.
        for v in [TableView::Library, TableView::Playlist, TableView::Suggest] {
            for (c, _) in v.default_state().columns {
                assert!(v.available().contains(&c), "{v:?} {c:?}");
            }
        }
    }

    #[test]
    fn the_source_column_names_the_sources_a_tracks_copies_are_in() {
        use crate::core::sources::{SourceConfig, SourceKind};
        use std::path::{Path, PathBuf};
        let source = |id, kind, name: &str, loc: PathBuf| Source {
            id,
            kind,
            name: name.into(),
            location: Some(loc),
            config: SourceConfig::default(),
            enabled: true,
        };
        let home = Path::new("home").join("me");
        let music = home.join("Music");
        let sources = [
            source(1, SourceKind::Folder, "Music", music.clone()),
            // (With a separator at the end: `join("")` puts one there.)
            source(2, SourceKind::Folder, "House", music.join("House").join("")),
            source(3, SourceKind::S3, "Cloud", "s3://tunes/dj".into()),
        ];
        let track = |path: &str, remote: Option<&str>| {
            let mut t = Track::new(crate::core::track::lib_track(1, "t", "a"));
            t.path = path.into();
            t.remote = remote.map(Into::into);
            t
        };
        let local = |p: PathBuf| track(&p.to_string_lossy(), None);
        let text = |t: &Track| source_text(t, &sources);
        assert_eq!(text(&local(music.join("a.mp3"))), "Music");
        // The innermost source.
        assert_eq!(text(&local(music.join("House").join("b.mp3"))), "House");
        // Not a prefix of a name.
        let musical = home.join("Musical");
        assert_eq!(
            text(&local(musical.join("c.mp3"))),
            musical.to_string_lossy()
        );
        let url = "s3://tunes/dj/d.mp3";
        assert_eq!(text(&track(url, Some(url))), "Cloud");
        assert_eq!(
            text(&track(&music.join("d.mp3").to_string_lossy(), Some(url))),
            "Music + Cloud"
        );
        let other = "s3://other/e.mp3";
        assert_eq!(text(&track(other, Some(other))), "s3://other");
    }

    #[test]
    fn a_kept_duplicates_table_gets_the_source_for_the_file_name_once() {
        let ids = |s: &TableState| s.columns.iter().map(|c| c.0).collect::<Vec<_>>();
        let new = TableView::Duplicates.default_state();
        assert!(new.shows(ColumnId::Source) && !new.shows(ColumnId::File));
        // As kept from before there was one: the flag missing from what was saved.
        let mut s: TableState =
            serde_json::from_str(r#"{"columns":[["Title",200.0],["File",160.0],["Time",44.0]]}"#)
                .unwrap();
        assert!(!s.source_for_file);
        s.offer_source();
        use ColumnId::*;
        assert_eq!(ids(&s), [Title, Source, Time]);
        // Changed back, it stays.
        s.toggle_column(Source);
        s.toggle_column(File);
        s.offer_source();
        assert!(s.shows(File) && !s.shows(Source));
        // Kept with both: the file name goes.
        let mut s: TableState = serde_json::from_str(
            r#"{"columns":[["Source",140.0],["File",160.0]],"source_offered":true}"#,
        )
        .unwrap();
        s.offer_source();
        assert_eq!(ids(&s), [Source]);
    }

    #[test]
    fn ago_in_words() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(ago(now - 30), "just now");
        assert_eq!(ago(now - 600), "10 minutes ago");
        assert_eq!(ago(now - 3600), "1 hour ago");
        assert_eq!(ago(now - 3 * 86_400 - 5), "3 days ago");
        assert_eq!(ago(now - 15 * 86_400), "2 weeks ago");
        assert_eq!(ago(now - 70 * 86_400), "2 months ago");
        assert_eq!(ago(now - 800 * 86_400), "2 years ago");
    }

    #[test]
    fn drops_land_between_rows() {
        let r = |i: usize| {
            (
                i,
                egui::Rect::from_min_size(pos2(0.0, i as f32 * 20.0), vec2(100.0, 20.0)),
            )
        };
        let rows = [r(3), r(4), r(5)];
        assert_eq!(drop_place(&rows, 61.0), Some(3), "top half of row 3");
        assert_eq!(drop_place(&rows, 75.0), Some(4), "bottom half");
        assert_eq!(drop_place(&rows, 119.0), Some(6));
        assert_eq!(drop_place(&rows, 130.0), None, "below them all");
    }
}
