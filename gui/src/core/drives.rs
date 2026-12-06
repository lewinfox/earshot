//! USB sticks and other removable drives: which are plugged in (the mount table,
//! which [`watch`] waits on: the kernel wakes it when a drive is mounted or
//! unmounted, so sticks come and go as they're plugged in and out), which DJ
//! libraries are on them, whether earshot is using one (so
//! it isn't safe to pull out), copying tracks off one, and ejecting it.
//!
//! A drive is "in use" while a job holds it ([`Uses::hold`]): an export writing to
//! it, an import reading from it. When the last hold goes, the drive's filesystem is
//! flushed (`syncfs`), so everything earshot wrote is on the stick before the light
//! goes green.
//!
//! On Windows a stick is a drive letter (`windows`): its removable volumes, and
//! disks on the USB, SD or MMC bus. Windows says when one comes or goes (a hidden
//! window gets its device-change message); flushing and ejecting go to the volume
//! itself. Formatting isn't done there yet.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use earshot_engine::media::Location;

use super::hash;
use super::sources::SourceKind;
use super::store::Reader;

mod format;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(windows, test))]
mod windows;
pub use format::{fat_label, format};
/// Windows' news of devices coming and going (not only drives): the MIDI watcher
/// waits on one of its own (`midi::watch`).
#[cfg(windows)]
pub use windows::News as DeviceNews;

/// How long [`watch`] waits without news before looking anyway: a library written
/// onto a stick by another program doesn't change the mount table. (earshot looks
/// again itself after writing to one.)
const IDLE: Duration = Duration::from_secs(30);

/// Where desktops mount removable drives.
const ROOTS: [&str; 4] = ["/media", "/run/media", "/mnt", "/Volumes"];

/// Filesystems that are never drives.
#[cfg_attr(windows, allow(dead_code))] // the mount table's: Windows has none
const VIRTUAL: [&str; 14] = [
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "overlay",
    "autofs",
    "binfmt_misc",
    "debugfs",
    "tracefs",
    "securityfs",
    "pstore",
    "tmpfs",
];

/// A removable drive, mounted.
#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// Where it's mounted (on Windows, its drive letter's root: `E:\`).
    pub path: PathBuf,
    /// Its name: the volume label (on Linux and macOS, the mount point's last part).
    pub label: String,
    /// The block device (`/dev/sdb1`; on Windows the volume, `\\.\E:`), for ejecting.
    pub device: String,
    pub fstype: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub writable: bool,
    /// The DJ libraries on it: [`SourceKind::RekordboxUsb`], [`SourceKind::SeratoUsb`].
    pub libraries: Vec<SourceKind>,
    /// Nothing on it but what operating systems leave ([`clutter`]).
    pub empty: bool,
}

impl Drive {
    /// Why a library of `kind` can't be written to it as it is, so it should be
    /// formatted first: another program's library is on it (a stick holds one), it
    /// isn't FAT32, or it has other files on it. A stick with this kind of library
    /// already is fine.
    pub fn needs_format(&self, kind: SourceKind) -> Option<String> {
        if self.libraries.contains(&kind) {
            return None;
        }
        if let Some(other) = self.libraries.first() {
            return Some(format!(
                "It has a {} library on it, and a stick holds one kind.",
                other.label().trim_end_matches(" USB")
            ));
        }
        if !self.fstype.is_empty() && !matches!(self.fstype.as_str(), "vfat" | "msdos") {
            return Some(format!("It's {}, not FAT32.", fs_name(&self.fstype)));
        }
        if !self.empty {
            return Some("It has other files on it.".into());
        }
        None
    }

