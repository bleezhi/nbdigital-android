//! Shared custom look & feel and painted widgets for the NBDigital apps.
use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Margin, Pos2, Rect, Response, RichText,
    Rounding, Sense, Stroke, TextStyle, Ui, Vec2};

pub const BG: Color32 = Color32::from_rgb(9, 13, 20);
pub const BG_DEEP: Color32 = Color32::from_rgb(6, 9, 14);
pub const PANEL: Color32 = Color32::from_rgb(16, 23, 34);
pub const PANEL_HI: Color32 = Color32::from_rgb(22, 31, 46);
pub const HOVER: Color32 = Color32::from_rgb(30, 42, 60);
pub const BORDER: Color32 = Color32::from_rgb(36, 48, 67);
pub const TEXT: Color32 = Color32::from_rgb(224, 232, 242);
pub const MUTED: Color32 = Color32::from_rgb(124, 142, 166);
pub const ACCENT: Color32 = Color32::from_rgb(0, 224, 198);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(0, 148, 136);
pub const AMBER: Color32 = Color32::from_rgb(255, 184, 76);
pub const RED: Color32 = Color32::from_rgb(255, 92, 102);
pub const GREEN: Color32 = Color32::from_rgb(86, 230, 140);
pub const BLUE: Color32 = Color32::from_rgb(96, 165, 250);

pub fn alpha(c: Color32, a: u8) -> Color32 { Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a) }
pub fn mono(size: f32) -> FontId { FontId::new(size, FontFamily::Monospace) }
pub fn prop(size: f32) -> FontId { FontId::new(size, FontFamily::Proportional) }

/// Install the custom dark theme (replaces egui's stock look).
pub fn install(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.window_stroke = Stroke::new(1.0_f32, BORDER);
    v.window_rounding = Rounding::same(14.0);
    v.menu_rounding = Rounding::same(10.0);
    v.extreme_bg_color = BG_DEEP;
    v.faint_bg_color = PANEL_HI;
    v.code_bg_color = PANEL_HI;
    v.selection = egui::style::Selection { bg_fill: alpha(ACCENT, 60), stroke: Stroke::new(1.0_f32, ACCENT) };
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = AMBER;
    v.error_fg_color = RED;
    let r = Rounding::same(8.0);
    v.widgets.noninteractive = egui::style::WidgetVisuals {
        bg_fill: PANEL, weak_bg_fill: PANEL, bg_stroke: Stroke::new(1.0_f32, BORDER),
        rounding: Rounding::same(10.0), fg_stroke: Stroke::new(1.0_f32, TEXT), expansion: 0.0,
    };
    v.widgets.inactive = egui::style::WidgetVisuals {
        bg_fill: PANEL_HI, weak_bg_fill: PANEL_HI, bg_stroke: Stroke::new(1.0_f32, BORDER),
        rounding: r, fg_stroke: Stroke::new(1.0_f32, TEXT), expansion: 0.0,
    };
    v.widgets.hovered = egui::style::WidgetVisuals {
        bg_fill: HOVER, weak_bg_fill: HOVER, bg_stroke: Stroke::new(1.0_f32, ACCENT_DIM),
        rounding: r, fg_stroke: Stroke::new(1.0_f32, Color32::WHITE), expansion: 0.0,
    };
    v.widgets.active = egui::style::WidgetVisuals {
        bg_fill: ACCENT, weak_bg_fill: ACCENT, bg_stroke: Stroke::new(1.0_f32, ACCENT),
        rounding: r, fg_stroke: Stroke::new(1.0_f32, BG), expansion: 0.0,
    };
    v.widgets.open = v.widgets.hovered;
    v.slider_trailing_fill = true;
    let shadow = egui::epaint::Shadow {
        offset: Vec2::new(0.0, 8.0), blur: 24.0, spread: 0.0,
        color: Color32::from_black_alpha(120),
    };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 8.0);
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.interact_size = Vec2::new(40.0, 28.0);
        s.spacing.slider_width = 150.0;
        s.spacing.window_margin = Margin::same(14.0);
        s.spacing.scroll.bar_width = 6.0;
        s.text_styles.insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Button, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Heading, FontId::new(22.0, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace));
    });
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::same(14.0))
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_frame().show(ui, add).inner
}

