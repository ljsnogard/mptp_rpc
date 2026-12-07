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

use alloc::alloc::Global;
use core::alloc::Allocator;

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{client::TrRoundtripSession, spec::StdHeaderKey};
use gen_mcf2::gen_may_cancel_future;
use mptp_wire::{HeaderKey, HeaderVal, RequestPrefix, ResponsePrefix, limited::LimitedReader};

use super::{
    client_::MptpClient,
    config::{ChannelRx, Dock, TrConfig},
    session::{
        BytesBody, ChunkedBody, IntoRespSuffixAsync, MptpSession, NilBody, NoSuffix, RespBodyRead,
        RespSuffixRead, SendRequestAsync, SizedBody, Suffix, TrBodySend, TrSuffixSend,
    },
};
use crate::{BumpListAlloc, error_::ClientError};

/// 客户端请求 builder。
///
/// `A` 是 client root arena 的底层分配器；本请求的 arena 是
/// `BumpListAlloc<&'a BumpListAlloc<A>>`。
pub struct RequestBuilder<'a, C, A = Global, B = NilBody, S = NoSuffix>
where
    C: TrConfig<A>,
    A: Allocator + Send,
{
    /// 发起请求的客户端。
    client_: &'a MptpClient<C, A>,

    /// 本次请求自己的 arena；前缀与头表由它分配。
    alloc_: BumpListAlloc<A>,

    /// 请求前缀；它的容器由 `alloc_` 分配。
    prefix_: RequestPrefix<BumpListAlloc<A>>,

    /// 目标垛口；缺省取配置。
    dock_: Option<Dock<C>>,

    /// 请求体源。
    body_: B,

    /// 请求后缀源。
    suffix_: S,
}

/// 把前缀写成「定长体」声明；`size == 0` 时清掉两个体头（等价于没有体）。
///
/// `Body_Size` 的 Num 形态是 `u16`；超过 `u16::MAX` 的体改用分块声明。这样大请求体仍然
/// 发得出去，而不是被静默截断。
fn set_sized_header_<Al>(prefix: &mut RequestPrefix<Al>, size: usize, alloc: Al)
where
    Al: core::alloc::AllocatorClone,
{
    prefix
        .headers_mut(alloc.clone())
        .remove(StdHeaderKey::Body_Transfer);
    if size == 0usize {
        prefix
            .headers_mut(alloc.clone())
            .remove(StdHeaderKey::Body_Size);
    } else if let Result::Ok(size) = u16::try_from(size) {
        prefix
            .headers_mut(alloc)
            .set_num(StdHeaderKey::Body_Size, size);
    } else {
        set_chunked_header_(prefix, alloc);
    }
}

/// 把前缀写成分块体声明。
fn set_chunked_header_<Al>(prefix: &mut RequestPrefix<Al>, alloc: Al)
where
    Al: core::alloc::AllocatorClone,
{
    prefix
        .headers_mut(alloc.clone())
        .remove(StdHeaderKey::Body_Size);
    prefix.headers_mut(alloc).set_num(
        StdHeaderKey::Body_Transfer,
        abs_mptp::spec::StdHeaderVal::Body_Transfer_Chunked.into_inner(),
    );
}

