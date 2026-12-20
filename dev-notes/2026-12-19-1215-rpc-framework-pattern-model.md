# RPC 框架协议架构建模报告：重复需求模式、组件组合与 ASP.NET Core 参考

> 状态：**草案 v0.3（2026-12-19，未定稿）**。本报告是步骤 1 的独立参考报告，用于模式提取和
> 后续组件设计讨论，**不是最终设计，也不是 T1.3 的 `R-*` 正式需求清单**。
>
> 依据：
> [`2026-12-19-1006-rpc-framework-requirements.md`](2026-12-19-1006-rpc-framework-requirements.md)
> （T1.1/T1.2 场景与决定）、[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)、
> [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)。
> T1.3 的正式需求清单见
> [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)。
> 本报告中的组件名和类型名都是**候选概念**，不代表最终 Rust API、crate 归属或已实现能力。
>
> v0.2 按评审意见修订：按抽象层次重组组件职责表，区分**通用基础设施**与**demo/应用特化**
> （`RoomDirectory`/`RoomManager`/`RoomChannel` 只在 demo 层）；增加消息日志/Kafka 类抽象
> 分析，以及组件间通信模型（`Push` 消息如何到达房间的 `Pull` 流）。
>
> v0.3：按总纲统一分层口径，把旧的 `L0–L4` 替换为模式职责域；职责域只作模式分析，
> 不取代总纲的七个语义层，也不表示这些域都进入核心/P0。
>
> **分层口径（2026-12-19 同步）**：本报告早期使用的 `L0–L4` 已废止，改为下列**模式职责域**，
> 避免与根 `README.md` 的 crate 栈 `L0–L4` 或总纲 §1.4.3 的七个语义层混淆。职责域只用于
> 模式分析，不表示每个域都是 `mptp_rpc` 框架核心：
> - 协议传输域 → 协议与线格式 + 传输绑定与会话驱动；
> - 请求接入域 → 请求管线与服务端框架（业务 handler 属应用层）；
> - 消息数据面域 → 应用层/可选支撑，不默认核心；
> - 服务端控制域 → 应用层/可选支撑，不默认核心；
> - 存储适配域 → 应用层/可选附录。

## 0. 摘要

当前聊天室/表情包场景中反复出现的需求，可以归并为以下七类组件能力：

1. **单向流边缘**：每个流方向有独立的、带背压的字节或对象缓冲（类似于 `buffex.rs` 的
   SPSC ring），用于 `Push` 的客户端向服务端发送和 `Pull` 的服务端向客户端发送。
2. **消息日志/主题广播**：房间公共消息流由服务端组装，不是所有订阅者共享一个 MPTP 流；
   需要一个按 topic 有序、可被多个订阅者各自读取的消息日志结构，并支持慢订阅者。
3. **跨连接身份与客户端管理**：会话、连接、流、房间参与者是跨请求、跨连接的状态；
   需要服务端共享的注册表/中间件来认证身份、管理生命周期、定位重复订阅和撤销会话。
4. **资源授权**：资源（房间、表情包、会话）需要在解析后按“调用者 + 操作 + 资源”判断，
   不能把 `owner`/`admin`/`normal` 的分支都塞进业务 handler。
5. **策略中间件管线**：路由、认证、端点授权、资源授权、限流/配额、超时、错误处理、
   可观测性有稳定顺序和短路语义。
6. **资源生命周期**：房间自动关闭、会话删除终止流、连接断开清理、流所有权等，需要
   统一的登记/清理与取消传播。
7. **服务端自组织与消息中介**：受参与者约束的资源目录/生命周期管理、按 topic 的
   发布/订阅日志、组件之间的控制事件与消息路由——它们不直接响应某个用户 API，
   但支撑资源/会话/流/消息的组织与清理。

关键结论：

- **不能用 MPMC 作为房间广播结构**：MPMC 是竞争消费（一条消息只被一个消费者取走），
  不是每个订阅者都收到同一条消息；一个有界共享队列也无法让多个慢订阅者各自独立推进。
  应以**每个流方向的 SPSC 流边缘**加上**消息日志（TopicLog） + 每个订阅者的游标**（或独立的每订阅者
  队列）来组合。
- **聊天室的公共 `Pull` 流适合用“日志 + 游标”模型**：同一个 topic 日志既支持 `Pull` 实时
  订阅，也支持同 resource 的 `View` 历史分段读取；慢订阅者只落后自己的游标，不阻塞
  日志写入者或其他订阅者。
- **身份是跨连接管理的锚点**：`Session → Connection → Stream` 的登记、撤销和清理，
  以及“按用户/会话的限流/配额/重复订阅管理”，都必须建立在认证后的身份上，
  不能只按单条请求或匿名连接处理。
- **`RoomDirectory`/`RoomManager` 是 demo/应用层特化，不是 mptp_rpc 基础设施**：
  `RoomDirectory` 的通用本质是资源/topic 目录，`RoomManager` 的通用本质是受参与者/
  引用约束的生命周期协调，`RoomLog`/`RoomChannel` 的通用本质是有序消息日志/主题
  （`TopicLog`）。这些通用能力值得作为 mptp_rpc 的服务端基础设施候选抽象；
  “房间最后参与者离开即关闭”和“room 作为 topic 名”属于应用策略。
- **消息队列抽象（Kafka 类）值得部分借鉴**：服务端需要有 topic/log、发布/订阅、
  独立消费游标、保留/历史、慢消费者策略和可插拔后端；但 Kafka 的分区、复制、
  consumer group/rebalance 等是规模化/高可用特性，不是当前聊天室场景的必需能力。
  协议层不应出现 Kafka/topic 概念。
- **ASP.NET Core 最值得借鉴的是关注点分离和授权分派**：路由与端点元数据、认证、
  授权、资源级授权（`IAuthorizationService`）、按身份/端点的限流、请求超时、
  异常/状态码处理、日志；而 SignalR 的组不是安全边界、组关系不跨重连保留、
  SignalR 流是点对点且缺乏端到端背压，不能直接当作 MPTP 的广播/流模型。

---

## 1. 建模方法与范围

### 1.1 需求输入

- T1.1：`DESIGN_BLUEPRINT` 的框架使用者模型与 `B-*` 需求线索；
- T1.2：聊天室场景的操作（`S-OP-*`）、流程图（`S-E2E-*`）、已确认决定与剩余问题
  （`S-Q-*`）、ASP.NET Core 观察点（`S-OBS-*`）。

### 1.2 建模原则

1. **先找重复模式，再定义组件**：一个组件应服务多个操作/需求，而不是为每个 API 单独
   造一套实现。
2. **区分逻辑流与物理流**：房间公共消息流是逻辑上的广播流；每个订阅请求各有一条
   物理 MPTP 流。服务端组装的逻辑流不是客户端共享的那条 MPTP channel。
3. **区分控制面与数据面**：身份、会话、连接、房间、订阅、限额等属于控制面/生命周期；
   消息内容、流项、历史读取属于数据面。
4. **明确所有权与生命周期**：谁拥有资源、谁负责清理、谁在会话失效时撤销什么。
5. **不预设最终 crate/API**：本报告按职责建模，组件最终属于 `mptp_serving`、
   `rpc_core_v1`、独立 crate 还是应用层，留待后续判断。

---

## 2. 从需求中提取的重复模式

