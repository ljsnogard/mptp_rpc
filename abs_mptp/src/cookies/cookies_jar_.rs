//! Cookie jar 的异步契约。
//!
//! jar 同时承担保存、匹配、过期与并发控制。实现必须：
//! - 返回拥有所有权的 cookie 快照，不能把内部锁守卫的引用借给调用方；
//! - 使用异步协作锁（例如 `CooperativeRwLock`），不做阻塞等待，也不在持锁期间 await；
//! - 把调用者传入的 `elapsed`（单调经过时长）用于过期判断，不读系统时钟；
//! - 不隐式猜测 request host；无 host 时按 [`TrCookieRequest`] 的约定处理；
//! - 在取消时保证存储器状态一致。
//!
//! # `cookies_jar_`: the asynchronous cookie jar contract
//!
//! The jar stores, matches and expires cookies. Implementations return owned snapshots,
//! use runtime-agnostic cooperative locks without awaiting while holding them, and rely on
//! caller-supplied elapsed time rather than reading a clock.

use core::time::Duration;

use crate::{
    cookies::{TrCookieRequest, TrCookieView, TrSetCookie},
    x_deps::abs_cancel::TrMayCancel,
};

/// Cookie 存储与管理契约。
///
/// 所有异步方法的 `elapsed` 都是调用者自定义单调时钟的当前经过时长；标准层不定义时间点
/// 类型。
///
/// # Examples
///
/// 下面的示例只展示契约形状，不是可直接运行的 jar 实现：
///
/// ```ignore
/// async fn fetch<J: TrCookiesJar>(jar: &J, request: &impl TrCookieRequest)
/// where
///     J::Err: core::fmt::Debug,
/// {
///     let cookies = jar.get_cookies_async(request, core::time::Duration::ZERO).await;
///     let _ = cookies;
/// }
/// ```
pub trait TrCookiesJar
where
    Self: Send + Sync,
{
    /// 本 jar 返回给调用方的、拥有所有权的 cookie 视图类型。
    type Cookie: TrCookieView;

    /// 本 jar 接受的 Set-Cookie 指令类型。
    type SetCookie: TrSetCookie;

    /// jar 返回的 cookie 快照集合；元素为拥有所有权的 cookie。
    type Cookies: IntoIterator<Item = Self::Cookie>;

    /// 错误类型。
    type Err: core::error::Error;

    /// 写入一条 Set-Cookie 指令。
    ///
    /// 实现按请求作用域解析 Domain / Path / 过期与 Secure，并在身份冲突时覆盖旧条目。
    /// 无 host 的请求按实现约定拒绝写入或报错，不能猜测 host。
    fn set_cookie_async<'f, R>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
        cookie: Self::SetCookie,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Err>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized;

    /// 取得匹配请求目标且未过期的 cookie 快照。
    ///
    /// 返回顺序由实现保证（通常为 path 更长优先、creation 更早优先）。读路径只跳过过期
    /// 条目，不要求做清理。
    fn get_cookies_async<'f, R>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<Self::Cookies, Self::Err>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized;

    /// 删除与请求目标作用域匹配的全部 cookie，返回删除数量。
    ///
    /// 删除语义以作用域（host/host-only/path）为准；是否按 Secure 过滤由实现约定。
    fn remove_cookies_async<'f, R>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, Self::Err>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized;

    /// 清空 jar 中的全部 cookie，返回删除数量。
    fn clear_async<'f>(
        &'f self,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, Self::Err>> + Send;
}
