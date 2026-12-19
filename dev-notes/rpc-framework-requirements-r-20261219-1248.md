# RPC 框架正式需求清单（T1.3，R-*）

> 状态：**草案 v0.1（2026-12-19，未定稿）**。这是 T1.3 的产出，供 T1.4 推导框架能力清单、
> 步骤 2 的 ASP.NET Core 对照和步骤 3 的缺口对比使用；**不是最终设计，也不评估现有代码
> 是否已满足**。
>
> 输入：
> - [`rpc-framework-requirements-20261219-1006.md`](rpc-framework-requirements-20261219-1006.md)
>   （T1.1 `B-*` 与 T1.2 `S-*`）；
> - [`rpc-framework-pattern-model-20261219-1215.md`](rpc-framework-pattern-model-20261219-1215.md)
>   （重复模式、分层组件模型、消息日志/服务端自组织分析）；
> - [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)。
> - 基线：`mptp_rpc` commit `649c3e7`。
> - T1.4 能力清单见
>   [`rpc-framework-capabilities-20261219-1315.md`](rpc-framework-capabilities-20261219-1315.md)。
>
> 说明：
> - 本文把 T1.2 的**直接聊天室需求**、`DESIGN_BLUEPRINT` 的**框架契约需求**，以及模式报告
>   中提出的**隐含/深层服务端自组织基础设施需求**合并为 `R-*`。
> - 命名遵循分层原则：通用基础设施使用 `TopicLog`/`ResourceDirectory`/`LifecycleCoordinator`
>   等名称；`RoomDirectory`/`RoomManager`/`RoomChannel` 等仅作为应用特化示例。
> - 每条 `R-*` 的“层/类型”使用 L0–L4（见模式报告）和“通用基础设施 / 应用特化 / 框架契约”
>   标记；MPTP 语义与 ASP.NET Core 对照只写需求侧观察点，不提前断言现状能力。
> - 优先级：`P0` = 目标应用/框架基线必须有；`P1` = 应当有；`P2` = 候选/后期。
> - 仍未闭合的 `S-Q-*` 不阻塞需求登记，但在对应 R 下标注“待确认”；T1.4 应把它们作为需要
>   能力评估/设计决策的点。

## 1. 类别与层次总览

| 类别 | ID 范围 | 主要内容 | 层次/性质 |
| --- | --- | --- | --- |
| `R-API` | `R-API-01`–`R-API-09` | 聊天室/表情包/认证等直接面向客户端的操作语义 | L1；应用特化（用于验证框架） |
| `R-AUTH` | `R-AUTH-01`–`R-AUTH-04` | 认证、会话、挑战、调用者相关授权、流建立/撤销 | L1/L3；通用能力 + 应用策略 |
| `R-STREAM` | `R-STREAM-01`–`R-STREAM-05` | 每条流的背压、方向、所有权、慢消费者、错误 | L2；通用基础设施 |
| `R-LOG` | `R-LOG-01`–`R-LOG-05` | 消息日志/topic、发布订阅、游标、历史、保留、Kafka 类抽象边界 | L2；通用基础设施 |
| `R-CONTROL` | `R-CONTROL-01`–`R-CONTROL-09` | 会话/连接/流/资源目录、生命周期、控制事件、配额、观测、后端适配 | L3/L4；服务端自组织/通用基础设施 |
| `R-POLICY` | `R-POLICY-01`–`R-POLICY-05` | 中间件顺序、端点/资源授权、超时、错误、限流/缓存等横切策略 | L1/L3；通用框架能力 |
| `R-CONTRACT` | `R-CONTRACT-01`–`R-CONTRACT-14` | 三方 crate、宏、Call/controller、router、中间件、客户端、类型化流、生成约束 | L0/L1/L4；框架契约（来自 `B-*`） |

> 通用基础设施需求（`R-STREAM`、`R-LOG`、`R-CONTROL` 的大部分、`R-POLICY`、`R-CONTRACT`）
> 不应被 `Room*` 命名或聊天业务类型绑定；`R-API` 是应用层如何组合这些通用能力的一个
> 验证场景。

