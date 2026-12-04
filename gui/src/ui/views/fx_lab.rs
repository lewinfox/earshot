//! FX Lab: Perform's decks and mixer across the top (play a track through the effect
//! as it's built), a bar with what's being edited and Save, then the lab itself: the
//! effect list on the left, the editor in the middle, and the knob's maps and the
//! guide on the right.

use super::perform::decks_rows;
use super::{Panels, body, pane_frame, tab_bar};
use crate::ui::flex::{self, Flex, Tui, leaf, row};
use crate::ui::panels::Cx;

/// The list's and the side's widths.
const LIST_W: f32 = 210.0;
const SIDE_W: f32 = 380.0;

pub fn show(t: &mut Tui, panels: &mut Panels, cx: &mut Cx) {
    decks_rows(t, panels, cx);
    tab_bar(t, cx.theme, |ui| panels.fx_lab.bar(ui, cx));
    body(t, egui::Frame::new().fill(cx.theme.bg), |ui| {
        flex::root(ui, "fx-lab-body", row(), |t| {
            flex::pane(t, leaf().w(LIST_W), |ui| {
                flex::boxed(ui, pane_frame(cx.theme), |ui| panels.fx_lab.list(ui, cx))
            });
            flex::pane(t, leaf().grow(), |ui| {
                flex::boxed(ui, pane_frame(cx.theme), |ui| panels.fx_lab.editor(ui, cx))
            });
            flex::pane(t, leaf().w(SIDE_W), |ui| {
                flex::boxed(ui, pane_frame(cx.theme), |ui| panels.fx_lab.side(ui, cx))
            });
        })
    });
}
