# RPC 框架需求总结（步骤 1 产出）

> 状态：**草案 v0.3（2026-12-19，未定稿）**；当前完成 **T1.1（`DESIGN_BLUEPRINT`
> 需求线索）** 与 **T1.2（聊天室应用场景细化）**，T1.3–T1.5 待后续补充。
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
> 上位计划：[步骤 1 子计划](rpc-framework-requirements-plan-20261219-0934.md)、
> [研究总纲](rpc-framework-study-20261219-0933.md)。
>
> 基线：`mptp_rpc` commit `eb81903`；需求来源
> [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)（2026-12-19 措辞修订）。
> 本文的 `B-*` 从 `DESIGN_BLUEPRINT` 提取，用户评审澄清项已合入 BLUEPRINT 2026-12-19
> 修订；T1.3 会把 `B-*` 与聊天室场景需求（§3）合并、去重并固化为 `R-*`。本文不评估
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
- `Head` 需要“读路径参数 + 自定义响应头 + 无体收尾”时用手写 handler；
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

> 状态：草案（2026-12-19），供 T1.3 合并为 `R-*`。本节使用总纲 §1.3 的术语：
> 异步交流 = `View` / `Post` 等响应式请求-回复；同步交流 = `Pull` / `Push` 实时流；
> 与 Rust/C# 的 `async`/`await` 无关。下文的路径、字段、状态码均为**场景草案**，最终由
> T1.3 与协议 crate 确认；`S-*` 是场景编号，`S-Q-*` 是待确认问题。

### 3.1 范围与前提

- 客户端是浏览器，服务端是聊天/表情包服务；参考实现用 ASP.NET Core，目标框架用 MPTP。
  研究重点是服务端如何接住、分解、组织与应对，浏览器端只做最小验证页面。
- 一个服务实例承载多个公开聊天室；多个用户可以同时在线、并发订阅多个聊天室；用户
  通过推流发送消息。表情包支持列举、下载与上传。
- 最小场景使用内存存储；持久化、集群/水平扩展、生产安全加固、完整 GUI 不在范围内。
- 最小场景**不默认要求**断线续传、历史补发、私聊、管理员后台、消息编辑/删除、搜索；
  这些若需要，作为后续评审项（见 `S-Q-*` 与 §3.10）。

### 3.2 参与者、资源与数据模型（草案）

参与者：匿名访客、已注册未登录用户、已登录用户。没有默认的独立管理员角色；资源归属
权限（例如表情包所有者）在登录用户之间区分。

| 资源/概念 | 关键字段（草案） | 说明 |
| --- | --- | --- |
| 用户 User | `user_id`、`username`、`password_hash`、`created_at` | 密码哈希是参考实现细节；输出不返回密码 |
| 登录凭据 | 会话/令牌、`user_id`、过期信息 | 参考实现用 Cookie 承载（对应 AuthToken Cookie）；浏览器自动携带 |
| 房间 Room | `room_id`、`name`、`description?`、`created_at` | 房间列表可匿名查看；最小场景可由服务端预置 |
| 消息 Message | `room_id`、`seq`、`sender_id`、`text`、`created_at` | `seq` 由服务端按房间单调分配；客户端不能伪造发送者 |
| 表情包 Emoticon | `emoticon_id`、`name`、`owner_id`、`content_type`、`size`、`created_at`、内容字节 | 列表只含元数据；内容通过单独下载操作读取 |
| 订阅 Subscription | 用户/会话、`room_id`、流句柄 | 运行时状态，不持久化；取消/断开后回收 |

> 上述字段是场景语义的最小草案，不等于线上编码格式；具体编码、类型头与版本规则在
> T1.3/协议 crate 阶段确定。

### 3.3 操作清单：异步交流（响应式请求-回复）

