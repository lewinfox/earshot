//! The pieces a view is built from. Each panel draws from a [`Cx`]: core state to
//! read, the engine as it is this frame, the theme, and a list to push [`Command`]s
//! onto. Panels keep their own view state (selection, scroll, text being typed);
//! anything else they want changed goes out as a command, which the shell's
//! `dispatch` carries out after the frame.

pub mod controller;
pub mod debug;
pub mod deck;
pub mod export;
pub mod flow;
pub mod fx;
pub mod fx_lab;
pub mod library;
pub mod mixer;
pub mod status;
pub mod stems;
pub mod tempo_lock;
pub mod trim;

use earshot_engine::{DeckId, EngineSnapshot};
use egui::Ui;

use self::deck::DeckInfo;
use super::prefs::UiPrefs;
use super::theme::Theme;
use crate::core::collections::{CollectionId, Collections};
use crate::core::command::{Command, ViewCmd};
use crate::core::drives::{Drive, Uses};
use crate::core::history::History;
use crate::core::index::LibraryIndex;
use crate::core::session::SLOTS;
use crate::core::track::TrackId;
use crate::core::view::Region;
use crate::ui::widgets::{Opens, StackItem, icon_stack};

/// Something drawn into a region of a view.
pub trait Panel {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx);
}

/// What a panel draws from, and where its commands go.
pub struct Cx<'a> {
    pub core: CoreView<'a>,
    pub engine: &'a EngineFrame,
    pub theme: &'a Theme,
    /// The UI's preferences (mode, layout, zoom), to read; change them by command.
    pub prefs: &'a UiPrefs,
    /// The effects the units can run (factory and the user's).
    pub effects: &'a crate::core::effects::Effects,
    /// How the window is divided this frame (`ui::layout`): the sizes the views give
    /// their rows. (The top bar, drawn before it's worked out, sees last frame's.)
    pub shell: crate::ui::layout::Shell,
    pub out: &'a mut Vec<Command>,
}

impl Cx<'_> {
    pub fn send(&mut self, cmd: impl Into<Command>) {
        self.out.push(cmd.into());
    }
}

/// A handle on `edge` of the pane `ui` draws, to drag it bigger or smaller (call it
/// last in the pane). `row`: the length the pane's size is a share of (its row's
/// width, or the window's height); the share dragged to is saved for `region`, and
/// the layout sizes the pane from it next frame.
pub fn drag_to_resize(
    ui: &mut egui::Ui,
    edge: crate::ui::layout::Edge,
    region: Region,
    row: f32,
    cx: &mut Cx,
) {
    if let Some(size) = crate::ui::layout::splitter(ui, edge)
        && row > 0.0
    {
        cx.send(ViewCmd::Resize(region, (size / row).clamp(0.0, 1.0)));
    }
}

/// A pane at the left end of a flex row with tabs across its top, showing the body of
/// the `current` one (its right edge drags it wider or narrower). Add it first in the
/// row. Prepare's Flow tab keeps the library, the suggestions and the Camelot wheel
/// in one of these, so the canvas gets the rest of the row.
pub struct TabbedPane<'a, T> {
    pub tabs: &'a [crate::ui::widgets::Tab<T>],
    pub current: T,
    /// Its share of `row` as last dragged, and its least width.
    pub share: f32,
    pub min_w: f32,
    /// What dragging its edge resizes, as a share of `row`.
    pub region: Region,
    pub row: f32,
}

impl<T: Copy + PartialEq> TabbedPane<'_, T> {
    /// Add the pane, the current tab's `body` under the tabs, to the row `t`. Returns
    /// the tab clicked, if it's another.
    pub fn show(
        self,
        t: &mut crate::ui::flex::Tui,
        cx: &mut Cx,
        body: impl FnOnce(&mut egui::Ui, T, &mut Cx),
    ) -> Option<T> {
        use crate::ui::flex::{self, Flex, leaf};
        use crate::ui::layout::{Edge, PANE_MAX_SHARE};
        let style = leaf()
            .basis_pct(self.share.min(PANE_MAX_SHARE))
            .min_w(self.min_w);
        flex::pane(t, style, |ui| {
            let frame = egui::Frame::new().fill(cx.theme.bg);
            let picked = flex::boxed(ui, frame, |ui| {
                let tabs = egui::Frame::new().inner_margin(egui::Margin::symmetric(6, 4));
                let picked = tabs
                    .show(ui, |ui| {
                        crate::ui::widgets::tool_tabs(ui, self.tabs, self.current)
                    })
                    .inner;
                body(ui, self.current, cx);
                picked
            });
            drag_to_resize(ui, Edge::Right, self.region, self.row, cx);
            picked
        })
    }
}

