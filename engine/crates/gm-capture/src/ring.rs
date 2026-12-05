//! 环形缓冲：固定时长窗口 + 恒定内存占用。
//!
//! # 核心不变量
//!
//! 1. 缓冲内所有段的「墙钟跨度」≤ `window`（默认 30 秒，可配到 120 秒）；
//! 2. 淘汰以 GoP 为单位，且**永不淘汰正在被导出的段**（引用计数）；
//! 3. 内存/磁盘占用上界 = 码率 × 窗口，与运行时长无关。
//!
//! # 为什么用引用计数而不是复制
//!
//! 导出一段 30 秒的回放意味着读 75 MB 数据。若在导出时拷贝，内存峰值会翻倍。
//! 因此 [`SavePlan`] 只持有段的 `Arc` 引用，淘汰逻辑看到 `strong_count > 1`
//! 就跳过——导出完成后引用自然释放，段才真正可以回收。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use gm_core::{EngineError, EngineResult, RingBufferConfig, Timestamp};
use serde::{Deserialize, Serialize};

use crate::segment::{EncodedSegment, SegmentTimeline};

/// 环形缓冲统计。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RingStats {
    /// 当前段数。
    pub segments: usize,
    /// 当前驻留字节数。
    pub bytes: u64,
    /// 覆盖的时长（秒）。
    pub covered_seconds: f64,
    /// 已淘汰的段数。
    pub evicted: u64,
    /// 因被导出锁定而暂缓淘汰的段数。
    pub pinned: usize,
    /// 因覆盖不足被拒绝的导出请求数。
    pub rejected_requests: u64,
}

/// 对某个段的一次强引用，保证导出期间不会被淘汰。
#[derive(Debug, Clone)]
pub struct SegmentRef {
    /// 被锁定的段。
    pub segment: Arc<EncodedSegment>,
}

impl SegmentRef {
    /// 段起始时刻。
    #[must_use]
    pub fn started_at(&self) -> Timestamp {
        self.segment.started_at
    }

    /// 段结束时刻。
    #[must_use]
    pub fn ended_at(&self) -> Timestamp {
        self.segment.ended_at()
    }
}

/// 导出计划：告诉上层「要拼哪几段、从哪里开始、误差多大」。
#[derive(Debug, Clone)]
pub struct SavePlan {
    /// 按时间排序的待拼接段（已锁定）。
    pub segments: Vec<SegmentRef>,
    /// 请求的原始起点。
    pub requested_start: Timestamp,
    /// 实际可用的起点（对齐到关键帧之后）。
    pub actual_start: Timestamp,
    /// 请求的原始终点。
    pub requested_end: Timestamp,
    /// 实际可用的终点。
    pub actual_end: Timestamp,
    /// 总字节数。
    pub bytes: u64,
}

impl SavePlan {
    /// 对齐误差（请求起点与实际起点之差）。
    #[must_use]
    pub fn start_drift(&self) -> Duration {
        self.actual_start.saturating_duration_since(self.requested_start)
    }

    /// 实际导出时长。
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.actual_end.saturating_duration_since(self.actual_start)
    }

    /// 是否为空计划。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
}

/// 环形缓冲。
///
/// 内部用 `VecDeque` 存放 `Arc<EncodedSegment>`：从队头淘汰、队尾追加，
/// 都是 O(1)。导出时克隆 `Arc`，参考计数加一，淘汰逻辑自动避让。
#[derive(Debug)]
pub struct RingBuffer {
    config: RingBufferConfig,
    queue: VecDeque<Arc<EncodedSegment>>,
    timeline: SegmentTimeline,
    bytes: u64,
    evicted: u64,
    rejected_requests: u64,
}

impl RingBuffer {
    /// 用配置构造。
    #[must_use]
    pub fn new(config: RingBufferConfig) -> Self {
        Self {
            config,
            queue: VecDeque::new(),
            timeline: SegmentTimeline::new(),
            bytes: 0,
            evicted: 0,
            rejected_requests: 0,
        }
    }

    /// 当前配置。
    #[must_use]
    pub fn config(&self) -> &RingBufferConfig {
        &self.config
    }

    /// 更新窗口并立即执行一次淘汰。
    pub fn set_window(&mut self, window: Duration) {
        self.config.window = window;
        self.evict_expired(self.newest_time().unwrap_or(Timestamp::ZERO));
    }

    /// 追加一个已编码段。
    ///
    /// 追加后立即按时间窗口淘汰；返回被淘汰的段数。
    pub fn push(&mut self, segment: EncodedSegment) -> usize {
        let end = segment.ended_at();
        let arc = Arc::new(segment.clone());
        self.bytes = self.bytes.saturating_add(segment.bytes);
        self.timeline.insert(segment);
        self.queue.push_back(arc);

        self.evict_expired(end)
    }

