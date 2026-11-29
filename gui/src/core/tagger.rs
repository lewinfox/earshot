//! Keeps a track's file saying what earshot shows: its BPM, key, title, artist, album
//! and genre, written into the file's tags as they change (analysis, a grid fixed by
//! hand, the metadata editor, an undo), without asking.
//!
//! - Only files that can be written: a read-only file is left as it is.
//! - A bucket's track is written in its downloaded copy, once its audio has been
//!   hashed, if the user lets earshot change the bucket (`S3Config::writable`); the
//!   copy is then uploaded over the object (`bucket::sync`). Its audio hash is
//!   stamped into it too (`TXXX:AUDIO_SHA256`, in an MP3's or AAC's tags), so
//!   another computer knows the track without downloading it. One that isn't
//!   downloaded, or whose bucket isn't to be changed, is left as it is.
//! - An Ogg file is left as it is: earshot knows a track by a hash of its audio,
//!   which for Ogg takes in the tags.
//! - A file that has changed since the library last looked at it is left for the
//!   next scan: what earshot shows may be older than what's in it.
//! - A BPM or key is never cleared: a track with none keeps what its tags say. A
//!   title, artist, album or genre that earshot has no value for is taken out (it
//!   can only be one earshot wrote, since undone).
//! - The comment isn't written (nor read from the file).
//! - Only what differs is written, and a tag that already reads as the same key
//!   ("Am" for 8A) is left alone.
//!
//! The file is never changed in place. A copy next to it (hidden, so a scan doesn't
//! pick it up) gets the tags, its audio is checked to be the same, byte for byte
//! ([`hash::content_hash`]), and it then takes the file's place in one step. So
//! whatever is reading the file keeps reading the old one, and stopping halfway
//! leaves the file as it was. The Store is told the file's new size and time
//! (`Writer::retagged`), so the next scan doesn't take it for a changed file.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use earshot_engine::decode::{self, TrackTags};
use earshot_engine::media::Location;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType};
use lofty::id3::v2::{
    ExtendedTextFrame, Frame, FrameId, Id3v2Tag, Id3v2Version, TextInformationFrame,
};
use lofty::mp4::{Atom, AtomData, AtomIdent};
use lofty::ogg::tag::VorbisComments;
use lofty::probe::Probe;
use lofty::{TextEncoding, aac, flac, iff, mp4, mpeg};

use super::background::{self, Mailbox};
use super::bucket::sync;
use super::hash;
use super::keys::{Camelot, key_name, parse_key};
use super::library::{idle_priority, stamp};
use super::store::{LibTrack, Sources, Store};

/// Where to send the tracks (their ids) that changed ([`start`]).
pub type Tagger = Mailbox<Vec<i64>>;

/// What to put in a file's tags; `None` leaves that tag as it is, and empty text
/// takes it out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    pub bpm: Option<f64>,
    pub key: Option<Camelot>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
    /// The file's audio hash, to stamp into its ID3 tags (`hash::AUDIO_HASH`).
    pub stamp: Option<hash::Hash>,
}

impl Wanted {
    fn is_empty(&self) -> bool {
        *self == Wanted::default()
    }
}

/// A background worker that writes tracks' BPM and key into their files' tags, one
/// at a time at idle priority. Send it what `StoreEvent::TracksChanged` lists: it
/// looks each track up again when it gets to it, so it writes what's shown by then.
pub fn start(store: Store) -> Tagger {
    // What was last written for each track: a format that can't hold a value as
    // it's shown (an MP4's whole-number tempo, say) isn't written again and again.
    let mut written: HashMap<i64, Wanted> = HashMap::new();
    background::serve("earshot-tags", idle_priority, move |tracks: Vec<i64>| {
        for id in tracks {
            match retag(&store, id, &mut written) {
                Ok(_) => {}
                Err(e) => eprintln!("writing track {id}'s tags: {e}"),
            }
        }
    })
}

