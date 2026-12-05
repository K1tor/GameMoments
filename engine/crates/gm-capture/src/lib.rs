//! `gm-capture` —— 录制层。
//!
//! # 职责边界
//!
//! 这一层**完全不知道「游戏」是什么**。它只接受：
//! * 一串已经编码好的数据包（[`segment::EncodedSegment`]）；
//! * 一个「请把 [t0, t1] 这一段交给我」的请求。
//!
//! 因此同一套录制引擎可以直接服务 CS2、Valorant 或任何未来的游戏。
//!
//! # 模块
//!
//! | 模块 | 职责 | 条件编译 |
//! | --- | --- | --- |
//! | [`segment`] | 分段与 GoP 元数据；导出时按关键帧对齐 | 总是 |
//! | [`ring`] | 固定时长窗口的环形缓冲，内存占用恒定 | 总是 |
//! | [`lifecycle`] | 游戏进程生命周期状态机 | 总是 |
//! | [`capture`] | 捕获后端抽象 + MockBackend | 总是 |
//! | [`encoder`] | 硬件编码器探测与选型（NVENC/AMF/QSV） | 总是 |
//! | [`wgc`] | Windows Graphics Capture 真实实现 | `windows` + `wgc` |
//! | [`monitor`] | 显示器枚举 | `windows` + `wgc` |
//! | [`process`] | 进程/窗口查找 | `windows` + `wgc` |
//!
//! 默认构建（非 Windows）不拉入 `windows` crate，因此可以在任何平台上
//! 跑环形缓冲与合并逻辑的测试。

#![deny(missing_docs)]

pub mod capture;
pub mod encoder;
pub mod lifecycle;
pub mod ring;
pub mod segment;

#[cfg(all(windows, feature = "wgc"))]
pub mod monitor;
#[cfg(all(windows, feature = "wgc"))]
pub mod process;
#[cfg(all(windows, feature = "wgc"))]
pub mod readback;
#[cfg(all(windows, feature = "wgc"))]
pub mod wgc;

pub use capture::{CaptureBackend, CaptureConfig, CaptureStats, CaptureTarget, FrameRate};
pub use encoder::{EncoderCapabilities, EncoderKind, EncoderProbe};
pub use lifecycle::{
    CaptureLifecycle, LifecycleAction, LifecycleEvent, LifecycleState, ReleaseReason,
};
pub use ring::{RingBuffer, RingStats, SavePlan, SegmentRef};
pub use segment::{EncodedSegment, SegmentIndex, SegmentTimeline};

#[cfg(all(windows, feature = "wgc"))]
pub use readback::{ReadBackFrame, TextureReader};
#[cfg(all(windows, feature = "wgc"))]
pub use wgc::{CapturedFrame, WgcBackend};

/// 选择当前平台上可用的最佳捕获后端。
///
/// 顺序：WGC → Mock（供测试与无显卡环境）。
/// 真实的分发逻辑在编排层，这里只提供探测入口。
#[must_use]
pub fn best_available_backend() -> &'static str {
    #[cfg(all(windows, feature = "wgc"))]
    {
        if wgc::WgcBackend::is_supported() {
            return "wgc";
        }
        "mock"
    }
    #[cfg(not(all(windows, feature = "wgc")))]
    {
        "mock"
    }
}
