//! Downloaded copies of bucket tracks: fetching them, recording them, and making
//! room.
//!
//! - **One track at a time is the unit.** A download fetches one object and records
//!   it on its row (`files.cached_size`); making room removes one copy and clears
//!   its row. Many tracks are that, many times: the lists hear of each as of any
//!   other change to a track (`StoreEvent::TracksChanged`), with nothing to work
//!   out again afterwards.
//! - **The database says what's downloaded**, how big each copy is and when it was
//!   last used. The cache folder is still what's true (a cleaner may empty it), so
//!   the two are made to agree when the app starts and after a bucket is read
//!   through ([`reconcile`]).
//! - **Two ways in.** Something that needs the audio now (a deck load, analysis)
//!   fetches it on its own thread ([`fetch`]), waiting for nothing but a download
//!   of the same object already under way. Tracks asked for ahead of need (the
//!   user's Download, collections kept offline) wait in a queue ([`Buckets::download`])
//!   that a few threads work through: the user's first.
//! - **Room** is made after a download that takes the cache over its limit
//!   ([`make_room`]), as a job of the library's work queue (`core::work`), like the
//!   rest of the cache's housekeeping, so it's one at a time: the copies used least recently go first, never one that's
//!   pinned (kept offline), has changes waiting to be uploaded, or was just fetched.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use earshot_engine::media::Location;

use super::{BucketEvent, Buckets, Cache, Entry, PART};
use crate::core::jobs::Job;
use crate::core::store::Store;

/// Queued downloads worked on at once.
const AT_ONCE: usize = 3;

/// The downloads under way and waiting, for one app.
#[derive(Default)]
pub struct Transfers {
    state: Mutex<State>,
    /// The uploads: when each written copy goes back to its bucket.
    pub(super) uploads: super::uploads::Uploads,
}

#[derive(Default)]
struct State {
    /// Being downloaded now, by URL: whoever else wants one waits on its gate, then
    /// finds the copy.
    gates: HashMap<String, Arc<Mutex<()>>>,
    /// Asked for by the user, in order: before the rest.
    asked: VecDeque<String>,
    /// To keep collections offline, in order.
    keep: VecDeque<String>,
    /// Threads working through the queue now.
    working: usize,
    /// Since the queue was last empty: how many were asked for, how many arrived,
    /// and why the others didn't.
    total: usize,
    done: usize,
    failed: Vec<String>,
    /// The status line's row for the queue, while there is one.
    job: Option<Job>,
}

impl Transfers {
    fn gate(&self, url: &str) -> Arc<Mutex<()>> {
        let mut s = self.state.lock().unwrap();
        s.gates.entry(url.to_string()).or_default().clone()
    }

    fn release(&self, url: &str) {
        self.state.lock().unwrap().gates.remove(url);
    }

    /// Drop what's waiting (the status line's cancel): downloads under way finish.
    fn cancel(&self) {
        let mut s = self.state.lock().unwrap();
        let dropped = s.asked.len() + s.keep.len();
        s.asked.clear();
        s.keep.clear();
        s.total -= dropped;
    }
}

/// A local copy of the object at `url`, downloaded first if there's none: for what
/// needs the audio now. Blocking. (The `s3://` remote's `fetch`.)
pub(super) fn fetch(e: &Entry, key: &str, url: &str) -> Result<PathBuf, String> {
    let path = e.cache.path(url);
    if path.is_file() {
        used(e, url, &path);
        return Ok(path);
    }
    // One download of it at a time: whoever else wants it waits here, then finds it.
    let gate = e.transfers.gate(url);
    let result = {
        let _turn = gate.lock().unwrap();
        if path.is_file() {
            Ok(())
        } else {
            download(e, key, url, &path)
        }
    };
    e.transfers.release(url);
    result.map(|()| path)
}

/// The copy was used just now: it's among the last to go when room is needed. (And
/// it's recorded, if a copy was in the folder that the database didn't know of.)
fn used(e: &Entry, url: &str, path: &Path) {
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let url = url.to_string();
    if let Err(err) = e.store.call(move |w| w.downloaded(&url, size)) {
        eprintln!("s3: recording a download's use: {err}");
    }
}

