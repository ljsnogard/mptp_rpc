# 步骤 2：ASP.NET Core 参考应用组件协作、代码解析与 R/C 覆盖

> 状态：**步骤 2 产出（2026-12-19，待用户评审）**。本文记录参考应用的实际代码、运行观察与
> ASP.NET Core 组件协作，**不是 `mptp_rpc` 的最终设计定稿**，也不把 ASP.NET Core 的类名
> 直接当作 Rust 设计结论；相关后续判断留给步骤 3 与用户评审。
>
> 参考应用：[`../external/aspnetcore-chat/`](../external/aspnetcore-chat/)；运行/测试/账号说明见
> [`../external/aspnetcore-chat/README.md`](../external/aspnetcore-chat/README.md)。
> 源码阅读与原理抽象见
> [`2026-12-19-1830-rpc-framework-aspnetcore-source.md`](2026-12-19-1830-rpc-framework-aspnetcore-source.md)。
>
> 基线：步骤 2 开工提交 `7d3f245`（阅读摘要/探针清单）；代码/测试提交 `6820c3e`–`99e525a`
> （T2.1–T2.6、补充测试与 SSE 委托内建结果；文档提交在其后）；环境 .NET SDK `10.0.404`、
> ASP.NET Core Runtime `10.0.15`。
> 源码阅读使用 `dotnet/aspnetcore` tag `v10.0.15`（`547fc16b976e18911f9df7630f1f75758ab248f2`）
> 与 `dotnet/runtime` tag `v10.0.15`（`a3788b71495457354b64ca8040b6ded5ff6ca4f9`）；
> 实际读取路径/行号与原理总结见源码文档。本文的“观察”来自实际代码、29 个真实 Kestrel 端口
> 测试以及一次本地 Chromium + Playwright 浏览器冒烟；只写来源无法验证的结论不视为运行证据。
>
> **方向已调整（2026-12-19）**：按用户反馈，后续以直接面向 Rust 实现的代码拆解
> [`2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md`](2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md)
> 为入口。本文保留作历史参考，其中的 T2.x 执行记录、测试/浏览器验证过程和实时传输细节
> 不再作为后续主文档模板。具体而言，旧 §1 的运行证据/产出、§5 的实时管线传输细节、
> §7 的 O-* 观察记录、§9 的未实现/待评审工作记录不再作为入口；旧 §4 的请求管线、
> §6 的身份/Head/请求头绑定等核心分析已重新筛选进新文档，旧文不再更新。
>
> 文中代码位置默认相对 `external/aspnetcore-chat/src/AspNetCoreChat/`，测试位置相对
> `external/aspnetcore-chat/tests/AspNetCoreChat.Tests/`。

## 0. 结论摘要

1. **参考应用已可运行、可观察**：Cookie 认证、MVC 特性路由、SignalR、SSE、最小 WebSocket
   Push、`Call` 资料查询、默认 `Head` 自省、请求头分页、内存房间/消息/表情包与浏览器最小页面
   均已落地；`dotnet test` 29/29 通过，浏览器冒烟覆盖注册/登录/Call/Head/房间/SignalR/SSE/
   WebSocket/历史/上传/登出终止流。
2. **ASP.NET Core 提供的与本应用拼装的边界很清楚**：
   - 内建：Endpoint Routing 与 405/`Allow`、Authentication/Authorization 中间件、Cookie 认证
     处理器、MVC Invoker/过滤器/模型绑定与 `[ApiController]` 验证、SignalR 连接/流/分组、
     WebSocket 中间件、.NET 10 的 `ServerSentEventsResult<T>`/`SseFormatter`（SSE 事件格式与
     请求取消）、Channel、DI 作用域、Hosted Service、日志/指标基础设施；
   - 应用拼装：`DefaultHead` 自省、资源级授权、SSE 事件语义/房间订阅/会话撤销与清理、房间/参与者/历史/有界订阅、
     会话注册表与撤销回调、流/连接生命周期关联、慢消费者策略、浏览器页面；
   - 明确不内建：按调用者计算可用方法集合、MPTP 式 `Call` 方法名在请求体内、结构化
     `AuthChallenge` 头、MPTP 类型头/对象边界、端到端背压、会话→流撤销的通用关联。
3. **对步骤 2 重点问题的事实**：
   - O-10：ASP.NET Core 的请求级身份来自每次请求的认证（`HttpContext.User`）与请求级 DI
     作用域；SignalR 连接的用户是连接级快照，方法调用另建作用域但不自动重新认证；
     `Call` service 拿不到 `MptpContext` 的张力在此有清晰对照，但参考应用本身不决定 Rust
     注入方案；
   - O-11：`EndpointDataSource` 可枚举端点/元数据，`AuthorizationPolicy.CombineAsync` +
     `IAuthorizationService` 可在不执行 action 的情况下判定端点级策略；但“按路径列出候选
     端点”和“按调用者计算方法集合”没有内建入口，需要应用自己组合（本应用用自定义
     元数据 + 模板匹配 + 自省中间件）；
   - O-12：自定义模型绑定器能把请求头绑定为强类型参数，并在进入 action 前产生 400；
     内置的复杂类型头绑定不是 MPTP 语义的原生能力，需要声明式参数来源；
   - O-13：浏览器端由 Cookie 策略自动携带凭据；本应用没有自动 401 重试/凭据插件，
     SignalR 的自动重连是传输层重连，不是 401 认证重试；Rust 插件客户端与 typed 入口的
     接缝仍按 #12 状态在步骤 3 核对。
4. **未改变步骤 1 已确认默认**；有一处 Q-01 字面歧义（创建收尾时是否立即关闭）记录在 §9，
   需要用户/步骤 3 确认。

## 1. 运行证据与产出

| 产出 | 位置/证据 |
| --- | --- |
| 参考应用 | `external/aspnetcore-chat/src/AspNetCoreChat/` |
| 自动化测试 | `external/aspnetcore-chat/tests/AspNetCoreChat.Tests/`；`timeout 300 dotnet test` → 29 passed |
| 浏览器页面 | `wwwroot/index.html`、`app.js`、`styles.css`、`vendor/signalr.min.js`（@microsoft/signalr 10.0.11，MIT） |
| 浏览器冒烟 | 2026-12-19 用本机 Chromium + Playwright 驱动：匿名 401 挑战、注册不自动登录、登录、Call、创建房间、默认 Head、SignalR Pull/Push/回显、SSE + WebSocket fan-out、请求头历史、上传、登出终止三条流；脚本在 `.tmp` 未入库 |
| 应用 README | `external/aspnetcore-chat/README.md`：运行命令、账号、端点/流、已知限制、版本/包版本 |
| 本文件 | 组件协作、请求/实时管线、身份/自省、R/C 覆盖、T1.5 O 观察、隐藏需求、未实现项 |
| 源码原理 | [`2026-12-19-1830-rpc-framework-aspnetcore-source.md`](2026-12-19-1830-rpc-framework-aspnetcore-source.md) |

测试命令（本环境 `~/.nuget` 不可写时需把 NuGet 缓存放到可写目录）：

```bash
cd mptp_rpc/external/aspnetcore-chat
NUGET_PACKAGES=<可写目录> timeout 300 dotnet test
```

## 2. 需求到 ASP.NET Core 组件/代码/观察的对照（`R-*`）

### 2.1 应用验证需求（`R-API`）

