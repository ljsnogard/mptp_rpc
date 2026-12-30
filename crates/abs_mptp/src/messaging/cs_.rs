//! 报文前缀（`cs_`）：请求 / 回复共有的头与体声明，以及两侧各自的补充。
//!
//! 「前缀」指一条报文里**体之前**的那部分：方法 / 位置（请求）或状态（回复），加上头表。
//! 本模块只给出形状，不规定编码：具体类型由使用者的 `client` / `serving` 配置提供。
//!
//! # Message prefixes (`cs_`)
//!
//! The "prefix" is everything before the body: method/location (requests) or status
//! (responses), plus the header map. This module only fixes the shape; the concrete types
//! come from the user's `client` / `serving` configuration.
use abs_smux::x_deps::anylr;
use anylr::EitherOf;
use funty::Fundamental as _;

use crate::{
    spec::{
        self, access_method::AccessMethod,
        StdHeaderKey, StdHeaderVal, TrHeaders, TrNumOrObj,
    },
    x_deps::{abs_smux, funty},
};

/// 报文体按哪种方式传输。
///
/// 判别必须能从**报文头唯一确定**：接收方拿到前缀之后要先知道对方打算怎么发，才能决定
/// 怎么接（见 `messaging::limited` 与 `messaging::chunked`）。
///
/// How a message body is transferred. The decision must be uniquely derivable from the
/// message headers, so the receiver knows how to read the body before touching it.
#[derive(Clone, Copy, Debug)]
pub enum BodyInfo<'a> {
    /// 定长：体的总长已经写在头里（`Body_Size`），恰好这么多字节。
    ///
    /// 默认的 [`TrMsgPrefix::body_info`] 从 `Body_Size` 的数字形态得到长度，并以
    /// [`NumOrStr::Num`] 返回；自行覆盖 `body_info` 的实现如果另外保留了原文，可以返回
    /// [`NumOrStr::Str`]，调用者两种形态都应接受。
    ///
    /// Sized: the total length is already declared in the `Body_Size` header. The default
    /// [`TrMsgPrefix::body_info`] takes the numeric `Body_Size` and returns
    /// [`NumOrStr::Num`]; an implementation that overrides `body_info` and keeps the
    /// original text may return [`NumOrStr::Str`], so callers should accept both forms.
    FixedLength(EitherOf<usize, &'a str>),

    /// 分块：总长不写在头里，由「2 字节长度前缀 + 内容」的块序列给出。
    ///
    /// Chunked: the total length is not declared; it is given by a sequence of
    /// `2-byte length + payload` chunks.
    ChunkedData,

    /// 没有体：一个字节都不收发。
    ///
    /// No body at all: not a single byte is sent or received.
    NilBody,
}

impl<'a> PartialEq for BodyInfo<'a> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ChunkedData, Self::ChunkedData) => true,
            (Self::NilBody, Self::NilBody) => true,
            (Self::FixedLength(EitherOf::Left(lhs)), Self::FixedLength(EitherOf::Left(rhs))) => {
                lhs.eq(rhs)
            }
            (Self::FixedLength(EitherOf::Right(lhs)), Self::FixedLength(EitherOf::Right(rhs))) => {
                lhs.eq(rhs)
            }
            _ => false,
        }
    }
}

impl<'a> Eq for BodyInfo<'a> {}

/// 请求前缀对客户端自动认证恢复的静态可重放声明。
///
/// 它只是客户端安全重放的静态提示；客户端仍会在运行期检查请求体是否完整捕获、
/// 是否已发送请求后缀与尝试预算。
///
/// A static replayability hint for client-side automatic authentication recovery. The
/// client still checks captured request-body completeness, whether a request suffix has
/// already been sent, and the attempt budget at run time.
///
/// # Examples
///
/// ```
/// use abs_mptp::messaging::RequestReplayability;
///
/// assert_ne!(
///     RequestReplayability::Replayable,
///     RequestReplayability::NonReplayable
/// );
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestReplayability {
    /// 幂等、非流式、没有请求后缀的 unary 请求；在运行期条件也满足时允许自动重放。
    Replayable,

    /// 不允许自动重放。
    NonReplayable,
}

/// 请求与回复共有的前缀。
///
/// The part shared by request and response prefixes.
pub trait TrMsgPrefix {
    /// 本前缀携带的头表类型。
    ///
    /// The header-map type carried by this prefix.
    type Headers<'f>: spec::TrHeaders
    where
        Self: 'f;

