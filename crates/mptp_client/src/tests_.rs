//! `mptp_client` 的插件系统单元测试。
//!
//! # Unit tests for the plugin framework
//!
//! These tests cover the GAT manager views, default no-op plugins, cookie plugin
//! attach/apply and the default attempt policy.

use alloc::alloc::Global;
use core::time::Duration;

use abs_cancel::{NonCancellableToken, TrMayCancel};
use abs_mm::CoreAlloc;
use abs_mptp::{
    auth::AuthChallengeError,
    cookies::Expiration,
    spec::{Status, StdHeaderKey},
};
use mm_ptr::Shared;
use mptp_wire::{
    Headers,
    auth::{AuthChallenge, auth_challenge_to_header_val},
    cookies::{
        CookieKey, CookieValue, InMemCookiesJar, SetCookieDirective,
        set_cookie_directive_to_header_val,
    },
};

use crate::{
    cookies_::{MptpCookiePlugin, NoCookies, TrMptpCookiesPlugin},
    credentials_::{MptpTokenCredentialsPlugin, NoCredentials, TrMptpCredentialsPlugin},
    manager_::TrMptpPluginsManager,
    policy_::{
        AttemptAction, AttemptController, AttemptObservation, AttemptPlan, AuthAttemptPolicyPlugin,
        CredentialError, CredentialRequest, NoCredentialManager, OperationCapabilities,
    },
};

