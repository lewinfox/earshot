//! Sources (`core::sources`): adding, changing and removing them.

use rusqlite::{OptionalExtension, params};

use super::{
    ScannedFile, ScannedObject, Writer, last_track, new_tracks, put_meta, record_at, reindex,
};
use crate::core::sources::{NewSource, Source, SourceId, SourceKind};
use crate::core::store::{Result, StoreError, StoreEvent, Written, now, path_bytes, read};

impl Writer {
    pub(super) fn emit_sources(&mut self) -> Result<()> {
        let s = read::sources(&self.conn)?;
        self.emit(StoreEvent::Sources(s));
        Ok(())
    }

    /// The enabled music folders, for a scan.
    pub fn folders(&self) -> Result<Vec<std::path::PathBuf>> {
        Ok(read::sources(&self.conn)?
            .into_iter()
            .filter(|s| s.enabled && s.kind.is_folder())
            .filter_map(|s| s.location)
            .collect())
    }

    /// Add a source, or (the same folder or library again, or a program's library
    /// when it already has one) set the one there and switch it on. Returns its id.
    pub fn add_source(&mut self, s: &NewSource) -> Result<SourceId> {
        if s.kind.is_folder()
            && let Some(p) = &s.location
            && !p.is_dir()
        {
            return Err(StoreError::Refused("that is not a folder"));
        }
        let location = s.location.as_deref().map(|p| {
            let mut b = path_bytes(p);
            while b.len() > 1 && b.ends_with(b"/") {
                b.pop();
            }
            b
        });
        if s.kind.is_bucket() {
            self.check_bucket(s)?;
        }
        let config = serde_json::to_string(&s.config).expect("config serialises");
        // A program has one library: the one it had, set again.
        let existing: Option<SourceId> = if s.kind.is_program() {
            self.conn
                .query_row(
                    "SELECT id FROM sources WHERE kind = ?1 ORDER BY id LIMIT 1",
                    [s.kind.as_str()],
                    |r| r.get(0),
                )
                .optional()?
        } else {
            self.conn
                .query_row(
                    "SELECT id FROM sources WHERE kind = ?1 AND location IS ?2",
                    params![s.kind.as_str(), location],
                    |r| r.get(0),
                )
                .optional()?
        };
        let id = match existing {
            Some(id) => {
                self.conn.execute(
                    "UPDATE sources SET name = ?2, location = ?3, config = ?4, enabled = 1
                     WHERE id = ?1",
                    params![id, s.name, location, config],
                )?;
                id
            }
            None => {
                self.conn.execute(
                    "INSERT INTO sources(kind, name, location, config, enabled, added_at)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                    params![s.kind.as_str(), s.name, location, config, now()],
                )?;
                self.conn.last_insert_rowid()
            }
        };
        self.emit_sources()?;
        self.emit_library()?;
        Ok(id)
    }

    /// A bucket's objects are filed by `s3://<bucket>/<key>`, so a bucket of the same
    /// name at another service can't be a source too: its objects would be taken for
    /// the first one's.
    fn check_bucket(&self, s: &NewSource) -> Result<()> {
        let bucket_of = |location: &std::path::Path| {
            crate::core::bucket::BucketAt::parse(&location.to_string_lossy()).map(|at| at.bucket)
        };
        let Some(bucket) = s.location.as_deref().and_then(bucket_of) else {
            return Err(StoreError::Refused(
                "a bucket's location is s3://bucket/prefix",
            ));
        };
        let endpoint =
            |c: &crate::core::sources::SourceConfig| c.s3.as_ref().and_then(|c| c.endpoint.clone());
        let clash = read::sources(&self.conn)?.into_iter().any(|o| {
            o.kind == SourceKind::S3
                && o.location.as_deref().and_then(bucket_of).as_ref() == Some(&bucket)
                && endpoint(&o.config) != endpoint(&s.config)
        });
        if clash {
            return Err(StoreError::Refused(
                "a bucket of that name at another service is already a source",
            ));
        }
        Ok(())
    }

    // ---- buckets (`core::bucket`) --------------------------------------------------------