pub fn card_titled<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    card(ui, |ui| {
        section_title(ui, title);
        add(ui)
    })
}

pub fn section_title(ui: &mut Ui, title: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(3.0, 11.0), Sense::hover());
        ui.painter().rect_filled(rect, Rounding::same(2.0), ACCENT);
        ui.label(RichText::new(title.to_uppercase()).font(prop(10.5)).color(MUTED).strong());
    });
    ui.add_space(1.0);
}

pub fn pill(ui: &mut Ui, text: &str, color: Color32) -> Response {
    egui::Frame::none()
        .fill(alpha(color, 32))
        .stroke(Stroke::new(1.0_f32, alpha(color, 150)))
        .rounding(Rounding::same(20.0))
        .inner_margin(Margin::symmetric(10.0, 4.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(mono(11.0)).color(color).strong());
        })
        .response
}

pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, current: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    egui::Frame::none()
        .fill(BG_DEEP)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::same(3.0))
        .show(ui, |ui| {
            let avail = ui.available_width();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(3.0, 3.0);
                let gap = 3.0 * options.len().saturating_sub(1) as f32;
                let w = ((avail - 6.0 - gap) / options.len().max(1) as f32).max(30.0);
                for (val, label) in options {
                    let sel = *current == *val;
                    let btn = egui::Button::new(
                        RichText::new(*label).font(prop(12.0))
                            .color(if sel { BG } else { TEXT }).strong())
                        .fill(if sel { ACCENT } else { Color32::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .rounding(Rounding::same(7.0))
                        .min_size(Vec2::new(w, 26.0));
                    if ui.add(btn).clicked() {
                        if !sel { changed = true; }
                        *current = *val;
                    }
                }
            });
        });
    changed
}

pub fn metric(ui: &mut Ui, label: &str, value: &str, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 19.0), Sense::hover());
    let p = ui.painter();
    p.text(rect.left_center(), Align2::LEFT_CENTER, label, prop(12.0), MUTED);
    p.text(rect.right_center(), Align2::RIGHT_CENTER, value, mono(12.0), color);
}

pub fn stat_tile(ui: &mut Ui, label: &str, value: &str, sub: &str, color: Color32) {
    egui::Frame::none()
        .fill(BG_DEEP)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(12.0, 10.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(label.to_uppercase()).font(prop(9.5)).color(MUTED).strong());
            ui.label(RichText::new(value).font(mono(17.0)).color(color).strong());
            if !sub.is_empty() {
                ui.label(RichText::new(sub).font(prop(10.5)).color(MUTED));
            }
        });
}

pub fn channel_chip(ui: &mut Ui, label: &str, active: bool, found: bool, width: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
    let hover = resp.hovered();
    let fill = if active { ACCENT } else if hover { HOVER } else { PANEL_HI };
    let stroke = if active { Stroke::new(1.0_f32, ACCENT) }
        else if hover { Stroke::new(1.0_f32, ACCENT_DIM) }
        else { Stroke::new(1.0_f32, BORDER) };
    let p = ui.painter();
    p.rect(rect, Rounding::same(8.0), fill, stroke);
    let fg = if active { BG } else { TEXT };
    let cy = rect.center().y - if found { 4.0 } else { 0.0 };
    p.text(Pos2::new(rect.center().x, cy), Align2::CENTER_CENTER, label, mono(11.5), fg);
    if found {
        p.circle_filled(Pos2::new(rect.center().x, rect.center().y + 10.0), 2.0,
            if active { BG } else { AMBER });
    }
    resp
}

/// Horizontal dBFS meter (-60 .. 0 dB) with clip-aware colouring.
pub fn level_meter(ui: &mut Ui, level_db: f32, clip_pct: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::same(4.0), BG_DEEP);
    let inner = rect.shrink2(Vec2::new(2.0, 2.0));
    let frac = ((level_db + 60.0) / 60.0).clamp(0.0, 1.0);
    let fill_w = inner.width() * frac;
    if fill_w > 0.5 {
        let fill = Rect::from_min_max(inner.min, Pos2::new(inner.min.x + fill_w, inner.max.y));
        let col = if level_db > -3.0 || clip_pct > 0.5 { RED }
            else if level_db > -10.0 { AMBER } else { GREEN };
        p.rect_filled(fill, Rounding::same(2.0), col);
    }
    for i in 1..6 {
        let x = inner.min.x + inner.width() * i as f32 / 6.0;
        p.line_segment([Pos2::new(x, inner.min.y), Pos2::new(x, inner.max.y)],
            Stroke::new(1.0_f32, alpha(BG, 150)));
    }
    p.rect_stroke(rect, Rounding::same(4.0), Stroke::new(1.0_f32, BORDER));
}

