//! 服务端的单一 handler 契约。
//!
//! `mptp_smux` 在服务端只认**一个** handler：路由、鉴权、方法分派都由它内部决定。
//! 框架只负责把一条已经解码好请求前缀的 [`ServingSession`] 交给它，并在它返回后兜底
//! 写 `500`、收尾。
//!
//! 旧式 [`TrReqHandler`] 通过 [`LegacyHandler`] 适配：它拿走两个半边自行收尾，
//! 框架不再插手。
//!
//! # `handler_`: the single server handler
//!
//! `mptp_smux` has exactly one server handler. Routing, authentication and method
//! dispatch live inside it. The framework only hands over a decoded `ServingSession`,
//! writes a fallback `500` when needed, and finishes the channel. The old
//! The old `TrReqHandler` is adapted through [`LegacyHandler`].

use alloc::string::ToString;
use core::alloc::AllocatorClone;

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::spec::access_method::AccessMethod;
use gen_mcf2::gen_may_cancel_future;

use bumplist_alloc::TrBumpListAlloc;

use super::{
    config::{self as srv_config, ChannelRx, ChannelTx, TrConfig},
    session_::ServingSession,
};
use crate::{
    BumpListAlloc,
    error_::{ServeError, StateError},
    method_set_::MethodSet,
    x_deps::{abs_cancel, abs_mptp, gen_mcf2},
};

/// 旧式路径级 handler：在一条子流上响应某个具体路径的任意方法请求。
///
/// 这条契约把两个 channel 半边**按值**交给 handler，收尾也由 handler 负责；框架不再在
/// handler 返回后替它 `drop(tx)` / drain `rx`。标准收尾顺序是：
///
/// ```text
/// 写回复 → 半关闭 tx → 读完 rx → 释放 rx
/// ```
///
/// 协议层不再提供这条契约（[`abs_mptp`] 只保留 [`srv_config`] 与会话形状），因此它落在
/// 本 crate：`LegacyHandler` 是它的唯一适配器。
pub trait TrReqHandler<C, B = BumpListAlloc>
where
    C: srv_config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 一次请求的 future。
    ///
    /// `'f` 是对 handler / 头表的借用；头表的值类型由 arena 句柄 `BumpListAlloc<B>`
    /// 决定，不再需要额外的 arena 生命周期。
    type HandleAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<(), Self::Err>>
    where
        Self: 'f,
        B: 'f;

    type Err: core::error::Error;

    /// 处理一次已经完成请求头解码的 MPTP 请求。
    ///
    /// 两个 channel 半边按值传入；handler 返回前必须完成（或转交给 worker 完成）收尾。
    fn handle_async<'f>(
        &'f self,
        method: AccessMethod,
        location: &'f str,
        headers: &'f mut srv_config::ReqHeaders<B>,
        chan_tx: ChannelTx<C>,
        chan_rx: ChannelRx<C>,
    ) -> Self::HandleAsync<'f>;
}

/// 服务端单一 handler。
pub trait TrServeHandler<C, B = BumpListAlloc>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// handler 自己的错误。
    type Err: core::error::Error;

    /// 本 handler 支持的方法集合；缺省为全部。
    ///
    /// 框架在调用 [`Self::handle_async`] 前检查；不在集合内直接写 `405` + `Allow`，
    /// 不进入 handler。
    fn allowed_methods(&self) -> MethodSet {
        MethodSet::ALL
    }

    type HandleAsync<'f>: TrMayCancel<'f, MayCancelOutput = Result<(), Self::Err>>
    where
        Self: 'f,
        C: 'f,
        B: 'f;

    /// 一次请求的处理入口。
    ///
    /// `'f` 是对 handler 与会话的借用；会话自己持有 arena 句柄，因此不需要额外的
    /// arena 生命周期参数。
    fn handle_async<'f>(
        &'f self,
        method: AccessMethod,
        session: &'f mut ServingSession<C, B>,
    ) -> Self::HandleAsync<'f>;
}

/// 旧 [`TrReqHandler`] 的适配器。
///
/// 它把 `ServingSession` 的两个半边、头表与位置按值交给旧 handler；旧 handler 负责
/// 写回复与收尾。框架看到会话的两个半边已经被取走，就不再兜底或 finish。
pub struct LegacyHandler<H> {
    /// 被适配的旧 handler。
    handler_: H,
}

impl<H> LegacyHandler<H> {
    /// 包住一个旧 handler。
    pub const fn new(handler: H) -> Self {
        LegacyHandler { handler_: handler }
    }

    /// 取回被适配的 handler。
    pub const fn handler(&self) -> &H {
        &self.handler_
    }
}

impl<C, H, B> TrServeHandler<C, B> for LegacyHandler<H>
where
    C: TrConfig<B>,
    H: TrReqHandler<C, B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    type Err = ServeError;

    type HandleAsync<'f>
        = LegacyHandleAsync<'f, 'f, C, H, B>
    where
        Self: 'f,
        C: 'f,
        B: 'f;

    fn handle_async<'f>(
        &'f self,
        method: AccessMethod,
        session: &'f mut ServingSession<C, B>,
    ) -> Self::HandleAsync<'f> {
        LegacyHandleAsync::new(self, method, session)
    }
}

/// [`LegacyHandler::handle_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(LegacyHandle, pub, new(pub(crate)))]
async fn legacy_handle_async_<'f, C, H, B, K>(
    handler: &'f LegacyHandler<H>,
    method: AccessMethod,
    session: &'f mut ServingSession<C, B>,
    cancel: K,
) -> Result<(), ServeError>
where
    C: TrConfig<B>,
    H: TrReqHandler<C, B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    K: TrCancellationToken,
{
    let Some((tx, rx, mut headers, location)) = session.take_parts() else {
        return Result::Err(ServeError::State(StateError::ChannelTaken));
    };
    handler
        .handler_
        .handle_async(method, &location, &mut headers, tx, rx)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| ServeError::Target {
            detail: err.to_string(),
        })?;
    Result::Ok(())
}
