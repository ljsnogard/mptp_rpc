//! 请求体与请求后缀的通用发送适配。
//!
//! 这些类型只依赖 `abs_mptp` 的会话 trait 与 `abs_buff` 的读写接口，不依赖具体传输。
//!
//! # Examples
//!
//! ```
//! use mptp_request::{NilBody, NoSuffix};
//!
//! let _body = NilBody;
//! let _suffix = NoSuffix;
//! ```

use core::{
    future::{Future, Ready, ready},
    pin::Pin,
    task::{Context, Poll},
};

use abs_buff::{IntoBuffRead, SliceBuffRead, TrBuffRead, buffer::TrConsumerState};
use abs_cancel::TrMayCancel;
use abs_mptp::client::{RoundtripState, TrRoundtripSession, config as client_config};
use mptp_wire::limited::LimitedReader;

/// 没有请求体。
pub struct NilBody;

/// 已经序列化好的定长请求体。
///
/// # Examples
///
/// ```
/// let _ = core::mem::size_of::<mptp_request::BytesBody<'static>>();
/// ```
pub struct BytesBody<'a> {
    /// 体字节读源。
    pub(crate) src_: SliceBuffRead<'a, u8>,
}

/// 定长请求体源。
///
/// # Examples
///
/// ```
/// use abs_buff::{SliceBuffRead, buffer::TrConsumerState};
///
/// fn assert_sized<R>()
/// where
///     R: abs_buff::TrBuffRead<u8> + TrConsumerState + 'static,
/// {
///     let _ = core::mem::size_of::<mptp_request::SizedBody<'static, R>>();
/// }
/// ```
pub struct SizedBody<'a, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    /// 体源；用限长视图包住，超过声明长度的部分不会被读走。
    pub(crate) limited_: LimitedReader<'a, R>,

    /// 声明长度。
    pub(crate) size_: usize,
}

/// 分块请求体源。
///
/// # Examples
///
/// ```
/// use abs_buff::{SliceBuffRead, buffer::TrConsumerState};
///
/// fn assert_chunked<R>()
/// where
///     R: abs_buff::TrBuffRead<u8> + TrConsumerState + 'static,
/// {
///     let _ = core::mem::size_of::<mptp_request::ChunkedBody<'static, R>>();
/// }
/// ```
pub struct ChunkedBody<'a, R> {
    /// 体源。
    pub(crate) src_: &'a mut R,
}

/// 没有请求后缀流。
pub struct NoSuffix;

/// 请求后缀流源。
///
/// # Examples
///
/// ```
/// use abs_buff::{SliceBuffRead, buffer::TrConsumerState};
///
/// fn assert_suffix<R>()
/// where
///     R: abs_buff::TrBuffRead<u8> + TrConsumerState + 'static,
/// {
///     let _ = core::mem::size_of::<mptp_request::Suffix<'static, R>>();
/// }
/// ```
pub struct Suffix<'a, R> {
    /// 后缀源。
    pub(crate) src_: &'a mut R,
}

/// 一个立即就绪、且忽略取消令牌的可取消 future。
///
/// # Examples
///
/// ```
/// use mptp_request::ReadyMayCancel;
///
/// let _future = ReadyMayCancel::new(1usize);
/// ```
pub struct ReadyMayCancel<T> {
    inner_: Ready<T>,
}

impl<T> ReadyMayCancel<T> {
    /// 用 `value` 造一个立即就绪的 future。
    pub fn new(value: T) -> Self {
        ReadyMayCancel {
            inner_: ready(value),
        }
    }
}

impl<T> Future for ReadyMayCancel<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.get_mut().inner_).poll(cx)
    }
}

impl<'a, T: 'a> TrMayCancel<'a> for ReadyMayCancel<T> {
    type MayCancelFuture<'f, C>
        = Self
    where
        'f: 'a,
        Self: 'f,
        C: 'f + abs_cancel::TrCancellationToken;

    type MayCancelOutput = T;

    fn may_cancel_with<C>(self, _cancel: C) -> Self::MayCancelFuture<'a, C>
    where
        C: 'a + abs_cancel::TrCancellationToken,
    {
        self
    }
}

/// 请求体源如何交给任意 [`TrRoundtripSession`]。
///
/// # Examples
///
/// ```
/// use abs_mptp::client::{TrRoundtripSession, config::TrConfig};
/// use mptp_request::TrRequestBodySend;
///
/// fn assert_body_send<'a, C, S, B>()
/// where
///     C: TrConfig,
///     S: TrRoundtripSession<'a, C>,
///     B: TrRequestBodySend<'a, C, S>,
/// {
/// }
/// ```
pub trait TrRequestBodySend<'a, C, S>
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
{
    /// 发送 future 的类型。
    type SendBodyAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<RoundtripState, S::Err>>
    where
        Self: 'f,
        S: 'f,
        S::Err: 'f;

    /// 把请求体写进会话。
    fn send_body_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendBodyAsync<'f>
    where
        S::Err: 'f;
}