    /// What's worth knowing about its filesystem, for DJ players.
    pub fn notes(&self) -> Option<&'static str> {
        match self.fstype.as_str() {
            "ntfs" | "ntfs3" => Some(
                "NTFS: rekordbox won't write to it, macOS only reads it and no player reads it. \
                 Use FAT32, or exFAT for a laptop only.",
            ),
            "exfat" | "fuseblk" => Some(
                "exFAT (or another FUSE filesystem): fine on a laptop and a CDJ-3000; \
                 CDJ-2000NXS2 and older players only read FAT32.",
            ),
            _ => None,
        }
    }

    /// The library of `kind` on it, as a source would have it: where, and Serato's
    /// volume root.
    pub fn library_location(&self, kind: SourceKind) -> (PathBuf, Option<String>) {
        match kind {
            SourceKind::SeratoUsb => (
                self.path.join("_Serato_"),
                Some(self.path.to_string_lossy().into_owned()),
            ),
            _ => (self.path.clone(), None),
        }
    }

    /// Which stick it is, for the icon stack (its mount point, hashed: the same
    /// stick plugged in again usually gets the same one).
    pub fn id(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        self.path.hash(&mut h);
        h.finish()
    }

    /// `p` is on this drive.
    pub fn holds(&self, p: &Path) -> bool {
        p.starts_with(&self.path)
    }
}

/// A filesystem type as people know it.
fn fs_name(fstype: &str) -> &str {
    match fstype {
        "exfat" => "exFAT",
        "ntfs" | "ntfs3" | "fuseblk" => "NTFS",
        "hfsplus" | "hfs" => "HFS+",
        "apfs" => "APFS",
        "ext4" | "ext3" | "ext2" => "a Linux filesystem",
        other => other,
    }
}

/// What operating systems leave on a stick of their own accord (hidden files too,
/// which [`read_dir`] leaves out).
fn clutter(name: &str) -> bool {
    matches!(
        name,
        "System Volume Information" | "$RECYCLE.BIN" | "lost+found"
    )
}

/// Nothing at `root` but [`clutter`].
fn is_empty(root: &Path) -> bool {
    read_dir(root).is_ok_and(|v| v.iter().all(|e| clutter(&e.name)))
}

/// The DJ libraries in a folder (a drive's root).
pub fn libraries_at(root: &Path) -> Vec<SourceKind> {
    let mut out = vec![];
    let rekordbox = ["PIONEER", ".PIONEER"].iter().any(|d| {
        let rb = root.join(d).join("rekordbox");
        rb.join("export.pdb").is_file() || rb.join("exportLibrary.db").is_file()
    });
    if rekordbox {
        out.push(SourceKind::RekordboxUsb);
    }
    if root.join("_Serato_").join("database V2").is_file() {
        out.push(SourceKind::SeratoUsb);
    }
    out
}

/// `/proc/mounts` writes spaces and the like as octal (`\040`).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && let Ok(n) = u8::from_str_radix(&s[i + 1..i + 4], 8)
        {
            out.push(n);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Every mount in a mount table (`/proc/self/mounts`'s text), as (device, mount
/// point, fstype).
fn parse_all_mounts(text: &str) -> Vec<(String, PathBuf, String)> {
    text.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let (device, at, fstype) = (f.next()?, unescape(f.next()?), f.next()?);
            Some((device.to_owned(), PathBuf::from(at), fstype.to_owned()))
        })
        .collect()
}

/// The removable drives in a mount table: mounts below one of [`ROOTS`] (not a
/// root's own mount), as (device, mount point, fstype).
#[cfg_attr(windows, allow(dead_code))] // Windows has no mount table
fn parse_mounts(text: &str) -> Vec<(String, PathBuf, String)> {
    parse_all_mounts(text)
        .into_iter()
        .filter(|(_, at, fstype)| {
            let below_root = ROOTS
                .iter()
                .any(|r| at.starts_with(r) && at != Path::new(r));
            below_root && !VIRTUAL.contains(&fstype.as_str())
        })
        .collect()
}

/// Total and free bytes, and whether we may write to it.
#[cfg(unix)]
fn space(at: &Path) -> (u64, u64, bool) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(at.as_os_str().as_bytes()) else {
        return (0, 0, false);
    };
    // SAFETY: `c` is a valid C string; `st` is plain data statvfs fills in.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0;
    let writable = unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0;
    if !ok {
        return (0, 0, writable);
    }
    let block = st.f_frsize as u64;
    (
        st.f_blocks as u64 * block,
        st.f_bavail as u64 * block,
        writable,
    )
}

