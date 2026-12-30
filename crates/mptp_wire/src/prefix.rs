//! 报文前缀的两个具体类型：请求是 `access_method + location + headers`，回复是
//! `status + headers`。
//!
//! 这两个类型就是 MPTP 的**线格式载体**：`mptp_wire` 不再要求使用者的配置提供 codec，而是
//! 直接把这两个类型交给本模块的读写入口编解码。业务类型（例如 RPC 的参数与返回值）
//! 不在这里出现——它们仍然由使用者自己的序列化格式负责。
//!
//! # allocator
//!
//! `location` 是 `abs_str::String<A>`，头表是 [`Headers<A>`]；两者的堆内存都由 `A` 分配。
//! 前缀本身**不是分配点**，因此不保存额外的 allocator 句柄：构造时不分配（接收已经
//! 分配好的 `String<A>` / `Headers<A>`），需要现场分配时由调用者把 allocator 作为参数
//! 传进来（[`RequestPrefix::new_in`]、[`RequestPrefix::headers_mut`]）。
//!
//! 类型定义要求 `A: AllocatorClone`；这是 [`Headers`] 内部 allocator-aware `BTreeMap`
//! / `Arc` 的要求，不是前缀在保存 allocator。
//!
//! # `prefix_`: the two concrete prefix types
//!
//! Requests are `method + location + headers`; responses are `status + headers`. The
//! location string and the header map are both allocated by `A`.
//!
//! # 线格式入口
//!
//! | 方向 | 线上顺序 | 入口 |
//! | --- | --- | --- |
//! | 客户端发请求 | `access_method → location → headers` | [`write_request_prefix_async`] |
//! | 服务端收请求 | 同上 | [`read_request_prefix_in_async`] |
//! | 服务端发回复 | `status → headers` | [`write_response_prefix_async`] |
//! | 客户端收回复 | 同上 | [`read_response_prefix_in_async`] |
//!
//! 每个值都是一个**连续的顶层 MessagePack 值**，不额外包一层数组或结构体：把三个值装进
//! 元组会多写一个数组头，直接改变线上字节。头表本身是「数字或字符串键 → 数字或
//! `[type_id, bin]` 值」的映射，没有头时写 `nil`。
//!
//! 写侧与读侧都通过 [`XtWritePrefixAsync`] / [`XtReadPrefixAsync`] 扩展在
//! `TrBuffWrite` / `TrBuffRead` 上；读侧仍产出本模块的 [`RequestPrefix`] /
//! [`ResponsePrefix`]，因为读入需要调用方提供的 arena 与具体 allocator。

use alloc::alloc::Global;
use core::{
    alloc::{Allocator, AllocatorClone},
    fmt,
};

use abs_buff::{TrBuffRead, TrBuffWrite};
use abs_cancel::TrCancellationToken;
use abs_denco::{TrDecode, message::DecodeCtx};
use abs_mptp::{
    messaging::{TrMsgPrefix, TrRequestPrefix, TrResponsePrefix},
    spec::{Status, access_method::AccessMethod},
};
use abs_str::str_alloc::String;
use gen_mcf2::gen_may_cancel_future;

use super::headers_::Headers;
use crate::{
    HeaderKey,
    error_::MessagingError,
    headers_::{K_MP_NIL, read_headers_async_, write_headers_async_},
    io_::{decode_value_async_, encode_value_async_, format_config_, write_all_async_},
    x_deps::{abs_buff, abs_cancel, gen_mcf2},
};

/// 请求前缀：`access_method + location + headers`。
///
/// 三个部分按这个顺序上线；`headers` 没有内容时写 MessagePack 的 `nil`，而不是空映射。
/// 没有头与「有一张空头表」在线上是两种不同的表示，本类型原样保留这个区别。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use mptp_wire::RequestPrefix;
/// use std::alloc::Global;
///
/// let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/api/v1/customer/goods", Global);
/// prefix
///     .headers_mut(Global)
///     .set_num(
///         abs_mptp::spec::StdHeaderKey::Body_Size,
///         abs_mptp::spec::StdHeaderVal::try_from(12).expect("已登记长度"),
///     );
///
/// assert_eq!(prefix.method(), AccessMethod::Call);
/// assert_eq!(prefix.location(), "/api/v1/customer/goods");
/// ```
pub struct RequestPrefix<A>
where
    A: AllocatorClone,
{
    /// 访问方法。
    pub(crate) method_: AccessMethod,

    /// 资源位置（路径），由 `A` 分配。
    pub(crate) location_: String<A>,

    /// 头表；没有头就是 `None`（线上写 `nil`，而不是空 map）。
    pub(crate) headers_: Option<Headers<A>>,
}

impl<A> fmt::Debug for RequestPrefix<A>
where
    A: AllocatorClone,
    HeaderKey<A>: fmt::Debug,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RequestPrefix")
            .field("method", &self.method_)
            .field("location", &&*self.location_)
            .field("headers", &self.headers_)
            .finish()
    }
}

impl<A: AllocatorClone> PartialEq for RequestPrefix<A> {
    fn eq(&self, other: &Self) -> bool {
        self.method_ == other.method_
            && *self.location_ == *other.location_
            && self.headers_ == other.headers_
    }
}

impl<A: AllocatorClone> Eq for RequestPrefix<A> {}

impl<A> RequestPrefix<A>
where
    A: AllocatorClone,
{
    /// 由已分配好的三部分构造；供本 crate 的线格式解码使用。
    ///
    /// Build from already allocated parts; used by this crate's wire decoder.
    pub(crate) const fn from_parts_(
        method: AccessMethod,
        location: String<A>,
        headers: Option<Headers<A>>,
    ) -> Self {
        RequestPrefix {
            method_: method,
            location_: location,
            headers_: headers,
        }
    }
}

