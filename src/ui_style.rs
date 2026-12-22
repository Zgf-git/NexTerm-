use eframe::egui::{
    self, Color32, CornerRadius, Margin, Pos2, Rect, Sense, Shadow, Stroke, Visuals, vec2,
};

use crate::theme::Theme;

/// Refined, low-noise desktop UI surface palette inspired by Zed / Warp / XTerminal.
#[derive(Clone, Copy)]
pub struct UiPalette {
    pub is_light: bool,
    pub canvas_bg: Color32,
    pub titlebar_bg: Color32,
    pub activity_bg: Color32,
    pub sidebar_bg: Color32,
    pub surface_bg: Color32,
    pub hover_bg: Color32,
    pub active_bg: Color32,
    pub input_bg: Color32,
    pub border: Color32,
    pub border_subtle: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub accent_text: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
}

impl UiPalette {
    pub fn from_theme(theme: &Theme) -> Self {
        let accent = match theme.id {
            "tokyo-night" => Color32::from_rgb(0x7a, 0xa2, 0xf7),
            "dracula" => Color32::from_rgb(0xbd, 0x93, 0xf9),
            "nord" => Color32::from_rgb(0x88, 0xc0, 0xd0),
            "one-dark" => Color32::from_rgb(0x61, 0xaf, 0xef),
            "solarized-light" => Color32::from_rgb(0x26, 0x8b, 0xd2),
            _ => Color32::from_rgb(0x4c, 0x9a, 0xff),
        };

        if theme.is_light {
            let canvas_bg = theme.bg;
            let titlebar_bg = blend(canvas_bg, Color32::from_rgb(0xd4, 0xcc, 0xb8), 0.58);
            let activity_bg = blend(canvas_bg, Color32::from_rgb(0xdc, 0xd4, 0xc0), 0.55);
            let sidebar_bg = blend(canvas_bg, Color32::from_rgb(0xe8, 0xe1, 0xce), 0.62);
            let surface_bg = blend(canvas_bg, Color32::WHITE, 0.55);
            let hover_bg = Color32::from_rgba_unmultiplied(40, 52, 58, 18);
            let active_bg = Color32::from_rgba_unmultiplied(40, 52, 58, 30);
            Self {
                is_light: true,
                canvas_bg,
                titlebar_bg,
                activity_bg,
                sidebar_bg,
                surface_bg,
                hover_bg,
                active_bg,
                input_bg: blend(canvas_bg, Color32::WHITE, 0.72),
                border: Color32::from_rgba_unmultiplied(50, 62, 68, 42),
                border_subtle: Color32::from_rgba_unmultiplied(50, 62, 68, 22),
                accent,
                accent_soft: with_alpha(accent, 30),
                accent_text: Color32::WHITE,
                text_primary: Color32::from_rgb(0x22, 0x2e, 0x33),
                text_secondary: Color32::from_rgb(0x52, 0x65, 0x6c),
                text_muted: Color32::from_rgb(0x82, 0x93, 0x97),
                success: Color32::from_rgb(0x2b, 0x8a, 0x3e),
                warning: Color32::from_rgb(0xc7, 0x7d, 0x00),
                danger: Color32::from_rgb(0xdc, 0x32, 0x2f),
            }
        } else {
            let canvas_bg = theme.bg;
            let titlebar_bg = darken(canvas_bg, 0.34);
            let activity_bg = darken(canvas_bg, 0.28);
            let sidebar_bg = darken(canvas_bg, 0.16);
            let surface_bg = lighten(canvas_bg, 0.04);
            let hover_bg = Color32::from_rgba_unmultiplied(255, 255, 255, 13);
            let active_bg = Color32::from_rgba_unmultiplied(255, 255, 255, 22);
            Self {
                is_light: false,
                canvas_bg,
                titlebar_bg,
                activity_bg,
                sidebar_bg,
                surface_bg,
                hover_bg,
                active_bg,
                input_bg: darken(canvas_bg, 0.24),
                border: Color32::from_rgba_unmultiplied(255, 255, 255, 22),
                border_subtle: Color32::from_rgba_unmultiplied(255, 255, 255, 11),
                accent,
                accent_soft: with_alpha(accent, 36),
                accent_text: Color32::from_rgb(0x0c, 0x10, 0x16),
                text_primary: blend(theme.fg, Color32::WHITE, 0.30),
                text_secondary: with_alpha(theme.fg, 215),
                text_muted: with_alpha(theme.fg, 125),
                success: theme.ansi[2],
                warning: theme.ansi[3],
                danger: theme.ansi[1],
            }
        }
    }

