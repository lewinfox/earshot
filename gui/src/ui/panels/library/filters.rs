//! Conditions on a list of tracks, as a value a pane hands the list it filters: the
//! Camelot wheel turns its reference track and picked keys into [`Filters`], and the
//! library's list shows the tracks that meet them (with a chip for each, which
//! clears it). The list doesn't know where they came from, nor the pane which list
//! it filters.

use crate::core::query::Expr;
use crate::core::view::PaneFilter;

/// One condition, its chip's label, and the pane's filter it is (so the chip can
/// clear it there).
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    pub label: String,
    pub expr: Expr,
    pub owner: PaneFilter,
}

/// Conditions all of which a track must meet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filters(pub Vec<Condition>);

impl Filters {
    /// None: every track.
    pub const NONE: Filters = Filters(Vec::new());

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// All of them as one query term.
    pub fn expr(&self) -> Expr {
        Expr::And(self.0.iter().map(|c| c.expr.clone()).collect())
    }
}
