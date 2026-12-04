//! Waveform drawing.
//!
//! The scrolling waveform is always a thin line through the real signal, built each
//! frame from the 2000-per-second min/max summary: for every pixel column, the line's
//! range across that slice of time, with the bins' full range drawn faintly behind it
//! (so hi-hats still show). Zoomed in, the line traces individual cycles; zoomed out it
//! fills in where the signal oscillates densely. Colour comes from the 150-per-second
//! band summary. A few thousand rectangles per frame, so cost doesn't depend on track
//! length.

use std::sync::Arc;

use earshot_engine::beatgrid::Beatgrid;
use egui::{
    Color32, ColorImage, Mesh, Painter, Pos2, Rect, Shape, Stroke, TextureHandle, TextureOptions,
    pos2, vec2,
};

use crate::core::store::Memory;
use crate::ui::theme::THEME;
use crate::ui::util::{self, band_colour};

/// Detail bins per bin of the coarse min/max copy.
const MIP: usize = 16;
/// Most detail bins read per column before switching to the coarse copy.
const MAX_FINE: usize = 24;
/// Half the line's thickness, in points.
const LINE_HALF: f32 = 0.6;

/// A deck's waveform data, rebuilt when a new track loads.
pub struct DeckWave {
    bands: Arc<Vec<u8>>,
    band_rate: f64,
    fine: Arc<Vec<u8>>,
    fine_rate: f64,
    /// Per MIP fine bins: line (bin middle) min/max, then full min/max, as -1..1.
    mip: Vec<[f32; 4]>,
    pub overview: Option<TextureHandle>,
}

fn signed(b: u8) -> f32 {
    (b as f32 - 128.0) / 127.0
}

impl DeckWave {
    pub fn new(
        ctx: &egui::Context,
        name: &str,
        bands: Arc<Vec<u8>>,
        fine: Arc<Vec<u8>>,
    ) -> DeckWave {
        let n = fine.len() / 2;
        let mip = (0..n.div_ceil(MIP))
            .map(|j| {
                let mut m = [1.0f32, -1.0, 1.0, -1.0];
                for i in j * MIP..((j + 1) * MIP).min(n) {
                    let (lo, hi) = (signed(fine[i * 2]), signed(fine[i * 2 + 1]));
                    let mid = 0.5 * (lo + hi);
                    m = [m[0].min(mid), m[1].max(mid), m[2].min(lo), m[3].max(hi)];
                }
                m
            })
            .collect();
        let overview = (!bands.is_empty()).then(|| {
            ctx.load_texture(
                name,
                overview_image(&bands, 1200, 64),
                TextureOptions::LINEAR,
            )
        });
        DeckWave {
            bands,
            band_rate: earshot_engine::waveform::BINS_PER_SECOND,
            fine,
            fine_rate: earshot_engine::waveform::DETAIL_PER_SECOND,
            mip,
            overview,
        }
    }

    fn fine_bins(&self) -> usize {
        self.fine.len() / 2
    }

    fn mid(&self, i: f64) -> f32 {
        let n = self.fine_bins();
        if n == 0 {
            return 0.0;
        }
        let i = (i.max(0.0) as usize).min(n - 1);
        0.5 * (signed(self.fine[i * 2]) + signed(self.fine[i * 2 + 1]))
    }

    /// The line at time t, interpolated between bin centres.
    fn line_at(&self, t: f64) -> f32 {
        let x = t * self.fine_rate - 0.5;
        let i = x.floor();
        let f = (x - i) as f32;
        self.mid(i) * (1.0 - f) + self.mid(i + 1.0) * f
    }

    fn colour_at(&self, t: f64) -> Color32 {
        let n = self.bands.len() / 4;
        if n == 0 {
            return THEME.muted;
        }
        let i = ((t * self.band_rate) as usize).min(n - 1);
        band_colour(
            self.bands[i * 4 + 1],
            self.bands[i * 4 + 2],
            self.bands[i * 4 + 3],
        )
    }
}

