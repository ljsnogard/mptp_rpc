# rpc_svc_macro

`#[rpc]` 属性宏：把一段服务端业务代码展开成 MPTP RPC 的**端点处理器**、`RadixRouter`
**登记函数**与（controller 形态的）**客户端代理**。它只做「形状转换」，运行期由
[`mptp_serving`](../mptp_serving) 承担。

## 快速开始

```rust
use rpc_svc_macro::rpc;

/// 一个 controller：状态放在 struct 里，每个方法是一个端点。
pub struct Greeter {
    prefix: String,
}

#[rpc(controller = "greet")]
impl Greeter {
    /// `Call /greet/hello`
    #[rpc(call = "hello")]
    async fn hello(&self, req: HelloRequest) -> Result<HelloReply, GreetError> {
        Ok(HelloReply {
            text: format!("{}{}", self.prefix, req.name),
        })
    }
}

// 装配：controller 实现 `mptp_serving::TrController`，由公开契约安装；
// 也可使用隐藏模块 `__rpc_controller_<Self>::install_into`。
use mptp_serving::TrController;
let router = mptp_serving::RadixRouter::<ServingCfg>::new(root);
let router = Greeter::install_into(
    router,
    mptp_serving::x_deps::mm_ptr::Shared::new(Greeter {
        prefix: "hi ".to_string(),
    }, rpc_core_v1::x_deps::abs_mm::CoreAlloc),
)?;
let servlet = mptp_smux::serving::MptpServlet::<ServingCfg, _>::new(router);
```

`root` 是 `RadixRouter` 的兜底端点（未命中时由它响应）。上面的 `HelloRequest` /
`HelloReply` 需要 denco 的 `Encode` / `Decode`（并实现 `TrDataTypeId` 以写
类型头），`GreetError` 需要实现 `rpc_core_v1::serving::TrReplyError`。

## 组织服务端代码的六种方式

### 1. controller：有状态、多端点、带客户端代理

`#[rpc(controller = "基础路径")] impl Service { ... }`。`controller` 划定该 impl 负责的
路由前缀；每个带 `#[rpc(方法 = "路径")]` 的方法是一个端点，相对路径拼在 `controller`
基础路径之后，`"."` 表示基础路径本身；`Shared<Self, A>` 被所有端点共享。

```rust
#[rpc(controller = "scene")]
impl SceneService {
    #[rpc(view = ".")]
    async fn describe(&self) -> Result<SceneInfo, SceneError> { ... }

    #[rpc(call = "join")]
    async fn join(&self, req: JoinRequest) -> Result<PlanetDescriptor, SceneError> { ... }
}
```

controller 参数按来源声明：

```rust
#[rpc(controller = "im/v1/rooms", middleware = TypeCheckMiddleware_)]
impl RoomsController {
    // room_id 与 {room_id} 同名 → 自动 path；header 显式标注；parts 走提取器。
    #[rpc(view = "{room_id}")]
    async fn get_room(
        &self,
        room_id: u64,
        #[rpc(param = "X-Trace-Id", from = "header")] trace_id: String,
        #[rpc(from = "parts")] caller: AuthIdentity,
    ) -> Result<RoomInfo, RoomError> {
        let _ = (trace_id, caller);
        ...
    }

    // "." 表示 controller 基础路径本身；POST /im/v1/rooms 调用 create_room。
    #[rpc(post = ".")]
    async fn create_room(
        &self,
        #[rpc(from = "body")] name: String,
    ) -> Result<RoomInfo, RoomError> { ... }
}
```

支持 `from = "path|header|body|parts"` 与 `param = "..."`。`Head` / `Pull` 不接受 body；
unary 最多一个 body；未知占位、重复 body、多个无法推断的未标注参数都在编译期拒绝。
`Push` 宏入口也被拒绝，请用手写 `TrEndpointHandler`。

controller 的公共契约：

- `mptp_serving::TrController<C, B>`：`CONTROLLER` / `PATTERNS` / `install_into` /
  `install_with_middleware`；
- `mptp_serving::ControllerBase`：每请求的请求事实与待写响应头基础视图；业务方法优先用
  强类型参数，手写 handler 可用它；
- `{Self}Contract`：宏生成的公共常量（`CONTROLLER`、`PATTERNS`、每端点 `*_PATTERN` /
  `*_INFO`，无路径占位时还有 `*_LOCATION`）。

`middleware = Type` 要求 `Type: TrMiddleware<C, B>`；installer 按声明顺序把中间件追加到
router 的共享管线，不执行具体策略语义。

### 2. 自由函数：无状态、单端点、无客户端代理

