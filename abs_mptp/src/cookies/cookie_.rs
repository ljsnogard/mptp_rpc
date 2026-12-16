//! Cookie 协议层的标准形状与语义。
//!
//! 本模块不定义任何具体编解码或内存实现；它只定义两端共同理解的契约：
//! 一条 Set-Cookie 指令的可选属性、jar 所看到的已存储 cookie 的作用域、
//! 一次请求对 cookie 可见的目标信息，以及过期策略。
//!
//! # cookie 键命名空间
//!
//! cookie 的 key/value 与头表同构（key 为数字或字符串，value 为数字或带
//! `type_id` 的 MessagePack 对象），但 **cookie 键命名空间独立于 [`StdHeaderKey`]**：
//! 数字 `0xB3` 作为 cookie key 表示「名为 179 的 cookie」，不是 `Cookie` 头。
//!
//! [`StdHeaderKey`]: crate::spec::StdHeaderKey
//!
//! # `cookie_`: standard cookie shapes and semantics
//!
//! This module defines no codec or storage. It defines the contracts both ends must
//! understand: the optional attributes of one Set-Cookie directive, the resolved scope of
//! a stored cookie, the request target visible to cookies, and expiration policy.

use core::time::Duration;

use crate::spec::{TrNumOrObj, TrNumOrStr};

/// AuthToken 的标准 cookie 键（文本形式）。
///
/// 当前协议没有为 cookie key 分配数值标准区段，因此使用带命名空间的文本键；
/// 客户端/服务端应以本常量识别 AuthToken cookie，而不要把任意 `u16` 当作 AuthToken。
///
/// The standard textual cookie key for the AuthToken role.
pub const K_AUTH_TOKEN_COOKIE_KEY: &str = "mptp.auth_token";

/// Cookie 的过期策略。
///
/// 协议层只表达**相对寿命**，不定义时间点、时钟或 Unix Epoch：
/// - [`Expiration::Session`]：会话 cookie，随 jar / 连接生命周期结束；
/// - [`Expiration::MaxAge`]：自写入起经过 `Duration` 后过期。
///
/// jar 的过期判断由调用者传入裸 `elapsed`（单调经过时长）；需要绝对日期的服务端
/// 自行换算为相对寿命。
///
/// # Examples
///
/// ```
/// use core::time::Duration;
/// use abs_mptp::cookies::Expiration;
///
/// assert_eq!(Expiration::default(), Expiration::Session);
/// assert_eq!(Expiration::MaxAge(Duration::from_secs(60)).max_age(), Some(Duration::from_secs(60)));
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Expiration {
    /// 会话 cookie：不按时间过期。
    #[default]
    Session,

    /// 相对寿命：写入后经过该时长过期。
    MaxAge(Duration),
}

impl Expiration {
    /// 若是相对寿命，返回对应时长；会话 cookie 返回 `None`。
    ///
    /// The relative lifetime when this is `MaxAge`; `None` for session cookies.
    pub const fn max_age(self) -> Option<Duration> {
        match self {
            Expiration::Session => Option::None,
            Expiration::MaxAge(duration) => Option::Some(duration),
        }
    }

    /// 是否是会话 cookie。
    ///
    /// Whether this is a session cookie.
    pub const fn is_session(self) -> bool {
        matches!(self, Expiration::Session)
    }
}

/// 一次请求对 cookie 可见的目标信息。
///
/// 字段由 request-target / URI 层解析并规范化后给出，`abs_mptp` 不负责把 URI 解析成
/// 这些字段，也不自行推导 `secure`。jar 只消费该视图，不猜 host。
///
/// - `host()`：authority 中的 host 组件（已规范化；不含 userinfo / port）。
///   没有 authority 时返回 `None`；调用方可以采用连接默认 host，或明确表示「无 host」
///   并让 host-only / Domain 匹配全部失败。该策略不能由 jar 隐式猜测。
/// - `path()`：URI path 组件（已规范化；不含 query / fragment）。
/// - `secure()`：当前连接是否提供安全传输，由连接/协议配置给出，不由任意 scheme 推导。
///
/// # Examples
///
/// ```
/// use abs_mptp::cookies::TrCookieRequest;
///
/// struct Target<'a> {
///     host_: Option<&'a str>,
///     path_: &'a str,
///     secure_: bool,
/// }
///
/// impl TrCookieRequest for Target<'_> {
///     fn host(&self) -> Option<&str> { self.host_ }
///     fn path(&self) -> &str { self.path_ }
///     fn secure(&self) -> bool { self.secure_ }
/// }
///
/// let target = Target { host_: Some("api.example.com"), path_: "/api/v1", secure_: true };
/// assert_eq!(target.host(), Some("api.example.com"));
/// ```
pub trait TrCookieRequest {
    /// request target 的 host 组件（规范化后；不含 userinfo / port）；无 authority 时为 `None`。
    fn host(&self) -> Option<&str>;

