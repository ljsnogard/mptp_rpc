//! 分层路由器的默认实现（round 1 / P0）。
//!
//! 每个 router 以自己为根：`根 endpoint + handler 规则（精确路径模式 + 同路径端点集合）
//! + 子 router 规则（静态前缀）`。匹配顺序是「本层 handler 规则 → 子 router（递归）→ 本层根
//! endpoint」。路径树复用 [`matchit_route`]（no_std + bumpalo）；方法维度由 [`MethodSet`]
//! 表达。子 router 列表是**装配期构建、只读**的，用带分配器参数的 `Vec<T, B>` 存储。
//!
//! 作用域状态不由 router 的类型参数表达：[`ConnectionServices`] 在创建时绑定它的
//! [`AppServices`]，router 在构造时按值消费一份连接作用域，并在请求上下文里按类型访问
//! 应用/连接服务；请求状态由每请求的 [`RequestState`] 承载。
//!
//! ## location 与路径规范化
//!
//! 路由只接收**资源路径**，不解析 RFC 3986 request target：`location` 中的
//! scheme / authority / query / fragment 不会被识别，`//host/path`、
//! `http://host/path` 等形态也不会被当作 `/path` 命中。路由模式里的
//! `{id}` / `{*rest}` / `{{` / `}}` 是 `matchit_route` 的模式语言，不参与 URI 解析。
//!
//! 路径规范化（dot-segment、重复斜杠、percent-encoding、尾斜杠）由协议 / 请求入口
//! 统一定义；[`super::serve_handler_`] 在请求入口调用
//! [`mptp_wire::path::normalize_path`] 规范化一次，路由与 Cookie/Auth 共用同一份
//! canonical path。本模块不自行定义另一套规范化规则，[`normalize_`] 只负责路由匹配时
//! 忽略首尾 `/`。
//!
//! ## 405 / Root 与候选端点查询
//!
//! `405`（路径命中但方法不允许）与 `Root`（路径未命中）同样经过中间件管线：router 在
//! 装配期持有两个空元数据的合成端点——承载框架级 405 终端的
//! `method_not_allowed_endpoint_` 与包装根 handler 的 `root_endpoint_`；每次派发的结果
//! 类别（[`RouteResultKind`](crate::RouteResultKind)）、允许方法集合与候选端点视图经
//! [`MptpContext`](crate::MptpContext) 暴露给中间件。合成端点不继承端点级 / 组默认
//! 元数据与 `RequireAuth`。
//!
//! [`TrRouteMatcher::route_candidates`] 是零分配的按路径候选查询：借用 router 与
//! `location` 返回 [`RouteCandidates`]，枚举胜出路径模式上**全部**端点（不按方法筛选、
//! 不执行任何 handler）。递归与优先级严格对齐 [`TrRouteMatcher::match_route`]：本层路径
//! 命中即不再查子 router；否则按 `routers_` 顺序取第一个前缀匹配的子 router 递归；都未
//! 命中返回 `None`。候选端点的允许方法并集与 405 的 `allowed` 同源（都经
//! [`endpoints_allowed_`] 计算）。
//!
//! # `router_`: the layered router (P0)
//!
//! Each router owns a local table rooted at itself. Matching tries handler rules, then child
//! routers (recursively), then the root endpoint. The trie is `matchit_route`; the child list
//! is an allocator-parameterised `Vec` built at assembly time. Application/connection
//! services live in scoped containers, not in router type parameters.
//!
//! 405 and root fallbacks also run through the middleware pipeline via metadata-less
//! synthetic endpoints. `route_candidates` is a zero-allocation, borrow-only query that lists
//! every endpoint on the winning path pattern without filtering by method or running any
//! handler; its recursion and precedence mirror `match_route`, and its allowed method set
//! shares one source with the 405 `allowed` set.

use alloc::{sync::Arc, vec::Vec};
use core::{alloc::AllocatorClone, any::Any};

use abs_mptp::spec::access_method::AccessMethod;
use bumplist_alloc::TrBumpListAlloc;
use matchit_route::Router as Trie;
use mptp_smux::{MethodSet, ServeError, serving::config::TrConfig};

use super::{
    CancellationSource, RequestCancel,
    endpoint_::{Endpoint, EndpointSet, endpoints_allowed_},
    handler_::TrEndpointHandler,
    metadata_::EndpointMetadata,
    middleware_::{Pipeline, TrMiddleware},
    route_params_::RouteParams,
    scope_::{AppServices, ConnectionServices},
    serve_handler_::MethodNotAllowedHandler_,
};
use crate::{DefaultBump, x_deps::abs_mptp};

/// 一次匹配的结果，泛型于端点值类型 `V`（便于纯逻辑单测）。
///
/// 生产类型见 [`MatchOutcome`]（`V = Endpoint<C, B>`）。
#[doc(hidden)]
pub enum Matched<'f, V> {
    /// 路径 + 方法都命中。
    Found {
        /// 命中的端点。
        value: &'f V,

        /// 零拷贝路径参数。
        params: RouteParams<'f>,
    },

    /// 路径命中但方法不在该路径允许的集合内。
    MethodNotAllowed {
        /// 该路径上允许的方法集合。
        allowed: MethodSet,
    },

    /// 本层没有命中任何路径，交给根 endpoint。
    Root,
}

/// 错误观测回调：处理器 / 中间件出错时上报，错误文本不上线。
///
/// 用 `Arc<dyn Fn>` 而不是泛型，是为了让 hook 与 router 的 `C` / `B` 无关，也不给装配
/// 类型再添一个参数。
pub(crate) type ErrorHook = Arc<dyn Fn(&ServeError) + Send + Sync>;

/// 服务端路由的匹配结果。
///
/// `B` 与 [`RadixRouter`] 的分配器一致：它同时用于端点集合与端点元数据集合。
pub type MatchOutcome<'f, C, B = DefaultBump> = Matched<'f, Endpoint<C, B>>;

/// 一个路径模式命中的候选端点视图（装配期只读、请求路径零分配借用）。
///
/// 候选查询枚举的是**胜出路径模式**上的全部端点：不按方法筛选，包含当前方法不接受的
/// 端点；同一路径上按装配顺序排列，与 `match_route` 按方法选择时扫描的顺序一致。返回
/// 视图不复制端点、不执行任何 handler，也不能存活超过本次借用 `'f`。
///
/// `allowed_methods()` 与 `MatchOutcome::MethodNotAllowed` 的 `allowed` 同源：对同一个
/// 路径二者恒等（都经 `EndpointSet` 的同一份并集计算）。
///
/// 视图借用 router 与 `location`：`params` 借用路由表与 `location`，`endpoints` 借用
/// 路由表；因此它不能存进要求 `'static` 的 [`RequestState`](crate::RequestState)，需要
/// 请求内访问时经 [`MptpContext::route_candidates`](crate::MptpContext::route_candidates)。
///
/// # `RouteCandidates`: the endpoints on the winning path
///
/// Lists every endpoint on the winning path pattern (unfiltered by method, in assembly
/// order). The view is borrowed, allocation-free, and never runs a handler; its allowed
/// method set equals the 405 `allowed` set for the same path.
pub struct RouteCandidates<'f, C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 命中路径模式的零拷贝路径参数。
    params_: RouteParams<'f>,

    /// 该路径模式上的全部端点（装配顺序，不按方法过滤）。
    endpoints_: &'f [Endpoint<C, B>],
}

