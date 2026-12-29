//! 视频流监控与车牌抓拍图片实时播放/预览面板
//!
//! 设计原则：布局（单路 / 4宫格 / 9宫格）与画面内容（视频 / JPG / RTMP）完全正交独立。
//! - 切布局绝不擅自改动画面内容；切内容绝不擅自改动宫格布局。
//! - 处于 JPG 或 RTMP 模式时自动暂停通道 2 ffmpeg 解码，节省 CPU/GPU。
//! - 单路/宫格 JPG 模式均按设备 IP 懒解码并缓存纹理，车牌/来源一目了然。

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use egui::{Color32, Margin, Rounding, Sense, Stroke};

use super::chibi_assets::{ChibiAssets, ChibiIcon};
use super::theme::{self, ThemePalette};
use crate::protocol::nalu_parser::VideoCodec;
use crate::server::media::{decode_image_to_rgba, DecodedFrame};
use crate::server::tcp_server::TcpServerController;
use crate::server::{DecodeProfile, ReceivedPicture, VideoPeerSummary};

/// 画面内容模式（与布局正交独立）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayMode {
    #[default]
    LiveVideo, // 通道 2 实时视频流
    Picture,   // 通道 1 抓拍 JPG
    Rtmp,      // 本机 ffmpeg RTMP 拉流
}

impl DisplayMode {
    fn label(self) -> &'static str {
        match self {
            DisplayMode::LiveVideo => "视频",
            DisplayMode::Picture => "JPG",
            DisplayMode::Rtmp => "RTMP",
        }
    }
}

/// 监控视窗宫格布局（与内容模式正交独立）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorLayout {
    #[default]
    Single,
    Grid2x2,
    Grid3x3,
}

impl MonitorLayout {
    fn capacity(self) -> usize {
        match self {
            MonitorLayout::Single => 1,
            MonitorLayout::Grid2x2 => 4,
            MonitorLayout::Grid3x3 => 9,
        }
    }

    fn cols(self) -> usize {
        match self {
            MonitorLayout::Single => 1,
            MonitorLayout::Grid2x2 => 2,
            MonitorLayout::Grid3x3 => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            MonitorLayout::Single => "单路",
            MonitorLayout::Grid2x2 => "4宫格",
            MonitorLayout::Grid3x3 => "9宫格",
        }
    }
}

/// 图像与视频纹理缓存管理器
pub struct MonitorTextureCache {
    video_texture: Option<egui::TextureHandle>,
    picture_texture: Option<egui::TextureHandle>,
    rtmp_texture: Option<egui::TextureHandle>,
    grid_textures: HashMap<u64, (u64, egui::TextureHandle)>,
    grid_pic_textures: HashMap<IpAddr, (u64, egui::TextureHandle)>,
    grid_rtmp_textures: HashMap<IpAddr, (u64, egui::TextureHandle)>,
    last_picture_key: Option<(IpAddr, u64)>,
    last_video_frame_seq: u64,
    last_rtmp_frame_seq: u64,
    pub display_mode: DisplayMode,
    pub layout: MonitorLayout,
    pub grid_page: usize,
    pub zoom_modal_open: bool,
}

impl Default for MonitorTextureCache {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorTextureCache {
    pub fn new() -> Self {
        Self {
            video_texture: None,
            picture_texture: None,
            rtmp_texture: None,
            grid_textures: HashMap::new(),
            grid_pic_textures: HashMap::new(),
            grid_rtmp_textures: HashMap::new(),
            last_picture_key: None,
            last_video_frame_seq: 0,
            last_rtmp_frame_seq: 0,
            display_mode: DisplayMode::LiveVideo,
            layout: MonitorLayout::Single,
            grid_page: 0,
            zoom_modal_open: false,
        }
    }