    /// Record objects a bucket scan read: new ones, and ones whose ETag or size
    /// changed. Each is a file whose path is its URL, linked to the bucket's source by
    /// its key. As with a folder's files, only tag-sourced metadata is written, and a
    /// new object whose stamped hash matches a track whose files have all gone becomes
    /// that track's.
    pub fn record_objects(&mut self, source: SourceId, objects: &[ScannedObject]) -> Result<()> {
        if objects.is_empty() {
            return Ok(());
        }
        let t = now();
        let tx = self.conn.transaction()?;
        let before = last_track(&tx)?;
        for o in objects {
            let as_file = ScannedFile {
                path: std::path::PathBuf::from(&o.url),
                size: o.size,
                mtime_ns: o.modified_ns,
                tags: o.tags.clone(),
                tag_hash: o.tag_hash,
            };
            // What its tags said before, if it's an object that changed.
            let before = tag_values(&tx, o.url.as_bytes())?;
            let track = record_at(&tx, o.url.as_bytes(), &as_file, t)?;
            // The bucket's copy wins: changes waiting to be uploaded over the old
            // one are dropped ...
            tx.execute(
                "UPDATE files SET etag = ?2, unsent = 0 WHERE path = ?1",
                params![o.url.as_bytes(), o.etag],
            )?;
            // ... and so is what the user set here for a field the bucket's copy
            // now says something new for (else two computers with the same bucket
            // would each keep writing their own value over the other's).
            if let Some(before) = before {
                let after = tag_values(&tx, o.url.as_bytes())?.unwrap_or_default();
                for (field, value) in &after {
                    if before.get(field) != Some(value) {
                        put_meta(&tx, track, field, "user", None, t)?;
                    }
                }
                reindex(&tx, track)?;
            }
            tx.execute(
                "INSERT INTO track_sources(source_id, external_id, track_id, synced_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (source_id, external_id)
                 DO UPDATE SET track_id = excluded.track_id, synced_at = excluded.synced_at",
                params![source, o.key, track, t],
            )?;
        }
        let new = new_tracks(&tx, before)?;
        tx.commit()?;
        self.emit_library()?;
        self.emit_new_tracks(new);
        self.emit_unsent(None)
    }

