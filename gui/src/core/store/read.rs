//! Queries. Plain functions on a connection, so the writer and the read pool share them.

use std::collections::HashMap;
use std::path::PathBuf;

use earshot_engine::HOTCUES;
use earshot_engine::beatgrid::{Beatgrid, Constant, GridModel};
use earshot_engine::loudness::Loudness;
use earshot_engine::media::Location;
use rusqlite::{Connection, OptionalExtension, params};

use super::{
    CueKind, FlowCamera, GridSource, Result, StoreError, WAVEFORM_VERSION, bytes_path, path_bytes,
};
use crate::core::collections::{Collection, CollectionKind, FlowGraph, FlowNode, NodeId, Section};
use crate::core::query;
use crate::core::sources::{Source, SourceKind};

/// A library track as the UI sees it: metadata resolved (user > source > tag), and
/// the effective BPM (from the active grid).
#[derive(Clone, Debug, PartialEq)]
pub struct LibTrack {
    pub id: i64,
    /// Where the track is now, for showing (lossy if the name isn't UTF-8).
    pub path: String,
    /// The file name when it has no title.
    pub title: String,
    pub artist: String,
    pub duration: Option<f64>,
    /// The active grid's BPM, or `None` with no grid.
    pub bpm: Option<f64>,
    /// The BPM in the metadata (tag, or what the user typed).
    pub tag_bpm: Option<f64>,
    pub key: Option<String>,
    pub album: String,
    pub genre: String,
    pub comment: String,
    pub grid_source: Option<GridSource>,
    /// Stand-in energy (engine/src/energy.rs); only its order means anything.
    pub energy: Option<f64>,
    /// A static analysis found the tempo seems to drift.
    pub drifts: bool,
    /// The user's say on whether it needs attention (`None`: up to analysis).
    pub needs_attention: Option<bool>,
    /// 0-5 stars.
    pub rating: Option<u8>,
    pub colour: Option<u32>,
    /// Tag names, sorted.
    pub tags: Vec<String>,
    /// Times it counted as played (`plays`), in any session.
    pub plays: u32,
    /// When it last started a counted play (unix seconds).
    pub last_played: Option<i64>,
    /// Its object in a bucket (`s3://bucket/key`), if it has one: its `path` too,
    /// unless it's also a file on this computer.
    pub remote: Option<String>,
    /// That object has been downloaded (`files.cached_size`): it plays without a
    /// connection.
    pub downloaded: bool,
    /// A streaming service's track, from another library: shown, never played.
    pub stream: Option<crate::core::external::Stream>,
}

/// (track id, waveform thumbnail)
pub type Preview = (i64, Vec<u8>);

/// Metadata fields the track list needs.
/// A file is a bucket's object (its path an `s3://` URL), as SQL on `files`: the one
/// test of that in the database (outside it: `bucket::in_bucket`).
pub(super) const REMOTE: &str = "path BETWEEN x'73333a2f2f' AND x'73333a2f30'";

const LIST_FIELDS: &str = "('title', 'artist', 'album', 'genre', 'comment', 'bpm', 'key')";

/// Lower is stronger: user > import > tag.
pub(super) fn source_rank(source: &str) -> u8 {
    match source {
        "user" => 0,
        "tag" => 2,
        _ => 1,
    }
}

