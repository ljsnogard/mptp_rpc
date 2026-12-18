# mptp_msging

传输无关的 MPTP 请求构建层。它向实现 `TrMptpClientBumpExt`（关联 `Bump` 满足
`TrBumpListAlloc + AllocatorClone + Send + Sync`，且客户端实现 `Borrow<Bump>`）的客户端
提供 `request` / `head` / `view` / `post` / `drop` / `push` / `pull` / `invoke` 方法糖，
以及携带独立 Bump 的 `RequestBuilder` 和通用 `Response`。当前 `mptp_smux::MptpClient` 与
`mptp_client::PluggableMptpClient` 已实现该 trait。

本 crate 不包含 dock、prepare、ring 或 smux 配置；请求体与后缀通过
`TrRoundtripSession` 的标准发送接口交给具体客户端。请求发送完成后通过
`abs_mptp::client::TrMptpCloseReqSession` 子 trait 半关闭写端。

低层 `MptpClient` 原有的 `RequestBuilder`、`.dock()`、`Response<C>` 与
`rpc_core_v1` 依赖保持兼容；通用层是并行的共享实现。
