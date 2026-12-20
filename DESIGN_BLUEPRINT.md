# 关于 RPC 框架该如何设计

本文件描述 RPC 框架使用者的使用场景，以及 `rpc_svc_macro` 在当前阶段的**目标规格**：
宏把一段服务端业务代码展开成 MPTP 端点处理器、`RadixRouter` 登记函数与客户端代理。

> **2026-12-16 修订**：按 `mptp_im_demo` 的实际用法重写。参考基线是该 demo 的 HEAD
> （不含其工作区未提交的 admin 授权改造）。本文件只列 demo 已经验证的能力；已知边界
> 集中写在文末「能力边界」。旧的 interface struct / `RpcRouter` / `service_of` 形状不再
> 描述，历史记录查 `dev-notes/archived/`。
>
> **2026-12-19 措辞修订**：按评审澄清明确目标规格中的几处表述（措辞修订不等同于
> `mptp_im_demo` 已验证）：
> - 宏不实现具体横切策略，但需要提供端点与切面（aspect）关联的最小声明能力，具体形式待确认；
> - `ClientProxy` 的实际运行载体是 `mptp_client::PluggableMptpClient`（内含纯协议
>   `MptpClient<C>`），不是裸 `MptpClient<C>`；
> - 共享所有权优先使用 `mm_ptr::Shared` 替代 `Arc`；
> - controller 的 `#[rpc(访问方法 = "<pattern>")]` 使用 `matchit_route` 路由模式
>   （参数占位如 `{id}`，字面花括号按 `{{` / `}}` 转义），模式捕获的参数应强类型绑定到
>   handler 参数。
>
> **默认 `Head` 与自省（2026-12-19 新需求，尚未实现/验证）**：框架目标是为资源提供默认
> `Head`，按调用者身份/角色告知该资源可采用的访问方法，这要求服务端具备自省能力。
> 具体线上格式、状态语义与自省边界仍待设计评审；步骤 2 的工作假设见 T1.5 Q-06/Q-07。
> 该目标不存在于既有宏实现或本文件旧“能力边界”中，不能据此认为已经支持。
>
> **Handler API 更新（2026-12-19 实现）**：`TrEndpointHandler` 现在是作者 trait，直接
> 返回普通 `Future`；对象安全的 `TrEndpointHandlerBumpExt` 由 blanket impl 自动完成
> 请求级 bump 装箱。业务 handler 不再手写 `HandlerFuture` 或调用 `bump_future_`。

## 本文中涉及的几个角色

1. RPC 框架用户：简称用户，是 Rust 开发人员，他们只对自己的逻辑业务感兴趣；
2. RPC 框架自身：简称框架，为了便于阐述而赋予拟人的角度；
3. 框架设计者和维护者：“我们”，包括 Agent（AI 编程助手）。

## 框架要完成的部分和用户要完成的部分

一个 RPC 通信过程必须有以下三方 crate：

1. 客户端 crate，决定何时以及如何发起 RPC 请求；
2. 服务端 crate，决定如何响应 RPC 请求；
3. 协议端 crate，决定 RPC 通信内容，必须为客户端和服务端共同引用。

协议端 crate 只写两端同意的契约：DTO、service trait、marker、非 Call 路径常量、类型头
元信息、错误映射。它不写传输、不写 UI、不写服务端状态，并且**不直接依赖**
`mptp_serving` / `mptp_smux`（`mptp_smux` 只允许经 `rpc_core_v1` 传递出现）。

## 设计原则与职责边界

1. **宏只做形状转换与切面关联声明，不实现横切策略**：把业务方法展开成端点处理器、
   `RadixRouter` 登记函数与客户端代理；同时允许业务在 controller / API（端点）或 service
   上声明它与某个切面/策略标识的关联（例如通过属性参数、附加元数据或安装 hook）。宏不
   决定这些切面的具体扩展点、执行顺序或策略语义；认证、授权、重试、超时、限流等具体
   执行属于客户端策略层与服务端中间件（方向见
   [`dev-notes/2026-12-16-0634-client-server-policy.md`](dev-notes/2026-12-16-0634-client-server-policy.md)
   与 [`dev-notes/2026-12-15-1935-auth-challenge-flow.md`](dev-notes/2026-12-15-1935-auth-challenge-flow.md)）。
   切面关联的最小形式与表达力仍待确认。
