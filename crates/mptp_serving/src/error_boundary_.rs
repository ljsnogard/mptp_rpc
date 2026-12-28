//! 错误边界中间件：把「还没开始写回复」的管线错误改写成定制回复。
//!
//! [`ErrorBoundaryMiddleware`] 只在内层 `next` 返回 `Err`、且
//! [`MptpContext::reply_written`](crate::MptpContext::reply_written) 为 `false` 时介入：
//! 它向 [`TrErrorResponder`] 询问要写出的 [`ErrorResponse`]，并用现有
//! [`MptpContext::response`](crate::MptpContext::response) 写出状态码、可选的静态体与
//! 可选的 `Content-Type` 文本头（pending headers 的合并规则自动保持）。**写完定制回复
//! 后仍然返回原来的错误**，因此外层观测、`with_error_hook` 与框架收尾逻辑仍能看到这份
//! 错误；框架收尾逻辑因为回复已写出而不会再次补 500。
//!
//! 已经写出回复前缀时（`reply_written()` 为 `true`）不改写，原样返回错误；responder
//! 返回 `None` 时同样只上抛、不改写。`Head` / `Drop` 方法没有回复体，即使 responder
//! 给了体也只写无体回复。
//!
//! # `error_boundary_`: the error boundary middleware
//!
//! [`ErrorBoundaryMiddleware`] asks a [`TrErrorResponder`] for an [`ErrorResponse`] only
//! when the inner pipeline returned `Err` before any reply prefix was written. It writes
//! the status, the optional static body and the optional `Content-Type` text header, then
//! returns the original error so outer observers and the error hook still see it. Errors
//! after the reply started are never rewritten, and a responder returning `None` leaves
//! the error untouched.

use core::alloc::AllocatorClone;

use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{ServeError, serving::config::TrConfig};

use crate::{
    Endpoint, MiddlewareFuture, MptpContext, TrMiddleware, TrMiddlewareNext, bump_future_,
    x_deps::{
        abs_buff::SliceBuffRead,
        abs_mptp::spec::{Status, access_method::AccessMethod},
    },
};

/// 错误边界要写出的定制回复：状态码 + 可选静态体 + 可选 `Content-Type` 文本头。
///
/// 内容全部是静态数据（`&'static`），因此 responder 不需要分配，也不会把运行期细节
/// 意外泄漏到线上；是否包含错误文本完全由 responder 决定。
///
/// # Examples
///
/// ```
/// use mptp_serving::ErrorResponse;
/// use mptp_serving::x_deps::abs_mptp::spec::Status;
///
/// let response = ErrorResponse::new(Status::InternalServerError)
///     .with_body(br#"{"error":"internal_error"}"#)
///     .with_content_type("application/json");
/// assert_eq!(response.status(), Status::InternalServerError);
/// assert_eq!(response.body(), br#"{"error":"internal_error"}"#);
/// assert_eq!(response.content_type(), Some("application/json"));
/// ```
pub struct ErrorResponse {
    /// 回复状态码。
    status_: Status,

    /// 回复体字节；空切片表示无回复体。
    body_: &'static [u8],

    /// 可选 `Content-Type` 文本值。
    content_type_: Option<&'static str>,
}

impl ErrorResponse {
    /// 构造一个只有状态码、没有回复体也没有 `Content-Type` 的回复。
    pub const fn new(status: Status) -> Self {
        ErrorResponse {
            status_: status,
            body_: &[],
            content_type_: Option::None,
        }
    }

    /// 设置回复体（静态字节切片）；空切片等价于不写回复体。
    pub const fn with_body(mut self, body: &'static [u8]) -> Self {
        self.body_ = body;
        self
    }

    /// 设置 `Content-Type` 文本头；不设置时不写该头。
    pub const fn with_content_type(mut self, content_type: &'static str) -> Self {
        self.content_type_ = Option::Some(content_type);
        self
    }

