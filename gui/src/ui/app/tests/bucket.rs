//! Bucket sources through the app (`core::bucket`), against a stand-in S3 service:
//! one is added, its tracks are listed without being downloaded, a track is
//! downloaded when it's loaded, and a crate's are when it's kept offline.

use earshot_engine::media::Location;
use egui_kittest::kittest::Queryable;

use super::*;
use crate::core::bucket::tests::fake;
use crate::core::bucket::{BucketCmd, BucketForm};
use crate::core::collections::CollectionKind;
use crate::core::sources::SourceKind;
use std::collections::BTreeSet;

/// The tracks that are a bucket's: (id, URL), in path order.
fn in_buckets(a: &EarshotApp) -> Vec<(i64, String)> {
    a.index
        .tracks()
        .iter()
        .filter(|t| crate::core::bucket::in_bucket(&t.path))
        .map(|t| (t.id, t.path.clone()))
        .collect()
}

/// `audio` (a WAV) with a few of its last samples changed by `name`: other audio,
/// as far as the audio hash goes, that still plays. (The fixture's own would be the
/// same track as the one in the music folder.)
fn other_audio(audio: &[u8], name: &str) -> Vec<u8> {
    let mut out = audio.to_vec();
    let n = out.len();
    for (i, b) in name.bytes().enumerate() {
        out[n - 2000 + 2 * i] ^= b | 1;
    }
    out
}

fn downloaded(url: &str) -> bool {
    Location::Url(url.into()).here().is_some()
}