| 需求 | ASP.NET Core 组件/API | 参考应用代码 | 运行观察与覆盖判断 |
| --- | --- | --- | --- |
| `R-API-01` | `CookieAuthenticationHandler` 的 SignIn/SignOut、`IAuthenticationService`、`AuthenticationMiddleware`、Controller 模型验证、Cookie 挑战事件 | `AuthController.cs`、`ChatApp.cs`、`AuthChallenge.cs`、`SessionRegistry.cs`；`AuthTests.cs` | 注册 201 且不自动登录；重复/非法输入 400；失败登录 401 + `WWW-Authenticate` + `X-Chat-Auth-Challenge` 且不发 Cookie；成功登录 `Set-Cookie`；登出 204 并删除 Cookie；旧票据/被撤销会话后续 401。**已覆盖**（登录失败返回 401 是动作内显式写挑战头，`[ApiController]` 负责 400） |
| `R-API-02` | MVC Controller 特性路由、`IFormFile` multipart 模型绑定、`File()` 结果、`IAuthorizationService` 资源授权、Cookie 认证 | `EmoticonsController.cs`、`RoomsController.cs`、`EmoticonStore.cs`、`Authorization.cs`；`ResourceTests.cs` | 匿名列举/下载成功，下载带 `image/png` 与 `Content-Disposition: attachment`；匿名上传 401；类型不支持/超限/重名 400 且列表不变；所有者删除 204、bob 与 admin 删除 403、再次下载 404；创建房间 201、重名 400、非所有者/管理员删除 403、所有者删除 204。**已覆盖**；房间删除是本应用为 T2.4 补充的端点 |
| `R-API-03` | SignalR `Hub` 的 `IAsyncEnumerable<T>` 服务端流与 `ChannelReader<T>` 客户端流；SignalR 组；`Channel<T>` 有界缓冲；SSE 响应流；WebSocket 中间件；`CancellationToken` | `ChatHub.cs`、`RoomBroker.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`；`SignalRTests.cs`、`SseWebSocketTests.cs` | 多用户 fan-out、发送者回显、多房间隔离、重复订阅各自独立、参与者按用户去重、取消一条流不影响其他流、连接断开/会话撤销清理、历史 `View` 用请求头分页。SSE 与 SignalR 都存在；SSE 的 `Push` 由最小 WebSocket 承担。**已覆盖到 HTTP/ASP.NET Core 等价语义**，不等同于 MPTP suffix 流/类型头/二进制行为 |
| `R-API-04` | MVC `[Authorize]` + `HttpContext.User` + 请求作用域 DI；一个 action 内按请求体 `method` 分派（模拟 `Call` 端点） | `RpcController.cs`、`Models.cs`；`ResourceTests.cs` | `get_profile` 200 返回当前调用者 DTO；非法参数/未知方法/畸形 JSON 400；匿名 401 + 挑战；同一 HttpClient 由 alice 切换 bob 后返回 bob 的资料。ASP.NET Core 通常把“方法”放进路由/action，而不是单端点请求体；本应用手动在 action 内分派以作对照。**已覆盖等价路径** |
| `R-API-05` | 自定义元数据 + `EndpointDataSource`/`RouteEndpoint` + `TemplateMatcher` + `IAuthorizationPolicyProvider`/`IAuthorizationService` + 自省中间件 | `ChatAccessMethodAttribute.cs`、`EndpointCatalog.cs`、`DefaultHeadIntrospectionMiddleware.cs`；`HeadTests.cs` | 对多个资源分别以匿名/普通用户/管理员发 `HEAD`：`/auth/sessions` 为 Head vs Head,View；`/emoticons/1` 为 Head vs Head,Drop；`/rooms/1/events` 为 Head vs Head,View,Pull；`/rpc/user-service` 为 Head vs Head,Call。200 + 空体 + `X-Chat-Available-Methods`；不执行 MVC action（action 计数不增）；不存在候选路径 404。**临时实现已覆盖**；资源级自省/真实 `Head` 协议格式仍待评审 |
| `R-API-06` | SignalR 连接断开、SSE `RequestAborted`、WebSocket 关闭、`CancellationToken`、Hosted Service 扫描、应用房间锁 | `RoomBroker.cs`、`SessionCleanupService.cs`、`ChatHub.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`；`DomainStoreTests.cs`、`SignalRTests.cs`、`SseWebSocketTests.cs` | 创建请求不计参与者；最后参与者离开/断线后房间关闭并删除历史；100 次最后离开与新订阅并发迭代保持原子结果（新订阅成功则房间保留、失败则房间消失）；连接断开后流/缓冲清理。**已覆盖**；Q-01 “创建收尾时仍无活跃流则房间关闭”字面解释见 §9 |
| `R-API-07` | Endpoint Routing 的 405 拒绝端点与 `Allow` 并集、MVC 模型验证 400、Authentication/Authorization 401/403、Controller 结果 404/204、`Head` 空体 | `ChatApp.cs`、`DefaultHeadIntrospectionMiddleware.cs`、`AuthChallenge.cs`、各 Controller；`ResourceTests.cs` | 400（非法路由参数/畸形 JSON/模型验证）、401 + 挑战、403（角色或资源）、404、405（`PUT /rooms` 的 `Allow` 含 GET 与 POST）、204 无体、`HEAD` 无体且 `Content-Length: 0`；错误输入无副作用。**已覆盖**；超过 Kestrel 上限或错误 Content-Type 可能分别成为 413/415，未作为 MPTP 400 的等价来宣称 |

### 2.2 认证、授权、上下文与绑定

| 需求 | ASP.NET Core 组件/API | 参考应用代码 | 运行观察与覆盖判断 |
| --- | --- | --- | --- |
| `R-AUTH-01` | Cookie 认证处理器（`HandleAuthenticateAsync`、挑战/登录/登出事件、`OnValidatePrincipal`）、`AuthenticationMiddleware`、`HttpContext.SignInAsync/SignOutAsync` | `ChatApp.cs`、`AuthController.cs`、`SessionRegistry.cs`、`AuthChallenge.cs`；`AuthTests.cs` | 见 `R-API-01`。有效旧票据在服务端会话被管理员删除/过期后会进入 `OnValidatePrincipal` 并被拒绝；无法解密的伪造票据在票据 unprotect 阶段失败，不进入该回调；登录会轮换并撤销旧会话。**已覆盖**；结构化挑战头是应用自加，非框架内建 |
| `R-AUTH-02` | `[Authorize]`/`[Authorize(Roles=...)]`、`IAuthorizationService`、`AuthorizationHandler<TRequirement>`、`IPolicyEvaluator`、`Forbid()` | `Authorization.cs`、`AuthController.cs`、`EmoticonsController.cs`、`RoomsController.cs`、`AdminController.cs`；`AuthTests.cs`、`ResourceTests.cs` | 端点级角色策略：普通用户访问 `/auth/sessions` 403、匿名 401；资源级授权：`EmoticonResource`/`RoomResource` 的所有者判定、`SessionResource` 的本人或管理员判定；管理员删除会话 204，普通用户删除他人会话 403，管理员删除他人表情包/房间 403（Q-08）。**已覆盖** |
| `R-AUTH-03` | Hub/WebSocket 端点 `RequireAuthorization`、Hub 类/方法 `[Authorize]`、SignalR `ConnectionAborted`/`HubCallerContext.Abort()`、SSE/WS 链接 `SessionRecord.Token`、中间件短路 | `ChatApp.cs`、`ChatHub.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`、`SessionRegistry.cs`；`SignalRTests.cs`、`SseWebSocketTests.cs`、`AuthTests.cs` | 未登录 Hub 连接启动失败；未登录 SSE 401；未登录/不存在房间 WebSocket 不能升级；管理员删除会话后：SignalR 连接触发 `Closed`、Pull 流结束、房间关闭；SSE 读到 `eof`；WebSocket 收到 `NormalClosure`/`session_revoked`；后续 HTTP 401。**已覆盖**（撤销由应用会话注册表驱动） |
| `R-CTX-01` | `HttpContext.User`、`RequestServices` 请求作用域（`RequestServicesFeature` 懒创建）、Controller 参数/属性、DI 作用域、Singleton 与连接级 `HubCallerContext.Items` | `AuthController.cs`、`RpcController.cs`、`ChatHub.cs`、`ClaimsExtensions.cs`、`ActionTraceFilter.cs`；`ResourceTests.cs`、`SignalRTests.cs` | 同一 HttpClient 换会话后 `get_profile` 身份随请求变化；请求级 DI 作用域随响应结束释放；跨连接状态（UserStore/RoomBroker/SessionRegistry）是单例；SignalR 连接用户是连接级快照，连接生命周期状态放在 `HubCallerContext.Items`（不能放在每次调用新实例的 Hub 字段上）。**已覆盖为观察**；与 `Call` 每连接 service 的差异见 §7/§9 |
| `R-BIND-01` | MVC 路由参数模型绑定、`ParameterBinder`、`ModelState`、`[ApiController]` 的模型状态过滤器 | `RoomsController.cs`、`EmoticonsController.cs`、`ChatApp.cs`；`ResourceTests.cs` | 合法 `emoticonId`/`roomId` 绑定到 `long` 参数；非法路径参数在模型绑定阶段失败 → 400，action 不执行（非 `:long` 约束时；带约束会变成路由不匹配 404）。**已覆盖**；参数来源组合与失败语义是观察点 |
| `R-BIND-02` | 自定义 `IModelBinderProvider`/`IModelBinder`、`HttpRequest.Headers`、`ModelState`、Cookie 认证 | `HistoryPaging.cs`、`RoomsController.cs`、`ChatApp.cs`；`ResourceTests.cs` | `Mptp-History-*` 头绑定为强类型 `HistoryPaging`；缺省值、`Limit` 1..200、`Order` asc/desc、`AfterSeq`/`BeforeSeq` 非负且范围有效；重复头、非法/越界、逆序范围 → 400 且 action 不执行；query string 不参与分页。**已覆盖**；头名/schema 是步骤 2 临时约定 |
| `R-BIND-03` | `IFormFile`/multipart 模型绑定、`[FromForm]`、`File()` 下载、`FormOptions`/Kestrel 请求体上限 | `EmoticonsController.cs`、`ChatOptions.cs`、`ChatApp.cs`；`ResourceTests.cs` | 上传同时收到 `Name` 与 `File`（PNG 字节可原样下载）；类型不支持/超过应用上限/重名/空内容 400 且无副作用；下载带内容类型。**部分覆盖**：`IFormFile` 默认先缓冲，再读入内存，不是边收边处理的流式上传；Kestrel 传输上限与 MPTP 分块体语义不同 |

### 2.3 响应、路由、管线与实时流

