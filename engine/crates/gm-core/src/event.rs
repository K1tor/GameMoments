//! 统一的触发事件模型。
//!
//! `TriggerEvent` 是**唯一**从「游戏感知引擎」流向「录制引擎」的载体。
//! 录制端不接受任何其他形态的输入，因此新增游戏只需要产出一致的事件流。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::clock::Timestamp;
use crate::game::{GameId, TriggerBasis};

/// 游戏事件的语义分类。
///
/// 携带数据的变体（如 [`EventKind::Multikill`]）保证同一份事件在日志、
/// 索引与界面里都不需要二次解释。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    /// 击杀。
    Kill,
    /// 爆头击杀（CS2 的 `round_killhs` 增量）。
    Headshot,
    /// 多杀，`count` 为这一串连杀的总人数（2=双杀，5=五杀）。
    Multikill {
        /// 连杀人数。
        count: u32,
    },
    /// 助攻。
    Assist,
    /// 阵亡。
    Death,
    /// 回合胜利。
    RoundWin,
    /// 回合失利。
    RoundLoss,
    /// 安放炸弹 / 安装目标道具。
    ObjectivePlanted,
    /// 拆除炸弹 / 拆除目标道具。
    ObjectiveDefused,
    /// 目标道具爆炸。
    ObjectiveExploded,
    /// 比赛结束。
    MatchEnd,
    /// 用户手动书签（热键）。
    ManualBookmark,
    /// 事件源首次连通，仅用于诊断，永远不触发保存。
    SourceConnected,
}

impl EventKind {
    /// 稳定的持久化标识（写入 `clips.json` 与设置，不随版本改）。
    #[must_use]
    pub fn id(&self) -> &'static str {
        match self {
            Self::Kill => "kill",
            Self::Headshot => "headshot",
            Self::Multikill { .. } => "multikill",
            Self::Assist => "assist",
            Self::Death => "death",
            Self::RoundWin => "round_win",
            Self::RoundLoss => "round_loss",
            Self::ObjectivePlanted => "objective_planted",
            Self::ObjectiveDefused => "objective_defused",
            Self::ObjectiveExploded => "objective_exploded",
            Self::MatchEnd => "match_end",
            Self::ManualBookmark => "manual_bookmark",
            Self::SourceConnected => "source_connected",
        }
    }

    /// 中文展示名。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Kill => "击杀".into(),
            Self::Headshot => "爆头击杀".into(),
            Self::Multikill { count } => format!("{}杀", count),
            Self::Assist => "助攻".into(),
            Self::Death => "阵亡".into(),
            Self::RoundWin => "回合胜利".into(),
            Self::RoundLoss => "回合失利".into(),
            Self::ObjectivePlanted => "安放目标".into(),
            Self::ObjectiveDefused => "拆除目标".into(),
            Self::ObjectiveExploded => "目标引爆".into(),
            Self::MatchEnd => "比赛结束".into(),
            Self::ManualBookmark => "手动书签".into(),
            Self::SourceConnected => "事件源已连接".into(),
        }
    }

    /// 合并分组：同组事件在合并窗口内只产出一段视频。
    ///
    /// 连杀必须同组，否则「五杀」会被拆成 5 个碎片；而回合结算与击杀分属两组，
    /// 避免残局击杀被回合结束事件吞掉。
    #[must_use]
    pub fn merge_group(&self) -> &'static str {
        match self {
            Self::Kill | Self::Headshot | Self::Multikill { .. } | Self::Assist => "kill_chain",
            Self::RoundWin
            | Self::RoundLoss
            | Self::ObjectivePlanted
            | Self::ObjectiveDefused
            | Self::ObjectiveExploded => "objective",
            Self::Death => "death",
            Self::MatchEnd => "match",
            Self::ManualBookmark => "manual",
            Self::SourceConnected => "diagnostic",
        }
    }

    /// 优先级：同一时刻有多个事件争夺一段视频时，高者胜出。
    #[must_use]
    pub const fn priority(&self) -> u8 {
        match self {
            Self::MatchEnd => 100,
            Self::ObjectiveExploded => 90,
            Self::Multikill { .. } => 85,
            Self::ObjectiveDefused => 80,
            Self::RoundWin | Self::ObjectivePlanted => 70,
            Self::Headshot => 60,
            Self::Kill => 50,
            Self::ManualBookmark => 45,
            Self::RoundLoss => 40,
            Self::Assist => 35,
            Self::Death => 30,
            Self::SourceConnected => 0,
        }
    }

    /// 是否属于「连杀链」，即应当被合并而非拆分的密集事件。
    #[must_use]
    pub const fn is_kill_chain(&self) -> bool {
        matches!(self, Self::Kill | Self::Headshot | Self::Multikill { .. })
    }

    /// 是否纯诊断事件（永不触发保存）。
    #[must_use]
    pub const fn is_diagnostic(&self) -> bool {
        matches!(self, Self::SourceConnected)
    }
}