| 模式 | 需求证据（节选） | 重复出现的形式 | 抽象 | 朴素方案的问题 |
| --- | --- | --- | --- | --- |
| P1. 单向流边缘与背压 | `S-OP-11`/`S-OP-12`、`S-Q-04`、`S-Q-08` | `Pull` 回复后缀、`Push` 请求后缀；一条流只承载一个方向/方法 | `StreamPipe`/有界 ring：每方向一个生产者、一个消费者 | 用一个共享的 MPMC 通道承载多个方向/多个客户端，产生竞争、争用和错误的消费语义 |
| P2. 一对多广播与慢订阅者 | `S-OP-11`、`S-Q-08`、`S-Q-16`、`S-OBS-02` | 一个房间多条订阅流；一个 `Push` 发送广播给所有订阅者 | 房间广播结构：共享日志 + 每订阅者游标，或每订阅者有界队列 | 有界共享队列一满就会阻塞/丢弃所有消费者；MPMC 不能保证广播 |
| P3. 实时流与历史同源 | `S-OP-10`、`S-Q-02`、`S-Q-05` | `Pull /rooms/{id}/events` 与 `View /rooms/{id}/events` 访问同一 resource | 有序日志（seq）+ 按范围读取；实时订阅是同一日志的游标读取 | 历史和实时各存一份，可能出现顺序、内容不一致；补历史与实时交接困难 |
| P4. 跨连接身份与客户端管理 | `S-OP-03`、`S-Q-07`、`S-Q-08`、`S-Q-15` | 会话撤销关闭多条流；多连接/多标签页；重复订阅；房间参与者 | `SessionRegistry` + `ConnectionRegistry` + `StreamRegistry`（身份为锚点） | 只在单请求内认证，无法在注销/过期时撤销旧流，也无法按用户统计/管理 |
| P5. 资源授权 | `S-OP-03`、`S-OP-08`、`S-Q-06`、`S-Q-14` | 会话删除（本人/管理员）、表情包删除（所有者） | 端点认证 + 资源解析 + 资源授权（调用者/操作/资源） | 在每个 handler 里写 `if admin ... else if owner ...`，规则分散、难复用、易漏 |
| P6. 资源生命周期 | `S-OP-09`、`S-Q-01`、`S-Q-12` | 房间在最后参与者离开/断线后关闭；取消/断开清理 | `ResourceDirectory` + 参与者集合 + 取消/清理钩子 | 依赖请求返回或连接 GC；漏清理订阅和缓冲；房间残留 |
| P7. 横切策略链 | `S-Q-10`、`S-OBS-01`、S-OP-03/08 | 400 状态映射、401/403、认证与限流/超时/日志 | 有顺序的中间件/管线：路由→认证→端点授权→资源解析→资源授权→限制→handler | 机制分散到业务代码；顺序/短路不一致；流式响应开始后无法再改状态码 |
| P8. 方法与资源表示 | `S-OP-10`/`S-OP-11`（同 resource）、`S-OP-03`（`Drop`）、`S-OP-12`（`Push`） | 一个 resource 多个访问方法；不同方法有多种表现（历史/实时/删除/发送） | 方法与资源解耦：`Endpoint` + 方法集 + 资源处理 | 用路径和 handler 一一硬编码，无法表示同 resource 的 View/Pull、方法不允许、共享授权 |
| P9. 服务端自组织与消息路由 | `S-OP-09`、`S-OP-12`、`S-Q-07`、`S-Q-15`、`S-OBS-03` | 用户 `Push` 消息如何到达 room；房间最后参与者关闭；会话撤销关闭流；组件间通知 | `ResourceDirectory`/`TopicLog`/`LifecycleCoordinator` + 控制事件/通知 | handler 直接操作房间对象或全局 map；组件隐式耦合，难以扩展、撤销和清理 |

### 2.1 模式的进一步归纳

- **P1、P2、P3 可以组成“消息中介数据面”**（聊天室是其中一种应用）：`StreamPipe` 负责单条物理流的背压，`TopicLog`
  负责顺序/历史/广播，`SubscriberCursor` 负责每个订阅者的进度；`Push` 通过
  `StreamPipe` 读取，接受后写入 `TopicLog`，再由分发器驱动各订阅者。
- **P4、P5、P6 可以组成“服务端控制面/客户端管理”**：身份、会话、连接、流、房间和
  资源授权共享同一个身份锚点；资源生命周期在控制面中维护。
- **P7 是这两者的统一入口**：外部请求先经过统一的管线，再进入数据面或资源 handler；
  控制面通过共享注册表提供跨连接状态，不是让每个连接各自维护一份。
- **P8 决定 P5/P6 的触发方式**：路由后得到方法集与端点元数据，资源授权按实际资源执行；
  同一个 resource 上 `View`/`Pull` 共享资源定位逻辑，但走不同的响应方式。
- **P9 说明服务端自组织不是“房间”独有的**：资源目录、参与者约束的生命周期、主题
  日志和控制事件是通用基础设施需求；聊天室只是这些通用机制的一个应用实例。

---

## 3. 分层组件模型

> 上一版组件表把直接响应请求的机制、流/消息数据面、服务端控制面以及聊天室 demo 的业务
> 名称混在同一个表中。本版按层拆分，并明确“通用基础设施”与“demo/应用特化”的边界。
> `RoomDirectory` / `RoomManager` / `RoomChannel` 视为应用特化；通用基础对应为
> `ResourceDirectory` / `LifecycleCoordinator` / `TopicLog`（详见 §3.3）。

### 3.1 职责域总览

| 模式职责域 | 直接服务的对象 | 通用基础设施（mptp_rpc 应评估） | demo/应用特化（不进入协议核心） |
| --- | --- | --- | --- |
| 协议传输域 | 外部客户端看到的 MPTP 访问方法、请求/回复、suffix 流、状态/头 | 访问方法、前缀/体/状态/头、类型头、会话/流驱动、传输绑定 | 聊天消息/表情包等业务数据类型 |
| 请求接入域 | 直接响应一次客户端操作（View/Post/Drop/Pull/Push） | EndpointRouter、RequestPipeline（中间件顺序/短路）、AuthN、端点授权、资源解析/授权、请求与流的错误/超时收尾 | 房间、消息、表情包、登录登出等端点及业务 handler |
| 消息数据面域 | 服务端内部/跨连接的数据传递、发布订阅、历史读取 | StreamPipe（有界 ring）、TopicLog/MessageLog（seq、追加、保留）、Publisher/Consumer/Cursor、Notify/Watch、慢消费者策略 | 把 room 映射为 topic、聊天消息格式、房间历史保留策略的具体配置 |
| 服务端控制域 | 服务器内部自管理：身份、连接、流、资源目录、参与者、撤销、清理、配额 | ResourceDirectory/TopicRegistry、SessionRegistry、ConnectionRegistry、StreamRegistry/StreamHandle、LifecycleCoordinator/ParticipantTracker、Event/Notify、QuotaManager、Observability | RoomDirectory/RoomManager（房间创建/查找、房间参与者策略、最后参与者离开后的关闭策略） |
| 存储适配域 | 把内部抽象接到具体实现或外部系统 | TrMessageLogBackend/TrSessionStore/TrBlobStore、传输适配器 | 内存实现、最小演示配置 |

### 3.2 各域组件职责

#### 协议传输域

| 组件（候选名） | 通用职责 | 约束/现状 |
| --- | --- | --- |
| `ProtocolVocabulary`（已有 `abs_mptp`/`mptp_wire`） | 访问方法、状态码、标准头、类型头、请求/回复前缀、体与 suffix 流语义 | 只定义协议词汇/形状，不包含聊天室/表情包语义 |
| `StreamSessionDriver`（已有 `mptp_smux` 等） | 驱动一次请求的前缀/体/suffix/半关闭/取消顺序；绑定连接与 channel | 传输绑定层；不负责路由、授权、房间广播 |

#### 请求接入域（直接响应客户端）

