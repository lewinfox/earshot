//! Recording the set: the master bus (what the room hears: after the master level and
//! the limiter) to a WAV file, 24-bit stereo at the engine's rate.
//!
//! A thread of its own empties the engine's master tap (`Engine::take_master_tap`)
//! every [`TICK`] and streams it to disk. The file's header gives its length, so the
//! header is brought up to date every [`HEADER_EVERY`]: a crash or a power cut leaves
//! a file that plays, short of the last few seconds at most. WAV can't be longer than
//! 4 GB (about four hours), so a long recording goes on into `-part2.wav` and so on.
//!
//! When audio restarts (another device, say) the app hands over the new engine's tap
//! ([`SetRecorder::feed`]) and the recording carries on into the same file; if the new
//! device runs at another rate, into a new part at that rate.
//!
//! Asked to record, it waits for a deck to start playing ([`SetRecorder::go`]): the
//! file starts with the music, not with the silence before it. The last couple of
//! seconds of the master are kept while it waits, so nothing of the first track's
//! start is lost to the moment it takes to notice.
//!
//! The tracks that play ([`SetRecorder::mark`]) go into each file when it's finished,
//! after the samples: a `LIST INFO` chunk (a name, the date, and the tracklist with
//! times and SoundCloud links as its comment), a `cue ` marker at the start of each
//! track, named in a `LIST adtl` chunk (`labl`, the link as a `note`), the same in an
//! `id3 ` chunk (ID3v2.3, which Apple's apps and converters read and INFO's ASCII
//! can't spell: a chapter for each track, with its link), and the tracklist beside it
//! as a `.txt`. A file left by a crash has none of them, only its audio.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use earshot_engine::MasterTap;

use super::track::Track;

/// The recordings folder until one is chosen (Settings > Audio): in the Music folder,
/// or the home folder if there's no Music folder.
pub const DEFAULT_FOLDER: &str = "earshot_recordings";
/// The Music folder, in the home folder.
const MUSIC: &str = "Music";
/// How often the thread empties the tap (it holds about ten seconds).
const TICK: Duration = Duration::from_millis(20);
/// How often the file's header is brought up to date, and the file flushed.
const HEADER_EVERY: Duration = Duration::from_secs(2);
/// A part this big ends and the next starts: under WAV's 4 GB, with room to spare.
const PART_BYTES: u64 = 4_000_000_000;
const CHANNELS: u16 = 2;
const BYTES_PER_SAMPLE: u16 = 3;
const HEADER_BYTES: u64 = 44;
/// While waiting for the first track: how much of the master is kept, to start from.
const PREROLL: Duration = Duration::from_secs(2);
/// Quieter than this (about -80 dBFS) is silence, before the first track.
const SILENCE: f32 = 1e-4;

/// The recordings folder when none is chosen: `$HOME/Music/earshot_recordings`, or
/// `$HOME/earshot_recordings` if there's no `$HOME/Music`.
pub fn default_folder() -> PathBuf {
    let home = directories::UserDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    default_folder_in(&home)
}

fn default_folder_in(home: &Path) -> PathBuf {
    let music = home.join(MUSIC);
    match music.is_dir() {
        true => music.join(DEFAULT_FOLDER),
        false => home.join(DEFAULT_FOLDER),
    }
}

/// How the recording is going, for the button and its counter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Recording (from the moment it's asked for).
    pub recording: bool,
    /// Asked for, but waiting for a deck to start playing: nothing written yet.
    pub waiting: bool,
    /// Frames written since the recording started, every part.
    pub frames: u64,
    /// Their rate (the current part's).
    pub rate: u32,
    /// Frames lost since the recording started: the disk couldn't keep up, or the
    /// audio restarted.
    pub dropped: u64,
    /// The file being written.
    pub file: Option<PathBuf>,
}

impl Status {
    /// How long the recording is so far.
    pub fn elapsed(&self) -> Duration {
        if self.rate == 0 {
            return Duration::ZERO;
        }
        Duration::from_secs_f64(self.frames as f64 / self.rate as f64)
    }
}

/// What the app should tell the user.
#[derive(Clone, Debug, PartialEq)]
pub enum RecordEvent {
    /// A recording ended: its files (more than one if it went past a part, or the
    /// rate changed), and how long it is.
    Saved {
        files: Vec<PathBuf>,
        length: Duration,
        /// The tracks marked in them.
        tracks: usize,
    },
    /// It couldn't start, or a write failed (it stopped, keeping what was written).
    Failed(String),
}

#[derive(Default)]
struct Shared {
    /// A new engine's tap, for the thread to take.
    tap: Option<MasterTap>,
    /// Recording is wanted, into this folder.
    want: Option<PathBuf>,
    /// A deck has started playing: a recording that's waiting starts.
    go: bool,
    /// Tracks that started playing, for the thread to place in the file.
    marks: Vec<(Instant, TrackMark)>,
    status: Status,
    events: Vec<RecordEvent>,
    quit: bool,
}

