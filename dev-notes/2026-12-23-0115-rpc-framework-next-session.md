# 下一会话交接提示词：步骤 3 缺口对比（RPC 优先，回填 #16）

> 状态：**步骤 3 第一批交接（2026-12-23）**。本提示词取代
> [`2026-12-19-1900-rpc-framework-next-session.md`](2026-12-19-1900-rpc-framework-next-session.md)；
> 旧提示词保留作历史参考。
>
> 交接基线：`mptp_rpc` 工作区干净，HEAD `5707ce4`（`91e815d`/`5707ce4` 为基线校准等文档提交；
> 代码基线仍为 `222addd`，含 `#15`）；`#12`、`#14`、`#15`、`#16` 均 OPEN。
> 开工前必须重新检查 `git status`、当前 HEAD、相关 issue 与 `dev-notes/` 实际路径。用户可能
> 继续归档/移动 dev-notes 或调整分支；**不得覆盖、恢复或重排用户已有整理**。
>
> 本轮目标：按 issue [#16](https://github.com/ljsnogard/mptp_rpc/issues/16) 的规划，进入步骤 3，
> **优先做把 RPC 功能跑通的缺口对比（Tier 1），再做 RPC 与中间件跑通的计划（Tier 2）**，
> 将结论/证据回填 `#16`（必要时先回填 `#16` 中由用户确认的子 issue）。
> 本轮不实现框架缺口、不修改 `rpc_svc_macro`、不改 Rust 公共 API；允许 spike，但只作为验证，
> 不直接成为公开 API 或核心依赖。

## 0. 必须跟进/关闭的 issue

- **必须跟进**：
  - [#16 步骤 3 路线：优先跑通 RPC 功能，再跑通 RPC + 中间件](https://github.com/ljsnogard/mptp_rpc/issues/16)：
    本步骤的跟踪 issue 与结论落点；不要把未评审的对比直接写成最终设计。
  - [#15 重构 mptp_serving 状态作用域与请求提取器](https://github.com/ljsnogard/mptp_rpc/issues/15)：
    已实现待验收；以它作为当前基线事实，不要重复把 `S`/`R` 或身份未写入列为缺口。
- **状态核对**（不要未经确认关闭）：
  - [#12 typed 操作适配与 ClientProxy/宏接入](https://github.com/ljsnogard/mptp_rpc/issues/12)（OPEN）；
  - [#14 通用请求 Builder](https://github.com/ljsnogard/mptp_rpc/issues/14)（已实现待验收，OPEN）。
- 关闭任何 issue 前先依据验收状态并遵守项目纪律；本提示词不授权擅自关闭或新建实现 issue。

## 1. 必读材料（按需读，目标是产出步骤 3 证据）

1. 本提示词与 [`README.md`](README.md)（issue 索引、当前状态、文件入口）；
2. [`2026-12-22-1308-rpc-framework-baseline-calibration.md`](2026-12-22-1308-rpc-framework-baseline-calibration.md)：
   **当前基线事实的权威入口**（#15 后状态、PEBB 候选、步骤 3 优先级）；
3. [`2026-12-19-0936-rpc-framework-gap-plan.md`](2026-12-19-0936-rpc-framework-gap-plan.md)：
   步骤 3 方法、`G-*` 口径、T3.1–T3.4 与验收；
4. [`2026-12-19-0933-rpc-framework-study.md`](2026-12-19-0933-rpc-framework-study.md)（v0.8）与
   [`2026-12-19-1248-rpc-framework-requirements-r.md`](2026-12-19-1248-rpc-framework-requirements-r.md)（`R-*`）、
   [`2026-12-19-1315-rpc-framework-capabilities.md`](2026-12-19-1315-rpc-framework-capabilities.md)（`C-*`）、
   [`archived/2026-12-19-1516-rpc-framework-open-questions.md`](archived/2026-12-19-1516-rpc-framework-open-questions.md)（T1.5 工作默认）；
5. [`2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md`](2026-12-19-2153-rpc-framework-aspnetcore-code-decomposition.md)：
   代码拆解方法/证据；**注意其现状段基于 `a8f7fb3`，以基线校准文档和当前代码为准**；
6. [`../DESIGN_BLUEPRINT.md`](../DESIGN_BLUEPRINT.md)：宏/服务端装配目标形状与能力边界；
7. 当前 Rust 源码：`crates/mptp_serving`（含 `scope_`/`extract_`/`auth`/`router_`/`serve_handler_`）、
   `crates/rpc_core_v1`、`crates/mptp_msging`、`crates/mptp_client`、`crates/mptp_smux`、
   `crates/rpc_svc_macro`（当前不在 workspace，仅按目标形状分析）；以及 `buffex.rs` 的 PEBB 候选
   （见基线校准 §4；PEBB issue `ljsnogard/buffex.rs#3` OPEN）。

## 2. 已确认的方向（用户 2026-12-22）

- 以**通用框架完整性**为主：先让整个 RPC 框架跑通、拿去用，再从实际使用中发现问题；
- 步骤 3 先做 **Tier 1：把 RPC 功能跑通**的缺口对比；次一级做 **Tier 2：把 RPC 和中间件跑通**
  的计划；
- 允许 **spike**，用于验证不确定的结构性缺口；结果只回填 `#16`/候选结论，不替代正式 API
  评审或实现；
- 对比结论先进入 GitHub issue（当前为 `#16`）；dev-notes 只保留草稿/索引与稳定摘要；
- 基线校准已把 PEBB（`buffex.rs`）作为 RPC 一对多事件广播的**数据平面候选**纳入考虑；
  当前候选判断是先在应用/可选扩展层评估、不直接作为 `mptp_serving` 核心依赖（不是已定设计）。
  不修改 `buffex.rs`；若要验证，按 `#16` 的 S-PEBB 候选做最小 spike，并记录适配/风险/放置结论。

## 3. 本轮建议执行顺序

1. **开工核对**：读 README、`#16`、`#15`、基线校准文档与步骤 3 子计划；确认 `git status`、
   HEAD、issue 状态、dev-notes 路径、workspace members 与 `buffex.rs` 状态；在 `#16` 或草稿中
   记录本次基线与日期。
2. **T3.1 证据收集（先 Tier 1）**：围绕 RPC 最小运行路径逐项核对 `R-*`/`C-*` 与当前代码/测试/
   issue 证据；不凭旧报告印象。无符号的目标能力明确写“暂无符号/待验证”。
3. **T3.2 Tier 1 对比与缺口清单**：给出对比矩阵、`G-*` 候选（编号可先为候选）、支持度、
   优先级、证据与所属层；重点区分框架基础设施缺口、宏/API 形状缺口、应用层缺口、待验证项。
4. **Tier 2 计划**：在 Tier 1 结论基础上给出 RPC + 中间件跑通的计划与依赖/可后置项；不要把
   中间件/应用支撑提前塞进 Tier 1 阻塞项。
5. **T3.3 阶段结论**：按证据回答 RPC 最小路径是否可跑通、阻塞项、最小必要补充与下一步；
   完整“是否足以支撑框架”的结论需等全量 `R-*` 覆盖后再定稿。把结论、证据、spike 结果和
   开放问题回填 `#16`。
6. **T3.4 收尾**：只做必要文档/索引同步（如新增草稿或 issue）；小步提交，不改实现。

如果一次会话无法完成 Tier 1 + Tier 2，**先完成并回填 Tier 1**，明确记录剩余项和下一步；不要
用低质量的全量表格赶工。

## 4. 约束与禁止项

- 不修改 Rust 代码、`rpc_svc_macro`、协议语义或公共 API；不直接实现 `G-*` 缺口。
- 不修改 `buffex.rs`，不把其未提交工作区内容纳入基线；PEBB 只作候选/可选 spike；未获设计
  确认前不把它直接作为核心依赖。
- 不把 `#15` 已完成的 serving 状态作用域/身份写入/`TrFromRequestParts` 重新列为缺口；
  O-10 的 `#[rpc(service)]` 业务方法表面注入问题仍需保留为待决策项。
- 不把旧拆解报告里 `a8f7fb3` 的 `S`/`R`、`AuthMiddleware` 旧现状当作当前事实。
- 不因 ASP.NET Core 有某组件而认定 MPTP 必须有；区分框架核心、宏、应用/扩展。
- 不擅自创建实现 issue、不擅自关闭 issue；新增子 issue 或把对比结论拆成实现在先与用户确认
  （`#16` 本身是已授权的跟踪 issue）。
- 不提交构建产物、`.tmp`、密钥或对端工程；遵守项目的未提交变更检查、小步提交与公开仓库纪律。

## 5. 完成标准

- `#16` 中记录本次基线 commit/日期、Tier 1 对比矩阵/`G-*` 候选（含 `R-*`/`C-*` 与证据）、
  Tier 2 计划，以及待验证项/spike 结果；
- 结论区分“已支持/部分支持/缺失/不适用”与“框架/宏/应用/待验证”，引用实际文件、符号、
  测试或 issue；证据不足处标注“待验证”；
- `#16` 的优先级与依赖清晰：先 RPC 功能跑通，再 RPC + 中间件；PEBB 的候选定位/风险/
  是否 spike 有明确记录，且未被提升为核心依赖；
- 未在用户确认前修改 Rust 公共 API/实现、重写宏或新建实现 issue；
- 文档链接、issue 编号、状态与 `README.md` 索引（如有更新）一致。

## 6. 交接时当前状态摘要

- `mptp_rpc`：HEAD `5707ce4`（文档提交；代码含 `#15`，代码基线 `222addd`），工作区干净；
- `#15`：实现已合入 `feat/aspnetcore-demo`，OPEN，待验收；
- `#16`：已建，步骤 3 跟踪 issue，OPEN（Tier 1/Tier 2、spike、PEBB 候选已登记）；
- 当前状态：步骤 3 的 T3.1 尚未开始；本轮交接目标是执行 Tier 1 对比并回填 `#16`，再推进
  Tier 2 计划。
