//! 可复用观测中间件：动作追踪、请求 ID 与请求日志。
//!
//! 这三类横切能力复用现有状态容器与回复机制，不新造观察者体系：
//!
//! - [`ActionName`] 是端点元数据标记，声明动作名；[`ActionTraceMiddleware`] 只在端点挂有
//!   该标记时介入，在动作前后调用 hook，并可按需把动作名写进 pending 响应头；
//! - [`RequestId`] 是请求状态标记；[`RequestIdMiddleware`] 复用或生成 ID，写入
//!   [`RequestState`](crate::RequestState) 并把文本形式挂到 pending 响应头
//!   （默认头名 [`REQUEST_ID_HEADER_NAME`]）；
//! - [`RequestLogMiddleware`] 在 `next` 返回后读取**最终有效状态**（内层短路
//!   `Ok(Some(status))` 取该状态，否则取已写出回复前缀的状态；未写出为 `None`）、
//!   是否失败、耗时与请求 ID，交给 [`RequestLogRecord`] 的回调。
//!
//! 中间件都在 `next.next(&mut *ctx).await` 之后继续借用 `ctx`，依赖
//! [`TrMiddlewareNext`](crate::TrMiddlewareNext) 的短借用语义；不跨 `.await` 持有
//! `ctx` / `endpoint` 的借用。
//!
//! # `observe_`: reusable observation middlewares
//!
//! Three cross-cutting middlewares built from existing pieces: [`ActionName`] +
//! [`ActionTraceMiddleware`] for metadata-driven action start/finish hooks, [`RequestId`] +
//! [`RequestIdMiddleware`] for per-request IDs in request state and pending response
//! headers, and [`RequestLogMiddleware`] + [`RequestLogRecord`] for post-`next` logging of
//! the final effective status, failure flag, elapsed time and request ID.

use core::{alloc::AllocatorClone, fmt::Write as _, time::Duration};

use abs_str::String as AbsString;
use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{ServeError, serving::config::TrConfig};

use crate::{
    Endpoint, MiddlewareFuture, MptpContext, TrMiddleware, TrMiddlewareNext, bump_future_,
    x_deps::abs_mptp::spec::{Status, access_method::AccessMethod},
};

/// 动作名端点元数据：对应动作追踪过滤器读取的 action 描述符。
///
/// 只有挂了本标记的端点才会让 [`ActionTraceMiddleware`] 介入。动作名是装配期静态文本，
/// 不随请求变化。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
/// use mptp_serving::ActionName;
///
/// let action = ActionName::new("items.list");
/// assert_eq!(action.name(), "items.list");
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ActionName(&'static str);

impl ActionName {
    /// 用静态动作名构造元数据标记。
    pub const fn new(name: &'static str) -> Self {
        ActionName(name)
    }

    /// 动作名。
    pub const fn name(&self) -> &'static str {
        self.0
    }
}

/// 动作追踪事件：动作开始与动作结束（后置）时报告给 hook。
///
/// `status` 是**最终有效状态**：内层中间件短路返回 `Ok(Some(status))` 时取该状态，否则取
/// 已写出回复前缀的状态；尚未写出回复时为 `None`。`failed` 表示管线是否返回了 `Err`。
///
/// # Examples
///
/// ```text
/// // 在 ActionTraceMiddleware::new 的 hook 中按事件分支：
/// match event {
///     ActionTraceEvent::Start { action, location } => metrics.start(action, location),
///     ActionTraceEvent::Finish { action, status, failed, .. } => {
///         metrics.finish(action, *status, *failed)
///     }
/// }
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionTraceEvent<'a> {
    /// 动作开始（调用 `next` 之前）。
    Start {
        /// 动作名。
        action: &'a str,

        /// 本次请求的位置（canonical path）。
        location: &'a str,
    },

    /// 动作结束（`next` 返回之后）。
    Finish {
        /// 动作名。
        action: &'a str,

        /// 本次请求的位置（canonical path）。
        location: &'a str,

        /// 最终有效状态；回复尚未写出时为 `None`。
        status: Option<Status>,

        /// 管线是否返回了错误。
        failed: bool,
    },
}

