//! 传输无关的请求构建器与通用方法糖。
//!
//! 本模块不依赖任何具体传输的配置、dock、ring 或 prepare 工厂；它只依赖
//! [`TrMptpClient`] 的默认目标路径与 [`TrRoundtripSession`] 的会话契约。
//!
//! # Examples
//!
//! ```
//! #![feature(allocator_ext)]
//!
//! use mptp_msging::{
//!    NilBody, NoSuffix, RequestBuilder,
//!    x_deps::abs_mptp,
//! };
//!
//! fn assert_builder_type<'a, C, B>()
//! where
//!     C: abs_mptp::client::TrMptpClient + 'a,
//!     B: bumplist_alloc::TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
//! {
//!     let _ = core::mem::size_of::<RequestBuilder<'a, C, B, NilBody, NoSuffix>>();
//! }
//! ```

use core::{alloc::AllocatorClone, borrow::Borrow};

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    client::{
        RoundtripState, TrMptpClient, TrMptpCloseReqSession, TrRoundtripSession,
        config as client_config,
    },
    messaging::{TrMsgPrefix, TrRequestPrefix, TrResponsePrefix},
    spec::{StdHeaderKey, StdHeaderVal, access_method::AccessMethod},
};
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_wire::{HeaderKey, HeaderVal, RequestPrefix};

use crate::{
    body_::{
        BytesBody, ChunkedBody, NilBody, NoSuffix, SizedBody, TrRequestBodySend,
        TrRequestSuffixSend, bytes_body_, chunked_body_, sized_body_, suffix_,
    },
    x_deps::{abs_buff, abs_cancel, abs_mptp, gen_mcf2, mptp_wire},
};

/// 客户端请求 builder。
///
/// `A` 是一次请求的 bump 分配器类型；builder 持有它的独立句柄，构造前缀并最终把句柄随
/// 请求前缀移交给客户端返回的会话。builder 不包含 dock、ring 或 prepare 工厂。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use mptp_msging::{
///     NilBody, NoSuffix, RequestBuilder,
///     x_deps::abs_mptp,
/// };
///
/// fn assert_builder<'a, C, B>()
/// where
///     C: abs_mptp::client::TrMptpClient + 'a,
///     B: bumplist_alloc::TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
/// {
///     let _ = core::mem::size_of::<RequestBuilder<'a, C, B, NilBody, NoSuffix>>();
/// }
/// ```
pub struct RequestBuilder<'a, C, B, Body = NilBody, Suffix = NoSuffix>
where
    C: TrMptpClient,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 发起请求的客户端。
    client_: &'a C,

    /// 本请求自己的 bump 句柄；前缀与头表由它分配，之后转交给会话。
    bump_: B,

    /// 请求前缀；它的容器由 `alloc_` 分配。
    prefix_: RequestPrefix<B>,

    /// 请求体源。
    body_: Body,

    /// 请求后缀源。
    suffix_: Suffix,
}

impl<'a, C, B> RequestBuilder<'a, C, B, NilBody, NoSuffix>
where
    C: TrMptpClient,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    pub(crate) fn new_(client: &'a C, prefix: RequestPrefix<B>, alloc: B) -> Self {
        RequestBuilder {
            client_: client,
            bump_: alloc,
            prefix_: prefix,
            body_: NilBody,
            suffix_: NoSuffix,
        }
    }
}

