//! Sending what earshot wrote into bucket tracks back to their buckets
//! (`core::bucket::sync`), by itself: the user doesn't sync anything.
//!
//! - A copy that was written is uploaded straight away, unless what was written is a
//!   BPM (`Written::settling`): a grid being fixed by hand changes it over and over,
//!   so that waits until the copy has been left alone for a while
//!   ([`Uploads::delay`]), and goes up once.
//! - Not while its bucket is being read through: the scan is to see the bucket as
//!   it was.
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
use crate::core::store::Written;

/// Uploads under way at once.
const AT_ONCE: usize = 4;

pub(super) struct Uploads {
    /// How long a copy whose BPM was written is left alone before it's uploaded.
    pub delay: Duration,
    /// How long until one that couldn't be sent is tried again.
    retry: Duration,
    /// When each object with changes waiting is to go. (Which are waiting is the
    /// database's to say, `files.unsent`; the app's copy of that is the index's,
    /// `LibraryIndex::waiting`.)
    pub(super) due: HashMap<String, Instant>,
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
    /// object whose copy was just written, which says when it's to go.
    pub(super) fn unsent_changed(&mut self, all: Vec<String>, written: Option<Written>) {
        let now = Instant::now();
        let all: HashSet<String> = all.into_iter().collect();
        let up = &mut self.uploads;
        up.due.retain(|url, _| all.contains(url));
        if let Some(Written { url, settling }) = written {
            // A BPM: its wait starts (again). Anything else: now, and whatever was
            // waiting to settle goes with it. (One that's being uploaded goes again
            // after that: the upload only clears what it sent.)
            let at = if settling { now + up.delay } else { now };
            up.due.insert(url, at);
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
            .filter(|(url, at)| **at <= now && !self.uploads.busy.contains(*url) && !scanning(url))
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
                // (Written while it was going up: when it's to go is as that write
                // said, `unsent_changed`.)
                if waiting {
                    self.uploads.due.entry(url).or_insert_with(Instant::now);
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
            self.tagger.send(ids);
        }
    }
}
