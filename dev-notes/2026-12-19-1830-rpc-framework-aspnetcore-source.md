# 步骤 2 源码阅读与原理抽象（ASP.NET Core / .NET 10.0.15）

> 状态：**步骤 2 T2.8 产出（2026-12-19，待用户评审）**，是源码原理抽象，不是 `mptp_rpc`
> 的最终设计。本文的源码路径/行号按以下 tag 核对：
> - `dotnet/aspnetcore` tag `v10.0.15`（commit `547fc16b976e18911f9df7630f1f75758ab248f2`），
>   仓库：<https://github.com/dotnet/aspnetcore/blob/v10.0.15/>；
> - `dotnet/runtime` tag `v10.0.15`（commit `a3788b71495457354b64ca8040b6ded5ff6ca4f9`），
>   仓库：<https://github.com/dotnet/runtime/blob/v10.0.15/>。
>
> **方向已调整（2026-12-19）**：按用户反馈，后续以直接面向 Rust 实现的代码拆解
> [`2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md`](2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md)
> 为入口。本文保留作源码定位历史参考，不再作为后续主文档模板。
>
> 核对环境：.NET SDK `10.0.404`，ASP.NET Core Runtime `10.0.15`。实际读取的文件保存在
> 工作区 `.tmp/chat/aspnetcore-src/`（未入库）；本文只引用仓库路径与行号，不提交框架源码。
> 阅读是“最小必读清单”的下限，不追求穷尽；文末列出未读/未验证项。

## 1. 路由与端点（Routing / Endpoint）

**读取文件**：

- `src/Http/Routing/src/EndpointRoutingMiddleware.cs`（L53-147）
- `src/Http/Routing/src/EndpointMiddleware.cs`（L33-89）
- `src/Http/Routing/src/EndpointDataSource.cs`
- `src/Http/Routing/src/DefaultEndpointDataSource.cs`
- `src/Http/Routing/src/CompositeEndpointDataSource.cs`（L17-28、L54-100、L146-166）
- `src/Http/Routing/src/Matching/HttpMethodMatcherPolicy.cs`（L78-157、L380-394）
- `src/Mvc/Mvc.Core/src/Routing/ControllerActionEndpointDataSource.cs`（仅核对 MVC 端点数据源角色）

**机制与顺序**

1. 路由中间件不是直接拿到一个全局 DI 单例 `EndpointDataSource`：它在构造时用
   `IEndpointRouteBuilder.DataSources` 创建
   `new CompositeEndpointDataSource(endpointRouteBuilder.DataSources)`（`EndpointRoutingMiddleware.cs`
   L53-56），另接收 `rootCompositeEndpointDataSource` 仅用于让 DI 释放可释放的数据源（L53-55
   注释）。匹配通过 `Matcher.MatchAsync(httpContext)` 异步执行；若 `httpContext.GetEndpoint()`
   已存在则跳过匹配（L61-67）。
2. `SetRoutingAndContinue` 读取匹配后的 Endpoint：没有 Endpoint 就记录匹配失败并继续；有
   Endpoint 时从元数据读取 `ShortCircuitMetadata`（可短路执行），把 `RequestSizeLimitMetadata`
   映射到请求大小 feature，然后 `_next`（L101-147）。**路由只负责选 Endpoint、暴露元数据，
   不执行授权/业务策略。**
3. `EndpointMiddleware` 在 Endpoint 有 `RequestDelegate` 时执行它；执行前检查端点元数据中的
   `IAuthorizeData`/CORS/Antiforgery 是否确实有对应中间件处理过（通过 `HttpContext.Items`
   标记），缺失则抛异常（L33-89）。这是一个“元数据必须被某个中间件消费”的失败路径。
4. 路径匹配但方法不匹配时，`HttpMethodMatcherPolicy.ApplyAsync` 对所有候选收集 HTTP 方法；
   若所有候选因方法不匹配被淘汰，`httpContext.SetEndpoint(CreateRejectionEndpoint(methods))`
   并清空 `RouteValues`（L78-157）。`CreateRejectionEndpoint` 是一个普通 Endpoint，其
   RequestDelegate 设置 `Allow`（排序后的方法串）与 405，元数据为空、显示名
   `405 HTTP Method Not Supported`（L380-394）。**因此 405 是一个被路由选中的拒绝端点，
   不是业务/授权处理器；`Allow` 是 HTTP 方法并集。** 本应用 `PUT /rooms` 的 405 + Allow
   GET/POST 正是这一路径；`HEAD` 请求在只注册 GET/DELETE 的路径上也会先得到这个拒绝端点，
   本应用的自定义 Head 自省中间件在它执行前根据自定义元数据改写了响应（见主文档 §5/§6）。
5. 端点/元数据公开面：`EndpointDataSource` 提供 `Endpoints`（只读列表）与
   `GetChangeToken()`；`DefaultEndpointDataSource` 是固定列表且变更令牌为 null change token；
   `CompositeEndpointDataSource` 合并多个数据源并跟踪 `DataSources` 变化
   （`EndpointDataSource.cs`、`DefaultEndpointDataSource.cs`、`CompositeEndpointDataSource.cs`）。
   **没有“按路径列出所有候选 Endpoint/元数据”的公开查询 API**；匹配器内部有候选集/策略
   机制，但业务/中间件要枚举只能自己拿数据源并做模板匹配（本应用的 `EndpointCatalog` +
   `TemplateMatcher` 即是应用拼装）。`EndpointMetadataCollection` 是 Endpoint 的键/类型元数据
   集合，`GetMetadata<T>()`/`GetOrderedMetadata<T>()` 是消费入口。