| 组件（候选名） | 通用职责 | 状态/输出 | demo/应用特化 |
| --- | --- | --- | --- |
| `EndpointRouter`（已有 `mptp_serving` 能力） | 匹配 resource pattern + 方法集，产生端点元数据；处理方法不允许/根兜底 | 装配期只读路由表 | 房间事件、表情包、认证等路由表 |
| `RequestPipeline` | 按固定顺序执行中间件：认证、端点授权、资源解析/授权、限制、超时/错误边界、handler；负责短路与收尾 | 装配期中间件顺序/策略；请求级上下文 | 具体策略配置（如房间订阅必须登录） |
| `AuthN` / `IdentityContext` | 从 Cookie/凭据得到会话与身份（含角色/过期/撤销） | 请求/流上下文中的身份；挑战信息 | 登录/注册/管理员会话来源 |
| `EndpointAuthZ` | 端点级策略（如必须登录、角色/scope）与 401/403 语义 | 允许/挑战/拒绝 | 订阅/发送/上传/删除等端点策略 |
| `ResourceResolver` | 按路径/操作定位资源：房间、表情包、目标会话等；可委托服务端控制域目录 | 资源句柄/资源描述 | room_id → topic 的映射；表情包/会话查找 |
| `ResourceAuthorizer` | 给定 `Caller + Operation + Resource` 做资源级授权 | Allow/Forbid | 会话本人/管理员、表情包所有者等策略 |
| `RequestPolicy`（deadline/error boundary） | 普通请求的 deadline、取消、状态码/错误收尾；长流另行处理 | 请求级取消/超时 | 请求超时与流寿命/空闲策略的具体值 |
| `Handler` / `Controller`（应用层） | 实现具体业务操作、读写资源、调用消息数据面域发布/订阅 | 业务结果 | 聊天室/表情包/认证等全部业务 handler |

> 请求接入域直接面向用户请求；其中 `Handler` 的业务语义属于应用层。通用框架只提供路由、管线、
> 授权、资源解析/授权和集成点，不应内置“房间”或“表情包”概念。

#### 消息数据面域（服务端内部的数据传递）

| 组件（候选名） | 通用职责 | 关键状态 | demo/应用特化 |
| --- | --- | --- | --- |
| `StreamPipe` / `BoundedRing` | 每条流方向的独立有界缓冲、背压、取消、关闭、错误 | 容量、积压、waker、关闭状态 | 客户端 `Push` 的 ring；`Pull` 的发送 edge |
| `TopicLog` / `MessageLog` | 命名主题的有序追加日志：`seq`/offset、保留策略、按范围读取、历史复用 | 消息日志、下一个 `seq`、保留范围 | 每个房间一个 topic；聊天消息类型与保留配置 |
| `Publisher` / `Producer` | 向指定 topic 发布记录；返回结果/序号；与订阅者解耦 | 生产者句柄/发布结果 | 用户 `Push` 接受消息后的发布路径 |
| `Subscriber` / `Consumer` + `Cursor` | 以独立游标读取 topic 日志；等待新记录/读取范围；支持多个订阅者独立推进 | 每个订阅者的游标/订阅身份 | 每个 `Pull` 订阅者的读进度 |
| `SlowConsumerPolicy` | 满队列/落后游标的策略：block/drop-oldest/drop-new/disconnect/重同步 | 策略配置 | `S-Q-16` 待定 |
| `StreamIngress` / `StreamEgress` | 把 MPTP suffix 流的 `StreamPipe` 与 `Publisher`/`Consumer` 连接；读写 typed item | 流与日志/订阅的桥接状态 | 聊天消息编解码/校验、房间 topic 选择 |
| `Notify` / `Watch` | 日志追加/状态变化通知；等待新记录、取消、合并唤醒 | 订阅通知状态 | 房间 topic 的发布通知 |
| `MessageLogBackend`（适配接口） | 具体存储/中介实现（内存、Kafka、其他） | 由实现决定 | Demo 内存实现 |

> 消息数据面域的 `TopicLog` 是通用“按 topic 有序日志”的抽象，不绑定聊天室；房间只是应用对 topic
> 的使用方式。Kafka 式的 topic/log/offset/retention 可在这里作为外部后端映射，但分层
> 与协议语义不依赖 Kafka（详见 §4.5）。

#### 服务端控制域（服务器内部自管理）

| 组件（候选名） | 通用职责 | 关键状态/事件 | demo/应用特化 |
| --- | --- | --- | --- |
| `ResourceDirectory` / `TopicRegistry` | 维护“名字/标识 → 资源/topic 句柄”的目录；创建、查找、关闭 | 目录表、资源句柄、关闭状态 | RoomDirectory（room_id → 房间/TopicLog） |
| `SessionRegistry` | 会话/用户/角色/过期/撤销；提供会话到连接/流的索引 | 会话表、撤销事件 | 登录会话、管理员会话 |
| `ConnectionRegistry` | 连接归属（会话/用户）、连接上的流、连接关闭清理 | 连接表、关闭事件 | 浏览器连接模型 |
| `StreamRegistry` + `StreamHandle` | 流类型（Pull/Push）、所有者（会话/连接/用户）、取消/关闭；建立/反登记 | 流表、流状态 | Pull/Push 流的所有权 |
| `LifecycleCoordinator` / `ParticipantTracker` | 受参与者/引用计数管理的资源生命周期；最后一个参与者离开等事件；通用关闭机制 | 参与者集合、引用计数、关闭事件 | RoomManager 的“最后参与者离开/断线后关闭房间”策略 |
| `ControlEventBus` / `Notify` | 组件间控制事件发布/订阅：会话撤销、资源关闭、流关闭等 | 事件订阅表/事件流 | 注销使流终止、房间关闭通知 |
| `QuotaManager` | 按身份/会话/房间聚合连接数、流数、速率、并发等限制 | 计数/租约/配额 | 具体限额值与策略 |
| `Observability` | 连接/会话/流/资源/发布/丢弃/关闭等生命周期事件 | 日志/指标/追踪钩子 | 演示/测试观察入口 |

> `RoomDirectory`/`RoomManager` 不是 mptp_rpc 的基础设施名称；它们是服务端控制域通用机制在聊天室
> demo 中的具体策略。`LifecycleCoordinator` 只提供“如何受参与者约束地管理生命周期”，
> “最后参与者离开后关闭房间”是应用策略。

#### 存储适配域

| 组件（候选名） | 通用职责 | 说明 |
| --- | --- | --- |
| `TrMessageLogBackend` / `TrTopicStore` | 把 `TopicLog` 接口接到内存、Kafka、Redis 或其他消息系统 | 保持消息数据面域语义（seq/offset、订阅游标、保留、背压/通知）可被适配 |
| `TrSessionStore` / `TrBlobStore` | 会话记录、表情包内容等持久化适配 | 不属于协议词汇 |
| Transport adapters | 把连接/流映射到具体多流传输 | 不改变 MPTP 语义 |

### 3.3 demo 名称与通用基础设施的对应

| demo/先前候选 | 本质需求 | 通用抽象 | 模式域 | 归属建议 |
| --- | --- | --- | --- | --- |
| `RoomDirectory` | 按房间标识定位到房间资源/topic；房间的存在性 | `ResourceDirectory` / `TopicRegistry` | 服务端控制域 | 目录机制应是通用基础设施；room 命名/语义是应用层 |
| `RoomManager` | 房间参与者集合、最后参与者离开/断线后关闭、清理 | `LifecycleCoordinator` / `ParticipantTracker` + 控制事件 | 服务端控制域 | 生命周期协调是通用机制；“最后参与者关闭房间”是应用策略 |
| `RoomChannel` / `RoomLog` | 多订阅者有序广播、历史、慢订阅者、保留 | `TopicLog` + `Publisher` / `Subscriber` / `Cursor` | 消息数据面域 | 消息日志/发布订阅是通用基础设施；room 是 topic 的一种应用命名 |
| `Room` | 聊天室业务资源 | 无固定通用语义；作为应用资源挂在目录上 | 应用层 | 不进入 mptp_rpc 协议/框架核心 |
| `PushIngress` / `MessageValidator` | 读取用户发送流并校验消息 | `StreamIngress` + 应用校验策略 | 消息数据面域/请求接入域 | 流的读取/背压机制通用；消息格式/校验属于应用 |
| `QuotaManager` | 按身份/连接/流/房间限制 | `QuotaManager` / `LimitRegistry` | 服务端控制域 | 通用扩展点；具体限额和是否启用是策略 |
| `ResourceAuthorizer` | 调用者对资源的操作权限 | `ResourceAuthorizer` | 请求接入域/服务端控制域 | 通用扩展点；策略为应用/安装配置 |

