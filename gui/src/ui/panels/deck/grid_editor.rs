//! The beat grid editor: anchor the 1, set the BPM, nudge the grid. The Grid page of
//! a player's controls, built like the Player page: two rows of single-height
//! buttons, and "put the 1 here" a double.

use egui::Align;

use super::design::*;
use super::{DeckInfo, DeckUi, buttons, cell, group, room};
use crate::core::command::{Command, DeckCmd};
use crate::core::player::GridOp;
use crate::ui::flex::Tui;
use crate::ui::theme::THEME;
use crate::ui::widgets::{HwButton, Icon, held};

impl DeckUi {
    /// "Put the 1 here", two rows tall, beside the BPM row over the nudges; the rows
    /// share the page's width (the BPM box is two buttons wide).
    pub(super) fn grid_editor(&mut self, t: &mut Tui, info: &DeckInfo, out: &mut Vec<Command>) {
        let deck = self.id;
        let d = self.dims;
        cell(t, BTN_W, |ui| {
            let r = ui
                .add(HwButton::new("Anchor 1 here", THEME.text, room(ui)).icon(Icon::Downbeat))
                .on_hover_text(
                    "Put the 1 here: move the grid so a beat lands exactly on the playhead, \
                     and make it the 1",
                );
            if held(ui, &r) == Some(true) {
                out.push(Command::Deck(deck, DeckCmd::Grid(GridOp::AnchorHere)));
            }
        });
        group(t, d, 8.0 * GRID_W + 6.0 * GAP_X, |t| {
            self.tempo_row(t, info, out);
            self.nudge_row(t, out);
        });
    }

    /// A grid button filling its cell; its op goes out when clicked.
    fn grid_button(&self, t: &mut Tui, out: &mut Vec<Command>, label: &str, tip: &str, op: GridOp) {
        let (deck, font) = (self.id, self.dims.px(FONT_GRID));
        cell(t, 1.0, |ui| {
            let r = ui
                .add(HwButton::new(label, THEME.text, room(ui)).font(font))
                .on_hover_text(tip);
            if held(ui, &r) == Some(true) {
                out.push(Command::Deck(deck, DeckCmd::Grid(op)));
            }
        });
    }

    /// -0.1, -0.01, the BPM (type one), +0.01, +0.1, half and double.
    fn tempo_row(&mut self, t: &mut Tui, info: &DeckInfo, out: &mut Vec<Command>) {
        let cur = info.grid.as_ref().map(|g| g.mean_bpm());
        let step = |d: f64| GridOp::SetBpm(((cur.unwrap_or(120.0) + d) * 100.0).round() / 100.0);
        let d = self.dims;
        buttons(t, d, |t| {
            for (label, d) in [("-0.1", -0.1), ("-0.01", -0.01)] {
                self.grid_button(t, out, label, "Slower: the grid's BPM", step(d));
            }
            cell(t, 2.0, |ui| {
                let edit = ui
                    .add_sized(
                        room(ui),
                        egui::TextEdit::singleline(&mut self.bpm_text)
                            .horizontal_align(Align::Center)
                            .vertical_align(Align::Center),
                    )
                    .on_hover_text("The grid's BPM: type one and press Enter");
                // Enter or clicking away sets it (Esc leaves it be). Read before the
                // box is put back to the grid's BPM below.
                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                if edit.lost_focus()
                    && !esc
                    && let Ok(b) = self.bpm_text.trim().parse::<f64>()
                    && b > 0.0
                    && cur.is_some_and(|c| (c - b).abs() >= 0.005)
                {
                    out.push(Command::Deck(self.id, DeckCmd::Grid(GridOp::SetBpm(b))));
                }
                if !edit.has_focus() {
                    self.bpm_text = cur
                        .map(|b| format!("{:.2}", (b * 100.0).round() / 100.0))
                        .unwrap_or_default();
                }
            });
            for (label, d) in [("+0.01", 0.01), ("+0.1", 0.1)] {
                self.grid_button(t, out, label, "Faster: the grid's BPM", step(d));
            }
            self.grid_button(t, out, "÷2", "Half the tempo", GridOp::Halve);
            self.grid_button(t, out, "×2", "Double the tempo", GridOp::Double);
        });
    }

    /// Nudge the whole grid earlier or later.
    fn nudge_row(&mut self, t: &mut Tui, out: &mut Vec<Command>) {
        let d = self.dims;
        buttons(t, d, |t| {
            for (label, ms) in [
                ("◀◀ 10 ms", -10.0),
                ("◀ 1 ms", -1.0),
                ("1 ms ▶", 1.0),
                ("10 ms ▶▶", 10.0),
            ] {
                let tip = "Shift the whole grid earlier or later (Shift + ← / →: 10 ms)";
                self.grid_button(t, out, label, tip, GridOp::Nudge(ms));
            }
        });
    }
}
