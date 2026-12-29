//! 界面视觉主题、语义配色板与统一风格组件（圆角卡片、卡通阴影、图标按钮、遥测徽标）

use egui::{Color32, Margin, RichText, Rounding, Stroke, TextureHandle};

/// 内置四套视觉主题
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiTheme {
    #[default]
    SlateDark,
    Mocha,
    ModernLight,
    ChibiCute,
}

impl UiTheme {
    pub fn all() -> [UiTheme; 4] {
        [
            UiTheme::SlateDark,
            UiTheme::Mocha,
            UiTheme::ModernLight,
            UiTheme::ChibiCute,
        ]
    }

    pub fn display_name(self) -> &'static str {
        match self {
            UiTheme::SlateDark => "深蓝控台",
            UiTheme::Mocha => "柔和暗色",
            UiTheme::ModernLight => "浅色工程",
            UiTheme::ChibiCute => "小埋萌系",
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            UiTheme::SlateDark => "slate_dark",
            UiTheme::Mocha => "mocha",
            UiTheme::ModernLight => "modern_light",
            UiTheme::ChibiCute => "chibi_cute",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "mocha" => UiTheme::Mocha,
            "modern_light" => UiTheme::ModernLight,
            "chibi_cute" => UiTheme::ChibiCute,
            _ => UiTheme::SlateDark,
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, UiTheme::SlateDark | UiTheme::Mocha)
    }

    pub fn is_chibi(self) -> bool {
        matches!(self, UiTheme::ChibiCute)
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            UiTheme::SlateDark => ThemePalette {
                is_chibi: false,
                shadow: Color32::TRANSPARENT,
                bg_app: Color32::from_rgb(15, 23, 42),
                bg_panel: Color32::from_rgb(19, 28, 49),
                bg_card: Color32::from_rgb(30, 41, 59),
                bg_card_subtle: Color32::from_rgb(22, 32, 50),
                bg_input: Color32::from_rgb(11, 18, 32),
                bg_canvas: Color32::from_rgb(6, 10, 20),
                border: Color32::from_rgb(51, 65, 85),
                border_strong: Color32::from_rgb(71, 85, 105),
                text_primary: Color32::from_rgb(241, 245, 249),
                text_secondary: Color32::from_rgb(203, 213, 225),
                text_muted: Color32::from_rgb(148, 163, 184),
                text_on_canvas: Color32::from_rgb(203, 213, 225),
                accent: Color32::from_rgb(56, 189, 248),
                accent_text: Color32::from_rgb(8, 47, 73),
                success: Color32::from_rgb(74, 222, 128),
                success_bg: Color32::from_rgb(21, 128, 61),
                warning: Color32::from_rgb(251, 191, 36),
                danger: Color32::from_rgb(248, 113, 113),
                danger_bg: Color32::from_rgb(185, 28, 28),
                info: Color32::from_rgb(96, 165, 250),
                badge_h264: Color32::from_rgb(21, 128, 61),
                badge_h265: Color32::from_rgb(126, 34, 206),
                badge_res: Color32::from_rgb(3, 105, 161),
                badge_neutral: Color32::from_rgb(71, 85, 105),
            },
            UiTheme::Mocha => ThemePalette {
                is_chibi: false,
                shadow: Color32::TRANSPARENT,
                bg_app: Color32::from_rgb(24, 24, 37),
                bg_panel: Color32::from_rgb(30, 30, 46),
                bg_card: Color32::from_rgb(38, 39, 58),
                bg_card_subtle: Color32::from_rgb(31, 32, 48),
                bg_input: Color32::from_rgb(17, 17, 27),
                bg_canvas: Color32::from_rgb(13, 13, 22),
                border: Color32::from_rgb(59, 62, 82),
                border_strong: Color32::from_rgb(88, 91, 112),
                text_primary: Color32::from_rgb(205, 214, 244),
                text_secondary: Color32::from_rgb(186, 194, 222),
                text_muted: Color32::from_rgb(147, 153, 178),
                text_on_canvas: Color32::from_rgb(205, 214, 244),
                accent: Color32::from_rgb(137, 180, 250),
                accent_text: Color32::from_rgb(17, 17, 27),
                success: Color32::from_rgb(166, 227, 161),
                success_bg: Color32::from_rgb(46, 111, 78),
                warning: Color32::from_rgb(249, 226, 175),
                danger: Color32::from_rgb(243, 139, 168),
                danger_bg: Color32::from_rgb(180, 62, 92),
                info: Color32::from_rgb(137, 220, 235),
                badge_h264: Color32::from_rgb(46, 111, 78),
                badge_h265: Color32::from_rgb(111, 74, 163),
                badge_res: Color32::from_rgb(42, 94, 158),
                badge_neutral: Color32::from_rgb(69, 71, 90),
            },
            UiTheme::ModernLight => ThemePalette {
                is_chibi: false,
                shadow: Color32::TRANSPARENT,
                bg_app: Color32::from_rgb(238, 242, 246),
                bg_panel: Color32::from_rgb(248, 250, 252),
                bg_card: Color32::from_rgb(255, 255, 255),
                bg_card_subtle: Color32::from_rgb(241, 245, 249),
                bg_input: Color32::from_rgb(255, 255, 255),
                bg_canvas: Color32::from_rgb(15, 23, 42),
                border: Color32::from_rgb(203, 213, 225),
                border_strong: Color32::from_rgb(148, 163, 184),
                text_primary: Color32::from_rgb(15, 23, 42),
                text_secondary: Color32::from_rgb(51, 65, 85),
                text_muted: Color32::from_rgb(100, 116, 139),
                text_on_canvas: Color32::from_rgb(226, 232, 240),
                accent: Color32::from_rgb(37, 99, 235),
                accent_text: Color32::WHITE,
                success: Color32::from_rgb(22, 163, 74),
                success_bg: Color32::from_rgb(21, 128, 61),
                warning: Color32::from_rgb(180, 83, 9),
                danger: Color32::from_rgb(220, 38, 38),
                danger_bg: Color32::from_rgb(185, 28, 28),
                info: Color32::from_rgb(2, 132, 199),
                badge_h264: Color32::from_rgb(21, 128, 61),
                badge_h265: Color32::from_rgb(126, 34, 206),
                badge_res: Color32::from_rgb(3, 105, 161),
                badge_neutral: Color32::from_rgb(100, 116, 139),
            },
            UiTheme::ChibiCute => ThemePalette {
                is_chibi: true,
                shadow: Color32::from_rgba_unmultiplied(150, 88, 42, 42),
                bg_app: Color32::from_rgb(255, 246, 233),
                bg_panel: Color32::from_rgb(255, 253, 248),
                bg_card: Color32::from_rgba_unmultiplied(255, 253, 248, 228),
                bg_card_subtle: Color32::from_rgb(255, 240, 219),
                bg_input: Color32::from_rgb(255, 255, 255),
                bg_canvas: Color32::from_rgb(42, 30, 27),
                border: Color32::from_rgb(229, 169, 120),
                border_strong: Color32::from_rgb(210, 124, 60),
                text_primary: Color32::from_rgb(67, 40, 24),
                text_secondary: Color32::from_rgb(111, 78, 55),
                text_muted: Color32::from_rgb(154, 116, 88),
                text_on_canvas: Color32::from_rgb(255, 241, 224),
                accent: Color32::from_rgb(255, 138, 43),
                accent_text: Color32::from_rgb(255, 255, 255),
                success: Color32::from_rgb(38, 150, 92),
                success_bg: Color32::from_rgb(56, 176, 114),
                warning: Color32::from_rgb(198, 118, 16),
                danger: Color32::from_rgb(224, 82, 108),
                danger_bg: Color32::from_rgb(224, 82, 108),
                info: Color32::from_rgb(56, 142, 214),
                badge_h264: Color32::from_rgb(56, 176, 114),
                badge_h265: Color32::from_rgb(156, 98, 206),
                badge_res: Color32::from_rgb(68, 152, 224),
                badge_neutral: Color32::from_rgb(186, 146, 114),
            },
        }
    }

    /// 将主题应用到全局 `egui::Context`
    pub fn apply(self, ctx: &egui::Context) {
        let p = self.palette();
        let mut style = (*ctx.style()).clone();
        let mut visuals = if self.is_dark() {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };

        visuals.panel_fill = p.bg_panel;
        visuals.window_fill = p.bg_card;
        visuals.extreme_bg_color = p.bg_input;
        visuals.faint_bg_color = p.bg_card_subtle;
        visuals.override_text_color = Some(p.text_secondary);
        visuals.hyperlink_color = p.accent;
        visuals.window_rounding = Rounding::same(if p.is_chibi { 12.0 } else { 8.0 });
        visuals.menu_rounding = Rounding::same(if p.is_chibi { 9.0 } else { 6.0 });
        visuals.window_stroke = Stroke::new(if p.is_chibi { 1.6 } else { 1.0 }, p.border);
        visuals.selection.bg_fill = p.accent;
        visuals.selection.stroke = Stroke::new(1.0, p.accent_text);

        let widget_rounding = Rounding::same(if p.is_chibi { 8.5 } else { 5.0 });
        let stroke_w = if p.is_chibi { 1.4 } else { 1.0 };

        visuals.widgets.noninteractive.bg_fill = p.bg_panel;
        visuals.widgets.noninteractive.weak_bg_fill = p.bg_card_subtle;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(stroke_w, p.border);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
        visuals.widgets.noninteractive.rounding = widget_rounding;

        visuals.widgets.inactive.bg_fill = p.bg_card_subtle;
        visuals.widgets.inactive.weak_bg_fill = p.bg_card_subtle;
        visuals.widgets.inactive.bg_stroke = Stroke::new(stroke_w, p.border);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
        visuals.widgets.inactive.rounding = widget_rounding;

        let hover_bg = if self.is_dark() {
            tint_mix(p.bg_card, p.accent, 0.16)
        } else {
            tint_mix(p.bg_card_subtle, p.accent, 0.18)
        };
        visuals.widgets.hovered.bg_fill = hover_bg;
        visuals.widgets.hovered.weak_bg_fill = hover_bg;
        visuals.widgets.hovered.bg_stroke = Stroke::new(stroke_w, p.border_strong);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.2, p.text_primary);
        visuals.widgets.hovered.rounding = widget_rounding;

        let active_bg = tint_mix(p.bg_card_subtle, p.accent, 0.30);
        visuals.widgets.active.bg_fill = active_bg;
        visuals.widgets.active.weak_bg_fill = active_bg;
        visuals.widgets.active.bg_stroke = Stroke::new(stroke_w + 0.2, p.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5, p.text_primary);
        visuals.widgets.active.rounding = widget_rounding;

        visuals.widgets.open.bg_fill = hover_bg;
        visuals.widgets.open.weak_bg_fill = hover_bg;
        visuals.widgets.open.bg_stroke = Stroke::new(stroke_w, p.accent);
        visuals.widgets.open.fg_stroke = Stroke::new(1.2, p.text_primary);
        visuals.widgets.open.rounding = widget_rounding;

        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(9.0, 4.5);
        style.spacing.window_margin = Margin::same(10.0);
        style.spacing.interact_size.y = 24.0;
        style.visuals = visuals;

        ctx.set_style(style);
    }
}

