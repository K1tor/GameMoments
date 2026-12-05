/**
 * 片段库视图：列出录制产物，点开右侧看时间轴与元数据。
 *
 * 与引擎的对接契约（Tauri command，见 `src-tauri/src/main.rs`）：
 * - `list_clips()`            → `ClipEntry[]`
 * - `read_timeline(path)`     → `TimelineMetadata | null`
 * - `open_clip(path)`         → 用系统播放器打开
 * - `reveal_clip(path)`       → 在资源管理器中定位
 * - `delete_clip(path)`       → 移入回收站
 *
 * 界面不自己拼路径、不自己解析 JSON：所有文件系统操作都由 Rust 侧完成，
 * 前端只负责展示。这样权限边界清晰，也便于将来加校验。
 */

import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ClipEntry, TimelineMetadata, formatBytes, formatDuration } from "../lib/types";
import { ClipTimeline } from "./ClipTimeline";

type SortKey = "modified" | "duration" | "size";

export function ClipLibrary() {
  const [clips, setClips] = useState<ClipEntry[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [timeline, setTimeline] = useState<TimelineMetadata | null>(null);
  const [query, setQuery] = useState("");
  const [sortKey, setSortKey] = useState<SortKey>("modified");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [playhead, setPlayhead] = useState(0);

  const refresh = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const list = await invoke<ClipEntry[]>("list_clips");
      setClips(list);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // 选中片段 → 读取同名元数据
  useEffect(() => {
    let cancelled = false;
    if (!selected) {
      setTimeline(null);
      return;
    }
    void (async () => {
      try {
        const meta = await invoke<TimelineMetadata | null>("read_timeline", { path: selected });
        if (!cancelled) {
          setTimeline(meta);
          setPlayhead(0);
        }
      } catch (err) {
        if (!cancelled) {
          setError(String(err));
          setTimeline(null);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [selected]);

  const visible = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const filtered = needle
      ? clips.filter((clip) => clip.name.toLowerCase().includes(needle))
      : clips;

    const sorted = [...filtered];
    sorted.sort((a, b) => {
      switch (sortKey) {
        case "size":
          return b.bytes - a.bytes;
        case "duration": {
          const da = a.timeline?.duration_seconds ?? 0;
          const db = b.timeline?.duration_seconds ?? 0;
          return db - da;
        }
        default:
          return b.modified_ms - a.modified_ms;
      }
    });
    return sorted;
  }, [clips, query, sortKey]);

  const current = clips.find((clip) => clip.path === selected) ?? null;

  const handleDelete = async (path: string) => {
    // 二次确认：删除会进回收站，但仍需防误触
    if (!window.confirm("将这段片段移入回收站？")) return;
    try {
      await invoke("delete_clip", { path });
      if (selected === path) setSelected(null);
      await refresh();
    } catch (err) {
      setError(String(err));
    }
  };

  return (
    <div className="library">
      <header className="library-toolbar">
        <input
          type="search"
          placeholder="搜索片段…"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          className="library-search"
        />
        <select
          value={sortKey}
          onChange={(event) => setSortKey(event.target.value as SortKey)}
          className="library-sort"
        >
          <option value="modified">按时间</option>
          <option value="duration">按时长</option>
          <option value="size">按大小</option>
        </select>
        <button type="button" onClick={() => void refresh()} disabled={busy}>
          {busy ? "刷新中…" : "刷新"}
        </button>
        <span className="library-count">{visible.length} 段</span>
      </header>

      {error && (
        <div className="library-error" role="alert">
          {error}
        </div>
      )}

      <div className="library-body">
        <ul className="clip-list">
          {visible.length === 0 && !busy && (
            <li className="clip-empty">
              还没有片段。游戏里出现击杀时，会自动保存到这里。
            </li>
          )}
          {visible.map((clip) => (
            <li
              key={clip.path}
              className={`clip-row${clip.path === selected ? " is-selected" : ""}`}
              onClick={() => setSelected(clip.path)}
            >
              <div className="clip-meta">
                <strong>{clip.name}</strong>
                <span>
                  {clip.timeline
                    ? formatDuration(clip.timeline.duration_seconds)
                    : "—"}{" "}
                  · {formatBytes(clip.bytes)}
                  {clip.timeline && clip.timeline.markers.length > 0 && (
                    <> · {clip.timeline.markers.length} 个高光</>
                  )}
                </span>
              </div>
              <div className="clip-actions">
                <button
                  type="button"
                  onClick={(event) => {
                    event.stopPropagation();
                    void invoke("open_clip", { path: clip.path }).catch((err) =>
                      setError(String(err)),
                    );
                  }}
                >
                  播放
                </button>
                <button
                  type="button"
                  onClick={(event) => {
                    event.stopPropagation();
                    void invoke("reveal_clip", { path: clip.path }).catch((err) =>
                      setError(String(err)),
                    );
                  }}
                >
                  定位
                </button>
                <button
                  type="button"
                  className="danger"
                  onClick={(event) => {
                    event.stopPropagation();
                    void handleDelete(clip.path);
                  }}
                >
                  删除
                </button>
              </div>
            </li>
          ))}
        </ul>

        <aside className="clip-detail">
          {!current && <p className="clip-detail-hint">从左侧选择一个片段查看时间轴。</p>}

          {current && (
            <>
              <h2>{current.name}</h2>
              <dl className="clip-facts">
                <div>
                  <dt>时长</dt>
                  <dd>
                    {timeline ? formatDuration(timeline.duration_seconds) : "读取中…"}
                  </dd>
                </div>
                <div>
                  <dt>大小</dt>
                  <dd>{formatBytes(current.bytes)}</dd>
                </div>
                <div>
                  <dt>游戏</dt>
                  <dd>{timeline?.game_id ?? "未知"}</dd>
                </div>
                <div>
                  <dt>引擎</dt>
                  <dd>{timeline?.engine_version ?? "—"}</dd>
                </div>
              </dl>

              {timeline ? (
                <ClipTimeline
                  durationSeconds={timeline.duration_seconds}
                  markers={timeline.markers}
                  currentSeconds={playhead}
                  onSeek={setPlayhead}
                  onMarkerClick={(marker) => setPlayhead(marker.offset_seconds)}
                />
              ) : (
                <p className="clip-detail-hint">
                  这段片段没有时间轴元数据（可能是手动保存或旧版本录制的）。
                </p>
              )}

              {timeline && timeline.markers.length > 0 && (
                <ol className="marker-list">
                  {timeline.markers.map((marker, index) => (
                    <li key={`${marker.kind}-${marker.at}-${index}`}>
                      <button
                        type="button"
                        onClick={() => setPlayhead(marker.offset_seconds)}
                      >
                        <span className="marker-time">
                          {formatDuration(marker.offset_seconds)}
                        </span>
                        <span className="marker-label">{marker.label}</span>
                        <span className="marker-confidence">
                          {Math.round(marker.confidence * 100)}%
                        </span>
                      </button>
                    </li>
                  ))}
                </ol>
              )}
            </>
          )}
        </aside>
      </div>
    </div>
  );
}
