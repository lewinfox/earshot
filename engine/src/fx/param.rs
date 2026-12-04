//! What an effect's settings are: each parameter's name, unit, range and help
//! ([`ParamDef`]), and how the LEVEL/DEPTH knob moves them ([`KnobMap`]).
//!
//! A parameter's value is a plain number in its own unit (seconds are milliseconds,
//! beats are a multiple of the unit's length, a gain is a linear amplitude, a
//! percentage is 0..1). Each block kind lists its parameters
//! ([`super::blocks::BlockKind::params`]), and the mix stage has its own
//! ([`MIX_PARAMS`]).

use serde::{Deserialize, Serialize};

/// What a parameter's number means, for showing it and for dragging it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// A multiple of the unit's length in beats (the ◀ ▶ buttons): 1 is the length
    /// itself, 0.5 half of it.
    Beats,
    /// Milliseconds.
    Ms,
    /// Hertz.
    Hz,
    /// 0..1, shown as a percentage.
    Percent,
    /// A linear amplitude, shown in dB and as a percentage of the dry signal: 1 is
    /// unity, 2 is +6 dB.
    Gain,
    /// Decibels.
    Db,
    /// Semitones.
    Semitones,
    /// One of [`ParamDef::choices`], by index.
    Choice,
    /// Off (0) or on (1).
    Toggle,
    /// A number with no unit (a ratio, a resonance).
    Plain,
}

/// One parameter: its id (as saved), what it's called, its range and what it does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamDef {
    /// As saved in an effect's JSON: lower case, no spaces.
    pub id: &'static str,
    pub name: &'static str,
    pub unit: Unit,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// Dragged (and swept by the knob, unless a map says otherwise) on a log scale:
    /// frequencies, times.
    pub log: bool,
    /// For [`Unit::Choice`]: each choice's name.
    pub choices: &'static [&'static str],
    /// What it does, for the editor's guidance.
    pub help: &'static str,
}

impl ParamDef {
    /// A parameter with no choices, on a linear scale.
    pub const fn new(
        id: &'static str,
        name: &'static str,
        unit: Unit,
        (min, max): (f64, f64),
        default: f64,
        help: &'static str,
    ) -> ParamDef {
        ParamDef {
            id,
            name,
            unit,
            min,
            max,
            default,
            log: false,
            choices: &[],
            help,
        }
    }

    /// The same, dragged on a log scale.
    pub const fn log(self) -> ParamDef {
        ParamDef { log: true, ..self }
    }

    /// A choice between `choices`, the first by default unless `default` says.
    pub const fn choice(
        id: &'static str,
        name: &'static str,
        choices: &'static [&'static str],
        default: usize,
        help: &'static str,
    ) -> ParamDef {
        ParamDef {
            id,
            name,
            unit: Unit::Choice,
            min: 0.0,
            max: (choices.len() - 1) as f64,
            default: default as f64,
            log: false,
            choices,
            help,
        }
    }

    /// An on/off switch.
    pub const fn toggle(
        id: &'static str,
        name: &'static str,
        on: bool,
        help: &'static str,
    ) -> ParamDef {
        ParamDef {
            id,
            name,
            unit: Unit::Toggle,
            min: 0.0,
            max: 1.0,
            default: on as u8 as f64,
            log: false,
            choices: &[],
            help,
        }
    }

    /// `v` kept within range (whole numbers for choices and switches); the default
    /// for a value that isn't a number.
    pub fn clamp(&self, v: f64) -> f64 {
        if !v.is_finite() {
            return self.default;
        }
        let v = v.clamp(self.min, self.max);
        match self.unit {
            Unit::Choice | Unit::Toggle => v.round(),
            _ => v,
        }
    }

    /// `v` as the editor shows it, with its unit: "1/2", "120 ms", "2.5 kHz", "60 %",
    /// "+3.0 dB (141 %)".
    pub fn format(&self, v: f64) -> String {
        match self.unit {
            Unit::Beats => beats_text(v),
            Unit::Ms if v >= 1000.0 => format!("{:.2} s", v / 1000.0),
            Unit::Ms => format!("{v:.0} ms"),
            Unit::Hz if v >= 1000.0 => format!("{:.1} kHz", v / 1000.0),
            Unit::Hz => format!("{v:.0} Hz"),
            Unit::Percent => format!("{:.0} %", v * 100.0),
            Unit::Gain if v <= 0.0 => "off".into(),
            Unit::Gain => format!("{:+.1} dB ({:.0} %)", 20.0 * v.log10(), v * 100.0),
            Unit::Db => format!("{v:+.1} dB"),
            Unit::Semitones => format!("{v:+.1} st"),
            Unit::Choice => self
                .choices
                .get(v.round() as usize)
                .copied()
                .unwrap_or("?")
                .into(),
            Unit::Toggle => if v >= 0.5 { "on" } else { "off" }.into(),
            Unit::Plain => format!("{v:.2}"),
        }
    }
}

