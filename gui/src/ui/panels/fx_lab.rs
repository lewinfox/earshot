//! FX Lab: build effects, hear them on the music as they change, and save them.
//!
//! The lab edits a draft of one effect: its name and notes, the mix stage (how the
//! effect and the original are put together, and how loud), its chain of blocks and
//! their parameters, and what the LEVEL/DEPTH knob does (its maps). Every control
//! says what it does on hover, and the guide at the side explains the ideas.
//!
//! The draft plays on effect unit 1 as it's edited, so with a track playing and the
//! unit on (the top bar, or the lab's own strip) each change is heard at once: a
//! value moved goes to the running effect as it is ([`FxCmd::Param`]); a change to
//! the chain rebuilds it, keeping its sound ringing where the chain is the same.
//!
//! Saving writes the effect as JSON to the config folder's `effects/`
//! ([`crate::core::effects`]): a factory effect saved is kept as the user's edit of
//! it, and can be put back as shipped.

use earshot_engine::{
    BeatRange, BlockKind, BlockSpec, EngineSnapshot, FxCmd, KnobMap, MIX_BLOCK, MIX_PARAMS,
    ParamDef, Patch, Place, Set, Shape, Unit, beats_text, factory, step_beats,
};
use egui::{Color32, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::Cx;
use crate::core::command::Command;
use crate::core::effects::{Effects, EffectsCmd};
use crate::ui::theme::THEME;

/// The unit the lab plays its draft on.
const UNIT: usize = 0;
/// The key the engine knows a draft not yet saved by.
const DRAFT_KEY: &str = "lab/draft";
/// A parameter's slider.
const SLIDER_W: f32 = 170.0;
/// The knob graph's height.
const GRAPH_H: f32 = 130.0;

/// The colours the knob maps are drawn in, in turn.
const MAP_COLOURS: [Color32; 6] = [
    Color32::from_rgb(0x4f, 0xb3, 0xff),
    Color32::from_rgb(0xff, 0x9f, 0x43),
    Color32::from_rgb(0x7b, 0xd8, 0x8f),
    Color32::from_rgb(0xe8, 0x6a, 0xd2),
    Color32::from_rgb(0xf5, 0xd9, 0x4c),
    Color32::from_rgb(0xff, 0x6b, 0x6b),
];

/// What the knob does, set up in one go (the guide's "Knob roles").
#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    /// The effect added over the full original: the knob is how much (Echo, Reverb).
    Wet,
    /// A crossfade: the original down as the effect comes up.
    Balance,
    /// The effect alone, at full: the knob moves the effect's own settings (Filter,
    /// Trans).
    Depth,
    /// The whole up past the original, at the top of the knob.
    Boost,
}

impl Role {
    const ALL: [Role; 4] = [Role::Wet, Role::Balance, Role::Depth, Role::Boost];

    fn name(self) -> &'static str {
        match self {
            Role::Wet => "Wet level",
            Role::Balance => "Dry/wet balance",
            Role::Depth => "Depth",
            Role::Boost => "+ Boost",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Role::Wet => {
                "The original stays at full; the knob brings the effect in over it, from \
                 nothing to full. Fully left is the original. Pioneer's Echo, Reverb and \
                 most delays work like this. (Replaces the knob's maps onto the mix stage.)"
            }
            Role::Balance => {
                "A crossfade: as the knob turns the original goes down and the effect \
                 comes up, with only the effect at the top. Like a dry/wet knob on a \
                 pedal. Equal power, so it's as loud in the middle as at the ends (for \
                 a filtered copy of the same sound, set both curves to Linear). \
                 (Replaces the knob's maps onto the mix stage.)"
            }
            Role::Depth => {
                "Only the effect is heard, at full, and the knob moves the effect's own \
                 settings: add maps onto the blocks' parameters (a filter's cutoff, a \
                 gate's depth). Pioneer's Filter, Trans and Pitch work like this. \
                 (Replaces the knob's maps onto the mix stage.)"
            }
            Role::Boost => {
                "Adds a map onto the output: over the top fifth of the knob the whole \
                 comes up to +6 dB over the original, as some of rekordbox's effects do. \
                 Mind the limiter."
            }
        }
    }
}

/// The lab's tabs: the editor, or the library (to load songs to try effects on).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabTab {
    #[default]
    Lab,
    Library,
}

/// The lab's state: the draft, what's picked, and what the engine was last sent.
#[derive(Default)]
pub struct FxLabUi {
    /// The tab showing.
    pub tab: LabTab,
    /// The saved effect being edited (`None`: a new one, not saved yet).
    key: Option<String>,
    /// The effect as edited.
    draft: Option<Patch>,
    /// The draft as last saved or loaded, to tell whether it's changed.
    clean: Option<Patch>,
    /// An effect picked in the list while the draft had changes: waiting for
    /// Discard.
    switching: Option<String>,
    /// The program the unit was running last frame (to follow a pick in the top
    /// bar).
    followed: Option<u32>,
    /// What the engine is running: as last built, and with the values sent since.
    built: Option<Patch>,
    live: Option<Patch>,
    /// The last thing that happened (and whether it went wrong).
    message: Option<(String, bool)>,
    /// The list's search.
    search: String,
    /// The kind the Add block button adds.
    add_kind: Option<BlockKind>,
    /// A block id being typed, by block.
    renaming: Option<(usize, String)>,
    /// The JSON being edited by hand, if that's open.
    json: Option<String>,
    json_error: Option<String>,
}

impl FxLabUi {
    // ---- told by the app --------------------------------------------------------------

    /// Saved as `key`.
    pub fn saved(&mut self, key: String, effects: &Effects) {
        let name = effects
            .get(&key)
            .map_or(key.clone(), |e| e.patch.name.clone());
        self.message = Some((format!("Saved \"{name}\""), false));
        self.key = Some(key);
        self.clean = self.draft.clone();
        // Now known by its own number: run it so.
        self.built = None;
    }

    /// Effect `key` deleted (or put back as shipped).
    pub fn deleted(&mut self, key: &str, effects: &Effects) {
        if let Some(e) = effects.get(key) {
            self.message = Some((format!("\"{}\" is back as shipped", e.patch.name), false));
            self.open(e.key.clone(), e.patch.clone());
        } else {
            self.message = Some(("Deleted".into(), false));
            let first = &effects.list()[0];
            self.open(first.key.clone(), first.patch.clone());
        }
    }

