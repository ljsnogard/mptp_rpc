//! 请求级 bump future：把 future 分配进 [`MptpContext`](crate::MptpContext) 自己的 bump。
//!
//! `Box<dyn Future, A>` 在 nightly 上直接构造成 [`Pin`] 会要求 `A: StaticAllocator`；而
//! 请求级 bump 的析构**会**让分配块失效，因此不能虚假实现 `StaticAllocator`。本模块用
//! 一个自定义 [`BumpFuture`] 绕开这个约束：
//!
//! - 内层是普通的 `Box<dyn Future, B>`（不需要 `Pin`）；
//! - [`BumpFuture`] 自己 `Unpin`，轮询时把内层 future 以 `Pin::new_unchecked` 固定在其
//!   堆地址上；盒子本身移动不会移动 future；
//! - 盒子析构时按同一个 allocator 归还，因此请求结束、句柄 drop 时内存可以回收。
//!
//! [`DefaultBump`] 使用 `BigPage<SegregatedFit>` 策略：单块可以跨页，所以不再需要旧
//! `ArenaBoxAlloc` 的「放不下就回退 `Global`」分支。future 有多大就分配多大，失败就是
//! 真正的分配失败。
//!
//! # 生命周期
//!
//! `'f` 是 future 自身的生命周期（它捕获的借用）。allocator 既可以是拥有所有权的
//! bump，也可以是 [`MptpContext::bump`](crate::MptpContext::bump) 借出的 `&B`：后者不会
//! 活过 context，前者用于相对独立的衍生对象（由
//! [`MptpContext::bump_clone`](crate::MptpContext::bump_clone) 克隆）。
//!
//! # 与作者 trait 的关系
//!
//! 作者实现 [`TrEndpointHandler`](crate::TrEndpointHandler) /
//! [`TrMiddleware`](crate::TrMiddleware) / 中间件 `next` 回调时都直接返回普通 `Future`；
//! 框架内部的对象安全扩展（handler / middleware 各自的自动装箱扩展）在对象擦除边界调用
//! 本函数一次。作者代码不需要也不应直接调用 [`bump_future_`]。
//!
//! # `bump_future_`: request-scoped bump futures
//!
//! A custom [`BumpFuture`] avoids the nightly `StaticAllocator` requirement of
//! `Pin<Box<dyn Future, A>>`; the inner future is boxed normally and pinned at its heap
//! address when polled. The default bump can allocate blocks spanning pages, so there is no
//! `Global` fallback. The allocator may be an owned bump or a `&B` borrow that cannot
//! outlive its context.

#[cfg(test)]
use alloc::alloc::Global;
use alloc::boxed::Box;
use core::{
    alloc::AllocatorClone,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

#[cfg(test)]
use bumplist_alloc::{BigPage, BumpListAllocError, PageSize, SegregatedFit};

use crate::DefaultBump;

/// 创建一个请求级 [`DefaultBump`]。
///
/// 每个请求一份，随 [`MptpContext`](crate::MptpContext) 一起 drop；克隆只增加句柄引用
/// 计数，不重新申请页。
#[cfg(test)]
pub(crate) fn new_request_bump_() -> Result<DefaultBump, BumpListAllocError> {
    bumplist_alloc::BumpListAlloc::with_policy::<BigPage<SegregatedFit>>(Global, PageSize::P2K)
}

/// 分配在请求级 bump 上的类型擦除 future。
///
/// `'f` 是内层 future 的生命周期；`B` 是分配器类型，缺省 [`DefaultBump`]，也可以显式
/// 用 `&B` 借出 context 自己的 bump。
pub struct BumpFuture<'f, O, B = DefaultBump>
where
    B: AllocatorClone + Send + Sync,
{
    /// 内层 future；盒子本身移动不会移动堆上的 future。
    inner_: Box<dyn Future<Output = O> + 'f, B>,
}

impl<O, B> Future for BumpFuture<'_, O, B>
where
    B: AllocatorClone + Send + Sync,
{
    type Output = O;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<O> {
        // `BumpFuture` 只持有一个 `Box`，所以它是 `Unpin`；拿到 `&mut self` 后把内层
        // future 固定在它的堆地址上。
        let this = self.get_mut();
        let inner: Pin<&mut (dyn Future<Output = O> + '_)> =
            // SAFETY: 内层 future 在 Box 的堆内存里，`BumpFuture` 移动时不会移动它；
            // 这里只交出按 `&mut` 借用的 pinned 视图。
            unsafe { Pin::new_unchecked(&mut *this.inner_) };
        inner.poll(cx)
    }
}

/// 把 `fut` 分配进 `bump`，返回一个可在原地轮询的 [`BumpFuture`]。
///
/// `bump` 可以是拥有所有权的 [`DefaultBump`]，也可以是 `&B`；后者不能活得比它的
/// context 更久。普通 [`TrEndpointHandler`](crate::TrEndpointHandler) /
/// [`TrMiddleware`](crate::TrMiddleware) 实现不需要调用本函数；它由框架内部的对象安全
/// 扩展自动完成。
pub fn bump_future_<'f, F, O, B>(bump: B, fut: F) -> BumpFuture<'f, O, B>
where
    B: AllocatorClone + Send + Sync,
    F: Future<Output = O> + 'f,
{
    let boxed: Box<F, B> = Box::new_in(fut, bump);
    let (raw, alloc) = Box::into_raw_with_allocator(boxed);
    let raw: *mut (dyn Future<Output = O> + 'f) = raw;
    // SAFETY: `raw` 仍指向同一个 bump box，只是把 `*mut F` 拓宽成 `*mut dyn Future`；
    // vtable 由 dyn 提供。`from_raw_in` 用同一个 allocator 重建所有权。
    let inner_ = unsafe { Box::from_raw_in(raw, alloc) };
    BumpFuture { inner_ }
}
