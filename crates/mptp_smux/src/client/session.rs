//! 客户端的会话对象：一条已建成子流上的「发请求 → 收回复」全过程。
//!
//! 一个 [`MptpSession`] 围绕 `abs_smux` 概念里的一条 channel 进行：它持有该子流的收发
//! 半边（`accept_async` 的产物）与本次请求的前缀，因此调用者可以在同一条子流上把请求体
//! 发完、把回复读完。
//!
//! # 请求方向的三步与它们的状态
//!
//! | 入口 | 写什么 | 状态迁移 |
//! | --- | --- | --- |
//! | [`TrMptpClient::request_async`]（客户端实现） | 请求前缀 | → `SendingBody`（有体）/ `WaitingResp` |
//! | [`TrMptpSession::send_req_body_async`] | 请求体（按前缀的体声明搬运） | `SendingBody` → `WaitingResp` |
//! | [`TrMptpSession::send_req_suffix_async`] | 请求后缀流（裸字节） | `WaitingResp` → `SendingSuffix` → `WaitingResp` |
//! | [`MptpSession::close_req_async`] | 半关闭写端 | `WaitingResp`（保持） |
//!
//! 「要不要发体」与「体按定长还是分块发」全由**已写出去的前缀**决定
//! （[`TrMsgPrefix::body_info`]），会话自己不猜、调用者也不必再声明一次。请求体与后缀流
//! 收的都是**已经序列化好的字节流**（[`TrBuffRead`]）：业务值怎么变成字节是上层的事，
//! 本层只按协议搬运。
//!
//! # 响应方向的三个读入口
//!
//! | 入口 | 读什么 | 读完之后 |
//! | --- | --- | --- |
//! | [`TrMptpSession::recv_resp_prefix_async`] | 回复前缀（状态码 + 头） | 体边界这才确定 |
//! | [`TrMptpSession::recv_resp_body_async`] | 回复体的字节视图 | 体读视图归还后才知道读了多少 |
//! | [`TrMptpSession::recv_resp_suffix_async`] | 报文之后的裸字节续流 | 会话可以持续到对端半关闭 |
//!
//! # 本模块同时拥有请求体与后缀流的搬运
//!
//! [`RequestBuilder`](super::RequestBuilder) 只负责**前缀之前的内容**：方法、路径、头表与
//! 体声明。`send_async` 建流、写出前缀之后，builder 把自己的 per-request arena 连同请求体
//! 源 / 后缀源一起交给本会话语义（[`TrBodySend`] / [`TrSuffixSend`]），由
//! [`MptpSession::drive_body_suffix_async_`] 按协议顺序搬运。会话因此也是回复前缀解码
//! 所用的 arena 的持有者——一次请求从头到尾只有一个 per-request arena。
//!
//! # `session`: one channel's request and response
//!
//! The request is sent in protocol order: prefix, body, optional raw suffix, then the
//! write half is closed. The response body view is a single type over the two upstream
//! readers; `TrMptpBuffRead` extracts the one the prefix already decided. Body and suffix
//! transfer belong to this module, not to the request builder.

use alloc::string::ToString;
use core::{
    alloc::AllocatorClone,
    future::{Future, Ready, ready},
    pin::Pin,
    task::{Context, Poll},
};

use abs_buff::{
    Demand, SliceBuffRead, TrBuffFlush, TrBuffRead, TrBuffTryFlush, TrBuffTryWrite, TrBuffWrite,
    buffer::TrConsumerState, x_deps::anylr::SomeOf,
};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    client::{RoundtripState, TrMptpCloseReqSession, TrRoundtripSession},
    messaging::{TrMsgPrefix, TrRequestPrefix}
};
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_wire::{
    RequestPrefix, ResponsePrefix, XtReadPrefixAsync,
    chunked::ChunkedEncode,
    limited::LimitedReader,
};

use super::{
    config::{ChannelRx, ChannelTx, TrConfig},
    method_::{RequestBuilder, Response},
};
use crate::{
    DefaultBump,
    body_::{BodyError, BodyPlan, BodyRead, BodyState, SuffixRead},
    copy_::{CopyError, copy_all_async_, copy_sized_async_},
    error_::{ClientError, ProtocolError, StateError},
    session_core_::SessionCore,
    x_deps::{abs_buff, abs_cancel, abs_mptp, gen_mcf2, mptp_wire},
};

/// 回复体的读视图。
pub type RespBodyRead<'f, C> = BodyRead<'f, ChannelRx<C>>;

/// 响应续流的读视图。
pub type RespSuffixRead<'f, C> = SuffixRead<'f, ChannelRx<C>>;

/// 报文体读视图的错误；保留旧名字供下游使用。
pub type RespBodyError<TyErr> = BodyError<TyErr>;

/// 一次请求 / 回复过程的会话。
///
/// 字段不对外公开：调用者只能通过 [`TrMptpSession`] 的契约驱动它。
pub struct MptpSession<C, P = RequestPrefix<DefaultBump>, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    /// 共享的会话核心：两个半边、请求前缀、体边界与体进度。
    core_: SessionCore<P, ChannelTx<C>, ChannelRx<C>>,

    /// 客户端侧的状态机。
    state_: RoundtripState,

    /// 本会话自己的 arena；请求前缀与回复前缀都由它分配。
    bump_: B,
}

