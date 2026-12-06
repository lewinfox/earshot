//! The Camelot pane: the wheel of keys in their colours, the reference track's key
//! marked and the harmonic moves from it highlighted (`core::suggest::Move`, named
//! on hover). Master / A / B / Selected picks the reference, as in Suggestions (each
//! pane has its own). A click on a key picks only it; Ctrl (or Cmd) + click adds a
//! key or takes it out. "BPM within ±5%" adds the reference's tempo range (the range
//! is the one Suggestions use, and can be changed in either pane).
//!
//! What it outputs is [`CamelotUi::filters`]: the picked keys and the BPM range, for
//! whichever track list it's beside (the library's, while the pane is open).

use std::collections::BTreeSet;
use std::f32::consts::TAU;

use egui::{Color32, Mesh, Pos2, RichText, Sense, Shape, Stroke, Ui, vec2};

use super::filters::{Condition, Filters};
use super::suggest::{nothing, range_drag, reference_line, source_picker};
use super::table::Filter;
use crate::core::command::Command;
use crate::core::history::{DeckNow, RefSource, RefTrack};
use crate::core::keys::{Camelot, key_name, musical_name};
use crate::core::query::Field;
use crate::core::suggest::{BPM_RANGE, Move};
use crate::core::track::TrackId;
use crate::core::view::{PaneFilter, ViewCmd};
use crate::ui::panels::CoreView;
use crate::ui::theme::THEME;
use crate::ui::util::key_colour;

/// The rings, as shares of the wheel's radius: major (B) outside, minor (A) inside,
/// the middle for the playing key.
const OUTER: f32 = 1.0;
const MIDDLE: f32 = 0.68;
const INNER: f32 = 0.38;

/// A key that's neither the playing one nor a move from it, while a track plays.
const DIM: f32 = 0.3;

pub struct CamelotUi {
    /// Which track the wheel is about.
    pub source: RefSource,
    /// That track: its key and tempo, as it's playing.
    pub reference: Option<RefTrack>,
    /// The keys picked on the wheel (none: any key).
    pub keys: BTreeSet<Camelot>,
    /// Filter to the reference's BPM ± `range`.
    pub bpm_range: bool,
    /// How far from the reference's BPM, as a fraction (`CoreView::bpm_range`).
    pub range: f64,
    /// Where the wheel was last drawn: its centre and radius.
    pub wheel: Option<(Pos2, f32)>,
}

impl Default for CamelotUi {
    fn default() -> Self {
        CamelotUi {
            source: RefSource::default(),
            reference: None,
            keys: BTreeSet::new(),
            bpm_range: false,
            range: BPM_RANGE,
            wheel: None,
        }
    }
}

impl CamelotUi {
    /// Where key `k` was last drawn on screen (the middle of its segment).
    #[cfg(test)]
    pub fn key_pos(&self, k: Camelot) -> Option<Pos2> {
        let (centre, radius) = self.wheel?;
        let (r0, r1) = Wheel::ring(k.minor);
        Some(Wheel { centre, radius }.at(Wheel::angle(k.n), (r0 + r1) / 2.0))
    }
}

impl CamelotUi {
    /// The reference, as `source` picks it from the decks and Prepare's player, or
    /// `selected`.
    pub fn refresh(
        &mut self,
        v: &CoreView,
        decks: &[DeckNow],
        selected: Option<TrackId>,
        flow_card: Option<TrackId>,
    ) {
        self.reference = v
            .history
            .reference(v.lib, self.source, decks, selected, flow_card);
        self.range = v.bpm_range;
    }

    /// The BPM range to filter by, as typed in a BPM filter: the reference's tempo
    /// ± `range`, widened to whole BPMs.
    pub fn bpm_filter(&self) -> Option<String> {
        let b = self.reference.as_ref()?.bpm.filter(|b| *b > 0.0)?;
        // To a thousandth first, so 120 × 1.1 (132.00000000000003) stays 132.
        let tidy = |x: f64| (x * 1000.0).round() / 1000.0;
        Some(format!(
            "{}-{}",
            tidy(b * (1.0 - self.range)).floor(),
            tidy(b * (1.0 + self.range)).ceil()
        ))
    }