    /// 将后台已完成解码的 RGBA 帧直接上传至 GPU 纹理（复用同尺寸纹理，避免重建开销）
    fn upload_frame(
        ctx: &egui::Context,
        slot: &mut Option<egui::TextureHandle>,
        name: &str,
        frame: &DecodedFrame,
    ) {
        let size = [frame.width, frame.height];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &frame.rgba);
        match slot.as_mut() {
            Some(tex) if tex.size() == size => {
                tex.set(color_image, egui::TextureOptions::LINEAR);
            }
            _ => {
                *slot = Some(ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR));
            }
        }
    }

    /// 同步多路解码目标集合并更新当前可见纹理（UI 主线程零视频软解）
    pub fn update(&mut self, ctx: &egui::Context, server: &TcpServerController) {
        let peers = server.video_peers();
        let pic_ips = collect_picture_ips(server);
        let cap = self.layout.capacity();
        let total_items = match self.display_mode {
            DisplayMode::Picture | DisplayMode::Rtmp => pic_ips.len(),
            DisplayMode::LiveVideo => peers.len(),
        };
        let total_pages = (total_items.max(1) + cap - 1) / cap;
        if self.grid_page >= total_pages {
            self.grid_page = total_pages.saturating_sub(1);
        }

        // 1. 仅在「视频」模式下启动通道 2 ffmpeg 解码池；JPG/RTMP 下发空集彻底释放解码器
        let mut targets: HashMap<u64, DecodeProfile> = HashMap::new();
        if self.display_mode == DisplayMode::LiveVideo {
            match self.layout {
                MonitorLayout::Single => {
                    if let Some(sel) = peers.iter().find(|p| p.is_selected) {
                        targets.insert(sel.conn_id, DecodeProfile::single());
                    }
                }
                MonitorLayout::Grid2x2 => {
                    let start = self.grid_page * 4;
                    for peer in peers.iter().skip(start).take(4) {
                        targets.insert(peer.conn_id, DecodeProfile::grid_2x2());
                    }
                }
                MonitorLayout::Grid3x3 => {
                    let start = self.grid_page * 9;
                    for peer in peers.iter().skip(start).take(9) {
                        targets.insert(peer.conn_id, DecodeProfile::grid_3x3());
                    }
                }
            }
        }
        server.set_video_decode_targets(targets.clone());

        // 2. 清理已断开连接或已离线的宫格纹理，防止显存泄漏
        let alive_peer_ids: HashSet<u64> = peers.iter().map(|p| p.conn_id).collect();
        self.grid_textures.retain(|id, _| alive_peer_ids.contains(id));
        let alive_ips: HashSet<IpAddr> = pic_ips.iter().copied().collect();
        self.grid_pic_textures.retain(|ip, _| alive_ips.contains(ip));
        self.grid_rtmp_textures.retain(|ip, _| alive_ips.contains(ip));

        // 3. 单路抓拍 JPG 纹理更新（优先显示焦点设备最新抓拍，无则回退全局最新）
        if let Some((ip, seq, pic)) = resolve_single_picture(server) {
            let key = (ip, seq);
            if self.last_picture_key != Some(key) {
                let decoded = pic
                    .decoded_image
                    .clone()
                    .or_else(|| decode_image_to_rgba(&pic.raw_jpeg));
                if let Some(frame) = decoded {
                    Self::upload_frame(
                        ctx,
                        &mut self.picture_texture,
                        "latest_ipc_capture",
                        &frame,
                    );
                }
                self.last_picture_key = Some(key);
            }
        } else {
            self.picture_texture = None;
            self.last_picture_key = None;
        }

        // 4. 多宫格 JPG 纹理按当前页可见设备懒解码并缓存
        if self.display_mode == DisplayMode::Picture && self.layout != MonitorLayout::Single {
            let start = self.grid_page * cap;
            for &ip in pic_ips.iter().skip(start).take(cap) {
                let seq = server.picture_seq_for_ip(ip);
                if seq == 0 {
                    continue;
                }
                let cached_seq = self
                    .grid_pic_textures
                    .get(&ip)
                    .map(|(s, _)| *s)
                    .unwrap_or(0);
                if cached_seq != seq {
                    if let Some(pic) = server.latest_pictures_by_ip.get(&ip) {
                        let decoded = pic
                            .decoded_image
                            .clone()
                            .or_else(|| decode_image_to_rgba(&pic.raw_jpeg));
                        if let Some(frame) = decoded {
                            let size = [frame.width, frame.height];
                            let color_image =
                                egui::ColorImage::from_rgba_unmultiplied(size, &frame.rgba);
                            match self.grid_pic_textures.get_mut(&ip) {
                                Some((stored_seq, tex)) if tex.size() == size => {
                                    tex.set(color_image, egui::TextureOptions::LINEAR);
                                    *stored_seq = seq;
                                }
                                _ => {
                                    let tex = ctx.load_texture(
                                        format!("grid_pic_{}", ip),
                                        color_image,
                                        egui::TextureOptions::LINEAR,
                                    );
                                    self.grid_pic_textures.insert(ip, (seq, tex));
                                }
                            }
                        }
                    }
                }
            }
        }

        // 5. 单路视频流纹理更新（切源时立即上传快照避免黑屏闪烁）
        if !server.video_stats.is_streaming || server.latest_video_frame.is_none() {
            self.video_texture = None;
            self.last_video_frame_seq = 0;
        } else {
            let video_seq = server.video_frame_seq();
            if video_seq != self.last_video_frame_seq {
                if let Some(ref frame) = server.latest_video_frame {
                    Self::upload_frame(ctx, &mut self.video_texture, "latest_video_frame", frame);
                }
                self.last_video_frame_seq = video_seq;
            }
        }

        // 6. 多画面视频宫格纹理增量更新
        if self.display_mode == DisplayMode::LiveVideo && self.layout != MonitorLayout::Single {
            for (&conn_id, _) in &targets {
                let last_seq = self
                    .grid_textures
                    .get(&conn_id)
                    .map(|(s, _)| *s)
                    .unwrap_or(0);
                if let Some((seq, frame)) = server.latest_video_frame_for_peer(conn_id, last_seq) {
                    let size = [frame.width, frame.height];
                    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &frame.rgba);
                    match self.grid_textures.get_mut(&conn_id) {
                        Some((stored_seq, tex)) if tex.size() == size => {
                            tex.set(color_image, egui::TextureOptions::LINEAR);
                            *stored_seq = seq;
                        }
                        _ => {
                            let tex = ctx.load_texture(
                                format!("grid_video_{}", conn_id),
                                color_image,
                                egui::TextureOptions::LINEAR,
                            );
                            self.grid_textures.insert(conn_id, (seq, tex));
                        }
                    }
                }
            }
        }

        // 7. RTMP 拉流最新帧纹理（单路跟随焦点设备 + 宫格多路独立缓存）
        if !server.rtmp_pulling || server.latest_rtmp_frame.is_none() {
            self.rtmp_texture = None;
            self.last_rtmp_frame_seq = 0;
        } else if let Some(ref frame) = server.latest_rtmp_frame {
            let seq = server.rtmp_frame_seq();
            if seq != self.last_rtmp_frame_seq {
                Self::upload_frame(ctx, &mut self.rtmp_texture, "latest_rtmp_frame", frame);
                self.last_rtmp_frame_seq = seq;
            }
        }
        if self.display_mode == DisplayMode::Rtmp && self.layout != MonitorLayout::Single {
            let start = self.grid_page * cap;
            for &ip in pic_ips.iter().skip(start).take(cap) {
                let is_live = server
                    .rtmp_info_for_ip(ip)
                    .map(|s| s.is_pulling && s.frame_seq > 0)
                    .unwrap_or(false);
                if !is_live {
                    self.grid_rtmp_textures.remove(&ip);
                    continue;
                }
                let cached_seq = self
                    .grid_rtmp_textures
                    .get(&ip)
                    .map(|(s, _)| *s)
                    .unwrap_or(0);
                if let Some((seq, frame)) = server.latest_rtmp_frame_for_ip(ip, cached_seq) {
                    let size = [frame.width, frame.height];
                    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &frame.rgba);
                    match self.grid_rtmp_textures.get_mut(&ip) {
                        Some((stored_seq, tex)) if tex.size() == size => {
                            tex.set(color_image, egui::TextureOptions::LINEAR);
                            *stored_seq = seq;
                        }
                        _ => {
                            let tex = ctx.load_texture(
                                format!("grid_rtmp_{}", ip),
                                color_image,
                                egui::TextureOptions::LINEAR,
                            );
                            self.grid_rtmp_textures.insert(ip, (seq, tex));
                        }
                    }
                }
            }
        }
    }

    /// 获取当前单画布应展示的主纹理
    pub fn active_texture(
        &self,
        server: &TcpServerController,
    ) -> (Option<&egui::TextureHandle>, &'static str) {
        let _ = server;
        match self.display_mode {
            DisplayMode::LiveVideo => (self.video_texture.as_ref(), "实时视频流 (通道 2)"),
            DisplayMode::Picture => (self.picture_texture.as_ref(), "抓拍图片 (通道 1)"),
            DisplayMode::Rtmp => (self.rtmp_texture.as_ref(), "RTMP 拉流 (ffmpeg)"),
        }
    }

    /// 独立可缩放的大图预览弹窗
    pub fn render_zoom_window(
        &mut self,
        ctx: &egui::Context,
        server: &TcpServerController,
        p: &ThemePalette,
    ) {
        if !self.zoom_modal_open {
            return;
        }
        let mut open = self.zoom_modal_open;
        let (active_tex, source_desc) = self.active_texture(server);

        egui::Window::new("画面大图预览")
            .open(&mut open)
            .resizable(true)
            .default_size([960.0, 560.0])
            .min_size([400.0, 260.0])
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(format!("来源: {}", source_desc))
                        .size(11.5)
                        .color(p.text_muted),
                );
                ui.separator();

                let avail = ui.available_size();
                egui::Frame::none()
                    .fill(p.bg_canvas)
                    .rounding(Rounding::same(6.0))
                    .show(ui, |ui| {
                        ui.set_min_size(avail);
                        if let Some(tex) = active_tex {
                            let tex_size = tex.size_vec2();
                            let scale = ((avail.x - 12.0) / tex_size.x.max(1.0))
                                .min((avail.y - 12.0) / tex_size.y.max(1.0))
                                .max(0.01);
                            let fit = tex_size * scale;
                            ui.centered_and_justified(|ui| {
                                ui.add(egui::Image::new(tex).fit_to_exact_size(fit));
                            });
                        } else {
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    egui::RichText::new("当前无可用画面帧")
                                        .color(p.text_on_canvas),
                                );
                            });
                        }
                    });
            });

        self.zoom_modal_open = open;
    }
}

