# RPC 框架能力清单（T1.4）

> 状态：**草案 v0.5（2026-12-19，未定稿）**。本文件把 T1.3 的 `R-*` 映射为可用于步骤 3
> 逐项核对框架能力的 `C-*`；**不评估现有代码是否已支持，也不创建 crate/代码**。
>
> 本次重构依据：
> - [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)
>   （T1.3 v0.2）；
> - [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md) 的语义分层；
> - [`archived/rpc-framework-study-review-20261219-1431.md`](archived/rpc-framework-study-review-20261219-1431.md)
>   与 [`rpc-framework-next-session-20261219-1450.md`](rpc-framework-next-session-20261219-1450.md)；
> - 用户 2026-12-19 确认的决定（`mptp_absmq` 附录化、`Call`/`Head` 最小场景与默认
>   `Head` 自省、暂不创建 issue）。
>
> 基线：本轮修订起点 commit `6846ad6`；T1.3 重构提交 `105586f`；T1.4 重塑提交
> `96f85dc`。用户已于 2026-12-19 确认 T1.5 Q-01–Q-08 的步骤 2 工作默认；这些仍不是
> 最终设计。
> `mptp_absmq`、Iggy/Kafka 与跨进程 MQ 参考已移到
> [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)，
> **不进入核心能力矩阵**。

## 0. 方法与范围

1. `C-*` 描述“可被步骤 3 核对的框架能力”，不是函数签名、crate 名或最终组件设计；一个
   `R-*` 可以对应多个 `C-*`，一个 `C-*` 也可服务多个 `R-*`。
2. 能力按总纲 §1.4.3 的七个语义层归档：

   **协议与线格式 / 传输绑定与会话驱动 / 通用客户端与插件 / 请求管线与服务端框架 /
   RPC 类型层与流 / 宏与协议端代码生成 / 应用层**。

   不再使用另一套 `L0–L4`；根 README 的 `L0–L4` 继续只表示 crate 栈。
3. “步骤 3 候选位置”列给出模块/符号线索或“目标（现有无已知符号）”，用于指导核对，
   **不是现状结论**。宏 crate 当前以目标规格为准，步骤 3 仍需按执行时的实际源码核对。
4. 应用层验证项 `C-APP-01` 只用于验证能力组合，**不算框架应内置的业务能力**；可选平台
   能力 `C-OPTIONAL-*` 不进入核心缺口矩阵。

## 1. 现状符号核对与示例修正

本版不再使用与当前 API 不符的“现状形状”代码示例。以下签名摘录经过只读核对（2026-12-19），
省略泛型约束与分配器细节；它们是接口位置说明，不是完整可编译示例：

```rust
// mptp_serving::Endpoint
Endpoint::new(
    pattern: &'static str,
    methods: MethodSet,
    handler: Arc<dyn TrEndpointHandlerBumpExt<C, S, R, B>, B>,
) -> Endpoint<C, S, R, B>

// mptp_serving::AuthMiddleware
AuthMiddleware::new(verifier: V) -> AuthMiddleware<V>
// V 需满足 TrAuthVerifier<B> 等约束；不是传入 SessionRegistry

// mptp_serving::RadixRouter
RadixRouter::new(
    root: Arc<dyn TrEndpointHandlerBumpExt<C, (), (), B>, B>,
) -> RadixRouter<C, (), (), B>
```

核对要点：

- `Endpoint` 的 handler 是带分配器参数 `B` 的
  `Arc<dyn TrEndpointHandlerBumpExt<...>, B>`，不是
  无条件 `Arc::new(handler)` 的 `Global` 写法；`Endpoint::new` 从 handler 的 `Arc` 取得
  分配器；
- `TrEndpointHandler` 是**作者 trait**：返回普通 `Future`，自身不是对象安全的；
  `TrEndpointHandlerBumpExt` 是对象安全扩展，由 blanket impl 自动实现并在边界上调用
  `bump_future_` 一次。业务 handler 不再手写 `bump_future_`/`HandlerFuture`；
- `AuthMiddleware::new` 接收凭据验证器（`TrAuthVerifier`），不是注册表；它可以在
  401/403 短路时把 `AuthChallenge` 写入 pending response headers，但**当前代码线索显示
  验证成功分支只调用 `next(ctx)`，没有把 `AuthIdentity` 写入请求状态**
  （`crates/mptp_serving/src/auth.rs`；步骤 3 复核）；
