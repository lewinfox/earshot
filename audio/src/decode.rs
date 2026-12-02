//! Whole-file decoding to stereo f32 with symphonia, from wherever the audio is
//! ([`Location`]).
//!
//! The spike decodes a whole track into memory (~10 MB per stereo minute at 44.1 kHz).
//! The real engine will stream with a cache; see docs/design.md.

use std::io::{Read, Seek, SeekFrom};

use crate::media::{Location, Media};

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{MetadataOptions, MetadataReader, MetadataRevision, StandardTag};

/// Decoded audio, stereo interleaved.
pub struct TrackAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl TrackAudio {
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }

    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TrackTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// Every genre tagged, in order, joined with "; ".
    pub genre: Option<String>,
    pub bpm: Option<f64>,
    pub key: Option<String>,
    pub duration: Option<f64>,
}

/// [`Media`] as symphonia reads it.
struct Source(Box<dyn Media>);

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for Source {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for Source {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.0.len()
    }
}

/// Open a track for symphonia: the `whole` of it to decode (a remote object's local
/// copy, fetched first), or just to look at its tags and pictures (a remote object is
/// then read where it is, a range at a time).
fn open(at: &Location, whole: bool) -> Result<Box<dyn FormatReader>, String> {
    let media = if whole { at.open()? } else { at.peek()? };
    probe(media, at.extension().as_deref()).map_err(|e| format!("{at}: {e}"))
}

/// Work out what format `media` is (`extension` is a hint) and open it as that.
fn probe(media: Box<dyn Media>, extension: Option<&str>) -> Result<Box<dyn FormatReader>, String> {
    let mss = MediaSourceStream::new(Box::new(Source(media)), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }
    // Gapless trimming (encoder delay and padding) is on by default in the decoder options.
    let fmt_opts = FormatOptions::default();
    symphonia::default::get_probe()
        .probe(&hint, mss, fmt_opts, MetadataOptions::default())
        .map_err(|e| e.to_string())
}

/// The tags in a WAV's ID3 chunk (`id3 ` or `ID3 `), where DJ programs and taggers
/// keep a WAV's tags: symphonia only reads its `LIST` chunk.
fn wav_id3(at: &Location) -> Option<MetadataRevision> {
    if at.extension().as_deref() != Some("wav") {
        return None;
    }
    let mut f = at.peek().ok()?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if &head[..4] != b"RIFF" || &head[8..] != b"WAVE" {
        return None;
    }
    loop {
        let mut chunk = [0u8; 8];
        f.read_exact(&mut chunk).ok()?;
        let len = u32::from_le_bytes(chunk[4..].try_into().unwrap()) as u64;
        if chunk[..4].eq_ignore_ascii_case(b"id3 ") {
            // (A tag with a big picture in it is a few megabytes.)
            let mut bytes = vec![0u8; len.min(64 << 20) as usize];
            f.read_exact(&mut bytes).ok()?;
            let mss =
                MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
            let mut reader =
                symphonia::default::meta::Id3v2Reader::try_new(mss, Default::default()).ok()?;
            return Some(reader.read_all().ok()?.revision);
        }
        // Chunks are padded to an even length.
        f.seek(SeekFrom::Current((len + len % 2) as i64)).ok()?;
    }
}