    /// request target 的 path 组件（规范化后；不含 query / fragment）。
    fn path(&self) -> &str;

    /// 当前连接是否提供安全传输。
    fn secure(&self) -> bool;
}

/// 响应中的一条 Set-Cookie 指令：属性尚未与请求 host 结合。
///
/// 它与 [`TrCookieView`] 分开，因为前者表达「指令原样携带的可选属性」，后者表达
/// 「jar 已经解析、规范化后的生效作用域」。`domain()` 与 `host()`/`host_only()` 不能
/// 混为同一语义。
///
/// 属性中不放 `HttpOnly` / `SameSite`：MPTP 没有 DOM / 跨站导航语境。
pub trait TrSetCookie {
    /// cookie key 的具体类型（数字或字符串形态）。
    type Key: TrNumOrStr;

    /// cookie value 的具体类型（数字或对象形态）。
    type Val: TrNumOrObj;

    /// cookie 键。
    fn key(&self) -> &Self::Key;

    /// cookie 值。
    fn value(&self) -> &Self::Val;

    /// 可选的 Domain 属性；`None` 表示 host-only。
    fn domain(&self) -> Option<&str>;

    /// 可选的 Path 属性；`None` 表示使用请求 path 的默认路径。
    fn path(&self) -> Option<&str>;

    /// 过期策略；`Session` 表示没有 Max-Age。
    fn expiration(&self) -> Expiration;

    /// Secure 属性。
    fn secure(&self) -> bool;
}

/// jar 对外返回的已存储 cookie 视图。
///
/// 作用域字段已经解析并规范化：`host()` 是生效的 host 作用域（host-only 时为请求 host；
/// Domain cookie 时为 Domain 值），`host_only()` 区分两者，`path()` 是规范化后的路径。
///
/// jar 必须返回**拥有所有权的快照**（或等价的独立对象），不能把异步读写锁守卫内部的
/// 引用借给调用方；因此 [`TrCookiesJar`](super::TrCookiesJar) 的集合类型以拥有所有权的
/// [`Self::Cookie`](super::TrCookiesJar::Cookie) 为元素。
pub trait TrCookieView {
    /// cookie key 的具体类型（数字或字符串形态）。
    type Key: TrNumOrStr;

    /// cookie value 的具体类型（数字或对象形态）。
    type Val: TrNumOrObj;

    /// cookie 键。
    fn key(&self) -> &Self::Key;

    /// cookie 值。
    fn value(&self) -> &Self::Val;

    /// 生效的 host 作用域（host-only 时为请求 host；Domain cookie 时为 Domain 值）。
    fn host(&self) -> &str;

    /// 是否 host-only（没有 Domain 属性时为 `true`）。
    fn host_only(&self) -> bool;

    /// 已经规范化后的 path。
    fn path(&self) -> &str;

    /// Secure 属性。
    fn secure(&self) -> bool;
}

/// 应用类型到 Set-Cookie 指令的适配入口。
///
/// 现有实现没有依赖它；保留它作为 `TrSetCookie` 的通用转换入口，jar 的实现可以选择
/// 直接接收 `TrCookiesJar::SetCookie` 关联类型。
pub trait IntoCookie {
    /// 转换后的 Set-Cookie 指令类型。
    type Into: TrSetCookie;

    /// 把应用类型转换为 Set-Cookie 指令。
    fn into_cookie(self) -> Self::Into;
}

/// 作用域匹配标准。
///
/// 每个请求都会对每条候选 cookie 调用一次，是真正的热路径。实现必须遵守
/// host-only / Domain-match 与 RFC 6265 path-match 规则，不能只做字符串 `ends_with`。
pub trait TrScopeMatch: TrCookieView {
    /// RFC 6265 §5.1.3 domain-match（含 host-only 判断）。
    fn domain_matches(&self, request_host: &str) -> bool;

    /// RFC 6265 §5.1.4 path-match。
    fn path_matches(&self, request_path: &str) -> bool;
}
