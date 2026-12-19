# 从一个 MPTP 请求到 Cookie：库使用指南

- 日期：2026-12-17
- 定位：**当前实现的库使用指南**（不是新的协议决定；协议决定以 issue 与
  [`2026-10-20-0200-mptp-protocol.md`](2026-10-20-0200-mptp-protocol.md) 为准）。
- 适用范围：从「发起一次最简单的 MPTP 请求」讲到「让请求带上结构化的 Cookie」。
  以 `mptp_smux` 的客户端 / 服务端 API 为表面入口，再展开到 `mptp_wire` 的线上数据与
  `mptp_client` 的新插件客户端，以及仍保留给 #12 的 `rpc_core_v1` 旧策略层。
- 相关 crate：`mptp_smux`（客户端 / 服务端会话）、`mptp_wire`（请求前缀、头表、体、
  Cookie 线格式）、`mptp_serving`（服务端中间件）、`mptp_client`（标准插件客户端）、
  `rpc_core_v1`（仍使用旧策略的 RPC typed 层）。

> 说明：下文假定已经有一条建立好的多流连接，并且已经构造出 `client: MptpClient<C>`，
> 服务端也已经用 `MptpServlet<C, H>` 在监听。连接配置、ring 内存准备、tokio/compio
> 传输装配不在本文展开；可参考
> [`crates/mptp_smux/README.md`](../crates/mptp_smux/README.md)、
> [`crates/mptp_serving/examples/im_session.rs`](../crates/mptp_serving/examples/im_session.rs)
> 与真实连接测试
> [`crates/rpc_core_v1/tests/policy_e2e.rs`](../crates/rpc_core_v1/tests/policy_e2e.rs)。

---

## 0. 先看一条完整路径

一次 MPTP 请求在连接上的顺序可以概括成：

```text
客户端                                          服务端
  │ 选择目标 dock / 打开子流                      │
  │ ───────────────────────────────────────────▶  │ 接受子流
  │                                               │
  │ 请求前缀 = method + location + headers        │ 读请求前缀
  │ ───────────────────────────────────────────▶  │
  │ 请求体（如果前缀声明了 Body_Size / Chunked）  │ 按声明读请求体
  │ ───────────────────────────────────────────▶  │
  │ 请求后缀流（Push / Call，按需）               │ 按需读后缀
  │ ───────────────────────────────────────────▶  │
  │                                               │ 匹配 / 中间件 / handler
  │ ◀──────────────────────── 回复前缀 = status + headers
  │ ◀──────────────────────── 回复体（按声明）
  │ ◀──────────────────────── 回复后缀流（按需）
  │                                               │
  │ ◀──────────────────────── 请求端读尽，子流收尾
```

最小请求只涉及「请求前缀 + 回复前缀」；后面每一步都是在这条骨架上加头、加体或加流。
`MptpClient` 的方法糖（`view` / `post` / `invoke` 等）负责拼出前缀，真正写前缀、搬运
体和读回复的是 `MptpSession`（见
[`crates/mptp_smux/src/client/method_.rs`](../crates/mptp_smux/src/client/method_.rs) 与
[`crates/mptp_smux/src/client/session.rs`](../crates/mptp_smux/src/client/session.rs)）。

---

## 1. 最简单的请求：`view("/hello")`

### 1.1 表面 API

```rust
use abs_mptp::spec::Status;

let mut response = client.view("/hello").send_async().await?;
if response.status() == Status::Ok {
    // 回复头：response.headers() -> Option<&Headers<B>>
    // 回复体：response.body_async().await? -> 实现 TrBuffRead<u8> 的读视图
    let mut body = response.body_async().await?;
    // 按照回复前缀的 Body_Size / Body_Transfer 读取并解码 body。
}
```

- `view("/hello")` 是方法糖：它构造一个 `RequestPrefix`，其中
  `method = AccessMethod::View`、`location = "/hello"`、`headers = None`。
- 没有调用 `.body_*` 或 `.suffix`，因此请求没有请求体，也没有请求后缀。
- `send_async()` 先建流并写请求前缀；没有请求体时直接进入等待回复前缀的阶段。

