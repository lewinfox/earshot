//! A pad pressed on the controller, the keyboard or with the mouse flashes on
//! screen: the pad (or deck button) that does the same thing lights for [`FLASH`].
//!
//! Presses are noted by what they ran ([`pressed`]); a pad asks whether what it runs
//! was pressed just now ([`lit`], [`slot_lit`]). Kept in egui's memory, so any pad
//! drawn anywhere can ask.

use std::time::{Duration, Instant};

use earshot_engine::DeckId;

use crate::core::bus::{Control, DeckControl};

/// How long a pressed pad stays lit.
pub const FLASH: Duration = Duration::from_millis(180);

/// What a press of `c` with `value` is remembered by: the control, and for a beat
/// jump (one control, a pad each way and length) its value too.
fn key(deck: DeckId, c: DeckControl, value: f64) -> egui::Id {
    let value = match c {
        DeckControl::BeatJump => value.to_bits(),
        _ => 0,
    };
    egui::Id::new(("pad-flash", deck.index(), format!("{c:?}"), value))
}

fn slot_key(slot: usize) -> egui::Id {
    egui::Id::new(("pad-flash-slot", slot))
}

/// A button was pressed that runs `control` with `value`: the pads that do the same
/// flash. Only pads' controls are noted.
pub fn pressed(ctx: &egui::Context, control: Control, value: f64) {
    let id = match control {
        Control::Deck(deck, c) if is_pad(c) => key(deck, c, value),
        Control::Sampler(slot, _) => slot_key(slot.index()),
        _ => return,
    };
    ctx.data_mut(|d| d.insert_temp(id, Instant::now()));
    ctx.request_repaint();
}

/// What a performance pad can run.
fn is_pad(c: DeckControl) -> bool {
    matches!(
        c,
        DeckControl::Hotcue(_)
            | DeckControl::HotcueClear(_)
            | DeckControl::BeatLoop(_)
            | DeckControl::BeatJump
            | DeckControl::JumpBack
            | DeckControl::JumpForward
            | DeckControl::LoopHalve
            | DeckControl::LoopDouble
            | DeckControl::ModePad { .. }
    )
}

/// Whether the pad that runs `c` with `value` on `deck` should show lit now.
pub fn lit(ctx: &egui::Context, deck: DeckId, c: DeckControl, value: f64) -> bool {
    recent(ctx, key(deck, c, value))
}

/// Sampler slot `slot`'s pad was clicked.
pub fn slot_pressed(ctx: &egui::Context, slot: usize) {
    ctx.data_mut(|d| d.insert_temp(slot_key(slot), Instant::now()));
    ctx.request_repaint();
}

/// Whether sampler slot `slot`'s pad should show lit now.
pub fn slot_lit(ctx: &egui::Context, slot: usize) -> bool {
    recent(ctx, slot_key(slot))
}

fn recent(ctx: &egui::Context, id: egui::Id) -> bool {
    let Some(at) = ctx.data(|d| d.get_temp::<Instant>(id)) else {
        return false;
    };
    let age = at.elapsed();
    if age >= FLASH {
        ctx.data_mut(|d| d.remove::<Instant>(id));
        return false;
    }
    // Drawn again when it goes out.
    ctx.request_repaint_after(FLASH - age);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use earshot_engine::SampleSlot;

    #[test]
    fn a_pressed_pad_lights_for_a_moment() {
        let ctx = egui::Context::default();
        let d = DeckId::new(0).unwrap();
        let jump = DeckControl::BeatJump;
        pressed(&ctx, Control::Deck(d, jump), -2.0);
        assert!(lit(&ctx, d, jump, -2.0));
        assert!(!lit(&ctx, d, jump, 2.0), "the other way's pad");
        assert!(
            !lit(&ctx, DeckId::new(1).unwrap(), jump, -2.0),
            "another deck's"
        );
        // A hot cue's press value doesn't matter.
        pressed(&ctx, Control::Deck(d, DeckControl::Hotcue(2)), 3.0);
        assert!(lit(&ctx, d, DeckControl::Hotcue(2), 1.0));
        // Not a pad: nothing.
        pressed(&ctx, Control::Deck(d, DeckControl::Play), 1.0);
        assert!(!lit(&ctx, d, DeckControl::Play, 1.0));
        pressed(
            &ctx,
            Control::Sampler(
                SampleSlot::new(9).unwrap(),
                crate::core::bus::SamplerControl::Play,
            ),
            1.0,
        );
        assert!(slot_lit(&ctx, 9));
        std::thread::sleep(FLASH);
        assert!(!lit(&ctx, d, jump, -2.0), "and goes out");
        assert!(!slot_lit(&ctx, 9));
    }
}
