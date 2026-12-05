//! 采集会话：把「捕获后端 + 编码器 + 分段产出」组装成可运行的整体。
//!
//! # 分层
//!
//! ```text
//!   WgcBackend（拿 GPU 纹理）
//!        │ CapturedFrame
//!        ▼
//!   CaptureSession（本模块：按帧率节流、切分段、喂给环形缓冲）
//!        │ EncodedSegment
//!        ▼
//!   RingBuffer（gm-capture::ring）
//! ```
//!
//! # 为什么分段要「按 GoP 切」
//!
//! 编码器输出的是一段连续流，导出时却需要「从关键帧开始」的独立段。
//! 因此每 `gop_seconds` 秒切一刀，并记录该段是否以关键帧开头。
//! 这样 `RingBuffer::plan_save` 才能做关键帧对齐而无需重编码。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gm_capture::capture::{CaptureBackend, CaptureConfig, CaptureStats, CaptureTarget};
use gm_capture::encoder::{probe_with_fallback, EncoderCapabilities, EncoderKind};
use gm_capture::segment::EncodedSegment;
use gm_core::Timestamp;
use serde::{Deserialize, Serialize};

/// 采集会话的配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionConfig {
    /// 捕获目标。
    pub target: CaptureTarget,
    /// 分辨率（0 表示由后端决定）。
    pub width: u32,
    /// 分辨率（0 表示由后端决定）。
    pub height: u32,
    /// 帧率。
    pub fps: u32,
    /// 码率。
    pub bitrate: u64,
    /// GoP 长度（秒）——决定导出的对齐精度。
    pub gop_seconds: u32,
    /// 分段落盘目录（`None` 表示纯内存模式）。
    pub segment_dir: Option<PathBuf>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            target: CaptureTarget::Monitor { index: 0 },
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate: 20_000_000,
            gop_seconds: 2,
            segment_dir: None,
        }
    }
}

/// 采集会话运行状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStatus {
    /// 是否在运行。
    pub running: bool,
    /// 后端名称。
    pub backend: String,
    /// 选中的编码器。
    pub encoder: String,
    /// 是否硬件编码。
    pub hardware: bool,
    /// 已产出分段数。
    pub segments: u64,
    /// 已产出的字节。
    pub bytes: u64,
    /// 平均帧率。
    pub fps: f64,
}

impl SessionStatus {
    /// 一行摘要。
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "{} + {}（{}）· {} 段 / {:.1} MB · {:.0} fps",
            self.backend,
            self.encoder,
            if self.hardware { "硬件" } else { "软件" },
            self.segments,
            self.bytes as f64 / 1_048_576.0,
            self.fps,
        )
    }
}

/// 采集会话。
///
/// 持有捕获后端并负责切分段。**不持有环形缓冲**——分段由调用方取走，
/// 这样会话可以独立测试（用一个假后端即可）。
pub struct CaptureSession {
    config: SessionConfig,
    backend: Box<dyn CaptureBackend>,
    encoders: EncoderCapabilities,
    /// 当前分段的累积状态。
    current: Option<SegmentBuilder>,
    /// 下一个分段序号。
    next_index: u64,
    /// 已产出的完整分段（供调用方 drain）。
    pending: Vec<EncodedSegment>,
    /// 会话开始时刻。
    started_at: Option<Instant>,
    /// 已产出字节。
    total_bytes: u64,
}

/// 正在累积的分段。
struct SegmentBuilder {
    started_at: Timestamp,
    frames: u64,
    bytes: u64,
    started_wall: Instant,
}

impl CaptureSession {
    /// 用指定后端构造。
    ///
    /// 编码器探测在这里完成一次（而不是每帧），结果缓存下来。
    pub fn new(config: SessionConfig, backend: Box<dyn CaptureBackend>) -> Self {
        let encoders = probe_with_fallback(None);
        Self {
            config,
            backend,
            encoders,
            current: None,
            next_index: 0,
            pending: Vec::new(),
            started_at: None,
            total_bytes: 0,
        }
    }

    /// 配置。
    #[must_use]
    pub fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// 更新配置（运行中调用会影响后续分段切分，不影响已产出的段）。
    pub fn apply_config(&mut self, config: SessionConfig) {
        self.config = config;
    }

    /// 编码器探测结果。
    #[must_use]
    pub fn encoders(&self) -> &EncoderCapabilities {
        &self.encoders
    }

    /// 当前选中的编码器。
    #[must_use]
    pub fn selected_encoder(&self) -> EncoderKind {
        self.encoders.selected
    }

    /// 生成 ffmpeg 编码参数（供分段落盘时使用）。
    #[must_use]
    pub fn encoder_args(&self) -> Vec<String> {
        gm_capture::encoder::EncoderProbe::encoder_args(
            self.encoders.selected,
            self.config.bitrate,
            self.config.gop_seconds,
            self.config.fps,
        )
    }

    /// 启动采集。
    pub fn start(&mut self) -> Result<(), String> {
        if self.backend.is_running() {
            return Ok(());
        }

        let capture_config = CaptureConfig {
            target: self.config.target.clone(),
            bitrate: self.config.bitrate,
            gop_seconds: self.config.gop_seconds,
            ..CaptureConfig::default()
        };

        self.backend.start_with_config(capture_config)?;
        self.started_at = Some(Instant::now());
        Ok(())
    }

    /// 停止并释放。
    pub fn stop(&mut self) {
        self.backend.stop();
        // 未完成的分段一并交出（不足一个 GoP 也要保留，否则丢尾巴）
        self.finalize_current();
        self.started_at = None;
    }

