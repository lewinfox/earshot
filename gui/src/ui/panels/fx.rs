//! Perform's effect units, in the top bar: a row each (one, for now). A row is its
//! effect (a picker of every effect in columns, which prev/next flash up), its length in beats (◀ ▶), its level, what it's on (a deck
//! or the master mix), its tempo (the track's, or tapped in), its on button, and its release (the effect that rings out
//! when it's released, and a button to release it), in the colour of the deck it's on.
//!
//! Like the mixer, every control is bound to its entry in the control registry, so
//! keyboard and MIDI moves show here.

use earshot_engine::{EngineSnapshot, FX_UNITS, FxCmd, FxRelease, FxTarget, FxUnitState};
use egui::{Response, RichText, Ui, vec2};

use super::mixer::bound;
use crate::core::bus::{Control, FxControl, deck_letter};
use crate::core::command::Command;
use crate::core::effects::{Effects, Pick};
use crate::ui::theme::THEME;
use crate::ui::widgets::{HwButton, Knob, held};

/// Its buttons' height, and the level knob's size: the top bar's.
const H: f32 = 18.0;
const KNOB: f32 = 16.0;
/// What the effect's on, and the on button.
const TARGET_W: f32 = 44.0;
const ON_W: f32 = 32.0;
/// The FX CUE button.
const CUE_W: f32 = 30.0;
/// The TAP button, wide enough for "TAP 124".
const TAP_W: f32 = 48.0;
/// The ◀ and ▶ buttons, and the length between them.
const STEP: f32 = 16.0;
const BEATS_W: f32 = 30.0;

/// A length in beats as the units show it: `1/4`, `1/2`, `2`.
fn fmt_beats(b: f64) -> String {
    if b >= 1.0 {
        format!("{b}")
    } else {
        format!("1/{}", (1.0 / b).round())
    }
}

/// Every effect unit's row, side by side.
pub fn show(
    ui: &mut Ui,
    shared: Option<&EngineSnapshot>,
    effects: &Effects,
    out: &mut Vec<Command>,
) {
    for unit in 0..FX_UNITS {
        if unit > 0 {
            ui.add_space(16.0);
        }
        unit_row(ui, shared, effects, unit, out);
    }
}

/// How many effects the picker shows down each column, before starting another.
pub const PICKER_ROWS: usize = 10;
/// How long the picker stays up after prev/next steps through it (seconds), so the
/// way to the effect wanted is in view; the pointer over it keeps it up.
const PICKER_SECS: f64 = 2.5;
/// Each name's width in the picker.
const PICKER_CELL_W: f32 = 112.0;

fn picker_id(unit: usize) -> egui::Id {
    egui::Id::new(("fx-picker", unit))
}

fn picker_until_id(unit: usize) -> egui::Id {
    egui::Id::new(("fx-picker-until", unit))
}

/// Show unit `unit`'s effect picker for a moment: prev/next stepped through it. A
/// picker opened by a click stays until closed.
pub fn flash_picker(ctx: &egui::Context, unit: usize) {
    let until = ctx.input(|i| i.time) + PICKER_SECS;
    ctx.data_mut(|d| d.insert_temp(picker_until_id(unit), until));
    egui::Popup::open_id(ctx, picker_id(unit));
    ctx.request_repaint();
}