    /// The effect as edited.
    #[cfg(test)]
    pub fn draft(&self) -> Option<&Patch> {
        self.draft.as_ref()
    }

    pub fn failed(&mut self, e: String) {
        self.message = Some((e, true));
    }

    // ---- the draft --------------------------------------------------------------------

    fn open(&mut self, key: String, patch: Patch) {
        self.key = Some(key);
        self.clean = Some(patch.clone());
        self.draft = Some(patch);
        self.switching = None;
        self.renaming = None;
        self.json = None;
        self.json_error = None;
    }

    fn open_new(&mut self, patch: Patch) {
        self.key = None;
        self.clean = None;
        self.draft = Some(patch);
        self.switching = None;
        self.renaming = None;
        self.json = None;
    }

    fn changed(&self) -> bool {
        self.draft != self.clean
    }

    /// The number the engine knows the draft by.
    fn program_id(&self) -> u32 {
        factory::program_id(self.key.as_deref().unwrap_or(DRAFT_KEY))
    }

    /// Pick effect `key` from the list: opened at once, unless the draft has changes
    /// (then it waits for Discard).
    fn pick(&mut self, key: &str, effects: &Effects) {
        if self.key.as_deref() == Some(key) && self.draft.is_some() {
            return;
        }
        if self.changed() && self.draft.is_some() {
            self.switching = Some(key.to_string());
        } else if let Some(e) = effects.get(key) {
            self.open(e.key.clone(), e.patch.clone());
        }
    }

    /// Before drawing: open something if nothing is, follow the unit if another
    /// effect was picked for it elsewhere (and nothing's changed here).
    fn prepare(&mut self, snap: Option<&EngineSnapshot>, effects: &Effects) {
        let running = snap.map(|s| s.mixer.fx[UNIT].program);
        if self.draft.is_none() {
            let e = running
                .and_then(|p| effects.by_program(p))
                .unwrap_or(&effects.list()[0]);
            self.open(e.key.clone(), e.patch.clone());
        } else if let Some(p) = running
            && self.followed.is_some_and(|f| f != p)
            && p != self.program_id()
            && !self.changed()
            && let Some(e) = effects.by_program(p)
        {
            self.open(e.key.clone(), e.patch.clone());
            // It's already running: no need to build it again.
            self.built = self.draft.clone();
            self.live = self.draft.clone();
        }
        self.followed = running;
    }

    /// Send the engine what's changed: values as they are, a new chain built. While
    /// something is being dragged only values go; once it's let go the whole is
    /// built again (so it's what a restart of the audio would bring back).
    fn sync(&mut self, dragging: bool, out: &mut Vec<Command>) {
        let Some(draft) = &self.draft else { return };
        if draft.check().is_err() {
            return;
        }
        let id = self.program_id();
        if !self.built.as_ref().is_some_and(|b| same_chain(b, draft)) {
            out.push(Command::FxPatch(UNIT, id, Box::new(draft.clone())));
            self.built = Some(draft.clone());
            self.live = Some(draft.clone());
            return;
        }
        let live = self.live.as_ref().unwrap_or(draft);
        if live != draft {
            out.extend(value_changes(live, draft));
            self.live = Some(draft.clone());
        }
        if !dragging && self.built.as_ref() != Some(draft) {
            out.push(Command::FxPatch(UNIT, id, Box::new(draft.clone())));
            self.built = Some(draft.clone());
        }
    }

    /// The program changed under us (another effect picked for the unit): what the
    /// lab built is no longer what's running.
    fn check_running(&mut self, snap: Option<&EngineSnapshot>) {
        if let Some(s) = snap
            && self.built.is_some()
            && s.mixer.fx[UNIT].program != self.program_id()
        {
            self.built = None;
            self.live = None;
        }
    }

    // ---- drawing ----------------------------------------------------------------------