/// 端点元数据驱动的动作追踪中间件。
///
/// 仅当端点挂有 [`ActionName`] 元数据时介入：
///
/// - 前置：可选把动作名写入 pending 响应头（[`with_header_name`](Self::with_header_name)
///   显式启用，默认不写），再向 hook 报告 [`ActionTraceEvent::Start`]；
/// - 调用 `next.next(&mut *ctx).await`；
/// - 后置：计算最终有效状态并报告 [`ActionTraceEvent::Finish`]，原样返回 `next` 结果。
///
/// hook 约束为 `Fn(&ActionTraceEvent<'_>) + Send + Sync`；中间件不内建日志 / 指标后端。
///
/// # Examples
///
/// ```text
/// let trace = ActionTraceMiddleware::new(|event: &ActionTraceEvent<'_>| match event {
///     ActionTraceEvent::Start { action, .. } => metrics.start(action),
///     ActionTraceEvent::Finish { action, status, failed, .. } => {
///         metrics.finish(action, *status, *failed)
///     }
/// })
/// .with_header_name("x-action"); // 默认不写动作响应头；显式启用
///
/// let router = router.use_middleware(trace);
/// ```
pub struct ActionTraceMiddleware<OnEvent> {
    /// 事件回调。
    on_event_: OnEvent,

    /// 可选的待写动作响应头名；`None` 表示不写头。
    header_name_: Option<&'static str>,
}

impl<OnEvent> ActionTraceMiddleware<OnEvent> {
    /// 用事件回调构造中间件（默认不写动作响应头）。
    pub const fn new(on_event: OnEvent) -> Self {
        ActionTraceMiddleware {
            on_event_: on_event,
            header_name_: Option::None,
        }
    }

    /// 启用动作响应头，指定要写入 pending headers 的头名。
    pub const fn with_header_name(mut self, header_name: &'static str) -> Self {
        self.header_name_ = Option::Some(header_name);
        self
    }
}

impl<C, B, OnEvent> TrMiddleware<C, B> for ActionTraceMiddleware<OnEvent>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    OnEvent: Fn(&ActionTraceEvent<'_>) + Send + Sync,
{
    fn call<'x, 'f>(
        &'x self,
        endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
        next: &'x mut dyn TrMiddlewareNext<'f, C, B>,
    ) -> MiddlewareFuture<'x, B>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            let Some(action) = endpoint
                .metadata()
                .get::<ActionName>()
                .map(ActionName::name)
            else {
                // 没有动作元数据：不介入，等价于透明地放行。
                return next.next(&mut *ctx).await;
            };
            if let Option::Some(header_name) = self.header_name_ {
                ctx.pending_headers_mut()
                    .set_text_named(header_name, action);
            }
            // 事件只借用 `ctx.location()` 到回调返回；之后立刻放行，不跨 `.await` 持有。
            (self.on_event_)(&ActionTraceEvent::Start {
                action,
                location: ctx.location(),
            });
            let result = next.next(&mut *ctx).await;
            let status = effective_status_(&result, ctx);
            (self.on_event_)(&ActionTraceEvent::Finish {
                action,
                location: ctx.location(),
                status,
                failed: result.is_err(),
            });
            result
        })
    }
}

/// 请求 ID 请求状态标记（`u64`）。
///
/// 由 [`RequestIdMiddleware`] 写入 [`RequestState`](crate::RequestState)，业务处理器或
/// 后续中间件可用 `ctx.request_state().get::<RequestId>().copied()` 读取以关联日志 / 审计。
///
/// # Examples
///
/// ```
/// use mptp_serving::RequestId;
///
/// let request_id = RequestId::new(42);
/// assert_eq!(request_id.value(), 42);
/// ```
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RequestId(u64);

impl RequestId {
    /// 用给定数值构造请求 ID。
    pub const fn new(value: u64) -> Self {
        RequestId(value)
    }

    /// 请求 ID 的数值。
    pub const fn value(&self) -> u64 {
        self.0
    }
}

