//! 片段导出：把「时间区间」变成「MP4 + 元数据」。
//!
//! # 导出策略
//!
//! 因为环形缓冲里的每个分段都以关键帧开头，导出时只需：
//!
//! 1. 用 `ffmpeg -f concat -c copy` 拼接所需分段（**不重编码**）；
//! 2. 写出同名的 `.json` 时间轴元数据（供前端进度条打点）。
//!
//! 这样 30 秒片段通常在 1 秒内完成，且不占用 GPU 编码单元——
//! 玩家正在打游戏时不会因为「保存高光」而掉帧。

use std::path::{Path, PathBuf};

use gm_capture::SegmentRef;
use gm_merge::TimelineMetadata;
use serde::{Deserialize, Serialize};

/// 一次导出请求。
#[derive(Debug, Clone)]
pub struct ExportRequest {
    /// 要拼接的分段（已按时间排序，且已锁定）。
    pub segments: Vec<SegmentRef>,
    /// 输出视频路径。
    pub video_path: PathBuf,
    /// 时间轴元数据。
    pub metadata: TimelineMetadata,
}

impl ExportRequest {
    /// 元数据文件路径（与视频同名）。
    #[must_use]
    pub fn metadata_path(&self) -> PathBuf {
        self.video_path.with_extension("json")
    }

    /// 分段总字节。
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.segment.bytes).sum()
    }
}

/// 导出结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportOutcome {
    /// 视频路径。
    pub video_path: PathBuf,
    /// 元数据路径。
    pub metadata_path: PathBuf,
    /// 实际时长（秒）。
    pub duration_seconds: f64,
    /// 视频字节数。
    pub bytes: u64,
    /// 打点数量。
    pub marker_count: usize,
    /// 起点对齐误差（毫秒），用于诊断「为什么片段比预期短」。
    pub start_drift_ms: u64,
}

/// 导出器。
///
/// 真实实现调用 ffmpeg；测试用内存桩验证「拼接顺序、元数据内容、失败处理」这些
/// 与 ffmpeg 无关的正确性。
pub struct ClipExporter {
    ffmpeg_path: Option<PathBuf>,
}

impl ClipExporter {
    /// 使用系统 PATH 上的 `ffmpeg`。
    #[must_use]
    pub fn new() -> Self {
        Self { ffmpeg_path: None }
    }

    /// 指定 ffmpeg 可执行文件路径。
    #[must_use]
    pub fn with_ffmpeg(path: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg_path: Some(path.into()),
        }
    }

    /// 自动定位 ffmpeg（程序目录 / 环境变量 / PATH）。
    ///
    /// 比 `new()` 更可靠：用户常常没把 ffmpeg 加进 PATH，
    /// 而随包发布的版本就躺在程序目录里。
    #[must_use]
    pub fn auto() -> Self {
        match crate::ffmpeg::locate(None) {
            Some(found) => {
                tracing::debug!(path = %found.path.display(), origin = found.origin, "已定位 ffmpeg");
                Self {
                    ffmpeg_path: Some(found.path),
                }
            }
            None => Self::new(),
        }
    }

    /// 当前使用的 ffmpeg 路径（未指定时为 `None`，表示依赖 PATH）。
    #[must_use]
    pub fn ffmpeg_path(&self) -> Option<&Path> {
        self.ffmpeg_path.as_deref()
    }

    /// ffmpeg 是否可用（存在性检查，不做实际调用）。
    #[must_use]
    pub fn ffmpeg_available(&self) -> bool {
        match &self.ffmpeg_path {
            Some(path) => path.is_file() || crate::ffmpeg::verify(path),
            None => which_ffmpeg(),
        }
    }

    /// 生成 ffmpeg 拼接所需的 `concat` 清单文本。
    ///
    /// 路径里的单引号需要转义（ffmpeg concat 用单引号包裹）。
    #[must_use]
    pub fn build_concat_list(&self, segments: &[SegmentRef]) -> String {
        let mut out = String::from("ffconcat version 1.0\n");
        for segment_ref in segments {
            let path = segment_ref
                .segment
                .path
                .as_deref()
                .unwrap_or("<memory>")
                .replace('\'', "'\\''");
            out.push_str(&format!("file '{path}'\n"));
        }
        out
    }

    /// 生成 ffmpeg 参数字符串（便于测试与日志）。
    #[must_use]
    pub fn build_args(&self, list_path: &Path, video_path: &Path) -> Vec<String> {
        vec![
            "-hide_banner".to_owned(),
            "-loglevel".to_owned(),
            "error".to_owned(),
            "-f".to_owned(),
            "concat".to_owned(),
            "-safe".to_owned(),
            "0".to_owned(),
            "-i".to_owned(),
            list_path.display().to_string(),
            "-c".to_owned(),
            "copy".to_owned(),
            "-movflags".to_owned(),
            "+faststart".to_owned(),
            "-y".to_owned(),
            video_path.display().to_string(),
        ]
    }

    /// 执行导出。
    ///
    /// # 顺序说明
    ///
    /// 先写元数据、再调 ffmpeg。这样即使 ffmpeg 缺失或失败，
    /// 用户与日志仍能看到「本该录下哪一段、有哪些打点」，
    /// 也便于把片段时间轴交给别的工具补救。
    ///
    /// # Errors
    /// 分段为空、或 ffmpeg 不可用时返回错误——**绝不产出空文件**。
    pub fn export(&self, request: &ExportRequest) -> Result<ExportOutcome, String> {
        if request.segments.is_empty() {
            return Err("没有可导出的分段".to_owned());
        }

        if let Some(parent) = request.video_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建输出目录失败：{}", e))?;
        }

        // ① 元数据先落盘（不受 ffmpeg 影响）
        let metadata_json = request
            .metadata
            .to_pretty_json()
            .map_err(|e| format!("序列化元数据失败：{e}"))?;
        std::fs::write(request.metadata_path(), metadata_json)
            .map_err(|e| format!("写入元数据失败：{e}"))?;

        // ② 再检查 ffmpeg
        if !self.ffmpeg_available() {
            return Err("找不到 ffmpeg，无法拼接片段（时间轴元数据已保存）".to_owned());
        }

        let list_path = request.video_path.with_extension("concat.txt");
        std::fs::write(&list_path, self.build_concat_list(&request.segments))
            .map_err(|e| format!("写入拼接清单失败：{e}"))?;

        let args = self.build_args(&list_path, &request.video_path);
        let ffmpeg = self
            .ffmpeg_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("ffmpeg"));

        let output = std::process::Command::new(ffmpeg)
            .args(&args)
            .output()
            .map_err(|e| format!("启动 ffmpeg 失败：{e}"))?;

        // 清单文件用完即删，避免污染输出目录
        let _ = std::fs::remove_file(&list_path);

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let _ = std::fs::remove_file(&request.video_path);
            return Err(format!("ffmpeg 拼接失败：{}", stderr.trim()));
        }

        let bytes = std::fs::metadata(&request.video_path)
            .map(|m| m.len())
            .unwrap_or(0);

        Ok(ExportOutcome {
            video_path: request.video_path.clone(),
            metadata_path: request.metadata_path(),
            duration_seconds: request.metadata.duration_seconds,
            bytes,
            marker_count: request.metadata.markers.len(),
            start_drift_ms: 0,
        })
    }
}

