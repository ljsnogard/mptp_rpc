# 认证挑战与无感验证：公共 / 受保护资源场景研判

- 日期：2026-12-15
- 状态：**研判草案（未定稿）**。正式决策仍需 GitHub issue 讨论；本文只把现有 cookie、
  AuthToken 和 session 设计放进一个具体场景里分析。
- 场景：客户端（主动端）连接一个服务端（被动端）；服务端同时提供**无需认证即可调用的
  RPC API / 资源**和**必须认证后才能调用的 RPC API / 资源**。
- 相关文档：
  [`2026-12-15-1225-cookies-jar.md`](2026-12-15-1225-cookies-jar.md)（MPTP 结构化 Cookie、
  `InMemCookiesJar`）、[`2026-12-15-1900-auth-token-cookie.md`](2026-12-15-1900-auth-token-cookie.md)
  （MPTP AuthToken cookie 规范）、
  [`rpc-session-cookie-proposal-20261116-0843.md`](rpc-session-cookie-proposal-20261116-0843.md)
  （早期 session / cookie 提案，§13 已明确授权不进入 `#[rpc]` 宏）。
- 说明：本文区分两个问题：**客户端如何知道需要认证**（发现/挑战）和**已经认证过的客户端
  如何保持无感**（自动携带、过期后恢复）。两者不是同一个机制。

---

## 0. 结论摘要

1. **客户端不需要预先知道「哪个 API 需要哪些 token」。** 在 HTTP 式模型里，服务端才是
   授权事实来源：公共资源直接成功；受保护资源在缺少/无效凭据时返回 `401 Unauthorized`，
   并附带一个**结构化的认证挑战**（realm / scope / error / 可选的登录位置）。客户端
   通常只在第一次撞到 401 时才知道需要认证；之后的请求由 cookie jar 根据 host/path
   自动携带已获得的 AuthToken。
2. **服务端应保留两层状态语义**：
   - `401 Unauthorized`：没有有效凭据（缺失、过期、无效），请求**未被执行**；
   - `403 Forbidden`：凭据有效，但权限 / scope 不足；
   - `2xx`：公共资源或认证通过的资源。

   不要在 `200` 响应体里用业务错误伪装认证失败，也不要用 `403` 触发登录。
3. **挑战的推荐载体是结构化的响应头（`Obj`），不是 HTTP 文本 `WWW-Authenticate`。**
   MPTP 目前没有标准 `WWW_Authenticate` 头键；建议在 `abs_mptp::spec` 增加一个标准响应头
   （候选名 `Auth_Challenge`），值为带 `type_id` 的 MessagePack 对象，至少包含：
   `error`、`realm`、`scopes`，以及可选的 `scheme`、`login_location`。这与 MPTP 现有的
   结构化头值模型一致，也便于通用中间件处理；是否改为错误体承载见 §7 待定项。
4. **「无感」的核心不是重试，而是 cookie jar 自动附凭据。** 登录响应写入 AuthToken
   cookie 后，后续匹配 host/path 的请求自动带 `Cookie` 头，业务代码不碰 token；
   `Set-Cookie` 在成功响应里还可以做主动轮换，客户端 jar 自动更新。
5. **token 过期 / 缺失后的恢复无法只靠协议自动完成。** MPTP 当前是一条 channel 一次
   请求 / 回复、没有请求 ID 与自动重放约定；401 之后要重新认证，必须由客户端再次发出
   请求。请求体可能已经发送、后缀流不可重放、非幂等调用有副作用；让协议自动「重放」需要
   新的请求边界、幂等键 / 重放语义，代价远大于收益。
6. **推荐分层**：
   - 协议层：标准化 401/403 语义、认证挑战、AuthToken cookie、`Set-Cookie` 登录/注销
     行为，以及「401 在业务执行之前产生」的约定；
   - 客户端框架：cookie jar（自动携带/更新）+ 可配置的 AuthManager / 拦截器，在收到
     `invalid_token` / `missing_token` 时让登录或刷新一次，并**只对可安全重放的请求**
     重试；
   - 服务端：路由 / middleware / endpoint metadata 决定哪些资源受保护；不进入
     `#[rpc]` 宏，也不要求客户端编译期知道策略。
7. **多个 token / 多个认证域**是本文暴露的重点缺口：挑战可以说明 realm/scope，但当前
   AuthToken 标准只有固定 cookie key，同一 host + 同一 path 下的多个独立 token 会互相
   覆盖。v1 需要明确「一个 host/path 范围一个 AuthToken」的前提，或定义多 realm 的
   cookie key / path 分区策略（§7）。

