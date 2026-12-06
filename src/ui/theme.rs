//! The look of the whole window: one palette, one scale of corner radii, soft
//! dividers. Everything that draws itself reads from here, so the panels, cards,
//! buttons and chips stay consistent in both themes.

use egui::{Color32, CornerRadius, Margin, Shadow, Stroke, Theme};

/// Corner radius of small things: buttons, inputs, chips' insides.
pub const RADIUS_SMALL: u8 = 6;
/// Corner radius of cards, popups and chat messages.
pub const RADIUS_CARD: u8 = 10;

/// Amber: something to look at (a warning, an edited file, a nearly full context).
pub const WARN: Color32 = Color32::from_rgb(230, 170, 60);
/// Soft red for a message about something that failed.
pub const ERROR: Color32 = Color32::LIGHT_RED;
/// Strong red: the context is full, a limit is exceeded.
pub const DANGER: Color32 = Color32::from_rgb(210, 80, 80);
/// Green: it worked, it is loaded, it is in use.
pub const OK: Color32 = Color32::from_rgb(90, 190, 120);
/// Calm green fill of the context bar.
pub const FILL_OK: Color32 = Color32::from_rgb(60, 150, 95);
/// Light blue: the model is working.
pub const BUSY: Color32 = Color32::from_rgb(130, 160, 230);

/// The colour for how full the context is: calm, amber or red.
pub fn level_colour(level: crate::context::Level) -> Color32 {
    use crate::context::Level;
    match level {
        Level::Normal => FILL_OK,
        Level::High => WARN,
        Level::Critical => DANGER,
    }
}

/// Colours of a diff: added lines, removed lines, hunk headers. Darker in the
/// light theme so they stay readable on a light background.
pub fn diff_colours(dark: bool) -> (Color32, Color32, Color32) {
    if dark {
        (
            Color32::from_rgb(130, 205, 130),
            Color32::from_rgb(240, 130, 130),
            Color32::from_rgb(120, 175, 235),
        )
    } else {
        (
            Color32::from_rgb(20, 110, 20),
            Color32::from_rgb(170, 30, 30),
            Color32::from_rgb(30, 80, 160),
        )
    }
}

/// The accent colour (selection, the Send button, the active chat).
/// The highlighter behind text that matches a search, and the text on it.
pub fn find_mark(dark: bool) -> (Color32, Color32) {
    if dark {
        (Color32::from_rgb(120, 95, 25), Color32::WHITE)
    } else {
        (Color32::from_rgb(255, 220, 105), Color32::BLACK)
    }
}

pub fn accent(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(84, 140, 230)
    } else {
        Color32::from_rgb(46, 104, 200)
    }
}

/// A calm tint of the accent for backgrounds (the active chat, your messages).
pub fn accent_soft(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(30, 44, 72)
    } else {
        Color32::from_rgb(224, 235, 252)
    }
}

/// The background of chips and cards: one step off the panel colour.
pub fn raised(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(38, 40, 46)
    } else {
        Color32::from_rgb(236, 239, 244)
    }
}

/// The colour of dividers and card borders.
pub fn hairline(dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(52, 55, 62)
    } else {
        Color32::from_rgb(214, 218, 226)
    }
}

/// Quiet secondary text.
pub fn muted(dark: bool) -> Color32 {
    if dark {
        Color32::from_gray(140)
    } else {
        Color32::from_gray(110)
    }
}

/// Installs the palette for both themes. Call it once at start-up.
pub fn apply(ctx: &egui::Context) {
    ctx.style_mut_of(Theme::Dark, |style| paint(style, true));
    ctx.style_mut_of(Theme::Light, |style| paint(style, false));
}

