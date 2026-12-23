# MPTP — Multiplexed RPC / Resource Protocol

> **MPTP = Multiplexed P2P Transportation Protocol**  
> 一个建立在“支持多 stream / stream multiplexing 的底层连接”之上的 RPC / resource protocol。

MPTP 不试图重新实现 TCP、QUIC 或连接复用，而是假定底层已经提供：

- 一个可靠的 connection；
- connection 上可以创建多个独立 stream；
- 多个 stream 可以并发运行；
- stream 的生命周期相互独立。

在这个前提下，MPTP 定义“如何在一条条独立 stream 上表达资源访问、RPC 调用、以及双向实时数据推送/拉取”。

---

## 1. 定位与目标

MPTP 的目标是成为 **二进制优先的、面向资源与 RPC 的、支持多流并发通信** 的协议。

它同时具备三种能力：

1. **Resource Protocol**：像 HTTP 一样对资源进行增删查改；
2. **RPC Protocol**：通过 `Call` 调用远端功能；
3. **Realtime Streaming Protocol**：通过流复用 + 会话对应，让客户端和服务端都能实时双向推送/拉取数据。

它不是 HTTP 的替代品，而是更适合“长连接 + 多路复用 + 双向流”场景的协议设计。

---

## 2. 设计原则

- **不重新发明传输层**：底层只要求“可靠的、有序的、可并发的多 stream 连接”，例如 QUIC / iroh。
- **二进制优先**：报文头使用 MessagePack 编码，头字段的 key/value 也可以是数字，避免传统 HTTP 文本协议的开销。
- **资源语义清晰**：请求有 `method + path + headers + body`，回复有 `status + headers + body`。
- **流即会话**：一条 channel 承载一次请求/回复及可选 suffix stream；同一 connection 上可以并行存在多个会话。
- **双向实时**：请求/回复前缀和 body 结束后，Push / Pull / Call 仍可在同一 channel 上继续传输 suffix stream。
- **并发隔离**：每条 stream/channel 独立，协议解析错误或取消不应波及其它 channel。

---

## 3. 协议分层与当前实现

概念上可以分为 L0–L4 五层；当前 workspace 的落点如下：

| 层 | 概念职责 | 当前代码 |
|---|---|---|
| L0 | 底层可靠多 stream 连接 | 由外部 transport / `smux_v1` 提供；本仓库不实现 TCP、QUIC 或连接复用 |
| L1 | MPTP 到多流传输的绑定与会话驱动 | `crates/mptp_smux`（smux_v1 绑定） |
| L2 | 协议形状与具体线上格式 | `crates/abs_mptp`（形状 / trait）+ `crates/mptp_wire`（具体线格式） |
| L3 | 公共客户端请求层、插件客户端与服务端分派框架 | `crates/mptp_msging`、`crates/mptp_client`、`crates/mptp_serving` |
| L4 | RPC typed 调用、类型头与流式语义 | `crates/rpc_core_v1`、`crates/abs_rpc_serv`、`crates/rpc_svc_macro` |

### L0：底层多流连接

MPTP 只依赖底层提供的能力，不在协议内部重新实现：

- 已建立的 connection；
- 在 connection 上创建独立 stream；
- 每个 stream 内部可靠、有序；
- 不同 stream 之间互不阻塞；
- 最好还能提供双方身份信息（`local_id` / `remote_id`）。

当前仓库通过外部 `smux_v1` / `abs_smux` 提供 connection、dock/channel 与半关闭等基础能力；
本仓库不实现 TCP / QUIC / iroh 传输本身。

### L1：传输绑定与会话驱动

代码中对应：

- 外部 `abs_smux`：多流连接、dock / channel、分段读写、半关闭与 ring 准备接口；
- `mptp_smux`：把 MPTP 请求绑定到 smux_v1：
  - 客户端 `MptpClient` / `MptpSession`；
  - 服务端 `MptpServlet` / `ServingSession`；
  - 两端共享的 `SessionCore`、会话状态、请求体搬运与收尾；
  - 客户端 `RequestBuilder` / `Response` 与 `.dock()` 等 smux 专属便捷入口；
- `mptp_smux` 包含一次请求的前缀 → 体 → 可选 suffix → 半关闭写入 → 回复前缀/体/后缀的顺序驱动；
  路由、鉴权与业务分派不在这一层。

