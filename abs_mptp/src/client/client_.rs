use abs_cancel::TrMayCancel;

use crate::{messaging::TrRequestPrefix, x_deps::abs_cancel};
use super::{config as client_config, roundtrip_::TrRoundtripSession};

/// MPTP 客户端。和 RPC 客户端不同，MPTP 客户端不对具体业务类型负责，只
/// 负责完成 MPTP 协议层面的数据收发和消息解析，不参与任何 RPC 业务。
///
/// 会话类型通过 [`Self::Roundtrip`] 表达：它带生命周期，因为一次请求的前缀与体
/// 视图可能借用 per-request arena 或连接缓冲。
pub trait TrMptpClient {
    /// 本端连接与内存策略的配置契约。
    type Config: client_config::TrConfig;

    /// 一次请求对应的会话对象。
    type Roundtrip<'f, R>: TrRoundtripSession<'f, Self::Config>
    where
        R: 'f + TrRequestPrefix,
        Self: 'f;

    type Err: core::error::Error;

    /// 建流并交出请求前缀的异步类型。
    type RequestAsync<'f, P>: TrMayCancel<'f, MayCancelOutput =
        Result<Self::Roundtrip<'f, P>, Self::Err>>
    where
        P: 'f + TrRequestPrefix,
        Self: 'f;

    /// 开一个 channel 然后向对端发送一个请求；成功时返回围绕该请求的会话对象。
    /// 此类会话通常最多只有一端保持长期发送数据，或者请求结束后就关闭子流。
    fn request_roundtrip_async<'f, P>(
        &'f self,
        prefix: P,
    ) -> Self::RequestAsync<'f, P>
    where
        P: 'f + TrRequestPrefix;
}