/// Everything drawn on top of the waveform, in track seconds.
#[derive(Default)]
pub struct Marks<'a> {
    pub grid: Grid<'a>,
    pub cue: Option<f64>,
    pub hotcues: &'a [Option<f64>],
    /// By pad, like `hotcues`.
    pub hot_labels: &'a [Option<String>],
    pub memories: &'a [Memory],
    pub loop_range: Option<(f64, f64)>,
    pub loop_active: bool,
    /// Extra layers a tool puts on this player's timeline, over the grid and cues and
    /// under the playhead.
    pub overlays: &'a [Overlay],
    /// Slip mode: where the track has got to underneath, drawn as a second playhead.
    pub slip: Option<f64>,
}

/// The beats drawn over a waveform.
#[derive(Clone, Copy, Default)]
pub enum Grid<'a> {
    #[default]
    None,
    /// A deck's grid.
    Beatgrid(&'a Beatgrid),
}

impl Grid<'_> {
    /// Every beat from `t_lo` to `t_hi`: its time, and its bar number if it's a bar's 1.
    fn beats(&self, t_lo: f64, t_hi: f64) -> Vec<(f64, Option<i64>)> {
        match *self {
            Grid::None => Vec::new(),
            Grid::Beatgrid(g) => beats(g, t_lo, t_hi).collect(),
        }
    }

    /// Seconds per beat.
    fn beat_secs(&self) -> f64 {
        match *self {
            Grid::Beatgrid(g) => 60.0 / g.mean_bpm(),
            Grid::None => f64::INFINITY,
        }
    }
}

/// Every beat from `t_lo` to `t_hi`, carried on past both ends of the track (into the
/// lead-in before 0 s too): its time, and its bar number if it's a bar's 1 (counted as
/// [`Beatgrid::bar_beat`] counts them: 0, -1, … before the first).
fn beats(g: &Beatgrid, t_lo: f64, t_hi: f64) -> impl Iterator<Item = (f64, Option<i64>)> + '_ {
    let (first, last) = (
        g.beat_at(t_lo).ceil() as i64,
        g.beat_at(t_hi).floor() as i64,
    );
    (first..=last).map(move |i| {
        let t = g.time_at(i as f64);
        let bar = (g.position_of(i) == 1)
            .then(|| g.bar_beat(t).map(|(bar, _)| bar))
            .flatten();
        (t, bar)
    })
}

// ---- layers -----------------------------------------------------------------------------

/// Where a layer draws: `view` (track seconds) across `rect`, the playhead at `pos`.
pub struct Timeline<'a> {
    pub painter: &'a Painter,
    pub rect: Rect,
    pub view: (f64, f64),
    pub pos: f64,
}

impl Timeline<'_> {
    /// x of track time `t`.
    pub fn x_of(&self, t: f64) -> f32 {
        let (t_lo, t_hi) = self.view;
        self.rect.left() + ((t - t_lo) / (t_hi - t_lo)) as f32 * self.rect.width()
    }

    /// Track seconds per point across.
    pub fn spp(&self) -> f64 {
        (self.view.1 - self.view.0) / self.rect.width() as f64
    }

    fn shows(&self, t: f64) -> bool {
        (self.view.0..=self.view.1).contains(&t)
    }
}

/// One thing drawn on a player's timeline. A player's waveform is a stack of these,
/// bottom up: the loop's shade, the waveform, the beatgrid, memory cues, cues and hot
/// cues, any [`Overlay`]s, then the playhead.
pub trait Layer {
    fn draw(&self, tl: &Timeline);
}

/// A layer a tool adds to a player ([`super::DeckUi::set_overlay`]), by name, so the
/// tool can replace or remove its own.
#[derive(Clone)]
pub struct Overlay {
    pub key: &'static str,
    pub layer: Arc<dyn Layer>,
}

struct LoopShade(Option<(f64, f64)>, bool);

impl Layer for LoopShade {
    fn draw(&self, tl: &Timeline) {
        let (Some((a, b)), active) = (self.0, self.1) else {
            return;
        };
        let rect = tl.rect;
        let r = Rect::from_x_y_ranges(
            tl.x_of(a).max(rect.left())..=tl.x_of(b).min(rect.right()),
            rect.y_range(),
        );
        if r.width() > 0.0 {
            tl.painter.rect_filled(
                r,
                0.0,
                if active {
                    THEME.loop_shade
                } else {
                    THEME.loop_shade_idle
                },
            );
        }
    }
}