#[test]
fn a_bucket_is_added_browsed_and_downloaded_from_when_a_track_is_loaded() {
    let mut h = start("bucket");
    let service = fake::Service::start("test-app-bucket");
    let audio = std::fs::read(fixture_tracks().join("Night Bus.wav")).unwrap();
    for key in [
        "sets/Cloud One.wav",
        "sets/Cloud Two.wav",
        "sets/Cloud Three.wav",
    ] {
        service.put(key, &other_audio(&audio, key));
    }
    let form = BucketForm {
        name: "Gig box".into(),
        endpoint: service.endpoint.clone(),
        bucket: service.bucket.clone(),
        prefix: "sets".into(),
        access_key_id: fake::KEY_ID.into(),
        secret_access_key: fake::SECRET.into(),
        ..Default::default()
    };

    // A key the service doesn't accept: nothing is added, and the window would say why.
    let wrong = BucketForm {
        access_key_id: "AKIAWRONG".into(),
        ..form.clone()
    };
    h.state_mut().dispatch(
        BucketCmd::Save {
            form: wrong,
            source: None,
        }
        .into(),
    );
    settle_until(&mut h, |a| !a.sources.iter().any(|s| s.kind.is_bucket()));

    // The right one: it's a source under its name, and its tracks are in the library
    // beside the folder's, with nothing downloaded and nothing analysed.
    h.state_mut()
        .dispatch(BucketCmd::Save { form, source: None }.into());
    settle_until(&mut h, |a| in_buckets(a).len() == 3);
    let a = h.state();
    let source = a
        .sources
        .iter()
        .find(|s| s.kind == SourceKind::S3)
        .expect("the bucket's source");
    assert_eq!(source.name, "Gig box");
    assert_eq!(a.index.tracks().len(), TRACKS.len() + 3);
    let cloud = in_buckets(a);
    assert_eq!(
        cloud[0].1,
        format!("s3://{}/sets/Cloud One.wav", service.bucket)
    );
    for (id, url) in &cloud {
        assert!(!downloaded(url), "{url} was downloaded by finding it");
        let t = a.index.get(*id).unwrap();
        assert!(t.bpm.is_none(), "{url} was analysed");
        assert!(t.title.starts_with("Cloud"));
    }
    assert!(
        service
            .asked()
            .iter()
            .all(|r| r.what == "LIST" || r.range.is_some()),
        "only listed, and read by ranges"
    );

    // It has an icon of its own in the left stack ("GB"), and its pane is open: its
    // name heads the pane and the list (not "sets", its prefix), which lists its
    // tracks.
    use crate::core::view::Source as Pane;
    let pane = Pane::Bucket(source.id);
    assert_eq!(h.state().prefs.layout().source, Some(pane));
    steps(&mut h, 3);
    let icons = |a: &EarshotApp| -> Vec<(Pane, String)> {
        let items = a.panels.library.buckets.stack_items(&a.buckets.activity());
        items.iter().map(|i| (i.id, i.icon.to_string())).collect()
    };
    assert_eq!(icons(h.state()), [(pane, "GB".to_string())]);
    assert_eq!(
        h.query_all_by_label("Gig box").count(),
        2,
        "the pane and the list"
    );
    assert!(h.query_by_label("sets").is_none());
    assert_eq!(h.state().panels.library.main.browser.shown().len(), 3);
    h.get_by_label("All tracks  (3)");
    // Another view, then its icon again: back on its tracks.
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Pane::AllTracks)).into());
    steps(&mut h, 2);
    h.get_by_label_contains("All tracks  (").click();
    steps(&mut h, 2);
    assert_eq!(
        h.state().panels.library.main.browser.shown().len(),
        TRACKS.len() + 3
    );
    // The library's Storage tree has it too, after Local: picking it there lists its
    // tracks, the library's pane still open.
    h.get_by_label(&format!("Local  ({})", TRACKS.len()));
    h.get_by_label("Gig box  (3)").click();
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.layout().source, Some(Pane::AllTracks));
    assert_eq!(h.state().panels.library.main.browser.shown().len(), 3);
    render(&mut h, "bucket-in-storage");
    h.state_mut().dispatch(ViewCmd::Source(Some(pane)).into());
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.layout().source, Some(pane));
    assert_eq!(h.state().panels.library.main.browser.shown().len(), 3);

    // The + pane only adds sources: the bucket isn't listed there; its button opens
    // the window that adds another.
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(Pane::Manage)).into());
    steps(&mut h, 3);
    h.get_by_label("Add a bucket…").click();
    steps(&mut h, 3);
    assert!(h.state().panels.library.buckets.dialog_open());
    render(&mut h, "bucket-window");
    h.get_by_label("Cancel").click();
    steps(&mut h, 2);
    assert!(!h.state().panels.library.buckets.dialog_open());

    // Loaded: downloaded first, then on the deck like any file.
    let (one, two, three) = (cloud[0].clone(), cloud[1].clone(), cloud[2].clone());
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(LibraryCmd::Load(one.0).into());
    settle_until(&mut h, |a| prepared(a) == Some(one.0));
    assert!(downloaded(&one.1));
    assert!(!downloaded(&two.1) && !downloaded(&three.1));
    assert!(h.state().buckets.cache.usage() >= audio.len() as u64);

    // Analysis always looks for the key: the folder's tracks, analysed at the start,
    // have the key analyser's result.
    {
        let a = h.state();
        let local = a
            .index
            .tracks()
            .iter()
            .find(|t| !crate::core::bucket::in_bucket(&t.path))
            .unwrap();
        let ran = a.lib.store.reader.analysis_results(local.id).unwrap();
        assert!(ran.iter().any(|r| r.analyser == "key"), "{ran:?}");
    }
    // With a bucket, All tracks has the download column too (put in once).
    {
        use crate::ui::panels::library::table::{ColumnId, TableView};
        let all = h
            .state_mut()
            .panels
            .library
            .main
            .tables
            .get_mut(TableView::Library);
        assert!(all.columns.iter().any(|c| c.0 == ColumnId::Download));
        assert!(all.download_offered);
    }

    // The list's download column knows which is which; a local track has no mark.
    let marks = |a: &EarshotApp| [one.0, two.0, three.0].map(|id| a.index.downloaded(id));
    assert_eq!(marks(h.state()), [Some(true), Some(false), Some(false)]);
    let local = ids(&h)
        .into_iter()
        .find(|id| ![one.0, two.0, three.0].contains(id))
        .unwrap();
    assert_eq!(h.state().index.downloaded(local), None);

    // The computer offline: the bucket tracks that aren't downloaded leave the lists
    // (they couldn't be loaded); the downloaded one and the folder's stay.
    let listed = |a: &EarshotApp| {
        let all = crate::core::query::parse("").unwrap();
        a.index.query(&all, &a.collections, None)
    };
    assert_eq!(listed(h.state()).len(), TRACKS.len() + 3);
    service.asked();
    h.state_mut().set_online(false);
    assert!(h.state().index.is_hidden(two.0) && h.state().index.is_hidden(three.0));
    assert!(!h.state().index.is_hidden(one.0));
    let now = listed(h.state());
    assert_eq!(now.len(), TRACKS.len() + 1);
    assert!(now.contains(&one.0) && now.contains(&local));
    // The list says how many it leaves out; the Sources pane, why.
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Perform).into());
    h.state_mut().dispatch(ViewCmd::Source(Some(pane)).into());
    steps(&mut h, 2);
    h.get_by_label("☁ 2 hidden");
    h.get_by_label_contains("This computer is offline");
    render(&mut h, "bucket-offline");
    // Nothing was asked of the bucket meanwhile.
    settle(&mut h);
    assert_eq!(service.asked(), []);
    // Online again: they're back, and the bucket is read through for changes.
    h.state_mut().set_online(true);
    settle_until(&mut h, |a| a.index.hidden_count() == 0);
    assert_eq!(listed(h.state()).len(), TRACKS.len() + 3);
    assert!(service.asked().iter().any(|r| r.what == "LIST"));

    // A crate kept offline: its bucket tracks are downloaded now, and one added to it
    // later is too.
    h.state_mut().dispatch(
        CollectionCmd::Create {
            kind: CollectionKind::Crate,
            parent: None,
            tracks: vec![two.0],
            query: None,
        }
        .into(),
    );
    settle(&mut h);
    let krate = h
        .state()
        .collections
        .children(None)
        .into_iter()
        .find(|c| c.kind == CollectionKind::Crate)
        .expect("the crate")
        .id;
    h.state_mut().dispatch(
        BucketCmd::KeepOffline {
            collection: krate,
            on: true,
        }
        .into(),
    );
    settle_until(&mut h, |_| downloaded(&two.1) && !downloaded(&three.1));
    h.state_mut().dispatch(
        CollectionCmd::AddTracks {
            to: krate,
            tracks: vec![three.0],
        }
        .into(),
    );
    settle_until(&mut h, |_| downloaded(&three.1));
    assert_eq!(marks(h.state()), [Some(true); 3]);
    // (All three downloaded, in the bucket's own list with its download column.)
    h.state_mut().dispatch(ViewCmd::Source(Some(pane)).into());
    steps(&mut h, 2);
    render(&mut h, "bucket");

    // With the cache's limit below what it holds, what's kept offline stays and the
    // rest goes. (Limits are whole GB in the settings; the cache takes bytes.)
    let cache = h.state().buckets.cache.clone();
    h.state().buckets.set_limit(1);
    settle_until(&mut h, |_| !downloaded(&one.1));
    assert!(downloaded(&two.1) && downloaded(&three.1));
    // The lists hear of it from the store: the one track changed.
    settle_until(&mut h, |a| {
        marks(a) == [Some(false), Some(true), Some(true)]
    });

    // Removed: its tracks leave the library, and its downloads go.
    let id = h
        .state()
        .sources
        .iter()
        .find(|s| s.kind.is_bucket())
        .unwrap()
        .id;
    h.state_mut().dispatch(LibraryCmd::RemoveSource(id).into());
    settle_until(&mut h, |a| {
        in_buckets(a).is_empty() && a.index.tracks().len() == TRACKS.len()
    });
    // Its icon and pane go with it.
    steps(&mut h, 3);
    assert_eq!(h.state().prefs.layout().source, None);
    assert!(icons(h.state()).is_empty());
    assert!(!cache.path(&two.1).exists());
}