- 手写 handler 返回普通 `Future`；需要内部临时分配时仍可使用 `MptpContext` 的当前
  `bump`/`bump_clone`，但不再需要自己把 handler future 装箱，也不使用旧的 `ctx.arena()`；
  `DESIGN_BLUEPRINT.md` 中的手写示例已按当前 API 校正，实际仍以当前源码为准；
- 当前 405 的 `Allow` 来自静态路径上端点方法集合的并集；
  `EndpointSet::allowed()` 返回 `MethodSet`，不是“按调用者身份/资源策略计算出的方法集”
  （步骤 3 复核）。默认 `Head` 与调用者感知自省见 `C-ROUTE-03`、`C-RESP-01`。

## 2. 核心能力清单

### 2.1 协议与线格式

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-PROTO-01` | MPTP 访问方法、状态码、标准头、请求/回复前缀、定长/分块体、suffix 流语义与线格式；不包含聊天/表情包业务语义。 | 通用 | `R-API-01`、`R-API-02`、`R-API-03`、`R-API-04`、`R-API-05`、`R-API-07`、`R-RESP-01`、`R-ROUTE-01`、`R-STREAM-01/03` | `crates/abs_mptp/src/spec/`、`crates/abs_mptp/src/messaging/`、`crates/mptp_wire/src/{prefix,headers_,chunked}.rs` |
| `C-PROTO-02` | 结构化 Cookie、AuthToken、`AuthChallenge`、`Set-Cookie` 的形状与线格式；头表同键多值、重复 `Set-Cookie`、相对过期和挑战头编解码。 | 通用 | `R-API-01`、`R-API-02`、`R-API-07`、`R-AUTH-01`、`R-CLIENT-03` | `crates/abs_mptp/src/{cookies,auth}.rs`、`crates/mptp_wire/src/{auth,headers_}.rs`、`crates/mptp_wire/src/cookies/` |
| `C-PROTO-03` | 类型化流与对象元信息：`Body_Type`、`Data_Type_Id`、`Accept` 的写入、请求/响应校验；`Pull`/`Push` 对象边界与类型头。 | 通用 | `R-API-03/04`、`R-API-07`、`R-CLIENT-02`、`R-STREAM-01`、`R-MACRO-01/03` | `crates/rpc_core_v1/src/stream/{types_,just_,slot_,error_}.rs`、`crates/mptp_wire/src/headers_.rs` |
| `C-PROTO-04` | 路径规范化与请求位置语义：路由、Cookie/Auth 目标与 `location` 共用同一规范化结果；区分路径与 authority 的边界。 | 通用 | `R-API-01`、`R-ROUTE-01`、`R-AUTH-01` | `crates/mptp_wire/src/path.rs`（`normalize_path`）、`crates/mptp_serving/src/serve_handler_.rs` |

### 2.2 传输绑定与会话驱动

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-TRANSPORT-01` | 把一次请求绑定到多流连接：发送前缀、请求体、请求 suffix，读取回复前缀/体/回复 suffix，完成半关闭、取消与收尾；不把业务类型压进传输层。 | 通用 | `R-API-03/04`、`R-RESP-02`、`R-STREAM-01/02`、`R-CLIENT-01/02` | `crates/mptp_smux/src/{client,serving}/`（`MptpClient`、`MptpServlet`、`ServingSession`、`RequestSuffixStream`） |
| `C-TRANSPORT-02` | 每条流/请求体方向的有界缓冲、背压、排空、关闭与错误；连接关闭和取消时回收读写资源；避免用无界队列承载长流。 | 通用 | `R-API-03/06`、`R-STREAM-01/02`、`R-CLIENT-02`、`R-BIND-03` | `crates/mptp_smux/src/{copy_,body_}.rs`、`crates/mptp_msging/src/body_.rs`、`crates/rpc_core_v1/src/client/typed_.rs`；工作区 `buffex.rs`/`abs_buff` 可作原语参考 |

