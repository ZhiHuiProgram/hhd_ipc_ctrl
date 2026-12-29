//! 链路二：业务服务端总控实现 (统一协调控制指令通道、图片文件通道、视频流通道与心跳保活)

use std::collections::HashMap;
use std::io::{ErrorKind, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use super::file_channel::{FileChannelController, FileChannelEvent, ReceivedPicture};
use super::media::{media_command, DecodedFrame};
use super::rtmp_pull::{RtmpPullController, RtmpPullEvent};
use super::session::ClientSession;
use super::video_channel::{
    DecodeProfile, VideoChannelController, VideoChannelEvent, VideoPeerSummary, VideoStats,
};
use crate::protocol::*;
use crate::ui_waker::UiWaker;

/// 发送目标模式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    Broadcast,
    Unicast,
}

/// 服务端内部与外部事件
#[derive(Debug)]
pub enum ServerEvent {
    Started(u16),
    Stopped,
    ClientConnected(SocketAddr),
    ClientDisconnected(SocketAddr),
    PacketReceived {
        from: SocketAddr,
        packet: ParsedPacket,
    },
    HeartbeatAck {
        from: SocketAddr,
        rtt_ms: u64,
        info: Option<HeartbeatInfo>,
    },
    Sent {
        target_desc: String,
        desc: String,
    },
    PictureReceived(ReceivedPicture),
    Error(String),
}

/// 在线设备详情快照（聚合控制、图片、视频三通道及心跳/版本/OTA 元数据）
#[derive(Debug, Clone)]
pub struct OnlineDeviceInfo {
    pub id: usize,
    pub addr: SocketAddr,
    pub connected_secs: u64,
    pub last_rtt_ms: Option<u64>,
    pub last_heartbeat_ago_secs: Option<u64>,
    pub heartbeat_info: Option<HeartbeatInfo>,
    pub firmware_version: Option<String>,
    pub last_ota_status: Option<String>,
    pub file_channel_online: bool,
    pub video_channel_online: bool,
}

#[derive(Debug, Clone, Default)]
struct DeviceRuntimeMeta {
    last_rtt_ms: Option<u64>,
    last_heartbeat_at: Option<Instant>,
    heartbeat_info: Option<HeartbeatInfo>,
    firmware_version: Option<String>,
    last_ota_status: Option<String>,
}

/// 单台设备的 RTMP 拉流状态摘要（供 UI 单路/宫格 RTMP 视图展示）
#[derive(Debug, Clone)]
pub struct RtmpStreamInfo {
    pub ip: std::net::IpAddr,
    pub pull_url: String,
    pub is_pulling: bool,
    pub connected: bool,
    pub last_error: Option<String>,
    pub frame_seq: u64,
}

/// 业务服务端控制器 (三通道合一 + 心跳维持)
pub struct TcpServerController {
    pub listen_port: String,
    pub send_mode: SendMode,
    pub selected_client: Option<SocketAddr>,

    // 可配置参数输入缓冲 (用于快捷业务指令)
    pub rtmp_url: String,
    pub gb28181_cfg: String,
    pub ftp_pic_cfg: String,
    pub ftp_video_cfg: String,
    pub http_upload_url: String,
    pub ftp_ota_cfg: String,
    pub http_ota_cfg: String,
    pub last_reported_version: Option<String>,
    pub last_ota_status: Option<String>,
    pub pic_seq: u32,
    pub video_seq: u32,

    // 心跳保活与设备遥测
    pub auto_heartbeat: bool,
    pub heartbeat_interval_secs: u64,
    pub last_heartbeat_sent_time: Option<std::time::Instant>,
    pub heartbeat_sent_count: u64,
    pub heartbeat_recv_count: u64,
    pub last_heartbeat_rtt_ms: Option<u64>,
    pub latest_heartbeat_info: Option<HeartbeatInfo>,

    // 三通道状态与数据持久引用
    pub latest_picture: Option<ReceivedPicture>,
    pub latest_pictures_by_ip: HashMap<std::net::IpAddr, ReceivedPicture>,
    picture_seq_by_ip: HashMap<std::net::IpAddr, u64>,
    pub latest_video_frame: Option<Arc<DecodedFrame>>,
    pub latest_rtmp_frame: Option<Arc<DecodedFrame>>,
    pub rtmp_auto_pull: bool,
    pub rtmp_target_device: Option<SocketAddr>,
    pub rtmp_pulling: bool,
    pub rtmp_connected: bool,
    pub rtmp_last_error: Option<String>,
    pub video_stats: VideoStats,

    is_running: bool,
    stop_signal: Arc<AtomicBool>,
    clients: Arc<Mutex<HashMap<SocketAddr, ClientSession>>>,
    device_meta: HashMap<SocketAddr, DeviceRuntimeMeta>,
    builder: Arc<Mutex<PacketBuilder>>,

    // 后台心跳线程共享状态（窗口最小化停止重绘时仍维持保活）
    auto_heartbeat_flag: Arc<AtomicBool>,
    heartbeat_interval_atomic: Arc<AtomicU64>,
    heartbeat_sent_atomic: Arc<AtomicU64>,
    last_heartbeat_sent_shared: Arc<Mutex<Option<Instant>>>,

    // 通道 1 & 通道 2 专属控制器
    file_channel: FileChannelController,
    video_channel: VideoChannelController,
    rtmp_pullers: HashMap<std::net::IpAddr, RtmpPullController>,
    rtmp_urls_by_ip: HashMap<std::net::IpAddr, String>,
    rtmp_states_by_ip: HashMap<std::net::IpAddr, RtmpStreamInfo>,
    rtmp_frames_by_ip: HashMap<std::net::IpAddr, (u64, Arc<DecodedFrame>)>,
    picture_seq: u64,
    rtmp_frame_seq: u64,
    video_frame_seq: u64,
    selected_video_peer_id: u64,

    event_tx: mpsc::SyncSender<ServerEvent>,
    event_rx: mpsc::Receiver<ServerEvent>,
    disconnect_tx: mpsc::SyncSender<SocketAddr>,
    disconnect_rx: mpsc::Receiver<SocketAddr>,
    waker: UiWaker,
}

impl Default for TcpServerController {
    fn default() -> Self {
        Self::new()
    }
}

impl TcpServerController {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(256);
        let (disconnect_tx, disconnect_rx) = mpsc::sync_channel(128);

