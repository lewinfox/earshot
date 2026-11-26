//! Sending what earshot wrote into bucket tracks back to their buckets
//! (`core::bucket::sync`), by itself: the user doesn't sync anything.
//!
//! - A copy that was written is uploaded once it has been left alone for a while
//!   ([`Uploads::delay`]): writing it again starts the wait again, so a track that's
//!   analysed and then has its grid fixed goes up once.
//! - Not while it's on a deck: it may still be changing.
//! - What was waiting when the app closed (or went offline) goes after its bucket
//!   has been read through, so what another computer wrote meanwhile is seen first.
//! - One that couldn't be sent is tried again later; the first failure is told.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::*;
use crate::core::bucket::BucketEvent;
use crate::core::bucket::sync::{self, Outcome};
use crate::core::notice::Level;
use crate::core::sources::SourceId;

/// Uploads under way at once.
const AT_ONCE: usize = 2;

pub(super) struct Uploads {
    /// How long a written copy is left alone before it's uploaded.
    pub delay: Duration,
    /// How long until one that couldn't be sent is tried again.
    retry: Duration,
    /// Every object with changes waiting (`files.unsent`).
    pub waiting: Vec<String>,
    /// When each is to go.
    due: HashMap<String, Instant>,
    /// Being uploaded now.
    busy: HashSet<String>,
    /// Written again while being uploaded: waiting again once that's done.
    again: HashSet<String>,
    /// A failure has been told since anything last got through.
    warned: bool,
}

impl Default for Uploads {
    fn default() -> Self {
        Uploads {
            delay: Duration::from_secs(120),
            retry: Duration::from_secs(300),
            waiting: vec![],
            due: HashMap::new(),
            busy: HashSet::new(),
            again: HashSet::new(),
            warned: false,
        }
    }
}

impl EarshotApp {
    /// What's waiting to be uploaded changed (`StoreEvent::Unsent`). `written`: the
    /// object whose copy was just written, which starts its wait (again).
    pub(super) fn unsent_changed(&mut self, all: Vec<String>, written: Option<String>) {
        let now = Instant::now();
        let up = &mut self.uploads;
        up.due.retain(|url, _| all.contains(url));
        if let Some(url) = written {
            if up.busy.contains(&url) {
                up.again.insert(url);
            } else {
                up.due.insert(url, now + up.delay);
            }
        }
        // Waiting from before (the app was closed, or offline): after the wait too,
        // unless its bucket is read through first ([`Self::upload_after_scan`]).
        for url in &all {
            if !up.busy.contains(url) {
                up.due.entry(url.clone()).or_insert(now + up.delay);
            }
        }
        up.waiting = all;
        self.index
            .set_unsent(self.uploads.waiting.iter().cloned().collect());
        self.buckets
            .set_unsent(self.uploads.waiting.iter().cloned().collect());
        let mut counts: HashMap<SourceId, usize> = HashMap::new();
        for url in &self.uploads.waiting {
            if let Some(source) = self.buckets.source_of(url) {
                *counts.entry(source).or_default() += 1;
            }
        }
        self.panels.library.buckets.set_unsent(counts);
    }

    /// A bucket was read through: what's waiting for it can go now (what the bucket
    /// changed meanwhile has been seen, and isn't waiting any more).
    pub(super) fn upload_after_scan(&mut self, source: SourceId) {
        let now = Instant::now();
        for url in &self.uploads.waiting {
            if self.buckets.source_of(url) == Some(source) && !self.uploads.busy.contains(url) {
                self.uploads.due.insert(url.clone(), now);
            }
        }
    }

    /// Start the uploads whose time has come. Each frame.
    pub(super) fn tick_uploads(&mut self, ctx: &egui::Context) {
        if self.uploads.due.is_empty() || !self.online {
            return;
        }
        let now = Instant::now();
        // On a deck: it waits until it's off.
        let loaded: HashSet<String> = self
            .player
            .lock()
            .unwrap()
            .decks
            .iter()
            .filter_map(|d| d.track_id)
            .filter_map(|id| self.index.get(id))
            .flat_map(|t| [Some(t.path.clone()), t.remote.clone()])
            .flatten()
            .collect();
        let mut ready: Vec<String> = self
            .uploads
            .due
            .iter()
            .filter(|(url, at)| **at <= now && !loaded.contains(*url))
            .map(|(url, _)| url.clone())
            .collect();
        ready.sort();
        for url in ready {
            if self.uploads.busy.len() >= AT_ONCE {
                break;
            }
            self.uploads.due.remove(&url);
            self.uploads.busy.insert(url.clone());
            let (store, sink) = (self.lib.store.clone(), self.sink.clone());
            crate::core::background::spawn("earshot-s3-upload", move || {
                let outcome = sync::upload(&store, &url);
                sink(Event::Bucket(BucketEvent::Uploaded { url, outcome }));
            });
        }
        // No frames come while nothing moves: wake up for the next one.
        if let Some(next) = self.uploads.due.values().min() {
            let wait = next.saturating_duration_since(now);
            ctx.request_repaint_after(wait.max(Duration::from_secs(1)));
        }
    }

    /// An upload finished ([`BucketEvent::Uploaded`]).
    pub(super) fn uploaded(&mut self, url: String, outcome: Outcome) {
        self.uploads.busy.remove(&url);
        let again = self.uploads.again.remove(&url);
        match outcome {
            Outcome::Sent | Outcome::Nothing => {
                self.uploads.warned = false;
                // Written while it was going up: that's waiting now.
                if again {
                    self.lib.store.send(StoreCmd::MarkUnsent(url));
                }
            }
            // The bucket's copy is another one now: read what it has.
            Outcome::Changed => {
                eprintln!("s3: {url} changed in its bucket; not uploaded over");
                if let Some(source) = self.buckets.source_of(&url) {
                    self.scan_bucket(source, true);
                }
            }
            Outcome::Failed(e) => {
                self.uploads
                    .due
                    .insert(url, Instant::now() + self.uploads.retry);
                if !self.uploads.warned {
                    self.uploads.warned = true;
                    self.notify(
                        Level::Warning,
                        format!("Couldn't upload to the bucket ({e}). It will be tried again."),
                    );
                } else {
                    eprintln!("s3: {e}");
                }
            }
        }
    }

    /// The tracks of a bucket that earshot may change, that are downloaded: the tag
    /// writer looks at each (its audio hash to stamp, tags that aren't what's shown).
    pub(super) fn retag_bucket(&mut self, source: SourceId) {
        if !self.buckets.writable(source) {
            return;
        }
        let present = self.buckets.cache.present();
        let ids: Vec<i64> = self
            .index
            .tracks()
            .iter()
            .filter(|t| self.buckets.source_of(&t.path) == Some(source))
            .filter(|t| present.contains(&self.buckets.cache.path(&t.path)))
            .map(|t| t.id)
            .collect();
        if !ids.is_empty() {
            self.tagger.send(ids);
        }
    }
}