#[cfg(windows)]
fn space(at: &Path) -> (u64, u64, bool) {
    windows::space(at)
}

/// Neither: nothing is known.
#[cfg(not(any(unix, windows)))]
fn space(_: &Path) -> (u64, u64, bool) {
    (0, 0, false)
}

/// Wait up to a second for the kernel to say the mount table changed (the open
/// `/proc/self/mounts` is readable as "priority" data then).
#[cfg(unix)]
fn mounts_changed(mounts: &fs::File) -> bool {
    use std::os::fd::AsRawFd;
    let mut p = libc::pollfd {
        fd: mounts.as_raw_fd(),
        events: libc::POLLPRI | libc::POLLERR,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut p, 1, 1000) != 0 }
}

/// Windows has no `/proc/self/mounts` to open, so [`watch`] never asks.
#[cfg(not(unix))]
fn mounts_changed(_: &fs::File) -> bool {
    std::thread::sleep(Duration::from_secs(1));
    false
}

/// A drive as the system lists it: (device, where it's mounted, filesystem, and its
/// label where that isn't the mount point's name).
type Mounted = (String, PathBuf, String, Option<String>);

/// The removable drives mounted now, as the system lists them.
#[cfg(not(windows))]
fn mounted() -> Vec<Mounted> {
    match fs::read_to_string("/proc/self/mounts") {
        Ok(text) => parse_mounts(&text)
            .into_iter()
            .map(|(device, at, fstype)| (device, at, fstype, None))
            .collect(),
        // macOS: everything under /Volumes but the system disk's link.
        Err(_) => fs::read_dir("/Volumes")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| !p.is_symlink() && p.is_dir())
            .map(|p| (String::new(), p, String::new(), None))
            .collect(),
    }
}

/// The sticks with a drive letter now (`windows::volumes`).
#[cfg(windows)]
fn mounted() -> Vec<Mounted> {
    windows::volumes()
        .into_iter()
        .map(|v| (v.device, v.path, v.fstype, Some(v.label)))
        .collect()
}

/// The removable drives mounted now.
pub fn list() -> Vec<Drive> {
    mounted()
        .into_iter()
        .map(|(device, path, fstype, label)| {
            let (total_bytes, free_bytes, writable) = space(&path);
            Drive {
                label: label.unwrap_or_else(|| {
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |n| n.to_string_lossy().into(),
                    )
                }),
                libraries: libraries_at(&path),
                empty: is_empty(&path),
                device,
                fstype,
                total_bytes,
                free_bytes,
                writable,
                path,
            }
        })
        .collect()
}

