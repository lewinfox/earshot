//! Pieces every track list shares: the one track menu, the title cell, the status
//! mark, and the waveform thumbnails and cover art (loaded once, used everywhere).

use std::collections::HashMap;

use earshot_engine::DeckId;
use egui::{Color32, RichText, Sense, TextureHandle, TextureId, Ui, vec2};

use crate::core::bus::deck_letter;
use crate::core::collections::{CollectionCmd, CollectionId, CollectionKind, FlowCmd, Section};
use crate::core::command::{Command, DeckCmd, PreviewCmd, ViewCmd};
use crate::core::edit::{EditCmd, Field, Value};
use crate::core::external::ExternalCmd;
use crate::core::index::LibraryCmd;
use crate::core::outside::is_outside;
use crate::core::selection::Row;
use crate::core::track::{AnalysisState, Track, TrackId};
use crate::ui::panels::CoreView;
use crate::ui::panels::deck::wave;
use crate::ui::theme::THEME;

// ---- thumbnails and art ------------------------------------------------------------

/// Waveform thumbnails and cover art, by track. One cache for every list.
#[derive(Default)]
pub struct Media {
    pub previews: HashMap<TrackId, Vec<u8>>,
    thumbs: HashMap<TrackId, TextureHandle>,
    /// `None` while it loads, or when the file has none.
    pub art: HashMap<TrackId, Option<TextureHandle>>,
}

impl Media {
    /// New thumbnail data (from the Store): the texture is made again when next drawn.
    pub fn set_preview(&mut self, id: TrackId, bytes: Vec<u8>) {
        self.thumbs.remove(&id);
        self.previews.insert(id, bytes);
    }

    /// The track's waveform thumbnail, once it has one.
    pub fn thumb(&mut self, ctx: &egui::Context, id: TrackId) -> Option<TextureId> {
        let p = self.previews.get(&id)?;
        Some(
            self.thumbs
                .entry(id)
                .or_insert_with(|| wave::thumbnail(ctx, id, p))
                .id(),
        )
    }

    /// The cover, asking for it the first time.
    pub fn art(&self, ctx: &egui::Context, id: TrackId) -> Option<TextureId> {
        match self.art.get(&id) {
            Some(Some(tex)) => Some(tex.id()),
            Some(None) => None,
            None => {
                want_art(ctx, id);
                None
            }
        }
    }
}

/// Ask for a track's cover art; the app loads it in the background.
pub fn want_art(ctx: &egui::Context, id: TrackId) {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Vec<TrackId>>(art_wanted())
            .push(id)
    });
}

/// The tracks whose art was asked for since last time.
pub fn take_wanted_art(ctx: &egui::Context) -> Vec<TrackId> {
    ctx.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Vec<TrackId>>(art_wanted())))
}

fn art_wanted() -> egui::Id {
    egui::Id::new("earshot-art-wanted")
}

// ---- cells -------------------------------------------------------------------------

/// The title (green once played this session), and the artist under it when
/// `two_lines`.
pub fn title_cell(ui: &mut Ui, t: &Track, played: bool, two_lines: bool) {
    let title = RichText::new(&t.title);
    let title = if played { title.color(THEME.ok) } else { title };
    if !two_lines {
        ui.add(egui::Label::new(title).truncate().selectable(false));
        return;
    }
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add(egui::Label::new(title).truncate().selectable(false));
        ui.add(
            egui::Label::new(RichText::new(&t.artist).size(11.0).color(THEME.muted))
                .truncate()
                .selectable(false),
        );
    });
}

