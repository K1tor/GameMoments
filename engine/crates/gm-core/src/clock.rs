//! 时间：单调性友好的时间戳 newtype 与可注入时钟。
//!
//! 为什么不用裸 `SystemTime`：环形缓冲、事件合并、片段裁剪三处都要做减法，
//! 而 `SystemTime` 的减法会 panic。这里统一成自 UNIX 纪元的纳秒整数，
//! 并对减法做饱和处理——时钟回拨（NTP 校时、休眠唤醒）时宁可变 0 也不崩。

use core::fmt;
use std::ops::{Add, Sub};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 自 UNIX 纪元起的纳秒时间戳（UTC）。
///
/// 值域上限约等于公元 2554 年，足够覆盖任何录制场景；
/// 超出 `u64` 范围的时间会被饱和到 [`Timestamp::MAX`]。
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(u64);

impl Timestamp {
    /// UNIX 纪元（0 时刻）。
    pub const ZERO: Self = Self(0);

    /// 可表示的最大时间戳。
    pub const MAX: Self = Self(u64::MAX);

    /// 由纳秒构造。
    #[must_use]
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }

    /// 由微秒构造。
    #[must_use]
    pub const fn from_micros(micros: u64) -> Self {
        Self(micros.saturating_mul(1_000))
    }

    /// 由毫秒构造。
    #[must_use]
    pub const fn from_millis(millis: u64) -> Self {
        Self(millis.saturating_mul(1_000_000))
    }

    /// 由秒构造。
    #[must_use]
    pub const fn from_secs(secs: u64) -> Self {
        Self(secs.saturating_mul(1_000_000_000))
    }

    /// 取出纳秒值。
    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    /// 取出毫秒值（向下取整）。
    #[must_use]
    pub const fn as_millis(self) -> u64 {
        self.0 / 1_000_000
    }

    /// 转为秒（浮点），用于片段元数据里的相对时间。
    #[must_use]
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1_000_000_000.0
    }

    /// 向后偏移，溢出时饱和。
    #[must_use]
    pub const fn saturating_add(self, d: Duration) -> Self {
        match self.0.checked_add(d.as_nanos() as u64) {
            Some(v) => Self(v),
            None => Self::MAX,
        }
    }

    /// 向前偏移，早于纪元时饱和到 [`Timestamp::ZERO`]。
    #[must_use]
    pub const fn saturating_sub(self, d: Duration) -> Self {
        match self.0.checked_sub(d.as_nanos() as u64) {
            Some(v) => Self(v),
            None => Self::ZERO,
        }
    }

    /// 与另一时刻的间隔；`earlier` 晚于 `self` 时返回 `Duration::ZERO`。
    #[must_use]
    pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
        match self.0.checked_sub(earlier.0) {
            Some(v) => Duration::from_nanos(v),
            None => Duration::ZERO,
        }
    }

    /// 两个时刻之间的有符号差值（纳秒）。
    #[must_use]
    pub const fn signed_diff_nanos(self, other: Self) -> i128 {
        self.0 as i128 - other.0 as i128
    }

    /// 转换为 `SystemTime`，供 ffmpeg / 文件时间戳使用。
    #[must_use]
    pub fn to_system_time(self) -> SystemTime {
        UNIX_EPOCH + Duration::from_nanos(self.0)
    }

    /// 从 `SystemTime` 转换；早于纪元的时刻视为 `ZERO`。
    #[must_use]
    pub fn from_system_time(t: SystemTime) -> Self {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => Self(d.as_nanos().min(u128::from(u64::MAX)) as u64),
            Err(_) => Self::ZERO,
        }
    }
}

impl Add<Duration> for Timestamp {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self::Output {
        self.saturating_add(rhs)
    }
}

impl Sub<Duration> for Timestamp {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self::Output {
        self.saturating_sub(rhs)
    }
}

impl Sub<Timestamp> for Timestamp {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Self::Output {
        self.saturating_duration_since(rhs)
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Timestamp({}.{:03}s)", self.0 / 1_000_000_000, (self.0 / 1_000_000) % 1000)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// 可注入的时钟。
///
/// 生产实现是 [`SystemClock`]；合并状态机的单元测试用 [`ManualClock`] 精确推进时间，
/// 这样“5 秒内再次击杀要顺延”这类规则可以被确定性地验证，而不是靠 `sleep`。
pub trait Clock: Send + Sync {
    /// 当前时刻。
    fn now(&self) -> Timestamp;
}

/// 跟随系统时钟的实现。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_system_time(SystemTime::now())
    }
}

/// 手动推进的时钟，仅用于测试与事件回放。
#[derive(Debug)]
pub struct ManualClock {
    now: std::sync::Mutex<Timestamp>,
}

impl ManualClock {
    /// 从指定时刻开始。
    #[must_use]
    pub fn new(start: Timestamp) -> Self {
        Self { now: std::sync::Mutex::new(start) }
    }

    /// 从纪元开始。
    #[must_use]
    pub fn at_epoch() -> Self {
        Self::new(Timestamp::ZERO)
    }

    /// 把时钟向前拨 `d`。
    pub fn advance(&self, d: Duration) {
        let mut guard = self.now.lock().expect("ManualClock 互斥锁被毒化");
        *guard = guard.saturating_add(d);
        drop(guard);
    }

    /// 把时钟拨到某个绝对时刻（用于模拟时钟回拨）。
    pub fn set(&self, t: Timestamp) {
        let mut guard = self.now.lock().expect("ManualClock 互斥锁被毒化");
        *guard = t;
        drop(guard);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.now.lock().expect("ManualClock 互斥锁被毒化")
    }
}

/// `Arc<T>` 也是一个时钟：让时钟可以被测试与生产者共享（推进时间时所有持有者同时看到）。
impl<T: Clock + ?Sized> Clock for std::sync::Arc<T> {
    fn now(&self) -> Timestamp {
        (**self).now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_saturates_instead_of_panicking() {
        let a = Timestamp::from_secs(10);
        let b = Timestamp::from_secs(20);
        assert_eq!(b - a, Duration::from_secs(10));
        // 反向相减不 panic，得到 0
        assert_eq!(a - b, Duration::ZERO);
    }

    #[test]
    fn saturating_add_never_overflows() {
        assert_eq!(Timestamp::MAX.saturating_add(Duration::from_secs(1)), Timestamp::MAX);
        assert_eq!(Timestamp::ZERO.saturating_sub(Duration::from_secs(1)), Timestamp::ZERO);
    }

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::from_secs_helper(100);
        assert_eq!(clock.now(), Timestamp::from_secs(100));
        clock.advance(Duration::from_millis(1500));
        assert_eq!(clock.now(), Timestamp::from_millis(101_500));
    }

    impl ManualClock {
        fn from_secs_helper(secs: u64) -> Self {
            Self::new(Timestamp::from_secs(secs))
        }
    }

    #[test]
    fn secs_conversions_round_trip() {
        let t = Timestamp::from_millis(1_234);
        assert_eq!(t.as_millis(), 1_234);
        assert!((t.as_secs_f64() - 1.234).abs() < 1e-9);
    }
}