    /// The bar over the lab: what's being edited, and Save and its friends.
    pub fn bar(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let effects = cx.effects;
        self.prepare(cx.engine.snap.as_ref(), effects);
        let Some(draft) = self.draft.clone() else {
            return;
        };
        let draft = &draft;
        ui.horizontal(|ui| {
            let factory = self
                .key
                .as_deref()
                .is_some_and(|k| k.starts_with("factory/"));
            let edited = self
                .key
                .as_deref()
                .and_then(|k| effects.get(k))
                .is_some_and(|e| e.edited);
            let mut title = draft.name.clone();
            if self.key.is_none() {
                title.push_str(" (new)");
            } else if factory {
                title.push_str(if edited {
                    " (factory, edited)"
                } else {
                    " (factory)"
                });
            }
            if self.changed() {
                title.push_str(" •");
            }
            ui.label(RichText::new(title).strong())
                .on_hover_text(match &self.key {
                    Some(k) => format!("Effect {k}. • means changed since it was saved."),
                    None => "Not saved yet.".into(),
                });
            ui.separator();
            let valid = draft.check();
            let save = ui
                .add_enabled(self.changed() && valid.is_ok(), egui::Button::new("Save"))
                .on_hover_text(if factory {
                    "Save over this factory effect: kept as your edit of it (Restore puts \
                     it back as shipped)"
                } else {
                    "Save the effect (as JSON in the effects folder)"
                })
                .on_disabled_hover_text(match &valid {
                    Err(e) => format!("Can't save: {e}"),
                    Ok(()) => "Nothing's changed".into(),
                });
            if save.clicked() {
                cx.send(Command::Effects(EffectsCmd::Save {
                    key: self.key.clone(),
                    patch: Box::new(draft.clone()),
                }));
            }
            let save_new = ui
                .add_enabled(valid.is_ok(), egui::Button::new("Save as new…"))
                .on_hover_text("Save it as a new effect of your own, leaving this one as it is");
            if save_new.clicked()
                && let Some(d) = &mut self.draft
            {
                if effects.list().iter().any(|e| e.patch.name == d.name) {
                    d.name = effects.free_name(&d.name);
                }
                if d.group.is_empty() || ["Beat FX", "Color FX"].contains(&d.group.as_str()) {
                    d.group = "My effects".into();
                }
                cx.send(Command::Effects(EffectsCmd::Save {
                    key: None,
                    patch: Box::new(d.clone()),
                }));
            }
            if ui
                .add_enabled(
                    self.changed() && self.clean.is_some(),
                    egui::Button::new("Revert"),
                )
                .on_hover_text("Undo every change since it was saved")
                .clicked()
            {
                self.draft = self.clean.clone();
            }
            ui.separator();
            if ui
                .button("New")
                .on_hover_text("Start a new effect: the sound passes through, nothing in the chain")
                .clicked()
            {
                let mut p = Patch::new(effects.free_name("New effect"));
                p.group = "My effects".into();
                p.mix.insert("dry".into(), 1.0);
                p.knob.push(KnobMap::new("mix.wet", 0.0, 1.0));
                p.knob_info = "Effect level".into();
                self.open_new(p);
            }
            if ui
                .button("Duplicate")
                .on_hover_text("A copy of this effect to change, not yet saved")
                .clicked()
                && let Some(d) = &self.draft
            {
                let mut p = d.clone();
                p.name = effects.free_name(&format!("{} copy", d.name));
                if p.group.is_empty() || ["Beat FX", "Color FX"].contains(&p.group.as_str()) {
                    p.group = "My effects".into();
                }
                self.open_new(p);
            }
            if let Some(key) = self.key.clone() {
                if factory {
                    if ui
                        .add_enabled(edited, egui::Button::new("Restore"))
                        .on_hover_text(
                            "Put this factory effect back as shipped (deletes your edit)",
                        )
                        .on_disabled_hover_text("It's as shipped")
                        .clicked()
                    {
                        cx.send(Command::Effects(EffectsCmd::Delete(key)));
                    }
                } else if ui
                    .button("Delete")
                    .on_hover_text("Delete this effect's file")
                    .clicked()
                {
                    cx.send(Command::Effects(EffectsCmd::Delete(key)));
                }
            }
            if ui
                .button("Reload")
                .on_hover_text(match effects.dir() {
                    Some(d) => format!(
                        "Read the effects folder again, after editing a file by hand: {}",
                        d.display()
                    ),
                    None => "Read the effects folder again".into(),
                })
                .clicked()
            {
                cx.send(Command::Effects(EffectsCmd::Reload));
            }
            if let Some(key) = self.switching.clone() {
                ui.separator();
                ui.colored_label(THEME.warn, "Unsaved changes:");
                if ui.button("Discard").clicked()
                    && let Some(e) = effects.get(&key)
                {
                    self.open(e.key.clone(), e.patch.clone());
                }
                if ui.button("Keep editing").clicked() {
                    self.switching = None;
                }
            } else if let Some((m, bad)) = &self.message {
                ui.separator();
                let colour = if *bad { THEME.warn } else { THEME.muted };
                ui.colored_label(colour, m);
            }
            if let Err(e) = valid {
                ui.separator();
                ui.colored_label(THEME.warn, e);
            }
        });
    }