/// The effect picker: a button with the effect's name, and under it every effect
/// in columns of [`PICKER_ROWS`] (earshot's, then the user's), the running one lit,
/// so it's plain how far prev/next has to go. Click one to run it. Returns the key
/// of the one picked.
pub fn effect_menu(
    ui: &mut Ui,
    unit: usize,
    effects: &Effects,
    program: u32,
    width: f32,
) -> Option<String> {
    let ctx = ui.ctx().clone();
    let current = effects.by_program(program);
    let name = current.map_or("?", |e| e.patch.name.as_str());
    let r = ui
        .add_sized(
            vec2(width, H),
            egui::Button::new(RichText::new(name).size(10.0)).truncate(),
        )
        .on_hover_text(current.map_or("The effect", |e| {
            if e.patch.knob_info.is_empty() {
                "The effect"
            } else {
                e.patch.knob_info.as_str()
            }
        }));
    // A small ▾ at its right, as a dropdown has (painted: not every font has it).
    let c = egui::pos2(r.rect.right() - 6.0, r.rect.center().y);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            c + vec2(-3.0, -1.5),
            c + vec2(3.0, -1.5),
            c + vec2(0.0, 2.0),
        ],
        THEME.muted,
        egui::Stroke::NONE,
    ));
    let id = picker_id(unit);
    let until: Option<f64> = ctx.data(|d| d.get_temp(picker_until_id(unit)));
    let now = ctx.input(|i| i.time);
    if r.clicked() {
        // Opened (or closed) by hand: no timer.
        ctx.data_mut(|d| d.remove::<f64>(picker_until_id(unit)));
    } else if let Some(t) = until {
        if now >= t {
            ctx.data_mut(|d| d.remove::<f64>(picker_until_id(unit)));
            egui::Popup::close_id(&ctx, id);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(t - now));
        }
    }
    let mut picked = None;
    let shown = egui::Popup::menu(&r)
        .id(id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 1.0);
            let list = effects.list();
            ui.horizontal_top(|ui| {
                for column in list.chunks(PICKER_ROWS) {
                    ui.vertical(|ui| {
                        ui.set_width(PICKER_CELL_W);
                        for e in column {
                            let on = current.is_some_and(|c| c.key == e.key);
                            let mut text = RichText::new(&e.patch.name).size(11.0);
                            if !e.factory {
                                text = text.italics();
                            }
                            let r = ui.add_sized(
                                vec2(PICKER_CELL_W, 16.0),
                                egui::Button::selectable(on, text).truncate(),
                            );
                            if on && until.is_some() {
                                r.scroll_to_me(None);
                            }
                            let mut hover = e.patch.info.clone();
                            if e.edited {
                                hover = format!("Edited. {hover}");
                            } else if !e.factory {
                                hover = format!("Yours. {hover}");
                            }
                            let r = if hover.is_empty() {
                                r
                            } else {
                                r.on_hover_text(hover)
                            };
                            if r.clicked() {
                                picked = Some(e.key.clone());
                            }
                        }
                    });
                }
            });
        });
    // The pointer on it holds it up while the timer runs.
    if let (Some(_), Some(s)) = (until, &shown)
        && s.response.contains_pointer()
    {
        ctx.data_mut(|d| d.insert_temp(picker_until_id(unit), now + PICKER_SECS));
    }
    if picked.is_some() {
        ctx.data_mut(|d| d.remove::<f64>(picker_until_id(unit)));
        egui::Popup::close_id(&ctx, id);
    }
    picked
}

