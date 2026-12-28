# mptp_client

带插件系统、客户端中间件链与可注入策略的高层 MPTP 客户端。低层 `mptp_smux::client::MptpClient`
继续只负责连接、会话与线格式；本 crate 把 cookie、credential、请求初始化器、认证挑战策略、
重定向策略与通用中间件组织为插件子系统，由 `PluggableMptpClient<C, P, B = DefaultBump>`
组合使用，并实现标准的 `abs_mptp::client::TrMptpClient`。

## 插件管理器

`TrMptpPluginsManager` 用 GAT 暴露各子系统视图：

```rust
pub trait TrMptpPluginsManager {
    type Cookies<'a>: TrMptpCookiesPlugin + 'a where Self: 'a;
    type Credentials<'a>: TrMptpCredentialsPlugin + 'a where Self: 'a;
    type AuthChallengePolicy<'a>: TrMptpAuthChallengePolicy + 'a where Self: 'a;
    type RedirectPolicy<'a>: TrMptpRedirectPolicy + 'a where Self: 'a;
    type RequestInitialiser<'a>: TrMptpRequestInitialiser + 'a where Self: 'a;
    type Middleware<'a>: TrMptpClientMiddleware + 'a where Self: 'a;
    type ErrorPolicy<'a>: TrMptpErrorPolicy + 'a where Self: 'a;

    fn cookies(&self) -> Self::Cookies<'_>;
    fn credentials(&self) -> Self::Credentials<'_>;
    fn auth_challenge_policy(&self) -> Self::AuthChallengePolicy<'_>;
    fn redirect_policy(&self) -> Self::RedirectPolicy<'_>;
    fn request_initialiser(&self) -> Self::RequestInitialiser<'_>;
    fn middleware(&self) -> Self::Middleware<'_>;
    fn error_policy(&self) -> Self::ErrorPolicy<'_>;
}
```

- **槽位恒存在**：类型上每个子系统都存在；不启用某子系统时使用默认无害实现
  （`NoCookies`、`NoCredentials`、`AuthChallengePolicy::none()`、`RedirectPolicy::none()`、
  `NoRequestInitialiser`、`NoClientMiddleware`、`NoErrorPolicy`）。
- **不假设同寿命/同进程**：视图可以是借用、拥有句柄或远程代理，不要求是 manager 内字段的
  引用。共享生命周期使用 `mm_ptr::Shared`/`Weak`（不使用 `Arc`）；`Weak` 升级失败时按
  未挂载处理，走默认无害路径。
- **新增子系统不增加客户端泛型参数**：在 manager 上加一个 GAT 槽位即可。
- 策略只返回动作或改写上下文；请求准备、凭据获取、重试、重定向、预算/取消/循环门控由
  客户端引擎统一执行。
- `ErrorPolicy` 槽位是预留扩展点：引擎在逻辑操作以非取消错误结束时调用
  `on_error(&MptpErrorContext)`，当前唯一动作是 `ErrorAction::Return`。

## 构造示例

```rust
use abs_mm::CoreAlloc;
use mm_ptr::Shared;
use mptp_client::{
    AuthChallengePolicy, MptpCookiePlugin, MptpElapsedClock, MptpPlugins,
    MptpTokenCredentialsPlugin, PluggableMptpClient, RedirectPolicy, TrMptpElapsedClock,
    plugins::{HeaderRule, HeaderRules},
};
use mptp_wire::cookies::InMemCookiesJar;

let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
let clock: Shared<dyn TrMptpElapsedClock, CoreAlloc> =
    Shared::new(MptpElapsedClock::new(runtime_clock), CoreAlloc);
let rules = HeaderRules::new()
    .push(HeaderRule::host("api.example.com").header("x-client", "worker-7"));
let plugins = MptpPlugins::empty()
    .with_cookies(MptpCookiePlugin::new(
        jar,
        clock,
        std::alloc::Global,
        Some("api.example.com"),
        true,
    ))
    .with_request_initialiser(rules)
    .with_credentials(MptpTokenCredentialsPlugin::new(login_provider, std::alloc::Global))
    .with_auth_challenge_policy(AuthChallengePolicy::retry_on_missing_or_invalid())
    .with_redirect_policy(RedirectPolicy::limited(10));
let client = PluggableMptpClient::new(low_level_client, plugins);
```

`runtime_clock` 是宿主的 `abs_art::TrClock` 值（例如运行时提供的时钟）；不要把系统挂钟或
`Duration::ZERO` 传进来掩盖过期。

## 中间件与 Extensions

通用中间件按**一次逻辑操作**执行（内部认证重试与重定向不重复触发）：

1. 请求初始化器（`TrMptpRequestInitialiser`）按注册顺序运行，可改请求头/写 Extensions；
2. `on_request` 按注册顺序运行，可短路（返回 `MptpMiddlewareAction::ShortCircuit(status)`）；
3. 引擎执行尝试循环/重定向；
4. 最终响应确定性后 `on_response` 按逆序运行，可观察/改写状态与回复头；非取消错误走
   `on_error`。后置钩子只向已进入的条目派发。

前置与后置之间只通过拥有所有权的 `MptpRequestExtensions<A>`（类型化、allocator 感知）和
上下文计数通信，不存在把可变上下文借给 `next` 后无法再借用的生命周期限制。短路合成响应没有
底层通道，调用方不应再读取其回复体/后缀流（会返回 `MptpClientError::ShortCircuit`）。

`HeaderRule` 按目标 host（大小写不敏感精确匹配）+ 请求 path 前缀匹配；`HeaderRule::header`
会把标准头名（忽略大小写与 `-`/`_`）映射到协议数值键，只填补请求尚未显式设置的键，
显式 `-H`/中间件设置的同名头优先。`HeaderRules` 用于组合多条规则。

