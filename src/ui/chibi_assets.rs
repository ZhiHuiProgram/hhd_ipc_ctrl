//! 小埋萌系主题内嵌美术资源与懒加载纹理管理

use egui::{Color32, Pos2, Rect, TextureHandle, TextureOptions};

const BG_WALLPAPER_BYTES: &[u8] = include_bytes!("../../assets/chibi/bg_wallpaper.jpg");
const MASCOT_IDLE_BYTES: &[u8] = include_bytes!("../../assets/chibi/mascot_idle.png");
const MASCOT_CORNER_BYTES: &[u8] = include_bytes!("../../assets/chibi/mascot_corner.png");
const MASCOT_PEEK_BYTES: &[u8] = include_bytes!("../../assets/chibi/mascot_peek.png");
const ICON_PLAY_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_play.png");
const ICON_STOP_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_stop.png");
const ICON_CAMERA_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_camera.png");
const ICON_VIDEO_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_video.png");
const ICON_CONNECT_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_connect.png");
const ICON_AI_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_ai.png");
const ICON_FOLDER_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_folder.png");
const ICON_REBOOT_BYTES: &[u8] = include_bytes!("../../assets/chibi/icon_reboot.png");

/// 萌系图标枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChibiIcon {
    Play,
    Stop,
    Camera,
    Video,
    Connect,
    Ai,
    Folder,
    Reboot,
}

/// 懒加载纹理集合（仅在切换到「小埋萌系」主题时才解码上传 GPU）
#[derive(Default)]
pub struct ChibiAssets {
    loaded: bool,
    bg_wallpaper: Option<TextureHandle>,
    mascot_idle: Option<TextureHandle>,
    mascot_corner: Option<TextureHandle>,
    mascot_peek: Option<TextureHandle>,
    icon_play: Option<TextureHandle>,
    icon_stop: Option<TextureHandle>,
    icon_camera: Option<TextureHandle>,
    icon_video: Option<TextureHandle>,
    icon_connect: Option<TextureHandle>,
    icon_ai: Option<TextureHandle>,
    icon_folder: Option<TextureHandle>,
    icon_reboot: Option<TextureHandle>,
}

impl ChibiAssets {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_loaded(&mut self, ctx: &egui::Context) {
        if self.loaded {
            return;
        }
        self.bg_wallpaper = load_tex(ctx, "chibi_bg_wallpaper", BG_WALLPAPER_BYTES);
        self.mascot_idle = load_tex(ctx, "chibi_mascot_idle", MASCOT_IDLE_BYTES);
        self.mascot_corner = load_tex(ctx, "chibi_mascot_corner", MASCOT_CORNER_BYTES);
        self.mascot_peek = load_tex(ctx, "chibi_mascot_peek", MASCOT_PEEK_BYTES);
        self.icon_play = load_tex(ctx, "chibi_icon_play", ICON_PLAY_BYTES);
        self.icon_stop = load_tex(ctx, "chibi_icon_stop", ICON_STOP_BYTES);
        self.icon_camera = load_tex(ctx, "chibi_icon_camera", ICON_CAMERA_BYTES);
        self.icon_video = load_tex(ctx, "chibi_icon_video", ICON_VIDEO_BYTES);
        self.icon_connect = load_tex(ctx, "chibi_icon_connect", ICON_CONNECT_BYTES);
        self.icon_ai = load_tex(ctx, "chibi_icon_ai", ICON_AI_BYTES);
        self.icon_folder = load_tex(ctx, "chibi_icon_folder", ICON_FOLDER_BYTES);
        self.icon_reboot = load_tex(ctx, "chibi_icon_reboot", ICON_REBOOT_BYTES);
        self.loaded = true;
    }

    pub fn mascot(&self) -> Option<&TextureHandle> {
        self.mascot_idle.as_ref()
    }

    pub fn icon(&self, kind: ChibiIcon) -> Option<&TextureHandle> {
        match kind {
            ChibiIcon::Play => self.icon_play.as_ref(),
            ChibiIcon::Stop => self.icon_stop.as_ref(),
            ChibiIcon::Camera => self.icon_camera.as_ref(),
            ChibiIcon::Video => self.icon_video.as_ref(),
            ChibiIcon::Connect => self.icon_connect.as_ref(),
            ChibiIcon::Ai => self.icon_ai.as_ref(),
            ChibiIcon::Folder => self.icon_folder.as_ref(),
            ChibiIcon::Reboot => self.icon_reboot.as_ref(),
        }
    }

