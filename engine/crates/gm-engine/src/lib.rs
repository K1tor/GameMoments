//! `gm-engine` —— 编排层。
//!
//! 把四块拼起来，形成提示词要求的完整闭环：
//!
//! ```text
//!   CS2 ──HTTP──► GsiServer ──► Cs2GsiProvider ──► EventBus
//!                                                     │
//!                                        ┌────────────▼────────────┐
//!                                        │  ClusteringEngine       │  合并 / 冷却 / 打点
//!                                        └────────────┬────────────┘
//!                                                     │ 冻结会话
//!                                        ┌────────────▼────────────┐
//!                                        │  ClipExporter           │  从 RingBuffer 取段
//!                                        └────────────┬────────────┘
//!                                                     │
//!                                          MP4 + 同名 .json 元数据
//! ```
//!
//! 本层是**唯一**知道「游戏」与「录制」两者存在的地方；它的上面是 UI，
//! 它的下面是四个互不相识的 crate。

#![deny(missing_docs)]

pub mod exporter;
pub mod ffmpeg;
pub mod naming;
pub mod orchestrator;
pub mod pipeline;
pub mod session;

pub use exporter::{ClipExporter, ExportOutcome, ExportRequest};
pub use ffmpeg::{locate as locate_ffmpeg, FfmpegLocation};
pub use naming::{ClipNaming, sanitize_component};
pub use orchestrator::{Engine, EngineSnapshot, EngineStatus};
pub use pipeline::{EncoderPipeline, PipelineConfig, PipelineState};
pub use session::{CaptureSession, SessionBackend, SessionConfig, SessionStatus};
