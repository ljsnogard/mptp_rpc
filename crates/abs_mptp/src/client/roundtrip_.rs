use abs_buff::{TrBuffRead, buffer::TrConsumerState};

use super::config as client_config;
use crate::x_deps::abs_cancel::TrMayCancel;
use crate::{messaging::content::TrMptpContRecv, x_deps::abs_buff};

#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RoundtripState {
    /// 准备发送请求体。
    SendingBody,

    /// 准备发送后缀流（用于 Push 或者 Call）。
    SendingSuffix,

    /// 请求已整体发出，等待对端回复。
    WaitingResp,

    /// 响应已到达，且会话状态就绪可以接收。
    PrefixReady,

    /// 回复存在回复体且会话状态就绪可以接收。
    BodyReady,

    /// 会话存在 Suffix Stream 待接收且已就绪可以接收。
    SuffixRecvReady,

    /// 会话存在 Suffix Stream 待发送且已就绪可以发送
    SuffixSendReady,

    /// 双向双工 Suffix Stream 模式已就绪，可以双向二进制流收发。
    /// 此时 MPTP 已退场，下一步只能通过子流关闭来终止（Terminated）
    SuffixDuplexReady,

    /// 会话已结束（可能出错或者没有出错）。
    Terminated,
}

/// 一个与对端之间的往返式会话对象。通常一个往返会话就是围绕一个 `abs_smux` 概念
/// 里的 channel 进行的通信过程。会话对象也是其请求 / 答复等衍生对象生命周期的
/// 存活根。
///
/// # 为什么要生命周期与配置参数
///
/// 会话在 [`Self::recv_resp_prefix_async`] 里返回的响应前缀可能借用会话自己持有的
/// 存储，因此 trait 带 `'a`；配置参数 `C` 则把「响应前缀长什么样」钉在调用方的
/// 配置上，而不是假定某一具体线上类型。
pub trait TrRoundtripSession<'a, C>
where
    C: client_config::TrConfig,
    Self: 'a,
{
    /// 回复体的读视图：定长 / 分块二选一。
    type RespBodyRead<'f>: 'f + TrMptpContRecv where Self: 'f;

    /// 回复后缀流的读视图。
    type RespSuffixRead<'f>: 'f + TrMptpContRecv where Self: 'f;

    type Err: core::error::Error;

    fn state(&self) -> RoundtripState;

    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
    // 发送请求体 / 后缀流
    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

    type SendReqBodyAsync<'f, R>: TrMayCancel<'f, MayCancelOutput =
        Result<RoundtripState, Self::Err>>
    where
        R: 'f + TrBuffRead<u8> + TrConsumerState,
        Self: 'f;

    fn send_req_body_async<'f, R>(
        &'f mut self,
        body: &'f mut R,
    ) -> Self::SendReqBodyAsync<'f, R>
    where
        R: TrBuffRead<u8> + TrConsumerState;

    type SendReqSuffixAsync<'f, R>: TrMayCancel<'f, MayCancelOutput =
        Result<RoundtripState, Self::Err>>
    where
        R: 'f + TrBuffRead<u8> + TrConsumerState,
        Self: 'f;

    fn send_req_suffix_async<'f, R>(
        &'f mut self,
        suffix: &'f mut R,
    ) -> Self::SendReqSuffixAsync<'f, R>
    where
        R: TrBuffRead<u8> + TrConsumerState;

    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
    // 接收回复
    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

    /// 接收对端就本次请求给出的响应前缀（状态码 + 头）。
    ///
    /// 返回的是**响应**前缀（`RespPrefix`）：它与本端发出的请求前缀是两个独立的
    /// 类型——对端可能由另一份代码编译、独立升级。
    type RecvRespPrefixAsync<'f>: TrMayCancel<'f, MayCancelOutput =
        Result<client_config::RespPrefix<'a, C>, Self::Err>>
    where
        Self: 'f,
        'a: 'f;

    /// 接收对端就本次请求给出的响应前缀（状态码 + 头）。
    fn recv_resp_prefix_async<'f>(&'f mut self) -> Self::RecvRespPrefixAsync<'f>
    where
        'a: 'f;

    type RecvRespBodyAsync<'f>: TrMayCancel<'f, MayCancelOutput =
        Result<Self::RespBodyRead<'f>, Self::Err>>
    where
        Self: 'f;

    /// 读取回复体。调用时并非处于能读取回复体的状态则报错。
    fn recv_resp_body_async<'f>(&'f mut self) -> Self::RecvRespBodyAsync<'f>;

    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
    // 接收后缀流
    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

    type RecvSuffixAsync<'f>: TrMayCancel<'f, MayCancelOutput =
        Result<Self::RespSuffixRead<'f>, Self::Err>>
    where
        Self: 'f;

    /// 读取本次回复的后缀流。调用时并非处于能读取后缀流的状态则报错。
    fn recv_resp_suffix_async<'f>(&'f mut self) -> Self::RecvSuffixAsync<'f>;
}

/// 可以显式半关闭请求写端的往返会话。
///
/// `TrRoundtripSession` 只描述请求体 / 后缀与回复方向的能力；有些实现会在等待回复前缀时
/// 自动半关闭写端，另一些实现则需要调用方显式完成。本子 trait 把“显式半关闭请求写端”
/// 作为可选能力独立出来，供通用请求构建层在发送完请求体与后缀后调用。
///
/// # Examples
///
/// ```
/// use abs_mptp::client::{TrMptpCloseReqSession, TrRoundtripSession};
///
/// fn assert_closeable<'a, C, S>()
/// where
///     C: abs_mptp::client::config::TrConfig,
///     S: TrRoundtripSession<'a, C> + TrMptpCloseReqSession<'a, C>,
/// {
/// }
/// ```
pub trait TrMptpCloseReqSession<'a, C>: TrRoundtripSession<'a, C>
where
    C: client_config::TrConfig,
    Self: 'a,
{
    /// 半关闭请求写端的异步类型。
    type CloseReqAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<RoundtripState, Self::Err>>
    where
        Self: 'f;

    /// 半关闭请求写端；会话处于可关闭状态时返回关闭后的会话状态。
    fn close_req_async<'f>(&'f mut self) -> Self::CloseReqAsync<'f>;
}
