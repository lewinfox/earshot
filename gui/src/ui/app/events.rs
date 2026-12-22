//! Events from other threads: loads, analysis, the Store, MIDI, cover art.

use super::*;

impl EarshotApp {
    pub(super) fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(e) = self.rx.try_recv() {
            match e {
                Event::Art(id, rgba) => {
                    let s = library::ART_SIZE as usize;
                    let tex = rgba.map(|px| {
                        let img = egui::ColorImage::from_rgba_unmultiplied([s, s], &px);
                        ctx.load_texture(format!("art-{id}"), img, egui::TextureOptions::LINEAR)
                    });
                    self.panels.library.media.art.insert(id, tex);
                }
                Event::Sample { slot, result } => self.sample_loaded(slot, result),
                Event::Scanned(Ok(())) => self.panels.library.set_scanning(false),
                Event::Store(e) => self.store_event(e),
                Event::External(e) => self.external_event(e),
                Event::Bucket(e) => self.bucket_event(e),
                Event::Online(online) => self.set_online(online),
                Event::Export(e) => self.export_event(e),
                Event::Drives(d) => self.drives_changed(d),
                Event::MidiDevices(found) => self.midi_devices_changed(found),
                Event::Duplicates(Ok(groups)) => self.panels.library.set_duplicates(groups),
                Event::Duplicates(Err(e)) => eprintln!("finding duplicates: {e}"),
                Event::Stale { queued, result } => {
                    self.stale = match result {
                        Ok(n) if queued => Stale::Queued(n),
                        Ok(n) => Stale::Count(n),
                        Err(e) => Stale::Failed(e),
                    };
                }
                Event::Scanned(Err(e)) => {
                    self.panels.library.set_scanning(false);
                    eprintln!("scan: {e}");
                }
                Event::Loaded {
                    deck,
                    ticket,
                    result,
                } => {
                    // Stop showing the pending track (on failure the deck shows what
                    // it had). An older request's result changes nothing: the player
                    // didn't take it either.
                    if deck == self.prefs.target() {
                        self.tempo_lock_loaded(ticket, result.is_ok());
                    }
                    if self.panels.decks[deck.index()].finish_load(ticket) {
                        match result {
                            Ok(()) => {
                                self.history.loaded(deck.index());
                                self.refresh_cues(deck);
                            }
                            Err(e) => eprintln!("load to deck {}: {e}", deck.index() + 1),
                        }
                    }
                }
                Event::Analysis(ev) => {
                    let a = &mut self.analysis;
                    match &ev.state {
                        Some(AnalysisState::Queued | AnalysisState::Running { .. }) => {
                            a.busy.insert(ev.track_id);
                        }
                        _ => {
                            a.busy.remove(&ev.track_id);
                        }
                    }
                    match &ev.state {
                        Some(AnalysisState::Running { progress, .. }) => {
                            a.running.insert(ev.track_id, *progress);
                        }
                        _ => {
                            a.running.remove(&ev.track_id);
                        }
                    }
                    let title = self
                        .index
                        .get(ev.track_id)
                        .map(|t| t.title.clone())
                        .unwrap_or_default();
                    // Jobs: one for each track being analysed, one for those waiting.
                    match &ev.state {
                        Some(AnalysisState::Running { progress, .. }) => {
                            let job = self
                                .analysis_jobs
                                .entry(ev.track_id)
                                .or_insert_with(|| self.jobs.start(format!("Analysing {title}")));
                            job.progress((progress.clamp(0.0, 1.0) * 100.0) as u64, 100);
                        }
                        _ => {
                            self.analysis_jobs.remove(&ev.track_id);
                        }
                    }
                    let waiting = a.busy.len().saturating_sub(a.running.len());
                    if waiting == 0 {
                        self.analysis_queue = None;
                    } else {
                        let q = self
                            .analysis_queue
                            .get_or_insert_with(|| self.jobs.summary("Analysis"));
                        q.say(format!(
                            "{waiting} track{} waiting",
                            if waiting == 1 { "" } else { "s" }
                        ));
                        q.stands_for(waiting as u64);
                    }
                    if let Some(AnalysisState::Failed(e)) = &ev.state {
                        a.failed += 1;
                        a.last_error = format!("{title}: {e}");
                        if a.worker_problem.is_none() {
                            a.worker_problem = self.lib.analyser.worker_problem();
                        }
                    }
                    // The results themselves (BPM, grid, thumbnail) come from the
                    // Store as `TracksChanged` and `Previews`.
                    self.index.set_analysis(ev.track_id, ev.state);
                }
                Event::Command(cmd) => self.dispatch(cmd),
                Event::TempoLock(e) => self.tempo_lock_event(e),
                Event::Stems(e) => self.panels.stems.on_event(e),
                Event::Trim(e) => self.trim_event(e),
                Event::Midi(m) => {
                    if let (Some(c), Some(v)) = (m.did, m.pressed) {
                        crate::ui::panels::deck::flash::pressed(&self.ctx, c, v);
                    }
                    if let Some(r) = &self.panels.debug.recorder {
                        r.note_midi(false, &m.bytes);
                    }
                    self.panels.controller.on_midi(m)
                }
            }
        }
    }

    pub(super) fn store_event(&mut self, e: StoreEvent) {
        match e {
            StoreEvent::Sources(list) => {
                // The music folders, for the Explorer tree and where new files go.
                self.panels.library.set_folders(
                    list.iter()
                        .filter(|s| s.enabled && s.kind.is_folder())
                        .filter_map(|s| s.location.as_ref())
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect(),
                );
                self.panels.library.set_sources(&list);
                self.panels.library.set_bucket_names(
                    list.iter()
                        .filter(|s| s.enabled)
                        .filter_map(|s| Some((s.bucket_url()?, s.name.clone())))
                        .collect(),
                );
                self.buckets.set_sources(&list);
                self.sources = list;
            }
            StoreEvent::Library(tracks) => {
                self.index.replace(tracks);
                self.sync_offline();
                self.refresh_previews(None);
                // Tracks came or went: the duplicates may have changed.
                if self.panels.library.shows_duplicates() {
                    self.dispatch(LibraryCmd::FindDuplicates.into());
                }
            }
            StoreEvent::NewTracks(ids) => {
                if self.settings.quick_analyse_new {
                    self.work.analyse(ids, false);
                }
            }
            StoreEvent::TracksChanged(tracks) => {
                // What's shown goes into the files' tags (BPM and key).
                self.work.tags(tracks.iter().map(|t| t.id).collect());
                self.index.patch(tracks)
            }
            StoreEvent::Previews(p) => {
                for (id, bytes) in p {
                    self.panels.library.media.set_preview(id, bytes);
                }
            }
            StoreEvent::Collections(list) => {
                self.collections.set(list);
                self.sync_offline();
                let collections = &self.collections;
                if let Some((which, id)) = self
                    .pending_rename
                    .take_if(|(_, id)| collections.get(*id).is_some())
                {
                    self.panels
                        .library
                        .view_mut(which)
                        .collections
                        .start_rename(collections.get(id).unwrap());
                }
            }
            StoreEvent::Cues { track, cues } => {
                // Only for a track still on a player.
                if self.loaded_tracks().contains(&track) {
                    self.cues.insert(track, Arc::new(cues));
                }
            }
            StoreEvent::FlowLoaded(flow, camera) => self.load_flow(flow, camera),
            // Tracks in a bucket turned out to be on this computer too: they're
            // played from there, so the bucket's downloaded copies go at once.
            StoreEvent::Redundant(urls) => self.buckets.remove_downloads(urls),
            StoreEvent::Merged { from, into } => self.tracks_merged(from, into),
            StoreEvent::Unsent { all, written } => self.unsent_changed(all, written),
            StoreEvent::Deleted(ids) => {
                if self.flow().flow.is_some_and(|id| ids.contains(&id)) {
                    self.flow().load(None, None);
                }
                for v in self.panels.library.views_mut() {
                    if matches!(v.browser.scope(), Scope::Collection(id) if ids.contains(id)) {
                        v.browser.set_scope(Scope::All);
                    }
                }
            }
            StoreEvent::Sessions(s) => self.panels.library.set_sessions(s),
            StoreEvent::MetaSources(m) => self.modals.meta_sources(m),
            StoreEvent::Edited(e) => self.edits.record(e),
            StoreEvent::Error(e) => eprintln!("library: {e}"),
        }
    }

    /// A player has a new track: ask for its hot cue labels and memory cues (they
    /// arrive as `StoreEvent::Cues`), and forget those of tracks no longer loaded.
    pub(super) fn refresh_cues(&mut self, deck: DeckId) {
        let loaded = self.loaded_tracks();
        self.cues.retain(|id, _| loaded.contains(id));
        let track = self.player.lock().unwrap().session(deck).track_id;
        if let Some(id) = track {
            self.lib.store.request_cues(id, store_sink(&self.sink));
        }
    }

    /// The tracks on the players now.
    pub(super) fn loaded_tracks(&self) -> Vec<i64> {
        let inner = self.player.lock().unwrap();
        inner.decks.iter().filter_map(|s| s.track_id).collect()
    }

    /// Load waveform thumbnails (on a reader thread; they arrive as an event).
    pub(super) fn refresh_previews(&mut self, ids: Option<Vec<i64>>) {
        self.lib.store.request_previews(ids, store_sink(&self.sink));
    }
}
