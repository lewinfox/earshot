//! Removing tracks from the library: a track menu's Remove asks first, and offers to
//! delete the files too, wherever they are (`core::delete`): a file on this computer
//! goes to the bin, a bucket's object is deleted from the bucket.

use super::*;
use crate::core::bucket;
use crate::core::edit::EditCmd;
use crate::core::settings::OnRemove;
use crate::core::track::TrackId;
use crate::ui::widgets::Button;

/// The dialog's button that only takes the tracks out of the library.
pub const REMOVE: &str = "Remove from the library";
/// The dialog's button that deletes the files too.
pub const DELETE: &str = "Remove and delete the files";
/// The dialog's tick box that makes the button pressed the answer from then on.
pub const REMEMBER: &str = "Don't ask again";

/// What deleting the files of some tracks would touch.
#[derive(Default)]
struct Files {
    /// Files on this computer.
    here: usize,
    /// Objects in buckets earshot may change.
    buckets: usize,
    /// Objects in buckets it may not: they'd stay.
    kept: usize,
}

impl EarshotApp {
    /// A track menu's Remove from the library: ask, and offer to delete the files.
    /// Unless the user said not to ask again (`Settings::on_remove`): then what
    /// they chose is done.
    pub(super) fn ask_remove(&mut self, tracks: Vec<TrackId>) {
        if tracks.is_empty() {
            return;
        }
        match self.settings.on_remove {
            OnRemove::Ask => self.asking_remove = Some((tracks, false)),
            OnRemove::Keep => self.dispatch(EditCmd::RemoveFromLibrary(tracks).into()),
            OnRemove::Delete => self.dispatch(LibraryCmd::RemoveAndDelete(tracks).into()),
        }
    }

    fn files_of(&self, tracks: &[TrackId]) -> Files {
        let mut f = Files::default();
        for t in tracks.iter().filter_map(|&id| self.index.get(id)) {
            if !bucket::in_bucket(&t.path) {
                f.here += 1;
            }
            if let Some(url) = &t.remote {
                let writable = bucket::sync::writable(url);
                *(if writable {
                    &mut f.buckets
                } else {
                    &mut f.kept
                }) += 1;
            }
        }
        f
    }

    /// The dialog [`Self::ask_remove`] opens.
    pub(super) fn remove_dialog(&mut self, ctx: &egui::Context) {
        let Some((tracks, remember)) = &self.asking_remove else {
            return;
        };
        let mut remember = *remember;
        let n = tracks.len();
        let files = self.files_of(tracks);
        let s = |n: usize| if n == 1 { "" } else { "s" };
        enum Choice {
            Remove,
            Delete,
            Cancel,
        }
        let mut choice = None;
        let r = egui::Modal::new(egui::Id::new("remove-tracks")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading(match n {
                1 => "Remove this track from the library?".to_string(),
                n => format!("Remove {n} tracks from the library?"),
            });
            ui.label(
                "Removed, a track leaves every list and a rescan doesn't add it back. \
                 Undo puts it back.",
            );
            ui.add_space(6.0);
            ui.label(egui::RichText::new("Delete the files too?").strong());
            if files.here > 0 {
                ui.label(format!(
                    "{} file{} on this computer: moved to the bin.",
                    files.here,
                    s(files.here)
                ));
            }
            if files.buckets > 0 {
                ui.label(format!(
                    "{} track{} in a bucket: deleted from the bucket, for good (and \
                     the downloaded copy).",
                    files.buckets,
                    s(files.buckets)
                ));
            }
            if files.kept > 0 {
                ui.label(format!(
                    "{} track{} in a bucket earshot isn't allowed to change: left there.",
                    files.kept,
                    s(files.kept)
                ));
            }
            ui.add_space(6.0);
            ui.checkbox(&mut remember, REMEMBER).on_hover_text(
                "Do what you choose now every time. Menu → Settings… → Analysis \
                 changes it back.",
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(REMOVE).clicked() {
                    choice = Some(Choice::Remove);
                }
                if ui
                    .add_enabled(files.here + files.buckets > 0, Button::warning(DELETE))
                    .clicked()
                {
                    choice = Some(Choice::Delete);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            })
        });
        if r.should_close() {
            choice = Some(Choice::Cancel);
        }
        let Some(choice) = choice else {
            if let Some(open) = &mut self.asking_remove {
                open.1 = remember;
            }
            return;
        };
        let (tracks, _) = self.asking_remove.take().expect("open");
        let (cmd, from_now): (Command, _) = match choice {
            Choice::Remove => (EditCmd::RemoveFromLibrary(tracks).into(), OnRemove::Keep),
            Choice::Delete => (LibraryCmd::RemoveAndDelete(tracks).into(), OnRemove::Delete),
            Choice::Cancel => return,
        };
        if remember {
            self.dispatch(AppCmd::OnRemove(from_now).into());
        }
        self.dispatch(cmd);
    }

    /// Remove the tracks from the library and delete their files, in the
    /// background: answered with [`LibraryCmd::FilesDeleted`].
    pub(super) fn remove_and_delete(&mut self, tracks: Vec<TrackId>) {
        self.dispatch(EditCmd::RemoveFromLibrary(tracks.clone()).into());
        let (store, sink) = (self.lib.store.clone(), self.sink.clone());
        crate::core::background::spawn("earshot-delete-files", move || {
            let done = crate::core::delete::delete_files(&store, &tracks);
            sink(Event::Command(
                LibraryCmd::FilesDeleted {
                    files: done.files,
                    failed: done.failed,
                }
                .into(),
            ));
        });
    }

    /// The files of removed tracks were deleted, or some couldn't be.
    pub(super) fn files_deleted(&mut self, files: usize, failed: Vec<String>) {
        self.refresh_downloads();
        let s = if files == 1 { "" } else { "s" };
        match failed.as_slice() {
            [] => self.notify(notice::Level::Info, format!("Deleted {files} file{s}.")),
            [first, rest @ ..] => {
                let more = match rest.len() {
                    0 => String::new(),
                    n => format!(" (and {n} more)"),
                };
                self.notify(
                    notice::Level::Warning,
                    format!("Deleted {files} file{s}. Couldn't delete {first}{more}."),
                );
            }
        }
    }
}