/// Painted RF spectrum: auto-fits the y-axis to the signal, marks the OFDM band and adds hover readout.
pub fn spectrum(ui: &mut Ui, values: &[f32], rate: u32, height: f32) -> Response {
    let width = ui.available_width();
    let (resp, painter) = ui.allocate_painter(Vec2::new(width, height), Sense::hover());
    let rect = resp.rect;
    painter.rect_filled(rect, Rounding::same(12.0), BG_DEEP);
    painter.rect_stroke(rect, Rounding::same(12.0), Stroke::new(1.0_f32, BORDER));
    let plot = Rect::from_min_max(rect.min + Vec2::new(46.0, 16.0), rect.max - Vec2::new(12.0, 22.0));
    if plot.width() <= 10.0 || plot.height() <= 10.0 { return resp; }
    let rate = rate.max(1);
    let grid = Stroke::new(1.0_f32, Color32::from_rgb(21, 30, 44));

    let (mut lo, mut hi) = (-90.0f32, -10.0f32);
    if values.len() >= 2 {
        let mut sorted: Vec<f32> = values.iter().copied().filter(|v| v.is_finite()).collect();
        sorted.sort_by(f32::total_cmp);
        if !sorted.is_empty() {
            let floor = sorted[sorted.len() * 15 / 100];
            let peak = *sorted.last().unwrap();
            lo = floor - 8.0;
            hi = peak + 8.0;
            if hi - lo < 28.0 { let mid = (hi + lo) / 2.0; lo = mid - 14.0; hi = mid + 14.0; }
        }
    }
    let y_of = |db: f32| plot.max.y - ((db - lo) / (hi - lo)).clamp(0.0, 1.0) * plot.height();

    // dB grid + labels
    for i in 0..5 {
        let f = i as f32 / 4.0;
        let y = plot.min.y + f * plot.height();
        painter.line_segment([Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)], grid);
        let db = hi - f * (hi - lo);
        painter.text(Pos2::new(plot.min.x - 6.0, y), Align2::RIGHT_CENTER,
            format!("{db:.0}"), mono(9.5), MUTED);
    }
    // frequency grid + labels (relative to tuned center)
    for i in 0..=4 {
        let f = i as f32 / 4.0;
        let x = plot.min.x + f * plot.width();
        painter.line_segment([Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)], grid);
        let khz = (f - 0.5) * rate as f32 / 1000.0;
        let label = if i == 2 { "0".to_string() }
            else if khz > 0.0 { format!("+{khz:.0}k") } else { format!("{khz:.0}k") };
        painter.text(Pos2::new(x, plot.max.y + 4.0), Align2::CENTER_TOP, label, mono(9.5), MUTED);
    }
    // OFDM occupied band (200 of 256 carriers = 78% of the sample rate)
    let bx0 = plot.center().x - plot.width() * 0.390625;
    let bx1 = plot.center().x + plot.width() * 0.390625;
    painter.rect_filled(Rect::from_min_max(Pos2::new(bx0, plot.min.y), Pos2::new(bx1, plot.max.y)),
        Rounding::ZERO, alpha(ACCENT, 13));
    for x in [bx0, bx1] {
        let mut y = plot.min.y;
        while y < plot.max.y {
            let y2 = (y + 4.0).min(plot.max.y);
            painter.line_segment([Pos2::new(x, y), Pos2::new(x, y2)], Stroke::new(1.0_f32, ACCENT_DIM));
            y += 8.0;
        }
    }
    painter.text(Pos2::new(plot.center().x, plot.min.y + 3.0), Align2::CENTER_TOP,
        "OFDM SIGNAL BAND", prop(8.5), ACCENT_DIM);

    if values.len() >= 2 {
        let n = values.len();
        let px = |i: usize| plot.min.x + plot.width() * i as f32 / (n - 1) as f32;
        let pts: Vec<Pos2> = values.iter().enumerate()
            .map(|(i, &v)| Pos2::new(px(i), y_of(if v.is_finite() { v } else { lo }))).collect();
        let mut mesh = egui::Mesh::default();
        let c_top = alpha(ACCENT, 62);
        let c_bot = alpha(ACCENT, 0);
        for pair in pts.windows(2) {
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(pair[0], c_top);
            mesh.colored_vertex(Pos2::new(pair[0].x, plot.max.y), c_bot);
            mesh.colored_vertex(pair[1], c_top);
            mesh.colored_vertex(Pos2::new(pair[1].x, plot.max.y), c_bot);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base + 2, base + 1, base + 3);
        }
        let clipped = painter.with_clip_rect(plot.expand(1.0));
        clipped.add(egui::Shape::mesh(mesh));
        clipped.add(egui::Shape::line(pts, Stroke::new(1.6_f32, ACCENT)));
        if let Some((pi, pv)) = values.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)) {
            let pos = Pos2::new(px(pi), y_of(*pv));
            clipped.circle_filled(pos, 3.0, ACCENT);
            clipped.circle_stroke(pos, 6.0, Stroke::new(1.0_f32, alpha(ACCENT, 120)));
        }
        if let Some(hp) = resp.hover_pos() {
            if plot.contains(hp) {
                let frac = ((hp.x - plot.min.x) / plot.width()).clamp(0.0, 1.0);
                let idx = (frac * (n - 1) as f32).round() as usize;
                let db = values[idx];
                let hx = px(idx);
                clipped.line_segment([Pos2::new(hx, plot.min.y), Pos2::new(hx, plot.max.y)],
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 80)));
                let khz = (frac - 0.5) * rate as f32 / 1000.0;
                let label = format!("{khz:+.1} kHz   {db:.1} dB");
                let w = 150.0;
                let bx = if hx + 8.0 + w > plot.max.x { hx - 8.0 - w } else { hx + 8.0 };
                let br = Rect::from_min_size(Pos2::new(bx, plot.min.y + 4.0), Vec2::new(w, 20.0));
                painter.rect_filled(br, Rounding::same(4.0), Color32::from_rgba_unmultiplied(9, 13, 20, 225));
                painter.rect_stroke(br, Rounding::same(4.0), Stroke::new(1.0_f32, BORDER));
                painter.text(br.center(), Align2::CENTER_CENTER, label, mono(10.0), TEXT);
            }
        }
    } else {
        painter.text(plot.center(), Align2::CENTER_CENTER, "Waiting for samples...", prop(12.0), MUTED);
    }
    resp
}

