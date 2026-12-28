# 下一会话交接提示词：重写面向 Rust 实现的 ASP.NET Core 代码拆解文档

> 状态补充（2026-12-23）：本提示词已由
> [`2026-12-23-0115-rpc-framework-next-session.md`](2026-12-23-0115-rpc-framework-next-session.md)
> 取代，保留作历史参考。
>
> 状态：**步骤 2 文档重写交接（2026-12-19）**。本提示词取代同名文件的旧内容
> （旧内容是步骤 2 产出评审清单，已不再适用）。
>
> 基线：用户于 2026-12-19 整理归档后的 HEAD `a856a92`（`archive expired notes`）；
> 开工前必须重新检查 `git status`、当前 HEAD、相关 issue（至少 #12、#14）与 dev-notes
> 实际路径。用户可能继续归档/移动 dev-notes；不得覆盖或恢复用户未提交的整理。
>
> 本轮目标：**只撰写新的“代码拆解”dev-note**，直接服务于 `mptp_rpc` 的 Rust 实现设计。
> 不实现框架、不修改 Rust 代码、不修改 `rpc_svc_macro`、不新建 GitHub issue、不改变步骤 1
> 已确认的默认与协议语义；如发现必须变更或遗漏，先记录证据并向用户确认。

## 0. 用户反馈与判断标准（最高优先级）

上一轮步骤 2 的拆解文档方向偏离：大量篇幅在写“做了什么/产出什么”、T2.x 执行记录、
测试数量、浏览器冒烟、实现与验证过程，以及 SignalR/SSE/WebSocket 断流/背压等具体实现细节。
这些**工作报告式内容没有价值**，不能继续沿用为新文档的模板。上一版中仍有少量分析值得保留
（见 §4），但必须重新筛选和改写，不能原样搬运。

新文档必须严格围绕以下三个方向（用户原话的要点）：

1. **聊天室应用实际调用了哪些 ASP.NET Core 提供的功能/源码**：这些调用分别解决什么通用问题；
   结合 MPTP 协议，`mptp_rpc` 应该学习什么、补齐哪些功能；
2. **ASP.NET Core 是如何把这些功能组合成一个应用的**：`mptp_rpc` 要如何提供这层“胶水/黏合剂”，
   哪些应由框架核心提供、哪些由宏生成、哪些让用户自己敲代码；
3. **提取框架的核心作用代码**：具体的 SignalR/SSE 断流处理、传输细节、慢消费者实现等
   不一定由框架负责，也**不是本文重点**；只保留能说明“什么是框架通用职责、什么是应用/传输
   实现”的必要证据。重点放在聊天室应用**实际调用到的 ASP.NET Core 源码入口与机制**上。

判断每段内容是否有价值的标准：它是否帮助下一步写 `mptp_rpc` 的 Rust 代码——即能回答
“需要什么框架能力、当前 Rust 侧有什么/缺什么、应该由哪一层提供、如何组合”。只描述
ASP.NET Core 自身实现细节、组件百科、API 用法或本轮工作过程的内容应删除或压缩为极短证据。

## 1. 必读材料（按需读，目标是回答上面的问题）

1. 本提示词；[`README.md`](README.md)（issue 索引、当前状态、文件入口）；
2. [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)：范围、术语、
   语义分层与阶段边界；
3. [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)（`R-*`）、
   [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)（`C-*`）、
   [`2026-12-19-1516-rpc-framework-open-questions.md`](archived/2026-12-19-1516-rpc-framework-open-questions.md)（T1.5，
   重点 Q-01–Q-08 工作默认与 O-10–O-13）；
4. [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)：协议端/服务端/客户端三方分工、`Call`/controller/
   手写 handler 的目标形状、router 与元数据契约、能力边界；
5. 参考应用：[`../external/aspnetcore-chat/README.md`](../external/aspnetcore-chat/README.md) 与源码
   `../external/aspnetcore-chat/src/AspNetCoreChat/`、`wwwroot/`。**以实际代码中的调用点为准**，
   不要从 ASP.NET Core 教程倒推应用用了什么；
6. 上一版步骤 2 文档（仅作为“可保留分析的来源”，不是写作模板）：
   [`2026-12-19-1830-rpc-framework-aspnetcore.md`](2026-12-19-1830-rpc-framework-aspnetcore.md)、
   [`2026-12-19-1830-rpc-framework-aspnetcore-source.md`](2026-12-19-1830-rpc-framework-aspnetcore-source.md)。
   其中的源码路径/行号可辅助定位，但应按本次问题重新核对；
