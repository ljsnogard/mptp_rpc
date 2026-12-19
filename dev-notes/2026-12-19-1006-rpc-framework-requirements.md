# RPC 框架需求总结（步骤 1 产出）

> 状态：**草案 v0.7（2026-12-19，未定稿）**；当前完成 **T1.1（`DESIGN_BLUEPRINT`
> 需求线索）**、**T1.2（聊天室应用场景细化）**、**T1.3（正式需求清单）**、
> **T1.4（能力清单）** 与 **T1.5（开放问题与步骤 2 默认工作假设）**。
>
> v0.2 按用户评审意见修订：补充宏的“切面关联能力”需求线索；客户端实际载体改为
> `PluggableMptpClient`（`MptpClient` 只是纯协议实现）；共享所有权优先 `mm_ptr::Shared`
> 而非 `Arc`；controller 的 `#[rpc(...)]` 参数是 `matchit_route` 的**路由模式**，并要求
> 强类型参数绑定。
>
> v0.3（2026-12-19）：新增 T1.2 聊天室应用场景（§3，含 `S-OP-*`、`S-E2E-*`、`S-Q-*`）；
> 同步 `DESIGN_BLUEPRINT` 2026-12-19 措辞修订：原先标注为“用户澄清（BLUEPRINT 未明确）”
> 的条目现在已写入 BLUEPRINT，具体实现形式仍待 T1.3/实现阶段确认。
>
> v0.4（2026-12-19）：按用户评审修订 T1.2：`Drop /auth/session` 的调用者权限；
> 房间公共 `Pull` 流与用户个人 `Push` 流分离；房间由登录用户创建、最后参与者离开/断线
> 自动关闭；历史通过同 resource 的 `View` 分段查看；`Push` 使用 ring 背压；
> 注销/过期立即终止流；一条流只承载一个 `Pull` 或 `Push`；状态码统一 `400` 等。
>
> v0.5（2026-12-19）：完成 T1.3；正式 `R-*` 需求清单见独立目录
> [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)，
> 已合并 `B-*`、T1.2 场景需求及模式报告中的服务端自组织/基础设施隐含需求。
>
> v0.6（2026-12-19）：完成 T1.4；能力清单与 `mptp_absmq`/通信代价选型见
> [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)。
>
> v0.7（2026-12-19）：按用户确认与评审报告同步步骤 1 收口：新增 `Call` 最小场景与
> 默认 `Head`/自省场景；历史分页按 T1.5 Q-02 使用请求头；房间参与者/历史按 Q-01；
> 管理员会话寻址按 Q-03；SSE `Push` 对照按 Q-04；`Call` 最小操作按 Q-05；`Head`
> 临时载体/自省边界按 Q-06/Q-07；其余工作默认按 Q-08。`mptp_absmq` 附录化，不再作为
> 核心需求。T1.5 见
> [`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)；
> 可选附录见
> [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)。
>
> 上位计划：[步骤 1 子计划](2026-12-19-0934-rpc-framework-requirements-plan.md)、
> [研究总纲](2026-12-19-0933-rpc-framework-study.md)。
>
> 基线：`mptp_rpc` commit `fe0341c`（本轮修订起点 `6846ad6`）；需求来源
> [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)（2026-12-19 措辞修订）。
> 本文的 `B-*` 从 `DESIGN_BLUEPRINT` 提取，用户评审澄清项已合入 BLUEPRINT 2026-12-19
> 修订；T1.3 已把 `B-*`、聊天室场景需求（§3）及模式报告的隐含需求合并为 `R-*`。本文不评估
> 现有代码是否满足需求（那是步骤 3 的任务）。

## 0. 本阶段范围与阅读结论

T1.1 只回答：**`DESIGN_BLUEPRINT` 作为 RPC 框架使用者的目标规格，实际提出了哪些
需求、约束和明确的边界？**

阅读后的结论是：

1. `DESIGN_BLUEPRINT` 主要是一份**使用者模型 + 宏目标规格**：它规定了协议端、客户端、
   服务端三方 crate 如何写，宏把哪些形状展开成什么，以及服务端如何装配路由与中间件；
   它没有给出完整的框架需求目录。
2. 它明确提出了一组**框架形状需求**：Call service trait 与 `impl_of`、controller、
   手写 handler、分层 router、端点元数据、洋葱中间件、类型化 Pull/Push 的类型头、
   取消与错误映射等。
3. 它也明确说明了一组**不属于当前规格或当前不支持**的事项（横切策略的具体执行不进宏、
   Call 单端点的方法级策略限制、宏对 Pull/Push/Head 的支持边界、路由运行期增删等）。这些不能
   误当成“必须补齐”的框架需求，但需要在后续步骤中判断它们是合理边界还是目标应用所需
   的缺口。
4. 聊天室场景需要的许多能力（一对多广播、多房间订阅、身份挑战、资源上传/下载、流
   生命周期等）**并不由 `DESIGN_BLUEPRINT` 自身展开**；它们已在 §3 的 T1.2 场景中展开，
   并将在 T1.3 合并为正式需求。

## 1. 角色与职责边界

### 1.1 三类参与角色

- **RPC 框架用户**：主要关心自己的业务逻辑；
- **RPC 框架自身**：把业务代码组织为 MPTP 端点与客户端调用；
- **框架设计者/维护者**：包括人类与 AI 编程助手。

### 1.2 一个 RPC 通信过程需要的三个 crate

`DESIGN_BLUEPRINT` 明确规定：一个 RPC 通信过程需要**客户端 crate、服务端 crate 与
协议端 crate** 三方：

| 角色 | 负责 | 不负责 / 依赖限制 |
| --- | --- | --- |
| 协议端 crate | 两端同意的契约：DTO、service trait、marker、非 Call 路径常量、类型头元信息、错误映射 | 不写传输、不写 UI、不写服务端状态；**不直接依赖** `mptp_serving` / `mptp_smux`（`mptp_smux` 只允许经 `rpc_core_v1` 传递出现） |
| 客户端 crate | 决定何时以及如何发起 RPC 请求；使用生成的代理与协议类型 | 不承担服务端装配与业务状态 |
| 服务端 crate | 决定如何响应 RPC 请求；实现业务服务/controller/handler，装配 router、中间件与 service 实例 | 自己依赖 `mptp_serving` / `mptp_smux` / `rpc_svc_macro`；不反向污染协议端依赖 |

依据：`DESIGN_BLUEPRINT`“本文中涉及的几个角色”“框架要完成的部分和用户要完成的部分”
“服务端装配”。

### 1.3 宏与框架的职责分工

`DESIGN_BLUEPRINT` 的设计原则（“设计原则与职责边界”）明确：

1. **宏不内置具体的横切策略，但需要提供切面关联能力**：`DESIGN_BLUEPRINT` 明确宏只做
   形状转换，不实现认证、授权、重试、超时、限流等具体策略的概念与执行语义；这些应由
   服务端中间件/端点元数据与客户端策略层承担。2026-12-19 修订进一步明确：宏需要提供
   “把 controller / API（端点）与某个切面/策略标识关联起来”的最小声明能力（例如属性
   参数、额外元数据、安装挂载点等），但不决定切面的具体实现与语义；具体形状与表达力
   仍待确认，见 `B-ARCH-07` 与 §7。
2. **trait 只表达 `CALL`**：一个 service 一条 `CALL /<完整前缀>`，方法名放在请求枚举里，
   不出现在路径上；`View` / `Post` / `Drop` / `Pull` 等非 Call 端点用 controller 或手写
   `TrEndpointHandler`。
3. **每个 service 一个 marker**：marker 携带 `TrRpcInterface::PREFIX`（完整服务前缀）；
   没有 interface struct，也没有 namespace 概念。
4. **装配期完成**：每条连接构建一个 router；service 实例每连接一份（实例自己持有连接
   上下文）；router 构建后只读，不做运行期增删。
5. **服务端横切策略走中间件 + 端点元数据**：`TrMiddleware` / `Pipeline` 在 handler 之前
   读取 `EndpointMetadata` 做短路；不把业务以外的策略塞进宏生成的 dispatch。

## 2. 框架使用者模型（谁写什么）

### 2.1 协议端 crate

使用者要写的核心内容：

- DTO，使用 denco 的 `Decode` / `Encode` / `TrHasTypeId` 派生；
- 用 `#[rpc(service = "完整前缀", api = Marker)]` 标注的 service trait；
- 非 Call 端点的路径常量；
- 类型头元信息（`RpcDataTypeInfo` 等）与错误映射；
- 打开 `rpc_core_v1` 的 `type-id` feature，并直接依赖 `abs_denco`（派生展开会硬编码
  `abs_denco::...`）。

协议端 crate 不能写传输、UI 或服务端状态，也不能直接依赖服务端/传输 crate。

### 2.2 客户端 crate

使用者通过 service marker 挂载点发起调用：

```rust
let goods: Vec<GoodsInfo> = client
    .call::<GoodsCustomerSvc>()
    .list()
    .may_cancel_with(cancel_tok.child_token())
    .await?;
```

- 挂载点是每个 service 的 marker：`client.call::<Marker>()`，不经过 interface 类型；
- `MptpClient<C>` 是纯协议/传输实现，**不会理解 Cookie，也不能自动处理身份验证和尝试
  策略**。按当前架构，高层客户端的实际载体是 `mptp_client::PluggableMptpClient`（内部
  包含一个 `MptpClient`，通过插件组合 Cookie、凭据与尝试策略）。`DESIGN_BLUEPRINT`
  2026-12-19 修订已把原先“只持有 `&MptpClient<C>`”的表述改为这一载体（与 #11、#12 的
  方向一致）；`ClientProxy` 应基于 `PluggableMptpClient`（或等价的插件化客户端抽象）
  工作；
- marker 是零大小类型参数；调用点只出现业务参数，路径/枚举变体/编解码由宏生成；
- 每个方法返回可取消 future，可显式交取消令牌，也可直接 `.await`；
- 错误统一为 `RpcResult<T>`（`Result<T, RpcError>`）；业务错误为
  `RpcError::Service { status, message }`，传输/编解码/远端错误各映射为对应变体。

### 2.3 服务端 crate：Call service

使用者用 `#[rpc(impl_of(Marker))]` 实现协议端的 service trait：

- 业务 impl 原样保留；宏在同模块生成隐藏模块
  `__rpc_impl_of_<Impl>_via_<Marker>`；
- 生成的 `ServiceDispatcher` 实现 `TrEndpointHandler`：解码请求枚举 → 按变体取方法级
  `RpcDataTypeInfo` → `validate_request_types` → 调业务 impl（带请求取消子令牌）→
  写 typed 回复或错误状态；
- 生成 `install_into(router, mm_ptr::Shared<Impl>)`：绑定
  `Endpoint::new(<Marker as TrRpcInterface>::PREFIX, MethodSet::CALL, dispatcher)` 并挂
  `RpcServiceInfo` 元数据；
- 同一个 `mm_ptr::Shared<Impl>` 被该 service 的所有方法共享（**优先使用
  `mm_ptr::Shared` 替代 `Arc`**；BLUEPRINT 2026-12-19 修订已按此更新）；每个连接一个
  service 实例；trait 方法拿不到 `MptpContext`，连接身份由实例自己持有；
- 限制：trait 方法必须 `&self`、无泛型、无默认实现；`impl_of` 不支持泛型 impl 或 impl 级
  `where`；impl 块里不能覆盖 `__Req_*` / `__Call`。

### 2.4 服务端 crate：controller（非 Call 端点）

使用者用 `#[rpc(interface = "...")]` 标注固有 impl 块，在每个方法上写
`#[rpc(<方法> = "<pattern>")]`。这里的值不是普通静态路径字符串，而是**相对路由模式
（route pattern）**：

- 支持 `call` / `view` / `head` / `post` / `drop` / `push` / `pull`；完整 pattern =
  `interface + "/" + 相对 pattern`；
- pattern 使用 `matchit_route` 的模式语言（参数占位如 `{id}`；具体语法与字面花括号的
  转义规则以 `matchit_route` 为准，例如字面 `{` / `}` 按其规则写作 `{{` / `}}`；
  2026-12-19 BLUEPRINT 修订已明确这一点）；
- 路由匹配后，宏应把请求中被 pattern 捕获的内容**以强类型方式绑定并传给 handler
  参数**（例如按参数名匹配、按参数类型解析校验），而不是要求业务方法自己从
  `ctx.route()` 取字符串；与 ASP.NET Core 的路由模型绑定 / Rust Web 框架的 path
  extractor 类似。名称对应规则、与其他参数来源（body 等）的组合方式、解析失败的状态码
  处理仍需在 T1.2/T1.3 确认，见 `B-CTRL-09`；
- 带 `#[rpc(...)]` 的方法才是端点，其余方法保留为辅助方法；
- 宏为每个端点生成 `TrEndpointHandler` 和
  `__rpc_controller_<Self>::install_into(router, mm_ptr::Shared<Self>)`；
- unary 端点：`async fn`，返回 `Result<T, E>`，`E: TrReplyError`；支持 0 或 1 个 body
  参数；`Head` / `Drop` 的回复不允许带体，宏只写状态，客户端代理走
  `call_endpoint_no_body_async`；
- controller 另生成类型化客户端代理 `{Self}Rpc<'a, C>` 与构造器 `rpc(&client)`，但它
  生成在服务端 impl 所在隐藏模块；跨 crate 的客户端不能直接引用，应使用协议端路径常量
  + `call_endpoint_async`；
- controller 客户端代理只覆盖 **1 个 body 参数的 unary 端点**，不生成 `Pull` 代理；
- 宏 Pull 端点：controller 方法为普通 `fn`，返回
  `impl TrAsyncIterator<Item = T, Err = E>`；路径参数当前按参数名从 `ctx.route()` 解码
  （与新增的强类型参数绑定需求见 `B-CTRL-09`）；宏逐项写后缀流；**宏不写响应类型头**
  （`Body_Type` / `Data_Type_Id`），需要类型化校验的 Pull 必须手写；
- 宏目前不提供“读请求后缀 + 回复”的流式 Push 支持；有限 Push 用手写 handler；
- `Head` 需要“读路径参数 + 自定义响应头 + 无体收尾”时当前可用手写 handler；目标新增
  默认 `Head` 与调用者感知自省，步骤 2 按 T1.5 Q-06/Q-07 验证，现有宏边界不因此变成
  最终目标；
- 手写端点与宏端点可混挂在同一个 router 上。

### 2.5 手写逃生口

需要完全控制时手写 `TrEndpointHandler`（接收 `MptpContext`），并在装配时：

- 通过 `Endpoint::new(pattern, MethodSet, handler)` 绑定；
- 通过 `Endpoint::with_metadata(...)` 挂元数据（例如类型头的
  `RpcDataTypeInfo`）；
- 手写 handler 与宏生成的端点共用同一个 router。

### 2.6 服务端装配

- 顶层 router 必须有根 handler（绝对兜底，demo 用返回 404 的 `FallbackHandler`）；
- 安装函数消费并返回 router；失败返回 `mptp_serving::x_deps::matchit_route::InsertError`；
- 装配顺序：先设置中间件，再绑定端点；router 配置在构建时确定；
- 每连接一个 router，用连接上下文构造 service 实例；跨连接只共享业务状态（demo 的
  `Hub`），不共享 router；
- `MptpServlet::<ServingCfg, _>::new(router)` 接收 router 作为服务端入口。

## 3. T1.2 聊天室应用场景细化（场景草案）

> 状态：草案 v0.5（2026-12-19 修订），供 T1.3 合并为 `R-*`。本节使用总纲 §1.3 的术语：
> 异步交流 = `View` / `Post` 等响应式请求-回复；同步交流 = `Pull` / `Push` 实时流；
> 与 Rust/C# 的 `async`/`await` 无关。下文的路径、字段、状态码均为**场景草案**，最终由
> T1.3 与协议 crate 确认；`S-*` 是场景编号，`S-Q-*` 是待确认问题，`S-OBS-*` 是留给
> 步骤 2 的 ASP.NET Core 对照观察点。
>
> 本版已吸收 2026-12-19 用户评审决定：房间由登录用户创建并在最后参与者离开/断线后
> 自动关闭；历史通过 `View` 访问与 `Pull` 相同的 resource；房间公共 `Pull` 流与用户
> 个人 `Push` 流分离；客户端 `Push` 使用类似 `buffex.rs` 的 ring 背压；会话删除按
> 调用者区分；冲突/过大/类型不支持统一 `400 Bad Request`；注册/登录/登出使用简单请求。
> 2026-12-19 本轮补充：按用户决定增加 `Call` 最小 unary 场景和默认 `Head`/自省场景；
> 其步骤 2 工作默认见 T1.5 Q-01–Q-08。

### 3.1 范围与前提

- 客户端是浏览器，服务端是聊天/表情包服务；参考实现用 ASP.NET Core，目标框架用 MPTP。
  研究重点是服务端如何接住、分解、组织与应对，浏览器端只做最小验证页面。
- 一个服务实例承载多个聊天室；多个用户可以同时在线、并发订阅多个聊天室；用户通过
  **属于自己的 `Push` 流**发送消息。表情包支持列举、下载与上传。
- 房间由**登录用户创建**；最后一个聊天参与者离开房间或断线后房间自动关闭。
- 最小场景使用内存存储（内存“数据库”）；持久化、集群/水平扩展、生产安全加固、完整
  GUI 不在范围内。
- `Call` 的双向流能力不在本 demo 范围内，属于后期计划；本场景仍保留一个最小 unary
  `Call` 场景（当前用户资料查询，T1.5 Q-05），登录/登出等继续使用简单请求。
- 资源默认提供 `Head`（T1.5 Q-06/Q-07）：默认回复按调用者身份/角色告知该资源可采用
  的方法集合；步骤 2 用专用结构化响应头与最小静态自省验证，最终线上格式/资源级边界
  留待设计评审。
- 最小场景不默认要求断线续传、私聊、管理员后台、消息编辑/删除、搜索；这些若需要，
  作为后续评审项。

### 3.2 参与者、资源与数据模型（草案）

参与者：匿名访客、已注册未登录用户、已登录普通用户、管理员。管理员至少具备删除任意
chat session 的权限；管理员如何创建/授权不在最小场景细节内，可用预置账号模拟。

| 资源/概念 | 关键字段（草案） | 说明 |
| --- | --- | --- |
| 用户 User | `user_id`、`username`、`password_hash`、`role`、`created_at` | 输出不返回密码；`role` 区分普通用户/管理员 |
| 会话 Session | `session_id`、`user_id`、`created_at`、过期信息 | 浏览器用 Cookie 携带；服务端可枚举/撤销；管理员可删除任意会话 |
| 房间 Room | `room_id`、`name`、`created_by`、`created_at` | 由登录用户创建；最后一个聊天参与者离开或断线后自动关闭 |
| 消息 Message | `room_id`、`seq`、`sender_id`、`text`、`created_at` | 服务端按房间分配单调 `seq`；客户端不能伪造发送者；已接受消息写入内存存储 |
| 表情包 Emoticon | `emoticon_id`、`name`、`owner_id`、`content_type`、`size`、`created_at`、内容字节 | 列表只含元数据；内容通过单独下载操作读取 |
| 订阅 Subscription | 用户/会话、`room_id`、流句柄 | 运行时状态；按身份管理，T1.5 Q-08 工作默认重复订阅各自独立、参与者按用户去重；取消/断开后回收 |

**流与资源的区分（草案）**：

| 流/资源 | 方法（草案） | 归属与语义 |
| --- | --- | --- |
| 房间公共消息流 `/rooms/{room_id}/events` | `Pull` | **逻辑公共流由服务端组装**：每个订阅者得到自己的一条 `Pull` 流，服务端把接受的消息 fan-out 到这些流；不是所有客户端共享同一条 MPTP 流 |
| 历史消息视图 `/rooms/{room_id}/events` | `View` | 与 `Pull` 访问**同一个 resource**；用于分段查看该房间历史记录 |
| 用户发送流 `/rooms/{room_id}/messages` | `Push` | **属于该登录用户的个人流**；不是房间公共流；服务端从该流接收消息，写入存储并广播到公共 `Pull` 流 |

> 路径与字段是场景草案，不等于最终路由；核心语义是：房间公共 `Pull` 流由服务端组装，
> 用户 `Push` 流属于发送者本人，两者不是同一条流。

### 3.3 操作清单：异步交流（响应式请求-回复）

| ID | 操作 | 拟用 MPTP 方法与路径（草案） | 访问限制 | 输入 / 输出（草案） | 说明 |
| --- | --- | --- | --- | --- | --- |
| `S-OP-01` | 注册 | `Post /auth/register` | 公共 | 用户名、密码（可选显示名）→ 用户摘要 | 简单请求；不自动登录；重复用户名/非法输入统一 400 |
| `S-OP-02` | 登录 | `Post /auth/login` | 公共 | 用户名、密码 → 用户摘要（可选） | 简单请求；成功设置 Cookie；失败 401 + 挑战；登录端点不触发认证重试 |
| `S-OP-03` | 删除会话/登出 | `Drop /auth/session`（本人）；`Drop /auth/sessions/{session_id}`（按标识，T1.5 Q-03） | 未登录禁止；普通用户仅自己的 session；管理员可删除任意 session | → 状态 | 简单请求；T1.5 已确认按标识寻址与本人自删分离；资源级授权区分本人/管理员 |
| `S-OP-04` | 列举聊天室 | `View /rooms` | 匿名允许 | → 房间元数据列表 | 列表是否分页、是否暴露额外字段待定 |
| `S-OP-05` | 列举表情包 | `View /emoticons` | 匿名允许 | → 表情包元数据列表 | 列表是否分页待定 |
| `S-OP-06` | 下载表情包 | `View /emoticons/{emoticon_id}/content` | 匿名允许 | → 二进制内容 + 内容类型 | 不存在返回 404；资源元信息/可用方法由默认 `Head` 场景 `S-OP-16` 验证 |
| `S-OP-07` | 上传表情包 | `Post /emoticons` | **必须登录** | 名称、内容类型、内容字节 → 表情包元数据 | 未登录 401 + 挑战；大小/类型等实现限制由服务端决定 |
| `S-OP-08` | 删除表情包 | `Drop /emoticons/{emoticon_id}` | **必须登录且为所有者** | → 状态 | 保留该操作；非所有者返回 403（T1.5 Q-08）；管理员暂按普通用户处理 |
| `S-OP-09` | 创建房间 | `Post /rooms` | **必须登录** | 名称/描述 → 房间元数据 | 房间由登录用户创建；T1.5 Q-01 已确认参与者/历史工作默认（按登录用户去重，活跃 Pull/Push 均计数，创建不保活，关闭删除历史） |
| `S-OP-10` | 查询历史消息 | `View /rooms/{room_id}/events` | 与对应 `Pull` 流相同（需登录，待最终确认） | 历史消息分段；分页参数由请求头承载（T1.5 Q-02） | **必须读取与 Pull 相同的 resource**；不因分页增加请求体；头键/schema 步骤 2 确定 |
| `S-OP-15` | 查询当前用户资料（`Call` 最小场景） | `Call /<user-service>` 的 `get_profile`（服务前缀/操作名待定；T1.5 Q-05） | **必须登录** | 根据调用者身份读取资料 DTO | 验证 `#[rpc(service)]`、服务端 `impl_of` 与生成代理的 unary 路径；无写副作用；双向流不在本场景 |
| `S-OP-16` | 查询资源可用方法（默认 `Head`） | `Head /emoticons/{emoticon_id}`、`Head /rooms/{room_id}` 等 | 按调用者身份/资源策略 | 根据身份/角色返回该资源可采用的方法集合 | 默认实现不执行有副作用的业务 handler；步骤 2 用专用结构化响应头且无体（T1.5 Q-06），只做最小静态自省（Q-07）；最终格式/边界待评审 |

### 3.4 操作清单：同步交流（实时流）

| ID | 操作 | 拟用 MPTP 方法与路径（草案） | 访问限制 | 流方向与内容 | 说明 |
| --- | --- | --- | --- | --- | --- |
| `S-OP-11` | 订阅房间公共消息流 | `Pull /rooms/{room_id}/events` | **必须登录** | 服务端 → 订阅者的回复 suffix 流，逐项发送 `Message` | 每个订阅者有自己的 `Pull` 流；公共流由服务端组装；一条流只承载一个 `Pull` |
| `S-OP-12` | 向聊天室发送消息 | `Push /rooms/{room_id}/messages` | **必须登录** | 客户端 → 服务端的请求 suffix 流，逐项发送待发送消息 | **用户自己的 `Push` 流，不是公共消息流**；一条流只承载一个 `Push`；服务端不接受向他人流写入 |
| `S-OP-13` | 取消订阅/关闭输入流 | 无新请求（关闭/取消对应流） | 与建立流一致 | 关闭 `Pull` 或 `Push` 流 | 服务端清理对应订阅/发送流；已接受消息保留并已广播（见 `S-Q-05`） |
| `S-OP-14` | 连接断开 | 传输层断开 | — | 该连接上的所有流 | 清理全部订阅/发送流；若这是房间最后一个参与者离开/断线，房间自动关闭 |

> 公共 `Pull` 流和用户 `Push` 流是不同资源、不同请求所得的流；不能把一条流同时用于
> 订阅和发送。注册/登录/登出等简单请求不属于流式操作。

### 3.5 访问控制矩阵（草案）

管理员除“删除任意会话”外，其余权限暂按普通用户处理（T1.5 Q-08 工作默认）；管理员删除
他人会话按 T1.5 Q-03 使用 `/auth/sessions/{session_id}`。

| 操作/资源 | 匿名访客 | 已登录普通用户 | 管理员 | 期望拒绝语义 |
| --- | --- | --- | --- | --- |
| 注册 / 登录 | 允许 | 允许（重新登录） | 允许 | 登录失败返回 401 + 挑战 |
| 浏览房间列表、表情包列表、下载表情包 | 允许 | 允许 | 允许 | 资源不存在 404 |
| 创建房间 | 拒绝 | 允许 | 允许（同普通用户，T1.5 Q-08） | 401 + 挑战 |
| 上传表情包 | 拒绝 | 允许 | 允许（同普通用户，T1.5 Q-08） | 401 + 挑战（未登录） |
| 删除表情包 | 拒绝 | 所有者允许；非所有者拒绝 | 暂按普通用户（T1.5 Q-08） | 未登录 401；已登录非所有者 403 |
| 删除会话（`Drop /auth/session` 或 `Drop /auth/sessions/{id}`） | 拒绝 | 仅允许删除自己的 session | 允许删除任意 session | 未登录 401；普通用户删除他人 session 403 |
| 拉取房间公共消息流（`Pull`） | 拒绝 | 允许 | 允许（同普通用户，T1.5 Q-08） | 401 + 挑战；失败时不进入 suffix 流 |
| 向房间发送消息（`Push`） | 拒绝 | 允许（只能用自己的发送流） | 允许（只能用自己的发送流） | 401 + 挑战；服务端不接受向他人流写入 |
| 查询历史消息（`View` 同一 resource） | 拒绝 | 允许（与 `Pull` 相同） | 允许（同普通用户，T1.5 Q-08） | 401 + 挑战；资源不存在 404 |
| 查询当前用户资料（`Call`，S-OP-15） | 拒绝 | 允许 | 允许（只能查自己的资料） | 未登录 401 + 挑战；无写副作用 |
| 默认 `Head` 查询可用方法（S-OP-16） | 按资源策略/调用者身份计算 | 按资源策略计算 | 按资源策略计算 | 不执行业务 handler；最终 401/403/404/空集合语义待评审 |

认证约定：

- 未携带、无效或过期的登录凭据按**未认证**处理：401 + 结构化 `AuthChallenge`，由浏览器
  引导重新登录；令牌有效但权限不足返回 403。
- 登录成功后服务端通过 `Set-Cookie` 下发凭据，浏览器在后续请求/流连接中自动携带；
  登出/删除会话清除凭据。
- 流建立前的认证检查是必须的；**注销、令牌过期或权限变化时，服务端应立即终止对应
  现有流**（2026-12-19 决定，见 `S-Q-07`）。

### 3.6 实时流场景细化

#### 3.6.1 房间公共消息流（`Pull`）

- **资源与流的关系**：`Pull /rooms/{room_id}/events` 表示订阅房间公共消息流；每个订阅
  请求产生一条属于该订阅者的 `Pull` 流（channel）。房间的“公共消息流”是服务端在所有
  订阅流上 fan-out 组装出来的逻辑流，**不是一条被所有客户端共享的 MPTP 流**。
- **建立前认证**：服务端先验证登录凭据；未通过时返回 401 + 挑战，不能先建立 suffix 流
  再报错。通过后才开始向该流发送房间消息。
- **一条流一个 `Pull`**：一条流只承载一个 `Pull`，不能同时作为 `Push` 或其它访问方法
  使用；这点由客户端保证，服务端按请求语义校验/处理。
- **多房间与多流**：同一用户订阅多个房间就是同时持有多条 `Pull` 流；流之间互不阻塞，
  取消其中一条不影响其他流。每条流只对应一个房间（草案默认）。
- **订阅建立后的语义**：`Pull` 流接收订阅之后被服务端接受的新消息；晚加入者通过
  `View /rooms/{room_id}/events`（与 `Pull` 同一 resource）分段查看历史（`S-Q-02`），
  不需要把历史塞进实时流。
- **一对多 fan-out**：房间内每条被接受的消息广播给该房间当前所有订阅流；一个订阅者的
  取消、断开或变慢不应影响其他订阅者和发送者。**公共流由服务端组装**。
- **顺序**：每个房间内消息按服务端分配的 `seq` 递增；所有订阅者看到同一相对顺序；
  不同房间之间不承诺全局顺序。
- **发送者回显**：发送者通过自己的 `Push` 流发送消息；由于 `Push` 与 `Pull` 不是同一
  条流，发送者的回显会**自然地出现在其订阅的 `Pull` 流中**（`S-Q-03`）。若发送者没有
  订阅该房间的 `Pull` 流，则不会收到公共流回显。
- **取消/断开**：浏览器取消订阅或连接断开后，服务端移除该订阅并不再向该流投递消息；
  连接关闭时清理该连接上的全部订阅。
- **慢消费者与背压**：T1.5 Q-08 工作默认为有界缓冲满时断开该慢 `Pull` 订阅者，
  不阻塞其他订阅者/发送者；最终流策略见 T1.5 `O-05`。
- **流中途错误**：建立流之后的错误（例如消息过大、内部错误）按 T1.5 Q-08 工作默认
  处理，精确协议语义见 `O-05`。
- **会话失效**：注销、令牌过期或权限变化时立即终止对应流（`S-Q-07`）。

#### 3.6.2 用户发送流（`Push`）

- **独立的个人流**：`Push /rooms/{room_id}/messages` 是**属于该登录用户的发送流**，
  与房间公共 `Pull` 流不是同一条流、也不是同一个资源；一条流只承载一个 `Push`，
  由客户端保证。该流只用于客户端向服务端提交消息，不用于接收公共消息。
- **建立前认证与身份来源**：服务端在读取请求 suffix 流之前认证；接受消息时使用会话
  身份作为 `sender_id`，忽略客户端自带的发送者字段。服务端只接受该用户自己打开的
  `Push` 流，不接受向其他用户的流写入。
- **消息校验**：每条消息需要校验房间存在、文本非空、格式等；冲突/非法/过大等按
  `400 Bad Request` 处理（`S-Q-10`）；逐条错误的精确反馈方式见 T1.5 `O-05/O-06`。
- **服务端盖章与存储**：服务端分配房间内 `seq` 与 `created_at`；已接受消息写入内存
  “数据库”，随后通过公共 `Pull` 流发送给所有订阅者（`S-Q-05`）。并发发送者之间以
  服务端接受顺序为准，不能信任客户端时间戳。
- **回显**：发送者若订阅了该房间的 `Pull` 流，会通过订阅流自然看到自己的消息；`Push`
  流本身不承担公共消息回显（`S-Q-03`）。
- **ring 背压**：客户端向服务端 `Push` 使用类似 `buffex.rs` 的 ring 缓冲并带有
  backpressure；服务端处理不过来时通过背压传导给客户端，而不是无限缓存（`S-Q-04`）。
- **消息长度**：MPTP 中不需要担心消息长度，长内容可以分 chunk 上传；具体 chunk 语义与
  服务端/HTTP 的实现限制自行决定（`S-Q-09`）。
- **推流结束/取消**：客户端正常半关闭或取消 `Push` 流时，服务端停止读取；已经接受的
  消息已进入存储并广播，不回滚（`S-Q-05`）。T1.5 Q-08 工作默认不新增协议级最终回执，
  实际完成/错误语义记录于 `O-06`。
- **会话失效**：注销、令牌过期或权限变化时立即终止对应发送流（`S-Q-07`）。

#### 3.6.3 多用户并发与房间生命周期

- 同一房间：多个用户同时订阅、同时发送；订阅者集合动态变化。
- 多个房间：同一用户同时订阅房间 A、B；A 的消息不能串到 B；B 的流取消不影响 A。
- 房间创建：由登录用户创建；T1.5 Q-01 工作默认创建请求本身不自动保活，创建者需取得
  活跃 `Pull`/`Push` 流才计入参与者。
- **自动关闭**：最后一个聊天参与者离开房间或断线后房间自动关闭。T1.5 Q-01 工作默认
  按已认证用户去重、活跃 `Pull`/`Push` 均计数、关闭删除内存历史。
- 多标签页/多流：一条流只能是一个 `Pull` 或一个 `Push`；T1.5 Q-08 工作默认同一用户
  重复订阅各自独立流，参与者仍按用户去重，实际组织方式见 §3.6.4 与 `O-04`。
- 断线与清理：连接断开后订阅、发送流和缓冲区全部回收，不能留下悬挂订阅或消息积压。

#### 3.6.4 流与订阅的身份语义（特别记录）

> 这是一个特别记录点：流的所有权与订阅者身份必须在场景和框架层明确。

- **一条流只承载一个 `Pull` 或一个 `Push`**：MPTP 语义上不允许一条流混用或既有
  订阅又有发送；客户端负责按语义建立正确的流，服务端按访问方法和流方向处理。
- **公共流不是共享流**：房间公共 `Pull` 流由服务端为每个订阅者组装/broadcast；用户
  `Push` 流属于该用户本人。两者分离，不能把客户端的发送流当成公共订阅流。
- **订阅者身份靠 Cookie/会话认证**：服务端通过 Cookie、session 或对等凭据确认订阅者
  身份；不能只按匿名连接身份区分订阅。
- **重复订阅由服务端组织**：服务端按认证身份管理和组织重复订阅（例如同一用户/多标签页
  重复订阅同一房间）；T1.5 Q-08 工作默认各自独立流、参与者按用户去重，最终策略见
  T1.5 `O-04`，但身份语义与服务端职责必须保留。

### 3.7 端到端场景剧本（验收用草案）

| 编号 | 步骤 | 参与者 | 动作 | 预期结果 |
| --- | --- | --- | --- | --- |
| `S-E2E-01` | 匿名浏览 | 访客 | 列举房间/表情包并下载一个表情包 | 成功；无需登录 |
| `S-E2E-02` | 匿名受限 | 访客 | 尝试上传表情包、拉取房间 `Pull` 流、删除 session、创建房间 | 均返回 401 + 挑战；不产生副作用，不建立流 |
| `S-E2E-03` | 注册登录与登出 | Alice | 注册并登录；错误密码登录；用 `Drop /auth/session` 登出 | 正确登录后持有 Cookie；错误密码 401；登出后 Cookie 失效，后续受保护请求 401 |
| `S-E2E-04` | 房间创建与生命周期 | Alice、Bob | Alice 创建房间；参与/订阅；最后一个参与者离开或断线 | 房间关闭并删除内存历史；参与者按 T1.5 Q-01 的已认证用户去重、活跃 Pull/Push 均计数 |
| `S-E2E-05` | 多房间订阅 | Alice | 同时订阅房间 A、B 的 `Pull` 流 | 两条流各自建立；A/B 消息分别进入对应流 |
| `S-E2E-06` | 多用户广播与回显 | Alice、Bob | 都订阅房间 A；Alice 用自己的 `Push` 流发送 M1；Bob 用自己的 `Push` 流发送 M2 | A 的每个订阅者通过自己的 `Pull` 流收到按服务端顺序排列的 M1、M2；发送者通过自己的订阅流看到回显；B 不收到 |
| `S-E2E-07` | 历史查看 | 晚加入者 Bob | 对 `View /rooms/{room_id}/events`（与 `Pull` 同 resource）携带分页请求头读取分段 | 分段读到历史消息；随后建立 `Pull` 流只接收新消息 |
| `S-E2E-08` | 表情包权限 | Alice、Bob | Alice 上传；Bob 列举/下载；Bob 尝试删除；Alice 删除 | Bob 可列举下载；Bob 删除得到 403；Alice 删除成功 |
| `S-E2E-09` | 取消/断开/房间关闭 | Alice | 取消 B 的订阅；断开连接；最后一个参与者离开 | B 后续消息不到达；服务端清理订阅与缓冲；房间自动关闭 |
| `S-E2E-10` | 会话删除与流终止 | 管理员、Alice | 管理员 `Drop /auth/sessions/{session_id}` 删除 Alice 的 session；Alice 已有流和新请求 | 管理员成功；Alice 的现有流立即终止；后续请求 401 |
| `S-E2E-11` | 会话删除的越权 | Bob、Alice | Bob 尝试删除 Alice 的 session | 403；Alice 的 session 不受影响 |
| `S-E2E-12` | Call 最小场景 | Alice | 登录后通过 `Call` 查询当前用户资料；匿名再调用一次 | 登录调用成功并返回 DTO；匿名 401 + 挑战；资料查询无写副作用 |
| `S-E2E-13` | Head 默认与自省 | 匿名、Alice、管理员 | 对同一资源发送默认 `Head`，再按返回方法集合实际调用 | 不同身份得到对应可用方法集合；不执行业务写路径；实际调用结果与集合一致（步骤 2 临时格式与最小动态范围见 T1.5 Q-06/Q-07） |

### 3.8 状态码与错误语义需求

- 必须覆盖：参数错误/非法输入（400）、未认证（401，带挑战）、已认证但无权限（403）、
  资源不存在（404）、方法不允许（405）等现有 HTTP 风格状态语义。
- 按 2026-12-19 决定（`S-Q-10`）：重复用户名/资源冲突、请求体过大、类型不受支持等
  统一使用 **`400 Bad Request`**；不要求为此新增 409 / 413 / 415 标准状态。
- 流建立之后的错误语义（逐项拒绝、流终止、连接关闭）按 T1.5 Q-08 工作默认运行，
  最终协议语义见 T1.5 `O-05` 与后续设计评审。
- 登录失败、令牌过期、注销后的行为要与 401/403 语义一致；不得把“无权限”误报为
  “未认证”，也不得把登录端点自身纳入认证重试循环。

### 3.9 非功能与范围边界

- 并发：多个用户、多个房间、多个并发流；一个慢订阅者不能阻塞其他订阅者或发送者。
- 背压：客户端 `Push` 采用类似 `buffex.rs` 的 ring + backpressure；服务端 fan-out 的
  慢订阅者/缓冲区 T1.5 Q-08 工作默认为有界缓冲满时断开该订阅者，最终策略步骤 3 再定。
- 消息长度：MPTP 中长内容可以分 chunk 上传，协议层不预设消息长度上限；服务端和 HTTP
  实现的具体限制自行决定。
- 生命周期：订阅建立、取消、连接断开、清理、重复订阅、房间自动关闭都可观察、可测试；
  最后一个参与者离开/断线后房间关闭。
- 顺序与一致：单房间内有序；服务端盖章时间与序号；不要求跨房间分布式一致性。
- 数据：参考实现使用内存“数据库”；持久化与多实例共享状态不在最小场景内。
- 安全：密码不返回、哈希存储；管理员可删除任意 session；凭据只通过受控的 Cookie/头
  传递；日志不泄漏凭据；传输加密/部署安全作为后续问题记录。
- 性能：不先设定固定延迟/吞吐数值；步骤 2 只记录可观察行为和瓶颈现象，除非后续明确
  提出性能门槛。
- 可观测性：至少在演示/测试中能观察订阅建立、消息广播、取消/断开、清理和房间关闭。

### 3.10 已确认决定与剩余待确认问题

**已确认决定（2026-12-19 用户评审）**：

| 原编号 | 决定 |
| --- | --- |
| `S-Q-01` | 房间由登录用户创建；最后一个聊天参与者离开或断线后自动关闭（参与者定义与关闭细节见 T1.5 Q-01） |
| `S-Q-02` | 晚加入者用 `View`（或 HTTP GET 类请求）访问与 `Pull` 相同的 resource，分段查看历史；分页参数机制见 T1.5 Q-02 |
| `S-Q-03` | 发送者 `Push` 流与房间公共 `Pull` 流不是同一条流；回显自然出现在发送者订阅的 `Pull` 流中；服务端将接受消息写入公共流 |
| `S-Q-04` | 客户端 `Push` 使用类似 `buffex.rs` 的 ring 与背压；服务端慢 `Pull` 订阅者与流中错误策略见 T1.5 Q-08 |
| `S-Q-05` | 已接受消息进入内存“数据库”，并通过房间公共 `Pull` 流发送给所有订阅者；流关闭不回滚已接受消息 |
| `S-Q-07` | 是：注销、令牌过期或权限变化立即终止相应现有流 |
| `S-Q-08` | 一条 MPTP 流只承载一个 `Pull` 或一个 `Push`，由客户端保证；服务端通过 Cookie/会话认证订阅者身份并组织重复订阅；特别记录见 §3.6.4，具体策略见 T1.5 Q-08 |
| `S-Q-09` | MPTP 不限制消息长度（可 chunk 上传）；服务端/HTTP 的实现限制自行决定 |
| `S-Q-10` | 冲突、过大、类型不支持等统一 `400 Bad Request` |
| `S-Q-11` | 注册/登录/登出使用简单请求（controller `Post`/`Drop`）；`Call` 的双向流能力不在本 demo，属后期计划；另按 T1.5 Q-05 增加最小 unary `Call` 场景 |

**2026-12-19 T1.5 已确认的步骤 2 工作默认**：Q-01 参与者/历史、Q-02 历史分页请求头、
Q-03 会话寻址、Q-04 SSE `Push` 用最小 WebSocket、Q-05 `Call` 最小操作、Q-06 专用
结构化 `Head` 头、Q-07 最小静态自省、Q-08 其余工作默认。它们不是最终设计，详见
[`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)。

**原待确认问题记录（保留问题原文，最新确认状态以 T1.5 为准）**：

| ID | 待确认问题 | 影响 |
| --- | --- | --- |
| `S-Q-06` | 是否保留“删除他人的表情包返回 403”作为 403 场景？房间是否需要私有/成员制权限？ | 权限模型与 403 验收场景；T1.5 Q-08 已保留 403，房间私有不在最小场景 |
| `S-Q-12` | 房间“参与者”如何定义：按连接、按订阅流还是按登录用户？创建者是否自动成为参与者/拥有者？房间关闭时是否删除/保留历史？ | 房间生命周期、自动关闭、清理与历史语义；T1.5 Q-01 已确认工作默认 |
| `S-Q-13` | 历史分段参数如何进入 MPTP `View` 请求（头、体、路径参数还是其他）？排序/游标/默认页大小？ | `View` 请求形状、协议/框架是否需支持请求参数；T1.5 Q-02 已确认用请求头 |
| `S-Q-14` | 管理员删除任意 session 时如何指定目标 session？在同一 `Drop /auth/session` 端点内按调用者分支，还是分派到不同实现/路由？ | 授权模型、路由/中间件/控制器设计；T1.5 Q-03 已确认按标识的独立端点 |
| `S-Q-15` | 服务端如何组织重复订阅：拒绝第二条、合并、还是去重 fan-out？同用户多连接/多标签页如何计数？ | 订阅身份、连接/流管理、房间参与者计数；T1.5 Q-08 工作默认各自独立流 |
| `S-Q-16` | 服务端向慢 `Pull` 订阅者的 fan-out 背压/缓冲策略；流建立后的逐项错误/流终止语义 | 流生命周期、缓冲区、错误协议是否需要扩展；T1.5 Q-08 工作默认有界缓冲满则断开，最终语义待评审 |
| `S-Q-17` | `Push` 流结束/半关闭时是否需要最终状态/回执？无效消息是跳过、终止流还是通过其他流报告？ | 发送者错误处理、流协议语义；T1.5 Q-08 工作默认无效项终止该流、不新增最终回执 |

### 3.11 留给步骤 2 的 ASP.NET Core 观察点（`S-OBS-*`）

| 编号 | 观察点 | 关注问题 |
| --- | --- | --- |
| `S-OBS-01` | `Drop /auth/session` 与 `Drop /auth/sessions/{id}` 的调用者权限 | ASP.NET Core 是让匿名/普通用户/管理员进入同一个 handler 内分支，还是通过不同端点/动作、`[Authorize]` 策略、资源授权、过滤器或中间件分派？各组件如何取得会话 ID 与调用者身份？ |
| `S-OBS-02` | 同一 resource 的 `View` 历史与 `Pull` 实时流 | HTTP/ASP.NET Core 如何把 GET（分页历史）与 SSE/SignalR/流式响应组织到同一 resource 上？路由/端点元数据如何区分方法、返回类型与流式写入？ |
| `S-OBS-03` | 房间最后一个参与者离开/断线时自动关闭 | ASP.NET Core/SignalR/SSE 如何观察连接断开与订阅消失？由谁维护房间参与者集合、在何处触发关闭与清理？ |
| `S-OBS-04` | 客户端 `Push` 的 ring 背压 | SignalR 客户端到服务端流、SSE 路线的最小 WebSocket、或 Fetch 流式请求方案中，背压发生在哪一层？哪些由服务端框架提供、哪些由应用层 ring 承担？ |
| `S-OBS-05` | 默认 `Head` 与调用者可用方法自省 | ASP.NET Core 的 `HEAD`/OPTIONS、端点元数据、`[Authorize]`/策略与资源授权如何组合成按调用者计算的方法集合？是否需要执行业务动作？无体回复/专用头/状态语义如何表达？ |

## 4. `DESIGN_BLUEPRINT` 提出的需求线索（`B-*`）

> `B-*` 是候选线索，不是最终 `R-*`；T1.2 的应用场景和 T1.3 的合并会决定保留、拆分、
> 改写还是降级。

### 4.1 架构与职责（`B-ARCH-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-ARCH-01` | RPC 通信由协议端、客户端、服务端三方 crate 分工；协议端只承载两端契约，不写传输/UI/服务端状态，不直接依赖 `mptp_serving` / `mptp_smux` | “框架要完成的部分和用户要完成的部分” |
| `B-ARCH-02` | 宏只做形状转换，不内置认证、授权、重试、超时、限流等具体横切策略的概念与执行语义；横切策略由中间件/元数据与客户端策略层承担 | 设计原则第 1 条 |
| `B-ARCH-03` | service trait 只表达 `CALL`（一条 `CALL /<完整前缀>`）；非 Call 访问用 controller 或手写 handler | 设计原则第 2 条 |
| `B-ARCH-04` | 每个 service 一个零大小 marker，携带 `TrRpcInterface::PREFIX`；不引入 interface struct / namespace / service_of | 设计原则第 3 条、协议端宏生成内容 |
| `B-ARCH-05` | 装配期完成：每连接构建一个 router、service 实例每连接一份；router 构建后只读，不支持运行期增删 | 设计原则第 4 条、Router 契约第 5 条 |
| `B-ARCH-06` | 服务端横切策略通过 `TrMiddleware` / `Pipeline` + `EndpointMetadata` 完成；宏生成的 dispatch 不承载业务外策略 | 设计原则第 5 条 |
| `B-ARCH-07` | 宏需要提供“把 controller / API（端点）与某个切面/策略标识关联起来”的最小声明能力（例如属性参数、额外元数据、安装挂载点），但不决定切面的具体实现与语义；具体形状与表达力待确认 | DESIGN_BLUEPRINT 2026-12-19 修订（原用户澄清）；参见 §1.3 |

### 4.2 协议端契约与 Call trait（`B-CALL-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-CALL-01` | service 用 `#[rpc(service = "完整前缀", api = Marker)]` 标注 trait；方法必须 `&self`、无泛型、无默认实现，返回 `impl TrMayCancel<'_, MayCancelOutput = RpcResult<T>>` | “RPC API 描述”要点 |
| `B-CALL-02` | 请求体按参数个数决定形状：0 参 → `()`；1 参 → owned 参数类型；≥2 参 → `__Req_<operation> { f0, f1, ... }`，按位置编码，参数名不进线上契约 | 同上 |
| `B-CALL-03` | 参数必须能转为 owned 载荷；借用参数仅白名单（`&str` / `&[u8]` / `&String` / `&Vec<u8>` / `&Copy` 标量） | 同上 |
| `B-CALL-04` | 业务类型使用 denco `Decode` / `Encode` / `TrHasTypeId` 派生；协议端打开 `rpc_core_v1` 的 `type-id` feature 并直接依赖 `abs_denco` | 同上 |
| `B-CALL-05` | 宏在协议端生成：隐藏关联类型 `__Req_<operation>` / `__Call`、零大小 marker 与 `impl TrRpcInterface`、多参位置结构体、请求枚举 `XxxServiceCall`（变体线上名 = trait 方法名）、每方法 `RpcDataTypeInfo` 常量、方法表、service 级 `RpcServiceInfo` | “宏生成的协议端内容” |
| `B-CALL-06` | 宏生成共享 `ClientProxy` 对每个 service trait 的实现；不生成每 service 的客户端结构体，不引入 `RpcClientInterface` / `type Proxy` / `path()` / `select()` | “宏生成的协议端内容”说明 |
| `B-CALL-07` | 每方法客户端实现构造枚举变体并调用 `call_endpoint_typed_with_headers_async`，路径直接取 marker 的 `PREFIX` | 宏生成的协议端内容 |

### 4.3 客户端（`B-CLIENT-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-CLIENT-01` | 客户端通过 `client.call::<Marker>()` 挂载 service；marker 为零大小类型参数；运行期 `ClientProxy` 应以 `mptp_client::PluggableMptpClient`（内含纯协议 `MptpClient<C>`，组合 Cookie/凭据/尝试策略插件）为实际载体，而不是只持有裸 `MptpClient<C>` | “客户端调用”；DESIGN_BLUEPRINT 2026-12-19 修订（原用户澄清） |
| `B-CLIENT-02` | 调用点只出现业务参数；路径、枚举变体、编解码由宏生成 | 同上 |
| `B-CLIENT-03` | 每个方法返回可取消 future；支持显式 `.may_cancel_with(token)` 与直接 `.await`；所有错误统一为 `RpcResult<T>`，业务/传输/编解码/远端错误按 `RpcError` 变体映射 | 同上 |

### 4.4 服务端 Call 与装配（`B-SERVICE-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-SERVICE-01` | `#[rpc(impl_of(Marker))]` 用于 trait impl；业务 impl 原样保留；宏生成隐藏模块中的 `ServiceDispatcher`（解码请求枚举、按方法取 `RpcDataTypeInfo`、校验请求类型、调用业务实现并写回复/错误状态） | “服务端一侧：实现 Call service” |
| `B-SERVICE-02` | 生成的 `install_into(router, mm_ptr::Shared<Impl>)` 绑定 `Endpoint(PREFIX, MethodSet::CALL, dispatcher)` 并挂 `RpcServiceInfo` 元数据；安装函数消费并返回 router，错误类型为 `InsertError` | 同上、服务端装配；DESIGN_BLUEPRINT 2026-12-19 修订（优先 `mm_ptr::Shared`） |
| `B-SERVICE-03` | 同一 `mm_ptr::Shared<Impl>`（优先替代 `Arc`）被该 service 的所有方法共享；每连接一个 service 实例；trait 方法拿不到 `MptpContext`，连接身份由实例自己持有 | “服务端一侧”要点；DESIGN_BLUEPRINT 2026-12-19 修订（优先 `mm_ptr::Shared`） |
| `B-SERVICE-04` | 业务方法返回的 future 由用户自己提供（如 `ReadyAsync` 或自定义类型） | 同上 |
| `B-SERVICE-05` | 宏的 Call 形态不提供方法级中间件 hook；方法级策略在解码请求前不可见，只能通过 service 级策略、dispatcher hook 或拆分 service 解决 | “能力边界”第 1 条 |

### 4.5 controller 与手写端点（`B-CTRL-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-CTRL-01` | `#[rpc(interface = "前缀")]` 用于固有 impl；每个带 `#[rpc(<访问方法> = "<pattern>")]` 的方法是一个端点，`<pattern>` 是使用 `matchit_route` 模式语言（含参数占位与字面花括号转义）的**相对路由模式**，完整 pattern 为 `interface + "/" + 相对 pattern`；支持 `call`/`view`/`head`/`post`/`drop`/`push`/`pull` | “非 Call 端点：controller”；DESIGN_BLUEPRINT 2026-12-19 修订（原用户澄清） |
| `B-CTRL-02` | 宏为每个端点生成 `TrEndpointHandler` 与 `__rpc_controller_<Self>::install_into`；没有 `#[rpc(...)]` 的方法保留为辅助方法 | 同上 |
| `B-CTRL-03` | unary 端点：`async fn`，返回 `Result<T, E>`，`E: TrReplyError`，支持 0 或 1 个 body 参数；`Head` / `Drop` 不允许回复体，宏只写状态，客户端代理走 `call_endpoint_no_body_async` | 同上 |
| `B-CTRL-04` | controller 生成 `{Self}Rpc<'a, C>` 客户端代理与 `rpc(&client)`，但它生成在服务端 impl 所在隐藏模块，跨 crate 客户端不能直接引用；应使用协议端路径常量 + `call_endpoint_async` | 同上 |
| `B-CTRL-05` | controller 客户端代理只覆盖 1 个 body 参数的 unary 端点；不生成 `Pull` 代理 | “能力边界”第 4 条 |
| `B-CTRL-06` | `Pull` 宏端点：普通 `fn` 返回 `impl TrAsyncIterator`；当前实现路径参数按参数名从 `ctx.route()` 解码，强类型参数绑定目标见 `B-CTRL-09`；宏逐项写后缀流；**不写响应类型头**，类型化 Pull 必须手写 | “非 Call 端点：Pull/Push/Head 与手写逃生口” |
| `B-CTRL-07` | 宏不提供“读请求后缀 + 回复”的流式 `Push` 支持；有限 Push 与需要自定义头/路径参数/无体收尾的 `Head` 用手写 handler | 同上、“能力边界”第 5 条 |
| `B-CTRL-08` | 手写 `TrEndpointHandler` 与宏端点可混挂同一 router；装配者可给端点挂 `RpcDataTypeInfo` 等元数据 | 同上、“服务端装配” |
| `B-CTRL-09` | controller 路由 pattern 捕获的参数应以**强类型**方式绑定/传递给 handler 参数（按参数声明类型解析校验，而不是业务方法自己用 `ctx.route().get` 取字符串）；名称对应规则、与其他参数来源的组合、解析失败的状态码语义待定 | DESIGN_BLUEPRINT 2026-12-19 修订（原用户澄清）；参考 ASP.NET Core 路由模型绑定 / Rust Web 框架 |

### 4.6 router、中间件、元数据与状态（`B-ROUTER-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-ROUTER-01` | 分层 router：每个 router 以自己为根维护根 handler、handler 规则与子 router 规则；父层只知道子 router 挂载前缀，不知道内部规则；子 router 不知道父层绝对前缀 | Router 契约第 1 条 |
| `B-ROUTER-02` | 规则入口：`bind` / `bind_endpoint`（路由模式 pattern + 方法集）、`bind_router(prefix, child)`、方法糖（`.head/.view/.post/.drop/.push/.pull/.call` / `.on`）；同 pattern 可挂不同方法集合的端点；同 pattern 同方法不做冲突检测（先插入者先命中） | 第 2 条 |
| `B-ROUTER-03` | 匹配顺序：本层 handler 规则 → 子 router（按前缀递归）→ 本层根 handler；子 router 未命中返回 `Root`，由顶层 router 根 handler 兜底；路径命中但方法不允许返回 `MethodNotAllowed`，`Allow` 是同一路径所有端点方法集合的并集 | 第 3 条 |
| `B-ROUTER-04` | 模式参数（如 `{name}`）由底层通过 `ctx.route().get(name)` / `get_typed::<T>(name)` 提供；controller 宏的强类型参数绑定见 `B-CTRL-09`；手写 handler 可自行读取并决定状态码；当前没有类型化路径参数 derive / 框架级 400 | 第 4 条；2026-12-19 修订 |
| `B-ROUTER-05` | 匹配契约 `TrRouteMatcher<C, S, R, A>` 与可直接交给 `MptpServlet` 的服务契约 `TrServeHandler<C>` 分离；`RadixRouter` 同时实现两者；没有 `TrRouter` 注册契约、没有运行期增删、没有 `remove_route` | 第 5 条 |
| `B-ROUTER-06` | `RadixRouter::use_middleware(mw)` 按装配顺序执行；`TrMiddleware` 拿到 `&Endpoint`、`&mut MptpContext` 与 `next`，可在 handler 前短路（返回 `Option<Status>`）；`Endpoint::with_metadata::<T>` 挂任意 `'static` 标记，`endpoint.metadata().get::<T>()` 读取 | 第 6 条 |
| `B-ROUTER-07` | 示例的 `TypeCheckMiddleware` 读取 `RpcDataTypeInfo`，在 handler 前拒绝缺失/不匹配的类型头（400 / 406）；Call 端点挂 `RpcServiceInfo`，类型校验由 dispatcher 自己完成 | 第 6 条 |
| `B-ROUTER-08` | `RadixRouter<C, S, R, A>` 可带连接级状态 `S` 与请求级状态 `R`；当前规格只要求默认状态（`S = R = ()`）加“每连接 service 实例持有上下文”的用法 | 第 7 条 |

> 与 `B-ROUTER-04` 的关系：2026-12-19 BLUEPRINT 修订后，controller 路由模式的强类型
> 参数绑定成为目标要求，同时保留手写 handler 通过 `ctx.route().get/get_typed` 自行读取
> 的方式；T1.3 需要把两者合并为明确的最终需求。

### 4.7 类型化流与类型头（`B-STREAM-*`）

| ID | 需求/约束 | 依据 |
| --- | --- | --- |
| `B-STREAM-01` | 类型化 Pull/Push 使用 `RpcDataTypeInfo`（`Body_Type` / `Data_Type_Id` / `Accept` 等）作为端点元信息；服务端中间件在 handler 前校验请求头；客户端用同一份元信息写请求头并校验响应头 | “非 Call 端点：Pull/Push/Head……”元信息说明 |
| `B-STREAM-02` | 宏 Pull 不写响应类型头，类型化校验的 Pull 必须手写（或以手写方式挂元数据配合） | 同上、“能力边界”第 5 条 |
| `B-STREAM-03` | 宏目前没有流式 Push 支持；有限 Push 用手写 handler | 同上 |
| `B-STREAM-04` | Call/Post/Pull/Push 的请求/回复类型信息由协议端提供，服务端与客户端使用同一份类型契约 | “非 Call 端点”元信息说明 |

## 5. 明确的“不属于当前规格 / 当前不支持”（`B-BOUND-*`）

以下内容在 `DESIGN_BLUEPRINT` 的“能力边界”中明确列出。T1.3 要把它们区分为：
**有意排除的设计边界**、**当前实现不足但目标应用需要**、**可在后续重写宏时重新评估**。

| ID | 边界 | 说明 |
| --- | --- | --- |
| `B-BOUND-01` | Call 单端点 | 一个 service 只有一条 `CALL /<前缀>`，没有方法级中间件 hook；方法级策略在解码请求前不可见 |
| `B-BOUND-02` | 解码/校验顺序 | dispatcher 先解码整个请求枚举，再按方法级 `RpcDataTypeInfo` 校验请求头；未知变体在解码阶段返回 400 |
| `B-BOUND-03` | trait / `impl_of` 约束 | trait 方法必须 `&self`、无泛型、无默认实现；借用参数仅白名单；`impl_of` 不支持泛型 impl / impl 级 where；不能覆盖 `__Req_*` / `__Call` |
| `B-BOUND-04` | controller 限制 | 端点支持 0/1 个 body 参数；客户端代理仅 1 个 body 参数；`Pull` 不生成代理；端点不挂 `RpcDataTypeInfo`（不参与类型头中间件）；代理生成在服务端模块，跨 crate 不可用 |
| `B-BOUND-05` | 流限制 | 宏 Pull 不写响应类型头，类型化 Pull 手写；Push 无宏流式支持；HEAD 需要读路径参数/自定义头时手写 |
| `B-BOUND-06` | 客户端代理限制 | 只有 Call 的 `ClientProxy` 与 controller 的 `{Self}Rpc`；没有 Pull/Push 客户端代理 |
| `B-BOUND-07` | 路由限制 | 没有运行期增删、没有 `TrRouter` / 撤销；同 pattern 同方法无冲突检测（先到先得）。路由模式参数的强类型绑定是 controller 宏的目标需求（2026-12-19 修订）；「没有类型化路径参数 derive / 没有框架级 400」仅是当前实现边界 |
| `B-BOUND-08` | 多前缀 | 同一 trait 多前缀（`apis = [...]`）未实现；一个 marker 对应一个 service 前缀 |
| `B-BOUND-09` | 代码生成前置 | 协议 crate 需要 `associated_type_defaults` 与 `impl_trait_in_assoc_type`；`rpc_core_v1` 打开 `type-id`；直接依赖 `abs_denco`；DTO 使用 `Decode`/`Encode`/`TrHasTypeId` 派生；宏生成的 installer 固定使用 `std::alloc::Global` 分配器，共享所有权优先 `mm_ptr::Shared` 替代 `Arc`；当前生成代码仍有 `std` 的 `Arc`/`Vec` 用法，宏重写时核对 |
| `B-BOUND-10` | 自由函数 | `#[rpc(call = "完整/路径")] async fn ...` 为低优先级候选，未纳入当前规格；实测支持不稳定 |
| `B-BOUND-11` | 凭据与策略 | `#[rpc]` 宏不内置认证/授权/重试/超时/cookie 的具体策略；服务端用 `TrMiddleware` + `EndpointMetadata`，客户端由后续策略层承担；当前规格不纳入未提交的 admin 授权改造（`with_headers` / 组元数据 / 中间件鉴权）。宏需要提供端点与切面的关联声明能力，见 `B-ARCH-07`（2026-12-19 修订） |

## 6. 验证基线（`DESIGN_BLUEPRINT` 的验收参考）

- 参考实现：`mptp_im_demo` 的 HEAD（不含其工作区未提交的 admin 授权改造）；其 14 个端到端
  场景覆盖：Call service trait / `impl_of`、controller（View / Post / Drop）、手写
  Head / Pull / Push、可取消慢调用、借用参数、错误映射、类型头校验中间件、混挂装配。
- 修复 `rpc_svc_macro` 后应能重新通过这条基线；`mptp_smux_v1_demo` 也使用 controller /
  Pull / 自由函数，但不是本规格的验收基线。
- `mptp_cs_smoke` 停留在旧的 `service_of` / `RpcRouter` 形状，不再作为参考。
- 说明：`mptp_im_demo` 不在当前 `mptp_rpc` workspace 中，本次 T1.1 未运行它；以上基线
  仅作为 `DESIGN_BLUEPRINT` 明确声明的验收需求记录。

## 7. `DESIGN_BLUEPRINT` 未覆盖、已由 T1.2 展开并待 T1.3 合并的需求

为避免把“BLUEPRINT 没写”误认为“框架不需要”，以下内容作为待补需求线索记录，来源是
目标聊天室应用和既有讨论，而不是 `DESIGN_BLUEPRINT` 本身。它们已在 §3 的 T1.2 场景中
展开为 `S-OP-*` / `S-E2E-*` / `S-Q-*`，T1.3 会进一步合并为 `R-*`：

- 多人同时在线、同一用户并发订阅多个聊天室、一对多广播/fan-out；
- 长连接流的认证与授权：未登录不能拉取、流生命周期内的取消/断开、挑战；
- 注册/登录/登出与 Cookie / AuthChallenge / 401/403 的具体协议与服务端流程；
  `DESIGN_BLUEPRINT` 只引用既有讨论，不展开；
- 表情包的列举、下载、上传（响应式访问）及文件/内容类型语义；
- 连接级与跨连接共享状态（房间 Hub、连接注册表、向特定连接推送）；
- 背压、有界缓冲、慢消费者、消息顺序、历史补发、重连/恢复；
- 可观测性（日志/指标/追踪）、限流/配额、优雅关闭；
- 通过 `rpc_core_v1::ClientPolicy` 与 `mptp_client` 插件体系承载的客户端策略；
- 目标应用所需的 Run/部署/测试基线及端到端验证方式。

> 2026-12-19 起，以下三项已纳入 `DESIGN_BLUEPRINT` 的目标规格（原为用户澄清）：
> 宏的端点-切面关联能力（`B-ARCH-07`）、controller 路由模式的强类型参数绑定
> （`B-CTRL-09`）、高层客户端的插件化载体（`B-CLIENT-01`）；其具体实现语义仍需在
> T1.3/后续设计中确认。

## 8. 下一步

协议架构建模与组件组合参考报告见
[`2026-12-19-1215-rpc-framework-pattern-model.md`](2026-12-19-1215-rpc-framework-pattern-model.md)
（独立报告，仅作来源与模式参考）；T1.3 正式需求清单见
[`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)；
T1.4 能力清单见
[`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)；
T1.5 开放问题与步骤 2 工作默认见
[`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)；
`mptp_absmq` 只保留在可选附录
[`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)。

1. 步骤 1 的 T1.1–T1.5 已产出；等待用户完成最终评审并确认收口。
2. 步骤 2 只在用户确认步骤 1 收口后开始，按 T1.5 已确认的步骤 2 工作默认实现/观察
   ASP.NET Core 参考应用；不改 Rust/C# 实现、不引入外部 MQ/集群。
3. 步骤 3 使用 `R-*` 与 `C-*` 做现状对照；`mptp_absmq` 和平台扩展不进入核心缺口矩阵。

## 9. 执行记录

| 日期 | 基线 commit | 本次范围 | 产出 | 状态 |
| --- | --- | --- | --- | --- |
| 2026-12-19 | `258bec1` | T1.1：从 `DESIGN_BLUEPRINT` 提炼使用者模型与需求线索 | 本文件 | 草案 v0.1，待评审 |
| 2026-12-19 | `6165ce0` | 按用户评审意见修正宏/客户端载体/Shared/controller 路由模式与强类型参数绑定 | 本文件 | 草案 v0.2，待评审 |
| 2026-12-19 | `eb81903` | 新增 T1.2 聊天室应用场景细化（`S-*`/`S-Q-*`）；同步 BLUEPRINT 2026-12-19 修订 | 本文件 | 草案 v0.3，待评审 |
| 2026-12-19 | `396b7a3` | 按用户评审修订 T1.2：session Drop 权限、公共 Pull/个人 Push 分流、房间生命周期、历史 View、ring 背压、状态码 400 | 本文件 | 草案 v0.4，待评审 |
| 2026-12-19 | `649c3e7` | T1.3：合并 `B-*`、T1.2 场景需求及模式报告的隐含服务端自组织需求，形成 `R-*` 清单 | `2026-12-19-1248-rpc-framework-requirements-r.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `d639f72` | T1.3：完成正式 `R-*` 清单（含当时纳入的 `mptp_absmq` 等候选） | `2026-12-19-1248-rpc-framework-requirements-r.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `a969bdf` | T1.4：完成能力清单与通信设施选型 | `2026-12-19-1315-rpc-framework-capabilities.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `0a363ee` | T1.4：补充分层含义与 Rust 协作示例 | `2026-12-19-1315-rpc-framework-capabilities.md` | 草案 v0.2，待评审 |
| 2026-12-19 | `6846ad6` | 记录独立评审报告与下一会话交接提示词 | 评审/交接文档 | 参考 |
| 2026-12-19 | `c23e8b2` | 任务 A：明确核心范围/语义分层，建立 `mptp_absmq` 可选附录 | 总纲、附录 | 已完成 |
| 2026-12-19 | `105586f` | 任务 B：重构 T1.3，补字段/去设计化/收敛 P0/Call-Head-上下文-绑定-响应-客户端 | `2026-12-19-1248-rpc-framework-requirements-r.md` | 草案 v0.2 |
| 2026-12-19 | `96f85dc` | 任务 C：重塑 T1.4，能力细化、示例纠正、Head 自省能力 | `2026-12-19-1315-rpc-framework-capabilities.md` | 草案 v0.3 |
| 2026-12-19 | `570fbcd` | 任务 D：补齐 T1.5 待确认草案 | `2026-12-19-1516-rpc-framework-open-questions.md` | 草案 v0.1，待确认 |
| 2026-12-19 | `fe0341c` | 用户确认 T1.5 工作默认并同步 R/C | 三份需求/能力/问题文档 | 工作假设确认 |
| 2026-12-19 | `fe0341c` | 任务 E：T1.1/T1.2 增加 Call/Head 场景并同步 T1.5 确认结果 | 本文件 | 草案 v0.7 |