impl<A> RequestPrefix<A>
where
    A: AllocatorClone,
{
    /// 由「方法 + 已分配的位置」构造一条**没有头**的请求前缀。
    ///
    /// 本函数不分配；位置文本必须已经由调用者分配到某个 arena。
    ///
    /// Build a header-less request prefix from an already allocated location. This
    /// constructor does not allocate.
    pub const fn new(method: AccessMethod, location: String<A>) -> Self {
        RequestPrefix {
            method_: method,
            location_: location,
            headers_: Option::None,
        }
    }

    /// 由「方法 + 位置 + allocator」构造一条**没有头**的请求前缀；位置由 `alloc` 分配。
    ///
    /// 这是 [`RequestPrefix::new`] 的分配版本：分配动作发生在本次调用里，所以 allocator
    /// 由调用者显式给出，而不是由前缀保存。
    ///
    /// Build a header-less request prefix, allocating the location with `alloc`.
    pub fn new_in(method: AccessMethod, location: &str, alloc: A) -> Self {
        Self::new(method, String::from_str_in(location, alloc))
    }

    /// 由「方法 + 已分配的位置 + 头表」构造；`headers` 为 `None` 表示没有头表。
    ///
    /// 本函数不分配。
    ///
    /// Build from an already allocated location and header map; `None` means the message
    /// carries no header map. This constructor does not allocate.
    pub const fn with_headers(
        method: AccessMethod,
        location: String<A>,
        headers: Option<Headers<A>>,
    ) -> Self {
        RequestPrefix {
            method_: method,
            location_: location,
            headers_: headers,
        }
    }

    /// 由「方法 + 位置 + 头表 + allocator」构造；位置由 `alloc` 分配，头表已经分配好。
    ///
    /// Build a request prefix, allocating the location with `alloc`; the header map is
    /// already allocated.
    pub fn with_headers_in(
        method: AccessMethod,
        location: &str,
        headers: Option<Headers<A>>,
        alloc: A,
    ) -> Self {
        Self::with_headers(method, String::from_str_in(location, alloc), headers)
    }
}

impl<A> RequestPrefix<A>
where
    A: AllocatorClone,
{
    /// 本请求使用的访问方法。
    pub const fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 访问的资源位置。
    pub fn location(&self) -> &str {
        &self.location_
    }

    /// 取头表；没有头时返回 `None`。
    pub const fn headers(&self) -> Option<&Headers<A>> {
        self.headers_.as_ref()
    }

    /// 取可变头表；没有头时用调用者给的 `alloc` 现场创建一张空表。
    ///
    /// 创建头表是分配动作，因此 allocator 作为参数出现，而不是由前缀保存。
    ///
    /// Borrow the header map mutably, creating an empty one with `alloc` when absent.
    pub fn headers_mut(&mut self, alloc: A) -> &mut Headers<A> {
        self.headers_.get_or_insert_with(|| Headers::new_in(alloc))
    }

    /// 取可变头表；没有头时**不会**自动创建。
    pub fn headers_mut_if_present(&mut self) -> Option<&mut Headers<A>> {
        self.headers_.as_mut()
    }

    /// 替换资源位置；新文本必须已经由调用者分配。
    ///
    /// Replace the location with an already allocated text.
    pub fn set_location(&mut self, location: String<A>) {
        self.location_ = location;
    }

    /// 整张替换头表；`None` 表示没有头。
    pub fn set_headers(&mut self, headers: Option<Headers<A>>) {
        self.headers_ = headers;
    }
}

impl<A> TrMsgPrefix for RequestPrefix<A>
where
    A: AllocatorClone,
{
    type Headers<'f>
        = Headers<A>
    where
        Self: 'f;

    fn headers(&self) -> Option<&Self::Headers<'_>> {
        self.headers_.as_ref()
    }
}

impl<A> TrRequestPrefix for RequestPrefix<A>
where
    A: AllocatorClone,
{
    fn method(&self) -> AccessMethod {
        self.method_
    }

    fn location(&self) -> &str {
        &self.location_
    }
}

/// 回复前缀：`status + headers`。
///
/// 两个部分按这个顺序上线；`headers` 没有内容时写 `nil`。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::Status;
/// use mptp_wire::ResponsePrefix;
/// use std::alloc::Global;
///
/// let mut prefix = ResponsePrefix::new(Status::Ok);
/// prefix
///     .headers_mut(Global)
///     .set_num(
///         abs_mptp::spec::StdHeaderKey::Body_Size,
///         abs_mptp::spec::StdHeaderVal::try_from(12).expect("已登记长度"),
///     );
///
/// assert_eq!(prefix.status(), Status::Ok);
/// ```
pub struct ResponsePrefix<A>
where
    A: AllocatorClone,
{
    /// 状态码。
    pub(crate) status_: Status,

    /// 头表；没有头就是 `None`。
    pub(crate) headers_: Option<Headers<A>>,
}

impl<A> fmt::Debug for ResponsePrefix<A>
where
    A: AllocatorClone,
    HeaderKey<A>: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponsePrefix")
            .field("status", &self.status_)
            .field("headers", &self.headers_)
            .finish()
    }
}

impl<A> PartialEq for ResponsePrefix<A>
where
    A: AllocatorClone,
{
    fn eq(&self, other: &Self) -> bool {
        self.status_ == other.status_ && self.headers_ == other.headers_
    }
}

impl<A> Eq for ResponsePrefix<A> where A: AllocatorClone {}

impl<A> ResponsePrefix<A>
where
    A: AllocatorClone,
{
    /// 由已分配好的两部分构造；供本 crate 的线格式解码使用。
    ///
    /// Build from already allocated parts; used by this crate's wire decoder.
    pub(crate) const fn from_parts_(status: Status, headers: Option<Headers<A>>) -> Self {
        ResponsePrefix {
            status_: status,
            headers_: headers,
        }
    }
}

impl<A> ResponsePrefix<A>
where
    A: AllocatorClone,
{
    /// 构造一条**没有头**的回复前缀。本函数不分配。
    ///
    /// Build a header-less response prefix. This constructor does not allocate.
    pub const fn new(status: Status) -> Self {
        ResponsePrefix {
            status_: status,
            headers_: Option::None,
        }
    }

    /// 由「状态码 + 头表」构造；`headers` 为 `None` 表示没有头表。本函数不分配。
    ///
    /// Build from a status and an already allocated header map; `None` means the message
    /// carries no header map.
    pub const fn with_headers(status: Status, headers: Option<Headers<A>>) -> Self {
        ResponsePrefix {
            status_: status,
            headers_: headers,
        }
    }
}

