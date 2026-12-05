//! ffmpeg 位置解析：按优先级找到真正可用的 ffmpeg。
//!
//! # 为什么需要这个
//!
//! `gm-engine` 的导出器默认用 `"ffmpeg"`（依赖 PATH）。但用户机器上常常
//! **没有把 ffmpeg 加进 PATH**，而随包发布的版本就躺在程序目录旁边。
//! 找不到就导出失败——这属于「明明带了这个依赖却用不上」的低级问题。
//!
//! 解析顺序（先找到先用）：
//!
//! 1. 显式指定的路径（配置文件 / 命令行参数）
//! 2. 环境变量 `GAMEMOMENTS_FFMPEG`
//! 3. 可执行文件同目录的 `ffmpeg.exe` / `ffmpeg/ffmpeg.exe`
//! 4. 可执行文件上级目录的 `tools/ffmpeg/ffmpeg.exe`（开发时布局）
//! 5. `PATH` 上的 `ffmpeg`
//!
//! 每一步都**实际验证可执行**（`-version` 返回 0），而不是只看文件存在——
//! 一个 0 字节或损坏的 exe 存在性检查会通过，运行时才炸。

#![deny(missing_docs)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// ffmpeg 的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegLocation {
    /// 可执行文件路径。
    pub path: PathBuf,
    /// 来源描述（写日志用）。
    pub origin: &'static str,
}

impl FfmpegLocation {
    /// 是否来自显式指定。
    #[must_use]
    pub fn is_explicit(&self) -> bool {
        self.origin.starts_with("显式")
    }
}

/// 验证某个路径的 ffmpeg 是否真能运行。
#[must_use]
pub fn verify(path: &Path) -> bool {
    Command::new(path)
        .arg("-version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// 按优先级解析 ffmpeg 位置。
///
/// `explicit` 为调用方指定的路径（最高优先级）。
#[must_use]
pub fn locate(explicit: Option<&Path>) -> Option<FfmpegLocation> {
    // ① 显式指定
    if let Some(path) = explicit {
        if verify(path) {
            return Some(FfmpegLocation {
                path: path.to_path_buf(),
                origin: "显式指定",
            });
        }
    }

    // ② 环境变量
    if let Some(raw) = std::env::var_os("GAMEMOMENTS_FFMPEG") {
        let path = PathBuf::from(raw);
        if verify(&path) {
            return Some(FfmpegLocation {
                path,
                origin: "环境变量 GAMEMOMENTS_FFMPEG",
            });
        }
    }

    // ③④⑤ 相对可执行文件目录逐级向上找（适配开发与发布两种布局）
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // 同目录优先
            for (relative, origin) in [
                ("ffmpeg.exe", "程序目录"),
                ("ffmpeg/ffmpeg.exe", "程序目录/ffmpeg"),
                ("tools/ffmpeg/ffmpeg.exe", "程序目录/tools"),
            ] {
                let path = dir.join(relative);
                if path.is_file() && verify(&path) {
                    return Some(FfmpegLocation {
                        path: canonical(path),
                        origin,
                    });
                }
            }

            // 逐级向上：开发布局下 exe 位于 target/debug/examples，
            // 仓库的 tools/ffmpeg 在 4 层之上；发布布局只需 0~2 层。
            // 用循环而不是写死层数，避免 `cargo run` / `cargo test` / 安装版各写一套。
            let mut cursor = Some(dir);
            for depth in 1..=6u8 {
                let Some(current) = cursor else { break };
                cursor = current.parent();
                let Some(parent) = cursor else { break };

                for relative in ["tools/ffmpeg/ffmpeg.exe", "ffmpeg/ffmpeg.exe"] {
                    let path = parent.join(relative);
                    if path.is_file() && verify(&path) {
                        let origin: &'static str = match depth {
                            1..=2 => "上级目录",
                            _ => "仓库 tools/ffmpeg",
                        };
                        return Some(FfmpegLocation {
                            path: canonical(path),
                            origin,
                        });
                    }
                }
            }
        }
    }

    // ⑥ PATH
    let bare = PathBuf::from(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
    if verify(&bare) {
        return Some(FfmpegLocation {
            path: bare,
            origin: "PATH",
        });
    }

    // ⑦ 当前工作目录（便于用户在 engine/ 下直接运行）
    for relative in [
        "../tools/ffmpeg/ffmpeg.exe",
        "tools/ffmpeg/ffmpeg.exe",
    ] {
        let path = PathBuf::from(relative);
        if path.is_file() && verify(&path) {
            return Some(FfmpegLocation {
                path: canonical(path),
                origin: "工作目录相对路径",
            });
        }
    }

    None
}

/// 目录里已有的 ffmpeg（不做验证，仅用于展示候选）。
#[must_use]
pub fn candidates_in_dir(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for relative in [
        "ffmpeg.exe",
        "ffmpeg/ffmpeg.exe",
        "tools/ffmpeg/ffmpeg.exe",
    ] {
        let path = dir.join(relative);
        if path.is_file() {
            found.push(path);
        }
    }
    found
}

/// 尽力规范化路径（失败时回退原路径），让日志里显示绝对路径。
fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

/// 解析 ffmpeg 的版本串（第一行）。
#[must_use]
pub fn version_string(path: &Path) -> Option<String> {
    let output = Command::new(path).arg("-version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().next().map(|l| l.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_rejects_missing_binary() {
        assert!(!verify(Path::new("definitely-not-ffmpeg-xyz.exe")));
    }

    #[test]
    fn locate_returns_none_or_valid_binary() {
        // 结果取决于环境，但必须自洽：返回 Some 时一定可执行
        if let Some(found) = locate(None) {
            assert!(verify(&found.path), "返回的路径必须真的能运行");
            assert!(!found.origin.is_empty());
        }
    }

    #[test]
    fn locate_prefers_explicit_path() {
        // 用一个确定不存在的显式路径：不应因此失败，而是回退到其他来源
        let bogus = Path::new("definitely-not-ffmpeg-xyz.exe");
        let result = locate(Some(bogus));
        if let Some(found) = result {
            assert_ne!(found.path, bogus, "不可用的显式路径必须被跳过");
        }
    }

    #[test]
    fn candidates_in_dir_is_empty_for_missing_dir() {
        let missing = Path::new("definitely-not-a-real-dir-xyz");
        assert!(candidates_in_dir(missing).is_empty());
    }

    #[test]
    fn repository_ffmpeg_is_detectable() {
        // 仓库里有 tools/ffmpeg/ffmpeg.exe；从 engine/ 运行时应当能找到
        let repo_ffmpeg = Path::new("../tools/ffmpeg/ffmpeg.exe");
        if repo_ffmpeg.is_file() {
            assert!(
                verify(repo_ffmpeg),
                "仓库自带的 ffmpeg 必须可执行"
            );
            let version = version_string(repo_ffmpeg).expect("应能读出��本");
            assert!(version.contains("ffmpeg"), "版本串应含 ffmpeg：{version}");
        }
    }

    #[test]
    fn explicit_origin_is_marked() {
        let loc = FfmpegLocation {
            path: PathBuf::from("ffmpeg"),
            origin: "显式指定",
        };
        assert!(loc.is_explicit());

        let loc2 = FfmpegLocation {
            path: PathBuf::from("ffmpeg"),
            origin: "PATH",
        };
        assert!(!loc2.is_explicit());
    }
}
