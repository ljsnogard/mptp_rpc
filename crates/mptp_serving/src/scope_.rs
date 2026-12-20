//! 请求/连接/应用作用域的类型化状态容器。
//!
//! 状态按生命周期分作用域，而不是挂在 router / middleware / endpoint 的类型参数上：
//!
//! - [`AppServices`]：应用装配期共享服务，跨连接存活；
//! - [`ConnectionServices`]：连接装配期共享服务，随连接结束；
//! - [`RequestState`]：每请求新建，随请求结束整体释放。
//!
//! 前两个容器实现对象安全的 [`TrSharedServices`] 查找接口（按 `TypeId` 擦除）；类型化
//! `get::<T>()` 在 [`ScopeServices`] 上提供，也可以通过 [`TrSharedServicesExt`] 使用。
//! 请求作用域可直接通过 [`TrRequestState`] 读写，供中间件在业务处理前写入请求事实，供
//! handler / 提取器读取。
//!
//! 这与设计稿拒绝的「无作用域 Depot」不同：作用域、生命周期和读取边界是显式的；查询
//! 仍是强类型的，缺失返回 `None`，不会静默拿到错误类型。
//!
//! # `scope_`: typed state scopes
//!
//! State is grouped by lifetime instead of being threaded through router / middleware /
//! endpoint type parameters. Application and connection services live in allocator-aware
//! shared containers with an object-safe [`TrSharedServices`] lookup; request-scoped state
//! lives in [`RequestState`], created once per request and dropped with it.

use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::{
    alloc::AllocatorClone,
    any::{Any, TypeId},
};

use bumplist_alloc::TrBumpListAlloc;

use crate::DefaultBump;

/// 应用装配期共享服务的类型化容器。
///
/// 容器本身按连接持有的分配器存储条目；调用者负责让应用级服务句柄跨连接共享（例如把
/// [`ScopeServices`] 放进 `Arc` 后传给多个 router）。条目可以是任意 `Send + Sync + 'static`
/// 值；同类型后插入的值覆盖先插入的值。
///
/// # Examples
///
/// ```
/// use mptp_serving::AppServices;
///
/// # fn main() {
/// # let bump: mptp_serving::DefaultBump =
/// #     mptp_serving::x_deps::bumplist_alloc::BumpListAlloc::with_policy::<
/// #         mptp_serving::x_deps::bumplist_alloc::BigPage<
/// #             mptp_serving::x_deps::bumplist_alloc::SegregatedFit,
/// #         >,
/// #     >(
/// #         std::alloc::Global,
/// #         mptp_serving::x_deps::bumplist_alloc::PageSize::P2K,
/// #     )
/// #     .expect("默认 bump 初始化");
/// let mut services = AppServices::new_in(bump);
/// services.insert(7usize);
/// assert_eq!(services.get::<usize>(), Some(&7));
/// # }
/// ```
pub type AppServices<B = DefaultBump> = ScopeServices<B>;

/// 连接装配期共享服务的类型化容器。
///
/// 与 [`AppServices`] 相同的存储能力，但生命周期属于连接；每个连接由装配者创建一份，
/// 并交给该连接的 router 与组件。通过类型名区分作用域，避免把连接服务误当作应用服务
/// 传递。
///
/// # Examples
///
/// ```
/// use mptp_serving::ConnectionServices;
///
/// # fn main() {
/// # let bump: mptp_serving::DefaultBump =
/// #     mptp_serving::x_deps::bumplist_alloc::BumpListAlloc::with_policy::<
/// #         mptp_serving::x_deps::bumplist_alloc::BigPage<
/// #             mptp_serving::x_deps::bumplist_alloc::SegregatedFit,
/// #         >,
/// #     >(
/// #         std::alloc::Global,
/// #         mptp_serving::x_deps::bumplist_alloc::PageSize::P2K,
/// #     )
/// #     .expect("默认 bump 初始化");
/// let mut services = ConnectionServices::new_in(bump);
/// services.insert(7usize);
/// assert_eq!(services.get::<usize>(), Some(&7));
/// # }
/// ```
pub type ConnectionServices<B = DefaultBump> = ScopeServices<B>;

