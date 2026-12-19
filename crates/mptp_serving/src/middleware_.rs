//! 中间件与管线：按端点元数据执行横切策略。
//!
//! 中间件是**洋葱**：每个 [`TrMiddleware::call`] 拿到一个 `next` 回调，调用它就把控制权
//! 交给下一环（最后一环是终端处理器），自己可以在 `.await` 前后做事。这与设计稿 §6.5 的
//! `next` 形状一致，但不用 `Service` / `Layer` 泛型栈：`next` 是请求级 bump 里的普通
//! `FnMut`，链上没有一个泛型包装器。
//!
//! 短路有两种写法：返回 `Ok(Some(status))` 让管线写该状态的无体回复（省事、统一），或者
//! 自己写完回复后返回 `Ok(None)` 且不调用 `next`（需要写头 / 写体时）。
//!
//! # 三个生命周期
//!
//! - `'x`：本次调用的借用（中间件、端点、`ctx`、`next`）；
//! - `'f`：[`MptpContext`] 内部的请求借用；
//! - `'a`：请求级 bump；需要相对独立的衍生对象时用 `ctx.bump_clone()`。
//!
//! `'f: 'x` 让 bump future 安全地短借 `ctx`，又不把句柄延长成 `'static`。
//!
//! # `middleware_`: middleware and the pipeline
//!
//! Middleware is an onion: each [`TrMiddleware::call`] receives a `next` callback, invokes it
//! to hand control to the next layer (the terminal handler is the innermost one), and may do
//! work before and after the `.await`. Short-circuiting either returns `Ok(Some(status))`
//! (the pipeline writes a no-body rejection) or writes the reply itself and returns
//! `Ok(None)` without calling `next`.

use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::alloc::AllocatorClone;

use abs_mptp::spec::Status;
use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{ServeError, serving::config::TrConfig};

use super::{
    bump_future_::{self, BumpFuture},
    context_::MptpContext,
    endpoint_::Endpoint,
};
use crate::{DefaultBump, x_deps::abs_mptp};

/// 中间件 `call` 返回的 future：分配在请求级 bump 里、类型擦除的 [`BumpFuture`]。
///
/// 不带 `Send`：与 [`HandlerFuture`](crate::HandlerFuture) 一致，future 链天然 `!Send`，
/// `Send` 边界在分派层。
pub type MiddlewareFuture<'x, B = DefaultBump> =
    BumpFuture<'x, Result<Option<Status>, ServeError>, B>;

/// 中间件的 `next` 回调：把控制权交给链上的下一环。
///
/// `'x` 是本次借用的生命周期，`'f` 是 [`MptpContext`] 内部借用的生命周期，`'a` 是请求级
/// bump。回调由 [`Pipeline`] 在请求作用域、从请求级 bump 里构造，因此可以在中间件的
/// future 里跨 `.await` 存活；中间件调用 `next(ctx)` 即放行，不调用即短路。
pub type NextFn<'x, 'f, C, S = (), R = (), B = DefaultBump> =
    dyn FnMut(&'x mut MptpContext<'f, C, S, R, B>) -> MiddlewareFuture<'x, B> + 'x;

/// 一个横切策略中间件。
///
/// 对象安全：`call` 返回类型擦除的 bump box（[`MiddlewareFuture`]）。它通常先读
/// `endpoint.metadata()` 决定是否介入，然后调用 `next(ctx).await` 放行；也可以在 `next`
/// 返回之后再做清理 / 计量（洋葱的「后置」半边）。
///
/// 返回值约定：
///
/// - `Ok(None)`：本中间件（或它调用的 `next`）已经处理完，管线不再补写回复；
/// - `Ok(Some(status))`：短路，且由管线写该状态的无体回复（中间件不必自己写）；
/// - `Err(err)`：按 [`ServeError`] 上抛，收尾仍由 servlet 兜底。
///
/// `'x` 是本次借用，`'f` 是 [`MptpContext`] 内部借用，`'a` 是请求级 bump；三者分离，
/// 使管线在一次 `.await` 之后能重新借用 `ctx`。
pub trait TrMiddleware<C, S = (), R = (), B = DefaultBump>: Send + Sync
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 包裹一次请求处理：在调用 `next` 之前 / 之后做本中间件的事。
    fn call<'x, 'f>(
        &'x self,
        endpoint: &'x Endpoint<C, S, R, B>,
        ctx: &'x mut MptpContext<'f, C, S, R, B>,
        next: &'x mut NextFn<'x, 'f, C, S, R, B>,
    ) -> MiddlewareFuture<'x, B>
    where
        'f: 'x;
}