impl<A> ResponsePrefix<A>
where
    A: AllocatorClone,
{
    /// 本次回复的状态码。
    pub const fn status(&self) -> Status {
        self.status_
    }

    /// 取头表；没有头时返回 `None`。
    pub const fn headers(&self) -> Option<&Headers<A>> {
        self.headers_.as_ref()
    }

    /// 取可变头表；没有头时用调用者给的 `alloc` 现场创建一张空表。
    ///
    /// Borrow the header map mutably, creating an empty one with `alloc` when absent.
    pub fn headers_mut(&mut self, alloc: A) -> &mut Headers<A> {
        self.headers_.get_or_insert_with(|| Headers::new_in(alloc))
    }

    /// 取可变头表；没有头时**不会**自动创建。
    pub fn headers_mut_if_present(&mut self) -> Option<&mut Headers<A>> {
        self.headers_.as_mut()
    }

    /// 整张替换头表；`None` 表示没有头。
    pub fn set_headers(&mut self, headers: Option<Headers<A>>) {
        self.headers_ = headers;
    }

    /// 替换状态码。
    pub fn set_status(&mut self, status: Status) {
        self.status_ = status;
    }
}

impl<A> TrMsgPrefix for ResponsePrefix<A>
where
    A: AllocatorClone,
{
    type Headers<'f>
        = Headers<A>
    where
        Self: 'f;

    fn headers(&self) -> Option<&Self::Headers<'_>> {
        self.headers_.as_ref()
    }
}

impl<A> TrResponsePrefix for ResponsePrefix<A>
where
    A: AllocatorClone,
{
    fn status(&self) -> Status {
        self.status_
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 线上取值 ↔ 本端取值
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把线上的方法位还原成本端的方法值。
const fn method_from_u8_(code: u8) -> Option<AccessMethod> {
    let method = match code {
        0 => AccessMethod::Head,
        0b0000_0001 => AccessMethod::View,
        0b0000_0010 => AccessMethod::Post,
        0b0000_0100 => AccessMethod::Drop,
        0b0001_0000 => AccessMethod::Push,
        0b0010_0000 => AccessMethod::Pull,
        0b0100_0000 => AccessMethod::Call,
        _ => return Option::None,
    };
    Option::Some(method)
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 头表
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 写侧扩展 trait
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 在任意 [`TrBuffWrite`] 上写 MPTP 前缀的扩展方法。
///
/// 扩展点放在**写缓冲**而不是前缀类型上：以后接入 `std::io::Write` 等其它 IO 时，
/// 只需为对应适配器实现本 trait，不需要改 [`TrRequestPrefix`] /
/// [`TrResponsePrefix`]。
///
/// 方法返回的 future 实现 `TrMayCancel`：调用者可以 `.may_cancel_with(token).await`，
/// 也可以直接 `.await`（不带取消令牌）。本 trait 不强制调用者持有取消令牌。
///
/// # Examples
///
/// ```
/// use std::alloc::Global;
///
/// use mptp_wire::x_deps::{
///     abs_buff::TrBuffWrite,
///     abs_cancel::{NonCancellableToken, TrMayCancel},
///     abs_mptp::spec::access_method::AccessMethod,
/// };
/// use mptp_wire::{RequestPrefix, XtWritePrefixAsync};
///
/// async fn demo(tx: &mut impl TrBuffWrite<u8>) {
///     let prefix = RequestPrefix::new_in(AccessMethod::View, "/x", Global);
///     tx.write_request_prefix_async(&prefix)
///         .may_cancel_with(NonCancellableToken::new())
///         .await
///         .expect("请求前缀应当写出");
/// }
/// ```
pub trait XtWritePrefixAsync: TrBuffWrite<u8> + Sized {
    /// 按 `access_method → location → headers` 写出请求前缀。
    ///
    /// # Errors
    ///
    /// future 以 [`MessagingError`] 报告编码 / 写子流失败；取消通过
    /// `may_cancel_with` 接入。
    fn write_request_prefix_async<'f, P>(
        &'f mut self,
        prefix: &'f P,
    ) -> WriteRequestPrefixAsync<'f, 'f, P, Self>
    where
        P: 'f + TrRequestPrefix;

    /// 按 `status → headers` 写出回复前缀。
    ///
    /// # Errors
    ///
    /// 同 [`XtWritePrefixAsync::write_request_prefix_async`]。
    fn write_response_prefix_async<'f, P>(
        &'f mut self,
        prefix: &'f P,
    ) -> WriteResponsePrefixAsync<'f, 'f, P, Self>
    where
        P: 'f + TrResponsePrefix;
}

impl<W> XtWritePrefixAsync for W
where
    W: TrBuffWrite<u8> + Sized,
{
    fn write_request_prefix_async<'f, P>(
        &'f mut self,
        prefix: &'f P,
    ) -> WriteRequestPrefixAsync<'f, 'f, P, Self>
    where
        P: 'f + TrRequestPrefix,
    {
        WriteRequestPrefixAsync::new(prefix, self)
    }

    fn write_response_prefix_async<'f, P>(
        &'f mut self,
        prefix: &'f P,
    ) -> WriteResponsePrefixAsync<'f, 'f, P, Self>
    where
        P: 'f + TrResponsePrefix,
    {
        WriteResponsePrefixAsync::new(prefix, self)
    }
}

/// 在任意 [`TrBuffRead`] 上读 MPTP 前缀的扩展方法。
///
/// `*_borrowed_async` 返回 allocator 为 `&'alloc A` 的前缀，不能活过 `arena`；
/// `*_owned_async` 返回**拥有** allocator `A` 的前缀。两者都产出具体的
/// [`RequestPrefix`] / [`ResponsePrefix`]。
///
/// 返回的 future 同样实现 `TrMayCancel`：是否接入取消令牌由调用者决定。
///
/// # Examples
///
/// ```
/// use std::alloc::Global;
///
/// use mptp_wire::x_deps::abs_buff::SliceBuffRead;
/// use mptp_wire::{RequestPrefix, XtReadPrefixAsync};
///
/// async fn demo(bytes: &[u8]) {
///     let mut rx = SliceBuffRead::new(bytes);
///     let prefix: RequestPrefix<&Global> = rx
///         .read_request_borrowed_async(&Global)
///         .await
///         .expect("请求前缀应当解出");
///     let _ = prefix.location();
/// }
/// ```
pub trait XtReadPrefixAsync: TrBuffRead<u8> + Sized {
    /// 读请求前缀；返回 allocator 为 `&'alloc A` 的前缀。
    fn read_request_borrowed_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadRequestPrefixInAsync<'f, 'alloc, 'f, Self, A>
    where
        A: Allocator + 'alloc,
        'alloc: 'f;

    /// 读请求前缀；返回**拥有** allocator `A` 的前缀。
    fn read_request_owned_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadRequestPrefixWithAsync<'f, 'alloc, 'f, Self, A>
    where
        A: AllocatorClone + 'alloc + 'f,
        'alloc: 'f;