```rust
/// `Call /scene/ping` —— 没有 `self`，路径取完整值。
#[rpc(call = "scene/ping")]
async fn ping(req: JoinRequest) -> Result<PlanetDescriptor, SceneError> { ... }

// 装配：自由函数生成 `__rpc_handler_<fn>::install_into(router)`。
let router = __rpc_handler_ping::install_into(router)?;
```

### 3. 尾参取消令牌：两种写法都能叠加

unary 端点可以把请求级取消令牌作为**最后一个参数**显式接住：

```rust
#[rpc(call = "join")]
async fn join<K>(&self, req: JoinRequest, cancel: K) -> Result<PlanetDescriptor, SceneError>
where
    K: abs_cancel::TrCancellationToken,
{
    let _ = cancel.child_token(); // 也可以交给 may_cancel_with
    ...
}
```

`K` 必须是唯一的泛型类型参数、`cancel` 必须是最后一个参数；不写时宏自动注入。

### 4. Pull 流端点：后缀流

`Pull` 是普通 `fn`，返回 `impl TrAsyncIterator<Item = T, Err = E>`；path/header/parts
参数由宏提取后，逐项把 item 写进回复后缀流。

```rust
#[rpc(pull = "items/{count}")]
fn items(&self, count: u64) -> impl TrAsyncIterator<Item = u64> {
    0..count
}
```

### 5. 手写 `TrEndpointHandler`：完全控制（逃生口）

需要读请求后缀、手改头表、`take_parts` 自己收尾等能力时，直接在 `mptp_serving` 层
`impl TrEndpointHandler`，用 `router.bind_endpoint(...)` 登记；可与宏生成的端点混挂。

```rust
// 示意，省略导入与部分类型约束。
struct Raw;
impl<C, B> TrEndpointHandler<C, B> for Raw
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, C, B>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move { ... }
    }
}
```

作者只需返回普通 `Future`；对象安全装箱由框架内部的对象安全扩展自动完成，应用代码
不需要引用或实现装箱扩展（定稿于 #22）。`rpc_svc_macro` 已纳入 workspace，展开代码与
`crates/rpc_svc_macro/tests/phase1_macro.rs` 的中间件示例已同步到该形状。

### 6. Call service trait：code-first 定义 RPC 业务形状

Call 是 RPC 语义：一个 service 只占一条 `CALL /<prefix>` 路径，方法名放在请求枚举的
变体里。协议 crate 用 trait 声明业务形状，服务端 crate 用 `impl_of` 声明实现：

```rust
// 协议 crate：Cargo.toml 打开 rpc_core_v1 的 `type-id` feature，
// lib.rs 打开 `#![feature(associated_type_defaults)]`。
use abs_cancel::TrMayCancel;
use rpc_core_v1::messaging::RpcResult;
use rpc_svc_macro::rpc;

