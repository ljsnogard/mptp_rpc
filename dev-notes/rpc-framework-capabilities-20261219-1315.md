# RPC 框架能力清单与组件通信设施选型（T1.4）

> 状态：**草案 v0.1（2026-12-19，未定稿）**。这是 T1.4 的产出，基于 T1.3 的 `R-*` 清单
> 推导框架能力项，并补充 `mptp_absmq` 候选规范与“MQ / 进程内 channel / 直接调用”的
> 通信代价选型分析；**不评估现有代码是否已实现，也不创建实际 crate/代码**。
>
> 输入：
> - [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md)
>   （T1.3 `R-*`）；
> - [`rpc-framework-requirements-20261219-1006.md`](rpc-framework-requirements-20261219-1006.md)
>   （T1.1/T1.2）；
> - [`rpc-framework-pattern-model-20261219-1215.md`](rpc-framework-pattern-model-20261219-1215.md)
>   （分层组件模型与通信模型）；
> - [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)。
> - 基线：`mptp_rpc` commit `d639f72`。

## 0. 方法与范围

T1.4 把 T1.3 的需求转成**能力项（capability）**，用于后续步骤 3 做现状核对与缺口判断。
能力项不直接等于一个函数或一个 crate；它描述“框架必须能做什么、它属于哪一层、覆盖哪些
`R-*`”。本报告的 `C-*` 是能力项编号，`R-*` 是需求编号；一个 `R-*` 可以对应多个能力，
一个能力也可以服务多个 `R-*`。

本报告同时回答两个设计问题：

1. **哪些服务器内部通信应由抽象的 MQ 契约表达**（`mptp_absmq` 候选规范），哪些只需要
   进程内的直接调用、channel 或 topic log？
2. **通信代价如何影响架构选择**：请求路径、反压、身份撤销、生命周期、配额、消息广播
   等功能是否值得跨进程/消息队列化？

> 本报告不决定最终 crate 名称/API/是否加入 workspace；这些都是后续需要用户确认并通过
> issue/评审定稿的事项。

## 1. 能力清单（按层）

### 1.1 L0：协议与流驱动

| ID | 能力（验收要点） | 类型 | 覆盖 R-* | 候选归属（待步骤 3 核对） |
| --- | --- | --- | --- | --- |
| `C-PROTO-01` | MPTP 协议词汇与线格式：访问方法、状态、标准头、类型头、请求/回复前缀、定长/分块体、suffix 流语义；不包含聊天/表情包等业务类型 | 通用 | `R-CONTRACT-01/05/10`、`R-API-07/08` | `abs_mptp` / `mptp_wire`（已有方向） |
| `C-PROTO-02` | 会话/流驱动：一次请求的前缀/体/suffix/半关闭/取消顺序；连接与 channel 绑定；流关闭/错误收尾；与具体传输解耦 | 通用 | `R-STREAM-01/04`、`R-CONTRACT-04/13` | `mptp_smux` 与传输绑定层（已有方向） |
| `C-PROTO-03` | 类型化流的 item 边界/类型头（`Body_Type`/`Data_Type_Id`/`Accept` 等）与按同一元信息校验；宏/手写端点共享这套元信息 | 通用 | `R-CONTRACT-10` | `rpc_core_v1::stream` / `abs_mptp` / 宏 |

### 1.2 L1：请求接入、路由与策略

