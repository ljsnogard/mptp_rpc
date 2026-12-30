//! 七种 AccessMethod 的标准客户端入口：方法糖 + 统一 `RequestBuilder` / `Response`。
//!
//! 方法糖只提供**可发现的入口**与默认语义；实际有无体仍由 [`Body_Size`] /
//! [`Body_Transfer`] 两个标准头唯一决定。需要完全自定义前缀时用
//! [`MptpClient::request_prefix`](super::MptpClient::request_prefix)，或退回
//! [`MptpClient::request_async`](super::MptpClient::request_async)。
//!
//! # builder 的职责到此为止
//!
//! [`RequestBuilder`] 只构造**请求体之前的内容**：方法、位置、头表，以及体 / 后缀的
//! **声明**（`body_bytes` / `body_sized` / `body_chunked` / `suffix` 写头并记录来源）。
//! 真正把体与后缀搬运上线的是 [`MptpSession`]（见 [`super::session`]）；builder 在
//! `send_async` 时把 per-request arena 一并交给会话，之后不再参与。
//!
//! # `method_`: the standard client entries for the seven methods
//!
//! The sugar only provides discoverable entry points and defaults; the actual body
//! still follows the `Body_Size` / `Body_Transfer` headers. `request_prefix` and the
//! original `request_async` remain the escape hatches. The builder stops at the prefix:
//! transferring the body and the suffix stream is the session's job.

use core::alloc::AllocatorClone;

use abs_buff::{IntoBuffRead, TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    client::TrRoundtripSession,
    spec::{StdHeaderKey, StdHeaderVal},
};

use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_wire::{
    HeaderKey, HeaderVal, RequestPrefix, ResponsePrefix,
    limited::LimitedReader,
};

use super::{
    client_::{DefaultBump, MptpClient},
    config::{ChannelRx, Dock, TrConfig},
    session::{
        BytesBody, ChunkedBody, IntoRespSuffixAsync, MptpSession, NilBody, NoSuffix, RespBodyRead,
        RespSuffixRead, SendRequestAsync, SizedBody, Suffix, TrBodySend, TrSuffixSend,
    },
};
use crate::{
    error_::ClientError,
    x_deps::{abs_buff, abs_cancel, abs_mptp, gen_mcf2, mptp_wire}
};

/// 客户端请求 builder。
///
/// `A` 是**一次请求自己的 bump 分配器类型**（`TrBumpListAlloc` 的实现）。builder 持有
/// 这个句柄，用于前缀与头表；`send_async` 时把它连同前缀一起交给
/// [`MptpSession`]，会话之后拥有它。
pub struct RequestBuilder<'a,
    C,
    B = NilBody,
    S = NoSuffix,
    A = DefaultBump,
> where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 发起请求的客户端。
    client_: &'a MptpClient<C, A>,

    /// 本请求自己的 bump 句柄；前缀与头表由它分配，之后转交给会话。
    alloc_: A,

    /// 请求前缀；它的容器由 `alloc_` 分配。
    prefix_: RequestPrefix<A>,

    /// 目标垛口；缺省取配置。
    dock_: Option<Dock<C>>,

    /// 请求体源。
    body_: B,

    /// 请求后缀源。
    suffix_: S,
}

/// 把前缀写成「定长体」声明；`size == 0` 时清掉两个体头（等价于没有体）。
///
/// `Body_Size` 只能写 `StdHeaderVal` 白名单里登记的长度；超过 `u16::MAX` 或未登记的长度
/// 退回分块声明。头表决定体计划，所以会话会按分块发送，不会被静默截断。
fn set_sized_header_<A>(
    prefix: &mut RequestPrefix<A>,
    size: usize,
    alloc: A,
) where
    A: AllocatorClone,
{
    prefix
        .headers_mut(alloc.clone())
        .remove(StdHeaderKey::Body_Transfer);
    if size == 0usize {
        prefix
            .headers_mut(alloc.clone())
            .remove(StdHeaderKey::Body_Size);
    } else if let Option::Some(value) = u16::try_from(size)
        .ok()
        .and_then(|raw| StdHeaderVal::try_from(raw).ok())
    {
        prefix
            .headers_mut(alloc)
            .set_num(StdHeaderKey::Body_Size, value);
    } else {
        set_chunked_header_(prefix, alloc);
    }
}

/// 把前缀写成分块体声明。
fn set_chunked_header_<A>(
    prefix: &mut RequestPrefix<A>,
    alloc: A,
) where
    A: AllocatorClone,
{
    prefix
        .headers_mut(alloc.clone())
        .remove(StdHeaderKey::Body_Size);
    prefix.headers_mut(alloc).set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked,
    );
}

