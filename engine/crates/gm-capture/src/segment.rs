//! 分段与 GoP 元数据。
//!
//! 编码器产出的是「以关键帧开头的分段」，而不是无边界的裸流。这样做的好处：
//!
//! 1. **零重编码导出**：任意一段的起点都在关键帧上，`-c copy` 拼接即可，
//!    不需要为了对齐再解一遍码（这也是提示词里「保留 GOP 结构」的实际含义）；
//! 2. **恒定内存占用**：淘汰粒度是整段，不会出现「半个 GOP 留在缓冲里」；
//! 3. **可预测的误差**：导出起点误差 ≤ 一个 GoP 长度（默认 2 秒），
//!    而不是误差随缓冲时长漂移。

use std::time::Duration;

use gm_core::Timestamp;
use serde::{Deserialize, Serialize};

/// 一个已编码分段（通常 1~2 秒）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncodedSegment {
    /// 分段序号，单调递增，用于排序与去重。
    pub index: u64,
    /// 分段起始的绝对时刻（取自捕获时钟，而非文件创建时间）。
    pub started_at: Timestamp,
    /// 分段时长。
    pub duration: Duration,
    /// 分段字节数。
    pub bytes: u64,
    /// 是否以关键帧开头。
    ///
    /// 导出只接受 `true` 的分段作为起点；中间段的该字段不影响拼接。
    pub starts_with_keyframe: bool,
    /// 分段内关键帧的相对偏移（秒），用于在 GoP 内部做更细的裁切。
    pub keyframe_offsets: Vec<f64>,
    /// 落盘路径（内存模式下为空）。
    pub path: Option<String>,
}

impl EncodedSegment {
    /// 分段结束时刻。
    #[must_use]
    pub fn ended_at(&self) -> Timestamp {
        self.started_at.saturating_add(self.duration)
    }

    /// 是否与给定区间有重叠。
    #[must_use]
    pub fn overlaps(&self, start: Timestamp, end: Timestamp) -> bool {
        self.started_at < end && self.ended_at() > start
    }

    /// 是否完全被区间覆盖。
    #[must_use]
    pub fn covered_by(&self, start: Timestamp, end: Timestamp) -> bool {
        self.started_at >= start && self.ended_at() <= end
    }

    /// 估算码率（bit/s）。
    #[must_use]
    pub fn bitrate(&self) -> u64 {
        let secs = self.duration.as_secs_f64();
        if secs <= 0.0 {
            return 0;
        }
        ((self.bytes as f64 * 8.0) / secs) as u64
    }
}

/// 分段时间轴：按起始时刻排序的索引，支持区间查询。
///
/// 与 [`crate::ring::RingBuffer`] 的分工：本结构只负责「查」，不负责「淘汰」；
/// 淘汰逻辑留在环形缓冲里，避免职责混杂。
#[derive(Debug, Default, Clone)]
pub struct SegmentTimeline {
    segments: Vec<EncodedSegment>,
}

impl SegmentTimeline {
    /// 空时间轴。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 插入一个分段，保持按起始时刻有序。
    pub fn insert(&mut self, segment: EncodedSegment) {
        let position = self
            .segments
            .binary_search_by_key(&segment.started_at, |s| s.started_at)
            .unwrap_or_else(|idx| idx);
        self.segments.insert(position, segment);
    }

    /// 移除指定序号的分段，返回是否移除成功。
    pub fn remove_index(&mut self, index: u64) -> bool {
        if let Some(pos) = self.segments.iter().position(|s| s.index == index) {
            self.segments.remove(pos);
            return true;
        }
        false
    }

    /// 清空。
    pub fn clear(&mut self) {
        self.segments.clear();
    }

    /// 分段数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// 全部段（只读）。
    #[must_use]
    pub fn all(&self) -> &[EncodedSegment] {
        &self.segments
    }

    /// 时间轴覆盖的区间（首段起点, 末段终点）。
    #[must_use]
    pub fn span(&self) -> Option<(Timestamp, Timestamp)> {
        let first = self.segments.first()?;
        let last = self.segments.last()?;
        Some((first.started_at, last.ended_at()))
    }

    /// 总时长（各段时长之和，不做去重）。
    #[must_use]
    pub fn total_duration(&self) -> Duration {
        self.segments.iter().map(|s| s.duration).sum()
    }

    /// 总字节数。
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.bytes).sum()
    }

    /// 找出覆盖 `[start, end]` 所需的全部段（含首尾重叠段）。
    #[must_use]
    pub fn covering(&self, start: Timestamp, end: Timestamp) -> Vec<&EncodedSegment> {
        self.segments
            .iter()
            .filter(|s| s.overlaps(start, end))
            .collect()
    }

    /// 找出 `[start, end]` 内第一个以关键帧开头的段——导出起点必须落在这里。
    #[must_use]
    pub fn first_keyframe_from(&self, start: Timestamp) -> Option<&EncodedSegment> {
        self.segments
            .iter()
            .find(|s| s.starts_with_keyframe && s.ended_at() > start)
    }

    /// 区间是否被完整覆盖（用于判断「缓存够不够导出这一段」）。
    #[must_use]
    pub fn covers(&self, start: Timestamp, end: Timestamp) -> bool {
        let Some((span_start, span_end)) = self.span() else {
            return false;
        };
        if start < span_start || end > span_end {
            return false;
        }
        // 检查区间内部没有空洞（连续段之间不应有超过 1 个 GoP 的间隙）
        let mut cursor = start;
        for segment in self.segments.iter().filter(|s| s.ended_at() > start) {
            if segment.started_at > cursor {
                return false; // 中间有洞
            }
            if segment.ended_at() >= end {
                return true;
            }
            cursor = segment.ended_at();
        }
        false
    }
}

