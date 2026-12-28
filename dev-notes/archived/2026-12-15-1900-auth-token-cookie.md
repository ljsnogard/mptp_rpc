# MPTP AuthToken Cookie 表示规范（草案）

- 日期：2026-12-15
- 状态：**草案（未定稿）**。按 `dev-notes/README.md` 约定，正式结论需先开 GitHub issue
  讨论定稿；本文只做 HTTP 调研与 MPTP 规范草案。
- 触发：Cookie 很大程度是为 AuthToken 服务的；需要先弄清 HTTP 是否存在可直接照搬的
  AuthToken cookie 规范，再决定 MPTP 的 AuthToken cookie 形状。
- 相关文档：
  [`2026-12-15-1225-cookies-jar.md`](2026-12-15-1225-cookies-jar.md)（MPTP 结构化 Cookie 与
  InMemCookiesJar 设计）、[`2026-12-15-1935-auth-challenge-flow.md`](2026-12-15-1935-auth-challenge-flow.md)
  （认证挑战与无感验证流程）、
  [`2026-10-20-0200-mptp-protocol.md`](2026-10-20-0200-mptp-protocol.md)。
- 说明：本文的「标准」是 MPTP 自己的协议约定，不是 HTTP 的复刻；HTTP 相关标准只作为语义、
  安全要求和可互操作表示法的依据。

---

## 0. 结论摘要

1. **HTTP 没有一个定义「AuthToken 如何放进 Cookie」的统一 RFC**。HTTP 的认证框架是
   `Authorization` / `WWW-Authenticate` + 可扩展的 auth-scheme；Cookie 是独立的
   `Cookie` / `Set-Cookie` 状态管理机制。RFC 9110 明确承认「各种自定义机制用
   `Set-Cookie` / `Cookie` 传递认证相关 token」，但没有规定 cookie 内的 token 格式。
2. 可借鉴的相邻规范：
   - **RFC 6750 Bearer Token Usage**：定义 `Authorization: Bearer <b64token>` 与
     `WWW-Authenticate: Bearer ...`，**明确要求不得把 Bearer token 存放在可明文发送的
     cookie 中**；若存 cookie，必须防范 CSRF；并要求 TLS、短寿命、audience 限制。
   - **RFC 8959 `secret-token` URI Scheme**：信息类 RFC，用 `secret-token:` URI 包装
     认证 token，帮助日志/代码泄露扫描识别秘密；它规定整个 URI 必须原样使用，尤其适合
     把 token 放进文本位置，但不是 cookie 专用格式。
   - **RFC 6265 / 正在修订的 RFC 6265bis**：cookie 语法、作用域、session id 安全注意
     事项；6265bis 草案中的 `__Host-` / `__Secure-` 前缀是浏览器对 cookie 名称的额外
     约束，不是「AuthToken cookie 格式」。
   - **RFC 10017（Browser-Based OAuth 2.0 BCP）**：指出 cookie 同时是存储和传输机制，
     在浏览器中直接把 OAuth token 存进 JS 可读 cookie 不推荐；BFF/后端持有 token、
     浏览器只持会话 cookie 是更安全的模式。MPTP 没有 JS/DOM，但「优先用服务端会话引用、
     而不是长寿命 bearer token 直接放进 cookie」的原则仍适用。
   - **draft-broyer-http-cookie-auth-00**（2009）曾提出 `Cookie` HTTP 认证 scheme，
     但它已过期、使用的是被废弃的 `Set-Cookie2`，**不是 RFC，不应作为规范照搬**。