/// 完整语义配色板（保证深色、浅色与小埋萌系主题下都有足够对比度）
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_chibi: bool,
    pub shadow: Color32,
    pub bg_app: Color32,
    pub bg_panel: Color32,
    pub bg_card: Color32,
    pub bg_card_subtle: Color32,
    pub bg_input: Color32,
    pub bg_canvas: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub text_on_canvas: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub success: Color32,
    pub success_bg: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
    pub info: Color32,
    pub badge_h264: Color32,
    pub badge_h265: Color32,
    pub badge_res: Color32,
    pub badge_neutral: Color32,
}

fn tint_mix(base: Color32, accent: Color32, ratio: f32) -> Color32 {
    let r = (base.r() as f32 * (1.0 - ratio) + accent.r() as f32 * ratio).round() as u8;
    let g = (base.g() as f32 * (1.0 - ratio) + accent.g() as f32 * ratio).round() as u8;
    let b = (base.b() as f32 * (1.0 - ratio) + accent.b() as f32 * ratio).round() as u8;
    Color32::from_rgb(r, g, b)
}

/// 统一圆角卡片容器（萌系主题自动附加柔和卡通偏置投影与粗圆描边）
pub fn card(ui: &mut egui::Ui, p: &ThemePalette, add_contents: impl FnOnce(&mut egui::Ui)) {
    card_with_min_height(ui, p, 0.0, add_contents);
}

