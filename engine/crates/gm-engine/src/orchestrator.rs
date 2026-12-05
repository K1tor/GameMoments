//! 编排器：把四条链路缝合成一个可运行的引擎。
//!
//! # 单线程所有权模型
//!
//! 合并状态机、环形缓冲、生命周期状态机都不是 `Sync` 的，也不需要是：
//! 它们全部由 [`Engine`] 独占，事件经 `EventBus` 送进来、导出结果经
//! [`EngineSnapshot`] 送出去。这样避免了到处加锁，也让「游戏退出时释放资源」
//! 变成一个确定的、可测试的代码路径，而不是竞态。

use std::path::PathBuf;
use std::time::Duration;

use gm_capture::{CaptureLifecycle, LifecycleAction, LifecycleEvent, LifecycleState, RingBuffer};
use gm_core::{Clock, EngineConfig, EngineResult, EventKind, GameId, TriggerEvent};
use gm_merge::{ClusteringEngine, FrozenSession, MergeOutcome, TimelineMetadata};
use gm_trigger::provider::ProviderStatus;
use serde::{Deserialize, Serialize};

use crate::exporter::{ClipExporter, ExportOutcome, ExportRequest};
use crate::naming::ClipNaming;
use crate::session::{CaptureSession, SessionConfig, SessionStatus};

/// 引擎运行状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EngineStatus {
    /// 未启动。
    Idle,
    /// 等待游戏或事件源数据。
    Waiting,
    /// 正在滚动录制。
    Recording,
    /// 已停止。
    Stopped,
}

impl EngineStatus {
    /// 展示名。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "空闲".into(),
            Self::Waiting => "等待游戏".into(),
            Self::Recording => "录制中".into(),
            Self::Stopped => "已停止".into(),
        }
    }
}

/// 引擎快照：给 UI 的一帧只读状态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineSnapshot {
    /// 运行状态。
    pub status: EngineStatus,
    /// 环形缓冲统计。
    pub ring: gm_capture::RingStats,
    /// 待导出会话数。
    pub pending_sessions: usize,
    /// 已导出片段数。
    pub exported_clips: usize,
    /// 最近一次导出结果（若有）。
    pub last_export: Option<ExportOutcome>,
    /// 最近一次错误。
    pub last_error: Option<String>,
    /// 生命周期状态文本。
    pub lifecycle: String,
    /// 事件源状态文本。
    pub provider: String,
    /// 采集会话状态（未挂接捕获后端时为 `None`）。
    pub capture: Option<SessionStatus>,
}

/// 事件处理的一轮结果，便于 UI 或日志展示「刚才发生了什么」。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PumpReport {
    /// 本轮收到的事件数。
    pub events: usize,
    /// 开启的新会话数。
    pub started: usize,
    /// 顺延的会话数。
    pub extended: usize,
    /// 因上限切分的会话数。
    pub split: usize,
    /// 被跳过的事件数。
    pub skipped: usize,
    /// 本轮冻结并导出的会话数。
    pub frozen: usize,
    /// 导出失败数。
    pub failed: usize,
    /// 本轮从采集会话吸收的分段数。
    pub segments_absorbed: usize,
}

/// 引擎主体。
///
/// 时钟用 `Arc` 共享：引擎与合并器看到的时间必须严格一致，
/// 否则「顺延窗是否命中」这类判定会在测试里变得不可复现。
pub struct Engine<C: Clock> {
    config: EngineConfig,
    ring: RingBuffer,
    merger: ClusteringEngine<std::sync::Arc<C>>,
    lifecycle: CaptureLifecycle,
    exporter: ClipExporter,
    clock: std::sync::Arc<C>,
    status: EngineStatus,
    provider_status: ProviderStatus,
    /// 采集会话（WGC 或 Mock）。`None` 表示尚未挂接捕获后端。
    session: Option<CaptureSession>,
    exported: usize,
    last_export: Option<ExportOutcome>,
    last_error: Option<String>,
}