**一个 Channel 是 MPTP 中一次会话语义的载体。** 当前实现中，一条 channel 承载一次请求 / 回复及其可选 suffix stream，不包含请求 ID 或通道内复用。

### L2：协议形状与线格式

这一层由两个 crate 分担：

- `abs_mptp`：**协议形状 / trait**，不负责具体的 MessagePack 字节编码：
  - `AccessMethod`、`Status`、标准头键值等协议词汇；
  - 请求 / 回复前缀的共有形状与体声明 trait（`abs_mptp/src/messaging/cs_.rs`）；
  - 客户端 / 服务端配置与会话 / handler 抽象契约；
  - 结构化 Cookie、AuthToken、AuthChallenge 的协议类型。
- `mptp_wire`：**具体线上格式**：
  - `RequestPrefix` / `ResponsePrefix` 具体类型及其 MessagePack 编解码；
  - `Headers` / `HeaderKey` / `HeaderVal` / `U16OrStr`；
  - 限长体 / 分块体的具体读写视图；
  - Cookie / Auth 的线格式、`InMemCookiesJar`、canonical path；
  - 前缀 IO 的精确读取错误 `ReadExactError`。

前缀是多个连续的顶层 MessagePack 值（请求为 `method → location → headers`，回复为
`status → headers`），不是单个结构体容器。头表的 key 可以是 `u16` 或字符串，value 可以是
`u16` 或带类型标签的对象。

请求体的传输方式由标准头唯一决定：

- `Body_Size` 声明定长体；
- `Body_Transfer: Chunked` 声明分块体（2 字节大端块长 + 内容，长度 `0` 的块结束）；
- 两者互斥；没有体头表示没有 body。

在 body 之后，协议还允许同一 stream 上继续追加 **suffix stream / 附加流**，用于实时数据。

状态码沿用 HTTP 风格的数值语义（例如 `200 Ok`、`201 Created`、`400 BadRequest`、
`404 NotFound`、`500 InternalServerError`），定义在 `crates/abs_mptp/src/spec/status_.rs`。

RPC 层的 `Body_Type`、`Data_Type_Id` 与 `Accept` 是建立在上述线格式之上的**类型契约头**；
具体类型标识由 `rpc_core_v1` 的 denco 类型指纹体系提供，wire 层不解释业务类型。
相关字段与校验见 `crates/rpc_core_v1/src/stream/types_.rs`。

### L3：公共请求层、插件客户端与服务端框架

这一层提供跨具体 RPC 业务复用的请求/服务端能力：

- `mptp_msging`：传输无关的客户端请求构建层：
  - `TrMptpClientBumpExt` 提供 `request` / `head` / `view` / `post` / `drop` / `push` / `pull` / `invoke`；
  - `RequestBuilder` 持有独立的 Bump，支持 headers、`body_bytes` / `body_sized` /
    `body_chunked`、suffix 与 `send_async`；
  - 通用 `Response` 包装任意 `TrMptpClient` 的会话与响应前缀；
  - 只调用 `TrMptpClient::request_roundtrip_async` 的默认目标，不包含 dock / prepare /
    ring，也不依赖具体传输。
- `mptp_client`：带插件系统的高层客户端：
  - `PluggableMptpClient` 实现标准 `TrMptpClient`；
  - `TrMptpPluginsManager` 通过 GAT 组合 cookie、credential、attempt policy；
  - 自动 `Cookie` / `Set-Cookie` 处理、401 挑战观察、有限认证重试与 singleflight；
  - 旧 `policy.rs` 策略核心已在 #12 移除，RPC typed 入口直接复用插件客户端生命周期。
- `mptp_serving`：会话之上的服务端框架：
  - `Endpoint`、`EndpointMetadata`、`TrEndpointHandler`、`TrEndpointHandlerBumpExt`、`MptpContext`；
  - `TrMiddleware` / `Pipeline`、`RequestCancel`、`RouteParams`；
  - `TrRouteMatcher` / `RadixRouter`，其中 `RadixRouter` 实现 `mptp_smux::serving::TrServeHandler`；
  - `auth` 中间件与 `RequireAuth` 元数据。