impl<'a, C, A> RequestBuilder<'a, C, NilBody, NoSuffix, A>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 由「客户端 + 前缀 + per-request arena」构造。
    pub(crate) fn new_(
        client: &'a MptpClient<C, A>,
        prefix: RequestPrefix<A>,
        alloc: A,
    ) -> Self {
        RequestBuilder {
            client_: client,
            alloc_: alloc,
            prefix_: prefix,
            dock_: Option::None,
            body_: NilBody,
            suffix_: NoSuffix,
        }
    }
}

impl<'f, C, B, S, A> RequestBuilder<'f, C, B, S, A>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 覆盖目标垛口。
    pub fn dock(mut self, dock: Dock<C>) -> Self {
        self.dock_ = Option::Some(dock);
        self
    }

    /// 追加 / 覆盖一个请求头。
    pub fn header(
        mut self,
        key: impl Into<HeaderKey<A>>,
        val: HeaderVal<A>,
    ) -> Self {
        let alloc = self.alloc_.clone();
        self.prefix_.headers_mut(alloc).set(key, val);
        self
    }

    /// 追加 / 覆盖一个文本形态的请求头；值由本请求的 arena 分配。
    pub fn header_text(
        mut self,
        key: impl Into<HeaderKey<A>>,
        text: impl AsRef<str>,
    ) -> Self {
        let alloc = self.alloc_.clone();
        self.prefix_
            .headers_mut(alloc.clone())
            .set(key, HeaderVal::from_text(text.as_ref(), alloc));
        self
    }

    /// 追加 / 覆盖一个**按名字**给出的文本请求头（例如 `Authorization`）。
    ///
    /// 键与值都由本请求的 arena 分配；调用者不需要知道 allocator 类型。
    pub fn header_text_named(
        mut self,
        name: &str,
        text: impl AsRef<str>,
    ) -> Self {
        let alloc = self.alloc_.clone();
        self.prefix_
            .headers_mut(alloc.clone())
            .set(
            HeaderKey::from_text(name, alloc.clone()),
            HeaderVal::from_text(text.as_ref(), alloc.clone()),
        );
        self
    }

    /// 定长请求体：自动写 `Body_Size`。
    pub fn body_bytes(
        self,
        bytes: &'f [u8],
    ) -> RequestBuilder<'f, C, BytesBody<'f>, S, A> {
        let size = bytes.len();
        let alloc = self.alloc_.clone();
        let mut next = RequestBuilder {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: BytesBody {
                src_: bytes.into_buff_read(),
            },
            suffix_: self.suffix_,
        };
        set_sized_header_(&mut next.prefix_, size, alloc);
        next
    }

    /// 定长请求体：自动写 `Body_Size`。
    pub fn body_sized<R>(
        self,
        src: &'f mut R,
        size: usize,
    ) -> RequestBuilder<'f, C, SizedBody<'f, R>, S, A>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        let alloc = self.alloc_.clone();
        let mut next = RequestBuilder {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: SizedBody {
                limited_: LimitedReader::new(src, size),
                size_: size,
            },
            suffix_: self.suffix_,
        };
        set_sized_header_(&mut next.prefix_, size, alloc);
        next
    }

    /// 分块请求体：自动写 `Body_Transfer: Chunked`。
    pub fn body_chunked<R>(
        self,
        src: &'f mut R,
    ) -> RequestBuilder<'f, C, ChunkedBody<'f, R>, S, A>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        let alloc = self.alloc_.clone();
        let mut next = RequestBuilder {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: ChunkedBody { src_: src },
            suffix_: self.suffix_,
        };
        set_chunked_header_(&mut next.prefix_, alloc);
        next
    }

    /// 请求后缀流（`Push` / `Call`）。
    pub fn suffix<R>(
        self,
        src: &'f mut R,
    ) -> RequestBuilder<'f, C, B, Suffix<'f, R>, A>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        RequestBuilder {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: self.body_,
            suffix_: Suffix { src_: src },
        }
    }

    /// 发送请求并读回复前缀。
    ///
    /// 前缀、方法糖写下的体声明与目标垛口在这里交给客户端实现；建流、写前缀之后，
    /// 本 builder 的 per-request arena 与请求体 / 后缀流源一并交给 [`MptpSession`]，
    /// 由会话按协议顺序驱动——builder 不参与体的搬运。
    pub fn send_async(self) -> SendRequestAsync<'f, 'f, C, B, S, A>
    where
        C: 'f,
        B: TrBodySend<C, RequestPrefix<A>, A> + 'f,
        S: TrSuffixSend<C, RequestPrefix<A>, A> + 'f,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        SendRequestAsync::new(self)
    }

    /// 拆出 builder 的全部部件；供会话侧驱动一次请求。
    ///
    /// `alloc_` 是前缀与头表用的 per-request arena，随请求一起交给会话。
    pub(crate) fn into_parts_(self) -> BuilderParts<'f, C, B, S, A> {
        BuilderParts {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: self.body_,
            suffix_: self.suffix_,
        }
    }
}

