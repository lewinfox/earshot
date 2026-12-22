//! A vertical stack of icons that opens one pane at a time, like Rekordbox's: left
//! of the library it picks the source (what we're operating on); on the right it
//! opens side panes such as the suggestions. Clicking the open one closes it.
//! Something dragged over an icon highlights it, and held there for [`SPRING`] opens
//! its pane, so it can be dropped there.

use std::borrow::Cow;

use egui::{Align2, Color32, FontId, Id, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::ui::theme::THEME;

/// The stack's width; each icon is a square this size.
pub const WIDTH: f32 = 30.0;

/// How long a drag rests on something before it opens, s.
const SPRING: f64 = 0.5;

/// Spring-loading: true once, when a drag has been `over` the thing `id` names for
/// [`SPRING`]. Not again until it has left and come back.
pub fn spring(ui: &Ui, id: Id, over: bool) -> bool {
    let id = id.with("drag-over");
    if !over {
        ui.data_mut(|d| d.remove::<f64>(id));
        return false;
    }
    let now = ui.input(|i| i.time);
    let start = ui.data_mut(|d| *d.get_temp_mut_or(id, now));
    if start == f64::INFINITY {
        return false; // opened already
    }
    if now - start < SPRING {
        ui.ctx().request_repaint();
        return false;
    }
    ui.data_mut(|d| d.insert_temp(id, f64::INFINITY));
    true
}

/// One icon in a stack.
pub struct StackItem<T> {
    pub id: T,
    /// A glyph the default fonts have, or a few letters ("RB").
    pub icon: Cow<'static, str>,
    pub tip: Cow<'static, str>,
    /// Greyed out (a placeholder for what isn't built yet, or not set up).
    pub enabled: bool,
    /// A small light in its corner (a USB stick's: safe to remove or not).
    pub light: Option<Color32>,
    /// A gap above it, starting a group.
    pub gap: bool,
    /// Right-clicking it opens a menu ([`icon_stack_with_menu`]'s).
    pub menu: bool,
}

impl<T> StackItem<T> {
    pub const fn new(id: T, icon: &'static str, tip: &'static str) -> StackItem<T> {
        StackItem {
            id,
            icon: Cow::Borrowed(icon),
            tip: Cow::Borrowed(tip),
            enabled: true,
            light: None,
            gap: false,
            menu: false,
        }
    }
}

/// Which side of the stack its panes open on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Opens {
    Left,
    Right,
}

/// Draw the stack with `open` lit. Returns what was clicked: `Some(new)`, where `new`
/// is the item to open, or `None` to close the open one.
pub fn icon_stack<T: Copy + PartialEq>(
    ui: &mut Ui,
    items: &[StackItem<T>],
    open: Option<T>,
    opens: Opens,
) -> Option<Option<T>> {
    icon_stack_with_menu(ui, items, open, opens, false, |_, _| {})
}

/// [`icon_stack`], where right-clicking an item with [`StackItem::menu`] opens a
/// menu `menu` fills in. `cursor`: outline the open item, as the browse knob's
/// highlight.
pub fn icon_stack_with_menu<T: Copy + PartialEq>(
    ui: &mut Ui,
    items: &[StackItem<T>],
    open: Option<T>,
    opens: Opens,
    cursor: bool,
    mut menu: impl FnMut(&mut Ui, T),
) -> Option<Option<T>> {
    let mut picked = None;
    // More icons than the pane is tall (a short window): they scroll, with no bar
    // (there's no room for one), rather than run on under what's below.
    egui::ScrollArea::vertical()
        .id_salt(("icon-stack", opens == Opens::Left))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(WIDTH);
                ui.spacing_mut().item_spacing.y = 4.0;
                for it in items {
                    if it.gap {
                        let (r, _) = ui.allocate_exact_size(vec2(WIDTH, 9.0), Sense::hover());
                        ui.painter().hline(
                            r.x_range().shrink(6.0),
                            r.center().y,
                            Stroke::new(1.0_f32, THEME.line),
                        );
                    }
                    let on = open == Some(it.id);
                    let sense = if it.enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    };
                    let (rect, resp) = ui.allocate_exact_size(vec2(WIDTH, WIDTH), sense);
                    // Named by its tip for screen readers (and tests), while all of it shows
                    // (one scrolled part-way out of the pane isn't there to press).
                    if ui.clip_rect().expand(0.5).contains_rect(rect) {
                        resp.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::Button,
                                it.enabled,
                                on,
                                &*it.tip,
                            )
                        });
                    }
                    let p = ui.painter();
                    // (Nothing else is "hovered" while something is dragged.)
                    let dragged_over = it.enabled
                        && egui::DragAndDrop::has_any_payload(ui.ctx())
                        && resp.contains_pointer();
                    let fill = if on || dragged_over || (resp.hovered() && it.enabled) {
                        THEME.panel_2
                    } else {
                        THEME.panel
                    };
                    p.rect(
                        rect,
                        4,
                        fill,
                        Stroke::new(
                            1.0_f32,
                            match (dragged_over, on) {
                                (true, _) => THEME.accent,
                                (_, true) => THEME.line,
                                _ => fill,
                            },
                        ),
                        StrokeKind::Inside,
                    );
                    if on {
                        // A bar on the edge nearest the pane it opens.
                        let bar = match opens {
                            Opens::Left => {
                                Rect::from_min_max(rect.min, pos2(rect.left() + 2.0, rect.bottom()))
                            }
                            Opens::Right => {
                                Rect::from_min_max(pos2(rect.right() - 2.0, rect.top()), rect.max)
                            }
                        };
                        p.rect_filled(bar, 1, THEME.accent);
                        if cursor {
                            p.rect_stroke(rect, 4, THEME.cursor_stroke(), StrokeKind::Outside);
                        }
                    }
                    let colour = match (it.enabled, on || dragged_over) {
                        (false, _) => THEME.line,
                        (true, true) => THEME.text,
                        (true, false) => THEME.muted,
                    };
                    // Letters are smaller than a glyph.
                    let size = if it.icon.chars().count() > 1 {
                        10.0
                    } else {
                        15.0
                    };
                    p.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        &*it.icon,
                        FontId::proportional(size),
                        colour,
                    );
                    if let Some(light) = it.light {
                        p.circle_filled(rect.right_top() + vec2(-6.0, 6.0), 3.5, light);
                    }
                    let resp = resp.on_hover_text(&*it.tip);
                    if resp.clicked() {
                        picked = Some((!on).then_some(it.id));
                    }
                    if it.menu {
                        resp.context_menu(|ui| menu(ui, it.id));
                    }
                    // Spring-loaded while something is dragged over it.
                    if spring(ui, resp.id, dragged_over && !on) {
                        picked = Some(Some(it.id));
                    }
                }
            });
        });
    picked
}