/// 支持最小高度约束的统一圆角卡片容器（用于并排双卡等高对齐）
pub fn card_with_min_height(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    min_height: f32,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let rounding = Rounding::same(if p.is_chibi { 12.0 } else { 8.0 });
    let stroke_w = if p.is_chibi { 1.8 } else { 1.0 };
    let inner_min_h = (min_height - 14.0).max(0.0);

    if p.is_chibi {
        let shadow_shape_idx = ui.painter().add(egui::Shape::Noop);
        let resp = egui::Frame::none()
            .fill(p.bg_card)
            .stroke(Stroke::new(stroke_w, p.border))
            .rounding(rounding)
            .inner_margin(Margin::symmetric(10.0, 7.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if min_height > 0.0 {
                    ui.set_min_height(inner_min_h);
                }
                add_contents(ui);
            });
        let shadow_rect = resp.response.rect.translate(egui::vec2(3.0, 3.0));
        ui.painter().set(
            shadow_shape_idx,
            egui::Shape::rect_filled(shadow_rect, rounding, p.shadow),
        );
    } else {
        egui::Frame::none()
            .fill(p.bg_card)
            .stroke(Stroke::new(stroke_w, p.border))
            .rounding(rounding)
            .inner_margin(Margin::symmetric(10.0, 7.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if min_height > 0.0 {
                    ui.set_min_height(inner_min_h);
                }
                add_contents(ui);
            });
    }
}

