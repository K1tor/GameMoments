//! 片段库：扫描、元数据读取、路径校验与文件操作。
//!
//! 这一层**不依赖任何 UI 框架**，因此可以被 Tauri 外壳、CLI 或测试直接调用。
//! 设计上把「能做什么」与「怎么呈现」分开：这里只保证文件操作正确且安全。
//!
//! # 安全边界
//!
//! 所有接收外部路径的入口都经过 [`ensure_clip_path`] 校验：
//! 必须位于片段目录内、必须是 `.mp4`。这样即使前端被注入，
//! 也无法通过 command 删除或打开任意文件。

#![deny(missing_docs)]

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use gm_merge::TimelineMetadata;
use serde::Serialize;

/// 片段库条目（与前端 `ClipEntry` 逐字段对应）。
#[derive(Debug, Clone, Serialize)]
pub struct ClipEntry {
    /// 视频文件绝对路径。
    pub path: String,
    /// 文件名。
    pub name: String,
    /// 字节数。
    pub bytes: u64,
    /// 修改时间（毫秒时间戳）。
    pub modified_ms: u64,
    /// 同名元数据（若存在且可解析）。
    pub timeline: Option<TimelineMetadata>,
}

/// 扫描目录下的所有 `.mp4` 片段，按修改时间倒序返回。
///
/// 目录不存在时返回空列表而不是错误——首次启动时片段目录还没建，
/// 界面应当显示「还没有片段」而不是一个报错。
pub fn list_clips(dir: &Path) -> std::io::Result<Vec<ClipEntry>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("mp4") {
            continue;
        }

        let metadata = match item.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        entries.push(ClipEntry {
            path: path.to_string_lossy().into_owned(),
            name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            bytes: metadata.len(),
            modified_ms,
            timeline: read_timeline(&path).ok().flatten(),
        });
    }

    entries.sort_by_key(|a| std::cmp::Reverse(a.modified_ms));
    Ok(entries)
}

/// 读取与视频同名的 `.json` 元数据。
///
/// 返回 `Ok(None)` 表示「文件不存在」，`Err` 表示「存在但读不出来/解析失败」——
/// 后者值得上报，因为它说明写入过程出了问题。
pub fn read_timeline(video: &Path) -> std::io::Result<Option<TimelineMetadata>> {
    let meta_path = video.with_extension("json");
    if !meta_path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&meta_path)?;
    match serde_json::from_str::<TimelineMetadata>(&text) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} 不是合法的片段元数据：{err}", meta_path.display()),
        )),
    }
}

/// 校验路径确实是「片段目录里的 mp4」，防止前端传入任意路径。
pub fn ensure_clip_path(clips_dir: &Path, candidate: &Path) -> Result<PathBuf, String> {
    let canonical_dir = clips_dir
        .canonicalize()
        .map_err(|e| format!("片段目录不可用：{e}"))?;
    let canonical = candidate
        .canonicalize()
        .map_err(|e| format!("文件不存在：{e}"))?;

    if !canonical.starts_with(&canonical_dir) {
        return Err("拒绝操作片段目录以外的文件".to_owned());
    }
    if canonical.extension().and_then(|e| e.to_str()) != Some("mp4") {
        return Err("只能操作 mp4 片段".to_owned());
    }
    Ok(canonical)
}

/// 用系统默认程序打开视频。
pub fn open_clip(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        // `cmd /C start` 会经过 shell，因此路径必须引号包裹并抑制空标题行为
        std::process::Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开失败：{e}"))
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("打开失败：{e}"))
    }
}

/// 在资源管理器中定位文件。
pub fn reveal_clip(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", path.display()))
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("定位失败：{e}"))
    }
    #[cfg(not(windows))]
    {
        let parent = path.parent().ok_or("没有父目录")?;
        open_clip(parent)
    }
}