**原理、不变量、失败/取消、状态归属**

- 匹配先于认证/授权/业务执行；Endpoint + 元数据是请求级选择结果（HttpContext 的 Endpoint
  feature），元数据是装配期附着在 Endpoint 上的声明；请求处理以后端数据源变化为动态性
  边界（默认数据源不可变，Composite 会传播变更令牌）。
- 方法不匹配的失败路径在路由层被转换成“405 拒绝 Endpoint”，因此中间件必须在 Endpoint
  执行前观察/改写；本应用直接依赖了该行为（Head 中间件位于路由之后、授权与 Endpoint 执行
  之前）。
- 路由本身不使用业务取消令牌完成匹配；请求取消主要由后续写入/处理使用
  `HttpContext.RequestAborted`。路由不持有连接/流状态；状态是 Endpoint、元数据和
  `HttpContext.Items`/RouteValues。

**对 Rust 实现的可借鉴/应避免**

- 借鉴“匹配结果（Endpoint）+ 元数据 + 手写中间件消费”的分离；405 用候选集方法并集生成，
  并确保不执行 handler；拦截/观察阶段与执行阶段明确分层。
- 默认 `Head` 所需的“按路径列候选端点/读取全部元数据”必须作为显式查询面提供（或允许
  独立自省服务），不能要求中间件自己复制路由匹配逻辑；`RadixRouter`/`TrRouteMatcher`
  是否需要这样的查询面是步骤 3 的核对项（`C-ROUTE-03`、O-11）。
- 不要把 HTTP 方法并集误当成调用者感知的方法集合；不要把 `TrMiddleware` 必须自己读
  Endpoint 元数据的做法变成业务反复解析字符串的接口。
- 路由参数解析失败与路径不匹配要在统一错误模型下区分（见主文档 O-03）；Rust 侧可保留
  typed route param 解析错误到 400 的显式路径，避免约束失败退化成 404 时语义不一致。

## 2. 认证与授权（Authentication / Authorization）

**读取文件**：

- `src/Security/Authentication/Core/src/AuthenticationMiddleware.cs`（L40-75）
- `src/Security/Authentication/Cookies/src/CookieAuthenticationHandler.cs`
  （L201-228、L292-379、L382-410、L455-465、L468-479）
- `src/Security/Authorization/Policy/src/AuthorizationMiddleware.cs`（L93-195）
- `src/Security/Authorization/Policy/src/PolicyEvaluator.cs`（L94-108）
- `src/Security/Authorization/Core/src/DefaultAuthorizationService.cs`（L62-87）
- `src/Security/Authorization/Core/src/AuthorizationHandler.cs`（L13-66）
- `src/Mvc/Mvc.Core/src/ApplicationModels/AuthorizationApplicationModelProvider.cs`（L31-40）
- `src/Mvc/Mvc.Core/src/Authorization/AuthorizeFilter.cs`（L130-195，仅作显式过滤器的对照）

**机制与顺序**

1. `AuthenticationMiddleware.Invoke`：先给 `IAuthenticationRequestHandler` 方案处理请求的机会；
   然后取默认 authenticate 方案异步认证，`result.Principal` 非空就写入
   `context.User`；认证成功再写入 `IHttpAuthenticationFeature`/`IAuthenticateResultFeature`；
   最后无条件调用 `_next`（L40-75）。**它本身不产生 401/403，也不短路。**
2. Cookie 处理器 `HandleAuthenticateAsync`：先 `EnsureCookieTicket` 解密/读取票据；再调用
   `Events.ValidatePrincipal`（本应用在这里接入 `SessionRegistry`，拒绝已撤销/过期会话并调用
   `SignOutAsync`）；若事件把 `Principal` 置空则返回无主体（未认证）结果（L201-228）。默认
   Cookie 挑战/拒绝是跳到 `LoginPath`/`AccessDeniedPath`：`HandleChallengeAsync` 构造
   `RedirectContext` 并触发 `Events.RedirectToLogin`，`HandleForbiddenAsync` 触发
   `Events.RedirectToAccessDenied`（L455-465、L468-479）。本应用覆盖这两个事件，改成 401+挑战头
   与 403（测试验证）。
3. Cookie 登录处理器构造并保护 `AuthenticationTicket`，通过 `Options.CookieManager`
   `AppendResponseCookie` 写 `Set-Cookie`；登出删除 Cookie；`SigningIn/SignedIn/SigningOut` 事件
   是扩展点（L292-379、L382-410）。没有 `SessionStore` 时票据自身就是客户端持有的身份；服务端
   会话撤销必须由应用另做（我们的 `OnValidatePrincipal` 校验）。
4. `AuthorizationMiddleware`：读取 `GetEndpoint()`；用
   `GetOrderedMetadata<IAuthorizeData>()`、显式 `AuthorizationPolicy` 与
   `IAuthorizationRequirementData` 组合策略（可缓存到 `IAuthorizationPolicyCache`）；无策略则
   `_next`。有策略时取请求作用域的 `IPolicyEvaluator`，先
   `AuthenticateAsync(policy, context)`（按策略的方案认证并更新认证特征），若端点有
   `IAllowAnonymous` 仍继续 `_next`（跳过失败处理）。之后把端点或 `HttpContext` 作为
   `resource`，调用 `policyEvaluator.AuthorizeAsync(...)`，再交给
   `IAuthorizationMiddlewareResultHandler`（默认处理 Challenge/Forbid/Next）（L93-195）。
   `AuthorizationMiddleware` 传入的默认 resource 是 `HttpContext`（除非
   `SuppressUseHttpContextAsAuthorizationResource` 开关切换到 endpoint），因此无需资源的
   策略可在中间件层评估。
