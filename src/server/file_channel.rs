//! 通道 1：图片与识别文件接收通道服务 (监听 PORT + 1，默认 9001)

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use super::media::{decode_image_to_rgba, DecodedFrame};
use crate::protocol::constants::FILE_TRANSFER_MAGIC;
use crate::protocol::file_header::{calculate_crc32, FileHeader};
use crate::protocol::plate_decoder::{decode_plate_result, DecodedPlate};
use crate::ui_waker::UiWaker;

/// 单个上传文件大小上限 (32 MB)，防止畸形包头导致瞬间 OOM
const MAX_FILE_SIZE: u64 = 32 * 1024 * 1024;

/// 接收到的图片数据结构
#[derive(Debug, Clone)]
pub struct ReceivedPicture {
    pub from_addr: SocketAddr,
    pub filename: String,
    pub result: String,
    pub decoded_plate: DecodedPlate,
    pub axis: u16,
    pub file_size: u64,
    pub raw_jpeg: Vec<u8>,
    pub decoded_image: Option<Arc<DecodedFrame>>,
    pub saved_path: PathBuf,
    pub saved_to_disk: bool,
}

/// 文件传输通道事件
#[derive(Debug)]
pub enum FileChannelEvent {
    Started(u16),
    Stopped,
    ClientConnected(SocketAddr),
    ClientDisconnected(SocketAddr),
    PictureReceived(ReceivedPicture),
    Error(String),
}

struct ActiveStreamGuard {
    conn_id: u64,
    active_streams: Arc<Mutex<Vec<(u64, SocketAddr, TcpStream)>>>,
}

impl Drop for ActiveStreamGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = self.active_streams.lock() {
            list.retain(|(id, _, _)| *id != self.conn_id);
        }
    }
}

/// 文件接收通道控制器
pub struct FileChannelController {
    stop_signal: Arc<AtomicBool>,
    active_streams: Arc<Mutex<Vec<(u64, SocketAddr, TcpStream)>>>,
    next_conn_id: Arc<AtomicU64>,
    /// 最新一张完整图片（含 JPEG 字节），只保留单槽位，防止 UI 暂停时内存无限增长
    latest_picture: Arc<Mutex<Option<(u64, ReceivedPicture)>>>,
    picture_seq: Arc<AtomicU64>,
    /// 是否将抓拍 JPG 落盘保存（默认 false，与 .h264 存盘开关一致）
    save_to_disk: Arc<AtomicBool>,
    event_tx: mpsc::SyncSender<FileChannelEvent>,
    event_rx: mpsc::Receiver<FileChannelEvent>,
    waker: UiWaker,
}

impl Default for FileChannelController {
    fn default() -> Self {
        Self::new()
    }
}

impl FileChannelController {
    pub fn new() -> Self {
        let (event_tx, event_rx) = mpsc::sync_channel(64);
        Self {
            stop_signal: Arc::new(AtomicBool::new(false)),
            active_streams: Arc::new(Mutex::new(Vec::new())),
            next_conn_id: Arc::new(AtomicU64::new(0)),
            latest_picture: Arc::new(Mutex::new(None)),
            picture_seq: Arc::new(AtomicU64::new(0)),
            save_to_disk: Arc::new(AtomicBool::new(false)),
            event_tx,
            event_rx,
            waker: UiWaker::new(),
        }
    }

    pub fn set_waker(&mut self, waker: UiWaker) {
        self.waker = waker;
    }

    pub fn is_saving_pictures(&self) -> bool {
        self.save_to_disk.load(Ordering::SeqCst)
    }

    pub fn set_save_pictures(&self, enabled: bool) {
        self.save_to_disk.store(enabled, Ordering::SeqCst);
    }

    /// 获取最新一张完整图片（若序号比调用方更新）
    pub fn latest_picture_since(&self, last_seq: u64) -> Option<(u64, ReceivedPicture)> {
        let slot = self.latest_picture.lock().ok()?;
        match slot.as_ref() {
            Some((seq, pic)) if *seq != last_seq => Some((*seq, pic.clone())),
            _ => None,
        }
    }

    /// 获取当前已连入文件通道的客户端地址列表
    pub fn connected_clients(&self) -> Vec<SocketAddr> {
        self.active_streams
            .lock()
            .map(|list| list.iter().map(|(_, addr, _)| *addr).collect())
            .unwrap_or_default()
    }

