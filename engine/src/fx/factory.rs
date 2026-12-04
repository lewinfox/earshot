//! The effects that come with earshot, as JSON in `presets/` (the same format as an
//! effect the user saves), each under a short id ("echo").

use super::patch::Patch;

/// Each factory effect: its id, and its JSON. In the order the effect lists show them.
const PRESETS: &[(&str, &str)] = &[
    ("echo", include_str!("presets/echo.json")),
    ("trans", include_str!("presets/trans.json")),
];

/// Every factory effect's id, in order.
pub fn ids() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|(id, _)| *id)
}

/// The factory effect `id`.
pub fn get(id: &str) -> Option<Patch> {
    let (_, json) = PRESETS.iter().find(|(i, _)| *i == id)?;
    Patch::from_json(json).ok()
}

/// Every factory effect, with its id, in order.
pub fn all() -> Vec<(&'static str, Patch)> {
    PRESETS
        .iter()
        .filter_map(|(id, json)| Some((*id, Patch::from_json(json).ok()?)))
        .collect()
}

/// The effect a unit starts with.
pub const DEFAULT: &str = "echo";
/// The effect a pad's Echo and Trans are, and the one a release rings out with.
pub const ECHO: &str = "echo";
pub const TRANS: &str = "trans";

/// The number the engine knows effect `key` by ("factory/echo", or the app's own
/// key for a user's effect): the same on both sides, and between runs.
pub fn program_id(key: &str) -> u32 {
    // FNV-1a.
    key.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    })
}

/// A factory effect's key, for [`program_id`].
pub fn key(id: &str) -> String {
    format!("factory/{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every factory effect reads, and builds.
    #[test]
    fn every_preset_loads() {
        for (id, json) in PRESETS {
            let p = Patch::from_json(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(!p.info.is_empty(), "{id} says what it does");
            crate::fx::Program::new(&p, 48_000.0, &Default::default(), 1, 0.5)
                .unwrap_or_else(|e| panic!("{id}: {e}"));
        }
        assert_eq!(all().len(), PRESETS.len());
        assert!(get(DEFAULT).is_some());
    }

    #[test]
    fn ids_are_stable() {
        assert_eq!(program_id(&key("echo")), program_id("factory/echo"));
        assert_ne!(program_id(&key("echo")), program_id(&key("trans")));
    }
}