/// The recorder: its thread runs until the app quits, and a recording that's still
/// going then is finished properly.
pub struct SetRecorder {
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl SetRecorder {
    pub fn start() -> SetRecorder {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("earshot-set-recorder".into())
            .spawn(move || run(&s))
            .inspect_err(|e| eprintln!("[record] no recorder thread: {e}"))
            .ok();
        SetRecorder { shared, thread }
    }

    /// A new engine's master tap (audio started or restarted).
    pub fn feed(&self, tap: Option<MasterTap>) {
        if let Some(tap) = tap {
            self.shared.lock().unwrap().tap = Some(tap);
        }
    }

    /// Start recording into a new file in `folder` (made if it isn't there).
    pub fn record(&self, folder: PathBuf) {
        let mut s = self.shared.lock().unwrap();
        if s.want.is_none() {
            s.want = Some(folder);
            s.go = false;
            s.marks.clear();
            s.status = Status {
                recording: true,
                waiting: true,
                ..Status::default()
            };
        }
    }

    /// A deck is playing: a recording that's waiting starts.
    pub fn go(&self) {
        let mut s = self.shared.lock().unwrap();
        if s.want.is_some() {
            s.go = true;
        }
    }

    /// `track` started playing at `since`: a marker there, and a line in the
    /// tracklist. Before the recording started: at its start.
    pub fn mark(&self, since: Instant, track: TrackMark) {
        let mut s = self.shared.lock().unwrap();
        if s.want.is_some() {
            s.marks.push((since, track));
        }
    }

    /// Stop recording and finish the file.
    pub fn stop(&self) {
        let mut s = self.shared.lock().unwrap();
        s.want = None;
        s.go = false;
        s.status.recording = false;
        s.status.waiting = false;
    }

    pub fn status(&self) -> Status {
        self.shared.lock().unwrap().status.clone()
    }

    pub fn take_events(&self) -> Vec<RecordEvent> {
        std::mem::take(&mut self.shared.lock().unwrap().events)
    }
}

impl SetRecorder {
    /// Quitting: finish a recording that's still going (its file is complete when
    /// this returns), and end the thread.
    pub fn finish(&mut self) {
        self.shared.lock().unwrap().quit = true;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for SetRecorder {
    fn drop(&mut self) {
        self.finish();
    }
}

/// A recording under way.
struct Session {
    folder: PathBuf,
    /// The file name, less `.wav` (and `-partN`): when it started.
    stem: String,
    /// No deck has played yet: the master goes into `preroll`, not a file.
    waiting: bool,
    /// The last [`PREROLL`] of the master while waiting (interleaved), and its rate.
    preroll: Vec<f32>,
    preroll_rate: u32,
    /// Tracks marked in every part.
    tracks: usize,
    file: Option<WavFile>,
    /// Parts started so far.
    parts: u32,
    files: Vec<PathBuf>,
    frames: u64,
    dropped: u64,
    /// The tap's dropped count when last read.
    dropped_seen: u64,
}

impl Session {
    /// Write `samples` (interleaved stereo at `rate`), starting a part if there's none
    /// open, it's full, or it's at another rate; while waiting, keep the last
    /// [`PREROLL`] of them.
    fn write(&mut self, samples: &[f32], rate: u32) -> io::Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        if self.waiting {
            if self.preroll_rate != rate {
                self.preroll.clear();
                self.preroll_rate = rate;
            }
            self.preroll.extend_from_slice(samples);
            let keep = (PREROLL.as_secs_f64() * rate as f64) as usize * CHANNELS as usize;
            let over = self.preroll.len().saturating_sub(keep);
            self.preroll.drain(..over);
            return Ok(());
        }
        let f = self.open(rate)?;
        f.write(samples)?;
        if f.header_at.elapsed() >= HEADER_EVERY {
            f.update_header()?;
        }
        self.frames += (samples.len() / CHANNELS as usize) as u64;
        Ok(())
    }

    /// The part being written, started if there's none open, it's full, or it's at
    /// another rate.
    fn open(&mut self, rate: u32) -> io::Result<&mut WavFile> {
        let full = |f: &WavFile| f.rate != rate || f.data_bytes >= PART_BYTES;
        if self.file.as_ref().is_some_and(full) {
            self.close()?;
        }
        if self.file.is_none() {
            self.parts += 1;
            let name = match self.parts {
                1 => self.stem.clone(),
                n => format!("{}-part{n}", self.stem),
            };
            let f = WavFile::create(&self.folder, &name, rate)?;
            eprintln!("[record] writing {}", f.path.display());
            self.files.push(f.path.clone());
            self.file = Some(f);
        }
        Ok(self.file.as_mut().expect("a file"))
    }

    /// A deck started playing: the file starts, with what was kept while waiting
    /// from its first sound.
    fn start(&mut self, rate: u32) -> io::Result<()> {
        self.waiting = false;
        self.stem = file_stem();
        let pre = std::mem::take(&mut self.preroll);
        let pre = if self.preroll_rate == rate {
            &pre[..]
        } else {
            &[][..]
        };
        let from = pre
            .iter()
            .position(|s| s.abs() > SILENCE)
            .map_or(pre.len(), |i| i / CHANNELS as usize * CHANNELS as usize);
        self.open(rate)?;
        self.write(&pre[from..], rate)
    }

    /// `track` started at `since`: a marker in the part being written, as far back
    /// from what's been written as it started before now (at its start, if before).
    fn mark(&mut self, since: Instant, track: TrackMark) {
        let Some(f) = self.file.as_mut() else { return };
        let back = (Instant::now()
            .saturating_duration_since(since)
            .as_secs_f64()
            * f.rate as f64) as u64;
        let frame = f.frames().saturating_sub(back);
        f.marks.push((frame, track));
        f.marks.sort_by_key(|m| m.0);
        self.tracks += 1;
    }

    fn close(&mut self) -> io::Result<()> {
        match self.file.take() {
            Some(f) => f.finish(),
            None => Ok(()),
        }
    }
}

/// A track in a recording: a marker's name and the tracklist's line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackMark {
    pub artist: String,
    pub title: String,
    /// Where it is on SoundCloud, if its comment says.
    pub url: Option<String>,
}

impl TrackMark {
    pub fn of(t: &Track) -> TrackMark {
        TrackMark {
            artist: one_line(&t.artist),
            title: one_line(&t.title),
            url: soundcloud_url(&t.comment),
        }
    }