/// Download an object into the cache at `path` and record it, then make room if
/// that took the cache over its limit.
fn download(e: &Entry, key: &str, url: &str, path: &Path) -> Result<(), String> {
    let name = Location::Url(url.into()).file_name();
    let job = e.jobs.start(format!("Downloading {name} from {}", e.name));
    let client = e.client().map_err(|err| format!("{name}: {err}"))?;
    let dir = path.parent().expect("a cache path has a folder");
    std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let mut part = path.as_os_str().to_owned();
    part.push(".");
    part.push(PART);
    let part = PathBuf::from(part);
    // In MB, as the status line counts.
    let mb = |b: u64| b.div_ceil(1_000_000);
    let got = client.download(key, &part, |done, of| job.progress(mb(done), mb(of)));
    let size = match got.and_then(|size| {
        std::fs::rename(&part, path)
            .map(|()| size)
            .map_err(|err| format!("{}: {err}", path.display()))
    }) {
        Ok(size) => size,
        Err(err) => {
            let _ = std::fs::remove_file(&part);
            return Err(format!("downloading {name} from {}: {err}", e.name));
        }
    };
    drop(job);
    e.cache.usage.fetch_add(size, Ordering::Relaxed);
    let recorded = {
        let url = url.to_string();
        e.store.call(move |w| w.downloaded(&url, size))
    };
    if let Err(err) = recorded {
        eprintln!("s3: recording the download of {name}: {err}");
    }
    // Room for it, in the library's work queue's turn (so no two make room at
    // once): never at the cost of this one, which is about to be read.
    let (store, cache, keep) = (e.store.clone(), e.cache.clone(), url.to_string());
    e.work.run(move || make_room(&store, &cache, Some(&keep)));
    (e.tell)(BucketEvent::Downloaded { url: url.into() });
    Ok(())
}

/// Make the cache fit its limit, a copy at a time: files in the folder that are no
/// track's first, then the copies used least recently. Never one that's pinned, has
/// changes waiting to be uploaded, or is `keep` (just fetched, about to be read): so
/// it can stay over the limit when those alone are.
pub fn make_room(store: &Store, cache: &Cache, keep: Option<&str>) {
    // (One at a time: two would each count what the other removed.)
    let _turn = cache.room.lock().unwrap();
    let limit = cache.limit();
    let mut total = cache.usage();
    if total <= limit {
        return;
    }
    {
        let mut orphans = cache.orphans.lock().unwrap();
        while total > limit {
            let Some((path, size)) = orphans.pop() else {
                break;
            };
            let _ = std::fs::remove_file(&path);
            total = total.saturating_sub(size);
        }
    }
    let downloads = match store.reader.downloads() {
        Ok(d) => d,
        Err(err) => return eprintln!("s3: making room: {err}"),
    };
    let pinned = cache.pinned.read().unwrap().clone();
    let mut gone = vec![];
    for d in downloads {
        if total <= limit {
            break;
        }
        if d.unsent || pinned.contains(&d.url) || keep == Some(d.url.as_str()) {
            continue;
        }
        let path = cache.path(&d.url);
        if std::fs::remove_file(&path).is_ok() || !path.exists() {
            total = total.saturating_sub(d.size);
            gone.push(d.url);
        }
    }
    cache.usage.store(total, Ordering::Relaxed);
    if !gone.is_empty()
        && let Err(err) = store.call(move |w| w.undownloaded(&gone))
    {
        eprintln!("s3: making room: {err}");
    }
}

/// Remove these objects' downloaded copies, and say so in the database. Blocking.
pub fn remove(store: &Store, cache: &Cache, urls: Vec<String>) {
    for url in &urls {
        let path = cache.path(url);
        if let Ok(m) = std::fs::metadata(&path)
            && std::fs::remove_file(&path).is_ok()
        {
            cache.sub_usage(m.len());
        }
    }
    if !urls.is_empty()
        && let Err(err) = store.call(move |w| w.undownloaded(&urls))
    {
        eprintln!("s3: removing downloads: {err}");
    }
}

/// Make the database agree with the cache folder: a copy in the folder that isn't
/// recorded is (earshot was closed mid-download, or the database is a new one); one
/// recorded that isn't there is forgotten (a cleaner emptied the folder). Files that
/// are no track's copy are kept for now (their bucket may not have been read
/// through yet) and are the first to go when room is needed. Then room is made.
/// `starting`: half-done downloads are removed first (none is under way yet).
/// Blocking.
pub fn reconcile(store: &Store, cache: &Cache, starting: bool) {
    if starting {
        cache.clear_parts();
    }
    let (urls, recorded) = match (store.reader.object_urls(), store.reader.downloads()) {
        (Ok(u), Ok(r)) => (u, r),
        (Err(err), _) | (_, Err(err)) => return eprintln!("s3: reading the downloads: {err}"),
    };
    let mut files: HashMap<PathBuf, u64> = cache
        .files()
        .into_iter()
        .filter(|f| f.0.extension().is_none_or(|e| e != PART))
        .map(|f| (f.0, f.1))
        .collect();
    let total: u64 = files.values().sum();
    let recorded: HashMap<String, u64> = recorded.into_iter().map(|d| (d.url, d.size)).collect();
    let (mut here, mut gone) = (vec![], vec![]);
    for url in urls {
        match (files.remove(&cache.path(&url)), recorded.get(&url)) {
            (Some(size), was) if was != Some(&size) => here.push((url, size)),
            (None, Some(_)) => gone.push(url),
            _ => {}
        }
    }
    // What's left is no track's.
    *cache.orphans.lock().unwrap() = files.into_iter().collect();
    cache.usage.store(total, Ordering::Relaxed);
    if (!here.is_empty() || !gone.is_empty())
        && let Err(err) = store.call(move |w| w.set_downloads(&here, &gone))
    {
        eprintln!("s3: recording the downloads: {err}");
    }
    make_room(store, cache, None);
}

