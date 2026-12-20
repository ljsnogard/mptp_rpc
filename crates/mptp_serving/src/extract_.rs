//! 从请求上下文提取强类型参数。
//!
//! 提取器把「中间件写入的请求状态 / 路由 / 头 / Cookie」转成业务方法参数，业务代码不
//! 需要拿原始 [`MptpContext`] 或重新解析请求。当前版本落地 `TrFromRequestParts`：只读
//! 请求上下文、不消费请求体。异步请求体提取（`TrFromRequestBody`）留待与 codec 迁移一起
//! 设计，避免在服务端框架里复制 `rpc_core_v1` 的解码逻辑。
//!
//! # `extract_`: typed request-part extractors
//!
//! Extractors turn request-scoped state (for example the identity written by
//! `AuthMiddleware`) into business-method parameters, so handlers do not touch raw
//! `MptpContext` or re-parse credentials. This version covers `TrFromRequestParts`; the
//! asynchronous body extractor is intentionally deferred to the codec migration.

use abs_mptp::spec::Status;
use bumplist_alloc::TrBumpListAlloc;
use core::{alloc::AllocatorClone, any::Any, ops::Deref};
use mptp_smux::serving::config::TrConfig;

use super::{AuthIdentity, MptpContext};
use crate::{DefaultBump, x_deps::abs_mptp};

/// 一次参数提取被拒绝时的结构化原因。
///
/// 提取器通过 [`TrExtractionRejection`] 把拒绝映射成响应状态；业务输入非法通常是
/// [`ExtractionError::BadRequest`]，认证缺失是 [`ExtractionError::Unauthorized`]，而
/// 框架装配遗漏了必需状态属于 [`ExtractionError::Internal`]。消息只用于框架/日志，不
/// 应直接暴露敏感细节。
///
/// # Examples
///
/// ```
/// use mptp_serving::{ExtractionError, TrExtractionRejection};
/// use mptp_serving::x_deps::abs_mptp::spec::Status;
///
/// let error = ExtractionError::BadRequest("缺少请求头");
/// assert_eq!(error.status(), Status::BadRequest);
/// assert_eq!(TrExtractionRejection::message(&error), "缺少请求头");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExtractionError {
    /// 客户端输入非法（例如必需请求头缺失/格式错误）。
    BadRequest(&'static str),

    /// 需要认证身份但当前请求没有已认证主体。
    Unauthorized(&'static str),

    /// 服务端装配或框架不变量缺失。
    Internal(&'static str),
}

impl ExtractionError {
    /// 提取失败的响应状态。
    pub const fn status(&self) -> Status {
        match self {
            ExtractionError::BadRequest(_) => Status::BadRequest,
            ExtractionError::Unauthorized(_) => Status::Unauthorized,
            ExtractionError::Internal(_) => Status::InternalServerError,
        }
    }

    /// 提取失败的诊断消息。
    pub const fn message(&self) -> &'static str {
        match self {
            ExtractionError::BadRequest(message)
            | ExtractionError::Unauthorized(message)
            | ExtractionError::Internal(message) => message,
        }
    }
}

/// 提取拒绝到响应状态的映射契约。
///
/// 宏生成的 handler / dispatcher 只需要调用 `status()` 与 `message()`，不关心具体提取器
/// 的拒绝类型。自定义提取器可以实现本 trait 来映射自己的错误形状。
///
/// # Examples
///
/// ```
/// use mptp_serving::{ExtractionError, TrExtractionRejection};
/// use mptp_serving::x_deps::abs_mptp::spec::Status;
///
/// fn map_status(error: &ExtractionError) -> Status {
///     TrExtractionRejection::status(error)
/// }
///
/// assert_eq!(map_status(&ExtractionError::Internal("装配缺失")), Status::InternalServerError);
/// ```
pub trait TrExtractionRejection {
    /// 提取失败对应的 MPTP 响应状态。
    fn status(&self) -> Status;

    /// 提取失败的诊断消息。
    fn message(&self) -> &str;
}

impl TrExtractionRejection for ExtractionError {
    fn status(&self) -> Status {
        ExtractionError::status(self)
    }

    fn message(&self) -> &str {
        ExtractionError::message(self)
    }
}

/// 请求组件提取契约。
///
/// 「组件」指不消费请求体的参数来源：认证身份、请求作用域状态、连接/应用作用域服务、
/// 路由参数、头/Cookie 等。提取是只读的，不修改上下文；它不要求 `Send`，与当前
/// handler / middleware future 的 `!Send` 结论一致。
///
/// `C` 是服务端配置类型，`B` 是请求/装配分配器；在业务方法里提取器类型本身通常由宏
/// 根据参数类型调用，不需要手写泛型实现。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
/// use mptp_serving::{AuthIdentity, TrFromRequestParts};
/// use mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc;
/// use mptp_serving::x_deps::mptp_smux::serving::config::TrConfig;
///
/// fn assert_auth_identity_extractable<C, B>()
/// where
///     C: TrConfig<B>,
///     B: TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
///     AuthIdentity: TrFromRequestParts<C, B>,
/// {
/// }
/// ```
pub trait TrFromRequestParts<C, B = DefaultBump>: Sized
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 提取失败的拒绝类型。
    type Rejection: TrExtractionRejection;

    /// 从只读请求上下文提取一个值。
    fn from_request_parts(ctx: &MptpContext<'_, C, B>) -> Result<Self, Self::Rejection>;
}

/// 认证身份可直接作为 handler / service 方法的参数提取。
///
/// `AuthMiddleware` 验证成功后把 [`AuthIdentity`] 写入请求作用域；本实现从请求作用域按
/// 类型读取它。未认证时返回 [`ExtractionError::Unauthorized`]，正常路径下认证中间件已在
/// 业务 handler 之前短路了未认证请求。
impl<C, B> TrFromRequestParts<C, B> for AuthIdentity
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    type Rejection = ExtractionError;

    fn from_request_parts(ctx: &MptpContext<'_, C, B>) -> Result<Self, Self::Rejection> {
        ctx.request_state()
            .get::<AuthIdentity>()
            .cloned()
            .ok_or(ExtractionError::Unauthorized("缺少已认证主体"))
    }
}

