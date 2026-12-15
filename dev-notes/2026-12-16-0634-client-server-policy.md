# 技术提案：MPTP 客户端与服务端的策略规划及中间件扩展点

## 0. 提案结论

MPTP 需要一套**通用的操作策略机制**，不能只做“认证重试中间件”。

- 客户端缺少的是：**装配期策略规划 + 每次操作只执行一次尝试的控制器 + 结果分类与反应策略**。
- 身份验证只是其中一条策略；重试与超时、限流与并发、缓存条件请求、编码与压缩、类型协商、可观测性与脱敏、端点选择、流式订阅恢复等，同样需要策略。
- 服务端不应套用客户端这套“重试”模型；它已有的 `TrMiddleware` / `Pipeline` + `EndpointMetadata` 是正确的扩展骨架，只需补上认证、授权、挑战、响应收尾等标准化阶段和策略接口。
- 不建议直接依赖 Tower。应借鉴 `Service` / `Layer` 的**组合思想**，但按 MPTP 的 `no_std + alloc`、`TrMayCancel`、allocator、借用会话、流式请求和可重放性约束实现自己的客户端策略协调器。

---

## 1. 客户端需要哪些策略场景（参考 HTTP）

HTTP 客户端栈通常把这些横切关注点放在不同层，而不是写进业务调用：

| 场景 | HTTP 对应 | MPTP 对应 | 归属层 |
| --- | --- | --- | --- |
| 认证、挑战、重新认证、token 刷新 | `401` + `WWW-Authenticate`、OAuth/Bearer cookie | `AuthChallenge`、AuthToken cookie、AuthManager | RPC 操作策略 + 会话/凭据状态 |
| Cookie 自动携带与更新 | cookie jar | `InMemCookiesJar` | 连接/会话层 |
| 重试、退避、重试预算 | 客户端 retry middleware | 只对可重放操作重试 | 尝试控制器 |
| 超时、截止时间、取消 | timeout/deadline | `TrMayCancel` + deadline | 尝试控制器 |
| 限流、并发上限、熔断、降级 | rate limit / circuit breaker | 操作或连接层策略 | 尝试控制器 / 连接层 |
| 幂等性、幂等键、请求去重 | idempotency key、dedup | 在请求头/策略中附带和校验 | 请求变换 + 操作策略 |
| 缓存、条件请求 | ETag / Cache-Control / If-* | 标准头已存在，可加缓存策略 | 请求变换 / 响应观察 |
| 编码、压缩、内容协商、类型校验 | Accept / Content-Encoding / codec | `Body_Type`、`Data_Type_Id`、`Accept`、codec | 编解码/协商层 |
| 追踪、指标、请求 ID、日志脱敏 | tracing / middleware | 头注入、响应观察、日志策略 | 横切变换/观察 |
| 服务发现、负载均衡、故障切换 | DNS / LB / cluster resolver | dock 选择、远端节点选择 | 连接层 |
| 连接复用、keep-alive、会话恢复 | HTTP 连接池 | MPTP keep-alive session / channel 复用 | 连接层 |
| 流式订阅、断线重订阅 | SSE/WebSocket 客户端策略 | Pull/Push 后缀流重订阅 | 流操作策略 |
| 多租户、authority、主机路由策略 | host/route 策略 | 请求 target host/path 选择 | 请求变换 |
| 认证升级、step-up、补充 scope | 401/403 challenge | AuthChallenge `InsufficientScope` | 操作策略 |

说明：

- **不是所有项目都要做成“重试型策略”**。请求变换、响应观察、连接生命周期、资源选择、决策反应是不同角色。
- HTTP 的“重定向跟随”在 MPTP 没有对应协议语义，不应引入；`Location` 等值只属于应用语义。
- 客户端不需要知道服务端授权策略；它只规划**遇到 401/403/瞬时失败时如何行动**。

---

## 2. 客户端策略库的职责模型

### 2.1 三个时间尺度

```text
装配期（assembly）
  └─ 注册策略、排序、编译不可变的 ClientPolicyPipeline / Plan
       │
操作期（operation）
  └─ 为一次 RPC 操作生成 AttemptPlan：
       可重放性、幂等性、流式标记、deadline、预算、凭据来源、挑战路由
       │
尝试期（attempt）
  └─ prepare → execute → observe → decide → prepare...
       └─ 只有一个 AttemptController 管循环、预算和取消
```

**关键点：策略只返回“下一步动作”，不直接执行重试或嵌套调用。**  
这样可以统一管理最大尝试次数、认证重试与传输重试共享预算、取消传播，避免出现“认证层重试一次、重试层再重试一次”的不可控叠加。

### 2.2 客户端扩展点

建议把扩展点放在 **RPC 操作层**（`rpc_core_v1` 客户端侧，或未来独立抽取的 `mptp_client_policy` 无 `std` 库），而不是原始 `MptpClient` / `mptp_smux` 请求层。原因：只有 RPC 操作层知道完整请求类型、编码器、响应类型、unary/streaming 形态和是否可重建请求。

建议的核心接口类别：

