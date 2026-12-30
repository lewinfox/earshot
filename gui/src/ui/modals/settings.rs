//! The settings window: a tab each for audio, the decks, analysis and the keymap. What it changes
//! goes out as commands; the audio tab is [`super::audio`].

use std::path::Path;

use egui::{RichText, Ui};

use super::ModalEnv;
use super::audio::AudioUi;
use crate::core::command::{AppCmd, Command};
use crate::core::keymap::Origin;
use crate::core::view::{SettingsTab, StemMode, ViewCmd};
use crate::ui::theme::THEME;
use crate::ui::widgets::{Button, Seg, Slider, muted, segmented};
use earshot_engine::{HotcueMode, XfCurve};

/// The window's title, which is also its id.
pub const TITLE: &str = "Settings";

const TABS: [(SettingsTab, &str); 5] = [
    (SettingsTab::Audio, "Audio"),
    (SettingsTab::Decks, "Decks"),
    (SettingsTab::Analysis, "Analysis"),
    (SettingsTab::Keymap, "Keymap"),
    (SettingsTab::Display, "Display"),
];

/// The setting for what removing tracks does with their files.
pub const ON_REMOVE: &str = "Removing tracks from the library:";

/// The analysis tab's facts, gathered by the shell.
pub struct AnalysisEnv<'a> {
    /// New tracks get a quick grid.
    pub quick_new: bool,
    /// The folders and buckets are looked through when the app starts.
    pub scan_at_start: bool,
    /// Other libraries' streaming tracks are listed, greyed out.
    pub show_streaming: bool,
    /// What removing tracks from the library does with their files.
    pub on_remove: crate::core::settings::OnRemove,
    /// Background workers allowed at once now.
    pub workers: usize,
    /// The most there can be (the CPU cores).
    pub cores: usize,
    pub stale: &'a Stale,
    /// The stems cache's limit, GB, and what it takes now, bytes.
    pub stems_cache_gb: f64,
    pub stems_used: u64,
    /// The cache of tracks downloaded from buckets: its limit, GB, and what it takes
    /// now, bytes; and whether there are any buckets (else it isn't shown).
    pub s3_cache_gb: f64,
    pub s3_used: u64,
    pub buckets: bool,
}

/// What's known of the tracks with stale analysis (an older analyser, other audio,
/// failed or missing).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Stale {
    /// Not counted since the window opened: the analysis tab asks.
    #[default]
    Unknown,
    Counting,
    Count(usize),
    /// Queued again, this many.
    Queued(usize),
    Failed(String),
}

/// The keymap tab's facts.
pub struct KeymapEnv<'a> {
    /// Where the user's keymap file goes.
    pub path: &'a Path,
    pub origin: &'a Origin,
}

#[derive(Default)]
pub struct SettingsUi {
    pub tab: SettingsTab,
    audio: AudioUi,
    /// The UI size while its slider is dragged (applied on letting go: applying it
    /// mid-drag would move the slider under the pointer).
    ui_scale: Option<f32>,
}

impl SettingsUi {
    /// Opening the window: start the audio tab afresh.
    pub fn reset(&mut self) {
        self.audio.reset();
    }

    pub fn show(&mut self, ctx: &egui::Context, env: &ModalEnv, open: &mut bool) -> Vec<Command> {
        let mut out = vec![];
        super::show_fitted(
            ctx,
            egui::Window::new(TITLE)
                .open(open)
                .resizable(false)
                .collapsible(false),
            |ui| {
                ui.set_width(460.0_f32.min(ui.available_width()));
                ui.horizontal(|ui| {
                    for (tab, name) in TABS {
                        if ui.selectable_label(self.tab == tab, name).clicked() {
                            self.tab = tab;
                        }
                    }
                });
                ui.separator();
                match self.tab {
                    SettingsTab::Audio => {
                        out.extend(self.audio.ui(
                            ui,
                            env.audio_settings,
                            env.audio,
                            env.controller,
                            env.routing,
                        ));
                        out.extend(recordings(ui, env));
                    }
                    SettingsTab::Decks => out.extend(decks(ui, env)),
                    SettingsTab::Analysis => out.extend(analysis(ui, &env.analysis)),
                    SettingsTab::Keymap => out.extend(keymap(ui, &env.keymap_file)),
                    SettingsTab::Display => out.extend(display(ui, env, &mut self.ui_scale)),
                }
            },
        );
        out
    }
}

