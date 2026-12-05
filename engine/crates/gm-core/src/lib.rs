//! `gm-core` —— GameMoments 引擎的公共契约层。
//!
//! 这一层只放「所有模块都同意的事实」：游戏标识、事件枚举、时间戳、配置、
//! 以及横跨采集/触发/合并三条链路的统一错误类型。
//!
//! 设计约束（来自项目提示词）：
//! * 录制引擎完全不感知游戏语义 —— 因此「游戏是什么」被压缩成一个不透明 `GameId`；
//! * 触发与录制通过 `TriggerEvent` 单向解耦 —— 该结构是唯一的跨模块事件载体；
//! * 不做任何注入、读内存、Hook 图形 API 的行为，故本层没有任何进程句柄字段。

#![deny(missing_docs)]
#![forbid(unsafe_op_in_unsafe_fn)]

pub mod clock;
pub mod config;
pub mod error;
pub mod event;
pub mod game;

pub use clock::{Clock, ManualClock, SystemClock, Timestamp};
pub use config::{ClusteringConfig, EngineConfig, RingBufferConfig};
pub use error::{EngineError, EngineResult};
pub use event::{EventKind, EventSource, TriggerEvent};
pub use game::{GameId, GameMeta, TriggerBasis};

/// 引擎各 crate 统一的版本字符串，写入片段元数据便于回溯。
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
