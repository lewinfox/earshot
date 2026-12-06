//! Commands for the library, its collections and the Flow canvas, and loading
//! tracks onto the players.

use super::*;
use crate::core::collections::Rearranged;
use crate::core::edit::EditCmd;
use crate::core::external::ExternalCmd;
use crate::core::outside::is_outside;
use crate::core::sources::NewSource;
use crate::core::store::FlowCamera;
use crate::core::view::Source;

impl EarshotApp {
    pub(super) fn library_cmd(&mut self, c: LibraryCmd) {
        match c {
            LibraryCmd::Load(track) => {
                self.load(None, track);
            }
            LibraryCmd::Analyse {
                tracks,
                dynamic,
                asked,
            } => self.analyse(tracks, dynamic, asked),
            LibraryCmd::AskRemove(tracks) => self.ask_remove(tracks),
            LibraryCmd::RemoveAndDelete(tracks) => self.remove_and_delete(tracks),
            LibraryCmd::FilesDeleted { files, failed } => self.files_deleted(files, failed),
            LibraryCmd::QuickAnalyse(tracks) => self.work.analyse(tracks, true),
            LibraryCmd::PickRoots => {
                // The picker blocks, so on its own thread; what's picked comes back as
                // a command.
                let sink = self.sink.clone();
                std::thread::spawn(move || {
                    if let Some(dirs) = rfd::FileDialog::new()
                        .set_title("Add music folders to the library")
                        .pick_folders()
                    {
                        sink(Event::Command(LibraryCmd::AddRoots(dirs).into()));
                    }
                });
            }
            LibraryCmd::AddRoots(folders) => {
                for f in folders {
                    self.lib
                        .store
                        .send(StoreCmd::AddSource(NewSource::folder(f)));
                }
                self.rescan();
            }
            LibraryCmd::RemoveRoot(path) => {
                let folder = self.sources.iter().find(|s| {
                    s.kind.is_folder() && s.location.as_deref() == Some(std::path::Path::new(&path))
                });
                if let Some(s) = folder {
                    self.lib.store.send(StoreCmd::RemoveSource(s.id));
                }
            }
            LibraryCmd::RemoveSource(id) => {
                self.lib.store.send(StoreCmd::RemoveSource(id));
                self.bucket_removed(id);
            }
            LibraryCmd::Rescan => {
                self.rescan();
                self.scan_buckets(false);
            }
            LibraryCmd::Reveal(track) => {
                let Some(t) = self.index.get(track) else {
                    return;
                };
                // A bucket's track: its downloaded copy, if it has one.
                let at = earshot_engine::media::Location::from_bytes(t.path.clone().into_bytes());
                let shown = match at.here() {
                    Some(file) => library::reveal(&file),
                    None => Err("it's in a bucket, and hasn't been downloaded".into()),
                };
                if let Err(e) = shown {
                    let text = format!("Couldn't show the file: {e}");
                    self.notify(crate::core::notice::Level::Warning, text);
                }
            }
            LibraryCmd::ListSessions => self.lib.store.send(StoreCmd::ListSessions),
            LibraryCmd::FindDuplicates => {
                let (reader, sink) = (self.lib.store.reader.clone(), self.sink.clone());
                crate::core::background::spawn("earshot-library", move || {
                    sink(Event::Duplicates(
                        reader.duplicates().map_err(|e| e.to_string()),
                    ));
                });
            }
        }
    }

    /// The collection tree's and track menus' actions become Store commands; the
    /// new list comes back as an event.
    pub(super) fn collection_cmd(&mut self, c: CollectionCmd) {
        self.collection_cmd_in(c, Which::Main);
    }

