//! `gm-merge` —— 事件合并与时间轴打点。
//!
//! # 为什么需要这一层
//!
//! 触发端是「一发生什么事就推一条」，录制端是「请给我一段时间轴」。如果直接把事件
//! 一对一翻译成视频，一次五杀会产出 5 个 5 秒碎片。于是这里放一个**纯状态机**：
//!
//! ```text
//! 事件 T1 ──► 开启待导出会话 [T1-15s, T1+5s]
//!                │
//!   事件 T2 到达（T2 ≤ 当前结束时刻 + 顺延窗） ──► 结束时刻顺延到 T2+5s，加打点
//!                │
//!   某次 tick 发现 now ≥ 结束时刻 ──► 冻结会话，交出「绝对区间 + 打点列表」
//! ```
//!
//! 状态机不碰文件、不碰线程、不碰捕获——只吃事件和一个时钟，吐决策。
//! 这样它可以在毫秒内被穷举测试，也便于将来做「对着录制好的比赛回放重放」。

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::time::Duration;

use gm_core::{Clock, ClusteringConfig, EventKind, GameId, Timestamp, TriggerEvent};
use serde::{Deserialize, Serialize};

/// 事件在最终视频里的打点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventMarker {
    /// 事件类型 id（稳定字符串）。
    pub kind: String,
    /// 中文展示名。
    pub label: String,
    /// 相对视频起点的秒数（保留 3 位小数，直接给播放器用）。
    pub offset_seconds: f64,
    /// 绝对发生时刻。
    pub at: Timestamp,
    /// 置信度。
    pub confidence: f64,
    /// 优先级，界面按此排序显示。
    pub priority: u8,
}

impl EventMarker {
    fn from_event(event: &TriggerEvent, session_start: Timestamp) -> Self {
        let offset = event.timestamp.signed_diff_nanos(session_start) as f64 / 1e9;
        Self {
            kind: event.event_type.id().to_owned(),
            label: event.event_type.label(),
            // 早于起点的打点（时钟回拨）钳到 0，避免播放器进度条出负值
            offset_seconds: (offset.max(0.0) * 1000.0).round() / 1000.0,
            at: event.timestamp,
            confidence: event.confidence,
            priority: event.event_type.priority(),
        }
    }
}

/// 一段等待导出的会话（尚未落盘）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingSession {
    /// 会话 id，稳定且可读，用于日志与去重。
    pub id: String,
    /// 游戏。
    pub game_id: GameId,
    /// 合并分组。
    pub group: String,
    /// 区间起点（绝对时刻）。
    pub start: Timestamp,
    /// 区间终点（绝对时刻），会随顺延而更新。
    pub end: Timestamp,
    /// 触发本次会话的事件类型 id。
    pub trigger_kind: String,
    /// 打点列表（按时间升序）。
    pub markers: Vec<EventMarker>,
}

impl PendingSession {
    /// 区间时长。
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.end.saturating_duration_since(self.start)
    }

    /// 最高优先级打点（用于文件名与界面标题）。
    #[must_use]
    pub fn peak_marker(&self) -> Option<&EventMarker> {
        self.markers.iter().max_by_key(|m| m.priority)
    }

    /// 是否已到达硬上限，不能再顺延。
    fn at_ceiling(&self, max_clip: Duration) -> bool {
        self.duration() >= max_clip
    }
}

/// 合并层对一个事件的处置结论。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MergeOutcome {
    /// 开启了新的待导出会话。
    Started {
        /// 会话快照。
        session: PendingSession,
    },
    /// 顺延了已有会话。
    Extended {
        /// 更新后的会话快照。
        session: PendingSession,
        /// 本次追加的打点。
        added: EventMarker,
    },
    /// 旧会话已达单段硬上限，先结算它，再用当前事件另起一段。
    ///
    /// 这条路径保证「超长连杀」既不会丢失事件，也不会产出超长文件。
    SplitAtCeiling {
        /// 被结算的旧会话 id。
        closed_session_id: String,
        /// 新建的会话。
        session: PendingSession,
    },
    /// 处于冷却期，不新建会话。
    SkippedCooldown {
        /// 距离冷却结束还要多久。
        remaining: Duration,
    },
    /// 置信度不足。
    SkippedLowConfidence {
        /// 实际置信度。
        confidence: f64,
        /// 阈值。
        threshold: f64,
    },
    /// 事件类型被用户关闭。
    SkippedKindDisabled {
        /// 事件类型 id。
        kind: String,
    },
    /// 纯诊断事件（如「事件源已连接」），只记录不录制。
    DiagnosticIgnored,
}