impl<C: Clock> Engine<C> {
    /// 用配置与时钟构造（此时尚未启动捕获）。
    #[must_use]
    pub fn new(config: EngineConfig, clock: C) -> Self {
        let clock = std::sync::Arc::new(clock);
        let ring = RingBuffer::new(config.ring.clone());
        let merger = ClusteringEngine::new(config.clustering.clone(), std::sync::Arc::clone(&clock));
        Self {
            config,
            ring,
            merger,
            lifecycle: CaptureLifecycle::new(Duration::from_secs(2)),
            exporter: ClipExporter::new(),
            clock,
            status: EngineStatus::Idle,
            provider_status: ProviderStatus::Idle,
            session: None,
            exported: 0,
            last_export: None,
            last_error: None,
        }
    }

    /// 挂接采集会话（WGC 或 Mock）。
    ///
    /// 挂接后，每次 [`Self::tick`] 都会把会话产出的分段抽进环形缓冲，
    /// 形成「捕获 → 缓冲 → 事件触发 → 导出」的完整闭环。
    pub fn attach_session(&mut self, session: CaptureSession) {
        self.session = Some(session);
    }

    /// 采集会话状态（未挂接时为 `None`）。
    #[must_use]
    pub fn session_status(&self) -> Option<SessionStatus> {
        self.session.as_ref().map(CaptureSession::status)
    }

    /// 采集会话的可变引用（用于驱动泵帧）。
    pub fn session_mut(&mut self) -> Option<&mut CaptureSession> {
        self.session.as_mut()
    }

    /// 从采集会话抽取已完成的分段，放入环形缓冲。
    ///
    /// 返回本次吸收的分段数。环形缓冲会自行按时间窗口淘汰旧段。
    pub fn pump_capture(&mut self) -> usize {
        let Some(session) = self.session.as_mut() else {
            return 0;
        };

        let segments = session.drain_segments();
        let count = segments.len();
        for segment in segments {
            self.ring.push(segment);
        }
        count
    }

    /// 启动采集会话。
    ///
    /// **不覆盖**已挂接会话的配置——挂接时设定的 GoP/码率是调用方的意图，
    /// 在这里用另一份配置覆盖会造成「明明设了 1 秒 GoP，却按 2 秒切段」这类
    /// 难以排查的问题。需要改配置请用 [`Self::apply_capture_config`]。
    pub fn start_capture(&mut self) -> EngineResult<()> {
        let Some(session) = self.session.as_mut() else {
            return Err(gm_core::EngineError::Capture(
                "尚未挂接采集会话，请先调用 attach_session".to_owned(),
            ));
        };
        session.start().map_err(gm_core::EngineError::Capture)?;
        self.status = EngineStatus::Recording;
        Ok(())
    }

    /// 更新采集会话的配置（重启后生效于后续分段）。
    ///
    /// 运行中调用不会打断当前分段，只影响之后切出来的段。
    pub fn apply_capture_config(&mut self, config: SessionConfig) -> EngineResult<()> {
        let Some(session) = self.session.as_mut() else {
            return Err(gm_core::EngineError::Capture(
                "尚未挂接采集会话".to_owned(),
            ));
        };
        session.apply_config(config);
        Ok(())
    }

