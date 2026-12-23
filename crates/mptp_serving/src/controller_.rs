//! Controller 公共契约与每请求基础视图。
//!
//! 框架用两层类型承担 ASP.NET Core `ControllerBase` 的角色，但保持 Rust 的组合习惯，
//! 不要求业务类型继承某个基类：
//!
//! - [`TrController`] 是**装配期契约**：每个 `#[rpc(controller = "...")]` controller 都由
//!   宏实现它，声明 controller 基础路径、端点 pattern、`install_into` 与可选的中间件装配；
//!   服务端开发者通过它看到“controller 一定能为 router 提供什么”。
//! - [`ControllerBase`] 是**每请求基础视图**：包装 [`MptpContext`]，把请求方法、位置、
//!   路径参数、请求头、认证身份、取消令牌与待写响应头收拢为共同能力。业务方法通常用
//!   宏生成的强类型参数（path / header / body / parts）即可；需要自定义 handler 或原始
//!   请求事实时再用 `ControllerBase`。
//!
//! `ControllerBase` 只借用请求上下文，不负责写回复体；回复仍由宏生成的处理器、RPC
//! 回复 helper 或手写 handler 完成，以免在 `no_std` + 显式分配器下引入类型擦除 future。
//!
//! # `controller_`: the controller contract and per-request base view
//!
//! `TrController` is the assembly-time contract implemented by the macro; `ControllerBase`
//! is a per-request, type-erased view of the common request facts (method, location, path
//! params, headers, identity, cancellation and pending response headers). Replies remain
//! with the generated handler or hand-written handler so no boxed future is needed.

use core::alloc::AllocatorClone;

use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{Headers, U16OrStr, serving::config::TrConfig};

use super::{
    AuthIdentity, DefaultBump, MptpContext, RadixRouter, RequestCancel, RouteParamError,
    TrFromHeaderParam, TrFromRouteParam, TrMiddleware, header_param_::HeaderParamError,
};
use crate::x_deps::abs_mptp::spec::access_method::AccessMethod;

/// 一次请求中 controller 可共享的只读/头写入事实。
///
/// 该 trait 只为 [`ControllerBase`] 的对象安全视图服务；业务类型通常不直接实现它，
/// 而是由框架为 [`MptpContext`] 提供实现。
pub trait TrControllerContext {
    /// 本次请求的访问方法。
    fn method(&self) -> AccessMethod;

    /// 本次请求的规范化位置。
    fn location(&self) -> &str;

    /// 按名称取原始路径参数。
    fn route_param(&self, name: &str) -> Option<&str>;

    /// 按名称取文本请求头（ASCII 大小写不敏感，取第一个值）。
    fn header(&self, name: &str) -> Option<&str>;

    /// 已认证主体；未认证返回 `None`。
    fn auth_identity(&self) -> Option<&AuthIdentity>;

    /// 请求级取消令牌。
    fn cancel(&self) -> RequestCancel<'_>;

    /// 是否已经写出回复前缀。
    fn reply_written(&self) -> bool;

    /// 设置一个待写响应头（非 `Set-Cookie` 键覆盖，其余按待写语义合并）。
    fn set_pending_header_text(&mut self, name: &str, value: &str);

    /// 追加一个待写响应头。
    fn add_pending_header_text(&mut self, name: &str, value: &str);
}

impl<C, B> TrControllerContext for MptpContext<'_, C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn method(&self) -> AccessMethod {
        self.method()
    }

    fn location(&self) -> &str {
        self.location()
    }

    fn route_param(&self, name: &str) -> Option<&str> {
        self.route().get(name)
    }

    fn header(&self, name: &str) -> Option<&str> {
        header_text_(self.headers(), name)
    }

    fn auth_identity(&self) -> Option<&AuthIdentity> {
        self.request_state().get::<AuthIdentity>()
    }

    fn cancel(&self) -> RequestCancel<'_> {
        self.cancel()
    }

    fn reply_written(&self) -> bool {
        self.reply_written()
    }

    fn set_pending_header_text(&mut self, name: &str, value: &str) {
        self.pending_headers_mut().set_text_named(name, value);
    }

    fn add_pending_header_text(&mut self, name: &str, value: &str) {
        self.pending_headers_mut().add_text_named(name, value);
    }
}

/// 每请求的 controller 基础视图。
///
/// 它提供各 controller 共同需要的请求事实访问，不绑定具体的 controller 状态类型；
/// 业务方法需要强类型值时优先使用宏生成的 path / header / body / parts 参数。
///
/// # Examples
///
/// ```ignore
/// use mptp_serving::ControllerBase;
///
/// async fn inspect<C, B>(ctx: &mut mptp_serving::MptpContext<'_, C, B>) {
///     let base = ControllerBase::new(ctx);
///     let trace = base.header("x-trace-id");
///     let _ = (base.method(), trace);
/// }
/// ```
pub struct ControllerBase<'a> {
    /// 请求上下文的对象安全只读视图。
    ctx_: &'a mut dyn TrControllerContext,
}

