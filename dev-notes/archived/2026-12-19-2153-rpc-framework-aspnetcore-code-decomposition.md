# 代码拆解：ASP.NET Core 参考应用中的框架能力、组合胶水与 mptp_rpc 对应物

> 状态：**步骤 2 定向重写产出（2026-12-19，待用户评审）**。本文是“代码拆解”文档，不是
> 工作总结、测试报告、浏览器验证报告或 ASP.NET Core 教程。它只回答三个问题：参考应用
> 实际调用了哪些 ASP.NET Core 机制；这些机制如何组合成一个应用；对 `mptp_rpc` 的 Rust
> 实现意味着什么。
>
> 基线：开工时 `git status` 为空，HEAD `a8f7fb3`（`docs(dev-notes): 统一日期优先文件名并
> 更新README索引与引用`；用户已在此前归档 `a856a92` 的旧笔记）。相关开放 issue：
> [#12](https://github.com/ljsnogard/mptp_rpc/issues/12)（typed 操作接入插件客户端，OPEN）、
> [#14](https://github.com/ljsnogard/mptp_rpc/issues/14)（通用请求 Builder，已实现待验收，OPEN）。
> 本轮**只写文档**：不修改 Rust 代码、`rpc_svc_macro`、协议语义，不创建 GitHub issue。
>
> ASP.NET Core 运行时版本：`10.0.15`；下文源码路径与行号按 `dotnet/aspnetcore` tag
> `v10.0.15` 核对。参考应用调用点按 `external/aspnetcore-chat/src/AspNetCoreChat/` 的实际源码
> 核对。`rpc_svc_macro` 当前不在 workspace，本文只按 `DESIGN_BLUEPRINT.md` 的目标形状讨论
> 宏的职责，不把它当作已完成或可测试的现状。
>
> 旧版步骤 2 主文档与源码文档保留作历史参考；方向与本文不同：
> [`2026-12-19-1830-rpc-framework-aspnetcore.md`](2026-12-19-1830-rpc-framework-aspnetcore.md)、
> [`2026-12-19-1830-rpc-framework-aspnetcore-source.md`](2026-12-19-1830-rpc-framework-aspnetcore-source.md)。
>
> **2026-12-22 基线校准**：当前 `mptp_rpc` HEAD `222addd` 已合入 `#15`（OPEN，待验收）。
> 正文 §2.3、§2.6、§2.7、§3.3、§3.4、§4 中关于 `S`/`R` 泛型、身份未写入等“现状”是
> `a8f7fb3` 的历史快照；当前事实、PEBB 广播候选与步骤 3 优先级见
> [基线校准](2026-12-22-1308-rpc-framework-baseline-calibration.md)；路线跟踪 issue
> [#16](https://github.com/ljsnogard/mptp_rpc/issues/16)。

## 0. 结论与阅读方式

### 0.1 先给结论

1. **参考应用真正依赖的 ASP.NET Core 核心调用面**集中在：宿主/Builder 与 DI 生命周期、
   Endpoint Routing 与端点元数据、Controller/MVC 的动作发现与调用、Cookie 认证、
   策略与资源授权、模型绑定/验证、中间件/过滤器顺序、EndpointDataSource 自省，以及
   Hosted Service 生命周期。SignalR、SSE、WebSocket 和房间广播是**参考应用的实时传输与
   业务实现**，不是本文要推导的框架核心。
2. **ASP.NET Core 的组合方式是“一个应用级对象 + 一张端点表 + 一个请求级作用域”**：
   `WebApplicationBuilder` 负责注册服务/配置/日志并构建宿主，`WebApplication` 同时是
   宿主、中间件管线和 `IEndpointRouteBuilder`；请求到来时先由路由选出 Endpoint，再按
   装配顺序跑中间件，最后进入 Endpoint 的 `RequestDelegate`（MVC 时是
   `ControllerActionInvoker`）。身份、请求状态、模型绑定结果和响应都挂在
   `HttpContext`/请求作用域上，端点元数据是中间件、授权和服务端自省之间的共同接口。
3. **`mptp_rpc` 已经有“半张骨架”**：`mptp_serving` 已有 `Endpoint`、类型化
   `EndpointMetadata`、`RadixRouter`、`TrMiddleware`/`Pipeline`、`MptpContext`、
   `AuthMiddleware`/`RequireAuth` 与 `pending_headers`；`rpc_core_v1` 已有 typed
   `Call`/`Pull`/`Push` 与类型头；客户端有插件体系。它缺的主要不是“再写一遍路由”，
   而是**应用级装配入口、请求级身份注入、资源级授权位置、声明式请求绑定、候选端点/
   默认 `Head` 的自省入口，以及连接/会话/流的生命周期接线**。
4. **胶水不应全部塞给框架核心，也不应让应用重复写**：建议的粗分是——框架核心提供
   通用机制与装配抽象（路由、元数据、管线、认证/授权机制、上下文/状态、响应收尾、
   自省查询、生命周期钩子）；宏负责把声明展开成端点/参数绑定/`install_into`/客户端代理
   和元数据关联；应用负责共享业务状态、策略实现、资源授权判断、会话/房间注册表、流
   缓冲与广播、传输/运行时选择、配置与观测实现。完整 DI 容器、MVC 过滤器、MVC
   `IActionResult`、SignalR/SSE/WebSocket 等不应直接搬进核心。
5. **以下问题需要用户确认，本文不拍板**：应用装配入口放在核心还是外层；`Call` service
   如何取得请求级身份；资源授权是否由框架提供扩展点；请求头等参数是宏声明还是通用
   binder；默认 `Head` 的 API/状态/资源级边界；连接/会话/流生命周期的归属。
   详见 §5.3。

### 0.2 标记与证据口径

- **事实/证据**：参考应用的具体调用点、ASP.NET Core v10.0.15 源码路径/行号、
  `mptp_rpc` 当前符号/文件/测试。没有读到的源码不写成“已验证”。
- **现状**：`mptp_rpc` 已经存在的符号与行为；**候选**：本文建议、但需要评审的设计形状；
  **目标能力（暂无符号）**：设计稿/需求中存在，当前没有可核对符号的能力。
- 本文不替步骤 3 给 `C-*` 打“已支持/部分支持/缺失”的最终结论；文中“需补齐”均指
  **代码拆解与最小候选**，不是定稿。步骤 3 仍需按执行当时的 HEAD、issue 状态与完整
  需求矩阵复核。
- 需求、能力与开放问题的编号沿用：
  [`R-*`](2026-12-19-1248-rpc-framework-requirements-r.md)、
  [`C-*`](2026-12-19-1315-rpc-framework-capabilities.md)、
  [`T1.5 Q-*/O-*`](archived/2026-12-19-1516-rpc-framework-open-questions.md)。

## 1. 参考应用实际调用了哪些 ASP.NET Core 能力和源码入口

### 1.1 调用面总表

以下按“通用问题”归类，而不是按 ASP.NET Core 目录做百科。调用点行号来自参考应用源码；
ASP.NET Core 路径相对 `dotnet/aspnetcore` 仓库根（tag `v10.0.15`），带 `runtime` 前缀的
路径来自 `dotnet/runtime` 的同名 tag。为控制表格宽度，1.1/1.2 中部分源码条目只写文件名；
完整仓库路径见 §6.1。

| 关注点 | 参考应用的调用点 | 它解决的通用问题 | ASP.NET Core 源码入口 | MPTP / `mptp_rpc` 对应 | 归属（候选） |
| --- | --- | --- | --- | --- | --- |
| 宿主、配置、DI、日志 | `ChatApp.cs:28-37`（`CreateBuilder`、`Configure<ChatOptions>`）；`:74-84`（Singleton/Scoped/HostedService）；`Program.cs:4-7`（`RunAsync`） | 把服务注册、配置、日志、托管宿主与请求作用域组合成一个可运行应用；管理启动/停止与对象寿命 | `src/DefaultBuilder/src/WebApplicationBuilder.cs:22,334-386`；`WebApplication.cs:25,44-59,83-84,181-184`；`src/Http/Http/src/Features/RequestServicesFeature.cs:31-48`；`src/Hosting/Hosting/src/Internal/HostedServiceExecutor.cs:8-35`；runtime `src/libraries/Microsoft.Extensions.Hosting.Abstractions/src/BackgroundService.cs:13,40-58` | `MptpServlet` 每连接一个、`RadixRouter` 每连接构建，没有应用级宿主/装配对象；`S`/`R` 是显式状态而非容器解析 | **框架核心提供装配/生命周期机制；宿主/运行时实现可留给应用或可选扩展** |
| 端点路由、方法匹配、405 | `ChatApp.cs:144-149`（`UseRouting`、`MapControllers`）；`:150-173`（`MapHub`、`MapMethods`、`MapGet`）；`RoomsController.cs:94-97` 等特性路由 | 在请求阶段按路径和方法选择端点；路径存在但方法不允许时形成 405 与方法并集，而不是执行业务代码 | `src/Http/Routing/src/EndpointRoutingMiddleware.cs:53-147`；`EndpointMiddleware.cs:33-89`；`Matching/HttpMethodMatcherPolicy.cs:78-157,380-394`；`EndpointDataSource.cs:14-26`；`CompositeEndpointDataSource.cs:17-76` | `RadixRouter::match_route` 已是同一层语义；`MatchOutcome::MethodNotAllowed { allowed }` 与 `EndpointSet::allowed()` 已是方法并集；`K_TMP_ALLOW_HEADER_KEY` 是临时 `Allow` 头 | **核心已有，不重造**；默认 `Head` 需要额外的自省/方法兜底入口 |
| MVC 控制器发现与动作调用 | `ChatApp.cs:46-73`（`AddControllers`、`AddApplicationPart`、API 行为、过滤器）；`AuthController.cs:15-16`、`RoomsController.cs:8-9`、`EmoticonsController.cs:8-9`、`RpcController.cs:12-13` | 由控制器/动作声明生成端点，按请求创建控制器并运行动作、过滤器、结果；`[ApiController]` 把 API 行为固定下来 | `src/Mvc/Mvc/src/MvcServiceCollectionExtensions.cs:83-139`；`src/Mvc/Mvc.Core/src/Builder/ControllerEndpointRouteBuilderExtensions.cs:27-39`；`Routing/ControllerActionEndpointDataSource.cs:65-132`；`Routing/ControllerRequestDelegateFactory.cs:66-110`；`Infrastructure/ControllerActionInvoker.cs:61-248`；`Infrastructure/ResourceInvoker.cs:293-429` | 目标宏 `#[rpc(interface)]`/`#[rpc(service)]` 生成 `TrEndpointHandler` 与 `install_into`；当前没有 MVC 式控制器发现，也没有反射扫描 | **核心提供端点/handler 契约；宏生成控制器/服务端点与注册；发现方式改为显式安装** |
| Cookie 认证与每请求身份 | `ChatApp.cs:86-124`（`AddAuthentication(...).AddCookie`、Cookie 选项与事件）；`AuthController.cs:74-92,96-107`（`SignInAsync`/`SignOutAsync`）；`RpcController.cs:50-61`（`User.GetUserId()`） | 从请求凭据还原主体；把主体放到当前请求可访问的位置；签发/清除 Cookie；控制挑战/拒绝时的响应 | `src/Security/Authentication/Core/src/AuthenticationMiddleware.cs:40-75`；`src/Security/Authentication/Cookies/src/CookieAuthenticationHandler.cs:201-226,292,382,468-484`；`CookieAuthenticationEvents.cs:45-66`；注册入口 `CookieExtensions.cs:25-81`、`AuthenticationServiceCollectionExtensions.cs:19-30` | `mptp_serving::auth::extract_credentials`、`TrAuthVerifier`、`AuthMiddleware`、`RequireAuth`、`issue/clear_auth_token_cookie_header`；`AuthMiddleware` 验证成功后**没有把 `AuthIdentity` 写入请求状态** | **核心提供验证/挑战机制；应用提供会话库与验证器**；身份注入是待确认缺口 |
| 端点授权与资源授权 | `ChatApp.cs:125-133`（`AddAuthorization` + 两个策略）；`Authorization.cs:15-72`（Requirement/Handler）；`EmoticonsController.cs:134-141`、`RoomsController.cs:74-80`、`AuthController.cs:142-149`（资源加载后 `AuthorizeAsync`） | 端点级粗粒度策略在业务前短路；资源级“调用者 + 操作 + 资源”在资源加载后判定；401 与 403 区分 | `src/Security/Authorization/Policy/src/AuthorizationMiddleware.cs:93-195`；`PolicyEvaluator.cs:94-108`；`src/Security/Authorization/Core/src/DefaultAuthorizationService.cs:62-87`；`AuthorizationHandler.cs:13-66`；`AuthorizationApplicationModelProvider.cs:35-40`；`PolicyServiceCollectionExtensions.cs:43-65` | `RequireAuth` 可表达已认证/scope；没有通用资源授权服务入口；`AuthIdentity` 未传递；`mptp_wire` 的 `AuthChallenge` 已存在 | **核心提供端点策略/挑战机制；资源授权可作为核心扩展或应用职责，需确认** |
| 中间件管线与 MVC 过滤器 | `ChatApp.cs:137-149`（异常、静态文件、WebSocket、路由、认证、日志、Head、授权）；`ActionTraceFilter.cs:23-40`；`RequestLogMiddleware.cs:28-46`；`ExceptionHandlingMiddleware.cs:19-37` | 固定顺序、前置短路、后置收尾；把横切策略从业务动作中分离；请求日志/异常边界 | `src/Http/Routing/src/Builder/EndpointRoutingApplicationBuilderExtensions.cs:39-62,88-113`；`EndpointMiddleware.cs:41-45`（元数据必须被消费的检查）；`Infrastructure/ResourceInvoker.cs:293-429`；`Infrastructure/ControllerActionInvoker.cs:87-244` | `TrMiddleware`/`Pipeline` 已是洋葱模型，支持 `next` 前后与短路；`AuthMiddleware` 依赖装配者放入管线；没有 MVC 过滤器模型，也没有“端点声明了策略但没人消费”的检查 | **核心保留洋葱管线；不复制 MVC 过滤器；是否加“策略未消费”检查待确认** |
| 请求绑定、验证、400/404/405 | `HistoryPaging.cs:48-98`（自定义头模型绑定器）；`Models.cs:66-80`（验证特性）；`ChatApp.cs:55-72`（`InvalidModelStateResponseFactory`）；`EmoticonsController.cs:60-101`（`[FromForm]`/`IFormFile`）；`RoomsController.cs:97`（路由参数 `long roomId`） | 把路径、头、Cookie、JSON、表单/上传输入转成强类型参数；在业务前完成验证；错误在进入 action 前统一返回 400 | `src/Mvc/Mvc.Core/src/ModelBinding/ParameterBinder.cs:84-168`；`ModelStateInvalidFilter.cs:17-79`；`ApplicationModels/ApiBehaviorApplicationModelProvider.cs:14-75`；`ControllerActionInvoker.cs:61-85`（绑定先于动作过滤器）；`AuthorizationApplicationModelProvider.cs:35-40`（endpoint routing 下 `[Authorize]` 不转成 MVC 过滤器） | `MptpContext::route().get_typed`、`headers()`、`req_body_async()` 是原始入口；没有声明式头/Cookie/分页绑定，也没有“解析失败统一 400”的宏/框架层 | **核心提供读取/解析原语；宏声明参数来源并生成 400 路径；验证与上传格式由应用决定** |
| 响应、无体回复、错误映射 | `AuthController.cs:107,157`（`NoContent`）、`:63`（`Unauthorized`）、`:148`（`Forbid`）；`EmoticonsController.cs:49-52`（`File`）；`AuthChallenge.cs:16-25`（挑战头）；`ExceptionHandlingMiddleware.cs:25-37`（未开始响应才写 500） | 用结果对象表达状态/头/体；在响应开始前写挑战/Set-Cookie；不能在响应开始后改状态码 | `src/Http/Http.Results/src/ServerSentEventsResult.cs:21-63`（SSE 结果作为应用/传输对照）；`AuthorizationMiddleware.cs:193-195` 与 `PolicyEvaluator.cs:94-108`（挑战/拒绝结果）；`EndpointMiddleware.cs:60-85`（执行 Endpoint 的 RequestDelegate） | `MptpContext::response`、`pending_headers`、`reply_written`；`rpc_core_v1::RpcError::status`、`TrReplyError`；客户端 `call_endpoint_no_body_async` 处理 `Head`/`Drop` | **核心已有响应收尾/错误状态映射；不复制 `IActionResult`/`ControllerBase`** |
| 端点数据源与自省 | `EndpointCatalog.cs:17-40`（收集 `EndpointDataSource`）；`DefaultHeadIntrospectionMiddleware.cs:46-156`（枚举、路径模板匹配、授权评估）；`ChatAccessMethodAttribute.cs:31-41` | 让中间件/服务能读取“同一路径的所有候选端点与元数据”，并按调用者做无副作用的可用方法判断 | `EndpointDataSource.cs:21-26`（`Endpoints`）；`EndpointMetadataCollection.cs:73-107`（`GetMetadata`/`GetOrderedMetadata`）；`DefaultHeadIntrospectionMiddleware` 使用 `AuthorizationPolicy.CombineAsync` + `IAuthorizationService.AuthorizeAsync(user, resource: null, policy)` | `EndpointMetadata` 已有类型化读取；`RadixRouter` 只公开单个匹配结果，不公开全部候选；`MethodNotAllowed` 在 `serve_handler_` 中直接写 405，**不进入 `Pipeline`** | **核心需补候选查询/方法兜底入口；自省格式与资源级边界需评审** |
| Hosted Service、后台任务、配置与观测 | `ChatApp.cs:31,41-44,74-84`（日志过滤、Kestrel、Singleton、HostedService）；`SessionCleanupService.cs:11-54`；`ChatMetrics.cs`；`ChatOptions.cs` | 应用级生命周期、后台扫描、配置注入、日志/指标；启动/停止时协调所有后台服务 | `HostedServiceExecutor.cs:8-35`；runtime `BackgroundService.cs:13,40-58`；`WebApplicationBuilder.cs:334-386`；`WebApplication.cs:44-59,181-184` | 没有宿主/启动停止/配置/日志抽象；只有 `RadixRouter::with_error_hook` 观测错误；后台任务由调用者自己管理 | **可选扩展或应用职责；核心只需生命周期钩子/错误观测点，不绑定运行时** |
| SignalR / SSE / WebSocket（仅抽象对照） | `ChatApp.cs:84,150-172`；`ChatHub.cs:43-69,88-191,197-268`；`SseSubscriptionResult.cs:41-130`；`WebSocketPushEndpoint.cs` | 长连接、连接/调用级状态、流取消、会话撤销和清理；跨连接广播 | `src/SignalR/server/Core/src/HubConnectionHandler.cs:108-157`；`HubConnectionContext.cs:81-153`；`HubEndpointRouteBuilderExtensions.cs:26-70`；`ServerSentEventsResult.cs:21-63` | `ServingSession` 每请求一个、`MptpServlet` 每连接一个、reply/request suffix 流；`RequestCancel`/`router.cancel_source()`；没有通用会话注册表或撤销级联 | **应用/传输实现，不升级为框架核心**；核心只保留取消传播、生命周期钩子、有界流契约 |
| Minimal API、静态资源与浏览器入口 | `ChatApp.cs:138-143`（静态文件/WebSocket）；`:151-173`（`MapMethods`/`MapGet`）；`wwwroot/` | 用最小端点/静态页承载浏览器和 WebSocket 对照；展示另一种端点注册方式 | `EndpointRouteBuilderExtensions.cs:65-70,146-155`；`HubEndpointRouteBuilderExtensions.cs:26-70`；`WebApplication.cs:83-88`（`DataSources`） | 手写 `TrEndpointHandler` 可覆盖不受宏支持的路由/头/流；参考应用证明 hand-written escape hatch 必要，但不引入 ASP.NET 式 minimal API 参数注入 | **应用/传输选择；宏未覆盖时保留手写端点** |

### 1.2 从调用点到源码入口的关键链路

#### 1.2.1 `AddControllers`/`MapControllers` 与 MVC 动作

`ChatApp.cs:46-73` 调用 `AddControllers(...)` 并追加 `IApplicationModelProvider`/过滤器配置。
`MvcServiceCollectionExtensions.AddControllers` 的核心注册在 `MvcServiceCollectionExtensions.cs:83-139`
（`AddControllersCore` 内部组合 `AddMvcCore`/`AddAuthorization` 等）。

映射时，`ChatApp.cs:149` 的 `app.MapControllers()` 进入
`ControllerEndpointRouteBuilderExtensions.cs:27-39`，取得或创建
`ControllerActionEndpointDataSource`（`ControllerActionEndpointDataSource.cs:20-38,65-132`）。
MVC 的动作描述由 `ControllerActionDescriptorProvider` 产生（`ControllerActionDescriptorProvider.cs:30-79`），
端点的 `RequestDelegate` 由 `ControllerRequestDelegateFactory.CreateRequestDelegate` 创建
（`ControllerRequestDelegateFactory.cs:66-110`），每个请求 new 一个 `ControllerActionInvoker` 并
`InvokeAsync`。动作执行时：

- `[Authorize]`/`[AllowAnonymous]` 等属性会进入动作的 endpoint metadata（`ActionEndpointFactory.cs:331-370`）；
- 由于 `MvcOptions.EnableEndpointRouting` 默认开启，`AuthorizationApplicationModelProvider`
  明确不在 MVC 中把这些属性转成 `AuthorizeFilter`（`AuthorizationApplicationModelProvider.cs:35-40`），
  真正执行它们的是 `AuthorizationMiddleware`；
- 控制器工厂、参数绑定、过滤器顺序由 `ControllerActionInvoker`/`ResourceInvoker` 状态机决定
  （`ResourceInvoker.cs:293-429`、`ControllerActionInvoker.cs:61-248`）。

**对 MPTP 的直接含义**：ASP.NET Core 的“属性路由 + 方法级元数据”依赖控制器描述符和
endpoint metadata 两层；MPTP 的 `#[rpc(interface)]` 目标形态同样要把“方法 → 路径模式 + 方法集合
+ 元数据 + handler”展开为 `Endpoint`，但不需要 MVC 的反射发现、`ControllerBase` 或过滤器模型。
`rpc_svc_macro` 当前不在 workspace；以上仅说明目标职责，不把它当成已完成实现。

#### 1.2.2 Cookie 认证、`HttpContext.User` 与 401/403 的落点

`ChatApp.cs:86-124` 注册 Cookie 认证；`AddCookie` 注册
`CookieAuthenticationOptions` 与 `CookieAuthenticationHandler`（`CookieExtensions.cs:25-81`）。
请求进入 `AuthenticationMiddleware.Invoke` 后：

- 调用默认方案的 `context.AuthenticateAsync`，把结果的主体写入 `context.User`
  （`AuthenticationMiddleware.cs:59-73`）；
- **认证中间件不负责 401/403 短路**，它总是继续调用 `_next`（`:75`）；
- 401/403 在授权阶段由 `PolicyEvaluator`/`AuthorizationMiddleware` 决策：认证失败得到
  `Challenge`，已认证但策略失败得到 `Forbid`（`PolicyEvaluator.cs:94-108`）；
- 挑战/拒绝的最终响应由 Cookie 处理器的 `OnRedirectToLogin`/`OnRedirectToAccessDenied` 事件决定。
  该应用把它们从浏览器重定向改成 `AuthChallenge.Write`（401 + `WWW-Authenticate` + 应用级
  `X-Chat-Auth-Challenge`）和 403（`ChatApp.cs:96-107`、`AuthChallenge.cs:16-25`）。默认 Cookie
  事件在浏览器场景是重定向（登录挑战通常 302；拒绝则重定向到 AccessDenied，或在 AJAX/
  禁用重定向元数据等条件下直接 403，`CookieAuthenticationEvents.cs:45-66`），这是 HTTP
  浏览器语义，**MPTP 不应照搬**。

应用自己的会话库 `SessionRegistry` 通过 `OnValidatePrincipal` 再次检查服务端会话
（`ChatApp.cs:108-123`）：Cookie 票据只承载登录主体，服务端撤销/过期由应用决定。MPTP 已经有
`TrAuthVerifier` 作为验证器，`AuthMiddleware` 负责挑战/拒绝的线上形状；对应的会话签发、
撤销和“有效但已撤销”语义仍需应用提供验证器/存储。`issue_auth_token_cookie_header`/
`clear_auth_token_cookie_header` 只是 Cookie 头 helper，不等同于会话管理。

#### 1.2.3 授权：端点级策略与资源级判定是两段

`ChatApp.cs:125-133` 注册两个策略；`Authorization.cs` 定义 `ResourceOwnerRequirement`/
`SessionDeleteRequirement` 及两个 `AuthorizationHandler`。运行期链路是：

1. `AuthorizationMiddleware` 从当前 Endpoint 的 metadata 读取 `IAuthorizeData`、
   `AuthorizationPolicy` 或 `IAuthorizationRequirementData`，合成策略
   （`AuthorizationMiddleware.cs:105-145`）。
2. 它取请求级 `IPolicyEvaluator` 执行认证与授权；`PolicyEvaluator.AuthorizeAsync` 调用
   `IAuthorizationService.AuthorizeAsync(context.User, resource, policy)`
   （`PolicyEvaluator.cs:94-108`）。默认 `resource` 是 `HttpContext`，并支持通过开关改成
   Endpoint（`AuthorizationMiddleware.cs:183-193`）。
3. `DefaultAuthorizationService` 运行匹配的 `IAuthorizationHandler`，再评估结果
   （`DefaultAuthorizationService.cs:62-87`；`AuthorizationHandler.cs:13-66`）。
4. 没有被中间件消费的策略 metadata 会让 `EndpointMiddleware` 抛错（`EndpointMiddleware.cs:41-45`），
   这是防止“挂了 `[Authorize]` 却忘了 `UseAuthorization`”的保护。

资源级判定发生在业务动作内部：控制器先加载资源（如表情包/房间/会话），再调用
`IAuthorizationService.AuthorizeAsync(User, resource, ChatPolicies.ResourceOwner)`，失败返回
`Forbid()`（`EmoticonsController.cs:134-141`、`RoomsController.cs:74-80`、
`AuthController.cs:142-149`）。这说明：

- 框架核心应提供“认证结果 + 策略评估机制 + 挑战/拒绝状态”；
- “资源是什么、如何加载、本人/管理员如何判定”是应用/领域策略；
- 端点级策略可以在业务前短路，资源级策略必须由知道资源的应用代码触发；
- 默认 `Head` 若要做资源级自省，必须先解决资源只读加载与副作用边界（T1.5 Q-07 的 D 工作默认仍未覆盖这一层）。

#### 1.2.4 模型绑定先于动作；`ModelStateInvalidFilter` 只是动作过滤器

`ControllerActionInvoker` 在进入动作过滤器之前先创建控制器并调用 `BindArgumentsAsync`
（`ControllerActionInvoker.cs:65-84`）。`ParameterBinder` 先执行模型绑定，再执行验证并将错误写入
`ModelState`（`ParameterBinder.cs:84-168`）。`ModelStateInvalidFilter` 是动作过滤器，但 Order 为
`-2000`，在 `OnActionExecuting` 中看到无效状态就设置 `Result` 并短路
（`ModelStateInvalidFilter.cs:17-79`）；因此 `[ApiController]` 场景下非法路径/头/体参数可以在
action 之前得到统一的 400，而普通顺序的动作过滤器不会继续正常执行。`ApiBehaviorApplicationModelProvider`
负责把该过滤器等约定应用到 `[ApiController]`（`ApiBehaviorApplicationModelProvider.cs:14-75`）。

这个顺序对 MPTP 很重要：

- 绑定/验证是“进入业务前的边界”，不能把解析失败留给业务 handler 自己决定；
- 参考应用用自定义 `HistoryPagingModelBinderProvider` 把四个请求头绑定为强类型
  `HistoryPaging`，错误写入 `ModelState`（`HistoryPaging.cs:48-157`），再经上面的统一工厂成为
  400；业务只接收强类型模型；
- 但 ASP.NET 的模型绑定、`ModelState`、`IFormFile`/multipart 是 MVC/HTTP 形状。MPTP 应学习
  “参数来源 + 强类型 + 失败前置 + 统一 400”的不变量，**不应照搬** `ModelState` 或
  `IFormFile`。

#### 1.2.5 端点自省：可枚举的单元是“端点数据源”，不是路由匹配器的单端点

`EndpointDataSource.Endpoints` 是只读端点列表（`EndpointDataSource.cs:14-26`）；
`EndpointMetadataCollection` 提供 `GetMetadata<T>()`/`GetOrderedMetadata<T>()`
（`EndpointMetadataCollection.cs:73-107`）。参考应用在 `ChatApp.cs:177-179` 把所有
`IEndpointRouteBuilder.DataSources` 和 DI 中的 `EndpointDataSource` 收集进 `EndpointCatalog`
（`EndpointCatalog.cs:17-40`），供默认 `Head` 中间件枚举。

`DefaultHeadIntrospectionMiddleware`（`DefaultHeadIntrospectionMiddleware.cs:46-156`）的做法是：

- 只在 HTTP `HEAD` 且当前 Endpoint 没有显式 `HEAD` 元数据时介入（`:48-59`）；
- 遍历 `RouteEndpoint`，用应用自定义 `ChatAccessMethodAttribute` 找到 MPTP 方法，再用
  `RoutePattern`/`TemplateMatcher` 自己匹配路径（`:61-82`，`:126-136`）；
- 对每个候选端点，读取 `IAllowAnonymous`/`IAuthorizeData`，通过
  `AuthorizationPolicy.CombineAsync` + `IAuthorizationService.AuthorizeAsync(user, resource: null, policy)`
  做端点级授权判断（`:94-104`、`:138-156`）；
- 输出 200、空体、临时专用头（`:106-116`），不执行业务动作。

限制也在代码里：它只处理 `IAuthorizeData`/`IAllowAnonymous`，没有覆盖
`AuthorizationPolicy` 直接 metadata 和 `IAuthorizationRequirementData`；`resource: null`
无法满足依赖资源的策略；它还要自己复制路径模板匹配。**ASP.NET Core 只提供了端点枚举、
元数据和授权评估，没有提供“按路径列候选端点/按调用者计算方法集合”的现成查询面**。
这正是 `mptp_rpc` 若要提供默认 `Head` 时必须自己补齐的通用机制。

#### 1.2.6 中间件顺序与“谁先谁后”

`ChatApp.cs:137-149` 的实际顺序是：

```text
异常处理（应用）
  → 默认文件 / 静态文件（应用）
  → UseWebSockets（应用/传输）
  → UseRouting（端点匹配；405 拒绝端点）
  → UseAuthentication（票据 → HttpContext.User；不短路）
  → RequestLog（应用；next 前后）
  → DefaultHeadIntrospection（应用；HEAD 自省）
  → UseAuthorization（Endpoint metadata → 401/403）
  → [WebApplication 自动接入的 EndpointMiddleware]
  → MVC ControllerActionInvoker/ResourceInvoker
       → 控制器工厂、参数绑定/验证
       → 动作过滤器（ModelStateInvalidFilter -2000、ActionTraceFilter 等）
       → 动作、结果过滤器、结果执行
```

`WebApplicationBuilder.ConfigureApplication` 会在应用映射了端点但未显式调用 `UseRouting`/
`UseEndpoints` 时自动补上（`WebApplicationBuilder.cs:395-462`）；本应用显式写了 `UseRouting`，
EndpointMiddleware 仍由应用管线末端接入。`UseAuthentication` 位于 `UseRouting` 之后，
认证处理器可以看到已匹配的 Endpoint（例如 Cookie 重定向的禁用元数据）；`UseAuthorization`
必须位于路由/认证之后、端点在 `EndpointMiddleware` 中执行之前（源码
`EndpointRoutingApplicationBuilderExtensions.cs:27-35,77-88` 的约束）。`EndpointMiddleware`
会在 `IAuthorizeData` 存在而授权中间件没有执行时抛错
（`EndpointMiddleware.cs:41-45`）。

这是“顺序即契约”：MPTP 的 `Pipeline` 也是按装配顺序执行，但当前没有上述元数据消费检查，
也没有把 “route → auth → authorization → handler” 作为核心固定阶段。这个差异在 §3.2 展开。

### 1.3 应用自己拼装的部分（不是框架内建）

以下代码已核对为参考应用自己的组合，不能因为“ASP.NET Core 有同名类”就当作 MPTP 核心：

- **会话存储与撤销**：`SessionRegistry`、`SessionRecord`、`OnValidatePrincipal` 二次校验、
  `SessionCleanupService` 的后台扫描；Cookie 票据本身不提供应用会话的撤销语义
  （`ChatApp.cs:108-123`、`SessionCleanupService.cs`、`SessionRegistry.cs`）。
- **资源级授权**：`ResourceOwnerHandler`/`SessionDeleteHandler`、`EmoticonResource`/
  `RoomResource`/`SessionResource`、`IAuthorizationService.AuthorizeAsync` 的调用点
  （`Authorization.cs`、各 Controller）。
- **默认 `Head` 自省**：`ChatAccessMethodAttribute`、`EndpointCatalog`、
  `DefaultHeadIntrospectionMiddleware` 和临时头 `X-Chat-Available-Methods`。
- **业务共享状态**：`UserStore`、`EmoticonStore`、`RoomBroker`、`ChatMetrics`、
  `EndpointCatalog` 作为 Singleton；房间参与者、历史、广播、有界订阅、慢消费者移除都在
  应用层（`RoomBroker.cs`、`SessionRegistry.cs`）。
- **流/传输与浏览器**：SignalR Hub、SSE 结果、WebSocket Push、`Channel<T>`、
  `IAsyncEnumerable`、事件名、浏览器页面和静态资源；这些是应用/传输选择。
- **请求日志、异常边界与动作追踪**：`RequestLogMiddleware`、`ExceptionHandlingMiddleware`、
  `ActionTraceFilter`；它们展示机制，但不是框架必须内建的组件。
- **配置与观测**：`ChatOptions`、`ChatMetrics`、`ILogger<T>` 的具体配置与事件环。
- **上传策略**：`[FromForm]`、`IFormFile`、内容类型/大小/名称检查与内存缓冲
  （`EmoticonsController.cs:60-101`）；MPTP 没有 multipart 语义，应保留“元数据 + 内容”的
  应用编码选择，而不是复制表单绑定。

### 1.4 ASP.NET Core 有内建能力但应用未使用/部分使用，以及不应照搬的机制

- **内建但本应用不用或只用作对照**：MVC 视图/Razor Pages、完整 Model Binding 的查询字符串
  来源、`IActionResult` 的各种 HTTP 结果（应用只用其中一部分）、`AuthorizeFilter` 路径
  （endpoint routing 下 `[Authorize]` 不转成它）、SignalR 的重连/组语义、SSE 的具体格式细节。
- **内建但应视为应用/传输**：`Results.ServerSentEvents<T>`、WebSocket 中间件、SignalR
  `Hub`/`IHubContext`、`IAsyncEnumerable`、`Channel<T>`、静态文件中间件。
- **不应照搬**：
  1. HTTP 重定向（Cookie 默认 302）与浏览器 `WWW-Authenticate` 行为；MPTP 使用结构化
     `Auth_Challenge` / 状态码。
  2. Cookie 票据、Claims 类型、Data Protection、`OnValidatePrincipal` 等 .NET 认证实现；
     MPTP 应保留 `AuthIdentity`/验证器/会话库的抽象，不引入 .NET 对象模型。
  3. MVC 的 `ControllerBase`、`IActionResult`、`Filter` 阶段、`ModelState`、`[ApiController]`、
     ApplicationPart 反射发现；MPTP 用 `Endpoint`/`TrEndpointHandler`/显式安装。
  4. `IFormFile`、multipart/form-data、`HttpContext.RequestServices` 服务定位器；
     MPTP 应显式传递请求体、元数据和状态句柄。
  5. 完整 DI 容器、Options 配置系统、Hosted Service 基类；可以学习其生命周期思想，但
     `mptp_serving` 是 `no_std` + allocator 泛型，不能把 `std`/反射/运行时假设塞进核心。
  6. SignalR/SSE/WebSocket 的协议、事件名、组、缓冲和重连；只保留通用的连接/流/取消/
     生命周期契约。
  7. 应用级 `RoomBroker`/房间历史/fan-out/慢消费者策略；框架不应内置聊天平台。

## 2. ASP.NET Core 如何组合成一个应用，以及 mptp_rpc 的胶水层

### 2.1 ASP.NET Core 的组合骨架

**（1）应用级构造器与宿主。** `WebApplication.CreateBuilder` 构造 `WebApplicationBuilder`；
它拥有 `Services`、`Configuration`、`Logging`、`Environment`、`WebHost`（`WebApplicationBuilder.cs:22,334-366`）。
`Build()` 把用户加的 `GenericWebHostService` 描述符加入服务集合，调用 host 构建并创建
`WebApplication`（`:378-385`）。`WebApplication` 同时实现 `IHost`、`IApplicationBuilder`、
`IEndpointRouteBuilder`（`WebApplication.cs:25`），持有宿主、应用管线和 `DataSources`
（`:30,83-88`），`RunAsync` 启动宿主（`:181-184`）。这是一个**应用级 composition root**：
注册依赖、配置中间件、映射端点、启动服务器和托管服务都在同一对象生命周期内完成。

**（2）服务注册与请求作用域。** `AddControllers`、`AddAuthentication`、`AddAuthorization`、
`AddSignalR`、`AddHostedService` 等把框架组件注册进 `IServiceCollection`；应用自己的 Store/
Broker/Registry 注册为 Singleton，`ActionTraceFilter` 注册为 Scoped
（`ChatApp.cs:74-84`）。`RequestServicesFeature` 在第一次访问 `HttpContext.RequestServices`
时懒创建 `IServiceScope` 并挂到响应释放（`RequestServicesFeature.cs:31-48`），控制器和
作用域过滤器从该作用域解析。应用使用 Singleton 与 Scoped；框架内部也有 Transient 服务
（例如 `IPolicyEvaluator`，见 `PolicyServiceCollectionExtensions.cs:33`）。请求级对象在
请求结束时释放；跨连接/跨请求共享只能放在 Singleton 或连接级机制中。

**（3）端点、元数据与中间件。** `MapControllers`/`MapHub`/`MapMethods` 把端点注册进
`WebApplication` 的 `DataSources`；`UseRouting` 把 `EndpointRoutingMiddleware` 放在管线中，
`EndpointMiddleware` 在末端执行选中 Endpoint 的 `RequestDelegate`。**端点元数据是耦合点**：
`[Authorize]`、`[AllowAnonymous]`、HTTP 方法、`[Consumes]`、自定义 `ChatAccessMethodAttribute`
都作为 Endpoint metadata 被不同的消费者读取——授权中间件读 `IAuthorizeData`，路由读
`IHttpMethodMetadata`，应用的自省中间件读自定义元数据。路由只负责“选出 Endpoint + 元数据”，
不执行策略；认证/授权/自省/业务各有自己的消费者，这正是框架核心与应用的接口。

**（4）控制器/应用部件发现与请求执行。** `AddControllers` 同时启用 MVC 的应用模型/控制器
发现；`ControllerActionDescriptorProvider` 从 `ApplicationPartManager` 得到控制器并建立
动作描述（`ControllerActionDescriptorProvider.cs:30-79`）。`ControllerRequestDelegateFactory`
把动作描述包装为每请求的 `ControllerActionInvoker`（`ControllerRequestDelegateFactory.cs:66-110`）。
**动作创建、参数绑定、过滤器与结果执行都在请求内完成**；动作本身不承担认证/模型绑定/挑战。

**（5）Hosted Service 与宿主生命周期。** `AddHostedService<SessionCleanupService>()` 把后台
服务注册进容器；`HostedServiceExecutor` 按顺序启动/停止所有 `IHostedService`
（`HostedServiceExecutor.cs:8-35`），`BackgroundService` 提供带 `stoppingToken` 的长任务骨架
（runtime `BackgroundService.cs:13,40-58`）。应用后台扫描会话（`SessionCleanupService.cs`），
与请求级身份/授权分开生命周期。

**（6）MVC 过滤器不是中间件。** `ResourceInvoker`/`ControllerActionInvoker` 的阶段顺序是
授权过滤器 → 资源/异常/动作/结果过滤器（`ResourceInvoker.cs:293-429`）；`[Authorize]` 在
endpoint routing 下由 `AuthorizationMiddleware` 处理，而不是生成 MVC 授权过滤器。模型绑定
在动作过滤器之前（`ControllerActionInvoker.cs:65-84`），`ModelStateInvalidFilter` 只是
Order `-2000` 的动作过滤器。MPTP 应把“管线”和“参数绑定/结果收尾”分开学习，不要引入一个
平行于 `TrMiddleware` 的过滤器体系。

### 2.2 参考应用的实际组合时序

```text
ChatApp.Build(args):
  WebApplication.CreateBuilder
    → Configure<ChatOptions>，Kestrel 上限，日志过滤
    → AddControllers（模型绑定器 Provider、ActionTraceFilter、ApiBehavior）
    → AddSingleton（业务存储/Registry/Broker/Metrics/EndpointCatalog）
    → AddSingleton<IAuthorizationHandler>，AddScoped<ActionTraceFilter>
    → AddHostedService<SessionCleanupService>
    → AddSignalR
    → AddAuthentication(Cookie).AddCookie（选项、挑战/拒绝事件、OnValidatePrincipal）
    → AddAuthorization（两个策略）
  builder.Build():
    → WebApplication（宿主 + 管线 + EndpointRouteBuilder）
  app.UseMiddleware<ExceptionHandlingMiddleware>
  app.UseDefaultFiles / UseStaticFiles
  app.UseWebSockets
  app.UseRouting
  app.UseAuthentication
  app.UseMiddleware<RequestLogMiddleware>
  app.UseMiddleware<DefaultHeadIntrospectionMiddleware>
  app.UseAuthorization
  app.MapControllers
  app.MapHub<ChatHub>("/hubs/chat").RequireAuthorization()
  app.MapMethods("/ws/rooms/{roomId}/messages", ["GET"], ...).RequireAuthorization()
  app.MapGet("/health", ...)
  EndpointCatalog 收集 IEndpointRouteBuilder.DataSources 与 DI EndpointDataSource
  → Program.RunAsync
```

请求时序（按应用装配和 MVC 内部顺序）：

```text
请求
 → EndpointRoutingMiddleware 匹配 Endpoint（无则继续；路径命中但方法不匹配则 405 拒绝 Endpoint）
 → AuthenticationMiddleware 认证 → HttpContext.User（不短路）
 → 应用中间件（请求日志、Head 自省等）
 → AuthorizationMiddleware 读 Endpoint metadata → 401/403/放行
 → EndpointMiddleware 检查 metadata 已消费 → 执行 Endpoint.RequestDelegate
 → MVC: ControllerActionInvoker
      创建控制器 → BindArgumentsAsync（ModelState）→ 动作过滤器（ModelStateInvalidFilter 先）
      → action → 结果过滤器/结果执行 → 返回
```

这些是**参考应用选择的顺序**，不是 ASP.NET Core 对所有应用的强制模板；但其中
“Endpoint 元数据必须在执行前被策略消费者读取”和“认证结果/请求状态必须在业务前准备好”
是机器可检查的不变量。

### 2.3 mptp_rpc 当前的装配形状

对照 `mptp_serving`/`mptp_smux` 当前代码：

- **连接级**：`MptpServlet` 只服务一条连接（`crates/mptp_smux/src/serving/servlet_.rs:58-97`）；
  `RadixRouter` 在连接装配时构建，持有一个根 handler、路由表、中间件管线、`Arc<S>` 和
  连接级取消源（`crates/mptp_serving/src/router_.rs:112-145,147-281`）。`S` 是每连接共享状态，
  `ServingSession` 是每请求状态（`router_.rs:8-9`、`session_.rs:60-65`）。
- **请求级**：`serve_handler_` 为每次请求创建 `R::default()`（`serve_handler_.rs:84-85`）与
  `MptpContext`，其中包含方法、canonical path、路由参数、会话、`S`、`R` 和取消句柄
  （`context_.rs:44-75`）。路由匹配后：
  - `Found` → `Pipeline` 跑中间件链，最后 handler；
  - `MethodNotAllowed` → **直接写 405 + 临时 `Allow` 头并 finish**，不跑管线
    （`serve_handler_.rs:87-124`）；
  - `Root` → **直接调用根 handler**，不跑管线（`:126-141`）。
- **装配**：目标是每条连接都构建 router；`DESIGN_BLUEPRINT.md:63-64,384-428` 的用户示例是
  手写 `build_router_`：用 `RadixRouter::new(root)`、`use_middleware(...)`、宏生成的
  `install_into(router, Shared<Impl>)`、手写 `bind_endpoint` 组合。当前 workspace 没有
  等价的 `App`/`ApplicationBuilder`/`Host` 或组件发现；`install_into` 只处理“把一个
  service/controller 登记进给定 router”，不创建服务实例、不管理依赖、不决定中间件顺序、
  不负责连接循环/启动停止。`rpc_svc_macro` 当前不在 workspace；上述为设计稿的目标形状。
- **服务实例**：目标规格是每连接一份 service 实例；trait 方法只能拿 `&self`，拿不到
  `MptpContext`（`DESIGN_BLUEPRINT.md:259-264`）。这决定了请求级身份不能简单从 service 字段取。
- **客户端**：`ClientProxy` 当前仍持有 `&MptpClient<C>`（`crates/rpc_core_v1/src/client/proxy_.rs:54-60,146-160`），
  typed unary 走 `call_endpoint_*`；`PluggableMptpClient` 已有 Cookie/凭据/尝试策略，但
  typed 入口接入仍是 #12 的开放工作。`#14` 的 `mptp_msging` 请求 Builder 解决了通用请求
  构建，不提供服务端应用装配。

**关键结论**：ASP.NET Core 的 `WebApplication` 是“应用级单例对象 + 请求作用域”的装配面；
`mptp_rpc` 的 `RadixRouter` 是“每连接路由/处理器/服务实例”的装配面，`MptpServlet` 是
“每连接传输入口”。两者都存在显式装配，但**缺少一个把“应用共享状态、每连接 router 工厂、
中间件顺序、端点安装、服务实例创建、生命周期”组织起来的核心抽象**。

### 2.4 “胶水由谁写”：框架核心、宏、应用的分工候选

| 胶水职责 | ASP.NET Core 中的载体 | 参考应用实际写法 | `mptp_rpc` 当前/目标 | 建议归属（候选） |
| --- | --- | --- | --- | --- |
| 应用对象与启动/停止 | `WebApplicationBuilder`/`WebApplication`/Host | `ChatApp.Build` + `Program.RunAsync` | 无；用户自己构造每连接 router/servlet | **核心提供最小组装抽象；运行时/传输宿主可外层或可选扩展** |
| 服务注册与构造 | `IServiceCollection`、构造器注入、作用域 | Singleton 存储、Scoped 过滤器、HostedService | `install_into` 只登记；服务实例由用户 `Shared::new` 构造 | **宏生成 `install_into` 登记；应用负责实例/共享句柄；不建议核心内置完整 DI** |
| 共享状态/连接状态传递 | Singleton + `HttpContext.RequestServices`/`User` | 业务 Store/Broker 单例；`SessionRegistry` 单例；Hub `Context.Items` | `S`（连接）与外部共享句柄；`R`（请求） | **核心提供 `S`/`R` 与生命周期；应用填内容** |
| 中间件顺序与短路 | `IApplicationBuilder` 显式 `Use...` 顺序 | 异常 → 静态/WS → 路由 → 认证 → 日志/Head → 授权 → MVC | `use_middleware` 按调用顺序；无固定阶段/元数据消费检查 | **核心提供洋葱管线和可选阶段约束；应用选择顺序** |
| 端点声明/参数绑定/注册 | 特性路由、`[Authorize]`、模型绑定器、`Map*` | 控制器/动作 + 最终 `MapControllers` | 宏目标：`#[rpc]` 方法 → `Endpoint` + `install_into`；当前宏不在 workspace | **宏展开声明；核心提供 Endpoint/Metadata/管线/绑定原语** |
| 认证/授权策略与挑战 | `AddAuthentication`/`AddAuthorization` + metadata + `IAuthorizationService` | Cookie 选项/事件、策略、Handler、资源级 `AuthorizeAsync` | `RequireAuth` + `AuthMiddleware` + `AuthChallenge`；无资源服务/身份传递 | **核心提供机制；策略/资源/会话由应用；是否加资源扩展点待确认** |
| 端点自省/默认 Head | `EndpointDataSource` + metadata + `IAuthorizationService`，应用中间件 | `EndpointCatalog` + 自定义元数据 + 模板匹配 + 授权评估 | 无公开候选查询；`MethodNotAllowed` 绕过管线 | **核心提供候选查询/方法兜底；协议头/状态/资源边界待评审** |
| 后台任务与生命周期 | `IHostedService`/`BackgroundService` + Host | `SessionCleanupService` 扫描会话 | 无；调用者管理任务 | **应用或可选扩展；核心只给取消/清理钩子** |
| 观测/日志/指标 | `ILogger`、Hosted Service、中间件 | `ChatMetrics`、`RequestLogMiddleware`、`Auth` 事件 | `with_error_hook`；无结构化生命周期事件 | **核心提供稳定错误/生命周期钩子；具体日志/指标实现留应用/扩展** |
| 传输/浏览器/实时业务 | Kestrel/UseWebSockets/SignalR/SSE/Channel | Hub、SSE 结果、WebSocket、浏览器页 | `mptp_smux` 绑定 + 应用 suffix 流；无固定传输 | **传输/应用；不升级为框架核心** |

### 2.5 应用级组合缺口：如果用户只写 service/controller

**现状判断**：如果用户只写协议 trait、`impl_of` 或 controller 方法，`mptp_rpc` 目前仍缺少
一个“应用构造—注册—运行”的通用装配入口：

- `install_into` 只能把**一个** service/controller 的端点登记进一个已经由用户创建好的 router；
- 它不能表达 service 实例的创建/依赖（由用户先 `Shared::new`）、跨 service 的依赖顺序、
  共享状态注入、中间件顺序、根 handler 选择、连接级取消源接线、服务启动/停止；
- 用户仍要手写 `build_router_`、决定每条连接何时创建 router/service、何时创建 `MptpServlet`、
  如何处理连接循环/错误/关闭；参考应用的 `ChatApp`/`Program` 并没有对应物；
- `DESIGN_BLUEPRINT.md` 的用户示例把这些都放在用户 crate 的装配函数里，这是当前目标规格
  的合理边界，但**不是一个框架级“应用”抽象**。

**可选方案（均待确认，不在本轮改 API）**：

1. **A. 核心提供最小组装/工厂抽象**：例如（名字仅示意，不是 API 定稿）让应用提供共享状态
   `Shared<AppState>` 与“每连接构造 service/controller”的闭包，框架负责按顺序安装中间件/
   端点、创建每连接 router/servlet、连接收尾与取消接线；传输/运行时仍由用户或外层适配。
   - 优点：消除重复 `build_router_`，能承载依赖/顺序/生命周期；兼容现有 `install_into`。
   - 风险：核心需依赖具体连接/传输类型（`mptp_serving` 已依赖 `mptp_smux`）；`no_std` +
     allocator 泛型会让工厂类型复杂；可能把本来属于应用的运行时选择纳入核心。
2. **B. 仅由宏生成组合安装函数**：如生成 `install_all!`/`__rpc_install_all` 收集多个
   `install_into`。能减少手写登记，但无法决定共享状态/服务实例/运行时生命周期；宏需要知道
   应用里的所有模块，容易越界；仍要用户写 per-connection 工厂。
3. **C. 完整 DI 容器作为可选 `std` 扩展**：提供类似 `Scoped` 的请求级服务解析；能映射
   ASP.NET 的构造器注入体验，但与 `no_std`/allocator/`S`/`R` 显式所有权冲突，且需要反射或
   手动注册表；容易变成服务定位器。**不建议作为核心默认形态**，可作为独立 `std` 扩展候选。
4. **D. 保留用户手写装配，只补文档/辅助函数**：API 风险最小，现有 `install_into` 已可用；
   但每个应用重复样板，容易漏掉认证中间件/连接清理/顺序，难以形成“框架保证”。

本文倾向于**先确认 A 的最小边界**（只解决“每连接组装/生命周期”，不引入完整 DI），但
A 的具体 API、是否包含连接循环、是否放入 `mptp_serving`，都需要用户确认。B/C/D 作为对照，
不替代讨论。

### 2.6 Rust 下“DI 式构造”的替代形态

ASP.NET Core 的构造器注入/请求作用域不是语言无关的框架必需能力。Rust 侧已有显式所有权与
allocator 约束，候选形态应是：

- **应用共享状态用显式共享句柄**（`mm_ptr::Shared`/项目约定的所有权类型）传给服务/中间件；
  不引入全局可变单例或类型擦除的服务定位器；
- **连接级状态**用 router 的 `S`（`Arc<S>`）或服务实例自身持有；连接结束随 router 释放；
- **请求级状态**用 `R` 与 `MptpContext`；但当前 `R` 由 `Default::default()` 新建，若身份/
  配额等需要连接态或可失败构造，必须由中间件在 `request_state_mut()` 写入，或者未来改造成
  由工厂构造（这是 API 变更候选，不在本轮定稿）；
- **需要“每请求服务”时**，要明确与“每连接 service 实例”的目标规格冲突：要么改变 service
  生命周期，要么把共享逻辑放到外部句柄、把请求信息通过上下文参数/请求视图传入；不允许
  用连接级字段缓存“当前请求用户”，否则并发会话会串身份（见 §3.4）；
- **需要类型化服务依赖时**，可考虑显式泛型构造参数/应用提供的工厂，而不是 `dyn Any` 查找；
  若未来需要配置/日志/指标，可使用 `trait`/共享句柄的显式注入，或独立 `std` 扩展。

### 2.7 状态生命周期对照

| 范围 | ASP.NET Core 机制/参考应用 | `mptp_rpc` 当前符号 | 对胶水的含义 |
| --- | --- | --- | --- |
| 请求 | `HttpContext`、`HttpContext.User`、请求作用域 DI、`ModelState`、Endpoint feature；`RpcController` 每次取 `User`；`ActionTraceFilter` 是 Scoped | `MptpContext`、`R`（每请求 `Default`）、`pending_headers`、`reply_written`、`RequestCancel` | 请求身份/状态应在此范围注入；当前 `R` 可用但身份未自动写入 |
| 连接 | SignalR `HubConnectionContext.User`/`Items`/`ConnectionAborted`；Hub 实例按调用创建，连接级数据必须放 `Context.Items`（`ChatHub.cs:52-54`）；`ServingSession` 每请求 | router 的 `S`（`Arc<S>`）；`MptpServlet` 每连接；service 每连接（目标）；router 取消源 | 连接级 registry/取消/身份需要明确所有者；服务实例不是请求级 |
| 应用/跨连接共享 | `UserStore`/`RoomBroker`/`SessionRegistry`/`ChatMetrics` 等 Singleton | 应用传入的共享句柄；没有容器/全局状态 | 由应用显式构造和共享；核心不应偷偷缓存 |
| 后台/宿主 | `HostedServiceExecutor`、`BackgroundService`、`IHostApplicationLifetime`；`SessionCleanupService` | 无；调用者管理 | 需要生命周期钩子或外层 host；不要把后台任务放进请求 `R` |
| 传输/长流 | `RequestAborted`、SignalR `ConnectionAborted`、SSE/WebSocket 断连；应用链接会话 token/回调 | `ServingSession`、`req_body_async`/`req_suffix_async`、回复 suffix、`RequestCancel`；`MptpServlet` 的 cancel 参数 | 取消来源需可链接；长流清理由流所有者完成；框架可提供钩子，不应内置房间广播 |

## 3. 框架核心职责与 MPTP/Rust 对应

本节每项按同一口径回答：**解决的问题 → 顺序/不变量 → 失败/取消/清理抽象 → 状态归属 →
参考应用调用证据 → `mptp_rpc` 现状与最小候选**。所有“候选”都不是公开 API 定稿。

### 3.1 端点路由、方法匹配与元数据

**问题**：在路径 + 访问方法上选出“将要运行什么”，并把“需要遵守什么策略”作为可读声明
交给中间件和自省；方法不允许时返回 405 + 允许集合，不执行业务。

**顺序/不变量**：

- 路径匹配先于策略执行；Endpoint 是请求级选择结果，元数据是装配期声明；
- 方法不匹配时由路由层形成拒绝端点/405，允许集合是该路径全部端点的并集；
- 路由装配后只读；同路径可挂多个端点，按方法选择。

**参考应用证据**：

- 应用用 HTTP 方法 + 自定义 `ChatAccessMethodAttribute` 表达 MPTP 语义；实际路由是 HTTP
  方法，`Allow` 是 HTTP 方法并集，不是 MPTP 调用者感知集合；
- 405 由 `HttpMethodMatcherPolicy` 收集所有候选的方法并生成拒绝 Endpoint
  （`HttpMethodMatcherPolicy.cs:78-157,380-394`）；
- `EndpointMetadataCollection` 支持按类型读取及有序读取（`:73-107`）；应用自定义元数据由
  自己的 Head 中间件消费。

**`mptp_rpc` 现状**：

- `RadixRouter` 已实现路径模式 + `MethodSet`/`AccessMethod`，`EndpointSet` 选择第一个接受
  方法的端点，`allowed()` 取并集（`endpoint_.rs:107-158`）；`Matched::MethodNotAllowed`
  返回 `allowed`（`router_.rs:53-82,507-540`）。这与 ASP.NET 的 405 语义一致，且直接使用
  MPTP 的 `AccessMethod`，比参考应用的 HTTP 近似更贴近协议。
- `EndpointMetadata` 已有类型化 `get`（`metadata_.rs:31-97`）、端点 `with_metadata`
  （`endpoint_.rs:89-104`）、router 组元数据继承（`router_.rs:357-383,412-431`）。但只有
  “第一个同类标记”的 `get`，没有遍历/有序读取；若宏/应用要表达多个同类策略标记，需要
  确认是采用“一个标记承载列表”还是补读取面（候选，不拍板）。
- `serve_handler_` 对 `MethodNotAllowed` 直接写 405（`serve_handler_.rs:106-125`），对
  `Root` 直接调用根 handler（`:126-141`）；二者都**不经过 `Pipeline`**。因此框架级的
  “默认 Head 方法兜底”或“根兜底上的认证”目前无法作为普通 `TrMiddleware` 实现。
- `AccessMethod::Head` 的协议注释称它对任意资源总是可用（`abs_mptp/src/spec/access_method.rs:18-21`），
  但路由只接受显式注册的方法集合；默认 `Head` 仍需框架提供方法兜底/自省，不会自动出现。

**最小候选**（待步骤 3/评审）：

1. 保留现有路由/405/元数据实现，不为 ASP.NET 的 `EndpointRoutingMiddleware` 另造一层；
2. 评估为 `RadixRouter` 增加**只读的按路径候选查询**（返回同路径端点、方法集合、元数据），
   或在 `MatchOutcome` 上增加候选视图；只给自省/诊断使用，不改变单端点匹配语义；
3. 评估默认 `Head` 的挂点：在 `MethodNotAllowed`/`Root` 路径增加可配置的方法兜底/hook，
   或在 router 层提供“未注册该方法时交给默认处理器”；不能依赖普通 `Pipeline` 直接挂；
4. 若要支持同类型多个切面标记，再评估 `EndpointMetadata` 的全部/有序读取；
5. 默认 `Head` 的线上头、状态（404/401/403/空集合）与资源级边界仍按 T1.5 Q-06/Q-07
   单独评审，不在本文定稿。

关联：`R-ROUTE-01`、`R-API-05`、`R-API-07`、`C-ROUTE-01/03`、`C-PIPE-01`、O-11。

### 3.2 请求管线、中间件与过滤器

**问题**：把认证、授权、日志、类型校验等横切策略按稳定顺序套在 handler 外，支持短路和
后置收尾，避免业务重复实现。

**顺序/不变量**：

- 路由先选 Endpoint，认证/授权按装配顺序在业务前执行；端点 metadata 的所有者必须在执行前
  消费它，否则安全策略可能被静默跳过；
- 中间件可以在 `next` 前短路、在 `next` 后收尾；短路时仍要能保留挑战/Set-Cookie 等
  待写头；
- MVC 过滤器是 MVC 的扩展阶段，不是所有 ASP.NET 应用的通用中间件；endpoint routing 下
  `[Authorize]` 由授权中间件而不是 `AuthorizeFilter` 处理。

**参考应用证据**：

- 管线顺序见 §1.2.6；`AuthenticationMiddleware` 不短路（`AuthenticationMiddleware.cs:40-75`），
  `AuthorizationMiddleware` 才按策略挑战/拒绝（`:93-195`）；
- `EndpointMiddleware` 检查 `IAuthorizeData` 是否被授权中间件消费（`EndpointMiddleware.cs:41-45`）；
- `ControllerActionInvoker` 先绑定后动作过滤器（`ControllerActionInvoker.cs:65-84`），
  `ModelStateInvalidFilter` Order `-2000`（`ModelStateInvalidFilter.cs:17-79`），
  动作过滤器在 `ResourceInvoker` 的授权/资源/异常/动作/结果阶段中执行
  （`ResourceInvoker.cs:293-429`）。

**`mptp_rpc` 现状**：

- `TrMiddleware`/`Pipeline` 已支持洋葱、短路和后置（`middleware_.rs:56-189`）；`Pipeline::run`
  在短路时写无体回复（`:133-150`）；`serve_handler_` 在 handler 未回复时兜底 500
  （`serve_handler_.rs:145-173`）；`AuthMiddleware` 把挑战写入 `pending_headers_mut`
  并返回 401/403（`auth.rs:519-553`）。
- 但中间件只在 `Found` 时运行；`MethodNotAllowed`/`Root` 绕过它（`serve_handler_.rs:87-141`）。
- 当前没有“端点声明了 `RequireAuth` 但没有任何中间件消费”的检查；如果应用忘了把
  `AuthMiddleware` 放进管线，handler 仍会执行。`RequireAuth` 是元数据、不是路由条件
  （`auth.rs:45-112,519-553`），这一点与 ASP.NET 的 `EndpointMiddleware` 保护形成对照。
- 没有 MVC 式过滤器模型；这通常是好事，不应复制。需要确认的是：是否要提供“固定阶段”
  （认证 → 授权 → handler）或“元数据未消费”诊断，以免把安全顺序完全交给装配者记忆。

**最小候选**：

1. 保留 `TrMiddleware`/`Pipeline` 作为唯一横切模型，不新增 MVC 过滤器/结果过滤器；
2. 评估一个可选的“认证/授权阶段”装配 API 或检查（例如在 `Found` 时记录某类 metadata 已
   被消费；对 `RequireAuth` 未消费给出诊断）。这是安全保护候选，不是必须新增的公开类型；
3. 明确 `Root`/`MethodNotAllowed` 是否允许经过管线：若不允许，文档必须说明根兜底/405
   上的策略由谁负责；若允许，需要调整 `serve_handler_` 的顺序并对 405 的“拒绝前”处理
   定义清楚（与默认 Head 关联）；
4. 不在核心实现“每个端点一个过滤器链”的 MVC 模型。

关联：`R-PIPE-01`、`R-AUTH-03`、`C-PIPE-01`、O-02。

### 3.3 认证、授权与挑战

**问题**：从请求凭据得到主体；端点级策略在业务前判定；资源级策略在资源加载后判定；
缺失/无效凭据返回 401 + 结构化挑战，已认证但权限不足返回 403；挑战/拒绝要能被统一收尾。

**顺序/不变量**：

- 认证发生在授权前；认证结果（主体）在每个请求可见，不是只在连接建立时可见；
- 端点级授权在 handler 前短路；资源级授权必须由加载资源的代码调用；
- 401 与 403 不能混淆；挑战信息不应改变业务副作用；待写挑战/Set-Cookie 头在短路响应中保留。

**参考应用证据**：

- 认证：Cookie handler 验证票据、写 `context.User`（`AuthenticationMiddleware.cs:59-73`）；
  服务端会话由 `OnValidatePrincipal` 复核（`ChatApp.cs:108-123`）；
- 授权：`AuthorizationMiddleware`/`PolicyEvaluator`/`DefaultAuthorizationService` 对
  Endpoint metadata 进行策略组合和 handler 执行；资源级 `AuthorizeAsync` 由控制器加载资源
  后调用；`Forbid()` 产生 403；
- 挑战：Cookie 默认事件是重定向；应用显式改成 401/403 + 头（`ChatApp.cs:96-107`）。
  MPTP 的结构化 `AuthChallenge` 不应依赖 HTTP 重定向。

**`mptp_rpc` 现状**：

- `RequireAuth` 元数据支持 realm/scopes/scheme/login_location（`auth.rs:45-112`）；
  `AuthMiddleware` 提取 `Authorization`/AuthToken Cookie（`:253-288`），调用 `TrAuthVerifier`，
  按 `AuthDecision` 生成 401/403 挑战（`:415-467,519-553`）；`AuthChallenge` 头和
  `issue/clear_auth_token_cookie_header` 已存在。
- `AuthMiddleware` 成功分支只 `next(ctx)`（`auth.rs:543-544`），`AuthIdentity` 没有进入
  `MptpContext`/`R`；后续中间件/handler 若要身份，只能自己重新验证或从原始头解析。
- 当前只有端点级 `RequireAuth`/scope 检查；没有可供资源加载后调用的通用
  “调用者+操作+资源”授权服务；`EndpointMetadata` 可以承载策略标记，但 `AuthMiddleware`
  不理解自定义 policy/requirement。
- 连接/会话/流的撤销级联不存在：`MptpServlet`/`ServingSession` 只有请求/连接取消来源，
  没有注册表；需要应用自己把会话撤销/过期传播到长流（参考应用用 `SessionRegistry` +
  `SessionRecord.Token` + 回调）。

**最小候选**：

1. 保持 `RequireAuth` + `AuthMiddleware` 作为端点级机制；`scopes` 已经可表达简单权限；
2. 评估把 `AuthIdentity` 暴露到请求状态（见 §3.4）——否则控制器/Call service 无法按请求
   使用身份，且默认 Head 也无法复用认证结果；
3. 资源级授权有两种方向，待确认：核心提供一个轻量授权 trait/服务入口，或明确由应用在
   handler 中调用自己的领域授权；若核心提供，必须定义资源类型擦除、allocator、无副作用
   评估与策略标记的读取方式；不要把 `EmoticonResource`/`RoomResource` 变成核心类型；
4. 会话注册表/撤销级联是否属于核心：建议至少提供“请求/连接取消与生命周期钩子”，会话
   存储/撤销策略由应用；如果要求核心统一，需要一个可组合的 session/stream hook（候选，
   不拍板）；
5. `AuthChallenge` 的字段/状态映射已经是协议层，不把 ASP.NET `WWW-Authenticate`/redirect
   搬进来。

关联：`R-AUTH-01/02/03`、`R-CTX-01`、`R-API-01/02/05/07`、`C-AUTH-01/02/03/04`、O-01/O-02/O-10。

### 3.4 请求级身份、上下文与状态注入

**问题**：认证/授权产生的身份和请求级事实，要以强类型、可组合的方式到达下游中间件、
Call service 和 controller handler；业务不应重读 Cookie/头，也不应直接操作原始
`MptpContext`；请求级、连接级、跨连接共享状态的生命周期必须清楚。

**参考应用证据**：

- HTTP：`HttpContext.User` 是请求级；`RequestServicesFeature` 懒创建作用域；控制器/Scoped
  过滤器每次请求构造；`RpcController` 的 `get_profile` 直接读 `User`，同一 HTTP 客户端切换
  登录用户后取到新身份（`RpcController.cs:50-61`、`AuthController.cs:67-92`、`ChatApp.cs:82`）；
- SignalR：`HubConnectionContext.User` 是连接级快照，Hub 实例按调用创建，连接级数据放在
  `Context.Items`（`ChatHub.cs:52-54`、`HubConnectionContext.cs:133-153`）；每调用仍有作用域/
  `CancellationToken`，但不会自动重新认证 Cookie；
- 请求作用域释放、应用单例跨请求共享，连接级状态不能放在请求作用域对象里。

**`mptp_rpc` 现状**：

- `MptpContext` 已提供 `state()`（`S`）、`request_state()`/`request_state_mut()`（`R`）、
  `route()`、`headers()`、`session()`、`cancel()`（`context_.rs:109-269`）；`R` 由框架
  每请求 `Default::default()` 新建（`serve_handler_.rs:84-85`）。这是很好的请求级状态基础。
- 但 `AuthMiddleware` 的成功分支丢弃 `AuthIdentity`；`R` 是用户自定义类型，框架没有标准
  身份字段；`MptpContext` 只在 handler/中间件可见，**Call service trait 方法拿不到它**；
  目标规格是 service 每连接一份（`DESIGN_BLUEPRINT.md:259-264`），不能把当前请求用户缓存
  在 service 字段里。
- 这形成 `R-CTX-01`/O-10 的结构张力：请求级身份在 HTTP 中天然“每个动作可见”，在 MPTP 的
  `Call` 中只有 dispatcher/端点 handler 能看到 `MptpContext`，业务 trait 方法看不到；
  service 又可能是跨请求复用的。
- `S` 是连接级共享状态；若把身份放 `S`，登录/登出/换用户或同连接并发调用会串；若放到
  `R`，只有能拿 `MptpContext` 的层能读；若让业务 handler 直接读原始 Cookie，又违背
  `R-CTX-01`。

**候选注入形状（不拍板）**：

1. **上下文参数**：在 `#[rpc(service)]` 的 trait 方法上增加一个由宏生成的、非线上参数的
   请求上下文参数（或请求视图类型），dispatcher 传 `&MptpContext`/请求状态。优点是语义
   清楚、无需改 service 生命周期；缺点是改变公开 trait 形状、需要宏重写、会让“只写业务
   参数”的契约变复杂（与 B-BOUND 的“业务签名原样”冲突，需确认）。
2. **每请求 service 视图/实例**：dispatcher 为每个请求构造业务实现的轻量视图/实例，或
   从连接级实现派生请求级包装；请求身份通过构造注入。优点是接近 ASP.NET Scoped 控制器；
   缺点是改变“每连接一份 service”的目标规格，需要工厂/allocator 约束，连接级共享逻辑
   必须外置。
3. **请求状态访问器**：框架提供强类型 `RequestState`/身份访问 trait，`AuthMiddleware` 写入
   一个标准槽位，业务方法通过 `self` 上的共享句柄/关联类型读取。优点是不改变线上形状；
   风险是连接级 service 跨请求并发时的“当前请求”绑定（类似 task-local/线程局部）在
   `no_std`/任意运行时/多流并发下不可靠；若要做，必须明确串行化/请求作用域机制。
4. **dispatcher hook/中间件注入**：在 Call 的方法级 dispatcher 上给业务实现一个请求级
   回调/hook（例如 `before_call` 设置上下文），由宏/应用声明。优点是不改变 trait 方法
   签名；缺点是方法级策略/状态仍受“先解码请求体再知道方法”的顺序约束（B-BOUND-01），
   且需要为 Call service 设计 hook 契约。

本文不选型。需要先回答：`Call` 是否必须支持请求级身份（Q-05 的 `get_profile` 场景要求
是）；如果是，能否接受公开 trait 形状变化，还是允许每请求实例/上下文视图。`O-10` 记录
的“不能静默改成每请求实例或公开非线上参数”正是这个决策需要用户明确授权的部分。

**非 `Call` controller**：目标 controller handler 由宏生成，通常有机会拿到 `MptpContext`；
但业务方法目前的设计也未要求显式上下文参数。可优先通过 `ctx.request_state`/强类型注入
传递身份，目标是避免业务重读 Cookie；具体是宏生成参数还是 handler 视图，同样待确认。

关联：`R-CTX-01`、`R-API-04`、`R-MACRO-02`、`C-AUTH-02`、`C-STATE-01`、O-10/Q-05。

### 3.5 请求绑定、验证、错误与响应边界

**问题**：路径/头/Cookie/体等输入变成强类型参数；非法输入在业务前得到确定状态；响应
可以设置状态/头/体和无体；中间件短路的待写头保留；流开始后不能破坏性改写状态。

**参考应用证据**：

- 路径参数（如 `long roomId`）靠 MVC 模型绑定；应用故意不加路由约束，使非法值进入绑定而
  不是直接 404（`RoomsController.cs:67,97`；README 已知限制）；
- `HistoryPagingModelBinder` 从请求头绑定强类型模型，重复/空/非法/越界写 `ModelState`，
  由 `InvalidModelStateResponseFactory` 统一 400（`HistoryPaging.cs:48-157`、
  `ChatApp.cs:55-72`）；
- `[FromBody]`/`[FromForm]`/`IFormFile` 走 MVC 模型绑定；`[ApiController]` + `ModelStateInvalidFilter`
  在动作前短路；`[Consumes("multipart/form-data")]` 约束内容类型；
- 响应：`File` 设置内容类型/下载名，`NoContent`/`Unauthorized`/`Forbid`/`Created` 是
  HTTP 结果；挑战头在响应开始前写；`ExceptionHandlingMiddleware` 只在未开始响应时写 500；
  应用内建 SSE 结果在设置 `text/event-stream` 后只写事件，不能改状态。

**`mptp_rpc` 现状**：

- 有 `RouteParams::get/get_typed`（`route_params_.rs:38-60`）、`TrFromRouteParam`
  （`route_param_.rs:18-...`）、`MptpContext::headers()`/`headers_mut()`、`req_body_async`/
  `req_suffix_async`、`session().response()`（`context_.rs:143-241`）。请求体/后缀由
  `mptp_smux` 的 body/suffix 状态机处理。
- 没有声明式的路径/头/Cookie/分页绑定层；`get_typed` 返回 `Option<Result<T, _>>`，失败由
  handler 自己决定状态；没有统一“参数解析失败 400”；当前 `context_.rs:145` 的注释提到
  `#[from_header]` 目标，但代码中尚未实现该宏参数来源。
- 响应 API 已具备：`ResponseBuilder`、无体/定长/分块/后缀流、`pending_headers`、`reply_written`；
  `settle_reply_` 在 handler 未回复时补 500；`RpcError` 提供 Decode→400、Unsupported→501、
  Cancelled→504、Transport/Encode→500、Remote/Service 保留状态（`error_.rs:81-102`）；
  `TrReplyError` 让业务错误映射状态与 message（`serving/body_.rs:42-50`）；客户端
  `call_endpoint_no_body_async` 成功时不读体（`proxy_.rs:270-361`）。
- 仍需明确：MPTP 没有 HTTP 查询字符串语义（T1.5 Q-02 已定历史分页走请求头）；上传的
  “元数据 + 内容”在 MPTP 中如何分载（头 + body、envelope、还是应用多段编码）不能照搬
  `IFormFile`；大小/类型限制属于应用策略，框架只提供请求体读取/上限/错误边界候选。

**最小候选**：

1. 框架核心保留 `RouteParams`/`Headers`/`Body` 的读取和 typed parse 原语；不要实现
   MVC 的 `IModelBinder`/`ModelState` 整套系统；
2. 宏层为 controller 参数声明“来源 + 类型”（路径/头/Cookie/分页/body/无体），生成在调用
   业务前完成的解析/校验，解析失败写统一 400；手写 handler 仍可读取原始 `ctx` 逃生；
   参数来源组合、名称对应、失败状态仍需设计评审（O-03/O-12）；
3. `Head`/`Drop` 的无体语义由宏/typed 客户端 helper 保证（当前客户端已处理成功不读体），
   框架 response builder 不强制所有业务无体；
4. 上传以 `req_body_async` + 应用解码为主；是否提供受限的通用“元数据 + 内容”上传适配，
   属于后续应用支撑问题，不自动成为核心承诺；
5. 错误/响应边界继续使用 `RpcError`/`TrReplyError` + `pending_headers`；确认 `Auth` 挑战
   在 401/403 短路中保留，流开始后的错误交由流自身表达（`R-RESP-02`/Q-08 仍在评审）。

关联：`R-BIND-01/02/03`、`R-RESP-01/02`、`R-API-07`、`C-BIND-01/02/03`、`C-ERROR-01`、O-03/O-12。

### 3.6 端点自省与默认 `Head`

**问题**：资源没有专用 `Head` 处理器时，框架要按调用者身份/角色、已匹配资源、已注册
端点与策略，给出该调用者可用的方法集合，且不执行有副作用业务；需要可复用、可测试的
自省边界。

**参考应用证据**：

- ASP.NET Core 提供 `EndpointDataSource.Endpoints` 和 `EndpointMetadataCollection` 的读取；
  没有现成的“按路径列候选/按调用者过滤”查询；
- 应用的 Head 中间件自己收集数据源、用 `TemplateMatcher` 匹配、读取自定义元数据、
  `AuthorizationPolicy.CombineAsync` + `IAuthorizationService.AuthorizeAsync(user, null, policy)`
  评估端点级策略；它不解析资源、不调用资源级授权、不执行 action（`DefaultHeadIntrospectionMiddleware.cs`）；
- 这个应用实现只覆盖 `IAuthorizeData`/`IAllowAnonymous`，且 `resource: null` 无法满足资源
  依赖策略；这恰好说明“授权服务可复用”不等于“直接可用”，框架需要定义清楚输入/资源/副作用
  边界（Q-07 D 工作默认只做静态端点级部分）。

**`mptp_rpc` 现状**：

- `EndpointMetadata` 可读（`get`），`Endpoint` 暴露 `pattern/methods/handler/metadata`
  （`endpoint_.rs:64-96`），但 `RadixRouter` 的路由表是私有字段，未提供端点枚举/按路径
  候选查询；`MatchOutcome` 只给单个 Found、MethodNotAllowed 的 allowed 集合、或 Root；
  `serve_handler_` 对方法不允许直接写 405，不进入管线。
- 没有默认 `Head` 入口；没有“对候选端点的方法/元数据按调用者过滤”的公共 API；
  `RequireAuth` 的 scope 检查在 `AuthMiddleware` 中，无法在不跑中间件/不写响应的自省路径
  直接复用（除非抽公共判定函数或让中间件暴露评估 API）。
- 405 的 `Allow` 当前是路径方法集合的并集（`EndpointSet::allowed`），**不是调用者感知
  集合**；与 `C-ROUTE-03`/O-11 的差距仍在。
- `AccessMethod::Head` 在协议中“总是可用”，但没有默认行为与资源存在性/状态语义定义。

**最小候选**：

1. 核心提供只读的“候选端点查询/自省入口”（或让路由拥有可复用的 path→candidates 结果），
   不能要求应用复制 `matchit_route` 内部匹配；应用不应直接访问私有 trie；
2. 抽一个与 `AuthMiddleware` 共用的端点级策略评估函数/对象，供普通请求与自省复用；
   若未来包含资源级，必须定义只读资源解析/无副作用授权接口，且明确能否保证无副作用
   （应用 handler 可能查库，不能默认宣称纯函数）；
3. 决定默认 `Head` 如何接入 `serve_handler_`：`MethodNotAllowed` 路径目前绕过管线，
   候选包括 router 级方法兜底、`MatchOutcome` 候选、或一个专门的“方法不允许前”处理
   入口；无论哪种都要保留“无业务 action”不变量；
4. 线上表示（专用结构化头/状态/无体）、是否包含 `Head` 自身、无候选/无权限/资源不存在
   的 404/401/403 语义、是否做资源级自省，仍按 Q-06/Q-07/O-07 评审；不要把参考应用的
   `X-Chat-Available-Methods` 写成 MPTP 标准头；
5. 方法集合的“静态”部分（端点方法 + 身份/角色 + 端点策略）可以作为最小阶段；资源级
   自省需要单独的只读资源/授权设计，不阻塞默认 Head 的最小行为定义。

关联：`R-API-05`、`R-AUTH-02`、`C-ROUTE-03`、`C-PIPE-01`、O-07/O-11、Q-06/Q-07。

### 3.7 长生命周期流、会话/连接归属（只提取抽象契约）

**问题**：一条 `Pull`/`Push` 流或连接级会话需要明确的所有权、取消来源、结束/错误边界和
清理；普通请求的超时/取消不能误用到长流；会话撤销/连接断开要能触达等待/写流点。

**参考应用证据（只取生命周期）**：

- HTTP 请求级 `HttpContext.RequestAborted`、SignalR 连接级 `ConnectionAborted` 与每调用
  `CancellationToken`、应用 `SessionRecord.Token` 通过 `CreateLinkedTokenSource` 组合
  （`ChatHub.cs:124-127`、`SseSubscriptionResult.cs:74-78`）；清理在 `finally` 中
  （`ChatHub.cs:157-177`、`SseSubscriptionResult.cs:55-66`）；
- SignalR Hub 实例按调用创建、连接级数据放 `Context.Items`（`ChatHub.cs:52-54`）；
- `SessionRegistry`/`SessionRecord` 是应用会话存储；撤销会取消令牌并回调 Abort/清理；
- `IAsyncEnumerable`/`Channel<T>` 是应用/传输实现；报告不展开 SignalR/SSE 的缓冲、背压、
  重连细节。

**`mptp_rpc` 现状**：

- `ServingSession` 每请求持有请求/回复半边、头表、状态和 arena（`session_.rs:60-128`）；
  `MptpServlet` 每连接（`servlet_.rs:58-97`），`serve_session_async` 为每个 session 执行
  handler 并收尾（`servlet_.rs:267-350`）；请求体/后缀和回复 body/suffix 由
  `mptp_smux` 状态机处理。
- `MptpContext::cancel()` 是 `RequestCancel`，来自 router 的 `CancellationSource` 子令牌
  （`router_.rs:141,301-307`、`context_.rs:264-269`）；`serve_handler_` 接收 servlet 传入的
  外层取消参数用于 I/O，但从当前代码看，router 的 `cancel_source_` 没有被 `serve_handler_`
  自动链接到该外层取消；连接关闭时应用/连接所有者需要显式触发 cancel source（或依赖
  外层 future 被取消后 drop）。这是一个需要核对和设计的所有权问题，不能在文档里假设
  “连接结束会自动取消 `ctx.cancel()`”。
- 没有通用会话/流注册表、撤销级联或“流结束可观察”的标准事件；`AuthMiddleware` 只在
  请求建立时运行；长流存活期间会话撤销/权限变化不会自动终止它。参考应用靠应用
  `SessionRegistry` + 回调/令牌实现；MPTP 应用需要同样的组合，但框架应提供什么钩子尚未
  定义。
- 当前 `Found` 才跑 `Pipeline`；流 handler 内可以写 suffix，但 `ServingSession` 的生命周期
  止于请求收尾；应用如果不把订阅清理放在 handler 的 RAII/finally 中，会留下悬挂资源。
  框架的 `finish_async` 只负责协议收尾，不理解业务订阅。
- `AuthMiddleware` 的挑战短路发生在流建立前（因为它在 handler 前运行），满足“未认证不建立
  suffix 流”的基本顺序；但“注销/过期终止已有流”需要额外的会话/流关联机制（应用或框架
  扩展）。

**最小候选**：

1. 框架核心只提供可组合的取消源/子令牌、连接/请求生命周期钩子、流关闭/收尾契约；不内置
   房间订阅表、`Channel` 广播或慢消费者策略（这些是应用/传输，`R-STREAM-01`/Q-08 仍由
   应用选择）；
2. 明确连接取消源与 servlet 外层取消的链接责任：是否由框架自动把两者合并、由路由器
   暴露 `cancel_source` 让应用触发、还是在 `MptpServlet`/`serve_handler_` 层的适配中处理；
   需要保证长流等待与写入点都能被取消（候选，不拍板）；
3. 评估会话/流生命周期 hook（`on_session_end`/`on_stream_end` 之类）或可观察事件的最小
   形状，供应用注册清理/撤销；若框架不做 registry，就要在文档中明确应用必须用 RAII/
   `finally` 并在会话撤销时取消共享源；
4. 不在核心实现“会话→所有流”的通用图；若需要，先定义会话/流的稳定标识和撤销语义，
   再由应用/可选扩展实现；
5. 流开始后的错误/结束语义（逐项拒绝、终止、最终回执）仍遵循 Q-08 工作默认，需单独评审；
   参考应用的 SignalR/SSE/WebSocket 完成通知不能直接变成 MPTP 协议结论。

关联：`R-STREAM-01/02/03`、`R-AUTH-03`、`R-API-03/06`、`C-TRANSPORT-01/02`、`C-STREAM-01/02`、
`C-AUTH-04`、O-04/O-05/O-06/Q-08。

### 3.8 应用/宿主生命周期与胶水

**问题**：应用如何启动/停止、哪些任务在后台运行、配置/日志/成本如何注入、共享状态在
何处构造与释放；框架不应假设某个异步运行时或 `std`。

**参考应用证据**：

- `WebApplicationBuilder` 注册配置/日志/服务，`WebApplication.RunAsync` 启动；
- `AddHostedService<SessionCleanupService>`，`HostedServiceExecutor` 按顺序启动/停止；
- `ChatOptions` 通过 `Configure` + `IOptions<T>` 注入控制器/Hub/服务；
- `ILogger<T>`/`ILoggerFactory` 注入中间件/Hub/控制器；`ChatMetrics` 作为应用单例；
- `SessionCleanupService` 使用 `BackgroundService` + `PeriodicTimer` + `stoppingToken`。

**`mptp_rpc` 现状**：

- `mptp_serving`/`mptp_smux` 没有 Host/启动器/配置/日志抽象；`MptpServlet` 的
  `serve_listener_async` 是单线程 demo 循环（`servlet_.rs:182-198,352-396`），真实应用要
  自行选运行时/连接循环/任务 spawn；
- `mptp_serving` 有 `with_error_hook`（`router_.rs:323-336`）和 `settle_reply_` 兜底
  （`serve_handler_.rs:145-173`）；没有连接/会话/流建立/结束的通用事件钩子；
- `mptp_client`/`rpc_core_v1` 的客户端策略与 #12 迁移是客户端生命周期问题，不影响服务端
  应用装配；但 `ClientProxy` 当前持有低层 `MptpClient` 的事实必须计入步骤 3（O-08/O-13）。

**最小候选**：

1. 核心保持 `no_std` + allocator 泛型；不引入 `std`/tokio/compio 特定宿主或完整 DI；
2. 若需要“应用装配”，优先在 `mptp_serving` 提供最小的**组装/工厂**抽象（见 §2.5 A），
   而不是把连接循环/服务器放进核心；运行时/服务器适配可作为独立 `std` 扩展；
3. 提供/确认生命周期钩子：应用启动/连接建立/连接结束/请求结束/错误观测；具体日志/
   指标实现由应用注入，不复制 ASP.NET `ILogger`/HostedService 类型；
4. 后台任务（会话清理、房间回收、广播）由应用/扩展管理，使用项目取消约定；框架只能
   通过钩子提供连接/会话结束事实；
5. 应用配置/options 目前没有框架层，候选是应用自己构造配置并传给装配闭包；是否要
   options/config 扩展，属于可选应用支撑，不在核心 P0 承诺中。

关联：`R-API-06`、`R-OBS-01`、`R-CONSTRAINT-01`、`C-OBS-01`、`C-STATE-01`、O-04/O-09。

## 4. mptp_rpc 学习与补齐清单（矩阵）

> 此处“现状”是代码事实，“学习/补齐”是候选；不是步骤 3 的最终已支持/缺失判定。
> `rpc_svc_macro` 不在 workspace，不把其目标形状写成现状；`#12` 仍是计划内迁移。

| 关注点/能力 | ASP.NET Core 实际机制（核心源码入口） | 参考应用如何调用 | MPTP 对应/需求 | `mptp_rpc` 现状（符号/文件/测试） | 学习/补齐候选 | 归属 |
| --- | --- | --- | --- | --- | --- | --- |
| 应用构造/注册/运行 | `WebApplicationBuilder`/`WebApplication`/DI/`IEndpointRouteBuilder`；`WebApplicationBuilder.cs:378-385`、`WebApplication.cs:25,83-88` | `ChatApp.Build` + `Program.RunAsync`；`AddControllers`、`MapControllers`、`AddHostedService` | `R-API-*` 的应用验证；`R-OBS-01`；`C-APP-01` | 无 app 对象；用户手写 `build_router_`；`MptpServlet` 每连接；`install_into` 目标只登记一个 service/controller | 评估最小应用组装/每连接工厂（§2.5 A）；保持显式所有权 | **框架核心候选 + 应用状态/运行时；可选扩展宿主** |
| DI/请求/连接/共享状态 | `RequestServicesFeature`（请求作用域）、Singleton/Scoped、`HttpContext.User`；`RequestServicesFeature.cs:31-48` | 业务 Store/Broker 单例；Scoped 过滤器；SessionRegistry 单例；`RpcController.User` | `R-CTX-01`；`C-STATE-01`、`C-AUTH-02`、O-10 | `S` 每连接、`R` 每请求 `Default`；`MptpContext`；AuthIdentity 未写入；非 `Call` 的 handler 可读 ctx | 不内置完整 DI；评估请求身份槽/上下文参数/每请求视图；`R` 构造方式待确认 | **核心状态机制 + 应用内容；DI 可选扩展** |
| 路由/方法/405 | `EndpointRoutingMiddleware`、`HttpMethodMatcherPolicy`、`EndpointMiddleware`；`EndpointRoutingMiddleware.cs:53-147`、`HttpMethodMatcherPolicy.cs:78-157,380-394` | `UseRouting` + 属性路由；应用用 HTTP 方法模拟 MPTP | `R-ROUTE-01`、`R-API-07`；`C-ROUTE-01` | `RadixRouter`、`MatchOutcome`、`EndpointSet::allowed`、405 临时 Allow；已有单测 `router_.rs:609-...` | 保留；不重造；405 允许集合仅静态/路径并集 | **核心已有** |
| 端点元数据/策略关联 | `Endpoint`/`EndpointMetadataCollection`/`ActionEndpointFactory`；`EndpointMetadataCollection.cs:73-107`、`ActionEndpointFactory.cs:356-370` | `[Authorize]`、`[AllowAnonymous]`、`ChatAccessMethodAttribute`；中间件按类型读取 | `R-PIPE-01`、`R-API-05`；`C-PIPE-01`、`C-MACRO-05` | `Endpoint`、`EndpointMetadata::get`、`with_metadata`、组继承；宏目标挂元数据；无全部/有序读取 | 继续用类型化 metadata；确认多同类标记/策略列表需求；不要把 ASP.NET policy 类名搬进来 | **核心机制 + 宏声明** |
| 中间件顺序/短路/清理 | 应用管线顺序；`EndpointMiddleware` 检查 metadata 消费；`ResourceInvoker` 过滤器阶段 | `ChatApp` 中间件顺序；`RequestLog` 后置；`ActionTraceFilter` | `R-PIPE-01`、`R-AUTH-03`；`C-PIPE-01` | `TrMiddleware`/`Pipeline` 洋葱、短路；`Found` 才运行；`Root`/405 绕过；无未消费检查 | 保留洋葱；评估可选阶段/未消费诊断；明确 405/Root 策略 | **核心管线 + 应用顺序** |
| 认证/挑战/身份 | `AuthenticationMiddleware`、Cookie handler/events；`AuthenticationMiddleware.cs:40-75`、`CookieAuthenticationHandler.cs:201-226,468-484` | Cookie 登录/登出；`OnValidatePrincipal`；401 挑战头 | `R-AUTH-01`、`R-API-01/07`；`C-AUTH-01/02`、`C-PROTO-02` | `AuthMiddleware`、`RequireAuth`、`TrAuthVerifier`、`AuthIdentity`、`AuthChallenge`、Cookie 头 helper；成功不注入身份；无 session store | 保留验证/挑战；身份传递与资源/会话扩展待确认；不要复制 cookie ticket/redirect | **核心机制 + 应用会话/验证器** |
| 资源级授权 | `IAuthorizationService`/`AuthorizationHandler<TReq,TRes>`；`DefaultAuthorizationService.cs:62-87` | 加载资源后 `AuthorizeAsync(User, resource, policy)`；403 | `R-AUTH-02`、`R-API-02/05`；`C-AUTH-03`、O-01/O-02 | 只有 `RequireAuth`/scopes；无通用资源服务；无标准身份传递 | 核心扩展点或应用职责待确认；若做，应支持无副作用评估/与 Head 复用 | **待确认：核心扩展或应用** |
| 参数绑定/验证/400 | `ParameterBinder`/`ModelStateInvalidFilter`/`ApiBehavior`；`ParameterBinder.cs:84-168`、`ModelStateInvalidFilter.cs:17-79` | 自定义头 binder；`[FromBody]`/`[FromForm]`；非法参数 400 | `R-BIND-01/02/03`、`R-API-02/07`；`C-BIND-01/02/03`、O-03/O-12 | `RouteParams::get_typed`、`headers()`、`req_body_async`；无声明式 binder/统一 400；`#[from_header]` 仅注释目标 | 核心解析原语 + 宏参数来源；不复制 `ModelState`/`IModelBinder`/`IFormFile` | **核心原语 + 宏 + 应用验证** |
| 响应/错误边界 | `IActionResult`/结果执行；`ServerSentEventsResult`；应用异常中间件；`PolicyEvaluator` | `File`/`NoContent`/`Forbid`/`Unauthorized`；`pending` 挑战头；SSE | `R-RESP-01/02`、`R-API-07`；`C-RESP-01/02`、`C-ERROR-01` | `ResponseBuilder`、`pending_headers`、`reply_written`、`RpcError`、`TrReplyError`、`call_endpoint_no_body_async` | 保留；流后错误语义按 Q-08 评审；不复制 `IActionResult`/MVC 结果 | **核心已有；应用错误分类** |
| 端点自省/默认 Head | `EndpointDataSource`/metadata/`IAuthorizationService`；`EndpointDataSource.cs:21-26`、`EndpointMetadataCollection.cs:73-107` | `EndpointCatalog` + 自定义 metadata + `TemplateMatcher` + `AuthorizeAsync(user,null,policy)` | `R-API-05`；`C-ROUTE-03`、O-07/O-11、Q-06/Q-07 | 无候选查询；405/Root 绕过管线；无默认 Head；`get` 仅首个 metadata；`RequireAuth` 评估不公开 | 核心候选查询 + 方法兜底 + 共享端点策略评估；头/状态/资源边界待评审 | **核心机制候选；协议格式待评审** |
| 流/会话/连接生命周期 | `RequestAborted`/SignalR `ConnectionAborted`/应用 session token；`ServerSentEventsResult.cs:39-63`；`HubConnectionContext.cs:81-153` | 应用 SessionRegistry+回调+linked cancellation；SSE/WS 清理 | `R-STREAM-01/02/03`、`R-AUTH-03`、`R-API-06`；`C-STREAM-01/02`、`C-AUTH-04` | `ServingSession`/`MptpServlet`/suffix 流；router cancel source；无 registry；外层 cancel 与 router source 未自动链接；无撤销级联 | 提供取消/生命周期钩子；明确连接取消来源；应用负责订阅/房间/广播/慢消费者 | **核心抽象 + 应用/传输** |
| 后台/宿主/观测 | `IHostedService`/`BackgroundService`/Host；`ILogger`/Options；`HostedServiceExecutor.cs:8-35` | `SessionCleanupService`；`ChatMetrics`；`ChatOptions`；日志 | `R-OBS-01`、`R-API-06`；`C-OBS-01` | 无 host/配置/日志；`with_error_hook` 仅错误；无生命周期事件 | 核心错误/生命周期钩子；应用/可选宿主；不绑定运行时；不复制 ASP.NET 日志/Options 类型 | **应用/可选扩展；核心仅钩子** |
| 类型化客户端与插件 | HTTP 客户端只作为参考应用中的浏览器/测试，不是 ASP.NET 服务端核心 | 页面只携带 Cookie；无 401 自动重试；SignalR 重连≠认证重试 | `R-CLIENT-01/02/03`、`R-MACRO-05`；`C-CLIENT-02/03/04`、O-08/O-13 | `ClientProxy` 持有 `&MptpClient`；typed unary/Pull/Push、类型头、插件 `PluggableMptpClient`；#12 OPEN；#14 请求 Builder已实现待验收 | 保留 typed/插件接口；#12 迁移 typed 接缝；客户端框架不通过复制浏览器行为解决 | **核心客户端已有 + #12 计划内迁移** |
| 宏/控制器形状 | C# 属性→ActionDescriptor→Endpoint；`ActionEndpointFactory`；`ControllerActionInvoker` | 控制器方法/属性；自定义元数据；`MapControllers` | `R-MACRO-01..06`、`R-API-04`；`C-MACRO-01..07`、B-BOUND-* | `rpc_svc_macro` 不在 workspace；设计稿：service/controller/impl_of、`install_into`、参数来源目标、客户端代理；当前不可作为现状 | 宏负责声明展开/注册/代理/元数据；核心提供端点与契约；不复制反射/ControllerBase；宏重写需验证 no_std/allocator | **宏 + 核心契约（目标）** |
| 应用/传输/不适用 | SignalR/SSE/WS、MVC filters、`IFormFile`、静态文件、DI 容器、Cookie ticket | `ChatHub`、`SseSubscriptionResult`、`RoomBroker`、浏览器 | 不进入核心 `R-*` 的 P0；应用验证 `C-APP-01` | `mptp_smux` 绑定/流；应用业务需自建；无内置聊天平台 | 不搬入核心；应用可用，只提供通用钩子 | **应用/传输/不适用** |

### 4.1 已具备、应避免重复造轮子

- `Endpoint` + 类型化 `EndpointMetadata` + `RadixRouter` + `MethodSet` + 405 方法并集 +
  `TrMiddleware`/`Pipeline`；
- `MptpContext` 的请求级上下文、`S`/`R`、`pending_headers`、`reply_written`、取消令牌；
- `AuthMiddleware`/`RequireAuth`/`TrAuthVerifier`/`AuthChallenge` 与 Cookie 头 helper；
  `RpcError`/`TrReplyError` 的状态映射；`call_endpoint_no_body_async` 的 `Head`/`Drop` 无体语义；
- typed `Call`/`Pull`/`Push` 客户端、类型头/类型 ID、`open_pull_async`/`open_push_async`；
- 客户端 `PluggableMptpClient` 的 Cookie/凭据/尝试插件（typed 接入见 #12）；
- 既有服务端单测/路由测试（例如 `router_.rs:609-...` 的 Found/MethodNotAllowed/Root/405/Allow
  并集、canonical path 测试）。

**不建议重复**：在 `mptp_serving` 再实现一个 ASP.NET `EndpointDataSource`/DI 容器/
`HttpContext`/`ControllerBase`/MVC 过滤器/`ModelState`；这些要么与 Rust 的显式所有权
和 no_std/allocator 冲突，要么会把框架从 MPTP 语义拖向 HTTP 语义。

### 4.2 当前缺失/只有部分能力、需要框架候选补齐

1. **请求级身份进入业务**：`AuthMiddleware` 验证成功但丢弃 `AuthIdentity`；`Call` service
   拿不到 `MptpContext`；控制器/Call 都需要强类型身份/上下文（`R-CTX-01`/O-10）。
2. **资源级授权扩展点**：端点级 `RequireAuth` 有；资源加载后的“调用者+操作+资源”没有
   通用入口（是否该由核心提供待确认）。
3. **声明式请求绑定**：路径参数已有 `get_typed`，但 header/Cookie/分页/body 的参数来源、
   宏生成与统一 400 未落地（`R-BIND-*`/O-12）。
4. **端点候选查询与默认 Head**：`RadixRouter` 无公开候选查询；405/Root 绕过管线；
   默认 Head 无入口（`R-API-05`/O-11）。
5. **应用装配/每连接工厂**：没有类似 `WebApplication` 的应用对象或每连接组装抽象；
   `install_into` 只登记单个部分；依赖/状态/顺序/启动停止由用户重复编写。
6. **连接/会话/流生命周期接线**：router 取消源、servlet 外层取消、会话撤销/流清理之间
   没有自动关联；框架缺少通用注册/钩子（是否要注册表待确认）。
7. **生命周期观测**：除错误 hook 外没有连接/会话/流/认证失败等可观察事件；应用可自己打印，
   但 `R-OBS-01` 要求可测试的事件语义。

### 4.3 仅需宏生成/声明约束，而非运行时框架能力

- controller 的路径模式捕获 → 强类型参数；参数来源（路径/头/Cookie/分页/body）与失败 400；
- 方法/接口到 `Endpoint`（方法集合、pattern）、`install_into`、元数据/切面关联声明；
- `#[rpc(service)]` 服务方法的请求枚举/类型信息/方法表、服务端 dispatcher 与客户端代理；
- `Head`/`Drop` 无体、最多一个 body 参数、`Pull` 逐项写 suffix 等形状限制；
- 跨 crate 客户端代理/协议路径常量；宏生成的代码遵守 `no_std`/allocator/`mm_ptr::Shared`
  约定。

宏只生成形状和关联，不实现认证/授权/重试/限流策略；这些由中间件/客户端插件/应用承担
（`DESIGN_BLUEPRINT.md:48-67`、`R-MACRO-06`）。`Push` 宏流式支持可作为后续能力，不要求
最小场景先用宏（`R-API-03` 允许手写 Push）。

### 4.4 应由应用实现、不应内置

- 用户/房间/表情包/消息的存储、历史、生命周期、房间参与者去重；
- 会话库、Cookie/AuthToken 签发/撤销/轮换的具体策略、`OnValidatePrincipal` 等价复验；
- 资源级权限判断（本人/管理员/所有者）、业务错误分类到 404/403/400；
- 房间 fan-out、有界订阅缓冲、慢消费者移除、重复订阅策略、无效 Push 项处理；
- 上传/下载的编码、元数据格式、大小/类型限制、内容类型；
- 传输选择（smux/tokio/compio/未来 QUIC）、连接循环、部署、静态页面；
- 日志/指标/追踪的具体实现与脱敏；
- 应用配置/Options、后台任务（清理/心跳）的具体调度；
- 浏览器 UI 及 SSE/SignalR/WebSocket 事件格式。

### 4.5 仅 ASP.NET Core 存在、MPTP/Rust 不适用或不值得照搬

- Cookie 票据/Claims/`AuthenticationProperties`/Data Protection/重定向事件；
- MVC `ControllerBase`/`IActionResult`/`Filter`/`ModelState`/`[ApiController]`/ApplicationPart
  反射发现；`IFormFile`/multipart/form-data；
- HTTP 的 GET/POST/DELETE 与 MPTP 七种访问方法并非一一对应（参考应用只用 HTTP 方法 +
  自定义 metadata 近似）；
- DI 容器/Options/ILogger/HostedService 的 .NET 类型：可借鉴生命周期语义，不能把类型
  照搬进 `no_std` 核心；
- SignalR/SSE/WebSocket 的协议、组、事件名、重连、缓冲层；Kestrel/HTTP 传输细节；
- 静态文件/浏览器 UI；应用级 `RoomBroker`/房间历史/聊天平台；
- `HttpContext.RequestServices` 服务定位器；`HttpContext.Items` 的字符串/对象袋（Rust 用
  类型化 `S`/`R` 更安全）。

## 5. 旧文档取舍与待确认问题

### 5.1 旧文档中值得保留、已吸收到本文的分析

以下内容在旧主文档/源码文档中已有价值，本文重新核对后保留，但不沿用其“工作报告”写法：

- **请求管线顺序与短路**：路由 → 认证 → 中间件 → 授权 → MVC action、`AuthenticationMiddleware`
  不短路、`EndpointMiddleware` 的 metadata 消费检查、`ModelStateInvalidFilter` 在 action
  前短路；本文 §1.2.6、§3.2 重组并补了实际源码行号。
- **端点元数据、授权服务与自省限制**：`EndpointDataSource` 可枚举、`EndpointMetadata` 可读、
  `AuthorizationPolicy.CombineAsync`/`IAuthorizationService` 可用于端点级评估，但没有
  按路径候选/按调用者过滤的内建查询；参考应用 Head 只覆盖部分授权 metadata、资源为
  null；本文 §1.2.5、§3.6 改为“框架需提供什么”的分析。
- **405 静态方法并集 vs 调用者感知方法集**：保留为 `R-API-05`/`C-ROUTE-03`/O-11 的核心
  对照；Rust 当前 `EndpointSet::allowed()` 的事实已核对。
- **模型绑定先于动作、请求头分页的强类型绑定**：保留为 `R-BIND-02`/O-12 的证据；本文
  §3.5 明确了不应照搬的部分。
- **请求作用域 DI/身份传递与 `Call` service 的上下文张力**：旧 §6.1/O-10 的观察仍成立；
  本文 §3.4 给出候选形状与并发风险，且不拍板。
- **R/C/O 观察中的核心机制**：旧 §7 的一些条目（O-01/O-02/O-03/O-10/O-11/O-12/O-13）
  被改写进本文对应章节；未把全部 O-* 表复制为工作报告。
- **旧 §8 的部分候选**（H-01、H-02、H-03、H-05、H-07、H-08、H-09、H-11）被吸收为本文
  的“候选/待确认”；H-04/H-06/H-10 中的传输/流/观测细节只作为边界提示，不展开。

### 5.2 明确舍弃的内容类型

旧版大量篇幅属于“做了什么/产出什么/验证了什么”，不应成为新文档模板：

- T2.x 执行记录、任务编号、完成清单、测试数量、29/29 结果、浏览器冒烟过程；
- ASP.NET Core 组件/API 的逐项教程或百科式介绍；
- SignalR/SSE/WebSocket 的传输、断流、重连、背压、事件格式、`Channel<T>` 细节的展开；
- 具体实现/验证过程、调试日志、耗时记录、产出文件列表；
- 将旧版“隐藏需求”列表原样当结论；本文只保留能帮助 Rust 实现的候选，并标明状态；
- 参考应用的业务代码（房间/消息/表情包/浏览器页）的逐段讲解。

旧主文档与源码文档**保留**，仅在各文件顶部加“方向已调整”的交叉说明；不删除、不归档它们
（是否需要归档由用户后续决定）。

### 5.3 需要用户确认 / 可能回流步骤 1 的问题

1. **应用装配入口放在哪里？** 是否需要在 `mptp_serving` 增加一个最小的“应用组装/每连接
   工厂”抽象（§2.5 A），还是继续由应用手写 `build_router_` + `install_into`？是否需要
   框架负责连接循环/启动停止，还是只负责每连接 router 组装？这决定“胶水”的核心边界。
2. **`Call` 的请求级身份如何注入？** 上下文参数、每请求 service 视图、请求状态访问器、
   dispatcher hook，哪一类可接受？是否允许改变 `#[rpc(service)]` 的公开 trait 形状 /
   service 生命周期？该项直接决定 Q-05 的 `get_profile` 场景能否落地（O-10）。
3. **资源级授权是否作为核心扩展？** 如果核心提供，入口是什么、如何避免类型擦除/allocator
   负担、如何与默认 Head 只读评估复用？如果留给应用，默认 Head 的资源级自省边界是否
   明确放弃？
4. **请求头/Cookie/分页等参数绑定由谁声明？** 是宏参数来源 + 核心解析原语，还是核心
   通用 binder？失败状态/名称对应/组合规则如何定（O-03/O-12）？
5. **默认 Head 的 API 与边界**：候选端点查询放 `RadixRouter` 还是独立自省服务？方法不
   允许时如何进入默认 Head（当前 405 绕过管线）？线上头/状态/是否含 Head/资源不存在/
   401/403/空集合如何定（Q-06/Q-07/O-07/O-11）？
6. **连接/会话/流生命周期由谁拥有？** 是否提供会话/流注册/撤销 hook，还是明确应用用
   RAII/取消源自行管理？路由取消源与 servlet 外层取消的链接责任如何分配？是否需要
   框架级连接/流结束事件（O-04/O-05/O-06、R-STREAM-02）？
7. **宏边界**：宏是否只生成端点/参数/安装/代理和元数据关联，还是还要生成“应用组合”
   （例如全部服务安装）？`Call` 方法级策略是否交给 dispatcher hook/拆分 service？宏
   是否要提供统一的对象/allocator 构造约定（当前宏不在 workspace）。
8. **是否做 `std` 扩展/完整 DI/宿主？** 核心保持 `no_std`；如果用户需要 ASP.NET 式
   构造器注入/Options/ILogger/HostedService，是否以独立 `std` crate 提供，而不是进入核心？
9. **#12 的时序**：typed `ClientProxy`/`Pull`/`Push` 与 `PluggableMptpClient` 的接缝按
   #12 迁移；本文不对其设计定稿。若步骤 3 在 #12 完成前进行，需要按 O-08/O-13 复核并
   标注“计划内迁移”。

### 5.4 与 #12、#14 的关系

- **#12（typed 操作接入插件客户端，OPEN）**：`ClientProxy` 当前仍持有 `&MptpClient`；
  `open_pull_async`/`open_push_async` 也直接接收 `&MptpClient`。参考应用的浏览器 Cookie/
  401 行为不能替代 Rust 插件客户端的结论；本文只把它列为客户端侧的接缝/计划内迁移，
  不作为服务端胶水结论。
- **#14（通用请求 Builder，OPEN、已实现待验收）**：`mptp_msging` 提供七种方法糖、
  `RequestBuilder`、通用 `Response` 与 close 子 trait；它解决客户端请求构造，不提供服务端
  `App` 装配、身份注入或端点自省。它不会替代本文 §2/§3 的框架核心问题。
- **`rpc_svc_macro`**：当前不在 workspace（`Cargo.toml` members 注释）；
  本文的宏职责均按 `DESIGN_BLUEPRINT.md` 目标规格描述，待完整参考结论后再重写/验证。

## 6. 证据索引与阅读边界

### 6.1 ASP.NET Core 源码（tag `v10.0.15`）

**参考应用实际调用相关的核心文件（均按 tag 重新核对）**：

- 路由/端点：`src/Http/Routing/src/EndpointRoutingMiddleware.cs`、`EndpointMiddleware.cs`、
  `EndpointDataSource.cs`、`CompositeEndpointDataSource.cs`、
  `Matching/HttpMethodMatcherPolicy.cs`、`Builder/EndpointRoutingApplicationBuilderExtensions.cs`；
- Endpoint/元数据：`src/Http/Http.Abstractions/src/Routing/Endpoint.cs`、
  `EndpointMetadataCollection.cs`；
- MVC：`src/Mvc/Mvc/src/MvcServiceCollectionExtensions.cs`、
  `src/Mvc/Mvc.Core/src/Builder/ControllerEndpointRouteBuilderExtensions.cs`、
  `Routing/ControllerActionEndpointDataSource.cs`、`Routing/ControllerRequestDelegateFactory.cs`、
  `Routing/ActionEndpointFactory.cs`、`Infrastructure/ControllerActionInvoker.cs`、
  `Infrastructure/ResourceInvoker.cs`、`Infrastructure/ModelStateInvalidFilter.cs`、
  `ModelBinding/ParameterBinder.cs`、`ApplicationModels/AuthorizationApplicationModelProvider.cs`、
  `ApplicationModels/ApiBehaviorApplicationModelProvider.cs`；
- 认证：`src/Security/Authentication/Core/src/AuthenticationMiddleware.cs`、
  `AuthenticationServiceCollectionExtensions.cs`、`AuthAppBuilderExtensions.cs`、
  `src/Security/Authentication/Cookies/src/CookieAuthenticationHandler.cs`、
  `CookieAuthenticationEvents.cs`、`CookieExtensions.cs`；
- 授权：`src/Security/Authorization/Policy/src/AuthorizationMiddleware.cs`、`PolicyEvaluator.cs`、
  `PolicyServiceCollectionExtensions.cs`、`AuthorizationAppBuilderExtensions.cs`；
  `src/Security/Authorization/Core/src/DefaultAuthorizationService.cs`、`AuthorizationHandler.cs`；
- 宿主/DI/生命周期：`src/DefaultBuilder/src/WebApplicationBuilder.cs`、`WebApplication.cs`、
  `src/Http/Http/src/Features/RequestServicesFeature.cs`、
  `src/Hosting/Hosting/src/Internal/HostedServiceExecutor.cs`；runtime
  `src/libraries/Microsoft.Extensions.Hosting.Abstractions/src/BackgroundService.cs`；
- SignalR（仅生命周期对照）：`src/SignalR/server/Core/src/HubConnectionHandler.cs`、
  `HubConnectionContext.cs`、`src/SignalR/server/SignalR/src/HubEndpointRouteBuilderExtensions.cs`；
- SSE（仅应用/结果对照）：`src/Http/Http.Results/src/ServerSentEventsResult.cs`。

**未展开/未完全阅读**（不影响本文的框架职责结论，但不能宣称已穷尽）：

- SignalR JSON Hub 协议、`DefaultHubDispatcher` 的调用/流内部实现、组管理、重连、缓冲；
- WebSocket 中间件内部、Kestrel 传输/HTTP2/HTTP3、SSE `SseFormatter` 的内部格式；
- ASP.NET Core 所有 `ApplicationModelProvider`、模型绑定器、结果执行器、CORS/限流等扩展；
- `AddControllers`/`AddAuthorization` 的完整注册图只核对到关键服务与请求入口；
- `IFormFile`/表单/JSON 绑定的完整内部路径只核对到 `ParameterBinder`/`ModelStateInvalidFilter`
  级别；第 1.4/§3.5 的“不照搬”结论来自已知协议差异，不要求 ASP.NET 内部全部细节。

### 6.2 参考应用文件

- 装配：`external/aspnetcore-chat/src/AspNetCoreChat/ChatApp.cs`、`Program.cs`、`ChatOptions.cs`；
- 认证/授权：`AuthController.cs`、`Authorization.cs`、`AuthChallenge.cs`、`SessionRegistry.cs`、
  `SessionCleanupService.cs`；
- 控制器/绑定：`RoomsController.cs`、`EmoticonsController.cs`、`RpcController.cs`、
  `AdminController.cs`、`HistoryPaging.cs`、`Models.cs`；
- 中间件/自省：`DefaultHeadIntrospectionMiddleware.cs`、`EndpointCatalog.cs`、
  `ChatAccessMethodAttribute.cs`、`ActionTraceFilter.cs`、`RequestLogMiddleware.cs`、
  `ExceptionHandlingMiddleware.cs`；
- 实时/应用：`ChatHub.cs`、`SseSubscriptionResult.cs`、`WebSocketPushEndpoint.cs`、
  `RoomBroker.cs`、`UserStore.cs`、`EmoticonStore.cs`、`ChatMetrics.cs`；`wwwroot/` 是应用页面。

### 6.3 `mptp_rpc` 当前源码与符号

- 服务端：`crates/mptp_serving/src/{lib,router_,endpoint_,metadata_,middleware_,context_,handler_,serve_handler_,auth}.rs`；
- 会话/传输：`crates/mptp_smux/src/{serving/servlet_,serving/session_,serving/handler_,method_set_}.rs`；
- 类型层/客户端：`crates/rpc_core_v1/src/client/{proxy_,typed_}.rs`、
  `src/messaging/{interface_,error_,body_}.rs`、`src/stream/types_.rs`、`src/serving/{mod,body_,types_}.rs`；
- 客户端插件/请求：`crates/mptp_client/src/{lib,pluggable_,policy}.rs`、
  `crates/mptp_msging/src/{lib,request_,body_}.rs`、`crates/abs_rpc_serv/src/config.rs`；
- 设计/需求：`DESIGN_BLUEPRINT.md`、`dev-notes/2026-12-19-0933-rpc-framework-study.md`、
  `2026-12-19-1248-rpc-framework-requirements-r.md`、`2026-12-19-1315-rpc-framework-capabilities.md`、
  `2026-12-19-1516-rpc-framework-open-questions.md`。

### 6.4 未验证/未实现边界

- 本轮**没有运行** Rust/C# 测试或构建；这是文档重写，不改代码。旧文档中的 29 个测试、
  浏览器冒烟、测试数量等不作为本文结论，也不重复记录。
- `rpc_svc_macro` 当前不在 workspace，本文所有 `#[rpc]`/`install_into` 形状均为
  `DESIGN_BLUEPRINT.md` 的目标规格，不代表现有宏可通过验证。
- `mptp_smux`/`mptp_client` 的内部实现只核对到与本文结论相关的公开 API；未展开的
  会话状态机/传输细节不在本文承担。
- ASP.NET Core 的版本相关行为以 tag `v10.0.15` 为准；若运行时/源码版本变化，文中行号和
  `Results.ServerSentEvents` 等代码入口需要重新核对。