#[rpc(service = "im/v1/room", api = RoomSvc)]
pub trait RoomService {
    fn list_my_rooms(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<RoomSummary>>>;

    fn send_message(
        &self,
        room_id: u64,
        text: &str,
        client_msg_id: u64,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Message>>;
}

// 服务端 crate：业务 impl 原样保留。
#[rpc(impl_of(RoomSvc))]
impl RoomService for RoomServiceImpl {
    fn list_my_rooms(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Vec<RoomSummary>>> { ... }

    fn send_message(
        &self,
        room_id: u64,
        text: &str,
        client_msg_id: u64,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Message>> { ... }
}

// 装配：impl_of 生成 `__rpc_impl_of_<Impl>_via_<Marker>::install_into`。
let router = __rpc_impl_of_RoomServiceImpl_via_RoomSvc::install_into(router, room)?;

// 客户端：调用点不出现 path / operation / 变体 / 编码。
let room = client.call::<RoomSvc>();
let message = room.send_message(42, "hi", 1).may_cancel_with(token).await?;
```

trait 宏生成 marker、请求枚举（0 参 unit / 1 参 newtype / ≥2 参 `__Req_*` 位置字段
结构体）、每方法 `RpcDataTypeInfo` 与 `RpcServiceInfo` 方法表、`ClientProxy` 的 trait
impl。`impl_of` 生成一个 `CALL /<prefix>` endpoint、方法表与 dispatcher（解请求枚举 →
方法级类型头校验 → 调业务 impl）。

约束：方法是 `&self`、无泛型、无默认实现；参数须能转成 owned 载荷（owned 类型，或
`&str` / `&[u8]` / `&String` / `&Vec<u8>` / `&Copy` 标量）；`impl_of(...)` 只接受已在
作用域内的简单 marker 标识符。

## 如何选择

| 需求 | 选哪种 |
| --- | --- |
| 有状态、多端点、想要类型化客户端代理 | controller（方式 1） |
| 无状态、单端点、不关心客户端代理 | 自由函数（方式 2） |
| 需要请求级取消 | 在方式 1 / 2 上加尾参令牌（方式 3） |
| 回复是持续流（订阅、推送） | Pull 端点（方式 4） |
| 读请求后缀、手改头表、手控收尾 | 手写 `TrEndpointHandler`（方式 5） |
| RPC 业务方法（一个 service 一条路径 + 方法表） | Call service trait + `impl_of`（方式 6） |

**闭包不做**：`MptpContext` 是借用的，而 handler future 会借用它；`TrEndpointHandler` 的
`handle<'a, 'f>` 又要求两个独立生命周期，`Fn` 闭包无法表达「返回借用参数的 future」
（高阶 return type 不可写）。请用自由函数覆盖「无捕获」、controller 覆盖「有状态」。

## 生成内容

对 controller（隐藏模块 `__rpc_controller_<Self>`）与自由函数（隐藏模块
`__rpc_handler_<fn>`）分别生成：

- 每个 unary 端点：
  - `gen_may_cancel_future` step 函数（`{Self}_{Method}Async` / `{Method}Async`）；
  - 一个 `TrEndpointHandler`（controller 持有 `Shared<Self, A>`，自由函数是无状态单元结构体）；
  - 一个端点 `RpcDataTypeInfo`（controller unary 为 `Optional` 策略；Pull 为 strict）；
- 每个 `Pull` 端点：一个流处理器（解码路径参数 → 调方法取迭代器 → 逐项写后缀流）；
- `install_into`：把处理器登记进 `RadixRouter`，并应用 controller 声明的中间件；
- controller 另生成 `{Self}Contract` 与 `TrController` 实现；
- controller 另生成客户端代理 `{Self}Rpc<'a, C>` 与构造器 `rpc(&client)`；代理支持
  path / header / body 参数，`Drop` / `Head` 的回复无体，代理走无体客户端入口；
- Call service trait 生成 marker / `PREFIX` / 隐藏关联类型 `__Req_*`、`__Call` / 请求枚举 /
  方法级 `RpcDataTypeInfo` / `RpcServiceInfo` / `ClientProxy` 的 trait impl；
- `impl_of` 生成一个方法表、一个 `CALL /<prefix>` dispatcher 与 `install_into`。

客户端代理参数不包含服务端 `parts` 提取器：

```rust
let proxy = __rpc_controller_Greeter::rpc(&client);
let reply: HelloReply = proxy.hello(req).may_cancel_with(token).await?;
```

## 使用约束

- controller 必须是**固有 impl 块**，暂不支持泛型 impl / impl 级 where 子句；
- 端点方法用 `#[rpc(方法 = "路径")]` 声明访问方法与路径，支持
  call / view / head / post / drop / pull；`push` 被明确拒绝（需要流式读请求 suffix，
  请手写 `TrEndpointHandler`）；
- unary 端点：`async fn`，返回 `Result<T, E>`（`E: TrReplyError`）；业务参数按
  path / header / body / parts 声明，最多一个 body；
- `Pull` 端点：普通 `fn`，返回 `impl TrAsyncIterator<Item = T, Err = E>`；支持 path /
  header / parts，不接受 body；
- controller 可写 `#[rpc(controller = "...", middleware = Type)]`；`Type` 需实现
  `TrMiddleware<C, B>`，且中间件走 router 共享管线；
- 尾参令牌：唯一泛型类型参数 + 最后一个参数 + `TrCancellationToken` 约束；
- 自由函数：路径取完整值（无 `interface` 前缀）、不生成客户端代理、端点声明写在
  `#[rpc(方法 = "完整路径")]` 上；
- 业务类型需要 denco 的 `Encode` / `Decode`；body 类型解码按 denco
  `TrDecode<Alloc = Global>` 处理（RPC 层不再定义 body codec trait）；
- 生成代码会调用 `gen_mcf2`，controller / Pull 形态的协议 crate 需要
  `#![feature(impl_trait_in_assoc_type)]`；
- Call service trait 形态另需 `#![feature(associated_type_defaults)]`（隐藏关联类型带
  默认值）与 `rpc_core_v1` 的 `type-id` feature（方法级 `Data_Type_Id` 来自 denco 指纹）。

## 依赖

生成的隐藏模块会引用 `mptp_serving`、`rpc_core_v1`（含 `x_deps`）、`gen_mcf2` 与
`abs_cancel`；业务类型的 denco 派生还需要 `abs_denco`。协议 crate 的 `Cargo.toml` 里
把这些依赖列全即可（`rpc_core_v1::x_deps` 也转出了其中大部分）。

Call service 形态的生成代码还引用 `::rpc_core_v1::x_deps::denco_derive` 的派生宏，
因此协议 crate 需要直接依赖 `abs_denco`（派生展开会硬编码 `abs_denco::...`）。