/// 请求 ID 的默认响应头名。
///
/// [`RequestIdMiddleware`] 默认把请求 ID 的十进制文本挂到这个 pending 响应头上；可用
/// [`RequestIdMiddleware::with_header_name`] 覆盖。
pub const REQUEST_ID_HEADER_NAME: &str = "x-request-id";

/// 请求 ID 中间件：每请求复用或生成 [`RequestId`]，写入请求状态并挂到 pending 响应头。
///
/// 行为：
///
/// 1. 请求状态中已有 [`RequestId`] 时复用（例如外层中间件或测试预置），否则调用生成
///    闭包生成一个并写入 `ctx.request_state_mut()`；
/// 2. 把 ID 的十进制文本写入 pending 响应头，头名默认 [`REQUEST_ID_HEADER_NAME`]，可用
///    [`with_header_name`](Self::with_header_name) 覆盖；
/// 3. 调用 `next.next(&mut *ctx).await` 并原样返回结果。
///
/// ID 文本用 [`abs_str::String<B>`] 在请求级 bump 上格式化，不依赖 `Global` 分配。
///
/// # Examples
///
/// ```text
/// use std::sync::atomic::{AtomicU64, Ordering};
///
/// let next_id = Arc::new(AtomicU64::new(1));
/// let router = router.use_middleware(RequestIdMiddleware::new(move || {
///     next_id.fetch_add(1, Ordering::SeqCst)
/// }));
/// // 处理器内：ctx.request_state().get::<RequestId>().copied()
/// ```
pub struct RequestIdMiddleware<Generate> {
    /// 生成新请求 ID 的闭包。
    generate_: Generate,

    /// 待写请求 ID 响应头名。
    header_name_: &'static str,
}

impl<Generate> RequestIdMiddleware<Generate> {
    /// 用 ID 生成闭包构造中间件（默认头名 [`REQUEST_ID_HEADER_NAME`]）。
    pub const fn new(generate: Generate) -> Self {
        RequestIdMiddleware {
            generate_: generate,
            header_name_: REQUEST_ID_HEADER_NAME,
        }
    }

    /// 覆盖请求 ID 响应头名。
    pub const fn with_header_name(mut self, header_name: &'static str) -> Self {
        self.header_name_ = header_name;
        self
    }
}

impl<C, B, Generate> TrMiddleware<C, B> for RequestIdMiddleware<Generate>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    Generate: Fn() -> u64 + Send + Sync,
{
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
        next: &'x mut dyn TrMiddlewareNext<'f, C, B>,
    ) -> MiddlewareFuture<'x, B>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        bump_future_(bump, async move {
            let request_id = match ctx.request_state().get::<RequestId>().copied() {
                Option::Some(existing) => existing,
                Option::None => {
                    let generated = RequestId::new((self.generate_)());
                    ctx.request_state_mut().insert(generated);
                    generated
                }
            };
            let text = request_id_text_(request_id, ctx.bump_clone());
            ctx.pending_headers_mut()
                .set_text_named(self.header_name_, text.as_str());
            next.next(&mut *ctx).await
        })
    }
}

/// 请求完成后交给 [`RequestLogMiddleware`] 回调的记录。
///
/// 只提供只读访问器；记录本身由中间件在 `next` 返回后构造，并从请求上下文读取**最终有效
/// 状态**（内层短路 `Ok(Some(status))` 取该状态，否则取已写出回复前缀的状态；未写出为
/// `None`）、是否失败（管线返回 `Err`）、耗时与请求 ID。
///
/// # Examples
///
/// ```text
/// |record: &RequestLogRecord<'_>| {
///     log::info!(
///         "{} {} -> {:?} failed={} elapsed={:?} request_id={:?}",
///         record.method(),
///         record.location(),
///         record.status(),
///         record.failed(),
///         record.elapsed(),
///         record.request_id(),
///     );
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct RequestLogRecord<'a> {
    /// 本次请求的方法。
    method_: AccessMethod,

    /// 本次请求的位置（借用请求上下文的 canonical path）。
    location_: &'a str,

    /// 端点 pattern；缺失时为 `None`。
    endpoint_: Option<&'static str>,

    /// 最终有效状态；回复尚未写出时为 `None`。
    status_: Option<Status>,

    /// 管线是否返回了错误。
    failed_: bool,

    /// 从调用 `next` 前到 `next` 返回后的耗时（时钟差）。
    elapsed_: Duration,

    /// 请求状态中的请求 ID（若已由 [`RequestIdMiddleware`] 写入）。
    request_id_: Option<RequestId>,
}

