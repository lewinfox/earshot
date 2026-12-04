//! An effect as data: what [`super::Program`] is built from, and what's saved as
//! JSON. A patch is a chain of blocks (a delay, a gate, a filter…), each with its
//! parameters; a mix stage putting the chain's output (wet) together with the
//! original (dry); and the LEVEL/DEPTH knob's maps onto any of those parameters.
//!
//! ```json
//! {
//!   "name": "Echo",
//!   "info": "Repeats in time with the beat, each quieter and duller than the last.",
//!   "beats": { "default": 1, "min": 0.0625, "max": 16 },
//!   "mix": { "dry": 1, "trail": 1, "auto_level": 1, "headroom": 3 },
//!   "blocks": [{ "id": "delay", "kind": "delay", "params": { "feedback": 0.6 } }],
//!   "knob": [
//!     { "target": "mix.wet", "from": 0, "to": 1, "shape": { "out": 2 } },
//!     { "target": "delay.feedback", "from": 0.596, "to": 0.841 }
//!   ]
//! }
//! ```
//!
//! Anything left out takes its default, and a parameter that's no longer known is
//! dropped, so effects saved by an older or newer version still load.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::blocks::BlockKind;
use super::param::{KnobMap, MIX_PARAMS, ParamDef};
use super::{MAX_BEATS, MIN_BEATS};

/// The version of the format written now.
pub const PATCH_VERSION: u32 = 1;

/// The most blocks in one effect.
pub const MAX_BLOCKS: usize = 8;
/// The most knob maps in one effect.
pub const MAX_MAPS: usize = 16;

/// The unit's length (the ◀ ▶ buttons) for this effect: what it starts at, and how
/// short and long it goes. Pioneer's effects each have their own range (Reverb's is
/// short, a Flanger's cycle long).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BeatRange {
    pub default: f64,
    pub min: f64,
    pub max: f64,
}

impl Default for BeatRange {
    fn default() -> BeatRange {
        BeatRange {
            default: 1.0,
            min: MIN_BEATS,
            max: MAX_BEATS,
        }
    }
}

impl BeatRange {
    /// Kept within [`MIN_BEATS`]..[`MAX_BEATS`], in order, the default between.
    pub fn tidy(self) -> BeatRange {
        let ok = |v: f64, or: f64| {
            if v.is_finite() {
                v.clamp(MIN_BEATS, MAX_BEATS)
            } else {
                or
            }
        };
        let (a, b) = (ok(self.min, MIN_BEATS), ok(self.max, MAX_BEATS));
        let (min, max) = (a.min(b), a.max(b));
        BeatRange {
            min,
            max,
            default: ok(self.default, 1.0).clamp(min, max),
        }
    }

    pub fn clamp(&self, b: f64) -> f64 {
        b.clamp(self.min, self.max)
    }
}

/// One block of the chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockSpec {
    /// Its name within the effect, for knob maps to point at ("delay", "lfo2").
    pub id: String,
    pub kind: BlockKind,
    /// Its parameters by id; one left out is the kind's default.
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    /// Skipped: the sound passes it untouched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bypass: bool,
}

impl BlockSpec {
    /// A block of `kind` with every parameter at its default.
    pub fn new(id: impl Into<String>, kind: BlockKind) -> BlockSpec {
        BlockSpec {
            id: id.into(),
            kind,
            params: BTreeMap::new(),
            bypass: false,
        }
    }

    /// Its parameter `id`: as set, or the default.
    pub fn get(&self, id: &str) -> Option<f64> {
        let def = self.kind.params().iter().find(|p| p.id == id)?;
        Some(def.clamp(self.params.get(id).copied().unwrap_or(def.default)))
    }

    /// Every parameter's value, in the kind's order.
    pub fn values(&self) -> Vec<f64> {
        values(self.kind.params(), &self.params)
    }
}

/// Each of `defs`' values from `set`, in order, within range.
pub(crate) fn values(defs: &[ParamDef], set: &BTreeMap<String, f64>) -> Vec<f64> {
    defs.iter()
        .map(|d| d.clamp(set.get(d.id).copied().unwrap_or(d.default)))
        .collect()
}