struct WaveLayer<'a>(Option<&'a DeckWave>);

impl Layer for WaveLayer<'_> {
    fn draw(&self, tl: &Timeline) {
        let Some(wv) = self.0.filter(|w| w.fine_bins() > 0) else {
            return;
        };
        let (painter, rect) = (tl.painter, tl.rect);
        let w = rect.width();
        let spp = tl.spp();
        let cx = tl.x_of(tl.pos);
        let end = wv.fine_bins() as f64 / wv.fine_rate;
        let half_h = rect.height() / 2.0;
        let cy = rect.center().y;
        let mut mesh = Mesh::default();
        // A column per screen pixel, cut at fixed places in the track (multiples of
        // its length), not from the view's edge: as the view scrolls each column keeps
        // the same audio and the picture just slides. Cut from the edge, every column's
        // audio changed a little each frame and the waveform shimmered.
        let px = 1.0 / painter.pixels_per_point();
        let col_t = spp * px as f64;
        let first = (tl.view.0 / col_t).floor() as i64;
        let cols = (w / px).ceil() as i64 + 1;
        for k in first..first + cols {
            let t0 = k as f64 * col_t;
            let t1 = t0 + col_t;
            let x = tl.x_of(t0);
            if t1 <= 0.0 || t0 >= end {
                continue;
            }
            let (t0, t1) = (t0.max(0.0), t1.min(end));
            let (e0, e1) = (wv.line_at(t0), wv.line_at(t1));
            let (mut lo, mut hi) = (e0.min(e1), e0.max(e1));
            let (mut slo, mut shi) = (lo, hi);
            let a = (t0 * wv.fine_rate - 0.5).ceil().max(0.0) as usize;
            let b = ((t1 * wv.fine_rate - 0.5).floor().max(0.0) as usize).min(wv.fine_bins() - 1);
            if b >= a && b - a < MAX_FINE {
                for i in a..=b {
                    let (l, h) = (signed(wv.fine[i * 2]), signed(wv.fine[i * 2 + 1]));
                    let m = 0.5 * (l + h);
                    lo = lo.min(m);
                    hi = hi.max(m);
                    slo = slo.min(l);
                    shi = shi.max(h);
                }
            } else if b >= a {
                for m in &wv.mip[a / MIP..=(b / MIP).min(wv.mip.len() - 1)] {
                    lo = lo.min(m[0]);
                    hi = hi.max(m[1]);
                    slo = slo.min(m[2]);
                    shi = shi.max(m[3]);
                }
            }
            let mut col = wv.colour_at(0.5 * (t0 + t1));
            if x < cx {
                col = util::dim(col, 0.55); // already played
            }
            // Screen y grows downwards: the signal's +1 is at the top.
            let y = |v: f32| cy - v * half_h;
            mesh.add_colored_rect(
                Rect::from_x_y_ranges(x..=x + px, y(shi)..=y(slo)),
                col.gamma_multiply(0.25),
            );
            mesh.add_colored_rect(
                Rect::from_x_y_ranges(x..=x + px, y(hi) - LINE_HALF..=y(lo) + LINE_HALF),
                col,
            );
        }
        painter.add(Shape::mesh(mesh));
    }
}

struct GridLayer<'a>(Grid<'a>);

impl Layer for GridLayer<'_> {
    fn draw(&self, tl: &Timeline) {
        let (painter, rect) = (tl.painter, tl.rect);
        let beats = self.0.beats(tl.view.0, tl.view.1);
        // Each bar's 1 gets its number while there's room for it.
        let bar_w = (4.0 * self.0.beat_secs() / tl.spp()) as f32;
        for (t, bar) in beats {
            let x = tl.x_of(t);
            if let Some(bar) = bar {
                painter.line_segment(
                    [pos2(x, rect.top()), pos2(x, rect.bottom())],
                    Stroke::new(1.5_f32, THEME.downbeat),
                );
                if bar_w > 28.0 {
                    painter.text(
                        pos2(x + 3.0, rect.top() + 1.0),
                        egui::Align2::LEFT_TOP,
                        bar.to_string(),
                        egui::FontId::proportional(9.0),
                        THEME.downbeat,
                    );
                }
            } else {
                let s = Stroke::new(1.0_f32, THEME.beat_tick);
                let tick = rect.height() * 0.18;
                painter.line_segment([pos2(x, rect.top()), pos2(x, rect.top() + tick)], s);
                painter.line_segment([pos2(x, rect.bottom() - tick), pos2(x, rect.bottom())], s);
            }
        }
    }
}