impl<C, P, B> MptpSession<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    /// 由「请求前缀 + 该子流的收发半边」构造。
    ///
    /// 只允许客户端实现（[`super::client_`]）在最终裁决成功、且请求前缀已经写出之后调用。
    ///
    /// 初始状态由**前缀里的体声明**决定：带体请求处于 `SendingBody`（体还没发，不能直接读
    /// 响应前缀），没有体的请求处于 `WaitingResp`（请求已经整体发出）。
    pub(crate) fn new_(
        prefix: P,
        tx: ChannelTx<C>,
        rx: ChannelRx<C>,
        bump: B,
    ) -> Result<Self, ClientError> {
        let plan = BodyPlan::from_info_(prefix.body_info())?;
        let state_ = if matches!(plan, BodyPlan::Absent) {
            RoundtripState::WaitingResp
        } else {
            RoundtripState::SendingBody
        };
        Result::Ok(MptpSession {
            core_: SessionCore::new_(prefix, plan, tx, rx),
            state_,
            bump_: bump,
        })
    }

    /// 取回本会话对应的请求前缀。
    ///
    /// 它是调用者判断「下一步该发什么」的唯一依据：前缀里的 `body_info` 已经说明体是定长
    /// 还是分块、有没有体。本层不替调用者解释成业务语义。
    pub fn req_prefix(&self) -> Option<&P> {
        self.core_.request_()
    }

    /// 半关闭写端：丢弃发送半边，保留接收半边继续读回复。
    ///
    /// 对应协议 §12.1 的「写完请求后关闭写方向」。在 `SendingBody` 状态下调用会失败——
    /// 体还没发完就关写端会把请求截断。
    pub fn close_req_async<'f>(&'f mut self) -> CloseReqAsync<'f, 'f, C, P, B>
    where
        C: 'f,
    {
        CloseReqAsync::new(self)
    }

    /// 把整个会话消费掉，排出未读完的回复体，然后交出**拥有接收半边**的后缀读口。
    ///
    /// 客户端 typed Pull 需要拥有这个读口（而不是借 `Response`），否则「flux 拥有
    /// reader」会变成自引用。返回的 [`ChannelRx`](super::config::ChannelRx) 已经实现
    /// `TrBuffRead<u8>` / `TrConsumerState`，可以直接交给 `rpc_core_v1` 的类型化 flux。
    ///
    /// # Errors
    ///
    /// 会话状态不是 `PrefixReady` / `BodyReady`（还没读回复前缀）时返回
    /// [`ClientError::State`]；排空回复体失败时返回协议 / 传输错误。
    pub fn into_resp_suffix_async<'f>(self) -> IntoRespSuffixAsync<'f, 'f, C, P, B>
    where
        C: 'f,
    {
        IntoRespSuffixAsync::new(self)
    }

    /// 为有限 Push 取走发送半边：此后由 [`RequestSuffixStream`] 逐 chunk 写请求后缀。
    ///
    /// 只允许在请求前缀已写出、且请求没有 body（处于 `WaitingResp`）时调用。
    pub(crate) fn take_tx_for_suffix_(mut self) -> Result<(Self, ChannelTx<C>), ClientError> {
        if self.state_ != RoundtripState::WaitingResp {
            let actual = self.state_;
            return Result::Err(ClientError::State(StateError::Client { actual }));
        }
        let tx = self.core_.take_tx_().ok_or(StateError::ChannelTaken)?;
        self.state_ = RoundtripState::SendingSuffix;
        Result::Ok((self, tx))
    }
}

/// 服务端 / 客户端都需要的「拥有写端」的请求后缀流。
///
/// 它由 [`RequestSuffixStream::new`] 从已发出请求前缀的 [`MptpSession`] 构造：拥有会话与发送半边，
/// 逐 chunk 写请求后缀；[`finish_async`](Self::finish_async) 丢弃发送半边（半关闭），
/// 再读回复前缀，交出 [`Response`]。
///
/// 本类型只做字节搬运，不依赖 denco / 类型头；typed Push 由 `rpc_core_v1` 在其上实现。
pub struct RequestSuffixStream<C, P = RequestPrefix<DefaultBump>, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    /// 拥有接收半边与会话状态的会话；发送半边已在本类型里。
    session_: MptpSession<C, P, B>,

    /// 请求后缀发送半边；`finish` / drop 时丢弃即半关闭。
    tx_: ChannelTx<C>,
}

