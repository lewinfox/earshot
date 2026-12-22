//! One section's collections in the left pane (Playlists, Crates or Flows), in
//! folders and sub-folders you can make, rename, move (drag one onto a folder, or
//! onto the heading for the top level) and delete. Each kind has its own icon; a
//! Flow that is one chain of cards gets a list, one that branches a fork. Click one
//! to list its tracks; drop tracks on a crate, playlist or Flow to add them. Tracks
//! held over a playlist or crate list it, and over a closed folder open it.

use std::cell::RefCell;
use std::path::PathBuf;

use egui::{RichText, Sense, Stroke, Ui, pos2, vec2};

use super::drag::{self, DragPayload};
use crate::core::collections::{
    Collection, CollectionCmd, CollectionId, CollectionKind, Collections, Section,
};
use crate::core::drives::Drive;
use crate::core::export::TargetKind;
use crate::ui::panels::library::external::send_menu;
use crate::ui::theme::THEME;
use crate::ui::widgets::spring;

#[derive(Default)]
pub struct CollectionsUi {
    /// The item whose name is being edited, and the text so far.
    renaming: Option<(CollectionId, String)>,
    /// Focus the rename box on the next frame.
    focus: bool,
    /// Folders closed (by their arrow or the browse knob); the rest are open.
    closed: std::collections::HashSet<CollectionId>,
}

/// What the tree needs from the rest of the window.
pub struct TreeCtx<'a> {
    pub collections: &'a Collections,
    /// The tracks, for a playlist's or crate's length.
    pub lib: &'a crate::core::index::LibraryIndex,
    /// The one showing (on the canvas or as the track list), highlighted.
    pub open: Option<CollectionId>,
    /// The browse knob's highlight, outlined; `scroll`: it just moved, so bring it
    /// into view.
    pub cursor: Option<CollectionId>,
    pub scroll: bool,
    /// The library's search, which a new smart playlist starts from.
    pub search: &'a str,
    /// The USB sticks plugged in, for "Send to", and what was sent where.
    pub sticks: &'a [Drive],
    pub sends: &'a RefCell<Vec<(CollectionId, PathBuf, TargetKind)>>,
    /// With bucket sources: the collections whose bucket tracks are kept downloaded
    /// (the menus offer it). `None` with no buckets.
    pub offline: Option<&'a std::collections::HashSet<CollectionId>>,
}

/// The menu item that keeps a collection's bucket tracks downloaded, where there are
/// buckets.
fn offline_item(ui: &mut Ui, id: CollectionId, cx: &TreeCtx, out: &mut Vec<CollectionCmd>) {
    let Some(offline) = cx.offline else { return };
    let mut on = offline.contains(&id);
    if ui
        .checkbox(&mut on, "Keep available offline")
        .on_hover_text(
            "Download its tracks that are in buckets now, and keep them downloaded \
             whatever room the cache needs: for a set that mustn't depend on the \
             connection.",
        )
        .clicked()
    {
        out.push(CollectionCmd::KeepOffline { id, on });
        ui.close();
    }
}

impl CollectionsUi {
    /// Open or close a folder.
    pub fn set_open(&mut self, folder: CollectionId, open: bool) {
        if open {
            self.closed.remove(&folder);
        } else {
            self.closed.insert(folder);
        }
    }

    /// The section's rows as the tree shows them, top to bottom (not inside closed
    /// folders), each with its folder.
    pub fn visible(
        &self,
        cs: &Collections,
        section: Section,
    ) -> Vec<(CollectionId, Option<CollectionId>)> {
        fn walk(
            ui: &CollectionsUi,
            cs: &Collections,
            section: Section,
            folder: Option<CollectionId>,
            out: &mut Vec<(CollectionId, Option<CollectionId>)>,
        ) {
            for c in cs.children_in(section, folder) {
                out.push((c.id, folder));
                if c.kind == CollectionKind::Folder && !ui.closed.contains(&c.id) {
                    walk(ui, cs, section, Some(c.id), out);
                }
            }
        }
        let mut out = vec![];
        walk(self, cs, section, None, &mut out);
        out
    }

