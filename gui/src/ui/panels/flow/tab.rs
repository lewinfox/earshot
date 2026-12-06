//! Prepare's Flow tab: `| library · suggestions · Camelot | canvas |`. The left pane
//! has a tab for each of the ways to find tracks for the canvas: the library (the
//! same component as everywhere else, without its own side panes), the suggestions
//! (which follow the selected card) and the Camelot wheel over the list it filters.
//! One at a time, so the canvas gets the rest of the row.

use egui::Ui;

use super::FlowUi;
use crate::core::command::ViewCmd;
use crate::core::view::{Aside, Pane, Region};
use crate::ui::flex::{self, Flex, leaf, row};
use crate::ui::layout::{BESIDE_MIN_W, TOOL_MIN_W};
use crate::ui::panels::library::LibraryPane;
use crate::ui::panels::library::table::TableView;
use crate::ui::panels::{Cx, Panel, TabbedPane};
use crate::ui::widgets::Tab;

/// The left pane's tabs. Which is open is Prepare's `aside`: none is the library.
const TABS: [Tab<Option<Aside>>; 3] = [
    Tab {
        id: None,
        name: "Library",
        tip: "The library: pick tracks to drag onto the canvas",
    },
    Tab {
        id: Some(Aside::Suggestions),
        name: "Suggestions",
        tip: "Suggestions: what could follow the selected card",
    },
    Tab {
        id: Some(Aside::Camelot),
        name: "Camelot",
        tip: crate::ui::panels::library::CAMELOT_TIP,
    },
];

pub struct FlowTab<'a> {
    pub flow: &'a mut FlowUi,
    pub library: &'a mut LibraryPane,
}

impl FlowTab<'_> {
    /// The tab follows the browse knob: into the suggestions opens theirs; anything
    /// for the library to do (stepping out of the suggestions, turning through the
    /// sources) opens the library's, where it's done when the library is drawn.
    fn follow_knob(&self, open: Option<Aside>, cx: &mut Cx) {
        let want = if !self.library.nav.is_empty() {
            None
        } else if self.library.focused_pane == Pane::Suggest {
            Some(Aside::Suggestions)
        } else {
            open
        };
        if want != open {
            cx.send(ViewCmd::Aside(want));
        }
    }
}

impl Panel for FlowTab<'_> {
    /// `| library · suggestions · Camelot | canvas |`
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let layout = cx.prefs.prepare.clone();
        let row_w = ui.available_width();
        self.follow_knob(layout.aside, cx);
        flex::root(ui, "flow-tab", row(), |t| {
            let left = TabbedPane {
                tabs: &TABS,
                current: layout.aside,
                // One share for the library beside every Prepare tool.
                share: layout.sizes.flow_library,
                min_w: BESIDE_MIN_W,
                region: Region::FlowLibrary,
                row: row_w,
            };
            let lib = &mut *self.library;
            let picked = left.show(t, cx, |ui, tab, cx| match tab {
                None => lib.show(ui, cx, false),
                Some(aside) => {
                    let frame = egui::Frame::side_top_panel(ui.style());
                    frame.show(ui, |ui| match aside {
                        Aside::Camelot => lib.camelot_over_list(ui, cx),
                        Aside::Suggestions => {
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
                }
            });
            if let Some(tab) = picked {
                cx.send(ViewCmd::Aside(tab));
                // The knob goes to the list the tab shows.
                let pane = match tab {
                    Some(Aside::Suggestions) => Pane::Suggest,
                    _ => Pane::Library,
                };
                cx.send(ViewCmd::FocusPane(pane));
            }
            let canvas = leaf().grow().min_w(TOOL_MIN_W);
            flex::pane(t, canvas, |ui| {
                let frame = egui::Frame::new().fill(cx.theme.bg).inner_margin(4);
                flex::boxed(ui, frame, |ui| {
                    let preview = cx.engine.preview;
                    let area = ui.available_rect_before_wrap();
                    // The "+" grid's tracks from another pane, if it wants them.
                    let list = self
                        .flow
                        .grid_wants()
                        .map(|f| self.library.grid_list(f, cx));
                    let media = &mut self.library.media;
                    self.flow
                        .show(ui, &cx.core, media, preview, list.as_ref(), cx.out);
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
    }
}
