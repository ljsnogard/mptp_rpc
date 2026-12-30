# mptp_cli

`mptp_cli` 是 MPTP 的 `curl` 风格命令行工具：把 `method + location + headers + body`
发到目标 MPTP 服务器，并把请求与回复按文本或 JSON 呈现。默认异步运行时是
**compio**，目标地址支持 TCP、UDS 与 SOCKS5。

当前是**雏形**：覆盖通用请求/回复、三种目标地址、JSON/文本/raw 输出、ratatui 交互
界面，以及 Cookie jar、AuthChallenge 自动登录重试、按 host/path 自动附加请求头与显式
3xx 跟随；尚未实现 MPTP suffix 流、失败重连、多请求并发与 TUI 自动化测试。

## 复用的已有实现

`mptp_cli` 不另写客户端或服务端：

- 客户端请求层复用 `mptp_client::PluggableMptpClient` 与 `TrMptpClientBumpExt`；
- 会话/连接驱动复用 `mptp_smux::client::MptpClient` 与 `smux_core` 的
  `MuxConnection`、握手及 `buffex_compio_adapt` 环适配；
- 客户端配置、共享连接分配策略、ring 准备工厂与缺省服务垛口直接复用
  `rpc_core_v1::{ClientConfig, ClientPrepFactory}`，CLI 只写连接装配与命令层；
- 头与前缀类型来自 `mptp_wire` / `mptp_smux`；
- 协议策略全部由 `mptp_client` 提供：Cookie 作用域/记录/行文本持久化核心
  （`mptp_client::cookies`）、`MptpCookiePlugin`/`MptpCookieRecordPlugin`、
  `MptpTokenCredentialsPlugin` + `MptpLoginRequestProvider` +
  `AuthChallengePolicy::retry_on_missing_or_invalid()`、`HeaderRule`/`HeaderRules` 请求
  初始化器与 `RedirectPolicy`；`mptp_cli` 只把参数映射成这些配置，并实现共享连接上的
  `TrMptpLoginExecutor`、标准库文件/锁/墙钟适配与输出/TUI；
- 示例服务器的路由与 handler 装配复用 `mptp_serving` 的
  `RadixRouter` / `Endpoint` / `MptpServlet` 与 `rpc_core_v1::ServingConfig`；
- JSON 输出序列化使用 denco 家族（`denco_derive` 派生 + `json_denco` 编码 +
  `abs_denco` 同步驱动），不引入 serde / serde_json。

## 构建

```bash
cargo build -p mptp_cli
cargo run -p mptp_cli -- --help
```

> **运行时**：workspace 的默认后端是 compio，`rpc_core_v1` 缺省也选中 `rt-compio`。
> 旧的 `rpc_core_v1` 真实连接测试 `policy_e2e` 使用 tokio 夹具，单独挂在
> `--features rt-tokio` 上（`just e2e` 会显式启用）。如果其他 workspace 成员显式启用
> `rt-tokio` / `rt-smol`，门面会覆盖默认后端，`mptp_cli` 启动时会报告运行时错误。

## 本地试跑

仓库附带一个最小 echo 服务器示例：

```bash
# 终端 A：启动示例服务器（缺省 127.0.0.1:9000）
cargo run -p mptp_cli --example echo_server -- 127.0.0.1:9000

# 终端 B：一次性请求
cargo run -p mptp_cli -- --target tcp://127.0.0.1:9000 call /echo -d hello

# 终端 B：交互界面
cargo run -p mptp_cli -- --target tcp://127.0.0.1:9000 --tui call /echo -d hello
```

示例服务器把 `Call /echo` 的请求体原始字节原样回写，其他路径返回 `404`。

## 帮助与 AI 说明

- `mptp_cli --help`（或 `-h`）：输出 curl 风格的面向人类的用法、选项列表、方法与示例；
- `mptp_cli --skill`：输出自包含的 Markdown 使用说明，供 AI 阅读并据此组织命令。

两个入口都不需要 `--target`，也不会建立连接。

## 一次性模式

```bash
mptp_cli --target tcp://127.0.0.1:9000 call /echo -d hello
mptp_cli --target tcp://127.0.0.1:9000 --format json call /echo -d hello
mptp_cli --target uds:///tmp/mptp.sock -H 'x-trace: 1' view /
mptp_cli --target tcp://127.0.0.1:9000 --data-file ./payload.bin post /upload
printf 'raw body' | mptp_cli --target tcp://127.0.0.1:9000 --data-file - post /upload
mptp_cli --target socks5://user:pass@127.0.0.1:1080/example.com:9000 call /echo -d hi
```