/// 事件来源，用于界面展示与置信度判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// 游戏状态集成推送。
    Gsi,
    /// 官方数据接口。
    OfficialApi,
    /// 官方日志/回放。
    LogFile,
    /// 画面识别。
    ComputerVision,
    /// 音频识别。
    Audio,
    /// 用户手动。
    Manual,
}

impl EventSource {
    /// 对应的触发基准分类。
    #[must_use]
    pub const fn basis(self) -> TriggerBasis {
        match self {
            Self::Gsi => TriggerBasis::Gsi,
            Self::OfficialApi => TriggerBasis::OfficialApi,
            Self::LogFile => TriggerBasis::LogFile,
            Self::ComputerVision => TriggerBasis::ComputerVision,
            Self::Audio => TriggerBasis::Audio,
            Self::Manual => TriggerBasis::Manual,
        }
    }

    /// 默认置信度：官方数据 1.0，识别类默认较低。
    #[must_use]
    pub const fn default_confidence(self) -> f64 {
        match self {
            Self::Gsi | Self::OfficialApi | Self::LogFile => 1.0,
            Self::Manual => 1.0,
            Self::ComputerVision => 0.75,
            Self::Audio => 0.6,
        }
    }

    /// 展示名。
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.basis().label()
    }
}

/// 键值对元数据（字符串键、JSON 值），保持确定性顺序便于日志比对。
pub type EventMetadata = BTreeMap<String, serde_json::Value>;

/// 一条触发事件。
///
/// 这是跨模块契约，字段只增不改：新增信息一律进 [`TriggerEvent::metadata`]。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerEvent {
    /// 游戏标识。
    pub game_id: GameId,
    /// 事件语义。
    pub event_type: EventKind,
    /// 事件发生时刻（UTC，纳秒精度）。
    pub timestamp: Timestamp,
    /// 数据来源。
    pub source: EventSource,
    /// 置信度，`0.0..=1.0`；官方数据恒为 1.0。
    pub confidence: f64,
    /// 附加信息（击杀数、武器、玩家 id 等），不参与判定逻辑，仅供展示与调试。
    pub metadata: EventMetadata,
}

impl TriggerEvent {
    /// 以来源默认置信度构造。
    #[must_use]
    pub fn new(game_id: GameId, event_type: EventKind, timestamp: Timestamp, source: EventSource) -> Self {
        Self {
            game_id,
            event_type,
            timestamp,
            source,
            confidence: source.default_confidence(),
            metadata: EventMetadata::new(),
        }
    }

    /// 覆盖置信度（会被裁剪到 `0.0..=1.0`）。
    #[must_use]
    pub fn with_confidence(mut self, confidence: f64) -> Self {
        self.confidence = if confidence.is_finite() {
            confidence.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self
    }

    /// 追加一条元数据。
    #[must_use]
    pub fn with_meta(mut self, key: impl Into<String>, value: impl Into<serde_json::Value>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    /// 合并分组键（游戏 + 分组），用于连杀合并与冷却。
    #[must_use]
    pub fn merge_key(&self) -> String {
        format!("{}|{}", self.game_id, self.event_type.merge_group())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cs2() -> GameId {
        GameId::parse("cs2").expect("cs2 合法")
    }

    #[test]
    fn kill_chain_events_share_merge_group() {
        assert_eq!(
            EventKind::Kill.merge_group(),
            EventKind::Multikill { count: 5 }.merge_group()
        );
        assert_eq!(
            EventKind::Headshot.merge_group(),
            EventKind::Kill.merge_group()
        );
    }

    #[test]
    fn objective_events_do_not_merge_into_kill_chain() {
        assert_ne!(
            EventKind::ObjectiveExploded.merge_group(),
            EventKind::Kill.merge_group()
        );
    }

    #[test]
    fn confidence_is_clamped_and_non_finite_becomes_zero() {
        let ev = TriggerEvent::new(
            cs2(),
            EventKind::Kill,
            Timestamp::from_secs(1),
            EventSource::Gsi,
        )
        .with_confidence(1.7);
        assert!((ev.confidence - 1.0).abs() < f64::EPSILON);

        let bad = TriggerEvent::new(
            cs2(),
            EventKind::Kill,
            Timestamp::from_secs(1),
            EventSource::ComputerVision,
        )
        .with_confidence(f64::NAN);
        assert!(bad.confidence.abs() < f64::EPSILON);
    }

    #[test]
    fn merge_key_scopes_by_game() {
        let a = TriggerEvent::new(
            cs2(),
            EventKind::Kill,
            Timestamp::from_secs(1),
            EventSource::Gsi,
        );
        let b = TriggerEvent::new(
            GameId::parse("dota2").unwrap(),
            EventKind::Kill,
            Timestamp::from_secs(1),
            EventSource::Gsi,
        );
        assert_ne!(a.merge_key(), b.merge_key());
    }

    #[test]
    fn multikill_label_carries_count() {
        assert_eq!(EventKind::Multikill { count: 5 }.label(), "5杀");
        assert!(EventKind::SourceConnected.is_diagnostic());
        assert!(!EventKind::Kill.is_diagnostic());
    }
}
