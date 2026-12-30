//! Putting tracks in a playlist that has some of them already: it asks first, as
//! rekordbox does. A playlist may well have a track twice (it's a list of entries, not
//! a set of tracks), but that should be on purpose.

use super::*;
use crate::core::collections::{CollectionId, Rearranged, split_repeats};
use crate::core::edit::EditCmd;
use crate::core::track::TrackId;

/// The dialog's button that adds everything, repeats and all.
pub const ADD_AGAIN: &str = "Add anyway";
/// The dialog's button that leaves the repeats out.
pub const ONLY_NEW: &str = "Add only the new ones";

/// How many of the tracks the dialog names.
const NAMED: usize = 6;

/// Tracks waiting to be added to a playlist.
pub(super) struct Adding {
    playlist: CollectionId,
    tracks: Vec<TrackId>,
    /// Before this position (`None`: at the end).
    at: Option<usize>,
}

impl EarshotApp {
    pub(super) fn is_playlist(&self, id: CollectionId) -> bool {
        (self.collections.get(id)).is_some_and(|c| c.kind == CollectionKind::Playlist)
    }

    /// Put the tracks in the playlist, asking first if it has any of them already.
    pub(super) fn ask_repeats(
        &mut self,
        playlist: CollectionId,
        tracks: Vec<TrackId>,
        at: Option<usize>,
    ) {
        let Some(c) = self.collections.get(playlist) else {
            return;
        };
        let (_, repeats) = split_repeats(&c.tracks, &tracks);
        let adding = Adding {
            playlist,
            tracks,
            at,
        };
        if repeats.is_empty() {
            self.add_entries(adding);
        } else {
            self.asking_repeats = Some(adding);
        }
    }

    fn add_entries(&mut self, a: Adding) {
        let Some(c) = self.collections.get(a.playlist) else {
            return;
        };
        match a.at {
            Some(at) => {
                let how = Rearranged::inserted(&c.tracks, &a.tracks, at);
                self.rearrange(a.playlist, how);
            }
            None => self.lib.store.send(StoreCmd::Edit(EditCmd::AddTracks {
                to: a.playlist,
                tracks: a.tracks,
            })),
        }
    }

    /// Change a playlist's entries, as one undo step; its lists keep the same entries
    /// selected.
    pub(super) fn rearrange(&mut self, playlist: CollectionId, how: Rearranged) {
        if (self.collections.get(playlist)).is_none_or(|c| c.tracks == how.tracks) {
            return;
        }
        self.panels.library.rearranged(playlist, &how);
        self.lib.store.send(StoreCmd::Edit(EditCmd::SetTracks {
            collection: playlist,
            tracks: how.tracks,
        }));
    }

    /// The dialog [`Self::ask_repeats`] opens.
    pub(super) fn repeats_dialog(&mut self, ctx: &egui::Context) {
        let Some(a) = &self.asking_repeats else {
            return;
        };
        let Some(c) = self.collections.get(a.playlist) else {
            self.asking_repeats = None; // deleted meanwhile
            return;
        };
        let (new, repeats) = split_repeats(&c.tracks, &a.tracks);
        enum Choice {
            All,
            New,
            Cancel,
        }
        let mut choice = None;
        let r = egui::Modal::new(egui::Id::new("playlist-repeats")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading(match (repeats.len(), a.tracks.len()) {
                (_, 1) => format!("Already in \"{}\". Add it again?", c.name),
                (n, all) if n == all => {
                    format!("All {n} are already in \"{}\". Add them again?", c.name)
                }
                (n, all) => format!(
                    "{n} of these {all} would be in \"{}\" more than once. Add them all?",
                    c.name
                ),
            });
            for t in repeats.iter().take(NAMED) {
                if let Some(t) = self.index.get(*t) {
                    let name = match t.artist.as_str() {
                        "" => t.title.clone(),
                        artist => format!("{artist} – {}", t.title),
                    };
                    ui.add(egui::Label::new(name).truncate());
                }
            }
            if repeats.len() > NAMED {
                ui.label(format!("and {} more", repeats.len() - NAMED));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(ADD_AGAIN).clicked() {
                    choice = Some(Choice::All);
                }
                if !new.is_empty() && ui.button(ONLY_NEW).clicked() {
                    choice = Some(Choice::New);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            })
        });
        if r.should_close() {
            choice = Some(Choice::Cancel);
        }
        let Some(choice) = choice else { return };
        let mut adding = self.asking_repeats.take().expect("open");
        match choice {
            Choice::All => {}
            Choice::New => adding.tracks = new,
            Choice::Cancel => return,
        }
        self.add_entries(adding);
    }
}