impl<'a> RequestLogRecord<'a> {
    /// 本次请求的方法。
    pub const fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 本次请求的位置（canonical path）。
    pub const fn location(&self) -> &'a str {
        self.location_
    }

    /// 端点 pattern（例如 `"items/{id}"`）；没有可用端点时为 `None`。
    pub const fn endpoint(&self) -> Option<&'static str> {
        self.endpoint_
    }

    /// 最终有效状态；回复尚未写出时为 `None`。
    pub const fn status(&self) -> Option<Status> {
        self.status_
    }

    /// 管线是否返回了错误。
    pub const fn failed(&self) -> bool {
        self.failed_
    }

    /// 本次请求的耗时（时钟差）。
    pub const fn elapsed(&self) -> Duration {
        self.elapsed_
    }

    /// 请求状态中的请求 ID（若存在）。
    pub const fn request_id(&self) -> Option<RequestId> {
        self.request_id_
    }
}

/// 请求日志中间件：在 `next` 返回后把请求结果交给完成回调。
///
/// 前置只取时钟起点、方法（[`AccessMethod`]）与端点 pattern（`&'static str` 可提前取），
/// 不跨 `.await` 持有 `ctx` / `endpoint` 的借用；`next` 返回后重新读取 `ctx.location()`、
/// 最终有效状态与请求状态里的 [`RequestId`]，计算耗时
/// `clock() - start`（用饱和减法避免时钟回退时下溢），构造 [`RequestLogRecord`] 调用
/// `on_complete`，最后原样返回 `next` 的结果。
///
/// `Clock: Fn() -> Duration + Send + Sync` 由调用者注入单调时钟（`no_std` 不选运行时）；
/// `OnComplete: Fn(&RequestLogRecord<'_>) + Send + Sync` 由调用者决定日志 / 指标后端。
///
/// # Examples
///
/// ```text
/// let log = RequestLogMiddleware::new(
///     move || monotonic_clock.elapsed(),
///     |record: &RequestLogRecord<'_>| {
///         log::info!(
///             "{} {} -> {:?} failed={} elapsed={:?} request_id={:?}",
///             record.method(),
///             record.location(),
///             record.status(),
///             record.failed(),
///             record.elapsed(),
///             record.request_id(),
///         );
///     },
/// );
/// let router = router.use_middleware(log);
/// ```
pub struct RequestLogMiddleware<Clock, OnComplete> {
    /// 单调时钟读数闭包。
    clock_: Clock,

    /// 请求完成回调。
    on_complete_: OnComplete,
}

impl<Clock, OnComplete> RequestLogMiddleware<Clock, OnComplete> {
    /// 用时钟闭包与完成回调构造中间件。
    pub const fn new(clock: Clock, on_complete: OnComplete) -> Self {
        RequestLogMiddleware {
            clock_: clock,
            on_complete_: on_complete,
        }
    }
}

