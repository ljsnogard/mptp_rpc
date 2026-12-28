# 下一会话交接提示词：步骤 1 收口与评审修正

> **执行状态（2026-12-19）**：本提示词中的任务 A–E 已在当前会话执行：总纲/分层/导航、
> T1.3、T1.4、T1.5 及同步更新均已完成，T1.5 的步骤 2 工作默认已获用户逐项确认。
> 下方正文保留为本次交接的历史记录；其中“当前状态”“未完成”等表述不再是最新状态，
> 最新结论以总纲、T1.5 与 [`README.md`](README.md) 为准。当前未进入步骤 2，等待用户
> 最终确认步骤 1 收口。

> 本文件是下一会话的交接提示词/执行建议，**不是设计定稿**。
> 基线：`mptp_rpc` commit `0a363ee`（评审报告与本次交接文件另见工作区）。
> 工作方式：只修改调查研究文档；不写 Rust/C# 实现，不创建 GitHub issue，不进入步骤 2/3 的
> 代码工作，直到用户确认步骤 1 收口完成。每个小批次单独提交；开始前检查 `git status`。

## 1. 必读材料（按顺序）

1. [`archived/rpc-framework-study-review-20261219-1431.md`](archived/rpc-framework-study-review-20261219-1431.md)：
   用户提供的独立评审报告（本次修正的直接输入）；
