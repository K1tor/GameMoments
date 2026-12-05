//! `GameTriggerProvider` —— 所有游戏感知实现的统一契约。
//!
//! 新增一款游戏只需实现这个 trait，录制引擎完全不用改。
//! 设计上刻意保持「窄接口」：生产者只负责把外部信号翻译成 [`TriggerEvent`]，
//! 不接触录制、不接触文件、不接触线程调度。

use gm_core::{EngineResult, GameMeta, TriggerBasis, TriggerEvent};
use serde::{Deserialize, Serialize};

/// Provider 运行状态，供界面展示「事件源为什么没反应」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderStatus {
    /// 尚未启动。
    Idle,
    /// 已启动，等待游戏数据。
    Waiting,
    /// 已收到数据，工作正常。
    Streaming {
        /// 已处理的载荷数量。
        payloads: u64,
    },
    /// 出错但仍在重试。
    Degraded {
        /// 出错原因。
        message: String,
        /// 已连续失败次数。
        failures: u32,
    },
    /// 已停止。
    Stopped,
}

impl ProviderStatus {
    /// 界面用的一行说明。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "未启动".into(),
            Self::Waiting => "等待游戏数据".into(),
            Self::Streaming { payloads } => format!("运行中（已处理 {payloads} 条）"),
            Self::Degraded { message, failures } => format!("异常（{failures} 次）：{message}"),
            Self::Stopped => "已停止".into(),
        }
    }

    /// 是否处于可用状态。
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        matches!(self, Self::Waiting | Self::Streaming { .. })
    }
}

/// 游戏感知层接口。
///
/// 实现者必须满足：
/// * **不注入**：不向游戏进程写任何代码或数据；
/// * **不读内存**：不使用 `ReadProcessMemory` 一类手段；
/// * **可停止**：`stop` 必须幂等，重复调用不报错；
/// * **不阻塞**：`poll_events` 不得长时间阻塞调用线程。
pub trait GameTriggerProvider: Send + Sync {
    /// 该 provider 负责的游戏。
    fn game(&self) -> &GameMeta;

    /// 该 provider 的数据来源类型。
    fn basis(&self) -> TriggerBasis;

    /// 启动数据源（开启监听、注册回调等）。必须幂等。
    fn start(&mut self) -> EngineResult<()>;

    /// 停止数据源并释放所有资源。必须幂等。
    fn stop(&mut self);

    /// 取出自上次调用以来累积的事件。
    ///
    /// 调用方按自己的节奏（例如每 50 ms）拉取，因此实现内部需要自带队列；
    /// 返回空切片的开销应当尽可能低（不分配）。
    fn poll_events(&mut self, out: &mut Vec<TriggerEvent>);

    /// 当前状态。
    fn status(&self) -> ProviderStatus;

    /// 目标游戏进程退出时的回调：清空累积状态，避免下一局沿用旧数据。
    ///
    /// 默认实现不做事；有「上一帧状态」的实现必须覆盖。
    fn on_game_exited(&mut self) {}

    /// 目标游戏进程启动时的回调。
    fn on_game_started(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_labels_are_human_readable() {
        assert_eq!(ProviderStatus::Idle.label(), "未启动");
        assert!(ProviderStatus::Streaming { payloads: 7 }.label().contains('7'));
        assert!(!ProviderStatus::Degraded {
            message: "端口占用".into(),
            failures: 3
        }
        .is_healthy());
        assert!(ProviderStatus::Waiting.is_healthy());
    }
}