### 1.2 连接上真正发出的是什么

`RequestBuilder::send_async` 在未显式 `.dock(...)` 时使用配置的缺省服务垛口
（`C::default_serving_dock()`；协议默认服务垛口的数值是
`K_DEFAULT_SERVING_DOCK = 0x80`）。它选择本端子流、打开通往服务端该垛口的子流，
在最终裁决交出 ring 内存后，写出请求前缀。

`RequestPrefix` 的线上格式是 **三个连续的顶层 MessagePack 值**（不是数组 / 结构体）：

```text
method(u8)  location(MessagePack str)  headers(nil 或 map)
```

对 `View + "/hello" + 无头表` 来说，线上字节是：

```text
01 a6 2f 68 65 6c 6c 6f c0
│  │  └───────────────┘  │
│  │  "/hello"（6 字节） └─ nil：没有头表
│  └─ fixstr(6) 的 MessagePack 头
└─ 0x01 = AccessMethod::View
```

这里没有任何后续字节：请求前缀同时声明了「没有请求体」。如果两边只做这一个调用，
客户端在写完前缀后等待服务端回复。

### 1.3 服务端如何接住这个请求

服务端的 `MptpServlet`：

1. 在服务端配置的监听垛口上接受子流。客户端默认发往 `0x80`，服务端通常在同一个
   `Dock`（例如 `Dock::new(0x80)`）上 `listen_async` / `accept_async`；
2. 读取请求前缀，得到 `method`、`location` 和可变的请求头表；
3. 根据请求头里的 `Body_Size` / `Body_Transfer` 决定请求体边界
   （这里两者都不存在 → 无请求体）；
4. 检查 `TrServeHandler::allowed_methods()`：方法不在集合中时框架直接写
   `405 Method Not Allowed` + `Allow`，不进入 handler；
5. 否则把 `method` 和 `ServingSession` 交给 handler。

handler 想回应一个「空回复」时，表面 API 是：

```rust
session
    .response(Status::Ok)
    .no_body_async()
    .await?;
```

这会写出回复前缀 `status + headers`：

```text
cc c8 c0
│  │  └─ nil：没有回复头
│  └─ 0xc8 = 200（MessagePack uint16：0xcc 是 uint16 标记）
└─ 0xcc 
```

如果 handler 改为写一个 5 字节的定长回复体：

```rust
let mut body = abs_buff::SliceBuffRead::new(b"hello");
session
    .response(Status::Ok)
    .sized_async(&mut body, 5usize)
    .await?;
```

`ResponseBuilder::sized_async` 会自动在回复头里写 `Body_Size = 5`。此时线上是：

```text
cc c8 81 cc a1 05 68 65 6c 6c 6f
│   │  │  │  │  └─ 5 字节原始回复体："hello"（不是 MessagePack str）
│   │  │  │  └─ 值 5（Body_Size）
│   │  │  └─ 键 0xA1（StdHeaderKey::Body_Size，按 u16 的最短 MP 编码写成 cc a1）
│   │  └─ fixmap(1)：一个头条目
│   └─ 状态 200
└─ 同上
```

`MptpServlet::serve_session_async` 在 handler 返回后负责收尾：如果 handler 没写回复，
兜底写 `500 Internal Server Error`；如果请求体没有读完，会在收尾时丢弃（drain）；
最后半关闭写端并读尽对端。客户端拿到的 `Response` 则把前缀与回复体/后缀的读取留给
调用者（`response.status()` / `response.headers()` / `response.body_async()`）。

---

## 2. 加头与加请求体

### 2.1 表面 API

```rust
let mut response = client
    .post("/api/goods")
    .header_text_named("x-trace-id", "demo-1")
    .body_bytes(b"abc")
    .send_async()
    .await?;
```

- `post` 选择 `AccessMethod::Post`（`0x02`）。
- `header_text_named` 把一个自定义文本头写进请求前缀的头表。
- `body_bytes` 把请求体声明为定长体：自动写 `Body_Size = 3`，并在前缀之后发送 3 字节。