fn tags_of(format: &mut Box<dyn FormatReader>, more: Option<MetadataRevision>) -> TrackTags {
    let mut tags = TrackTags::default();
    let mut genres: Vec<String> = Vec::new();
    if let Some(track) = format.default_track(TrackType::Audio) {
        let rate = track
            .codec_params
            .as_ref()
            .and_then(|c| c.audio())
            .and_then(|a| a.sample_rate);
        if let (Some(n), Some(rate)) = (track.num_frames, rate) {
            tags.duration = Some(n as f64 / rate as f64);
        }
    }
    let (mut whole_bpm, mut exact_bpm) = (None, None);
    let mut meta = format.metadata();
    // Every revision, oldest first: a file's tags can be in more than one place (an
    // AIFF's NAME chunk and its ID3 chunk), and symphonia gives each as a revision.
    let mut own = Vec::new();
    loop {
        if let Some(rev) = meta.current() {
            own.extend(rev.media.tags.iter().cloned());
        }
        if meta.is_latest() {
            break;
        }
        meta.pop();
    }
    let more = more.map(|rev| rev.media.tags).unwrap_or_default();
    {
        for tag in own.iter().chain(&more) {
            match &tag.std {
                Some(StandardTag::TrackTitle(s)) => tags.title = Some(s.to_string()),
                Some(StandardTag::Artist(s)) => tags.artist = Some(s.to_string()),
                Some(StandardTag::Album(s)) => tags.album = Some(s.to_string()),
                Some(StandardTag::Genre(s)) => {
                    let s = s.trim();
                    if !s.is_empty() && !genres.iter().any(|g| g == s) {
                        genres.push(s.to_string());
                    }
                }
                Some(StandardTag::Bpm(b)) => whole_bpm = Some(*b as f64),
                Some(StandardTag::InitialKey(s)) => tags.key = Some(s.to_string()),
                // symphonia only takes a whole-number BPM; DJ programs write
                // "127.98" (and in an MP4, next to the whole-number tempo).
                _ if is_bpm_key(&tag.raw.key) => {
                    let text = tag.raw.value.to_string();
                    exact_bpm = text
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|b| b.is_finite() && *b > 0.0)
                        .or(exact_bpm);
                }
                // symphonia only knows ID3's key frame: a FLAC's or an MP4's is in a
                // field of its own.
                _ if is_key_key(&tag.raw.key) => {
                    let text = tag.raw.value.to_string();
                    if tags.key.is_none() && !text.trim().is_empty() {
                        tags.key = Some(text.trim().to_string());
                    }
                }
                _ => {}
            }
        }
    }
    tags.bpm = exact_bpm.or(whole_bpm);
    if !genres.is_empty() {
        tags.genre = Some(genres.join("; "));
    }
    tags
}

/// Whether a tag's own name says it's the BPM: ID3's `TBPM`, a Vorbis comment's or
/// an MP4 free-form field's `BPM`.
fn is_bpm_key(key: &str) -> bool {
    let name = key.rsplit(':').next().unwrap_or(key);
    name.eq_ignore_ascii_case("TBPM") || name.eq_ignore_ascii_case("BPM")
}

/// Whether a tag's own name says it's the key: a Vorbis comment's `INITIALKEY` or
/// `KEY`, an MP4 free-form field's `initialkey`.
fn is_key_key(key: &str) -> bool {
    let name = key.rsplit(':').next().unwrap_or(key);
    ["INITIALKEY", "KEY", "TKEY"]
        .iter()
        .any(|k| name.eq_ignore_ascii_case(k))
}

/// Whether the track's audio is stored losslessly (PCM, FLAC, ALAC, WavPack…), by its
/// codec, not its file name: an `.m4a` can be either.
pub fn is_lossless(at: &Location) -> Result<bool, String> {
    let format = open(at, false)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let codec = track
        .codec_params
        .as_ref()
        .and_then(|c| c.audio())
        .ok_or("no audio codec parameters")?
        .codec;
    use symphonia::core::codecs::audio::well_known::*;
    // symphonia numbers uncompressed PCM below the lossy codecs (Vorbis first).
    let pcm = (CODEC_ID_PCM_S32LE..CODEC_ID_VORBIS).contains(&codec);
    let compressed = [
        CODEC_ID_FLAC,
        CODEC_ID_ALAC,
        CODEC_ID_WAVPACK,
        CODEC_ID_MONKEYS_AUDIO,
        CODEC_ID_TTA,
    ];
    Ok(pcm || compressed.contains(&codec))
}

/// Read tags without decoding audio.
pub fn read_tags(at: &Location) -> Result<TrackTags, String> {
    let mut format = open(at, false)?;
    Ok(tags_of(&mut format, wav_id3(at)))
}

/// [`read_tags`] of audio that's already open (`extension`: what kind it is, as a
/// hint): for a caller that reads it its own way (a bucket's object, a range at a
/// time).
pub fn read_tags_from(media: Box<dyn Media>, extension: Option<&str>) -> Result<TrackTags, String> {
    let mut format = probe(media, extension)?;
    Ok(tags_of(&mut format, None))
}