1. **Operation / 请求工厂**
   - 描述一次 RPC 操作的完整请求；
   - 暴露能力：`replayable`、`idempotent`、`streaming`、是否有 suffix 流、是否可取消；
   - 提供重建请求的入口（`TrOperationFactory` / `TrReplayableRequest`）；
   - 不能只保存已经被消费掉的 body 或已拿走的 session。

2. **AttemptPlan / 操作计划**
   - 装配期策略为每次操作生成的不可变计划：
     ```text
     AttemptPlan {
         max_attempts, deadline, allow_auth_retry,
         allow_transient_retry, idempotent, replayable,
         credential_hints?, challenge_routes?
     }
     ```
   - 计划快照随操作走，策略本身不直接持有每次请求的可变状态。

3. **AttemptInterceptor / 请求-响应变换**
   - `prepare(attempt_ctx, request)`：挂认证 cookie、显式头、幂等键、trace/request id、压缩/编码协商、租户/host 选择；
   - `observe(attempt_ctx, response)`：处理 `Set-Cookie`、验证响应类型、采集指标、缓存、读取 `AuthChallenge`；
   - 这些 hook 是**变换/观察**，不应内部偷偷重试。

4. **OutcomeClassifier / 结果分类**
   - 把响应/错误分为：
     - `Success`
     - `AuthChallenge { error, realm, scopes }`
     - `Forbidden { challenge? }`
     - `TransientFailure`
     - `BusinessError` / `ProtocolError` / `Cancelled`
   - 分类器可扩展；未知结果必须默认不可重试、传播给调用者。

5. **AttemptPolicy / 决策策略**
   - 输入分类结果与当前预算，返回 `AttemptAction`：
     - `Return`
     - `Retry`
     - `AcquireCredentialThenRetry { realm, scopes }`
     - `RefreshCredentialThenRetry`
     - `Fallback`
     - `Abort`
   - 认证重试、传输重试、超时处理、熔断、限流、降级都是不同策略对象，共享同一个预算和取消上下文。

6. **AttemptController**
   - 唯一负责循环、`attempt_no`、deadline、取消令牌、预算扣减；
   - 收到 `AcquireCredentialThenRetry` 后调用 AuthManager，再回到 prepare；
   - 任何策略都不能绕过它自行重发；
   - 登录请求必须走绕过认证策略的独立操作（或 context 标记），防止递归。

7. **CredentialManager / Authenticator**
   - 认证域与凭据提供者的管理；
   - 登录、刷新、token 失效处理、并发请求的 singleflight；
   - 记录凭据版本/epoch，避免旧请求在刷新后仍使用旧凭据快照；
   - 登录、刷新自身也受取消和预算约束，但不触发认证策略循环。

8. **连接/会话策略**
   - 由 `mptp_smux` 客户端层提供 hook：
     - cookie jar 自动携带/更新；
     - dock/远端节点选择、重连、连接复用；
     - 会话级状态/keep-alive；
   - 它们不应被塞进 RPC 操作策略；但应能通过上下文向操作策略提供当前凭据/连接事实。

9. **装配器 / PipelineBuilder**
   - 注册策略、声明顺序/依赖、默认策略和操作级 hint；
   - 编译成不可变计划；
   - 验证冲突（例如两个策略都注册认证挑战处理、重试预算重复等）；
   - 不需要宏参与；宏只负责生成业务调用，不表达授权策略。

### 2.3 客户端策略顺序建议

```text
AttemptController（最外层：预算、取消、deadline）
  ├─ OperationPolicy（挑战重试、瞬态重试、熔断、限流、降级）
  │    └─ 返回 AttemptAction，不自行重试
  ├─ CredentialManager / AuthManager（仅作为策略动作执行）
  ├─ 请求变换（认证挂头、显式头、压缩、幂等键、trace、租户/host 选择）
  ├─ 编解码 / 类型校验
  ├─ MptpClient / 会话传输
  └─ 响应观察（Set-Cookie、类型校验、缓存、指标、挑战提取）
```

要求：

- `Set-Cookie` 应在传输/会话接入层自动处理，不能等操作策略决定重试后才更新 jar；
- 认证挑战只有在响应分类后、且操作可重放时才触发重新认证；
- 403 `InsufficientScope` 不自动重新登录；
- 流式/suffix 操作默认不可重放，不进入认证重试或传输重试；
- 取消发生后不再执行新的尝试；预算耗尽后原样返回最后一次结果。

---

## 3. 服务端策略与扩展点

服务端不适合客户端“AttemptController”的模型：它不能替客户端重放请求，只负责**接受/处理/拒绝/引导**。服务端已有的 `TrMiddleware` + `Pipeline` + `EndpointMetadata` 应作为统一扩展点，不需要另造一套策略执行器。

### 3.1 服务端策略阶段

```text
路由匹配 / 取得 EndpointMetadata
  ├─ 认证：提取凭据（AuthToken cookie / Authorization / ...）
  ├─ 校验：会话存储 / token 验证 / 签名与过期
  ├─ 授权：scope / role / tenant / 策略判定
  ├─ 允许 → handler
  ├─ 缺凭据或无效 → 401 + AuthChallenge
  ├─ 有效但不足 → 403 + AuthChallenge(InsufficientScope)
  └─ 回复收尾：Set-Cookie（签发/轮换/注销）、响应头挂载
```

