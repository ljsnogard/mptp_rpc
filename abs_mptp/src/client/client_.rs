use abs_cancel::TrMayCancel;

use super::{config as client_config, roundtrip_::TrRoundtripSession};
use crate::x_deps::abs_cancel;

/// MPTP 客户端。和 RPC 客户端不同，MPTP 客户端不对具体业务类型负责，只
/// 负责完成 MPTP 协议层面的数据收发和消息解析，不参与任何 RPC 业务。
///
/// 会话类型通过 [`Self::Roundtrip`] 表达：它带生命周期，因为一次请求的前缀与体
/// 视图可能借用 per-request arena 或连接缓冲。
pub trait TrMptpClient {
    /// 本端连接与内存策略的配置契约。
    type Config: client_config::TrConfig;

    /// 一次请求对应的会话对象。
    type Roundtrip<'f>: TrRoundtripSession<'f, Self::Config>
    where
        Self: 'f;

    type ReqErr: core::error::Error;

    /// 建流并交出请求前缀的异步类型。
    type RequestAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<Self::Roundtrip<'f>, Self::ReqErr>>
    where
        Self: 'f;

    /// 开一个 channel 然后向对端发送一个请求；成功时返回围绕该请求的会话对象。
    fn request_roundtrip_async<'f>(
        &'f self,
        prefix: client_config::ReqPrefix<'f, Self::Config>,
    ) -> Self::RequestAsync<'f>;
}