/// The embedded cover picture (front cover if marked, else the first one), still
/// encoded (usually JPEG or PNG). Doesn't decode audio.
pub fn read_cover(at: &Location) -> Result<Option<Vec<u8>>, String> {
    use symphonia::core::meta::StandardVisualKey;
    let mut format = open(at, false)?;
    let mut meta = format.metadata();
    let Some(rev) = meta.skip_to_latest() else {
        return Ok(None);
    };
    let visuals = &rev.media.visuals;
    Ok(visuals
        .iter()
        .find(|v| v.usage == Some(StandardVisualKey::FrontCover))
        .or(visuals.first())
        .map(|v| v.data.to_vec()))
}

/// Decode a whole track to stereo f32. Mono is duplicated, extra channels are dropped.
pub fn decode(at: &Location) -> Result<(TrackAudio, TrackTags), String> {
    let mut format = open(at, true)?;
    let mut tags = tags_of(&mut format, wav_id3(at));
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no audio track")?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|c| c.audio())
        .ok_or("no audio codec parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;
    let track_id = track.id;

    let mut out: Vec<f32> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    let mut sample_rate = params.sample_rate.unwrap_or(44_100);
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(Error::ResetRequired) => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            Err(Error::DecodeError(_)) => continue,
            Err(e) => return Err(e.to_string()),
        };
        let channels = buf.spec().channels().count().max(1);
        sample_rate = buf.spec().rate();
        scratch.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut scratch);
        out.reserve(scratch.len() / channels * 2);
        for frame in scratch.chunks_exact(channels) {
            let l = frame[0];
            let r = if channels > 1 { frame[1] } else { l };
            out.push(l);
            out.push(r);
        }
    }
    let audio = TrackAudio {
        samples: out,
        sample_rate,
    };
    tags.duration = Some(audio.duration());
    Ok((audio, tags))
}

#[cfg(test)]
mod lossless_tests {
    use super::*;