/// [`RequestBuilder::into_parts_`] 交出的全部部件。
///
/// 会话侧拿它完成「写前缀 → 发体 → 发后缀 → 读回复前缀」；`alloc_` 随请求进入会话。
pub(crate) struct BuilderParts<'a, C, B, S, A>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 发起请求的客户端。
    pub(crate) client_: &'a MptpClient<C, A>,

    /// 本请求的 per-request bump 句柄；接着交给会话。
    pub(crate) alloc_: A,

    /// 请求前缀。
    pub(crate) prefix_: RequestPrefix<A>,

    /// 目标垛口；缺省取配置。
    pub(crate) dock_: Option<Dock<C>>,

    /// 请求体源。
    pub(crate) body_: B,

    /// 请求后缀源。
    pub(crate) suffix_: S,
}

/// 一次请求的回复。
pub struct Response<C, P = RequestPrefix<DefaultBump>, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: abs_mptp::messaging::TrRequestPrefix,
{
    /// 会话；回复体 / 后缀流从它读。
    session_: MptpSession<C, P, B>,

    /// 回复前缀。
    prefix_: ResponsePrefix<B>,
}

impl<C, P, B> Response<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: abs_mptp::messaging::TrRequestPrefix,
{
    /// 状态码。
    pub fn status(&self) -> abs_mptp::spec::Status {
        self.prefix_.status()
    }

    /// 回复头表。
    pub fn headers(&self) -> Option<&mptp_wire::Headers<B>> {
        self.prefix_.headers()
    }

    /// 回复前缀。
    pub fn prefix(&self) -> &ResponsePrefix<B> {
        &self.prefix_
    }

    /// 取回复体的读视图。
    pub fn body_async<'f>(&'f mut self) -> ResponseBodyAsync<'f, 'f, C, P, B>
    where
        C: 'f,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        ResponseBodyAsync::new(self)
    }

    /// 取回复后缀流的读视图。
    pub fn suffix_async<'f>(&'f mut self) -> ResponseSuffixAsync<'f, 'f, C, P, B>
    where
        C: 'f,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        ResponseSuffixAsync::new(self)
    }

    /// 拿回会话，自己按旧原语驱动。
    pub fn into_session(self) -> MptpSession<C, P, B> {
        self.session_
    }

    /// 排出未读完的回复体，把**拥有接收半边**的后缀读口交出去。
    ///
    /// 这是 typed Pull 的入口：消费 `Response` 后返回的 reader 不再借用会话，
    /// 因此可以直接被 `rpc_core_v1` 的类型化 flux 拥有。
    pub fn into_resp_suffix_async<'f>(self) -> IntoRespSuffixAsync<'f, 'f, C, P, B>
    where
        C: 'f,
    {
        self.session_.into_resp_suffix_async()
    }

    /// 由两半构造回复；供 crate 内的后缀写端在 `finish` 后组装。
    pub(crate) const fn from_parts_(
        session: MptpSession<C, P, B>,
        prefix: ResponsePrefix<B>,
    ) -> Self {
        Response {
            session_: session,
            prefix_: prefix,
        }
    }
}

/// [`Response::body_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ResponseBody, pub, new(pub(crate)))]
async fn response_body_async_<'f, C, P, B, K>(
    response: &'f mut Response<C, P, B>,
    cancel: K,
) -> Result<RespBodyRead<'f, C>, ClientError>
where
    C: 'f + TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + abs_mptp::messaging::TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    response
        .session_
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
}