/// Bring one track's file in line with what's shown. Returns whether it was written.
fn retag(store: &Store, id: i64, written: &mut HashMap<i64, Wanted>) -> Result<bool, String> {
    let text = |e: super::store::StoreError| e.to_string();
    // Removed since: nothing to do.
    let Ok(track) = store.reader.track(id) else {
        return Ok(false);
    };
    let Ok(at) = store.reader.track_location(id) else {
        return Ok(false);
    };
    // A bucket's object: its downloaded copy, if the bucket is one to change.
    let object = match &at {
        Location::Url(url) if sync::writable(url) => Some(url.clone()),
        Location::Url(_) => return Ok(false),
        Location::File(_) => None,
    };
    let Some(path) = at.here() else {
        return Ok(false); // not downloaded
    };
    let known = store.reader.file_hash(&at.to_bytes()).map_err(text)?;
    // Not hashed yet (it's just arrived): it's written when it has been.
    if object.is_some() && known.is_none() {
        return Ok(false);
    }
    let meta = store.reader.meta(id).map_err(text)?;
    let shown = shown(&track, &meta);
    if object.is_none() && (shown.is_empty() || written.get(&id) == Some(&shown)) {
        return Ok(false);
    }
    let file = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    if file.permissions().readonly() {
        return Ok(false);
    }
    // Changed since the library looked: the next scan's to read, not ours to write.
    // (A downloaded copy has no time of its own to go by: the cache marks its uses
    // with it.)
    if object.is_none() && store.reader.file_stamp(&path).map_err(text)? != Some(stamp(&file)) {
        return Ok(false);
    }
    let here: Location = path.as_path().into();
    let has = decode::read_tags(&here)?;
    let mut wanted = differing(&shown, &has);
    // The stamp: with whatever else is written, and for a bucket's copy by itself.
    let stampable = matches!(here.extension().as_deref(), Some("mp3" | "aac"));
    if stampable && (object.is_some() || !wanted.is_empty()) && hash::tag_hash(&here).is_none() {
        wanted.stamp = known;
    }
    if wanted.is_empty() || (object.is_some() && written.get(&id) == Some(&wanted)) {
        return Ok(false);
    }
    write(&path, &wanted)?;
    // A BPM may be written again shortly (a grid being fixed by hand): its upload
    // waits for that. Anything else goes up straight away.
    let settling = wanted.bpm.is_some();
    match object {
        Some(url) => {
            written.insert(id, wanted);
            store
                .call(move |w| w.mark_unsent(&url, settling))
                .map_err(text)?;
        }
        None => {
            written.insert(id, shown);
            let (size, mtime_ns) = stamp(&std::fs::metadata(&path).map_err(|e| e.to_string())?);
            // Before the next track: it may be this one again (an edit, then its undo).
            store
                .call(move |w| w.retagged(&path, size, mtime_ns))
                .map_err(text)?;
            // The same audio in a bucket that's to be changed: its object gets this
            // file's tags too.
            if let Some(url) = track.remote.filter(|url| sync::writable(url)) {
                store
                    .call(move |w| w.mark_unsent(&url, settling))
                    .map_err(text)?;
            }
        }
    }
    Ok(true)
}