/// Memory cues: a triangle on the bottom edge; a memory loop also underlines its span.
struct MemoryLayer<'a>(&'a [Memory]);

impl Layer for MemoryLayer<'_> {
    fn draw(&self, tl: &Timeline) {
        let (painter, rect) = (tl.painter, tl.rect);
        for m in self.0 {
            let c = THEME.memory_colour(m);
            if let Some(end) = m.end
                && end >= tl.view.0
                && m.start <= tl.view.1
            {
                let span = tl.x_of(m.start).max(rect.left())..=tl.x_of(end).min(rect.right());
                painter.rect_filled(
                    Rect::from_x_y_ranges(span, rect.bottom() - 3.0..=rect.bottom()),
                    0.0,
                    c.gamma_multiply(0.7),
                );
            }
            if tl.shows(m.start) {
                let x = tl.x_of(m.start);
                painter.add(Shape::convex_polygon(
                    vec![
                        pos2(x - 6.0, rect.bottom()),
                        pos2(x, rect.bottom() - 8.0),
                        pos2(x + 6.0, rect.bottom()),
                    ],
                    c,
                    Stroke::NONE,
                ));
            }
        }
    }
}

/// The cue and hot cues: a flag on the top edge, a hot cue's with its tag.
struct CueLayer<'a> {
    cue: Option<f64>,
    hotcues: &'a [Option<f64>],
    hot_labels: &'a [Option<String>],
}

impl Layer for CueLayer<'_> {
    fn draw(&self, tl: &Timeline) {
        let (painter, rect) = (tl.painter, tl.rect);
        let marker = |t: f64, c: Color32, label: &str| {
            if !tl.shows(t) {
                return;
            }
            let x = tl.x_of(t);
            painter.line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(2.0_f32, c),
            );
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(x - 6.0, rect.top()),
                    pos2(x + 6.0, rect.top()),
                    pos2(x, rect.top() + 8.0),
                ],
                c,
                Stroke::NONE,
            ));
            if !label.is_empty() {
                // A tag in the cue's colour beside the flag, like Rekordbox's.
                let galley = painter.layout_no_wrap(
                    label.into(),
                    egui::FontId::proportional(10.0),
                    THEME.bg,
                );
                let tag = Rect::from_min_size(pos2(x + 1.0, rect.top() + 9.0), galley.size())
                    .expand2(vec2(2.0, 0.0))
                    .translate(vec2(2.0, 0.0));
                painter.rect_filled(tag, 2.0, c);
                painter.galley(tag.min + vec2(2.0, 0.0), galley, THEME.bg);
            }
        };
        if let Some(cue) = self.cue {
            marker(cue, THEME.accent, "");
        }
        for (i, h) in self.hotcues.iter().enumerate() {
            if let Some(t) = h {
                let letter = &"ABCDEFGH"[i..i + 1];
                let label = match self.hot_labels.get(i).and_then(Option::as_deref) {
                    Some(l) => format!("{letter} {l}"),
                    None => letter.to_string(),
                };
                marker(*t, THEME.hotcue_colour(i), &label);
            }
        }
    }
}

/// Slip mode's second playhead: where the track has got to underneath (amber: the
/// waveform's own colours are often red).
struct SlipHead(Option<f64>);

impl Layer for SlipHead {
    fn draw(&self, tl: &Timeline) {
        if let Some(t) = self.0.filter(|&t| tl.shows(t)) {
            let x = tl.x_of(t);
            tl.painter.line_segment(
                [pos2(x, tl.rect.top()), pos2(x, tl.rect.bottom())],
                Stroke::new(2.0_f32, THEME.warn),
            );
        }
    }
}

struct Playhead;

