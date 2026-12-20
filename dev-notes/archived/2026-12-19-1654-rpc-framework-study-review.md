# RPC 框架可行性研究产出物再评审报告

> 评审日期：2026-12-19（基线：`mptp_rpc` commit `d5726f3`）
>
> 状态：**独立再评审记录（2026-12-19）**。本文仅评估研究产出物质量与推进就绪度，不构成最终设计定稿，也不创建 GitHub issue。
>
> 前序评审归档：[`archived/rpc-framework-study-review-20261219-1431.md`](archived/rpc-framework-study-review-20261219-1431.md)
>
> 评审对象：[`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)（v0.4）及其关联的步骤 1 全部产出与子计划文档（`0934` v0.3、`0935` v0.3、`0936` v0.3、`1006` v0.7、`1215` v0.3、`1248` v0.3、`1315` v0.4、`1516` 开放问题 v0.2、`1516` 附录），以及同期修订的 [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)。
>
> 配套评估文档：[`2026-12-19-1654-rpc-framework-vision-and-value.md`](2026-12-19-1654-rpc-framework-vision-and-value.md)（设计愿景感知与实战价值评估）。

---

## 1. 总体结论

**判定：步骤 1 已达到收口标准，足以推动研究进入步骤 2（ASP.NET Core 参考应用与源码抽象）；但距离直接制定 `mptp_rpc` 的 Rust 工程开发排期，仍需按计划走完步骤 2 与步骤 3 的实证与代码级缺口核对。**

对照最初提示词的核心目标——评估现有 `mptp_msging` 与 `mptp_serving` 是否足以支撑 `rpc_core_v1` 与 `rpc_svc_macro` 构建类 ASP.NET Core 的 Rust RPC 框架——本轮修订（`c23e8b2` → `d5726f3`）把上一轮最致命的“范围失控、分层冲突、需求与设计混写”全部拉回了正轨，文档体系已经具备跨会话执行的可靠性。

---

## 2. 相对上一轮评审的关键改进

| 维度 | 修订结果 | 依据文档 |
| --- | --- | --- |
| 范围收口 | 明确切分“RPC 框架核心必选范围”与“应用支撑/远期扩展”；`mptp_absmq` 与 Iggy/Kafka 借鉴已剥离为可选附录，不再进入 P0 或步骤 3 核心缺口矩阵 | [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md) §1.4、[`2026-12-19-1516-rpc-framework-absmq-appendix.md`](2026-12-19-1516-rpc-framework-absmq-appendix.md) |
| 分层统一 | 保留根 [`../README.md`](../README.md) 的 crate 栈 `L0–L4`，研究文档统一改用总纲 §1.4.3 的七个语义层；模式报告 `1215` v0.3 废止旧 `L0–L4` 改用“模式职责域”，与步骤 3 子计划 §3.2 完全对齐 | [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md) §1.4.3、[`2026-12-19-1215-rpc-framework-pattern-model.md`](2026-12-19-1215-rpc-framework-pattern-model.md) v0.3、[`2026-12-19-0936-rpc-framework-gap-plan.md`](2026-12-19-0936-rpc-framework-gap-plan.md) §3.2 |
| T1.3 需求质量 | 恢复“交流模型”列并拆出独立的步骤 2 验收标准与步骤 3 判定口径；完成去设计化；P0 从 43/51 收敛至 **25/34**；补齐 `R-CTX-01`、请求绑定、响应构造、客户端细分以及七种 `AccessMethod` 覆盖矩阵（纳入 `Call` 与默认 `Head` 自省） | [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md) v0.3 |
| T1.4 能力与事实校正 | 删除失真“现状代码示例”，改为只读核对过的真实符号摘录（`Endpoint::new` 带分配器 `B` 的 `Arc`、`AuthMiddleware::new(verifier)`、`RadixRouter::new`）；核心能力细化到可直接对接步骤 3 源码符号的颗粒度 | [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md) v0.4、[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)（`f0a5405`） |
| T1.5 开放问题收敛 | 补齐 T1.5，将步骤 2 前必须拍板的 Q-01–Q-08 逐项获用户确认（标注为工作默认、非最终设计），并与留待步骤 2/3 观察判定的 `O-01`–`O-09` 清晰隔离 | [`2026-12-19-1516-rpc-framework-open-questions.md`](2026-12-19-1516-rpc-framework-open-questions.md) v0.2 |
| 步骤 2 源码边界 | 在步骤 2 子计划 T2.8 补上了最小必读 ASP.NET Core 源码清单（路由、认证/授权、MVC Invoker、SignalR Dispatcher/LifetimeManager、Channel/SSE），避免了无边界发散 | [`rpc-framework-aspnetcore-plan-20261219-0935.md`](rpc-framework-aspnetcore-plan-20261219-0935.md) v0.3 |

---

## 3. 当前版本仍存在的残余问题

### 3.1 轻量级同步瑕疵与死链（建议启动步骤 2 前顺手修平）

1. **旧评审报告归档后的死链**：
   - `d5726f3` 将旧评审移至 [`archived/rpc-framework-study-review-20261219-1431.md`](archived/rpc-framework-study-review-20261219-1431.md)，但 [`README.md`](README.md)、[`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)、[`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md) 与 [`rpc-framework-next-session-20261219-1450.md`](rpc-framework-next-session-20261219-1450.md) 中的相对链接仍指向未归档路径 `rpc-framework-study-review-20261219-1431.md`。
2. **`DESIGN_BLUEPRINT.md` 装配示例修改不彻底**：
   - `f0a5405` 校正了手写 handler 的 `bump_clone()`/`bump_future_`，但随后的“服务端装配”代码块（[`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md#L387-L408)）仍直接写了 `ImRouter::new(Arc::new(FallbackHandler))` 和 `Endpoint::new(..., Arc::new(RoomHeadHandler::new_(...)))`，与上方 L368–L370“不能照抄无分配器的 `Arc::new`”的提示形成自相矛盾。
3. **步骤 2 子计划（`0935` v0.3）正文工作项未完全同步 T1.5**：
   - 虽然头部和 §8 已引用 Q-01–Q-08，但正文 T2.4 仍把“创建房间、删除表情包”标为可选，且漏掉了新增的 `Call` 最小场景（当前用户资料查询 `R-API-04`）与默认 `Head` 自省（`R-API-05`）；
   - T2.5 仍写“按待确认问题补齐（Fetch 流式请求体或最小 WebSocket）”，未同步为已确认的最小 WebSocket（Q-04）。
4. **总纲 §2 表格残留旧表述**：
   - [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md#L146) §2 表格中“注册/登录/登出”仍写着“`Call` 或 `Post`（待步骤 1 确认）”，与步骤 1 已确认的 `Post`/`Drop` + `Call` 另设当前用户资料查询场景略有滞后。

### 3.2 进入步骤 2/3 时必须正面回答的三个深层架构张力

1. **“每连接一个 service 实例 + `Call` trait 拿不到 `MptpContext`” 与 `R-CTX-01`（请求级强类型身份）之间的张力**：
   - [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md) 约定 `#[rpc(service)]` 的方法参数全部进入线上请求体（例如 `fn get_profile(&self)` 0 参对应线上 `()`），且业务方法拿不到 `MptpContext`；但 `R-API-04`（当前用户资料查询）要求认证，`R-CTX-01` 要求业务方法拿到请求级认证身份，而同一物理连接可能先匿名后登录、或中途切换/撤销会话。
   - 如果不把“请求级上下文注入”机制（如 `#[rpc(ctx)]` 非线上参数、每请求构造 service 实例、或显式请求上下文句柄）在步骤 2/3 说透，`Call` 路径与认证中间件之间就会存在结构性断层。
2. **默认 `Head` 自省（`R-API-05` / `C-ROUTE-03`）对 `RadixRouter` 单端点匹配模型的冲击**：
   - 现状 `RadixRouter::match_route(method, location)` 是“按单一方法找一个端点”，405 的 `Allow` 只是路径静态方法并集；但默认 `Head` 自省需要在未注册显式 `Head` 端点时，取出该路径下的**全部候选端点及其 `EndpointMetadata`**，经过认证拿到调用者身份后，逐端点评估授权策略且不触发业务 handler。
   - 步骤 2 观察 ASP.NET Core 的 `EndpointDataSource` + `IAuthorizationService` 时，应重点提炼这一机制的最小抽象。
3. **历史分页走请求头（Q-02）对 `R-BIND-02` 的隐含要求**：
   - MPTP `location` 坚持纯路径（无 query string，#5/#6 已定稿），把分页等结构化参数推向请求头是协议干净的取舍；但这也意味着 `rpc_svc_macro` 未来如果想承接真实业务，需要重点评估“结构化请求头 → 强类型参数”的绑定表达力，否则业务层会退化回手写 `ctx.headers()`。

---

## 4. 下一步推进建议

1. **极小收尾提交后正式收口步骤 1**：无需再对步骤 1 主文档做大改，用一个独立小提交修掉 §3.1 中的 4 处链接/文本同步瑕疵即可确认步骤 1 收口。
2. **启动步骤 2（ASP.NET Core 参考应用与源码抽象）**：重点聚焦三件事，为步骤 3 的 `G-*` 缺口矩阵提供硬证据：
   - 注解/元数据如何同时驱动中间件短路与默认 `Head` 自省；
   - 请求级认证身份如何穿透到动作/服务（对照 `Call` 的 `R-CTX-01` 张力）；
   - SignalR / SSE / WebSocket 在取消传播、连接断开与有界背压上的真实差异。
3. **步骤 3 完成后再转入 Rust 开发计划**：待代码级对比矩阵与最小必要补齐工作包经用户确认，再按工作区 `AGENTS.md` §0 沉淀为 GitHub issue 并排期实施。