/// Watch the drives on a thread of its own; `changed` hears the whole list each
/// time it differs (and once at the start). On Linux the thread sleeps until the
/// kernel says the mount table changed (`/proc/self/mounts` is readable as
/// "priority" data then), or for [`IDLE`]; on Windows and macOS until the system says
/// a drive came or went (`windows::News`, `macos::News`), or for [`IDLE`]. Where none
/// of those can be had it looks every 2 s. The thread ends within a second of `stop`
/// being set.
pub fn watch(stop: Arc<AtomicBool>, changed: impl Fn(Vec<Drive>) + Send + 'static) {
    std::thread::Builder::new()
        .name("earshot-drives".into())
        .spawn(move || {
            let mounts = fs::File::open("/proc/self/mounts").ok();
            // (Made here: Windows' is a window, which is this thread's.)
            #[cfg(windows)]
            let news = windows::News::new();
            #[cfg(target_os = "macos")]
            let news = macos::News::new();
            // A drive just came or went: look once more in a second, as its drive
            // letter (or its mount, on macOS) can trail the news of it.
            #[cfg(any(windows, target_os = "macos"))]
            let mut again = false;
            let mut last: Option<Vec<Drive>> = None;
            loop {
                let mut now = list();
                // Free space moves while something writes; a MB is enough to show.
                for d in &mut now {
                    d.free_bytes = d.free_bytes / 1_000_000 * 1_000_000;
                }
                if last.as_ref() != Some(&now) {
                    last = Some(now.clone());
                    changed(now);
                }
                match &mounts {
                    Some(f) => {
                        // A second at a time, to notice `stop`.
                        let until = std::time::Instant::now() + IDLE;
                        loop {
                            if stop.load(Ordering::Relaxed) {
                                return;
                            }
                            if mounts_changed(f) || std::time::Instant::now() >= until {
                                break;
                            }
                        }
                        // Reading this same open file to the end clears the news
                        // (`list` reads its own copy).
                        use std::io::{Read, Seek};
                        let mut f = f;
                        let _ = f.seek(io::SeekFrom::Start(0));
                        let _ = f.read_to_end(&mut vec![]);
                    }
                    None => {
                        #[cfg(any(windows, target_os = "macos"))]
                        if let Some(news) = &news {
                            let wait = if again { Duration::from_secs(1) } else { IDLE };
                            let until = std::time::Instant::now() + wait;
                            again = false;
                            // A second at a time, to notice `stop`.
                            loop {
                                if stop.load(Ordering::Relaxed) {
                                    return;
                                }
                                if news.wait(Duration::from_secs(1)) {
                                    again = true;
                                    break;
                                }
                                if std::time::Instant::now() >= until {
                                    break;
                                }
                            }
                            continue;
                        }
                        // Nothing to wait on: look every two seconds.
                        std::thread::sleep(Duration::from_secs(1));
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        })
        .expect("start the drive watcher");
}

/// Sets its flag when dropped: hand the flag to [`watch`] to end its thread when the
/// owner goes.
#[derive(Default)]
pub struct StopOnDrop(pub Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Write everything cached for the filesystem at `at` to the drive.
#[cfg(windows)]
pub fn flush(at: &Path) {
    windows::flush(at);
}

/// Write everything cached for the filesystem at `at` to the drive.
#[cfg(not(windows))]
pub fn flush(at: &Path) {
    let Ok(f) = fs::File::open(at) else { return };
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: a valid open file descriptor.
        unsafe { libc::syncfs(f.as_raw_fd()) };
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // macOS (and other unixes) have no syncfs: flush all filesystems instead.
        // Heavier, but flush is best effort and only runs after a copy or on eject.
        let _ = f;
        // SAFETY: sync takes no arguments and can't fail.
        unsafe { libc::sync() };
    }
    #[cfg(not(unix))]
    let _ = f;
}

/// The drives jobs are using, shared between the UI and the jobs' threads.
#[derive(Clone, Default)]
pub struct Uses(Arc<Mutex<HashMap<PathBuf, usize>>>);

impl Uses {
    /// Mark `drive` in use until the returned hold is dropped (then it's flushed).
    pub fn hold(&self, drive: &Path) -> Hold {
        *self.0.lock().unwrap().entry(drive.to_owned()).or_default() += 1;
        Hold {
            uses: self.clone(),
            drive: drive.to_owned(),
        }
    }

    /// Something is using `drive`: it isn't safe to remove.
    pub fn busy(&self, drive: &Path) -> bool {
        self.0.lock().unwrap().get(drive).is_some_and(|&n| n > 0)
    }
}

/// A drive in use: see [`Uses::hold`].
pub struct Hold {
    uses: Uses,
    drive: PathBuf,
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Flushed while still held, so the light is red until it's done.
        flush(&self.drive);
        let mut m = self.uses.0.lock().unwrap();
        if let Some(n) = m.get_mut(&self.drive) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.drive);
            }
        }
    }
}

/// Take a drive out of use and eject it, so Windows shows it as safe to remove.
/// Blocking. Fails while anything has a file on it open.
#[cfg(windows)]
pub fn eject(d: &Drive) -> Result<(), String> {
    windows::eject(&d.device)
}