/// A silent AIFF with an ID3 chunk of text `frames` (id, text), as taggers write one:
/// a WAV's tags aren't read (symphonia drops its INFO list).
fn tagged_aiff(frames: &[(&[u8; 4], &str)]) -> Vec<u8> {
    let mut id3 = Vec::new();
    for (id, text) in frames {
        id3.extend(*id);
        id3.extend((1 + text.len() as u32).to_be_bytes());
        id3.extend([0, 0, 3]); // no flags; UTF-8
        id3.extend(text.as_bytes());
    }
    let n = id3.len() as u32;
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend([21, 14, 7, 0].map(|s| (n >> s) as u8 & 0x7f));
    tag.extend(id3);
    if tag.len() % 2 == 1 {
        tag.push(0);
    }
    let frames = 4410u32;
    let data = vec![0u8; frames as usize * 4];
    let mut b = b"FORM\0\0\0\0AIFFCOMM".to_vec();
    b.extend(18u32.to_be_bytes());
    b.extend(2u16.to_be_bytes());
    b.extend(frames.to_be_bytes());
    b.extend(16u16.to_be_bytes());
    b.extend([0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]); // 44100
    b.extend(b"SSND");
    b.extend((8 + data.len() as u32).to_be_bytes());
    b.extend([0; 8]);
    b.extend(data);
    b.extend(b"ID3 ");
    b.extend((tag.len() as u32).to_be_bytes());
    b.extend(tag);
    let form = (b.len() - 8) as u32;
    b[4..8].copy_from_slice(&form.to_be_bytes());
    b
}