## 2. 直接应用需求（`R-API`）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-API-01` | 注册、登录、登出使用**简单请求**（controller 的 `Post`/`Drop`），不走 `Call` 双向流；登录成功设置 Cookie，失败 401 + 挑战；重复/非法输入 400；不自动登录（注册与登录分开）；登出使用 `Drop /auth/session` | L1 / 应用特化 | `S-OP-01/02/03`、`S-Q-10/11`、`S-E2E-03` | MPTP：`Post /auth/register`、`Post /auth/login`、`Drop /auth/session`；Cookie/AuthChallenge 承载凭据与挑战。ASP.NET Core：Controller + Cookie 认证；登录/登出绕过认证重试 | P0 |
| `R-API-02` | 匿名可列举房间并读取房间元数据；**登录用户可创建房间**（`Post /rooms`）；房间创建者/参与者/可见性细节按 `S-Q-12` 确认 | L1 / 应用特化 | `S-OP-04/09`、`S-Q-01` | MPTP：`View /rooms`、`Post /rooms`。ASP.NET Core：Controller + 端点授权 | P0 |
| `R-API-03` | 表情包：匿名可 `View` 列表与下载内容；上传 `Post /emoticons` 必须登录；删除 `Drop /emoticons/{id}` 仅所有者（可选，用于覆盖 403）；不存在 404；服务端大小/类型限制为实现决定 | L1 / 应用特化 | `S-OP-05/06/07/08`、`S-Q-06/09` | MPTP：`View /emoticons`、`View /emoticons/{id}/content`、`Post /emoticons`、`Drop /emoticons/{id}`。ASP.NET Core：Controller/模型绑定/`IFormFile` 对照 | P0（删除为 P1 验证项） |
| `R-API-04` | 订阅与发送是**不同流/不同资源**：房间公共消息流 `Pull /rooms/{id}/events` 由服务端组装，每个订阅者有独立 `Pull` 流；用户发送是个人 `Push /rooms/{id}/messages` 流；一条流只承载一个 `Pull` 或一个 `Push`；用户可同时订阅多个房间；服务端不接受向他人流写入 | L1/L2 / 应用特化 + 通用语义 | `S-OP-11/12`、`S-Q-08`、T1.2 §3.6.4 | MPTP：`Pull` 回复 suffix 流与 `Push` 请求 suffix 流分离；公共逻辑流由服务端 fan-out 到各订阅流。ASP.NET Core：SignalR/Hub 分组与逐点流对照 | P0 |
| `R-API-05` | `Push` 发送消息：发送者身份取自已认证会话（忽略客户端自报）；服务端校验消息并分配 `seq`/时间；已接受消息写入内存“数据库”，再广播给房间 `Pull` 订阅者；发送者若订阅该房间则通过自己的 `Pull` 流看到回显；`Push` 流本身不承担公共回显；流关闭不回滚已接受消息；并发发送者按服务端接受顺序排序 | L1/L2 / 应用特化 | `S-OP-12`、`S-Q-03/05/09` | MPTP：`Push` 请求 suffix 流 → 服务端接受 → `TopicLog` 追加/广播。ASP.NET Core：客户端到服务端流 / `ChannelReader<T>` 对照 | P0 |
| `R-API-06` | 晚加入者/历史查询使用 `View`（或 HTTP GET 类）访问与 `Pull` **同一 resource** `/rooms/{id}/events`，分段读取历史；访问限制与对应 `Pull` 一致或按最终规则；分页参数如何进入请求待 `S-Q-13` | L1/L2 / 应用特化 | `S-OP-10`、`S-Q-02`、`S-E2E-07` | MPTP：同一资源上 `View` 与 `Pull` 共存。ASP.NET Core：GET 分页 API 与 SSE/SignalR 实时流的同 resource 组织 | P0（参数机制待定） |
| `R-API-07` | 状态与错误语义：`400 Bad Request`（参数错误、重复/冲突、过大、类型不支持等）；`401`（未认证 + 挑战）；`403`（已认证但无权限）；`404`；`405`；登录失败 401；流建立后的错误使用独立的流语义 | L1/L3 / 通用 + 应用映射 | T1.2 §3.8、`S-Q-10`、`S-OP-03/07/08` | MPTP：现有 `Status` 语义；不要求新增 409/413/415 标准状态。ASP.NET Core：状态码/挑战/异常处理对照 | P0 |
| `R-API-08` | MPTP 不为消息长度设协议上限，长内容可分 chunk 上传；服务端存储/HTTP/实现的大小上限由实现自行决定，不作为协议层固定限制 | L0/L1 / 应用策略 | `S-Q-09` | MPTP：分块体/分块上传；应用层限制可配置。ASP.NET Core：请求大小/上传限制作为实现对照 | P1 |
| `R-API-09` | 房间生命周期：登录用户创建房间；**最后一个聊天参与者离开房间或断线后自动关闭**；参与者定义（连接/订阅/用户）、创建者角色、关闭时历史保留/删除按 `S-Q-12` 确认；关闭与清理可观察、无悬挂订阅/缓冲 | L1/L3 / 应用特化 + 生命周期机制 | `S-OP-09`、`S-Q-01/12`、`S-E2E-04/09` | MPTP：房间作为应用资源，生命周期由服务端控制。ASP.NET Core：Hub/连接断开检测与后台清理对照 | P0（细节待 `S-Q-12`） |