    /// The effect list, grouped.
    pub fn list(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let effects = cx.effects;
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text("Search effects")
                .desired_width(f32::INFINITY),
        );
        let running = cx.engine.snap.as_ref().map(|s| s.mixer.fx[UNIT].program);
        let search = self.search.to_lowercase();
        let mut groups: Vec<&str> = vec![];
        for e in effects.list() {
            let g = group_of(&e.patch);
            if !groups.contains(&g) {
                groups.push(g);
            }
        }
        let mut picked = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for g in groups {
                    let shown: Vec<_> = effects
                        .list()
                        .iter()
                        .filter(|e| group_of(&e.patch) == g)
                        .filter(|e| {
                            search.is_empty()
                                || e.patch.name.to_lowercase().contains(&search)
                                || e.patch.info.to_lowercase().contains(&search)
                        })
                        .collect();
                    if shown.is_empty() {
                        continue;
                    }
                    ui.add_space(4.0);
                    ui.label(RichText::new(g).small().color(THEME.muted));
                    for e in shown {
                        let mut text = RichText::new(&e.patch.name);
                        if e.edited {
                            text = RichText::new(format!("{} (edited)", e.patch.name));
                        }
                        if running == Some(e.program_id()) {
                            text = text.color(THEME.accent);
                        }
                        let selected = self.key.as_deref() == Some(e.key.as_str());
                        let r = ui.selectable_label(selected, text);
                        let r = if e.patch.info.is_empty() {
                            r
                        } else {
                            r.on_hover_text(&e.patch.info)
                        };
                        if r.clicked() {
                            picked = Some(e.key.clone());
                        }
                    }
                }
                if !effects.errors.is_empty() {
                    ui.add_space(8.0);
                    ui.colored_label(THEME.warn, "Couldn't read:");
                    for e in &effects.errors {
                        ui.label(RichText::new(e).small().color(THEME.warn));
                    }
                }
            });
        if let Some(k) = picked {
            self.pick(&k, effects);
        }
    }

    /// The editor: notes, the unit's strip, the mix stage and the chain of blocks.
    pub fn editor(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let snap = cx.engine.snap;
        self.check_running(snap.as_ref());
        let knob = snap.as_ref().map_or(0.5, |s| s.mixer.fx[UNIT].level);
        egui::ScrollArea::vertical()
            .id_salt("fx-lab-editor")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = SLIDER_W;
                self.strip(ui, snap.as_ref(), cx);
                ui.add_space(6.0);
                let Some(draft) = &mut self.draft else { return };
                section(ui, "Effect", |ui| about(ui, draft));
                section(ui, "Mix stage", |ui| {
                    ui.label(
                        RichText::new(
                            "How the effect's sound (wet) and the original (dry) are put \
                             together while it's on, and how loud the whole is.",
                        )
                        .small()
                        .color(THEME.muted),
                    );
                    mix_stage(ui, draft, knob);
                });
                section(ui, "Blocks", |ui| {
                    ui.label(
                        RichText::new(
                            "The chain the sound goes through, top to bottom, to make the \
                             wet. Each block's output feeds the next.",
                        )
                        .small()
                        .color(THEME.muted),
                    );
                    blocks(ui, draft, knob, &mut self.renaming, &mut self.add_kind);
                });
            });
        let dragging = ui.ctx().dragged_id().is_some() || ui.input(|i| i.pointer.any_down());
        self.sync(dragging, cx.out);
    }

    /// The knob's maps, their graph, the JSON and the guide.
    pub fn side(&mut self, ui: &mut Ui, cx: &mut Cx) {
        let knob = cx
            .engine
            .snap
            .as_ref()
            .map_or(0.5, |s| s.mixer.fx[UNIT].level);
        egui::ScrollArea::vertical()
            .id_salt("fx-lab-side")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.spacing_mut().slider_width = 120.0;
                if let Some(draft) = &mut self.draft {
                    section(ui, "LEVEL/DEPTH knob", |ui| knob_maps(ui, draft, knob, cx));
                }
                section(ui, "JSON", |ui| self.json_ui(ui));
                section(ui, "Guide", guide);
            });
    }

    /// The unit's controls, so the draft can be tried without the top bar.
    fn strip(&mut self, ui: &mut Ui, snap: Option<&EngineSnapshot>, cx: &mut Cx) {
        let Some(s) = snap else {
            ui.colored_label(THEME.warn, "No audio: start it to hear the effect.");
            return;
        };
        let state = s.mixer.fx[UNIT];
        let busy = s.mixer.fx_busy[UNIT];
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut on = state.enabled;
                let label = if on { "ON" } else { "OFF" };
                if ui
                    .toggle_value(&mut on, label)
                    .on_hover_text("Turn effect unit 1 on or off (as the top bar's ON button)")
                    .changed()
                {
                    cx.send(Command::Fx(UNIT, FxCmd::Enabled(Set::from_bool(on))));
                }
                let mut cue = state.cue;
                if ui
                    .toggle_value(&mut cue, "Headphones")
                    .on_hover_text(
                        "FX CUE: hear the effect in the headphones. With the unit off, \
                         only the headphones hear it and the mix stays as it is",
                    )
                    .changed()
                {
                    cx.send(Command::Fx(UNIT, FxCmd::Cue(Set::from_bool(cue))));
                }
                let mut level = state.level;
                if ui
                    .add(egui::Slider::new(&mut level, 0.0..=1.0).text("Knob"))
                    .on_hover_text(
                        "The LEVEL/DEPTH knob, as the top bar's: the maps at the side say \
                         what it does here",
                    )
                    .changed()
                {
                    cx.send(Command::Fx(UNIT, FxCmd::Level(level)));
                }
                ui.label("Length");
                if ui
                    .small_button("◀")
                    .on_hover_text("Halve the length")
                    .clicked()
                {
                    cx.send(Command::Fx(UNIT, FxCmd::BeatsStep(-1)));
                }
                ui.label(beats_text(state.beats));
                if ui
                    .small_button("▶")
                    .on_hover_text("Double the length")
                    .clicked()
                {
                    cx.send(Command::Fx(UNIT, FxCmd::BeatsStep(1)));
                }
                ui.label(RichText::new(target_text(state.target)).color(THEME.muted))
                    .on_hover_text("What the unit's on: change it in the top bar");
                if busy && !state.enabled {
                    ui.label(RichText::new("ringing out").small().color(THEME.muted));
                }
            });
            ui.label(
                RichText::new(
                    "Effect unit 1 plays the draft as you edit it: load a song (the Library \
                     tab), play it, and turn the unit on (the mix hears it) or \
                     Headphones (only the headphones do, until it's on). Every change is \
                     heard at once.",
                )
                .small()
                .color(THEME.muted),
            );
        });
    }

    fn json_ui(&mut self, ui: &mut Ui) {
        let Some(draft) = &mut self.draft else { return };
        match &mut self.json {
            None => {
                ui.horizontal(|ui| {
                    if ui
                        .button("Edit as JSON")
                        .on_hover_text("The effect as it's saved: edit it by hand and apply")
                        .clicked()
                    {
                        self.json = Some(draft.to_json());
                        self.json_error = None;
                    }
                    if ui
                        .button("Copy JSON")
                        .on_hover_text("Copy the effect, to share it")
                        .clicked()
                    {
                        ui.ctx().copy_text(draft.to_json());
                    }
                });
            }
            Some(text) => {
                ui.add(
                    egui::TextEdit::multiline(text)
                        .code_editor()
                        .desired_rows(16)
                        .desired_width(f32::INFINITY),
                );
                let mut close = false;
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        match Patch::from_json(text) {
                            Ok(p) => {
                                *draft = p;
                                close = true;
                            }
                            Err(e) => self.json_error = Some(e),
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
                if let Some(e) = &self.json_error {
                    ui.colored_label(THEME.warn, e);
                }
                if close {
                    self.json = None;
                    self.json_error = None;
                }
            }
        }
    }
}

// ---- pieces -----------------------------------------------------------------------------

fn group_of(p: &Patch) -> &str {
    if p.group.is_empty() {
        "Other"
    } else {
        &p.group
    }
}

fn target_text(t: earshot_engine::FxTarget) -> String {
    match t {
        earshot_engine::FxTarget::Master => "on the master".into(),
        earshot_engine::FxTarget::Deck(d) => format!("on deck {}", d.index() + 1),
    }
}

/// A titled, framed section.
fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).strong())
        .default_open(true)
        .show(ui, add);
}

/// A line of guidance under a control.
fn note(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(THEME.muted));
}

/// Whether `a` and `b` are the same chain (blocks, maps, lengths): only values
/// differ, which can go to the running effect as they are.
fn same_chain(a: &Patch, b: &Patch) -> bool {
    a.blocks.len() == b.blocks.len()
        && a.blocks
            .iter()
            .zip(&b.blocks)
            .all(|(x, y)| x.kind == y.kind && x.id == y.id)
        && a.knob == b.knob
        && a.beats == b.beats
}

/// The commands that take the running effect from `from`'s values to `to`'s (the
/// same chain).
fn value_changes(from: &Patch, to: &Patch) -> Vec<Command> {
    let mut out = vec![];
    let set = |block: u8, param: usize, value: f64| {
        Command::Fx(
            UNIT,
            FxCmd::Param {
                block,
                param: param as u8,
                value,
            },
        )
    };
    for (i, (a, b)) in from.mix_values().iter().zip(to.mix_values()).enumerate() {
        if *a != b {
            out.push(set(MIX_BLOCK, i, b));
        }
    }
    for (bi, (x, y)) in from.blocks.iter().zip(&to.blocks).enumerate() {
        for (i, (a, b)) in x.values().iter().zip(y.values()).enumerate() {
            if *a != b {
                out.push(set(bi as u8, i, b));
            }
        }
        if x.bypass != y.bypass {
            out.push(Command::Fx(
                UNIT,
                FxCmd::Bypass {
                    block: bi as u8,
                    bypass: y.bypass,
                },
            ));
        }
    }
    out
}