#[test]
fn a_buckets_pane_filters_its_tracks_by_artist_and_genre() {
    let mut h = start("bucket-filters");
    let service = fake::Service::start("test-app-bucket-filters");
    for (key, artist, genre) in [
        ("One.aiff", "Daft", "House; Techno"),
        ("Two.aiff", "Daft", "House"),
        ("deep/Three.aiff", "Someone", "Ambient"),
    ] {
        let title = key.rsplit('/').next().unwrap().trim_end_matches(".aiff");
        let file = tagged_aiff(&[(b"TIT2", title), (b"TPE1", artist), (b"TCON", genre)]);
        service.put(key, &file);
    }
    let form = BucketForm {
        name: "Crate box".into(),
        endpoint: service.endpoint.clone(),
        bucket: service.bucket.clone(),
        access_key_id: fake::KEY_ID.into(),
        secret_access_key: fake::SECRET.into(),
        ..Default::default()
    };
    h.state_mut()
        .dispatch(BucketCmd::Save { form, source: None }.into());
    settle_until(&mut h, |a| in_buckets(a).len() == 3);
    steps(&mut h, 3);
    let shown = |h: &H| -> Vec<String> {
        let a = h.state();
        let mut v: Vec<String> = (a.panels.library.main.browser.shown().iter())
            .map(|id| a.index.get(*id).unwrap().title.clone())
            .collect();
        v.sort();
        v
    };
    assert_eq!(shown(&h), ["One", "Three", "Two"]);
    // Genre is a column of a bucket's list, read from the tags.
    h.get_by_label("House; Techno");

    let filters = |h: &H| {
        use crate::ui::panels::library::table::{ColumnId, TableView};
        let t = &h.state().panels.library.main.tables.0[&TableView::Bucket];
        (t.values(ColumnId::Artist), t.values(ColumnId::Genre))
    };
    let none = || -> (BTreeSet<String>, BTreeSet<String>) { Default::default() };

    // The tree: all its tracks, then its artists, genres and folders, closed.
    h.get_by_label("All tracks  (3)");
    assert!(h.query_by_label("House  (2)").is_none());

    // A genre: its tracks, including one with it among others. Each genre with how
    // many tracks have it.
    h.get_by_label("Genres  (3)").click();
    steps(&mut h, 2);
    h.get_by_label("Techno  (1)");
    h.get_by_label("Ambient  (1)");
    h.get_by_label("House  (2)").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h), ["One", "Two"]);
    render(&mut h, "bucket-tree");

    // An artist instead: one row picked at a time, so the genre goes.
    h.get_by_label("Artists  (2)").click();
    steps(&mut h, 2);
    h.get_by_label("Someone  (1)").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h), ["Three"]);
    assert_eq!(
        filters(&h),
        (["Someone".to_string()].into(), Default::default())
    );

    // A folder: its tracks, by no artist or genre.
    h.get_by_label("Folders").click();
    steps(&mut h, 2);
    h.get_by_label("deep").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h), ["Three"]);
    assert_eq!(filters(&h), none());
    h.get_by_label("Daft  (2)").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h), ["One", "Two"]);

    // All its tracks again.
    h.get_by_label("All tracks  (3)").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h), ["One", "Three", "Two"]);
    assert_eq!(filters(&h), none());

    // The browse knob steps through it as through any source: the sources, then the
    // pane's rows, then the track list, and back out the same way.
    use crate::ui::panels::library::buckets::BucketRow;
    use crate::ui::panels::library::{Level, TreeKey};
    let at = |h: &H| {
        let l = &h.state().panels.library;
        let row = match &l.tree_cursor {
            Some(TreeKey::Bucket(_, row)) => Some(row.clone()),
            _ => None,
        };
        (l.level, row)
    };
    let nav = |h: &mut H, cmd: ViewCmd| {
        h.state_mut().dispatch(cmd.into());
        steps(h, 3);
    };
    // (The row clicked last has the knob.)
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::All)));
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(at(&h).0, Level::List);
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::All)));
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(at(&h).0, Level::Sources);
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::All)));
    // Turned onto an artist (the branch is open), its tracks are listed.
    nav(&mut h, ViewCmd::Browse(2));
    assert_eq!(
        at(&h),
        (Level::Tree, Some(BucketRow::Artist("Daft".into())))
    );
    assert_eq!(shown(&h), ["One", "Two"]);
    render(&mut h, "bucket-knob");
    // Into its tracks, and back to it; back again closes its branch; then the sources.
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(at(&h).0, Level::List);
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(
        at(&h),
        (Level::Tree, Some(BucketRow::Artist("Daft".into())))
    );
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::Artists)));
    assert!(h.query_by_label("Daft  (2)").is_none());
    // A branch opens onto its first row.
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(
        at(&h),
        (Level::Tree, Some(BucketRow::Artist("Daft".into())))
    );
    // Pressed while it's open, it closes, as a click on it does: the knob stays.
    nav(&mut h, ViewCmd::Browse(-1));
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::Artists)));
    h.get_by_label("Daft  (2)");
    nav(&mut h, ViewCmd::PaneStep(1));
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::Artists)));
    assert!(h.query_by_label("Daft  (2)").is_none());
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(at(&h).0, Level::Sources);
    // From a list the knob didn't come to by a row (it was clicked): back is still
    // to the pane's rows, not past them to the sources.
    let lib = &mut h.state_mut().panels.library;
    lib.level = Level::List;
    lib.tree_cursor = None;
    nav(&mut h, ViewCmd::PaneStep(-1));
    assert_eq!(at(&h), (Level::Tree, Some(BucketRow::All)));
}