## 3. 认证、会话与授权（`R-AUTH`）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-AUTH-01` | Cookie/会话认证与挑战：未携带/无效/过期凭据返回 401 + 结构化 `AuthChallenge`；有效但权限不足返回 403；Cookie 通过 `Set-Cookie` 设置/清除；登录失败与未认证语义一致；登录/登出端点不触发认证重试循环 | L1/L3 / 通用基础设施 + 应用策略 | `S-OP-01/02/03`、`S-Q-07`、既有认证挑战讨论 | MPTP：Cookie 结构、AuthChallenge、401/403；ASP.NET Core：Cookie 认证、Authentication/Authorization 中间件、挑战处理 | P0 |
| `R-AUTH-02` | `Drop /auth/session` 的调用者权限：未登录 401；普通登录用户只能删除自己的 session；管理员可删除任意 session；普通用户删除他人 session 返回 403；需要按“调用者 + 操作 + 资源”做资源级授权，而非在业务 handler 中堆角色分支；管理员目标 session 的寻址方式待 `S-Q-14` | L1/L3 / 应用策略 + 通用授权 | `S-OP-03`、`S-Q-14`、`S-OBS-01`、模式报告 §6 | MPTP：`Drop /auth/session`；ASP.NET Core：端点授权 + `IAuthorizationService`/资源授权 handler 对照 | P0（寻址方式待定） |
| `R-AUTH-03` | 流建立前认证：未认证/无效凭据在建立流前返回 401 + 挑战，不进入 suffix 流；流建立时绑定会话/用户身份；注销、令牌过期或权限变化立即终止对应现有流；连接断开时清理其流 | L1/L3 / 通用基础设施 | `S-Q-07`、`S-Q-08`、`S-OBS-03`、T1.2 §3.5/§3.6 | MPTP：流建立前认证短路；流与会话/连接关联的撤销。ASP.NET Core：认证中间件 + Hub 连接生命周期/撤销对照 | P0 |
| `R-AUTH-04` | 端点级授权与资源级授权分离：端点声明粗粒度策略（必须登录/角色/scope等）；资源加载后以 `Caller + Operation + Resource` 判定（本人/管理员/所有者/房间成员等）；业务 handler 只处理业务；允许规则扩展（表情包、会话、未来私有房间） | L1/L3 / 通用基础设施 | `S-OBS-01`、模式报告 §6、`S-Q-06` | MPTP：`ResourceAuthorizer` 与端点元数据/中间件组合；ASP.NET Core：资源级授权 handler + 授权服务对照 | P0 |

## 4. 流语义与背压（`R-STREAM`）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-STREAM-01` | 每条流的方向边缘是独立有界缓冲（SPSC 语义的 `StreamPipe`/ring），支持背压、取消、关闭和错误状态；一条流只承载一个 `Pull` 或一个 `Push`；不使用共享有界队列/MPMC 作为广播结构；有界容量与取消/清理必须可观察 | L2 / 通用基础设施 | `S-Q-08`、模式报告 §4 | MPTP：suffix 流/请求体/分块流的流控；ASP.NET Core：SignalR 流与 bounded channel 对照 | P0 |
| `R-STREAM-02` | 客户端向服务端 `Push` 使用类似 `buffex.rs` 的 ring 与 backpressure；客户端写满时等待/背压传播；服务端不得无限缓存或无条件读空；`Push` 输入处理与背压可测试 | L2 / 通用基础设施 | `S-Q-04`、`S-Q-09`、模式报告 §4.3 | MPTP：请求 suffix 流/ring 背压；ASP.NET Core：客户端到服务端流/请求体的背压对照 | P0 |
| `R-STREAM-03` | 房间公共 `Pull` 由一个逻辑 topic 日志 fan-out 到每个订阅者自己的 `Pull` 流；每个订阅者有独立游标/`StreamPipe`；慢订阅者不得阻塞日志写入者或其他订阅者；慢消费者策略（等待/丢弃/断开/重同步）作为可配置策略，具体策略待 `S-Q-16` | L2 / 通用基础设施 | `S-OP-11`、`S-Q-16`、`S-E2E-06`、模式报告 §4.2 | MPTP：公共逻辑流由服务端组装、逐订阅流写入；ASP.NET Core：SignalR 点对点流/分组广播对照，不能依赖框架内建端到端背压 | P0（策略待 `S-Q-16`） |
| `R-STREAM-04` | 流的登记与生命周期：每条流记录类型（Pull/Push）、所有者（会话/连接/用户）和取消状态；流结束、取消、连接断开、会话撤销时必须反登记并清理缓冲区/订阅，不能遗留悬挂流或订阅 | L2/L3 / 通用基础设施 | `S-OP-13/14`、`S-Q-07/08`、`S-E2E-09/10`、模式报告 §5 | MPTP：流关闭/取消与连接清理；ASP.NET Core：SignalR 连接/流取消与 `CancellationToken` 对照 | P0 |
| `R-STREAM-05` | 流建立后的错误/结束语义必须定义：无效 `Push` 项是跳过、终止流还是通过回复流报告；`Push` 流结束/半关闭是否需要最终状态/回执；流中途错误如何向对端表达；待 `S-Q-16`/`S-Q-17` 确认 | L2 / 通用基础设施 | `S-Q-04/16/17`、模式报告 §4.4 | MPTP：suffix 流错误/关闭语义；ASP.NET Core：流内异常/结束状态对照 | P1（待确认） |