/// Tracks with a file that's present: every one an enabled source has (`None`), or
/// just these ids (wherever they are). A track's path is its file on this computer,
/// if it has one, before a bucket's object.
pub fn tracks(c: &Connection, ids: Option<&[i64]>) -> Result<Vec<LibTrack>> {
    let base = format!(
        "SELECT t.id, f.path, t.duration_s, t.bpm, g.source, t.rating, t.color,
                t.needs_attention
         FROM tracks t
         JOIN files f ON f.id = (SELECT id FROM files
                                 WHERE track_id = t.id AND missing_since IS NULL
                                 ORDER BY {REMOTE}, id LIMIT 1)
         LEFT JOIN beatgrids g ON g.id = t.active_grid_id
         WHERE t.deleted_at IS NULL"
    );
    type Row = (
        i64,
        Vec<u8>,
        Option<f64>,
        Option<f64>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<bool>,
    );
    let map = |r: &rusqlite::Row| -> rusqlite::Result<Row> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
        ))
    };
    let mut rows: Vec<Row> = vec![];
    // Metadata and features: (track, name) → (rank, value)
    let mut meta: HashMap<(i64, String), (u8, String)> = HashMap::new();
    let mut feats: HashMap<(i64, String), f64> = HashMap::new();
    let mut tags: HashMap<i64, Vec<String>> = HashMap::new();
    let tag_sql = "SELECT tt.track_id, g.name FROM track_tags tt JOIN tags g ON g.id = tt.tag_id";
    // Each track's object in a bucket, if it has one.
    let mut remote: HashMap<i64, (String, bool)> = HashMap::new();
    let remote_sql = format!(
        "SELECT track_id, path, cached_size IS NOT NULL FROM files
         WHERE missing_since IS NULL AND {REMOTE}"
    );
    // (count, last start) by track.
    let mut played: HashMap<i64, (u32, i64)> = HashMap::new();
    let play_sql = "SELECT track_id, count(*), max(started_at) FROM plays";
    let mut add_meta = |id: i64, field: String, source: String, value: String| {
        let rank = source_rank(&source);
        let e = meta.entry((id, field)).or_insert((u8::MAX, String::new()));
        if rank < e.0 {
            *e = (rank, value);
        }
    };
    let meta_sql = format!(
        "SELECT track_id, field, source, value FROM track_meta WHERE field IN {LIST_FIELDS}"
    );
    let feat_sql = "SELECT track_id, name, value FROM track_features
                    WHERE name IN ('energy', 'drifts', 'key_pc', 'key_minor')";
    match ids {
        None => {
            let mut st = c.prepare(&format!(
                "{base} AND EXISTS (SELECT 1 FROM track_sources ts
                                    JOIN sources s ON s.id = ts.source_id AND s.enabled
                                    WHERE ts.track_id = t.id)
                 ORDER BY f.path"
            ))?;
            rows = st
                .query_map([], map)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut st = c.prepare(&meta_sql)?;
            let mut q = st.query([])?;
            while let Some(r) = q.next()? {
                add_meta(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            }
            let mut st = c.prepare(feat_sql)?;
            let mut q = st.query([])?;
            while let Some(r) = q.next()? {
                feats.insert((r.get(0)?, r.get(1)?), r.get(2)?);
            }
            let mut st = c.prepare(tag_sql)?;
            let mut q = st.query([])?;
            while let Some(r) = q.next()? {
                tags.entry(r.get(0)?).or_default().push(r.get(1)?);
            }
            let mut st = c.prepare(&format!("{play_sql} GROUP BY track_id"))?;
            let mut q = st.query([])?;
            while let Some(r) = q.next()? {
                played.insert(r.get(0)?, (r.get(1)?, r.get(2)?));
            }
            let mut st = c.prepare(&format!("{remote_sql} ORDER BY id DESC"))?;
            let mut q = st.query([])?;
            while let Some(r) = q.next()? {
                let url: Vec<u8> = r.get(1)?;
                remote.insert(
                    r.get(0)?,
                    (String::from_utf8_lossy(&url).into_owned(), r.get(2)?),
                );
            }
        }
        Some(ids) => {
            let mut st = c.prepare_cached(&format!("{base} AND t.id = ?1"))?;
            let mut st_meta = c.prepare_cached(&format!("{meta_sql} AND track_id = ?1"))?;
            let mut st_feat = c.prepare_cached(&format!("{feat_sql} AND track_id = ?1"))?;
            let mut st_tag = c.prepare_cached(&format!("{tag_sql} WHERE tt.track_id = ?1"))?;
            let mut st_play =
                c.prepare_cached(&format!("{play_sql} WHERE track_id = ?1 GROUP BY track_id"))?;
            let mut st_remote =
                c.prepare_cached(&format!("{remote_sql} AND track_id = ?1 ORDER BY id DESC"))?;
            for &id in ids {
                rows.extend(st.query_row([id], map).optional()?);
                let mut q = st_meta.query([id])?;
                while let Some(r) = q.next()? {
                    add_meta(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                }
                let mut q = st_feat.query([id])?;
                while let Some(r) = q.next()? {
                    feats.insert((r.get(0)?, r.get(1)?), r.get(2)?);
                }
                let mut q = st_tag.query([id])?;
                while let Some(r) = q.next()? {
                    tags.entry(r.get(0)?).or_default().push(r.get(1)?);
                }
                let mut q = st_play.query([id])?;
                while let Some(r) = q.next()? {
                    played.insert(r.get(0)?, (r.get(1)?, r.get(2)?));
                }
                let mut q = st_remote.query([id])?;
                while let Some(r) = q.next()? {
                    let url: Vec<u8> = r.get(1)?;
                    remote.insert(
                        r.get(0)?,
                        (String::from_utf8_lossy(&url).into_owned(), r.get(2)?),
                    );
                }
            }
        }
    }
    Ok(rows
        .into_iter()
        .map(
            |(id, path, duration, bpm, source, rating, colour, needs_attention)| {
                let path = bytes_path(path);
                let mut take = |f: &str| {
                    meta.remove(&(id, f.to_string()))
                        .map(|(_, v)| v)
                        .filter(|v| !v.is_empty())
                };
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                LibTrack {
                    id,
                    title: take("title").unwrap_or(stem),
                    artist: take("artist").unwrap_or_default(),
                    tag_bpm: take("bpm").and_then(|b| b.trim().parse().ok()),
                    // What its tags, another library or the user says; else what
                    // analysis found.
                    key: take("key").or_else(|| {
                        let pc = feats.get(&(id, "key_pc".into()))?;
                        let minor = feats.get(&(id, "key_minor".into()))?;
                        crate::core::keys::analysed(*pc, *minor).map(crate::core::keys::key_name)
                    }),
                    album: take("album").unwrap_or_default(),
                    genre: take("genre").unwrap_or_default(),
                    comment: take("comment").unwrap_or_default(),
                    rating: rating.and_then(|r| u8::try_from(r).ok()),
                    colour: colour.and_then(|c| u32::try_from(c).ok()),
                    tags: {
                        let mut t = tags.remove(&id).unwrap_or_default();
                        t.sort();
                        t
                    },
                    duration,
                    bpm,
                    grid_source: source.as_deref().and_then(GridSource::parse),
                    energy: feats.get(&(id, "energy".into())).copied(),
                    drifts: feats.get(&(id, "drifts".into())).is_some_and(|d| *d != 0.0),
                    needs_attention,
                    plays: played.get(&id).map_or(0, |p| p.0),
                    last_played: played.get(&id).map(|p| p.1),
                    downloaded: remote.get(&id).is_some_and(|r| r.1),
                    stream: None,
                    remote: remote.remove(&id).map(|r| r.0),
                    path: path.to_string_lossy().into_owned(),
                }
            },
        )
        .collect())
}

