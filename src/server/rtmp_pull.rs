//! RTMP 拉流模块 (本机 ffmpeg 拉取设备推送到 RTMP 服务器的流并连续解码为 RGBA 帧)
//!
//! 设计要点：
//! 1. 每次 `start()` 分配独立的停止标志、子进程槽位与状态/帧槽位，非阻塞 `stop()` 后台异步回收旧进程，
//!    彻底避免 UI 主线程卡顿及连续快速启停时的状态串写；
//! 2. 传入 `-rtmp_live live` 提升对 SRS 等实时服务器的兼容性；
//! 3. 断流重试时清空旧帧，停止时彻底清空错误提示与画面缓存；
//! 4. 后台线程直接从 ffmpeg 读取定长 rawvideo RGBA 帧写入单帧槽位（消除二次 MJPEG 编解码开销）。

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use super::media::{media_command, DecodedFrame};
use crate::ui_waker::UiWaker;

const RTMP_DEFAULT_WIDTH: usize = 960;
const RTMP_DEFAULT_HEIGHT: usize = 540;

/// 拉流状态快照 (供 UI 与总控轮询)
#[derive(Debug, Clone, Default)]
pub struct RtmpPullState {
    pub is_pulling: bool,
    pub connected: bool,
    pub last_error: Option<String>,
    pub frame_seq: u64,
    pub frames_received: u64,
}

/// 拉流事件
#[derive(Debug)]
pub enum RtmpPullEvent {
    Started(String),
    FirstFrame,
    Status(String),
    Stopped,
    Error(String),
}

struct PullSession {
    stop_flag: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
    latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>>,
    state: Arc<Mutex<RtmpPullState>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

pub struct RtmpPullController {
    session: Option<PullSession>,
    event_tx: mpsc::SyncSender<RtmpPullEvent>,
    event_rx: mpsc::Receiver<RtmpPullEvent>,
    waker: UiWaker,
}

impl Default for RtmpPullController {
    fn default() -> Self {
        Self::new()
    }
}

impl RtmpPullController {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(64);
        Self {
            session: None,
            event_tx,
            event_rx,
            waker: UiWaker::new(),
        }
    }

    pub fn set_waker(&mut self, waker: UiWaker) {
        self.waker = waker;
    }

    pub fn state(&self) -> RtmpPullState {
        self.session
            .as_ref()
            .and_then(|s| s.state.lock().ok().map(|g| g.clone()))
            .unwrap_or_default()
    }

    pub fn frame_seq(&self) -> u64 {
        self.session
            .as_ref()
            .and_then(|s| s.state.lock().ok().map(|g| g.frame_seq))
            .unwrap_or(0)
    }