5. `PolicyEvaluator.AuthorizeAsync`：调用
   `IAuthorizationService.AuthorizeAsync(context.User, resource, policy)`；成功 → Success；
   失败且认证成功 → Forbid；失败且未认证 → Challenge（L94-108）。**401 与 403 的区分在这里
   由“认证是否成功”决定**，不是由 handler 返回状态码决定。
6. `DefaultAuthorizationService`：构造 `AuthorizationHandlerContext`（requirements、user、
   resource），从 provider 取所有 handler，循环 `HandleAsync`；默认
   `InvokeHandlersAfterFailure=false` 时出现失败即停止；最后 evaluator 判定（L62-87）。
   `AuthorizationHandler<TRequirement>` 按 requirement 类型过滤，
   `AuthorizationHandler<TRequirement,TResource>` 还要求 `context.Resource is TResource`
   （L13-66）。本应用的 `ResourceOwnerHandler`/`SessionDeleteHandler` 用 `context.Resource`
   读取业务资源 DTO（表情包/房间/会话），复用同一个服务做实例级授权。
7. 与 MVC 的关系：`AuthorizationApplicationModelProvider` 在
   `MvcOptions.EnableEndpointRouting` 为 true 时直接返回，不把 `[Authorize]` 转成
   `AuthorizeFilter`（L35-40）；因此端点路由下属性授权由 `AuthorizationMiddleware` 承担。
   显式配置的 `AuthorizeFilter`（全局）仍可在 MVC 中运行，并会从 Endpoint 元数据合成策略，
   源码注释明确这是兼容路径（`AuthorizeFilter.cs` L137-155）。

**原理、不变量、失败/取消、状态归属**

- 顺序不变量：认证先于授权（先填 `HttpContext.User`），授权先于业务 handler；挑战/拒绝对应
  “未认证/已认证但失败”两种不同结果。
- 授权判断应只依赖调用者、策略、资源与 handler 的异步结果；`IAuthorizationService` 的公开
  API 没有 `CancellationToken` 参数（请求取消由 handler 内部/资源生命周期自行处理）。
- 资源可以是任意对象；用类型化 handler 时，资源类型不匹配的 handler 会忽略该要求。默认
  中间件把 `HttpContext` 当资源，显式 `AuthorizeFilter` 把 `AuthorizationFilterContext` 当资源。
- 失败路径：认证失败不抛异常而是产生结果；授权失败由结果处理器选择 Challenge/Forbid；
  handler 抛异常会中止授权并向上传播（框架不吞）。Cookie 票据不可解密/伪造时不会进入
  `ValidatePrincipal`（本应用测试确认）；服务端会话撤销检查只能在有效票据之后发生。
- 状态归属：`HttpContext.User` 是请求级；认证结果特征是请求级；策略缓存与 handler 是
  单例/应用级（handler 应无请求可变状态）；本应用的 `SessionRegistry`、用户目录是单例，
  会话 ID 存在 Cookie 票据内由每请求校验。

**对 Rust 实现的可借鉴/应避免**

- 保持“凭据验证 → 请求级身份 → 授权策略/handler → 业务 handler”的显式顺序；让授权服务
  评估 resource，不把角色分支堆进业务方法（`C-AUTH-03`）。
- 挑战与拒绝是两种结果，不要用业务异常/状态码混在一起；请求级身份应能进入下游 handler
  与默认 Head 自省，同时不要求业务重读 Cookie。
- 借鉴可复用的策略/要求/handler 分离及缓存；避免把 ASP.NET Core 的
  `IAuthorizeData`/`HttpContext` 类名直接搬成 MPTP 设计。Rust 侧需要结合 `RequireAuth`
  端点元数据与资源授权入口设计（步骤 3）。
- 本应用发现的结构张力：Cookie/SignalR 的连接级用户与“每请求身份”并不自动等价；
  参考应用用 `OnValidatePrincipal`、会话回调与 Hub 调用检查弥补。`Call` service 拿不到
  `MptpContext` 时，类似弥补需要框架提供请求级身份/作用域入口，或明确由应用承担。

## 3. MVC 动作与过滤器（ControllerActionInvoker / ResourceInvoker）

**读取文件**：

- `src/Mvc/Mvc.Core/src/Infrastructure/ControllerActionInvoker.cs`（L61-255、L381-402）
- `src/Mvc/Mvc.Core/src/Infrastructure/ResourceInvoker.cs`（L293-427、L838-882、L1049-1130）
- `src/Mvc/Mvc.Core/src/Infrastructure/ModelStateInvalidFilter.cs`（L17-20、L74-80）
- `src/Mvc/Mvc.Core/src/ModelBinding/ParameterBinder.cs`（L84-168）
- `src/Mvc/Mvc.Core/src/ApplicationModels/AuthorizationApplicationModelProvider.cs`（上文）

**机制与顺序**