MPTP 定义了 7 种资源访问方法（定义在 `abs_mptp/src/spec/access_method.rs`）：

| 方法 | 数值 | 请求体 | 回复体 | 流式语义 |
|---|---|---|---|---|
| `Head` | 0 | 通常无 | 无 | 查看资源元信息 |
| `View` | 1 | 通常无 | 有，资源内容 | 读取资源本体 |
| `Post` | 2 | 有，上传内容 | 可选 | 创建/上传资源 |
| `Drop` | 4 | 通常无 | 无 | 删除资源 |
| `Push` | 16 | 可有 | 可选 | 客户端通常带请求 suffix，向资源端实时推送 |
| `Pull` | 32 | 可有 | 可有 | 成功后服务端通常带回复 suffix，向客户端实时拉取/订阅 |
| `Call` | 64 | 有，调用参数 | 可有 | 调用远端功能，结果可能带附加流 |

方法糖只提供可发现的入口与默认语义；线上实际有无体仍由 `Body_Size` / `Body_Transfer`
决定。当前实现中 `mptp_msging` 的通用方法糖与 `mptp_smux` 的低层方法糖并存：后者保留
`.dock()`、prepare 与旧 `Response<C>` 兼容路径。

### L4：RPC typed 调用与流式语义

代码中对应：

- `rpc_core_v1`：MPTP 之上的 RPC 类型层：
  - `RpcError` / `RpcResult` 与业务状态映射；
  - `TrRpcInterface`、`ClientProxy`、`TrRpcClientExt` 与 typed unary 调用；
  - `open_pull_async` / `open_push_async` 与类型头 `Body_Type` / `Data_Type_Id` / `Accept`；
  - `TypedJustFlux` / `TypedSlotFlux`、`Just` / `Slot` 一次性守卫；
  - denco MessagePack body 编码与类型 ID 校验；
  - `ClientProxy<'a, C, P, I>` 持有 `&PluggableMptpClient<C, P>`；typed Pull / Push 通过
    `PluggableRoundtrip` 的流式出口复用插件生命周期，旧 `ClientPolicy` 已移除。
- `abs_rpc_serv`：RPC 服务端侧的抽象配置契约，供宏生成代码与核心实现共同依赖，不绑运行时。
- `rpc_svc_macro`：`#[rpc]` 属性宏，把 Call service / controller / 自由函数展开为
  `mptp_serving` 的 endpoint/router 登记与客户端代理；已列入 workspace members。

流式语义的关键是：传输层的 suffix 只是裸字节；`rpc_core_v1::stream` 在其上补充对象边界、
denco 类型头与一次性守卫，而 `mptp_smux` / `mptp_wire` 保持 byte-only。

---

## 4. 当前代码映射

### 4.1 crate 职责一览

| crate | 当前职责 | 状态 / 边界 |
|---|---|---|
| `abs_mptp` | 协议形状与 trait：访问方法、状态码、标准头、前缀形状、Cookie/Auth 协议类型、客户端/服务端会话与 handler 契约 | `no_std`；不依赖具体 wire 编码或传输 |
| `mptp_wire` | 具体线上格式：前缀/头表编解码、限长体/分块体、Cookie/Auth wire、canonical path、`InMemCookiesJar` | 不依赖 smux/dock/ring；供 `mptp_smux` 与未来 transport 复用 |
| `mptp_msging` | 传输无关的公共请求层：方法糖、`RequestBuilder`、通用 `Response`、请求体/后缀发送适配 | 当前 `MptpClient` / `PluggableMptpClient` 实现 `TrMptpClientBumpExt`；依赖 `abs_mptp` + `mptp_wire` + bump/cancel，不依赖 `mptp_smux` |
| `mptp_smux` | smux_v1 传输绑定与会话驱动：`MptpClient` / `MptpSession`、`MptpServlet` / `ServingSession`、共享 `SessionCore`、低层 `RequestBuilder` / `Response` | 实现标准客户端/会话与 close 子 trait；保留 `.dock()` / prepare / ring 路径 |
| `mptp_client` | 插件化高层客户端：`PluggableMptpClient`、cookie / credential / attempt-policy 插件、认证恢复、捕获重放 | 实现 `TrMptpClient` + `TrMptpClientBumpExt`；旧 `policy.rs` 已移除 |
| `mptp_cli` | `curl` 风格命令行工具：一次性请求/回复、JSON/文本/raw 输出与 ratatui 持久连接 TUI | 默认 compio；目标支持 TCP/UDS/SOCKS5；雏形，见 [`crates/mptp_cli/README.md`](crates/mptp_cli/README.md) |
| `mptp_serving` | 服务端端点、元数据、中间件、分层 router、认证中间件与 `MptpContext` | `RadixRouter` 实现 `TrServeHandler` 并交给 `MptpServlet`；不重做会话驱动 |
| `abs_rpc_serv` | RPC 服务端抽象配置契约（`TrServingConfig` / `TrServingAllocConfig`） | 不反向依赖 `rpc_core_v1` 或运行时 |
| `rpc_core_v1` | RPC 类型层：`RpcError`、typed unary、`ClientProxy`、typed Pull/Push、codec、stream、类型头 | `ClientProxy` 与 typed 流走 `PluggableMptpClient`；旧 `ClientPolicy` 已移除 |
| `rpc_svc_macro` | `#[rpc]` 属性宏（Call service / controller / 自由函数 / Pull 流式端点等展开） | 已列入 workspace members；生成当前 `RadixRouter<C,B>` / `Shared` / 插件客户端代理形状 |
| `abs_smux`（外部） | 多流 connection/channel、dock、ring、半关闭等传输抽象 | 由 `smux_v1` 仓库提供；不在本仓库实现 |