/// 卡片分区标题
pub fn card_title(ui: &mut egui::Ui, p: &ThemePalette, title: &str) {
    ui.label(RichText::new(title).size(13.0).strong().color(p.text_primary));
}

fn button_rounding(p: &ThemePalette) -> Rounding {
    Rounding::same(if p.is_chibi { 8.5 } else { 5.0 })
}

/// 普通按钮（当传入萌系图标时自动渲染图文按钮）
pub fn icon_button<'a>(
    p: &ThemePalette,
    icon: Option<&'a TextureHandle>,
    text: impl Into<String>,
) -> egui::Button<'a> {
    let label = RichText::new(text.into()).color(p.text_primary);
    let btn = match icon {
        Some(tex) => egui::Button::image_and_text(
            egui::Image::new(tex).fit_to_exact_size(egui::vec2(16.0, 16.0)),
            label,
        ),
        None => egui::Button::new(label),
    };
    btn.rounding(button_rounding(p))
}

/// 主题色主按钮（启动服务 / 连接设备）
pub fn primary_button<'a>(
    p: &ThemePalette,
    icon: Option<&'a TextureHandle>,
    text: impl Into<String>,
) -> egui::Button<'a> {
    let label = RichText::new(text.into()).color(p.accent_text).strong();
    let btn = match icon {
        Some(tex) => egui::Button::image_and_text(
            egui::Image::new(tex).fit_to_exact_size(egui::vec2(16.0, 16.0)),
            label,
        ),
        None => egui::Button::new(label),
    };
    btn.fill(p.accent)
        .stroke(Stroke::new(1.0, p.accent))
        .rounding(button_rounding(p))
}