impl<C, P, B> RequestSuffixStream<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    /// 由已发出请求前缀的会话构造。
    ///
    /// # Errors
    ///
    /// 会话不在 `WaitingResp`（例如请求还有 body 未发）时返回 [`ClientError::State`]。
    pub fn new(session: MptpSession<C, P, B>) -> Result<Self, ClientError> {
        let (session_, tx_) = session.take_tx_for_suffix_()?;
        Result::Ok(RequestSuffixStream { session_, tx_ })
    }

    /// 借出底层发送半边，作为标准 [`TrBuffWrite`] / [`TrBuffFlush`] 使用。
    ///
    /// 调用者不需要自己准备缓冲：这里的 view 直接借用会话自带的 ring / buff。
    /// [`TrBuffFlush::close_async`] 只**半关闭请求后缀写侧**，不会读回复；
    /// 读回复仍由 [`finish_async`](Self::finish_async) 完成。
    /// 返回的 view 存活期间不能再调用 `finish_async`；先 drop view。
    pub fn writer(&mut self) -> RequestSuffixWriter<'_, ChannelTx<C>>
    where
        ChannelTx<C>: TrBuffWrite<u8>,
    {
        RequestSuffixWriter { tx_: &mut self.tx_ }
    }

    /// 追加一个请求后缀 chunk；**不**关闭写端。
    ///
    /// # Errors
    ///
    /// 写端已被 `finish` 取走时返回 [`ClientError::State`]；写失败或取消返回传输 /
    /// 协议错误。
    pub fn write_chunk_async<'f>(
        &'f mut self,
        chunk: &'f [u8],
    ) -> RequestSuffixWriteAsync<'f, 'f, C, P, B>
    where
        C: 'f,
    {
        RequestSuffixWriteAsync::new(self, chunk)
    }

    /// 半关闭请求后缀并读回复前缀，交出 [`Response`]。
    pub fn finish_async<'f>(self) -> RequestSuffixFinishAsync<'f, 'f, C, P, B>
    where
        C: 'f,
    {
        RequestSuffixFinishAsync::new(self)
    }
}

/// 借用 [`RequestSuffixStream`] 发送半边的标准 [`TrBuffWrite`] 视图。
///
/// 它不拥有会话，也不定义关闭语义：drop 视图后仍由
/// [`RequestSuffixStream::finish_async`] 半关闭并读回复。这样调用者可以直接把
/// `&mut writer` 交给 denco 编码，不必自备 `Vec` / 暂存区。
pub struct RequestSuffixWriter<'a, Tx> {
    /// 会话自带的发送半边。
    tx_: &'a mut Tx,
}

impl<'a, Tx> TrBuffTryWrite<u8> for RequestSuffixWriter<'a, Tx>
where
    Tx: TrBuffWrite<u8>,
{
    type SegmMut<'f>
        = <Tx as TrBuffTryWrite<u8>>::SegmMut<'f>
    where
        Self: 'f;

    type Err = <Tx as TrBuffTryWrite<u8>>::Err;

    fn try_write<'f>(&'f mut self, demand: &Demand<usize>) -> SomeOf<Self::SegmMut<'f>, Self::Err> {
        <Tx as TrBuffTryWrite<u8>>::try_write(self.tx_, demand)
    }
}

impl<'a, Tx> TrBuffWrite<u8> for RequestSuffixWriter<'a, Tx>
where
    Tx: TrBuffWrite<u8>,
{
    type WriteAsync<'f>
        = <Tx as TrBuffWrite<u8>>::WriteAsync<'f>
    where
        Self: 'f;

    fn write_async<'f>(&'f mut self, demand: &'f Demand<usize>) -> Self::WriteAsync<'f> {
        <Tx as TrBuffWrite<u8>>::write_async(self.tx_, demand)
    }
}

impl<'a, Tx> TrBuffTryFlush<u8> for RequestSuffixWriter<'a, Tx>
where
    Tx: TrBuffFlush<u8>,
{
    fn try_flush(&mut self) -> Result<(), Self::Err> {
        <Tx as TrBuffTryFlush<u8>>::try_flush(self.tx_)
    }

    fn close(&mut self) -> Result<(), Self::Err> {
        <Tx as TrBuffTryFlush<u8>>::close(self.tx_)
    }
}

impl<'a, Tx> TrBuffFlush<u8> for RequestSuffixWriter<'a, Tx>
where
    Tx: TrBuffFlush<u8>,
{
    type FlushAsync<'f>
        = <Tx as TrBuffFlush<u8>>::FlushAsync<'f>
    where
        Self: 'f;

    type CloseAsync<'f>
        = <Tx as TrBuffFlush<u8>>::CloseAsync<'f>
    where
        Self: 'f;

    fn flush_async(&mut self) -> Self::FlushAsync<'_> {
        <Tx as TrBuffFlush<u8>>::flush_async(self.tx_)
    }

    fn close_async(&mut self) -> Self::CloseAsync<'_> {
        <Tx as TrBuffFlush<u8>>::close_async(self.tx_)
    }
}

/// [`RequestSuffixStream::write_chunk_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(RequestSuffixWrite, pub, new(pub(super)))]
async fn request_suffix_write_async_<'f, C, P, B, K>(
    stream: &'f mut RequestSuffixStream<C, P, B>,
    chunk: &'f [u8],
    cancel: K,
) -> Result<(), ClientError>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    K: TrCancellationToken,
{
    let size = chunk.len();
    let mut src = abs_buff::SliceBuffRead::new(chunk);
    let _ = copy_sized_async_(&mut src, &mut stream.tx_, size, cancel)
        .await
        .map_err(req_copy_error_)?;
    Result::Ok(())
}

