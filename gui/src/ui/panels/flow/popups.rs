//! The canvas's popup: the "+" suggestions beside a card (a [`CardGrid`] of what
//! could follow it, with Drop / Hold / Build).

use egui::{Align, Align2, Pos2, Rect, RichText, Ui, vec2};

use super::grid::{CardGrid, GRID_W};
use super::{FlowUi, PickStamp, Pop};
use crate::core::collections::{GraphOp, NodeId};
use crate::core::command::Command;
use crate::core::history::RefTrack;
use crate::core::track::TrackId;
use crate::ui::panels::library::filters::Filters;
use crate::ui::panels::library::suggest::directions;
use crate::ui::panels::library::tracks::Media;
use crate::ui::panels::{CoreView, PreviewState};
use crate::ui::theme::THEME;
use crate::ui::widgets::{Button, segmented};

impl FlowUi {
    /// The open popup, if any.
    pub(super) fn popups(
        &mut self,
        ui: &Ui,
        canvas: Rect,
        v: &CoreView,
        media: &mut Media,
        preview: Option<PreviewState>,
        out: &mut Vec<Command>,
    ) {
        match self.pop {
            Some(Pop::Suggest(id)) => {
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
                self.suggest_pop(ui, canvas, at, node, track, v, media, preview, out);
            }
            None => self.page = None,
        }
    }

    /// The "+" suggestions: what could follow the card's track (tracks already in
    /// the Flow left out), as a grid of cards a page at a time.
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
        out: &mut Vec<Command>,
    ) {
        let Some(t) = v.lib.get(track) else { return };
        let mut page = match self.page {
            Some((n, p)) if n == node => p,
            _ => 0,
        };
        let stamp = PickStamp {
            track,
            direction: self.direction,
            lib: v.lib.rev(),
            history: v.history.rev(),
            exclude: self.graph.tracks(),
            range: (v.bpm_range * 1000.0).round() as i64,
        };
        if self.picks_for.as_ref() != Some(&stamp) {
            // All of them, ranked: the grid pages through them. Tracks played this
            // session still count as played.
            self.picks = v.history.suggest(
                v.lib,
                &RefTrack::of(t),
                self.direction,
                &stamp.exclude,
                usize::MAX,
                false,
                v.bpm_range,
            );
            self.picks_for = Some(stamp);
        }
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
                        if let Some(d) = segmented(ui, self.direction, &directions()) {
                            self.direction = d;
                            page = 0;
                        }
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui.add(Button::subtle("Close")).clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    if self.picks.is_empty() {
                        ui.label(
                            RichText::new(
                                "No suggestions: the library needs more tracks with BPM and key.",
                            )
                            .color(THEME.muted),
                        );
                    }
                    picked = CardGrid {
                        tracks: &self.picks,
                        filters: &Filters::NONE,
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
