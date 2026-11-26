//! Sending what earshot wrote into bucket tracks back to their buckets
//! (`core::bucket::sync`), by itself: the user doesn't sync anything.
//!
//! - A copy that was written is uploaded once it has been left alone for a while
//!   ([`Uploads::delay`]): writing it again starts the wait again, so a track that's
//!   analysed and then has its grid fixed goes up once.
//! - Not while it's on a deck: it may still be changing. Not while its bucket is
//!   being read through either: the scan is to see the bucket as it was.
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
    /// When each object with changes waiting is to go. (Which are waiting is the
    /// database's to say, `files.unsent`; the app's copy of that is the index's,
    /// `LibraryIndex::waiting`.)
    due: HashMap<String, Instant>,
    /// Being uploaded now.
    busy: HashSet<String>,
    /// A failure has been told since anything last got through.
    warned: bool,
}

impl Default for Uploads {
    fn default() -> Self {
        Uploads {
            delay: Duration::from_secs(30),
            retry: Duration::from_secs(300),
            due: HashMap::new(),
            busy: HashSet::new(),
            warned: false,
        }
    }
}

impl EarshotApp {
    /// What's waiting to be uploaded changed (`StoreEvent::Unsent`). `written`: the
    /// object whose copy was just written, which starts its wait (again).
    pub(super) fn unsent_changed(&mut self, all: Vec<String>, written: Option<String>) {
        let now = Instant::now();
        let all: HashSet<String> = all.into_iter().collect();
        let up = &mut self.uploads;
        up.due.retain(|url, _| all.contains(url));
        // (One being uploaded starts its wait when that's done: [`Self::uploaded`].)
        if let Some(url) = written
            && !up.busy.contains(&url)
        {
            up.due.insert(url, now + up.delay);
        }
        // Waiting from before (the app was closed, or offline): after the wait too,
        // unless its bucket is read through first ([`Self::upload_after_scan`]).
        for url in &all {
            if !up.busy.contains(url) {
                up.due.entry(url.clone()).or_insert(now + up.delay);
            }
        }
        // The bucket's icon and pane count them; the cache keeps their copies; the
        // track list marks them.
        let mut counts: HashMap<SourceId, usize> = HashMap::new();
        for url in &all {
            if let Some(source) = self.buckets.source_of(url) {
                *counts.entry(source).or_default() += 1;
            }
        }
        self.bucket_activity.set_waiting(counts);
        self.buckets.set_unsent(all.clone());
        self.index.set_unsent(all);
    }

    /// A bucket was read through: what's waiting for it can go now (what the bucket
    /// changed meanwhile has been seen, and isn't waiting any more).
    pub(super) fn upload_after_scan(&mut self, source: SourceId) {
        let now = Instant::now();
        for url in self.index.waiting() {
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
        let room = self.uploads.busy.len() < AT_ONCE;
        // (Only then is it worth asking what's on the decks: this runs each frame
        // for as long as anything waits.)
        if room && self.uploads.due.values().any(|at| *at <= now) {
            self.start_uploads(now);
        }
        // No frames come while nothing moves: wake up for the next one.
        if let Some(next) = self.uploads.due.values().min() {
            let wait = next.saturating_duration_since(now);
            ctx.request_repaint_after(wait.max(Duration::from_secs(1)));
        }
    }

    /// Start uploading what was due by `now`, as far as there's room.
    fn start_uploads(&mut self, now: Instant) {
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
        // Its bucket being read through: it waits for that, which may find the
        // object changed (and an upload done meanwhile would look like a change to
        // the scan, which lists the bucket first).
        let scanning = |url: &str| {
            let source = self.buckets.source_of(url);
            source.is_some_and(|s| self.bucket_activity.is_scanning(s))
        };
        let mut ready: Vec<String> = self
            .uploads
            .due
            .iter()
            .filter(|(url, at)| **at <= now && !loaded.contains(*url) && !scanning(url))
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
    }

    /// An upload finished ([`BucketEvent::Uploaded`]).
    pub(super) fn uploaded(&mut self, url: String, outcome: Outcome) {
        self.uploads.busy.remove(&url);
        // Written again while it was going up (the upload only cleared what it
        // sent), or it couldn't be sent: it's still waiting.
        let waiting = self.index.waiting().contains(&url);
        match outcome {
            Outcome::Sent | Outcome::Nothing => {
                self.uploads.warned = false;
                if waiting {
                    self.uploads
                        .due
                        .insert(url, Instant::now() + self.uploads.delay);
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
                if waiting {
                    self.uploads
                        .due
                        .insert(url, Instant::now() + self.uploads.retry);
                }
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
        // (Which are downloaded: as the index has it, `Self::refresh_downloads`,
        // rather than another look through the cache folder. The tag writer checks
        // for the copy itself.)
        let ids: Vec<i64> = self
            .index
            .tracks()
            .iter()
            .filter(|t| self.index.downloaded(t.id) == Some(true))
            .filter(|t| self.buckets.source_of(&t.path) == Some(source))
            .map(|t| t.id)
            .collect();
        if !ids.is_empty() {
            self.tagger.send(ids);
        }
    }
}
