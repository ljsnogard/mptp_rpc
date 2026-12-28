//! 中间件与管线：按端点元数据执行横切策略。
//!
//! 中间件是**洋葱**：每个 [`TrMiddleware::call`] 拿到一个 `next` 回调，调用它就把控制权
//! 交给下一环（最后一环是终端处理器），自己可以在 `.await` 前后做事。这与设计稿 §6.5 的
//! `next` 形状一致，但不用 `Service` / `Layer` 泛型栈：`next` 是对象安全的
//! [`TrMiddlewareNext`] trait 对象，链上没有一个泛型包装器。
//!
//! `next` 只把 `ctx` 借用到本次 `.await` 结束：中间件在 `next(...).await` 返回后仍可
//! 安全借用 `ctx`（读最终状态、`reply_written()`、`RequestState`，或写定制回复）。这是
//! 相对旧 `NextFn<'x, 'f>`（把 `ctx` 按 `'x` 借到整个 `call` future）的关键修正。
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
//! `Ok(None)` without calling `next`. `next` only borrows `ctx` for the duration of the
//! `.await`, so the middleware may borrow `ctx` again after `next` returns.

use alloc::{sync::Arc, vec::Vec};
use core::{alloc::AllocatorClone, marker::PhantomData};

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
/// `'f` 是 [`MptpContext`] 内部借用的生命周期；`next` 方法自身对 `ctx` 的借用生命周期
/// 泛型（`'c`），因此每次调用只借用 `ctx` 一次 `.await` 的时长，中间件在 `next` 返回后
/// 仍可继续使用 `ctx`。回调由 [`Pipeline`] 在请求作用域构造为栈上的对象，不进行堆分配。
///
/// 用法：中间件调用 `next.next(&mut *ctx).await` 即放行，不调用即短路。
///
/// # `TrMiddlewareNext`: the next-stage callback
///
/// The callback is an object-safe trait whose `next` method borrows `ctx` only for the
/// duration of the await, allowing middleware to reuse `ctx` afterwards.
pub trait TrMiddlewareNext<'f, C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 把控制权交给链上的下一环（最终到达终端处理器）。
    ///
    /// `'c` 只覆盖本次调用：返回的 future 借用 `ctx` 到 `.await` 结束，之后调用者可以
    /// 再次借用 `ctx`。返回值与 [`TrMiddleware::call`] 相同：`Ok(Some(status))` 表示更
    /// 内层中间件短路、管线稍后写该状态的无体回复；`Ok(None)` 表示回复已由处理器或
    /// 中间件写出（或尚未写出，由框架收尾）。
    ///
    /// Pass control to the next stage. The borrow of `ctx` lasts only for this await.
    fn next<'c>(&'c mut self, ctx: &'c mut MptpContext<'f, C, B>) -> MiddlewareFuture<'c, B>
    where
        'f: 'c;
}

/// 一个横切策略中间件。
///
/// 对象安全：`call` 返回类型擦除的 bump box（[`MiddlewareFuture`]）。它通常先读
/// `endpoint.metadata()` 决定是否介入，然后调用 `next.next(&mut *ctx).await` 放行；
/// 也可以在 `next` 返回之后继续借用 `ctx` 做清理 / 计量（洋葱的「后置」半边）。
///
/// 返回值约定：
///
/// - `Ok(None)`：本中间件（或它调用的 `next`）已经处理完，管线不再补写回复；
/// - `Ok(Some(status))`：短路，且由管线写该状态的无体回复（中间件不必自己写）；
/// - `Err(err)`：按 [`ServeError`] 上抛，收尾仍由 servlet 兜底。
///
/// `'x` 是本次借用，`'f` 是 [`MptpContext`] 内部借用；`next` 参数是 [`TrMiddlewareNext`]
/// 的 trait 对象。中间件可写成 `let result = next.next(&mut *ctx).await;`，返回后继续
/// 借用 `ctx`。
pub trait TrMiddleware<C, B = DefaultBump>: Send + Sync
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 包裹一次请求处理：在调用 `next` 之前 / 之后做本中间件的事。
    ///
    /// Wrap one request: do this middleware's work before and/or after `next`.
    fn call<'x, 'f>(
        &'x self,
        endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
        next: &'x mut dyn TrMiddlewareNext<'f, C, B>,
    ) -> MiddlewareFuture<'x, B>
    where
        'f: 'x;
}

/// 管线内部的“下一环”：持有所属管线、端点与下一环索引的借用。
struct NextStage_<'a, 'f, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 管线本身。
    pipeline_: &'a Pipeline<C, B>,

    /// 当前请求匹配到的端点。
    endpoint_: &'a Endpoint<C, B>,

    /// 下一环的索引（已指向 `middlewares_` 的下一项，越界即终端处理器）。
    index_: usize,

    /// 让 `'f` 出现在类型参数里；不实际持有上下文。
    marker_: PhantomData<&'f ()>,
}

impl<'a, 'f, C, B> TrMiddlewareNext<'f, C, B> for NextStage_<'a, 'f, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn next<'c>(&'c mut self, ctx: &'c mut MptpContext<'f, C, B>) -> MiddlewareFuture<'c, B>
    where
        'f: 'c,
    {
        let bump = ctx.bump_clone();
        bump_future_::bump_future_(bump, self.pipeline_.run_from_(self.index_, self.endpoint_, ctx))
    }
}

/// 一条有序的中间件链，末端接终端处理器。
///
/// `B` 是端点与中间件列表的装配期 bump 分配器（缺省 [`DefaultBump`]）。装配期构建、
/// 请求路径只读。
pub struct Pipeline<C, B = DefaultBump>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 按装配顺序排列的中间件。
    #[allow(clippy::type_complexity)]
    middlewares_: Vec<Arc<dyn TrMiddleware<C, B>, B>, B>,
}

impl<C, B> Default for Pipeline<C, B>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + Default,
{
    fn default() -> Self {
        Self::new_in(B::default())
    }
}

impl<C, B> Pipeline<C, B>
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
    pub fn use_middleware(mut self, middleware: impl TrMiddleware<C, B> + 'static) -> Self {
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
        endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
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
        endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
    ) -> Result<Option<Status>, ServeError>
    where
        'f: 'x,
    {
        let Some(middleware) = self.middlewares_.get(index) else {
            endpoint.handler().handle_bump(ctx).await?;
            return Result::Ok(Option::None);
        };
        // `next` 是本函数栈上的对象：它只借用本环的 `&self` / `endpoint` 与调用者传入的
        // `ctx`，而 `TrMiddlewareNext::next` 的借用生命周期是方法级泛型，因此不再需要
        // 把回调装箱进请求级 bump，也不存在 `ctx` 被借到整个调用结束的问题。
        let mut next_stage = NextStage_::<'_, 'f, C, B> {
            pipeline_: self,
            endpoint_: endpoint,
            index_: index + 1usize,
            marker_: PhantomData,
        };
        middleware.call(endpoint, ctx, &mut next_stage).await
    }
}