/// 把前缀写成「定长体」声明；`size == 0` 时清掉两个体头（等价于没有体）。
///
/// `Body_Size` 只能写 `StdHeaderVal` 白名单里登记的长度；超过 `u16::MAX` 或未登记的长度
/// 退回分块声明。头表决定体计划，所以即使发起方是字节体 / 定长体，会话也会按分块发送，
/// 不会被静默截断。
fn set_sized_header_<B>(prefix: &mut RequestPrefix<B>, size: usize, alloc: B)
where
    B: AllocatorClone,
{
    prefix
        .headers_mut(alloc.clone())
        .remove(StdHeaderKey::Body_Transfer);
    if size == 0usize {
        prefix.headers_mut(alloc).remove(StdHeaderKey::Body_Size);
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
fn set_chunked_header_<B>(prefix: &mut RequestPrefix<B>, alloc: B)
where
    B: AllocatorClone,
{
    prefix
        .headers_mut(alloc.clone())
        .remove(StdHeaderKey::Body_Size);
    prefix.headers_mut(alloc).set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked,
    );
}

impl<'a, C, B, Body, Suffix> RequestBuilder<'a, C, B, Body, Suffix>
where
    C: TrMptpClient,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 追加 / 覆盖一个请求头。
    pub fn header(mut self, key: impl Into<HeaderKey<B>>, val: HeaderVal<B>) -> Self {
        let alloc = self.bump_.clone();
        self.prefix_.headers_mut(alloc).set(key, val);
        self
    }

    /// 追加 / 覆盖一个文本形态的请求头。
    pub fn header_text(mut self, key: impl Into<HeaderKey<B>>, text: impl AsRef<str>) -> Self {
        let alloc = self.bump_.clone();
        self.prefix_
            .headers_mut(alloc.clone())
            .set(key, HeaderVal::from_text(text.as_ref(), alloc));
        self
    }

    /// 追加 / 覆盖一个按名字给出的文本请求头。
    pub fn header_text_named(mut self, name: &str, text: impl AsRef<str>) -> Self {
        let alloc = self.bump_.clone();
        self.prefix_.headers_mut(alloc.clone()).set(
            HeaderKey::from_text(name, alloc.clone()),
            HeaderVal::from_text(text.as_ref(), alloc),
        );
        self
    }

    /// 定长请求体：自动写 `Body_Size`。
    pub fn body_bytes(self, bytes: &'a [u8]) -> RequestBuilder<'a, C, B, BytesBody<'a>, Suffix> {
        let alloc = self.bump_.clone();
        let mut prefix_ = self.prefix_;
        set_sized_header_(&mut prefix_, bytes.len(), alloc);
        RequestBuilder {
            client_: self.client_,
            bump_: self.bump_,
            prefix_,
            body_: bytes_body_(bytes),
            suffix_: self.suffix_,
        }
    }

    /// 定长请求体：自动写 `Body_Size`。
    pub fn body_sized<R>(
        self,
        src: &'a mut R,
        size: usize,
    ) -> RequestBuilder<'a, C, B, SizedBody<'a, R>, Suffix>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        let alloc = self.bump_.clone();
        let mut prefix_ = self.prefix_;
        set_sized_header_(&mut prefix_, size, alloc);
        RequestBuilder {
            client_: self.client_,
            bump_: self.bump_,
            prefix_,
            body_: sized_body_(src, size),
            suffix_: self.suffix_,
        }
    }

    /// 分块请求体：自动写 `Body_Transfer = Chunked`。
    pub fn body_chunked<R>(
        self,
        src: &'a mut R,
    ) -> RequestBuilder<'a, C, B, ChunkedBody<'a, R>, Suffix>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        let alloc = self.bump_.clone();
        let mut prefix_ = self.prefix_;
        set_chunked_header_(&mut prefix_, alloc);
        RequestBuilder {
            client_: self.client_,
            bump_: self.bump_,
            prefix_,
            body_: chunked_body_(src),
            suffix_: self.suffix_,
        }
    }

    /// 请求后缀流源。
    pub fn suffix<R>(
        self,
        src: &'a mut R,
    ) -> RequestBuilder<'a, C, B, Body, crate::body_::Suffix<'a, R>>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        RequestBuilder {
            client_: self.client_,
            bump_: self.bump_,
            prefix_: self.prefix_,
            body_: self.body_,
            suffix_: suffix_(src),
        }
    }

    /// 发送请求并接收回复前缀。
    pub fn send_async(self) -> SendRequestAsync<'a, 'a, C, B, Body, Suffix>
    where
        C: 'a,
        B: 'a,
        Body: TrRequestBodySend<'a, C::Config, C::Roundtrip<'a, RequestPrefix<B>>> + 'a,
        Suffix: TrRequestSuffixSend<'a, C::Config, C::Roundtrip<'a, RequestPrefix<B>>> + 'a,
        C::Roundtrip<'a, RequestPrefix<B>>:
            TrRoundtripSession<'a, C::Config, Err = C::Err> + TrMptpCloseReqSession<'a, C::Config>,
    {
        SendRequestAsync::new(self)
    }
}

/// 发送请求的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SendRequest, pub, new(pub(crate)))]
async fn send_request_async_<'a, C, B, Body, Suffix, K>(
    builder: RequestBuilder<'a, C, B, Body, Suffix>,
    cancel: K,
) -> Result<Response<'a, C, RequestPrefix<B>>, C::Err>
where
    C: 'a + TrMptpClient,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    Body: TrRequestBodySend<'a, C::Config, C::Roundtrip<'a, RequestPrefix<B>>> + 'a,
    Suffix: TrRequestSuffixSend<'a, C::Config, C::Roundtrip<'a, RequestPrefix<B>>> + 'a,
    C::Roundtrip<'a, RequestPrefix<B>>:
        TrRoundtripSession<'a, C::Config, Err = C::Err> + TrMptpCloseReqSession<'a, C::Config>,
    K: TrCancellationToken + 'a,
{
    let RequestBuilder {
        client_,
        bump_: _,
        prefix_,
        mut body_,
        mut suffix_,
    } = builder;
    let mut session = C::request_roundtrip_async(client_, prefix_)
        .may_cancel_with(cancel.clone_token())
        .await?;
    if session.state() == RoundtripState::SendingBody {
        body_
            .send_body_async(&mut session)
            .may_cancel_with(cancel.clone_token())
            .await?;
    }
    suffix_
        .send_suffix_async(&mut session)
        .may_cancel_with(cancel.clone_token())
        .await?;
    session
        .close_req_async()
        .may_cancel_with(cancel.clone_token())
        .await?;
    let prefix_ = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.clone_token())
        .await?;
    Result::Ok(Response {
        session_: session,
        prefix_,
    })
}