| ID | 能力（验收要点） | 类型 | 覆盖 R-* | 候选归属（待步骤 3 核对） |
| --- | --- | --- | --- | --- |
| `C-ROUTE-01` | 分层 router/端点匹配：pattern + 方法集、分层 prefix、匹配顺序、`MethodNotAllowed`/`Allow` 并集、根兜底、装配期只读 | 通用 | `R-CONTRACT-11/12` | `mptp_serving`（已有 `RadixRouter` 方向） |
| `C-ROUTE-02` | 路由模式参数强类型绑定：controller `#[rpc(..., = "<pattern>")]` 的 pattern 捕获值按参数声明类型解析/校验 | 通用（宏/路由组合） | `R-CONTRACT-08` | `rpc_svc_macro` + `mptp_serving` / `rpc_core_v1` |
| `C-ROUTE-03` | 端点元数据、洋葱中间件、连接级/请求级状态与短路：`TrMiddleware`/`Pipeline`/`EndpointMetadata`/`S`/`R` 状态 | 通用 | `R-CONTRACT-13`、`R-POLICY-01` | `mptp_serving`（已有方向） |
| `C-AUTH-01` | 认证与挑战：Cookie/AuthToken、AuthChallenge、401/403、登录/登出端点语义；身份上下文可供授权/流/限制使用 | 通用 + 应用策略 | `R-AUTH-01`、`R-API-01/07` | `abs_mptp`/`mptp_wire`（协议）、`mptp_serving`（中间件）、`mptp_client`（客户端） |
| `C-AUTH-02` | 端点授权与资源授权分离：端点声明粗粒度策略；资源解析后 `Caller + Operation + Resource` 判定（本人/管理员/所有者等）；策略可扩展 | 通用 | `R-AUTH-02/04` | `mptp_serving` + 资源授权扩展/应用策略 |
| `C-AUTH-03` | 流建立前认证与撤销级联：未认证不建立流；流与会话/连接绑定；注销、过期、权限变化立即终止关联流 | 通用 | `R-AUTH-03`、`R-STREAM-04`、`R-CONTROL-04` | `mptp_serving` + 跨连接注册表/控制事件 |
| `C-PIPE-01` | 请求错误边界与 deadline：状态映射、取消、统一错误收尾；角色/调用者信息在管线内保持一致 | 通用 | `R-API-07`、`R-POLICY-04`、`R-CONTRACT-02` | `mptp_serving` / `rpc_core_v1` |
| `C-PIPE-02` | 请求超时与流寿命区分：普通请求 deadline 不套在长流上；流有独立空闲/寿命/背压策略 | 通用 | `R-POLICY-02` | `mptp_serving` + 流/传输层 |
| `C-PIPE-03` | 可选的 `View` 缓存/压缩/静态内容语义（不用于实时流与认证敏感内容） | 可选扩展 | `R-POLICY-05` | 应用/中间件扩展，非协议核心 |

### 1.3 L1/L0：宏、契约与客户端

| ID | 能力（验收要点） | 类型 | 覆盖 R-* | 候选归属（待步骤 3 核对） |
| --- | --- | --- | --- | --- |
| `C-MACRO-01` | 协议端与 Call trait 宏：`#[rpc(service, api)]`、方法/参数规则、生成隐藏关联类型/请求枚举/`RpcDataTypeInfo`/服务信息；协议端契约隔离 | 框架契约 | `R-CONTRACT-01/03/05` | `rpc_svc_macro` + `rpc_core_v1` |
| `C-MACRO-02` | Call service 服务端展开：`#[rpc(impl_of)]` dispatcher、解码/校验/调用/回复、`install_into`、`RpcServiceInfo`、Shared 所有 | 框架契约 | `R-CONTRACT-07` | `rpc_svc_macro` + `rpc_core_v1` |
| `C-MACRO-03` | controller 与逃生口：`#[rpc(interface)]`、方法级访问方法/pattern、unary/Head/Drop、手写 handler 混挂、元数据挂载 | 框架契约 | `R-CONTRACT-08`、`R-CONTRACT-09` | `rpc_svc_macro` + `mptp_serving` |
| `C-MACRO-04` | 切面关联声明：宏能声明端点/API 与切面/策略标识的关联（元数据/属性参数/安装挂载点等），不实现具体策略 | 框架契约 | `R-CONTRACT-02`、`R-AUTH-02/04` | `rpc_svc_macro` + 端点元数据/授权扩展 |
| `C-CLIENT-01` | 类型化客户端代理：marker 挂载、共享 `ClientProxy`、typed unary 调用、取消、错误映射；实际载体 `PluggableMptpClient`（内含 `MptpClient`） | 通用 + 客户端策略 | `R-CONTRACT-06` | `rpc_core_v1` + `mptp_client` |
| `C-CLIENT-02` | 客户端 Cookie/凭据/挑战/尝试策略：自动 Cookie、401 挑战有限重试、singleflight、单次操作策略与预算；登录绕过认证重试 | 通用（客户端策略） | `R-CONTRACT-06`、`R-AUTH-01` | `mptp_client` + `rpc_core_v1`（#11/#12 方向） |
| `C-CODE-01` | 代码生成与协议端约束：denco/type-id 依赖、`#![no_std]`/allocator 约定、`mm_ptr::Shared` 替代 `Arc`、宏生成条件 | 框架约束 | `R-CONTRACT-14`、`R-CONTRACT-05/07` | `rpc_svc_macro` / `rpc_core_v1` / 项目约定 |