    /// [`Self::collection_cmd`], where something new is shown and named in browser
    /// `which`.
    pub(super) fn collection_cmd_in(&mut self, c: CollectionCmd, which: Which) {
        // Another library's tracks join earshot's first.
        if let CollectionCmd::AddTracks { tracks, .. }
        | CollectionCmd::Insert { tracks, .. }
        | CollectionCmd::SavePlaylist { tracks, .. } = &c
            && tracks.iter().any(|&t| is_outside(t))
        {
            let tracks = tracks.clone();
            return self.external_cmd(ExternalCmd::ImportThen {
                tracks,
                then: Box::new(c.into()),
            });
        }
        if let CollectionCmd::KeepOffline { id, on } = c {
            return self
                .bucket_cmd(crate::core::bucket::BucketCmd::KeepOffline { collection: id, on });
        }
        // A playlist can have a track more than once, but not by accident.
        let c = match c {
            CollectionCmd::AddTracks { to, tracks } if self.is_playlist(to) => {
                return self.ask_repeats(to, tracks, None);
            }
            CollectionCmd::Insert {
                playlist,
                tracks,
                at,
            } => return self.ask_repeats(playlist, tracks, Some(at)),
            c => c,
        };
        let store = self.lib.store.clone();
        let lib = &mut self.panels.library;
        let flow = &mut self.panels.flow;
        match c {
            CollectionCmd::KeepOffline { .. } => unreachable!("run above"),
            CollectionCmd::Open(id) => {
                if let Some(kind) = self.collections.get(id).map(|c| c.kind) {
                    // A Flow goes on the canvas. Beside it (the Flow tab), the track
                    // list stays as it was; elsewhere it lists the Flow's tracks.
                    if kind == CollectionKind::Flow {
                        store.send(StoreCmd::LoadFlow(id));
                    }
                    if kind != CollectionKind::Flow || !self.prefs.flow_tab() {
                        lib.main.browser.set_scope(Scope::Collection(id));
                    }
                }
            }
            CollectionCmd::Show(id) => {
                if self.collections.get(id).is_some() {
                    lib.main.browser.set_scope(Scope::Collection(id));
                    // Picked in the tree: the browse knob is there.
                    lib.level = crate::ui::panels::library::Level::Tree;
                    lib.tree_cursor = Some(crate::ui::panels::library::TreeKey::Collection(id));
                }
            }
            CollectionCmd::Create {
                kind: CollectionKind::Folder,
                parent,
                ..
            } => {
                // In its parent's section; at the top level, Playlists'.
                let section = parent
                    .and_then(|p| self.collections.get(p))
                    .map_or(Section::Playlists, |p| p.section);
                self.collection_cmd_in(CollectionCmd::CreateFolder { section, parent }, which);
            }
            CollectionCmd::CreateFolder { section, parent } => {
                let id = store.new_collection_id();
                store.send(StoreCmd::Edit(EditCmd::Create {
                    id,
                    parent,
                    kind: CollectionKind::Folder,
                    section: Some(section),
                    name: CollectionKind::Folder.untitled().to_string(),
                    query: None,
                    tracks: vec![],
                }));
                self.pending_rename = Some((which, id));
            }
            CollectionCmd::Create {
                kind,
                parent,
                tracks,
                query,
            } => {
                let id = store.new_collection_id();
                let name = kind.untitled().to_string();
                let flow = kind == CollectionKind::Flow;
                // One undo step, with its tracks. A Flow's go on the canvas instead
                // (as starting cards), which holds it from now on, or its first save
                // would drop them.
                store.send(StoreCmd::Edit(EditCmd::Create {
                    id,
                    parent,
                    kind,
                    section: None,
                    name: name.clone(),
                    query,
                    tracks: if flow { vec![] } else { tracks.clone() },
                }));
                if flow {
                    self.load_flow(Some((id, name, Default::default())), None);
                    self.panels.flow.add_tracks(&tracks);
                    self.show_flow_tab();
                } else {
                    // Shown where it lives (the Playlists or Crates tab), picked in
                    // its tree, its name ready to type over (`pending_rename`).
                    self.library_on_screen();
                    let lib = &mut self.panels.library;
                    lib.view_mut(which).browser.set_scope(Scope::Collection(id));
                    let tab = match kind.section() {
                        Some(Section::Crates) => Some(Source::Crates),
                        _ => Some(Source::Playlists),
                    };
                    match which {
                        Which::Main => {
                            self.prefs.layout_mut().source = tab;
                            lib.level = crate::ui::panels::library::Level::Tree;
                            lib.tree_cursor =
                                Some(crate::ui::panels::library::TreeKey::Collection(id));
                        }
                        Which::Browse => {
                            self.prefs.layout_mut().browse_source = tab;
                            lib.focus(which.pane());
                        }
                    }
                }
                self.pending_rename = Some((which, id));
            }
            // As the playlist's whole new order, so it's one undo step.
            CollectionCmd::MoveEntries { playlist, from, to } => {
                if let Some(c) = self.collections.get(playlist) {
                    let how = Rearranged::moved(&c.tracks, &from, to);
                    self.rearrange(playlist, how);
                }
            }
            CollectionCmd::RemoveEntries { playlist, at } => {
                if let Some(c) = self.collections.get(playlist) {
                    let how = Rearranged::removed(&c.tracks, &at);
                    self.rearrange(playlist, how);
                }
            }
            CollectionCmd::Insert { .. } => unreachable!("run above"),
            CollectionCmd::Rename(id, name) => {
                if flow.flow == Some(id) {
                    flow.name = name.clone();
                }
                store.send(StoreCmd::Edit(EditCmd::Rename {
                    collection: id,
                    name,
                }));
            }
            CollectionCmd::Move(id, parent) => store.send(StoreCmd::Edit(EditCmd::Move {
                collection: id,
                parent,
            })),
            CollectionCmd::Duplicate(from) => {
                let to = store.new_collection_id();
                store.send(StoreCmd::Edit(EditCmd::Duplicate { from, to }));
                self.pending_rename = Some((which, to));
            }
            // The open Flow may go with it: see `StoreEvent::Deleted`.
            CollectionCmd::Delete(id) => store.send(StoreCmd::Edit(EditCmd::Delete(id))),
            CollectionCmd::AddTracks { to, tracks } => {
                if flow.flow == Some(to) {
                    // The canvas has it: add there, or its next save would undo this.
                    flow.add_tracks(&tracks);
                } else {
                    store.send(StoreCmd::Edit(EditCmd::AddTracks { to, tracks }));
                }
            }
            CollectionCmd::RemoveTracks { from, tracks } => {
                store.send(StoreCmd::Edit(EditCmd::RemoveTracks { from, tracks }))
            }
            CollectionCmd::SetQuery(id, query) => store.send(StoreCmd::SetQuery { id, query }),
            CollectionCmd::SavePlaylist { name, tracks } => {
                store.send(StoreCmd::Edit(EditCmd::Create {
                    id: store.new_collection_id(),
                    parent: None,
                    kind: CollectionKind::Playlist,
                    section: None,
                    name,
                    query: None,
                    tracks,
                }))
            }
        }
    }

