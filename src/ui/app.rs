//! 主 UI 应用程序实现

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use egui::{Margin, Stroke};
use serde_json::{json, Value};

use super::api_docs_modal::{self, ApiDocsState};
use super::chibi_assets::{ChibiAssets, ChibiIcon};
use super::config_panel::{self, ConfigPanelState};
use super::log_view::{self, LogEntry, LogSource, LogViewState};
use super::monitor_view::{DisplayMode, MonitorLayout, MonitorTextureCache};
use super::server_panel::{self, ServerPanelState};
use super::theme::{self, UiTheme};
use crate::api::{encode_rgba_to_png, ApiHttpRequest, ApiHttpResponse, LocalApiServer};
use crate::client::{ClientEvent, ConfigClient, ConnectionStatus};
use crate::config::AppConfig;
use crate::protocol::nalu_parser::VideoCodec;
use crate::server::{SendMode, ServerEvent, TcpServerController};
use crate::ui_waker::UiWaker;

pub struct App {
    config_client: ConfigClient,
    server: TcpServerController,
    api_server: LocalApiServer,
    api_docs_state: ApiDocsState,
    last_api_snapshot_at: Instant,
    persist_config: bool,
    waker: UiWaker,
    config: AppConfig,
    texture_cache: MonitorTextureCache,
    logs: VecDeque<LogEntry>,
    log_state: LogViewState,
    config_panel_state: ConfigPanelState,
    server_panel_state: ServerPanelState,
    theme: UiTheme,
    theme_applied: bool,
    chibi_assets: ChibiAssets,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        let (config, loaded) = AppConfig::load_or_default();
        Self::from_config_inner(config, loaded, true)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        let mut config = AppConfig::default();
        config.api_port = 0;
        Self::from_config_inner(config, false, false)
    }

    fn from_config_inner(config: AppConfig, loaded: bool, persist_config: bool) -> Self {
        let theme = UiTheme::from_key(&config.theme);
        let waker = UiWaker::new();
        let mut config_client = ConfigClient::from_config(&config);
        config_client.set_waker(waker.clone());
        let mut server = TcpServerController::from_config(&config);
        server.set_waker(waker.clone());
        let api_server = LocalApiServer::start(config.api_port, waker.clone());

        let mut app = Self {
            config_client,
            server,
            api_server,
            api_docs_state: ApiDocsState::default(),
            last_api_snapshot_at: Instant::now() - Duration::from_secs(10),
            persist_config,
            waker,
            config,
            texture_cache: MonitorTextureCache::new(),
            logs: VecDeque::with_capacity(512),
            log_state: LogViewState::default(),
            config_panel_state: ConfigPanelState::default(),
            server_panel_state: ServerPanelState::default(),
            theme,
            theme_applied: false,
            chibi_assets: ChibiAssets::new(),
        };

        if loaded {
            let path = AppConfig::config_path();
            app.add_log(
                LogSource::Success,
                format!("已从本地备份文件读取上次配置: {}", path.display()),
            );
        } else {
            app.add_log(
                LogSource::Server,
                "未发现历史配置备份，已采用默认出厂配置。",
            );
        }

        if app.api_server.is_running() {
            app.add_log(
                LogSource::Success,
                format!(
                    "本地 HTTP API 服务已启动: {} (GET /api/help 查看接口文档)",
                    app.api_server.base_url()
                ),
            );
        } else if let Some(err) = app.api_server.last_error() {
            app.add_log(
                LogSource::Error,
                format!("本地 HTTP API 服务启动失败: {}", err),
            );
        }

        app.add_log(
            LogSource::Server,
            "IPC 统一控制中心已启动 (三通道架构已就绪)。",
        );
        app.api_server
            .update_snapshots(app.build_api_status_json(), app.build_api_devices_json());
        app
    }

    pub fn new_with_ctx(ctx: &egui::Context) -> Self {
        let mut app = Self::new();
        let wake_ctx = ctx.clone();
        app.waker.set_callback(move || wake_ctx.request_repaint());
        app.config_client.set_waker(app.waker.clone());
        app.server.set_waker(app.waker.clone());
        app.theme.apply(ctx);
        if app.theme.is_chibi() {
            app.chibi_assets.ensure_loaded(ctx);
        }
        app.theme_applied = true;
        app
    }

    /// 同步并持久化当前所有配置到磁盘备份文件
    pub fn save_current_config(&mut self) {
        self.config_client.sync_to_config(&mut self.config);
        self.server.sync_to_config(&mut self.config);
        self.config.theme = self.theme.as_key().to_string();

        if !self.persist_config {
            return;
        }

        match self.config.save() {
            Ok(path) => {
                self.add_log(
                    LogSource::Success,
                    format!("配置已保存至: {}", path.display()),
                );
            }
            Err(err) => {
                self.add_log(LogSource::Error, format!("配置保存失败: {}", err));
            }
        }
    }

    fn add_log(&mut self, source: LogSource, message: impl Into<String>) {
        if self.logs.len() >= 500 {
            self.logs.pop_front();
        }
        self.logs.push_back(LogEntry::new(source, message));
    }

    fn add_heartbeat_log(&mut self, source: LogSource, message: impl Into<String>) {
        if self.logs.len() >= 500 {
            self.logs.pop_front();
        }
        self.logs
            .push_back(LogEntry::new_heartbeat(source, message));
    }

    fn build_api_status_json(&self) -> Value {
        let client_status = match self.config_client.status() {
            ConnectionStatus::Connected => "connected",
            ConnectionStatus::Connecting => "connecting",
            ConnectionStatus::Disconnected => "disconnected",
        };
        let layout = match self.texture_cache.layout {
            MonitorLayout::Single => "single",
            MonitorLayout::Grid2x2 => "grid_2x2",
            MonitorLayout::Grid3x3 => "grid_3x3",
        };
        let display_mode = match self.texture_cache.display_mode {
            DisplayMode::LiveVideo => "video",
            DisplayMode::Picture => "jpg",
            DisplayMode::Rtmp => "rtmp",
        };
        let send_mode = match self.server.send_mode {
            SendMode::Broadcast => "broadcast",
            SendMode::Unicast => "unicast",
        };
        let focused_ip = self
            .server
            .focused_device()
            .map(|d| d.addr.ip().to_string());
        let clients = self.server.connected_clients();
        let rec_target = self
            .server
            .video_recording_target()
            .map(|(_, addr, path)| {
                json!({
                    "addr": addr.to_string(),
                    "ip": addr.ip().to_string(),
                    "path": path.display().to_string(),
                })
            });

        json!({
            "ok": true,
            "api": {
                "running": self.api_server.is_running(),
                "port": self.api_server.port(),
                "base_url": self.api_server.base_url(),
            },
            "server": {
                "running": self.server.is_running(),
                "listen_port": self.server.listen_port.trim().parse::<u16>().unwrap_or(0),
                "online_count": clients.len(),
                "send_mode": send_mode,
                "focused_ip": focused_ip,
                "auto_heartbeat": self.server.auto_heartbeat,
                "heartbeat_interval_secs": self.server.heartbeat_interval_secs,
                "heartbeat_sent_count": self.server.heartbeat_sent_count,
                "heartbeat_recv_count": self.server.heartbeat_recv_count,
                "last_heartbeat_rtt_ms": self.server.last_heartbeat_rtt_ms,
                "save_jpg": self.server.is_saving_pictures(),
                "video_recording": rec_target.is_some(),
                "video_recording_target": rec_target,
                "rtmp_auto_pull": self.server.rtmp_auto_pull,
                "active_rtmp_count": self.server.active_rtmp_count(),
                "last_reported_version": self.server.last_reported_version,
                "last_ota_status": self.server.last_ota_status,
            },
            "view": {
                "layout": layout,
                "display_mode": display_mode,
                "grid_page": self.texture_cache.grid_page,
                "theme": self.theme.as_key(),
            },
            "client": {
                "status": client_status,
                "target_ip": self.config_client.target_ip,
                "target_port": self.config_client.target_port,
            },
            "logs_count": self.logs.len(),
        })
    }

    fn build_api_devices_json(&self) -> Value {
        let online = self.server.online_devices();
        let video_peers = self.server.video_peers();
        let focused_ip = self
            .server
            .focused_device()
            .map(|d| d.addr.ip().to_string());

        let devices: Vec<Value> = online
            .iter()
            .map(|d| {
                let ip = d.addr.ip();
                let ip_str = ip.to_string();
                let hb = d.heartbeat_info.as_ref().map(|h| {
                    json!({
                        "src_sn": h.src_sn,
                        "mcu_adc_mv": h.mcu_adc_value,
                        "mcu_lock_state": if h.mcu_lock_state == 0x31 { "locked" } else { "unlocked" },
                        "gprs_signal_csq": h.mcu_gprs_signal,
                        "gprs_state": h.mcu_gprs_state,
                        "tf_status": if h.tf_status == 0 { "ok" } else { "fault" },
                        "tf_total_kb": h.tf_size_total_kb,
                        "tf_free_kb": h.tf_size_free_kb,
                        "remain_file": h.remain_file,
                        "local_record_status": h.local_record_status,
                        "gb28181_status": h.gb28181_status,
                        "ai_status": h.ai_status,
                        "alarm_status": h.alarm_status,
                        "camera_status": if h.camera_status == 0 { "ok" } else { "fault" },
                        "summary": h.format_summary(),
                    })
                });
                let video = video_peers
                    .iter()
                    .find(|v| v.addr.ip() == ip)
                    .map(|v| {
                        json!({
                            "conn_id": v.conn_id,
                            "addr": v.addr.to_string(),
                            "bitrate_kbps": (v.bitrate_kbps * 10.0).round() / 10.0,
                            "codec": format!("{:?}", v.codec),
                            "is_selected": v.is_selected,
                            "is_recording": v.is_recording,
                        })
                    });
                let rtmp = self.server.rtmp_info_for_ip(ip).map(|r| {
                    json!({
                        "pull_url": r.pull_url,
                        "is_pulling": r.is_pulling,
                        "connected": r.connected,
                        "last_error": r.last_error,
                        "frame_seq": r.frame_seq,
                    })
                });

                json!({
                    "id": d.id,
                    "addr": d.addr.to_string(),
                    "ip": ip_str,
                    "is_focused": focused_ip.as_deref() == Some(ip_str.as_str()),
                    "connected_secs": d.connected_secs,
                    "last_rtt_ms": d.last_rtt_ms,
                    "last_heartbeat_ago_secs": d.last_heartbeat_ago_secs,
                    "file_channel_online": d.file_channel_online,
                    "video_channel_online": d.video_channel_online,
                    "firmware_version": d.firmware_version,
                    "last_ota_status": d.last_ota_status,
                    "heartbeat_info": hb,
                    "video_peer": video,
                    "rtmp": rtmp,
                })
            })
            .collect();

        json!({
            "ok": true,
            "count": devices.len(),
            "focused_ip": focused_ip,
            "devices": devices,
        })
    }

    fn resolve_api_picture(
        &self,
        ip_param: Option<&str>,
    ) -> Result<&crate::server::ReceivedPicture, ApiHttpResponse> {
        if let Some(ip_str) = ip_param {
            let ip: IpAddr = ip_str
                .trim()
                .parse()
                .map_err(|_| ApiHttpResponse::error_json(400, format!("无效的 IP 地址: {}", ip_str)))?;
            self.server
                .latest_pictures_by_ip
                .get(&ip)
                .ok_or_else(|| {
                    ApiHttpResponse::error_json(404, format!("设备 {} 暂无抓拍图片", ip))
                })
        } else {
            if let Some(focused) = self.server.focused_device() {
                if let Some(pic) = self.server.latest_pictures_by_ip.get(&focused.addr.ip()) {
                    return Ok(pic);
                }
            }
            self.server
                .latest_picture
                .as_ref()
                .ok_or_else(|| ApiHttpResponse::error_json(404, "暂无任何抓拍图片"))
        }
    }

    /// 处理单条本地 HTTP API 请求（`pub(crate)` 方便单元测试直接验证）
    pub(crate) fn handle_api_request(&mut self, req: &ApiHttpRequest) -> ApiHttpResponse {
        let method = req.method.as_str();
        let path = req.path.as_str();

        match path {
            "/api/status" => {
                if method != "GET" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 方法");
                }
                ApiHttpResponse::ok_json(self.build_api_status_json())
            }
            "/api/devices" => {
                if method != "GET" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 方法");
                }
                ApiHttpResponse::ok_json(self.build_api_devices_json())
            }
            "/api/logs" => {
                if method != "GET" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 方法");
                }
                let tail = req.query_usize("tail").unwrap_or(100).clamp(1, 500);
                let ip_filter = req.query_str("ip").map(|s| s.trim());
                let errors_only = req.query_bool("errors_only");
                let hide_hb = req.query_bool("hide_heartbeat");
                let search = req
                    .query_str("search")
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty());

                let matched: Vec<&LogEntry> = self
                    .logs
                    .iter()
                    .filter(|e| {
                        if hide_hb && e.is_heartbeat {
                            return false;
                        }
                        if errors_only && e.source != LogSource::Error {
                            return false;
                        }
                        if let Some(ip) = ip_filter {
                            if !e.message.contains(ip) {
                                return false;
                            }
                        }
                        if let Some(ref q) = search {
                            if !e.message.to_lowercase().contains(q) {
                                return false;
                            }
                        }
                        true
                    })
                    .collect();
                let start = matched.len().saturating_sub(tail);
                let rows: Vec<Value> = matched[start..]
                    .iter()
                    .map(|e| {
                        let source = match e.source {
                            LogSource::Client => "client",
                            LogSource::Server => "server",
                            LogSource::Success => "success",
                            LogSource::Error => "error",
                        };
                        json!({
                            "timestamp": e.timestamp,
                            "source": source,
                            "is_heartbeat": e.is_heartbeat,
                            "message": e.message,
                        })
                    })
                    .collect();
                ApiHttpResponse::ok_json(json!({
                    "ok": true,
                    "total": self.logs.len(),
                    "matched": matched.len(),
                    "returned": rows.len(),
                    "logs": rows,
                }))
            }
            "/api/logs/clear" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                self.logs.clear();
                ApiHttpResponse::ok_json(json!({ "ok": true }))
            }
            "/api/captures/latest" => {
                if method != "GET" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 方法");
                }
                match self.resolve_api_picture(req.query_str("ip")) {
                    Ok(pic) => ApiHttpResponse::ok_json(json!({
                        "ok": true,
                        "from_ip": pic.from_addr.ip().to_string(),
                        "from_addr": pic.from_addr.to_string(),
                        "filename": pic.filename,
                        "result_raw": pic.result,
                        "plate_text": pic.decoded_plate.text,
                        "plate_summary": pic.decoded_plate.display_summary(),
                        "container_text": pic.decoded_plate.container_text,
                        "axis": pic.axis,
                        "file_size": pic.file_size,
                        "saved_to_disk": pic.saved_to_disk,
                        "saved_path": pic.saved_path.display().to_string(),
                    })),
                    Err(resp) => resp,
                }
            }
            "/api/captures/image" => {
                if method != "GET" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 方法");
                }
                match self.resolve_api_picture(req.query_str("ip")) {
                    Ok(pic) => {
                        ApiHttpResponse::binary(200, "image/jpeg", pic.raw_jpeg.clone())
                    }
                    Err(resp) => resp,
                }
            }
            "/api/video/snapshot" => {
                if method != "GET" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 方法");
                }
                let source = req
                    .query_str("source")
                    .unwrap_or("auto")
                    .trim()
                    .to_ascii_lowercase();
                let use_rtmp = match source.as_str() {
                    "rtmp" => true,
                    "video" => false,
                    "auto" | "" => self.texture_cache.display_mode == DisplayMode::Rtmp,
                    other => {
                        return ApiHttpResponse::error_json(
                            400,
                            format!("无效的 source 参数: {}（可选 auto | video | rtmp）", other),
                        );
                    }
                };
                let target_ip: Option<IpAddr> = match req.query_str("ip") {
                    Some(ip_s) => match ip_s.trim().parse::<IpAddr>() {
                        Ok(ip) => Some(ip),
                        Err(_) => {
                            return ApiHttpResponse::error_json(
                                400,
                                format!("无效的 IP 地址: {}", ip_s),
                            );
                        }
                    },
                    None => self.server.focused_device().map(|d| d.addr.ip()),
                };

                let frame_opt = if use_rtmp {
                    target_ip
                        .and_then(|ip| self.server.latest_rtmp_frame_for_ip(ip, 0).map(|(_, f)| f))
                        .or_else(|| {
                            if req.query_str("ip").is_none() {
                                self.server.latest_rtmp_frame.clone()
                            } else {
                                None
                            }
                        })
                } else {
                    let peer_id = target_ip.and_then(|ip| {
                        self.server
                            .video_peers()
                            .into_iter()
                            .find(|p| p.addr.ip() == ip)
                            .map(|p| p.conn_id)
                    });
                    peer_id
                        .and_then(|id| {
                            self.server
                                .latest_video_frame_for_peer(id, 0)
                                .map(|(_, f)| f)
                        })
                        .or_else(|| {
                            if req.query_str("ip").is_none() {
                                self.server.latest_video_frame.clone()
                            } else {
                                None
                            }
                        })
                };

                match frame_opt {
                    Some(frame) => match encode_rgba_to_png(&frame) {
                        Ok(png) => ApiHttpResponse::binary(200, "image/png", png),
                        Err(e) => ApiHttpResponse::error_json(500, e),
                    },
                    None => ApiHttpResponse::error_json(
                        404,
                        if use_rtmp {
                            "暂无可截取的 RTMP 实时画面帧"
                        } else {
                            "暂无可截取的视频流实时画面帧"
                        },
                    ),
                }
            }
            "/api/server/start" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                if let Some(port_val) = body.get("port") {
                    let port_num = port_val
                        .as_u64()
                        .or_else(|| port_val.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
                    match port_num {
                        Some(p) if p >= 1 && p <= 65533 => {
                            self.server.listen_port = p.to_string();
                        }
                        _ => {
                            return ApiHttpResponse::error_json(
                                400,
                                "port 必须为 1..=65533 的整数",
                            );
                        }
                    }
                }
                self.server.start();
                ApiHttpResponse::ok_json(json!({
                    "ok": true,
                    "running": self.server.is_running(),
                    "listen_port": self.server.listen_port,
                }))
            }
            "/api/server/stop" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                self.server.stop();
                ApiHttpResponse::ok_json(json!({
                    "ok": true,
                    "running": false,
                }))
            }
            "/api/server/focus" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                if let Some(layout_str) = body.get("layout").and_then(|v| v.as_str()) {
                    let layout = match layout_str.trim().to_ascii_lowercase().as_str() {
                        "single" => MonitorLayout::Single,
                        "grid_2x2" | "2x2" | "4" => MonitorLayout::Grid2x2,
                        "grid_3x3" | "3x3" | "9" => MonitorLayout::Grid3x3,
                        other => {
                            return ApiHttpResponse::error_json(
                                400,
                                format!("无效的 layout: {}（可选 single | grid_2x2 | grid_3x3）", other),
                            );
                        }
                    };
                    self.texture_cache.layout = layout;
                }
                if let Some(mode_str) = body.get("display_mode").and_then(|v| v.as_str()) {
                    let mode = match mode_str.trim().to_ascii_lowercase().as_str() {
                        "video" | "live" | "livevideo" => DisplayMode::LiveVideo,
                        "jpg" | "picture" | "image" => DisplayMode::Picture,
                        "rtmp" => DisplayMode::Rtmp,
                        other => {
                            return ApiHttpResponse::error_json(
                                400,
                                format!("无效的 display_mode: {}（可选 video | jpg | rtmp）", other),
                            );
                        }
                    };
                    self.texture_cache.display_mode = mode;
                }
                if let Some(ip_str) = body.get("ip").and_then(|v| v.as_str()) {
                    let ip_trimmed = ip_str.trim();
                    if !ip_trimmed.is_empty() {
                        let ip: IpAddr = match ip_trimmed.parse() {
                            Ok(ip) => ip,
                            Err(_) => {
                                return ApiHttpResponse::error_json(
                                    400,
                                    format!("无效的 IP 地址: {}", ip_trimmed),
                                );
                            }
                        };
                        self.server.focus_device_by_ip(ip);
                    }
                }
                ApiHttpResponse::ok_json(self.build_api_status_json())
            }
            "/api/server/mode" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                if let Some(mode_str) = body.get("send_mode").and_then(|v| v.as_str()) {
                    match mode_str.trim().to_ascii_lowercase().as_str() {
                        "broadcast" => self.server.send_mode = SendMode::Broadcast,
                        "unicast" => self.server.send_mode = SendMode::Unicast,
                        other => {
                            return ApiHttpResponse::error_json(
                                400,
                                format!("无效的 send_mode: {}（可选 broadcast | unicast）", other),
                            );
                        }
                    }
                }
                if let Some(v) = body.get("auto_heartbeat").and_then(|v| v.as_bool()) {
                    self.server.auto_heartbeat = v;
                }
                if let Some(sec) = body.get("heartbeat_interval_secs").and_then(|v| v.as_u64()) {
                    self.server.heartbeat_interval_secs = sec.max(1);
                }
                if let Some(save_jpg) = body.get("save_jpg").and_then(|v| v.as_bool()) {
                    self.server.set_save_pictures(save_jpg);
                }
                if let Some(auto_pull) = body.get("rtmp_auto_pull").and_then(|v| v.as_bool()) {
                    self.server.rtmp_auto_pull = auto_pull;
                }
                self.save_current_config();
                ApiHttpResponse::ok_json(self.build_api_status_json())
            }
            "/api/server/command" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                let action = match body.get("action").and_then(|v| v.as_str()) {
                    Some(a) if !a.trim().is_empty() => a.trim().to_ascii_lowercase(),
                    _ => {
                        return ApiHttpResponse::error_json(400, "缺少必填字段 action");
                    }
                };
                let param = body
                    .get("param")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                // 若指定了 target_ip，则临时切为单播执行后再恢复原模式，不污染 UI 状态
                let saved_target = if let Some(ip_s) =
                    body.get("target_ip").and_then(|v| v.as_str()).map(|s| s.trim())
                {
                    if ip_s.is_empty() {
                        None
                    } else {
                        let ip: IpAddr = match ip_s.parse() {
                            Ok(ip) => ip,
                            Err(_) => {
                                return ApiHttpResponse::error_json(
                                    400,
                                    format!("无效的 target_ip: {}", ip_s),
                                );
                            }
                        };
                        let addr: Option<SocketAddr> = self
                            .server
                            .connected_clients()
                            .into_iter()
                            .find(|a| a.ip() == ip);
                        let Some(found) = addr else {
                            return ApiHttpResponse::error_json(
                                404,
                                format!("目标设备 {} 当前不在线", ip),
                            );
                        };
                        let prev = (self.server.send_mode, self.server.selected_client);
                        self.server.send_mode = SendMode::Unicast;
                        self.server.selected_client = Some(found);
                        Some(prev)
                    }
                } else {
                    None
                };

                let mut extra = serde_json::Map::new();
                let mut err_resp: Option<ApiHttpResponse> = None;

                match action.as_str() {
                    "heartbeat" => self.server.send_heartbeat(),
                    "start_video" => self.server.cmd_start_send_video(),
                    "stop_video" => self.server.cmd_stop_send_video(),
                    "toggle_record" => match self.server.toggle_video_record() {
                        Ok(Some(path)) => {
                            extra.insert("recording".to_string(), Value::Bool(true));
                            extra.insert(
                                "record_path".to_string(),
                                Value::String(path.display().to_string()),
                            );
                        }
                        Ok(None) => {
                            extra.insert("recording".to_string(), Value::Bool(false));
                        }
                        Err(e) => {
                            err_resp = Some(ApiHttpResponse::error_json(400, e));
                        }
                    },
                    "set_forced_codec" => {
                        let val = param.as_deref().unwrap_or("auto").trim().to_ascii_lowercase();
                        match val.as_str() {
                            "auto" | "" => self.server.set_video_forced_codec(None),
                            "h264" | "264" => {
                                self.server.set_video_forced_codec(Some(VideoCodec::H264))
                            }
                            "h265" | "265" | "hevc" => {
                                self.server.set_video_forced_codec(Some(VideoCodec::H265))
                            }
                            other => {
                                err_resp = Some(ApiHttpResponse::error_json(
                                    400,
                                    format!("无效的编码参数: {}（可选 auto | h264 | h265）", other),
                                ));
                            }
                        }
                    }
                    "start_rtmp" => {
                        if let Some(p) = param {
                            self.server.rtmp_url = p;
                        }
                        self.server.cmd_start_rtmp();
                    }
                    "stop_rtmp" => self.server.cmd_stop_rtmp(),
                    "start_gb" => {
                        if let Some(p) = param {
                            self.server.gb28181_cfg = p;
                        }
                        self.server.cmd_start_gb();
                    }
                    "stop_gb" => self.server.cmd_stop_gb(),
                    "ftp_capture_pic" => {
                        if let Some(p) = param {
                            self.server.ftp_pic_cfg = p;
                        }
                        self.server.cmd_capture_picture();
                    }
                    "ftp_capture_video" => {
                        if let Some(p) = param {
                            self.server.ftp_video_cfg = p;
                        }
                        self.server.cmd_capture_video();
                    }
                    "http_capture_pic" => {
                        if let Some(p) = param {
                            self.server.http_upload_url = p;
                        }
                        self.server.cmd_http_capture_jpg();
                    }
                    "http_capture_video" => {
                        if let Some(p) = param {
                            self.server.http_upload_url = p;
                        }
                        self.server.cmd_http_capture_video();
                    }
                    "start_tf_record" => self.server.cmd_start_record(),
                    "stop_tf_record" => self.server.cmd_stop_record(),
                    "start_ai" => self.server.cmd_start_ai(),
                    "stop_ai" => self.server.cmd_stop_ai(),
                    "query_version" => self.server.cmd_query_version(),
                    "ftp_ota" => {
                        if let Some(p) = param {
                            self.server.ftp_ota_cfg = p;
                        }
                        self.server.cmd_ftp_ota();
                    }
                    "http_ota" => {
                        if let Some(p) = param {
                            self.server.http_ota_cfg = p;
                        }
                        self.server.cmd_http_ota();
                    }
                    other => {
                        err_resp = Some(ApiHttpResponse::error_json(
                            400,
                            format!(
                                "未知 action: {}（支持: heartbeat | start_video | stop_video | toggle_record | set_forced_codec | start_rtmp | stop_rtmp | start_gb | stop_gb | ftp_capture_pic | ftp_capture_video | http_capture_pic | http_capture_video | start_tf_record | stop_tf_record | start_ai | stop_ai | query_version | ftp_ota | http_ota）",
                                other
                            ),
                        ));
                    }
                }

                if let Some((prev_mode, prev_sel)) = saved_target {
                    self.server.send_mode = prev_mode;
                    self.server.selected_client = prev_sel;
                }

                if let Some(resp) = err_resp {
                    return resp;
                }
                let mut obj = serde_json::Map::new();
                obj.insert("ok".to_string(), Value::Bool(true));
                obj.insert("action".to_string(), Value::String(action));
                obj.extend(extra);
                ApiHttpResponse::ok_json(Value::Object(obj))
            }
            "/api/config" => {
                if method == "GET" {
                    self.config_client.sync_to_config(&mut self.config);
                    self.server.sync_to_config(&mut self.config);
                    self.config.theme = self.theme.as_key().to_string();
                    return ApiHttpResponse::ok_json(json!({
                        "ok": true,
                        "config": self.config,
                    }));
                }
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 GET 或 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                if let Some(v) = body.get("listen_port").and_then(|v| v.as_str()) {
                    self.server.listen_port = v.to_string();
                }
                if let Some(v) = body.get("rtmp_url").and_then(|v| v.as_str()) {
                    self.server.rtmp_url = v.to_string();
                }
                if let Some(v) = body.get("gb28181_cfg").and_then(|v| v.as_str()) {
                    self.server.gb28181_cfg = v.to_string();
                }
                if let Some(v) = body.get("ftp_pic_cfg").and_then(|v| v.as_str()) {
                    self.server.ftp_pic_cfg = v.to_string();
                }
                if let Some(v) = body.get("ftp_video_cfg").and_then(|v| v.as_str()) {
                    self.server.ftp_video_cfg = v.to_string();
                }
                if let Some(v) = body.get("http_upload_url").and_then(|v| v.as_str()) {
                    self.server.http_upload_url = v.to_string();
                }
                if let Some(v) = body.get("ftp_ota_cfg").and_then(|v| v.as_str()) {
                    self.server.ftp_ota_cfg = v.to_string();
                }
                if let Some(v) = body.get("http_ota_cfg").and_then(|v| v.as_str()) {
                    self.server.http_ota_cfg = v.to_string();
                }
                if let Some(v) = body.get("target_ip").and_then(|v| v.as_str()) {
                    self.config_client.target_ip = v.to_string();
                }
                if let Some(v) = body.get("target_port").and_then(|v| v.as_str()) {
                    self.config_client.target_port = v.to_string();
                }
                if let Some(v) = body.get("local_ip_cfg").and_then(|v| v.as_str()) {
                    self.config_client.local_ip_cfg = v.to_string();
                }
                if let Some(v) = body.get("local_gw_cfg").and_then(|v| v.as_str()) {
                    self.config_client.local_gw_cfg = v.to_string();
                }
                if let Some(v) = body.get("server_host_cfg").and_then(|v| v.as_str()) {
                    self.config_client.server_host_cfg = v.to_string();
                }
                if let Some(v) = body.get("server_port_cfg").and_then(|v| v.as_str()) {
                    self.config_client.server_port_cfg = v.to_string();
                }
                if let Some(v) = body.get("auto_heartbeat").and_then(|v| v.as_bool()) {
                    self.server.auto_heartbeat = v;
                }
                if let Some(v) = body.get("heartbeat_interval_secs").and_then(|v| v.as_u64()) {
                    self.server.heartbeat_interval_secs = v.max(1);
                }
                self.save_current_config();
                ApiHttpResponse::ok_json(json!({
                    "ok": true,
                    "config": self.config,
                }))
            }
            "/api/client/connect" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                let mut target_changed = false;
                if let Some(ip) = body.get("ip").and_then(|v| v.as_str()) {
                    let ip_t = ip.trim();
                    if !ip_t.is_empty() && ip_t != self.config_client.target_ip.trim() {
                        self.config_client.target_ip = ip_t.to_string();
                        target_changed = true;
                    }
                }
                if let Some(port_val) = body.get("port") {
                    let port_opt = port_val
                        .as_u64()
                        .or_else(|| port_val.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
                    if let Some(p) = port_opt {
                        if (1..=65535).contains(&p) {
                            let ps = p.to_string();
                            if ps != self.config_client.target_port.trim() {
                                self.config_client.target_port = ps;
                                target_changed = true;
                            }
                        } else {
                            return ApiHttpResponse::error_json(400, "port 必须为 1..=65535");
                        }
                    }
                }
                if target_changed && self.config_client.status() != ConnectionStatus::Disconnected {
                    self.config_client.disconnect();
                }
                self.config_client.connect();
                ApiHttpResponse::ok_json(json!({
                    "ok": true,
                    "target_ip": self.config_client.target_ip,
                    "target_port": self.config_client.target_port,
                    "status": match self.config_client.status() {
                        ConnectionStatus::Connected => "connected",
                        ConnectionStatus::Connecting => "connecting",
                        ConnectionStatus::Disconnected => "disconnected",
                    },
                }))
            }
            "/api/client/disconnect" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                self.config_client.disconnect();
                ApiHttpResponse::ok_json(json!({
                    "ok": true,
                    "status": "disconnected",
                }))
            }
            "/api/client/command" => {
                if method != "POST" {
                    return ApiHttpResponse::error_json(405, "仅支持 POST 方法");
                }
                let body = match req.json_body() {
                    Ok(b) => b,
                    Err(e) => return ApiHttpResponse::error_json(400, e),
                };
                if self.config_client.status() != ConnectionStatus::Connected {
                    return ApiHttpResponse::error_json(
                        400,
                        "链路一配置客户端未连接，请先调用 POST /api/client/connect",
                    );
                }
                let action = match body.get("action").and_then(|v| v.as_str()) {
                    Some(a) if !a.trim().is_empty() => a.trim().to_ascii_lowercase(),
                    _ => return ApiHttpResponse::error_json(400, "缺少必填字段 action"),
                };
                match action.as_str() {
                    "set_ip" => {
                        if let Some(v) = body.get("local_ip").and_then(|v| v.as_str()) {
                            self.config_client.local_ip_cfg = v.to_string();
                        }
                        if let Some(v) = body.get("gateway").and_then(|v| v.as_str()) {
                            self.config_client.local_gw_cfg = v.to_string();
                        }
                        self.config_client.cmd_set_ip();
                    }
                    "set_axis" => {
                        let axis = body.get("axis").and_then(|v| v.as_u64()).unwrap_or(0);
                        if !(1..=9).contains(&axis) {
                            return ApiHttpResponse::error_json(400, "axis 必须为 1..=9");
                        }
                        self.config_client.cmd_set_axis(axis as u8);
                    }
                    "set_sock" => {
                        if let Some(v) = body.get("host").and_then(|v| v.as_str()) {
                            self.config_client.server_host_cfg = v.to_string();
                        }
                        if let Some(port_val) = body.get("port") {
                            if let Some(p) = port_val.as_u64() {
                                self.config_client.server_port_cfg = p.to_string();
                            } else if let Some(s) = port_val.as_str() {
                                self.config_client.server_port_cfg = s.to_string();
                            }
                        }
                        self.config_client.cmd_set_sock();
                    }
                    "reboot" => self.config_client.cmd_reboot(),
                    other => {
                        return ApiHttpResponse::error_json(
                            400,
                            format!("未知链路一 action: {}（支持 set_ip | set_axis | set_sock | reboot）", other),
                        );
                    }
                }
                ApiHttpResponse::ok_json(json!({ "ok": true, "action": action }))
            }
            _ => ApiHttpResponse::error_json(404, format!("未找到接口: {}", path)),
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // 程序退出时自动将当前界面填写的最新配置持久化回写到文件，并彻底停止所有服务与子进程
        if self.persist_config {
            self.config_client.sync_to_config(&mut self.config);
            self.server.sync_to_config(&mut self.config);
            self.config.theme = self.theme.as_key().to_string();
            let _ = self.config.save();
        }
        self.api_server.stop();
        self.server.stop();
        self.config_client.disconnect();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.theme_applied {
            let wake_ctx = ctx.clone();
            self.waker.set_callback(move || wake_ctx.request_repaint());
            self.config_client.set_waker(self.waker.clone());
            self.server.set_waker(self.waker.clone());
            self.theme.apply(ctx);
            self.theme_applied = true;
        }
        let is_minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        self.waker.set_minimized(is_minimized);
        if self.theme.is_chibi() {
            self.chibi_assets.ensure_loaded(ctx);
        }
        let palette = self.theme.palette();

        // ── 轮询链路一客户端事件 ──
        let client_events = self.config_client.poll();
        for evt in client_events {
            match evt {
                ClientEvent::Connected(addr) => {
                    self.add_log(
                        LogSource::Success,
                        format!("已成功连接至设备配置服务: {}", addr),
                    );
                    self.save_current_config();
                }
                ClientEvent::ConnectFailed(err) => {
                    self.add_log(LogSource::Error, format!("连接配置服务失败: {}", err));
                }
                ClientEvent::Disconnected(msg) => {
                    self.add_log(LogSource::Client, format!("配置连接断开: {}", msg));
                }
                ClientEvent::Sent(desc) => {
                    self.add_log(LogSource::Client, format!("已发送指令 -> {}", desc));
                }
                ClientEvent::PacketReceived(pkt) => {
                    self.add_log(
                        LogSource::Client,
                        format!(
                            "收到配置服务应答 [0x{:02X}]: {}",
                            pkt.cmd_type, pkt.data_str
                        ),
                    );
                }
                ClientEvent::Error(err) => {
                    self.add_log(LogSource::Error, format!("客户端异常: {}", err));
                }
            }
        }

        // ── 轮询链路二服务端事件 (三通道合一) ──
        let server_events = self.server.poll();
        for evt in server_events {
            match evt {
                ServerEvent::Started(port) => {
                    self.add_log(
                        LogSource::Success,
                        format!(
                            "业务服务三通道已启动: 控制({}) | 图片({}) | 视频({})",
                            port,
                            port + 1,
                            port + 2
                        ),
                    );
                    self.save_current_config();
                }
                ServerEvent::Stopped => {
                    self.add_log(LogSource::Server, "业务监听服务已全部停止");
                }
                ServerEvent::ClientConnected(addr) => {
                    self.add_log(
                        LogSource::Success,
                        format!("【设备控制连入】IPC 业务客户端已接入: {}", addr),
                    );
                }
                ServerEvent::ClientDisconnected(addr) => {
                    self.add_log(
                        LogSource::Server,
                        format!("【设备控制断开】IPC 业务客户端断开连接: {}", addr),
                    );
                }
                ServerEvent::Sent { target_desc, desc } => {
                    let msg = format!("业务指令 [{}] -> {}", desc, target_desc);
                    if desc.contains("心跳维持包") {
                        self.add_heartbeat_log(LogSource::Server, msg);
                    } else {
                        self.add_log(LogSource::Server, msg);
                    }
                }
                ServerEvent::HeartbeatAck { from, rtt_ms, info } => {
                    let summary = if let Some(inf) = info {
                        inf.format_summary()
                    } else {
                        "状态正常".to_string()
                    };
                    self.add_heartbeat_log(
                        LogSource::Server,
                        format!("【心跳应答】来自 {} ({} ms) | {}", from, rtt_ms, summary),
                    );
                }
                ServerEvent::PacketReceived { from, packet } => {
                    self.add_log(
                        LogSource::Server,
                        format!(
                            "收到来自 {} 的控制响应 [0x{:02X}]: {}",
                            from, packet.cmd_type, packet.data_str
                        ),
                    );
                }
                ServerEvent::PictureReceived(pic) => {
                    let plate_desc = pic.decoded_plate.display_summary();
                    let extra = if pic.decoded_plate.is_translated_from_indices {
                        format!(" (索引 [{}])", pic.result)
                    } else {
                        String::new()
                    };
                    let save_desc = if pic.saved_to_disk {
                        format!("保存至: {}", pic.saved_path.display())
                    } else {
                        "未存盘(仅预览)".to_string()
                    };
                    self.add_log(
                        LogSource::Success,
                        format!(
                            "【车牌识别抓拍】来自 {} | {} | 识别: 【{}】{} ({:.1} KB)",
                            pic.from_addr.ip(),
                            save_desc,
                            plate_desc,
                            extra,
                            pic.file_size as f64 / 1024.0
                        ),
                    );
                }
                ServerEvent::Error(err) => {
                    self.add_log(LogSource::Error, format!("服务端异常: {}", err));
                }
            }
        }

        // ── 处理本地 HTTP API 请求并周期性刷新缓存快照 ──
        let mut handled_api = false;
        while let Some(pending) = self.api_server.try_recv_request() {
            let resp = self.handle_api_request(&pending.req);
            let _ = pending.reply_tx.send(resp);
            handled_api = true;
        }
        if handled_api || self.last_api_snapshot_at.elapsed() >= Duration::from_secs(1) {
            self.api_server
                .update_snapshots(self.build_api_status_json(), self.build_api_devices_json());
            self.last_api_snapshot_at = Instant::now();
        }

        // 更新画面纹理缓存（仅上传已解码 RGBA，不占用 UI 线程解码）
        self.texture_cache.update(ctx, &self.server);

        // ── 顶栏：标题、快捷操作、主题切换与状态胶囊 ──
        let mut selected_theme: Option<UiTheme> = None;
        egui::TopBottomPanel::top("ipc_top_bar")
            .frame(
                egui::Frame::none()
                    .fill(palette.bg_panel)
                    .stroke(Stroke::new(1.0, palette.border))
                    .inner_margin(Margin::symmetric(12.0, 7.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.theme.is_chibi() {
                        if let Some(tex) = self.chibi_assets.mascot() {
                            ui.add(
                                egui::Image::new(tex)
                                    .fit_to_exact_size(egui::vec2(22.0, 22.0)),
                            );
                        }
                    }
                    ui.label(
                        egui::RichText::new("IPC 综合控制工作台")
                            .size(15.5)
                            .strong()
                            .color(palette.text_primary),
                    );

                    ui.separator();

                    if ui.button("备份配置").clicked() {
                        self.save_current_config();
                    }

                    let params_label = if self.server_panel_state.params_window_open {
                        "关闭参数"
                    } else {
                        "服务参数"
                    };
                    if ui
                        .button(params_label)
                        .on_hover_text("配置 RTMP / GB28181 / FTP / HTTP / OTA 地址与账密")
                        .clicked()
                    {
                        self.server_panel_state.params_window_open =
                            !self.server_panel_state.params_window_open;
                    }

                    let folder_icon = self
                        .theme
                        .is_chibi()
                        .then_some(&self.chibi_assets)
                        .and_then(|a| a.icon(ChibiIcon::Folder));
                    if ui
                        .add(theme::icon_button(&palette, folder_icon, "captures"))
                        .on_hover_text("打开本地 captures 抓拍与录像目录")
                        .clicked()
                    {
                        self.server.open_captures_dir();
                    }

                    ui.separator();

                    ui.label(
                        egui::RichText::new("主题:")
                            .size(11.5)
                            .color(palette.text_muted),
                    );
                    for t in UiTheme::all() {
                        if ui
                            .selectable_label(self.theme == t, t.display_name())
                            .clicked()
                            && self.theme != t
                        {
                            selected_theme = Some(t);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let api_dot = if self.api_server.is_running() {
                            "● "
                        } else {
                            "○ "
                        };
                        let api_hover = if self.api_server.is_running() {
                            format!(
                                "本地 HTTP API: {} (运行中)\n点击打开 API 手册与一键复制 curl 命令",
                                self.api_server.base_url()
                            )
                        } else {
                            format!(
                                "本地 HTTP API 启动失败: {}\n点击查看详情",
                                self.api_server.last_error().unwrap_or("未知错误")
                            )
                        };
                        let api_btn_text = egui::RichText::new(format!("{}API 手册", api_dot))
                            .size(11.5)
                            .strong()
                            .color(if self.api_docs_state.open {
                                palette.accent_text
                            } else if self.api_server.is_running() {
                                palette.accent
                            } else {
                                palette.danger
                            });
                        let api_btn = egui::Button::new(api_btn_text)
                            .fill(if self.api_docs_state.open {
                                palette.accent
                            } else {
                                palette.bg_card_subtle
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if self.api_server.is_running() {
                                    palette.accent
                                } else {
                                    palette.danger
                                },
                            ))
                            .rounding(egui::Rounding::same(5.0));
                        if ui.add(api_btn).on_hover_text(api_hover).clicked() {
                            self.api_docs_state.open = !self.api_docs_state.open;
                        }

                        let server_clients = self.server.connected_clients();
                        let (s_color, s_text) = if self.server.is_running() {
                            (
                                palette.success,
                                format!("业务服务: 监听中 ({} 台)", server_clients.len()),
                            )
                        } else {
                            (palette.text_muted, "业务服务: 未运行".to_string())
                        };
                        theme::status_pill(ui, &palette, s_color, &s_text);

                        let (c_color, c_text) = match self.config_client.status() {
                            ConnectionStatus::Connected => (palette.success, "配置链路: 已连接"),
                            ConnectionStatus::Connecting => (palette.warning, "配置链路: 连接中"),
                            ConnectionStatus::Disconnected => (palette.danger, "配置链路: 未连接"),
                        };
                        theme::status_pill(ui, &palette, c_color, c_text);
                    });
                });
            });

        if let Some(t) = selected_theme {
            self.theme = t;
            t.apply(ctx);
            self.save_current_config();
        }

        // 重新取一次当前配色（若刚刚切换了主题，同一帧立即生效）
        if self.theme.is_chibi() {
            self.chibi_assets.ensure_loaded(ctx);
        }
        let palette = self.theme.palette();
        let chibi = self.theme.is_chibi().then_some(&self.chibi_assets);

        // ── 底栏统一日志组件：固定在窗口底部，独立虚拟滚动 ──
        let log_frame = egui::Frame::none()
            .fill(palette.bg_panel)
            .stroke(Stroke::new(1.0, palette.border))
            .inner_margin(Margin::symmetric(10.0, 6.0));
        let focused_ip = self.server.focused_device().map(|d| d.addr.ip().to_string());
        if self.log_state.show_logs {
            egui::TopBottomPanel::bottom("ipc_log_panel_expanded")
                .frame(log_frame)
                .resizable(true)
                .default_height(145.0)
                .min_height(88.0)
                .max_height(420.0)
                .show(ctx, |ui| {
                    log_view::render(
                        ui,
                        &mut self.logs,
                        &mut self.log_state,
                        focused_ip.as_deref(),
                        &palette,
                    );
                });
        } else {
            egui::TopBottomPanel::bottom("ipc_log_panel_collapsed")
                .frame(log_frame)
                .resizable(false)
                .min_height(34.0)
                .show(ctx, |ui| {
                    log_view::render(
                        ui,
                        &mut self.logs,
                        &mut self.log_state,
                        focused_ip.as_deref(),
                        &palette,
                    );
                });
        }

        // ── 左栏：可拖拽调整宽度的配置客户端面板 ──
        egui::SidePanel::left("config_client_panel")
            .frame(
                egui::Frame::none()
                    .fill(palette.bg_app)
                    .stroke(Stroke::new(1.0, palette.border))
                    .inner_margin(Margin::symmetric(10.0, 10.0)),
            )
            .resizable(true)
            .default_width(335.0)
            .min_width(295.0)
            .max_width(450.0)
            .show(ctx, |ui| {
                if let Some(assets) = chibi {
                    assets.paint_wallpaper(
                        ui,
                        ui.max_rect(),
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 215),
                    );
                    assets.paint_peek_mascot(
                        ui,
                        ui.max_rect(),
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 240),
                    );
                }
                egui::ScrollArea::vertical()
                    .id_source("config_client_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        config_panel::render(
                            ui,
                            &mut self.config_client,
                            &self.server,
                            &mut self.config_panel_state,
                            &palette,
                            chibi,
                        );
                    });
            });

        // ── 中央主工作区：业务服务端三通道控制中心 ──
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(palette.bg_app)
                    .inner_margin(Margin::symmetric(12.0, 10.0)),
            )
            .show(ctx, |ui| {
                if let Some(assets) = chibi {
                    assets.paint_wallpaper(
                        ui,
                        ui.max_rect(),
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 220),
                    );
                    assets.paint_corner_mascot(
                        ui,
                        ui.max_rect(),
                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 245),
                    );
                }
                server_panel::render(
                    ui,
                    &mut self.server,
                    &mut self.texture_cache,
                    &mut self.server_panel_state,
                    &palette,
                    chibi,
                );
            });

        // ── 大图预览弹窗 & 服务参数配置弹窗 ──
        self.texture_cache
            .render_zoom_window(ctx, &self.server, &palette);
        if server_panel::render_params_window(
            ctx,
            &mut self.server,
            &mut self.server_panel_state,
            &palette,
        ) {
            self.save_current_config();
        }
        api_docs_modal::render_api_docs_window(
            ctx,
            &self.api_server,
            &mut self.api_docs_state,
            &palette,
        );

        // ── 纯事件驱动重绘：空闲态不定时唤醒；仅在二次确认倒计时或有在线设备时按需调度 ──
        if !is_minimized {
            let now = Instant::now();
            let mut next_wakeup: Option<Duration> = None;

            for deadline in [
                self.config_panel_state.confirm_reboot_until,
                self.server_panel_state.confirm_ftp_ota_until,
                self.server_panel_state.confirm_http_ota_until,
            ]
            .into_iter()
            .flatten()
            {
                let wait = deadline
                    .saturating_duration_since(now)
                    .saturating_add(Duration::from_millis(30));
                next_wakeup = Some(match next_wakeup {
                    Some(cur) => cur.min(wait),
                    None => wait,
                });
            }

            if self.server.is_running() && !self.server.connected_clients().is_empty() {
                let tick = Duration::from_secs(1);
                next_wakeup = Some(match next_wakeup {
                    Some(cur) => cur.min(tick),
                    None => tick,
                });
            }

            if let Some(delay) = next_wakeup {
                ctx.request_repaint_after(delay);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn make_req(method: &str, path: &str, query: &[(&str, &str)], body: &str) -> ApiHttpRequest {
        let mut q = HashMap::new();
        for (k, v) in query {
            q.insert((*k).to_string(), (*v).to_string());
        }
        ApiHttpRequest {
            method: method.to_string(),
            path: path.to_string(),
            query: q,
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn test_app_api_handlers_basic_flow() {
        let mut app = App::new_for_test();
        assert!(app.api_server.is_running());

        // 1. GET /api/status
        let resp = app.handle_api_request(&make_req("GET", "/api/status", &[], ""));
        assert_eq!(resp.status, 200);
        let status: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(status["ok"], true);
        assert_eq!(status["view"]["layout"], "single");
        assert_eq!(status["view"]["display_mode"], "video");

        // 2. GET /api/devices
        let resp = app.handle_api_request(&make_req("GET", "/api/devices", &[], ""));
        assert_eq!(resp.status, 200);
        let devs: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(devs["ok"], true);
        assert_eq!(devs["devices"].as_array().unwrap().len(), 0);

        // 3. POST /api/server/focus 切换布局与画面模式
        let resp = app.handle_api_request(&make_req(
            "POST",
            "/api/server/focus",
            &[],
            r#"{"layout":"grid_2x2","display_mode":"jpg"}"#,
        ));
        assert_eq!(resp.status, 200);
        let after: Value = serde_json::from_slice(
            &app.handle_api_request(&make_req("GET", "/api/status", &[], ""))
                .body,
        )
        .unwrap();
        assert_eq!(after["view"]["layout"], "grid_2x2");
        assert_eq!(after["view"]["display_mode"], "jpg");

        // 4. POST /api/server/mode 切换存图与单播
        let resp = app.handle_api_request(&make_req(
            "POST",
            "/api/server/mode",
            &[],
            r#"{"save_jpg":true,"send_mode":"unicast"}"#,
        ));
        assert_eq!(resp.status, 200);
        let after_mode: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(after_mode["server"]["save_jpg"], true);
        assert_eq!(after_mode["server"]["send_mode"], "unicast");

        // 5. POST /api/server/command 非法 action -> 400
        let resp = app.handle_api_request(&make_req(
            "POST",
            "/api/server/command",
            &[],
            r#"{"action":"invalid_action"}"#,
        ));
        assert_eq!(resp.status, 400);

        // 6. GET /api/not_found -> 404
        let resp = app.handle_api_request(&make_req("GET", "/api/not_found", &[], ""));
        assert_eq!(resp.status, 404);
    }
}
