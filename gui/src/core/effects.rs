//! The effects the units can run: the factory ones (`earshot_engine::factory`) and
//! the user's own, kept as JSON in the config folder's `effects/`:
//!
//! - `effects/<name>.json`: an effect of the user's ("user/<name>").
//! - `effects/factory/<id>.json`: a factory effect as the user edited it (still
//!   "factory/<id>"; restoring it deletes the file).
//!
//! Each effect is known by its key, and the engine by the number made from it
//! (`factory::program_id`), so the unit's state says which is running.

use std::path::{Path, PathBuf};

use earshot_engine::{Patch, factory};

/// One effect in the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Effect {
    /// "factory/echo" or "user/my-wobble".
    pub key: String,
    pub patch: Patch,
    /// One of earshot's (possibly edited).
    pub factory: bool,
    /// A factory effect the user has changed (saved under `effects/factory/`).
    pub edited: bool,
}

impl Effect {
    /// The number the engine knows it by.
    pub fn program_id(&self) -> u32 {
        factory::program_id(&self.key)
    }
}

/// Every effect, factory first (in their order), then the user's by name.
#[derive(Debug, Clone, Default)]
pub struct Effects {
    list: Vec<Effect>,
    dir: Option<PathBuf>,
    /// Files that couldn't be read, and why.
    pub errors: Vec<String>,
}

/// Changes to the saved effects (the lab's Save, Delete…).
#[derive(Debug, Clone)]
pub enum EffectsCmd {
    /// Save `patch` as effect `key` (a factory effect: as the user's edit), or as a
    /// new effect of the user's.
    Save {
        key: Option<String>,
        patch: Box<Patch>,
    },
    /// Delete the user's effect, or put a factory effect back as shipped.
    Delete(String),
    /// Read the folder again (after editing a file by hand).
    Reload,
}

/// Which effect to run, relative to the one running or by key.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Next,
    Prev,
    Key(String),
}

impl Effects {
    /// Only the factory effects (nothing read from disk).
    #[cfg(test)]
    pub fn factory() -> Effects {
        let mut e = Effects::default();
        e.read_factory();
        e
    }

    /// The factory effects, then the user's from `dir` (made when first saved to).
    pub fn load(dir: PathBuf) -> Effects {
        let mut e = Effects {
            dir: Some(dir),
            ..Effects::default()
        };
        e.reload();
        e
    }

    /// Read everything again.
    pub fn reload(&mut self) {
        self.list.clear();
        self.errors.clear();
        self.read_factory();
        let Some(dir) = self.dir.clone() else { return };
        for (id, path) in json_files(&dir.join("factory")) {
            match read(&path) {
                Ok(patch) => {
                    let key = factory::key(&id);
                    if let Some(e) = self.list.iter_mut().find(|e| e.key == key) {
                        e.patch = patch;
                        e.edited = true;
                    }
                }
                Err(err) => self.errors.push(format!("{}: {err}", path.display())),
            }
        }
        let mut mine: Vec<Effect> = vec![];
        for (stem, path) in json_files(&dir) {
            match read(&path) {
                Ok(patch) => mine.push(Effect {
                    key: user_key(&stem),
                    patch,
                    factory: false,
                    edited: false,
                }),
                Err(err) => self.errors.push(format!("{}: {err}", path.display())),
            }
        }
        mine.sort_by_key(|e| e.patch.name.to_lowercase());
        self.list.extend(mine);
    }

    fn read_factory(&mut self) {
        self.list
            .extend(factory::all().into_iter().map(|(id, patch)| Effect {
                key: factory::key(id),
                patch,
                factory: true,
                edited: false,
            }));
    }