/// `path` is `root` or inside it.
pub(super) fn under(path: &[u8], root: &[u8]) -> bool {
    let root = root.strip_suffix(b"/").unwrap_or(root);
    let root = root
        .strip_suffix(b"\\")
        .filter(|_| cfg!(windows))
        .unwrap_or(root);
    path.starts_with(root) && (path.len() == root.len() || is_separator(path[root.len()]))
}

/// A byte that separates a stored path's folders: `/`, and on Windows `\` too.
pub(super) fn is_separator(b: u8) -> bool {
    b == b'/' || (cfg!(windows) && b == b'\\')
}

/// What the paths inside the folder `root` start with: `root/`, and on Windows
/// `root\` too (for a `LIKE`-free prefix match in SQL, by `substr`).
pub(super) fn inside_prefixes(root: &[u8]) -> [Vec<u8>; 2] {
    let mut root = root.to_vec();
    while root.last().is_some_and(|&b| is_separator(b)) {
        root.pop();
    }
    let with = |sep: u8| {
        let mut p = root.clone();
        p.push(sep);
        p
    };
    [with(b'/'), with(if cfg!(windows) { b'\\' } else { b'/' })]
}

/// Every source, folders first (by path), then libraries.
pub fn sources(c: &Connection) -> Result<Vec<Source>> {
    let mut st = c.prepare_cached(
        "SELECT id, kind, name, location, config, enabled FROM sources
         ORDER BY kind != 'folder', location, id",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<Vec<u8>>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, bool>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, kind, name, location, config, enabled)| {
            Some(Source {
                id,
                kind: SourceKind::parse(&kind)?,
                name,
                location: location.map(bytes_path),
                config: serde_json::from_str(&config)
                    .inspect_err(|e| eprintln!("source {id}'s settings: {e}"))
                    .unwrap_or_default(),
                enabled,
            })
        })
        .collect())
}

/// The track a file is, if earshot has it.
pub fn track_at(c: &Connection, path: &std::path::Path) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT track_id FROM files WHERE path = ?1",
        [path_bytes(path)],
        |r| r.get(0),
    )
    .optional()?)
}

/// Where a track's audio is now: its first file that isn't missing, one on this
/// computer before a bucket's object (a track can be in both).
pub fn track_location(c: &Connection, id: i64) -> Result<Location> {
    c.query_row(
        &format!(
            "SELECT path FROM files WHERE track_id = ?1 AND missing_since IS NULL
             ORDER BY {REMOTE}, id LIMIT 1"
        ),
        [id],
        |r| r.get::<_, Vec<u8>>(0),
    )
    .optional()?
    .map(Location::from_bytes)
    .ok_or(StoreError::NoTrack(id))
}

pub fn active_grid(c: &Connection, id: i64) -> Result<Option<(i64, GridSource)>> {
    let row: Option<(i64, String)> = c
        .query_row(
            "SELECT g.id, g.source FROM tracks t JOIN beatgrids g ON g.id = t.active_grid_id
             WHERE t.id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(g, s)| Some((g, GridSource::parse(&s)?))))
}

/// The active grid's model and where it came from.
pub fn grid(c: &Connection, id: i64) -> Result<Option<(GridModel, GridSource)>> {
    type Row = (
        String,
        String,
        f64,
        Option<f64>,
        Option<i64>,
        Option<i64>,
        Option<Vec<u8>>,
    );
    let row: Option<Row> = c
        .query_row(
            "SELECT g.source, g.kind, g.bpm, g.anchor_s, g.anchor_pos, g.meter, g.beats
             FROM tracks t JOIN beatgrids g ON g.id = t.active_grid_id WHERE t.id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((source, kind, bpm, anchor, anchor_pos, meter, beats)) = row else {
        return Ok(None);
    };
    let bad = |reason: String| StoreError::BadGrid { track: id, reason };
    let source = GridSource::parse(&source).ok_or_else(|| bad(format!("source {source}")))?;
    let model = match (kind.as_str(), anchor, anchor_pos, meter, beats) {
        ("constant", Some(anchor), Some(anchor_pos), Some(meter), None) => {
            let small = |n: i64| u8::try_from(n).map_err(|_| bad(format!("bar position {n}")));
            GridModel::Constant(Constant {
                bpm,
                anchor,
                anchor_pos: small(anchor_pos)?,
                meter: small(meter)?,
            })
        }
        ("markers", None, None, None, Some(bytes)) => Beatgrid::from_bytes(&bytes)
            .map_err(|e| bad(e.to_string()))?
            .model(),
        _ => return Err(bad(format!("a {kind} grid with the wrong columns set"))),
    };
    Ok(Some((model, source)))
}

pub(super) fn waveform_params(bins_per_s: f64) -> String {
    format!("bins_per_s={bins_per_s}")
}

pub fn waveform(c: &Connection, id: i64, bins_per_s: f64) -> Result<Option<Vec<u8>>> {
    Ok(c.query_row(
        "SELECT data FROM blobs WHERE track_id = ?1 AND kind = 'waveform'
           AND format_version = ?2 AND params = ?3",
        params![id, WAVEFORM_VERSION, waveform_params(bins_per_s)],
        |r| r.get(0),
    )
    .optional()?)
}

/// Thumbnails for these tracks, or every track.
pub fn previews(c: &Connection, ids: Option<&[i64]>) -> Result<Vec<Preview>> {
    let sql = "SELECT track_id, data FROM blobs
               WHERE kind = 'waveform_preview' AND format_version = ?1";
    let map = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?));
    Ok(match ids {
        None => c
            .prepare(sql)?
            .query_map([WAVEFORM_VERSION], map)?
            .collect::<rusqlite::Result<_>>()?,
        Some(ids) => {
            let mut st = c.prepare_cached(&format!("{sql} AND track_id = ?2"))?;
            let mut out = vec![];
            for &id in ids {
                out.extend(
                    st.query_row(params![WAVEFORM_VERSION, id], map)
                        .optional()?,
                );
            }
            out
        }
    })
}

