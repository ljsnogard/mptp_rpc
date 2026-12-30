//! 默认 Head 自省中间件：没有显式 `Head` 端点时按调用者报告可用方法集合。
//!
//! 对应参考应用 `DefaultHeadIntrospectionMiddleware`：当请求是 `Head`、路径命中但没有任何
//! 端点接受 `Head`（路由结果为 [`RouteResultKind::MethodNotAllowed`]）时，枚举该路径上的
//! 候选端点，按调用者凭据对每个候选做**端点级**授权评估（复用 [`RequireAuth`] 元数据与
//! [`TrAuthVerifier`]），把可用方法集合写进专用临时响应头
//! [`K_TMP_AVAILABLE_METHODS_HEADER_KEY`]（`0x009F`，文本名
//! [`K_TMP_AVAILABLE_METHODS_HEADER_NAME`]），返回 `200 OK` 无体回复。
//!
//! 边界（与参考应用及项目已确认口径一致）：
//!
//! - **不执行任何 handler**、不做资源级授权、不解析具体资源；
//! - 不写 `Auth_Challenge`、不向 [`RequestState`](crate::RequestState) 写入身份；
//! - 显式 `Head` 端点优先：路由结果为 [`RouteResultKind::Matched`] 时本中间件直接放行；
//! - 路径未命中（[`RouteResultKind::Root`]）不介入，仍交给根兜底（通常是 404）；
//! - 可用方法集合始终至少包含 `HEAD`；调用者无权访问的候选方法不会出现；
//! - 只有显式装配（`use_middleware`）才生效；未装配时 `Head` 对无显式 `Head` 的路径仍
//!   返回 `405 + Allow(0x009E)`。
//!
//! 输出头是本轮确认的**临时数字头**，与 405 的临时 `Allow` 头语义不同：`Allow` 是路径静态
//! 方法并集，`Available_Methods` 是调用者感知的端点级过滤结果；协议后续若分配正式标准头键
//! 再替换常量。
//!
//! # `head_introspection_`: caller-aware default Head introspection
//!
//! Opt-in middleware for `Head` on paths that have no explicit `Head` endpoint. It enumerates
//! candidate endpoints on the winning path, evaluates each endpoint's [`RequireAuth`] metadata
//! against the caller (one credential verification), and replies `200 OK` with a body-less
//! response carrying the caller-visible method set in the temporary `0x009F` header. It never
//! runs a handler and never does resource-level authorization.

use core::alloc::AllocatorClone;

use bumplist_alloc::TrBumpListAlloc;
use mptp_smux::{
    HeaderKey, HeaderVal, MethodSet, ServeError,
    serving::{K_TMP_AVAILABLE_METHODS_HEADER_KEY, config::TrConfig},
};

use crate::{
    Endpoint, MptpContext, TrAuthVerifier, TrMiddleware, TrMiddlewareNext,
    auth::{AuthDecision, RequireAuth, authenticate_headers_async},
    context_::RouteResultKind,
    router_::RouteCandidates,
    x_deps::abs_mptp::spec::{Status, StdHeaderKey, access_method::AccessMethod},
};

/// 默认 Head 自省中间件。
///
/// 用 `RadixRouter::use_middleware` 显式装配（建议放在观测中间件之后、认证/授权中间件附近）。
/// 触发条件：请求方法是 `Head`、路由结果为 [`RouteResultKind::MethodNotAllowed`]（路径命中
/// 但没有端点接受 `Head`）、且候选端点视图可用。显式 `Head` 端点、路径未命中的 Root 兜底
/// 与非 `Head` 请求都直接放行。
///
/// 对每个候选端点读取 [`RequireAuth`] 元数据：无该元数据的端点对任何调用者可用；有则要求
/// 调用者已认证且具备全部所需 scope。凭据每请求只提取/验证一次（复用
/// [`AuthMiddleware`](crate::AuthMiddleware) 的验证逻辑），不执行 handler。
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
/// use mptp_serving::{
///     AuthCredentials, AuthDecision, HeadIntrospectionMiddleware, SyncVerifier,
/// };
///
/// let middleware = HeadIntrospectionMiddleware::new(SyncVerifier::new(
///     |_credentials: &AuthCredentials| AuthDecision::Missing,
/// ));
/// let _ = middleware;
/// ```
pub struct HeadIntrospectionMiddleware<V> {
    /// 凭据验证器；与 `AuthMiddleware` 共用同一套 `TrAuthVerifier`。
    verifier_: V,
}

impl<V> HeadIntrospectionMiddleware<V> {
    /// 用凭据验证器构造中间件。
    pub const fn new(verifier: V) -> Self {
        HeadIntrospectionMiddleware {
            verifier_: verifier,
        }
    }

    /// 取回凭据验证器。
    pub const fn verifier(&self) -> &V {
        &self.verifier_
    }
}