| 需求 | ASP.NET Core 组件/API | 参考应用代码 | 运行观察与覆盖判断 |
| --- | --- | --- | --- |
| `R-RESP-01` | Controller `IActionResult`、响应头/Cookie、`NoContent`/`File` 结果、`AuthenticationHandler` 的 Set-Cookie、中间件在响应开始前写头 | `AuthController.cs`、`EmoticonsController.cs`、`RoomsController.cs`、`SseSubscriptionResult.cs`、`DefaultHeadIntrospectionMiddleware.cs`；相关测试 | 成功/错误状态、`Set-Cookie`/挑战头、内容类型、`204`/`HEAD` 无体均可观察；认证中间件/登录动作写出的 Cookie 在最终响应保留；`Head`/`Drop` 成功不写体。**已覆盖**；ASP.NET Core 没有 MPTP 式“pending response headers”缓冲 API，应用必须在响应开始前写头；流开始后不能改状态 |
| `R-RESP-02` | 内建 `Results.ServerSentEvents<JsonElement>`/`ServerSentEventsResult<T>`/`SseFormatter`、SignalR 流项/完成/错误消息、WebSocket 关闭帧、`RequestAborted`/`ConnectionAborted` | `SseSubscriptionResult.cs`、`ChatHub.cs`、`WebSocketPushEndpoint.cs`；`SignalRTests.cs`、`SseWebSocketTests.cs` | SSE：内建结果负责响应头/格式化/取消，应用产出 `ready`/`message`/`closed` 事件并在取消/断开/撤销时结束流；SignalR：服务端流逐项 `WriteAsync`、取消通过 `CancelInvocation` 生效、错误用 `CompletionMessage`；WebSocket：无效项以 `InvalidPayloadData` 关闭，会话撤销/房间关闭以关闭码+描述表达；没有统一的“流建立后最终状态”协议。**部分/观察**；具体流错误/结束语义仍按 Q-08 与设计评审 |
| `R-ROUTE-01` | `EndpointRoutingMiddleware`、`HttpMethodMatcherPolicy`、`EndpointMiddleware`、Endpoint 元数据与方法约束 | `ChatApp.cs`、各 Controller；`ResourceTests.cs` | 路径存在但方法不允许 → 405，`Allow` 为同路径端点 HTTP 方法并集（`PUT /rooms` 得到 GET/POST）；同路径多方法端点、参数化路由、404 均可见。**部分覆盖为 HTTP 等价观察**：本应用没有根兜底 handler，路由表在启动时装配且全局共享，不是每连接按其自身 router 构建 |
| `R-PIPE-01` | 中间件管线、Endpoint 元数据（`[Authorize]`/`[AllowAnonymous]`/自定义特性）、MVC 动作过滤器、`AuthorizationMiddleware` | `ChatApp.cs`、`RequestLogMiddleware.cs`、`DefaultHeadIntrospectionMiddleware.cs`、`ActionTraceFilter.cs`、`ChatAccessMethodAttribute.cs`；`HeadTests.cs`、`ResourceTests.cs` | 固定顺序 `Routing → Authentication → RequestLog → DefaultHead → Authorization → MVC/endpoint`；自省中间件按元数据短路 405/业务动作；请求日志在 `next` 后收尾；自定义 `ActionTraceFilter` 在 action 前后执行并写 `X-Chat-Action`；模型状态过滤器（Order=-2000）在普通顺序的动作过滤器前短路（模型绑定失败的 400 无 `X-Chat-Action`）。**已覆盖**；端点路由开启时 MVC 不再把 `[Authorize]` 转成 `AuthorizeFilter`，授权由 `AuthorizationMiddleware` 承担 |
| `R-STREAM-01` | `Channel<T>` 有界缓冲、`WaitToReadAsync`/`TryWrite`、SignalR 服务端/客户端流、SSE 响应流、WebSocket 帧、ASP.NET Core 传输层写/刷新 | `RoomBroker.cs`、`ChatHub.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`、`ChatOptions.cs`；`DomainStoreTests.cs`、`SignalRTests.cs`、`SseWebSocketTests.cs` | 每房间订阅一个容量 16 的有界 Channel；慢消费者 `TryWrite` 失败即从房间移除并完成通道（`SlowConsumerException`），快订阅者仍收到消息；同一用户重复订阅独立；SignalR 客户端到服务端流另有 `StreamBufferCapacity`（默认 10）的 `StreamTracker` 有界 Channel；Kestrel 的响应写/刷新可等待。**部分覆盖**：应用级慢消费者只作用于 Pull 订阅 Channel；SignalR/HTTP 传输缓冲与浏览器端背压未被证明为端到端一致，Q-08/O-05 仍待评审 |
| `R-STREAM-02` | SignalR `ConnectionAborted`/连接断开、SSE `RequestAborted`、WebSocket 关闭、`IHostedService` 过期扫描、链接取消令牌 | `SessionRegistry.cs`、`SessionCleanupService.cs`、`ChatHub.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`、`RoomBroker.cs`；`AuthTests.cs`、`SignalRTests.cs`、`SseWebSocketTests.cs` | 主动取消（dispose 流/abort SSE/关闭 WebSocket）、连接断开、会话撤销/过期三条路径均能结束流并移除订阅；最后参与者离开触发房间关闭；后台扫描过期会话并取消令牌/回调；长流不被普通请求超时终止（应用未加请求超时）。**已覆盖参考应用**；撤销依赖应用回调与令牌关联，不是 Cookie 认证内建的流撤销 |
| `R-STREAM-03` | SignalR `CompletionMessage`/异常、WebSocket 关闭帧、SSE 事件/断流、HTTP 流开始后的状态限制 | `ChatHub.cs`、`WebSocketPushEndpoint.cs`、`SseSubscriptionResult.cs`；测试与冒烟 | 无效 Push 项（空白文本/无效 JSON）不写入不广播并终止该流：SignalR 抛 `HubException`（服务端流结束），WebSocket 以 `InvalidPayloadData` 关闭；SSE 慢消费者只结束订阅、不发错误事件；正常 Push 完成不追加协议级回执。**观察结果**：SignalR 客户端 `SendAsync` 在服务端 `HubException` 后到达 `Completed`（未 fault）——没有可作为“最终错误回执”的客户端任务信号；HTTP 流开始后不能改状态。**部分/待设计评审** |

### 2.4 客户端、宏、约束、观测与其他

| 需求 | ASP.NET Core/浏览器等价 | 参考应用代码 | 运行观察与覆盖判断 |
| --- | --- | --- | --- |
| `R-CLIENT-01` | 浏览器 `fetch`（GET/POST/DELETE/HEAD）、Cookie 自动携带、401 挑战展示；测试用 HttpClient | `wwwroot/app.js`、`index.html`；`BrowserPageTests.cs`、`ResourceTests.cs` | 页面对 Get/Post/Drop/Head/Call 等价请求有可运行入口；`Head` 不读体；401 显示 `X-Chat-Auth-Challenge`。**仅浏览器/HTTP 等价**；没有 Rust typed 客户端、无体 `Head`/`Drop` 类型化 API |
| `R-CLIENT-02` | SignalR JS `connection.stream`/`connection.send` + `signalR.Subject`、订阅 `dispose`；SSE 直接 `fetch` 读流；WebSocket | `wwwroot/app.js`；`SignalRTests.cs`、`SseWebSocketTests.cs`、浏览器冒烟 | 浏览器可同时订阅多房间、取消订阅、关闭连接/发送流；SignalR 订阅取消后服务端清理；SSE/WebSocket 独立取消。**仅参考应用客户端等价**；没有 MPTP 类型头/对象边界校验，没有生成的流代理 |
| `R-CLIENT-03` | Cookie 由浏览器按同源自动携带；SignalR 自动重连（传输层）；无自动 401 重试/凭据插件 | `wwwroot/app.js`、`ChatApp.cs`；`AuthTests.cs`、`SignalRTests.cs` | 401 后由用户重新登录；SignalR 自动重连不是认证重试；登录端点不参与任何重试逻辑；403 不重试由页面/服务端自然体现。**仅边界观察**；Rust 客户端插件/尝试策略不在本应用实现，按 O-13/#12 在步骤 3 核对 |
| `R-MACRO-01` | C# 接口/DTO 契约、Controller/`[Authorize]` 特性；没有 Rust 宏 | `RpcController.cs`、`Models.cs`、`AuthController.cs` | **不适用（参考应用为 C#，无 Rust 宏）**。对照记录：C# 用接口/特性映射端点，ASP.NET Core 没有“方法名在请求体枚举”的默认形状；本文不把 C# 属性当作 Rust 宏设计结论 |
| `R-MACRO-02` | `RouteEndpoint.RequestDelegate`/MVC action 分派；`Call` 等价 action 内手动分派 | `RpcController.cs`、`ChatApp.cs` | **不适用**；观察：单端点请求体分派需要应用自己写；没有与 `#[rpc(impl_of)]` 对应的源码生成/服务实例生命周期机制 |
| `R-MACRO-03` | MVC 特性路由、`[Authorize]`、模型绑定、流式 `IActionResult`/Hub 方法 | 各 Controller、`ChatHub.cs` | **不适用**；观察：C# 特性可直接表达 HTTP 路由与策略，默认 Head/请求头分页仍需应用拼装；不能据此反推 `rpc_svc_macro` 目标语法 |
| `R-MACRO-04` | 手写 WebSocket 端点、SSE 结果、自省中间件作为“逃生口” | `WebSocketPushEndpoint.cs`、`SseSubscriptionResult.cs`、`DefaultHeadIntrospectionMiddleware.cs` | **不适用**；观察：ASP.NET Core 允许自定义 endpoint/middleware 处理标准 MVC 难以表达的形状；没有 `TrEndpointHandler` 对应物 |
| `R-MACRO-05` | 浏览器 JS 直接调用接口/Hub；没有生成客户端代理 | `wwwroot/app.js` | **不适用**；观察：浏览器端没有接口代理生成，跨项目契约/代理生成不在本应用范围 |
| `R-MACRO-06` | — | — | **不适用**（C# 无对应 Rust allocator/`no_std`/`Shared` 约束；不据此判断宏生成质量） |
| `R-CONSTRAINT-01` | `CancellationToken`（`RequestAborted`、`ConnectionAborted`、`IHostedService` 停止令牌）、链接取消、Channel 取消 | `ChatHub.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`、`SessionCleanupService.cs`；流测试 | 取消传播到查询/等待/写流点；取消后订阅/通道清理；没有假定调用者不取消。**参考应用层面已覆盖**；allocator/`no_std`/`TrMayCancel` 属于 Rust 侧，**不适用** |
| `R-OBS-01` | `ILogger`、应用 `ChatMetrics` 计数/事件、管理员观测端点、Kestrel/ASP.NET Core 日志与健康端点 | `ChatMetrics.cs`、`RequestLogMiddleware.cs`、各 Store/Controller、`AdminController.cs`；`ObservabilityTests.cs` | 认证失败、登录、会话创建/撤销、房间创建/关闭、订阅开始/结束/丢弃、Push 接受/无效/结束、消息接受/投递、SSE/WebSocket/SignalR 连接与撤销等计数/事件可观察；admin `/admin/overview` 列出计数/事件；普通用户 403、匿名 401；消息正文不出现在响应/事件中。**已覆盖参考应用** |
| `R-PERF-01` | 未引入 ASP.NET Core RateLimiter/配额/流数限制 | — | **未实现**（P2 可选）。没有按身份速率/并发/连接/流数量限制；不据此判断框架是否支持 |
| `R-PLATFORM-01` | 内存单进程，无外部 MQ/数据库/集群 | 整个参考应用 | **不适用/未实现（按锁定路线排除）**；单实例内存路径可运行，跨实例/持久化/MQ 不在本轮 |