impl<C, B, Clock, OnComplete> TrMiddleware<C, B> for RequestLogMiddleware<Clock, OnComplete>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    Clock: Fn() -> Duration + Send + Sync,
    OnComplete: Fn(&RequestLogRecord<'_>) + Send + Sync,
{
    fn call<'x, 'f>(
        &'x self,
        endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
        next: &'x mut dyn TrMiddlewareNext<'f, C, B>,
    ) -> MiddlewareFuture<'x, B>
    where
        'f: 'x,
    {
        let bump = ctx.bump_clone();
        // 前置事实：时钟起点、方法与静态 pattern；`ctx` 的借用在进入 future 前即结束。
        let start = (self.clock_)();
        let method = ctx.method();
        let endpoint_pattern = endpoint.pattern();
        bump_future_(bump, async move {
            let result = next.next(&mut *ctx).await;
            let elapsed = (self.clock_)().saturating_sub(start);
            let status = effective_status_(&result, ctx);
            let request_id = ctx.request_state().get::<RequestId>().copied();
            let record = RequestLogRecord {
                method_: method,
                location_: ctx.location(),
                endpoint_: Option::Some(endpoint_pattern),
                status_: status,
                failed_: result.is_err(),
                elapsed_: elapsed,
                request_id_: request_id,
            };
            (self.on_complete_)(&record);
            result
        })
    }
}

/// 计算管线结果的最终有效状态。
///
/// 内层中间件短路返回 `Ok(Some(status))` 时，管线稍后才会写该状态的无体回复，因此直接
/// 取该状态；其余情况（`Ok(None)` 或 `Err`）读取已经写出的回复前缀状态，尚未写出时为
/// `None`。
///
/// Compute the final effective status of a pipeline result: an inner short-circuit
/// `Ok(Some(status))` wins; otherwise the already-written response prefix decides.
fn effective_status_<C, B>(
    result: &Result<Option<Status>, ServeError>,
    ctx: &MptpContext<'_, C, B>,
) -> Option<Status>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    match result {
        Result::Ok(Option::Some(status)) => Option::Some(*status),
        _ => ctx
            .session()
            .sent_response_prefix()
            .map(|prefix| prefix.status()),
    }
}

/// 把请求 ID 格式化成十进制文本（写入 pending 响应头用）。
///
/// 文本在调用者给的请求级 bump 上分配（[`abs_str::String<B>`]），不经过 `Global`。
///
/// Format a request ID as decimal text into an allocator-backed string on the request
/// bump, avoiding any `Global` allocation.
fn request_id_text_<B>(request_id: RequestId, bump: B) -> AbsString<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    let mut text = AbsString::new_in(bump);
    // 写入内存中的 `String` 不会失败；显式忽略结果以满足「库代码不用 unwrap/expect」。
    let _ = write!(&mut text, "{}", request_id.value());
    text
}

#[cfg(test)]
mod tests_ {
    use core::time::Duration;

    use super::{
        ActionName, ActionTraceEvent, ActionTraceMiddleware, REQUEST_ID_HEADER_NAME, RequestId,
        RequestIdMiddleware, RequestLogMiddleware, RequestLogRecord, request_id_text_,
    };
    use crate::{
        EndpointMetadata, RequestState,
        bump_future_::new_request_bump_,
        x_deps::abs_mptp::spec::{Status as TestStatus, access_method::AccessMethod},
    };

    /// 测试 `ActionName` 的构造、读取以及作为端点元数据标记按类型读写。
    /// Test `ActionName` construction/reading and using it as a typed endpoint metadata
    /// marker.
    ///
    /// - 手段：构造 `ActionName::new("items.list")` 读取 `name()`；再插入
    ///   `EndpointMetadata` 并按类型取回。
    /// - 判断：`name()` 等于输入文本；元数据中 `get::<ActionName>()` 返回同一个动作名。
    ///
    /// - Means: build `ActionName::new("items.list")` and read `name()`; insert it into
    ///   `EndpointMetadata` and fetch it back by type.
    /// - Verdict: `name()` equals the input text and the metadata lookup returns the same
    ///   action name.
    #[test]
    fn action_name_and_metadata_marker_() {
        let action = ActionName::new("items.list");
        assert_eq!(action.name(), "items.list");

        let bump = new_request_bump_().expect("测试 bump 初始化");
        let mut metadata = EndpointMetadata::new_in(bump);
        metadata.insert(action);
        assert_eq!(
            metadata.get::<ActionName>().map(ActionName::name),
            Option::Some("items.list")
        );
    }