    pub fn apply(&self, ctx: &egui::Context) {
        let mut visuals = if self.is_light {
            Visuals::light()
        } else {
            Visuals::dark()
        };

        visuals.panel_fill = self.sidebar_bg;
        visuals.window_fill = self.surface_bg;
        visuals.extreme_bg_color = self.input_bg;
        visuals.faint_bg_color = self.titlebar_bg;
        visuals.override_text_color = Some(self.text_primary);
        visuals.hyperlink_color = self.accent;
        visuals.warn_fg_color = self.warning;
        visuals.error_fg_color = self.danger;

        visuals.window_corner_radius = CornerRadius::same(10);
        visuals.window_stroke = Stroke::new(1.0, self.border);
        visuals.window_shadow = Shadow {
            offset: [0, 10],
            blur: 26,
            spread: 0,
            color: Color32::from_black_alpha(if self.is_light { 34 } else { 130 }),
        };
        visuals.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(if self.is_light { 28 } else { 115 }),
        };
        visuals.menu_corner_radius = CornerRadius::same(8);

        visuals.selection.bg_fill = self.accent_soft;
        visuals.selection.stroke = Stroke::new(1.0, self.accent);
        visuals.slider_trailing_fill = true;
        visuals.handle_shape = egui::style::HandleShape::Circle;

        visuals.widgets.noninteractive.bg_fill = self.sidebar_bg;
        visuals.widgets.noninteractive.weak_bg_fill = self.sidebar_bg;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.border_subtle);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.text_secondary);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

        visuals.widgets.inactive.bg_fill = self.input_bg;
        visuals.widgets.inactive.weak_bg_fill = self.surface_bg;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, self.border);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, self.text_primary);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

        visuals.widgets.hovered.bg_fill = self.hover_bg;
        visuals.widgets.hovered.weak_bg_fill = self.hover_bg;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, self.border);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, self.text_primary);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        visuals.widgets.hovered.expansion = 0.0;

        visuals.widgets.active.bg_fill = self.active_bg;
        visuals.widgets.active.weak_bg_fill = self.active_bg;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, self.text_primary);
        visuals.widgets.active.corner_radius = CornerRadius::same(6);
        visuals.widgets.active.expansion = 0.0;

        visuals.widgets.open.bg_fill = self.hover_bg;
        visuals.widgets.open.weak_bg_fill = self.hover_bg;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, self.text_primary);
        visuals.widgets.open.corner_radius = CornerRadius::same(6);

        ctx.set_visuals(visuals);

        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = vec2(6.0, 4.0);
            style.spacing.button_padding = vec2(10.0, 5.0);
            style.spacing.slider_width = 136.0;
            style.spacing.slider_rail_height = 6.0;
            style.spacing.window_margin = Margin::same(16);
            style.spacing.menu_margin = Margin::same(6);
            style.spacing.indent = 12.0;
            style.spacing.scroll.bar_width = 5.0;
            style.spacing.scroll.floating_width = 4.0;
            style.spacing.scroll.floating = true;
            style.interaction.tooltip_delay = 0.35;
        });
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum Icon {
    Terminal,
    Server,
    Bolt,
    History,
    Settings,
    SplitH,
    SplitV,
    Folder,
    Plus,
    Close,
    Minimize,
    Maximize,
    Restore,
    Search,
    Edit,
    Trash,
    Play,
    Copy,
    Eye,
    ImportExport,
    Refresh,
    Download,
    Upload,
    ArrowUp,
    FolderPlus,
    FileText,
    FilePlus,
    ChevronRight,
}

