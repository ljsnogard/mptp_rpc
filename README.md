# MPTP — Multiplexed RPC / Resource Protocol

> **MPTP = Multiplexed P2P Transportation Protocol**  
> 一个建立在“支持多 stream / stream multiplexing 的底层连接”之上的 RPC / resource protocol。

MPTP 不试图重新实现 TCP、QUIC 或连接复用，而是假定底层已经提供：

- 一个可靠的 connection；
- connection 上可以创建多个独立 stream；
- 多个 stream 可以并发运行；
- stream 的生命周期相互独立。

在这个前提下，MPTP 定义“如何在一条条独立 stream 上表达资源访问、RPC 调用、以及双向实时数据推送/拉取”。

---

## 1. 定位与目标

MPTP 的目标是成为 **二进制优先的、面向资源与 RPC 的、支持多流并发通信** 的协议。

它同时具备三种能力：

1. **Resource Protocol**：像 HTTP 一样对资源进行增删查改；
2. **RPC Protocol**：通过 `Call` 调用远端功能；
3. **Realtime Streaming Protocol**：通过流复用 + 会话对应，让客户端和服务端都能实时双向推送/拉取数据。

它不是 HTTP 的替代品，而是更适合“长连接 + 多路复用 + 双向流”场景的协议设计。

---

## 2. 设计原则

- **不重新发明传输层**：底层只要求“可靠的、有序的、可并发的多 stream 连接”，例如 QUIC / iroh。
- **二进制优先**：报文头使用 MessagePack 编码，头字段的 key/value 也可以是数字，避免传统 HTTP 文本协议的开销。
- **资源语义清晰**：请求有 `method + path + headers + body`，回复有 `status + headers + body`。
- **流即会话**：一次 RPC/资源访问占用一条 channel（双向 stream 对），该 channel 就是一次会话的上下文。
- **双向实时**：不仅客户端可以请求-回复，服务端也可以在一条已建立的 channel/session 上持续向客户端推送数据；客户端也可以持续向服务端推送。
- **并发隔离**：每条 stream/channel 独立，协议解析错误或取消不应波及其它 channel。

---

## 3. 协议分层设计

MPTP 从下到上分为 4 层：

```text
┌────────────────────────────────────────────────────────────┐
│ L3 RPC 资源访问 / 会话 / 流式语义层                        │
│   7 种 AccessMethod, MessagePack 序列化                    │
│   请求路由、消息广播和订阅                                 │
├────────────────────────────────────────────────────────────┤
│ L2 消息 / 编码层                                           │
│   Request / Response、Headers、Body、suffix stream         │
│   请求/答复、会话、实时推送、拉取、Status、path            │
├────────────────────────────────────────────────────────────┤
│ L1 流复用通信抽象层                                        │
│   abs_smux::TrConnection / TrDockBinding                   │
│   一个 Channel 最基本的双向双工通信流                      │
├────────────────────────────────────────────────────────────┤
│ L0 底层多流连接                                            │
│   TCP / QUIC / iroh / 自定义传输                           │
└────────────────────────────────────────────────────────────┘
```

### L0：底层多流连接

MPTP 只依赖底层提供的能力，不在协议内部重新实现：

- 已建立的 connection；
- 在 connection 上创建独立 stream；
- 每个 stream 内部可靠、有序；
- 不同 stream 之间互不阻塞；
- 最好还能提供双方身份信息（`local_id` / `remote_id`）。

典型实现：iroh（QUIC）、raw QUIC、HTTP/3 双向流等。

### L1：通道抽象层（Transport）

代码中对应：

- `TrMuxConn`：表示一个多路复用连接，可以打开新的 `Channel`；
- `TrChannel`：表示一条 channel，是“一对方向相反的流”，可以 `split()` 成 `Tx` 和 `Rx`；
- `Tx` / `Rx` 实现 `TrBuffTryWrite` / `TrBuffTryRead`，提供分段缓冲 IO 抽象。

**一个 Channel 是 MPTP 中一次会话的载体。** 多个 RPC 可以同时在同一个 connection 的不同 channel 上运行。

### L2：消息 / 编码层

对应 `mptp_core/src/messaging/`。

- `Request` 由 `method_ + path_ + headers_` 组成；
- `Response` 由 `status_ + headers_` 组成；
- 前缀固定使用 MessagePack 序列化；业务体的编码由 `Body_Type` 声明，可以由使用者替换
- 如果有 body，**必须**在头里声明它是怎么传的：`Body_Size` 声明定长，或者
  `Body_Transfer: Chunked` 声明分块（两者互斥）；`Body_Type` 声明类型；
- body 是跟随在消息头后面的原始二进制内容：定长体就是那么多字节，分块体是一串
  「2 字节大端长度 + 内容」的块，以长度 `0` 的块收尾；
- 头里用 `Data_Type_Id` **显式声明**这段字节是什么类型；标识由类型统一给出（
  `impl_get_type_id_u64!` 声明的类型名稳定哈希），在**设定体的时候**自动写入，接收方据此
  校验自己期待的类型，不靠「两边代码里恰好写着同一个 Rust 类型」这种默契
  （见 `dev-notes/mptp-protocol-20261020-0200.md` 的类型标识一节）；