约束：

- 认证/授权中间件必须在业务 handler 前完成；401/403 意味着本次未产生业务副作用；
- 挑战对象是服务的公开引导信息，不含 token 或内部状态；
- 302/重定向语义不存在；登录端点由普通公共资源承担，或由挑战的 `login_location` 引导；
- `Call` service 是单一端点，方法级策略在解码请求前不可见；方法级策略只能通过 service 级策略、dispatcher hook 或拆分 service 解决，不能靠框架魔法；
- 服务端的“计划”是装配期 EndpointMetadata / 策略配置；“应对”是认证结果到 `Allow / Challenge / Forbid / Error` 的分支，不是重试。

### 3.2 服务端非认证场景

同样需要服务端策略/中间件的横切面包括：

- 限流、配额、并发上限、超时、请求体大小限制；
- tracing/metrics/request id/审计、日志脱敏；
- 内容协商、压缩、响应编码、类型校验；
- 缓存/条件请求；
- 幂等键/去重；
- 租户识别、特性开关、版本路由；
- 统一错误映射与响应头收尾；
- 认证/授权/挑战/会话签发只是其中的一组策略。

这些多数可以直接挂在现有 `TrMiddleware` 链上，通过 EndpointMetadata 声明；只有需要统一决策语义的部分（认证结果、挑战生成、响应头收尾）需要更明确的策略接口和挂载阶段。

---

## 4. 扩展点放置建议

| 扩展点 | 建议位置 | 内容 |
| --- | --- | --- |
| 协议挑战、AuthToken、Status 语义 | `abs_mptp` / `mptp_wire` | `AuthChallenge` 结构、错误码、AuthToken 对象、头值编解码；不放策略引擎 |
| Cookie jar / 会话状态 | `mptp_wire` + `mptp_smux` 客户端接入层 | 自动携带、`Set-Cookie` 更新、凭据/连接事实 |
| 客户端操作策略与 AttemptController | `rpc_core_v1::client`（初版）；必要时抽成 `mptp_client_policy` | OperationFactory、AttemptPlan、Interceptors、OutcomeClassifier、AttemptPolicy、CredentialManager |
| 连接级策略 | `mptp_smux::client` | dock/节点选择、重连、keep-alive、连接复用 |
| 编解码/类型协商 | `rpc_core_v1::stream` / codec 层 | Accept/Data_Type_Id 校验、codec 选择、压缩 |
| 服务端策略与中间件 | `mptp_serving` 现有 `TrMiddleware` / `Pipeline` / `EndpointMetadata` | 认证、授权、挑战、回复收尾、限流、观测等 |
| 服务端接入点 | `mptp_serving::context` / `ServingSession` | 业务执行前短路、回复头挂载（pending headers）、`Set-Cookie` 在 401/403 路径也可写 |

总体原则：

1. **协议层只放数据和语义，不放策略执行器。**
2. **客户端策略聚合在 RPC 操作层**，因为它需要操作工厂与可重放性信息；连接层只提供事实和钩子。
3. **服务端复用现有 middleware 框架**，新增必要元数据与响应收尾钩子，不复制客户端尝试循环。
4. **初期不要为通用性拆出过多 crate**：先在 `rpc_core_v1` 落地 `ClientPolicy`/`AttemptController` 扩展点，等出现第二个消费者（例如服务端共享策略词汇或其他 RPC 客户端）再抽公共策略 crate。
5. **不接 Tower**：Tower 的 Service/Layer 可作设计参照，但其非 no_std、`poll_ready`/`&mut self`、缺少取消/allocator/流式可重放语义，无法直接承载这套模型；未来若要对接外部 HTTP/axum 生态，再做独立 `std` adapter。

---

## 5. 落地顺序建议

1. 先落协议与基础状态：
   - `AuthChallenge`、401/403 语义、AuthToken cookie；
   - cookie jar / `Set-Cookie` 自动处理；
   - 服务端回复头挂载（包括 401/403 短路路径）。

2. 再落客户端最小策略框架：
   - `OperationFactory` + 可重放性/幂等性能力；
   - 单一 `AttemptController` + 预算/取消/截止时间；
   - `OutcomeClassifier`（先只支持认证挑战）；
   - `CredentialManager`（登录、singleflight、登录绕过）；
   - 认证挑战策略 + 可重放 unary 重试一次。

3. 在多一个真实场景证明扩展点后才加：
   - 通用传输重试/退避、超时 delegate；
   - 限流/并发/熔断；
   - 追踪、脱敏、请求 ID；
   - 缓存/条件请求、压缩/协商、幂等键；
   - 服务端限流/审计/响应收尾等策略。

结论是：**客户端需要的是一个通用的“操作策略规划与尝试协调”层，身份验证只是首个、也是最重要的策略插件；服务端需要的是“端点元数据 + 认证/授权/响应策略阶段”的中间件，而不是客户端重试模型的复制。**
