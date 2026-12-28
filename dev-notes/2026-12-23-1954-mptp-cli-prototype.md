# mptp_cli 雏形（进行中）

## GitHub issue

- [#17 mptp_cli：curl 风格 MPTP 命令行工具雏形（compio + TUI）](https://github.com/ljsnogard/mptp_rpc/issues/17)
  — 状态：OPEN，雏形实现中，参数/公开 API 尚未定稿。
- [#20 mptp_client：完整客户端中间件链、策略注入与 MPTP 3xx/核心策略下沉](https://github.com/ljsnogard/mptp_rpc/issues/20)
  — 状态：OPEN，分步实施中；实现进度与 API 收敛记录见该 issue 评论。
- [#21 mptp_serving 与 mptp_client 双端对齐：中间件安全后置、405/Root 管线、错误边界、观测与 Head 自省](https://github.com/ljsnogard/mptp_rpc/issues/21)
  — 状态：OPEN，服务端对齐已落地；`mptp_cli` 验证集改用框架中间件并转为正向实证。

## 当前实现要点

- 新增 `crates/mptp_cli`，默认使用 compio 运行时；用 `buffex_compio_adapt` 把
  compio 流接上 buffex 环，用 `smux_core` 完成 invite/listen 握手与 `MuxConnection`。
- 客户端不另起炉灶：请求层用 `mptp_client::PluggableMptpClient` /
  `TrMptpClientBumpExt`，配置与 ring 准备直接用 `rpc_core_v1::ClientConfig` /
  `ClientPrepFactory`；示例服务端复用 `mptp_serving` 的 router/endpoint/servlet。
- 目标地址：`tcp://host:port`、`uds:///path`、
  `socks5://[user:pass@]proxy:port/target:port`（含无认证与用户名/密码认证）。
- 一次性模式：`<METHOD> <LOCATION>`、`-H KEY: VALUE`、`-d` / `--data-file`、
  `--chunked`、`--timeout-ms`，输出 `text` / `json` / `raw`。
- TUI 模式（`--tui`）：ratatui 界面，可不带 `--target` 进入；界面顶部有“连接目标”框，
  目标改动会立即断开旧连接并在约 500ms 防抖后自动重连（目标框内 Enter 立即连接），
  连接建立后 `Ctrl+S` 发送并复用同一连接；`Tab` 切换字段、`Ctrl+T` 分块、
  `PgUp/PgDn` 滚动回复。
- 说明模式：`--help` / `-h` 输出 curl 风格的面向人类帮助；`--skill` 输出面向 AI 的
  Markdown 使用说明；两者都不需要 `--target`，也不建立连接。
- 示例 `examples/echo_server.rs`：`Call /echo` 原样回显请求体，用于手工联调；
  已实际启动该示例并通过 tmux 验证 TUI 发送与回复展示。
- Cookie / AuthChallenge / 自动请求头 / 重定向（策略已下沉到 `mptp_client`，见 #20）：
  连接持有共享 `InMemCookiesJar` 与记录存储；`mptp_client::cookies` 负责作用域、记录与行
  文本格式，`MptpCookieRecordPlugin` 在 `Set-Cookie` 写回时同步记录；`--cookie` /
  `--cookie-jar` 支持文件复用；401 自动登录由 `MptpLoginRequestProvider` +
  `AuthChallengePolicy::retry_on_missing_or_invalid()` 装配，CLI 只实现共享连接上的
  `TrMptpLoginExecutor`；`--auth-token` 与 `--header-when` 映射为 `HeaderRule` 请求
  初始化器；`--follow-redirects` 映射为 `RedirectPolicy::limited(10)`。文本输出解码
  `Auth_Challenge` / `Set_Cookie`。
- 报告结构：`ExchangeReport { target, elapsed_ms, request, response, error }`，体按
  `utf8` 或 `hex` 编码。
- 报告 JSON 由 denco 家族序列化：`denco_macro` 派生 `Encode`/`Decode`，
  `json_denco::JsonEncoder` + `abs_denco` 同步驱动输出紧凑 JSON；不引入 serde /
  serde_json。
- `tests/serving_cross_cutting.rs`（19 个真实连接用例）改用 `mptp_serving` 框架能力：
  `RequestIdMiddleware` / `RequestLogMiddleware` / `ErrorBoundaryMiddleware` /
  `ActionTraceMiddleware` + `ActionName` / `HeadIntrospectionMiddleware`；把原来的
  缺口断言转为正向（405/Root 经管线、错误边界定制 500），并补充 Head 自省（`0x009F`
  `Available_Methods`）、301/302/303 + `Location` 跟随与不跟随、循环 / 跳数 /
  `Location` 校验、3xx Set-Cookie 重匹配、403 不登录与登录重试预算、401/403 短路
  Set-Cookie、端点元数据覆盖组默认等验证（定稿于 #21）。

## 尚未定稿 / 后续

- suffix 流、请求失败后的自动重连、TUI 多请求并发、TUI 自动化测试尚未实现；
  自动认证重试仅覆盖可重放的非流式请求（`Head` / `View`）。
- 客户端中间件 / `ErrorPolicy` / 自定义 `AuthChallengePolicy` / `RedirectPolicy`
  注入仍由 `mptp_client` 单测与 `rpc_core_v1` 的 `policy_e2e` 验证；`mptp_cli` 不暴露
  插件注入公共 API；资源级授权、Host/HostedService、超时/限流与流生命周期仍按后续
  issue 规划。
- `rpc_core_v1` 缺省已改为 `rt-compio`，与 CLI / smux 默认装配统一；旧的
  `policy_e2e` 是 tokio 夹具，挂在 `rt-tokio` feature 上（`just e2e` 显式启用）。
  若下游显式启用 `rt-tokio` / `rt-smol` 覆盖后端，`mptp_cli` 启动仍会报运行时错误。
