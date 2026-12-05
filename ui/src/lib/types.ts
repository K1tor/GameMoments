/**
 * 与 Rust 引擎对齐的前端类型定义。
 *
 * 这些类型**逐字对应**引擎侧 `serde` 序列化后的形状：
 * - `TimelineMetadata`  ← gm-merge/src/lib.rs
 * - `EventMarker`       ← gm-merge/src/lib.rs
 * - `EngineSnapshot`    ← gm-engine/src/orchestrator.rs
 *
 * 改引擎结构时这里必须同步，否则界面会静默显示错误数据。
 */

/** 一条高光打点。 */
export interface EventMarker {
  /** 事件类型稳定 id，如 `kill` / `multikill`。 */
  kind: string;
  /** 中文展示名。 */
  label: string;
  /** 相对视频起点的秒数（保留 3 位小数）。 */
  offset_seconds: number;
  /** 绝对发生时刻（纳秒）。 */
  at: number;
  /** 置信度 0..1。 */
  confidence: number;
  /** 优先级，数值越大越值得看。 */
  priority: number;
}

/** 与视频同名的 `.json` 元数据。 */
export interface TimelineMetadata {
  schema_version: number;
  engine_version: string;
  game_id: string;
  clip_file: string;
  started_at: number;
  duration_seconds: number;
  markers: EventMarker[];
}

/** 片段库条目（界面侧聚合了文件信息与元数据）。 */
export interface ClipEntry {
  /** 视频文件绝对路径。 */
  path: string;
  /** 文件名。 */
  name: string;
  /** 字节数。 */
  bytes: number;
  /** 修改时间（毫秒）。 */
  modified_ms: number;
  /** 元数据；缺失时为空（老片段或写入失败）。 */
  timeline?: TimelineMetadata;
}

/** 环形缓冲统计。 */
export interface RingStats {
  segments: number;
  bytes: number;
  covered_seconds: number;
  evicted: number;
  pinned: number;
  rejected_requests: number;
}

/** 引擎快照（与 Rust `EngineSnapshot` 对齐）。 */
export interface EngineSnapshot {
  status: { status: "idle" | "waiting" | "recording" | "stopped" };
  ring: RingStats;
  pending_sessions: number;
  exported_clips: number;
  last_export: ExportOutcome | null;
  last_error: string | null;
  lifecycle: string;
  provider: string;
}

export interface ExportOutcome {
  video_path: string;
  metadata_path: string;
  duration_seconds: number;
  bytes: number;
  marker_count: number;
  start_drift_ms: number;
}

/** 事件类型 → 显示颜色。与引擎 EventKind::priority 的分档一致。 */
export const MARKER_COLORS: Record<string, string> = {
  multikill: "#f59e0b",
  headshot: "#ef4444",
  kill: "#3b82f6",
  objective_planted: "#8b5cf6",
  objective_defused: "#10b981",
  objective_exploded: "#f97316",
  round_win: "#22c55e",
  round_loss: "#64748b",
  death: "#475569",
  assist: "#94a3b8",
  match_end: "#eab308",
  manual_bookmark: "#06b6d4",
};

/** 取打点颜色，未知类型用中性灰。 */
export function markerColor(kind: string): string {
  return MARKER_COLORS[kind] ?? "#94a3b8";
}

/** 把秒数格式化成 `m:ss` 或 `h:mm:ss`。 */
export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "0:00";
  const total = Math.floor(seconds);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

/** 字节数 → 人类可读。 */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let index = 0;
  while (value >= 1024 && index < units.length - 1) {
    value /= 1024;
    index += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : 1)} ${units[index]}`;
}