/// The same audio in the music folder and in a bucket: two rows until the bucket's
/// copy has been downloaded once (its audio isn't known before), then one track,
/// played from the local file, with the download dropped from the cache at once.
#[test]
fn the_same_track_in_a_folder_and_a_bucket_is_one_track() {
    let mut h = start("bucket-twin");
    let service = fake::Service::start("test-app-twin");
    // The folder's own "Night Bus", byte for byte, and one that's only in the bucket.
    let audio = std::fs::read(fixture_tracks().join("Night Bus.wav")).unwrap();
    service.put("sets/Night Bus (cloud).wav", &audio);
    service.put("sets/Only Here.wav", &other_audio(&audio, "only"));
    let form = BucketForm {
        name: "Gig box".into(),
        endpoint: service.endpoint.clone(),
        bucket: service.bucket.clone(),
        prefix: "sets".into(),
        access_key_id: fake::KEY_ID.into(),
        secret_access_key: fake::SECRET.into(),
        ..Default::default()
    };
    h.state_mut()
        .dispatch(BucketCmd::Save { form, source: None }.into());
    settle_until(&mut h, |a| in_buckets(a).len() == 2);
    assert_eq!(
        h.state().index.tracks().len(),
        TRACKS.len() + 2,
        "shown twice"
    );
    let local = h
        .state()
        .index
        .tracks()
        .iter()
        .find(|t| t.title == "Night Bus")
        .map(|t| (t.id, t.path.clone(), t.bpm))
        .unwrap();
    assert!(local.2.is_some(), "the folder's is analysed");
    let cloud = in_buckets(h.state())
        .into_iter()
        .find(|t| t.1.contains("Night Bus"))
        .unwrap();
    // The folder's track is in a crate.
    h.state_mut().dispatch(
        CollectionCmd::Create {
            kind: CollectionKind::Crate,
            parent: None,
            tracks: vec![local.0],
            query: None,
        }
        .into(),
    );
    settle(&mut h);

    // The bucket's copy loaded: downloaded, hashed, and found to be the folder's.
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(LibraryCmd::Load(cloud.0).into());
    settle_until(&mut h, |a| a.index.tracks().len() == TRACKS.len() + 1);
    let a = h.state();
    // One track, the one on the deck: at the folder's file, with its analysis, in its
    // crate, and still in the bucket's list.
    assert_eq!(prepared(a), Some(cloud.0));
    assert!(
        a.index.get(local.0).is_none(),
        "the folder's row is this one now"
    );
    let t = a.index.get(cloud.0).unwrap();
    assert_eq!(t.path, local.1);
    assert_eq!(t.remote.as_deref(), Some(cloud.1.as_str()));
    assert_eq!(t.bpm, local.2);
    let krate = a
        .collections
        .children(None)
        .into_iter()
        .find(|c| c.kind == CollectionKind::Crate)
        .unwrap();
    assert_eq!(krate.tracks, [cloud.0]);
    let root = format!("s3://{}/sets", service.bucket);
    assert!(t.in_folder(&root));
    // Played from the folder from now on: the download is gone already, and it has
    // no download mark (it needs none).
    assert!(!downloaded(&cloud.1), "the cached copy went at once");
    assert_eq!(a.index.downloaded(cloud.0), None);
    assert_eq!(
        a.lib.store.reader.track_location(cloud.0).unwrap(),
        Location::File(local.1.clone().into())
    );
    // Loaded again, nothing is asked of the bucket.
    service.asked();
    h.state_mut().dispatch(LibraryCmd::Load(cloud.0).into());
    settle(&mut h);
    assert_eq!(service.asked(), []);
    assert!(!downloaded(&cloud.1));
    // Offline, it's still listed (the bucket's other track isn't).
    h.state_mut().set_online(false);
    assert!(!h.state().index.is_hidden(cloud.0));
    assert_eq!(h.state().index.hidden_count(), 1);
}