### 2.3 通用客户端与插件

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-CLIENT-01` | 传输无关请求构建与七种方法糖：`request`/`head`/`view`/`post`/`drop`/`push`/`pull`/`call`，头/体/suffix 构建、发送与回复读取。 | 通用 | `R-API-01/02/03`、`R-CLIENT-01/02` | `crates/mptp_msging/src/request_.rs`（`TrMptpClientBumpExt`、`RequestBuilder`）、`body_.rs` |
| `C-CLIENT-02` | 标准插件客户端载体：插件管理器槽位、Cookie/凭据/尝试策略的装配，请求快照、观察与 401 认证恢复；不把业务策略塞进纯协议客户端。 | 客户端 | `R-API-01`、`R-AUTH-01`、`R-CLIENT-03` | `crates/mptp_client/src/{pluggable_,policy}.rs`、`plugins/{manager_,cookies_,credentials_,attempt_}.rs` |
| `C-CLIENT-03` | 操作重试分类与恢复：判断请求是否可重放，401 挑战有限重试、singleflight、预算/并发上限、取消传播；登录、非幂等请求与流不得自动重试，403 不重试。 | 客户端 | `R-API-01`、`R-CLIENT-03` | `crates/mptp_client/src/plugins/attempt_.rs`、`crates/rpc_core_v1/src/client/policy.rs`（`AttemptController`、`TrAttemptPolicy`）、#11/#12 状态 |
| `C-CLIENT-04` | RPC typed 层与插件客户端接缝：`ClientProxy`/typed helper 使用插件客户端的 Cookie、凭据、尝试与预算策略，而不是只持有裸 `MptpClient` 或另分叉一套策略。 | 客户端/框架契约 | `R-API-04`、`R-CLIENT-01/03`、`R-MACRO-05` | `crates/rpc_core_v1/src/client/{proxy_,policy}.rs` 当前持有 `&MptpClient<C>`（步骤 3 核对 #12）；`mptp_client::PluggableMptpClient` |

### 2.4 请求管线与服务端框架

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-ROUTE-01` | 路由匹配：路径模式 + 方法集合、分层前缀、根兜底、同路径多方法端点；路径存在但方法不允许返回 405，允许集合为同一路径所有端点方法集合的并集；路由装配后只读。 | 服务端 | `R-ROUTE-01`、`R-API-07` | `crates/mptp_serving/src/{router_,endpoint_,serve_handler_}.rs`（`RadixRouter`、`MatchOutcome::MethodNotAllowed`、`MethodSet`） |
| `C-ROUTE-02` | 路由参数原始提取与 typed 解析：按参数名取字符串或经 `TrFromRouteParam` 解析为 Rust 类型，并保留缺失/解析失败的区别。 | 服务端 | `R-BIND-01`、`R-API-02` | `crates/mptp_serving/src/{route_params_,route_param_}.rs`（`RouteParams::get`/`get_typed`、`TrFromRouteParam`） |
| `C-ROUTE-03` | **调用者感知的方法自省**：根据调用者身份/角色、已匹配资源、端点元数据与策略计算可用方法集合；供默认 `Head` 和权限诊断复用，且不能通过执行业务 handler 产生副作用。T1.5 Q-07 的步骤 2 工作默认是只做端点集合/身份/端点策略的静态部分，资源级自省留待后续设计评审。 | 服务端/目标 | `R-API-05`、`R-AUTH-02`、T1.5 Q-07 | 目标能力；现有已知仅 `EndpointSet::allowed()`/405 `Allow` 的静态方法并集（`router_.rs`、`endpoint_.rs`）；默认 `Head` 无已知入口 |
| `C-BIND-01` | 宏/controller 的路由参数强类型绑定：将 pattern 捕获值按 handler 参数类型解析、校验并注入，失败在进入 handler 前返回 400；保留手写 `get_typed` 逃生口。 | 服务端/宏 | `R-BIND-01`、`R-MACRO-03/04` | `rpc_svc_macro`（目标）、`mptp_serving` 的 `TrFromRouteParam`/`RouteParams` |
| `C-BIND-02` | 非路径请求输入绑定：查询/分页、请求头与 Cookie 的提取与 typed 转换；T1.5 Q-02 已确认历史 `View` 的分页参数由请求头承载；缺失/重复/非法参数有确定状态。 | 服务端/目标 | `R-BIND-02`、`R-API-03`、`R-MACRO-03`、T1.5 Q-02 | 目标能力；现有 `MptpContext::headers()`/Cookie 解析可手工读取，未发现声明式查询绑定（步骤 3 核对） |
| `C-BIND-03` | 请求体与上传：定长/分块读取、元数据与二进制组合、内容类型/大小限制、流式上传；错误映射与无副作用保证。 | 服务端 | `R-BIND-03`、`R-API-02` | `mptp_smux` 请求体/分块读取、`mptp_serving` handler API、`mptp_wire::chunked`、`rpc_core_v1` codec |
| `C-RESP-01` | 响应构造：状态、头（内容类型、`Set-Cookie`）、typed/无体回复；middleware/auth 的 pending response headers 在收尾时保留；`Head`/`Drop` 不写体。默认 `Head` 按 T1.5 Q-06 用专用结构化响应头承载方法集合（头键/schema 待评审）。 | 服务端 | `R-RESP-01`、`R-API-01/02/05/07`、T1.5 Q-06 | `mptp_serving` 的 `pending_headers_mut`、`ServingSession` 响应前缀、`Endpoint`/handler、`RpcError` 映射 |
| `C-RESP-02` | 流式响应：先写回响应前缀，再逐项写 suffix；支持结束、半关闭、取消和中途错误；流开始后不再用普通状态改写错误。 | 服务端 | `R-RESP-02`、`R-STREAM-01/03`、`R-API-03` | `mptp_smux` 回复 suffix 写端、`ServingSession`/`ResponsePrefix`、`rpc_core_v1::stream` |
| `C-AUTH-01` | 认证中间件/协议：从 Cookie/凭据提取并验证身份，读取 `RequireAuth` 等端点条件，在 handler 前短路并生成 401/403 与 `AuthChallenge`；支持 Cookie 签发/清除的接线。 | 服务端 | `R-AUTH-01`、`R-API-01/07` | `crates/mptp_serving/src/auth.rs`（`AuthMiddleware`、`RequireAuth`、`SyncVerifier`、`apply_challenge_`）；`crates/mptp_wire/src/auth.rs` |
| `C-AUTH-02` | 身份与认证结果传递：验证后的身份/会话能进入 typed 请求状态，供下游中间件、Call dispatcher 与 controller handler 读取；不能要求业务手工重读 Cookie。 | 服务端/目标 | `R-CTX-01`、`R-API-05` | 目标能力；当前 `MptpContext::request_state` 泛型存在；`AuthMiddleware` 的 Allowed 分支未写入 `AuthIdentity`（`crates/mptp_serving/src/auth.rs`，步骤 3 复核） |
| `C-AUTH-03` | 端点授权与资源授权分离：端点声明策略，资源加载/解析后按 `Caller + Operation + Resource` 判定；401/403 可区分；策略可扩展到会话、表情包、房间，并可供方法自省。T1.5 Q-03 的步骤 2 默认用 `/auth/sessions/{id}` 表达管理员目标会话。 | 服务端 | `R-AUTH-02`、`R-API-02/05/07`、`R-PIPE-01`、T1.5 Q-03 | 目标能力；现有 `RequireAuth`/scope 检查可覆盖端点条件，未发现通用资源授权服务入口（步骤 3 核对） |
| `C-AUTH-04` | 流建立前认证与撤销级联：未认证不建立 suffix 流；流与会话/连接绑定；注销、过期、权限变化及时终止相关流；连接断开清理流/订阅。 | 服务端/目标 | `R-AUTH-03`、`R-STREAM-02`、`R-API-03/06` | 目标能力；`mptp_serving` 请求认证与 `mptp_smux` 流取消/断开可组合，但未发现统一的流/会话撤销接线（步骤 3 核对） |
| `C-PIPE-01` | 洋葱中间件与端点元数据：固定顺序、前置短路、后置收尾；端点声明元数据/切面/策略标识；中间件与默认 Head 自省读取同一元数据；宏只声明关联，不实现策略。 | 服务端/框架契约 | `R-PIPE-01`、`R-AUTH-02`、`R-API-05`、`R-MACRO-05` | `mptp_serving` 的 `TrMiddleware`/`Pipeline`、`EndpointMetadata`、`Endpoint::with_metadata`、`RadixRouter::use_middleware`；切面/策略关联形式待定 |
| `C-STATE-01` | 状态注入：请求级状态（每请求新建）、连接级状态（每连接共享）、跨连接共享服务（应用单例/共享句柄）可区分地进入 handler；明确只读/可变和生命周期，业务不需直接操作原始 `MptpContext`。 | 服务端 | `R-CTX-01`、`R-API-03/06`、`R-MACRO-02` | `mptp_serving`：`RadixRouter<C,S,R,B>`、`MptpContext::{state,request_state}`；Call service 当前拿不到 `MptpContext`，需核对注入方案 |
| `C-STREAM-01` | 服务端流语义：每条 `Pull`/`Push` 有界、独立、可取消/关闭；慢订阅者不阻塞发布者或其他订阅者；同一连接多流互不阻塞；不把共享竞争队列当作广播。T1.5 Q-08 的步骤 2 默认是有界缓冲满时断开该订阅者，策略可在步骤 3 调整。 | 服务端/流 | `R-STREAM-01`、`R-API-03`、T1.5 Q-08 | `mptp_smux` 请求/回复 suffix 与 `ChannelRx`、`rpc_core_v1::stream`、`mptp_serving` handler；应用层广播策略不在框架核心 |
| `C-STREAM-02` | 流生命周期：流结束/取消/连接断开/会话撤销时清理关联流、订阅与缓冲；普通请求 deadline 与长流空闲/寿命策略分开；可观察清理结果。 | 服务端/流 | `R-STREAM-02`、`R-API-03/06`、`R-AUTH-03` | `mptp_serving` 的请求取消源/`MptpContext`、`mptp_smux` 流关闭与连接生命周期；应用/注册表接线待核对 |
| `C-ERROR-01` | 统一错误/状态边界：请求阶段的 400/401/403/404/405 与挑战；错误不产生副作用；请求超时、取消和 stream 阶段错误分开；流中途错误/结束表达采用 T1.5 Q-08 的工作默认，最终语义待设计评审。 | 服务端/流 | `R-API-07`、`R-RESP-01/02`、`R-STREAM-03` | `mptp_serving` 错误钩子/`settle_reply_`、`RpcError`/`Status` 映射、`AuthMiddleware` 挑战短路 |
| `C-HANDLER-01` | 手写端点逃生口：`TrEndpointHandler` 与宏/controller 端点混挂，可读写上下文、路由、头和流、控制无体收尾，并挂元数据；作者返回普通 Future，由 `TrEndpointHandlerBumpExt` 自动完成请求级 bump 装箱。 | 服务端 | `R-MACRO-04`、`R-API-05` | `crates/mptp_serving/src/{handler_,context_,endpoint_}.rs`；`DESIGN_BLUEPRINT` 手写示例已按当前作者 trait 校正（2026-12-19） |
| `C-OBS-01` | 关键生命周期可观察：连接/会话、流建立/结束、认证/授权失败、消息接受/广播/丢弃、取消与清理事件；提供日志/指标/追踪扩展点且不泄漏凭据。 | 服务端/质量 | `R-OBS-01`、`R-API-06` | `mptp_serving` error hook/日志点、`mptp_smux`/`mptp_client` 诊断；模式为 P1 扩展 |