/// [`RequestSuffixStream::finish_async`] 的 step 函数。
#[gen_may_cancel_future(RequestSuffixFinish, pub, new(pub(super)))]
async fn request_suffix_finish_async_<'f, C, P, B, K>(
    stream: RequestSuffixStream<C, P, B>,
    cancel: K,
) -> Result<Response<C, P, B>, ClientError>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    let RequestSuffixStream { mut session_, tx_ } = stream;
    // 丢弃发送半边即半关闭请求后缀；服务端据此结束请求并回复。
    drop(tx_);
    let prefix = session_
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await?;
    Result::Ok(Response::from_parts_(session_, prefix))
}

/// [`MptpSession::into_resp_suffix_async`] 的 step 函数。
#[gen_may_cancel_future(IntoRespSuffix, pub, new(pub(crate)))]
async fn into_resp_suffix_async_<'f, C, P, B, K>(
    mut session: MptpSession<C, P, B>,
    cancel: K,
) -> Result<ChannelRx<C>, ClientError>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    if !matches!(
        session.state_,
        RoundtripState::PrefixReady | RoundtripState::BodyReady
    ) {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }
    let plan = session
        .core_
        .body_plan_()
        .ok_or(StateError::NoRequestPrefix)?;
    {
        let (rx, body_state) = session.core_.rx_and_body_mut_()?;
        crate::session_core_::drain_body_async_(plan, body_state, rx, cancel.child_token())
            .await
            .map_err(ClientError::Protocol)?;
    }
    session.core_.set_body_state_(BodyState::Fresh);
    session.state_ = RoundtripState::SuffixRecvReady;
    let rx = session.core_.take_rx_().ok_or(StateError::ChannelTaken)?;
    Result::Ok(rx)
}

impl<'a, C, P, B> TrRoundtripSession<'a, C> for MptpSession<C, P, B>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
{
    /// 回复体的读视图：一个类型，两种档位（由前缀决定）。
    type RespBodyRead<'f> = RespBodyRead<'f, C> where Self: 'f;

    /// 响应续流的读视图：裸字节，两种 `try_into_*` 都交出同一个额度用不完的限长视图。
    type RespSuffixRead<'f> = RespSuffixRead<'f, C> where Self: 'f;

    type Err = ClientError;

    fn state(&self) -> RoundtripState {
        self.state_
    }

    type SendReqBodyAsync<'f, R> = SendRequestBodyAsync<'f, 'f, C, P, R, B>
    where
        R: 'f + TrBuffRead<u8> + TrConsumerState,
        Self: 'f;

    fn send_req_body_async<'f, R>(
        &'f mut self,
        body: &'f mut R,
    ) -> Self::SendReqBodyAsync<'f, R>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        SendRequestBodyAsync::new(self, body)
    }

    type SendReqSuffixAsync<'f, R>
        = SendRequestSuffixAsync<'f, 'f, C, P, R, B>
    where
        R: 'f + TrBuffRead<u8> + TrConsumerState,
        Self: 'f;

    fn send_req_suffix_async<'f, R>(
        &'f mut self,
        suffix: &'f mut R,
    ) -> Self::SendReqSuffixAsync<'f, R>
    where
        R: TrBuffRead<u8> + TrConsumerState,
    {
        SendRequestSuffixAsync::new(self, suffix)
    }

    type RecvRespPrefixAsync<'f>
        = SessionRecvRespPrefixAsync<'f, 'f, C, P, B>
    where
        Self: 'f,
        'a: 'f;

    fn recv_resp_prefix_async<'f>(&'f mut self) -> Self::RecvRespPrefixAsync<'f>
    where
        'a: 'f,
    {
        SessionRecvRespPrefixAsync::new(self)
    }

    type RecvRespBodyAsync<'f>
        = SessionRecvRespBodyAsync<'f, 'f, C, P, B>
    where
        Self: 'f;

    fn recv_resp_body_async<'f>(&'f mut self) -> Self::RecvRespBodyAsync<'f> {
        SessionRecvRespBodyAsync::new(self)
    }

    type RecvSuffixAsync<'f>
        = SessionRecvSuffixAsync<'f, 'f, C, P, B>
    where
        Self: 'f;

    fn recv_resp_suffix_async<'f>(&'f mut self) -> Self::RecvSuffixAsync<'f> {
        SessionRecvSuffixAsync::new(self)
    }
}