## 3. `C-*` 能力覆盖表

> 这里只记录“参考应用能观察到什么/不能观察什么”，不是步骤 3 对 `mptp_rpc` 现状的判定。
> 代码位置与测试见 §2；`C-*` 编号取自 `2026-12-19-1315-rpc-framework-capabilities.md`。

| 能力 | 参考应用证据/覆盖 | 说明 |
| --- | --- | --- |
| `C-PROTO-01` | HTTP 方法/状态/头/体/流等价端点；MVC/SignalR | MPTP 前缀、访问方法数值、body 声明与 suffix 线格式**不适用**；未实现 MPTP 协议 |
| `C-PROTO-02` | Cookie 认证与 `Set-Cookie`、`X-Chat-Auth-Challenge`、`WWW-Authenticate`；`AuthTests.cs` | ASP.NET Core Cookie 是加密认证票据，不是 MPTP 结构化 `AuthToken`；挑战头是应用自加，不能当作 MPTP 标准头 |
| `C-PROTO-03` | SignalR JSON 流/`MessageDto`、请求体 JSON 反序列化 | **不适用/未实现**：无 `Body_Type`/`Data_Type_Id`/`Accept` 类型校验，无对象一次性守卫 |
| `C-PROTO-04` | ASP.NET Core 路由自己的路径处理；本应用未实现 MPTP canonical path 规范化 | **不适用/未验证**；不能据 HTTP 路由推断 MPTP `normalize_path` 语义 |
| `C-TRANSPORT-01` | Kestrel HTTP/1.1、SignalR WebSocket 连接、WebSocket 端点 | 请求绑定/半关闭/会话驱动是 HTTP/ASP.NET Core 传输语义，不是 MPTP over smux；**仅对照** |
| `C-TRANSPORT-02` | Kestrel 响应写/刷新、SignalR `StreamBufferCapacity`、应用有界 Channel；慢消费者测试 | Kestrel 传输缓冲与 SignalR 内部缓冲可观察；应用级慢消费者只对房间 Pull 订阅 Channel 生效；无 MPTP suffix 请求体半关闭/终止语义证明 |
| `C-CLIENT-01` | 浏览器 `fetch` 的七种等价路径（Head/View/Post/Drop/Call + 流由 SignalR/WS 提供） | 不是七种 MPTP 方法糖；无 `RequestBuilder`/suffix 构建；**N/A/仅对照** |
| `C-CLIENT-02` | 浏览器自动 Cookie、SignalR 连接；无凭据/尝试策略插件 | **未实现**插件管理器/凭据恢复/401 有限重试 |
| `C-CLIENT-03` | 页面无自动 401 重试；SignalR 自动重连是传输层 | **未实现**操作重放分类/singleflight/预算；仅记录边界 |
| `C-CLIENT-04` | 无 Rust typed 客户端/插件接缝 | **不适用**；O-13/#12 步骤 3 核对 |
| `C-ROUTE-01` | Endpoint Routing + `HttpMethodMatcherPolicy`；405 Allow 并集测试 | 路径+方法、405 并集已观察；根兜底/动态增删/每连接 router 不在参考应用范围 |
| `C-ROUTE-02` | MVC 路由参数模型绑定；非法值 400（无约束时） | 与 MPTP `TrFromRouteParam`/400 目标的对照；未验证名称/组合规则细节 |
| `C-ROUTE-03` | 自定义默认 Head 中间件 + EndpointDataSource 枚举 + `IAuthorizationService` | **临时静态自省**；无资源级、无路径候选枚举内建 API；最终格式/语义待评审 |
| `C-BIND-01` | MVC 模型绑定强类型路由参数 | 预期等价；未模拟 Rust 宏生成的参数绑定 |
| `C-BIND-02` | 自定义 `HistoryPagingModelBinder`；请求头分页测试 | 头绑定/缺失/重复/非法/越界已覆盖；query 未作为协议假设；Cookie 绑定由认证处理器承担 |
| `C-BIND-03` | `IFormFile` 上传/元数据/内容类型；`File()` 下载 | 上传是内存缓冲；无 MPTP 分块请求体/大流式上传 |
| `C-RESP-01` | MVC 结果/头/Cookie；`204`/`HEAD` 无体；中间件/认证头 | 没有 MPTP pending headers 结构；应用需注意响应开始顺序；测试覆盖保留的 Cookie/挑战头 |
| `C-RESP-02` | SSE 响应流、SignalR 流、WebSocket 关闭帧；取消/断开/错误路径 | 未形成统一的流后错误/最终状态语义；**对照观察** |
| `C-AUTH-01` | Cookie 认证处理器、`AuthenticationMiddleware`、`IAuthenticationService`；401/403 测试 | 每请求认证；挑战/登录/登出可观察 |
| `C-AUTH-02` | `HttpContext.User` + 请求作用域 DI；Controller 参数/属性；SignalR Hub 作用域 | 请求级身份可用；`Call` 每连接 service 的缺口是 Rust 侧张力（O-10），本应用不决定实现 |
| `C-AUTH-03` | `[Authorize]` 策略 + `IAuthorizationService`/handler 资源授权 | 端点策略/资源授权分离、401/403 区分已覆盖；无内建“调用者+操作+资源”统一抽象，需应用定义 |
| `C-AUTH-04` | 应用 SessionRegistry 令牌/回调 + `HubCallerContext.Abort` + SSE/WS 链接取消 | 撤销级联参考应用已实现；Cookie 认证本身不提供会话→流注册表，由应用拼装 |
| `C-PIPE-01` | `TrMiddleware` 对照：ASP.NET Core middleware + Endpoint Metadata + MVC filters；RequestLog/DefaultHead/Auth | 顺序/短路/后置与元数据已观察；端点路由时 `[Authorize]` 不转成 `AuthorizeFilter`；自定义元数据需应用消费 |
| `C-STATE-01` | 请求作用域（懒创建，响应结束释放）、连接级 `HubCallerContext.Items`、单例 Store | 三种作用域可观察；`HttpContext.User` 是请求级；SignalR 连接用户是连接级快照；无 MPTP `S/R` 泛型直接对应物 |
| `C-STREAM-01` | 应用 RoomBroker 有界 Channel + 慢消费者移除；SignalR StreamTracker 有界 Channel | 仓库内测试覆盖发布者不阻塞、其他订阅者继续；**未证明**传输层/浏览器端到端背压；Q-08 语义未定稿 |
| `C-STREAM-02` | 会话撤销/过期、连接断开、流取消清理；后台 Hosted Service | 参考应用实现清理；MPTP 框架是否提供等价流/会话关联待步骤 3 |
| `C-ERROR-01` | HTTP 状态码 + 挑战；SSE/WS/SignalR 流错误/关闭；401/403 区分 | 400/401/403/404/405 已覆盖；415/413 与流开始后错误不统一，作为观察 |
| `C-HANDLER-01` | 包装内建 `ServerSentEventsResult` 的 SSE `IActionResult`、WebSocket minimal endpoint、自省中间件/自定义元数据 | ASP.NET Core 逃生口与 MVC 端点共存；不对应 `TrEndpointHandler` 的作者 trait |
| `C-OBS-01` | `ChatMetrics`/`ILogger`/`/admin/overview`；ObservabilityTests | 事件/计数/管理员观测面已有；不记录正文/凭据 |
| `C-RPC-01` | System.Text.Json DTO；MVC 参数/结果；`RpcController` 手动分派 | **不适用** denco 编解码/类型 ID/`RpcDataTypeInfo` |
| `C-RPC-02` | 浏览器/HttpClient 调用 `get_profile`；`Head` 不读体 | **不适用** Rust typed unary/`ClientProxy` |
| `C-RPC-03` | SignalR JS/客户端流、SSE/WS | **不适用** typed Pull/Push/`Just`/`Slot`/类型头 |
| `C-RPC-04` | HTTP 状态码/JSON 错误/挑战头 | **不适用** `RpcError` 变体与客户端重试分类 |
| `C-MACRO-01`–`C-MACRO-07` | C# 特性/接口/控制器、SignalR Hub、浏览器客户端 | **不适用**（参考应用无 Rust 宏/源码生成；不把 C# 结构当宏设计） |
| `C-CONSTRAINT-01` | `CancellationToken` 测试覆盖取消/断开/撤销；`RequestAborted`/`ConnectionAborted` | Rust allocator/`no_std`/`TrMayCancel` 不在参考应用范围 |
| `C-APP-01` | 29 个真实端口测试 + 浏览器冒烟；§2 覆盖矩阵 | **应用组合验证已完成**，非框架内置业务能力 |
| `C-OPTIONAL-01` | 未实现按身份限流/配额/流租约 | P2 可选；未观察 |
| `C-OPTIONAL-02` | 未实现跨实例/持久化/外部 MQ | 不在步骤 2 技术路线；不观察 |

