//! Deck and audio settings (tempo ranges, keylock and quantise), and the Flow canvas's: engine and app state, kept in the Store's `settings`
//! table as JSON. (The UI's own preferences, like the layout, are kept by the UI.)

use earshot_engine::{HotcueMode, TempoRange, XfCurve};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::collections::CollectionId;
use super::player::AudioSettings;
use super::sampler::Bank;
use super::store::{Reader, StoreCmd};

/// [`AudioSettings`]: the output device, buffer size and routing.
pub const AUDIO: &str = "audio.output";
/// Each deck's tempo fader range, deck 1 first.
pub const TEMPO_RANGES: &str = "decks.tempo_ranges";
/// Each player's options ([`DeckOptions`]), by `DeckId::index()`: decks 1-4, then
/// Prepare's player.
pub const DECK_OPTIONS: &str = "decks.options";
/// What hot cues do on a stopped deck ([`HotcueMode`]).
pub const HOTCUE_MODE: &str = "decks.hotcue_mode";
/// The crossfader's curve ([`XfCurve`]).
pub const XF_CURVE: &str = "mixer.crossfader_curve";
/// The Flow that was on the canvas last. (Where its canvas was looking is kept with
/// the Flow: `StoreCmd::SaveFlowCamera`.)
pub const FLOW_OPEN: &str = "flow.open";
/// Cue a newly loaded track on its first beat (else at its start).
pub const CUE_FIRST_BEAT: &str = "decks.cue_first_beat";
/// A track may be loaded onto a deck that's playing (else the load is refused).
pub const LOAD_WHILE_PLAYING: &str = "decks.load_while_playing";
/// The most the stems cache may take, GB: the least recently used go at start-up.
pub const STEMS_CACHE_GB: &str = "stems.cache_gb";
/// [`STEMS_CACHE_GB`] until it's set.
pub const STEMS_CACHE_GB_DEFAULT: f64 = 20.0;
/// The most the cache of tracks downloaded from buckets may take, GB
/// (`bucket::Cache`): over it, the ones used least recently go.
pub const S3_CACHE_GB: &str = "s3.cache_gb";
/// The crates, playlists and folders whose bucket tracks are kept downloaded
/// ("available offline"): collection ids.
pub const S3_OFFLINE: &str = "s3.offline";
/// The sampler's 16 slots ([`Bank`]): each one's sound file, volume and loop switch.
pub const SAMPLER: &str = "sampler.slots";
/// Add another library's tracks to earshot without asking, when they're put in a
/// playlist, crate or Flow.
pub const IMPORT_WITHOUT_ASKING: &str = "import.without_asking";

/// Where recordings of the set go (`core::recording`); not set:
/// `recording::default_folder`.
pub const RECORDINGS_FOLDER: &str = "recording.folder";

/// Give tracks new to the library a quick grid in the background
/// (`Work::analyse`). On until it's turned off.
pub const QUICK_ANALYSE_NEW: &str = "analysis.quick_new_tracks";

/// Look through the music folders and the buckets for what's new or changed when
/// the app starts. On until it's turned off.
pub const SCAN_AT_START: &str = "library.scan_at_start";
pub const ON_REMOVE: &str = "library.on_remove";
/// List other libraries' streaming tracks (SoundCloud, Spotify...), greyed out.
/// On until it's turned off.
pub const SHOW_STREAMING: &str = "library.show_streaming";

/// What removing tracks from the library does with their files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnRemove {
    /// Ask each time (the dialog's "Don't ask again" picks one of the others).
    #[default]
    Ask,
    /// Leave the files where they are.
    Keep,
    /// Delete them too, wherever they are (`core::delete`).
    Delete,
}

/// What was saved, read once at startup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub audio: AudioSettings,
    pub tempo_ranges: Vec<TempoRange>,
    pub deck_options: Vec<DeckOptions>,
    pub hotcue_mode: HotcueMode,
    pub xf_curve: XfCurve,
    pub cue_first_beat: bool,
    pub load_while_playing: bool,
    pub flow_open: Option<CollectionId>,
    pub import_without_asking: bool,
    pub stems_cache_gb: f64,
    pub s3_cache_gb: f64,
    pub s3_offline: Vec<CollectionId>,
    pub quick_analyse_new: bool,
    pub scan_at_start: bool,
    pub show_streaming: bool,
    pub on_remove: OnRemove,
    pub sampler: Bank,
    /// Where recordings go, if not the default ([`Settings::recordings_folder`]).
    pub recordings_folder: Option<std::path::PathBuf>,
}

/// A player's options that stay as they were set, from one run to the next. All on
/// unless turned off, as in the engine (`DeckState::default`); one that saved options
/// don't mention is on too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeckOptions {
    pub keylock: bool,
    pub quantize: bool,
    /// Vinyl mode.
    pub vinyl: bool,
}

impl Default for DeckOptions {
    fn default() -> DeckOptions {
        DeckOptions {
            keylock: true,
            quantize: true,
            vinyl: true,
        }
    }
}

impl Settings {
    pub fn load(reader: &Reader) -> Settings {
        Settings {
            audio: read(reader, AUDIO).unwrap_or_default(),
            tempo_ranges: read(reader, TEMPO_RANGES).unwrap_or_default(),
            deck_options: read(reader, DECK_OPTIONS).unwrap_or_default(),
            hotcue_mode: read(reader, HOTCUE_MODE).unwrap_or_default(),
            xf_curve: read(reader, XF_CURVE).unwrap_or_default(),
            cue_first_beat: read(reader, CUE_FIRST_BEAT).unwrap_or(true),
            load_while_playing: read(reader, LOAD_WHILE_PLAYING).unwrap_or(false),
            flow_open: read(reader, FLOW_OPEN).unwrap_or_default(),
            import_without_asking: read(reader, IMPORT_WITHOUT_ASKING).unwrap_or_default(),
            stems_cache_gb: read(reader, STEMS_CACHE_GB).unwrap_or(STEMS_CACHE_GB_DEFAULT),
            s3_cache_gb: read(reader, S3_CACHE_GB).unwrap_or(super::bucket::CACHE_GB_DEFAULT),
            s3_offline: read(reader, S3_OFFLINE).unwrap_or_default(),
            quick_analyse_new: read(reader, QUICK_ANALYSE_NEW).unwrap_or(true),
            scan_at_start: read(reader, SCAN_AT_START).unwrap_or(true),
            show_streaming: read(reader, SHOW_STREAMING).unwrap_or(true),
            on_remove: read(reader, ON_REMOVE).unwrap_or_default(),
            sampler: read(reader, SAMPLER).unwrap_or_default(),
            recordings_folder: read(reader, RECORDINGS_FOLDER).unwrap_or_default(),
        }
    }

    /// Where recordings go: the folder chosen, else `recording::default_folder`.
    pub fn recordings_folder(&self) -> std::path::PathBuf {
        self.recordings_folder
            .clone()
            .unwrap_or_else(super::recording::default_folder)
    }
}

/// A setting, if it's there and reads as a `T`.
pub fn read<T: DeserializeOwned>(reader: &Reader, key: &str) -> Option<T> {
    let v = reader.setting(key).ok().flatten()?;
    serde_json::from_str(&v)
        .inspect_err(|e| eprintln!("setting {key}: {e}"))
        .ok()
}

/// The command that saves a setting.
pub fn save(key: &str, value: &impl Serialize) -> StoreCmd {
    StoreCmd::SetSetting {
        key: key.into(),
        value: serde_json::to_string(value).expect("settings serialise"),
    }
}