/// 收集 JPG 宫格使用的稳定设备 IP 顺序（优先控制在线顺序，再补充视频/历史抓拍 IP）
fn collect_picture_ips(server: &TcpServerController) -> Vec<IpAddr> {
    let mut seen: HashSet<IpAddr> = HashSet::new();
    let mut ips: Vec<IpAddr> = Vec::new();
    for dev in server.online_devices() {
        let ip = dev.addr.ip();
        if seen.insert(ip) {
            ips.push(ip);
        }
    }
    for peer in server.video_peers() {
        let ip = peer.addr.ip();
        if seen.insert(ip) {
            ips.push(ip);
        }
    }
    let mut extra: Vec<IpAddr> = server
        .latest_pictures_by_ip
        .keys()
        .copied()
        .filter(|ip| !seen.contains(ip))
        .collect();
    extra.sort();
    ips.extend(extra);
    ips
}

/// 解析单路 JPG 模式要显示的目标图片（优先当前焦点设备，无则回退全局最新）
fn resolve_single_picture(server: &TcpServerController) -> Option<(IpAddr, u64, &ReceivedPicture)> {
    let focused_ip = server
        .focused_device()
        .map(|d| d.addr.ip())
        .or_else(|| server.video_stats.connected_addr.map(|a| a.ip()));
    if let Some(ip) = focused_ip {
        if let Some(pic) = server.latest_pictures_by_ip.get(&ip) {
            let seq = server.picture_seq_for_ip(ip);
            if seq > 0 {
                return Some((ip, seq, pic));
            }
        }
    }
    let pic = server.latest_picture.as_ref()?;
    Some((pic.from_addr.ip(), server.picture_seq(), pic))
}

fn short_ip(ip: IpAddr) -> String {
    let s = ip.to_string();
    s.rsplit('.').next().unwrap_or(&s).to_string()
}

