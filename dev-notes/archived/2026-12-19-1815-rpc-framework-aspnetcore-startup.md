# 步骤 2 开工：阅读摘要与探针清单

> 状态：**步骤 2 执行准备记录（2026-12-19）**，不是设计定稿，也不替代
> [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md)。
> 本文先记录“读懂了什么、准备用哪些探针观察什么”；运行结果与结论在 T2.7/T2.8 的
> 代码解析文档中汇总。

## 0. 基线与环境

| 项目 | 记录 |
| --- | --- |
| `mptp_rpc` 基线 HEAD | `9d6bb3a`（`docs(dev-notes): 归档步骤1交接并新增步骤2参考框架提示词`） |
| 开工前工作区 | `git status --short` 为空 |
| 目标目录 | `mptp_rpc/external/aspnetcore-chat/`（开工时 `external/` 尚不存在） |
| .NET SDK | `10.0.404`（另有 `10.0.401`） |
| ASP.NET Core Runtime | `10.0.15`（另有 `10.0.12`） |
| 操作系统 / RID | Debian 13 / `linux-x64` |
| `gh` | 已登录 `ljsnogard`；本轮研究**不创建 issue** |
| 本轮边界 | 不进入步骤 3；不修改 `mptp_rpc` 的 Rust 框架实现；不修改 `rpc_svc_macro` |

## 1. 已读材料

按步骤 2 交接提示词顺序阅读：

- [`README.md`](README.md)（issue 索引、研究文档定位与命名规范）；
- [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)（总纲 v0.6）；
- [`2026-12-19-1654-rpc-framework-study-review.md`](2026-12-19-1654-rpc-framework-study-review.md) 与
  [`2026-12-19-1654-rpc-framework-vision-and-value.md`](2026-12-19-1654-rpc-framework-vision-and-value.md)；
- [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md)（步骤 2 子计划）；
- [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)（`R-*`）与
  [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)（`C-*`）；