impl<'a> ControllerBase<'a> {
    /// 从请求上下文构造基础视图。
    ///
    /// `'f: 'a` 保证请求内部的借用能安全缩短为本次视图的借用。
    pub fn new<'f, C, B>(ctx: &'a mut MptpContext<'f, C, B>) -> Self
    where
        C: TrConfig<B>,
        B: TrBumpListAlloc + AllocatorClone + Send + Sync,
        'f: 'a,
    {
        ControllerBase { ctx_: ctx }
    }

    /// 本次请求的访问方法。
    pub fn method(&self) -> AccessMethod {
        self.ctx_.method()
    }

    /// 本次请求的规范化位置。
    pub fn location(&self) -> &str {
        self.ctx_.location()
    }

    /// 按名称取原始路径参数。
    pub fn route_param(&self, name: &str) -> Option<&str> {
        self.ctx_.route_param(name)
    }

    /// 按名称取并解析路径参数。
    pub fn route_param_typed<T: TrFromRouteParam>(
        &self,
        name: &str,
    ) -> Option<Result<T, RouteParamError>> {
        self.ctx_
            .route_param(name)
            .map(TrFromRouteParam::from_route_param)
    }

    /// 按名称取文本请求头（ASCII 大小写不敏感，取第一个值）。
    pub fn header_text(&self, name: &str) -> Option<&str> {
        self.ctx_.header(name)
    }

    /// 按名称取并解析请求头参数。
    pub fn header<T: TrFromHeaderParam>(&self, name: &str) -> Option<Result<T, HeaderParamError>> {
        self.ctx_
            .header(name)
            .map(TrFromHeaderParam::from_header_value)
    }

    /// 已认证主体；未认证返回 `None`。
    pub fn auth_identity(&self) -> Option<&AuthIdentity> {
        self.ctx_.auth_identity()
    }

    /// 请求级取消令牌。
    pub fn cancel(&self) -> RequestCancel<'_> {
        self.ctx_.cancel()
    }

    /// 是否已经写出回复前缀。
    pub fn reply_written(&self) -> bool {
        self.ctx_.reply_written()
    }

    /// 设置一个待写响应头。
    pub fn set_pending_header(&mut self, name: &str, value: &str) {
        self.ctx_.set_pending_header_text(name, value);
    }

    /// 追加一个待写响应头。
    pub fn add_pending_header(&mut self, name: &str, value: &str) {
        self.ctx_.add_pending_header_text(name, value);
    }
}

/// 一个 controller 的装配期契约。
///
/// `#[rpc(controller = "...")]` 会为 controller 生成该 trait 的实现；服务端使用
/// `RoomController::install_into(router, svc)` 或
/// `RoomController::install_with_middleware(router, svc, middleware)` 即可把 controller
/// 的全部端点接入 router，而不需要知道隐藏模块名。
///
/// `PATTERNS` 是 controller 声明的全部完整路由 pattern，供装配、诊断与后续自省读取；
/// 路径只在 `#[rpc(访问方法 = "...")]` 写一次，调用方不必再次手写字符串常量。
pub trait TrController<C, B = DefaultBump>: Send + Sync + 'static
where
    C: TrConfig<B> + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'static,
{
    /// controller 的基础路径（不含首尾 `/`）；其下所有请求归该 controller 管。
    const CONTROLLER: &'static str;

    /// 本 controller 生成的全部完整路由 pattern。
    const PATTERNS: &'static [&'static str];

    /// 把 controller 的全部端点登记进 router。
    fn install_into<A>(
        router: RadixRouter<C, B>,
        svc: crate::x_deps::mm_ptr::Shared<Self, A>,
    ) -> Result<RadixRouter<C, B>, crate::x_deps::matchit_route::InsertError>
    where
        A: AllocatorClone + Send + Sync + 'static,
        Self: Sized;

    /// 先追加一个中间件，再登记 controller 的全部端点。
    ///
    /// router 只有一条中间件管线，所有已登记和之后登记的端点共享它；本方法只是把
    /// “先 `use_middleware` 再安装”的组装步骤收到 controller 契约上，不改变管线语义。
    fn install_with_middleware<A, M>(
        router: RadixRouter<C, B>,
        svc: crate::x_deps::mm_ptr::Shared<Self, A>,
        middleware: M,
    ) -> Result<RadixRouter<C, B>, crate::x_deps::matchit_route::InsertError>
    where
        A: AllocatorClone + Send + Sync + 'static,
        M: TrMiddleware<C, B> + 'static,
        Self: Sized,
    {
        Self::install_into(router.use_middleware(middleware), svc)
    }
}

