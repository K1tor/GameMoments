//! 硬件编码器探测与选型。
//!
//! # 为什么「探测」比「调用 SDK」更重要
//!
//! 直接链 NVENC SDK / AMF / QSV 意味着三套 SDK、三份 FFI、三倍体积。
//! 而 ffmpeg 已经把三者都封装好了（`h264_nvenc` / `h264_amf` / `h264_qsv`）。
//! 因此本模块的职责是**先探测再用**：
//!
//! 1. 用 `ffmpeg -encoders` 列出真实可用的编码器；
//! 2. 按优先级 NVENC → AMF → QSV → MF → libx264 选出第一个；
//! 3. 用一次极短的真实编码验证它**确实能工作**
//!    （"能用"列表里有，并不代表这台机器上能初始化成功——
//!    显卡被占用、驱动过旧、多卡场景都会让初始化失败）。
//!
//! 第 3 步是关键：不做的话，用户会遇到「录了但文件是空的」。

#![deny(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// 编码器种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderKind {
    /// NVIDIA NVENC（`h264_nvenc` / `hevc_nvenc`）。
    Nvenc,
    /// AMD AMF（`h264_amf` / `hevc_amf`）。
    Amf,
    /// Intel Quick Sync（`h264_qsv` / `hevc_qsv`）。
    Qsv,
    /// Windows Media Foundation 硬件编码。
    MediaFoundation,
    /// 软件编码兜底（`libx264`）。
    Software,
}

impl EncoderKind {
    /// 是否为硬件编码。
    #[must_use]
    pub const fn is_hardware(self) -> bool {
        !matches!(self, Self::Software)
    }

    /// 展示名。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVIDIA NVENC",
            Self::Amf => "AMD AMF",
            Self::Qsv => "Intel QSV",
            Self::MediaFoundation => "Media Foundation",
            Self::Software => "libx264（软件）",
        }
    }

    /// 对应的 ffmpeg 编码器名（H.264）。
    #[must_use]
    pub const fn h264_name(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::Amf => "h264_amf",
            Self::Qsv => "h264_qsv",
            Self::MediaFoundation => "h264_mf",
            Self::Software => "libx264",
        }
    }

    /// 对应的 ffmpeg 编码器名（HEVC）。
    #[must_use]
    pub const fn hevc_name(self) -> &'static str {
        match self {
            Self::Nvenc => "hevc_nvenc",
            Self::Amf => "hevc_amf",
            Self::Qsv => "hevc_qsv",
            Self::MediaFoundation => "hevc_mf",
            Self::Software => "libx265",
        }
    }

    /// 按优先级排列的全部候选。
    #[must_use]
    pub const fn priority_order() -> [Self; 5] {
        [
            Self::Nvenc,
            Self::Amf,
            Self::Qsv,
            Self::MediaFoundation,
            Self::Software,
        ]
    }
}

/// 探测结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderCapabilities {
    /// 系统中存在的编码器（`ffmpeg -encoders` 的输出里出现）。
    pub available: Vec<EncoderKind>,
    /// 经过真实编码验证、确认可用的编码器。
    pub verified: Vec<EncoderKind>,
    /// 最终选中的编码器。
    pub selected: EncoderKind,
    /// 探测过程中的诊断信息（界面可展示「为什么没用 NVENC」）。
    pub notes: Vec<String>,
}

impl EncoderCapabilities {
    /// 在没有 ffmpeg 时的安全默认值（软件编码）。
    #[must_use]
    pub fn software_only(note: impl Into<String>) -> Self {
        Self {
            available: vec![EncoderKind::Software],
            verified: vec![],
            selected: EncoderKind::Software,
            notes: vec![note.into()],
        }
    }

    /// 是否选用了硬件编码。
    #[must_use]
    pub fn using_hardware(&self) -> bool {
        self.selected.is_hardware()
    }

    /// 一行摘要（写日志用）。
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "编码器：{}（发现 {} 个，验证通过 {} 个）",
            self.selected.label(),
            self.available.len(),
            self.verified.len()
        )
    }
}

/// 编码器探测器。
pub struct EncoderProbe {
    ffmpeg: PathBuf,
    /// 是否执行真实编码验证。关闭后只做列表比对（用于快速自检）。
    verify: bool,
}

impl EncoderProbe {
    /// 用 PATH 上的 ffmpeg。
    #[must_use]
    pub fn new() -> Self {
        Self {
            ffmpeg: PathBuf::from("ffmpeg"),
            verify: true,
        }
    }

