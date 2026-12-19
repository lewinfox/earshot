//! Windows over the app, in one stack: the last one opened is on top. They're opened
//! and closed by `ViewCmd::ToggleModal` / `CloseModal`; what they change goes out as
//! commands like everything else.
//!
//! To add one: a variant of `core::view::Modal`, a module here with its drawing,
//! and an arm in [`Modals::show`] (and in [`Modals::open`] if it keeps state that
//! should start afresh each time it opens).

pub mod audio;
pub mod keys;
pub mod metadata;
pub mod sampler;
pub mod settings;

use std::collections::HashMap;

use earshot_engine::{OutputInfo, Routing};

use self::metadata::MetaEditor;
use self::settings::{AnalysisEnv, KeymapEnv, SettingsUi};
use crate::core::command::{Command, ViewCmd};
use crate::core::index::LibraryIndex;
use crate::core::keymap::Keymap;
use crate::core::player::AudioSettings;
use crate::core::store::Sources;
use crate::core::track::TrackId;
use crate::core::view::{Modal, Mode, SettingsTab};

/// What the windows show, gathered by the shell.
pub struct ModalEnv<'a> {
    pub audio_settings: &'a AudioSettings,
    pub audio: &'a Result<OutputInfo, String>,
    /// The connected controller's sound card, if it has one.
    pub controller: Option<&'a crate::core::controller_audio::ControllerAudio>,
    pub routing: Routing,
    pub hotcue_mode: earshot_engine::HotcueMode,
    pub xf_curve: earshot_engine::XfCurve,
    pub cue_first_beat: bool,
    pub load_while_playing: bool,
    /// Where recordings go, and whether that's a folder chosen (not the default).
    pub recordings_folder: std::path::PathBuf,
    pub recordings_folder_chosen: bool,
    pub auto_hide_mixer: bool,
    /// The UI size chosen (Settings > Display).
    pub ui_scale: f32,
    pub stem_mode: crate::core::view::StemMode,
    pub keymap: &'a Keymap,
    pub mode: Mode,
    pub analysis: AnalysisEnv<'a>,
    pub keymap_file: KeymapEnv<'a>,
    pub sampler: sampler::SamplerEnv<'a>,
}

/// Room kept between a window over the app and the app's own edges.
const WINDOW_MARGIN: egui::Vec2 = egui::vec2(24.0, 56.0);

/// Show a window over the app that can't be bigger than the app's window: it's as big
/// as what it holds, and anything taller than the room there is scrolls inside it.
/// Every modal and dialog is shown through this, so none can run off the screen.
pub fn show_fitted<R>(
    ctx: &egui::Context,
    window: egui::Window<'_>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    let room = (ctx.content_rect().size() - WINDOW_MARGIN).max(egui::vec2(200.0, 150.0));
    window
        .constrain(true)
        .max_width(room.x)
        .show(ctx, |ui| {
            // (Not sideways: a window that scrolls both ways takes egui's default
            // size, not its contents'. What's too wide lays itself out narrower: the
            // key help wraps its sections, the sampler goes to one column.)
            ui.set_max_width(room.x);
            egui::ScrollArea::vertical()
                .max_height(room.y)
                .auto_shrink([true, true])
                .show(ui, add)
                .inner
        })
        .and_then(|r| r.inner)
}

#[derive(Default)]
pub struct Modals {
    /// Open windows, bottom first.
    stack: Vec<Modal>,
    /// Opened since last drawn: brought to the top when next drawn.
    raise: Option<Modal>,
    settings: SettingsUi,
    meta: MetaEditor,
}

impl Modals {
    pub fn is_open(&self, m: Modal) -> bool {
        self.stack.contains(&m)
    }

    pub fn open(&mut self, m: Modal) {
        if self.is_open(m) {
            return;
        }
        if m == Modal::Settings {
            self.settings.reset();
        }
        self.stack.push(m);
        self.raise = Some(m);
    }

    /// Open the settings on a tab (or show that tab, if they're open).
    pub fn settings(&mut self, tab: SettingsTab) {
        self.open(Modal::Settings);
        self.settings.tab = tab;
        self.raise = Some(Modal::Settings);
    }

    /// The settings window's tab.
    #[cfg(test)]
    pub fn settings_tab(&self) -> SettingsTab {
        self.settings.tab
    }

    /// Open the metadata editor on these tracks (afresh, if it was open).
    pub fn edit_tracks(&mut self, tracks: Vec<TrackId>, lib: &LibraryIndex) {
        self.meta.open(tracks, lib);
        self.open(Modal::Metadata);
        self.raise = Some(Modal::Metadata);
    }

    /// Where the metadata editor's values came from, from the Store.
    pub fn meta_sources(&mut self, m: HashMap<i64, HashMap<String, Sources>>) {
        self.meta.set_sources(&m);
    }

    pub fn close(&mut self, m: Modal) {
        self.stack.retain(|&o| o != m);
    }

    pub fn toggle(&mut self, m: Modal) {
        if self.is_open(m) {
            self.close(m);
        } else {
            self.open(m);
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, env: &ModalEnv, out: &mut Vec<Command>) {
        if let Some(m) = self.raise.take() {
            let title = match m {
                Modal::Settings => settings::TITLE,
                Modal::Keys => keys::TITLE,
                Modal::Metadata => metadata::TITLE,
                Modal::Sampler => sampler::TITLE,
            };
            ctx.move_to_top(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::new(title),
            ));
        }
        for m in self.stack.clone() {
            let mut open = true;
            match m {
                Modal::Settings => out.extend(self.settings.show(ctx, env, &mut open)),
                Modal::Keys => {
                    show_fitted(
                        ctx,
                        egui::Window::new(keys::TITLE)
                            .open(&mut open)
                            .resizable(false),
                        |ui| keys::keys_help(ui, env.keymap, env.mode),
                    );
                }
                Modal::Metadata => {
                    let mut done = false;
                    show_fitted(
                        ctx,
                        egui::Window::new(metadata::TITLE)
                            .open(&mut open)
                            .resizable(false)
                            .collapsible(false),
                        |ui| done = self.meta.ui(ui, out),
                    );
                    open &= !done;
                }
                Modal::Sampler => {
                    show_fitted(
                        ctx,
                        egui::Window::new(sampler::TITLE)
                            .open(&mut open)
                            .resizable(false),
                        |ui| sampler::ui(ui, &env.sampler, out),
                    );
                }
            }
            if !open {
                out.push(Command::View(ViewCmd::CloseModal(m)));
            }
        }
    }
}
