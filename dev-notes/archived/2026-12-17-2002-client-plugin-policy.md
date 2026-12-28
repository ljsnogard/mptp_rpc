# MPTP 客户端插件子系统与自动策略重做规划（#11）

- 日期：2026-12-17 20:02 CST
- 状态：**设计已获用户确认（2026-12-17）；按 issue #11 的《实施计划》评论分轮实施**
- 仓库：`/root/projects/me.noli/old-cantare/mptp_rpc`
- 分支与基线：`refactor/req-builder` @ `7f1c5113acb803b958ab6239cf6afe7cedbac419`
- 本轮范围：issue #11（客户端协议层插件子系统与自动策略）
- 明确不在本轮：issue #12（RPC typed 适配、`ClientPolicy` 直接替换、`ClientProxy` / `#[rpc]` 接入）
- 进度事实来源：[issue #11 实施计划评论](https://github.com/ljsnogard/mptp_rpc/issues/11#issuecomment-7806790241)

已读材料：

- `/root/projects/me.noli/old-cantare/AGENTS.md`
- `dev-notes/README.md`（issue 索引）与相关笔记
- issue #4（已定稿的取消、预算、singleflight 语义）、#11、#12 的正文与全部评论
- `crates/abs_mptp/src/client`、`spec`、`messaging`
- `crates/mptp_wire/src/headers_.rs`、`cookies`
- `crates/mptp_smux/src/client`
- `crates/mptp_client` 当前基线
- `crates/rpc_core_v1/src/client/policy.rs`（只作为边界核对）

## 0. 审阅须知

1. `648dcde`、`5977fb4`、`e11cbbe`、`119d879`、`44124fa` 是已回退尝试，**不作为设计前提，也不照搬其形状**。
2. issue #11 正文里的“先做出来再调整”与部分评论区描述的是历史实现，不是本轮现状；issue #13 已删除，不依赖它。
3. 当前 `crates/mptp_client` 是初版：`PluggableMptpClient` 还没有实现标准 `TrMptpClient`，插件 trait 仍以具体 `Headers<A>`、`Global` 和 `location` 为接口，旧入口是 `send_unary_async`。本轮要从需求重画。
4. **基础协议 trait 的改动已获用户确认**（2026-12-17）：D1 采用语义输入视图
   `HeaderKeyRef` / `HeaderValueRef` 统一 `add_header`；D2 采用
   `RequestReplayability`；D7 的结论见下文（`abs_art::TrClock` + elapsed 适配层）。
5. 文中的类型名/方法名除已确认项外仍可在实现时微调；本文是设计与迁移说明，进度与勾选
   以 issue #11 的实施计划评论为准。

## 1. 当前状态与 17:23 那轮目标复述

### 1.1 当前事实

- 低层 `MptpClient<C, B>` 只持有连接与 bump，不处理 cookie、credential 或重试。
- 标准客户端契约为 `abs_mptp::client::TrMptpClient`，调用者是：
  `request_roundtrip_async(prefix)` → `TrRoundtripSession` → `send_req_body_async` /
  `send_req_suffix_async` / `recv_resp_prefix_async` / 读取回复体或后缀。
- `TrMptpClient`、`TrRoundtripSession` **没有**操作能力参数、策略参数、专用 policy 入口或
  显式 elapsed 参数。
- 当前 `mptp_client` 的插件 trait 把 `Headers<A>` 写进接口，cookie/credential 的
  `Global`、`location: &str` 等形状无法表达“任意实现的标准头表 / 任意 cookie 目标”。
- 当前旧 `send_unary_async` 是另一套手工循环，不是标准客户端接口；它不应成为最终主 API。
- `rpc_core_v1::ClientPolicy`、`call_endpoint_typed_with_policy_async`、`ClientProxy`、
  `#[rpc]` 仍是 #12 的对象；本轮不接入它们。
- `rpc_core_v1/src/client/policy.rs` 仍 re-export 当前 `mptp_client::policy_` 中的协议策略
  类型；这是本轮保持工作区可编译时必须尊重的现状。

### 1.2 17:23 那轮目标复述

在 `7f1c511` 之上重做：

1. 独立 `mptp_client` 中提供 `TrMptpPluginsManager`（GAT）管理的 cookie / credential /
   attempt policy 子系统；所有槽位在类型上恒存在，各有默认无害实现。
2. `PluggableMptpClient` 实现标准 `TrMptpClient`，调用者只通过标准
   `request_roundtrip_async` / `TrRoundtripSession` 使用。
3. 插件在构造时装配，自动进入请求与响应路径：发送前 credential prepare + cookie attach；
   回复前缀到达时 cookie apply + credential observe；401 可恢复挑战由会话内部获取凭据、
   重建前缀、重放已捕获请求体并重试。
4. 上层 RPC / 业务代码不持有 policy、不自己处理 401。本轮只做协议层，RPC typed 与宏接入
   留给 #12。
5. 取消、预算、singleflight、不可重放、流式、suffix、旧会话释放、错误边界和 allocator
   归属必须明确并测试验证。

## 2. 需求清单

- **R1 标准客户端形状与无感接入**
  - 场景：普通调用者把 `PluggableMptpClient` 当作任意 `TrMptpClient` 使用，只调用标准
    `request_roundtrip_async`，然后驱动 `TrRoundtripSession`。
  - 不变量：不增加“必须先调用的策略循环”或专用操作入口；cookie/credential 在标准路径
    自动生效；`request_roundtrip_async` 的关联 `Roundtrip` / `RequestAsync` 类型不能要求
    调用者知道 policy。
  - 失败语义：首次发送前的插件准备失败返回客户端参数/插件错误；传输与协议失败返回底层
    错误；取消返回取消错误。

- **R2 插件管理器与恒存在槽位**
  - 场景：替换 cookie、credential、attempt policy 中任意一个子系统，或让子系统位于外部
    共享对象、拥有独立寿命、由远程代理提供。
  - 不变量：管理器通过 GAT 暴露槽位视图；槽位在类型上恒存在；没有挂载的子系统用默认无害
    实现；视图可以是借用、拥有句柄或远程代理，不要求与管理器同寿命；共享使用
    `mm_ptr::Shared` / `Weak`，不使用 `Arc`。
  - 失败语义：视图内部弱引用升级失败、远程代理不可用时，对应插件走无害降级；不 panic，
    不强迫其他槽位也失效。

- **R3 Cookie 子系统**
  - 场景：请求自动携带匹配的 `Cookie`，响应（包括 401/403/失败状态）自动应用
    `Set-Cookie`；cookie jar 可以内联、共享或由外部持有。
  - 不变量：插件只通过 `TrCookieRequest` / `TrHeaders` / `TrHeadersMut` 交互；无默认
    host 时不猜 host；已有显式 `Cookie` 不被覆盖或合并；`Weak` 失效时按无 cookie 子系统
    处理；目标对象由调用方选择 allocator，头表由自身管理存储；cookie 过期时间来自明确的
    单调时间源，而不是静默使用 `Duration::ZERO`。
  - 失败语义：目标构造或插件 I/O 失败按插件错误处理；单条非法 `Set-Cookie` 按现有协议
    语义忽略；无 host 时无法应用 `Set-Cookie` 不猜测 host。

- **R4 Credential 子系统**
  - 场景：请求前附加非 cookie 凭据；观察结构化认证挑战；在 singleflight 下获取/刷新凭据；
    认证挑战和凭据数据可由插件自己的 allocator 持有。
  - 不变量：credential 与 cookie 是两个独立子系统；通过 cookie 携带 token 时由 cookie
    子系统负责挂载；插件不自行重试、不嵌套登录；失败与取消可观察；singleflight 的通知
    与状态清理不依赖阻塞锁；取消一个等待者不应取消其他等待者，leader 取消的传播语义必须
    明确。
  - 失败语义：获取凭据失败、未配置、弱引用失效时，客户端不重试并返回当前响应（取消则返回
    取消）；凭据插件 prepare 错误则请求不发送并返回插件错误。

- **R5 Attempt policy 与安全重试**
  - 场景：收到回复前缀后，由策略基于观察与预算决定返回还是请求一次凭据恢复；默认策略
    识别 401 `MissingToken` / `InvalidToken`，不处理 403 / `InsufficientScope` / 未知挑战。
  - 不变量：策略只给动作，不自行重试；客户端核心统一管理最多一次认证恢复、预算、取消；
    非幂等 / 不可重放 / 流式 / 已发 suffix 的请求不得重放；策略不能绕过协议级硬限制；
    403 和非可恢复挑战永不触发登录重试。
  - 失败语义：策略选择不合法动作时按返回当前响应处理；第二次 401、预算耗尽、403、策略
    要求返回时，返回最后一次响应；获取凭据失败时返回当前 401 响应。

- **R6 标准路径中的自动管线**
  - 场景：调用者按标准顺序发送前缀、请求体、可选后缀，然后读回复前缀。
  - 不变量：发送前自动执行 credential prepare 与 cookie attach；回复前缀到达后（含非
    200）执行 cookie apply 与 credential observe；协议必需头由调用方/协议层最终决定，
    插件不能覆盖；每轮尝试都重新准备，不能复用上一轮已被污染的插件头。
  - 失败语义：准备失败不打开新请求；观察失败不假装成功；观察顺序、头优先级和最终快照
    在测试中确定。

- **R7 自动重试的会话机制与重放边界**
  - 场景：幂等可重放请求带请求体，首次收到 401 后获取凭据并自动重试。
  - 不变量：请求体在首次发送时被客户端捕获，重试时重建带新凭据/cookie 的前缀并重放同一
    份请求体；只在请求体完整发出且未发送 suffix 时重放；旧会话在新尝试前释放，且不等待
    旧回复体；调用者只看到最终回复前缀。
  - 失败语义：请求体捕获不完整、已发送 suffix、流式请求、非可重放声明均不重试；新尝试
    传输失败返回传输错误；凭据获取失败时保留并可返回当前响应。

- **R8 取消语义**
  - 场景：调用者在准备、发送体、等待回复、凭据获取、重试发送的任一阶段取消，或丢弃
    future。
  - 不变量：取消后不再开始新的尝试或发送新数据；所有 await 点都可被调用方取消；取消旧
    会话不会遗留阻塞服务端的未释放写端；singleflight 等待者可独立取消；leader 取消后
    等待者不会永久挂起。
  - 失败语义：取消返回客户端取消错误，不返回陈旧的 401 响应冒充成功。

- **R9 Allocator、所有权、泛型与生命周期**
  - 场景：调用者换用不同 allocator、共享/弱引用句柄、独立寿命子系统、不同头表和不同目标。
  - 不变量：只为真正拥有分配数据的类型增加 allocator 泛型，泛型放最后并提供文档；
    借用的视图、目标、观察、预算不增加无意义 allocator 参数；不要求 target 与 headers
    共享 allocator；不给头表额外传 allocator 或要求暴露内部 allocator；共享使用
    `mm_ptr::Shared` / `Weak`；默认提供 `Global` / `DefaultBump` 但不剥夺调用者选择能力。
  - 失败语义：allocator 选择错误是编译期约束错误；运行期弱引用失效走对应插件的无害降级。

- **R10 错误边界与 allocator**
  - 场景：传输/协议失败、cookie 插件失败、credential 插件失败、目标构造失败、取消、认证
    获取失败但返回当前响应。
  - 不变量：插件错误归插件所有，客户端错误归客户端所有；客户端不和插件共享 allocator；
    取消、传输和插件失败可区分；最终 401/403 与最终挑战信息不被普通错误吞掉。
  - 失败语义：文档明确哪些情况返回响应、哪些情况返回客户端错误、哪些情况保留原始错误
    作为 source。

- **R11 上层 RPC 无感与 #12 边界**
  - 场景：#12 之后 typed unary、`ClientProxy`、`#[rpc]` 和业务代码只使用客户端接口。
  - 不变量：插件管理器/子系统 trait 不依赖 RPC typed body codec、`RpcDataTypeInfo`、
    `MptpSession` RPC 适配或宏；本轮不实现这些适配；不保留旧 `ClientPolicy` 兼容 facade。
  - 失败语义：RPC typed 层的迁移由 #12 负责；本轮只预留协议层可用的能力声明与标准路径。

- **R12 验证与质量门槛**
  - 场景：单元、集成、不同 allocator、不同头表/目标、真实连接、取消与失败路径。
  - 不变量：测试覆盖真实调用路径，不只覆盖新造的适配类型；测试函数有中英双语文档注释；
    公开项有中文文档与可运行 doctest；通过 `cargo test`、`cargo check`、`cargo clippy`
    与 `format_use_imports.py --check`。
  - 失败语义：任一门槛失败不进入提交定稿。

- **R13 Cookie 时间来源**
  - 场景：自动管理带 `Max-Age` / 过期时间的 cookie，且标准 `TrMptpClient` 接口没有 elapsed
    参数。
  - 不变量：自动路径的时间来自宿主注入的单调时间源；同一共享 jar 的所有使用者使用同一
    时间基准；不使用系统挂钟，不静默禁用过期，不用 `Duration::ZERO` 掩盖问题。
  - 失败语义：没有时间源时默认 cookie 插件不能启用带过期时间的自动管理；按具体设计选择
    “构造时拒绝”或“仅安全降级到无 cookie 行为”，不悄悄把过期 cookie 当永久 cookie。

## 3. 设计要求 → 类型/接口映射表

| 编号 | 设计点 | 主要类型 / 接口 | 需求 |
| --- | --- | --- | --- |
| D1 | 基础头表契约：语义输入与统一 `add_header` | `TrHeaders`、`TrHeadersMut`、`HeaderKeyRef`、`HeaderValueRef` | R3、R4、R9 |
| D2 | 标准请求前缀的可重放声明 | `TrRequestPrefix::replayability`、`RequestReplayability` | R5、R7、R8 |
| D3 | 插件管理器与 GAT 槽位 | `TrMptpPluginsManager`、各插件 trait | R1、R2、R9 |
| D4 | 默认管理器与默认插件 | `MptpPlugins`、`NoCookies`、`NoCredentials`、`NoAttemptPolicy`、`MptpAuthAttemptPolicy` | R2、R5 |
| D5 | 请求元数据与 cookie 目标需求 | `MptpRequestMeta`、`MptpCookieTargetSpec`、`TrCookieRequest` | R3、R9 |
| D6 | cookie 插件契约与默认实现 | `TrMptpCookiesPlugin`、`MptpCookiePlugin` | R3、R9、R13 |
| D7 | cookie 时间来源（`abs_art` 时钟适配） | `abs_art::TrClock`、`TrMptpElapsedClock`、`MptpElapsedClock` | R3、R13 |
| D8 | credential 插件契约 | `TrMptpCredentialsPlugin`、`TrAuthChallenge` | R4、R9 |
| D9 | 默认 token 凭据、provider 与 singleflight | `TrMptpCredentialProvider`、`MptpTokenCredentialsPlugin` | R4、R8 |
| D10 | 尝试策略 | `TrMptpAttemptPolicyPlugin`、`MptpAttemptObservation`、`MptpAttemptBudget`、`MptpOutcomeClass`、`MptpAttemptAction` | R5、R8 |
| D11 | 客户端形状与 `TrMptpClient` 实现 | `PluggableMptpClient`、`PluggableRoundtrip`、`PluggableRequestAsync` | R1、R6 |
| D12 | 标准路径自动管线与头优先级 | 客户端内部请求模板、头表保护 | R3、R4、R6 |
| D13 | 自动重试、请求体捕获、旧会话释放 | 客户端会话内部状态、`CaptureReader`（内部） | R7、R8 |
| D14 | 错误类型与 allocator 边界 | `MptpClientError<A>`、各插件关联 `Error` | R10、R9 |
| D15 | 上层 RPC 消费方式与 #12 边界 | 标准 `TrMptpClient` 路径、未接入的 RPC 层 | R11 |
| D16 | 公开泛型、共享句柄与测试矩阵 | 上述类型的约束与测试夹具 | R2、R9、R12 |

## 4. 关键基础契约改动提案

> 这一节的两项改动是**实施前必须确认的公开 API 变更**。它们不放进 cookie/credential
> 插件内部做妥协。

### D1 基础头表契约：语义输入视图（用户确认）

- 设计/接口：把“存储表示”和“写入输入”分开。`TrHeaders` / `TrHeadersMut` 的查询、追加、
  替换、删除都接受协议级借用输入 `HeaderKeyRef` / `HeaderValueRef`；头表实现负责把输入
  映射为自己的 `Key` / `Val`，并使用内部 allocator 构造存储值。`add_header` 是唯一的
  追加接口，同时覆盖 `StdHeaderKey`、自定义数字键和自定义文本键。
- 对应需求：R3、R4、R9。
- 需求本质：头表实现最清楚自己的键值表示和 allocator；插件只应说明“写哪个键、写什么
  值”，不应先构造具体 `HeaderKey` / `HeaderVal`。标准键与非标准键应在同一个基础契约中
  表达，而不是额外加一套 `add_std_header`。
- 接口草案（用户确认，名称可在实现时微调）：

  ```rust
  // abs_mptp::spec

  /// 头键语义输入：标准数字键和自定义数字键都走 Num；文本键走 Text。
  pub enum HeaderKeyRef<'a> {
      Num(u16),
      Text(&'a str),
  }

  /// 头值语义输入；由头表实现编码并复制到自己的 allocator。
  pub enum HeaderValueRef<'a> {
      Num(u16),
      Text(&'a str),
      Obj { type_id: u32, data: &'a [u8] },
  }

  pub trait TrHeaders {
      type Key: TrNumOrStr<NumType: Copy + Into<StdHeaderKey>>;
      type Val: TrNumOrObj<NumType: Copy + Into<StdHeaderVal>>;

      /// 标准键与自定义键统一走语义键查询。
      fn try_get_headers(
          &self,
          key: HeaderKeyRef<'_>,
      ) -> Option<impl Iterator<Item = &Self::Val>>;

      fn try_get_std_headers(
          &self,
          key: StdHeaderKey,
      ) -> Option<impl Iterator<Item = &Self::Val>> {
          self.try_get_headers(HeaderKeyRef::Num(key.into()))
      }

      fn try_get_header(&self, key: HeaderKeyRef<'_>) -> Option<&Self::Val> { /* 第一个值 */ }
      fn len(&self) -> usize;
      fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)>;
  }

  pub trait TrHeadersMut: TrHeaders {
      type OwnedValues: IntoIterator<Item = Self::Val>;

      fn add_header(&mut self, key: HeaderKeyRef<'_>, value: HeaderValueRef<'_>);
      fn set_header(
          &mut self,
          key: HeaderKeyRef<'_>,
          value: HeaderValueRef<'_>,
      ) -> Option<Self::OwnedValues>;
      fn remove_header(&mut self, key: HeaderKeyRef<'_>) -> Option<Self::OwnedValues>;
  }
  ```

  提供 `From<StdHeaderKey>` / `From<&str>` / `From<u16>`（键）与 `From<StdHeaderVal>` /
  `From<u16>` / `From<&str>`（值）等便利转换；具体实现可保留 `Headers<A>` 的
  `add` / `add_text` / `set_num` 等 native 方法，但 trait 的语义写入口只有 `add_header`。

- 泛型/allocator/生命周期：`HeaderKeyRef` / `HeaderValueRef` 是借用、无 allocator 的
  值；`TrHeaders` 的关联 `Key` / `Val` 继续描述存储/读视图。`TrHeadersMut` 不增加
  allocator 参数，不要求暴露内部 allocator；头表实现自己克隆内部 allocator 构造存储值。
  插件 allocator、目标 allocator、头表 allocator 保持独立。
- 不变量与错误/取消语义：
  - `HeaderKeyRef::Num` 同时表达标准数字键与自定义数字键；`Text` 表达自定义文本键。
  - `HeaderValueRef::Text` 由头表实现按自己的表示编码（MPTP 标准实现编码为文本对象）；
    `Obj` 提供已编码的逻辑 `type_id` 与字节，由头表复制。
  - `add` 保留旧值并追加，`set` 替换全部旧值并返回旧值，`remove` 删除全部值并返回；
    写入为同步操作，无取消点。
  - `TrHeaders` 的 `try_get_std_headers` 可由语义查询默认实现；标准键或自定义键返回
    `None` 只能表示键不存在。
  - 旧的 `Entry` 关联类型与 caller-constructs-`Val` 的 factory 型 `try_add_header` 不再
    适合该模型，建议退役；若要保留唯一添加语义，另行定义返回冲突/布尔的语义版，而不是
    保留旧 factory 形状。`HeaderEntry` 如无公开使用可在清理轮移除。
- 为什么不采用其他形状：
  - **`StdHeaderWrite` + `add_std_header`**：只覆盖标准键、保留旧 `add_header` 的
    “调用方构造存储值”形状，是本轮讨论后撤回的方案。
  - **约束 `H: TrHeadersMut<Key = HeaderKey<B>, Val = HeaderVal<B>>` 并由插件接收 `B`**：
    技术上可用，但把插件接口绑定到具体 wire 键值表示和特定 allocator，排除其他标准头表
    实现，也把 allocator 传递进插件；本轮不采用。
  - **直接把 `Headers` / `HeaderVal` 写进插件签名**：硬编码具体实现。
  - **新增 `TrStdHeadersMut` 能力 trait**：把标准头写入拆成可缺失能力，不采用。
  - **沿用 `K: Into<Self::Key>, V: Into<Self::Val>`**：要求调用方构造存储键值，正是
    本次要纠正的接口位置。
- 迁移影响：
  - 仓库内当前只有 `mptp_wire::Headers<A>` 实现 `TrHeadersMut`；用现有
    `HeaderKey::from` / `HeaderKey::from_text` / `HeaderVal::from_u16` / `from_text` /
    `from_bytes` 实现语义方法。现有 native 方法保留给直接调用者。
  - `TrHeaders` 的 `try_get_headers<K: Borrow<Key>>` 收敛为语义键查询；相关调用点改为
    `HeaderKeyRef` 或 `try_get_std_header`。`Entry` / `try_add_header` 的 factory 形状
    按上文迁移。
  - `InMemCookiesJar::attach_cookie_header_async` / `apply_set_cookie_header_async` 仍应
    改为对 `H: TrHeadersMut` / `H: TrHeaders` 泛型；cookie 插件只传 `HeaderKeyRef` /
    `HeaderValueRef`，不再需要具体 `Headers` 或头表 allocator。
  - 外部实现 `TrHeadersMut` 的代码需按新输入契约实现；项目当前无外部稳定下游。

### D2 标准请求前缀的可重放声明

- 设计/接口：`TrRequestPrefix` 增加带默认实现的只读声明
  `replayability() -> RequestReplayability`；默认只把 `Head`、`View` 声明为
  `Replayable`，其余保守地声明为 `NonReplayable`。需要显式声明幂等 unary 的调用方
  在自己的请求前缀包装类型中覆盖该方法。
- 对应需求：R5、R7、R8。
- 需求本质：标准 `TrMptpClient` / `TrRoundtripSession` 没有操作能力参数，但自动认证恢复
  必须先知道该请求是否允许静态重放。不能为了传能力而增加一个专用操作入口。
- 接口草案（暂定）：

  ```rust
  // abs_mptp::messaging

  pub enum RequestReplayability {
      /// 幂等、非流式、无请求后缀的 unary；客户端仍会按运行期是否已发 suffix
      /// 以及请求体捕获是否完整做二次检查。
      Replayable,
      /// 不允许自动重放。
      NonReplayable,
  }

  pub trait TrRequestPrefix {
      fn method(&self) -> AccessMethod;
      fn location(&self) -> &str;

      /// 默认按方法保守推导；包装类型可以为已确认幂等的 unary 覆盖。
      fn replayability(&self) -> RequestReplayability {
          match self.method() {
              AccessMethod::Head | AccessMethod::View => RequestReplayability::Replayable,
              _ => RequestReplayability::NonReplayable,
          }
      }
  }
  ```

- 泛型/allocator/生命周期：无泛型、无 allocator、无所有权；只是一个纯声明。默认实现
  不增加现有实现者的编译负担；覆盖它只是重写默认方法。
- 不变量与错误/取消语义：
  - `Replayable` 是调用方保证“幂等、无请求后缀、非流式、请求体可捕获重放”的静态承诺；
    客户端仍检查请求体捕获、是否已发 suffix 与尝试预算。
  - `Pull`、`Push` 以及默认的 `Post` / `Call` / `Drop` 都是 `NonReplayable`。
  - 不把 `Drop` 默认当幂等；只有显式包装类型才能声明。
  - 此声明只影响认证恢复后的自动重放，不新增通用瞬态重试策略。
- 为什么不采用其他形状：
  - **新增 `request_roundtrip_with_capabilities_async` / 专用操作入口**：正是已回退的
    形状，且把 policy 形状带到上层。
  - **把能力加进 `TrMptpClient::request_roundtrip_async` 参数**：破坏所有现有
    `TrMptpClient` 实现与调用点，范围远超本轮。
  - **由 manager 或路径配置决定幂等性**：做不到按操作区分；RPC 的同一 `Call` 方法也可能
    有的幂等有的不幂等。
  - **只按方法默认、不给显式覆盖**：会导致 RPC typed 的幂等 unary 无法自动重试，或被迫
    用不安全的 `Call` 默认重试。
  - **新增独立 trait（如 `TrRetryableRequest`）再要求 manager 侧识别**：客户端实现拿到的
    仍是任意 `P: TrRequestPrefix`，无法在 trait 方法里额外调用未约束的 trait；最终仍要改
    基础契约或增加专用入口。
- 迁移影响：现有 `RequestPrefix<A>` 与自定义前缀默认按方法推导，不需要改实现；只有需要
  声明 `Call` 幂等 unary 的包装类型（#12 的 RPC 层）覆盖 `replayability`。

### D7 Cookie 时间来源（见下方 D7 详细设计）

- 标准 `TrMptpClient` 没有 elapsed 参数，而 `InMemCookiesJar` 需要调用方给出 elapsed。
  这是本轮必须显式解决的契约缺口，不能默默传 `Duration::ZERO`。
- 研究结论：`abs_art::TrClock` 是运行时时钟能力，`abs_art-mock_clock` 是可手动推进的
  测试实现；cookie jar 需要的是“自共享时间基点起的 `Duration`”。因此新增的是对象安全的
  elapsed 适配层 `TrMptpElapsedClock` 与具体适配器 `MptpElapsedClock<C: TrClock>`，
  不是第二套时钟能力。详见 D7。

## 5. 设计点详述

### D3 插件管理器与 GAT 槽位

- 设计/接口：`TrMptpPluginsManager` 保留 GAT 槽位形状，每次钩子通过 getter 取得短寿命
  视图。
- 对应需求：R1、R2、R9。
- 需求本质：用一个 manager 泛型参数组合任意数量子系统；子系统可以是内联字段的借用、
  拥有句柄或远程代理；新增子系统不改变客户端泛型参数。
- 接口草案（暂定）：

  ```rust
  pub trait TrMptpPluginsManager {
      type Cookies<'a>: TrMptpCookiesPlugin + 'a
      where
          Self: 'a;

      type Credentials<'a>: TrMptpCredentialsPlugin + 'a
      where
          Self: 'a;

      type AttemptPolicy<'a>: TrMptpAttemptPolicyPlugin + 'a
      where
          Self: 'a;

      fn cookies(&self) -> Self::Cookies<'_>;
      fn credentials(&self) -> Self::Credentials<'_>;
      fn attempt_policy(&self) -> Self::AttemptPolicy<'_>;
  }
  ```

- 泛型/allocator/生命周期：槽位类型由 GAT 的 `'a` 约束到 manager 借用；视图不要求是
  manager 内部字段的引用。`PluggableMptpClient<C, P, B>` 只泛型化 manager，不增加
  cookie/credential 泛型。manager 本身不新增 allocator 泛型；共享状态由具体视图/子系统
  自己持有 `Shared` / `Weak`。
- 不变量与错误/取消语义：
  - 管理器永远能返回一个视图；缺失的子系统用默认无害实现，不允许返回 `Option` 槽位。
  - **客户端只在单个钩子期间持有视图**：不为整个会话保存 GAT 视图，因而视图可以是
    短命借用或拥有句柄；需要跨重试保留的数据必须是插件自己拥有的 `Challenge`、目标对象
    （由客户端 allocator 持有）或 manager 内部状态。
  - 视图方法使用 `&self`；内部可变性由插件用协作式异步锁处理，不在持锁期间 await。
  - 为支持默认 manager 返回 `&T`，为三个插件 trait 提供 `&T` 的转发实现；该实现只
    转发方法，不构成“能力适配层”。是否需要为 `Shared<T>` / `Weak<T>` 提供额外转发实现
    留作实现期评估，当前不先加公开 impl。
  - 弱引用升级失败、远程代理不可用时，由具体子系统返回无害行为或对应错误；客户端不因为
    一个槽位失效而跳过另一个槽位。
- 为什么不采用其他形状：
  - 每个子系统一个客户端泛型参数（`Client<C, Cookies, Credentials, Retry, ...>`）：
    每加一个子系统都要改客户端类型与所有调用点。
  - 管理器强制内联持有字段：排除外部句柄、跨进程代理和不同寿命。
  - 使用 `Arc`：违反项目约束；用 `mm_ptr::Shared` / `Weak`。
  - 槽位用 `Option<T>`：类型上不再是恒存在，调用者还要处理缺失分支。
- 验证方式：
  - 默认 manager 返回借用视图；
  - 自定义 manager 返回拥有的共享句柄视图，且视图类型不借用 manager；
  - manager 只持有 `Weak`，目标对象被释放后请求仍成功但相关插件无效；
  - 同一 manager 的视图在多次钩子间不要求同一引用地址（验证客户端不保存视图）。

### D4 默认管理器与默认插件

- 设计/接口：`MptpPlugins<Cookies = NoCookies, Credentials = NoCredentials,
  AttemptPolicy = NoAttemptPolicy>` 按值持有三个槽位；默认 `empty()` 全为无害实现；
  需要认证恢复时显式装配 `MptpAuthAttemptPolicy`。
- 对应需求：R2、R5。
- 需求本质：提供一个常见组合的默认实现，同时让“未启用某能力”有安全、无副作用的行为。
- 接口草案（暂定）：

  ```rust
  pub struct MptpPlugins<
      Cookies = NoCookies,
      Credentials = NoCredentials,
      AttemptPolicy = NoAttemptPolicy,
  >
  where
      Cookies: TrMptpCookiesPlugin,
      Credentials: TrMptpCredentialsPlugin,
      AttemptPolicy: TrMptpAttemptPolicyPlugin,
  { /* private fields */ }

  impl MptpPlugins<NoCookies, NoCredentials, NoAttemptPolicy> {
      pub const fn empty() -> Self;
  }

  impl<Cookies, Credentials, AttemptPolicy> MptpPlugins<Cookies, Credentials, AttemptPolicy>
  where
      Cookies: TrMptpCookiesPlugin,
      Credentials: TrMptpCredentialsPlugin,
      AttemptPolicy: TrMptpAttemptPolicyPlugin,
  {
      pub const fn new(
          cookies: Cookies,
          credentials: Credentials,
          attempt_policy: AttemptPolicy,
      ) -> Self;
  }
  ```

- 泛型/allocator/生命周期：三个公开泛型参数都绑定到对应插件 trait，且各有默认值；没有
  未约束泛型。manager 按值持有槽位，因此槽位类型需要被构造；子系统内部可再持有
  `Shared` / `Weak`。槽位视图为 `&'a T`，通过 D3 的引用转发实现满足 trait。
- 不变量与错误/取消语义：
  - `NoCookies`：无目标、无头写入、无状态；`elapsed` 返回零但不影响无 cookie 行为。
  - `NoCredentials`：不挂头、不观察挑战、不获取凭据。
  - `NoAttemptPolicy`：分类/决策永远返回“返回当前响应”，不产生获取凭据动作。
  - `MptpAuthAttemptPolicy`：只在可恢复认证挑战上返回获取凭据动作，其他情况返回。
  - `empty()` 不会隐式启用登录/重试。认证自动恢复是装配选择，不是默认副作用。
- 为什么不采用其他形状：
  - 让默认 policy 自动登录：会在未配置凭据插件时产生不必要的 acquire 调用，且不符合
    “默认无害”。
  - 让 manager 自身成为共享对象：manager 的共享需要类型擦除或额外泛型；共享子系统状态
    已由具体插件持有 `Shared`/`Weak`，不必共享 manager。
  - 让所有 slot 类型必须 `Send + Sync + 'static`：会排除借用视图等合法形状；只在确实
    需要跨任务共享的插件实现内部使用共享句柄。
- 验证方式：
  - `MptpPlugins::empty()` 下标准请求不挂 cookie、不登录、不重试；
  - 显式装配 `MptpAuthAttemptPolicy` + 凭据插件后恢复一次；
  - 编译期测试默认类型参数与逐参数 trait 约束。

### D5 请求元数据与 cookie 目标需求

- 设计/接口：提供只读、借用的请求元数据视图 `MptpRequestMeta`；cookie 插件返回一个
  借用的目标配置 `MptpCookieTargetSpec`；客户端用调用方的 allocator 构造真正用于
  `TrCookieRequest` 的目标对象，再把它传给插件。
- 对应需求：R3、R9。
- 需求本质：目标对象（host/path/secure）要由调用方选择的 allocator 持有；插件自身的
  默认 host、jar 数据由它自己的 allocator 持有；插件方法和头表不被迫共享 allocator。
- 接口草案（暂定）：

  ```rust
  pub struct MptpRequestMeta<'a> {
      method_: AccessMethod,
      location_: &'a str,
  }

  impl<'a> MptpRequestMeta<'a> {
      pub const fn new(method: AccessMethod, location: &'a str) -> Self;
      pub const fn method(&self) -> AccessMethod;
      pub fn location(&self) -> &'a str;
  }

  /// cookie 目标配置：只借用插件自身的 host/secure 配置，不拥有分配。
  pub struct MptpCookieTargetSpec<'a> {
      host_: Option<&'a str>,
      secure_: bool,
  }

  impl<'a> MptpCookieTargetSpec<'a> {
      pub const fn new(host: Option<&'a str>, secure: bool) -> Self;
      pub const fn host(&self) -> Option<&'a str>;
      pub const fn secure(&self) -> bool;
  }
  ```

  客户端使用 `MptpRequestMeta::location` 作为 cookie path，用目标 spec 的 host/secure，
  以客户端自己的 `B` 构造 `mptp_wire::cookies::CookieRequestTarget<B>`（或任何满足
  `TrCookieRequest` 的实现）：
  - 目标对象由客户端（即插件调用方）选择 allocator；
  - 插件默认 host 仍在插件 allocator；
  - 请求头表仍由头表自身管理；
  - cookie 插件只看到 `&T where T: TrCookieRequest`，不看到目标的具体类型。

- 泛型/allocator/生命周期：两个结构都只有借用，无 allocator 泛型。`MptpCookieTargetSpec`
  的 `'a` 绑定插件视图；客户端必须在视图还存在时用 spec 构造目标并复制 host 到自己的
  allocator。真正的目标生命周期不依赖插件视图，之后可跨 await 保存。
- 不变量与错误/取消语义：
  - 插件返回 `Ok(None)` 表示本请求不使用 cookie 目标（例如无默认 host、弱 jar 失效）；
    返回 `Some(spec)` 后由客户端验证并构造目标。
  - 目标 path 固定使用请求的 canonical location；本轮不增加“插件自定义 path”的公开能力。
  - host 不合法、path 规范化失败时，客户端在建立会话前返回可见错误，不静默跳过；
    错误属于客户端构造目标失败，不伪装成传输成功。
  - 无默认 host 时不从 `location` 猜 authority，这是 #5/#7 已定的路径语义。
- 为什么不采用其他形状：
  - **插件返回 `CookieRequestTarget<Global>` 或具体 `CookieRequestTarget<A>`**：target
    的 allocator 被插件/Global 固定，违背“目标对象由调用方选择 allocator”，也把具体
    wire 类型放进接口。
  - **让插件返回 GAT `Target<'a, A>`**：为了一个可拥有的短命对象引入额外泛型和生命周期；
    多数目标不需要借用插件，且 `A` 可能未被使用。
  - **插件只返回 host 字符串再让客户端猜**：目标 secure/path 语义不完整；需要显式 spec。
  - **让头表暴露 allocator 给插件来构造目标**：违反约束且把两套所有权绑在一起。
- 验证方式：
  - 无 default host 返回 `None`，请求不挂 `Cookie`；
  - custom 插件返回 spec，客户端用不同 allocator 构造目标；
  - 非法 host 返回明确客户端错误，不打开会话；
  - 目标对象在插件视图释放后仍可用于 apply（由客户端拥有）。

### D6 Cookie 插件契约与默认实现

- 设计/接口：cookie 插件契约用 `TrHeaders` / `TrHeadersMut` 读写头表，用
  `TrCookieRequest` 接收目标；默认实现包装内存 jar 与 `Shared`/`Weak` 句柄。
- 对应需求：R3、R9、R13。
- 需求本质：插件应能在不知道头表实现、目标实现和 jar allocator 的情况下完成 attach/apply；
  自动路径要处理显式 Cookie 优先与弱引用降级。
- 阶段划分：本草案把 cookie 的“准备”阶段定义为 `cookie_target_spec` 解析目标加上客户端
  用自身 allocator 构造目标对象；随后才是 attach（写请求头）与 apply（消费回复头）。
  cookie 子系统没有额外的独立“写头 prepare”钩子，避免与 credential 的 prepare 职责
  混淆。
- 接口草案（暂定）：

  ```rust
  pub trait TrMptpCookiesPlugin {
      type Error: core::error::Error + 'static;

      /// 本插件当前使用的单调时间。客户端把它传给本次 attach/apply；
      /// 共享 jar 的多个插件必须返回同一时间基。
      fn elapsed(&self) -> core::time::Duration;

      /// 解析本次请求的 cookie 目标配置。无默认 host / 弱引用失效时返回 Ok(None)。
      fn cookie_target_spec(
          &self,
          request: &MptpRequestMeta<'_>,
      ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error>;

      /// 请求前缀写出前挂载 Cookie。已有显式 Cookie 时不覆盖/合并。
      fn attach_cookie_async<'f, H, T>(
          &'f self,
          target: &'f T,
          elapsed: core::time::Duration,
          headers: &'f mut H,
      ) -> impl abs_cancel::TrMayCancel<
              'f,
              MayCancelOutput = Result<(), Self::Error>,
          > + 'f
      where
          H: TrHeadersMut + ?Sized,
          T: TrCookieRequest + Send + Sync + ?Sized;

      /// 回复前缀到达后应用全部 Set-Cookie（包括 401/403 等非成功状态）。
      fn apply_set_cookie_async<'f, H, T>(
          &'f self,
          target: &'f T,
          elapsed: core::time::Duration,
          response_headers: &'f H,
      ) -> impl abs_cancel::TrMayCancel<
              'f,
              MayCancelOutput = Result<(), Self::Error>,
          > + 'f
      where
          H: TrHeaders + ?Sized,
          T: TrCookieRequest + Send + Sync + ?Sized;
  }
  ```

  默认 cookie 插件（暂定）：

  ```rust
  pub struct MptpCookiePlugin<JarAlloc = Global, A = Global>
  where
      JarAlloc: AllocatorClone + Send + Sync + 'static,
      A: AllocatorClone + Send + Sync + 'static,
  { /* jar Shared/Weak、默认 host String<A>、secure、时钟句柄 */ }

  impl<JarAlloc, A> MptpCookiePlugin<JarAlloc, A> {
      pub fn new(/* 强 jar 句柄、时钟、插件 allocator、默认 host、secure */) -> Self;
      pub fn from_weak(/* 弱 jar 句柄、时钟、插件 allocator、默认 host、secure */) -> Self;
  }
  ```

- 泛型/allocator/生命周期：
  - `JarAlloc` 是 `InMemCookiesJar` 内数据的所有者 allocator；`A` 是插件默认 host / 错误
    文本等自身数据的所有者 allocator，放最后。两者不要求相同。
  - `H` / `T` 由方法泛型提供，**不要求 target 与 headers 共用 A**；插件 trait 不出现
    `Headers` / `HeaderVal` 具体类型。
  - `elapsed` 的来源见 D7；`MptpCookiePlugin` 内部用 `Shared` / `Weak` 持有 jar。
  - `Weak` 升级失败时，`cookie_target_spec` 返回 `Ok(None)`，attach/apply 不做任何
    修改，不 panic；该降级只影响 cookie 子系统。
  - 默认 host 只作为插件配置保存，不从 location 解析 authority。
- 不变量与错误/取消语义：
  - attach 读取 `Cookie` 标准头：已有值就立即成功返回，不合并、不覆盖；没有则从 jar 取
    匹配快照，将结构化 `CookieHeader` 用插件自己的 allocator 编码后通过
    `TrHeadersMut::add_header(HeaderKeyRef::Num(Cookie), HeaderValueRef::Obj { ... })`
    写入，头表把字节复制到自己的存储。
  - apply 读取所有 `Set-Cookie` 标准头值，通过协议对象访问读取 `type_id`/`data`，并用
    jar 的 allocator 语义落库；单条无法解析或作用域校验失败按现有 cookie 语义忽略，
    不影响其他条目。`401` / `403` / 错误状态同样执行。
  - 目标无 host 时 jar 不猜测 host；attach 不挂 cookie，apply 无法确定作用域时明确失败/
    忽略，具体按 jar 的现有契约处理并在文档中写清。
  - 异步锁等待与取消：attach/apply 返回的 future 支持取消；在持锁期间不 await；取消后
    jar 状态保持一致。
  - 插件错误用关联 `Error` 自持，默认可使用 `MptpPluginError<A>`；头表不参与错误分配。
- 为什么不采用其他形状：
  - **插件接口直接写 `Headers<A>`**：排除其他头表实现，且把 allocator 绑定到接口。
  - **使用 `headers.allocator()` 或额外 allocator 参数**：违反约束。
  - **新增 `TrStdHeadersMut`**：是对基础契约的绕过，不采用。
  - **让 cookie 插件返回一个可写头值列表让客户端代挂**：会把头表表示泄漏给客户端并重复
    实现 attach 逻辑；也不能满足直接使用 `TrHeadersMut` 的要求。
  - **把 Secure/默认 host 放到客户端或 location**：会绕过插件配置且错误地解析 authority。
  - **把 target 写死成 `CookieRequestTarget<A>`**：不满足 `TrCookieRequest` 需求 trait
    的抽象目的。
- 验证方式：
  - 用具体 `Headers` 和自定义头表实现分别验证 attach/apply；
  - 不同 allocator 的插件 config / jar / target / header，编译与运行均成立；
  - 显式 `Cookie` 头保留；多值 `Set-Cookie` 全部处理；401/403 的 cookie 更新；
  - Weak jar 被外部释放后不挂 cookie、不修改请求头、请求仍正常；
  - 取消 attach/apply，验证取消返回和 jar 一致性。

### D7 Cookie 时间来源：abs_art 时钟与 elapsed 适配（用户确认）

- 研究结论：
  - `abs_art::TrClock::now()` 是运行时提供的单调时刻能力；`TrClock::Instant` 满足
    `Copy + Ord + Add<Duration> + Sub<Instant, Output=Duration> + 'static`。生产环境应使用
    `abs_art-tokio` / `abs_art-compio` / `abs_art-smol` 的运行时值。
  - `abs_art-mock_clock::ManualClock` 是可手动推进的测试实现，能通过
    `ManualClockApi::advance_by` 做确定性的 cookie 过期测试；它不是生产时钟。
  - cookie jar 的既有接口接收 `elapsed: Duration`，而不是绝对时刻。共享 jar 的多个
    cookie 插件还必须共享同一 elapsed 基点，否则 `Max-Age` 判定不一致。因此需要的是
    **elapsed 适配层**，不是第二套时钟能力。
- 设计/接口：
  - 保留 `abs_art::TrClock` 作为唯一时钟来源，不重新实现“时钟 trait”。
  - 新增对象安全的 `TrMptpElapsedClock`，它只回答“自共同基点起的经过时长”。
  - 新增 `MptpElapsedClock<C>` 适配器：构造时从 `C: abs_art::TrClock` 捕获基线，之后
    用 `now() - baseline` 产出 `Duration`。
  - 默认 `MptpCookiePlugin` 持有共享的 `TrMptpElapsedClock` 句柄；所有共享同一 jar 的
    cookie 插件必须拿到同一句柄。
- 对应需求：R3、R13。
- 需求本质：标准 `TrMptpClient` 路径没有 elapsed 参数，但 cookie 的 `Max-Age` / 过期
  判断必须使用宿主控制的时间；框架不能读系统挂钟，也不能自动传零。
- 接口草案（暂定）：

  ```rust
  /// 自共同基点起经过的单调时长；对象安全，用于共享/远程句柄。
  pub trait TrMptpElapsedClock {
      fn elapsed(&self) -> core::time::Duration;
  }

  /// 把 abs_art::TrClock 适配成 elapsed 视图，并在构造时捕获基线。
  pub struct MptpElapsedClock<C>
  where
      C: abs_art::TrClock,
  {
      clock_: C,
      start_: C::Instant,
  }

  impl<C> MptpElapsedClock<C>
  where
      C: abs_art::TrClock,
  {
      pub fn new(clock: C) -> Self;
  }

  impl<C> TrMptpElapsedClock for MptpElapsedClock<C>
  where
      C: abs_art::TrClock,
  {
      fn elapsed(&self) -> core::time::Duration {
          self.clock_.now() - self.start_
      }
  }
  ```

  `MptpCookiePlugin` 的构造接受该时间源的共享句柄；它实现 cookie 插件的 `elapsed`。
  客户端只调用插件的 `elapsed`，不直接依赖 clock trait；远程代理插件也可以提供自己的
  时间语义。

- 泛型/allocator/生命周期：
  - `MptpElapsedClock<C>` 只拥有 `C` 与一个 `Instant`，无额外分配、无 allocator 泛型。
  - 共享 cookie jar 的插件通过 `Shared` 共享同一个 elapsed 句柄；`Shared<dyn
    TrMptpElapsedClock, CoreAlloc>` 不增加 cookie 插件的额外泛型。
  - 生产时钟句柄通常来自一个运行时值；测试使用 `ManualClock`。同一 jar 的多个使用者
    必须共享同一句柄，否则过期判定不在同一时间基。
- 不变量与错误/取消语义：
  - `elapsed` 必须单调非递减；适配器保持这一性质。
  - 没有时间源时，不要静默使用 `Duration::ZERO`；默认 cookie 插件构造时必须提供 elapsed
    句柄。
  - 时间读取是同步操作，不引入取消点；attach/apply 仍受取消控制。
- 为什么不采用其他形状：
  - **重新定义 `TrClock`/`TrMptpClock` 作为第二套时钟**：与 `abs_art::TrClock` 重复，
    且丢失“与运行时计时器同源”的既有保证。
  - **固定传 `Duration::ZERO`**：`Max-Age` cookie 将永不按预期过期，不能接受。
  - **读系统时钟**：`no_std`、测试确定性、跨进程/远程插件模型都不允许。
  - **给 `TrMptpClient` 加 elapsed 参数**：破坏标准 trait，并让所有 MPTP 用户承担策略
    时间。
  - **在 manager 中放全局时间槽**：可行候选，但会让所有 manager 都必须回答时间；本草案
    由 cookie 子系统持有并共享 elapsed 适配器。
- 依赖与测试：
  - `mptp_client` 增加 `abs_art` 依赖（`no_std`）；dev-dependency 使用
    `abs_art-mock_clock`。
  - 用 `ManualClock` 构造 `MptpElapsedClock`，推进后验证 cookie 过期；同一 jar 的两个
    插件共享同一 elapsed 句柄得到一致结果；取消 attach/apply。
  - 不传时钟的构造/使用行为与文档一致，不静默永久化 cookie。

### D8 Credential 插件契约

- 设计/接口：credential 插件负责请求前附加自身凭据、观察响应挑战、获取/刷新凭据；
  挑战类型由插件持有，`prepare`/`acquire` 的错误类型由插件定义。
- 对应需求：R4、R9。
- 需求本质：credential 与 cookie 分离；非 cookie 凭据可扩展；挑战数据需要由插件自己的
  allocator 持有，并能被 attempt policy 借用分类；客户端不构造 `CredentialRequest`、不
  持有 challenge 的内部 allocator 类型。
- 接口草案（暂定）：

  ```rust
  pub trait TrMptpCredentialsPlugin {
      type Error: core::error::Error + 'static;

      /// 本插件产生的、拥有所有权的挑战视图。
      type Challenge: abs_mptp::auth::TrAuthChallenge + 'static;

      /// 当前凭据版本，用于 singleflight 的 epoch 判定。
      fn epoch(&self) -> u64;

      /// 请求前缀写出前附加本子系统自己的非 cookie 凭据。
      /// 已有显式 Authorization 等头时不覆盖。
      fn prepare_request_async<'f, H>(
          &'f self,
          request: &'f MptpRequestMeta<'_>,
          headers: &'f mut H,
      ) -> impl abs_cancel::TrMayCancel<
              'f,
              MayCancelOutput = Result<(), Self::Error>,
          > + 'f
      where
          H: TrHeadersMut + ?Sized;

      /// 观察回复状态与头；返回拥有的认证挑战或 None。
      /// 解码失败按“无挑战”处理，不产生重试。
      fn observe_response<H>(
          &self,
          request: &MptpRequestMeta<'_>,
          status: Status,
          headers: &H,
      ) -> Option<Self::Challenge>
      where
          H: TrHeaders + ?Sized;

      /// 根据挑战获取/刷新凭据。
      /// singleflight、并发合并与取消由实现负责。
      fn acquire_async<'f>(
          &'f self,
          challenge: &'f Self::Challenge,
          seen_epoch: u64,
      ) -> impl abs_cancel::TrMayCancel<
              'f,
              MayCancelOutput = Result<(), Self::Error>,
          > + 'f;
  }
  ```

- 泛型/allocator/生命周期：
  - trait 不固定 `Global`、`CoreAlloc` 或 `Alloc` 关联类型；`Challenge` 是插件拥有的关联
    类型，其分配由实现自行决定（默认 token 插件的 `Challenge = AuthChallenge<A>`）。
  - `prepare_request_async` 的头表 `H` 由方法泛型给出，不要求与挑战 allocator 相同。
  - `observe_response` 返回拥有所有权的挑战，不借用响应头；因此插件可以在响应前缀被消费
    后仍安全持有 challenge 直到 acquire 完成。
  - 客户端不构造 `CredentialRequest`，也不复制 challenge 到客户端 allocator；避免把插件
    数据的所有权强行交给客户端。
- 不变量与错误/取消语义：
  - prepare 只写缺失的凭据头，不能覆盖已有显式头；client 还会对调用方已有的对应头做保护。
  - observe 只产生挑战，不自己登录、不刷新、不重试；解析失败或未知挑战由策略处理。
  - acquire 只在客户端策略允许的 401 Missing/Invalid 且满足预算/重放条件后调用；插件内部
    的 singleflight 不自行开始新的客户端尝试。
  - 插件返回的 `Error` 必须 `'static`，客户端可以按“插件错误”边界持有/包装。
  - 弱引用或未配置时，插件可以返回“无挑战/无操作”，或者 acquire 返回自身错误；
    客户端按当前响应处理，不重试。
- 为什么不采用其他形状：
  - **trait 固定 `type Alloc` 并要求 mock 的 allocator**：若公开接口不产生需要调用者
    指定 allocator 的值，该关联类型没有实际用途；具体插件的 allocator 参数保留在实现类型
    上即可。
  - **固定 `CredentialRequest`/`CredentialError`（Global）**：把插件数据的所有权固定为
    Global，违背 allocator 选择；也会重复 #4 旧形状。
  - **让插件返回 `Option<&AuthChallenge>` 借用响应头**：响应前缀会在 apply/acquire 期间
    被消费或重试，借用无法跨 await；且会暴露具体挑战类型。
  - **让客户端解析 `Auth_Challenge` 再传给插件**：把 challenge 语义从 credential 子系统
    抽走，使 credential 无法自行选择挑战类型/协议；也容易让 challenge 落入客户端 allocator。
- 验证方式：
  - 自定义 credential 插件使用不同 `Challenge`/`Error` 类型、不同 allocator，准备自定义
    Authorization 头并观察自定义 challenge；
  - 现有 Authorization 不被覆盖；
  - 无挑战/非法挑战返回 None；
  - prepare/acquire 取消在 await 点生效；
  - 插件错误通过客户端错误边界可区分。

### D9 默认 token 凭据、Provider 与 Singleflight

- 设计/接口：提供一个默认的 token 凭据插件，它持有 token provider、插件自己的 allocator
  与 singleflight 状态；provider 只负责“用某个挑战执行登录”，不直接决定重试。
- 对应需求：R4、R8。
- 需求本质：默认 token 凭据需要共享 jar 上的登录协作与并发合并，但 provider 不一定和
  插件同寿命/同进程；singleflight 的状态必须可共享、可取消、不能阻塞锁。
- 接口草案（暂定）：

  ```rust
  pub trait TrMptpCredentialProvider {
      type Error: core::error::Error + 'static;

      /// 用给定认证挑战执行一次登录/刷新；不得自行触发认证重试循环。
      fn login_async<'f, C>(
          &'f self,
          challenge: &'f C,
      ) -> impl abs_cancel::TrMayCancel<
              'f,
              MayCancelOutput = Result<(), Self::Error>,
          > + 'f
      where
          C: abs_mptp::auth::TrAuthChallenge + ?Sized;
  }

  pub struct MptpTokenCredentialsPlugin<Provider, A = Global>
  where
      Provider: TrMptpCredentialProvider,
      A: AllocatorClone + Send + Sync + 'static,
  { /* provider Shared/Weak、challenge/error allocator A、singleflight 状态 */ }
  ```

- 泛型/allocator/生命周期：
  - `Provider` 是登录能力的具体类型，`A` 是插件挑战、错误文本等数据的 allocator，放最后。
    provider 自身的数据和 allocator 由 provider 类型决定，不要求与 A 相同。
  - provider 可以用 `Shared` / `Weak` 持有；插件共享给多个客户端时共享同一 singleflight
    状态。
  - singleflight 的等待通知使用 `mm_ptr::Shared` / `Weak`；不使用 `Arc`；状态锁为协作式
    异步锁。
- 不变量与错误/取消语义：
  - 单飞范围：**一个插件实例（一个逻辑认证域）**；不同认证域使用不同插件/manager。该
    范围沿用 #4 “以管理器实例为单位”的已定边界，多 realm 不在本轮扩展。
  - 每次尝试前读取 `epoch`；acquire 传入 `seen_epoch`。若 epoch 已推进则直接成功，不再
    重复登录。
  - leader 创建进行中轮次并调用 provider；成功才推进 epoch；失败/取消不推进。
  - follower 等待通知；follower 自己的取消只退出等待，不取消 leader；leader 取消或 future
    被丢弃时必须清理轮次并唤醒等待者，不能将等待者永久挂起。若 leader 取消，等待者得到
    取消/失败结果，后续新请求可重新成为 leader。
  - 获取/刷新失败由客户端返回当前响应；插件的错误细节保留在插件错误/日志路径，不把
    “登录失败”误当作成功重试。
  - provider 必须使用不启用 credential 恢复的独立客户端（通常共享 cookie jar）执行登录，
    避免递归进入同一插件；这不是客户端 bypass flag，而是 provider 的装配约束。
- 为什么不采用其他形状：
  - **把 `AuthManager` 的实现形状直接搬过来并固定 `Global`**：错误/请求分配被 Global
    固定，且容易把旧策略类型带回来。
  - **每个操作各自登录，不做 singleflight**：并发 401 会重复登录，违反 #4 已定语义。
  - **在插件里用阻塞锁**：会阻塞运行时，违背协作式异步锁约束。
  - **把 provider 和插件合成一个 trait**：provider 应可共享/远程；插件还要处理挑战、
    epoch、singleflight 与错误边界，合并会让每个 provider 重复实现这些。
- 验证方式：
  - 并发请求同一致挑战只触发一次 provider 登录；其余等待后成功；
  - follower 取消不影响 leader 与其他 follower；
  - leader 取消/丢弃后等待者退出且下一请求可重新登录；
  - 登录失败不推进 epoch、不重试；登录成功后 epoch 推进，后续可跳过重复登录；
  - provider 弱引用失效/未配置时返回当前响应，不 panic。

### D10 Attempt Policy、预算与安全规则

- 设计/接口：attempt policy 由 `classify` 和 `decide` 两步组成，输入是响应观察与尝试
  预算，输出是返回或获取凭据后重试；客户端核心执行动作并强制安全上限。
- 对应需求：R5、R8。
- 需求本质：策略可替换，但“哪些挑战可重试、不可重放/流式/suffix 不重试、最多一次认证
  恢复”是客户端协议层不变量，不能依赖策略自觉。
- 接口草案（暂定）：

  ```rust
  pub struct MptpAttemptObservation<'a, C>
  where
      C: abs_mptp::auth::TrAuthChallenge + ?Sized,
  {
      status_: Status,
      challenge_: Option<&'a C>,
  }

  pub struct MptpAttemptBudget {
      max_attempts_: u32,
      attempts_made_: u32,
      auth_recovery_allowed_: bool,
      auth_recovery_used_: bool,
  }

  pub enum MptpOutcomeClass {
      Success,
      AuthChallenge { error: AuthChallengeError },
      Forbidden { error: Option<AuthChallengeError> },
      TransientFailure,
      BusinessError,
      Other,
  }

  pub enum MptpAttemptAction {
      Return,
      AcquireCredentialThenRetry,
  }

  pub trait TrMptpAttemptPolicyPlugin {
      fn classify<C>(
          &self,
          observation: &MptpAttemptObservation<'_, C>,
      ) -> MptpOutcomeClass
      where
          C: abs_mptp::auth::TrAuthChallenge + ?Sized;

      fn decide(
          &self,
          class: &MptpOutcomeClass,
          budget: &MptpAttemptBudget,
      ) -> MptpAttemptAction;
  }
  ```

- 泛型/allocator/生命周期：观察结构借用插件拥有的 challenge，不复制、不分配；策略 trait
  没有 allocator 泛型、没有错误类型（分类/决策同步且不失败）。预算类型只有计数和布尔值。
- 不变量与错误/取消语义：
  - 默认分类：200 且无失败 → Success；401 且 challenge 为 Missing/Invalid →
    AuthChallenge；401 无 challenge 或其他挑战 → BusinessError/Forbidden；403 →
    Forbidden；5xx → TransientFailure；其他 → BusinessError/Other。
  - 默认决策：只在 AuthChallenge(Missing/Invalid)、`auth_recovery_allowed` 为真、
    `auth_recovery_used` 为假且有尝试额度时返回 Acquire；其余 Return。
  - **客户端硬限制**（策略不能绕过）：
    1. 只有 401 且挑战为 `MissingToken` / `InvalidToken` 才可 acquire；
    2. 403、`InsufficientScope`、`Unknown` 任何时候不 acquire/不重试；
    3. 非 `RequestReplayability::Replayable` 不重试；
    4. 流式（Pull/Push 或声明为 streaming）不重试；
    5. 已经发送过请求 suffix 不重试；
    6. 请求体未完整捕获/未完整发送不重试；
    7. 最多两次尝试（首次 + 一次认证恢复），不可嵌套；
    8. 策略返回 acquire 但不满足上述条件时，客户端返回当前响应。
  - 预算由客户端统一扣减，`MptpAttemptBudget` 只是只读快照；尝试失败、取消、预算耗尽
    的语义不依赖策略自报。
  - 不引入瞬态重试（5xx、传输失败）；v1 只处理认证恢复。
- 为什么不采用其他形状：
  - **尝试策略直接控制循环/递归登录**：会有嵌套重试、预算和取消失控风险，违反 #4 已定。
  - **让策略决定 403 是否重试**：403 的协议语义是权限不足，登录无意义；必须作为协议级
    不变量由客户端兜底。
  - **把策略绑定到具体 `AuthChallenge` 类型**：策略只需要借用 `TrAuthChallenge` 视图；
    具体 challenge 的 allocator 属于 credential 插件。
  - **固定 `AttemptPlan` 包含瞬态重试字段**：当前无瞬态重试需求，增加未用字段会形成额外
    公开契约。
- 验证方式：
  - 默认分类/决策对 200/401 Missing/401 Invalid/401 Unknown/403/5xx 的表驱动测试；
  - 自定义策略返回 acquire 时，客户端在非幂等、已发 suffix、流式、body 未捕获、第二次
    401 等情况下仍拒绝；
  - 策略返回 Return 时不重试；
  - 预算耗尽、403、acquire 失败返回当前响应，不再次调用策略/不继续循环。

### D11 PluggableMptpClient 形状与 TrMptpClient 实现

- 设计/接口：`PluggableMptpClient<C, P, B = DefaultBump>` 组合低层 `MptpClient<C,B>`
  与 manager；实现 `abs_mptp::client::TrMptpClient`；标准路径是唯一公开操作入口。
- 对应需求：R1、R6。
- 需求本质：调用者应像使用其他 `TrMptpClient` 一样使用它，不需要 policy 类型、专用方法
  或自行处理 401；重试/观察在会话内部发生。
- 接口草案（暂定）：

  ```rust
  pub struct PluggableMptpClient<C, P, B = DefaultBump>
  where
      C: mptp_smux::client::config::TrConfig<B>,
      B: TrBumpListAlloc + AllocatorClone + Send + Sync,
      P: TrMptpPluginsManager,
  { /* low-level client + manager */ }

  impl<C, P, B> PluggableMptpClient<C, P, B>
  where
      C: mptp_smux::client::config::TrConfig<B>,
      B: TrBumpListAlloc + AllocatorClone + Send + Sync,
      P: TrMptpPluginsManager,
  {
      pub fn new(client: MptpClient<C, B>, plugins: P) -> Self;
  }

  impl<C, P, B> TrMptpClient for PluggableMptpClient<C, P, B>
  where
      C: mptp_smux::client::config::TrConfig<B>,
      B: TrBumpListAlloc + AllocatorClone + Send + Sync,
      P: TrMptpPluginsManager,
  {
      type Config = C;
      type Err = MptpClientError<B>;

      type Roundtrip<'f, R> = PluggableRoundtrip<'f, C, P, B>
      where
          R: 'f + TrRequestPrefix,
          Self: 'f;

      type RequestAsync<'f, R> = PluggableRequestAsync<'f, C, P, B>
      where
          R: 'f + TrRequestPrefix,
          Self: 'f;

      fn request_roundtrip_async<'f, R>(
          &'f self,
          prefix: R,
      ) -> Self::RequestAsync<'f, R>
      where
          R: 'f + TrRequestPrefix;
  }
  ```

  `PluggableRoundtrip` / `PluggableRequestAsync` 是 trait 关联类型所需的公开类型，字段与
  构造入口私有；普通调用者只通过标准 trait 使用，不直接命名它们。请求前缀泛型 `R` 在
  关联类型右侧被快照掉，不进入会话保存。

- 泛型/allocator/生命周期：
  - `C` 是连接/配置契约；`P` 是唯一插件系统泛型；`B` 是底层 bump allocator 与请求快照/
    请求体捕获/客户端错误包装的 allocator，放最后并默认 `DefaultBump`。`B` 是有实际
    所有权的泛型，不是无约束装饰。
  - client 按值持有 manager；槽位共享通过插件内部的 `Shared` / `Weak`，不共享 manager
    本身。
  - 不实现 `Deref` 暴露低层 `MptpClient`，也不增加 `client()` 逃生口作为主路径；需要
    策略无关行为时调用者直接使用 `MptpClient`。
- 不变量与错误/取消语义：
  - `request_roundtrip_async` 先同步快照请求前缀，再返回 future；快照后原请求前缀类型
    `R` 不进入会话。
  - 会话内部完成初始尝试、回复观察、按策略重试；最终只向调用者交出最终回复前缀。
  - 标准 trait 的 `Roundtrip` / `RequestAsync` future 支持 `TrMayCancel`；所有内部
    await 点均可取消。
  - 移除旧 `send_unary_async` / `MptpUnaryRequest` / `MptpCallOutcome` 主 API；它们不再
    作为本客户端的操作入口（迁移测试需求见 D15）。
- 为什么不采用其他形状：
  - **保留旧 `send_unary_async` 作为主 API**：不是标准客户端形状，上层仍需理解 policy。
  - **增加 `request_roundtrip_with_capabilities_async`**：已回退的自定义操作入口；应通过
    D2 的请求前缀声明，而不是改入口。
  - **客户端实现 `Deref<Target=MptpClient>`**：会让调用者误以为低层方法自动经过插件。
  - **客户端参数包含 Cookie/Credential/Policy 三个泛型**：子系统扩展性被破坏。
- 验证方式：
  - `fn use_client<C: TrMptpClient>(client: &C)` 泛型函数直接接受 `PluggableMptpClient`；
  - 只调用标准 trait 方法完成 401 登录重试；
  - 类型不再暴露旧操作 API；
  - 关联 `Roundtrip` / `RequestAsync` 不要求调用者写出 manager 内部视图类型。

### D12 标准路径自动管线与头优先级

- 设计/接口：客户端在每次尝试前把任意 `R: TrRequestPrefix` 快照为客户端拥有的请求模板
  （method、location、头表、replayability），然后在工作副本上运行插件准备；回复前缀到达
  后运行观察。
- 对应需求：R3、R4、R6。
- 需求本质：插件必须能改头但不能污染下一轮尝试，也不能覆盖调用方已设置的协议头；标准
  头表具体类型不能在插件接口中出现。
- 接口草案（内部；不新增公开方法）：

  ```text
  request_roundtrip_async(prefix):
      snapshot method/location/headers/replayability into owned template (client B)

  attempt:
      working_headers = copy(template.headers)   // B allocated; preserve None if absent
      credentials = manager.credentials()
      credentials.prepare_request_async(&meta, &mut working_headers).await?
      cookies = manager.cookies()
      target_spec = cookies.cookie_target_spec(&meta)?
      target = build TrCookieRequest with client B from target_spec + meta.location
      cookies.attach_cookie_async(&target, cookies.elapsed(), &mut working_headers).await?
      restore protected base headers (protocol headers; existing Cookie/Authorization)
      low_level.request_roundtrip_async(owned_prefix).await -> inner session
  ```

- 泛型/allocator/生命周期：
  - 请求模板、工作头表、捕获的请求体和目标对象都由客户端 `B` 持有；插件默认 host、jar、
    错误文本和 challenge 使用各自插件 allocator。
  - 插件 trait 方法接收的 `H` 是工作头表（实现 `TrHeadersMut`）；接口不出现
    `Headers<B>`。
  - 每轮从不可变模板复制一份工作头表，不能修改模板；这样重试时不会累积插件头。
  - 插件视图只在当前钩子期间持有，不跨 await 保存；目标对象是客户端拥有的，因此可以
    保存在会话中供回复 apply 使用。
- 不变量与错误/取消语义：
  - **顺序**：每个尝试先 credential prepare，再 cookie target/attach；回复前缀到达后先
    cookie apply，再 credential observe，然后策略分类/决策。
  - **头优先级**：`Body_Size` / `Body_Transfer` / `Body_Type` / `Data_Type_Id` / `Accept`
    等协议编码头由调用方/协议层最终决定；客户端保留模板中的值并恢复插件修改，缺省时删除
    插件私自添加的协议头。已有 `Cookie` / `Authorization` 以调用方为准；插件仅允许在缺失
    时补齐。该规则对自定义插件同样生效，不能依赖插件自觉。
  - **头表空态**：模板头表为 `None` 且插件没有写入时，发送时保持 `None`，不强行变成空
    map；有插件写入时才创建头表。
  - **无响应头**：低层回复前缀没有头表时，不调用依赖头的 cookie apply / credential
    observe；策略仍得到状态与“无 challenge”。
  - **插件调用失败**：prepare/target/attach 失败在打开会话前返回插件/客户端错误；
    cookie apply 失败返回错误并阻止重试（避免认证状态不一致）；credential observe 是
    infallible，解码失败按无 challenge。
  - **取消**：每个 await 传递调用方取消；取消后不回滚已完成请求（由传输层关闭）。
- 为什么不采用其他形状：
  - **直接修改调用方的请求前缀**：会污染重试模板，且通用 `TrRequestPrefix` 没有可变头表
    契约；快照是必要的实现策略。
  - **插件直接写 `Headers`**：硬编码具体实现。
  - **在插件接口提供 overrides/meta 结构复用**：会变成参数包装层和额外能力层。
  - **先发请求再补 cookie/credential**：违反协议前缀必须在体之前完整写出的事实。
  - **把 observe 放在调用者读取体之后**：不能覆盖 401 短路与挑战尽早处理；观察必须在回复
    前缀路径。
- 验证方式：
  - 两个尝试之间模板头表不累积，重复 cookie/Authorization 不出现；
  - 自定义插件尝试覆盖协议头时，最终线上前缀仍由调用方决定；
  - 已有 Cookie/Authorization 保留；
  - 头表为 `None` 的请求在无插件写入时保持原线上形状；
  - 回复无头、401/403/500、多值 Set-Cookie 的观察顺序与结果。

### D13 自动重试、请求体捕获与旧会话释放

- 设计/接口：会话包装器在首次 `send_req_body_async` 时捕获请求体；在
  `recv_resp_prefix_async` 内执行策略、获取凭据、重建会话并重放；请求体捕获和重试状态
  都是私有内部状态。
- 对应需求：R7、R8。
- 需求本质：标准 `TrRoundtripSession` 只给调用者一次请求体读源和一次回复前缀读入口；
  自动重试必须在不改变调用者看到的标准流程的前提下捕获并重放，同时正确处理 suffix、
  流式、取消与回复体。
- 接口行为草案（无新公开入口）：

  ```text
  session state:
      inner: low-level MptpSession (current attempt)
      template: owned method/location/headers/replayability
      body_declared, body_captured, body_sent
      suffix_started
      attempts_made, auth_recovery_used
      current_target (owned cookie target, if any)
      seen_epoch

  send_req_body_async(body):
      if capture enabled (Replayable and body declared):
          wrap body with internal capturing reader; delegate to inner
          record captured bytes; mark sent on success

  send_req_suffix_async(suffix):
      mark suffix_started before delegating (even if first write is cancelled)
      drop capture buffer; no further retry

  recv_resp_prefix_async():
      prefix = inner.recv_resp_prefix_async().await
      cookie.apply.response(prefix.headers)         // including 401/403/500
      challenge = credentials.observe(status, headers)
      classify/decide
      if retry accepted and safe:
          acquire credential (while keeping old session)
          if acquire fails: return current response + old session
          if cancelled: return cancelled
          drop old session (closes its request write/read halves)
          build new attempt prefix with fresh plugins
          open new inner session
          replay captured body (if any) via internal send_req_body_async
          loop to receive next prefix
      else:
          return current prefix + current session
  ```

- 泛型/allocator/生命周期：
  - 捕获缓冲区使用客户端 `B`；请求模板、工作头表与目标对象也使用 `B`。请求体读源由调用
    者借用，捕获适配器只在一次 body send 调用内存在，不作为公开类型。
  - 旧 low-level session 的请求前缀类型是客户端拥有的具体 wire 前缀；调用者的原始 `R`
    不进入会话。
  - 插件 challenge 由插件持有；策略只借用；应用层不保存 challenge 跨重试轮次。
- 不变量与错误/取消语义：
  - 仅在 `RequestReplayability::Replayable`、非流式、未发 suffix、请求体完整捕获且已经
    完整发出时重试；首次发送前失败、body 读失败/截断时不重试。
  - 重试时重新执行 credential prepare 与 cookie attach，并重新构造 wire 前缀；不复用
    上一轮已写出的前缀或旧 challenge。
  - 只有获取凭据成功后才丢弃旧会话；**获取凭据失败必须保留旧会话与旧响应前缀**，让调用者
    仍可按标准接口读取当前 401 的回复体/后缀（如果存在）。获取凭据取消则返回取消错误，
    不返回旧 401 冒充成功。
  - 旧会话释放时关闭其请求写端和接收端，不等待/不排空旧回复体；这样 401 短路场景下旧
    子流不会阻塞服务端接受新的尝试。释放发生在获取凭据成功之后、建立新会话之前。
  - suffix 一旦开始发送就永久禁止重试，即使服务器在该 suffix 完成前返回 401；suffix 数据
    不捕获、不重放。
  - 流式 Pull/Push 不重试；它们仍执行 cookie attach/apply 与 credential observe。
  - 请求体捕获没有公开大小上限的候选见“待确认”；默认定性约束是只对声明可重放的请求捕获，
    且不捕获已发 suffix 后的数据。
- 为什么不采用其他形状：
  - **重试时让调用者重新调用 `send_req_body_async`**：调用者已经消费了读源，标准 trait
    不允许会话回到发体之前；且上层不应知道发生了重试。
  - **缓存整个 body 再发送**：改变原发送时序、对不可重放/流式体增加无谓缓冲；捕获已发送
    字节更贴近“重放同一请求”。
  - **在第一次 401 前就丢弃旧会话**：若凭据获取失败就无法返回当前 401 的回复体，违反
    “失败保留当前响应”。
  - **读取/排空旧回复体后再重试**：不可重放/流式响应可能无限或需要调用者消费；会阻塞
    重试并引入额外延迟。
  - **把 suffix 当成可重放数据**：suffix 可能是无限流，且已发出就不能重复；必须永久禁止。
- 验证方式：
  - 真实连接下带 body 的幂等请求 401 后自动重试，服务端两次收到相同完整 body；
  - 非幂等 / Pull / Push / 已发 suffix 的 401 不重试；
  - 获取凭据失败时，调用者仍能读取当前 401 的回复体；取消时不能返回 401；
  - 401 短路 + 旧会话未读回复体时，服务端能接受重试的新会话；
  - 请求体读源在首次发送时产生只读一次/不可重复的数据，重试仍能成功；
  - 第二次 401 不再重试；
  - 取消在 acquire、重建前缀、重放 body 的每个点都阻止再次发送。

### D14 错误类型与 allocator 边界

- 设计/接口：插件拥有自己的错误类型（关联 `Error`），客户端提供统一的
  `MptpClientError<A>`；客户端用自身 allocator 把插件错误装箱/包装为错误边界，保留插件
  错误的内部 allocator。
- 对应需求：R10、R9。
- 需求本质：不同插件可有不同 allocator 和错误细节；客户端不能为了统一错误类型强迫所有
  插件使用同一 allocator，也不能把插件的错误文本改成客户端 allocator 的文本而丢失所有权
  语义。
- 接口草案（暂定）：

  ```rust
  pub enum MptpClientError<A: Allocator = Global> {
      Transport(mptp_smux::ClientError),
      CookiePlugin(Box<dyn core::error::Error + 'static, A>),
      CredentialPlugin(Box<dyn core::error::Error + 'static, A>),
      InvalidCookieTarget(/* 由客户端 A 拥有的说明，或结构化原因 */),
      Cancelled,
  }
  ```

  - 默认插件可共用 `MptpPluginError<A = Global>`：
    `Unavailable` / `Failed(String<A>)` / `Cancelled`。
  - 插件关联 `Error` 必须 `'static`；客户端把具体错误装箱到自己的 A。
  - `InvalidCookieTarget` 的细节由客户端 allocator 持有，不嵌入带有其他 allocator 的
    具体协议错误值；如果实现选择结构化原因，必须说明其所有权。
- 泛型/allocator/生命周期：
  - 插件错误文本/数据由插件自己的 A 持有；客户端的 `Box` 只是把错误对象本身放入客户端
    allocator 的存储，不复制/改写其内部文本。两者所有权分离。
  - 低层 `ClientError` 作为外来源保留，客户端不把其内部文本重新分配到 B；它的来源和
    细节由该错误类型本身负责。
  - `MptpClientError<A>` 的 A 仅用于客户端拥有的错误包装/客户端生成细节，放最后并提供
    `Global` 默认。
- 不变量与错误/取消语义：
  - 首次发送前（目标构造、prepare、attach）失败：返回 `MptpClientError`，不打开会话/
    不发送请求。
  - cookie apply 失败：返回客户端 cookie 插件错误，不继续获取凭据/重试。
  - credential observe 解析失败：不变成错误，返回无 challenge；这避免挑战格式错误阻断
    原本成功的响应。
  - credential acquire 失败（非取消）：不返回错误，保留当前实际响应（通常是 401）；
    这是 #4 的“失败保留当前响应”语义。取消返回 `Cancelled`。
  - 传输/协议失败：返回底层错误；失败后不再尝试认证恢复（本轮不重试传输失败）。
  - 第二次 401、预算耗尽、403、策略返回：正常返回最后一次回复前缀/响应，不把 401/403
    改写成错误。
  - 取消：返回 `Cancelled`；不把取消包装成插件的通用失败，也不返回旧响应。
  - 错误类型实现 `Debug` / `Display` / `core::error::Error`；能给出 source 的错误保留
    source。
- 为什么不采用其他形状：
  - **固定一个 `MptpPluginError`（Global 文本）+ 所有插件共用**：会让插件错误文本落入
    Global，违背 allocator 选择；也不能容纳插件不同的错误类型。
  - **客户端把所有插件错误文本复制到 B**：简单但丢失插件错误类型/source，且增加一次
    分配；不是必须的。
  - **把所有错误变成 unit 枚举**：无法保留诊断上下文，测试难以区分失败来源。
  - **插件错误直接成为 `TrMptpClient::Err` 的联合类型**：需要客户端/manager 泛型化多个
    错误类型，并让 `TrMptpClient` 类型变成错误类型的泛型函数，形状过重。
- 验证方式：
  - 自定义插件使用不同 allocator/错误类型，客户端错误可显示并保留 source；
  - 插件错误内部 allocator 不被客户端 Box 的 allocator 替换；
  - acquire 失败返回 401 响应而 cookie apply 失败返回插件错误；
  - 取消/传输/插件错误可区分；
  - 错误类型 `Display`/`Debug`/Error 实现。

### D15 上层 RPC 消费方式与 #12 边界

- 设计/接口：本轮只交付协议层客户端；#12 之后 typed unary / `ClientProxy` / `#[rpc]`
  直接使用 `TrMptpClient`，不再持有 `ClientPolicy` 或自行处理 401。
- 对应需求：R11。
- 需求本质：插件接口只依赖协议/需求 trait，不能出现 RPC body codec、`RpcDataTypeInfo`、
  `MptpSession` RPC 适配或宏生成代码；但协议层必须留下足够的操作语义声明给 #12。
- 接口草案：
  - `PluggableMptpClient` 通过标准 `TrMptpClient` 暴露；#12 使用 `PluggableMptpClient`
    替换 `MptpClient`，typed 请求前缀包装实现 D2 的 `replayability` 声明；
  - typed unary 返回最终 `RpcResult` 时，401 恢复、cookie 更新、挑战观察都在协议层会话
    内完成；RPC 层只负责 body codec、类型头、错误映射和需要保留的最终 challenge 诊断；
  - 不在本轮修改 `rpc_core_v1/src/client`、`ClientProxy` 或 `rpc_svc_macro`。
- 泛型/allocator/生命周期：协议层不依赖 RPC typed 类型，因此没有跨层 allocator 绑定；
  #12 决定 typed 前缀包装的 allocator 与生命周期，但只能实现 `TrRequestPrefix` 并通过
  标准接口进入。
- 不变量与错误/取消语义：
  - 业务代码和宏生成代码不持有 policy；不新增手动“策略循环”；
  - 需要认证恢复的 typed unary 必须能通过请求前缀包装声明幂等/无 suffix 语义，否则默认
    走安全不重试；
  - 最终 401/403 及其 `Auth_Challenge` 头仍在响应前缀中，RPC 层如需保留诊断可读取；
  - #12 删除旧策略面时不得保留 facade；本轮只为编译现状保留旧协议策略类型，见下。
- 为什么不采用其他形状：
  - **在插件 trait 中出现 RPC body 类型/`MptpSession`**：破坏层次，mptp_client 将反向依赖
    RPC。
  - **让 RPC typed 入口继续传 `OperationCapabilities`/`ClientPolicy`**：上层仍持有 policy，
    无法无感。
  - **本轮顺手删除 `ClientPolicy`**：用户明确将其归入 #12；会使本轮改动和验收失焦。
- 验证方式：
  - 编译期/结构检查：mptp_client 的插件模块不 import `rpc_core_v1`、`rpc_svc_macro`、
    `RpcDataTypeInfo`、`TrBodyCodec`；
  - 真实连接测试只经标准 `TrMptpClient`；
  - #12 后续只需包装前缀、接入 typed 调用和删除旧策略面，不需要再改插件 trait。

### D16 公开泛型、共享句柄与测试矩阵

- 设计/接口：本轮新增/修改的公开泛型逐项给约束和理由；共享状态用 `mm_ptr`；测试覆盖
  默认/自定义/共享/不同寿命/不同 allocator。
- 对应需求：R2、R9、R12。
- 需求本质：公开泛型必须能说明其存在；测试通过不能证明接口形状正确，必须测试真实路径
  与多种实现。
- 泛型清单（草案）：

  | 类型 | 泛型 | 约束与理由 |
  | --- | --- | --- |
  | `PluggableMptpClient` | `C` | 连接/配置契约，包装低层 `MptpClient<C,B>` 所需。 |
  | `PluggableMptpClient` | `P` | 唯一插件 manager，实现 `TrMptpPluginsManager`。 |
  | `PluggableMptpClient` | `B = DefaultBump` | 持有 bump/请求快照/body 捕获/错误包装，放最后；默认值保留替换能力。 |
  | `MptpPlugins` | `Cookies`、`Credentials`、`AttemptPolicy` | 每个绑定到对应插件 trait 并有默认无害类型；manager 按值持有槽位。 |
  | `MptpCookiePlugin` | `JarAlloc`、`A = Global` | 前者是 jar 数据 allocator，后者是插件默认 host/错误 allocator；不强制相同。 |
  | `MptpTokenCredentialsPlugin` | `Provider`、`A = Global` | provider 是登录能力类型；A 是插件挑战/错误 allocator；不要求与 provider 同 allocator。 |
  | `MptpClientError` | `A = Global` | 客户端拥有插件错误包装/客户端生成细节的实际 allocator。 |
  | `MptpPluginError` | `A = Global` | 默认插件错误文本的实际 allocator。 |
  | `TrMptp...Plugin` trait 方法 | `H`、`T`、`C` | 需求 trait：头表、目标、挑战只需实现基础 trait；不要求具体类型，不传递 allocator 参数。 |
  | `MptpAttemptObservation` | `C` | 借用的挑战类型，避免策略复制/分配。 |

- 泛型/allocator/生命周期：
  - 借用视图（`MptpRequestMeta`、`MptpCookieTargetSpec`、`MptpAttemptObservation`）不加
    allocator。
  - 只让拥有数据的类型（client、插件句柄、错误、jar）带 allocator；头表自己管理内部
    allocator，插件不要求暴露。
  - 共享句柄：默认 cookie 插件持 jar 的 `Shared`/`Weak`；默认 credential 插件持 provider
    的 `Shared`/`Weak`；singleflight 通知使用 `Shared`/`Weak`。不使用 `Arc`。
  - GAT 视图短命，客户端不将其存入会话字段；这允许拥有视图/远程代理。
- 不变量与错误/取消语义：见各类型；此处强调所有并发共享状态都由具体实现负责，不把锁或
  共享句柄塞进 manager trait。
- 为什么不采用其他形状：见 D3/D5/D6/D8/D9/D14。核心拒绝项见 §6。
- 验证方式：见 §7 测试矩阵。

## 6. 被拒绝的关键候选方案

1. **target 与 headers 统一一个 allocator 参数**：目标由调用方 allocator 拥有；头表由
   自身实现管理存储；两者只有被同一次请求使用时才可能自然地使用同一 allocator，不能在
   插件 trait 上强制。
2. **在插件 trait 写死 `Headers<A>` / `HeaderVal<A>`**：排除其他标准头表实现，且要求
   插件理解具体 wire 表示。改用 `TrHeaders` / `TrHeadersMut`。
3. **新增 `TrStdHeadersMut` 或类似能力适配 trait**：基础头表契约本身必须表达标准键写入；
   拆分能力会让“标准实现”可以合法地不支持标准头，与需求矛盾。
4. **坚持“我的头表实现不支持标准键映射/不暴露 allocator”作为前提**：作为 MPTP 标准头表，
   标准键映射是契约的一部分；不支持标准键的自定义视图不能拿来规避设计。
5. **插件只返回头值、让客户端代写**：需要再抽一层头键/头值表示，重复基础契约；并让
   cookie/credential 逻辑分散在客户端与插件两侧。
6. **让插件直接拿到具体 `CookieRequestTarget<A>` 或 `Headers<B>`**：把 allocator/wire
   类型钉死在接口；与 R9 冲突。
7. **新增专用 capability 操作入口**：如
   `request_roundtrip_with_capabilities_async`；已回退且违反“标准接口”要求。改用 D2 的
   请求前缀声明。
8. **把插件/策略放进低层 `MptpClient`**：污染传输层，所有 smux 使用者承担策略依赖；
   `MptpClient` 保持策略无关。
9. **每个子系统增加客户端泛型参数**：不可扩展；manager 是唯一插件泛型参数。
10. **管理器用 `Option` 槽位或 runtime `HashMap` 合子系统**：破坏槽位恒存在和类型约束。
11. **所有 subsystem 共享 `Arc`**：违反项目约束；使用 `mm_ptr::Shared` / `Weak`。
12. **时间用 `Duration::ZERO` 或系统挂钟**：前者让 `Max-Age` 语义失真，后者不适合
    `no_std`/确定性测试；需要宿主注入单调时间源。
13. **固定使用 Global 错误类型/文本**：插件错误无法保留自身 allocator；客户端错误边界与
    插件 allocator 解耦。
14. **仍以 `ClientPolicy` 或旧的 `send_unary_async` 作为主入口**：本轮目标是标准
    `TrMptpClient`；(#12) 才删除/替换 RPC 层策略面。

## 7. 测试矩阵与验收标准

### 7.1 单元/编译期测试

| 范围 | 场景 | 判定 |
| --- | --- | --- |
| D1 | `Headers` 实现标准 add/set/remove；自定义头表实现同样能力 | 标准头读写行为、重复值顺序、旧值返回符合契约 |
| D1 | 插件 trait 接受 `H: TrHeaders`/`TrHeadersMut`，不出现具体 `Headers` | 自定义头表可直接传入，不依赖 `Headers<A>` |
| D2 | 默认方法对 Head/View/Post/Call/Pull/Push 的推导；包装类型覆盖 | 默认安全；覆盖后仅允许 replayable 声明 |
| D3 | 默认 manager 借用视图；自定义 manager 返回拥有/共享视图；弱引用失效 | 无悬垂、无 panic、降级只影响对应槽位 |
| D4 | `MptpPlugins::empty()` 与显式 auth policy 的差异 | 默认不重试；显式策略可重试 |
| D5 | 无 default host、合法/非法 spec、不同目标 allocator | 无主时不猜 host；非法在发送前报错；目标由客户端 allocator 拥有 |
| D6 | attach/apply 对显式 Cookie、多值 Set-Cookie、401/403、Weak jar | 头优先级、全状态应用、弱引用降级、取消一致 |
| D7 | fake clock 推进过期；共享 jar 多客户端同一时钟 | 过期 cookie 不再 attach；共享时间基一致 |
| D8 | 自定义 credential 的 Challenge/Error/allocator；prepare 头 | 非 cookie 凭据可挂载；已有头不被覆盖；challenge 是拥有的 |
| D9 | 并发 acquire 单飞、follower 取消、leader 取消/丢弃、epoch | 只一次登录；等待者不挂起；失败不推进 epoch |
| D10 | 状态/挑战表驱动分类；策略返回 acquire 但客户端硬限制不满足 | 仅 401 Missing/Invalid + 可重放 + 未发 suffix 才重试 |
| D11 | `PluggableMptpClient` 作为 `&impl TrMptpClient` 编译；旧操作 API 不存在 | 标准接口形状；无需 policy 类型 |
| D12 | 多轮尝试头表不累积；协议头/已有 Cookie/Authorization 保护 | 插件不能覆盖调用方协议头 |
| D13 | body 捕获/重放、suffix 禁止、旧会话保留/释放 | 重放完整 body；acquire 失败仍能读旧 401 体；旧会话不阻塞 |
| D14 | 插件错误/传输错误/取消/acquire 失败错误路径 | 边界清晰；插件错误内部 allocator 保留 |
| D16 | 不同 allocator、共享/Weak、视图不跨 await 保存 | 编译与运行均通过，无 `Arc` |

### 7.2 真实连接集成测试

在 `mptp_client/tests/`（或复用现有真实 TCP + `smux_core` + `MptpServlet` 夹具）中覆盖：

- 公共/受保护资源；cookie 自动携带与更新/轮换；带过期 cookie 的 fake clock 测试；
- 可重放幂等 unary 的 401 Missing/Invalid → 获取凭据 → 重试一次 → 最终 200；
- 第二次 401 不再重试，返回最终 401；
- 403 / InsufficientScope / Unknown 不登录、不重试；
- 非幂等 / 非可重放 / Pull / Push 不重试，但仍自动 attach cookie 与 observe/apply；
- 幂等带请求体请求在 401 后重放完整 body，服务端验证两次 body 一致；
- 401 短路响应有未读回复体时，旧会话释放、服务端可接受重试新会话；
- 获取凭据失败时当前 401 响应（含回复体）仍可读；取消时不返回旧 401；
- 已发送请求 suffix 后收到 401 不重试、不重放 suffix；
- 并发请求同认证域 singleflight（真实 provider 只登录一次）；
- 取消路径：发送前、acquire 中、重试新会话前、等待响应中；
- provider 使用独立客户端/共享 jar 完成登录，不递归进入认证恢复；
- 自定义 manager/view（拥有/共享/不同寿命）在真实路径下工作。

### 7.3 验收标准

1. 上述公开 API 由用户确认后，`PluggableMptpClient` 才实现完整标准 `TrMptpClient`；
2. 标准 `request_roundtrip_async` / `TrRoundtripSession` 路径自动完成 cookie、
   credential、尝试策略；调用者无 policy、无 401 循环；
3. 取消、预算、singleflight、401 重试、不可重放/流式/suffix/旧会话边界有文档与测试；
4. 插件接口不出现具体 `Headers`、`MptpSession`、RPC body codec；不强迫 target/header
   共享 allocator；不新增能力适配 trait；
5. 标准键写入在基础 `TrHeadersMut` 契约解决（按 D1 确认后）；标准头映射契约明确；
6. 公开泛型均有约束/文档，拥有数据的类型尊重调用者 allocator；优先
   `abs_str::String<A>` / `Vec<_, A>`；不使用 `Arc`；
7. 不修改 `rpc_core_v1` typed 入口、`ClientProxy`、`ClientPolicy` 替换逻辑或
   `rpc_svc_macro`（迁移测试除外，见待确认）；
8. 规划、issue #11/#12 定稿、代码与测试一致；用户书面确认过设计；
9. `cargo test`（相关 crate）、`cargo check --workspace`、`cargo clippy --all-targets`、
   `python3 format_use_imports.py --check` 通过；公开项中文文档/doctest、测试中英双语
   注释、无新增库代码 `unwrap`/`expect`、单元测试不超过 1 分钟。

## 8. 与 #12 的边界、迁移影响与不在本轮的事项

### 8.1 本轮保留的旧面

- `rpc_core_v1::ClientPolicy`、`call_endpoint_typed_with_policy_async`、typed 入口、
  `ClientProxy`、`#[rpc]` 宏不在本轮改造。
- `rpc_core_v1/src/client/policy.rs` 对当前 `mptp_client::policy_` 协议策略类型的
  re-export 保留，避免把 #12 的替换工作夹带进来。
- 旧 `mptp_client::policy_` 的协议策略词汇（`OperationCapabilities`、`AttemptAction`、
  `AuthManager` 等）如果仍被 #12 的 `ClientPolicy` 使用，本轮不删除/改签名；新插件
  契约使用新的类型名，避免静默破坏当前编译。
- 旧 `send_unary_async` / `MptpUnaryRequest` / `MptpCallOutcome` 作为 #11 初版自定义
  操作 API 将被移除或不再公开；它只被当前 mptp_client 文档/测试以及
  `rpc_core_v1/tests/policy_e2e.rs` 的原始插件测试使用。该测试的迁移属于 #11 测试范围，
  不涉及 RPC typed 实现。若用户不希望本轮触碰该测试文件，可先将相关验证迁回
  `mptp_client/tests/`；这一点需要确认。

### 8.2 #12 后续要做的事（不在本轮）

- 用 `PluggableMptpClient` / `TrMptpClient` 替换 `MptpClient` 作为 typed 入口依赖；
- 删除 `ClientPolicy` 及相关公开策略面，不保留兼容 facade；
- 为 RPC 请求前缀包装实现 D2 的 `replayability`（根据 typed 方法元数据/幂等声明），
  让 typed unary 经标准接口自动认证恢复；
- 将最终挑战/结果保留形状（`PolicyCallOutcome` 或替代）接入 RPC 返回；不把 challenge
  类型塞进 mptp_client 插件接口；
- `ClientProxy` / `#[rpc]` 的 manager 持有/借用方式与宏生成代码的策略透传；宏改动需单独
  验证（`rpc_svc_macro` 当前不在 workspace members）。

### 8.3 本轮不做

- 不做全 mptp 范围的旧代码 allocator 审计；
- 不修改 `mptp_smux` 的低层传输语义（除为接入标准客户端所需的已有公开接口使用）；
- 不做全仓格式化；
- 不访问/重建 issue #13；
- 不实现 RPC typed codec、宏、`ClientProxy` 或 `ClientPolicy` 替换；
- 不把旧回退尝试中的 `TrStdHeadersMut`、强制 allocator 参数、写死 `Headers` 或旧专用
  操作入口带回来。

## 9. 用户确认记录（2026-12-17）

- **D1**：按讨论采用语义输入视图 `HeaderKeyRef` / `HeaderValueRef`，用一个 `add_header`
  覆盖标准/自定义键与全部值形态；撤回 `StdHeaderWrite` / `add_std_header` 方案。
- **D2**：批准 `TrRequestPrefix::replayability()` 与默认 Head/View 可重放。
- **D7**：研究后采用 `abs_art::TrClock` + `TrMptpElapsedClock` / `MptpElapsedClock`
  elapsed 适配层；测试使用 `abs_art-mock_clock`；不引入第二套时钟能力。
- **其他**：D3–D6、D8–D16 的其余决策均获同意，包括：
  - `MptpPlugins::empty()` 默认使用 `NoAttemptPolicy`，认证恢复显式装配
    `MptpAuthAttemptPolicy`；
  - 插件错误用关联 `Error` 自持，客户端用自身 allocator 装箱为 `MptpClientError`；
  - singleflight 以 credential 插件实例为范围，取消语义按预案；
  - 请求体捕获不新增公开上限，只为声明可重放的请求捕获并在文档说明内存成本；
  - cookie target 的 path 固定取请求 canonical location，不提供自定义 path；
  - 本轮保留 #12 使用的旧 `ClientPolicy` / `policy_` 核心类型，移除旧
    `send_unary_async`/旧插件入口并迁移原始插件测试；#12 本身不在本轮。
- 实施轮次与进度以 issue #11 的《实施计划》评论为准；本文件不再作为待确认草案。

## 10. 确认后的工作顺序

1. 用户逐项确认/调整本文；确认后先回填 issue #11（必要的话修正 #12 与过时评论），使
   issue 成为设计事实来源。
2. 基础协议改动（D1、D2、D7 中确认的部分）单独提交，并补齐 trait 文档、`Headers` /
   自定义头表测试与迁移影响。
3. 按设计点拆小提交：manager/defaults → cookie → credential → attempt policy → 标准
   客户端/会话/重试 → 错误边界 → 真实连接与多 allocator 测试 → 文档。
4. 每个提交前检查工作区；不夹带无关文件。
5. 最后运行 `cargo test`、`cargo check --workspace`、`cargo clippy --all-targets`、
   `python3 format_use_imports.py --check`，核对公开项中文文档/doctest 与双语测试注释。

## 附录 A. 公开项签名清单（汇总）

> 下面的清单用于逐项盘点公开 API；详细语义和 rejected 方案以各 D 节为准。标注 `暂定`
> 的名字在确认后可调整。未列出的构造器/字段均不公开。

### A.1 基础协议契约（abs_mptp）

```rust
// abs_mptp::messaging —— R5、R7、R8
pub enum RequestReplayability {
    Replayable,
    NonReplayable,
}

pub trait TrRequestPrefix {
    fn method(&self) -> AccessMethod;
    fn location(&self) -> &str;

    fn replayability(&self) -> RequestReplayability { /* 默认：Head/View 可重放 */ }
}

// abs_mptp::spec —— R3、R4、R9
pub enum HeaderKeyRef<'a> {
    Num(u16),
    Text(&'a str),
}

pub enum HeaderValueRef<'a> {
    Num(u16),
    Text(&'a str),
    Obj { type_id: u32, data: &'a [u8] },
}

pub trait TrHeaders {
    type Key: TrNumOrStr<NumType: Copy + Into<StdHeaderKey>>;
    type Val: TrNumOrObj<NumType: Copy + Into<StdHeaderVal>>;
    fn try_get_headers(
        &self,
        key: HeaderKeyRef<'_>,
    ) -> Option<impl Iterator<Item = &Self::Val>>;
    fn try_get_std_headers(
        &self,
        key: StdHeaderKey,
    ) -> Option<impl Iterator<Item = &Self::Val>> {
        self.try_get_headers(HeaderKeyRef::Num(key.into()))
    }
    fn try_get_header(&self, key: HeaderKeyRef<'_>) -> Option<&Self::Val> { /* 第一个值 */ }
    fn len(&self) -> usize;
    fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)>;
}

pub trait TrHeadersMut: TrHeaders {
    type OwnedValues: IntoIterator<Item = Self::Val>;
    fn add_header(&mut self, key: HeaderKeyRef<'_>, value: HeaderValueRef<'_>);
    fn set_header(
        &mut self,
        key: HeaderKeyRef<'_>,
        value: HeaderValueRef<'_>,
    ) -> Option<Self::OwnedValues>;
    fn remove_header(&mut self, key: HeaderKeyRef<'_>) -> Option<Self::OwnedValues>;
}
```

旧的 `Entry` / factory 型 `try_add_header` 形状按 D1 退役；`HeaderKey<A>` / `HeaderVal<A>`
仍是 `Headers<A>` 的存储类型。`RequestPrefix<A>` 使用默认 `replayability`，不增加字段。

### A.2 Manager 与默认实现（mptp_client）—— R2、R5

```rust
pub trait TrMptpPluginsManager {
    type Cookies<'a>: TrMptpCookiesPlugin + 'a where Self: 'a;
    type Credentials<'a>: TrMptpCredentialsPlugin + 'a where Self: 'a;
    type AttemptPolicy<'a>: TrMptpAttemptPolicyPlugin + 'a where Self: 'a;

    fn cookies(&self) -> Self::Cookies<'_>;
    fn credentials(&self) -> Self::Credentials<'_>;
    fn attempt_policy(&self) -> Self::AttemptPolicy<'_>;
}

pub struct MptpPlugins<
    Cookies = NoCookies,
    Credentials = NoCredentials,
    AttemptPolicy = NoAttemptPolicy,
>
where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AttemptPolicy: TrMptpAttemptPolicyPlugin,
{ /* private */ }

impl MptpPlugins<NoCookies, NoCredentials, NoAttemptPolicy> {
    pub const fn empty() -> Self;
}

impl<Cookies, Credentials, AttemptPolicy> MptpPlugins<Cookies, Credentials, AttemptPolicy>
where
    Cookies: TrMptpCookiesPlugin,
    Credentials: TrMptpCredentialsPlugin,
    AttemptPolicy: TrMptpAttemptPolicyPlugin,
{
    pub const fn new(
        cookies: Cookies,
        credentials: Credentials,
        attempt_policy: AttemptPolicy,
    ) -> Self;
}

pub struct NoCookies;
pub struct NoCredentials;
pub struct NoAttemptPolicy;
pub struct MptpAuthAttemptPolicy;
```

- 四个单元结构体只通过对应插件 trait 提供行为；无额外公开固有方法。
- `MptpPlugins` 还提供 `Default`（等价 `empty()`）；不增加固有访问方法，调用者通过
  manager trait 取得槽位视图。
- `NoCookies::Error = Infallible`；`NoCredentials::Error = Infallible`，其 `Challenge`
  复用 `mptp_wire::auth::AuthChallenge<Global>` 作为永远不构造、不分配的占位类型
  （不复用 #12 的旧策略类型，也不在 trait 契约中固定该类型）。

### A.3 Cookie 公开项—— R3、R9、R13

```rust
pub struct MptpRequestMeta<'a> { /* method + location */ }
impl<'a> MptpRequestMeta<'a> {
    pub const fn new(method: AccessMethod, location: &'a str) -> Self;
    pub const fn method(&self) -> AccessMethod;
    pub fn location(&self) -> &'a str;
}

pub struct MptpCookieTargetSpec<'a> { /* host + secure */ }
impl<'a> MptpCookieTargetSpec<'a> {
    pub const fn new(host: Option<&'a str>, secure: bool) -> Self;
    pub const fn host(&self) -> Option<&'a str>;
    pub const fn secure(&self) -> bool;
}

pub trait TrMptpCookiesPlugin {
    type Error: core::error::Error + 'static;
    fn elapsed(&self) -> core::time::Duration;
    fn cookie_target_spec(
        &self,
        request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error>;
    fn attach_cookie_async<'f, H, T>(
        &'f self,
        target: &'f T,
        elapsed: core::time::Duration,
        headers: &'f mut H,
    ) -> impl abs_cancel::TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized,
        T: TrCookieRequest + Send + Sync + ?Sized;
    fn apply_set_cookie_async<'f, H, T>(
        &'f self,
        target: &'f T,
        elapsed: core::time::Duration,
        response_headers: &'f H,
    ) -> impl abs_cancel::TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + ?Sized,
        T: TrCookieRequest + Send + Sync + ?Sized;
}

pub trait TrMptpElapsedClock {
    fn elapsed(&self) -> core::time::Duration;
}

pub struct MptpElapsedClock<C>
where
    C: abs_art::TrClock,
{ /* clock + captured baseline */ }

impl<C> MptpElapsedClock<C>
where
    C: abs_art::TrClock,
{
    pub fn new(clock: C) -> Self;
}

pub struct MptpCookiePlugin<JarAlloc = Global, A = Global>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
{ /* private */ }

impl<JarAlloc, A> MptpCookiePlugin<JarAlloc, A>
where
    JarAlloc: AllocatorClone + Send + Sync + 'static,
    A: AllocatorClone + Send + Sync + 'static,
{
    pub fn new(
        jar: Shared<InMemCookiesJar<JarAlloc>, CoreAlloc>,
        clock: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
        alloc: A,
        default_host: Option<&str>,
        secure: bool,
    ) -> Self;

    pub fn from_weak(
        jar: Weak<InMemCookiesJar<JarAlloc>, CoreAlloc>,
        clock: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
        alloc: A,
        default_host: Option<&str>,
        secure: bool,
    ) -> Self;
}
```

- `MptpCookiePlugin` 实现 `TrMptpCookiesPlugin`，其 `Error` 暂定为
  `MptpPluginError<A>`。
- `Target` 没有关联类型；调用方构造满足 `TrCookieRequest` 的目标并把引用传给插件。
- `Shared` / `Weak` 的控制块分配器按项目既有约定为 `CoreAlloc`；契约化的数据 allocator
  分别是 `JarAlloc`（jar 数据）与 `A`（插件自身 host/错误文本）。

### A.4 Credential 公开项—— R4、R8、R9

```rust
pub trait TrMptpCredentialsPlugin {
    type Error: core::error::Error + 'static;
    type Challenge: abs_mptp::auth::TrAuthChallenge + 'static;

    fn epoch(&self) -> u64;

    fn prepare_request_async<'f, H>(
        &'f self,
        request: &'f MptpRequestMeta<'_>,
        headers: &'f mut H,
    ) -> impl abs_cancel::TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + ?Sized;

    fn observe_response<H>(
        &self,
        request: &MptpRequestMeta<'_>,
        status: Status,
        headers: &H,
    ) -> Option<Self::Challenge>
    where
        H: TrHeaders + ?Sized;

    fn acquire_async<'f>(
        &'f self,
        challenge: &'f Self::Challenge,
        seen_epoch: u64,
    ) -> impl abs_cancel::TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f;
}

pub trait TrMptpCredentialProvider {
    type Error: core::error::Error + 'static;

    fn login_async<'f, C>(
        &'f self,
        challenge: &'f C,
    ) -> impl abs_cancel::TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        C: abs_mptp::auth::TrAuthChallenge + ?Sized;
}

pub struct MptpTokenCredentialsPlugin<Provider, A = Global>
where
    Provider: TrMptpCredentialProvider,
    A: AllocatorClone + Send + Sync + 'static,
{ /* private */ }

impl<Provider, A> MptpTokenCredentialsPlugin<Provider, A>
where
    Provider: TrMptpCredentialProvider,
    A: AllocatorClone + Send + Sync + 'static,
{
    pub fn new(provider: Provider, alloc: A) -> Self;
    pub fn from_shared(
        provider: Shared<Provider, CoreAlloc>,
        alloc: A,
    ) -> Self;
    pub fn from_weak(
        provider: Weak<Provider, CoreAlloc>,
        alloc: A,
    ) -> Self;
}
```

- 默认 token 插件的 `Challenge` 暂定为其插件 allocator 上的
  `AuthChallenge<A>`，`Error` 暂定为 `MptpPluginError<A>`；其内部持有 singleflight
  状态与 provider 共享句柄。
- provider 的 `Error` 由 provider 类型自己拥有，不要求与插件 `A` 相同。

### A.5 Attempt policy 公开项—— R5、R8

```rust
pub struct MptpAttemptObservation<'a, C>
where
    C: abs_mptp::auth::TrAuthChallenge + ?Sized,
{ /* private */ }

impl<'a, C> MptpAttemptObservation<'a, C>
where
    C: abs_mptp::auth::TrAuthChallenge + ?Sized,
{
    pub fn status(&self) -> Status;
    pub fn challenge(&self) -> Option<&'a C>;
}

pub struct MptpAttemptBudget { /* private */ }
impl MptpAttemptBudget {
    pub const fn max_attempts(&self) -> u32;
    pub const fn attempts_made(&self) -> u32;
    pub const fn attempts_left(&self) -> u32;
    pub const fn auth_recovery_allowed(&self) -> bool;
    pub const fn auth_recovery_used(&self) -> bool;
}

pub enum MptpOutcomeClass {
    Success,
    AuthChallenge { error: AuthChallengeError },
    Forbidden { error: Option<AuthChallengeError> },
    TransientFailure,
    BusinessError,
    Other,
}

pub enum MptpAttemptAction {
    Return,
    AcquireCredentialThenRetry,
}

pub trait TrMptpAttemptPolicyPlugin {
    fn classify<C>(
        &self,
        observation: &MptpAttemptObservation<'_, C>,
    ) -> MptpOutcomeClass
    where
        C: abs_mptp::auth::TrAuthChallenge + ?Sized;

    fn decide(
        &self,
        class: &MptpOutcomeClass,
        budget: &MptpAttemptBudget,
    ) -> MptpAttemptAction;
}
```

- `MptpAttemptObservation` / `MptpAttemptBudget` 的构造器由客户端内部使用；策略插件只读。
- `MptpAuthAttemptPolicy` 实现默认认证策略；`NoAttemptPolicy` 永远返回
  `Return` / 不产生获取凭据动作。

### A.6 客户端公开项—— R1、R6

```rust
pub struct PluggableMptpClient<C, P, B = DefaultBump>
where
    C: mptp_smux::client::config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{ /* private */ }

impl<C, P, B> PluggableMptpClient<C, P, B>
where
    C: mptp_smux::client::config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: TrMptpPluginsManager,
{
    pub fn new(client: MptpClient<C, B>, plugins: P) -> Self;
}

// 关联类型所需的公开不透明类型；字段与构造入口私有。
pub struct PluggableRequestAsync<'f, C, P, B> { /* private */ }
pub struct PluggableRoundtrip<'f, C, P, B> { /* private */ }
```

- `PluggableRequestAsync` 实现 `TrMayCancel`；`PluggableRoundtrip` 实现
  `TrRoundtripSession<'f, C>`；二者不增加公开固有方法。
- `PluggableMptpClient` 的 `TrMptpClient` 实现使用 `type Config = C`、
  `type Err = MptpClientError<B>`；`Roundtrip` / `RequestAsync` 的请求前缀泛型在右侧
  被快照掉。

### A.7 错误公开项—— R10

```rust
pub enum MptpClientError<A: Allocator = Global> {
    Transport(mptp_smux::ClientError),
    CookiePlugin(Box<dyn core::error::Error + 'static, A>),
    CredentialPlugin(Box<dyn core::error::Error + 'static, A>),
    InvalidCookieTarget(abs_str::String<A>),
    Cancelled,
}

pub enum MptpPluginError<A: Allocator = Global> {
    Unavailable,
    Failed(abs_str::String<A>),
    Cancelled,
}
```

- 两种错误均实现 `Debug`、`Display` 与 `core::error::Error`；客户端错误保留可用的
  source，插件错误在客户端边界装箱。
- `MptpPluginError` 是默认 cookie/credential 插件可选的公共错误实现；不是对自定义插件
  的强制错误类型（自定义插件使用其关联 `Error`）。
- 具体 `Transport` 错误类型与 `Box` 的 allocator 约束在实现时按低层错误类型补齐；本清单
  要求客户端生成的数据由 A 拥有，插件错误内部数据仍由插件 allocator 拥有。