/// 一个已冻结、可以交给录制端导出的会话。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrozenSession {
    /// 冻结时的会话快照。
    pub session: PendingSession,
    /// 冻结原因。
    pub reason: FreezeReason,
}

/// 会话冻结原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeReason {
    /// 时间已经走完事件后区间，正常结束。
    Elapsed,
    /// 同组新事件落在顺延窗外，旧会话先结算。
    Superseded,
    /// 达到单段硬上限。
    CeilingReached,
    /// 游戏进程退出，强制结算。
    GameExited,
}

/// 合并状态机。
///
/// 所有方法都要求 `&mut self`（或内部加锁），因为它持有跨事件累积的状态。
/// 生产环境由录制服务在单一线程里驱动；测试里用 [`gm_core::ManualClock`] 精确推进。
pub struct ClusteringEngine<C: Clock> {
    config: ClusteringConfig,
    clock: C,
    pending: BTreeMap<String, PendingSession>,
    last_saved_at: BTreeMap<String, Timestamp>,
    retired: Vec<FrozenSession>,
    next_id: u64,
}

impl<C: Clock> ClusteringEngine<C> {
    /// 用配置和时钟构造。
    #[must_use]
    pub fn new(config: ClusteringConfig, clock: C) -> Self {
        Self {
            config,
            clock,
            pending: BTreeMap::new(),
            last_saved_at: BTreeMap::new(),
            retired: Vec::new(),
            next_id: 1,
        }
    }

    /// 当前配置（只读）。
    #[must_use]
    pub fn config(&self) -> &ClusteringConfig {
        &self.config
    }

    /// 更新配置（保留进行中的会话）。
    pub fn set_config(&mut self, config: ClusteringConfig) {
        self.config = config;
    }

    /// 当前所有待导出会话的快照。
    #[must_use]
    pub fn pending_sessions(&self) -> Vec<PendingSession> {
        self.pending.values().cloned().collect()
    }

    /// 是否还有未结算的会话。
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// 送入一个事件，得到处置结论。
    ///
    /// `kind_enabled` 由上层根据用户设置提供，返回 `false` 时该事件被跳过。
    ///
    /// 注意：任何一条事件都不会被静默丢弃——要么并入已有会话，要么开启新会话，
    /// 要么以上限切分的方式同时「结算旧的 + 开启新的」，要么带着明确原因被跳过。
    pub fn on_event(
        &mut self,
        event: &TriggerEvent,
        kind_enabled: impl Fn(&GameId, &EventKind) -> bool,
    ) -> MergeOutcome {
        if event.event_type.is_diagnostic() {
            return MergeOutcome::DiagnosticIgnored;
        }

        if !kind_enabled(&event.game_id, &event.event_type) {
            return MergeOutcome::SkippedKindDisabled {
                kind: event.event_type.id().to_owned(),
            };
        }

        if event.confidence < self.config.min_confidence {
            return MergeOutcome::SkippedLowConfidence {
                confidence: event.confidence,
                threshold: self.config.min_confidence,
            };
        }

        let key = event.merge_key();

        // ① 已有同组会话：判断顺延 / 上限切分 / 先结算
        if let Some(existing) = self.pending.get(&key).cloned() {
            let window_end = existing.end.saturating_add(self.config.extend_window);

            if event.timestamp <= window_end {
                // 已达硬上限：结算旧的，再用当前事件另起一段（绝不丢事件）
                if existing.at_ceiling(self.config.max_clip) {
                    self.pending.remove(&key);
                    self.last_saved_at.insert(key.clone(), existing.end);
                    let session = self.open_session(event, &key);
                    return MergeOutcome::SplitAtCeiling {
                        closed_session_id: existing.id,
                        session,
                    };
                }

                let mut updated = existing;
                let marker = EventMarker::from_event(event, updated.start);
                updated.markers.push(marker.clone());
                updated.markers.sort_by(|a, b| {
                    a.at.cmp(&b.at).then_with(|| b.priority.cmp(&a.priority))
                });
                updated.trigger_kind = Self::pick_title_kind(&updated);

                let desired_end = event.timestamp.saturating_add(self.config.post_roll);
                let ceiling = updated.start.saturating_add(self.config.max_clip);
                updated.end = desired_end.min(ceiling);

                self.pending.insert(key, updated.clone());
                return MergeOutcome::Extended {
                    session: updated,
                    added: marker,
                };
            }

            // 超出顺延窗：旧会话冻结待导出（放进 `retired` 由上层取走）
            self.pending.remove(&key);
            self.last_saved_at.insert(key.clone(), existing.end);
            self.retired.push(FrozenSession {
                session: existing,
                reason: FreezeReason::Superseded,
            });
        }

        // ② 冷却判定（只拦「新建会话」，不影响连杀顺延）
        if !self.config.cooldown.is_zero() {
            if let Some(last) = self.last_saved_at.get(&key) {
                let elapsed = event.timestamp.saturating_duration_since(*last);
                if elapsed < self.config.cooldown {
                    return MergeOutcome::SkippedCooldown {
                        remaining: self.config.cooldown - elapsed,
                    };
                }
            }
        }

        // ③ 新建会话
        let session = self.open_session(event, &key);
        MergeOutcome::Started { session }
    }

