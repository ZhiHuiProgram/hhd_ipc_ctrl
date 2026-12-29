//! 本地 HTTP/1.1 JSON API 服务（零新增依赖，供外部 AI Agent 与自动化测试脚本调用）
//!
//! 监听地址固定为 `127.0.0.1:<port>`（默认 8081，避开 `serialAI` 的 8080）。
//! - `GET /api/help` 与 `OPTIONS *` 直接在 HTTP 线程快速响应，即使 UI 窗口最小化仍可用。
//! - 其余请求通过 `mpsc` + `UiWaker` 投递给主 UI 线程执行；若窗口最小化暂停重绘，
//!   只读状态/设备接口自动回退最近缓存快照（带 `"ui_paused": true`），写入接口返回 `503`。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use serde_json::{json, Value};

use crate::server::DecodedFrame;
use crate::ui_waker::UiWaker;

/// HTTP 请求体上限（256 KB）
const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
/// HTTP 头部上限（32 KB）
const MAX_REQUEST_HEADER_BYTES: usize = 32 * 1024;
/// 等待 UI 主线程处理的超时时间
const UI_DISPATCH_TIMEOUT: Duration = Duration::from_millis(2500);

/// API 手册分类
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ApiDocCategory {
    #[default]
    All,
    Overview,
    ServerControl,
    ClientConfig,
    LogsAndMedia,
}

impl ApiDocCategory {
    pub fn all() -> [ApiDocCategory; 5] {
        [
            ApiDocCategory::All,
            ApiDocCategory::Overview,
            ApiDocCategory::ServerControl,
            ApiDocCategory::ClientConfig,
            ApiDocCategory::LogsAndMedia,
        ]
    }

    pub fn label(self) -> &'static str {
        match self {
            ApiDocCategory::All => "全部",
            ApiDocCategory::Overview => "总览与查询",
            ApiDocCategory::ServerControl => "服务端控制",
            ApiDocCategory::ClientConfig => "链路一配置",
            ApiDocCategory::LogsAndMedia => "日志与图像",
        }
    }
}

/// 单个 API 参数文档（同时用于 `/api/help` 与 UI 手册弹窗）
#[derive(Debug, Clone)]
pub struct ApiParamDoc {
    pub name: &'static str,
    pub param_type: &'static str,
    pub location: &'static str,
    pub required: bool,
    pub description: &'static str,
}

/// 单个 API 端点文档（单一事实来源）
#[derive(Debug, Clone)]
pub struct ApiEndpointDoc {
    pub name: &'static str,
    pub category: ApiDocCategory,
    pub method: &'static str,
    pub endpoint: &'static str,
    pub description: &'static str,
    pub params: Vec<ApiParamDoc>,
    pub example_body: Option<&'static str>,
    pub example_query: Option<&'static str>,
}

impl ApiEndpointDoc {
    /// 生成可直接复制执行的 `curl` 示例命令
    pub fn curl_example(&self, base_url: &str) -> String {
        let url = match self.example_query {
            Some(q) if !q.is_empty() => format!("{}{}?{}", base_url, self.endpoint, q),
            _ => format!("{}{}", base_url, self.endpoint),
        };
        if self.method == "POST" {
            if let Some(body) = self.example_body {
                format!(
                    "curl -X POST \"{}\" -H \"Content-Type: application/json\" -d '{}'",
                    url, body
                )
            } else {
                format!("curl -X POST \"{}\"", url)
            }
        } else {
            format!("curl -X GET \"{}\"", url)
        }
    }

    fn to_tool_json(&self) -> Value {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();

        for p in &self.params {
            properties.insert(
                p.name.to_string(),
                json!({
                    "type": p.param_type,
                    "in": p.location,
                    "description": p.description,
                }),
            );
            if p.required {
                required.push(Value::String(p.name.to_string()));
            }
        }

        json!({
            "name": self.name,
            "method": self.method,
            "endpoint": self.endpoint,
            "description": self.description,
            "parameters": {
                "type": "object",
                "properties": properties,
                "required": required,
            }
        })
    }
}

