//! 捕获后端抽象。
//!
//! 真实的 WGC（Windows Graphics Capture）实现需要 `wgc` feature 与 Windows SDK；
//! 本模块先定义**与平台无关的契约**，让环形缓冲、生命周期管理可以被完整测试，
//! 而不必在 CI 上开一块显卡。
//!
//! # 后端选型顺序（与提示词一致）
//!
//! 1. `WGC` —— 窗口/显示器级捕获，零拷贝拿到 `ID3D11Texture2D`；
//! 2. `DDAGrab` —— 桌面复制，作为 WGC 不可用时的回退；
//! 3. `GDI` —— 最后兜底，CPU 拷贝，帧率与色彩都会打折。
//!
//! 编码顺序同理：NVENC → AMF → QSV → `Media Foundation` → `libx264`。

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 帧率。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRate {
    /// 每秒帧数。
    pub fps: u32,
}

impl FrameRate {
    /// 60 fps（默认）。
    pub const FPS60: Self = Self { fps: 60 };
    /// 30 fps（省资源档）。
    pub const FPS30: Self = Self { fps: 30 };

    /// 单帧间隔。
    #[must_use]
    pub fn interval(self) -> Duration {
        if self.fps == 0 {
            return Duration::from_millis(16);
        }
        Duration::from_nanos(1_000_000_000 / u64::from(self.fps))
    }

    /// 校验帧率是否在支持的区间。
    #[must_use]
    pub fn is_supported(self) -> bool {
        (30..=240).contains(&self.fps)
    }
}

impl Default for FrameRate {
    fn default() -> Self {
        Self::FPS60
    }
}

/// 捕获配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureConfig {
    /// 目标窗口标题或进程名（用于 WGC 选择）。
    pub target: CaptureTarget,
    /// 帧率。
    pub frame_rate: FrameRate,
    /// 目标码率（bit/s）。
    pub bitrate: u64,
    /// 是否同时采集系统声音。
    pub capture_system_audio: bool,
    /// 是否采集麦克风。
    pub capture_microphone: bool,
    /// GoP 长度（秒）。导出对齐精度直接由它决定。
    pub gop_seconds: u32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            target: CaptureTarget::Monitor { index: 0 },
            frame_rate: FrameRate::FPS60,
            bitrate: 20_000_000,
            capture_system_audio: true,
            capture_microphone: false,
            gop_seconds: 2,
        }
    }
}

/// 捕获目标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureTarget {
    /// 整块显示器。
    Monitor {
        /// 显示器序号（0 起）。
        index: u32,
    },
    /// 指定进程的主窗口（WGC 按 PID 匹配，避免抓错同名窗口）。
    Process {
        /// 进程名，如 `cs2.exe`。
        exe_name: String,
    },
    /// 指定窗口句柄（调试用）。
    Window {
        /// `HWND` 的数值形式。
        hwnd: u64,
    },
}

impl CaptureTarget {
    /// 展示名。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Monitor { index } => format!("显示器 #{index}"),
            Self::Process { exe_name } => format!("进程 {exe_name}"),
            Self::Window { hwnd } => format!("窗口 0x{hwnd:X}"),
        }
    }
}

/// 捕获运行统计。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CaptureStats {
    /// 已采集帧数。
    pub frames: u64,
    /// 已丢弃帧数（采集追不上编码）。
    pub dropped_frames: u64,
    /// 已产出字节。
    pub bytes: u64,
    /// 实际帧率（滑动平均）。
    pub effective_fps: f64,
}

impl CaptureStats {
    /// 丢帧率（0.0..=1.0）。
    #[must_use]
    pub fn drop_ratio(&self) -> f64 {
        let total = self.frames + self.dropped_frames;
        if total == 0 {
            0.0
        } else {
            self.dropped_frames as f64 / total as f64
        }
    }

    /// 丢帧是否已到「需要提示用户」的程度（> 5%）。
    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.drop_ratio() > 0.05
    }
}

/// 一帧被捕获的原始画面（平台无关的描述）。
///
/// 各后端的纹理类型不同（WGC 是 `ID3D11Texture2D`，DDA 是 `ID3D11Texture2D`，
/// GDI 是 `HBITMAP`）。为了让上层不关心细节，这里只暴露**通用元数据**，
/// 真实纹理由各后端自己的访问器提供（见 `wgc::WgcBackend::try_acquire_frame`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// 帧宽。
    pub width: u32,
    /// 帧高。
    pub height: u32,
    /// 采集时刻。
    pub captured_at: gm_core::Timestamp,
}

impl FrameInfo {
    /// 帧面积（像素数）。
    #[must_use]
    pub fn pixel_count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// 捕获后端契约。
///
/// 实现可以是 WGC、DDA、GDI，或测试用的假后端。
/// 所有方法都必须能被安全地重复调用（`start` 幂等、`stop` 幂等）。
pub trait CaptureBackend: Send {
    /// 后端名称，写入日志与界面。
    fn name(&self) -> &'static str;

