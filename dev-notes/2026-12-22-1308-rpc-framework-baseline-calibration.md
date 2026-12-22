# RPC 框架基线校准（#15 后；含 PEBB 广播候选）

> 状态：**步骤 3 前置基线校准（2026-12-22，待用户评审）**。本文只校准当前代码事实、
> 与旧代码拆解报告的差异、用户已确认的缺口优先级，以及 PEBB 作为一对多广播候选的
> 适配分析；**不实现 Rust 代码、不修改 `buffex.rs`、不修改公开 API、不替代步骤 3 的
> `G-*` 对比结论**。
>
> 基线：`mptp_rpc` 工作区无未提交变更，HEAD `222addd`（`refactor/serving-scoped-state`
> 已合入 `feat/aspnetcore-demo`；`#15` 已实现待验收）；`#12`、`#14`、`#15` 均为 OPEN。
> ASP.NET Core 对照基线仍为 Runtime `10.0.15` / `dotnet/aspnetcore` tag `v10.0.15`。
> PEBB 基线：`buffex.rs` 的 `feat/pebb` HEAD `372d656`（已合并
> `feat/pebb-wait-queue`），PEBB 设计评审 issue
> [#3](https://github.com/ljsnogard/buffex.rs/issues/3) 仍为 OPEN。
>
> 上位/输入文档：
> [`2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md`](2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md)
> （正文现状为 2026-12-19 `a8f7fb3` 快照）、
> [`2026-12-19-0936-rpc-framework-gap-plan.md`](2026-12-19-0936-rpc-framework-gap-plan.md)
> （步骤 3 子计划）。

## 0. 校准结论速览

1. **旧拆解报告的框架分解方法仍然有效，但“现状”段必须按当前 HEAD 修正**：
   `#15` 已移除 serving 接口链上的 `S`/`R` 泛型，改为
   `AppServices` / `ConnectionServices` / `RequestState`；`AuthMiddleware` 已把
   `AuthIdentity` 写入请求状态，且已有 `TrFromRequestParts` 提取器。报告 §2.3、§2.6、
   §2.7、§3.3、§3.4、§4 中“`S`/`R`”“身份未写入”等现状应视为旧基线事实。
2. **`#15` 解决了服务端框架层的身份/状态容器问题，但没有解决 `Call` 业务 trait 的方法
   表面**：`#[rpc(service)]`/`impl_of` 的业务方法仍拿不到 `MptpContext`，如何注入请求级
   caller（O-10）仍是宏重写/设计评审项；`#15` 本身也明确把宏迁移排除在外。
3. **报告指出的剩余结构性问题大多仍成立**：`MethodNotAllowed`/`Root` 仍绕过
   `Pipeline`；`RadixRouter` 仍没有按路径枚举候选端点/元数据或默认 `Head` 入口；没有
   应用级装配/宿主；没有通用资源授权、声明式头/路由/体参数绑定、连接/会话/流注册与
   撤销级联；`ClientProxy` 仍持有 `&MptpClient`，typed 接插件迁移仍由 #12 负责。
4. **用户已确认优先级**：先保证通用框架完整性，尽快把 RPC 功能跑通、拿去使用，再从
   实际使用中发现问题；步骤 3 先做“RPC 功能跑通”的缺口对比，次一级再做“RPC + 中间件
   跑通”的计划；对比结论先进入 GitHub issue。该方向已登记
   [#16](https://github.com/ljsnogard/mptp_rpc/issues/16)。
5. **PEBB 是值得纳入设计的一对多广播候选，但不是当前框架内核的直接依赖**：它提供
   单生产者/多读者、页级有界缓存、慢读者淘汰与可选冷存储；适合作为房间/主题广播的
   数据平面候选。MPTP 的订阅注册、鉴权、流 framing、`Lost`/关闭到状态的映射和生命周期
   仍须应用/扩展层补；当前应作为步骤 3 的候选与可选 spike，而不是已经确定的核心 API。

## 1. 当前基线与 issue 状态

| 项目 | 当前值 |
| --- | --- |
| `mptp_rpc` HEAD | `222addd`（`docs(dev-notes): 登记服务端状态作用域重构 issue #15`） |
| 工作区 | 干净 |
| `#15` | OPEN；`15c8bcf`/`812b642` 实现，分支已合入 `feat/aspnetcore-demo`，待验收 |
| `#12` | OPEN；`ClientProxy` 仍持有 `&MptpClient`，typed 接入插件客户端尚未完成 |
| `#14` | OPEN；通用请求 Builder 已实现待验收 |
| 旧的代码拆解报告 | 写作基线 `a8f7fb3`；正文现状段保留为历史快照 |
| 步骤 3 | 未开始；本文是 T3.1 前的基线校准 |
| PEBB | `buffex.rs` `feat/pebb` `372d656`；issue #3 OPEN；读取时工作区有未提交的 `Cargo.toml` 与未跟踪的 `buffex_hibernator/`，未计入本基线 |

## 2. #15 相对旧拆解报告的现状修正

### 2.1 已变化的 serving 形状

| 旧报告口径（`a8f7fb3`） | 当前代码（`222addd`） | 证据 |
| --- | --- | --- |
| `Endpoint`/`RadixRouter`/`MptpContext`/`TrMiddleware`/`TrEndpointHandler` 等带 `S`/`R` 泛型 | 只剩配置类型 `C` 与分配器 `B`；状态通过显式作用域传递 | `crates/mptp_serving/src/context_.rs:46`；`router_.rs:113`；`crates/mptp_serving/README.md:32-36` |
| 连接状态 `S`、请求状态 `R` 由 router 类型参数决定 | `AppServices<B>`（应用级共享）、`ConnectionServices<B>`（每连接，只能由 `AppServices` 创建）、`RequestState<B>`（每请求新建容器） | `scope_.rs:67,178,409`；`AppServices::new_connection_in` 在 `scope_.rs:88-93` |
| `R: Default`，每请求由 `serve_handler_` 直接 `Default::default()` 创建 | `RequestState::new_in(bump)` 每请求新建类型化容器，不再要求 `R: Default` | `serve_handler_.rs:82`；`scope_.rs:409-425` |
| `AuthMiddleware` 的 `Allowed` 分支只 `next(ctx)`，`AuthIdentity` 丢失 | 成功分支把 `AuthIdentity` 插入 `RequestState`；`require` 仍在其之前检查 | `auth.rs:544-545`；`AuthOutcome::Allowed(AuthIdentity)` 在 `auth.rs:404` |
| 没有请求组件提取契约 | `TrFromRequestParts`、`App<T>`、`Conn<T>`、`ExtractionError`；当前实现为 `AuthIdentity`/`App<T>`/`Conn<T>` 三个提取器 | `extract_.rs:132,149,208,267`；`lib.rs:88-90` |
| `MptpContext` 直接持有 `S`/`R` 引用 | `MptpContext` 持有 `ConnectionServices` 借用与 `RequestState` 可变借用，并可经上下文取 `AppServices` | `context_.rs:46,70-74,247-268` |
| router 可单独持有连接/应用状态 | `RadixRouter::new/new_in` 按值接收 `ConnectionServices`；应用作用域从连接作用域取得；不能把另一份应用服务单独配进 router | `router_.rs:156-202` |

因此，旧报告里“身份无法传递”“`S`/`R` 显式状态”的结论需要更新为：

- **已解决/已有实现（serving 层）**：请求级身份写入与提取、三类状态作用域的区分、类型化共享服务查找；对应 `R-CTX-01`、`C-STATE-01`、`C-AUTH-02` 的服务端框架部分。
- **仍未解决**：`#[rpc(service)]`/`impl_of` 生成的业务 trait 方法如何取得请求上下文/身份（O-10 的宏表面问题）；资源级授权；宏是否生成提取器参数和 handler 的上下文参数；以及下述 §2.2 的其余应用装配/中间件能力。
- **不要重复记账**：步骤 3 不应再把“AuthMiddleware 不写身份”“需要移除 S/R 泛型”列为缺失；应把 #15 作为当前基线事实并注明“OPEN，待验收”。

### 2.2 仍成立的结构性事实

以下与 `#15` 无关，当前代码仍可核对：

- **405 / Root 不经过 `Pipeline`**：`serve_handler_.rs:103-119` 对 `MethodNotAllowed` 直接写 405+临时 `Allow`；`:123-140` 对 `Root` 直接调用根 handler。默认 `Head` 若要覆盖方法不允许路径，仍需要 router/serve handler 级入口，不能假设普通 `TrMiddleware` 能观察到。
- **端点自省/候选查询仍无公开入口**：`RadixRouter` 的公开方法只有构造、根、作用域/取消、中间件/元数据绑定与匹配相关入口，没有按路径列出候选端点/元数据或调用者感知方法集合的查询面（`router_.rs:156-316` 之一组公开方法）。
- **没有应用级装配/宿主**：当前只有 `AppServices`/`ConnectionServices` 状态容器，不是 `App`/`Host`/调用循环；`install_into` 仍是 `DESIGN_BLUEPRINT` 的目标宏形状，`rpc_svc_macro` 不在 workspace。应用仍要自己建立每连接 router、service 实例与 servlet 循环。
- **资源级授权/通用策略评估仍未提供**：`RequireAuth`/`AuthMiddleware` 可做端点级 scope 检查；资源加载后的“调用者+操作+资源”仍无框架入口。
- **提取器范围有限**：`TrFromRequestParts` 目前只落地 `AuthIdentity`/`App<T>`/`Conn<T>`；路由/头/Cookie/请求体提取器、宏参数绑定仍是目标/待设计，`mptp_serving/README.md` 的“尚未实施”也仍列出异步请求体提取与宏参数绑定。
- **客户端**：`ClientProxy` 仍是 `&MptpClient<C>`（`client/proxy_.rs:54-60`）；`open_pull_async`/`open_push_async` 仍直接接收 `&MptpClient`（`client/typed_.rs:49,131`）；#12 的插件/typed 接缝仍 OPEN。
- **连接/会话/流生命周期**：`ServingSession` 仍是每请求、`MptpServlet` 每连接；`RequestState` 的生命周期是请求，`ConnectionServices` 是连接，`AppServices` 是应用；没有通用会话/流注册表、撤销级联或连接取消源与 servlet 外层取消的自动关联（此项需要步骤 3 继续按当前代码核对）。

### 2.3 旧报告哪些章节应视为历史快照

以下旧报告章节仍保留分析/证据价值，但其中“当前实现”的描述应以上表为准，引用前先看本文：

- §2.3 `mptp_rpc 当前的装配形状`（旧 `S`/`R`/`router` 形状）；
- §2.6/§2.7 的 DI 替代形态与状态生命周期表（旧 `R: Default`/`S`）；
- §3.3/§3.4 的认证与身份注入（旧“身份未写入”）；
- §4 矩阵中“DI/请求/连接/共享状态”“认证/挑战/身份”“流/会话/连接生命周期”等行；
- §5.3 的问题 2 中“请求级身份如何注入”仍保留，但应区分为“serving 状态容器已完成、宏业务方法表面未定”。

## 3. 步骤 3 的优先级与边界（用户 2026-12-22 确认）

已登记到 [#16](https://github.com/ljsnogard/mptp_rpc/issues/16) 的方向：

1. **先以通用框架完整性为主**：目标是先把整个框架跑通、拿去用，再从实际使用中发现缺口；不是先堆聊天室应用特性。
2. **允许 spike**：对不确定的结构性缺口可以做最小验证；spike 只验证问题与候选，不替代正式实现/公开 API 评审。
3. **步骤 3 对比结论的顺序**：
   - **第一层（Tier 1）**：把 **RPC 功能跑通**的缺口对比；
   - **第二层（Tier 2）**：把 **RPC + 中间件跑通**的计划。
   - 对比结论先进入 GitHub issue，不在 dev-notes 里定稿；本文只是基线输入。
4. **本次先做基线校准**：本文就是该动作；校准完成后再按 T3.1/T3.2 进入对比。

对步骤 3 的直接含义：

- 不把应用层房间/历史/浏览器/实时传输细节当作核心缺口优先处理；
- 第一层先核对“RPC 形状与运行路径”：协议 trait / `impl_of` / controller、端点与路由、服务端/客户端 typed 调用与流、装配与运行入口、编解码/错误边界；
- 第二层再核对“RPC + 中间件”：认证/授权、端点元数据、中间件顺序/短路、请求提取与状态、响应边界、连接/流生命周期等；
- #15 已完成的服务端状态容器/身份提取作为第一层或第二层的**已有能力**记录，不重复立项；O-10 的宏业务方法表面仍要保留为待决策项；
- `R-*` 的全量覆盖仍是步骤 3 验收要求，只是输出优先级按上述两层组织。

## 4. PEBB：一对多广播候选的基线评估

### 4.1 当前实现与能力

`buffex.rs` 的 `buffex/src/pebb/` 提供 **Paged Evicting Broadcast Buffer**：

- **模型**：单生产者、多读者；`Pebb` 通过 `split` 分出 `PebbWriter` 与 `PebbReader`，额外读者用
  `PebbReader::try_clone` 派生（`buffex/src/pebb/mod.rs:1-28`、`reader_.rs:1-46`）。
- **存储**：固定页大小、页数上限与警戒水位；满页按页序淘汰到 hibernator/黑洞；页在
  hot/cold 之间转移，读者有独立页内游标（`Paged-Evict-Broadcast-Buff.md`、`config_.rs:160-238`）。
- **数据形状**：`T: Clone`；读写段返回 `T` 的切片（`segm_.rs`），不是 MPTP 前缀或 typed RPC
  对象；PEBB 只提供缓冲/广播原语。
- **背压与慢读者**：写端在页帧不足时等待/背压；慢读者遇到被淘汰页会转入 hibernator，
  使用 `Blackhole` 时得到 `PebbConsumerError::Lost` 并推进游标；正常关闭是
  `Closing`，读尽为 `Drained`（`reader_.rs:43,291,397,461`、`error_.rs`）。
- **生命周期**：`TrProducerState`/`TrConsumerState` 已实现；生产者可观察所有 reader 已关闭，
  消费者可观察生产者关闭（`writer_.rs:546`、`reader_.rs:503`）。
- **环境**：`buffex` 是 `#![no_std]` + `alloc`，PEBB 核心要求 `A: Allocator`，不是要求
  `AllocatorClone`，也不要求 `A: Default`（`buffex/src/lib.rs:11-24`、`state_.rs`）。
- **实现状态**：`feat/pebb` HEAD `372d656` 已包含 wait-queue 改进与基准；issue #3 仍 OPEN，
  属于“已实现、待评审”；不能当作稳定核心依赖。
- **已有基准**（issue #3 评论，2026-12-21）：2 MiB 源流、16 KiB chunk、64 KiB 页、64 页、
  水位 50、无慢读者；PEBB 相比“复制到 N 个 Ring”的中位速度提升为：
  2 读者 `1.34x`、4 读者 `1.76x`、8 读者 `3.38x`、16 读者 `6.25x`；1 读者约 `0.98x`。
  该基准衡量热路径/无淘汰时的生产者重复拷贝开销，不是慢读者淘汰或 MPTP 端到端成本。

### 4.2 与 RPC 一对多广播的映射

| RPC 需求/关注点 | PEBB 可提供 | 仍需应用/框架处理 |
| --- | --- | --- |
| `R-API-03` 房间/主题 fan-out | 一个生产者写一次，多个 `Pull` 读者各自从页游标读；避免向 N 个独立队列复制 | 房间/主题与订阅者映射、订阅注册、发送者身份、消息顺序/时间/存储；一个房间一个 PEBB 还是共享 PEBB 需要决定 |
| `R-STREAM-01` 有界缓冲/背压/独立流 | 页数上限、高水位、写端背压、慢读者页淘汰/冷读；`Lost` 可暴露慢读者 | 满页时是断开该订阅者、发错误事件、还是让 hibernator 补读；这是 `Q-08` 的应用/协议策略，PEBB 不替选择 |
| `R-STREAM-02` 连接/会话/流生命周期 | reader 独立于 writer；producer 可观察所有 reader 关闭；消费端可观察 producer close | 把 `PebbReader` 的创建/关闭/取消绑到 `ServingSession`/连接/会话撤销；会话注册表和撤销回调仍由应用/框架扩展提供 |
| `R-STREAM-03` 流结束/错误 | `Closing`/`Drained`/`Lost` 可区分 | MPTP suffix 流如何表达逐项失败、终止、最终状态仍待评审；不能直接把 `Lost` 当正常 EOF |
| `R-API-06` 房间关闭/历史 | 关闭 producer 可通知读者；可选 hibernator 保存冷页 | 房间参与者去重、最后参与者关闭、历史删除/保留策略是应用逻辑；`Blackhole` 不保留历史 |
| `C-TRANSPORT-02` 有界 Buffering | 页级有界内存；读写端复用 `abs_buff` 的 `TrBuffRead`/`TrBuffWrite` | 与 MPTP 请求/回复 suffix 的读写转换、取消令牌传播、错误映射仍需适配 |
| 顺序/类型/访问控制 | 单 producer 的顺序写入天然单一顺序；`T` 可承载消息类型 | 多个 `Push` 输入要汇聚到一个 room producer（否则违反单生产者）；类型头/编解码在 RPC 层；授权与身份不在 PEBB |

### 4.3 关键判断与风险

- **适合作为广播数据平面，不是完整 RPC 广播框架**。它解决“一次写入、多个读者、内存有界、慢读者处理”的核心问题，不解决订阅语义、鉴权、消息 framing、会话清理与协议状态。
- **单生产者是硬约束**：房间内的多个 `Push` 流不能各自直接写 PEBB；应用应有单一房间生产者/任务，把 Push 消息汇聚后写入。否则需要额外序列化设计，不能假设 PEBB 支持多 writer。
- **慢读者不能静默跳过**：`Blackhole` 下的 `Lost` 可能意味着读者错过了页；如果 `Pull` 契约要求完整有序事件，应用必须终止/重连/补读，而不是把 `Lost` 当普通 EOF。这个选择要与 `Q-08`/`R-STREAM-03` 的最终语义一致。
- **历史/回放是可选收益**：hibernator 可以承载冷页，可能支持慢读者补读或历史，但会引入持久化/持有水位/延迟等新问题；最小 RPC 广播不要求持久化历史。是否用 hibernator 应作为独立候选，不自动成为核心要求。
- **类型与编码**：PEBB 的 `T` 需要 `Clone`。可选 `T = 编码后的消息字节`（一次编码、多个读者共用字节）或 `T = 消息结构`（每读者各自编码）；前者与 typed RPC 的类型头/多订阅者共享更有利，但必须保留消息边界/类型头；后者更贴近业务类型但可能放大每读者成本。需要在 spike/设计中验证。
- **框架放置候选**：
  1. **应用/共享服务**：把 PEBB 作为 `AppServices` 中的一个共享广播服务，房间插件/业务实现；`mptp_serving` 不依赖 PEBB。与我们当前“框架提供机制、应用提供业务广播”的分层最一致。
  2. **可选扩展 crate**：若多个应用都需要“事件日志 → Pull 订阅”适配，可抽独立扩展（提供通用广播/订阅适配接口），PEBB 只是其实现之一；核心仍不绑定具体缓冲实现。
  3. **直接进入核心**：当前不建议；PEBB 仍是 issue #3 OPEN 的原型，且其单生产者/页淘汰/`Lost` 语义会过早写死框架的广播与错误模型。若未来核心要提供通用广播契约，应先定义与具体 PEBB 解耦的接口。
- **当前工作树注意**：读取 `buffex.rs` 时其工作区有未提交的 `Cargo.toml` 与未跟踪的
  `buffex_hibernator/`；本校准只以 `feat/pebb` 提交 `372d656` 为依据，未修改或把未提交
  内容纳入基线。

### 4.4 允许的 spike 候选

用户已允许 spike。建议在步骤 3 的 Tier 1/Tier 2 对比中，把以下问题列为可做 spike 的待验证项（不是本轮立即实施）：

- **S-PEBB-1**：单房间、单 PEBB writer、N 个模拟 `Pull` reader；消息编码后写入 PEBB，每个 reader 写到自己的 `ServingSession` suffix；验证正常读、慢读者淘汰/`Lost`、reader drop、producer close、取消传播，以及在 `no_std`/allocator 下的可用性。
- **S-PEBB-2**：对比 PEBB 与“每订阅者独立有界队列/Ring”的真实 MPTP 端到端开销（含编码、suffix 写、慢读者），补全当前只测热路径/无淘汰的基准。
- **S-PEBB-3**：判断 hibernator 是否值得作为历史/回放扩展，或保持 `Blackhole` + 慢读者关闭的最小路径；与 `R-API-06` 历史保留策略一起考虑。

spike 结果只用于步骤 3 的候选/风险结论；不直接承诺新增 `mptp_serving` 公共 API 或依赖。

## 5. 对步骤 3 的输入与下一步

- **输入**：本基线校准 + 旧拆解报告（方法/证据）+ 步骤 1 的 `R-*`/`C-*`/T1.5 + 当前 HEAD 的实际代码/测试/issue。
- **下一步（T3.1/T3.2）**：按 `#16` 的两层优先级做 `R-*` → `C-*` → 代码/测试证据的对比；先完成 Tier 1（RPC 功能跑通），再给 Tier 2（RPC + 中间件跑通）计划。对比结论先回填 `#16`（或由它拆出的具体 issue），不在 dev-notes 中另立最终决定。
- **不要做**：不重新把 #15 已完成的 serving 状态/身份容器列为缺口；不在本轮实现宏、改公共 API 或把 PEBB 直接接入核心；不开展与 RPC 功能无关的应用层特性比较。
- **待确认/回填项**：步骤 3 的 T3.1 结果、T3.2 `G-*` 编号、是否执行 S-PEBB-1、以及 Tier 1/Tier 2 的 `G-*` 拆分方式；均以 `#16` 与用户评审为准。

## 6. 证据索引

- `#15`：issue / 当前代码 `crates/mptp_serving/src/{scope_,extract_,context_,auth,router_,serve_handler_}.rs`；
  设计说明见 issue #15 正文（2026-12-20 已实现待验收）。
- 旧拆解报告：`dev-notes/2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md`（2026-12-19 快照）。
- 步骤 3 计划：`dev-notes/2026-12-19-0936-rpc-framework-gap-plan.md`。
- 需求/能力/开放问题：`dev-notes/2026-12-19-1248-...-requirements-r.md`、`2026-12-19-1315-...-capabilities.md`、`2026-12-19-1516-...-open-questions.md`。
- PEBB：`buffex.rs` `buffex/src/pebb/`、`buffex/benches/pebb_broadcast.rs`、`Paged-Evict-Broadcast-Buff.md`、issue [#3](https://github.com/ljsnogard/buffex.rs/issues/3)；当前分支 `feat/pebb` HEAD `372d656`。
- 当前优先级/路线：`mptp_rpc` issue [#16](https://github.com/ljsnogard/mptp_rpc/issues/16)。