/// 应用/连接作用域的类型化服务容器。
///
/// `B` 是条目容器的分配器；`Arc` 条目同样使用该分配器。服务值要求 `Send + Sync + 'static`，
/// 因为它们会被多个请求共享。`B: 'static` 由使用它的 router/context 约束保证。
pub struct ScopeServices<B = DefaultBump>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 按类型擦除保存的服务；同类型只保留最后一次插入的条目。
    entries_: Vec<Arc<dyn Any + Send + Sync, B>, B>,
}

impl<B> ScopeServices<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 用指定分配器创建空的服务容器。
    pub fn new_in(bump: B) -> Self {
        ScopeServices {
            entries_: Vec::new_in(bump),
        }
    }

    /// 插入一个共享服务；同类型的旧值被替换。
    pub fn insert<T>(&mut self, value: T)
    where
        T: Any + Send + Sync + 'static,
    {
        let key = TypeId::of::<T>();
        if let Some(index) = self
            .entries_
            .iter()
            .position(|entry| entry.as_ref().type_id() == key)
        {
            let _ = self.entries_.remove(index);
        }
        let bump = self.entries_.allocator().clone();
        self.entries_.push(Arc::new_in(value, bump));
    }

    /// 按类型读取共享服务；缺失返回 `None`。
    pub fn get<T>(&self) -> Option<&T>
    where
        T: Any + Send + Sync + 'static,
    {
        self.entries_
            .iter()
            .find_map(|entry| entry.downcast_ref::<T>())
    }

    /// 当前保存的服务条目数量。
    pub fn len(&self) -> usize {
        self.entries_.len()
    }

    /// 是否没有任何服务。
    pub fn is_empty(&self) -> bool {
        self.entries_.is_empty()
    }
}

impl<B> TrSharedServices for ScopeServices<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn get_erased(&self, key: TypeId) -> Option<&(dyn Any + Send + Sync + 'static)> {
        self.entries_
            .iter()
            .find(|entry| entry.as_ref().type_id() == key)
            .map(|entry| entry.as_ref())
    }
}