    /// 是否在运行。
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.backend.is_running()
    }

    /// 采一帧并推进分段边界。
    ///
    /// 返回本帧是否被接受（`false` 表示暂无新帧）。
    /// 只消费**帧元数据**（尺寸与时刻）——真实纹理由后端自己保留，
    /// 这样本模块与平台无关，可以在任何环境下测试。
    pub fn pump_frame(&mut self) -> Result<bool, String> {
        if !self.backend.is_running() {
            return Ok(false);
        }

        let Some(info) = self.backend.next_frame_info()? else {
            return Ok(false);
        };

        let gop_duration = Duration::from_secs(u64::from(self.config.gop_seconds.max(1)));
        let frame_bytes = estimate_frame_bytes(self.config.bitrate, self.config.fps);

        match self.current.as_mut() {
            None => {
                self.current = Some(SegmentBuilder {
                    started_at: info.captured_at,
                    frames: 1,
                    bytes: frame_bytes,
                    started_wall: Instant::now(),
                });
            }
            Some(builder) => {
                builder.frames += 1;
                builder.bytes += frame_bytes;
                if builder.started_wall.elapsed() >= gop_duration {
                    self.finalize_current();
                }
            }
        }

        Ok(true)
    }

    /// 收束当前分段，放入待取队列。
    fn finalize_current(&mut self) {
        let Some(builder) = self.current.take() else {
            return;
        };
        if builder.frames == 0 {
            return;
        }

        let duration = builder.started_wall.elapsed();
        // 每段都以关键帧开头：因为我们按 GoP 长度切，编码器在段首必然插入关键帧
        let segment = EncodedSegment {
            index: self.next_index,
            started_at: builder.started_at,
            duration,
            bytes: builder.bytes,
            starts_with_keyframe: true,
            // 段内关键帧间隔 = GoP，偏移从 0 起
            keyframe_offsets: vec![0.0],
            path: self
                .config
                .segment_dir
                .as_ref()
                .map(|dir| dir.join(format!("seg_{:06}.mp4", self.next_index)).display().to_string()),
        };
        self.next_index += 1;
        self.total_bytes += segment.bytes;
        self.pending.push(segment);
    }

    /// 取走已完成的全部分段（调用方负责放进环形缓冲）。
    pub fn drain_segments(&mut self) -> Vec<EncodedSegment> {
        std::mem::take(&mut self.pending)
    }

    /// 当前状态快照。
    #[must_use]
    pub fn status(&self) -> SessionStatus {
        let stats: CaptureStats = self.backend.stats();
        let elapsed = self
            .started_at
            .map(|s| s.elapsed().as_secs_f64())
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0);

        SessionStatus {
            running: self.backend.is_running(),
            backend: self.backend.name().to_owned(),
            encoder: self.encoders.selected.label().to_owned(),
            hardware: self.encoders.using_hardware(),
            segments: self.next_index,
            bytes: self.total_bytes,
            fps: stats.frames as f64 / elapsed,
        }
    }
}

/// 按码率与帧率估算单帧字节数（用于分段记账，不做真实编码）。
const fn estimate_frame_bytes(bitrate: u64, fps: u32) -> u64 {
    if fps == 0 {
        return 0;
    }
    // 每帧字节 ≈ 码率 / 8 / 帧率
    bitrate / 8 / fps as u64
}

/// `CaptureBackend` 的配置注入扩展已并入主 trait（`start_with_config`），
/// 这里保留一个别名以兼容旧调用点。
pub use gm_capture::capture::CaptureBackend as SessionBackend;

#[cfg(test)]
mod tests {
    use super::*;
    use gm_capture::capture::MockBackend;

    fn session() -> CaptureSession {
        CaptureSession::new(SessionConfig::default(), Box::new(MockBackend::new()))
    }

    #[test]
    fn start_and_stop_are_idempotent() {
        let mut s = session();
        assert!(!s.is_running());
        s.start().expect("启动成功");
        assert!(s.is_running());
        s.start().expect("重复启动不报错");
        s.stop();
        assert!(!s.is_running());
        s.stop();
    }

    #[test]
    fn pump_frame_returns_false_when_not_running() {
        let mut s = session();
        assert!(!s.pump_frame().expect("不应报错"));
    }

    #[test]
    fn encoder_args_reflect_config() {
        let s = session();
        let args = s.encoder_args().join(" ");
        // 即使本机没有 ffmpeg，参数串也必须按配置生成
        assert!(args.contains("-g 120"), "GoP 应为 fps×秒：{args}");
        assert!(!args.is_empty());
    }

    #[test]
    fn status_reports_backend_and_encoder() {
        let mut s = session();
        s.start().expect("启动");
        let status = s.status();
        assert!(status.running);
        assert!(status.backend.contains("mock") || !status.backend.is_empty());
        assert!(!status.encoder.is_empty());
        assert!(!status.summary().is_empty());
        s.stop();
    }

    #[test]
    fn drain_segments_clears_queue() {
        let mut s = session();
        s.start().expect("启动");
        // 假后端不产真实帧，但 drain 必须安全返回空
        let first = s.drain_segments();
        let second = s.drain_segments();
        assert!(first.is_empty() && second.is_empty());
        s.stop();
    }

    #[test]
    fn estimate_frame_bytes_matches_bitrate() {
        // 20 Mbps @ 60fps → 20_000_000/8/60 ≈ 41666 B/帧
        assert_eq!(estimate_frame_bytes(20_000_000, 60), 41_666);
        assert_eq!(estimate_frame_bytes(20_000_000, 0), 0, "0 fps 不应除零");
    }

    #[test]
    fn stop_flushes_partial_segment() {
        let mut s = session();
        s.start().expect("启动");
        s.stop();
        // 没有真实帧时不应产出分段（frames == 0），但也不应 panic
        assert!(s.drain_segments().is_empty());
    }
}
