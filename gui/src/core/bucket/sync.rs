//! Writing back to a bucket the user lets earshot change (`S3Config::writable`): the
//! cached copy of an object, once earshot has written its tags or stamped its audio
//! hash into it (`core::tagger`), is uploaded over the object.
//!
//! - **What's waiting** is in the database (`files.unsent`), so it survives the app
//!   closing or the computer being offline. It counts the writes, so a copy written
//!   again while it's being uploaded is still waiting afterwards.
//! - **When** is the upload queue's to say (`bucket::uploads`): straight away,
//!   unless a BPM was written (it waits to be left alone), and after a bucket has
//!   been read through at startup, so what another computer wrote meanwhile is seen
//!   first.
//! - **The bucket's copy wins.** The upload only replaces the object earshot last
//!   saw (by its ETag, which the bucket checks as it writes). If it has changed or
//!   gone, nothing is written and the change is dropped: the next scan reads what
//!   the bucket has. A scan that finds an object changed drops what was waiting for
//!   it too (`Writer::record_objects`).
//! - **A track that's also a file on this computer** has no cached copy (the file
//!   is what's played): the file is what's uploaded.
//!
//! One request per upload, the whole file: the bucket takes all of it or keeps what
//! it had.

use std::path::PathBuf;

use earshot_engine::media::Location;

use super::{Expect, PutError, entry_for};
use crate::core::store::Store;

/// Whether earshot may change the bucket this object is in.
pub fn writable(url: &str) -> bool {
    entry_for(url).is_ok_and(|(e, _)| e.writable())
}

/// What became of an upload ([`upload`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The bucket has the copy now.
    Sent,
    /// Nothing was waiting, or there's no copy here to send any more.
    Nothing,
    /// The object isn't the one earshot last saw: left as the bucket has it.
    Changed,
    /// It couldn't be sent this time (the network, the key): still waiting.
    Failed(String),
}

/// Upload what's waiting for the object at `url`: its cached copy, or the file on
/// this computer with the same audio. Blocking: call from a background thread.
pub fn upload(store: &Store, url: &str) -> Outcome {
    let failed = |e: String| Outcome::Failed(e);
    let give_up = |outcome: Outcome| {
        let url = url.to_string();
        match store.call(move |w| w.drop_unsent(&url)) {
            Ok(()) => outcome,
            Err(e) => Outcome::Failed(e.to_string()),
        }
    };
    let row = match store.reader.object(url) {
        Ok(Some(row)) if row.unsent != 0 => row,
        Ok(_) => return Outcome::Nothing,
        Err(e) => return failed(e.to_string()),
    };
    // Before the copy is read: what's written after this is for the next upload.
    let writes = row.unsent;
    let (entry, key) = match entry_for(url) {
        Ok(found) if found.0.writable() => found,
        // Not a bucket to change (any more).
        _ => return give_up(Outcome::Nothing),
    };
    let from: Option<PathBuf> = entry.cache.cached(url).or_else(|| {
        let twin = store.reader.track_path(row.track).ok()?;
        twin.is_file().then_some(twin)
    });
    let (Some(from), Some(etag)) = (from, row.etag) else {
        return give_up(Outcome::Nothing);
    };
    let name = Location::Url(url.into()).file_name();
    let job = entry
        .jobs
        .start(format!("Uploading {name} to {}", entry.name));
    let client = match entry.client() {
        Ok(c) => c,
        Err(e) => return failed(e),
    };
    let size = std::fs::metadata(&from).map_or(0, |m| m.len()) as i64;
    let put = client.put(key, &from, Expect::Is(etag));
    drop(job);
    match put {
        Ok(etag) => {
            let url = url.to_string();
            // (Only what was waiting when the copy was read: written again since,
            // it's still waiting.)
            match store.call(move |w| w.sent(&url, etag, size, writes)) {
                Ok(()) => Outcome::Sent,
                Err(e) => failed(e.to_string()),
            }
        }
        Err(PutError::Changed) => give_up(Outcome::Changed),
        Err(PutError::Failed(e)) => failed(format!("uploading {name} to {}: {e}", entry.name)),
    }
}

/// Delete the object at `url` from its bucket, and its copy here. Only from a bucket
/// earshot may change. There's no undo, unless the bucket keeps versions. Blocking.
pub fn delete(url: &str) -> Result<(), String> {
    let (entry, key) = entry_for(url)?;
    if !entry.writable() {
        return Err(format!(
            "earshot isn't allowed to change the bucket {} (its settings: Let earshot change \
             this bucket)",
            entry.name
        ));
    }
    entry.client()?.delete(key)?;
    super::downloads::remove(&entry.store, &entry.cache, vec![url.to_string()]);
    Ok(())
}
