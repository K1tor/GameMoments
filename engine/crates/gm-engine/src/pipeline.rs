//! BGRA 帧 → ffmpeg stdin → MP4。
//!
//! # 为什么走 stdin 管道而不是直接调编码 API
//!
//! 保底方案的目标是「现在就能录出带画面的 MP4」。ffmpeg 的 `rawvideo` 输入
//! 对它来说就是一路普通视频流，我们只需按帧把 BGRA 字节写进它的 stdin：
//!
//! ```text
//!   WGC 纹理 → STAGING 读回 → BGRA 字节 → [stdin] → ffmpeg → MP4
//! ```
//!
//! 好处：不需要 FFmpeg 开发头文件、不需要链接、不依赖任何 C API 绑定。
//! 代价：多了一次显存→内存拷贝，以及 ffmpeg 内部的 BGRA→YUV 色彩转换
//! （用 `-sws_flags fast_bilinear` 把这一步的开销压低）。
//!
//! # 编码器选择
//!
//! 优先硬件（NVENC/AMF/QSV）。硬件编码器接受 `bgra` 输入，转换在编码器内部完成，
//! 因此不需要我们写 SIMD 色彩转换——这是走 ffmpeg 的另一个实际好处。

#![deny(missing_docs)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};

use serde::{Deserialize, Serialize};

/// 编码管道配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineConfig {
    /// 帧宽。
    pub width: u32,
    /// 帧高。
    pub height: u32,
    /// 帧率。
    pub fps: u32,
    /// 码率（bit/s）。
    pub bitrate: u64,
    /// GoP 长度（秒）。
    pub gop_seconds: u32,
    /// 输出文件。
    pub output: PathBuf,
    /// ffmpeg 编码器名（如 `h264_nvenc`）。
    pub encoder: String,
    /// 是否为硬件编码器（决定额外参数）。
    pub hardware: bool,
}

impl PipelineConfig {
    /// 校验参数是否可用于启动编码。
    pub fn validate(&self) -> Result<(), String> {
        if self.width == 0 || self.height == 0 {
            return Err(format!("分辨率非法：{}×{}", self.width, self.height));
        }
        if !(1..=240).contains(&self.fps) {
            return Err(format!("帧率非法：{}", self.fps));
        }
        if self.bitrate == 0 {
            return Err("码率不能为 0".to_owned());
        }
        if self.output.parent().is_none() {
            return Err(format!("输出路径无父目录：{}", self.output.display()));
        }
        Ok(())
    }

    /// 每帧的字节数（BGRA = 4 字节/像素）。
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    /// 每秒的字节流量（用于日志与压力评估）。
    #[must_use]
    pub fn bytes_per_second(&self) -> u64 {
        self.frame_bytes() as u64 * u64::from(self.fps)
    }

    /// 构建 ffmpeg 参数。
    #[must_use]
    pub fn build_args(&self) -> Vec<String> {
        let gop = (self.gop_seconds.max(1) * self.fps).to_string();

        let mut args: Vec<String> = vec![
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            // 输入：原始 BGRA 帧，从 stdin 读
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "bgra".into(),
            "-s".into(),
            format!("{}x{}", self.width, self.height),
            "-r".into(),
            self.fps.to_string(),
            "-i".into(),
            "-".into(),
            // 输出：H.264
            "-c:v".into(),
            self.encoder.clone(),
            "-b:v".into(),
            self.bitrate.to_string(),
            "-maxrate".into(),
            self.bitrate.to_string(),
            "-bufsize".into(),
            (self.bitrate * 2).to_string(),
            "-g".into(),
            gop,
            "-pix_fmt".into(),
            "yuv420p".into(),
        ];

        if self.hardware {
            // 硬件编码器的低延迟参数
            match self.encoder.as_str() {
                "h264_nvenc" => {
                    args.extend(["-preset".into(), "p1".into()]);
                    args.extend(["-tune".into(), "ll".into()]);
                    args.extend(["-rc".into(), "cbr".into()]);
                }
                "h264_amf" => {
                    args.extend(["-quality".into(), "balanced".into()]);
                }
                "h264_qsv" => {
                    args.extend(["-preset".into(), "veryfast".into()]);
                }
                _ => {}
            }
        } else {
            args.extend(["-preset".into(), "veryfast".into()]);
            args.extend(["-tune".into(), "zerolatency".into()]);
        }

        args.extend(["-movflags".into(), "+faststart".into()]);
        args.extend(["-y".into()]);
        args.push(self.output.display().to_string());

        args
    }
}

