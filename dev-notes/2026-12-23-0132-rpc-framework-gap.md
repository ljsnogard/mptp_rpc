# RPC 框架步骤 3 对比与缺口（T3.1–T3.4 草稿）

> 状态：**步骤 3 T3.1–T3.4 证据草稿（2026-12-23），待用户评审**。本文件是证据、候选与索引；
> 结论与 `G-*` 候选已回填跟踪 issue
> [#16](https://github.com/ljsnogard/mptp_rpc/issues/16)
> （[T3.1–T3.2 评论](https://github.com/ljsnogard/mptp_rpc/issues/16#issuecomment-7961052629)、
> [Tier 2/T3.3–T3.4 评论](https://github.com/ljsnogard/mptp_rpc/issues/16#issuecomment-7961054598)），
> 以 #16 为准。本文不实现 Rust 代码、不修改 `rpc_svc_macro`、不修改 Rust 公共 API，也不把
> 候选方案视为最终设计。
>
> 基线：`mptp_rpc` 工作区干净，HEAD `e8c1c2e`（代码基线仍为 `222addd`，其后均为文档提交）；
> `#12`、`#14`、`#15`、`#16` 均 OPEN。`rpc_svc_macro` 当前不在 workspace members
> （`Cargo.toml:12` 注释掉），其旧展开仍使用 `S`/`R` 与 `std::sync::Arc`，与 `#15` 后的
> `mptp_serving` 形状不兼容。PEBB（`buffex.rs`）当前 `main` HEAD `8c4be90`，issue
> [#3](https://github.com/ljsnogard/buffex.rs/issues/3) 仍 OPEN。
>
> 上位/输入文档：
> [`2026-12-22-1308-rpc-framework-baseline-calibration.md`](2026-12-22-1308-rpc-framework-baseline-calibration.md)、
> [`2026-12-19-0936-rpc-framework-gap-plan.md`](2026-12-19-0936-rpc-framework-gap-plan.md)、
> [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)（`R-*`）、
> [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)（`C-*`）、
> [`2026-12-23-0115-rpc-framework-next-session.md`](2026-12-23-0115-rpc-framework-next-session.md)。

## 0. 第一阶段实施状态（2026-12-23）

> 本节记录 G-T1-01–04 的实施结果与验证；`G-*` 的原始缺口分析仍保留在后续章节。结论以
> GitHub issue #16 为准。

- **G-T1-01 已实现**（`7e8308f`、`07c56ad`）：`rpc_svc_macro` 纳入 workspace；Call service
  trait / `impl_of`、controller Call/View/Post/Head/Drop/Pull、自由函数均生成当前
  `RadixRouter<C, B>` / `Shared<Self, A>` / `PluggableMptpClient` 客户端代理形状。Pull
  controller 现写入 typed response 头并挂 `RpcDataTypeInfo` 元数据；controller 客户端代理
  支持 0/1 body 参数；`()` 增加 `TrBodyCodec` 以承载无请求体端点。
- **G-T1-02 已实现**（`#12`，`7e8308f`）：删除 `rpc_core_v1::ClientPolicy` 与
  `mptp_client::policy_`；`ClientProxy<'a, C, P, I>` 持有 `&PluggableMptpClient<C, P>`；
  `open_pull_async` / `open_push_async` 通过 `PluggableRoundtrip` 的持有型流出口复用插件
  生命周期。旧 `policy_e2e` 已迁移为插件客户端标准路径测试。
- **G-T1-03 以应用侧最小装配落地**：`mptp_im_demo/server` 提供 `run_main`、每连接
  `RadixRouter`/`MptpServlet` 装配、`AppServices` 共享 `ChatHub` 与 LocalSet 并发子流；
  未新增框架级 `Host` 公共 API，正式宿主仍归 G-T2-11 评审。该装配由真实
  `im_client` E2E 覆盖。
- **G-T1-04 以 demo 真实连接验收**：`im_server` 的
  `e2e_two_clients_call_to_pull_broadcast_` 在真实 TCP + smux 上覆盖宏生成的
  `CALL /im/v1/chat`（`ClientProxy` → dispatcher）、宏生成的
  `Pull /im/v1/rooms/general/events` controller（typed response + `RoomEvent`）、PEBB
  广播、两个客户端与优雅关闭。`rpc_svc_macro/tests/phase1_macro.rs` 额外覆盖
  Call service / `impl_of`、controller Call/View/Post/Head/Drop/Pull、自由函数与插件客户端
  代理的编译形状。`rpc_core_v1/tests/policy_e2e.rs` 覆盖插件客户端标准路径、取消/预算，
  以及 `open_push_async` + 服务端 suffix 读取的真实连接 typed Push（`policy_e2e_typed_push_stream_`）。
  demo 主路径使用 Call；服务端保留手写低层 Push 端点。
- **验证命令**：`mptp_rpc` 侧 `cargo test -p mptp_client -p rpc_core_v1 -p rpc_svc_macro`
  通过（含 doctest）；`mptp_im_demo` 侧 `cargo test --workspace`（默认包含真实 E2E）
  通过；`cargo clippy --workspace --all-targets` 无代码告警；`client_app` 的
  `nsh check` 通过。Android APK 构建与模拟器验证结果见 #16 评论。
- **仍待后续**：框架级 `Host`/配置/优雅关闭公共 API（G-T2-11）；宏侧 typed Push 生成；
  controller 客户端代理当前只支持 0/1 body 参数；认证/授权/中间件策略仍属 Tier 2。

## 1. 结论速览（T3.3）

**Tier 1（RPC 基本功能）目前不能端到端跑通，但基础运行时基本齐备。** 协议、传输会话、
路由/端点/状态作用域、typed unary/stream 运行时、客户端插件和通用请求层都有实现与测试；
真正缺的是将它们串起来的四段代码：宏层、typed 客户端与插件的接缝、最小装配/运行入口、
真实连接验收：

1. `rpc_svc_macro` 按 `#15` 后的 serving 形状重写（**G-T1-01**）；
2. `#12` 把 typed 客户端/`ClientProxy`/流 helper 接到 `PluggableMptpClient`，替换旧
   `ClientPolicy`（**G-T1-02**）；
3. 最小应用装配与连接循环入口（**G-T1-03**）；
4. 真实连接上的最小 RPC 验收/示例（**G-T1-04**）。

补完 G-T1-01–04 后，可跑通“协议 trait + `impl_of` 服务端 + controller unary/Pull +
typed 客户端代理 + typed Pull/Push + 状态/错误/取消”的基本闭环。Tier 1 不包含认证/授权、
声明式参数绑定、默认 `Head`、中间件策略、流撤销、观测等；这些归 Tier 2。

**Tier 2（RPC + 中间件）当前不足以直接覆盖目标应用 P0/P1。** 已有的 `AuthMiddleware` +
`RequireAuth`、端点元数据、洋葱中间件、显式作用域/提取器、错误收口是基础；主要缺口是：

- 资源级授权扩展点（**G-T2-01**）；
- 声明式路由/头/Cookie/体参数提取与宏参数绑定（**G-T2-02**）；
- 宏的策略/元数据关联、元数据消费检查与 405/Root 管线覆盖（**G-T2-03**）；
- 调用者感知方法自省与默认 `Head`（**G-T2-04**）；
- 流/会话/连接生命周期与撤销级联（**G-T2-05**）；
- 结构化观测事件扩展点（**G-T2-06**）；
- 流结束/中途错误语义定稿与实现（**G-T2-07**）；
- Call 业务方法的身份/请求上下文注入与方法级策略边界（O-10，**G-T2-08**）。

PEBB 维持“应用/可选扩展层的数据平面候选”，不进入 Tier 1 阻塞项，也不直接作为
`mptp_serving` 核心依赖；本轮未执行 spike，S-PEBB-1/2/3 保持待验证（见 §6）。

**T3.3 判定**：现有基础设施对 **RPC 最小运行时骨架**“有条件足以”（传输、协议、路由、
状态/提取、typed 运行时、客户端插件均已具备并有测试）；对 **RPC 框架端到端跑通**与
**目标应用 P0/P1** 当前**不足**，需先补 G-T1-01–04，再按计划补 G-T2-01–08；
G-T2-09–11 为可选/后置。该判定以本文件 §5 的全量 `R-*` 矩阵为证据，属于步骤 3 草稿，
待用户评审确认。

## 2. 功能分层与依赖关系

### 2.1 语义层与当前状态

沿用步骤 3 子计划的七层口径（不使用根 README 的 `L0–L4` 栈位置）：

| 层 | 主要 crate / 承载 | 当前已有（证据） | Tier 1 要补 | Tier 2 要补 |
| --- | --- | --- | --- | --- |
| 1. 协议/线格式 | `abs_mptp`、`mptp_wire` | 访问方法、状态、标准头、Cookie/AuthChallenge、请求/回复前缀、定长/分块体、suffix、类型头 | 无 | 默认 `Head` 专用结构化头的线格式/头键（Q-06 待评审）；流中途错误/结束的协议语义（Q-08 待评审） |
| 2. 传输绑定与会话驱动 | `mptp_smux` | `MptpServlet`（每连接）、`ServingSession`（每请求）、请求体/后缀、回复前缀/体/后缀、有界 ring、取消 | 无（由 G-T1-03 使用） | 连接级取消/会话登记的接线与生命周期钩子（G-T2-05） |
| 3. 通用客户端 | `mptp_msging`、`mptp_client` | 七种方法糖、`PluggableMptpClient`、cookie/凭据/401 有限重试/预算/singleflight（#11/#14） | typed 客户端/`ClientProxy`/流 helper 接入插件客户端并替换 `ClientPolicy`（#12，G-T1-02） | 若 #12 未覆盖：最终挑战/策略结果暴露、可重放声明的宏侧表达 |
| 4. 服务端框架 | `mptp_serving` | 端点/元数据/洋葱中间件/分层路由、405 Allow 并集、显式应用/连接/请求作用域、`TrFromRequestParts`（AuthIdentity/App/Conn）、响应与收尾（#15） | 最小装配/运行入口（G-T1-03）；其余由宏接入 | 资源授权（G-T2-01）、声明式提取与绑定（G-T2-02）、元数据关联与管线覆盖（G-T2-03）、自省/默认 Head（G-T2-04）、流撤销（G-T2-05）、观测（G-T2-06）、流错误语义（G-T2-07）、O-10（G-T2-08） |
| 5. RPC 类型层与流 | `rpc_core_v1`、`abs_rpc_serv` | typed unary/流 helper、类型头校验、`TypedJustFlux`/`TypedSlotFlux`、`RpcError`、body 编解码、`RpcServiceInfo`/`RpcDataTypeInfo` | 与 #12 对接；可重放声明；类型头/错误行为在真实连接验收 | 流结束/错误映射定稿；O-10 的运行时支撑（如需） |
| 6. 宏与协议端代码生成 | `rpc_svc_macro`、协议端 crate | 旧实现存在但在 workspace 外且按旧 `S`/`R` 形状生成，不能作为当前基线 | **G-T1-01**：`#[rpc(service)]`、`#[rpc(impl_of)]`、controller、客户端代理、`install_into`、生成约束 | 宏侧策略/元数据关联、提取器参数绑定（并入 G-T2-02/03）、O-10 生成形状（G-T2-08） |
| 7. 应用层/装配/宿主 | 应用 crate、示例/测试宿主 | 目前由应用/测试手写每连接 router、service 实例与 servlet 循环（`rpc_core_v1/tests/policy_e2e.rs`、`mptp_serving/examples/im_session.rs`） | 最小装配入口与最小示例（G-T1-03/04） | 认证业务端点、资源策略、房间/历史/fan-out、广播适配、限流等属应用或可选扩展 |

**不属于框架缺口、应由应用承担**：注册/登录/登出端点的业务逻辑与凭据存储、房间/表情包
数据模型、房间历史、fan-out/订阅策略、内容类型与大小限制策略、是否持久化/跨实例。
框架只提供机制、扩展点与可组合的装配。

### 2.2 依赖关系（Tier 1 关键路径）

```text
已有运行时：mptp_wire / mptp_smux / mptp_serving(#15) / rpc_core_v1 / mptp_client(#11) / mptp_msging(#14)
                                   │
              ┌────────────────────┴────────────────────┐
              ▼                                         ▼
      G-T1-02 #12 客户端迁移                    G-T1-03 最小装配/运行入口
      (ClientProxy / typed 入口目标形状)         (AppServices→ConnectionServices→
              │                                  每连接 router→MptpServlet→accept 循环)
              │  形状冻结后                            │
              ▼                                         │
      G-T1-01 rpc_svc_macro 重写 ──────────────────────┤
      (协议端 / impl_of / controller / 代理 / install_into)
              │                                         │
              └──────────────► G-T1-04 真实连接最小 RPC 验收 ◄──┘
```

要点：

- **G-T1-02 先决定 `ClientProxy`/typed 入口的目标形状**（是否泛型/持有
  `PluggableMptpClient`、如何暴露最终挑战/结果、如何声明可重放），否则 G-T1-01 生成的
  客户端代理会再次绑到旧 `&MptpClient`。服务端生成部分可与 G-T1-02 并行。
- **G-T1-01 服务端生成依赖 `#15` 的当前形状**：`RadixRouter<C, B>`、
  `MptpContext<'f, C, B>`、`Endpoint<C, B>`、`TrEndpointHandlerBumpExt`、
  `install_into(router, ...)` 返回路由；不得再生成 `S`/`R` 泛型。
- **G-T1-03 可并行**：它依赖已经存在的 `RadixRouter`/`MptpServlet`/
  `ConnectionServices`，不依赖宏；但 `install_into` 的签名要与路由装配方式一致。
- **G-T1-04 是验收门**：没有它，无法证明“RPC 实际跑通”，只能证明零件存在。
- 已有能力不重复立项：`#14`（请求 Builder）与 `#15`（作用域/提取/身份写入）按当前基线
  事实使用；建议在进入实现前完成它们的验收/关闭。

### 2.3 依赖关系（Tier 2）

```text
Tier 1 完成（G-T1-01/02/03/04）
        │
        ├─► G-T2-02 声明式提取/绑定 ──► G-T2-01 资源授权 ──┐
        │                    │                              │
        ├─► G-T2-03 元数据/管线 ─┴──────────────────────────┼─► G-T2-04 自省/默认 Head
        │                    │                              │
        │                    └─► G-T2-08 O-10（Call 上下文/方法级策略）
        │
        ├─► G-T2-05 流/会话/连接生命周期与撤销 ─► G-T2-06 观测
        │                                      └─► G-T2-09 PEBB/广播适配（可选）
        │
        └─► G-T2-07 流结束/错误语义（设计决定 Q-08 先行）
```

- G-T2-04 依赖 G-T2-01（同一份授权判定）与 G-T2-03（元数据/端点可见性），并复用已完成的
  `AuthIdentity`；不能只靠静态 405 Allow 算法。
- G-T2-01 依赖 G-T2-02 提供的资源标识/路径参数；若先做资源授权，至少要接受应用自定义的
  `Caller + Operation + Resource`，后续再接宏绑定。
- G-T2-08 依赖 G-T1-01 的 Call 生成形状与 G-T2-03 的元数据；O-10 的接口形态必须先评审，
  不得通过在线上增加参数绕过。
- G-T2-07 与具体的协议/流语义决定（Q-08）绑定，先定语义再实现，避免把候选写成现状。
- G-T2-09/G-T2-10 是可选/应用支撑，不阻塞 P0；PEBB 不是核心依赖。

### 2.4 缺口分类（T3.2 口径）

- **框架基础设施缺口**：G-T1-02（typed 客户端与插件客户端接缝）、G-T1-03（最小装配/
  运行入口）、G-T2-01（资源授权）、G-T2-02（提取与绑定）、G-T2-04（自省/默认 Head）、
  G-T2-05（流/会话生命周期与撤销）、G-T2-06（观测事件）、G-T2-07（流错误/结束语义）、
  G-T2-11（宿主/配置/优雅关闭，应用支撑边界）。
- **宏/API 形状缺口**：G-T1-01（协议端/服务端/controller/客户端代理生成）、
  G-T2-03（宏/装配的策略/元数据关联与管线补全）、G-T2-08（Call 方法表面与 O-10）。
  其中 G-T2-02 的“宏参数绑定”部分同时属于宏/API 形状缺口。
- **应用层缺口（不算框架不足）**：注册/登录/登出业务端点与凭据存储、房间/表情包数据
  模型与历史、fan-out/订阅策略、内容类型/大小限制策略、具体资源策略、限流配额策略、
  是否持久化/跨实例；框架只提供机制与扩展点。
- **待验证项**：PEBB S-PEBB-1/2/3（本轮未执行）；`rpc_svc_macro` 生成约束
  （`Shared`/allocator/no_std）在重写后验证；typed Pull/Push 真实连接与并发/取消覆盖；
  `Call` 先解码整个请求枚举再校验的顺序对错误语义/副作用的影响（B-BOUND-02）；
  405/Root 管线补全后的 Allow 与自省一致性；流中途错误的线上表达是否需改协议。

## 3. Tier 1：跑通 RPC 基本功能要补的实现

> Tier 1 的范围定义：一条真实连接上，协议端 trait、`impl_of` 服务端、controller
> unary/Pull、typed 客户端代理、typed Pull/Push、状态/错误/取消可以端到端跑通。
> 不包含认证/授权、声明式参数绑定、默认 `Head`、中间件策略、流撤销、观测。

| ID | 层 | 要补的代码/实现 | 对应 `R-*`/`C-*` | 依赖 | 验收 |
| --- | --- | --- | --- | --- | --- |
| **G-T1-01** | 宏/协议端 | 重写 `rpc_svc_macro` 到当前 serving/client 形状：`#[rpc(service = "...", api = ...)]` 生成 marker/`TrRpcInterface::PREFIX`/`__Req_*`/`__Call`/`RpcDataTypeInfo`/`RpcMethodInfo`/`RpcServiceInfo`；`#[rpc(impl_of(...))]` 生成 dispatcher（解码、类型校验、调用、typed 回复/错误）与 `install_into`（CALL 端点 + 服务元数据）；controller 生成 View/Post/Drop/Head/Pull 端点、安装函数与客户端代理（基础参数只保留 0/1 body 与手写读取 `ctx.route()`；强类型声明式绑定归 G-T2-02）；生成代码使用 `mm_ptr::Shared` 优先、显式 allocator/no_std 约束，避免 `std::sync::Arc`/`Global` 泄漏 | `R-API-04`、`R-CLIENT-01`、`R-MACRO-01/02/03/05/06`、`R-RESP-01`、`R-PIPE-01`（基础元数据） | `#15` 形状；`#12` 客户端入口形状；不依赖 Tier 2 | 能按当前 `RadixRouter<C,B>` 编译；`impl_of` + controller + 手写端点混挂；生成代码无 `S`/`R`；宏测试/真实连接示例可运行 |
| **G-T1-02** | 通用客户端 | 完成 `#12`：删除/替换 `rpc_core_v1::ClientPolicy` 及仅为其使用的策略类型；让 typed unary、`ClientProxy`、typed Pull/Push helper 走 `PluggableMptpClient` 的标准请求生命周期（Cookie/凭据/401 有限重试/预算/singleflight/旧会话释放）；为可幂等 Call 提供可重放声明，流式/非幂等不自动重试；按 `#12` 评审结论暴露结果/最终挑战 | `R-CLIENT-01/02/03`、`R-API-04`、`R-AUTH-01`（客户端侧）、`R-MACRO-05` | `#11`、`#14`（均已实现待验收）；目标入口形状需先冻结 | typed 与插件客户端走同一路径；移除旧 `ClientPolicy` 路径且无兼容 facade；现有 `policy_e2e` 语义迁移到新入口；流不重试 |
| **G-T1-03** | 服务端框架/宿主边界 | 把当前测试中重复的手工装配固化为可复用的**最小装配与运行入口**（形式可为 `App`/`Host` 类型，或 `mptp_serving` 的装配 helper + 示例/测试辅助；公共 API 形态需用户确认）：`AppServices` → 每连接 `ConnectionServices::new_connection_in` → 每连接 router/service 工厂（根 handler、中间件、`install_into`、子 router） → `MptpServlet` accept 循环；支持并发处理/调用者自己的 spawner、连接取消、收尾与失败报告 | `R-API-01/02/03/04`（装配）、`R-API-06`（部分）、`R-CLIENT-01`、`R-MACRO-02`（install_into 落点） | `RadixRouter`/`MptpServlet`/`ConnectionServices`（已有）；不依赖宏 | 应用不复制 `policy_e2e` 的 `build_router_`/`with_connection_` 即可起服务；每连接实例与连接级取消明确；示例可运行 |
| **G-T1-04** | 验证/示例 | 真实连接上的最小 RPC 验收与示例：协议端 trait + `impl_of` Call（DTO/类型头/错误）、controller View/Post/Drop、`Head`/`Drop` 无体、typed 客户端代理、typed Pull/Push helper、类型头校验、取消、手写端点混挂；不要求认证/授权 | `R-API-04`、`R-API-07`（请求阶段）、`R-CLIENT-01/02`、`R-MACRO-04`、`R-STREAM-01`（基础）、`R-CONSTRAINT-01`（基础） | G-T1-01、G-T1-02、G-T1-03 | 可作为 Tier 1 完成门槛；覆盖真实 TCP/smux 而非仅内存示例 |

**Tier 1 明确不做**（避免把第二层提前塞进阻塞项）：`RequireAuth`/登录/角色与资源授权；
默认 `Head`/方法自省；路由/头/Cookie/体声明式绑定与宏参数提取；元数据/策略关联与消费检查；
流撤销/会话登记；结构化观测；Push 的宏流式生成；PEBB/广播。

**Tier 1 前置验收建议**：`#14`（`mptp_msging`）与 `#15`（serving 作用域/提取器）当前均为
OPEN“已实现待验收”。本轮把它们作为基线事实使用并已跑现有测试；进入 Tier 1 实现前应先完成
验收/关闭，以免实现基线漂移。

## 4. Tier 2：跑通 RPC + 中间件要补的代码

| ID | 层 | 要补的代码/实现 | 对应 `R-*`/`C-*` | 依赖 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| **G-T2-01** | 服务端框架 | 资源级授权扩展点：在资源解析/加载后按 `Caller + Operation + Resource` 判定，区分未认证 401 与已认证无权限 403；可扩展到会话/表情包/房间；授权结果与判定可供自省复用；业务 handler 不堆角色分支。当前只有端点级 `RequireAuth`/scope | `R-AUTH-02`、`R-API-02/05/07`、`C-AUTH-03` | `AuthIdentity`（#15 已有）、G-T2-02 资源标识（或先接受应用自定义资源） | P0（目标应用） |
| **G-T2-02** | 服务端框架/宏 | 声明式请求提取与参数绑定：扩展 `TrFromRequestParts`（路由/头/Cookie 等非体来源）；增加异步体/上传提取（元数据+二进制、定长/分块、大小/类型策略钩子）；宏/controller 将 pattern 捕获与参数类型绑定，缺失/非法统一 400 且不调用 handler；保留 `ctx.route().get_typed` 逃生口。当前 `TrFromRequestParts` 仅 AuthIdentity/App/Conn | `R-BIND-01/02/03`、`R-CTX-01`、`R-API-02/03`、`C-BIND-01/02/03`、`C-MACRO-04` | G-T1-01 宏；`mptp_serving` 现有提取器/`RouteParams` | P0（目标应用）；Tier 1 不阻塞 |
| **G-T2-03** | 服务端框架/宏 | 端点元数据/策略关联与管线补全：宏/装配声明的策略标识或元数据可被中间件和默认 Head 消费；支持组默认元数据（已有）的宏入口；元数据消费/缺失检查；让 405/Root 路径也能被约定的中间件/钩子观察，或在 router/serve handler 提供显式替代入口。当前 405/Root 绕过 `Pipeline` | `R-PIPE-01`、`R-AUTH-02`、`R-API-05`、`C-PIPE-01`、`C-MACRO-05` | G-T1-01 宏；`EndpointMetadata`/管线（已有） | P0（中间件组合）/P1（自省前置） |
| **G-T2-04** | 服务端框架 | 调用者感知方法自省与默认 `Head`：按路径枚举候选端点/方法集合/元数据；用 `AuthIdentity`+角色/策略过滤出调用者可用的方法；默认 `Head` 不执行业务 handler、不产生副作用、按 Q-06 专用结构化响应头（schema/头键待评审）返回、无体；复用 G-T2-01 的授权信息；资源级自省按 Q-07 后续评审 | `R-API-05`、`R-AUTH-02`、`R-PIPE-01`、`C-ROUTE-03`、`C-RESP-01` | G-T2-01、G-T2-03、G-T1-01（元数据关联）、已有 `AuthIdentity` | P0（R-API-05） |
| **G-T2-05** | 服务端框架/传输绑定 | 流/会话/连接生命周期与撤销级联：连接/会话/流的登记与查询；把 `Pull`/`Push` 绑定到 `AuthIdentity`、会话与连接；注销/令牌过期/权限变化/连接断开时终止相关流并清理订阅/缓冲；长流独立于普通请求 deadline 的空闲/寿命策略；连接级取消源与 servlet/router 自动接线。当前 `Router::cancel_source` 需手动触发，无登记表 | `R-AUTH-03`、`R-STREAM-02`、`R-API-03/06`、`C-AUTH-04`、`C-STREAM-02` | 已有每请求取消/连接级取消源（需接线）、G-T2-01（权限变化判定）、应用认证存储事件 | P0（目标应用长流） |
| **G-T2-06** | 服务端框架/质量 | 不可凭据泄漏的结构化观测事件与扩展点：连接/会话建立/撤销、流建立/结束、认证/授权失败、消息接受/广播/丢弃、取消与清理；日志/指标/追踪适配钩子可由应用注入；错误 hook 之外的事件语义可测试 | `R-OBS-01`、`R-API-06`、`C-OBS-01` | G-T2-05（事件源）；已有 `with_error_hook` | P1 |
| **G-T2-07** | RPC 类型层/服务端/协议 | 流结束/中途错误语义定稿并实现：无效 Push 项是跳过/终止/最终回执（Q-08 工作默认与后续评审）；正常结束/半关闭的最终状态或回执；中途错误如何表达；流开始后不得改写普通响应状态；映射到 `ServeError`/suffix 关闭。涉及线上语义的变更需协议评审 | `R-RESP-02`、`R-STREAM-03`、`R-API-07`、`C-RESP-02`、`C-ERROR-01` | 用户/设计评审决定 Q-08；`SuffixStream`/错误映射 | P1（但 Tier 2 流能力需定稿） |
| **G-T2-08** | 服务端框架/宏 | Call 业务方法的身份/请求上下文注入（O-10）与方法级策略边界：确定业务 trait 方法如何拿到 `AuthIdentity`/请求级信息（不通过线上新增字段）；方法级策略是在解码前不可见（`Call` 单端点）的前提下由 service 级元数据、dispatcher hook 或拆分 service 表达；宏生成形状与 controller 提取器参数随 G-T2-02/03 对齐 | `R-CTX-01`、`R-AUTH-02`、`R-MACRO-02`、`C-STATE-01` | G-T1-01、G-T2-03；O-10 需先评审 | P0（R-CTX-01 的 Call 部分） |
| **G-T2-09** | 应用/可选扩展 | 广播/订阅扩展与 PEBB 适配（可选）：房间/主题→订阅者映射、单一 producer 汇聚 Push、慢读者策略、`Lost`/`Closing` 到流语义映射、reader 生命周期绑定、历史/回放可选。PEBB 只作数据平面候选；未获设计确认前不进入 `mptp_serving` 核心依赖 | `R-API-03`、`R-API-06`、`C-STREAM-01` | G-T2-05；应用房间逻辑；S-PEBB 验证 | 可选/可后置 |
| **G-T2-10** | 应用/可选扩展 | 按身份/端点/资源的限流、配额、并发/流租约（跨连接共享计数、释放、分区）；不把 MQ 当主存；P2 可选 | `R-PERF-01`、`C-OPTIONAL-01` | G-T2-01（身份）、G-T2-05（流租约） | P2 可选 |
| **G-T2-11** | 应用支撑/宿主 | 正式宿主/配置/优雅关闭/诊断边界（若 Tier 1 只做最小示例）：配置注入、启动/停止、后台清理任务、连接/会话诊断、健康检查等；属应用支撑，不能阻塞 Tier 1；是否提供框架级类型需评审 | `R-API-06`、`R-OBS-01`、`#16` Tier 2 边界 | G-T1-03 | P1/P2，应用支撑 |

> 对照：`R-AUTH-01` 的服务端认证/挑战/签发清除核心已有实现，剩余主要是应用层登录/登出
> 端点与 G-T1-02 的 typed 客户端接入；`R-ROUTE-01` 已支持，不重复立项。`R-AUTH-01`/`R-API-01`
> 的“端点端到端”验收依赖 G-T1-01/03 与 Tier 2 中间件接入。

## 5. `R-*` 对比矩阵（T3.1/T3.2）

> 支持度口径：**已支持** = 代码/测试/可复用入口已覆盖需求；**部分支持** = 有机制但不完整
> 或只覆盖部分；**缺失** = 没有框架入口或关键环节；**不适用** = 核心矩阵外/保持可选。
> 证据为当前基线文件/符号/测试或 issue；未验证处已标注。

| `R-*` | `C-*` | ASP.NET Core 对照 | MPTP 现状与证据 | 支持度 | 缺口去向 |
| --- | --- | --- | --- | --- | --- |
| `R-API-01` | `C-PROTO-01/02`、`C-CLIENT-01/02/03`、`C-AUTH-01`、`C-RESP-01`、`C-APP-01` | Cookie 认证、登录/登出端点、401 挑战 | `mptp_serving/src/auth.rs` 提取凭据（Authorization 优先、AuthToken Cookie 次之）、`AuthMiddleware` 写入 `AuthIdentity`（:544-546）、`issue_/clear_auth_token_cookie_header`（:562/:581）；`mptp_client` cookie/凭据/尝试插件有单测与 raw 插件端到端测试；typed 客户端未走插件（#12） | 部分支持 | 认证业务端点属应用层；G-T1-02 typed 客户端；G-T1-03 装配 |
| `R-API-02` | `C-PROTO-01/02`、`C-BIND-03`、`C-RESP-01`、`C-AUTH-03`、`C-RPC-01`、`C-APP-01` | MVC 模型绑定、`IFormFile`、资源授权 | `MptpContext::req_body_async`、`ServingSession` 定长/分块体、`ResponseBuilder` 头、`TrFromRouteParam`；无资源授权、无声明式上传/表单绑定；宏不在 workspace | 部分支持 | G-T1-01 controller 基础；G-T2-01 资源授权；G-T2-02 绑定；应用层上传策略 |
| `R-API-03` | `C-PROTO-03`、`C-TRANSPORT-01/02`、`C-CLIENT-01/02`、`C-RPC-03`、`C-AUTH-04`、`C-STREAM-01/02`、`C-STATE-01`、`C-APP-01` | SignalR/SSE、`Channel`、Hub、历史查询 | `open_pull_async`/`open_push_async`、`SuffixStream`/`RequestSuffixStream`、类型头校验、`TypedJustFlux`/`TypedSlotFlux`；无 fan-out 原语/房间订阅表；无连接级撤销；历史属应用 | 部分支持 | G-T1-04 真实连接流验收；G-T2-05 生命周期；G-T2-09 PEBB/广播可选；房间/历史/fan-out 属应用 |
| `R-API-04` | `C-PROTO-01`、`C-RPC-01/02`、`C-CLIENT-04`、`C-MACRO-01/02/06`、`C-APP-01` | 接口契约、Controller 动作、typed 客户端 | 运行时 `ClientProxy`、`call_endpoint_typed_*`、`RpcServiceInfo`/`RpcDataTypeInfo` 存在；`rpc_svc_macro` 不在 workspace（`Cargo.toml:12`），旧展开使用 `RadixRouter<C,S,R,Global>`/`MptpContext<C,S,R>`/`Arc`（`expand_.rs:93/428/482/534/1245`） | 缺失（端到端） | G-T1-01 宏；G-T1-02 客户端；G-T1-04 验收 |
| `R-API-05` | `C-ROUTE-03`、`C-AUTH-02/03`、`C-PIPE-01`、`C-RESP-01`、`C-HANDLER-01`、`C-MACRO-05`、`C-APP-01` | HEAD/端点元数据、`IAuthorizationService` | 无按路径枚举候选端点/方法/元数据的公开查询面；默认 Head 无入口；405 `Allow` 只是静态并集（`router_.rs` 的 `allowed_is_union_on_405_`）；405/Root 绕过管线（`serve_handler_.rs:103-138`） | 缺失 | G-T2-03 管线/元数据；G-T2-04 自省/默认 Head；G-T2-01 授权；Q-06/Q-07 待决 |
| `R-API-06` | `C-TRANSPORT-02`、`C-STATE-01`、`C-AUTH-04`、`C-STREAM-02`、`C-OBS-01`、`C-APP-01` | HostedService、连接/组生命周期 | #15 提供 `AppServices`/`ConnectionServices`/`RequestState`；`RequestCancel`/`Router::cancel_source` 存在但需手动触发；无连接/会话登记表、关闭事件、撤销级联 | 部分支持 | G-T2-05 生命周期；G-T2-06 观测；房间协调/历史属应用 |
| `R-API-07` | `C-PROTO-01/02`、`C-ROUTE-01`、`C-RESP-01/02`、`C-ERROR-01`、`C-RPC-04`、`C-APP-01` | 状态码、异常处理、405 Allow | `RpcError::status` 映射；认证 401/403+挑战；405 Allow 并集测试；Head/Drop 无体由 smux 强制（`session_.rs` 测试）；pending headers 合并；404 由根 handler 决定；宏错误顺序未验证；流错误语义未定 | 部分支持 | G-T1-01 宏错误映射；G-T2-07 流错误；G-T2-03 405/Root 管线；G-T2-04 默认 Head |
| `R-AUTH-01` | `C-PROTO-02`、`C-AUTH-01`、`C-CLIENT-02/03` | Cookie 认证、挑战/401/403 | 服务端 `AuthMiddleware`/`RequireAuth`/`SyncVerifier`/`apply_challenge_`、`extract_credentials`、签发/清除 helper；`mptp_client` cookie/凭据/尝试测试；typed 客户端未接入插件 | 部分支持 | 服务端核心已有；G-T1-02 typed 客户端；应用层登录/登出端点 |
| `R-AUTH-02` | `C-AUTH-03`、`C-PIPE-01`、`C-MACRO-05` | `[Authorize]`/策略、`IAuthorizationService` | `RequireAuth` 只支持端点条件/scope（`AuthMiddleware`）；无“调用者+操作+资源”资源授权入口；无策略扩展点；身份可用于提取但未供自省复用 | 部分支持 | G-T2-01 资源授权；G-T2-03 元数据关联；G-T2-04 自省 |
| `R-AUTH-03` | `C-AUTH-04`、`C-STREAM-02` | SignalR 连接认证、`CancellationToken`、断开清理 | 流是普通请求，认证中间件可在 handler 前短路；`RequestCancel` 可传入 handler/流；但无流/会话登记与注销/过期/权限变化撤销；连接取消源未自动绑定到 servlet 生命周期 | 部分支持 | G-T2-05 撤销级联；G-T2-07 流错误；G-T2-06 观测 |
| `R-CTX-01` | `C-AUTH-02`、`C-STATE-01`、`C-MACRO-02` | `HttpContext.User`、DI 作用域 | #15 已完成：三类作用域、`AuthMiddleware` 写 `AuthIdentity`、`TrFromRequestParts`（AuthIdentity/App/Conn）；但 `#[rpc(service)]` 业务方法拿不到上下文/身份（O-10 待决策），宏参数提取未实现 | 部分支持 | G-T1-01 宏表面；G-T2-08 O-10；G-T2-02 提取器；不重复计 #15 状态容器 |
| `R-BIND-01` | `C-ROUTE-02`、`C-BIND-01`、`C-MACRO-04` | 路由参数模型绑定 | `RouteParams::get_typed`/`TrFromRouteParam` 有单测（`typed_params_parse_`/`typed_params_invalid_`）；无宏自动绑定、无统一 400；`get`/`get_typed` 是逃生口 | 部分支持 | G-T2-02 宏参数绑定与统一拒绝 |
| `R-BIND-02` | `C-BIND-02`、`C-MACRO-04` | 查询/头/Cookie 模型绑定 | `MptpContext::headers()`/Cookie 解析可手工读取；无声明式头/Cookie/分页绑定；T1.5 Q-02 头承载分页属应用/宏 | 部分支持 | G-T2-02 |
| `R-BIND-03` | `C-BIND-03`、`C-RPC-01` | `IFormFile`、表单/流式上传 | `req_body_async` 与 `ServingSession` 定长/分块读取、`TrBodyCodec` 编解码；无“元数据+二进制” typed 上传绑定、无大小/类型策略框架；宏不在 workspace | 部分支持 | G-T2-02 异步体/上传提取；应用层大小/类型限制 |
| `R-RESP-01` | `C-RESP-01` | `IActionResult`、响应头/Cookie、无体响应 | `ResponseBuilder` 状态/头/无体/定长/分块/后缀；`pending_headers_mut` 收尾合并（`pending_headers_merge_appends_set_cookie_`）；`MptpContext::response`；Head/Drop 无体约束；宏自定义头/状态未验证；默认 Head 缺失 | 部分支持 | G-T1-01 宏响应形状；G-T2-04 默认 Head；G-T2-07 流错误 |
| `R-RESP-02` | `C-RESP-02`、`C-ERROR-01` | SSE/SignalR 流结束/错误 | 回复前缀先写、`SuffixStream` 逐项写、`finish_async` 收尾；`ServeError` 分类；流开始后不能改普通状态；中途错误/结束语义未定义（Q-08） | 部分支持 | G-T2-07 |
| `R-ROUTE-01` | `C-PROTO-04`、`C-ROUTE-01` | Endpoint Routing、405 Allow | `RadixRouter` 路径+方法、子 router、根兜底、同路径多方法、`MethodNotAllowed`、Allow 并集测试、canonical path；装配后只读；每连接由调用者构建 | 已支持 | 无（405/Root 管线可见性见 G-T2-03） |
| `R-PIPE-01` | `C-PIPE-01`、`C-MACRO-05` | 中间件、Endpoint Metadata、过滤器 | `TrMiddleware`/`Pipeline` 洋葱、顺序/短路/后置（`middleware_.rs`）；`EndpointMetadata` 类型化、`with_group_metadata` 继承、`RequireAuth` 消费；宏元数据关联缺失、405/Root 绕过管线、元数据消费检查/默认 Head 复用缺失 | 部分支持 | G-T2-03；G-T2-04；G-T1-01 基础元数据 |
| `R-STREAM-01` | `C-PROTO-03`、`C-TRANSPORT-01/02`、`C-CLIENT-01`、`C-RPC-03`、`C-STREAM-01` | Channel 有界缓冲、SignalR/SSE 背压 | 每请求独立 channel、ring 流控与 `PipeJoin`、`Demand` 复制；慢读者策略/跨连接广播无框架原语；真实连接 typed 流验证不足 | 部分支持 | G-T1-04 验收；G-T2-05 生命周期；G-T2-09 广播/PEBB 可选；慢读者策略属应用 |
| `R-STREAM-02` | `C-TRANSPORT-02`、`C-AUTH-04`、`C-STREAM-02`、`C-CONSTRAINT-01` | 连接生命周期、`CancellationToken`、HostedService | `RequestCancel`/`Router::cancel_source`；每请求状态生命周期；但无自动连接关闭→router 取消源绑定、无会话/流登记与撤销清理、长流寿命策略无框架入口 | 部分支持 | G-T2-05；G-T2-07；G-T2-06 |
| `R-STREAM-03` | `C-RESP-02`、`C-ERROR-01` | SignalR 流完成/异常、SSE 错误事件 | `SuffixStream::finish_async`/`ServeError` 可表达关闭/错误类别；流开始后不能改状态；无效 Push 项、最终回执、双向结束语义未定义（Q-08） | 部分支持/待验证 | G-T2-07 |
| `R-CLIENT-01` | `C-CLIENT-01/04`、`C-RPC-02/04` | HTTP 客户端等价调用 | `call_endpoint_async`/`call_endpoint_typed_*`/`call_endpoint_no_body_async`、`mptp_msging` 七种方法糖；`ClientProxy` 存在；Call marker/controller 代理生成缺失；typed 未接入插件客户端；缺真实连接五方法覆盖 | 部分支持 | G-T1-01；G-T1-02；G-T1-04 |
| `R-CLIENT-02` | `C-CLIENT-01`、`C-TRANSPORT-01`、`C-RPC-03` | SignalR/SSE 客户端流 | `open_pull_async`/`open_push_async` 写类型头并校验响应；`TypedJustFlux`/`TypedSlotFlux` 有内存单测；无真实连接集成、并发流/取消覆盖；未走插件生命周期 | 部分支持 | G-T1-02；G-T1-04；G-T2-05 生命周期 |
| `R-CLIENT-03` | `C-PROTO-02`、`C-CLIENT-02/03/04`、`C-RPC-04` | 浏览器 Cookie/挑战/重试 | `PluggableMptpClient` 已有 Cookie/凭据/401 有限重试、预算/singleflight、流不重试测试；但 `ClientProxy` 仍持 `&MptpClient`（`proxy_.rs:54-60`），typed 走旧 `ClientPolicy`（#12） | 部分支持 | G-T1-02（#12） |
| `R-MACRO-01` | `C-MACRO-01`、`C-RPC-01` | C# 接口/特性 + DTO 契约 | 目标形状见 `DESIGN_BLUEPRINT`；`rpc_svc_macro` 不在 workspace（`Cargo.toml:12`），旧展开含 `RadixRouter<C,S,R,...>`/`MptpContext<C,S,R>`；无法验证生成物 | 缺失（待重写） | G-T1-01 |
| `R-MACRO-02` | `C-MACRO-02`、`C-STATE-01` | Controller/action 分派 | `rpc_core_v1::serving` 有 `decode_body_async`/`write_typed_value_async`/`TrReplyError`；旧 `impl_of` 展开基于 S/R/Arc（`expand_.rs:1245`）；目标 dispatcher/`install_into` 未构建 | 缺失（待重写） | G-T1-01；身份注入 G-T2-08 |
| `R-MACRO-03` | `C-MACRO-03/04`、`C-BIND-01/02`、`C-RESP-02` | 特性路由 Controller、GET/POST/DELETE、流式响应 | 目标 controller 支持 View/Post/Drop/Head/Pull；旧宏不在 workspace、基于旧形状；默认 Head 未实现；Push 允许手写；手写端点示例存在 | 缺失（待重写） | G-T1-01 基础 controller/Pull；G-T2-02 绑定；G-T2-04 默认 Head |
| `R-MACRO-04` | `C-HANDLER-01` | Minimal API/自定义 endpoint | `TrEndpointHandler`/`TrEndpointHandlerBumpExt`、`Endpoint`、`with_metadata`、手写示例 `mptp_serving/examples/im_session.rs`；与宏端点混挂未验证（宏不可构建） | 部分支持 | G-T1-04 混挂验收；服务端逃生口已具备 |
| `R-MACRO-05` | `C-MACRO-06`、`C-CLIENT-04` | 接口客户端/生成式契约 | `ClientProxy`、`call_endpoint_typed_*` 已有；协议端生成代理缺失；跨 crate 可用性未验证；#12 目标形状未定 | 缺失（待重写） | G-T1-01；G-T1-02 |
| `R-MACRO-06` | `C-MACRO-07`、`C-CONSTRAINT-01` | C# 源生成器（仅作分离对照） | 旧宏生成 `std::sync::Arc`/`Global`；`DESIGN_BLUEPRINT` 目标要求优先 `mm_ptr::Shared`、allocator/no_std；无测试验证 | 待验证/缺失 | G-T1-01 生成约束；G-T1-04 |
| `R-CONSTRAINT-01` | `C-CONSTRAINT-01`、`C-MACRO-07` | .NET `CancellationToken` 对照 | 公共异步入口普遍 `gen_may_cancel_future`/`may_cancel_with`；allocator 泛型/no_std 广泛；但宏生成物旧、缺系统取消/关闭路径验收 | 部分支持 | G-T1-01/02 保持约束；G-T2-05 取消传播；G-T1-04 验收 |
| `R-OBS-01` | `C-OBS-01` | 日志/指标/追踪/健康检查 | 仅 `RadixRouter::with_error_hook` 与 `ServeError`；无结构化事件/日志/metrics/tracing 扩展点；清理/广播/丢弃不可观测 | 部分支持 | G-T2-06；依赖 G-T2-05 |
| `R-PERF-01` | `C-OPTIONAL-01` | RateLimiter/并发租约 | 无按身份共享计数/租约；中间件可手写但无框架入口；P2 可选 | 缺失（可选） | G-T2-10（可选） |
| `R-PLATFORM-01` | `C-OPTIONAL-02` | 外部 MQ/集群 | 核心不依赖外部 broker；PEBB 只是候选；内存路径可运行 | 不适用（核心矩阵） | 保持可选附录；G-T2-09 仅候选 |

## 6. PEBB 候选评估记录（本轮更新）

- **基线更新**：上一轮基线校准记录为 `feat/pebb` HEAD `372d656`；本轮只读核对
  `buffex.rs` 当前 `main` HEAD `8c4be90`（含 `feat/pebb-hib-codec` 等合入），工作区干净；
  issue [#3](https://github.com/ljsnogard/buffex.rs/issues/3) 仍 OPEN，最近更新
  2026-12-22。PEBB 仍在演进，不能视为稳定核心 API。
- **能力/定位（沿用上一轮校准）**：单生产者/多读者、页淘汰与可选 hibernator、有界页、
  `Lost`/`Closing`/`Drained`、`T: Clone`、`no_std` + allocator 泛型；是房间/主题广播的
  **数据平面候选**，不是完整订阅/鉴权/协议方案。
- **放置结论（候选）**：优先放在应用共享服务或可选扩展 crate；不直接作为
  `mptp_serving` 核心依赖。若未来重命名为通用广播契约，应先定义与 PEBB 解耦的接口再考虑。
- **风险**：单生产者硬约束（多个 Push 输入需汇聚到一个 producer）、慢读者 `Lost` 不能当
  EOF、hibernator 引入水位/持久化/延迟问题、`T: Clone` 与消息边界/类型头的取舍、reader
  生命周期与 `ServingSession`/会话撤销的绑定、协议错误表达。
- **本轮 spike**：**未执行**。S-PEBB-1（单房间 N Pull 读者）、S-PEBB-2（与独立有界队列
  端到端对比）、S-PEBB-3（hibernator 历史）保持待验证；建议在 Tier 2 广播/订阅设计与
  G-T2-05 生命周期契约明确后再做，避免在未定 API 下把 spike 结果误当设计。
- **阻塞关系**：PEBB 不是 Tier 1 阻塞项；在 Tier 2 归入可选 G-T2-09，不阻塞 RPC + 中间件
  核心能力。

## 7. 待验证项与开放问题

1. **`ClientProxy`/typed 客户端目标形状**（#12）：是否泛型/持有 `PluggableMptpClient`、如何
   暴露 `PolicyCallOutcome`/最终挑战、宏如何声明 Call 的可重放性；这直接决定 G-T1-01 的
   客户端代理生成。
2. **最小装配入口的公共 API 形态**：是提供 `App`/`Host` 公共类型，还是先提供装配 helper +
   示例/测试辅助？任何公开 API 增改需用户确认（G-T1-03）。
3. **O-10**：`#[rpc(service)]` 业务方法如何注入 `AuthIdentity`/请求上下文，方法级策略在
   Call 单端点解码前不可见时如何表达（service 级元数据、dispatcher hook 或拆分 service）；
   不得新增线上参数（G-T2-08）。
4. **默认 `Head` 与自省**：专用结构化响应头的头键/schema（Q-06）、静态与资源级自省的边界
   （Q-07）、405/Root 是否/如何进入管线、Allow 并集与自省结果的关系（G-T2-04/G-T2-03）。
5. **流结束/错误语义**（Q-08）：无效 Push 项、最终回执、中途错误、半关闭；是否需要改协议
   或只在现有 suffix 语义内表达（G-T2-07）。
6. **资源授权 API**：trait/服务/中间件的具体形态，资源标识来源（路径参数/体/应用加载），
   授权结果如何供自省复用（G-T2-01/G-T2-02）。
7. **生命周期与撤销接口**：撤销事件来源（应用认证存储/会话存储）、连接/会话登记表归属、
   长流独立寿命/空闲策略、连接级取消源与 servlet 的接线（G-T2-05）。
8. **PEBB 放置与是否 spike**：应用共享服务还是可选扩展 crate；是否执行 S-PEBB-1/2/3；
   是否作为广播契约的默认实现（均待评审）。
9. **实现 issue 拆分**：建议由用户确认后拆分（当前不创建）：
   - 复用 `#12`（G-T1-02）；
   - 新建“重写 `rpc_svc_macro` 对齐 #15 并支持 Call/controller/代理”（G-T1-01）；
   - 新建“最小应用装配/运行入口 + 真实连接最小 RPC 验收”（G-T1-03/04）；
   - 新建 Tier 2 工作包：资源授权、声明式绑定、元数据/管线、自省/默认 Head、流撤销、
     可观测、流错误语义、O-10；PEBB/广播单列可选。
10. **文档同步**：`DESIGN_BLUEPRINT` 与服务端 README 仍有旧 `S`/`R` 形状描述（本轮只记录
    不改），宏重写前需要一次文档同步或明确以免误导实现。

## 8. 验证记录（本轮只读/测试，未改 Rust 代码）

- `git status`：干净；`HEAD e8c1c2e`，分支 `feat/asp.netcore-demo`；
  `git diff 222addd..HEAD` 仅 dev-notes 文档提交。
- `cargo test -p mptp_serving -p rpc_core_v1`：通过（exit 0；含 doc tests）。
- `cargo test -p mptp_client -p mptp_msging -p mptp_smux`：通过（exit 0；含 doc tests）。
- `cargo check --manifest-path crates/rpc_svc_macro/Cargo.toml --tests`：失败，原因是该 crate
  不在 workspace 且未被 exclude（“current package believes it's in a workspace when it's
  not”）；因此其当前生成代码无法在本工作区直接编译验证，与“旧形状待重写”一致。
- 未运行 PEBB spike；未改 `buffex.rs`；未修改 `rpc_svc_macro`、Rust 公共 API 或实现。
- issue 状态核对：#12、#14、#15、#16 均 OPEN；#11 已关闭；#15/#14 已实现待验收。

## 9. 关联 issue 与产出

- 跟踪 issue：[#16 步骤 3 路线：优先跑通 RPC 功能，再跑通 RPC + 中间件](https://github.com/ljsnogard/mptp_rpc/issues/16)
  （Tier 1 矩阵、Tier 2 计划、G-* 候选、PEBB 记录与待确认项已回填
  [评论 1](https://github.com/ljsnogard/mptp_rpc/issues/16#issuecomment-7961052629) 与
  [评论 2](https://github.com/ljsnogard/mptp_rpc/issues/16#issuecomment-7961054598)；验收清单
  前五项已勾选，最后一项待用户评审）；
- 基线校准：[`2026-12-22-1308-rpc-framework-baseline-calibration.md`](2026-12-22-1308-rpc-framework-baseline-calibration.md)；
- 步骤 3 子计划：[`2026-12-19-0936-rpc-framework-gap-plan.md`](2026-12-19-0936-rpc-framework-gap-plan.md)；
- 需求/能力：`R-*` 见 [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)，
  `C-*` 见 [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)；
- 上轮交接提示词：[`2026-12-23-0115-rpc-framework-next-session.md`](2026-12-23-0115-rpc-framework-next-session.md)。