`RequestBuilder` 的头/体构造入口见
[`crates/mptp_smux/src/client/method_.rs`](../crates/mptp_smux/src/client/method_.rs)：
`header` / `header_text` / `header_text_named` 改头表，`body_bytes` / `body_sized` /
`body_chunked` 写体声明并记录体来源。

### 2.2 头表的线上编码

头表是 `nil`（`0xc0`，没有头）或一个 MessagePack map：

- **键**是 `u16` 或字符串：`U16OrStr<String<A>>`，不写变体标签。数字键按最短的
  MessagePack 整数编码，字符串键直接写 MessagePack `str`。
- **值**是数字（`u16`）或对象 `Obj`：
  - 数字写成 MessagePack 整数；
  - 对象写成固定两元素数组 `[type_id(u32), bin]`；
  - 文本头的值也是 `Obj`：`type_id` 是 `str` 的结构化指纹，`bin` 内是 MessagePack
    `str`，不是裸 UTF-8。
- 同一个键可以有多个值（例如多条 `Set-Cookie`）；map entry 数按「键值对总数」计算，
  同一键在 wire 上重复出现，读取方按出现顺序保存。

对「`Post /api/goods` + 3 字节体、只为体写 `Body_Size`」来说，前缀大致是：

```text
02 aa 2f 61 70 69 2f 67 6f 6f 64 73
81 cc a1 03
61 62 63
```

```text
02                               = AccessMethod::Post
aa 2f 61 70 69 2f 67 6f 6f 64 73 = "/api/goods"（10 字节 fixstr）
81                               = fixmap(1)
cc a1                            = 键 0xA1（Body_Size）
03                               = 值 3
61 62 63                         = 3 字节原始请求体
```

如果还有 `x-trace-id` 这样的文本头，它会作为同一个 map 的另一个 entry 出现：键是
MessagePack 字符串，值是 `[type_id(str), bin(MessagePack "demo-1")]`。头表的语义上
「键顺序无语义，同一键的多个值保持顺序」；**不要按字节顺序依赖不同键的排列**。

除了 `Body_Size`（定长）之外，`body_chunked` 会写
`Body_Transfer = StdHeaderVal::Body_Transfer_Chunked`（标准值 `0x20`），随后发送：

```text
[u16 大端块长度][块内容] ... [0x0000 终止块]
```

服务端的体计划由这两个头唯一决定；两者同时出现是协议违规。handler 通过
`session.req_body_async().await?` 拿到实现 `TrBuffRead<u8>` 的请求体读视图；如果 handler
不读，框架收尾时会按同一体计划把剩余字节 drain 掉。`Head` / `Drop` 等方法不允许回复体，
`ResponseBuilder` 会拒绝相应的 helper 调用。

---

## 3. 让请求带有 Cookie

### 3.1 MPTP Cookie 不是 HTTP 文本

MPTP 的 Cookie 与头表同构，但使用独立的数据类型命名空间，**不是** HTTP 的
`name=value; Path=/` 文本语法：

- 请求头键仍是标准头 `StdHeaderKey::Cookie`（数值 `0xB3`）；
- 它的值是一个 `HeaderVal::Obj`，载荷为 `CookieHeader` 的 MessagePack 数组
  `[(CookieKey, CookieValue), ...]`；
- `CookieKey` 是数字 `u16` 或字符串，`CookieValue` 是数字 `u16` 或带 `type_id` 的
  `Obj`；
- 响应头键是 `StdHeaderKey::Set_Cookie`（数值 `0xD3`），可以重复多次；每个值的载荷
  是六字段 `SetCookieDirective`：
  `[key, value, domain?, path?, max_age_ms?, secure]`；
- 请求侧的 `Cookie` 头保持**单个聚合对象**，数组顺序就是发送顺序；显式给出的
  `Cookie` 头整头优先，cookie jar 不会覆盖或合并它。