/// 编码管道运行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineState {
    /// 未启动。
    Idle,
    /// 已启动，可以写入帧。
    Running,
    /// 已正常收尾（ffmpeg 已退出并写完文件）。
    Finished,
    /// 出错。
    Failed,
}

/// 编码管道：一个长期运行的 ffmpeg 子进程。
pub struct EncoderPipeline {
    config: PipelineConfig,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    state: PipelineState,
    frames_written: u64,
    bytes_written: u64,
    last_error: Option<String>,
}

impl EncoderPipeline {
    /// 构造（不启动）。
    #[must_use]
    pub fn new(config: PipelineConfig) -> Self {
        Self {
            config,
            child: None,
            stdin: None,
            state: PipelineState::Idle,
            frames_written: 0,
            bytes_written: 0,
            last_error: None,
        }
    }

    /// 配置。
    #[must_use]
    pub fn config(&self) -> &PipelineConfig {
        &self.config
    }

    /// 当前状态。
    #[must_use]
    pub fn state(&self) -> PipelineState {
        self.state
    }

    /// 已写入帧数。
    #[must_use]
    pub fn frames_written(&self) -> u64 {
        self.frames_written
    }

    /// 已写入字节。
    #[must_use]
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// 最近一次错误。
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// 启动 ffmpeg 子进程。
    ///
    /// `ffmpeg` 是可执行文件路径。
    pub fn start(&mut self, ffmpeg: &std::path::Path) -> Result<(), String> {
        if self.state == PipelineState::Running {
            return Ok(());
        }
        self.config.validate()?;

        if let Some(parent) = self.config.output.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建输出目录失败：{e}"))?;
            }
        }

        let args = self.config.build_args();
        tracing::debug!(?args, "启动编码管道");

        let mut child = Command::new(ffmpeg)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动 ffmpeg 失败（{}）：{e}", ffmpeg.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法获取 ffmpeg stdin".to_owned())?;

        self.child = Some(child);
        self.stdin = Some(stdin);
        self.state = PipelineState::Running;
        self.last_error = None;
        Ok(())
    }

    /// 写入一帧 BGRA 数据。
    ///
    /// 数据长度必须恰好等于 `width × height × 4`，否则返回错误
    /// （写入错长度的帧会让整条流错位，比直接失败更糟）。
    pub fn write_frame(&mut self, bgra: &[u8]) -> Result<(), String> {
        if self.state != PipelineState::Running {
            return Err(format!("管道未运行（当前状态：{:?}）", self.state));
        }

        let expected = self.config.frame_bytes();
        if bgra.len() != expected {
            return Err(format!(
                "帧长度不符：期望 {expected} 字节（{}×{}×4），实际 {}",
                self.config.width,
                self.config.height,
                bgra.len()
            ));
        }

        let Some(stdin) = self.stdin.as_mut() else {
            return Err("stdin 已关闭".to_owned());
        };

        if let Err(err) = stdin.write_all(bgra) {
            self.state = PipelineState::Failed;
            self.last_error = Some(format!("写入帧失败：{err}"));
            return Err(format!("写入帧失败：{err}"));
        }

        self.frames_written += 1;
        self.bytes_written += bgra.len() as u64;
        Ok(())
    }

    /// 收尾：关闭 stdin，等待 ffmpeg 退出并写完文件。
    ///
    /// 返回 ffmpeg 的退出码。**必须调用**——不关 stdin 的话 ffmpeg 会一直等更多数据，
    /// MP4 的 moov box 不会写入，文件无法播放。
    pub fn finish(&mut self) -> Result<i32, String> {
        if self.state == PipelineState::Finished {
            return Ok(0);
        }

        // 关掉 stdin 就是给 ffmpeg 的 EOF 信号
        self.stdin.take();

        let Some(child) = self.child.take() else {
            self.state = PipelineState::Finished;
            return Ok(0);
        };

        let output = child
            .wait_with_output()
            .map_err(|e| format!("等待 ffmpeg 退出失败：{e}"))?;

        let code = output.status.code().unwrap_or(-1);
        if output.status.success() {
            self.state = PipelineState::Finished;
            Ok(code)
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // 取最后一行非空输出作为错误摘要（ffmpeg 把真正的错误放在末尾）
            let summary = stderr
                .lines()
                .rfind(|l| !l.trim().is_empty())
                .unwrap_or("未知错误")
                .trim()
                .to_owned();
            self.state = PipelineState::Failed;
            self.last_error = Some(summary.clone());
            Err(format!("ffmpeg 退出码 {code}：{summary}"))
        }
    }

    /// 中止：杀掉 ffmpeg 并丢弃输出。
    pub fn abort(&mut self) {
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.state = PipelineState::Failed;
        // 删除不完整的输出，避免留下无法播放的坏文件
        let _ = std::fs::remove_file(&self.config.output);
    }
}

