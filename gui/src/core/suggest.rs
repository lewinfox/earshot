//! "What could I play next?" Score every candidate against a reference (the selected
//! track, or the playing deck at its actual pitch) and keep the breakdown for display.
//!
//! A [`Scorer`] is a list of weighted [`Feature`]s. A feature that can't tell (a key
//! or BPM is unknown) returns `None`, and its weight is shared among the others, so a
//! track isn't scored on a made-up middling value. Vibe (sound-alike embeddings) will
//! be another feature; until then it simply isn't in the list.

use std::collections::HashSet;

use super::keys::{Camelot, transpose};

/// A tempo change bigger than this (6 %) scores zero.
pub const TEMPO_TOLERANCE: f64 = 0.06;

/// The default BPM range (5 %; the user can change it): only tracks within this of
/// the reference's BPM are suggested, at half or double time too. A track whose BPM
/// isn't known isn't, unless the reference's isn't either.
pub const BPM_RANGE: f64 = 0.05;

/// Multiplies the total when the tempo is too far to mix without a big pitch change.
const UNMIXABLE: f64 = 0.3;
/// Multiplies the total for a track already played this session.
const PLAYED: f64 = 0.2;

/// Desired energy change after the reference. (The UI asks only for `Hold`: the energy
/// measured so far is a stand-in, too rough to choose by.)
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Direction {
    Drop,
    #[default]
    Hold,
    Build,
}

impl Direction {
    pub fn delta(self) -> f32 {
        match self {
            Direction::Drop => -0.15,
            Direction::Hold => 0.0,
            Direction::Build => 0.15,
        }
    }
}

/// What a scored track needs to know about itself.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub id: i64,
    pub bpm: Option<f64>,
    pub key: Option<Camelot>,
    /// Ranked across the library, 0..1. `None`: not measured (another library's
    /// track), so it's scored on BPM and key.
    pub energy: Option<f32>,
}

pub struct Reference<'a> {
    pub id: i64,
    /// Effective BPM: what the deck is actually playing at.
    pub bpm: Option<f64>,
    /// Effective key: shifted by the tempo fader unless the deck has keylock on.
    pub key: Option<Camelot>,
    pub energy: Option<f32>,
    pub direction: Direction,
    /// Tracks already played this session score lower.
    pub played: &'a HashSet<i64>,
    /// Tracks never to suggest (say, the ones already in the Flow being built).
    pub exclude: &'a HashSet<i64>,
    /// How far from `bpm` a track may be to be suggested, as a fraction (0.05 is
    /// ±5 %), or half or double that.
    pub bpm_range: f64,
}

/// One part of a score.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: &'static str,
    /// 0..1, or `None` when this feature couldn't tell.
    pub score: Option<f64>,
    /// Its share of the total: its weight over the weights of the parts that scored.
    pub share: f64,
}

#[derive(Clone, Debug)]
pub struct Scored {
    pub id: i64,
    pub total: f64,
    /// Every feature, in the scorer's order.
    pub parts: Vec<Part>,
    /// Candidate tempo after half/double-time matching, as a change from the reference.
    pub tempo_change: Option<f64>,
    /// The Camelot move from the reference's key to its key, if both are known.
    pub mix: Option<Move>,
}

/// A move round the Camelot wheel from one key to the next: the harmonic mixes
/// (`https://mixedinkey.com/workflows/how-to-use-the-camelot-wheel/`). The first four
/// are safe; Boost, Jaws and Pay attention are bolder, for now and then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// 8A → 8A.
    Same,
    /// 8A → 9A.
    Up,
    /// 8A → 7A.
    Down,
    /// 8A → 8B: minor to major (or back), same number.
    Across,
    /// 8A → 10A: an energy boost.
    Boost,
    /// 8A → 3A, -5: the "Jaws" mix, a surprise that gets attention.
    Jaws,
    /// 8A → 5A, -3: the "Pay attention" mix, a change of mood.
    PayAttention,
    /// None of those: the keys clash.
    Clash,
}

impl Move {
    pub fn between(from: Camelot, to: Camelot) -> Move {
        let steps = (to.n as i32 - from.n as i32).rem_euclid(12);
        match (from.minor == to.minor, steps) {
            (true, 0) => Move::Same,
            (true, 1) => Move::Up,
            (true, 11) => Move::Down,
            (false, 0) => Move::Across,
            (true, 2) => Move::Boost,
            (true, 7) => Move::Jaws,
            (true, 9) => Move::PayAttention,
            _ => Move::Clash,
        }
    }

