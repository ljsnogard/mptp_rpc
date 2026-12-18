# mptp_client

带插件系统的高层 MPTP 客户端。低层 `mptp_smux::client::MptpClient` 继续只负责连接、
会话与线格式；本 crate 把 cookie、credential、attempt policy 等横切能力组织为插件子系统，
由 `PluggableMptpClient<C, P, B = DefaultBump>` 组合使用，并实现标准的
`abs_mptp::client::TrMptpClient`。

## 插件管理器

`TrMptpPluginsManager` 用 GAT 暴露各子系统视图：

```rust
pub trait TrMptpPluginsManager {
    type Cookies<'a>: TrMptpCookiesPlugin + 'a where Self: 'a;
    type Credentials<'a>: TrMptpCredentialsPlugin + 'a where Self: 'a;
    type AttemptPolicy<'a>: TrMptpAttemptPolicyPlugin + 'a where Self: 'a;

    fn cookies(&self) -> Self::Cookies<'_>;
    fn credentials(&self) -> Self::Credentials<'_>;
    fn attempt_policy(&self) -> Self::AttemptPolicy<'_>;
}
```

- **槽位恒存在**：类型上每个子系统都存在；不启用某子系统时使用默认无害实现
  （`NoCookies`、`NoCredentials`、`NoAttemptPolicy`）。
- **不假设同寿命/同进程**：视图可以是借用、拥有句柄或远程代理，不要求是 manager 内字段的
  引用。共享生命周期使用 `mm_ptr::Shared`/`Weak`（不使用 `Arc`）；`Weak` 升级失败时按
  未挂载处理，走默认无害路径。
- **新增子系统不增加客户端泛型参数**：在 manager 上加一个 GAT 槽位即可。

## 默认组合

`MptpPlugins::empty()` 三个槽位都是 no-op，不会隐式登录或重试。需要 cookie 自动携带时，
按当前连接配置提供共享 jar、elapsed 时钟、默认 host 与 secure 标志：

```rust
use abs_mm::CoreAlloc;
use mm_ptr::Shared;
use mptp_client::{
    MptpCookiePlugin, MptpElapsedClock, MptpPlugins, NoAttemptPolicy, NoCredentials,
    PluggableMptpClient, TrMptpElapsedClock,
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
    NoCredentials,
    NoAttemptPolicy,
);
let client = PluggableMptpClient::new(low_level_client, plugins);
```

`runtime_clock` 是宿主的 `abs_art::TrClock` 值（例如运行时提供的时钟）；不要把系统挂钟或
`Duration::ZERO` 传进来掩盖过期。需要认证恢复时，再把 credential 插件与
`MptpAuthAttemptPolicy` 装配进 manager：默认 token 凭据由 `MptpTokenCredentialsPlugin`
自己处理挑战观察、epoch 与 singleflight，cookie 子系统只负责 `Cookie` / `Set-Cookie`
挂载与写回。

## 标准客户端路径

调用者只按标准 `TrMptpClient` / `TrRoundtripSession` 流程使用：

1. `request_roundtrip_async(prefix)` 同步快照任意 `TrRequestPrefix`（方法、位置、头表与
   `replayability`），再在客户端自己的 allocator 上准备请求；
2. 每次尝试先运行 credential `prepare_request_async`，再解析 cookie 目标并运行
   `attach_cookie_async`；协议必需头（`Body_Size`、`Body_Transfer`、`Body_Type`、
   `Data_Type_Id`、`Accept`）与调用方已有的 `Cookie` / `Authorization` 在插件之后恢复；
3. 发送请求体与可选 suffix；等待回复前缀前自动半关闭请求写端；
4. 回复前缀到达后（包括 401/403/5xx）依次运行 cookie `apply_set_cookie_async`、
   credential `observe_response` 与尝试策略的分类/决策；
5. 只有 401 `MissingToken` / `InvalidToken`、可重放、非流式、请求体完整捕获且已发出、
   尚未发送 suffix、且仍有尝试额度时，才获取凭据并释放旧会话、重建前缀并重放请求体
   一次；其余情况返回当前回复。

默认 `Call` 不可重放；需要认证恢复的幂等 unary 应在自己的请求前缀包装中覆盖
`TrRequestPrefix::replayability` 返回 `RequestReplayability::Replayable`。`Pull` / `Push`
与已发请求 suffix 的请求永不自动重试。`PluggableMptpClient` 不提供绕过插件的 `Deref`
或低层逃生口；需要策略无关行为时直接使用 `MptpClient`。

## 通用方法糖

`PluggableMptpClient` 实现了 `mptp_msging::TrMptpClientBumpExt`：引入该 trait 后可以直接使用
`request` / `head` / `view` / `post` / `drop` / `push` / `pull` / `invoke` 与
`request_prefix`。它只使用 `TrMptpClient::request_roundtrip_async` 的默认目标路径，
不包含 `MptpClient` 的 `.dock()` / prepare / ring 逻辑；请求前缀的 bump 由客户端通过
`Borrow<Bump>` 提供，构造完成后随前缀移交给会话。

```rust
use mptp_client::{MptpPlugins, PluggableMptpClient, TrMptpClientBumpExt};

let client = PluggableMptpClient::new(low_level_client, MptpPlugins::empty());
let response = client
    .invoke("/api/goods")
    .body_bytes(&encoded_body)
    .send_async()
    .await?;
```

低层 `MptpClient` 仍保留原有 `RequestBuilder`、`.dock()`、`Response<C>` 与
`rpc_core_v1` 兼容路径；通用层是并行的共享实现。完整的请求体 / 后缀类型与通用
`Response` 由 `mptp_msging` 提供。

## 错误与 allocator

- 插件错误由插件自己的 `Error` 与 allocator 持有；客户端在边界处把它们装箱进
  `MptpClientError<B>`（`CookiePlugin` / `CredentialPlugin`），不复制或改写插件错误文本。
- 取消单独映射为 `MptpClientError::Cancelled`；传输/协议失败保留低层 `ClientError`。
- 凭据获取失败（非取消）不变成客户端错误：客户端返回当前回复（通常是 401），
  调用者仍可读取该回复体。

## 与 #12 的边界

本 crate 只负责 MPTP 协议层。RPC typed body codec、`ClientProxy` / `#[rpc]` 宏以及
`rpc_core_v1::ClientPolicy` 的替换留给 #12；此前 `rpc_core_v1` 仍使用旧
`mptp_client::policy_` 中保留的策略核心类型。`mptp_client` 的插件契约不依赖 RPC 类型
或宏。
