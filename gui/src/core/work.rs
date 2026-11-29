//! The library's own work on tracks, one queue for all of it: a track's first
//! analysis (its quick grid, key and audio hash), writing what's shown into its
//! file's tags, hashing files a scan found, and keeping the buckets' downloads
//! within their room. (Downloads and uploads have queues of their own,
//! `core::bucket`: they wait on the network. So does the detailed analysis,
//! `core::analysis`: it has a worker process.)
//!
//! - **One track is the unit.** Each job is one thing done to one track (or one
//!   file hashed, one piece of housekeeping), and many tracks are that, many times.
//!   What a job finds goes to the database, and the next job reads it from there.
//! - **One at a time**, on one thread at idle priority: each reads a whole file, and
//!   none may get in the way of playback. So no two of them write the same file or
//!   the same cache folder at once.
//! - **In order of who's waiting**: housekeeping (it's quick, and a download may be
//!   waiting for the room), then tags (the user may have just typed them), then the
//!   analyses the user asked for, then new tracks' first analysis, then hashing
//!   what's left.
//! - Asked for twice while it waits, a job is done once.
//! - What's waiting when the app closes isn't kept: tags are looked at again as
//!   tracks change, unhashed files are found again, and a track with no grid is
//!   analysed when it's loaded or asked for.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use earshot_engine::media::Location;

use super::background::{self, Mailbox};
use super::library::{self, idle_priority};
use super::store::Store;
use super::tagger::{self, Wanted};

type Task = Box<dyn FnOnce() + Send>;

/// Where to send the library's work ([`Work::start`]). Cheap to clone; the worker
/// ends when the last clone goes.
#[derive(Clone)]
pub struct Work {
    queue: Arc<Mutex<Queue>>,
    /// Wakes the worker: there's something in the queue.
    nudge: Mailbox<()>,
}

#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    /// Tracks whose tags are to be looked at.
    tags: VecDeque<i64>,
    /// Tracks to analyse again (the user asked), in place of what they have.
    again: VecDeque<i64>,
    /// Tracks to give their first analysis.
    first: VecDeque<i64>,
    /// Files with no hash are to be looked for (again).
    find_unhashed: bool,
    /// The files found, yet to be hashed.
    unhashed: VecDeque<(i64, Location)>,
}

enum Job {
    Task(Task),
    Tags(i64),
    Analyse { track: i64, again: bool },
    Hash(i64, Location),
    FindUnhashed,
}

impl Queue {
    fn next(&mut self) -> Option<Job> {
        if let Some(task) = self.tasks.pop_front() {
            return Some(Job::Task(task));
        }
        if let Some(track) = self.tags.pop_front() {
            return Some(Job::Tags(track));
        }
        if let Some(track) = self.again.pop_front() {
            return Some(Job::Analyse { track, again: true });
        }
        if let Some(track) = self.first.pop_front() {
            return Some(Job::Analyse {
                track,
                again: false,
            });
        }
        if let Some((file, at)) = self.unhashed.pop_front() {
            return Some(Job::Hash(file, at));
        }
        std::mem::take(&mut self.find_unhashed).then_some(Job::FindUnhashed)
    }
}

impl Work {
    /// Start the worker.
    pub fn start(store: Store) -> Work {
        let queue: Arc<Mutex<Queue>> = Arc::default();
        let jobs = queue.clone();
        // What was last written for each track: a format that can't hold a value as
        // it's shown (an MP4's whole-number tempo, say) isn't written again and again.
        let mut written: HashMap<i64, Wanted> = HashMap::new();
        let nudge = background::serve("earshot-library", idle_priority, move |()| {
            // (Not locked while a job runs: it may queue more.)
            loop {
                let Some(job) = jobs.lock().unwrap().next() else {
                    break;
                };
                run(&store, &jobs, &mut written, job);
            }
        });
        Work { queue, nudge }
    }

    fn add(&self, add: impl FnOnce(&mut Queue)) {
        add(&mut self.queue.lock().unwrap());
        self.nudge.send(());
    }