### 3.4 组件间通信模型

组件之间不共享任意可变状态，也不让 handler 直接操作订阅者队列；主要通信方式如下：

| 通信路径 | 形式 | 概念接口/方向 | 说明 |
| --- | --- | --- | --- |
| 请求管线 | 直接异步调用（同一请求上下文） | `RequestPipeline → ResourceResolver/EndpointAuthZ/ResourceAuthorizer → Handler` | 路由/认证/资源解析/授权/限制在进入 handler 前完成；由装配期确定顺序 |
| 发布消息 | 异步调用（生产者与消费者解耦） | `Publisher.publish(topic, record) → TopicLog` | 返回发布结果/序号；不直接调用订阅者；由 topic 串行化并通知 |
| 订阅/读取 | 游标读取 + 等待通知 | `Subscriber/Cursor → TopicLog.read(cursor)` → `StreamPipe` | 每个订阅者独立推进；慢订阅者停在自身游标/管道，不阻塞发布者 |
| 控制事件 | 类型化事件/通知订阅 | `SessionRegistry → SessionRevoked` → `ConnectionRegistry/StreamRegistry/ResourceDirectory` | 撤销/过期/关闭等自组织事件；避免跨组件隐式共享状态 |
| 生命周期 | 参与者/引用计数 + 关闭事件 | `LifecycleCoordinator/ParticipantTracker → LifecycleEvent` | 应用策略（如最后参与者离开则关闭 topic/房间）订阅并执行 |
| 配额/限制 | 同步/异步租约获取与释放 | `RequestPipeline/StreamRegistry → QuotaManager` | 按身份聚合；请求结束/流关闭时释放；跨连接共享计数 |
| 外部后端 | trait 实现/适配器 | `TopicLog`/`MessageLogBackend`、`SessionStore`、`BlobStore`、transport | 组件只依赖通用接口；内存实现用于 demo/测试，Kafka 等作为可选适配器 |

**例：一条用户 `Push` 消息如何到达房间的 `Pull` 流**

1. 浏览器打开该用户自己的 `Push` 流；入口经 `RequestPipeline` 认证得到 `Caller/Session`，
   解析 `/rooms/{room_id}/messages` 的应用资源；应用层 `RoomDirectory`（或其使用的
   `ResourceDirectory`）把 `room_id` 定位到该房间的 `TopicLog` 句柄。
2. `StreamIngress` 从请求 `StreamPipe` 读出消息项；应用层校验内容与发送者（发送者来自会话，
   不用客户端字段），然后调用 `Publisher.publish(room_topic, record)`。
3. `TopicLog` 对房间 topic 分配 `seq`/offset、写入有序日志、发出追加通知；它不直接调用
   订阅者，也不等待慢订阅者。
4. 每个 `Pull` 订阅者的 `Subscriber/Cursor` 从 `TopicLog.read(cursor)` 读取新记录，经
   自己的 `StreamPipe` 写回 wire。发送者若已订阅该房间，自会在自己的订阅游标中看到
   回显（`S-Q-03`）。
5. `Push` 流结束/取消只停止该用户的输入；已接受记录已在 `TopicLog` 中（`S-Q-05`）。
   如果某个订阅者读不过来，只有它的游标/管道落后（`S-Q-16` 决定策略），不阻塞发布者
   和其他订阅者。

## 4. 数据面深入：流、广播日志与慢订阅者

### 4.1 为什么不是 MPMC

MPMC（Multiple Producer, Multiple Consumer）在本工作区的 [`mpmc-chan`](../../mpmc-chan/README.md)
是一个有界、带背压的竞争消费通道。它适合“多个生产者、多个消费者共同处理一批任务”的
工作队列；但房间公共消息流的需求不同：

1. **广播语义**：每个房间订阅者都必须收到同一条消息；MPMC 中一条消息只会被一个消费者
   取走（消费者竞争），不是 fan-out。
2. **慢消费者的隔离**：一个有界 MPMC 队列如果满了，生产者通常要等待或统一丢弃，
   慢消费者会影响所有生产者/消费者；房间广播需要每个订阅者独立推进，慢的订阅者不应
   阻塞房间日志写入者或其他订阅者。
3. **游标和恢复**：聊天室需要知道每个订阅者读到哪条消息、是否能补历史；共享队列没有
   每订阅者进度，无法自然表达历史补发/重连。
4. **流所有权**：一条 MPTP 流只承载一个 `Pull` 或一个 `Push`；公共消息流不是一条共享
   channel，而是服务端组装出来、投递到多个独立流的逻辑流。

因此：
- **单条流的方向边缘**用 SPSC（单生产者、单消费者）的有界 ring/pipe 即可（类似
  `buffex.rs` 的 ring 模型）；不需要为它引入 MPMC 的竞争语义。
- **房间广播**需要明确的一对多结构：共享日志 + 每订阅者游标，或每订阅者独立有界队列；
  不是单个 MPMC 队列。

### 4.2 两种候选广播结构

#### 方案 A：共享日志 + 每订阅者游标（推荐重点评估）

```text
TopicLog:
  seq: u64
  records: [ seq=1, seq=2, seq=3, ... ]   // 有序、追加、可保留历史
  subscribers: { Sub1(cursor=2), Sub2(cursor=1), Sub3(cursor=3) }

发布者: append(record) -> 分配 seq、写日志、通知订阅者
订阅者: read_from(cursor) -> 从日志读取 (cursor, ...] -> 写入自己的 StreamPipe
```

- 写一次，所有订阅者共享日志记录；订阅者各自持有游标。
- 慢订阅者只是游标落后，不阻塞日志追加者或其他订阅者。
- 与 `View` 历史天然同源：历史读取就是“从指定 seq 范围读取 TopicLog”。
- 慢订阅者落后超过保留范围时，需要 gap/重同步策略（关闭订阅、提示缺口、或用历史
  重新定位）；日志保留上限/内存配额需要配置。
- `Pull` 流只是把日志读取结果写入该订阅者自己的 `StreamPipe`；其本身不另存一份
  历史。

#### 方案 B：每订阅者独立有界队列/ring

```text
PerSubscriberQueues:
  subscribers: [
    Sub1: BoundedQueue<MessageRef>(cap=...)
    Sub2: BoundedQueue<MessageRef>(cap=...)
    ...
  ]
发布者: for each subscriber -> try_push(record)
```

- 隔离性直接：每个订阅者有自己的容量和慢消费者策略；内存上界可预测。
- 每个订阅者是 SPSC（一个广播器写入，一个消费者读取）或“单写多读”包装；不需要 MPMC。
- 慢消费者策略明确：满时 `DropOldest`/`DropNew`/`Disconnect`/`Block`（但不应阻塞
  其他订阅者）；`Block` 会把广播器拖住，不适合公共聊天流。
- 与历史的一致性需要额外维护：`TopicLog`/消息库仍需存在，用于 `View` 历史与
  慢订阅者恢复；不能只靠订阅者队列。

#### 推荐的关系

- **房间消息存储/历史 + 实时广播**优先评估方案 A：一个 `TopicLog` 同时服务 `Pull`
  实时、`View` 历史和慢订阅者恢复。
- 每条物理流的发送仍使用 `StreamPipe`（SPSC ring）做有界缓冲与背压；方案 A/B 解决的是
  “房间到多个订阅者的分发”，`StreamPipe` 解决的是“一个订阅流到网络”的流量控制。
- 如果后续发现日志保留成本/隔离要求不适合方案 A，可以退到方案 B 的每订阅者有界队列
  + 独立历史存储；但该决定应公开记录，不应让业务层猜。
- 该选择与 `S-Q-16`（慢订阅者策略）相关；本报告只提出候选结构，不代替最终需求确认。

### 4.3 流边缘：`StreamPipe` / 有界 ring

候选职责：

