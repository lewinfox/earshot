//! The metadata editor through its window: opened from the track menu's "Edit metadata…",
//! a typed title saved and undone with Ctrl+Z, "edited" and Revert back to the file's
//! value, and a bulk edit that leaves the mixed fields alone.

use egui_kittest::kittest::{NodeT, Queryable};

use super::*;
use crate::core::edit::{EditCmd, Field, Value};
use crate::core::view::Modal;

/// The editor shows where its values came from, once the Store has said (it's asked
/// as the editor opens).
#[track_caller]
fn sources_shown(h: &mut H, label: &str) {
    settle(h);
    assert!(
        h.query_all_by_label(label).next().is_some(),
        "no \"{label}\" in the editor"
    );
}

/// The editor's text box holding `value`.
fn text_box<'a>(h: &'a H, value: &'a str) -> egui_kittest::Node<'a> {
    h.get_all_by_value(value)
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .expect("the text box")
}

#[test]
fn edit_info_saves_undoes_and_reverts() {
    let mut h = start("edit-info");
    let ids = ids(&h);
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    steps(&mut h, 2);
    let file_title = title(&h, ids[0]);
    let title_now = |a: &EarshotApp| a.index.get(ids[0]).unwrap().title.clone();

    // Right-click the row, "Edit metadata…".
    h.get_by_label(&file_title).click_secondary();
    steps(&mut h, 2);
    h.get_by_label("Edit metadata…").click();
    steps(&mut h, 2);
    assert!(h.state().modals.is_open(Modal::Metadata));
    sources_shown(&mut h, "file");

    // Type a new title over the old one and save: the list has it at once.
    text_box(&h, &file_title).focus();
    steps(&mut h, 1);
    press(&mut h, egui::Modifiers::COMMAND, Key::A);
    text_box(&h, &file_title).type_text("Renamed");
    steps(&mut h, 2);
    h.get_by_label("Save").click();
    settle_until(&mut h, |a| title_now(a) == "Renamed");
    assert!(!h.state().modals.is_open(Modal::Metadata));
    h.get_by_label("Renamed");

    // Ctrl+Z undoes it, Ctrl+Shift+Z redoes it.
    press(&mut h, egui::Modifiers::COMMAND, Key::Z);
    settle_until(&mut h, |a| title_now(a) == file_title);
    press(
        &mut h,
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        Key::Z,
    );
    settle_until(&mut h, |a| title_now(a) == "Renamed");

    // Opened again, the title shows as edited; Revert and save: the file's again.
    h.state_mut().dispatch(EditCmd::Editor(vec![ids[0]]).into());
    sources_shown(&mut h, "edited");
    render(&mut h, "edit-info");
    h.get_by_label("Revert").click();
    steps(&mut h, 2);
    h.get_by_label("Save").click();
    settle_until(&mut h, |a| title_now(a) == file_title);

    // Two tracks, one with an artist of its own: rate both, and the artists stay
    // as they were.
    h.state_mut().dispatch(
        EditCmd::Set {
            tracks: vec![ids[1]],
            values: vec![(Field::Artist, Some(Value::Text("Someone".into())))],
        }
        .into(),
    );
    settle_until(&mut h, |a| a.index.get(ids[1]).unwrap().artist == "Someone");
    h.state_mut()
        .dispatch(EditCmd::Editor(vec![ids[1], ids[2]]).into());
    sources_shown(&mut h, "edited");
    h.get_by_label("2 tracks");
    render(&mut h, "edit-info-bulk");
    // The rating's "4", on the Rating row with its "5" beside it (a deck's hot cue
    // pad "4" can be on the same line behind the window).
    let row = h.get_by_label("Rating").rect().center().y;
    let on_row = |n: &egui_kittest::Node<'_>| (n.rect().center().y - row).abs() < 8.0;
    let fives: Vec<egui::Rect> = h
        .get_all_by_label("5")
        .filter(|n| on_row(n))
        .map(|n| n.rect())
        .collect();
    h.get_all_by_label("4")
        .find(|n| {
            let r = n.rect();
            on_row(n)
                && fives
                    .iter()
                    .any(|f| f.left() > r.right() && f.left() - r.right() < r.width())
        })
        .expect("the rating's 4")
        .click();
    steps(&mut h, 2);
    h.get_by_label("Save").click();
    let t = |a: &EarshotApp, i: usize| a.index.get(ids[i]).unwrap().clone();
    settle_until(&mut h, |a| {
        t(a, 1).rating == Some(4) && t(a, 2).rating == Some(4)
    });
    assert_eq!(
        (
            t(h.state(), 1).artist.as_str(),
            t(h.state(), 2).artist.as_str()
        ),
        ("Someone", "")
    );
    // One undo step for both.
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| {
        t(a, 1).rating.is_none() && t(a, 2).rating.is_none()
    });
}

/// What the editor saves goes into the file's tags (`core::tagger`), an undo takes
/// it out again, and a file that can't be written is left alone.
#[test]
fn edits_are_written_to_the_files_tags() {
    use earshot_engine::decode::read_tags;
    let mut h = start("edit-writes-tags");
    let ids = ids(&h);
    let path_of = |h: &H, i: usize| PathBuf::from(&h.state().index.get(ids[i]).unwrap().path);
    let (path, locked) = (path_of(&h, 0), path_of(&h, 1));
    // The fixture files are shared and read-only: this test's own copy of one, which
    // the library then has to look at again (it's a changed file).
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    h.state_mut().dispatch(LibraryCmd::Rescan.into());
    settle(&mut h);
    let tags = |p: &Path| read_tags(&p.into()).unwrap();
    assert_eq!((tags(&path).title, tags(&path).key), (None, None));

    let set = |h: &mut H, values: Vec<(Field, Option<Value>)>| {
        h.state_mut().dispatch(
            EditCmd::Set {
                tracks: vec![ids[0], ids[1]],
                values,
            }
            .into(),
        );
    };
    set(
        &mut h,
        vec![
            (Field::Title, Some(Value::Text("Renamed".into()))),
            (Field::Key, Some(Value::Text("Am".into()))),
        ],
    );
    settle_until(&mut h, |a| a.index.get(ids[0]).unwrap().title == "Renamed");
    settle(&mut h);
    let now = tags(&path);
    assert_eq!(now.title.as_deref(), Some("Renamed"));
    // As the library shows it.
    assert_eq!(now.key.as_deref(), Some("8A"));
    // The same audio, so the same track: a scan finds nothing changed.
    let audio = |b: &[u8]| b[44..44 + 4096].to_vec();
    assert_eq!(audio(&std::fs::read(&path).unwrap()), audio(&bytes));
    h.state_mut().dispatch(LibraryCmd::Rescan.into());
    settle(&mut h);
    assert_eq!(h.state().index.get(ids[0]).unwrap().title, "Renamed");
    assert_eq!(super::ids(&h), ids);
    // The read-only file is as it was.
    assert_eq!(tags(&locked).title, None);
    assert_eq!(h.state().index.get(ids[1]).unwrap().title, "Renamed");

    // Undo: the title earshot wrote comes out of the file again.
    h.state_mut().dispatch(Command::Undo);
    settle_until(&mut h, |a| a.index.get(ids[0]).unwrap().title != "Renamed");
    settle(&mut h);
    assert_eq!(tags(&path).title, None);
}
