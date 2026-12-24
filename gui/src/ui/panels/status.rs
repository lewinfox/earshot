//! The top bar (mode, menu, audio, MIDI and analysis pills, frame timing) and the
//! status line along the bottom: what earshot is doing in the background (with a
//! progress bar when it can be counted), then the MIDI log.

use std::collections::{HashMap, HashSet};

use earshot_engine::{DeckId, OutputInfo};
use egui::{RichText, Ui};

use super::{Cx, Panel};
use crate::core::command::{AppCmd, Command, ViewCmd};
use crate::core::edit::EditCmd;
use crate::core::index::LibraryCmd;
use crate::core::jobs::{Jobs, Running};
use crate::core::notice::{Level, Notice};
use crate::core::view::{Modal, Mode, SettingsTab};
use crate::ui::widgets::{HwButton, Icon, Intent, Pill, Seg, muted, segmented};

/// Tracks being analysed, and failures since they were last dismissed.
#[derive(Default)]
pub struct AnalysisSummary {
    pub busy: HashSet<i64>,
    pub running: HashMap<i64, f64>,
    pub failed: u32,
    pub last_error: String,
    /// The analysis worker was refused (it doesn't match this app): why. Until a
    /// restart, nothing is analysed.
    pub worker_problem: Option<String>,
}

/// The CPU meter: how much of its time the audio engine needs.
pub struct Meter<'a> {
    /// The slowest recent audio callback, as a share of its time (1 or more: too
    /// slow, the sound drops out). `None` without audio.
    pub load: Option<f32>,
    /// Frame timing, and the audio callback's: the tooltip.
    pub detail: [&'a str; 2],
    /// The memory watch's latest reading (`None` until it has one).
    pub memory: Option<crate::core::log::Memory>,
}

/// Something the user should know about while it lasts: a pill in the top bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub text: String,
    /// The tooltip: what it means and what to do.
    pub tip: String,
    /// Red, not amber.
    pub serious: bool,
}

pub struct TopBar<'a> {
    pub audio: &'a Result<OutputInfo, String>,
    /// What that output is called ("Speakers", "DDJ-400"), if known.
    pub audio_name: Option<&'a str>,
    /// The machine can't keep up, and what the audio is doing about it: real time
    /// lost, keylock on its lighter setting, a low-power profile (`EarshotApp::
    /// watch_strain`).
    pub alerts: &'a [Alert],
    /// The audio stalled and was restarted, or keeps stalling (`core::audio_watch`).
    pub audio_note: Option<&'a str>,
    /// The controller's sound card (its name) couldn't be opened, and why: with a
    /// button to take it from PipeWire.
    pub controller_busy: Option<(&'a str, &'a str)>,
    /// The open MIDI inputs, with the mapping each got.
    pub midi_devices: &'a [crate::core::midi::Port],
    /// Every MIDI device plugged in, opened or not.
    pub midi_found: &'a [crate::core::midi::Found],
    /// Every mapping there is (its key and name), to pick one from.
    pub mappings: &'a [(String, String)],
    pub analysis: &'a AnalysisSummary,
    /// The jobs running and queued, for the jobs pill.
    pub jobs: &'a [Running],
    pub hud: Meter<'a>,
    /// What undo and redo would do ("edit title"), if anything.
    pub undo: Option<String>,
    pub redo: Option<String>,
    /// The tracks selected in the library, for "Edit metadata…".
    pub selected: Vec<crate::core::track::TrackId>,
    /// Why their metadata can't be edited just now ([`edit_blocked`]), if it can't.
    pub edit_blocked: Option<String>,
    /// Recording the set: the record button and its counter.
    pub recording: &'a crate::core::recording::Status,
}

/// What opens the metadata editor on `n` tracks is called: in the Edit menu and the
/// track menu.
pub fn edit_metadata_label(n: usize) -> String {
    if n > 1 {
        format!("Edit metadata of {n} tracks…")
    } else {
        "Edit metadata…".to_string()
    }
}