| ID | 操作 | 拟用 MPTP 方法与路径（草案） | 访问限制 | 输入 / 输出（草案） | 说明 |
| --- | --- | --- | --- | --- | --- |
| `S-OP-01` | 注册 | `Post /auth/register` | 公共 | 用户名、密码（可选显示名）→ 用户摘要 | 不自动登录；重复用户名需要冲突语义（见 `S-Q-10`） |
| `S-OP-02` | 登录 | `Post /auth/login` | 公共 | 用户名、密码 → 用户摘要（可选） | 成功签发/设置 Cookie；失败返回 401 + 挑战；登录端点本身不触发认证重试 |
| `S-OP-03` | 登出 | `Post /auth/logout`（或 `Drop /auth/session`，待定） | 公共或需登录（待确认） | 清除 Cookie/会话 | 幂等/重复登出的行为待确认 |
| `S-OP-04` | 列举聊天室 | `View /rooms` | 匿名允许 | → 房间元数据列表 | 列表是否分页、是否暴露额外字段待定 |
| `S-OP-05` | 列举表情包 | `View /emoticons` | 匿名允许 | → 表情包元数据列表 | 列表是否分页待定 |
| `S-OP-06` | 下载表情包 | `View /emoticons/{emoticon_id}/content` | 匿名允许 | → 二进制内容 + 内容类型 | 不存在返回 404；`Head /emoticons/{emoticon_id}` 可作为可选元数据操作 |
| `S-OP-07` | 上传表情包 | `Post /emoticons` | **必须登录** | 名称、内容类型、内容字节 → 表情包元数据 | 服务端校验大小/类型；未登录 401 + 挑战 |
| `S-OP-08` | 删除表情包（可选） | `Drop /emoticons/{emoticon_id}` | **必须登录且为所有者** | → 状态 | 非所有者尝试删除应得到 403，用于覆盖“凭据有效但权限不足” |
| `S-OP-09` | 创建房间（可选） | `Post /rooms` | 必须登录（待确认） | 名称/描述 → 房间元数据 | 若不实现，房间由服务端预置；是否需要创建/删除房间见 `S-Q-01` |
| `S-OP-10` | 查询历史消息（可选） | `View /rooms/{room_id}/messages`（待定） | 待确认 | 可能需要 `limit` / `since` 等参数 → 历史消息 | 最小版本可不实现；若实现，参数如何进入 MPTP 请求需设计 |

### 3.4 操作清单：同步交流（实时流）

| ID | 操作 | 拟用 MPTP 方法与路径（草案） | 访问限制 | 流方向与内容 | 说明 |
| --- | --- | --- | --- | --- | --- |
| `S-OP-11` | 订阅聊天室消息 | `Pull /rooms/{room_id}/messages` | **必须登录** | 服务端 → 客户端的回复 suffix 流，逐项发送 `Message` | 一条流对应一个房间；同一用户可同时持有多个房间的流；未登录在建立流前返回 401 + 挑战 |
| `S-OP-12` | 向聊天室发送消息 | `Push /rooms/{room_id}/messages` | **必须登录** | 客户端 → 服务端的请求 suffix 流，逐项发送待发送消息 | 服务端从会话取得发送者身份，校验内容，分配 `seq`/时间并广播；拒绝客户端伪造发送者 |
| `S-OP-13` | 取消订阅/关闭输入流 | 无新请求（关闭/取消对应流） | 与建立流一致 | 关闭 `Pull` 或 `Push` 流 | 服务端必须清理订阅；已接受消息的回滚/语义见 `S-Q-04`、`S-Q-05` |
| `S-OP-14` | 连接断开 | 传输层断开 | — | 该连接上的所有流 | 清理全部订阅；重连需重新建立订阅（恢复/续传见 `S-Q-05`） |

> `Pull` 与 `Push` 共用 `/rooms/{room_id}/messages` 的模式、以不同访问方法区分，是
> 为了检验路由的同一 pattern 多方法集合；路径与是否共用路径最终由 T1.3 确认。

### 3.5 访问控制矩阵（草案）

| 操作/资源 | 匿名访客 | 已登录用户（有权限） | 已登录用户（无权限） | 期望拒绝语义 |
| --- | --- | --- | --- | --- |
| 注册 / 登录 | 允许 | 允许（重新登录） | — | 登录失败返回 401 + 挑战 |
| 浏览房间列表、表情包列表、下载表情包 | 允许 | 允许 | — | 资源不存在 404 |
| 上传表情包 | 拒绝 | 允许 | — | 401 + 挑战（未登录） |
| 删除表情包（可选） | 拒绝 | 所有者允许 | 非所有者拒绝 | 未登录 401；已登录非所有者 403 |
| 拉取房间消息流（`Pull`） | 拒绝 | 允许 | —（最小场景房间公开） | 401 + 挑战；失败时不进入 suffix 流 |
| 向房间发送消息（`Push`） | 拒绝 | 允许 | — | 401 + 挑战；失败时不接受消息 |
| 历史消息（若实现） | 待确认 | 待确认 | 待确认 | 见 `S-Q-02` / `S-Q-06` |

