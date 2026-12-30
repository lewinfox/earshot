//! The one way a list's rows are worked out: the tracks it's drawn from, those that
//! meet its filter, in its order. The library's list, another library's and the
//! suggestions each say where their tracks come from ([`Among`]), what filters them
//! (their table's column filters, a search) and how they're sorted ([`Order`]); this
//! does the rest.

use std::cmp::Ordering;

use super::table::ColumnId;
use crate::core::query::{self, Dir, Expr, Query, Sort};
use crate::core::selection::Row;
use crate::core::suggest::Scored;
use crate::core::track::TrackId;
use crate::ui::panels::CoreView;

/// Where a list's tracks come from.
#[derive(Clone, Copy)]
pub enum Among<'a> {
    /// The whole library, in its own order.
    Library,
    /// These tracks, in this order (a crate's, a folder's).
    Tracks(&'a [TrackId]),
    /// A playlist's entries: each row knows its position, so a track that's in it
    /// twice has two rows of its own.
    Entries(&'a [TrackId]),
    /// These tracks ranked, best first (suggestions): their scores can sort them.
    Ranked(&'a [Scored]),
}

/// How a list is sorted.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Order {
    /// The order the tracks came in.
    #[default]
    Given,
    Fields(Sort),
    /// By a ranked list's own column ([`ColumnId::Mix`] or [`ColumnId::Change`]):
    /// only ranked tracks have them; others keep the order they came in.
    Score(ColumnId, Dir),
}

impl Order {
    /// A table's sort column as an order: a ranked list's own, or its field's.
    pub fn of(sort: Option<(ColumnId, Dir)>, fields: Sort) -> Order {
        match sort {
            Some((c @ (ColumnId::Mix | ColumnId::Change), dir)) => Order::Score(c, dir),
            _ => Order::from(fields),
        }
    }
}

impl From<Sort> for Order {
    fn from(fields: Sort) -> Order {
        match fields.0.is_empty() {
            true => Order::Given,
            false => Order::Fields(fields),
        }
    }
}

/// The rows: the tracks `among` gives that meet `filter` (and that can be played
/// now), in `order`.
pub fn rows(v: &CoreView, among: Among, filter: &Expr, order: &Order) -> Vec<Row> {
    let query = || Query {
        expr: filter.clone(),
        sort: match order {
            Order::Fields(s) => s.clone(),
            Order::Given | Order::Score(..) => Sort::default(),
        },
    };
    let tracks = |within| {
        let found = v.lib.query(&query(), v.collections, within);
        found.into_iter().map(Row::from).collect()
    };
    let ranked = match among {
        Among::Library => return tracks(None),
        Among::Tracks(ids) => return tracks(Some(ids)),
        Among::Entries(ids) => return v.lib.query_entries(&query(), v.collections, ids),
        Among::Ranked(r) => r,
    };
    let cx = v.lib.context(v.collections);
    let mut kept: Vec<&Scored> = ranked
        .iter()
        .filter(|s| !v.lib.is_hidden(s.id))
        .filter(|s| v.lib.get(s.id).is_some_and(|t| query::eval(filter, t, &cx)))
        .collect();
    match order {
        Order::Given => {}
        Order::Fields(sort) => kept.sort_by(|a, b| match (v.lib.get(a.id), v.lib.get(b.id)) {
            (Some(x), Some(y)) => query::compare(sort, x, y, &cx),
            _ => Ordering::Equal,
        }),
        Order::Score(c, dir) => {
            let key = |s: &Scored| match c {
                ColumnId::Mix => s.mix.map_or(-1.0, |m| m.score()),
                // The smallest change first, ascending.
                _ => s.tempo_change.map_or(f64::MAX, f64::abs),
            };
            kept.sort_by(|a, b| key(a).total_cmp(&key(b)));
            if *dir == Dir::Desc {
                kept.reverse();
            }
        }
    }
    kept.into_iter().map(|s| s.id.into()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::collections::Collections;
    use crate::core::history::History;
    use crate::core::index::LibraryIndex;
    use crate::core::suggest::Move;
    use crate::core::track::lib_track;

    /// Four tracks: 1 "D" at 120, 2 "C" at 124, 3 "B" at 128, 4 "A" at 132.
    fn lib() -> LibraryIndex {
        let mut ix = LibraryIndex::default();
        let tracks = [
            (1, "D", 120.0),
            (2, "C", 124.0),
            (3, "B", 128.0),
            (4, "A", 132.0),
        ];
        ix.replace(
            tracks
                .into_iter()
                .map(|(id, title, bpm)| {
                    let mut t = lib_track(id, title, "x");
                    t.tag_bpm = Some(bpm);
                    t
                })
                .collect(),
        );
        ix
    }

    fn scored(id: i64, total: f64, change: f64, mix: Move) -> Scored {
        Scored {
            id,
            total,
            parts: vec![],
            tempo_change: Some(change),
            mix: Some(mix),
        }
    }

    #[test]
    fn rows_from_anywhere_filtered_and_ordered() {
        let (ix, history, collections) = (lib(), History::default(), Collections::default());
        let (uses, offline, buckets) = Default::default();
        let v = CoreView {
            lib: &ix,
            history: &history,
            collections: &collections,
            open_flow: None,
            decks: 2,
            drives: &[],
            uses: &uses,
            loaded: &[],
            offline: &offline,
            buckets: &buckets,
            sources: &[],
            bpm_range: 0.05,
        };
        // The rows' tracks.
        let rows = |v: &CoreView, among: Among, filter: &Expr, order: &Order| -> Vec<TrackId> {
            let found = super::rows(v, among, filter, order);
            found.into_iter().map(|r| r.track).collect()
        };
        let expr = |q: &str| query::parse(q).unwrap().expr;
        let by_title = Order::Fields(query::parse("sort:title").unwrap().sort);

        // The whole library, filtered; then sorted.
        let all = rows(&v, Among::Library, &expr("bpm:122-130"), &Order::Given);
        assert_eq!(all, [2, 3]);
        assert_eq!(
            rows(&v, Among::Library, &Expr::ALL, &by_title),
            [4, 3, 2, 1]
        );
        // These tracks, in their order unless sorted.
        let some = Among::Tracks(&[3, 1, 4]);
        assert_eq!(rows(&v, some, &Expr::ALL, &Order::Given), [3, 1, 4]);
        assert_eq!(rows(&v, some, &expr("bpm>121"), &by_title), [4, 3]);
        // A playlist's entries: a track in it twice has two rows, told apart however
        // they're sorted.
        let entries = super::rows(&v, Among::Entries(&[3, 1, 3]), &Expr::ALL, &by_title);
        let row = |track, at| Row {
            track,
            at: Some(at),
        };
        assert_eq!(entries, [row(3, 0), row(3, 2), row(1, 1)]);

        // Ranked: best first, unless sorted by a field or a score.
        let ranked = [
            scored(1, 0.9, 0.04, Move::Clash),
            scored(2, 0.5, -0.01, Move::Same),
            scored(3, 0.7, 0.02, Move::Up),
        ];
        let r = Among::Ranked(&ranked);
        assert_eq!(rows(&v, r, &Expr::ALL, &Order::Given), [1, 2, 3]);
        assert_eq!(rows(&v, r, &expr("bpm>121"), &Order::Given), [2, 3]);
        assert_eq!(rows(&v, r, &Expr::ALL, &by_title), [3, 2, 1]);
        let score = |c, dir| Order::Score(c, dir);
        // The smallest tempo change first.
        assert_eq!(
            rows(&v, r, &Expr::ALL, &score(ColumnId::Change, Dir::Asc)),
            [2, 3, 1]
        );
        // The best mix first.
        let mix = rows(&v, r, &Expr::ALL, &score(ColumnId::Mix, Dir::Desc));
        assert_eq!(mix.last(), Some(&1), "a clash last: {mix:?}");
        // A table's sort column as an order.
        assert_eq!(
            Order::of(Some((ColumnId::Mix, Dir::Desc)), Sort::default()),
            Order::Score(ColumnId::Mix, Dir::Desc)
        );
        assert_eq!(Order::of(None, Sort::default()), Order::Given);
    }
}