/// The status column: painted shapes, since the built-in font lacks ● and friends.
pub fn status_mark(ui: &mut Ui, t: &Track, state: Option<&AnalysisState>) {
    enum Mark {
        Dot(Color32),
        Ring(Color32),
        Text(String, Color32),
        None,
    }
    let (mark, tip) = match state {
        Some(AnalysisState::Failed(e)) => (Mark::Text("!".into(), THEME.bad), e.clone()),
        Some(AnalysisState::Running { progress, stage }) => (
            Mark::Text(format!("{:.0}%", progress * 100.0), THEME.warn),
            stage.to_string(),
        ),
        Some(AnalysisState::Queued) => (Mark::Ring(THEME.warn), "Waiting to be analysed".into()),
        None if t.needs_attention == Some(true) => (
            Mark::Text("!".into(), THEME.bad),
            "Marked as needing attention: right-click, Mark track as OK".into(),
        ),
        None if t.dynamic() => (
            Mark::Text("~".into(), THEME.ok),
            "Detailed analysis (variable BPM): the grid follows the tempo".into(),
        ),
        None if t.drifts && t.needs_attention == Some(false) => (
            Mark::Dot(THEME.ok),
            "Marked as OK (the tempo seems to drift)".into(),
        ),
        None if t.drifts => (
            Mark::Text("~".into(), THEME.bad),
            "The tempo seems to drift: right-click, Detailed analysis (variable BPM), or \
             Mark track as OK"
                .into(),
        ),
        None if t.analysed() => (
            Mark::Dot(THEME.ok),
            "Detailed analysis (constant BPM), or a grid fixed by hand or imported".into(),
        ),
        None if t.quick() => (Mark::Dot(THEME.ok), "Analysed (quick grid)".into()),
        None => (Mark::None, "Not analysed".into()),
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let c = rect.center();
    match mark {
        Mark::Dot(col) => {
            ui.painter().circle_filled(c, 3.5, col);
        }
        Mark::Ring(col) => {
            ui.painter()
                .circle_stroke(c, 3.5, egui::Stroke::new(1.2_f32, col));
        }
        Mark::Text(s, col) => {
            ui.painter().text(
                c,
                egui::Align2::CENTER_CENTER,
                s,
                egui::FontId::proportional(11.0),
                col,
            );
        }
        Mark::None => {}
    }
    resp.on_hover_text(tip);
}

// ---- the track menu ------------------------------------------------------------------

/// Where the menu was opened, for the actions that depend on it.
#[derive(Clone, Copy, Default)]
pub struct MenuAt<'a> {
    /// The crate, playlist or Flow being shown, for "Remove from".
    pub viewing: Option<CollectionId>,
    /// In a playlist, the rows it acts on: "Remove from" takes out these entries, not
    /// every copy of their tracks. Empty in any other list.
    pub entries: &'a [Row],
}

/// A streaming track's menu: open it where it plays (SoundCloud's player, in the
/// browser), for one with a page to open.
fn stream_items(ui: &mut Ui, s: Option<&crate::core::external::Stream>, n: usize) {
    let Some(s) = s else { return };
    match s.web_url().filter(|_| n == 1) {
        Some(url) => {
            if ui
                .button(format!("Open in {}", s.name()))
                .on_hover_text("In the browser: earshot can't play streaming tracks")
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                ui.close();
            }
        }
        None => {
            ui.add_enabled(
                false,
                egui::Button::new(format!("{} track: earshot can't play it", s.name())),
            );
        }
    }
}