    /// 回复状态码。
    pub const fn status(&self) -> Status {
        self.status_
    }

    /// 回复体字节；没有回复体时返回空切片。
    pub const fn body(&self) -> &'static [u8] {
        self.body_
    }

    /// 可选的 `Content-Type` 文本值。
    pub const fn content_type(&self) -> Option<&'static str> {
        self.content_type_
    }
}

/// 把管线错误映射成 [`ErrorResponse`] 的策略。
///
/// 返回 `Some(response)` 表示尚未开始回复时按该回复改写；返回 `None` 表示不改写，
/// 错误按原样上抛。任何实现了 `Fn(&ServeError) -> Option<ErrorResponse> + Send + Sync`
/// 的闭包都自动满足本 trait，因此简单策略可以直接传闭包。
///
/// # Examples
///
/// ```
/// use mptp_serving::{ErrorResponse, TrErrorResponder};
/// use mptp_serving::x_deps::{abs_mptp::spec::Status, mptp_smux::ServeError};
///
/// let responder = |error: &ServeError| match error {
///     ServeError::Cancelled => Some(ErrorResponse::new(Status::BadGateway)),
///     _ => None,
/// };
/// assert_eq!(
///     responder.respond(&ServeError::Cancelled).map(|r| r.status()),
///     Some(Status::BadGateway),
/// );
/// assert!(responder.respond(&ServeError::Target { detail: "x".into() }).is_none());
/// ```
pub trait TrErrorResponder: Send + Sync {
    /// 为一次错误决定是否写出定制回复；`None` 表示不改写。
    fn respond(&self, error: &ServeError) -> Option<ErrorResponse>;
}

impl<F> TrErrorResponder for F
where
    F: Fn(&ServeError) -> Option<ErrorResponse> + Send + Sync,
{
    fn respond(&self, error: &ServeError) -> Option<ErrorResponse> {
        (self)(error)
    }
}

/// 默认错误 responder：任意错误都映射成**无体**的 `500 Internal Server Error`。
///
/// 不携带错误文本或 `Content-Type`，避免把内部细节泄漏到线上；需要定制体/状态时使用
/// 自定义 [`TrErrorResponder`]。
///
/// # Examples
///
/// ```
/// use mptp_serving::{InternalErrorResponder, TrErrorResponder};
/// use mptp_serving::x_deps::{
///     abs_mptp::spec::Status,
///     mptp_smux::ServeError,
/// };
///
/// let response = InternalErrorResponder::new()
///     .respond(&ServeError::Cancelled)
///     .expect("默认响应器总是给出 500");
/// assert_eq!(response.status(), Status::InternalServerError);
/// assert!(response.body().is_empty());
/// assert_eq!(response.content_type(), None);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InternalErrorResponder;

impl InternalErrorResponder {
    /// 构造默认 responder。
    pub const fn new() -> Self {
        InternalErrorResponder
    }
}

impl TrErrorResponder for InternalErrorResponder {
    fn respond(&self, _error: &ServeError) -> Option<ErrorResponse> {
        Option::Some(ErrorResponse::new(Status::InternalServerError))
    }
}

/// 错误边界中间件：在未开始回复时按 [`TrErrorResponder`] 改写错误回复。
///
/// 装配顺序由应用决定（一般放在日志 / 观测的外层，让外层仍能看到错误）。只有内层
/// `next` 返回 `Err` 时才介入：
///
/// - `ctx.reply_written()` 为 `true`：不重写，原样返回错误；
/// - responder 返回 `None`：不改写，原样返回错误；
/// - responder 返回 `Some(response)`：写状态码、可选体与可选 `Content-Type` 文本头
///   （`Head` / `Drop` 强制无体），pending headers 照常合并，写完后仍返回原错误。
///
/// # Examples
///
/// ```
/// use mptp_serving::{ErrorBoundaryMiddleware, InternalErrorResponder, TrErrorResponder};
/// use mptp_serving::x_deps::{abs_mptp::spec::Status, mptp_smux::ServeError};
///
/// let boundary = ErrorBoundaryMiddleware::new(InternalErrorResponder::new());
/// let response = boundary
///     .responder()
///     .respond(&ServeError::Target { detail: "boom".into() })
///     .expect("默认 responder 返回 500");
/// assert_eq!(response.status(), Status::InternalServerError);
/// // 装配：`router.use_middleware(ErrorBoundaryMiddleware::new(responder))`
/// ```
pub struct ErrorBoundaryMiddleware<R> {
    /// 错误回复策略。
    responder_: R,
}