### 1.4 L2：流、消息日志与 MQ 抽象

| ID | 能力（验收要点） | 类型 | 覆盖 R-* | 候选归属（待步骤 3 核对） |
| --- | --- | --- | --- | --- |
| `C-STREAM-01` | 每流方向有界 `StreamPipe`/ring：背压、取消、关闭、错误；SPSC 语义；一条流只承载一个 `Pull` 或 `Push`；不把共享有界队列/MPMC 当作广播结构 | 通用基础设施 | `R-STREAM-01/02/05`、`R-API-04` | 流/传输抽象（crate 待定；与 `buffex` ring 思路相关） |
| `C-STREAM-02` | 流的所有权与登记：类型/所有者/取消状态；流结束、取消、连接断开、会话撤销时反登记并清理缓冲区/订阅 | 通用基础设施 | `R-STREAM-04`、`R-CONTROL-01` | `mptp_serving` + 控制面注册表 |
| `C-STREAM-03` | 慢消费者隔离与策略：每订阅者独立游标/缓冲；慢订阅者不阻塞发布者/其他订阅者；等待/丢弃/断开/重同步策略可配置 | 通用基础设施 | `R-STREAM-03`、`R-LOG-04` | `C-LOG-01/02` + 策略配置 |
| `C-LOG-01` | 通用 `TopicLog`/`MessageLog`：命名 topic、追加、`seq`/offset、范围读取、保留策略、订阅游标、通知/等待、取消/关闭；可插拔后端；不绑定 `Room*` 命名 | 通用基础设施 | `R-LOG-01/03/05` | 候选 `mptp_absmq` 或独立 log/topic 抽象；最终归属待定 |
| `C-LOG-02` | 发布订阅解耦：多生产者向 topic 写、多个订阅者独立游标读取（每个订阅者都收到全部消息，不是竞争消费）；发布不直接调用订阅者；不共享同一条 MPTP 流 | 通用基础设施 | `R-LOG-02/03`、`R-API-04` | 同上 |
| `C-LOG-03` | 实时/历史同源：接受消息写入日志存储，`View` 历史与 `Pull` 实时读同一日志；`seq` 唯一顺序；流关闭不回滚已接受消息 | 通用基础设施 | `R-LOG-03`、`R-API-05/06` | 同上 |
| `C-MQ-01` | `mptp_absmq` 候选抽象：流/主题/分区/消息、生产者/消费者、offset/checkpoint、poll/seek/commit、背压、确认、取消；具体规范见 §2 | 通用基础设施规范 | `R-LOG-01/05`、`R-CONTROL-06/09` | 候选新 crate `mptp_absmq`（仅规范，不实现） |
| `C-MQ-02` | MQ/后端适配器：内存、Iggy、Kafka 等后端满足 `mptp_absmq` 语义；协议层不暴露 broker 概念；分区/复制/consumer group 按需实现 | 通用适配器 | `R-LOG-05`、`R-CONTROL-09` | `mptp_absmq` 的具体绑定 crate（后续讨论） |

### 1.5 L3/L4：服务端自组织、策略与适配