---

## 1. 现有设计提供的前提

在分析这个场景前，列出当前笔记已经定下或倾向的约束：

1. **客户端 jar 自动按 host + path 附加 cookie**：cookie 有 host-only / Domain、Path、
   Secure、相对过期；AuthToken 是标准 key + 结构化 value 的一种 cookie 角色
   （见 `auth-token-cookie`）。
2. **AuthToken 安全属性**：`secure` 必须 true、默认 host-only、窄 Path、短 TTL / 轮换、
   有限生命周期；cookie 值是不透明 token，不把刷新 token / 长期 bearer token 塞进每次
   请求都发送的 cookie。
3. **授权不是 RPC 协议形状的一部分**：早期 session 提案 §13 已决定 v1 不在 `#[rpc]`
   宏里表达 Session / 授权。哪些端点需要授权由服务端 router / middleware / endpoint
   metadata 决定，客户端不应按宏生成代码静态推断。
4. **401/403 是既有契约**：401 表示无有效认证，403 表示认证有效但权限不足；
   客户端可以据此触发登录 / 提示无权限。
5. **MPTP 一条 channel 承载一次请求和回复**：没有请求 ID、没有多轮请求复用同一 channel
   的协议约定；请求体 / 后缀流在发送后可能无法重放。未来即使做 keep-alive session
   channel（旧提案 §12 的 Path B），也是同一 channel 顺序请求，仍然不是服务端自动重放。
6. **头表已支持同键多值**：`Set-Cookie` 可以重复；`Cookie` 请求头目前推荐单个聚合对象。
   结构化头值（`HeaderVal::Obj`）可以承载挑战对象、AuthToken 对象。

---

## 2. 问题一：客户端如何知道要带哪些 token？服务端如何引导？

### 2.1 不需要预先知道：401 + 挑战是服务端权威信号

在服务端同时有公共与受保护资源的场景里，客户端通常会：

1. 用当前 jar 自动携带的 cookie（可能没有 AuthToken）发出请求；
2. 公共资源直接 `2xx`，客户端不需要任何认证逻辑；
3. 受保护资源由服务端认证中间件拦截：无 token / 过期 / 无效 → `401`，附认证挑战；
4. 客户端 AuthManager 根据挑战找到对应的凭据来源 / 登录过程，获得 token 后存入 jar；
5. 后续请求自动携带；第一次请求需要重试（见 §3）。

这对应 HTTP 的 `401 + WWW-Authenticate` 惯例，但 MPTP 需要自己的结构化挑战，因为：

- MPTP 的 `Authorization` 是头值而非 HTTP 文本；
- AuthToken 是结构化 `Obj`，不是 `name=value` 文本；
- MPTP 没有 HTTP 的重定向 / 浏览器表单，也不该把认证策略塞进宏。

**为什么客户端不能只靠编译期/静态信息？**

- 同一服务可能在不同部署、不同租户下使用不同策略；把「哪些 API 需要什么权限」写进客户端
  协议 crate 会漂移，也与旧提案 §13「授权是服务端装配期策略」冲突；
- 即使客户端预先知道，服务端仍需校验（客户端只是 UX 提示），所以 401 挑战始终是
  正确性的最终来源；
- 预先发现最多是优化：客户端可以在缓存挑战后主动登录，避免首次 401 的往返，
  但不能取代服务端校验。

### 2.2 建议的挑战形状

建议在 `abs_mptp` 的标准头词汇中新增一个**服务端响应头**（候选名
`Auth_Challenge`，数值位于服务端响应头区段；具体编号待定），其值是一个
`HeaderVal::Obj`，载荷为 MessagePack 对象：

```text
AuthChallenge {
    error: AuthChallengeError,   // MissingToken / InvalidToken / InsufficientScope
    realm: Option<Str>,          // 认证域，可区分同一服务下的多个认证上下文
    scopes: [Str],               // 当前请求所需的权限范围；可为空
    scheme: Option<Str>,         // 可选：认证方式名称（如应用自定义的 "session" / "bearer"）
    login_location: Option<Str>, // 可选：认证资源位置 / 登录 API 的 location 或 URI
}
```

约束：

