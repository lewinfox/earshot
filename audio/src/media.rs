//! Where a track's audio is, and getting its bytes: everything that reads audio
//! (decoding, tags, cover art, the audio hash) goes through [`Location::open`] or
//! [`Location::peek`], so a new kind of place (a remote object, a streaming service)
//! is one more [`Remote`] and nothing else changes.
//!
//! Stored in the database as bytes ([`Location::to_bytes`]): a local path's raw bytes,
//! or a URL (`scheme://…`).
//!
//! A URL is read through the [`Remote`] registered for its scheme ([`register`]): the
//! app registers one for `s3://` (its bucket sources). Audio is never decoded off the
//! network: [`Location::open`] has the remote fetch a local copy first, and only
//! [`Location::peek`] (tags, cover art) reads a remote object in place, a few ranges
//! of it.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

/// Bytes to read a track from: seekable, so formats with their index at the end
/// (MP4) and the audio hash's ranges work.
pub trait Media: Read + Seek + Send + Sync {
    /// Its length in bytes, if known.
    fn len(&self) -> Option<u64>;

    /// It's known to hold no bytes.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
}

impl Media for File {
    fn len(&self) -> Option<u64> {
        self.metadata().ok().map(|m| m.len())
    }
}

/// What reads one scheme's URLs (`s3://…`): registered by the app ([`register`]).
pub trait Remote: Send + Sync {
    /// The local copy of the whole object, if there's one already. Never waits on
    /// the network.
    fn cached(&self, url: &str) -> Option<PathBuf>;
    /// A local copy of the whole object, fetched first if there's none. Blocking.
    fn fetch(&self, url: &str) -> Result<PathBuf, String>;
    /// The object where it is, read a range at a time: for tags and cover art, which
    /// are a small part of it.
    fn peek(&self, url: &str) -> Result<Box<dyn Media>, String>;
}

fn remotes() -> &'static RwLock<HashMap<String, Arc<dyn Remote>>> {
    static REMOTES: OnceLock<RwLock<HashMap<String, Arc<dyn Remote>>>> = OnceLock::new();
    REMOTES.get_or_init(Default::default)
}

/// Read `scheme://…` URLs through `remote` from now on (replacing the scheme's
/// earlier one).
pub fn register(scheme: &str, remote: Arc<dyn Remote>) {
    remotes()
        .write()
        .unwrap()
        .insert(scheme.to_ascii_lowercase(), remote);
}

/// The remote registered for a URL's scheme.
fn remote_for(url: &str) -> Result<Arc<dyn Remote>, String> {
    let scheme = url.split("://").next().unwrap_or("").to_ascii_lowercase();
    remotes()
        .read()
        .unwrap()
        .get(&scheme)
        .cloned()
        .ok_or_else(|| format!("{url}: reading audio from {scheme}:// isn't supported"))
}

/// Where a track's audio is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// A file on this computer.
    File(PathBuf),
    /// Anywhere else, by URL: `s3://bucket/key`, a streaming service's own scheme.
    /// Read through its scheme's [`Remote`].
    Url(String),
}

impl Location {
    /// From its stored form: a URL if it starts `scheme://`, else a local path.
    pub fn from_bytes(b: Vec<u8>) -> Location {
        if let Some(i) = b.windows(3).position(|w| w == b"://")
            && i > 0
            && b[..i]
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(c))
            && let Ok(url) = String::from_utf8(b.clone())
        {
            return Location::Url(url);
        }
        Location::File(path_from_bytes(b))
    }

    /// Its stored form (see [`Location::from_bytes`]).
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Location::File(p) => path_to_bytes(p),
            Location::Url(u) => u.as_bytes().to_vec(),
        }
    }

    /// The local file, if it is one.
    pub fn as_file(&self) -> Option<&Path> {
        match self {
            Location::File(p) => Some(p),
            Location::Url(_) => None,
        }
    }

    /// Its last path segment ("Song.mp3").
    pub fn file_name(&self) -> String {
        match self {
            Location::File(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Location::Url(u) => {
                // A web address ends at its query or fragment. An object's key
                // (`s3://bucket/key`) is taken as it is: `?` and `#` are part of
                // plenty of file names.
                let web = u.starts_with("http://") || u.starts_with("https://");
                let path = match web {
                    true => u.split(['?', '#']).next().unwrap_or(u),
                    false => u.as_str(),
                };
                path.rsplit('/').next().unwrap_or(path).to_string()
            }
        }
    }

    /// The file name's extension, lower case ("mp3"): what kind of audio it is.
    pub fn extension(&self) -> Option<String> {
        let name = self.file_name();
        let (stem, ext) = name.rsplit_once('.')?;
        (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_lowercase())
    }

    /// Open the whole of it for reading: a remote object is fetched to a local copy
    /// first ([`Location::local`]), so this can take as long as the download.
    pub fn open(&self) -> Result<Box<dyn Media>, String> {
        open_file(&self.local()?)
    }

    /// Open it to read a little of it (tags, cover art): a remote object that has no
    /// local copy is read where it is, only the ranges asked for.
    pub fn peek(&self) -> Result<Box<dyn Media>, String> {
        match self {
            Location::File(p) => open_file(p),
            Location::Url(u) => {
                let remote = remote_for(u)?;
                match remote.cached(u) {
                    Some(p) => open_file(&p),
                    None => remote.peek(u),
                }
            }
        }
    }

    /// A file on this computer holding it: the file itself, or a remote object's
    /// local copy, fetched first if there's none. Blocking.
    pub fn local(&self) -> Result<PathBuf, String> {
        match self {
            Location::File(p) => Ok(p.clone()),
            Location::Url(u) => remote_for(u)?.fetch(u),
        }
    }

    /// The file on this computer holding it, if there's one now: [`Location::local`]
    /// without fetching anything.
    pub fn here(&self) -> Option<PathBuf> {
        match self {
            Location::File(p) => Some(p.clone()),
            Location::Url(u) => remote_for(u).ok()?.cached(u),
        }
    }
}

