//! GameMoments 桌面外壳的 Tauri 入口。
//!
//! 设计原则：**command 只做转发与类型转换**，真正的逻辑在 `gm-clips`
//! （以及 `engine` 工作区的各个 crate）里。这样绝大多数行为都能被 `cargo test`
//! 覆盖，Tauri 只承担「把前端请求接到 Rust 函数」这一件事。

use std::path::PathBuf;
use std::sync::Mutex;

use gm_clips::ClipEntry;
use gm_core::{EngineConfig, ManualClock, Timestamp};
use gm_engine::orchestrator::{Engine, EngineSnapshot};
use gm_merge::TimelineMetadata;
use tauri::State;

/// 应用状态。
struct AppState {
    /// 片段输出目录。
    clips_dir: PathBuf,
    /// 引擎实例（外壳只读取快照；真实录制由引擎线程驱动）。
    engine: Mutex<Engine<ManualClock>>,
}

/// 解析片段目录。
///
/// 优先用环境变量覆盖（便于测试与便携版），否则用「视频」目录下的子目录。
fn resolve_clips_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("GAMEMOMENTS_CLIPS_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    std::env::var("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Videos").join("GameMoments"))
        .unwrap_or_else(|_| PathBuf::from("clips"))
}

#[tauri::command]
fn list_clips(state: State<'_, AppState>) -> Result<Vec<ClipEntry>, String> {
    gm_clips::list_clips(&state.clips_dir).map_err(|e| format!("列举片段失败：{e}"))
}

#[tauri::command]
fn read_timeline(
    path: String,
    state: State<'_, AppState>,
) -> Result<Option<TimelineMetadata>, String> {
    let resolved = gm_clips::ensure_clip_path(&state.clips_dir, std::path::Path::new(&path))?;
    gm_clips::read_timeline(&resolved).map_err(|e| format!("读取元数据失败：{e}"))
}

#[tauri::command]
fn open_clip(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let resolved = gm_clips::ensure_clip_path(&state.clips_dir, std::path::Path::new(&path))?;
    gm_clips::open_clip(&resolved)
}

#[tauri::command]
fn reveal_clip(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let resolved = gm_clips::ensure_clip_path(&state.clips_dir, std::path::Path::new(&path))?;
    gm_clips::reveal_clip(&resolved)
}

#[tauri::command]
fn delete_clip(path: String, state: State<'_, AppState>) -> Result<(), String> {
    let resolved = gm_clips::ensure_clip_path(&state.clips_dir, std::path::Path::new(&path))?;
    gm_clips::delete_clip(&resolved)
}

#[tauri::command]
fn get_engine_snapshot(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    let engine = state
        .engine
        .lock()
        .map_err(|_| "引擎状态锁被毒化".to_owned())?;
    Ok(engine.snapshot())
}

#[tauri::command]
fn get_clips_dir(state: State<'_, AppState>) -> String {
    state.clips_dir.to_string_lossy().into_owned()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let clips_dir = resolve_clips_dir();

    let mut config = EngineConfig::default();
    config.output_dir = clips_dir.to_string_lossy().into_owned();

    let engine = Engine::new(
        config,
        ManualClock::new(Timestamp::from_system_time(std::time::SystemTime::now())),
    );

    tauri::Builder::default()
        .manage(AppState {
            clips_dir,
            engine: Mutex::new(engine),
        })
        .invoke_handler(tauri::generate_handler![
            list_clips,
            read_timeline,
            open_clip,
            reveal_clip,
            delete_clip,
            get_engine_snapshot,
            get_clips_dir,
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 启动失败");
}
