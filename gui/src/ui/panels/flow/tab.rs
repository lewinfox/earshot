//! Prepare's Flow tab: `| library | canvas | suggestions |`. The library is the same
//! component as everywhere else (without its own side panes); the suggestions pop out
//! from an icon stack on the right, as in Rekordbox, and follow the selected card.

use egui::Ui;

use super::FlowUi;
use crate::core::command::ViewCmd;
use crate::core::view::{Aside, Pane, Region};
use crate::ui::layout;
use crate::ui::panels::library::LibraryPane;
use crate::ui::panels::library::table::TableView;
use crate::ui::panels::{Cx, Panel, RightPanes};
use crate::ui::widgets::StackItem;

/// The right icon stack.
const ASIDES: [StackItem<Aside>; 1] = [StackItem::new(
    Aside::Suggestions,
    "💡",
    "Suggestions: what could follow the selected card",
)];

pub struct FlowTab<'a> {
    pub flow: &'a mut FlowUi,
    pub library: &'a mut LibraryPane,
}

impl Panel for FlowTab<'_> {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let layout = cx.prefs.prepare.clone();
        let row = ui.available_width();
        let panes = RightPanes {
            id: "flow-aside",
            items: &ASIDES,
            open: layout.aside,
            shown: true,
            width: layout::flow_aside(row, layout.aside.map(|_| layout.sizes.aside)),
            region: Region::Aside,
            row,
        };
        let picked = panes.show(ui, cx, |ui, aside, cx| match aside {
            Aside::Suggestions => {
                let lib = &mut *self.library;
                let focus = lib.focused_pane == Pane::Suggest;
                let table = lib.tables.get_mut(TableView::Suggest);
                if lib
                    .suggest
                    .show(ui, &cx.core, focus, &mut lib.media, table, cx.out)
                {
                    cx.send(ViewCmd::FocusPane(Pane::Suggest));
                }
            }
        });
        if let Some(a) = picked {
            cx.send(ViewCmd::Aside(a));
        }
        self.library.show_beside(ui, cx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(cx.theme.bg).inner_margin(4))
            .show_inside(ui, |ui| {
                let preview = cx.engine.preview;
                let area = ui.available_rect_before_wrap();
                let media = &mut self.library.media;
                self.flow.show(ui, &cx.core, media, preview, cx.out);
                // A click on the canvas gives it focus (its selected card is what
                // "load selected" loads).
                if ui.input(|i| i.pointer.any_pressed())
                    && ui
                        .ctx()
                        .pointer_interact_pos()
                        .is_some_and(|p| area.contains(p))
                    && self.library.focused_pane != Pane::Flow
                {
                    cx.send(ViewCmd::FocusPane(Pane::Flow));
                }
            });
    }
}
