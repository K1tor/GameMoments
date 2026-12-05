//! `gm-trigger` —— 游戏感知层。
//!
//! # 分层
//!
//! ```text
//! ┌───────────────────────────┐
//! │  Cs2GsiProvider            │  具体游戏：解析 GSI 载荷 → 事件
//! ├───────────────────────────┤
//! │  GameTriggerProvider trait │  统一契约：谁都能接，但只产出 TriggerEvent
//! ├───────────────────────────┤
//! │  EventBus                  │  线程安全广播，录制端只订阅不看内部
//! └───────────────────────────┘
//! ```
//!
//! # 反作弊红线
//!
//! 本 crate 全部实现只读「游戏主动推给我们的数据」或「官方公开接口」。
//! 不允许出现 `ReadProcessMemory`、DLL 注入、图形 API Hook、模拟输入，
//! 因此 trait 里没有任何进程句柄参数。

#![deny(missing_docs)]

pub mod bus;
pub mod cs2;
pub mod gsi_cfg;
pub mod gsi_server;
pub mod provider;

pub use bus::{EventBus, EventSubscriber};
pub use cs2::{Cs2GsiProvider, GsiPayload, PlayerSnapshot, RoundPhase};
pub use gsi_cfg::{GsiAuthToken, GsiConfig, GsiConfigInstaller, SteamPaths};
pub use gsi_server::{GsiServer, GsiServerHandle, GsiServerStatus, RawPayload};
pub use provider::{GameTriggerProvider, ProviderStatus};