2. **trait 只表达 `CALL`**：一个 service 一条 `CALL /<完整前缀>`，方法名放在请求枚举里，
   不出现在路径上。非 `CALL` 的 `View` / `Post` / `Drop` / `Pull` 用 controller；需要
   完全控制时手写 `TrEndpointHandler`。
3. **每个 service 一个 marker**：marker 携带 `TrRpcInterface::PREFIX`（完整服务前缀）；
   没有 interface struct，也没有 namespace 概念。
4. **装配在装配期完成**：每条连接构建一个 router；service 实例每连接一份（实例自己持有
   连接上下文）。router 构建后只读，不做运行期增删。
5. **服务端横切策略走中间件 + 端点元数据**：`TrMiddleware` / `Pipeline` 在 handler 之前
   读 `EndpointMetadata` 做短路；宏声明的切面关联最终以元数据/策略标识等形式被中间件
   消费，不把具体策略实现塞进宏生成的 dispatch。

---

# RPC API 描述

用户应该编写一个独立的 mod 甚至 crate 来描述客户端和服务端之间的语义协议。
例如业务要求有两大类 RPC API：给顾客用的商品（Goods）服务和给管理员用的商品服务。
那么用户可以编写**协议端 crate** 的代码，设计如下的 trait：

```rust
#![feature(associated_type_defaults, impl_trait_in_assoc_type)]

use abs_cancel::TrMayCancel;
use denco_macro::{Decode, Encode, TrHasTypeId};
use rpc_core_v1::messaging::RpcResult;
use rpc_svc_macro::rpc;

// 假设这里的代码都在一个叫做 goods 的协议端 crate

#[derive(Decode, Encode, TrHasTypeId)]
pub struct GoodsId(u64);

#[derive(Decode, Encode, TrHasTypeId)]
pub struct GoodsInfo {
    // 省略
}

/// 顾客商品服务
#[rpc(service = "customer/goods", api = GoodsCustomerSvc)]
pub trait GoodsCustomerService {
    /// 0 参请求
    fn list(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<GoodsInfo>>>;

    /// 1 参、借用参数（线上是 owned String）
    fn find(&self, name: &str) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<GoodsInfo>>>;

    /// 多参请求（线上是 __Req_register { f0, f1 }）
    fn register(
        &self,
        name: String,
        info: GoodsInfo,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<GoodsId>>;
}

/// 管理员商品服务
#[rpc(service = "admin/goods", api = GoodsAdminSvc)]
pub trait GoodsAdminService {
    fn unregister(
        &self,
        id: GoodsId,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<GoodsInfo>>;
}
```

要点：

- `#[rpc(service = "完整前缀", api = Marker)]` 用于 **trait**；`service` 是完整服务前缀
  （不含首尾 `/`），`api` 是宏在 trait 所在模块生成的零大小 marker。没有 `path` 参数，
  也没有 interface struct / namespace / `services = [...]`。
- 方法必须 `&self`、无泛型、无默认实现，返回
  `impl TrMayCancel<'_, MayCancelOutput = RpcResult<T>>`。
- 请求体按参数个数：0 参 → `()`；1 参 → owned 参数类型；≥2 参 →
  `__Req_<operation> { f0, f1, ... }`（按位置编码，参数名不进线上契约）。
- 参数须能转成 owned 载荷：owned 类型，或白名单借用 `&str` / `&[u8]` / `&String` /
  `&Vec<u8>` / `&Copy` 标量。
- 业务类型使用 denco 的 `Decode` / `Encode` / `TrHasTypeId` 派生；协议 crate 打开
  `rpc_core_v1` 的 `type-id` feature，并直接依赖 `abs_denco`（派生展开会硬编码
  `abs_denco::...`）。

## 宏生成的协议端内容

宏在 trait 所在模块里生成：

- 原 trait 增加隐藏关联类型（带默认值）：`__Req_<operation>`（请求载荷）与 `__Call`
  （请求枚举）；`impl_of` 通过这两个关联类型跨 crate 命名载荷与枚举；
- 零大小 marker（可见性跟随 trait）与 `impl TrRpcInterface for Marker { const PREFIX }`；
- 多参方法的 `__Req_<operation> { pub f0, pub f1, ... }` 位置字段结构体；
- 请求枚举 `XxxServiceCall`：0 参 unit、1 参 newtype、≥2 参 `__Req_*` newtype；变体
  线上名 = trait 方法名（`#[denco(rename = "...")]`）；