认证约定：

- 未携带、无效或过期的登录凭据按**未认证**处理：401 + 结构化 `AuthChallenge`，由浏览器
  引导重新登录；令牌有效但权限不足返回 403。
- 登录成功后服务端通过 `Set-Cookie` 下发凭据，浏览器在后续请求/流连接中自动携带；
  登出清除凭据。Cookie 的具体属性与过期规则沿用协议/认证草稿。
- 流建立前的认证检查是必须的；流建立后的注销/过期/权限变化是否立即终止流见 `S-Q-07`。

### 3.6 实时流场景细化

#### 3.6.1 订阅（`Pull`）

- **建立前认证**：服务端先验证登录凭据；未通过时返回 401 + 挑战，不能先建立 suffix 流
  再报错。通过后才开始向该流发送房间消息。
- **流粒度**：每个订阅流对应一个房间。同一用户订阅多个房间就是同时持有多条 `Pull`
  流；流之间互不阻塞，取消其中一条不影响其他流（草案默认，待评审）。
- **订阅建立后的语义**：草案默认只推送订阅之后被服务端接受的新消息；晚加入者是否补发
  历史、是否支持 `since`/恢复见 `S-Q-02`。
- **一对多 fan-out**：房间内每条新消息广播给该房间当前所有订阅流；一个订阅者的取消、
  断开或变慢不应影响其他订阅者和发送者。
- **顺序**：每个房间内消息按服务端分配的 `seq` 递增；所有订阅者看到同一相对顺序；
  不同房间之间不承诺全局顺序。
- **发送者回显**：发送者是否能通过自己的 `Pull` 流看到自己的消息、还是通过 `Push` 的
  回执看到，见 `S-Q-03`；不得因为发送者身份而绕开访问控制。
- **取消/断开**：浏览器取消或断开连接后，服务端移除订阅并不再向该流投递消息；
  连接关闭时清理该连接上的全部订阅。
- **慢消费者与背压**：每个订阅流需要有界缓冲；当消费者长期不读时，需要一个明确策略
  （阻塞/丢弃/断开该订阅），且不能无限制积压或拖住其他用户。具体策略见 `S-Q-04`。
- **流中途错误**：建立流之后的错误（例如消息过大、内部错误）如何表达、是该条消息
  被拒绝还是流被终止，见 `S-Q-04`；若 MPTP 现有 suffix 流无法表达逐项错误，需要在
  T1.3 记录为协议/框架问题。

#### 3.6.2 发送（`Push`）

- **建立前认证与身份来源**：服务端在读取请求 suffix 流之前认证；接受消息时使用会话
  身份作为 `sender_id`，忽略客户端自带的发送者字段。
- **消息校验**：每条消息需要校验房间存在、文本非空/长度上限、消息格式等；失败的处理
  方式（跳过、关闭流、通过回复流报告）见 `S-Q-04`。
- **服务端盖章**：服务端分配房间内 `seq` 与 `created_at`；并发发送者之间以服务端接受
  顺序为准，不能信任客户端时间戳。
- **广播**：每条被接受的消息进入房间的 fan-out；广播给 `Pull` 订阅者是否包含发送者、
  与 `Push` 回复的关系见 `S-Q-03`。
- **推流结束/取消**：客户端正常半关闭或取消 `Push` 流时，服务端停止读取；已经接受的
  消息是否已经广播、是否需要回执/最终状态，见 `S-Q-03` 与 `S-Q-05`。
- **背压**：客户端连续推送而服务端处理不过来时，服务端应有明确背压或拒绝语义；
  不能因某个房间的慢订阅者无限阻塞发送流。具体策略见 `S-Q-04`。