impl<'a, C, P, B> TrMptpCloseReqSession<'a, C> for MptpSession<C, P, B>
where
    C: 'a + TrConfig<B>,
    B: 'a + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'a + TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
{
    type CloseReqAsync<'f> = CloseReqAsync<'f, 'f, C, P, B>
    where
        Self: 'f;

    fn close_req_async<'f>(&'f mut self) -> Self::CloseReqAsync<'f> {
        MptpSession::close_req_async(self)
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 关闭请求写端
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 半关闭请求写端的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(CloseReq, pub, new(pub(crate)))]
async fn session_close_req_async_<'f, C, P, B, K>(
    session: &'f mut MptpSession<C, P, B>,
    cancel: K,
) -> Result<RoundtripState, ClientError>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    K: TrCancellationToken,
{
    let _ = cancel;
    if !matches!(
        session.state_,
        RoundtripState::WaitingResp | RoundtripState::SendingSuffix
    ) {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }
    // 发送半边被丢弃即半关闭；接收半边继续留着读回复。
    let _ = session.core_.take_tx_();
    session.state_ = RoundtripState::WaitingResp;
    Result::Ok(session.state_)
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 发送请求体
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把请求体按**已写出去的前缀**里声明的传输方式搬进子流的发送半边。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SendRequestBody, pub, new(pub(crate)))]
async fn session_send_req_body_async_<'f, C, P, R, B, K>(
    session: &'f mut MptpSession<C, P, B>,
    body: &'f mut R,
    cancel: K,
) -> Result<RoundtripState, ClientError>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    R: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    if session.state_ != RoundtripState::SendingBody {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }

    let plan = session
        .core_
        .body_plan_()
        .ok_or(StateError::NoRequestPrefix)?;

    match plan {
        BodyPlan::Absent => Result::Err(ClientError::State(StateError::BodyNotDeclared)),
        BodyPlan::Sized { size_ } => {
            let tx = session.core_.tx_mut_()?;
            copy_sized_async_(body, tx, size_, cancel.child_token())
                .await
                .map_err(req_copy_error_)?;
            session.state_ = RoundtripState::WaitingResp;
            Result::Ok(session.state_)
        }
        BodyPlan::Chunked => {
            let tx = session.core_.tx_mut_()?;
            let mut encode = ChunkedEncode::new(body, tx);
            encode
                .write_all_async()
                .may_cancel_with(cancel.child_token())
                .await
                .map_err(|err| {
                    ClientError::Protocol(ProtocolError::RequestBodyWrite {
                        detail: err.to_string(),
                    })
                })?;
            session.state_ = RoundtripState::WaitingResp;
            Result::Ok(session.state_)
        }
    }
}

/// 把请求体搬运错误映射成客户端错误。
fn req_copy_error_(err: CopyError) -> ClientError {
    match err {
        CopyError::Cancelled => ClientError::Cancelled,
        CopyError::Truncated { declared, read } => {
            ClientError::Protocol(ProtocolError::RequestBodyTruncated { declared, read })
        }
        CopyError::Read { detail } => {
            ClientError::Protocol(ProtocolError::RequestBodyRead { detail })
        }
        CopyError::Write { detail } => {
            ClientError::Protocol(ProtocolError::RequestBodyWrite { detail })
        }
        CopyError::EmptySegment => ClientError::Protocol(ProtocolError::RequestBodyRead {
            detail: alloc::string::String::from("源或目标让出的段是空的，无法推进"),
        }),
    }
}

/// 把请求后缀流的搬运错误映射成客户端错误。
fn suffix_copy_error_(err: CopyError) -> ClientError {
    match err {
        CopyError::Cancelled => ClientError::Cancelled,
        CopyError::Truncated { declared, read } => {
            ClientError::Protocol(ProtocolError::SuffixTruncated { declared, read })
        }
        CopyError::Read { detail } => ClientError::Protocol(ProtocolError::SuffixRead { detail }),
        CopyError::Write { detail } => ClientError::Protocol(ProtocolError::SuffixWrite { detail }),
        CopyError::EmptySegment => ClientError::Protocol(ProtocolError::SuffixRead {
            detail: alloc::string::String::from("源或目标让出的段是空的，无法推进"),
        }),
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 发送请求后缀流
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把请求后缀流原样搬进子流的发送半边。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SendRequestSuffix, pub, new(pub(crate)))]
async fn session_send_req_suffix_async_<'f, C, P, R, B, TyTok>(
    session: &'f mut MptpSession<C, P, B>,
    suffix: &'f mut R,
    cancel: TyTok,
) -> Result<RoundtripState, ClientError>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    R: TrBuffRead<u8> + TrConsumerState,
    TyTok: TrCancellationToken,
{
    if !matches!(
        session.state_,
        RoundtripState::WaitingResp | RoundtripState::SendingSuffix
    ) {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }
    session.state_ = RoundtripState::SendingSuffix;
    let tx = session.core_.tx_mut_()?;
    copy_all_async_(suffix, tx, cancel.child_token())
        .await
        .map_err(suffix_copy_error_)?;
    session.state_ = RoundtripState::WaitingResp;
    Result::Ok(session.state_)
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 接收响应前缀 / 体 / 续流
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 读取响应前缀并**当场定下体边界**。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SessionRecvRespPrefix, pub, new(pub(crate)))]
async fn session_recv_resp_prefix_async_<'f, C, P, B, K>(
    session: &'f mut MptpSession<C, P, B>,
    cancel: K,
) -> Result<ResponsePrefix<B>, ClientError>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    K: TrCancellationToken,
{
    if !matches!(
        session.state_,
        RoundtripState::WaitingResp | RoundtripState::SendingSuffix
    ) {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }

    // 回复前缀与会话共享同一个 bump：解码时所有堆内存都从它会话自己的句柄分配，
    // 前缀因此不需要再持有第二份独立 arena。
    let arena = session.bump_.clone();
    let prefix = {
        let rx = session.core_.rx_mut_()?;
        rx.read_response_owned_async(&arena)
            .may_cancel_with(cancel.child_token())
            .await
            .map_err(|err| ClientError::Protocol(ProtocolError::ResponsePrefixDecode(err)))?
    };

    let method = session.core_.request_().map(TrRequestPrefix::method);
    let plan =
        BodyPlan::for_response_(prefix.body_info(), method).map_err(ClientError::Protocol)?;
    session.core_.set_body_plan_(plan);
    session.core_.set_body_state_(BodyState::Fresh);
    session.state_ = RoundtripState::PrefixReady;
    Result::Ok(prefix)
}