- `<METHOD>`：`head`、`view`、`post`、`drop`、`push`、`pull`、`call`。
- `<LOCATION>`：请求位置（例如 `/echo`）。
- `-d/--data <TEXT>`：UTF-8 文本请求体。
- `--data-file <PATH>`：原始字节请求体，`-` 表示标准输入。
- `--chunked`：以分块方式发送请求体（需要非空请求体）。
- `--format text|json|raw`：输出格式；`raw` 只把回复体原始字节写到 stdout。
- `--timeout-ms <MS>`：单次请求超时；未设置时一直等待。

回复状态码不是 2xx 时仍视为一次成功往返（退出码 0），与 `curl` 的默认行为一致。
连接、握手、请求/回复或超时失败时退出码非 0。

## 目标地址

| Scheme | 形式 | 说明 |
|---|---|---|
| `tcp` | `tcp://host:port` | 直连 MPTP 服务器 |
| `uds` / `unix` | `uds:///path/to.sock` | 通过 UNIX domain socket 连接 |
| `socks5` | `socks5://[user:pass@]proxy_host:port/target_host:target_port` | 经 SOCKS5 代理连接；支持无认证与用户名/密码认证，目标支持 IPv4/IPv6/域名 |

IPv6 字面量必须加方括号，例如 `tcp://[::1]:9000`。SOCKS5 用户名/密码中的特殊字符
可使用 `%XX` 百分号编码；展示文本会隐藏凭据。

## Cookie、AuthChallenge 与自动请求头

```bash
# 登录并把 cookie 保存到文件；后续调用按目标 host / 请求 path 自动附加 Cookie
mptp_cli --target tcp://127.0.0.1:9000 -c cookies.txt post /auth/login \
  --login-data '{"username":"alice","password":"alice123"}'

# 加载 cookie 文件；受保护资源的 Cookie 头自动附加
mptp_cli --target tcp://127.0.0.1:9000 -b cookies.txt view /protected

# 遇到 401 Auth_Challenge 时自动向 login_location 登录并重试可重放请求
mptp_cli --target tcp://127.0.0.1:9000 --login /auth/login \
  --login-data '{"username":"alice","password":"alice123"}' view /protected

# 按目标 host / 请求路径自动附加任意请求头
mptp_cli --target tcp://127.0.0.1:9000 \
  --header-when 'path:/admin' 'Authorization: admin-token' call /admin
mptp_cli --target tcp://127.0.0.1:9000 \
  --header-when 'host:example.com' 'x-tenant: acme' call /echo

# 显式跟随 301/302/303（最多 10 跳）；不传时 3xx 原样返回
mptp_cli --target tcp://127.0.0.1:9000 --follow-redirects view /rooms/old
```

- `-b, --cookie <PATH>`：启动时加载 cookie 文件（由 `--cookie-jar` 写出）。
- `-c, --cookie-jar <PATH>`：每次请求结束后保存存活 cookie。
- Cookie 按目标 host、host-only / Domain、请求 path、Secure 与过期时间匹配；响应
  （包括登录、401/403 与成功响应）里的 `Set-Cookie` 自动写回 jar。作用域、记录与文件行
  文本格式均由 `mptp_client::cookies` 核心实现；CLI 只负责文件读写、墙钟与标准库锁适配。
- 缺省把连接视作 Secure（`--insecure-cookies` 设为非 Secure）：MPTP 当前没有 TLS，
  这是为了让 `AuthToken` 等 Secure cookie 能在受信任测试环境工作；设为非 Secure 时
  Secure cookie 不会被存储或发送。
- `--login <LOCATION>`：自动登录资源位置；省略时使用 `Auth_Challenge` 里的
  `login_location`。`--login-method` 缺省 `post`，`--login-data` /
  `--login-data-file` 提供登录请求体。
- 自动登录与重试遵循 `mptp_client` 的认证挑战策略：仅对可重放且非流式的 `head` / `view`
  请求在 401 `MissingToken` / `InvalidToken` 挑战后自动登录并重试一次；`403` 或
  `Call` / `Post` 等非重放请求只返回当前回复。
- `--follow-redirects`：显式启用重定向策略（`RedirectPolicy::limited(10)`）；301/302
  保持原方法并在可重放门控下重放请求体，303 改为无体 `View`；`Location` 非法/缺失、
  循环或超过上限时不自动跟随，超过 `limited` 上限返回策略错误。
- `--auth-token <TOKEN>`：自动附带 `Authorization: <TOKEN>` 头。
- `--header-when <CONDITION> <KEY: VALUE>`：可重复的自动请求头规则；`CONDITION` 可为
  `*`、`host:<host>`、`path:<prefix>` 或直接 `/prefix`。匹配到的头排在用户显式 `-H`
  头之前，同名时显式头优先。
- 文本输出会把 `Auth_Challenge` 解码成 error/realm/scopes/scheme/login_location，
  并把 `Set_Cookie` 解码成键、值、path、寿命与 Secure 属性；JSON 仍保留原始头报告。