- `error` 用于让客户端区分「重新登录」和「补权限」：
  - `MissingToken`：请求未带凭据；
  - `InvalidToken`：token 过期/失效/被撤销；
  - `InsufficientScope`：token 有效，但当前 scope 不足。
- 挑战中**绝对不放 token、密码或内部存储 id**；它是服务端给客户端的公开引导信息。
- 认证挑战头可以出现在 `401`（缺失/无效凭据）和 `403`（scope 不足）响应中；
  `401` 应优先于 `403`，两者语义不混用。
- `login_location` 是最小引导：告诉客户端「去哪个公共资源取得凭据」。如果客户端已有
  配置（例如固定登录端点），可以忽略它；如果服务端没有提供，也可由客户端配置决定。
  不建议把登录端点做成必须预先编译进客户端的常量。
- 一个响应中是否需要多个挑战（多 auth scheme）可以后续扩展；v1 可以用单个对象内的
  `scheme`/`realm` 描述主认证要求。

### 2.3 为什么放在头里而不是只放在错误体里

两种方案都可用，但建议优先放在标准响应头：

- **通用中间件可直接处理**：客户端拦截器只读响应头就能决定是否登录/重试，不需要理解
  各个业务的错误体 schema；
- 与 MPTP 现有能力一致：头值可以是 `Obj`，适合结构化挑战；
- 错误体仍保留给业务错误；未来可以在响应体里放更详细的人类可读说明 / 文档链接，但
  认证决策不应依赖解码业务体。

如果最终决定不新增头键，也可以定义一个带 `Data_Type_Id` 的标准错误体作挑战；但那会
让 401 的处理依赖业务体解码，泛用性更差。本文建议采用标准头 + 结构化值，具体命名和
编号留待 issue。

### 2.4 服务端中间件的行为

服务端可以按现有 `mptp_serving` 的模型：

- 公共端点不挂认证元数据（或显式 `Public`）；
- 受保护端点由认证中间件读取 `Cookie` / `Authorization`：
  1. 无凭据 → `401` + `AuthChallenge { error: MissingToken, ... }`；
  2. 凭据存在但过期/无效 → `401` + `AuthChallenge { error: InvalidToken, ... }`；
     如该响应同时要清除旧 cookie，可附 `Set-Cookie`（过期指令）；
  3. 凭据有效但 scope/角色不足 → `403` + `AuthChallenge { error: InsufficientScope,
     scopes: [...] }`；
  4. 通过 → 执行 handler / 中间件下一个。
- 认证中间件应在**业务 handler 之前**完成判断并写回复；401/403 响应意味着本次请求
  没有产生业务副作用。这个约定对 §3 的重试安全性很重要。
- 登录端点本身是公共资源；登录成功响应通过 `Set-Cookie` 下发 AuthToken（见
  `auth-token-cookie` 的签发流程）。

### 2.5 可选的服务端发现 / 预登录

如果产品希望减少首次 401 往返，可以额外提供**公共发现资源**或固定的登录端点，
例如服务端发布一个认证元数据资源，说明认证方案、登录位置、realm/scope 与 token
策略。它是可选的优化，不属于 MPTP 协议层必须的机制；其内容也应由服务端作为普通
RPC/资源暴露，不要写死进 `#[rpc]` 宏或协议 core。

客户端也可以在第一次 401 后缓存 `(host, path, realm/scope) -> 认证要求`，后续对同一
资源直接尝试预先登录/带凭据；这是客户端缓存，不是协议新增的强制行为。

---

## 3. 问题二：已验证客户端如何无感验证？

### 3.1 有效 token 期间：cookie jar 自动完成

一旦登录响应写入了 AuthToken cookie：

- jar 按 host-only/Domain、Path、Secure、过期规则自动匹配；
- 后续请求在构造头表时自动附加 `Cookie` 聚合值，业务层不需要传 token；
- 服务端成功响应里也可以通过 `Set-Cookie` 续期 / 轮换 AuthToken（客户端 jar 自动更新）；
- 这段路径**不需要重试层**，也没有 401。

这是「无感验证」的主体：**凭据携带从业务调用中剥离，由连接/客户端级 jar 负责**。

### 3.2 token 缺失/过期时：为什么协议不能独自完成重试

假设客户端发了一个受保护请求，服务端返回 401：

1. 需要客户端再次发送请求才能得到受保护结果；服务端不能在同一个 401 响应里「等客户端
   改完请求头再继续处理同一份请求」——MPTP 没有多轮认证交换；
