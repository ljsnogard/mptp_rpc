# mptp_serving

MPTP 服务端框架：**端点、元数据、中间件与分层路由**。

它把「一次请求该交给哪个端点、端点携带什么元数据、中间件按元数据执行什么策略、终端处理器只
写业务」四件事分开；**不**重做会话驱动——一次请求的前缀 / 体 / 后缀顺序、半关闭与收尾仍由
[`mptp_smux`] 承担，本 crate 只负责「在会话之上如何路由与分派」。

## 分层位置

```text
应用 / RPC：service 实现、资源 handler（只写业务）
      ▲
mptp_serving：Endpoint / 元数据 / 中间件 / 分层 router（本 crate）
      ▲
mptp_smux：一次请求的会话驱动 + smux 绑定
      ▲
mptp_wire / abs_mptp / smux_v1
```

## 运行环境

`#![no_std]` + `alloc`。堆上对象带分配器参数（`Vec<T, A>`、`abs_str::String<A>`），或复用
[`matchit_route`] 的 `bumpalo` arena；不引入 `std::sync::OnceLock` / `RwLock` / `Mutex`。

## 当前状态（round 1–6 / P0–P2 基本完成）

- [`Endpoint`]：`pattern + MethodSet + 元数据 + 终端 handler`；
- [`EndpointMetadata`]：类型化元数据标记集合（`Vec<Arc<dyn Any>, A>`，中间件按类型读取）；
- [`TrEndpointHandler`]：作者 trait，收 [`MptpContext`] 并返回普通 `Future`；
  请求级 bump 装箱由框架内部的对象安全扩展自动完成（作者不需要 `bump_future_` 或引用
  装箱扩展）；
- [`MptpContext`]：请求上下文（方法 + 位置 + 零拷贝路由参数 + 会话）；
- [`AppServices`] / [`ConnectionServices`] / [`RequestState`]：应用、连接、请求三种显式
  作用域；`ConnectionServices` 只能由 `AppServices` 创建并持有其引用，router 按值接收
  连接作用域；状态按类型读取，不再作为 router / middleware / endpoint 的类型参数；
- [`TrFromRequestParts`]：把认证身份、请求作用域事实与可克隆共享服务提取成业务方法参数，
  另有 [`App`] / [`Conn`] 作用域句柄；
- [`ControllerBase`] 与 [`TrController`]：controller 的每请求基础视图（method / location /
  route / header / auth identity / cancel / 待写响应头）与装配期契约（interface /
  patterns / installer / 中间件装配）；
- [`TrFromHeaderParam`]：把请求头文本解析成业务类型，配合宏的
  `#[rpc(param = "...", from = "header")]`；
- [`TrMiddleware`] + [`Pipeline`] + [`TrMiddlewareNext`]：洋葱中间件链，按
  [`EndpointMetadata`] 短路；作者 trait 用自然 RPITIT，bump 装箱由框架内部自动完成；
  `next` 只借用 `ctx` 一次 `.await`，返回后中间件仍可借用 `ctx` 读取最终状态 /
  `reply_written()` / pending headers / `RequestState`，或写定制回复；
- [`RequestCancel`]：对象安全的取消句柄（擦除 `abs_cancel::TrCancellationToken`）；
- [`RouteParams`]：零拷贝路径参数（参数名借路由表、值借 `location`）；
- [`TrRouteMatcher`] + [`RadixRouter`]：分层匹配（handler 规则 → 子 router → 根 endpoint），
  复用 `matchit_route`，方法糖 `head/view/post/drop/push/pull/call`；405 与 Root 也使用
  空元数据的合成端点经过同一管线（端点/组 `RequireAuth` 不适用于框架结果）；
- [`RouteResultKind`] 与 `MptpContext::route_kind` / `route_allowed_methods` /
  `route_candidates`：请求内只读路由视图；[`TrRouteMatcher::route_candidates`] /
  `RadixRouter::route_candidates` 按路径返回零分配借用视图 [`RouteCandidates`]（不按方法
  过滤、不执行 handler，优先级与 `match_route` 一致）；
- [`ErrorBoundaryMiddleware`]（配 [`TrErrorResponder`]/[`ErrorResponse`]/[`InternalErrorResponder`]）：
  未开始回复的错误按策略改写状态/体/头，不泄漏细节；已开始回复不重写；写完仍返回 `Err`
  以保留外层观测与 `with_error_hook`，pending headers 照常合并；
- 可复用观测中间件：[`RequestIdMiddleware`]（`RequestId` 请求状态 + `x-request-id` 响应头）、
  [`RequestLogMiddleware`]（最终有效状态/失败标记/耗时/请求 ID）与
  [`ActionTraceMiddleware`]（读取 [`ActionName`] 元数据，动作前后 hook，可写动作响应头）；