    /// How well it mixes, 0..1.
    pub fn score(self) -> f64 {
        match self {
            Move::Same => 1.0,
            Move::Up | Move::Down => 0.9,
            Move::Across => 0.85,
            Move::Boost => 0.5,
            Move::Jaws => 0.35,
            Move::PayAttention => 0.3,
            Move::Clash => 0.0,
        }
    }

    /// One of the four safe moves.
    pub fn safe(self) -> bool {
        matches!(self, Move::Same | Move::Up | Move::Down | Move::Across)
    }

    /// Short, for a table cell.
    pub fn label(self) -> &'static str {
        match self {
            Move::Same => "Same",
            Move::Up => "+1",
            Move::Down => "−1",
            Move::Across => "A↔B",
            Move::Boost => "+2 Boost",
            Move::Jaws => "−5 Jaws",
            Move::PayAttention => "−3",
            Move::Clash => "Clash",
        }
    }

    /// What it is, for a tooltip.
    pub fn describe(self) -> &'static str {
        match self {
            Move::Same => "The same key: the smoothest mix",
            Move::Up => "One up the Camelot wheel: a smooth mix",
            Move::Down => "One down the Camelot wheel: a smooth mix",
            Move::Across => "Between minor and major, same number: a smooth change of mood",
            Move::Boost => "Energy boost (+2): a lift, best now and then",
            Move::Jaws => "Jaws mix (−5): a surprise that grabs attention, use sparingly",
            Move::PayAttention => "Pay attention mix (−3): a deliberate change, use sparingly",
            Move::Clash => "Not a harmonic mix: the keys clash",
        }
    }
}

impl Scored {
    /// One part's score, by feature name.
    #[cfg(test)]
    pub fn part(&self, name: &str) -> Option<f64> {
        self.parts.iter().find(|p| p.name == name)?.score
    }
}

/// One thing a good next track has in common with the reference.
pub trait Feature: Send + Sync {
    fn name(&self) -> &'static str;
    /// 0..1, or `None` when either track lacks what this needs.
    fn score(&self, r: &Reference, c: &Candidate) -> Option<f64>;
}

/// Harmonic mixing on the Camelot wheel.
pub struct Key;
/// Within [`TEMPO_TOLERANCE`], allowing half and double time.
pub struct Tempo;
/// Energy moving the way the [`Direction`] asks.
pub struct Energy;

impl Feature for Key {
    fn name(&self) -> &'static str {
        "key"
    }
    fn score(&self, r: &Reference, c: &Candidate) -> Option<f64> {
        Some(key_score(r.key?, c.key?))
    }
}

impl Feature for Tempo {
    fn name(&self) -> &'static str {
        "tempo"
    }
    fn score(&self, r: &Reference, c: &Candidate) -> Option<f64> {
        let ch = change(r, c)?;
        Some((1.0 - ch.abs() / TEMPO_TOLERANCE).max(0.0))
    }
}

impl Feature for Energy {
    fn name(&self) -> &'static str {
        "energy"
    }
    fn score(&self, r: &Reference, c: &Candidate) -> Option<f64> {
        let off = (c.energy? - r.energy? - r.direction.delta()).abs() as f64;
        Some((1.0 - off * 3.0).max(0.0))
    }
}

fn change(r: &Reference, c: &Candidate) -> Option<f64> {
    match (r.bpm, c.bpm) {
        (Some(rb), Some(cb)) if rb > 0.0 && cb > 0.0 => Some(tempo_change(rb, cb)),
        _ => None,
    }
}

/// Weighted features, then two penalties: a tempo too far to mix, and a track already
/// played this session.
pub struct Scorer {
    pub features: Vec<(Box<dyn Feature>, f64)>,
}

impl Default for Scorer {
    fn default() -> Self {
        Scorer {
            features: vec![
                (Box::new(Key), 0.35),
                (Box::new(Tempo), 0.3),
                (Box::new(Energy), 0.1),
            ],
        }
    }
}

impl Scorer {
    pub fn score(&self, r: &Reference, c: &Candidate) -> Scored {
        let scores: Vec<Option<f64>> = self.features.iter().map(|(f, _)| f.score(r, c)).collect();
        let known: f64 = self
            .features
            .iter()
            .zip(&scores)
            .filter(|(_, s)| s.is_some())
            .map(|((_, w), _)| w)
            .sum();
        let parts: Vec<Part> = self
            .features
            .iter()
            .zip(scores)
            .map(|((f, w), score)| Part {
                name: f.name(),
                score,
                share: if score.is_some() && known > 0.0 {
                    w / known
                } else {
                    0.0
                },
            })
            .collect();
        let mut total: f64 = parts.iter().map(|p| p.share * p.score.unwrap_or(0.0)).sum();
        if parts
            .iter()
            .any(|p| p.name == "tempo" && p.score == Some(0.0))
        {
            total *= UNMIXABLE;
        }
        if r.played.contains(&c.id) {
            total *= PLAYED;
        }
        Scored {
            id: c.id,
            total,
            parts,
            tempo_change: change(r, c),
            mix: r.key.zip(c.key).map(|(a, b)| Move::between(a, b)),
        }
    }