/// Unmount a drive and power it off, so it can be pulled out. Blocking.
#[cfg(not(windows))]
pub fn eject(d: &Drive) -> Result<(), String> {
    flush(&d.path);
    let run = |cmd: &str, args: &[&str]| -> Result<(), String> {
        let out = Command::new(cmd)
            .args(args)
            .output()
            .map_err(|e| format!("{cmd}: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    };
    if cfg!(target_os = "macos") {
        return run("diskutil", &["eject", &d.path.to_string_lossy()]);
    }
    if d.device.starts_with("/dev/") {
        run(
            "udisksctl",
            &["unmount", "--no-user-interaction", "-b", &d.device],
        )?;
        // Unmounted is safe to pull out; powering off is a courtesy some drives refuse.
        let _ = run(
            "udisksctl",
            &["power-off", "--no-user-interaction", "-b", &d.device],
        );
        return Ok(());
    }
    run("gio", &["mount", "-e", &d.path.to_string_lossy()])
}

// ---- copying tracks off a stick ---------------------------------------------------------

/// How a copy went.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    /// Copied into the music folder.
    pub copied: usize,
    /// Already in earshot (the same audio) or already copied: not copied again.
    pub already: usize,
    /// Couldn't be copied, with why.
    pub failed: Vec<String>,
}

/// Where a stick's file goes: `dest/<stick label>/<its path on the stick>`, without
/// Rekordbox's `Contents` folder at the front.
pub fn copy_path(file: &Path, stick: &Path, label: &str, dest: &Path) -> PathBuf {
    let rel = file.strip_prefix(stick).unwrap_or(file);
    let rel = rel.strip_prefix("Contents").unwrap_or(rel);
    let rel: PathBuf = rel
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .collect();
    dest.join(label).join(rel)
}

/// Copy `files` (on the stick at `stick`) into the music folder `dest`. Each is
/// checked against earshot's tracks first: one with the same audio is used instead
/// of a copy. Returns where each file is now (the copy, or earshot's own).
/// `progress` hears (files done, of) before each.
pub fn copy_in(
    reader: &Reader,
    files: &[PathBuf],
    stick: &Path,
    label: &str,
    dest: &Path,
    mut progress: impl FnMut(usize, usize),
) -> (HashMap<PathBuf, PathBuf>, Copied) {
    let mut out = HashMap::new();
    let mut report = Copied::default();
    for (i, f) in files.iter().enumerate() {
        progress(i, files.len());
        let to = copy_path(f, stick, label, dest);
        let size = |p: &Path| fs::metadata(p).map(|m| m.len()).ok();
        if to.is_file() && size(&to) == size(f) {
            report.already += 1;
            out.insert(f.clone(), to);
            continue;
        }
        let known = hash::content_hash(&Location::File(f.clone()))
            .ok()
            .and_then(|h| reader.file_with_hash(&h).ok().flatten());
        if let Some(ours) = known {
            report.already += 1;
            out.insert(f.clone(), ours);
            continue;
        }
        match copy_one(f, &to) {
            Ok(()) => {
                report.copied += 1;
                out.insert(f.clone(), to);
            }
            Err(e) => report.failed.push(format!("{}: {e}", f.display())),
        }
    }
    (out, report)
}

/// Copy through a temporary name, so a half-copied file never looks like a track.
fn copy_one(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = to.with_extension("earshot-part");
    fs::copy(from, &tmp)?;
    fs::rename(&tmp, to)
}

/// One entry of a folder on a stick, for the file browser.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// An audio file earshot plays.
    pub audio: bool,
}

/// What's in a folder: folders first, then files, each by name; hidden ones left out.
pub fn read_dir(dir: &Path) -> io::Result<Vec<Entry>> {
    let mut out: Vec<Entry> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let meta = e.metadata().ok()?;
            let path = e.path();
            let audio = !meta.is_dir() && super::library::is_audio(&path);
            Some(Entry {
                name,
                dir: meta.is_dir(),
                size: meta.len(),
                audio,
                path,
            })
        })
        .collect();
    out.sort_by_key(|a| (!a.dir, a.name.to_lowercase()));
    Ok(out)
}

