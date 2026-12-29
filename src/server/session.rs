//! 单个客户端连接会话管理

use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 已接入的客户端会话
pub struct ClientSession {
    pub id: usize,
    pub addr: SocketAddr,
    pub connected_at: Instant,
    sender: mpsc::SyncSender<Vec<u8>>,
    shutdown_handle: Option<TcpStream>,
}

impl ClientSession {
    pub fn new(
        id: usize,
        addr: SocketAddr,
        stream: TcpStream,
        err_sender: mpsc::SyncSender<SocketAddr>,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let shutdown_handle = stream.try_clone().ok();
        let mut write_stream = stream;
        let _ = write_stream.set_write_timeout(Some(Duration::from_secs(5)));

        // 启动专属写入线程，避免网络 I/O 阻塞主 UI 线程
        std::thread::spawn(move || {
            while let Ok(data) = rx.recv() {
                if write_stream.write_all(&data).is_err() {
                    let _ = err_sender.try_send(addr);
                    break;
                }
            }
        });

        Self {
            id,
            addr,
            connected_at: Instant::now(),
            sender: tx,
            shutdown_handle,
        }
    }

    /// 向该客户端投递原始字节数据（有界队列，避免半开连接堆积内存）
    pub fn send(&self, data: Vec<u8>) -> Result<(), String> {
        self.sender.try_send(data).map_err(|e| match e {
            mpsc::TrySendError::Full(_) => "发送队列已满，可能对端阻塞或已断开".to_string(),
            mpsc::TrySendError::Disconnected(_) => "发送队列已断开".to_string(),
        })
    }

    /// 主动关闭底层套接字，唤醒阻塞在 read() 上的读线程
    pub fn close(&self) {
        if let Some(ref s) = self.shutdown_handle {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for ClientSession {
    fn drop(&mut self) {
        self.close();
    }
}