/// 请求后缀源如何交给任意 [`TrRoundtripSession`]。
///
/// # Examples
///
/// ```
/// use abs_mptp::client::{TrRoundtripSession, config::TrConfig};
/// use mptp_request::TrRequestSuffixSend;
///
/// fn assert_suffix_send<'a, C, S, B>()
/// where
///     C: TrConfig,
///     S: TrRoundtripSession<'a, C>,
///     B: TrRequestSuffixSend<'a, C, S>,
/// {
/// }
/// ```
pub trait TrRequestSuffixSend<'a, C, S>
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
{
    /// 发送 future 的类型。
    type SendSuffixAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<RoundtripState, S::Err>>
    where
        Self: 'f,
        S: 'f,
        S::Err: 'f;

    /// 把请求后缀写进会话。
    fn send_suffix_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendSuffixAsync<'f>
    where
        S::Err: 'f;
}

impl<'a, C, S> TrRequestBodySend<'a, C, S> for NilBody
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
{
    type SendBodyAsync<'f>
        = ReadyMayCancel<Result<RoundtripState, S::Err>>
    where
        Self: 'f,
        S: 'f,
        S::Err: 'f;

    fn send_body_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendBodyAsync<'f>
    where
        S::Err: 'f,
    {
        ReadyMayCancel::new(Result::Ok(session.state()))
    }
}

impl<'b, 'a, C, S> TrRequestBodySend<'a, C, S> for BytesBody<'b>
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
{
    type SendBodyAsync<'f>
        = S::SendReqBodyAsync<'f, SliceBuffRead<'b, u8>>
    where
        Self: 'f,
        S: 'f,
        'b: 'f,
        S::Err: 'f;

    fn send_body_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendBodyAsync<'f>
    where
        S::Err: 'f,
    {
        session.send_req_body_async(&mut self.src_)
    }
}

impl<'b, 'a, C, S, R> TrRequestBodySend<'a, C, S> for SizedBody<'b, R>
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SendBodyAsync<'f>
        = S::SendReqBodyAsync<'f, LimitedReader<'b, R>>
    where
        Self: 'f,
        S: 'f,
        'b: 'f,
        S::Err: 'f;

    fn send_body_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendBodyAsync<'f>
    where
        S::Err: 'f,
    {
        let _ = self.size_;
        session.send_req_body_async(&mut self.limited_)
    }
}

impl<'b, 'a, C, S, R> TrRequestBodySend<'a, C, S> for ChunkedBody<'b, R>
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SendBodyAsync<'f>
        = S::SendReqBodyAsync<'f, R>
    where
        Self: 'f,
        S: 'f,
        'b: 'f,
        S::Err: 'f;

    fn send_body_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendBodyAsync<'f>
    where
        S::Err: 'f,
    {
        session.send_req_body_async(&mut *self.src_)
    }
}

impl<'a, C, S> TrRequestSuffixSend<'a, C, S> for NoSuffix
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
{
    type SendSuffixAsync<'f>
        = ReadyMayCancel<Result<RoundtripState, S::Err>>
    where
        Self: 'f,
        S: 'f,
        S::Err: 'f;

    fn send_suffix_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendSuffixAsync<'f>
    where
        S::Err: 'f,
    {
        ReadyMayCancel::new(Result::Ok(session.state()))
    }
}

impl<'b, 'a, C, S, R> TrRequestSuffixSend<'a, C, S> for Suffix<'b, R>
where
    C: client_config::TrConfig,
    S: TrRoundtripSession<'a, C>,
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SendSuffixAsync<'f>
        = S::SendReqSuffixAsync<'f, R>
    where
        Self: 'f,
        S: 'f,
        'b: 'f,
        S::Err: 'f;

    fn send_suffix_async<'f>(&'f mut self, session: &'f mut S) -> Self::SendSuffixAsync<'f>
    where
        S::Err: 'f,
    {
        session.send_req_suffix_async(&mut *self.src_)
    }
}

/// 为 `BytesBody` 构造一个读源；仅供本 crate 的 builder 使用。
pub(crate) fn bytes_body_<'a>(bytes: &'a [u8]) -> BytesBody<'a> {
    BytesBody {
        src_: bytes.into_buff_read(),
    }
}

/// 为 `SizedBody` 构造一个限长读源；仅供本 crate 的 builder 使用。
pub(crate) fn sized_body_<'a, R>(src: &'a mut R, size: usize) -> SizedBody<'a, R>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    SizedBody {
        limited_: LimitedReader::new(src, size),
        size_: size,
    }
}

/// 为 `ChunkedBody` 构造一个读源；仅供本 crate 的 builder 使用。
pub(crate) fn chunked_body_<'a, R>(src: &'a mut R) -> ChunkedBody<'a, R> {
    ChunkedBody { src_: src }
}

/// 为 `Suffix` 构造一个读源；仅供本 crate 的 builder 使用。
pub(crate) fn suffix_<'a, R>(src: &'a mut R) -> Suffix<'a, R> {
    Suffix { src_: src }
}
