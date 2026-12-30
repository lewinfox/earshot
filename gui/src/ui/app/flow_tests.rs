//! Prepare's Flow tab, driven through the whole app: renaming from the canvas,
//! dragging cards, dropping tracks, the suggestions pane, and what's kept in the
//! database between runs.

use egui::{PointerButton, Pos2, pos2, vec2};
use egui_kittest::kittest::Queryable;

use super::tests::{H, ids, render, settle_until, start, steps};
use super::*;
use crate::core::view::Tool;
use crate::core::worker_client::testing::stand_in;
use crate::ui::panels::library::drag::{self, DragPayload, Origin};

/// The app in Prepare's Flow tab.
fn flow_tab(test: &str) -> H {
    let mut h = start(test);
    h.state_mut()
        .dispatch(ViewCmd::SetMode(Mode::Prepare).into());
    h.state_mut().dispatch(ViewCmd::Tool(Tool::Flow).into());
    steps(&mut h, 3);
    h
}

/// Put `n` tracks on the canvas as cards, and wait for the Flow to be saved.
fn with_cards(h: &mut H, n: usize) -> CollectionId {
    let ids: Vec<i64> = ids(h).into_iter().take(n).collect();
    h.state_mut().dispatch(FlowCmd::AddTracks(ids).into());
    h.state_mut().flow().fit();
    settle_until(h, |a| {
        a.panels
            .flow
            .flow
            .is_some_and(|id| a.collections.get(id).is_some())
    });
    steps(h, 5);
    h.state().panels.flow.flow.unwrap()
}

fn press(h: &H, at: Pos2, pressed: bool) {
    h.event(egui::Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    });
}

/// Move the pointer from `from` to `to` over a few frames, as a hand would.
fn glide(h: &mut H, from: Pos2, to: Pos2) {
    for i in 1..=8 {
        h.hover_at(from + (to - from) * (i as f32 / 8.0));
        steps(h, 1);
    }
}

#[test]
fn the_title_renames_the_flow_as_it_is_typed() {
    let mut h = flow_tab("flow-title");
    let id = with_cards(&mut h, 1);
    let name = CollectionKind::Flow.untitled();
    // The title field (the tree's row has the name too).
    let field = |n: &egui_kittest::kittest::AccessKitNode<'_>| {
        n.role() == egui::accesskit::Role::TextInput && n.value().as_deref() == Some(name)
    };
    h.get_by(field).focus();
    steps(&mut h, 2);
    h.key_press(egui::Key::End);
    steps(&mut h, 1);
    h.get_by(field).type_text(" Night");
    // No Enter: the tree follows as it's typed.
    settle_until(&mut h, |a| {
        a.collections
            .get(id)
            .is_some_and(|c| c.name == "Untitled Flow Night")
    });
    // On the left pane's library tab.
    h.state_mut().dispatch(ViewCmd::Aside(None).into());
    h.state_mut()
        .dispatch(ViewCmd::Source(Some(crate::core::view::Source::Flows)).into());
    steps(&mut h, 3);
    assert!(
        h.query_by_label_contains("Untitled Flow Night").is_some(),
        "the library's tree shows the new name"
    );
    assert_eq!(h.state().panels.flow.name, "Untitled Flow Night");
}

#[test]
fn a_card_dragged_off_the_canvas_has_a_ghost_and_stays_put() {
    let mut h = flow_tab("flow-ghost");
    with_cards(&mut h, 1);
    let node = h.state().panels.flow.graph().nodes[0].clone();
    let at = h.state().panels.flow.card_on_screen(node.id).unwrap();

    // Moved on the canvas: it moves.
    h.hover_at(at);
    steps(&mut h, 1);
    press(&h, at, true);
    steps(&mut h, 1);
    let to = at + vec2(60.0, 30.0);
    glide(&mut h, at, to);
    assert!(!h.state().panels.flow.dragged_off());
    assert!(drag::payload(&h.ctx).is_none(), "no ghost on the canvas");
    press(&h, to, false);
    steps(&mut h, 2);
    let moved = h.state().panels.flow.graph().nodes[0].clone();
    assert!(
        moved.x > node.x + 20.0 && moved.y > node.y + 10.0,
        "{moved:?}"
    );

    // Dragged over the library: a ghost follows the pointer and the card stays put.
    let at = h.state().panels.flow.card_on_screen(node.id).unwrap();
    h.hover_at(at);
    steps(&mut h, 1);
    press(&h, at, true);
    steps(&mut h, 1);
    let library = pos2(250.0, at.y);
    glide(&mut h, at, library);
    assert!(h.state().panels.flow.dragged_off());
    assert!(
        matches!(drag::payload(&h.ctx).as_deref(), Some(DragPayload::Tracks { ids, origin: Origin::Flow, .. }) if *ids == vec![node.track]),
        "it carries its track, so the shell draws the ghost"
    );
    render(&mut h, "flow-ghost");
    press(&h, library, false);
    steps(&mut h, 2);
    assert!(!h.state().panels.flow.dragged_off());
    assert!(drag::payload(&h.ctx).is_none());
    assert_eq!(h.state().panels.flow.graph().nodes[0], moved);
}

