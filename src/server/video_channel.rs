//! 通道 2：裸视频流接收通道服务 (监听 PORT + 2，默认 9002)
//!
//! 具备以下高级功能：
//! 1. 多设备并发隔离接入：不同 IP 设备独立保活、独立解析与统计，互不踢下线、不串流
//! 2. 按需多路解码池：支持单路高清 (960×540) / 4 宫格 (480×270) / 9 宫格 (320×180) 并发解码，不可见设备 0 解码开销
//! 3. rawvideo RGBA 直出 + GOP 引导注入 + `-probesize 32768 -analyzeduration 0`，消除二次 JPEG 编解码并实现 ~0.2s 秒切
//! 4. 保留切走前最后快照帧，切焦点 0ms 无黑屏闪烁
//! 5. 录像存盘与 FFplay 实时监看严格绑定 conn_id，杜绝多设备码流混写

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use super::media::{media_command, DecodedFrame};
use crate::protocol::nalu_parser::{NaluStreamAnalyzer, StreamResolution, VideoCodec};
use crate::ui_waker::UiWaker;

/// 单路 ffmpeg 解码输出规格（按单路/宫格自动缩放，锁定总像素负载）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeProfile {
    pub width: u32,
    pub height: u32,
    /// `None` 表示直通不插帧 (`-fps_mode passthrough`)；`Some(fps)` 仅用于多宫格限帧
    pub max_fps: Option<u32>,
}

impl DecodeProfile {
    pub fn single() -> Self {
        Self {
            width: 960,
            height: 540,
            max_fps: None,
        }
    }

    pub fn grid_2x2() -> Self {
        Self {
            width: 480,
            height: 270,
            max_fps: None,
        }
    }

    pub fn grid_3x3() -> Self {
        Self {
            width: 320,
            height: 180,
            max_fps: Some(6),
        }
    }
}

/// 视频流统计数据（对应当前选中的预览设备）
#[derive(Debug, Clone, Default)]
pub struct VideoStats {
    pub is_streaming: bool,
    pub connected_addr: Option<SocketAddr>,
    pub total_bytes: u64,
    pub bitrate_kbps: f64,
    pub chunk_count: u64,
    pub is_recording: bool,
    pub record_path: Option<PathBuf>,

    // H.264 / H.265 协议解析指标
    pub detected_codec: VideoCodec,
    pub forced_codec: Option<VideoCodec>,
    pub resolution: Option<StreamResolution>,
    pub current_fps: f64,
    pub total_nalus: u64,
    pub keyframe_count: u64,
    pub slice_count: u64,
    pub last_gop_size: u32,
    pub last_nalu_desc: String,
    pub is_ffplay_live_running: bool,
}

/// 在线视频源摘要信息（供 UI 视频源切换栏与多画面宫格展示）
#[derive(Debug, Clone)]
pub struct VideoPeerSummary {
    pub conn_id: u64,
    pub addr: SocketAddr,
    pub bitrate_kbps: f64,
    pub codec: VideoCodec,
    pub is_selected: bool,
    pub is_recording: bool,
}

/// 视频通道事件
#[derive(Debug)]
pub enum VideoChannelEvent {
    Started(u16),
    Stopped,
    ClientConnected(SocketAddr),
    ClientDisconnected(SocketAddr),
    Error(String),
}

struct LiveFfplay {
    stdin: Option<ChildStdin>,
    child: Child,
}

impl Drop for LiveFfplay {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct VideoPeerEntry {
    conn_id: u64,
    addr: SocketAddr,
    stop_flag: Arc<AtomicBool>,
    stream: TcpStream,
    stats: Arc<Mutex<VideoStats>>,
    forced_codec: Arc<Mutex<Option<VideoCodec>>>,
    /// 单帧槽位 (全局序号, 已解码 RGBA 帧)，切走解码器时保留作为最后快照
    latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>>,
}

/// 视频接收通道控制器（多连接隔离 + 按需多路并发解码池）
pub struct VideoChannelController {
    stop_signal: Arc<AtomicBool>,
    peers: Arc<Mutex<Vec<VideoPeerEntry>>>,
    next_conn_id: Arc<AtomicU64>,
    /// 当前焦点视频连接 ID（0 表示无选中）
    selected_peer_id: Arc<AtomicU64>,
    /// 显式多路解码目标集合（UI 按单路/4宫格/9宫格动态下发）
    decode_targets: Arc<Mutex<HashMap<u64, DecodeProfile>>>,
    use_explicit_targets: Arc<AtomicBool>,
    /// 录像文件绑定到启动录像时的 conn_id，防止多设备码流混写
    recording_file: Arc<Mutex<Option<(u64, File, PathBuf)>>>,
    /// FFplay 进程绑定到启动时的 conn_id，防止多设备码流混喂
    live_ffplay: Arc<Mutex<Option<(u64, LiveFfplay)>>>,
    frame_seq: Arc<AtomicU64>,
    event_tx: mpsc::SyncSender<VideoChannelEvent>,
    event_rx: mpsc::Receiver<VideoChannelEvent>,
    waker: UiWaker,
}

impl Default for VideoChannelController {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoChannelController {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(128);
        Self {
            stop_signal: Arc::new(AtomicBool::new(false)),
            peers: Arc::new(Mutex::new(Vec::new())),
            next_conn_id: Arc::new(AtomicU64::new(0)),
            selected_peer_id: Arc::new(AtomicU64::new(0)),
            decode_targets: Arc::new(Mutex::new(HashMap::new())),
            use_explicit_targets: Arc::new(AtomicBool::new(false)),
            recording_file: Arc::new(Mutex::new(None)),
            live_ffplay: Arc::new(Mutex::new(None)),
            frame_seq: Arc::new(AtomicU64::new(0)),
            event_tx,
            event_rx,
            waker: UiWaker::new(),
        }
    }