- [`HeadIntrospectionMiddleware`]：opt-in 的默认 Head 自省——无显式 Head 端点时按调用者做
  端点级 `RequireAuth` 评估，返回 `200` 无体 + 临时头 `0x009F`（`Available_Methods`），
  不执行 handler、不做资源级授权；
- [`RadixRouter`] 实现 `mptp_smux::serving::TrServeHandler`，可直接交给 `MptpServlet`；
- [`ReqHandlerTarget`]：旧 `abs_mptp::serving::TrReqHandler` 到 [`TrEndpointHandler`] 的
  适配器（仅适用于 `Send` 传输，如 tokio）。

**尚未实施**（后续 round）：运行期增删（`remove_route`，需 no_std 读多写少锁）、
`TrRouter` 注册契约与 `TrRouterExt` 扩展 trait、类型化路径参数（`TrRouteParams` + derive
编译期校验）、异步请求体/上传提取器、可选缺省值与统一结果类型、`!Send`（compio）传输的
非 `Send` handler 变体；资源级授权与 Head 自省的资源级评估、应用 Host / HostedService、
超时/限流、流生命周期清理钩子与根元数据保护仍按后续 issue 规划。

## 作者 trait 与自动装箱

需要请求级 bump 装箱的作者 trait（[`TrEndpointHandler`]、[`TrMiddleware`]）都只要求实现者
返回普通 `Future` / 自然 RPITIT：`TrEndpointHandler::handle` 与 `TrMiddleware::call` 的
函数体直接写 `async move { ... }`，不需要 `ctx.bump_clone()`、`bump_future_` 或
`MiddlewareFuture`。框架在对象擦除边界通过 crate 内的自动对象安全扩展完成装箱；
`Endpoint::new(pattern, methods, handler, bump)` 与
`RadixRouter::new(root_handler, connection_services)` /
`RadixRouter::new_in(root_handler, connection_services, bump)` 直接接收 handler 实现值，
应用装配代码不再需要构造 `Arc<dyn ...BumpExt...>`。

## 示例

- [`examples/im_session.rs`](examples/im_session.rs)：按 `mptp_im_demo` 的 `im/v1`
  演示端点元数据、类型校验中间件、Call / Pull / Push handler 与 router 装配；可运行：

  ```bash
  cargo run -p mptp_serving --example im_session
  ```

## 设计文档

- [`dev-notes/2026-11-12-1845-mptp-serving-framework.md`](../dev-notes/2026-11-12-1845-mptp-serving-framework.md)
- [`dev-notes/mptp-api-plan-20261112-1850.md`](../dev-notes/mptp-api-plan-20261112-1850.md)

[`mptp_smux`]: ../mptp_smux
[`matchit_route`]: https://github.com/ljsnogard/str_util_rs
[`Endpoint`]: crate::Endpoint
[`EndpointMetadata`]: crate::EndpointMetadata
[`TrEndpointHandler`]: crate::TrEndpointHandler
[`MptpContext`]: crate::MptpContext
[`TrMiddleware`]: crate::TrMiddleware
[`TrMiddlewareNext`]: crate::TrMiddlewareNext
[`Pipeline`]: crate::Pipeline
[`RequestCancel`]: crate::RequestCancel
[`ReqHandlerTarget`]: crate::ReqHandlerTarget
[`RouteParams`]: crate::RouteParams
[`TrRouteMatcher`]: crate::TrRouteMatcher
[`RadixRouter`]: crate::RadixRouter
[`RouteCandidates`]: crate::RouteCandidates
[`RouteResultKind`]: crate::RouteResultKind
[`ErrorBoundaryMiddleware`]: crate::ErrorBoundaryMiddleware
[`TrErrorResponder`]: crate::TrErrorResponder
[`ErrorResponse`]: crate::ErrorResponse
[`InternalErrorResponder`]: crate::InternalErrorResponder
[`RequestIdMiddleware`]: crate::RequestIdMiddleware
[`RequestLogMiddleware`]: crate::RequestLogMiddleware
[`ActionTraceMiddleware`]: crate::ActionTraceMiddleware
[`ActionName`]: crate::ActionName
[`HeadIntrospectionMiddleware`]: crate::HeadIntrospectionMiddleware
[`AppServices`]: crate::AppServices
[`ConnectionServices`]: crate::ConnectionServices
[`RequestState`]: crate::RequestState
[`TrFromRequestParts`]: crate::TrFromRequestParts
[`TrFromHeaderParam`]: crate::TrFromHeaderParam
[`ControllerBase`]: crate::ControllerBase
[`TrController`]: crate::TrController
[`App`]: crate::App
[`Conn`]: crate::Conn
