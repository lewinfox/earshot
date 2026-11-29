//! When what earshot wrote into bucket tracks goes back to their buckets
//! ([`sync::upload`]), by itself: the user doesn't sync anything, and the UI only
//! hears how it went.
//!
//! - **One track is the unit**: an upload sends one object's copy. Which copies
//!   have changes waiting is the database's to say (`files.unsent`); what's kept
//!   here is only when each is to go, and which are going now.
//! - A copy that was written is uploaded straight away, unless what was written is a
//!   BPM (`Written::settling`): a grid being fixed by hand changes it over and over,
//!   so that waits until the copy has been left alone for a while, and goes up once.
//! - Not while its bucket is being read through: the scan is to see the bucket as
//!   it was. Not while the computer is offline.
//! - What was waiting when the app closed (or went offline) goes after its bucket
//!   has been read through, so what another computer wrote meanwhile is seen first.
//! - One that couldn't be sent is tried again later; the first failure is told
//!   ([`BucketEvent::UploadFailing`]).
//! - An object that changed in its bucket meanwhile isn't uploaded over: its bucket
//!   is read through again for what it has.
//!
//! Everything that changes what may go (a copy written, a scan ending, an upload
//! done, the connection back) starts what's due there and then. A thread of its own
//! only waits for the ones that are due later.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::sync::{self, Outcome};
use super::{Activity, BucketEvent, Buckets};
use crate::core::background;
use crate::core::sources::SourceId;
use crate::core::store::Written;

/// Uploads under way at once.
const AT_ONCE: usize = 4;

/// The uploads waiting and under way, for one app.
pub struct Uploads {
    state: Mutex<State>,
    /// When something is due changed: the waiting thread looks again.
    changed: Condvar,
}

struct State {
    /// How long a copy whose BPM was written is left alone before it's uploaded.
    delay: Duration,
    /// How long until one that couldn't be sent is tried again.
    retry: Duration,
    /// The objects with changes waiting, as the Store last said.
    waiting: HashSet<String>,
    /// When each of them is to go.
    due: HashMap<String, Instant>,
    /// Being uploaded now.
    busy: HashSet<String>,
    /// A failure has been told since anything last got through.
    warned: bool,
    online: bool,
    /// Which buckets are being read through, and how many tracks of each are
    /// waiting: the one copy, which the buckets' panes and icons read too.
    activity: Activity,
    /// A thread is waiting for what's due later.
    timer: bool,
}

impl Default for Uploads {
    fn default() -> Self {
        Uploads {
            state: Mutex::new(State {
                delay: Duration::from_secs(30),
                retry: Duration::from_secs(300),
                waiting: HashSet::new(),
                due: HashMap::new(),
                busy: HashSet::new(),
                warned: false,
                online: true,
                activity: Activity::default(),
                timer: false,
            }),
            changed: Condvar::new(),
        }
    }
}

impl Buckets {
    fn uploads(&self) -> &Uploads {
        &self.transfers.uploads
    }

    /// What the buckets are doing now, for the UI to show.
    pub fn activity(&self) -> Activity {
        self.uploads().state.lock().unwrap().activity.clone()
    }

    /// What's waiting to be uploaded changed (`StoreEvent::Unsent`). `written`: the
    /// object whose copy was just written, which says when it's to go.
    pub fn unsent_changed(&self, all: Vec<String>, written: Option<Written>) {
        let now = Instant::now();
        {
            let mut s = self.uploads().state.lock().unwrap();
            let s = &mut *s;
            s.waiting = all.into_iter().collect();
            s.due.retain(|url, _| s.waiting.contains(url));
            if let Some(Written { url, settling }) = written
                && s.waiting.contains(&url)
            {
                // A BPM: its wait starts (again). Anything else: now, and whatever
                // was waiting to settle goes with it. (One that's being uploaded
                // goes again after that: the upload only clears what it sent.)
                let at = if settling { now + s.delay } else { now };
                s.due.insert(url, at);
            }
            // Waiting from before (the app was closed, or offline): after the wait
            // too, unless its bucket is read through first ([`Self::scanned`]).
            for url in &s.waiting {
                if !s.busy.contains(url) {
                    s.due.entry(url.clone()).or_insert(now + s.delay);
                }
            }
            let mut counts: HashMap<SourceId, usize> = HashMap::new();
            for url in &s.waiting {
                if let Some(source) = self.source_of(url) {
                    *counts.entry(source).or_default() += 1;
                }
            }
            s.activity.set_waiting(counts);
        }
        self.start_uploads();
    }

    /// List a bucket again and read what's new or changed, in the background.
    /// `quiet`: not asked for by the user, so a failure is only to be logged.
    /// Answered with a [`BucketEvent::Scanned`].
    pub fn scan(&self, source: SourceId, quiet: bool) {
        let mut s = self.uploads().state.lock().unwrap();
        s.activity.scan_started(source);
        drop(s);
        let buckets = self.clone();
        background::spawn("earshot-s3-scan", move || {
            let result = super::scan(&buckets.store, &buckets, source);
            buckets.scanned(source, result.is_ok());
            (buckets.tell)(BucketEvent::Scanned {
                source,
                result,
                quiet,
            });
        });
    }