## 4. 请求管线（实际顺序与观察）

`ChatApp.Build` 的中间件/端点顺序：

```text
Kestrel
  → ExceptionHandlingMiddleware（本应用）
  → UseDefaultFiles / UseStaticFiles（浏览器页面）
  → UseWebSockets（WebSocket Push 升级）
  → UseRouting（EndpointRoutingMiddleware：匹配 Endpoint、元数据；405 拒绝端点）
  → UseAuthentication（AuthenticationMiddleware：Cookie 票据 → HttpContext.User）
  → RequestLogMiddleware（next 前后记录）
  → DefaultHeadIntrospectionMiddleware（HEAD 时枚举候选端点、授权评估、写头短路）
  → UseAuthorization（AuthorizationMiddleware：Endpoint 元数据策略 → 401/403）
  → EndpointMiddleware → MVC ControllerActionInvoker/ResourceInvoker
       → 控制器工厂/参数模型绑定与验证
       → Action 过滤器（ModelStateInvalidFilter Order=-2000、ActionTraceFilter 等）
       → Action → 结果过滤器 → 结果执行（JSON/File/NoContent/SSE 结果）
  → RequestLogMiddleware 后置日志（Status）
```

关键顺序与证据：

1. **路由先于认证/授权**。`EndpointRoutingMiddleware` 通过
   `CompositeEndpointDataSource(endpointRouteBuilder.DataSources)` 匹配并写入 Endpoint；若路径命中但
   HTTP 方法不匹配，`HttpMethodMatcherPolicy.ApplyAsync` 在所有候选被方法过滤后写入一个
   405 拒绝 Endpoint，其 RequestDelegate 设置 `Allow` 头与 `405`（源码见 §2/T2.8 文档）。
   本应用 `PUT /rooms` → `405`，`Allow` 含 `GET`/`POST`。这是**HTTP 方法并集**，不是按调用者
   计算的方法集合。
2. **认证不短路**。`AuthenticationMiddleware` 只解析默认方案并把 `result.Principal` 写入
   `HttpContext.User`，然后调用 `_next`。未认证不会被它直接 401；401/403 发生在
   Authorization 的 `IPolicyEvaluator.AuthorizeAsync` 结果处理（以及 Cookie 的挑战/拒绝事件）。
   本应用把 `OnRedirectToLogin` 改为 `AuthChallenge.Write`（401 + `WWW-Authenticate` +
   `X-Chat-Auth-Challenge`），把 `OnRedirectToAccessDenied` 改为 403。
3. **授权由端点元数据驱动**。`AuthorizationMiddleware` 读取 `IAuthorizeData`/`AuthorizationPolicy`
   /`IAuthorizationRequirementData`，用 `AuthorizationPolicy.CombineAsync` 合成策略，再通过
   `IPolicyEvaluator` 的 `IAuthorizationService.AuthorizeAsync(context.User, resource, policy)` 评估；
   默认传入的 `resource` 是 `HttpContext`（除非开关切换为 endpoint）。`AllowAnonymous` 端点仍会
   执行认证填充 `User`，但跳过失败/挑战处理继续 `_next`。源码 `AuthorizationApplicationModelProvider`
   在 `EnableEndpointRouting` 时明确不再把 `[Authorize]` 转成 MVC 的 `AuthorizeFilter`——所以
   本应用通过 `endpoint.Metadata` 在 AuthorizationMiddleware 处理属性授权，而不是 MVC 过滤器。
4. **MVC 模型绑定先于动作过滤器**。`ControllerActionInvoker` 在 action filter 之前创建控制器并
   `BindArgumentsAsync`；`ParameterBinder` 先调用 binder，再运行验证并把错误写入 `ModelState`。
   `ModelStateInvalidFilter`（`Order=-2000`）作为动作过滤器看到无效 `ModelState` 时设置
   `InvalidModelStateResponseFactory` 的结果并短路，因此 action 和普通顺序的自定义
   `ActionTraceFilter` 都不执行；本应用在非法路由参数 400 响应上观察到没有 `X-Chat-Action` 头。
5. **过滤器阶段顺序**。`ResourceInvoker` 的状态机按 Authorization → Resource → Exception →
   Action → Result 的阶段推进；授权过滤器设置 `Result` 会直接跳到结果执行；动作过滤器/结果
   过滤器各自有前后半边。本应用的 `ActionTraceFilter` 是普通顺序 `IAsyncActionFilter`，在
   action 前写 `X-Chat-Action`、action 后记录；`RequestLogMiddleware` 在 `next` 之后记录状态码，
   体现中间件后置收尾。
6. **模型绑定错误与路由约束差异**。本应用路由故意不写 `:long` 约束，非法 `emoticonId` 进入
   模型绑定成为 400。若 API 使用路由约束，ASP.NET Core 会在路由匹配阶段直接判定不匹配
   （通常 404），不会调用 action/模型绑定。这一差异对应 O-03/R-BIND-01 的失败语义观察。
7. **请求级 DI 作用域**。`RequestServicesFeature` 在第一次访问 `HttpContext.RequestServices` 时
   懒创建 `IServiceScope` 并把自身注册到响应完成时释放；Controller、作用域过滤器等从该
   作用域解析；Store/Broker/SessionRegistry/Metrics 是应用单例。请求结束后作用域释放，连接/
   应用状态不能放在作用域对象里。SignalR 的 Hub 调用另建 `AsyncServiceScope`（见 §5）。
8. **响应开始后的限制**。SSE 由内建 `ServerSentEventsResult`/`SseFormatter` 写响应体，WebSocket
   由应用直接写连接帧；响应开始后不能再改状态码。本应用的 `SseSubscriptionResult` 在枚举
   事件前已设状态/头（内建结果负责），之后只写事件；认证/挑战头与登录 `Set-Cookie` 在响应
   开始前写出，因此保留在最终响应中。

### 4.1 上传/下载/响应头的有观察细节

- **上传**：`POST /emoticons` 使用 `[FromForm] UploadEmoticonRequest`（`Name` + `IFormFile File`），
  `[Consumes("multipart/form-data")]`；MVC 表单模型绑定在 action 前完成，`[ApiController]`
  会对 `[Required]`/`[StringLength]` 失败返回 400；action 再检查内容类型/大小/重名。
  `IFormFile` 先由 ASP.NET Core 表单绑定缓冲；本应用随后读入 `MemoryStream`，不是 MPTP
  分块体的流式上传。Kestrel 的 `MaxRequestBodySize` 与应用 `MaxEmoticonBytes` 是两个不同
  层：前者是传输拒绝，后者是应用 400 策略。
- **下载**：`File(byte[], contentType, fileDownloadName)` 产生内容类型与 `Content-Disposition`
  附件头；`View /emoticons/{id}/content` 在匿名策略下放行。
- **响应头/Set-Cookie**：ASP.NET Core 没有 MPTP 式待写头缓冲区；Cookie 处理器在
  `SignInAsync/SignOutAsync` 时直接写 `Set-Cookie`；认证/自省中间件在 `HttpResponse` 上写挑战/
  自定义头，但必须在响应开始前。`[Authorize]` 的 401/403 事件与登录动作都能写头，测试验证了
  它们保留在最终响应。流式响应开始后不能改普通状态，错误只能通过流自身的事件/关闭/完成
  消息表达。
- **默认 Head**：`DefaultHeadIntrospectionMiddleware` 用 `EndpointCatalog`（从
  `IEndpointRouteBuilder.DataSources`/DI 数据源收集）遍历 `RouteEndpoint`，按
  `ChatAccessMethodAttribute` 自定义元数据筛选同路径候选端点，并用
  `RoutePattern` 模板匹配当前 `PathString`；它调用 `AuthorizationPolicy.CombineAsync` +
  `IAuthorizationService` 评估端点级 `[Authorize]`/角色策略，不解析资源、不执行 action。返回
  200、空体、`X-Chat-Available-Methods: Head,View,...`（含 Head）。没有候选端点则调用下一
  中间件（通常 404/405）。它不反映资源级所有权（例如 admin 头里仍显示 Drop，但实际删除他人
  表情包会 403，Q-07 静态边界），也不覆盖 SignalR/WebSocket 方法（它们不在 MVC 路由端点/该
  自定义元数据集合中）。

## 5. 实时管线

