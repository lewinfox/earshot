//! Sharp text in a zoomed [`egui::Scene`]. The Scene zooms by scaling what's already
//! drawn, so text rasterised at its 1:1 size is stretched (blurry) zoomed in and
//! squashed zoomed out (egui#4813). [`sharpen`] lays each text shape drawn in it out
//! again from its own layout job at the zoomed size, then shrinks it back: the Scene's
//! scaling brings it to the size it's shown at, rasterised for that size. Nothing
//! that draws in the Scene changes.

use std::sync::Arc;

use egui::emath::TSTransform;
use egui::epaint::text::{FontsView, LayoutJob};
use egui::layers::ShapeIdx;
use egui::{LayerId, Shape};

/// The zooms text is laid out for: the Scene's, to the nearest of these steps, so
/// the font atlas holds a few sizes of each glyph rather than one per zoom.
const STEPS: f32 = 8.0;

/// Where the Scene's content starts in its layer, taken before it's drawn.
pub fn mark(ui: &egui::Ui) -> (LayerId, ShapeIdx) {
    let layer = ui.layer_id();
    let at = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
    (layer, at)
}

/// Lay out again, for `zoom`, the text drawn in `layer` since `from` (see [`mark`]).
pub fn sharpen(ctx: &egui::Context, (layer, from): (LayerId, ShapeIdx), zoom: f32) {
    let k = (zoom * STEPS).round() / STEPS;
    if k <= 0.0 || (k - 1.0).abs() < 1e-3 {
        return;
    }
    // Out of the layer (the fonts can't be reached while it's held), sharpened, back.
    let end = ctx.graphics_mut(|g| g.entry(layer).next_idx());
    let mut shapes: Vec<Shape> = (from.0..end.0)
        .map(|i| {
            let mut s = Shape::Noop;
            ctx.graphics_mut(|g| {
                g.entry(layer).mutate_shape(ShapeIdx(i), |c| {
                    s = std::mem::replace(&mut c.shape, Shape::Noop)
                })
            });
            s
        })
        .collect();
    ctx.fonts_mut(|f| {
        for s in &mut shapes {
            sharpen_shape(f, s, k);
        }
    });
    ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        for (i, s) in (from.0..).zip(shapes) {
            list.mutate_shape(ShapeIdx(i), |c| c.shape = s);
        }
    });
}

fn sharpen_shape(fonts: &mut FontsView<'_>, shape: &mut Shape, k: f32) {
    match shape {
        Shape::Vec(v) => {
            for s in v {
                sharpen_shape(fonts, s, k);
            }
        }
        Shape::Text(t) if !t.galley.is_empty() => {
            t.galley = fonts.layout_job(scaled(&t.galley.job, k));
            // Shrunk back about where it's drawn (the underline is the shape's own,
            // in its final size already).
            let (pos, underline) = (t.pos, t.underline);
            t.transform(
                TSTransform::from_translation(pos.to_vec2())
                    * TSTransform::from_scaling(1.0 / k)
                    * TSTransform::from_translation(-pos.to_vec2()),
            );
            t.underline = underline;
        }
        _ => {}
    }
}

/// `job` with every length in it `k` times as long.
fn scaled(job: &Arc<LayoutJob>, k: f32) -> LayoutJob {
    let mut job = LayoutJob::clone(job);
    for s in &mut job.sections {
        let f = &mut s.format;
        s.leading_space *= k;
        f.font_id.size *= k;
        f.extra_letter_spacing *= k;
        f.expand_bg *= k;
        f.underline.width *= k;
        f.strikethrough.width *= k;
        if let Some(h) = &mut f.line_height {
            *h *= k;
        }
    }
    job.wrap.max_width *= k;
    job.first_row_min_height *= k;
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Laid out again for a zoom, text keeps its size in the Scene and its lines.
    #[test]
    fn sharpened_text_keeps_its_size() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let at = mark(ui);
                let job = LayoutJob::simple(
                    "A title that truncates".into(),
                    egui::FontId::proportional(13.0),
                    egui::Color32::WHITE,
                    80.0,
                );
                let galley = ui.painter().layout_job(job);
                let (before, rows) = (galley.rect, galley.rows.len());
                ui.painter()
                    .galley(egui::pos2(10.0, 10.0), galley, egui::Color32::WHITE);
                sharpen(ctx, at, 1.5);
                let after = ctx.graphics_mut(|g| {
                    g.entry(at.0)
                        .all_entries()
                        .skip(at.1.0)
                        .find_map(|c| match &c.shape {
                            Shape::Text(t) => Some((t.pos, t.galley.clone())),
                            _ => None,
                        })
                        .unwrap()
                });
                assert_eq!(after.0, egui::pos2(10.0, 10.0));
                assert_eq!(after.1.job.sections[0].format.font_id.size, 13.0 * 1.5);
                assert!(
                    (after.1.rect.width() - before.width()).abs() < 1.0,
                    "{after:?} {before:?}"
                );
                assert!((after.1.rect.height() - before.height()).abs() < 1.0);
                assert_eq!(after.1.rows.len(), rows, "wrapped the same");
            });
        });
    }
}