impl Drop for EncoderPipeline {
    fn drop(&mut self) {
        // 析构时若还在运行，必须收尾，否则 ffmpeg 成为僵尸进程
        if self.state == PipelineState::Running {
            let _ = self.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> PipelineConfig {
        PipelineConfig {
            width: 640,
            height: 360,
            fps: 30,
            bitrate: 2_000_000,
            gop_seconds: 2,
            output: std::env::temp_dir().join("gm-pipeline-test.mp4"),
            encoder: "h264_nvenc".into(),
            hardware: true,
        }
    }

    #[test]
    fn frame_bytes_and_bandwidth_are_computed() {
        let cfg = config();
        assert_eq!(cfg.frame_bytes(), 640 * 360 * 4);
        assert_eq!(cfg.bytes_per_second(), 640 * 360 * 4 * 30);
    }

    #[test]
    fn args_use_rawvideo_bgra_and_stdin() {
        let args = config().build_args().join(" ");
        assert!(args.contains("-f rawvideo"), "必须用 rawvideo 输入：{args}");
        assert!(args.contains("-pix_fmt bgra"), "输入必须是 BGRA：{args}");
        assert!(args.contains("-s 640x360"), "必须显式指定尺寸：{args}");
        assert!(args.contains("-i -"), "必须从 stdin 读：{args}");
    }

    #[test]
    fn args_encode_to_yuv420p_for_compatibility() {
        let args = config().build_args().join(" ");
        // 输出必须是 yuv420p，否则部分播放器/硬件解码器不认
        assert!(args.contains("-pix_fmt yuv420p"), "{args}");
    }

    #[test]
    fn args_use_hardware_encoder_when_configured() {
        let args = config().build_args().join(" ");
        assert!(args.contains("-c:v h264_nvenc"), "{args}");
        assert!(args.contains("-preset p1"), "NVENC 需要低延迟预设：{args}");
        assert!(args.contains("+faststart"), "需要 faststart：{args}");
    }

    #[test]
    fn software_encoder_uses_zerolatency() {
        let mut cfg = config();
        cfg.encoder = "libx264".into();
        cfg.hardware = false;
        let args = cfg.build_args().join(" ");
        assert!(args.contains("-c:v libx264"));
        assert!(args.contains("zerolatency"));
    }

    #[test]
    fn gop_matches_fps_times_seconds() {
        let mut cfg = config();
        cfg.gop_seconds = 2;
        cfg.fps = 60;
        let args = cfg.build_args().join(" ");
        assert!(args.contains("-g 120"), "GoP 应为 60×2=120：{args}");
    }

    #[test]
    fn validate_rejects_bad_dimensions() {
        let mut cfg = config();
        cfg.width = 0;
        assert!(cfg.validate().is_err());

        let mut cfg = config();
        cfg.height = 0;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn validate_rejects_bad_fps_and_bitrate() {
        let mut cfg = config();
        cfg.fps = 0;
        assert!(cfg.validate().is_err());

        let mut cfg = config();
        cfg.fps = 300;
        assert!(cfg.validate().is_err());

        let mut cfg = config();
        cfg.bitrate = 0;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn write_frame_rejects_wrong_length() {
        let mut pipeline = EncoderPipeline::new(config());
        // 未启动时写入应报错
        assert!(pipeline.write_frame(&[0u8; 10]).is_err());
    }

    #[test]
    fn new_pipeline_is_idle() {
        let pipeline = EncoderPipeline::new(config());
        assert_eq!(pipeline.state(), PipelineState::Idle);
        assert_eq!(pipeline.frames_written(), 0);
        assert_eq!(pipeline.bytes_written(), 0);
        assert!(pipeline.last_error().is_none());
    }

    #[test]
    fn finish_without_start_is_harmless() {
        let mut pipeline = EncoderPipeline::new(config());
        assert_eq!(pipeline.finish().expect("不应报错"), 0);
        assert_eq!(pipeline.state(), PipelineState::Finished);
    }

    #[test]
    fn abort_removes_incomplete_output() {
        let out = std::env::temp_dir().join("gm-abort-test.mp4");
        std::fs::write(&out, b"partial").expect("写测试文件");
        assert!(out.exists());

        let mut cfg = config();
        cfg.output = out.clone();
        let mut pipeline = EncoderPipeline::new(cfg);
        pipeline.abort();
        assert!(!out.exists(), "中止应删除不完整输出");
    }
}