/// 段序号分配器（保证单调递增，避免时间回拨导致乱序）。
#[derive(Debug, Default)]
pub struct SegmentIndex {
    next: u64,
}

impl SegmentIndex {
    /// 从 0 开始。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 取下一个序号。
    pub fn take(&mut self) -> u64 {
        let value = self.next;
        self.next += 1;
        value
    }

    /// 当前计数。
    #[must_use]
    pub fn allocated(&self) -> u64 {
        self.next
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

    #[test]
    fn segment_end_and_overlap() {
        let s = seg(0, 10, 2, 1000);
        assert_eq!(s.ended_at(), Timestamp::from_secs(12));
        assert!(s.overlaps(Timestamp::from_secs(11), Timestamp::from_secs(13)));
        assert!(!s.overlaps(Timestamp::from_secs(12), Timestamp::from_secs(14)));
        assert!(s.covered_by(Timestamp::from_secs(10), Timestamp::from_secs(12)));
        assert!(!s.covered_by(Timestamp::from_secs(11), Timestamp::from_secs(12)));
    }

    #[test]
    fn bitrate_estimate() {
        // 1 秒 1 MB → 8 Mbps
        let s = seg(0, 0, 1, 1_000_000);
        assert_eq!(s.bitrate(), 8_000_000);
    }

    #[test]
    fn timeline_keeps_order_even_if_inserted_out_of_order() {
        let mut timeline = SegmentTimeline::new();
        timeline.insert(seg(2, 20, 2, 100));
        timeline.insert(seg(0, 10, 2, 100));
        timeline.insert(seg(1, 15, 2, 100));
        let starts: Vec<_> = timeline.all().iter().map(|s| s.started_at.as_nanos()).collect();
        let mut sorted = starts.clone();
        sorted.sort_unstable();
        assert_eq!(starts, sorted);
    }

    #[test]
    fn covering_returns_all_overlapping_segments() {
        let mut timeline = SegmentTimeline::new();
        for i in 0..5 {
            timeline.insert(seg(i, 10 + i * 2, 2, 100));
        }
        let hit = timeline.covering(Timestamp::from_secs(12), Timestamp::from_secs(18));
        assert!(hit.len() >= 3, "应覆盖 12..18，实际 {hit:?}");
    }

    #[test]
    fn first_keyframe_from_skips_non_keyframe_segments() {
        let mut timeline = SegmentTimeline::new();
        let mut middle = seg(1, 12, 2, 100);
        middle.starts_with_keyframe = false;
        timeline.insert(seg(0, 10, 2, 100));
        timeline.insert(middle);
        timeline.insert(seg(2, 14, 2, 100));

        let found = timeline
            .first_keyframe_from(Timestamp::from_secs(13))
            .expect("应找到关键帧段");
        assert_eq!(found.index, 2, "应跳过非关键帧的中间段");
    }

    #[test]
    fn covers_detects_gaps() {
        let mut timeline = SegmentTimeline::new();
        timeline.insert(seg(0, 10, 2, 100)); // 10..12
        timeline.insert(seg(1, 20, 2, 100)); // 20..22，中间有洞
        assert!(!timeline.covers(Timestamp::from_secs(10), Timestamp::from_secs(22)));
        assert!(timeline.covers(Timestamp::from_secs(10), Timestamp::from_secs(12)));
    }

    #[test]
    fn covers_rejects_request_beyond_span() {
        let mut timeline = SegmentTimeline::new();
        timeline.insert(seg(0, 10, 2, 100));
        assert!(!timeline.covers(Timestamp::from_secs(5), Timestamp::from_secs(11)));
        assert!(!timeline.covers(Timestamp::from_secs(10), Timestamp::from_secs(99)));
    }

    #[test]
    fn remove_and_totals() {
        let mut timeline = SegmentTimeline::new();
        timeline.insert(seg(0, 10, 2, 1_000));
        timeline.insert(seg(1, 12, 2, 2_000));
        assert_eq!(timeline.total_bytes(), 3_000);
        assert_eq!(timeline.total_duration(), Duration::from_secs(4));
        assert!(timeline.remove_index(0));
        assert!(!timeline.remove_index(99));
        assert_eq!(timeline.total_bytes(), 2_000);
    }

    #[test]
    fn span_reports_first_start_and_last_end() {
        let mut timeline = SegmentTimeline::new();
        timeline.insert(seg(0, 10, 2, 1));
        timeline.insert(seg(1, 12, 2, 1));
        let (start, end) = timeline.span().expect("非空");
        assert_eq!(start, Timestamp::from_secs(10));
        assert_eq!(end, Timestamp::from_secs(14));
    }

    #[test]
    fn segment_index_is_monotonic() {
        let mut index = SegmentIndex::new();
        assert_eq!(index.take(), 0);
        assert_eq!(index.take(), 1);
        assert_eq!(index.allocated(), 2);
    }
}
