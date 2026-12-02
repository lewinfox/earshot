//! Deleting tracks' files, wherever they are: a file on this computer goes to the
//! system's bin (it can be put back from there), an object in a bucket is deleted
//! from the bucket (`bucket::sync::delete`; for good, unless the bucket keeps
//! versions), with its downloaded copy. A track that's both loses both.

use std::path::Path;

use earshot_engine::media::Location;

use super::store::Store;

/// What [`delete_files`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Deleted {
    /// Files and objects deleted.
    pub files: usize,
    /// What couldn't be, and why.
    pub failed: Vec<String>,
}

/// Delete every file of these tracks. Blocking: call from a background thread.
pub fn delete_files(store: &Store, tracks: &[i64]) -> Deleted {
    let mut out = Deleted::default();
    for &id in tracks {
        let files = match store.reader.track_files(id) {
            Ok(f) => f,
            Err(e) => {
                out.failed.push(format!("track {id}: {e}"));
                continue;
            }
        };
        for at in files {
            let done = match &at {
                Location::File(p) => bin(p),
                // (Nothing is waiting to go up to an object that's gone: else its
                // bucket would count it until the next upload found no copy.)
                Location::Url(u) => super::bucket::sync::delete(u).and_then(|()| {
                    let url = u.clone();
                    store
                        .call(move |w| w.drop_unsent(&url))
                        .map_err(|e| e.to_string())
                }),
            };
            match done {
                Ok(()) => out.files += 1,
                Err(e) => out.failed.push(format!("{}: {e}", at.file_name())),
            }
        }
    }
    out
}

/// Move a file to the system's bin. One that has gone already is no error.
fn bin(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    // (Tests delete for good: they mustn't fill the bin of whoever runs them.)
    #[cfg(test)]
    return std::fs::remove_file(path).map_err(|e| e.to_string());
    #[cfg(not(test))]
    trash::delete(path).map_err(|e| e.to_string())
}