/// An MP3 that decodes (to silence): `frames` MPEG-1 layer III frames at 128 kb/s
/// and 44.1 kHz, with nothing in them but `salt`, where a decoder doesn't look, so
/// each salt is other audio as far as the audio hash goes. No tags.
fn silent_mp3(frames: usize, salt: &str) -> Vec<u8> {
    let mut out = vec![];
    for _ in 0..frames {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        frame[100..100 + salt.len()].copy_from_slice(salt.as_bytes());
        out.extend(frame);
    }
    out
}

/// A bucket earshot may change: a downloaded track gets its audio hash stamped and
/// what's shown written into its tags, and goes back up by itself; what the bucket
/// has wins over what was waiting; a track that isn't downloaded can't be edited.
#[test]
fn a_writable_buckets_tracks_are_stamped_tagged_and_uploaded() {
    use crate::core::edit::{EditCmd, Field, Value};
    use crate::core::{hash, tagger};
    use std::time::Duration;

    let mut h = start("bucket-write");
    h.state().buckets.set_upload_delay(Duration::ZERO);
    let service = fake::Service::start("test-app-bucket-write");
    service.put("sets/Tune.mp3", &silent_mp3(40, "tune"));
    service.put("sets/Other.mp3", &silent_mp3(40, "other"));
    let form = BucketForm {
        name: "Gig box".into(),
        endpoint: service.endpoint.clone(),
        bucket: service.bucket.clone(),
        prefix: "sets".into(),
        access_key_id: fake::KEY_ID.into(),
        secret_access_key: fake::SECRET.into(),
        writable: true,
        ..Default::default()
    };
    h.state_mut()
        .dispatch(BucketCmd::Save { form, source: None }.into());
    settle_until(&mut h, |a| in_buckets(a).len() == 2);
    let cloud = in_buckets(h.state());
    let (other, _) = cloud[0].clone();
    let (tune, url) = cloud[1].clone();
    assert!(url.ends_with("Tune.mp3"));
    // Saving it checked the key can write, and left nothing behind; nothing has
    // been changed by finding the tracks.
    let asked = service.asked();
    assert!(
        asked
            .iter()
            .any(|a| a.what == "PUT" && a.key.contains(".earshot-write-check"))
    );
    assert_eq!(
        service.get("sets/Tune.mp3").unwrap(),
        silent_mp3(40, "tune")
    );

    // Not downloaded: its metadata can't be edited.
    let blocked =
        |a: &EarshotApp, ids: &[i64]| crate::ui::panels::status::edit_blocked(&a.index, ids);
    assert!(
        blocked(h.state(), &[tune])
            .unwrap()
            .contains("download this track")
    );

    // Downloaded: it's hashed, the hash is stamped into the copy, and the copy goes
    // up over the object.
    h.state_mut()
        .dispatch(BucketCmd::Download(vec![tune]).into());
    let stamped = |service: &fake::Service| {
        // (Read from a file: that's what the hash reader takes.)
        let at = scratch_dir("bucket-write-seen.mp3");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, service.get("sets/Tune.mp3").unwrap()).unwrap();
        hash::tag_hash(&at.as_path().into())
    };
    settle_until(&mut h, |_| stamped(&service).is_some());
    settle(&mut h);
    let copy = Location::Url(url.clone()).here().expect("its copy");
    assert_eq!(
        stamped(&service),
        Some(hash::content_hash(&copy.as_path().into()).unwrap())
    );
    assert_eq!(
        service.get("sets/Tune.mp3").unwrap(),
        std::fs::read(&copy).unwrap()
    );
    assert!(h.state().index.waiting().is_empty());
    // Once: what a new download gets is one job, and its copy is written after it.
    let puts = service.asked().iter().filter(|a| a.what == "PUT").count();
    assert_eq!(puts, 1);
    assert_eq!(blocked(h.state(), &[tune]), None);
    assert!(
        blocked(h.state(), &[tune, other])
            .unwrap()
            .contains("1 of these 2")
    );
    // The other one, not downloaded, is as it was.
    assert_eq!(
        service.get("sets/Other.mp3").unwrap(),
        silent_mp3(40, "other")
    );
    // The object earshot uploaded is the one it knows: reading the bucket again
    // reads nothing of it, and keeps the copy.
    service.asked();
    let source = h
        .state()
        .sources
        .iter()
        .find(|s| s.kind.is_bucket())
        .unwrap()
        .id;
    h.state_mut().dispatch(BucketCmd::Scan(source).into());
    settle(&mut h);
    assert!(service.asked().iter().all(|a| a.what == "LIST"));
    assert!(downloaded(&url));

    // An edit goes into the copy and up.
    let set = |h: &mut H, title: &str| {
        h.state_mut().dispatch(
            EditCmd::Set {
                tracks: vec![tune],
                values: vec![(Field::Title, Some(Value::Text(title.into())))],
            }
            .into(),
        );
    };
    let has = |service: &fake::Service, text: &str| {
        let bytes = service.get("sets/Tune.mp3").unwrap();
        bytes.windows(text.len()).any(|w| w == text.as_bytes())
    };
    set(&mut h, "Renamed");
    settle_until(&mut h, |_| has(&service, "Renamed"));
    settle(&mut h);
    assert!(stamped(&service).is_some());

    // And straight away, whatever the wait is: only a BPM waits.
    h.state()
        .buckets
        .set_upload_delay(Duration::from_secs(3600));
    set(&mut h, "Again");
    settle_until(&mut h, |_| has(&service, "Again"));
    settle(&mut h);
    assert!(h.state().index.waiting().is_empty());

    // A BPM (its analysis's) may be written again shortly, as a grid is fixed by
    // hand: the copy waits to be left alone (and shows on the bucket's icon).
    h.state_mut().dispatch(
        crate::core::index::LibraryCmd::Analyse {
            tracks: vec![tune],
            dynamic: false,
            asked: true,
        }
        .into(),
    );
    settle_until(&mut h, |a| a.index.waiting().iter().eq([&url]));
    settle(&mut h);
    assert!(h.state().index.waiting().iter().eq([&url]));
    assert!(!has(&service, "TBPM"));
    // The track's mark in the list is the clock, by that.
    let waiting = |a: &EarshotApp| {
        a.index.bucket_copy(a.index.get(tune).unwrap())
            == Some(crate::core::index::BucketCopy::Waiting)
    };
    assert!(waiting(h.state()));
    // Its pane says so too, and its window has the switch.
    h.get_by_label("1 track waiting to be uploaded");
    let bucket = h
        .state()
        .sources
        .iter()
        .find(|s| s.id == source)
        .unwrap()
        .clone();
    h.state_mut().panels.library.buckets.edit(&bucket);
    steps(&mut h, 3);
    h.get_by_label(crate::ui::panels::library::buckets::WRITABLE);
    render(&mut h, "bucket-write");
    h.get_by_label("Cancel").click();
    steps(&mut h, 2);
    let tip = |a: &EarshotApp| {
        a.panels.library.buckets.stack_items(&a.buckets.activity())[0]
            .tip
            .to_string()
    };
    assert!(
        tip(h.state()).contains("1 track waiting to be uploaded"),
        "{}",
        tip(h.state())
    );

    // An upload that's done while the copy is still waiting (it was written again
    // as it went up, and an upload only clears what it sent) leaves it to go again.
    // (Not while its bucket is being read through: the scan is all that's started.)
    h.state().buckets.forget_due(&url);
    h.state_mut().dispatch(BucketCmd::Scan(source).into());
    h.state()
        .buckets
        .uploaded(url.clone(), crate::core::bucket::sync::Outcome::Sent);
    h.step();
    assert_eq!(crate::core::background::pending(), 1);
    assert!(!has(&service, "TBPM"));
    settle_until(&mut h, |_| has(&service, "TBPM"));
    settle(&mut h);
    assert!(h.state().index.waiting().is_empty());

    // The copy is waiting again, and meanwhile the object changes in the bucket
    // (another computer wrote it): read through, what the bucket has wins. Nothing
    // is waiting, nothing goes up over it, and its title is the bucket's.
    let again = url.clone();
    h.state()
        .lib
        .store
        .call(move |w| w.mark_unsent(&again, true))
        .unwrap();
    settle_until(&mut h, |a| a.index.waiting().iter().eq([&url]));
    let theirs = scratch_dir("bucket-write-theirs.mp3");
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, silent_mp3(40, "tune")).unwrap();
    tagger::write(
        &theirs,
        &tagger::Wanted {
            title: Some("Theirs".into()),
            ..Default::default()
        },
    )
    .unwrap();
    service.put("sets/Tune.mp3", &std::fs::read(&theirs).unwrap());
    h.state_mut().dispatch(BucketCmd::Scan(source).into());
    settle_until(&mut h, |a| a.index.get(tune).unwrap().title == "Theirs");
    settle(&mut h);
    assert!(h.state().index.waiting().is_empty());
    assert!(!waiting(h.state()));
    assert!(has(&service, "Theirs") && !has(&service, "TBPM"));
    assert!(!tip(h.state()).contains("waiting"));
}