/// An effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Patch {
    #[serde(default = "version")]
    pub version: u32,
    pub name: String,
    /// What it does and how to use it, for the effect list and the lab.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info: String,
    /// What the LEVEL/DEPTH knob does here, in a few words ("Echo level and
    /// feedback").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub knob_info: String,
    /// Where it's listed ("Beat FX", "Color FX"): effects are grouped by it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default)]
    pub beats: BeatRange,
    /// The mix stage's parameters by id ([`MIX_PARAMS`]).
    #[serde(default)]
    pub mix: BTreeMap<String, f64>,
    #[serde(default)]
    pub blocks: Vec<BlockSpec>,
    #[serde(default)]
    pub knob: Vec<KnobMap>,
}

fn version() -> u32 {
    PATCH_VERSION
}

/// Where a knob map points, once checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The mix stage's parameter, by index into [`MIX_PARAMS`].
    Mix(usize),
    /// Block (by position), parameter (by index into its kind's list).
    Block(usize, usize),
}

impl Patch {
    /// An empty effect called `name`: dry through, nothing in the chain.
    pub fn new(name: impl Into<String>) -> Patch {
        Patch {
            version: PATCH_VERSION,
            name: name.into(),
            info: String::new(),
            knob_info: String::new(),
            group: String::new(),
            beats: BeatRange::default(),
            mix: BTreeMap::new(),
            blocks: vec![],
            knob: vec![],
        }
    }

    /// Read from JSON.
    pub fn from_json(s: &str) -> Result<Patch, String> {
        let p: Patch = serde_json::from_str(s).map_err(|e| e.to_string())?;
        p.check()?;
        Ok(p)
    }

    /// As JSON, laid out to read and edit by hand.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// The mix stage's values, in [`MIX_PARAMS`]' order.
    pub fn mix_values(&self) -> Vec<f64> {
        values(&MIX_PARAMS, &self.mix)
    }

    /// The mix stage's parameter `id`: as set, or the default.
    pub fn mix_get(&self, id: &str) -> Option<f64> {
        let i = MIX_PARAMS.iter().position(|p| p.id == id)?;
        Some(self.mix_values()[i])
    }

    /// Where `target` ("mix.wet", "delay.feedback") is.
    pub fn place(&self, target: &str) -> Option<Place> {
        let (block, param) = target.split_once('.')?;
        if block == "mix" {
            return MIX_PARAMS
                .iter()
                .position(|p| p.id == param)
                .map(Place::Mix);
        }
        let b = self.blocks.iter().position(|s| s.id == block)?;
        let p = self.blocks[b]
            .kind
            .params()
            .iter()
            .position(|d| d.id == param)?;
        Some(Place::Block(b, p))
    }