    /// 启动文件监听服务
    pub fn start(&mut self, port: u16) -> Result<(), String> {
        // 每次启动使用独立的停止信号，避免重复启停时旧线程看不到新信号而残留
        let new_stop = Arc::new(AtomicBool::new(false));
        self.stop_signal = Arc::clone(&new_stop);
        let stop_signal = new_stop;
        let event_tx = self.event_tx.clone();
        let active_streams = Arc::clone(&self.active_streams);
        let next_conn_id = Arc::clone(&self.next_conn_id);
        let latest_picture = Arc::clone(&self.latest_picture);
        let picture_seq = Arc::clone(&self.picture_seq);
        let save_to_disk = Arc::clone(&self.save_to_disk);
        let waker = self.waker.clone();

        let bind_addr = format!("0.0.0.0:{}", port);
        let listener = match TcpListener::bind(&bind_addr) {
            Ok(l) => l,
            Err(e) => {
                let msg = format!("文件通道(图片)绑定 0.0.0.0:{} 失败: {}", port, e);
                let _ = event_tx.try_send(FileChannelEvent::Error(msg.clone()));
                waker.wake();
                return Err(msg);
            }
        };

        let _ = listener.set_nonblocking(true);
        let _ = event_tx.try_send(FileChannelEvent::Started(port));
        waker.wake();

        // 确保保存目录存在
        let save_dir = PathBuf::from("captures");
        let _ = fs::create_dir_all(&save_dir);

        std::thread::spawn(move || {
            while !stop_signal.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, addr)) => {
                        let conn_id = next_conn_id.fetch_add(1, Ordering::SeqCst) + 1;
                        if let Ok(cloned) = stream.try_clone() {
                            if let Ok(mut list) = active_streams.lock() {
                                // 仅对非回环地址清理同一台设备的旧残留文件通道连接；不同 IP 设备和平共存
                                if !addr.ip().is_loopback() {
                                    let mut kept = Vec::with_capacity(list.len() + 1);
                                    for (id, old_addr, old_stream) in list.drain(..) {
                                        if old_addr.ip() == addr.ip() {
                                            let _ = old_stream.shutdown(Shutdown::Both);
                                        } else {
                                            kept.push((id, old_addr, old_stream));
                                        }
                                    }
                                    *list = kept;
                                }
                                list.push((conn_id, addr, cloned));
                            }
                        }

                        let _ = event_tx.try_send(FileChannelEvent::ClientConnected(addr));
                        waker.wake();
                        let client_tx = event_tx.clone();
                        let client_waker = waker.clone();
                        let client_stop = Arc::clone(&stop_signal);
                        let client_active = Arc::clone(&active_streams);
                        let client_latest_picture = Arc::clone(&latest_picture);
                        let client_picture_seq = Arc::clone(&picture_seq);
                        let client_save_to_disk = Arc::clone(&save_to_disk);
                        let dir = save_dir.clone();

                        std::thread::spawn(move || {
                            let _guard = ActiveStreamGuard {
                                conn_id,
                                active_streams: client_active,
                            };
                            let _ = stream.set_nonblocking(false);
                            // 使用 500ms 短读超时配合可中断读取：空闲时不断开长连接，但 stop() 时可及时退出
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

                            while !client_stop.load(Ordering::SeqCst) {
                                // 1. 读取初始 FileHeader (232 字节)，空闲阶段允许无限等待但不阻塞停止信号
                                let mut header_bytes = [0u8; 232];
                                match read_exact_interruptible(
                                    &mut stream,
                                    &mut header_bytes,
                                    &client_stop,
                                    true,
                                    Duration::from_secs(15),
                                ) {
                                    Ok(true) => {}
                                    Ok(false) => break,
                                    Err(_) => break,
                                }

                                let header = FileHeader::from_bytes(&header_bytes);
                                if header.magic != FILE_TRANSFER_MAGIC {
                                    let _ = client_tx.try_send(FileChannelEvent::Error(format!(
                                        "[{}] 非法文件头魔数: 0x{:08X}",
                                        addr.ip(),
                                        header.magic
                                    )));
                                    client_waker.wake();
                                    break;
                                }

                                // 校验文件长度上限，防止畸形包头导致瞬间分配数 GB 内存
                                if header.file_size == 0 || header.file_size > MAX_FILE_SIZE {
                                    let _ = client_tx.try_send(FileChannelEvent::Error(format!(
                                        "[{}] 非法文件大小: {} 字节 (上限 {} 字节)",
                                        addr.ip(),
                                        header.file_size,
                                        MAX_FILE_SIZE
                                    )));
                                    client_waker.wake();
                                    break;
                                }

                                // 2. 发送应答头 (确认接收: file_status = 1)
                                let mut ack_header = FileHeader::default();
                                ack_header.magic = FILE_TRANSFER_MAGIC;
                                ack_header.axis = header.axis;
                                ack_header.file_status = 1;
                                ack_header.sn = header.sn;
                                if stream.write_all(&ack_header.to_bytes()).is_err() {
                                    break;
                                }

                                // 3. 接收客户端的二次确认头 (15 秒传输超时)
                                let mut confirm_bytes = [0u8; 232];
                                match read_exact_interruptible(
                                    &mut stream,
                                    &mut confirm_bytes,
                                    &client_stop,
                                    false,
                                    Duration::from_secs(15),
                                ) {
                                    Ok(true) => {}
                                    Ok(false) | Err(_) => break,
                                }

                                // 4. 接收文件实际二进制内容 (15 秒传输超时)
                                let file_size = header.file_size as usize;
                                let mut file_data = vec![0u8; file_size];
                                match read_exact_interruptible(
                                    &mut stream,
                                    &mut file_data,
                                    &client_stop,
                                    false,
                                    Duration::from_secs(15),
                                ) {
                                    Ok(true) => {}
                                    Ok(false) => break,
                                    Err(_) => {
                                        let _ = client_tx.try_send(FileChannelEvent::Error(
                                            format!(
                                                "[{}] 文件数据接收未完整 (期望: {} 字节)",
                                                addr.ip(),
                                                file_size
                                            ),
                                        ));
                                        client_waker.wake();
                                        break;
                                    }
                                }

                                // 5. 校验 CRC32
                                let actual_crc = calculate_crc32(&file_data);
                                if actual_crc != header.crc32 {
                                    let _ = client_tx.try_send(FileChannelEvent::Error(format!(
                                        "[{}] 文件 CRC32 校验失败: 期望 0x{:08X}, 实际 0x{:08X}",
                                        addr.ip(),
                                        header.crc32,
                                        actual_crc
                                    )));
                                    client_waker.wake();
                                    continue;
                                }

                                // 6. 保存图片至本地磁盘（剥离路径前缀，防止目录穿越）
                                let filename = header.get_filename_str();
                                let clean_filename = Path::new(&filename)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .filter(|s| !s.is_empty())
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| {
                                        format!("capture_{}.jpg", chrono_fallback_timestamp())
                                    });

                                let (saved_to_disk, target_path) =
                                    if client_save_to_disk.load(Ordering::SeqCst) {
                                        let ip_dir =
                                            dir.join(addr.ip().to_string().replace(['.', ':'], "_"));
                                        let _ = fs::create_dir_all(&ip_dir);
                                        let path = ip_dir.join(&clean_filename);
                                        let ok = fs::write(&path, &file_data).is_ok();
                                        (ok, if ok { path } else { PathBuf::new() })
                                    } else {
                                        (false, PathBuf::new())
                                    };

                                let result_str = header.get_result_str();
                                let decoded_plate = decode_plate_result(&result_str);
                                let decoded_image = decode_image_to_rgba(&file_data);

                                let meta_pic = ReceivedPicture {
                                    from_addr: addr,
                                    filename: clean_filename.clone(),
                                    result: result_str.clone(),
                                    decoded_plate: decoded_plate.clone(),
                                    axis: header.axis,
                                    file_size: header.file_size,
                                    raw_jpeg: Vec::new(),
                                    decoded_image: None,
                                    saved_path: target_path.clone(),
                                    saved_to_disk,
                                };
                                let full_pic = ReceivedPicture {
                                    from_addr: addr,
                                    filename: clean_filename,
                                    result: result_str,
                                    decoded_plate,
                                    axis: header.axis,
                                    file_size: header.file_size,
                                    raw_jpeg: file_data,
                                    decoded_image,
                                    saved_path: target_path,
                                    saved_to_disk,
                                };

                                let seq = client_picture_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                if let Ok(mut slot) = client_latest_picture.lock() {
                                    *slot = Some((seq, full_pic));
                                }

                                // 事件队列仅传轻量元数据，不包含整张 JPEG
                                let _ = client_tx
                                    .try_send(FileChannelEvent::PictureReceived(meta_pic));
                                client_waker.wake();
                            }

                            let _ = client_tx.try_send(FileChannelEvent::ClientDisconnected(addr));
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

    /// 停止文件监听服务
    pub fn stop(&mut self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        if let Ok(mut list) = self.active_streams.lock() {
            for (_, _, stream) in list.drain(..) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        if let Ok(mut slot) = self.latest_picture.lock() {
            *slot = None;
        }
        let _ = self.event_tx.try_send(FileChannelEvent::Stopped);
        self.waker.wake();
    }

    /// 轮询事件
    pub fn poll_events(&mut self) -> Vec<FileChannelEvent> {
        let mut events = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            events.push(evt);
        }
        events
    }
}

impl Drop for FileChannelController {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 可中断的定长读取：
/// - `idle_wait == true` 时，在尚未收到首字节前遇超时会持续等待并检查 `stop` 标志，不主动断开长连接；
/// - 一旦开始接收数据（或 `idle_wait == false`），超过 `active_timeout` 则返回超时错误。
fn read_exact_interruptible(
    stream: &mut TcpStream,
    buf: &mut [u8],
    stop: &AtomicBool,
    idle_wait: bool,
    active_timeout: Duration,
) -> std::io::Result<bool> {
    let mut filled = 0usize;
    let started = Instant::now();
    let mut first_byte_at: Option<Instant> = None;

    while filled < buf.len() {
        if stop.load(Ordering::SeqCst) {
            return Ok(false);
        }
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => {
                if first_byte_at.is_none() {
                    first_byte_at = Some(Instant::now());
                }
                filled += n;
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                if idle_wait && filled == 0 {
                    continue;
                }
                let ref_time = first_byte_at.unwrap_or(started);
                if ref_time.elapsed() >= active_timeout {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn chrono_fallback_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