3. 因此 MPTP 需要自己定义 AuthToken cookie 标准。建议：
   - 使用标准 **cookie key**（候选文本键 `"mptp.auth_token"`，见 §3.2），不新增
     `Cookie` / `Set_Cookie` 标准头键；仍然复用已有的 `Cookie`（0xB3）/
     `Set_Cookie`（0xD3）。
   - Cookie value 是结构化 MessagePack 对象 **`AuthToken`**（`HeaderVal::Obj`），
     载荷含不透明 token 字节；不让 cookie 层解释 token 内容。
   - **MUST 只在安全传输上存储/发送**（`secure = true`），默认 host-only，Path 尽量窄，
     短 TTL / 轮换，不把用户密码直接放进 token；优先使用服务端可撤销的随机会话引用。
   - 同一请求不要同时用 `Authorization` 和 AuthToken cookie 发送同一凭据；显式
     `Authorization` 优先，冲突时服务端应拒绝或至少不使用 cookie（见 §3.6）。
4. **MPTP 传输层目前是否提供 TLS/安全传输尚未确定**；在没有 `secure` 传输前，本标准
   的 AuthToken cookie 不应被用于真实环境（与 RFC 6750 对明文 cookie 的禁令一致）。

---

## 1. HTTP 侧调研

### 1.1 没有统一的「AuthToken Cookie」RFC

按可查的 RFC / 草案：