- [`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)（T1.5）；
- [`2026-12-19-1006-rpc-framework-requirements.md`](2026-12-19-1006-rpc-framework-requirements.md)（T1.1/T1.2 场景，重点 §3）、
  [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)、[`../README.md`](../README.md)；
- 当前源码要点：`crates/mptp_serving/src/{lib,endpoint_,handler_,middleware_,metadata_,context_,serve_handler_,router_,auth}.rs`、
  `crates/rpc_core_v1/src/client/{proxy_,typed_}.rs` 与 `stream/`、`crates/mptp_msging/src/request_.rs`、
  `crates/mptp_client/src/pluggable_.rs` 与 `plugins/`、`crates/mptp_smux/src/{serving,client}/`、
  `crates/mptp_wire/src/{headers_,auth,cookies/}`（核对了公开符号与关键顺序，未逐行通读全部实现）。

## 2. 一句话理解

**步骤 2 不是写一个独立的 IM 应用，而是搭建一个可运行、可观察的 ASP.NET Core 参考框架/探针：**
IM/聊天室功能只是载体，用来回答“一个 IM 应用若用 `mptp_rpc` 实现，底层框架必须提供哪些组件、
调用顺序、生命周期、身份传递、授权切面、流与背压、错误边界和客户端策略”，并区分 ASP.NET Core
中什么是内建、什么是中间件/过滤器、什么是应用自己拼装。

## 3. 基础与约束摘要

### 3.1 三类角色与 crate 栈

- **协议端 crate**：只写两端契约（DTO、service trait、marker、非 Call 路径常量、类型头元信息、
  错误映射），不写传输/UI/服务端状态，不直接依赖 `mptp_serving` / `mptp_smux`。
- **服务端 crate**：实现业务方法，经宏/手写端点装配到 `mptp_serving` 的 `RadixRouter`。
- **客户端 crate**：装配插件客户端并发起请求；目标运行载体是 `PluggableMptpClient`（#12 迁移中）。

根 `README.md` 的 crate 栈 `L0–L4`：`L0` 外部 transport/`smux_v1`、`L1` `mptp_smux`、
`L2` `abs_mptp` + `mptp_wire`、`L3` `mptp_msging` + `mptp_client` + `mptp_serving`、
`L4` `rpc_core_v1` + `abs_rpc_serv` + `rpc_svc_macro`。

研究文档统一改用七个**语义层**：协议与线格式 / 传输绑定与会话驱动 / 通用客户端与插件 /
请求管线与服务端框架 / RPC 类型层与流 / 宏与协议端代码生成 / 应用层。下游以 `R-*`、`C-*`
为主编号。

### 3.2 七种访问方法与最小场景

`Head` / `View` / `Post` / `Drop` / `Push` / `Pull` / `Call` 七种方法均有落点：`View`/`Post`/
`Drop` 属于异步交流（响应式请求-回复），`Pull`/`Push` 属于同步交流（实时后缀流），`Call` 最小
场景是当前用户资料查询（Q-05），默认 `Head` 承担调用者感知的方法自省（Q-06/Q-07）。参考应用的
客户端固定为浏览器最小页面；服务端是 ASP.NET Core/Kestrel + MVC Controller 特性路由。

### 3.3 锁定的技术路线（必须遵守，不得静默替换）

浏览器最小页面；ASP.NET Core/Kestrel + MVC Controller 特性路由；SignalR 与 SSE **都实现**、
SSE 路线的 `Push` 用**最小 WebSocket**；**只用 Cookie 认证** + 自定义内存用户/会话存储（不引入
Identity）；`[Authorize]`/`[AllowAnonymous]`/策略/角色/声明/自定义特性或过滤器；内存存储（不引入
数据库）；不额外创建 C# 控制台客户端；按 T2.8 最小清单阅读 ASP.NET Core 源码并抽象原理。
`mptp_absmq` / Iggy / Kafka / 多实例协调不进入本阶段路线。

### 3.4 T1.5 Q-01–Q-08 步骤 2 工作默认（非最终设计）

- **Q-01**：房间参与者按已认证用户去重；活跃 `Pull`/`Push` 均计数；创建请求不自动保活；关闭时
  删除房间与内存历史。
- **Q-02**：历史分页参数经**请求头**承载；同一 resource 仍用 `View`，不新增请求体；头名/schema
  在步骤 2 确定并记录。
- **Q-03**：`Drop /auth/session`（本人登出）与 `Drop /auth/sessions/{id}`（按标识删除目标会话）
  分离；按“调用者 + 操作 + 资源”做资源授权。
- **Q-04**：SSE 承担服务端到客户端订阅；SSE 路线的 `Push` 对照用最小 WebSocket。
- **Q-05**：`Call` 最小场景是当前用户资料查询；不要求 `Call` 双向流。
- **Q-06**：默认 `Head` 用专用结构化响应头表达调用者可用方法集合，不返回体。
- **Q-07**：`Head` 自省先只做端点方法集合 + 调用者身份/角色 + 端点级策略的静态过滤；资源级
  自省后续再定。
- **Q-08**：保留删除表情包/403；重复订阅各自独立；慢消费者有界缓冲满则断开该订阅者；无效
  `Push` 项终止该流、不新增最终回执协议；房间私有/成员权限不在最小场景。

### 3.5 要在步骤 2 观察、步骤 3 判定的问题

O-01–O-09 在 T1.5 已有记录，重点是 **O-10**（请求级身份如何从 `HttpContext.User`/作用域/动作
调用到达业务动作，对照 `Call` trait 拿不到 `MptpContext` 与每连接 service 的张力）、**O-11**
（默认 `Head` 如何枚举路径下全部候选端点/元数据并在不执行业务动作的前提下复用授权策略）、
**O-12**（请求头分页如何绑定为强类型 handler 参数）、**O-13**（插件客户端与 typed
`Call`/`Pull`/`Push` 的运行期接缝；步骤 2 主要记录浏览器端与服务端策略边界）。

### 3.6 从源码核对的现状线索（步骤 2 只是对照，不改 Rust）

- `mptp_serving`：`Endpoint` 的 handler 是带分配器的
  `Arc<dyn TrEndpointHandlerBumpExt<..., B>, B>`；`TrEndpointHandler` 返回普通 Future，
  `TrEndpointHandlerBumpExt` 自动装箱；`Pipeline` 是洋葱式 `next` 回调，短路可返回
  `Some(status)` 或自行写回复；`MptpContext` 持有 `pending_headers`（收尾时 `Set-Cookie` 追加、
  其余补缺）、请求级状态 `R` 与取消句柄；`RadixRouter::match_route` 以“按方法找单端点”为主，
  405 的 `Allow` 来自同路径方法并集；`AuthMiddleware` 成功分支当前只 `next(ctx)`，未写入
  `AuthIdentity` 到请求状态（步骤 3 复核）。
- `rpc_core_v1`：`ClientProxy` 当前持有 `&MptpClient<C>`；`open_pull_async`/`open_push_async`
  也接收 `&MptpClient<C>`；`PluggableMptpClient` 实现了 `TrMptpClient` 与方法糖但未接
  `TrRpcClientExt`（O-13 / #12 线索）。
- `mptp_msging`：七种方法糖与 `RequestBuilder` 不依赖具体传输；`mptp_client` 用插件管理器组合
  Cookie/凭据/尝试策略；`mptp_wire` 提供结构化 Cookie/AuthChallenge/头表。
- 这些只作为步骤 2 对照背景，**不把当前实现状态当最终设计**。

## 4. 探针清单（计划交付的观察点）

> 每条探针都要在 T2.7/T2.8 文档中留下“代码位置 + 实际运行观察 + 关联 `R-*`/`C-*`/O 编号”。
> 下表是开工时的计划，不是结果。

| 探针 | 观察内容 | 关联 |
| --- | --- | --- |
| `P-00` | 环境版本、项目结构、运行/测试命令、`bin/`/`obj/` 忽略 | T2.1 |
| `P-01` | 注册→失败登录→成功登录→登出；`Set-Cookie`、400/401、浏览器 Cookie 挑战是否重定向 | `R-API-01`、`R-AUTH-01` |
| `P-02` | 匿名列举/下载表情包、登录上传、未登录上传/拉流 401、不产生副作用 | `R-API-02`、`R-AUTH-01/02`、`R-API-03` |
| `P-03` | 所有者删除成功、非所有者 403、未登录 401；管理员按 Q-08 暂同普通用户 | `R-API-02`、`R-AUTH-02`、Q-08 |
| `P-04` | `Drop /auth/session` 与 `Drop /auth/sessions/{id}`；注销/撤销后现有流与新请求的行为 | `R-API-01`、`R-AUTH-02/03`、`R-STREAM-02`、Q-03 |
| `P-05` | 房间创建、最后参与者离开/断线关闭、历史删除、重连/新订阅竞态 | `R-API-06`、Q-01 |
| `P-06` | 历史 `View` 用请求头分页；缺失/非法/越界头的状态；与 `Pull` 同 resource | `R-BIND-02`、`R-API-03/07`、Q-02、O-12 |
| `P-07` | 当前用户资料 `Call` 等价动作：身份注入、DTO 往返、错误与未认证 | `R-API-04`、`R-CTX-01`、Q-05、O-10 |
| `P-08` | 默认 `Head` 用专用结构化头、无体、匿名/登录/管理员的方法集差异；能否枚举候选端点并复用授权而不执行业务动作 | `R-API-05`、`R-AUTH-02`、Q-06/Q-07、O-07/O-11 |
| `P-09` | 400/401/403/404/405；405 的 `Allow` 并集；`Head`/`Drop` 无体；错误无副作用 | `R-API-07`、`R-ROUTE-01` |
| `P-10` | SignalR 订阅/发送、一对多 fan-out、多房间并发、发送者回显、历史与实时分离 | `R-API-03`、`R-CLIENT-02` |
| `P-11` | SSE 订阅（EventSource）+ 最小 WebSocket `Push` 对照 | `R-API-03`、Q-04 |
| `P-12` | 慢消费者有界缓冲满时断开该订阅者，不阻塞发布者/其他订阅者；记录缓冲/背压层级 | `R-STREAM-01`、Q-08、O-05 |
| `P-13` | 主动取消、连接断开、注销/撤销三条路径的流清理 | `R-STREAM-02`、`R-AUTH-03`、Q-08 |
| `P-14` | 无效 `Push` 项终止该流、不写入不广播；正常半关闭的完成/错误语义 | `R-STREAM-03`、Q-08、O-05/O-06 |
| `P-15` | 同一用户重复订阅各自独立；参与者仍按用户去重 | `R-API-03/06`、Q-08、O-04 |
| `P-16` | 中间件/授权策略/自定义过滤器/端点元数据顺序、短路与后置收尾 | `R-PIPE-01`、O-02 |
| `P-17` | DI 生命周期：请求作用域/单例/连接级状态、`HttpContext.User` 到动作的传递 | `R-CTX-01`、O-10 |
| `P-18` | 上传元数据+内容、内容类型、大小/类型限制、超限 400、重复/非法输入无副作用 | `R-BIND-03`、`R-API-02` |
| `P-19` | 认证/中间件短路写入的 `Set-Cookie`/挑战头在最终响应保留；流开始后不能改状态 | `R-RESP-01/02`、`R-STREAM-03` |
| `P-20` | 按 T2.8 清单核对当前 .NET 版本源码中的类型名/路径/顺序/失败与取消路径 | T2.8 |
| `P-21` | 认证失败、流建立/结束、广播、丢弃、取消与清理事件可观察且不泄漏凭据 | `R-OBS-01` |
| `P-22` | 端点级策略（`[Authorize]`/角色/声明）与资源级授权（`IAuthorizationService`/handler）分工 | `R-AUTH-02`、O-01 |
| `P-23` | 浏览器最小页面覆盖注册/登录/401 重登/下载/上传/多房间/发送/取消/`Call`/`Head`，SignalR 与 SSE 两入口 | `R-CLIENT-01/02/03`、T2.6 |
| `P-24` | 同一物理连接/浏览器会话中切换或撤销会话后，请求级身份是否随请求变化（不是连接创建时固定） | `R-CTX-01`、O-10、`R-AUTH-03` |

## 5. 交付批次计划

按 T2.1–T2.8 小批次提交：环境/项目骨架 → 领域模型与存储 → Cookie 认证/授权 → 异步资源端点与
`Call`/`Head`/分页 → SignalR/SSE/WebSocket 与背压 → 浏览器页面与真实端口端到端测试 → 源码阅读、
组件协作与代码解析、`R-*`/`C-*` 覆盖表、O 观察与隐藏需求 → 更新子计划/总纲/README 状态。