/// The one right-click menu for tracks, in every list: `sel` is what it acts on
/// (the selection, or just the row clicked outside it). Its parts, in order:
/// loading, adding to collections ([`add_to_menus`]), removing, editing the
/// metadata, then analysis. Tools (the tempo lock) go after analysis.
pub fn track_menu(ui: &mut Ui, sel: &[TrackId], v: &CoreView, at: MenuAt, out: &mut Vec<Command>) {
    let Some(&first) = sel.first() else { return };
    let n = sel.len();
    // Streaming services' tracks: nothing earshot can do with them but open one
    // where it plays.
    let stream = |id: TrackId| v.lib.get(id).and_then(|t| t.stream.as_ref());
    if sel.iter().all(|&id| stream(id).is_some()) {
        stream_items(ui, sel.iter().filter_map(|&id| stream(id)).next(), n);
        return;
    }
    if n == 1 {
        load_items(ui, first, v.decks, out);
        ui.separator();
    }
    // From a playlist to another, a track picked twice goes twice.
    let copies: Vec<TrackId> = at.entries.iter().map(|r| r.track).collect();
    add_to_menus(ui, sel, &copies, v, out);
    // Another library's tracks, not in earshot's: load, add (which imports them),
    // import, show; nothing else is about them.
    if sel.iter().any(|&id| is_outside(id)) {
        if ui
            .button(format!("{} to earshot…", count("Import", n)))
            .on_hover_text("Add to earshot's library, with their grids and cues")
            .clicked()
        {
            out.push(ExternalCmd::AskImport(sel.to_vec()).into());
            ui.close();
        }
        if n == 1
            && ui
                .button("Show in file manager")
                .on_hover_text(v.lib.get(first).map_or("", |t| t.path.as_str()))
                .clicked()
        {
            out.push(LibraryCmd::Reveal(first).into());
            ui.close();
        }
        return;
    }
    bucket_items(ui, sel, v, out);
    if let Some(c) = at.viewing.and_then(|id| v.collections.get(id))
        && c.kind.takes_tracks()
        && v.open_flow != Some(c.id)
        && ui
            .button(format!(
                "{} from \"{}\"",
                count("Remove", n.max(at.entries.len())),
                c.name
            ))
            .clicked()
    {
        let entries: Vec<usize> = at.entries.iter().filter_map(|r| r.at).collect();
        let cmd = if entries.is_empty() {
            CollectionCmd::RemoveTracks {
                from: c.id,
                tracks: sel.to_vec(),
            }
        } else {
            CollectionCmd::RemoveEntries {
                playlist: c.id,
                at: entries,
            }
        };
        out.push(cmd.into());
        ui.close();
    }
    let edit = crate::ui::panels::status::edit_metadata_label(n);
    let blocked = crate::ui::panels::status::edit_blocked(v.lib, sel);
    if crate::ui::widgets::menu_item(ui, edit, blocked.as_deref()) {
        out.push(EditCmd::Editor(sel.to_vec()).into());
        ui.close();
    }
    if n == 1
        && ui
            .button("Show in file manager")
            .on_hover_text(v.lib.get(first).map_or("", |t| t.path.as_str()))
            .clicked()
    {
        out.push(LibraryCmd::Reveal(first).into());
        ui.close();
    }
    if ui
        .button(format!("{} from the library", count("Remove", n)))
        .on_hover_text(
            "A rescan doesn't add it back, and Undo puts it back. Asks first, and \
             whether to delete the files too.",
        )
        .clicked()
    {
        out.push(LibraryCmd::AskRemove(sel.to_vec()).into());
        ui.close();
    }
    ui.separator();
    analyse_items(ui, sel, v, out);
    attention_items(ui, sel, v, out);
    if let [first] = *sel
        && ui
            .button("Normalise tempo")
            .on_hover_text("Open it in Prepare's Tempo lock tab, to straighten its tempo")
            .clicked()
    {
        out.push(ViewCmd::NormaliseTempo(first).into());
        ui.close();
    }
}

/// "Mark track as OK" for tracks that need attention (a DJ set whose tempo drifts,
/// say), and "Mark track as needs attention" for any that don't. One undo step each.
fn attention_items(ui: &mut Ui, sel: &[TrackId], v: &CoreView, out: &mut Vec<Command>) {
    let (mut flagged, mut fine) = (vec![], vec![]);
    for t in sel.iter().filter_map(|&i| v.lib.get(i)) {
        if t.needs_attention() {
            flagged.push(t.id);
        } else {
            fine.push(t.id);
        }
    }
    let mut item = |ui: &mut Ui, tracks: Vec<TrackId>, flag: bool, tip: &str| {
        if tracks.is_empty() {
            return;
        }
        let state = if flag { "needs attention" } else { "OK" };
        let label = match tracks.len() {
            1 if sel.len() == 1 => format!("Mark track as {state}"),
            1 => format!("Mark 1 track as {state}"),
            n => format!("Mark {n} tracks as {state}"),
        };
        if ui.button(label).on_hover_text(tip).clicked() {
            out.push(
                EditCmd::Set {
                    tracks,
                    values: vec![(Field::Attention, Some(Value::Flag(flag)))],
                }
                .into(),
            );
            ui.close();
        }
    };
    item(
        ui,
        flagged,
        false,
        "Stop flagging it, e.g. a DJ set whose tempo drifts. Analysing again keeps this.",
    );
    item(
        ui,
        fine,
        true,
        "Flag it to come back to (status:attention finds it)",
    );
}

/// "Add" or "Add 3".
fn count(verb: &str, n: usize) -> String {
    if n == 1 {
        verb.to_string()
    } else {
        format!("{verb} {n}")
    }
}

/// Load onto a deck or Prepare's player, or preview in the headphones.
/// `decks`: how many decks Perform shows.
fn load_items(ui: &mut Ui, id: TrackId, decks: usize, out: &mut Vec<Command>) {
    for deck in DeckId::first(decks) {
        let label = format!("Load to deck {}", deck_letter(deck));
        if ui.button(label).clicked() {
            out.push(Command::Deck(deck, DeckCmd::Load(id)));
            ui.close();
        }
    }
    if ui.button("Preview in headphones").clicked() {
        out.push(Command::Preview(PreviewCmd::Toggle(id)));
        ui.close();
    }
}