/// 全部 HTTP API 端点定义（单一事实来源）
pub fn api_endpoint_docs() -> Vec<ApiEndpointDoc> {
    vec![
        ApiEndpointDoc {
            name: "get_help",
            category: ApiDocCategory::Overview,
            method: "GET",
            endpoint: "/api/help",
            description: "获取自描述工具字典与数据说明（供 AI Agent 自动发现全部接口）",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "get_status",
            category: ApiDocCategory::Overview,
            method: "GET",
            endpoint: "/api/status",
            description: "查询三通道服务状态、链路一连接状态、当前布局/画面模式、焦点设备、心跳统计与存盘开关",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "list_devices",
            category: ApiDocCategory::Overview,
            method: "GET",
            endpoint: "/api/devices",
            description: "获取所有在线设备详情（控/图/视通道状态、RTT、心跳遥测、固件版本、视频码率、RTMP 状态）",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "get_config",
            category: ApiDocCategory::Overview,
            method: "GET",
            endpoint: "/api/config",
            description: "读取当前生效的完整配置参数（链路一地址、监听端口、RTMP/GB28181/FTP/HTTP/OTA 参数等）",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "update_config",
            category: ApiDocCategory::Overview,
            method: "POST",
            endpoint: "/api/config",
            description: "局部更新服务参数或链路一参数，并自动持久化至 ipc_ui_config.json",
            params: vec![
                ApiParamDoc { name: "listen_port", param_type: "string", location: "body", required: false, description: "业务服务基准端口（需重启服务生效）" },
                ApiParamDoc { name: "rtmp_url", param_type: "string", location: "body", required: false, description: "RTMP 推流参数串" },
                ApiParamDoc { name: "gb28181_cfg", param_type: "string", location: "body", required: false, description: "GB28181 参数串" },
                ApiParamDoc { name: "ftp_pic_cfg", param_type: "string", location: "body", required: false, description: "FTP 抓拍参数串" },
                ApiParamDoc { name: "ftp_video_cfg", param_type: "string", location: "body", required: false, description: "FTP 录像参数串" },
                ApiParamDoc { name: "http_upload_url", param_type: "string", location: "body", required: false, description: "HTTP 上传参数串" },
                ApiParamDoc { name: "ftp_ota_cfg", param_type: "string", location: "body", required: false, description: "FTP OTA 参数串" },
                ApiParamDoc { name: "http_ota_cfg", param_type: "string", location: "body", required: false, description: "HTTP OTA 参数串" },
                ApiParamDoc { name: "target_ip", param_type: "string", location: "body", required: false, description: "链路一目标设备 IP" },
                ApiParamDoc { name: "target_port", param_type: "string", location: "body", required: false, description: "链路一目标端口" },
                ApiParamDoc { name: "local_ip_cfg", param_type: "string", location: "body", required: false, description: "待下发的设备 IP" },
                ApiParamDoc { name: "local_gw_cfg", param_type: "string", location: "body", required: false, description: "待下发的设备网关" },
                ApiParamDoc { name: "server_host_cfg", param_type: "string", location: "body", required: false, description: "待下发的业务服务端 Host" },
                ApiParamDoc { name: "server_port_cfg", param_type: "string", location: "body", required: false, description: "待下发的业务服务端 Port" },
                ApiParamDoc { name: "auto_heartbeat", param_type: "boolean", location: "body", required: false, description: "是否自动广播心跳" },
                ApiParamDoc { name: "heartbeat_interval_secs", param_type: "integer", location: "body", required: false, description: "心跳间隔秒数 (>=1)" },
            ],
            example_body: Some(r#"{"auto_heartbeat":true,"heartbeat_interval_secs":10}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "server_start",
            category: ApiDocCategory::ServerControl,
            method: "POST",
            endpoint: "/api/server/start",
            description: "启动三通道业务服务端（控制 PORT / 图片 PORT+1 / 视频 PORT+2）",
            params: vec![
                ApiParamDoc { name: "port", param_type: "integer", location: "body", required: false, description: "可选基准端口（<=65533），不传则沿用当前配置" },
            ],
            example_body: Some(r#"{"port":8888}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "server_stop",
            category: ApiDocCategory::ServerControl,
            method: "POST",
            endpoint: "/api/server/stop",
            description: "停止全部三通道业务服务与 RTMP 拉流进程",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "server_focus",
            category: ApiDocCategory::ServerControl,
            method: "POST",
            endpoint: "/api/server/focus",
            description: "切换焦点设备 IP、宫格布局（single/grid_2x2/grid_3x3）与画面模式（video/jpg/rtmp）",
            params: vec![
                ApiParamDoc { name: "ip", param_type: "string", location: "body", required: false, description: "目标设备 IPv4/IPv6 地址" },
                ApiParamDoc { name: "layout", param_type: "string", location: "body", required: false, description: "布局: single | grid_2x2 | grid_3x3" },
                ApiParamDoc { name: "display_mode", param_type: "string", location: "body", required: false, description: "画面: video | jpg | rtmp" },
            ],
            example_body: Some(r#"{"ip":"192.168.30.214","layout":"single","display_mode":"video"}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "server_mode",
            category: ApiDocCategory::ServerControl,
            method: "POST",
            endpoint: "/api/server/mode",
            description: "调整指令分发模式、心跳策略、抓拍 JPG 自动存盘与 RTMP 自动拉流开关",
            params: vec![
                ApiParamDoc { name: "send_mode", param_type: "string", location: "body", required: false, description: "broadcast | unicast" },
                ApiParamDoc { name: "auto_heartbeat", param_type: "boolean", location: "body", required: false, description: "是否自动广播心跳" },
                ApiParamDoc { name: "heartbeat_interval_secs", param_type: "integer", location: "body", required: false, description: "心跳间隔秒数 (>=1)" },
                ApiParamDoc { name: "save_jpg", param_type: "boolean", location: "body", required: false, description: "通道 1 抓拍 JPG 是否自动存盘" },
                ApiParamDoc { name: "rtmp_auto_pull", param_type: "boolean", location: "body", required: false, description: "开启 RTMP 时是否自动本机拉流预览" },
            ],
            example_body: Some(r#"{"send_mode":"broadcast","save_jpg":false,"rtmp_auto_pull":true}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "server_command",
            category: ApiDocCategory::ServerControl,
            method: "POST",
            endpoint: "/api/server/command",
            description: "向设备下发业务控制指令（传 target_ip 可临时单播而不改变 UI 当前广播/单播设置）",
            params: vec![
                ApiParamDoc { name: "action", param_type: "string", location: "body", required: true, description: "heartbeat | start_video | stop_video | toggle_record | set_forced_codec | start_rtmp | stop_rtmp | start_gb | stop_gb | ftp_capture_pic | ftp_capture_video | http_capture_pic | http_capture_video | start_tf_record | stop_tf_record | start_ai | stop_ai | query_version | ftp_ota | http_ota" },
                ApiParamDoc { name: "target_ip", param_type: "string", location: "body", required: false, description: "可选：临时定向发送到指定设备 IP" },
                ApiParamDoc { name: "param", param_type: "string", location: "body", required: false, description: "可选：覆盖本次配置参数（set_forced_codec 时取 auto | h264 | h265）" },
            ],
            example_body: Some(r#"{"action":"query_version","target_ip":"192.168.30.214"}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "client_connect",
            category: ApiDocCategory::ClientConfig,
            method: "POST",
            endpoint: "/api/client/connect",
            description: "链路一连接目标设备 set_ip 配置服务（默认端口 9999）",
            params: vec![
                ApiParamDoc { name: "ip", param_type: "string", location: "body", required: false, description: "目标设备 IP" },
                ApiParamDoc { name: "port", param_type: "integer", location: "body", required: false, description: "目标配置服务端口" },
            ],
            example_body: Some(r#"{"ip":"192.168.30.214","port":9999}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "client_disconnect",
            category: ApiDocCategory::ClientConfig,
            method: "POST",
            endpoint: "/api/client/disconnect",
            description: "断开链路一配置连接",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "client_command",
            category: ApiDocCategory::ClientConfig,
            method: "POST",
            endpoint: "/api/client/command",
            description: "向链路一设备配置服务发送 set_ip / set_axis / set_sock / reboot 指令",
            params: vec![
                ApiParamDoc { name: "action", param_type: "string", location: "body", required: true, description: "set_ip | set_axis | set_sock | reboot" },
                ApiParamDoc { name: "local_ip", param_type: "string", location: "body", required: false, description: "set_ip: 设备新 IP" },
                ApiParamDoc { name: "gateway", param_type: "string", location: "body", required: false, description: "set_ip: 设备新网关" },
                ApiParamDoc { name: "axis", param_type: "integer", location: "body", required: false, description: "set_axis: 九宫格坐标 1..9" },
                ApiParamDoc { name: "host", param_type: "string", location: "body", required: false, description: "set_sock: 业务服务端 Host" },
                ApiParamDoc { name: "port", param_type: "integer", location: "body", required: false, description: "set_sock: 业务服务端 Port" },
            ],
            example_body: Some(r#"{"action":"set_sock","host":"192.168.30.171","port":8888}"#),
            example_query: None,
        },
        ApiEndpointDoc {
            name: "get_logs",
            category: ApiDocCategory::LogsAndMedia,
            method: "GET",
            endpoint: "/api/logs",
            description: "按条数、设备 IP、错误级别或关键字检索统一运行日志",
            params: vec![
                ApiParamDoc { name: "tail", param_type: "integer", location: "query", required: false, description: "返回末尾条数（默认 100，最大 500）" },
                ApiParamDoc { name: "ip", param_type: "string", location: "query", required: false, description: "仅筛选包含该 IP 的日志" },
                ApiParamDoc { name: "errors_only", param_type: "boolean", location: "query", required: false, description: "为 1/true 时仅返回 Error 日志" },
                ApiParamDoc { name: "hide_heartbeat", param_type: "boolean", location: "query", required: false, description: "为 1/true 时隐藏心跳日志" },
                ApiParamDoc { name: "search", param_type: "string", location: "query", required: false, description: "关键字模糊匹配（不区分大小写）" },
            ],
            example_body: None,
            example_query: Some("tail=50&hide_heartbeat=1"),
        },
        ApiEndpointDoc {
            name: "clear_logs",
            category: ApiDocCategory::LogsAndMedia,
            method: "POST",
            endpoint: "/api/logs/clear",
            description: "清空内存中的统一运行日志",
            params: vec![],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "get_latest_capture",
            category: ApiDocCategory::LogsAndMedia,
            method: "GET",
            endpoint: "/api/captures/latest",
            description: "获取最新抓拍图片的识别元数据（车牌、索引、尺寸、是否存盘、保存路径）",
            params: vec![
                ApiParamDoc { name: "ip", param_type: "string", location: "query", required: false, description: "可选：指定设备 IP 查询该设备最新抓拍" },
            ],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "get_capture_image",
            category: ApiDocCategory::LogsAndMedia,
            method: "GET",
            endpoint: "/api/captures/image",
            description: "获取最新抓拍原图 JPEG（Content-Type: image/jpeg，供视觉验收）",
            params: vec![
                ApiParamDoc { name: "ip", param_type: "string", location: "query", required: false, description: "可选：指定设备 IP 获取原图" },
            ],
            example_body: None,
            example_query: None,
        },
        ApiEndpointDoc {
            name: "get_video_snapshot",
            category: ApiDocCategory::LogsAndMedia,
            method: "GET",
            endpoint: "/api/video/snapshot",
            description: "截取当前焦点或指定设备的最新实时视频/RTMP 画面并编码为 PNG（image/png）",
            params: vec![
                ApiParamDoc { name: "ip", param_type: "string", location: "query", required: false, description: "可选：指定设备 IP 截图" },
                ApiParamDoc { name: "source", param_type: "string", location: "query", required: false, description: "auto | video | rtmp（默认 auto）" },
            ],
            example_body: None,
            example_query: Some("source=auto"),
        },
    ]
}

/// 生成对齐 `serialAI` 风格的 `/api/help` 自描述 JSON 文档
pub fn build_help_json(base_url: &str) -> Value {
    let tools: Vec<Value> = api_endpoint_docs()
        .into_iter()
        .map(|d| d.to_tool_json())
        .collect();

    json!({
        "service": "ipc_ctrl_ui",
        "version": env!("CARGO_PKG_VERSION"),
        "base_url": base_url,
        "description": "IPC 综合控制工作台本地自动化接口（支持三通道服务端管理、多设备焦点/布局切换、业务指令下发、链路一配置、日志查询及抓拍/视频截图）。",
        "data_dictionary": {
            "layout": "single(单路) | grid_2x2(4宫格) | grid_3x3(9宫格)",
            "display_mode": "video(通道2裸码流) | jpg(通道1抓拍图) | rtmp(本机RTMP拉流)",
            "send_mode": "broadcast(全量广播) | unicast(仅发往当前焦点设备)",
            "forced_codec": "auto(自适应) | h264 | h265",
            "channels": "基准端口 PORT=控制通道, PORT+1=图片通道, PORT+2=裸视频流通道",
            "ui_paused": "当 Windows 下窗口最小化暂停重绘时，GET /api/status 与 GET /api/devices 返回缓存并标记 ui_paused=true，写接口返回 503"
        },
        "tools": tools
    })
}

/// 解析后的 HTTP 请求
#[derive(Debug, Clone)]
pub struct ApiHttpRequest {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl ApiHttpRequest {
    pub fn json_body(&self) -> Result<Value, String> {
        let trimmed = self.body.iter().copied().skip_while(|b| b.is_ascii_whitespace());
        if trimmed.clone().next().is_none() {
            return Ok(json!({}));
        }
        serde_json::from_slice::<Value>(&self.body)
            .map_err(|e| format!("无效的 JSON 请求体: {}", e))
    }

    pub fn query_str(&self, key: &str) -> Option<&str> {
        self.query
            .get(key)
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
    }

    pub fn query_bool(&self, key: &str) -> bool {
        match self.query.get(key).map(|s| s.trim().to_ascii_lowercase()) {
            Some(ref v) if v == "1" || v == "true" || v == "yes" || v == "on" => true,
            _ => false,
        }
    }

    pub fn query_usize(&self, key: &str) -> Option<usize> {
        self.query.get(key)?.trim().parse::<usize>().ok()
    }
}

/// 待发送给客户端的 HTTP 响应
#[derive(Debug, Clone)]
pub struct ApiHttpResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl ApiHttpResponse {
    pub fn json(status: u16, value: Value) -> Self {
        let body = serde_json::to_vec_pretty(&value)
            .unwrap_or_else(|_| br#"{"ok":false,"error":"serialize error"}"#.to_vec());
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body,
        }
    }

    pub fn ok_json(value: Value) -> Self {
        Self::json(200, value)
    }

    pub fn error_json(status: u16, msg: impl Into<String>) -> Self {
        Self::json(status, json!({ "ok": false, "error": msg.into() }))
    }

    pub fn binary(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            body,
        }
    }

    pub fn no_content() -> Self {
        Self {
            status: 204,
            content_type: "text/plain; charset=utf-8",
            body: Vec::new(),
        }
    }
}

/// 待 UI 主线程处理的 API 请求
pub struct PendingApiRequest {
    pub req: ApiHttpRequest,
    pub reply_tx: mpsc::SyncSender<ApiHttpResponse>,
}

#[derive(Default)]
struct CachedApiSnapshots {
    status_json: Option<Value>,
    devices_json: Option<Value>,
}

/// 本地 HTTP JSON API 服务控制器
pub struct LocalApiServer {
    port: u16,
    base_url: String,
    is_running: bool,
    last_error: Option<String>,
    stop_signal: Arc<AtomicBool>,
    req_rx: mpsc::Receiver<PendingApiRequest>,
    snapshots: Arc<Mutex<CachedApiSnapshots>>,
}

impl LocalApiServer {
    /// 启动监听于 `127.0.0.1:<port>` 的本地 HTTP API 服务（`port == 0` 分配临时端口）
    pub fn start(port: u16, waker: UiWaker) -> Self {
        let (req_tx, req_rx) = mpsc::sync_channel::<PendingApiRequest>(64);
        let stop_signal = Arc::new(AtomicBool::new(false));
        let snapshots = Arc::new(Mutex::new(CachedApiSnapshots::default()));

        let bind_addr = format!("127.0.0.1:{}", port);
        let listener = match TcpListener::bind(&bind_addr) {
            Ok(l) => l,
            Err(e) => {
                let err_msg = format!("绑定 {} 失败: {}", bind_addr, e);
                return Self {
                    port,
                    base_url: format!("http://127.0.0.1:{}", port),
                    is_running: false,
                    last_error: Some(err_msg),
                    stop_signal,
                    req_rx,
                    snapshots,
                };
            }
        };

        let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        let base_url = format!("http://127.0.0.1:{}", actual_port);
        let _ = listener.set_nonblocking(true);

        let thread_stop = Arc::clone(&stop_signal);
        let thread_base_url = base_url.clone();
        let thread_snapshots = Arc::clone(&snapshots);

        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        let req_tx = req_tx.clone();
                        let waker = waker.clone();
                        let base_url = thread_base_url.clone();
                        let snapshots = Arc::clone(&thread_snapshots);
                        std::thread::spawn(move || {
                            handle_tcp_connection(stream, &base_url, &req_tx, &waker, &snapshots);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(80));
                    }
                }
            }
        });

        Self {
            port: actual_port,
            base_url,
            is_running: true,
            last_error: None,
            stop_signal,
            req_rx,
            snapshots,
        }
    }

    pub fn is_running(&self) -> bool {
        self.is_running
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 非阻塞取出一条待 UI 主线程处理的请求
    pub fn try_recv_request(&self) -> Option<PendingApiRequest> {
        self.req_rx.try_recv().ok()
    }

    /// 刷新只读快照缓存（供窗口最小化 UI 暂停重绘时兜底返回）
    pub fn update_snapshots(&self, status: Value, devices: Value) {
        if let Ok(mut guard) = self.snapshots.lock() {
            guard.status_json = Some(status);
            guard.devices_json = Some(devices);
        }
    }

    pub fn stop(&mut self) {
        if self.is_running {
            self.stop_signal.store(true, Ordering::SeqCst);
            self.is_running = false;
        }
    }
}

impl Drop for LocalApiServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 将 RGBA 像素帧编码为 PNG 字节流
pub fn encode_rgba_to_png(frame: &DecodedFrame) -> Result<Vec<u8>, String> {
    if frame.width == 0 || frame.height == 0 {
        return Err("帧尺寸无效".to_string());
    }
    let expected = frame
        .width
        .checked_mul(frame.height)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "帧尺寸溢出".to_string())?;
    if frame.rgba.len() != expected {
        return Err(format!(
            "RGBA 缓冲长度不匹配: 实际 {} 预期 {}",
            frame.rgba.len(),
            expected
        ));
    }

    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder
        .write_image(
            &frame.rgba,
            frame.width as u32,
            frame.height as u32,
            ColorType::Rgba8,
        )
        .map_err(|e| format!("PNG 编码失败: {}", e))?;
    Ok(out)
}

fn handle_tcp_connection(
    mut stream: TcpStream,
    base_url: &str,
    req_tx: &mpsc::SyncSender<PendingApiRequest>,
    waker: &UiWaker,
    snapshots: &Arc<Mutex<CachedApiSnapshots>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let req = match read_http_request(&mut stream) {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err((status, msg)) => {
            let _ = write_http_response(&mut stream, &ApiHttpResponse::error_json(status, msg));
            return;
        }
    };

    // 1. 快路径：CORS 预检与 /api/help 直接在 HTTP 线程响应
    if req.method == "OPTIONS" {
        let _ = write_http_response(&mut stream, &ApiHttpResponse::no_content());
        return;
    }
    if req.method == "GET" && req.path == "/api/help" {
        let resp = ApiHttpResponse::ok_json(build_help_json(base_url));
        let _ = write_http_response(&mut stream, &resp);
        return;
    }

    // 2. 常规路径：投递给 UI 线程执行并唤醒重绘
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    if req_tx.try_send(PendingApiRequest { req: req.clone(), reply_tx }).is_err() {
        let resp = ApiHttpResponse::error_json(503, "API 请求队列繁忙，请稍后重试");
        let _ = write_http_response(&mut stream, &resp);
        return;
    }
    waker.wake();

    let resp = match reply_rx.recv_timeout(UI_DISPATCH_TIMEOUT) {
        Ok(r) => r,
        Err(_) => {
            // 若 UI 窗口最小化暂停重绘，只读状态/设备接口回退缓存快照
            if req.method == "GET" && (req.path == "/api/status" || req.path == "/api/devices") {
                let cached = snapshots.lock().ok().and_then(|g| {
                    if req.path == "/api/status" {
                        g.status_json.clone()
                    } else {
                        g.devices_json.clone()
                    }
                });
                if let Some(mut val) = cached {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("ui_paused".to_string(), Value::Bool(true));
                    }
                    ApiHttpResponse::ok_json(val)
                } else {
                    ApiHttpResponse::error_json(
                        503,
                        "UI 窗口可能已最小化暂停重绘且暂无缓存快照，请恢复窗口后重试",
                    )
                }
            } else {
                ApiHttpResponse::error_json(
                    503,
                    "UI 窗口可能已最小化暂停重绘，请恢复窗口后重试",
                )
            }
        }
    };

    let _ = write_http_response(&mut stream, &resp);
}

fn read_http_request(stream: &mut TcpStream) -> Result<Option<ApiHttpRequest>, (u16, String)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                if buf.is_empty() {
                    return Ok(None);
                }
                return Err((400, "请求未完成".to_string()));
            }
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_header_end(&buf) {
                    break pos;
                }
                if buf.len() > MAX_REQUEST_HEADER_BYTES {
                    return Err((431, "HTTP 请求头过大".to_string()));
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((400, format!("读取请求失败: {}", e))),
        }
    };

    let header_bytes = &buf[..header_end];
    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|_| (400, "HTTP 请求头不是有效 UTF-8".to_string()))?;

    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| (400, "缺少 HTTP 请求行".to_string()))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| (400, "缺少 HTTP 方法".to_string()))?
        .to_ascii_uppercase();
    let raw_target = parts
        .next()
        .ok_or_else(|| (400, "缺少请求路径".to_string()))?;

    let mut content_length: usize = 0;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = val
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| (400, "无效的 Content-Length".to_string()))?;
                if content_length > MAX_REQUEST_BODY_BYTES {
                    return Err((413, format!("请求体超过上限 ({} 字节)", MAX_REQUEST_BODY_BYTES)));
                }
            }
        }
    }

    let body_start = header_end + 4;
    let mut body = Vec::with_capacity(content_length);
    if buf.len() > body_start {
        body.extend_from_slice(&buf[body_start..]);
    }
    while body.len() < content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let need = content_length - body.len();
                let take = n.min(need);
                body.extend_from_slice(&chunk[..take]);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err((400, format!("读取请求体失败: {}", e))),
        }
    }

    let (raw_path, raw_query) = match raw_target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_target, None),
    };
    let path = percent_decode(raw_path);
    let mut query = HashMap::new();
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (percent_decode(k), percent_decode(v)),
                None => (percent_decode(pair), String::new()),
            };
            query.insert(k, v);
        }
    }

    Ok(Some(ApiHttpRequest {
        method,
        path,
        query,
        body,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn write_http_response(stream: &mut TcpStream, resp: &ApiHttpResponse) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nConnection: close\r\n\r\n",
        resp.status,
        status_reason(resp.status),
        resp.content_type,
        resp.body.len()
    );
    stream.write_all(header.as_bytes())?;
    if !resp.body.is_empty() {
        stream.write_all(&resp.body)?;
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_http(port: u16, req_text: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        s.write_all(req_text.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut buf = Vec::new();
        let _ = s.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn test_api_help_endpoint_returns_valid_tool_dictionary() {
        let mut srv = LocalApiServer::start(0, UiWaker::new());
        assert!(srv.is_running());
        let port = srv.port();
        assert!(port > 0);

        let raw = raw_http(
            port,
            &format!("GET /api/help HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", port),
        );
        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "resp: {}", raw);
        assert!(raw.contains("Access-Control-Allow-Origin: *"));
        let (_, body) = raw.split_once("\r\n\r\n").unwrap();
        let v: Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["service"], "ipc_ctrl_ui");
        assert_eq!(v["base_url"], format!("http://127.0.0.1:{}", port));
        let tools = v["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        assert!(tools.iter().any(|t| t["endpoint"] == "/api/server/command"));

        srv.stop();
    }

    #[test]
    fn test_api_dispatch_query_and_json_body_roundtrip() {
        let mut srv = LocalApiServer::start(0, UiWaker::new());
        let port = srv.port();

        // OPTIONS 预检直接返回 204
        let opt = raw_http(
            port,
            &format!("OPTIONS /api/status HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", port),
        );
        assert!(opt.starts_with("HTTP/1.1 204 No Content\r\n"));

        // 启动简易后台转发线程模拟 UI 主循环消费请求
        let req_handle = std::thread::spawn(move || {
            let mut handled = Vec::new();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while handled.len() < 2 && std::time::Instant::now() < deadline {
                if let Some(pending) = srv.try_recv_request() {
                    let reply = if pending.req.method == "GET" && pending.req.path == "/api/logs" {
                        assert_eq!(pending.req.query_str("ip"), Some("192.168.30.214"));
                        assert_eq!(pending.req.query_usize("tail"), Some(20));
                        assert!(pending.req.query_bool("errors_only"));
                        ApiHttpResponse::ok_json(json!({"ok": true, "tail": 20}))
                    } else if pending.req.method == "POST"
                        && pending.req.path == "/api/server/focus"
                    {
                        let body = pending.req.json_body().unwrap();
                        assert_eq!(body["ip"], "192.168.30.214");
                        assert_eq!(body["layout"], "grid_2x2");
                        ApiHttpResponse::ok_json(json!({"ok": true, "layout": "grid_2x2"}))
                    } else {
                        ApiHttpResponse::error_json(404, "unexpected")
                    };
                    handled.push(pending.req.path);
                    let _ = pending.reply_tx.send(reply);
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            srv.stop();
            handled
        });

        let r1 = raw_http(
            port,
            &format!(
                "GET /api/logs?ip=192.168.30.214&tail=20&errors_only=1 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                port
            ),
        );
        assert!(r1.starts_with("HTTP/1.1 200 OK\r\n"), "r1: {}", r1);
        assert!(r1.contains("\"tail\": 20"));

        let body_str = r#"{"ip":"192.168.30.214","layout":"grid_2x2"}"#;
        let r2 = raw_http(
            port,
            &format!(
                "POST /api/server/focus HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                port,
                body_str.len(),
                body_str
            ),
        );
        assert!(r2.starts_with("HTTP/1.1 200 OK\r\n"), "r2: {}", r2);
        assert!(r2.contains("\"layout\": \"grid_2x2\""));

        let handled = req_handle.join().unwrap();
        assert_eq!(handled, vec!["/api/logs", "/api/server/focus"]);
    }

    #[test]
    fn test_encode_rgba_to_png_produces_valid_png() {
        let frame = DecodedFrame {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        };
        let png = encode_rgba_to_png(&frame).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!(decoded.width(), 2);
        assert_eq!(decoded.height(), 2);
    }
}