impl<'f, C, B> RouteCandidates<'f, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 命中路径模式的零拷贝路径参数（与 `match_route` 的 `Found` 同源）。
    pub fn params(&self) -> &RouteParams<'f> {
        &self.params_
    }

    /// 该路径上的全部端点（装配顺序，包含当前方法不接受的端点）。
    pub fn endpoints(&self) -> &'f [Endpoint<C, B>] {
        self.endpoints_
    }

    /// 候选端点个数。
    pub fn len(&self) -> usize {
        self.endpoints_.len()
    }

    /// 是否没有候选端点（正常命中的路径模式至少挂了一个端点；为防御性 API 保留）。
    pub fn is_empty(&self) -> bool {
        self.endpoints_.is_empty()
    }

    /// 候选端点方法集合的并集（与 405 的 `allowed` 同源）。
    pub fn allowed_methods(&self) -> MethodSet {
        endpoints_allowed_(self.endpoints_)
    }

    /// 按方法选择第一个接受它的端点（与 `match_route` 的 `Found` 选择一致）。
    pub fn select(&self, method: AccessMethod) -> Option<&'f Endpoint<C, B>> {
        self.endpoints_
            .iter()
            .find(|endpoint| endpoint.accepts(method))
    }
}

/// 一个 router 的匹配契约。
///
/// 对象安全：返回类型是具体类型 [`MatchOutcome`]，因此子 router 可以用
/// [`alloc::sync::Arc<dyn TrRouteMatcher>`](alloc::sync::Arc) 擦除。
pub trait TrRouteMatcher<C, B = DefaultBump>: Send + Sync
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 在「相对于本 router 根」的 `location` 上匹配。
    ///
    /// `location` 是资源路径，不是 RFC 3986 request target：路由不解析 scheme /
    /// authority / query / fragment。匹配前只忽略首尾 `/`（路由表等价约定），不做
    /// dot-segment、重复斜杠或 percent-encoding 规范化；这些属于请求入口的 canonical
    /// path 规则。
    fn match_route<'f>(&'f self, method: AccessMethod, location: &'f str)
    -> MatchOutcome<'f, C, B>;

    /// 返回 `location` 命中的候选端点集合；不按方法筛选、不执行任何 handler。
    ///
    /// 递归与优先级必须与 [`match_route`](Self::match_route) 一致：本层路径命中即返回
    /// （不再查子 router，即使方法不被接受）；否则按顺序取第一个前缀匹配的子 router
    /// 递归；都未命中返回 `None`。默认实现返回 `None`，自定义匹配器据此声明「不提供
    /// 候选查询」——此时 405 仍按 `allowed` 返回，框架的候选视图退化为不可用。
    fn route_candidates<'f>(&'f self, location: &'f str) -> Option<RouteCandidates<'f, C, B>> {
        // 默认不提供候选查询：显式忽略路径参数，自定义匹配器需要时覆盖本方法。
        let _ = location;
        Option::None
    }
}

/// 默认实现：分层 router。
///
/// `C` 是服务端配置类型，`B` 是子 router 列表、同路径端点集合、端点元数据与中间件列表的
/// 装配期 bump 分配器（缺省 [`DefaultBump`]）。当前是**装配期**构建（消费式 `bind` /
/// `bind_router`，无运行期增删）；运行期增删需要 no_std 读多写少锁，属后续 round。
pub struct RadixRouter<C, B = DefaultBump>
where
    C: 'static + TrConfig<B>,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 根兜底合成端点：包装根 handler、空元数据，供管线统一运行。
    ///
    /// 不参与路由匹配，也不继承组默认元数据与端点级 `RequireAuth`；`pattern` 为描述性
    /// 常量 `""`、方法集合为 [`MethodSet::NONE`]。
    root_endpoint_: Endpoint<C, B>,

    /// 框架级 405 合成端点：空元数据 + 从上下文读 `allowed` 写回复的终端处理器。
    ///
    /// 不参与路由匹配，也不继承组默认元数据与端点级 `RequireAuth`；`pattern` 为描述性
    /// 常量 `"<method-not-allowed>"`、方法集合为 [`MethodSet::NONE`]。
    method_not_allowed_endpoint_: Endpoint<C, B>,

    /// handler 规则：精确路径模式 → 同路径端点集合（一个路径可挂多个方法）。
    trie_: Trie<EndpointSet<C, B>>,

    /// 子 router 规则：静态前缀 → 子 router 匹配器（与父层共用同一个分配器类型）。
    #[allow(clippy::type_complexity)]
    routers_: Vec<(&'static str, Arc<dyn TrRouteMatcher<C, B>, B>), B>,

    /// 组默认元数据：绑定时继承给本 router 的每个端点（端点自己的标记优先）。
    ///
    /// 惰性创建：只有调用 [`RadixRouter::with_group_metadata`] 时才需要分配器。
    group_metadata_: Option<EndpointMetadata<B>>,

    /// 请求路径上的中间件链（装配期构建、请求路径只读）。
    pipeline_: Pipeline<C, B>,

    /// 连接作用域共享服务（每连接一份，跨请求共享只读）；它同时持有创建它的应用作用域。
    connection_services_: ConnectionServices<B>,

    /// 连接级取消源：`MptpContext` 的请求级取消句柄从它派生。
    cancel_source_: Arc<CancellationSource, B>,

    /// 错误观测回调（装配期设置，请求路径只读；缺省无）。
    error_hook_: Option<ErrorHook>,
}