impl Layer for Playhead {
    fn draw(&self, tl: &Timeline) {
        if tl.shows(tl.pos) {
            let x = tl.x_of(tl.pos);
            tl.painter.line_segment(
                [pos2(x, tl.rect.top()), pos2(x, tl.rect.bottom())],
                Stroke::new(2.0_f32, THEME.marker),
            );
        }
    }
}

/// Draw the scrolling waveform: `pos` at the centre, `half` track seconds each side.
pub fn scrolling(
    painter: &Painter,
    rect: Rect,
    wave: Option<&DeckWave>,
    pos: f64,
    half: f64,
    marks: &Marks,
) {
    window(painter, rect, wave, (pos - half, pos + half), pos, marks);
}

/// Draw the waveform from `view.0` to `view.1` (track seconds) across `rect`, with the
/// playhead at `pos` (anywhere, even off either edge): what's before it is dimmed as
/// played. The layers, bottom up, as [`Layer`] lists them.
pub fn window(
    painter: &Painter,
    rect: Rect,
    wave: Option<&DeckWave>,
    view: (f64, f64),
    pos: f64,
    marks: &Marks,
) {
    painter.rect_filled(rect, 4.0, THEME.wave_bg);
    let tl = Timeline {
        painter,
        rect,
        view,
        pos,
    };
    let cues = CueLayer {
        cue: marks.cue,
        hotcues: marks.hotcues,
        hot_labels: marks.hot_labels,
    };
    let built_in: [&dyn Layer; 5] = [
        &LoopShade(marks.loop_range, marks.loop_active),
        &WaveLayer(wave),
        &GridLayer(marks.grid),
        &MemoryLayer(marks.memories),
        &cues,
    ];
    for l in built_in {
        l.draw(&tl);
    }
    for o in marks.overlays {
        o.layer.draw(&tl);
    }
    SlipHead(marks.slip).draw(&tl);
    Playhead.draw(&tl);
}

fn overview_image(bands: &[u8], w: usize, h: usize) -> ColorImage {
    let bins = bands.len() / 4;
    let mut img = ColorImage::new([w, h], vec![Color32::TRANSPARENT; w * h]);
    for x in 0..w {
        let a = x * bins / w;
        let b = ((x + 1) * bins / w).max(a + 1).min(bins);
        let (mut peak, mut lo, mut mid, mut hi) = (0u8, 0u32, 0u32, 0u32);
        for i in a..b {
            peak = peak.max(bands[i * 4]);
            lo += bands[i * 4 + 1] as u32;
            mid += bands[i * 4 + 2] as u32;
            hi += bands[i * 4 + 3] as u32;
        }
        let n = (b - a) as u32;
        let c = band_colour((lo / n) as u8, (mid / n) as u8, (hi / n) as u8);
        let amp = (peak as f32 / 255.0 * h as f32 / 2.0) as usize;
        for y in h / 2 - amp.min(h / 2)..(h / 2 + amp).min(h) {
            img.pixels[y * w + x] = c;
        }
    }
    img
}