- 每方法 `RpcDataTypeInfo` 常量 `{MARKER}_{OPERATION}_INFO`、方法表
  `{MARKER}_METHODS`、service 级 `{MARKER}_INFO`（`RpcServiceInfo`）；
- `impl<'a, C> ServiceTrait for ClientProxy<'a, C, Marker> where C: TrRpcClientConfig`；
  每方法构造枚举变体，调用
  `call_endpoint_typed_with_headers_async::<C, _, T>(...)`，路径直接取
  `<Marker as TrRpcInterface>::PREFIX`。

生成物示意：

```rust
pub struct GoodsCustomerSvc;

impl TrRpcInterface for GoodsCustomerSvc {
    const PREFIX: &'static str = "customer/goods";
}

pub enum GoodsCustomerServiceCall {
    #[denco(rename = "list")]
    List,
    #[denco(rename = "find")]
    Find(String),
    #[denco(rename = "register")]
    Register(__Req_register),
}
```

注意：这里是**共享的 `ClientProxy`** 实现每个 service trait，不是「每个 interface 一个
生成的客户端结构体」；也没有 `RpcClientInterface` / `type Proxy` / `path()` / `select()`。

## 客户端调用

在**客户端 crate** 里，用户这样发起 RPC 请求：

```rust
use goods::{GoodsAdminSvc, GoodsCustomerSvc, GoodsId, GoodsInfo};

let client = Client; // 示意：装配好的 PluggableMptpClient（内含 MptpClient）
let goods: Vec<GoodsInfo> = client
    .call::<GoodsCustomerSvc>()
    .list()
    .may_cancel_with(cancel_tok.child_token())
    .await?;

let info: GoodsInfo = client
    .call::<GoodsAdminSvc>()
    .unregister(id)
    .may_cancel_with(cancel_tok.child_token())
    .await?;
```

- 挂载点是**每个 service 的 marker**：`client.call::<GoodsCustomerSvc>()`，不经过
  `ApiV1` 之类的 interface 类型；
- `ClientProxy` 的运行期载体是 `mptp_client::PluggableMptpClient`（内部持有纯协议实现
  `MptpClient<C>`，并通过插件组合 Cookie、凭据与尝试策略等；不要再把 `ClientProxy`
  描述为只持有 `&MptpClient<C>`）；marker 是零大小类型参数；调用点只出现业务参数，
  路径 / 枚举变体 / 编解码由宏生成；
- 每个方法都返回可取消 future，调用点可以用 `.may_cancel_with(token)` 显式交出取消
  令牌，也可以直接 `.await`；
- 错误统一为 `RpcResult<T>`（`Result<T, RpcError>`）；业务错误在 trait service 侧为
  `RpcError::Service { status, message }`，传输 / 编解码 / 远端错误分别映射为
  `RpcError` 的对应变体。

## 服务端一侧：实现 Call service

在**服务端 crate** 里，用户这样定义 RPC 服务的实现：

```rust
use mm_ptr::Shared;

use abs_cancel::TrMayCancel;
use rpc_core_v1::messaging::RpcResult;
use rpc_svc_macro::rpc;

pub struct GoodsCustomerServiceImpl {
    ctx_: Shared<ConnCtx>,
}

#[rpc(impl_of(GoodsCustomerSvc))]
impl GoodsCustomerService for GoodsCustomerServiceImpl {
    fn list(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<GoodsInfo>>> {
        ReadyAsync::new(Ok(Vec::new()))
    }

    fn find(
        &self,
        name: &str,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<GoodsInfo>>> {
        // 业务实现
    }

    fn register(
        &self,
        name: String,
        info: GoodsInfo,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<GoodsId>> {
        // 业务实现
    }
}
```

要点：

- `#[rpc(impl_of(ServiceMarker))]` 用于 trait impl；marker 必须已在作用域内（`impl_of`
  只接受简单标识符）。它不与 interface 绑定，也不出现 `service_of`。
- 业务 impl 原样保留。宏在同模块生成隐藏模块
  `__rpc_impl_of_<Impl>_via_<Marker>`：
  - `ServiceDispatcher`（实现 `TrEndpointHandler`）：解码请求枚举 → 按变体取方法级
    `RpcDataTypeInfo` → `validate_request_types` → 调业务 impl
    （`.may_cancel_with(ctx.cancel().child_token())`）→ 写 typed 回复或错误状态；
  - `install_into(router, Shared<Impl>)`：绑定一个
    `Endpoint::new(<Marker as TrRpcInterface>::PREFIX, MethodSet::CALL, dispatcher)`
    并挂上 `RpcServiceInfo` 元数据。