#[test]
fn dropping_tracks_on_the_canvas_adds_a_card_each() {
    let mut h = flow_tab("flow-drop");
    let tracks: Vec<i64> = ids(&h).into_iter().take(3).collect();
    let at = h.state().panels.flow.card_on_screen_at(pos2(300.0, 150.0));
    h.hover_at(at);
    steps(&mut h, 1);
    press(&h, at, true);
    steps(&mut h, 1);
    // As if dragged from the library: several tracks at once.
    egui::DragAndDrop::set_payload(
        &h.ctx,
        DragPayload::Tracks {
            ids: tracks.clone(),
            origin: Origin::Library,
            entries: vec![],
        },
    );
    glide(&mut h, at, at + vec2(10.0, 10.0));
    press(&h, at + vec2(10.0, 10.0), false);
    steps(&mut h, 3);
    let g = h.state().panels.flow.graph();
    let on: Vec<i64> = g.nodes.iter().map(|n| n.track).collect();
    assert_eq!(on, tracks);
    assert!(g.edges.is_empty(), "dropped cards aren't linked");
    settle_until(&mut h, |a| a.panels.flow.flow.is_some());
}

#[test]
fn the_left_pane_switches_between_library_and_suggestions() {
    use crate::core::view::Aside;
    let mut h = flow_tab("flow-suggest");
    with_cards(&mut h, 1);
    assert!(h.query_by_label("After").is_some(), "suggestions at first");
    render(&mut h, "flow-suggestions");
    h.get_by_label("Library").click();
    steps(&mut h, 20);
    assert_eq!(h.state().prefs.prepare.aside, None);
    assert!(h.query_by_label("After").is_none(), "the library instead");
    render(&mut h, "flow-library");
    assert_eq!(h.state().panels.library.focused_pane, Pane::Library);
    h.get_by_label("Suggestions").click();
    steps(&mut h, 20);
    assert_eq!(h.state().prefs.prepare.aside, Some(Aside::Suggestions));
    assert!(h.query_by_label("After").is_some(), "suggestions again");
    assert_eq!(h.state().panels.library.focused_pane, Pane::Suggest);
    h.get_by_label("Camelot").click();
    steps(&mut h, 20);
    assert_eq!(h.state().prefs.prepare.aside, Some(Aside::Camelot));
    assert!(
        h.state().panels.library.camelot.wheel.is_some(),
        "the wheel"
    );
    assert_eq!(h.state().panels.library.focused_pane, Pane::Library);
    render(&mut h, "flow-camelot");
    // The wheel's pane is as tall as dragged, and the wheel fits it: taller, a
    // bigger wheel; shorter, a smaller (narrower) one.
    let radius = |h: &H| h.state().panels.library.camelot.wheel.unwrap().1;
    let resize = |h: &mut H, share: f32| {
        h.state_mut()
            .dispatch(ViewCmd::Resize(crate::core::view::Region::CamelotWheel, share).into());
        steps(h, 3);
    };
    resize(&mut h, 0.9);
    let tall = radius(&h);
    resize(&mut h, 0.0);
    assert!(radius(&h) < tall, "{} < {tall}", radius(&h));
    h.get_by_label("Suggestions").click();
    steps(&mut h, 20);
    // Stepping back out of the suggestions with the knob goes to the library's tab.
    h.state_mut().dispatch(ViewCmd::PaneStep(-1).into());
    steps(&mut h, 20);
    assert_eq!(h.state().prefs.prepare.aside, None);
    assert_eq!(h.state().panels.library.focused_pane, Pane::Library);
}

#[test]
fn the_open_flow_and_its_view_come_back_from_the_database() {
    let test = "flow-restore";
    let mut h = flow_tab(test);
    let id = with_cards(&mut h, 2);
    let view = [-100.0, -50.0, 900.0, 450.0];
    h.state_mut().flow().set_view(view);
    let reader = h.state().lib.store.reader.clone();
    let saved = |key: &str| reader.setting(key).ok().flatten();
    // The view is saved once it has held still for a moment of frames.
    steps(&mut h, 4);
    settle_until(&mut h, |_| {
        saved(settings::FLOW_OPEN).as_deref() == Some(id.to_string().as_str())
            && reader.flow_camera(id).ok().flatten().is_some()
    });
    // The camera is kept as the view was (the canvas may have resized it to fit).
    let kept = h.state().panels.flow.view();
    drop(h);

    // A second run on the same database.
    let services = Services {
        folders: crate::core::folders::Folders::all_in(&super::tests::scratch_dir(test)),
        null_audio: true,
        worker: stand_in,
        midi: false,
        secrets: std::sync::Arc::new(crate::core::bucket::MemorySecrets::default()),
    };
    let mut h = super::tests::build(test, services);
    settle_until(&mut h, |a| a.panels.flow.flow == Some(id));
    let flow = &h.state().panels.flow;
    assert_eq!(flow.graph().nodes.len(), 2);
    assert_eq!(flow.view(), kept);
}

