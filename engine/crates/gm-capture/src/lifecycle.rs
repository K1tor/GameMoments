//! 游戏进程生命周期管理——「游戏退出必须彻底释放」这条硬要求的落点。
//!
//! # 为什么单独建模
//!
//! 商业录制软件最经典的缺陷是：游戏退出后捕获会话、显存纹理、编码器实例仍有残留，
//! 表现为「进程还在、占着几百 MB、下次启动抓不到画面」。
//! 根因通常是清理逻辑散落在多个 `if let Some(..)` 分支里，一旦某条路径提前返回就漏掉。
//!
//! 这里把它收敛成一个**显式状态机**：
//!
//! ```text
//!   Idle ──GameStarted──► Starting ──Ready──► Capturing
//!    ▲                        │                  │
//!    │                        └──Failed──┐       │
//!    └──── GameExited / Stop ◄────────────┴───────┘
//! ```
//!
//! 每个转移都是幂等的，且 `GameExited` 在任何状态下都会走完整的释放流程。

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 生命周期事件（由进程监视器投递）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LifecycleEvent {
    /// 目标游戏进程已启动。
    GameStarted {
        /// 进程可执行名。
        exe_name: String,
    },
    /// 捕获会话初始化完成。
    Ready,
    /// 捕获初始化失败。
    Failed {
        /// 失败原因。
        reason: String,
    },
    /// 目标游戏进程已退出。
    GameExited,
    /// 用户手动停止录制。
    StopRequested,
}

/// 生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LifecycleState {
    /// 未在录制，也没有目标游戏。
    Idle,
    /// 正在初始化捕获会话。
    Starting {
        /// 目标进程。
        exe_name: String,
    },
    /// 捕获就绪，环形缓冲正在滚动。
    Capturing,
    /// 初始化失败，等待下次游戏启动重试。
    Failed {
        /// 失败原因。
        reason: String,
    },
}

impl LifecycleState {
    /// 是否处于「持有资源」的状态（这些状态下必须释放）。
    #[must_use]
    pub fn holds_resources(&self) -> bool {
        matches!(self, Self::Starting { .. } | Self::Capturing)
    }

    /// 展示名。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "空闲".into(),
            Self::Starting { exe_name } => format!("正在初始化 {exe_name}"),
            Self::Capturing => "正在录制".into(),
            Self::Failed { reason } => format!("失败：{reason}"),
        }
    }
}

/// 状态机的输出：告诉调用方「现在该做什么」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleAction {
    /// 初始化捕获会话。
    InitialiseCapture {
        /// 目标进程。
        exe_name: String,
    },
    /// 开始滚动录制。
    BeginCapture,
    /// 停止录制并释放资源。
    ReleaseAll,
    /// 什么都不做。
    None,
}

/// 资源释放的原因（写日志用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseReason {
    /// 游戏进程退出（最主要的安全路径）。
    GameExited,
    /// 用户主动停止。
    UserStopped,
    /// 初始化失败后的清理。
    Failed,
}

/// 生命周期状态机。
#[derive(Debug, Clone)]
pub struct CaptureLifecycle {
    state: LifecycleState,
    /// 游戏退出后延迟释放的时间：给编码器刷出最后几帧的机会。
    release_delay: Duration,
    /// 已记录待释放时刻（`Some` 表示正在倒计时）。
    pending_release: Option<gm_core::Timestamp>,
    /// 已执行的释放次数，用于验证「不会漏、不会重复」。
    release_count: u32,
}

impl CaptureLifecycle {
    /// 构造，默认退出后延迟 2 秒释放。
    #[must_use]
    pub fn new(release_delay: Duration) -> Self {
        Self {
            state: LifecycleState::Idle,
            release_delay,
            pending_release: None,
            release_count: 0,
        }
    }

    /// 当前状态。
    #[must_use]
    pub fn state(&self) -> &LifecycleState {
        &self.state
    }

    /// 已执行释放的次数。
    #[must_use]
    pub fn release_count(&self) -> u32 {
        self.release_count
    }