- 同一个 `Shared<Impl>` 被该 service 的所有方法共享（**共享所有权优先使用
  `mm_ptr::Shared` 替代 `Arc`**；示例省略 `Shared` 的分配器参数，实际按项目 allocator
  约定书写）；业务方法返回的 future 由用户自己提供
  （例如 `gen_mcf2` 生成的 `ReadyAsync`，或直接返回 `ReadyAsync` / 自定义类型）。
- 每个连接一个 service 实例：trait 方法拿不到 `MptpContext`，连接身份由实例自己持有
  （demo 中为 `ctx_: Shared<ConnCtx>`）。
- `impl_of` 暂不支持泛型 impl 或 impl 级 where 子句；impl 块里不能覆盖 `__Req_*` /
  `__Call`。

## 非 Call 端点：controller

`#[rpc(interface = "...")]` 用于**固有 impl 块**；每个带 `#[rpc(访问方法 = "<pattern>")]`
的方法是一个端点。`<pattern>` 不是普通静态路径字符串，而是相对 `interface` 的
`matchit_route` 路由模式（可含参数占位，如 `{id}`；字面花括号按匹配库规则转义为
`{{` / `}}`）。完整 pattern = `interface + "/" + 相对 pattern`：

```rust
pub struct GoodsAdminController {
    ctx_: Shared<ConnCtx>,
}

#[rpc(interface = "admin/goods")]
impl GoodsAdminController {
    /// View /admin/goods/list
    #[rpc(view = "list")]
    async fn list(&self, query: ListQuery) -> Result<Vec<GoodsInfo>, GoodsError> {
        // ...
    }

    /// Post /admin/goods/name
    #[rpc(post = "name")]
    async fn rename(&self, request: RenameRequest) -> Result<GoodsInfo, GoodsError> {
        // ...
    }

    /// Drop /admin/goods/offline/{id}（`id` 由路由模式强类型绑定）
    #[rpc(drop = "offline/{id}")]
    async fn offline(&self, id: u64) -> Result<(), GoodsError> {
        // ...
    }
}
```

- 访问方法支持 `call` / `view` / `head` / `post` / `drop` / `push` / `pull`；方法默认
  原样保留为辅助方法，只有带 `#[rpc(...)]` 的才是端点。
- 路由模式捕获的参数值应**以强类型方式绑定到 handler 参数**（按方法参数声明的类型
  解析/校验，例如 `id: u64` 或自定义类型），而不是要求业务方法自己从 `ctx.route()`
  取字符串；参数名对应规则、与其他参数来源的组合方式、解析失败时的状态码语义待确认。
- 宏为每个端点生成 `TrEndpointHandler`，并生成
  `__rpc_controller_<Self>::install_into(router, Shared<Self>)`。
- unary 端点：`async fn`，返回 `Result<T, E>`，`E: TrReplyError`；端点支持 0 或 1 个
  body 参数。
- `Head` / `Drop` 的回复不允许带体：宏只写状态；客户端代理走
  `call_endpoint_no_body_async`。
- controller 另生成类型化客户端代理 `{Self}Rpc<'a, C>` 与构造器 `rpc(&client)`，但它
  生成在**服务端 impl 所在隐藏模块**；跨 crate 的客户端不能直接引用它，应使用协议端
  路径常量 + `call_endpoint_async`（demo 的 `im_client` 即如此）。
- controller 客户端代理只覆盖 **1 个 body 参数的 unary 端点**；`Pull` 不生成代理。

## 非 Call 端点：Pull / Push / Head 与手写逃生口

- **宏的 Pull 端点**：controller 方法为普通 `fn`，返回
  `impl TrAsyncIterator<Item = T, Err = E>`；路由模式捕获的参数按参数名/参数类型强类型
  绑定到方法参数（目标语义；当前实现按参数名从 `ctx.route()` 解码，迁移时核对）；宏
  逐项写后缀流。宏**不写响应类型头**（`Body_Type` / `Data_Type_Id`），因此需要类型化
  校验的 Pull 必须手写。
- **Push**：宏目前不提供「读请求后缀 + 回复」的流式支持；有限 Push 用手写 handler。
- **Head**：当前需要「读路径参数 + 自定义响应头 + 无体收尾」时可用手写 handler；
  目标新增默认 `Head` 与调用者感知自省（见文件头 2026-12-19 新需求），具体形态待确认。