- 每个流方向一个独立的有界缓冲；
- 支持生产者/消费者异步等待、取消、关闭、错误状态；
- 暴露容量、当前积压、写入等待/读取可用等语义；
- `Push` 读取端使用 ring 背压，客户端写不进去时等待（或由上层策略取消），不会无限
  消耗服务端内存；
- `Pull` 写入端同样有界；当订阅者消费不过来时，背压停在该订阅者自己的流边缘，
  再由 `SlowConsumerPolicy` 决定丢弃、断开或等待；
- 传入对象可以是消息引用/共享记录；避免每条订阅者复制大 payload（具体共享指针/
  allocator 由实现阶段决定）。

> `buffex.rs` 的 ring 是字节导向、SPSC 的安全前提；适配器文档明确说明收发双工要两个
> ring。这里的 `StreamPipe` 是在该原理上的对象/消息流抽象，不应假定它就是现成类型。

### 4.4 顺序、游标与 Echo

- **顺序来源**：`TopicLog` 是房间内唯一的 `seq` 分配点；所有订阅者看到
  同一 `seq` 顺序。并发 `Push` 以服务端接受顺序为准，不信任客户端时间戳。
- **历史与实时**：`View` 读 `[from, to]` 范围；`Pull` 从订阅时刻的游标开始（或显式
  指定起点，若后续确认 `S-Q-13`）；两者读取同一日志。
- **Echo**：发送者的 `Push` 流只负责提交；消息被接受并写入日志后，发送者如果订阅了
  该房间的 `Pull` 流，会在自己的游标读取中自然看到自己的消息。`Push` 不承担公共消息
  回显。
- **失败**：`Push` 流中非法消息的回执/终止语义仍待定（`S-Q-16`/`S-Q-17`）；不得因此
  回滚已经进入日志的已接受消息（`S-Q-05`）。

### 4.5 是否需要对类似 Kafka 的消息队列能力抽象