pub fn bar(ui: &mut Ui, frac: f32, color: Color32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::same(6.0), BG_DEEP);
    let f = frac.clamp(0.0, 1.0);
    if f > 0.0 {
        let inner = rect.shrink(1.5);
        let r = Rect::from_min_size(inner.min, Vec2::new(inner.width() * f, inner.height()));
        p.rect_filled(r, Rounding::same(5.0), alpha(color, 190));
    }
    p.text(rect.center(), Align2::CENTER_CENTER, text, mono(10.5), TEXT);
    p.rect_stroke(rect, Rounding::same(6.0), Stroke::new(1.0_f32, BORDER));
}

pub fn placeholder(ui: &mut Ui, text: &str, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::same(10.0), BG_DEEP);
    p.rect_stroke(rect, Rounding::same(10.0), Stroke::new(1.0_f32, BORDER));
    p.text(rect.center(), Align2::CENTER_CENTER, text, prop(12.0), MUTED);
}

/// Compact header used by both apps. `right` is laid out from the right edge.
pub fn header(ui: &mut Ui, title: &str, subtitle: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (bar, _) = ui.allocate_exact_size(Vec2::new(5.0, 30.0), Sense::hover());
        ui.painter().rect_filled(bar, Rounding::same(3.0), ACCENT);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(RichText::new(title).font(prop(20.0)).color(TEXT).strong());
            ui.label(RichText::new(subtitle).font(prop(9.5)).color(MUTED).strong());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}