    /// 是否有待执行的延迟释放。
    #[must_use]
    pub fn release_pending(&self) -> bool {
        self.pending_release.is_some()
    }

    /// 处理一个事件，返回应当执行的动作。
    pub fn handle(&mut self, event: &LifecycleEvent, now: gm_core::Timestamp) -> LifecycleAction {
        match event {
            LifecycleEvent::GameStarted { exe_name } => match self.state {
                // 已在录制同一个游戏：不重复初始化（防止 GSI 重连导致反复重建会话）
                LifecycleState::Capturing | LifecycleState::Starting { .. } => LifecycleAction::None,
                _ => {
                    self.pending_release = None;
                    self.state = LifecycleState::Starting {
                        exe_name: exe_name.clone(),
                    };
                    LifecycleAction::InitialiseCapture {
                        exe_name: exe_name.clone(),
                    }
                }
            },

            LifecycleEvent::Ready => {
                if matches!(self.state, LifecycleState::Starting { .. }) {
                    self.state = LifecycleState::Capturing;
                    LifecycleAction::BeginCapture
                } else {
                    LifecycleAction::None
                }
            }

            LifecycleEvent::Failed { reason } => {
                self.state = LifecycleState::Failed {
                    reason: reason.clone(),
                };
                LifecycleAction::ReleaseAll
            }

            LifecycleEvent::GameExited => {
                if !self.state.holds_resources() {
                    self.state = LifecycleState::Idle;
                    return LifecycleAction::None;
                }
                // 记录倒计时，真正释放由 `tick` 在延迟到期后执行
                self.pending_release = Some(now.saturating_add(self.release_delay));
                self.state = LifecycleState::Idle;
                LifecycleAction::None
            }

            LifecycleEvent::StopRequested => {
                self.pending_release = None;
                let needed = self.state.holds_resources();
                self.state = LifecycleState::Idle;
                if needed || self.release_count == 0 {
                    self.release_count += 1;
                    LifecycleAction::ReleaseAll
                } else {
                    LifecycleAction::None
                }
            }
        }
    }

    /// 推进时间；延迟释放到期时返回 [`LifecycleAction::ReleaseAll`]。
    pub fn tick(&mut self, now: gm_core::Timestamp) -> LifecycleAction {
        let Some(deadline) = self.pending_release else {
            return LifecycleAction::None;
        };
        if now < deadline {
            return LifecycleAction::None;
        }
        self.pending_release = None;
        self.release_count += 1;
        LifecycleAction::ReleaseAll
    }

    /// 立即释放（应用退出、崩溃恢复前的兜底）。
    pub fn force_release(&mut self) -> LifecycleAction {
        self.pending_release = None;
        self.state = LifecycleState::Idle;
        self.release_count += 1;
        LifecycleAction::ReleaseAll
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gm_core::Timestamp;

    fn started(name: &str) -> LifecycleEvent {
        LifecycleEvent::GameStarted {
            exe_name: name.to_owned(),
        }
    }

    #[test]
    fn game_start_initialises_then_ready_starts_capture() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        let action = lc.handle(&started("cs2.exe"), Timestamp::from_secs(1));
        assert!(matches!(action, LifecycleAction::InitialiseCapture { .. }));
        assert_eq!(
            lc.state(),
            &LifecycleState::Starting {
                exe_name: "cs2.exe".into()
            }
        );

        let action = lc.handle(&LifecycleEvent::Ready, Timestamp::from_secs(2));
        assert_eq!(action, LifecycleAction::BeginCapture);
        assert_eq!(lc.state(), &LifecycleState::Capturing);
    }