impl<C, B> RadixRouter<C, B>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 用根 handler 与连接作用域构造 router；bump 取自连接作用域。
    ///
    /// 应用作用域从连接作用域内部取得（由
    /// [`AppServices::new_connection_in`](crate::AppServices::new_connection_in) 建立关联），
    /// 因此 router 装配 API 不存在把另一份应用服务单独配上来的入口。
    /// 根 handler 实现 [`TrEndpointHandler`]，由框架在内部完成请求级 bump 装箱；调用者
    /// 不需要构造 `Arc<dyn ...>` 或引用装箱扩展。
    pub fn new(
        root: impl TrEndpointHandler<C, B> + 'static,
        connection_services: ConnectionServices<B>,
    ) -> Self {
        let bump = connection_services.allocator_();
        Self::new_in(root, connection_services, bump)
    }

    /// 用根 handler、连接作用域与显式分配器构造 router；显式 bump 也用于内部集合。
    ///
    /// `connection_services` 按值交给 router；一份连接作用域不能通过 router 的构造 API
    /// 被复制到第二个 router，新的连接应通过应用作用域创建新的连接作用域。
    /// 根 handler 实现 [`TrEndpointHandler`]，由框架在内部完成请求级 bump 装箱。
    pub fn new_in(
        root: impl TrEndpointHandler<C, B> + 'static,
        connection_services: ConnectionServices<B>,
        bump: B,
    ) -> Self {
        // 根 handler 包进合成端点：模式 / 方法不参与匹配，空元数据，组元数据不继承。
        let root_endpoint_ = Endpoint::new("", MethodSet::NONE, root, bump.clone());
        // 框架级 405 终端用本 router 的装配期 bump 分配；空元数据，不挂组元数据。
        let method_not_allowed_endpoint_ = Endpoint::new(
            "<method-not-allowed>",
            MethodSet::NONE,
            MethodNotAllowedHandler_,
            bump.clone(),
        );
        RadixRouter {
            root_endpoint_,
            method_not_allowed_endpoint_,
            trie_: Trie::new(),
            routers_: Vec::new_in(bump.clone()),
            pipeline_: Pipeline::new_in(bump.clone()),
            connection_services_: connection_services,
            cancel_source_: Arc::new_in(CancellationSource::new(), bump),
            error_hook_: Option::None,
            group_metadata_: Option::None,
        }
    }
}

impl<C, B> RadixRouter<C, B>
where
    C: 'static + TrConfig<B>,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 本 router 使用的装配期 bump 分配器句柄（克隆）。
    ///
    /// 供装配代码（例如宏生成代码或需要先造端点再绑定）为端点、元数据分配器复用同一
    /// bump；调用者无需接触 handler 的类型擦除装箱类型。
    pub fn allocator(&self) -> B {
        self.routers_.allocator().clone()
    }

    /// 根兜底合成端点（crate 内使用：分派器把它交给管线运行）。
    pub(crate) fn root_endpoint_(&self) -> &Endpoint<C, B> {
        &self.root_endpoint_
    }

    /// 框架级 405 合成端点（crate 内使用：分派器把它交给管线运行）。
    pub(crate) fn method_not_allowed_endpoint_(&self) -> &Endpoint<C, B> {
        &self.method_not_allowed_endpoint_
    }

    /// 按路径枚举候选端点（不按方法筛选、不执行 handler）。
    ///
    /// 提供固有方法是为了让调用者无需导入 [`TrRouteMatcher`] 即可查询；语义与
    /// [`TrRouteMatcher::route_candidates`] 完全一致，递归与优先级和
    /// [`TrRouteMatcher::match_route`] 对齐。
    pub fn route_candidates<'f>(&'f self, location: &'f str) -> Option<RouteCandidates<'f, C, B>> {
        <Self as TrRouteMatcher<C, B>>::route_candidates(self, location)
    }

    /// 应用作用域共享服务。
    pub fn app_services(&self) -> &AppServices<B> {
        self.connection_services_.app_services()
    }

    /// 连接作用域共享服务。
    pub fn connection_services(&self) -> &ConnectionServices<B> {
        &self.connection_services_
    }

    /// 连接级取消源（只读）。
    pub fn cancel_source(&self) -> &CancellationSource {
        self.cancel_source_.as_ref()
    }

    /// 派生一个请求级取消句柄（借用本 router 的取消源）。
    pub fn cancel_token(&self) -> RequestCancel<'_> {
        self.cancel_source_.child_token()
    }

    /// 在静态前缀下挂载一个子 router。
    ///
    /// 请求命中该前缀后，剩余路径交给子 router 递归匹配；本 router 不关心子 router 内部
    /// 规则。当前不做「handler 规则与子 router 前缀重叠」的冲突检测，属后续 round。
    pub fn bind_router(
        mut self,
        prefix: &'static str,
        child: Arc<dyn TrRouteMatcher<C, B>, B>,
    ) -> Self {
        self.routers_.push((prefix, child));
        self
    }

    /// 设置错误观测回调（缺省无）。
    ///
    /// 处理器 / 中间件返回错误时，框架先调用本回调上报，再把「尚未写出回复」的请求兜底成
    /// 500；错误文本**不会**写到线上。回调应自行决定记录 / 计数 / 采样，并且不要 panic
    /// （panic 会打断收尾）。重复调用以最后一次为准。
    pub fn with_error_hook(mut self, hook: impl Fn(&ServeError) + Send + Sync + 'static) -> Self {
        self.error_hook_ = Option::Some(Arc::new(hook));
        self
    }

    /// 错误观测回调（crate 内使用）。
    pub(crate) fn error_hook_(&self) -> Option<&ErrorHook> {
        self.error_hook_.as_ref()
    }

    /// 追加一个中间件（装配顺序即执行顺序）。
    pub fn use_middleware(mut self, middleware: impl TrMiddleware<C, B> + 'static) -> Self {
        self.pipeline_ = self.pipeline_.use_middleware(middleware);
        self
    }

    /// 本 router 的中间件链。
    pub fn pipeline(&self) -> &Pipeline<C, B> {
        &self.pipeline_
    }
}