    /// Edit an item's name in place (e.g. just after creating it).
    pub fn start_rename(&mut self, c: &Collection) {
        self.renaming = Some((c.id, c.name.clone()));
        self.focus = true;
    }

    /// The section's tree.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        section: Section,
        cx: &TreeCtx,
        out: &mut Vec<CollectionCmd>,
    ) {
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let header = ui
                    .horizontal(|ui| {
                        ui.label(
                            RichText::new(section.label().to_uppercase())
                                .size(10.0)
                                .color(THEME.muted),
                        );
                        ui.menu_button(RichText::new("+").color(THEME.muted), |ui| {
                            new_menu(ui, section, None, cx, out)
                        })
                        .response
                        .on_hover_text(format!("New {} or folder", section.kinds()[0].label()));
                    })
                    .response;
                // Drop on the heading: move to the top level.
                drop_target(ui, &header, None, cx, out);
                if cx.collections.children_in(section, None).is_empty() {
                    ui.label(
                        RichText::new(match section {
                            Section::Playlists => "Playlists you make are kept here.",
                            Section::Crates => "Crates you make are kept here.",
                            Section::Flows => "Flows you plan are kept here.",
                        })
                        .size(11.0)
                        .color(THEME.muted),
                    );
                }
                self.contents(ui, section, None, cx, out);
                // The space below: also the top level.
                let rest = ui.allocate_response(
                    vec2(ui.available_width(), ui.available_height().max(20.0)),
                    Sense::hover(),
                );
                drop_target(ui, &rest, None, cx, out);
            });
    }

    /// What's directly inside `folder`.
    fn contents(
        &mut self,
        ui: &mut Ui,
        section: Section,
        folder: Option<CollectionId>,
        cx: &TreeCtx,
        out: &mut Vec<CollectionCmd>,
    ) {
        for c in cx.collections.children_in(section, folder) {
            if c.kind == CollectionKind::Folder {
                let id = ui.make_persistent_id(("collection-folder", c.id));
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    true,
                );
                state.set_open(!self.closed.contains(&c.id));
                let (_, header, _) = state
                    .show_header(ui, |ui| self.folder_label(ui, section, c, cx, out))
                    .body(|ui| self.contents(ui, section, Some(c.id), cx, out));
                drop_target(ui, &header.response, Some(c), cx, out);
                // Its arrow clicked: keep what it says.
                if let Some(s) = egui::collapsing_header::CollapsingState::load(ui.ctx(), id) {
                    self.set_open(c.id, s.is_open());
                }
                let closed = self.closed.contains(&c.id);
                if held_over(ui, &header.response, c.id, closed) {
                    self.set_open(c.id, true);
                }
            } else {
                let r = ui.horizontal(|ui| {
                    ui.add_space(ui.spacing().indent - 14.0);
                    icon(ui, c);
                    self.label(ui, c, cx, out);
                });
                let lists = matches!(c.kind, CollectionKind::Playlist | CollectionKind::Crate);
                if held_over(ui, &r.response, c.id, lists && cx.open != Some(c.id)) {
                    out.push(CollectionCmd::Show(c.id));
                }
                drop_target(ui, &r.response, Some(c), cx, out);
            }
        }
    }

    fn folder_label(
        &mut self,
        ui: &mut Ui,
        section: Section,
        f: &Collection,
        cx: &TreeCtx,
        out: &mut Vec<CollectionCmd>,
    ) {
        if self.rename_box(ui, f.id, out) {
            return;
        }
        let r = ui
            .selectable_label(cx.open == Some(f.id), RichText::new(&f.name).strong())
            .interact(Sense::click_and_drag())
            .on_hover_text("Click to list every track in it; drag onto another folder to move");
        super::outline(ui, &r, cx.cursor == Some(f.id), cx.scroll);
        r.dnd_set_drag_payload(DragPayload::Collection(f.id));
        if r.clicked() {
            out.push(CollectionCmd::Show(f.id));
        }
        if r.double_clicked() {
            self.start_rename(f);
        }
        r.context_menu(|ui| {
            ui.menu_button("New here", |ui| new_menu(ui, section, Some(f.id), cx, out));
            ui.separator();
            if ui.button("Rename").clicked() {
                self.start_rename(f);
                ui.close();
            }
            move_menu(ui, f, cx.collections, out);
            send_to(ui, f.id, cx);
            offline_item(ui, f.id, cx, out);
            let inside = cx.collections.count_inside(f.id);
            ui.menu_button("Delete", |ui| {
                let label = match inside {
                    0 => "Delete this folder".to_string(),
                    1 => "Delete this folder and the one thing in it".to_string(),
                    n => format!("Delete this folder and the {n} things in it"),
                };
                if ui.button(label).clicked() {
                    out.push(CollectionCmd::Delete(f.id));
                    ui.close();
                }
            });
        });
    }

    fn label(&mut self, ui: &mut Ui, c: &Collection, cx: &TreeCtx, out: &mut Vec<CollectionCmd>) {
        if self.rename_box(ui, c.id, out) {
            return;
        }
        let n = c.tracks.len();
        let tip = match c.kind {
            CollectionKind::Flow => format!(
                "Flow: {n} card{}{}. Double-click to open it on the canvas",
                if n == 1 { "" } else { "s" },
                if c.linear {
                    " in one chain"
                } else {
                    ", branching"
                }
            ),
            CollectionKind::Smart => format!(
                "Smart playlist: {}",
                c.query
                    .as_deref()
                    .filter(|q| !q.is_empty())
                    .unwrap_or("every track")
            ),
            k => format!("{}: {n} track{}", k.label(), if n == 1 { "" } else { "s" }),
        };
        // A playlist or crate: its name, then how many tracks and how long, dimmer.
        let text: egui::WidgetText = match c.kind {
            CollectionKind::Playlist | CollectionKind::Crate => {
                let font = egui::TextStyle::Button.resolve(ui.style());
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    &c.name,
                    0.0,
                    egui::TextFormat::simple(font.clone(), egui::Color32::PLACEHOLDER),
                );
                job.append(
                    &crate::ui::util::count_and_length(cx.lib, &c.tracks),
                    6.0,
                    egui::TextFormat::simple(font, THEME.muted),
                );
                job.into()
            }
            _ => c.name.as_str().into(),
        };
        let r = ui
            .selectable_label(cx.open == Some(c.id), text)
            .interact(Sense::click_and_drag())
            .on_hover_text(tip);
        // Named for what it is, without the count and length.
        r.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                cx.open == Some(c.id),
                &c.name,
            )
        });
        super::outline(ui, &r, cx.cursor == Some(c.id), cx.scroll);
        r.dnd_set_drag_payload(DragPayload::Collection(c.id));
        if r.clicked() {
            out.push(CollectionCmd::Show(c.id));
        }
        if r.double_clicked() {
            if c.kind == CollectionKind::Flow {
                out.push(CollectionCmd::Open(c.id));
            } else {
                self.start_rename(c);
            }
        }
        r.context_menu(|ui| {
            if c.kind == CollectionKind::Flow && ui.button("Open on the canvas").clicked() {
                out.push(CollectionCmd::Open(c.id));
                ui.close();
            }
            if ui.button("Rename").clicked() {
                self.start_rename(c);
                ui.close();
            }
            if ui.button("Duplicate").clicked() {
                out.push(CollectionCmd::Duplicate(c.id));
                ui.close();
            }
            offline_item(ui, c.id, cx, out);
            if c.kind == CollectionKind::Smart
                && ui
                    .add_enabled(
                        !cx.search.trim().is_empty(),
                        egui::Button::new("Use the library's search"),
                    )
                    .clicked()
            {
                out.push(CollectionCmd::SetQuery(c.id, cx.search.trim().to_string()));
                ui.close();
            }
            move_menu(ui, c, cx.collections, out);
            send_to(ui, c.id, cx);
            ui.menu_button("Delete", |ui| {
                if ui.button(format!("Delete \"{}\"", c.name)).clicked() {
                    out.push(CollectionCmd::Delete(c.id));
                    ui.close();
                }
            });
        });
    }

    /// The name being edited, if it's this item's. Enter or clicking away keeps it,
    /// Escape cancels. True when it drew the box.
    fn rename_box(&mut self, ui: &mut Ui, id: CollectionId, out: &mut Vec<CollectionCmd>) -> bool {
        let Some((editing, text)) = self.renaming.as_mut() else {
            return false;
        };
        if *editing != id {
            return false;
        }
        let mut shown = egui::TextEdit::singleline(text)
            .desired_width(150.0)
            .show(ui);
        let r = shown.response.clone();
        // Just made or asked for: the focus, the name all selected to type over, and
        // in view.
        if std::mem::take(&mut self.focus) {
            r.request_focus();
            let all = egui::text_selection::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(text.chars().count()),
            );
            shown.state.cursor.set_char_range(Some(all));
            shown.state.store(ui.ctx(), r.id);
            r.scroll_to_me(None);
        }
        if r.lost_focus() {
            let name = text.trim().to_string();
            if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && !name.is_empty() {
                out.push(CollectionCmd::Rename(id, name));
            }
            self.renaming = None;
        }
        true
    }
}