## 5. 消息日志、广播与历史（`R-LOG`）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-LOG-01` | 通用消息日志/topic 抽象：命名 topic、按顺序追加、`seq`/offset、按范围读取/历史、保留策略、订阅游标、通知/等待、取消/关闭、可插拔后端；不绑定聊天室；基础设施命名不使用 `Room*` | L2 / 通用基础设施 | 模式报告 §4、§3.3；`S-Q-05` | MPTP：不暴露 topic 概念，服务器内部使用；ASP.NET Core/Kafka：log/topic/offset/retention 对照 | P0 |
| `R-LOG-02` | 发布者与订阅者解耦：多个生产者（用户 `Push` 接受）向 topic 写记录，多个订阅者各自按游标消费；发布不直接调用订阅者；每个订阅者读到全部消息（不是竞争消费/group 分摊）；不共享同一条 MPTP 流 | L2 / 通用基础设施 | `S-OP-11/12`、`S-Q-08`、模式报告 §4.1/§4.5 | MPTP：服务端内部发布订阅；ASP.NET Core：SignalR 分组广播/`Channel` 对照；Kafka：topic 多生产者多订阅者对照 | P0 |
| `R-LOG-03` | 实时与历史同源：接受的消息写入存储/日志，再由 `Pull` 流发送；`View` 历史与 `Pull` 实时读取同一 `TopicLog`，共享 `seq` 顺序；不在两处维护两份顺序；流关闭不回滚已接受消息 | L2 / 通用基础设施 | `S-Q-02/05`、`S-E2E-06/07`、模式报告 §4.4 | MPTP：同 resource 的 `View`/`Pull`；ASP.NET Core：GET 历史与实时流对照；Kafka：log offset 对照 | P0 |
| `R-LOG-04` | 日志保留与慢订阅者：保留策略（时间/大小/历史长度）可配置；订阅者游标落后超过保留范围时的 gap/重同步/断开策略必须明确；慢订阅者不影响其他订阅者；具体策略待 `S-Q-16`，历史保留细节与 `S-Q-12` 相关 | L2 / 通用基础设施 | `S-Q-16`、模式报告 §4.2 | MPTP：服务端日志/保留；ASP.NET Core/Kafka：retention 对照 | P1（策略待定） |
| `R-LOG-05` | Kafka 类抽象的边界：服务端可抽象 message log/topic + 可插拔后端（内存优先、Kafka 等可选适配），但 protocol 层不暴露 partition/replication/consumer group/broker 概念；当前不要求实现完整 Kafka 兼容层、集群或 consumer group | L2/L4 / 通用基础设施 | 模式报告 §4.5、`S-Q-05`、`S-Q-09` | MPTP：协议独立于 broker；ASP.NET Core 无直接对应；Kafka：借鉴 log/topic/offset/retention/解耦，排除分布式特性 | P1 |

## 6. 服务端自组织/控制面（`R-CONTROL`，隐含深层需求）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-CONTROL-01` | 跨连接客户端注册表：`SessionRegistry`、`ConnectionRegistry`、`StreamRegistry`（或组合服务）维护 `Session → Connection → Stream` 关系；流建立时登记所有者/类型，连接/会话撤销时级联关闭；身份是跨请求/跨连接管理的锚点 | L3 / 通用基础设施 | 模式报告 §5、`S-Q-07/08/15`、`S-OBS-03` | MPTP：连接/会话之上的共享服务端状态；ASP.NET Core：SignalR 连接/用户/组管理与应用层注册表对照（组不是安全边界） | P0 |
| `R-CONTROL-02` | 通用资源/topic 目录：`ResourceDirectory`/`TopicRegistry` 支持按名字/标识创建、查找、关闭资源或 topic 句柄；应用的 `RoomDirectory` 只是其特化（room_id → 房间/topic）；目录不得把 demo 名称固化为框架 API | L3 / 通用基础设施 | 模式报告 §3.3、`S-Q-01`、`S-OP-09/12` | MPTP：服务端内部资源定位；ASP.NET Core：路由之外的资源解析/DI 服务对照 | P0 |
| `R-CONTROL-03` | 受参与者/引用约束的生命周期协调：`LifecycleCoordinator`/`ParticipantTracker` 维护参与者集合、引用计数、关闭事件；应用策略（如“房间最后参与者离开/断线则关闭”）订阅并执行；参与者定义/关闭时历史处理待 `S-Q-12` | L3 / 通用基础设施 + 应用策略 | `S-OP-09`、`S-Q-01/12`、`S-E2E-04/09`、模式报告 §3/§5 | MPTP：资源生命周期/清理；ASP.NET Core：Hosted Service/连接断开/后台清理对照 | P0（细节待 `S-Q-12`） |
| `R-CONTROL-04` | 组件间控制事件：会话撤销、资源关闭、流关闭、参与者变化等以类型化事件/通知发布；相关组件订阅并级联处理；组件间不靠轮询或隐式共享可变状态；事件必须有界/可取消/可清理 | L3 / 通用基础设施 | 模式报告 §3.4、`S-Q-07`、`S-OBS-03` | MPTP：服务端内部事件/撤销传播；ASP.NET Core：Signaling/取消/连接生命周期对照 | P0 |
| `R-CONTROL-05` | 按身份聚合的配额/限制：`QuotaManager`/`LimitRegistry` 支持按用户/会话/房间/流统计连接数、流数、订阅数、消息速率等；跨连接共享计数；请求结束/流关闭释放租约；认证要先于按身份分区的限制 | L3 / 通用基础设施 | 模式报告 §5.3、`S-Q-08/15`、`S-OBS-01` | MPTP：连接/流/消息限额；ASP.NET Core：RateLimiter 按身份分区、并发限制对照；具体限额项为扩展候选 | P1 |
| `R-CONTROL-06` | 组件间通信契约：请求路径使用请求上下文内的直接调用（resolver/authorizer/handler）；数据路径通过 `Publisher → TopicLog → Subscriber/Cursor` 解耦；控制路径通过事件/通知；handler 不得直接操作订阅者队列；具体实现可通过 trait/接口与装配期组合 | L2/L3 / 通用基础设施 | 模式报告 §3.4、T1.2 §3.6 | MPTP：服务端内部消息/控制路由；ASP.NET Core：中间件/DI/后台服务协作对照 | P0 |
| `R-CONTROL-07` | 重复订阅/多连接管理：服务端通过 Cookie/会话认证订阅者身份，并按身份组织重复订阅（拒绝/合并/去重 fan-out 等策略待 `S-Q-15`）；同一用户多标签页/多连接的处理可预测 | L3 / 应用策略 + 通用机制 | `S-Q-08`、`S-Q-15`、T1.2 §3.6.4、模式报告 §5.4 | MPTP：按身份管理订阅；ASP.NET Core：SignalR 用户多连接/组管理对照（组不是安全边界） | P0（策略待 `S-Q-15`） |
| `R-CONTROL-08` | 可观测性：至少为连接、会话建立/撤销、流建立/结束、订阅加入/离开、消息接受、广播、丢弃/断开/背压、资源创建/关闭提供事件；支持日志/指标/追踪/健康检查的扩展点；不得泄漏凭据 | L3 / 通用基础设施 | 模式报告 §7、T1.2 §3.9、`S-OBS-03` | MPTP：服务端生命周期观测；ASP.NET Core：HTTP logging/health checks/日志指标对照 | P1 |
| `R-CONTROL-09` | 可插拔后端/适配器：`TopicLog`/消息日志、会话/凭据存储、表情包内容、传输各有 trait/接口；默认内存实现供 demo/测试，Kafka 等可作为外部适配器；组件不直接依赖具体 broker | L4 / 通用基础设施 | 模式报告 §3/§4.5、Kafka 分析 | MPTP：协议独立于具体存储/消息队列；ASP.NET Core：Services/DI/存储抽象对照 | P1 |