pub fn render(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    cache: &mut MonitorTextureCache,
    p: &ThemePalette,
    chibi: Option<&ChibiAssets>,
) {
    let icon = |k: ChibiIcon| chibi.and_then(|a| a.icon(k));
    let has_clients = !server.connected_clients().is_empty();
    let video_peers = server.video_peers();
    let pic_ips = collect_picture_ips(server);
    let focused_ip = server
        .focused_device()
        .map(|d| d.addr.ip())
        .or_else(|| server.video_stats.connected_addr.map(|a| a.ip()));

    theme::card(ui, p, |ui| {
        // ── 顶栏第 1 行：标题与网络推流状态 ──
        ui.horizontal_wrapped(|ui| {
            theme::card_title(ui, p, "实时画面与码流监控 (通道 1 & 2)");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let stats = &server.video_stats;
                if stats.is_recording {
                    ui.label(
                        egui::RichText::new("● 正在录像存盘")
                            .color(p.danger)
                            .size(11.5)
                            .strong(),
                    );
                }

                let rtmp_cnt = server.active_rtmp_count();
                if rtmp_cnt > 1 {
                    ui.label(
                        egui::RichText::new(format!("● RTMP拉流中({}路)", rtmp_cnt))
                            .color(p.success)
                            .size(11.5)
                            .strong(),
                    );
                } else if server.rtmp_pulling {
                    let dev_tag = focused_ip
                        .map(|ip| format!("({})", short_ip(ip)))
                        .unwrap_or_default();
                    let (txt, clr) = if server.rtmp_connected {
                        (format!("● RTMP拉流中{}", dev_tag), p.success)
                    } else {
                        (format!("● RTMP连接中{}", dev_tag), p.warning)
                    };
                    ui.label(egui::RichText::new(txt).color(clr).size(11.5).strong());
                }

                if stats.is_streaming {
                    ui.label(
                        egui::RichText::new(format!(
                            "● {:.1} KB/s ({:.2} MB)",
                            stats.bitrate_kbps,
                            stats.total_bytes as f64 / (1024.0 * 1024.0)
                        ))
                        .monospace()
                        .color(p.success)
                        .size(11.5)
                        .strong(),
                    );
                } else {
                    ui.label(
                        egui::RichText::new("○ 视频流: 未推流")
                            .color(p.text_muted)
                            .size(11.5),
                    );
                }
            });
        });

        // ── 顶栏第 2 行：固定单行正交控制（布局 | 画面 | 解码 互不干扰） ──
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.label(egui::RichText::new("布局:").size(11.5).color(p.text_muted));
            for l in [
                MonitorLayout::Single,
                MonitorLayout::Grid2x2,
                MonitorLayout::Grid3x3,
            ] {
                if ui.selectable_label(cache.layout == l, l.label()).clicked()
                    && cache.layout != l
                {
                    cache.layout = l;
                    cache.grid_page = 0;
                }
            }

            if cache.layout != MonitorLayout::Single {
                let cap = cache.layout.capacity();
                let total_items = match cache.display_mode {
                    DisplayMode::Picture | DisplayMode::Rtmp => pic_ips.len(),
                    DisplayMode::LiveVideo => video_peers.len(),
                };
                let total_pages = (total_items.max(1) + cap - 1) / cap;
                if total_pages > 1 {
                    if ui
                        .add_enabled(cache.grid_page > 0, egui::Button::new("◀").small())
                        .clicked()
                    {
                        cache.grid_page -= 1;
                    }
                    ui.label(
                        egui::RichText::new(format!("{}/{}", cache.grid_page + 1, total_pages))
                            .monospace()
                            .size(11.0)
                            .color(p.text_secondary),
                    );
                    if ui
                        .add_enabled(
                            cache.grid_page + 1 < total_pages,
                            egui::Button::new("▶").small(),
                        )
                        .clicked()
                    {
                        cache.grid_page += 1;
                    }
                }
            }

            ui.separator();

            ui.label(egui::RichText::new("画面:").size(11.5).color(p.text_muted));
            for m in [
                DisplayMode::LiveVideo,
                DisplayMode::Picture,
                DisplayMode::Rtmp,
            ] {
                let resp = ui.selectable_label(cache.display_mode == m, m.label());
                let resp = if m == DisplayMode::Picture {
                    match resolve_single_picture(server) {
                        Some((ip, _, pic)) => resp.on_hover_text(format!(
                            "查看抓拍 JPG（随当前布局显示单路或宫格）\n默认聚焦: {} · {}",
                            ip, pic.filename
                        )),
                        None => resp.on_hover_text("暂无抓拍图片（等待设备上传 JPG）"),
                    }
                } else {
                    resp
                };
                if resp.clicked() && cache.display_mode != m {
                    cache.display_mode = m;
                    cache.grid_page = 0;
                }
            }

            ui.separator();

            ui.label(egui::RichText::new("解码:").size(11.5).color(p.text_muted));
            let forced = server.video_stats.forced_codec;
            if ui.selectable_label(forced.is_none(), "自适应").clicked() {
                server.set_video_forced_codec(None);
            }
            if ui
                .selectable_label(forced == Some(VideoCodec::H264), "H.264")
                .clicked()
            {
                server.set_video_forced_codec(Some(VideoCodec::H264));
            }
            if ui
                .selectable_label(forced == Some(VideoCodec::H265), "H.265")
                .clicked()
            {
                server.set_video_forced_codec(Some(VideoCodec::H265));
            }
        });

        // ── 单路视频模式：视频源切换栏（<=3 台平铺按钮；>3 台自动切 ComboBox 防撑爆布局） ──
        if cache.layout == MonitorLayout::Single
            && cache.display_mode == DisplayMode::LiveVideo
            && !video_peers.is_empty()
        {
            let mut switch_peer: Option<(u64, IpAddr)> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(5.0, 2.0);
                ui.label(egui::RichText::new("视频源:").size(11.5).color(p.text_muted));

                if video_peers.len() <= 3 {
                    for peer in &video_peers {
                        let rec_mark = if peer.is_recording { " ●录" } else { "" };
                        let label = format!(
                            "{} ({:.0} KB/s){}",
                            peer.addr.ip(),
                            peer.bitrate_kbps,
                            rec_mark
                        );
                        if ui
                            .selectable_label(
                                peer.is_selected,
                                egui::RichText::new(label).monospace().size(11.0),
                            )
                            .on_hover_text(format!(
                                "地址: {}\n编码: {}\n点击切换实时预览与控制焦点",
                                peer.addr,
                                peer.codec.display_name()
                            ))
                            .clicked()
                        {
                            switch_peer = Some((peer.conn_id, peer.addr.ip()));
                        }
                    }
                } else {
                    let cur_idx = video_peers
                        .iter()
                        .position(|p| p.is_selected)
                        .unwrap_or(0);
                    let cur_peer = &video_peers[cur_idx];
                    let prev_idx = if cur_idx == 0 {
                        video_peers.len() - 1
                    } else {
                        cur_idx - 1
                    };
                    let next_idx = (cur_idx + 1) % video_peers.len();

                    if ui.small_button("◀").on_hover_text("上一路").clicked() {
                        let t = &video_peers[prev_idx];
                        switch_peer = Some((t.conn_id, t.addr.ip()));
                    }
                    let selected_text = format!(
                        "{} ({:.0} KB/s) [共 {} 路]",
                        cur_peer.addr.ip(),
                        cur_peer.bitrate_kbps,
                        video_peers.len()
                    );
                    egui::ComboBox::from_id_source("single_video_peer_combo")
                        .selected_text(egui::RichText::new(selected_text).monospace().size(11.0))
                        .show_ui(ui, |ui| {
                            for peer in &video_peers {
                                let rec_mark = if peer.is_recording { " ●录" } else { "" };
                                let txt = format!(
                                    "{} ({:.0} KB/s) {}{}",
                                    peer.addr.ip(),
                                    peer.bitrate_kbps,
                                    peer.codec.display_name(),
                                    rec_mark
                                );
                                if ui.selectable_label(peer.is_selected, txt).clicked() {
                                    switch_peer = Some((peer.conn_id, peer.addr.ip()));
                                }
                            }
                        });
                    if ui.small_button("▶").on_hover_text("下一路").clicked() {
                        let t = &video_peers[next_idx];
                        switch_peer = Some((t.conn_id, t.addr.ip()));
                    }
                }
            });

            if let Some((conn_id, ip)) = switch_peer {
                server.select_video_peer(conn_id);
                server.select_client_by_ip(ip);
            }
        }

        ui.add_space(4.0);

        // ── 主画面渲染视窗（按 布局 × 内容 正交分派） ──
        let frame_width = ui.available_width();
        let frame_height = (ui.available_height() - 216.0).clamp(220.0, 620.0);
        let (active_tex, source_desc) = cache.active_texture(server);
        let has_texture = active_tex.is_some();
        let is_single_canvas = cache.layout == MonitorLayout::Single;

        if is_single_canvas {
            let show_chibi_idle = !has_texture && chibi.and_then(|a| a.mascot()).is_some();
            let canvas_bg = if show_chibi_idle {
                Color32::from_rgb(255, 244, 227)
            } else {
                p.bg_canvas
            };

            egui::Frame::none()
                .fill(canvas_bg)
                .stroke(Stroke::new(if p.is_chibi { 1.6 } else { 1.0 }, p.border))
                .rounding(Rounding::same(if p.is_chibi { 10.0 } else { 6.0 }))
                .show(ui, |ui| {
                    ui.set_min_height(frame_height);
                    ui.set_max_height(frame_height);
                    ui.set_width(frame_width);

                    if let Some(tex) = active_tex {
                        let tex_size = tex.size_vec2();
                        let max_w = (frame_width - 12.0).max(16.0);
                        let max_h = (frame_height - 12.0).max(16.0);
                        let scale = (max_w / tex_size.x.max(1.0)).min(max_h / tex_size.y.max(1.0));
                        let fit_size = tex_size * scale;

                        ui.centered_and_justified(|ui| {
                            ui.add(egui::Image::new(tex).fit_to_exact_size(fit_size));
                        });
                    } else {
                        render_single_idle_placeholder(
                            ui,
                            server,
                            cache,
                            frame_height,
                            show_chibi_idle,
                            p,
                            chibi,
                        );
                    }
                });
        } else if cache.display_mode == DisplayMode::Picture {
            render_picture_grid_view(
                ui,
                server,
                cache,
                &pic_ips,
                focused_ip,
                frame_width,
                frame_height,
                p,
            );
        } else if cache.display_mode == DisplayMode::Rtmp {
            render_rtmp_grid_view(
                ui,
                server,
                cache,
                &pic_ips,
                focused_ip,
                frame_width,
                frame_height,
                p,
            );
        } else {
            render_video_grid_view(ui, server, cache, &video_peers, frame_width, frame_height, p);
        }

        // 视窗底部来源指示与放大预览按钮
        ui.horizontal(|ui| {
            let src_txt = if !is_single_canvas {
                let cap = cache.layout.capacity();
                let (kind, count) = match cache.display_mode {
                    DisplayMode::Picture => ("抓拍 JPG", pic_ips.len()),
                    DisplayMode::Rtmp => ("RTMP 拉流", pic_ips.len()),
                    DisplayMode::LiveVideo => ("实时视频", video_peers.len()),
                };
                let total_pages = (count.max(1) + cap - 1) / cap;
                format!(
                    "当前视图: {} · {} (第 {}/{} 页，共 {} 台，单击聚焦 / 双击放大单路)",
                    cache.layout.label(),
                    kind,
                    cache.grid_page + 1,
                    total_pages,
                    count
                )
            } else if has_texture {
                if cache.display_mode == DisplayMode::Rtmp {
                    if let Some(ip) = focused_ip {
                        let url_hint = server
                            .rtmp_info_for_ip(ip)
                            .map(|s| format!(" · {}", s.pull_url))
                            .unwrap_or_default();
                        format!("当前来源: RTMP 拉流 ({}{})", ip, url_hint)
                    } else {
                        format!("当前来源: {}", source_desc)
                    }
                } else if cache.display_mode == DisplayMode::LiveVideo {
                    if let Some(addr) = server.video_stats.connected_addr {
                        format!("当前来源: 实时视频流 ({})", addr.ip())
                    } else {
                        format!("当前来源: {}", source_desc)
                    }
                } else if let Some((ip, _, pic)) = resolve_single_picture(server) {
                    format!("当前来源: 抓拍 JPG ({} · {})", ip, pic.filename)
                } else {
                    format!("当前来源: {}", source_desc)
                }
            } else {
                "当前来源: 无画面".to_string()
            };
            ui.label(egui::RichText::new(src_txt).size(11.0).color(p.text_muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if is_single_canvas {
                    let zoom_label = if cache.zoom_modal_open {
                        "关闭大图"
                    } else {
                        "放大预览"
                    };
                    if ui
                        .add_enabled(has_texture, egui::Button::new(zoom_label).small())
                        .clicked()
                    {
                        cache.zoom_modal_open = !cache.zoom_modal_open;
                    }
                }
            });
        });

        ui.add_space(4.0);

        // ── 车牌识别文字结果展示栏（两行清晰排版，彻底消除文字重叠） ──
        render_plate_result_card(ui, server, p);

        ui.add_space(4.0);

        // ── H.264 / H.265 码流格式与协议深度分析面板 ──
        render_codec_analysis_panel(ui, server, p);

        ui.add_space(4.0);

        // ── 视频流联动指令与录像/播放控制 ──
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let can_cmd_video = server.is_running() && has_clients;

            if ui
                .add_enabled(
                    can_cmd_video,
                    theme::success_button(
                        p,
                        icon(ChibiIcon::Play),
                        if chibi.is_some() {
                            "开启推流"
                        } else {
                            "▶ 开启推流"
                        },
                    ),
                )
                .on_hover_text("下发 MSG_RECORD_ON (0x0F)，按当前分发模式开启通道 2 裸视频流上报")
                .clicked()
            {
                server.cmd_start_send_video();
            }

            if ui
                .add_enabled(
                    can_cmd_video,
                    theme::danger_button(
                        p,
                        icon(ChibiIcon::Stop),
                        if chibi.is_some() {
                            "停止推流"
                        } else {
                            "⏹ 停止推流"
                        },
                        false,
                    ),
                )
                .on_hover_text("下发 MSG_RECORD_OFF (0x11)，按当前分发模式停止通道 2 裸视频流上报")
                .clicked()
            {
                server.cmd_stop_send_video();
            }

            let rec_target = server.video_recording_target();
            let ext = server.video_stats.detected_codec.file_extension();
            let rec_text = if let Some((_, addr, _)) = rec_target.as_ref() {
                let s = short_ip(addr.ip());
                if chibi.is_some() {
                    format!("停存({})", s)
                } else {
                    format!("⏹ 停存({})", s)
                }
            } else if chibi.is_some() {
                format!("存盘(.{})", ext)
            } else {
                format!("● 存盘(.{})", ext)
            };
            let rec_icon = if rec_target.is_some() {
                icon(ChibiIcon::Stop)
            } else {
                icon(ChibiIcon::Video)
            };
            let can_rec = server.is_running()
                && (rec_target.is_some() || server.video_stats.is_streaming);
            if ui
                .add_enabled(can_rec, theme::icon_button(p, rec_icon, rec_text))
                .on_hover_text("将当前选中视频源的裸码流保存到 captures 目录")
                .clicked()
            {
                let _ = server.toggle_video_recording();
            }

            let saving_jpg = server.is_saving_pictures();
            let jpg_save_text = if saving_jpg {
                if chibi.is_some() {
                    "停存JPG"
                } else {
                    "● 存图(JPG)"
                }
            } else if chibi.is_some() {
                "存图(JPG)"
            } else {
                "○ 存图(JPG)"
            };
            let jpg_save_btn = if saving_jpg {
                theme::danger_button(p, icon(ChibiIcon::Camera), jpg_save_text, false)
            } else {
                theme::icon_button(p, icon(ChibiIcon::Camera), jpg_save_text)
            };
            if ui
                .add(jpg_save_btn)
                .on_hover_text(if saving_jpg {
                    "当前正在自动保存抓拍 JPG 至 captures/<IP>/（点击关闭）"
                } else {
                    "当前仅预览抓拍 JPG 不落盘（点击开启自动存盘）"
                })
                .clicked()
            {
                let _ = server.toggle_picture_save();
            }

            let ffplay_label = if server.video_stats.is_ffplay_live_running {
                if chibi.is_some() {
                    "FFplay中"
                } else {
                    "● FFplay中"
                }
            } else if chibi.is_some() {
                "FFplay"
            } else {
                "▶ FFplay"
            };
            let can_ffplay = server.is_running() && server.video_stats.is_streaming;
            if ui
                .add_enabled(
                    can_ffplay,
                    theme::icon_button(p, icon(ChibiIcon::Video), ffplay_label),
                )
                .on_hover_text("调用系统 FFplay 独立窗口实时低延迟监看 (管道直通)")
                .clicked()
            {
                let _ = server.launch_live_ffplay();
            }

            if ui
                .add(theme::icon_button(
                    p,
                    icon(ChibiIcon::Play),
                    if chibi.is_some() { "播录像" } else { "▶ 播录像" },
                ))
                .on_hover_text("调用系统 FFplay 回放最近存盘的录像文件")
                .clicked()
            {
                let _ = server.play_latest_recording();
            }

            if ui
                .add(theme::icon_button(p, icon(ChibiIcon::Folder), "目录"))
                .on_hover_text("打开本地 captures 抓拍与录像目录")
                .clicked()
            {
                server.open_captures_dir();
            }
        });
    });
}

