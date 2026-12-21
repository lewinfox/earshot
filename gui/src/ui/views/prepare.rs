//! Prepare: the same decks as Perform across the top, then the tool tabs (what we're
//! doing to the target track: the deck picked in the top bar), each with the library
//! on its left: `| library | tool |` (Flow adds its suggestions on the right; Cues
//! is the library with the cue list opening from the right).
//!
//! To add a tool: a variant of `core::view::Tool`, an entry in [`TOOLS`] and an arm
//! in [`tool`].

use egui::Ui;

use super::perform::decks_rows;
use super::{Panels, body, pane_frame, tab_bar};
use crate::core::command::ViewCmd;
use crate::core::view::Region;
use crate::core::view::Tool;
use crate::ui::flex::{self, Flex, Tui, leaf, row};
use crate::ui::layout::{BESIDE_MIN_W, CUES_MIN_W, TOOL_MIN_W};
use crate::ui::panels::deck::CuePane;
use crate::ui::panels::export::ExportPanel;
use crate::ui::panels::flow::FlowTab;
use crate::ui::panels::stems::StemsPanel;
use crate::ui::panels::tempo_lock::TempoLockPanel;
use crate::ui::panels::trim::TrimPanel;
use crate::ui::panels::{Cx, Panel, RightPanes};
use crate::ui::widgets::{StackItem, Tab, tool_tabs};

/// The Cues tab's right icon stack.
const CUES: [StackItem<()>; 1] = [StackItem::new(
    (),
    "🏁",
    "Cues: the target track's memory cues and loops",
)];

const TOOLS: [Tab<Tool>; 6] = [
    Tab {
        id: Tool::Cues,
        name: "Cues",
        tip: "The target track's memory cues and loops",
    },
    Tab {
        id: Tool::TempoLock,
        name: "Tempo lock",
        tip: "Chart a track's tempo, straighten it to one BPM and save the result",
    },
    Tab {
        id: Tool::Stems,
        name: "Stems",
        tip: "Drums, bass, vocals and other",
    },
    Tab {
        id: Tool::Trim,
        name: "Trim",
        tip: "Keep the part of the track between two points and save it as a new file",
    },
    Tab {
        id: Tool::Flow,
        name: "Flow",
        tip: "Plan a set: add tracks, then grow it from suggestions",
    },
    Tab {
        id: Tool::Export,
        name: "Export",
        tip: "Write playlists to a Rekordbox or Serato stick, Serato, Mixxx or Rekordbox XML, \
              or convert a stick to the other format",
    },
];

pub fn show(t: &mut Tui, panels: &mut Panels, cx: &mut Cx) {
    let current = cx.prefs.prepare.tool;
    decks_rows(t, panels, cx);
    tab_bar(t, cx.theme, |ui| {
        if let Some(tl) = tool_tabs(ui, &TOOLS, current) {
            cx.send(ViewCmd::Tool(tl));
        }
    });
    body(
        t,
        egui::Frame::new().fill(cx.theme.bg),
        |ui| match current {
            Tool::Flow => FlowTab {
                flow: &mut panels.flow,
                library: &mut panels.library,
            }
            .ui(ui, cx),
            // `| library | cue list | stack |`
            Tool::Cues => {
                let row_w = ui.available_width();
                let open = cx.prefs.prepare.cues.then_some(());
                flex::root(ui, "prepare-cues", row(), |t| {
                    let style = leaf().grow().min_w(BESIDE_MIN_W);
                    flex::pane(t, style, |ui| {
                        let frame = egui::Frame::new().fill(cx.theme.bg);
                        flex::boxed(ui, frame, |ui| panels.library.show(ui, cx, false));
                    });
                    let panes = RightPanes {
                        items: &CUES,
                        open,
                        shown: true,
                        share: cx.prefs.prepare.sizes.cues,
                        min_w: CUES_MIN_W,
                        region: Region::Cues,
                        row: row_w,
                    };
                    let target = cx.prefs.target().index();
                    let picked = panes.show(t, cx, |ui, (), cx| {
                        CuePane(&mut panels.decks[target]).ui(ui, cx)
                    });
                    if let Some(open) = picked {
                        cx.send(ViewCmd::CuesPane(open.is_some()));
                    }
                })
            }
            // `| library | tool |`
            _ => flex::root(ui, "prepare-body", row(), |t| {
                panels.library.show_beside(t, cx);
                let style = leaf().grow().min_w(TOOL_MIN_W);
                flex::pane(t, style, |ui| {
                    flex::boxed(ui, pane_frame(cx.theme), |ui| tool(ui, current, panels, cx))
                });
            }),
        },
    );
}

/// A tool's body, right of the library.
fn tool(ui: &mut Ui, tool: Tool, panels: &mut Panels, cx: &mut Cx) {
    match tool {
        // Drawn by their own tabs.
        Tool::Flow | Tool::Cues => {}
        Tool::TempoLock => TempoLockPanel {
            tab: &mut panels.tempo_lock,
            roots: &panels.library.main.browser.folders,
        }
        .ui(ui, cx),
        Tool::Stems => StemsPanel {
            tab: &mut panels.stems,
        }
        .ui(ui, cx),
        Tool::Trim => TrimPanel {
            tab: &mut panels.trim,
        }
        .ui(ui, cx),
        Tool::Export => ExportPanel {
            tab: &mut panels.export,
            external: &mut panels.library.external,
        }
        .ui(ui, cx),
    }
}