/// Why these tracks' metadata can't be edited just now, if it can't: a bucket's track
/// is edited in its downloaded copy (which is then uploaded), so one that isn't
/// downloaded has nothing to edit.
pub fn edit_blocked(
    lib: &crate::core::index::LibraryIndex,
    tracks: &[crate::core::track::TrackId],
) -> Option<String> {
    let away = tracks
        .iter()
        .filter(|id| lib.downloaded(**id) == Some(false))
        .count();
    match (away, tracks.len()) {
        (0, _) => None,
        (_, 1) => Some("You must download this track to edit its metadata".into()),
        (a, n) if a == n => Some("You must download these tracks to edit their metadata".into()),
        (a, n) => Some(format!(
            "{a} of these {n} tracks aren't downloaded: download them to edit their metadata"
        )),
    }
}

/// Between the top bar's groups.
const GROUP_GAP: f32 = 12.0;

impl Panel for TopBar<'_> {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        // Three groups: the app's controls and the jobs on the left, the system's state
        // on the right, and the effect units centred between them. In a window too
        // narrow for all three on a line, the effect units wrap onto a line of their
        // own. Each group's width is last frame's (a frame is drawn again when one
        // changes). The bar is exactly as wide as the window: a group with no room
        // left is cut off at its place, never drawn past the edge.
        let full = ui.max_rect();
        let id = egui::Id::new("top-bar-sizes");
        let [left_w, right_w, fx_w, tallest]: [f32; 4] =
            ui.ctx().data(|d| d.get_temp(id)).unwrap_or_default();
        // A line as tall as the tallest thing in it (a pill is taller than text), so
        // the bar is tall enough for all of it.
        let line = ui.spacing().interact_size.y.max(tallest);
        let row = egui::Rect::from_min_size(full.min, egui::vec2(full.width(), line));
        let one_line = left_w + fx_w + right_w + 2.0 * GROUP_GAP <= row.width();
        let child = |ui: &mut Ui, rect: egui::Rect, layout: egui::Layout| {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
            // Cut off at its sides only: a pill is taller than a line of text.
            let clip = ui.clip_rect();
            c.set_clip_rect(
                clip.with_min_x(clip.left().max(rect.left() - 1.0))
                    .with_max_x(clip.right().min(rect.right() + 1.0)),
            );
            c
        };
        let mut left = child(ui, row, egui::Layout::left_to_right(egui::Align::Center));
        self.left_group(&mut left, cx);
        let left_now = left.min_rect().width();
        // The right group has what the left leaves.
        let room = row.with_min_x((row.left() + left_now + GROUP_GAP).min(row.right()));
        let mut right = child(ui, room, egui::Layout::right_to_left(egui::Align::Center));
        self.right_group(&mut right, cx);
        let right_now = right.min_rect().width();
        let (fx_room, centre, used) = if one_line {
            let gap = row
                .with_min_x(row.left() + left_now + GROUP_GAP)
                .with_max_x(row.right() - right_now - GROUP_GAP);
            (gap, row.center().x, row)
        } else {
            let second = row.translate(egui::vec2(0.0, line + ui.spacing().item_spacing.y));
            (second, second.center().x, row.union(second))
        };
        let mut fx = child(
            ui,
            fx_room,
            egui::Layout::left_to_right(egui::Align::Center),
        );
        let fx_now = centred_fx(&mut fx, centre, fx_w, cx);
        ui.allocate_rect(used, egui::Sense::hover());
        let tallest_now = [left.min_rect(), right.min_rect(), fx.min_rect()]
            .iter()
            .fold(0.0_f32, |h, r| h.max(r.height()));
        let now = [left_now, right_now, fx_now, tallest_now];
        let was = [left_w, right_w, fx_w, tallest];
        if now.iter().zip(was).any(|(a, b)| (a - b).abs() > 0.5) {
            ui.ctx().data_mut(|d| d.insert_temp(id, now));
            ui.ctx().request_discard("the top bar's groups' sizes");
        }
    }
}