    /// 读回复前缀；返回 allocator 为 `&'alloc A` 的前缀。
    fn read_response_borrowed_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadResponsePrefixInAsync<'f, 'alloc, 'f, Self, A>
    where
        A: Allocator + 'alloc,
        'alloc: 'f;

    /// 读回复前缀；返回**拥有** allocator `A` 的前缀。
    fn read_response_owned_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadResponsePrefixWithAsync<'f, 'alloc, 'f, Self, A>
    where
        A: AllocatorClone + 'alloc + 'f,
        'alloc: 'f;
}

impl<R> XtReadPrefixAsync for R
where
    R: TrBuffRead<u8> + Sized,
{
    fn read_request_borrowed_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadRequestPrefixInAsync<'f, 'alloc, 'f, Self, A>
    where
        A: Allocator + 'alloc,
        'alloc: 'f,
    {
        ReadRequestPrefixInAsync::new(self, arena)
    }

    fn read_request_owned_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadRequestPrefixWithAsync<'f, 'alloc, 'f, Self, A>
    where
        A: AllocatorClone + 'alloc + 'f,
        'alloc: 'f,
    {
        ReadRequestPrefixWithAsync::new(self, arena)
    }

    fn read_response_borrowed_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadResponsePrefixInAsync<'f, 'alloc, 'f, Self, A>
    where
        A: Allocator + 'alloc,
        'alloc: 'f,
    {
        ReadResponsePrefixInAsync::new(self, arena)
    }

    fn read_response_owned_async<'f, 'alloc, A>(
        &'f mut self,
        arena: &'alloc A,
    ) -> ReadResponsePrefixWithAsync<'f, 'alloc, 'f, Self, A>
    where
        A: AllocatorClone + 'alloc + 'f,
        'alloc: 'f,
    {
        ReadResponsePrefixWithAsync::new(self, arena)
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 请求前缀
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把请求前缀按 `access_method → location → headers` 写出去。
///
/// 返回的 future 在 `.may_cancel_with(token)` 之后才携带取消令牌。
///
/// # Errors
///
/// 编码失败、写子流失败，或等待期间被取消时返回 [`MessagingError`]。
pub fn write_request_prefix_async<'f, A, W>(
    prefix: &'f RequestPrefix<A>,
    tx: &'f mut W,
) -> WriteRequestPrefixAsync<'f, 'f, RequestPrefix<A>, W>
where
    A: AllocatorClone,
    W: 'f + TrBuffWrite<u8>,
{
    tx.write_request_prefix_async(prefix)
}

/// [`write_request_prefix_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(WriteRequestPrefix, pub, new(pub(crate)))]
async fn write_request_prefix_async_<'f, P, W, K>(
    prefix: &'f P,
    tx: &'f mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    P: TrRequestPrefix,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    let method_code = prefix.method() as u8;
    let location = prefix.location();
    encode_value_async_(tx, &method_code, cancel.child_token()).await?;
    encode_value_async_(tx, &location, cancel.child_token()).await?;
    match prefix.headers() {
        Option::Some(headers) => {
            write_headers_async_(headers, tx, cancel).await?;
        }
        Option::None => {
            write_all_async_(tx, &[K_MP_NIL], cancel).await?;
        }
    }
    Result::Ok(())
}

/// 从接收半边解出一个请求前缀，所有堆内存都由 `arena` 分配。
///
/// 返回的前缀 allocator 是 `&'alloc A`，因此它不能活过 `arena`。
///
/// # Errors
///
/// 报文不是合法编码、方法位不可识别、对端提前关闭，或读子流失败时返回错误。
pub fn read_request_prefix_in_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadRequestPrefixInAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: Allocator + 'alloc,
    'alloc: 'f,
{
    rx.read_request_borrowed_async(arena)
}

/// [`read_request_prefix_in_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadRequestPrefixIn, pub, new(pub(crate)))]
async fn read_request_prefix_in_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<RequestPrefix<&'alloc A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: Allocator + 'alloc,
    K: TrCancellationToken,
{
    let method_ = read_method_async_(rx, cancel.child_token()).await?;
    let location_ = decode_value_async_(
        rx,
        <abs_str::String<&'alloc A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            arena,
        )),
        cancel.child_token(),
    )
    .await?;
    let headers_ = read_headers_async_(rx, &arena, cancel).await?;
    Result::Ok(RequestPrefix::from_parts_(method_, location_, headers_))
}

/// 从接收半边解出一个请求前缀，所有堆内存都由 `arena` 分配，但返回**拥有** allocator
/// `A` 的前缀。
///
/// # Errors
///
/// 同 [`read_request_prefix_in_async`]。
pub fn read_request_prefix_with_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadRequestPrefixWithAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
{
    rx.read_request_owned_async(arena)
}

/// [`read_request_prefix_with_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadRequestPrefixWith, pub, new(pub(crate)))]
async fn read_request_prefix_with_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<RequestPrefix<A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
    'alloc: 'f,
    K: TrCancellationToken,
{
    let method_ = read_method_async_(rx, cancel.child_token()).await?;
    let location_ = decode_value_async_(
        rx,
        <abs_str::String<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            arena.clone(),
        )),
        cancel.child_token(),
    )
    .await?;
    let headers_ = read_headers_async_(rx, arena, cancel).await?;
    Result::Ok(RequestPrefix::from_parts_(method_, location_, headers_))
}

/// 读访问方法位并还原成 [`AccessMethod`]。
async fn read_method_async_<R, K>(rx: &mut R, cancel: K) -> Result<AccessMethod, MessagingError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let code = decode_value_async_(
        rx,
        <u8 as TrDecode>::decoder_with_ctx(DecodeCtx::value(format_config_().message, Global)),
        cancel,
    )
    .await?;
    method_from_u8_(code).ok_or(MessagingError::UnknownMethod { code })
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 回复前缀
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把回复前缀按 `status → headers` 写出去。
///
/// # Errors
///
/// 编码失败、写子流失败，或等待期间被取消时返回 [`MessagingError`]。
pub fn write_response_prefix_async<'f, A, W>(
    prefix: &'f ResponsePrefix<A>,
    tx: &'f mut W,
) -> WriteResponsePrefixAsync<'f, 'f, ResponsePrefix<A>, W>
where
    A: AllocatorClone,
    W: 'f + TrBuffWrite<u8>,
{
    tx.write_response_prefix_async(prefix)
}