impl<C, B, V> TrMiddleware<C, B> for HeadIntrospectionMiddleware<V>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    V: TrAuthVerifier<B>,
{
    async fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x Endpoint<C, B>,
        ctx: &'x mut MptpContext<'f, C, B>,
        next: &'x mut dyn TrMiddlewareNext<'f, C, B>,
    ) -> Result<Option<Status>, ServeError>
    where
        'f: 'x,
    {
        // 只有「路径命中、没有显式 Head 端点」的 Head 请求才进入自省。
        if ctx.method() != AccessMethod::Head
            || ctx.route_kind() != RouteResultKind::MethodNotAllowed
        {
            return next.next(&mut *ctx).await;
        }
        // 候选视图不可用（自定义 matcher 未实现候选查询等）：退化为普通 405。
        let has_candidates = ctx.route_candidates().is_some();
        if !has_candidates {
            return next.next(&mut *ctx).await;
        }
        // 先只判断是否需要调用验证器，避免在跨 `.await` 时持有候选视图借用。
        let needs_auth = {
            let Some(candidates) = ctx.route_candidates() else {
                return next.next(&mut *ctx).await;
            };
            candidates
                .endpoints()
                .iter()
                .any(|endpoint| endpoint.metadata().get::<RequireAuth>().is_some())
        };
        let decision = if needs_auth {
            Some(authenticate_headers_async(&self.verifier_, ctx.headers()).await)
        } else {
            Option::None
        };
        // 重新借用候选视图，计算调用者可见的方法集合；借用在本块结束时释放。
        let Some(allowed) = ({
            let Some(candidates) = ctx.route_candidates() else {
                return next.next(&mut *ctx).await;
            };
            Some(caller_allowed_methods_(candidates, decision.as_ref()))
        }) else {
            return next.next(&mut *ctx).await;
        };
        // 写 200 + 无体 + 临时结构头；不进入终端 405 处理器。
        let text = allowed.to_allow_value();
        let alloc = ctx.session().allocator();
        let Result::Ok(header_key) = StdHeaderKey::try_from(K_TMP_AVAILABLE_METHODS_HEADER_KEY)
        else {
            // 0x009F 必须留在 `abs_mptp` 白名单里；万一被移除，上报框架错误而不是静默丢头。
            return Result::Err(ServeError::Target {
                detail: "临时可用方法头键 0x009F 未登记进 abs_mptp 白名单".into(),
            });
        };
        let mut response = ctx.response(Status::Ok);
        response.header(
            HeaderKey::<B>::from(header_key),
            HeaderVal::from_text(text.as_str(), alloc),
        );
        response.no_body_async().await?;
        Result::Ok(Option::None)
    }
}

/// 计算调用者可见的方法集合：始终包含 `HEAD`，再加入通过端点级授权的候选端点方法。
///
/// Compute the caller-visible method set: always `HEAD` plus the methods of candidate
/// endpoints that pass endpoint-level authorization.
fn caller_allowed_methods_<C, B>(
    candidates: &RouteCandidates<'_, C, B>,
    decision: Option<&AuthDecision>,
) -> MethodSet
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    candidates.endpoints().iter().fold(
        // Head 对任意存在的资源总是可用（与参考实现初始集合一致）。
        MethodSet::HEAD,
        |allowed, endpoint| {
            let permitted = match endpoint.metadata().get::<RequireAuth>() {
                Option::None => true,
                Option::Some(require) => require_allows_(require, decision),
            };
            if permitted {
                allowed.union(endpoint.methods())
            } else {
                allowed
            }
        },
    )
}

/// 单个端点的 `RequireAuth` 是否允许当前认证决策。
///
/// 无 `RequireAuth` 的端点在调用点直接放行；这里只处理带要求的端点：只有验证器给出
/// `Authenticated(identity)` 且身份具备全部所需 scope 才允许（空 scope 列表表示只要求已
/// 认证）。`Missing` / `Invalid` / `InsufficientScope` 一律不允许。
fn require_allows_(require: &RequireAuth, decision: Option<&AuthDecision>) -> bool {
    match decision {
        Option::Some(AuthDecision::Authenticated(identity)) => require
            .scopes()
            .iter()
            .all(|scope| identity.has_scope(scope)),
        _ => false,
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试端点级授权判定：仅已认证且满足全部 scope 时允许。
    /// Test endpoint-level authorization: only authenticated callers with every scope pass.
    ///
    /// - 手段：构造 `RequireAuth::new(&["read"])`，分别传入已认证 `read` 身份、已认证
    ///   无 scope 身份、以及缺失/非法验证决策。
    /// - 判断：只有具备 `read` 的已认证身份返回 `true`；空 scope 要求的端点对已认证身份
    ///   放行，但缺失/非法决策永远不放行。
    ///
    /// - Means: build `RequireAuth::new(&["read"])` and pass an authenticated identity with
    ///   `read`, one without it, and missing/invalid decisions.
    /// - Verdict: only the authenticated identity with `read` passes; an empty scope list
    ///   accepts any authenticated identity, while missing/invalid never pass.
    #[test]
    fn require_allows_checks_authentication_and_scopes_() {
        use crate::AuthIdentity;

        let require = RequireAuth::new(&["read"]);
        let with_scope = AuthDecision::Authenticated(AuthIdentity::new(b"alice", ["read"]));
        let without_scope = AuthDecision::Authenticated(AuthIdentity::new(b"bob", ["other"]));

        assert!(require_allows_(&require, Some(&with_scope)));
        assert!(!require_allows_(&require, Some(&without_scope)));
        assert!(!require_allows_(&require, Some(&AuthDecision::Missing)));
        assert!(!require_allows_(&require, Some(&AuthDecision::Invalid)));
        assert!(!require_allows_(
            &require,
            Some(&AuthDecision::InsufficientScope)
        ));
        assert!(!require_allows_(&require, Option::None));

        let authenticated_only = RequireAuth::new(&[]);
        assert!(require_allows_(&authenticated_only, Some(&with_scope)));
        assert!(!require_allows_(
            &authenticated_only,
            Some(&AuthDecision::Missing)
        ));
    }
}
