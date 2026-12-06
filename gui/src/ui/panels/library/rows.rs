//! The one way a list's rows are worked out: the tracks it's drawn from, those that
//! meet its filter, in its order. The library's list, another library's, the
//! suggestions and the Flow's "+" grid each say where their tracks come from
//! ([`From`]), what filters them (their table's column filters, a pane's
//! [`Filters`](super::filters::Filters), a search) and how they're sorted
//! ([`Order`]); this does the rest.

use std::cmp::Ordering;

use super::table::ColumnId;
use crate::core::query::{self, Dir, Expr, Query, Sort};
use crate::core::suggest::Scored;
use crate::core::track::TrackId;
use crate::ui::panels::CoreView;

/// Where a list's tracks come from.
#[derive(Clone, Copy)]
pub enum From<'a> {
    /// The whole library, in its own order.
    Library,
    /// These tracks, in this order (a playlist's, a folder's).
    Tracks(&'a [TrackId]),
    /// These tracks ranked, best first (suggestions): their scores can sort them.
    Ranked(&'a [Scored]),
}

/// How a list is sorted.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Order {
    /// By these fields (none: the order the tracks came in).
    #[default]
    Given,
    Fields(Sort),
    /// By a score column ([`ColumnId::Score`], [`ColumnId::Mix`] or
    /// [`ColumnId::Change`]): only ranked tracks have scores; others keep the order
    /// they came in.
    Score(ColumnId, Dir),
}

impl Order {
    /// A table's sort column as an order: a score column's, or its field's.
    pub fn of(sort: Option<(ColumnId, Dir)>, fields: Sort) -> Order {
        match sort {
            Some((c @ (ColumnId::Score | ColumnId::Mix | ColumnId::Change), dir)) => {
                Order::Score(c, dir)
            }
            _ if fields.0.is_empty() => Order::Given,
            _ => Order::Fields(fields),
        }
    }
}

/// The rows: the tracks `from` gives that meet `filter` (and that can be played
/// now), in `order`.
pub fn rows(v: &CoreView, from: From, filter: &Expr, order: &Order) -> Vec<TrackId> {
    let fields = match order {
        Order::Fields(s) => s.clone(),
        Order::Given | Order::Score(..) => Sort::default(),
    };
    let ranked = match from {
        From::Library => {
            let q = Query {
                expr: filter.clone(),
                sort: fields,
            };
            return v.lib.query(&q, v.collections, None);
        }
        From::Tracks(ids) => {
            let q = Query {
                expr: filter.clone(),
                sort: fields,
            };
            return v.lib.query(&q, v.collections, Some(ids));
        }
        From::Ranked(r) => r,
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
                ColumnId::Change => s.tempo_change.map_or(f64::MAX, f64::abs),
                _ => s.total,
            };
            kept.sort_by(|a, b| key(a).total_cmp(&key(b)));
            if *dir == Dir::Desc {
                kept.reverse();
            }
        }
    }
    kept.into_iter().map(|s| s.id).collect()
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
        let expr = |q: &str| query::parse(q).unwrap().expr;
        let by_title = Order::Fields(query::parse("sort:title").unwrap().sort);

        // The whole library, filtered; then sorted.
        let all = rows(&v, From::Library, &expr("bpm:122-130"), &Order::Given);
        assert_eq!(all, [2, 3]);
        assert_eq!(rows(&v, From::Library, &Expr::ALL, &by_title), [4, 3, 2, 1]);
        // These tracks, in their order unless sorted.
        let some = From::Tracks(&[3, 1, 4]);
        assert_eq!(rows(&v, some, &Expr::ALL, &Order::Given), [3, 1, 4]);
        assert_eq!(rows(&v, some, &expr("bpm>121"), &by_title), [4, 3]);

        // Ranked: best first, unless sorted by a field or a score.
        let ranked = [
            scored(1, 0.9, 0.04, Move::Clash),
            scored(2, 0.5, -0.01, Move::Same),
            scored(3, 0.7, 0.02, Move::Up),
        ];
        let r = From::Ranked(&ranked);
        assert_eq!(rows(&v, r, &Expr::ALL, &Order::Given), [1, 2, 3]);
        assert_eq!(rows(&v, r, &expr("bpm>121"), &Order::Given), [2, 3]);
        assert_eq!(rows(&v, r, &Expr::ALL, &by_title), [3, 2, 1]);
        let score = |c, dir| Order::Score(c, dir);
        assert_eq!(
            rows(&v, r, &Expr::ALL, &score(ColumnId::Score, Dir::Asc)),
            [2, 3, 1]
        );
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