/// 取回复体的读视图。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SessionRecvRespBody, pub, new(pub(crate)))]
async fn session_recv_resp_body_async_<'f, C, P, B, TyTok>(
    session: &'f mut MptpSession<C, P, B>,
    cancel: TyTok,
) -> Result<RespBodyRead<'f, C>, ClientError>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    TyTok: TrCancellationToken,
{
    let _ = cancel;
    if session.state_ != RoundtripState::PrefixReady {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }
    let plan = session
        .core_
        .body_plan_()
        .ok_or(StateError::NoRequestPrefix)?;

    session.state_ = RoundtripState::BodyReady;
    let (rx, body_state) = session.core_.rx_and_body_mut_()?;
    Result::Ok(BodyRead::from_plan_(plan, rx, body_state))
}

/// 进入续流阶段：先把**尚未读完的体**代读丢弃，再把接收半边当作裸字节续流交出去。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SessionRecvSuffix, pub, new(pub(crate)))]
async fn session_recv_suffix_async_<'f, C, P, B, TyTok>(
    session: &'f mut MptpSession<C, P, B>,
    cancel: TyTok,
) -> Result<RespSuffixRead<'f, C>, ClientError>
where
    C: 'f + TrConfig<B>,
    B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    TyTok: TrCancellationToken,
{
    if !matches!(
        session.state_,
        RoundtripState::PrefixReady | RoundtripState::BodyReady
    ) {
        let actual = session.state_;
        return Result::Err(ClientError::State(StateError::Client { actual }));
    }

    let plan = session
        .core_
        .body_plan_()
        .ok_or(StateError::NoRequestPrefix)?;

    {
        let (rx, body_state) = session.core_.rx_and_body_mut_()?;
        crate::session_core_::drain_body_async_(plan, body_state, rx, cancel.child_token())
            .await
            .map_err(ClientError::Protocol)?;
    }
    session.core_.set_body_state_(BodyState::Fresh);
    session.state_ = RoundtripState::SuffixRecvReady;

    let (rx, _) = session.core_.rx_and_body_mut_()?;
    Result::Ok(SuffixRead::new_(rx))
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 请求体 / 后缀流：本会话的职责
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 没有请求体。
pub struct NilBody;

/// 已经序列化好的定长请求体。
///
/// 内部持有 [`SliceBuffRead`]，因此 builder 不需要额外的自我引用结构就能把
/// 「字节切片」作为一个可移动的读源交给会话。
pub struct BytesBody<'a> {
    /// 体字节读源。
    pub(crate) src_: SliceBuffRead<'a, u8>,
}

/// 定长请求体源。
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
pub struct ChunkedBody<'a, R> {
    /// 体源。
    pub(crate) src_: &'a mut R,
}

/// 没有请求后缀流。
pub struct NoSuffix;

/// 请求后缀流源。
pub struct Suffix<'a, R> {
    /// 后缀源。
    pub(crate) src_: &'a mut R,
}

/// 请求体源如何交给会话。
///
/// 体怎么序列化成字节是上层的事；本 trait 只回答「把哪个读源交给会话」。
/// `B` 是本请求 bump 的类型，`P` 是会话里请求前缀的类型。
pub trait TrBodySend<C, P = RequestPrefix<DefaultBump>, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    /// 发送 future 的类型。
    type SendAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<RoundtripState, ClientError>>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    /// 把体写进会话。
    fn send_body_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f>;
}

/// 请求后缀源如何交给会话。
pub trait TrSuffixSend<C, P = RequestPrefix<DefaultBump>, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    /// 发送 future 的类型。
    type SendAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<RoundtripState, ClientError>>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    /// 把后缀写进会话。
    fn send_suffix_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f>;
}

/// 一个立即就绪、且忽略取消令牌的可取消 future。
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
        C: 'f + TrCancellationToken;

    type MayCancelOutput = T;

    fn may_cancel_with<C>(self, _cancel: C) -> Self::MayCancelFuture<'a, C>
    where
        C: 'a + TrCancellationToken,
    {
        self
    }
}

impl<C, P, B> TrBodySend<C, P, B> for NilBody
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    type SendAsync<'f>
        = ReadyMayCancel<Result<RoundtripState, ClientError>>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    fn send_body_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f> {
        ReadyMayCancel::new(Result::Ok(session.state()))
    }
}

impl<'b, C, P, B> TrBodySend<C, P, B> for BytesBody<'b>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    type SendAsync<'f>
        = SendRequestBodyAsync<'f, 'f, C, P, SliceBuffRead<'b, u8>, B>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    fn send_body_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f> {
        session.send_req_body_async(&mut self.src_)
    }
}