| ID | 能力（验收要点） | 类型 | 覆盖 R-* | 候选归属（待步骤 3 核对） |
| --- | --- | --- | --- | --- |
| `C-CONTROL-01` | `SessionRegistry`/`ConnectionRegistry`/`StreamRegistry`：`User → Session → Connection → Stream` 关联、建立/撤销/清理、流所有者查询 | 通用基础设施 | `R-CONTROL-01/04/07`、`R-AUTH-03` | 服务端自组织 crate/扩展（待定） |
| `C-CONTROL-02` | `ResourceDirectory`/`TopicRegistry`：名字/标识 → 资源/topic 句柄的创建、查找、关闭；demo 的 `RoomDirectory` 为其特化 | 通用基础设施 | `R-CONTROL-02`、`R-API-02/09` | 服务端自组织 crate/扩展（待定） |
| `C-CONTROL-03` | `LifecycleCoordinator`/`ParticipantTracker`：参与者/引用计数、关闭事件、资源生命周期；应用策略（最后参与者离开关闭 room）订阅并执行 | 通用基础设施 + 应用策略 | `R-CONTROL-03`、`R-API-09` | 服务端自组织 crate/扩展（待定） |
| `C-CONTROL-04` | 控制事件/通知总线：会话撤销、资源关闭、流关闭、参与者变化等类型化事件；组件订阅/级联；可取消、有界、可清理 | 通用基础设施 | `R-CONTROL-04/07`、`R-AUTH-03` | 进程内 notify/控制面；跨进程可映射到 `mptp_absmq` |
| `C-CONTROL-05` | 按身份聚合的配额/限流：连接数、流数、订阅数、消息速率/并发、租约释放；跨连接共享；认证先于按身份分区 | 通用基础设施（扩展） | `R-CONTROL-05`、`R-POLICY-03` | 服务端策略服务/中间件 |
| `C-CONTROL-06` | 组件通信与装配契约：请求路径直接调用、数据路径发布订阅、控制路径事件；handler 不直接操作订阅者队列；通过接口/装配期组合 | 通用基础设施 | `R-CONTROL-06` | 框架架构/扩展点 |
| `C-CONTROL-07` | 可观测性与健康：连接/会话/流/资源/消息/丢弃/关闭等生命周期事件；日志、指标、追踪、健康检查钩子 | 通用基础设施 | `R-CONTROL-08` | 服务端观测/中间件 |
| `C-ADAPTER-01` | 会话/凭据/内容存储适配：session store、blob store 等接口；内存默认、外部存储可替换 | 通用适配器 | `R-CONTROL-09`、`R-API-03` | 适配 crate/应用层 |
| `C-ADAPTER-02` | 传输适配：连接/多流对接到 MPTP 会话驱动（smux_v1、未来其他 transport） | 通用适配器 | `R-CONTRACT-01`、`R-STREAM-01/04` | `mptp_smux`/后续 transport |
| `C-POLICY-01` | 中间件顺序/短路/授权分层：路由 → 认证 → 端点授权 → 资源解析/授权 → 限制/超时 → handler；错误收尾统一 | 通用框架 | `R-POLICY-01/04`、`R-AUTH-02/04` | 见 `C-PIPE-01`/`C-ROUTE-03` 的组合能力 |

> 能力清单中的“候选归属”仅用于后续对照；T1.4 不对现有 crate 是否已经具备这些能力下
> 结论，也不要求它们都进入 mptp_rpc 核心。通用基础设施 vs 应用特化的边界见 T1.3 §1。

## 2. 候选 `mptp_absmq` 规范草案

### 2.1 定位与边界

`mptp_absmq` 是**服务器组件之间通信的抽象 MQ 规范候选**，不是 MPTP 外部协议的一部分：

- 它表达 topic/log、生产者/消费者、offset/checkpoint、轮询/提交、背压/确认、取消等
  “消息队列/流式日志”语义；
- 它不规定 MPTP 客户端的访问方法/资源路径/状态码，也不要求客户端理解 broker 概念；
- 它的实现可以是进程内内存日志、Iggy 适配器、Kafka 适配器或其他后端；具体绑定在后续
  实现阶段选择；
- 它是否成为一个实际 crate、进入 workspace 或拆分实现 crate，属于后续需要讨论/定稿的
  架构决定（本报告只给规范草案）。

### 2.2 借鉴 Apache Iggy 的概念

