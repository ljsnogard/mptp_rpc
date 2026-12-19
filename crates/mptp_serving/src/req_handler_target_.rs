//! 旧 [`TrReqHandler`] 到 [`TrEndpointHandler`] 的适配器。
//!
//! 旧 handler 按值拿走两个 channel 半边并自行收尾；本适配器把 [`ServingSession::take_parts`]
//! 的产物交给它，再把其错误映射为 [`ServeError::Target`]，从而让旧 handler 无改动地挂在
//! [`RadixRouter`] 上。
//!
//! # `req_handler_target_`: adapt the legacy handler
//!
//! Wraps an old `TrReqHandler` as a `TrEndpointHandler` so legacy handlers can be mounted on
//! the new router without change.
//!
//! 注意：对象安全扩展返回的 [`HandlerFuture`](crate::HandlerFuture) **不带 `Send`**（见
//! integration-decisions 的 !Send 结论），因此本适配器对传输不做 `Send` 假设；旧的
//! `TrReqHandler` 无论其 future 是否 `Send`，只要 handler 类型本身 `Send + Sync` 即可
//! 挂到 [`RadixRouter`] 上。

use alloc::string::ToString;
use core::alloc::AllocatorClone;

use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{
    ServeError, StateError,
    serving::{TrReqHandler, config::TrConfig},
};

use super::{context_::MptpContext, handler_::TrEndpointHandler};

/// 把一个旧 [`TrReqHandler`] 包成新框架的终端处理器。
pub struct ReqHandlerTarget<H> {
    /// 被适配的旧 handler。
    handler_: H,
}

impl<H> ReqHandlerTarget<H> {
    /// 包住一个旧 handler。
    pub const fn new(handler: H) -> Self {
        ReqHandlerTarget { handler_: handler }
    }

    /// 取回被适配的 handler。
    pub const fn handler(&self) -> &H {
        &self.handler_
    }
}

impl<C, H, S, B> TrEndpointHandler<C, S, (), B> for ReqHandlerTarget<H>
where
    C: TrConfig<B> + 'static,
    S: 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    H: TrReqHandler<C, B> + Send + Sync + 'static,
    H::Err: 'static,
{
    async fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, S, (), B>,
    ) -> Result<(), ServeError>
    where
        'f: 'x,
    {
        let method = ctx.method();
        let Option::Some((tx, rx, mut headers, location)) = ctx.session_mut().take_parts() else {
            return Result::Err(ServeError::State(StateError::ChannelTaken));
        };
        self.handler_
            .handle_async(method, &location, &mut headers, tx, rx)
            .await
            .map_err(|err| ServeError::Target {
                detail: err.to_string(),
            })
    }
}
