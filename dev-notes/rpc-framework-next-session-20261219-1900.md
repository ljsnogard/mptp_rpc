# 下一会话交接提示词：步骤 2 产出评审与后续

> 状态：**步骤 2 产出已交付、待用户评审（2026-12-19）**。步骤 3 尚未开始，本阶段没有
> 修改 `mptp_rpc` 的 Rust 实现、没有修改 `rpc_svc_macro`、没有创建 GitHub issue。
> 基线：`mptp_rpc` HEAD `53befe9`（步骤 2 的代码/测试/文档提交均在其历史中）。

## 必须先读

1. [`README.md`](README.md)：issue 索引、当前状态与文档入口；
2. [`rpc-framework-study-20261219-0933.md`](rpc-framework-study-20261219-0933.md)：总纲 v0.7；
3. [`rpc-framework-aspnetcore-20261219-1830.md`](rpc-framework-aspnetcore-20261219-1830.md)：
   步骤 2 组件协作、代码解析、R/C 覆盖、O-01–O-13 观察与隐藏需求；
4. [`rpc-framework-aspnetcore-source-20261219-1830.md`](rpc-framework-aspnetcore-source-20261219-1830.md)：
   源码阅读与原理抽象；
5. [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md)
   的 v0.7 状态与执行记录；
6. [`../external/aspnetcore-chat/README.md`](../external/aspnetcore-chat/README.md)：参考应用运行、
   端点/流、演示与已知限制；
7. 评审步骤 2 时仍需回看
   [`rpc-framework-requirements-r-20261219-1248.md`](rpc-framework-requirements-r-20261219-1248.md)、
   [`rpc-framework-open-questions-20261219-1516.md`](rpc-framework-open-questions-20261219-1516.md)
   与 [`rpc-framework-gap-plan-20261219-0936.md`](rpc-framework-gap-plan-20261219-0936.md)（步骤 3 子计划）。

## 已完成/待处理

- **已完成**：T2.1–T2.8 产出；参考应用位于 `external/aspnetcore-chat/`；29 个真实 Kestrel
  端口测试通过（`timeout 300 dotnet test`）；一次 Chromium + Playwright 浏览器冒烟通过
  （脚本未入库，结果记录在主文档 §1）；组件/源码/R-C/观察文档已入库。
- **待用户评审**：主文档 §8 隐藏需求、§9 未实现/不适用/待评审项，尤其：
  - Q-01 “创建收尾时仍无活跃流则房间关闭”与创建后订阅流程的字面歧义（主文档 §7.1）；
  - 默认 `Head` 的最终头键/schema/状态语义与资源级自省边界（O-07）；
  - 流建立后的错误/结束/最终回执语义（O-05/O-06）；
  - 是否把 SSE 事件/订阅语义、慢消费者策略、会话撤销注册表等应用拼装上升为框架能力；
  - Rust 插件客户端与 typed `Call`/`Pull`/`Push` 接缝（O-13/#12）。
- **未开始**：步骤 3 代码级对比与缺口判定；任何 `mptp_rpc` Rust 实现或 `rpc_svc_macro`
  修改；GitHub issue（仅在用户确认后按项目纪律处理）。

## 下一步任务（按用户评审意见）

1. 按用户评审修订步骤 2 文档/参考应用；如果发现需要回流步骤 1 默认，先记录证据并确认，
   不静默改设计；
2. 用户确认步骤 2 产出的缺口/隐藏需求后，再按步骤 3 子计划开始 `R-*`/`C-*` 对当前 HEAD 与
   issue 状态（至少 #12、#14）的代码级核对；
3. 涉及公开 API/接口的变更或 issue 发布，先获得用户明确同意；参考应用与 Rust 研究仍保持
   物理边界（不把参考应用业务实现写成框架必内置组件）。