从分层看，聊天室需要的不是“聊天室管理器”，而是一组**服务端消息中介与自组织能力**：
按 topic/name 追加有序日志、分配 offset/seq、多个订阅者按各自游标读取、按保留策略保留
历史、发布者与消费者解耦、支持慢订阅者。这与 Kafka 的核心模型高度重叠：Kafka 的
topic 是多生产者/多订阅者的有序事件流，事件按配置保留而不是消费即删，消费者读的是
log 中的 offset（[Kafka documentation: log](https://kafka.apache.org/documentation/#log)、
[Kafka documentation: concepts](https://kafka.apache.org/documentation/#consumergroups)）。

但需要严格区分层次：

1. **MPTP 协议层**：客户端仍看到访问方法、资源路径和 suffix 流；协议不暴露 topic、
   partition、consumer group 等 broker 概念。Kafka 适配不能污染 `abs_mptp`/`mptp_wire`
   的协议词汇。
2. **服务端基础设施层**：`TopicLog`/`MessageLog` 是值得评估的通用抽象。它需要的当前
   能力是：命名 topic、追加、按 seq/offset 读取范围、独立订阅游标、保留策略、
   通知/等待、取消/关闭、可插拔后端。`Room` 只是应用层把“房间”映射为 topic 的示例。
3. **Kafka 等外部适配器**：可以作为 `TrMessageLogBackend` 的实现之一，但不应反向要求
   协议/业务层理解 Kafka 的 API 或部署拓扑。

**Kafka 能力与当前场景的取舍**：

| Kafka 能力 | 当前聊天室场景是否需要 | 说明 |
| --- | --- | --- |
| topic 作为命名事件流 | 需要对应：room/room log 是 topic 的一个应用实例 | 通用名建议 `TopicLog`/`MessageLog`，不要用 `Room*` 命名基础设施 |
| 多生产者/多订阅者、生产者消费者解耦 | 需要：多个用户 `Push` 写入、所有 `Pull` 订阅者读取 | 发布者不直接调用订阅者 |
| 按 offset/seq 读取、保留/重放 | 需要：`View` 历史与慢订阅者恢复 | seq/offset 同时服务历史与实时 |
| 保留策略（时间/大小） | 需要（配置化）：内存“数据库”也需要有界策略 | 具体数值/历史保留由应用配置，待 `S-Q-12` 等确认 |
| partition/分片 | 当前最小场景不需要 | 未来规模化可放在后端实现，不应进入协议 |
| replication/高可用、cluster/controller | 当前最小场景不需要 | 未来部署/后端问题 |
| consumer group、rebalance、offset commit | 当前最小场景不需要，且语义不同 | 聊天室每个订阅者要收到**全部**消息，是各自独立游标，不是 group 内分摊消费 |
| Kafka Connect/Streams 等生态 | 不需要 | 不属于 mptp_rpc 核心 |

**结论与建议**：

- 可以把“消息日志/topic 抽象 + 可插拔后端”列为 mptp_rpc 服务端基础设施的候选需求/扩展点；
  但当前不要求实现完整 Kafka 兼容层、broker 集群或 consumer group。
- 具体归属（`mptp_serving` 扩展、独立 crate，还是先由应用层实现）需要在 T1.3/后续设计中
  讨论；协议层不依赖外部消息队列。
- 如果现在只写一个 demo 的 `RoomLog` 而不抽出通用语义，未来其他资源（非聊天）需要
  类似广播/历史时又要重新设计；因此组件命名和接口应围绕 `TopicLog`/`MessageLog` 等
  通用概念，room 只是应用映射。
- 这也解释了“服务端自组织”中的隐藏需求：会话/连接/流/资源目录、生命周期协调、
  发布订阅日志、控制事件与配额，都是可独立于聊天室复用的基础设施；是否把它们做成
  框架 crate/API，需要后续需求/缺口分析决定。

---

## 5. 控制面深入：身份、跨连接客户端管理与资源限制

### 5.1 身份是跨连接状态的锚点

建议的关系：

```text
User (role)
  └─ Session(session_id, expires, revoked)  ← 认证凭据（Cookie/AuthToken）
       └─ Connection(conn_id)                ← 物理连接/peer
            └─ Stream(stream_id, kind)      ← Pull / Push / 其他流
                 └─ (Pull) Resource subscription (demo: room) → ResourceDirectory/TopicLog cursor
                 └─ (Push) per-user message submission → TopicLog
```

关键点：

- **Session 是跨连接的身份**：同一用户可能有多个连接/标签页；撤销 session 应能定位并
  终止其连接/流。
- **Connection 是生命周期边界**：连接断开要清理其全部流；但“用户离开房间”和“连接
  断开”不一定等价，房间参与者定义仍需按 `S-Q-12` 明确。
- **Stream 是请求资源**：每条流登记类型、方向、所有者（会话/连接/用户）、取消状态；
  流关闭/取消要反登记。
- **身份在流建立时固定**：`StreamHandle` 记录创建时的会话/用户；会话被撤销后，关联流
  立即终止（`S-Q-07`），而不是等流自然结束。

### 5.2 跨连接客户端管理中间件（候选职责）

它不是某一个单独的 `struct`，而是一组围绕连接/会话的共享服务与钩子：

1. **认证接入**：从 Cookie/凭据解析 session/principal；拒绝已撤销/过期会话；把身份放入
   请求/流上下文。
2. **连接登记**：连接建立时登记 `ConnectionRegistry`；连接关闭时移除并触发清理。
3. **流登记**：流建立时创建 `StreamHandle` 并登记到 `StreamRegistry`，关联 session/
   connection/user；流结束/取消时反登记。
4. **资源参与者登记（demo 中为房间参与者）**：`Pull` 订阅成功时把连接/用户加入
   `ResourceDirectory` 的参与者集合；取消/断开时移除；最后参与者离开触发资源关闭
   （demo 中为房间关闭，与 `S-Q-12` 的定义一致）。
5. **会话撤销级联**：`Drop /auth/session`、过期/注销触发 `SessionRegistry` 撤销，
   进而关闭该会话关联的连接/流；从房间参与者集合移除，必要时触发房间关闭。
6. **资源限制/配额**：把“当前用户/会话/房间”对应的连接数、流数、订阅数、消息速率等
   作为跨连接计数；计数器由共享服务持有，而不是散落在每个连接对象里。

### 5.3 与资源限制的关系

- **限流/配额必须按身份聚合**：同一用户多连接、多标签页共享配额，不能每个请求/连接都
  从一个新计数器开始；认证必须发生在按身份分区的限制之前。
- **区分限制维度**：
  - 请求速率/并发：适用于 `View`/`Post`/`Drop`/`Call` 等请求；
  - 流数量/连接数：适用于 `Pull`/`Push` 长连接，需要“持有租约直到流关闭”；
  - 消息速率/大小：由 `Push` 入口按发送者/房间计量；
  - 资源参与者/订阅数（demo 中为房间参与者/订阅数）：由 `ResourceDirectory` 维护，
    资源自动关闭（demo 中为房间关闭）的判定使用它。
- **超时区分**：普通请求可以用 deadline/超时中间件；长流不能套用普通请求超时，需要
  单独的**流空闲超时/最大寿命/背压策略**。ASP.NET Core 文档也明确提醒：WebSocket、
  静态文件等场景需要不同的超时限制；通用超时不能直接覆盖所有长连接
  （见 [Request timeouts middleware](https://learn.microsoft.com/en-us/aspnet/core/performance/timeouts?view=aspnetcore-10.0)）。
- **限制的失败语义**：限流/配额超限应有明确状态/关闭语义；流已建立后无法再改写响应
  状态，必须走流的错误/关闭协议或关闭连接（这与请求阶段错误不同）。

### 5.4 重复订阅与流所有权

- 一个 MPTP 流只能承载一个 `Pull` 或一个 `Push`（客户端保证，服务端校验/处理）。
- 重复订阅（同一用户、多标签页、多房间）需要按认证身份组织：是拒绝第二条、共享一个
  游标，还是各自独立订阅、去重 fan-out，属于服务端策略（`S-Q-15`）。
- `StreamRegistry` 保存用户/会话到流的映射，是执行该策略和撤销级联的位置；不能只把
  它写进某个请求的局部变量。
- 特别记录见 T1.2 §3.6.4：公共流由服务端组装、用户 `Push` 流属于本人，两者不能混为
  一条流。

---

## 6. 资源授权与调用者差异

### 6.1 `Drop /auth/session` 的模式

需求：未登录拒绝；普通登录用户只能删除自己的 session；管理员可删除任意 session；
调用者可能需要在同一操作中表达“拥有者/管理员”的差异。

推荐的职责拆分（而不是在 handler 里堆 `if`）：

1. **认证**：解析会话、得到 `Caller { user_id, role, session_id }`；
2. **端点级授权**：要求已登录（未登录 → 401 + 挑战）；
3. **资源解析**：解析目标会话（自己的 session 或管理员指定的 session；目标寻址方式
   仍见 `S-Q-14`）；
4. **资源级授权**：以 `Caller + Operation::Delete + SessionResource` 查询
   `ResourceAuthorizer`，返回 Allow/Forbid；
5. **handler**：只执行撤销/清理（调用 `SessionRegistry` 撤销，触发连接/流清理）；
6. **结果**：资源不存在 404、已认证无权限 403、未认证 401；避免权限失败导致业务
   副作用。

这个模式可同时服务：

- `Drop /auth/session`：本人或管理员；
- `Drop /emoticons/{id}`：所有者（管理员是否允许待定）；
- 未来的房间权限/私有房间：房间成员或管理员；
- 其他“拥有者/角色/租户”类需求。

### 6.2 为什么不建议把差异都塞进业务 handler

- 授权规则会与业务逻辑耦合，难以复用到其它端点；
- 容易漏掉资源不存在与无权限的区分、挑战/403 的一致性；
- 端点级声明式规则（例如“必须登录”）和资源级规则（“是否本人/管理员”）混在一起，
  后续加入管理员、租户或私有房间时修改面很大；
- 流式端点还需要在建立流之前完成授权，否则会出现流已建立后才报错的半成品状态。

### 6.3 授权观察点（`S-OBS-01`）

`S-OBS-01` 要在步骤 2 重点观察：ASP.NET Core 的实现通常把端点级声明式策略与资源级
命令式授权分开：`[Authorize]` / 授权中间件处理粗粒度访问，资源加载后使用
`IAuthorizationService.AuthorizeAsync(user, resource, requirement)` 与自定义
`AuthorizationHandler<TRequirement, TResource>` 做 per-resource 判定；官方文档也指出
仅靠 `[Authorize]` 不足以做资源级授权，需要在应用中显式调用授权服务
（见 [Resource-based authorization](https://learn.microsoft.com/en-us/aspnet/core/security/authorization/resource-based?view=aspnetcore-10.0)）。
MPTP 可以借鉴这一拆分，而不必把 ASP.NET Core 的具体类名搬过来。

---

## 7. ASP.NET Core 中间件与机制清单（聊天室场景评估）

以下清单依据 ASP.NET Core 官方中间件列表和顺序说明
（[ASP.NET Core middleware](https://learn.microsoft.com/en-us/aspnet/core/fundamentals/middleware/?view=aspnetcore-10.0)），
结合聊天室场景判断是否值得借鉴。`借鉴` 不是“照搬名称”，而是提取职责、顺序和失败语义。

| 机制 | ASP.NET Core 中的作用 | 对聊天室场景的适用性 | 对 MPTP 的建议 |
| --- | --- | --- | --- |
| Exception Handler / StatusCodePages / Developer Exception Page | 捕获异常、统一错误响应、短路 | 适用：400/401/403/404/405/500 的统一边界；开发/生产分开 | 借鉴“集中错误边界 + 顺序”；但流已开始后无法改状态码，需要单独的**流错误/关闭语义** |
| Routing + Endpoint Metadata | 按路径/方法匹配端点，携带元数据 | 适用：同一 resource 的 `View`/`Pull`、`Drop /auth/session`、端点策略元数据 | 已有 `RadixRouter`/`Endpoint`/`Metadata`；继续坚持“路由只匹配、元数据声明策略” |
| Authentication | 从 Cookie/头解析身份，生成 `ClaimsPrincipal`/挑战 | 适用：Cookie 会话、会话撤销、身份作为配额分区键 | 借鉴“认证产物是身份/会话，不是 handler 逻辑”；建立 `SessionRegistry` 并处理撤销；登录端点不触发重试 |
| Authorization（端点/策略） | 按策略/角色/声明做端点级授权，401/403 | 适用：必须登录、角色/scope 等粗粒度规则 | 端点元数据 + 策略授权中间件；与资源级授权分离 |
| Resource-based Authorization（`IAuthorizationService`/handler） | 资源加载后用 `Caller + Operation + Resource` 判定 | **高度适用**：会话删除、表情包所有者、房间成员等 | 设计 `ResourceAuthorizer`/资源授权服务；handler 不堆 `if`；观察 `S-OBS-01` |
| Rate Limiter | 全局/端点限流，可按用户/IP/路径分区，持有并发许可 | 适用：按用户/会话限制请求速率、流创建速率、并发连接/流；聊天室防刷 | 借鉴“按身份分区 + 端点策略”；但计数器需放到跨连接共享的 `QuotaManager`，不能只留在每个请求/连接里；注意官方说明多实例时每实例独立计数（[Rate limiting](https://learn.microsoft.com/en-us/aspnet/core/performance/rate-limit?view=aspnetcore-10.0)） |
| Request Timeouts | 按端点/全局设置超时，取消 `RequestAborted` | 适用：`View`/`Post`/`Drop`/`Call`；长流需不同策略 | 区分请求 deadline 与流的空闲/寿命/背压；不要让通用超时把长期订阅当普通请求处理 |
| HTTP Logging / W3C Logging | 记录请求/响应（或访问日志） | 适用：连接/订阅/消息/错误可观测性；不能泄漏凭据/内容 | 借鉴事件模型和字段；流式场景需要订阅建立/结束/慢消费者/撤销等事件 |
| Response Caching / Output Caching | 缓存可重复响应 | 选择性适用：房间/表情包列表、表情包下载；**不适用**实时流 | 可做可选 `View` 缓存/存储层，避免和实时流/认证混淆；不是当前必需项 |
| Response Compression / Request Decompression | 压缩/解压传输体 | 可能适用于大内容/表情包，但 MPTP 自己的 chunk/编码策略会改变取舍 | 作为可选传输变换，不要和消息语义/类型头混在一起 |
| Static Files | 直接提供静态文件，短路管线 | 表情包下载的 HTTP 对照；MPTP 中是资源 handler | 借鉴“资源内容类型/HEAD/范围语义”的设计，不直接把中间件当协议层 |
| WebSockets | 提供 WebSocket 协议支持 | 流式传输的一种底层手段；不是 MPTP 协议抽象 | 放在传输绑定层；不要以 WebSocket 语义替代 MPTP channel/suffix 流 |
| Session（应用会话） | 服务端会话状态 | 与本场景的“认证会话”不同；容易混淆 | 不建议把 ASP.NET Session 模型直接搬进来；认证会话与资源会话要区分 |
| Cookie Policy / CORS / Antiforgery / HSTS / HTTPS Redirection | 浏览器合规、跨域、防伪造、传输安全 | 多数属于浏览器/部署层；不是 MPTP 协议核心 | 不在协议框架内复制；作为应用/部署安全项单独处理 |
| Health Checks | 健康检查端点，终端短路 | 适用服务运维，不是消息/流核心 | 可作为服务端运维中间件或独立组件；不影响流模型 |
| SignalR Hub/Groups/Users（实时机制，不是普通中间件） | 管理连接/用户/组，支持双向流式调用 | **对照价值高**：多连接、房间组、断开、撤销 | 借鉴“用户可有多个连接、组/订阅关系、HubContext 跨连接访问”的需求；但组的成员关系**不是安全边界**、重连后不自动保留、跨服务器无法计数成员（[SignalR groups](https://learn.microsoft.com/en-us/aspnet/core/signalr/groups?view=aspnetcore-10.0)），所以 MPTP 需要显式的 `Session/Connection/Stream/ResourceRegistry`，不能只靠分组。SignalR 的流是点对点的，没有“向所有客户端广播一条流”的内建 API（[SignalR streaming](https://learn.microsoft.com/en-us/aspnet/core/signalr/streaming?view=aspnetcore-10.0)），这也支持我们自建消息日志/广播流的设计 |

### 7.1 官方 SignalR 流与背压的注意点

- SignalR 的服务端到客户端流、客户端到服务端流都是**点对点**的；没有
  `Clients.All.StreamAsync` 这类广播流，广播应通过 `Clients.All.SendAsync` 等方式
  把消息发送到每个连接（[SignalR streaming](https://learn.microsoft.com/en-us/aspnet/core/signalr/streaming?view=aspnetcore-10.0)）。
- SignalR 官方文档要求服务端在流方法中响应 `CancellationToken`，客户端取消/断开时
  停止生产并释放资源；这对应我们需要 `StreamHandle` + 取消传播。
- .NET SignalR 客户端对服务端到客户端流使用无界 channel 缓冲的已知问题说明：传输层
  缓冲不等于端到端背压，慢消费者仍会让内部缓冲增长
  （[dotnet/aspnetcore#71006](https://github.com/dotnet/aspnetcore/issues/71006)）。
  这提醒我们：MPTP 的流必须由自己的有界 ring/游标策略提供端到端背压，不能依赖
  “框架会自动背压”。

### 7.2 中间件顺序带来的可借鉴约束

从 ASP.NET Core 文档可以看到，中间件顺序直接决定安全与性能；典型依赖关系是：

```text
路由匹配 → 认证 → 授权 → （端点/资源处理）→ 响应收尾
             ↑
       按身份分区的限流/配额应在此之后
```

- 认证必须在按身份分区的限流之前；
- 端点级授权必须在业务 handler 之前；
- 资源级授权必须在资源解析之后、资源修改之前；
- 限流/超时等端点策略需要端点元数据（路由之后）；
- 流建立后的错误不能用普通“响应状态码中间件”修正，需要流的关闭/错误语义。

MPTP 可以把这些顺序写成框架不变量，而不必依赖应用在每个 handler 里重复实现。

---

## 8. 组件组合：需求如何落到组件

### 8.1 订阅房间公共消息流（`Pull`）

```text
请求 Pull /rooms/{room_id}/events
  → EndpointRouter 匹配（methods 含 PULL）
  → AuthN：Cookie/会话→身份；未认证 401 + 挑战
  → 端点授权：要求已登录
  → ResourceResolver：ResourceDirectory 查找房间
  → ResourceAuthorizer：允许该调用者订阅该房间
  → StreamRegistry 建立 Pull StreamHandle（会话/连接/房间）
  → ResourceDirectory 把调用者/流加入参与者集合
  → handler 返回响应头/状态，开始 suffix 流
  → 订阅者循环：TopicLog 中按 cursor 读取 → 写入自己的 StreamPipe → wire
  → 取消/断开/会话撤销：StreamRegistry 反登记、ResourceDirectory 移除参与者、
    必要时关闭房间、取消/清理 StreamPipe
```

覆盖需求：`S-OP-11`、`S-E2E-05/06/09/10`、`S-Q-07/08/16`、`S-OBS-03`。

### 8.2 用户发送消息（`Push`）

```text
请求 Push /rooms/{room_id}/messages
  → EndpointRouter 匹配（methods 含 PUSH）
  → AuthN/端点授权/资源解析/资源授权（同请求管线）
  → 建立属于该用户的 Push StreamHandle
  → 读取请求 suffix 的 StreamPipe（ring 背压）
  → PushIngress：从会话身份取得 sender；校验消息
  → TopicLog.accept：分配 seq/时间、写 TopicLog、通知订阅者
  → 若发送者订阅了该房间 Pull 流，其订阅游标自然读到回显
  → 流结束/取消：反登记；已接受消息保留在日志中（S-Q-05）
```

覆盖需求：`S-OP-12`、`S-E2E-06`、`S-Q-03/04/05/09/17`。单条消息非法/错误反馈
仍需 `S-Q-16`/`S-Q-17` 决定。

### 8.3 历史查询（与 `Pull` 同 resource 的 `View`）

```text
请求 View /rooms/{room_id}/events
  → 路由（同一 resource，方法集包含 VIEW）
  → 认证/端点授权（与 Pull 一致或按最终规则）
  → ResourceResolver/ResourceDirectory
  → 解析分页参数（具体机制 S-Q-13）
  → TopicLog.range(from, limit) 读取（与 Pull 同源）
  → 返回响应体；不建立长流
```

覆盖需求：`S-OP-10`、`S-E2E-07`、`S-Q-02/13`；也证明 `TopicLog` 同时服务历史和
实时流。

### 8.4 删除会话（`Drop /auth/session`）的调用者差异

```text
请求 Drop /auth/session
  → 路由/端点元数据（require authenticated）
  → AuthN 得到 Caller；未认证 → 401
  → 目标 session 解析（own 或管理员目标；寻址方式待 S-Q-14）
  → ResourceAuthorizer(Caller, Delete, SessionResource)
       Allow（本人或 admin） / Forbid（他人）
  → Allow：SessionRegistry.revoke(session)
       → 撤销事件 → ConnectionRegistry/StreamRegistry 关闭关联流
       → 清理房间参与者，必要时关闭房间
  → handler 返回状态（无需在 handler 里堆角色分支）
```

覆盖需求：`S-OP-03`、`S-E2E-03/10/11`、`S-Q-07/14`、`S-OBS-01`。

### 8.5 房间生命周期与自动关闭

```text
创建房间（POST /rooms）：ResourceDirectory.create -> 房间登记
订阅/加入：Pull 建立 -> 参与者集合 +1（按 S-Q-12 的定义）
取消/断开：StreamRegistry 注销 + ResourceDirectory 移除；最后参与者离开 -> close
关闭：通知/取消所有仍关联的流、清理参与者；历史保留/删除按 S-Q-12 决定
```

覆盖需求：`S-OP-09`、`S-E2E-04/09`、`S-Q-01/12`。

### 8.6 身份关联的限制与配额

```text
请求/流建立
  → AuthN 得到 User/Session
  → QuotaManager 按 User/Session 租约申请/释放（跨连接共享计数）
       - 请求速率/并发
       - 连接数/流数/房间订阅数
  → 超限：请求阶段拒绝（明确状态）；流建立阶段拒绝（不进入流）；
      流失败阶段关闭流/连接
```

覆盖：`S-Q-08/15` 的重复订阅/多连接管理，以及后续可能的限流/配额需求；具体限制项
尚未作为 T1.2 必需要求确定，应作为后续扩展候选标明。

---

## 9. 对 MPTP 实现的不变量建议

1. **一条流一个方向**：每方向一个 `StreamPipe`，有界、可取消、可关闭；单流不需要
   MPMC；`Pull`/`Push` 不能混为同一条流。
2. **一对多广播不经过共享有界队列**：发布者不等待慢订阅者；采用日志+游标或每订阅者
   有界队列；`Drop/Disconnect/Block` 策略分开定义，公共聊天流不应无限阻塞其它人。
3. **实时与历史同源**：`TopicLog` 分配 `seq` 并同时服务 `Pull` 和 `View`；不在两处
   维护两份顺序。
4. **身份/会话/连接/流必须登记**：跨连接状态放在共享注册表；流建立时绑定身份，
   注销/过期/权限变化可级联终止；连接断开触发清理。
5. **端点授权与资源授权分层**：端点声明粗粒度策略，资源解析后用
   `Caller + Operation + Resource` 判定；handler 不承载 role/owner 分支。
6. **顺序强制**：认证在按身份限流前；路由在端点策略前；资源授权在资源修改前；
   流建立后错误使用流语义而不是改状态码。
7. **资源生命周期显式管理**：资源参与者集合/自动关闭（demo 中为房间）、资源删除策略、历史保留、
   流的反登记都由 `ResourceDirectory`/`StreamRegistry` 处理，不由业务猜测。
8. **限制以身份聚合**：同一用户多连接共享配额/重复订阅管理，不能按每连接各自为政。
9. **可观测性要有生命周期事件**：连接、会话撤销、流建立/结束、订阅加入/离开、消息
   接受、丢弃/断开/背压、房间关闭。

---

## 10. 仍需确认的问题与下一步建议

### 10.1 与报告有关但仍开放的行为问题

- `S-Q-16`：慢 `Pull` 订阅者采用哪种策略；日志保留/内存配额；流中途错误如何表达。
- `S-Q-15`：重复订阅是拒绝、合并还是去重 fan-out；同用户多连接/多标签页如何计数。
- `S-Q-12`：房间参与者定义（连接/订阅/用户）、创建者角色、关闭时历史保留策略。
- `S-Q-13`：历史 `View` 的分页/游标参数如何进入 MPTP 请求。
- `S-Q-14`：管理员删除任意 session 的目标寻址方式与同一端点/分派实现。
- `S-Q-17`：`Push` 流结束/半关闭是否需要最终回执/状态；无效消息的错误反馈。
- 配额/限流是否进入本轮框架需求，还是作为后续扩展；如果进入，按身份聚合的计数
  策略需进一步定义。

### 10.2 对下一步的建议

1. **先确认数据面模型**：在 T1.3 之前/期间，确认房间广播采用“共享日志 + 每订阅者
   游标”还是“每订阅者有界队列 + 独立历史”，以及慢订阅者策略；这是后续流实现和
   API 设计的关键分叉。
2. **把跨连接客户端管理作为独立需求块**：Session/Connection/Stream/Resource registries
   及其撤销/清理/重复订阅/配额，不应被拆散到单个端点的实现里。
3. **把资源授权作为通用扩展点**：在 T1.3 中把 `Drop session`、`Drop emoticon` 等
   用例写成“端点策略 + 资源授权”的通用需求，而不是各自业务分支。
4. **步骤 2 的 ASP.NET Core 对照重点**：按 `S-OBS-01` 观察资源级授权如何与端点授权、
   Controller/过滤器/策略/中间件协作；按 `S-OBS-02` 观察同 resource 的 `View`/`Pull`
   在 HTTP/ASP.NET Core 中的组织；按 `S-OBS-03` 观察连接断开/房间关闭的清理机制；
   按 `S-OBS-04` 观察 ring 背压在 HTTP/SignalR 中的实际层级。
5. **不要因为 ASP.NET Core 有某个中间件就照搬**：本报告中的“借鉴”以职责/顺序/
   不变量为主；认证会话、SignalR 分组、请求超时、缓存等都必须结合 MPTP 的流语义
   重新判断。
6. **划清通用基础设施与 demo 的边界**：在 T1.3/后续设计中明确 `TopicLog`/`MessageLog`、
   `ResourceDirectory`、`LifecycleCoordinator`、`Session/Connection/StreamRegistry` 等
   是否属于 mptp_rpc 的基础设施候选，避免把 `Room*` 等 demo 名称固化为框架 API；
   同时评估“内存后端优先、Kafka 等作为可选适配器”的扩展方式，避免协议层依赖外部消息队列。

---

## 11. 参考资料

### 11.1 本仓库/工作区资料

- [`2026-12-19-1006-rpc-framework-requirements.md`](2026-12-19-1006-rpc-framework-requirements.md)：
  T1.1/T1.2 需求与场景；
- [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)：RPC 框架目标规格；
- [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)：研究总纲；
- `mpmc-chan/README.md`：有界 MPMC 通道的竞争消费与背压语义；
- `buffex.rs/buffex_tokio_adapt/src/lib.rs`：SPSC ring 适配器、环与收发方向说明。

### 11.2 ASP.NET Core 参考资料

- [ASP.NET Core middleware](https://learn.microsoft.com/en-us/aspnet/core/fundamentals/middleware/?view=aspnetcore-10.0)：
  中间件列表、顺序与短路；
- [Use streaming in ASP.NET Core SignalR](https://learn.microsoft.com/en-us/aspnet/core/signalr/streaming?view=aspnetcore-10.0)：
  单向/双向流、取消、无广播流 API；
- [Manage users and groups in SignalR](https://learn.microsoft.com/en-us/aspnet/core/signalr/groups?view=aspnetcore-10.0)：
  用户/连接/组、非安全边界、重连不保留组成员；
- [Resource-based authorization in ASP.NET Core](https://learn.microsoft.com/en-us/aspnet/core/security/authorization/resource-based?view=aspnetcore-10.0)：
  `IAuthorizationService`、资源级授权 handler；
- [Rate limiting middleware in ASP.NET Core](https://learn.microsoft.com/en-us/aspnet/core/performance/rate-limit?view=aspnetcore-10.0)：
  按身份/端点分区、并发限制、每实例计数注意事项；
- [Request timeouts middleware in ASP.NET Core](https://learn.microsoft.com/en-us/aspnet/core/performance/timeouts?view=aspnetcore-10.0)：
  超时取消与长连接场景的差异；
- [dotnet/aspnetcore#71006](https://github.com/dotnet/aspnetcore/issues/71006)：
  SignalR 服务端到客户端流的客户端缓冲与端到端背压问题。

### 11.3 消息日志/队列参考

- [Apache Kafka Documentation: Log](https://kafka.apache.org/documentation/#log)：
  topic/partition 的追加日志、offset、保留与读取语义；
- [Apache Kafka Documentation: Introduction and Concepts](https://kafka.apache.org/documentation/#consumergroups)：
  topic 的多生产者/多订阅者、事件保留、producer/consumer 解耦；
  本报告只借鉴其中的日志/topic/offset/保留/解耦模型，不引入其分布式集群能力。