### 2.5 RPC 类型层与流

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-RPC-01` | DTO 编解码与类型 ID：denco `Decode`/`Encode`/`TrHasTypeId`、请求/回复体编码、`RpcDataTypeInfo`、协议端与运行时类型信息；协议端依赖边界。 | RPC 类型 | `R-API-02/04`、`R-CLIENT-01`、`R-MACRO-01/03` | `rpc_core_v1::{codec_,stream,messaging}`、`abs_rpc_serv`、`abs_denco`/`denco` |
| `C-RPC-02` | 类型化 unary 客户端：`ClientProxy` 与 helper 的状态/头/体处理、类型头校验、无体回复、错误映射、取消；`Head`/`Drop` 不当作带体成功回复。 | RPC 类型/客户端 | `R-API-04/05`、`R-CLIENT-01`、`R-API-07` | `rpc_core_v1/src/client/{proxy_,typed_}.rs`：`call_endpoint_async`、`call_endpoint_typed_*`、`call_endpoint_no_body_async` |
| `C-RPC-03` | 类型化 `Pull`/`Push` 客户端与对象边界：打开流、写槽/读 flux、`Just`/`Slot`、类型头校验、半关闭/取消/错误；并发流互不阻塞。 | RPC 类型/流 | `R-API-03`、`R-CLIENT-02`、`R-STREAM-01/02` | `rpc_core_v1/src/client/typed_.rs`（`open_pull_async`、`open_push_async`）、`rpc_core_v1/src/stream/`、`mptp_smux` suffix 流 |
| `C-RPC-04` | 错误映射：状态码、响应头/体解码、传输/编解码/远端错误、取消/预算结果与 `RpcError` 变体的对应；用于客户端策略决定是否重试。 | RPC 类型 | `R-API-07`、`R-CLIENT-01/03` | `rpc_core_v1/src/messaging/error_.rs`、`rpc_core_v1/src/client/policy.rs`、`mptp_client/src/client_error_.rs` |

### 2.6 宏与协议端代码生成

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-MACRO-01` | `Call` 协议端宏：`#[rpc(service, api)]`、方法规则、参数个数/借用白名单、请求枚举与位置结构体、marker/`TrRpcInterface`、方法表/服务信息、DTO/type-id 依赖。 | 框架契约 | `R-MACRO-01`、`R-API-04` | `crates/rpc_svc_macro`（当前不在 workspace，目标形状见 `DESIGN_BLUEPRINT`）；协议端 `TrRpcInterface`/`RpcDataTypeInfo`/`RpcServiceInfo` |
| `C-MACRO-02` | `Call` 服务端宏：`#[rpc(impl_of)]` dispatcher 的解码/类型校验/调用/回复或错误、`install_into`、服务信息、共享所有权与每连接实例策略。 | 框架契约 | `R-MACRO-02`、`R-API-04`、`R-CTX-01` | `crates/rpc_svc_macro`（目标）；`mptp_serving` 的 `Endpoint`/`TrEndpointHandler`、`RpcServiceInfo`、`TrRpcInterface` |
| `C-MACRO-03` | controller 宏：`#[rpc(interface)]` + 方法级访问方法/相对 pattern，生成 View/Post/Drop/Head/Pull 端点、无体 Head/Drop、Pull suffix 与安装函数；默认 `Head` 不要求每方法手写；Push 允许手写。 | 框架契约 | `R-MACRO-03`、`R-API-02/03/05` | `crates/rpc_svc_macro`（目标）；`mptp_serving` 的 `Endpoint`/`MethodSet`；`DESIGN_BLUEPRINT` 的 controller 目标 |
| `C-MACRO-04` | controller 参数与响应生成：路由参数/查询/头/Cookie/请求体的声明式绑定，失败状态与 body/Head/Drop 限制；与手写 handler 的语义边界清楚。 | 框架契约 | `R-BIND-01/02/03`、`R-MACRO-03`、`R-API-05` | `crates/rpc_svc_macro`（目标）；`mptp_serving` 的 `TrFromRouteParam`/`RouteParams`/响应 API |
| `C-MACRO-05` | 切面/策略关联声明：controller、service 或端点可声明与策略标识/元数据的关联，供中间件与默认 Head 自省读取；宏只声明，不实现认证/授权/重试/限流语义。 | 框架契约 | `R-PIPE-01`、`R-AUTH-02`、`R-API-05` | `rpc_svc_macro`（目标），`mptp_serving` 的 `EndpointMetadata`/`Endpoint::with_metadata`；具体语法待设计评审 |
| `C-MACRO-06` | Call 客户端代理生成：marker 挂载、请求枚举构建、前缀/头/体、typed 回复与错误、取消；跨 crate 客户端可通过协议端类型/常量/生成入口使用。 | 框架契约 | `R-MACRO-05`、`R-API-04`、`R-CLIENT-01` | `rpc_svc_macro`（目标）、`rpc_core_v1::client::ClientProxy`/`call_endpoint_typed_with_headers_async` |
| `C-MACRO-07` | 宏代码生成约束：所需 Rust 特性/denco/type-id 依赖、`no_std` 与 allocator 泛型、`mm_ptr::Shared` 优先、避免无条件 `std`/`Arc`/`Global` 假设。 | 契约/约束 | `R-MACRO-06`、`R-CONSTRAINT-01`、`R-MACRO-01/02` | `crates/rpc_svc_macro` 当前生成代码/历史记录、`DESIGN_BLUEPRINT` 能力边界、项目编码约定 |

