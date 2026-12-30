//! Which rows are selected in a list, by what they are rather than where they're
//! drawn, so the selection survives the list being filtered, sorted or refreshed.
//!
//! Most lists are sets: a row is its track, there once. A playlist is an ordered list
//! that can have a track more than once, so its rows are (position, track) pairs, and
//! each copy is selected, dragged and removed on its own ([`Row`]).

use std::collections::{HashMap, HashSet};

use super::track::TrackId;

/// One row of a track list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Row {
    pub track: TrackId,
    /// Its position in the playlist listed (however the list is sorted). `None` in
    /// every other list, where the track alone says which row it is.
    pub at: Option<usize>,
}

impl From<TrackId> for Row {
    fn from(track: TrackId) -> Row {
        Row { track, at: None }
    }
}

/// The rows' tracks, each once.
pub fn tracks_of(rows: &[Row]) -> Vec<TrackId> {
    let mut seen = HashSet::new();
    rows.iter()
        .map(|r| r.track)
        .filter(|t| seen.insert(*t))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    chosen: HashSet<Row>,
    /// Has keyboard focus (for "load selected" and the browse knob).
    focus: Option<Row>,
    /// Where a Shift-click range starts.
    anchor: Option<Row>,
}

/// Modifier keys held during a click.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mods {
    pub shift: bool,
    /// Ctrl (Cmd on a Mac).
    pub command: bool,
}

impl Selection {
    pub fn focused(&self) -> Option<TrackId> {
        self.focus.map(|r| r.track)
    }

    pub fn contains(&self, row: Row) -> bool {
        self.chosen.contains(&row)
    }

    /// The selected rows in `rows`' order (each once).
    pub fn in_order(&self, rows: &[Row]) -> Vec<Row> {
        let mut seen = HashSet::new();
        rows.iter()
            .copied()
            .filter(|r| self.chosen.contains(r) && seen.insert(*r))
            .collect()
    }

    pub fn select_only(&mut self, row: Row) {
        self.chosen = HashSet::from([row]);
        self.focus = Some(row);
        self.anchor = Some(row);
    }

    /// A click on `row`: Shift selects the range from the anchor, Ctrl adds or
    /// removes it, a plain click selects only it.
    pub fn click(&mut self, row: Row, rows: &[Row], m: Mods) {
        let pos = |x: Row| rows.iter().position(|r| *r == x);
        if m.shift
            && let (Some(a), Some(b)) = (self.anchor.and_then(pos), pos(row))
        {
            let (lo, hi) = (a.min(b), a.max(b));
            self.chosen = rows[lo..=hi].iter().copied().collect();
            self.focus = Some(row);
        } else if m.command {
            if !self.chosen.remove(&row) {
                self.chosen.insert(row);
            }
            self.focus = Some(row);
            self.anchor = Some(row);
        } else {
            self.select_only(row);
        }
    }

    /// A right-click: inside the selection it acts on all of it; outside, on just
    /// that row.
    pub fn right_click(&mut self, row: Row) {
        if !self.chosen.contains(&row) {
            self.select_only(row);
        }
    }

    /// Move the focus `delta` rows (selecting just that row). Returns the row to
    /// scroll to.
    pub fn move_focus(&mut self, delta: i32, rows: &[Row]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let at = self.focus.and_then(|f| rows.iter().position(|r| *r == f));
        let r = at.map_or(0, |r| {
            (r as i32 + delta).clamp(0, rows.len() as i32 - 1) as usize
        });
        self.select_only(rows[r]);
        Some(r)
    }

    pub fn select_all(&mut self, rows: &[Row]) {
        self.chosen = rows.iter().copied().collect();
    }

    /// Forget rows no longer in the list.
    pub fn retain(&mut self, rows: &[Row]) {
        let rows: HashSet<Row> = rows.iter().copied().collect();
        self.map(|r| rows.contains(&r).then_some(r));
    }

