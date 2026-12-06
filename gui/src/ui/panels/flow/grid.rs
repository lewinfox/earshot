//! Tracks as cards ([`TrackCard`], each with its preview button and track menu),
//! three to a row and nine to a page, with ‹ Page n › to go through them. It shows
//! what it's given that meets its filters, in the order given; a click on a card is
//! the caller's (the "+" suggestions add it after their card).

use std::collections::HashMap;

use egui::{RichText, Sense, Ui, vec2};

use super::cards::TrackCard;
use super::{NODE_H, NODE_W};
use crate::core::command::Command;
use crate::core::suggest::Scored;
use crate::core::track::TrackId;
use crate::ui::panels::library::filters::Filters;
use crate::ui::panels::library::rows::{From, Order, rows};
use crate::ui::panels::library::tracks::Media;
use crate::ui::panels::{CoreView, PreviewState};
use crate::ui::theme::THEME;
use crate::ui::widgets::Button;

/// Cards on a page: three rows of three.
pub const PAGE: usize = 9;
/// Between cards.
pub const GAP: f32 = 8.0;
/// Three cards across.
pub const GRID_W: f32 = 3.0 * NODE_W + 2.0 * GAP;

pub struct CardGrid<'a> {
    /// The tracks, best first, each with its match score.
    pub tracks: &'a [Scored],
    /// Only those that meet these.
    pub filters: &'a Filters,
    /// The page shown (kept by the caller; held to the last page).
    pub page: &'a mut usize,
    /// The track in the headphones' preview player.
    pub preview: Option<PreviewState>,
}

impl CardGrid<'_> {
    /// Draw the page. Returns the track whose card was clicked.
    pub fn show(
        self,
        ui: &mut Ui,
        v: &CoreView,
        media: &mut Media,
        out: &mut Vec<Command>,
    ) -> Option<TrackId> {
        let CardGrid {
            tracks,
            filters,
            page,
            preview,
        } = self;
        let ids = rows(v, From::Ranked(tracks), &filters.expr(), &Order::Given);
        let score: HashMap<TrackId, &Scored> = tracks.iter().map(|s| (s.id, s)).collect();
        let shown: Vec<(&Scored, &crate::core::track::Track)> = ids
            .iter()
            .filter_map(|id| Some((*score.get(id)?, v.lib.get(*id)?)))
            .collect();
        let pages = shown.len().div_ceil(PAGE).max(1);
        *page = (*page).min(pages - 1);
        let mut picked = None;
        let mut acts = vec![];
        let on_page: Vec<_> = shown.iter().skip(*page * PAGE).take(PAGE).collect();
        for row in on_page.chunks(3) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for (s, t) in row {
                    let (rect, _) = ui.allocate_exact_size(vec2(NODE_W, NODE_H), Sense::hover());
                    let card = TrackCard {
                        t,
                        rect,
                        preview: preview.filter(|p| p.id == t.id),
                        score: Some(s.total),
                        graph: None,
                    };
                    if card.show(ui, v, media, &mut acts, out).clicked() {
                        picked = Some(t.id);
                    }
                }
            });
        }
        if pages > 1 {
            ui.horizontal(|ui| {
                let prev = ui
                    .add_enabled(*page > 0, Button::subtle("‹"))
                    .on_hover_text("The nine before");
                if prev.clicked() {
                    *page -= 1;
                }
                ui.label(
                    RichText::new(format!("Page {} of {pages}", *page + 1)).color(THEME.muted),
                );
                let next = ui
                    .add_enabled(*page + 1 < pages, Button::subtle("›"))
                    .on_hover_text("The next nine");
                if next.clicked() {
                    *page += 1;
                }
            });
        }
        picked
    }
}