        Self {
            listen_port: DEFAULT_SERVER_PORT.to_string(),
            send_mode: SendMode::Broadcast,
            selected_client: None,

            rtmp_url: "2,rtmp://vedio.hhdlink.online:1935/live/000000001332".to_string(),
            gb28181_cfg: "1,0,219.134.62.202:15060,44010200492607240000,4401020049,0,admin123,900,60,44010200492607240000,6000,0,219.134.62.202,15060".to_string(),
            ftp_pic_cfg: "show.hhdlink.online:7271,/248ftp/20260222,test,hhd@123.com,P1_0001_240308131812_0001.jpg".to_string(),
            ftp_video_cfg: "show.hhdlink.online:7271,/248ftp/20260222,test,hhd@123.com,10,V1__0001_240308131812_0001.h264".to_string(),
            http_upload_url: "219.134.62.202:5432/hhdwebSitApi,P1_386074497651_00B0_260222033652_1C00.jpg".to_string(),
            ftp_ota_cfg: "show.hhdlink.online:7271,/t32/z,test,hhd@123.com,2,pack_none_uboot_flash_combined.pkg".to_string(),
            http_ota_cfg: "219.134.62.202:5432/hhdwebSitApi/,3,20260222/A-612-V1-20260730_164921.pkg".to_string(),
            last_reported_version: None,
            last_ota_status: None,
            pic_seq: 1,
            video_seq: 1,

            auto_heartbeat: true,
            heartbeat_interval_secs: 10,
            last_heartbeat_sent_time: None,
            heartbeat_sent_count: 0,
            heartbeat_recv_count: 0,
            last_heartbeat_rtt_ms: None,
            latest_heartbeat_info: None,

            latest_picture: None,
            latest_pictures_by_ip: HashMap::new(),
            picture_seq_by_ip: HashMap::new(),
            latest_video_frame: None,
            latest_rtmp_frame: None,
            rtmp_auto_pull: true,
            rtmp_target_device: None,
            rtmp_pulling: false,
            rtmp_connected: false,
            rtmp_last_error: None,
            video_stats: VideoStats::default(),

            is_running: false,
            stop_signal: Arc::new(AtomicBool::new(false)),
            clients: Arc::new(Mutex::new(HashMap::new())),
            device_meta: HashMap::new(),
            builder: Arc::new(Mutex::new(PacketBuilder::new())),

            auto_heartbeat_flag: Arc::new(AtomicBool::new(true)),
            heartbeat_interval_atomic: Arc::new(AtomicU64::new(10)),
            heartbeat_sent_atomic: Arc::new(AtomicU64::new(0)),
            last_heartbeat_sent_shared: Arc::new(Mutex::new(None)),

            file_channel: FileChannelController::new(),
            video_channel: VideoChannelController::new(),
            rtmp_pullers: HashMap::new(),
            rtmp_urls_by_ip: HashMap::new(),
            rtmp_states_by_ip: HashMap::new(),
            rtmp_frames_by_ip: HashMap::new(),
            picture_seq: 0,
            rtmp_frame_seq: 0,
            video_frame_seq: 0,
            selected_video_peer_id: 0,

            event_tx,
            event_rx,
            disconnect_tx,
            disconnect_rx,
            waker: UiWaker::new(),
        }
    }

    /// 绑定并向所有子通道下发 UI 唤醒器
    pub fn set_waker(&mut self, waker: UiWaker) {
        self.file_channel.set_waker(waker.clone());
        self.video_channel.set_waker(waker.clone());
        for puller in self.rtmp_pullers.values_mut() {
            puller.set_waker(waker.clone());
        }
        self.waker = waker;
    }

    /// 通道 1 抓拍 JPG 是否自动存盘
    pub fn is_saving_pictures(&self) -> bool {
        self.file_channel.is_saving_pictures()
    }

    /// 设置通道 1 抓拍 JPG 自动存盘开关
    pub fn set_save_pictures(&mut self, enabled: bool) {
        self.file_channel.set_save_pictures(enabled);
        let msg = if enabled {
            "已开启抓拍 JPG 自动存盘 (captures/<IP>/)"
        } else {
            "已关闭抓拍 JPG 自动存盘（仅实时预览与识别）"
        };
        let _ = self.event_tx.try_send(ServerEvent::Sent {
            target_desc: "抓拍存盘".to_string(),
            desc: msg.to_string(),
        });
        self.waker.wake();
    }

    /// 切换通道 1 抓拍 JPG 自动存盘开关
    pub fn toggle_picture_save(&mut self) -> bool {
        let next = !self.is_saving_pictures();
        self.set_save_pictures(next);
        next
    }

    /// 指定设备的 RTMP 拉流状态
    pub fn rtmp_info_for_ip(&self, ip: std::net::IpAddr) -> Option<&RtmpStreamInfo> {
        self.rtmp_states_by_ip.get(&ip)
    }

    /// 读取指定设备的最新 RTMP 帧（若序号不同于 `last_seq`）
    pub fn latest_rtmp_frame_for_ip(
        &self,
        ip: std::net::IpAddr,
        last_seq: u64,
    ) -> Option<(u64, Arc<DecodedFrame>)> {
        let (seq, frame) = self.rtmp_frames_by_ip.get(&ip)?;
        if *seq != last_seq {
            Some((*seq, Arc::clone(frame)))
        } else {
            None
        }
    }

    /// 当前正在拉流中的 RTMP 路数
    pub fn active_rtmp_count(&self) -> usize {
        self.rtmp_states_by_ip
            .values()
            .filter(|s| s.is_pulling)
            .count()
    }

    /// 从持久化配置初始化服务端控制器
    pub fn from_config(cfg: &crate::config::AppConfig) -> Self {
        let mut server = Self::new();
        server.apply_config(cfg);
        server
    }

    /// 应用持久化配置
    pub fn apply_config(&mut self, cfg: &crate::config::AppConfig) {
        self.listen_port = cfg.listen_port.clone();
        self.rtmp_url = cfg.rtmp_url.clone();
        self.gb28181_cfg = cfg.gb28181_cfg.clone();
        self.ftp_pic_cfg = cfg.ftp_pic_cfg.clone();
        self.ftp_video_cfg = cfg.ftp_video_cfg.clone();
        self.http_upload_url = cfg.http_upload_url.clone();
        self.ftp_ota_cfg = cfg.ftp_ota_cfg.clone();
        self.http_ota_cfg = cfg.http_ota_cfg.clone();
        self.auto_heartbeat = cfg.auto_heartbeat;
        self.heartbeat_interval_secs = cfg.heartbeat_interval_secs;
    }

    /// 将当前输入参数同步回持久化配置对象
    pub fn sync_to_config(&self, cfg: &mut crate::config::AppConfig) {
        cfg.listen_port = self.listen_port.trim().to_string();
        cfg.rtmp_url = self.rtmp_url.trim().to_string();
        cfg.gb28181_cfg = self.gb28181_cfg.trim().to_string();
        cfg.ftp_pic_cfg = self.ftp_pic_cfg.trim().to_string();
        cfg.ftp_video_cfg = self.ftp_video_cfg.trim().to_string();
        cfg.http_upload_url = self.http_upload_url.trim().to_string();
        cfg.ftp_ota_cfg = self.ftp_ota_cfg.trim().to_string();
        cfg.http_ota_cfg = self.http_ota_cfg.trim().to_string();
        cfg.auto_heartbeat = self.auto_heartbeat;
        cfg.heartbeat_interval_secs = self.heartbeat_interval_secs;
    }

    pub fn is_running(&self) -> bool {
        self.is_running
    }

    /// 获取当前所有已连接控制通道的客户端列表（按接入顺序稳定排序）
    pub fn connected_clients(&self) -> Vec<SocketAddr> {
        if let Ok(clients) = self.clients.lock() {
            let mut entries: Vec<(usize, SocketAddr)> = clients
                .iter()
                .map(|(addr, s)| (s.id, *addr))
                .collect();
            entries.sort_by_key(|(id, _)| *id);
            entries.into_iter().map(|(_, addr)| addr).collect()
        } else {
            Vec::new()
        }
    }

    /// 返回当前正在录像的视频设备 `(conn_id, addr, path)`（若有）
    pub fn video_recording_target(&self) -> Option<(u64, SocketAddr, PathBuf)> {
        self.video_channel.recording_target()
    }

    /// 返回当前焦点设备详情（优先 `selected_client`，否则回退第一台在线设备）
    pub fn focused_device(&self) -> Option<OnlineDeviceInfo> {
        let devices = self.online_devices();
        if let Some(target) = self.selected_client {
            if let Some(found) = devices.iter().find(|d| d.addr == target) {
                return Some(found.clone());
            }
        }
        devices.into_iter().next()
    }

    /// 获取当前已连入图片文件通道 (PORT+1) 的地址列表
    pub fn file_channel_clients(&self) -> Vec<SocketAddr> {
        self.file_channel.connected_clients()
    }

    /// 获取当前已连入视频流通道 (PORT+2) 的全部地址列表
    pub fn video_channel_clients(&self) -> Vec<SocketAddr> {
        self.video_channel.connected_addrs()
    }

    /// 获取当前已连入视频流通道的设备摘要（供 UI 视频源切换栏展示）
    pub fn video_peers(&self) -> Vec<VideoPeerSummary> {
        self.video_channel.connected_peers()
    }

    /// 切换当前监控与解码焦点的视频连接 ID（立刻复用最后快照避免黑屏闪烁）
    pub fn select_video_peer(&mut self, conn_id: u64) {
        if self.video_channel.select_peer(conn_id) {
            self.selected_video_peer_id = conn_id;
            match self.video_channel.snapshot_for_selected() {
                Some((seq, frame)) => {
                    self.video_frame_seq = seq;
                    self.latest_video_frame = Some(frame);
                }
                None => {
                    self.video_frame_seq = 0;
                    self.latest_video_frame = None;
                }
            }
            self.video_stats = self.video_channel.get_stats();
        }
    }

    /// 按设备 IP 切换当前监控与解码焦点的视频连接
    pub fn select_video_peer_by_ip(&mut self, ip: std::net::IpAddr) {
        if self.video_channel.select_peer_by_ip(ip) {
            self.selected_video_peer_id = self
                .video_channel
                .selected_peer()
                .map(|(id, _)| id)
                .unwrap_or(0);
            match self.video_channel.snapshot_for_selected() {
                Some((seq, frame)) => {
                    self.video_frame_seq = seq;
                    self.latest_video_frame = Some(frame);
                }
                None => {
                    self.video_frame_seq = 0;
                    self.latest_video_frame = None;
                }
            }
            self.video_stats = self.video_channel.get_stats();
        }
    }

    /// 按设备 IP 反向同步控制通道焦点设备 (`selected_client`)
    pub fn select_client_by_ip(&mut self, ip: std::net::IpAddr) {
        if let Some(addr) = self
            .connected_clients()
            .into_iter()
            .find(|a| a.ip() == ip)
        {
            self.selected_client = Some(addr);
        }
    }

    /// 原子聚焦某台设备：同步控制焦点、视频焦点并 0ms 预填充该设备最后快照
    pub fn focus_device_by_ip(&mut self, ip: std::net::IpAddr) {
        self.select_client_by_ip(ip);
        self.select_video_peer_by_ip(ip);
    }

    /// 动态下发多路解码目标集合（供 UI 单路/4宫格/9宫格按需调度）
    pub fn set_video_decode_targets(&self, targets: HashMap<u64, DecodeProfile>) {
        self.video_channel.set_decode_targets(targets);
    }

    /// 读取指定视频连接的最新帧（供多画面宫格逐格刷新）
    pub fn latest_video_frame_for_peer(
        &self,
        conn_id: u64,
        last_seq: u64,
    ) -> Option<(u64, Arc<DecodedFrame>)> {
        self.video_channel.latest_frame_for_peer(conn_id, last_seq)
    }

    /// 获取所有在线设备的详细状态快照（按接入顺序稳定排序）
    pub fn online_devices(&self) -> Vec<OnlineDeviceInfo> {
        let file_peers = self.file_channel.connected_clients();
        let video_peers = self.video_channel.connected_addrs();
        let mut out = Vec::new();

        if let Ok(clients) = self.clients.lock() {
            for (addr, session) in clients.iter() {
                let meta = self.device_meta.get(addr);
                let file_online = file_peers.iter().any(|p| p.ip() == addr.ip());
                let video_online = video_peers.iter().any(|p| p.ip() == addr.ip());
                out.push(OnlineDeviceInfo {
                    id: session.id,
                    addr: *addr,
                    connected_secs: session.connected_at.elapsed().as_secs(),
                    last_rtt_ms: meta.and_then(|m| m.last_rtt_ms),
                    last_heartbeat_ago_secs: meta
                        .and_then(|m| m.last_heartbeat_at)
                        .map(|t| t.elapsed().as_secs()),
                    heartbeat_info: meta.and_then(|m| m.heartbeat_info.clone()),
                    firmware_version: meta.and_then(|m| m.firmware_version.clone()),
                    last_ota_status: meta.and_then(|m| m.last_ota_status.clone()),
                    file_channel_online: file_online,
                    video_channel_online: video_online,
                });
            }
        }

        out.sort_by_key(|d| d.id);
        out
    }

    /// 启动全部三组 TCP 通道 (PORT: 控制通道, PORT+1: 图片文件通道, PORT+2: 视频流通道)
    pub fn start(&mut self) {
        if self.is_running {
            return;
        }

        let base_port: u16 = match self.listen_port.trim().parse() {
            Ok(p) => p,
            Err(_) => {
                let _ = self
                    .event_tx
                    .try_send(ServerEvent::Error("无效的服务端基准端口号".to_string()));
                return;
            }
        };

        if base_port > 65533 {
            let _ = self.event_tx.try_send(ServerEvent::Error(
                "基准端口不能大于 65533 (需预留 PORT+1 和 PORT+2)".to_string(),
            ));
            return;
        }

        // 1. 启动通道 0：控制指令监听服务 (PORT)
        let bind_addr = format!("0.0.0.0:{}", base_port);
        let listener = match TcpListener::bind(&bind_addr) {
            Ok(l) => l,
            Err(e) => {
                let _ = self.event_tx.try_send(ServerEvent::Error(format!(
                    "控制通道(0)绑定 0.0.0.0:{} 失败: {}",
                    base_port, e
                )));
                return;
            }
        };

        let _ = listener.set_nonblocking(true);

        // 每次启动使用独立的停止信号，避免重复启停后旧监听线程继续存活
        let new_stop = Arc::new(AtomicBool::new(false));
        self.stop_signal = Arc::clone(&new_stop);
        self.auto_heartbeat_flag
            .store(self.auto_heartbeat, Ordering::SeqCst);
        self.heartbeat_interval_atomic
            .store(self.heartbeat_interval_secs.max(1), Ordering::SeqCst);
        self.is_running = true;

        let stop_signal = Arc::clone(&new_stop);
        let clients = Arc::clone(&self.clients);
        let event_tx = self.event_tx.clone();
        let disconnect_tx = self.disconnect_tx.clone();
        let waker = self.waker.clone();

        std::thread::spawn(move || {
            let mut client_id_seq = 0usize;

            while !stop_signal.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, addr)) => {
                        client_id_seq += 1;
                        let id = client_id_seq;

                        let _ = stream.set_nonblocking(false);
                        let read_stream = match stream.try_clone() {
                            Ok(s) => s,
                            Err(e) => {
                                let _ = event_tx.try_send(ServerEvent::Error(format!(
                                    "克隆控制套接字失败: {}",
                                    e
                                )));
                                waker.wake();
                                continue;
                            }
                        };

                        let session = ClientSession::new(id, addr, stream, disconnect_tx.clone());

                        if let Ok(mut map) = clients.lock() {
                            // 仅对非回环地址清理同一台板子的旧控制连接，避免闪断重连出现重复 IP
                            if !addr.ip().is_loopback() {
                                let stale_addrs: Vec<SocketAddr> = map
                                    .keys()
                                    .filter(|old| old.ip() == addr.ip() && **old != addr)
                                    .copied()
                                    .collect();
                                for old_addr in stale_addrs {
                                    map.remove(&old_addr);
                                    let _ = disconnect_tx.try_send(old_addr);
                                }
                            }
                            map.insert(addr, session);
                        }

                        let _ = event_tx.try_send(ServerEvent::ClientConnected(addr));
                        waker.wake();

                        let client_event_tx = event_tx.clone();
                        let client_disconnect_tx = disconnect_tx.clone();
                        let client_stop = Arc::clone(&stop_signal);
                        let client_map = Arc::clone(&clients);
                        let client_waker = waker.clone();

                        std::thread::spawn(move || {
                            let mut parser = PacketParser::new();
                            let mut buf = [0u8; 2048];
                            let mut stream = read_stream;
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));

                            while !client_stop.load(Ordering::SeqCst) {
                                match stream.read(&mut buf) {
                                    Ok(0) => {
                                        if !client_stop.load(Ordering::SeqCst) {
                                            let removed = client_map
                                                .lock()
                                                .map(|mut m| m.remove(&addr).is_some())
                                                .unwrap_or(false);
                                            if removed {
                                                let _ = client_event_tx
                                                    .try_send(ServerEvent::ClientDisconnected(addr));
                                                let _ = client_disconnect_tx.try_send(addr);
                                                client_waker.wake();
                                            }
                                        }
                                        break;
                                    }
                                    Ok(n) => {
                                        parser.push_bytes(&buf[..n]);
                                        let packets = parser.parse_packets();
                                        let mut emitted = false;
                                        for pkt in packets {
                                            match pkt {
                                                Ok(packet) => {
                                                    let _ = client_event_tx.try_send(
                                                        ServerEvent::PacketReceived {
                                                            from: addr,
                                                            packet,
                                                        },
                                                    );
                                                }
                                                Err(e) => {
                                                    let _ = client_event_tx.try_send(
                                                        ServerEvent::Error(format!(
                                                            "[控制通道 {}] {}",
                                                            addr.ip(),
                                                            e
                                                        )),
                                                    );
                                                }
                                            }
                                            emitted = true;
                                        }
                                        if emitted {
                                            client_waker.wake();
                                        }
                                    }
                                    Err(ref e)
                                        if e.kind() == ErrorKind::WouldBlock
                                            || e.kind() == ErrorKind::TimedOut
                                            || e.kind() == ErrorKind::Interrupted =>
                                    {
                                        continue;
                                    }
                                    Err(_) => {
                                        if !client_stop.load(Ordering::SeqCst) {
                                            let removed = client_map
                                                .lock()
                                                .map(|mut m| m.remove(&addr).is_some())
                                                .unwrap_or(false);
                                            if removed {
                                                let _ = client_event_tx
                                                    .try_send(ServerEvent::ClientDisconnected(addr));
                                                let _ = client_disconnect_tx.try_send(addr);
                                                client_waker.wake();
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        });
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(e) => {
                        let _ = event_tx
                            .try_send(ServerEvent::Error(format!("控制通道监听异常: {}", e)));
                        waker.wake();
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });

        // 1.1 启动独立心跳保活线程，确保窗口最小化/停止重绘时仍按时广播心跳
        let hb_stop = new_stop;
        let hb_enabled = Arc::clone(&self.auto_heartbeat_flag);
        let hb_interval = Arc::clone(&self.heartbeat_interval_atomic);
        let hb_sent_cnt = Arc::clone(&self.heartbeat_sent_atomic);
        let hb_last_sent = Arc::clone(&self.last_heartbeat_sent_shared);
        let hb_clients = Arc::clone(&self.clients);
        let hb_builder = Arc::clone(&self.builder);
        let hb_event_tx = self.event_tx.clone();
        let hb_waker = self.waker.clone();

        std::thread::spawn(move || {
            while !hb_stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
                if hb_stop.load(Ordering::SeqCst) || !hb_enabled.load(Ordering::SeqCst) {
                    continue;
                }

                let interval_secs = hb_interval.load(Ordering::SeqCst).max(1);
                let should_send = hb_last_sent
                    .lock()
                    .map(|g| match *g {
                        Some(t) => t.elapsed() >= Duration::from_secs(interval_secs),
                        None => true,
                    })
                    .unwrap_or(false);
                if !should_send {
                    continue;
                }

                let sent_count = {
                    let clients = match hb_clients.lock() {
                        Ok(c) => c,
                        Err(_) => continue,
                    };
                    if clients.is_empty() {
                        0
                    } else {
                        let frame = match hb_builder.lock() {
                            Ok(mut b) => b.build_heartbeat(),
                            Err(_) => continue,
                        };
                        let count = clients.len();
                        for session in clients.values() {
                            let _ = session.send(frame.clone());
                        }
                        count
                    }
                };

                if sent_count > 0 {
                    if let Ok(mut g) = hb_last_sent.lock() {
                        *g = Some(Instant::now());
                    }
                    hb_sent_cnt.fetch_add(sent_count as u64, Ordering::SeqCst);
                    let _ = hb_event_tx.try_send(ServerEvent::Sent {
                        target_desc: format!("全量广播 (共 {} 台设备)", sent_count),
                        desc: "广播心跳维持包 (MCUCOM_MSG_HEART_BEAT)".to_string(),
                    });
                    hb_waker.wake();
                }
            }
        });

        // 2. 启动通道 1：图片/文件接收服务 (PORT + 1)
        if let Err(err) = self.file_channel.start(base_port + 1) {
            self.stop_internal(false);
            let _ = self.event_tx.try_send(ServerEvent::Error(err));
            self.waker.wake();
            return;
        }

        // 3. 启动通道 2：裸视频流接收服务 (PORT + 2)
        if let Err(err) = self.video_channel.start(base_port + 2) {
            self.stop_internal(false);
            let _ = self.event_tx.try_send(ServerEvent::Error(err));
            self.waker.wake();
            return;
        }

        let _ = self.event_tx.try_send(ServerEvent::Started(base_port));
        self.waker.wake();
    }

    /// 停止所有通道服务
    pub fn stop(&mut self) {
        self.stop_internal(true);
    }

    fn stop_internal(&mut self, emit_event: bool) {
        if !self.is_running {
            return;
        }

        self.stop_signal.store(true, Ordering::SeqCst);
        self.is_running = false;

        // clear() 会触发每个 ClientSession::drop() -> shutdown(Shutdown::Both) 唤醒读线程
        if let Ok(mut map) = self.clients.lock() {
            map.clear();
        }
        self.device_meta.clear();
        self.latest_pictures_by_ip.clear();
        self.picture_seq_by_ip.clear();

        self.selected_client = None;
        self.rtmp_target_device = None;
        self.rtmp_last_error = None;
        self.latest_video_frame = None;
        self.latest_rtmp_frame = None;
        self.video_frame_seq = 0;
        self.selected_video_peer_id = 0;
        self.rtmp_frame_seq = 0;
        self.last_heartbeat_sent_time = None;
        if let Ok(mut g) = self.last_heartbeat_sent_shared.lock() {
            *g = None;
        }
        self.last_heartbeat_rtt_ms = None;

        // 停止子通道
        self.file_channel.stop();
        self.video_channel.stop();
        for mut puller in self.rtmp_pullers.drain().map(|(_, p)| p) {
            puller.stop();
        }
        self.rtmp_urls_by_ip.clear();
        self.rtmp_states_by_ip.clear();
        self.rtmp_frames_by_ip.clear();
        self.rtmp_pulling = false;
        self.rtmp_connected = false;

        if emit_event {
            let _ = self.event_tx.try_send(ServerEvent::Stopped);
            self.waker.wake();
        }
    }

    /// 轮询处理三大通道事件并同步后台心跳状态
    pub fn poll(&mut self) -> Vec<ServerEvent> {
        // 1. 处理控制通道写端/读端上报的掉线通知
        while let Ok(addr) = self.disconnect_rx.try_recv() {
            self.device_meta.remove(&addr);
            if let Ok(mut map) = self.clients.lock() {
                if map.remove(&addr).is_some() {
                    let _ = self.event_tx.try_send(ServerEvent::ClientDisconnected(addr));
                }
            }
            if self.selected_client == Some(addr) {
                self.selected_client = None;
            }
        }

        // 2. 同步后台心跳线程配置与计数
        self.auto_heartbeat_flag
            .store(self.auto_heartbeat, Ordering::SeqCst);
        self.heartbeat_interval_atomic
            .store(self.heartbeat_interval_secs.max(1), Ordering::SeqCst);
        self.heartbeat_sent_count = self.heartbeat_sent_atomic.load(Ordering::SeqCst);
        if let Ok(g) = self.last_heartbeat_sent_shared.lock() {
            self.last_heartbeat_sent_time = *g;
        }

        // 3. 收集控制通道事件并捕获心跳应答
        let mut events = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            match evt {
                ServerEvent::ClientDisconnected(addr) => {
                    self.device_meta.remove(&addr);
                    events.push(ServerEvent::ClientDisconnected(addr));
                }
                ServerEvent::PacketReceived { from, packet } => {
                    if packet.msg_type == MCUCOM_MSG_HEART_BEAT_RESP
                        || packet.msg_type == MCUCOM_MSG_HEART_BEAT
                    {
                        self.heartbeat_recv_count += 1;
                        let rtt = self
                            .last_heartbeat_sent_time
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(0);
                        self.last_heartbeat_rtt_ms = Some(rtt);
                        let info = HeartbeatInfo::parse(&packet.raw_data);
                        if let Some(ref inf) = info {
                            self.latest_heartbeat_info = Some(inf.clone());
                        }
                        let meta = self.device_meta.entry(from).or_default();
                        meta.last_rtt_ms = Some(rtt);
                        meta.last_heartbeat_at = Some(Instant::now());
                        if let Some(ref inf) = info {
                            meta.heartbeat_info = Some(inf.clone());
                        }
                        events.push(ServerEvent::HeartbeatAck {
                            from,
                            rtt_ms: rtt,
                            info,
                        });
                    } else if packet.msg_type == MCUCOM_MSG_CMD_RESP {
                        match packet.cmd_type {
                            MSG_VERSION_RESP => {
                                self.last_reported_version = Some(packet.data_str.clone());
                                self.device_meta.entry(from).or_default().firmware_version =
                                    Some(packet.data_str.clone());
                                events.push(ServerEvent::Sent {
                                    target_desc: from.to_string(),
                                    desc: format!("收到固件版本应答 [0x1A]: {}", packet.data_str),
                                });
                            }
                            MSG_OTA_RESP => {
                                let msg = format!("FTP OTA: {}", packet.data_str);
                                self.last_ota_status = Some(msg.clone());
                                self.device_meta.entry(from).or_default().last_ota_status =
                                    Some(msg);
                                events.push(ServerEvent::Sent {
                                    target_desc: from.to_string(),
                                    desc: format!("收到 FTP OTA 升级应答 [0x18]: {}", packet.data_str),
                                });
                            }
                            MSG_HTTP_OTA_RESP => {
                                let msg = format!("HTTP OTA: {}", packet.data_str);
                                self.last_ota_status = Some(msg.clone());
                                self.device_meta.entry(from).or_default().last_ota_status =
                                    Some(msg);
                                events.push(ServerEvent::Sent {
                                    target_desc: from.to_string(),
                                    desc: format!("收到 HTTP OTA 升级应答 [0x2C]: {}", packet.data_str),
                                });
                            }
                            _ => {
                                events.push(ServerEvent::PacketReceived { from, packet });
                            }
                        }
                    } else {
                        events.push(ServerEvent::PacketReceived { from, packet });
                    }
                }
                _ => events.push(evt),
            }
        }

        // 4. 轮询通道 1 (图片文件通道)：事件队列仅传元数据，完整 JPEG 从单槽位拉取
        for fevt in self.file_channel.poll_events() {
            match fevt {
                FileChannelEvent::PictureReceived(pic) => {
                    events.push(ServerEvent::PictureReceived(pic));
                }
                FileChannelEvent::Error(err) => {
                    events.push(ServerEvent::Error(format!("[文件通道] {}", err)));
                }
                FileChannelEvent::ClientConnected(addr) => {
                    events.push(ServerEvent::Sent {
                        target_desc: format!("{}", addr),
                        desc: "图片通道设备已接入".to_string(),
                    });
                }
                _ => {}
            }
        }
        if let Some((seq, pic)) = self.file_channel.latest_picture_since(self.picture_seq) {
            self.picture_seq = seq;
            // 按 IP 归档时仅保留轻量元数据/JPEG，避免 10+ 台设备常驻多份 RGBA 像素
            let mut lite = pic.clone();
            lite.decoded_image = None;
            let pic_ip = pic.from_addr.ip();
            self.latest_pictures_by_ip.insert(pic_ip, lite);
            self.picture_seq_by_ip.insert(pic_ip, seq);
            self.latest_picture = Some(pic);
        }

        // 5. 轮询通道 2 (裸视频流通道：多设备隔离 + 按需多路解码池 + 0ms 快照秒切)
        let cur_peer_id = self
            .video_channel
            .selected_peer()
            .map(|(id, _)| id)
            .unwrap_or(0);
        if cur_peer_id != self.selected_video_peer_id {
            self.selected_video_peer_id = cur_peer_id;
            match self.video_channel.snapshot_for_selected() {
                Some((seq, frame)) => {
                    self.video_frame_seq = seq;
                    self.latest_video_frame = Some(frame);
                }
                None => {
                    self.video_frame_seq = 0;
                    self.latest_video_frame = None;
                }
            }
        }
        self.video_stats = self.video_channel.get_stats();
        for vevt in self.video_channel.poll_events() {
            match vevt {
                VideoChannelEvent::Error(err) => {
                    events.push(ServerEvent::Error(format!("[视频通道] {}", err)));
                }
                VideoChannelEvent::ClientConnected(addr) => {
                    events.push(ServerEvent::Sent {
                        target_desc: format!("{}", addr),
                        desc: "视频通道设备已接入".to_string(),
                    });
                }
                VideoChannelEvent::ClientDisconnected(addr) => {
                    events.push(ServerEvent::Sent {
                        target_desc: format!("{}", addr),
                        desc: "视频通道设备已断开".to_string(),
                    });
                }
                _ => {}
            }
        }
        // 画面帧直接从单帧槽位取最新一帧，不经过事件队列，避免界面停顿时队列无限堆积
        if let Some((seq, frame)) = self.video_channel.latest_frame_since(self.video_frame_seq) {
            self.video_frame_seq = seq;
            self.latest_video_frame = Some(frame);
        }
        if !self.video_stats.is_streaming {
            self.latest_video_frame = None;
        }

        // 5.1 轮询全部设备的 RTMP 拉流状态与事件，并按焦点设备同步兼容汇总字段
        let rtmp_ips: Vec<std::net::IpAddr> = self.rtmp_pullers.keys().copied().collect();
        for ip in rtmp_ips {
            if let Some(puller) = self.rtmp_pullers.get(&ip) {
                for revt in puller.poll_events() {
                    match revt {
                        RtmpPullEvent::Started(url) => {
                            events.push(ServerEvent::Sent {
                                target_desc: format!("本机 RTMP 拉流 ({})", ip),
                                desc: format!("开始拉取 RTMP 流: {}", url),
                            });
                        }
                        RtmpPullEvent::FirstFrame => {
                            events.push(ServerEvent::Sent {
                                target_desc: format!("本机 RTMP 拉流 ({})", ip),
                                desc: "RTMP 拉流已收到首帧画面".to_string(),
                            });
                        }
                        RtmpPullEvent::Status(msg) => {
                            events.push(ServerEvent::Sent {
                                target_desc: format!("本机 RTMP 拉流 ({})", ip),
                                desc: msg,
                            });
                        }
                        RtmpPullEvent::Stopped => {
                            events.push(ServerEvent::Sent {
                                target_desc: format!("本机 RTMP 拉流 ({})", ip),
                                desc: "RTMP 拉流已停止".to_string(),
                            });
                        }
                        RtmpPullEvent::Error(err) => {
                            events.push(ServerEvent::Error(format!("[RTMP拉流 {}] {}", ip, err)));
                        }
                    }
                }
                let st = puller.state();
                let pull_url = self.rtmp_urls_by_ip.get(&ip).cloned().unwrap_or_default();
                let prev_seq = self
                    .rtmp_states_by_ip
                    .get(&ip)
                    .map(|s| s.frame_seq)
                    .unwrap_or(0);
                if st.frame_seq != prev_seq {
                    if let Some(frame) = puller.get_frame() {
                        self.rtmp_frames_by_ip.insert(ip, (st.frame_seq, frame));
                    } else {
                        self.rtmp_frames_by_ip.remove(&ip);
                    }
                }
                if !st.is_pulling || (!st.connected && st.frame_seq == 0) {
                    self.rtmp_frames_by_ip.remove(&ip);
                }
                self.rtmp_states_by_ip.insert(
                    ip,
                    RtmpStreamInfo {
                        ip,
                        pull_url,
                        is_pulling: st.is_pulling,
                        connected: st.connected,
                        last_error: st.last_error,
                        frame_seq: st.frame_seq,
                    },
                );
            }
        }

        // 6. 校准选中客户端与焦点设备 RTMP 汇总状态
        let active = self.connected_clients();
        if let Some(target) = self.selected_client {
            if !active.contains(&target) {
                self.selected_client = active.first().cloned();
            }
        } else if !active.is_empty() {
            self.selected_client = active.first().cloned();
        }
        if let Some(rtmp_dev) = self.rtmp_target_device {
            if !active.contains(&rtmp_dev) {
                self.rtmp_target_device = None;
            }
        }

        let focused_ip = self.selected_client.map(|a| a.ip());
        if let Some(fip) = focused_ip {
            if let Some(info) = self.rtmp_states_by_ip.get(&fip) {
                self.rtmp_pulling = info.is_pulling;
                self.rtmp_connected = info.connected;
                self.rtmp_last_error = info.last_error.clone();
                if let Some((seq, frame)) = self.rtmp_frames_by_ip.get(&fip) {
                    self.rtmp_frame_seq = *seq;
                    self.latest_rtmp_frame = Some(Arc::clone(frame));
                } else {
                    self.rtmp_frame_seq = 0;
                    self.latest_rtmp_frame = None;
                }
            } else {
                self.rtmp_pulling = false;
                self.rtmp_connected = false;
                self.rtmp_last_error = None;
                self.rtmp_frame_seq = 0;
                self.latest_rtmp_frame = None;
            }
        } else {
            self.rtmp_pulling = false;
            self.rtmp_connected = false;
            self.rtmp_last_error = None;
            self.rtmp_frame_seq = 0;
            self.latest_rtmp_frame = None;
        }

        events
    }

    /// 向指定单个控制客户端下发业务指令
    fn send_command_to_target(
        &mut self,
        target_addr: SocketAddr,
        cmd_type: u16,
        cmd_data: &str,
        desc: &str,
    ) -> bool {
        if !self.is_running {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error("服务端未启动，无法下发指令".to_string()));
            self.waker.wake();
            return false;
        }
        let frame = match self.builder.lock() {
            Ok(mut b) => b.build(cmd_type, cmd_data),
            Err(_) => return false,
        };
        let clients = match self.clients.lock() {
            Ok(c) => c,
            Err(_) => return false,
        };
        if let Some(session) = clients.get(&target_addr) {
            if let Err(e) = session.send(frame) {
                let _ = self.event_tx.try_send(ServerEvent::Error(format!(
                    "向 {} 发送失败: {}",
                    target_addr, e
                )));
                self.waker.wake();
                false
            } else {
                let _ = self.event_tx.try_send(ServerEvent::Sent {
                    target_desc: format!("单播 -> {}", target_addr),
                    desc: desc.to_string(),
                });
                self.waker.wake();
                true
            }
        } else {
            let _ = self.event_tx.try_send(ServerEvent::Error(format!(
                "目标设备 {} 已离线",
                target_addr
            )));
            self.waker.wake();
            false
        }
    }

    /// 按当前分发模式向每个目标设备分别构造独立 payload（用于抓图/录像防重名覆盖）
    fn send_command_per_device(
        &mut self,
        desc: &str,
        mut build_payload: impl FnMut(SocketAddr) -> (u16, String),
    ) {
        if !self.is_running {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error("服务端未启动，无法下发指令".to_string()));
            self.waker.wake();
            return;
        }

        let targets: Vec<SocketAddr> = match self.send_mode {
            SendMode::Broadcast => self.connected_clients(),
            SendMode::Unicast => self.selected_client.into_iter().collect(),
        };
        if targets.is_empty() {
            let msg = match self.send_mode {
                SendMode::Broadcast => "当前无任何控制客户端连入服务端",
                SendMode::Unicast => "单播模式下未选择目标设备",
            };
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error(msg.to_string()));
            self.waker.wake();
            return;
        }

        let mut sent = 0usize;
        for addr in targets {
            let (cmd_type, payload) = build_payload(addr);
            if self.send_command_to_target(addr, cmd_type, &payload, desc) {
                sent += 1;
            }
        }
        if sent > 1 {
            let _ = self.event_tx.try_send(ServerEvent::Sent {
                target_desc: format!("已分别为 {} 台设备生成独立指令", sent),
                desc: desc.to_string(),
            });
            self.waker.wake();
        }
    }

    /// 发送业务指令 (支持广播或单播)
    pub fn send_command(&mut self, cmd_type: u16, cmd_data: &str, desc: &str) {
        if !self.is_running {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error("服务端未启动，无法下发指令".to_string()));
            return;
        }

        let frame = match self.builder.lock() {
            Ok(mut b) => b.build(cmd_type, cmd_data),
            Err(_) => return,
        };
        let clients = match self.clients.lock() {
            Ok(c) => c,
            Err(_) => return,
        };

        if clients.is_empty() {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error("当前无任何控制客户端连入服务端".to_string()));
            return;
        }

        match self.send_mode {
            SendMode::Broadcast => {
                let count = clients.len();
                for session in clients.values() {
                    let _ = session.send(frame.clone());
                }
                let _ = self.event_tx.try_send(ServerEvent::Sent {
                    target_desc: format!("全量广播 (共 {} 台设备)", count),
                    desc: desc.to_string(),
                });
            }
            SendMode::Unicast => {
                if let Some(target_addr) = self.selected_client {
                    if let Some(session) = clients.get(&target_addr) {
                        if let Err(e) = session.send(frame) {
                            let _ = self.event_tx.try_send(ServerEvent::Error(format!(
                                "向 {} 发送失败: {}",
                                target_addr, e
                            )));
                        } else {
                            let _ = self.event_tx.try_send(ServerEvent::Sent {
                                target_desc: format!("单播 -> {}", target_addr),
                                desc: desc.to_string(),
                            });
                        }
                    } else {
                        let _ = self.event_tx.try_send(ServerEvent::Error(format!(
                            "目标设备 {} 已离线",
                            target_addr
                        )));
                    }
                } else {
                    let _ = self
                        .event_tx
                        .try_send(ServerEvent::Error("单播模式下未选择目标设备".to_string()));
                }
            }
        }
    }

    // ─── 核心功能：心跳广播维持 ──────────────────────────────────

    /// 手动立即下发/广播心跳 (维持 630 存活)
    pub fn send_heartbeat(&mut self) {
        if !self.is_running {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error("服务端未启动，无法广播心跳".to_string()));
            return;
        }
        self.send_heartbeat_internal();
    }

    fn send_heartbeat_internal(&mut self) {
        let frame = match self.builder.lock() {
            Ok(mut b) => b.build_heartbeat(),
            Err(_) => return,
        };
        let clients = match self.clients.lock() {
            Ok(c) => c,
            Err(_) => return,
        };

        if clients.is_empty() {
            return;
        }

        let count = clients.len();
        for session in clients.values() {
            let _ = session.send(frame.clone());
        }

        let now = Instant::now();
        self.last_heartbeat_sent_time = Some(now);
        if let Ok(mut g) = self.last_heartbeat_sent_shared.lock() {
            *g = Some(now);
        }
        self.heartbeat_sent_count =
            self.heartbeat_sent_atomic.fetch_add(count as u64, Ordering::SeqCst) + count as u64;
        let _ = self.event_tx.try_send(ServerEvent::Sent {
            target_desc: format!("全量广播 (共 {} 台设备)", count),
            desc: "广播心跳维持包 (MCUCOM_MSG_HEART_BEAT)".to_string(),
        });
    }

    // ─── 核心功能：视频流开关与录像控制 ─────────────────────────

    /// 下发协议指令：开启 630 向上推视频流 (触发 set_gb_push_upper(1))
    pub fn cmd_start_send_video(&mut self) {
        self.send_command(MSG_RECORD_ON, "1", "下发开启视频流传输 (MSG_RECORD_ON)");
    }

    /// 下发协议指令：关闭 630 向上推视频流 (触发 set_gb_push_upper(0))
    pub fn cmd_stop_send_video(&mut self) {
        self.send_command(MSG_RECORD_OFF, "0", "下发关闭视频流传输 (MSG_RECORD_OFF)");
    }

    /// 切换服务端本地视频录像开关 (.h264 / .h265 原始文件落盘)
    pub fn toggle_video_record(&mut self) -> Result<Option<PathBuf>, String> {
        if self.video_channel.recording_target().is_some() {
            self.video_channel.stop_record();
            self.video_stats.is_recording = false;
            let _ = self.event_tx.try_send(ServerEvent::Sent {
                target_desc: "本地录像".to_string(),
                desc: "已停止视频流录像".to_string(),
            });
            self.waker.wake();
            Ok(None)
        } else {
            match self.video_channel.start_record() {
                Ok(path) => {
                    self.video_stats.is_recording = true;
                    let _ = self.event_tx.try_send(ServerEvent::Sent {
                        target_desc: "本地录像".to_string(),
                        desc: format!("开始录制视频流: {}", path.display()),
                    });
                    self.waker.wake();
                    Ok(Some(path))
                }
                Err(e) => {
                    let _ = self.event_tx.try_send(ServerEvent::Error(e.clone()));
                    self.waker.wake();
                    Err(e)
                }
            }
        }
    }

    /// 别名：切换视频流录制
    pub fn toggle_video_recording(&mut self) -> Result<Option<PathBuf>, String> {
        self.toggle_video_record()
    }

    // ─── 其他业务控制函数 ──────────────────────────────────────

    pub fn cmd_start_rtmp(&mut self) {
        let base_cfg = self.rtmp_url.trim().to_string();
        let active = self.connected_clients();
        if active.is_empty() {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error("当前无任何控制客户端连入服务端".to_string()));
            self.waker.wake();
            return;
        }

        let targets: Vec<SocketAddr> = match self.send_mode {
            SendMode::Broadcast => active.clone(),
            SendMode::Unicast => self
                .selected_client
                .filter(|a| active.contains(a))
                .or_else(|| active.first().copied())
                .into_iter()
                .collect(),
        };
        if targets.is_empty() {
            return;
        }

        let need_suffix = targets.len() > 1;
        let has_dup_ip = {
            let mut seen = std::collections::HashSet::new();
            targets.iter().any(|a| !seen.insert(a.ip()))
        };
        let total_after_start = {
            let mut ips: std::collections::HashSet<_> = self
                .rtmp_states_by_ip
                .iter()
                .filter(|(_, s)| s.is_pulling)
                .map(|(ip, _)| *ip)
                .collect();
            for t in &targets {
                ips.insert(t.ip());
            }
            ips.len()
        };
        let (pull_w, pull_h) = if total_after_start > 1 {
            (480, 270)
        } else {
            (960, 540)
        };

        for addr in targets {
            let ip = addr.ip();
            let base_pull = extract_rtmp_pull_url(&base_cfg);
            let url_in_use_by_other = self
                .rtmp_urls_by_ip
                .iter()
                .any(|(other_ip, u)| *other_ip != ip && *u == base_pull);
            let suffix = if need_suffix || url_in_use_by_other {
                let s = if has_dup_ip {
                    addr.port().to_string()
                } else {
                    let ip_str = ip.to_string();
                    ip_str.rsplit('.').next().unwrap_or(&ip_str).to_string()
                };
                Some(s)
            } else {
                None
            };

            let dev_cfg = derive_device_rtmp_cfg(&base_cfg, suffix.as_deref());
            let pull_url = extract_rtmp_pull_url(&dev_cfg);
            let desc = if suffix.is_some() {
                format!("开启 RTMP 推流 (独立流 {})", pull_url)
            } else {
                "开启 RTMP 推流".to_string()
            };

            if self.send_command_to_target(addr, MSG_OPEN_RTMP_MODE, &dev_cfg, &desc) {
                self.rtmp_target_device = Some(addr);
            }

            if self.rtmp_auto_pull {
                let waker = self.waker.clone();
                let puller = self.rtmp_pullers.entry(ip).or_insert_with(|| {
                    let mut p = RtmpPullController::new();
                    p.set_waker(waker);
                    p
                });
                self.rtmp_urls_by_ip.insert(ip, pull_url.clone());
                match puller.start_with_size(&pull_url, pull_w, pull_h) {
                    Ok(()) => {
                        self.rtmp_states_by_ip.insert(
                            ip,
                            RtmpStreamInfo {
                                ip,
                                pull_url,
                                is_pulling: true,
                                connected: false,
                                last_error: None,
                                frame_seq: 0,
                            },
                        );
                        self.rtmp_frames_by_ip.remove(&ip);
                    }
                    Err(err) => {
                        let _ = self.event_tx.try_send(ServerEvent::Error(format!(
                            "[RTMP拉流 {}] 启动失败: {}",
                            ip, err
                        )));
                        self.waker.wake();
                    }
                }
            } else if let Some(puller) = self.rtmp_pullers.get_mut(&ip) {
                puller.stop();
                self.rtmp_frames_by_ip.remove(&ip);
                self.rtmp_states_by_ip.remove(&ip);
            }
        }
    }

    pub fn cmd_stop_rtmp(&mut self) {
        match self.send_mode {
            SendMode::Broadcast => {
                self.send_command(MSG_CLOSE_RTMP_MODE, "0", "停止 RTMP 推流");
                for puller in self.rtmp_pullers.values_mut() {
                    puller.stop();
                }
                self.rtmp_urls_by_ip.clear();
                self.rtmp_states_by_ip.clear();
                self.rtmp_frames_by_ip.clear();
                self.rtmp_target_device = None;
            }
            SendMode::Unicast => {
                let target = self
                    .selected_client
                    .or(self.rtmp_target_device);
                if let Some(addr) = target {
                    let ip = addr.ip();
                    if self.connected_clients().contains(&addr) {
                        self.send_command_to_target(
                            addr,
                            MSG_CLOSE_RTMP_MODE,
                            "0",
                            "停止 RTMP 推流",
                        );
                    }
                    if let Some(puller) = self.rtmp_pullers.get_mut(&ip) {
                        puller.stop();
                    }
                    self.rtmp_urls_by_ip.remove(&ip);
                    self.rtmp_states_by_ip.remove(&ip);
                    self.rtmp_frames_by_ip.remove(&ip);
                    if self.rtmp_target_device == Some(addr) {
                        self.rtmp_target_device = None;
                    }
                }
            }
        }
        self.rtmp_pulling = false;
        self.rtmp_connected = false;
        self.rtmp_last_error = None;
        self.latest_rtmp_frame = None;
        self.rtmp_frame_seq = 0;
    }

    /// 通道 1 抓拍图片序号 (供 UI 纹理缓存判断是否有新图，避免同名覆盖不刷新)
    pub fn picture_seq(&self) -> u64 {
        self.picture_seq
    }

    /// 指定设备 IP 的最新抓拍图片序号（供 UI 宫格按设备懒解码与缓存纹理）
    pub fn picture_seq_for_ip(&self, ip: std::net::IpAddr) -> u64 {
        self.picture_seq_by_ip.get(&ip).copied().unwrap_or(0)
    }

    /// RTMP 帧序号 (供 UI 纹理缓存判断是否有新帧)
    pub fn rtmp_frame_seq(&self) -> u64 {
        self.rtmp_frame_seq
    }

    /// 通道 2 解码帧序号 (供 UI 纹理缓存判断是否有新帧)
    pub fn video_frame_seq(&self) -> u64 {
        self.video_frame_seq
    }

    /// 当前正在拉取的 RTMP 地址 (从输入框参数中剥离模式前缀)
    pub fn rtmp_pull_url(&self) -> String {
        extract_rtmp_pull_url(self.rtmp_url.trim())
    }

    pub fn cmd_start_gb(&mut self) {
        let cfg = self.gb28181_cfg.trim().to_string();
        self.send_command(MSG_CONFIG_28181, &cfg, "开启/配置国标 GB28181");
    }

    pub fn cmd_stop_gb(&mut self) {
        self.send_command(
            MSG_CONFIG_28181_RESP,
            "1,1,1,1,1,1,1,1,1,1,1,1",
            "关闭国标 GB28181",
        );
    }

    pub fn cmd_capture_picture(&mut self) {
        let base_cfg = self.ftp_pic_cfg.trim().to_string();
        let mut seq = self.pic_seq;
        self.send_command_per_device("下发远程抓拍照片 (FTP)", move |_| {
            seq = seq.wrapping_add(1);
            let cfg = if let Some((prefix, _)) = base_cfg.rsplit_once('_') {
                format!("{}_{:04}.jpg", prefix, seq)
            } else {
                format!("{}_{:04}.jpg", base_cfg, seq)
            };
            (MSG_REMOTE_CAPTRUE, cfg)
        });
        self.pic_seq = seq;
    }

    pub fn cmd_capture_video(&mut self) {
        let base_cfg = self.ftp_video_cfg.trim().to_string();
        let mut seq = self.video_seq;
        self.send_command_per_device("下发远程录制视频 (FTP)", move |_| {
            seq = seq.wrapping_add(1);
            let cfg = if let Some((prefix, _)) = base_cfg.rsplit_once('_') {
                format!("{}_{:04}.h264", prefix, seq)
            } else {
                format!("{}_{:04}.h264", base_cfg, seq)
            };
            (MSG_VIDEOTAPE, cfg)
        });
        self.video_seq = seq;
    }

    pub fn cmd_start_record(&mut self) {
        self.send_command(MSG_VIDEO_ON, "1", "开启本地TF录像");
    }

    pub fn cmd_stop_record(&mut self) {
        self.send_command(MSG_VIDEO_OFF, "0", "停止本地TF录像");
    }

    pub fn cmd_start_ai(&mut self) {
        self.send_command(MSG_SET_AI_DETECT, "1", "开启 AI 检测算法");
    }

    pub fn cmd_stop_ai(&mut self) {
        self.send_command(MSG_SET_AI_DETECT, "0", "关闭 AI 检测算法");
    }

    pub fn cmd_http_capture_jpg(&mut self) {
        let base_str = self.http_upload_url.trim().to_string();
        let mut seq = self.pic_seq;
        self.send_command_per_device("HTTP 远程抓图上传", move |_| {
            let url = if base_str.contains("_1C") && base_str.ends_with(".jpg") {
                let cur = seq;
                seq = seq.wrapping_add(1);
                if let Some(prefix_idx) = base_str.rfind("_1C") {
                    format!("{}_1C{:02}.jpg", &base_str[..prefix_idx], cur)
                } else {
                    base_str.clone()
                }
            } else {
                base_str.clone()
            };
            (MSG_HTTP_REMOTE_CAPTRUE, url)
        });
        self.pic_seq = seq;
    }

    pub fn cmd_http_capture_video(&mut self) {
        let base_str = self.http_upload_url.trim().to_string();
        let mut seq = self.video_seq;
        self.send_command_per_device("HTTP 远程拍视频上传", move |_| {
            let url = if base_str.contains("V1_") {
                base_str.clone()
            } else {
                let cur = seq;
                seq = seq.wrapping_add(1);
                let domain = if let Some(comma_pos) = base_str.find(',') {
                    &base_str[..comma_pos]
                } else {
                    "219.134.62.202:5432/hhdwebSitApi"
                };
                format!(
                    "{},8,V1_386074497651_0010_2602220703{:02}_003C.h264",
                    domain, cur
                )
            };
            (MSG_HTTP_VIDEOTAPE, url)
        });
        self.video_seq = seq;
    }

    /// Cmd 6: 下发远程 FTP OTA 升级
    pub fn cmd_ftp_ota(&mut self) {
        let cfg = self.ftp_ota_cfg.trim().to_string();
        self.send_command(MSG_OTA, &cfg, "下发 FTP OTA 固件升级 (Cmd 6)");
    }

    /// Cmd 14: 下发远程 HTTP OTA 升级
    pub fn cmd_http_ota(&mut self) {
        let cfg = self.http_ota_cfg.trim().to_string();
        self.send_command(MSG_HTTP_OTA, &cfg, "下发 HTTP OTA 固件升级 (Cmd 14)");
    }

    /// 查询固件版本号 (MSG_VERSION 0x19)
    pub fn cmd_query_version(&mut self) {
        self.send_command(MSG_VERSION, "0", "查询设备固件版本号 (Cmd 25)");
    }

    /// 设置视频编码模式 (None 为自适应探测, Some 为手动强制)
    pub fn set_video_forced_codec(&mut self, codec: Option<VideoCodec>) {
        self.video_channel.set_forced_codec(codec);
    }

    /// 启动外部 FFplay 独立窗口进行实时原画监看 (低延迟管道直通)
    pub fn launch_live_ffplay(&mut self) -> Result<(), String> {
        match self.video_channel.launch_live_ffplay() {
            Ok(()) => {
                let _ = self.event_tx.try_send(ServerEvent::Sent {
                    target_desc: "FFplay".to_string(),
                    desc: "已启动 FFplay 实时原画监看窗口".to_string(),
                });
                Ok(())
            }
            Err(e) => {
                let _ = self.event_tx.try_send(ServerEvent::Error(e.clone()));
                Err(e)
            }
        }
    }

    /// 调用系统 ffplay 播放最近录制完成或正在录制的视频流文件
    pub fn play_latest_recording(&self) -> Result<(), String> {
        let path = if let Some(ref p) = self.video_stats.record_path {
            p.clone()
        } else {
            // 搜索 captures 目录中最新的视频文件
            let dir = std::path::Path::new("captures");
            let mut latest: Option<(std::path::PathBuf, std::time::SystemTime)> = None;
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
                    if ext == "h264" || ext == "h265" || ext == "264" || ext == "hevc" {
                        if let Ok(meta) = entry.metadata() {
                            if let Ok(modified) = meta.modified() {
                                if latest.as_ref().map_or(true, |(_, m)| modified > *m) {
                                    latest = Some((p, modified));
                                }
                            }
                        }
                    }
                }
            }
            match latest {
                Some((p, _)) => p,
                None => {
                    let msg = "未找到任何录像文件 (.h264 / .h265)".to_string();
                    let _ = self.event_tx.try_send(ServerEvent::Error(msg.clone()));
                    return Err(msg);
                }
            }
        };

        let mut cmd = media_command("ffplay", true);
        cmd.args(["-autoexit", path.to_str().unwrap_or("")]);
        match cmd.spawn() {
            Ok(_) => {
                let _ = self.event_tx.try_send(ServerEvent::Sent {
                    target_desc: "FFplay".to_string(),
                    desc: format!("正在回放录像: {}", path.display()),
                });
                Ok(())
            }
            Err(e) => {
                let msg = format!("启动 ffplay 失败: {}", e);
                let _ = self.event_tx.try_send(ServerEvent::Error(msg.clone()));
                Err(msg)
            }
        }
    }

    /// 打开本地 captures 抓拍与录像目录
    pub fn open_captures_dir(&self) {
        let dir = std::path::Path::new("captures");
        if let Err(e) = std::fs::create_dir_all(dir) {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error(format!("创建 captures 目录失败: {}", e)));
            return;
        }
        let opener = if cfg!(target_os = "windows") {
            "explorer"
        } else if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        if let Err(e) = std::process::Command::new(opener).arg(dir).spawn() {
            let _ = self
                .event_tx
                .try_send(ServerEvent::Error(format!("打开 captures 目录失败: {}", e)));
        }
    }
}

