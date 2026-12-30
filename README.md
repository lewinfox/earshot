# earshot

A DJ app that combines a library explorer with performance decks: browse a music
folder by key, tempo and vibe, get next-track suggestions that follow whatever is
playing, and play the set in the same window from a DDJ-400, the keyboard or the
mouse. Native Rust throughout; the UI is [egui](https://github.com/emilk/egui).

The UI should be familiar to anyone coming from other DJ software. So far earshot
has only been tested with a DDJ-400, but it contains a mapping tool to help you
map other controllers. If you do, please open an issue and send us your mapping file
so we can incorporate it into the program.

## Install

Download the installer for your computer from the
[releases page](https://github.com/lewinfox/earshot/releases). Everything earshot needs
comes with it: the analysis worker with its own Python and models, ffmpeg and Rubber
Band. Nothing else is installed, and uninstalling removes all of it (your library
stays unless you delete it: see _Where earshot keeps things_, below).

- **Linux** (x86_64; Ubuntu 24.04, Debian 13, Fedora 40 or newer): install the
  `.deb` (`sudo apt install ./earshot_*_amd64.deb`, or open it in your software
  centre) or the `.rpm` (`sudo dnf install ./earshot-*.x86_64.rpm`). earshot is in the
  app menu and runs as `earshot`; `sudo apt remove earshot` (or `dnf remove`)
  removes it. On other distributions, unpack the `.tar.xz` and run `earshot` in it.
- **macOS** (Apple silicon, macOS 14 or later): open the `.dmg` and drag earshot to
  Applications.
- **Windows** (x64, Windows 10 or 11): run `earshot-*-setup.exe`. It installs for you
  only, with no administrator prompt (it offers all users instead), and adds earshot to
  the Start menu; _Settings → Apps_ uninstalls it, and asks whether to delete your
  library and settings too. The installer isn't signed yet, so Windows warns about it
  the first time: _More info → Run anyway_.

## Development

earshot is a Rust app (`gui/`, `engine/`, `audio/`) with a Python analysis worker
(`worker/`) it runs as a separate process. Building it needs a few system libraries,
Rust and uv; running it from a checkout uses the worker's own venv.

The plan is in [`docs/design.md`](docs/design.md).

```
engine/        Rust: beatgrids, decoding, real-time decks + mixer (cpal), tests
gui/           the app (egui): library, decks, suggestions, Flow, MIDI, analysis queue
worker/        Python analysis worker (Beat This! beatgrids), its own uv venv
docs/design.md decisions and roadmap
```

### What to install

The reference system is **Ubuntu 24.04**: CI builds and tests the Linux release on it
(the oldest system the Linux packages run on: glibc only runs what was built against
it or older), so it's the safest base for development too. Other distributions work
with the same libraries under their own names.

```bash
# Building earshot: ALSA, D-Bus, PipeWire, libclang (for PipeWire's bindings)
sudo apt install build-essential pkg-config libasound2-dev libdbus-1-dev \
  libpipewire-0.3-dev libclang-dev
# What the window loads as it starts (a desktop has these already)
sudo apt install libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev \
  libxrandr-dev libxi-dev libgl1-mesa-dev
# Only for `make bundle` (it builds Rubber Band): libsndfile's headers
sudo apt install libsndfile1-dev
```

- **Rust**, stable, from [rustup](https://rustup.rs).
- **[uv](https://docs.astral.sh/uv/)**, recent (0.13 or newer: `make bundle` uses
  `uv export --emit-index-url`). `uv self update` updates it.
- **Docker**, only for `make packages` (nfpm runs from its image unless it's installed).
- Your user in the **`audio` group**, for real-time audio and the controller's sound card.

On macOS (Apple silicon), Xcode's command line tools, Rust and uv are all it needs.

### Running it

```bash
make run            # dev build: quicker to compile, still optimised enough to play
make run-release    # release build
```

The first time (and after the worker's dependencies change) `make run` sets up the
worker first, with `worker/setup.sh`: it downloads CPU-only torch and the Beat This!
models into `worker/.venv` (about 1 GB), and installs ffmpeg and Rubber Band if
they're missing (with `sudo apt`, so it may ask for your password). A release ships
all of this ready-made instead (`packaging/bundle.sh`, below).

`make install` adds the release build to your app menu. `make help` lists the rest.

Environment variables:

| Variable               | Default                                  |                                                                                                 |
| ---------------------- | ---------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `EARSHOT_AUDIO_DEVICE` | system default                           | Case-insensitive part of the output device name, e.g. `DDJ`                                     |
| `EARSHOT_BUFFER`       | `256`                                    | Buffer size in frames (ignored if the device doesn't support it)                                |
| `EARSHOT_NULL_AUDIO`   | unset                                    | `1` runs the engine on a timer with no sound card                                               |
| `PIPEWIRE_LATENCY`     | `256/48000` under PipeWire               | The audio chunk size PipeWire uses (frames/rate); earshot sets it unless you do                 |
| `EARSHOT_WORKER_DIR`   | the release's own, else `earshot/worker` | A worker folder with its own `.venv` to use instead                                             |
| `EARSHOT_DATA_DIR`     | unset                                    | Keep everything (library, config, cache, logs) in this one folder, e.g. to try things on a copy |
| `EARSHOT_STEMS_MODEL`  | `htdemucs`                               | Which model splits stems: `htdemucs`, `stem-fission-small` (better, needs a GPU) or `auto` (by the hardware); see `worker/README.md` |

If no audio device can be opened, earshot falls back to the null output and shows a
⚠ in the top bar. _Menu → Settings…_ (or the audio pill) picks the device, buffer
size and which channels master and headphones go to. With no deck cued, the headphones
get the master mix. The same window sets how many tracks analyse at once, re-analyses
tracks whose analysis is out of date, and shows the keymap file: a `keymap.txt` in the
config folder replaces the built-in keys (_Make a copy to edit_ writes one to start
from).

### Where earshot keeps things

Nothing goes anywhere in your home folder but these four folders (on Linux, the XDG
base directories; `$XDG_DATA_HOME` and the rest move them):

|        | Linux                    | macOS                                                      | Windows                                 | What's in it                                                                                                    |
| ------ | ------------------------ | ---------------------------------------------------------- | --------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| data   | `~/.local/share/earshot` | `~/Library/Application Support/io.github.lewinfox.earshot` | `%APPDATA%\lewinfox\earshot\data`       | `library.db`: your library and settings                                                                         |
| config | `~/.config/earshot`      | as data                                                    | `%APPDATA%\lewinfox\earshot\config`     | `keymap.txt`, `controllers/` (your own mappings)                                                                |
| cache  | `~/.cache/earshot`       | `~/Library/Caches/io.github.lewinfox.earshot`              | `%LOCALAPPDATA%\lewinfox\earshot\cache` | stems, tracks downloaded from buckets (`s3/`), tempo lock's working files: made or downloaded again when needed |
| state  | `~/.local/state/earshot` | as data                                                    | `%LOCALAPPDATA%\lewinfox\earshot\data`  | logs, debug exports, the window's size and place                                                                |

To remove every trace of earshot on Linux, delete those four (after uninstalling):

```bash
rm -rf ~/.local/share/earshot ~/.config/earshot ~/.cache/earshot ~/.local/state/earshot
```

Versions before 0.1.1 kept everything in `~/.local/share/io.github.lewinfox.earshot`;
earshot moves it into these folders the first time it starts.

The top bar shows live numbers: UI fps and the audio callback's worst time against
its budget, with slow-callback and xrun counts. The footer is a MIDI monitor.

## Using it

- **Keyboard** (press _Keys_ for the full list): left hand is deck A (`A` cue,
  `S` play, `D` sync, `Q`/`W` beat jump, `E` loop, `1`–`4` hot cues), right hand is deck
  B (`J` `K` `L`, `U`/`I`, `O`, `7`–`0`). `↑`/`↓` browse, `Tab` switches between the
  library and suggestions, `Shift+←`/`Shift+→` load to deck A/B, and `/` jumps to search.
  Deck keys are live unless a text field has focus; `Esc` gives them back.
- **Add music**: _Menu → Import → Folder…_. Folders are remembered in `library.db`.
  Music in an S3-compatible bucket can be a source too: see [Buckets](#buckets).
  Its tracks join the _earshot library_ (the first icon on the library's left), whose
  _Storage_ tree shows where they're kept: _Local_ (each music folder: pick one to list
  the tracks in it and its subfolders, right-click a top-level one to remove it), then
  each bucket. The `+` at the bottom only adds sources.
- **Load** a track: double-click it (goes to a deck that isn't playing), right-click →
  _Load to deck A/B_, drag it onto a deck, or `Shift+←`/`Shift+→`. Right-click →
  _Preview in headphones_ plays it on the headphones only (on the main output if the
  headphones are off, e.g. a laptop with no controller).
- **Analysis**: every track gets the _quick analysis_ in the background when it's new
  to the library: its beatgrid (one steady tempo, worked out in a fraction of a second
  by signal processing, ported from [ClubCraft](https://github.com/beneaze/ClubCraft),
  MIT) and its key. It's saved, so the track has a BPM, a key and a grid on a deck
  straight away (_Menu → Settings… → Analysis → Quick-analyse new tracks_ turns this
  off). Right-click a track → _Analyse_ runs it by hand (_Analyse again_ in place of
  whatever grid and key the track has), and a track with no grid gets it when it's
  loaded: it plays at once, and the grid arrives a moment later. The _detailed
  analysis_ is the slower one, by Beat This! in the Python worker, and yours to run:
  right-click a track, or a folder. It replaces the quick grid, as fixing the grid by
  hand does. Like Rekordbox it has two modes:
  - **Detailed analysis (constant BPM)**: one steady tempo for the whole track,
    preferring whole numbers, in about 3–5 s. A fast tempo pass over the whole track,
    then Beat This!'s small model on five 15 s excerpts for the phase and the downbeat
    (`worker/earshot_worker/static_tempo.py`).
  - **Detailed analysis (variable BPM)**: Beat This! over the whole track, so the grid
    follows a drifting tempo (live drummers); about 15–30 s.

  The constant-BPM analysis flags tracks whose tempo seems to drift with a red ≈;
  right-click → _Detailed analysis (variable BPM)_ for those. The quick analysis
  can't tell: a track that drifts gets a steady grid from it like any other. Only a
  track whose beat the quick analysis couldn't make out is sent to the detailed
  analysis by itself, when it's loaded (it plays meanwhile on a placeholder from its
  BPM tag).

  While the computer is short of resources (a low-power profile, capped CPUs, the
  audio struggling to keep up, or under 1.5 GB of memory left: the top bar says
  _background work on hold_), the audio gets what there is: the detailed analysis
  waits in its queue, and stems aren't started (ones under way stop if the audio is
  struggling). It all carries on by itself once there's room again. Nothing is taken
  from the sound: keylock and the effects stay as they are.

  The status column shows the state (green dot = analysed, quick or detailed; green ≈
  = variable BPM; amber ring or percentage = queued or running; red = failed, drifting
  or marked as needing attention; hover for the
  reason). Four tracks
  analyse at a time (`EARSHOT_ANALYSIS_JOBS` to change); a track you load onto a deck
  jumps the queue. Grid edits on a deck are saved and are never overwritten by
  automatic analysis (an explicit _Analyse_ does overwrite them).

- **Suggestions** (right-hand pane) follow the most recently started deck at its
  actual pitch (pitch shifts the key, since there is no keylock yet). Each row shows
  bars for key, tempo, vibe and energy; _Drop / Hold / Build_ sets the energy
  direction. Tracks played this session are dimmed and ranked lower. Real files have
  no vibe yet, so suggestions rely on key, tempo and energy.
- **Flow** (tab beside _Tracks_): build a set as a chain of cards. _Add track_, drag
  from the list or right-click → _Add to Flow_ places a card; the **+** on a card
  opens nine suggested next tracks (_Drop / Hold / Build_), and picking one adds a
  joined card. Drag from a **+** to another card to link them. ▶ previews a card in the
  headphones; double-click or right-click loads it to a deck. Drag the background to
  pan, wheel to zoom; _Full screen_ hides the decks. The Flow is kept between runs.
- **Energy** is a stand-in for now: loudness of the busy parts plus brightness,
  ranked across your library. It's measured when a track is analysed or loaded;
  tracks without it count as middling.
- **Effects** (the FX panel beside the mixer): two units, each running _Echo_
  (repeats on the beat that fade and dull; the repeats ring on after the unit is
  switched off or the fader comes down) or _Trans_ (cuts the sound on the beat). Per
  unit: the effect, its length in beats (◀ ▶ halve and double it, from 1/16 to 16), _Level_ (how loud the
  repeats are and how long they go on; how deep and how sharp the cuts are), what it's on (deck A/B…, or _MAIN_, which
  follows the sync leader or the playing deck) and _ON_. Keys, for unit 1: `B`
  switches it on and off, `T` picks the next effect, `Shift+B` the next target, and
  `C`/`V` halve and double its length.
- **Four decks, two hands**: with four decks showing, the top bar's `[1] | [2]` switch
  (or `G` for the left hand, `H` for the right) sets which deck each hand plays: 1 or
  3, and 2 or 4. The keyboard's deck keys follow, and so does a controller: its left
  and right decks, their lights and level meters. A button held while switching still
  lets go on the deck it was pressed on. The controller's channel fader, gain, EQ and
  filter do nothing on the new deck until moved to that deck's value (soft takeover);
  a mark on the on-screen control shows where the controller's is until then. On a
  DDJ-400, SHIFT + a deck's headphone CUE switches that side. Another controller can
  map `deck_1_layer_toggle` / `deck_2_layer_toggle` to a button of its own, which is
  lit while its side is on deck 3 or 4.
- **Plugging a controller in or out** while earshot runs is noticed (the system says
  so; earshot doesn't keep looking), and listed in the top bar's MIDI pill. earshot
  never switches controller by itself: pick it in the pill to use it, which moves
  the audio to its sound card and so is refused while a deck plays. The one
  exception is the controller in use being pulled out: earshot then has none, and
  plays through the computer's own output. One controller is used at a time.
- **Sampler** (_Menu → Sampler…_): 16 slots, each a short sound (a file, or the
  track selected in the library; its first two minutes, kept in memory) with its own
  volume and a _Loop_ switch. With the DDJ-400's pads in SAMPLER mode a pad plays its
  slot from the start and SHIFT + pad stops it: slots 1–8 on the left deck's pads,
  9–16 on the right's. A pad is lit while its slot has a sound and flashes while it
  plays. Several can play at once, into the master mix. The slots are kept between
  runs (`sampler_N_play` / `sampler_N_stop` for keys and other controllers).
- **Mixer and FX** switches in the top bar show or hide those panels mid-set.
- **Layout**: the window can be as small as 1024 × 640 and never starts bigger than
  the screen; everything shares out the room there is. Drag the edges between panes to
  resize them (they keep their proportions as the window changes). _Settings → Display_,
  _Menu → View → UI size_ or Ctrl −/=/0 make everything (text and controls) bigger or
  smaller. How the layout works, for changing it: `docs/ui-layout.md`.
- **Search** with free text plus `bpm:120-126` and `key:8A` (or `key:Am`). It searches
  within the selected folder.
- **Keys**: a track's key is found whenever it's analysed or loaded onto a deck, and
  shows unless its tags, another library or you say otherwise. Tracks analysed before
  this have none until they're loaded or analysed again (_Settings → Analysis →
  Re-analyse stale tracks_ does them all).
- **Tags**: what earshot shows is what the file says. A track's BPM and key (once
  analysed, or when you fix its grid) and the title, artist, album, genre and key you
  set in _Edit metadata…_ (right-click a track, or _Menu → Edit_) are written into
  the file's tags straight away, without asking; undo writes the old values back.
  Everything else in the tags is kept, and the audio isn't touched. The quick
  analysis's BPM is written like any other. Not written: read-only files, Ogg files, tracks in a bucket
  that earshot isn't let change (see _Writing back_ under buckets) or that aren't
  downloaded, and a file another program has changed since the last scan.
- **Beatgrids** are fixed in the grid editor (Prepare mode, or _GRID_ on a deck): the
  red-over-white bar puts the 1 at the playhead, plus _BPM_, nudge, ÷2 and ×2. A tempo-lock
  `<file>.beats.json` sidecar next to a file is still used if there's no analysed grid.

## Buckets

A bucket on Amazon S3, Cloudflare R2, Backblaze B2, Wasabi or MinIO (anything that
speaks the S3 API) can be a source beside the music folders, and there can be as many
as you like, each under its own name.

- **Add one**: the `+` at the bottom of the library's left icons → _Add a bucket…_.
  Give it a name, the service's endpoint (blank for Amazon S3;
  `https://<account id>.r2.cloudflarestorage.com` for R2), the region (`auto` for
  R2), the bucket, optionally a prefix (a folder in it), and an access key. earshot
  checks it can list the bucket before saving anything.
- **Each bucket has an icon of its own** among the library's left icons, lettered
  from its name ("Gig box": GB), like the DJ programs' and USB sticks'. Its pane
  lists its tracks, says how many are downloaded, and has its folders to narrow the
  list by, with _Read again_, _Edit…_ (its name, service or key) and _Remove_; the
  icon's right-click menu has the same three.
- **Browsing downloads nothing.** The bucket's audio files are listed and their tags
  read where they are, a few KB each, so its tracks appear in the library with artist,
  title and length. BPM, key and grid stay unknown until a track is analysed, which
  needs the whole file. A later read only looks at objects that are new or whose ETag
  or size changed; objects deleted from the bucket leave the library.
- **Loading downloads the track.** Loading, previewing or analysing a track fetches
  it into the cache folder first (the status line shows how far it's got); from there
  it's a file like any other. Nothing ever plays off the network. Right-click tracks
  for _Download_ and _Remove the download_.
- **What's downloaded**: a bucket's own list, and All tracks once there's a bucket,
  have a column for it: a tick for a track that's downloaded (it plays without a
  connection), a cloud for one that's only in its bucket. Any other list can show it
  too: _Downloaded (bucket tracks)_ in its columns menu.
- **The same track in a bucket and on this computer** is one track: it's played
  from the local file, and the bucket's copy is never downloaded while that's there
  (if the file goes, with an unplugged drive say, the bucket's is used). earshot knows
  they're the same by their audio, which for a bucket's copy means after it has been
  downloaded once (or at once, if the file carries its audio hash in its tags): until
  then it's listed twice. When they become one, the track has the local one's grid,
  cues, rating, crates and history, and the download is deleted straight away.
- **Keeping tracks for offline**: right-click a crate, playlist or folder of them →
  _Keep available offline_ downloads its bucket tracks, now and as more are added to it, so a set
  never depends on the connection.
- **Offline**: while the computer is offline, bucket tracks that aren't downloaded
  are left out of every list and of the suggestions, since they couldn't be loaded;
  the list's header says how many. They're back as soon as it's online again, and
  the buckets are read through for changes then. Tracks already on a deck or in a
  Flow stay where they are. ("Online" is the system having a way out to the
  internet; nothing is sent to find out.)
- **The cache** (`s3/` in the cache folder) is kept under a size limit: _Settings →
  Analysis → Bucket downloads limit_, 20 GB until it's set. Over it, the downloads
  used least recently are removed; ones kept available offline never are. Anything
  removed is just downloaded again when it's next wanted. Removing a bucket deletes
  its downloads.
- **Keys** are kept in the system keychain (the Secret Service on Linux, i.e. GNOME
  Keyring or KWallet; the Keychain on macOS; the Credential Manager on Windows),
  never in `library.db`. On Linux, adding a bucket needs one of those running.
- **Cost**: analysing a whole bucket downloads all of it once, about 20 GB for 2,000
  tracks: on AWS roughly US$1.80 in transfer fees (R2 has none). Unchanged objects are
  never downloaded twice while they're in the cache.

- **Writing back** is off unless you turn it on for a bucket: _Edit…_ → _Let earshot
  change this bucket_ (the key is checked there and then: a small hidden object is
  put under the prefix and removed). With it on, what earshot writes into a
  downloaded track's tags goes back to the bucket by itself, with nothing to sync by
  hand:
  - A track is stamped with its audio hash when it's downloaded (MP3 and AAC), so
    another computer, or this one after its downloads are gone, knows it's the same
    track as a local file without downloading it. A downloaded track gets its quick
    analysis (grid and key) and its hash as one job, so the copy is written, and
    uploaded, once.
  - Its BPM and key once analysed, and what you set in _Edit metadata…_, as for a
    file in a folder (see _Tags_ above).
  - The copy is uploaded straight away, on a deck or not. Only a BPM waits: a grid
    being fixed by hand changes it over and over, so the copy goes up once it has
    been left alone for 30 seconds. The bucket's
    icon has a light, and its pane a count, while tracks are waiting. What's waiting
    when earshot closes, or while it's offline, goes the next time, after the bucket
    has been read through.
  - **The bucket's copy wins.** An upload only replaces the object earshot last saw
    (the service checks that as it writes). If another computer changed it
    meanwhile, nothing is uploaded over it: earshot reads what the bucket has,
    including for fields you'd set here.
  - Each upload is the whole file, replacing the object: there's no undo in the
    bucket unless it keeps versions.
  - A bucket track's metadata can only be edited once it's downloaded (_Edit
    metadata…_ is greyed out until then, in any bucket).
  - **Deleting**: right-click → _Remove from the library_ asks whether to delete
    the files too, wherever they are. A file on this computer goes to the system's
    bin; a bucket's track is deleted from its bucket for good (only from a bucket
    earshot may change), with its downloaded copy. _Don't ask again_ makes your
    answer the rule (_Menu → Settings… → Analysis → Removing tracks from the
    library_ changes it back).

Without that, earshot only ever lists and reads, so give it a **read-only key**
(to let it change the bucket, add `s3:PutObject` and `s3:DeleteObject` on the same
`my-bucket/music/*`; on R2, a token with _Object Read & Write_ on the one bucket):

- **AWS**: an IAM user with this policy (drop the `Condition` and use `my-bucket/*`
  for the whole bucket):

  ```json
  {
    "Version": "2012-10-17",
    "Statement": [
      {
        "Effect": "Allow",
        "Action": "s3:ListBucket",
        "Resource": "arn:aws:s3:::my-bucket",
        "Condition": { "StringLike": { "s3:prefix": ["music/*"] } }
      },
      {
        "Effect": "Allow",
        "Action": "s3:GetObject",
        "Resource": "arn:aws:s3:::my-bucket/music/*"
      }
    ]
  }
  ```

- **Cloudflare R2**: an R2 API token with **Object Read only**, applied to the one
  bucket. Its _Access Key ID_ and _Secret Access Key_ are the key; the endpoint is the
  token page's S3 endpoint.
- **Backblaze B2**: an application key limited to the bucket with _Read Only_ access;
  the endpoint is `https://s3.<region>.backblazeb2.com`.
- **MinIO**: the endpoint is your server's URL (`http://…` is accepted, for one on
  your own network).

## Tests

`make test` runs the Rust tests, `make test-worker` the worker's. Or one at a time:

```bash
cd earshot && cargo test -p earshot-engine   # beatgrid, decks, loops, cue, sync on a drifting track
cd earshot && cargo test -p earshot-gui      # app, incl. off-screen UI tests
cd earshot && EARSHOT_TEST_TRACK=/path/song.mp3 cargo test -p earshot-gui -- --include-ignored analyses_a_real_track  # analysis end to end
cd worker && .venv/bin/python -m pytest
```

See [`gui/README.md`](gui/README.md) for the code layout and an off-screen screenshot.

## Releases

Pushing a `vX.Y.Z` tag makes a GitHub release (`.github/workflows/release.yml`).
`make release` does it: bump `version` in `gui/Cargo.toml` (through a PR), then, on an
up-to-date `main`, it tags `v<version>` and pushes the tag, after checking and asking.
For each platform, `packaging/bundle.sh` puts the app in a folder with everything it runs:

- a standalone Python with the worker's packages installed, as `worker/uv.lock` pins them
- the worker's code
- the Beat This! checkpoints
- ffmpeg and ffprobe (LGPL builds)
- Rubber Band (built from source on Linux)

The app finds these beside its binary (`gui/src/core/worker_env.rs`). Then
`packaging/smoke_test.py` runs the folder's own worker, models and programs before
it's uploaded. A download is about 400 MB, and about 1.7 GB unpacked.

Linux also gets a `.deb` and an `.rpm` of the same folder (`packaging/linux/`,
installed in `/opt/earshot`), and macOS a signed, notarized `.dmg`
(`packaging/macos/package.sh`; signing needs the `MACOS_CERTIFICATE*` and `NOTARY_*`
secrets, so it only happens in CI).

To make the Linux downloads locally (see _What to install_ for what they need):

```bash
make bundle      # the folder, checked by the smoke test: target/bundle/earshot
make packages    # the .deb and .rpm of it: target/packages
```

## Known gaps

- No CLAP embeddings or real energy analysis yet. The key is found by a simple method
  (the track's notes against typical major and minor keys): right more often than
  not, but it does mistake a key for a closely related one, and it gives a
  percussion-only track a key too. A key in the file's tags, from another library
  or typed in always wins over it.
- Exports (Prepare's Export tab) write whole playlists; there's no two-way sync yet.
- Whole tracks are decoded into memory (about 10 MB per stereo minute).
- No controller LED feedback. Effects are Echo and Trans only, and the DDJ-400's FX
  section isn't mapped yet. Its PAD FX 1 / 2 pads play a fixed bank of 16 effects
  each (`gui/src/core/pads.rs`): not rekordbox's own defaults, and not editable yet.
- Hot cues are not saved.
- Windows: USB sticks are found (as they're plugged in), exported to, imported from and ejected, but none of
  that has been tried on a real machine yet, and earshot can't format a stick there
  (format it as FAT32 in Windows first).
- Buckets: tracks can't be added to or deleted from one yet (only the tags of ones
  already there are written back), a file is uploaded in one request (no multipart,
  so a service's single-upload limit applies: 5 GB on AWS and R2), conditional
  uploads have only been tried on Cloudflare R2, and nothing streams from one. A key with an empty part (`a//b.mp3`)
  can't be listed.
- The worker has no timeout: if it hangs, the analysis queue stops until restart.

## Licence

earshot is MIT licensed ([LICENSE](LICENSE)). A release also contains other people's
work under their own licences, listed in its `licenses/` folder: notably mutagen
(GPL v2 or later, through cratelib), which the worker uses to read and write the
tags DJ software keeps in music files, and Rubber Band (GPL v2 or later) and FFmpeg
(LGPL), which it runs as separate programs. So a release as a whole is distributed
under the GPL's terms.