/// Draw crisp pixel-aligned vector icons using egui's painter.
pub fn paint_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let r = s * 0.5;
    let stroke = Stroke::new((s / 11.5).clamp(1.15, 1.6), color);
    let thin = Stroke::new(1.15, color);

    match icon {
        Icon::Terminal => {
            // >_ prompt
            let p1 = Pos2::new(c.x - r * 0.65, c.y - r * 0.42);
            let p2 = Pos2::new(c.x - r * 0.10, c.y);
            let p3 = Pos2::new(c.x - r * 0.65, c.y + r * 0.42);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p2, p3], stroke);
            painter.line_segment(
                [
                    Pos2::new(c.x + r * 0.08, c.y + r * 0.42),
                    Pos2::new(c.x + r * 0.70, c.y + r * 0.42),
                ],
                stroke,
            );
        }
        Icon::Server => {
            let w = r * 1.45;
            let h = r * 0.62;
            let top = Rect::from_center_size(Pos2::new(c.x, c.y - r * 0.42), vec2(w, h));
            let bot = Rect::from_center_size(Pos2::new(c.x, c.y + r * 0.42), vec2(w, h));
            painter.rect_stroke(top, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.rect_stroke(bot, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.circle_filled(Pos2::new(top.min.x + 3.2, top.center().y), 1.1, color);
            painter.circle_filled(Pos2::new(bot.min.x + 3.2, bot.center().y), 1.1, color);
        }
        Icon::Bolt => {
            let pts = [
                Pos2::new(c.x + r * 0.15, c.y - r * 0.78),
                Pos2::new(c.x - r * 0.48, c.y + r * 0.08),
                Pos2::new(c.x + r * 0.05, c.y + r * 0.08),
                Pos2::new(c.x - r * 0.15, c.y + r * 0.78),
                Pos2::new(c.x + r * 0.48, c.y - r * 0.08),
                Pos2::new(c.x - r * 0.05, c.y - r * 0.08),
            ];
            for i in 0..pts.len() {
                painter.line_segment([pts[i], pts[(i + 1) % pts.len()]], thin);
            }
        }
        Icon::History => {
            // Document / transcript lines
            let doc = Rect::from_center_size(c, vec2(r * 1.3, r * 1.55));
            painter.rect_stroke(doc, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            for dy in [-0.30, 0.0, 0.30] {
                let y = c.y + r * dy;
                painter.line_segment(
                    [Pos2::new(doc.min.x + 3.0, y), Pos2::new(doc.max.x - 3.0, y)],
                    thin,
                );
            }
        }
        Icon::Settings => {
            painter.circle_stroke(c, r * 0.44, stroke);
            for i in 0..8 {
                let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = angle.sin_cos();
                let a = Pos2::new(c.x + cos * r * 0.56, c.y + sin * r * 0.56);
                let b = Pos2::new(c.x + cos * r * 0.80, c.y + sin * r * 0.80);
                painter.line_segment([a, b], stroke);
            }
        }
        Icon::SplitH => {
            let box_r = Rect::from_center_size(c, vec2(r * 1.5, r * 1.3));
            painter.rect_stroke(box_r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(c.x, box_r.min.y + 1.0), Pos2::new(c.x, box_r.max.y - 1.0)],
                stroke,
            );
        }
        Icon::SplitV => {
            let box_r = Rect::from_center_size(c, vec2(r * 1.5, r * 1.3));
            painter.rect_stroke(box_r, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(box_r.min.x + 1.0, c.y), Pos2::new(box_r.max.x - 1.0, c.y)],
                stroke,
            );
        }
        Icon::Folder => {
            let body = Rect::from_min_max(
                Pos2::new(c.x - r * 0.75, c.y - r * 0.35),
                Pos2::new(c.x + r * 0.75, c.y + r * 0.65),
            );
            painter.rect_stroke(body, CornerRadius::same(2), stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    Pos2::new(body.min.x, body.min.y),
                    Pos2::new(body.min.x + r * 0.2, c.y - r * 0.62),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(body.min.x + r * 0.2, c.y - r * 0.62),
                    Pos2::new(c.x - r * 0.05, c.y - r * 0.62),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.05, c.y - r * 0.62),
                    Pos2::new(c.x + r * 0.12, body.min.y),
                ],
                stroke,
            );
        }
        Icon::Plus => {
            let d = r * 0.62;
            painter.line_segment([Pos2::new(c.x - d, c.y), Pos2::new(c.x + d, c.y)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y - d), Pos2::new(c.x, c.y + d)], stroke);
        }
        Icon::Close => {
            let d = r * 0.52;
            painter.line_segment(
                [Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)],
                stroke,
            );
        }
        Icon::Minimize => {
            let d = r * 0.58;
            painter.line_segment([Pos2::new(c.x - d, c.y), Pos2::new(c.x + d, c.y)], thin);
        }
        Icon::Maximize => {
            let box_r = Rect::from_center_size(c, vec2(r * 1.12, r * 1.12));
            painter.rect_stroke(box_r, CornerRadius::same(1), thin, egui::StrokeKind::Inside);
        }
        Icon::Restore => {
            let front = Rect::from_center_size(
                Pos2::new(c.x - r * 0.14, c.y + r * 0.14),
                vec2(r * 0.96, r * 0.96),
            );
            painter.rect_stroke(front, CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            let top_y = front.min.y - r * 0.26;
            let right_x = front.max.x + r * 0.26;
            painter.line_segment(
                [Pos2::new(front.min.x + r * 0.26, top_y), Pos2::new(right_x, top_y)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(right_x, top_y), Pos2::new(right_x, front.max.y - r * 0.26)],
                thin,
            );
        }
        Icon::Search => {
            let cc = Pos2::new(c.x - r * 0.14, c.y - r * 0.14);
            painter.circle_stroke(cc, r * 0.48, thin);
            painter.line_segment(
                [
                    Pos2::new(cc.x + r * 0.34, cc.y + r * 0.34),
                    Pos2::new(c.x + r * 0.68, c.y + r * 0.68),
                ],
                stroke,
            );
        }
        Icon::Edit => {
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.55, c.y + r * 0.55),
                    Pos2::new(c.x + r * 0.45, c.y - r * 0.45),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.62, c.y + r * 0.62),
                    Pos2::new(c.x - r * 0.25, c.y + r * 0.62),
                ],
                thin,
            );
        }
        Icon::Trash => {
            let body = Rect::from_min_max(
                Pos2::new(c.x - r * 0.48, c.y - r * 0.32),
                Pos2::new(c.x + r * 0.48, c.y + r * 0.66),
            );
            painter.rect_stroke(body, CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.66, c.y - r * 0.34),
                    Pos2::new(c.x + r * 0.66, c.y - r * 0.34),
                ],
                thin,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - r * 0.22, c.y - r * 0.58),
                    Pos2::new(c.x + r * 0.22, c.y - r * 0.58),
                ],
                thin,
            );
        }
        Icon::Play => {
            let p1 = Pos2::new(c.x - r * 0.42, c.y - r * 0.55);
            let p2 = Pos2::new(c.x + r * 0.58, c.y);
            let p3 = Pos2::new(c.x - r * 0.42, c.y + r * 0.55);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p2, p3], stroke);
            painter.line_segment([p3, p1], stroke);
        }
        Icon::Copy => {
            let r1 = Rect::from_center_size(
                Pos2::new(c.x + r * 0.14, c.y + r * 0.14),
                vec2(r * 0.92, r * 1.05),
            );
            painter.rect_stroke(r1, CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            let top = r1.min.y - r * 0.28;
            let left = r1.min.x - r * 0.28;
            painter.line_segment([Pos2::new(left, top), Pos2::new(r1.max.x - r * 0.28, top)], thin);
            painter.line_segment([Pos2::new(left, top), Pos2::new(left, r1.max.y - r * 0.28)], thin);
        }
        Icon::Eye => {
            painter.circle_stroke(c, r * 0.24, thin);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.72, c.y), Pos2::new(c.x, c.y - r * 0.46)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y - r * 0.46), Pos2::new(c.x + r * 0.72, c.y)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.72, c.y), Pos2::new(c.x, c.y + r * 0.46)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y + r * 0.46), Pos2::new(c.x + r * 0.72, c.y)],
                thin,
            );
        }
        Icon::ImportExport => {
            // Up & down arrows
            let lx = c.x - r * 0.28;
            let rx = c.x + r * 0.28;
            painter.line_segment([Pos2::new(lx, c.y - r * 0.55), Pos2::new(lx, c.y + r * 0.55)], thin);
            painter.line_segment([Pos2::new(lx, c.y - r * 0.55), Pos2::new(lx - r * 0.26, c.y - r * 0.25)], thin);
            painter.line_segment([Pos2::new(lx, c.y - r * 0.55), Pos2::new(lx + r * 0.26, c.y - r * 0.25)], thin);
            painter.line_segment([Pos2::new(rx, c.y - r * 0.55), Pos2::new(rx, c.y + r * 0.55)], thin);
            painter.line_segment([Pos2::new(rx, c.y + r * 0.55), Pos2::new(rx - r * 0.26, c.y + r * 0.25)], thin);
            painter.line_segment([Pos2::new(rx, c.y + r * 0.55), Pos2::new(rx + r * 0.26, c.y + r * 0.25)], thin);
        }
        Icon::Refresh => {
            painter.circle_stroke(c, r * 0.56, thin);
            painter.line_segment(
                [Pos2::new(c.x + r * 0.25, c.y - r * 0.58), Pos2::new(c.x + r * 0.62, c.y - r * 0.58)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.62, c.y - r * 0.58), Pos2::new(c.x + r * 0.62, c.y - r * 0.22)],
                thin,
            );
        }
        Icon::Download => {
            painter.line_segment([Pos2::new(c.x, c.y - r * 0.6), Pos2::new(c.x, c.y + r * 0.35)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y + r * 0.35), Pos2::new(c.x - r * 0.35, c.y)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y + r * 0.35), Pos2::new(c.x + r * 0.35, c.y)], stroke);
            painter.line_segment([Pos2::new(c.x - r * 0.6, c.y + r * 0.62), Pos2::new(c.x + r * 0.6, c.y + r * 0.62)], stroke);
        }
        Icon::Upload => {
            painter.line_segment([Pos2::new(c.x, c.y + r * 0.35), Pos2::new(c.x, c.y - r * 0.6)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y - r * 0.6), Pos2::new(c.x - r * 0.35, c.y - r * 0.25)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y - r * 0.6), Pos2::new(c.x + r * 0.35, c.y - r * 0.25)], stroke);
            painter.line_segment([Pos2::new(c.x - r * 0.6, c.y + r * 0.62), Pos2::new(c.x + r * 0.6, c.y + r * 0.62)], stroke);
        }
        Icon::ArrowUp => {
            painter.line_segment([Pos2::new(c.x, c.y + r * 0.55), Pos2::new(c.x, c.y - r * 0.55)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y - r * 0.55), Pos2::new(c.x - r * 0.42, c.y - r * 0.12)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y - r * 0.55), Pos2::new(c.x + r * 0.42, c.y - r * 0.12)], stroke);
        }
        Icon::FolderPlus => {
            let body = Rect::from_min_max(
                Pos2::new(c.x - r * 0.72, c.y - r * 0.32),
                Pos2::new(c.x + r * 0.72, c.y + r * 0.64),
            );
            painter.rect_stroke(body, CornerRadius::same(2), thin, egui::StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(body.min.x, body.min.y), Pos2::new(body.min.x + r * 0.2, c.y - r * 0.58)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(body.min.x + r * 0.2, c.y - r * 0.58), Pos2::new(c.x - r * 0.05, c.y - r * 0.58)],
                thin,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.05, c.y - r * 0.58), Pos2::new(c.x + r * 0.12, body.min.y)],
                thin,
            );
            let pc = Pos2::new(c.x, c.y + r * 0.16);
            let d = r * 0.28;
            painter.line_segment([Pos2::new(pc.x - d, pc.y), Pos2::new(pc.x + d, pc.y)], thin);
            painter.line_segment([Pos2::new(pc.x, pc.y - d), Pos2::new(pc.x, pc.y + d)], thin);
        }
        Icon::FileText => {
            // Page with folded corner and two text lines
            let left = c.x - r * 0.62;
            let right = c.x + r * 0.62;
            let top = c.y - r * 0.78;
            let bottom = c.y + r * 0.78;
            let fold = r * 0.42;
            painter.line_segment([Pos2::new(left, top), Pos2::new(right - fold, top)], thin);
            painter.line_segment([Pos2::new(right - fold, top), Pos2::new(right, top + fold)], thin);
            painter.line_segment([Pos2::new(right, top + fold), Pos2::new(right, bottom)], thin);
            painter.line_segment([Pos2::new(right, bottom), Pos2::new(left, bottom)], thin);
            painter.line_segment([Pos2::new(left, bottom), Pos2::new(left, top)], thin);
            for dy in [0.10, 0.42] {
                let y = c.y + r * dy;
                painter.line_segment(
                    [Pos2::new(left + r * 0.28, y), Pos2::new(right - r * 0.26, y)],
                    thin,
                );
            }
        }
        Icon::FilePlus => {
            let left = c.x - r * 0.62;
            let right = c.x + r * 0.62;
            let top = c.y - r * 0.78;
            let bottom = c.y + r * 0.78;
            let fold = r * 0.42;
            painter.line_segment([Pos2::new(left, top), Pos2::new(right - fold, top)], thin);
            painter.line_segment([Pos2::new(right - fold, top), Pos2::new(right, top + fold)], thin);
            painter.line_segment([Pos2::new(right, top + fold), Pos2::new(right, bottom)], thin);
            painter.line_segment([Pos2::new(right, bottom), Pos2::new(left, bottom)], thin);
            painter.line_segment([Pos2::new(left, bottom), Pos2::new(left, top)], thin);
            let pc = Pos2::new(c.x, c.y + r * 0.26);
            let d = r * 0.28;
            painter.line_segment([Pos2::new(pc.x - d, pc.y), Pos2::new(pc.x + d, pc.y)], stroke);
            painter.line_segment([Pos2::new(pc.x, pc.y - d), Pos2::new(pc.x, pc.y + d)], stroke);
        }
        Icon::ChevronRight => {
            let x = c.x - r * 0.12;
            let y = c.y;
            let d = r * 0.5;
            painter.line_segment([Pos2::new(x - d * 0.5, y - d), Pos2::new(x + d * 0.5, y)], stroke);
            painter.line_segment([Pos2::new(x + d * 0.5, y), Pos2::new(x - d * 0.5, y + d)], stroke);
        }
    }
}