### 4.2 关键概念到代码

| 概念 | 当前代码位置 | 说明 |
|---|---|---|
| 7 种 AccessMethod | `crates/abs_mptp/src/spec/access_method.rs` | `Head`/`View`/`Post`/`Drop`/`Push`/`Pull`/`Call` 及类型标记 |
| Status / 标准头键值 | `crates/abs_mptp/src/spec/status_.rs`、`std_header_.rs` | 协议词汇；具体键/值存储与编码在 `mptp_wire` |
| 前缀形状 / 体声明 trait | `crates/abs_mptp/src/messaging/cs_.rs` | `TrMsgPrefix` / `TrRequestPrefix` / `TrResponsePrefix`、`BodyInfo`、`RequestReplayability` |
| 具体请求 / 回复前缀 | `crates/mptp_wire/src/prefix.rs` | `RequestPrefix` / `ResponsePrefix` 类型与 MessagePack 读写入口 |
| 头表与头值编码 | `crates/mptp_wire/src/headers_.rs`、`num_or_str_.rs`、`object_wire_.rs` | `Headers` / `HeaderKey` / `HeaderVal` / `U16OrStr` |
| 限长体 / 分块体 | `crates/mptp_wire/src/limited.rs`、`chunked.rs` | 定长体的限长读取、分块帧的读写 |
| 请求会话的体计划与搬运 | `crates/mptp_smux/src/body_.rs`、`session_core_.rs`、`copy_.rs`、`session_state_.rs` | 客户端与服务端共享的体边界、状态与搬运；`MptpSession` / `ServingSession` 使用 |
| Cookie / Auth 协议与 wire | `crates/abs_mptp/src/cookies/`、`auth.rs`；`crates/mptp_wire/src/cookies/`、`auth.rs` | 协议类型、Cookie 线格式、`InMemCookiesJar`、AuthChallenge |
| 客户端插件（cookie / credential / attempt policy） | `crates/mptp_client/src/plugins/{cookies_,credentials_,attempt_,manager_}.rs` | 插件契约、默认组合与认证恢复策略 |
| 客户端会话契约 | `crates/abs_mptp/src/client/{client_,roundtrip_}.rs`、`config.rs` | `TrMptpClient`、`TrRoundtripSession`、`TrMptpCloseReqSession` |
| 低层 smux 客户端 | `crates/mptp_smux/src/client/{client_,method_,session}.rs`、`config.rs` | `MptpClient` / `MptpSession`、旧 `RequestBuilder` / `Response`、`.dock()` |
| 通用客户端请求层 | `crates/mptp_msging/src/{request_,body_}.rs` | `TrMptpClientBumpExt`、`RequestBuilder`、`Response`、请求体/后缀适配 |
| 插件客户端会话/错误 | `crates/mptp_client/src/{pluggable_,capture_,client_error_,clock_}.rs` | `PluggableMptpClient` / `PluggableRoundtrip`、捕获重放、错误边界、elapsed clock |
| 服务端会话 / servlet | `crates/mptp_smux/src/serving/{servlet_,handler_,session_}.rs`、`config.rs` | `MptpServlet`、`TrServeHandler`、`ServingSession`、`ResponseBuilder`、`SuffixStream` |
| 服务端路由/中间件/认证 | `crates/mptp_serving/src/{endpoint_,metadata_,middleware_,router_,context_,route_params_,auth}.rs` | `Endpoint`、`Pipeline`、`RadixRouter`、`MptpContext`、`RequireAuth` |
| RPC typed unary / ClientProxy | `crates/rpc_core_v1/src/client/{proxy_,typed_}.rs`、`messaging/` | `ClientProxy`、`TrRpcClientExt`、`open_pull_async` / `open_push_async`（插件客户端生命周期） |
| RPC body codec / 类型头 / stream | `crates/rpc_core_v1/src/codec_.rs`、`serving/`、`stream/` | denco body 编解码、`Body_Type` / `Data_Type_Id` / `Accept`、`TypedJustFlux` / `TypedSlotFlux` |
| RPC 服务端配置契约 | `crates/abs_rpc_serv/src/config.rs` | `TrServingConfig` / `TrServingAllocConfig` |
| `#[rpc]` 宏 | `crates/rpc_svc_macro/src/{lib,analyze_,expand_,model_}.rs` | 生成 `mptp_serving` controller / service / 自由函数 handler 与客户端代理 |
| 真实连接端到端测试 | `crates/rpc_core_v1/tests/policy_e2e.rs` | tokio TCP + smux 夹具（需 `--features rt-tokio`）：插件客户端标准路径、typed Push 与通用方法糖；`mptp_im_demo` E2E 覆盖宏 Call + 宏 Pull + PEBB |
| 类型化流与 prelude 测试 | `crates/rpc_core_v1/tests/typed_flux.rs`、`preludes.rs` | typed Pull/Push 与 prelude 导出 |
| 服务端示例 | `crates/mptp_serving/examples/im_session.rs`、`crates/rpc_core_v1/examples/im_session.rs` | 端点/中间件/typed 流与 RPC 示例 |