impl Drop for TcpServerController {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 为多设备 RTMP 推流生成互不冲突的独立流名（正确处理末尾 `/` 与 `?query`）
fn derive_device_rtmp_cfg(base_cfg: &str, suffix: Option<&str>) -> String {
    let s = base_cfg.trim();
    let Some(sfx) = suffix else {
        return s.to_string();
    };
    let (prefix, url_part) = if let Some(pos) = s.find("rtmp://").or_else(|| s.find("rtmps://")) {
        (&s[..pos], &s[pos..])
    } else {
        ("", s)
    };
    let (base_url, query) = match url_part.find('?') {
        Some(q) => (&url_part[..q], &url_part[q..]),
        None => (url_part, ""),
    };
    let trimmed = base_url.trim_end_matches('/');
    format!("{}{}_{}{}", prefix, trimmed, sfx, query)
}

/// 从 RTMP 指令参数中提取可交给 ffmpeg 的拉流地址
/// 例: "2,rtmp://vedio.hhdlink.online:1935/live/000000001332" -> "rtmp://..."
fn extract_rtmp_pull_url(raw: &str) -> String {
    let s = raw.trim();
    if let Some(pos) = s.find("rtmp://").or_else(|| s.find("rtmps://")) {
        return s[pos..].trim().to_string();
    }
    if let Some(pos) = s.find(',') {
        return s[pos + 1..].trim().to_string();
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::file_header::{calculate_crc32, FileHeader};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn test_three_channels_full_pipeline() {
        let mut server = TcpServerController::new();
        // 基准端口 29000 -> 控制: 29000, 图片: 29001, 视频: 29002
        server.listen_port = "29000".to_string();
        server.auto_heartbeat = false; // 测试时由代码精确触发
        server.start();

        std::thread::sleep(Duration::from_millis(60));
        assert!(server.is_running());

        // ── 1. 模拟 630 接入通道 0 (控制端口 29000) ──
        let mut cmd_client = TcpStream::connect("127.0.0.1:29000").unwrap();
        cmd_client.set_nonblocking(true).unwrap();

        std::thread::sleep(Duration::from_millis(50));
        let _ = server.poll();
        assert_eq!(server.connected_clients().len(), 1);

        // 测试下发心跳广播
        server.send_heartbeat();
        std::thread::sleep(Duration::from_millis(50));

        let mut cmd_buf = [0u8; 256];
        let n_cmd = cmd_client.read(&mut cmd_buf).unwrap();
        assert!(n_cmd >= 48); // 12 head + 36 data = 48 bytes
        assert_eq!(cmd_buf[0], 0xAA);
        assert_eq!(cmd_buf[1], 0x55);
        let msg_type = u16::from_le_bytes([cmd_buf[10], cmd_buf[11]]);
        assert_eq!(msg_type, MCUCOM_MSG_HEART_BEAT);

        // 模拟 630 回复心跳应答 MCUCOM_MSG_HEART_BEAT_RESP
        let mut resp_builder = PacketBuilder::new();
        let resp_frame = resp_builder.build_heartbeat_resp(1);
        cmd_client.write_all(&resp_frame).unwrap();

        std::thread::sleep(Duration::from_millis(50));
        let server_events = server.poll();
        let mut got_heartbeat_ack = false;
        for evt in server_events {
            if let ServerEvent::HeartbeatAck { .. } = evt {
                got_heartbeat_ack = true;
            }
        }
        assert!(got_heartbeat_ack, "服务端必须能够成功接收并解析心跳应答报文");
        assert_eq!(server.heartbeat_recv_count, 1);

        // 测试下发开启推流指令 (MSG_RECORD_ON)
        server.cmd_start_send_video();
        std::thread::sleep(Duration::from_millis(50));

        let n_cmd2 = cmd_client.read(&mut cmd_buf).unwrap();
        assert!(n_cmd2 > 0);

        // ── 2. 模拟 630 接入通道 1 (图片端口 29001) 上传车牌抓拍 ──
        let mut file_client = TcpStream::connect("127.0.0.1:29001").unwrap();

        // 构造虚拟图片数据
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];
        let fake_crc = calculate_crc32(&fake_jpeg);

        let mut h = FileHeader::default();
        h.magic = crate::protocol::constants::FILE_TRANSFER_MAGIC;
        h.file_size = fake_jpeg.len() as u64;
        h.crc32 = fake_crc;
        let test_fn = b"plate_01.jpg";
        h.filename[..test_fn.len()].copy_from_slice(test_fn);
        let test_res = "19 41 32 33 34 35 36".as_bytes();
        h.result[..test_res.len()].copy_from_slice(test_res);

        // 发送第 1 次 Header
        file_client.write_all(&h.to_bytes()).unwrap();

        // 接收服务端应答
        let mut ack_buf = [0u8; 232];
        file_client.read_exact(&mut ack_buf).unwrap();
        let ack = FileHeader::from_bytes(&ack_buf);
        assert_eq!(ack.file_status, 1);

        // 发送第 2 次确认 Header
        h.file_status = 1;
        file_client.write_all(&h.to_bytes()).unwrap();

        // 发送图片 Payload
        file_client.write_all(&fake_jpeg).unwrap();

        std::thread::sleep(Duration::from_millis(80));
        let events = server.poll();

        let mut pic_received = false;
        for evt in events {
            if let ServerEvent::PictureReceived(pic) = evt {
                assert_eq!(pic.result, "19 41 32 33 34 35 36");
                assert_eq!(pic.decoded_plate.text, "粤A12345");
                assert!(pic.decoded_plate.is_translated_from_indices);
                assert_eq!(pic.filename, "plate_01.jpg");
                pic_received = true;
            }
        }
        assert!(pic_received, "服务端必须成功接收并解析车牌抓拍图片与车牌文字");

        // ── 3. 模拟 630 接入通道 2 (视频端口 29002) 推送裸视频流 ──
        let mut video_client = TcpStream::connect("127.0.0.1:29002").unwrap();

        let fake_nalu = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F];
        for _ in 0..10 {
            video_client.write_all(&fake_nalu).unwrap();
        }

        std::thread::sleep(Duration::from_millis(600));
        let _ = server.poll();
        let stats = &server.video_stats;
        assert!(stats.total_bytes > 0);
        assert_eq!(stats.detected_codec, VideoCodec::H264);

        server.stop();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!server.is_running());
    }

    #[test]
    fn test_stop_closes_idle_connections_promptly() {
        let mut server = TcpServerController::new();
        server.listen_port = "29100".to_string();
        server.auto_heartbeat = false;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut c_ctrl = TcpStream::connect("127.0.0.1:29100").unwrap();
        let mut c_file = TcpStream::connect("127.0.0.1:29101").unwrap();
        let mut c_video = TcpStream::connect("127.0.0.1:29102").unwrap();
        for s in [&mut c_ctrl, &mut c_file, &mut c_video] {
            s.set_read_timeout(Some(Duration::from_millis(1500))).unwrap();
        }

        std::thread::sleep(Duration::from_millis(80));
        let t0 = Instant::now();
        server.stop();

        for (name, s) in [
            ("control", &mut c_ctrl),
            ("file", &mut c_file),
            ("video", &mut c_video),
        ] {
            let mut buf = [0u8; 16];
            match s.read(&mut buf) {
                Ok(0) => {}
                Err(ref e)
                    if e.kind() == ErrorKind::ConnectionReset
                        || e.kind() == ErrorKind::ConnectionAborted => {}
                other => panic!("{} 通道 stop() 后连接未及时关闭: {:?}", name, other),
            }
        }
        assert!(
            t0.elapsed() < Duration::from_millis(1200),
            "stop() 关闭空闲连接耗时过长: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn test_file_channel_rejects_oversized_header() {
        let mut server = TcpServerController::new();
        server.listen_port = "29200".to_string();
        server.auto_heartbeat = false;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut file_client = TcpStream::connect("127.0.0.1:29201").unwrap();
        file_client
            .set_read_timeout(Some(Duration::from_millis(1000)))
            .unwrap();

        let mut h = FileHeader::default();
        h.magic = crate::protocol::constants::FILE_TRANSFER_MAGIC;
        h.file_size = 64 * 1024 * 1024; // 超过 32MB 上限
        file_client.write_all(&h.to_bytes()).unwrap();

        let mut buf = [0u8; 232];
        match file_client.read(&mut buf) {
            Ok(0) => {}
            Err(ref e)
                if e.kind() == ErrorKind::ConnectionReset
                    || e.kind() == ErrorKind::ConnectionAborted => {}
            other => panic!("超大 file_size 包头应被拒绝并断开连接，实际: {:?}", other),
        }

        std::thread::sleep(Duration::from_millis(50));
        let events = server.poll();
        let saw_err = events
            .iter()
            .any(|e| matches!(e, ServerEvent::Error(msg) if msg.contains("非法文件大小")));
        assert!(saw_err, "应上报非法文件大小错误事件");

        server.stop();
    }

    #[test]
    fn test_start_rejects_port_overflow_and_rolls_back_on_conflict() {
        // 1. 基准端口 > 65533 应直接拒绝启动，不发生 u16 溢出
        let mut server = TcpServerController::new();
        server.listen_port = "65534".to_string();
        server.start();
        assert!(!server.is_running());
        let events = server.poll();
        assert!(events
            .iter()
            .any(|e| matches!(e, ServerEvent::Error(msg) if msg.contains("65533"))));

        // 2. 当 PORT+1 被占用时，start() 应回滚释放 PORT 并保持未运行状态
        let _occupier = TcpListener::bind("0.0.0.0:29301").unwrap();
        let mut server2 = TcpServerController::new();
        server2.listen_port = "29300".to_string();
        server2.auto_heartbeat = false;
        server2.start();
        assert!(!server2.is_running());
        std::thread::sleep(Duration::from_millis(100));
        // 回滚后 PORT 29300 应可立即重新绑定
        let rebound = TcpListener::bind("0.0.0.0:29300");
        assert!(rebound.is_ok(), "PORT+1 绑定失败后应回滚释放控制端口 29300");
    }

    #[test]
    fn test_online_devices_reports_ip_and_channel_flags() {
        let mut server = TcpServerController::new();
        server.listen_port = "29400".to_string();
        server.auto_heartbeat = false;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut c_ctrl = TcpStream::connect("127.0.0.1:29400").unwrap();
        let _c_file = TcpStream::connect("127.0.0.1:29401").unwrap();
        let _c_video = TcpStream::connect("127.0.0.1:29402").unwrap();
        std::thread::sleep(Duration::from_millis(100));

        // 模拟设备回复心跳应答
        let mut resp_builder = PacketBuilder::new();
        let resp_frame = resp_builder.build_heartbeat_resp(7);
        c_ctrl.write_all(&resp_frame).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let _ = server.poll();

        let devices = server.online_devices();
        assert_eq!(devices.len(), 1);
        let dev = &devices[0];
        assert_eq!(dev.addr.ip().to_string(), "127.0.0.1");
        assert!(dev.file_channel_online, "图片通道应标记在线");
        assert!(dev.video_channel_online, "视频通道应标记在线");
        assert!(dev.last_rtt_ms.is_some(), "收到心跳应答后应记录 RTT");

        server.stop();
        assert!(server.online_devices().is_empty());
    }

    #[test]
    fn test_multi_device_video_channel_isolated() {
        let mut server = TcpServerController::new();
        server.listen_port = "29500".to_string();
        server.auto_heartbeat = false;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut v1 = TcpStream::connect("127.0.0.1:29502").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let mut v2 = TcpStream::connect("127.0.0.1:29502").unwrap();
        std::thread::sleep(Duration::from_millis(80));

        let _ = server.poll();
        let peers = server.video_peers();
        assert_eq!(peers.len(), 2, "两条视频连接应和平共存、互不踢下线");
        let p1_id = peers[0].conn_id;
        let p2_id = peers[1].conn_id;
        assert!(peers[0].is_selected, "默认焦点应锁定在先接入的设备 1");

        // v1 发送 H.264 SPS NALU，v2 发送 H.265 VPS NALU
        let h264_nalu = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F];
        let h265_nalu = [0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C, 0x01];
        for _ in 0..8 {
            v1.write_all(&h264_nalu).unwrap();
            v2.write_all(&h265_nalu).unwrap();
        }
        std::thread::sleep(Duration::from_millis(350));
        let _ = server.poll();

        assert_eq!(
            server.video_stats.detected_codec,
            VideoCodec::H264,
            "设备 1 统计不应被设备 2 的 H.265 流串写"
        );
        assert_eq!(server.video_channel_clients().len(), 2);

        // 切换到设备 2，应立即看到其独立的 H.265 统计
        server.select_video_peer(p2_id);
        let _ = server.poll();
        assert_eq!(server.video_stats.detected_codec, VideoCodec::H265);

        // 给设备 2 强制设为 H.264，不应影响设备 1 的独立 forced_codec 状态
        server.set_video_forced_codec(Some(VideoCodec::H264));
        let _ = server.poll();
        assert_eq!(server.video_stats.forced_codec, Some(VideoCodec::H264));

        server.select_video_peer(p1_id);
        let _ = server.poll();
        assert_eq!(
            server.video_stats.forced_codec,
            None,
            "设备 1 的 forced_codec 不应被设备 2 覆盖"
        );

        // 切回设备 2 确认其仍保持 H.264 强制配置
        server.select_video_peer(p2_id);
        let _ = server.poll();
        assert_eq!(server.video_stats.forced_codec, Some(VideoCodec::H264));

        // 断开设备 2 后，焦点应自动回退回设备 1
        drop(v2);
        std::thread::sleep(Duration::from_millis(120));
        let _ = server.poll();
        let remaining = server.video_peers();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].conn_id, p1_id);
        assert!(remaining[0].is_selected);
        assert_eq!(server.video_stats.detected_codec, VideoCodec::H264);

        drop(v1);
        server.stop();
    }

    #[test]
    fn test_multi_device_heartbeat_counts_and_focused_telemetry() {
        let mut server = TcpServerController::new();
        server.listen_port = "29600".to_string();
        server.auto_heartbeat = false;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut c1 = TcpStream::connect("127.0.0.1:29600").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let mut c2 = TcpStream::connect("127.0.0.1:29600").unwrap();
        let mut clients = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(25));
            let _ = server.poll();
            clients = server.connected_clients();
            if clients.len() == 2 {
                break;
            }
        }
        assert_eq!(clients.len(), 2);

        // 发送一轮广播心跳 -> 发计数应按实际设备数 +2
        server.send_heartbeat();
        let _ = server.poll();
        assert_eq!(server.heartbeat_sent_count, 2, "2 台在线设备发一轮心跳应计为 2");

        // 两台设备各自回复心跳与不同的固件版本/OTA 状态
        let mut pb = PacketBuilder::new();
        c1.write_all(&pb.build_heartbeat_resp(1)).unwrap();
        c2.write_all(&pb.build_heartbeat_resp(2)).unwrap();

        let build_cmd_resp = |cmd_type: u16, data: &str| {
            let cmd_bytes = data.as_bytes();
            let payload_len = (2 + 2 + cmd_bytes.len()) as u16;
            let mut crc_region = Vec::with_capacity(7 + payload_len as usize);
            crc_region.push(0x00); // mcu_id
            crc_region.extend_from_slice(&1u16.to_le_bytes()); // sn
            crc_region.extend_from_slice(&0u16.to_le_bytes()); // src_sn
            crc_region.extend_from_slice(&MCUCOM_MSG_CMD_RESP.to_le_bytes());
            crc_region.extend_from_slice(&cmd_type.to_le_bytes());
            crc_region.extend_from_slice(&(cmd_bytes.len() as u16).to_le_bytes());
            crc_region.extend_from_slice(cmd_bytes);
            let crc = crate::protocol::crc::crc8(&crc_region);
            let mut frame = Vec::with_capacity(5 + crc_region.len());
            frame.extend_from_slice(&PACK_HEAD_FLG.swap_bytes().to_le_bytes());
            frame.extend_from_slice(&payload_len.to_le_bytes());
            frame.push(crc);
            frame.extend_from_slice(&crc_region);
            frame
        };

        c1.write_all(&build_cmd_resp(MSG_VERSION_RESP, "FW-DEV-1")).unwrap();
        c1.write_all(&build_cmd_resp(MSG_OTA_RESP, "OK-1")).unwrap();
        c2.write_all(&build_cmd_resp(MSG_VERSION_RESP, "FW-DEV-2")).unwrap();
        c2.write_all(&build_cmd_resp(MSG_HTTP_OTA_RESP, "OK-2")).unwrap();

        std::thread::sleep(Duration::from_millis(120));
        let _ = server.poll();
        assert_eq!(server.heartbeat_recv_count, 2);

        // 焦点在设备 1
        server.selected_client = Some(clients[0]);
        let d1 = server.focused_device().unwrap();
        assert_eq!(d1.firmware_version.as_deref(), Some("FW-DEV-1"));
        assert_eq!(d1.last_ota_status.as_deref(), Some("FTP OTA: OK-1"));

        // 切换焦点到设备 2，遥测/版本/OTA 不串台
        server.selected_client = Some(clients[1]);
        let d2 = server.focused_device().unwrap();
        assert_eq!(d2.firmware_version.as_deref(), Some("FW-DEV-2"));
        assert_eq!(d2.last_ota_status.as_deref(), Some("HTTP OTA: OK-2"));

        server.stop();
    }

    #[test]
    fn test_multi_device_broadcast_capture_unique_filenames() {
        let mut server = TcpServerController::new();
        server.listen_port = "29700".to_string();
        server.auto_heartbeat = false;
        server.send_mode = SendMode::Broadcast;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut c1 = TcpStream::connect("127.0.0.1:29700").unwrap();
        std::thread::sleep(Duration::from_millis(40));
        let mut c2 = TcpStream::connect("127.0.0.1:29700").unwrap();
        c1.set_read_timeout(Some(Duration::from_millis(800))).unwrap();
        c2.set_read_timeout(Some(Duration::from_millis(800))).unwrap();
        for _ in 0..20 {
            let _ = server.poll();
            if server.connected_clients().len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(server.connected_clients().len(), 2);

        server.cmd_capture_picture();
        std::thread::sleep(Duration::from_millis(80));

        let mut buf1 = [0u8; 512];
        let mut buf2 = [0u8; 512];
        let n1 = c1.read(&mut buf1).unwrap();
        let n2 = c2.read(&mut buf2).unwrap();

        let mut p1 = PacketParser::new();
        p1.push_bytes(&buf1[..n1]);
        let pkts1 = p1.parse_packets();
        let mut p2 = PacketParser::new();
        p2.push_bytes(&buf2[..n2]);
        let pkts2 = p2.parse_packets();

        let pkt1 = pkts1[0].as_ref().unwrap();
        let pkt2 = pkts2[0].as_ref().unwrap();
        assert_eq!(pkt1.cmd_type, MSG_REMOTE_CAPTRUE);
        assert_eq!(pkt2.cmd_type, MSG_REMOTE_CAPTRUE);
        assert_ne!(
            pkt1.data_str, pkt2.data_str,
            "广播抓拍应为每台设备生成独立递增文件名，防止重名覆盖"
        );

        server.stop();
    }

    #[test]
    fn test_multi_device_rtmp_broadcast_distinct_streams_and_stops_cleanly() {
        assert_eq!(
            derive_device_rtmp_cfg("2,rtmp://host:1935/live/1332/?t=1", Some("200")),
            "2,rtmp://host:1935/live/1332_200?t=1"
        );
        assert_eq!(
            derive_device_rtmp_cfg("2,rtmp://host:1935/live/1332", None),
            "2,rtmp://host:1935/live/1332"
        );

        let mut server = TcpServerController::new();
        server.listen_port = "29800".to_string();
        server.auto_heartbeat = false;
        server.send_mode = SendMode::Broadcast;
        server.rtmp_auto_pull = true;
        server.rtmp_url = "2,rtmp://127.0.0.1:1/live/test".to_string();
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let mut c1 = TcpStream::connect("127.0.0.1:29800").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let mut c2 = TcpStream::connect("127.0.0.1:29800").unwrap();
        c1.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        c2.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let mut clients = Vec::new();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(25));
            let _ = server.poll();
            clients = server.connected_clients();
            if clients.len() == 2 {
                break;
            }
        }
        assert_eq!(clients.len(), 2);
        server.selected_client = Some(clients[0]);

        server.cmd_start_rtmp();
        std::thread::sleep(Duration::from_millis(80));

        let mut buf1 = [0u8; 512];
        let mut buf2 = [0u8; 512];
        let n1 = c1.read(&mut buf1).expect("设备 1 应收到 RTMP 开启指令");
        let n2 = c2.read(&mut buf2).expect("设备 2 应收到 RTMP 开启指令");
        let mut p1 = PacketParser::new();
        p1.push_bytes(&buf1[..n1]);
        let mut p2 = PacketParser::new();
        p2.push_bytes(&buf2[..n2]);
        let pkt1 = p1.parse_packets().into_iter().next().unwrap().unwrap();
        let pkt2 = p2.parse_packets().into_iter().next().unwrap().unwrap();
        assert_eq!(pkt1.cmd_type, MSG_OPEN_RTMP_MODE);
        assert_eq!(pkt2.cmd_type, MSG_OPEN_RTMP_MODE);
        assert_ne!(
            pkt1.data_str, pkt2.data_str,
            "多设备广播 RTMP 应自动区分流名，防止冲突互顶"
        );

        // 停止 RTMP 应非阻塞快速返回并彻底清空错误与状态
        let t0 = Instant::now();
        server.cmd_stop_rtmp();
        assert!(
            t0.elapsed() < Duration::from_millis(300),
            "cmd_stop_rtmp 应非阻塞返回，实际耗时: {:?}",
            t0.elapsed()
        );
        assert_eq!(server.active_rtmp_count(), 0);
        assert!(!server.rtmp_pulling);
        assert!(server.rtmp_last_error.is_none());
        assert!(server.latest_rtmp_frame.is_none());

        server.stop();
    }

    #[test]
    fn test_file_channel_save_jpg_toggle() {
        let mut server = TcpServerController::new();
        server.listen_port = "29850".to_string();
        server.auto_heartbeat = false;
        assert!(!server.is_saving_pictures(), "默认应不自动保存 JPG 到磁盘");
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        let send_pic = |name: &str| {
            let mut fc = TcpStream::connect("127.0.0.1:29851").unwrap();
            let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46];
            let mut h = FileHeader::default();
            h.magic = crate::protocol::constants::FILE_TRANSFER_MAGIC;
            h.file_size = fake_jpeg.len() as u64;
            h.crc32 = calculate_crc32(&fake_jpeg);
            h.filename[..name.len()].copy_from_slice(name.as_bytes());
            fc.write_all(&h.to_bytes()).unwrap();
            let mut ack = [0u8; 232];
            fc.read_exact(&mut ack).unwrap();
            h.file_status = 1;
            fc.write_all(&h.to_bytes()).unwrap();
            fc.write_all(&fake_jpeg).unwrap();
        };

        // 1. 关闭存盘时：应收到图片事件但 saved_to_disk == false
        send_pic("unsaved_toggle_test.jpg");
        std::thread::sleep(Duration::from_millis(120));
        let evts1 = server.poll();
        let pic1 = evts1
            .into_iter()
            .find_map(|e| match e {
                ServerEvent::PictureReceived(p) => Some(p),
                _ => None,
            })
            .expect("应收到抓拍图片事件");
        assert!(!pic1.saved_to_disk);
        assert!(
            !std::path::Path::new("captures/127_0_0_1/unsaved_toggle_test.jpg").exists(),
            "关闭存盘时不应写入磁盘"
        );

        // 2. 开启存盘时：应写入磁盘并标记 saved_to_disk == true
        server.set_save_pictures(true);
        assert!(server.is_saving_pictures());
        send_pic("saved_toggle_test.jpg");
        std::thread::sleep(Duration::from_millis(120));
        let evts2 = server.poll();
        let pic2 = evts2
            .into_iter()
            .find_map(|e| match e {
                ServerEvent::PictureReceived(p) => Some(p),
                _ => None,
            })
            .expect("应收到抓拍图片事件");
        assert!(pic2.saved_to_disk);
        assert!(pic2.saved_path.exists());
        let _ = std::fs::remove_file(&pic2.saved_path);

        server.stop();
    }

    #[test]
    fn test_ten_devices_concurrent_lifecycle_and_focus_sync() {
        let mut server = TcpServerController::new();
        server.listen_port = "29900".to_string();
        server.auto_heartbeat = false;
        server.start();
        std::thread::sleep(Duration::from_millis(80));

        // 模拟 10 台设备各建立 控制+文件+视频 = 30 条 TCP 连接
        let mut ctrl_conns = Vec::with_capacity(10);
        let mut file_conns = Vec::with_capacity(10);
        let mut video_conns = Vec::with_capacity(10);
        for _ in 0..10 {
            let c = TcpStream::connect("127.0.0.1:29900").unwrap();
            let f = TcpStream::connect("127.0.0.1:29901").unwrap();
            let v = TcpStream::connect("127.0.0.1:29902").unwrap();
            c.set_read_timeout(Some(Duration::from_millis(1200))).unwrap();
            ctrl_conns.push(c);
            file_conns.push(f);
            video_conns.push(v);
        }

        std::thread::sleep(Duration::from_millis(200));
        let _ = server.poll();
        let devices = server.online_devices();
        let peers = server.video_peers();
        assert_eq!(devices.len(), 10, "应稳定接入全部 10 台控制设备");
        assert_eq!(peers.len(), 10, "应稳定接入全部 10 路视频连接");

        // 动态下发 4 宫格与 9 宫格解码目标集合
        let mut grid4 = HashMap::new();
        for p in peers.iter().take(4) {
            grid4.insert(p.conn_id, DecodeProfile::grid_2x2());
        }
        server.set_video_decode_targets(grid4);

        let mut grid9 = HashMap::new();
        for p in peers.iter().take(9) {
            grid9.insert(p.conn_id, DecodeProfile::grid_3x3());
        }
        server.set_video_decode_targets(grid9);

        // 双向同步焦点测试
        let target_id = peers[5].conn_id;
        server.select_video_peer(target_id);
        server.select_client_by_ip(peers[5].addr.ip());
        assert_eq!(server.video_peers().iter().find(|p| p.is_selected).map(|p| p.conn_id), Some(target_id));
        assert_eq!(server.selected_client.map(|a| a.ip()), Some(peers[5].addr.ip()));

        server.focus_device_by_ip(devices[0].addr.ip());
        assert_eq!(server.selected_client.map(|a| a.ip()), Some(devices[0].addr.ip()));

        // stop() 应迅速关闭全部 30 条连接且无残留
        let t0 = Instant::now();
        server.stop();
        for (i, c) in ctrl_conns.iter_mut().enumerate() {
            let mut buf = [0u8; 8];
            match c.read(&mut buf) {
                Ok(0) => {}
                Err(ref e)
                    if e.kind() == ErrorKind::ConnectionReset
                        || e.kind() == ErrorKind::ConnectionAborted => {}
                other => panic!("控制连接 {} stop() 后未及时关闭: {:?}", i, other),
            }
        }
        assert!(
            t0.elapsed() < Duration::from_millis(1800),
            "10 设备 30 连接关闭耗时过长: {:?}",
            t0.elapsed()
        );
        assert!(server.online_devices().is_empty());
        assert!(server.video_peers().is_empty());
    }
}