/// 在请求头表中按文本键名做 ASCII 大小写不敏感查找，返回第一个文本值。
pub(crate) fn header_text_<'a, A: AllocatorClone>(
    headers: &'a Headers<A>,
    name: &str,
) -> Option<&'a str> {
    headers.iter().find_map(|(key, value)| match key {
        U16OrStr::Str(text) if text.as_str().eq_ignore_ascii_case(name) => value.as_text(),
        _ => Option::None,
    })
}

#[cfg(test)]
mod tests_ {
    use alloc::string::{String, ToString};

    use super::*;
    use crate::CancellationSource;

    /// 测试 `ControllerBase` 委托请求事实与待写响应头操作，并保持头名大小写不敏感。
    /// Test that `ControllerBase` delegates request facts and pending-header writes, with
    /// case-insensitive header lookup.
    ///
    /// - 手段：用固定值构造一个测试上下文，创建 `ControllerBase` 后读取方法、位置、
    ///   路径参数、头、认证身与写入待写头。
    /// - 判断：所有读取值符合预设；大小写不同的头名命中同一值；待写头写入被记录。
    ///
    /// - Means: construct a test context with fixed values, build `ControllerBase`, read
    ///   method/location/path/header/identity and write a pending header.
    /// - Verdict: every read matches the preset; differently-cased names hit the same
    ///   header; pending-header writes are recorded.
    #[test]
    fn controller_base_delegates_request_facts_() {
        struct FakeContext_ {
            identity_: AuthIdentity,
            source_: CancellationSource,
            pending_: Option<(String, String)>,
        }

        impl TrControllerContext for FakeContext_ {
            fn method(&self) -> AccessMethod {
                AccessMethod::View
            }

            fn location(&self) -> &str {
                "/rooms/42"
            }

            fn route_param(&self, name: &str) -> Option<&str> {
                (name == "room_id").then_some("42")
            }

            fn header(&self, name: &str) -> Option<&str> {
                name.eq_ignore_ascii_case("x-trace-id").then_some("trace-1")
            }

            fn auth_identity(&self) -> Option<&AuthIdentity> {
                Option::Some(&self.identity_)
            }

            fn cancel(&self) -> RequestCancel<'_> {
                self.source_.child_token()
            }

            fn reply_written(&self) -> bool {
                false
            }

            fn set_pending_header_text(&mut self, name: &str, value: &str) {
                self.pending_ = Option::Some((name.to_string(), value.to_string()));
            }

            fn add_pending_header_text(&mut self, _name: &str, _value: &str) {}
        }

        let identity_ = AuthIdentity::new(b"alice", ["room:read"]);
        let mut fake_ = FakeContext_ {
            identity_,
            source_: CancellationSource::new(),
            pending_: Option::None,
        };
        {
            let mut base_ = ControllerBase { ctx_: &mut fake_ };
            assert_eq!(base_.method(), AccessMethod::View);
            assert_eq!(base_.location(), "/rooms/42");
            assert_eq!(base_.route_param("room_id"), Option::Some("42"));
            assert_eq!(
                base_.route_param_typed::<u64>("room_id"),
                Option::Some(Result::Ok(42u64))
            );
            assert_eq!(base_.header_text("X-Trace-Id"), Option::Some("trace-1"));
            assert_eq!(
                base_
                    .header::<u64>("x-trace-id")
                    .map(|result| result.is_err()),
                Option::Some(true)
            );
            assert!(base_.auth_identity().is_some());
            assert!(!base_.reply_written());
            base_.set_pending_header("x-answer", "42");
        }
        assert_eq!(
            fake_.pending_,
            Option::Some(("x-answer".to_string(), "42".to_string()))
        );
    }

    /// 测试请求头表按文本键名进行 ASCII 大小写不敏感查找并取第一个值。
    /// Test that the header table lookup is ASCII case-insensitive and takes the first value.
    ///
    /// - 手段：向头表写入 `X-Trace-Id` 的两个文本值，再用不同大小写查询。
    /// - 判断：两种大小写都命中第一个值；不存在的头返回 `None`。
    ///
    /// - Means: write two text values under `X-Trace-Id`, then query with different cases.
    /// - Verdict: both cases return the first value; an absent header yields `None`.
    #[test]
    fn header_lookup_is_case_insensitive_() {
        use alloc::alloc::Global;

        let mut headers = Headers::<Global>::new_in(Global);
        headers.add_text_named("X-Trace-Id", "first");
        headers.add_text_named("X-Trace-Id", "second");
        assert_eq!(header_text_(&headers, "x-trace-id"), Option::Some("first"));
        assert_eq!(header_text_(&headers, "X-TRACE-ID"), Option::Some("first"));
        assert_eq!(header_text_(&headers, "missing"), Option::None);
    }
}