    /// Swap every row for what `to` makes of it (`None`: forget it), after a
    /// playlist's entries moved.
    pub fn map(&mut self, to: impl Fn(Row) -> Option<Row>) {
        self.chosen = self.chosen.iter().filter_map(|&r| to(r)).collect();
        self.focus = self.focus.and_then(&to);
        self.anchor = self.anchor.and_then(&to);
    }

    /// Another list is shown: the same tracks stay selected in it, each where it
    /// first is.
    pub fn move_to(&mut self, rows: &[Row]) {
        let mut first: HashMap<TrackId, Row> = HashMap::new();
        for &r in rows {
            first.entry(r.track).or_insert(r);
        }
        self.map(|r| first.get(&r.track).copied());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows<const N: usize>(ids: [TrackId; N]) -> [Row; N] {
        ids.map(Row::from)
    }

    /// A playlist's rows.
    fn entries<const N: usize>(ids: [TrackId; N]) -> [Row; N] {
        let mut at = 0..;
        ids.map(|track| Row {
            track,
            at: at.next(),
        })
    }

    #[test]
    fn clicks_select_by_id() {
        let all = rows([10, 20, 30, 40, 50]);
        let mut s = Selection::default();
        s.click(20.into(), &all, Mods::default());
        s.click(
            40.into(),
            &all,
            Mods {
                shift: true,
                command: false,
            },
        );
        assert_eq!(s.in_order(&all), rows([20, 30, 40]));
        s.click(
            30.into(),
            &all,
            Mods {
                shift: false,
                command: true,
            },
        );
        assert_eq!(s.in_order(&all), rows([20, 40]));
        s.click(
            50.into(),
            &all,
            Mods {
                shift: false,
                command: true,
            },
        );
        assert_eq!(s.in_order(&all), rows([20, 40, 50]));
        // Re-sorted list: the same tracks stay selected.
        assert_eq!(s.in_order(&rows([50, 40, 30, 20, 10])), rows([50, 40, 20]));
        s.right_click(40.into());
        assert_eq!(s.in_order(&all).len(), 3, "inside the selection: kept");
        s.right_click(10.into());
        assert_eq!(s.in_order(&all), rows([10]));
    }

    #[test]
    fn focus_moves_and_follows_filtering() {
        let all = rows([10, 20, 30, 40, 50]);
        let mut s = Selection::default();
        assert_eq!(s.move_focus(1, &all), Some(0), "starts at the top");
        assert_eq!(s.move_focus(2, &all), Some(2));
        assert_eq!(s.focused(), Some(30));
        assert_eq!(s.move_focus(9, &all), Some(4));
        // Filtered down: the focus stays on the track, wherever it now is.
        assert_eq!(s.move_focus(-1, &rows([50, 10])), Some(0));
        assert_eq!(s.focused(), Some(50));
        s.retain(&rows([10]));
        assert_eq!(s.focused(), None);
        assert!(s.in_order(&rows([10])).is_empty());
        assert_eq!(s.move_focus(1, &[]), None);
    }

    /// A playlist's two copies of a track are two rows.
    #[test]
    fn a_playlists_copies_are_selected_apart() {
        let list = entries([10, 20, 10]);
        let mut s = Selection::default();
        s.click(list[2], &list, Mods::default());
        assert!(s.contains(list[2]) && !s.contains(list[0]));
        assert_eq!(s.in_order(&list), [list[2]]);
        // The focus gets past the second copy, not back to the first.
        s.click(list[0], &list, Mods::default());
        assert_eq!(s.move_focus(2, &list), Some(2));
        assert_eq!(s.move_focus(-1, &list), Some(1));
        s.select_all(&list);
        assert_eq!(s.in_order(&list).len(), 3);
        assert_eq!(tracks_of(&s.in_order(&list)), [10, 20]);
        // Another list, where a track is only there once; and back.
        s.click(list[2], &list, Mods::default());
        let set = rows([20, 10]);
        s.move_to(&set);
        assert_eq!(s.in_order(&set), rows([10]));
        s.move_to(&list);
        assert_eq!(s.in_order(&list), [list[0]]);
    }
}