### 5.1 SignalR（`ChatHub`，`/hubs/chat`）

**连接/认证/生命周期**

- `ChatApp` 对 Hub 端点调用 `.RequireAuthorization()`，Hub 类另有 `[Authorize]`；浏览器
  HubConnection 使用同源 Cookie；未登录 `StartAsync` 在握手阶段失败（测试确认）。
- 服务端 `HubConnectionHandler.OnConnectedAsync`：路径级授权/端点中间件之后建立
  `HubConnectionContext`，握手、`lifetimeManager.OnConnectedAsync`、`RunHubAsync` 调用
  `dispatcher.OnConnectedAsync`；断开时先发关闭消息、`connection.AbortAsync()`，再调用
  `dispatcher.OnDisconnectedAsync`。`OnConnectedAsync` 与 `OnDisconnectedAsync` 各自处于独立
  `AsyncServiceScope`，Hub 实例按调用创建，**不能把连接级字段存在 Hub 实例上**；本应用把
  “会话撤销回调登记句柄”放在 `HubCallerContext.Items`，并在断开时释放。
- `DefaultHubDispatcher` 在 Hub 方法调用时创建 `AsyncServiceScope`、解析 `IHubActivator<Hub>`
  并创建 Hub；`IsHubMethodAuthorized` 使用 `IAuthorizationService.AuthorizeAsync(principal, HubInvocationContext,
  policy)` 对 Hub 方法策略求值（因此 Hub 方法授权与 MVC 的端点策略是不同调用路径）。流式
  方法会跳过并发信号量并定期清理；`CancellationToken` 参数由 `ReplaceArguments` 创建
  `CancellationTokenSource.CreateLinkedTokenSource(connection.ConnectionAborted)`，而连接级
  `HubCallerContext.User` 是连接建立时的 `HubConnectionContext.User` 快照，不随每个 Hub 调用
  重认证；会话撤销由本应用回调 `HubCallerContext.Abort()` 中止连接，流内的 `session.Token`
  链接取消负责清理。

**Pull（服务端到客户端流）**

- 客户端 `connection.stream("PullRoom", roomId)` 以 `StreamInvocationMessage` 调用 Hub 方法
  `IAsyncEnumerable<MessageDto>`；`DefaultHubDispatcher.StreamAsync` 将返回值转为枚举，
  逐项 `connection.WriteAsync`，并把 `streamCts` 放入
  `ActiveRequestCancellationSources`；客户端取消发 `CancelInvocationMessage` → `cts.Cancel()`；
  连接断开/清理时链接 `ConnectionAborted`。
- 本应用 `PullRoom` 从 `RoomBroker.Subscribe` 取得独立有界 Channel（容量 16），用 `session.Token +
  connection aborted + 流取消令牌` 链接等待；结束时 `Unsubscribe`、移除 `room:{id}` 组并记录
  `subscription_ended`/`signalr_pull_ended`。测试中 `TestStream.DisposeAsync()` 取消后
  `subscription_ended` 出现，其他流继续收消息；连接停止后房间关闭。
- 组：`hubContext.Groups.AddToGroupAsync/RemoveFromGroupAsync` 落到
  `DefaultHubLifetimeManager` 的 `HubConnectionStore`/`HubGroupList`；组按连接记录，连接断开时
  `OnDisconnectedAsync` 清理组。组的 `SendGroupAsync` 逐连接 `WriteAsync` 并 `Task.WhenAll`，
  没有组级有界缓冲；组不是安全边界。本应用只用组观察连接归属，广播仍走房间中心 Channel，
  因为组广播无法施加“每个订阅独立有界缓冲/慢消费者移除”的应用策略。

**Push（客户端到服务端流）**

- 客户端 `connection.send("PushRoom", roomId, channel.Reader/Subject)` 以流式参数发送；
  服务端 `DefaultHubDispatcher` 在 `ReplaceArguments` 中为流式参数向
  `HubConnectionContext.StreamTracker.AddStream` 注册，`StreamTracker` 创建
  `Channel.CreateBounded<T>(StreamBufferCapacity)`（`HubOptions.StreamBufferCapacity` 默认 10）；
  每个 `StreamItemMessage` 经 `Channel.Writer.WriteAsync` 写入，容量满时等待客户端发送（可观察
  的传输级背压）；`CompletionMessage` 完成/错误完成 Channel。`DefaultHubDispatcher` 的
  `[Authorize]` 方法会在调用前检查策略，并以 `HubInvocationContext` 为资源。
- 本应用 `PushRoom` 只接受 `ChannelReader<SendMessageRequest>`；读取项后校验文本，有效项调用
  `RoomBroker.AcceptMessage`（发送者身份取自 Hub 调用时的会话用户，不信任客户端字段），无效项
  抛 `HubException`，`finally` 结束 Push 租约。正常客户端完成 Channel 后服务端方法正常返回，
  `HubConnectionContext` 发送 `CompletionMessage`，本应用不追加协议级最终回执。测试中客户端
  发送任务在服务端 `HubException` 后观察到 `Completed`（未 fault），说明“错误回执”不能假定
  存在于该客户端任务上；这是 O-06 的观察事实而非最终协议决定。
- 错误/关闭路径：客户端完成流、连接关闭、`HubConnectionContext.Cleanup()` 会
  `StreamTracker.CompleteAll(OperationCanceledException)`；`DispatchMessageAsync` 对绑定失败/
  流错误以 `CompletionMessage` 回报（`ProcessStreamBindingFailure` 等），流式方法异常被
  `StreamAsync` 捕获并转换为 `CompletionMessage.WithError`。

### 5.2 SSE（`GET /rooms/{id}/events` + `Accept: text/event-stream`）

- 同一路径/同一 HTTP 方法在无 `Accept: text/event-stream` 时返回 JSON 历史（`View`），有该
  `Accept` 时返回 `SseSubscriptionResult`（`Pull`）；路由/Endpoint metadata 与 `[Authorize]`
  共用，历史分页模型绑定在 action 前先执行（非法头即使对 SSE 请求也会得到 400）。这回答了
  “HTTP/ASP.NET Core 如何把 GET 历史与流式响应组织到同一 resource”的问题：本应用用内容
  协商在一个 MVC action 内分流，而不是两条不同路由。SSE 分支在 action 中再次检查会话有效，
  并在 action 内完成 `RoomBroker.Subscribe`（订阅失败则在响应开始前返回 404）。
- **.NET 10 有内建 SSE 结果**：`Results.ServerSentEvents<T>(IAsyncEnumerable<T>)` /
  `Results.ServerSentEvents<T>(IAsyncEnumerable<SseItem<T>>)` 返回
  `ServerSentEventsResult<T>`，其 `ExecuteAsync` 设置 `text/event-stream`、禁用响应缓冲、
  从 DI 取 JSON 选项并通过 `System.Net.ServerSentEvents.SseFormatter.WriteAsync` 逐项把
  `SseItem<T>` 写到 `HttpResponse.Body`，取消令牌使用 `HttpContext.RequestAborted` 并传给
  枚举器/写操作。本应用的 `SseSubscriptionResult` 是 MVC `IActionResult` 适配器：内部调用
  `Results.ServerSentEvents<JsonElement>`，由应用提供 `IAsyncEnumerable<SseItem<JsonElement>>`
  （`ready`/`message`/`closed` 事件）和房间订阅生命周期；事件头/格式/请求取消由内建结果与
  `SseFormatter` 承担。
- 应用层仍承担：每个订阅的有界 `Channel` 与慢消费者移除、会话 `SessionRecord.Token` 与
  `RequestAborted`/枚举取消令牌的链接、`ready`/`message`/`closed` 事件语义、慢消费者直接结束
  （不发结构化错误事件）、`finally` 中 `Unsubscribe`/指标/日志。`SseFormatter.WriteAsync` 的
  写入走 Kestrel `HttpResponseStream`/`HttpResponsePipeWriter`，`WriteAsync` 可等待底层管道/
  传输接纳；`RequestAborted` 在客户端断开时取消。SSE 是单向通道；客户端到服务端 Push 由最小
  WebSocket 端点补充，不把 WebSocket 当作 MPTP 抽象。
### 5.3 最小 WebSocket Push（`/ws/rooms/{id}/messages`）

- `app.UseWebSockets` + minimal endpoint `MapMethods(...).RequireAuthorization()`；Cookie 认证在
  HTTP/升级请求上完成，端点再检查 `SessionRegistry`/房间并通过 `RoomBroker.BeginPush` 建租约；
  不接受未登录/不存在房间的升级。
- 文本帧是 JSON `{"text":"..."}`；每个连接一条 Push 流，服务端读取帧、反序列化、校验并
  `AcceptMessage`；空白/非法 JSON/超长等无效项不写入不广播，发送 `InvalidPayloadData` 关闭帧；
  正常关闭用 1000；会话撤销/房间关闭时分别以 `NormalClosure` 描述 `session_revoked`/
  `room_closed` 结束。客户端断开经 `RequestAborted` 清理。
- 重要实现观察：一开始把 `session.Token/lease.ClosedToken` 直接作为
  `WebSocket.ReceiveAsync` 的取消令牌时，取消会进入 socket aborted 状态，服务端无法再发
  关闭帧，客户端看到的是“未完成关闭握手的连接复位”。最终改为“`ReceiveAsync` 只使用
  `RequestAborted`，另用会话/租约令牌与 `Task.Delay` 竞速；取消时先发送关闭帧，再释放”；
  测试因此能观察到 `session_revoked` 的优雅关闭。这属于 WebSocket 取消/关闭的真实边界。