fn render_single_idle_placeholder(
    ui: &mut egui::Ui,
    server: &TcpServerController,
    cache: &MonitorTextureCache,
    frame_height: f32,
    show_chibi_idle: bool,
    p: &ThemePalette,
    chibi: Option<&ChibiAssets>,
) {
    let (title_clr, muted_clr, info_clr, warn_clr) = if show_chibi_idle {
        (p.text_primary, p.text_secondary, p.info, p.warning)
    } else {
        (
            p.text_on_canvas,
            Color32::from_rgb(148, 163, 184),
            Color32::from_rgb(125, 211, 252),
            Color32::from_rgb(252, 211, 77),
        )
    };
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            if let Some(mascot) = chibi.and_then(|a| a.mascot()) {
                let mascot_sz = (frame_height - 96.0).clamp(110.0, 190.0);
                ui.add(
                    egui::Image::new(mascot).fit_to_exact_size(egui::vec2(mascot_sz, mascot_sz)),
                );
                ui.add_space(4.0);
            }
            ui.label(
                egui::RichText::new(if show_chibi_idle {
                    "小埋待机中~ 等待画面连入"
                } else {
                    "实时画面与视频播放视窗"
                })
                .size(14.0)
                .strong()
                .color(title_clr),
            );
            ui.add_space(4.0);
            match cache.display_mode {
                DisplayMode::Rtmp => {
                    let focused_ip = server.focused_device().map(|d| d.addr.ip());
                    if server.rtmp_pulling {
                        let wait_txt = if server.rtmp_connected {
                            "RTMP 拉流已连接，正在等待画面帧..."
                        } else {
                            "正在通过 ffmpeg 拉取 RTMP 流，等待设备推流..."
                        };
                        ui.label(egui::RichText::new(wait_txt).size(12.0).color(info_clr));
                    } else if let Some(ip) = focused_ip {
                        ui.label(
                            egui::RichText::new(format!(
                                "当前聚焦设备 ({}) 未开启 RTMP（点击右侧【开启 RTMP】启动）",
                                ip
                            ))
                            .size(11.5)
                            .color(muted_clr),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new("点击右侧【开启 RTMP】后自动拉流显示")
                                .size(11.5)
                                .color(muted_clr),
                        );
                    }
                    if let Some(ref err) = server.rtmp_last_error {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(format!("拉流状态: {}", err))
                                .size(11.0)
                                .color(warn_clr),
                        );
                    }
                }
                DisplayMode::Picture => {
                    ui.label(
                        egui::RichText::new("暂无抓拍 JPG 图片（等待设备上传或点击右侧抓图）")
                            .size(11.5)
                            .color(muted_clr),
                    );
                }
                DisplayMode::LiveVideo => {
                    if server.video_stats.is_streaming {
                        ui.label(
                            egui::RichText::new(format!(
                                "正在接收裸码流 ({}，已收 {:.1} KB)...",
                                server.video_stats.detected_codec.display_name(),
                                server.video_stats.total_bytes as f64 / 1024.0
                            ))
                            .size(12.0)
                            .color(info_clr),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(
                                "等待关键帧秒切中；若长期无画面，可点击下方【FFplay】直连监看",
                            )
                            .size(11.0)
                            .color(muted_clr),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(
                                "1. 点击顶部【JPG】查看各设备抓拍图片\n2. 点击下方【开启推流】推送通道 2 裸视频流",
                            )
                            .size(11.5)
                            .color(muted_clr),
                        );
                    }
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn render_video_grid_view(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    cache: &mut MonitorTextureCache,
    video_peers: &[VideoPeerSummary],
    total_w: f32,
    total_h: f32,
    p: &ThemePalette,
) {
    let cols = cache.layout.cols();
    let rows = cols;
    let gap = 6.0;
    let cell_w = ((total_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(100.0);
    let cell_h = ((total_h - gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(78.0);
    let start = cache.grid_page * (cols * rows);

    let mut focus_action: Option<(u64, IpAddr, bool)> = None;

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = gap;
        for r in 0..rows {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for c in 0..cols {
                    let idx = start + r * cols + c;
                    let peer_opt = video_peers.get(idx);
                    let is_sel = peer_opt.map(|x| x.is_selected).unwrap_or(false);
                    let border_clr = if is_sel { p.accent } else { p.border };
                    let border_w = if is_sel { 2.0 } else { 1.0 };

                    let resp = egui::Frame::none()
                        .fill(p.bg_canvas)
                        .stroke(Stroke::new(border_w, border_clr))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::same(3.0))
                        .show(ui, |ui| {
                            let inner_w = (cell_w - 8.0).max(20.0);
                            let inner_h = (cell_h - 8.0).max(20.0);
                            ui.set_min_size(egui::vec2(inner_w, inner_h));
                            ui.set_max_size(egui::vec2(inner_w, inner_h));

                            if let Some(peer) = peer_opt {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(
                                            egui::RichText::new(peer.addr.ip().to_string())
                                                .monospace()
                                                .size(10.0)
                                                .strong()
                                                .color(if is_sel {
                                                    p.accent
                                                } else {
                                                    p.text_on_canvas
                                                }),
                                        );
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{:.0}KB/s",
                                                peer.bitrate_kbps
                                            ))
                                            .monospace()
                                            .size(9.5)
                                            .color(Color32::from_rgb(148, 163, 184)),
                                        );
                                        if peer.is_recording {
                                            ui.label(
                                                egui::RichText::new("●录")
                                                    .size(9.5)
                                                    .color(p.danger)
                                                    .strong(),
                                            );
                                        }
                                    });

                                    let img_w = inner_w;
                                    let img_h = (inner_h - 18.0).max(20.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(img_w, img_h),
                                        egui::Layout::centered_and_justified(
                                            egui::Direction::LeftToRight,
                                        ),
                                        |ui| {
                                            if let Some((_, tex)) =
                                                cache.grid_textures.get(&peer.conn_id)
                                            {
                                                let ts = tex.size_vec2();
                                                let sc = (img_w / ts.x.max(1.0))
                                                    .min(img_h / ts.y.max(1.0));
                                                let fit = ts * sc;
                                                ui.add(egui::Image::new(tex).fit_to_exact_size(fit));
                                            } else {
                                                ui.label(
                                                    egui::RichText::new(if peer.bitrate_kbps > 0.0 {
                                                        "解码中..."
                                                    } else {
                                                        "无码流"
                                                    })
                                                    .size(10.5)
                                                    .color(Color32::from_rgb(148, 163, 184)),
                                                );
                                            }
                                        },
                                    );
                                });
                            } else {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        egui::RichText::new("空闲通道")
                                            .size(10.5)
                                            .color(Color32::from_rgb(100, 116, 139)),
                                    );
                                });
                            }
                        });

                    if let Some(peer) = peer_opt {
                        let interact = ui.interact(
                            resp.response.rect,
                            ui.id().with(("video_grid_cell", peer.conn_id)),
                            Sense::click(),
                        );
                        if interact.double_clicked() {
                            focus_action = Some((peer.conn_id, peer.addr.ip(), true));
                        } else if interact.clicked() {
                            focus_action = Some((peer.conn_id, peer.addr.ip(), false));
                        }
                    }
                }
            });
        }
    });

    if let Some((conn_id, ip, expand_single)) = focus_action {
        server.select_video_peer(conn_id);
        server.select_client_by_ip(ip);
        if expand_single {
            cache.layout = MonitorLayout::Single;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_picture_grid_view(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    cache: &mut MonitorTextureCache,
    pic_ips: &[IpAddr],
    focused_ip: Option<IpAddr>,
    total_w: f32,
    total_h: f32,
    p: &ThemePalette,
) {
    let cols = cache.layout.cols();
    let rows = cols;
    let gap = 6.0;
    let cell_w = ((total_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(100.0);
    let cell_h = ((total_h - gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(78.0);
    let start = cache.grid_page * (cols * rows);

    let mut focus_action: Option<(IpAddr, bool)> = None;

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = gap;
        for r in 0..rows {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for c in 0..cols {
                    let idx = start + r * cols + c;
                    let ip_opt = pic_ips.get(idx).copied();
                    let is_sel = ip_opt.is_some() && ip_opt == focused_ip;
                    let border_clr = if is_sel { p.accent } else { p.border };
                    let border_w = if is_sel { 2.0 } else { 1.0 };

                    let resp = egui::Frame::none()
                        .fill(p.bg_canvas)
                        .stroke(Stroke::new(border_w, border_clr))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::same(3.0))
                        .show(ui, |ui| {
                            let inner_w = (cell_w - 8.0).max(20.0);
                            let inner_h = (cell_h - 8.0).max(20.0);
                            ui.set_min_size(egui::vec2(inner_w, inner_h));
                            ui.set_max_size(egui::vec2(inner_w, inner_h));

                            if let Some(ip) = ip_opt {
                                let pic_opt = server.latest_pictures_by_ip.get(&ip);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(
                                            egui::RichText::new(ip.to_string())
                                                .monospace()
                                                .size(10.0)
                                                .strong()
                                                .color(if is_sel {
                                                    p.accent
                                                } else {
                                                    p.text_on_canvas
                                                }),
                                        );
                                        if let Some(pic) = pic_opt {
                                            ui.label(
                                                egui::RichText::new(
                                                    pic.decoded_plate.display_summary(),
                                                )
                                                .size(9.5)
                                                .color(p.success)
                                                .strong(),
                                            );
                                        }
                                    });

                                    let img_w = inner_w;
                                    let img_h = (inner_h - 18.0).max(20.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(img_w, img_h),
                                        egui::Layout::centered_and_justified(
                                            egui::Direction::LeftToRight,
                                        ),
                                        |ui| {
                                            if let Some((_, tex)) =
                                                cache.grid_pic_textures.get(&ip)
                                            {
                                                let ts = tex.size_vec2();
                                                let sc = (img_w / ts.x.max(1.0))
                                                    .min(img_h / ts.y.max(1.0));
                                                let fit = ts * sc;
                                                ui.add(egui::Image::new(tex).fit_to_exact_size(fit));
                                            } else {
                                                ui.label(
                                                    egui::RichText::new("暂无抓拍")
                                                        .size(10.5)
                                                        .color(Color32::from_rgb(148, 163, 184)),
                                                );
                                            }
                                        },
                                    );
                                });
                            } else {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        egui::RichText::new("空闲通道")
                                            .size(10.5)
                                            .color(Color32::from_rgb(100, 116, 139)),
                                    );
                                });
                            }
                        });

                    if let Some(ip) = ip_opt {
                        let interact = ui.interact(
                            resp.response.rect,
                            ui.id().with(("pic_grid_cell", ip)),
                            Sense::click(),
                        );
                        if interact.double_clicked() {
                            focus_action = Some((ip, true));
                        } else if interact.clicked() {
                            focus_action = Some((ip, false));
                        }
                    }
                }
            });
        }
    });

    if let Some((ip, expand_single)) = focus_action {
        server.focus_device_by_ip(ip);
        if expand_single {
            cache.layout = MonitorLayout::Single;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_rtmp_grid_view(
    ui: &mut egui::Ui,
    server: &mut TcpServerController,
    cache: &mut MonitorTextureCache,
    pic_ips: &[IpAddr],
    focused_ip: Option<IpAddr>,
    total_w: f32,
    total_h: f32,
    p: &ThemePalette,
) {
    let cols = cache.layout.cols();
    let rows = cols;
    let gap = 6.0;
    let cell_w = ((total_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(100.0);
    let cell_h = ((total_h - gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(78.0);
    let start = cache.grid_page * (cols * rows);

    let mut focus_action: Option<(IpAddr, bool)> = None;

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = gap;
        for r in 0..rows {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for c in 0..cols {
                    let idx = start + r * cols + c;
                    let ip_opt = pic_ips.get(idx).copied();
                    let is_sel = ip_opt.is_some() && ip_opt == focused_ip;
                    let border_clr = if is_sel { p.accent } else { p.border };
                    let border_w = if is_sel { 2.0 } else { 1.0 };

                    let resp = egui::Frame::none()
                        .fill(p.bg_canvas)
                        .stroke(Stroke::new(border_w, border_clr))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::same(3.0))
                        .show(ui, |ui| {
                            let inner_w = (cell_w - 8.0).max(20.0);
                            let inner_h = (cell_h - 8.0).max(20.0);
                            ui.set_min_size(egui::vec2(inner_w, inner_h));
                            ui.set_max_size(egui::vec2(inner_w, inner_h));

                            if let Some(ip) = ip_opt {
                                let info = server.rtmp_info_for_ip(ip);
                                let (badge, badge_clr) = match info {
                                    Some(s) if s.connected => ("●RTMP", p.success),
                                    Some(s) if s.is_pulling => ("连接中...", p.warning),
                                    _ => ("未开启", Color32::from_rgb(148, 163, 184)),
                                };
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        ui.label(
                                            egui::RichText::new(ip.to_string())
                                                .monospace()
                                                .size(10.0)
                                                .strong()
                                                .color(if is_sel {
                                                    p.accent
                                                } else {
                                                    p.text_on_canvas
                                                }),
                                        );
                                        ui.label(
                                            egui::RichText::new(badge)
                                                .size(9.5)
                                                .color(badge_clr)
                                                .strong(),
                                        );
                                    });

                                    let img_w = inner_w;
                                    let img_h = (inner_h - 18.0).max(20.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(img_w, img_h),
                                        egui::Layout::centered_and_justified(
                                            egui::Direction::LeftToRight,
                                        ),
                                        |ui| {
                                            if let Some((_, tex)) =
                                                cache.grid_rtmp_textures.get(&ip)
                                            {
                                                let ts = tex.size_vec2();
                                                let sc = (img_w / ts.x.max(1.0))
                                                    .min(img_h / ts.y.max(1.0));
                                                let fit = ts * sc;
                                                ui.add(egui::Image::new(tex).fit_to_exact_size(fit));
                                            } else {
                                                let placeholder = match info {
                                                    Some(s) if s.is_pulling => "等待 RTMP 画面...",
                                                    _ => "RTMP 未开启",
                                                };
                                                ui.label(
                                                    egui::RichText::new(placeholder)
                                                        .size(10.5)
                                                        .color(Color32::from_rgb(148, 163, 184)),
                                                );
                                            }
                                        },
                                    );
                                });
                            } else {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        egui::RichText::new("空闲通道")
                                            .size(10.5)
                                            .color(Color32::from_rgb(100, 116, 139)),
                                    );
                                });
                            }
                        });

                    if let Some(ip) = ip_opt {
                        let interact = ui.interact(
                            resp.response.rect,
                            ui.id().with(("rtmp_grid_cell", ip)),
                            Sense::click(),
                        );
                        if interact.double_clicked() {
                            focus_action = Some((ip, true));
                        } else if interact.clicked() {
                            focus_action = Some((ip, false));
                        }
                    }
                }
            });
        }
    });

    if let Some((ip, expand_single)) = focus_action {
        server.focus_device_by_ip(ip);
        if expand_single {
            cache.layout = MonitorLayout::Single;
        }
    }
}