fn open_file(p: &Path) -> Result<Box<dyn Media>, String> {
    File::open(p)
        .map(|f| Box::new(f) as Box<dyn Media>)
        .map_err(|e| format!("{}: {e}", p.display()))
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::File(p) => write!(f, "{}", p.display()),
            Location::Url(u) => f.write_str(u),
        }
    }
}

impl From<PathBuf> for Location {
    fn from(p: PathBuf) -> Location {
        Location::File(p)
    }
}

impl From<&Path> for Location {
    fn from(p: &Path) -> Location {
        Location::File(p.to_path_buf())
    }
}

/// A path's raw bytes (lossy where the OS has no byte form).
pub fn path_to_bytes(p: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        p.to_string_lossy().as_bytes().to_vec()
    }
}

/// A path from its raw bytes ([`path_to_bytes`]).
pub fn path_from_bytes(b: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(b))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&b).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_form_round_trips_and_tells_urls_from_paths() {
        for l in [
            Location::File(Path::new("music").join("a b").join("Song.MP3")),
            // A file whose name looks like a URL's start is still a file.
            Location::File(Path::new("relative").join("odd://name.flac")),
            Location::Url("s3://bucket/house/track.flac".into()),
            Location::Url("https://example.com/x/y.m4a?sig=1".into()),
        ] {
            assert_eq!(Location::from_bytes(l.to_bytes()), l);
        }
        let u = Location::Url("https://example.com/x/y.M4A?sig=1".into());
        assert_eq!(
            (u.file_name().as_str(), u.extension()),
            ("y.M4A", Some("m4a".into()))
        );
        assert_eq!(
            Location::File(Path::new("m").join(".hidden")).extension(),
            None
        );
        let o = Location::Url("s3://bucket/a/Track #3 (why?).FLAC".into());
        assert_eq!(
            (o.file_name().as_str(), o.extension()),
            ("Track #3 (why?).FLAC", Some("flac".into()))
        );
    }

    #[test]
    fn files_open_and_unknown_schemes_say_they_cant() {
        let p = std::env::temp_dir().join(format!("earshot-media-{}.bin", std::process::id()));
        std::fs::write(&p, b"12345").unwrap();
        let mut m = Location::File(p.clone()).open().unwrap();
        assert_eq!(m.len(), Some(5));
        let mut s = String::new();
        m.read_to_string(&mut s).unwrap();
        assert_eq!(s, "12345");
        std::fs::remove_file(&p).unwrap();
        let at = Location::Url("nosuch://b/k.mp3".into());
        for e in [at.open().err().unwrap(), at.peek().err().unwrap()] {
            assert!(e.contains("isn't supported"), "{e}");
        }
        assert_eq!(at.here(), None);
    }

    /// A remote whose objects are files in a folder: `fetch` copies one to `<name>.copy`.
    struct Folder(PathBuf);

    impl Folder {
        fn object(&self, url: &str) -> PathBuf {
            self.0.join(url.rsplit('/').next().unwrap())
        }
    }

    impl Remote for Folder {
        fn cached(&self, url: &str) -> Option<PathBuf> {
            let copy = self.object(url).with_extension("copy");
            copy.is_file().then_some(copy)
        }

        fn fetch(&self, url: &str) -> Result<PathBuf, String> {
            let copy = self.object(url).with_extension("copy");
            std::fs::copy(self.object(url), &copy).map_err(|e| e.to_string())?;
            Ok(copy)
        }

        fn peek(&self, url: &str) -> Result<Box<dyn Media>, String> {
            open_file(&self.object(url))
        }
    }

    #[test]
    fn a_url_is_read_through_its_schemes_remote() {
        let dir = std::env::temp_dir().join(format!("earshot-remote-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("k.mp3"), b"abc").unwrap();
        register("testremote", Arc::new(Folder(dir.clone())));
        let at = Location::Url("testremote://b/k.mp3".into());
        let read = |m: Result<Box<dyn Media>, String>| {
            let mut s = String::new();
            m.unwrap().read_to_string(&mut s).unwrap();
            s
        };
        // Peeking reads it where it is; nothing is copied.
        assert_eq!(read(at.peek()), "abc");
        assert_eq!(at.here(), None);
        // Opening fetches the local copy, which is then what's read.
        assert_eq!(read(at.open()), "abc");
        assert_eq!(at.here(), Some(dir.join("k.copy")));
        assert_eq!(at.local().unwrap(), dir.join("k.copy"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