/// 成功语义实心按钮（开启视频推流）
pub fn success_button<'a>(
    p: &ThemePalette,
    icon: Option<&'a TextureHandle>,
    text: impl Into<String>,
) -> egui::Button<'a> {
    let label = RichText::new(text.into()).color(Color32::WHITE).strong();
    let btn = match icon {
        Some(tex) => egui::Button::image_and_text(
            egui::Image::new(tex).fit_to_exact_size(egui::vec2(16.0, 16.0)),
            label,
        ),
        None => egui::Button::new(label),
    };
    btn.fill(p.success_bg)
        .stroke(Stroke::new(1.0, p.success_bg))
        .rounding(button_rounding(p))
}

/// 危险语义按钮（`solid == true` 用于二次确认态；`false` 用于常规高危触发按钮）
pub fn danger_button<'a>(
    p: &ThemePalette,
    icon: Option<&'a TextureHandle>,
    text: impl Into<String>,
    solid: bool,
) -> egui::Button<'a> {
    let (fg, bg) = if solid {
        (Color32::WHITE, p.danger_bg)
    } else {
        (p.danger, tint_mix(p.bg_card_subtle, p.danger, 0.14))
    };
    let label = RichText::new(text.into()).color(fg).strong();
    let btn = match icon {
        Some(tex) => egui::Button::image_and_text(
            egui::Image::new(tex).fit_to_exact_size(egui::vec2(16.0, 16.0)),
            label,
        ),
        None => egui::Button::new(label),
    };
    btn.fill(bg)
        .stroke(Stroke::new(1.0, p.danger))
        .rounding(button_rounding(p))
}

/// 顶栏状态胶囊徽标（单 LayoutJob 绘制，避免在 right_to_left 布局内发生重叠）
pub fn status_pill(ui: &mut egui::Ui, p: &ThemePalette, dot_color: Color32, text: &str) {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "● ",
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::proportional(10.0),
            color: dot_color,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id: egui::FontId::proportional(11.5),
            color: p.text_primary,
            valign: egui::Align::Center,
            ..Default::default()
        },
    );
    egui::Frame::none()
        .fill(p.bg_card_subtle)
        .stroke(Stroke::new(if p.is_chibi { 1.3 } else { 1.0 }, p.border))
        .rounding(Rounding::same(12.0))
        .inner_margin(Margin::symmetric(8.0, 3.0))
        .show(ui, |ui| {
            ui.label(job);
        });
}

/// 遥测指标小胶囊（等宽数值）
pub fn metric_pill(
    ui: &mut egui::Ui,
    p: &ThemePalette,
    label: &str,
    value: &str,
    value_color: Color32,
) {
    egui::Frame::none()
        .fill(p.bg_card_subtle)
        .stroke(Stroke::new(if p.is_chibi { 1.2 } else { 1.0 }, p.border))
        .rounding(Rounding::same(if p.is_chibi { 8.0 } else { 5.0 }))
        .inner_margin(Margin::symmetric(6.0, 2.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(label).size(10.5).color(p.text_muted));
                ui.label(
                    RichText::new(value)
                        .size(10.5)
                        .monospace()
                        .strong()
                        .color(value_color),
                );
            });
        });
}

/// 纯色小徽标（H.264 / H.265 / 分辨率等）
pub fn solid_badge(ui: &mut egui::Ui, text: &str, bg_color: Color32) {
    egui::Frame::none()
        .fill(bg_color)
        .rounding(Rounding::same(5.0))
        .inner_margin(Margin::symmetric(6.0, 2.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .size(11.0)
                    .color(Color32::WHITE)
                    .strong(),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_theme_key_roundtrip() {
        for theme in UiTheme::all() {
            assert_eq!(UiTheme::from_key(theme.as_key()), theme);
        }
        assert_eq!(UiTheme::from_key("unknown_key"), UiTheme::SlateDark);
    }

    #[test]
    fn test_apply_all_themes_no_panic() {
        let ctx = egui::Context::default();
        for theme in UiTheme::all() {
            theme.apply(&ctx);
        }
    }
}
