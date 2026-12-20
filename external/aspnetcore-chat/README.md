# AspNetCoreChat：ASP.NET Core 参考应用（步骤 2）

本目录是 `mptp_rpc` RPC 框架可行性研究**步骤 2** 的参考应用。它不是生产级 IM 应用，而是
一个可运行、可观察的 ASP.NET Core 探针：用最小聊天室/表情包/注册登录场景，观察 ASP.NET
Core 如何承接路由、端点元数据、中间件、Cookie 认证/授权、MVC 过滤器、SignalR/SSE/
WebSocket 实时流、Channel 背压与生命周期，为步骤 3 对照 `mptp_rpc` 提供事实依据。

组件协作、源码原理抽象、`R-*`/`C-*` 覆盖表与 T1.5 观察记录见 dev-notes：
[`../../dev-notes/2026-12-19-1830-rpc-framework-aspnetcore.md`](../../dev-notes/2026-12-19-1830-rpc-framework-aspnetcore.md)
（源码原理见
[`../../dev-notes/2026-12-19-1830-rpc-framework-aspnetcore-source.md`](../../dev-notes/2026-12-19-1830-rpc-framework-aspnetcore-source.md)；
若文件名不同，以 `dev-notes/README.md` 索引为准）。

## 环境与版本（2026-12-19 记录）

- .NET SDK：`10.0.404`（本机另有 `10.0.401`）
- ASP.NET Core Runtime：`10.0.15`（另有 `10.0.12`）
- 目标框架：`net10.0`
- 操作系统：Debian 13 `linux-x64`
- 参考应用 NuGet 包：无（只用共享框架）
- 测试项目包：`Microsoft.AspNetCore.SignalR.Client 10.0.15`、`Microsoft.NET.Test.Sdk 17.14.1`、
  `xunit 2.9.3`、`xunit.runner.visualstudio 3.1.4`、`coverlet.collector 6.0.4`
- 浏览器端 SignalR JS：`@microsoft/signalr` 10.0.11（MIT；minified 文件复制到
  `src/AspNetCoreChat/wwwroot/vendor/signalr.min.js`，第三方声明见同目录
  `signalr.LICENSE.txt` 与 `signalr.third-party-notices.txt`），不依赖外部 CDN。

## 目录结构

```text
external/aspnetcore-chat/
  AspNetCoreChat.sln
  README.md
  .gitignore
  src/AspNetCoreChat/
    ChatApp.cs                 宿主装配、DI、Cookie 认证、SignalR/WebSocket 映射
    AuthController.cs          注册/登录/登出/会话管理
    EmoticonsController.cs     列举/下载/上传/删除表情包
    RoomsController.cs         房间、历史 View（请求头分页）与 SSE 入口
    RpcController.cs           Call 等价端点（方法名在请求信封内）
    AdminController.cs         管理员观测端点（角色策略）
    ChatHub.cs                 SignalR Pull 流 / 客户端到服务端 Push 流
    SseSubscriptionResult.cs   适配内建 ServerSentEventsResult 的 SSE 订阅与清理
    WebSocketPushEndpoint.cs   最小 WebSocket Push 对照
    DefaultHeadIntrospectionMiddleware.cs  默认 Head 自省
    HistoryPaging.cs           请求头分页模型绑定器
    RoomBroker.cs / UserStore.cs / SessionRegistry.cs / EmoticonStore.cs / ChatMetrics.cs
    wwwroot/index.html, app.js, styles.css, vendor/
  tests/AspNetCoreChat.Tests/   真实 Kestrel 端口的自动化测试
```

`bin/`、`obj/`、`TestResults/`、`node_modules/`、`.tmp/` 等构建/临时产物由本目录
`.gitignore` 忽略，不提交。应用只使用内存存储，不引入数据库或外部 MQ。

## 运行命令

```bash
cd mptp_rpc/external/aspnetcore-chat
dotnet run --project src/AspNetCoreChat
```

默认监听 `http://localhost:5209`（见 `Properties/launchSettings.json`；也可用
`--urls http://127.0.0.1:8080` 覆盖）。浏览器打开首页；健康检查：`GET /health`。

### HTTPS 启动与端口冲突

HTTPS 使用 SDK 的开发证书（需要时运行 `dotnet dev-certs https --trust`）；证书未受信任时
Kestrel 只给警告，仍可启动。**启动前请确认端口空闲**：

```bash
ss -ltnp 'sport = :8080'
cd mptp_rpc/external/aspnetcore-chat
dotnet run --project src/AspNetCoreChat --urls https://0.0.0.0:8443
```

