//! Small vector icons for the message box buttons.
//!
//! They are drawn with the painter instead of font glyphs, so they look the
//! same on every machine whatever fonts are installed.

use eframe::egui::{self, Color32, Pos2, Response, Sense, Stroke, Ui, Vec2};

/// Which picture a button shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Paperclip,
    Microphone,
    /// A filled square: "stop recording".
    Stop,
    Gear,
    /// Stacked layers: the installed models.
    Layers,
    /// A circular arrow.
    Refresh,
    Plus,
    /// An arrow leaving a tray.
    Export,
    /// Two overlapping sheets.
    Copy,
    Check,
    ArrowDown,
    /// A pencil, tip down-left: "edit".
    Pencil,
    /// A cross: "clear" or "close".
    Close,
}

/// The light red of the microphone.
pub const MIC_TINT: Color32 = Color32::from_rgb(226, 108, 108);
/// The button fill while recording.
pub const RECORDING_FILL: Color32 = Color32::from_rgb(170, 50, 50);

/// A button with only a picture on it.
///
/// `label` is the button's accessible name (what a screen reader says and what
/// tests look for); `tint` colours the picture (`None` = the normal text
/// colour); `fill` replaces the button background. `id` must be unique among the
/// widgets of the frame.
pub fn icon_button(
    ui: &mut Ui,
    id: egui::Id,
    size: Vec2,
    icon: Icon,
    label: &str,
    tint: Option<Color32>,
    fill: Option<Color32>,
) -> Response {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let response = ui.interact(rect, id, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&response);
        let bg = fill.unwrap_or(visuals.weak_bg_fill);
        let corner = visuals.corner_radius;
        ui.painter().rect(
            rect.expand(visuals.expansion),
            corner,
            bg,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
        let colour = match (tint, fill) {
            (Some(t), None) if response.hovered() => lighten(t),
            (Some(t), _) => t,
            (None, _) => visuals.fg_stroke.color,
        };
        let colour = if ui.is_enabled() {
            colour
        } else {
            colour.gamma_multiply(0.45)
        };
        draw(ui.painter(), rect, icon, colour);
    }
    response
}

fn lighten(c: Color32) -> Color32 {
    let up = |v: u8| v.saturating_add(((255 - v) as f32 * 0.25) as u8);
    Color32::from_rgb(up(c.r()), up(c.g()), up(c.b()))
}