2. 请求体可能已经写完，尤其是 `Call` / `Post` 的定长体或 `Push` 后缀流；401 之后
   原请求的体通常无法重放；
3. `Pull` / `Push` 的 suffix 流以及长连接既有状态不能被透明重放；重新建立流需要业务
   层决定是否重新订阅；
4. 非幂等的 `Post` / `Drop` / `Call` 即使服务端保证 401 未执行业务，客户端也不一定
   愿意自动再发一次；某些业务可能不允许重复请求；
5. 若协议层要自动重试，需要定义请求 ID、重放/幂等契约、体缓存策略、取消/超时和流式
   请求的失败语义，等于给 MPTP 增加一层新事务语义，不是当前 cookie/session 设计的范围。

因此：**protocol 可以规定 401 的含义与前置挑战，但不能代替客户端重新发起请求。**
HTTP 世界也是同样的分层：401 由服务端发，认证/重试由 user agent 或应用 HTTP 栈完成。

### 3.3 推荐：协议契约 + 客户端 AuthManager 重试层（受限）

建议在协议之上、业务调用之下加一个可选的客户端认证层（可在 `MptpClient` / RPC helper
层或宏生成代理之外实现；具体放置位置与是否内置待定）：

```text
AuthManager / ClientAuthInterceptor
  ├─ 持有 cookie jar（自动携带 / 更新 AuthToken）
  ├─ 配置一个或多个 CredentialProvider（登录端点、用户名口令/refresh token 等）
  ├─ 观察响应头的 AuthChallenge（401/403）
  └─ 仅对"可重放且允许重试"的调用执行：重新认证一次 → 重发一次
```

行为规则（建议）：

1. **触发条件**：只对 `401` 且挑战 `error = MissingToken | InvalidToken` 触发重新认证；
   `InsufficientScope`（通常 403）不应触发登录，而应把权限不足交给应用处理。
2. **认证一次**：调用配置的 `CredentialProvider`（通常是公共登录 API），解析登录响应
   的 `Set-Cookie`；如果认证仍失败，**不得无限重试**，把原始 401/错误返回给调用者。
3. **重试一次，且只对可安全重放的请求**：
   - `Head` / `View` 等只读请求、请求体可完整重放的 unary `Call`/`Post`，可以在服务端
     保证「401 未执行业务」的前提下重试一次；
   - `Pull` / `Push` / 带 suffix 流的请求、或不可重放的大体/流式请求**不自动重试**，
     返回 401 让应用重新建立请求/订阅（或由应用显式选择重试）；
   - 有副作用的 `Post` / `Drop` / `Call` 建议默认不重试，除非应用显式声明幂等，或协议
     引入幂等键（见 §7）；
   - 服务端应保证 401 在 handler 执行前产生；如果 handler 已产生副作用后才返回 401，
     客户端重试会重复执行。
4. **不要隐藏错误**：认证层可以重试一次，但最终仍失败时要把 401/挑战传给调用者；
   不要把 401 变成业务层的普通错误。
5. **忽略显式 Authorization**：如果请求已显式带 `Authorization`，AuthToken cookie 的
   自动附加/重试策略应遵循 `auth-token-cookie` §3.6 的优先级，避免两个凭据来源冲突。

### 3.4 减少 401 往返的主动机制

以下都是可选的优化，不改变「401 由服务端决定」：

- **服务端主动续期**：任何成功响应都可以附带新的 `Set-Cookie: AuthToken...` 进行轮换
  或续期；客户端 jar 自动替换，不需要等过期后的 401。适合短 TTL 的滑动续期；
- **客户端缓存挑战**：第一次 401 后记录某 host/path 需要哪个 realm/scope 和登录位置，
  之后可先登录/先确认，减少无效请求；
- **客户端掌握过期时间**：AuthToken 的过期时间由 cookie 的 Max-Age 管理，客户端可在
  到期前主动刷新；需要应用提供刷新凭据（refresh token/长期凭据），且 refresh token
  不应放进每次请求都会发送的 cookie；
- **连接级 / 会话级认证**：如果未来把认证绑定到会话（例如 Path B 的持久 session
  channel 或服务端 session store），同一会话内可省去重复发送 token；但 token 过期后
  仍然只能通过 401/挑战让客户端重新认证，不能消除客户端重试的必要性。

### 3.5 认证层不应放进 `#[rpc]` 宏

沿用旧提案 §13：