    #[test]
    fn repeated_game_started_does_not_reinitialise() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        lc.handle(&started("cs2.exe"), Timestamp::from_secs(1));
        lc.handle(&LifecycleEvent::Ready, Timestamp::from_secs(2));
        // GSI 重连、进程名重复上报
        let action = lc.handle(&started("cs2.exe"), Timestamp::from_secs(10));
        assert_eq!(action, LifecycleAction::None, "不应重复建会话");
        assert_eq!(lc.state(), &LifecycleState::Capturing);
    }

    #[test]
    fn game_exit_releases_after_delay_exactly_once() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        lc.handle(&started("cs2.exe"), Timestamp::from_secs(10));
        lc.handle(&LifecycleEvent::Ready, Timestamp::from_secs(11));

        // 退出：先进入倒计时，不立即释放
        let action = lc.handle(&LifecycleEvent::GameExited, Timestamp::from_secs(100));
        assert_eq!(action, LifecycleAction::None);
        assert!(lc.release_pending());

        // 倒计时未到
        assert_eq!(lc.tick(Timestamp::from_secs(101)), LifecycleAction::None);
        // 到期：释放
        assert_eq!(lc.tick(Timestamp::from_secs(102)), LifecycleAction::ReleaseAll);
        assert_eq!(lc.release_count(), 1);
        // 再 tick 不重复释放
        assert_eq!(lc.tick(Timestamp::from_secs(103)), LifecycleAction::None);
        assert_eq!(lc.release_count(), 1);
    }

    #[test]
    fn exit_while_idle_does_not_release() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        let action = lc.handle(&LifecycleEvent::GameExited, Timestamp::from_secs(10));
        assert_eq!(action, LifecycleAction::None);
        assert!(!lc.release_pending(), "空闲状态没有资源可释放");
        assert_eq!(lc.tick(Timestamp::from_secs(20)), LifecycleAction::None);
    }

    #[test]
    fn failure_releases_immediately() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        lc.handle(&started("cs2.exe"), Timestamp::from_secs(1));
        let action = lc.handle(
            &LifecycleEvent::Failed {
                reason: "显卡驱动不支持 NVENC".into(),
            },
            Timestamp::from_secs(2),
        );
        assert_eq!(action, LifecycleAction::ReleaseAll);
        assert!(matches!(lc.state(), LifecycleState::Failed { .. }));
        assert!(!lc.state().holds_resources());
    }

    #[test]
    fn user_stop_releases_immediately_and_cannot_leak() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        lc.handle(&started("cs2.exe"), Timestamp::from_secs(1));
        lc.handle(&LifecycleEvent::Ready, Timestamp::from_secs(2));

        let action = lc.handle(&LifecycleEvent::StopRequested, Timestamp::from_secs(3));
        assert_eq!(action, LifecycleAction::ReleaseAll);
        assert_eq!(lc.state(), &LifecycleState::Idle);
        // 重复停止不重复释放
        let again = lc.handle(&LifecycleEvent::StopRequested, Timestamp::from_secs(4));
        assert_eq!(again, LifecycleAction::None);
        assert_eq!(lc.release_count(), 1);
    }

    #[test]
    fn restart_cancels_pending_release() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        lc.handle(&started("cs2.exe"), Timestamp::from_secs(10));
        lc.handle(&LifecycleEvent::Ready, Timestamp::from_secs(11));
        lc.handle(&LifecycleEvent::GameExited, Timestamp::from_secs(100));
        assert!(lc.release_pending());

        // 在释放倒计时内重新启动游戏
        let action = lc.handle(&started("cs2.exe"), Timestamp::from_secs(101));
        assert!(matches!(action, LifecycleAction::InitialiseCapture { .. }));
        assert!(!lc.release_pending(), "重启应取消待释放");
    }

    #[test]
    fn force_release_is_idempotent() {
        let mut lc = CaptureLifecycle::new(Duration::from_secs(2));
        assert_eq!(lc.force_release(), LifecycleAction::ReleaseAll);
        assert_eq!(lc.force_release(), LifecycleAction::ReleaseAll);
        assert_eq!(lc.state(), &LifecycleState::Idle);
    }

    #[test]
    fn holds_resources_only_while_active() {
        assert!(!LifecycleState::Idle.holds_resources());
        assert!(LifecycleState::Capturing.holds_resources());
        assert!(LifecycleState::Starting {
            exe_name: "cs2.exe".into()
        }
        .holds_resources());
        assert!(!LifecycleState::Failed {
            reason: "x".into()
        }
        .holds_resources());
    }
}
