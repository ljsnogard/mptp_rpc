//! cookie 子系统使用的 elapsed 时间适配层。
//!
//! 时钟能力本身来自 [`abs_art::TrClock`]；本模块只把绝对单调时刻转换成“自共同基点起
//! 经过的时长”，供要求 `Duration` 的 cookie jar 使用。它不是另一套时钟能力，也不读
//! 系统挂钟。
//!
//! # `clock_`: elapsed-time adapter for cookie plugins
//!
//! The clock capability itself comes from `abs_art::TrClock`. This module only converts
//! absolute monotonic timestamps into elapsed durations since a shared baseline for
//! cookie jars that require `Duration`; it is not a second clock abstraction and never
//! reads a wall clock.

use core::time::Duration;

use abs_art::TrClock;

/// 自共同基点起经过的单调时长。
///
/// 该 trait 对象安全，便于把同一个时间基点共享给多个 cookie 插件。共享同一个 cookie jar
/// 的插件必须共享同一个 elapsed 句柄，否则基于 `Max-Age` 的过期判定会落在不同时间基上。
///
/// A monotonic elapsed duration since a shared baseline. This trait is object-safe so the
/// same elapsed baseline can be shared by multiple cookie plugins. Plugins that share a
/// cookie jar must share the same elapsed handle; otherwise `Max-Age` expiry decisions use
/// different time bases.
///
/// # Examples
///
/// ```
/// use core::time::Duration;
///
/// use abs_art_mock_clock::{ManualClock, ManualClockApi};
/// use mptp_client::{MptpElapsedClock, TrMptpElapsedClock};
///
/// let clock = ManualClock::new();
/// let elapsed = MptpElapsedClock::new(clock.clone());
///
/// clock.advance_by(Duration::from_secs(3));
/// assert_eq!(elapsed.elapsed(), Duration::from_secs(3));
/// ```
pub trait TrMptpElapsedClock {
    /// 自本句柄共同基点起经过的单调时长。
    ///
    /// The monotonic duration elapsed since this handle's shared baseline.
    fn elapsed(&self) -> Duration;
}

/// 用 [`abs_art::TrClock`] 构造 elapsed 视图，并在构造时捕获共同基点。
///
/// 生产环境传入运行时暴露的 `TrClock` 值；测试可以传入 `abs_art-mock_clock` 的手动
/// 时钟。同一 cookie jar 的多个使用者应共享一个本类型实例（例如包在 `mm_ptr::Shared`
/// 中），而不是各自构造。
///
/// Builds an elapsed view from an `abs_art::TrClock` and captures the shared baseline at
/// construction. Production code passes the runtime's clock value; tests can pass the
/// manual clock from `abs_art-mock_clock`. Multiple users of one cookie jar should share
/// one instance (for example through `mm_ptr::Shared`) instead of constructing their own.
///
/// # Examples
///
/// ```
/// use core::time::Duration;
/// use abs_art_mock_clock::{ManualClock, ManualClockApi};
/// use mptp_client::{MptpElapsedClock, TrMptpElapsedClock};
///
/// let clock = ManualClock::new();
/// let elapsed = MptpElapsedClock::new(clock.clone());
/// clock.advance_by(Duration::from_millis(10));
/// assert_eq!(elapsed.elapsed(), Duration::from_millis(10));
/// ```
pub struct MptpElapsedClock<C>
where
    C: TrClock,
{
    /// 底层运行时时钟。
    clock_: C,

    /// 构造时捕获的共同基点。
    start_: C::Instant,
}

impl<C> MptpElapsedClock<C>
where
    C: TrClock,
{
    /// 由运行时时钟构造，立即捕获当前时刻作为共同基点。
    ///
    /// Construct from a runtime clock, capturing its current instant as the shared
    /// baseline.
    pub fn new(clock: C) -> Self {
        let start_ = clock.now();
        MptpElapsedClock {
            clock_: clock,
            start_,
        }
    }
}

impl<C> TrMptpElapsedClock for MptpElapsedClock<C>
where
    C: TrClock,
{
    fn elapsed(&self) -> Duration {
        self.clock_.now() - self.start_
    }
}

#[cfg(test)]
mod tests_ {
    use core::time::Duration;

    use abs_art_mock_clock::{ManualClock, ManualClockApi};
    use abs_mm::CoreAlloc;
    use mm_ptr::Shared;

    use crate::x_deps::{abs_mm, mm_ptr};
    use super::*;

    /// 测试 elapsed 适配器随手动时钟单调推进。
    /// Test that the elapsed adapter advances monotonically with the manual clock.
    ///
    /// - 手段：以 `ManualClock` 构造适配器，记录初值后推进 3 秒再读取。
    /// - 判断：初值为零，推进后恰好为 3 秒。
    ///
    /// - Means: construct the adapter from `ManualClock`, read the initial value, advance
    ///   by three seconds, then read again.
    /// - Verdict: the initial value is zero and the value after advancement is exactly
    ///   three seconds.
    #[test]
    fn elapsed_adapter_follows_manual_clock_() {
        let clock = ManualClock::new();
        let elapsed = MptpElapsedClock::new(clock.clone());

        assert_eq!(elapsed.elapsed(), Duration::ZERO);
        clock.advance_by(Duration::from_secs(3));
        assert_eq!(elapsed.elapsed(), Duration::from_secs(3));
    }

    /// 测试共享 elapsed 句柄的多个使用者观察同一时间基点。
    /// Test that multiple users of a shared elapsed handle observe the same baseline.
    ///
    /// - 手段：把适配器放进 `Shared` 并克隆句柄，推进手动时钟后分别读取。
    /// - 判断：两个句柄返回相同的经过时长。
    ///
    /// - Means: put the adapter in `Shared`, clone the handle, advance the manual clock,
    ///   and read both handles.
    /// - Verdict: both handles return the same elapsed duration.
    #[test]
    fn shared_elapsed_handle_observes_same_clock_() {
        let clock = ManualClock::new();
        let first = Shared::new(MptpElapsedClock::new(clock.clone()), CoreAlloc);
        let second = first.clone();

        clock.advance_by(Duration::from_secs(2));
        assert_eq!(first.elapsed(), Duration::from_secs(2));
        assert_eq!(second.elapsed(), Duration::from_secs(2));
    }
}
