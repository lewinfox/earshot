//! The canvas's popup: the "+" suggestions beside a card, a [`CardGrid`] of what
//! could follow it: its own suggestions, or ("Use") what the Suggestions or Camelot
//! pane lists now. Tracks already in the Flow are left out.

use egui::{Align, Align2, Pos2, Rect, RichText, Ui, vec2};

use super::grid::{CardGrid, GRID_W};
use super::{FlowUi, GridFilter, PickStamp, Pop};
use crate::core::collections::{GraphOp, NodeId};
use crate::core::command::Command;
use crate::core::history::RefTrack;
use crate::core::track::TrackId;
use crate::ui::panels::library::tracks::Media;
use crate::ui::panels::{CoreView, PreviewState};
use crate::ui::theme::THEME;
use crate::ui::widgets::{Button, Seg, segmented};

impl FlowUi {
    /// The open popup, if any. `list`: the tracks of the pane the grid uses
    /// ([`FlowUi::grid_wants`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn popups(
        &mut self,
        ui: &Ui,
        canvas: Rect,
        v: &CoreView,
        media: &mut Media,
        preview: Option<PreviewState>,
        list: Option<&[TrackId]>,
        out: &mut Vec<Command>,
    ) {
        let Some(Pop::Suggest(id)) = self.pop else {
            self.page = None;
            return;
        };
        let Some(n) = self.graph.node(id) else {
            return;
        };
        // Beside the "+", or left of the card when there's no room.
        let r = self.rect(n);
        let right = self.to_screen * (r.right_center() + vec2(26.0, 0.0));
        let at = if right.x + GRID_W + 20.0 <= canvas.right() {
            (right, Align2::LEFT_CENTER)
        } else {
            let left = self.to_screen * (r.left_center() - vec2(14.0, 0.0));
            (left, Align2::RIGHT_CENTER)
        };
        let (track, node) = (n.track, n.id);
        self.suggest_pop(ui, canvas, at, node, track, v, media, preview, list, out);
    }

    /// The "+" suggestions: what could follow the card's track, as a grid of cards a
    /// page at a time.
    #[allow(clippy::too_many_arguments)]
    fn suggest_pop(
        &mut self,
        ui: &Ui,
        canvas: Rect,
        (anchor, pivot): (Pos2, Align2),
        node: NodeId,
        track: TrackId,
        v: &CoreView,
        media: &mut Media,
        preview: Option<PreviewState>,
        list: Option<&[TrackId]>,
        out: &mut Vec<Command>,
    ) {
        let Some(t) = v.lib.get(track) else { return };
        // Another card's popup starts at its first page.
        let mut page = match self.page {
            Some((n, page)) if n == node => page,
            _ => 0,
        };
        let in_flow = self.graph.tracks();
        let tracks: Vec<TrackId> = match list {
            Some(l) => l.iter().copied().filter(|t| !in_flow.contains(t)).collect(),
            None => {
                let stamp = PickStamp {
                    track,
                    lib: v.lib.rev(),
                    history: v.history.rev(),
                    exclude: in_flow,
                    range: (v.bpm_range * 1000.0).round() as i64,
                };
                if self.picks_for.as_ref() != Some(&stamp) {
                    // All of them, ranked: the grid pages through them. Tracks played
                    // this session still count as played.
                    let picks = v.history.suggest(
                        v.lib,
                        &RefTrack::of(t),
                        &stamp.exclude,
                        usize::MAX,
                        false,
                        v.bpm_range,
                        &Default::default(),
                    );
                    self.picks = picks.into_iter().map(|s| s.id).collect();
                    self.picks_for = Some(stamp);
                }
                self.picks.clone()
            }
        };
        let mut picked = None;
        let mut close = false;
        egui::Area::new(ui.id().with("flow-suggest"))
            .order(egui::Order::Foreground)
            .pivot(pivot)
            .fixed_pos(anchor)
            .constrain_to(canvas)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(GRID_W);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Use").color(THEME.muted));
                        if let Some(f) = segmented(ui, self.grid_filter, &grid_filters()) {
                            self.grid_filter = f;
                            page = 0;
                        }
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(Button::subtle("Close")).clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    if tracks.is_empty() {
                        let why = match self.grid_filter {
                            GridFilter::None => {
                                "No suggestions: the library needs more tracks with BPM and key."
                            }
                            GridFilter::Suggested => {
                                "The Suggestions pane lists nothing (that isn't in the Flow)."
                            }
                            GridFilter::Camelot => {
                                "The Camelot pane's list has nothing (that isn't in the Flow)."
                            }
                        };
                        ui.label(RichText::new(why).color(THEME.muted));
                    }
                    picked = CardGrid {
                        tracks: &tracks,
                        page: &mut page,
                        preview,
                    }
                    .show(ui, v, media, out);
                });
            });
        self.page = Some((node, page));
        if let Some(track) = picked {
            self.edit(GraphOp::AddChild {
                parent: node,
                track,
            });
            self.pop = None;
        }
        if close {
            self.pop = None;
        }
    }
}

/// None / Suggested / Camelot: where the "+" grid's tracks come from.
fn grid_filters() -> [Seg<'static, GridFilter>; 3] {
    [
        Seg::new(GridFilter::None, "None").tip("This card's own suggestions"),
        Seg::new(GridFilter::Suggested, "Suggested").tip("What the Suggestions pane lists now"),
        Seg::new(GridFilter::Camelot, "Camelot").tip(
            "What the Camelot pane's list shows now (the library through the wheel's keys and BPM)",
        ),
    ]
}