    pub(super) fn flow_cmd(&mut self, c: FlowCmd) {
        if let FlowCmd::AddTracks(tracks) | FlowCmd::AddAt { tracks, .. } = &c
            && tracks.iter().any(|&t| is_outside(t))
        {
            let tracks = tracks.clone();
            return self.external_cmd(ExternalCmd::ImportThen {
                tracks,
                then: Box::new(c.into()),
            });
        }
        match c {
            FlowCmd::AddTracks(tracks) => self.flow().add_tracks(&tracks),
            FlowCmd::AddAt { tracks, x, y } => self.flow().add_at(&tracks, egui::pos2(x, y)),
            FlowCmd::BakePath { flow, nodes, name } => {
                // The Store bakes from what it has: save the canvas first.
                self.save_flow();
                let playlist = self.lib.store.new_collection_id();
                self.lib.store.send(StoreCmd::ExportPath {
                    flow,
                    nodes,
                    playlist,
                    name,
                });
                self.pending_rename = Some((Which::Main, playlist));
            }
        }
    }

    pub(super) fn flow(&mut self) -> &mut FlowUi {
        &mut self.panels.flow
    }

    /// Bring the library on screen, to show something in it: its tab, in a mode
    /// that has one; Perform's, from one that has none.
    pub(super) fn library_on_screen(&mut self) {
        match self.prefs.mode {
            // The Flow tab's other tabs (suggestions, Camelot) take the library's place.
            Mode::Prepare if self.prefs.flow_tab() => {
                self.prefs.prepare.aside = None;
                if self.panels.library.focused_pane == Pane::Suggest {
                    self.panels.library.focus(Pane::Library);
                }
            }
            Mode::Perform | Mode::Prepare => {}
            Mode::Controller => {
                self.panels.controller.tab = crate::ui::panels::controller::ControllerTab::Library;
            }
            Mode::FxLab => self.panels.fx_lab.tab = crate::ui::panels::fx_lab::LabTab::Library,
            Mode::Debug => {
                self.set_mode(Mode::Perform);
            }
        }
    }