    /// Bring these tracks' files in line with what's shown (`core::tagger`): send
    /// what `StoreEvent::TracksChanged` lists. Each is looked up again when it's got
    /// to, so what's written is what's shown by then.
    pub fn tags(&self, tracks: Vec<i64>) {
        if tracks.is_empty() {
            return;
        }
        self.add(|q| {
            for id in tracks {
                if !q.tags.contains(&id) {
                    q.tags.push_back(id);
                }
            }
        });
    }

    /// Give these tracks their first analysis (`library::first_analysis`: the quick
    /// grid and key, then the audio hash). `again`: the user asked, so in place of
    /// the grid and key they have, and ahead of new tracks'.
    pub fn analyse(&self, tracks: Vec<i64>, again: bool) {
        if tracks.is_empty() {
            return;
        }
        self.add(|q| {
            for id in tracks {
                let (list, other) = match again {
                    true => (&mut q.again, &mut q.first),
                    false => (&mut q.first, &mut q.again),
                };
                // (Asked for both ways: again is all of it.)
                if list.contains(&id) || (!again && other.contains(&id)) {
                    continue;
                }
                if again {
                    other.retain(|t| *t != id);
                }
                list.push_back(id);
            }
        });
    }

    /// Hash the files that have no audio hash (a scan found them, or a file was
    /// made): one at a time, behind everything else.
    pub fn hash(&self) {
        self.add(|q| q.find_unhashed = true);
    }

    /// Do a piece of housekeeping (the buckets' downloads: making room, removing
    /// copies), in its turn: ahead of the rest, as it's quick.
    pub fn run(&self, task: impl FnOnce() + Send + 'static) {
        self.add(|q| q.tasks.push_back(Box::new(task)));
    }
}

fn run(store: &Store, queue: &Mutex<Queue>, written: &mut HashMap<i64, Wanted>, job: Job) {
    match job {
        Job::Task(task) => task(),
        Job::Tags(track) => {
            if let Err(e) = tagger::retag(store, track, written) {
                eprintln!("writing track {track}'s tags: {e}");
            }
        }
        Job::Analyse { track, again } => library::first_analysis(store, track, again),
        Job::Hash(file, at) => library::hash_file(store, file, &at),
        // (One list at a time: files hashed since are no longer on the next.)
        Job::FindUnhashed => match store.reader.files_without_hash() {
            Ok(files) => {
                // (A bucket's object that isn't downloaded has nothing to hash.)
                let here = files.into_iter().filter(|(_, at)| at.here().is_some());
                queue.lock().unwrap().unhashed = here.collect();
            }
            Err(e) => eprintln!("hashing: {e}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::*;

    /// What's waiting is done in order of who's waiting for it, each job once.
    #[test]
    fn jobs_go_in_order_of_who_is_waiting_and_once_each() {
        background::step_this_thread();
        let dir = std::env::temp_dir().join(format!("earshot-work-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sink: crate::core::store::EventSink = Arc::new(|_| {});
        let store = Store::open(&dir.join(crate::core::store::FILE_NAME), sink).unwrap();
        let work = Work::start(store);

        let ran = Arc::new(AtomicUsize::new(0));
        let count = ran.clone();
        work.hash();
        work.analyse(vec![1, 2, 1], false);
        // Asked for again: ahead of the new tracks', and in place of its first.
        work.analyse(vec![2, 3], true);
        work.analyse(vec![3], false);
        work.tags(vec![4, 5, 4]);
        work.run(move || {
            count.fetch_add(1, Relaxed);
        });

        let mut order = vec![];
        loop {
            let Some(job) = work.queue.lock().unwrap().next() else {
                break;
            };
            order.push(match job {
                Job::Task(task) => {
                    task();
                    "task".to_string()
                }
                Job::Tags(t) => format!("tags {t}"),
                Job::Analyse { track, again } => format!("analyse {track} {again}"),
                Job::Hash(file, _) => format!("hash {file}"),
                Job::FindUnhashed => "find unhashed".to_string(),
            });
        }
        assert_eq!(
            order,
            [
                "task",
                "tags 4",
                "tags 5",
                "analyse 2 true",
                "analyse 3 true",
                "analyse 1 false",
                "find unhashed",
            ]
        );
        assert_eq!(ran.load(Relaxed), 1);
        // The worker, woken for each, finds nothing left.
        background::run_pending();
        assert_eq!(ran.load(Relaxed), 1);
    }
}