#### 3.6.3 多用户并发场景

- 同一房间：多个用户同时订阅、同时发送；订阅者集合动态变化。
- 多个房间：同一用户同时订阅房间 A、B；A 的消息不能串到 B；B 的流取消不影响 A。
- 多标签页/多流：同一用户重复订阅同一房间是否允许、是否去重见 `S-Q-08`。
- 断线与清理：连接断开后订阅、推送流和缓冲区全部回收，不能留下悬挂订阅或消息积压。

### 3.7 端到端场景剧本（验收用草案）

| 编号 | 步骤 | 参与者 | 动作 | 预期结果 |
| --- | --- | --- | --- | --- |
| `S-E2E-01` | 匿名浏览 | 访客 | 列举房间/表情包并下载一个表情包 | 成功；无需登录 |
| `S-E2E-02` | 匿名受限 | 访客 | 尝试上传表情包、尝试拉取房间 `Pull` 流 | 两者均返回 401 + 挑战；不建立消息流、不产生上传 |
| `S-E2E-03` | 注册登录 | Alice、Bob | 注册并登录；错误密码登录 | 正确登录后浏览器持有 Cookie；错误密码返回 401；随后登录成功 |
| `S-E2E-04` | 多房间订阅 | Alice | 同时订阅房间 A、B 的 `Pull` 流 | 两条流均建立；A/B 消息分别进入对应流 |
| `S-E2E-05` | 多用户广播 | Alice、Bob | 都订阅房间 A；Alice 通过 `Push` 发送 M1；Bob 通过 `Push` 发送 M2 | A 的订阅者收到按服务端顺序排列的 M1、M2；B 订阅者不收到；回显规则按 `S-Q-03` 确认 |
| `S-E2E-06` | 表情包权限 | Alice、Bob | Alice 上传表情包；Bob 列举/下载；Bob 尝试删除；Alice 删除 | Bob 可列举下载；Bob 删除得到 403；Alice 删除成功（若保留删除操作） |
| `S-E2E-07` | 取消/断开 | Alice | 取消 B 的订阅；断开连接 | B 后续消息不再到达；服务端清理订阅与缓冲 |
| `S-E2E-08` | 慢消费者/失效会话 | 模拟慢订阅者；登出或令牌过期 | 前台停止读取；注销后访问受保护 API | 慢消费者策略生效且不影响他人；注销后新请求 401；已有流的处置按 `S-Q-07` |

### 3.8 状态码与错误语义需求

- 必须覆盖：参数错误（400）、未认证（401，带挑战）、已认证但无权限（403）、资源不存在
  （404）、方法不允许（405）等现有 HTTP 风格状态语义。
- 场景还可能要求：重复用户名/资源冲突（HTTP 风格的 409）、请求体过大（413）、内容类型
  不受支持（415）等语义。当前 MPTP 的 `Status` 标准常量是否已包含这些值需要核对；缺失时
  在 T1.3 作为“状态码/协议需求”记录，而不是在业务层随意复用错误码。
- 流建立之后的错误语义（逐项拒绝、流终止、连接关闭）必须明确；这是本轮新增的流场景
  重点，见 `S-Q-04`。
- 登录失败、令牌过期、注销后的行为要与 401/403 语义一致；不得把“无权限”误报为
  “未认证”，也不得把登录端点自身纳入认证重试循环。

### 3.9 非功能与范围边界

- 并发：多个用户、多个房间、多个并发流；一个慢订阅者不能阻塞其他订阅者或发送者。
- 生命周期：订阅建立、取消、连接断开、清理、重复订阅的处理必须可观察、可测试。
- 顺序与一致：单房间内有序；服务端盖章时间与序号；不要求跨房间分布式一致性。
- 数据：参考实现可用内存存储；持久化与多实例共享状态不在最小场景内。
- 安全：密码不返回、哈希存储；凭据只通过受控的 Cookie/头传递；日志不泄漏凭据；
  传输加密/部署安全作为后续问题记录，不作为本轮框架语义的唯一依据。
- 性能：不先设定固定延迟/吞吐数值；步骤 2 只记录可观察行为和瓶颈现象，除非后续明确
  提出性能门槛。