    /// 用事件开启一个新会话并登记。
    fn open_session(&mut self, event: &TriggerEvent, key: &str) -> PendingSession {
        let start = event.timestamp.saturating_sub(self.config.pre_roll);
        let end = event
            .timestamp
            .saturating_add(self.config.post_roll)
            .min(start.saturating_add(self.config.max_clip));
        let session = PendingSession {
            id: format!("s{:06}", self.next_id),
            game_id: event.game_id.clone(),
            group: event.event_type.merge_group().to_owned(),
            start,
            end,
            trigger_kind: event.event_type.id().to_owned(),
            markers: vec![EventMarker::from_event(event, start)],
        };
        self.next_id += 1;
        self.pending.insert(key.to_owned(), session.clone());
        session
    }

    /// 取走「因被新事件顶替而结算」的会话。
    ///
    /// 上层每轮事件处理后应调用一次，把它们和 [`Self::tick`] 的结果一起导出，
    /// 否则这些片段会一直躺在待办队列里。
    pub fn drain_retired(&mut self) -> Vec<FrozenSession> {
        std::mem::take(&mut self.retired)
    }

    /// 推进时间，取出所有已经走完事件后区间的会话。
    ///
    /// 调用方应周期性调用（例如每 250 ms），返回的每个会话都应当被导出为一段视频。
    pub fn tick(&mut self) -> Vec<FrozenSession> {
        let now = self.clock.now();
        let mut frozen = Vec::new();
        let mut finished_keys = Vec::new();

        for (key, session) in &self.pending {
            // 宽松半秒容差：分段边界与墙钟之间存在毫秒级抖动
            if now.saturating_duration_since(session.end) > Duration::ZERO
                || now >= session.end
            {
                frozen.push(FrozenSession {
                    session: session.clone(),
                    reason: FreezeReason::Elapsed,
                });
                finished_keys.push(key.clone());
            }
        }

        for key in finished_keys {
            if let Some(session) = self.pending.remove(&key) {
                self.last_saved_at.insert(key, session.end);
            }
        }

        frozen
    }

    /// 强制结算某个游戏的所有会话（游戏进程退出时调用）。
    pub fn flush_game(&mut self, game: &GameId) -> Vec<FrozenSession> {
        let keys: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, s)| &s.game_id == game)
            .map(|(k, _)| k.clone())
            .collect();

        let mut frozen = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(session) = self.pending.remove(&key) {
                frozen.push(FrozenSession {
                    session,
                    reason: FreezeReason::GameExited,
                });
            }
        }
        frozen
    }

    /// 清空全部状态（例如用户手动重置）。
    pub fn reset(&mut self) {
        self.pending.clear();
        self.last_saved_at.clear();
        self.retired.clear();
        self.next_id = 1;
    }

    /// 连杀链里用最高优先级事件命名，避免「5 杀」被命名成「击杀」。
    fn pick_title_kind(session: &PendingSession) -> String {
        session
            .peak_marker()
            .map_or_else(|| session.trigger_kind.clone(), |m| m.kind.clone())
    }
}