impl<C, B> RadixRouter<C, B>
where
    C: 'static + TrConfig<B>,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 设置一条组默认元数据：之后绑定到本 router 的每个端点都会继承它。
    ///
    /// 继承是「只补缺失类型」：端点自己用 [`Endpoint::with_metadata`] 声明的同类型标记
    /// 优先。组元数据在绑定时快照进端点，因此**先设置组元数据、再绑定端点**。
    ///
    /// 子 router 的继承是显式的：用 [`group_metadata`](Self::group_metadata) 取出父层
    /// 组元数据，在构造子 router 时调用本方法（`dyn TrRouteMatcher` 已经把子 router 类型
    /// 擦除，父层无法在 `bind_router` 时改写它）。
    pub fn with_group_metadata<T>(mut self, value: T) -> Self
    where
        T: Any + Send + Sync + 'static,
    {
        match &mut self.group_metadata_ {
            Option::Some(group) => group.insert(value),
            Option::None => {
                let mut group = EndpointMetadata::new_in(self.routers_.allocator().clone());
                group.insert(value);
                self.group_metadata_ = Option::Some(group);
            }
        }
        self
    }

    /// 本 router 的组默认元数据（供装配者传给子 router）。
    pub fn group_metadata(&self) -> Option<&EndpointMetadata<B>> {
        self.group_metadata_.as_ref()
    }

    /// 绑定一条 handler 规则：`pattern` + 方法集合 + 终端处理器。
    ///
    /// 消费式构建；`pattern` 是相对本 router 根的路径模式（支持 `{name}` / `{*rest}`）。
    /// 同一 `pattern` 可以绑定多次：每次追加一个端点，匹配时按插入顺序取第一个接受该方法的
    /// 端点（设计稿 §6.7 的 `feeds/{id}` 同时挂 `VIEW` + `PULL`）。
    /// **同路径同方法不做冲突检测**，先插入的端点先命中；装配者应让同路径的方法集合互不相交。
    pub fn bind(
        self,
        pattern: &'static str,
        methods: MethodSet,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        let alloc = self.routers_.allocator().clone();
        let endpoint = Endpoint::new(pattern, methods, handler, alloc);
        self.bind_endpoint(endpoint)
    }

    /// 直接绑定一个已经构造好的端点。
    ///
    /// 与 [`bind`](Self::bind) 不同，这里接收一个已经通过
    /// [`Endpoint::with_metadata`](super::Endpoint::with_metadata) 挂上元数据的
    /// [`Endpoint`]，供「先造端点、追加元数据、再登记进路径树」的装配路径使用（RPC 宏生成
    /// 的端点正是这种形状）。`pattern` / `methods` 取自端点自身。
    ///
    /// 同 `pattern` 的多次绑定会合并到同一个端点集合（见 [`bind`](Self::bind) 的方法选择
    /// 约定），因此一条路径可以同时挂多个不同方法集合的端点。
    pub fn bind_endpoint(
        mut self,
        mut endpoint: Endpoint<C, B>,
    ) -> Result<Self, matchit_route::InsertError> {
        // 组默认元数据只补端点没有的类型（端点自己的声明优先）。
        if let Option::Some(group) = &self.group_metadata_ {
            endpoint.inherit_metadata(group);
        }
        let normalized = normalize_(endpoint.pattern());
        // 同路径已有端点时取出集合追加；没有则用本 router 的分配器新建集合。
        // 先 `remove` 再 `insert` 是 `matchit_route` 目前唯一的「按路由模式取回值」路径，
        // 移除后马上插回同一路由，因此不会破坏其它路由。
        let mut set = match self.trie_.remove(normalized) {
            Option::Some(set) => set,
            Option::None => EndpointSet::new_in(self.routers_.allocator().clone()),
        };
        set.push(endpoint);
        self.trie_.insert(normalized, set)?;
        Result::Ok(self)
    }

    /// 一个 handler 同时响应多种方法。
    pub fn on(
        self,
        pattern: &'static str,
        methods: MethodSet,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, methods, handler)
    }

    /// `Head` 方法糖。
    pub fn head(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::HEAD, handler)
    }

    /// `View` 方法糖。
    pub fn view(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::VIEW, handler)
    }

    /// `Post` 方法糖。
    pub fn post(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::POST, handler)
    }

    /// `Drop` 方法糖。
    pub fn drop(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::DROP, handler)
    }

    /// `Push` 方法糖。
    pub fn push(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::PUSH, handler)
    }

    /// `Pull` 方法糖。
    pub fn pull(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::PULL, handler)
    }

    /// `Call` 方法糖。
    pub fn call(
        self,
        pattern: &'static str,
        handler: impl TrEndpointHandler<C, B> + 'static,
    ) -> Result<Self, matchit_route::InsertError> {
        self.bind(pattern, MethodSet::CALL, handler)
    }
}

impl<C, B> TrRouteMatcher<C, B> for RadixRouter<C, B>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn match_route<'f>(
        &'f self,
        method: AccessMethod,
        location: &'f str,
    ) -> MatchOutcome<'f, C, B> {
        // 1. 本层 handler 规则：路径 + 方法精确命中（同路径多端点按方法选一个）；
        //    路径命中后不再查子 router。2. 否则按顺序取第一个前缀匹配的子 router 递归。
        // 3. 都未命中落到本层根 endpoint 兜底。
        find_view_(
            &self.trie_,
            &self.routers_,
            location,
            |set, params| match set.select(method) {
                Option::Some(endpoint) => Matched::Found {
                    value: endpoint,
                    params,
                },
                Option::None => Matched::MethodNotAllowed {
                    allowed: set.allowed(),
                },
            },
            |child, remaining| Option::Some(child.match_route(method, remaining)),
        )
        .unwrap_or(Matched::Root)
    }

    fn route_candidates<'f>(&'f self, location: &'f str) -> Option<RouteCandidates<'f, C, B>> {
        // 与 `match_route` 共用 `find_view_`：本层路径命中即返回该端点集合的全部端点，
        // 不按方法筛选、不再查子 router；否则按顺序递归第一个前缀匹配的子 router。
        find_view_(
            &self.trie_,
            &self.routers_,
            location,
            |set, params| RouteCandidates {
                params_: params,
                endpoints_: set.as_slice_(),
            },
            |child, remaining| child.route_candidates(remaining),
        )
    }
}

/// 按「本层路径命中 → 子 router 依次递归 → 未命中」的共同优先级定位一个路由视图。
///
/// 与 `C` / `B` 无关，因此可以在单测里用简单值类型验证两条查询路径共享的优先级与递归
/// 语义；生产路径由 [`RadixRouter::match_route`] 与 [`RadixRouter::route_candidates`]
/// 调用，保证「405 允许集合」「按方法选择」与「候选端点枚举」不会各自漂移。
///
/// - 本层 `trie` 的路径模式命中：调用 `hit` 交出结果，**不再**查子 router（即使方法不
///   被接受——与 `match_route` 一致）；
/// - 否则按 `routers` 顺序取第一个前缀匹配的子 router，调用 `recurse` 递归；
/// - 都未命中返回 `None`。
fn find_view_<'f, V, R, O>(
    trie: &'f Trie<V>,
    routers: &'f [(&'static str, R)],
    location: &'f str,
    hit: impl FnOnce(&'f V, RouteParams<'f>) -> O,
    recurse: impl Fn(&'f R, &'f str) -> Option<O>,
) -> Option<O> {
    if let Result::Ok(matchit_route::Match { value, params }) = trie.at(normalize_(location)) {
        return Option::Some(hit(value, RouteParams::new_(params)));
    }
    for (prefix, child) in routers {
        if let Option::Some(remaining) = strip_prefix_(prefix, location) {
            return recurse(child, remaining);
        }
    }
    Option::None
}