/// 一次请求的通用回复：会话 + 响应前缀。
///
/// # Examples
///
/// ```
/// use abs_mptp::{client::TrMptpClient, messaging::TrRequestPrefix};
/// use mptp_msging::{Response, x_deps::abs_mptp};
///
/// fn assert_response<'a, C, P>()
/// where
///     C: TrMptpClient + 'a,
///     P: TrRequestPrefix + 'a,
/// {
///     let _ = core::mem::size_of::<Response<'a, C, P>>();
/// }
/// ```
pub struct Response<'a, C, P>
where
    C: TrMptpClient + 'a,
    P: TrRequestPrefix + 'a,
{
    /// 会话；回复体 / 后缀流从它读。
    session_: C::Roundtrip<'a, P>,

    /// 回复前缀。
    prefix_: <C::Config as client_config::TrConfig>::RespPrefix<'a>,
}

impl<'a, C, P> Response<'a, C, P>
where
    C: TrMptpClient + 'a,
    P: TrRequestPrefix + 'a,
{
    /// 状态码。
    pub fn status(&self) -> abs_mptp::spec::Status {
        self.prefix_.status()
    }

    /// 回复前缀。
    pub fn prefix(&self) -> &<C::Config as client_config::TrConfig>::RespPrefix<'a> {
        &self.prefix_
    }

    /// 回复头表。
    pub fn headers<'f>(
        &'f self,
    ) -> Option<
        &'f <<C::Config as client_config::TrConfig>::RespPrefix<'a> as TrMsgPrefix>::Headers<'f>,
    >
    where
        'a: 'f,
        <C::Config as client_config::TrConfig>::RespPrefix<'a>: 'f,
    {
        self.prefix_.headers()
    }

    /// 取回复体的读视图。
    pub fn body_async<'f>(
        &'f mut self,
    ) -> <C::Roundtrip<'a, P> as TrRoundtripSession<'a, C::Config>>::RecvRespBodyAsync<'f>
    where
        'a: 'f,
        C::Roundtrip<'a, P>: 'f,
    {
        self.session_.recv_resp_body_async()
    }

    /// 取回复后缀流的读视图。
    pub fn suffix_async<'f>(
        &'f mut self,
    ) -> <C::Roundtrip<'a, P> as TrRoundtripSession<'a, C::Config>>::RecvSuffixAsync<'f>
    where
        'a: 'f,
        C::Roundtrip<'a, P>: 'f,
    {
        self.session_.recv_resp_suffix_async()
    }

    /// 拿回会话，按标准会话 trait 驱动剩余读取。
    pub fn into_session(self) -> C::Roundtrip<'a, P> {
        self.session_
    }
}

/// 为「`TrMptpClient + Borrow<Bump>`」客户端提供方法糖。
///
/// `Bump` 是请求使用的 bump 类型；builder 会克隆客户端的 `Bump`，并在发送时随请求前缀
/// 移交给会话。实现者必须同时实现 `Borrow<Self::Bump>`。此 trait 不要求 dock、prepare 或
/// ring 工厂。当前 `MptpClient` 与 `PluggableMptpClient` 已实现本 trait。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use core::borrow::Borrow;
/// use mptp_msging::{NilBody, NoSuffix, TrMptpClientBumpExt};
///
/// fn assert_ext<C, B>()
/// where
///     C: TrMptpClientBumpExt<Bump = B>,
///     B: bumplist_alloc::TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
/// {
///     let _ = core::mem::size_of::<(NilBody, NoSuffix)>();
/// }
/// ```
pub trait TrMptpClientBumpExt: TrMptpClient + Sized
where
    Self: Borrow<Self::Bump>,
    Self::Bump: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 本客户端的请求 bump 类型。
    type Bump: TrBumpListAlloc + AllocatorClone + Send + Sync;

    /// 统一入口：显式方法 + 位置。
    fn request<'a>(
        &'a self,
        method: AccessMethod,
        location: &str,
    ) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        let alloc = <Self as Borrow<Self::Bump>>::borrow(self).clone();
        let prefix = RequestPrefix::new_in(method, location, alloc.clone());
        RequestBuilder::new_(self, prefix, alloc)
    }

    /// `Head`：查看资源元信息。
    fn head<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::Head, location)
    }

    /// `View`：查看资源内容。
    fn view<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::View, location)
    }

    /// `Post`：上传资源。
    fn post<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::Post, location)
    }

    /// `Drop`：删除资源。
    fn drop<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::Drop, location)
    }

    /// `Push`：向资源端推送流式数据。
    fn push<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::Push, location)
    }

    /// `Pull`：从资源端拉取流式数据。
    fn pull<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::Pull, location)
    }

    /// `Call`：调用功能。
    fn call<'a>(&'a self, location: &str) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        self.request(AccessMethod::Call, location)
    }

    /// escape hatch：完全自定义前缀。
    fn request_prefix<'a>(
        &'a self,
        prefix: RequestPrefix<Self::Bump>,
    ) -> RequestBuilder<'a, Self, Self::Bump, NilBody, NoSuffix>
    where
        Self: 'a,
        Self::Bump: 'a,
    {
        let alloc = <Self as Borrow<Self::Bump>>::borrow(self).clone();
        RequestBuilder::new_(self, prefix, alloc)
    }
}