    /// 取头表；没有头时返回 `None`。
    ///
    /// The header map, or `None` when the message carries no headers.
    fn headers(&self) -> Option<&Self::Headers<'_>>;

    /// 本条报文的体按哪种方式传输。
    ///
    /// 默认实现从标准头 `Body_Size` / `Body_Transfer` 推导：
    ///
    /// - `Body_Size` 是数字形态：`0` 视为 [`BodySize::NilBody`]，否则为
    ///   [`BodySize::FixedLength`]；对象形态不是长度声明，按「没有长度」处理；
    /// - 否则 `Body_Transfer` 取标准值 `Chunked`（`0x20`）时为
    ///   [`BodySize::ChunkedData`]；对象形态不是分块声明；
    /// - 其余情况为 [`BodySize::NilBody`]。
    ///
    /// 通用实现只能从数字形态取长度，因此 [`BodySize::FixedLength`] 总是带
    /// [`NumOrStr::Num`]；需要保留原始文本的实现可以覆盖本方法。
    /// 两个头同时在场属于协议违规，本方法不返回错误，此时优先采用 `Body_Size`。
    ///
    /// How this message's body is transferred. The default implementation derives it from
    /// the standard `Body_Size` / `Body_Transfer` headers. Only the numeric `Body_Size` is a
    /// length declaration; the object form is not. The chunked declaration is the standard
    /// numeric value `0x20`. Implementations that keep the original text may override this
    /// method. When both headers are present (a protocol violation), the default prefers
    /// `Body_Size`.
    fn body_info(&self) -> BodyInfo<'_> {
        let Option::Some(headers) = self.headers() else {
            return BodyInfo::NilBody;
        };

        if let Option::Some(value) = headers.try_get_std_header(StdHeaderKey::Body_Size) {
            let size = match value.try_as_num() {
                Result::Ok(num) => num.as_usize(),
                Result::Err(_) => return BodyInfo::NilBody,
            };
            return if size == 0 {
                BodyInfo::NilBody
            } else {
                BodyInfo::FixedLength(EitherOf::Left(size))
            };
        }

        if let Option::Some(value) = headers.try_get_std_header(StdHeaderKey::Body_Transfer) {
            let chunked = match value.try_as_num() {
                Result::Ok(num) => {
                    let raw: u16 = (*num).into();
                    StdHeaderVal::try_from(raw)
                        .is_ok_and(|code| code == StdHeaderVal::Body_Transfer_Chunked)
                }
                Result::Err(_) => false,
            };
            if chunked {
                return BodyInfo::ChunkedData;
            }
        }

        BodyInfo::NilBody
    }
}

/// 请求前缀：在共有部分之上补出「访问哪个资源、用什么方法」。
///
/// A request prefix: the shared part plus "which resource, by which method".
pub trait TrRequestPrefix
where
    Self: TrMsgPrefix + Sized,
{
    /// 本请求使用的访问方法。
    ///
    /// The access method used by this request.
    fn method(&self) -> AccessMethod;

    /// 访问的资源位置（路径）。
    ///
    /// The location (path) of the accessed resource.
    fn location(&self) -> &str;

    /// 静态可重放声明。
    ///
    /// 默认只把 `Head` / `View` 视为可重放，其余方法保守地禁止自动重放。需要把已确认
    /// 幂等的 unary 操作（例如 RPC 的 `Call`）纳入认证恢复的调用方，可以在自己的请求
    /// 前缀包装类型中覆盖本方法。
    ///
    /// Static replayability hint. The default marks only `Head` / `View` replayable and
    /// conservatively disables automatic replay for other methods. Callers that need an
    /// idempotent unary `Call` to participate in authentication recovery can override this
    /// method in their request-prefix wrapper.
    fn replayability(&self) -> RequestReplayability {
        match self.method() {
            AccessMethod::Head | AccessMethod::View => RequestReplayability::Replayable,
            _ => RequestReplayability::NonReplayable,
        }
    }
}

/// 回复前缀：在共有部分之上补出状态码。
///
/// A response prefix: the shared part plus the status code.
pub trait TrResponsePrefix
where
    Self: TrMsgPrefix + Sized,
{
    /// 本回复的状态码。
    ///
    /// The status code of this response.
    fn status(&self) -> spec::Status;
}