    /// 用指定配置启动捕获；返回实际生效的配置（分辨率/帧率可能与请求不同）。
    ///
    /// 默认实现忽略配置——假后端与简易后端用得上。
    fn start_with_config(&mut self, config: CaptureConfig) -> Result<CaptureConfig, String> {
        let _ = config;
        self.start()
    }

    /// 启动捕获；返回实际生效的配置。
    fn start(&mut self) -> Result<CaptureConfig, String>;

    /// 停止并**同步**释放所有显存与编码器资源。
    ///
    /// 这里刻意要求同步：游戏退出时若只是「通知一下」，进程可能在资源释放前消失，
    /// 显存泄漏就成了僵尸进程的经典来源。
    fn stop(&mut self);

    /// 是否正在运行。
    fn is_running(&self) -> bool;

    /// 当前统计。
    fn stats(&self) -> CaptureStats;

    /// 尝试取下一帧的**元数据**；无新帧时返回 `Ok(None)`。
    ///
    /// 默认返回 `None`——不支持帧轮询的后端（例如只做统计探测的后端）用得上。
    /// 需要的后端覆盖它并自行暴露纹理。
    fn next_frame_info(&mut self) -> Result<Option<FrameInfo>, String> {
        Ok(None)
    }
}

/// 测试用假后端：不碰显卡，但完整实现状态机。
///
/// 放在 lib 里而不是 `#[cfg(test)]`，是为了让上层编排层也能用它做集成测试。
#[derive(Debug, Default)]
pub struct MockBackend {
    running: bool,
    stats: CaptureStats,
}

impl MockBackend {
    /// 构造。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 模拟产出若干帧。
    pub fn simulate_frames(&mut self, frames: u64, dropped: u64, bytes_per_frame: u64) {
        if !self.running {
            return;
        }
        self.stats.frames += frames;
        self.stats.dropped_frames += dropped;
        self.stats.bytes += frames * bytes_per_frame;
        let total = self.stats.frames + self.stats.dropped_frames;
        self.stats.effective_fps = if total == 0 {
            0.0
        } else {
            self.stats.frames as f64 / total as f64 * 60.0
        };
    }
}

impl CaptureBackend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn start(&mut self) -> Result<CaptureConfig, String> {
        self.running = true;
        Ok(CaptureConfig::default())
    }

    fn stop(&mut self) {
        self.running = false;
        self.stats.effective_fps = 0.0;
    }

    fn is_running(&self) -> bool {
        self.running
    }

    fn stats(&self) -> CaptureStats {
        self.stats.clone()
    }

    fn next_frame_info(&mut self) -> Result<Option<FrameInfo>, String> {
        if !self.running {
            return Ok(None);
        }
        // 假后端：每次轮询都产一帧 1920×1080，供上层节奏逻辑测试
        self.simulate_frames(1, 0, 41_666);
        Ok(Some(FrameInfo {
            width: 1920,
            height: 1080,
            captured_at: gm_core::Timestamp::from_system_time(std::time::SystemTime::now()),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_interval_matches_fps() {
        assert_eq!(FrameRate::FPS60.interval(), Duration::from_nanos(16_666_666));
        assert_eq!(FrameRate::FPS30.interval(), Duration::from_nanos(33_333_333));
        // 0 fps 不应触发除零
        assert!(FrameRate { fps: 0 }.interval() > Duration::ZERO);
    }

    #[test]
    fn supported_frame_rates() {
        assert!(FrameRate::FPS60.is_supported());
        assert!(FrameRate { fps: 144 }.is_supported());
        assert!(!FrameRate { fps: 15 }.is_supported());
        assert!(!FrameRate { fps: 300 }.is_supported());
    }

    #[test]
    fn capture_target_labels() {
        assert_eq!(CaptureTarget::Monitor { index: 1 }.label(), "显示器 #1");
        assert_eq!(
            CaptureTarget::Process {
                exe_name: "cs2.exe".into()
            }
            .label(),
            "进程 cs2.exe"
        );
    }

    #[test]
    fn drop_ratio_and_degraded_flag() {
        let stats = CaptureStats {
            frames: 95,
            dropped_frames: 5,
            ..Default::default()
        };
        assert!((stats.drop_ratio() - 0.05).abs() < 1e-9);
        assert!(!stats.is_degraded(), "恰好 5% 不算劣化");

        let bad = CaptureStats {
            frames: 80,
            dropped_frames: 20,
            ..Default::default()
        };
        assert!(bad.is_degraded());
        assert!((bad.drop_ratio() - 0.2).abs() < 1e-9);
    }

    #[test]
    fn mock_backend_lifecycle_is_idempotent() {
        let mut backend = MockBackend::new();
        assert!(!backend.is_running());
        backend.start().expect("启动成功");
        assert!(backend.is_running());
        backend.start().expect("重复启动不报错");

        backend.simulate_frames(60, 0, 1_000);
        assert_eq!(backend.stats().frames, 60);

        backend.stop();
        assert!(!backend.is_running());
        backend.stop(); // 重复停止不 panic

        // 停止后不再累积
        backend.simulate_frames(10, 0, 1_000);
        assert_eq!(backend.stats().frames, 60);
    }
}