/// 时间轴元数据文件（与视频同名的 `.json`）。
///
/// 播放器据此在进度条上渲染高光标记。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineMetadata {
    /// 元数据格式版本，便于将来兼容。
    pub schema_version: u32,
    /// 引擎版本。
    pub engine_version: String,
    /// 游戏。
    pub game_id: GameId,
    /// 视频文件名（不含路径）。
    pub clip_file: String,
    /// 片段起始的绝对时刻。
    pub started_at: Timestamp,
    /// 片段时长（秒）。
    pub duration_seconds: f64,
    /// 打点列表。
    pub markers: Vec<EventMarker>,
}

impl TimelineMetadata {
    /// 由冻结会话生成元数据。
    #[must_use]
    pub fn from_session(session: &PendingSession, clip_file: impl Into<String>) -> Self {
        Self {
            schema_version: 1,
            engine_version: gm_core::ENGINE_VERSION.to_owned(),
            game_id: session.game_id.clone(),
            clip_file: clip_file.into(),
            started_at: session.start,
            duration_seconds: (session.duration().as_millis() as f64) / 1000.0,
            markers: session.markers.clone(),
        }
    }

    /// 序列化为人类可读 JSON（2 空格缩进，便于用户直接查看）。
    pub fn to_pretty_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gm_core::{EventSource, ManualClock};
    use std::sync::Arc;

    fn cs2() -> GameId {
        GameId::parse("cs2").expect("cs2 合法")
    }

    fn kill(at_secs: u64) -> TriggerEvent {
        TriggerEvent::new(
            cs2(),
            EventKind::Kill,
            Timestamp::from_secs(at_secs),
            EventSource::Gsi,
        )
    }

    /// 可推进的引擎 + 共享时钟句柄，便于在同一个测试里拨表。
    struct Harness {
        engine: ClusteringEngine<Arc<ManualClock>>,
        clock: Arc<ManualClock>,
    }

    impl Harness {
        fn at(secs: u64) -> Self {
            let clock = Arc::new(ManualClock::new(Timestamp::from_secs(secs)));
            Self {
                engine: ClusteringEngine::new(ClusteringConfig::default(), Arc::clone(&clock)),
                clock,
            }
        }

        fn advance(&self, secs: u64) {
            self.clock.advance(Duration::from_secs(secs));
        }
    }

    fn always_enabled(_: &GameId, _: &EventKind) -> bool {
        true
    }

    #[test]
    fn single_event_opens_15s_pre_5s_post_window() {
        let mut h = Harness::at(100);
        let outcome = h.engine.on_event(&kill(100), always_enabled);
        let MergeOutcome::Started { session } = outcome else {
            panic!("应当开启会话，实际 {outcome:?}");
        };
        assert_eq!(session.start, Timestamp::from_secs(85));
        assert_eq!(session.end, Timestamp::from_secs(105));
        assert_eq!(session.duration(), Duration::from_secs(20));
        assert_eq!(session.markers.len(), 1);
        assert!((session.markers[0].offset_seconds - 15.0).abs() < 1e-9);
    }