- 宏只描述协议形状（方法、编码、端点、客户端代理），不表达「哪个方法需要哪个 token」；
- 服务端在 router / middleware / endpoint metadata 里声明保护策略；
- 客户端由 jar 自动携带凭据，AuthManager 负责登录/刷新/有限重试；
- 客户端不需要理解服务端策略；401/403 + 挑战就是约定。

---

## 4. 场景完整时序

```text
Client                                   Server
  │                                         │
  │ 1. View /public (无 AuthToken)          │
  │ ──────────────────────────────────────▶ │ 公共端点，直接处理
  │ ◀──────────────────────── 200 --------- │
  │                                         │
  │ 2. View /protected (jar 无 token)       │
  │ ──────────────────────────────────────▶ │ 认证中间件：缺凭据
  │ ◀── 401 + AuthChallenge{MissingToken,  │
  │       realm, scopes, login_location} ── │ 未执行业务
  │                                         │
  │ 3. AuthManager 调 login_location 登录   │
  │ ──────────────────────────────────────▶ │ 公共登录端点，验证用户
  │ ◀── 200 + Set-Cookie: AuthToken ... ─── │
  │     （jar 保存 AuthToken，带 secure/     │
  │       host-only/窄 Path/短 MaxAge）      │
  │                                         │
  │ 4. 重试 View /protected（一次）          │
  │ ──────────────────────────────────────▶ │ 认证中间件读取 Cookie，有效
  │ ◀──────────────────────── 200 --------- │
  │                                         │
  │ 5. 后续请求由 jar 自动附带 AuthToken     │
  │ ──────────────────────────────────────▶ │ 服务端校验与授权
  │                                         │
  │ 6. token 过期：                             │
  │ ──────────────────────────────────────▶ │ 401 + InvalidToken 挑战
  │ ◀────────────────────────────────────── │
  │    AuthManager 处理：                     │
  │    - 可重放请求：刷新/登录后重试一次      │
  │    - Pull/Push/不可重放：把 401 交给应用  │
  │                                         │
  │ 7. 登出：服务端撤销 token + Set-Cookie 过期 │
  │ ◀────────────────── 2xx + Set-Cookie ── │
```

---

## 5. 多层职责建议

| 层 | 职责 | 不负责 |
| --- | --- | --- |
| `abs_mptp` 协议 | 401/403 语义、结构化 `AuthChallenge` 标准、AuthToken cookie 标准、`Set-Cookie`/`Cookie` 头 | 具体登录算法、用户界面、业务授权策略 |
| `mptp_wire` | 挑战对象与 AuthToken 的 MessagePack 编解码、头值封装、多值头 | 认证流程编排、重试 |
| `mptp_smux` / `mptp_serving` | 请求/回复路径、响应头挂载、连接 secure 标志、认证 middleware 与 endpoint metadata | 在 `#[rpc]` 宏里表达授权；无脑自动重放 |
| 客户端 cookie jar | 按 host/path/Secure/过期自动存储、携带、更新、删除 AuthToken | 选择登录方式、解释 scope、业务重试 |
| 客户端 AuthManager | 挑战匹配、登录/刷新、凭据源管理、**有限且可配置的重试** | 把权限不足当登录失败；重试流式/非幂等请求 |
| 服务端 middleware | 401/403 判定、挑战、登录 Set-Cookie、注销撤销、业务执行前拦截 | 替客户端无感重试；保存客户端业务状态以重放请求 |

---

## 6. 结论（直接回答两个问题）

**问题 1：客户端如何知道要附带哪些 token？服务端如何引导？**

- 客户端通常**不需要预先知道**；服务端是权威。公共资源直接成功；受保护资源在缺少
  凭据时返回 `401` + 结构化 `AuthChallenge`（`error`、`realm`、`scopes`、可选
  `scheme`/`login_location`），在凭据不足时返回 `403` + `InsufficientScope`。
- 客户端 AuthManager 根据挑战里的 realm/scope 选择 CredentialProvider，调用公共登录
  资源；登录响应用 `Set-Cookie` 下发 AuthToken，jar 自动保存并以后自动携带。
- 可选地提供公共认证发现资源或缓存挑战，减少首次 401；但授权策略只属于服务端
  middleware / metadata，不进入 `#[rpc]` 宏。
- 多 token / 多 realm 需要明确 cookie key 与 path 分区策略（当前标准 AuthToken
  cookie key 在一个 host/path 范围只有一个值），这是 v1 的待定缺口。