在本研究环境里，**8080 通常由平台的 Caddy（DSH Web GUI 反向代理到 `127.0.0.1:3080`）占用**，
因此 `--urls https://0.0.0.0:8080` 会报 `address already in use`；这不是参考应用或 HTTPS
证书配置的问题，需换一个空闲端口（上面的 8443 只是示例），或先停止占用 8080 的其他服务。
应用已把绑定冲突/证书缺失转换成简短的启动提示，而不是直接打印长堆栈。
若在 `mptp_rpc` 根目录运行，需把项目路径写成
`external/aspnetcore-chat/src/AspNetCoreChat`（或先 `cd` 到本目录）。

测试（真实 Kestrel 端口，不使用 TestServer）：

```bash
cd mptp_rpc/external/aspnetcore-chat
timeout 300 dotnet test
```

说明：本环境若 `~/.nuget` 不可写，可先把 NuGet 缓存指向工作区内目录，例如
`NUGET_PACKAGES=/path/to/writable/nuget/packages dotnet test`。

## 演示账号

启动时写入（`SeedDemoUsers=true`，可通过 `Chat` 配置关闭/修改）：

| 用户名 | 密码 | 角色 |
| --- | --- | --- |
| `alice` | `alice123` | 普通用户 |
| `bob` | `bob123` | 普通用户 |
| `admin` | `admin123` | 管理员 |

注册的新用户均为普通用户，注册成功不自动登录。Cookie 名为 `mptp.auth_token`
（HttpOnly、SameSite=Lax、随请求 Secure；服务端只承认 SessionRegistry 中有效的会话）。

## 端点与流

> 这里是 HTTP/ASP.NET Core 的等价形状，不是 MPTP 线上协议。MPTP 语义映射见 dev-notes。

### 认证

| 方法与路径 | 认证 | MPTP 对照 | 行为 |
| --- | --- | --- | --- |
| `POST /auth/register` | 匿名 | `Post /auth/register` | 201 + 用户摘要；重复用户名/非法输入 400 |
| `POST /auth/login` | 匿名 | `Post /auth/login` | 成功 200 + `Set-Cookie`；失败 401 + 挑战；登录成功会轮换并撤销已有旧会话 |
| `DELETE /auth/session` | 登录 | `Drop /auth/session` | 本人登出：撤销当前会话、清除 Cookie，204 无体 |
| `GET /auth/sessions` | 管理员 | 观测/管理辅助端点 | 列出活动会话（含会话 ID、用户、过期时间） |
| `DELETE /auth/sessions/{sessionId}` | 登录 | `Drop /auth/sessions/{id}` | 本人或管理员可删；普通用户删他人 403；不存在 404 |

401 响应头：`WWW-Authenticate: Cookie realm="aspnetcore-chat"` 与应用级
`X-Chat-Auth-Challenge: {"error":"...","realm":"aspnetcore-chat"}`。403 响应也带
`X-Chat-Auth-Challenge: {"error":"forbidden"...}`（用于观察 401/403 区分，不是 MPTP 头）。

### 表情包与房间

| 方法与路径 | 认证 | MPTP 对照 | 行为 |
| --- | --- | --- | --- |
| `GET /emoticons` | 匿名 | `View /emoticons` | 元数据列表（不含内容） |
| `GET /emoticons/{id}/content` | 匿名 | `View /emoticons/{id}/content` | 内容字节 + 内容类型 + `Content-Disposition: attachment`；不存在 404 |
| `POST /emoticons` | 登录 | `Post /emoticons` | `multipart/form-data`，字段 `Name` + `File`；支持 png/jpeg/gif/webp，应用上限 256 KiB；大小/类型/重名/非法名 400；成功 201 |
| `DELETE /emoticons/{id}` | 登录 | `Drop /emoticons/{id}` | 仅所有者可删；非所有者（含管理员，按 Q-08 暂同普通用户）403；不存在 404；成功 204 无体 |
| `GET /rooms` | 匿名 | `View /rooms` | 房间列表与参与者计数 |
| `POST /rooms` | 登录 | `Post /rooms` | 创建房间；重名/非法 400；成功 201；创建请求不计参与者，也不自动保活 |
| `DELETE /rooms/{id}` | 登录 | 参考应用补充的删除房间 | 仅所有者；非所有者 403；删除会终止关联流并删除历史；成功 204 |
| `GET /rooms/{id}/events` | 登录 | `View /rooms/{id}/events`（历史）；`Pull`（SSE） | 无 `Accept: text/event-stream` 时返回 JSON 历史；请求头分页；不存在 404 |
| `POST /rpc/user-service` | 登录 | `Call /<service-prefix>` 的 `get_profile` | 请求体 `{"method":"get_profile","params":{}}`；返回当前调用者资料；未知方法/非法参数/畸形 JSON 400；匿名 401 |

房间历史分页头（Q-02 步骤 2 临时约定，最终协议语义待评审）：