    /// What the pane filters a track list by: the picked keys, and the reference's
    /// BPM range while "BPM within" is ticked.
    pub fn filters(&self) -> Filters {
        let mut all = vec![];
        if !self.keys.is_empty() {
            let keys = Filter::Keys(self.keys.clone());
            if let Ok(expr) = keys.expr(Field::Key) {
                all.push(Condition {
                    label: format!("Key {}", keys.summary()),
                    expr,
                    owner: PaneFilter::CamelotKeys,
                });
            }
        }
        if let Some(r) = self.bpm_filter().filter(|_| self.bpm_range)
            && let Ok(expr) = Filter::Text(r.clone()).expr(Field::Bpm)
        {
            all.push(Condition {
                label: format!("BPM {r}"),
                expr,
                owner: PaneFilter::CamelotBpm,
            });
        }
        Filters(all)
    }

    /// Let go of one of its filters (its chip clicked).
    pub fn clear(&mut self, f: PaneFilter) {
        match f {
            PaneFilter::CamelotKeys => self.keys.clear(),
            PaneFilter::CamelotBpm => self.bpm_range = false,
        }
    }

    /// The pane: the reference, "BPM within" and the wheel.
    pub fn show(&mut self, ui: &mut Ui, v: &CoreView, out: &mut Vec<Command>) {
        self.range = v.bpm_range;
        let reference = self.reference;
        let playing = reference.as_ref().and_then(|r| r.key);
        ui.horizontal(|ui| source_picker(ui, &mut self.source, v.decks));
        ui.horizontal(|ui| match &reference {
            None => {
                ui.label(RichText::new(nothing(self.source)).color(THEME.muted));
            }
            Some(r) => reference_line(ui, v, r),
        });
        ui.horizontal(|ui| {
            let tip = match self.bpm_filter() {
                Some(r) => format!("Show only tracks at {r} BPM"),
                None => "Show only tracks near this track's BPM".into(),
            };
            ui.checkbox(&mut self.bpm_range, "BPM within")
                .on_hover_text(tip);
            if let Some(p) = range_drag(ui, self.range) {
                out.push(ViewCmd::BpmRange(p).into());
            }
            if !self.keys.is_empty() && ui.button("Clear keys").clicked() {
                self.keys.clear();
            }
        });

        let size = ui.available_width().min(ui.available_height()).max(120.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), size), Sense::click());
        let wheel = Wheel {
            centre: rect.center(),
            radius: size / 2.0 - 4.0,
        };
        self.wheel = Some((wheel.centre, wheel.radius));
        let picked = self.keys.clone();
        let hovered = resp.hover_pos().and_then(|p| wheel.key_at(p));
        wheel.paint(ui, playing, &picked, hovered);

        if let Some(k) = hovered {
            let mut tip = format!("{}  {}", key_name(k), musical_name(k));
            if let Some(m) = playing.map(|p| Move::between(p, k)) {
                tip += &format!("\n{}", m.describe());
            }
            tip += "\nClick: only this key. Ctrl+click: add or take out.";
            resp.clone().on_hover_text_at_pointer(tip);
        }
        if resp.clicked()
            && let Some(k) = hovered
        {
            let mods = ui.input(|i| i.modifiers);
            self.keys = click(picked, k, mods.ctrl || mods.command);
        }
    }
}

/// The keys picked after a click on `k`: only it (or none, if it was the only one);
/// with Ctrl, it's added or taken out.
pub fn click(mut picked: BTreeSet<Camelot>, k: Camelot, toggle: bool) -> BTreeSet<Camelot> {
    if toggle {
        if !picked.remove(&k) {
            picked.insert(k);
        }
        picked
    } else if picked.len() == 1 && picked.contains(&k) {
        BTreeSet::new()
    } else {
        BTreeSet::from([k])
    }
}

/// The wheel on screen, read like a clock: 12 at the top, 1 at one o'clock.
struct Wheel {
    centre: Pos2,
    radius: f32,
}

impl Wheel {
    fn at(&self, angle: f32, r: f32) -> Pos2 {
        self.centre + self.radius * r * vec2(angle.sin(), -angle.cos())
    }

    /// The middle of key `n`'s segment, as an angle (clockwise from the top).
    fn angle(n: u8) -> f32 {
        (n % 12) as f32 / 12.0 * TAU
    }

    /// Its ring's inner and outer edge.
    fn ring(minor: bool) -> (f32, f32) {
        if minor {
            (INNER, MIDDLE)
        } else {
            (MIDDLE, OUTER)
        }
    }