- 手写端点与宏端点可以混挂在同一个 router 上：

```rust
// 示意：省略导入与类型别名；实际按当前 mptp_serving API 编写。
// 需要导入 Future、ServeError、TrEndpointHandler、TrConfig、
// TrBumpListAlloc、AllocatorClone 等；不需要 HandlerFuture 或 bump_future_。
impl<C, S, R, B> TrEndpointHandler<C, S, R, B> for GoodsHeadHandler
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, S, R, B>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let Some(Ok(_id)) = ctx.route().get_typed::<u64>("id") else {
                ctx.response(Status::BadRequest).no_body_async().await?;
                return Result::Ok(());
            };
            // 写自定义响应头，无体收尾
            Result::Ok(())
        }
    }
}
```

- 装配时由装配者挂类型头元数据：

```rust
let router = router.bind_endpoint(
    Endpoint::new(
        "im/v1/room/events/{room_id}",
        MethodSet::PULL,
        Arc::new_in(room_events_handler, bump.clone()), // bump：与该 router 相同的 B 分配器
    )
    .with_metadata(room_events_info()),
)?;
```

> 装配片段只示意形状，省略了分配器与泛型参数。当前 `Endpoint::new` 的 handler 是
> `Arc<dyn TrEndpointHandlerBumpExt<..., B>, B>`（作者实现 `TrEndpointHandler`，由
> blanket impl 自动装箱），必须与 router 使用同一 bump（例如
> `Arc::new_in(handler, bump.clone())`）；不能照抄无分配器的 `Arc::new`。

- 类型化 Pull/Push 的元信息由协议端提供（`RpcDataTypeInfo`）；服务端中间件在 handler
  前校验请求头，客户端用同一份元信息写请求头并校验响应头。

### 自由函数（低优先级候选，未纳入当前规格）

`#[rpc(call = "完整/路径")] async fn ...` 形态的代码在历史 demo 中出现过，但实测支持
不稳定；本规格不要求它。修复时若尝试，优先级低于上面几种形态。

## 服务端装配

用户通过生成的 `install_into` 把服务实现注册进 router：

```rust
use abs_mm::CoreAlloc;
use bumplist_alloc::TrBumpListAlloc;
use core::alloc::AllocatorClone;
use mm_ptr::Shared;
use mptp_serving::TrEndpointHandlerBumpExt;
use mptp_smux::serving::config::TrConfig;
use std::sync::Arc;

fn build_router_<C, B>(
    ctx: Shared<ConnCtx>,
    bump: B,
) -> anyhow::Result<RadixRouter<C, (), (), B>>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    // 顶层 router：以自己为根，根 handler 是绝对兜底。
    // 根 handler 与端点 handler 都必须使用与该 router 相同的 B 分配器。
    let root: Arc<dyn TrEndpointHandlerBumpExt<C, (), (), B>, B> =
        Arc::new_in(FallbackHandler, bump.clone());
    let router = RadixRouter::<C, (), (), B>::new(root);
    let router = router.use_middleware(TypeCheckMiddleware);

    let session = Shared::new(SessionServiceImpl::new_(ctx.clone()), CoreAlloc);
    let router = __rpc_impl_of_SessionServiceImpl_via_SessionSvc::install_into(router, session)?;

    let controller = Shared::new(RoomController::new_(ctx.clone()), CoreAlloc);
    let router = __rpc_controller_RoomController::install_into(router, controller)?;

    let router = router
        .bind_endpoint(Endpoint::new(
            K_ROOM_HEAD_PATTERN,
            MethodSet::HEAD,
            Arc::new_in(RoomHeadHandler::new_(ctx.hub().clone()), bump.clone()),
        ))?;

    Ok(router)
}

let router = build_router_::<ServingCfg, _>(ctx, bump)?;
let servlet = MptpServlet::<ServingCfg, _>::new(router);
```

要点：

- **根 handler 必须有**：顶层 router 的根 handler 是绝对兜底（demo 用返回 404 的
  `FallbackHandler`）。
- **安装函数消费并返回 router**：每个形态生成 `install_into`，失败返回
  `mptp_serving::x_deps::matchit_route::InsertError`；宏端点与手写端点挂在同一个
  router 上。
