//! 分层 router 作为单一 [`TrServeHandler`] 的胶水。
//!
//! `mptp_smux` 的 `MptpServlet` 只认一个 [`TrServeHandler`]。本模块让 [`RadixRouter`]
//! 实现该 trait：匹配 → 调用端点 handler；`405` 与根兜底都在这里收口，收尾仍由 servlet
//! 兜底。
//!
//! `location` 按资源路径处理：请求入口在这里统一做一次 canonical path 规范化，
//! 路由器与 `MptpContext` 共用这份结果；路由器不解析 RFC 3986 request target，
//! 带 authority / scheme 的形态不会被当作 `/path` 命中。
//!
//! # `serve_handler_`: the router as a single handler
//!
//! This makes [`RadixRouter`] a [`TrServeHandler`] so it can be handed to `MptpServlet`.
//! Matching, `405` and the root fallback are handled here; teardown stays with the servlet.

use core::alloc::AllocatorClone;

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::spec::{Status, StdHeaderKey, access_method::AccessMethod};
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_smux::{
    HeaderKey, HeaderVal, ResponsePrefix, ServeError,
    serving::{K_TMP_ALLOW_HEADER_KEY, ServingSession, TrServeHandler, config::TrConfig},
};
use mptp_wire::path::normalize_path;

use super::{
    MatchOutcome, MptpContext, RadixRouter, RequestState, RouteParams, TrRouteMatcher,
    router_::ErrorHook,
};
use crate::x_deps::{abs_cancel, abs_mptp, gen_mcf2, mptp_wire};

impl<C, B> TrServeHandler<C, B> for RadixRouter<C, B>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    type Err = ServeError;

    type HandleAsync<'f>
        = RouterHandleAsync<'f, 'f, C, B>
    where
        Self: 'f,
        C: 'f,
        B: 'f;

    fn handle_async<'f>(
        &'f self,
        method: AccessMethod,
        session: &'f mut ServingSession<C, B>,
    ) -> Self::HandleAsync<'f> {
        RouterHandleAsync::new(self, method, session)
    }
}

/// [`RadixRouter`] 作为 [`TrServeHandler`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(RouterHandle, pub, new(pub(crate)))]
async fn router_handle_async_<'f, C, B, K>(
    router: &'f RadixRouter<C, B>,
    method: AccessMethod,
    session: &'f mut ServingSession<C, B>,
    cancel: K,
) -> Result<(), ServeError>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
    K: TrCancellationToken,
{
    // 请求级 bump 直接克隆当前会话的 arena：同一请求的位置、路由参数、请求状态以及
    // handler / 中间件 future 都从会话 arena 分配；默认 arena 使用 BigPage，可容纳
    // 任意大小的 future。
    let bump = session.allocator();
    // 克隆并规范化 location：匹配结果的 params 借用 location，而调用 handler 需要
    // `&mut session`；两者不能同时借 session，因此把 canonical path 放到请求级 bump
    // 上（带分配器的 String）。路由入口统一规范化一次，路由、上下文与中间件共用。
    // location 是路径字符串；不解析 scheme / authority。
    let location = normalize_path(session.location(), bump.clone());
    // 请求级运行期状态：每请求新建空容器，中间件写入、处理器/提取器读取；随本次请求
    // 结束整体释放。状态类型不再由 router 的类型参数决定，也不再要求 `Default`。
    let mut request_state = RequestState::new_in(bump.clone());

    match router.match_route(method, &location) {
        MatchOutcome::Found {
            value: endpoint,
            params,
        } => {
            let cancel = router.cancel_token();
            let mut ctx = MptpContext::new_(
                bump,
                method,
                &location,
                params,
                session,
                router.connection_services(),
                &mut request_state,
                cancel,
            );
            let result = router.pipeline().run(endpoint, &mut ctx).await;
            settle_reply_(&mut ctx, result, router.error_hook_()).await
        }
        MatchOutcome::MethodNotAllowed { allowed } => {
            let Result::Ok(allow_key) = StdHeaderKey::try_from(K_TMP_ALLOW_HEADER_KEY) else {
                // 0x9E 必须留在 `abs_mptp` 白名单里；万一被移除，按方法不允许上报而不是
                // 静默丢掉 `Allow` 头。
                return Result::Err(ServeError::NotAllowed {
                    method,
                    allow: allowed,
                });
            };
            let mut prefix = ResponsePrefix::new(Status::MethodNotAllowed);
            prefix.headers_mut(session.allocator().clone()).set(
                HeaderKey::from(allow_key),
                HeaderVal::from_text(
                    allowed.to_allow_value().as_str(),
                    session.allocator().clone(),
                ),
            );
            session
                .response_prefix(prefix)
                .no_body_async()
                .may_cancel_with(cancel.child_token())
                .await?;
            let _ = session
                .finish_async()
                .may_cancel_with(cancel.child_token())
                .await?;
            Result::Ok(())
        }
        MatchOutcome::Root => {
            let params = RouteParams::empty();
            let cancel = router.cancel_token();
            let mut ctx = MptpContext::new_(
                bump,
                method,
                &location,
                params,
                session,
                router.connection_services(),
                &mut request_state,
                cancel,
            );
            let result = router.root().handle_bump(&mut ctx).await;
            settle_reply_(&mut ctx, result, router.error_hook_()).await
        }
    }
}

/// 收尾一次请求的回复：错误上报 + 未回复兜底 500。
///
/// 设计稿 §7④/⑤：处理器返回 `Ok` 但没写回复、或返回错误但还没写回复时，框架补一个
/// `500 Internal Server Error` 的无体回复；错误本身只经观测回调上报，**不**写到线上。
/// 已经写出回复前缀的请求不再改写状态码（回复已经开始，改不了）。
async fn settle_reply_<'f, C, B>(
    ctx: &mut MptpContext<'f, C, B>,
    result: Result<(), ServeError>,
    hook: Option<&ErrorHook>,
) -> Result<(), ServeError>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    if let Result::Err(err) = result
        && let Option::Some(hook) = hook
    {
        hook(&err);
    }
    if !ctx.reply_written() {
        ctx.session_mut()
            .response(Status::InternalServerError)
            .no_body_async()
            .await?;
    }
    Result::Ok(())
}
