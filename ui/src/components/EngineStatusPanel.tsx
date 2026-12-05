/**
 * 录制状态面板：显示引擎真实状态，而不是写死的占位文案。
 *
 * 数据源：`get_engine_snapshot()` → `EngineSnapshot`（与 Rust 结构体逐字段对齐）。
 * 轮询间隔 1 秒——环形缓冲统计变化不频繁，没必要更密。
 */

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { EngineSnapshot, formatBytes } from "../lib/types";

const STATUS_TEXT: Record<string, string> = {
  idle: "空闲",
  waiting: "等待游戏",
  recording: "录制中",
  stopped: "已停止",
};

export function EngineStatusPanel() {
  const [snapshot, setSnapshot] = useState<EngineSnapshot | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;

    const poll = async () => {
      try {
        const next = await invoke<EngineSnapshot>("get_engine_snapshot");
        if (!cancelled) {
          setSnapshot(next);
          setError(null);
        }
      } catch (err) {
        if (!cancelled) setError(String(err));
      }
      if (!cancelled) {
        timer = window.setTimeout(poll, 1000);
      }
    };

    void poll();
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, []);

  if (error) {
    return (
      <section className="status-panel status-panel-error">
        <p>无法读取引擎状态：{error}</p>
        <p className="hint">引擎可能尚未启动。可以先运行 `gm doctor` 检查环境。</p>
      </section>
    );
  }

  if (!snapshot) {
    return <section className="status-panel">正在读取引擎状态…</section>;
  }

  const status = snapshot.status.status;
  const bufferPercent =
    snapshot.ring.covered_seconds > 0
      ? Math.min(100, (snapshot.ring.covered_seconds / 120) * 100)
      : 0;

  return (
    <section className={`status-panel status-${status}`}>
      <header className="status-header">
        <span className={`status-dot status-dot-${status}`} aria-hidden />
        <h2>{STATUS_TEXT[status] ?? status}</h2>
        <span className="status-provider">{snapshot.provider}</span>
      </header>

      <dl className="status-facts">
        <div>
          <dt>环形缓存</dt>
          <dd>
            {snapshot.ring.covered_seconds.toFixed(1)} 秒 ·{" "}
            {formatBytes(snapshot.ring.bytes)} · {snapshot.ring.segments} 段
          </dd>
        </div>
        <div>
          <dt>待导出会话</dt>
          <dd>{snapshot.pending_sessions}</dd>
        </div>
        <div>
          <dt>已保存片段</dt>
          <dd>{snapshot.exported_clips}</dd>
        </div>
        <div>
          <dt>生命周期</dt>
          <dd>{snapshot.lifecycle}</dd>
        </div>
      </dl>

      <div className="status-buffer">
        <div className="status-buffer-bar" style={{ width: `${bufferPercent}%` }} />
      </div>

      {snapshot.ring.pinned > 0 && (
        <p className="hint">
          {snapshot.ring.pinned} 段正在导出中（导出期间不会被缓存淘汰）。
        </p>
      )}

      {snapshot.last_error && (
        <p className="status-error" role="alert">
          最近一次错误：{snapshot.last_error}
        </p>
      )}

      {snapshot.last_export && (
        <p className="hint">
          刚保存：{snapshot.last_export.metadata_path.split(/[\\/]/).pop()}（
          {snapshot.last_export.duration_seconds.toFixed(1)} 秒 ·{" "}
          {snapshot.last_export.marker_count} 个高光）
        </p>
      )}
    </section>
  );
}