## Cookie 子系统与记录持久化

- `MptpCookiePlugin` 包装共享 `InMemCookiesJar` 与 `TrMptpElapsedClock`，负责按目标 host /
  请求 path 附加 `Cookie` 与写回 `Set-Cookie`；显式 `Cookie` 头不被覆盖。
- `mptp_client::cookies` 提供 `no_std` 作用域/记录核心：`MptpCookieRecords` 按与 jar 一致的
  作用域规则维护存活记录，`encode_text` / `load_text` 使用行文本格式
  `mptp-cookie-v1<TAB>host_hex<TAB>path_hex<TAB>type_hex<TAB>data_hex<TAB>expires_unix_ms`；
  `MptpCookieRecordPlugin` 包装任意 cookie 插件并在应用 `Set-Cookie` 时同步记录，
  记录访问与墙钟由 `TrMptpCookieRecordSink` 适配。文件读写留在标准库适配层 / CLI。

## 认证挑战与重定向策略

- `TrMptpAuthChallengePolicy::on_auth_challenge(&AuthChallengeContext)` 返回 `Return` 或
  `AcquireCredentialThenRetry`；内置 `AuthChallengePolicy::none()` 与
  `AuthChallengePolicy::retry_on_missing_or_invalid()`。策略不依赖 cookie jar；凭据插件
  （如 `MptpTokenCredentialsPlugin`）负责挑战观察、epoch、singleflight 与获取。通用登录请求
  由 `MptpLoginRequestProvider`（配置 method/location/body，经注入的 `TrMptpLoginExecutor`
  执行）提供；调用方也可以注入自己的 `TrMptpCredentialProvider`。
- 认证恢复硬门控：请求可重放、非 `Pull`/`Push` 流式、请求体已完整发出且已捕获、未开始请求
  后缀、尚未用过认证恢复、未取消；策略无法绕过。
- `RedirectPolicy` 默认 no-follow；`limited(max)` 与 `custom(closure)` 可用。301/302 保持
  原方法并受可重放门控重放请求体；303 改为无体 `View` 并丢弃请求体/后缀（不要求原请求可
  重放）。`Location` 只接受同连接路径（`/` 开头且非 `//`），用 `normalize_path` 规范化；
  缺失/非法不跟随。引擎另有 64 跳硬上限与 `(方法, 规范化路径)` 循环检测，策略无法无限
  重定向。跟随前先应用响应 `Set-Cookie`，新路径重新走 Cookie/凭据准备。

## 标准客户端路径与请求头优先级

调用者只按标准 `TrMptpClient` / `TrRoundtripSession` 流程使用：

1. `request_roundtrip_async(prefix)` 同步快照任意 `TrRequestPrefix`（方法、位置、头表与
   `replayability`）；
2. 逻辑操作开始时运行请求初始化器 → 中间件前置 → 每次尝试先 credential `prepare`，再解析
   cookie 目标并 `attach_cookie`；
3. 协议必需头（`Body_Size`、`Body_Transfer`、`Body_Type`、`Data_Type_Id`、`Accept`）与
   调用方/中间件已有 `Cookie` / `Authorization` 在插件之后恢复，插件不能覆盖；
4. 发送请求体与可选 suffix；等待回复前缀前自动半关闭请求写端；
5. 回复前缀到达后先应用 `Set-Cookie`、credential `observe_response`，再交给 3xx / 认证策略；
   最终响应或非取消错误经过中间件后置后返回。

默认 `Call` 不可重放；需要认证恢复/301/302 跟随的幂等 unary 应在自己的请求前缀包装中覆盖
`TrRequestPrefix::replayability` 返回 `RequestReplayability::Replayable`。`Pull` / `Push`
与已发请求 suffix 的请求永不自动认证重试或同方法重定向。`PluggableMptpClient` 不提供绕过
插件的 `Deref` 或低层逃生口；需要策略无关行为时直接使用 `MptpClient`。

## 通用方法糖

`PluggableMptpClient` 实现了 `mptp_msging::TrMptpClientBumpExt`：引入该 trait 后可以直接使用
`request` / `head` / `view` / `post` / `drop` / `push` / `pull` / `invoke` 与
`request_prefix`。它只使用 `TrMptpClient::request_roundtrip_async` 的默认目标路径，
不包含 `MptpClient` 的 `.dock()` / prepare / ring 逻辑。

## 错误与 allocator

- 插件错误由插件自己的 `Error` 与 allocator 持有；客户端在边界处把它们装箱进
  `MptpClientError<B>`（`CookiePlugin` / `CredentialPlugin`），不复制或改写插件错误文本。
- 初始化器/中间件可直接返回 `MptpClientError<A>`；重定向策略错误映射为
  `MptpClientError::Redirect(&'static str)`；短路响应的体/后缀流读取返回
  `MptpClientError::ShortCircuit`。
- 取消单独映射为 `MptpClientError::Cancelled`；传输/协议失败保留低层 `ClientError`。
- 凭据获取失败（非取消）不变成客户端错误：客户端返回当前回复（通常是 401），调用者仍可读取
  该回复体。

## 与 RPC 层的边界

本 crate 只负责 MPTP 协议层。RPC typed body codec、`ClientProxy` / `#[rpc]` 宏位于
`rpc_core_v1`；#12 之后它们直接复用本 crate 的 `PluggableMptpClient` 生命周期与插件契约。
旧 `policy_` 策略核心类型已移除，`mptp_client` 的插件契约不依赖 RPC 类型或宏。
