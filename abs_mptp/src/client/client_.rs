use abs_cancel::TrMayCancel;

use crate::{
    messaging::TrRequestPrefix,
    x_deps::abs_cancel,
};
use super::roundtrip_::TrRoundtripSession;

/// MPTP 客户端。和 RPC 客户端不同，MPTP 客户端不对具体业务类型负责，只
/// 负责完成 MPTP 协议层面的数据手法和消息解析。不参与任何任何 RPC 业务。
pub trait TrMptpClient {
    type Roundtrip: TrRoundtripSession;

    type ReqPrefix: TrRequestPrefix;
    type ReqErr: core::error::Error;

    /// 开一个 channel 然后向对端发送一个请求。如果发送成功，返回一个关于这个请求
    /// 的会话对象。
    fn request_roundtrip_async<'f, P>(
        &'f self,
        prefix: P,
    ) -> impl TrMayCancel<'f,
        MayCancelOutput = Result<Self::Roundtrip, Self::ReqErr>,
    > where
        P: Into<Self::ReqPrefix>;
}