### 2.7 横切约束、验证与应用层

| ID | 能力（可核对要点） | 性质 | 覆盖 R-* | 步骤 3 候选位置与符号 |
| --- | --- | --- | --- | --- |
| `C-CONSTRAINT-01` | 公开异步 API 的可取消约定、取消传播、allocator/no_std 约束、共享所有权约定，以及取消/失败/关闭路径测试；避免只在 happy path 验证。 | 约束 | `R-CONSTRAINT-01`、`R-STREAM-02` | `abs_cancel::TrMayCancel`/`gen_may_cancel_future`、各 crate 的 allocator 泛型与 `Allocator` 用法、现有取消/关闭测试 |
| `C-APP-01` | 最小聊天室/表情包/认证应用的组合验证：七种方法、多房间流、fan-out、历史、Cookie/挑战、上传下载与状态码；用于发现能力组合缺口。 | 应用验证（非框架内置能力） | `R-API-01`–`R-API-07` | 步骤 2 参考应用、`R-*` 覆盖表；不得把应用层业务实现当作框架缺口 |

## 3. 非核心/可选能力（不进入核心缺口矩阵）

| ID | 能力候选 | 关联 R-* | 处理边界 |
| --- | --- | --- | --- |
| `C-OPTIONAL-01` | 按身份/端点/资源的限流、配额、并发/流数租约；跨连接共享计数与释放。 | `R-PERF-01` | P2 可选；最小聊天室不要求完整实现；可由应用或后续服务提供；不得抢占请求路径或把 MQ 当计数主存。 |
| `C-OPTIONAL-02` | 跨实例协调、持久化日志、外部 MQ/日志后端适配；`mptp_absmq` 及 Iggy/Kafka 借鉴。 | `R-PLATFORM-01` | 只保留在可选附录；不属于核心或 P0；只有出现明确跨进程/持久化需求并评审后才进入计划。 |

