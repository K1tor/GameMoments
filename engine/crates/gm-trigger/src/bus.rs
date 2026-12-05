//! 事件总线：把「游戏感知层」与「录制引擎」之间的耦合压到一条广播通道。
//!
//! 设计要点：
//! * 录制端只看到 [`TriggerEvent`]，看不到任何 provider 的具体类型；
//! * 推送使用 `try_send` 而非 `await`——事件源是游戏侧驱动的，
//!   **绝不允许因为下游慢而反压游戏**（否则 GSI 推送会被判为超时）；
//! * 队列满时计数丢弃并在状态里暴露，而不是静默丢失。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gm_core::TriggerEvent;
use tokio::sync::mpsc;

/// 默认队列容量：一秒几十个事件足够，留足缓冲避免抖动丢事件。
pub const DEFAULT_BUS_CAPACITY: usize = 256;

/// 事件总线（多生产者、单消费者）。
///
/// 克隆 [`EventBus`] 得到的是同一个通道的另一个发送端，可自由分发给多个 provider。
#[derive(Clone)]
pub struct EventBus {
    tx: mpsc::Sender<TriggerEvent>,
    dropped: Arc<AtomicU64>,
    sent: Arc<AtomicU64>,
}

/// 订阅端：由录制/合并服务独占。
pub struct EventSubscriber {
    rx: mpsc::Receiver<TriggerEvent>,
}

impl EventBus {
    /// 建立一条总线，返回发送端与接收端。
    #[must_use]
    pub fn channel() -> (Self, EventSubscriber) {
        Self::with_capacity(DEFAULT_BUS_CAPACITY)
    }

    /// 指定队列容量。
    ///
    /// # Panics
    /// 容量为 0 时 panic——空队列会使任何事件都发不出去。
    #[must_use]
    pub fn with_capacity(capacity: usize) -> (Self, EventSubscriber) {
        assert!(capacity > 0, "事件总线容量不能为 0");
        let (tx, rx) = mpsc::channel(capacity);
        (
            Self {
                tx,
                dropped: Arc::new(AtomicU64::new(0)),
                sent: Arc::new(AtomicU64::new(0)),
            },
            EventSubscriber { rx },
        )
    }

    /// 非阻塞投递一条事件。
    ///
    /// 返回 `false` 表示队列已满，事件被丢弃（计数 +1）。
    /// 这里刻意不返回 `Result`：调用点是游戏数据回调，不应引入错误传播路径。
    pub fn publish(&self, event: TriggerEvent) -> bool {
        match self.tx.try_send(event) {
            Ok(()) => {
                self.sent.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// 已成功投递的事件数。
    #[must_use]
    pub fn sent_count(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// 因队列满被丢弃的事件数。
    #[must_use]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl EventSubscriber {
    /// 异步接收一条事件；通道关闭时返回 `None`。
    pub async fn recv(&mut self) -> Option<TriggerEvent> {
        self.rx.recv().await
    }

    /// 非阻塞尝试接收。
    pub fn try_recv(&mut self) -> Option<TriggerEvent> {
        self.rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gm_core::{EventKind, EventSource, GameId, Timestamp};

    fn ev() -> TriggerEvent {
        TriggerEvent::new(
            GameId::parse("cs2").expect("cs2"),
            EventKind::Kill,
            Timestamp::from_secs(1),
            EventSource::Gsi,
        )
    }

    #[tokio::test]
    async fn publish_then_recv_round_trips() {
        let (bus, mut sub) = EventBus::channel();
        assert!(bus.publish(ev()));
        let got = sub.recv().await.expect("应当收到事件");
        assert_eq!(got.event_type, EventKind::Kill);
        assert_eq!(bus.sent_count(), 1);
        assert_eq!(bus.dropped_count(), 0);
    }

    #[tokio::test]
    async fn full_queue_drops_instead_of_blocking() {
        let (bus, _sub) = EventBus::with_capacity(2);
        assert!(bus.publish(ev()));
        assert!(bus.publish(ev()));
        // 第三次：队列已满，必须立刻返回 false 而不是挂起
        assert!(!bus.publish(ev()));
        assert_eq!(bus.sent_count(), 2);
        assert_eq!(bus.dropped_count(), 1);
    }

    #[tokio::test]
    async fn cloned_bus_shares_the_same_channel() {
        let (bus, mut sub) = EventBus::channel();
        let clone = bus.clone();
        clone.publish(ev());
        assert!(sub.try_recv().is_some());
        assert_eq!(bus.sent_count(), 1, "计数应当在克隆间共享");
    }
}