/// 纯匹配：路径 + 方法 → 值（仅供单测）。
///
/// 与 `C` / `B` 无关，因此可以在单测里用简单值类型（如 `&'static str`）验证本层路径
/// 命中的匹配语义；它委托 [`find_view_`]，因此与生产路径 [`RadixRouter::match_route`]
/// 共享同一段「路径命中即返回」的实现。生产构建不调用它，用 `#[cfg(test)]` 关闭。
#[cfg(test)]
fn match_method_<'f, V, E>(
    trie: &'f Trie<V>,
    location: &'f str,
    select: impl Fn(&'f V) -> Option<&'f E>,
    allowed: impl Fn(&'f V) -> MethodSet,
) -> Matched<'f, E> {
    // 纯匹配没有子 router：用静态空切片让 `find_view_` 与生产路径共享本层路径命中的
    // 语义，同时不引入任何子 router 递归。
    let routers: &'static [(&'static str, ())] = &[];
    find_view_(
        trie,
        routers,
        location,
        |value, params| match select(value) {
            Option::Some(endpoint) => Matched::Found {
                value: endpoint,
                params,
            },
            Option::None => Matched::MethodNotAllowed {
                allowed: allowed(value),
            },
        },
        |_, _| Option::None,
    )
    .unwrap_or(Matched::Root)
}

/// 剥掉静态前缀，返回剩余路径（在 `/` 段边界上）。
///
/// 与 [`normalize_`] 一致：前后空白斜杠被忽略；前缀必须按完整路径段命中，`/topic` 匹配
/// `/topic/chat` 但不匹配 `/topicx`。
fn strip_prefix_<'a>(prefix: &str, location: &'a str) -> Option<&'a str> {
    let prefix = normalize_(prefix);
    let location = normalize_(location);
    if prefix.is_empty() {
        return Option::Some(location);
    }
    let rest = location.strip_prefix(prefix)?;
    if rest.is_empty() {
        return Option::Some("");
    }
    rest.strip_prefix('/')
}