/// Showing something in the library opens the left pane's library tab, whichever tab
/// was open.
#[test]
fn showing_a_new_playlist_opens_the_library_tab() {
    use crate::core::collections::CollectionCmd;
    use crate::core::view::Aside;
    let mut h = flow_tab("flow-show-library");
    for tab in [Aside::Suggestions, Aside::Camelot] {
        h.state_mut().dispatch(ViewCmd::Aside(Some(tab)).into());
        steps(&mut h, 3);
        assert_eq!(h.state().prefs.prepare.aside, Some(tab));
        h.state_mut().dispatch(
            CollectionCmd::Create {
                kind: CollectionKind::Playlist,
                parent: None,
                tracks: vec![],
                query: None,
            }
            .into(),
        );
        steps(&mut h, 5);
        assert_eq!(h.state().prefs.prepare.aside, None, "{tab:?}");
    }
}

/// Zoomed in, a card's text is laid out at the size it's shown at (not drawn at 1:1
/// and stretched by the canvas's zoom, which blurs it).
#[test]
fn card_text_is_laid_out_for_the_zoom() {
    let mut h = flow_tab("flow-zoom");
    with_cards(&mut h, 1);
    let track = h.state().panels.flow.graph().nodes[0].track;
    let title = h.state().index.get(track).unwrap().title.clone();
    // The title's font size as drawn this frame.
    let size = |h: &H| {
        h.output()
            .shapes
            .iter()
            .find_map(|c| match &c.shape {
                egui::Shape::Text(t) if t.galley.job.text == title => {
                    Some(t.galley.job.sections[0].format.font_id.size)
                }
                _ => None,
            })
            .expect("the title is drawn")
    };
    let node = h.state().panels.flow.graph().nodes[0].id;
    let before_at = h.state().panels.flow.card_on_screen(node).unwrap();
    let before = size(&h);
    render(&mut h, "flow-unzoomed");
    for _ in 0..10 {
        h.hover_at(before_at);
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, 300.0),
            modifiers: Default::default(),
        });
        steps(&mut h, 2);
    }
    steps(&mut h, 5);
    render(&mut h, "flow-zoomed");
    let k = size(&h) / before;
    assert!(k > 1.3, "laid out at {k}× when zoomed in");
}

/// Which of "Pick 00".."Pick {n-1}" the "+" popup shows: those on the canvas, right
/// of its left edge (the left pane's list may show them too).
fn in_popup(h: &H, n: usize) -> Vec<String> {
    let name = CollectionKind::Flow.untitled();
    let title = |n: &egui_kittest::kittest::AccessKitNode<'_>| {
        n.role() == egui::accesskit::Role::TextInput && n.value().as_deref() == Some(name)
    };
    let left = h.get_by(title).rect().left();
    (0..n)
        .map(|i| format!("Pick {i:02}"))
        .filter(|t| h.query_all_by_label(t).any(|n| n.rect().left() > left))
        .collect()
}

/// The card titled `title` in the "+" popup (not its row in the left pane's list).
fn popup_card<'h>(h: &'h H, title: &'h str) -> egui_kittest::Node<'h> {
    let name = CollectionKind::Flow.untitled();
    let field = |n: &egui_kittest::kittest::AccessKitNode<'_>| {
        n.role() == egui::accesskit::Role::TextInput && n.value().as_deref() == Some(name)
    };
    let left = h.get_by(field).rect().left();
    h.query_all_by_label(title)
        .find(|n| n.rect().left() > left)
        .unwrap_or_else(|| panic!("{title} isn't in the popup"))
}