/// Name, notes, group and lengths.
fn about(ui: &mut Ui, p: &mut Patch) {
    egui::Grid::new("fx-lab-about")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Name")
                .on_hover_text("What it's called in the effect lists");
            ui.text_edit_singleline(&mut p.name);
            ui.end_row();
            ui.label("Group").on_hover_text(
                "Effects are listed under their group (Beat FX, Color FX, My effects…)",
            );
            ui.text_edit_singleline(&mut p.group);
            ui.end_row();
            ui.label("Knob does").on_hover_text(
                "A few words on what the LEVEL/DEPTH knob does, shown on hover in the top bar",
            );
            ui.text_edit_singleline(&mut p.knob_info);
            ui.end_row();
            ui.label("Notes")
                .on_hover_text("What it does and how to use it, shown in the lists");
            ui.add(egui::TextEdit::multiline(&mut p.info).desired_rows(2));
            ui.end_row();
            ui.label("Length").on_hover_text(
                "The unit's length in beats (its ◀ ▶ buttons): what it starts at, and how short \
             and long it can go. Blocks with times in beats take them as multiples of it.",
            );
            ui.horizontal(|ui| {
                let mut r = p.beats;
                beats_drag(ui, "start", &mut r.default);
                beats_drag(ui, "from", &mut r.min);
                beats_drag(ui, "to", &mut r.max);
                if r != p.beats {
                    p.beats = BeatRange::tidy(r);
                }
            });
            ui.end_row();
        });
}

/// A length in beats, stepped by halves and doubles.
fn beats_drag(ui: &mut Ui, label: &str, b: &mut f64) {
    ui.label(RichText::new(label).small().color(THEME.muted));
    if ui.small_button("◀").clicked() {
        *b = step_beats(*b, -1);
    }
    ui.label(beats_text(*b));
    if ui.small_button("▶").clicked() {
        *b = step_beats(*b, 1);
    }
}

/// One parameter's control: a slider, a dropdown or a switch, with its help on
/// hover. Returns whether it changed.
fn param(ui: &mut Ui, id: impl std::hash::Hash, def: &ParamDef, v: &mut f64) -> bool {
    let r = match def.unit {
        Unit::Choice => {
            let mut i = *v as usize;
            let r = egui::ComboBox::from_id_salt(id)
                .selected_text(def.choices.get(i).copied().unwrap_or("?"))
                .width(SLIDER_W)
                .show_ui(ui, |ui| {
                    for (n, c) in def.choices.iter().enumerate() {
                        ui.selectable_value(&mut i, n, *c);
                    }
                });
            let changed = i != *v as usize;
            *v = i as f64;
            return changed | r.response.on_hover_text(def.help).changed();
        }
        Unit::Toggle => {
            let mut on = *v >= 0.5;
            let r = ui.checkbox(&mut on, "");
            *v = on as u8 as f64;
            r
        }
        _ => {
            let d = *def;
            ui.add(
                egui::Slider::new(v, def.min..=def.max)
                    .logarithmic(def.log)
                    .smallest_positive(def.min.max(1e-3))
                    .custom_formatter(move |x, _| d.format(x)),
            )
        }
    };
    r.on_hover_text(def.help).changed()
}

/// A parameter's name, its help on hover.
fn name(ui: &mut Ui, def: &ParamDef) {
    ui.label(def.name).on_hover_text(def.help);
}

/// What the knob does to a parameter, beside it: its value at the knob as it is.
fn knob_mark(ui: &mut Ui, p: &Patch, place: Place, knob: f64) {
    if let Some(v) = p.mapped(place, knob) {
        ui.label(
            RichText::new(format!("⟲ {}", p.def(place).format(v)))
                .small()
                .color(THEME.accent),
        )
        .on_hover_text(
            "The knob moves this (see its maps): this is its value with the knob where \
                 it is. The value set here is used where no map is moving it.",
        );
    }
}

fn mix_stage(ui: &mut Ui, p: &mut Patch, knob: f64) {
    egui::Grid::new("fx-lab-mix").num_columns(3).show(ui, |ui| {
        let values = p.mix_values();
        for (i, def) in MIX_PARAMS.iter().enumerate() {
            // A unit's ON button always cuts: the trail is for pads and releases.
            if def.id == "trail" {
                continue;
            }
            name(ui, def);
            let mut v = values[i];
            if param(ui, ("mix", i), def, &mut v) {
                p.mix.insert(def.id.to_string(), def.clamp(v));
            }
            knob_mark(ui, p, Place::Mix(i), knob);
            ui.end_row();
        }
    });
}