1. `ControllerActionInvoker` 继承 `ResourceInvoker`。授权、资源、异常、动作、结果各阶段由
   状态机推进（`ResourceInvoker.Next`）：先运行所有 `IAuthorizationFilter`/`IAsyncAuthorizationFilter`
   （若设置 `Result` 则短路到结果执行），再运行资源过滤器，里面是异常过滤器、动作与结果
   过滤器（L293-427、L838-882、L1049-1130）。短路（设置 Result、Canceled、未调用 next）
   都有明确状态转换；`ResourceInvoker.InvokeFilterPipelineAsync` 让过滤器捕获异常并在
   边界处统一收尾。
2. 控制器激活与参数绑定发生在动作过滤器之前：`ControllerActionInvoker` 先
   `ControllerFactory` 创建控制器，再 `BindArgumentsAsync` 绑定参数（`ActionBegin` L65-85）；
   只有绑定/验证完成后才进入动作过滤器阶段（动作过滤器可通过 `ActionExecutingContext.Result`
   短路，`ActionExecutedContext.Canceled` 表示未调用 next）。
3. `ParameterBinder.BindModelAsync`：先调用 `IModelBinder.BindModelAsync`，再用
   `IObjectModelValidator` 执行 `[BindRequired]`/验证并写 `ModelState`（L84-168）。绑定器失败
   不直接抛异常，而是产生 ModelState 错误/空结果；`[ApiController]` 的
   `ModelStateInvalidFilter`（`Order=-2000`）在动作过滤器阶段
   `OnActionExecuting` 检查 `!ModelState.IsValid` 并使用
   `InvalidModelStateResponseFactory` 设置结果（L17-20、L74-80），因此模型绑定/验证失败
   先于业务 action，也先于本应用普通顺序的 `ActionTraceFilter`（测试观察到 400 无
   `X-Chat-Action` 头）。
4. action 执行：`ControllerActionInvoker.InvokeActionMethodAsync` 通过缓存的
   `ActionMethodExecutor`/`ObjectMethodExecutor` 调用控制器方法并得到 `IActionResult`/
   结果映射（L381-402）；随后结果过滤器执行；结果执行（ObjectResult/File/Content 等）由
   MVC 的 result executor 处理（未单独展开，实际运行覆盖）。
5. 异常路径：动作/过滤器抛出的异常进入异常过滤器；未处理的异常超出 MVC 后由宿主/本应用的
   `ExceptionHandlingMiddleware` 兜底（若响应未开始写 500 JSON；已开始则重新抛出）。
   模型绑定失败不是异常路径，而是 ModelState 结果路径。

**原理、不变量、失败/取消、状态归属**

- 不变量：参数绑定/验证与 `ModelState` 是进入 action 前的边界；过滤器按阶段和注册顺序
  运行；短路只能通过设置结果/取消语义，不能假定后续阶段一定运行。
- 状态：`ActionContext`、`ControllerContext`、`ActionExecutingContext/ExecutedContext`、
  `ModelState` 是请求/调用级；控制器实例每次请求解析（请求作用域）；过滤器可以缓存
  （`IsReusable`）但应用过滤器应避免请求可变字段；结果对象携带响应语义。
- 取消：MVC 代码使用 `HttpContext.RequestAborted` 的路径主要在异步 I/O 与结果执行；
  动作参数若需要取消应显式交给请求取消令牌（本应用的上传/SSE 直接使用
  `HttpContext.RequestAborted`/链接令牌，不依赖隐藏机制）。

**对 Rust 实现的可借鉴/应避免**

- 借鉴“绑定/验证 → 动作过滤器短路面 → handler → 结果/流”的阶段模型；把绑定失败在进入
  handler 前固定为 400，并为手写 handler 保留逃生口。
- 不要让业务 handler 重复解析路由/头；类型化参数来源/验证与 core handler 解耦，才能服务
  默认 Head 与流建立前校验。
- 过滤器顺序/短路/错误边界应在类型或文档中明确；避免把 ASP.NET Core 的反射/状态机细节
  带入 Rust 设计。Rust 侧可用显式 `Pipeline` 阶段与请求级 `R` 状态表达同等不变量。

## 4. SignalR（连接、Hub、流、组）

**读取文件**：

- `src/SignalR/server/Core/src/HubConnectionHandler.cs`（L108-159、L200-237、L263-330）
- `src/SignalR/server/Core/src/Internal/DefaultHubDispatcher.cs`
  （L83-152、L154-243、L282-487、L511-604、L658-762）
- `src/SignalR/server/Core/src/Internal/HubDispatcher.cs`
- `src/SignalR/server/Core/src/HubConnectionContext.cs`
  （L23-110、L112-172、L181-189、L764-796、L819-827）
- `src/SignalR/server/Core/src/DefaultHubLifetimeManager.cs`（L16-135、L195-312）
- `src/SignalR/server/Core/src/HubLifetimeManager.cs`
- `src/SignalR/server/Core/src/StreamTracker.cs`（L15-142）
- `src/SignalR/server/Core/src/HubOptions.cs`、`HubOptionsSetup.cs`（L15-23、L53-74）
- `src/SignalR/server/Core/src/Internal/GroupManager.cs`（仅转发到 lifetime manager）

**连接/身份/生命周期**

1. `HubConnectionHandler.OnConnectedAsync`：创建 `HubConnectionContext`、握手，成功后调用
   `lifetimeManager.OnConnectedAsync`，再 `RunHubAsync`；断开时先发送关闭消息，
   `connection.AbortAsync()`，最后 `dispatcher.OnDisconnectedAsync`；`finally` 中
   `connection.Cleanup()` 与 `lifetimeManager.OnDisconnectedAsync`（L108-159、L200-237）。