- [RFC 9110 HTTP Semantics](https://www.rfc-editor.org/rfc/rfc9110) §11.1 说 HTTP 认证由
  可扩展的 auth-scheme 组成，具体 scheme 各自注册；§11.6.2 定义 `Authorization =
  credentials`，`credentials` 的语法由 auth-scheme 定义。
- RFC 9110 同时指出：各种自定义的用户认证机制会使用 `Set-Cookie` / `Cookie` 传递
  认证 token。这句话只**承认 cookie 认证机制的存在**，没有给 cookie 内的 token 语法、
  cookie 名或属性定义规范。
- `Authentication-Info`（历史上 RFC 7615，现被 RFC 9110 取代相关部分）也没有注册一个
  通用的 `authToken` cookie 格式；个别应用把 `authToken` 作为私有参数是应用约定，不是
  协议标准。
- 唯一专门提出「Cookie 作为 HTTP 认证 scheme」的
  [draft-broyer-http-cookie-auth-00](https://datatracker.ietf.org/doc/html/draft-broyer-http-cookie-auth-00)
  是 2009 年的过期个人草案，依赖已废弃的 Set-Cookie2，不能照搬。

因此：**不能从 HTTP 找到一个 AuthToken cookie 的标准线格式；只能吸收其认证语义与安全
约束，MPTP 自己定义结构化表示。**

### 1.2 RFC 6750：Bearer token 的语义与限制

[RFC 6750 The OAuth 2.0 Authorization Framework: Bearer Token Usage](https://www.rfc-editor.org/rfc/rfc6750)
的关键点：

- Bearer token 的定义：任一方持有 token 即可使用，不要求持有者证明拥有密钥
  （no proof-of-possession）。
- §2.1 定义 Bearer 凭证语法：

  ```text
  b64token   = 1*( ALPHA / DIGIT / "-" / "." / "_" / "~" / "+" / "/" ) *"="
  credentials = "Bearer" 1*SP b64token
  ```

- §2.1 推荐通过 `Authorization` 请求头发送，资源服务器必须支持该方法；§2.2/§2.3 还
  定义了 form body 与 URI query 的低优先级方法（后者不推荐，因为容易进日志）。
- §5.2 / §5.3 明确：
  - **不得把 bearer token 存放在可以明文发送的 cookie 中**；若确实存 cookie，必须采取
    防 CSRF 的措施；
  - 使用 TLS / 等效安全传输，保护 token 机密性；
  - token 应短寿命（建议一小时或更短）；限制 audience / scope；
  - 不要把 bearer token 放进 URL。
- RFC 6750 **没有定义 token 的编码/内部结构**：token 对资源服务器是不透明字符串，
  如何生成、签名/加密是发行方的事。

### 1.3 RFC 8959：`secret-token` URI Scheme

[RFC 8959 The "secret-token" URI Scheme](https://www.rfc-editor.org/rfc/rfc8959)
（Informational）：

```text
secret-token-URI    = secret-token-scheme ":" token
secret-token-scheme = "secret-token"
token               = 1*pchar
```

- 它给认证 token 一个可识别的 URI 前缀，便于 CI/代码仓库/日志扫描发现意外泄露的秘密；
- 生成与出示时必须使用**整个 URI、逐字符不变**（包括 percent-encoding 与大小写）；
- 它不定义 token 的发放、校验或存储，也不是 cookie 格式；
- RFC 8959 的 §4 提醒 token 至少一个字符的 ABNF 不推荐作为熵要求，发行方仍需按
  RFC 4086 自行保证足够熵。

对本设计的意义：如果应用希望和 HTTP/日志扫描生态保持某些识别性，**可以把 token 的
文本形式写成 `secret-token:...` 并原样放进 AuthToken 的字节字段**；但 MPTP 的
结构化 MessagePack 层不要求 token 一定是该 URI 语法，也不应解析/改写它。

### 1.4 Cookie 规范与浏览器现行建议

- [RFC 6265](https://www.rfc-editor.org/rfc/rfc6265) §8.2 讨论「ambient authority」：
  cookie 会自动附到匹配请求上，服务端不能仅因为 cookie 存在就信任它，仍需授权检查；
  §8.4 建议服务端用**不可猜的 session identifier（nonce）**而不是直接存用户凭据，
  并防范会话固定（session fixation）。
- [draft-ietf-httpbis-rfc6265bis](https://datatracker.ietf.org/doc/draft-ietf-httpbis-rfc6265bis/)
  正在修订 RFC 6265；其中 `__Host-` / `__Secure-` cookie 名称前缀是浏览器执行的额外
  约束（Secure、Path=/、无 Domain 等）。这些名称前缀不是 AuthToken cookie 的格式标准，
  而且 `__Host-` 要求 `Path=/`，未必适合限域 API token。
- [RFC 10017 OAuth 2.0 for Browser-Based Applications](https://www.rfc-editor.org/rfc/rfc10017)
  BCP 212 §8.1 指出 cookie 同时承担存储和传输，浏览器中直接把 token 放进 JS 可读
  cookie 不推荐；§6.1 的 BFF 模式由后端持有 token、浏览器只持有发给后端的 session
  cookie。MPTP 没有浏览器 JS，但可借鉴「cookie 里优先放可撤销的会话引用，而不是
  长寿命 bearer token」。

### 1.5 对照表

| 来源 | 对 AuthToken 的规定 | 能否照搬 |
| --- | --- | --- |
| RFC 9110 §11 | auth-scheme 可扩展；承认 cookie 可传认证 token | 仅作为「存在 cookie 认证」的依据；无格式 |
| RFC 6750 | Bearer token 认证语义、b64token、安全约束 | 采用语义/安全约束；无 cookie 线格式 |
| RFC 8959 | `secret-token` URI 包装与识别 | 可选地用于 token 文本形式；无 cookie 语义 |
| RFC 6265 / 6265bis | cookie 作用域、会话标识符安全、cookie 前缀 | 采用 cookie 属性/会话安全原则 |
| RFC 10017 (BCP) | 浏览器 token 存储建议、BFF | 借鉴「会话引用优先」；非 MPTP 协议规范 |
| draft-broyer-http-cookie-auth-00 | 自定义 Cookie HTTP 认证 scheme | 不能作为 RFC；仅了解历史 |

---

## 2. MPTP 需要自己定的部分

在吸收上述语义后，MPTP 必须定义：

1. **标准 cookie key**：客户端和服务端如何识别「这是 AuthToken」；
2. **AuthToken value 的数据形状**：token 字节与任何可选元数据；
3. **cookie 属性要求**：host-only、Path、Secure、过期时间、是否允许 Domain；
4. **与 `Authorization` 标准头的关系**：两者同时出现如何取舍；
5. **签发/轮换/注销的语义**：登录设置、过期删除、登出清理；
6. **标准放在哪个 crate/trait**：协议词汇在 `abs_mptp`，具体 MessagePack 类型在
   `mptp_wire`，jar 行为在 `mptp_smux`/`mptp_wire` 接入层；
7. **安全与传输前提**：MPTP 目前没有 TLS 集成，AuthToken cookie 的安全前提必须明确。

---

## 3. MPTP AuthToken Cookie 标准草案

### 3.1 定位与不变量

`AuthToken` 是**一个 cookie 的语义角色**，不是新的头键，也不是 HTTP `Authorization`
的替代品：

- 仍然通过 `Set_Cookie`（0xD3）下发、通过 `Cookie`（0xB3）携带；
- cookie key/value 遵循 MPTP 结构化 Cookie 设计（key 为数字或字符串；value 为
  `HeaderVal::Obj` 时承载带 `type_id` 的 MessagePack 对象）；
- AuthToken 只负责「凭据放在哪里、如何安全地传输」；认证算法、token 生成、签名/加密、
  会话存储和授权策略由应用定义；
- 客户端 jar 可以把它当普通 cookie 存储/匹配，但必须遵守本标准的安全属性要求；
  服务端必须把 token 当作不可信输入校验。

### 3.2 标准 cookie key

候选标准 cookie key 为文本键：

```text
"mptp.auth_token"
```

理由：

- cookie key 支持数字或字符串；当前还没有为 cookie key 定义标准数值区段；
  使用带命名空间的文本键可以避免私自占用 `u16` 用户空间；
- 文本键在调试/抓包中可读，也符合 HTTP cookie 常见以名称标识会话/令牌的习惯；
- 若将来协议为 cookie key 定义数值标准区段（类似 `StdHeaderKey`），可为 AuthToken
  分配数值别名；在此之前 **不得**把某个任意 `u16` 当作 AuthToken 标准 key。

语义：

- 该 cookie key 是「AuthToken」角色；同名的用户自定义 cookie 不应被误用；
  服务端/客户端应以本标准为准。
- cookie key 的命名空间独立于 `StdHeaderKey`；不要把 `StdHeaderKey::Authorization`
  （0xB2）直接当作 AuthToken 的 cookie key，避免把「头发送机制」和「cookie 角色」混为一谈。
- 标准 key 是否最终采用字符串、是否需要数值别名，列入 §7 待定项。

### 3.3 AuthToken value

AuthToken cookie 的 value 必须是 `HeaderVal::Obj`，其逻辑类型为 `AuthToken`，
载荷是 MessagePack 编码的：

```text
AuthToken {
    token: Bin,   // 必选；非空字节串；不透明
}
```

规范草案：

- `token` 是**不透明字节串**。cookie 层/服务端认证中间件可以读取它来验证/查表，
  但不能假定它是 UTF-8、不能解析成 JWT/自定义结构后再改写；除非应用明确知道 token
  格式。
- token 非空；长度上限受通用 cookie 的容量/大小限制约束（见 cookies-jar 设计）。
  建议发行方保证足够熵（例如至少 128 位随机数；RFC 6750 / RFC 8959 都要求发行方
  自行保证熵和短寿命）。
- **不使用 `HeaderVal::Num` 形式**：数字 token 没有认证强度，标准只接受 `Obj` +
  `AuthToken` 类型。未知 `type_id` 不能当作 AuthToken 使用。
- 如果 token 来自 HTTP 生态：
  - RFC 6750 的 Bearer token 文本可原样放入 `token`（ASCII 字节，满足 `b64token`
    时可以直接对应 `Authorization: Bearer ...`）；
  - RFC 8959 的 `secret-token:` URI 可以原样放入 `token`（必须保留整个 URI；
    cookie 层不得规范化/大小写变换）；
  - 两种形式都由应用选择；协议层不认识 token 内部格式。
- 本草案的阶段一先只定义一个 `token` 字段。是否需要 `kind`/`token_type`（如
  session-reference / bearer / secret-token）、`issuer`、`audience`、`scope` 等元数据
  列入待定问题；在未定前不要把这些字段塞进 AuthToken，避免每个应用自行扩展导致互不
  兼容。
- `AuthToken` 类型的具体 Rust 定义、MessagePack derive、`type_id` 生成放在
  `mptp_wire`（与具体 allocator/编解码一致）；`abs_mptp::cookies` 提供标准 key、
  视图 trait/常量与语义文档。目标类型名和 type_id 需在实施 issue 中确认。

### 3.4 Set-Cookie 属性要求

标准的 AuthToken cookie 必须按以下约束下发（服务端应与客户端共同遵守）：

| 属性 | 要求 |
| --- | --- |
| `secure` | **MUST 为 true**。客户端 jar 不得在 `secure == false` 的连接上存储或发送 AuthToken；服务端不得在非安全连接上签发/接受它。安全传输由连接/传输层提供；当前 MPTP 若没有 TLS，AuthToken cookie 仅能用于明确受信任的测试环境，不能用于生产。 |
| `domain` | 标准默认应为 **host-only（不带 Domain）**；避免跨 host/子域泄露。若部署确需跨子域，应由应用显式做出安全决策并记录，不应由 jar 或服务端默认放宽。 |
| `path` | 服务端应给出**尽量窄**的 Path 前缀（例如 API 所需前缀），不要依赖缺省默认路径；客户端按 RFC 6265 path-match 发送。 |
| `expiration` | 建议 session cookie 或很短的 `MaxAge`；持久化登录应使用独立的刷新/轮换策略。不要在协议标准中引入绝对时间点（沿用 cookies-jar 设计的相对寿命 + elapsed）。 |
| 其他 HTTP 属性 | `HttpOnly` / `SameSite` 在 MPTP 中没有浏览器语义，不作为标准属性；`__Host-` / `__Secure-` 前缀是浏览器 RFC 6265bis 草案约定，不原样移植。MPTP 用上表属性直接约束。 |

补充：

- 一个 host/path 范围内标准只应存在一个 AuthToken cookie（同一 key + scope 由通用覆盖
  规则替换）。多个不同 path/host 的 AuthToken 可能同时匹配一个请求，服务端应先明确
  使用哪一个/是否冲突，不能静默拼接或挑选任意一个。
- `SameSite` 的 CSRF 防护在 MPTP 中不能依赖浏览器；MPTP 没有跨站导航语境，但自动 cookie
  仍是 ambient authority，服务端必须对每个请求做授权检查（见 RFC 6265 §8.2）。
- 登录成功后设置；普通请求不需要重复发送 Set-Cookie；每次请求都下发会扩大暴露面。

### 3.5 签发、携带、校验、注销与轮换

建议流程：

1. **签发**：登录/授权成功后，服务端通过 `Set_Cookie` 下发标准 key + AuthToken 值，
   带 §3.4 属性；客户端校验传输安全与 cookie 类型后存入 jar。
2. **携带**：后续匹配 host/path 且 secure 的请求，由 cookie jar 自动附加到 `Cookie`
   请求头（按 cookies-jar 设计的聚合 Cookie 头）；业务代码不手动拼接。
3. **校验**：
   - 服务端把 token 当作不透明凭据，查会话存储或验证自包含 token 的签名/受众/过期；
   - 无效/缺失返回 401；有效但权限不足返回 403（沿用 MPTP 框架既有 401/403 约定）；
   - 不记录 token 内容，不将 token 放入 URL/错误文案。
4. **注销**：服务端撤销会话记录；下发同一 key/scope 的过期 Set-Cookie（MaxAge=0）
   让客户端删除；客户端 jar 也可显式 `remove`/`clear`。
5. **轮换**：登录成功、权限变化、疑似泄露时轮换 token；旧 token 服务端失效；
   刷新/续期时更新 cookie，不延长原 token 的无限寿命。
6. **重连/多连接**：AuthToken cookie 属于哪个 host/连接由作用域决定；跨重连是否复用
   jar 由应用策略决定（与 cookies-jar 设计一致）。

### 3.6 与 `Authorization` 头的关系

MPTP 已有 `StdHeaderKey::Authorization`（0xB2）。HTTP 的 `Authorization` 是请求头，
`Cookie` 是状态管理机制；两者可以表达同一凭据，但不应在同一请求里重复使用：

- 客户端 **SHOULD NOT** 在同一请求中同时通过 `Authorization` 和 AuthToken cookie
  发送同一 token（借 RFC 6750 §2「不得使用多个方法」的精神）；
- 若应用显式设置了 `Authorization`，cookie 集成层 SHOULD 不再自动附加 AuthToken
  cookie（避免两个凭据来源）；或者至少服务端必须明确优先级；
- 服务端建议约定：**`Authorization` 优先**；同时出现且凭据不一致时视为歧义请求
  （可返回 400/401，或至少忽略 cookie；具体决定待定）；
- 若需要与 HTTP 工具互通，一个 AuthToken 的 `token` 字节在满足 RFC 6750 `b64token`
  时可以映射为 `Authorization: Bearer <token>`；若使用 RFC 8959 `secret-token:` URI，
  可把整个 URI 放在 Bearer 凭证位置（RFC 8959 §2 的示例）。MPTP 不强制这种映射。

### 3.7 与 Cookie Jar / InMemCookiesJar 的集成

- `InMemCookiesJar` 的通用逻辑不应内嵌认证策略；它只负责按 key/value/属性保存、
  匹配、过期与发送。AuthToken 的语义由标准 key、属性约束和应用认证中间件实现。
- 客户端接入层可以增加两个安全钩子：
  1. 对标准 AuthToken cookie 强制执行 `secure` / host-only / Path 建议（至少不得
     在非安全连接上发送）；
  2. 请求已有 `Authorization` 时跳过自动附加 AuthToken cookie（若采用 §3.6 建议）。
- AuthToken 值不参与 jar 的 identity 计算：cookie 身份仍是 `(key, host scope, path)`
  加上 host-only 标志；同一身份的新 Set-Cookie 替换旧值（通用覆盖规则）。
- token 删除/覆盖和普通 cookie 相同；服务端通过过期指令或注销流程清理。

### 3.8 标准放置位置（草案）

- `abs_mptp::cookies`：
  - 标准 cookie key 常量（候选 `K_AUTH_TOKEN_COOKIE_KEY = "mptp.auth_token"`）；
  - AuthToken 的语义文档与视图 trait（例如 `TrAuthToken` / `TrAuthTokenView`，暴露
    `token(&self) -> &[u8]` 或按具体 `TrCookieView` 的价值视图读取）；
  - 与 `TrCookieView`/`TrSetCookie` 的组合关系（AuthToken 是普通 cookie 值的一个标准
    类型，不需要新的头键）。
- `mptp_wire`：
  - 具体 `AuthToken` 结构体 + MessagePack `Encode`/`Decode` + type_id；
  - `HeaderVal::Obj` 与 AuthToken 的构造/解析辅助；
  - 仍使用既有 `Cookie` / `Set_Cookie` 头。
- `mptp_serving` / `rpc_core_v1`：
  - 登录端点写 Set-Cookie、认证中间件读 Cookie、401/403 处理、注销删除；
  - 这些属于服务端策略与接入，不进入 `#[rpc]` 宏。

示例（结构示意，不是最终 wire 字节）：

```text
Set-Cookie header (one directive):
  key        = "mptp.auth_token"
  value      = Obj {
      type_id = AuthToken,
      data    = MessagePack({ token: <bin> })
  }
  domain     = None             // host-only
  path       = "/api"           // 尽量窄
  expiration = MaxAge(3600s)    // 或 Session
  secure     = true
```

```text
Cookie request header (aggregate):
  [( "mptp.auth_token", AuthToken{...} )]
```

---

## 4. 安全要求（对照 HTTP）

1. **传输安全**：AuthToken 必须只通过 `secure` 连接；MPTP 当前没有 TLS 实现，因此
   生产环境使用 AuthToken cookie 前必须引入/确认安全传输。这是 RFC 6750「不得存于
   明文 cookie」的直接移植。
2. **凭据形态**：优先使用**可撤销的随机引用 token**（服务端存会话）而不是把长期
   bearer token 直接放进 cookie；如果使用自包含/签名 token，限制短寿命、audience、
   scope，并验证签名与过期。token 不包含用户密码。
3. **熵与不可猜**：至少 128 位随机熵（应用可根据威胁模型提高）；不得用递增计数器、
   可预测时间戳或被截断的随机数。RFC 8959 也提醒 ABNF 的 1 字符最小长度不是安全熵。
4. **作用域最小化**：host-only、窄 Path、短 TTL；不要用 Domain 扩大作用域；
   不要在多个无关服务之间共享同一 cookie。
5. **会话固定/轮换**：登录成功后轮换 token；提权/降权/可疑活动时轮换；旧 token
   立即失效；登出撤销并删除 cookie。
6. **ambient authority**：自动附 cookie 意味着任何能向匹配 host/path 发请求的代码
   都会带上 token；服务端必须逐请求授权，不能只靠「请求带了 cookie」判断身份。
   MPTP 没有浏览器 DOM/跨站，但服务端/客户端的其他代码仍可能滥用该能力。
7. **日志与展示**：严禁在日志、错误、metrics、trace、`Debug` 中输出 token；
   若必须记录，记录 key/type/长度，不记录值。RFC 8959 的 `secret-token:` 前缀可用于
   泄露扫描，但不替代不记录原则。
8. **多处发送**：不在同一请求里同时用 Authorization 与 cookie 发送同一凭据；
   不放在 URL/query/body；不因为 cookie 存在就跳过 CSRF/授权类检查（MPTP 无浏览器，
   但协议服务端仍需授权策略）。
9. **容量**：token 也受通用 cookie 容量与 jar 上限约束；超大 token 应拒绝，避免
   被对端灌入内存。

---

## 5. 测试建议（实现阶段）

1. AuthToken cookie 的 MessagePack 编解码：`token` 字节非空、任意二进制可往返；
   空 token/错误类型被拒绝。
2. 标准 key 与 `Cookie` / `Set_Cookie` 标准头的组合：Set-Cookie 下发能被 jar 识别；
   普通 Cookie 不会被误认为 AuthToken；未知 type_id 不会当 AuthToken 使用。
3. 安全属性：
   - `secure=false` 的连接：客户端不存储/不发送 AuthToken；服务端拒绝签发/接受；
   - host-only/Path 作用域：其他 host、更宽/更窄 path 的匹配符合 RFC 6265；
   - Domain 的显式放宽行为按最终决策测试；
   - 过期、轮换、登出删除与 session cookie 生命周期。
4. 与 `Authorization`：
   - 已有显式 Authorization 时自动附加策略符合约定；
   - 服务器面对只 cookie、只 Authorization、两者冲突的响应状态符合约定。
5. 与 RFC 6750 / 8959 互操作（可选）：
   - `b64token` 原样保留；
   - `secret-token:` URI 原样保留（包括大小写与 percent-encoding），不被 cookie 层改写；
   - token 不进入日志/Debug 输出。
6. 多运行时/并发：AuthToken cookie 与其他 cookie 并发读写、异步锁取消不丢状态
   （与 cookies-jar 的测试矩阵相同）。

---

## 6. 与现有 `cookies-jar` 草案的关系

- `cookies-jar` 定义通用 cookie 模型：key/value 同构 header、host/path 作用域、
  相对过期、异步 jar、`TrCookie*` 标准。
- 本文在该模型之上增加一个**标准 cookie 角色**：`"mptp.auth_token"` key +
  `AuthToken` 类型值 + §3.4 安全属性 + §3.6 Authorization 关系。
- 本文不新增 `Cookie` / `Set_Cookie` 头键，也不改变 jar 的通用存储/匹配算法；
  如果未来需要 jar 对 AuthToken 做额外强制（例如跳过不安全连接/Authorization 共存），
  以通用 hook 或接入层实现，避免把认证策略硬编码进 `InMemCookiesJar`。
- 本文取代早期 [`rpc-session-cookie-proposal`](rpc-session-cookie-proposal-20261116-0843.md)
  中把 token 作为 HTTP 文本 cookie、只处理 2xx、使用 URL 参数等做法；会话存储与
  中间件的讨论仍可参考该提案，但 cookie 值模型以 `cookies-jar` 和本文为准。

---

## 7. 待定问题（建议在 issue 中拍板）

1. **标准 cookie key**：采用文本 `"mptp.auth_token"`，还是为 cookie 建立数值标准
   区段并分配 `StdCookieKey::AuthToken`？是否需要文本/数值双形式？
2. **AuthToken 字段**：是否只保留 `token: Bin`？是否需要 `kind`/`token_type`、
   版本号、可选 `issuer`/`audience`/`scope`？类型/结构变化如何做 type_id 版本兼容？
3. **RFC 8959 的采用程度**：`secret-token:` URI 是可选文本形式、必须形式，还是仅供
   日志扫描使用？文本 token 与二进制 token 是否都要支持？
4. **Authorization 优先级**：`Authorization` 优先、cookie 优先还是冲突拒绝？
   客户端 jar 是否在已有 Authorization 时自动跳过 AuthToken？
5. **传输安全标志**：MPTP 如何提供 `secure`（TLS 后端/连接配置/协议 scheme）？
   在安全传输落地前 AuthToken cookie 是否允许用于测试/受限环境？
6. **session vs bearer**：是否在标准中区分服务端会话引用与自包含 bearer token？
   如果区分，是否需要在 AuthToken 中增加类型字段？
7. **cookie 作用域默认值**：是否强制 host-only、禁止 Domain？Path 是否必须显式给出
   （不使用默认路径）？多个 AuthToken cookie 同时匹配时的仲裁规则？
8. **轮换/过期默认值**：默认 Max-Age、会话 cookie 策略、刷新时是否换 token？
   这些是否进入协议标准还是应用/中间件策略？
9. **与 HTTP 桥接**：AuthToken cookie 与 `Authorization: Bearer` 的转换是否由框架
   提供 helper，还是留给应用/网关？仅支持 `b64token` 还是也支持 `secret-token` URI？
10. **标准放置与名称**：`AuthToken` 具体结构体、trait 名称、常量名称、type_id 的
    归属；是否需要在 `abs_mptp::cookies` 定义 `TrAuthToken` 视图 trait？

---

## 8. 参考

- [RFC 9110: HTTP Semantics](https://www.rfc-editor.org/rfc/rfc9110)（§11 认证，
  §11.6.2 Authorization）
- [RFC 6750: The OAuth 2.0 Authorization Framework: Bearer Token Usage](https://www.rfc-editor.org/rfc/rfc6750)
  （§2.1、§5、§5.3）
- [RFC 8959: The "secret-token" URI Scheme](https://www.rfc-editor.org/rfc/rfc8959)
- [RFC 6265: HTTP State Management Mechanism](https://www.rfc-editor.org/rfc/rfc6265)
  （§8 安全考虑、§8.4 Session Identifiers）
- [draft-ietf-httpbis-rfc6265bis](https://datatracker.ietf.org/doc/draft-ietf-httpbis-rfc6265bis/)
- [RFC 10017: OAuth 2.0 for Browser-Based Applications](https://www.rfc-editor.org/rfc/rfc10017)
  （§8.1 Cookies、§6.1 BFF）
- [draft-broyer-http-cookie-auth-00: Cookie-based HTTP Authentication](https://datatracker.ietf.org/doc/html/draft-broyer-http-cookie-auth-00)
  （已过期草案，非 RFC）