impl TopBar<'_> {
    /// The system's state, from the right edge in.
    fn right_group(&self, ui: &mut Ui, cx: &mut Cx) {
        if ui.button("Keys").clicked() {
            cx.send(ViewCmd::ToggleModal(Modal::Keys));
        }
        self.memory_meter(ui, cx);
        ui.add_space(6.0);
        self.cpu_meter(ui, cx);
        ui.add_space(6.0);
        self.midi_pill(ui, cx);
        self.audio_pill(ui, cx);
        for a in self.alerts {
            let intent = if a.serious {
                Intent::Danger
            } else {
                Intent::Warning
            };
            ui.add(Pill::new(&a.text, intent)).on_hover_text(&a.tip);
        }
        self.analysis_pill(ui, cx);
    }

    /// The menus, the mode and its options, then the jobs.
    fn left_group(&self, ui: &mut Ui, cx: &mut Cx) {
        {
            ui.menu_button("Menu", |ui| {
                ui.menu_button("Import", |ui| {
                    if ui.button("Folder…").clicked() {
                        cx.send(LibraryCmd::PickRoots);
                        ui.close();
                    }
                });
                if ui.button("Settings…").clicked() {
                    cx.send(ViewCmd::ToggleModal(Modal::Settings));
                    ui.close();
                }
                if ui
                    .button("Sampler…")
                    .on_hover_text("The 16 sampler slots: a sound for each, its volume and loop")
                    .clicked()
                {
                    cx.send(ViewCmd::ToggleModal(Modal::Sampler));
                    ui.close();
                }
                if ui.button("Rescan library").clicked() {
                    cx.send(LibraryCmd::Rescan);
                    ui.close();
                }
                if ui
                    .button("Re-analyse stale tracks…")
                    .on_hover_text(
                        "Settings > Analysis: how many are out of date, and re-analyse them",
                    )
                    .clicked()
                {
                    cx.send(ViewCmd::Settings(SettingsTab::Analysis));
                    ui.close();
                }
                ui.menu_button("View", |ui| {
                    ui.menu_button("UI size", |ui| {
                        let now = cx.prefs.ui_scale;
                        for z in crate::ui::prefs::UI_SCALE_CHOICES {
                            let name = format!("{:.0}%", z * 100.0);
                            if ui.radio((now - z).abs() < 0.01, name).clicked() {
                                cx.send(ViewCmd::UiScale(z));
                                ui.close();
                            }
                        }
                    });
                });
                ui.menu_button("Debug", |ui| {
                    let mut pretend = cx.prefs.pretend_controller;
                    if ui
                        .checkbox(&mut pretend, "Pretend a controller is connected")
                        .on_hover_text(
                            "Lay the app out as it is with a controller (the decks' pads, \
                             the mixer), without one",
                        )
                        .changed()
                    {
                        cx.send(ViewCmd::PretendController(pretend));
                        ui.close();
                    }
                });
            });
            if cx.prefs.mode == Mode::Prepare {
                ui.menu_button("Edit", |ui| {
                    for (label, what, keys, cmd) in [
                        ("Undo", &self.undo, "Ctrl+Z", Command::Undo),
                        ("Redo", &self.redo, "Ctrl+Shift+Z", Command::Redo),
                    ] {
                        let text = match what {
                            Some(w) => format!("{label} {w}"),
                            None => label.to_string(),
                        };
                        let b = egui::Button::new(text).shortcut_text(keys);
                        if ui.add_enabled(what.is_some(), b).clicked() {
                            cx.send(cmd);
                            ui.close();
                        }
                    }
                    ui.separator();
                    let n = self.selected.len();
                    let unavailable = match n {
                        0 => Some("Select tracks in the library first"),
                        _ => self.edit_blocked.as_deref(),
                    };
                    if crate::ui::widgets::menu_item(ui, edit_metadata_label(n), unavailable) {
                        cx.send(EditCmd::Editor(self.selected.clone()));
                        ui.close();
                    }
                });
            }
            let mut mode = cx.prefs.mode;
            egui::ComboBox::from_id_salt("mode")
                .selected_text(match mode {
                    Mode::Prepare => "Prepare",
                    Mode::Perform => "Perform",
                    Mode::Controller => "Controller",
                    Mode::Debug => "Debug",
                    Mode::FxLab => "FX Lab",
                })
                .width(90.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut mode, Mode::Prepare, "Prepare")
                        .on_hover_text("One player: set cues, fix beat grids, build playlists");
                    ui.selectable_value(&mut mode, Mode::Perform, "Perform")
                        .on_hover_text("Two or four decks and the mixer");
                    ui.selectable_value(&mut mode, Mode::Controller, "Controller")
                        .on_hover_text("Perform's decks, with a MIDI controller's mapping to test");
                    ui.selectable_value(&mut mode, Mode::FxLab, "FX Lab")
                        .on_hover_text(
                            "Perform's decks over the effects lab: build effects, tune them on the \
                         music, and save them",
                        );
                    if cfg!(debug_assertions) {
                        ui.selectable_value(&mut mode, Mode::Debug, "Debug").on_hover_text(
                            "The log, a spectrogram of the output, and an export for reporting a \
                             problem (debug builds only)",
                        );
                    }
                });
            if mode != cx.prefs.mode {
                cx.send(ViewCmd::SetMode(mode));
            }
            if mode == Mode::Prepare {
                target(ui, cx);
            }
            deck_count(ui, cx);
            layers(ui, cx);
            panes(ui, cx);
            // Perform's, and wherever a recording is going, so it can be stopped.
            if mode == Mode::Perform || self.recording.recording {
                record_button(ui, self.recording, cx);
            }
            self.jobs_pill(ui, cx);
        }
    }

    /// The output device (and headphones', if separate): green, or amber with a
    /// warning. Its format is in Settings > Audio, where a click goes.
    fn audio_pill(&self, ui: &mut Ui, cx: &mut Cx) {
        let (audio, ok) = match self.audio {
            Ok(i) => (
                format!(
                    "{}{}{}",
                    if i.null || i.phones_error.is_some() {
                        "⚠ "
                    } else {
                        ""
                    },
                    self.audio_name.unwrap_or(&i.device),
                    i.phones
                        .as_ref()
                        .map_or(String::new(), |(p, _)| format!(" · headphones: {p}")),
                ),
                !i.null && i.phones_error.is_none(),
            ),
            Err(e) => (format!("no audio: {e}"), false),
        };
        let (audio, ok) = match self.audio_note {
            Some(note) => (format!("⚠ {note}"), false),
            None => (audio, ok),
        };
        if let Some((card, why)) = self.controller_busy
            && ui
                .add(Pill::new(
                    &format!("Take {card} from PipeWire"),
                    Intent::Warning,
                ))
                .on_hover_text(format!(
                    "Earshot couldn't open {card}'s sound card ({why}). Click to turn off \
                     PipeWire's use of it (back on when earshot quits) and play to it"
                ))
                .clicked()
        {
            cx.send(AppCmd::TakeControllerAudio);
        }
        let intent = if ok { Intent::Success } else { Intent::Warning };
        if ui
            .add(Pill::new(&audio, intent))
            .on_hover_text("Audio settings")
            .clicked()
        {
            cx.send(ViewCmd::Settings(SettingsTab::Audio));
        }
    }

    /// The MIDI controllers connected. Clicked, reconnect.
    /// "MIDI: <device>"; clicked, each device's mapping to pick from (remembered
    /// for the device), and reconnect.
    fn midi_pill(&self, ui: &mut Ui, cx: &mut Cx) {
        use crate::core::controllers::device_key;
        let devices = self.midi_devices;
        let found = self.midi_found;
        // The devices plugged in that aren't the controller in use.
        let others = found
            .iter()
            .filter(|f| !devices.iter().any(|d| d.name == f.name))
            .count();
        let midi = if devices.is_empty() {
            match others {
                0 => "MIDI: none".to_string(),
                n => format!("MIDI: none (+{n})"),
            }
        } else {
            let names: Vec<&str> = devices
                .iter()
                .map(|d| d.name.split(':').next().unwrap_or(&d.name))
                .collect();
            match others {
                0 => format!("MIDI: {}", names.join(", ")),
                n => format!("MIDI: {} (+{n})", names.join(", ")),
            }
        };
        let intent = if devices.is_empty() {
            Intent::Neutral
        } else {
            Intent::Success
        };
        let pill = ui
            .add(Pill::new(&midi, intent))
            .on_hover_text("Click to pick the controller and its mapping, or reconnect MIDI");
        egui::Popup::menu(&pill)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(260.0);
                if found.is_empty() && devices.is_empty() {
                    ui.label("No MIDI device is connected.");
                }
                // A device plugged in that isn't the controller: which is. (One at a
                // time: it's the one read, lit, and played through. earshot never
                // changes it by itself.)
                if others > 0 {
                    ui.label(egui::RichText::new("Controller").strong());
                    for f in found {
                        let using = devices.iter().any(|d| d.name == f.name);
                        if ui.radio(using, f.label()).clicked() && !using {
                            cx.send(AppCmd::UseController(f.key.clone()));
                            ui.close();
                        }
                    }
                    ui.label(
                        egui::RichText::new("Stop the decks to change it.")
                            .size(11.0)
                            .color(cx.theme.muted),
                    );
                    ui.separator();
                }
                for d in devices {
                    ui.label(egui::RichText::new(&d.name).strong());
                    let current = d.mapping.as_ref().map(|p| p.id.key());
                    let key = device_key(&d.name, d.usb.as_deref());
                    if self.mappings.is_empty() {
                        ui.label("No mappings yet: make one in Controller mode.");
                    }
                    for (m, label) in self.mappings {
                        if ui
                            .radio(current.as_deref() == Some(m.as_str()), label)
                            .clicked()
                            && current.as_deref() != Some(m.as_str())
                        {
                            cx.send(AppCmd::UseMapping {
                                device: key.clone(),
                                mapping: m.clone(),
                            });
                            ui.close();
                        }
                    }
                    if let Some(p) = &d.mapping
                        && p.id.model.is_none()
                    {
                        ui.label(format!("Now: {} (shared lines only)", p.label()));
                    }
                    ui.separator();
                }
                if ui.button("Reconnect MIDI").clicked() {
                    cx.send(AppCmd::ReconnectMidi);
                    ui.close();
                }
            });
    }

    /// "CPU" and a bar: green, amber from half, red from 80 % (where a callback
    /// counts as slow).
    fn cpu_meter(&self, ui: &mut Ui, cx: &mut Cx) {
        let t = cx.theme;
        let load = self.hud.load;
        let (rect, r) = ui.allocate_exact_size(egui::vec2(60.0, 10.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 2.0, t.line);
        if let Some(l) = load {
            let colour = match l {
                l if l >= 0.8 => t.bad,
                l if l >= 0.5 => t.warn,
                _ => t.ok,
            };
            let mut fill = rect;
            fill.set_width(rect.width() * l.clamp(0.02, 1.0));
            p.rect_filled(fill, 2.0, colour);
        }
        let tip = match load {
            Some(l) => format!(
                "Audio engine load: {:.0} % of the time it has, at worst lately\n{}\n{}",
                l * 100.0,
                self.hud.detail[1],
                self.hud.detail[0]
            ),
            None => format!("No audio\n{}", self.hud.detail[0]),
        };
        r.on_hover_text(tip);
        ui.label(RichText::new("CPU").size(11.0));
    }

    /// "MEM" and a bar: the machine's RAM in use. Amber when it's low (little free,
    /// or the swap mostly used), red when it's stalling for memory (swapping hard,
    /// which can stall the audio).
    fn memory_meter(&self, ui: &mut Ui, cx: &mut Cx) {
        let t = cx.theme;
        let mem = self.hud.memory;
        let (rect, r) = ui.allocate_exact_size(egui::vec2(60.0, 10.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, 2.0, t.line);
        if let Some(m) = mem {
            let colour = if m.stalled() {
                t.bad
            } else if m.low() {
                t.warn
            } else {
                t.ok
            };
            let mut fill = rect;
            fill.set_width(rect.width() * m.used().clamp(0.02, 1.0));
            p.rect_filled(fill, 2.0, colour);
        }
        let mb = |b: u64| b >> 20;
        let tip = match mem {
            Some(m) => {
                let mut tip = format!(
                    "Memory: {} of {} MB in use; swap {} of {} MB
\
                     Earshot: {} MB ({} MB of deck audio kept in RAM)",
                    mb(m.total - m.available.min(m.total)),
                    mb(m.total),
                    mb(m.swap_total - m.swap_free.min(m.swap_total)),
                    mb(m.swap_total),
                    mb(m.ours),
                    mb(m.locked),
                );
                if m.stalled() {
                    tip += &format!(
                        "\nThe system is waiting for memory {:.0} % of the time: \
                         close something",
                        m.stall
                    );
                }
                tip
            }
            None => "Memory: not measured".into(),
        };
        r.on_hover_text(tip);
        ui.label(RichText::new("MEM").size(11.0));
    }

    /// "503 jobs", with a spinner, while any run or wait: every job, running or
    /// waiting (a summary row like "500 tracks waiting" counts as its 500); clicked,
    /// a dropdown with a row for each (and Stop analysis, while there's analysis).
    fn jobs_pill(&self, ui: &mut Ui, cx: &mut Cx) {
        if self.jobs.is_empty() {
            return;
        }
        let c = Jobs::count(self.jobs);
        let text = match c.total() {
            0 => "waiting".to_string(),
            n => format!("{n} job{}", if n == 1 { "" } else { "s" }),
        };
        let analysing = !self.analysis.busy.is_empty();
        let r = ui
            .add(Pill::new(&text, Intent::Info).busy())
            .on_hover_text(format!("{} running, {} waiting", c.running, c.waiting));
        egui::Popup::menu(&r)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(320.0);
                for j in self.jobs {
                    job_line(ui, j, cx);
                }
                if analysing {
                    ui.separator();
                    if ui.button("Stop analysis").clicked() {
                        cx.send(AppCmd::StopAnalysis);
                        ui.close();
                    }
                }
            });
    }

    fn analysis_pill(&self, ui: &mut Ui, cx: &mut Cx) {
        let a = self.analysis;
        if let Some(why) = &a.worker_problem {
            ui.add(Pill::new("analysis worker out of date", Intent::Danger))
                .on_hover_text(why);
            return;
        }
        // What's being analysed is in the jobs pill: this is for failures.
        let n = a.busy.len();
        if a.failed == 0 {
            return;
        }
        let text = format!("analysis: {} failed", a.failed);
        // Only failures, nothing running: red. Still working: amber.
        let intent = if n == 0 {
            Intent::Danger
        } else {
            Intent::Warning
        };
        let r = ui.add(Pill::new(&text, intent));
        let running: Vec<String> = a
            .running
            .keys()
            .filter_map(|id| cx.core.lib.get(*id))
            .map(|t| format!("Now: {}", t.title))
            .collect();
        let failures = if a.last_error.is_empty() {
            "Click to dismiss failures".to_string()
        } else {
            format!("Last error: {}\nClick to dismiss.", a.last_error)
        };
        let r = r.on_hover_text([running.join("\n"), failures].join("\n").trim().to_string());
        if r.clicked() {
            cx.send(AppCmd::DismissFailures);
        }
    }
}