    /// The key under a point, if any.
    fn key_at(&self, p: Pos2) -> Option<Camelot> {
        let d = p - self.centre;
        let r = d.length() / self.radius;
        let minor = match r {
            r if (INNER..MIDDLE).contains(&r) => true,
            r if (MIDDLE..=OUTER).contains(&r) => false,
            _ => return None,
        };
        let angle = d.x.atan2(-d.y).rem_euclid(TAU);
        let n = match ((angle / TAU * 12.0).round() as u8) % 12 {
            0 => 12,
            n => n,
        };
        Some(Camelot { n, minor })
    }

    /// A segment's outline, inset by `inset` points all round.
    fn outline(&self, k: Camelot, inset: f32) -> Vec<Pos2> {
        let (r0, r1) = Self::ring(k.minor);
        let (r0, r1) = (r0 + inset / self.radius, r1 - inset / self.radius);
        let half = TAU / 24.0 - inset / (self.radius * r1).max(1.0);
        let mid = Self::angle(k.n);
        let steps = 10;
        let arc = |r: f32, rev: bool| {
            (0..=steps)
                .map(move |i| {
                    let i = if rev { steps - i } else { i };
                    mid - half + 2.0 * half * i as f32 / steps as f32
                })
                .map(move |a| (a, r))
        };
        arc(r1, false)
            .chain(arc(r0, true))
            .map(|(a, r)| self.at(a, r))
            .collect()
    }

    fn fill(&self, ui: &Ui, k: Camelot, colour: Color32) {
        let (r0, r1) = Self::ring(k.minor);
        let (mid, half, steps) = (Self::angle(k.n), TAU / 24.0, 10);
        let mut mesh = Mesh::default();
        for i in 0..=steps {
            let a = mid - half + 2.0 * half * i as f32 / steps as f32;
            mesh.colored_vertex(self.at(a, r0), colour);
            mesh.colored_vertex(self.at(a, r1), colour);
            if i > 0 {
                let j = 2 * i as u32;
                mesh.add_triangle(j - 2, j - 1, j);
                mesh.add_triangle(j - 1, j + 1, j);
            }
        }
        ui.painter().add(Shape::mesh(mesh));
    }