fn paint(style: &mut egui::Style, dark: bool) {
    let accent = accent(dark);
    let line = hairline(dark);
    let v = &mut style.visuals;

    let (panel, window, extreme, faint) = if dark {
        (
            Color32::from_rgb(24, 25, 28),
            Color32::from_rgb(32, 33, 38),
            Color32::from_rgb(15, 16, 18),
            Color32::from_rgb(32, 34, 38),
        )
    } else {
        (
            Color32::from_rgb(246, 247, 249),
            Color32::WHITE,
            Color32::WHITE,
            Color32::from_rgb(238, 240, 244),
        )
    };
    v.panel_fill = panel;
    v.window_fill = window;
    v.extreme_bg_color = extreme;
    v.faint_bg_color = faint;
    v.window_stroke = Stroke::new(1.0, line);
    v.selection.bg_fill = accent.gamma_multiply(if dark { 0.55 } else { 0.35 });
    v.selection.stroke = Stroke::new(1.0, accent);
    v.hyperlink_color = if dark {
        Color32::from_rgb(120, 170, 250)
    } else {
        Color32::from_rgb(36, 90, 190)
    };

    let (idle, hover, press) = if dark {
        (
            Color32::from_rgb(46, 48, 55),
            Color32::from_rgb(58, 61, 70),
            Color32::from_rgb(70, 74, 85),
        )
    } else {
        (
            Color32::from_rgb(232, 235, 241),
            Color32::from_rgb(221, 226, 235),
            Color32::from_rgb(208, 215, 228),
        )
    };
    let small = CornerRadius::same(RADIUS_SMALL);
    let w = &mut v.widgets;
    w.noninteractive.bg_stroke = Stroke::new(1.0, line);
    w.noninteractive.corner_radius = small;
    for (state, fill) in [
        (&mut w.inactive, idle),
        (&mut w.hovered, hover),
        (&mut w.active, press),
    ] {
        state.weak_bg_fill = fill;
        state.bg_fill = fill;
        state.corner_radius = small;
    }
    w.inactive.bg_stroke = Stroke::new(1.0, Color32::TRANSPARENT);
    w.hovered.bg_stroke = Stroke::new(1.0, line);
    w.active.bg_stroke = Stroke::new(1.0, accent.gamma_multiply(0.7));
    w.open.corner_radius = small;
    // Text: bright enough to read for long stretches, never pure white or black.
    let (quiet, normal, bright, peak) = if dark {
        (
            Color32::from_rgb(196, 200, 208),
            Color32::from_rgb(212, 216, 224),
            Color32::from_rgb(236, 239, 245),
            Color32::WHITE,
        )
    } else {
        (
            Color32::from_rgb(52, 57, 66),
            Color32::from_rgb(40, 44, 52),
            Color32::from_rgb(20, 24, 32),
            Color32::BLACK,
        )
    };
    w.noninteractive.fg_stroke = Stroke::new(1.0, quiet);
    w.inactive.fg_stroke = Stroke::new(1.0, normal);
    w.hovered.fg_stroke = Stroke::new(1.5, bright);
    w.active.fg_stroke = Stroke::new(2.0, peak);

    v.window_corner_radius = CornerRadius::same(RADIUS_CARD);
    v.menu_corner_radius = CornerRadius::same(8);
    let shadow = |blur: u8, alpha: u8| Shadow {
        offset: [0, 4],
        blur,
        spread: 0,
        color: Color32::from_black_alpha(alpha),
    };
    v.window_shadow = shadow(18, if dark { 90 } else { 40 });
    v.popup_shadow = shadow(12, if dark { 90 } else { 40 });

    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    style.spacing.item_spacing = egui::vec2(8.0, 4.0);
    style.spacing.window_margin = Margin::same(10);
}

/// A soft shadow under the top bar: a few lines that fade out downwards.
pub fn paint_drop_shadow(ctx: &egui::Context, bar: egui::Rect) {
    let dark = ctx.global_style().visuals.dark_mode;
    let top = if dark { 46u8 } else { 22 };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::unique("top_bar_shadow"),
    ));
    const STEPS: u8 = 6;
    for step in 0..STEPS {
        let fade = 1.0 - f32::from(step) / f32::from(STEPS);
        let alpha = f32::from(top) * fade * fade;
        let y = bar.bottom() + 1.0 + f32::from(step);
        painter.hline(
            bar.x_range(),
            y,
            Stroke::new(1.0, Color32::from_black_alpha(alpha as u8)),
        );
    }
}

/// The height of a chip, so rows that may hold chips can keep their height when they hold none.
pub fn chip_height(ui: &egui::Ui) -> f32 {
    let font = egui::TextStyle::Small.resolve(ui.style());
    ui.fonts_mut(|f| f.row_height(&font)) + 4.0
}

/// A small chip: a rounded plate with one short piece of text. Returns the response.
pub fn chip(ui: &mut egui::Ui, text: impl Into<String>, colour: Option<Color32>) -> egui::Response {
    let dark = ui.visuals().dark_mode;
    let text = egui::RichText::new(text.into())
        .small()
        .color(colour.unwrap_or_else(|| muted(dark)));
    egui::Frame::new()
        .fill(raised(dark))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend))
        })
        .response
}

/// The title of a section in the side panels: small, spaced, quiet bold text.
pub fn section_title(ui: &mut egui::Ui, text: &str) {
    let dark = ui.visuals().dark_mode;
    ui.add_space(2.0);
    ui.label(
        egui::RichText::new(text)
            .small()
            .strong()
            .extra_letter_spacing(0.8)
            .color(muted(dark)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_themes_get_their_own_palette() {
        let ctx = egui::Context::default();
        apply(&ctx);
        let dark = ctx.style_of(Theme::Dark);
        let light = ctx.style_of(Theme::Light);
        assert!(dark.visuals.panel_fill.r() < 60, "dark panels are dark");
        assert!(light.visuals.panel_fill.r() > 200, "light panels are light");
        assert_eq!(
            dark.visuals.widgets.inactive.corner_radius,
            CornerRadius::same(RADIUS_SMALL)
        );
        assert_eq!(
            light.visuals.window_corner_radius,
            CornerRadius::same(RADIUS_CARD)
        );
    }

    #[test]
    fn text_stays_readable_on_every_plate() {
        // Contrast of secondary text on the raised plate and of white text on the accent.
        fn luminance(c: Color32) -> f32 {
            let f = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        }
        fn contrast(a: Color32, b: Color32) -> f32 {
            let (a, b) = (luminance(a), luminance(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }
        for dark in [true, false] {
            assert!(
                contrast(muted(dark), raised(dark)) >= 3.0,
                "muted text on a chip (dark={dark})"
            );
            assert!(
                contrast(Color32::WHITE, accent(dark)) >= 3.0,
                "white on the accent (dark={dark})"
            );
        }
    }
}
