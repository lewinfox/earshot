//! Each place music comes from, as an icon in the library's left stack and the pane
//! it opens: a DJ program's library (always listed: one not found has a button to
//! say where it is), another library added by hand, each USB stick while it's
//! plugged in, and Manage (which adds sources: music folders, buckets, libraries).
//!
//! What a source can do shows only where it can: every library has its playlists
//! and Import; a stick also has its light, Eject, its files and Convert, and takes
//! playlists dropped on it.

use std::borrow::Cow;

use egui::{RichText, Ui};

use super::{ExtView, ExternalUi, Scan};
use crate::core::command::Command;
use crate::core::drives::Drive;
use crate::core::external::ExternalCmd;
use crate::core::sources::{Source, SourceKind};
use crate::core::view::Source as Pane;
use crate::ui::panels::CoreView;
use crate::ui::panels::export::short_kind;
use crate::ui::theme::THEME;
use crate::ui::widgets::{Note, StackItem, busy_line, heading, muted};

/// What the middle shows for a source's pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Middle {
    /// The library's (or a playlist's) tracks.
    Tracks,
    /// The stick: what it is, its libraries and its files.
    Stick,
}

/// A library's icon: letters for each program.
fn icon(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::RekordboxDb | SourceKind::RekordboxUsb => "RB",
        SourceKind::RekordboxXml => "XML",
        SourceKind::Serato | SourceKind::SeratoUsb => "S",
        SourceKind::Mixxx => "MX",
        SourceKind::Folder => "📁",
        SourceKind::S3 => "☁",
    }
}

impl ExternalUi {
    /// The sources' icons, after earshot's own views: the programs, other libraries,
    /// the sticks, then Manage.
    pub fn stack_items(&self, v: &CoreView) -> Vec<StackItem<Pane>> {
        let mut out = vec![];
        for (i, (kind, source)) in self.entries().into_iter().enumerate() {
            let (id, tip) = match (&source, kind.is_program()) {
                (Some(s), true) => (Pane::Program(kind), format!("{}: {}", kind.label(), s.name)),
                (None, _) => (
                    Pane::Program(kind),
                    match self.scan {
                        Scan::Done => {
                            format!("{}: not found (click to say where it is)", kind.label())
                        }
                        _ => format!("{}: not set up (click to scan for it)", kind.label()),
                    },
                ),
                (Some(s), false) => (Pane::Library(s.id), s.name.clone()),
            };
            out.push(StackItem {
                id,
                icon: Cow::Borrowed(icon(kind)),
                tip: Cow::Owned(tip),
                enabled: true,
                light: None,
                gap: i == 0,
                menu: false,
            });
        }
        for (i, d) in self.drives.iter().enumerate() {
            let busy = self.stick_busy(v, d);
            out.push(StackItem {
                id: Pane::Stick(d.id()),
                icon: Cow::Borrowed("💾"),
                tip: Cow::Owned(format!(
                    "{}: {}",
                    d.label,
                    if busy {
                        "in use, don't pull it out"
                    } else {
                        "safe to remove"
                    }
                )),
                enabled: true,
                light: Some(if busy { THEME.bad } else { THEME.ok }),
                gap: i == 0,
                menu: true,
            });
        }
        let mut manage = StackItem::new(
            Pane::Manage,
            "+",
            "Add a source: a music folder, a bucket, another library",
        );
        manage.gap = true;
        out.push(manage);
        out
    }

    /// The source a pane shows is gone (a stick pulled out, a library removed).
    pub fn pane_gone(&self, pane: Pane) -> bool {
        match pane {
            Pane::Stick(id) => !self.drives.iter().any(|d| d.id() == id),
            Pane::Library(id) => !self.listed(id),
            _ => false,
        }
    }

    /// What `view`'s middle shows for `pane`, if it's one of ours and something is
    /// picked.
    pub fn middle(&self, view: &ExtView, pane: Pane) -> Option<Middle> {
        let open_in = |s: &Source| match pane {
            Pane::Program(k) => s.kind == k,
            Pane::Library(id) => s.id == id,
            Pane::Stick(id) => self.on_a_stick(s).is_some_and(|d| d.id() == id),
            _ => false,
        };
        if let Pane::Stick(id) = pane
            && let Some(d) = self.drives.iter().find(|d| d.id() == id)
            && view.stick.open.as_ref() == Some(&d.path)
        {
            return Some(Middle::Stick);
        }
        let (open, _) = view.open.as_ref()?;
        self.source(*open)
            .is_some_and(open_in)
            .then_some(Middle::Tracks)
    }

