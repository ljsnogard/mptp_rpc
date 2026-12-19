# AspNetCoreChat：ASP.NET Core 参考应用（步骤 2）

本目录是 `mptp_rpc` RPC 框架可行性研究**步骤 2** 的参考应用。它不是生产级 IM 应用，而是
一个可运行、可观察的 ASP.NET Core 探针：用最小聊天室/表情包/注册登录场景，观察 ASP.NET
Core 如何承接路由、端点元数据、中间件、Cookie 认证/授权、MVC 过滤器、SignalR/SSE/
WebSocket 实时流、Channel 背压与生命周期，为步骤 3 对照 `mptp_rpc` 提供事实依据。

## 环境与版本（2026-12-19 记录）

- .NET SDK：`10.0.404`（本机另有 `10.0.401`）
- ASP.NET Core Runtime：`10.0.15`（另有 `10.0.12`）
- 目标框架：`net10.0`
- 操作系统：Debian 13 `linux-x64`
- 参考应用 NuGet 包：无（只用共享框架）；
- 测试项目包：`Microsoft.AspNetCore.SignalR.Client 10.0.15`、`Microsoft.NET.Test.Sdk 17.14.1`、
  `xunit 2.9.3`、`xunit.runner.visualstudio 3.1.4`、`coverlet.collector 6.0.4`。
- 浏览器端 SignalR JS：`@microsoft/signalr` 10.0.11（复制到 `wwwroot/vendor/`，见 T2.6）。

## 目录结构

```text
external/aspnetcore-chat/
  AspNetCoreChat.sln
  README.md
  .gitignore
  src/AspNetCoreChat/            Web 项目（Kestrel、MVC、SignalR、静态页面）
  tests/AspNetCoreChat.Tests/    真实 Kestrel 端口的自动化测试
```

`bin/`、`obj/`、`TestResults/`、`node_modules/`、`.tmp/` 等构建/临时产物由本目录
`.gitignore` 忽略，不提交。

## 运行命令

```bash
cd mptp_rpc/external/aspnetcore-chat
dotnet run --project src/AspNetCoreChat
```

默认监听 `http://localhost:5209`（见 `Properties/launchSettings.json`；也可用
`--urls http://127.0.0.1:8080` 覆盖）。健康检查：`GET /health`。

测试（真实 Kestrel 端口，不使用 TestServer）：

```bash
cd mptp_rpc/external/aspnetcore-chat
timeout 300 dotnet test
```

## 当前状态

- T2.1：项目骨架、真实端口健康检查测试、忽略规则（进行中）。
- T2.2–T2.8：领域模型/内存存储、Cookie 认证与授权、资源端点与 `Call`/默认 `Head`、
  SignalR/SSE/最小 WebSocket、浏览器页面与端到端测试、源码原理抽象文档。

> 本应用只用于步骤 2 的组件协作调研；dev-notes 中的
> `rpc-framework-aspnetcore-*.md` 会记录实际观察与结论。目录内的业务实现不应直接当作
> `mptp_rpc` 必须内置的组件。
