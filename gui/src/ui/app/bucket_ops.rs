//! Bucket sources (`core::bucket`): adding and changing them, reading them through,
//! downloading their tracks, and keeping collections' tracks downloaded.

use std::collections::HashSet;

use earshot_engine::media::Location;

use super::*;
use crate::core::bucket::{self, BucketCmd, BucketEvent, in_bucket};
use crate::core::notice::Level;
use crate::core::sources::SourceId;

impl EarshotApp {
    pub(super) fn bucket_cmd(&mut self, c: BucketCmd) {
        match c {
            BucketCmd::Save { form, source } => {
                let existing =
                    source.and_then(|id| self.sources.iter().find(|s| s.id == id).cloned());
                let (store, buckets, sink) = (
                    self.lib.store.clone(),
                    self.buckets.clone(),
                    self.sink.clone(),
                );
                crate::core::background::spawn("earshot-s3", move || {
                    let saved = bucket::save(&store, &buckets, &form, existing.as_ref());
                    sink(Event::Bucket(BucketEvent::Saved(saved)));
                });
            }
            BucketCmd::Scan(source) => self.scan_bucket(source, false),
            BucketCmd::Download(tracks) => {
                let urls = self.bucket_urls(&tracks);
                self.buckets.download(urls, false);
            }
            BucketCmd::RemoveDownloads(tracks) => {
                self.buckets.remove_downloads(self.bucket_urls(&tracks));
            }
            BucketCmd::KeepOffline { collection, on } => {
                if on {
                    self.offline.insert(collection);
                } else {
                    self.offline.remove(&collection);
                }
                let mut ids: Vec<_> = self.offline.iter().copied().collect();
                ids.sort_unstable();
                self.lib
                    .store
                    .send(settings::save(settings::S3_OFFLINE, &ids));
                self.settings.s3_offline = ids;
                // Asked again: what failed before is tried once more.
                self.offline_asked.clear();
                self.sync_offline();
            }
            BucketCmd::CacheGb(gb) => {
                self.settings.s3_cache_gb = gb;
                self.lib
                    .store
                    .send(settings::save(settings::S3_CACHE_GB, &gb));
                self.buckets.set_limit((gb.max(0.0) * 1e9) as u64);
            }
        }
    }

    /// The URLs of the tracks among these that are a bucket's.
    fn bucket_urls(&self, tracks: &[i64]) -> Vec<String> {
        tracks
            .iter()
            .filter_map(|&id| self.index.get(id))
            .filter(|t| in_bucket(&t.path))
            .map(|t| t.path.clone())
            .collect()
    }

    pub(super) fn bucket_event(&mut self, e: BucketEvent) {
        match e {
            BucketEvent::Saved(saved) => {
                self.panels.library.buckets.saved(&saved);
                // (Its `StoreEvent::Sources` came first: the bucket is known by now.)
                if let Ok(source) = saved {
                    self.scan_bucket(source, false);
                    // Its own pane, where reading it shows.
                    self.dispatch(
                        ViewCmd::Source(Some(crate::core::view::Source::Bucket(source))).into(),
                    );
                }
            }
            BucketEvent::Scanned {
                source,
                result,
                quiet,
            } => {
                self.panels.library.buckets.scanned(source, &result);
                let name = self
                    .sources
                    .iter()
                    .find(|s| s.id == source)
                    .map_or("the bucket".to_string(), |s| s.name.clone());
                match result {
                    // What's downloaded from it is looked at for tags to write. (What
                    // was waiting for it goes up now: `bucket::uploads`.)
                    Ok(_) => self.retag_bucket(source),
                    Err(e) if quiet => eprintln!("s3: reading {name}: {e}"),
                    Err(e) => self.notify(Level::Warning, format!("Couldn't read {name}: {e}")),
                }
            }
            // Its audio is here: it gets what a new track gets, as one job (its quick
            // grid and key, then its hash, which matches it with the same audio
            // elsewhere). Its copy is written, and uploaded, once that's done. (The
            // lists and the tag writer hear of the track itself:
            // `StoreEvent::TracksChanged`.)
            BucketEvent::Downloaded { url } => {
                let track = self.index.tracks().iter().find(|t| t.path == url);
                match track.map(|t| t.id) {
                    Some(id) if self.settings.quick_analyse_new => {
                        self.work.analyse(vec![id], false)
                    }
                    _ => self.work.hash(),
                }
            }
            BucketEvent::UploadFailing(e) => self.notify(
                Level::Warning,
                format!("Couldn't upload to the bucket ({e}). It will be tried again."),
            ),
            BucketEvent::Fetched { done, failed } => {
                if let n @ 1.. = failed.len() {
                    let text = format!(
                        "{n} of {} tracks couldn't be downloaded: {}",
                        done + n,
                        failed[0]
                    );
                    self.notify(Level::Warning, text);
                }
            }
        }
    }