fn blocks(
    ui: &mut Ui,
    p: &mut Patch,
    knob: f64,
    renaming: &mut Option<(usize, String)>,
    add_kind: &mut Option<BlockKind>,
) {
    let mut action: Option<(usize, i32)> = None; // (block, -1 up / 1 down / 0 remove)
    let n = p.blocks.len();
    for bi in 0..n {
        let kind = p.blocks[bi].kind;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}. {}", bi + 1, kind.name())).strong())
                    .on_hover_text(kind.help());
                // Its id, which the knob's maps point at.
                let mut text = match renaming {
                    Some((i, t)) if *i == bi => t.clone(),
                    _ => p.blocks[bi].id.clone(),
                };
                let r = ui
                    .add(egui::TextEdit::singleline(&mut text).desired_width(80.0))
                    .on_hover_text(
                        "The block's id: the knob's maps point at it (\"id.parameter\"). \
                         Renaming it renames them too.",
                    );
                if r.changed() {
                    *renaming = Some((bi, text.clone()));
                }
                if r.lost_focus()
                    && let Some((i, t)) = renaming.take()
                    && i == bi
                {
                    let t: String = t.trim().replace(['.', ' '], "_");
                    let taken = p
                        .blocks
                        .iter()
                        .enumerate()
                        .any(|(j, b)| j != bi && b.id == t);
                    if !t.is_empty() && t != "mix" && !taken {
                        let from = p.blocks[bi].id.clone();
                        p.rename_block(&from, &t);
                    }
                }
                let mut bypass = p.blocks[bi].bypass;
                if ui
                    .checkbox(&mut bypass, "bypass")
                    .on_hover_text("Skip this block: the sound passes it by untouched")
                    .changed()
                {
                    p.blocks[bi].bypass = bypass;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("×")
                        .on_hover_text("Remove the block (and the knob's maps onto it)")
                        .clicked()
                    {
                        action = Some((bi, 0));
                    }
                    if ui
                        .add_enabled(bi + 1 < n, egui::Button::new("Down").small())
                        .on_hover_text("Later in the chain")
                        .clicked()
                    {
                        action = Some((bi, 1));
                    }
                    if ui
                        .add_enabled(bi > 0, egui::Button::new("Up").small())
                        .on_hover_text("Earlier in the chain")
                        .clicked()
                    {
                        action = Some((bi, -1));
                    }
                });
            });
            note(ui, kind.help());
            egui::Grid::new(("fx-lab-block", bi))
                .num_columns(3)
                .show(ui, |ui| {
                    let values = p.blocks[bi].values();
                    for (i, def) in kind.params().iter().enumerate() {
                        name(ui, def);
                        let mut v = values[i];
                        if param(ui, ("block", bi, i), def, &mut v) {
                            p.blocks[bi].params.insert(def.id.to_string(), def.clamp(v));
                        }
                        knob_mark(ui, p, Place::Block(bi, i), knob);
                        ui.end_row();
                    }
                });
        });
    }
    match action {
        Some((bi, 0)) => p.remove_block(bi),
        Some((bi, d)) => {
            let to = (bi as i32 + d) as usize;
            p.blocks.swap(bi, to);
        }
        None => {}
    }
    if n == 0 {
        note(
            ui,
            "No blocks: the effect is the original sound, through the mix stage.",
        );
    }
    ui.horizontal(|ui| {
        let kind = add_kind.get_or_insert(BlockKind::Delay);
        egui::ComboBox::from_id_salt("fx-lab-add")
            .selected_text(kind.name())
            .width(140.0)
            .show_ui(ui, |ui| {
                for k in BlockKind::ALL {
                    ui.selectable_value(kind, k, k.name())
                        .on_hover_text(k.help());
                }
            })
            .response
            .on_hover_text(kind.help());
        let full = p.blocks.len() >= earshot_engine::MAX_BLOCKS;
        if ui
            .add_enabled(!full, egui::Button::new("Add block"))
            .on_hover_text("Add it to the end of the chain")
            .on_disabled_hover_text(format!("At most {} blocks", earshot_engine::MAX_BLOCKS))
            .clicked()
        {
            let id = p.new_block_id(*kind);
            p.blocks.push(BlockSpec::new(id, *kind));
        }
    });
}

/// Every parameter a map can move: "mix.wet", "delay.feedback", with a name to
/// show.
fn targets(p: &Patch) -> Vec<(String, String)> {
    let mut t: Vec<(String, String)> = MIX_PARAMS
        .iter()
        .filter(|d| d.id != "trail")
        .map(|d| (format!("mix.{}", d.id), format!("Mix: {}", d.name)))
        .collect();
    for b in &p.blocks {
        for d in b.kind.params() {
            t.push((
                format!("{}.{}", b.id, d.id),
                format!("{}: {}", b.id, d.name),
            ));
        }
    }
    t
}

/// `v` as a share (0..1) of `def`'s range, on its scale.
fn share(def: &ParamDef, v: f64) -> f64 {
    let v = def.clamp(v);
    if def.log && def.min > 0.0 {
        (v / def.min).ln() / (def.max / def.min).ln()
    } else if def.max > def.min {
        (v - def.min) / (def.max - def.min)
    } else {
        0.0
    }
}

/// Make the knob play `role`.
/// The knob maps' curves, as the lab names them.
const SHAPES: [&str; 5] = ["Linear", "In", "Out", "S", "Equal power"];

fn set_role(p: &mut Patch, role: Role) {
    let mix_map = |m: &KnobMap| m.target == "mix.dry" || m.target == "mix.wet";
    match role {
        Role::Boost => {
            p.knob.retain(|m| m.target != "mix.out");
            let mut m = KnobMap::new("mix.out", 1.0, 2.0);
            m.over = Some([0.8, 1.0]);
            p.knob.push(m);
        }
        Role::Wet => {
            p.knob.retain(|m| !mix_map(m));
            p.mix.insert("dry".into(), 1.0);
            p.mix.insert("wet".into(), 1.0);
            p.knob.insert(0, KnobMap::new("mix.wet", 0.0, 1.0));
        }
        Role::Balance => {
            p.knob.retain(|m| !mix_map(m));
            p.mix.insert("wet".into(), 1.0);
            // Equal power, so the middle isn't quieter than the ends.
            for (i, (target, from, to)) in [("mix.dry", 1.0, 0.0), ("mix.wet", 0.0, 1.0)]
                .into_iter()
                .enumerate()
            {
                let mut m = KnobMap::new(target, from, to);
                m.shape = Shape::EqualPower;
                p.knob.insert(i, m);
            }
        }
        Role::Depth => {
            p.knob.retain(|m| !mix_map(m));
            p.mix.insert("dry".into(), 0.0);
            p.mix.insert("wet".into(), 1.0);
        }
    }
}

