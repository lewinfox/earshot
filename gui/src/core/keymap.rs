//! The keyboard map: which key does what, read from a data file (`keymap.txt`, built
//! in), as controls from the registry ([`super::bus`]). The key help is made from it.
//! A `keymap.txt` of the user's own in the config folder replaces the built-in one
//! ([`load_user`]).
//!
//! Keys are kept as names here (core doesn't know egui); the UI turns them into its
//! keys once, when it loads the map.

use earshot_engine::DeckId;

use super::bus::{Control, DeckControl, Kind, LibraryControl, deck_letter};
use super::command::Command;

/// The built-in keymap.
pub const BUILT_IN: &str = include_str!("keymap.txt");

/// Which of the app's modes a binding works in.
pub use super::view::Mode;

/// The user's own keymap, in the config folder (`core::folders`).
pub const FILE_NAME: &str = "keymap.txt";

/// Where the keymap in use came from.
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    /// No file of the user's: the built-in map.
    BuiltIn,
    /// The user's file.
    File,
    /// The user's file is there but didn't load (why): the built-in map instead.
    Broken(String),
}

/// The user's keymap at `path` if there is one and it loads, else the built-in map.
/// `spell` is [`Keymap::spell_keys`]'s key namer.
pub fn load_user(
    path: &std::path::Path,
    spell: impl Fn(&str) -> Option<String> + Copy,
) -> (Keymap, Origin) {
    let built_in = || {
        Keymap::built_in()
            .spell_keys(spell)
            .expect("the built-in keymap names keys the UI knows")
    };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (built_in(), Origin::BuiltIn),
        Err(e) => return (built_in(), Origin::Broken(format!("reading it: {e}"))),
    };
    match Keymap::parse(&text).and_then(|k| k.spell_keys(spell)) {
        Ok(k) => (k, Origin::File),
        Err(e) => {
            eprintln!("{}: {e}; using the built-in keymap", path.display());
            (built_in(), Origin::Broken(e))
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    /// `None`: both modes.
    pub mode: Option<Mode>,
    /// The key's name as the file has it (`A`, `;`, `Left`).
    pub key: String,
    /// The key as the UI names it (see [`Keymap::spell_keys`]); to begin with, as the
    /// file has it.
    pub code: String,
    pub shift: bool,
    /// Ctrl (Cmd on a Mac) held too.
    pub ctrl: bool,
    pub control: Control,
    /// The number after the control, if any.
    pub arg: Option<f64>,
    /// On Prepare's target deck (the file's `target`), whichever deck that is when the
    /// key is pressed. `control` names deck 1 until then.
    pub on_target: bool,
}

impl Binding {
    /// The value a press sends: the number, unless that's the control's parameter.
    pub fn value(&self) -> f64 {
        self.control.press_value(self.arg)
    }

    /// What pressing the key sends.
    pub fn press(&self) -> Option<Command> {
        self.control.command(self.value())
    }

    /// What letting go sends: only buttons that act while held (cue, hot cues,
    /// nudges) say anything.
    pub fn release(&self) -> Option<Command> {
        match self.control.spec().kind {
            Kind::Button => self.control.command(0.0),
            _ => None,
        }
    }

    /// Whether holding the key down repeats it: browsing and grid nudges do (a nudge
    /// is a hair's width on screen); the decks' buttons don't.
    pub fn repeats(&self) -> bool {
        matches!(self.control.spec().kind, Kind::Relative)
            || matches!(self.control, Control::Deck(_, DeckControl::GridNudge(_)))
    }

    pub fn describe(&self) -> String {
        self.control.describe(self.arg)
    }

    /// The key as the help shows it: `Shift ←`, `Ctrl Shift Z`.
    pub fn label(&self) -> String {
        let key = match self.key.as_str() {
            "Left" => "←",
            "Right" => "→",
            "Up" => "↑",
            "Down" => "↓",
            k => k,
        };
        let ctrl = if self.ctrl { "Ctrl " } else { "" };
        let shift = if self.shift { "Shift " } else { "" };
        format!("{ctrl}{shift}{key}")
    }

    fn applies(&self, mode: Mode) -> bool {
        self.mode.is_none_or(|m| m == mode.keys())
    }

    /// Whether `other` is the same key in a mode this one works in too.
    fn clashes(&self, other: &Binding) -> bool {
        self.code == other.code
            && self.shift == other.shift
            && self.ctrl == other.ctrl
            && (self.mode.is_none() || other.mode.is_none() || self.mode == other.mode)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Keymap {
    pub bindings: Vec<Binding>,
}

/// One column of the key help: a title and (key, what it does) rows.
pub struct HelpSection {
    pub title: String,
    pub deck: Option<DeckId>,
    pub rows: Vec<(String, String)>,
}

impl Keymap {
    /// The map built into the app.
    pub fn built_in() -> Keymap {
        Keymap::parse(BUILT_IN).expect("the built-in keymap parses")
    }

    pub fn parse(text: &str) -> Result<Keymap, String> {
        let mut bindings = vec![];
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let b = parse_line(line).map_err(|e| format!("keymap line {}: {e}", n + 1))?;
            if bindings.iter().any(|o: &Binding| o.clashes(&b)) {
                return Err(format!(
                    "keymap line {}: {} is bound twice",
                    n + 1,
                    b.label()
                ));
            }
            bindings.push(b);
        }
        Ok(Keymap { bindings })
    }

    /// Name every key as the UI does (`name` gives the UI's name for a key the file
    /// names, e.g. `;` → `Semicolon`), so [`Keymap::find`] can take the UI's names.
    /// Fails on a key the UI doesn't know, or two names for one key bound twice.
    pub fn spell_keys(mut self, name: impl Fn(&str) -> Option<String>) -> Result<Keymap, String> {
        for i in 0..self.bindings.len() {
            let b = &self.bindings[i];
            let code = name(&b.key).ok_or_else(|| format!("keymap: no key called {}", b.key))?;
            self.bindings[i].code = code;
            let b = &self.bindings[i];
            if self.bindings[..i].iter().any(|o| o.clashes(b)) {
                return Err(format!("keymap: {} is bound twice", b.label()));
            }
        }
        Ok(self)
    }

    /// What a key does in `mode`. A shifted key with no binding of its own does what
    /// it does unshifted.
    #[allow(dead_code)] // the app asks with Ctrl too (`find_with_ctrl`); tests use it
    pub fn find(&self, mode: Mode, key: &str, shift: bool) -> Option<&Binding> {
        self.find_with_ctrl(mode, key, shift, false)
    }

    /// [`Keymap::find`], with Ctrl held (`ctrl`) or not.
    pub fn find_with_ctrl(
        &self,
        mode: Mode,
        key: &str,
        shift: bool,
        ctrl: bool,
    ) -> Option<&Binding> {
        let find = |shift| {
            self.bindings
                .iter()
                .find(|b| b.applies(mode) && b.shift == shift && b.ctrl == ctrl && b.code == key)
        };
        find(shift).or_else(|| if shift { find(false) } else { None })
    }

    /// The key help for `mode`: one section per deck (and the library), in the
    /// file's order. Shift + a hot cue key clearing it goes in a note, not a row each.
    pub fn help(&self, mode: Mode) -> Vec<HelpSection> {
        let mut sections: Vec<HelpSection> = vec![];
        for b in self.bindings.iter().filter(|b| b.applies(mode)) {
            if let Control::Deck(_, DeckControl::HotcueClear(n)) = b.control
                && b.shift
                && self.bindings.iter().any(|o| {
                    o.applies(mode)
                        && !o.shift
                        && o.key == b.key
                        && matches!(o.control, Control::Deck(_, DeckControl::Hotcue(m)) if m == n)
                })
            {
                continue;
            }
            let (title, deck) = match b.control {
                Control::Deck(..) if b.on_target => ("Target deck".to_string(), None),
                Control::Deck(d, _) => (format!("Deck {}", deck_letter(d)), Some(d)),
                Control::Master(_) => ("Mixer".to_string(), None),
                Control::Fx(..) => ("Effects".to_string(), None),
                Control::Library(LibraryControl::Undo | LibraryControl::Redo) => {
                    ("Edit".to_string(), None)
                }
                Control::Library(_) => ("Library".to_string(), None),
                Control::Ui(_) => ("Screen".to_string(), None),
                Control::Sampler(..) => ("Sampler".to_string(), None),
            };
            let row = (b.label(), b.describe());
            match sections.iter_mut().find(|s| s.title == title) {
                Some(s) => s.rows.push(row),
                None => sections.push(HelpSection {
                    title,
                    deck,
                    rows: vec![row],
                }),
            }
        }
        sections
    }
}

fn parse_line(line: &str) -> Result<Binding, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let [mode, key, command, rest @ ..] = words.as_slice() else {
        return Err("expected <mode> <key> <command> [<number>]".into());
    };
    let mode = match *mode {
        "perform" => Some(Mode::Perform),
        "prepare" => Some(Mode::Prepare),
        "controller" => Some(Mode::Controller),
        "fx_lab" => Some(Mode::FxLab),
        "debug" if cfg!(debug_assertions) => Some(Mode::Debug),
        "any" => None,
        m => return Err(format!("unknown mode {m}")),
    };
    // Ctrl+ and Shift+, in either order.
    let (mut key, mut shift, mut ctrl) = (*key, false, false);
    loop {
        if let Some(k) = key.strip_prefix("Shift+") {
            (key, shift) = (k, true);
        } else if let Some(k) = key.strip_prefix("Ctrl+") {
            (key, ctrl) = (k, true);
        } else {
            break;
        }
    }
    let word = match rest {
        [] => None,
        [w] => Some(*w),
        _ => return Err("too many words".into()),
    };
    // `target_…`: Prepare's target deck, whichever that is when the key is pressed.
    let (name, on_target) = match command.strip_prefix("target_") {
        Some(thing) => (format!("deck_1_{thing}"), true),
        None => (command.to_string(), false),
    };
    let (control, arg) = Control::parse(&name, word).map_err(|e| {
        if on_target {
            e.replace(&name, command)
        } else {
            e
        }
    })?;
    Ok(Binding {
        mode,
        key: key.to_string(),
        code: key.to_string(),
        shift,
        ctrl,
        control,
        arg,
        on_target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::command::{DeckCmd, ViewCmd};
    use crate::core::player::GridOp;
    use earshot_engine::{DeckCmd as EngineCmd, Press, Set};

    fn deck(i: usize) -> DeckId {
        DeckId::new(i).unwrap()
    }

    fn press(mode: Mode, key: &str, shift: bool) -> Option<Command> {
        Keymap::built_in().find(mode, key, shift)?.press()
    }

    #[test]
    fn a_user_keymap_replaces_the_built_in_one_unless_it_is_broken() {
        let dir = std::env::temp_dir().join(format!("earshot-keymap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let _ = std::fs::remove_file(&path);
        let spell = |k: &str| Some(k.to_string());

        let (k, origin) = load_user(&path, spell);
        assert_eq!(origin, Origin::BuiltIn);
        assert_eq!(k.bindings.len(), Keymap::built_in().bindings.len());

        std::fs::write(&path, "perform  P  deck_1_play\n").unwrap();
        let (k, origin) = load_user(&path, spell);
        assert_eq!(origin, Origin::File);
        assert_eq!(k.bindings.len(), 1);
        assert!(k.find(Mode::Perform, "P", false).is_some());

        std::fs::write(&path, "perform  P  deck_1_play\nperform  Q  deck_9_play\n").unwrap();
        let (k, origin) = load_user(&path, spell);
        let Origin::Broken(e) = origin else {
            panic!("{origin:?}")
        };
        assert!(e.contains("line 2"), "{e}");
        assert_eq!(k.bindings.len(), Keymap::built_in().bindings.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// G and H switch the hands between their decks; the effect unit's switch is on B.
    #[test]
    fn the_layer_keys() {
        use crate::core::bus::FxControl;
        let km = Keymap::built_in();
        let on = |key: &str, shift: bool| km.find(Mode::Perform, key, shift).map(|b| b.control);
        let deck = |i| earshot_engine::DeckId::new(i).unwrap();
        assert_eq!(
            on("G", false),
            Some(Control::Deck(deck(0), DeckControl::LayerToggle))
        );
        assert_eq!(
            on("H", false),
            Some(Control::Deck(deck(1), DeckControl::LayerToggle))
        );
        assert_eq!(on("B", false), Some(Control::Fx(0, FxControl::On)));
        assert!(matches!(on("B", true), Some(Control::Fx(0, c)) if c != FxControl::On));
        // The key help says so.
        let help = km.help(Mode::Perform);
        let rows: Vec<&(String, String)> = help.iter().flat_map(|s| &s.rows).collect();
        assert!(
            rows.iter()
                .any(|(k, what)| k == "G" && what.contains("between its two decks")),
            "{rows:?}"
        );
        assert!(rows.iter().any(|(k, _)| k == "H"), "{rows:?}");
    }

    #[test]
    fn keys_are_spelt_as_the_ui_names_them() {
        let ui_name = |n: &str| egui::Key::from_name(n).map(|k| k.name().to_string());
        let km = Keymap::built_in().spell_keys(ui_name).unwrap();
        assert!(km.find(Mode::Perform, "Semicolon", false).is_some());
        assert!(km.find(Mode::Perform, "Comma", false).is_some());
        assert!(km.find(Mode::Perform, ";", false).is_none());
        // Two spellings of one key are still one key.
        let twice = Keymap::parse("perform ; deck_1_play\nperform Semicolon deck_2_play").unwrap();
        assert!(
            twice
                .spell_keys(ui_name)
                .unwrap_err()
                .contains("bound twice")
        );
        let bad = Keymap::parse("perform Hyper deck_1_play").unwrap();
        assert!(
            bad.spell_keys(ui_name)
                .unwrap_err()
                .contains("no key called Hyper")
        );
    }

    #[test]
    fn perform_keys_play_the_decks() {
        use Mode::Perform;
        assert!(matches!(
            press(Perform, "S", false),
            Some(Command::Deck(d, DeckCmd::Engine(EngineCmd::Play(Set::Toggle)))) if d == deck(0)
        ));
        assert!(matches!(
            press(Perform, ";", false),
            Some(Command::Deck(d, DeckCmd::Engine(EngineCmd::Pfl(Set::Toggle)))) if d == deck(1)
        ));
        assert!(matches!(
            press(Perform, "W", false),
            Some(Command::Deck(d, DeckCmd::Jump { forward: true })) if d == deck(0)
        ));
        assert!(matches!(
            press(Perform, "Q", false),
            Some(Command::Deck(d, DeckCmd::Jump { forward: false })) if d == deck(0)
        ));
        assert!(matches!(
            press(Perform, "E", false),
            Some(Command::Deck(_, DeckCmd::LoopButton))
        ));
        // A hot cue acts while held; Shift clears it.
        let km = Keymap::built_in();
        let b = km.find(Perform, "8", false).unwrap();
        assert!(matches!(
            b.press(),
            Some(Command::Deck(d, DeckCmd::Engine(EngineCmd::Hotcue { slot: 1, press: Press::Down }))) if d == deck(1)
        ));
        assert!(matches!(
            b.release(),
            Some(Command::Deck(
                _,
                DeckCmd::Engine(EngineCmd::Hotcue {
                    slot: 1,
                    press: Press::Up
                })
            ))
        ));
        assert!(matches!(
            press(Perform, "8", true),
            Some(Command::Deck(_, DeckCmd::Engine(EngineCmd::HotcueClear(1))))
        ));
        // Toggles say nothing on release.
        assert!(km.find(Perform, "S", false).unwrap().release().is_none());
        // Shift with no binding of its own: the unshifted key.
        assert!(matches!(
            press(Perform, "S", true),
            Some(Command::Deck(
                _,
                DeckCmd::Engine(EngineCmd::Play(Set::Toggle))
            ))
        ));
        assert!(matches!(
            press(Perform, "Right", true),
            Some(Command::View(ViewCmd::LoadSelected(d))) if d == deck(1)
        ));
        assert!(press(Perform, "6", false).is_none(), "6 is Prepare's");
    }

    #[test]
    fn prepare_keys() {
        use Mode::Prepare;
        let p = DeckId::new(0).unwrap();
        assert!(matches!(
            press(Prepare, "Space", false),
            Some(Command::Deck(d, DeckCmd::Engine(EngineCmd::Play(Set::Toggle)))) if d == p
        ));
        assert!(matches!(
            press(Prepare, "Left", false),
            Some(Command::Deck(d, DeckCmd::Jump { forward: false })) if d == p
        ));
        assert!(matches!(
            press(Prepare, "Left", true),
            Some(Command::Deck(_, DeckCmd::Grid(GridOp::Nudge(ms)))) if ms == -10.0
        ));
        assert!(matches!(
            press(Prepare, "C", false),
            Some(Command::Deck(_, DeckCmd::SetCue))
        ));
        assert!(matches!(
            press(Prepare, "M", false),
            Some(Command::Deck(_, DeckCmd::SaveMemory))
        ));
        // 6-9: loops of 1, 2, 4 and 8 bars.
        for (key, beats) in [("6", 4.0), ("7", 8.0), ("8", 16.0), ("9", 32.0)] {
            assert!(
                matches!(
                    press(Prepare, key, false),
                    Some(Command::Deck(d, DeckCmd::Engine(EngineCmd::BeatLoop(b)))) if b == beats && d == p
                ),
                "{key}"
            );
        }
        assert!(matches!(
            press(Prepare, "Enter", false),
            Some(Command::View(ViewCmd::LoadSelected(d))) if d == p
        ));
        // Ctrl ↑ / ↓ load the previous and next track; Ctrl alone does nothing else.
        let km = Keymap::built_in();
        let ctrl = |key| {
            km.find_with_ctrl(Prepare, key, false, true)
                .and_then(Binding::press)
        };
        assert!(matches!(
            ctrl("Down"),
            Some(Command::View(ViewCmd::LoadAdjacent(d, 1))) if d == p
        ));
        assert!(matches!(
            ctrl("Up"),
            Some(Command::View(ViewCmd::LoadAdjacent(_, -1)))
        ));
        assert!(ctrl("Space").is_none());
        assert!(
            km.find_with_ctrl(Mode::Perform, "Down", false, true)
                .is_none()
        );
        let b = km.find_with_ctrl(Prepare, "Down", false, true).unwrap();
        assert_eq!(b.label(), "Ctrl ↓");
        // Browsing repeats while held, in both modes.
        let km = Keymap::built_in();
        for mode in [Mode::Prepare, Mode::Perform] {
            let b = km.find(mode, "Down", false).unwrap();
            assert!(b.repeats());
            assert!(matches!(b.press(), Some(Command::View(ViewCmd::Browse(1)))));
            assert!(matches!(
                km.find(mode, "Up", false).unwrap().press(),
                Some(Command::View(ViewCmd::Browse(-1)))
            ));
        }
        assert!(!km.find(Prepare, "Space", false).unwrap().repeats());
        assert!(km.find(Prepare, "Left", true).unwrap().repeats());
    }

    #[test]
    fn ctrl_z_undoes_in_both_modes() {
        let km = Keymap::built_in();
        for mode in [Mode::Prepare, Mode::Perform] {
            let undo = km.find_with_ctrl(mode, "Z", false, true).unwrap();
            assert!(matches!(undo.press(), Some(Command::Undo)));
            assert!(undo.release().is_none());
            assert_eq!(undo.label(), "Ctrl Z");
            for (key, shift) in [("Z", true), ("Y", false)] {
                let redo = km.find_with_ctrl(mode, key, shift, true).unwrap();
                assert!(matches!(redo.press(), Some(Command::Redo)), "{key}");
            }
        }
        // Without Ctrl, Z is still deck 1's nudge.
        assert!(!matches!(
            km.find(Mode::Perform, "Z", false).unwrap().press(),
            Some(Command::Undo)
        ));
        let help = km.help(Mode::Perform);
        let edit = help.iter().find(|s| s.title == "Edit").unwrap();
        assert!(edit.rows.contains(&("Ctrl Shift Z".into(), "redo".into())));
        assert!(
            Keymap::parse("any Shift+Ctrl+Z library_redo")
                .unwrap()
                .bindings[0]
                .ctrl
        );
    }

    #[test]
    fn help_comes_from_the_map() {
        let km = Keymap::built_in();
        let help = km.help(Mode::Perform);
        let titles: Vec<&str> = help.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Deck A", "Deck B", "Effects", "Screen", "Library", "Edit"]
        );
        let a = &help[0].rows;
        assert!(a.contains(&("S".into(), "play / pause".into())));
        assert!(a.contains(&("4".into(), "hot cue D".into())));
        assert!(a.contains(&("Shift ←".into(), "load to deck A".into())));
        assert!(!a.iter().any(|r| r.1.starts_with("clear")), "in the note");
        let help = km.help(Mode::Prepare);
        let player = &help[0].rows;
        assert_eq!(help[0].title, "Target deck");
        assert!(player.contains(&("6".into(), "loop 1 bar".into())));
        assert!(player.contains(&("9".into(), "loop 8 bars".into())));
        assert!(player.contains(&("Shift →".into(), "nudge the grid 10 ms later".into())));
        assert!(player.contains(&("M".into(), "save the cue (or loop) to memory".into())));
        assert!(
            help[1]
                .rows
                .contains(&("↑".into(), "previous track".into()))
        );
    }

    #[test]
    fn bad_lines_say_where() {
        for (text, wants) in [
            ("perform A", "expected"),
            ("sometimes A deck_1_play", "unknown mode"),
            ("perform A deck_9_play", "no command deck_9_play"),
            ("perform A deck_1_dance", "no command deck_1_dance"),
            ("perform A target_dance", "no command target_dance"),
            ("perform A deck_1_beat_loop", "no command deck_1_beat_loop"),
            ("perform A deck_1_beat_loop x", "isn't a number"),
            ("perform A deck_1_play\nany A library_search", "bound twice"),
        ] {
            let e = Keymap::parse(text).unwrap_err();
            assert!(e.contains(wants), "{text}: {e}");
            assert!(e.starts_with("keymap line"), "{e}");
        }
        // The same key in two modes is fine.
        assert!(Keymap::parse("perform C deck_1_play\nprepare C target_cue_set").is_ok());
        // A beat jump by a number, or by the deck's configured size.
        let km = Keymap::parse("any A deck_2_beat_jump -4\nany B target_beat_jump -size").unwrap();
        assert!(matches!(
            km.bindings[0].press(),
            Some(Command::Deck(d, DeckCmd::Engine(EngineCmd::BeatJump(b)))) if d == deck(1) && b == -4.0
        ));
        assert!(matches!(
            km.bindings[1].press(),
            Some(Command::Deck(_, DeckCmd::Jump { forward: false }))
        ));
        assert!(km.bindings[1].on_target);
    }
}