pub fn feature(c: &Connection, id: i64, name: &str) -> Result<Option<f64>> {
    Ok(c.query_row(
        "SELECT value FROM track_features WHERE track_id = ?1 AND name = ?2",
        params![id, name],
        |r| r.get(0),
    )
    .optional()?)
}

/// The key analysis found for a track (`track_features` key_pc, key_minor), if it
/// has.
pub fn analysed_key(c: &Connection, id: i64) -> Result<Option<crate::core::keys::Camelot>> {
    let (Some(pc), Some(minor)) = (feature(c, id, "key_pc")?, feature(c, id, "key_minor")?) else {
        return Ok(None);
    };
    Ok(crate::core::keys::analysed(pc, minor))
}

/// Where analysis found the track's beats start (s), if it has (grid analyser 3 on).
pub fn first_beat(c: &Connection, id: i64) -> Result<Option<f64>> {
    feature(c, id, "first_beat")
}

pub fn loudness(c: &Connection, id: i64) -> Result<Option<Loudness>> {
    Ok(match (feature(c, id, "lufs")?, feature(c, id, "peak")?) {
        (Some(lufs), Some(peak)) => Some(Loudness { lufs, peak }),
        _ => None,
    })
}

// ---- cues --------------------------------------------------------------------------

/// A memory cue (a point) or memory loop (with an end), as Rekordbox has them.
#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    pub id: i64,
    pub start: f64,
    pub end: Option<f64>,
    pub label: Option<String>,
    /// 0xRRGGBB; `None` shows the default for a cue or a loop.
    pub color: Option<u32>,
    /// The track's active loop: it turns itself on when played onto.
    pub active: bool,
}

/// What the UI shows of a track's cues besides the hot cue times (those go to the
/// engine on load): the hot cue labels by pad, and the memory cues and loops.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackCues {
    pub hot_labels: [Option<String>; HOTCUES],
    pub memories: Vec<Memory>,
}

/// A track's main cue (seconds), if one was saved.
pub fn main_cue(c: &Connection, track: i64) -> Result<Option<f64>> {
    Ok(c.query_row(
        "SELECT start_s FROM cues WHERE track_id = ?1 AND kind = ?2",
        params![track, CueKind::Main.as_i64()],
        |r| r.get(0),
    )
    .optional()?)
}

pub fn hotcues(c: &Connection, track: i64) -> Result<[Option<f64>; HOTCUES]> {
    let mut out = [None; HOTCUES];
    let mut st =
        c.prepare_cached("SELECT slot, start_s FROM cues WHERE track_id = ?1 AND kind = ?2")?;
    let rows = st.query_map(params![track, CueKind::Hot.as_i64()], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
    })?;
    for row in rows {
        let (slot, t) = row?;
        if let Some(h) = usize::try_from(slot).ok().and_then(|s| out.get_mut(s)) {
            *h = Some(t);
        }
    }
    Ok(out)
}

/// A track's hot cue labels, by pad.
pub fn hot_labels(c: &Connection, track: i64) -> Result<[Option<String>; HOTCUES]> {
    let mut out: [Option<String>; HOTCUES] = Default::default();
    let mut st = c.prepare_cached(
        "SELECT slot, label FROM cues WHERE track_id = ?1 AND kind = ?2 AND label IS NOT NULL",
    )?;
    let rows = st.query_map(params![track, CueKind::Hot.as_i64()], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (slot, label) = row?;
        if let Some(h) = usize::try_from(slot).ok().and_then(|s| out.get_mut(s)) {
            *h = Some(label);
        }
    }
    Ok(out)
}

/// A track's memory cues and loops, in order through the track.
pub fn memories(c: &Connection, track: i64) -> Result<Vec<Memory>> {
    let mut st = c.prepare_cached(
        "SELECT id, start_s, end_s, label, color, active FROM cues
         WHERE track_id = ?1 AND kind IN (?2, ?3)
         ORDER BY start_s, end_s",
    )?;
    let rows = st.query_map(
        params![track, CueKind::Memory.as_i64(), CueKind::Loop.as_i64()],
        |r| {
            Ok(Memory {
                id: r.get(0)?,
                start: r.get(1)?,
                end: r.get(2)?,
                label: r.get(3)?,
                color: r.get(4)?,
                active: r.get(5)?,
            })
        },
    )?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// A saved cue of any kind, as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct CueRow {
    pub kind: CueKind,
    /// A hot cue's pad.
    pub slot: Option<u8>,
    pub start: f64,
    pub end: Option<f64>,
    pub label: Option<String>,
    /// 0xRRGGBB.
    pub color: Option<u32>,
}