7. 当前 Rust 源码（用实际符号与代码作证据，不凭旧文档印象）：
   `crates/mptp_serving`（`Endpoint`、`EndpointMetadata`、`RadixRouter`、`TrMiddleware`/`Pipeline`、
   `MptpContext`、`TrEndpointHandler`、`auth`）、`crates/rpc_core_v1`（`ClientProxy`、typed unary、
   `open_pull_async`/`open_push_async`、类型头/错误映射）、`crates/mptp_msging`、`crates/mptp_client`、
   `crates/mptp_smux`、`crates/mptp_wire`、`crates/abs_mptp`、`crates/abs_rpc_serv`；
   `rpc_svc_macro` 当前不在 workspace，只能按 `DESIGN_BLUEPRINT` 的目标形状分析宏的职责，
   不要把它当作已完成或可测试的现状；
8. 相关 ASP.NET Core 源码：按本次实际调用点追入口和核心路径，版本以当前执行环境的
   ASP.NET Core `10.0.15` 为准；上一版源码文档中的文件/行号可用于定位。**不要展开 T2.8 的
   所有内部细节，更不要花篇幅讲 SignalR/SSE/WebSocket 的传输、断流、背压实现。**
9. 执行前核对 issue 状态（至少 #12、#14）。上一版/旧步骤 2 计划与旧交接已由用户归档到
   `archived/`；如 `dev-notes/README.md` 等仍有旧路径链接，先核对实际文件位置，只做必要的
   文档链接修正，不要移动/还原归档文件。

## 2. 交付物

- **新建一篇代码拆解 dev-note**，建议命名
  `rpc-framework-aspnetcore-code-decomposition-<YYYYMMDD-hhmm>.md`（按 dev-notes 实际命名规范；
  会话开始时取真实时间）。不要直接覆盖上一版主文档/源码文档；旧文档先保留作为历史参考，
  后续是否归档由用户评审决定。
- 新文档必须是一篇直接面向 `mptp_rpc` Rust 实现的**代码拆解**，不是工作总结、测试报告、
  浏览器验证报告、ASP.NET Core 教程或组件流水账。
- 完成后最小同步 `dev-notes/README.md` 与相关状态/交叉链接；如果旧文档仍保留，在其顶部或
  索引中加一句“方向已调整，新分析见新文档”，不要复制新文档内容。
- 结论要能直接供步骤 3 与 Rust 设计使用，但**不要把步骤 3 的最终缺口判定提前写死**；
  需要定稿的设计决定仍按项目纪律先获得用户确认。

## 3. 新文档必须回答和包含的内容

### 3.1 聊天室应用实际使用的 ASP.NET Core 调用面与框架源码入口

- 扫描参考应用源码，列出实际用到的 ASP.NET Core 调用/API/特性/基类/扩展点，例如（以代码为准，
  不是穷举清单）：`WebApplication.CreateBuilder`、`IServiceCollection`/`Configure<TOptions>`、
  `AddControllers`、`AddAuthentication`/`AddCookie`、`AddAuthorization`/`AddPolicy`、`AddSignalR`、
  `UseRouting`/`UseAuthentication`/`UseAuthorization`/`UseWebSockets`、`MapControllers`/`MapHub`/
  `MapMethods`、`[ApiController]`、`[Authorize]`/`[AllowAnonymous]`、`ControllerBase`/`IActionResult`、
  `HttpContext.User`/`RequestServices`、`IFormFile`/`[FromForm]`、`EndpointDataSource`、
  `EndpointMetadata`、`IAuthorizationService`/`IAuthorizationHandler`、`IHostedService`/
  `BackgroundService`、`Channel<T>`、`IAsyncEnumerable<T>`、内建 `Results.ServerSentEvents` 等。
- 对每一项回答：**聊天室应用为什么调用它／它解决的通用问题是什么／参考应用的具体调用点／
  该调用最终进入的 ASP.NET Core 源码入口（实际版本路径与行号）／换成 MPTP 语义后对应什么／
  `mptp_rpc` 目前由哪个 crate/符号承担或缺失／归属建议（框架核心／框架扩展／宏生成／用户代码／
  不适用）**。
- 重点跟踪“调用点到框架源码入口”的真实链路，而不是按 ASP.NET Core 组件目录做百科。例如：
  `AddControllers`/`MapControllers` 与 `ControllerActionEndpointDataSource`、`EndpointRoutingMiddleware`、
  `EndpointMiddleware`、`ControllerActionInvoker` 的关系；`UseAuthentication`/`AddCookie` 到
  `AuthenticationMiddleware`、`CookieAuthenticationHandler` 的关系；`AddAuthorization`/`[Authorize]`
  到 `AuthorizationMiddleware`、`IAuthorizationService`、`IPolicyEvaluator` 的关系；请求作用域与
  `HttpContext.User` 的传递；模型绑定/验证与 `ModelStateInvalidFilter` 的顺序。**只保留能说明
  框架核心职责的源码细节。**