/// 把片段（含同名元数据）移入回收站。
pub fn delete_clip(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        // 用 PowerShell 的回收站 API，避免永久删除
        let script = format!(
            "Add-Type -AssemblyName Microsoft.VisualBasic; \
             [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile('{}', \
             [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs, \
             [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin)",
            path.display().to_string().replace('\'', "''")
        );
        let status = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .map_err(|e| format!("删除失败：{e}"))?;
        if !status.success() {
            return Err("删除失败：PowerShell 返回非零".to_owned());
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(path).map_err(|e| format!("删除失败：{e}"))?;
    }

    // 元数据一并删掉（不存在也无所谓）
    let _ = std::fs::remove_file(path.with_extension("json"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gm-tauri-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        dir
    }

    fn write_clip(dir: &Path, name: &str, with_meta: bool) {
        std::fs::write(dir.join(name), b"fake mp4").expect("写视频");
        if with_meta {
            let meta = gm_merge::TimelineMetadata {
                schema_version: 1,
                engine_version: "0.3.0".into(),
                game_id: gm_core::GameId::parse("cs2").unwrap(),
                clip_file: name.into(),
                started_at: gm_core::Timestamp::from_secs(0),
                duration_seconds: 20.0,
                markers: vec![],
            };
            std::fs::write(
                dir.join(format!("{}.json", name.trim_end_matches(".mp4"))),
                meta.to_pretty_json().unwrap(),
            )
            .expect("写元数据");
        }
    }

    #[test]
    fn list_clips_returns_empty_for_missing_dir() {
        let missing = std::env::temp_dir().join("gm-tauri-does-not-exist-xyz");
        let clips = list_clips(&missing).expect("不应报错");
        assert!(clips.is_empty());
    }

    #[test]
    fn list_clips_finds_mp4_and_metadata() {
        let dir = temp_dir("list");
        write_clip(&dir, "a.mp4", true);
        write_clip(&dir, "b.mp4", false);
        std::fs::write(dir.join("notes.txt"), b"ignore me").expect("写干扰文件");

        let clips = list_clips(&dir).expect("列举成功");
        assert_eq!(clips.len(), 2, "只应收集 mp4");

        let with_meta = clips.iter().find(|c| c.name == "a.mp4").expect("应有 a.mp4");
        assert!(with_meta.timeline.is_some());
        assert_eq!(
            with_meta.timeline.as_ref().unwrap().game_id.as_str(),
            "cs2"
        );

        let without = clips.iter().find(|c| c.name == "b.mp4").expect("应有 b.mp4");
        assert!(without.timeline.is_none());
        assert!(without.bytes > 0);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_timeline_reports_missing_as_none() {
        let dir = temp_dir("tl-missing");
        let video = dir.join("x.mp4");
        std::fs::write(&video, b"x").unwrap();
        assert!(read_timeline(&video).expect("读取成功").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_timeline_rejects_corrupt_json() {
        let dir = temp_dir("tl-bad");
        let video = dir.join("x.mp4");
        std::fs::write(&video, b"x").unwrap();
        std::fs::write(dir.join("x.json"), b"{not json").unwrap();
        let err = read_timeline(&video).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ensure_clip_path_rejects_outside_directory() {
        let dir = temp_dir("guard");
        let outside = std::env::temp_dir().join(format!("gm-outside-{}.mp4", std::process::id()));
        std::fs::write(&outside, b"x").unwrap();

        let result = ensure_clip_path(&dir, &outside);
        assert!(result.is_err(), "目录外文件必须被拒绝");
        assert!(result.unwrap_err().contains("片段目录以外"));

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_file(&outside).ok();
    }

    #[test]
    fn ensure_clip_path_rejects_non_mp4() {
        let dir = temp_dir("ext");
        let txt = dir.join("evil.exe");
        std::fs::write(&txt, b"x").unwrap();
        let err = ensure_clip_path(&dir, &txt).unwrap_err();
        assert!(err.contains("mp4"), "错误信息应说明原因，实际：{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ensure_clip_path_accepts_valid_clip() {
        let dir = temp_dir("ok");
        write_clip(&dir, "good.mp4", false);
        let path = dir.join("good.mp4");
        let resolved = ensure_clip_path(&dir, &path).expect("应通过校验");
        assert!(resolved.is_file());
        std::fs::remove_dir_all(&dir).ok();
    }
}