2. `DefaultHubDispatcher.OnConnectedAsync/OnDisconnectedAsync` 各自创建独立
   `AsyncServiceScope` 和 Hub 实例（L83-152）；`Invoke` 对每个 Hub 调用同样建 scope、激活 Hub，
   授权、参数准备、执行，最后释放 Hub/作用域（L318-487）。**Hub 实例与 scope 是调用级；
   连接级数据通过 `HubCallerContext.Items`（底层 `ConnectionContext.Items`）共享**。
3. Hub 方法授权在 `DefaultHubDispatcher.IsHubMethodAuthorized` 中：
   `IAuthorizationService.AuthorizeAsync(principal, new HubInvocationContext(...), policy)`
   （L658-688）；连接级 `HubConnectionContext.User` 在建立时从连接 feature 取并缓存
   （`HubConnectionContext.cs` L130-143），后续 Hub 调用不自动重读认证。
4. `DefaultHubDispatcher.DispatchMessageAsync` 顺序处理消息（注释明确流式方法在开始后
   fire-and-forget 并允许其他消息继续；并行调用选项另有规则；L154-243）：
   `InvocationMessage`/`StreamInvocationMessage` → `ProcessInvocation`；
   `CancelInvocationMessage` → 查找 `ActiveRequestCancellationSources[invocationId]` 并
   `Cancel()`；`CompletionMessage` → `StreamTracker.TryComplete` 或客户端结果；
   `CloseMessage` → `connection.Abort()`。

**服务端到客户端 Pull（返回流）**

- `DefaultHubDispatcher.StreamAsync`：`streamCts` 若为空则链接 `ConnectionAborted`；把
  `streamCts` 放入 `ActiveRequestCancellationSources`；枚举 `FromReturnedStream` 的结果
  （`ChannelReader<>`/`IAsyncEnumerable<>`），对每个项 `connection.WriteAsync(StreamItemMessage)`；
   CancelInvocation 取消 CTS；`finally` 清理 `StreamTracker`、释放 Hub/scope、从
  ActiveRequestCancellationSources 移除，并发送 `CompletionMessage`（错误/空结果）；
   `OperationCanceledException` 且 CTS 已取消时不作为错误发送（L511-604）。
- `HubConnectionContext` 的写路径使用连接级 `_writeLock`；`WriteAsync` 在连接 aborted 时
  取消/中止，底层 pipe 写/刷新可以等待（L181-220、L352-425）；因此服务端流逐项写会受
  连接/传输背压影响，但 **没有每流/每订阅的应用级缓冲**，需要服务端方法/应用自行提供
  有界队列与慢消费者策略（本应用的房间 Channel 就是应用层那一段）。

**客户端到服务端 Push（流式参数）**

- `HubConnectionContext.StreamTracker` 懒创建；`HubMethodInvocationMessage.StreamIds` 对应
  `StreamTracker.AddStream(streamId, itemType, targetType)`，其 `ChannelConverter<T>` 创建
  `Channel.CreateBounded<T>(streamBufferCapacity)`；`StreamBufferCapacity` 默认 10
  （`HubOptionsSetup.cs` L23、L71-74）；`StreamItemMessage` 经 `TryProcessItem` →
  `Channel.Writer.WriteAsync(item)`（满时等待客户端发送，构成服务器接收侧背压）；
  `CompletionMessage` 会 `TryComplete`（无错误/有错误分别以 null/HubException 完成 Channel）；
  `StreamTracker.CompleteAll` 在连接清理时用取消异常完成所有输入流（`StreamTracker.cs`
  L52-140、`HubConnectionContext.cs` L819-827）。
- 服务端方法参数中的 `CancellationToken` 由 `ReplaceArguments` 创建
  `CreateLinkedTokenSource(connection.ConnectionAborted)` 的令牌；流式参数由 StreamTracker
  包装为 `ChannelReader<T>`/`IAsyncEnumerable<T>`；服务/DI 参数从调用 scope 的服务提供器取
  （L718-762）。这也是本应用 `PushRoom` 能接收 `ChannelReader<SendMessageRequest>` 的机制。

**组/广播与连接状态**

- `DefaultHubLifetimeManager` 持有 `HubConnectionStore`（连接）与 `HubGroupList`（组）；组添加/
  移除锁在 connection.GroupNames 上并同步维护 `_groups`（L16-91）；断连在
  `OnDisconnectedAsync` 逐个移除组并移除连接（L298-312）。
- `SendGroupAsync` 遍历组内连接，对每个连接调用 `connection.WriteAsync` 并收集任务，
  最后 `Task.WhenAll`（L202-250）；没有组级有界缓冲、慢消费者队列或组级安全边界。
  用户发送（`SendUserAsync`）同样遍历并匹配 `UserIdentifier`（L286-289）。
- `HubConnectionContext.Abort`: 设置 `_allowReconnect=false`，取消待写/待读（`CancelPendingFlush`,
  `Input.CancelPendingRead`），通过线程池调用 `_connectionAbortedTokenSource.Cancel()`；
  连接清理 `CompleteAll` 完成流输入通道（L500-530、L764-827）。主动 `Context.Abort()` 会导致
  连接级 `ConnectionAborted` 令牌取消和所有关联流取消；本应用用它做会话撤销级联。

**原理、不变量、失败/取消、状态归属**

- 连接级状态（连接 ID、User、Items、组、ConnectionAborted、StreamTracker）属于
  `HubConnectionContext`；调用级状态（Hub、DI scope、参数、Cts）属于一次 invocation；
  应用把连接级状态放 `Items`，不能依赖瞬态 Hub 字段。组是连接集合，不是资源订阅/授权模型。
