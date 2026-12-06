//! Prepare's Flow tab: `| library | canvas | suggestions |`. The library is the same
//! component as everywhere else (without its own side panes); the suggestions pop out
//! from an icon stack on the right, as in Rekordbox, and follow the selected card.

use egui::Ui;

use super::FlowUi;
use crate::core::command::ViewCmd;
use crate::core::view::{Aside, Pane, Region};
use crate::ui::flex::{self, Flex, TuiBuilderLogic, leaf, row};
use crate::ui::layout::{ASIDE_MIN_W, TOOL_MIN_W};
use crate::ui::panels::library::LibraryPane;
use crate::ui::panels::library::table::TableView;
use crate::ui::panels::{Cx, Panel, RightPanes};
use crate::ui::widgets::StackItem;

/// The right icon stack.
const ASIDES: [StackItem<Aside>; 2] = [
    StackItem::new(
        Aside::Suggestions,
        "💡",
        "Suggestions: what could follow the selected card",
    ),
    StackItem::new(
        Aside::Camelot,
        "🎡",
        crate::ui::panels::library::CAMELOT_TIP,
    ),
];

pub struct FlowTab<'a> {
    pub flow: &'a mut FlowUi,
    pub library: &'a mut LibraryPane,
}

impl Panel for FlowTab<'_> {
    /// `| library | canvas | suggestions | stack |`
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let layout = cx.prefs.prepare.clone();
        let row_w = ui.available_width();
        flex::root(ui, "flow-tab", row(), |t| {
            // `| library | canvas |` share what the suggestions leave.
            t.style(row().grow()).add(|t| {
                self.library.show_beside(t, cx);
                let canvas = leaf().grow().min_w(TOOL_MIN_W);
                flex::pane(t, canvas, |ui| {
                    let frame = egui::Frame::new().fill(cx.theme.bg).inner_margin(4);
                    flex::boxed(ui, frame, |ui| {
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
                });
            });
            let panes = RightPanes {
                items: &ASIDES,
                open: layout.aside,
                shown: true,
                share: layout.sizes.aside,
                min_w: ASIDE_MIN_W,
                region: Region::Aside,
                row: row_w,
            };
            let picked = panes.show(t, cx, |ui, aside, cx| match aside {
                Aside::Camelot => self.library.camelot(ui, cx),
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
        });
    }
}
