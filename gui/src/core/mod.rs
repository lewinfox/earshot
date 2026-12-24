//! Everything that isn't drawing: the database (the Store), the library in memory
//! (tracks, queries, collections, play history), library scanning, the analysis
//! queue, the decks (player and their sessions), commands, the control registry,
//! the keymap and MIDI, settings, and what's on screen as plain data ([`view`]). The UI talks to it by dispatching commands, calling
//! functions and sending Store commands, and hears back through [`Event`]s.

pub mod analysis;
pub mod audio_watch;
pub mod awake;
pub mod background;
pub mod bucket;
pub mod bus;
pub mod collections;
pub mod command;
pub mod controller_audio;
pub mod controllers;
pub mod debug;
pub mod delete;
pub mod drives;
pub mod edit;
pub mod effects;
#[allow(dead_code)] // searched by the Vibe suggestion feature to come; tests use it
pub mod embeddings;
pub mod export;
pub mod external;
pub mod folders;
pub mod hash;
pub mod history;
pub mod index;
pub mod jobs;
pub mod keymap;
pub mod keys;
pub mod layers;
pub mod library;
pub mod lights;
pub mod log;
pub mod memlock;
pub mod midi;
pub mod notice;
pub mod online;
pub mod outputs;
pub mod outside;
pub mod pads;
pub mod player;
pub mod power;
pub mod process;
pub mod query;
pub mod recording;
pub mod sampler;
pub mod selection;
pub mod services;
pub mod session;
pub mod settings;
pub mod sources;
pub mod stems;
pub mod store;
pub mod suggest;
pub mod tagger;
pub mod tap;
pub mod tempo_lock;
pub mod track;
pub mod trim;
#[cfg(target_os = "macos")]
pub mod usb;
pub mod view;
pub mod work;
pub mod worker_client;
pub mod worker_env;

use std::sync::Arc;

use analysis::AnalysisEvent;

/// Something that happened off the UI thread.
#[derive(Debug)]
pub enum Event {
    Analysis(AnalysisEvent),
    /// A command for the UI to dispatch (one that needs app state, e.g. from MIDI).
    Command(command::Command),
    Loaded {
        deck: earshot_engine::DeckId,
        /// The request's ticket (`player::request_load`).
        ticket: u64,
        result: Result<(), String>,
    },
    /// A sound finished loading into a sampler slot, or couldn't (`sampler::load`).
    Sample {
        slot: earshot_engine::SampleSlot,
        result: Result<(), String>,
    },
    /// A library scan finished (the tracks themselves arrive as a
    /// [`store::StoreEvent::Library`] just before).
    Scanned(Result<(), store::StoreError>),
    Store(store::StoreEvent),
    /// A track's cover art (RGBA, `library::ART_SIZE` square), or `None` if it has none.
    Art(i64, Option<Vec<u8>>),
    /// Groups of tracks with the same audio (`Reader::duplicates`).
    Duplicates(Result<Vec<Vec<i64>>, String>),
    /// Tracks with stale analysis: counted, or queued again (`queued`).
    Stale {
        queued: bool,
        result: Result<usize, String>,
    },
    /// Other DJ software's libraries: found, read, imported.
    External(external::ExternalEvent),
    /// The USB sticks plugged in, whenever that changes (`drives::watch`).
    Drives(Vec<drives::Drive>),
    /// Writing to other DJ software's libraries and sticks.
    Export(export::ExportEvent),
    /// Bucket sources: one saved, read through, a track downloaded.
    Bucket(bucket::BucketEvent),
    /// The computer went offline, or is online again (`online::watch`).
    Online(bool),
    /// News from the tempo lock tool.
    #[allow(dead_code)] // read by the tempo lock tab (step 7, B4)
    TempoLock(tempo_lock::TempoLockEvent),
    /// News from the stems tool.
    Stems(stems::StemsEvent),
    /// The Trim tool saved a cut, or couldn't.
    Trim(trim::TrimEvent),
    /// The MIDI devices plugged in changed (`midi::watch`).
    MidiDevices(Vec<midi::Found>),
    /// A MIDI message came in (it has already gone to the engine, if it does anything).
    Midi(midi::MidiMsg),
}

/// Where background threads send [`Event`]s (the UI's channel, plus a repaint).
pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;