- **装配顺序**：先设置中间件，再绑定端点；router 的装配期配置在构建时确定。
- **每连接一个 router**：用连接上下文构造 service 实例；跨连接只共享业务状态
  （demo 的 `Hub`），不共享 router。
- 协议端 crate 不依赖服务端框架；服务端 crate 自己依赖 `mptp_serving` / `mptp_smux` /
  `rpc_svc_macro`。

## Router 契约

> 下面描述 router 的现行契约。`mptp_im_demo` 当前使用单层 router（根 handler + 端点
> 规则 + 中间件/端点元数据）；子 router 是已实现的路由器能力，不是本规格的验收项。

1. **分层 router**：每个 router 以自己为根维护「根 handler + handler 规则 + 子 router
   规则」。父 router 只知道子 router 的挂载前缀，不知道子 router 内部规则；子 router
   也不知道父层的绝对前缀。
2. **规则入口**：
   - `bind(pattern, methods, handler)` / `bind_endpoint(Endpoint)`：路由模式（pattern）+
     方法集合；
   - `bind_router(prefix, child)`：静态前缀 + 子 router；
   - 方法糖 `.head/.view/.post/.drop/.push/.pull/.call` 与
     `.on(pattern, MethodSet, handler)`；
   - 同一 pattern 可挂多个不同方法集合的端点；同一 pattern 同方法不做冲突检测
     （先插入者先命中）。
3. **匹配顺序**：本层 handler 规则 → 子 router（按前缀递归）→ 本层根 handler。
   子 router 未命中时返回 `Root`，由顶层 router 的根 handler 兜底；子 router 自己的
   根 handler 不参与这条路径。路径命中但方法不允许时返回 `MethodNotAllowed`，其
   `Allow` 是同一路径上所有端点方法集合的并集。
4. **路径参数**：模式参数（如 `{name}`，以及匹配库支持的其他模式）匹配后，底层仍通过
   `ctx.route().get(name)` / `get_typed::<T>(name)` 提供；controller 宏应把 pattern 捕获
   的值按强类型绑定到 handler 参数（具体名称对应、参数来源组合与解析失败状态码待确认）。
   手写 handler 可以直接读取 `ctx.route()` 并自行决定状态码；当前没有类型化路径参数
   derive，也没有框架级「参数解析失败统一回 400」的行为。
5. **契约**：匹配契约 `TrRouteMatcher<C, S, R, A>` 与可直接交给 `MptpServlet` 的服务
   契约 `TrServeHandler<C>` 分离；`RadixRouter` 同时实现两者。没有 `TrRouter` 注册契约、
   没有撤销 / 运行期增删、没有 `remove_route`。
6. **中间件与元数据**：
   - `RadixRouter::use_middleware(mw)` 按装配顺序执行；`TrMiddleware` 拿到
     `&Endpoint`、`&mut MptpContext` 与 `next`，可以在 handler 前短路（返回
     `Option<Status>`）；
   - `Endpoint::with_metadata::<T>` 挂任意 `'static` 标记；
     `endpoint.metadata().get::<T>()` 读取；端点元数据也承载宏或装配者声明的切面关联 /
     策略标识，供中间件消费；
   - demo 的 `TypeCheckMiddleware` 读取 `RpcDataTypeInfo`，在 handler 前拒绝缺失 /
     不匹配的类型头（400 / 406）。Call 的端点挂的是 `RpcServiceInfo`，类型校验由
     dispatcher 自己完成。
7. **状态**：`RadixRouter<C, S, R, A>` 可带连接级状态 `S` 与请求级状态 `R`；本规格只
   要求默认状态（`S = R = ()`）加「每连接 service 实例持有上下文」的用法。

---

## 能力边界

以下是当前**明确不支持**或**采用其他做法**的地方，修复 `rpc_svc_macro` 时不应默认
把它们当成都必须实现：

1. **Call 单端点**：一个 service 只有一条 `CALL /<前缀>`；方法级策略在解码请求前不可见。
   方法级策略只能通过 service 级策略、dispatcher hook 或拆分 service 解决；当前没有
   方法级中间件 hook。
2. **解码 / 校验顺序**：dispatcher 先解码整个请求枚举，再按方法级 `RpcDataTypeInfo`
   校验请求头；未知变体在解码阶段即返回 400。业务 handler 仍在校验之后。
3. **trait / `impl_of` 约束**：trait 方法必须 `&self`、无泛型、无默认实现；参数借用
   仅白名单；`impl_of` 不支持泛型 impl / impl 级 where；不能覆盖 `__Req_*` / `__Call`。