/// Removing tracks from the library asks first, and offers to delete their files
/// wherever they are: a bucket's object from its bucket, a file here from the disk.
#[test]
fn removing_tracks_offers_to_delete_their_files() {
    use crate::ui::app::remove::{DELETE, REMOVE};

    let mut h = start("bucket-delete");
    let service = fake::Service::start("test-app-bucket-delete");
    service.put("sets/Tune.mp3", &silent_mp3(40, "tune"));
    service.put("sets/Other.mp3", &silent_mp3(40, "other"));
    let form = BucketForm {
        name: "Gig box".into(),
        endpoint: service.endpoint.clone(),
        bucket: service.bucket.clone(),
        prefix: "sets".into(),
        access_key_id: fake::KEY_ID.into(),
        secret_access_key: fake::SECRET.into(),
        writable: true,
        ..Default::default()
    };
    h.state_mut()
        .dispatch(BucketCmd::Save { form, source: None }.into());
    settle_until(&mut h, |a| in_buckets(a).len() == 2);
    let cloud = in_buckets(h.state());
    let (other, _) = cloud[0].clone();
    let (tune, tune_url) = cloud[1].clone();
    // A file on this computer too.
    let (local, file) = h
        .state()
        .index
        .tracks()
        .iter()
        .find(|t| !crate::core::bucket::in_bucket(&t.path))
        .map(|t| (t.id, std::path::PathBuf::from(&t.path)))
        .expect("the fixture's tracks are files");
    assert!(file.symlink_metadata().is_ok());
    let listed = |a: &EarshotApp, id: i64| a.index.tracks().iter().any(|t| t.id == id);

    // Only from the library: the object stays in its bucket.
    h.state_mut()
        .dispatch(LibraryCmd::AskRemove(vec![other]).into());
    steps(&mut h, 3);
    assert!(listed(h.state(), other), "not before it's answered");
    h.get_by_label(REMOVE).click();
    settle_until(&mut h, |a| !listed(a, other));
    settle(&mut h);
    assert!(service.get("sets/Other.mp3").is_some());

    // And the files: gone from the bucket and from the disk. One with changes
    // waiting to go up has none waiting once it's gone.
    h.state()
        .buckets
        .set_upload_delay(std::time::Duration::from_secs(3600));
    let url = tune_url.clone();
    h.state()
        .lib
        .store
        .call(move |w| w.mark_unsent(&url, true))
        .unwrap();
    settle_until(&mut h, |a| a.index.waiting().contains(&tune_url));
    h.state_mut()
        .dispatch(LibraryCmd::AskRemove(vec![tune, local]).into());
    steps(&mut h, 3);
    render(&mut h, "bucket-delete");
    h.get_by_label(DELETE).click();
    settle_until(&mut h, |a| {
        !listed(a, tune) && !listed(a, local) && service.get("sets/Tune.mp3").is_none()
    });
    settle_until(&mut h, |_| file.symlink_metadata().is_err());
    settle_until(&mut h, |a| a.index.waiting().is_empty());
    assert!(
        service.get("sets/Other.mp3").is_some(),
        "only what was asked"
    );

    // Cancelled, nothing happens.
    let rest = h.state().index.tracks().len();
    let [another, last, ..] = ids(&h)[..] else {
        panic!("two of the fixture's tracks are left");
    };
    h.state_mut()
        .dispatch(LibraryCmd::AskRemove(vec![another]).into());
    steps(&mut h, 3);
    h.get_by_label("Cancel").click();
    settle(&mut h);
    assert_eq!(h.state().index.tracks().len(), rest);

    // "Don't ask again": what's chosen now is done from then on, and saved.
    use crate::core::settings::{self, OnRemove};
    h.state_mut()
        .dispatch(LibraryCmd::AskRemove(vec![another]).into());
    steps(&mut h, 3);
    h.get_by_label(crate::ui::app::remove::REMEMBER).click();
    steps(&mut h, 2);
    h.get_by_label(REMOVE).click();
    settle_until(&mut h, |a| !listed(a, another));
    assert_eq!(h.state().settings.on_remove, OnRemove::Keep);
    settle(&mut h);
    assert_eq!(
        settings::read::<OnRemove>(&h.state().lib.store.reader, settings::ON_REMOVE),
        Some(OnRemove::Keep)
    );
    let path = std::path::PathBuf::from(&h.state().index.get(last).unwrap().path);
    h.state_mut()
        .dispatch(LibraryCmd::AskRemove(vec![last]).into());
    settle_until(&mut h, |a| !listed(a, last));
    assert!(h.state().asking_remove.is_none(), "not asked");
    assert!(path.symlink_metadata().is_ok(), "the file is kept");
}