/// A length in beats as Pioneer's units show it: `1/4`, `1/2`, `2`; a length that
/// isn't a power of two to two decimals ("0.75").
pub fn beats_text(b: f64) -> String {
    if b >= 1.0 {
        if b.fract() == 0.0 {
            format!("{b}")
        } else {
            format!("{b:.2}")
        }
    } else if b > 0.0 && (1.0 / b).fract().abs() < 1e-9 {
        format!("1/{}", (1.0 / b).round())
    } else {
        format!("{b:.3}")
    }
}

/// The mix stage's parameters: how the effect's output (wet) and the original (dry)
/// are put together, and how loud the result is. These are what give the
/// LEVEL/DEPTH knob its different jobs: a map onto `wet` alone adds the effect over
/// the full dry sound (Pioneer's Echo), one onto both `dry` and `wet` crossfades
/// (a balance), one onto `out` turns the whole up, above the dry level if it goes past
/// 100 %.
pub const MIX_PARAMS: [ParamDef; 6] = [
    ParamDef::new(
        "dry",
        "Dry",
        Unit::Gain,
        (0.0, 2.0),
        1.0,
        "How loud the original sound is while the effect is on. 100 % keeps it as it \
         is (the effect adds to it); 0 leaves only the effect (an insert, like a \
         filter). It goes back to 100 % when the effect is off.",
    ),
    ParamDef::new(
        "wet",
        "Wet",
        Unit::Gain,
        (0.0, 2.0),
        1.0,
        "How loud the effect's own sound (the blocks' output) is. Above 100 % it's \
         louder than it came out of the blocks.",
    ),
    ParamDef::new(
        "out",
        "Output",
        Unit::Gain,
        (0.0, 4.0),
        1.0,
        "The whole, dry and wet together, while the effect is on. Above 100 % it's \
         louder than the track without the effect (up to +12 dB): a boost, as some \
         of rekordbox's effects give at the top of the knob. Mind the limiter.",
    ),
    ParamDef::toggle(
        "trail",
        "Trail",
        true,
        "On: once the effect is off, what's in it (an echo's repeats, a reverb's \
         tail) rings out on its own while the track plays on dry. Off: it stops dead. \
         Pad effects go by it; an FX unit's ON button always cuts (its release rings \
         out).",
    ),
    ParamDef::toggle(
        "auto_level",
        "Auto level",
        false,
        "Keep the whole from getting more than Headroom louder than the dry sound, \
         turning the effect down (never the track) when repeats pile up. Off a quiet passage it lets go, so \
         tails ring out as they are.",
    ),
    ParamDef::new(
        "headroom",
        "Headroom",
        Unit::Db,
        (0.0, 12.0),
        3.0,
        "With Auto level on: how much louder than the dry sound the whole may get.",
    ),
];

/// Indexes into [`MIX_PARAMS`].
pub(crate) mod mix {
    pub const DRY: usize = 0;
    pub const WET: usize = 1;
    pub const OUT: usize = 2;
    pub const TRAIL: usize = 3;
    pub const AUTO_LEVEL: usize = 4;
    pub const HEADROOM: usize = 5;
}

/// The bend of a knob map: how the knob's turn (0..1) becomes the way from `from`
/// to `to`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    /// Evenly.
    #[default]
    Linear,
    /// Slow at first, quick at the end: the turn raised to this power (2: a quarter
    /// of the way at half turn).
    In(f64),
    /// Quick at first, slow at the end (2: three quarters of the way at half turn).
    Out(f64),
    /// Slow at both ends, quick in the middle.
    S,
    /// An equal-power fade: a map going up follows a quarter sine, one going down a
    /// quarter cosine, so a sound coming up and another going down (dry and wet)
    /// keep the same loudness all the way across, where straight lines dip 3 dB in
    /// the middle. Each is at 71 % half way. For sounds that are different from each
    /// other (a roll and the track moving on); the same sound filtered adds up right
    /// with straight lines.
    EqualPower,
}

impl Shape {
    /// How far along (0..1) the turn `x` (0..1) is.
    pub fn at(self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Shape::Linear => x,
            Shape::In(p) => x.powf(p.max(0.01)),
            Shape::Out(p) => 1.0 - (1.0 - x).powf(p.max(0.01)),
            Shape::S => x * x * (3.0 - 2.0 * x),
            Shape::EqualPower => (x * std::f64::consts::FRAC_PI_2).sin(),
        }
    }
}

/// One thing the LEVEL/DEPTH knob does: as it turns from 0 to full (or across the
/// part of its turn `over` says), it takes `target` from `from` to `to`, along
/// `shape`. `target` is `"mix.<id>"` (one of [`MIX_PARAMS`]) or
/// `"<block id>.<param id>"`.
///
/// With `over`, the map acts only across that part of the turn and holds its end
/// values outside it: two maps over 0..0.5 and 0.5..1 make a knob that's off in the
/// middle, as Pioneer's Sound Color FX are (a low-pass to the left, a high-pass to the
/// right). Where two maps move the same parameter, one whose `over` takes in the
/// knob's position wins over one that's only holding its end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnobMap {
    pub target: String,
    pub from: f64,
    pub to: f64,
    #[serde(default)]
    pub shape: Shape,
    /// Go from `from` to `to` in equal ratios, not equal steps (for frequencies and
    /// times): both must be above zero.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub log: bool,
    /// The part of the knob's turn it acts across, from and to (0..1). `None`: all of
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<[f64; 2]>,
}