Apache Iggy 是一个 Rust 实现的持久化消息流平台；其文档把消息存放在 append-only log 中，
采用 `Stream → Topic → Partition → Segment` 层次，使用 offset 定位记录、消费者独立
维护 offset，支持 consumer group、polling strategy、手动/自动/按读提交等
（见 [Iggy concepts](https://iggy.apache.org/docs/introduction/concepts/)）。其 Rust
高层 SDK 提供 `IggyProducer`/`IggyConsumer`，包含 batch/linger、direct/background 模式、
`PollOptions`、`CommitPolicy`、确认结果与背压配置
（见 [Iggy high-level SDK](https://iggy.apache.org/docs/sdk/rust/high-level-sdk/)、
[Stream builder](https://iggy.apache.org/docs/sdk/rust/stream-builder/)）。

下面把 Iggy 概念映射到 `mptp_absmq` 候选，同时标注当前聊天室场景是否需要：

| Iggy 概念/功能 | `mptp_absmq` 候选对应 | 当前场景需要程度 | 说明 |
| --- | --- | --- | --- |
| Stream（命名空间） | 可选 `StreamId`/命名空间层 | 可选 | 当前可用单一命名空间；保留扩展以兼容 Iggy/Kafka 模型 |
| Topic（逻辑事件流、retention） | `Topic`/`MqTopicId` + 保留策略 | 需要 | 对应通用 `TopicLog`/消息日志；room 只是应用映射 |
| Partition（并行消费单位） | 可选 `PartitionId`/分区选择 | 当前非必需 | 先默认单分区；未来规模/并行消费时引入 |
| Message/header/offset | `Message`/`Record` + `Offset` + headers/time/id | 需要核心字段 | offset 作为顺序/重放位置；id/headers 可扩展 |
| Producer（send、batch、direct/background、backpressure） | `TrMqProducer` 的 send/send_batch + 选项/背压 | 核心 send/背压需要，batch/background 可选 | 直接发送语义与取消/确认要明确；background 作为可选策略 |
| Consumer（poll/next/seek、poll strategy、prefetch） | `TrMqConsumer` 的 poll/next/seek + `PollOptions` | 需要 | 支持独立游标、按 offset/最新/继续；prefetch/有界缓冲 |
| Commit/Checkpoint（manual/auto/on-read） | `TrMqConsumer` 的 commit/checkpoint | 需要（可先手动） | 手动提交是安全默认；自动/按读提交可作策略 |
| Consumer group/rebalance | 可选 `TrMqConsumerGroup` | 当前非必需 | 聊天室每个订阅者是独立游标，不是 group 分摊；未来作为扩展 |
| Admin（创建/删除/查询流/主题） | 可选 `TrMqAdmin` | 需要时提供 | 可由应用/服务启动时创建；不强制所有后端支持 |
| 多传输（TCP/QUIC/HTTP/WebSocket） | 由具体实现/adapter 决定 | 协议层不关心 | `mptp_absmq` 不规定网络传输，运行时可内存实现 |
| 认证/权限 | 由实现/部署层决定 | 不进入核心数据 trait | 内部组件通信可依赖进程内策略/部署隔离；外部 broker 再映射认证 |
| Idempotent producer、复制/高可用 | 可选扩展，当前不做 | 非必需 | Iggy 的批量确认/idempotent/集群能力可作为未来后端特性 |

### 2.3 候选接口面（概念，不是最终 Rust API）

候选 trait/类型族（名称待定）：

- `TrMqAdmin` / `TrMqBroker`：`create_stream_async`、`create_topic_async`、
  `list_topics_async`、`delete_topic_async` 等；或由应用装配时预创建，避免每个组件都持有
  admin 能力。
- `TrMqProducer`：`send_async`、`send_batch_async`；返回确认/offset（对端接受后的位置），
  可按策略等待背压。
- `TrMqConsumer`：`poll_async`/`next_async`、`seek_async`、`commit_async`；持有或返回
  checkpoint/offset。
- `TrMqMessage`/`TrMqRecord`：payload、headers、消息 id/时间戳；offset 由服务端/日志
  分配。
- 选项/策略：`TrMqProduceOptions`（batch、partition、超时/背压策略等）、
  `TrMqPollOptions`（count/bytes、等待时间、polling strategy、commit policy）、
  `TrMqCommitPolicy`（manual/auto/on-read 等）。
- `TrMqError`：资源不存在、offset 越界、认证/权限、背压/超时、已关闭、已取消、后端错误等。

**当前最小子集**（对应 T1.3 的当前场景）：

1. 命名 topic/log 的创建/打开（admin 可选）；
2. 追加消息并得到 offset/seq；
3. 按 offset/范围读取、独立消费者游标/checkpoint；
4. 等待新消息/通知、取消、关闭；
5. 有界缓冲/背压；
6. 可替换后端（内存实现/外部适配）。

**可后置的能力**：partition、consumer group/rebalance、跨节点复制、压缩、批量后台模式、
idempotent producer、外部传输。它们应在接口上可扩展，但不能成为当前最小实现的负担。

### 2.4 与 `TrMayCancel` 可取消异步范式的结合

按项目现有异步约定（`abs_cancel::TrMayCancel`）：

- 所有公开异步入口返回 `{Op}Async` 形式的操作类型，并实现 `TrMayCancel`；不要求调用者
  传入取消令牌；
- 调用者用 `.may_cancel_with(token)` 选择取消，直接 `.await` 也可以；
- 取消必须传播到最底层的等待点（后端 poll/send/背压等待），不能只在外层 `select` 竞速
  而忽略后端取消；取消错误应映射为本地 `Cancelled`/对应错误变体；
- 消费者 poll 等待被取消时，游标/checkpoint 不得意外推进；commit 成功后才有进度更新；
- 生产者 send 在取消时需要明确结果：可能尚未发送，也可能后端已经接受但调用方未收到确认
  ——如果要支持安全重试，需要消息 id/幂等语义（可后置），否则调用方应把取消视为
  “结果不确定/至多一次”并在接口/文档中写清；
- 失败/取消/背压的等待必须可被取消；实现可使用 `gen_may_cancel_future` 及底层可取消原语
  包装。

> `TrMayCancel` 的 trait 形态与现有项目一致；具体签名、关联类型/生命周期和是否使用
> `gen_may_cancel_future` 属于后续 API 设计。

### 2.5 与 `no_std`/分配器约定

按项目编码约定，候选规范应优先考虑：

- `no_std + alloc`，不绑定 `std` 运行时；
- 容器/字符串/指针/Hash/Dictionary 使用支持 allocator 泛型的类型（参数名如 `A`，默认
  `Global`）；
- 共享所有权优先 `mm_ptr::Shared`，避免依赖 `Arc`；
- 异步取消、背压等待与 `TrMayCancel` 组合；
- 这些是“未来实现时应遵守”的约束；本规范暂不规定最终类型签名。

### 2.6 与 T1.3 `R-*` 的关系

`C-MQ-01/02` 主要覆盖 `R-LOG-01/05`、`R-CONTROL-06/09`，并可作为 `R-LOG-02/03/04` 的
后端/抽象实现方式。它不直接替代：

- `R-STREAM-01/02`：流的 ring/背压/取消等传输边缘设施；
- `R-CONTROL-01`–`07`：身份、连接、流、资源目录、生命周期、配额等控制面（可以是进程内
  服务，也可在跨进程时通过 MQ/共享存储配合）；
- `R-AUTH-*`：认证/授权/挑战语义（MQ 不是认证机制）。

## 3. 通信代价与设施选型

### 3.1 通信层级与代价

| 层级 | 设施 | 相对延迟/成本 | 序列化/复制 | 跨进程/持久化 | 解耦/历史/重放 | 背压 | 典型用途 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T0 | 同一任务/进程内直接异步调用（trait 方法） | 最低（无网络/队列/序列化） | 无/借用或共享引用 | 否 | 无（调用者与接收者同步耦合） | 由调用者/被调者协作 | 请求管线、授权、资源解析、注册表查询、配额判定 |
| T1 | 进程内有界 channel/ring/notify/watch（如 SPSC ring、oneshot、broadcast） | 低（内存拷贝/移动、唤醒） | 通常无跨进程序列化 | 否 | 有限（可能无历史） | 有（可配置容量） | 流边缘、订阅唤醒、控制事件、连接/流取消、进程内通知 |
| T2 | 进程内 topic/log（append log + cursor + 通知；可用内存实现 `mptp_absmq` 语义） | 中（追加/索引/游标，无网络） | 内存共享/复制 | 否（除非持久化） | 有（seq/offset/range/retention） | 有（游标/缓冲策略） | 房间消息日志/广播/历史、单机 fan-out、可回放事件 |
| T3 | 外部 MQ/broker（Iggy/Kafka 等通过 `mptp_absmq` 适配） | 高（序列化、网络、broker 调度/确认/offset） | 是 | 通常是（可跨进程/持久化） | 强（topic/offset/retention/consumer） | 由 broker/客户端选项决定 | 跨进程/多实例事件、持久日志、外部集成、规模化 |

说明：通信“代价”不仅是延迟，还包括序列化/复制、持久性、运维、失败域、顺序/背压语义。
T3 的代价换来的是**跨进程、持久化、解耦和可扩展性**，不应为所有内部调用支付。

### 3.2 组件交互的选型矩阵

| 组件交互/自组织动作 | 默认建议 | 理由 | 何时升级到 MQ（T3） |
| --- | --- | --- | --- |
| 请求管线：路由 → 认证 → 端点授权 → 资源解析/授权 → 限制/超时 → handler | T0 直接调用 | 需要同一请求上下文、即时失败、严格顺序与身份一致性；用户请求延迟敏感 | 不应把同步请求路径整体异步 MQ 化；跨服务调用属于外部边界，另行设计 |
| 资源/身份查找：`ResourceDirectory`、`SessionRegistry`、`ConnectionRegistry`、`StreamRegistry` 查询/更新 | T0 直接调用 + 共享状态/锁或 actor | 需要读取最新状态并做原子决策；MQ 是日志不是实时 key-value 状态 | 多实例共享状态时使用共享存储/一致性服务；跨节点事件可使用 MQ，但查询仍走共享状态服务 |
| 单个流的读写/取消/背压：`StreamPipe`/ring、transport 边缘 | T1 进程内 ring/channel | 高频、低延迟、需要取消与背压；每条流是独立物理资源 | 无需跨进程 MQ；跨传输由 MPTP/transport 负责 |
| 房间公共消息广播/历史：`TopicLog` + fan-out | T2 进程内 topic/log（可把 `mptp_absmq` 作为语义接口，用内存实现） | 需要顺序、独立游标、历史、慢订阅者隔离；单机内不需要网络开销 | 需要持久化/多实例/外部消费者时，用 T3 broker 实现同一 `mptp_absmq` 接口 |
| 订阅者唤醒/通知（新消息、流关闭、取消） | T1 进程内 notify/watch/ring | 高频、轻量、需要立即唤醒；只需本地通知 | 跨进程时由 MQ 消费者或外部通知系统驱动；本地仍用轻量通知 |
| 会话撤销/连接清理/房间自动关闭等控制事件（同进程） | T1 进程内控制事件/notify；必要时 T0 直接调用 | 需要确定性/及时性（安全相关：注销后立即终止流）；本地简单可靠 | 多实例部署时跨节点广播撤销/生命周期事件（可用 MQ 控制 topic 或共享协调服务）；需注意撤销延迟/安全语义 |
| 配额/限流判定 | T0 进程内计数器/原子/租约；跨实例用共享原子存储/限流服务 | 决策必须同步、最新、低延迟；MQ 的最终一致性不适合作为计数主存 | 不把 MQ 当配额计数主存；可用 MQ 发布审计/限流事件 |
| 历史查询（`View`） | T0/T2 直接读 topic log/store | 读操作需要即时结果；与实时流同源 | 若底层日志由外部 MQ 提供，使用其读取接口；否则本地存储即可 |
| `Push` 用户输入 → 房间消息接受 | T0/T2 本地调用 `Publisher/TopicLog` | 需要快速接受/回执、顺序/背压、状态可见 | 当房间日志后端为外部 broker 时，由生产者通过 `mptp_absmq` send；仍需处理确认/失败/背压 |
| 观测/审计/分析事件 | T0/T1 本地日志/指标；如需要外部收集用 T3 | 本地观测不能拖慢请求；外部聚合可异步 | 需要跨进程持久投递/分析时用 MQ topic；避免无条件把所有日志都经 MQ |
| 创建/删除房间/主题等管理动作 | T0 进程内目录/管理服务（可选 T3 admin API） | 多为低频、管理操作，需一致结果 | 多实例/外部 broker 管理时通过 `mptp_absmq` admin/外部管理接口 |
| 跨服务事件/集成/外部消费者 | T3 外部 MQ（Iggy/Kafka 等），经 `mptp_absmq` 适配 | 需要跨进程、持久、解耦与独立消费进度 | 默认本地方案不跨进程；一旦需要跨服务即应走抽象 MQ |

### 3.3 推荐原则

1. **同步请求路径不 MQ 化**：认证、授权、资源解析、handler 的主调用链使用 T0 直接调用；
   把请求变成 MQ 事件会引入延迟、上下文丢失和错误语义复杂化。
2. **进程内高频通知优先 channel/notify/ring**：流边缘、订阅唤醒、流取消、会话撤销的本地
   级联使用 T1；它们需要低延迟/取消/背压。
3. **有顺序/历史/多订阅者语义时，用 T2 topic log**：即使当前是单进程，也建议抽象为
   `TopicLog`/`mptp_absmq` 语义，内存实现承担 T2 成本；不要在业务层维护多份队列。
4. **跨进程/持久化需求才引入 T3 MQ**：`mptp_absmq` 是接口规范，不应在实现上强制所有组件
   使用 Iggy/Kafka；仅当需要跨实例、持久化、外部消费者、独立消费进度时才绑定外部 broker。
5. **不要用 MQ 做同步状态/配额主存**：MQ 的强项是日志/事件流；身份、会话、资源目录、
   配额等需要最新一致状态，使用内存注册表/共享存储/一致性服务。跨节点时可用 MQ 广播
   状态变更事件，但权威状态仍需明确。
6. **安全相关撤销（注销/过期）优先确定性路径**：本地立即通过 T1 终止流；跨节点需要
   共享会话/撤销广播时，要评估 MQ 延迟与最终一致性是否可接受，不能只依赖“异步事件”。
7. **所有异步操作与取消/背压结合**：无论 T1/T2/T3，公开异步入口遵守 `TrMayCancel` 范式；
   流/日志/MQ 的等待点都必须能传播取消。
8. **通用抽象不放 demo 名称**：`RoomDirectory`/`RoomManager` 是应用特化；基础设施接口用
   `ResourceDirectory`/`LifecycleCoordinator`/`TopicLog`/`mptp_absmq` 一类名称。

## 4. 能力清单如何服务 T1.5 / 后续步骤

- T1.5 应把本报告的 `C-*` 与 T1.3 的 `R-*` 作为开放问题整理输入，重点列出：
  - `mptp_absmq` 是否成为独立 crate、是否需要实现/只做 trait 规范；
  - `TopicLog` 的默认实现是进程内内存日志还是外部 MQ 适配；
  - 慢消费者/保留/流错误/`Push` 回执等待确认策略；
  - 认证/授权/限额是否进入通用服务端框架，还是留给应用/中间件；
  - 多实例/跨进程的边界与部署假设（当前需求未要求，但能力清单需预留扩展点）。
- 步骤 3 应逐项核对：`C-*` 在现有 `mptp_msging`/`mptp_serving`/`rpc_core_v1`/`rpc_svc_macro`
  等中是否已有、部分具备或缺失；本报告不提前下结论。
- 对于每个 `C-*`，步骤 3 建议记录：能力归属层、覆盖 R、现状证据、缺口、候选实现边界
  （通用基础设施 / 应用特化 / 外部适配器）。

## 5. 仍需确认的设计问题

1. **`mptp_absmq` 的规范范围**：是否包含 Stream/Topic/Partition 层次，是否提供 Admin，
   是否保留 consumer group/rebalance 接口；当前只建议把 partition/group 作为可选/后期。
2. **`TrMayCancel` 与 MQ 语义细节**：send 取消后的确认/重试/幂等语义，poll 取消与 offset
   的关系，commit 的取消/失败边界。
3. **默认后端**：单机默认内存 `TopicLog` 是否实现 `mptp_absmq` 接口；外部 Iggy/Kafka
   适配器是后续独立 crate 还是应用层。
4. **通用基础设施的归属**：`TopicLog`/`ResourceDirectory`/`LifecycleCoordinator`/registries
   是放在 `mptp_serving` 扩展、独立 crate，还是应用层；`mptp_absmq` 与它们的关系需要明确。
5. **服务端自管理的验收范围**：配额/限流、可观测性、管理 API 是否属于框架核心需求，
   还是后续扩展（本报告按 P1/候选标注，不代表最终排期）。
6. **跨进程边界**：当前最小场景是单进程内存实现；多实例部署时的会话/撤销/消息/参与者
   协调策略未确定，不能无意中把 MQ 作为唯一一致状态来源。

## 6. 参考资料

- [Apache Iggy — Concepts](https://iggy.apache.org/docs/introduction/concepts/)：
  append-only log、Stream/Topic/Partition/Segment、offset、consumer group、polling；
- [Apache Iggy — High-level SDK](https://iggy.apache.org/docs/sdk/rust/high-level-sdk/)：
  producer/consumer、batch/linger、direct/background、backpressure、确认、poll/commit 策略；
- [Apache Iggy — Stream Builder](https://iggy.apache.org/docs/sdk/rust/stream-builder/)：
  producer/consumer 配置与默认值；
- [Apache Iggy — Architecture](https://iggy.apache.org/docs/introduction/architecture/)：
  服务端内部消息流、分片与内部通信的实现参照；
- [Apache Kafka — Documentation: Log](https://kafka.apache.org/documentation/#log)；
- [Apache Kafka — Documentation: Concepts](https://kafka.apache.org/documentation/#consumergroups)；
- [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md)、
  [`rpc-framework-pattern-model-20261219-1215.md`](rpc-framework-pattern-model-20261219-1215.md)。