- 明确区分：
  - ASP.NET Core **内建机制**（框架核心作用代码）；
  - 参考应用**自己拼装**的部分（如业务房间/参与者/历史、应用策略、具体传输/事件格式）；
  - ASP.NET Core 有内建能力但本应用**没有使用或只部分使用**的部分；
  - 哪些机制**不应照搬**到 `mptp_rpc`（ASP.NET Core 特有实现细节/类名/传输假设）。

### 3.2 ASP.NET Core 如何组合成一个应用，以及 `mptp_rpc` 的胶水层

这一部分是重点，必须单独深入：

- 总结 ASP.NET Core 的应用组合方式：宿主/Builder、DI 容器与生命周期（singleton/scoped/
  transient、请求作用域、连接级状态）、配置/Options、中间件管线顺序与短路、Endpoint/元数据、
  Authentication scheme 与 Authorization policy、Controller/ApplicationPart 发现、filters、
  Hosted Service、日志/配置、静态资源/端点映射、Hub/Minimal API 注册等。
- 将这些机制对应到聊天室应用的“框架黏合剂”需求，并与 `mptp_rpc` 现有装配形状对照：
  `RadixRouter::new`/`bind_endpoint`/`use_middleware`、`Endpoint::with_metadata`、每连接 router/
  service、`TrMiddleware`/`EndpointMetadata`、`S`/`R` 状态、宏 `install_into`、`Pipeline` 顺序等。
- 回答“**胶水由谁编写**”：
  - 哪些应由 `mptp_rpc` 框架核心提供（运行时/库 API、注册/装配抽象、状态与作用域机制）；
  - 哪些适合由 `#[rpc]` 等宏生成（声明与展开形状，例如路由/访问方法、元数据/策略关联、
    参数来源、install 函数、service/controller 登记等）；
  - 哪些必须由应用代码显式提供（业务共享状态、策略实现、具体 handler、传输/部署选择等）；
  - 哪些属于可选扩展而不是核心承诺。
- 对每一项给出候选方案、取舍、宏与手写代码的边界风险，以及需要用户确认的问题；**不要在没有
  用户确认的情况下把候选写成定稿，也不要在这一轮修改 Rust 公开 API**。
- 特别关注应用级组合缺口：如果用户只写 service/controller 实现，`mptp_rpc` 是否缺少类似
  “应用构造—注册—运行”的通用装配入口？现有 `install_into` 模式能否承载依赖/状态/顺序？
  DI 式的构造方式在 Rust 显式所有权/allocator/`no_std` 约束下应换成什么形态（用户传共享句柄、
  builder、宏生成、其他）？把证据和选项写清楚，不要默认引入完整 DI 容器。

### 3.3 框架核心职责与 MPTP/Rust 对应关系

至少覆盖下列关注点（按输入实际调用的机制取舍；每个都要回答“解决什么问题 → 顺序/不变量 →
失败/取消/清理的抽象语义 → 状态归属 → 框架/应用分工 → `mptp_rpc` 现状与最小候选补充”）：

1. **端点路由、方法匹配与元数据**：路径/方法集合、405 与方法并集、Endpoint 元数据如何被
   中间件/授权/自省消费；MPTP 七种访问方法与 `RadixRouter`/`EndpointMetadata` 的对应；
2. **请求管线与中间件/过滤器**：固定顺序、短路、后置收尾、metadata 驱动策略；哪些是框架核心，
   哪些是 ASP.NET Core 特有过滤器/MVC 形状，`TrMiddleware`/`Pipeline` 已覆盖/缺口；
3. **认证、授权与挑战**：每请求身份（`HttpContext.User`）、Cookie/挑战、端点级策略与资源级
   授权、`IAuthorizationService`/handler 的复用；对应 MPTP `AuthChallenge`、`RequireAuth`、资源
   授权与默认 `Head` 的授权过滤；注意区分“框架提供机制”和“应用定义策略/处理器”；
4. **请求级身份/上下文/状态注入**：请求作用域 DI 与 `HttpContext.User` 如何到达 Controller/Call
   等价动作；SignalR/Hub 的连接级与调用级状态；对照 `Call` 每连接 service、`MptpContext`、
   `R-CTX-01`/O-10 的结构张力，列出候选注入形状（不拍板）；
5. **请求绑定、验证、错误与响应边界**：路由/头/Cookie/表单/上传/JSON 的绑定、`ModelState`
   与 400、异常到状态码、`IActionResult`/无体/响应头/Set-Cookie 的收尾；对应 MPTP 强类型参数、
   分页头绑定、`R-RESP-*`/`R-BIND-*`/`C-BIND-*`；指出哪些由框架承担、哪些由宏、哪些由应用；
6. **端点自省与默认 Head**：`EndpointDataSource` 的候选枚举、元数据读取、`IAuthorizationService`
   无副作用授权评估是否足够；路由“单端点匹配”与“按路径查候选端点/方法/元数据”的差距；
   对应 `R-API-05`/`C-ROUTE-03`/O-11/O-07；只讨论通用机制，不展开具体头格式定稿；