/// 一条有序的中间件链，末端接终端处理器。
///
/// `S` / `R` 与 router 的连接作用域状态、请求级状态一致；`B` 是端点与中间件列表的
/// 装配期 bump 分配器（缺省 [`DefaultBump`]）。装配期构建、请求路径只读。
pub struct Pipeline<C, S = (), R = (), B = DefaultBump>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 按装配顺序排列的中间件。
    #[allow(clippy::type_complexity)]
    middlewares_: Vec<Arc<dyn TrMiddleware<C, S, R, B>, B>, B>,
}

impl<C, S, R, B> Default for Pipeline<C, S, R, B>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + Default,
{
    fn default() -> Self {
        Self::new_in(B::default())
    }
}

impl<C, S, R, B> Pipeline<C, S, R, B>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 造一条空管线。
    pub fn new_in(bump: B) -> Self {
        Pipeline {
            middlewares_: Vec::new_in(bump),
        }
    }

    /// 追加一个中间件（装配顺序即执行顺序）。
    pub fn use_middleware(mut self, middleware: impl TrMiddleware<C, S, R, B> + 'static) -> Self {
        let alloc = self.middlewares_.allocator().clone();
        self.middlewares_.push(Arc::new_in(middleware, alloc));
        self
    }

    /// 从最外层开始跑整条洋葱链，末端是终端处理器。
    ///
    /// 任一中间件返回 `Some(status)`（且没有继续调用 `next`）时，管线写该状态的无体回复；
    /// 中间件返回错误或处理器返回错误都按 [`ServeError`] 上抛，收尾仍由 servlet 兜底。
    pub async fn run<'x, 'f>(
        &'x self,
        endpoint: &'x Endpoint<C, S, R, B>,
        ctx: &'x mut MptpContext<'f, C, S, R, B>,
    ) -> Result<(), ServeError>
    where
        'f: 'x,
    {
        // 只把 ctx 借给整条链一次：链跑完后还要用同一份 ctx 写短路回复。
        let short_circuit = {
            let ctx = &mut *ctx;
            self.run_from_(0usize, endpoint, ctx).await?
        };
        if let Option::Some(status) = short_circuit {
            ctx.session_mut().response(status).no_body_async().await?;
        }
        Result::Ok(())
    }

    /// 从第 `index` 环开始跑：把「下一环」装成请求级 bump 里的 `next` 回调交给当前中间件。
    ///
    /// 之所以把回调放进请求级 bump 而不是栈上局部变量：`next` 的借用生命周期是 `'x`
    /// （中间件的 future 持有它跨 `.await`），而栈上局部变量活不到调用者选定的 `'x`。
    /// 闭包只捕获 `&self` / `&endpoint` / `usize`，没有 `Drop` 需要执行，因此用
    /// [`Box::new_in`] 放进 bump 后按同一个 allocator 重构并 drop，不会遗漏析构。
    async fn run_from_<'x, 'f>(
        &'x self,
        index: usize,
        endpoint: &'x Endpoint<C, S, R, B>,
        ctx: &'x mut MptpContext<'f, C, S, R, B>,
    ) -> Result<Option<Status>, ServeError>
    where
        'f: 'x,
    {
        let Some(middleware) = self.middlewares_.get(index) else {
            endpoint.handler().handle_bump(ctx).await?;
            return Result::Ok(Option::None);
        };
        let next = move |ctx: &'x mut MptpContext<'f, C, S, R, B>| -> MiddlewareFuture<'x, B> {
            let bump = ctx.bump_clone();
            bump_future_::bump_future_(bump, self.run_from_(index + 1usize, endpoint, ctx))
        };
        // `next` 只在本次 `call` 期间被使用。这里用拥有所有权的 bump 克隆分配盒子，
        // await 完成后立刻按同一个 allocator 重建并 drop，既不借 ctx（否则无法同时
        // 可变借用它），也不会像 `Box::leak` 那样把 bump 句柄连同页一起泄漏。
        let next_box: Box<_, B> = Box::new_in(next, ctx.bump_clone());
        let next_box: Box<NextFn<'x, 'f, C, S, R, B>, B> = next_box;
        let (raw, alloc) = Box::into_raw_with_allocator(next_box);
        // SAFETY: `raw` 指向刚分配的盒子；下面只在 `call` 的 future 完成前借用它，
        // 完成后立即用同一个 allocator 重建并 drop，之后不再使用 `next_ref`。
        let next_ref: &'x mut NextFn<'x, 'f, C, S, R, B> = unsafe { &mut *raw };
        let result = middleware.call(endpoint, ctx, next_ref).await;
        // SAFETY: `next_ref` 的借用随上面的 await 结束；用同一个 allocator 重建盒子。
        drop(unsafe { Box::from_raw_in(raw, alloc) });
        result
    }
}