/// The audio files in and below `paths` (files, or folders walked through).
pub fn audio_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut stack: Vec<PathBuf> = paths.iter().rev().cloned().collect();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            if let Ok(entries) = read_dir(&p) {
                stack.extend(entries.into_iter().rev().map(|e| e.path));
            }
        } else if super::library::is_audio(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder of its own for a test.
    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("earshot-drives-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sticks_are_mounts_below_the_usual_places() {
        let text = "\
/dev/nvme0n1p2 / ext4 rw 0 0
proc /proc proc rw 0 0
/dev/sdb1 /media/lewin/MY\\040STICK vfat rw 0 0
tmpfs /run/media tmpfs rw 0 0
/dev/sdc1 /run/media/lewin/SERATO exfat rw 0 0
/dev/sdd1 /mnt ext4 rw 0 0
";
        let m = parse_mounts(text);
        assert_eq!(
            m,
            [
                (
                    "/dev/sdb1".into(),
                    "/media/lewin/MY STICK".into(),
                    "vfat".into()
                ),
                (
                    "/dev/sdc1".into(),
                    "/run/media/lewin/SERATO".into(),
                    "exfat".into()
                ),
            ]
        );
    }

    #[test]
    fn libraries_are_found_by_their_files() {
        let dir = scratch("libraries");
        assert!(libraries_at(&dir).is_empty());
        let rekordbox = dir.join("PIONEER").join("rekordbox");
        fs::create_dir_all(&rekordbox).unwrap();
        fs::write(rekordbox.join("export.pdb"), b"").unwrap();
        fs::create_dir_all(dir.join("_Serato_")).unwrap();
        fs::write(dir.join("_Serato_").join("database V2"), b"").unwrap();
        assert_eq!(
            libraries_at(&dir),
            [SourceKind::RekordboxUsb, SourceKind::SeratoUsb]
        );
    }

    #[test]
    fn a_stick_needs_formatting_unless_its_clean_fat32_or_has_the_library() {
        let dir = scratch("clean");
        let mut d = Drive {
            path: dir.clone(),
            label: "S".into(),
            device: "/dev/sdb1".into(),
            fstype: "vfat".into(),
            total_bytes: 0,
            free_bytes: 0,
            writable: true,
            libraries: vec![],
            empty: true,
        };
        let rb = SourceKind::RekordboxUsb;
        assert_eq!(d.needs_format(rb), None);
        fs::create_dir_all(dir.join("System Volume Information")).unwrap();
        fs::write(dir.join(".DS_Store"), b"").unwrap();
        assert!(is_empty(&dir));
        fs::write(dir.join("song.mp3"), b"").unwrap();
        assert!(!is_empty(&dir));
        d.empty = false;
        assert!(d.needs_format(rb).unwrap().contains("other files"));
        d.fstype = "exfat".into();
        assert!(d.needs_format(rb).unwrap().contains("exFAT"));
        d.libraries = vec![SourceKind::SeratoUsb];
        assert!(d.needs_format(rb).unwrap().contains("Serato"));
        assert_eq!(d.needs_format(SourceKind::SeratoUsb), None);
    }

    #[test]
    fn copies_go_under_the_sticks_name_without_contents() {
        let stick = Path::new("media").join("s").join("STICK");
        let music = Path::new("home").join("me").join("Music");
        let in_album = |p: PathBuf| p.join("Artist").join("Album").join("a.mp3");
        let p = copy_path(&in_album(stick.join("Contents")), &stick, "STICK", &music);
        assert_eq!(p, in_album(music.join("STICK")));
    }

    #[test]
    fn a_hold_marks_the_drive_busy_until_dropped() {
        let dir = scratch("hold");
        let uses = Uses::default();
        let h = uses.hold(&dir);
        let h2 = uses.hold(&dir);
        assert!(uses.busy(&dir));
        drop(h);
        assert!(uses.busy(&dir));
        drop(h2);
        assert!(!uses.busy(&dir));
    }
}