fn knob_maps(ui: &mut Ui, p: &mut Patch, knob: f64, cx: &mut Cx) {
    note(
        ui,
        "What turning the knob does: each map takes one parameter from a value at the \
         knob's left to one at its right. Any number of maps work together.",
    );
    ui.horizontal_wrapped(|ui| {
        ui.label("Roles:");
        for role in Role::ALL {
            if ui.button(role.name()).on_hover_text(role.help()).clicked() {
                set_role(p, role);
            }
        }
    });
    graph(ui, p, knob, cx);
    let targets = targets(p);
    let kinds: Vec<(String, BlockKind)> = p.blocks.iter().map(|b| (b.id.clone(), b.kind)).collect();
    let mut remove = None;
    for (i, m) in p.knob.iter_mut().enumerate() {
        let colour = MAP_COLOURS[i % MAP_COLOURS.len()];
        egui::Frame::group(ui.style())
            .stroke(Stroke::new(1.0_f32, colour.gamma_multiply(0.6)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let label = targets
                        .iter()
                        .find(|(t, _)| *t == m.target)
                        .map_or(m.target.clone(), |(_, n)| n.clone());
                    egui::ComboBox::from_id_salt(("fx-lab-map", i))
                        .selected_text(RichText::new(label).color(colour))
                        .width(190.0)
                        .show_ui(ui, |ui| {
                            for (t, n) in &targets {
                                ui.selectable_value(&mut m.target, t.clone(), n);
                            }
                        })
                        .response
                        .on_hover_text("The parameter the knob moves");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("Remove this map")
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                });
                let Some(def) = target_def(&kinds, &m.target) else {
                    ui.colored_label(THEME.warn, "No such parameter: pick another");
                    return;
                };
                egui::Grid::new(("fx-lab-map-grid", i))
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Left")
                            .on_hover_text("Its value with the knob fully left");
                        param(ui, ("map-from", i), def, &mut m.from);
                        ui.end_row();
                        ui.label("Right")
                            .on_hover_text("Its value with the knob fully right");
                        param(ui, ("map-to", i), def, &mut m.to);
                        ui.end_row();
                        ui.label("Curve").on_hover_text(
                            "How it moves as the knob turns: evenly; slowly at first (In); \
                         quickly at first (Out); slowly at both ends (S); or as an \
                         equal-power fade (a quarter sine going up, a cosine going \
                         down), so a sound fading in and another fading out keep \
                         their loudness across a crossfade",
                        );
                        ui.horizontal(|ui| {
                            let mut kind = match m.shape {
                                Shape::Linear => 0,
                                Shape::In(_) => 1,
                                Shape::Out(_) => 2,
                                Shape::S => 3,
                                Shape::EqualPower => 4,
                            };
                            let mut power = match m.shape {
                                Shape::In(p) | Shape::Out(p) => p,
                                _ => 2.0,
                            };
                            egui::ComboBox::from_id_salt(("fx-lab-shape", i))
                                .selected_text(SHAPES[kind])
                                .width(90.0)
                                .show_ui(ui, |ui| {
                                    for (n, s) in SHAPES.iter().enumerate() {
                                        ui.selectable_value(&mut kind, n, *s);
                                    }
                                });
                            if matches!(kind, 1 | 2) {
                                ui.add(
                                    egui::DragValue::new(&mut power)
                                        .range(0.1..=8.0)
                                        .speed(0.02),
                                )
                                .on_hover_text(
                                    "How strongly it bends: 1 is even, higher bends more",
                                );
                            }
                            m.shape = match kind {
                                1 => Shape::In(power),
                                2 => Shape::Out(power),
                                3 => Shape::S,
                                4 => Shape::EqualPower,
                                _ => Shape::Linear,
                            };
                            ui.checkbox(&mut m.log, "log").on_hover_text(
                                "Move in equal ratios, not equal steps: right for frequencies and \
                             times (both ends above zero)",
                            );
                        });
                        ui.end_row();
                        ui.label("Part").on_hover_text(
                            "Act over only part of the knob's turn, holding its end values \
                         outside it: two maps over 0–50 % and 50–100 % make a knob that's \
                         off in the middle, like a Color FX",
                        );
                        ui.horizontal(|ui| {
                            let mut part = m.over.is_some();
                            ui.checkbox(&mut part, "");
                            if part {
                                let [mut a, mut b] = m.over.unwrap_or([0.0, 1.0]);
                                ui.add(
                                    egui::DragValue::new(&mut a)
                                        .range(0.0..=1.0)
                                        .speed(0.005)
                                        .max_decimals(2),
                                );
                                ui.label("to");
                                ui.add(
                                    egui::DragValue::new(&mut b)
                                        .range(0.0..=1.0)
                                        .speed(0.005)
                                        .max_decimals(2),
                                );
                                m.over = Some([a, b]);
                            } else {
                                m.over = None;
                                note(ui, "the whole turn");
                            }
                        });
                        ui.end_row();
                    });
            });
    }
    if let Some(i) = remove {
        p.knob.remove(i);
    }
    let full = p.knob.len() >= earshot_engine::MAX_MAPS;
    if ui
        .add_enabled(!full, egui::Button::new("Add map"))
        .on_hover_text("Make the knob move another parameter")
        .on_disabled_hover_text(format!("At most {} maps", earshot_engine::MAX_MAPS))
        .clicked()
    {
        let target = p
            .blocks
            .first()
            .and_then(|b| {
                b.kind
                    .params()
                    .first()
                    .map(|d| (format!("{}.{}", b.id, d.id), d))
            })
            .map_or(("mix.wet".to_string(), &MIX_PARAMS[1]), |(t, d)| (t, d));
        let mut m = KnobMap::new(target.0, target.1.min, target.1.max);
        m.log = target.1.log && target.1.min > 0.0;
        p.knob.push(m);
    }
}

/// The parameter `target` names, given the patch's blocks (id and kind).
fn target_def(blocks: &[(String, BlockKind)], target: &str) -> Option<&'static ParamDef> {
    let (block, param) = target.split_once('.')?;
    if block == "mix" {
        return MIX_PARAMS.iter().find(|d| d.id == param);
    }
    let (_, kind) = blocks.iter().find(|(id, _)| id == block)?;
    kind.params().iter().find(|d| d.id == param)
}