    /// 按「最早时刻不得早于 `now - window`」淘汰。
    fn evict_expired(&mut self, now: Timestamp) -> usize {
        let cutoff = now.saturating_sub(self.config.window);
        let mut removed = 0;

        // 从队头开始：只要最早一段的结束时刻早于 cutoff，就可以整段淘汰
        while let Some(front) = self.queue.front() {
            if front.ended_at() > cutoff {
                break;
            }
            // 被导出锁定 → 停止淘汰（后续段都更新，同样不可能过期）
            if Arc::strong_count(front) > 1 {
                break;
            }
            let Some(segment) = self.queue.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(segment.bytes);
            self.timeline.remove_index(segment.index);
            self.evicted += 1;
            removed += 1;
        }

        removed
    }

    /// 最近一段的结束时刻。
    #[must_use]
    pub fn newest_time(&self) -> Option<Timestamp> {
        self.queue.back().map(|s| s.ended_at())
    }

    /// 最旧一段的起始时刻。
    #[must_use]
    pub fn oldest_time(&self) -> Option<Timestamp> {
        self.queue.front().map(|s| s.started_at)
    }

    /// 当前覆盖的时长。
    #[must_use]
    pub fn covered_duration(&self) -> Duration {
        match (self.oldest_time(), self.newest_time()) {
            (Some(start), Some(end)) => end.saturating_duration_since(start),
            _ => Duration::ZERO,
        }
    }

    /// 段数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// 当前驻留字节。
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// 统计快照。
    #[must_use]
    pub fn stats(&self) -> RingStats {
        RingStats {
            segments: self.queue.len(),
            bytes: self.bytes,
            covered_seconds: self.covered_duration().as_secs_f64(),
            evicted: self.evicted,
            pinned: self.queue.iter().filter(|s| Arc::strong_count(s) > 1).count(),
            rejected_requests: self.rejected_requests,
        }
    }

    /// 为区间 `[start, end]` 生成导出计划。
    ///
    /// # 对齐规则
    ///
    /// * 起点会**向后**对齐到最近的以关键帧开头的段
    ///   （宁可少录一点，也不要产出无法 `-c copy` 的流）；
    /// * 终点会**向前**收拢到段的边界；
    /// * 覆盖不足时返回 [`EngineError::InsufficientCoverage`]，
    ///   而不是交付一个缺头少尾的坏文件。
    ///
    /// 若希望「缓冲不够也从最早处开始导出」，用 [`Self::plan_save_clamped`]。
    pub fn plan_save(&mut self, start: Timestamp, end: Timestamp) -> EngineResult<SavePlan> {
        if end <= start {
            return Err(EngineError::RingBuffer(format!(
                "导出区间非法：start={start} end={end}"
            )));
        }

        let available_start = self.oldest_time();
        let available_end = self.newest_time();

        let (Some(available_start), Some(available_end)) = (available_start, available_end)
        else {
            self.rejected_requests += 1;
            return Err(EngineError::InsufficientCoverage {
                needed: end.saturating_duration_since(start),
                available: Duration::ZERO,
            });
        };

        if !self.timeline.covers(start, end) {
            self.rejected_requests += 1;
            return Err(EngineError::InsufficientCoverage {
                needed: end.saturating_duration_since(start),
                available: available_end.saturating_duration_since(available_start),
            });
        }

        self.build_plan(start, end)
    }

    /// 与 [`Self::plan_save`] 相同，但把区间**收拢**到缓冲实际覆盖的范围内，
    /// 而不是直接报错。
    ///
    /// 这是事件导出与手动保存该用的口径：开录第 3 秒就发生击杀时，
    /// 用户希望「能录多少录多少」，而不是一个错误对话框。
    ///
    /// 只有「完全无从下手」（缓冲为空、或区间与缓冲毫不重叠）时才报错。
    pub fn plan_save_clamped(
        &mut self,
        start: Timestamp,
        end: Timestamp,
    ) -> EngineResult<SavePlan> {
        if end <= start {
            return Err(EngineError::RingBuffer(format!(
                "导出区间非法：start={start} end={end}"
            )));
        }

        let (Some(available_start), Some(available_end)) =
            (self.oldest_time(), self.newest_time())
        else {
            self.rejected_requests += 1;
            return Err(EngineError::InsufficientCoverage {
                needed: end.saturating_duration_since(start),
                available: Duration::ZERO,
            });
        };

        // 区间与缓冲毫无交集
        if end <= available_start || start >= available_end {
            self.rejected_requests += 1;
            return Err(EngineError::InsufficientCoverage {
                needed: end.saturating_duration_since(start),
                available: available_end.saturating_duration_since(available_start),
            });
        }

        let clamped_start = start.max(available_start);
        let clamped_end = end.min(available_end);
        self.build_plan(clamped_start, clamped_end)
    }

