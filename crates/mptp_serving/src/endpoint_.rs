//! 路由端点：一个 pattern + 方法集合 + 元数据 + 终端处理器。
//!
//! 端点是“将要运行什么”的**描述**，不是执行体。元数据是类型化标记集合，中间件按它执行
//! 横切策略（P2）。
//!
//! # `endpoint_`: a route endpoint
//!
//! An endpoint describes what will run (pattern + method set + metadata + terminal handler);
//! it is not the execution itself. Metadata is a typed marker collection read by middleware.

use alloc::{sync::Arc, vec::Vec};
use core::{alloc::AllocatorClone, any::Any};

use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{MethodSet, serving::config::TrConfig};

use super::{
    handler_::{TrEndpointHandler, TrEndpointHandlerBumpExt},
    metadata_::EndpointMetadata,
};
use crate::{DefaultBump, x_deps::abs_mptp::spec::access_method::AccessMethod};

/// 一个路由目标：`pattern` + 方法集合 + 元数据 + 终端处理器。
///
/// `C` 是服务端配置类型；它只出现在 handler 的类型约束里，端点上不存储 `C` 的值。
/// handler 在内部以对象安全的自动装箱扩展存储，对象生命周期 `'static` 要求的是
/// **实现类型** `'static`，不要求配置类型参数 `C: 'static`；因此端点可以出现在不要求
/// `C: 'static` 的只读视图里（[`RouteCandidates`](crate::RouteCandidates)）。
/// `B` 是端点 handler、元数据集合与同路径端点集合共用的装配期 bump 分配器
/// （缺省 [`DefaultBump`]），由 router 在绑定时传入。公开构造 API 接收实现
/// [`TrEndpointHandler`] 的类型，由框架在内部完成 bump 装箱；应用代码不需要接触装箱
/// 扩展或 `bump_future_`。
pub struct Endpoint<C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 路径模式（相对所属 router），如 `"feeds/{id}"`；静态字符串，零拷贝。
    pattern_: &'static str,

    /// 本端点响应的方法集合。
    methods_: MethodSet,

    /// 本端点的类型化元数据（中间件按它执行策略）。
    metadata_: EndpointMetadata<B>,

    /// 终端处理器；类型擦除只发生在装配边界。
    handler_: Arc<dyn TrEndpointHandlerBumpExt<C, B>, B>,
}

impl<C, B> Endpoint<C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 用指定分配器构造端点：handler 由框架在内部做请求级 bump 装箱。
    ///
    /// `bump` 同时用于 handler 的类型擦除装箱与 [`EndpointMetadata`] 的分配；调用者不需要
    /// 手动构造 `Arc<dyn ...>` 或调用 `bump_future_`。需要挂元数据时链式调用
    /// [`Endpoint::with_metadata`]。
    pub fn new(
        pattern: &'static str,
        methods: MethodSet,
        handler: impl TrEndpointHandler<C, B> + 'static,
        bump: B,
    ) -> Self {
        let handler: Arc<dyn TrEndpointHandlerBumpExt<C, B>, B> =
            Arc::new_in(handler, bump.clone());
        Endpoint {
            pattern_: pattern,
            methods_: methods,
            metadata_: EndpointMetadata::new_in(bump),
            handler_: handler,
        }
    }

    /// 路径模式。
    pub fn pattern(&self) -> &'static str {
        self.pattern_
    }

    /// 本端点响应的方法集合。
    pub fn methods(&self) -> MethodSet {
        self.methods_
    }

    /// 是否接受某个方法。
    pub fn accepts(&self, method: AccessMethod) -> bool {
        self.methods_.contains(method)
    }

    /// 终端处理器（crate 内部：管线调用它执行请求）。
    pub(crate) fn handler_(&self) -> &Arc<dyn TrEndpointHandlerBumpExt<C, B>, B> {
        &self.handler_
    }

    /// 本端点的元数据。
    pub fn metadata(&self) -> &EndpointMetadata<B> {
        &self.metadata_
    }

    /// 追加一个类型化元数据标记（消费式构建）。
    pub fn with_metadata<T>(mut self, value: T) -> Self
    where
        T: Any + Send + Sync + 'static,
    {
        self.metadata_.insert(value);
        self
    }

    /// 继承 router 的组默认元数据：只补本端点没有的类型，端点自己的标记优先。
    ///
    /// 由 [`RadixRouter`](super::RadixRouter) 在绑定时调用；「先插入先命中」的查询顺序
    /// 保证端点显式声明的元数据覆盖组默认值。
    pub(crate) fn inherit_metadata(&mut self, group: &EndpointMetadata<B>) {
        self.metadata_.inherit(group);
    }
}

/// 同一个路径模式上的端点集合：一条路径可以挂多个端点，各自声明不同的方法集合。
///
/// 设计稿 §6.7 的 `feeds/{id}` 同时挂 `VIEW` + `PULL` 就落在这里：匹配时按插入顺序取
/// **第一个**接受该方法的端点；`405` 的 `Allow` 取集合内所有端点方法集合的并集。
/// 集合在装配期构建、请求路径只读。
///
/// `B` 是集合内 `Vec` 的分配器，由 [`RadixRouter`](super::RadixRouter) 传入，与它的子
/// router 列表共用同一个 bump 分配器策略。
///
/// 装配约定：**同路径同方法**不做冲突检测，先插入的端点先命中；装配者应当让同一路径上的
/// 方法集合互不相交。
pub(crate) struct EndpointSet<C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 按插入顺序保存的端点。
    entries_: Vec<Endpoint<C, B>, B>,
}

impl<C, B> EndpointSet<C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 用指定分配器造一个空集合。
    pub(crate) fn new_in(bump: B) -> Self {
        EndpointSet {
            entries_: Vec::new_in(bump),
        }
    }

    /// 追加一个端点（同路径的新端点排在已有端点之后）。
    pub(crate) fn push(&mut self, endpoint: Endpoint<C, B>) {
        self.entries_.push(endpoint);
    }

    /// 取第一个接受 `method` 的端点；都不接受时返回 `None`。
    pub(crate) fn select(&self, method: AccessMethod) -> Option<&Endpoint<C, B>> {
        self.entries_
            .iter()
            .find(|endpoint| endpoint.accepts(method))
    }

    /// 集合内所有端点方法集合的并集（`405` 的 `Allow`）。
    pub(crate) fn allowed(&self) -> MethodSet {
        endpoints_allowed_(&self.entries_)
    }

    /// 集合内全部端点的连续切片（装配顺序，不按方法筛选）。
    ///
    /// 供 [`RouteCandidates`](crate::RouteCandidates) 零分配借用：候选视图不复制端点、
    /// 只保存这份切片的引用。
    pub(crate) fn as_slice_(&self) -> &[Endpoint<C, B>] {
        &self.entries_
    }
}

/// 一组端点的允许方法并集（`405` 的 `Allow` 与候选视图的方法集合同源）。
///
/// [`EndpointSet::allowed`] 与 [`RouteCandidates::allowed_methods`](crate::RouteCandidates::allowed_methods)
/// 都经它计算，保证「`MatchOutcome::MethodNotAllowed` 的 `allowed`」与「候选端点的
/// [`RouteCandidates::allowed_methods`](crate::RouteCandidates::allowed_methods)」永远一致。
pub(crate) fn endpoints_allowed_<C, B>(endpoints: &[Endpoint<C, B>]) -> MethodSet
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    endpoints.iter().fold(MethodSet::NONE, |allowed, endpoint| {
        allowed.union(endpoint.methods())
    })
}
