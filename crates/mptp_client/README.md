# mptp_client

带插件系统的高层 MPTP 客户端。低层 `mptp_smux::client::MptpClient` 继续只负责连接、
会话与线格式；本 crate 把 cookie、credential、attempt policy 等横切能力组织为插件子系统，
由 `PluggableMptpClient<C, P, B = DefaultBump>` 组合使用。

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
  （`NoCookies`、`NoCredentials`、`AuthAttemptPolicyPlugin`）。
- **不假设同寿命/同进程**：视图可以是借用、拥有句柄或远程代理，不要求是 manager 内字段的
  引用。共享生命周期使用 `mm_ptr::Shared`/`Weak`（不使用 `Arc`）；`Weak` 升级失败时按
  未挂载处理，走默认无害路径。
- **新增子系统不增加客户端泛型参数**：在 manager 上加一个 GAT 槽位即可。

## 默认组合

```rust
use abs_mm::CoreAlloc;
use mm_ptr::Shared;
use mptp_client::{MptpCookiePlugin, MptpPlugins, PluggableMptpClient};
use mptp_wire::cookies::InMemCookiesJar;

let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
let plugins = MptpPlugins::new(
    MptpCookiePlugin::new(jar, Some("api.example.com"), true),
    mptp_client::NoCredentials,
    mptp_client::AuthAttemptPolicyPlugin,
);
let client = PluggableMptpClient::new(low_level_client, plugins);
```

## 操作

`PluggableMptpClient::send_unary_async` 接受 `MptpUnaryRequest`（方法、路径、可重放请求体、
额外头与 `OperationCapabilities`），按以下顺序执行每次尝试：

1. credential `prepare_request_async`
2. cookie `attach_cookie_async`
3. 发送请求并接收回复
4. 回复到达后（含 401/403/非 200）cookie `apply_set_cookie_async` 与
   credential `observe_response`
5. 尝试策略决定返回 / 重试 / 获取凭据后重试

重试、预算、取消与 singleflight 语义沿用 #4：只有可重放且幂等的 unary 才能在 401
Missing/Invalid 时获取凭据并重试一次；403 不登录；非幂等/不可重放不重试。

`MptpUnaryRequest` 当前是 MPTP 级原始 unary 请求；RPC typed body codec、`ClientProxy` 与
`#[rpc]` 宏的适配由后续 issue 跟踪。