/// Every cue a track has: hot cues, memory cues and loops, in order through it. Not
/// the main cue: it's earshot's own, and isn't exported.
pub fn all_cues(c: &Connection, track: i64) -> Result<Vec<CueRow>> {
    let mut st = c.prepare_cached(
        "SELECT kind, slot, start_s, end_s, label, color FROM cues
         WHERE track_id = ?1 ORDER BY start_s, end_s",
    )?;
    let rows = st.query_map([track], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<i64>>(1)?,
            CueRow {
                kind: CueKind::Hot,
                slot: None,
                start: r.get(2)?,
                end: r.get(3)?,
                label: r.get(4)?,
                color: r.get(5)?,
            },
        ))
    })?;
    let mut out = vec![];
    for row in rows {
        let (kind, slot, mut cue) = row?;
        let Some(kind) = [CueKind::Hot, CueKind::Memory, CueKind::Loop]
            .into_iter()
            .find(|k| k.as_i64() == kind)
        else {
            continue;
        };
        cue.kind = kind;
        cue.slot = slot.and_then(|s| u8::try_from(s).ok());
        out.push(cue);
    }
    Ok(out)
}

pub fn cues(c: &Connection, track: i64) -> Result<TrackCues> {
    Ok(TrackCues {
        hot_labels: hot_labels(c, track)?,
        memories: memories(c, track)?,
    })
}