impl Default for ClipExporter {
    fn default() -> Self {
        Self::new()
    }
}

/// 辅助：在 PATH 上找 ffmpeg。
fn which_ffmpeg() -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let candidate = dir.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
        candidate.is_file()
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use gm_capture::segment::EncodedSegment;
    use gm_core::{GameId, Timestamp};
    use std::sync::Arc;
    use std::time::Duration;

    fn segment(index: u64, path: &str) -> SegmentRef {
        SegmentRef {
            segment: Arc::new(EncodedSegment {
                index,
                started_at: Timestamp::from_secs(index * 2),
                duration: Duration::from_secs(2),
                bytes: 1_000,
                starts_with_keyframe: true,
                keyframe_offsets: vec![0.0],
                path: Some(path.to_owned()),
            }),
        }
    }

    fn request() -> ExportRequest {
        let session = gm_merge::PendingSession {
            id: "s000001".into(),
            game_id: GameId::parse("cs2").unwrap(),
            group: "kill_chain".into(),
            start: Timestamp::from_secs(0),
            end: Timestamp::from_secs(20),
            trigger_kind: "multikill".into(),
            markers: vec![],
        };
        ExportRequest {
            segments: vec![segment(0, "a.mp4"), segment(1, "b.mp4")],
            video_path: std::env::temp_dir().join("gm-export-test.mp4"),
            metadata: TimelineMetadata::from_session(&session, "gm-export-test.mp4"),
        }
    }

    #[test]
    fn concat_list_lists_segments_in_order() {
        let exporter = ClipExporter::new();
        let text = exporter.build_concat_list(&request().segments);
        assert!(text.starts_with("ffconcat version 1.0"));
        let a = text.find("a.mp4").expect("应有 a");
        let b = text.find("b.mp4").expect("应有 b");
        assert!(a < b, "顺序必须保持时间序");
    }

    #[test]
    fn concat_list_escapes_single_quotes() {
        let exporter = ClipExporter::new();
        let text = exporter.build_concat_list(&[segment(0, "it's.mp4")]);
        assert!(text.contains("'\\''"), "单引号必须转义，实际：{text}");
    }

    #[test]
    fn args_use_stream_copy_not_reencode() {
        let exporter = ClipExporter::new();
        let args = exporter.build_args(Path::new("l.txt"), Path::new("o.mp4"));
        // 关键：必须 -c copy，否则会重新编码、吃 GPU
        let joined = args.join(" ");
        assert!(joined.contains("-c copy"), "必须流复制：{joined}");
        assert!(joined.contains("+faststart"), "需要 faststart 便于播放");
        assert!(!joined.contains("libx264"), "不应重新编码");
    }

    #[test]
    fn export_rejects_empty_segments() {
        let exporter = ClipExporter::new();
        let mut req = request();
        req.segments.clear();
        let err = exporter.export(&req).unwrap_err();
        assert!(err.contains("没有可导出的分段"));
    }

    #[test]
    fn export_writes_metadata_even_without_ffmpeg() {
        let dir = std::env::temp_dir().join(format!("gm-export-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        let exporter = ClipExporter::with_ffmpeg(dir.join("missing-ffmpeg.exe"));
        let mut req = request();
        req.video_path = dir.join("out.mp4");

        let result = exporter.export(&req);
        assert!(result.is_err(), "没有 ffmpeg 时必须失败");
        // 但元数据应该已经写下，便于用户/日志追溯
        let meta = req.metadata_path();
        assert!(meta.is_file(), "元数据应当先落盘");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn metadata_path_replaces_extension() {
        let req = request();
        let meta = req.metadata_path();
        assert_eq!(meta.extension().and_then(|e| e.to_str()), Some("json"));
        assert_eq!(meta.file_stem(), req.video_path.file_stem());
    }
}