/// 应用/连接作用域的对象安全查找接口。
///
/// 方法只接收 `TypeId` 并返回类型擦除引用，因此该 trait 可以作为 `dyn` 使用；需要
/// 「按 `T` 取 &T」的类型化便利时使用 [`ScopeServices::get`] 或
/// [`TrSharedServicesExt::get`]。缺少指定类型的服务返回 `None`，由调用者/提取器把缺失转成
/// 明确的错误语义。
///
/// # Examples
///
/// ```
/// use core::any::TypeId;
/// use mptp_serving::TrSharedServices;
///
/// # fn main() {
/// # let bump: mptp_serving::DefaultBump =
/// #     mptp_serving::x_deps::bumplist_alloc::BumpListAlloc::with_policy::<
/// #         mptp_serving::x_deps::bumplist_alloc::BigPage<
/// #             mptp_serving::x_deps::bumplist_alloc::SegregatedFit,
/// #         >,
/// #     >(
/// #         std::alloc::Global,
/// #         mptp_serving::x_deps::bumplist_alloc::PageSize::P2K,
/// #     )
/// #     .expect("默认 bump 初始化");
/// let mut services = mptp_serving::AppServices::new_in(bump);
/// services.insert(7usize);
/// let lookup: &dyn TrSharedServices = &services;
/// assert!(lookup.get_erased(TypeId::of::<usize>()).is_some());
/// # }
/// ```
pub trait TrSharedServices {
    /// 按运行期类型标识读取服务；缺失返回 `None`。
    fn get_erased(&self, key: TypeId) -> Option<&(dyn Any + Send + Sync + 'static)>;
}

/// 共享服务查找的类型化扩展。
///
/// 泛型方法不在对象安全 vtable 中，放在扩展 trait 上后，`&dyn TrSharedServices` 也能调用
/// `get::<T>()`；内部委托给 [`TrSharedServices::get_erased`] 并做受检
/// `downcast_ref`。
///
/// # Examples
///
/// ```
/// use mptp_serving::{AppServices, TrSharedServices, TrSharedServicesExt};
///
/// # fn main() {
/// # let bump: mptp_serving::DefaultBump =
/// #     mptp_serving::x_deps::bumplist_alloc::BumpListAlloc::with_policy::<
/// #         mptp_serving::x_deps::bumplist_alloc::BigPage<
/// #             mptp_serving::x_deps::bumplist_alloc::SegregatedFit,
/// #         >,
/// #     >(
/// #         std::alloc::Global,
/// #         mptp_serving::x_deps::bumplist_alloc::PageSize::P2K,
/// #     )
/// #     .expect("默认 bump 初始化");
/// let mut services = AppServices::new_in(bump);
/// services.insert(7usize);
/// let lookup: &dyn TrSharedServices = &services;
/// assert_eq!(lookup.get::<usize>(), Some(&7));
/// # }
/// ```
pub trait TrSharedServicesExt: TrSharedServices {
    /// 按类型读取共享服务；缺失或类型不符返回 `None`。
    fn get<T>(&self) -> Option<&T>
    where
        T: Any + Send + Sync + 'static,
    {
        self.get_erased(TypeId::of::<T>())
            .and_then(|value| value.downcast_ref::<T>())
    }
}

impl<S> TrSharedServicesExt for S where S: TrSharedServices + ?Sized {}

/// 请求作用域的类型化状态容器。
///
/// 每个请求新建，随请求结束整体释放。值只要求 `'static`：请求由单条任务顺序驱动
/// （handler / middleware future 本身不带 `Send`），不要求 `Send + Sync`；需要逃逸到
/// 并发任务的值应使用共享句柄并自行满足线程安全约束。
///
/// 同类型后插入的值覆盖先插入的值。
///
/// # Examples
///
/// ```
/// use mptp_serving::RequestState;
///
/// # fn main() {
/// # let bump: mptp_serving::DefaultBump =
/// #     mptp_serving::x_deps::bumplist_alloc::BumpListAlloc::with_policy::<
/// #         mptp_serving::x_deps::bumplist_alloc::BigPage<
/// #             mptp_serving::x_deps::bumplist_alloc::SegregatedFit,
/// #         >,
/// #     >(
/// #         std::alloc::Global,
/// #         mptp_serving::x_deps::bumplist_alloc::PageSize::P2K,
/// #     )
/// #     .expect("默认 bump 初始化");
/// let mut state = RequestState::new_in(bump);
/// state.insert(7usize);
/// *state.get_mut::<usize>().expect("刚插入的值") = 9;
/// assert_eq!(state.get::<usize>(), Some(&9));
/// # }
/// ```
pub struct RequestState<B = DefaultBump>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 按类型擦除保存的请求事实。
    entries_: Vec<Box<dyn Any, B>, B>,
}

impl<B> RequestState<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 用请求级分配器创建空的请求状态。
    pub fn new_in(bump: B) -> Self {
        RequestState {
            entries_: Vec::new_in(bump),
        }
    }

    /// 插入一个请求事实；同类型的旧值被替换。
    pub fn insert<T>(&mut self, value: T)
    where
        T: Any + 'static,
    {
        let key = TypeId::of::<T>();
        if let Some(index) = self
            .entries_
            .iter()
            .position(|entry| entry.as_ref().type_id() == key)
        {
            let _ = self.entries_.remove(index);
        }
        let bump = self.entries_.allocator().clone();
        self.entries_.push(Box::new_in(value, bump));
    }

    /// 按类型读取请求事实；缺失返回 `None`。
    pub fn get<T>(&self) -> Option<&T>
    where
        T: Any + 'static,
    {
        self.entries_
            .iter()
            .find_map(|entry| entry.downcast_ref::<T>())
    }

    /// 按类型可变读取请求事实；缺失返回 `None`。
    pub fn get_mut<T>(&mut self) -> Option<&mut T>
    where
        T: Any + 'static,
    {
        self.entries_
            .iter_mut()
            .find_map(|entry| entry.downcast_mut::<T>())
    }

    /// 当前保存的请求事实数量。
    pub fn len(&self) -> usize {
        self.entries_.len()
    }

    /// 是否没有任何请求事实。
    pub fn is_empty(&self) -> bool {
        self.entries_.is_empty()
    }
}