impl Buckets {
    /// Download these objects to the cache, ahead of their being needed: one
    /// download each, a few at a time, in the background. `keep`: to keep
    /// collections offline, after anything the user asked for themselves. One
    /// that's downloaded, waiting or under way already isn't asked for twice.
    /// Answered with a [`BucketEvent::Downloaded`] each, and a
    /// [`BucketEvent::Fetched`] when none is left.
    pub fn download(&self, urls: Vec<String>, keep: bool) {
        let start = {
            let mut s = self.transfers.state.lock().unwrap();
            let waiting: HashSet<&String> = s.asked.iter().chain(&s.keep).collect();
            let new: Vec<String> = urls
                .into_iter()
                .filter(|u| !waiting.contains(u) && !s.gates.contains_key(u))
                .filter(|u| self.cache.cached(u).is_none())
                .collect();
            if new.is_empty() {
                return;
            }
            s.total += new.len();
            if s.job.is_none() {
                let job = self.jobs.start("Downloading tracks");
                let transfers = Arc::downgrade(&self.transfers);
                job.on_cancel(move || {
                    if let Some(t) = transfers.upgrade() {
                        t.cancel();
                    }
                });
                s.job = Some(job);
            }
            if let Some(job) = &s.job {
                job.progress((s.done + s.failed.len()) as u64, s.total as u64);
            }
            match keep {
                true => s.keep.extend(new),
                false => s.asked.extend(new),
            }
            let start = AT_ONCE.saturating_sub(s.working);
            s.working += start;
            start
        };
        for _ in 0..start {
            let (transfers, tell) = (self.transfers.clone(), self.tell.clone());
            crate::core::background::spawn("earshot-s3-download", move || work(&transfers, &tell));
        }
    }

    /// Remove these objects' downloads, in the background (the library's work
    /// queue, as all the cache's housekeeping).
    pub fn remove_downloads(&self, urls: Vec<String>) {
        if urls.is_empty() {
            return;
        }
        let (store, cache) = (self.store.clone(), self.cache.clone());
        self.work.run(move || remove(&store, &cache, urls));
    }

    /// Change the most the cache may take (bytes), and make it fit, in the
    /// background.
    pub fn set_limit(&self, limit: u64) {
        self.cache.limit.store(limit, Ordering::Relaxed);
        let (store, cache) = (self.store.clone(), self.cache.clone());
        self.work.run(move || make_room(&store, &cache, None));
    }

    /// At startup, in the background: make the database agree with the cache folder
    /// ([`reconcile`]).
    pub fn reconcile_at_start(&self) {
        let (store, cache) = (self.store.clone(), self.cache.clone());
        self.work.run(move || reconcile(&store, &cache, true));
    }
}

/// Work through the queue until it's empty: one thread's worth.
fn work(transfers: &Arc<Transfers>, tell: &super::Tell) {
    loop {
        let url = {
            let mut s = transfers.state.lock().unwrap();
            match s.asked.pop_front().or_else(|| s.keep.pop_front()) {
                Some(url) => url,
                // (Decided with the queue in hand: what's asked for from now on
                // sees one thread fewer, and starts its own.)
                None => {
                    s.working -= 1;
                    if s.working > 0 {
                        return;
                    }
                    // The last one out says how it went.
                    s.job = None;
                    s.total = 0;
                    let done = std::mem::take(&mut s.done);
                    let failed = std::mem::take(&mut s.failed);
                    drop(s);
                    return tell(BucketEvent::Fetched { done, failed });
                }
            }
        };
        // (Through the remote, as anything that reads the track does: [`fetch`].)
        let got = Location::Url(url).local();
        let mut s = transfers.state.lock().unwrap();
        match got {
            Ok(_) => s.done += 1,
            Err(e) => s.failed.push(e),
        }
        if let Some(job) = &s.job {
            job.progress((s.done + s.failed.len()) as u64, s.total as u64);
        }
    }
}