/// The MIDI messages last received, newest first.
/// Perform's 2 / 4 deck toggle. Back to two only once decks 3 and 4 have stopped, so
/// nothing plays out of sight.
/// The switch for Perform's mixer, to show or hide it mid-set.
fn panes(ui: &mut Ui, cx: &mut Cx) {
    let mixer = cx.prefs.mixer_shown();
    // A square button with a fader icon, lit while the mixer shows.
    let side = ui.spacing().interact_size.y;
    let r = ui
        .add(
            HwButton::new("Mixer", cx.theme.accent, egui::vec2(side, side))
                .icon(Icon::Faders)
                .font(side * 0.6)
                .lit(mixer),
        )
        .on_hover_text(if mixer {
            "Hide the mixer between the decks"
        } else {
            "Show the mixer between the decks"
        });
    if r.clicked() {
        cx.send(ViewCmd::ShowMixer(!mixer));
    }
}

/// The record button: a red circle, a red square while recording, with how long the
/// recording is beside it (amber if any of it was lost), or "Waiting…" until a deck
/// starts playing.
fn record_button(ui: &mut Ui, rec: &crate::core::recording::Status, cx: &mut Cx) {
    let side = ui.spacing().interact_size.y;
    let (rect, r) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    let on = rec.recording;
    let tip = if rec.waiting {
        "Recording starts when a deck starts playing. Click to cancel (Ctrl+R)".to_string()
    } else if on {
        "Stop recording (Ctrl+R)".to_string()
    } else {
        "Record the set: the master, as the room hears it, to a WAV file (Ctrl+R)".to_string()
    };
    let r = r.on_hover_text(tip);
    r.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            if on { "Stop recording" } else { "Record" },
        )
    });
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let v = ui.style().interact(&r);
        p.rect(
            rect,
            v.corner_radius,
            v.weak_bg_fill,
            v.bg_stroke,
            egui::StrokeKind::Inside,
        );
        let red = cx.theme.bad;
        if on {
            let s = side * 0.36;
            p.rect_filled(
                egui::Rect::from_center_size(rect.center(), egui::vec2(s, s)),
                2.0,
                red,
            );
        } else {
            p.circle_filled(rect.center(), side * 0.24, red);
        }
    }
    if r.clicked() {
        cx.send(AppCmd::ToggleRecording);
    }
    if rec.waiting {
        ui.label(RichText::new("Waiting…").color(cx.theme.bad))
            .on_hover_text("Recording starts when a deck starts playing");
    } else if on {
        let secs = rec.elapsed().as_secs();
        let text = format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
        let colour = if rec.dropped > 0 {
            cx.theme.warn
        } else {
            cx.theme.bad
        };
        let mut hover = match &rec.file {
            Some(f) => format!("Recording to {}", f.display()),
            None => "Starting…".to_string(),
        };
        if rec.dropped > 0 && rec.rate > 0 {
            hover.push_str(&format!(
                "\n{:.1} s of audio lost: the disk didn't keep up, or the audio restarted",
                rec.dropped as f64 / rec.rate as f64
            ));
        }
        ui.label(RichText::new(text).monospace().color(colour))
            .on_hover_text(hover);
    }
}