    /// Where the user's effects are kept.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn list(&self) -> &[Effect] {
        &self.list
    }

    pub fn get(&self, key: &str) -> Option<&Effect> {
        self.list.iter().find(|e| e.key == key)
    }

    /// The effect the engine knows as `program`.
    pub fn by_program(&self, program: u32) -> Option<&Effect> {
        self.list.iter().find(|e| e.program_id() == program)
    }

    /// What `pick` means with `program` running.
    pub fn pick(&self, program: u32, pick: &Pick) -> Option<&Effect> {
        let at = self.list.iter().position(|e| e.program_id() == program);
        let n = self.list.len();
        match pick {
            Pick::Key(k) => self.get(k),
            _ if n == 0 => None,
            Pick::Next => self.list.get(at.map_or(0, |i| (i + 1) % n)),
            Pick::Prev => self.list.get(at.map_or(n - 1, |i| (i + n - 1) % n)),
        }
    }

    /// The factory version of factory effect `key`, as shipped.
    #[cfg(test)]
    pub fn original(key: &str) -> Option<Patch> {
        factory::get(key.strip_prefix("factory/")?)
    }

    /// Save `patch` as effect `key` (a factory effect: as the user's edit of it), or
    /// as a new effect of the user's if `key` is `None`. Returns its key.
    pub fn save(&mut self, key: Option<&str>, patch: &Patch) -> Result<String, String> {
        patch.check()?;
        let dir = self.dir.clone().ok_or("nowhere to save effects")?;
        let (key, path) = match key {
            Some(k) if k.starts_with("factory/") => {
                let id = &k["factory/".len()..];
                (
                    k.to_string(),
                    dir.join("factory").join(format!("{id}.json")),
                )
            }
            Some(k) => {
                let stem = k.strip_prefix("user/").ok_or("not an effect's key")?;
                (k.to_string(), dir.join(format!("{stem}.json")))
            }
            None => {
                let stem = self.free_stem(&dir, &patch.name);
                (user_key(&stem), dir.join(format!("{stem}.json")))
            }
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // Written beside it and moved over, so a crash can't leave half a file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, patch.to_json()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        self.reload();
        Ok(key)
    }

    /// Delete the user's effect `key`, or put factory effect `key` back as shipped.
    pub fn delete(&mut self, key: &str) -> Result<(), String> {
        let dir = self.dir.clone().ok_or("no effects folder")?;
        let path = match key.split_once('/') {
            Some(("factory", id)) => dir.join("factory").join(format!("{id}.json")),
            Some(("user", stem)) => dir.join(format!("{stem}.json")),
            _ => return Err("not an effect's key".into()),
        };
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        self.reload();
        Ok(())
    }

    /// A file name for a new effect called `name` that isn't taken.
    fn free_stem(&self, dir: &Path, name: &str) -> String {
        let base = slug(name);
        (1..)
            .map(|n| {
                if n == 1 {
                    base.clone()
                } else {
                    format!("{base}-{n}")
                }
            })
            .find(|s| !dir.join(format!("{s}.json")).exists() && self.get(&user_key(s)).is_none())
            .unwrap_or(base)
    }

    /// A name for a new effect, from `name`, that no other effect has.
    pub fn free_name(&self, name: &str) -> String {
        (1..)
            .map(|n| {
                if n == 1 {
                    name.to_string()
                } else {
                    format!("{name} {n}")
                }
            })
            .find(|s| self.list.iter().all(|e| &e.patch.name != s))
            .unwrap_or_else(|| name.to_string())
    }
}

fn user_key(stem: &str) -> String {
    format!("user/{stem}")
}

/// `name` as a file name: lower case letters, digits and dashes.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.trim().chars() {
        if c.is_alphanumeric() {
            s.extend(c.to_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s = s.trim_end_matches('-').to_string();
    if s.is_empty() { "effect".into() } else { s }
}

/// The `.json` files in `dir`, by stem, in name order.
fn json_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out: Vec<(String, PathBuf)> = rd
        .filter_map(|e| {
            let path = e.ok()?.path();
            if path.extension()? != "json" || !path.is_file() {
                return None;
            }
            Some((path.file_stem()?.to_str()?.to_string(), path))
        })
        .collect();
    out.sort();
    out
}

fn read(path: &Path) -> Result<Patch, String> {
    let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    Patch::from_json(&s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "earshot-effects-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn factory_effects_come_first_and_step_round() {
        let e = Effects::factory();
        assert_eq!(e.list()[0].key, "factory/echo");
        let echo = e.list()[0].program_id();
        let next = e.pick(echo, &Pick::Next).unwrap();
        assert_eq!(next.key, "factory/delay");
        let last = e.list().last().unwrap().key.clone();
        assert_eq!(e.pick(echo, &Pick::Prev).unwrap().key, last);
        assert_eq!(e.by_program(echo).unwrap().patch.name, "Echo");
    }

    #[test]
    fn effects_save_load_edit_and_delete() {
        let dir = temp();
        let mut e = Effects::load(dir.clone());
        let mut p = Patch::new("My Wobble!");
        p.info = "wobbles".into();
        let key = e.save(None, &p).unwrap();
        assert_eq!(key, "user/my-wobble");
        assert!(dir.join("my-wobble.json").exists());
        // A second with the same name gets a file of its own.
        assert_eq!(e.save(None, &p).unwrap(), "user/my-wobble-2");
        assert_eq!(e.free_name("My Wobble!"), "My Wobble! 2");
        // Read back from disk.
        let again = Effects::load(dir.clone());
        assert_eq!(again.get(&key).unwrap().patch, p);

        // A factory effect, edited: saved as the user's, still under its own key.
        let mut echo = e.get("factory/echo").unwrap().patch.clone();
        echo.info = "mine now".into();
        e.save(Some("factory/echo"), &echo).unwrap();
        let ed = e.get("factory/echo").unwrap();
        assert!(ed.edited && ed.factory);
        assert_eq!(ed.patch.info, "mine now");
        // Restored: as shipped.
        e.delete("factory/echo").unwrap();
        let back = e.get("factory/echo").unwrap();
        assert!(!back.edited);
        assert_eq!(Some(back.patch.clone()), Effects::original("factory/echo"));

        e.delete(&key).unwrap();
        assert!(e.get(&key).is_none());
        // A broken file is reported, not fatal.
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        e.reload();
        assert_eq!(e.errors.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("My Wobble!"), "my-wobble");
        assert_eq!(slug("  "), "effect");
        assert_eq!(slug("Échö 2"), "échö-2");
    }
}