形状定义见
[`crates/mptp_wire/src/cookies/shape_.rs`](../crates/mptp_wire/src/cookies/shape_.rs)，
线格式编解码见
[`crates/mptp_wire/src/cookies/wire_.rs`](../crates/mptp_wire/src/cookies/wire_.rs)。
`CookieKey` / `CookieValue` 与 `HeaderKey` / `HeaderVal` 形状相似，但**不能混用**：
例如 `0xB3` 作为 header key 表示 `Cookie` 头，作为 cookie key 则只是一个名字叫 179
的 cookie。

### 3.2 手动挂一个 Cookie 请求头

最直接的表面 API 是构造 `CookieHeader`，再通过 `RequestBuilder::header` 挂到请求上：

```rust
use abs_mptp::spec::StdHeaderKey;
use mptp_wire::cookies::{
    CookieHeader, CookieKey, CookiePair, CookieValue, cookie_header_to_header_val,
};

// 请求的分配器：MptpClient 的 bump 句柄（具体类型由 C 的配置决定）。
let alloc = client.bump().clone();

let mut cookie_header = CookieHeader::new_in(alloc.clone());
cookie_header.push(CookiePair::new(
    CookieKey::from_text("session_id", alloc.clone()),
    CookieValue::from_num(42u16),
));
let cookie_value = cookie_header_to_header_val(&cookie_header, alloc)?;

let mut response = client
    .view("/api/me")
    .header(StdHeaderKey::Cookie, cookie_value)
    .send_async()
    .await?;
```

此时请求前缀的线格式从「无头表 nil」变成「含一个头的 map」：

```text
01 a7 2f 61 70 69 2f 6d 65      # View "/api/me"
81                               # fixmap(1)
cc b3                            # 键 0xB3 = StdHeaderKey::Cookie
92 <type_id:u32> <bin>           # 值 = Obj：[type_id(CookieHeader), bin]
```

其中 `<bin>` 是 `CookieHeader` 的 MessagePack 载荷，语义上是：

```text
[[ "session_id", 42 ]]
```

（`"session_id"` 是 `CookieKey::Text`，`42` 是 `CookieValue::Num`；`bin` 里的字节由
`mptp_wire` 的 cookie 编解码器完成，`type_id` 是 denco 的结构化类型指纹，调用方不需要
手写数值。）

服务端不会自动对任意 Cookie 做业务解释；它先把请求头表交给 handler（或中间件）。例如
handler 中可以这样读：

```rust
use mptp_wire::cookies::cookie_header_from_header_val_in;

if let Some(value) = session.headers().try_get_val(StdHeaderKey::Cookie) {
    let alloc = session.allocator();
    let header = cookie_header_from_header_val_in(value, alloc)?;
    for pair in header.iter() {
        // pair.key() / pair.value()
    }
}
```

`mptp_serving::auth` 提供的是认证场景下的一种读取约定：
`extract_credentials` 先看显式 `Authorization`，没有时再找 `Cookie` 里的标准
`"mptp.auth_token"` cookie；详见
[`crates/mptp_serving/src/auth.rs`](../crates/mptp_serving/src/auth.rs)。

### 3.3 服务端下发 `Set-Cookie`

服务端在 handler 里构造 `SetCookieDirective`，把它写成 `HeaderVal::Obj`，再挂到回复头：

```rust
use core::time::Duration;
use abs_mptp::cookies::Expiration;
use abs_mptp::spec::StdHeaderKey;
use mptp_wire::cookies::{
    CookieKey, CookieValue, SetCookieDirective, set_cookie_directive_to_header_val,
};

let alloc = session.allocator();
let directive = SetCookieDirective::new(
    CookieKey::from_text("session_id", alloc.clone()),
    CookieValue::from_num(42u16),
    Expiration::MaxAge(Duration::from_secs(3600)),
    true, // Secure
)
.with_path("/", alloc.clone());
let value = set_cookie_directive_to_header_val(&directive, alloc)?;

let mut builder = session.response(Status::Ok);
builder.add_header(StdHeaderKey::Set_Cookie, value);
builder.no_body_async().await?;
```

回复前缀中的头表会多出一条（或多条，如果调用多次 `add_header`）：