impl<'b, C, P, R, B> TrBodySend<C, P, B> for SizedBody<'b, R>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SendAsync<'f>
        = SendRequestBodyAsync<'f, 'f, C, P, LimitedReader<'b, R>, B>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    fn send_body_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f> {
        let _ = self.size_;
        session.send_req_body_async(&mut self.limited_)
    }
}

impl<'b, C, P, R, B> TrBodySend<C, P, B> for ChunkedBody<'b, R>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SendAsync<'f>
        = SendRequestBodyAsync<'f, 'f, C, P, R, B>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    fn send_body_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f> {
        session.send_req_body_async(&mut *self.src_)
    }
}

impl<C, P, B> TrSuffixSend<C, P, B> for NoSuffix
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
{
    type SendAsync<'f>
        = ReadyMayCancel<Result<RoundtripState, ClientError>>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    fn send_suffix_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f> {
        ReadyMayCancel::new(Result::Ok(session.state()))
    }
}

impl<'b, C, P, R, B> TrSuffixSend<C, P, B> for Suffix<'b, R>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    R: TrBuffRead<u8> + TrConsumerState,
{
    type SendAsync<'f>
        = SendRequestSuffixAsync<'f, 'f, C, P, R, B>
    where
        Self: 'f,
        C: 'f,
        B: 'f,
        P: 'f;

    fn send_suffix_async<'f>(
        &'f mut self,
        session: &'f mut MptpSession<C, P, B>,
    ) -> Self::SendAsync<'f> {
        session.send_req_suffix_async(&mut *self.src_)
    }
}

#[allow(clippy::extra_unused_lifetimes)]
impl<C, P, B> MptpSession<C, P, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrRequestPrefix,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
{
    /// 按前缀里已经写出的体声明搬运请求体，再搬运后缀流。
    ///
    /// 这是「发请求」中**体和后缀流那一段**的唯一实现：`RequestBuilder` 只声明体头，
    /// 写出前缀后就把 arena、体源与后缀源交给会话，由会话决定要不要发体、发完再发后缀。
    ///
    /// 前缀没有声明体时状态已经是 `WaitingResp`，此时不会调用 `send_req_body_async`，
    /// 否则会撞上状态检查（例如 `.body_bytes(&[])` 把两个体头都清掉的情形）。
    pub(crate) async fn drive_body_suffix_async_<'f, TyBody, TySuffix, K>(
        &'f mut self,
        body: &'f mut TyBody,
        suffix: &'f mut TySuffix,
        cancel: K,
    ) -> Result<(), ClientError>
    where
        C: 'f + TrConfig<B>,
        B: 'f + TrBumpListAlloc + AllocatorClone + Send + Sync,
        P: 'f + TrRequestPrefix,
        TyBody: TrBodySend<C, P, B> + 'f,
        TySuffix: TrSuffixSend<C, P, B> + 'f,
        K: TrCancellationToken,
    {
        if self.state_ == RoundtripState::SendingBody {
            let _ = body
                .send_body_async(self)
                .may_cancel_with(cancel.child_token())
                .await?;
        }
        let _ = suffix
            .send_suffix_async(self)
            .may_cancel_with(cancel.child_token())
            .await?;
        Result::Ok(())
    }
}

/// [`RequestBuilder::send_async`] 的 step 函数。
///
/// builder 在这里完成任务：给出前缀、目标垛口与 per-request arena。建流、写前缀之后
/// arena 与体 / 后缀源一起进入 [`MptpSession`]，后续搬运由会话负责。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SendRequest, pub, new(pub(crate)))]
async fn send_request_async_<'a, C, TyBody, TySuffix, A, K>(
    builder: RequestBuilder<'a, C, TyBody, TySuffix, A>,
    cancel: K,
) -> Result<Response<C, RequestPrefix<A>, A>, ClientError>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
    TyBody: TrBodySend<C, RequestPrefix<A>, A> + 'a,
    TySuffix: TrSuffixSend<C, RequestPrefix<A>, A> + 'a,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState,
    K: TrCancellationToken,
{
    let mut parts = builder.into_parts_();
    let dock = parts.dock_.unwrap_or_else(C::default_serving_dock);
    let mut session = parts
        .client_
        .request_to_dock_async(dock, parts.prefix_, parts.alloc_)
        .may_cancel_with(cancel.child_token())
        .await?;

    session
        .drive_body_suffix_async_(&mut parts.body_, &mut parts.suffix_, cancel.child_token())
        .await?;
    session
        .close_req_async()
        .may_cancel_with(cancel.child_token())
        .await?;

    let prefix = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await?;

    Result::Ok(Response::from_parts_(session, prefix))
}

#[cfg(test)]
mod tests_ {
    //! 会话状态机中**纯本地**的那部分判定。
    //!
    //! 这里刻意不建连接：体边界的判定只依赖「前缀给出的传输声明」与「本端请求的方法」，
    //! 两者都是纯数据，不需要真实子流。
    //!
    //! Unit tests for the purely local half of the session state machine. The boundary
    //! decision depends only on the transport declaration and the request method, so no
    //! real channel is involved here.