fn unit_row(
    ui: &mut Ui,
    shared: Option<&EngineSnapshot>,
    effects: &Effects,
    unit: usize,
    out: &mut Vec<Command>,
) {
    ui.spacing_mut().item_spacing.x = 6.0;
    let state = shared.map_or(FxUnitState::default_for(unit), |s| s.mixer.fx[unit]);
    let busy = shared.is_some_and(|s| s.mixer.fx_busy[unit]);
    let colour = match state.target {
        FxTarget::Deck(d) => THEME.deck_colour(d),
        FxTarget::Master => THEME.accent,
    };
    let fx = |c| Control::Fx(unit, c);
    let press = |ui: &Ui, r: &Response, c: FxControl, out: &mut Vec<Command>| {
        if held(ui, r) == Some(true) {
            out.extend(fx(c).command(1.0));
        }
    };
    let button = |ui: &mut Ui, text: &str, w: f32| {
        ui.add_sized(
            vec2(w, H),
            HwButton::new(text, colour, vec2(w, H)).font(9.0),
        )
    };

    // "FX", numbered once there's more than one.
    let name = if FX_UNITS > 1 {
        format!("FX{}", unit + 1)
    } else {
        "FX".into()
    };
    ui.label(RichText::new(name).size(10.0).color(THEME.muted));
    // The effect.
    if let Some(key) = effect_menu(ui, unit, effects, state.program, 80.0) {
        out.push(Command::FxEffect(unit, Pick::Key(key)));
    }

    let r = button(ui, "◀", STEP).on_hover_text("Halve effect length");
    press(ui, &r, FxControl::BeatsDown, out);
    ui.add_sized(
        vec2(BEATS_W, H),
        egui::Label::new(
            RichText::new(fmt_beats(state.beats))
                .size(10.0)
                .color(THEME.text),
        ),
    )
    .on_hover_text("Effect length, in beats");
    let r = button(ui, "▶", STEP).on_hover_text("Double effect length");
    press(ui, &r, FxControl::BeatsUp, out);

    // The tempo: tapped ("TAP 124", with AUTO to go back), or the track's.
    let tap_text = match state.tap_bpm {
        Some(b) => format!("TAP {b:.0}"),
        None => "TAP".into(),
    };
    let r = ui
        .add_sized(
            vec2(TAP_W, H),
            HwButton::new(&tap_text, colour, vec2(TAP_W, H))
                .font(9.0)
                .lit(state.tap_bpm.is_some()),
        )
        .on_hover_text("Tap in time to set the effect's tempo, instead of the track's");
    press(ui, &r, FxControl::TempoTap, out);
    if state.tap_bpm.is_some() {
        let r = button(ui, "AUTO", ON_W).on_hover_text("Follow the track's tempo again");
        press(ui, &r, FxControl::TempoAuto, out);
    }

    bound(ui, shared, fx(FxControl::Level), out, |ui, range, v| {
        ui.add(Knob::new(range, v).diameter(KNOB).colour(colour))
    });

    let target = match state.target {
        FxTarget::Deck(d) => deck_letter(d).to_string(),
        FxTarget::Master => "MASTER".to_string(),
    };
    let r = ui
        .add_sized(
            vec2(TARGET_W, H),
            HwButton::new(&target, colour, vec2(TARGET_W, H))
                .font(9.0)
                .tinted(true),
        )
        .on_hover_text("What the effect is on: a deck, or the master mix. Click for the next");
    press(ui, &r, FxControl::Target, out);
    let r = ui
        .add_sized(
            vec2(ON_W, H),
            HwButton::new("ON", colour, vec2(ON_W, H))
                .font(9.0)
                .lit(state.enabled)
                .tinted(busy),
        )
        .on_hover_text("Effect on / off. An echo's repeats ring on after it's off");
    press(ui, &r, FxControl::On, out);
    let r = ui
        .add_sized(
            vec2(CUE_W, H),
            HwButton::new("CUE", colour, vec2(CUE_W, H))
                .font(9.0)
                .lit(state.cue),
        )
        .on_hover_text(
            "Hear the effect in the headphones. With the effect off, only the headphones \
             hear it: try it before it goes on the mix",
        );
    press(ui, &r, FxControl::Cue, out);

    // The release: what rings out, and the button that releases.
    let mut release = state.release;
    egui::ComboBox::from_id_salt(("fx-release", unit))
        .selected_text(state.release.name())
        .width(56.0)
        .show_ui(ui, |ui| {
            for r in FxRelease::ALL {
                ui.selectable_value(&mut release, r, r.name());
            }
        })
        .response
        .on_hover_text("The release effect: what rings out when the effect is released");
    if release != state.release {
        out.push(Command::Fx(unit, FxCmd::ReleaseKind(release)));
    }
    let r = button(ui, "REL", ON_W)
        .on_hover_text("Release: the effect goes off, and the release effect rings out");
    press(ui, &r, FxControl::Release, out);
}

#[cfg(test)]
mod tests {
    #[test]
    fn beat_lengths_read_as_fractions() {
        use super::fmt_beats as f;
        assert_eq!(f(1.0 / 16.0), "1/16");
        assert_eq!(f(0.5), "1/2");
        assert_eq!(f(1.0), "1");
        assert_eq!(f(16.0), "16");
    }
}