/// For tracks that are in a bucket: download them now, or remove their downloads.
fn bucket_items(ui: &mut Ui, sel: &[TrackId], v: &CoreView, out: &mut Vec<Command>) {
    use crate::core::bucket::BucketCmd;
    use earshot_engine::media::Location;
    let urls: Vec<(TrackId, Location)> = sel
        .iter()
        .filter_map(|&id| Some((id, v.lib.get(id)?.path.clone())))
        .filter(|(_, p)| crate::core::bucket::in_bucket(p))
        .map(|(id, p)| (id, Location::Url(p)))
        .collect();
    if urls.is_empty() {
        return;
    }
    let (here, away): (Vec<_>, Vec<_>) = urls.iter().partition(|(_, at)| at.here().is_some());
    let ids = |of: &[&(TrackId, Location)]| of.iter().map(|t| t.0).collect::<Vec<_>>();
    if !away.is_empty()
        && ui
            .button(count("Download", away.len()))
            .on_hover_text("From its bucket, to play or analyse without waiting")
            .clicked()
    {
        out.push(BucketCmd::Download(ids(&away)).into());
        ui.close();
    }
    if !here.is_empty()
        && ui
            .button(format!("Remove {}", downloads(here.len())))
            .on_hover_text("The track stays in the library, and in its bucket")
            .clicked()
    {
        out.push(BucketCmd::RemoveDownloads(ids(&here)).into());
        ui.close();
    }
    ui.separator();
}

/// "the download", "3 downloads".
fn downloads(n: usize) -> String {
    match n {
        1 => "the download".into(),
        n => format!("{n} downloads"),
    }
}

/// "Add to Playlist ▸", "Add to Crate ▸", "Add to Flow ▸": each lists that tree, its
/// folders as submenus, with "New …" at the top. Added to a Flow, tracks are new
/// cards not linked to any other. `copies`: what a playlist gets instead of `sel`
/// (a track more than once), if it isn't empty.
pub fn add_to_menus(
    ui: &mut Ui,
    sel: &[TrackId],
    copies: &[TrackId],
    v: &CoreView,
    out: &mut Vec<Command>,
) {
    let copies = if copies.is_empty() { sel } else { copies };
    add_to_menu(ui, CollectionKind::Playlist, copies, v, out);
    for kind in [CollectionKind::Crate, CollectionKind::Flow] {
        add_to_menu(ui, kind, sel, v, out);
    }
}

/// One of the "Add to …" menus: "Add to Playlist ▸" for `CollectionKind::Playlist`.
pub fn add_to_menu(
    ui: &mut Ui,
    kind: CollectionKind,
    sel: &[TrackId],
    v: &CoreView,
    out: &mut Vec<Command>,
) {
    let section = match kind {
        CollectionKind::Crate => Section::Crates,
        CollectionKind::Flow => Section::Flows,
        _ => Section::Playlists,
    };
    let title = format!(
        "{} to {}",
        count("Add", sel.len()),
        title_case(kind.label())
    );
    ui.menu_button(title, |ui| {
        if ui.button(format!("New {}", kind.label())).clicked() {
            out.push(
                CollectionCmd::Create {
                    kind,
                    parent: None,
                    tracks: sel.to_vec(),
                    query: None,
                }
                .into(),
            );
            ui.close();
        }
        if kind == CollectionKind::Flow && ui.button("The canvas").clicked() {
            // Whatever is on the canvas, opening it (a new Flow if it's empty).
            out.push(FlowCmd::AddTracks(sel.to_vec()).into());
            ui.close();
        }
        let any = v
            .collections
            .children_in(section, None)
            .iter()
            .any(|c| c.kind == kind || c.kind == CollectionKind::Folder);
        if any {
            ui.separator();
        }
        add_to_tree(ui, section, kind, None, sel, v, out);
    });
}

