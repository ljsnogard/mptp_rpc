//! Cookie 记录 sink 与带记录维护的 cookie 插件包装。
//!
//! 插件包装在把回复头交给内层 cookie 插件（通常是 `MptpCookiePlugin` 的 jar）之前，先用
//! 同一目标与回复头更新 [`MptpCookieRecords`](super::MptpCookieRecords)。锁、墙钟与共享
//! 状态由 [`TrMptpCookieRecordSink`] 的实现提供，因此本模块保持 `no_std`、无阻塞锁且
//! 不接触文件/运行时。
//!
//! # `plugin_`: cookie record sink and record-maintaining plugin wrapper
//!
//! Before handing response headers to the inner cookie plugin (usually a jar-backed
//! `MptpCookiePlugin`), the wrapper updates [`MptpCookieRecords`](super::MptpCookieRecords)
//! with the same target and headers. Locks, wall clock and shared state live behind
//! [`TrMptpCookieRecordSink`], keeping this module `no_std`, lock-free and free of file or
//! runtime knowledge.

use core::{alloc::AllocatorClone, time::Duration};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    cookies::TrCookieRequest,
    spec::{TrHeaders, TrHeadersMut},
};
use gen_mcf2::gen_may_cancel_future;

use super::records_::MptpCookieRecords;
use crate::{
    plugins::{MptpCookieTargetSpec, MptpRequestMeta, TrMptpCookiesPlugin},
    x_deps::{abs_cancel, abs_mptp, gen_mcf2},
};

/// Cookie 记录存储适配接口。
///
/// 实现者提供共享记录访问与 Unix 毫秒时间。标准库适配层可以用 `std::sync::Mutex` 与
/// `SystemTime` 实现；`no_std` 调用者可以用协作锁与自己的时钟实现。`with_records_mut`
/// 必须只做同步短临界区，不得在回调内 await。
///
/// The cookie-record storage adapter. Implementers provide shared record access and Unix
/// milliseconds. A standard-library adapter may use `std::sync::Mutex` + `SystemTime`; a
/// `no_std` caller may use a cooperative lock and its own clock. `with_records_mut` must
/// perform only a short synchronous critical section and never await inside the callback.
pub trait TrMptpCookieRecordSink {
    /// 记录集使用的 allocator。
    ///
    /// The allocator used by the record set.
    type Alloc: AllocatorClone + 'static;

    /// 当前 Unix 毫秒时间，用于计算绝对过期时间。
    ///
    /// The current Unix milliseconds used to compute absolute expiry.
    fn now_unix_ms(&self) -> u64;

    /// 在记录存储锁内同步修改记录集并返回回调结果。
    ///
    /// Synchronously mutate the record set under its lock and return the callback result.
    fn with_records_mut<R>(
        &self,
        f: impl FnOnce(&mut MptpCookieRecords<Self::Alloc>) -> R,
    ) -> R;
}

/// 带记录维护的 cookie 插件包装。
///
/// 转发内层插件的全部钩子；`apply_set_cookie_async` 先更新记录集再把回复头交给内层
/// 插件。记录写入失败按 cookie 语义忽略，不影响内层 jar 的 `Set-Cookie` 应用。
///
/// A cookie plugin wrapper that maintains records. It forwards every hook to the inner
/// plugin; `apply_set_cookie_async` updates the record set before handing response headers
/// to the inner plugin. Record-update failures are ignored per cookie semantics and do not
/// affect the inner jar's `Set-Cookie` application.
///
/// # Examples
///
/// ```
/// use core::cell::RefCell;
///
/// use mptp_client::{
///     cookies::{MptpCookieRecordPlugin, MptpCookieRecords, TrMptpCookieRecordSink},
///     plugins::NoCookies,
/// };
///
/// struct Sink_ {
///     records_: RefCell<MptpCookieRecords<std::alloc::Global>>,
/// }
///
/// impl TrMptpCookieRecordSink for Sink_ {
///     type Alloc = std::alloc::Global;
///
///     fn now_unix_ms(&self) -> u64 {
///         0u64
///     }
///
///     fn with_records_mut<R>(
///         &self,
///         f: impl FnOnce(&mut MptpCookieRecords<Self::Alloc>) -> R,
///     ) -> R {
///         f(&mut self.records_.borrow_mut())
///     }
/// }
///
/// let plugin = MptpCookieRecordPlugin::new(
///     NoCookies,
///     Sink_ {
///         records_: RefCell::new(MptpCookieRecords::new_in(std::alloc::Global)),
///     },
/// );
/// let _ = plugin;
/// ```
pub struct MptpCookieRecordPlugin<Cookies, Sink> {
    /// 真正执行 jar 读写的内层 cookie 插件。
    cookies_: Cookies,

    /// 记录存储适配。
    sink_: Sink,
}

impl<Cookies, Sink> MptpCookieRecordPlugin<Cookies, Sink> {
    /// 用内层 cookie 插件与记录 sink 构造包装。
    ///
    /// Construct the wrapper from an inner cookie plugin and a record sink.
    pub const fn new(cookies: Cookies, sink: Sink) -> Self {
        MptpCookieRecordPlugin {
            cookies_: cookies,
            sink_: sink,
        }
    }
}