/// Panes that open from the right end of a flex row: beside what fills the rest of
/// it, the pane of the one of `items` that's `open` (its left edge drags it wider or
/// narrower), then an icon stack down the edge with a tab for each. Add it last in
/// the row. The one frame-with-tabs for every view that has panes on its right (the
/// library's suggestions, the Flow editor's, Prepare's cue list).
pub struct RightPanes<'a, T> {
    pub items: &'a [StackItem<T>],
    pub open: Option<T>,
    /// Whether it shows at all.
    pub shown: bool,
    /// The open pane's share of `row` as last dragged, and its least width.
    pub share: f32,
    pub min_w: f32,
    /// What dragging its edge resizes, as a share of `row`.
    pub region: Region,
    pub row: f32,
}

impl<T: Copy + PartialEq> RightPanes<'_, T> {
    /// Add the open pane (`body`) and the stack to the row `t`. Returns what was
    /// clicked in the stack: `Some(tab)` to open that one, `Some(None)` to close the
    /// open one.
    pub fn show(
        self,
        t: &mut crate::ui::flex::Tui,
        cx: &mut Cx,
        body: impl FnOnce(&mut egui::Ui, T, &mut Cx),
    ) -> Option<Option<T>> {
        use crate::ui::flex::{self, Flex, leaf};
        use crate::ui::layout::{Edge, PANE_MAX_SHARE};
        if !self.shown {
            return None;
        }
        if let Some(open) = self.open {
            let style = leaf()
                .basis_pct(self.share.min(PANE_MAX_SHARE))
                .min_w(self.min_w);
            flex::pane(t, style, |ui| {
                let frame = egui::Frame::side_top_panel(ui.style());
                flex::boxed(ui, frame, |ui| body(ui, open, cx));
                drag_to_resize(ui, Edge::Left, self.region, self.row, cx);
            });
        }
        let stack_frame = egui::Frame::new()
            .fill(cx.theme.bg)
            .inner_margin(egui::Margin::symmetric(3, 6));
        flex::pane(t, leaf().w(cx.theme.spacing.stack_w), |ui| {
            flex::boxed(ui, stack_frame, |ui| {
                icon_stack(ui, self.items, self.open, Opens::Left)
            })
        })
    }
}

/// The domain state the panes read, all from core.
#[derive(Clone, Copy)]
pub struct CoreView<'a> {
    pub lib: &'a LibraryIndex,
    pub history: &'a History,
    pub collections: &'a Collections,
    /// The Flow on the canvas, if it has been saved.
    pub open_flow: Option<CollectionId>,
    /// How many decks Perform shows (two or four).
    pub decks: usize,
    /// The USB sticks plugged in.
    pub drives: &'a [Drive],
    /// Which of them earshot is using (not safe to pull out).
    pub uses: &'a Uses,
    /// The tracks on a player now, and which (the library outlines their rows in the
    /// player's colour).
    pub loaded: &'a [(TrackId, DeckId)],
    /// The crates, playlists and folders whose bucket tracks are kept downloaded
    /// (`BucketCmd::KeepOffline`).
    pub offline: &'a std::collections::HashSet<CollectionId>,
    /// Which buckets are being read through, and what's waiting to go up to each.
    pub buckets: &'a crate::core::bucket::Activity,
    /// Where tracks come from: music folders, buckets, other programs' libraries.
    pub sources: &'a [crate::core::sources::Source],
    /// How far from the reference's BPM to suggest tracks, as a fraction (0.05 is
    /// ±5 %): `UiPrefs::bpm_range`.
    pub bpm_range: f64,
}

/// The engine as it is this frame, read once by the shell before anything is drawn.
#[derive(Default)]
pub struct EngineFrame {
    /// The engine's snapshot (`None` while audio isn't running).
    pub snap: Option<EngineSnapshot>,
    /// Each player's track details, by `DeckId::index()`.
    pub decks: [Option<DeckInfo>; SLOTS],
    /// The track in the headphones' preview player.
    pub preview: Option<PreviewState>,
}

impl EngineFrame {
    /// A player's details this frame. Every player has them once the frame is read.
    pub fn deck(&self, id: DeckId) -> &DeckInfo {
        self.decks[id.index()].as_ref().expect("a player's info")
    }
}

/// The track in the headphones' preview player.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PreviewState {
    pub id: TrackId,
    /// How far through, 0..1.
    pub at: f32,
    /// Playing (or about to, while it decodes) rather than paused or finished.
    pub playing: bool,
}