## 4. `R-*` 到 `C-*` 覆盖索引

> 供步骤 3 快速定位；表中只列主要能力，完整映射也见各能力行。

| R-* | 主要 C-* |
| --- | --- |
| `R-API-01` | `C-PROTO-01/02`、`C-CLIENT-01/02/03`、`C-AUTH-01`、`C-RESP-01`、`C-APP-01` |
| `R-API-02` | `C-PROTO-01/02`、`C-BIND-03`、`C-RESP-01`、`C-AUTH-03`、`C-RPC-01`、`C-APP-01` |
| `R-API-03` | `C-PROTO-03`、`C-TRANSPORT-01/02`、`C-CLIENT-01/02`、`C-RPC-03`、`C-AUTH-04`、`C-STREAM-01/02`、`C-STATE-01`、`C-APP-01` |
| `R-API-04` | `C-PROTO-01`、`C-RPC-01/02`、`C-CLIENT-04`、`C-MACRO-01/02/06`、`C-APP-01` |
| `R-API-05` | `C-ROUTE-03`、`C-AUTH-02/03`、`C-PIPE-01`、`C-RESP-01`、`C-HANDLER-01`、`C-MACRO-05`、`C-APP-01` |
| `R-API-06` | `C-TRANSPORT-02`、`C-STATE-01`、`C-AUTH-04`、`C-STREAM-02`、`C-OBS-01`、`C-APP-01` |
| `R-API-07` | `C-PROTO-01/02`、`C-ROUTE-01`、`C-RESP-01/02`、`C-ERROR-01`、`C-RPC-04`、`C-APP-01` |
| `R-AUTH-01` | `C-PROTO-02`、`C-AUTH-01`、`C-CLIENT-02/03` |
| `R-AUTH-02` | `C-AUTH-03`、`C-PIPE-01`、`C-MACRO-05` |
| `R-AUTH-03` | `C-AUTH-04`、`C-STREAM-02` |
| `R-CTX-01` | `C-AUTH-02`、`C-STATE-01`、`C-MACRO-02` |
| `R-BIND-01` | `C-ROUTE-02`、`C-BIND-01`、`C-MACRO-04` |
| `R-BIND-02` | `C-BIND-02`、`C-MACRO-04` |
| `R-BIND-03` | `C-BIND-03`、`C-RPC-01` |
| `R-RESP-01` | `C-RESP-01` |
| `R-RESP-02` | `C-RESP-02`、`C-ERROR-01` |
| `R-ROUTE-01` | `C-PROTO-04`、`C-ROUTE-01` |
| `R-PIPE-01` | `C-PIPE-01`、`C-MACRO-05` |
| `R-STREAM-01` | `C-PROTO-03`、`C-TRANSPORT-01/02`、`C-CLIENT-01`、`C-RPC-03`、`C-STREAM-01` |
| `R-STREAM-02` | `C-TRANSPORT-02`、`C-AUTH-04`、`C-STREAM-02`、`C-CONSTRAINT-01` |
| `R-STREAM-03` | `C-RESP-02`、`C-ERROR-01` |
| `R-CLIENT-01` | `C-CLIENT-01/04`、`C-RPC-02/04` |
| `R-CLIENT-02` | `C-CLIENT-01`、`C-TRANSPORT-01`、`C-RPC-03` |
| `R-CLIENT-03` | `C-PROTO-02`、`C-CLIENT-02/03/04`、`C-RPC-04` |
| `R-MACRO-01` | `C-MACRO-01`、`C-RPC-01` |
| `R-MACRO-02` | `C-MACRO-02`、`C-STATE-01` |
| `R-MACRO-03` | `C-MACRO-03/04`、`C-BIND-01/02`、`C-RESP-02` |
| `R-MACRO-04` | `C-HANDLER-01` |
| `R-MACRO-05` | `C-MACRO-06`、`C-CLIENT-04` |
| `R-MACRO-06` | `C-MACRO-07`、`C-CONSTRAINT-01` |
| `R-CONSTRAINT-01` | `C-CONSTRAINT-01`、`C-MACRO-07` |
| `R-OBS-01` | `C-OBS-01` |
| `R-PERF-01` | `C-OPTIONAL-01` |
| `R-PLATFORM-01` | `C-OPTIONAL-02` |