/// 渲染车牌识别文字结果卡片（两行排版，彻底杜绝蓝色徽标与文件名重叠）
fn render_plate_result_card(
    ui: &mut egui::Ui,
    server: &TcpServerController,
    p: &ThemePalette,
) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new("识别结果:")
                    .size(12.0)
                    .color(p.text_primary)
                    .strong(),
            );

            if let Some(ref pic) = server.latest_picture {
                let decoded = &pic.decoded_plate;
                let display_text = decoded.display_summary();

                // 仿真中国蓝牌徽标
                egui::Frame::none()
                    .fill(Color32::from_rgb(24, 72, 178))
                    .rounding(Rounding::same(4.0))
                    .stroke(Stroke::new(1.2, Color32::from_rgb(180, 210, 255)))
                    .inner_margin(Margin::symmetric(8.0, 2.0))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(&display_text)
                                .size(14.0)
                                .color(Color32::WHITE)
                                .strong(),
                        );
                    });

                ui.label(
                    egui::RichText::new(format!("来源 {}", pic.from_addr.ip()))
                        .monospace()
                        .size(11.0)
                        .color(p.info),
                );

                if let Some(ref c_txt) = decoded.container_text {
                    ui.label(
                        egui::RichText::new(format!("箱号: {}", c_txt))
                            .monospace()
                            .size(11.0)
                            .color(p.success),
                    );
                }
            } else {
                ui.label(
                    egui::RichText::new("(等待设备端触发识别并上传图片)")
                        .size(11.5)
                        .color(p.text_muted),
                );
            }
        });

        if let Some(ref pic) = server.latest_picture {
            let decoded = &pic.decoded_plate;
            let mut detail_parts = Vec::new();
            if decoded.is_translated_from_indices && !decoded.indices.is_empty() {
                let idx_s = decoded
                    .indices
                    .iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                detail_parts.push(format!("索引: [{}]", idx_s));
            }
            detail_parts.push(format!(
                "{} | {:.1} KB",
                pic.filename,
                pic.file_size as f64 / 1024.0
            ));
            ui.add(
                egui::Label::new(
                    egui::RichText::new(detail_parts.join("  •  "))
                        .monospace()
                        .size(10.5)
                        .color(p.text_muted),
                )
                .truncate(true),
            )
            .on_hover_text(if pic.saved_to_disk {
                pic.saved_path.display().to_string()
            } else {
                "未存盘（点击下方【存图(JPG)】可开启自动保存）".to_string()
            });
        }
    });
}