    pub fn get_frame(&self) -> Option<Arc<DecodedFrame>> {
        self.session
            .as_ref()
            .and_then(|s| {
                s.latest_frame
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|(_, data)| Arc::clone(data)))
            })
    }

    pub fn poll_events(&self) -> Vec<RtmpPullEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    /// 启动 RTMP 拉流（默认 960×540）
    pub fn start(&mut self, url: &str) -> Result<(), String> {
        self.start_with_size(url, RTMP_DEFAULT_WIDTH, RTMP_DEFAULT_HEIGHT)
    }

    /// 按指定输出分辨率启动 RTMP 拉流 (非阻塞回收旧会话；新旧会话状态完全隔离)
    pub fn start_with_size(
        &mut self,
        url: &str,
        width: usize,
        height: usize,
    ) -> Result<(), String> {
        let url = url.trim();
        if url.is_empty() {
            return Err("RTMP 拉流地址为空".to_string());
        }
        let width = width.max(16);
        let height = height.max(16);

        self.stop();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let child_slot = Arc::new(Mutex::new(None));
        let latest_frame = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(RtmpPullState {
            is_pulling: true,
            connected: false,
            last_error: None,
            frame_seq: 0,
            frames_received: 0,
        }));

        let t_stop = Arc::clone(&stop_flag);
        let t_child = Arc::clone(&child_slot);
        let t_frame = Arc::clone(&latest_frame);
        let t_state = Arc::clone(&state);
        let event_tx = self.event_tx.clone();
        let waker = self.waker.clone();
        let url_owned = url.to_string();

        let handle = std::thread::Builder::new()
            .name("rtmp-pull".to_string())
            .spawn(move || {
                worker_loop(
                    url_owned, width, height, t_stop, t_child, t_frame, t_state, event_tx, waker,
                );
            })
            .map_err(|e| format!("创建 RTMP 拉流线程失败: {}", e))?;

        self.session = Some(PullSession {
            stop_flag,
            child_slot,
            latest_frame,
            state,
            worker: Some(handle),
        });

        let _ = self.event_tx.try_send(RtmpPullEvent::Started(url.to_string()));
        self.waker.wake();
        Ok(())
    }

    /// 非阻塞停止 RTMP 拉流：立即置位停止标志并清空当前状态，后台线程异步回收 ffmpeg 进程
    pub fn stop(&mut self) {
        let Some(mut sess) = self.session.take() else {
            return;
        };

        sess.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut lf) = sess.latest_frame.lock() {
            *lf = None;
        }
        if let Ok(mut st) = sess.state.lock() {
            st.is_pulling = false;
            st.connected = false;
            st.last_error = None;
            st.frame_seq = 0;
        }

        let child_slot = Arc::clone(&sess.child_slot);
        let worker = sess.worker.take();
        let _ = std::thread::Builder::new()
            .name("rtmp-reap".to_string())
            .spawn(move || {
                let child_opt = child_slot.lock().ok().and_then(|mut g| g.take());
                if let Some(mut child) = child_opt {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                if let Some(handle) = worker {
                    let _ = handle.join();
                }
            });

        let _ = self.event_tx.try_send(RtmpPullEvent::Stopped);
        self.waker.wake();
    }
}