7. **长生命周期流与会话/连接归属（抽象层）**：只提取通用契约，例如流/连接/会话的生命周期
   所有权、取消传播、状态注入、结束/错误边界、应用注册表 vs 框架钩子。**不要以 SignalR/SSE/
   WebSocket 的断流、背压、传输实现或具体事件格式为主体**；SPSC/Channel 等只作为应用/传输
   证据，不要自动升级为框架核心；
8. **应用/宿主生命周期与胶水**：Hosted Service/后台任务、options/config、日志/观测、依赖/状态
   的装配与释放；对应 `mptp_rpc` 是否缺少启动/装配/生命周期抽象；宏/用户代码分工。

如果某个 ASP.NET Core 特性只服务于参考应用的实现选择（例如某个 browser UI、具体 SSE 事件名、
房间广播的本地实现），在文档中标注“应用/示例选择，不纳入框架核心”，不要展开。

### 3.4 mptp_rpc 学习与补齐清单

- 汇总一张面向 Rust 实现的清单或矩阵：关注点/能力 → ASP.NET Core 的实际机制与源码入口 →
  聊天室应用如何调用 → MPTP 对应语义/需求编号 → `mptp_rpc` 当前实现（crate/符号/测试/issue 证据）
  → 学习/补齐或明确不适用 → 归属（框架/宏/应用/扩展）→ 最小候选改动与风险。
- 明确区分：
  - `mptp_rpc` 已具备、只需避免重复造轮子的能力；
  - 当前缺失/只有部分能力、需要框架补齐的（附当前符号与文件证据）；
  - 仅需宏生成/声明约束，而非运行时框架能力；
  - 应由应用实现，不应内置的能力；
  - 仅 ASP.NET Core 存在、MPTP/Rust 不适用或不值得照搬的机制。
- 关联 `R-*`、`C-*`、T1.5 的 Q/O（尤其 O-10–O-13）和既有 issue（至少 #12、#14）；区分现状与
  计划内迁移。引用 Rust 代码时给出实际文件/符号；目标能力无符号时明确写“目标能力（暂无符号）”，
  不要虚构现状。
- **只分析，不实现**：本轮不写 Rust 代码、不改宏、不发布 issue；候选 API/宏形状只作为待评审
  提案，不能写成定稿。

### 3.5 旧文档取舍与待用户确认项

- 从上一版主文档/源码文档中挑出真正有价值、可被新文档吸收的分析（仅在确有价值时引用/改写），
  并列出被明确舍弃的工作报告式/低价值内容类型。候选价值片段（需自行重新判断，不是强制要求）：
  请求管线的顺序与短路、端点元数据/授权服务复用与自省限制、405 静态方法并集 vs 调用者感知
  方法集、模型绑定/验证先于 action、请求作用域 DI/身份传递、`Call` service 的上下文张力、
  R/C/O 观察中的核心机制部分。
- 旧文档保留作为历史；除非用户明确要求，不删除、不归档它们。新文档完成后在旧文档顶部/索引
  加指向说明，并说明哪些旧章节已被取代。
- 最后列出需要用户确认/可能回流步骤 1 的问题（例如：胶水应由框架还是宏提供、请求级身份注入
  候选、默认 Head 自省边界、`Call` service 生命周期与上下文等），不要在本轮替用户拍板。

## 4. 写作与提交纪律

- 文档正文以中文为主，代码/API/路径保留原文；结论必须可追溯到参考应用调用点、ASP.NET Core
  源码（标明版本 `10.0.15` 及实际路径/行号）与 `mptp_rpc` 现有代码/符号/issue。
- 不要写 T2.x 执行记录、实现/测试数量、浏览器冒烟结果、完成清单、逐组件教程或大段 ASP.NET Core
  API 说明；这些如果需要保留，只作为极短的证据脚注或链接到旧文档，不进入新文档主体。
- 一次提交只做一件连贯的事：先提交新代码拆解文档，再单独提交 dev-notes 索引/旧文档交叉引用
  的同步；提交前检查 diff、基本 Markdown/链接与相关构建/测试（本轮不应修改代码，除非发现
  参考应用缺少必要调用证据且已单独说明）。
- 本轮不修改 `mptp_rpc` 的 Rust 实现、不修改 `rpc_svc_macro`、不创建 GitHub issue、不改变
  步骤 1 默认与协议语义；开工先 `git status`，不要覆盖用户已有的归档/移动。
- 完成标准：读者只看新文档，就能知道聊天室应用实际调用了哪些 ASP.NET Core 机制、哪些是框架
  核心作用代码、`mptp_rpc` 要学/要补哪些能力、以及应用组合/胶水应由框架、宏还是用户代码承担；
  文档明确区分事实、候选方案与待确认问题。
