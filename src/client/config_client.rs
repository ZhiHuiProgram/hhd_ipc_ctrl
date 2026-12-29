//! 链路一：设备网络配置客户端 (连接目标 IPC 的 set_ip 服务)

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use crate::protocol::*;
use crate::ui_waker::UiWaker;

/// 客户端事件
#[derive(Debug)]
pub enum ClientEvent {
    Connected(SocketAddr),
    ConnectFailed(String),
    Disconnected(String),
    PacketReceived(ParsedPacket),
    Sent(String),
    Error(String),
}

/// 连接状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
}

/// 设备配置客户端控制器
pub struct ConfigClient {
    pub target_ip: String,
    pub target_port: String,
    pub local_ip_cfg: String,
    pub local_gw_cfg: String,
    pub server_host_cfg: String,
    pub server_port_cfg: String,

    status: ConnectionStatus,
    stream: Option<TcpStream>,
    builder: PacketBuilder,
    read_stop: Arc<AtomicBool>,
    waker: UiWaker,

    connect_rx: Option<mpsc::Receiver<Result<(TcpStream, SocketAddr), String>>>,
    event_tx: mpsc::SyncSender<ClientEvent>,
    event_rx: mpsc::Receiver<ClientEvent>,
    events: Vec<ClientEvent>,
}