    /// 实际构建导出计划（调用方已保证区间在覆盖内）。
    fn build_plan(&mut self, start: Timestamp, end: Timestamp) -> EngineResult<SavePlan> {
        // 起点对齐到关键帧段
        let Some(anchor) = self.timeline.first_keyframe_from(start) else {
            self.rejected_requests += 1;
            return Err(EngineError::RingBuffer(
                "缓冲内找不到可用于起点的关键帧段".to_owned(),
            ));
        };
        let actual_start = anchor.started_at.max(start.min(anchor.started_at));

        // 收集覆盖 [actual_start, end] 的段，并各自克隆 Arc 以锁定
        let needed: Vec<u64> = self
            .timeline
            .covering(actual_start, end)
            .into_iter()
            .map(|s| s.index)
            .collect();

        let mut segments = Vec::with_capacity(needed.len());
        let mut bytes = 0u64;
        let mut actual_end = actual_start;

        for index in needed {
            if let Some(pos) = self.queue.iter().position(|s| s.index == index) {
                let arc = Arc::clone(&self.queue[pos]);
                bytes = bytes.saturating_add(arc.bytes);
                actual_end = actual_end.max(arc.ended_at());
                segments.push(SegmentRef { segment: arc });
            }
        }

        if segments.is_empty() {
            self.rejected_requests += 1;
            return Err(EngineError::RingBuffer("没有可用分段".to_owned()));
        }

        Ok(SavePlan {
            segments,
            requested_start: start,
            actual_start,
            requested_end: end,
            actual_end,
            bytes,
        })
    }

    /// 清空全部内容（游戏退出、切换捕获源时调用）。
    ///
    /// 返回被丢弃的字节数，便于日志确认内存确实释放了。
    pub fn clear(&mut self) -> u64 {
        let freed = self.bytes;
        self.queue.clear();
        self.timeline.clear();
        self.bytes = 0;
        freed
    }