    /// `Artist – Title`; the title alone without an artist, or when it already says
    /// who it's by (`Doche - Pick Up The Pieces`, `Dido - White Flag (Franco Edit)`, as
    /// a remixer's or a download's tags often have it).
    pub fn label(&self) -> String {
        let says_who = [" - ", " – ", " — "].iter().any(|d| self.title.contains(d));
        match (self.artist.as_str(), self.title.as_str()) {
            ("", t) => t.to_string(),
            (a, "") => a.to_string(),
            (_, t) if says_who => t.to_string(),
            (a, t) => format!("{a} – {t}"),
        }
    }
}

/// `s` trimmed, its runs of spaces (and line ends) one space.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first SoundCloud link in `text` (a track's comment, as Rekordbox and
/// SoundCloud downloads leave it), as `https://…`: `soundcloud.com/artist/track`
/// with or without its scheme or `www.`.
pub fn soundcloud_url(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|word| {
        let word = word.trim_matches(|c: char| "()[]<>\"',;.!?".contains(c));
        let lower = word.to_ascii_lowercase();
        let at = lower.find("soundcloud.com/")?;
        // Only the host's own name before it: `www.`, `m.`, `on.`, a scheme.
        let host = &lower[..at];
        let host = host
            .strip_prefix("https://")
            .or_else(|| host.strip_prefix("http://"))
            .unwrap_or(host);
        if !host.is_empty() && !matches!(host, "www." | "m." | "on.") {
            return None;
        }
        let path = &word[at + "soundcloud.com/".len()..];
        (!path.is_empty()).then(|| format!("https://{}soundcloud.com/{path}", host))
    })
}

fn run(shared: &Mutex<Shared>) {
    let mut tap: Option<MasterTap> = None;
    let mut session: Option<Session> = None;
    let mut buf: Vec<f32> = Vec::new();
    // Tracks to mark, once the file they go in has started.
    let mut marks: Vec<(Instant, TrackMark)> = Vec::new();
    loop {
        let (new_tap, want, quit, go) = {
            let mut s = shared.lock().unwrap();
            marks.append(&mut s.marks);
            (s.tap.take(), s.want.clone(), s.quit, s.go)
        };
        let mut failed: Option<String> = None;
        if let Some(new) = new_tap {
            // What the old engine left goes in first.
            let mut new = new;
            if let (Some(mut old), Some(sess)) = (tap.take(), session.as_mut())
                && let Err(e) = drain(&mut old, sess, &mut buf)
            {
                failed = Some(write_failed(&e));
            }
            if let Some(sess) = session.as_mut() {
                begin(&mut new, sess);
            }
            tap = Some(new);
        }
        let stopping = want.is_none() || quit || failed.is_some();
        match (&want, &mut session) {
            (Some(folder), None) if !quit => {
                match (tap.as_mut(), std::fs::create_dir_all(folder)) {
                    (None, _) => failed = Some("Can't record: audio isn't running".into()),
                    (Some(_), Err(e)) => {
                        failed = Some(format!("Can't record into {}: {e}", folder.display()))
                    }
                    (Some(t), Ok(())) => match writable(folder) {
                        // Said at once, not when the music starts.
                        Err(e) => {
                            failed = Some(format!("Can't record into {}: {e}", folder.display()))
                        }
                        Ok(()) => {
                            let mut sess = Session {
                                folder: folder.clone(),
                                stem: String::new(),
                                waiting: true,
                                preroll: vec![],
                                preroll_rate: t.sample_rate,
                                tracks: 0,
                                file: None,
                                parts: 0,
                                files: vec![],
                                frames: 0,
                                dropped: 0,
                                dropped_seen: 0,
                            };
                            begin(t, &mut sess);
                            session = Some(sess);
                        }
                    },
                }
            }
            (_, Some(sess)) if stopping => {
                if let Some(t) = tap.as_mut() {
                    t.set_recording(false);
                    // A block may be on its way into the tap: let it land.
                    std::thread::sleep(TICK);
                    if let Err(e) = drain(t, sess, &mut buf) {
                        failed.get_or_insert(write_failed(&e));
                    }
                }
                let length = Duration::from_secs_f64(
                    sess.frames as f64 / sess.file.as_ref().map_or(1, |f| f.rate) as f64,
                );
                for (since, track) in marks.drain(..) {
                    sess.mark(since, track);
                }
                if let Err(e) = sess.close() {
                    failed.get_or_insert(write_failed(&e));
                }
                let files = std::mem::take(&mut sess.files);
                let tracks = sess.tracks;
                eprintln!("[record] stopped: {length:?} in {files:?}");
                session = None;
                // Stopped before anything played: no file, nothing to say.
                if !files.is_empty() {
                    shared.lock().unwrap().events.push(RecordEvent::Saved {
                        files,
                        length,
                        tracks,
                    });
                }
            }
            (_, Some(sess)) => {
                if let Some(t) = tap.as_mut() {
                    let mut res = drain(t, sess, &mut buf);
                    if res.is_ok() && sess.waiting && go {
                        res = sess.start(t.sample_rate);
                    }
                    if let Err(e) = res {
                        failed = Some(write_failed(&e));
                    }
                }
                if !sess.waiting {
                    for (since, track) in marks.drain(..) {
                        sess.mark(since, track);
                    }
                }
            }
            _ => {}
        }
        {
            let mut s = shared.lock().unwrap();
            if let Some(why) = failed {
                eprintln!("[record] {why}");
                s.events.push(RecordEvent::Failed(why));
                s.want = None;
                s.status.recording = false;
                // A session still open after a failed write is ended next time round.
            } else if let Some(sess) = &session {
                s.status = Status {
                    recording: s.want.is_some(),
                    waiting: s.want.is_some() && sess.waiting,
                    frames: sess.frames,
                    rate: sess.file.as_ref().map_or(s.status.rate, |f| f.rate),
                    dropped: sess.dropped,
                    file: sess.file.as_ref().map(|f| f.path.clone()),
                };
            }
        }
        if session.is_none() {
            marks.clear();
        }
        if quit && session.is_none() {
            return;
        }
        std::thread::sleep(TICK);
    }
}