    #[test]
    fn lossless_by_codec() {
        let dir = std::env::temp_dir().join(format!("earshot-lossless-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A tiny 16-bit PCM WAV.
        let wav = dir.join("a.wav");
        let mut b = Vec::new();
        let data: Vec<u8> = vec![0; 400];
        b.extend(b"RIFF");
        b.extend((36 + data.len() as u32).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(44_100u32.to_le_bytes());
        b.extend((44_100u32 * 4).to_le_bytes());
        b.extend(4u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(&data);
        std::fs::write(&wav, b).unwrap();
        assert_eq!(is_lossless(&Location::File(wav)), Ok(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A 16-bit stereo AIFF at 44.1 kHz holding `frames` frames; the left channel ramps
    /// up from zero and the right is its negative.
    fn aiff(frames: u16) -> Vec<u8> {
        let mut data = Vec::new();
        for i in 0..frames as i16 {
            data.extend((i * 100).to_be_bytes());
            data.extend((-i * 100).to_be_bytes());
        }
        let mut b = Vec::new();
        b.extend(b"FORM");
        b.extend((4 + 8 + 18 + 8 + 8 + data.len() as u32).to_be_bytes());
        b.extend(b"AIFFCOMM");
        b.extend(18u32.to_be_bytes());
        b.extend(2u16.to_be_bytes());
        b.extend((frames as u32).to_be_bytes());
        b.extend(16u16.to_be_bytes());
        // 44100 as an 80-bit extended float.
        b.extend([0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        b.extend(b"SSND");
        b.extend((8 + data.len() as u32).to_be_bytes());
        b.extend(0u32.to_be_bytes()); // offset
        b.extend(0u32.to_be_bytes()); // block size
        b.extend(&data);
        b
    }

    #[test]
    fn decodes_aiff() {
        let dir = std::env::temp_dir().join(format!("earshot-aiff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Both spellings the library scan accepts.
        for name in ["a.aiff", "a.aif"] {
            let path = dir.join(name);
            std::fs::write(&path, aiff(100)).unwrap();
            let at = Location::File(path);
            assert_eq!(is_lossless(&at), Ok(true));
            let tags = read_tags(&at).unwrap();
            assert_eq!(tags.duration, Some(100.0 / 44_100.0));
            let (audio, _) = decode(&at).unwrap();
            assert_eq!(audio.sample_rate, 44_100);
            assert_eq!(audio.frames(), 100);
            let expect = 300.0 / 32_768.0;
            assert!((audio.samples[6] - expect).abs() < 1e-6);
            assert!((audio.samples[7] + expect).abs() < 1e-6);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// An ID3v2.3 tag of text `frames` (each a four-letter id and its text).
    fn id3(frames: &[(&[u8; 4], &str)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, text) in frames {
            body.extend(*id);
            body.extend((1 + text.len() as u32).to_be_bytes());
            body.extend([0, 0, 3]); // no flags; UTF-8
            body.extend(text.as_bytes());
        }
        let n = body.len() as u32;
        let mut tag = b"ID3\x03\x00\x00".to_vec();
        // The size, seven bits a byte.
        tag.extend([
            (n >> 21) as u8 & 0x7f,
            (n >> 14) as u8 & 0x7f,
            (n >> 7) as u8 & 0x7f,
            n as u8 & 0x7f,
        ]);
        tag.extend(body);
        tag
    }

    /// [`aiff`] with an `ID3 ` chunk of `frames`, as taggers write one.
    fn aiff_with_id3(frames: &[(&[u8; 4], &str)]) -> Vec<u8> {
        let mut b = aiff(100);
        let mut tag = id3(frames);
        b.extend(b"ID3 ");
        b.extend((tag.len() as u32).to_be_bytes());
        if tag.len() % 2 == 1 {
            tag.push(0);
        }
        b.extend(tag);
        let form = (b.len() - 8) as u32;
        b[4..8].copy_from_slice(&form.to_be_bytes());
        b
    }

    #[test]
    fn reads_album_and_genre() {
        let dir = std::env::temp_dir().join(format!("earshot-genre-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.aiff");
        std::fs::write(
            &path,
            aiff_with_id3(&[
                (b"TIT2", "Song"),
                (b"TALB", "Record"),
                (b"TCON", " Deep House "),
            ]),
        )
        .unwrap();
        let tags = read_tags(&Location::File(path.clone())).unwrap();
        assert_eq!(tags.title.as_deref(), Some("Song"));
        assert_eq!(tags.album.as_deref(), Some("Record"));
        assert_eq!(tags.genre.as_deref(), Some("Deep House"));

        // Untagged: no genre, rather than an empty one.
        std::fs::write(&path, aiff_with_id3(&[(b"TIT2", "Song")])).unwrap();
        assert_eq!(read_tags(&Location::File(path)).unwrap().genre, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A BPM with decimals, as DJ programs write it, and a WAV's tags in its ID3
    /// chunk (which is where they keep them).
    #[test]
    fn reads_a_decimal_bpm_and_a_wavs_id3_chunk() {
        let dir = std::env::temp_dir().join(format!("earshot-bpm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.aiff");
        std::fs::write(
            &path,
            aiff_with_id3(&[(b"TBPM", "127.98"), (b"TKEY", "8A")]),
        )
        .unwrap();
        let tags = read_tags(&Location::File(path)).unwrap();
        assert_eq!((tags.bpm, tags.key.as_deref()), (Some(127.98), Some("8A")));

        // A 16-bit PCM WAV, then its tags in an `id3 ` chunk.
        let data = vec![0u8; 400];
        let mut tag = id3(&[(b"TIT2", "Song"), (b"TBPM", "128"), (b"TKEY", "Am")]);
        let mut b = Vec::new();
        b.extend(b"RIFF\0\0\0\0WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(44_100u32.to_le_bytes());
        b.extend((44_100u32 * 4).to_le_bytes());
        b.extend(4u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(&data);
        b.extend(b"id3 ");
        b.extend((tag.len() as u32).to_le_bytes());
        if tag.len() % 2 == 1 {
            tag.push(0);
        }
        b.extend(tag);
        let riff = (b.len() - 8) as u32;
        b[4..8].copy_from_slice(&riff.to_le_bytes());
        let path = dir.join("a.wav");
        std::fs::write(&path, b).unwrap();
        let tags = read_tags(&Location::File(path)).unwrap();
        assert_eq!(tags.title.as_deref(), Some("Song"));
        assert_eq!((tags.bpm, tags.key.as_deref()), (Some(128.0), Some("Am")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
