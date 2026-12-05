//! 统一错误类型。
//!
//! 引擎跨线程运行，错误必须可 `Send + Sync`，并携带足够上下文用于
//! 「界面上一句话解释发生了什么」。这里避免把底层错误直接暴露成字符串，
//! 而是保留 `source` 便于日志里追溯。

use std::time::Duration;

use thiserror::Error;

use crate::game::GameId;

/// 引擎结果别名。
pub type EngineResult<T> = Result<T, EngineError>;

/// 引擎错误。
#[derive(Debug, Error)]
pub enum EngineError {
    /// 配置非法（已尝试钳制仍不可用）。
    #[error("配置非法：{0}")]
    Config(String),

    /// 事件源相关错误。
    #[error("事件源错误（{game}）：{message}")]
    Trigger {
        /// 关联游戏。
        game: GameId,
        /// 人类可读说明。
        message: String,
    },

    /// GSI 服务端口被占用，且自动后移也失败。
    #[error("GSI 服务启动失败：端口 {start} 起连续 {attempts} 个都不可用")]
    GsiPortUnavailable {
        /// 起始端口。
        start: u16,
        /// 尝试次数。
        attempts: u8,
    },

    /// GSI 配置文件写入失败。
    #[error("写入 GSI 配置失败：{path}（{message}）")]
    GsiConfigWrite {
        /// 目标路径。
        path: String,
        /// 原因。
        message: String,
    },

    /// 未找到 Steam 或 CS2 安装目录。
    #[error("找不到游戏安装目录：{0}")]
    GameInstallMissing(String),

    /// 环形缓冲相关错误。
    #[error("环形缓冲错误：{0}")]
    RingBuffer(String),

    /// 请求的保存窗口超出了缓存覆盖范围。
    #[error("缓存未覆盖所需区间：需要 {needed:?}，实际可用 {available:?}")]
    InsufficientCoverage {
        /// 需要的时长。
        needed: Duration,
        /// 实际可用时长。
        available: Duration,
    },

    /// 捕获相关错误。
    #[error("画面捕获错误：{0}")]
    Capture(String),

    /// 编码相关错误。
    #[error("编码错误：{0}")]
    Encode(String),

    /// 媒体探测 / 调用外部工具失败。
    #[error("媒体处理错误：{0}")]
    Media(String),

    /// 文件系统错误。
    #[error("文件操作失败：{0}")]
    Io(#[from] std::io::Error),

    /// JSON 序列化/反序列化错误。
    #[error("JSON 处理失败：{0}")]
    Json(#[from] serde_json::Error),

    /// 后台任务被取消（正常关停路径，不算故障）。
    #[error("操作已取消")]
    Cancelled,

    /// 资源已释放后仍被使用。
    #[error("资源已释放：{0}")]
    Disposed(String),
}

impl EngineError {
    /// 构造一个携带游戏上下文的触发错误。
    pub fn trigger(game: &GameId, message: impl Into<String>) -> Self {
        Self::Trigger {
            game: game.clone(),
            message: message.into(),
        }
    }

    /// 是否为「可以忽略」的非故障错误（用于日志降噪）。
    #[must_use]
    pub fn is_benign(&self) -> bool {
        matches!(self, Self::Cancelled | Self::Disposed(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_error_carries_game_context() {
        let err = EngineError::trigger(&GameId::parse("cs2").unwrap(), "负载解析失败");
        let text = err.to_string();
        assert!(text.contains("cs2"));
        assert!(text.contains("负载解析失败"));
    }

    #[test]
    fn cancelled_is_benign() {
        assert!(EngineError::Cancelled.is_benign());
        assert!(!EngineError::Capture("x".into()).is_benign());
    }

    #[test]
    fn io_error_converts_via_from() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        let err: EngineError = io.into();
        assert!(matches!(err, EngineError::Io(_)));
    }
}