/// Square icon button for titlebar, activity bar, and inline row hover actions.
pub fn icon_button(
    ui: &mut egui::Ui,
    palette: &UiPalette,
    icon: Icon,
    size: f32,
    active: bool,
    danger_hover: bool,
    tooltip: &str,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let bg = if danger_hover && hovered {
            Color32::from_rgb(0xdc, 0x26, 0x26)
        } else if active {
            palette.accent_soft
        } else if hovered {
            palette.hover_bg
        } else {
            Color32::TRANSPARENT
        };
        let fg = if danger_hover && hovered {
            Color32::WHITE
        } else if active {
            palette.accent
        } else if hovered {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
        }
        let icon_rect = Rect::from_center_size(rect.center(), vec2(size * 0.56, size * 0.56));
        paint_icon(ui.painter(), icon_rect, icon, fg);
    }
    response.on_hover_text(tooltip)
}

/// Activity bar icon button with left accent indicator strip.
pub fn activity_button(
    ui: &mut egui::Ui,
    palette: &UiPalette,
    icon: Icon,
    active: bool,
    tooltip: &str,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(38.0, 36.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        if active {
            ui.painter()
                .rect_filled(rect.shrink2(vec2(4.0, 2.0)), CornerRadius::same(7), palette.hover_bg);
            let bar = Rect::from_min_max(
                Pos2::new(rect.min.x, rect.min.y + 8.0),
                Pos2::new(rect.min.x + 2.5, rect.max.y - 8.0),
            );
            ui.painter()
                .rect_filled(bar, CornerRadius::same(2), palette.accent);
        } else if hovered {
            ui.painter()
                .rect_filled(rect.shrink2(vec2(4.0, 2.0)), CornerRadius::same(7), palette.hover_bg);
        }
        let fg = if active || hovered {
            palette.text_primary
        } else {
            palette.text_muted
        };
        let icon_rect = Rect::from_center_size(rect.center(), vec2(17.0, 17.0));
        paint_icon(ui.painter(), icon_rect, icon, fg);
    }
    response.on_hover_text(tooltip)
}