| 请求头 | 语义 |
| --- | --- |
| `Mptp-History-After-Seq` | 排他下界（非负整数）；升序游标 / 范围下界 |
| `Mptp-History-Before-Seq` | 排他上界（非负整数）；降序游标 / 范围上界 |
| `Mptp-History-Limit` | 页大小，1..200，缺省 50 |
| `Mptp-History-Order` | `asc`（缺省）或 `desc` |

缺失用缺省；重复头、非法/负数、越界、`after >= before` 由模型绑定返回 400。响应体
`{items, nextSeq, latestSeq, order}`：升序下一页用 `nextSeq` 作为 `After-Seq`，降序下一页
用 `nextSeq` 作为 `Before-Seq`；不足一页时 `nextSeq` 为 null。**不使用 query string**。

### 实时流

**SignalR**（`/hubs/chat`，Hub 类与端点都要求认证）：

- `PullRoom(roomId)`：服务端到客户端流，返回 `IAsyncEnumerable<MessageDto>`；客户端用
  `connection.stream("PullRoom", roomId)`。每个订阅使用房间中心的有界 Channel（默认容量
  16），客户端取消/断开、会话撤销或房间关闭都会结束流并移除订阅。
- `PushRoom(roomId, messages)`：客户端到服务端流，服务端接收 `ChannelReader<SendMessageRequest>`；
  客户端用 `connection.send("PushRoom", roomId, subject/channel.Reader)`。发送者身份来自会话，
  不信任客户端字段；无效项（空/过长）不写入不广播并终止该流；正常完成不新增协议级回执。
- 组：订阅时加入 SignalR 组 `room:{roomId}`，结束时移除（观测生命周期与分组行为）。
  广播不走 `Clients.Group`，而是走每个订阅的有界 Channel——SignalR 组不是安全边界，
  也不提供应用级慢消费者策略。
- 连接建立时登记会话撤销回调；管理员删除会话/会话过期会中止连接并清理流。

**SSE + 最小 WebSocket Push**：

- `GET /rooms/{id}/events` + `Accept: text/event-stream`：SSE 订阅（服务端到客户端）。
  .NET 10 使用内建 `Results.ServerSentEvents<JsonElement>`（`ServerSentEventsResult<T>` /
  `SseFormatter`）设置 `text/event-stream` 头、格式化并写入事件；应用层提供
  `ready`（含 roomId）、`message`（MessageDto JSON）、`closed`（房间关闭时）事件和每订阅
  有界缓冲。有界缓冲满的慢订阅者被移除（不发错误事件）；客户端断开/会话撤销结束时清理订阅。
- `WebSocket /ws/rooms/{id}/messages`：SSE 路线的 Push 对照；一条连接一条 Push 流，
  客户端发送文本帧 `{"text":"..."}`。无效消息/无效 JSON 以 `InvalidPayloadData` 关闭连接，
  不写入不广播；正常关闭 1000；会话撤销关闭描述 `session_revoked`；房间关闭描述 `room_closed`。
  未登录或房间不存在不能完成 WebSocket 升级。

### 默认 Head 自省

对任意带 `ChatAccessMethodAttribute` 元数据的资源路径发送 `HEAD`（不要求显式 HEAD 端点）：

- 中间件枚举 `EndpointDataSource` 中同路径候选端点（自定义元数据标记 MPTP 方法），
  复用 `IAuthorizationService` 按调用者（匿名/登录/管理员）评估**端点级**授权，合并可用方法；
- 返回 `200`、空体、`X-Chat-Available-Methods: Head,View,...`（按 Head/View/Post/Drop/Push/
  Pull/Call 顺序，含 Head）；不存在候选路径时走正常 404/405；
- **不**解析具体资源、不调用资源级授权、不执行业务动作（Q-07 最小静态部分）；
- 管理员在表情包/房间删除上的资源级限制不会反映在该静态集合中（Q-07 边界）；
  405 的 `Allow` 仍是 HTTP 方法并集，不是调用者感知自省。

## 浏览器演示步骤

1. 启动应用并打开首页；匿名状态会调用 `get_profile`，页面显示 `401 + challenge`。
2. 注册新用户（观察不自动登录）或直接登录 `alice/alice123`；登录后刷新资料应返回 DTO。
3. 创建房间并点击“选择”；读取历史（观察请求头分页）；匿名可列举/下载表情包，登录后可上传；
   用另一个 Cookie/浏览器/无痕窗口验证未登录上传 401、非所有者删除 403。
4. 连接 SignalR Hub（需登录），订阅当前房间（可切换房间多次订阅），发送消息；再用
   Bob 登录的第二个会话订阅同一房间验证 fan-out 与发送者回显；取消订阅或断开连接观察清理。
5. 在 SSE 区域订阅当前房间，再连接 WebSocket Push 并发送消息；可发送空白消息观察
   `InvalidPayloadData` 关闭；取消 SSE/关闭 WebSocket 观察清理与房间关闭。