    /// 停止采集会话并释放资源。
    pub fn stop_capture(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.stop();
        }
        self.status = EngineStatus::Waiting;
    }

    /// 替换导出器（注入指定 ffmpeg 路径或测试桩）。
    pub fn set_exporter(&mut self, exporter: ClipExporter) {
        self.exporter = exporter;
    }

    /// 当前配置。
    #[must_use]
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// 更新配置：同步到环形缓冲与合并器。
    pub fn apply_config(&mut self, mut config: EngineConfig) {
        config.validate();
        self.ring.set_window(config.ring.window);
        self.merger.set_config(config.clustering.clone());
        self.config = config;
    }

    /// 供测试与外部推送直接使用的环形缓冲入口。
    pub fn ring_mut(&mut self) -> &mut RingBuffer {
        &mut self.ring
    }

    /// 供测试使用的合并器入口。
    pub fn merger_mut(&mut self) -> &mut ClusteringEngine<std::sync::Arc<C>> {
        &mut self.merger
    }

    /// 更新事件源状态（由 provider 轮询后回填）。
    pub fn set_provider_status(&mut self, status: ProviderStatus) {
        self.provider_status = status;
    }

    /// 开始滚动录制（游戏已启动）。
    pub fn on_game_started(&mut self, exe_name: &str) -> EngineResult<()> {
        let action = self.lifecycle.handle(
            &LifecycleEvent::GameStarted {
                exe_name: exe_name.to_owned(),
            },
            self.clock.now(),
        );
        match action {
            LifecycleAction::InitialiseCapture { .. } => {
                // 真实的 WGC 初始化在 capture 层；这里只驱动状态机
                self.status = EngineStatus::Waiting;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// 捕获会话就绪。
    pub fn on_capture_ready(&mut self) {
        let action = self.lifecycle.handle(&LifecycleEvent::Ready, self.clock.now());
        if action == LifecycleAction::BeginCapture {
            self.status = EngineStatus::Recording;
        }
    }

    /// 捕获初始化失败。
    pub fn on_capture_failed(&mut self, reason: &str) {
        let action = self.lifecycle.handle(
            &LifecycleEvent::Failed {
                reason: reason.to_owned(),
            },
            self.clock.now(),
        );
        if action == LifecycleAction::ReleaseAll {
            self.release_all_resources();
        }
        self.last_error = Some(reason.to_owned());
        self.status = EngineStatus::Waiting;
    }

    /// 游戏进程退出。
    ///
    /// 这里做三件事，缺一不可：
    /// 1. 冲刷该游戏所有待导出会话（否则退出瞬间的击杀会丢）；
    /// 2. 安排资源释放——**无论生命周期状态机当前处于哪一态**。
    ///    环形缓冲本身就是资源，不能因为状态机恰好在 `Idle` 就留下几百 MB；
    /// 3. 状态切回等待。
    pub fn on_game_exited(&mut self, game: &GameId) -> EngineResult<Vec<ExportOutcome>> {
        let frozen = self.merger.flush_game(game);
        let mut results = Vec::new();
        for session in &frozen {
            if let Some(outcome) = self.export_session(session) {
                results.push(outcome);
            }
        }

        let action = self
            .lifecycle
            .handle(&LifecycleEvent::GameExited, self.clock.now());

        // 状态机认为没有资源可释放，但缓冲里确实还有数据 → 兜底立即释放。
        // 这是「杜绝僵尸内存」的最后一道防线。
        if action == LifecycleAction::None
            && !self.lifecycle.release_pending()
            && !self.ring.is_empty()
        {
            self.release_all_resources();
        }

        self.status = EngineStatus::Waiting;
        Ok(results)
    }

    /// 推进时间：吸收采集分段、执行延迟释放、导出到期会话。
    pub fn tick(&mut self) -> EngineResult<PumpReport> {
        let now = self.clock.now();

        // ① 先把捕获产出的分段吸进环形缓冲
        let mut report = PumpReport {
            segments_absorbed: self.pump_capture(),
            ..PumpReport::default()
        };

        if self.lifecycle.tick(now) == LifecycleAction::ReleaseAll {
            self.release_all_resources();
        }

        for session in self.merger.tick() {
            report.frozen += 1;
            match self.export_session(&session) {
                Some(_) => {}
                None => report.failed += 1,
            }
        }

        for session in self.merger.drain_retired() {
            report.frozen += 1;
            match self.export_session(&session) {
                Some(_) => {}
                None => report.failed += 1,
            }
        }

        Ok(report)
    }

    /// 送入一个事件，驱动合并状态机。
    ///
    /// 如果该事件导致旧会话被顶替结算，会**立即**尝试导出，不等 `tick`——
    /// 这样即使游戏在结算前突然退出，那段素材也已经落盘。
    pub fn on_event(&mut self, event: &TriggerEvent) -> PumpReport {
        let mut report = PumpReport {
            events: 1,
            ..PumpReport::default()
        };

        // 类型开关来自配置；用闭包捕获，避免把配置 clone 进去
        let disabled = self.config.disabled_kinds.clone();
        let enabled = |game: &GameId, kind: &EventKind| -> bool {
            match disabled.get(game) {
                Some(list) => !list.iter().any(|k| k == kind.id()),
                None => true,
            }
        };

        match self.merger.on_event(event, enabled) {
            MergeOutcome::Started { .. } => report.started += 1,
            MergeOutcome::Extended { .. } => report.extended += 1,
            MergeOutcome::SplitAtCeiling { .. } => {
                report.split += 1;
                // 切分时旧会话已被结算，需要立刻导出
                for session in self.merger.drain_retired() {
                    report.frozen += 1;
                    if self.export_session(&session).is_none() {
                        report.failed += 1;
                    }
                }
            }
            MergeOutcome::SkippedCooldown { .. }
            | MergeOutcome::SkippedLowConfidence { .. }
            | MergeOutcome::SkippedKindDisabled { .. }
            | MergeOutcome::DiagnosticIgnored => report.skipped += 1,
        }

        report
    }

    /// 手动保存当前缓冲的一段（全局热键路径）。
    ///
    /// 用 `plan_save_clamped`：刚开录时按下热键也应尽量导出已有素材，
    /// 而不是因为「前置 15 秒还没攒够」直接失败。
    pub fn save_manual(&mut self, game: &GameId, display_name: &str) -> EngineResult<ExportRequest> {
        let now = self.clock.now();
        let start = now.saturating_sub(self.config.clustering.pre_roll);
        let plan = self.ring.plan_save_clamped(start, now)?;

        let naming = ClipNaming::for_game(game, display_name, self.config.output_dir.clone());
        let base = naming.unique_base_name(&naming.base_name(now, Some("手动")));
        let video_path = naming.video_path(&base);

        let session = gm_merge::PendingSession {
            id: format!("manual-{}", now.as_millis()),
            game_id: game.clone(),
            group: "manual".to_owned(),
            start: plan.actual_start,
            end: plan.actual_end,
            trigger_kind: "manual_bookmark".to_owned(),
            markers: Vec::new(),
        };
        let metadata = TimelineMetadata::from_session(&session, format!("{base}.mp4"));

        Ok(ExportRequest {
            segments: plan.segments,
            video_path,
            metadata,
        })
    }

    /// 执行一次导出请求；失败时记录错误并返回 `None`。
    pub fn export(&mut self, request: ExportRequest) -> Option<ExportOutcome> {
        match self.exporter.export(&request) {
            Ok(outcome) => {
                self.exported += 1;
                self.last_export = Some(outcome.clone());
                self.last_error = None;
                Some(outcome)
            }
            Err(err) => {
                self.last_error = Some(err);
                None
            }
        }
    }

    /// 当前行为快照。
    #[must_use]
    pub fn snapshot(&self) -> EngineSnapshot {
        EngineSnapshot {
            status: self.status.clone(),
            ring: self.ring.stats(),
            pending_sessions: self.merger.pending_sessions().len(),
            exported_clips: self.exported,
            last_export: self.last_export.clone(),
            last_error: self.last_error.clone(),
            lifecycle: self.lifecycle.state().label(),
            provider: self.provider_status.label(),
            capture: self.session_status(),
        }
    }

    /// 显式停止：释放全部资源，状态归 Stopped。
    pub fn stop(&mut self) {
        let action = self
            .lifecycle
            .handle(&LifecycleEvent::StopRequested, self.clock.now());
        if action == LifecycleAction::ReleaseAll {
            self.release_all_resources();
        }
        self.status = EngineStatus::Stopped;
    }

    /// 释放全部资源：清空环形缓冲、取消待导出会话。
    ///
    /// 这是「杜绝僵尸进程」的最后一环：调用后引擎不持有任何分段数据。
    fn release_all_resources(&mut self) {
        let freed = self.ring.clear();
        self.merger.reset();
        tracing::info!(freed_bytes = freed, "已释放录制资源");
    }

    /// 把冻结会话导出为文件。
    fn export_session(&mut self, frozen: &FrozenSession) -> Option<ExportOutcome> {
        let session = &frozen.session;

        let plan = match self.ring.plan_save_clamped(session.start, session.end) {
            Ok(plan) => plan,
            Err(err) => {
                // 完全无覆盖才是真失败（例如刚开录就触发、缓冲还是空的）
                tracing::warn!(
                    reason = ?frozen.reason,
                    error = %err,
                    "跳过导出：环形缓冲无可用数据"
                );
                self.last_error = Some(err.to_string());
                return None;
            }
        };

        let display = gm_core::game::find_builtin(&session.game_id)
            .map(|m| m.display_name)
            .unwrap_or_else(|| session.game_id.to_string());

        let naming = ClipNaming::for_game(
            &session.game_id,
            &display,
            self.config.output_dir.clone(),
        );
        let event_label = session.peak_marker().map(|m| m.label.clone());
        let base = naming.unique_base_name(&naming.base_name(session.start, event_label.as_deref()));
        let video_path = naming.video_path(&base);

        let mut metadata = TimelineMetadata::from_session(session, format!("{base}.mp4"));
        // 用实际规划区间修正元数据（起点可能因关键帧对齐而后移）
        metadata.started_at = plan.actual_start;
        metadata.duration_seconds = plan.duration().as_secs_f64();

        let request = ExportRequest {
            segments: plan.segments,
            video_path,
            metadata,
        };

        self.export(request)
    }
}

/// 供 UI 使用的状态机状态查询。
#[must_use]
pub fn is_recording(state: &LifecycleState) -> bool {
    matches!(state, LifecycleState::Capturing)
}

/// 供 UI 使用的输出目录解析（相对路径按当前工作目录展开）。
#[must_use]
pub fn resolve_output_dir(config: &EngineConfig) -> PathBuf {
    PathBuf::from(&config.output_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gm_capture::segment::EncodedSegment;
    use gm_core::{ClusteringConfig, EventSource, ManualClock, Timestamp};
    use std::sync::Arc;

    fn cs2() -> GameId {
        GameId::parse("cs2").expect("cs2 合法")
    }

    fn kill_at(secs: u64) -> TriggerEvent {
        TriggerEvent::new(
            cs2(),
            EventKind::Kill,
            Timestamp::from_secs(secs),
            EventSource::Gsi,
        )
    }

    fn segment(index: u64, start_secs: u64) -> EncodedSegment {
        EncodedSegment {
            index,
            started_at: Timestamp::from_secs(start_secs),
            duration: Duration::from_secs(2),
            bytes: 1_000,
            starts_with_keyframe: true,
            keyframe_offsets: vec![0.0],
            path: Some(format!("seg_{index:05}.mp4")),
        }
    }

    /// 构造一个「缓冲里已有 0..120 秒数据」的引擎。
    fn engine_with_buffer(dir: PathBuf) -> (Engine<Arc<ManualClock>>, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = EngineConfig {
            output_dir: dir.display().to_string(),
            clustering: ClusteringConfig {
                cooldown: Duration::ZERO,
                ..ClusteringConfig::default()
            },
            ..EngineConfig::default()
        };

        let mut engine = Engine::new(config, Arc::clone(&clock));
        engine.ring_mut().clear();
        // 每 2 秒一段，覆盖 0..120 秒
        for i in 0..60 {
            engine.ring_mut().push(segment(i, i * 2));
        }
        (engine, clock)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gm-engine-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        dir
    }

    #[test]
    fn kill_event_opens_session_in_engine() {
        let dir = temp_dir("open");
        let (mut engine, _clock) = engine_with_buffer(dir.clone());

        let report = engine.on_event(&kill_at(100));
        assert_eq!(report.started, 1);
        assert_eq!(engine.snapshot().pending_sessions, 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn chained_kills_extend_single_session_through_orchestrator() {
        let dir = temp_dir("chain");
        let (mut engine, _clock) = engine_with_buffer(dir.clone());

        engine.on_event(&kill_at(100));
        let report = engine.on_event(&kill_at(103));
        assert_eq!(report.extended, 1, "第二次击杀应顺延而非新建");
        assert_eq!(engine.snapshot().pending_sessions, 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tick_exports_frozen_session_and_writes_metadata() {
        let dir = temp_dir("export");
        let (mut engine, clock) = engine_with_buffer(dir.clone());

        engine.on_event(&kill_at(100)); // 窗口 [85,105]
        clock.advance(Duration::from_secs(10)); // now = 110

        let report = engine.tick().expect("tick 应成功");
        assert_eq!(report.frozen, 1, "到期应冻结一段");

        // 没有 ffmpeg 时视频会失败，但元数据必须已经落盘
        let metas: Vec<_> = std::fs::read_dir(&dir)
            .expect("读目录")
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
            .collect();
        assert!(!metas.is_empty(), "应写出时间轴元数据");

        let text = std::fs::read_to_string(metas[0].path()).expect("读元数据");
        assert!(text.contains("kill"), "元数据应含打点，实际：{text}");
        assert!(text.contains("schema_version"));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn game_exit_flushes_pending_and_releases_resources() {
        let dir = temp_dir("exit");
        let (mut engine, clock) = engine_with_buffer(dir.clone());

        engine.on_event(&kill_at(100));
        assert_eq!(engine.snapshot().pending_sessions, 1);
        assert!(engine.snapshot().ring.bytes > 0);

        engine.on_game_exited(&cs2()).expect("退出处理成功");

        // 待导出会话必须被冲刷，否则退出瞬间的击杀会丢
        assert_eq!(engine.snapshot().pending_sessions, 0, "退出时应冲刷待导出会话");

        // 延迟释放：现在是 100s，退出后 2s 才释放
        clock.advance(Duration::from_secs(3));
        engine.tick().expect("tick 成功");
        assert_eq!(
            engine.snapshot().ring.bytes,
            0,
            "释放后环形缓冲必须清空（杜绝僵尸内存）"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stop_releases_everything_immediately() {
        let dir = temp_dir("stop");
        let (mut engine, _clock) = engine_with_buffer(dir.clone());
        engine.on_game_started("cs2.exe").expect("启动成功");
        engine.on_capture_ready();

        assert!(engine.snapshot().ring.bytes > 0);
        engine.stop();
        assert_eq!(engine.snapshot().ring.bytes, 0);
        assert_eq!(engine.snapshot().status, EngineStatus::Stopped);
        assert!(!is_recording(&LifecycleState::Idle));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn disabled_kind_is_skipped_by_engine_config() {
        let dir = temp_dir("disabled");
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let mut config = EngineConfig {
            output_dir: dir.display().to_string(),
            ..EngineConfig::default()
        };
        config.disabled_kinds.insert(cs2(), vec!["kill".to_owned()]);

        let mut engine = Engine::new(config, Arc::clone(&clock));
        let report = engine.on_event(&kill_at(100));
        assert_eq!(report.skipped, 1);
        assert_eq!(engine.snapshot().pending_sessions, 0);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manual_save_uses_ring_buffer_window() {
        let dir = temp_dir("manual");
        let (mut engine, _clock) = engine_with_buffer(dir.clone());

        let request = engine
            .save_manual(&cs2(), "反恐精英 2")
            .expect("手动保存应成功");
        assert!(!request.segments.is_empty());
        assert!(request.video_path.to_string_lossy().contains("手动"));
        // 起点不应早于缓冲最旧数据
        assert!(request.metadata.duration_seconds > 0.0);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manual_save_fails_clearly_when_buffer_empty() {
        let dir = temp_dir("manual-empty");
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = EngineConfig {
            output_dir: dir.display().to_string(),
            ..EngineConfig::default()
        };
        let mut engine = Engine::new(config, clock);

        let err = engine.save_manual(&cs2(), "CS2").unwrap_err();
        assert!(
            matches!(err, gm_core::EngineError::InsufficientCoverage { .. }),
            "空缓冲应给出明确的覆盖不足错误，实际 {err:?}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn snapshot_reports_real_state_not_placeholders() {
        let dir = temp_dir("snapshot");
        let (mut engine, _clock) = engine_with_buffer(dir.clone());

        engine.on_game_started("cs2.exe").expect("启动");
        engine.on_capture_ready();
        let snap = engine.snapshot();

        assert_eq!(snap.status, EngineStatus::Recording);
        assert!(snap.ring.segments > 0);
        assert!(snap.ring.bytes > 0);
        assert!(!snap.lifecycle.is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }

    // ── 捕获闭环：会话 → 环形缓冲 ──────────────────────────

    #[test]
    fn attached_session_feeds_segments_into_ring_buffer() {
        use gm_capture::capture::MockBackend;
        use crate::session::SessionConfig;

        let dir = temp_dir("session-feed");
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = EngineConfig {
            output_dir: dir.display().to_string(),
            ..EngineConfig::default()
        };
        let mut engine = Engine::new(config, clock);

        // 挂接假后端，并把 GoP 压到 1 秒以便测试快速产出分段
        let session = CaptureSession::new(
            SessionConfig {
                gop_seconds: 1,
                ..SessionConfig::default()
            },
            Box::new(MockBackend::new()),
        );
        engine.attach_session(session);
        assert!(engine.session_status().is_some());

        engine.start_capture().expect("启动采集");

        // 泵帧：每帧 1080p，GoP 1 秒 → 需要足够多帧才切段
        for _ in 0..80 {
            if let Some(session) = engine.session_mut() {
                let _ = session.pump_frame();
            }
            // 稍微等待，让 Instant 累计到 1 秒
            std::thread::sleep(Duration::from_millis(13));
        }

        let absorbed = engine.pump_capture();
        assert!(
            absorbed > 0 || engine.snapshot().ring.segments > 0,
            "采集会话产出的分段应进入环形缓冲"
        );

        engine.stop_capture();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn start_capture_without_session_errors_clearly() {
        let dir = temp_dir("no-session");
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = EngineConfig {
            output_dir: dir.display().to_string(),
            ..EngineConfig::default()
        };
        let mut engine = Engine::new(config, clock);

        let err = engine
            .start_capture()
            .expect_err("未挂接会话时应失败");
        let text = err.to_string();
        assert!(text.contains("attach_session"), "错误应指出怎么办：{text}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tick_absorbs_capture_segments_automatically() {
        use gm_capture::capture::MockBackend;
        use crate::session::SessionConfig;

        let dir = temp_dir("tick-absorb");
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = EngineConfig {
            output_dir: dir.display().to_string(),
            ..EngineConfig::default()
        };
        let mut engine = Engine::new(config, Arc::clone(&clock));

        let session = CaptureSession::new(
            SessionConfig {
                gop_seconds: 1,
                ..SessionConfig::default()
            },
            Box::new(MockBackend::new()),
        );
        engine.attach_session(session);
        engine.start_capture().expect("启动");

        // 推进时间 + 泵帧
        for _ in 0..70 {
            if let Some(session) = engine.session_mut() {
                let _ = session.pump_frame();
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        clock.advance(Duration::from_secs(1));

        let report = engine.tick().expect("tick 成功");
        // 吸收的分段 + 缓冲里已有的段，总数应 > 0
        assert!(
            report.segments_absorbed > 0 || engine.snapshot().ring.segments > 0,
            "tick 应自动吸收采集分段"
        );

        engine.stop_capture();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn snapshot_includes_capture_status_when_attached() {
        use gm_capture::capture::MockBackend;
        use crate::session::SessionConfig;

        let dir = temp_dir("snap-capture");
        let clock = Arc::new(ManualClock::new(Timestamp::from_secs(100)));
        let config = EngineConfig {
            output_dir: dir.display().to_string(),
            ..EngineConfig::default()
        };
        let mut engine = Engine::new(config, clock);

        assert!(engine.snapshot().capture.is_none(), "未挂接时为空");

        engine.attach_session(CaptureSession::new(
            SessionConfig::default(),
            Box::new(MockBackend::new()),
        ));
        let snap = engine.snapshot();
        let capture = snap.capture.expect("挂接后应有采集状态");
        assert!(!capture.backend.is_empty());
        assert!(!capture.encoder.is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }
}