    /// Prepare's Flow tab.
    pub(super) fn show_flow_tab(&mut self) {
        self.set_mode(Mode::Prepare);
        self.prefs.prepare.tool = Tool::Flow;
    }

    /// Ask for the collections and the Flow that was open last time.
    pub(super) fn restore_flow(&mut self) {
        self.lib.store.send(StoreCmd::ListCollections);
        if let Some(id) = self.settings.flow_open {
            self.lib.store.send(StoreCmd::LoadFlow(id));
        }
    }

    /// Put a Flow on the canvas (`None`: an empty one), looking where it was looking
    /// last (`camera`, saved with the Flow). Where the canvas was looking before is
    /// saved first.
    pub(super) fn load_flow(
        &mut self,
        flow: Option<(CollectionId, String, FlowGraph)>,
        camera: Option<FlowCamera>,
    ) {
        self.save_flow_view_now();
        self.flow().load(flow, camera);
    }

    /// Save which Flow is open, and where the canvas looks once it has held still.
    pub(super) fn save_flow_view(&mut self, ctx: &egui::Context) {
        let open = self.panels.flow.flow;
        if open != self.settings.flow_open {
            self.lib
                .store
                .send(settings::save(settings::FLOW_OPEN, &open));
            self.settings.flow_open = open;
        }
        let Some(id) = open else {
            return;
        };
        let (busy, now) = ctx.input(|i| (i.pointer.any_down(), i.time));
        if let Some(camera) = self.panels.flow.camera_to_save(busy, now) {
            self.lib.store.send(StoreCmd::SaveFlowCamera { id, camera });
        } else if let Some(wait) = self.panels.flow.camera_wait(now) {
            // No frames come while nothing moves: wake up to save it.
            ctx.request_repaint_after(wait);
        }
    }

    /// Save where the canvas looks now, held still or not.
    fn save_flow_view_now(&mut self) {
        if let Some(id) = self.panels.flow.flow
            && let Some(camera) = self.panels.flow.unsaved_camera()
        {
            self.lib.store.send(StoreCmd::SaveFlowCamera { id, camera });
        }
    }

    /// Save the canvas if it changed, making a new Flow for the first card.
    /// Each save is one undo step: the canvas only has a change once a gesture ends.
    pub(super) fn save_flow(&mut self) {
        let Some((before, graph)) = self.flow().take_change() else {
            return;
        };
        let store = self.lib.store.clone();
        let flow = &mut self.panels.flow;
        let id = match flow.flow {
            Some(id) => id,
            None if graph.is_empty() => return,
            None => {
                let id = store.new_collection_id();
                let name = CollectionKind::Flow.untitled().to_string();
                store.send(StoreCmd::Create {
                    id,
                    parent: None,
                    kind: CollectionKind::Flow,
                    name: name.clone(),
                    query: None,
                });
                flow.name = name;
                flow.flow = Some(id);
                id
            }
        };
        self.edits.record(edit::flow_edit(id, &before, &graph));
        store.send(StoreCmd::SaveFlow { id, graph });
    }

    pub(super) fn rescan(&mut self) {
        self.panels.library.set_scanning(true);
        let (store, sink, work) = (self.lib.store.clone(), self.sink.clone(), self.work.clone());
        let job = self.jobs.start("Scanning the music folders");
        crate::core::background::spawn("earshot-library", move || {
            let result = library::scan_library(&store);
            drop(job);
            sink(Event::Scanned(result));
            work.hash();
        });
    }