    pub fn set_waker(&mut self, waker: UiWaker) {
        self.waker = waker;
    }

    /// 动态设置当前需要解码的视频连接集合及其分辨率/帧率规格
    pub fn set_decode_targets(&self, targets: HashMap<u64, DecodeProfile>) {
        self.use_explicit_targets.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.decode_targets.lock() {
            if *g != targets {
                *g = targets;
            }
        }
    }

    /// 返回所有已连入视频通道的客户端地址列表
    pub fn connected_addrs(&self) -> Vec<SocketAddr> {
        self.peers
            .lock()
            .map(|list| list.iter().map(|e| e.addr).collect())
            .unwrap_or_default()
    }

    /// 返回所有已连入视频通道的设备摘要列表（供 UI 视频源切换栏与宫格展示）
    pub fn connected_peers(&self) -> Vec<VideoPeerSummary> {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        let rec_id = self
            .recording_file
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(id, _, _)| *id));
        let Ok(list) = self.peers.lock() else {
            return Vec::new();
        };
        list.iter()
            .map(|e| {
                let (bitrate_kbps, codec) = e
                    .stats
                    .lock()
                    .map(|s| (s.bitrate_kbps, s.detected_codec))
                    .unwrap_or((0.0, VideoCodec::Unknown));
                VideoPeerSummary {
                    conn_id: e.conn_id,
                    addr: e.addr,
                    bitrate_kbps,
                    codec,
                    is_selected: e.conn_id == selected_id,
                    is_recording: rec_id == Some(e.conn_id),
                }
            })
            .collect()
    }

    /// 返回当前正在录像的目标设备 `(conn_id, addr, path)`（若有）
    pub fn recording_target(&self) -> Option<(u64, SocketAddr, PathBuf)> {
        let (rec_id, path) = self
            .recording_file
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(id, _, p)| (*id, p.clone())))?;
        let addr = self
            .peers
            .lock()
            .ok()
            .and_then(|list| list.iter().find(|e| e.conn_id == rec_id).map(|e| e.addr))?;
        Some((rec_id, addr, path))
    }

    /// 返回当前选中预览的视频连接 `(conn_id, addr)`
    pub fn selected_peer(&self) -> Option<(u64, SocketAddr)> {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        if selected_id == 0 {
            return None;
        }
        let list = self.peers.lock().ok()?;
        list.iter()
            .find(|e| e.conn_id == selected_id)
            .map(|e| (e.conn_id, e.addr))
    }

    /// 切换当前选中预览的视频连接 ID
    pub fn select_peer(&self, conn_id: u64) -> bool {
        let exists = self
            .peers
            .lock()
            .map(|list| list.iter().any(|e| e.conn_id == conn_id))
            .unwrap_or(false);
        if !exists {
            return false;
        }
        let prev = self.selected_peer_id.swap(conn_id, Ordering::SeqCst);
        if prev != conn_id {
            self.waker.wake();
        }
        prev != conn_id
    }

    /// 按设备 IP 切换当前选中预览的视频连接
    pub fn select_peer_by_ip(&self, ip: IpAddr) -> bool {
        let target_id = self
            .peers
            .lock()
            .ok()
            .and_then(|list| list.iter().find(|e| e.addr.ip() == ip).map(|e| e.conn_id));
        match target_id {
            Some(id) => self.select_peer(id),
            None => false,
        }
    }

    /// 按连接 ID 读取最新解码帧（若序号不同于 `last_seq`）
    pub fn latest_frame_for_peer(
        &self,
        conn_id: u64,
        last_seq: u64,
    ) -> Option<(u64, Arc<DecodedFrame>)> {
        let frame_slot = {
            let list = self.peers.lock().ok()?;
            let entry = list.iter().find(|e| e.conn_id == conn_id)?;
            Arc::clone(&entry.latest_frame)
        };
        let slot = frame_slot.lock().ok()?;
        match slot.as_ref() {
            Some((seq, data)) if *seq != last_seq => Some((*seq, Arc::clone(data))),
            _ => None,
        }
    }

    /// 仅从当前选中的视频连接读取最新一帧已解码画面（Arc 零拷贝克隆）
    pub fn latest_frame_since(&self, last_seq: u64) -> Option<(u64, Arc<DecodedFrame>)> {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        if selected_id == 0 {
            return None;
        }
        self.latest_frame_for_peer(selected_id, last_seq)
    }

    /// 无条件取回当前选中视频源的最后快照（切焦点时 0ms 无黑屏闪烁）
    pub fn snapshot_for_selected(&self) -> Option<(u64, Arc<DecodedFrame>)> {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        if selected_id == 0 {
            return None;
        }
        let frame_slot = {
            let list = self.peers.lock().ok()?;
            let entry = list.iter().find(|e| e.conn_id == selected_id)?;
            Arc::clone(&entry.latest_frame)
        };
        let slot = frame_slot.lock().ok()?;
        slot.as_ref().map(|(seq, data)| (*seq, Arc::clone(data)))
    }

    /// 获取当前选中视频源的统计信息
    pub fn get_stats(&self) -> VideoStats {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        let mut s = if selected_id != 0 {
            let pair = self.peers.lock().ok().and_then(|list| {
                list.iter()
                    .find(|e| e.conn_id == selected_id)
                    .map(|e| (Arc::clone(&e.stats), Arc::clone(&e.forced_codec)))
            });
            if let Some((stats_arc, forced_arc)) = pair {
                let mut st = stats_arc.lock().ok().map(|g| g.clone()).unwrap_or_default();
                st.forced_codec = forced_arc.lock().ok().and_then(|g| *g);
                st
            } else {
                VideoStats::default()
            }
        } else {
            VideoStats::default()
        };

        if let Ok(rec) = self.recording_file.lock() {
            match rec.as_ref() {
                Some((rec_id, _, path)) if *rec_id == selected_id => {
                    s.is_recording = true;
                    s.record_path = Some(path.clone());
                }
                _ => {
                    s.is_recording = false;
                }
            }
        }
        if let Ok(live) = self.live_ffplay.lock() {
            s.is_ffplay_live_running = live
                .as_ref()
                .map(|(play_id, _)| *play_id == selected_id)
                .unwrap_or(false);
        }
        s
    }

    /// 仅对当前选中的视频设备设置强制编码格式（None 表示自适应探测）
    pub fn set_forced_codec(&mut self, codec: Option<VideoCodec>) {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        if selected_id == 0 {
            return;
        }
        if let Ok(list) = self.peers.lock() {
            if let Some(entry) = list.iter().find(|e| e.conn_id == selected_id) {
                if let Ok(mut lock) = entry.forced_codec.lock() {
                    *lock = codec;
                }
                if let Some(c) = codec {
                    if let Ok(mut s) = entry.stats.lock() {
                        s.detected_codec = c;
                    }
                }
            }
        }
        self.waker.wake();
    }

    /// 启动外部 FFplay 独立窗口实时监看当前选中的视频源
    pub fn launch_live_ffplay(&mut self) -> Result<(), String> {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        if selected_id == 0 {
            return Err("当前无选中的在线视频流设备，请先开启视频推流".to_string());
        }

        let (addr, codec) = {
            let list = self.peers.lock().map_err(|_| "视频连接表锁定失败".to_string())?;
            let entry = list
                .iter()
                .find(|e| e.conn_id == selected_id)
                .ok_or_else(|| "选中的视频流设备已断开".to_string())?;
            let codec = entry
                .stats
                .lock()
                .map(|s| s.detected_codec)
                .unwrap_or(VideoCodec::Unknown);
            (entry.addr, codec)
        };
        let codec_fmt = match codec {
            VideoCodec::H265 => "hevc",
            _ => "h264",
        };
        let window_title = format!("IPC 原画实时监看 ({})", addr.ip());

        let mut child = media_command("ffplay", true)
            .args([
                "-window_title", &window_title,
                "-fflags", "nobuffer",
                "-flags", "low_delay",
                "-framedrop",
                "-f", codec_fmt,
                "-i", "pipe:0",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("[{}] 启动 ffplay 失败: {}", addr.ip(), e))?;

        let stdin = child.stdin.take();
        if let Ok(mut lock) = self.live_ffplay.lock() {
            *lock = Some((selected_id, LiveFfplay { stdin, child }));
        }

        Ok(())
    }

    /// 开启本地视频流录像（绑定当前选中的设备，.h264 或 .h265 自动适配）
    pub fn start_record(&mut self) -> Result<PathBuf, String> {
        let selected_id = self.selected_peer_id.load(Ordering::SeqCst);
        if selected_id == 0 {
            return Err("当前无选中的在线视频流设备，无法开始录像".to_string());
        }

        let (ip_tag, ext) = {
            let list = self.peers.lock().map_err(|_| "视频连接表锁定失败".to_string())?;
            let entry = list
                .iter()
                .find(|e| e.conn_id == selected_id)
                .ok_or_else(|| "选中的视频流设备已断开".to_string())?;
            let ext = entry
                .stats
                .lock()
                .map(|s| s.detected_codec.file_extension())
                .unwrap_or("h264");
            (entry.addr.ip().to_string().replace(['.', ':'], "_"), ext)
        };

        let _ = std::fs::create_dir_all("captures");
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let path = PathBuf::from(format!("captures/stream_{}_{}.{}", ip_tag, ts, ext));

        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("创建视频录像文件失败: {}", e))?;

        if let Ok(mut lock) = self.recording_file.lock() {
            *lock = Some((selected_id, file, path.clone()));
        }

        Ok(path)
    }

    /// 停止本地视频流录像
    pub fn stop_record(&mut self) {
        if let Ok(mut lock) = self.recording_file.lock() {
            *lock = None;
        }
    }

    /// 启动视频流监听服务
    pub fn start(&mut self, port: u16) -> Result<(), String> {
        let new_stop = Arc::new(AtomicBool::new(false));
        self.stop_signal = Arc::clone(&new_stop);
        let stop_signal = new_stop;
        let event_tx = self.event_tx.clone();
        let peers = Arc::clone(&self.peers);
        let next_conn_id = Arc::clone(&self.next_conn_id);
        let selected_peer_id = Arc::clone(&self.selected_peer_id);
        let decode_targets = Arc::clone(&self.decode_targets);
        let use_explicit_targets = Arc::clone(&self.use_explicit_targets);
        let recording_file = Arc::clone(&self.recording_file);
        let live_ffplay = Arc::clone(&self.live_ffplay);
        let frame_seq = Arc::clone(&self.frame_seq);
        let waker = self.waker.clone();

        let bind_addr = format!("0.0.0.0:{}", port);
        let listener = match TcpListener::bind(&bind_addr) {
            Ok(l) => l,
            Err(e) => {
                let msg = format!("视频通道(裸流)绑定 0.0.0.0:{} 失败: {}", port, e);
                let _ = event_tx.try_send(VideoChannelEvent::Error(msg.clone()));
                waker.wake();
                return Err(msg);
            }
        };

        let _ = listener.set_nonblocking(true);
        let _ = event_tx.try_send(VideoChannelEvent::Started(port));
        waker.wake();

        std::thread::spawn(move || {
            while !stop_signal.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, addr)) => {
                        let conn_id = next_conn_id.fetch_add(1, Ordering::SeqCst) + 1;
                        let conn_stop = Arc::new(AtomicBool::new(false));
                        let peer_stats = Arc::new(Mutex::new(VideoStats {
                            is_streaming: true,
                            connected_addr: Some(addr),
                            ..Default::default()
                        }));
                        let peer_forced_codec: Arc<Mutex<Option<VideoCodec>>> =
                            Arc::new(Mutex::new(None));
                        let peer_latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>> =
                            Arc::new(Mutex::new(None));

                        let stream_clone = match stream.try_clone() {
                            Ok(s) => s,
                            Err(e) => {
                                let _ = event_tx.try_send(VideoChannelEvent::Error(format!(
                                    "[{}] 克隆视频流套接字失败: {}",
                                    addr.ip(),
                                    e
                                )));
                                waker.wake();
                                continue;
                            }
                        };

                        let mut replaced_selected = false;
                        if let Ok(mut list) = peers.lock() {
                            if !addr.ip().is_loopback() {
                                let cur_selected = selected_peer_id.load(Ordering::SeqCst);
                                let mut kept = Vec::with_capacity(list.len() + 1);
                                for entry in list.drain(..) {
                                    if entry.addr.ip() == addr.ip() {
                                        if entry.conn_id == cur_selected {
                                            replaced_selected = true;
                                        }
                                        entry.stop_flag.store(true, Ordering::SeqCst);
                                        let _ = entry.stream.shutdown(Shutdown::Both);
                                    } else {
                                        kept.push(entry);
                                    }
                                }
                                *list = kept;
                            }

                            list.push(VideoPeerEntry {
                                conn_id,
                                addr,
                                stop_flag: Arc::clone(&conn_stop),
                                stream: stream_clone,
                                stats: Arc::clone(&peer_stats),
                                forced_codec: Arc::clone(&peer_forced_codec),
                                latest_frame: Arc::clone(&peer_latest_frame),
                            });
                        }

                        if replaced_selected {
                            selected_peer_id.store(conn_id, Ordering::SeqCst);
                        } else {
                            let _ = selected_peer_id.compare_exchange(
                                0,
                                conn_id,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            );
                        }

                        let _ = event_tx.try_send(VideoChannelEvent::ClientConnected(addr));
                        waker.wake();

                        let client_tx = event_tx.clone();
                        let client_waker = waker.clone();
                        let client_stop = Arc::clone(&stop_signal);
                        let client_peers = Arc::clone(&peers);
                        let client_selected = Arc::clone(&selected_peer_id);
                        let client_targets = Arc::clone(&decode_targets);
                        let client_explicit = Arc::clone(&use_explicit_targets);
                        let rec_file = Arc::clone(&recording_file);
                        let client_forced = Arc::clone(&peer_forced_codec);
                        let client_ffplay = Arc::clone(&live_ffplay);
                        let client_frame_seq = Arc::clone(&frame_seq);

                        std::thread::spawn(move || {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let mut buf = [0u8; 8192];
                            let mut last_speed_check = Instant::now();
                            let mut last_data_at: Option<Instant> = None;
                            let mut bytes_since_last_check: u64 = 0;
                            let mut last_stats_sync = Instant::now();
                            let mut bytes_since_sync: u64 = 0;
                            let mut chunks_since_sync: u64 = 0;
                            let mut last_synced_codec = VideoCodec::Unknown;
                            let mut last_synced_res: Option<StreamResolution> = None;
                            let peer_ip = addr.ip();

                            let mut analyzer = NaluStreamAnalyzer::new();
                            let mut decoder: Option<DecoderPipe> = None;

                            while !client_stop.load(Ordering::SeqCst)
                                && !conn_stop.load(Ordering::SeqCst)
                            {
                                let wanted_profile = resolve_decode_profile(
                                    &client_explicit,
                                    &client_targets,
                                    &client_selected,
                                    conn_id,
                                );
                                // 离开可见解码集合时立即释放 ffmpeg 进程，但保留最后快照供秒切使用
                                if wanted_profile.is_none() && decoder.is_some() {
                                    decoder = None;
                                }

                                match stream.read(&mut buf) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        let chunk = &buf[..n];
                                        last_data_at = Some(Instant::now());
                                        bytes_since_last_check += n as u64;

                                        if let Ok(f) = client_forced.lock() {
                                            analyzer.forced_codec = *f;
                                        }

                                        // 1. 独立协议解析 & 维护轻量 GOP 秒切缓存（0 解码消耗）
                                        analyzer.feed_data(chunk);

                                        // 2. 仅对当前可见解码集合内的设备运行 rawvideo RGBA ffmpeg 管道
                                        let wanted_profile = resolve_decode_profile(
                                            &client_explicit,
                                            &client_targets,
                                            &client_selected,
                                            conn_id,
                                        );
                                        let is_selected =
                                            client_selected.load(Ordering::SeqCst) == conn_id;

                                        if let Some(profile) = wanted_profile {
                                            if analyzer.codec != VideoCodec::Unknown {
                                                let need_recreate = match decoder.as_ref() {
                                                    None => true,
                                                    Some(d) => {
                                                        d.current_codec != analyzer.codec
                                                            || d.profile != profile
                                                    }
                                                };
                                                if need_recreate {
                                                    let mut dec = DecoderPipe::new(
                                                        peer_ip,
                                                        profile,
                                                        client_tx.clone(),
                                                        Arc::clone(&peer_latest_frame),
                                                        Arc::clone(&client_frame_seq),
                                                        Arc::clone(&conn_stop),
                                                        client_waker.clone(),
                                                    );
                                                    let bootstrap =
                                                        analyzer.build_bootstrap_annexb();
                                                    dec.feed_with_bootstrap(
                                                        &bootstrap,
                                                        chunk,
                                                        analyzer.codec,
                                                    );
                                                    decoder = Some(dec);
                                                } else if let Some(ref mut dec) = decoder {
                                                    dec.feed(chunk, analyzer.codec);
                                                }
                                            }
                                        } else if decoder.is_some() {
                                            decoder = None;
                                        }

                                        // 3. FFplay 仅接收其绑定的 conn_id 码流
                                        if let Ok(mut opt_live) = client_ffplay.lock() {
                                            let failed = match opt_live.as_mut() {
                                                Some((target_id, live))
                                                    if *target_id == conn_id =>
                                                {
                                                    match live.stdin.as_mut() {
                                                        Some(stdin) => {
                                                            stdin.write_all(chunk).is_err()
                                                        }
                                                        None => true,
                                                    }
                                                }
                                                _ => false,
                                            };
                                            if failed {
                                                *opt_live = None;
                                            }
                                        }

                                        // 4. 录像文件仅写入其绑定的 conn_id 码流
                                        if let Ok(mut opt_file) = rec_file.lock() {
                                            if let Some((target_id, ref mut f, _)) = *opt_file {
                                                if target_id == conn_id {
                                                    let _ = f.write_all(chunk);
                                                }
                                            }
                                        }

                                        // 5. 批量同步本设备统计信息
                                        bytes_since_sync += n as u64;
                                        chunks_since_sync += 1;
                                        let meta_changed = analyzer.codec != last_synced_codec
                                            || analyzer.resolution != last_synced_res;

                                        let now = Instant::now();
                                        let speed_elapsed = now.duration_since(last_speed_check);
                                        let new_kbps = if speed_elapsed >= Duration::from_millis(500)
                                        {
                                            let kbps = (bytes_since_last_check as f64 / 1024.0)
                                                / speed_elapsed.as_secs_f64();
                                            bytes_since_last_check = 0;
                                            last_speed_check = now;
                                            Some(kbps)
                                        } else {
                                            None
                                        };

                                        if meta_changed
                                            || new_kbps.is_some()
                                            || now.duration_since(last_stats_sync)
                                                >= Duration::from_millis(250)
                                        {
                                            if let Ok(mut s) = peer_stats.lock() {
                                                s.total_bytes += bytes_since_sync;
                                                s.chunk_count += chunks_since_sync;
                                                s.detected_codec = analyzer.codec;
                                                s.resolution = analyzer.resolution.clone();
                                                s.current_fps = analyzer.current_fps;
                                                s.total_nalus = analyzer.total_nalus;
                                                s.keyframe_count = analyzer.keyframe_count;
                                                s.slice_count = analyzer.slice_count;
                                                s.last_gop_size = analyzer.last_gop_size;
                                                s.last_nalu_desc = analyzer.last_nalu_desc.clone();
                                                if let Some(kbps) = new_kbps {
                                                    s.bitrate_kbps = kbps;
                                                }
                                            }
                                            bytes_since_sync = 0;
                                            chunks_since_sync = 0;
                                            last_stats_sync = now;
                                            last_synced_codec = analyzer.codec;
                                            last_synced_res = analyzer.resolution.clone();
                                            if is_selected || wanted_profile.is_some() {
                                                client_waker
                                                    .wake_throttled(Duration::from_millis(250));
                                            }
                                        }
                                    }
                                    Err(ref e)
                                        if e.kind() == ErrorKind::WouldBlock
                                            || e.kind() == ErrorKind::TimedOut
                                            || e.kind() == ErrorKind::Interrupted =>
                                    {
                                        let is_selected =
                                            client_selected.load(Ordering::SeqCst) == conn_id;
                                        if bytes_since_sync > 0 {
                                            if let Ok(mut s) = peer_stats.lock() {
                                                s.total_bytes += bytes_since_sync;
                                                s.chunk_count += chunks_since_sync;
                                                s.detected_codec = analyzer.codec;
                                                s.resolution = analyzer.resolution.clone();
                                                s.current_fps = analyzer.current_fps;
                                                s.total_nalus = analyzer.total_nalus;
                                                s.keyframe_count = analyzer.keyframe_count;
                                                s.slice_count = analyzer.slice_count;
                                                s.last_gop_size = analyzer.last_gop_size;
                                                s.last_nalu_desc = analyzer.last_nalu_desc.clone();
                                            }
                                            bytes_since_sync = 0;
                                            chunks_since_sync = 0;
                                            last_stats_sync = Instant::now();
                                            last_synced_codec = analyzer.codec;
                                            last_synced_res = analyzer.resolution.clone();
                                            if is_selected {
                                                client_waker
                                                    .wake_throttled(Duration::from_millis(250));
                                            }
                                        }
                                        if last_data_at
                                            .map(|t| t.elapsed() >= Duration::from_millis(1500))
                                            .unwrap_or(false)
                                        {
                                            let mut zeroed = false;
                                            if let Ok(mut s) = peer_stats.lock() {
                                                if s.bitrate_kbps > 0.0 || s.current_fps > 0.0 {
                                                    s.bitrate_kbps = 0.0;
                                                    s.current_fps = 0.0;
                                                    zeroed = true;
                                                }
                                            }
                                            if zeroed {
                                                bytes_since_last_check = 0;
                                                last_speed_check = Instant::now();
                                                if is_selected {
                                                    client_waker.wake();
                                                }
                                            }
                                        }
                                        continue;
                                    }
                                    Err(_) => break,
                                }
                            }

                            // 客户端断开或服务停止，关闭解码器并彻底清理快照与资源
                            conn_stop.store(true, Ordering::SeqCst);
                            drop(decoder);

                            let fallback_id = if let Ok(mut list) = client_peers.lock() {
                                list.retain(|e| e.conn_id != conn_id);
                                list.first().map(|e| e.conn_id).unwrap_or(0)
                            } else {
                                0
                            };

                            if let Ok(mut t) = client_targets.lock() {
                                t.remove(&conn_id);
                            }
                            if let Ok(mut opt_live) = client_ffplay.lock() {
                                if opt_live
                                    .as_ref()
                                    .map(|(id, _)| *id == conn_id)
                                    .unwrap_or(false)
                                {
                                    *opt_live = None;
                                }
                            }
                            if let Ok(mut opt_rec) = rec_file.lock() {
                                if opt_rec
                                    .as_ref()
                                    .map(|(id, _, _)| *id == conn_id)
                                    .unwrap_or(false)
                                {
                                    *opt_rec = None;
                                }
                            }
                            if let Ok(mut slot) = peer_latest_frame.lock() {
                                *slot = None;
                            }
                            if let Ok(mut s) = peer_stats.lock() {
                                s.is_streaming = false;
                                s.connected_addr = None;
                                s.bitrate_kbps = 0.0;
                            }

                            let _ = client_selected.compare_exchange(
                                conn_id,
                                fallback_id,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            );

                            let _ = client_tx.try_send(VideoChannelEvent::ClientDisconnected(addr));
                            client_waker.wake();
                        });
                    }
                    Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });

        Ok(())
    }

    /// 停止视频流监听服务
    pub fn stop(&mut self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        self.selected_peer_id.store(0, Ordering::SeqCst);
        if let Ok(mut t) = self.decode_targets.lock() {
            t.clear();
        }
        if let Ok(mut list) = self.peers.lock() {
            for entry in list.drain(..) {
                entry.stop_flag.store(true, Ordering::SeqCst);
                let _ = entry.stream.shutdown(Shutdown::Both);
                if let Ok(mut slot) = entry.latest_frame.lock() {
                    *slot = None;
                }
            }
        }
        self.stop_record();
        if let Ok(mut live) = self.live_ffplay.lock() {
            *live = None;
        }
        let _ = self.event_tx.try_send(VideoChannelEvent::Stopped);
        self.waker.wake();
    }

    /// 轮询事件
    pub fn poll_events(&mut self) -> Vec<VideoChannelEvent> {
        let mut events = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            events.push(evt);
        }
        events
    }
}