/// Where recordings of the set go.
fn recordings(ui: &mut Ui, env: &ModalEnv) -> Vec<Command> {
    let mut out = vec![];
    ui.add_space(8.0);
    ui.separator();
    ui.label(RichText::new("Recordings").strong());
    ui.horizontal(|ui| {
        ui.label("Folder");
        ui.label(RichText::new(env.recordings_folder.display().to_string()).monospace());
    });
    ui.horizontal(|ui| {
        if ui.button("Choose…").clicked() {
            out.push(Command::App(AppCmd::PickRecordingsFolder));
        }
        if env.recordings_folder_chosen
            && ui
                .button("Use the default")
                .on_hover_text(
                    crate::core::recording::default_folder()
                        .display()
                        .to_string(),
                )
                .clicked()
        {
            out.push(Command::App(AppCmd::RecordingsFolder(None)));
        }
    });
    muted(
        ui,
        "The record button (Perform's top bar, or Ctrl+R) records the master, as the room \
         hears it, to a 24-bit WAV file named by when it started.",
    );
    out
}

/// The UI size: everything (text, controls, spacing) drawn bigger or smaller.
fn display(ui: &mut Ui, env: &ModalEnv, dragging: &mut Option<f32>) -> Vec<Command> {
    use crate::ui::prefs::UI_SCALES;
    let mut out = vec![];
    ui.horizontal(|ui| {
        ui.label("UI size");
        let mut percent = dragging.unwrap_or(env.ui_scale) * 100.0;
        let r = ui.add(
            egui::Slider::new(
                &mut percent,
                UI_SCALES.start() * 100.0..=UI_SCALES.end() * 100.0,
            )
            .step_by(5.0)
            .suffix("%"),
        );
        if r.dragged() {
            *dragging = Some(percent / 100.0);
        } else if r.drag_stopped() || r.changed() {
            *dragging = None;
            out.push(Command::View(ViewCmd::UiScale(percent / 100.0)));
        }
        if ui.button("Reset").clicked() {
            *dragging = None;
            out.push(Command::View(ViewCmd::UiScale(1.0)));
        }
    });
    muted(
        ui,
        "Text, buttons and spacing all grow or shrink together, and the layout makes \
         room. Also Ctrl + and Ctrl - (Ctrl 0 for 100%). A small screen limits how big \
         it can go: the smallest window must still fit on it.",
    );
    out
}