/// Start taking the master from `tap` into `sess`: what was left in it from before is
/// thrown away, and its dropped count is where it starts from.
fn begin(tap: &mut MasterTap, sess: &mut Session) {
    tap.set_recording(false);
    let stale = tap.samples.slots();
    if let Ok(c) = tap.samples.read_chunk(stale) {
        c.commit_all();
    }
    sess.dropped_seen = tap.dropped();
    tap.set_recording(true);
}

/// Everything in the tap, into the file.
fn drain(tap: &mut MasterTap, sess: &mut Session, buf: &mut Vec<f32>) -> io::Result<()> {
    let dropped = tap.dropped();
    sess.dropped += dropped.saturating_sub(sess.dropped_seen);
    sess.dropped_seen = dropped;
    // Whole frames only.
    let n = tap.samples.slots() / CHANNELS as usize * CHANNELS as usize;
    if n == 0 {
        return Ok(());
    }
    let chunk = tap.samples.read_chunk(n).expect("as many as there are");
    buf.clear();
    let (a, b) = chunk.as_slices();
    buf.extend_from_slice(a);
    buf.extend_from_slice(b);
    chunk.commit_all();
    sess.write(buf, tap.sample_rate)
}

/// A file can be made in `folder`.
fn writable(folder: &Path) -> io::Result<()> {
    let probe = folder.join(format!(".earshot-write-test-{}", std::process::id()));
    File::create(&probe)?;
    std::fs::remove_file(&probe)
}

fn write_failed(e: &io::Error) -> String {
    format!("Recording stopped: couldn't write the file ({e})")
}

/// `earshot-2026-12-19_22-15-03`: when the recording started, local time.
fn file_stem() -> String {
    chrono::Local::now()
        .format("earshot-%Y-%m-%d_%H-%M-%S")
        .to_string()
}

/// A WAV file being written: 24-bit PCM stereo.
struct WavFile {
    out: BufWriter<File>,
    path: PathBuf,
    rate: u32,
    data_bytes: u64,
    /// When the header was last brought up to date.
    header_at: Instant,
    /// For the samples as bytes.
    bytes: Vec<u8>,
    /// When it started, for its name and date.
    started: chrono::DateTime<chrono::Local>,
    /// The tracks in it, by the frame each starts at, in order.
    marks: Vec<(u64, TrackMark)>,
}

impl WavFile {
    /// `name.wav` in `folder`, or `name-2.wav` (and so on) if that's taken.
    fn create(folder: &Path, name: &str, rate: u32) -> io::Result<WavFile> {
        let mut n = 1;
        let (file, path) = loop {
            let path = match n {
                1 => folder.join(format!("{name}.wav")),
                n => folder.join(format!("{name}-{n}.wav")),
            };
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(f) => break (f, path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
                Err(e) => return Err(e),
            }
        };
        let mut f = WavFile {
            out: BufWriter::with_capacity(1 << 18, file),
            path,
            rate,
            data_bytes: 0,
            header_at: Instant::now(),
            bytes: vec![],
            started: chrono::Local::now(),
            marks: vec![],
        };
        f.out.write_all(&header(rate, 0, 0))?;
        Ok(f)
    }

    fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        self.bytes.clear();
        self.bytes
            .reserve(samples.len() * BYTES_PER_SAMPLE as usize);
        for s in samples {
            self.bytes.extend_from_slice(&to_24_bit(*s));
        }
        self.out.write_all(&self.bytes)?;
        self.data_bytes += self.bytes.len() as u64;
        Ok(())
    }

    /// Frames written so far.
    fn frames(&self) -> u64 {
        self.data_bytes / (CHANNELS * BYTES_PER_SAMPLE) as u64
    }

    /// Write the lengths into the header, and everything so far to the disk.
    fn update_header(&mut self) -> io::Result<()> {
        let h = header(self.rate, self.data_bytes, 0);
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&h)?;
        self.out
            .seek(SeekFrom::Start(HEADER_BYTES + self.data_bytes))?;
        self.out.flush()?;
        self.header_at = Instant::now();
        Ok(())
    }

    /// The samples' length in the header, then the tags and markers after them (the
    /// header's RIFF size takes them in), and the tracklist beside it.
    fn finish(mut self) -> io::Result<()> {
        self.update_header()?;
        let list = tracklist(self.rate, &self.marks);
        let mut tail = tags(&self.started, &self.marks, &list);
        let length = self.frames();
        match id3(&self.started, self.rate, length, &self.marks, &list) {
            Ok(tag) => chunk(&mut tail, b"id3 ", &tag),
            Err(e) => eprintln!("[record] no ID3 tag in {}: {e}", self.path.display()),
        }
        self.out.write_all(&tail)?;
        let h = header(self.rate, self.data_bytes, tail.len() as u64);
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&h)?;
        self.out.flush()?;
        self.out.get_ref().sync_all()?;
        if !list.is_empty() {
            std::fs::write(self.path.with_extension("txt"), list)?;
        }
        Ok(())
    }
}