/// The effect units, centred on `centre` as far as `ui` (the room they have) allows.
/// `width`: theirs last frame. Returns what they took this frame.
fn centred_fx(ui: &mut Ui, centre: f32, width: f32, cx: &mut Cx) -> f32 {
    let room = ui.max_rect().x_range();
    let at = (centre - width / 2.0).min(room.max - width).max(room.min);
    ui.add_space(at - ui.cursor().min.x);
    let start = ui.cursor().min.x;
    super::fx::show(ui, cx.engine.snap.as_ref(), cx.effects, cx.out);
    ui.cursor().min.x - start
}

/// Four decks: which deck each hand plays (the keyboard's left and right keys, a
/// controller's left and right decks), as `[1] | [2]` in the decks' colours. The left
/// switches between 1 and 3 (G), the right between 2 and 4 (H).
fn layers(ui: &mut Ui, cx: &mut Cx) {
    if !cx.prefs.four_decks() {
        return;
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (side, hand, other) in [(0, "left", [1, 3]), (1, "right", [2, 4])] {
            if side == 1 {
                ui.label(RichText::new("|").color(cx.theme.muted));
            }
            let deck = cx.prefs.active_deck(side);
            let n = deck.index() + 1;
            let colour = cx.theme.deck_colour(deck);
            let text = RichText::new(n.to_string()).strong().color(colour);
            let r = ui
                .add(
                    egui::Button::new(text)
                        .stroke(egui::Stroke::new(1.0_f32, colour))
                        .min_size(egui::vec2(24.0, 0.0)),
                )
                .on_hover_text(format!(
                    "The {hand} hand (its keys, and the controller's {hand} deck) plays deck \
                     {n}. Click or press {} for deck {}",
                    if side == 0 { "G" } else { "H" },
                    if n == other[0] { other[1] } else { other[0] }
                ));
            let name = format!("{}{} hand's deck", hand[..1].to_uppercase(), &hand[1..]);
            r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
            if r.clicked() {
                cx.send(ViewCmd::SwitchLayer(side));
            }
        }
    });
}

