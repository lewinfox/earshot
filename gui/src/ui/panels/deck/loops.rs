//! Loops (the loop button with ½ / ×2, IN / OUT / RELOOP) and beat jumps with the
//! step picker.

use egui::Ui;

use super::design::*;
use super::{DeckInfo, DeckUi, JUMPS_W, LOOPS_W, buttons, cell, flash, group, room};
use crate::core::bus::{Control, DeckControl, JUMP_STEPS};
use crate::core::command::{Command, DeckCmd};
use crate::ui::flex::Tui;
use crate::ui::theme::THEME;
use crate::ui::widgets::{HwButton, held};

pub(super) fn size_label(s: f64) -> String {
    if s < 1.0 {
        format!("1/{}", (1.0 / s).round())
    } else {
        format!("{s}")
    }
}

impl DeckUi {
    /// A loop button filling its cell that sends `control` 1 on press and 0 on
    /// release.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn hold_button(
        &self,
        ui: &mut Ui,
        label: &str,
        control: DeckControl,
        lit: bool,
        tip: &str,
        out: &mut Vec<Command>,
    ) {
        let r = ui
            .add(
                HwButton::new(label, THEME.loop_button, room(ui))
                    .font(self.dims.px(FONT_LOOP))
                    .lit(lit),
            )
            .on_hover_text(tip);
        if let Some(d) = held(ui, &r) {
            self.control(out, control, d as u8 as f64);
        }
    }

    /// Loop: ½ / LOOP n / ×2 over IN / OUT / EXIT, three to a row so the rows line
    /// up. With no loop running, ½ and ×2 change the size the next loop will be, like
    /// Mixxx.
    pub(super) fn loops(&mut self, t: &mut Tui, info: &DeckInfo, out: &mut Vec<Command>) {
        let active = self.state.loop_active;
        let size = size_label(info.loop_size);
        let d = self.dims;
        group(t, d, LOOPS_W, |t| {
            buttons(t, d, |t| {
                let step =
                    |ui: &mut Ui, label: &str, control, tip: &str, out: &mut Vec<Command>| {
                        let ctx = ui.ctx().clone();
                        let r = ui
                            .add(
                                HwButton::new(label, THEME.loop_button, room(ui))
                                    .font(d.px(FONT_LOOP_STEP))
                                    .lit(flash::lit(&ctx, self.id, control, 1.0)),
                            )
                            .on_hover_text(format!("{tip} the loop (or the next loop's size)"));
                        if held(ui, &r) == Some(true) {
                            flash::pressed(&ctx, Control::Deck(self.id, control), 1.0);
                            self.control(out, control, 1.0);
                        }
                    };
                cell(t, 1.0, |ui| {
                    step(ui, "½", DeckControl::LoopHalve, "Halve", out)
                });
                cell(t, 1.0, |ui| {
                    let r = ui
                        .add(
                            HwButton::new(&format!("⟲ {size}"), THEME.loop_button, room(ui))
                                .font(d.px(FONT_LOOP))
                                .lit(active),
                        )
                        .on_hover_text(format!(
                            "Loop {size} beats from the current beat (or end the loop)"
                        ));
                    if let Some(d) = held(ui, &r) {
                        self.control(out, DeckControl::Loop, d as u8 as f64);
                    }
                });
                cell(t, 1.0, |ui| {
                    step(ui, "×2", DeckControl::LoopDouble, "Double", out)
                });
            });
            buttons(t, d, |t| {
                cell(t, 1.0, |ui| {
                    self.hold_button(ui, "IN", DeckControl::LoopIn, false, "Loop in point", out)
                });
                cell(t, 1.0, |ui| {
                    let tip =
                        "Loop out point: starts the loop (from the cue point if no loop in is set)";
                    self.hold_button(ui, "OUT", DeckControl::LoopOut, false, tip, out)
                });
                cell(t, 1.0, |ui| {
                    let label = if active { "EXIT" } else { "RELOOP" };
                    let tip = "Leave the loop, or go back into the last one";
                    self.hold_button(ui, label, DeckControl::Reloop, active, tip, out)
                });
            });
        });
    }

    /// Beat jump: ◀ n / n ▶ over the step picker.
    pub(super) fn jumps(&mut self, t: &mut Tui, info: &DeckInfo, out: &mut Vec<Command>) {
        let n = size_label(info.jump_size);
        let d = self.dims;
        group(t, d, JUMPS_W, |t| {
            buttons(t, d, |t| {
                // The jump itself, by the size picked below: `beat_jump -8`, `beat_jump 8`.
                for (label, sign, tip, keyed) in [
                    (format!("◀ {n}"), -1.0, "Jump back", DeckControl::JumpBack),
                    (
                        format!("{n} ▶"),
                        1.0,
                        "Jump forward",
                        DeckControl::JumpForward,
                    ),
                ] {
                    cell(t, 1.0, |ui| {
                        // Flashes when it's pressed, or its key (which jumps by the same
                        // size), or a jump the same way and length.
                        let ctx = ui.ctx().clone();
                        let value = sign * info.jump_size;
                        let lit = flash::lit(&ctx, self.id, DeckControl::BeatJump, value)
                            || flash::lit(&ctx, self.id, keyed, 1.0);
                        let r = ui
                            .add(
                                HwButton::new(&label, THEME.text, room(ui))
                                    .font(d.px(FONT_JUMP))
                                    .lit(lit),
                            )
                            .on_hover_text(format!("{tip} {n} beats"));
                        if held(ui, &r) == Some(true) {
                            flash::pressed(&ctx, Control::Deck(self.id, keyed), 1.0);
                            self.control(out, DeckControl::BeatJump, value);
                        }
                    });
                }
            });
            // The size: click to pick 1-32 beats. The deck remembers it; it's not a
            // command.
            buttons(t, d, |t| {
                cell(t, 1.0, |ui| {
                    let r = ui
                        .add(
                            HwButton::new(&format!("BEAT JUMP {n}"), THEME.text, room(ui))
                                .font(d.px(FONT_JUMP)),
                        )
                        .on_hover_text("How many beats a jump (← / →) moves");
                    egui::Popup::menu(&r).show(|ui| {
                        for beats in JUMP_STEPS {
                            let label =
                                format!("{beats} beat{}", if beats == 1.0 { "" } else { "s" });
                            if ui.radio(info.jump_size == beats, label).clicked() {
                                self.send(out, DeckCmd::SetJumpSize(beats));
                                ui.close();
                            }
                        }
                    });
                });
            });
        });
    }
}
