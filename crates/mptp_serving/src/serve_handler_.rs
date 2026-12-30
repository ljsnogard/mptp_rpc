//! 分层 router 作为单一 [`TrServeHandler`] 的胶水。
//!
//! `mptp_smux` 的 `MptpServlet` 只认一个 [`TrServeHandler`]。本模块让 [`RadixRouter`]
//! 实现该 trait：匹配 → 把派发视图写入 [`MptpContext`] → 跑中间件管线 →
//! [`settle_reply_`] 收尾。
//!
//! ## 三分支一条管线
//!
//! 匹配结果的三个分支都走 `router.pipeline().run(endpoint, &mut ctx)`，随后统一由
//! `settle_reply_` 上报错误，并在尚未写出回复时兜底 `500`：
//!
//! - `Found`：真实端点；路由视图 `kind = Matched`、`allowed = NONE`、候选为 `None`。
//! - `MethodNotAllowed`：空元数据的合成 405 端点；路由视图 `kind = MethodNotAllowed`、
//!   `allowed` 取匹配结果的允许集合、候选取 `router.route_candidates(&location)`；
//!   命中参数从候选视图克隆进 `ctx.route()`（没有候选视图时是空参数表）。
//! - `Root`：包装根 handler 的空元数据合成端点；路由视图 `kind = Root`、
//!   `allowed = NONE`、候选为 `None`。
//!
//! 框架级 405 终端（[`MethodNotAllowedHandler_`]）从上下文读允许方法集合并写
//! `405 + Allow(0x009E)` 回复，**不再**自行 `finish_async`（收尾交回 servlet），分派器
//! 也不再直接写 405 回复。合成端点不继承端点 / 组元数据与 `RequireAuth`：匿名 405 与根
//! 兜底不会被鉴权中间件改成 401/403；但无条件中间件（观测、请求 ID、错误边界……）现在
//! 能看到并覆盖它们，pending headers 也会合并进这些回复，错误钩子同样覆盖 405 路径。
//!
//! `location` 按资源路径处理：请求入口在这里统一做一次 canonical path 规范化，
//! 路由器与 `MptpContext` 共用这份结果；路由器不解析 RFC 3986 request target，
//! 带 authority / scheme 的形态不会被当作 `/path` 命中。
//!
//! # `serve_handler_`: the router as a single handler
//!
//! This makes [`RadixRouter`] a [`TrServeHandler`] so it can be handed to `MptpServlet`.
//! All three match outcomes (found / 405 / root) run through the same middleware pipeline
//! with a read-only dispatch view on the context and settle through `settle_reply_`; the
//! 405 terminal only writes `405 + Allow`, leaving teardown to the servlet. Synthetic 405
//! and root endpoints carry no metadata, so endpoint-level `RequireAuth` does not apply.

use core::alloc::AllocatorClone;

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::spec::{Status, StdHeaderKey, access_method::AccessMethod};
use bumplist_alloc::TrBumpListAlloc;
use gen_mcf2::gen_may_cancel_future;
use mptp_smux::{
    HeaderKey, HeaderVal, MethodSet, ResponsePrefix, ServeError,
    serving::{K_TMP_ALLOW_HEADER_KEY, ServingSession, TrServeHandler, config::TrConfig},
};
use mptp_wire::path::normalize_path;

use super::{
    MatchOutcome, MptpContext, RadixRouter, RequestState, RouteParams, TrEndpointHandler,
    TrRouteMatcher,
    context_::{RouteDispatch, RouteResultKind},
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
    _cancel: K,
) -> Result<(), ServeError>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
    K: TrCancellationToken,
{
    // 生成的包装 future 持有取消令牌 `_cancel`（取消即丢弃本 future）；本函数不再直接
    // 使用它：三条分支都经管线运行，请求级取消句柄统一由 `router.cancel_token()` 派生
    // （与旧的 Found / Root 分支一致），405 回复的取消传播由终端处理器经
    // `ctx.cancel()` 完成。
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
                RouteDispatch::new_(RouteResultKind::Matched, MethodSet::NONE, Option::None),
            );
            let result = router.pipeline().run(endpoint, &mut ctx).await;
            settle_reply_(&mut ctx, result, router.error_hook_()).await
        }
        MatchOutcome::MethodNotAllowed { allowed } => {
            // 候选视图与 `allowed` 同源：按路径枚举候选端点，不按方法筛选、不执行
            // handler。`RouteParams: Clone` 让 405 也能把命中参数放进 `ctx.route()`。
            let candidates = router.route_candidates(&location);
            let params = candidates
                .as_ref()
                .map(|candidates| candidates.params().clone())
                .unwrap_or_else(RouteParams::empty);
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
                RouteDispatch::new_(RouteResultKind::MethodNotAllowed, allowed, candidates),
            );
            let result = router
                .pipeline()
                .run(router.method_not_allowed_endpoint_(), &mut ctx)
                .await;
            settle_reply_(&mut ctx, result, router.error_hook_()).await
        }
        MatchOutcome::Root => {
            let cancel = router.cancel_token();
            let mut ctx = MptpContext::new_(
                bump,
                method,
                &location,
                RouteParams::empty(),
                session,
                router.connection_services(),
                &mut request_state,
                cancel,
                RouteDispatch::new_(RouteResultKind::Root, MethodSet::NONE, Option::None),
            );
            let result = router
                .pipeline()
                .run(router.root_endpoint_(), &mut ctx)
                .await;
            settle_reply_(&mut ctx, result, router.error_hook_()).await
        }
    }
}

/// 框架级 405 终端处理器：读上下文里的允许方法集合，写 `405 + Allow(0x009E)` 无体回复。
///
/// 由 [`RadixRouter`] 在装配期放进它的 405 合成端点：空元数据、不继承组默认元数据与
/// 端点级 `RequireAuth`。本处理器只写回复前缀，**不**调用 `finish_async`：收尾统一交回
/// servlet；若它之前已有中间件短路写回复，则不再改写；都未写出时由 [`settle_reply_`]
/// 兜底 `500`。
pub(crate) struct MethodNotAllowedHandler_;

impl<C, B> TrEndpointHandler<C, B> for MethodNotAllowedHandler_
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    async fn handle<'f, 'x>(&'x self, ctx: &'x mut MptpContext<'f, C, B>) -> Result<(), ServeError>
    where
        'f: 'x,
    {
        let allowed = ctx.route_allowed_methods();
        let Result::Ok(allow_key) = StdHeaderKey::try_from(K_TMP_ALLOW_HEADER_KEY) else {
            // 0x9E 必须留在 `abs_mptp` 白名单里；万一被移除，按方法不允许上报而不是
            // 静默丢掉 `Allow` 头。
            return Result::Err(ServeError::NotAllowed {
                method: ctx.method(),
                allow: allowed,
            });
        };
        let alloc = ctx.session().allocator();
        let allow_text = allowed.to_allow_value();
        let mut prefix = ResponsePrefix::new(Status::MethodNotAllowed);
        prefix.headers_mut(alloc.clone()).set(
            HeaderKey::from(allow_key),
            HeaderVal::from_text(allow_text.as_str(), alloc),
        );
        let cancel = ctx.cancel();
        ctx.session_mut()
            .response_prefix(prefix)
            .no_body_async()
            .may_cancel_with(cancel.child_token())
            .await?;
        Result::Ok(())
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
