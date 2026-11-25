use abs_cancel::TrMayCancel;

use crate::{
    messaging::{TrResponsePrefix, content::{TrMptpContRecv, TrMptpContSend}},
    x_deps::abs_cancel,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RoundtripState {
    /// 准备发送请求体
    SendingBody,

    /// 准备发送后缀流（用于Push 或者 Call）
    SendingSuffix,

    /// 请求已整体发出，等待对端回复
    WaitingResp,

    /// 响应已到达，且会话状态就绪可以接收
    PrefixReady,

    /// 回复存在回复体且会话状态就绪可以接收
    BodyReady,

    /// 会话存在 Suffix Stream 且就绪可以接收
    SuffixReady,

    /// 会话已结束（可能出错或者没有出错）
    Terminated,
}

/// 一个与对端之间的往返式会话对象。通常一个往返会话就是围绕一个 abs_smux 概念
/// 里的 channel 进行的通信过程。通常一个会话对象也是其请求和答复等各类衍生对象
/// 生命周期的存活根。
pub trait TrRoundtripSession {
    type RespBodyRead<'f>: 'f + TrMptpContRecv where Self: 'f;

    type RespPrefix<'f>: 'f + TrResponsePrefix where Self: 'f;

    type RespSuffixRead<'f>: 'f + TrMptpContRecv where Self: 'f;

    type Err: core::error::Error;

    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
    // -- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

    fn state(&self) -> RoundtripState;

    fn send_req_body_async<'f, B>(
        &'f mut self,
        body: B,
    ) -> impl TrMayCancel<'f,
        MayCancelOutput = Result<RoundtripState, Self::Err>,
    > where
        B: TrMptpContSend;

    fn send_req_suffix_async<'f, S>(
        &'f mut self,
        suffix: S,
    ) -> impl TrMayCancel<'f,
        MayCancelOutput = Result<RoundtripState, Self::Err>,
    > where
        S: TrMptpContSend;

    /// 接收对端就本次请求给出的响应前缀（状态码 + 头）。
    fn recv_resp_prefix_async<'f>(
        &'f mut self,
    ) -> impl TrMayCancel<'f,
        MayCancelOutput = Result<Self::RespPrefix<'f>, Self::Err>>;

    /// 读取回复体。如果在调用时并非处于能读取回复体的状态则报错。
    fn recv_resp_body_async<'f>(
        &'f mut self,
    ) -> impl TrMayCancel<'f,
        MayCancelOutput = Result<Self::RespBodyRead<'f>, Self::Err>>;

    /// 读取本次回复的后缀流。如果在调用时并非处于能读取后缀流的状态则报错。
    fn recv_resp_suffix_async<'f>(
        &'f mut self,
    ) -> impl TrMayCancel<'f,
        MayCancelOutput = Result<Self::RespSuffixRead<'f>, Self::Err>>;
}