- 可观测性：至少在演示/测试中能观察订阅建立、消息广播、取消/断开与清理结果。

### 3.10 草案默认与待确认问题（`S-Q-*`）

当前草案默认（供评审确认，不是最终设计）：

- 房间由服务端预置（创建房间为可选扩展）；
- 每个房间一条 `Pull` 订阅流；多个房间用多条并发流；
- 订阅只推送订阅后的新消息，不默认补发历史；断线后需重新订阅；
- 发送消息由服务端分配 `seq`/时间，fan-out 以房间订阅者为准；
- 浏览器客户端只做最小页面；参考实现可用内存存储。

| ID | 待确认问题 | 影响 |
| --- | --- | --- |
| `S-Q-01` | 房间从何而来：预置、登录用户创建，还是管理员创建？是否需要创建/删除房间？ | 授权矩阵、是否出现 403/资源管理操作 |
| `S-Q-02` | 晚加入者是否需要历史消息？是否支持 `since`/分页/断线续传？ | 历史查询 API、流初始化语义、序号/恢复设计 |
| `S-Q-03` | 发送者的消息如何回显：订阅 fan-out 是否包含发送者？`Push` 是否需要逐条 ack 或最终回执？ | 消息投递语义、客户端确认、重复消息/幂等 |
| `S-Q-04` | `Push` 流中单条消息无效、慢消费者、流中错误时：跳过/终止/报告？背压策略是什么？ | 流错误语义、缓冲/背压设计、是否需要协议扩展 |
| `S-Q-05` | 取消/半关闭 `Push` 流后，已接受消息是否保留？断线重连是否需要恢复订阅或消息？ | 事务/回滚语义、重连策略、流生命周期 |
| `S-Q-06` | 是否保留“删除他人的表情包返回 403”作为 403 场景？房间是否需要私有/成员制权限？ | 权限模型与 403 验收场景 |
| `S-Q-07` | 流建立后用户注销、令牌过期或权限变化，是否立即终止现有流？ | 长连接鉴权、会话回收、流生命周期 |
| `S-Q-08` | 同一用户同一房间是否允许多条订阅/多条 Push 流？多标签页如何去重？ | 订阅键、重复投递、连接/流管理 |
| `S-Q-09` | 消息长度、上传大小/类型、列表分页等具体限制是多少？消息是否可引用表情包？ | 校验策略、状态码、HTTP/MPTP 头/体大小限制 |
| `S-Q-10` | 冲突（如重复用户名）、过大、类型不支持等状态映射到什么 MPTP `Status`？ | 协议状态码是否需要补充、错误语义一致性 |
| `S-Q-11` | 注册/登录/登出在 MPTP 中采用 `Call`、controller 的 `Post`/`Drop`，还是其他组合？ | 端点形状、宏生成与手写 controller 的选择 |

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

1. 请用户评审本文对 `DESIGN_BLUEPRINT` 需求的提取，尤其是 `B-BOUND-*` 中哪些属于
   “保留边界”、哪些属于“目标应用需要补齐”。
2. 请用户评审 §3 的 T1.2 场景，尤其是 `S-Q-01`–`S-Q-11` 中会影响需求的默认选择。
3. T1.3 将 `B-*` 与场景需求（`S-*`）合并为 `R-*` 正式需求清单，补上 MPTP 语义映射、ASP.NET Core
   对照点、验收标准与优先级；T1.4/T1.5 输出框架能力清单与待决问题。

## 9. 执行记录

| 日期 | 基线 commit | 本次范围 | 产出 | 状态 |
| --- | --- | --- | --- | --- |
| 2026-12-19 | `258bec1` | T1.1：从 `DESIGN_BLUEPRINT` 提炼使用者模型与需求线索 | 本文件 | 草案 v0.1，待评审 |
| 2026-12-19 | `6165ce0` | 按用户评审意见修正宏/客户端载体/Shared/controller 路由模式与强类型参数绑定 | 本文件 | 草案 v0.2，待评审 |
| 2026-12-19 | `eb81903` | 新增 T1.2 聊天室应用场景细化（`S-*`/`S-Q-*`）；同步 BLUEPRINT 2026-12-19 修订 | 本文件 | 草案 v0.3，待评审 |