```text
cc c8                                  # 状态 200
81                                     # 一个头条目
cc d3                                  # 键 0xD3 = StdHeaderKey::Set_Cookie
92 <type_id:u32> <bin>                 # Obj：[type_id(SetCookieDirective), bin]
```

`<bin>` 的语义数组是：

```text
[ "session_id", 42, nil, "/", 3600000, true ]
  key            value domain path max_age_ms secure
```

`Expiration::Session` 会把 `max_age_ms` 写成 `nil`；`Expiration::MaxAge` 写成毫秒数。
同一个回复里可以重复出现 `Set-Cookie`（`Headers` 同键多值），接收方应按出现顺序全部
处理。`MptpServlet` 的 pending response headers 合并规则也会把 `Set-Cookie` 追加，
其它键只在前缀没有该键时补充；因此认证中间件可以在业务 handler 之前挂起一条
`Set-Cookie`，即使随后 401/403 短路也能写出。

### 3.4 客户端 `InMemCookiesJar`：按作用域自动附着与更新

如果不希望每次手工拼 `CookieHeader` / 解析 `Set-Cookie`，可以用
`mptp_wire::cookies::InMemCookiesJar`。它把 Cookie 存成带作用域的条目，并负责：

- 读取时按 host / host-only / Domain、path、Secure、过期时间匹配；按「path 更长优先、
  creation 更早优先」排序；
- 把匹配的条目编码成一个 `Cookie` 请求头；已有显式 `Cookie` 头时不合并；
- 应用回复中的全部 `Set-Cookie`；单条非法条目被忽略，不影响其它条目；
- 使用协作式异步读写锁，等待可取消，不在持锁期间 await；读路径只跳过过期项，写路径 /
  `prune_async` 清理。

它接收一个请求作用域视图 `CookieRequestTarget`：

```rust
use core::time::Duration;
use mptp_wire::cookies::{CookieRequestTarget, InMemCookiesJar};

let jar = InMemCookiesJar::new(std::alloc::Global);
let target = CookieRequestTarget::from_parts(
    Some("api.example.com"), // host；协议 location 只是路径，host 来自连接/配置
    "/api/me",               // 会按 canonical path 规则规范化
    true,                    // 当前连接是否安全
    std::alloc::Global,
)?;
```

把匹配的 Cookie 挂到请求头表（实际请求应使用该请求的 allocator，例如
`client.bump().clone()`）：

```rust
let mut headers = mptp_wire::Headers::new_in(alloc.clone());
let attached = jar
    .attach_cookie_header_async(&target, Duration::ZERO, &mut headers)
    .await?;
```

收到回复后，把全部 `Set-Cookie` 写回 jar：

```rust
jar.apply_set_cookie_header_async(&target, Duration::ZERO, response_headers)
    .await?;
```

这里的 `elapsed` 是调用方给出的单调经过时长，jar 不读系统时钟；`Session` cookie 不会
因时间过期而消失。`CookieRequestTarget` 没有 host 时，jar 不猜测默认 host：读取不匹配
任何 Cookie，写入会拒绝并返回 `MissingHost`。路径规范化由
[`crates/mptp_wire/src/path.rs`](../crates/mptp_wire/src/path.rs) 统一提供；服务端路由、
`MptpContext` 与 cookie 目标使用同一份 canonical path（补前导 `/`、删除 dot-segment、
折叠重复 `/`、保留尾 `/`；不做 percent-decoding）。

在原始 `MptpClient` 上，jar 不会自动生效：上面两次调用由调用者负责。自动 cookie 与
认证恢复目前有两条接线。

#### 3.4.1 新插件客户端（`mptp_client`，#11）

`mptp_client::PluggableMptpClient` 实现标准 `abs_mptp::client::TrMptpClient`，通过
`MptpPlugins` 组合 cookie、credential 与 attempt policy。cookie 插件接收共享 jar、
elapsed 时钟、插件 allocator、默认 host 与 secure 标志：