6. 管理员可通过 `DELETE /auth/sessions/{sessionId}`（sessionId 可从 `GET /auth/sessions`
   或登录响应取得）撤销 alice 会话，观察现有流终止与后续请求 401。
7. Head 区域输入 `/emoticons/1`、`/rooms/1/events`、`/auth/sessions`、`/admin/overview` 等，
   分别以匿名/普通用户/管理员会话观察 `X-Chat-Available-Methods` 差异。

## 自动化测试

`tests/AspNetCoreChat.Tests` 使用真实 Kestrel 端口（`--urls http://127.0.0.1:0`）与
HttpClient / SignalR .NET 客户端 / ClientWebSocket / SSE 流读取器，不启动外部控制台客户端，
也不使用 TestServer 进程内模拟。当前覆盖 29 个测试：

- 真实端口启动与静态浏览器页；用户/房间/历史等内存存储；
- Cookie 注册/登录/登出、401 挑战、403 角色策略、会话轮换、过期/伪造 Cookie、Q-03 会话删除；
- 表情包上传/下载/删除权限与 400/401/403/404/405（含 Allow 并集）、请求头分页绑定；
- Call 资料查询与同一客户端切换用户的请求级身份；
- 默认 Head 自省（匿名/用户/管理员方法集差异、无体、不触发 action）；
- SignalR Pull/Push fan-out、回显、多房间、重复订阅、取消、连接清理、无效项终止、会话撤销中止；
- SSE + WebSocket fan-out、多房间、重复订阅、取消/断开、无效项关闭、认证/不存在房间、会话撤销。
- 管理员观测端点（计数/事件、403/401、不泄漏消息正文）与房间最后参与者/新订阅竞态。

## 已知限制与观察点

- 仅内存、单进程；无持久化、集群、跨实例协调、外部 MQ（步骤 2 锁定路线）。
- 参考应用用 ASP.NET Core Cookie 票据承载会话 ID；服务端在 `OnValidatePrincipal` 再校验
  SessionRegistry。**无法解密/伪造的 Cookie 在票据 unprotect 阶段就被拒绝**，不进入
  `OnValidatePrincipal`；有效的旧票据在服务端会话被撤销/过期后才会进入该回调。
- 401 的 `WWW-Authenticate` 是 ASP.NET Core 原生挑战；结构化挑战头 `X-Chat-Auth-Challenge`
  由应用自己设置，并非框架内建，也不是 MPTP 的 `Auth_Challenge`。
- 403 通过 Cookie 认证的 `OnRedirectToAccessDenied`（`Forbid()`）或显式状态实现；资源级
  授权在 action 内调用 `IAuthorizationService`（不是 `[Authorize]` 能直接表达的实例权限）。
- 默认 Head 由应用中间件拼装（枚举端点数据源 + 复用授权服务）；ASP.NET Core 没有等价于
  “按调用者计算方法集”的内建 HEAD。路由约束在本实现中故意不写 `:long`，使非法路由参数
  进入模型绑定并得到 400（带约束时 ASP.NET Core 会直接不匹配）。
- 上传内容整体进入内存；Kestrel 传输上限 2 MiB、应用上限 256 KiB。超过应用上限返回 400；
  超过 Kestrel 上限时由框架拒绝（可能是 413），与 MPTP 统一 400 的语义不同；错误 Content-Type
  也可能得到 415。
- SignalR 自身还有传输/流缓冲（`StreamBufferCapacity`、`MaximumReceiveMessageSize` 等默认值）；
  应用级慢消费者策略只作用于房间订阅的有界 Channel（满则移除该订阅者），不等同于端到端
  背压。SignalR 组仅用于生命周期观测，不是安全边界，也不承担广播。
- WebSocket Push 是一连接一流的最小对照，只有文本 JSON 帧；没有断线重连/续传/最终回执；
  SignalR 客户端到服务端流的错误完成通知行为见 dev-notes 观察记录（O-05/O-06）。
- 会话过期由后台 Hosted Service 周期扫描（默认 30s）与请求校验共同触发；长流还持有
  `SessionRecord` 的取消令牌，撤销/过期能立即结束流。默认会话寿命 2 小时。
- 浏览器页面是原生 HTML/JS 最小入口，未使用前端框架；自动化测试覆盖服务端真实端口与
  各路线客户端协议行为。2026-12-19 另用本机 Chromium + Playwright 做过一次人工驱动的
  页面冒烟（注册/登录/Call/Head/房间/SignalR/SSE/WebSocket/历史/上传/登出终止流），
  脚本未纳入仓库；**仓库内没有完整浏览器自动化测试**（页面静态提供与 JS 语法检查已验证）。
- 管理员特权仅覆盖会话列举/删除（Q-03/Q-08）；房间/表情包删除按所有者判定。