/// "New playlist", "New smart playlist", "New folder" … in `parent`.
fn new_menu(
    ui: &mut Ui,
    section: Section,
    parent: Option<CollectionId>,
    cx: &TreeCtx,
    out: &mut Vec<CollectionCmd>,
) {
    for &kind in section.kinds() {
        let label = match kind {
            CollectionKind::Smart if !cx.search.trim().is_empty() => {
                "New smart playlist from the search".to_string()
            }
            k => format!("New {}", k.label()),
        };
        if ui.button(label).clicked() {
            out.push(CollectionCmd::Create {
                kind,
                parent,
                tracks: vec![],
                query: (kind == CollectionKind::Smart).then(|| cx.search.trim().to_string()),
            });
            ui.close();
        }
    }
    if ui.button("New folder").clicked() {
        out.push(CollectionCmd::CreateFolder { section, parent });
        ui.close();
    }
}

/// "Send to <stick>": the add-to-stick window opens for it (`TreeCtx::sends`).
fn send_to(ui: &mut Ui, id: CollectionId, cx: &TreeCtx) {
    if let Some((drive, kind)) = send_menu(ui, cx.sticks) {
        cx.sends.borrow_mut().push((id, drive, kind));
    }
}

/// "Move to" with every folder of its section the item can go into.
fn move_menu(ui: &mut Ui, c: &Collection, cs: &Collections, out: &mut Vec<CollectionCmd>) {
    ui.menu_button("Move to", |ui| {
        if ui
            .add_enabled(c.parent.is_some(), egui::Button::new("Top level"))
            .clicked()
        {
            out.push(CollectionCmd::Move(c.id, None));
            ui.close();
        }
        for (f, depth) in cs.folders_in_order(c.section) {
            if !cs.can_move(c.id, Some(f.id)) {
                continue;
            }
            let label = format!("{}{}", "   ".repeat(depth), f.name);
            if ui
                .add_enabled(c.parent != Some(f.id), egui::Button::new(label))
                .clicked()
            {
                out.push(CollectionCmd::Move(c.id, Some(f.id)));
                ui.close();
            }
        }
    });
}

