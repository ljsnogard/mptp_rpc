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
//! 注意：`TrEndpointHandler` 的 future **不带 `Send`**（见 integration-decisions 的 !Send
//! 结论），因此本适配器对传输不做 `Send` 假设；旧的 `TrReqHandler` 无论其 future 是否
//! `Send`，只要 handler 类型本身 `Send + Sync` 即可挂到 [`RadixRouter`] 上。

use alloc::string::ToString;

use bumplist_alloc::TrBumpListAlloc;
use core::alloc::AllocatorClone;
use mptp_smux::{
    ServeError, StateError,
    serving::{TrReqHandler, config::TrConfig},
};

use super::{
    bump_future_,
    context_::MptpContext,
    handler_::{HandlerFuture, TrEndpointHandler},
};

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
    fn handle<'f, 'x, 'a>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, S, (), B>,
    ) -> HandlerFuture<'x, B>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        let method = ctx.method();
        // 先同步取走两半，再装箱：异步块只捕获拥有所有权的两半与 handler 引用，
        // 不需要 `&mut ServingSession` 满足 `Send`。
        let Option::Some((tx, rx, mut headers, location)) = ctx.session_mut().take_parts() else {
            return bump_future_(bump, async {
                Result::Err(ServeError::State(StateError::ChannelTaken))
            });
        };
        bump_future_(bump, async move {
            self.handler_
                .handle_async(method, &location, &mut headers, tx, rx)
                .await
                .map_err(|err| ServeError::Target {
                    detail: err.to_string(),
                })
        })
    }
}