- 顺序：连接握手 → 生命周期管理 → OnConnected → 消息顺序分派；客户端取消流通过
  CancelInvocation + 调用级 CTS；连接断开/取消先 abort，再完成输入流，最后通知
  OnDisconnected。错误以 CompletionMessage/关闭消息表达，不改变已开始的 HTTP/连接语义。
- 输出流背压依赖连接写锁/传输刷新；输入流背压依赖 StreamTracker 有界 Channel 的
  `WriteAsync`；两者不是同一层，也不能互相替代。SignalR 不提供“每个订阅者独立有界队列+
  慢消费者断开”的语义。

**对 Rust 实现的可借鉴/应避免**

- 将连接状态与每请求/每流状态明确分离；为入站流使用有界通道并传播容量等待；为出站流
  显式注册取消令牌并清理；流结束/错误用可观察的完成消息表达（`C-STREAM-01/02`）。
- 借鉴按调用创建服务作用域/实例的方向，但注意其与 `Call` 每连接 service 形态的差异；
  可以参考“hub 方法授权以调用上下文为资源”的做法，但不要直接把
  `HubInvocationContext` 名称搬进 MPTP 设计。
- 不要把 SignalR 组当作安全边界或订阅注册表；不要因为 SignalR 提供了组/完成消息就认为
  MPTP 的 Pull/Push/最终回执语义已经解决（O-04/O-05/O-06/O-13）。

## 5. SSE、响应流与 Channel

**读取文件**：

- `src/Http/Http.Results/src/ServerSentEventsResult.cs`（L19-112）
- `src/Http/Http.Results/src/Results.cs`（L981-1023）、`TypedResults.cs`（L1072-1100）
- `src/Http/Http.Results/test/ServerSentEventsResultTests.cs`
- runtime：`src/libraries/System.Net.ServerSentEvents/src/System/Net/ServerSentEvents/SseFormatter.cs`
  （L16-161）、`SseItem.cs`（L9-59）
- `src/Servers/Kestrel/Core/src/Internal/Http/HttpProtocol.cs`（L276-312、L466-509、
  L1509-1515、L1590-1620）
- `src/Servers/Kestrel/Core/src/Internal/Http/HttpResponsePipeWriter.cs`（L46-68、L87-116）
- `src/Servers/Kestrel/Core/src/Internal/Http/HttpResponseStream.cs`（L59-98）
- `src/Http/Http/src/StreamResponseBodyFeature.cs`（L50-58、L115-137）
- runtime：`src/libraries/System.Threading.Channels/src/System/Threading/Channels/Channel.cs`
  （L16-70）、`BoundedChannel.cs`（L180-235、L363-450）

**.NET 10 内建 SSE 结果（重要更正）**

1. ASP.NET Core 10 提供 `Results.ServerSentEvents<T>(IAsyncEnumerable<T> values, string? eventType)`
   / `Results.ServerSentEvents<T>(IAsyncEnumerable<SseItem<T>> values)`（`Results.cs` L981-1023）；
   `TypedResults` 有对应强类型返回（L1072-1100）。`ServerSentEventsResult<T>`（L19-112）
   实现 `IResult`：设置 `ContentType = "text/event-stream"`、`CacheControl = "no-cache,no-store"`、
   `Pragma = "no-cache"`、`ContentEncoding = "identity"`，禁用响应缓冲；从 DI 取 `JsonOptions`；
   然后调用 `SseFormatter.WriteAsync(events, Response.Body, ..., httpContext.RequestAborted)`；
   元数据提供 `ProducesResponseTypeMetadata` 与 `DisableCookieRedirectMetadata`。
2. `SseFormatter.WriteAsyncCore` 使用 `source.WithCancellation(cancellationToken)` 枚举
   `IAsyncEnumerable<SseItem<T>>`，逐项格式化（`event:`、`data:`、`id:`、`retry:`），
   用 `destination.WriteAsync(..., cancellationToken)` 写入目标流；**没有应用层事件缓冲，
   取消由传给枚举/写入的令牌控制**（`SseFormatter.cs` L71-91）。`SseItem<T>` 提供
   `Data`/`EventType`/`EventId`/`ReconnectionInterval`（`SseItem.cs` L9-59）。
3. 本应用的 `SseSubscriptionResult` 是 MVC `IActionResult` 适配器：MVC action 返回它，它内部调用
   `Results.ServerSentEvents<JsonElement>(...)` 并把 `IAsyncEnumerable<SseItem<JsonElement>>`
   交给内建结果；因此响应头/格式化/写入/请求取消用内建实现，应用只负责生成事件、房间订阅、
   会话撤销链接、慢消费者移除和清理。`ServerSentEventsResult` 默认事件类型为 `message`
   （`SseItem` 构造时传 `ready`/`message`/`closed`），与浏览器 `EventSource`/fetch 解析一致。

**Kestrel 响应写、取消与背压**

- `HttpResponseStream.WriteAsync` 委托给 `HttpResponsePipeWriter.WriteAsync`，后者再委托
  `IHttpResponseControl.WritePipeAsync`（Kestrel `HttpProtocol`）：首次写触发头初始化，
  之后按响应模式（chunked/content-length）写入输出并/或刷新；`FlushPipeAsync` 委托
  `Output.FlushAsync`（`HttpProtocol.cs` L1509-1515、L1590-1620；`HttpResponsePipeWriter.cs`
  L46-68；`HttpResponseStream.cs` L92-98）。写/刷新可等待底层管道/传输接纳（背压），
  在响应已关闭后写抛 `ObjectDisposedException`；aborted 状态仅在取消令牌请求时抛取消异常
  （`HttpResponsePipeWriter.ValidateState` L99-117）。
