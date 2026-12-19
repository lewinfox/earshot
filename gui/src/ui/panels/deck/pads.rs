//! The 8 hot cue pads, and the box a pad's label is typed in.

use egui::{RichText, Ui};

use super::design::*;
use super::{DeckInfo, DeckUi, LabelEdit, LabelTarget, PADS_W, buttons, cell, group, room};
use crate::core::bus::DeckControl;
use crate::core::command::{Command, DeckCmd};
use crate::ui::flex::Tui;
use crate::ui::theme::THEME;
use crate::ui::util;
use crate::ui::widgets::{HwButton, held};

impl DeckUi {
    /// The 8 hot cue pads, 4 by 2, each with its label under the number, filling
    /// their share of the page. Right-click one to name it.
    pub(super) fn pads(&mut self, t: &mut Tui, info: &DeckInfo, out: &mut Vec<Command>) {
        let shift = t.egui_ui().input(|i| i.modifiers.shift);
        let d = self.dims;
        group(t, d, PADS_W, |t| {
            for row in 0..2 {
                buttons(t, d, |t| {
                    for col in 0..4 {
                        cell(t, 1.0, |ui| {
                            self.hotcue_pad(ui, info, out, row * 4 + col, shift)
                        });
                    }
                });
            }
        });
        self.hotcue_label_dialog(t.egui_ui(), out);
    }

    /// Hot cue pad `i`, filling its cell.
    fn hotcue_pad(
        &mut self,
        ui: &mut Ui,
        info: &DeckInfo,
        out: &mut Vec<Command>,
        i: usize,
        shift: bool,
    ) {
        let d = self.dims;
        let set = self.state.hotcues[i];
        // Until the Store answers, a pad just cleared may still have a label here.
        let name = info.cues.hot_labels[i].as_deref().filter(|_| set.is_some());
        let label = (i + 1).to_string();
        let tip = match set {
            Some(t) => format!(
                "Hot cue {}{} at {}\nClick: jump (held: preview) · Shift-click: clear · \
                 Right-click: name",
                i + 1,
                name.map(|n| format!(" \"{n}\"")).unwrap_or_default(),
                util::fmt_tenths(t)
            ),
            None => format!("Hot cue {}: not set\nClick to set it here", i + 1),
        };
        // Pressed on the keyboard or a controller just now: a flash.
        let ctx = ui.ctx().clone();
        let lit = [
            DeckControl::Hotcue(i as u8),
            DeckControl::HotcueClear(i as u8),
        ]
        .into_iter()
        .any(|c| super::flash::lit(&ctx, self.id, c, 1.0));
        let r = ui
            .add(
                HwButton::new(&label, THEME.hotcue[i], room(ui))
                    .font(d.px(FONT_PAD))
                    .caption_font(d.px(FONT_CAPTION))
                    .caption(name)
                    .tinted(set.is_some())
                    .lit(lit),
            )
            .on_hover_text(tip);
        let slot = i as u8;
        r.context_menu(|ui| {
            if set.is_none() {
                ui.label(RichText::new("Set the hot cue first").color(THEME.muted));
                return;
            }
            if ui.button("Label…").clicked() {
                self.edit = Some(LabelEdit::new(LabelTarget::Hotcue(slot), name));
                ui.close();
            }
            if name.is_some() && ui.button("Clear label").clicked() {
                self.send(out, DeckCmd::SetHotcueLabel(slot, None));
                ui.close();
            }
        });
        if held(ui, &r) == Some(true) {
            let c = crate::core::bus::Control::Deck(self.id, DeckControl::Hotcue(slot));
            super::flash::pressed(&ctx, c, 1.0);
        }
        match held(ui, &r) {
            Some(true) if shift => self.control(out, DeckControl::HotcueClear(slot), 1.0),
            Some(down) => self.control(out, DeckControl::Hotcue(slot), down as u8 as f64),
            None => {}
        }
    }

    /// The box a hot cue's label is typed in, over everything, while one is.
    pub(super) fn hotcue_label_dialog(&mut self, ui: &Ui, out: &mut Vec<Command>) {
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        let LabelTarget::Hotcue(slot) = edit.target else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::new(("hotcue-label", self.id.index()))).show(
            ui.ctx(),
            |ui| {
                ui.label(RichText::new(format!("Name hot cue {}", slot + 1)).strong());
                let r = ui.add(edit.field().desired_width(200.0));
                let end = edit.end(ui, &r);
                ui.label(
                    RichText::new("Enter saves · Esc cancels")
                        .size(10.0)
                        .color(THEME.muted),
                );
                end
            },
        );
        // Clicking outside it saves, like clicking away from a memory cue's name.
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let end = modal.inner.or(modal.should_close().then_some(!esc));
        if let Some(save) = end {
            let edit = self.edit.take().expect("editing");
            if save {
                self.send(out, edit.save());
            }
        }
    }
}