impl<'a, C, A> RequestBuilder<'a, C, A, NilBody, NoSuffix>
where
    C: TrConfig<A>,
    A: Allocator + Send,
{
    /// 由「客户端 + 前缀 + per-request arena」构造。
    pub(crate) fn new_(
        client: &'a MptpClient<C, A>,
        prefix: RequestPrefix<BumpListAlloc<A>>,
        alloc: BumpListAlloc<A>,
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

impl<'a, C, A, B, S> RequestBuilder<'a, C, A, B, S>
where
    C: TrConfig<A>,
    A: Allocator + Send,
{
    /// 覆盖目标垛口。
    pub fn dock(mut self, dock: Dock<C>) -> Self {
        self.dock_ = Option::Some(dock);
        self
    }

    /// 追加 / 覆盖一个请求头。
    pub fn header(
        mut self,
        key: impl Into<HeaderKey<BumpListAlloc<A>>>,
        val: HeaderVal<BumpListAlloc<A>>,
    ) -> Self {
        self.prefix_.headers_mut(self.alloc_.clone()).set(key, val);
        self
    }

    /// 追加 / 覆盖一个文本形态的请求头；值由本请求的 arena 分配。
    pub fn header_text(
        mut self,
        key: impl Into<HeaderKey<BumpListAlloc<A>>>,
        text: impl AsRef<str>,
    ) -> Self {
        self.prefix_.headers_mut(self.alloc_.clone()).set(
            key,
            HeaderVal::from_text(text.as_ref(), self.alloc_.clone()),
        );
        self
    }

    /// 追加 / 覆盖一个**按名字**给出的文本请求头（例如 `Authorization`）。
    ///
    /// 键与值都由本请求的 arena 分配；调用者不需要知道 allocator 类型。
    pub fn header_text_named(mut self, name: &str, text: impl AsRef<str>) -> Self {
        self.prefix_.headers_mut(self.alloc_.clone()).set(
            HeaderKey::from_text(name, self.alloc_.clone()),
            HeaderVal::from_text(text.as_ref(), self.alloc_.clone()),
        );
        self
    }

    /// 定长请求体：自动写 `Body_Size`。
    pub fn body_bytes(self, bytes: &'a [u8]) -> RequestBuilder<'a, C, A, BytesBody<'a>, S> {
        let size = bytes.len();
        let mut next = RequestBuilder {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: BytesBody { bytes_: bytes },
            suffix_: self.suffix_,
        };
        set_sized_header_(&mut next.prefix_, size, next.alloc_.clone());
        next
    }

    /// 定长请求体：自动写 `Body_Size`。
    pub fn body_sized<R>(
        self,
        src: &'a mut R,
        size: usize,
    ) -> RequestBuilder<'a, C, A, SizedBody<'a, R>, S>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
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
        set_sized_header_(&mut next.prefix_, size, next.alloc_.clone());
        next
    }

    /// 分块请求体：自动写 `Body_Transfer: Chunked`。
    pub fn body_chunked<R>(self, src: &'a mut R) -> RequestBuilder<'a, C, A, ChunkedBody<'a, R>, S>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        let mut next = RequestBuilder {
            client_: self.client_,
            alloc_: self.alloc_,
            prefix_: self.prefix_,
            dock_: self.dock_,
            body_: ChunkedBody { src_: src },
            suffix_: self.suffix_,
        };
        set_chunked_header_(&mut next.prefix_, next.alloc_.clone());
        next
    }

    /// 请求后缀流（`Push` / `Call`）。
    pub fn suffix<R>(self, src: &'a mut R) -> RequestBuilder<'a, C, A, B, Suffix<'a, R>>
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
    pub fn send_async(self) -> SendRequestAsync<'a, 'a, C, A, B, S>
    where
        C: 'a,
        B: TrBodySend<C, A> + 'a,
        S: TrSuffixSend<C, A> + 'a,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        SendRequestAsync::new(self)
    }

    /// 拆出 builder 的全部部件；供会话侧驱动一次请求。
    ///
    /// `alloc_` 是前缀与头表用的 per-request arena，随请求一起交给会话。
    pub(crate) fn into_parts_(self) -> BuilderParts<'a, C, A, B, S> {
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
pub(crate) struct BuilderParts<'a, C, A, B, S>
where
    C: TrConfig<A>,
    A: Allocator + Send,
{
    /// 发起请求的客户端。
    pub(crate) client_: &'a MptpClient<C, A>,

    /// 本请求的 per-request arena。
    pub(crate) alloc_: BumpListAlloc<A>,

    /// 请求前缀。
    pub(crate) prefix_: RequestPrefix<BumpListAlloc<A>>,

    /// 目标垛口；缺省取配置。
    pub(crate) dock_: Option<Dock<C>>,

    /// 请求体源。
    pub(crate) body_: B,

    /// 请求后缀源。
    pub(crate) suffix_: S,
}

/// 一次请求的回复。
pub struct Response<C, A = Global>
where
    C: TrConfig<A>,
    A: Allocator + Send,
{
    /// 会话；回复体 / 后缀流从它读。
    session_: MptpSession<C, A>,

    /// 回复前缀。
    prefix_: ResponsePrefix<BumpListAlloc<A>>,
}

impl<C, A> Response<C, A>
where
    C: TrConfig<A>,
    A: Allocator + Send,
{
    /// 状态码。
    pub fn status(&self) -> abs_mptp::spec::Status {
        self.prefix_.status()
    }

    /// 回复头表。
    pub fn headers(&self) -> Option<&mptp_wire::Headers<BumpListAlloc<A>>> {
        self.prefix_.headers()
    }

    /// 回复前缀。
    pub fn prefix(&self) -> &ResponsePrefix<BumpListAlloc<A>> {
        &self.prefix_
    }

    /// 取回复体的读视图。
    pub fn body_async<'f>(&'f mut self) -> ResponseBodyAsync<'f, 'f, C, A>
    where
        C: 'f,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        ResponseBodyAsync::new(self)
    }

    /// 取回复后缀流的读视图。
    pub fn suffix_async<'f>(&'f mut self) -> ResponseSuffixAsync<'f, 'f, C, A>
    where
        C: 'f,
        ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    {
        ResponseSuffixAsync::new(self)
    }

    /// 拿回会话，自己按旧原语驱动。
    pub fn into_session(self) -> MptpSession<C, A> {
        self.session_
    }

    /// 排出未读完的回复体，把**拥有接收半边**的后缀读口交出去。
    ///
    /// 这是 typed Pull 的入口：消费 `Response` 后返回的 reader 不再借用会话，
    /// 因此可以直接被 `rpc_core_v1` 的类型化 flux 拥有。
    pub fn into_resp_suffix_async<'f>(self) -> IntoRespSuffixAsync<'f, 'f, C, A>
    where
        C: 'f,
    {
        self.session_.into_resp_suffix_async()
    }

    /// 由两半构造回复；供 crate 内的后缀写端在 `finish` 后组装。
    pub(crate) const fn from_parts_(
        session: MptpSession<C, A>,
        prefix: ResponsePrefix<BumpListAlloc<A>>,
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
async fn response_body_async_<'f, C, A, K>(
    response: &'f mut Response<C, A>,
    cancel: K,
) -> Result<RespBodyRead<'f, C>, ClientError>
where
    C: 'f + TrConfig<A>,
    A: Allocator + Send,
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
async fn response_suffix_async_<'f, C, A, K>(
    response: &'f mut Response<C, A>,
    cancel: K,
) -> Result<RespSuffixRead<'f, C>, ClientError>
where
    C: 'f + TrConfig<A>,
    A: Allocator + Send,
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
        spec::{NumOrStr, access_method::AccessMethod},
    };

    use super::*;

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
            BodyInfo::FixedLength(NumOrStr::Num(12usize))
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