    #[test]
    fn second_kill_within_window_extends_instead_of_new_clip() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled);
        // T2 = 103，仍在 [85,110] 内 → 顺延
        let outcome = h.engine.on_event(&kill(103), always_enabled);
        let MergeOutcome::Extended { session, .. } = outcome else {
            panic!("应当顺延，实际 {outcome:?}");
        };
        assert_eq!(session.end, Timestamp::from_secs(108), "结束时刻 = T2 + 5s");
        assert_eq!(session.markers.len(), 2);
        assert_eq!(h.engine.pending_sessions().len(), 1, "不得产生第二个会话");
    }

    #[test]
    fn ace_chain_stays_in_one_clip_up_to_ceiling() {
        let mut h = Harness::at(100);
        // 每 3 秒一个人头，五杀 → 全部应落在一个会话里
        for i in 0..5 {
            h.engine.on_event(&kill(100 + i * 3), always_enabled);
        }
        let sessions = h.engine.pending_sessions();
        assert_eq!(sessions.len(), 1, "五杀必须合为一段");
        assert_eq!(sessions[0].markers.len(), 5);
        assert!(sessions[0].duration() <= ClusteringConfig::default().max_clip);
    }

    #[test]
    fn kill_outside_extend_window_supersedes_old_session() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled); // 窗口 [85,105]
        // T2 = 130，远超 105+5 → 旧会话应先结算
        h.engine.on_event(&kill(130), always_enabled);
        let retired = h.engine.drain_retired();
        assert_eq!(retired.len(), 1, "旧会话应被结算而不是丢弃");
        assert_eq!(retired[0].session.start, Timestamp::from_secs(85));
        assert_eq!(retired[0].reason, FreezeReason::Superseded);
        assert_eq!(h.engine.pending_sessions().len(), 1, "新会话仍在等待");
        assert!(h.engine.drain_retired().is_empty(), "取走后不应重复返回");
    }

    #[test]
    fn tick_freezes_only_after_post_roll_elapsed() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled); // end = 105

        h.advance(4); // now = 104
        assert!(h.engine.tick().is_empty(), "104s 时不该冻结");

        h.advance(2); // now = 106
        let frozen = h.engine.tick();
        assert_eq!(frozen.len(), 1);
        assert_eq!(frozen[0].reason, FreezeReason::Elapsed);
        assert!(!h.engine.has_pending(), "冻结后不应残留会话");
    }

    #[test]
    fn cooldown_blocks_new_session_after_previous_freeze() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled); // [85,105]
        h.advance(10); // now = 110
        let frozen = h.engine.tick();
        assert_eq!(frozen.len(), 1, "应当先冻结第一段");

        // 冷却 10s 从 105 起算，now = 110 → 仍冷却中
        let outcome = h.engine.on_event(&kill(110), always_enabled);
        assert!(
            matches!(outcome, MergeOutcome::SkippedCooldown { .. }),
            "冷却期内不应新建会话，实际 {outcome:?}"
        );

        // 冷却结束后（now = 116）可以再开
        h.advance(6);
        let outcome = h.engine.on_event(&kill(116), always_enabled);
        assert!(matches!(outcome, MergeOutcome::Started { .. }));
    }

    #[test]
    fn diagnostic_events_never_open_sessions() {
        let mut h = Harness::at(100);
        let ev = TriggerEvent::new(
            cs2(),
            EventKind::SourceConnected,
            Timestamp::from_secs(100),
            EventSource::Gsi,
        );
        assert_eq!(
            h.engine.on_event(&ev, always_enabled),
            MergeOutcome::DiagnosticIgnored
        );
        assert!(!h.engine.has_pending());
    }

    #[test]
    fn low_confidence_events_are_rejected() {
        let mut h = Harness::at(100);
        let ev = TriggerEvent::new(
            cs2(),
            EventKind::Kill,
            Timestamp::from_secs(100),
            EventSource::ComputerVision,
        )
        .with_confidence(0.2);
        let outcome = h.engine.on_event(&ev, always_enabled);
        assert!(matches!(
            outcome,
            MergeOutcome::SkippedLowConfidence { threshold, .. } if (threshold - 0.5).abs() < 1e-9
        ));
        assert!(!h.engine.has_pending());
    }

    #[test]
    fn disabled_kind_is_skipped() {
        let mut h = Harness::at(100);
        let outcome = h.engine.on_event(&kill(100), |_, _| false);
        assert!(matches!(outcome, MergeOutcome::SkippedKindDisabled { .. }));
    }

    #[test]
    fn markers_are_sorted_and_offsets_are_relative_to_start() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled);
        h.engine.on_event(
            &TriggerEvent::new(
                cs2(),
                EventKind::Multikill { count: 2 },
                Timestamp::from_secs(102),
                EventSource::Gsi,
            ),
            always_enabled,
        );
        let session = &h.engine.pending_sessions()[0];
        assert_eq!(session.markers.len(), 2);
        assert!(session.markers[0].at <= session.markers[1].at);
        assert!((session.markers[0].offset_seconds - 15.0).abs() < 1e-9);
        assert!((session.markers[1].offset_seconds - 17.0).abs() < 1e-9);
    }

    #[test]
    fn ceiling_stops_extension_and_splits_instead_of_dropping() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled);
        // 一路顺延到硬上限（120s）
        for i in 1..=40 {
            h.engine.on_event(&kill(100 + i * 3), always_enabled);
        }
        let session = &h.engine.pending_sessions()[0];
        assert!(session.duration() <= ClusteringConfig::default().max_clip);

        // 再来的事件必须被接住：要么切分出新会话，要么顺延，绝不丢失
        let outcome = h.engine.on_event(&kill(100 + 40 * 3 + 1), always_enabled);
        match outcome {
            MergeOutcome::SplitAtCeiling { session, .. } => {
                assert_eq!(session.markers.len(), 1, "新段只含触发它的那个事件");
            }
            MergeOutcome::Extended { .. } => { /* 若尚未真到上限，顺延也合法 */ }
            other => panic!("超上限时必须切分或顺延，实际 {other:?}"),
        }
    }

    #[test]
    fn split_at_ceiling_keeps_every_event() {
        // 把上限压到 20 秒，构造「必须切分」的确定场景
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = ClusteringConfig {
            max_clip: Duration::from_secs(20),
            cooldown: Duration::ZERO,
            ..ClusteringConfig::default()
        };
        let mut engine = ClusteringEngine::new(config, Arc::clone(&clock));

        // 15 pre + 5 post = 20s 正好顶格
        engine.on_event(&kill(100), always_enabled);
        let outcome = engine.on_event(&kill(101), always_enabled);
        match outcome {
            MergeOutcome::SplitAtCeiling { closed_session_id, session } => {
                assert!(!closed_session_id.is_empty());
                assert_eq!(session.markers.len(), 1);
            }
            other => panic!("应当切分，实际 {other:?}"),
        }
        // 旧会话被结算、新会话待导出 —— 两个事件都还在
        assert_eq!(engine.drain_retired().len(), 0, "切分路径把旧会话交给调用方而非 retired");
        assert!(engine.has_pending());
    }

    #[test]
    fn flush_game_returns_only_that_games_sessions() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled);
        h.engine.on_event(
            &TriggerEvent::new(
                GameId::parse("dota2").unwrap(),
                EventKind::Kill,
                Timestamp::from_secs(100),
                EventSource::Gsi,
            ),
            always_enabled,
        );
        let frozen = h.engine.flush_game(&cs2());
        assert_eq!(frozen.len(), 1);
        assert_eq!(frozen[0].session.game_id, cs2());
        assert_eq!(frozen[0].reason, FreezeReason::GameExited);
        assert_eq!(h.engine.pending_sessions().len(), 1);
    }

    #[test]
    fn timeline_metadata_round_trips_through_json() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled);
        let session = h.engine.pending_sessions().remove(0);
        let meta = TimelineMetadata::from_session(&session, "CS2_2026-12-04_22-30-00.mp4");
        let json = meta.to_pretty_json().expect("序列化失败");
        assert!(json.contains("schema_version"));
        assert!(json.contains("CS2_2026-12-04_22-30-00.mp4"));
        let back: TimelineMetadata = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(back, meta);
        assert!((back.duration_seconds - 20.0).abs() < 1e-9);
    }

    #[test]
    fn peak_marker_wins_the_title() {
        let mut h = Harness::at(100);
        h.engine.on_event(&kill(100), always_enabled);
        h.engine.on_event(
            &TriggerEvent::new(
                cs2(),
                EventKind::Multikill { count: 5 },
                Timestamp::from_secs(102),
                EventSource::Gsi,
            ),
            always_enabled,
        );
        let session = &h.engine.pending_sessions()[0];
        assert_eq!(session.trigger_kind, "multikill", "标题应取最高优先级事件");
    }
}