**问题 2：已验证客户端如何无感验证？是重试层还是协议解决？**

- 有效 token 期间，**cookie jar 自动携带 + 服务端 Set-Cookie 主动轮换**就是无感验证；
  协议不需要重试。
- token 过期 / 缺失后，**协议无法独自完成重试**：MPTP 一条 channel 一次请求/回复，
  没有请求 ID、不能保证请求体可重放，suffix 流与有副作用调用更不能透明重放。让协议
  解决需要新的事务/幂等/重放语义，不建议放进 v1 cookie 设计。
- 推荐**协议约定 + 客户端有限重试层**：
  - 协议负责：401/403 语义、401 在业务执行前产生、结构化挑战、AuthToken cookie、
    `Set-Cookie` 登录/轮换/注销；
  - 客户端负责：AuthManager 在 `MissingToken`/`InvalidToken` 时登录/刷新一次；
    只对可重放、可重试的请求重试一次；流式/非幂等请求把 401 返回给应用；认证层失败
    不再循环。
- 可选的优化包括成功响应里主动刷新 AuthToken cookie、缓存挑战、到期前主动刷新
  （refresh token 不应放进每次请求发送的 cookie）。

---

## 7. 待定问题

1. **认证挑战的载体与名称**：新增标准响应头 `Auth_Challenge`（结构化 `Obj`），还是
   用标准错误体 + `Data_Type_Id`？头键编号、对象字段、版本/`type_id` 兼容策略。
2. **挑战字段最小集**：`error` / `realm` / `scopes` / `scheme` / `login_location`
   哪些必须、哪些可选？`realm` 与 `scope` 的语法和是否大小写敏感？
3. **登录与发现**：是否标准化一个公共登录/认证元数据资源？`login_location` 是
   必选提示还是客户端配置即可？认证成功后是否必须返回 `Set-Cookie`，还是允许应用在
   `Authorization`/body 里返回？
4. **多 token / 多 realm**：同 host/path 下多个 AuthToken 如何共存？采用
   realm 后缀 cookie key、不同 Path 分区、独立 jar，还是仅支持单一认证域？
   标准 `AuthToken` key 的规则需要与 challenge 的 realm 对齐。
5. **失败状态与错误码**：`InsufficientScope` 是否一定映射 403？是否有
   `WWW-Authenticate` 式的错误分类（missing/invalid/expired/revoked）需要标准化？
   401/403 是否必须带挑战，还是可以只带状态？
6. **重试策略**：客户端是否默认开启有限重试？重试哪些方法/请求形态？
   是否引入标准幂等键（类似 `Idempotency-Key`）来扩展可重试范围？
   重试与取消、超时、连接重建的关系？
7. **流式请求认证**：`Pull` / `Push` / 后缀流中途失败或 token 过期时如何通知客户端？
   是否定义错误结束 / 关闭语义，还是交给应用重新订阅？
8. **连接级认证 vs 每请求 token**：是否采用 session/keep-alive channel 把认证状态
   绑定到连接或会话（旧提案 Path B）？它如何和 cookie jar、token 过期、
   多连接部署共存？
9. **服务端响应头挂载与 401 短路**：现有 `ServingSession::response` / handler 路径
   如何保证认证中间件能在业务执行前写 401/403 挑战头？这需要服务端实现层补挂载点，
   但属于现有框架缺口，不是客户端协议问题。
10. **AuthToken 刷新凭据**：refresh token / 长期 key 的存储位置与刷新流程；
    是否完全排除在 Cookie 之外（推荐）？

---

## 8. 建议的下一步

1. 在 issue 中先拍板 §7 的 1–5（协议挑战/错误语义），再决定 §7 的 6–8
   （客户端重试策略、多 token、连接级认证）。
2. 如需最小可实施版本（v1）：
   - 服务端：401/403 + 结构化挑战 + 登录 `Set-Cookie`；
   - 客户端：cookie jar 自动携带 + AuthManager 仅对只读/可重放 unary 重试一次；
   - 明确「401 在 handler 前产生」和「流式/非幂等不自动重试」两条边界；
   - 多 token 和多 realm 暂不支持，文档写明单认证域前提。
3. 补齐服务端回复头挂载与 401 短路时的 `Set-Cookie` 能力（对应 cookies-jar 的
   `ServingSession` pending headers 缺口）；这部分要与客户端协议契约一起验收。