## 7. 策略与中间件（`R-POLICY`）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-POLICY-01` | 请求管线有稳定顺序和短路：路由/端点元数据 → 认证 → 端点授权 → 资源解析 → 资源授权 → 限制/超时 → handler；错误边界与收尾统一；顺序成为框架不变量而非每个 handler 自写 | L1/L3 / 通用框架 | 模式报告 §7.2、`S-OBS-01`、`S-Q-10` | MPTP：`TrMiddleware`/`Pipeline` 与端点元数据；ASP.NET Core：中间件顺序/短路/异常处理对照 | P0 |
| `R-POLICY-02` | 超时区分：普通请求使用 deadline/请求超时；长流使用独立的流空闲超时、最大寿命与背压策略；不能把普通请求超时套在长订阅/推送流上 | L1/L3 / 通用框架 | 模式报告 §5.3/§7、ASP.NET Core Request Timeouts 对照 | MPTP：请求取消与流取消区分；ASP.NET Core：`UseRequestTimeouts` 与 WebSocket/流的差异对照 | P0 |
| `R-POLICY-03` | 限流/配额策略：可选按用户/会话/端点/资源的限流、并发限制、流/连接数限制；与按身份聚合的 `QuotaManager` 协同；具体限制项/数值为后续策略，不改变最小场景核心语义 | L1/L3 / 通用框架（扩展） | 模式报告 §5.3/§7、`S-Q-15` | MPTP：端点/连接策略；ASP.NET Core：RateLimiter 分区/并发限制对照 | P1 |
| `R-POLICY-04` | 统一错误/状态边界：请求阶段的 400/401/403/404/405 与挑战语义一致；流建立后错误走流关闭/流错误语义，不能依赖改响应状态码；错误日志/事件不泄漏凭据 | L1/L3 / 通用框架 | T1.2 §3.8、`S-Q-10`、模式报告 §7 | MPTP：状态映射/挑战/流错误；ASP.NET Core：ExceptionHandler/StatusCodePages 与流开始后限制对照 | P0 |
| `R-POLICY-05` | 可选缓存/压缩/静态内容服务：对 `View` 的公开列表/表情包下载可考虑缓存/压缩/静态内容语义，但不作用于实时流和认证敏感内容；属于后期优化候选 | L1/L3 / 通用框架（扩展） | 模式报告 §7（Response/Output Caching、Static Files、Compression） | MPTP：可选资源响应优化；ASP.NET Core：缓存/压缩/静态文件中间件对照 | P2 |

## 8. RPC 框架契约与宏（`R-CONTRACT`，主要来自 `B-*`）