/// 渲染 H.264 / H.265 码流格式与协议深度分析面板
fn render_codec_analysis_panel(
    ui: &mut egui::Ui,
    server: &TcpServerController,
    p: &ThemePalette,
) {
    let stats = &server.video_stats;

    egui::Frame::none()
        .fill(p.bg_card_subtle)
        .rounding(Rounding::same(6.0))
        .stroke(Stroke::new(1.0, p.border))
        .inner_margin(Margin::symmetric(8.0, 5.0))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("码流解析:")
                        .size(11.5)
                        .color(p.text_primary)
                        .strong(),
                );

                match stats.detected_codec {
                    VideoCodec::H264 => theme::solid_badge(ui, "H.264 / AVC", p.badge_h264),
                    VideoCodec::H265 => theme::solid_badge(ui, "H.265 / HEVC", p.badge_h265),
                    VideoCodec::Unknown => theme::solid_badge(ui, "等待码流", p.badge_neutral),
                }

                if let Some(ref res) = stats.resolution {
                    let res_desc = format!("{} × {} ({})", res.width, res.height, res.profile);
                    theme::solid_badge(ui, &res_desc, p.badge_res);
                }

                if stats.is_streaming {
                    ui.label(
                        egui::RichText::new(format!("{:.1} FPS", stats.current_fps))
                            .monospace()
                            .size(11.5)
                            .color(p.success)
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "I帧:{}  P帧:{}  GOP:{}",
                            stats.keyframe_count, stats.slice_count, stats.last_gop_size
                        ))
                        .monospace()
                        .size(11.0)
                        .color(p.text_secondary),
                    );
                    if !stats.last_nalu_desc.is_empty() {
                        ui.label(
                            egui::RichText::new(format!("最近: {}", stats.last_nalu_desc))
                                .monospace()
                                .size(10.5)
                                .color(p.text_muted),
                        );
                    }
                } else {
                    ui.label(
                        egui::RichText::new("等待通道 2 码流接入...")
                            .size(11.0)
                            .color(p.text_muted),
                    );
                }
            });
        });
}
