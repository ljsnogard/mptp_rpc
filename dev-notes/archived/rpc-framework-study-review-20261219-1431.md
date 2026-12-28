# RPC 框架可行性研究产出物独立评审报告

> 评审日期：2026-12-19（基线：`mptp_rpc` commit `0a363ee`）
>
> 评审对象：[`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md) 及其索引的全部计划与步骤 1 产出物（共 8 篇文档），以及同期修订的 [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)。
>
> 评审目标：评估这批由前序 Agent 产出的设计需求归纳与整理材料，**是否足以推动 `mptp_rpc` 的后续开发计划与推进**；识别需要改善的具体产出物及可执行的改进办法。

---

## 1. 总体结论

**判定：目前“有条件足以推进到步骤 2（ASP.NET Core 参考实现）”，但“尚不足以直接驱动 `mptp_rpc` 的工程开发计划或正式排期”。**

这批产出物在**过程纪律、研究框架搭建、用户评审吸收、模式归纳**上做得相当扎实，已经具备把“开放式研究问题”拆成可追踪步骤的骨架；但在进入真正能驱动开发的阶段之前，存在**五类结构性短板**：

1. **阶段未闭环**：整个三阶段计划只完成了步骤 1 的 T1.1–T1.4，**T1.5（开放问题与边界收敛）未完成**，步骤 2（ASP.NET Core 参考应用与源码抽象）和步骤 3（现状代码核对与缺口清单 `G-*`）均未开始。当前所有文档都停留在“需求与抽象建模”，距离“能否支撑框架”的最终答案还有两整个阶段。
2. **范围扩张过早（过早架构化 / Scope Creep）**：原本的核心问题是“**现有 `mptp_msging` + `mptp_serving` 是否足以支撑 `rpc_core_v1` + `rpc_svc_macro` 构建类 ASP.NET Core 的 RPC 框架**”，但产出物从模式报告（`1215`）到 T1.4（`1315`）明显滑向了设计一套带 `mptp_absmq`（对标 Apache Iggy / Kafka）、`ControlEventBus`、`LifecycleCoordinator`、`QuotaManager`、`ResourceDirectory` 的完整服务端分布式消息中间件 / 应用平台，稀释了真正的 RPC 框架主战场（注解/切面绑定、参数/响应编解码、中间件/上下文、流式端点、宏与核心分工）。
3. **术语与架构分层严重冲突（两套 L0–L4）**：[`../README.md`](../README.md) 已经用 `L0–L4` 定义了 `mptp_rpc` 自身的五层协议栈，而新文档另起炉灶定义了一套含义完全不同的 `L0–L4`（例如原 `L2` 是 `abs_mptp`/`mptp_wire`，新 `L2` 成了 `TopicLog`/`mptp_absmq`）。这会直接误导后续跨会话 Agent 和人类协作者。
4. **核心 RPC 框架议题被边缘化，而聊天室业务基础设施占了过大权重**：例如“C# 注解如何映射为 Rust 属性宏与元数据”、“`MptpContext` / `AuthMiddleware` 的身份传递缺口”、“`rpc_core_v1` 与 `mptp_msging`/`mptp_client`/`mptp_serving` 的真实接缝”、“7 种 AccessMethod 中 `Head`/`Call` 的覆盖完整性”等直接决定 RPC 框架成败的问题反而没有展开到可验收粒度。
5. **文档治理与可维护性已经出现漂移**：8 篇文档（约 3500+ 行）存在多处元数据不同步、需求编号分裂（`B-*` / `S-OP-*` / `S-Q-*` / `P1–P9` / `R-*` / `C-*` 六套编号并行）、自相矛盾的表述，以及把尚未验证的现状线索写成看似既定的代码示例。

一句话概括：**方向和工作方法是对的，但如果现在就照着这批文档往下推开发，极容易把一个“RPC 框架可行性评估与最小补齐”项目做成“从零造一个类 Kafka/Iggy 消息中间件 + 聊天室服务端平台”的失控工程。**

---

## 2. 评审对象清单与逐篇打分

| 产出物 | 定位 | 当前状态 | 质量评级 | 核心优点 | 主要问题 |
| --- | --- | --- | --- | --- | --- |
| [`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md) | 研究总纲 | 草案 v0.2 | **良（可复用）** | 问题定义清晰、判定标准合理、术语 §1.3 界定准确、跨会话纪律完整 | §3 表格与 §8 状态表未同步 T1.4 与模式报告；“不创建 issue”与总纲定位需和 `AGENTS.md` §11 的边界保持清晰 |
| [`rpc-framework-requirements-plan-20261219-0934.md`](rpc-framework-requirements-plan-20261219-0934.md) | 步骤 1 子计划 | 草案 v0.2 | **良（需更新）** | T1.1–T1.5 分解合理，验收门槛明确，执行记录完整 | §4“实际产出文档”仍只写 1 篇文件，实际已裂变为 4 篇；T1.3 字段表要求（9 列）在产出物里被大幅缩水 |
| [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md) | 步骤 2 子计划 | 草案 v0.2 | **良（缺收敛）** | 紧扣 ASP.NET Core 源码阅读、注解切面、SignalR+SSE 双对照 | 与步骤 1 产出的 `S-OBS-*`、`R-*` 尚未联动；未限定源码阅读的最小文件/类型边界，存在工作量发散风险 |
| [`rpc-framework-gap-plan-20261219-0936.md`](rpc-framework-gap-plan-20261219-0936.md) | 步骤 3 子计划 | 草案 v0.2 | **良（待对接）** | 分层口径（§3.2 的 7 层）贴合仓库真实 crate，明确区分框架缺口与应用层缺口 | 与 T1.4 的 `C-*` 和 `L0–L4` 体系未对齐；步骤 3 的 7 层与步骤 1 的 L0–L4 体系不一致 |
| [`rpc-framework-requirements-20261219-1006.md`](rpc-framework-requirements-20261219-1006.md) | T1.1/T1.2 产出 | 草案 v0.6 | **中上（最扎实）** | 从 `DESIGN_BLUEPRINT` 提取准确，聊天室场景具体且及时吸收多轮评审，区分了已决 `S-Q` 与未决 `S-Q` | 头部版本说明与 §9 执行记录漏了 v0.5/v0.6 的部分更新；`Head`/`Call` 在场景中几乎缺席；部分待确认问题（`S-Q-12..17`）仍悬空且直接影响步骤 2 |
| [`rpc-framework-pattern-model-20261219-1215.md`](rpc-framework-pattern-model-20261219-1215.md) | 独立模式建模报告 | 草案 v0.2 | **中（有洞见但越界）** | “为何不是 MPMC”“日志+游标同源”“端点授权与资源授权分层”分析非常到位 | 首次引入与 `README.md` 冲突的新 `L0–L4`；把聊天室后端服务架构（`TopicLog`/Kafka/控制事件总线）拔高为 RPC 框架候选基础设施 |
| [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md) | T1.3 `R-*` 正式清单 | 草案 v0.1 | **中下（重点改善）** | 汇总了 51 条 `R-*`，做了 `S-*`/`B-*`/`P*` 双向追踪 | **未满足子计划 T1.3 验收门槛**：缺少“交流模型”列与独立可验证“验收标准”列；大量条目把“需求”写成了“设计方案”；把应用基础设施写成了 P0 框架需求；未覆盖真正阻塞开发的关键 RPC 需求 |
| [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md) | T1.4 能力清单与选型 | 草案 v0.2 | **中下（最需重塑）** | §4 通信代价矩阵（T0–T3）务实，明确否定“把同步请求 MQ 化” | **严重偏离原始问题**：花费大量篇幅起草 `mptp_absmq`（借鉴 Iggy/Kafka）和假想 Rust API 示例；§2.4 的代码示例甚至写了与仓库当前 API 不符的签名；对 `mptp_msging` / `rpc_core_v1` / `rpc_svc_macro` 核心能力拆分过粗 |