/// 测试 cookie 插件能把 `Set-Cookie` 应用到共享 jar 并在下次请求挂上 `Cookie` 头。
/// Test that the cookie plugin applies `Set-Cookie` to a shared jar and attaches `Cookie`
/// on the next request.
///
/// - 手段：用 `Shared<InMemCookiesJar>` 构造插件，先把 `Set-Cookie` 头交给
///   `apply_set_cookie_async`，再对同一目标调用 `attach_cookie_async`。
/// - 判断：两步都返回 `Ok`，且请求头表中出现 `Cookie` 键。
///
/// - Means: build the plugin over `Shared<InMemCookiesJar>`, pass a `Set-Cookie` header to
///   `apply_set_cookie_async`, then call `attach_cookie_async` for the same target.
/// - Verdict: both calls return `Ok`, and the request header map contains `Cookie`.
#[tokio::test]
async fn cookie_plugin_attaches_and_applies_() {
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let plugin = MptpCookiePlugin::new(jar, Some("api.example.com"), true);
    let target = plugin
        .cookie_target("/api/me")
        .expect("配置了默认 host 时应生成目标");
    let directive = SetCookieDirective::new(
        CookieKey::from_text("sid", Global),
        CookieValue::from_num(42u16),
        Expiration::Session,
        true,
    )
    .with_path("/", Global);
    let value =
        set_cookie_directive_to_header_val(&directive, Global).expect("Set-Cookie 应能编码");
    let mut response_headers = Headers::new_in(Global);
    response_headers.add(StdHeaderKey::Set_Cookie, value);
    plugin
        .apply_set_cookie_async(&target, Duration::ZERO, &response_headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应用 Set-Cookie 应成功");
    let mut request_headers = Headers::new_in(Global);
    plugin
        .attach_cookie_async(&target, Duration::ZERO, &mut request_headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("挂载 Cookie 应成功");
    assert!(request_headers.try_get_val(StdHeaderKey::Cookie).is_some());
}

/// 测试弱引用 jar 在原始 `Shared` 被释放后按无 cookie 子系统处理，不报错也不挂头。
/// Test that a weak jar handle degrades to no-op after the original `Shared` is dropped.
///
/// - 手段：由 `Shared` 降级构造插件后 drop 原始 `Shared`，再调用 attach/apply。
/// - 判断：两个钩子都返回 `Ok`，且请求头表没有 `Cookie` 键。
///
/// - Means: construct the plugin from a downgraded handle, drop the original `Shared`, then
///   call attach/apply.
/// - Verdict: both hooks return `Ok` and the request header map has no `Cookie`.
#[tokio::test]
async fn weak_cookie_plugin_degrades_after_strong_drop_() {
    let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
    let weak = Shared::downgrade(&jar);
    let plugin = MptpCookiePlugin::from_weak(weak, Some("api.example.com"), true);
    drop(jar);
    let target = plugin
        .cookie_target("/api/me")
        .expect("默认 host 不依赖 jar 存活");
    let mut request_headers = Headers::new_in(Global);
    let mut response_headers = Headers::new_in(Global);
    plugin
        .attach_cookie_async(&target, Duration::ZERO, &mut request_headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("弱引用失效时应无害返回");
    plugin
        .apply_set_cookie_async(&target, Duration::ZERO, &response_headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("弱引用失效时应无害返回");
    assert!(request_headers.try_get_val(StdHeaderKey::Cookie).is_none());
    let _ = &mut response_headers;
}

/// 测试默认 credential 插件从标准 `Auth_Challenge` 头提取挑战。
/// Test that the default credential plugin extracts the standard `Auth_Challenge` header.
///
/// - 手段：把 `InvalidToken` 挑战编码为头值并放入响应头，调用 `observe_response`。
/// - 判断：返回的观察包含同一错误分类的挑战。
///
/// - Means: encode an `InvalidToken` challenge as a header value, put it in the response
///   headers, and call `observe_response`.
/// - Verdict: the returned observation contains a challenge with the same error kind.
#[test]
fn token_credentials_plugin_observes_challenge_() {
    let challenge =
        AuthChallenge::new(AuthChallengeError::InvalidToken, Global).with_realm("realm-a", Global);
    let value = auth_challenge_to_header_val(&challenge, Global).expect("Auth_Challenge 应能编码");
    let mut headers = Headers::new_in(Global);
    headers.add(StdHeaderKey::Auth_Challenge, value);
    let plugin = MptpTokenCredentialsPlugin::new(NoCredentialManager);
    let observation = plugin.observe_response("/api", Status::Unauthorized, Some(&headers));
    assert_eq!(
        observation.challenge().map(AuthChallenge::error),
        Some(AuthChallengeError::InvalidToken)
    );
}

/// 测试 `NoCredentials` 的获取请求返回未配置错误且不产生观察。
/// Test that `NoCredentials` reports an unavailable manager and produces no observation.
///
/// - 手段：调用 `observe_response` 与 `acquire_async`。
/// - 判断：观察为 `None`，获取结果为 `Err(CredentialError::Unavailable)`。
///
/// - Means: call `observe_response` and `acquire_async`.
/// - Verdict: the observation is `None` and acquisition returns `Unavailable`.
#[tokio::test]
async fn no_credentials_is_harmless_() {
    let plugin = NoCredentials;
    assert_eq!(
        plugin.observe_response::<Global>("/api", Status::Ok, None),
        crate::MptpCredentialObservation::None
    );
    let request = CredentialRequest::new(AuthChallengeError::MissingToken, None, &[], None, None);
    let result = plugin
        .acquire_async(&request, 0u64)
        .may_cancel_with(NonCancellableToken::new())
        .await;
    assert_eq!(result, Result::Err(CredentialError::Unavailable));
}

/// 测试插件管理器 GAT 槽位可以是拥有所有权的默认视图，不依赖 manager 内部借用。
/// Test that GAT slots may be owned default views and need not borrow manager internals.
///
/// - 手段：定义一个 manager，其三个 GAT 槽位都直接返回默认插件类型。
/// - 判断：框架允许该实现编译并可通过槽位调用默认 no-op 行为。
///
/// - Means: define a manager whose three GAT slots return the default plugin types by
///   value.
/// - Verdict: the implementation compiles and the default no-op behavior is callable.
#[test]
fn manager_slots_may_be_owned_views_() {
    struct OwnedViewManager_;

    impl TrMptpPluginsManager for OwnedViewManager_ {
        type Cookies<'a>
            = NoCookies
        where
            Self: 'a;

        type Credentials<'a>
            = NoCredentials
        where
            Self: 'a;

        type AttemptPolicy<'a>
            = AuthAttemptPolicyPlugin
        where
            Self: 'a;

        fn cookies(&self) -> Self::Cookies<'_> {
            NoCookies
        }

        fn credentials(&self) -> Self::Credentials<'_> {
            NoCredentials
        }

        fn attempt_policy(&self) -> Self::AttemptPolicy<'_> {
            AuthAttemptPolicyPlugin
        }
    }

    let manager = OwnedViewManager_;
    assert!(manager.cookies().cookie_target("/api").is_none());
    assert_eq!(manager.credentials().epoch(), 0u64);
}

/// 测试默认尝试策略只在可重放幂等预算内对 401 缺失/无效凭据请求获取，403 不重试。
/// Test that the default attempt policy requests credentials only for retryable 401
/// challenges inside an idempotent replay budget, and never for 403.
///
/// - 手段：用幂等 unary 计划构造控制器，对 401 `MissingToken`（未用/已用认证重试）与
///   403 观察分别调用 `decide`。
/// - 判断：首次 401 返回获取凭据动作；认证重试已用与 403 都返回 `Return`。
///
/// - Means: build the controller from an idempotent unary plan and call `decide` for a 401
///   `MissingToken` (before/after auth retry) and a 403 observation.
/// - Verdict: the first 401 requests credentials; a used auth retry and 403 return.
#[test]
fn default_attempt_policy_respects_budget_and_status_() {
    let plan = AttemptPlan::from_capabilities(OperationCapabilities::unary_idempotent());
    assert_eq!(plan.max_attempts(), 2u32);
    let controller = AttemptController::new(plan, AuthAttemptPolicyPlugin);
    let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global);
    let unauthorized = AttemptObservation::remote(Status::Unauthorized, Some(challenge));
    assert!(matches!(
        controller.decide(&unauthorized, 1u32, false),
        AttemptAction::AcquireCredentialThenRetry { .. }
    ));
    assert!(matches!(
        controller.decide(&unauthorized, 1u32, true),
        AttemptAction::Return
    ));
    let forbidden = AttemptObservation::remote(Status::Forbidden, None);
    assert!(matches!(
        controller.decide(&forbidden, 1u32, false),
        AttemptAction::Return
    ));
}