    /// Two tracks turned out to be one (the same audio in a bucket and on this
    /// computer, or a file that moved): what still names the one that's gone is
    /// pointed at the one kept. The lists have it already (the library and the
    /// collections were sent first).
    pub(super) fn tracks_merged(&mut self, from: i64, into: i64) {
        // A deck it was on. (Rare: the track kept is the one in use.)
        for deck in &mut self.player.lock().unwrap().decks {
            if deck.track_id == Some(from) {
                deck.track_id = Some(into);
            }
        }
        for loaded in self.loaded_from.iter_mut().flatten() {
            if loaded.0 == from {
                loaded.0 = into;
            }
        }
        if let Some(cues) = self.cues.remove(&from) {
            self.cues.entry(into).or_insert(cues);
        }
        // The Flow on the canvas, if it has a card of it: read again as saved.
        let flow = &self.panels.flow;
        if let Some(id) = flow.flow
            && flow.has_track(from)
        {
            self.lib.store.send(StoreCmd::LoadFlow(id));
        }
    }

    /// The computer went offline, or is online again (`core::online`). Offline, the
    /// bucket tracks that aren't downloaded are left out of the lists, as they
    /// couldn't be loaded; online again, they're back, and the buckets are read
    /// through for what changed meanwhile.
    pub(super) fn set_online(&mut self, online: bool) {
        if online == self.online {
            return;
        }
        self.online = online;
        self.panels.library.buckets.set_online(online);
        self.index.set_online(online);
        self.buckets.set_online(online);
        if online {
            self.scan_buckets(true);
        }
    }

    /// List a bucket again and read what's new or changed, in the background.
    /// `quiet`: not asked for by the user, so a failure is only logged.
    pub(super) fn scan_bucket(&mut self, source: SourceId, quiet: bool) {
        self.buckets.scan(source, quiet);
    }

    /// What's waiting to be uploaded changed (`StoreEvent::Unsent`): the uploads go
    /// by it (`bucket::uploads`), and the track list marks them.
    pub(super) fn unsent_changed(
        &mut self,
        all: Vec<String>,
        written: Option<crate::core::store::Written>,
    ) {
        self.index.set_unsent(all.iter().cloned().collect());
        self.buckets.unsent_changed(all, written);
    }

    /// The tracks of a bucket that earshot may change, that are downloaded: the tag
    /// writer looks at each (its audio hash to stamp, tags that aren't what's shown).
    fn retag_bucket(&mut self, source: SourceId) {
        if !self.buckets.writable(source) {
            return;
        }
        // (Which are downloaded: as the tracks say. The tag writer checks for the
        // copy itself.)
        let ids: Vec<i64> = self
            .index
            .tracks()
            .iter()
            .filter(|t| self.index.downloaded(t.id) == Some(true))
            .filter(|t| self.buckets.source_of(&t.path) == Some(source))
            .map(|t| t.id)
            .collect();
        if !ids.is_empty() {
            self.work.tags(ids);
        }
    }

    /// Read every bucket through again. Not while the computer is offline, unless
    /// the user asked: it would only wait on a network that isn't there.
    pub(super) fn scan_buckets(&mut self, quiet: bool) {
        if quiet && !self.online {
            return;
        }
        let buckets: Vec<SourceId> = self
            .sources
            .iter()
            .filter(|s| s.kind.is_bucket() && s.enabled)
            .map(|s| s.id)
            .collect();
        for source in buckets {
            self.scan_bucket(source, quiet);
        }
    }

    /// A source was removed: if it was a bucket, its key and downloads go too.
    pub(super) fn bucket_removed(&mut self, source: SourceId) {
        let Some(s) = self
            .sources
            .iter()
            .find(|s| s.id == source && s.kind.is_bucket())
            .cloned()
        else {
            return;
        };
        let (buckets, others) = (self.buckets.clone(), self.sources.clone());
        // The keychain can take a moment (or ask to be unlocked).
        crate::core::background::spawn("earshot-s3", move || {
            bucket::removed(&buckets, &s, &others);
        });
    }

    /// The collections kept offline, their tracks or the library changed: say which
    /// downloads are never to be removed for room, and download the ones that aren't
    /// here yet.
    pub(super) fn sync_offline(&mut self) {
        if self.offline.is_empty() {
            return self.buckets.pin(HashSet::new());
        }
        let mut pinned = HashSet::new();
        for &id in &self.offline {
            let Some(c) = self.collections.get(id) else {
                continue;
            };
            let tracks = match c.kind {
                CollectionKind::Folder => self.collections.tracks_inside(id),
                _ => c.tracks.clone(),
            };
            pinned.extend(self.bucket_urls(&tracks));
        }
        let wanted: Vec<String> = pinned
            .iter()
            .filter(|url| !self.offline_asked.contains(*url))
            .filter(|url| Location::Url((*url).clone()).here().is_none())
            .cloned()
            .collect();
        self.buckets.pin(pinned);
        if !wanted.is_empty() {
            self.offline_asked.extend(wanted.iter().cloned());
            self.buckets.download(wanted, true);
        }
    }
}
