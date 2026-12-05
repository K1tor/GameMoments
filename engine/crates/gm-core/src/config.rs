//! 配置模型：环形缓冲、事件合并、以及引擎总配置。
//!
//! 所有时长字段统一用 [`std::time::Duration`]，并且提供 [`EngineConfig::validate`]
//! 做范围钳制——用户可以在设置界面里乱填，但进入引擎的一定是合法值。

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::game::GameId;

/// 环形缓冲配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RingBufferConfig {
    /// 缓存时间窗口（提示词要求支持 30~120 秒）。
    pub window: Duration,
    /// 每秒写入的分段数对应的 GoP 长度（秒），用于环形淘汰时的关键帧对齐。
    pub gop_seconds: u32,
    /// 目标码率（bit/s），默认 1080p60 ≈ 20 Mbps。
    pub target_bitrate: u64,
    /// 磁盘保护上限（字节）；内存模式下忽略。
    pub disk_budget_bytes: u64,
    /// 真实内存估算所用的字节系数（bps → bytes 的换算已含在内）。
    pub fps: u32,
}

impl RingBufferConfig {
    /// 估算固定窗口下的驻留字节数。
    ///
    /// 提示词给出的参考：1080p60 / 20 Mbps / 30 秒 ≈ 75 MB。
    /// `20 Mbps × 30 s ÷ 8 = 75 000 000 B ≈ 71.5 MiB`，再加上容器与帧头开销即约 75 MB。
    #[must_use]
    pub fn estimated_bytes(&self) -> u64 {
        let bits = self.target_bitrate.saturating_mul(self.window.as_secs());
        bits / 8
    }

    /// 是否为提示词允许的窗口范围（30~120 秒）。
    #[must_use]
    pub fn window_in_range(&self) -> bool {
        (30..=120).contains(&self.window.as_secs())
    }

    fn clamp(&mut self) {
        let secs = self.window.as_secs().clamp(30, 120);
        self.window = Duration::from_secs(secs);
        self.gop_seconds = self.gop_seconds.clamp(1, 10);
        self.fps = self.fps.clamp(30, 240);
        self.target_bitrate = self.target_bitrate.clamp(2_000_000, 100_000_000);
    }
}

impl Default for RingBufferConfig {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(30),
            gop_seconds: 2,
            target_bitrate: 20_000_000,
            disk_budget_bytes: 20 * 1024 * 1024 * 1024,
            fps: 60,
        }
    }
}

/// 事件合并（Debounce & Extend）配置。
///
/// 默认行为对应提示词里的规格：
/// * 首次事件 → 截取 `[T - pre, T + post]`；
/// * 若在 `post` 之内又来同组事件 → 结束时间顺延到「新事件 + post」；
/// * `max_clip` 是硬上限，防止一整局被合成一个巨型文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClusteringConfig {
    /// 事件前保留时长，默认 15 秒。
    pub pre_roll: Duration,
    /// 事件后继续录制时长，默认 5 秒。
    pub post_roll: Duration,
    /// 顺延判定的滑窗：新事件与「当前待导出会话结束时刻」的距离不超过该值则合并。
    pub extend_window: Duration,
    /// 单段视频的硬上限。
    pub max_clip: Duration,
    /// 冷却时间：同一分组两次自动保存之间的最小间隔。
    pub cooldown: Duration,
    /// 置信度下限。
    pub min_confidence: f64,
}

impl Default for ClusteringConfig {
    fn default() -> Self {
        Self {
            pre_roll: Duration::from_secs(15),
            post_roll: Duration::from_secs(5),
            extend_window: Duration::from_secs(5),
            max_clip: Duration::from_secs(120),
            cooldown: Duration::from_secs(10),
            min_confidence: 0.5,
        }
    }
}

impl ClusteringConfig {
    fn clamp(&mut self) {
        self.pre_roll = self.pre_roll.clamp(Duration::from_secs(1), Duration::from_secs(120));
        self.post_roll = self.post_roll.clamp(Duration::ZERO, Duration::from_secs(60));
        self.extend_window = self.extend_window.clamp(Duration::ZERO, Duration::from_secs(60));
        self.max_clip = self.max_clip.clamp(self.pre_roll + self.post_roll, Duration::from_secs(600));
        self.min_confidence = if self.min_confidence.is_finite() {
            self.min_confidence.clamp(0.0, 1.0)
        } else {
            0.5
        };
    }
}

/// 引擎总配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineConfig {
    /// 环形缓冲。
    pub ring: RingBufferConfig,
    /// 事件合并。
    pub clustering: ClusteringConfig,
    /// 每个游戏的事件开关（缺省视为启用）。
    pub disabled_kinds: BTreeMap<GameId, Vec<String>>,
    /// 是否在事件到达时自动保存；`false` 表示只加书签。
    pub auto_save: bool,
    /// 片段输出目录（原始字符串，交由上层解释）。
    pub output_dir: String,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            ring: RingBufferConfig::default(),
            clustering: ClusteringConfig::default(),
            disabled_kinds: BTreeMap::new(),
            auto_save: true,
            output_dir: "clips".to_owned(),
        }
    }
}

impl EngineConfig {
    /// 校验并钳制所有可能越界的字段；返回是否发生了修正。
    pub fn validate(&mut self) -> bool {
        let before = self.clone();
        self.ring.clamp();
        self.clustering.clamp();
        *self != before
    }

    /// 某个事件类型对该游戏是否启用。
    #[must_use]
    pub fn kind_enabled(&self, game: &GameId, kind_id: &str) -> bool {
        match self.disabled_kinds.get(game) {
            Some(disabled) => !disabled.iter().any(|k| k == kind_id),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ring_matches_prompted_75mb_estimate() {
        let ring = RingBufferConfig::default();
        // 20 Mbps × 30 s ÷ 8 = 75 000 000 B
        assert_eq!(ring.estimated_bytes(), 75_000_000);
        assert!(ring.window_in_range());
    }

    #[test]
    fn validate_clamps_out_of_range_window() {
        let mut cfg = EngineConfig::default();
        cfg.ring.window = Duration::from_secs(5);
        cfg.clustering.pre_roll = Duration::from_secs(0);
        assert!(cfg.validate());
        assert_eq!(cfg.ring.window, Duration::from_secs(30));
        assert_eq!(cfg.clustering.pre_roll, Duration::from_secs(1));
    }

    #[test]
    fn validate_is_idempotent_on_valid_config() {
        let mut cfg = EngineConfig::default();
        assert!(!cfg.validate(), "默认配置本身应已合法");
        assert!(!cfg.validate());
    }

    #[test]
    fn max_clip_never_smaller_than_pre_plus_post() {
        let mut cfg = EngineConfig::default();
        cfg.clustering.pre_roll = Duration::from_secs(100);
        cfg.clustering.post_roll = Duration::from_secs(30);
        cfg.clustering.max_clip = Duration::from_secs(10);
        cfg.validate();
        assert!(cfg.clustering.max_clip >= cfg.clustering.pre_roll + cfg.clustering.post_roll);
    }

    #[test]
    fn disabled_kinds_scopes_per_game() {
        let mut cfg = EngineConfig::default();
        let cs2 = GameId::parse("cs2").unwrap();
        cfg.disabled_kinds.insert(cs2.clone(), vec!["assist".to_owned()]);
        assert!(!cfg.kind_enabled(&cs2, "assist"));
        assert!(cfg.kind_enabled(&cs2, "kill"));
        assert!(cfg.kind_enabled(&GameId::parse("dota2").unwrap(), "assist"));
    }
}
