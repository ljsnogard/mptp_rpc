# 下一会话交接提示词：启动步骤 2（ASP.NET Core 参考框架与源码抽象）

> 状态：**步骤 2 交接提示词（2026-12-19）**，不是设计定稿。
> 基线：提交本提示词时的 HEAD（生成本提示词前为 `5cd6cac`；旧步骤 1 交接已归档到
> [`archived/rpc-framework-next-session-20261219-1450.md`](archived/rpc-framework-next-session-20261219-1450.md)）。
> 开工前必须重新检查 `git status`、当前 HEAD、相关 issue 与 `.NET` 环境。
>
> 本轮目标：**从步骤 1 收口切换到步骤 2 的第一批工作**。不进入步骤 3；不修改 `mptp_rpc`
> 的 Rust 框架实现；不修改 `rpc_svc_macro`；不创建 GitHub issue（用户未授权）。

## 0. 先理解步骤 2 的目的

**步骤 2 不是做一个独立的 IM 应用，而是为 `mptp_rpc` 搭建一个可运行、可观察的
ASP.NET Core 参考框架/探针。**

应用的功能只是载体。这个参考项目要回答的是：如果一个 IM/聊天室应用要用
`mptp_rpc` 实现，**底层框架必须提供哪些组件、调用顺序、生命周期、身份传递、授权切面、
流与背压、错误边界和客户端策略**；这些能力在 ASP.NET Core 中哪些是内建组件、哪些由
框架中间件/过滤器提供、哪些必须由应用自己拼装。

因此：

1. **先理解 `mptp_rpc` 的基础与需求，再写 C# 代码。** 至少先建立对三层角色
   （协议端/服务端/客户端 crate）、`L0–L4` crate 栈、七个语义层、`R-*` 需求、`C-*`
   能力与 T1.5 工作默认的正确理解。禁止先写一个“能跑的聊天室”，再靠事后文档硬补
   框架映射。
2. **代码不是只为了完成 IM 应用。** 每个功能都要留下可观察的框架证据：请求进入哪一层、
   哪个组件短路、身份从哪来、状态属于请求/连接/应用中的哪一级、流如何取消、失败时
   产生什么状态/关闭语义、哪些地方需要手写应用代码。实现时可在代码旁写简短注释，
   但最终必须汇总到 dev-notes 的代码解析文档。
3. **技术路线必须按本文选定的路线执行。** 如果发现某项选定技术在环境中不可行，或在
   ASP.NET Core 中无法表达，先停下来记录证据并向用户确认；不得静默换成另一套路线。
4. **结论回到需求编号。** 每项实现、观察、限制和“隐藏需求”都要尽量关联 `R-*`、`C-*`、
   T1.5 的 Q/O 编号或 `DESIGN_BLUEPRINT` 条目；不要把 ASP.NET Core 的具体类名直接写成
   `mptp_rpc` 的设计结论。

## 1. 必读材料（按顺序）