impl Drop for VideoChannelController {
    fn drop(&mut self) {
        self.stop();
    }
}

fn resolve_decode_profile(
    use_explicit: &AtomicBool,
    targets: &Mutex<HashMap<u64, DecodeProfile>>,
    selected_id: &AtomicU64,
    conn_id: u64,
) -> Option<DecodeProfile> {
    if use_explicit.load(Ordering::SeqCst) {
        targets.lock().ok().and_then(|m| m.get(&conn_id).copied())
    } else if selected_id.load(Ordering::SeqCst) == conn_id {
        Some(DecodeProfile::single())
    } else {
        None
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 后台 ffmpeg 低延迟 rawvideo RGBA 解码管道（支持 GOP 引导秒切）
// ─────────────────────────────────────────────────────────────────────────────

struct DecoderPipe {
    peer_ip: IpAddr,
    profile: DecodeProfile,
    child: Option<Child>,
    current_codec: VideoCodec,
    event_tx: mpsc::SyncSender<VideoChannelEvent>,
    latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>>,
    frame_seq: Arc<AtomicU64>,
    stop_signal: Arc<AtomicBool>,
    reader_stop: Arc<AtomicBool>,
    waker: UiWaker,
    last_spawn_fail: Option<Instant>,
}

impl DecoderPipe {
    fn new(
        peer_ip: IpAddr,
        profile: DecodeProfile,
        event_tx: mpsc::SyncSender<VideoChannelEvent>,
        latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>>,
        frame_seq: Arc<AtomicU64>,
        stop_signal: Arc<AtomicBool>,
        waker: UiWaker,
    ) -> Self {
        Self {
            peer_ip,
            profile,
            child: None,
            current_codec: VideoCodec::Unknown,
            event_tx,
            latest_frame,
            frame_seq,
            stop_signal,
            reader_stop: Arc::new(AtomicBool::new(false)),
            waker,
            last_spawn_fail: None,
        }
    }

    fn feed_with_bootstrap(&mut self, bootstrap: &[u8], chunk: &[u8], codec: VideoCodec) {
        if codec == VideoCodec::Unknown {
            return;
        }
        self.ensure_started(codec);
        if let Some(ref mut child) = self.child {
            if let Some(ref mut stdin) = child.stdin {
                let mut ok = true;
                if !bootstrap.is_empty() && stdin.write_all(bootstrap).is_err() {
                    ok = false;
                }
                if ok && stdin.write_all(chunk).is_err() {
                    ok = false;
                }
                if !ok {
                    self.kill_current();
                    self.last_spawn_fail = Some(Instant::now());
                }
            }
        }
    }

    fn feed(&mut self, chunk: &[u8], codec: VideoCodec) {
        if codec == VideoCodec::Unknown {
            return;
        }
        self.ensure_started(codec);
        if let Some(ref mut child) = self.child {
            if let Some(ref mut stdin) = child.stdin {
                if stdin.write_all(chunk).is_err() {
                    self.kill_current();
                    self.last_spawn_fail = Some(Instant::now());
                }
            }
        }
    }

    fn ensure_started(&mut self, codec: VideoCodec) {
        if self.child.is_none() || self.current_codec != codec {
            let recent_fail = self.current_codec == codec
                && self
                    .last_spawn_fail
                    .map(|t| t.elapsed() < Duration::from_secs(2))
                    .unwrap_or(false);
            if !recent_fail {
                self.restart(codec);
            }
        }
    }

    fn kill_current(&mut self) {
        self.reader_stop.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn restart(&mut self, codec: VideoCodec) {
        self.kill_current();
        self.reader_stop = Arc::new(AtomicBool::new(false));
        self.current_codec = codec;

        let codec_fmt = match codec {
            VideoCodec::H265 => "hevc",
            _ => "h264",
        };
        let p = self.profile;
        let scale_pad = format!(
            "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2:black",
            p.width, p.height, p.width, p.height
        );
        let vf = match p.max_fps {
            Some(fps) => format!("fps={},{}", fps.max(1), scale_pad),
            None => scale_pad,
        };

        let mut cmd = media_command("ffmpeg", true);
        cmd.args([
            "-hide_banner",
            "-nostdin",
            "-loglevel", "fatal",
            "-probesize", "32768",
            "-analyzeduration", "0",
            "-fflags", "nobuffer",
            "-flags", "low_delay",
            "-f", codec_fmt,
            "-i", "pipe:0",
            "-an",
            "-vf", &vf,
        ]);
        if p.max_fps.is_none() {
            cmd.args(["-fps_mode", "passthrough"]);
        }
        cmd.args([
            "-f", "rawvideo",
            "-pix_fmt", "rgba",
            "-flush_packets", "1",
            "pipe:1",
        ]);
        let child_res = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();

        match child_res {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let stop = Arc::clone(&self.stop_signal);
                    let reader_stop = Arc::clone(&self.reader_stop);
                    let slot = Arc::clone(&self.latest_frame);
                    let seq = Arc::clone(&self.frame_seq);
                    let waker = self.waker.clone();
                    let w = p.width as usize;
                    let h = p.height as usize;

                    std::thread::spawn(move || {
                        read_raw_rgba_frames(stdout, w, h, stop, reader_stop, slot, seq, waker);
                    });
                }

                if let Some(stderr) = child.stderr.take() {
                    let tx = self.event_tx.clone();
                    let waker = self.waker.clone();
                    let peer_ip = self.peer_ip;
                    std::thread::spawn(move || {
                        let reader = BufReader::new(stderr);
                        let mut last_sent_line = String::new();
                        let mut last_sent_at: Option<Instant> = None;
                        for line in reader.lines().map_while(Result::ok) {
                            let t = line.trim();
                            if t.is_empty() {
                                continue;
                            }
                            let cooldown_ok = last_sent_at
                                .map(|ts| ts.elapsed() >= Duration::from_secs(2))
                                .unwrap_or(true);
                            if cooldown_ok && t != last_sent_line {
                                let _ = tx.try_send(VideoChannelEvent::Error(format!(
                                    "[{} ffmpeg解码器] {}",
                                    peer_ip, t
                                )));
                                waker.wake();
                                last_sent_line.clear();
                                last_sent_line.push_str(t);
                                last_sent_at = Some(Instant::now());
                            }
                        }
                    });
                }

                self.last_spawn_fail = None;
                self.child = Some(child);
            }
            Err(e) => {
                self.last_spawn_fail = Some(Instant::now());
                let _ = self.event_tx.try_send(VideoChannelEvent::Error(format!(
                    "[{}] 后台解码器未启用 (ffmpeg 启动失败: {})，协议分析正常进行",
                    self.peer_ip, e
                )));
                self.waker.wake();
            }
        }
    }
}

impl Drop for DecoderPipe {
    fn drop(&mut self) {
        self.kill_current();
    }
}

/// 从 ffmpeg stdout 直接读取定长 rawvideo RGBA 帧（消除 MJPEG 编解码二次开销）
#[allow(clippy::too_many_arguments)]
fn read_raw_rgba_frames<R: Read>(
    mut reader: R,
    width: usize,
    height: usize,
    stop_signal: Arc<AtomicBool>,
    reader_stop: Arc<AtomicBool>,
    latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>>,
    frame_seq: Arc<AtomicU64>,
    waker: UiWaker,
) {
    let frame_bytes = width.saturating_mul(height).saturating_mul(4);
    if frame_bytes == 0 {
        return;
    }

    while !stop_signal.load(Ordering::SeqCst) && !reader_stop.load(Ordering::SeqCst) {
        let mut rgba = vec![0u8; frame_bytes];
        match reader.read_exact(&mut rgba) {
            Ok(()) => {
                let decoded = Arc::new(DecodedFrame {
                    width,
                    height,
                    rgba,
                });
                let seq = frame_seq.fetch_add(1, Ordering::SeqCst) + 1;
                if let Ok(mut slot) = latest_frame.lock() {
                    *slot = Some((seq, decoded));
                }
                waker.wake_throttled(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
}