- 背压：WebSocket 的发送/接收依赖传输/管道；本应用没有应用级发送缓冲，`ReceiveAsync` 逐帧
  处理，客户端写满时的压力最终回到 TCP/管道；没有像房间 Pull 订阅那样的有界缓冲策略。

## 6. 身份与默认 Head 自省（O-10/O-11/O-12/O-13 的实现观察）

### 6.1 请求级身份与 `Call`

- HTTP 请求：`AuthenticationMiddleware` 在每个请求开始时解析 Cookie 票据 → `HttpContext.User`；
  `OnValidatePrincipal` 再以 `SessionRegistry` 校验会话 ID（有效旧票据在会话被撤销/过期后
  被拒绝）。`RpcController.Call` 在 action 中通过 `User.GetUserId()` 取身份；同一 HttpClient
  在 alice→bob 登录切换后 `get_profile` 返回 bob，证明身份是**请求级**的。Controller 及
  作用域过滤器从请求作用域解析，响应结束时释放；跨连接状态是应用单例。
- SignalR：`HubConnectionContext.User` 是连接级快照；`DefaultHubDispatcher` 在每个 Hub 调用
  建立作用域/激活 Hub，但不重新认证 HTTP Cookie。本应用在 `OnConnectedAsync` 验证会话并
  登记撤销回调，在 Hub 调用中检查 `SessionRegistry`（`TryGetActive`），并把流/连接链接到
  `SessionRecord.Token`；管理员撤销会话时回调 `Abort` 连接，连接上的所有流被取消并由 `finally`
  清理。这个“连接级用户 + 应用会话撤销”的组合与 MPTP 每连接 service trait 无法拿
  `MptpContext` 的张力形成对照：参考应用必须把请求级身份放在每次请求/调用可见的作用域，
  不能只在连接创建时固化；但如何把该能力提供给 `Call` service 仍是步骤 3 的设计候选，不在
  本文件拍板。

### 6.2 默认 Head 与自省

- ASP.NET Core 没有“按调用者方法集合的默认 HEAD”内建实现；本应用用自定义元数据
  `ChatAccessMethodAttribute` 关联 MPTP 方法语义，用 `EndpointCatalog` 收集
  `EndpointDataSource` 端点，以 `RoutePattern`/`TemplateMatcher` 匹配路径，再用
  `AuthorizationPolicy.CombineAsync` + `IAuthorizationService` 按当前 `HttpContext.User`
  评估端点级 `[Authorize]`/角色策略，输出临时头 `X-Chat-Available-Methods`。默认包含 `Head`。
- 结果：`/auth/sessions`：匿名/普通用户 `Head`、管理员 `Head,View`；`/emoticons/1`：匿名
  `Head`、登录/管理员 `Head,Drop`；`/rooms/1/events`：匿名 `Head`、登录 `Head,View,Pull`；
  `/rpc/user-service`：匿名 `Head`、登录 `Head,Call`；`/admin/overview`：普通用户 `Head`、
  管理员 `Head,View`。`Head` 响应空体、`Content-Length: 0`；action 计数不增加。
- 限制/待评审点：候选枚举依赖应用收集数据源，而不是路由内部 Matcher 查询；没有资源存在性/
  资源级授权（Q-07 的静态边界）；admin 仍会在 `/emoticons/{id}` 头里看到 `Drop`，但真实删除
  他人表情包会 403；SignalR/WebSocket 方法不在该 HTTP 端点集合中；状态语义采用“有候选路径
  即 200 + 头（至少 Head），无候选才 404”，这些都需要评审确认。

### 6.3 请求头分页绑定（O-12）

- `HistoryPagingModelBinder` 注册在 MVC 的 `IModelBinderProviders` 首位，专门为
  `HistoryPaging` 读取 `Mptp-History-After-Seq`/`Before-Seq`/`Limit`/`Order`，检查重复头、空值、
  非整数/负数、范围、排序值，错误写入 `ModelState`；`[ApiController]` 的
  `ModelStateInvalidFilter` 在 action 前返回 400。业务 action 只接收强类型
  `HistoryPaging`，不遍历原始头表。响应体 `{items,nextSeq,latestSeq,order}` 给出游标；
  升序用 `NextSeq` 作 `After-Seq`，降序作 `Before-Seq`。
- 这验证了“请求头 → 强类型 handler 参数”在 ASP.NET Core 中可通过自定义模型绑定实现；但
  它仍是应用代码，不是内建的头 schema/参数来源语法。对 R-BIND-02 的启示是：需要声明式
  请求头/查询/Cookie 参数来源（计划见步骤 3），而不是要求业务手写 `headers()`。

### 6.4 浏览器端与服务端策略边界（O-13）

- 浏览器只做 `fetch`/SignalR/WebSocket：Cookie 由浏览器按同源自动携带；收到 401 后页面只展示
  挑战信息并等待用户登录，不做自动重试；SignalR 的 `withAutomaticReconnect` 是传输连接重连，
  不是 401 认证重试；没有 Cookie jar 插件、凭据提供器、singleflight 或预算实现。
- 服务端把认证/授权/挑战/会话撤销放在 ASP.NET Core 处理器、中间件与资源授权层；客户端
  “策略”在浏览器侧几乎为空。这与 `mptp_rpc` 插件客户端（`PluggableMptpClient`）把 Cookie/
  凭据/尝试策略放在客户端的路线不同，不能把本应用的浏览器边界当作框架客户端结论。

## 7. `T1.5 O-01`–`O-13` 观察记录

| 编号 | 步骤 2 观察 | 步骤 3 待核对/候选 |
| --- | --- | --- |
| `O-01` | 端点级 `[Authorize]`/角色策略与资源级 `IAuthorizationService`+handler 分离；管理员只在会话管理有特权（会话列表/删除），删除他人表情包/房间 403；没有内建所有者抽象，业务定义 `EmoticonResource`/`RoomResource`/`SessionResource` | 判断 `mptp_serving` 是否具备通用资源授权扩展点，或不强制平台组件；不要内置业务 `RoomManager` |
| `O-02` | 端点路由下 `[Authorize]` 元数据由 `AuthorizationMiddleware` 消费；MVC 在 endpoint routing 时不生成 `AuthorizeFilter`；自定义 `ChatAccessMethodAttribute` 由应用中间件读取；动作过滤器普通顺序在模型状态过滤器之后 | 核对 `EndpointMetadata`/`TrMiddleware` 是否足以承载切面关联；不要直接把 ASP.NET 类名搬成 MPTP 设计 |
| `O-03` | 路由约束会导致不匹配（通常 404）；不写约束时非法值进入模型绑定 → 400 且 action 不执行；`ModelStateInvalidFilter` Order=-2000 先短路；头绑定器错误也在 action 前 400 | 核对 MPTP 路由参数解析/绑定失败统一 400 的最小补齐；参数来源组合规则待设计 |
| `O-04` | 同一用户重复订阅各自独立，参与者按用户去重；SignalR 组按连接记录；连接断开清理组；没有用户→连接注册表内建，会话撤销由应用回调/令牌实现 | 判断框架是否需要身份聚合/撤销注册表，或留给应用；不要以 SignalR 组当安全边界 |
| `O-05` | 房间 Pull 订阅有界 Channel 满 → 移除订阅者并完成 `SlowConsumerException`；SSE 只断流；SignalR Pull 会以 `HubException` 结束；Kestrel/SignalR 缓冲与传输背压分层，未证明浏览器端到端背压 | 对照 `mptp_smux` suffix 流有界写、取消/错误语义；Q-08 工作默认待评审 |
| `O-06` | SignalR 客户端到服务端流正常完成无应用回执；服务端无效项 `HubException` 后客户端 `SendAsync` 任务观察为 `Completed`（未 fault）；WebSocket 无效项以关闭码表达；SSE 无最终状态 | 判断 MPTP Push 结束/错误是否需要协议语义；不要以 ASP.NET/SignalR 的完成消息直接定稿 MPTP |
| `O-07` | 临时专用头 `X-Chat-Available-Methods` 逗号分隔 MPTP 方法名；有候选路径即 200（含 Head）、无候选走 404；不解析资源/不检查资源存在性；不覆盖 Hub/WebSocket 方法 | 形成 Head 最终头键/schema/状态语义评审；资源级自省是否/如何只读解析待定 |
| `O-08` | 参考应用未实现/未假定 Rust `ClientProxy`/`PluggableMptpClient` typed 接缝；浏览器端只展示服务端契约 | 以步骤 3 执行日 HEAD 与 #12 状态核对；区分现状缺失与计划内补齐 |
| `O-09` | 仅内存单进程，无外部 MQ/数据库/多实例 | 不进入核心缺口矩阵；需求出现再评审 |
| `O-10` | MVC：请求级 `HttpContext.User` + 请求作用域 DI；动作/控制器按请求解析；`get_profile` 同连接切换用户即返回新身份。SignalR：连接级 `User` 快照 + 每调用作用域，需应用会话注册表/回调撤销；Hub 实例按调用不持久，连接级数据放 `Items` | 对照每连接 `Call` service + 无 `MptpContext` 的张力；候选包括每请求服务视图、非线上上下文参数、dispatcher 作用域注入、应用请求作用域；**不在本文选定** |
| `O-11` | `EndpointDataSource` 可枚举端点/元数据；`AuthorizationPolicy.CombineAsync`/`IAuthorizationService` 可在不执行 action 时评估端点策略；但没有按路径列候选/按调用者过滤的内建查询面；405 Allow 是 HTTP 方法并集 | 核对 `RadixRouter` 是否需要“按路径列全部端点/方法/元数据”查询面及与执行匹配分离；候选/不变量待步骤 3 |
| `O-12` | 自定义 `IModelBinderProvider` 将头绑定为 `HistoryPaging`；缺失/重复/非法/越界在 action 前 400；查询串未被使用；头名/schema 临时约定 | 核对 `MptpContext::headers()` 上声明式参数来源与 `rpc_svc_macro` 的目标语法；不要照搬 ASP.NET 模型绑定内部 |
| `O-13` | 浏览器 Cookie 自动携带但无自动 401 重试；SignalR 自动重连不等于认证重试；没有 C# 插件/typed 客户端；服务端策略边界清楚 | 核对 `PluggableMptpClient` 与 typed `Call`/`Pull`/`Push` 接缝（#12），区分结构性缺口与计划内迁移 |