- 在 body 之后，协议还允许同一 stream 上继续追加“suffix stream”数据，用于实时流。

关键点：**头部不是 HTTP 文本**，而是二进制友好的 `String or u16` 联合体。

### L3：资源访问语义层

对应 `mptp_core/src/access_method.rs` 和 `specs.rs`。

MPTP 定义了 7 种资源访问方法：

| 方法 | 数值 | 请求体 | 回复体 | 流式语义 |
|---|---|---|---|---|
| `Head` | 0 | 通常无 | 无 | 查看资源元信息 |
| `View` | 1 | 通常无 | 有，资源内容 | 读取资源本体 |
| `Post` | 2 | 有，上传内容 | 可选 | 创建/上传资源 |
| `Drop` | 4 | 通常无 | 无 | 删除资源 |
| `Push` | 16 | 可有 | 可选 | 客户端必然带附加流，向资源端实时推送 |
| `Pull` | 32 | 可有 | 可有 | 成功后服务端必然带附加流，向客户端实时拉取/订阅 |
| `Call` | 64 | 有，调用参数 | 可有 | 调用远端功能，结果可能带附加流 |

状态码沿用 HTTP 风格的数值语义，例如 `200 Ok`、`201 Created`、`400 BadRequest`、`404 NotFound`、`500 InternalServerError` 等。

### L4：会话 / 流式语义层

这是 MPTP 区别于普通 HTTP RPC 的核心：

- 一条 `Channel` 对应一个会话；同一个 connection 上可以同时存在大量会话；
- 普通请求（`Head / View / Post / Drop`）在回复头/body 结束后即可关闭；
- `Push / Pull / Call` 可以在消息结束后继续在同一个 channel 上传输持续数据流；
- 持续数据流称为 **suffix stream / 附加流**，可以理解成“请求/回复头已经完成，但会话仍在继续”；
- 未来如果需要把多条底层 stream 关联到同一个逻辑会话，可以在标准头区扩展 `Session-Id`、`Stream-Id` 等字段，让流复用与会话对应更加显式。

这种设计使得：

- 客户端可以 **Push** 音视频、日志、遥测等流式数据到服务端；
- 客户端可以 **Pull** 订阅一个资源，服务端持续推送更新；
- 服务端也可以通过一条已经建立的 channel 主动向客户端推送数据，而不需要客户端反复轮询。

---

## 4. 当前代码映射

| 概念 | 代码位置 | 状态 |
|---|---|---|
| 7 种访问方法 | `mptp_core/src/access_method.rs` | 已定义 |
| HeaderKey / HeaderVal / Status / 标准头 | `mptp_core/src/specs.rs` | 已定义，含数字 / 文本两种形态的构造入口 |
| Request / Response / 报文体的线上编码 | `mptp_core/src/messaging/basic.rs` | 已定义（`TrRpcBody`） |
| 前缀与报文体的字节 IO | `mptp_core/src/messaging/io_.rs` | 已实现（直接读写 ring，无中转缓冲） |
| 限长读写（只借出预设额度） | `mptp_core/src/messaging/limit.rs` | 已实现（`TrBuffRead` / `TrBuffWrite` 的衍生类型） |
| 分块帧（块自带长度、显式结束） | `mptp_core/src/messaging/chunked.rs` | 已实现（`ChunkedWrite` / `ChunkedRead`） |
| 体的模式判定 / 发送 / 接收视图 | `mptp_core/src/messaging/body.rs` | 已实现（`BodyTransfer` / `send_body_async` / `body_reader`） |
| 体的载体与编码格式 | `mptp_core/src/messaging/basic.rs`、`mptp_core/src/codec/` | 已实现（`Vec<u8>` 直接是体 / `CodableBody` / `Codec`；编码推迟到发送时） |
| 类型标识与解码分派 | `mptp_core/src/codec/type_id_.rs`、`mptp_core/src/messaging/body.rs`、`rpc_demo/src/protocol_.rs` | 已实现（`TrGetTypeId` 稳定哈希 → 设定体时自动写头 → `recv_body_as_async` 按类型校验）；`CodecRegistry` 尚未接进收发路径 |
| RequestBuilder / HeadersBuilder | `mptp_core/src/messaging/request.rs`、`client/headers_.rs` | 已实现 |
| 回复体决策 | `mptp_core/src/messaging/response.rs` | 已实现（`ResponseBodyDecision`） |
| 客户端会话（发请求、读前缀与体） | `mptp_core/src/client/` | 已实现（前缀与体分两步，体按头声明的模式搬运） |
| 服务端 dispatcher / handler 链 | `mptp_core/src/serving/` | 已实现 |
| body 的语义编解码（按 `Data_Type_Id` 分派） | `mptp_core/src/codec/` | `Codec` 已用于报文体的编码格式；`CodecRegistry` 的注册与校验接口已定义，**尚未**接进收发路径 |
| 多流连接 / Channel 抽象 | 由 `abs_smux` 提供 | 本 crate 只实现 trait，不自定义传输 |
| 可运行 Demo | `rpc_demo/` | 真实 TCP socket 上的一次一问一答 |


*这份 README 既是协议设计备忘，也是后续 AI 实现 Demo 的开发计划。*