---

## 3. 详细评审发现

### 3.1 做得好的地方（应保留）

1. **过程控制与可追溯性意识强**：
   - 总纲明确了研究问题、判定标准（§1.2）、“同步/异步交流”的协议语义界定（§1.3，避免与 `async/await` 混淆），且严格遵循 `dev-notes` 只做草稿、不私自改 Rust 公开 API 的纪律。
   - 每次用户评审后都有小步 commit 迭代（`b282856` → `0a363ee` 共 12 个小提交），并且同步更新了 [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 的关键澄清（切面关联、`PluggableMptpClient`、`mm_ptr::Shared`、controller 强类型路由参数）。
2. **几项架构判断具有真实工程价值**：
   - 在 [`rpc-framework-pattern-model-20261219-1215.md`](rpc-framework-pattern-model-20261219-1215.md#L246-L266) 中指出 **MPMC 是竞争消费而非广播**，单流边缘用 SPSC 有界 ring、房间广播用“日志 + 独立游标”或每订阅者独立队列，结论扎实。
   - 区分了**端点级声明式授权**与**资源级命令式授权**（`Caller + Operation + Resource`），这对解决 `Drop /auth/session` 与 `Drop /emoticons/{id}` 的权限差异切中要害。
   - 区分了**普通请求 deadline** 与**长连接流空闲/寿命策略**，避免把长流套进普通请求超时里。
   - 在 [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md#L503-L553) 中对通信代价做了 T0–T3 分级，明确指出“同步请求路径不应 MQ 化、安全撤销不应只靠最终一致性 MQ”。

### 3.2 关键缺陷（阻塞有效推进开发计划）

#### 问题 1：核心焦点偏移——从“评估 RPC 框架基础设施”滑向“设计服务端消息中间件平台”

对照原始提示词的核心问题：
> “现在 `mptp_msging` 和 `mptp_serving` 提供的基础设施，是否足以支撑起 `rpc_core_v1` 和 `rpc_svc_macro` 构建一个基于 Rust 的 RPC 框架（参考 ASP.NET Core 通过注解将协议请求与服务端 API 联系起来）。”

然而在步骤 1 的后期产出中，重心发生了明显偏移：

- 在 [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md) 的 51 条 `R-*` 中：
  - `R-LOG`（5 条）+ `R-CONTROL`（9 条）+ `R-STREAM`（5 条）= **19 条**聚焦在 `TopicLog`、Kafka 抽象边界、`ResourceDirectory`、`LifecycleCoordinator`、`ControlEventBus`、`QuotaManager` 等**应用级/平台级后台组件**，而且绝大多数标为 **P0**。
  - 而在 [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md) 中，单是 §3 `mptp_absmq`（借鉴 Apache Iggy）和 §4 通信代价/MQ 选型就占了全文约 45% 的篇幅。
- 反观真正决定“**`mptp_msging` + `mptp_serving` 能否撑起 `rpc_core_v1` + `rpc_svc_macro`**”的框架核心机制，在 `R-*` 和 `C-*` 中却严重失焦：
  - **注解 / 切面如何绑定到端点元数据，以及中间件如何把产物传给业务 handler**（例如 `mptp_serving` 当前的 [`AuthMiddleware`](../crates/mptp_serving/src/auth.rs#L439-L453) 验证通过后甚至把 `AuthIdentity` 直接丢弃了，没有写入 `MptpContext::request_state`！——这是最典型、最致命的“基础设施是否足以支撑 RPC 框架”问题，但需求清单里根本没有把“中间件→handler 的强类型请求状态传递契约”提炼成核心需求）。
  - **请求参数绑定体系**：除了路径参数 `{id}`，聊天室场景里明确出现了分页参数（`S-Q-13`）、管理员删除指定 session 的目标寻址（`S-Q-14`）、上传表情包的元数据 + 二进制体（`S-OP-07`）、响应头的自定义写入（如 `Content-Type`、`Set-Cookie`）。这些在 ASP.NET Core 中对应 `[FromRoute]` / `[FromQuery]` / `[FromHeader]` / `[FromBody]` / `IFormFile` / `IActionResult`，是“注解把协议请求映射到服务端 API”的核心，但在 `R-*` 和 `C-*` 中几乎没有系统展开。
  - **依赖注入 / 状态注入模型**：[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md#L54-L55) 要求“每连接一个 router、每连接一个 service 实例，trait 方法拿不到 `MptpContext`”，但聊天室场景需要“单请求上下文中的认证身份（`Caller`）+ 每连接状态（`ConnCtx`）+ 跨连接共享状态（`Hub`/目录）”。当 `Call` trait 方法拿不到 `MptpContext`，controller 方法也不应直接碰底层 `MptpContext` 时，业务方法到底怎么拿到 `Caller`、怎么写 `Set-Cookie`、怎么返回带自定义头的响应？这恰恰是决定 `mptp_serving` + `rpc_svc_macro` 架构是否成立的命门，但在现有产出物中被 `mptp_absmq` 的讨论淹没了。
  - **客户端侧严重失衡**：提示词专门点了 `mptp_msging`（客户端传输无关请求层），但步骤 1 越往后走越只剩服务端自组织；客户端的 `mptp_msging` + `mptp_client` + `rpc_core_v1` 如何承接 `View`/`Post`/`Drop`/`Head`/`Pull`/`Push`/`Call` 七种方法、如何统一类型化流客户端代理、如何在非浏览器（Rust RPC 客户端）场景下支持并发多流与取消，在 `R-*` 里只被压缩进 `R-CONTRACT-06` 一条。

**风险**：如果不纠正重心，步骤 3 很可能会得出“缺失 `mptp_absmq`、缺失 `ControlEventBus`、缺失 `LifecycleCoordinator`”的结论，进而开启一个庞大的消息中间件研发项目，却依然没有解决 `rpc_core_v1` 与 `rpc_svc_macro` 如何落地的问题。

---

#### 问题 2：两套冲突的 `L0–L4` 分层定义，会破坏跨会话与团队共识

仓库根目录 [`../README.md`](../README.md#L44-L53) 已经明确定义了 `mptp_rpc` 的 `L0–L4` 五层：

| 层次编号 | [`../README.md`](../README.md#L46-L52) 的现有定义 | 模式报告 / T1.3 / T1.4 的新定义 |
| --- | --- | --- |
| `L0` | 底层可靠多 stream 连接（`smux_v1` / 外部 transport） | 协议与传输（`abs_mptp` + `mptp_wire` + `mptp_smux`） |
| `L1` | 传输绑定与会话驱动（`mptp_smux`） | 请求接入、路由与策略（`mptp_serving` + 宏 + handler） |
| `L2` | 协议形状与线格式（`abs_mptp` + `mptp_wire`） | 数据面与消息中介（`StreamPipe`、`TopicLog`、`mptp_absmq`） |
| `L3` | 公共请求层、插件客户端与服务端框架（`mptp_msging`/`mptp_client`/`mptp_serving`） | 服务端自组织/控制面（`SessionRegistry`、`ResourceDirectory`、`LifecycleCoordinator`） |
| `L4` | RPC typed 调用与宏（`rpc_core_v1`/`abs_rpc_serv`/`rpc_svc_macro`） | 存储与外部适配（`TrMessageLogBackend`、Iggy/Kafka、内存存储） |

与此同时，[`rpc-framework-gap-plan-20261219-0936.md`](rpc-framework-gap-plan-20261219-0936.md#L54-L61) 又用了第三套 **7 层归档口径**（协议线格式 / 传输绑定 / 通用与插件客户端 / 服务端框架 / RPC 类型与流 / 宏 / 应用层）。

这三套分层互相打架，尤其是新旧两套 `L0–L4` 编号完全同名但语义错位（例如谈“L2 缺口”时，看 `README.md` 的人以为是 `mptp_wire`，看 T1.4 的人以为是 `TopicLog`）。这种命名冲突在跨会话协作中几乎必然导致误判。

---

#### 问题 3：T1.3 正式需求清单（`R-*`）未达到步骤 1 子计划自己设定的验收门槛

对照 [`rpc-framework-requirements-plan-20261219-0934.md`](rpc-framework-requirements-plan-20261219-0934.md#L84-L97)（T1.3 字段定义）和 §5（验收门槛），[`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md) 存在多处硬伤：

1. **必填字段缺失**：子计划明确规定每条 `R-*` 必须有 9 个字段，其中最关键的是：
   - **交流模型**（同步交流 / 异步交流 / 两者兼有）—— **在 T1.3 产出中被整列删掉了**；
   - **验收标准**（步骤 2 怎么算满足、步骤 3 怎么算“现状支持/部分支持/缺失”）—— **在 T1.3 产出中被混写进“需求与验收要点”一句话里，没有区分步骤 2 验收与步骤 3 判定口径**。
2. **需求与实现方案混为一谈**：大量 `R-*` 条目直接预设了特定内部设计结构，而非描述可验证的需求：
   - 如 `R-CONTROL-01` 直接要求 `SessionRegistry` / `ConnectionRegistry` / `StreamRegistry`；
   - 如 `R-CONTROL-06` 直接规定“数据路径通过 `Publisher → TopicLog → Subscriber/Cursor` 解耦；控制路径通过事件/通知”；
   - 如 `R-LOG-05` 甚至把“Kafka 类抽象的边界”写成一条需求，这本质上是架构选型原则而非系统需求。
   - **后果**：步骤 2 去对照 ASP.NET Core 时，很容易变成“在 ASP.NET Core 里强行找有没有 `TopicLog` 和 `ControlEventBus`”，而不是客观观察 ASP.NET Core 自己是怎么组织同类能力的。
3. **优先级失真（P0 泛滥）**：51 条 `R-*` 中有 **43 条标了 P0**（超过 84%），几乎等于没有优先级。像 `R-LOG-01`（含可插拔后端的通用 `TopicLog`）、`R-CONTROL-04`（类型化控制事件总线）、`R-CONTROL-06`（组件间通信契约）都和 `R-API-01`（登录/注册）、`R-CONTRACT-11`（路由匹配）一样标成 P0，这无法支持后续步骤 3 的“最小必要补充”排期。
4. **七种 AccessMethod 验收门槛未真正闭环**：子计划 §5 要求“`Call` / `View` / `Post` / `Drop` / `Head` / `Push` / `Pull` 七种访问方法都在需求或明确‘不适用’说明中出现”。检查 T1.3 清单：
   - `Head` 只在 `R-CONTRACT-08` 顺带提了“Head/Drop 无体”，以及 T1.2 `S-OP-06` 括号里提了句“可选”，在 `R-API-*` 中没有对应场景或明确的“不适用”说明；
   - `Call` 在聊天室场景中被标注“双向流能力属后期计划，登录登出改用 controller `Post`/`Drop`”，导致整个目标应用场景（`R-API-01..09`）**完全没有用到 `Call`**！然而 [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 里最核心的协议端 trait 宏（`#[rpc(service, api)]` + `#[rpc(impl_of)]`）**只表达 `Call`**。这意味着如果完全按 `R-API` 做步骤 2，目标应用根本不会验证 `Call` 这条最重要的 RPC 路径，这是一个非常隐蔽但严重的验收盲区。

---

#### 问题 4：T1.4 能力清单（`C-*`）存在“越权画饼”与“代码事实失真”

审阅 [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md) 发现以下具体问题：

1. **代码示例与当前真实代码不一致（事实失真）**：
   - §2.4（[第 183–190 行](rpc-framework-capabilities-20261219-1315.md#L183-L190)）声称展示“现有路由装配形状”，写的是：
     `AppRouter::new(root_handler, bump)` + `Endpoint::new("rooms/{room_id}/events", MethodSet::VIEW, Arc::new(RoomHistoryHandler))`
   - 核对真实代码 [`../crates/mptp_serving/src/endpoint_.rs`](../crates/mptp_serving/src/endpoint_.rs#L54-L66) 与 [`../crates/mptp_serving/src/router_.rs`](../crates/mptp_serving/src/router_.rs#L1-L100)：`Endpoint` 里的 `handler_` 是 `Arc<dyn TrEndpointHandler<C, S, R, B>, B>`（带 bump 分配器参数 `B`，且 `Endpoint::new` 从 `Arc::allocator(&handler)` 取得 bump），并非 `Arc::new(...)`（那是 `Global` 分配器）；另外 [`AuthMiddleware::new`](../crates/mptp_serving/src/auth.rs#L507-L509) 接收的是 `TrAuthVerifier`（而非 `session_registry`），且该文件也已不再用 `ctx.arena()`（已在近期迁移为 `bump`）。
   - 虽然文档在开头加了“省略细节/不代表可编译”的免责声明，但在“现状形状”中直接写出与最近刚刚完成迁移（`5b39b08` / `bf27286`）的分配器约束相冲突的代码，反而会误导后续阅读者对现状的判断。
2. **过度设计 `mptp_absmq`（脱离本轮评估边界）**：
   - 聊天室参考应用只需要“单进程内的房间消息广播 + 历史读取”（甚至总纲与 T1.2 都明确排除了持久化、集群、水平扩展）。
   - 在还没有完成步骤 2（看 ASP.NET Core 实际是怎么用 `Channel<T>` / SignalR / 内存存储解决的）和步骤 3（看 `mptp_rpc` 到底缺什么）之前，就花 100 多行参照 Apache Iggy 设计 `Stream → Topic → Partition → Segment`、`TrMqAdmin`、`TrMqCommitPolicy`、`TrMqConsumerGroup`，属于典型的**过早抽象**。
   - 更关键的是：工作区里已经有了 `buffex.rs`、`mpmc-chan` 等底层原语，如果真要评估“单机广播/流管道”，应该先明确最小需求（发布 + 订阅游标 + 范围读 + 背压 + 取消），而不是上来引入一整套分布式 MQ 概念家族。
3. **能力粒度失衡**：
   - 与 `mptp_serving` / `rpc_core_v1` / `rpc_svc_macro` 直接相关的关键能力被揉成了极粗的条目（例如 `C-MACRO-03` 一行概括了 controller、方法级 pattern、unary/Head/Drop、手写混挂、元数据挂载；`C-CLIENT-01` 一行概括了 marker 挂载、ClientProxy、typed unary、取消、错误映射、`PluggableMptpClient`），到了步骤 3 根本无法按这种粒度给出清晰的“已支持/部分支持/缺失”判定（几乎每条都会变成模糊的“部分支持”）。
   - 与之相反，尚未被确认是否属于框架职责的 L2/L3/L4（`C-LOG-*`、`C-MQ-*`、`C-CONTROL-*`）却被细拆了 15 条能力。

---

#### 问题 5：T1.5 缺失导致悬空问题过多，且文档索引/编号体系开始漂移

1. **未决问题悬空，直接阻塞步骤 2 的一致性**：
   - T1.2 留下的 `S-Q-06`、`S-Q-12`–`S-Q-17`（7 个关键语义问题）以及 `R-CONTRACT-02`（切面关联形式）、`R-CONTRACT-08`（路由参数绑定名称对应与失败状态码）、T1.4 §6（6 个架构问题）全部没有在 T1.5 收敛分类。
   - 其中至少有 4 个问题在进入步骤 2 **之前**必须给一个明确默认假设，否则步骤 2 写出的 ASP.NET Core 应用无法与步骤 1 对齐：
     - `S-Q-12`：房间“参与者”按连接、按订阅流还是按用户计数？关闭时历史删不删？
     - `S-Q-13`：历史分段查询参数（`from`/`limit`）在 MPTP `View` 里怎么传？（这直接关系到 MPTP 协议是否有 query/参数承载机制！）
     - `S-Q-14`：管理员删除他人 session 怎么寻址（同一路径带参数，还是独立路径 `/auth/sessions/{id}`）？
     - 步骤 2 待决项 #1：SSE 分支的 `Push` 对照究竟用 Fetch 流式体还是 WebSocket？（浏览器里标准的 Fetch 请求流式体依赖 HTTP/2 或特定环境限制，不提前核实会踩坑。）
2. **文档体系碎片化与同步漂移**：
   - 原本步骤 1 子计划 §4 规划的是**1 份**产出文档（`rpc-framework-requirements-20261219-1006.md`），实际执行中裂变成了 **4 份**独立长文档（`1006`、`1215`、`1248`、`1315`），加上总纲和 3 份子计划共 8 篇，总计超过 3500 行。
   - 同步已经开始出现遗漏：
     - [`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md#L135) 的 §3 总表只链接了 `1006` 和 `1248`，漏掉了 `1215` 和 `1315`；而 §8 状态表链接了 `1248` 和 `1315`，又漏掉了 `1006` 和 `1215`。
     - [`rpc-framework-requirements-plan-20261219-0934.md`](rpc-framework-requirements-plan-20261219-0934.md#L123-L138) 的 §4“实际产出文档”仍只写了 `1006` 一篇，下面列举的 7 个章节与实际文件分布已对不上。
     - [`rpc-framework-requirements-20261219-1006.md`](rpc-framework-requirements-20261219-1006.md#L628-L637) 的 §9 执行记录漏掉了 `a969bdf` 之后的 `0a363ee`（T1.4 v0.2），且文件头写基线 `d639f72`（落后于 T1.4 的 `a969bdf`/`0a363ee`）。
     - 跨 4 份文档同时存在 6 套编号（`B-*`、`S-OP-*`/`S-E2E-*`/`S-Q-*`/`S-OBS-*`、`P1–P9`、`R-*`、`C-*`、`T0–T3`），新接手的 Agent 或评审者需要极高的上下文成本才能理清它们的关系。
3. **关于 `mptp_rpc` 的 `AGENTS.md` 纪律提示**：
   - 研究总纲明确声明“本研究本身不创建 GitHub issue，只有形成直接相关的设计决定时才发布”，这符合研究草稿阶段的工作方式；但需要警惕：[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 在 `eb81903` 已经直接被修改（补充了 4 项目标规格修订），而这 4 项修订（尤其是宏切面关联、controller 强类型参数绑定）属于对未来公开 API/宏约定的方向变更，在正式进入开发计划前，应按 `dev-notes/README.md` 的 issue-first 纪律沉淀为 GitHub issue（或与 #12 关联确认），避免 `DESIGN_BLUEPRINT.md` 与 GitHub issue 脱节。

---

## 4. 回答核心问题：这些产出物能否推动 `mptp_rpc` 的开发计划？

分两个层面回答：

### 4.1 能否直接推动“Rust 开发实施与排期”？—— **不能**

原因很明确：
1. **现状核对（步骤 3）尚未进行**：目前没有任何一份产出物对 `mptp_msging`、`mptp_client`、`mptp_serving`、`rpc_core_v1`、`abs_mptp`、`mptp_wire`、`mptp_smux` 做了代码级能力矩阵核对（例如上述 `AuthMiddleware` 未将 `AuthIdentity` 注入 `MptpContext::request_state` 这类真实断层，目前文档中完全看不到）。
2. **ASP.NET Core 实证（步骤 2）尚未进行**：还没有可运行的参考应用与源码原理抽象，目前引用的 ASP.NET Core 资料只停留在官方文档摘抄层面。
3. **框架边界与后台业务平台边界尚未切清**：在未把“RPC 框架核心（路由/注解/切面/绑定/中间件/客户端代理/流式端点）”与“应用级后台基础设施（`TopicLog`/`mptp_absmq`/房间生命周期）”切开之前，排出来的开发计划一定会把资源砸在非核心基础设施上。

### 4.2 能否推动“下一阶段（步骤 2 与步骤 3）的研究执行”？—— **经定向修正后可以**

不需要推倒重来。现有 8 篇文档中，**总纲、三份子计划、T1.1/T1.2 场景（`1006`）的主体骨架质量较高**，可以保留；真正需要重点返工和收口的是 **`R-*` 清单（`1248`）、能力清单（`1315`），以及补齐缺失的 T1.5**。

---

## 5. 具体改善建议（按优先级排序）

### 优先级 1（必须先做，否则后续步骤会跑偏）：收束研究范围，把焦点拉回 RPC 框架本身

1. **明确切分“RPC 框架必选范围”与“应用支撑/远期扩展”**：
   - **主评估范围（直接回答原问题）**：
     - 协议与请求层：`abs_mptp`、`mptp_wire`、`mptp_smux`、`mptp_msging`、`mptp_client`；
     - 服务端框架：`mptp_serving`（路由、元数据、洋葱中间件、`MptpContext` 请求/连接状态、认证授权、错误收尾、取消）；
     - RPC 类型与宏层：`rpc_core_v1`、`abs_rpc_serv`、目标 `rpc_svc_macro`（`Call` trait + controller 注解 + 切面元数据关联 + 强类型参数/体/头绑定 + 类型化 Pull/Push 端点与客户端代理）。
   - **剥离或降级为“应用层模式 / 可选扩展”**：
     - 把 `mptp_absmq`（Iggy/Kafka 对标）、`ControlEventBus`、`LifecycleCoordinator`、`QuotaManager` 从 P0 框架需求中剥离出来，单独归档为**“可选服务端后台组件/远期演进参考”**。
     - 对于聊天室必须的“一对多广播 + 历史同源 + 会话撤销联动”，只需保留为**框架需要暴露的最小机制需求**（例如：服务端跨连接共享状态如何安全注入到 handler、长流如何响应外部取消信号并清理资源、有界流背压契约如何对接 `TrMayCancel`），而不应预设 `mptp_absmq` 或完整 MQ 规范。

2. **统一分层术语，彻底消除两套 `L0–L4` 冲突**：
   - 保留 [`../README.md`](../README.md#L46-L52) 既有的 `L0–L4` 给 `mptp_rpc` 协议与 crate 栈使用；
   - 将模式报告 / T1.3 / T1.4 中的 5 个服务端职责域改名为不会冲突的标签（例如直接用语义名：`协议传输`、`请求管线与宏`、`流与消息数据面`、`跨连接控制面`、`外部存储适配`，或对齐步骤 3 子计划 §3.2 的 7 层归档口径）。
   - 在总纲中放一张唯一的“分层与 crate 对照表”，后续步骤 2、步骤 3 统一引用这一张表。

### 优先级 2（进入步骤 2 前完成）：重整 T1.3（`R-*`）并补齐 T1.5

3. **按子计划标准重构 [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md)**：
   - **补齐缺失字段**：恢复“交流模型（同步/异步）”列与独立的“步骤 2 / 步骤 3 验收标准”列。
   - **去设计化（需求回归“做什么”而非“造什么 struct”）**：把 `R-CONTROL-*`、`R-LOG-*` 改写为可验证的行为需求（例如“会话撤销后，该会话已建立的全部 `Pull`/`Push` 流必须在可观察时间内被取消并释放资源”，而不是“必须实现 `SessionRegistry` + `ControlEventBus`”）。
   - **重新校准优先级（P0/P1/P2）**：
     - `P0` 只留阻塞最小聊天室 + 核心 RPC 形状的硬需求（建议收敛到 18–25 条左右）；
     - `P1` 放通用框架质量提升（限流、可观测性、高级参数绑定等）；
     - `P2` 放远期扩展（缓存/压缩、外部 MQ 适配、多实例协调）。
   - **补齐被遗漏的 RPC 核心需求**：
     - **中间件 → handler 的强类型上下文传递**（如认证后的 `Caller/Identity` 如何进入 `Call` service 与 controller handler，而不让业务方法直接操纵原始 `MptpContext`）；
     - **完整的请求绑定与响应构造能力**：路径参数、查询/分页参数（决定 `S-Q-13`）、请求头/Cookie、请求体（含大文件/二进制上传）、自定义响应头/`Set-Cookie`（例如登录端点如何通过声明式/结构化返回写 `Set-Cookie`）；
     - **补齐 `Call` 与 `Head` 的场景覆盖**：在目标应用中为 `Call` 和 `Head` 安排明确的最小验证动作（例如 `Head /emoticons/{id}` 查表情包元信息；或选一个典型动作如“房间管理/用户资料 RPC”走 `Call` trait，确保步骤 2 和步骤 3 不会漏掉 `DESIGN_BLUEPRINT` 中最重要的 `#[rpc(service)]` 形态）；
     - **补齐客户端 RPC 能力需求**：把 `mptp_msging` + `mptp_client` + `rpc_core_v1` 对 7 种方法、类型化流客户端、Cookie/401 挑战恢复、多流并发与取消的要求从 `R-CONTRACT-06` 单条中拆细出来。

4. **补齐缺失的 T1.5（开放问题与默认假设清单）**：
   - 新建或合并到需求总结的 T1.5 章节，将所有开放问题分成两类：
     - **步骤 2 前必须给默认假设的问题**（`S-Q-12` 参与者定义、`S-Q-13` 分页参数载体、`S-Q-14` 管理员删除 session 寻址、SSE 的 `Push` 补齐方式、是否纳入 `Call`/`Head` 场景）；
     - **留待步骤 2 观察或步骤 3 判定的问题**（切面注解最终形式、流中途错误表达、`S-Q-15` 重复订阅策略、`S-Q-16` 慢消费者策略）。
   - 明确记录每个默认假设，避免步骤 2 执行者自行猜测。

### 优先级 3（进入步骤 3 前完成）：精简与校正 T1.4（`C-*`）并收拢文档结构

5. **重塑 [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md)**：
   - **压缩或外移 §3 `mptp_absmq` 规范草案**：将其降级为“附录 / 远期扩展备忘”，只保留聊天室/RPC 框架真正需要评估的最小广播与流背压能力（`StreamPipe` + 内存 `TopicLog` 语义），不把 Iggy/Kafka 概念带进步骤 3 的核心缺口矩阵。
   - **细化真正服务于步骤 3 的核心 RPC 能力项**：把 `C-MACRO-*`、`C-ROUTE-*`、`C-AUTH-*`、`C-CLIENT-*` 拆细到“可在步骤 3 一一对应到具体 crate 模块和符号”的颗粒度，例如拆出：
     - 路由匹配与 405/Allow；
     - 路径参数提取与宏强类型绑定；
     - 端点元数据声明与宏切面关联；
     - 认证中间件与请求级状态 `R` 的身份传递；
     - pending response headers / `Set-Cookie` 收尾；
     - 类型化 `Pull` / `Push` 服务端与客户端能力；
     - `mptp_msging` 通用方法糖与 `PluggableMptpClient` 在 `rpc_core_v1::ClientProxy` 的接缝。
   - **修正 §2.4 中与当前代码不符的 Rust 示例**：凡标注为“现状形状”的代码片段，必须核对对应 crate 的真实签名（例如 `Endpoint::new` 使用带分配器 `B` 的 `Arc`、`AuthMiddleware::new` 接收 `TrAuthVerifier`），否则统一明确标为伪代码，避免制造“虚假现状基线”。

6. **收敛文档导航与版本同步**：
   - 将 [`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md) 作为**唯一权威导航入口**，同步更新 §3 表格、§8 状态表与步骤 1 子计划 §4，消除互链遗漏。
   - 规定步骤 2、步骤 3 严格只引用 **`R-*`** 和 **`C-*`** 两组主编号，不再把 `B-*`、`S-OP-*`、`P1–P9` 混进下游矩阵，降低跨会话认知负担。
   - 明确 [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md) 中 T2.8（ASP.NET Core 源码阅读）的最小必读清单（例如 `EndpointRoutingMiddleware`、`EndpointMiddleware`、`AuthenticationMiddleware`、`AuthorizationMiddleware`、`IAuthorizationService`、MVC `ControllerActionInvoker`/Filter 管线、SignalR `HubDispatcher`/`DefaultHubLifetimeManager`），防止源码阅读无止境扩散。

---

## 6. 建议的后续推进路线

建议按以下最小闭环顺序整理后再进入下一步，而不是直接跳进开发或盲目写步骤 2：

1. **短平快收口步骤 1（1–2 次聚焦修订）**：
   - 统一分层命名，剥离 `mptp_absmq` 到远期附录；
   - 按子计划标准修订 `R-*`（补交流模型、验收标准、P0 收敛、补全中间件→handler 身份传递/参数绑定/`Call`+`Head`+客户端细分）；
   - 补齐 T1.5，把进入步骤 2 前的 4–5 个关键默认假设拍板；
   - 同步总纲与子计划链接，修正 T1.4 中的不准确“现状代码”。
2. **执行步骤 2（ASP.NET Core 参考应用与源码抽象）**：
   - 按收口后的 `R-*`（聚焦 RPC 框架核心 + 聊天室最小场景）落地可运行代码与最小浏览器验证入口；
   - 重点产出**注解/元数据/过滤器/认证授权/参数绑定/流生命周期**的源码级原理抽象，而非堆砌业务功能。
3. **执行步骤 3（基于真实代码的 `R-*`/`C-*` 缺口评估）**：
   - 逐项核对 `mptp_msging`、`mptp_client`、`mptp_serving`、`rpc_core_v1`、`abs_mptp`、`mptp_wire`、`mptp_smux` 源码（直接把诸如 `AuthMiddleware` 未传递 `AuthIdentity`、#12 迁移状态、`rpc_svc_macro` 缺失边界等真问题落到文件和行号证据）；
   - 给出对原问题“是否足以支撑 RPC 框架”的明确判定与**最小必要补齐工作包**，经团队确认后按 `AGENTS.md` §0 发布 GitHub issue 并转入正式开发计划。