| ID | 需求与验收要点 | 层/类型 | 来源 | MPTP 语义 / ASP.NET Core 对照 | 优先级 |
| --- | --- | --- | --- | --- | --- |
| `R-CONTRACT-01` | 三方 crate 分工：协议端只写两端契约（DTO、service trait、marker、非 Call 路径常量、类型头元信息、错误映射），不依赖传输/服务端框架；客户端/服务端各自依赖所需 crate | L0/L4 / 框架契约 | `B-ARCH-01` | MPTP：协议端 crate 边界；ASP.NET Core：共享契约/服务端/客户端分层对照 | P0 |
| `R-CONTRACT-02` | 宏只做形状转换并声明端点/API 与切面/策略标识的关联，不实现具体认证/授权/重试/超时/限流策略；切面关联形式（属性参数/元数据/安装 hook）待确认，可通过 `EndpointMetadata` 被中间件消费 | L1/L3 / 框架契约 | `B-ARCH-02/07`、`B-BOUND-11`、设计原则第 1 条 | MPTP：`#[rpc]` 宏 + 元数据；ASP.NET Core：特性/过滤器/端点元数据 + 授权策略对照 | P0（形式待定） |
| `R-CONTRACT-03` | `trait` 只表达 `Call`；每个 service 一个零大小 marker 携带完整 `PREFIX`；无 interface struct/namespace；非 Call 使用 controller 或手写 handler | L0/L1 / 框架契约 | `B-ARCH-03/04` | MPTP：`#[rpc(service, api)]` / `TrRpcInterface`；ASP.NET Core：Controller/路由 + 方法组对照 | P0 |
| `R-CONTRACT-04` | 装配期构建 router（每连接一个），service 实例每连接一个，router 构建后只读；跨连接业务状态通过共享服务而非共享 router | L1/L3 / 框架契约 | `B-ARCH-05` | MPTP：`RadixRouter`/每连接装配；ASP.NET Core：DI 作用域/每请求服务与服务单例对照 | P0 |
| `R-CONTRACT-05` | `#[rpc(service = "...", api = Marker)]` trait 契约：方法签名约束、参数个数对应的请求体形状、借用白名单、DTO 的 denco 派生与 type-id 依赖；生成隐藏关联类型、marker、请求枚举、`RpcDataTypeInfo`/方法表/`RpcServiceInfo` | L0/L1 / 框架契约 | `B-CALL-01..05`、`B-BOUND-03/09`（相关约束） | MPTP：service trait 宏展开；ASP.NET Core：协议契约/DTO/端点描述符对照 | P0 |
| `R-CONTRACT-06` | 客户端：marker 挂载、共享 `ClientProxy`、类型化 unary 调用与取消/错误映射；实际运行载体应为 `PluggableMptpClient`（内含 `MptpClient`，组合 Cookie/凭据/尝试策略），不是只持有裸 `MptpClient` | L1 / 框架契约 | `B-CALL-06/07`、`B-CLIENT-01/02/03`、#11/#12 方向 | MPTP：`ClientProxy`/typed call；ASP.NET Core：客户端代理/HTTP 客户端/服务代理对照 | P0 |
| `R-CONTRACT-07` | `#[rpc(impl_of(Marker))]`：业务 impl 保留；生成 ServiceDispatcher（解码请求枚举、按方法取 `RpcDataTypeInfo`、校验、调用 impl、写回复/错误）；`install_into` 绑定 `CALL` 端点并挂 `RpcServiceInfo`；共享所有权使用 `mm_ptr::Shared`；service 实例每连接一份 | L1/L3 / 框架契约 | `B-SERVICE-01..04`、`B-ARCH-07`（Shared 约定） | MPTP：service dispatcher/install；ASP.NET Core：Controller/action 分派/过滤器对照 | P0 |
| `R-CONTRACT-08` | controller：`#[rpc(interface = "...")]` + 方法级 `#[rpc(view/post/drop/... = "<pattern>")]`；pattern 使用 `matchit_route` 语法；路由捕获参数按声明类型强类型绑定到 handler 参数；unary 0/1 body 参数；`Head`/`Drop` 无体；生成 `install_into` 与 handler，Shared 共享 | L1 / 框架契约 | `B-CTRL-01/02/03/09`、`B-ROUTER-04` | MPTP：controller 宏 + 路由模式参数；ASP.NET Core：特性路由/模型绑定/参数校验对照 | P0（名称对应/失败语义待确认） |
| `R-CONTRACT-09` | 手写 `TrEndpointHandler` 逃生口：能与宏端点混挂同一 router，可由装配者挂 `RpcDataTypeInfo` 等元数据，保持完全控制能力 | L1 / 框架契约 | `B-CTRL-08`、`B-ROUTER` 相关 | MPTP：手写 handler + 宏端点混挂；ASP.NET Core：自定义中间件/端点处理器对照 | P0 |
| `R-CONTRACT-10` | 类型化 Pull/Push：使用 `RpcDataTypeInfo`（`Body_Type`/`Data_Type_Id`/`Accept` 等）作为端点元信息；服务端中间件/客户端按同一元信息校验；宏 Pull/Push/controller 的现有支持边界（宏 Pull 不写响应类型头、宏 Push 无流式支持等）需在 T1.4/后续判断是否扩展 | L1/L2 / 框架契约 | `B-STREAM-01..04`、`B-CTRL-06/07`、`B-BOUND-05` | MPTP：类型头/流元信息；ASP.NET Core：内容协商/流类型描述对照 | P0（宏边界待评估） |
| `R-CONTRACT-11` | 分层 router：规则入口、父/子 router 前缀隔离、匹配顺序（本层 handler → 子 router → 根 handler）、`MethodNotAllowed`/`Allow` 并集、根兜底；同一 pattern 多方法集合 | L1 / 框架契约 | `B-ROUTER-01/02/03` | MPTP：`RadixRouter`/路由匹配；ASP.NET Core：Endpoint routing/方法约束/405 对照 | P0 |
| `R-CONTRACT-12` | 路由契约分层：`TrRouteMatcher` 与 `TrServeHandler` 分离，`RadixRouter` 同时实现；装配期只读，无运行期增删；路径参数由底层 `ctx.route()` 提供（宏强类型绑定为 R-CONTRACT-08） | L1 / 框架契约 | `B-ROUTER-05`、`B-BOUND-07`（部分） | MPTP：matcher/serve handler 契约；ASP.NET Core：路由匹配与端点执行分离对照 | P0 |
| `R-CONTRACT-13` | 服务端中间件洋葱模型与元数据：`TrMiddleware` 按装配顺序执行、可短路；`EndpointMetadata` 可挂任意标记；`RadixRouter<C,S,R,A>` 连接级/请求级状态；Call 由 dispatcher 校验类型，公共端点由中间件校验 | L1/L3 / 框架契约 | `B-ARCH-06`、`B-ROUTER-06/07/08` | MPTP：`TrMiddleware`/`Pipeline`/元数据/状态；ASP.NET Core：中间件/Endpoint Metadata/DI 状态对照 | P0 |
| `R-CONTRACT-14` | 宏生成与协议端约束：协议端需要相应 Rust 特性与 denco/type-id 依赖；生成代码的分配器/所有权约定（优先 `mm_ptr::Shared` 替代 `Arc`、显式 allocator、`no_std` 约束）需要明确并随宏重写落实 | L0/L4 / 框架契约/约束 | `B-BOUND-09`、`B-ARCH-07`、项目编码约定 | MPTP：宏代码生成约束；ASP.NET Core：源码生成/编译模型对照（参考） | P0（具体约束随宏重写确认） |