impl KnobMap {
    /// A map onto `target` across the whole turn, evenly.
    pub fn new(target: impl Into<String>, from: f64, to: f64) -> KnobMap {
        KnobMap {
            target: target.into(),
            from,
            to,
            shape: Shape::Linear,
            log: false,
            over: None,
        }
    }

    /// Whether knob position `x` is in the part of the turn it acts across.
    pub fn covers(&self, x: f64) -> bool {
        self.over
            .is_none_or(|[a, b]| x >= a.min(b) && x <= a.max(b))
    }

    /// How far across its part of the turn `x` is (0..1).
    fn turn(&self, x: f64) -> f64 {
        match self.over {
            Some([a, b]) if (b - a).abs() > 1e-9 => ((x - a) / (b - a)).clamp(0.0, 1.0),
            Some([a, _]) => (x >= a) as u8 as f64,
            None => x,
        }
    }

    /// The value at knob position `x` (0..1).
    pub fn at(&self, x: f64) -> f64 {
        let turn = self.turn(x);
        let t = match self.shape {
            // Going down, the gain is the cosine of the turn: its way along is 1 − cos.
            Shape::EqualPower if self.to < self.from && turn >= 1.0 => 1.0,
            Shape::EqualPower if self.to < self.from => {
                1.0 - (turn.max(0.0) * std::f64::consts::FRAC_PI_2).cos()
            }
            shape => shape.at(turn),
        };
        if self.log && self.from > 0.0 && self.to > 0.0 {
            self.from * (self.to / self.from).powf(t)
        } else {
            self.from + (self.to - self.from) * t
        }
    }

    /// The target split into block id (`"mix"` for the mix stage) and parameter id.
    pub fn split(&self) -> Option<(&str, &str)> {
        self.target.split_once('.')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert_eq!(Shape::Linear.at(0.5), 0.5);
        assert_eq!(Shape::In(2.0).at(0.5), 0.25);
        assert_eq!(Shape::Out(2.0).at(0.5), 0.75);
        assert_eq!(Shape::S.at(0.5), 0.5);
        // Equal power: down and up, each at 71 % half way, their powers summing to 1.
        let mut down = KnobMap::new("mix.dry", 1.0, 0.0);
        let mut up = KnobMap::new("mix.wet", 0.0, 1.0);
        down.shape = Shape::EqualPower;
        up.shape = Shape::EqualPower;
        for i in 0..=10 {
            let x = i as f64 / 10.0;
            let (d, w) = (down.at(x), up.at(x));
            assert!((d * d + w * w - 1.0).abs() < 1e-9, "{x}: {d} {w}");
        }
        assert!((down.at(0.5) - 0.5f64.sqrt()).abs() < 1e-9);
        assert_eq!((down.at(0.0), down.at(1.0)), (1.0, 0.0));
        assert_eq!(Shape::EqualPower.at(0.0), 0.0);
        for s in [
            Shape::Linear,
            Shape::In(3.0),
            Shape::Out(3.0),
            Shape::S,
            Shape::EqualPower,
        ] {
            assert_eq!(s.at(0.0), 0.0, "{s:?}");
            assert_eq!(s.at(1.0), 1.0, "{s:?}");
            assert_eq!(s.at(2.0), 1.0, "{s:?} clamps");
        }
    }

    #[test]
    fn maps() {
        let m = KnobMap {
            target: "mix.wet".into(),
            from: 100.0,
            to: 10_000.0,
            shape: Shape::Linear,
            log: true,
            over: None,
        };
        assert!((m.at(0.5) - 1000.0).abs() < 1e-9);
        assert_eq!(m.split(), Some(("mix", "wet")));
        let lin = KnobMap { log: false, ..m };
        assert_eq!(lin.at(0.5), 5050.0);
    }

    #[test]
    fn formats() {
        let p = |unit| ParamDef::new("x", "X", unit, (0.0, 10_000.0), 0.0, "");
        assert_eq!(p(Unit::Beats).format(0.5), "1/2");
        assert_eq!(p(Unit::Beats).format(2.0), "2");
        assert_eq!(p(Unit::Beats).format(0.75), "0.750");
        assert_eq!(p(Unit::Ms).format(120.0), "120 ms");
        assert_eq!(p(Unit::Ms).format(1500.0), "1.50 s");
        assert_eq!(p(Unit::Hz).format(2500.0), "2.5 kHz");
        assert_eq!(p(Unit::Percent).format(0.6), "60 %");
        assert_eq!(p(Unit::Gain).format(2.0), "+6.0 dB (200 %)");
        assert_eq!(p(Unit::Gain).format(0.0), "off");
        let c = ParamDef::choice("c", "C", &["a", "b"], 1, "");
        assert_eq!(c.default, 1.0);
        assert_eq!(c.format(0.0), "a");
        assert_eq!(c.clamp(0.7), 1.0);
        assert_eq!(c.clamp(f64::NAN), 1.0);
    }
}