fn deck_count(ui: &mut Ui, cx: &mut Cx) {
    let now = cx.prefs.decks().len();
    // Fewer decks can't hide one that's playing.
    let playing_past = |n: usize| {
        cx.engine
            .snap
            .as_ref()
            .is_some_and(|s| s.live().iter().skip(n).any(|d| d.playing))
    };
    let counts = [
        Seg::new(1, "1 deck")
            .tip("One deck")
            .enabled(!playing_past(1))
            .disabled_tip("Stop the other decks first"),
        Seg::new(2, "2 decks")
            .tip("Two decks")
            .enabled(!playing_past(2))
            .disabled_tip("Stop decks 3 and 4 first"),
        Seg::new(4, "4 decks").tip("Four decks, smaller"),
    ];
    // One deck is for Prepare only.
    let counts = if cx.prefs.mode == Mode::Prepare {
        &counts[..]
    } else {
        &counts[1..]
    };
    if let Some(n) = segmented(ui, now, counts) {
        cx.send(ViewCmd::DeckCount(n));
    }
}

/// Prepare's target: which showing deck its tools work on.
fn target(ui: &mut Ui, cx: &mut Cx) {
    let current = cx.prefs.target();
    let name = |d: DeckId| format!("Deck {}", d.index() + 1);
    ui.label(RichText::new("Tools on").color(cx.theme.muted));
    egui::ComboBox::from_id_salt("target-deck")
        .selected_text(name(current))
        .width(70.0)
        .show_ui(ui, |ui| {
            for d in cx.prefs.decks() {
                if ui.selectable_label(d == current, name(d)).clicked() && d != current {
                    cx.send(ViewCmd::Target(d));
                }
            }
        })
        .response
        .on_hover_text("The deck whose track Prepare's tools (tempo lock, stems, trim) work on");
}