    fn paint(
        &self,
        ui: &Ui,
        playing: Option<Camelot>,
        picked: &BTreeSet<Camelot>,
        hovered: Option<Camelot>,
    ) {
        let painter = ui.painter();
        let keys = (1..=12u8).flat_map(|n| [true, false].map(|minor| Camelot { n, minor }));
        for k in keys {
            let mv = playing.map(|p| Move::between(p, k));
            let lit = mv.is_none_or(|m| m != Move::Clash) || picked.contains(&k);
            let mut colour = key_colour(k);
            if !lit {
                colour = colour.gamma_multiply(DIM);
            }
            if hovered == Some(k) {
                colour = colour.gamma_multiply(1.15);
            }
            self.fill(ui, k, colour);
            painter.add(Shape::closed_line(
                self.outline(k, 0.0),
                Stroke::new(1.0_f32, THEME.panel),
            ));
            // Its name, and the move to it from the playing key.
            let (r0, r1) = Self::ring(k.minor);
            let centre = self.at(Self::angle(k.n), (r0 + r1) / 2.0);
            let ink = if lit {
                Color32::from_black_alpha(220)
            } else {
                Color32::from_black_alpha(140)
            };
            let label = match mv {
                Some(m) if m != Move::Clash && m != Move::Same => Some(m.label()),
                _ => None,
            };
            let name_at = if label.is_some() {
                centre - vec2(0.0, 6.0)
            } else {
                centre
            };
            painter.text(
                name_at,
                egui::Align2::CENTER_CENTER,
                key_name(k),
                egui::FontId::proportional(12.0),
                ink,
            );
            if let Some(l) = label {
                painter.text(
                    centre + vec2(0.0, 7.0),
                    egui::Align2::CENTER_CENTER,
                    l,
                    egui::FontId::proportional(9.0),
                    ink,
                );
            }
        }
        // The keys filtered by, then the playing one, outlined.
        for k in picked {
            painter.add(Shape::closed_line(
                self.outline(*k, 1.5),
                Stroke::new(3.0_f32, THEME.accent),
            ));
        }
        if let Some(p) = playing {
            painter.add(Shape::closed_line(
                self.outline(p, if picked.contains(&p) { 4.5 } else { 1.5 }),
                Stroke::new(2.5_f32, Color32::WHITE),
            ));
        }
        // The middle: the playing key.
        let text = playing.map_or("–".to_string(), key_name);
        painter.circle_filled(
            self.centre,
            self.radius * INNER - 2.0,
            playing.map_or(THEME.panel, |p| key_colour(p).gamma_multiply(0.25)),
        );
        painter.text(
            self.centre,
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional((self.radius * 0.16).clamp(14.0, 28.0)),
            THEME.text,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::keys::parse_key;
    use egui::pos2;

    fn k(s: &str) -> Camelot {
        parse_key(s).unwrap()
    }

    /// A click picks just that key, or lets it go if it was the only one; Ctrl+click
    /// adds or takes out.
    #[test]
    fn clicks() {
        let set = |keys: &[&str]| keys.iter().map(|s| k(s)).collect::<BTreeSet<_>>();
        assert_eq!(click(set(&[]), k("8A"), false), set(&["8A"]));
        assert_eq!(click(set(&["3B", "4A"]), k("8A"), false), set(&["8A"]));
        assert_eq!(click(set(&["8A"]), k("8A"), false), set(&[]));
        assert_eq!(click(set(&["8A"]), k("9A"), true), set(&["8A", "9A"]));
        assert_eq!(click(set(&["8A", "9A"]), k("8A"), true), set(&["9A"]));
    }

    /// The key under a point: 12 at the top, round clockwise, minor inside.
    #[test]
    fn keys_on_the_wheel() {
        let w = Wheel {
            centre: pos2(100.0, 100.0),
            radius: 100.0,
        };
        assert_eq!(w.key_at(pos2(100.0, 5.0)), Some(k("12B")));
        assert_eq!(w.key_at(pos2(100.0, 50.0)), Some(k("12A")));
        assert_eq!(w.key_at(pos2(195.0, 100.0)), Some(k("3B")));
        assert_eq!(w.key_at(pos2(100.0, 150.0)), Some(k("6A")));
        assert_eq!(w.key_at(pos2(5.0, 100.0)), Some(k("9B")));
        // Each key's own middle is that key.
        for n in 1..=12 {
            for minor in [true, false] {
                let key = Camelot { n, minor };
                let (r0, r1) = Wheel::ring(minor);
                let at = w.at(Wheel::angle(n), (r0 + r1) / 2.0);
                assert_eq!(w.key_at(at), Some(key));
            }
        }
        assert_eq!(w.key_at(pos2(100.0, 100.0)), None, "the middle");
        assert_eq!(w.key_at(pos2(0.0, 0.0)), None, "outside");
    }

    /// Its filters: the picked keys, and the reference's BPM range while the box is
    /// ticked (following the reference's tempo and the range); each clears alone.
    #[test]
    fn its_filters_are_the_keys_and_the_bpm_range() {
        let mut c = CamelotUi {
            reference: Some(RefTrack {
                id: 1,
                bpm: Some(125.0),
                key: parse_key("8A"),
                energy: None,
                deck: Some(0),
                playing: true,
            }),
            range: 0.10,
            ..Default::default()
        };
        let labels =
            |c: &CamelotUi| -> Vec<String> { c.filters().0.into_iter().map(|f| f.label).collect() };
        assert!(c.filters().is_empty());
        c.bpm_range = true;
        assert_eq!(labels(&c), ["BPM 112-138"]);
        for (bpm, range) in [(130.0, "117-143"), (120.0, "108-132"), (124.3, "111-137")] {
            c.reference.as_mut().unwrap().bpm = Some(bpm);
            assert_eq!(labels(&c), [format!("BPM {range}")], "{bpm}");
        }
        // ±5 %, the default.
        c.range = BPM_RANGE;
        c.reference.as_mut().unwrap().bpm = Some(125.0);
        assert_eq!(labels(&c), ["BPM 118-132"]);
        c.keys = [parse_key("8A").unwrap(), parse_key("9A").unwrap()].into();
        assert_eq!(labels(&c), ["Key 8A or 9A", "BPM 118-132"]);
        c.clear(PaneFilter::CamelotBpm);
        assert_eq!(labels(&c), ["Key 8A or 9A"]);
        c.clear(PaneFilter::CamelotKeys);
        assert!(c.filters().is_empty());
    }
}
