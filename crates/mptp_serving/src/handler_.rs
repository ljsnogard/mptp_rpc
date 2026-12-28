//! 终端处理器契约：只关心业务语义。
//!
//! [`TrEndpointHandler`] 是路由链的终点。它拿到 [`MptpContext`]，写回复即可；不知道路由树、
//! 不知道中间件、不知道元数据。收尾仍由 `mptp_smux` 的 servlet 兜底。
//!
//! # 作者 trait 与对象安全扩展
//!
//! 业务实现只需实现 [`TrEndpointHandler`]，直接返回普通 `Future`，不需要手动调用
//! [`bump_future_`](crate::bump_future_)。框架在对象擦除边界通过内部的对象安全扩展自动
//! 取出请求级 bump 并把 future 装箱为 `HandlerFuture`；应用代码不需要、也无法直接
//! 引用该内部扩展。
//!
//! [`TrEndpointHandler`] 的返回类型是 RPITIT，因此自身不是对象安全的；框架内部用
//! `TrEndpointHandlerBumpExt` 的对象安全适配（blanket impl 自动实现）把不同 handler 类型
//! 放进 `Arc<dyn ...>` 存储；该适配器是 crate 内部实现细节。
//!
//! # `handler_`: the terminal handler contract
//!
//! The terminal handler only writes business replies. It sees the request context and knows
//! nothing about the routing tree or middleware.
//!
//! Business handlers implement [`TrEndpointHandler`] and return an ordinary future. The
//! object-safe `TrEndpointHandlerBumpExt` extension is blanket-implemented and performs
//! the single bump allocation at the trait-object boundary; handler authors never call
//! `bump_future_` themselves.

use core::{alloc::AllocatorClone, future::Future};

use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::ServeError;

use super::{
    bump_future_::{self, BumpFuture},
    context_::MptpContext,
};
use crate::DefaultBump;

/// 对象安全扩展返回的 future：分配在请求级 bump 里、类型擦除的 bump box。
///
/// 不带 `Send`：与设计一致，future 链天然 `!Send`，`Send` 边界在分派层。
/// 业务 handler 通常不直接使用本类型；它由框架内部的对象安全扩展在边界上构造。
///
/// The future returned by the internal object-safe handler extension: a type-erased box allocated in the
/// request-scoped bump. The allocator handle is owned by the future, so the handler does
/// not borrow the context in the future's allocator type.
pub(crate) type HandlerFuture<'f, B = DefaultBump> = BumpFuture<'f, Result<(), ServeError>, B>;

/// 一个路由目标：只做业务，返回任意普通 `Future`。
///
/// 请求级事实经 [`MptpContext::request_state`] 的 [`RequestState`](crate::RequestState)
/// 容器访问；处理器不需要声明状态类型参数。
///
/// 该 trait 返回 `impl Future`，因此不是对象安全的；框架在内部通过对象安全扩展的
/// blanket impl 把本方法返回的 future 装箱成 `HandlerFuture`（一次请求级 bump 分配，
/// 不产生 Global 堆分配）。应用作者只实现本 trait，不接触装箱细节。
///
/// 注意：trait 不要求作者返回的 future 实现 `Send`；对象安全扩展产生的 `HandlerFuture`
/// 本身也不带 `Send`。`Send` 边界放在分派层，不在 handler / 中间件这一层。
pub trait TrEndpointHandler<C, B = DefaultBump>: Send + Sync
where
    C: mptp_smux::serving::config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 处理一次已完成路由的请求。
    ///
    /// `'a` 是本次借用的生命周期，`'f` 是 [`MptpContext`] 内部借用的生命周期；两者分离，
    /// 这样调用方可以在一次 `.await` 之后重新借用 `ctx`（中间件链的关键）。
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, B>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x;
}

/// [`TrEndpointHandler`] 的对象安全装箱扩展（crate 内部）。
///
/// 本 trait 由 blanket impl 为所有 [`TrEndpointHandler`] 自动实现；业务代码只实现
/// [`TrEndpointHandler`]，不需要也无法引用本 trait。`Endpoint` 内部以
/// `Arc<dyn TrEndpointHandlerBumpExt<...>, B>` 存储异构 handler，公开构造 API 接收
/// 实现了 [`TrEndpointHandler`] 的类型并由框架完成装箱。
///
/// 实现负责把 [`TrEndpointHandler::handle`] 返回的普通 future 通过请求级 bump 装箱成
/// [`HandlerFuture`]；每次 handler 调用只装箱一次，不增加额外装箱层。
///
/// The object-safe bump extension. It is blanket-implemented for every
/// [`TrEndpointHandler`] and performs the single bump allocation at the erasure boundary.
pub(crate) trait TrEndpointHandlerBumpExt<C, B = DefaultBump>: Send + Sync
where
    C: mptp_smux::serving::config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 处理一次请求并返回装箱后的 future。
    ///
    /// 该方法是对象安全入口；业务实现应使用 [`TrEndpointHandler::handle`]，不要直接实现
    /// 本 trait。
    fn handle_bump<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, B>,
    ) -> HandlerFuture<'x, B>
    where
        'f: 'x;
}

impl<C, B, H> TrEndpointHandlerBumpExt<C, B> for H
where
    C: mptp_smux::serving::config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    H: TrEndpointHandler<C, B>,
{
    fn handle_bump<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, B>,
    ) -> HandlerFuture<'x, B>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_::bump_future_(bump, TrEndpointHandler::handle(self, ctx))
    }
}