    /// The best `n` candidates, best first, leaving out the reference itself,
    /// anything it excludes and anything outside its BPM range.
    pub fn suggest(&self, r: &Reference, cands: &[Candidate], n: usize) -> Vec<Scored> {
        let in_range = |c: &Candidate| match r.bpm.filter(|b| *b > 0.0) {
            None => true,
            Some(_) => change(r, c).is_some_and(|ch| ch.abs() <= r.bpm_range + 1e-9),
        };
        let mut out: Vec<Scored> = cands
            .iter()
            .filter(|c| c.id != r.id && !r.exclude.contains(&c.id) && in_range(c))
            .map(|c| self.score(r, c))
            .collect();
        out.sort_by(|a, b| b.total.total_cmp(&a.total));
        out.truncate(n);
        out
    }
}

/// The best `n` candidates by the default [`Scorer`].
pub fn suggest(r: &Reference, cands: &[Candidate], n: usize) -> Vec<Scored> {
    Scorer::default().suggest(r, cands, n)
}

/// How well a mix from key `a` to key `b` goes: by its [`Move`].
pub fn key_score(a: Camelot, b: Camelot) -> f64 {
    Move::between(a, b).score()
}

/// Fractional tempo change to reach `cand` from `reference`, allowing half/double time.
pub fn tempo_change(reference: f64, cand: f64) -> f64 {
    [cand, cand * 2.0, cand / 2.0]
        .into_iter()
        .map(|c| c / reference - 1.0)
        .min_by(|a, b| a.abs().total_cmp(&b.abs()))
        .unwrap()
}