## 请求头语法

`-H 'KEY: VALUE'` 可以重复：

- `KEY` 可以是标准头名（`Body_Size`、`Accept`、`User_Agent` 等；大小写与 `-`/`_`
  不敏感）、`0x` 十六进制数值、`#` 十进制数值，或任意文本；
- `VALUE` 普通文本按文本对象发送（MessagePack string + `str` 类型指纹），
  `num:12` / `num:0x20` 按 u16 数值发送。

示例：

```bash
mptp_cli --target tcp://127.0.0.1:9000 \
  -H 'x-trace: 1' \
  -H 'Body_Size: num:5' \
  call /echo -d hello
```

带请求体时 `Body_Size` / `Body_Transfer` 会由请求层自动写入；用户手写的同名头会被覆盖。

## 输出格式

- `text`（默认）：目标、耗时、请求头/体与回复状态/头/体的可读摘要；
- `json`：由 denco 的 `json_denco` 编码器输出的**紧凑 JSON**，包含 `target`、
  `elapsed_ms`、`request`、`response`、`error`；体按 `utf8` 或 `hex` 编码；
- `raw`：只写回复体原始字节，适合管道。

JSON 的关键字段（下例为便于阅读做了人工换行，实际输出为紧凑单行）：

```json
{
  "target": "tcp://127.0.0.1:9000",
  "elapsed_ms": 3,
  "request": {
    "method": "call",
    "location": "/echo",
    "headers": [{ "key": "x-trace", "value": "1", "key_kind": "text", "value_kind": "text" }],
    "body": { "len": 5, "encoding": "utf8", "data": "hello" },
    "chunked": false
  },
  "response": {
    "status": 200,
    "status_text": "OK",
    "headers": [{ "key": "Body_Size", "value": "10", "key_kind": "num", "value_kind": "num" }],
    "body": { "len": 10, "encoding": "utf8", "data": "echo:hello" }
  },
  "error": null
}
```

## 交互模式（TUI）

```bash
# 不带目标进入，进入后在界面内填写连接目标
mptp_cli --tui

# 也可以带目标与表单初值：
mptp_cli --target tcp://127.0.0.1:9000 --tui
mptp_cli --target tcp://127.0.0.1:9000 --tui call /echo -d hello
```

界面顶部的“连接目标”是可直接编辑的输入框：目标文本改动会立即断开当前连接，停止输入
约 500ms 后自动重连；在目标框内按 `Enter` 可以立即连接或重试。连接建立后，后续每次
发送都复用同一条连接；再次修改目标会断开旧连接并重新连接。

| 按键 | 作用 |
|---|---|
| `Tab` / `Shift+Tab` | 在连接目标、方法、位置、请求头、请求体、分块开关之间切换 |
| 目标框文本输入 | 编辑连接目标；改动后自动断开旧连接并防抖重连 |
| 目标框内 `Enter` | 立即发起连接或重试 |
| `←` / `→` | 在方法字段上切换方法 |
| 文本输入 / `Enter` / `Backspace` / `Delete` | 编辑位置（单行）或请求头/请求体（多行） |
| `Ctrl+S` | 发送当前表单（后台任务，不阻塞界面） |
| `Ctrl+T` | 切换分块发送 |
| `PgUp` / `PgDn` | 滚动回复面板 |
| `Ctrl+Q` / `Ctrl+C` / `Esc` | 退出并恢复终端 |

TUI 请求体只支持 UTF-8 文本；二进制体请使用一次性模式的 `--data-file`。TUI 中将
`--format` 设为 `raw` 时回复面板按 `text` 展示（raw 只对一次性模式的标准输出有意义）。

## 测试

```bash
# 纯单元测试（目标解析、头解析、输出格式、SOCKS5 握手等）
cargo test -p mptp_cli

# 真实 compio 连接 e2e（TCP 请求/回复、连接复用、分块、UDS 握手）
cargo test -p mptp_cli --features e2e
```

`e2e` 测试目标在缺省 feature 下不编译，需要显式 `--features e2e` 运行；`just cli`
已经带上该 feature。`tests/serving_cross_cutting.rs` 用真实 compio TCP 服务器
（`mptp_serving`）验证横切能力：认证挑战 / Scope / 身份提取、Cookie 自动附加与文件作用域、
401 自动登录与重试预算、Cookie 文件持久化、自动请求头规则、组/端点元数据、错误边界、
请求日志 / 请求 ID / 动作追踪、405 与根兜底经管线、Head 自省，以及 3xx / `RedirectPolicy`
（默认不跟随、301/302 保持方法与体、303 改无体 View、循环 / 跳数 / `Location` 校验与
Set-Cookie 重匹配）。