impl<R> ErrorBoundaryMiddleware<R> {
    /// 用给定的错误 responder 构造中间件。
    pub const fn new(responder: R) -> Self {
        ErrorBoundaryMiddleware {
            responder_: responder,
        }
    }

    /// 取回错误 responder。
    pub const fn responder(&self) -> &R {
        &self.responder_
    }
}

impl<C, B, R> TrMiddleware<C, B> for ErrorBoundaryMiddleware<R>
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    R: TrErrorResponder,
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
            let result = next.next(&mut *ctx).await;
            let error = match result {
                Result::Err(error) => error,
                other => return other,
            };
            // 回复已经开始：改不了状态码，原样上抛保留观测与错误上报。
            if ctx.reply_written() {
                return Result::Err(error);
            }
            let Option::Some(response) = self.responder_.respond(&error) else {
                return Result::Err(error);
            };
            let status = response.status();
            let content_type = response.content_type();
            let body = response.body();
            // 先取方法，避免与 `ctx.response(..)` 的可变借用冲突；`Head` / `Drop` 无体。
            let method = ctx.method();
            let mut builder = ctx.response(status);
            if let Option::Some(content_type) = content_type {
                builder.header_text_named("Content-Type", content_type);
            }
            if !body.is_empty() && !matches!(method, AccessMethod::Head | AccessMethod::Drop) {
                let mut reader = SliceBuffRead::new(body);
                builder.sized_async(&mut reader, body.len()).await?;
            } else {
                builder.no_body_async().await?;
            }
            // 写完定制回复仍返回原错误：外层观测、error hook 与收尾「已写不重写」保持生效。
            Result::Err(error)
        })
    }
}

#[cfg(test)]
mod tests_ {
    use alloc::string::String;

    use mptp_smux::ServeError;

    use super::{
        ErrorBoundaryMiddleware, ErrorResponse, InternalErrorResponder, Status, TrErrorResponder,
    };