/// Effective key of a deck: pitching by `speed` without key lock moves the key.
pub fn effective_key(key: Option<Camelot>, speed: f64) -> Option<Camelot> {
    let semis = if speed > 0.0 {
        (12.0 * speed.log2()).round() as i32
    } else {
        0
    };
    key.map(|k| transpose(k, semis))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::keys::parse_key;

    fn cand(id: i64, bpm: f64, key: &str, energy: f32) -> Candidate {
        Candidate {
            id,
            bpm: Some(bpm),
            key: parse_key(key),
            energy: Some(energy),
        }
    }

    fn reference<'a>(played: &'a HashSet<i64>, exclude: &'a HashSet<i64>) -> Reference<'a> {
        Reference {
            id: 0,
            bpm: Some(125.0),
            key: parse_key("8A"),
            energy: Some(0.5),
            direction: Direction::Build,
            played,
            exclude,
            bpm_range: 0.10,
        }
    }

    #[test]
    fn a_track_without_energy_is_scored_on_bpm_and_key() {
        let (played, exclude) = (HashSet::new(), HashSet::new());
        let r = reference(&played, &exclude);
        let unmeasured = Candidate {
            energy: None,
            ..cand(1, 125.0, "8A", 0.0)
        };
        let s = suggest(&r, &[unmeasured], 1);
        assert_eq!(s[0].part("energy"), None);
        assert!(
            (s[0].total - 1.0).abs() < 1e-9,
            "a perfect BPM and key: {}",
            s[0].total
        );
    }

    #[test]
    fn keys() {
        let k = |s| parse_key(s).unwrap();
        assert_eq!(key_score(k("8A"), k("8A")), 1.0);
        assert_eq!(key_score(k("8A"), k("9A")), 0.9);
        assert_eq!(key_score(k("8A"), k("8B")), 0.85);
        assert_eq!(key_score(k("8A"), k("10A")), 0.5);
        assert_eq!(key_score(k("8A"), k("3A")), 0.35); // Jaws
        assert_eq!(key_score(k("8A"), k("2A")), 0.0);
    }

    /// The moves round the wheel, which way they go mattering for the bold ones.
    #[test]
    fn moves() {
        let m = |a, b| Move::between(parse_key(a).unwrap(), parse_key(b).unwrap());
        assert_eq!(m("3A", "3A"), Move::Same);
        assert_eq!(m("3A", "4A"), Move::Up);
        assert_eq!(m("3A", "2A"), Move::Down);
        assert_eq!(m("12B", "1B"), Move::Up, "round past 12");
        assert_eq!(m("1A", "12A"), Move::Down);
        assert_eq!(m("3A", "3B"), Move::Across);
        assert_eq!(m("3B", "3A"), Move::Across);
        assert_eq!(m("3A", "5A"), Move::Boost);
        assert_eq!(m("3A", "1A"), Move::Clash, "-2 isn't a boost");
        assert_eq!(m("8A", "3A"), Move::Jaws);
        assert_eq!(m("2A", "9A"), Move::Jaws, "-5 round past 1");
        assert_eq!(m("8A", "1A"), Move::Clash, "+5 isn't Jaws");
        assert_eq!(m("8A", "5A"), Move::PayAttention);
        assert_eq!(m("8A", "9B"), Move::Clash, "no diagonals");
    }

    #[test]
    fn half_and_double_time() {
        assert!((tempo_change(128.0, 64.0)).abs() < 1e-9);
        assert!((tempo_change(87.0, 174.0)).abs() < 1e-9);
        assert!((tempo_change(125.0, 126.25) - 0.01).abs() < 1e-9);
    }

    #[test]
    fn pitch_moves_the_key() {
        let am = parse_key("8A");
        assert_eq!(effective_key(am, 1.0), am);
        assert_eq!(effective_key(am, 2f64.powf(1.0 / 12.0)), parse_key("3A"));
        assert_eq!(effective_key(am, 1.02), am); // +2 % rounds to no change
    }

    #[test]
    fn ranking() {
        let (played, none) = (HashSet::from([4]), HashSet::new());
        let r = reference(&played, &none);
        let cands = [
            cand(0, 125.0, "8A", 0.5),  // the reference itself
            cand(1, 125.0, "8A", 0.65), // same key, a bit more energy
            cand(2, 125.0, "8A", 0.35), // same key, less energy
            cand(3, 134.0, "8A", 0.65), // in range, but too far to mix easily
            cand(4, 125.0, "8A", 0.65), // already played
            cand(5, 126.0, "2B", 0.65), // clashing key
        ];
        let ids: Vec<i64> = suggest(&r, &cands, 10).iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![1, 2, 5, 4, 3]);
    }

    /// Only tracks within 10 % of the reference's BPM, at half or double time too;
    /// one whose BPM isn't known only when the reference's isn't either.
    #[test]
    fn only_tracks_near_the_bpm_are_suggested() {
        let none = HashSet::new();
        let mut r = reference(&none, &none); // 125 BPM
        let unknown = Candidate {
            bpm: None,
            ..cand(7, 0.0, "8A", 0.5)
        };
        let cands = [
            cand(1, 137.5, "8A", 0.5), // +10 %
            cand(2, 112.5, "8A", 0.5), // -10 %
            cand(3, 138.0, "8A", 0.5), // just over
            cand(4, 66.0, "8A", 0.5),  // half time, +5.6 %
            cand(5, 250.0, "8A", 0.5), // double time
            cand(6, 100.0, "8A", 0.5), // -20 %
            unknown,
        ];
        let ids = |r: &Reference| {
            let mut ids: Vec<i64> = suggest(r, &cands, 10).iter().map(|s| s.id).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&r), vec![1, 2, 4, 5]);
        r.bpm = None;
        assert_eq!(ids(&r), vec![1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn a_missing_feature_shares_its_weight() {
        let none = HashSet::new();
        let r = reference(&none, &none);
        let mut c = cand(1, 125.0, "8A", 0.65);
        c.key = None;
        let s = Scorer::default().score(&r, &c);
        // No key: tempo and energy (both perfect) carry the whole score, rather than a
        // fixed middling key score dragging it down.
        assert_eq!(s.part("key"), None);
        assert!((s.total - 1.0).abs() < 1e-6, "{}", s.total);
        let shares: Vec<f64> = s.parts.iter().map(|p| p.share).collect();
        assert!((shares[1] - 0.3 / 0.4).abs() < 1e-9 && (shares[2] - 0.1 / 0.4).abs() < 1e-9);
        assert_eq!(shares[0], 0.0);
        // With every feature known, the shares are the weights over their sum.
        let full = Scorer::default().score(&r, &cand(2, 125.0, "8A", 0.65));
        assert!((full.parts[0].share - 0.35 / 0.75).abs() < 1e-9);
        assert!((full.total - 1.0).abs() < 1e-6);
    }

    #[test]
    fn excluded_tracks_are_left_out_not_penalised() {
        let (none, exclude) = (HashSet::new(), HashSet::from([1]));
        let r = reference(&none, &exclude);
        let cands = [cand(1, 125.0, "8A", 0.65), cand(2, 125.0, "8A", 0.65)];
        let ids: Vec<i64> = suggest(&r, &cands, 1).iter().map(|s| s.id).collect();
        // Track 1 would have tied for first; it's gone, so it can't crowd out track 2.
        assert_eq!(ids, vec![2]);
    }
}