## 5. 关于默认 `Head` 与自省的能力核对重点

用户已确认要提供 `Head` 默认实现，并让默认回复告知调用者按其角色/身份可采用的方法；
T1.5 Q-06/Q-07 又确认了步骤 2 的工作默认：回复用**专用结构化响应头**且不返回体，
自省先只做**端点方法集合 + 身份/角色 + 端点级策略**的静态过滤，资源级自省留待后续。
具体头键、schema、状态语义与资源级边界仍待设计评审。T1.4 先把能力边界拆清：

1. **计算输入**：步骤 2 使用已匹配端点的方法集合、端点元数据/策略、认证后的调用者
   身份/角色；资源级策略是否参与留待后续设计评审，届时取决于只读资源解析能否在不
   产生副作用的前提下完成；
2. **计算输出**：该调用者可用的方法集合；对不存在资源、未认证或无权查看的情况如何
   映射为 404/401/403 及是否泄漏资源存在性，留待设计评审；
3. **不执行的逻辑**：默认 `Head` 不执行业务 handler 的写路径；自省应复用授权策略而不是
   复制一份权限判断；
4. **承载能力**：`C-ROUTE-03`（计算）、`C-RESP-01`（专用结构化头/状态/无体回复）、
   `C-PIPE-01`（元数据与策略关联）、`C-AUTH-02`（身份传递）、`C-HANDLER-01`（必要时
   自定义回复）；