/// Tracks have been held over row `r` (collection `id`'s) long enough to open it, if
/// it `opens`.
fn held_over(ui: &Ui, r: &egui::Response, id: CollectionId, opens: bool) -> bool {
    let over = opens
        && ui.rect_contains_pointer(r.rect)
        && matches!(
            drag::payload(ui.ctx()).as_deref(),
            Some(DragPayload::Tracks { .. })
        );
    spring(ui, ui.id().with(("tree-spring", id)), over)
}

/// Highlight while something that fits is dragged over `r`. A collection dropped
/// on a folder of its section (or the heading, `None`) moves there; tracks dropped
/// on a crate, playlist or Flow are added to it.
fn drop_target(
    ui: &Ui,
    r: &egui::Response,
    target: Option<&Collection>,
    cx: &TreeCtx,
    out: &mut Vec<CollectionCmd>,
) {
    if !ui.rect_contains_pointer(r.rect) {
        return;
    }
    let Some(p) = drag::payload(ui.ctx()) else {
        return;
    };
    let fits = match p.as_ref() {
        DragPayload::Collection(id) => {
            target.is_none_or(|t| t.id != *id)
                && cx.collections.can_move(*id, target.map(|t| t.id))
                && cx
                    .collections
                    .get(*id)
                    .is_some_and(|c| c.parent != target.map(|t| t.id))
        }
        DragPayload::Tracks { .. } => target.is_some_and(|t| t.kind.takes_tracks()),
        // The pane takes it (an import), not one collection.
        DragPayload::External { .. } => false,
    };
    if !fits {
        return;
    }
    ui.painter().rect_stroke(
        r.rect,
        3,
        Stroke::new(1.0_f32, THEME.accent),
        egui::StrokeKind::Inside,
    );
    if !ui.input(|i| i.pointer.any_released()) {
        return;
    }
    egui::DragAndDrop::clear_payload(ui.ctx());
    match p.as_ref() {
        DragPayload::Collection(id) => out.push(CollectionCmd::Move(*id, target.map(|t| t.id))),
        DragPayload::Tracks { ids, .. } => {
            if let Some(t) = target {
                out.push(CollectionCmd::AddTracks {
                    to: t.id,
                    tracks: ids.clone(),
                });
            }
        }
        DragPayload::External { .. } => {}
    }
}