/// [`write_response_prefix_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(WriteResponsePrefix, pub, new(pub(crate)))]
async fn write_response_prefix_async_<'f, P, W, K>(
    prefix: &'f P,
    tx: &'f mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    P: TrResponsePrefix,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    let status_code = prefix.status().inner();
    encode_value_async_(tx, &status_code, cancel.child_token()).await?;
    match prefix.headers() {
        Option::Some(headers) => {
            write_headers_async_(headers, tx, cancel).await?;
        }
        Option::None => {
            write_all_async_(tx, &[K_MP_NIL], cancel).await?;
        }
    }
    Result::Ok(())
}

/// 从接收半边解出一个回复前缀，所有堆内存都由 `arena` 分配。
///
/// # Errors
///
/// 报文不是合法编码、对端提前关闭，或读子流失败时返回错误。
pub fn read_response_prefix_in_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadResponsePrefixInAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: Allocator + 'alloc,
    'alloc: 'f,
{
    rx.read_response_borrowed_async(arena)
}

/// [`read_response_prefix_in_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadResponsePrefixIn, pub, new(pub(crate)))]
async fn read_response_prefix_in_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<ResponsePrefix<&'alloc A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: Allocator + 'alloc,
    K: TrCancellationToken,
{
    let code = decode_value_async_(
        rx,
        <u16 as TrDecode>::decoder_with_ctx(DecodeCtx::value(format_config_().message, Global)),
        cancel.child_token(),
    )
    .await?;
    let status_ = Status::new(code);
    let headers_ = read_headers_async_(rx, &arena, cancel).await?;
    Result::Ok(ResponsePrefix::from_parts_(status_, headers_))
}

/// 从接收半边解出一个回复前缀，所有堆内存都由 `arena` 分配，但返回**拥有** allocator
/// `A` 的前缀。
///
/// # Errors
///
/// 同 [`read_response_prefix_in_async`]。
pub fn read_response_prefix_with_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadResponsePrefixWithAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
{
    rx.read_response_owned_async(arena)
}

/// [`read_response_prefix_with_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadResponsePrefixWith, pub, new(pub(crate)))]
async fn read_response_prefix_with_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<ResponsePrefix<A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
    'alloc: 'f,
    K: TrCancellationToken,
{
    let code = decode_value_async_(
        rx,
        <u16 as TrDecode>::decoder_with_ctx(DecodeCtx::value(format_config_().message, Global)),
        cancel.child_token(),
    )
    .await?;
    let status_ = Status::new(code);
    let headers_ = read_headers_async_(rx, arena, cancel).await?;
    Result::Ok(ResponsePrefix::from_parts_(status_, headers_))
}

#[cfg(test)]
mod tests_ {
    //! 前缀类型与线格式入口的测试。
    //!
    //! Prefix construction and wire-format entry-point tests.

    //! 四个线格式入口的往返、字节顺序与「不碰体」性质。
    //!
    //! Round-trip, wire order and the "never touch the body" property of the four entry
    //! points.

    use alloc::{alloc::Global, string::String};

    use abs_buff::{
        SliceBuffRead, SliceBuffWrite,
        buffer::{TrConsumerState, TrProducerState},
    };
    use abs_cancel::{NonCancellableToken, TrMayCancel};
    use abs_mptp::messaging::{
        RequestReplayability, TrMsgPrefix, TrRequestPrefix, TrResponsePrefix,
    };
    use abs_mptp::spec::{StdHeaderKey, StdHeaderVal};

    use super::*;
    use crate::{HeaderKey, Headers, U16OrStr, headers_::HeaderVal};

    /// 测试用：从已登记的裸 `u16` 构造 `HeaderVal`（未登记则 panic）。
    /// Test helper: build `HeaderVal` from a registered raw `u16` (panics otherwise).
    fn num_val_(num: u16) -> HeaderVal<Global> {
        HeaderVal::try_from(num).expect("测试头值必须已登记进白名单")
    }

    /// 测试用：从已登记的裸 `u16` 构造 `StdHeaderVal`（未登记则 panic）。
    /// Test helper: build `StdHeaderVal` from a registered raw `u16` (panics otherwise).
    fn std_val_(num: u16) -> StdHeaderVal {
        StdHeaderVal::try_from(num).expect("测试头值必须已登记进白名单")
    }