1. [`dev-notes/README.md`](README.md)：研究索引、当前状态与文件说明；
2. [`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md)：总纲、
   核心范围、语义分层与三阶段计划；
3. [`rpc-framework-study-review-20261219-1654.md`](rpc-framework-study-review-20261219-1654.md)
   与 [`rpc-framework-vision-and-value-20261219-1654.md`](rpc-framework-vision-and-value-20261219-1654.md)：
   最新再评审、非聊天室愿景用例及实施形状评价；
4. [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md)：
   步骤 2 子计划（T2.1–T2.8、技术路线、产出与验收门槛）；
5. [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md)
   （`R-*`）与 [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md)
   （`C-*`）；
6. [`rpc-framework-open-questions-20261219-1516.md`](rpc-framework-open-questions-20261219-1516.md)：
   T1.5 的 Q-01–Q-08 已确认默认、O-01–O-13 观察项与 §6 的 O-10–O-13 实施条件；
7. [`rpc-framework-requirements-20261219-1006.md`](rpc-framework-requirements-20261219-1006.md)
   （T1.1/T1.2 场景）与 [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)
   （目标规格、能力边界与当前框架形状）；
8. 根 [`../README.md`](../README.md) 的 crate 栈 `L0–L4`、`crates/mptp_serving` /
   `crates/rpc_core_v1` / `crates/mptp_smux` / `crates/mptp_wire` / `crates/mptp_msging` /
   `crates/mptp_client` 的当前源码。重点核对：
   - `mptp_serving`：`Endpoint`、`RadixRouter`、`EndpointMetadata`、`TrMiddleware`/`Pipeline`、
     `AuthMiddleware`、`MptpContext`、pending response headers、`HandlerFuture`/
     `TrEndpointHandlerBumpExt` 与流收尾；
   - `rpc_core_v1`：`ClientProxy`、typed unary helper、`open_pull_async`/
     `open_push_async`、类型头与错误映射；
   - `mptp_msging` 七种请求方法糖、`mptp_client` 插件/尝试策略、`mptp_smux` 的请求体/
     suffix 流/取消、`mptp_wire` 的 Cookie/AuthChallenge/头表。

## 2. 当前状态与已确认默认

- 步骤 1 的 T1.1–T1.5 已完成；再评审判定步骤 1 达到收口标准，轻量问题已修复；用户
  已指示推进步骤 2。仍不得回改步骤 1 的设计，除非步骤 2 发现必须回流的问题。
- T1.5 Q-01–Q-08 是**步骤 2 工作默认，不是最终设计**：
  - **Q-01**：房间参与者按已认证用户去重；活跃 `Pull`/`Push` 均计数；创建请求不自动
    保活；关闭时删除房间与内存历史；
  - **Q-02**：历史分页参数通过**请求头**承载；同一 resource 仍用 `View`，不因分页带
    请求体；头名/schema 在步骤 2 确定并记录，最终协议语义待评审；
  - **Q-03**：本人登出用 `Drop /auth/session`，按标识删除目标会话用
    `Drop /auth/sessions/{id}`；按“调用者 + 操作 + 资源”做资源授权；
  - **Q-04**：SSE 承担服务端到客户端订阅；SSE 路线的 `Push` 对照用**最小 WebSocket**；
  - **Q-05**：`Call` 最小场景为“当前用户资料查询”；不得假设需要 `Call` 双向流；
  - **Q-06**：默认 `Head` 暂用**专用结构化响应头**表达调用者可用方法集合，不返回体；
    头键、schema、状态语义待设计评审；
  - **Q-07**：`Head` 自省先只做端点方法集合 + 调用者身份/角色 + 端点级策略的静态过滤；
    资源级自省后续再定；
  - **Q-08**：保留删除表情包/403；重复订阅各自独立；慢消费者有界缓冲满则断开该订阅者；
    无效 `Push` 项终止该流、不新增最终回执协议；房间私有/成员权限不在最小场景。
- O-01–O-13 是要在步骤 2 观察、步骤 3 判定的问题，不提前写成结论。尤其关注：
  - **O-10**：请求级认证身份如何从 ASP.NET Core 的 `HttpContext.User`/作用域/动作调用
    到达业务动作；对照 `Call` trait 拿不到 `MptpContext` 与每连接 service 的张力；
  - **O-11**：默认 `Head` 如何枚举路径下全部候选端点/元数据，并在不执行业务动作的前提下
    复用授权策略；
  - **O-12**：请求头分页如何绑定为强类型 handler 参数，而不是业务手写遍历头表；
  - **O-13**：插件客户端与 typed `Call`/`Pull`/`Push` 的运行期接缝（主要供步骤 3
    对照；步骤 2 记录浏览器端与服务端的策略边界）。
- `mptp_absmq` / Iggy/Kafka / 多实例协调不在步骤 2 技术路线内；不要引入外部 MQ 或集群。

## 3. 锁定的技术路线

以下路线是步骤 1/步骤 2 已确认的方向，**必须按此实现，不能为了省事替换**：

| 维度 | 锁定选择 |
| --- | --- |
| 客户端 | **浏览器** + 最小 HTML/JS 页面；不追求完整 GUI，不用前端框架替代 |
| 服务端 | **ASP.NET Core / Kestrel**，MVC Controller + 特性路由（`[HttpGet]`/`[HttpPost]`/`[HttpDelete]`/`[Authorize]` 等） |
| 实时路线 A | **SignalR Hub**：服务端到客户端流、客户端到服务端流、分组/连接生命周期 |
| 实时路线 B | **SSE**（`text/event-stream`）做服务端到客户端订阅；`Push` 对照用**最小 WebSocket** |
| 认证 | **只用 Cookie 认证** + 自定义内存用户/会话存储；不引入 ASP.NET Core Identity |
| 授权/切面 | `[Authorize]`/`[AllowAnonymous]`/策略/角色/声明，必要时自定义特性或过滤器；对照端点元数据与中间件短路 |
| 存储 | 内存用户、房间、消息、表情包元数据与内容；不引入数据库 |
| 客户端验证 | 浏览器最小页面 + 自动化测试；不额外创建 C# 控制台客户端 |
| 源码阅读 | 按 T2.8 最小清单阅读 ASP.NET Core 源码并抽象原理（路由/端点、认证/授权、MVC Invoker/过滤器、SignalR、SSE、Channel/背压、DI/生命周期） |

环境条件（2026-12-19 已检查，执行时再次确认并记录）：

- `dotnet --info` 显示 .NET SDK `10.0.404`，ASP.NET Core runtime `10.0.15`（另有 `10.0.12`）；
- 参考项目必须新建到 **`mptp_rpc/external/aspnetcore-chat/`**（当前 `external/` 尚不存在）；
- 配置并忽略 `bin/`、`obj/` 等构建产物，不提交构建产物、临时文件或对端工程。

若环境缺少 .NET SDK，或在执行中确认某条选定路线无法实现，必须先停下来向用户说明
具体证据，询问是否更换环境/使用容器/调整范围；**不得静默改路线**。

## 4. 步骤 2 的执行顺序与必须覆盖项

严格按步骤 2 子计划的 T2.1–T2.8 推进；每个小批次完成后提交，不要等到全部完成才提交。
开工的第一个提交应包含简短的阅读摘要/探针清单（可写入步骤 2 计划执行记录或独立小文档），
证明已把 `R-*`/`C-*`/T1.5 默认与下面要建的组件对应起来。

### T2.1 环境与项目

- 运行 `dotnet --info` 并记录；建立 Web 项目、测试项目和浏览器演示页面；记录包版本；
- 目录结构、运行命令和忽略规则先写进项目 README，确保后续可复现。

### T2.2 领域模型与内存存储

- 用户、会话、房间、消息、表情包及其并发访问；服务端生成 `seq`/时间、发送者身份；
- 按 Q-01 实现房间参与者与关闭清理；按 Q-08 记录重复订阅、慢消费者、无效 Push 的
  可观察行为；
- 这些状态为什么放在应用层、哪些部分希望由 `mptp_rpc` 框架承担，必须记录，不要只写
  业务代码。

### T2.3 认证与授权

- 注册/登录/登出；Cookie 签发/清除；未认证 401 + 挑战，凭据有效但无权限 403；
- 匿名可列举/下载表情包，上传/拉取房间流需要登录；管理员目标会话使用 Q-03 路径；
- 记录 `[Authorize]`、策略、资源授权、过滤器和中间件各自负责哪一段；
- 重点观察 `HttpContext.User`、DI 作用域、动作参数/过滤器如何把**请求级身份**交给
  业务动作（O-10），以及会话切换/撤销后的行为。

### T2.4 异步资源端点（响应式请求-回复）

- 注册、登录、登出、列举房间/表情包、下载、上传、创建/删除房间/表情包、历史分页；
- **当前用户资料查询的 `Call` 最小场景**（Q-05）：用 ASP.NET Core 的等价端点/动作
  验证身份、DTO 往返、错误与未认证，并记录与 `Call` service trait/每连接实例的差异；
- **默认 `Head` 与调用者方法自省**（Q-06/Q-07）：至少对一个资源分别用匿名/登录/管理员
  请求，实现一个临时的专用结构化响应头、无回复体、最小静态自省；记录能否枚举候选
  端点/元数据、如何调用授权而不执行业务动作，以及最终格式/状态语义待评审的点；
- 历史 `View` 按 Q-02 用请求头携带分页参数，不引入 query string 作为 MPTP 协议前提；
- 错误语义覆盖 400/401/403/404/405、无体 `Head`/`Drop`、上传大小/类型限制。

### T2.5 实时流（SignalR、SSE、WebSocket）与广播

- SignalR 与 SSE **都实现**；SSE 的 `Push` 对照按 Q-04 用最小 WebSocket；
- 订阅多个房间、用户个人 `Push` 流、一对多 fan-out、发送者回显、历史读取与实时流分离；
- 流建立前认证、注销/会话撤销终止现有流、断开清理、慢消费者与有界缓冲、取消传播；
- 记录 SignalR 流/组、SSE 响应流、WebSocket、`Channel<T>`/`IAsyncEnumerable` 每个组件
  实际承担什么、哪些不是端到端背压、哪些是应用层拼装；注意 SignalR 组不是安全边界。

### T2.6 浏览器客户端与端到端验证

- 最小浏览器页面覆盖：注册、登录、401 挑战后再登录、匿名下载、登录上传、多房间订阅、
  发送与 fan-out、取消/断开、`Call` 资料查询、默认 `Head` 自省；SignalR 与 SSE 两条
  路线都有入口；
- 测试尽量用真实 Kestrel 端口而不是只做进程内模拟；每个测试/用例标注关联的 `R-*`；
- 测试应能暴露失败路径、权限区分、连接断开、取消/背压和生命周期清理，而不只是 happy
  path。

### T2.7 组件协作调研与代码解析

必须输出一份（或按内容分成两份）dev-notes 文档，建议命名
`rpc-framework-aspnetcore-2026MMDD-hhmm.md`，至少包含：

1. **需求对照**：`R-*` / `C-*` → ASP.NET Core 组件/API → 参考应用代码位置 → 运行观察；
2. **请求管线**：宿主 → 路由 → Endpoint/元数据 → 中间件 → 认证 → 授权 → 过滤器/模型
   绑定 → Controller 动作 → 响应格式化/收尾；
3. **实时管线**：SignalR 与 SSE 分别描述连接建立、认证、订阅、广播、流取消、断开和清理；
   WebSocket Push 对照单独说明；
4. **上传/下载/响应头**：模型绑定、`IFormFile`/流式响应、内容类型、`Set-Cookie`/pending
   headers；
5. **身份与自省**：`Call` 当前用户资料如何拿到身份；默认 `Head` 如何计算候选方法集，
   `EndpointDataSource`/`IAuthorizationService` 工作方式；
6. **源码原理抽象**：按 T2.8 最小清单记录解决的问题、顺序/不变量、失败与取消路径、
   状态归属，以及可借鉴/应避免的 Rust 实现要点；
7. **隐藏需求**：从参考应用反推 `mptp_rpc` 可能缺少或需要显式提供的框架机制，并关联
   T1.5 O-01–O-13 与 `C-*`；不得直接把 ASP.NET Core 类名当成最终设计；
8. **未实现/不适用**：逐条说明原因和证据，不能用“没时间”代替。

代码解析文档必须来自**实际代码和运行观察**；只写 ASP.NET Core 文档摘要或泛泛对应表不算
完成。每个关键设计选择至少回答：“哪个组件做、谁拥有状态、顺序是什么、失败/取消如何
收尾、`mptp_rpc` 需要什么、参考应用自己承担了什么”。

### T2.8 源码阅读

按步骤 2 子计划的最小必读清单（路由/端点的 `EndpointRoutingMiddleware`/
`EndpointMiddleware`/`EndpointDataSource`，认证/授权的 `AuthenticationMiddleware`/
`AuthorizationMiddleware`/`IAuthorizationService`，MVC `ControllerActionInvoker`/
`ResourceInvoker`/过滤器管线，SignalR `HubDispatcher`/`HubLifetimeManager`，SSE/响应流、
`Channel<T>`、DI 生命周期等）阅读当前实际 .NET 版本的源码并记录原理抽象。按实际版本
核对类型名；找不到或类型改名时记录替代证据。

## 5. 步骤 2 的产出与验收门槛

产出：

1. 可运行的 ASP.NET Core 参考应用（含浏览器页面/自动化测试）位于
   `mptp_rpc/external/aspnetcore-chat/`；
2. 应用 README（运行命令、演示步骤、账号、端点/流、已知限制、版本与包版本）；
3. dev-notes 中的组件协作/代码解析/源码原理文档；
4. `R-*`/`C-*` 覆盖表（已实现/部分/不适用及原因）；
5. 可观察的 T1.5 O-01–O-13 记录与从应用反推的隐藏需求清单；
6. 更新步骤 2/总纲/README 的状态与执行记录，按小批次提交。

验收门槛（在步骤 2 计划基础上强化）：

- 按 README 命令可以启动应用并完成演示；项目位于 `external/` 且纳入仓库，构建产物忽略；
- 注册/登录、401 挑战、匿名下载与登录上传的权限差异、未登录不能拉取房间流、多房间并发
  订阅、推送发送、一对多广播、取消/断开、`Call` 资料查询、默认 `Head` 自省均有可运行
  证据；
- SignalR 与 SSE 两条路线都有可运行证据；SSE 路线的 `Push` 按选定最小 WebSocket 对照；
- 认证只用 Cookie，能展示注解/元数据/策略/过滤器如何表达认证与授权切面；
- 每条 `R-*` 有实现与验证记录，或明确标注“未实现/不适用”及原因；
- `C-*`、T1.5 默认和 O-01–O-13 有对应观察或明确说明；结论不越过步骤 2 的观察范围；
- 关键 ASP.NET Core 源码阅读完成，并产出可迁移的原理抽象；
- 不把参考应用的业务实现误写成 `mptp_rpc` 必须内置的组件；
- 不修改 `mptp_rpc` 的 Rust 实现，不修改 `rpc_svc_macro`，不创建 GitHub issue；
- 代码解析文档能解释“完成这个 IM 应用需要哪些框架能力和隐藏需求”，而不是只描述
  一个能聊天的程序。

## 6. 工作方式

- 每个会话开始先 `git status`；有未提交变更先处理，不要覆盖用户工作；
- 先读本提示词、总纲、最新评审/愿景、步骤 2 子计划、`R-*`/`C-*`/T1.5，再动代码；
- 一次提交只做一件连贯的事；参考应用代码、测试、dev-notes 文档分别提交；
- 不要运行全仓 `cargo fmt`，不修改 Rust crate；C# 代码按项目习惯格式化；
- 如发现需求遗漏、技术路线不可行或必须改变步骤 1 的默认，先记录证据并向用户确认，
  回到对应文档修订，不要静默改设计；
- 执行环境已具备 .NET SDK（2026-12-19 检查为 `10.0.404`；执行时再核对并记录）；
- 本阶段不设时间盒，按用户评审迭代；如果会话结束仍有未完成项，补充新的交接提示词，
  写明已完成/未完成、证据路径、下一步任务和基线 commit。

## 7. 建议的开工顺序

1. 阅读材料并写出简短阅读摘要/探针清单（先证明理解 `mptp_rpc` 基础与需求）；
2. 初始化 `external/aspnetcore-chat/`、记录版本、建立测试与浏览器入口骨架；
3. 域模型/内存存储 + 房间生命周期；
4. Cookie 认证、授权、资源授权与请求级身份观察；
5. 异步资源端点、`Call` 资料查询、默认 `Head` 自省、历史分页头；
6. SignalR、SSE、最小 WebSocket Push、取消/背压；
7. 浏览器/真实端口端到端测试；
8. 源码阅读、组件协作与代码解析文档、R/C 覆盖表、状态与执行记录；
9. 提交小批次并更新下一会话交接。