/// One folder's level of an "Add to" menu: subfolders as submenus, then `kind`'s
/// collections.
fn add_to_tree(
    ui: &mut Ui,
    section: Section,
    kind: CollectionKind,
    folder: Option<CollectionId>,
    sel: &[TrackId],
    v: &CoreView,
    out: &mut Vec<Command>,
) {
    // A long list scrolls, rather than running off the screen.
    let most = (ui.ctx().content_rect().height() * 0.6).max(120.0);
    egui::ScrollArea::vertical()
        .id_salt(("add-to", section, folder))
        .max_height(most)
        .show(ui, |ui| {
            add_to_items(ui, section, kind, folder, sel, v, out)
        });
}

/// The items of one level of an "Add to" menu ([`add_to_tree`]).
fn add_to_items(
    ui: &mut Ui,
    section: Section,
    kind: CollectionKind,
    folder: Option<CollectionId>,
    sel: &[TrackId],
    v: &CoreView,
    out: &mut Vec<Command>,
) {
    for c in v.collections.children_in(section, folder) {
        if c.kind == CollectionKind::Folder {
            ui.menu_button(&c.name, |ui| {
                add_to_tree(ui, section, kind, Some(c.id), sel, v, out);
                if !v
                    .collections
                    .children_in(section, Some(c.id))
                    .iter()
                    .any(|i| i.kind == kind || i.kind == CollectionKind::Folder)
                {
                    ui.label(RichText::new("(empty)").color(THEME.muted));
                }
            });
        } else if c.kind == kind {
            let label = if v.open_flow == Some(c.id) {
                format!("{}  (open)", c.name)
            } else {
                c.name.clone()
            };
            if ui.button(label).clicked() {
                // The app adds to the open Flow on its canvas, so it isn't overwritten.
                out.push(
                    CollectionCmd::AddTracks {
                        to: c.id,
                        tracks: sel.to_vec(),
                    }
                    .into(),
                );
                ui.close();
            }
        }
    }
}

/// "playlist" → "Playlist".
fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The detailed analysis with one steady tempo, in a track menu.
pub const DETAILED_CONSTANT: &str = "Detailed analysis (constant BPM)";
/// The detailed analysis that follows the tempo, in a track menu.
pub const DETAILED_VARIABLE: &str = "Detailed analysis (variable BPM)";

/// Analyse (the quick analysis; again, if the track has a grid), and the detailed
/// analysis with a constant or a variable BPM; for several, the unanalysed ones too.
fn analyse_items(ui: &mut Ui, sel: &[TrackId], v: &CoreView, out: &mut Vec<Command>) {
    enum How {
        Quick,
        Constant,
        Variable,
    }
    let n = sel.len();
    let mut push = |ui: &mut Ui, tracks: Vec<TrackId>, how: How| {
        out.push(match how {
            How::Quick => LibraryCmd::QuickAnalyse(tracks).into(),
            How::Constant | How::Variable => LibraryCmd::Analyse {
                tracks,
                dynamic: matches!(how, How::Variable),
                asked: true,
            }
            .into(),
        });
        ui.close();
    };
    if let [first] = *sel {
        let t = v.lib.get(first);
        let label = if t.is_some_and(|t| t.has_grid()) {
            "Analyse again"
        } else {
            "Analyse"
        };
        if ui.button(label).clicked() {
            push(ui, vec![first], How::Quick);
        }
        if ui.button(DETAILED_CONSTANT).clicked() {
            push(ui, vec![first], How::Constant);
        }
        let hint = if t.is_some_and(|t| t.drifts) {
            "  (suggested)"
        } else {
            ""
        };
        if ui.button(format!("{DETAILED_VARIABLE}{hint}")).clicked() {
            push(ui, vec![first], How::Variable);
        }
        return;
    }
    let fresh: Vec<TrackId> = sel
        .iter()
        .copied()
        .filter(|i| v.lib.get(*i).is_some_and(|t| !t.has_grid()))
        .collect();
    if ui.button(format!("Analyse {n} tracks")).clicked() {
        push(ui, sel.to_vec(), How::Quick);
    }
    if ui
        .add_enabled(
            !fresh.is_empty(),
            egui::Button::new(format!("Analyse {} unanalysed", fresh.len())),
        )
        .clicked()
    {
        push(ui, fresh, How::Quick);
    }
    if ui
        .button(format!("{DETAILED_CONSTANT}: {n} tracks"))
        .clicked()
    {
        push(ui, sel.to_vec(), How::Constant);
    }
    if ui
        .button(format!("{DETAILED_VARIABLE}: {n} tracks"))
        .clicked()
    {
        push(ui, sel.to_vec(), How::Variable);
    }
}
