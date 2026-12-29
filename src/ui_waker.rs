//! 通用 UI 唤醒器（供后台网络/解码线程在有新事件或新画面帧时按需唤醒 UI 重绘）

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct UiWakerInner {
    callback: Mutex<Option<WakeCallback>>,
    minimized: AtomicBool,
    last_throttled_wake: Mutex<Option<Instant>>,
}

impl Default for UiWakerInner {
    fn default() -> Self {
        Self {
            callback: Mutex::new(None),
            minimized: AtomicBool::new(false),
            last_throttled_wake: Mutex::new(None),
        }
    }
}

/// 线程安全的 UI 唤醒句柄（`Clone` 仅增加 `Arc` 引用计数，开销极低）
#[derive(Clone, Default)]
pub struct UiWaker {
    inner: Arc<UiWakerInner>,
}

impl UiWaker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 绑定 UI 重绘回调（如 `ctx.request_repaint()`）
    pub fn set_callback<F>(&self, f: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut cb) = self.inner.callback.lock() {
            *cb = Some(Arc::new(f));
        }
    }

    /// 同步窗口最小化状态；最小化期间 `wake_throttled` 会直接跳过以节省 GPU/CPU
    pub fn set_minimized(&self, minimized: bool) {
        self.inner.minimized.store(minimized, Ordering::SeqCst);
    }

    pub fn is_minimized(&self) -> bool {
        self.inner.minimized.load(Ordering::SeqCst)
    }

    /// 立即唤醒 UI（用于离散事件：连入/断开、控制包应答、抓拍图、心跳、错误等）
    pub fn wake(&self) {
        let cb = self.inner.callback.lock().ok().and_then(|g| g.clone());
        if let Some(f) = cb {
            f();
        }
    }

    /// 节流唤醒 UI（用于高频视频帧与码率统计；窗口最小化时跳过）
    pub fn wake_throttled(&self, min_interval: Duration) {
        if self.is_minimized() {
            return;
        }
        let should_wake = if let Ok(mut last) = self.inner.last_throttled_wake.lock() {
            let now = Instant::now();
            match *last {
                Some(prev) if now.duration_since(prev) < min_interval => false,
                _ => {
                    *last = Some(now);
                    true
                }
            }
        } else {
            false
        };
        if should_wake {
            self.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn test_wake_invokes_callback() {
        let waker = UiWaker::new();
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        waker.set_callback(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });

        waker.wake();
        waker.wake();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_wake_throttled_respects_interval_and_minimized() {
        let waker = UiWaker::new();
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        waker.set_callback(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });

        let interval = Duration::from_millis(60);
        waker.wake_throttled(interval);
        waker.wake_throttled(interval);
        assert_eq!(count.load(Ordering::SeqCst), 1);

        std::thread::sleep(Duration::from_millis(80));
        waker.set_minimized(true);
        assert!(waker.is_minimized());
        waker.wake_throttled(interval);
        assert_eq!(count.load(Ordering::SeqCst), 1);

        waker.set_minimized(false);
        assert!(!waker.is_minimized());
        waker.wake_throttled(interval);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