### 7.1 Q-01 字面歧义记录（需评审）

`2026-12-19-1516-rpc-framework-open-questions.md` Q-01 选项 A 原句包含“创建收尾时仍无活跃流则
房间关闭”。交接提示词摘要则写“创建请求不自动保活”；`S-E2E-04` 的可运行流程是 Alice 创建
房间后再参与/订阅。本应用按交接提示词与 E2E 流程实现为：**创建请求不计参与者、创建时不立即
关闭；首次参与者出现后，移除最后一名参与者时原子关闭并删除历史**；并发竞态测试验证了
最后离开/新订阅的一致结果。若要求“创建完成且仍无流就立即关闭”，Demo 的“创建后订阅”流程
将无法成立，需要先回流 Q-01 与 E2E 场景确认；本轮没有擅自改写 T1.5。

## 8. 从参考应用反推的隐藏需求（候选，非定稿）

> 以下都是步骤 2 观察后对 `mptp_rpc` **可能缺少或需要显式提供**的机制的候选列表，关联
> `C-*`/T1.5 O 编号；不得直接等同于 ASP.NET Core 组件名，也不作为步骤 3 的结论。

1. **请求级身份/状态注入到 `Call` service（H-01）**：ASP.NET Core 让每个 HTTP 请求的
   `HttpContext.User` 与请求作用域服务可达，而 `Call` service 当前是每连接实例且方法拿不到
   `MptpContext`（`R-CTX-01`/`C-AUTH-02`/`C-STATE-01`，O-10）。需要可组合的请求级上下文/
   状态入口及生命周期契约；参考应用不决定是每请求视图、上下文参数还是作用域句柄。
2. **按路径的候选端点/元数据查询与授权只读评估（H-02）**：默认 Head 要在不执行业务 handler
   的前提下取同资源候选端点、方法集合与元数据，并复用授权判定（`C-ROUTE-03`/`C-PIPE-01`，
   O-11）。`RadixRouter` 现有单方法匹配/静态 Allow 并集不足；需要可复用的查询面或独立
   自省入口。
3. **声明式请求输入绑定（H-03）**：请求头、Cookie、查询/分页参数到强类型 handler 参数的
   声明式绑定与统一 400（`C-BIND-02`/`C-MACRO-04`，O-12）；否则业务会退回手写头表遍历。
4. **每条订阅/流独立的有界缓冲与慢消费者策略（H-04）**：房间 fan-out 不应靠无界队列；
   缓冲满时如何断开/拒绝/阻塞应可配置且可观察（`C-STREAM-01`/`C-TRANSPORT-02`，O-05/Q-08）。
5. **流、连接、会话的关联与撤销级联（H-05）**：会话撤销/过期、连接断开、主动取消要有
   可发现的关联与清理钩子；参考应用由应用注册表/回调/链接取消实现（`C-AUTH-04`/
   `C-STREAM-02`，O-04/O-10）。
6. **流开始后的错误/结束/最终状态语义（H-06）**：SSE/WebSocket/SignalR 对“流中途错误、
   正常结束、无效项、是否最终回执”的表达各不相同且无统一状态；MPTP suffix 流需要明确语义
   （`C-RESP-02`/`C-ERROR-01`/`C-STREAM-01`，O-05/O-06）。
7. **资源级授权与可复用授权策略（H-07）**：端点粗粒度策略与“调用者 + 操作 + 资源”授权分离，
   授权结果供自省复用（`C-AUTH-03`/`C-PIPE-01`，O-01/O-02/O-11）。ASP.NET Core 提供
   `IAuthorizationService`/handler，但资源抽象与默认资源由应用定义；MPTP 需要对应的扩展点或
   明确留给应用。
8. **默认 Head 的协议载体与状态语义（H-08）**：请求头/结构头表达可用方法集合、空体、无副作用
   与 404/401/403/空集合的选择需要评审；参考应用的临时头不能成为最终协议（`C-RESP-01`/
   O-07）。
9. **取消传播与请求/流生命周期分离（H-09）**：普通请求的取消/超时与长流生命周期不能互相
   误用；会话撤销要能传播到等待/写流点（`C-CONSTRAINT-01`/`C-STREAM-02`，O-10/O-13）。
10. **可观察生命周期且不泄漏敏感信息（H-10）**：流/连接/会话/广播/丢弃/清理事件、认证失败
    可测试，但不输出凭据、Cookie、消息正文（`C-OBS-01`/`R-OBS-01`）。
11. **路由参数解析失败的一致状态（H-11）**：路由不匹配（404）与参数解析/绑定失败（400）
    需要明确区分和统一策略（`C-BIND-01`/`C-ROUTE-02`，O-03）。
12. **客户端 typed 入口与插件策略的运行期接缝（H-12）**：浏览器参考应用的 Cookie 自动携带
    不等价于 MPTP 的 Cookie/凭据/尝试策略插件；`ClientProxy`/typed 流 helper 与
    `PluggableMptpClient` 的接缝是步骤 3 的核对项（`C-CLIENT-02/03/04`，O-13/#12），不在
    本步骤解决。

## 9. 未实现、不适用与待评审项

- **不适用（参考应用为 C#、不是 MPTP 实现）**：`R-MACRO-01`–`R-MACRO-06`、
  `C-MACRO-01`–`C-MACRO-07`、`C-RPC-01`–`C-RPC-04`、`C-PROTO-01`/`03`/`04` 的 MPTP 线格式/
  类型头部分；没有 Rust 宏、denco、类型 ID、suffix 对象边界、allocator/no_std 约束。原因与
  实际可对照的 C# 形状见 §2/§3。
- **未实现（P2/可选或锁定路线排除）**：`R-PERF-01`（未引入 RateLimiter/配额/流租约）、
  `R-PLATFORM-01`（无持久化/集群/外部 MQ）、`C-OPTIONAL-01`/`C-OPTIONAL-02`。
- **部分实现/已知差异**：`R-BIND-03` 的上传是 `IFormFile`+内存缓冲而非流式/分块；`R-ROUTE-01`
  没有根兜底 handler/运行期路由增删/每连接 router；`R-RESP-01` 的响应头没有 MPTP 式 pending
  headers 缓冲（依赖中间件顺序与响应开始前写头）；`R-RESP-02`/`R-STREAM-03` 的流后错误/结束
  语义按各协议分别观察，未形成统一 MPTP 语义；`R-STREAM-01` 的应用级慢消费者策略只作用于
  房间 Pull 订阅 Channel，未证明 SignalR/浏览器端到端背压；`R-API-05` 只实现端点级静态
  自省（Q-07 边界），不检查资源存在性/资源级授权，不覆盖 Hub/WebSocket 方法。
- **暂未纳入自动化**：没有提交浏览器自动化测试；浏览器页面由一次 Chromium + Playwright
  冒烟验证（脚本在 `.tmp`）。服务端行为由 29 个真实 Kestrel 端口测试覆盖。
- **未观察的框架行为**：415/413（错误 Content-Type/超过 Kestrel 上限）未写验收测试，本文只
  记录其与 MPTP 统一 400 的潜在差异；Kestrel Cookie 数据保护密钥在无持久化环境使用临时
  密钥（重启后旧 Cookie 无法解密），与生产部署无关；HTTP/2 下连接头等限制未测试。
- **待评审/回流**：Q-01 创建收尾字面歧义（§7.1）；默认 Head 的最终载体/状态/资源级边界
  （O-07）；流错误/回执最终语义（O-05/O-06）；SignalR 组/连接撤销是否抽象成框架机制、插件
  客户端 typed 接缝（O-04/O-13）；是否把某些应用拼装（SSE 事件/订阅语义、慢消费者、会话撤销注册表）
  上升为框架能力。上述均不构成本阶段对 `mptp_rpc` 的设计定稿。

## 10. 下一步（步骤 3 之前）

1. 由用户评审本步骤 2 产出，特别是 §8 隐藏需求、§9 待评审项和 Q-01 字面歧义；
2. 步骤 3 再按 `R-*`/`C-*` 对当前 HEAD 与 issue 状态做代码级缺口判定，区分参考应用观察与
   `mptp_rpc` 现状；
3. 步骤 3 若决定进入实现，再按项目纪律将设计决定发布到 GitHub issue；本阶段没有创建 issue。