/// 路由匹配用的边界处理：去掉首尾 `/`，与现有 `rpc_core_v1` 的约定一致。
///
/// 这不是 canonical path 规范化：它不处理 dot-segment、重复斜杠或 percent-encoding，
/// 路由模式与请求路径都不在这里做 URI 解析。
fn normalize_(path: &str) -> &str {
    path.trim_matches('/')
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;
    use core::cell::Cell;

    use super::*;
    use crate::x_deps::mptp_wire;

    /// 测试路径 + 方法都命中时返回 `Found` 与零拷贝参数。
    /// Test that a matching path and method return `Found` with zero-copy params.
    ///
    /// - 手段：登记 `feeds/{id}`，选择闭包按 `View` 命中并用 `feeds/42` 匹配。
    /// - 判断：结果是 `Found`，值为 `"feed"`，参数 `id == "42"`。
    ///
    /// - Means: register `feeds/{id}`, let the selector accept `View`, match `feeds/42`.
    /// - Verdict: the result is `Found`, the value is `"feed"` and `id == "42"`.
    #[test]
    fn found_with_params_() {
        let mut trie = Trie::new();
        trie.insert("feeds/{id}", "feed").expect("登记规则");

        let matched = match_method_(
            &trie,
            "feeds/42",
            |_: &&'static str| Option::Some(&"feed"),
            |_: &&'static str| MethodSet::VIEW,
        );
        match matched {
            Matched::Found { value, params } => {
                assert_eq!(*value, "feed");
                assert_eq!(params.get("id"), Option::Some("42"));
            }
            _ => panic!("应当 Found，实际命中了其它分支"),
        }
    }

    /// 测试路径命中但方法不允许时返回 `MethodNotAllowed` 与允许集合。
    /// Test that a path hit with a disallowed method reports `MethodNotAllowed`.
    ///
    /// - 手段：登记 `echo`（允许集合 `View`），选择闭包返回 `None`。
    /// - 判断：结果是 `MethodNotAllowed { allowed: VIEW }`。
    ///
    /// - Means: register `echo` with an allowed set of `View` and let the selector reject.
    /// - Verdict: the result is `MethodNotAllowed { allowed: VIEW }`.
    #[test]
    fn method_not_allowed_() {
        let mut trie = Trie::new();
        trie.insert("echo", "echo").expect("登记规则");

        let matched = match_method_(
            &trie,
            "echo",
            |_: &&'static str| Option::None::<&&'static str>,
            |_: &&'static str| MethodSet::VIEW,
        );
        match matched {
            Matched::MethodNotAllowed { allowed } => assert_eq!(allowed, MethodSet::VIEW),
            _ => panic!("应当 MethodNotAllowed，实际命中了其它分支"),
        }
    }

    /// 测试路径未命中时返回 `Root`。
    /// Test that an unmatched path returns `Root`.
    ///
    /// - 手段：空 trie 上匹配任意路径。
    /// - 判断：结果是 `Root`。
    ///
    /// - Means: match any path on an empty trie.
    /// - Verdict: the result is `Root`.
    #[test]
    fn root_fallback_() {
        let trie = Trie::<&'static str>::new();
        let matched = match_method_(
            &trie,
            "nowhere",
            |_: &&'static str| Option::None::<&&'static str>,
            |_: &&'static str| MethodSet::ALL,
        );
        assert!(matches!(matched, Matched::Root));
    }

    /// 测试用端点值：只关心名字与方法集合，用于纯匹配逻辑测试。
    #[derive(Clone, Copy, Debug)]
    struct TestValue {
        /// 端点名字。
        name_: &'static str,

        /// 本端点接受的方法集合。
        methods_: MethodSet,
    }

    /// 测试同一路径上的多个端点按方法各选其一（设计稿 §6.7 的 VIEW + PULL）。
    /// Test that multiple endpoints on one path are selected by method.
    ///
    /// - 手段：同一条 `feeds/{id}` 上挂 `view`（VIEW）与 `pull`（PULL）两个值，分别用
    ///   `View` / `Pull` 调 `match_method_`，选择闭包按方法集合命中。
    /// - 判断：两次都返回 `Found`，选中值的名字分别是 `view` / `pull`——同路径不再被
    ///   「一个端点」限制。
    ///
    /// - Means: put `view` (VIEW) and `pull` (PULL) on one `feeds/{id}` and match with
    ///   `View` / `Pull`, selecting by the endpoint method set.
    /// - Verdict: both return `Found` with the corresponding value name.
    #[test]
    fn same_path_selects_by_method_() {
        let mut trie = Trie::new();
        trie.insert(
            "feeds/{id}",
            alloc::vec![
                TestValue {
                    name_: "view",
                    methods_: MethodSet::VIEW,
                },
                TestValue {
                    name_: "pull",
                    methods_: MethodSet::PULL,
                },
            ],
        )
        .expect("登记规则");

        let view = match_method_(
            &trie,
            "feeds/42",
            |set| {
                set.iter()
                    .find(|value| value.methods_.contains(AccessMethod::View))
            },
            |set| {
                set.iter()
                    .fold(MethodSet::NONE, |acc, value| acc.union(value.methods_))
            },
        );
        match view {
            Matched::Found { value, params } => {
                assert_eq!(value.name_, "view");
                assert_eq!(params.get("id"), Option::Some("42"));
            }
            _ => panic!("View 应当命中 view 端点"),
        }

        let pull = match_method_(
            &trie,
            "feeds/42",
            |set| {
                set.iter()
                    .find(|value| value.methods_.contains(AccessMethod::Pull))
            },
            |set| {
                set.iter()
                    .fold(MethodSet::NONE, |acc, value| acc.union(value.methods_))
            },
        );
        match pull {
            Matched::Found { value, .. } => assert_eq!(value.name_, "pull"),
            _ => panic!("Pull 应当命中 pull 端点"),
        }
    }

    /// 测试同路径 405 的 `Allow` 是集合内所有端点方法的并集。
    /// Test that the 405 `Allow` set is the union of every endpoint on the path.
    ///
    /// - 手段：同一条 `feeds/{id}` 上挂 VIEW 与 PULL，用 `Call` 匹配，选择闭包全部拒绝。
    /// - 判断：`MethodNotAllowed { allowed }` 等于 `VIEW | PULL`——不是第一个端点的方法。
    ///
    /// - Means: put VIEW and PULL on one path, match with `Call`, and reject in selection.
    /// - Verdict: `allowed` equals `VIEW | PULL`, not just the first endpoint's set.
    #[test]
    fn allowed_is_union_on_405_() {
        let mut trie = Trie::new();
        trie.insert(
            "feeds/{id}",
            alloc::vec![
                TestValue {
                    name_: "view",
                    methods_: MethodSet::VIEW,
                },
                TestValue {
                    name_: "pull",
                    methods_: MethodSet::PULL,
                },
            ],
        )
        .expect("登记规则");

        let matched = match_method_(
            &trie,
            "feeds/42",
            |_: &Vec<TestValue>| Option::None::<&TestValue>,
            |set| {
                set.iter()
                    .fold(MethodSet::NONE, |acc, value| acc.union(value.methods_))
            },
        );
        match matched {
            Matched::MethodNotAllowed { allowed } => {
                assert_eq!(allowed, MethodSet::VIEW.union(MethodSet::PULL));
            }
            _ => panic!("应当 MethodNotAllowed，实际命中了其它分支"),
        }
    }

    /// 测试路径规范化去掉了首尾斜杠。
    /// Test that path normalization trims leading and trailing slashes.
    ///
    /// - 手段：对 `/feeds/` 调用 `normalize_`。
    /// - 判断：结果是 `feeds`。
    ///
    /// - Means: call `normalize_` on `/feeds/`.
    /// - Verdict: the result is `feeds`.
    #[test]
    fn normalize_trims_slashes_() {
        assert_eq!(normalize_("/feeds/"), "feeds");
        assert_eq!(normalize_("feeds"), "feeds");
    }

    /// 测试 canonical path 经路由边界处理后能命中已登记的路径模式。
    /// Test that a canonical path matches a registered route pattern after the router's
    /// boundary handling.
    ///
    /// - 手段：用 `mptp_wire::path::normalize_path` 规范化包含重复斜杠、dot-segment 与
    ///   尾斜杠的 `/api//v1/../v1/`，再调用 `match_method_` 匹配 `api/v1`。
    /// - 判断：规范化结果为 `/api/v1/`，且路由匹配返回 `Found`。
    ///
    /// - Means: canonicalize `/api//v1/../v1/` with `mptp_wire::path::normalize_path`,
    ///   then match `api/v1` through `match_method_`.
    /// - Verdict: the canonical path is `/api/v1/` and the route match returns `Found`.
    #[test]
    fn canonical_path_matches_route_() {
        let mut trie = Trie::new();
        trie.insert("api/v1", "endpoint").expect("登记规则");

        let location = mptp_wire::path::normalize_path("/api//v1/../v1/", Global);
        assert_eq!(location.as_str(), "/api/v1/");
        let matched = match_method_(
            &trie,
            location.as_str(),
            |_: &&'static str| Option::Some(&"endpoint"),
            |_: &&'static str| MethodSet::VIEW,
        );
        assert!(
            matches!(matched, Matched::Found { .. }),
            "canonical path 应命中 api/v1"
        );
    }

    /// 测试以 authority 形态给出的 location 不会按路径路由命中。
    /// Test that an authority-shaped location does not match a path route.
    ///
    /// - 手段：登记 `api/v1`，分别用带 authority / scheme 的形态与纯路径调用
    ///   `match_method_`。
    /// - 判断：`//example.com/api/v1`、`http://example.com/api/v1` 与带 query 的
    ///   authority 形态都返回 `Root`（不命中）；纯路径 `/api/v1` 仍命中。
    ///
    /// - Means: register `api/v1`, then call `match_method_` with authority/scheme
    ///   forms and with the pure path.
    /// - Verdict: `//example.com/api/v1`, `http://example.com/api/v1` and the
    ///   authority form with a query all return `Root`; the pure path `/api/v1` matches.
    #[test]
    fn authority_shaped_location_does_not_match_() {
        let mut trie = Trie::new();
        trie.insert("api/v1", "endpoint").expect("登记规则");

        for location in [
            "//example.com/api/v1",
            "http://example.com/api/v1",
            "//example.com/api/v1?x=1",
        ] {
            let matched = match_method_(
                &trie,
                location,
                |_: &&'static str| Option::Some(&"endpoint"),
                |_: &&'static str| MethodSet::VIEW,
            );
            assert!(
                matches!(matched, Matched::Root),
                "authority 形态 {location} 不应被当作路径命中"
            );
        }

        let pure = match_method_(
            &trie,
            "/api/v1",
            |_: &&'static str| Option::Some(&"endpoint"),
            |_: &&'static str| MethodSet::VIEW,
        );
        assert!(
            matches!(pure, Matched::Found { .. }),
            "纯路径 /api/v1 应正常命中"
        );
    }

    /// 测试前缀剥离在完整路径段边界上工作。
    /// Test that prefix stripping works on whole-segment boundaries.
    ///
    /// - 手段：用 `api/v1` 剥离 `api/v1/goods`、`api/v10/goods`、`api/v1`。
    /// - 判断：第一条得到 `goods`，第二条为 `None`，第三条得到空串。
    ///
    /// - Means: strip `api/v1` from a normal path, a look-alike prefix and the exact path.
    /// - Verdict: the first yields `goods`, the second `None`, the third an empty slice.
    #[test]
    fn strip_prefix_on_segment_boundary_() {
        assert_eq!(
            strip_prefix_("api/v1", "/api/v1/goods"),
            Option::Some("goods")
        );
        assert_eq!(strip_prefix_("api/v1", "/api/v10/goods"), Option::None);
        assert_eq!(strip_prefix_("api/v1", "/api/v1"), Option::Some(""));
    }

    /// 测试候选查询核心（无子 router）：返回命中集合的全部端点切片与路径参数。
    ///
    /// 它与 `RadixRouter::route_candidates` 共用 [`find_view_`] 与「命中集合取端点切片」
    /// 的逻辑，只是把 `EndpointSet` 换成 `Vec<TestValue>`：Unit 测试没有具体的
    /// `TrConfig` 配置类型，无法构造真实 `RadixRouter`，因此用这种等价的数据形状验证
    /// 优先级、递归与并集语义。
    fn leaf_candidates_<'f>(
        trie: &'f Trie<Vec<TestValue>>,
        location: &'f str,
    ) -> Option<(&'f [TestValue], RouteParams<'f>)> {
        let routers: &'static [(&'static str, ())] = &[];
        find_view_(
            trie,
            routers,
            location,
            |values, params| (values.as_slice(), params),
            |_, _| Option::None,
        )
    }

    /// 测试候选查询返回同一路径上多个方法端点的全部条目（不按方法筛选）。
    /// Test that candidate lookup returns every endpoint on the same path (unfiltered).
    ///
    /// - 手段：在 `feeds/{id}` 上登记 `view`（VIEW）与 `pull`（PULL）两个测试值，调用
    ///   候选查询核心取 `feeds/42` 的候选。
    /// - 判断：返回两个端点且保持装配顺序，路径参数 `id == "42"`；查询不传方法，仍能
    ///   同时看到两种方法各自的端点。
    ///
    /// - Means: register `view` (VIEW) and `pull` (PULL) on `feeds/{id}` and ask the
    ///   candidate core for `feeds/42`.
    /// - Verdict: both endpoints come back in assembly order with `id == "42"`.
    #[test]
    fn candidates_return_all_endpoints_on_same_path_() {
        let mut trie = Trie::new();
        trie.insert(
            "feeds/{id}",
            alloc::vec![
                TestValue {
                    name_: "view",
                    methods_: MethodSet::VIEW,
                },
                TestValue {
                    name_: "pull",
                    methods_: MethodSet::PULL,
                },
            ],
        )
        .expect("登记规则");

        let (endpoints, params) = leaf_candidates_(&trie, "feeds/42").expect("路径应命中");
        assert_eq!(endpoints.len(), 2, "同路径的两个端点都应出现在候选里");
        assert_eq!(endpoints[0].name_, "view");
        assert_eq!(endpoints[1].name_, "pull");
        assert_eq!(params.get("id"), Option::Some("42"));
    }

    /// 测试 405 的 `allowed` 与候选端点方法并集一致。
    /// Test that the 405 `allowed` set equals the union of candidate methods.
    ///
    /// - 手段：`feeds/{id}` 上挂 VIEW 与 PULL，先用全拒绝选择闭包调 `match_method_` 取
    ///   `MethodNotAllowed { allowed }`，再用候选查询取同一路径的端点并求方法并集。
    /// - 判断：`allowed` 与候选并集相等，且都等于 `VIEW | PULL`——两处同源，不会漂移。
    ///
    /// - Means: put VIEW and PULL on `feeds/{id}`, get `allowed` from a rejecting
    ///   `match_method_`, then union the methods of the candidates for the same path.
    /// - Verdict: `allowed` equals the candidate union and both equal `VIEW | PULL`.
    #[test]
    fn allowed_matches_candidates_union_on_405_() {
        let mut trie = Trie::new();
        trie.insert(
            "feeds/{id}",
            alloc::vec![
                TestValue {
                    name_: "view",
                    methods_: MethodSet::VIEW,
                },
                TestValue {
                    name_: "pull",
                    methods_: MethodSet::PULL,
                },
            ],
        )
        .expect("登记规则");

        let allowed = match match_method_(
            &trie,
            "feeds/42",
            |_: &Vec<TestValue>| Option::None::<&TestValue>,
            |set| {
                set.iter()
                    .fold(MethodSet::NONE, |acc, value| acc.union(value.methods_))
            },
        ) {
            Matched::MethodNotAllowed { allowed } => allowed,
            _ => panic!("应当 MethodNotAllowed，实际命中了其它分支"),
        };

        let (endpoints, _) = leaf_candidates_(&trie, "feeds/42").expect("路径应命中");
        let candidate_union = endpoints
            .iter()
            .fold(MethodSet::NONE, |acc, value| acc.union(value.methods_));
        assert_eq!(allowed, candidate_union);
        assert_eq!(candidate_union, MethodSet::VIEW.union(MethodSet::PULL));
    }

    /// 测试候选查询按前缀递归到第一个命中的子 router，并在前缀不命中时返回 `None`。
    /// Test that candidate lookup recurses into the first prefix-matching child router and
    /// yields `None` when no prefix matches.
    ///
    /// - 手段：父 trie 只登记 `parent-only`，子 trie 登记 `chat/{room}`，以 `topic` 前缀
    ///   挂“子 router”，递归闭包复刻 `route_candidates` 在子 trie 上再查剩余路径的语义；
    ///   分别查询 `/topic/chat/42` 与 `/topicx/chat/42`。
    /// - 判断：前者拿到子 trie 的两个端点、装配顺序不变、参数 `room == "42"`；后者因前缀
    ///   只在完整路径段上匹配而返回 `None`。
    ///
    /// - Means: parent trie registers `parent-only`, child trie registers `chat/{room}`
    ///   under the `topic` prefix; query `/topic/chat/42` and `/topicx/chat/42`.
    /// - Verdict: the child's two endpoints come back in order with `room == "42"`, while
    ///   the look-alike prefix yields `None`.
    #[test]
    fn candidates_recurse_into_child_router_() {
        let mut parent = Trie::new();
        parent
            .insert(
                "parent-only",
                alloc::vec![TestValue {
                    name_: "parent",
                    methods_: MethodSet::VIEW,
                }],
            )
            .expect("登记父层规则");
        let mut child = Trie::new();
        child
            .insert(
                "chat/{room}",
                alloc::vec![
                    TestValue {
                        name_: "child-view",
                        methods_: MethodSet::VIEW,
                    },
                    TestValue {
                        name_: "child-pull",
                        methods_: MethodSet::PULL,
                    },
                ],
            )
            .expect("登记子层规则");

        let routers: &[(&'static str, &Trie<Vec<TestValue>>)] = &[("topic", &child)];
        let found = find_view_(
            &parent,
            routers,
            "/topic/chat/42",
            |values: &Vec<TestValue>, params| (values.as_slice(), params),
            |child_trie, remaining| leaf_candidates_(child_trie, remaining),
        )
        .expect("子 router 应命中");
        assert_eq!(found.0.len(), 2);
        assert_eq!(found.0[0].name_, "child-view");
        assert_eq!(found.0[1].name_, "child-pull");
        assert_eq!(found.1.get("room"), Option::Some("42"));

        let missed = find_view_(
            &parent,
            routers,
            "/topicx/chat/42",
            |values: &Vec<TestValue>, params| (values.as_slice(), params),
            |child_trie, remaining| leaf_candidates_(child_trie, remaining),
        );
        assert!(missed.is_none(), "前缀不按完整路径段匹配时应返回 None");
    }

    /// 测试路径未命中时候选查询返回 `None`（空表与无前缀命中的子 router 两种情形）。
    /// Test that an unmatched path yields `None` for both an empty trie and a non-matching
    /// child prefix.
    ///
    /// - 手段：空 trie 查询任意路径；再让父 trie 登记 `other`、子 router 前缀 `topic`，
    ///   查询完全不匹配的 `/nope`。
    /// - 判断：两次都返回 `None`——候选查询不会为未知路径伪造一个空候选视图。
    ///
    /// - Means: query any path on an empty trie, then query `/nope` against a parent with
    ///   `other` registered and a `topic` child.
    /// - Verdict: both return `None`; an unknown path never yields a fake empty view.
    #[test]
    fn candidates_miss_returns_none_() {
        let empty = Trie::<Vec<TestValue>>::new();
        assert!(leaf_candidates_(&empty, "nowhere").is_none());

        let mut parent = Trie::new();
        parent
            .insert(
                "other",
                alloc::vec![TestValue {
                    name_: "other",
                    methods_: MethodSet::VIEW,
                }],
            )
            .expect("登记父层规则");
        let child = Trie::<Vec<TestValue>>::new();
        let routers: &[(&'static str, &Trie<Vec<TestValue>>)] = &[("topic", &child)];
        let missed = find_view_(
            &parent,
            routers,
            "/nope",
            |values: &Vec<TestValue>, params| (values.as_slice(), params),
            |child_trie, remaining| leaf_candidates_(child_trie, remaining),
        );
        assert!(missed.is_none(), "未命中任何规则的路径应返回 None");
    }

    /// 测试本层路径命中后不再查询子 router（即使子 router 前缀也匹配）。
    /// Test that a local path hit stops child-router lookup even when a child prefix matches.
    ///
    /// - 手段：父 trie 登记 `topic/chat`（POST 端点），同时在 `topic` 前缀下挂一个也登记
    ///   了 `chat`（VIEW 端点）的子 trie；用计数递归闭包查询 `/topic/chat`。
    /// - 判断：候选来自父层且递归闭包一次也没被调用（计数为 0）——与 `match_route`
    ///   「本层路径命中即不查子 router」的语义一致。
    ///
    /// - Means: parent registers `topic/chat` (POST) while a `topic` child also registers
    ///   `chat` (VIEW); query `/topic/chat` with a counting recurse closure.
    /// - Verdict: the parent's candidate is returned and the recurse closure never runs.
    #[test]
    fn local_hit_does_not_query_child_router_() {
        let mut parent = Trie::new();
        parent
            .insert(
                "topic/chat",
                alloc::vec![TestValue {
                    name_: "parent",
                    methods_: MethodSet::POST,
                }],
            )
            .expect("登记父层规则");
        let mut child = Trie::new();
        child
            .insert(
                "chat",
                alloc::vec![TestValue {
                    name_: "child",
                    methods_: MethodSet::VIEW,
                }],
            )
            .expect("登记子层规则");

        let routers: &[(&'static str, &Trie<Vec<TestValue>>)] = &[("topic", &child)];
        let child_queries = Cell::new(0usize);
        let found = find_view_(
            &parent,
            routers,
            "/topic/chat",
            |values: &Vec<TestValue>, params| (values.as_slice(), params),
            |_child_trie, _remaining| {
                child_queries.set(child_queries.get() + 1usize);
                Option::None
            },
        )
        .expect("本层路径应命中");
        assert_eq!(found.0.len(), 1);
        assert_eq!(found.0[0].name_, "parent");
        assert_eq!(
            child_queries.get(),
            0usize,
            "本层路径命中后不应再查子 router"
        );
    }

    /// 测试候选查询只读装配数据、不触发任何 handler 执行。
    /// Test that candidate lookup only reads assembled data and never runs a handler.
    ///
    /// - 手段：候选核心 `find_view_` 只接受「路径树里的装配期数据 + 路径参数」，查询闭包
    ///   仅取切片、不接收也不调用任何处理器；对同一路径连续查询两次并逐项比对。
    /// - 判断：两次查询交出的端点切片与参数完全相同；核心路径上没有 `TrEndpointHandler`
    ///   调用点——真实 `RadixRouter::route_candidates` 也只是 `Trie::at` 的只读查找 +
    ///   `EndpointSet::as_slice_` 的切片借用，因此候选查询天然不执行 handler（真实 router
    ///   上的计数型 handler 验证由 `mptp_cli` 的 Head 自省集成测试承担）。
    ///
    /// - Means: the candidate core takes only assembled path-tree data plus path params and
    ///   its closures merely borrow slices; query the same path twice.
    /// - Verdict: both queries yield identical slices and params, and no handler call site
    ///   exists on the candidate path.
    #[test]
    fn candidates_never_run_handlers_() {
        let mut trie = Trie::new();
        trie.insert(
            "feeds/{id}",
            alloc::vec![
                TestValue {
                    name_: "view",
                    methods_: MethodSet::VIEW,
                },
                TestValue {
                    name_: "pull",
                    methods_: MethodSet::PULL,
                },
            ],
        )
        .expect("登记规则");

        let first = leaf_candidates_(&trie, "/feeds/42").expect("路径应命中");
        let second = leaf_candidates_(&trie, "/feeds/42").expect("路径应命中");
        assert_eq!(first.0.len(), second.0.len());
        for (a, b) in first.0.iter().zip(second.0.iter()) {
            assert_eq!(a.name_, b.name_);
            assert_eq!(a.methods_, b.methods_);
        }
        assert_eq!(first.1.get("id"), second.1.get("id"));
    }
}