impl<B> TrRequestState for RequestState<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn insert<T>(&mut self, value: T)
    where
        T: Any + 'static,
    {
        RequestState::insert(self, value);
    }

    fn get<T>(&self) -> Option<&T>
    where
        T: Any + 'static,
    {
        RequestState::get(self)
    }

    fn get_mut<T>(&mut self) -> Option<&mut T>
    where
        T: Any + 'static,
    {
        RequestState::get_mut(self)
    }
}

/// 请求作用域的类型化状态访问契约。
///
/// 方法带泛型，因此本 trait 不是对象安全边界；`MptpContext` 以具体
/// [`RequestState`] 字段持有它，提取器/中间件直接调用。若未来需要跨 `dyn` 传递请求状态，
/// 应另加只接受 `TypeId` 的对象安全擦除接口，而不是让本 trait 直接进 vtable。
///
/// # Examples
///
/// ```
/// use mptp_serving::{RequestState, TrRequestState};
///
/// # fn main() {
/// # let bump: mptp_serving::DefaultBump =
/// #     mptp_serving::x_deps::bumplist_alloc::BumpListAlloc::with_policy::<
/// #         mptp_serving::x_deps::bumplist_alloc::BigPage<
/// #             mptp_serving::x_deps::bumplist_alloc::SegregatedFit,
/// #         >,
/// #     >(
/// #         std::alloc::Global,
/// #         mptp_serving::x_deps::bumplist_alloc::PageSize::P2K,
/// #     )
/// #     .expect("默认 bump 初始化");
/// let mut state = RequestState::new_in(bump);
/// TrRequestState::insert(&mut state, 7usize);
/// assert_eq!(TrRequestState::get::<usize>(&state), Some(&7));
/// # }
/// ```
pub trait TrRequestState {
    /// 插入一个请求事实；同类型旧值被替换。
    fn insert<T>(&mut self, value: T)
    where
        T: Any + 'static;

    /// 按类型读取请求事实。
    fn get<T>(&self) -> Option<&T>
    where
        T: Any + 'static;

    /// 按类型可变读取请求事实。
    fn get_mut<T>(&mut self) -> Option<&mut T>
    where
        T: Any + 'static;
}

#[cfg(test)]
mod tests_ {
    use super::*;
    use crate::bump_future_::new_request_bump_;

    /// 测试共享服务按类型存取，缺失类型返回 None。
    /// Test that shared services round-trip by type and missing types yield None.
    ///
    /// - 手段：向 `ScopeServices` 插入一个整数，再按正确/错误类型查询。
    /// - 判断：正确类型返回插入值，错误类型返回 `None`。
    ///
    /// - Means: insert an integer into `ScopeServices`, then query the right/wrong type.
    /// - Verdict: the right type returns the value; the wrong type returns `None`.
    #[test]
    fn shared_services_round_trip_() {
        let bump = new_request_bump_().expect("测试 bump 初始化");
        let mut services = ScopeServices::new_in(bump);
        services.insert(7usize);
        assert_eq!(services.get::<usize>(), Some(&7));
        assert_eq!(services.get::<u32>(), None);

        let bump = services.entries_.allocator().clone();
        let lookup: &dyn TrSharedServices = &services;
        assert!(lookup.get_erased(TypeId::of::<usize>()).is_some());
        assert!(lookup.get::<usize>().is_some());
        drop(bump);
    }

    /// 测试请求作用域支持插入、可变读取与同类型覆盖。
    /// Test that request scope supports insert, mutable access and same-type replacement.
    ///
    /// - 手段：插入整数后经 `get_mut` 修改，再插入同类型新值。
    /// - 判断：修改可见；覆盖后读到新值且旧值条目被替换。
    ///
    /// - Means: insert an integer, mutate through `get_mut`, then insert another of the same type.
    /// - Verdict: the mutation is visible; after replacement the new value wins and the old entry is gone.
    #[test]
    fn request_state_round_trip_() {
        let bump = new_request_bump_().expect("测试 bump 初始化");
        let mut state = RequestState::new_in(bump);
        state.insert(7usize);
        *state.get_mut::<usize>().expect("刚插入的值") = 9;
        assert_eq!(state.get::<usize>(), Some(&9));
        state.insert(11usize);
        assert_eq!(state.get::<usize>(), Some(&11));
        assert_eq!(state.len(), 1);
    }
}
