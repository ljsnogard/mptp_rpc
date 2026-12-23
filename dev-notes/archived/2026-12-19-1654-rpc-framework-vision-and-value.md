# mptp_rpc 设计愿景感知与实战价值评估（非聊天室用例对照）

> 评估日期：2026-12-19（基线：`mptp_rpc` commit `d5726f3`）
>
> 状态：**基于研究文档与现状源码的独立评估草稿**。本文中的示例代码用于检验设计愿景的清晰度与框架能力边界，**不是最终 Rust API 规范，也不构成设计定稿**。
>
> **后续 API 变化（2026-12-19）**：`TrEndpointHandler` 已改为作者 trait，直接返回普通
> `Future`；对象安全的 `TrEndpointHandlerBumpExt` 由 blanket impl 自动完成请求级 bump
> 装箱。本文的 handler 示例已同步到当前形状；其余假设（`meta` 语法、默认 `Head`、
> 插件客户端 typed 入口）仍按步骤 2/3 验证。
>
> 依据：[`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)（v0.4）、[`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)（v0.3）、[`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)（v0.4）、[`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)（v0.2）、[`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)、[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)、[`../README.md`](../README.md) 及核心 crate 源码。
>
> 配套文档：[`2026-12-19-1654-rpc-framework-study-review.md`](2026-12-19-1654-rpc-framework-study-review.md)（步骤 1 产出物再评审报告）。

---

## 1. `mptp_rpc` 设计愿景是否清晰？

**结论：核心愿景非常清晰，且在 Rust 生态中具有鲜明的差异化定位；仅在“切面注解语法 + 请求级身份穿透”与“非 `Call` 跨 crate 契约/流宏边界”两处仍处待定型阶段（这正是步骤 2/3 要解决的问题）。**

从当前文档与代码基线中可以清晰感知到，`mptp_rpc` 既不是“又一个 HTTP/JSON Web 框架”，也不是“IDL 驱动的 gRPC 克隆”，而是一个：

> **建立在多路复用长连接之上、融合 HTTP 式 7 种资源语义 + Code-First `Call` trait + 原生单向 `Pull`/`Push` 后缀流 + ASP.NET Core 式四层关注点分离 + Rust `no_std`/显式分配器/显式取消**的双向 RPC/资源框架。

### 1.1 非聊天室用例：边缘设备舰队管理与实时遥测平台

下面用**工业/IoT 边缘设备管理与遥测控制（Edge Fleet）**场景，分别写出**协议端、服务端、客户端**三方 crate 的 Rust 示意代码，用以验证现有文档所传达的框架形状是否足够具体。未定稿的切面/上下文注入处以注释标明其“目标愿景”属性。

#### (1) 协议端 crate：`fleet_proto`（只写契约，不依赖 `mptp_serving` / `mptp_smux`）

```rust
#![no_std]
#![feature(associated_type_defaults, impl_trait_in_assoc_type)]

extern crate alloc;
use alloc::{string::String, vec::Vec};

use abs_cancel::TrMayCancel;
use denco_macro::{Decode, Encode, TrHasTypeId};
use rpc_core_v1::messaging::RpcResult;
use rpc_core_v1::stream::{AcceptType, BodyCodec, RpcDataTypeInfo};
use rpc_svc_macro::rpc;

/// 非 Call 资源的路径常量（供跨 crate 客户端与服务端共用）
pub const K_DEVICE_CONFIG_PATTERN: &str = "fleet/v1/devices/{device_id}/config";
pub const K_TELEMETRY_PULL_PATTERN: &str = "fleet/v1/devices/{device_id}/telemetry";
pub const K_DIAG_LOG_PUSH_PATTERN: &str = "fleet/v1/devices/{device_id}/diag-logs";

#[derive(Clone, Debug, Decode, Encode, TrHasTypeId)]
pub struct DeviceId(pub u64);

#[derive(Clone, Debug, Decode, Encode, TrHasTypeId)]
pub struct RebootPlan {
    pub delay_secs: u32,
    pub reason: String,
}

#[derive(Clone, Debug, Decode, Encode, TrHasTypeId)]
pub struct RebootTicket {
    pub ticket_id: u64,
    pub scheduled_at_ms: u64,
}

#[derive(Clone, Debug, Decode, Encode, TrHasTypeId)]
pub struct TelemetrySample {
    pub seq: u64,
    pub temp_milli_c: i32,
    pub cpu_permille: u16,
}

#[derive(Clone, Debug, Decode, Encode, TrHasTypeId)]
pub struct DiagLogEntry {
    pub level: u8,
    pub line: String,
}

/// 1) Code-First RPC：trait 仅表达 `CALL /fleet/v1/ops`，方法名进入请求枚举
#[rpc(service = "fleet/v1/ops", api = FleetOpsSvc)]
pub trait FleetOpsService {
    /// 0 参 -> 线上请求体 `()`
    fn list_online(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<DeviceId>>>;

    /// 多参 -> 线上位置结构体 `__Req_schedule_reboot { f0, f1 }`
    fn schedule_reboot(
        &self,
        device_id: DeviceId,
        plan: RebootPlan,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RebootTicket>>;
}

/// 2) 类型化流契约元信息：服务端类型校验中间件与客户端共用
pub fn telemetry_pull_info() -> RpcDataTypeInfo {
    RpcDataTypeInfo::pull::<TelemetrySample>(BodyCodec::MessagePack, AcceptType::MessagePack)
}

pub fn diag_log_push_info() -> RpcDataTypeInfo {
    RpcDataTypeInfo::push::<DiagLogEntry>(BodyCodec::MessagePack)
}
```

#### (2) 服务端 crate：`fleet_server`（Call + Controller + 手写逃生口 + 洋葱中间件装配）

```rust
use alloc::sync::Arc;
use core::alloc::AllocatorClone;
use core::future::Future;

use abs_cancel::TrMayCancel;
use abs_mm::CoreAlloc;
use abs_mptp::spec::Status;
use bumplist_alloc::TrBumpListAlloc;
use mm_ptr::Shared;
use mptp_serving::{
    AuthMiddleware, Endpoint, MethodSet, MptpContext, RadixRouter, RequireAuth, TrEndpointHandler,
};
use mptp_smux::{ServeError, serving::config::TrConfig};
use rpc_core_v1::messaging::RpcResult;
use rpc_svc_macro::rpc;

use fleet_proto::{
    DeviceId, FleetOpsService, FleetOpsSvc, K_DIAG_LOG_PUSH_PATTERN, RebootPlan, RebootTicket,
    diag_log_push_info,
};

/// A. Call 服务实现：每连接一份实例，跨连接业务态通过 `Shared<FleetHub>` 注入
pub struct FleetOpsImpl {
    conn_ctx_: Shared<ConnCtx>,
    hub_: Shared<FleetHub>,
}

#[rpc(impl_of(FleetOpsSvc))]
impl FleetOpsService for FleetOpsImpl {
    fn list_online(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<DeviceId>>> {
        self.hub_.list_online_async()
    }

    fn schedule_reboot(
        &self,
        device_id: DeviceId,
        plan: RebootPlan,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RebootTicket>> {
        self.hub_.schedule_reboot_async(self.conn_ctx_.clone(), device_id, plan)
    }
}

/// B. 非 Call 资源端点：固有 impl 块 + controller 宏 + `matchit_route` 强类型绑定
pub struct DeviceController {
    hub_: Shared<FleetHub>,
}

#[rpc(interface = "fleet/v1/devices")]
impl DeviceController {
    /// View /fleet/v1/devices/{device_id}/config
    /// 目标愿景：通过切面/策略元数据声明权限（宏只声明关联，不实现认证逻辑）
    #[rpc(view = "{device_id}/config", meta(RequireAuth::new(&["fleet:read"])))]
    async fn get_config(&self, device_id: u64) -> Result<DeviceConfig, FleetError> {
        self.hub_.load_config(device_id).await
    }

    /// Post /fleet/v1/devices/{device_id}/config（路径参数 + 1 个 body 参数）
    #[rpc(post = "{device_id}/config", meta(RequireAuth::new(&["fleet:write"])))]
    async fn update_config(
        &self,
        device_id: u64,
        cfg: DeviceConfig,
    ) -> Result<(), FleetError> {
        self.hub_.save_config(device_id, cfg).await
    }

    /// Drop /fleet/v1/devices/{device_id}（无回复体；非管理员/无权限由资源授权返回 403）
    #[rpc(drop = "{device_id}", meta(RequireAuth::new(&["fleet:admin"])))]
    async fn decommission(&self, device_id: u64) -> Result<(), FleetError> {
        self.hub_.decommission(device_id).await
    }
    // 注：不手写 `Head` —— 由框架默认 `Head` 根据调用者角色与端点元数据自省返回可用方法集合
}

/// C. 手写逃生口：处理流式 `Push`（宏不生成流式 Push）与需要完全控制 `MptpContext` 的场景
pub struct DiagLogPushHandler {
    hub_: Shared<FleetHub>,
}

impl<C, S, R, B> TrEndpointHandler<C, S, R, B> for DiagLogPushHandler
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
        let hub = self.hub_.clone();
        async move {
            let Some(Ok(device_id)) = ctx.route().get_typed::<u64>("device_id") else {
                ctx.response(Status::BadRequest).no_body_async().await?;
                return Ok(());
            };
            // 读取请求级认证身份（R-CTX-01 目标），从请求 suffix 流逐项消费并带背压/取消
            let cancel = ctx.cancel().child_token();
            let mut req_suffix = ctx.req_suffix_async().await?;
            hub.ingest_diag_stream(device_id, &mut req_suffix, cancel).await?;
            ctx.response(Status::Ok).no_body_async().await?;
            Ok(())
        }
    }
}

/// D. 装配期构建每连接只读 router：先挂中间件，再混挂 Call / Controller / 手写端点
pub fn build_fleet_router<C, B>(
    bump: B,
    conn_ctx: Shared<ConnCtx>,
    hub: Shared<FleetHub>,
    verifier: FleetAuthVerifier,
) -> Result<RadixRouter<C, (), RequestAuthState, B>, InsertError>
where
    C: TrConfig<B> + 'static,
    B: 'static + TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    let router = RadixRouter::new(Arc::new_in(FallbackHandler, bump.clone()))
        .use_middleware(AuthMiddleware::new(verifier))
        .use_middleware(TypeCheckMiddleware);

    let ops = Shared::new(FleetOpsImpl { conn_ctx_: conn_ctx, hub_: hub.clone() }, CoreAlloc);
    let router = __rpc_impl_of_FleetOpsImpl_via_FleetOpsSvc::install_into(router, ops)?;

    let ctrl = Shared::new(DeviceController { hub_: hub.clone() }, CoreAlloc);
    let router = __rpc_controller_DeviceController::install_into(router, ctrl)?;

    // 手写流式 Push 端点 + 类型头元数据 + 认证元数据，与宏端点混挂同一 router
    let push_ep = Endpoint::new(
        K_DIAG_LOG_PUSH_PATTERN,
        MethodSet::PUSH,
        Arc::new_in(DiagLogPushHandler { hub_: hub.clone() }, bump.clone()),
    )
    .with_metadata(RequireAuth::new(&["device:report"]))
    .with_metadata(diag_log_push_info());

    router.bind_endpoint(push_ep)
}
```

#### (3) 客户端 crate：`fleet_client`（基于 `PluggableMptpClient` 插件载体）

```rust
use abs_cancel::TrMayCancel;
use mptp_msging::TrMptpClientBumpExt;
use rpc_core_v1::client::{open_pull_async, open_push_async};
use fleet_proto::{
    DeviceId, FleetOpsSvc, RebootPlan, TelemetrySample, diag_log_push_info, telemetry_pull_info,
};

async fn operate_fleet(
    client: &PluggableMptpClient<AppCfg, AppPlugins>, // 组合 Cookie / 凭据 / 401 重试插件
    cancel: RequestCancel<'_>,
) -> RpcResult<()> {
    // 1. Call RPC：零大小 marker 挂载，调用点只见业务参数，401 可重放自动重试由插件层承接
    let _ticket = client
        .call::<FleetOpsSvc>()
        .schedule_reboot(
            DeviceId(42),
            RebootPlan { delay_secs: 30, reason: "firmware".into() },
        )
        .may_cancel_with(cancel.child_token())
        .await?;

    // 2. 默认 Head 自省：无体回复，探测当前身份对该设备可执行哪些方法
    let _head_resp = client
        .head("fleet/v1/devices/42")
        .send_async()
        .may_cancel_with(cancel.child_token())
        .await?;

    // 3. 同步交流 Pull：类型化遥测流，独立取消令牌，可同时并发拉取多台设备
    let mut telemetry = open_pull_async::<_, TelemetrySample>(
        client,
        "fleet/v1/devices/42/telemetry",
        telemetry_pull_info(),
    )
    .may_cancel_with(cancel.child_token())
    .await?;

    while let Some(just) = telemetry.next_async().may_cancel_with(cancel.child_token()).await? {
        let _sample: TelemetrySample = just.take();
    }

    // 4. 同步交流 Push：类型化推流，Slot 一次性守卫逐项发送并传导背压
    let mut _push = open_push_async(client, "fleet/v1/devices/42/diag-logs", diag_log_push_info())
        .may_cancel_with(cancel.child_token())
        .await?;
    // push.next_slot_async() -> slot.set_async(entry) ...
    Ok(())
}
```

### 1.2 为什么这么写：感知到的 `mptp_rpc` 框架形状映射

| 代码写法 | 对应的 `mptp_rpc` 框架形状（来自文档与源码） |
| --- | --- |
| 强制拆分为 `fleet_proto` / `fleet_server` / `fleet_client` 三个 crate | [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 三方 crate 物理隔离：协议端不直接依赖 `mptp_serving`/`mptp_smux`，通过 `abs_denco` + `TrHasTypeId` 固化线上类型指纹 |
| 命令式操作放 `#[rpc(service, api)]` trait，资源 CRUD 放 `#[rpc(interface)]` 固有 impl | **双轨端点模型**：`trait` 严格只表达单端点 `CALL /<prefix>`（方法名进请求枚举、零大小 marker）；非 `Call` 方法走 controller 路由模式 + 强类型参数绑定 |
| 宏里只写 `meta(RequireAuth::...)`，认证与类型校验在 `build_fleet_router` 用 `.use_middleware(...)` 挂载 | **ASP.NET Core 四层关注点分离**：宏只做形状转换与切面元数据关联，绝不内置认证/重试/限流逻辑；策略全部由 `TrMiddleware` + `EndpointMetadata` 在 handler 前短路执行 |
| `DiagLogPushHandler` 手写 `TrEndpointHandler`，由 `TrEndpointHandlerBumpExt` 自动装箱后混挂 | **一等公民逃生口 + 请求级 bump 分配模型**：宏不强求包揽所有复杂流（如流式 `Push`），手写 handler 与宏端点平权挂入同一 `RadixRouter`，且全链路遵守 `no_std`/显式分配器与 `!Send` future 约定 |
| 省略手写 `Head`，客户端发 `client.head(...)` | **默认 `Head` 与调用者感知自省**愿景（`R-API-05` / `C-ROUTE-03`）：框架按端点集合、元数据与调用者身份自动回复可用方法，不触发业务副作用 |
| `build_fleet_router` 每连接构建一份，实例用 `mm_ptr::Shared` 而非 `Arc` | **装配期只读路由器 + 显式共享所有权**：每连接构建只读 `RadixRouter` 与每连接 service 实例，跨连接只共享业务态（`FleetHub`），共享指针优先 `mm_ptr::Shared` |
| 所有异步调用链式 `.may_cancel_with(...)`，客户端基于 `PluggableMptpClient` | **显式取消契约（`TrMayCancel`）+ 插件化客户端**：协议层 `MptpClient` 保持纯净，Cookie/凭据/401 有限重试全部收敛到 `PluggableMptpClient` 插件槽位 |

---

## 2. `mptp_rpc` 的实战价值是否足够？

**结论：在“长连接多路复用 + 二进制高效传输 + 实时流与 RPC 混合 + 资源/内存/取消强可控”的垂直领域，`mptp_rpc` 的实战价值非常高且具有稀缺性；但如果拿它去做“公网浏览器直连的通用 Web CRUD 平台”或“超大规模多实例分布式消息/网关平台”，它会在多个维度上天然受限。**

### 2.1 能够很好满足的实战需求

1. **实时交互与控制面混合的长连接应用**（IoT/边缘计算网关、联机游戏/3D 仿真同步如 `mptp_smux_v1_demo`、本地 IDE/Agent 引擎与客户端通信、实时音视频/聊天信令与数据面）。
   - **代码表现**：同一条 `smux`（及未来 QUIC）物理连接上，既能跑 `client.call::<OpsSvc>().reboot(...)` 这种强类型 RPC，又能同时打开多条互不阻塞的 `Pull`/`Push` 后缀流，每条流独立取消、独立背压，且由 `Data_Type_Id` 在建立流之前就拦截掉协议版本不匹配。
   - **依据**：[`../README.md`](../README.md) §1–§3（“流即会话、并发隔离、后缀流”）、[`../crates/rpc_core_v1/src/stream/mod.rs`](../crates/rpc_core_v1/src/stream/mod.rs)（`TypedJustFlux`/`TypedSlotFlux`、`RpcDataTypeInfo`）。
2. **对延迟抖动、内存碎片、`no_std` 或单线程异步运行时（如 `compio`）有硬约束的服务端/嵌入式节点**。
   - **代码表现**：请求路径上的 `location`、`RouteParams`、请求状态 `R` 和洋葱中间件 `MiddlewareFuture` 全部落在同一个请求级 `BumpListAlloc<BigPage<SegregatedFit>>` 上，请求结束整块回收；`TrEndpointHandler` 与 `TrMiddleware` 不强绑 `Send`，可平滑对接 `compio` 线程本地运行时。
   - **依据**：[`../crates/mptp_serving/src/lib.rs`](../crates/mptp_serving/src/lib.rs)、[`../crates/mptp_serving/src/serve_handler_.rs`](../crates/mptp_serving/src/serve_handler_.rs)、[`../crates/mptp_serving/src/middleware_.rs`](../crates/mptp_serving/src/middleware_.rs)。
3. **非浏览器厚客户端（Rust/移动端/边缘节点）的自治会话管理**。
   - **代码表现**：业务调用方只写 `client.call::<Svc>().op().await?`，底层的结构化 `Cookie`/`AuthToken` 自动携带、401 `AuthChallenge` 触发 singleflight 刷新凭据并对可重放请求有限重试一次、非幂等/流请求绝不误重试，全由 `PluggableMptpClient` 透明处理。
   - **依据**：[`../crates/mptp_client/src/lib.rs`](../crates/mptp_client/src/lib.rs)、issue #1–#4、#11/#12、`R-CLIENT-03`。

### 2.2 框架难以兼顾的需求（代码卡点与依据）

#### 难以兼顾 1：同一 Service 内“按方法差异化策略”与“运行期动态路由热插拔”的开放 API 网关

```rust
// ❌ 难以优雅表达：同一个 Call Service 内，三个方法需要完全不同的中间件/授权/限流策略
#[rpc(service = "billing/v1", api = BillingSvc)]
pub trait BillingService {
    fn quote(&self, sku: u64) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Price>>;      // 匿名可读
    fn charge(&self, req: ChargeReq) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<()>>;  // 需登录 + 幂等键中间件
    fn refund(&self, id: u64) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<()>>;         // 需 admin 角色 + 审计中间件
}

// ❌ 难以表达：多租户网关在运行期动态挂入/摘除某个租户路由
// router.remove_route("/tenants/acme/{*rest}"); // 不存在
```

- **依据**：[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 明确规定 `Call` 是单端点 `CALL /<完整前缀>`（`B-BOUND-01`），中间件在解码请求枚举之前看不到方法名，无法在标准 `Pipeline` 里做方法级短路授权或方法级限流（只能拆分为多个 service，或放弃中间件退回手写 dispatcher hook）；同时 `RadixRouter` 装配期只读、无 `TrRouter` 注册契约与 `remove_route`（`B-BOUND-07`），不适合需要动态增删路由的网关或插件热加载系统。

#### 难以兼顾 2：公网浏览器直连、复杂查询语言与标准 Web 生态零成本对接

```rust
// ❌ 难以自然表达：经典 REST/Web 复杂多维查询、多文件表单、HTTP Range 断点续传与 CORS
// 浏览器请求：
// GET /api/orders?status=paid&status=shipped&min_price=100&sort=-created_at&page=2
// Range: bytes=1048576-2097151
// Origin: [https://app.example.com](https://app.example.com)
#[rpc(interface = "api/orders")]
impl OrderController {
    // 1. MPTP location 不解析 query string，无法写 #[from_query] filter: OrderFilter
    //    若按 T1.5 Q-02 全部塞进自定义请求头，复杂嵌套过滤条件的可用性与可观测性会迅速恶化；
    // 2. controller unary 仅支持 0/1 个 body 参数（B-BOUND-04），multipart/form-data 多字段+多文件无内建绑定；
    // 3. 浏览器无法原生说 MPTP over smux 二进制协议，必须额外维护 HTTP/WS 协议转换网关。
    #[rpc(view = "")]
    async fn search(&self /* 复杂 query / 多头 / Range 均缺乏一等绑定 */) -> Result<Page<Order>, Err>;
}
```

- **依据**：issue #5/#6 与 [`../crates/mptp_serving/src/router_.rs`](../crates/mptp_serving/src/router_.rs) 明确 `location` 是纯路径、不解析 RFC 3986 query/authority；T1.5 Q-02 也因此把历史分页参数退回到请求头；[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)（`B-BOUND-04`）限制 controller 最多 1 个 body 参数；模式报告 [`2026-12-19-1215-rpc-framework-pattern-model.md`](2026-12-19-1215-rpc-framework-pattern-model.md) §7 明确排除 CORS/Antiforgery/HSTS 等浏览器合规中间件。

#### 难以兼顾 3：多实例水平扩展、强一致跨节点会话撤销与分区消费组

```rust
// ❌ 超出框架核心边界：多节点集群下，节点 A 撤销会话，要求节点 B 的活跃 Pull 流毫秒级强制断开；
//    同时希望多个消费节点组成 Consumer Group 分摊消费并自动 Rebalance
async fn revoke_globally_and_rebalance(_session_id: SessionId) {
    // 节点 A 调用本地清理只能断掉节点 A 上的连接/流；
    // 跨节点即时撤销需要外部共享一致性状态 + 跨节点控制通道（不能只靠最终一致 MQ）；
    // 分区/复制/Consumer Group Rebalance 则属于 Kafka/Iggy 级分布式消息平台职责。
}
```

- **依据**：[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 是“每连接构建一个 router + 每连接一份 service 实例”的单进程模型；总纲 [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md) §1.4.2 与附录 [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md) 已明确将跨实例协调、持久化日志、分区/复制/Consumer Group 排除在 `mptp_rpc` 框架核心之外。框架只提供单节点内的流取消与状态注入原语，多实例分布式一致性需由应用层或外部基础设施补齐。

#### 难以兼顾 4：追求“低门槛、稳定版 Rust、极速迭代”的常规业务团队 CRUD 开发

```rust
// ⚠️ 一旦越过宏的覆盖面（如流式 Push、自定义 Head、泛型服务、非白名单借用），
//    业务开发者必须直面如下高频样板与 Nightly 约束：
#![feature(associated_type_defaults, impl_trait_in_assoc_type, allocator_ext)]

impl<C, S, R, B> TrEndpointHandler<C, S, R, B> for CustomHandler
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
            // 仍需处理泛型分配器、TrMayCancel 取消令牌、ServingSession 状态机顺序
            Ok(())
        }
    }
}
```

- **依据**：[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)（`B-BOUND-03`/`05`/`09`）与 [`../crates/mptp_serving/src/lib.rs`](../crates/mptp_serving/src/lib.rs)、[`../crates/rpc_core_v1/src/lib.rs`](../crates/rpc_core_v1/src/lib.rs) 表明整个栈深度依赖 Rust Nightly（`allocator_ext`、`impl_trait_in_assoc_type`、`associated_type_defaults`、`unboxed_closures`）以及自研基础库体系（`abs_mm`、`bumplist_alloc`、`mm_ptr`、`abs_cancel`、`denco`）。这对追求极致可控性的系统级团队是巨大优势，但对以快速交付业务 CRUD 为主、要求 Stable Rust 与现成生态（serde/tower/sqlx/axum 中间件）的团队而言，接入与排错门槛会明显偏高。
