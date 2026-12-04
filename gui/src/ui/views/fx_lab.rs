//! FX Lab: Perform's decks and mixer across the top (play a song through the effect
//! as it's built), a bar with the lab's tabs, what's being edited and Save, then
//! either the lab (the effect list on the left, the editor in the middle, the knob's
//! maps and the guide on the right) or the library, to load songs to try effects
//! on. The top bar's effect unit stays in reach in both.

use super::perform::decks_rows;
use super::{Panels, body, library, pane_frame, tab_bar};
use crate::ui::flex::{self, Flex, Tui, leaf, row};
use crate::ui::panels::Cx;
use crate::ui::panels::fx_lab::LabTab;
use crate::ui::widgets::{Tab, tool_tabs};

/// The list's and the side's widths.
const LIST_W: f32 = 210.0;
const SIDE_W: f32 = 380.0;

const TABS: [Tab<LabTab>; 2] = [
    Tab {
        id: LabTab::Lab,
        name: "Lab",
        tip: "Build and tune effects",
    },
    Tab {
        id: LabTab::Library,
        name: "Library",
        tip: "Load songs onto the decks to try effects on (the effect unit is in the top bar)",
    },
];

pub fn show(t: &mut Tui, panels: &mut Panels, cx: &mut Cx) {
    decks_rows(t, panels, cx);
    let current = panels.fx_lab.tab;
    let mut picked = None;
    tab_bar(t, cx.theme, |ui| {
        ui.horizontal(|ui| {
            picked = tool_tabs(ui, &TABS, current);
            ui.separator();
            panels.fx_lab.bar(ui, cx);
        });
    });
    if let Some(tab) = picked {
        panels.fx_lab.tab = tab;
    }
    match current {
        LabTab::Library => library(t, panels, cx),
        LabTab::Lab => body(t, egui::Frame::new().fill(cx.theme.bg), |ui| {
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
        }),
    }
}