fn draw(painter: &egui::Painter, rect: egui::Rect, icon: Icon, colour: Color32) {
    // The pictures are designed in a box of about 15 units high, y down, centred
    // on (0, 0), and scaled to the button.
    let scale = rect.height() * 0.62 / 15.0;
    let at = |x: f32, y: f32| Pos2::new(rect.center().x + x * scale, rect.center().y + y * scale);
    let stroke = Stroke::new((1.6 * scale).clamp(1.3, 2.2), colour);
    match icon {
        Icon::Paperclip => {
            let points = paperclip_points()
                .into_iter()
                .map(|(x, y)| {
                    // Tilted a little, as paperclip icons usually are.
                    let (s, c) = (0.5f32).sin_cos();
                    at(x * c - y * s, x * s + y * c)
                })
                .collect();
            painter.add(egui::Shape::line(points, stroke));
        }
        Icon::Microphone => {
            let body = egui::Rect::from_min_max(at(-2.6, -7.5), at(2.6, 1.0));
            painter.rect_filled(body, 2.6 * scale, colour);
            // The cup under the capsule, then the stem and the foot.
            let cup: Vec<Pos2> = arc(0.0, -1.5, 5.0, 0.0, std::f32::consts::PI)
                .into_iter()
                .map(|(x, y)| at(x, y))
                .collect();
            painter.add(egui::Shape::line(cup, stroke));
            painter.line_segment([at(0.0, 3.5), at(0.0, 7.0)], stroke);
            painter.line_segment([at(-2.8, 7.0), at(2.8, 7.0)], stroke);
        }
        Icon::Gear => {
            let c = at(0.0, 0.0);
            painter.circle_stroke(c, 4.6 * scale, stroke);
            painter.circle_stroke(c, 1.6 * scale, stroke);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let (s, co) = a.sin_cos();
                painter.line_segment(
                    [at(co * 5.4, s * 5.4), at(co * 7.4, s * 7.4)],
                    Stroke::new(stroke.width * 1.5, colour),
                );
            }
        }
        Icon::Layers => {
            let top: Vec<Pos2> = [
                (0.0, -6.5),
                (7.0, -3.0),
                (0.0, 0.5),
                (-7.0, -3.0),
                (0.0, -6.5),
            ]
            .iter()
            .map(|&(x, y)| at(x, y))
            .collect();
            painter.add(egui::Shape::line(top, stroke));
            for dy in [3.5, 7.0] {
                let chevron: Vec<Pos2> = [(-7.0, -3.0 + dy), (0.0, 0.5 + dy), (7.0, -3.0 + dy)]
                    .iter()
                    .map(|&(x, y)| at(x, y))
                    .collect();
                painter.add(egui::Shape::line(chevron, stroke));
            }
        }
        Icon::Refresh => {
            use std::f32::consts::PI;
            let (a0, a1) = (0.35 * PI, 1.95 * PI);
            let arc_points: Vec<Pos2> = arc(0.0, 0.0, 5.5, a0, a1)
                .into_iter()
                .map(|(x, y)| at(x, y))
                .collect();
            painter.add(egui::Shape::line(arc_points, stroke));
            // The arrow head at the end of the arc, pointing along it.
            let (s, c) = a1.sin_cos();
            let end = (c * 5.5, s * 5.5);
            let tangent = (-s, c);
            let tip = (end.0 + tangent.0 * 3.4, end.1 + tangent.1 * 3.4);
            let left = (end.0 + c * 3.0, end.1 + s * 3.0);
            let right = (end.0 - c * 3.0, end.1 - s * 3.0);
            painter.add(egui::Shape::convex_polygon(
                vec![at(tip.0, tip.1), at(left.0, left.1), at(right.0, right.1)],
                colour,
                Stroke::NONE,
            ));
        }
        Icon::Plus => {
            painter.line_segment([at(-5.5, 0.0), at(5.5, 0.0)], stroke);
            painter.line_segment([at(0.0, -5.5), at(0.0, 5.5)], stroke);
        }
        Icon::Export => {
            let tray: Vec<Pos2> = [(-6.0, 0.5), (-6.0, 6.5), (6.0, 6.5), (6.0, 0.5)]
                .iter()
                .map(|&(x, y)| at(x, y))
                .collect();
            painter.add(egui::Shape::line(tray, stroke));
            painter.line_segment([at(0.0, 3.5), at(0.0, -7.0)], stroke);
            let head: Vec<Pos2> = [(-3.5, -3.5), (0.0, -7.0), (3.5, -3.5)]
                .iter()
                .map(|&(x, y)| at(x, y))
                .collect();
            painter.add(egui::Shape::line(head, stroke));
        }
        Icon::Copy => {
            let front = egui::Rect::from_min_max(at(-6.0, -3.0), at(3.0, 6.5));
            painter.rect_stroke(front, 1.5, stroke, egui::StrokeKind::Middle);
            let back: Vec<Pos2> = [
                (-3.0, -3.0),
                (-3.0, -6.5),
                (6.0, -6.5),
                (6.0, 3.0),
                (3.0, 3.0),
            ]
            .iter()
            .map(|&(x, y)| at(x, y))
            .collect();
            painter.add(egui::Shape::line(back, stroke));
        }
        Icon::ArrowDown => {
            painter.line_segment([at(0.0, -6.0), at(0.0, 6.0)], stroke);
            let head: Vec<Pos2> = [(-4.5, 1.5), (0.0, 6.0), (4.5, 1.5)]
                .iter()
                .map(|&(x, y)| at(x, y))
                .collect();
            painter.add(egui::Shape::line(head, stroke));
        }
        Icon::Check => {
            let tick: Vec<Pos2> = [(-5.5, 0.5), (-1.5, 4.5), (5.5, -4.5)]
                .iter()
                .map(|&(x, y)| at(x, y))
                .collect();
            painter.add(egui::Shape::line(
                tick,
                Stroke::new(stroke.width * 1.2, colour),
            ));
        }
        Icon::Pencil => {
            // Laid out along the diagonal: `u` runs up-right, `v` across it.
            let (d, n) = ((0.707f32, -0.707f32), (0.707f32, 0.707f32));
            let p = |u: f32, v: f32| at(u * d.0 + v * n.0, u * d.1 + v * n.1);
            let outline = vec![
                p(-3.5, -2.2),
                p(7.0, -2.2),
                p(7.0, 2.2),
                p(-3.5, 2.2),
                p(-7.5, 0.0),
                p(-3.5, -2.2),
            ];
            painter.add(egui::Shape::line(outline, stroke));
            painter.line_segment([p(4.5, -2.2), p(4.5, 2.2)], stroke);
        }
        Icon::Close => {
            painter.line_segment([at(-4.5, -4.5), at(4.5, 4.5)], stroke);
            painter.line_segment([at(4.5, -4.5), at(-4.5, 4.5)], stroke);
        }
        Icon::Stop => {
            let half = 4.2 * scale;
            painter.rect_filled(
                egui::Rect::from_center_size(rect.center(), Vec2::splat(half * 2.0)),
                1.5,
                colour,
            );
        }
    }
}