4. **controller**：端点支持 0/1 个 body 参数；客户端代理仅 1 个 body 参数，`Pull` 不
   生成代理；端点不挂 `RpcDataTypeInfo`（因此不参与类型头中间件）；代理生成在服务端
   模块，跨 crate 不可用（客户端用 `call_endpoint_async` + 协议路径常量）。路由模式的
   强类型参数绑定是目标需求（见 controller 章节），参数对应与失败语义待确认。
5. **流**：宏 Pull 不写响应类型头，类型化 Pull 手写；Push 没有宏流式支持；当前需要
   读路径参数 / 自定义头的 `Head` 仍需手写。目标框架的默认 `Head`/自省是 2026-12-19
   新需求，尚未实现/验证，具体形态待确认。
6. **客户端代理**：只有 Call 的 `ClientProxy` 与 controller 的 `{Self}Rpc`；没有
   Pull / Push 客户端代理。
7. **路由**：没有运行期增删、没有 `TrRouter` / 撤销；同 pattern 同方法无冲突检测（先到
   先得）。路由模式参数的强类型绑定是 controller 宏的目标需求（2026-12-19 澄清）；
   「没有类型化路径参数 derive / 没有框架级 400」仅是当前实现的边界，不再是目标边界，
   具体失败语义待确认。
8. **多前缀**：同一 trait 多前缀（`apis = [...]`）未实现；一个 marker 对应一个 service
   前缀。
9. **代码生成前置**：协议 crate 需要 `associated_type_defaults` 与
   `impl_trait_in_assoc_type`；`rpc_core_v1` 打开 `type-id`；直接依赖 `abs_denco`；
   DTO 使用 `Decode` / `Encode` / `TrHasTypeId` 派生。宏生成的 installer 固定使用
   `std::alloc::Global` 分配器；共享所有权优先使用 `mm_ptr::Shared` 替代 `Arc`（当前
   生成代码仍有 `std` 的 `Arc` / `Vec` 用法，宏重写时按此约定核对）。
10. **自由函数**：低优先级候选，未纳入当前规格。
11. **凭据与策略**：`#[rpc]` 宏不实现认证 / 授权 / 重试 / 超时 / cookie 的具体策略；
    服务端用 `TrMiddleware` + `EndpointMetadata`，客户端由后续策略层承担。但宏可能需要
    提供把 controller / API（端点）与切面关联起来的声明能力（2026-12-19 澄清；具体形式
    与表达力待确认）。本规格不纳入未提交的 admin 授权改造（`with_headers` / 组元数据 /
    中间件鉴权）。

## 验证基线

- 参考实现：`mptp_im_demo` 的 HEAD（不含工作区未提交的 admin 授权改造）。它的 14 个
  端到端场景覆盖：Call service trait / `impl_of`、controller（View / Post / Drop）、
  手写 Head / Pull / Push、可取消慢调用、借用参数、错误映射、类型头校验中间件、混挂
  装配。
- 修复 `rpc_svc_macro` 后应能重新通过这条基线；`mptp_smux_v1_demo` 也使用 controller /
  Pull / 自由函数，但不是本规格的验收基线。
- 本规格不再引用 `mptp_cs_smoke`（其代码停留在旧的 `service_of` / `RpcRouter` 形状）。

## 参考文档

- [`dev-notes/2026-11-15-1120-rpc-svc-macro-call.md`](dev-notes/2026-11-15-1120-rpc-svc-macro-call.md)：
  Call service / `impl_of` 落地记录与能力边界。
- [`dev-notes/2026-11-12-1845-mptp-serving-framework.md`](dev-notes/2026-11-12-1845-mptp-serving-framework.md)：
  端点 / 元数据 / 中间件 / router 设计。
- [`dev-notes/2026-12-16-0634-client-server-policy.md`](dev-notes/2026-12-16-0634-client-server-policy.md)：
  客户端策略与服务端中间件扩展点方向。
- [`dev-notes/2026-12-15-1935-auth-challenge-flow.md`](dev-notes/2026-12-15-1935-auth-challenge-flow.md)：
  认证挑战与「认证不进 `#[rpc]` 宏」的方向。
- [`dev-notes/archived/router-20261106-0112.md`](dev-notes/archived/router-20261106-0112.md)：
  分层 router 的早期提案（历史）。