- `HttpProtocol.RequestAborted`：懒建 `CancellationTokenSource`；连接断开设置
  `_connectionAborted`，如果已创建 CTS 且未被 `PreventRequestAbortedCancellation` 阻止，
  调度取消回调（`HttpProtocol.cs` L276-312、L466-509）。`StreamResponseBodyFeature` 把
  `Stream` 适配为 `PipeWriter`，`CompleteAsync` 完成适配的 pipe（`StreamResponseBodyFeature.cs`
  L50-58、L115-137）。
- 结果：内建 SSE 的写流最终落到 Kestrel 响应/管道；应用层 RoomBroker 先在有界 Channel 里
  缓冲，再由 SSE 枚举逐项写出。若客户端变慢，SSE 写 `HttpResponse.Body` 可能等待，房间
  Channel 满后 `TryWrite` 失败，应用移除订阅者；这是**应用级背压策略**，Kestrel/SignalR
  的传输缓冲不是同一层，不能作为“端到端背压已证明”的依据。

**Channel 语义（System.Threading.Channels）**

- `Channel.CreateBounded<T>(capacity)` 默认使用 `BoundedChannelFullMode.Wait` 且禁止同步
  续体；`CreateBounded(options)` 可按 FullMode 选择 `Wait`/`DropWrite`/`DropNewest`/`DropOldest`
  （`Channel.cs` L22-70）。
- `BoundedChannel.TryWrite`：容量未满入队返回 true；满且 `Wait` 返回 false（不阻塞、不丢弃）；
  `DropWrite` 丢弃新项但返回 true；`DropNewest/DropOldest` 淘汰旧项/新项（`BoundedChannel.cs`
  L363-450）。`WriteAsync` 在 `Wait` 模式满时注册等待者并等待容量释放；`WaitToReadAsync`
  在空且未完成时等待，完成且无项时返回 false，完成带异常时抛出该异常（L180-235）。
  `TryComplete(error)` 完成通道；消费者看到剩余项后排空，遇到完成异常时抛出。`SingleReader`/
  `SingleWriter` 是性能契约，不是并发安全保证；`AllowSynchronousContinuations` 决定续体
  是否同步执行。
- 本应用用 `BoundedChannelFullMode.Wait` + `TryWrite` 实现“满则断开该订阅者”（不调用
  `WriteAsync` 阻塞发布者）；`SseSubscriptionResult`/`ChatHub` 等待
  `WaitToReadAsync` 并观察完成异常；这使慢消费者策略显式、可测试。`SignalR` 自身的
  StreamTracker 也用有界 Channel，但其 `WriteToStream` 使用 `WriteAsync`，语义是等待容量
  而非丢弃；两者不要混淆。

**对 Rust 实现的可借鉴/应避免**

- 借鉴“有界缓冲 + 明确满时策略 + 完成异常传播 + 取消令牌”的组合；不要用无界队列承载
  长流；不要仅依赖传输层缓冲来定义慢消费者/背压语义。
- 借鉴内建 SSE 将“事件流数据结构（`SseItem`/事件类型/ID）+ 格式化/写入/取消”分离；
  MPTP suffix 流可对应“有对象边界的项 + 类型头”，但 Rust 侧不能把 `SseItem` 名称当设计。
- 注意内建 SSE 的取消只用 `RequestAborted`；若 MPTP 会话撤销要终止现有流，必须额外
  链接会话取消令牌并清理订阅（本应用的做法）；这也是 `C-AUTH-04`/`C-STREAM-02` 的观察。

## 6. 宿主、DI 与后台服务生命周期

**读取文件**：

- `src/Http/Http/src/Features/RequestServicesFeature.cs`（L11-90）
- `src/Hosting/Hosting/src/Http/DefaultHttpContextFactory.cs`（L17-75）
- `src/Hosting/Hosting/src/Internal/HostingApplication.cs`（L50-126）
- `src/Hosting/Hosting/src/Internal/HostedServiceExecutor.cs`（L8-35）
- runtime：`src/libraries/Microsoft.Extensions.Hosting.Abstractions/src/BackgroundService.cs`
  （L9-91）
- runtime：`src/libraries/Microsoft.Extensions.DependencyInjection/src/ServiceLookup/ServiceProviderEngineScope.cs`
  （L15-190）

**机制与顺序**

1. 请求作用域是懒创建的：`DefaultHttpContextFactory` 把 `IServiceScopeFactory` 存入
   `DefaultHttpContext`（`DefaultHttpContextFactory.cs` L34、L59-64）；
   `RequestServicesFeature.RequestServices` 在首次访问时调用
   `_scopeFactory.CreateScope()`，并把自身注册到 `Response.RegisterForDisposeAsync`；
   `DisposeAsync` 释放 scope（`RequestServicesFeature.cs` L31-42、L53-83）。因此控制器、
   作用域过滤器、作用域服务随请求结束释放；本应用的 `ActionTraceFilter` 是 scoped，
   `UserStore`/`RoomBroker`/`SessionRegistry`/`ChatMetrics` 是 singleton。