    /// The load's ticket, as its [`Event::Loaded`] will carry; `None` if it was
    /// refused (the deck is playing, and the setting doesn't allow that).
    pub(super) fn load(&mut self, deck: Option<DeckId>, track_id: i64) -> Option<u64> {
        // Double-click: in Prepare, the target deck; else the first deck that isn't
        // playing.
        let decks = &self.panels.decks;
        let deck = deck.unwrap_or_else(|| match self.prefs.mode {
            Mode::Prepare => self.prefs.target(),
            Mode::Perform | Mode::Controller | Mode::Debug | Mode::FxLab => {
                DeckId::first(self.prefs.decks().len())
                    .find(|d| !decks[d.index()].playing())
                    .unwrap_or(DeckId::new(0).expect("deck 1"))
            }
        });
        if self.refuse_load(deck) {
            return None;
        }
        let lib = &self.panels.library;
        self.loaded_from[deck.index()] = lib
            .here(
                self.prefs.layout().source,
                self.prefs.layout().browse_source,
                &self.panels.flow,
            )
            .map(|f| (track_id, f));
        // Show the track's details at once; the audio follows when it has decoded.
        // Only the newest request lands: an older one still decoding is dropped.
        let ticket = player::request_load(&self.player, deck);
        self.panels.decks[deck.index()].start_load(PendingLoad::new(
            ticket,
            track_id,
            self.index.get(track_id),
        ));
        let (player, lib, sink) = (self.player.clone(), self.lib.clone(), self.sink.clone());
        crate::core::background::spawn("earshot-library", move || {
            // A panic still finishes the load (as a failure), so the player doesn't sit
            // on "loading" ignoring its controls.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                player::load_track(&player, &lib, deck, track_id, ticket)
            }))
            .unwrap_or_else(|_| Err("the load crashed (see the panic above)".into()));
            sink(Event::Loaded {
                deck,
                ticket,
                result,
            });
        });
        Some(ticket)
    }

    /// The deck is playing and the setting doesn't allow loading onto it: say so.
    fn refuse_load(&mut self, deck: DeckId) -> bool {
        if !self.panels.decks[deck.index()].playing() || self.settings.load_while_playing {
            return false;
        }
        self.notify(
            crate::core::notice::Level::Warning,
            format!(
                "Deck {} is playing: stop it first to load a track (or allow loading onto a \
                 playing deck in Settings › Decks)",
                crate::core::bus::deck_letter(deck)
            ),
        );
        true
    }

    /// Instant doubles: the track on the deck beside `to` (1 and 2, 3 and 4) goes on
    /// `to` too, at the same place, playing in step with it.
    pub(super) fn instant_double(&mut self, to: DeckId) {
        let Some(from) = DeckId::new(to.index() ^ 1) else {
            return;
        };
        if self.refuse_load(to) {
            return;
        }
        match player::instant_double(&self.player, from, to) {
            Ok(ticket) => {
                self.loaded_from[to.index()] = self.loaded_from[from.index()].clone();
                let track_id = self.player.lock().unwrap().session(to).track_id;
                if let Some(id) = track_id {
                    self.panels.decks[to.index()].start_load(PendingLoad::new(
                        ticket,
                        id,
                        self.index.get(id),
                    ));
                }
                // As any load finishes: the cues, and Prepare's tempo lock.
                (self.sink)(Event::Loaded {
                    deck: to,
                    ticket,
                    result: Ok(()),
                });
            }
            Err(e) => self.notify(
                crate::core::notice::Level::Warning,
                format!("Instant doubles: {e}"),
            ),
        }
    }

    pub(super) fn analyse(&self, ids: Vec<i64>, dynamic: bool, asked: bool) {
        let mode = if dynamic {
            AnalysisMode::Dynamic
        } else {
            AnalysisMode::Static
        };
        for &id in &ids {
            self.lib.analyser.queue(id, None, asked, true, mode);
        }
        // The detailed analysis has to wait: a quick grid for those with none,
        // meanwhile.
        if self.hud.low_resource {
            self.work.analyse(ids, false);
        }
    }
}