/// Primary accent CTA button.
#[allow(dead_code)]
pub fn primary_button(ui: &mut egui::Ui, palette: &UiPalette, text: &str) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(text)
            .size(12.0)
            .color(palette.accent_text)
            .strong(),
    )
    .fill(palette.accent)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(6));
    ui.add(btn)
}

pub fn toolbar_divider(ui: &mut egui::Ui, palette: &UiPalette) {
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, 14.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, palette.border);
}

/// Compact pill-shaped label (non-interactive) for counts, badges and status hints.
pub fn pill(ui: &mut egui::Ui, text: impl Into<String>, fg: Color32, bg: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.into(),
        egui::FontId::proportional(10.5),
        fg,
    );
    let size = vec2(galley.size().x + 14.0, galley.size().y + 4.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
        ui.painter().galley(
            Pos2::new(rect.min.x + 7.0, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    response
}

/// Small accent call-to-action button used inside dense panels (SFTP / editor toolbars).
pub fn accent_button(ui: &mut egui::Ui, palette: &UiPalette, text: &str) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(text)
            .size(11.5)
            .color(palette.accent_text)
            .strong(),
    )
    .fill(palette.accent)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(6))
    .min_size(vec2(0.0, 22.0));
    ui.add(btn)
}

/// Subtle bordered pill button for secondary actions in dense panels.
pub fn ghost_button(ui: &mut egui::Ui, palette: &UiPalette, text: &str) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(text)
            .size(11.5)
            .color(palette.text_secondary),
    )
    .fill(palette.surface_bg)
    .stroke(Stroke::new(1.0, palette.border))
    .corner_radius(CornerRadius::same(6))
    .min_size(vec2(0.0, 22.0));
    ui.add(btn)
}

pub fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 * (1.0 - t) + y as f32 * t).round() as u8 };
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}

fn darken(c: Color32, amount: f32) -> Color32 {
    blend(c, Color32::BLACK, amount)
}

fn lighten(c: Color32, amount: f32) -> Color32 {
    blend(c, Color32::WHITE, amount)
}