/// The "+" suggestions come nine at a time: › pages on to the next nine, ‹ back.
#[test]
fn the_plus_suggestions_page_through_nine_at_a_time() {
    let mut h = flow_tab("flow-pages");
    with_cards(&mut h, 1);
    // A library of the card's track and 25 that all mix with it.
    let start = h.state().panels.flow.graph().nodes[0].track;
    let track = |id: i64, title: &str| {
        let mut t = crate::core::track::lib_track(id, title, "x");
        t.key = Some("8A".into());
        t.tag_bpm = Some(124.0);
        t
    };
    let picks = (0..25).map(|i| track(1000 + i, &format!("Pick {i:02}")));
    let tracks = std::iter::once(track(start, "Start"))
        .chain(picks)
        .collect();
    h.state_mut().index.replace(tracks);
    h.state_mut().flow().open_first_suggestions();
    steps(&mut h, 3);
    let shown = |h: &H| in_popup(h, 25);

    render(&mut h, "flow-pages");
    let first = shown(&h);
    assert_eq!(first.len(), 9, "{first:?}");
    assert!(h.query_by_label("Page 1 of 3").is_some());
    h.get_by_label("›").click();
    steps(&mut h, 3);
    let second = shown(&h);
    assert_eq!(second.len(), 9, "{second:?}");
    assert!(second.iter().all(|t| !first.contains(t)), "the next nine");
    h.get_by_label("›").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h).len(), 7, "the last seven");
    assert!(h.query_by_label("Page 3 of 3").is_some());
    // No page after the last.
    h.get_by_label("›").click();
    steps(&mut h, 3);
    assert!(h.query_by_label("Page 3 of 3").is_some());
    h.get_by_label("‹").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h), second, "back a page");
    // Each is a track card: the track menu on right-click, and a click adds it after
    // the card.
    let pick = second[0].clone();
    popup_card(&h, &pick).click_secondary();
    steps(&mut h, 3);
    assert!(
        h.query_all_by_label_contains("Load to deck").count() > 0,
        "the track menu"
    );
    // (Escape closes the menu and the popup.)
    h.key_press(egui::Key::Escape);
    steps(&mut h, 3);
    h.state_mut().flow().open_first_suggestions();
    steps(&mut h, 3);
    let pick = first[0].clone();
    popup_card(&h, &pick).click();
    steps(&mut h, 5);
    let g = h.state().panels.flow.graph();
    assert_eq!(g.nodes.len(), 2, "added after the card");
    let added = h.state().index.get(g.nodes[1].track).unwrap().title.clone();
    assert_eq!(added, pick);
}

/// "Use" in the "+" grid: its own suggestions, or what the Suggestions or Camelot
/// pane lists now (tracks already in the Flow left out).
#[test]
fn the_plus_grid_uses_another_panes_list() {
    use crate::ui::panels::library::table::{ColumnId, TableView};
    let mut h = flow_tab("flow-grid-use");
    with_cards(&mut h, 1);
    // The card's track (8A), five picks in 9A and five in 8A.
    let start = h.state().panels.flow.graph().nodes[0].track;
    let track = |id: i64, title: &str, key: &str| {
        let mut t = crate::core::track::lib_track(id, title, "x");
        t.key = Some(key.into());
        t.tag_bpm = Some(124.0);
        t
    };
    let picks = (0..10).map(|i| {
        let key = if i < 5 { "9A" } else { "8A" };
        track(1000 + i, &format!("Pick {i:02}"), key)
    });
    let tracks = std::iter::once(track(start, "Start", "8A"))
        .chain(picks)
        .collect();
    h.state_mut().index.replace(tracks);
    h.state_mut().flow().open_first_suggestions();
    steps(&mut h, 3);
    let shown = |h: &H| in_popup(h, 10);
    assert_eq!(shown(&h).len(), 9, "its own: a page of all ten");

    // The Camelot pane's list: the library through the wheel's keys. (The popup's
    // "Camelot" is drawn after the left pane's tab of that name.)
    let k9a = crate::core::keys::parse_key("9A").unwrap();
    let library = &mut h.state_mut().panels.library.main.tables;
    library.get_mut(TableView::Library).set_keys([k9a].into());
    h.query_all_by_label("Camelot").last().unwrap().click();
    steps(&mut h, 3);
    let nine_a: Vec<String> = (0..5).map(|i| format!("Pick {i:02}")).collect();
    assert_eq!(shown(&h), nine_a);

    // The Suggestions pane's: its rows, through its own table's filters.
    let suggest = h
        .state_mut()
        .panels
        .library
        .main
        .tables
        .get_mut(TableView::Suggest);
    *suggest.filter_mut(ColumnId::Title) =
        crate::ui::panels::library::table::Filter::Text("Pick 0".into());
    h.get_by_label("Suggested").click();
    steps(&mut h, 3);
    let listed: Vec<String> = {
        let a = h.state();
        let titles = a.panels.library.suggest.list.iter();
        titles
            .filter_map(|s| a.index.get(s.id).map(|t| t.title.clone()))
            .filter(|t| t.starts_with("Pick 0"))
            .collect()
    };
    render(&mut h, "flow-grid-use");
    let suggested = shown(&h);
    assert!(!suggested.is_empty(), "the pane lists the picks");
    assert_eq!(suggested.len(), listed.len().min(9));
    assert!(
        suggested.iter().all(|t| listed.contains(t)),
        "{suggested:?} {listed:?}"
    );

    // Back to its own.
    h.get_by_label("None").click();
    steps(&mut h, 3);
    assert_eq!(shown(&h).len(), 9);
}