2. `HostingApplication` 在 `CreateContext` 创建/初始化 `HttpContext`，`ProcessRequestAsync`
   执行应用管线，`DisposeContext` 触发请求诊断并在响应/请求结束时释放 `HttpContext`
   （`HostingApplication.cs` L50-126）；HttpContext 可能被复用，清理/作用域生命周期必须
   尊重这一点。
3. `HostedServiceExecutor` 依次 `await` 每个 `IHostedService.StartAsync`/`StopAsync`
   （`HostedServiceExecutor.cs` L17-34）；`BackgroundService` 在
   `StartAsync` 中把 `ExecuteAsync` 放到 `Task.Run` 并用 `_stoppingCts` 链接停止令牌，
   `StopAsync` 取消并等待，`Dispose` 取消（`BackgroundService.cs` L37-91）。本应用的
   `SessionCleanupService` 周期扫描会话并撤销过期会话；扫描取消/异常处理与宿主的停止令牌
   绑定。
4. 作用域释放按逆序执行可释放/异步可释放对象，`ServiceProviderEngineScope.DisposeAsync`
   会释放 scope 内捕获的 disposable（`ServiceProviderEngineScope.cs` L120-190）；单例
   在 root scope 生命周期内存活。SignalR 连接级状态 `HubCallerContext.Items`/`HubConnectionContext`
   与请求作用域/单例均不同；连接级状态跨多个请求/Hub 调用存活，必须显式清理。

**原理、不变量、失败/取消、状态归属**

- 作用域不变量：请求级（HttpContext.RequestServices）每请求新建并释放；连接级
  （SignalR connection context）由连接生命周期持有；应用级（singleton）跨连接共享；
  后台服务由宿主启动/停止并接收 stopping token。生命周期错误会导致状态泄漏或
  请求间串扰。
- 取消：Kestrel 的 `RequestAborted`、SignalR 的 `ConnectionAborted`、HostedService 的
  `stoppingToken` 是不同来源；应用需要按业务语义链接（本应用把会话令牌、请求/连接取消
  链接）。后台扫描用周期定时器+宿主停止令牌。
- 失败：作用域释放异常会传播/记录；后台服务异常需要捕获并记录，否则可能影响宿主；
  `ExceptionHandlingMiddleware` 只处理当前 HTTP 请求，不负责后台服务。

**对 Rust 实现的可借鉴/应避免**

- 借鉴明确的生命周期分层（请求级 arena/状态、连接级状态、共享服务、后台任务），并让
  取消来源（请求/连接/会话/宿主）可链接；清理必须由生命周期所有者保证。
- 不要用全局可变单例代替请求/连接状态；不要在请求/session 结束后保留借用/任务；不要把
  后台服务的取消误当成请求取消。Rust 侧的 `BumpListAlloc`/bounded channel/Send 边界与
  这些生命周期需要分别核对（`C-STATE-01`/`C-STREAM-02`/`C-CONSTRAINT-01`）。

## 7. 阅读范围、版本核对与未读项

- **已核对/读取**：上述文件（按 tag `v10.0.15`）；额外核对了
  `Results.cs`/`TypedResults.cs`/`ServerSentEventsResult.cs` 与 runtime 的
  `System.Net.ServerSentEvents`/Channels/Hosting/DI 文件。实际类型名与来源：
  `EndpointRoutingMiddleware`/`EndpointMiddleware`（Http.Routing）、
  `AuthenticationMiddleware`（Security.Authentication.Core）、
  `CookieAuthenticationHandler`（Security.Authentication.Cookies）、
  `AuthorizationMiddleware`/`PolicyEvaluator`（Security.Authorization.Policy）、
  `DefaultAuthorizationService`/`IAuthorizationHandler`（Security.Authorization.Core）、
  `ControllerActionInvoker`/`ResourceInvoker`/`ModelStateInvalidFilter`/`ParameterBinder`（Mvc.Core）、
  `HubConnectionHandler`/`HubConnectionContext`/`DefaultHubLifetimeManager`/`StreamTracker`/
  `DefaultHubDispatcher`（SignalR server Core）、`HttpProtocol`/`HttpResponsePipeWriter`/
  `HttpResponseStream`（Kestrel Core）、`ServerSentEventsResult<T>`（Http.Results）、
  `SseFormatter`/`SseItem<T>`（runtime）、`RequestServicesFeature`/`DefaultHttpContextFactory`/
  `HostingApplication`/`HostedServiceExecutor`、`BackgroundService`、`ServiceProviderEngineScope`。
- **未读/未验证（边界）**：SignalR JSON Hub 协议/编码细节、SignalR Redis/Azure 等扩展后端、
  WebSocket 中间件内部实现（`UseWebSockets`/`WebSocketMiddleware`）、Kestrel 传输管道
  创建与 pause/resume 阈值、MVC 结果执行器（`ObjectResultExecutor`/`FileResultExecutor`）的
  完整路径、Hosting 的最外层启动（`WebHost`/`GenericHost`）细节、HTTP/2/HTTP/3 行为、
  `RequireAuthorization` 的完整端点构建管线。它们不影响本文已记录的顺序/状态结论，但
  不能据此宣称这些领域已穷尽。
- **版本注意**：本环境实际运行的是 ASP.NET Core Runtime 10.0.15；`ServerSentEventsResult<T>`
  等是 .NET 10 的新增面，若换版本需重新核对类型名/默认行为。源码阅读只做原理抽象，
  不实现/修改 Rust 框架；相关后续判断在步骤 3 与用户评审后决定。