    /// 测试动作事件可携带动作名、位置、最终状态与失败标记。
    /// Test that action events carry the action name, location, final status and failure
    /// flag.
    ///
    /// - 手段：构造 `Start` 与 `Finish` 事件并匹配字段。
    /// - 判断：字段值与构造时完全一致，`Finish` 的状态与 `failed` 被原样保留。
    ///
    /// - Means: construct `Start` and `Finish` events and match their fields.
    /// - Verdict: every field equals the constructed value; `Finish` keeps its status and
    ///   failure flag.
    #[test]
    fn action_trace_event_fields_() {
        let start = ActionTraceEvent::Start {
            action: "items.list",
            location: "items",
        };
        match start {
            ActionTraceEvent::Start { action, location } => {
                assert_eq!(action, "items.list");
                assert_eq!(location, "items");
            }
            _ => panic!("应为 Start 事件"),
        }

        let finish = ActionTraceEvent::Finish {
            action: "items.list",
            location: "items",
            status: Option::Some(TestStatus::Created),
            failed: true,
        };
        match finish {
            ActionTraceEvent::Finish {
                action,
                location,
                status,
                failed,
            } => {
                assert_eq!(action, "items.list");
                assert_eq!(location, "items");
                assert_eq!(status, Option::Some(TestStatus::Created));
                assert!(failed);
            }
            _ => panic!("应为 Finish 事件"),
        }
    }

