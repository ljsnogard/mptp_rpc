# 步骤 1 子计划：需求总结（DESIGN_BLUEPRINT + 聊天室应用）

> 状态：**草案 v0.5（2026-12-19，步骤 1 已收口；步骤 2 待执行）**。
> 上位文档：[RPC 框架可行性研究计划总纲](2026-12-19-0933-rpc-framework-study.md)。
> 下一步：[步骤 2 子计划：ASP.NET Core 参考应用](rpc-framework-aspnetcore-plan-20261219-0935.md)。
> 当前产出：[`2026-12-19-1006-rpc-framework-requirements.md`](2026-12-19-1006-rpc-framework-requirements.md)、
> [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)、
> [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)、
> [`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)
> （T1.1/T1.2 需求与场景、T1.3 R-*、T1.4 C-*、T1.5 已确认的步骤 2 工作默认）；
> 另见模式报告与可选附录
> [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)。
> 最新再评审见
> [`2026-12-19-1654-rpc-framework-study-review.md`](2026-12-19-1654-rpc-framework-study-review.md)
> （判定达到收口标准），配套愿景评估见
> [`2026-12-19-1654-rpc-framework-vision-and-value.md`](2026-12-19-1654-rpc-framework-vision-and-value.md)。
> 步骤 2 交接提示词见
> [`rpc-framework-next-session-20261219-1802.md`](rpc-framework-next-session-20261219-1802.md)。
>
> 本阶段只做需求梳理与文档产出，不写 Rust/C# 实现代码，也不定稿框架设计。
> “同步/异步交流”的术语以总纲 §1.3 为准（同步 = Push/Pull 实时流；异步 = View/Post
> 等响应式请求-回复），与 `async`/`await` 无关。推进不设时间盒，按用户评审迭代，可回退
> 上一阶段，并小批量提交。

## 1. 目标

从以下两处提炼出一份可复用、可追溯的需求总结，作为步骤 2 的实现清单和步骤 3 的对比
基准：

1. [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 描述的 RPC 框架使用者用法、宏形态、
   服务端装配与能力边界；
2. 总纲第 2 节的聊天室 + 表情包 + 注册登录应用场景。

最终需要回答：**一个基于 MPTP 的 RPC 框架，为了支撑这种应用，必须面对哪些需求？**

## 2. 输入

- [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)（重点：设计原则与职责边界、RPC API
  描述、客户端调用、服务端实现、非 Call 端点、Router 契约、能力边界）；
- [`../README.md`](../README.md) 与 [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)
  中的 crate 职责表、关键概念映射表；
- 相关既有讨论：
  - [`2026-12-16-0634-client-server-policy.md`](2026-12-16-0634-client-server-policy.md)
  - [`2026-12-15-1935-auth-challenge-flow.md`](2026-12-15-1935-auth-challenge-flow.md)
  - [`2026-11-12-1845-mptp-serving-framework.md`](2026-11-12-1845-mptp-serving-framework.md)
  - [`2026-11-15-1120-rpc-svc-macro-call.md`](2026-11-15-1120-rpc-svc-macro-call.md)
  - [`archived/rpc-session-cookie-proposal-20261116-0843.md`](archived/rpc-session-cookie-proposal-20261116-0843.md)
- 当前的 crate 实现状态，尤其是 `mptp_msging`、`mptp_serving` 与 `rpc_core_v1`；#12
  的迁移状态记录为背景，而不是本阶段的缺口结论。`rpc_svc_macro` 将在完整参考结论后
  重写，本阶段只从 `DESIGN_BLUEPRINT` 理解期望的宏使用者形状，不把其当前实现当作设计
  或评估基线；其是否在 workspace 中不影响本阶段。

## 3. 工作项

### T1.1 提炼框架使用者模型

从 `DESIGN_BLUEPRINT` 提取：

- 一个 RPC 通信过程需要的三方 crate（协议端、客户端、服务端）及各自的依赖边界；
- 协议端 crate 写什么、不写什么（DTO、service trait、marker、类型头、错误映射等）；
- `#[rpc(service = "...", api = ...)]` 的 trait 形状与生成的协议端内容；
- `#[rpc(impl_of(...))]` 的服务端展开与 `install_into` 装配方式；
- `#[rpc(interface = "...")]` controller 与 `#[rpc(view/post/drop/push/pull/... = ...)]`
  的端点形态；
- 手写 `TrEndpointHandler` 逃生口与元数据挂载；
- 路由、中间件、元数据、每连接 router/service 实例的契约；
- 类型化 Pull/Push、一次性守卫、类型头与能力边界；
- 宏的参数/实现限制、代码生成前置条件、分配器与 `no_std` 约束。

### T1.2 细化聊天室应用场景

把总纲第 2 节展开为可测试的场景，至少覆盖：

- 角色：浏览器客户端、匿名访客、已注册未登录用户、已登录用户（可选管理员）。需求描述
  以服务端如何接住、分解、组织与应对为主，不把浏览器端技术选型写成框架需求；
- 资源：用户凭据、会话、聊天室、聊天室消息、表情包/表情包集合；
- 异步交流（响应式请求-回复）：注册、登录、登出、列举聊天室、列举表情包、下载表情包、
  上传表情包、（可选）创建/删除聊天室、删除表情包；
- 同步交流（`Pull`/`Push` 实时流）：订阅/退订聊天室消息流（服务端到客户端）、发送消息
  （客户端到服务端）；
- 认证与权限：未登录不能拉取房间数据流；匿名可下载但不能上传表情包；401 挑战与 403
  权限不足；登录/登出绕开认证重试；
- 流生命周期：同一用户同时订阅多个房间；房间内一对多 fan-out；晚加入者是否收到历史
  消息；发送者是否收到自己的消息；客户端取消订阅；连接断开；慢消费者；
- 数据语义：消息顺序、字段、时间（是否由服务端盖章）、大小限制、表情包元数据与下载
  内容；
- 异常路径：未认证、无权限、资源不存在、格式错误、流中途取消、重复登录/登出、
  重连（是否要求恢复由需求阶段决定，至少记录是否需要）；
- 非功能需求：并发、延迟、吞吐目标只需记录“是否在评估范围内”，不先写死数值。

### T1.3 建立需求清单（`R-*`）

每条需求至少包含：

| 字段 | 说明 |
| --- | --- |
| ID | `R-<类别>-<序号>`（例如 `R-AUTH-01`） |
| 需求陈述 | 必须能写成可验证的句子 |
| 类别 | 业务功能 / 实时流 / 认证授权 / 错误与状态 / 客户端行为 / 服务端装配 / 运维观测 / 约束 |
| 来源 | `DESIGN_BLUEPRINT` 章节或目标应用场景 |
| 拟对应 MPTP 语义 | 访问方法（`Call`/`View`/`Post`/`Drop`/`Head`/`Push`/`Pull`）、请求体/回复体、suffix 流方向；不确定时标“待确认” |
| 交流模型 | 同步交流（`Push`/`Pull` 实时流）、异步交流（`View`/`Post` 等响应式），或两者兼有；不使用 `async`/`await` 的含义 |
| ASP.NET Core 对照点 | 期望在步骤 2 观察的机制（组件/特性/流程），不提前断言实现 |
| 验收标准 | 步骤 2 中怎样算满足、步骤 3 中怎样算“现状支持/部分支持/缺失” |
| 优先级 | 必须 / 应当 / 可选 |

建议按以下类别分组：`FUNC`（业务资源）、`STREAM`（实时流与广播）、`AUTH`（认证/授权/
挑战）、`ERROR`（状态码与错误）、`CLIENT`（代理/重试/取消/凭据）、`SERVING`（路由/
元数据/中间件/装配）、`OPS`（观测/限制/生命周期）、`MACRO`（宏与协议端契约）、
`CONSTRAINT`（`no_std`/分配器/类型 ID 等）。

### T1.4 推导框架能力清单

由需求和 `DESIGN_BLUEPRINT` 反推框架应提供的能力，按层归类，供步骤 3 逐项对照：

- 协议/线格式层：访问方法、状态码、头、Cookie/AuthChallenge、体、suffix 流、类型头；
- 服务端框架：路由与路径参数、端点元数据、中间件管线与短路、认证/授权、请求/回复
  头收尾、会话与流生命周期、错误兜底；
- 客户端框架：typed unary、controller 代理、流客户端、Cookie jar、挑战恢复、取消/预算、
  连接与并发流管理；
- 类型与流层：编解码、`Data_Type_Id`/`Accept` 校验、Pull/Push 对象边界、一次性守卫；
- 宏层：Call service、controller、Pull/Push/Head 形态、客户端代理生成、跨 crate 使用；
- 横切能力：一对多广播、连接注册/定向消息、背压/有界缓冲、可观测性、测试支持。

### T1.5 记录待决问题

将无法从现有资料确定的问题单独列出（例如“同一用户多房间订阅时是否共享一条连接上的
多个 suffix 流”“晚加入者是否需要历史补发”“流是否允许跨连接恢复”“登录端点使用 Call
还是 controller”“上传是否要求 multipart 或单 body 对象”等），并标明需要在步骤 2 之前
还是步骤 2 中验证。

## 4. 产出

实际产出文档：

1. [`2026-12-19-1006-rpc-framework-requirements.md`](2026-12-19-1006-rpc-framework-requirements.md)：
   使用背景与范围、使用者模型摘要、T1.2 聊天室/表情包/认证场景、MPTP 语义映射、
   `Call`/`Head` 最小场景、E2E 剧本与 `B-*` 来源线索；
2. [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)：
   T1.3 正式 `R-*`（完整字段、七种方法矩阵、来源与 `B-BOUND-*` 处理）；
3. [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)：
   T1.4 `C-*` 能力清单与模块/符号候选，含默认 `Head`/自省能力；
4. [`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md)：
   T1.5 开放问题、步骤 2 工作默认与用户确认记录；
5. 参考与附录：
   [`2026-12-19-1215-rpc-framework-pattern-model.md`](2026-12-19-1215-rpc-framework-pattern-model.md)
   （重复模式/组件组合，仅来源参考）与
   [`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md)
   （`mptp_absmq` 可选规范，不进入核心矩阵）。

## 5. 验收门槛

- 每条需求都能追溯到 `DESIGN_BLUEPRINT` 章节或目标应用场景；
- `Call` / `View` / `Post` / `Drop` / `Head` / `Push` / `Pull` 七种访问方法都在需求或
  明确“不适用”说明中出现；
- 同时覆盖同步交流（`Pull`/`Push` 实时流）与异步交流（`View`/`Post` 等响应式），且
  多房间订阅、一对多 fan-out、发送消息的推流方式都有需求落点；
- 认证挑战、匿名/登录权限差异、Cookie/凭据语义有对应需求；
- 每条需求都有 MPTP 语义和 ASP.NET Core 对照点，且没有把尚待验证的假设写成结论；
- `R-*` 字段完整（交流模型、步骤 2/3 验收口径、优先级），P0 收敛到核心 RPC 形状与
  最小聊天室场景；中间件到 handler 的身份/状态传递、请求绑定、响应构造、`Call`/`Head`
  与客户端需求均有落点；
- `mptp_absmq` 只作为可选附录，不进入核心需求/P0；七种方法覆盖矩阵已核对；
- T1.5 的步骤 2 工作默认已获用户确认（Q-01–Q-08），并明确仍非最终设计；
- 文档明确标识为草案；本研究本身不新建 GitHub issue，只有形成与 `mptp_rpc` 直接相关
  的设计决定时才发布到 issue。

## 6. 下一步衔接

- 步骤 1 已收口；步骤 2 已生成交接提示词，下一会话按
  [`rpc-framework-next-session-20261219-1802.md`](rpc-framework-next-session-20261219-1802.md)
  执行。
- 步骤 2 按 `R-*`、`C-*` 与 T1.5 已确认工作默认实现参考应用，并在代码/测试中以
  `R-*` 标注覆盖关系；
- 步骤 3 逐条评估 `R-*`/`C-*` 在 MPTP 现状中的支持程度；无法在步骤 2 实现或验证的
  需求需在需求文档中说明原因。

## 7. 执行记录

| 日期 | 基线 commit | 本次范围 | 产出 | 状态 |
| --- | --- | --- | --- | --- |
| 2026-12-19 | 待执行时填写 | 建立子计划 | 本文件 | 草案 |
| 2026-12-19 | b282856 之后 | 吸收术语与范围澄清（v0.2） | 本文件 | 草案 |
| 2026-12-19 | `258bec1` | T1.1：从 `DESIGN_BLUEPRINT` 提炼需求线索 | `2026-12-19-1006-rpc-framework-requirements.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `eb81903` | T1.2：聊天室应用场景细化（`S-*`/`S-Q-*`） | `2026-12-19-1006-rpc-framework-requirements.md` | 草案 v0.3，待评审 |
| 2026-12-19 | `396b7a3` | 按评审修订 T1.2（session/Pull/Push 分流、房间生命周期、历史 View、ring 背压等） | `2026-12-19-1006-rpc-framework-requirements.md` | 草案 v0.4，待评审 |
| 2026-12-19 | `2497cff` | 需求重复模式与组件组合建模（独立报告，未进入 T1.3） | `2026-12-19-1215-rpc-framework-pattern-model.md` | 草案 v0.1，参考用 |
| 2026-12-19 | `8aabc03` | 按评审意见将组件模型按层重组，区分通用基础设施与 demo，并补充消息日志/Kafka 类抽象分析 | `2026-12-19-1215-rpc-framework-pattern-model.md` | 草案 v0.2，参考用 |
| 2026-12-19 | `649c3e7` | T1.3：合并 `B-*`、`S-*` 与模式报告的隐含服务端自组织需求 | `2026-12-19-1248-rpc-framework-requirements-r.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `d639f72` | T1.3：完成正式 `R-*` 清单 | `2026-12-19-1248-rpc-framework-requirements-r.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `a969bdf` | T1.4：能力清单（`C-*`）、`mptp_absmq` 候选规范与通信代价选型 | `2026-12-19-1315-rpc-framework-capabilities.md` | 草案 v0.1，待评审 |
| 2026-12-19 | `0a363ee` | 补充 T1.4：分层含义/实现阶段、层间协作与 Rust 代码示例 | `2026-12-19-1315-rpc-framework-capabilities.md` | 草案 v0.2，待评审 |
| 2026-12-19 | `6846ad6` | 记录独立评审与下一会话交接提示词 | 评审/交接文档 | 参考 |
| 2026-12-19 | `c23e8b2` | 任务 A：核心范围/语义分层与 `mptp_absmq` 可选附录 | 总纲、附录 | 已完成 |
| 2026-12-19 | `105586f` | 任务 B：重构 T1.3（字段、去设计化、P0 收敛、Call/Head、上下文/绑定/响应、客户端） | `2026-12-19-1248-rpc-framework-requirements-r.md` | 草案 v0.2 |
| 2026-12-19 | `96f85dc` | 任务 C：重塑 T1.4（核心能力细化、示例纠正、Head 自省） | `2026-12-19-1315-rpc-framework-capabilities.md` | 草案 v0.3 |
| 2026-12-19 | `570fbcd` | 任务 D：补齐 T1.5 待确认草案 | `2026-12-19-1516-rpc-framework-open-questions.md` | 草案 v0.1，待确认 |
| 2026-12-19 | `fe0341c` | 用户确认 T1.5 Q-01–Q-08 并同步 R/C 工作假设 | 三份主文档 | 工作假设已确认 |
| 2026-12-19 | `08a50e8` | 任务 E：同步 T1.1/T1.2 的 Call/Head 场景与确认结果 | `2026-12-19-1006-rpc-framework-requirements.md` | 草案 v0.7 |
| 2026-12-19 | `08a50e8` | 任务 E：同步总纲、子计划与 README 的链接/状态/基线 | 本文件及导航文档 | 步骤 1 主文档完成，待用户收口 |
| 2026-12-19 | `2f55630` | 引入再评审与设计愿景/价值评估 | 评审/愿景文档 | 再评审判定达到收口标准 |
| 2026-12-19 | `2f55630` | 按再评审修复轻量同步；T1.5 增补 O-10–O-13 与实施条件 | T1.5、总纲、步骤 2 子计划、蓝图等 | 本次收口修订 |
| 2026-12-19 | `5cd6cac` | 按用户指示完成步骤 1 收口并生成步骤 2 交接提示词 | 交接提示词、README、总纲与子计划 | 步骤 2 待执行 |
