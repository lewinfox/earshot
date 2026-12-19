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

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use earshot_engine::MasterTap;

/// The recordings folder until one is chosen (Settings > Audio): in the home folder.
pub const DEFAULT_FOLDER: &str = "earshot_recordings";
/// How often the thread empties the tap (it holds about ten seconds).
const TICK: Duration = Duration::from_millis(20);
/// How often the file's header is brought up to date, and the file flushed.
const HEADER_EVERY: Duration = Duration::from_secs(2);
/// A part this big ends and the next starts: under WAV's 4 GB, with room to spare.
const PART_BYTES: u64 = 4_000_000_000;
const CHANNELS: u16 = 2;
const BYTES_PER_SAMPLE: u16 = 3;
const HEADER_BYTES: u64 = 44;

/// The recordings folder when none is chosen: `$HOME/earshot_recordings`.
pub fn default_folder() -> PathBuf {
    directories::UserDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
        .join(DEFAULT_FOLDER)
}

/// How the recording is going, for the button and its counter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// Recording (from the moment it's asked for).
    pub recording: bool,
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
            s.status = Status {
                recording: true,
                ..Status::default()
            };
        }
    }

    /// Stop recording and finish the file.
    pub fn stop(&self) {
        let mut s = self.shared.lock().unwrap();
        s.want = None;
        s.status.recording = false;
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
    /// The file name, less `.wav` (and `-partN`).
    stem: String,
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
    /// open, it's full, or it's at another rate.
    fn write(&mut self, samples: &[f32], rate: u32) -> io::Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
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
        let f = self.file.as_mut().expect("a file");
        f.write(samples)?;
        self.frames += (samples.len() / CHANNELS as usize) as u64;
        if f.header_at.elapsed() >= HEADER_EVERY {
            f.update_header()?;
        }
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        match self.file.take() {
            Some(f) => f.finish(),
            None => Ok(()),
        }
    }
}

fn run(shared: &Mutex<Shared>) {
    let mut tap: Option<MasterTap> = None;
    let mut session: Option<Session> = None;
    let mut buf: Vec<f32> = Vec::new();
    loop {
        let (new_tap, want, quit) = {
            let mut s = shared.lock().unwrap();
            (s.tap.take(), s.want.clone(), s.quit)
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
                    (Some(t), Ok(())) => {
                        let mut sess = Session {
                            folder: folder.clone(),
                            stem: file_stem(),
                            file: None,
                            parts: 0,
                            files: vec![],
                            frames: 0,
                            dropped: 0,
                            dropped_seen: 0,
                        };
                        // The file is made now, so a folder that can't be written to
                        // says so at once.
                        match sess.write(&[0.0; CHANNELS as usize], t.sample_rate) {
                            Ok(()) => {
                                begin(t, &mut sess);
                                session = Some(sess);
                            }
                            Err(e) => {
                                failed =
                                    Some(format!("Can't record into {}: {e}", folder.display()))
                            }
                        }
                    }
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
                if let Err(e) = sess.close() {
                    failed.get_or_insert(write_failed(&e));
                }
                let files = std::mem::take(&mut sess.files);
                eprintln!("[record] stopped: {length:?} in {files:?}");
                session = None;
                shared
                    .lock()
                    .unwrap()
                    .events
                    .push(RecordEvent::Saved { files, length });
            }
            (_, Some(sess)) => {
                if let Some(t) = tap.as_mut()
                    && let Err(e) = drain(t, sess, &mut buf)
                {
                    failed = Some(write_failed(&e));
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
                    frames: sess.frames,
                    rate: sess.file.as_ref().map_or(s.status.rate, |f| f.rate),
                    dropped: sess.dropped,
                    file: sess.file.as_ref().map(|f| f.path.clone()),
                };
            }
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
        };
        f.out.write_all(&header(rate, 0))?;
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

    /// Write the lengths into the header, and everything so far to the disk.
    fn update_header(&mut self) -> io::Result<()> {
        let h = header(self.rate, self.data_bytes);
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&h)?;
        self.out
            .seek(SeekFrom::Start(HEADER_BYTES + self.data_bytes))?;
        self.out.flush()?;
        self.header_at = Instant::now();
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.update_header()?;
        self.out.get_ref().sync_all()
    }
}

/// A sample in -1..1 as 24-bit little-endian PCM (louder is clipped).
fn to_24_bit(s: f32) -> [u8; 3] {
    let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
    let b = v.to_le_bytes();
    [b[0], b[1], b[2]]
}

/// The 44-byte header of a 24-bit PCM stereo WAV with `data_bytes` of samples.
fn header(rate: u32, data_bytes: u64) -> [u8; HEADER_BYTES as usize] {
    let data = data_bytes.min(u32::MAX as u64 - 36) as u32;
    let block = CHANNELS * BYTES_PER_SAMPLE;
    let mut h = [0u8; HEADER_BYTES as usize];
    let mut w = &mut h[..];
    let mut put = |b: &[u8]| {
        w[..b.len()].copy_from_slice(b);
        w = &mut std::mem::take(&mut w)[b.len()..];
    };
    put(b"RIFF");
    put(&(36 + data).to_le_bytes());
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
        wait_for(&rec, "the file", |r| r.status().file.is_some());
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
        let RecordEvent::Saved { files, length } = &events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(files, &vec![path.clone()]);
        assert!(length.as_secs_f64() >= 1.0);
        let bytes = std::fs::read(&path).unwrap();
        let (r, ch, data, bits, format) = read_header(&bytes);
        assert_eq!((r, ch, bits, format), (rate, 2, 24, 1));
        assert_eq!(data as usize, bytes.len() - 44);
        assert_eq!(data % 6, 0, "whole frames");
        assert!(data as u64 / 6 >= rate as u64);

        // Again: a new file, and nothing of before in it.
        e.advance(1024);
        rec.record(dir.clone());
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

    #[test]
    fn without_audio_it_says_so() {
        let rec = SetRecorder::start();
        rec.record(std::env::temp_dir());
        wait_for(&rec, "the failure", |r| !r.status().recording);
        assert!(matches!(&rec.take_events()[..], [RecordEvent::Failed(_)]));
    }
}