    /// The cached copy of a bucket's object was written (`core::tagger`): it has
    /// changes the bucket hasn't got yet. `settling`: what was written may be
    /// written again shortly ([`Written::settling`]).
    pub fn mark_unsent(&mut self, url: &str, settling: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE files SET unsent = unsent + 1 WHERE path = ?1 AND missing_since IS NULL",
            [url.as_bytes()],
        )?;
        self.emit_unsent(Some(Written {
            url: url.to_string(),
            settling,
        }))
    }

    /// The cached copy was uploaded over its object, which now has this ETag and
    /// size: recorded, so the next scan doesn't take the object for changed.
    /// `writes`: what `files.unsent` said when the copy was read to be sent. If the
    /// copy has been written again since, it's still waiting: this upload may not
    /// have had that in it.
    pub fn sent(&mut self, url: &str, etag: Option<String>, size: i64, writes: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE files SET etag = ?2, size = ?3, mtime_ns = ?4,
                    unsent = CASE WHEN unsent = ?5 THEN 0 ELSE unsent END
             WHERE path = ?1",
            params![url.as_bytes(), etag, size, now() * 1_000_000_000, writes],
        )?;
        self.emit_unsent(None)
    }

    /// A bucket object has a downloaded copy now, of this many bytes (or still has:
    /// it was used just now, or written). Its track's lists hear of it.
    pub fn downloaded(&mut self, url: &str, size: u64) -> Result<()> {
        let was: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT track_id, cached_size IS NOT NULL FROM files WHERE path = ?1",
                [url.as_bytes()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((track, was)) = was else {
            return Ok(());
        };
        self.conn.execute(
            "UPDATE files SET cached_size = ?2, cached_used = ?3 WHERE path = ?1",
            params![url.as_bytes(), size as i64, now()],
        )?;
        if was {
            return Ok(());
        }
        self.tracks_changed(&[track])
    }

    /// These bucket objects' downloaded copies have gone (removed for room, or by
    /// the user, or they weren't in the cache folder any more).
    pub fn undownloaded(&mut self, urls: &[String]) -> Result<()> {
        let mut tracks = vec![];
        for url in urls {
            let track: Option<i64> = self
                .conn
                .query_row(
                    "UPDATE files SET cached_size = NULL, cached_used = NULL
                     WHERE path = ?1 AND cached_size IS NOT NULL RETURNING track_id",
                    [url.as_bytes()],
                    |r| r.get(0),
                )
                .optional()?;
            tracks.extend(track);
        }
        if tracks.is_empty() {
            return Ok(());
        }
        self.tracks_changed(&tracks)
    }

    /// The cache folder was looked through ([`bucket::downloads::reconcile`]):
    /// these objects have copies there (of these sizes) that weren't recorded, or
    /// not at that size; those recorded as downloaded have none.
    ///
    /// [`bucket::downloads::reconcile`]: crate::core::bucket::downloads::reconcile
    pub fn set_downloads(&mut self, here: &[(String, u64)], gone: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        let mut tracks = vec![];
        for (url, size) in here {
            // (A copy that was there all along keeps when it was last used.)
            let track: Option<i64> = tx
                .query_row(
                    "UPDATE files SET cached_size = ?2, cached_used = coalesce(cached_used, ?3)
                     WHERE path = ?1 RETURNING track_id",
                    params![url.as_bytes(), *size as i64, now()],
                    |r| r.get(0),
                )
                .optional()?;
            tracks.extend(track);
        }
        tx.commit()?;
        if !tracks.is_empty() {
            self.tracks_changed(&tracks)?;
        }
        self.undownloaded(gone)
    }

    /// An upload was given up on (the object changed in its bucket, or there's no
    /// copy here to send any more): the bucket's copy stays as it is, and nothing is
    /// waiting for it.
    pub fn drop_unsent(&mut self, url: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE files SET unsent = 0 WHERE path = ?1",
            [url.as_bytes()],
        )?;
        self.emit_unsent(None)
    }

    /// Say what's waiting to be uploaded, if that changed (or a copy was `written`,
    /// which starts its wait again even when it was waiting already). A scan asks
    /// after every batch it records, and mostly nothing has.
    fn emit_unsent(&mut self, written: Option<Written>) -> Result<()> {
        let all = read::unsent(&self.conn)?;
        if written.is_none() && self.unsent.as_ref() == Some(&all) {
            return Ok(());
        }
        self.unsent = Some(all.clone());
        self.emit(StoreEvent::Unsent { all, written });
        Ok(())
    }

    /// A bucket source was listed: `found` is every audio object under `root` (its
    /// URL, `s3://bucket/prefix`), as (URL, key). The ones known that weren't found
    /// are marked missing (not deleted); ones found again aren't any more; and every
    /// one found is linked to the source.
    pub fn bucket_listed(
        &mut self,
        source: SourceId,
        root: &str,
        found: &[(String, String)],
    ) -> Result<()> {
        let t = now();
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS seen(path BLOB PRIMARY KEY); DELETE FROM seen;",
        )?;
        {
            let mut st = tx.prepare("INSERT OR IGNORE INTO seen(path) VALUES (?1)")?;
            let mut link = tx.prepare(
                "INSERT OR IGNORE INTO track_sources(source_id, external_id, track_id, synced_at)
                 SELECT ?1, ?2, track_id, ?3 FROM files WHERE path = ?4",
            )?;
            for (url, key) in found {
                st.execute([url.as_bytes()])?;
                link.execute(params![source, key, t, url.as_bytes()])?;
            }
        }
        let prefix = format!("{}/", root.trim_end_matches('/')).into_bytes();
        tx.execute(
            "UPDATE files SET missing_since = NULL
             WHERE missing_since IS NOT NULL AND path IN (SELECT path FROM seen)",
            [],
        )?;
        tx.execute(
            "UPDATE files SET missing_since = ?1
             WHERE missing_since IS NULL AND substr(path, 1, ?2) = ?3
               AND path NOT IN (SELECT path FROM seen)",
            params![t, prefix.len() as i64, prefix],
        )?;
        tx.commit()?;
        self.emit_library()
    }

    pub fn update_source(&mut self, s: &Source) -> Result<()> {
        let config = serde_json::to_string(&s.config).expect("config serialises");
        let n = self.conn.execute(
            "UPDATE sources SET name = ?2, location = ?3, config = ?4, enabled = ?5
             WHERE id = ?1",
            params![
                s.id,
                s.name,
                s.location.as_deref().map(path_bytes),
                config,
                s.enabled
            ],
        )?;
        if n == 0 {
            return Err(StoreError::Refused("no such source"));
        }
        self.emit_sources()?;
        self.emit_library()
    }

    /// A folder or added library goes, with its links and what it said about tracks'
    /// metadata; the tracks stay in the database (keeping their analysis), unlisted
    /// unless another source has them. A program's library is switched off instead.
    pub fn remove_source(&mut self, id: SourceId) -> Result<()> {
        let Some(s) = read::sources(&self.conn)?.into_iter().find(|s| s.id == id) else {
            return Ok(());
        };
        let tx = self.conn.transaction()?;
        if s.kind.is_program() {
            tx.execute("UPDATE sources SET enabled = 0 WHERE id = ?1", [id])?;
        } else {
            let meta = format!("source:{id}");
            let touched: Vec<i64> = tx
                .prepare("SELECT DISTINCT track_id FROM track_meta WHERE source = ?1")?
                .query_map([&meta], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            tx.execute("DELETE FROM track_meta WHERE source = ?1", [&meta])?;
            for t in touched {
                reindex(&tx, t)?;
            }
            tx.execute("DELETE FROM sources WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        self.emit_sources()?;
        self.emit_library()
    }
}

/// What the tags of the file at `path` say, as recorded (`track_meta` source 'tag'):
/// field → value. `None` if there's no such file yet.
fn tag_values(
    c: &rusqlite::Connection,
    path: &[u8],
) -> Result<Option<std::collections::HashMap<String, String>>> {
    use rusqlite::OptionalExtension;
    let track: Option<i64> = c
        .query_row("SELECT track_id FROM files WHERE path = ?1", [path], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(track) = track else {
        return Ok(None);
    };
    let mut st = c.prepare_cached(
        "SELECT field, value FROM track_meta WHERE track_id = ?1 AND source = 'tag'",
    )?;
    Ok(Some(
        st.query_map([track], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?,
    ))
}