/// 从应用作用域提取出的可克隆服务值。
///
/// 应用服务存放在 [`AppServices`](crate::AppServices) 中；业务方法可以把参数声明为
/// `App<T>` 让生成的 handler 通过 [`TrFromRequestParts`] 注入。`T` 需要实现 `Clone`：
/// 提取产物是拥有所有权的快照（通常就是 `Arc<...>` 句柄），这样业务方法不需要持有对
/// context 的借用，也不会与后续写回复的 `&mut` 借用冲突。不可克隆的服务请在装配期用
/// 构造注入传给 handler / service 实例。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
/// use mptp_serving::{App, TrFromRequestParts};
/// use mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc;
/// use mptp_serving::x_deps::mptp_smux::serving::config::TrConfig;
///
/// fn assert_app_extractable<C, B>()
/// where
///     C: TrConfig<B>,
///     B: TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
///     App<u64>: TrFromRequestParts<C, B>,
/// {
/// }
/// ```
pub struct App<T> {
    /// 从应用作用域取出的拥有所有权值。
    value_: T,
}

impl<T> App<T> {
    /// 取回包装值。
    pub fn into_inner(self) -> T {
        self.value_
    }
}

impl<T> Deref for App<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value_
    }
}

impl<C, B, T> TrFromRequestParts<C, B> for App<T>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    T: Any + Clone + Send + Sync + 'static,
{
    type Rejection = ExtractionError;

    fn from_request_parts(ctx: &MptpContext<'_, C, B>) -> Result<Self, Self::Rejection> {
        ctx.app_services()
            .get::<T>()
            .cloned()
            .map(|value_| App { value_ })
            .ok_or(ExtractionError::Internal("缺少应用作用域服务"))
    }
}

/// 从连接作用域提取出的可克隆服务值。
///
/// 与 [`App`] 相同，但读取 [`ConnectionServices`](crate::ConnectionServices)；每连接服务
/// 随连接结束，适合订阅表、连接身份等跨请求共享句柄。值通常也是 `Arc<...>`，因此提取
/// 只是引用计数快照。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
/// use mptp_serving::{Conn, TrFromRequestParts};
/// use mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc;
/// use mptp_serving::x_deps::mptp_smux::serving::config::TrConfig;
///
/// fn assert_conn_extractable<C, B>()
/// where
///     C: TrConfig<B>,
///     B: TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
///     Conn<u64>: TrFromRequestParts<C, B>,
/// {
/// }
/// ```
pub struct Conn<T> {
    /// 从连接作用域取出的拥有所有权值。
    value_: T,
}

impl<T> Conn<T> {
    /// 取回包装值。
    pub fn into_inner(self) -> T {
        self.value_
    }
}

impl<T> Deref for Conn<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value_
    }
}

impl<C, B, T> TrFromRequestParts<C, B> for Conn<T>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    T: Any + Clone + Send + Sync + 'static,
{
    type Rejection = ExtractionError;

    fn from_request_parts(ctx: &MptpContext<'_, C, B>) -> Result<Self, Self::Rejection> {
        ctx.connection_services()
            .get::<T>()
            .cloned()
            .map(|value_| Conn { value_ })
            .ok_or(ExtractionError::Internal("缺少连接作用域服务"))
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试提取拒绝状态映射保持稳定。
    /// Test that extraction rejection status mapping stays stable.
    ///
    /// - 手段：分别构造错误、未认证与内部三类拒绝。
    /// - 判断：`status()` 与 `message()` 返回各自映射的状态与消息。
    ///
    /// - Means: construct bad-request, unauthorized and internal rejections.
    /// - Verdict: `status()` and `message()` return the corresponding status and message.
    #[test]
    fn extraction_error_mapping_() {
        let bad = ExtractionError::BadRequest("bad");
        assert_eq!(bad.status(), Status::BadRequest);
        assert_eq!(bad.message(), "bad");

        let unauthorized = ExtractionError::Unauthorized("missing");
        assert_eq!(unauthorized.status(), Status::Unauthorized);
        assert_eq!(unauthorized.message(), "missing");

        let internal = ExtractionError::Internal("assembly");
        assert_eq!(internal.status(), Status::InternalServerError);
        assert_eq!(internal.message(), "assembly");
    }
}