/// One line a track: `03:12 Artist – Title — https://soundcloud.com/…`, the times
/// with hours when the file is an hour long or more.
fn tracklist(rate: u32, marks: &[(u64, TrackMark)]) -> String {
    let secs = |frame: u64| frame / rate.max(1) as u64;
    let hours = marks.last().is_some_and(|m| secs(m.0) >= 3600);
    let mut out = String::new();
    for (frame, t) in marks {
        let s = secs(*frame);
        let time = if hours {
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            format!("{:02}:{:02}", s / 60, s % 60)
        };
        out.push_str(&format!("{time} {}", t.label()));
        if let Some(url) = &t.url {
            out.push_str(&format!(" — {url}"));
        }
        out.push('\n');
    }
    out
}

/// The chunks after the samples: `LIST INFO`, and with tracks `cue ` and `LIST adtl`.
fn tags(
    started: &chrono::DateTime<chrono::Local>,
    marks: &[(u64, TrackMark)],
    list: &str,
) -> Vec<u8> {
    let mut out = vec![];
    let mut info = b"INFO".to_vec();
    chunk(&mut info, b"INAM", &text(&set_name(started)));
    chunk(
        &mut info,
        b"ICRD",
        &text(&started.format("%Y-%m-%d").to_string()),
    );
    chunk(&mut info, b"ISFT", &text("Earshot"));
    if !list.is_empty() {
        chunk(&mut info, b"ICMT", &text(list.trim_end()));
    }
    chunk(&mut out, b"LIST", &info);
    if marks.is_empty() {
        return out;
    }
    // Ids from 0, as FFmpeg numbers the ID3 chapters: it makes chapters of both and
    // merges those with the same id, so from 1 a file would have one too many.
    let mut cue = (marks.len() as u32).to_le_bytes().to_vec();
    let mut adtl = b"adtl".to_vec();
    let mut notes = vec![];
    for (i, (frame, t)) in marks.iter().enumerate() {
        let id = (i as u32).to_le_bytes();
        let at = (*frame).min(u32::MAX as u64) as u32;
        cue.extend_from_slice(&id);
        cue.extend_from_slice(&at.to_le_bytes()); // position, in play order
        cue.extend_from_slice(b"data");
        cue.extend_from_slice(&0u32.to_le_bytes()); // chunk start
        cue.extend_from_slice(&0u32.to_le_bytes()); // block start
        cue.extend_from_slice(&at.to_le_bytes()); // sample offset
        let mut labl = id.to_vec();
        labl.extend_from_slice(&text(&t.label()));
        chunk(&mut adtl, b"labl", &labl);
        if let Some(url) = &t.url {
            let mut note = id.to_vec();
            note.extend_from_slice(&text(url));
            chunk(&mut notes, b"note", &note);
        }
    }
    // Every label before the notes: FFmpeg stops reading labels at the first chunk
    // that isn't one.
    adtl.extend_from_slice(&notes);
    chunk(&mut out, b"cue ", &cue);
    chunk(&mut out, b"LIST", &adtl);
    out
}

/// The name a recording's tags give it.
fn set_name(started: &chrono::DateTime<chrono::Local>) -> String {
    format!("Earshot set, {}", started.format("%-d %b %Y %H:%M"))
}

/// An ID3v2.3 tag (the body of an `id3 ` chunk): the name, when it started, the
/// tracklist as the comment, and a chapter for each track (`TIT2` its label, `TPE1`
/// its artist, `WXXX` its link) until the next, in a table of contents.
fn id3(
    started: &chrono::DateTime<chrono::Local>,
    rate: u32,
    frames: u64,
    marks: &[(u64, TrackMark)],
    list: &str,
) -> Result<Vec<u8>, String> {
    use chrono::{Datelike, Timelike};
    use lofty::TextEncoding;
    use lofty::config::WriteOptions;
    use lofty::id3::v2::{
        ChapterFrame, ChapterTableOfContentsFrame, CtocFlags, ExtendedUrlFrame, Frame, FrameId,
        FrameList, Id3v2Tag, TextInformationFrame,
    };
    use lofty::tag::items::Timestamp;
    use lofty::tag::{Accessor, TagExt};

    let text = |id: &'static str, value: String| {
        Frame::Text(TextInformationFrame::new(
            FrameId::Valid(id.into()),
            TextEncoding::UTF16,
            value,
        ))
    };
    let ms = |frame: u64| (frame * 1000 / rate.max(1) as u64).min(u32::MAX as u64) as u32;
    let mut tag = Id3v2Tag::new();
    tag.set_title(set_name(started));
    tag.set_date(Timestamp {
        year: started.year() as u16,
        month: Some(started.month() as u8),
        day: Some(started.day() as u8),
        hour: Some(started.hour() as u8),
        minute: Some(started.minute() as u8),
        second: None,
    });
    tag.insert(text("TSSE", "Earshot".into()));
    if !list.is_empty() {
        tag.set_comment(list.trim_end().to_string());
    }
    let ids: Vec<String> = (1..=marks.len()).map(|i| format!("chp{i}")).collect();
    for (i, (frame, t)) in marks.iter().enumerate() {
        let end = marks.get(i + 1).map_or(frames, |m| m.0).max(*frame);
        let mut children = FrameList::new();
        children.insert(text("TIT2", t.label()));
        if !t.artist.is_empty() {
            children.insert(text("TPE1", t.artist.clone()));
        }
        if let Some(url) = &t.url {
            children.insert(Frame::UserUrl(ExtendedUrlFrame::new(
                TextEncoding::Latin1,
                "SoundCloud",
                url.clone(),
            )));
        }
        tag.insert(Frame::Chapter(ChapterFrame::new(
            ids[i].clone(),
            ms(*frame)..ms(end),
            u32::MAX..u32::MAX, // by time, not bytes
            children,
        )));
    }
    if !marks.is_empty() {
        let flags = CtocFlags {
            top_level: true,
            ordered: true,
        };
        let entries: Vec<_> = ids.into_iter().map(Into::into).collect();
        tag.insert(Frame::TableOfContents(ChapterTableOfContentsFrame::new(
            "toc",
            flags,
            entries,
            FrameList::new(),
        )));
    }
    let mut out = vec![];
    tag.dump_to(&mut out, WriteOptions::default().use_id3v23(true))
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// A chunk: its id, its length, `body`, and a byte to make it even.
fn chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