/// A small painted icon per kind: a list (playlist, or a Flow in one chain), a fork
/// (a branching Flow), a box (crate) or a star-ish ring (smart playlist).
fn icon(ui: &mut Ui, c: &Collection) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
    let p = ui.painter();
    let s = Stroke::new(1.3_f32, THEME.icon);
    let (l, r, m) = (rect.left() + 1.0, rect.right() - 1.0, rect.center());
    match c.kind {
        CollectionKind::Flow if !c.linear => {
            let fork = pos2(m.x - 1.0, m.y);
            p.line_segment([pos2(l, m.y), fork], s);
            p.line_segment([fork, pos2(r, m.y - 4.0)], s);
            p.line_segment([fork, pos2(r, m.y + 4.0)], s);
        }
        CollectionKind::Flow | CollectionKind::Playlist => {
            for dy in [-3.5, 0.0, 3.5] {
                p.line_segment([pos2(l, m.y + dy), pos2(r, m.y + dy)], s);
            }
            if c.kind == CollectionKind::Playlist {
                p.circle_filled(pos2(l, m.y - 3.5), 1.3, THEME.icon);
            }
        }
        CollectionKind::Crate => {
            p.rect_stroke(rect.shrink(1.5), 1, s, egui::StrokeKind::Inside);
            p.line_segment([pos2(l + 1.0, m.y - 1.0), pos2(r - 1.0, m.y - 1.0)], s);
        }
        CollectionKind::Smart => {
            p.circle_stroke(m, 4.5, s);
            p.circle_filled(m, 1.5, THEME.icon);
        }
        CollectionKind::Folder => {}
    }
}
