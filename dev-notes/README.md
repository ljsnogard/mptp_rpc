# dev-notes

## 问题跟踪与设计讨论（issue-first，2026-12-06 起）

本项目管理约定与工作区 `old-cantare/AGENTS.md` §0/§11 一致：

- **所有新问题、缺口、待决设计细节**：先在 [GitHub Issues](https://github.com/ljsnogard/mptp_rpc/issues)
  开 issue，并在 issue 内讨论、定稿；issue 是问题与设计决策的唯一事实来源。
- **dev-notes 只做三件事**：① 本文件维护的 issue 索引；② 本地想法/草稿讨论；
  ③ issue 定稿后的稳定结论摘要（标注 `定稿于 #N`）。
- **不得在本目录内定稿设计决策**；与 issue 或最新代码冲突时，以两者为准。
- 交接提示词只列「必读 dev-note + 必须跟进/关闭的 issue」，不内联易过时的方案细节。

### issue 索引

（新增 issue 时在此登记；关闭的保留编号并标注状态）

- [#1 协议标准：MPTP 结构化 Cookie、AuthToken、AuthChallenge 与 401/403 语义](https://github.com/ljsnogard/mptp_rpc/issues/1)：
  已定稿并实现、验收通过（2026-12-16，已关闭；用户确认按推荐方案）。覆盖 cookie key/value 同构与命名空间隔离、
  `Cookie` 聚合数组 / `Set-Cookie` 重复头、`Expiration` 相对寿命、AuthToken 标准 cookie key、
  新增 `Auth_Challenge` 标准响应头、401/403 语义与 `abs_mptp` 标准 trait。
  关联：[`2026-12-15-1225-cookies-jar.md`](2026-12-15-1225-cookies-jar.md)、
  [`2026-12-15-1900-auth-token-cookie.md`](2026-12-15-1900-auth-token-cookie.md)、
  [`2026-12-15-1935-auth-challenge-flow.md`](2026-12-15-1935-auth-challenge-flow.md)。
- [#2 InMemCookiesJar：host/path/Secure/过期匹配与异步协作锁](https://github.com/ljsnogard/mptp_rpc/issues/2)：
  已定稿并实现、验收通过（2026-12-16，已关闭；用户确认按推荐方案）。覆盖 nouri request target 解析与 host/path
  规范化、域匹配与路径匹配、无 authority 时的 host 语义、Secure/显式 Cookie/响应状态策略、
  `InMemCookiesJar` 的异步协作锁、快照、排序、容量与测试矩阵。
- [#3 服务端认证/授权/挑战/响应收尾中间件与 pending response headers](https://github.com/ljsnogard/mptp_rpc/issues/3)：
  已定稿并实现、验收通过（2026-12-16，已关闭；用户确认按推荐方案）。覆盖 `RequireAuth` 元数据、`TrAuthVerifier`、
  `AuthMiddleware`、401/403 短路、pending response headers、AuthToken 签发/注销/轮换 helper，
  以及登录/登出不进入 `#[rpc]` 宏的边界。
- [#4 客户端操作策略框架：AttemptController、结果分类与 AuthManager](https://github.com/ljsnogard/mptp_rpc/issues/4)：
  已定稿并实现新入口、验收通过（2026-12-16，已关闭；用户确认按推荐方案，暂不改 `rpc_svc_macro`；
  `ClientProxy::with_policy` 与宏的通用 policy 透传留待后续）。覆盖客户端操作层策略
  框架、单一 `AttemptController`、认证挑战有限重试、singleflight、登录绕过、取消/预算、
  cookie jar 在操作层的接线与 `TrConfig::CookiesJar` 基线修复。
- [#5 服务端路由与 request target authority 的衔接](https://github.com/ljsnogard/mptp_rpc/issues/5)：
  已定稿并收尾、验收通过（2026-12-16，已关闭；用户确认按推荐方案；文档/测试收尾由
  #6 canonical path 共用与 #7 客户端 cookie target 路径语义落地）。维持 `location` 为资源路径，
  服务端路由不解析 RFC 3986 request target，也不为 authority 改动路由；`matchit_route`
  保持纯 path router（[str_util_rs#1](https://github.com/ljsnogard/str_util_rs/issues/1)），
  路径规范化由协议/请求入口统一定义，路由与 Cookie/Auth 共用。若未来协议扩展 authority，
  在 `abs_mptp` / `mptp_wire` 的通用 request-target 层用 `nouri` 解析一次，不交给路由模式。
  关联：[`2026-10-20-0200-mptp-protocol.md`](2026-10-20-0200-mptp-protocol.md)、
  [`2026-12-15-1225-cookies-jar.md`](2026-12-15-1225-cookies-jar.md)。
- [#6 统一 canonical path 规范化入口：路由与 Cookie/Auth 共用同一份 path](https://github.com/ljsnogard/mptp_rpc/issues/6)：
  已定稿并实现（2026-12-16，用户确认按推荐方案，已关闭）。在 `mptp_wire::path` 新增中性
  `normalize_path`（`cookies::normalize_path` 与 crate 根保留兼容 re-export）；服务端请求入口
  (`mptp_serving::serve_handler_`) 规范化一次，路由、`MptpContext` 与 cookie 目标共用。
  规则：补前导 `/`、删除 dot-segment、折叠重复 `/`、保留尾 `/`；不做 percent-decoding，
  不剥离 `?` / `#`。`rpc_core_v1::messaging::concat_location` 保持拼接职责并更新文档。
- [#7 ClientPolicy::cookie_request_target 按路径语义收敛（authority 解析边界）](https://github.com/ljsnogard/mptp_rpc/issues/7)：
  已定稿并实现（2026-12-16，用户确认按推荐方案，已关闭）。`ClientPolicy::cookie_request_target`
  只按 canonical path 与默认 host 构造目标，不再从 `location` 解析 authority；
  `CookieRequestTarget::from_target` 保留为通用解析能力并在文档中注明边界。
- [#8 端到端真实连接集成测试基线（客户端策略 + 服务端认证/Cookie）](https://github.com/ljsnogard/mptp_rpc/issues/8)：
  已定稿并实现（2026-12-16，用户确认方案 A，已关闭）。在 `rpc_core_v1/tests/policy_e2e.rs`
  新增真实 tokio TCP + `smux_core` 夹具；`rpc_core_v1` 仅新增 path dev-dependency
  `mptp_serving`。覆盖公共/受保护资源、401/403 短路与挑战、pending response headers /
  `Set-Cookie`、cookie 自动携带与更新/轮换、可重放 unary 认证重试一次、403 不重试、
  取消/预算、同认证域 singleflight 与 canonical path 路由。
- [#9 mptp_smux 请求体 drain 使用 exactly(4096)，小分块体在短路响应收尾时失败](https://github.com/ljsnogard/mptp_rpc/issues/9)：
  已修复（2026-12-16，已关闭）。`mptp_smux::copy_::drain_to_end_async_` /
  `drain_to_eof_async_` 改用 `Demand::no_more_than(4096)`，并让 drain 真正搬走借出的段以推进
  消费量；新增小分块/小定长 drain 单元测试与 401 短路端到端用例。
- [#10 mptp_smux: 复用 abs_buff::pipelining::PipeJoin 替代 copy_all_async_ 的重复搬运循环](https://github.com/ljsnogard/mptp_rpc/issues/10)：
  已实现并关闭（2026-12-16）。`copy_all_async_` 改为 `PipeJoin` 适配层，保留 `CopyError`
  错误映射、预取消检查与 `TrConsumerState` / `TrProducerState` 缺失回退；`copy_sized_async_`
  保留限长实现。排空扩展拟议见 [buffex.rs#2](https://github.com/ljsnogard/buffex.rs/issues/2)。
- [#11 高层 MPTP 客户端插件系统：独立 mptp_client crate、TrMptpPluginsManager（GAT）与可扩展 PluggableMptpClient](https://github.com/ljsnogard/mptp_rpc/issues/11)：
  已实现并验收通过（2026-12-17，已关闭）。新增独立 crate `crates/mptp_client`：GAT 插件
  管理器（Cookies / Credentials / AttemptPolicy 槽位恒存在并带无害默认实现）、
  `mm_ptr::Shared`/`Weak` 的 cookie/credential 与 attempt-policy 插件；`PluggableMptpClient`
  已实现标准 `TrMptpClient`，接入请求快照、插件准备/观察、401 自动认证恢复（请求体捕获
  重放、旧会话释放、suffix/流式/预算/取消约束）与统一错误边界。旧 `send_unary`/旧插件
  入口已移除；旧 `policy_` 核心类型保留给 #12 替换 `ClientPolicy`。真实连接测试与文档已
  更新；RPC typed codec/`ClientProxy`/宏接入见 #12。
- [#12 RPC typed 操作适配与 ClientProxy/#[rpc] 宏接入（直接替换 ClientPolicy，依赖 #11）](https://github.com/ljsnogard/mptp_rpc/issues/12)：
  开放待实施（依赖 #11 已于 2026-12-17 完成）。用 `mptp_client` 的插件管理器替换
  `rpc_core_v1::ClientPolicy` 及相关策略面（不保留兼容 facade），将 typed unary 与
  `ClientProxy`/`#[rpc]` 宏接入插件生命周期；后续工作清单见 #12 最新评论。
- [#14 MPTP 通用请求 Builder 层：TrMptpClient 共享方法糖与泛型 Response](https://github.com/ljsnogard/mptp_rpc/issues/14)：
  已实现待验收（2026-12-18）。新增传输无关 crate `mptp_msging`：`TrMptpClientBumpExt`
  用关联 `Bump`（并要求 `Borrow<Bump>` 与 `TrBumpListAlloc + AllocatorClone + Send +
  Sync`）提供 `request` / `head` / `view` / `post` / `drop` / `push` / `pull` /
  `invoke` 方法糖，通用 `RequestBuilder` 携带独立 Bump 并在发送时移交前缀；新增
  `TrMptpCloseReqSession` 子 trait 表达显式 `close_req_async`，标准会话与插件会话已实现。
  `MptpClient` 旧低层 `RequestBuilder` / `.dock()` / `Response<C>` 与 `rpc_core_v1`
  保持兼容；真实连接测试覆盖通用方法糖、定长/分块请求体、后缀与 close；设计记录与
  实现状态见 issue。
- [#15 重构 mptp_serving 状态作用域与请求提取器（去除 S/R 泛型扩散）](https://github.com/ljsnogard/mptp_rpc/issues/15)：
  已实现待验收（2026-12-20，分支 `refactor/serving-scoped-state`，合并目标
  `feat/asp.netcore-demo`）。移除 serving 接口链的 `S`/`R` 状态泛型，改为
  `AppServices` / `ConnectionServices` / `RequestState` 显式作用域与
  `TrFromRequestParts` 提取器；`AuthMiddleware` 写入 `AuthIdentity`，
  `App<T>` / `Conn<T>` / `AuthIdentity` 提取由端到端测试覆盖。
  后续 `rpc_core_v1` / `rpc_svc_macro` 的使用约束与 O-10 待决策见 issue；`rpc_svc_macro`
  因需要重写，不在本次迁移范围。
- [#16 步骤 3 路线：优先跑通 RPC 功能，再跑通 RPC + 中间件（基线校准与 PEBB 考虑）](https://github.com/ljsnogard/mptp_rpc/issues/16)：
  OPEN（2026-12-22，步骤 3 跟踪 issue；2026-12-23 完成 T3.1–T3.4 草稿，待用户评审/验收）。
  用户确认先以通用框架完整性为主、先跑通 RPC，再跑通 RPC + 中间件；允许 spike；对比
  结论先回填本 issue。Tier 1（RPC 基本功能）待补：重写 `rpc_svc_macro`、完成 `#12`
  typed 客户端接缝、最小装配/运行入口、真实连接验收（G-T1-01–04）；Tier 2（RPC +
  中间件）计划为 G-T2-01–11（资源授权、声明式绑定、元数据/管线、自省/默认 Head、流撤销、
  观测、流错误语义、O-10 等）。PEBB 维持应用/可选扩展的数据平面候选，本轮未 spike。
  基线校准见
  [`2026-12-22-1308-rpc-framework-baseline-calibration.md`](2026-12-22-1308-rpc-framework-baseline-calibration.md)；
  步骤 3 对比草稿（含 `R-*` 矩阵、分层与依赖）见
  [`2026-12-23-0132-rpc-framework-gap.md`](2026-12-23-0132-rpc-framework-gap.md)。
  第一阶段实施（G-T1-01–04）记录见文档 §0；`rpc_svc_macro` 已重写、#12 已落地，demo E2E 作为真实连接验收。

---

本目录保留**与语言无关的 MPTP 协议综述**，以及围绕 RPC 框架重构的决策与计划记录：

- **RPC 框架可行性研究计划（草案，2026-12-19）**：
  [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)
  为总纲；子计划分别为
  [`2026-12-19-0934-rpc-framework-requirements-plan.md`](archived/2026-12-19-0934-rpc-framework-requirements-plan.md)（需求总结）、
  [`rpc-framework-aspnetcore-plan-20261219-0935.md`](archived/rpc-framework-aspnetcore-plan-20261219-0935.md)（ASP.NET Core 参考应用）、
  [`2026-12-19-0936-rpc-framework-gap-plan.md`](2026-12-19-0936-rpc-framework-gap-plan.md)（对比与缺口结论）。
  目标是评估现有 `mptp_msging` / `mptp_serving` 基础设施是否足以支撑基于 Rust 的 MPTP RPC
  框架；当前均为未定稿计划，待讨论修正后按步骤执行。已明确：参考应用采用浏览器客户端
  与 ASP.NET Core 服务端，实时部分同时实现 SignalR 与 SSE，认证只用 Cookie，参考应用
  入库到 `external/`，步骤 3 的路线/对比结论按用户 2026-12-22 决定先登记到跟踪 issue
  （当前 #16），实现 issue 仍需用户确认；不设时间盒，每一步按评审意见迭代并小批量提交。
  **当前状态：步骤 1 已按再评审收口；步骤 2 的参考应用与 T2.1–T2.8 产出已完成，
  2026-12-19 按用户反馈重写了直接面向 Rust 实现的代码拆解文档（旧组件/源码文档保留为
  历史参考）；2026-12-22 完成 #15 后基线校准并建立步骤 3 跟踪 issue #16；
  2026-12-23 完成步骤 3 T3.1–T3.4 对比草稿（R-* 矩阵、Tier 1/Tier 2 G-* 候选、功能分层
  与依赖），结果已回填 #16，待用户评审。**
  2026-12-22 的 #15 后基线校准（含 PEBB 广播候选与步骤 3 优先级）见
  [`2026-12-22-1308-rpc-framework-baseline-calibration.md`](2026-12-22-1308-rpc-framework-baseline-calibration.md)。
  2026-12-23 的步骤 3 对比草稿（结论以 #16 为准）见
  [`2026-12-23-0132-rpc-framework-gap.md`](2026-12-23-0132-rpc-framework-gap.md)。
  步骤 1 产出：
  [`2026-12-19-1006-rpc-framework-requirements.md`](2026-12-19-1006-rpc-framework-requirements.md)
  （T1.1/T1.2 需求与场景）、
  [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)
  （T1.3 `R-*`）、
  [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)
  （T1.4 `C-*`）、
  [`2026-12-19-1516-rpc-framework-open-questions.md`](archived/2026-12-19-1516-rpc-framework-open-questions.md)
  （T1.5 已确认的步骤 2 工作默认）。
  需求重复模式与组件组合的独立建模报告见
  [`2026-12-19-1215-rpc-framework-pattern-model.md`](2026-12-19-1215-rpc-framework-pattern-model.md)；
  `mptp_absmq` 仅作为可选框架间协作附录
  [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)，
  不进入核心/P0。前序独立评审（已归档）见
  [`archived/rpc-framework-study-review-20261219-1431.md`](archived/rpc-framework-study-review-20261219-1431.md)；
  最新再评审见
  [`2026-12-19-1654-rpc-framework-study-review.md`](archived/2026-12-19-1654-rpc-framework-study-review.md)，
  配套愿景与价值评估见
  [`2026-12-19-1654-rpc-framework-vision-and-value.md`](2026-12-19-1654-rpc-framework-vision-and-value.md)；
  步骤 1 交接提示词（已归档）见
  [`archived/rpc-framework-next-session-20261219-1450.md`](archived/rpc-framework-next-session-20261219-1450.md)；
  步骤 2 交接提示词见
  [`rpc-framework-next-session-20261219-1802.md`](archived/rpc-framework-next-session-20261219-1802.md)。
  步骤 2 产出：参考应用 [`../external/aspnetcore-chat/`](../external/aspnetcore-chat/)、
  面向 Rust 实现的代码拆解
  [`2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md`](2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md)、
  历史组件协作/代码解析/R-C 覆盖/T1.5 观察
  [`2026-12-19-1830-rpc-framework-aspnetcore.md`](2026-12-19-1830-rpc-framework-aspnetcore.md)、
  历史源码阅读与原理抽象
  [`2026-12-19-1830-rpc-framework-aspnetcore-source.md`](2026-12-19-1830-rpc-framework-aspnetcore-source.md)、
  开工阅读摘要与探针清单
  [`2026-12-19-1815-rpc-framework-aspnetcore-startup.md`](archived/2026-12-19-1815-rpc-framework-aspnetcore-startup.md)。
  步骤 3 交接提示词见
  [`2026-12-23-0115-rpc-framework-next-session.md`](2026-12-23-0115-rpc-framework-next-session.md)；
  上一轮交接提示词保留为历史
  [`2026-12-19-1900-rpc-framework-next-session.md`](2026-12-19-1900-rpc-framework-next-session.md)。
- [`docs/mptp-request-to-cookie.md`](../docs/mptp-request-to-cookie.md)：
  **使用指南**（非设计决定）：从 `MptpClient::view` 的最小请求开始，逐层解释请求前缀、
  头表、请求/回复体、结构化 `Cookie` / `Set-Cookie` 的线上字节与对端反应，直到
  `InMemCookiesJar` / `ClientPolicy` 自动携带与更新 Cookie。
- [`2026-10-20-0200-mptp-protocol.md`](2026-10-20-0200-mptp-protocol.md)：通信格式（前缀、头表、
  定长 / 分块体、后缀流、会话顺序）与实现模型；
- [`rpc-preludes-20261022-2110.md`](archived/rpc-preludes-20261022-2110.md)：`rpc_core_v1::preludes`
  的导出内容与后续文档补全清单。
- [`router-20261106-0112.md`](archived/router-20261106-0112.md)：分层 router 的设计提案——
  可注入的注册契约 `TrRouter`（**添加规则只有两个入口**：绑定 handler / 绑定子 router）
  与匹配契约 `TrRouteMatcher`；每个 router 以自己为根的局部路由表，父层不枚举子 router
  内部规则；每个 router 自带根 handler（顶层绝对根 / 子 router 相对根，下层未命中不上抛）；
  七种访问方法用类型化方法糖（规则由参数类型 `P::PATTERN` 提供，derive 宏编译期校验
  `{id}` 与 handler 参数结构体字段一致）或 `MethodSet` 绑定；运行期动态增删；请求级
  `RequestCancel`；
  以及「资源 = handle + 绑定、不抽 `TrResource` trait」的资源模型；含 trait 设计与示例
  用法。初稿的两层 router / 全局单表 / level+interface+scope / 静态动态双入口等方案已被
  取代。
- [`2026-11-10-0730-mptp-smux.md`](2026-11-10-0730-mptp-smux.md)：`mptp_smux` 的职责
  边界与 README 依据：MPTP over `smux_v1` 的定位、与未来 `mptp_quic` 的共通点、
  当前各层使用方式、越界与缺口，以及 `client` / `server` feature 的目标划分。
- [`mptp-smux-refactor-20261111-0650.md`](archived/mptp-smux-refactor-20261111-0650.md)：
  `mptp_smux` 的七种 AccessMethod 标准实现、服务端单一 `TrServeHandler` / `MptpServlet`、
  `SessionCore` 共享会话、`no_std` + `client` / `server` feature，以及 Router 迁出本 crate
  的设计与验收清单。
- [`mptp-smux-demo-20261111-1934.md`](archived/mptp-smux-demo-20261111-1934.md)：
  `mptp_smux_v1_demo` 重写为 Bevy 太阳系场景的规划与实施记录：客户端 / 服务端直接
  MPTP，`abs_art-facade` + compio，每进程最多两个业务线程，Bevy 客户端 feature-gated，
  `bevy_egui` 滑杆，denco 编解码，每客户端一条 MPTP 连接；订阅模型为 `View` 目录发现 +
  每行星 `Pull` 数据流，支持选择性订阅 / 退订 / 重新订阅；后缀流按 chunk 无限写入。
  阶段 A 的 `SuffixStream` 与 16 项无 Bevy 集成测试已实施；记录了两条 smux 行为缺口
  （丢弃 `Response` 不可观察、对端消失时 `income_async` 不一定报错）及 demo 的业务层
  对策。2026-11-12 追加中文字体、行星纹理、双视角相机、可调光照与 `PlanetParams`
  广播的实施记录。
- [`scene-param-evolution-20261112-1251.md`](archived/scene-param-evolution-20261112-1251.md)：
  以 demo 的需求变化为例，记录 `mptp_smux` 的传输不变量、场景业务契约的不变量，以及
  `PlanetParams` 的可变范围、服务端清洗、开放纹理主题编号和后续需要新 API 的情形。
- [`2026-11-12-1845-mptp-serving-framework.md`](2026-11-12-1845-mptp-serving-framework.md)：
  MPTP 服务端框架设计：借鉴 ASP.NET Core 的四层关注点分离（路由只匹配、端点携带元数据、
  中间件按元数据执行策略、处理器只关心业务），用 Salvo 式基于路由规则的路径树组织功能；
  明确不用 Salvo 的 Depot（类型擦除状态袋）与 Tower 的 `Service`/`Layer` 类型体操。
- [`mptp-api-plan-20261112-1850.md`](archived/mptp-api-plan-20261112-1850.md)：
  MPTP/SMUX API 优化计划：客户端行为收敛到「方法糖 + 类型状态 builder + 显式半关闭 /
  取消 / 超时」，服务端升级为「端点 + 元数据 + 中间件 + 处理器」，并把 QUIC 做成
  `abs_smux` 的第二个实现（`abs_mptp` 继续依赖 `abs_smux`，不抽 `abs_mux`）；含 P0–P4
  分阶段与公开 API 变更清单。
- [`integration-decisions-20261112-2045.md`](archived/integration-decisions-20261112-2045.md)：
  集成阶段的设计决策：取消令牌进 `MptpContext` 引入 `K: Clone` 公开约束（暂缓待确认）、
  框架保持 `Send`-by-design（compio 需非 `Send` 变体）、`MptpConnection` 属 `mptp_smux`
  绑定层、demo 迁移按 tokio 先行 / compio 待后。
- [`rpc-svc-macro-mptp-serving-20261112-2130.md`](archived/rpc-svc-macro-mptp-serving-20261112-2130.md)：
  `rpc_svc_macro` 面向 `mptp_serving` 的改造方向（设计稿）：从「service trait + interface
  marker + body enum 分派」改成「每个方法 = 一个 `Endpoint`」的 C# Attribute 形状（方法 +
  路径 + 元数据 + 参数来源），宏直接落在 `RadixRouter` / `Endpoint` / `EndpointMetadata` /
  `TrEndpointHandler` 上，退役 `RpcRouter` / `TrRpcService` / `TrRpcCallCtx`；含三个框架侧
  前置缺口、理想语法、场景 demo 前后对照与 P0–P3 分阶段。
- [`mptp-serving-gap-plan-20261113-0050.md`](archived/mptp-serving-gap-plan-20261113-0050.md)：
  `mptp_serving` 对齐框架设计稿的差距清单（G1–G7）与分阶段实施计划（Phase A–F），含
  每阶段文件 / 步骤 / 验收门槛、风险回退，以及**开新会话接续用的提示词**；面向
  「本会话做不完、跨会话推进」的场景。
- [`rpc-svc-macro-handlers-20261113-0700.md`](archived/rpc-svc-macro-handlers-20261113-0700.md)：
  `rpc_svc_macro` 的 handler 形态扩展：尾参 `TrCancellationToken` 与自由函数 handler 的
  落地记录，以及闭包 `FnHandler` + `bind_handler!` 的可行性结论（受 Rust 生命周期约束
  不可行，附 spike 证据与替代方案）。
- [`mptp-serving-implementation-20261113-0115.md`](archived/mptp-serving-implementation-20261113-0115.md)：
  上述差距计划的实施记录（round 27–31 / Phase A–F）：C1 泛型请求级状态 `R`、D1 `next`
  回调洋葱的 arena 放置方案、兜底 500 与观测 hook、元数据分配器参数化与组元数据继承，
  以及遗留缺口（宏的非 Pull 端点参数来源、跨 router 自动继承等）。
- [`rpc-code-first-trait-20261113-1230.md`](archived/rpc-code-first-trait-20261113-1230.md)：
  恢复「用 trait 定义 RPC 协议」的 code-first 能力调研：先拆解 ASP.NET Core /
  protobuf-net.Grpc 的「interface → `Method` 描述符 → per-method Endpoint → handler →
  activator」链路，再给出 mptp_rpc 的落点——`#[rpc(service)]` / `#[rpc(namespace, services)]` /
  `#[rpc(impl_of)]` 恢复为「trait 方法 = 一个 `Endpoint`」，用 `constcat` 编译期拼
  `NAMESPACE/SERVICE_NAME/OPERATION`、每方法一个 owned 请求结构体、服务端 handler 由
  `impl_of` 生成；含 2026-11-13 评审决策（不兼容旧格式、独立 `rpc_serv_ext`、
  `RpcEndpointInfo`、去 `path` 术语、denco `()` 支持）、完整样式代码、P0–P5 计划与
  公开 API 变更清单。
- [`2026-11-15-1120-rpc-svc-macro-call.md`](2026-11-15-1120-rpc-svc-macro-call.md)：
  code-first Call 的宏落地记录——`#[rpc(service = "...", api = X)]` trait 与
  `#[rpc(impl_of(X))]` 的生成形状、隐藏关联类型 `__Req_*` / `__Call` 的跨 crate 命名方案、
  `mptp_im_demo` 迁移（手写 dispatcher 删除、类型 ID golden 不变）、两处实现偏差
  （整枚举解码后再校验、未知变体 400）与验收结果。

历史设计笔记已移除；协议细节以这份综述为准。后续若需要新增调研或决策记录，仍按下面的命名
规范存放，但不应把综述中的规范内容拆散回多篇笔记。

## 文件命名规范

文件格式一律为 Markdown。

文件名一律为 `YYYY-MM-DD-HHMM-[主题].md`，即**日期和时间在前、主题在后**；日期时间取
创建/整理该文档时的本地时间，例如 `2026-12-16-0634-client-server-policy.md`。

- **模块类文档**：主题取模块名，例如 `2026-10-02-0548-connection.md`；
- **非模块类文档**：主题取文档自身的性质或方向，用小写英文短语，例如
  `2026-10-02-2322-outlook-concurrency.md`。
- `archived/` 内为历史归档，保留归档时的文件名，不随现行命名规则重命名。
- [`rpc-typed-push-pull-20261114-1300.md`](archived/rpc-typed-push-pull-20261114-1300.md)：
  类型化 Pull / Push 与类型头协议的设计 + 实施记录：A-01 生命周期 spike（不改
  `TrAsyncIterator` GAT，用共享守卫状态）、`Just` / `Slot` 语义、显式 64 位
  `DataTypeId` 与版本规则、`Call` / `Post` / `Pull` / `Push` 方向表、
  `RpcDataTypeInfo` / `RpcEndpointInfo`、有限 Push 边界、`mptp_smux` 增量
  （`RequestSuffixStream` / `into_resp_suffix_async`）与未决风险。
- [`2026-11-14-1945-type-id-denco.md`](2026-11-14-1945-type-id-denco.md)：用 denco 的结构化
  TypeId 统一 `Data_Type_Id` 的提案 + 决策记录：`rpc_core_v1/type-id` facade 默认开、
  `TrDataTypeId` blanket impl、`DataTypeId::from_nonzero_u64`、线上 ID 破坏的迁移、
  golden / 冲突检测、`rpc_svc_macro` 的 opt-in 提案（未实施，A-08 仍 GAP）与其余子项目
  的“改 / 不改”结论。
- [`rpc-client-headers-20261115-1600.md`](archived/rpc-client-headers-20261115-1600.md)：
  typed unary 客户端携带额外请求头的决策 + 实施记录：C1 / C2 / C3 选型，
  `ClientProxy::with_headers` + `call_endpoint_typed_with_headers_async` 的公开 API、
  宏生成代理的接线、合并顺序（额外头先写、协议头后写）、兼容性 / 迁移与验证。
- [`rpc-session-cookie-proposal-20261116-0843.md`](archived/rpc-session-cookie-proposal-20261116-0843.md)：
  **提案草案（未实施）**：MPTP 会话与 Cookie 语义。把 demo 的「手动附头」升级为框架能力：
  `mptp_wire::cookie`（解析 / 序列化）、`MptpClient` 连接级 `CookieJar`（自动处理
  `Set-Cookie` / `Cookie`，Pull / Push / unary 一致）、`ServingSession` 待写回复头
  （覆盖宏生成 Call 与 401）、`TrSessionStore` + `SessionMiddleware` + `IssueSession`
  元数据；含 `SessionId` 约定、scope / 过期 / 单值 `Headers` 现状、兼容性、安全与分阶段测试。
  另含 §12 扩展方案研究：固定 Dock 对作为会话——`DockBinding` 可保持；关闭 channel 是
  **MPTP** 的决定（`ServingSession::finish_async` / `MptpSession` drop），不是 smux 的硬约束；
  每请求 open/close 同一 pair 会吃 `Duplicate` / `WaitClose`（默认 5s、最少 1s），但**每会话
  一条持久 channel + unary keep-alive** 可行：需要新增 MPTP keep-alive 约定（`Connection`
  头 + 请求边界），顺序 unary 不需要新帧格式、也不需要改 `smux_v1`；限制是
  Pull/Push/suffix 不能复用、单 channel 串行有 HOL blocking、30s 空闲超时需要心跳。
  另含 §13 决策：**v1 不在 `#[rpc]` 宏里表达 Session / 授权**。授权留给服务端
  router / `SessionMiddleware` / endpoint metadata，客户端只靠连接级 CookieJar 自动附
  凭据，401/403 作为契约；宏保持“协议形状”职责。附 ASP.NET Core 的调研摘要
  （`UseAuthentication` / `UseAuthorization` / `[Authorize]` / `SignInAsync` / policy
  provider / result handler）、为什么不需要宏、服务端 / 客户端最小机制、收益与代价，
  以及唯一建议的可选宏改动：通用 `install_into_with_metadata` hook。
- [`2026-12-15-1225-cookies-jar.md`](2026-12-15-1225-cookies-jar.md)：
  **设计草案 v4（未定稿）**：带 authority 的 MPTP 结构化 Cookie 与
  `mptp_wire::InMemCookiesJar`。MPTP cookie 的 key/value 与 header 同构（key 为数字或字符串，
  value 为数字或带 `type_id` 的 MessagePack 对象），而不是 HTTP 文本。v2 吸收评审意见：
  request target 可带 URI
  authority，cookie 作用域纳入 host/host-only/Domain 匹配；不在 `abs_mptp` 抽象时间点/时钟，
  Set-Cookie 过期建议只用相对寿命、jar 接收裸 elapsed；jar 改用 `abs_sync.rs` 家族的
  协作式读写锁（`atomic_sync::rwlock::cooperative::CooperativeRwLock`）而非阻塞 `Mutex`；
  在 `abs_mptp::cookies` 补充 `TrSetCookie`（指令/属性）、`TrCookieRequest`（host/path/secure）、
  `TrCookieView`（host/host-only）等标准。v3 按 `TrHeaders` / `TrHeadersMut` 同键多值改造
  调整 wire 假设：`Set-Cookie` 可重复同名头，每个头值一条指令；请求 `Cookie` 仍推荐单个聚合
  有序数组。v4 补充 `nouri` / `matchit_route` 调研结论：`nouri` 可作为 RFC 3986 request
  target 解析器，但 host/path 的大小写、percent-decoding、IDNA、dot-segment、IPv6 规范化
  仍需 cookie 层补；`matchit_route` 只适合服务端路由，不用于 RFC 6265 path-match。
  另列出现有 trait 的其余缺口（`name/value: &str`、
  `url` 参数、借用返回与 `Send + Sync`/异步锁冲突、`TrConfig::CookiesJar` 缺实例与挂点）、
  InMemJar 的身份/作用域/过期/排序/容量/wire 形状、测试与待决问题，以及与旧会话 cookie 提案的
  取代关系。
- [`2026-12-15-1900-auth-token-cookie.md`](2026-12-15-1900-auth-token-cookie.md)：
  **规范草案（未定稿）**：MPTP AuthToken Cookie 表示。调研结论是 HTTP 没有统一的
  AuthToken cookie RFC；相关规范只有 RFC 9110 的认证框架、RFC 6750 Bearer token
  （禁止明文 cookie 存 bearer token、要求 TLS/短寿命/audience）、RFC 8959
  `secret-token` URI、RFC 6265/6265bis 与 RFC 10017 的 cookie 安全建议。草案提出
  `"mptp.auth_token"` 标准 cookie key + `AuthToken{token: Bin}` 结构化值 + 强制
  `secure`/host-only/窄 Path/短 TTL/轮换/不记录等要求，并给出与 `Authorization` 头的
  优先级约定与待决问题。
- [`2026-12-15-1935-auth-challenge-flow.md`](2026-12-15-1935-auth-challenge-flow.md)：
  **研判草案（未定稿）**：公共 / 受保护资源场景下的认证挑战与无感验证。结论：客户端
  无需预先知道哪些 API 要认证；服务端用 401 + 结构化 `AuthChallenge`（error/realm/
  scopes/可选 login_location）引导，403 表示凭据有效但权限不足；有效 token 期间由
  cookie jar 自动携带，服务端可在成功响应里用 `Set-Cookie` 主动轮换。token 过期后的
  恢复不能只靠协议自动重试（MPTP 一条 channel 一次请求/回复、请求体与 suffix 流
  不可重放、非幂等调用有副作用），推荐协议契约 + 客户端 AuthManager 仅对可重放的
  请求重试一次；并记录多 token/多 realm、挑战头形状、幂等键与流式认证等待决项。