    /// A bucket was read through, or couldn't be. Read through, what's waiting for
    /// it can go now: what the bucket changed meanwhile has been seen, and isn't
    /// waiting any more.
    fn scanned(&self, source: SourceId, read: bool) {
        let now = Instant::now();
        {
            let mut s = self.uploads().state.lock().unwrap();
            let s = &mut *s;
            s.activity.scan_ended(source);
            if read {
                for url in &s.waiting {
                    if self.source_of(url) == Some(source) && !s.busy.contains(url) {
                        s.due.insert(url.clone(), now);
                    }
                }
            }
        }
        self.start_uploads();
    }

    /// The computer went offline, or is online again.
    pub fn set_online(&self, online: bool) {
        self.uploads().state.lock().unwrap().online = online;
        self.start_uploads();
    }

    /// Start the uploads whose time has come, as far as there's room, and see that
    /// the ones due later are waited for.
    fn start_uploads(&self) {
        let now = Instant::now();
        let ready: Vec<String> = {
            let mut s = self.uploads().state.lock().unwrap();
            let s = &mut *s;
            let mut ready: Vec<String> = match s.online {
                true => s
                    .due
                    .iter()
                    .filter(|(url, at)| **at <= now && !s.busy.contains(*url))
                    // Its bucket being read through: it waits for that, which may
                    // find the object changed (and an upload done meanwhile would
                    // look like a change to the scan, which lists the bucket first).
                    .filter(|(url, _)| {
                        let source = self.source_of(url);
                        !source.is_some_and(|b| s.activity.is_scanning(b))
                    })
                    .map(|(url, _)| url.clone())
                    .collect(),
                false => vec![],
            };
            ready.sort();
            ready.truncate(AT_ONCE.saturating_sub(s.busy.len()));
            for url in &ready {
                s.due.remove(url);
                s.busy.insert(url.clone());
            }
            // Due later: a thread waits for them. (Not where background work is
            // stepped: there, what's due goes when something else happens.)
            let later = s.due.values().any(|at| *at > now);
            if later && !s.timer && !background::stepped() {
                s.timer = true;
                let buckets = self.clone();
                background::spawn("earshot-s3-uploads", move || buckets.wait_for_due());
            }
            ready
        };
        self.uploads().changed.notify_all();
        for url in ready {
            let buckets = self.clone();
            background::spawn("earshot-s3-upload", move || {
                let outcome = sync::upload(&buckets.store, &url);
                buckets.uploaded(url, outcome);
            });
        }
    }

    /// Wait for the uploads that are due later, starting each when its time comes;
    /// until none is.
    fn wait_for_due(&self) {
        loop {
            {
                let mut s = self.uploads().state.lock().unwrap();
                let now = Instant::now();
                let Some(next) = s.due.values().filter(|at| **at > now).min().copied() else {
                    s.timer = false;
                    return;
                };
                // (Woken early when what's due changes: it looks again.)
                let _ = self.uploads().changed.wait_timeout(s, next - now).unwrap();
            }
            self.start_uploads();
        }
    }

    /// An upload finished.
    pub(crate) fn uploaded(&self, url: String, outcome: Outcome) {
        let mut tell = None;
        let mut rescan = None;
        // Written again while it was going up (the upload only cleared what it
        // sent), or it couldn't be sent: it's still waiting. (As the database says
        // now: the Store's word of what the upload cleared may not be here yet.)
        let row = self.store.reader.object(&url);
        let waiting = row.ok().flatten().is_some_and(|row| row.unsent != 0);
        {
            let mut s = self.uploads().state.lock().unwrap();
            let s = &mut *s;
            s.busy.remove(&url);
            if !waiting {
                s.waiting.remove(&url);
                s.due.remove(&url);
            }
            match outcome {
                Outcome::Sent | Outcome::Nothing => {
                    s.warned = false;
                    // (Written while it was going up: when it's to go is as that
                    // write said, `unsent_changed`.)
                    if waiting {
                        s.due.entry(url).or_insert_with(Instant::now);
                    }
                }
                // The bucket's copy is another one now: read what it has.
                Outcome::Changed => {
                    eprintln!("s3: {url} changed in its bucket; not uploaded over");
                    rescan = self.source_of(&url);
                }
                Outcome::Failed(e) => {
                    if waiting {
                        s.due.insert(url, Instant::now() + s.retry);
                    }
                    if !s.warned {
                        s.warned = true;
                        tell = Some(BucketEvent::UploadFailing(e));
                    } else {
                        eprintln!("s3: {e}");
                    }
                }
            }
        }
        if let Some(event) = tell {
            (self.tell)(event);
        }
        if let Some(source) = rescan {
            self.scan(source, true);
        }
        self.start_uploads();
    }

    /// How long a copy whose BPM was written is left alone before it's uploaded.
    #[cfg(test)]
    pub fn set_upload_delay(&self, delay: Duration) {
        self.uploads().state.lock().unwrap().delay = delay;
    }

    /// As if this object's upload had been started: it's not due any more.
    #[cfg(test)]
    pub fn forget_due(&self, url: &str) {
        self.uploads().state.lock().unwrap().due.remove(url);
    }
}