fn decks(ui: &mut Ui, env: &ModalEnv) -> Vec<Command> {
    let mut out = vec![];
    ui.horizontal(|ui| {
        ui.label("Hot cues on a stopped deck");
        let choices = [
            Seg::new(HotcueMode::PlayOnPress, "Play when pressed")
                .tip("Jump to the hot cue and keep playing"),
            Seg::new(HotcueMode::PlayWhileHeld, "Play while held")
                .tip("Play from the hot cue while it's held; let go to stop and go back"),
        ];
        if let Some(m) = segmented(ui, env.hotcue_mode, &choices) {
            out.push(Command::App(AppCmd::HotcueMode(m)));
        }
    });
    muted(
        ui,
        "On a playing deck a hot cue always jumps there and plays on. Applies to every \
         deck and Prepare's player.",
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label("Crossfader curve");
        let choices = [
            Seg::new(XfCurve::ConstantPower, "Smooth").tip(
                "Each side a little quieter in the middle, so a blend is as loud as one track",
            ),
            Seg::new(XfCurve::Sharp, "Sharp")
                .tip("Both sides full until the middle, for cuts and scratching"),
        ];
        if let Some(c) = segmented(ui, env.xf_curve, &choices) {
            out.push(Command::App(AppCmd::XfCurve(c)));
        }
    });
    muted(
        ui,
        "Sharp: two tracks in the middle are louder than one, and a track doubled on both \
         decks twice as loud.",
    );
    ui.add_space(8.0);
    let mut cue = env.cue_first_beat;
    if ui
        .checkbox(
            &mut cue,
            "Automatically set initial cue to first detected beat",
        )
        .changed()
    {
        out.push(Command::App(AppCmd::CueFirstBeat(cue)));
    }
    muted(
        ui,
        "When a track loads. Off, the cue is at the start of the track.",
    );
    ui.add_space(8.0);
    let mut load = env.load_while_playing;
    if ui
        .checkbox(&mut load, "Allow loading a track onto a playing deck")
        .changed()
    {
        out.push(Command::App(AppCmd::LoadWhilePlaying(load)));
    }
    muted(
        ui,
        "Off, a load onto a playing deck is refused, so the track on air can't be \
         replaced by mistake.",
    );
    ui.add_space(8.0);
    let mut hide = env.auto_hide_mixer;
    if ui
        .checkbox(&mut hide, "Auto-hide mixer when controller connected")
        .changed()
    {
        out.push(Command::View(ViewCmd::AutoHideMixer(hide)));
    }
    muted(
        ui,
        "Perform's mixer starts hidden each time a controller connects; the Mixer switch in \
         the top bar shows it.",
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label("Stem toggle behaviour");
        let choices = [
            Seg::new(StemMode::Toggle, "Toggle")
                .tip("A stem's button turns that stem off or on: VOX takes the vocals out"),
            Seg::new(StemMode::Solo, "Solo")
                .tip("With all stems on, a stem's button plays just that stem"),
        ];
        if let Some(m) = segmented(ui, env.stem_mode, &choices) {
            out.push(Command::View(ViewCmd::StemMode(m)));
        }
    });
    muted(
        ui,
        "Toggle: stem buttons toggle their channel on/off.\nSolo: First press of a stem button \
        turns off all other stem tracks.",
    );
    out
}