    /// A pane: the source's name, then what it has.
    pub fn pane(
        &mut self,
        view: &mut ExtView,
        ui: &mut Ui,
        pane: Pane,
        v: &CoreView,
        out: &mut Vec<Command>,
    ) {
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| match pane {
                Pane::Program(kind) => self.program_pane(view, ui, kind, out),
                Pane::Library(id) => {
                    if let Some(s) = self.source(id).cloned() {
                        heading(ui, &s.name);
                        self.library(view, ui, &s, out);
                    }
                }
                Pane::Stick(id) => {
                    if let Some(d) = self.drives.iter().find(|d| d.id() == id).cloned() {
                        self.stick_pane(view, ui, &d, v, out);
                    }
                }
                _ => {}
            });
        self.status_box(ui, out);
    }

    fn program_pane(
        &mut self,
        view: &mut ExtView,
        ui: &mut Ui,
        kind: SourceKind,
        out: &mut Vec<Command>,
    ) {
        heading(ui, kind.label());
        let found = self.entries().into_iter().find(|(k, _)| *k == kind);
        match found {
            Some((_, Some(source))) => self.library(view, ui, &source, out),
            _ => {
                let label = kind.label();
                match self.scan {
                    Scan::NotYet => muted(
                        ui,
                        format!(
                            "earshot hasn't looked for a {label} library yet. Scan looks \
                             only in {label}'s usual place; if it's somewhere else (another \
                             drive, Wine, a container), say where."
                        ),
                    ),
                    Scan::Scanning => busy_line(ui, "", "Scanning…"),
                    Scan::Done => muted(
                        ui,
                        format!(
                            "No {label} library found in its usual place. If it's somewhere \
                             else (another drive, Wine, a container), say where."
                        ),
                    ),
                };
                ui.add_space(4.0);
                let scanning = self.scan == Scan::Scanning;
                if ui
                    .add_enabled(!scanning, egui::Button::new("Scan for library"))
                    .on_hover_text(format!("Look in {label}'s usual place, and nowhere else"))
                    .clicked()
                {
                    self.scan(out);
                }
                if ui.button("+ Add library location").clicked() {
                    out.push(ExternalCmd::SetLocation { kind }.into());
                }
                if let Some(e) = &self.find_error {
                    ui.add(Note::danger(e).small());
                }
            }
        }
    }

    /// A stick's pane: its light and Eject, then each library on it. Picking it
    /// shows the stick in the middle; playlists dropped anywhere on the pane go
    /// onto it.
    fn stick_pane(
        &mut self,
        view: &mut ExtView,
        ui: &mut Ui,
        d: &Drive,
        v: &CoreView,
        out: &mut Vec<Command>,
    ) {
        // The stick in the middle, unless one of its playlists is.
        let showing_one = view
            .open
            .as_ref()
            .and_then(|(id, _)| self.source(*id))
            .is_some_and(|s| self.on_a_stick(s).is_some_and(|x| x.path == d.path));
        if !showing_one && view.stick.open.as_ref() != Some(&d.path) {
            view.stick.open(d);
        }
        ui.horizontal(|ui| {
            self.light(ui, v, d);
            let selected = view.stick.open.as_ref() == Some(&d.path);
            if ui
                .selectable_label(selected, RichText::new(&d.label).strong().size(14.0))
                .on_hover_text("What's on it, and its files")
                .clicked()
            {
                view.stick.open(d);
                view.open = None;
            }
            self.eject_button(ui, v, d, out);
        });
        if let Some(e) = &self.stick.eject_error {
            ui.add(Note::danger(format!("Couldn't eject: {e}")).small());
        }
        ui.add_space(4.0);
        let libraries = self.stick_libraries(d);
        if libraries.is_empty() {
            self.no_library(ui, v, d);
        }
        for s in libraries {
            muted(ui, short_kind(s.kind));
            self.library(view, ui, &s, out);
            ui.add_space(6.0);
        }
        self.stick_drop(ui, ui.max_rect(), v, d);
    }

    /// Managing sources, after the music folders (drawn by the library pane):
    /// adding another library or a copy of a stick.
    pub fn manage(&mut self, ui: &mut Ui, out: &mut Vec<Command>) {
        if let Some(e) = &self.find_error {
            ui.add(Note::danger(e).small());
        }
        ui.horizontal(|ui| {
            if ui
                .button("+ Add a library…")
                .on_hover_text("A Rekordbox XML, or a folder holding a stick's library")
                .clicked()
            {
                out.push(ExternalCmd::Pick.into());
            }
            if ui
                .add_enabled(
                    self.scan != Scan::Scanning,
                    egui::Button::new("Scan for libraries"),
                )
                .on_hover_text(
                    "Look in Rekordbox's, Serato's and Mixxx's usual places, and nowhere else",
                )
                .clicked()
            {
                self.scan(out);
            }
        });
        muted(
            ui,
            "Rekordbox, Serato and Mixxx have their own icons, and so does each USB stick \
             while it's plugged in.",
        );
    }

    /// The stick is in use (red).
    pub(super) fn stick_busy(&self, v: &CoreView, d: &Drive) -> bool {
        v.uses.busy(&d.path) || self.stick.ejecting.as_ref() == Some(&d.path)
    }
}