/// [`Response::suffix_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ResponseSuffix, pub, new(pub(crate)))]
async fn response_suffix_async_<'f, C, P, B, K>(
    response: &'f mut Response<C, P, B>,
    cancel: K,
) -> Result<RespSuffixRead<'f, C>, ClientError>
where
    C: 'f + TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + abs_mptp::messaging::TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    response
        .session_
        .recv_resp_suffix_async()
        .may_cancel_with(cancel.child_token())
        .await
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use abs_mptp::{
        messaging::{BodyInfo, TrMsgPrefix},
        spec::access_method::AccessMethod,
    };
    use anylr::EitherOf;

    use super::*;
    use crate::x_deps::anylr;

    /// 测试七种方法默认都不声明请求体。
    /// Test that all seven methods start with no declared request body.
    ///
    /// - 手段：对七种方法各构造一个 `RequestPrefix`，直接查 `body_info`。
    /// - 判断：全部为 `NilBody`——方法糖只给入口，不偷偷写体头。
    ///
    /// - Means: build one `RequestPrefix` per method and inspect `body_info`.
    /// - Verdict: all are `NilBody`; the sugar adds no body header by itself.
    #[test]
    fn all_methods_default_to_no_body_() {
        for method in [
            AccessMethod::Head,
            AccessMethod::View,
            AccessMethod::Post,
            AccessMethod::Drop,
            AccessMethod::Push,
            AccessMethod::Pull,
            AccessMethod::Call,
        ] {
            let prefix = RequestPrefix::new_in(method, "/x", Global);
            assert_eq!(prefix.body_info(), BodyInfo::NilBody, "{method:?}");
        }
    }

    /// 测试定长体 helper 写入 `Body_Size` 并清掉分块头。
    /// Test that the sized-body helper writes `Body_Size` and clears chunked.
    ///
    /// - 手段：先给前缀写分块头，再调用 `set_sized_header_(12)`。
    /// - 判断：`body_info` 为 `FixedLength(Num(12))`，不是分块。
    ///
    /// - Means: write the chunked header first, then call `set_sized_header_(12)`.
    /// - Verdict: `body_info` is `FixedLength(Num(12))`, not chunked.
    #[test]
    fn sized_body_helper_overrides_chunked_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Post, "/x", Global);
        set_chunked_header_(&mut prefix, Global);
        set_sized_header_(&mut prefix, 12usize, Global);
        assert_eq!(
            prefix.body_info(),
            BodyInfo::FixedLength(EitherOf::Left(12usize))
        );
    }

    /// 测试分块体 helper 写入 `Body_Transfer` 并清掉定长头。
    /// Test that the chunked helper writes `Body_Transfer` and clears the sized header.
    ///
    /// - 手段：先给前缀写 `Body_Size`，再调用 `set_chunked_header_`。
    /// - 判断：`body_info` 为 `ChunkedData`。
    ///
    /// - Means: write `Body_Size` first, then call `set_chunked_header_`.
    /// - Verdict: `body_info` is `ChunkedData`.
    #[test]
    fn chunked_body_helper_overrides_sized_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/x", Global);
        set_sized_header_(&mut prefix, 8usize, Global);
        set_chunked_header_(&mut prefix, Global);
        assert_eq!(prefix.body_info(), BodyInfo::ChunkedData);
    }

    /// 测试未登记长度与超过 `u16::MAX` 的定长体退回分块声明。
    /// Test that unregistered sizes and sizes above `u16::MAX` fall back to a chunked
    /// declaration.
    ///
    /// - 目标 / Goal：`Body_Size` 走 `StdHeaderVal` 白名单；未登记长度（如 6）与超过
    ///   `u16::MAX` 的长度都不能写成数字 `Body_Size`，helper 应改写成 `ChunkedData`，
    ///   避免静默截断。 / `Body_Size` follows the `StdHeaderVal` allowlist; an
    ///   unregistered length (such as 6) and a length above `u16::MAX` cannot be written as
    ///   a numeric `Body_Size`, so the helper falls back to `ChunkedData` instead of
    ///   truncating.
    /// - 手段 / Method：分别调用 `set_sized_header_(6)` 与
    ///   `set_sized_header_(usize::from(u16::MAX) + 1)`，检查 `body_info`。 / Call
    ///   `set_sized_header_(6)` and `set_sized_header_(usize::from(u16::MAX) + 1)` and
    ///   inspect `body_info`.
    /// - 判定 / Criteria：两者 `body_info` 都是 `ChunkedData`。 / Both report
    ///   `ChunkedData`.
    #[test]
    fn unregistered_sized_body_falls_back_to_chunked_() {
        for size in [6usize, usize::from(u16::MAX) + 1] {
            let mut prefix = RequestPrefix::new_in(AccessMethod::Post, "/x", Global);
            set_sized_header_(&mut prefix, size, Global);
            assert_eq!(prefix.body_info(), BodyInfo::ChunkedData, "size={size}");
        }
    }

    /// 测试零长度定长体归一成「没有体」。
    /// Test that a zero-sized body normalises to "no body".
    ///
    /// - 手段：对前缀调用 `set_sized_header_(0)`。
    /// - 判断：`body_info` 为 `NilBody`，两个体头都不在场。
    ///
    /// - Means: call `set_sized_header_(0)` on a prefix.
    /// - Verdict: `body_info` is `NilBody`; neither body header is present.
    #[test]
    fn zero_sized_body_is_no_body_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Post, "/x", Global);
        set_sized_header_(&mut prefix, 0usize, Global);
        assert_eq!(prefix.body_info(), BodyInfo::NilBody);
    }
}