2. [`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md)：研究总纲；
3. [`rpc-framework-requirements-20261219-1006.md`](rpc-framework-requirements-20261219-1006.md)：
   T1.1/T1.2 需求与场景；
4. [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md)：
   T1.3 `R-*` 清单（需重构）；
5. [`rpc-framework-pattern-model-20261219-1215.md`](rpc-framework-pattern-model-20261219-1215.md)：
   重复模式/组件模型报告；
6. [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md)：
   T1.4 能力清单与通信选型（需重塑）；
7. 三份子计划：
   [`rpc-framework-requirements-plan-20261219-0934.md`](rpc-framework-requirements-plan-20261219-0934.md)、
   [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md)、
   [`rpc-framework-gap-plan-20261219-0936.md`](rpc-framework-gap-plan-20261219-0936.md)；
8. [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)：RPC 框架目标规格；
9. 代码事实线索（只读核对，不在本阶段改代码）：
   `crates/mptp_serving/src/auth.rs`（尤其 `AuthMiddleware` 当前未把 `AuthIdentity` 写入
   请求状态）、`crates/mptp_serving/src/endpoint_.rs`、`crates/mptp_serving/src/router_.rs`、
   `crates/mptp_serving/src/context_.rs`、`crates/mptp_serving/src/middleware_.rs`。

> 评审报告指出的事实多数成立，但少数细节需核对（如 P0 实际数量、`ctx.arena()` 的出处、
> “controller 不应碰 `MptpContext`”是推导约束而非 BLUEPRINT 明文）。以代码和文档实际内容为准。

## 2. 用户已确认的决定（下一会话必须遵守）

1. **`mptp_absmq` 可以作为附录/可选规范**：
   - 它表达服务器组件之间协作的抽象 MQ 能力，是**可选**的跨框架协作规范候选，不是
     `mptp_rpc` 框架的核心内容，不进入当前核心缺口矩阵，也不作为 P0 框架需求。
   - 保留 Iggy/Kafka 借鉴和通信代价分析作为参考附录，不要把这块扩大成主线工程。

2. **增加 `Call` / `Head` 的最小验证场景，并定义 `Head` 默认实现**：
   - 目标聊天室应用要增加至少一个最小 `Call` 场景（登录/登出仍用简单请求；`Call` 的
     双向流能力仍属后期计划，但 `Call` 的 unary/`#[rpc(service)]` 路径要被验证）。
   - `Head` 请求应提供**默认实现**；默认回复要告知调用者：**按调用者所在角色/身份，
     该资源可以采用哪些访问方法**。
   - 这要求 `mptp_rpc` 服务端框架具备**自省能力**：根据调用者身份/角色、资源、端点元数据和
     策略，计算该资源对该调用者开放的方法集合。把这项自省能力、默认 Head 实现和回复标准
     写入需求/能力/待决问题；具体线上表示（复用 `Allow` 头、专用头/体、错误语义等）作为
     待确认设计点，不在下一会话中擅自定稿。

3. **暂不创建 GitHub issue**：
   - 本轮不新建 issue；`DESIGN_BLUEPRINT` 此前四项目标规格修订继续作为研究草稿/后续设计
     输入，不转成 issue。

## 3. 当前状态

- 已完成的步骤 1 阶段：T1.1、T1.2、T1.3、T1.4；
- **未完成**：T1.5（开放问题与默认假设）；
- 步骤 2（ASP.NET Core 参考应用）、步骤 3（现状核对/缺口）均未开始；
- 评审结论：目前不能直接驱动工程排期；应在用户确认下先收口步骤 1，再进入步骤 2。

## 4. 本轮要执行的工作（建议顺序）

### 任务 A：修正范围、分层与导航

1. 明确“RPC 框架核心必选范围”与“应用支撑/远期扩展”的边界；把 `mptp_absmq`、
   Iggy/Kafka、跨连接控制面中的可选平台能力降级到附录/远期，不再作为 P0 核心。
2. 解决两套 `L0–L4` 冲突：
   - **保留**根 `README.md` 的 `L0–L4`（协议/crate 栈）不变；
   - 把模式报告/T1.3/T1.4 中另起的五层改用不会冲突的语义名称（例如“协议传输 /
     请求管线与宏 / 流与消息数据面 / 跨连接控制面 / 外部存储适配”），或对齐步骤 3
     子计划的 7 层归档口径；
   - 在总纲放一张唯一的“分层与 crate 对照表”，所有步骤统一引用。
3. 以总纲为唯一权威导航：补齐总纲 §3/§8、步骤 1 子计划 §4 与各产出文档链接；修正
   执行记录/基线 commit（例如需求总结漏记 `0a363ee`、基线落后）。下游只以 `R-*` / `C-*`
   为主编号，`B-*`/`S-*`/`P*` 保留为来源追踪，不混入后续矩阵。

### 任务 B：重构 T1.3 `R-*`

1. 补齐子计划要求的字段：
   - 恢复**交流模型**（同步/异步/两者）列；
   - 将“需求与验收要点”拆出独立的**步骤 2 验收标准**与**步骤 3 支持度判定口径**。
2. **去设计化**：把 `R-CONTROL-*`、`R-LOG-*` 等从“必须实现某组件（如 SessionRegistry、
   ControlEventBus、Publisher→TopicLog…）”改写为可验证的行为需求；候选组件/架构放到
   T1.4 或附录，不作为需求本身。
3. 重新校准优先级：P0 收敛到核心 RPC 形状 + 最小聊天室场景的可验证硬需求（建议约
   18–25 条）；MQ/平台/远期基础设施移到 P1/P2/候选，不再 P0 泛滥。
4. 补齐评审指出的核心 RPC 缺口：
   - 中间件验证后的身份/强类型上下文如何传给 Call service / controller handler，而不让
     业务方法堆原始 `MptpContext` 操作；把 `AuthMiddleware` 当前未传递 `AuthIdentity`
     作为真实代码证据线索记录（后续步骤 3 核对）；
   - 完整请求绑定：路径、查询/分页参数、请求头/Cookie、请求体、二进制/大文件上传；
   - 响应构造：状态码、自定义响应头、`Set-Cookie`、流式响应收尾；
   - 依赖/状态注入：每连接状态、请求级状态、跨连接共享状态如何进入 handler；
   - `Call` 与 `Head` 的最小场景（含上述 Head 默认实现/自省能力）；
   - 客户端侧拆细：`mptp_msging` + `mptp_client` + `rpc_core_v1` 对七种方法、类型化流、
     并发流、取消、Cookie/401 挑战恢复/有限重试的承接；
   - 增加七种 `AccessMethod` 的覆盖矩阵（`Call`/`View`/`Post`/`Drop`/`Head`/`Push`/`Pull`
     各自验证场景或明确“不适用”说明）。
5. 更新 `B-BOUND-*` 处理结果，确保与被提升的需求一致。

### 任务 C：重塑 T1.4 能力清单

1. 把 `mptp_absmq`/Iggy/Kafka 规范降到附录/远期扩展备忘；核心只保留最小
   `StreamPipe`/内存 `TopicLog`/广播与背压语义，不把分布式 MQ 概念带入步骤 3 核心矩阵。
2. 细化真正决定 RPC 框架成败的核心能力项到“步骤 3 可对应到 crate 模块/符号”的粒度，
   例如：
   - 路由匹配与 405/Allow；
   - 路由参数提取与宏强类型绑定；
   - 端点元数据声明与切面/策略关联；
   - 认证中间件与请求级状态的身份传递；
   - pending response headers / `Set-Cookie` 收尾；
   - 类型化 Pull/Push 的服务端/客户端能力；
   - `mptp_msging` 通用方法糖与 `PluggableMptpClient` 接入 `rpc_core_v1::ClientProxy`；
   - Head 默认实现与“按调用者身份计算可用方法集”的自省能力。
3. 修正 §2 的 Rust 示例：
   - 标注“现状形状”的代码必须与真实 API 一致，否则统一改为明确的“伪代码/目标形状”；
   - 已确认的错误：`AuthMiddleware::new` 实际接收 `TrAuthVerifier`；`Endpoint` 的 handler
     是带分配器 `B` 的 `Arc<dyn TrEndpointHandlerBumpExt<...>, B>`（作者实现
     `TrEndpointHandler`，由 blanket impl 自动装箱），不是 `Arc::new(...)` 的
     Global 写法；
   - `DESIGN_BLUEPRINT.md` 的手写 handler 示例仍有旧 `ctx.arena()` 写法（若本轮要修，
     按当前 `bump`/`bump_clone` API 校正，并遵守文档修改纪律）。
4. 认可评审指出的“能力粒度失衡”：不要用一行能力覆盖多个不同模块/符号；L2/L3/L4 候选
   能力不要比核心 RPC 能力拆得更细。

### 任务 D：补齐缺失的 T1.5

在进入步骤 2 前创建/补齐 T1.5，整理所有开放问题，至少分成：

- **步骤 2 前必须给默认假设的问题**（建议逐项给出候选默认并请用户确认）：
  - `S-Q-12` 房间参与者按连接/订阅流/用户计数，关闭时历史是否删除；
  - `S-Q-13` 历史分页参数（`from`/`limit`）在 MPTP `View` 中如何承载；
  - `S-Q-14` 管理员删除他人 session 的寻址方式；
  - SSE 路线的 `Push` 对照用 Fetch 流式请求体还是最小 WebSocket；
  - `Call`/`Head` 的最小场景纳入方式（用户已确认要纳入）；
  - 其他阻塞步骤 2 的 `S-Q` 或 `R-*` 验收口径。
- **步骤 2 观察或步骤 3 判定的问题**：
  - 流中途错误表达、`S-Q-15` 重复订阅策略、`S-Q-16` 慢消费者策略、
    `R-CONTRACT-02` 切面关联形式、`R-CONTRACT-08` 路由参数绑定失败语义等。

T1.5 应明确记录默认假设的确认状态；未经用户确认不得写成定稿设计。

### 任务 E：收尾

- 更新总纲状态、子计划流转记录、README 入口、各文档的基线/链接。
- 等用户确认步骤 1 收口后，才进入步骤 2（ASP.NET Core 参考应用）；本提示词不包含
  步骤 2 或步骤 3 的代码修改指令。
- 不创建 GitHub issue（用户已确认暂不需要）。

## 5. 需要向用户确认/避免武断的事项

1. 步骤 2 前必须确认的默认假设（优先列出 S-Q-12/13/14、SSE Push 方案、Call/Head 场景
   的具体操作选择）——给出候选方案再请用户决定，不要自行定稿。
2. `Head` 默认回复的具体线上格式（复用 `Allow` 头/新标准头/体结构等）与自省能力的
   公开边界；这是用户明确提出的新需求，但具体设计应留待需求/设计评审。
3. 分层改名方案（语义名 vs 对齐步骤 3 的 7 层）与是否需要并合/拆分现有文档；以不破坏
   总纲导航和可追溯性为准。
4. `mptp_absmq` 附录的保留范围/位置（独立附录文件或附加在 T1.4 末尾）。

## 6. 本轮结束时的预期产物

- 更新后的总纲（范围、分层、导航、状态）；
- 重构后的 T1.3 `R-*`（字段齐全、去设计化、优先级收敛、补核心 RPC 需求与七种方法矩阵）；
- 重塑后的 T1.4 能力清单（`mptp_absmq` 附录化、核心能力细化、示例修正）；
- 新增/补齐的 T1.5 开放问题与默认假设；
- 同步更新所有链接、状态、执行记录与基线。