/// A chunk's text: UTF-8, ended by a NUL (and none inside).
fn text(s: &str) -> Vec<u8> {
    let mut b: Vec<u8> = s.bytes().filter(|&c| c != 0).collect();
    b.push(0);
    b
}

/// A sample in -1..1 as 24-bit little-endian PCM (louder is clipped).
fn to_24_bit(s: f32) -> [u8; 3] {
    let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
    let b = v.to_le_bytes();
    [b[0], b[1], b[2]]
}

/// The 44-byte header of a 24-bit PCM stereo WAV with `data_bytes` of samples and
/// `after` bytes of chunks after them.
fn header(rate: u32, data_bytes: u64, after: u64) -> [u8; HEADER_BYTES as usize] {
    let data = data_bytes.min(u32::MAX as u64 - 36) as u32;
    let riff = (36 + data as u64 + after).min(u32::MAX as u64) as u32;
    let block = CHANNELS * BYTES_PER_SAMPLE;
    let mut h = [0u8; HEADER_BYTES as usize];
    let mut w = &mut h[..];
    let mut put = |b: &[u8]| {
        w[..b.len()].copy_from_slice(b);
        w = &mut std::mem::take(&mut w)[b.len()..];
    };
    put(b"RIFF");
    put(&riff.to_le_bytes());
    put(b"WAVEfmt ");
    put(&16u32.to_le_bytes());
    put(&1u16.to_le_bytes()); // PCM
    put(&CHANNELS.to_le_bytes());
    put(&rate.to_le_bytes());
    put(&(rate * block as u32).to_le_bytes());
    put(&block.to_le_bytes());
    put(&(BYTES_PER_SAMPLE * 8).to_le_bytes());
    put(b"data");
    put(&data.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use earshot_engine::{Engine, OutputOptions};

    fn stepped() -> Engine {
        let opts = OutputOptions {
            stepped: true,
            buffer_frames: Some(256),
            ..OutputOptions::default()
        };
        Engine::start(&opts, 2).unwrap()
    }

    fn wait_for(rec: &SetRecorder, what: &str, ok: impl Fn(&SetRecorder) -> bool) {
        let t0 = Instant::now();
        while !ok(rec) {
            assert!(t0.elapsed() < Duration::from_secs(5), "waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The header's fields, as a reader sees them.
    fn read_header(bytes: &[u8]) -> (u32, u16, u32, u16, u32) {
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let u16_at = |i: usize| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap());
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(u32_at(4) as usize, bytes.len() - 8, "RIFF size");
        (
            u32_at(24),
            u16_at(22),
            u32_at(40),
            u16_at(34),
            u16_at(20) as u32,
        )
    }

    #[test]
    fn samples_to_24_bit() {
        assert_eq!(to_24_bit(0.0), [0, 0, 0]);
        assert_eq!(to_24_bit(1.0), [0xff, 0xff, 0x7f]);
        assert_eq!(to_24_bit(-1.0), [0x01, 0x00, 0x80]);
        assert_eq!(to_24_bit(2.0), to_24_bit(1.0), "clipped");
        assert_eq!(to_24_bit(f32::NAN), [0, 0, 0]);
    }

    #[test]
    fn records_the_master_to_a_wav_and_finishes_it() {
        let dir = std::env::temp_dir().join(format!("earshot-rec-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut e = stepped();
        let rate = e.info().sample_rate;
        let rec = SetRecorder::start();
        rec.feed(e.take_master_tap());
        rec.record(dir.clone());
        assert!(rec.status().recording, "at once");
        assert!(rec.status().waiting);
        // Nothing plays: no file.
        e.advance(4800);
        std::thread::sleep(TICK * 5);
        assert!(rec.status().waiting && rec.status().file.is_none());
        rec.go();
        wait_for(&rec, "the file", |r| r.status().file.is_some());
        assert!(!rec.status().waiting);
        // A second's audio, in blocks, as a sound card would ask.
        for _ in 0..10 {
            e.advance(rate as usize / 10);
            std::thread::sleep(Duration::from_millis(5));
        }
        wait_for(&rec, "a second written", |r| {
            r.status().frames >= rate as u64
        });
        let path = rec.status().file.unwrap();
        assert!(path.starts_with(&dir));
        assert_eq!(rec.status().elapsed().as_secs(), 1);
        rec.stop();
        assert!(!rec.status().recording);
        wait_for(&rec, "saved", |r| {
            r.shared
                .lock()
                .unwrap()
                .events
                .iter()
                .any(|e| matches!(e, RecordEvent::Saved { .. }))
        });
        let events = rec.take_events();
        let RecordEvent::Saved { files, length, .. } = &events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(files, &vec![path.clone()]);
        assert!(length.as_secs_f64() >= 1.0);
        let bytes = std::fs::read(&path).unwrap();
        let (r, ch, data, bits, format) = read_header(&bytes);
        assert_eq!((r, ch, bits, format), (rate, 2, 24, 1));
        assert_eq!(data % 6, 0, "whole frames");
        assert!(data as u64 / 6 >= rate as u64);
        // Silence waiting for the music isn't kept.
        assert!((data as u64 / 6) < rate as u64 * 3 / 2, "{data}");
        assert!(
            chunks(&bytes).iter().any(|c| c.0 == *b"LIST"),
            "tags after the samples"
        );

        // Again: a new file, and nothing of before in it.
        e.advance(1024);
        rec.record(dir.clone());
        rec.go();
        wait_for(&rec, "the second file", |r| {
            r.status().file.as_ref().is_some_and(|f| *f != path)
        });
        rec.stop();
        drop(rec); // waits for the file to be finished
        let mut wavs: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        wavs.sort();
        assert_eq!(wavs.len(), 2, "{wavs:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_engine_carries_on_in_the_same_file() {
        let dir = std::env::temp_dir().join(format!("earshot-rec-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut e = stepped();
        let rate = e.info().sample_rate as u64;
        let rec = SetRecorder::start();
        rec.feed(e.take_master_tap());
        rec.record(dir.clone());
        rec.go();
        wait_for(&rec, "the file", |r| r.status().file.is_some());
        e.advance(4800);
        wait_for(&rec, "the first engine's", |r| r.status().frames >= 4800);
        let first = rec.status().file.unwrap();
        drop(e);
        let mut e = stepped();
        rec.feed(e.take_master_tap());
        std::thread::sleep(TICK * 3);
        e.advance(4800);
        wait_for(&rec, "the second engine's", |r| r.status().frames >= 9600);
        assert_eq!(rec.status().file.unwrap(), first);
        assert!(rec.status().frames < rate);
        drop(rec);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The chunks after the header's: id and body.
    fn chunks(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut at = 12;
        let mut out = vec![];
        while at + 8 <= bytes.len() {
            let id: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
            let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            out.push((id, bytes[at + 8..at + 8 + len].to_vec()));
            at += 8 + len + len % 2;
        }
        assert_eq!(at, bytes.len(), "chunks fill the file");
        out
    }

    /// The text of a NUL-ended chunk body (after `skip` bytes).
    fn text_of(body: &[u8], skip: usize) -> String {
        String::from_utf8(body[skip..].split(|&b| b == 0).next().unwrap().to_vec()).unwrap()
    }

    #[test]
    fn recordings_go_in_music_if_theres_one() {
        let home = std::env::temp_dir().join(format!("earshot-rec-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        assert_eq!(default_folder_in(&home), home.join(DEFAULT_FOLDER));
        std::fs::create_dir_all(home.join(MUSIC)).unwrap();
        assert_eq!(
            default_folder_in(&home),
            home.join(MUSIC).join(DEFAULT_FOLDER)
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn labels_say_who_once() {
        let label = |artist: &str, title: &str| {
            TrackMark {
                artist: one_line(artist),
                title: one_line(title),
                url: None,
            }
            .label()
        };
        assert_eq!(
            label("Jackers Revenge", "Oye Como Va"),
            "Jackers Revenge – Oye Como Va"
        );
        assert_eq!(
            label("Doche", "Doche - Pick Up The Pieces (Extended Mix)"),
            "Doche - Pick Up The Pieces (Extended Mix)"
        );
        assert_eq!(
            label(
                "THE REFLEX",
                "Curtis Mayfield - Pusherman [The Reflex Revision]"
            ),
            "Curtis Mayfield - Pusherman [The Reflex Revision]"
        );
        assert_eq!(
            label(" D-NERVO", "Trinix Vs Dua Lipa  - Dance The Hotstepper "),
            "Trinix Vs Dua Lipa - Dance The Hotstepper"
        );
        // A hyphen in a word isn't a separator.
        assert_eq!(label("Jay-Z", "Hard-Knock Life"), "Jay-Z – Hard-Knock Life");
        assert_eq!(label("", "Untitled"), "Untitled");
        assert_eq!(label("Someone", ""), "Someone");
    }

    #[test]
    fn soundcloud_links_from_comments() {
        let url = |s| soundcloud_url(s);
        assert_eq!(
            url("https://soundcloud.com/thereflex/curtis-mayfield-pusherman"),
            Some("https://soundcloud.com/thereflex/curtis-mayfield-pusherman".into())
        );
        assert_eq!(
            url("Free DL (www.soundcloud.com/atfc/u-got-me)."),
            Some("https://www.soundcloud.com/atfc/u-got-me".into())
        );
        assert_eq!(
            url("soundcloud.com/a/b"),
            Some("https://soundcloud.com/a/b".into())
        );
        assert_eq!(url("soundcloud:source=android-3rdparty-upload"), None);
        assert_eq!(url("https://notsoundcloud.com/a"), None);
        assert_eq!(url("soundcloud.com/"), None);
        assert_eq!(url("Purchased at Beatport"), None);
    }

    #[test]
    fn a_finished_file_has_tags_markers_and_a_tracklist() {
        let dir = std::env::temp_dir().join(format!("earshot-rec-tags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rate = 1000;
        let mut f = WavFile::create(&dir, "set", rate).unwrap();
        f.write(&vec![0.25; 2 * 5000]).unwrap();
        let doche = TrackMark {
            artist: "Doche".into(),
            title: "Pick Up The Pieces".into(),
            url: None,
        };
        let reflex = TrackMark {
            artist: "THE REFLEX".into(),
            title: "Pusherman".into(),
            url: Some("https://soundcloud.com/thereflex/pusherman".into()),
        };
        f.marks = vec![(0, doche), (3500, reflex)];
        let path = f.path.clone();
        f.finish().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let (r, _, data, _, _) = read_header(&bytes);
        assert_eq!((r, data), (rate, 5000 * 6));
        let cs = chunks(&bytes);
        let ids: Vec<_> = cs.iter().map(|c| c.0).collect();
        assert_eq!(
            ids,
            [*b"fmt ", *b"data", *b"LIST", *b"cue ", *b"LIST", *b"id3 "]
        );
        let cue = &cs[3].1;
        assert_eq!(u32::from_le_bytes(cue[0..4].try_into().unwrap()), 2);
        let point = |i: usize, at: usize| {
            u32::from_le_bytes(cue[4 + 24 * i + at..8 + 24 * i + at].try_into().unwrap())
        };
        assert_eq!((point(1, 0), point(1, 4), point(1, 20)), (1, 3500, 3500));
        assert_eq!(&cue[4 + 24 + 8..4 + 24 + 12], b"data");
        let adtl = &cs[4].1;
        assert_eq!(&adtl[..4], b"adtl");
        let sub = chunks(&[&[0u8; 8][..], &adtl[..]].concat());
        let labels: Vec<_> = sub
            .iter()
            .map(|(id, b)| (id.to_vec(), b[0], text_of(b, 4)))
            .collect();
        assert_eq!(
            labels,
            [
                (b"labl".to_vec(), 0, "Doche – Pick Up The Pieces".into()),
                (b"labl".to_vec(), 1, "THE REFLEX – Pusherman".into()),
                (
                    b"note".to_vec(),
                    1,
                    "https://soundcloud.com/thereflex/pusherman".into()
                ),
            ]
        );
        let list = "00:00 Doche – Pick Up The Pieces\n\
                    00:03 THE REFLEX – Pusherman — https://soundcloud.com/thereflex/pusherman\n";
        assert_eq!(
            std::fs::read_to_string(path.with_extension("txt")).unwrap(),
            list
        );

        // As a tag reader sees it.
        use lofty::file::AudioFile;
        let mut file = File::open(&path).unwrap();
        let wav =
            lofty::iff::wav::WavFile::read_from(&mut file, lofty::config::ParseOptions::new())
                .unwrap();
        let info = wav.riff_info().expect("a LIST INFO");
        assert!(info.get("INAM").unwrap().starts_with("Earshot set, "));
        assert_eq!(info.get("ISFT"), Some("Earshot"));
        assert_eq!(info.get("ICMT"), Some(list.trim_end()));

        use lofty::id3::v2::{Frame, FrameId};
        use lofty::tag::Accessor;
        let id3 = wav.id3v2().expect("an ID3 tag");
        assert!(id3.title().unwrap().starts_with("Earshot set, "));
        assert_eq!(id3.comment().as_deref(), Some(list.trim_end()));
        let chapters: Vec<_> = id3
            .into_iter()
            .filter_map(|f| match f {
                Frame::Chapter(c) => Some(c),
                _ => None,
            })
            .collect();
        let tit2 = FrameId::Valid("TIT2".into());
        let got: Vec<_> = chapters
            .iter()
            .map(|c| {
                (
                    c.times.clone(),
                    c.children.get_text(&tit2).unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (0..3500, "Doche – Pick Up The Pieces".to_string()),
                (3500..5000, "THE REFLEX – Pusherman".to_string()),
            ]
        );
        let link = chapters[1].children.get(&FrameId::Valid("WXXX".into()));
        assert!(
            matches!(link, Some(Frame::UserUrl(u)) if u.content == "https://soundcloud.com/thereflex/pusherman"),
            "{link:?}"
        );
        assert!(
            id3.into_iter()
                .any(|f| matches!(f, Frame::TableOfContents(t) if t.entries.len() == 2))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marks_go_where_the_tracks_started() {
        let dir = std::env::temp_dir().join(format!("earshot-rec-marks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut e = stepped();
        let rate = e.info().sample_rate as u64;
        let rec = SetRecorder::start();
        rec.feed(e.take_master_tap());
        rec.record(dir.clone());
        // Playing since before the recording: at its start.
        let mark = |title: &str| TrackMark {
            title: title.into(),
            ..TrackMark::default()
        };
        rec.mark(Instant::now() - Duration::from_secs(60), mark("before"));
        rec.go();
        wait_for(&rec, "the file", |r| r.status().file.is_some());
        e.advance(rate as usize);
        wait_for(&rec, "a second", |r| r.status().frames >= rate);
        // Started half a second before the second's end.
        rec.mark(Instant::now() - Duration::from_millis(500), mark("during"));
        std::thread::sleep(TICK * 3);
        rec.stop();
        wait_for(&rec, "saved", |r| {
            !r.shared.lock().unwrap().events.is_empty()
        });
        let events = rec.take_events();
        let RecordEvent::Saved { files, tracks, .. } = &events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(*tracks, 2);
        let cs = chunks(&std::fs::read(&files[0]).unwrap());
        let cue = &cs.iter().find(|c| c.0 == *b"cue ").unwrap().1;
        let at = |i: usize| u32::from_le_bytes(cue[8 + 24 * i..12 + 24 * i].try_into().unwrap());
        assert_eq!(at(0), 0);
        let half = rate as i64 / 2;
        assert!(
            (at(1) as i64 - half).abs() < rate as i64 / 10,
            "{} vs {half}",
            at(1)
        );
        drop(rec);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stopped_while_waiting_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("earshot-rec-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut e = stepped();
        let rec = SetRecorder::start();
        rec.feed(e.take_master_tap());
        rec.record(dir.clone());
        e.advance(4800);
        std::thread::sleep(TICK * 3);
        rec.stop();
        std::thread::sleep(TICK * 3);
        assert!(rec.take_events().is_empty());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        drop(rec);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_audio_it_says_so() {
        let rec = SetRecorder::start();
        rec.record(std::env::temp_dir());
        wait_for(&rec, "the failure", |r| !r.status().recording);
        assert!(matches!(&rec.take_events()[..], [RecordEvent::Failed(_)]));
    }
}