    /// 测试 `ErrorResponse` 的构造、链式设置与只读访问器。
    /// Test the `ErrorResponse` constructor, chained setters and getters.
    ///
    /// - 手段：用 `new` 构造默认回复，再链式 `with_body` / `with_content_type`。
    /// - 判断：默认状态码正确、体为空、`Content-Type` 为 `None`；设置后三项读数与设置值
    ///   完全一致。
    ///
    /// - Means: build the default reply with `new`, then chain `with_body` and
    ///   `with_content_type`.
    /// - Verdict: the default has the requested status, an empty body and no content
    ///   type; after setting, all three getters match the chained values.
    #[test]
    fn error_response_builder_and_getters_() {
        let plain = ErrorResponse::new(Status::BadGateway);
        assert_eq!(plain.status(), Status::BadGateway);
        assert!(plain.body().is_empty());
        assert_eq!(plain.content_type(), Option::None);

        let custom = ErrorResponse::new(Status::InternalServerError)
            .with_body(br#"{"error":"internal_error"}"#)
            .with_content_type("application/json");
        assert_eq!(custom.status(), Status::InternalServerError);
        assert_eq!(custom.body(), br#"{"error":"internal_error"}"#);
        assert_eq!(custom.content_type(), Option::Some("application/json"));
    }

    /// 测试默认 responder 对任意错误都给出无体 `500`，不泄漏错误文本。
    /// Test that the default responder maps any error to a body-less 500 without
    /// leaking error details.
    ///
    /// - 手段：分别用 `Cancelled` 与带敏感 `detail` 的 `Target` 错误询问
    ///   `InternalErrorResponder`（`new()` 与 unit 值两种构造）。
    /// - 判断：都返回 `Some`，状态码为 500、体为空、无 `Content-Type`，即敏感 detail
    ///   不出现在回复里。
    ///
    /// - Means: ask `InternalErrorResponder` about `Cancelled` and a `Target` carrying a
    ///   sensitive detail; also construct the unit value directly.
    /// - Verdict: both yield `Some` with status 500, an empty body and no content type,
    ///   so the sensitive detail never reaches the response.
    #[test]
    fn internal_error_responder_hides_details_() {
        let responder = InternalErrorResponder::new();
        let detail_error = ServeError::Target {
            detail: String::from("secret-detail"),
        };
        for error in [ServeError::Cancelled, detail_error] {
            let response = responder
                .respond(&error)
                .expect("默认 responder 应返回 500");
            assert_eq!(response.status(), Status::InternalServerError);
            assert!(response.body().is_empty());
            assert_eq!(response.content_type(), Option::None);
        }
        let default_responder = InternalErrorResponder;
        assert_eq!(
            default_responder
                .respond(&ServeError::Cancelled)
                .map(|response| response.status()),
            Option::Some(Status::InternalServerError)
        );
    }

    /// 测试闭包可经 blanket impl 作为 responder，且返回 `None` 时不改写。
    /// Test that a closure acts as a responder through the blanket impl and that `None`
    /// leaves the error un-rewritten.
    ///
    /// - 手段：用闭包按错误种类返回 `Some` 或 `None`，分别对 `Cancelled` 与 `Target`
    ///   调用 `respond`。
    /// - 判断：`Cancelled` 得到 `Some(503)`；`Target` 得到 `None`（不改写）。
    ///
    /// - Means: use a closure returning `Some` for one error kind and `None` for another,
    ///   calling `respond` on each.
    /// - Verdict: `Cancelled` yields `Some(503)` while `Target` yields `None`.
    #[test]
    fn closure_responder_some_and_none_() {
        let responder = |error: &ServeError| match error {
            ServeError::Cancelled => Option::Some(ErrorResponse::new(Status::ServiceUnavailable)),
            _ => Option::None,
        };
        let cancelled = responder.respond(&ServeError::Cancelled);
        assert_eq!(
            cancelled.map(|response| response.status()),
            Option::Some(Status::ServiceUnavailable)
        );
        assert!(
            responder
                .respond(&ServeError::Target {
                    detail: String::from("x")
                })
                .is_none()
        );
    }

    /// 测试中间件保存并能取回构造时传入的 responder。
    /// Test that the middleware keeps and exposes the responder it was built with.
    ///
    /// - 手段：用 `InternalErrorResponder::new` 构造 `ErrorBoundaryMiddleware`，经
    ///   `responder()` 取回并询问一个错误。
    /// - 判断：取回的 responder 返回 `Some(500)`，说明构造没有丢参数。
    ///
    /// - Means: construct `ErrorBoundaryMiddleware` with `InternalErrorResponder::new`,
    ///   retrieve it through `responder()` and ask it about an error.
    /// - Verdict: the retrieved responder returns `Some(500)`, proving the constructor
    ///   kept the value.
    #[test]
    fn middleware_keeps_responder_() {
        let boundary = ErrorBoundaryMiddleware::new(InternalErrorResponder::new());
        let response = boundary
            .responder()
            .respond(&ServeError::Cancelled)
            .expect("默认 responder 应返回 500");
        assert_eq!(response.status(), Status::InternalServerError);
        assert!(response.body().is_empty());
    }
}