    /// 测试动作追踪中间件默认不写头、可用 `with_header_name` 启用响应头。
    /// Test that the action trace middleware writes no header by default and can enable
    /// one through `with_header_name`.
    ///
    /// - 手段：分别构造默认中间件与带 `with_header_name("x-action")` 的中间件，检查私有
    ///   头名字段。
    /// - 判断：默认为 `None`；显式启用后为 `Some("x-action")`。
    ///
    /// - Means: build the default middleware and one with `with_header_name("x-action")`,
    ///   then inspect the private header-name field.
    /// - Verdict: the default is `None`; after enabling it is `Some("x-action")`.
    #[test]
    fn action_trace_header_name_default_off_() {
        let default = ActionTraceMiddleware::new(|_: &ActionTraceEvent<'_>| {});
        assert_eq!(default.header_name_, Option::None);

        let named =
            ActionTraceMiddleware::new(|_: &ActionTraceEvent<'_>| {}).with_header_name("x-action");
        assert_eq!(named.header_name_, Option::Some("x-action"));
    }

    /// 测试请求 ID 的构造、数值读取与默认响应头名常量。
    /// Test request ID construction/value and the default response header name constant.
    ///
    /// - 手段：构造 `RequestId::new(42)` 读取 `value()`；检查 `REQUEST_ID_HEADER_NAME`
    ///   以及默认中间件的头名字段。
    /// - 判断：数值为 42；常量等于 `"x-request-id"`；默认头名即该常量，覆盖后生效。
    ///
    /// - Means: build `RequestId::new(42)` and read `value()`; check
    ///   `REQUEST_ID_HEADER_NAME` and the default middleware header-name field.
    /// - Verdict: the value is 42; the constant is `"x-request-id"`; the default uses the
    ///   constant and the override takes effect.
    #[test]
    fn request_id_value_and_header_name_() {
        assert_eq!(RequestId::new(42).value(), 42);
        assert_eq!(REQUEST_ID_HEADER_NAME, "x-request-id");

        let default = RequestIdMiddleware::new(|| 7u64);
        assert_eq!(default.header_name_, REQUEST_ID_HEADER_NAME);

        let named = RequestIdMiddleware::new(|| 7u64).with_header_name("x-trace-id");
        assert_eq!(named.header_name_, "x-trace-id");
    }

    /// 测试请求 ID 文本格式化覆盖 0、普通值与 `u64::MAX`，结果在请求级 bump 上分配。
    /// Test request ID text formatting for 0, a typical value and `u64::MAX`, allocated on
    /// the request bump.
    ///
    /// - 手段：用测试 bump 调用 `request_id_text_` 格式化三个边界值。
    /// - 判断：文本分别为 `"0"`、`"12345"`、`"18446744073709551615"`。
    ///
    /// - Means: call `request_id_text_` with the test bump for three boundary values.
    /// - Verdict: the strings are `"0"`, `"12345"` and `"18446744073709551615"`.
    #[test]
    fn request_id_text_formatting_() {
        for (value, expected) in [
            (0u64, "0"),
            (12_345u64, "12345"),
            (u64::MAX, "18446744073709551615"),
        ] {
            let text = request_id_text_(
                RequestId::new(value),
                new_request_bump_().expect("测试 bump 初始化"),
            );
            assert_eq!(text.as_str(), expected);
        }
    }

    /// 测试 `RequestState` 中可保存并取回 `RequestId`，且中间件能正常构造。
    /// Test that `RequestId` round-trips through `RequestState` and the middleware can be
    /// constructed.
    ///
    /// - 手段：向 `RequestState` 插入 `RequestId` 并用 `get::<RequestId>().copied()` 读取；
    ///   同时构造 `RequestIdMiddleware` 与 `RequestLogMiddleware`。
    /// - 判断：读回的 ID 与插入值相等且可复制；两个中间件都能以闭包构造。
    ///
    /// - Means: insert a `RequestId` into `RequestState` and read it back through
    ///   `get::<RequestId>().copied()`; construct `RequestIdMiddleware` and
    ///   `RequestLogMiddleware` too.
    /// - Verdict: the stored ID reads back equal and copyable; both middlewares build from
    ///   closures.
    #[test]
    fn request_id_in_request_state_() {
        let bump = new_request_bump_().expect("测试 bump 初始化");
        let mut state = RequestState::new_in(bump);
        state.insert(RequestId::new(9));
        assert_eq!(
            state.get::<RequestId>().copied(),
            Option::Some(RequestId::new(9))
        );

        let _id_middleware = RequestIdMiddleware::new(|| 1u64);
        let _log_middleware = RequestLogMiddleware::new(
            || Duration::from_millis(0),
            |_record: &RequestLogRecord<'_>| {},
        );
    }

    /// 测试 `RequestLogRecord` 各只读访问器返回构造时的值。
    /// Test that every `RequestLogRecord` getter returns the constructed value.
    ///
    /// - 手段：构造带全部字段的记录，逐个调用 getter。
    /// - 判断：方法、位置、端点 pattern、状态、失败标记、耗时与请求 ID 都与构造值一致。
    ///
    /// - Means: construct a record with every field and call each getter.
    /// - Verdict: method, location, endpoint pattern, status, failure flag, elapsed time
    ///   and request ID all match the constructed values.
    #[test]
    fn request_log_record_getters_() {
        let record = RequestLogRecord {
            method_: AccessMethod::Post,
            location_: "items/42",
            endpoint_: Option::Some("items/{id}"),
            status_: Option::Some(TestStatus::Created),
            failed_: true,
            elapsed_: Duration::from_millis(25),
            request_id_: Option::Some(RequestId::new(3)),
        };
        assert_eq!(record.method(), AccessMethod::Post);
        assert_eq!(record.location(), "items/42");
        assert_eq!(record.endpoint(), Option::Some("items/{id}"));
        assert_eq!(record.status(), Option::Some(TestStatus::Created));
        assert!(record.failed());
        assert_eq!(record.elapsed(), Duration::from_millis(25));
        assert_eq!(record.request_id(), Option::Some(RequestId::new(3)));
    }

    /// 测试 `Status` 在事件与记录中保持 Copy/Eq 语义（防止后续改动引入装箱或重导出差异）。
    /// Test that `Status` keeps its Copy/Eq semantics inside events and records.
    ///
    /// - 手段：复制事件中的状态并比较；构造只含状态与失败标记的 Finish 事件。
    /// - 判断：复制前后状态相等；`failed` 为假时事件仍携带 `None` 状态。
    ///
    /// - Means: copy the status out of an event and compare; build a Finish event with a
    ///   status and failure flag.
    /// - Verdict: the copied status equals the original and `None` status is preserved.
    #[test]
    fn status_copy_semantics_() {
        let status = TestStatus::MethodNotAllowed;
        let copied = status;
        assert_eq!(status, copied);
        let event = ActionTraceEvent::Finish {
            action: "a",
            location: "l",
            status: Option::None,
            failed: false,
        };
        assert!(matches!(
            event,
            ActionTraceEvent::Finish {
                status: Option::None,
                failed: false,
                ..
            }
        ));
    }
}