    /// 指定 ffmpeg 路径。
    #[must_use]
    pub fn with_ffmpeg(path: impl Into<PathBuf>) -> Self {
        Self {
            ffmpeg: path.into(),
            verify: true,
        }
    }

    /// 关闭真实编码验证（只做能力列表比对）。
    #[must_use]
    pub fn without_verification(mut self) -> Self {
        self.verify = false;
        self
    }

    /// ffmpeg 是否可执行。
    #[must_use]
    pub fn ffmpeg_available(&self) -> bool {
        Command::new(&self.ffmpeg)
            .arg("-version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// 执行探测。
    ///
    /// # Errors
    /// ffmpeg 不可用时返回错误——此时应调用
    /// [`EncoderCapabilities::software_only`] 而不是假装有硬件编码。
    pub fn probe(&self) -> Result<EncoderCapabilities, String> {
        let output = Command::new(&self.ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .output()
            .map_err(|e| format!("无法执行 ffmpeg：{e}"))?;

        if !output.status.success() {
            return Err("ffmpeg -encoders 执行失败".to_owned());
        }

        let listing = String::from_utf8_lossy(&output.stdout);
        let mut notes = Vec::new();
        let mut available = Vec::new();

        for kind in EncoderKind::priority_order() {
            let name = kind.h264_name();
            // 列表行形如： " V....D h264_nvenc  NVIDIA NVENC H.264 encoder"
            let present = listing.lines().any(|line| {
                line.split_whitespace()
                    .nth(1)
                    .map(|token| token == name)
                    .unwrap_or(false)
            });
            if present {
                available.push(kind);
            } else {
                notes.push(format!("{name} 未编译进当前 ffmpeg"));
            }
        }

        if available.is_empty() {
            return Err("当前 ffmpeg 不含任何 H.264 编码器".to_owned());
        }

        // 真实编码验证：只验硬件编码器（软件编码基本不会失败，验它浪费时间）
        let mut verified = Vec::new();
        if self.verify {
            for kind in &available {
                if !kind.is_hardware() {
                    verified.push(*kind);
                    continue;
                }
                match self.verify_encoder(*kind) {
                    Ok(()) => {
                        verified.push(*kind);
                        notes.push(format!("{} 验证通过", kind.label()));
                    }
                    Err(err) => {
                        notes.push(format!("{} 初始化失败，已跳过：{err}", kind.label()));
                    }
                }
            }
        } else {
            verified.clone_from(&available);
        }

        let selected = verified
            .first()
            .copied()
            .or_else(|| available.first().copied())
            .unwrap_or(EncoderKind::Software);

        Ok(EncoderCapabilities {
            available,
            verified,
            selected,
            notes,
        })
    }

    /// 用一次极短的真实编码验证某编码器能否初始化。
    ///
    /// 生成 0.1 秒的黑色画面并编码到 `NUL`，只关心退出码。
    fn verify_encoder(&self, kind: EncoderKind) -> Result<(), String> {
        let output = Command::new(&self.ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=256x144:r=30:d=0.1",
                "-c:v",
                kind.h264_name(),
                "-frames:v",
                "3",
                "-f",
                "null",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            ])
            .output()
            .map_err(|e| format!("启动失败：{e}"))?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let first_line = stderr
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("未知错误");
            Err(first_line.trim().to_owned())
        }
    }

    /// 生成该编码器的推荐参数（码率控制策略随厂商而异）。
    #[must_use]
    pub fn encoder_args(kind: EncoderKind, bitrate: u64, gop_seconds: u32, fps: u32) -> Vec<String> {
        let gop = (gop_seconds * fps).to_string();
        let mut args: Vec<String> = vec![
            "-c:v".into(),
            kind.h264_name().into(),
            "-b:v".into(),
            bitrate.to_string(),
            "-maxrate".into(),
            bitrate.to_string(),
            "-bufsize".into(),
            (bitrate * 2).to_string(),
            "-g".into(),
            gop,
            "-pix_fmt".into(),
            "nv12".into(),
        ];

        match kind {
            EncoderKind::Nvenc => {
                // p1 = 最快预设，低延迟场景合适；llhq 在高刷下更稳
                args.extend(["-preset".into(), "p1".into()]);
                args.extend(["-tune".into(), "ll".into()]);
                args.extend(["-rc".into(), "cbr".into()]);
            }
            EncoderKind::Amf => {
                args.extend(["-quality".into(), "balanced".into()]);
                args.extend(["-rc".into(), "cbr".into()]);
            }
            EncoderKind::Qsv => {
                args.extend(["-preset".into(), "veryfast".into()]);
            }
            EncoderKind::MediaFoundation => {
                args.extend(["-rate_control".into(), "cbr".into()]);
            }
            EncoderKind::Software => {
                args.extend(["-preset".into(), "veryfast".into()]);
                args.extend(["-tune".into(), "zerolatency".into()]);
                // libx264 的 CBR 需要 nal-hrd
                args.extend(["-x264-params".into(), "nal-hrd=cbr".into()]);
            }
        }

        args
    }
}

impl Default for EncoderProbe {
    fn default() -> Self {
        Self::new()
    }
}

/// 便捷函数：优先探测指定路径的 ffmpeg，找不到就回退 PATH。
#[must_use]
pub fn probe_with_fallback(explicit: Option<&Path>) -> EncoderCapabilities {
    if let Some(path) = explicit {
        let probe = EncoderProbe::with_ffmpeg(path);
        if probe.ffmpeg_available() {
            if let Ok(caps) = probe.probe() {
                return caps;
            }
        }
    }

    let probe = EncoderProbe::new();
    if probe.ffmpeg_available() {
        if let Ok(caps) = probe.probe() {
            return caps;
        }
    }

    EncoderCapabilities::software_only("未找到可用的 ffmpeg，片段拼接将无法进行")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_order_prefers_nvenc() {
        let order = EncoderKind::priority_order();
        assert_eq!(order[0], EncoderKind::Nvenc);
        assert_eq!(order[order.len() - 1], EncoderKind::Software);
    }

    #[test]
    fn only_software_is_not_hardware() {
        assert!(!EncoderKind::Software.is_hardware());
        for kind in [
            EncoderKind::Nvenc,
            EncoderKind::Amf,
            EncoderKind::Qsv,
            EncoderKind::MediaFoundation,
        ] {
            assert!(kind.is_hardware(), "{} 应算硬件编码", kind.label());
        }
    }

    #[test]
    fn encoder_names_are_distinct() {
        let mut names = Vec::new();
        for kind in EncoderKind::priority_order() {
            let h264 = kind.h264_name();
            let hevc = kind.hevc_name();
            assert_ne!(h264, hevc, "{} 的 H.264/HEVC 名不应相同", kind.label());
            assert!(!names.contains(&h264), "H.264 名重复：{h264}");
            names.push(h264);
        }
    }

    #[test]
    fn software_only_is_safe_default() {
        let caps = EncoderCapabilities::software_only("测试");
        assert!(!caps.using_hardware());
        assert_eq!(caps.selected, EncoderKind::Software);
        assert!(caps.summary().contains("libx264"));
    }

    #[test]
    fn encoder_args_include_bitrate_and_keyframe_interval() {
        // 1080p60、20 Mbps、GoP 2 秒 → -g 120
        let args = EncoderProbe::encoder_args(EncoderKind::Nvenc, 20_000_000, 2, 60);
        let joined = args.join(" ");
        assert!(joined.contains("-c:v h264_nvenc"), "实际：{joined}");
        assert!(joined.contains("-b:v 20000000"));
        assert!(joined.contains("-g 120"), "GoP 应为 fps × 秒数：{joined}");
        assert!(joined.contains("-pix_fmt nv12"), "硬件编码器要求 nv12");
    }

    #[test]
    fn software_args_use_zerolatency() {
        let args = EncoderProbe::encoder_args(EncoderKind::Software, 5_000_000, 2, 60);
        let joined = args.join(" ");
        assert!(joined.contains("-c:v libx264"));
        assert!(joined.contains("zerolatency"));
    }

    #[test]
    fn amf_and_qsv_have_vendor_specific_flags() {
        let amf = EncoderProbe::encoder_args(EncoderKind::Amf, 1_000_000, 2, 60).join(" ");
        assert!(amf.contains("-quality"), "AMF 需要 -quality：{amf}");

        let qsv = EncoderProbe::encoder_args(EncoderKind::Qsv, 1_000_000, 2, 60).join(" ");
        assert!(qsv.contains("-preset"), "QSV 需要 -preset：{qsv}");
    }

    #[test]
    fn probe_reports_error_for_missing_ffmpeg() {
        let probe = EncoderProbe::with_ffmpeg("definitely-not-ffmpeg-xyz.exe");
        assert!(!probe.ffmpeg_available());
        assert!(probe.probe().is_err());
    }

    #[test]
    fn fallback_always_returns_something() {
        // 即使 ffmpeg 不存在也必须给出可用结论（软件兜底）
        let caps = probe_with_fallback(Some(Path::new("definitely-not-ffmpeg-xyz.exe")));
        // 本机若真有 ffmpeg 会返回硬件；否则软件兜底。两者都不能 panic。
        assert!(!caps.summary().is_empty());
    }
}