impl Drop for RtmpPullController {
    fn drop(&mut self) {
        if let Some(mut sess) = self.session.take() {
            sess.stop_flag.store(true, Ordering::SeqCst);
            let child_opt = sess.child_slot.lock().ok().and_then(|mut g| g.take());
            if let Some(mut child) = child_opt {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Some(handle) = sess.worker.take() {
                let _ = handle.join();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    url: String,
    width: usize,
    height: usize,
    stop_flag: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
    latest_frame: Arc<Mutex<Option<(u64, Arc<DecodedFrame>)>>>,
    state: Arc<Mutex<RtmpPullState>>,
    event_tx: mpsc::SyncSender<RtmpPullEvent>,
    waker: UiWaker,
) {
    let mut last_err_logged = String::new();
    let mut first_frame_reported = false;
    let mut consecutive_failures: u32 = 0;

    // 启动前给板端留出 600ms 连接 SRS 并推流的宽限窗口（可被 stop_flag 立即打断）
    for _ in 0..3 {
        if stop_flag.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let vf = format!(
        "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2:black",
        width, height, width, height
    );
    let frame_bytes = width.saturating_mul(height).saturating_mul(4);

    while !stop_flag.load(Ordering::SeqCst) {
        let child_res = media_command("ffmpeg", true)
            .args([
                "-hide_banner",
                "-loglevel",
                "warning",
                "-nostdin",
                "-probesize",
                "32768",
                "-analyzeduration",
                "0",
                "-fflags",
                "nobuffer",
                "-flags",
                "low_delay",
                "-rtmp_live",
                "live",
                "-rw_timeout",
                "5000000",
                "-i",
                &url,
                "-an",
                "-vf",
                &vf,
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-flush_packets",
                "1",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();

        let mut child = match child_res {
            Ok(c) => c,
            Err(e) => {
                if !stop_flag.load(Ordering::SeqCst) {
                    let msg = format!("ffmpeg 启动失败: {}", e);
                    if let Ok(mut st) = state.lock() {
                        st.is_pulling = false;
                        st.last_error = Some(msg.clone());
                    }
                    let _ = event_tx.try_send(RtmpPullEvent::Error(msg));
                    waker.wake();
                }
                return;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // 在持有 child_slot 锁期间复核 stop_flag，消除 stop() 与 spawn() 之间的竞态窗口
        let aborted_before_run = match child_slot.lock() {
            Ok(mut slot) => {
                if stop_flag.load(Ordering::SeqCst) {
                    drop(slot);
                    let _ = child.kill();
                    let _ = child.wait();
                    true
                } else {
                    *slot = Some(child);
                    false
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                true
            }
        };
        if aborted_before_run {
            break;
        }

        // stderr 收集线程：只保留最后一条非空告警，用于日志与悬停提示
        let stderr_shared = Arc::new(Mutex::new(String::new()));
        let stderr_thread = stderr.map(|se| {
            let shared = Arc::clone(&stderr_shared);
            std::thread::spawn(move || {
                let reader = BufReader::new(se);
                for line in reader.lines().map_while(Result::ok) {
                    let t = line.trim().to_string();
                    if !t.is_empty() {
                        if let Ok(mut g) = shared.lock() {
                            *g = t;
                        }
                    }
                }
            })
        });

        if let Some(mut out) = stdout {
            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                let mut rgba = vec![0u8; frame_bytes];
                match out.read_exact(&mut rgba) {
                    Ok(()) => {
                        if stop_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        let decoded = Arc::new(DecodedFrame {
                            width,
                            height,
                            rgba,
                        });
                        let seq = if let Ok(mut st) = state.lock() {
                            st.frame_seq += 1;
                            st.frames_received += 1;
                            st.connected = true;
                            st.last_error = None;
                            st.frame_seq
                        } else {
                            0
                        };
                        if let Ok(mut lf) = latest_frame.lock() {
                            *lf = Some((seq, decoded));
                        }
                        waker.wake_throttled(Duration::from_millis(20));

                        if !first_frame_reported {
                            first_frame_reported = true;
                            let _ = event_tx.try_send(RtmpPullEvent::FirstFrame);
                            waker.wake();
                        }
                        consecutive_failures = 0;
                    }
                    Err(_) => break,
                }
            }
        }

        // 回收 ffmpeg 子进程
        let child_opt = child_slot.lock().ok().and_then(|mut g| g.take());
        if let Some(mut c) = child_opt {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(t) = stderr_thread {
            let _ = t.join();
        }

        if stop_flag.load(Ordering::SeqCst) {
            break;
        }

        // 断流/失败：立即清空旧定格帧并记录原因，2 秒后自动重连
        if let Ok(mut lf) = latest_frame.lock() {
            *lf = None;
        }
        let err_text = {
            let t = stderr_shared
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            if t.is_empty() {
                "RTMP 流未就绪或已断开，正在重试...".to_string()
            } else {
                t
            }
        };
        if let Ok(mut st) = state.lock() {
            st.connected = false;
            st.last_error = Some(err_text.clone());
            st.frame_seq = 0;
        }
        consecutive_failures = consecutive_failures.saturating_add(1);
        if consecutive_failures < 3 {
            let _ = event_tx.try_send(RtmpPullEvent::Status(format!(
                "等待设备 RTMP 推流就绪，正在重试 ({}/2)...",
                consecutive_failures
            )));
            waker.wake();
        } else if err_text != last_err_logged {
            let _ = event_tx.try_send(RtmpPullEvent::Error(err_text.clone()));
            waker.wake();
            last_err_logged = err_text;
        }

        for _ in 0..10 {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    if !stop_flag.load(Ordering::SeqCst) {
        if let Ok(mut st) = state.lock() {
            st.is_pulling = false;
            st.connected = false;
        }
    }
}