pub fn track_files_without_hash(c: &Connection, track: i64) -> Result<Vec<(i64, Location)>> {
    let mut st = c.prepare(
        "SELECT id, path FROM files
         WHERE track_id = ?1 AND content_hash IS NULL AND missing_since IS NULL ORDER BY id",
    )?;
    Ok(st
        .query_map([track], |r| {
            Ok((r.get(0)?, Location::from_bytes(r.get(1)?)))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn files_without_hash(c: &Connection) -> Result<Vec<(i64, Location)>> {
    let mut st = c.prepare(
        "SELECT id, path FROM files WHERE content_hash IS NULL AND missing_since IS NULL
         ORDER BY id",
    )?;
    Ok(st
        .query_map([], |r| Ok((r.get(0)?, Location::from_bytes(r.get(1)?))))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The objects known under a bucket source's URL (`s3://bucket/prefix`): each one's
/// URL → (size, ETag), as its bucket listed it last. Ones marked missing aren't
/// known: found again, they're read again.
pub fn objects(c: &Connection, root: &str) -> Result<HashMap<String, (i64, Option<String>)>> {
    let prefix = format!("{}/", root.trim_end_matches('/')).into_bytes();
    let mut st = c.prepare(
        "SELECT path, size, etag FROM files
         WHERE substr(path, 1, ?1) = ?2 AND missing_since IS NULL",
    )?;
    Ok(st
        .query_map(params![prefix.len() as i64, prefix], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, (r.get(1)?, r.get(2)?)))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(path, stamp)| (String::from_utf8_lossy(&path).into_owned(), stamp))
        .collect())
}

/// The bucket objects with changes not uploaded yet (`files.unsent`): their URLs.
pub fn unsent(c: &Connection) -> Result<Vec<String>> {
    let mut st = c.prepare(
        "SELECT path FROM files WHERE unsent != 0 AND missing_since IS NULL ORDER BY path",
    )?;
    Ok(st
        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|p| String::from_utf8_lossy(&p).into_owned())
        .collect())
}

/// A bucket object's downloaded copy (`files.cached_size`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    /// Bytes.
    pub size: u64,
    /// Its copy has changes the bucket hasn't got yet: never removed for room.
    pub unsent: bool,
}

/// The bucket objects that are downloaded, the copy used least recently first: the
/// order they go in when the cache is over its limit.
pub fn downloads(c: &Connection) -> Result<Vec<Download>> {
    let mut st = c.prepare(
        "SELECT path, cached_size, unsent != 0 FROM files
         WHERE cached_size IS NOT NULL ORDER BY cached_used, id",
    )?;
    Ok(st
        .query_map([], |r| {
            Ok(Download {
                url: String::from_utf8_lossy(&r.get::<_, Vec<u8>>(0)?).into_owned(),
                size: r.get::<_, i64>(1)?.max(0) as u64,
                unsent: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Every bucket object's URL (of a file that's present).
pub fn object_urls(c: &Connection) -> Result<Vec<String>> {
    let mut st = c.prepare(&format!(
        "SELECT path FROM files WHERE missing_since IS NULL AND {REMOTE}"
    ))?;
    Ok(st
        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|p| String::from_utf8_lossy(&p).into_owned())
        .collect())
}

/// A bucket object, as the library last saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectRow {
    pub track: i64,
    pub etag: Option<String>,
    pub hash: Option<[u8; 32]>,
    /// Its cached copy has changes the bucket hasn't got yet, if this isn't 0: how
    /// many times it has been written since the bucket last had it (`files.unsent`).
    pub unsent: i64,
}

pub fn object(c: &Connection, url: &str) -> Result<Option<ObjectRow>> {
    Ok(c.query_row(
        "SELECT track_id, etag, content_hash, unsent FROM files
         WHERE path = ?1 AND missing_since IS NULL",
        [url.as_bytes()],
        |r| {
            let hash: Option<Vec<u8>> = r.get(2)?;
            Ok(ObjectRow {
                track: r.get(0)?,
                etag: r.get(1)?,
                hash: hash.and_then(|h| h.try_into().ok()),
                unsent: r.get(3)?,
            })
        },
    )
    .optional()?)
}

/// A file of earshot's with this audio (`core::hash`), that's still there.
pub fn file_with_hash(c: &Connection, hash: &[u8]) -> Result<Option<PathBuf>> {
    let path: Option<Vec<u8>> = c
        .query_row(
            "SELECT path FROM files WHERE content_hash = ?1 AND missing_since IS NULL LIMIT 1",
            [hash],
            |r| r.get(0),
        )
        .optional()?;
    Ok(path.map(bytes_path).filter(|p| p.is_file()))
}

pub fn file_cache(
    c: &Connection,
    (path, size, mtime): &crate::core::outside::FileKey,
) -> Result<Option<(Vec<u8>, Loudness)>> {
    Ok(c.query_row(
        "SELECT waveform, lufs, peak FROM file_cache
         WHERE path = ?1 AND size = ?2 AND mtime_ns = ?3",
        params![path_bytes(path), *size as i64, mtime],
        |r| {
            Ok((
                r.get(0)?,
                Loudness {
                    lufs: r.get(1)?,
                    peak: r.get(2)?,
                },
            ))
        },
    )
    .optional()?)
}

pub fn known_files(c: &Connection) -> Result<HashMap<Vec<u8>, (i64, i64)>> {
    let mut st = c.prepare("SELECT path, size, mtime_ns FROM files")?;
    Ok(st
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?)
}

#[allow(dead_code)] // library management API, not wired to the UI yet (tests use it)
pub fn search(c: &Connection, query: &str) -> Result<Vec<i64>> {
    let mut st = c.prepare_cached(
        "SELECT rowid FROM track_search WHERE track_search MATCH ?1 ORDER BY rank",
    )?;
    Ok(st
        .query_map([query], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Groups of tracks in the library (not removed) with a file of the same audio.
pub fn duplicates(c: &Connection) -> Result<Vec<Vec<i64>>> {
    let mut st = c.prepare(
        "SELECT group_concat(DISTINCT f.track_id) FROM files f
         JOIN tracks t ON t.id = f.track_id
         WHERE f.content_hash IS NOT NULL AND f.missing_since IS NULL
           AND t.deleted_at IS NULL
         GROUP BY f.content_hash HAVING count(DISTINCT f.track_id) > 1
         ORDER BY min(f.track_id)",
    )?;
    let groups = st
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(groups
        .into_iter()
        .map(|g| {
            let mut ids: Vec<i64> = g.split(',').filter_map(|s| s.parse().ok()).collect();
            ids.sort();
            ids
        })
        .collect())
}

// ---- collections ----------------------------------------------------------------------

/// Every collection, sorted by name, with its tracks (see [`Collection::tracks`]).
pub fn collections(c: &Connection) -> Result<Vec<Collection>> {
    // All members at once, rather than a query per collection.
    let mut tracks: HashMap<i64, Vec<i64>> = HashMap::new();
    for sql in [
        "SELECT collection_id, track_id FROM crate_tracks ORDER BY collection_id, added_at, track_id",
        "SELECT collection_id, track_id FROM playlist_entries ORDER BY collection_id, position",
        "SELECT collection_id, track_id FROM flow_nodes ORDER BY collection_id, id",
    ] {
        let mut st = c.prepare(sql)?;
        let mut q = st.query([])?;
        while let Some(r) = q.next()? {
            tracks.entry(r.get(0)?).or_default().push(r.get(1)?);
        }
    }
    type Graph = (Vec<FlowNode>, Vec<(NodeId, NodeId)>);
    let mut graphs: HashMap<i64, Graph> = HashMap::new();
    let mut st = c.prepare("SELECT collection_id, id, track_id FROM flow_nodes")?;
    let mut q = st.query([])?;
    while let Some(r) = q.next()? {
        graphs.entry(r.get(0)?).or_default().0.push(FlowNode {
            id: r.get::<_, i64>(1)? as NodeId,
            track: r.get(2)?,
            x: 0.0,
            y: 0.0,
        });
    }
    let mut st = c.prepare("SELECT collection_id, from_node, to_node FROM flow_edges")?;
    let mut q = st.query([])?;
    while let Some(r) = q.next()? {
        graphs
            .entry(r.get(0)?)
            .or_default()
            .1
            .push((r.get::<_, i64>(1)? as NodeId, r.get::<_, i64>(2)? as NodeId));
    }
    let mut st = c.prepare(
        "SELECT id, parent_id, kind, name, query, source_flow_id, section FROM collections
         ORDER BY name COLLATE NOCASE, id",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get(1)?,
                r.get::<_, String>(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, parent, kind, name, query, source_flow, section)| {
            let kind = CollectionKind::parse(&kind)?;
            let section = Section::parse(&section)?;
            let linear = kind == CollectionKind::Flow
                && graphs
                    .remove(&id)
                    .is_none_or(|(n, e)| FlowGraph::new(n, e).linear_order().is_some());
            Some(Collection {
                id,
                parent,
                kind,
                section,
                name,
                tracks: tracks.remove(&id).unwrap_or_default(),
                query,
                source_flow,
                linear,
            })
        })
        .collect())
}

pub fn kind(c: &Connection, id: i64) -> Result<Option<CollectionKind>> {
    let k: Option<String> = c
        .query_row("SELECT kind FROM collections WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(k.as_deref().and_then(CollectionKind::parse))
}

/// A collection's kind and the tree it's in.
pub fn kind_and_section(c: &Connection, id: i64) -> Result<Option<(CollectionKind, Section)>> {
    let k: Option<(String, String)> = c
        .query_row(
            "SELECT kind, section FROM collections WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(k.and_then(|(k, s)| Some((CollectionKind::parse(&k)?, Section::parse(&s)?))))
}

pub fn flow_graph(c: &Connection, id: i64) -> Result<FlowGraph> {
    let mut st = c.prepare_cached(
        "SELECT id, track_id, x, y FROM flow_nodes WHERE collection_id = ?1 ORDER BY id",
    )?;
    let nodes = st
        .query_map([id], |r| {
            Ok(FlowNode {
                id: r.get::<_, i64>(0)? as NodeId,
                track: r.get(1)?,
                x: r.get::<_, f64>(2)? as f32,
                y: r.get::<_, f64>(3)? as f32,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut st = c.prepare_cached(
        "SELECT from_node, to_node FROM flow_edges WHERE collection_id = ?1
         ORDER BY from_node, to_node",
    )?;
    let edges = st
        .query_map([id], |r| {
            Ok((r.get::<_, i64>(0)? as NodeId, r.get::<_, i64>(1)? as NodeId))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(FlowGraph::new(nodes, edges))
}

/// A Flow's name and graph, or `None` if there's no such Flow.
pub fn flow(c: &Connection, id: i64) -> Result<Option<(i64, String, FlowGraph)>> {
    let name: Option<String> = c
        .query_row(
            "SELECT name FROM collections WHERE id = ?1 AND kind = 'flow'",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(name) = name else { return Ok(None) };
    Ok(Some((id, name, flow_graph(c, id)?)))
}

/// The library's vectors from one embedding model (of these tracks, or all): a
/// removed track's are left out, and so is a blob that isn't whole floats of its
/// `dim`.
pub fn embeddings(
    c: &Connection,
    model: &str,
    tracks: Option<&[i64]>,
) -> Result<Vec<(i64, Vec<f32>)>> {
    let sql = "SELECT e.track_id, e.dim, e.vector FROM embeddings e
               JOIN tracks t ON t.id = e.track_id
               WHERE e.model = ?1 AND t.deleted_at IS NULL";
    let decode = |r: &rusqlite::Row| -> rusqlite::Result<Option<(i64, Vec<f32>)>> {
        let (id, dim, blob): (i64, i64, Vec<u8>) = (r.get(0)?, r.get(1)?, r.get(2)?);
        Ok(crate::core::embeddings::from_blob(&blob)
            .filter(|v| v.len() as i64 == dim)
            .map(|v| (id, v)))
    };
    let mut out = vec![];
    match tracks {
        None => {
            for row in c.prepare(sql)?.query_map([model], decode)? {
                out.extend(row?);
            }
        }
        Some(ids) => {
            let mut st = c.prepare_cached(&format!("{sql} AND e.track_id = ?2"))?;
            for &id in ids {
                for row in st.query_map(params![model, id], decode)? {
                    out.extend(row?);
                }
            }
        }
    }
    Ok(out)
}

/// Where a Flow's canvas was looking, if that was saved (and reads as a camera).
pub fn flow_camera(c: &Connection, id: i64) -> Result<Option<FlowCamera>> {
    let json: Option<String> = c
        .query_row(
            "SELECT view_state FROM collections WHERE id = ?1 AND kind = 'flow'",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(json.and_then(|j| {
        serde_json::from_str(&j)
            .inspect_err(|e| eprintln!("Flow {id}'s camera: {e}"))
            .ok()
    }))
}

/// The tracks of any collection: a crate's, a playlist's in order, a Flow's cards'
/// (in card order), or what a smart playlist's query finds (in the database, by
/// `query::to_sql`).
pub fn collection_tracks(c: &Connection, id: i64) -> Result<Vec<i64>> {
    let row: Option<(String, Option<String>)> = c
        .query_row(
            "SELECT kind, query FROM collections WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((kind, q)) = row else {
        return Err(StoreError::NoCollection(id));
    };
    let sql = match CollectionKind::parse(&kind) {
        Some(CollectionKind::Smart) => {
            let q = query::parse(q.as_deref().unwrap_or(""))
                .map_err(|e| StoreError::BadQuery(e.to_string()))?;
            let (sql, args) = query::to_sql(&q);
            let mut st = c.prepare(&sql)?;
            return Ok(st
                .query_map(rusqlite::params_from_iter(args), |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?);
        }
        Some(CollectionKind::Crate) => {
            "SELECT track_id FROM crate_tracks WHERE collection_id = ?1 ORDER BY added_at, track_id"
        }
        Some(CollectionKind::Playlist) => {
            "SELECT track_id FROM playlist_entries WHERE collection_id = ?1 ORDER BY position"
        }
        Some(CollectionKind::Flow) => {
            "SELECT track_id FROM flow_nodes WHERE collection_id = ?1 ORDER BY id"
        }
        _ => return Ok(vec![]),
    };
    let mut st = c.prepare_cached(sql)?;
    Ok(st
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// For tests and debugging: the path of a file row.
#[allow(dead_code)]
pub fn file_path(c: &Connection, file: i64) -> Result<PathBuf> {
    let b: Vec<u8> = c.query_row("SELECT path FROM files WHERE id = ?1", [file], |r| r.get(0))?;
    Ok(bytes_path(b))
}

// ---- analysis results and jobs ---------------------------------------------------------

/// A saved analyser result, as far as staleness goes.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultState {
    pub analyser: String,
    pub version: u32,
    pub failed: bool,
    /// Made from the audio the track has now (or one side's hash isn't known yet).
    pub same_audio: bool,
}

/// `r` (an `analysis_results` row) was made from the audio its track has now, as far
/// as anyone knows: a hash missing on either side counts as the same.
const SAME_AUDIO: &str = "(r.content_hash IS NULL
   OR NOT EXISTS (SELECT 1 FROM files f WHERE f.track_id = r.track_id
                  AND f.missing_since IS NULL AND f.content_hash IS NOT NULL)
   OR EXISTS (SELECT 1 FROM files f WHERE f.track_id = r.track_id
              AND f.missing_since IS NULL AND f.content_hash = r.content_hash))";

pub fn analysis_results(c: &Connection, track: i64) -> Result<Vec<ResultState>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT r.analyser, r.version, r.error IS NOT NULL, {SAME_AUDIO}
         FROM analysis_results r WHERE r.track_id = ?1"
    ))?;
    Ok(st
        .query_map([track], |r| {
            Ok(ResultState {
                analyser: r.get(0)?,
                version: r.get(1)?,
                failed: r.get(2)?,
                same_audio: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Present tracks whose result from `analyser` is missing, failed, older than
/// `version`, or from other audio.
pub fn stale_tracks(c: &Connection, analyser: &str, version: u32) -> Result<Vec<i64>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT t.id FROM tracks t
         WHERE t.deleted_at IS NULL
           AND EXISTS (SELECT 1 FROM files f WHERE f.track_id = t.id AND f.missing_since IS NULL)
           AND NOT EXISTS (SELECT 1 FROM analysis_results r
                           WHERE r.track_id = t.id AND r.analyser = ?1 AND r.version >= ?2
                             AND r.error IS NULL AND {SAME_AUDIO})
         ORDER BY t.id"
    ))?;
    Ok(st
        .query_map(params![analyser, version], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// One queued analysis job (a `jobs` row).
#[derive(Clone, Debug, PartialEq)]
pub struct JobRow {
    pub track: i64,
    /// The analyser's name (the row's kind is [`JOB_PREFIX`] + it).
    pub analyser: String,
    /// missing | stale | force
    pub want: String,
    /// The grid mode.
    pub params: Option<String>,
}

pub const JOB_PREFIX: &str = "analyse:";

/// The analysis queue as it was saved, oldest first.
pub fn queued_jobs(c: &Connection) -> Result<Vec<JobRow>> {
    let mut st = c.prepare(
        "SELECT track_id, substr(kind, length(?1) + 1), coalesce(want, 'missing'), params
         FROM jobs WHERE kind LIKE ?1 || '%' AND track_id IS NOT NULL ORDER BY id",
    )?;
    Ok(st
        .query_map([JOB_PREFIX], |r| {
            Ok(JobRow {
                track: r.get(0)?,
                analyser: r.get(1)?,
                want: r.get(2)?,
                params: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// One saved play (a `plays` row): a track that played for at least
/// `history::PLAYED_AFTER` on a deck.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
pub struct Play {
    pub session: i64,
    pub track: i64,
    /// The deck, 0-based.
    pub deck: usize,
    /// Unix seconds.
    pub started_at: i64,
    /// When it stopped, if it's known to have.
    pub ended_at: Option<i64>,
}

/// Every saved play, oldest first.
#[cfg_attr(not(test), allow(dead_code))] // the app reads them by session (`sessions`)
pub fn plays(c: &Connection) -> Result<Vec<Play>> {
    let mut st = c.prepare(
        "SELECT session_id, track_id, deck, started_at, ended_at FROM plays
         ORDER BY started_at, rowid",
    )?;
    Ok(st
        .query_map([], |r| {
            Ok(Play {
                session: r.get(0)?,
                track: r.get(1)?,
                deck: r.get::<_, i64>(2)? as usize,
                started_at: r.get(3)?,
                ended_at: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// One run of the app that played something, for the History view.
#[derive(Clone, Debug, PartialEq)]
pub struct PlaySession {
    pub id: i64,
    /// When it started, in local time ("2026-10-13 21:04").
    pub label: String,
    /// What counted as played, in the order it started (a track may repeat).
    pub tracks: Vec<i64>,
}

/// The sessions with at least one play, newest first.
pub fn sessions(c: &Connection) -> Result<Vec<PlaySession>> {
    let mut st = c.prepare(
        "SELECT s.id, strftime('%Y-%m-%d %H:%M', s.started_at, 'unixepoch', 'localtime')
         FROM sessions s WHERE EXISTS (SELECT 1 FROM plays p WHERE p.session_id = s.id)
         ORDER BY s.started_at DESC, s.id DESC",
    )?;
    let mut out: Vec<PlaySession> = st
        .query_map([], |r| {
            Ok(PlaySession {
                id: r.get(0)?,
                label: r.get(1)?,
                tracks: vec![],
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let at: HashMap<i64, usize> = out.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let mut st = c.prepare("SELECT session_id, track_id FROM plays ORDER BY started_at, rowid")?;
    let mut q = st.query([])?;
    while let Some(r) = q.next()? {
        if let Some(&i) = at.get(&r.get::<_, i64>(0)?) {
            out[i].tracks.push(r.get(1)?);
        }
    }
    Ok(out)
}

/// One metadata field of a track as each source has it, strongest first
/// (user > import > tag): (source, value).
pub type Sources = Vec<(String, String)>;

/// What each source says for these tracks' `track_meta` fields: track → field →
/// sources. Fields no source has are left out.
pub fn meta_sources(c: &Connection, ids: &[i64]) -> Result<HashMap<i64, HashMap<String, Sources>>> {
    let mut st =
        c.prepare_cached("SELECT field, source, value FROM track_meta WHERE track_id = ?1")?;
    let mut out: HashMap<i64, HashMap<String, Sources>> = HashMap::new();
    for &id in ids {
        let fields = out.entry(id).or_default();
        let mut q = st.query([id])?;
        while let Some(r) = q.next()? {
            fields
                .entry(r.get(0)?)
                .or_default()
                .push((r.get(1)?, r.get(2)?));
        }
        for s in fields.values_mut() {
            s.sort_by_key(|(source, _)| source_rank(source));
        }
    }
    Ok(out)
}

pub fn setting(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?,
    )
}