## 9. `B-BOUND-*` 的处理结论（保留边界与提升项）

| 原边界 | T1.3 处理 | 关联 R / 备注 |
| --- | --- | --- |
| `B-BOUND-01` Call 单端点/无方法级 hook | 保留为当前框架边界；方法级策略由 service 级策略/dispatcher hook/拆分 service 处理 | 无独立 R；T1.4 可评估通配能力 |
| `B-BOUND-02` 先解码整个请求枚举再校验 | 保留为当前实现约束 | 无独立 R；与 `R-CONTRACT-05/07` 相关 |
| `B-BOUND-03` trait/impl 约束 | 保留为契约约束 | `R-CONTRACT-05/07` |
| `B-BOUND-04` controller 限制 | 部分保留（代理/类型头/跨 crate 限制）；**强类型路由参数绑定已提升为目标需求** | `R-CONTRACT-08`、`R-CONTRACT-10` |
| `B-BOUND-05` 流宏限制 | 保留为当前宏边界；类型化流支持为需求，宏扩展待 T1.4 | `R-CONTRACT-10` |
| `B-BOUND-06` 客户端代理限制 | 保留（仅 Call/controller；无 Pull/Push 代理） | `R-CONTRACT-06/10`；T1.4 评估代理扩展 |
| `B-BOUND-07` 路由限制 | 运行期增删/无 TrRouter 等保留；**类型化路径参数已提升为目标需求** | `R-CONTRACT-08/11/12` |
| `B-BOUND-08` 多前缀 | 保留为未实现/后续 | 无独立 R |
| `B-BOUND-09` 代码生成前置 | 保留约束；Shared/allocator 约定由 `R-CONTRACT-14` 落实 | `R-CONTRACT-14` |
| `B-BOUND-10` 自由函数 | 不纳入当前规格 | 无独立 R |
| `B-BOUND-11` 凭据与策略 | 宏不实现具体策略；**切面关联能力**提升为需求；admin 授权改造不在本规格 | `R-CONTRACT-02`、`R-AUTH-04` |

## 10. 来源追踪

### 10.1 `S-*` 到 `R-*` 的对应

