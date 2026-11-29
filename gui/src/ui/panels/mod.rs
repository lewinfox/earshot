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

/// Panes that open from the right edge of `ui`: an icon stack down the edge, a tab
/// for each of `items`, and beside it the pane of the one that's `open`, which its
/// left edge drags wider or narrower. Draw it before what fills the rest. The one
/// frame-with-tabs for every view that has panes on its right (the library's
/// suggestions, the Flow editor's, Prepare's cue list).
pub struct RightPanes<'a, T> {
    /// Names its panels: one per place it's used (and per mode, where each keeps
    /// its own).
    pub id: &'a str,
    pub items: &'a [StackItem<T>],
    pub open: Option<T>,
    /// Whether it shows at all (it slides away when not).
    pub shown: bool,
    /// The open pane's width, as the layout shares it out (`ui::layout`): 0 when
    /// there's no room for it, and it isn't drawn (its tab stays lit).
    pub width: f32,
    /// What dragging its edge resizes, as a share of `row`.
    pub region: Region,
    pub row: f32,
}

impl<T: Copy + PartialEq> RightPanes<'_, T> {
    /// Draw the stack and the open pane (`body`). Returns what was clicked in the
    /// stack: `Some(tab)` to open that one, `Some(None)` to close the open one.
    pub fn show(
        self,
        ui: &mut egui::Ui,
        cx: &mut Cx,
        body: impl FnOnce(&mut egui::Ui, T, &mut Cx),
    ) -> Option<Option<T>> {
        let stack_frame = egui::Frame::new()
            .fill(cx.theme.bg)
            .inner_margin(egui::Margin::symmetric(3, 6));
        let mut picked = None;
        egui::SidePanel::right(format!("{}-stack", self.id))
            .resizable(false)
            .exact_width(cx.theme.spacing.stack_w)
            .frame(stack_frame)
            .show_animated_inside(ui, self.shown, |ui| {
                picked = icon_stack(ui, self.items, self.open, Opens::Left);
            });
        if let Some(open) = self.open.filter(|_| self.width > 0.0 || !self.shown) {
            egui::SidePanel::right(self.id.to_string())
                .resizable(false)
                .exact_width(self.width.max(1.0))
                .show_animated_inside(ui, self.shown, |ui| {
                    body(ui, open, cx);
                    drag_to_resize(ui, crate::ui::layout::Edge::Left, self.region, self.row, cx);
                });
        }
        picked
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