/// What a track's tags should say: the BPM and key the track list shows, and the
/// text its strongest source has (`meta`: field → sources, strongest first). Not the
/// title a track with none is shown with (its file's name).
pub fn shown(t: &LibTrack, meta: &HashMap<String, Sources>) -> Wanted {
    let text = |field: &str| {
        let value = meta.get(field)?.first()?.1.trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    Wanted {
        bpm: match t.grid_source {
            // (A quick grid's too: it's the analysis every track gets.)
            Some(_) => t.bpm,
            // No grid: the BPM is what was typed in, or the tag's own.
            None => t.tag_bpm,
        },
        key: t.key.as_deref().and_then(parse_key),
        title: text("title"),
        artist: text("artist"),
        album: text("album"),
        genre: text("genre"),
        stamp: None,
    }
}

/// The part of `shown` the file's tags don't already say.
fn differing(shown: &Wanted, has: &TrackTags) -> Wanted {
    let text = |shown: &Option<String>, has: &Option<String>| {
        let has = has.as_deref().map(str::trim).filter(|h| !h.is_empty());
        match (shown, has) {
            (Some(s), h) => (h != Some(s)).then(|| s.clone()),
            // Nothing to show, and the file has something: out it goes.
            (None, Some(_)) => Some(String::new()),
            (None, None) => None,
        }
    };
    Wanted {
        bpm: shown
            .bpm
            .filter(|b| has.bpm.is_none_or(|h| (h - b).abs() >= 0.005)),
        key: shown
            .key
            .filter(|k| has.key.as_deref().and_then(parse_key) != Some(*k)),
        title: text(&shown.title, &has.title),
        artist: text(&shown.artist, &has.artist),
        album: text(&shown.album, &has.album),
        genre: text(&shown.genre, &has.genre),
        stamp: None,
    }
}

/// A BPM as a tag holds it: to 0.01, without trailing zeros ("128", "127.98").
pub fn bpm_text(bpm: f64) -> String {
    let s = format!("{bpm:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Write `wanted` into the tags of the file at `path`, keeping everything else in
/// them, by way of a copy that then replaces it (see the module's notes).
pub fn write(path: &Path, wanted: &Wanted) -> Result<(), String> {
    let name = path
        .file_name()
        .ok_or("not a file")?
        .to_string_lossy()
        .into_owned();
    // Hidden, and with the file's extension last: the audio hash goes by it.
    let copy = path.with_file_name(format!(".earshot-tags.{name}"));
    let done = (|| {
        std::fs::copy(path, &copy).map_err(|e| e.to_string())?;
        write_in_place(&copy, wanted)?;
        let before = hash::content_hash(&path.into()).map_err(|e| e.to_string())?;
        let after = hash::content_hash(&copy.as_path().into()).map_err(|e| e.to_string())?;
        if before != after {
            return Err("the audio would have changed; left as it was".to_string());
        }
        if wanted.stamp.is_some_and(|stamp| stamp != before) {
            return Err("the hash to stamp isn't its audio's; left as it was".to_string());
        }
        File::open(&copy)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
        std::fs::rename(&copy, path).map_err(|e| e.to_string())
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&copy);
    }
    done.map_err(|e| format!("{}: {e}", path.display()))
}

const UNWRITABLE: &str = "not a kind of audio file whose tags are written";

/// Set the tags of the file at `path`, there and then.
fn write_in_place(path: &Path, wanted: &Wanted) -> Result<(), String> {
    let kind = Probe::open(path)
        .map_err(text)?
        .guess_file_type()
        .map_err(|e| e.to_string())?
        .file_type()
        .ok_or(UNWRITABLE)?;
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let parse = ParseOptions::new().read_properties(false);
    let mut options = WriteOptions::default();
    macro_rules! id3 {
        ($file:ty) => {{
            let mut file = <$file>::read_from(&mut f, parse).map_err(text)?;
            // As it was, where it can be: 2.4 stays 2.4. Anything else, or a new
            // tag, is 2.3, which every player reads.
            let v24 = file
                .id3v2()
                .is_some_and(|t| t.original_version() == Id3v2Version::V4);
            options = options.use_id3v23(!v24);
            let mut tag = file.id3v2().cloned().unwrap_or_default();
            set_id3(&mut tag, wanted, v24);
            file.set_id3v2(tag);
            file.save_to_path(path, options).map_err(text)
        }};
    }
    match kind {
        FileType::Mpeg => id3!(mpeg::MpegFile),
        FileType::Aac => id3!(aac::AacFile),
        FileType::Aiff => id3!(iff::aiff::AiffFile),
        FileType::Wav => id3!(iff::wav::WavFile),
        FileType::Flac => {
            let mut file = flac::FlacFile::read_from(&mut f, parse).map_err(text)?;
            let mut tag = file.vorbis_comments().cloned().unwrap_or_default();
            set_vorbis(&mut tag, wanted);
            file.set_vorbis_comments(tag);
            file.save_to_path(path, options).map_err(text)
        }
        FileType::Mp4 => {
            let mut file = mp4::Mp4File::read_from(&mut f, parse).map_err(text)?;
            let mut tag = file.ilst().cloned().unwrap_or_default();
            let free = |name: &'static str| AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: name.into(),
            };
            if let Some(bpm) = wanted.bpm {
                // The tempo atom only holds whole numbers; the exact one goes in the
                // field DJ programs read.
                tag.replace_atom(Atom::new(
                    AtomIdent::Fourcc(*b"tmpo"),
                    AtomData::SignedInteger(bpm.round() as i32),
                ));
                tag.replace_atom(Atom::new(free("BPM"), AtomData::UTF8(bpm_text(bpm))));
            }
            if let Some(key) = wanted.key {
                tag.replace_atom(Atom::new(free("initialkey"), AtomData::UTF8(key_name(key))));
            }
            for (code, value) in [
                (b"\xa9nam", &wanted.title),
                (b"\xa9ART", &wanted.artist),
                (b"\xa9alb", &wanted.album),
                (b"\xa9gen", &wanted.genre),
            ] {
                let ident = AtomIdent::Fourcc(*code);
                match value.as_deref() {
                    Some("") => {
                        let _ = tag.remove(&ident).count();
                    }
                    Some(v) => tag.replace_atom(Atom::new(ident, AtomData::UTF8(v.into()))),
                    None => {}
                }
            }
            if wanted.genre.is_some() {
                // The old numbered genre would say something else.
                let _ = tag.remove(&AtomIdent::Fourcc(*b"gnre")).count();
            }
            file.set_ilst(tag);
            file.save_to_path(path, options).map_err(text)
        }
        // An Ogg file among them: its audio hash is of the whole file, tags and
        // all, so new tags would make it a different track.
        _ => Err(UNWRITABLE.into()),
    }
}

fn set_vorbis(tag: &mut VorbisComments, wanted: &Wanted) {
    if let Some(bpm) = wanted.bpm {
        tag.insert("BPM".into(), bpm_text(bpm));
    }
    if let Some(key) = wanted.key {
        // Some taggers call it KEY: one key, under the usual name.
        let _ = tag.remove("KEY").count();
        tag.insert("INITIALKEY".into(), key_name(key));
    }
    for (name, value) in [
        ("TITLE", &wanted.title),
        ("ARTIST", &wanted.artist),
        ("ALBUM", &wanted.album),
        ("GENRE", &wanted.genre),
    ] {
        match value.as_deref() {
            Some("") => {
                let _ = tag.remove(name).count();
            }
            Some(v) => tag.insert(name.into(), v.to_string()),
            None => {}
        }
    }
}

fn set_id3(tag: &mut Id3v2Tag, wanted: &Wanted, v24: bool) {
    let set = |tag: &mut Id3v2Tag, id: &'static str, text: String| {
        // Latin-1 where it will do (every ID3 version has it); else the Unicode
        // encoding the version has.
        let encoding = match (text.is_ascii(), v24) {
            (true, _) => TextEncoding::Latin1,
            (false, true) => TextEncoding::UTF8,
            (false, false) => TextEncoding::UTF16,
        };
        tag.insert(Frame::Text(TextInformationFrame::new(
            FrameId::Valid(id.into()),
            encoding,
            text,
        )));
    };
    if let Some(stamp) = &wanted.stamp {
        // As cratelib and music-sync stamp it, and `hash::tag_hash` reads it.
        tag.insert(Frame::UserText(ExtendedTextFrame::new(
            TextEncoding::Latin1,
            hash::AUDIO_HASH,
            hash::to_hex(stamp),
        )));
    }
    if let Some(bpm) = wanted.bpm {
        set(tag, "TBPM", bpm_text(bpm));
    }
    if let Some(key) = wanted.key {
        set(tag, "TKEY", key_name(key));
    }
    for (id, value) in [
        ("TIT2", &wanted.title),
        ("TPE1", &wanted.artist),
        ("TALB", &wanted.album),
        ("TCON", &wanted.genre),
    ] {
        match value.as_deref() {
            Some("") => {
                let _ = tag.remove(&FrameId::Valid(id.into())).count();
            }
            Some(v) => set(tag, id, v.to_string()),
            None => {}
        }
    }
}

/// An error with what caused it: lofty's own message only names the file type
/// ("failed to parse Mpeg file"), and the frame at fault is further down.
fn text(e: impl std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cause = c.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;

    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("earshot-tagger-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A second of a tone in the format `name`'s extension says, titled "Song", made
    /// by ffmpeg; `None` if ffmpeg isn't installed.
    fn encoded(dir: &Path, name: &str) -> Option<PathBuf> {
        let path = dir.join(name);
        let ok = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
            ])
            .args([
                "-metadata",
                "title=Song",
                "-metadata",
                "artist=Someone",
                "-y",
            ])
            .arg(&path)
            .status()
            .ok()?
            .success();
        ok.then_some(path)
    }

    fn wanted(bpm: f64, key: &str) -> Wanted {
        Wanted {
            bpm: Some(bpm),
            key: parse_key(key),
            ..Default::default()
        }
    }

    /// Every kind of file earshot plays takes a BPM and a key, reads them back, and
    /// keeps its audio and its other tags.
    /// What other programs put in a tag stays: a picture, fields earshot doesn't
    /// know, the stamped audio hash, and the ID3 version.
    #[test]
    fn keeps_the_rest_of_the_tag() {
        let d = dir("keeps");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        for (name, version) in [("v23_stamped.mp3", 3), ("v24_stamped.mp3", 4)] {
            let path = d.join(name);
            std::fs::copy(fixtures.join(name), &path).unwrap();
            let at: earshot_engine::media::Location = path.as_path().into();
            let stamped = hash::tag_hash(&at).expect("a stamped hash");
            // (The fixtures' picture: 0..=255, four times over.)
            let cover: Vec<u8> = (0..=255u8).cycle().take(1024).collect();
            write(&path, &wanted(128.0, "8A")).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(bytes[3], version, "{name}");
            assert_eq!(hash::tag_hash(&at), Some(stamped), "{name}");
            assert_eq!(hash::content_hash(&at).unwrap(), stamped, "{name}");
            let has = |text: &[u8]| bytes.windows(text.len()).any(|w| w == text);
            assert!(has(&cover) && has(b"image/png"), "{name}");
            assert!(has(b"TXXX") && has(b"TBPM") && has(b"TKEY"), "{name}");
            // "OTHER" / "not it", in the encoding it was written in or another.
            assert!(has(b"OTHER") || has(b"O\0T\0H\0E\0R"), "{name}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn says_what_differs() {
        let has = TrackTags {
            bpm: Some(128.0),
            key: Some("Am".into()),
            ..Default::default()
        };
        // The same key spelt another way is left alone.
        assert!(differing(&wanted(128.0, "8A"), &has).is_empty());
        assert_eq!(differing(&wanted(127.98, "9A"), &has), wanted(127.98, "9A"));
        assert_eq!(bpm_text(128.0), "128");
        assert_eq!(bpm_text(127.98), "127.98");
        assert_eq!(bpm_text(120.5), "120.5");
        assert_eq!(bpm_text(100.0), "100");
    }

    #[test]
    fn writes_bpm_and_key_in_every_format() {
        let d = dir("formats");
        let mut tried = 0;
        for name in ["a.mp3", "a.flac", "a.wav", "a.aiff", "a.m4a"] {
            let Some(path) = encoded(&d, name) else {
                continue;
            };
            tried += 1;
            let at: earshot_engine::media::Location = path.as_path().into();
            let audio = hash::content_hash(&at).unwrap();
            let before = decode::read_tags(&at).unwrap();
            if name != "a.wav" {
                // (ffmpeg puts a WAV's in its LIST chunk, which isn't read.)
                assert_eq!(before.title.as_deref(), Some("Song"), "{name}");
            }
            write(&path, &wanted(127.98, "8A")).unwrap_or_else(|e| panic!("{name}: {e}"));
            let tags = decode::read_tags(&at).unwrap();
            assert_eq!(tags.key.as_deref(), Some("8A"), "{name}");
            assert_eq!(tags.bpm, Some(127.98), "{name}");
            assert_eq!(tags.title, before.title, "{name}");
            assert_eq!(tags.artist, before.artist, "{name}");
            assert_eq!(hash::content_hash(&at).unwrap(), audio, "{name}");
            // Still plays.
            let (decoded, _) = decode::decode(&at).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(decoded.duration() > 0.9, "{name}");
            // And again, over its own tags, with the text.
            let all = Wanted {
                title: Some("Größe".into()),
                artist: Some("Them".into()),
                album: Some("An album".into()),
                genre: Some("House".into()),
                ..wanted(128.0, "9B")
            };
            write(&path, &all).unwrap();
            let tags = decode::read_tags(&at).unwrap();
            assert_eq!(
                (tags.bpm, tags.key.as_deref()),
                (Some(128.0), Some("9B")),
                "{name}"
            );
            assert_eq!(tags.title.as_deref(), Some("Größe"), "{name}");
            assert_eq!(tags.artist.as_deref(), Some("Them"), "{name}");
            assert_eq!(tags.album.as_deref(), Some("An album"), "{name}");
            assert_eq!(tags.genre.as_deref(), Some("House"), "{name}");
            assert!(differing(&all, &tags).is_empty(), "{name}");
            // A value earshot no longer has is taken out; the rest stays.
            let gone = Wanted {
                album: None,
                genre: None,
                ..all.clone()
            };
            let clear = differing(&gone, &tags);
            assert_eq!(clear.album.as_deref(), Some(""), "{name}");
            write(&path, &clear).unwrap();
            let tags = decode::read_tags(&at).unwrap();
            assert_eq!((&tags.album, &tags.genre), (&None, &None), "{name}");
            assert_eq!(tags.title.as_deref(), Some("Größe"), "{name}");
            assert!(differing(&gone, &tags).is_empty(), "{name}");
            assert_eq!(hash::content_hash(&at).unwrap(), audio, "{name}");
        }
        // Ogg isn't written, and a file that isn't is left exactly as it was.
        if let Some(path) = encoded(&d, "a.ogg") {
            tried += 1;
            let bytes = std::fs::read(&path).unwrap();
            assert!(write(&path, &wanted(128.0, "9B")).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        // No copies left behind.
        let left: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left.len(), tried, "{left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