    /// 立即完成的测试执行器：所有操作都是纯内存的，会一直 `Ready`。
    fn block_on_<TyFut>(future: TyFut) -> TyFut::Output
    where
        TyFut: core::future::Future,
    {
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        let mut future = core::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut cx) {
                core::task::Poll::Ready(output) => return output,
                core::task::Poll::Pending => core::hint::spin_loop(),
            }
        }
    }

    /// 测试请求前缀的线上字节就是「方法 → 位置 → 头」三个连续值。
    /// Test that a request prefix is exactly three consecutive values in wire order.
    ///
    /// - 手段：以 `View` + `"/x"` + 无头编码，读出被写走的字节。
    /// - 判断：字节为 `01 a2 2f 78 c0`。
    ///
    /// - Means: encode `View` + `"/x"` + no headers and read back the written bytes.
    /// - Verdict: `01 a2 2f 78 c0`.
    #[test]
    fn request_prefix_wire_order_() {
        let prefix = RequestPrefix::new_in(AccessMethod::View, "/x", Global);
        let mut storage = [0u8; 32usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        assert_eq!(&storage[..written], &[0x01, 0xa2, b'/', b'x', 0xc0]);
    }

    /// 测试请求前缀（含数字头、字符串键与对象值）的往返。
    /// Test the request-prefix round-trip with numeric headers, a textual key and an
    /// object value.
    ///
    /// - 手段：构造带 `Body_Size`、`Body_Type`、字符串键与对象值的请求前缀，编码后再解码。
    /// - 判断：方法、位置、长度头、数字头与对象头的 `type_id` / 载荷全部一致。
    ///
    /// - Means: build a request prefix with `Body_Size`, `Body_Type`, a textual key and an
    ///   object value, encode and decode it.
    /// - Verdict: method, location, size header, numeric header and object payload all match.
    #[test]
    fn request_prefix_roundtrip_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/api/goods", Global);
        {
            let headers = prefix.headers_mut(Global);
            headers.set_num(StdHeaderKey::Body_Size, std_val_(12u16));
            headers.set_num(StdHeaderKey::Body_Type, std_val_(1u16));
            headers.set(
                HeaderKey::from_text("x-custom", Global),
                HeaderVal::from_bytes(0x1234u32, b"v", Global),
            );
        }

        let mut storage = [0u8; 256usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: RequestPrefix<Global> = block_on_(
            read_request_prefix_with_async(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀解码应当成功");
        assert_eq!(decoded.method(), AccessMethod::Call);
        assert_eq!(decoded.location(), "/api/goods");
        let headers = decoded.headers().expect("应该有头表");
        assert_eq!(headers.body_size(), Option::Some(12usize));
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Body_Type),
            Option::Some(&num_val_(1u16))
        );
        let custom = headers
            .try_get(HeaderKey::from_text("x-custom", Global))
            .expect("字符串键应当往返");
        assert_eq!(custom.type_id(), Option::Some(0x1234u32));
        assert_eq!(custom.data(), Option::Some(&b"v"[..]));
        assert_eq!(src.consumer_state(), Option::Some((0usize, true)));
    }

    /// 测试回复前缀的线上字节就是「状态 → 头」两个连续值。
    /// Test that a response prefix is exactly two consecutive values in wire order.
    ///
    /// - 手段：以 `Status::Ok` + 无头编码，读出字节。
    /// - 判断：字节为 `cc c8 c0`。
    ///
    /// - Means: encode `Status::Ok` + no headers and read back the bytes.
    /// - Verdict: `cc c8 c0`.
    #[test]
    fn response_prefix_wire_order_() {
        let prefix: ResponsePrefix<Global> = ResponsePrefix::new(Status::Ok);
        let mut storage = [0u8; 16usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_response_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("回复前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        assert_eq!(&storage[..written], &[0xcc, 0xc8, 0xc0]);
    }

    /// 测试回复前缀带数字头的往返。
    /// Test the response-prefix round-trip with numeric headers.
    ///
    /// - 手段：`Status::new(200)` + `Body_Size: 3`，编码后用 `_in_` 入口解码。
    /// - 判断：状态、长度头一致，且 arena 借用形式的 allocator 是 `&Global`。
    ///
    /// - Means: encode `Status::new(200)` + `Body_Size: 3` and decode through the `_in_`
    ///   entry.
    /// - Verdict: status and size match, with `&Global` as the prefix allocator.
    #[test]
    fn response_prefix_roundtrip_() {
        let mut prefix: ResponsePrefix<Global> = ResponsePrefix::new(Status::new(200));
        prefix
            .headers_mut(Global)
            .set_num(StdHeaderKey::Body_Size, std_val_(3u16));
        let mut storage = [0u8; 64usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_response_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("回复前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: ResponsePrefix<&Global> = block_on_(
            read_response_prefix_in_async(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("回复前缀解码应当成功");
        assert_eq!(decoded.status().inner(), 200u16);
        assert_eq!(
            decoded.headers().and_then(Headers::body_size),
            Option::Some(3usize)
        );
    }

    /// 测试未知方法位报 `UnknownMethod`，且保留下原始数值。
    /// Test that an unknown method bit reports `UnknownMethod` with the raw value.
    ///
    /// - 手段：把 `0x7f` 作为方法位（后跟空位置与 `nil` 头）喂给请求前缀解码。
    /// - 判断：错误是 `UnknownMethod { code: 0x7f }`。
    ///
    /// - Means: feed `0x7f` as the method bit (followed by an empty location and a nil
    ///   header map) to the request-prefix decoder.
    /// - Verdict: the error is `UnknownMethod { code: 0x7f }`.
    #[test]
    fn unknown_method_is_reported_() {
        let bytes = [0x7fu8, 0xa0u8, 0xc0u8];
        let mut src = SliceBuffRead::new(&bytes[..]);
        let result = block_on_(
            read_request_prefix_with_async::<_, Global>(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        );
        assert!(matches!(
            result,
            Result::Err(MessagingError::UnknownMethod { code: 0x7f })
        ));
    }

    /// 验证公开请求前缀入口写出的 `U16OrStr` 头键也没有变体 tag。
    /// Verify the public request-prefix entry also writes a tagless `U16OrStr`
    /// header key.
    ///
    /// - 目标 / Goal：端到端（`write_request_prefix_async`）写出的自定义数字头键
    ///   是裸 MP 整数，而不是 `[tag, key]` / `{tag: key}`。
    ///   / End to end (`write_request_prefix_async`) a custom numeric header key is
    ///   a bare MP integer, not `[tag, key]` / `{tag: key}`.
    /// - 手段 / Method：`Call` + `"/x"` + 自定义键 `0x1234`（值 7），断言整个前缀
    ///   字节为 `40 a2 2f 78 81 cd 12 34 07`。
    ///   / `Call` + `"/x"` + custom key `0x1234` (value 7) and assert the whole
    ///   prefix bytes are `40 a2 2f 78 81 cd 12 34 07`.
    /// - 判定 / Criteria：逐字节相等；多写一个 tag 会让长度和内容都不符。
    ///   / Byte-for-byte equality; an extra tag would change both length and
    ///   content.
    #[test]
    fn request_prefix_custom_header_key_has_no_tag_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/x", Global);
        prefix.headers_mut(Global).set(
            U16OrStr::try_from(0x1234u16).expect("0x1234 已登记"),
            num_val_(7u16),
        );
        let mut storage = [0u8; 32usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        assert_eq!(
            &storage[..written],
            &[0x40, 0xa2, 0x2f, 0x78, 0x81, 0xcd, 0x12, 0x34, 0x07],
            "自定义头键应是裸 MP 整数"
        );
    }

    /// 验证请求前缀不会被当成一个 MessagePack 容器接受。
    /// Verify that a request prefix wrapped in a MessagePack container is rejected.
    ///
    /// - 目标 / Goal：线上前缀必须是三个**连续顶层值**；`[method, location, headers]`
    ///   这样的 `fixarray(3)` 不是合法前缀。
    /// - 手段 / Method：把同一组字段包成 `fixarray(3)`（首字节 `0x93`）后喂给
    ///   `read_request_prefix_with_async`。
    /// - 判定 / Criteria：解码返回 [`MessagingError::Decode`]，而不是把 `0x93` 当成方法位。
    ///
    /// - Goal: a wire prefix is exactly three **consecutive top-level values**; a
    ///   `fixarray(3)` of `[method, location, headers]` is not a valid prefix.
    /// - Method: wrap the same fields in `fixarray(3)` (first byte `0x93`) and feed it to
    ///   `read_request_prefix_with_async`.
    /// - Criteria: decoding returns [`MessagingError::Decode`] instead of treating `0x93`
    ///   as the method byte.
    #[test]
    fn request_prefix_rejects_container_wrapping_() {
        let bytes = [0x93u8, 0x01, 0xa2, b'/', b'x', 0xc0];
        let mut src = SliceBuffRead::new(&bytes[..]);
        let result = block_on_(
            read_request_prefix_with_async::<_, Global>(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        );
        assert!(matches!(result, Result::Err(MessagingError::Decode(_))));
    }

    /// 测试默认重放声明只放行 Head/View，覆盖声明可以把幂等 Call 纳入恢复。
    /// Test that the default replayability hint allows only Head/View and an override can
    /// opt an idempotent Call in.
    ///
    /// - 手段：对 `RequestPrefix` 的七种方法读取默认 `replayability`，再构造一个覆盖
    ///   `Call -> Replayable` 的自定义前缀。
    /// - 判断：只有 Head/View 默认是 `Replayable`；其余默认是 `NonReplayable`；覆盖前缀
    ///   返回 `Replayable`。
    ///
    /// - Means: read the default `replayability` for every `RequestPrefix` method, then
    ///   build a custom prefix overriding `Call -> Replayable`.
    /// - Verdict: only Head/View are `Replayable` by default; the others are
    ///   `NonReplayable`; the overriding prefix returns `Replayable`.
    #[test]
    fn replayability_hint_defaults_and_override_() {
        for (method, expected) in [
            (AccessMethod::Head, RequestReplayability::Replayable),
            (AccessMethod::View, RequestReplayability::Replayable),
            (AccessMethod::Post, RequestReplayability::NonReplayable),
            (AccessMethod::Drop, RequestReplayability::NonReplayable),
            (AccessMethod::Push, RequestReplayability::NonReplayable),
            (AccessMethod::Pull, RequestReplayability::NonReplayable),
            (AccessMethod::Call, RequestReplayability::NonReplayable),
        ] {
            let prefix = RequestPrefix::new_in(method, "/", Global);
            assert_eq!(prefix.replayability(), expected, "{method:?}");
        }

        struct ReplayableCallPrefix;

        impl TrMsgPrefix for ReplayableCallPrefix {
            type Headers<'f> = Headers<Global>;

            fn headers(&self) -> Option<&Self::Headers<'_>> {
                Option::None
            }
        }

        impl TrRequestPrefix for ReplayableCallPrefix {
            fn method(&self) -> AccessMethod {
                AccessMethod::Call
            }

            fn location(&self) -> &str {
                "/rpc"
            }

            fn replayability(&self) -> RequestReplayability {
                RequestReplayability::Replayable
            }
        }

        assert_eq!(
            ReplayableCallPrefix.replayability(),
            RequestReplayability::Replayable
        );
    }

    /// 自定义请求前缀：只实现 `TrMsgPrefix` / `TrRequestPrefix`，用于验证写侧扩展。
    /// A custom request prefix implementing only `TrMsgPrefix` / `TrRequestPrefix`.
    struct CustomRequestPrefix {
        method_: AccessMethod,
        location_: String,
        headers_: Option<Headers<Global>>,
    }

    impl TrMsgPrefix for CustomRequestPrefix {
        type Headers<'f> = Headers<Global>;

        fn headers(&self) -> Option<&Self::Headers<'_>> {
            self.headers_.as_ref()
        }
    }

    impl TrRequestPrefix for CustomRequestPrefix {
        fn method(&self) -> AccessMethod {
            self.method_
        }

        fn location(&self) -> &str {
            self.location_.as_str()
        }
    }

    /// 自定义回复前缀。
    /// A custom response prefix.
    struct CustomResponsePrefix {
        status_: Status,
        headers_: Option<Headers<Global>>,
    }

    impl TrMsgPrefix for CustomResponsePrefix {
        type Headers<'f> = Headers<Global>;

        fn headers(&self) -> Option<&Self::Headers<'_>> {
            self.headers_.as_ref()
        }
    }

    impl TrResponsePrefix for CustomResponsePrefix {
        fn status(&self) -> Status {
            self.status_
        }
    }

    /// 验证写侧扩展 trait 对任意 `TrRequestPrefix` 生效，且字节与本 crate 的具体类型一致。
    /// Test that the write extension works for any `TrRequestPrefix` and emits the same
    /// bytes as the concrete type.
    ///
    /// - 手段 / Means：构造字段相同的 `RequestPrefix` 与自定义前缀（含数字头），分别写出。
    /// - 判断 / Verdict：两者的字节序列完全一致。
    #[test]
    fn write_extension_writes_custom_request_prefix_() {
        let mut concrete = RequestPrefix::new_in(AccessMethod::Call, "/x", Global);
        concrete.headers_mut(Global).set(
            U16OrStr::try_from(0x1234u16).expect("0x1234 已登记"),
            num_val_(7u16),
        );
        let mut headers = Headers::<Global>::new_in(Global);
        headers.set(
            U16OrStr::try_from(0x1234u16).expect("0x1234 已登记"),
            num_val_(7u16),
        );
        let custom = CustomRequestPrefix {
            method_: AccessMethod::Call,
            location_: String::from("/x"),
            headers_: Option::Some(headers),
        };

        let mut concrete_bytes = [0u8; 64usize];
        let mut concrete_sink = SliceBuffWrite::new(concrete_bytes.as_mut_slice());
        block_on_(
            write_request_prefix_async(&concrete, &mut concrete_sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("具体请求前缀编码应当成功");
        let left = concrete_sink.producer_state().expect("切片设备恒有状态").0;
        let written = concrete_bytes.len() - left;

        let mut custom_bytes = [0u8; 64usize];
        let mut custom_sink = SliceBuffWrite::new(custom_bytes.as_mut_slice());
        block_on_(
            custom_sink
                .write_request_prefix_async(&custom)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("自定义请求前缀编码应当成功");
        let left = custom_sink.producer_state().expect("切片设备恒有状态").0;
        let written_custom = custom_bytes.len() - left;

        assert_eq!(
            &concrete_bytes[..written],
            &custom_bytes[..written_custom],
            "扩展 trait 与具体类型的字节必须一致"
        );
    }

    /// 验证写侧扩展 trait 对任意 `TrResponsePrefix` 生效（含无头 `nil` 分支）。
    /// Test that the write extension works for any `TrResponsePrefix`, including the
    /// header-less `nil` branch.
    ///
    /// - 手段 / Means：构造字段相同的 `ResponsePrefix` 与自定义前缀（都无头），分别写出。
    /// - 判断 / Verdict：两者的字节序列完全一致。
    #[test]
    fn write_extension_writes_custom_response_prefix_() {
        let concrete: ResponsePrefix<Global> = ResponsePrefix::new(Status::Ok);
        let custom = CustomResponsePrefix {
            status_: Status::Ok,
            headers_: Option::None,
        };

        let mut concrete_bytes = [0u8; 16usize];
        let mut concrete_sink = SliceBuffWrite::new(concrete_bytes.as_mut_slice());
        block_on_(
            write_response_prefix_async(&concrete, &mut concrete_sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("具体回复前缀编码应当成功");
        let left = concrete_sink.producer_state().expect("切片设备恒有状态").0;
        let written = concrete_bytes.len() - left;

        let mut custom_bytes = [0u8; 16usize];
        let mut custom_sink = SliceBuffWrite::new(custom_bytes.as_mut_slice());
        block_on_(
            custom_sink
                .write_response_prefix_async(&custom)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("自定义回复前缀编码应当成功");
        let left = custom_sink.producer_state().expect("切片设备恒有状态").0;
        let written_custom = custom_bytes.len() - left;

        assert_eq!(
            &concrete_bytes[..written],
            &custom_bytes[..written_custom],
            "扩展 trait 与具体类型的字节必须一致"
        );
    }

    /// 测试 `RequestPrefix::new_in` 分配位置，`headers_mut` 才创建头表。
    /// Test that `RequestPrefix::new_in` allocates the location and `headers_mut` creates
    /// the header map only on demand.
    ///
    /// - 手段 / Means: 用 `Global` 构造请求前缀，先查头表，再调用 `headers_mut` 写入
    ///   `Body_Size`。
    /// - 判定 / Verdict: 构造后 `headers()` 为 `None`；写入后头表存在且 `body_size()` 为
    ///   `Some(7)`。
    #[test]
    fn request_prefix_allocates_location_and_headers_on_demand_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::View, "/x", Global);
        assert_eq!(prefix.location(), "/x");
        assert!(prefix.headers().is_none());

        prefix
            .headers_mut(Global)
            .set_num(StdHeaderKey::Body_Size, std_val_(7u16));

        assert_eq!(
            prefix.headers().and_then(Headers::body_size),
            Option::Some(7usize)
        );
    }

    /// 测试 `ResponsePrefix::new` 不创建头表，`headers_mut` 才创建。
    /// Test that `ResponsePrefix::new` leaves the header map absent until `headers_mut` is
    /// called.
    ///
    /// - 手段 / Means: 构造无头回复前缀，先查头表，再调用 `headers_mut` 写入
    ///   `Body_Size`。
    /// - 判定 / Verdict: 构造后 `headers()` 为 `None`；写入后头表存在且 `body_size()` 为
    ///   `Some(8)`。
    #[test]
    fn response_prefix_headers_created_on_demand_() {
        let mut prefix = ResponsePrefix::new(Status::Ok);
        assert!(prefix.headers().is_none());

        prefix
            .headers_mut(Global)
            .set_num(StdHeaderKey::Body_Size, std_val_(8u16));

        assert_eq!(
            prefix.headers().and_then(Headers::body_size),
            Option::Some(8usize)
        );
    }

    /// 验证读侧扩展方法能从任意 `TrBuffRead` 解出具体的 `RequestPrefix`。
    /// Test that the read extension decodes a concrete `RequestPrefix` from any
    /// `TrBuffRead`.
    ///
    /// - 手段 / Means：先用公开写入口编码一个请求前缀，再用 `read_request_owned_async`
    ///   解码。
    /// - 判断 / Verdict：方法、位置与头表都一致。
    #[test]
    fn buff_read_extension_reads_request_prefix_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/x", Global);
        prefix.headers_mut(Global).set(
            U16OrStr::try_from(0x1234u16).expect("0x1234 已登记"),
            num_val_(7u16),
        );
        let mut storage = [0u8; 64usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: RequestPrefix<Global> = block_on_(
            src.read_request_owned_async(&Global)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("读侧扩展应当解出请求前缀");
        assert_eq!(decoded.method(), AccessMethod::Call);
        assert_eq!(decoded.location(), "/x");
        assert_eq!(decoded.headers().and_then(Headers::body_size), Option::None);
    }

    /// 验证读侧扩展的借用形态返回 allocator 为 `&A` 的前缀。
    /// Test that the borrowed read extension returns a prefix whose allocator is `&A`.
    ///
    /// - 手段 / Means：编码 `View + "/y"`，用 `read_request_borrowed_async(&arena)` 解码。
    /// - 判断 / Verdict：得到 `RequestPrefix<&Global>` 且位置一致。
    #[test]
    fn buff_read_extension_reads_borrowed_request_prefix_() {
        let prefix = RequestPrefix::new_in(AccessMethod::View, "/y", Global);
        let mut storage = [0u8; 32usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let arena = Global;
        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: RequestPrefix<&Global> = block_on_(
            src.read_request_borrowed_async(&arena)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("借用形态应当解出请求前缀");
        assert_eq!(decoded.method(), AccessMethod::View);
        assert_eq!(decoded.location(), "/y");
    }

    /// 验证扩展方法不强制调用者传取消令牌：不调用 `may_cancel_with` 也能完成。
    /// Test that the extension does not force a cancellation token: the
    /// `IntoFuture` path completes without `may_cancel_with`.
    ///
    /// - 手段 / Means：编码 `View + "/z"`，解码时直接 `into_future()`。
    /// - 判断 / Verdict：`IntoFuture` 路径成功解出前缀。
    #[test]
    fn buff_read_extension_runs_without_cancel_token_() {
        let prefix = RequestPrefix::new_in(AccessMethod::View, "/z", Global);
        let mut storage = [0u8; 32usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: RequestPrefix<Global> = block_on_(core::future::IntoFuture::into_future(
            src.read_request_owned_async(&Global),
        ))
        .expect("不传取消令牌也应能解出请求前缀");
        assert_eq!(decoded.location(), "/z");
    }
}