```rust
use abs_mm::CoreAlloc;
use mm_ptr::Shared;
use mptp_client::{
    MptpAuthAttemptPolicy, MptpCookiePlugin, MptpElapsedClock, MptpPlugins,
    MptpTokenCredentialsPlugin, PluggableMptpClient, TrMptpElapsedClock,
};
use mptp_wire::cookies::InMemCookiesJar;

let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
    Shared::new(MptpElapsedClock::new(runtime_clock), CoreAlloc);
let plugins = MptpPlugins::new(
    MptpCookiePlugin::new(
        jar,
        clock,
        std::alloc::Global,
        Some("api.example.com"),
        true,
    ),
    MptpTokenCredentialsPlugin::new(credential_provider, std::alloc::Global),
    MptpAuthAttemptPolicy,
);
let client = PluggableMptpClient::new(low_level_client, plugins);
```

调用者只走标准 `TrMptpClient` 流程：`request_roundtrip_async(prefix)` 快照请求前缀，
发送请求体与可选 suffix，然后 `recv_resp_prefix_async`。客户端在发送前运行 credential
prepare 与 cookie target/attach，在回复前缀到达后（包括 401/403/5xx）运行 cookie
apply、credential observe 与策略，并在满足可恢复 401、可重放、非流式、请求体完整捕获、
未发 suffix 与预算条件时自动获取凭据并重试一次。`Call` 默认不可重放；幂等 unary 需要在
自己的请求前缀包装类型中覆盖 `TrRequestPrefix::replayability`。`Pull` / `Push` 与已发
suffix 不重试。`MptpPlugins::empty()` / `NoAttemptPolicy` 不启用自动重试；凭据插件与
`MptpAuthAttemptPolicy` 是显式装配选择。

`runtime_clock` 应来自宿主的 `abs_art::TrClock`；测试可使用
`abs_art-mock_clock::ManualClock`。不要传 `Duration::ZERO` 掩盖过期。新客户端的请求
写端会在等待回复前缀前半关闭，旧会话在凭据获取成功后、建立重试尝试前释放。

`PluggableMptpClient` 还实现了 `mptp_msging::TrMptpClientBumpExt`（`mptp_client` 根部
重导出）。引入该 trait 后，可以用 `client.invoke("/api/me").body_bytes(...).send_async()`
等方法糖；通用层只调用默认目标的 `request_roundtrip_async`，不包含 `MptpClient` 的
`.dock()`、prepare 或 ring 逻辑。低层 `MptpClient` 的原有 `RequestBuilder` 与
`Response<C>` 兼容路径保持不变。

#### 3.4.2 RPC typed 旧策略入口（保留给 #12）

`rpc_core_v1` 的 typed unary 入口目前仍使用 `ClientPolicy`：

```rust
use std::sync::Arc;
use rpc_core_v1::client::ClientPolicy;
use mptp_wire::cookies::InMemCookiesJar;

let jar = Arc::new(InMemCookiesJar::new(std::alloc::Global));
let policy = ClientPolicy::new()
    .with_cookie_jar(Arc::clone(&jar))
    .with_cookie_default_host("api.example.com")
    .with_cookie_secure(true);
```

`ClientPolicy` 持有 jar；`call_endpoint_typed_with_policy_async` 在每次尝试前构造
`CookieRequestTarget` 并调用 `attach_cookie_header_async`，在收到回复后（包括 401/403）
调用 `apply_set_cookie_header_async`。因此业务调用点不需要接触 `Cookie` 头。
`with_cookie_default_host` 是当前协议下必需的 host 来源；没有它，`cookie_request_target`
返回 `None`，不会自动挂 Cookie。认证场景还需要 `AuthManager`（或自定义
`TrCredentialManager`）与 `with_cookie_secure(true)`；401 挑战后的有限重试逻辑见
[`crates/rpc_core_v1/src/client/policy.rs`](../crates/rpc_core_v1/src/client/policy.rs)
与 [`crates/rpc_core_v1/tests/policy_e2e.rs`](../crates/rpc_core_v1/tests/policy_e2e.rs)。
这条 RPC typed 路径将在 #12 中直接替换为基于新插件管理器的实现；在此之前
`mptp_client::policy_` 保留其使用的旧策略核心类型。

---

## 4. 一张对照表