fn analysis(ui: &mut Ui, env: &AnalysisEnv) -> Vec<Command> {
    let mut out = vec![];
    let mut quick = env.quick_new;
    if ui
        .checkbox(&mut quick, "Quick-analyse new tracks")
        .changed()
    {
        out.push(Command::App(AppCmd::QuickAnalyseNew(quick)));
    }
    muted(
        ui,
        "A track new to the library is analysed in the background: its beatgrid (one \
         steady tempo) and its key, in a moment. The detailed analysis, which can \
         follow a tempo that drifts, is yours to run (right-click a track).",
    );
    let mut scan = env.scan_at_start;
    if ui
        .checkbox(&mut scan, "Re-scan libraries at startup")
        .changed()
    {
        out.push(Command::App(AppCmd::ScanAtStart(scan)));
    }
    muted(
        ui,
        "Look through the music folders and the buckets for new and changed tracks \
         each time earshot starts. Off: only when you ask (the library's Rescan, a \
         bucket's Read again).",
    );
    let mut streaming = env.show_streaming;
    if ui
        .checkbox(&mut streaming, "Show streaming tracks in library")
        .changed()
    {
        out.push(Command::App(AppCmd::ShowStreaming(streaming)));
    }
    muted(
        ui,
        "Another library's SoundCloud and Spotify tracks, listed greyed out: earshot can't \
         play them, but a SoundCloud one opens in the browser (right-click).",
    );
    ui.horizontal(|ui| {
        use crate::core::settings::OnRemove;
        ui.label(ON_REMOVE);
        for (to, label) in [
            (OnRemove::Ask, "Ask"),
            (OnRemove::Keep, "Keep the files"),
            (OnRemove::Delete, "Delete the files too"),
        ] {
            if ui.radio(env.on_remove == to, label).clicked() && env.on_remove != to {
                out.push(Command::App(AppCmd::OnRemove(to)));
            }
        }
    });
    muted(
        ui,
        "Deleting moves a file on this computer to the bin, and deletes a bucket's \
         track from its bucket for good (if earshot may change the bucket).",
    );
    ui.separator();
    let mut n = env.workers;
    ui.add(Slider::new(
        "Background workers",
        &mut n,
        1..=env.cores.max(1),
    ));
    muted(
        ui,
        "How many tracks the library analyses at once. Each worker holds its own copy \
         of the analysis models, so more use more memory. While a deck plays in \
         Perform, only one runs. Applies at once.",
    );
    if n != env.workers {
        out.push(Command::App(AppCmd::BackgroundWorkers(n)));
    }
    ui.separator();
    let (count, n) = match env.stale {
        Stale::Unknown => {
            out.push(Command::App(AppCmd::CountStale));
            ("Counting…".to_string(), 0)
        }
        Stale::Counting => ("Counting…".to_string(), 0),
        Stale::Count(0) => ("Every track's analysis is up to date.".to_string(), 0),
        Stale::Count(n) => (format!("{n} track{} out of date.", plural(*n)), *n),
        Stale::Queued(n) => (format!("{n} track{} queued again.", plural(*n)), 0),
        Stale::Failed(e) => (format!("Couldn't count them: {e}"), 0),
    };
    ui.horizontal(|ui| {
        if ui
            .add_enabled(n > 0, Button::new("Re-analyse stale tracks"))
            .on_hover_text("Analyse them again in the background, grids in the mode they have")
            .clicked()
        {
            out.push(Command::App(AppCmd::QueueStale));
        }
        ui.label(count);
    });
    muted(
        ui,
        "Stale: analysed by an older version of earshot, the file's audio has changed \
         since, or the analysis failed or never ran.",
    );
    ui.separator();
    let mut gb = env.stems_cache_gb;
    ui.horizontal(|ui| {
        ui.label("Stems storage limit");
        ui.add(
            egui::DragValue::new(&mut gb)
                .range(1.0..=2000.0)
                .speed(1.0)
                .suffix(" GB"),
        );
        muted(ui, format!("{:.1} GB used", env.stems_used as f64 / 1e9));
    });
    muted(ui, "Least recently used stems are removed at startup.");
    if gb != env.stems_cache_gb {
        out.push(Command::App(AppCmd::StemsCacheGb(gb)));
    }
    if env.buckets {
        ui.separator();
        let mut gb = env.s3_cache_gb;
        ui.horizontal(|ui| {
            ui.label("Bucket downloads limit");
            ui.add(
                egui::DragValue::new(&mut gb)
                    .range(1.0..=2000.0)
                    .speed(1.0)
                    .suffix(" GB"),
            );
            muted(ui, format!("{:.1} GB used", env.s3_used as f64 / 1e9));
        });
        muted(
            ui,
            "Tracks from buckets are downloaded when they're loaded or analysed. Over the \
             limit, the ones used least recently are removed; ones kept available \
             offline never are.",
        );
        if gb != env.s3_cache_gb {
            out.push(crate::core::bucket::BucketCmd::CacheGb(gb).into());
        }
    }
    out
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn keymap(ui: &mut Ui, env: &KeymapEnv) -> Option<Command> {
    let mut cmd = None;
    let (status, colour) = match env.origin {
        Origin::BuiltIn => ("Using the built-in keymap.".to_string(), THEME.muted),
        Origin::File => ("Using your keymap file.".to_string(), THEME.ok),
        Origin::Broken(e) => (
            format!("Your keymap file didn't load, so the built-in one is in use:\n{e}"),
            THEME.bad,
        ),
    };
    ui.label(RichText::new(status).color(colour));
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label("File");
        ui.add(
            egui::Label::new(RichText::new(env.path.display().to_string()).monospace())
                .selectable(true),
        );
    });
    ui.horizontal(|ui| {
        if ui
            .add(Button::new("Reload"))
            .on_hover_text("Read the file again (the built-in keymap if it isn't there)")
            .clicked()
        {
            cmd = Some(Command::App(AppCmd::ReloadKeymap));
        }
        let missing = *env.origin == Origin::BuiltIn;
        if ui
            .add_enabled(missing, Button::new("Make a copy to edit"))
            .on_hover_text("Write the built-in keymap to the file, and use it")
            .on_disabled_hover_text("The file is already there")
            .clicked()
        {
            cmd = Some(Command::App(AppCmd::CopyKeymap));
        }
    });
    muted(
        ui,
        "One binding per line; the built-in file's comments explain the format. \
         Delete the file to go back to the built-in keymap.",
    );
    cmd
}
