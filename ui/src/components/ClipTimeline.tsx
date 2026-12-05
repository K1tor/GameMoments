/**
 * 时间轴打点组件。
 *
 * 提示词要求：「生成同名的 .json 元数据文件，记录每个击杀/爆头事件在视频中的精确相对秒数，
 * 供前端播放器在进度条上渲染高光标记图标」。
 *
 * 本组件的两条设计约束：
 * 1. **位置由数据驱动**：`left = offset / duration`，不依赖固定的格子宽度，
 *    因此 20 秒的片段和 2 分钟的片段都能正确铺满。
 * 2. **重叠打点要能区分**：五杀会在 1~2 秒内落多个点，若严格按比例摆放会糊成一团。
 *    这里用「车道（lane）」错行：同组内距上一个点小于最小间距就换行。
 */

import { useMemo } from "react";
import { EventMarker, formatDuration, markerColor } from "../lib/types";

interface TimelineProps {
  /** 片段总时长（秒）。 */
  durationSeconds: number;
  /** 打点列表。 */
  markers: EventMarker[];
  /** 当前播放位置（秒）；未提供时不显示游标。 */
  currentSeconds?: number;
  /** 点击某条打点。 */
  onMarkerClick?: (marker: EventMarker) => void;
  /** 点击时间轴任意位置（用于 seek）。 */
  onSeek?: (seconds: number) => void;
}

/** 同一条车道上两个打点的最小间距（占总长的比例）。 */
const MIN_MARKER_GAP = 0.018;

/** 车道数上限：再多会让时间轴无限增高。 */
const MAX_LANES = 4;

/**
 * 标签显隐阈值：与最近邻打点的间距小于该比例时只显示圆点。
 *
 * 起因：五杀场景下 5 个打点挤在 1% 的宽度内，四个字的标签必然互相压字
 * （实测渲染出「爆头杀3杀」这种叠字）。文字是辅助信息，重叠时反而更难读，
 * 因此让位给圆点——完整信息仍在 title 提示与下方列表里。
 *
 * 取值依据：标签为 4 个 10px 汉字 ≈ 40px，在 900px 宽的轨道上占 0.044；
 * 留一点呼吸空间取 0.055。取过大的值（如 0.075）会把「间隔 1.5 秒」这种
 * 本可正常显示的组合也误藏掉。
 */
const LABEL_MIN_GAP = 0.055;

interface PlacedMarker {
  marker: EventMarker;
  /** 0..1 的横向位置。 */
  ratio: number;
  /** 车道序号（0 起）。 */
  lane: number;
  /** 是否显示文字标签（拥挤时隐藏，仅留圆点）。 */
  showLabel: boolean;
}

/** 把打点分配到车道，避免密集事件重叠。 */
function placeMarkers(markers: EventMarker[], duration: number): PlacedMarker[] {
  if (duration <= 0) return [];

  const sorted = [...markers].sort((a, b) => a.offset_seconds - b.offset_seconds);
  const lanes: PlacedMarker[][] = [];
  const placed: PlacedMarker[] = [];

  for (const marker of sorted) {
    const ratio = Math.min(1, Math.max(0, marker.offset_seconds / duration));

    // 找一条「上一个点离得够远」的车道
    let lane = 0;
    for (; lane < lanes.length; lane += 1) {
      const laneItems = lanes[lane];
      const last = laneItems[laneItems.length - 1];
      // 空车道（理论上不该出现，但防御性处理）直接可用
      if (!last || ratio - last.ratio >= MIN_MARKER_GAP) break;
    }

    if (lane === lanes.length) {
      if (lanes.length < MAX_LANES) {
        // 还有余量：开一条新车道
        lanes.push([]);
      } else {
        // 已到上限：挤进最后一条，允许重叠（宁可挤，也不要无限增高）
        lane = MAX_LANES - 1;
      }
    }

    const entry: PlacedMarker = { marker, ratio, lane, showLabel: true };
    lanes[lane].push(entry);
    placed.push(entry);
  }

  // 第二遍：与任一相邻打点过近的，隐藏文字
  for (let i = 0; i < placed.length; i += 1) {
    const prev = placed[i - 1];
    const next = placed[i + 1];
    const gapPrev = prev ? placed[i].ratio - prev.ratio : Infinity;
    const gapNext = next ? next.ratio - placed[i].ratio : Infinity;
    placed[i].showLabel = Math.min(gapPrev, gapNext) >= LABEL_MIN_GAP;
  }

  return placed;
}

export function ClipTimeline({
  durationSeconds,
  markers,
  currentSeconds,
  onMarkerClick,
  onSeek,
}: TimelineProps) {
  const placed = useMemo(
    () => placeMarkers(markers, durationSeconds),
    [markers, durationSeconds],
  );

  const laneCount = placed.reduce((max, p) => Math.max(max, p.lane + 1), 1);
  const trackHeight = Math.max(32, laneCount * 18 + 10);

  const handleTrackClick = (event: React.MouseEvent<HTMLDivElement>) => {
    if (!onSeek || durationSeconds <= 0) return;
    const rect = event.currentTarget.getBoundingClientRect();
    const ratio = (event.clientX - rect.left) / rect.width;
    onSeek(Math.min(durationSeconds, Math.max(0, ratio * durationSeconds)));
  };

  return (
    <div className="timeline">
      <div
        className="timeline-track"
        style={{ height: trackHeight }}
        onClick={handleTrackClick}
        role="slider"
        aria-label="片段时间轴"
        aria-valuemin={0}
        aria-valuemax={Math.round(durationSeconds)}
        aria-valuenow={Math.round(currentSeconds ?? 0)}
        tabIndex={0}
      >
        {placed.map((item, index) => (
          <button
            key={`${item.marker.kind}-${item.marker.at}-${index}`}
            type="button"
            className="timeline-marker"
            style={{
              left: `${item.ratio * 100}%`,
              top: item.lane * 18 + 4,
              backgroundColor: markerColor(item.marker.kind),
            }}
            title={`${item.marker.label} · ${formatDuration(item.marker.offset_seconds)}（置信度 ${Math.round(
              item.marker.confidence * 100,
            )}%）`}
            onClick={(event) => {
              event.stopPropagation();
              onMarkerClick?.(item.marker);
            }}
          >
            <span className="timeline-marker-dot" />
            {item.showLabel && (
              <span className="timeline-marker-label">{item.marker.label}</span>
            )}
          </button>
        ))}

        {currentSeconds !== undefined && durationSeconds > 0 && (
          <div
            className="timeline-cursor"
            style={{ left: `${Math.min(100, (currentSeconds / durationSeconds) * 100)}%` }}
          />
        )}
      </div>

      <div className="timeline-scale">
        <span>0:00</span>
        <span>{formatDuration(durationSeconds / 2)}</span>
        <span>{formatDuration(durationSeconds)}</span>
      </div>
    </div>
  );
}