| 你调用的 API | 请求在连接上发送了什么 | 服务端 / 对端的预期反应 |
| --- | --- | --- |
| `client.view("/hello").send_async()` | `RequestPrefix`：`01 a6 "/hello" c0`；无体 | `MptpServlet` 接受子流、读前缀、调用 handler；handler 写回复前缀/体 |
| `.header_text_named("x-trace-id", "demo-1")` | 请求头表增加一个键为字符串、值为 `Obj(text)` 的 entry | 服务端 `session.headers()` / `MptpContext.headers()` 可见 |
| `.body_bytes(b"abc")` | 头表增加 `Body_Size = 3`，随后发送 `61 62 63` | handler 用 `req_body_async()` 读取；不读则收尾 drain |
| `.header(StdHeaderKey::Cookie, value)` | 头表增加 `Cookie`（`0xB3`）entry，值为 `Obj(CookieHeader)` | 通用 handler 解码 `CookieHeader`；`AuthMiddleware` 另读 AuthToken cookie |
| handler `.add_header(Set_Cookie, value)` | 回复头表出现 `Set-Cookie`（`0xD3`）entry，值 `Obj(SetCookieDirective)` | 客户端解析并写入 jar / 清理或轮换凭据 |
| `PluggableMptpClient` + 标准 `TrMptpClient` | 与手工构造相同的前缀；credential/cookie prepare、回复观察与必要时的一次认证重放由插件客户端自动完成 | 可恢复 401 且请求可重放/非流式/未发 suffix/预算内时重试一次；403、流式、suffix 与不可重放请求不登录 |
| `ClientPolicy` + `call_endpoint_typed_with_policy_async` | 旧 RPC typed 策略入口（#12 前）；cookie jar 的 attach / apply 与 401 挑战重试仍由该策略层自动完成 | 服务端返回 401/403 时按 `Auth_Challenge` 与策略有限重试，403 不登录 |

---

## 5. 相关文档与代码索引

- 协议总览：[`2026-10-20-0200-mptp-protocol.md`](2026-10-20-0200-mptp-protocol.md)
- 结构化 Cookie / `InMemCookiesJar` 设计背景：
  [`2026-12-15-1225-cookies-jar.md`](2026-12-15-1225-cookies-jar.md)
- AuthToken Cookie：
  [`2026-12-15-1900-auth-token-cookie.md`](2026-12-15-1900-auth-token-cookie.md)
- 认证挑战与有限重试：
  [`2026-12-15-1935-auth-challenge-flow.md`](2026-12-15-1935-auth-challenge-flow.md)、
  [`2026-12-16-0634-client-server-policy.md`](2026-12-16-0634-client-server-policy.md)
- 请求前缀 / 头表 / 体：
  [`crates/mptp_wire/src/prefix.rs`](../crates/mptp_wire/src/prefix.rs)、
  [`crates/mptp_wire/src/headers_.rs`](../crates/mptp_wire/src/headers_.rs)
- Cookie 形状、线格式、jar：
  [`crates/mptp_wire/src/cookies/shape_.rs`](../crates/mptp_wire/src/cookies/shape_.rs)、
  [`crates/mptp_wire/src/cookies/wire_.rs`](../crates/mptp_wire/src/cookies/wire_.rs)、
  [`crates/mptp_wire/src/cookies/jar_.rs`](../crates/mptp_wire/src/cookies/jar_.rs)
- 服务端认证 / 挑战 / pending headers：
  [`crates/mptp_serving/src/auth.rs`](../crates/mptp_serving/src/auth.rs)
- 客户端操作策略与自动 cookie：
  [`crates/rpc_core_v1/src/client/policy.rs`](../crates/rpc_core_v1/src/client/policy.rs)
- 新插件客户端与自动策略：
  [`crates/mptp_client/README.md`](../crates/mptp_client/README.md)、
  [`crates/mptp_client/src/pluggable_.rs`](../crates/mptp_client/src/pluggable_.rs)、
  [`crates/mptp_client/src/plugins/mod.rs`](../crates/mptp_client/src/plugins/mod.rs)
