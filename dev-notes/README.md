# dev-notes

## 文件命名规范

文件格式一律为 Markdown。

文件名一律为 `YYYY-MM-DD-HHMM-[主题].md`，即**日期和时间在前、主题在后**；日期时间取
创建/整理该文档时的本地时间，例如 `2026-12-16-0634-client-server-policy.md`。

## Issue 索引

- [#20 mptp_client：完整客户端中间件链、策略注入与 MPTP 3xx/核心策略下沉](https://github.com/ljsnogard/mptp_rpc/issues/20)
  — 状态：OPEN（第 1–4 步已提交并记录进度评论）；客户端中间件两阶段、`HeaderRule`、
  Cookie 记录、登录 provider、`RedirectPolicy`、`ErrorPolicy` 的定稿见该 issue 与
  `2026-12-23-1954-mptp-cli-prototype.md`。
- [#21 mptp_serving 与 mptp_client 双端对齐：中间件安全后置、405/Root 管线、错误边界、观测与 Head 自省](https://github.com/ljsnogard/mptp_rpc/issues/21)
  — 状态：OPEN（实施中，进度见该 issue 评论）；定稿结论：洋葱 `TrMiddlewareNext` 生命周期、
  405/Root 经合成 Endpoint 进管线、`RouteCandidates` 候选查询、`ErrorBoundaryMiddleware`、
  `RequestLog`/`RequestId`/`ActionTrace` 可复用中间件、opt-in `HeadIntrospectionMiddleware`
  与临时头 `0x009F Available_Methods`；`mptp_cli` 验证集改用框架能力并补 3xx/Head/错误边界实证。
- [#16 步骤 3 路线](https://github.com/ljsnogard/mptp_rpc/issues/16)、
  [#17 mptp_cli 雏形](https://github.com/ljsnogard/mptp_rpc/issues/17) — 状态：OPEN；
  历史分析与后续规划索引，当前实现以代码与 issue 评论为准。
- [#22 mptp_serving：把 bump future 装箱从中间件作者代码中隐藏](https://github.com/ljsnogard/mptp_rpc/issues/22)
  — 状态：OPEN（本轮实施）；定稿结论：`TrMiddleware`/`TrEndpointHandler` 作者 trait 统一用
  自然 RPITIT，框架内部自动对象安全装箱（`TrMiddlewareBumpExt`/`TrEndpointHandlerBumpExt`
  均为 crate 内部）；`Endpoint::new(pattern, methods, handler, bump)` 与
  `RadixRouter::new(_in)(root_handler, connection_services[, bump])` 直接接收 handler 实现，
  `router.allocator()` 取代 `router.root()`；作者侧不再出现 `bump_future_`。