impl Default for ConfigClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigClient {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(128);
        Self {
            target_ip: "192.168.30.215".to_string(),
            target_port: DEFAULT_CLIENT_PORT.to_string(),
            local_ip_cfg: "192.168.30.216".to_string(),
            local_gw_cfg: "192.168.30.254".to_string(),
            server_host_cfg: "192.168.30.1".to_string(),
            server_port_cfg: DEFAULT_SERVER_PORT.to_string(),

            status: ConnectionStatus::Disconnected,
            stream: None,
            builder: PacketBuilder::new(),
            read_stop: Arc::new(AtomicBool::new(false)),
            waker: UiWaker::new(),

            connect_rx: None,
            event_tx,
            event_rx,
            events: Vec::new(),
        }
    }

    pub fn set_waker(&mut self, waker: UiWaker) {
        self.waker = waker;
    }

    /// 从持久化配置初始化客户端
    pub fn from_config(cfg: &crate::config::AppConfig) -> Self {
        let mut client = Self::new();
        client.apply_config(cfg);
        client
    }

    /// 应用持久化配置
    pub fn apply_config(&mut self, cfg: &crate::config::AppConfig) {
        self.target_ip = cfg.target_ip.clone();
        self.target_port = cfg.target_port.clone();
        self.local_ip_cfg = cfg.local_ip_cfg.clone();
        self.local_gw_cfg = cfg.local_gw_cfg.clone();
        self.server_host_cfg = cfg.server_host_cfg.clone();
        self.server_port_cfg = cfg.server_port_cfg.clone();
    }

    /// 将当前输入参数同步回持久化配置对象
    pub fn sync_to_config(&self, cfg: &mut crate::config::AppConfig) {
        cfg.target_ip = self.target_ip.trim().to_string();
        cfg.target_port = self.target_port.trim().to_string();
        cfg.local_ip_cfg = self.local_ip_cfg.trim().to_string();
        cfg.local_gw_cfg = self.local_gw_cfg.trim().to_string();
        cfg.server_host_cfg = self.server_host_cfg.trim().to_string();
        cfg.server_port_cfg = self.server_port_cfg.trim().to_string();
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status
    }

    /// 发起异步 TCP 连接
    pub fn connect(&mut self) {
        if self.status != ConnectionStatus::Disconnected {
            return;
        }

        let port: u16 = match self.target_port.trim().parse() {
            Ok(p) => p,
            Err(_) => {
                self.events
                    .push(ClientEvent::Error("无效的目标端口号".to_string()));
                return;
            }
        };

        let addr_str = format!("{}:{}", self.target_ip.trim(), port);
        let sock_addr: SocketAddr = match addr_str.parse() {
            Ok(addr) => addr,
            Err(_) => {
                self.events
                    .push(ClientEvent::Error("无效的目标 IP 地址或格式".to_string()));
                return;
            }
        };

        let (tx, rx) = mpsc::channel();
        self.connect_rx = Some(rx);
        self.status = ConnectionStatus::Connecting;
        let waker = self.waker.clone();

        std::thread::spawn(move || {
            match TcpStream::connect_timeout(&sock_addr, Duration::from_secs(5)) {
                Ok(stream) => {
                    let _ = tx.send(Ok((stream, sock_addr)));
                }
                Err(err) => {
                    let _ = tx.send(Err(err.to_string()));
                }
            }
            waker.wake();
        });
    }

    /// 主动断开连接
    pub fn disconnect(&mut self) {
        let was_active = self.stream.is_some()
            || self.connect_rx.is_some()
            || self.status != ConnectionStatus::Disconnected;
        self.read_stop.store(true, Ordering::SeqCst);
        self.connect_rx = None;
        if let Some(s) = self.stream.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if was_active {
            self.status = ConnectionStatus::Disconnected;
            self.events
                .push(ClientEvent::Disconnected("已主动断开连接".to_string()));
        }
    }

    /// 轮询处理连接状态和后台线程上报的事件
    pub fn poll(&mut self) -> Vec<ClientEvent> {
        // 1. 检查异步连接结果
        if self.status == ConnectionStatus::Connecting {
            if let Some(ref rx) = self.connect_rx {
                if let Ok(res) = rx.try_recv() {
                    self.connect_rx = None;
                    match res {
                        Ok((stream, addr)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            match stream.try_clone() {
                                Ok(read_stream) => {
                                    let stop = Arc::new(AtomicBool::new(false));
                                    self.read_stop = Arc::clone(&stop);
                                    self.stream = Some(stream);
                                    self.status = ConnectionStatus::Connected;
                                    self.events.push(ClientEvent::Connected(addr));

                                    let event_tx = self.event_tx.clone();
                                    let waker = self.waker.clone();
                                    std::thread::spawn(move || {
                                        let mut reader = read_stream;
                                        let _ = reader
                                            .set_read_timeout(Some(Duration::from_millis(500)));
                                        let mut parser = PacketParser::new();
                                        let mut buf = [0u8; 1024];

                                        while !stop.load(Ordering::SeqCst) {
                                            match reader.read(&mut buf) {
                                                Ok(0) => {
                                                    if !stop.load(Ordering::SeqCst) {
                                                        let _ = event_tx.try_send(
                                                            ClientEvent::Disconnected(
                                                                "对端已关闭连接".to_string(),
                                                            ),
                                                        );
                                                        waker.wake();
                                                    }
                                                    break;
                                                }
                                                Ok(n) => {
                                                    parser.push_bytes(&buf[..n]);
                                                    let packets = parser.parse_packets();
                                                    let mut emitted = false;
                                                    for pkt in packets {
                                                        let evt = match pkt {
                                                            Ok(p) => ClientEvent::PacketReceived(p),
                                                            Err(err) => ClientEvent::Error(err),
                                                        };
                                                        let _ = event_tx.try_send(evt);
                                                        emitted = true;
                                                    }
                                                    if emitted {
                                                        waker.wake();
                                                    }
                                                }
                                                Err(ref e)
                                                    if e.kind() == ErrorKind::WouldBlock
                                                        || e.kind() == ErrorKind::TimedOut
                                                        || e.kind() == ErrorKind::Interrupted =>
                                                {
                                                    continue;
                                                }
                                                Err(e) => {
                                                    if !stop.load(Ordering::SeqCst) {
                                                        let _ = event_tx.try_send(
                                                            ClientEvent::Disconnected(format!(
                                                                "连接异常中断: {}",
                                                                e
                                                            )),
                                                        );
                                                        waker.wake();
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                    });
                                }
                                Err(e) => {
                                    self.status = ConnectionStatus::Disconnected;
                                    self.events.push(ClientEvent::ConnectFailed(format!(
                                        "克隆配置连接套接字失败: {}",
                                        e
                                    )));
                                }
                            }
                        }
                        Err(err) => {
                            self.status = ConnectionStatus::Disconnected;
                            self.events.push(ClientEvent::ConnectFailed(err));
                        }
                    }
                }
            }
        }

        // 2. 排空后台读线程事件
        while let Ok(evt) = self.event_rx.try_recv() {
            if matches!(evt, ClientEvent::Disconnected(_)) {
                self.read_stop.store(true, Ordering::SeqCst);
                if let Some(s) = self.stream.take() {
                    let _ = s.shutdown(Shutdown::Both);
                }
                self.status = ConnectionStatus::Disconnected;
            }
            self.events.push(evt);
        }

        std::mem::take(&mut self.events)
    }

    /// 发送原始指令帧
    fn send_frame(&mut self, cmd_type: u16, cmd_data: &str, desc: &str) {
        if self.status != ConnectionStatus::Connected {
            self.events
                .push(ClientEvent::Error("未连接到设备，无法发送指令".to_string()));
            return;
        }

        let frame = self.builder.build(cmd_type, cmd_data);
        if let Some(ref mut s) = self.stream {
            match s.write_all(&frame) {
                Ok(_) => {
                    self.events.push(ClientEvent::Sent(desc.to_string()));
                }
                Err(e) => {
                    self.events
                        .push(ClientEvent::Error(format!("发送失败: {}", e)));
                    self.read_stop.store(true, Ordering::SeqCst);
                    if let Some(s) = self.stream.take() {
                        let _ = s.shutdown(Shutdown::Both);
                    }
                    self.status = ConnectionStatus::Disconnected;
                }
            }
        }
    }

    /// 设置 IP 和网关
    pub fn cmd_set_ip(&mut self) {
        let ip = self.local_ip_cfg.trim();
        let gw = self.local_gw_cfg.trim();
        let payload = format!("{},{},ETH,static", ip, gw);
        let desc = format!("SET_IP (IP: {}, 网关: {})", ip, gw);
        self.send_frame(MSG_SET_IP, &payload, &desc);
    }

    /// 设置设备九宫格坐标
    pub fn cmd_set_axis(&mut self, coord: u8) {
        let payload = coord.to_string();
        let desc = format!("SET_AXIS (坐标: {})", coord);
        self.send_frame(MSG_SET_AXIS, &payload, &desc);
    }

    /// 设置上级服务器地址与端口
    pub fn cmd_set_sock(&mut self) {
        let host = self.server_host_cfg.trim();
        let port = self.server_port_cfg.trim();
        let payload = format!("{},{}", host, port);
        let desc = format!("SET_SOCK (Host: {}, Port: {})", host, port);
        self.send_frame(MSG_SET_SOCK, &payload, &desc);
    }

    /// 发送重启指令
    pub fn cmd_reboot(&mut self) {
        self.send_frame(MSG_REBOOT, "", "REBOOT (设备重启 0x99)");
    }
}

impl Drop for ConfigClient {
    fn drop(&mut self) {
        self.read_stop.store(true, Ordering::SeqCst);
        self.connect_rx = None;
        if let Some(s) = self.stream.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