5. **现状线索**：现有 405 `Allow` 仅基于路径静态方法并集，未发现“按调用者过滤”的
   接口；默认 `Head` 不是普通业务 handler 自动附带的能力。以上均需步骤 3 复核，不在本
   文件判定缺失。

## 6. 与 T1.5、步骤 2/3 的衔接

- T1.5 已记录并获用户确认：房间参与者/历史（Q-01）、历史分页由请求头承载（Q-02）、
  管理员删除 session 的寻址（Q-03）、SSE 路线的 `Push` 用最小 WebSocket 对照
  （Q-04）、`Call` 最小场景为当前用户资料查询（Q-05）、`Head` 步骤 2 使用专用结构化
  头（Q-06）、自省先做最小静态过滤（Q-07）以及其余工作默认（Q-08）；这些不是最终设计；
- 步骤 2 可引用这些已确认工作假设，但不得进入本轮未授权的步骤 2 代码工作；
- 步骤 2 按 `R-*` 与 `C-*` 观察 ASP.NET Core 的实现；`C-APP-01` 用于组合验证，不能拿
  ASP.NET Core 的组件名反推 MPTP 必须拥有同名组件；
- 步骤 3 逐项给 `C-*` 标注“已支持/部分支持/缺失/不适用”，并附文件/符号/测试/issue
  证据；`C-OPTIONAL-*` 不进入核心结论；`mptp_absmq` 单列为可选参考而不作为缺口；
- 本文件不实现能力，也不修改 Rust/C# 代码。

## 7. 参考资料与附录

- [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)：
  T1.3 正式需求；
- [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)：总纲与
  语义分层；
- [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)：
  可选 `mptp_absmq` 规范与通信代价参考；
- [`archived/rpc-framework-study-review-20261219-1431.md`](archived/rpc-framework-study-review-20261219-1431.md)：
  独立评审；
- [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)：宏与框架目标规格；
- `crates/mptp_serving/src/{auth,endpoint_,router_,context_,middleware_}.rs`：
  服务端符号核对；`crates/rpc_core_v1/src/{client,stream}/`、`crates/mptp_client/src/`、
  `crates/mptp_msging/src/`、`crates/mptp_smux/src/`：客户端/流符号核对。

## 8. 修订记录

| 日期 | 基线 commit | 修订范围 | 状态 |
| --- | --- | --- | --- |
| 2026-12-19 | `d639f72` | T1.4 初稿：从 `R-*` 推导能力项，加入 `mptp_absmq` 候选与通信代价 | 草案 v0.1 |
| 2026-12-19 | `a969bdf` | 补充分层含义与 Rust 协作示例 | 草案 v0.2 |
| 2026-12-19 | `105586f` | 按评审重塑：核心能力细化到符号粒度，`mptp_absmq` 外移到附录，纠正与真实 API 不符的示例，增加 `Head`/自省能力 | 草案 v0.3，待评审 |
| 2026-12-19 | `570fbcd` | 同步 T1.5 用户确认的步骤 2 工作默认（Q-01–Q-08）；仅作工作假设，未定稿 | 草案 v0.4，待评审 |
| 2026-12-19 | `a673d86` | 同步 handler API 迁移：作者 trait 返回普通 Future，`TrEndpointHandlerBumpExt` 自动装箱 | 草案 v0.5，待评审 |