/// The whole-track strip under the deck header.
pub fn overview(
    painter: &Painter,
    rect: Rect,
    wave: Option<&DeckWave>,
    pos: f64,
    duration: f64,
    marks: &Marks,
    analysing: Option<f64>,
) {
    painter.rect_filled(rect, 3.0, THEME.wave_bg);
    if let Some(tex) = wave.and_then(|w| w.overview.as_ref()) {
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE, // as drawn: no tint
        );
    }
    if duration <= 0.0 {
        return;
    }
    let x_of = |t: f64| rect.left() + (t / duration) as f32 * rect.width();
    if let Some((a, b)) = marks.loop_range {
        painter.rect_filled(
            Rect::from_x_y_ranges(x_of(a)..=x_of(b).max(x_of(a) + 2.0), rect.y_range()),
            0.0,
            if marks.loop_active {
                THEME.loop_shade_overview
            } else {
                THEME.loop_shade_overview_idle
            },
        );
    }
    painter.rect_filled(
        Rect::from_x_y_ranges(rect.left()..=x_of(pos), rect.y_range()),
        0.0,
        THEME.played_shade,
    );
    let tri = |t: f64, c: Color32| {
        let x = x_of(t);
        painter.add(Shape::convex_polygon(
            vec![
                pos2(x - 5.0, rect.top()),
                pos2(x + 5.0, rect.top()),
                pos2(x, rect.top() + 7.0),
            ],
            c,
            Stroke::NONE,
        ));
    };
    for m in marks.memories {
        let x = x_of(m.start);
        painter.add(Shape::convex_polygon(
            vec![
                pos2(x - 4.0, rect.bottom()),
                pos2(x, rect.bottom() - 6.0),
                pos2(x + 4.0, rect.bottom()),
            ],
            THEME.memory_colour(m),
            Stroke::NONE,
        ));
    }
    if let Some(cue) = marks.cue {
        tri(cue, THEME.accent);
    }
    for (i, h) in marks.hotcues.iter().enumerate() {
        if let Some(t) = h {
            tri(*t, THEME.hotcue_colour(i));
        }
    }
    painter.line_segment(
        [pos2(x_of(pos), rect.top()), pos2(x_of(pos), rect.bottom())],
        Stroke::new(2.0_f32, THEME.marker),
    );
    if let Some(p) = analysing {
        let r = Rect::from_min_size(
            pos2(rect.left(), rect.bottom() - 3.0),
            vec2(rect.width() * p as f32, 3.0),
        );
        painter.rect_filled(r, 0.0, THEME.warn);
    }
}

/// A track's thumbnail (128 bins of peak + bands) as a small texture.
pub fn thumbnail(ctx: &egui::Context, id: i64, preview: &[u8]) -> TextureHandle {
    let (w, h) = (128usize, 24usize);
    let mut img = ColorImage::new([w, h], vec![Color32::TRANSPARENT; w * h]);
    for x in 0..w.min(preview.len() / 4) {
        let c = band_colour(preview[x * 4 + 1], preview[x * 4 + 2], preview[x * 4 + 3]);
        let amp = ((preview[x * 4] as f32 / 255.0) * (h as f32 / 2.0 - 1.0)).max(0.5) as usize;
        for y in h / 2 - amp.min(h / 2)..(h / 2 + amp.max(1)).min(h) {
            img.pixels[y * w + x] = c;
        }
    }
    ctx.load_texture(format!("thumb-{id}"), img, TextureOptions::LINEAR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use earshot_engine::beatgrid::{Constant, GridModel};

    /// The grid carries on into the lead-in and past the end, bars numbered as the
    /// deck counts them: 0, -1, … before the first 1.
    #[test]
    fn grid_lines_and_bar_numbers_past_both_ends() {
        // 120 BPM (a bar is 2 s), the first 1 at 0.5 s, a 10 s track.
        let model = GridModel::Constant(Constant::new(120.0, 0.5));
        let g = Beatgrid::from_model(model, 10.0).unwrap();
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;

        // The lead-in: beats before 0 s, the bar before the first numbered 0.
        let lead: Vec<_> = beats(&g, -4.0, 0.6).collect();
        assert_eq!(
            lead.len(),
            10,
            "every half second from -4 s to 0.5 s: {lead:?}"
        );
        assert!(near(lead[0].0, -4.0), "{lead:?}");
        let bars: Vec<_> = lead.iter().filter_map(|&(t, b)| Some((t, b?))).collect();
        assert_eq!(bars.len(), 3, "{lead:?}");
        assert!(near(bars[0].0, -3.5) && bars[0].1 == -1, "{bars:?}");
        assert!(near(bars[1].0, -1.5) && bars[1].1 == 0, "{bars:?}");
        assert!(near(bars[2].0, 0.5) && bars[2].1 == 1, "{bars:?}");

        // Past the end: the beats go on, and so do the bar numbers.
        let tail: Vec<_> = beats(&g, 9.0, 14.0).collect();
        assert!(tail.iter().any(|&(t, _)| t > 13.0), "{tail:?}");
        let bars: Vec<_> = tail.iter().filter_map(|&(t, b)| Some((t, b?))).collect();
        assert_eq!(bars.len(), 2, "{tail:?}");
        assert!(near(bars[0].0, 10.5) && bars[0].1 == 6, "{bars:?}");
        assert!(near(bars[1].0, 12.5) && bars[1].1 == 7, "{bars:?}");
    }
}
