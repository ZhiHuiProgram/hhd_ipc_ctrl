//! 媒体工具与帧解码公共模块（ffmpeg/ffplay 路径解析、无黑框启动、增量 JPEG 切帧与后台 RGBA 解码）

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

const MAX_JPEG_BUFFER_BYTES: usize = 8 * 1024 * 1024;
const IDLE_GARBAGE_LIMIT_BYTES: usize = 256 * 1024;
const SHRUNK_CAPACITY_BYTES: usize = 256 * 1024;

/// 后台线程已完成解码的 RGBA 画面帧，UI 线程可直接零解码上传纹理
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// 将 JPEG / PNG 等内存图片字节解码为 RGBA 像素帧
pub fn decode_image_to_rgba(bytes: &[u8]) -> Option<Arc<DecodedFrame>> {
    let img = image::load_from_memory(bytes).ok()?;
    let width = img.width() as usize;
    let height = img.height() as usize;
    if width == 0 || height == 0 {
        return None;
    }
    let rgba = img.to_rgba8().into_raw();
    Some(Arc::new(DecodedFrame {
        width,
        height,
        rgba,
    }))
}

/// 创建外部媒体工具命令（优先查找 exe 同目录与当前工作目录，找不到再回退 PATH）
/// 在 Windows 上当 `hide_window == true` 时附加 `CREATE_NO_WINDOW`，避免后台拉起黑框闪烁
pub fn media_command(tool: &str, hide_window: bool) -> Command {
    let exe_name = if cfg!(target_os = "windows") && !tool.ends_with(".exe") {
        format!("{}.exe", tool)
    } else {
        tool.to_string()
    };

    let mut resolved: Option<PathBuf> = None;
    if let Ok(cur_exe) = std::env::current_exe() {
        if let Some(parent) = cur_exe.parent() {
            let candidate = parent.join(&exe_name);
            if candidate.is_file() {
                resolved = Some(candidate);
            }
        }
    }
    if resolved.is_none() {
        let local = PathBuf::from(&exe_name);
        if local.is_file() {
            resolved = Some(local);
        }
    }

    let mut cmd = match resolved {
        Some(path) => Command::new(path),
        None => Command::new(tool),
    };

    #[cfg(target_os = "windows")]
    if hide_window {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    #[cfg(not(target_os = "windows"))]
    let _ = hide_window;

    cmd
}

/// 增量式 MJPEG 流切帧器（按 SOI 0xFF 0xD8 / EOI 0xFF 0xD9 边界切分，避免每次 read 从头全扫）
pub struct JpegStreamExtractor {
    buffer: Vec<u8>,
    soi_start: Option<usize>,
    scan_pos: usize,
}

impl JpegStreamExtractor {
    pub fn new(initial_capacity: usize) -> Self {
        Self {
            buffer: Vec::with_capacity(initial_capacity),
            soi_start: None,
            scan_pos: 0,
        }
    }

    /// 喂入新收到的字节片段，每切出完整一帧就通过切片回调交由调用方处理（无中间 Vec 拷贝）
    pub fn feed(&mut self, chunk: &[u8], mut on_frame: impl FnMut(&[u8])) {
        self.buffer.extend_from_slice(chunk);

        loop {
            if self.soi_start.is_none() {
                let start_from = self.scan_pos;
                if self.buffer.len() < start_from + 2 {
                    break;
                }
                match self.buffer[start_from..]
                    .windows(2)
                    .position(|w| w == [0xFF, 0xD8])
                {
                    Some(rel) => {
                        let pos = start_from + rel;
                        self.soi_start = Some(pos);
                        self.scan_pos = pos + 2;
                    }
                    None => {
                        if self.buffer.len() > IDLE_GARBAGE_LIMIT_BYTES {
                            self.buffer.clear();
                            self.scan_pos = 0;
                        } else {
                            self.scan_pos = self.buffer.len().saturating_sub(1);
                        }
                        break;
                    }
                }
            }

            let start = match self.soi_start {
                Some(s) => s,
                None => break,
            };

            let eoi_from = self.scan_pos.max(start + 2);
            if self.buffer.len() < eoi_from + 2 {
                break;
            }

            match self.buffer[eoi_from..]
                .windows(2)
                .position(|w| w == [0xFF, 0xD9])
            {
                Some(rel) => {
                    let end = eoi_from + rel + 2;
                    on_frame(&self.buffer[start..end]);
                    self.buffer.drain(0..end);
                    self.soi_start = None;
                    self.scan_pos = 0;
                }
                None => {
                    if start > 0 {
                        self.buffer.drain(0..start);
                        self.soi_start = Some(0);
                    }
                    self.scan_pos = self.buffer.len().saturating_sub(1).max(2);

                    if self.buffer.len() > MAX_JPEG_BUFFER_BYTES {
                        self.buffer.clear();
                        self.buffer.shrink_to(SHRUNK_CAPACITY_BYTES);
                        self.soi_start = None;
                        self.scan_pos = 0;
                    }
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jpeg_extractor_fragmented_and_garbage_prefix() {
        let mut extractor = JpegStreamExtractor::new(64);
        let mut stream = vec![0x00, 0x11, 0x22, 0xFF]; // 垃圾前缀 + 半个 SOI
        let frame1 = vec![0xFF, 0xD8, 0x01, 0x02, 0x03, 0xFF, 0xD9];
        let frame2 = vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9];
        stream.extend_from_slice(&frame1);
        stream.extend_from_slice(&[0x99, 0x88]); // 帧间垃圾
        stream.extend_from_slice(&frame2);

        let mut extracted = Vec::new();
        // 逐字节投递，覆盖所有 SOI / EOI 跨分片边界
        for b in &stream {
            extractor.feed(&[*b], |f| extracted.push(f.to_vec()));
        }

        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0], frame1);
        assert_eq!(extracted[1], frame2);
    }

    #[test]
    fn test_jpeg_extractor_resets_oversized_malformed_stream() {
        let mut extractor = JpegStreamExtractor::new(1024);
        let mut frames = Vec::new();
        extractor.feed(&[0xFF, 0xD8], |f| frames.push(f.to_vec()));

        // 连续喂入超过 8MB 的无 EOI 畸形数据
        let chunk = vec![0x42u8; 1024 * 1024];
        for _ in 0..9 {
            extractor.feed(&chunk, |f| frames.push(f.to_vec()));
        }
        assert!(frames.is_empty());
        assert!(extractor.buffer.len() <= MAX_JPEG_BUFFER_BYTES);
        assert!(extractor.soi_start.is_none());

        // 重置后仍能正常切出新帧
        let valid = vec![0xFF, 0xD8, 0x10, 0x20, 0xFF, 0xD9];
        extractor.feed(&valid, |f| frames.push(f.to_vec()));
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], valid);
    }
}