/// Each map's value across the knob's turn, as a share of its parameter's range,
/// with the knob where it is marked.
fn graph(ui: &mut Ui, p: &Patch, knob: f64, cx: &mut Cx) {
    let w = ui.available_width().max(120.0);
    let (r, painter) = ui.allocate_painter(vec2(w, GRAPH_H), Sense::click_and_drag());
    let rect = r.rect;
    painter.rect_filled(rect, 3.0, THEME.bg);
    painter.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, THEME.muted.gamma_multiply(0.4)),
        egui::StrokeKind::Inside,
    );
    let at = |x: f64, y: f64| {
        pos2(
            rect.left() + x as f32 * rect.width(),
            rect.bottom() - y as f32 * rect.height(),
        )
    };
    for q in [0.25, 0.5, 0.75] {
        painter.line_segment(
            [at(q, 0.0), at(q, 1.0)],
            Stroke::new(1.0_f32, THEME.muted.gamma_multiply(0.15)),
        );
    }
    for (i, m) in p.knob.iter().enumerate() {
        let Some(place) = p.place(&m.target) else {
            continue;
        };
        let def = p.def(place);
        let colour = MAP_COLOURS[i % MAP_COLOURS.len()];
        let points: Vec<_> = (0..=96)
            .map(|s| {
                let x = s as f64 / 96.0;
                at(x, share(def, m.at(x)).clamp(0.0, 1.0))
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(1.5_f32, colour)));
    }
    painter.line_segment(
        [at(knob, 0.0), at(knob, 1.0)],
        Stroke::new(1.0_f32, THEME.text),
    );
    // Click or drag on the graph to turn the knob.
    if (r.dragged() || r.clicked())
        && let Some(pos) = r.interact_pointer_pos()
    {
        let x = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64;
        cx.send(Command::Fx(UNIT, FxCmd::Level(x)));
    }
    r.on_hover_text(
        "Each map across the knob's turn (left to right), as a share of its parameter's \
         range (bottom to top). The upright line is the knob: click or drag here to turn it.",
    );
}

/// The ideas behind the controls.
fn guide(ui: &mut Ui) {
    let para = |ui: &mut Ui, head: &str, text: &str| {
        ui.label(RichText::new(head).strong());
        note(ui, text);
        ui.add_space(4.0);
    };
    para(
        ui,
        "How an effect is made",
        "The sound goes through the chain of blocks, top to bottom; what comes out is \
         the wet. The mix stage puts the wet with the original (the dry), sets how loud \
         the whole is, and decides whether the effect rings out when it's turned off.",
    );
    para(
        ui,
        "The LEVEL/DEPTH knob",
        "The knob does whatever its maps say. On Pioneer's mixers it does different jobs \
         for different effects: how much echo is added over the full track (Echo), a \
         dry/wet crossfade, how deep the effect goes with only the effect heard (Filter, \
         Trans), or, on a Color FX, nothing in the middle and a different effect either \
         way. The Roles buttons set these up; add maps onto any parameter for more.",
    );
    para(
        ui,
        "Louder than the original",
        "Wet and Dry go to 200 % and Output to 400 % (+12 dB): an effect can come out \
         louder than the track, as some of rekordbox's do at the top of the knob (the \
         Boost role). Auto level keeps the whole within Headroom of the dry; the output \
         limiter catches the rest, but loud effects squash the mix.",
    );
    para(
        ui,
        "Lengths and beats",
        "Times in beats are multiples of the unit's length (the ◀ ▶ buttons): a delay \
         of 1 is one length, 0.75 a dotted half of it. Beat-synced sweeps follow the \
         track's beat grid, or start from the top when the effect comes on.",
    );
    para(
        ui,
        "Ringing out",
        "With Trail on, an echo's repeats and a reverb's tail carry on after the effect \
         is off. With it off the effect stops dead: right for filters, gates, rolls.",
    );
    para(
        ui,
        "Saving",
        "Effects are saved as JSON in the effects folder (Reload's tooltip says where). \
         Saving a factory effect keeps your edit beside the original: Restore puts it \
         back. The JSON can be edited by hand, copied and shared.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch() -> Patch {
        factory::get("echo").unwrap()
    }

    #[test]
    fn a_value_moved_goes_as_it_is() {
        let a = patch();
        let mut b = a.clone();
        b.blocks[0].params.insert("feedback".into(), 0.3);
        b.mix.insert("dry".into(), 0.5);
        b.blocks[0].bypass = true;
        assert!(same_chain(&a, &b));
        let cmds: Vec<FxCmd> = value_changes(&a, &b)
            .into_iter()
            .map(|c| match c {
                Command::Fx(UNIT, f) => f,
                c => panic!("{c:?}"),
            })
            .collect();
        assert!(cmds.contains(&FxCmd::Param {
            block: MIX_BLOCK,
            param: 0,
            value: 0.5
        }));
        assert!(cmds.contains(&FxCmd::Param {
            block: 0,
            param: 3,
            value: 0.3
        }));
        assert!(cmds.contains(&FxCmd::Bypass {
            block: 0,
            bypass: true
        }));
        assert_eq!(cmds.len(), 3);
    }

    #[test]
    fn a_new_block_or_map_is_a_new_chain() {
        let a = patch();
        let mut b = a.clone();
        b.blocks.push(BlockSpec::new("rev", BlockKind::Reverb));
        assert!(!same_chain(&a, &b));
        let mut c = a.clone();
        c.knob.push(KnobMap::new("mix.out", 1.0, 2.0));
        assert!(!same_chain(&a, &c));
    }

    #[test]
    fn roles_set_the_knob() {
        let mut p = factory::get("filter").unwrap();
        set_role(&mut p, Role::Balance);
        assert_eq!(
            p.mapped(Place::Mix(0), 0.0),
            Some(1.0),
            "dry full at the left"
        );
        assert_eq!(p.mapped(Place::Mix(0), 1.0), Some(0.0), "none at the right");
        assert_eq!(p.mapped(Place::Mix(1), 1.0), Some(1.0));
        let half = p.mapped(Place::Mix(0), 0.5).unwrap();
        assert!((half - 0.5f64.sqrt()).abs() < 1e-9, "equal power: {half}");
        set_role(&mut p, Role::Boost);
        assert_eq!(p.mapped(Place::Mix(2), 0.5), Some(1.0), "no boost half way");
        assert_eq!(p.mapped(Place::Mix(2), 1.0), Some(2.0), "+6 dB at the top");
        set_role(&mut p, Role::Wet);
        assert_eq!(p.mapped(Place::Mix(0), 1.0), None, "dry not on the knob");
        assert_eq!(p.mapped(Place::Mix(1), 0.0), Some(0.0));
        assert!(p.check().is_ok());
    }

    #[test]
    fn shares_follow_the_scale() {
        let hz = ParamDef::new("f", "F", Unit::Hz, (20.0, 20000.0), 1000.0, "").log();
        assert!((share(&hz, 632.5) - 0.5).abs() < 0.01);
        assert_eq!(share(&MIX_PARAMS[1], 1.0), 0.5);
    }
}