    use abs_mptp::{
        messaging::BodyInfo,
        spec::access_method::AccessMethod,
    };
    use anylr::EitherOf;

    use super::*;
    use crate::x_deps::anylr;

    /// 测试体边界判定把三种传输声明各归各位。
    /// Test that the body-boundary decision maps each transport declaration to its own plan.
    ///
    /// - 手段：分别以「没有体」「定长 12 字节」「分块」三种声明调用 `BodyPlan::from_info_`。
    /// - 判断：三次判定依次为 `Absent` / `Sized { size_: 12 }` / `Chunked`。
    ///
    /// - Means: call `BodyPlan::from_info_` with the absent / sized-12 / chunked declarations.
    /// - Verdict: the plans are `Absent`, `Sized { size_: 12 }` and `Chunked`.
    #[test]
    fn body_plan_maps_declarations_() {
        assert_eq!(
            BodyPlan::from_info_(BodyInfo::NilBody).expect("没有体应当判成 Absent"),
            BodyPlan::Absent
        );
        assert_eq!(
            BodyPlan::from_info_(BodyInfo::FixedLength(EitherOf::Right("12")))
                .expect("文本形态的定长 12 应当判成 Sized"),
            BodyPlan::Sized { size_: 12usize }
        );
        assert_eq!(
            BodyPlan::from_info_(BodyInfo::FixedLength(EitherOf::Left(12)))
                .expect("数字形态的定长 12 应当判成 Sized"),
            BodyPlan::Sized { size_: 12usize }
        );
        assert_eq!(
            BodyPlan::from_info_(BodyInfo::ChunkedData).expect("分块应当判成 Chunked"),
            BodyPlan::Chunked
        );
    }

    /// 测试 `Head` / `Drop` 的回复声明了体时按协议违规当场失败。
    /// Test that a declared body on a `Head` / `Drop` response fails as a protocol violation.
    ///
    /// - 手段：对 `Head` 与 `Drop` 两个方法分别给出「定长 8」与「分块」两种带体声明。
    /// - 判断：六次调用全部返回 `Err(ProtocolError::ResponseBodyOnHeadOrDrop)`。
    ///
    /// - Means: with the `Head` and `Drop` methods, call `BodyPlan::for_response_` on both
    ///   sized forms and a chunked declaration.
    /// - Verdict: all six calls return `Err(ProtocolError::ResponseBodyOnHeadOrDrop)`.
    #[test]
    fn body_plan_rejects_body_on_head_and_drop_() {
        for method in [AccessMethod::Head, AccessMethod::Drop] {
            for info in [
                BodyInfo::FixedLength(EitherOf::Right("8")),
                BodyInfo::FixedLength(EitherOf::Left(8)),
                BodyInfo::ChunkedData,
            ] {
                let res = BodyPlan::for_response_(info, Option::Some(method));
                assert!(
                    matches!(
                        res,
                        Result::Err(ProtocolError::ResponseBodyOnHeadOrDrop { .. })
                    ),
                    "{method:?} 的回复带体（{info:?}）应当报协议违规，实际是 {res:?}"
                );
            }
        }
    }

    /// 测试定长声明不是合法长度时当场失败，而不是把非法值当成长度 0。
    /// Test that a malformed `Body_Size` fails instead of silently becoming zero bytes.
    ///
    /// - 手段：给出 `FixedLength(Str("12x"))` 与 `FixedLength(Str(""))` 两个非法声明。
    /// - 判断：两次都返回 `Err(ProtocolError::InvalidBodySize)`。
    ///
    /// - Means: feed the malformed declarations `FixedLength(Str("12x"))` and
    ///   `FixedLength(Str(""))`.
    /// - Verdict: both return `Err(ProtocolError::InvalidBodySize)`.
    #[test]
    fn body_plan_rejects_malformed_size_() {
        for text in ["12x", ""] {
            let res = BodyPlan::for_response_(
                BodyInfo::FixedLength(EitherOf::Right(text)),
                Option::Some(AccessMethod::View),
            );
            assert!(
                matches!(res, Result::Err(ProtocolError::InvalidBodySize { .. })),
                "非法长度声明 {text:?} 应当报错，实际是 {res:?}"
            );
        }
    }

    /// 测试「没有体」在状态机里也是一个**明确的**边界，而不是「不知道」。
    /// Test that an absent body is an explicit boundary rather than an unknown one.
    ///
    /// - 手段：以 `NilBody` 判定一次，并与 `Chunked` 的判定做比较。
    /// - 判断：`Absent` 与 `Chunked` 不相等，且 `Absent` 不是 `Sized`。
    ///
    /// - Means: decide once with `NilBody` and compare it against the chunked decision.
    /// - Verdict: `Absent` differs from `Chunked` and is not a `Sized`.
    #[test]
    fn absent_body_is_its_own_boundary_() {
        let absent = BodyPlan::from_info_(BodyInfo::NilBody).expect("没有体应当判成 Absent");
        let chunked = BodyPlan::from_info_(BodyInfo::ChunkedData).expect("分块应当判成 Chunked");
        assert_ne!(absent, chunked);
        assert!(!matches!(absent, BodyPlan::Sized { .. }));
    }
}
