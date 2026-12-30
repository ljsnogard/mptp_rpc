# mptp_wire

MPTP 的**传输无关线上格式**：前缀、头表、限长体与分块体。

本 crate 负责：

- `RequestPrefix` / `ResponsePrefix` 的具体类型；
- `Headers` / `HeaderKey` / `HeaderVal` / `U16OrStr`；
- 按 MPTP 规定的顺序读写 MessagePack 前缀；
- 前缀编解码错误 `MessagingError`；
- 限长体 / 分块体的具体读写视图（`limited` / `chunked`）；
- 精确读取固定长度时的具体错误 `ReadExactError`。

它不依赖 `smux_v1`、dock、ring 或任何客户端 / 服务端实现；`mptp_smux` 与未来的
`mptp_quic` 都应依赖它，而不是各自实现一份前缀 / 体格式 codec。它是 `no_std + alloc`
的，错误类型使用 `core::error::Error`。

## MessagePack 实现选择

运行时使用 **denco 体系**：`abs_denco` 的 trait + `mp_denco` 的 MessagePack
编解码器。

原因：

- 前缀是**多个连续的顶层 MessagePack 值**，不是单个 serde value；对整体结构体派生
  serde 会多写容器头；
- 编解码直接面向 `abs_buff::TrBuffRead` / `TrBuffWrite`，读前缀时不越过体的第一个字节；
- 每个 await 点都可以接取消令牌；
- `mp_denco` 是 `no_std`，并支持 `abs_denco` 的 allocator / arena 体系。

`rmp-serde` 只作为 dev-dependency 用于字节互操作 / 黄金测试，不进入运行时依赖；这与
denco 项目自身的 `mp_denco/tests/interop_.rs` 做法一致。

## 语义头键 / 头值与 denco 适配器

`U16OrStr::U16` 直接保存 `abs_mptp::spec::StdHeaderKey`，`HeaderVal::Std` 直接保存
`StdHeaderVal`（`HeaderVal::Num` 保留裸 `u16` 兼容形态）；线上仍是裸 `u16`。`abs_mptp`
保持不依赖 denco：

- 合法值域的唯一权威声明在 `abs_mptp`：`StdHeaderKey::try_from` / `StdHeaderVal::try_from`
  里的 `match` 列出全部标准常量与仓库中出现过的具体值，其余 `u16` 一律非法；新增合法值
  只改该 `match`。编码方向保留 `into_inner` / `From<Self> for u16`（`TryInto<u16>`）。
- `U16OrStr`（数字 | 字符串）与 `HeaderVal`（数字 | 对象）都是**无 tag 联合**；v0.3
  的自动 untagged 只接受静态叶子 payload，带适配器的语义 payload 会被拒绝 / 退回
  tagged，因此这两个联合继续手写 `NeedValueOneOf` / 对象分派，转换只调用上述
  `TryFrom` / `Into`。
- 需要派生 codec 的字段直接写 `StdHeaderKey` / `StdHeaderVal`，用
  `#[denco(as = TryFromInto<u16>)]`（或 `FromInto<u16>`）让 denco 调用 `abs_mptp`
  的转换实现；`mptp_wire` 不再有本地包装类型。字面 `#[denco(as = u16)]` 不是转换
  简写：`as` 需要一个实现 `TrEncode<Target>` / `TrDecode<Target>` 的适配器。
- 头表读侧：数字键由 `HeaderKeyDecoder` 调 `StdHeaderKey::try_from`，数字值由
  `TryFromInto<u16>` 适配器调 `StdHeaderVal::try_from`；非法编码报
  `MessagingError::Decode`（`ValidationFailed`）。写侧外部 `TrHeaders` 的未登记数字编码
  报 `MessagingError::InvalidHeaderCode`。
- `Body_Size` 的长度也走同一白名单；运行期长度未登记时（或超过 `u16::MAX`），请求
  builder 与服务端定长回复都退回分块声明，避免任意长度被截断或整条回复失败。

## 不负责

- 子流 open / accept / reset；
- dock / stream ID、ring / buffer 注入；
- 一次请求内部的会话顺序与半关闭（当前由 `mptp_smux::MptpSession` 承担，目标共享为
  `mptp_session`）；
- 应用路由、RPC 语义与业务体序列化。

详细职责边界见 [`dev-notes/2026-11-10-0730-mptp-smux.md`](../dev-notes/2026-11-10-0730-mptp-smux.md)。