    /// The parameter at `place`.
    pub fn def(&self, place: Place) -> &'static ParamDef {
        match place {
            Place::Mix(i) => &MIX_PARAMS[i],
            Place::Block(b, p) => &self.blocks[b].kind.params()[p],
        }
    }

    /// Whether it can be built: a name, not too many blocks or maps, blocks with ids
    /// of their own, and every map pointing at a parameter that's there.
    pub fn check(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("an effect needs a name".into());
        }
        if self.blocks.len() > MAX_BLOCKS {
            return Err(format!("at most {MAX_BLOCKS} blocks"));
        }
        if self.knob.len() > MAX_MAPS {
            return Err(format!("at most {MAX_MAPS} knob maps"));
        }
        for (i, b) in self.blocks.iter().enumerate() {
            if b.id.is_empty() || b.id == "mix" || b.id.contains('.') {
                return Err(format!(
                    "block {} needs an id (not \"mix\", no dots)",
                    i + 1
                ));
            }
            if self.blocks[..i].iter().any(|o| o.id == b.id) {
                return Err(format!("two blocks are called \"{}\"", b.id));
            }
        }
        for m in &self.knob {
            if self.place(&m.target).is_none() {
                return Err(format!(
                    "the knob map onto \"{}\": no such parameter",
                    m.target
                ));
            }
            if !m.from.is_finite() || !m.to.is_finite() {
                return Err(format!("the knob map onto \"{}\" needs numbers", m.target));
            }
        }
        Ok(())
    }

    /// An id for a new block of `kind`: its kind's name, numbered if that's taken.
    pub fn new_block_id(&self, kind: BlockKind) -> String {
        let base = kind.id();
        (1..)
            .map(|n| {
                if n == 1 {
                    base.to_string()
                } else {
                    format!("{base}{n}")
                }
            })
            .find(|id| self.blocks.iter().all(|b| &b.id != id))
            .unwrap_or_else(|| base.to_string())
    }

    /// Rename block `from` to `to`, and the knob maps onto it with it.
    pub fn rename_block(&mut self, from: &str, to: &str) {
        for b in &mut self.blocks {
            if b.id == from {
                b.id = to.to_string();
            }
        }
        let (old, new) = (format!("{from}."), format!("{to}."));
        for m in &mut self.knob {
            if let Some(rest) = m.target.strip_prefix(&old) {
                m.target = format!("{new}{rest}");
            }
        }
    }

    /// Take block `i` out, and the knob maps onto it.
    pub fn remove_block(&mut self, i: usize) {
        if i < self.blocks.len() {
            let id = format!("{}.", self.blocks.remove(i).id);
            self.knob.retain(|m| !m.target.starts_with(&id));
        }
    }

    /// The knob's value of the parameter at `place` with the knob at `x`, if a map
    /// moves it (the last one that does).
    pub fn mapped(&self, place: Place, x: f64) -> Option<f64> {
        let on: Vec<&KnobMap> = self
            .knob
            .iter()
            .filter(|m| self.place(&m.target) == Some(place))
            .collect();
        let m = on
            .iter()
            .rev()
            .find(|m| m.covers(x))
            .or_else(|| on.last())?;
        Some(self.def(place).clamp(m.at(x)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_reads_and_writes() {
        let json = r#"{
            "name": "Test",
            "mix": { "dry": 0.5, "nonsense": 3 },
            "blocks": [{ "id": "d", "kind": "delay", "params": { "feedback": 0.3, "old": 1 } }],
            "knob": [{ "target": "d.feedback", "from": 0.1, "to": 0.9, "shape": { "out": 2 } }]
        }"#;
        let p = Patch::from_json(json).unwrap();
        assert_eq!(p.version, PATCH_VERSION);
        assert_eq!(p.mix_get("dry"), Some(0.5));
        assert_eq!(p.mix_get("wet"), Some(1.0));
        assert_eq!(p.blocks[0].get("feedback"), Some(0.3));
        assert_eq!(p.place("d.feedback"), Some(Place::Block(0, 3)));
        assert_eq!(p.place("mix.out"), Some(Place::Mix(2)));
        assert_eq!(p.place("d.nothing"), None);
        assert_eq!(p.mapped(Place::Block(0, 3), 1.0), Some(0.9));
        let again = Patch::from_json(&p.to_json()).unwrap();
        assert_eq!(again, p);
    }

    #[test]
    fn bad_patches_are_refused() {
        assert!(Patch::from_json(r#"{ "name": "" }"#).is_err());
        let dup = r#"{ "name": "x", "blocks": [
            { "id": "a", "kind": "delay" }, { "id": "a", "kind": "gate" }] }"#;
        assert!(Patch::from_json(dup).is_err());
        let stray = r#"{ "name": "x", "knob": [{ "target": "a.b", "from": 0, "to": 1 }] }"#;
        assert!(Patch::from_json(stray).is_err());
        assert!(Patch::from_json("not json").is_err());
    }

    #[test]
    fn blocks_rename_and_go_with_their_maps() {
        let mut p = Patch::new("x");
        p.blocks.push(BlockSpec::new("delay", BlockKind::Delay));
        assert_eq!(p.new_block_id(BlockKind::Delay), "delay2");
        p.knob.push(KnobMap {
            target: "delay.feedback".into(),
            from: 0.0,
            to: 1.0,
            shape: Default::default(),
            log: false,
            over: None,
        });
        p.rename_block("delay", "echo");
        assert_eq!(p.knob[0].target, "echo.feedback");
        p.check().unwrap();
        p.remove_block(0);
        assert!(p.knob.is_empty() && p.blocks.is_empty());
    }

    #[test]
    fn beat_ranges_are_tidied() {
        let r = BeatRange {
            default: 100.0,
            min: 4.0,
            max: 0.5,
        }
        .tidy();
        assert_eq!((r.min, r.max, r.default), (0.5, 4.0, 4.0));
    }
}