### 4.3 当前边界与实现状态

- **协议与线格式已拆分**：`abs_mptp` 只保留协议形状与 trait；具体前缀、头表、体帧与 Cookie/Auth
  线格式由 `mptp_wire` 实现。
- **传输绑定仍集中在 `mptp_smux`**：`MptpClient` / `MptpSession` 及服务端会话状态机尚未抽成
  独立的 `mptp_session`；这仍是后续传输复用（如未来 `mptp_quic`）的规划项。
- **客户端有两条并存路径**：
  - 低层 `mptp_smux::client::MptpClient` 保留原有 `RequestBuilder` / `Response<C>` /
    `.dock()` / prepare / ring 入口；
  - 高层 `mptp_client::PluggableMptpClient` 走标准 `TrMptpClient` 与插件系统，接入
    `TrMptpClientBumpExt` 的通用方法糖。
- **#12 已落地**：`rpc_core_v1::ClientPolicy` 与 `mptp_client::policy_` 旧策略面已移除；
  `ClientProxy<'a, C, P, I>` 与 typed Pull / Push 直接使用 `PluggableMptpClient<C, P>`。
- **`rpc_svc_macro` 已纳入 workspace**：`cargo test --workspace` 现在覆盖宏的生成形状与
  doctest；`rpc_svc_macro/tests/phase1_macro.rs` 覆盖 Call service / impl_of、controller
  Call / Pull、自由函数与插件客户端代理的编译形状。
- **没有独立 transport 实现**：当前仓库只提供 `mptp_smux` 绑定；真实连接测试在 tokio TCP
  上装配 `smux_core`，不声称实现了 TCP / QUIC / iroh 传输。

---

> 本文档描述协议设计并映射到当前 workspace 代码。设计决策、历史讨论和 issue 状态以
> GitHub issue 与 [`dev-notes/README.md`](dev-notes/README.md) 的 issue 索引为准。