| 来源 | 对应 R |
| --- | --- |
| `S-OP-01/02/03` | `R-API-01`、`R-AUTH-01/02`、`R-AUTH-04` |
| `S-OP-04/09` | `R-API-02`、`R-API-09`、`R-CONTROL-02/03` |
| `S-OP-05/06/07/08` | `R-API-03`、`R-AUTH-04`、`R-POLICY-04` |
| `S-OP-10` | `R-API-06`、`R-LOG-03` |
| `S-OP-11` | `R-API-04`、`R-STREAM-03`、`R-LOG-02/03` |
| `S-OP-12` | `R-API-04/05`、`R-STREAM-02`、`R-LOG-02/03` |
| `S-OP-13/14` | `R-STREAM-04`、`R-CONTROL-01/03/04`、`R-API-09` |
| `S-Q-01` | `R-API-02/09`、`R-CONTROL-03`（`S-Q-12` 细节待确认） |
| `S-Q-02` | `R-API-06`、`R-LOG-03`（`S-Q-13` 细节待确认） |
| `S-Q-03` | `R-API-04/05` |
| `S-Q-04` | `R-STREAM-01/02/03`（`S-Q-16` 细节待确认） |
| `S-Q-05` | `R-LOG-03`、`R-API-05` |
| `S-Q-06` | `R-API-03`、`R-AUTH-04`（是否保留删除/私有房间待确认） |
| `S-Q-07` | `R-AUTH-03`、`R-STREAM-04`、`R-CONTROL-01/04` |
| `S-Q-08` | `R-API-04`、`R-STREAM-01`、`R-CONTROL-07`（`S-Q-15` 策略待确认） |
| `S-Q-09` | `R-API-08`、`R-STREAM-02` |
| `S-Q-10` | `R-API-07`、`R-POLICY-04` |
| `S-Q-11` | `R-API-01` |
| `S-Q-12`–`S-Q-17`（未闭合） | 分别影响 `R-API-09`、`R-API-06`、`R-AUTH-02`、`R-CONTROL-07`、`R-STREAM-03/05`、`R-LOG-04`、`R-CONTROL-03/08` 等；T1.4 需列待决能力/设计点 |
| `S-E2E-*` | 作为验收剧本验证 `R-API`、`R-AUTH`、`R-STREAM`、`R-LOG`、`R-CONTROL` 的组合；逐条见 T1.2 §3.7 |

### 10.2 `B-*` 到 `R-*` 的对应（摘要）

| `B-*` 分组 | 对应 R |
| --- | --- |
| `B-ARCH-01` | `R-CONTRACT-01` |
| `B-ARCH-02/07`、`B-BOUND-11` | `R-CONTRACT-02`、`R-AUTH-04` |
| `B-ARCH-03/04` | `R-CONTRACT-03` |
| `B-ARCH-05` | `R-CONTRACT-04` |
| `B-ARCH-06`、`B-ROUTER-06/07/08` | `R-CONTRACT-13` |
| `B-CALL-01..05` | `R-CONTRACT-05`、`R-CONTRACT-14`（约束） |
| `B-CALL-06/07`、`B-CLIENT-01..03` | `R-CONTRACT-06` |
| `B-SERVICE-01..04` | `R-CONTRACT-07` |
| `B-CTRL-01/02/03/09`、`B-ROUTER-04` | `R-CONTRACT-08` |
| `B-CTRL-08` | `R-CONTRACT-09` |
| `B-CTRL-04/05/06/07` | `R-CONTRACT-10` / 第 9 节边界 |
| `B-STREAM-01..04` | `R-CONTRACT-10` |
| `B-ROUTER-01/02/03` | `R-CONTRACT-11` |
| `B-ROUTER-05`、`B-BOUND-07`（部分） | `R-CONTRACT-12` |
| `B-BOUND-01..11` | 见第 9 节（保留边界/提升项） |

### 10.3 模式报告 `P1–P9` 到 `R-*` 的对应

| 模式 | 对应 R |
| --- | --- |
| P1 单向流边缘与背压 | `R-STREAM-01/02`、`R-STREAM-04` |
| P2 一对多广播与慢订阅者 | `R-STREAM-03`、`R-LOG-01/02/04` |
| P3 实时流与历史同源 | `R-API-06`、`R-LOG-01/03` |
| P4 跨连接身份与客户端管理 | `R-AUTH-03`、`R-CONTROL-01/04/07` |
| P5 资源授权 | `R-AUTH-02/04`、`R-POLICY-01/04` |
| P6 资源生命周期 | `R-API-09`、`R-CONTROL-02/03` |
| P7 横切策略链 | `R-POLICY-01/02/04` |
| P8 方法与资源表示 | `R-CONTRACT-11/12/13`、`R-API-06` |
| P9 服务端自组织与消息路由 | `R-CONTROL-01..09`、`R-LOG-01..05`、`R-CONTROL-06` |

## 11. 供 T1.4 使用

1. T1.4 应把每条 `R-*` 映射到**框架能力项**（已有能力/部分能力/缺失/需设计），并按层区分
   协议/传输、请求接入、数据面、控制面和存储适配；本清单的“层/类型”和“来源”列是输入。
2. 通用基础设施需求（特别是 `R-STREAM`、`R-LOG`、`R-CONTROL`、`R-POLICY`、`R-CONTRACT`）
   不应被 `Room*` 命名或聊天消息类型限制；T1.4 要明确哪些是框架基础设施候选、哪些是
   应用特化。
3. 仍未闭合的 `S-Q-06`、`S-Q-12`–`S-Q-17` 以及 `R-LOG-04`（慢消费者策略）、
   `R-STREAM-05`（流错误/结束语义）、`R-AUTH-02`（session 寻址）、
   `R-CONTRACT-02`（切面关联形式）、`R-CONTRACT-08`（参数绑定失败语义）等，应在
   T1.4/后续设计中列为待决问题，不提前固化为设计决定。
4. 本清单不评估现有代码能否满足；下一步的现有代码核对属于 T1.4/步骤 3 的工作。