    /// 磁盘预算检查：超过 `disk_budget_bytes` 时淘汰最旧的段。
    ///
    /// 与时间窗口共同构成「双重保护」——时间窗口防内存，磁盘预算防硬盘被写满。
    pub fn enforce_disk_budget(&mut self) -> usize {
        let budget = self.config.disk_budget_bytes;
        if budget == 0 || self.bytes <= budget {
            return 0;
        }

        let mut removed = 0;
        while self.bytes > budget {
            let Some(front) = self.queue.front() else {
                break;
            };
            if Arc::strong_count(front) > 1 {
                break; // 导出中，暂缓
            }
            let Some(segment) = self.queue.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(segment.bytes);
            self.timeline.remove_index(segment.index);
            self.evicted += 1;
            removed += 1;
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(index: u64, start_secs: u64, dur_secs: u64, bytes: u64) -> EncodedSegment {
        EncodedSegment {
            index,
            started_at: Timestamp::from_secs(start_secs),
            duration: Duration::from_secs(dur_secs),
            bytes,
            starts_with_keyframe: true,
            keyframe_offsets: vec![0.0],
            path: None,
        }
    }

    fn ring() -> RingBuffer {
        RingBuffer::new(RingBufferConfig {
            window: Duration::from_secs(30),
            ..RingBufferConfig::default()
        })
    }

    #[test]
    fn push_keeps_segments_within_window() {
        let mut ring = ring();
        for i in 0..20 {
            ring.push(seg(i, i * 2, 2, 1_000));
        }
        // 40 秒数据，窗口 30 秒 → 应淘汰早期的
        assert!(ring.covered_duration() <= Duration::from_secs(32));
        assert!(ring.stats().evicted > 0);
    }

    #[test]
    fn memory_stays_constant_regardless_of_runtime() {
        let mut ring = ring();
        // 模拟 10 分钟运行，每 2 秒一段
        for i in 0..300 {
            ring.push(seg(i, i * 2, 2, 1_000_000));
        }
        let stats = ring.stats();
        // 窗口 30 秒 / 每段 2 秒 ≈ 15 段，允许 ±2 段抖动
        assert!(stats.segments <= 17, "段数应当恒定，实际 {}", stats.segments);
        assert!(stats.bytes <= 17 * 1_000_000, "内存应当恒定，实际 {}", stats.bytes);
    }

    #[test]
    fn plan_save_aligns_start_to_keyframe() {
        let mut ring = ring();
        for i in 0..10 {
            ring.push(seg(i, i * 2, 2, 500));
        }
        // 请求 [13, 17]：13 落在第 6 段（12..14）中间，应对齐到 12
        let plan = ring
            .plan_save(Timestamp::from_secs(13), Timestamp::from_secs(17))
            .expect("应当能规划");
        assert_eq!(plan.actual_start, Timestamp::from_secs(12));
        assert!(plan.start_drift() <= Duration::from_secs(2), "误差不应超过一个 GoP");
        assert!(!plan.is_empty());
        assert!(plan.bytes > 0);
    }

    #[test]
    fn plan_save_rejects_insufficient_coverage() {
        let mut ring = ring();
        ring.push(seg(0, 10, 2, 100));
        // 请求远超缓冲覆盖范围
        let err = ring
            .plan_save(Timestamp::from_secs(0), Timestamp::from_secs(5))
            .unwrap_err();
        assert!(matches!(err, EngineError::InsufficientCoverage { .. }));
        assert_eq!(ring.stats().rejected_requests, 1);
    }

    #[test]
    fn plan_save_rejects_inverted_range() {
        let mut ring = ring();
        ring.push(seg(0, 10, 2, 100));
        let err = ring
            .plan_save(Timestamp::from_secs(12), Timestamp::from_secs(10))
            .unwrap_err();
        assert!(matches!(err, EngineError::RingBuffer(_)));
    }

    #[test]
    fn pinned_segments_survive_eviction() {
        let mut ring = ring();
        for i in 0..5 {
            ring.push(seg(i, i * 2, 2, 1_000));
        }
        let plan = ring
            .plan_save(Timestamp::from_secs(0), Timestamp::from_secs(9))
            .expect("规划成功");
        let pinned_before = ring.bytes();

        // 继续推入大量新段，试图把旧段挤出去
        for i in 5..30 {
            ring.push(seg(i, i * 2, 2, 1_000));
        }

        // 已锁定的段必须还在（导出期间不能消失）
        for segment_ref in &plan.segments {
            let index = segment_ref.segment.index;
            assert!(
                ring.queue.iter().any(|s| s.index == index),
                "导出中的第 {index} 段被误淘汰"
            );
        }
        assert!(ring.bytes() >= pinned_before || ring.stats().pinned > 0);
        drop(plan);

        // 释放引用后，下一轮淘汰可以正常回收
        ring.push(seg(999, 1000, 2, 1_000));
        let stats = ring.stats();
        assert!(stats.bytes <= 40_000, "释放后内存应回落，实际 {}", stats.bytes);
    }

    #[test]
    fn clear_frees_everything() {
        let mut ring = ring();
        for i in 0..5 {
            ring.push(seg(i, i * 2, 2, 1_000));
        }
        let freed = ring.clear();
        assert_eq!(freed, 5_000);
        assert!(ring.is_empty());
        assert_eq!(ring.bytes(), 0);
        assert_eq!(ring.stats().segments, 0);
        assert!(ring.oldest_time().is_none());
    }

    #[test]
    fn disk_budget_evicts_oldest_first() {
        let mut ring = RingBuffer::new(RingBufferConfig {
            window: Duration::from_secs(120),
            disk_budget_bytes: 3_000,
            ..RingBufferConfig::default()
        });
        for i in 0..10 {
            ring.push(seg(i, i * 2, 2, 1_000));
        }
        let removed = ring.enforce_disk_budget();
        assert!(removed > 0, "超预算应当淘汰");
        assert!(ring.bytes() <= 3_000);
        // 淘汰的是最旧的段
        assert!(ring.oldest_time().unwrap() > Timestamp::from_secs(0));
    }

    #[test]
    fn set_window_immediately_trims() {
        let mut ring = RingBuffer::new(RingBufferConfig {
            window: Duration::from_secs(120),
            ..RingBufferConfig::default()
        });
        for i in 0..30 {
            ring.push(seg(i, i * 2, 2, 1_000));
        }
        assert!(ring.covered_duration() > Duration::from_secs(30));
        ring.set_window(Duration::from_secs(30));
        assert!(ring.covered_duration() <= Duration::from_secs(32));
    }

    #[test]
    fn plan_save_end_cannot_exceed_buffer() {
        let mut ring = ring();
        for i in 0..5 {
            ring.push(seg(i, i * 2, 2, 100));
        }
        // 请求到未来的时刻
        let err = ring
            .plan_save(Timestamp::from_secs(2), Timestamp::from_secs(100))
            .unwrap_err();
        assert!(matches!(err, EngineError::InsufficientCoverage { .. }));
    }
}