/// A job's line: spinner (or "queued"), what it's doing, and its bar when counted.
fn job_line(ui: &mut Ui, j: &Running, cx: &mut Cx) {
    let t = cx.theme;
    ui.horizontal(|ui| {
        if j.queued {
            muted(ui, "queued");
        } else {
            ui.spinner();
        }
        let text = RichText::new(j.text()).size(11.0);
        ui.label(if j.queued { text.color(t.muted) } else { text });
        if let Some(f) = j.fraction() {
            ui.add(
                egui::ProgressBar::new(f)
                    .desired_width(160.0)
                    .desired_height(8.0)
                    .fill(t.accent),
            );
            muted(ui, format!("{:.0} %", f * 100.0));
        }
        if j.cancellable
            && !j.cancelling
            && ui
                .small_button("Cancel")
                .on_hover_text(format!("Stop {}", j.title))
                .clicked()
        {
            cx.send(AppCmd::CancelJob(j.id));
        }
    });
}

/// The bottom line: messages for the user, newest first, then the first job with
/// its bar (the others in the top bar's jobs pill).
pub struct StatusLine<'a> {
    pub jobs: &'a [Running],
    /// Messages for the user, oldest first (each drawn with a close button).
    pub notices: &'a [Notice],
}

impl Panel for StatusLine<'_> {
    fn ui(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let t = cx.theme;
        ui.horizontal(|ui| {
            // Newest first.
            for n in self.notices.iter().rev() {
                let (colour, icon) = match n.level {
                    Level::Info => (t.warn, ""),
                    Level::Warning => (t.bad, "⚠ "),
                };
                egui::Frame::new()
                    .fill(colour.gamma_multiply(0.18))
                    .stroke(egui::Stroke::new(1.0_f32, colour))
                    .corner_radius(3)
                    .inner_margin(egui::Margin::symmetric(6, 0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{icon}{}", n.text))
                                    .size(11.0)
                                    .color(colour),
                            );
                            if ui
                                .add(egui::Button::new(RichText::new("×").size(13.0)).frame(false))
                                .on_hover_text("Dismiss")
                                .clicked()
                            {
                                cx.send(AppCmd::DismissNotice(n.id));
                            }
                        });
                    });
            }
            if let Some(first) = self.jobs.first() {
                if !self.notices.is_empty() {
                    ui.separator();
                }
                job_line(ui, first, cx);
                // Every other job, those a summary row stands for too.
                let first_n = if first.counted { 1 } else { first.stands_for };
                let more = Jobs::count(self.jobs).total().saturating_sub(first_n);
                if more > 0 {
                    muted(ui, format!("+{more} more"));
                }
            }
        });
    }
}