impl<Cookies, Sink> TrMptpCookiesPlugin for MptpCookieRecordPlugin<Cookies, Sink>
where
    Cookies: TrMptpCookiesPlugin,
    Sink: TrMptpCookieRecordSink,
{
    type Error = Cookies::Error;

    fn elapsed(&self) -> Duration {
        self.cookies_.elapsed()
    }

    fn cookie_target_spec(
        &self,
        request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error> {
        self.cookies_.cookie_target_spec(request)
    }

    fn attach_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + Send + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        self.cookies_.attach_cookie_async(target, elapsed, headers)
    }

    fn apply_set_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        response_headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + Sync + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        ApplyRecordSetCookieAsync::new(self, target, elapsed, response_headers)
    }
}

/// [`MptpCookieRecordPlugin::apply_set_cookie_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ApplyRecordSetCookie, pub(crate), new(pub(crate)))]
async fn apply_set_cookie_async_<'f, Cookies, Sink, H, Target, K>(
    plugin: &'f MptpCookieRecordPlugin<Cookies, Sink>,
    target: &'f Target,
    elapsed: Duration,
    response_headers: &'f H,
    cancel: K,
) -> Result<(), Cookies::Error>
where
    Cookies: TrMptpCookiesPlugin,
    Sink: TrMptpCookieRecordSink,
    H: TrHeaders + Sync + ?Sized,
    Target: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken,
{
    let now_unix_ms = plugin.sink_.now_unix_ms();
    plugin
        .sink_
        .with_records_mut(|records| {
            records.record_response_headers(target, response_headers, now_unix_ms)
        });
    plugin
        .cookies_
        .apply_set_cookie_async(target, elapsed, response_headers)
        .may_cancel_with(cancel.child_token())
        .await
}

#[cfg(test)]
mod tests_ {
    use core::cell::RefCell;

    use abs_art_mock_clock::ManualClock;
    use abs_cancel::NonCancellableToken;
    use abs_mptp::cookies::{Expiration, TrCookiesJar};
    use abs_mptp::spec::StdHeaderKey;
    use mptp_wire::cookies::{
        CookieKey, CookieValue, CookieRequestTarget, InMemCookiesJar, SetCookieDirective,
        set_cookie_directive_to_header_val,
    };
    use mptp_wire::Headers;
    use mm_ptr::Shared;

    use super::*;
    use crate::{
        clock_::{MptpElapsedClock, TrMptpElapsedClock},
        plugins::MptpCookiePlugin,
        x_deps::{abs_cancel, abs_mm::CoreAlloc, abs_mptp, mm_ptr, mptp_wire},
    };

    struct TestSink_ {
        records_: RefCell<MptpCookieRecords<std::alloc::Global>>,
        now_: u64,
    }

    impl TrMptpCookieRecordSink for TestSink_ {
        type Alloc = std::alloc::Global;

        fn now_unix_ms(&self) -> u64 {
            self.now_
        }

        fn with_records_mut<R>(
            &self,
            f: impl FnOnce(&mut MptpCookieRecords<Self::Alloc>) -> R,
        ) -> R {
            f(&mut self.records_.borrow_mut())
        }
    }

    /// 测试记录包装在内层 cookie 插件应用 Set-Cookie 时同步维护记录并保留 jar 行为。
    /// Test that the record wrapper updates records when the inner cookie plugin applies
    /// Set-Cookie while preserving jar behaviour.
    ///
    /// - 手段：包装真实 `MptpCookiePlugin` 与记录 sink，向 apply 传入一条带 Path 的
    ///   Session cookie，再检查 jar 匹配数量与记录编码文本。
    /// - 判断：内层 jar 能匹配该 cookie，记录文本包含一条 v1 记录。
    ///
    /// - Means: wrap a real `MptpCookiePlugin` with a record sink, pass a Path-scoped session
    ///   cookie to apply, then inspect jar match count and encoded record text.
    /// - Verdict: the inner jar matches the cookie and the record text contains one v1 line.
    #[tokio::test]
    async fn record_wrapper_updates_records_on_apply_() {
        let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
        let manual = ManualClock::new();
        let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
            Shared::new(MptpElapsedClock::new(manual), CoreAlloc);
        let inner = MptpCookiePlugin::new(
            jar.clone(),
            clock,
            std::alloc::Global,
            Option::Some("example.test"),
            true,
        );
        let plugin = MptpCookieRecordPlugin::new(
            inner,
            TestSink_ {
                records_: RefCell::new(MptpCookieRecords::new_in(std::alloc::Global)),
                now_: 1_000u64,
            },
        );
        let target = CookieRequestTarget::from_parts(
            Option::Some("example.test"),
            "/api",
            true,
            std::alloc::Global,
        )
        .expect("目标应合法");
        let directive = SetCookieDirective::new(
            CookieKey::from_text("sid", std::alloc::Global),
            CookieValue::from_num(5u16),
            Expiration::Session,
            false,
        )
        .with_path("/api", std::alloc::Global);
        let header = set_cookie_directive_to_header_val(&directive, std::alloc::Global)
            .expect("应能编码");
        let mut headers = Headers::new_in(std::alloc::Global);
        headers.add(StdHeaderKey::Set_Cookie, header);
        plugin
            .apply_set_cookie_async(&target, Duration::ZERO, &headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应用应成功");
        let text = plugin
            .sink_
            .with_records_mut(|records| records.encode_text(1_000u64));
        assert!(text.as_str().contains("mptp-cookie-v1"));
        let matched = jar
            .get_cookies_async(&target, Duration::ZERO)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能查 cookie")
            .len();
        assert_eq!(matched, 1usize);
    }
}