/// Radii (0..=1) of the three dots of the "thinking" animation at `time`
/// seconds: a wave that runs from the first dot to the last.
pub fn dot_sizes(time: f64) -> [f32; 3] {
    let mut out = [0.0; 3];
    for (i, size) in out.iter_mut().enumerate() {
        let phase = time * std::f64::consts::TAU * 1.1 - i as f64 * 0.9;
        *size = (0.5 + 0.5 * phase.sin()) as f32;
    }
    out
}

/// Three dots that swell and shrink in turn: the model is busy. Keeps the
/// window repainting while it is shown.
pub fn thinking_dots(ui: &mut Ui, colour: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(30.0, 16.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let sizes = dot_sizes(ui.input(|i| i.time));
        for (i, size) in sizes.iter().enumerate() {
            let centre = Pos2::new(rect.left() + 6.0 + i as f32 * 9.0, rect.center().y);
            let radius = 1.8 + 2.2 * size;
            ui.painter()
                .circle_filled(centre, radius, colour.gamma_multiply(0.45 + 0.55 * size));
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(40));
    }
    response
}

/// Points of an arc: centre (cx, cy), radius, from angle `a0` to `a1`
/// (radians, y down, so 0..PI is the lower half).
fn arc(cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Vec<(f32, f32)> {
    const STEPS: usize = 12;
    (0..=STEPS)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / STEPS as f32;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

/// A paperclip as one line: inner tail up, over a small top, down and round the
/// bottom, up the outside, over a big top and down the other side.
fn paperclip_points() -> Vec<(f32, f32)> {
    use std::f32::consts::PI;
    let mut p = vec![(-1.0, 1.5), (-1.0, -3.5)];
    p.extend(arc(0.0, -3.5, 1.0, PI, 2.0 * PI)); // small top, left to right
    p.push((1.0, 4.5));
    p.extend(arc(-1.0, 4.5, 2.0, 0.0, PI)); // bottom, right to left
    p.push((-3.0, -5.0));
    p.extend(arc(0.0, -5.0, 3.0, PI, 2.0 * PI)); // big top, left to right
    p.push((3.0, 3.0));
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thinking_dots_move_and_stay_in_range() {
        let a = dot_sizes(0.0);
        let b = dot_sizes(0.2);
        assert_ne!(a, b, "the animation changes with time");
        assert!(a[0] != a[2], "the dots are out of step: {a:?}");
        for t in 0..200 {
            for v in dot_sizes(t as f64 * 0.05) {
                assert!((0.0..=1.0).contains(&v), "{v}");
            }
        }
    }

    #[test]
    fn the_paperclip_is_one_connected_line_of_a_sensible_size() {
        let p = paperclip_points();
        let (min_x, max_x) = p.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (x, _)| {
            (lo.min(*x), hi.max(*x))
        });
        let (min_y, max_y) = p.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (_, y)| {
            (lo.min(*y), hi.max(*y))
        });
        assert!(max_x - min_x < 8.0 && max_y - min_y < 16.0);
        for pair in p.windows(2) {
            let d = ((pair[0].0 - pair[1].0).powi(2) + (pair[0].1 - pair[1].1).powi(2)).sqrt();
            assert!(d < 11.0, "a gap in the line: {pair:?}");
        }
    }
}