    /// 以 cover 模式（保持宽高比裁切铺满）将背景壁纸绘制在指定矩形底层
    pub fn paint_wallpaper(&self, ui: &egui::Ui, rect: Rect, tint: Color32) {
        let Some(tex) = self.bg_wallpaper.as_ref() else {
            return;
        };
        let tex_size = tex.size_vec2();
        if tex_size.x <= 0.0 || tex_size.y <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let tex_aspect = tex_size.x / tex_size.y;
        let rect_aspect = rect.width() / rect.height();

        let uv = if rect_aspect > tex_aspect {
            let v_frac = tex_aspect / rect_aspect;
            let margin = (1.0 - v_frac) * 0.5;
            Rect::from_min_max(Pos2::new(0.0, margin), Pos2::new(1.0, 1.0 - margin))
        } else {
            let u_frac = rect_aspect / tex_aspect;
            let margin = (1.0 - u_frac) * 0.5;
            Rect::from_min_max(Pos2::new(margin, 0.0), Pos2::new(1.0 - margin, 1.0))
        };

        ui.painter().image(tex.id(), rect, uv, tint);
    }

    /// 在中央工作区右下角底层常驻绘制「抱可乐薯片小埋」贴纸（直播时仍可见，缩窗自然退居卡片之后）
    pub fn paint_corner_mascot(&self, ui: &egui::Ui, panel_rect: Rect, tint: Color32) {
        let Some(tex) = self.mascot_corner.as_ref() else {
            return;
        };
        let tex_size = tex.size_vec2();
        if tex_size.x <= 0.0 || tex_size.y <= 0.0 || panel_rect.width() <= 0.0 || panel_rect.height() <= 0.0 {
            return;
        }
        let aspect = tex_size.x / tex_size.y;
        let h = (panel_rect.height() * 0.28).clamp(130.0, 210.0);
        let w = h * aspect;
        let max = Pos2::new(panel_rect.right() - 16.0, panel_rect.bottom() - 10.0);
        let min = Pos2::new(max.x - w, max.y - h);
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(tex.id(), Rect::from_min_max(min, max), uv, tint);
    }

    /// 在左侧栏底部居中底层常驻绘制「探头小埋」贴纸（紧贴底边向上张望，不阻挡任何控件）
    pub fn paint_peek_mascot(&self, ui: &egui::Ui, panel_rect: Rect, tint: Color32) {
        let Some(tex) = self.mascot_peek.as_ref() else {
            return;
        };
        let tex_size = tex.size_vec2();
        if tex_size.x <= 0.0 || tex_size.y <= 0.0 || panel_rect.width() <= 0.0 || panel_rect.height() <= 0.0 {
            return;
        }
        let aspect = tex_size.x / tex_size.y;
        let w = (panel_rect.width() * 0.56).clamp(125.0, 185.0);
        let h = w / aspect;
        let cx = panel_rect.center().x;
        let bottom = panel_rect.bottom();
        let rect = Rect::from_min_max(
            Pos2::new(cx - w * 0.5, bottom - h),
            Pos2::new(cx + w * 0.5, bottom),
        );
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(tex.id(), rect, uv, tint);
    }
}

fn load_tex(ctx: &egui::Context, name: &str, bytes: &[u8]) -> Option<TextureHandle> {
    let img = image::load_from_memory(bytes).ok()?;
    let width = img.width() as usize;
    let height = img.height() as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let rgba = img.to_rgba8().into_raw();
    let color_image = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
    Some(ctx.load_texture(name, color_image, TextureOptions::LINEAR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_embedded_chibi_assets_decode() {
        let all: [(&str, &[u8]); 12] = [
            ("bg_wallpaper", BG_WALLPAPER_BYTES),
            ("mascot_idle", MASCOT_IDLE_BYTES),
            ("mascot_corner", MASCOT_CORNER_BYTES),
            ("mascot_peek", MASCOT_PEEK_BYTES),
            ("icon_play", ICON_PLAY_BYTES),
            ("icon_stop", ICON_STOP_BYTES),
            ("icon_camera", ICON_CAMERA_BYTES),
            ("icon_video", ICON_VIDEO_BYTES),
            ("icon_connect", ICON_CONNECT_BYTES),
            ("icon_ai", ICON_AI_BYTES),
            ("icon_folder", ICON_FOLDER_BYTES),
            ("icon_reboot", ICON_REBOOT_BYTES),
        ];
        for (name, bytes) in all {
            let img = image::load_from_memory(bytes)
                .unwrap_or_else(|e| panic!("资源 {} 解码失败: {}", name, e));
            assert!(
                img.width() > 0 && img.height() > 0,
                "资源 {} 尺寸无效",
                name
            );
        }
    }
}
