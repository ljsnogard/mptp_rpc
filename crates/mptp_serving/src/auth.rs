//! 服务端认证、授权与结构化挑战。
//!
//! 这组能力复用现有 [`TrMiddleware`](crate::TrMiddleware) / [`Pipeline`](crate::Pipeline) /
//! [`EndpointMetadata`](crate::EndpointMetadata)：端点通过 [`RequireAuth`] 元数据声明
//! 受保护资源，[`AuthMiddleware`] 在业务 handler 执行前完成凭据提取、验证与 scope 检查，
//! 失败时把 `Auth_Challenge` 头挂到 pending response headers 并短路成 401/403。
//!
//! # `auth`: server-side authentication, authorization and challenges
//!
//! Authentication reuses the existing middleware pipeline. Endpoints declare
//! [`RequireAuth`] metadata; [`AuthMiddleware`] extracts credentials, verifies them and
//! checks scopes before the business handler runs, short-circuiting with a structured
//! `Auth_Challenge` on 401/403.

use alloc::{
    string::{String as StdString, ToString},
    vec::Vec,
};
use core::alloc::AllocatorClone;

use abs_cancel::TrMayCancel;
use abs_mptp::{
    auth::AuthChallengeError,
    cookies::{K_AUTH_TOKEN_COOKIE_KEY, Expiration},
    spec::{Status, StdHeaderKey},
};
use bumplist_alloc::TrBumpListAlloc;
use mptp_wire::{
    Headers,
    auth::{AuthChallenge, auth_challenge_to_header_val},
    cookies::{
        AuthToken, CookieError, CookieKey, CookieValue, SetCookieDirective,
        auth_token_from_cookie_value, auth_token_to_cookie_value,
        cookie_header_from_header_val_in, set_cookie_directive_to_header_val,
    },
};
use mptp_smux::ServeError;

use crate::{
    Endpoint, MiddlewareFuture, MptpContext, TrMiddleware, TrMiddlewareNext,
    bump_future_,
    x_deps::{abs_cancel, abs_mptp, mptp_wire, mptp_smux},
};

/// 受保护端点的认证要求元数据。
///
/// 公共端点不挂本元数据；受保护端点挂上后由 [`AuthMiddleware`] 读取。`scopes` 是
/// 精确匹配的权限范围字符串，空列表表示只要求已认证。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequireAuth {
    /// 可选认证域。
    realm_: Option<&'static str>,

    /// 所需权限范围。
    scopes_: &'static [&'static str],

    /// 可选认证方式名称。
    scheme_: Option<&'static str>,

    /// 可选登录资源位置。
    login_location_: Option<&'static str>,
}

impl RequireAuth {
    /// 构造一个只要求认证（不要求特定 scope）的元数据。
    pub const fn new(scopes: &'static [&'static str]) -> Self {
        RequireAuth {
            realm_: None,
            scopes_: scopes,
            scheme_: None,
            login_location_: None,
        }
    }

    /// 设置认证域。
    pub const fn with_realm(mut self, realm: &'static str) -> Self {
        self.realm_ = Some(realm);
        self
    }

    /// 设置认证方式名称。
    pub const fn with_scheme(mut self, scheme: &'static str) -> Self {
        self.scheme_ = Some(scheme);
        self
    }

    /// 设置登录资源位置。
    pub const fn with_login_location(mut self, location: &'static str) -> Self {
        self.login_location_ = Some(location);
        self
    }

    /// 可选认证域。
    pub const fn realm(&self) -> Option<&'static str> {
        self.realm_
    }

    /// 所需权限范围。
    pub const fn scopes(&self) -> &'static [&'static str] {
        self.scopes_
    }

    /// 可选认证方式名称。
    pub const fn scheme(&self) -> Option<&'static str> {
        self.scheme_
    }

    /// 可选登录资源位置。
    pub const fn login_location(&self) -> Option<&'static str> {
        self.login_location_
    }
}

/// 凭据来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthCredentialSource {
    /// 来自显式 `Authorization` 请求头。
    Authorization,

    /// 来自 `mptp.auth_token` cookie。
    AuthTokenCookie,
}

/// 从请求中提取到的凭据。
#[derive(Clone)]
pub struct AuthCredentials<B = mptp_smux::BumpListAlloc>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 不透明 token 字节。
    token_: Vec<u8, B>,

    /// 凭据来源。
    source_: AuthCredentialSource,
}

impl<B> AuthCredentials<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 由显式 `Authorization` 头的文本字节构造。
    pub const fn from_authorization(token: Vec<u8, B>) -> Self {
        AuthCredentials {
            token_: token,
            source_: AuthCredentialSource::Authorization,
        }
    }

    /// 由 AuthToken cookie 的 token 字节构造，字节复制到 `alloc`。
    pub fn from_auth_token(token: &[u8], alloc: B) -> Self {
        let mut token_ = Vec::with_capacity_in(token.len(), alloc);
        token_.extend_from_slice(token);
        AuthCredentials {
            token_,
            source_: AuthCredentialSource::AuthTokenCookie,
        }
    }

    /// 不透明 token 字节。
    pub const fn token(&self) -> &[u8] {
        self.token_.as_slice()
    }

    /// 凭据来源。
    pub const fn source(&self) -> AuthCredentialSource {
        self.source_
    }
}

impl<B> core::fmt::Debug for AuthCredentials<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AuthCredentials")
            .field("token_", &self.token_.as_slice())
            .field("source_", &self.source_)
            .finish()
    }
}

impl<B> PartialEq for AuthCredentials<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn eq(&self, other: &Self) -> bool {
        self.source_ == other.source_
            && self.token_.as_slice() == other.token_.as_slice()
    }
}

impl<B> Eq for AuthCredentials<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{}

/// 凭据提取结果。
#[derive(Clone)]
pub enum AuthExtraction<B = mptp_smux::BumpListAlloc>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 没有找到凭据。
    Missing,

    /// 找到了凭据但形状非法。
    Invalid,

    /// 找到了可用凭据。
    Present(AuthCredentials<B>),
}

impl<B> core::fmt::Debug for AuthExtraction<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AuthExtraction::Missing => f.write_str("Missing"),
            AuthExtraction::Invalid => f.write_str("Invalid"),
            AuthExtraction::Present(credentials) => {
                f.debug_tuple("Present").field(credentials).finish()
            }
        }
    }
}

impl<B> PartialEq for AuthExtraction<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (AuthExtraction::Missing, AuthExtraction::Missing) => true,
            (AuthExtraction::Invalid, AuthExtraction::Invalid) => true,
            (AuthExtraction::Present(lhs), AuthExtraction::Present(rhs)) => lhs == rhs,
            _ => false,
        }
    }
}

impl<B> Eq for AuthExtraction<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
}

/// 从请求头提取认证凭据。
///
/// 优先级遵循协议约定：显式 `Authorization` 优先；没有显式头时才读取 `Cookie` 头里
/// 标准 AuthToken cookie。非法 Cookie 头值被忽略；key 匹配但值不是合法 AuthToken 时
/// 返回 [`AuthExtraction::Invalid`]。
pub fn extract_credentials<B>(headers: &Headers<B>) -> AuthExtraction<B>
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    let alloc = headers.allocator();
    if let Some(value) = headers.try_get_val(StdHeaderKey::Authorization) {
        return match value.as_text() {
            Some(text) if !text.is_empty() => {
                let mut token = Vec::new_in(alloc.clone());
                token.extend_from_slice(text.as_bytes());
                AuthExtraction::Present(AuthCredentials::from_authorization(token))
            }
            _ => AuthExtraction::Invalid,
        };
    }
    if let Some(values) = headers.try_get_vals(StdHeaderKey::Cookie) {
        for value in values {
            let Ok(header) = cookie_header_from_header_val_in(value, alloc.clone()) else {
                continue;
            };
            for pair in header.iter() {
                if pair.key().as_text() != Some(K_AUTH_TOKEN_COOKIE_KEY) {
                    continue;
                }
                let Ok(token) = auth_token_from_cookie_value(pair.value(), alloc.clone()) else {
                    return AuthExtraction::Invalid;
                };
                return AuthExtraction::Present(AuthCredentials::from_auth_token(
                    token.token(),
                    alloc.clone(),
                ));
            }
        }
    }
    AuthExtraction::Missing
}

/// 已认证主体。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthIdentity {
    /// 主体标识（不透明字节）。
    subject_: Vec<u8>,

    /// 已授予的权限范围。
    scopes_: Vec<StdString>,
}

impl AuthIdentity {
    /// 由主体标识与 scope 列表构造。
    pub fn new<S, I>(subject: &[u8], scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let scopes_ = scopes
            .into_iter()
            .map(|scope| StdString::from(scope.as_ref()))
            .collect();
        AuthIdentity {
            subject_: Vec::from(subject),
            scopes_,
        }
    }

    /// 主体标识。
    pub fn subject(&self) -> &[u8] {
        self.subject_.as_slice()
    }

    /// 已授予的权限范围。
    pub fn scopes(&self) -> impl Iterator<Item = &str> {
        self.scopes_.iter().map(StdString::as_str)
    }

    /// 是否包含某个权限范围（精确匹配）。
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes_.iter().any(|own| own.as_str() == scope)
    }
}

/// 认证验证结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AuthDecision {
    /// 凭据有效，附主体与已授予 scope。
    Authenticated(AuthIdentity),

    /// 凭据缺失。
    Missing,

    /// 凭据无效 / 过期 / 被撤销。
    Invalid,

    /// 凭据有效但权限不足。
    InsufficientScope,
}

/// 可取消的认证验证器。
///
/// 验证器只校验凭据并返回身份/错误分类；它不负责写 401/403 响应，也不读取端点策略。
/// 需要异步查表 / 集群校验的实现可以让返回的 future 支持取消；简单同步实现可用
/// [`SyncVerifier`]。
pub trait TrAuthVerifier<B = mptp_smux::BumpListAlloc>: Send + Sync + 'static
where
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 一次验证的 future。
    type VerifyFuture<'f>: TrMayCancel<'f, MayCancelOutput = AuthDecision>
    where
        Self: 'f,
        B: 'f;

    /// 验证凭据。
    fn verify<'f>(&'f self, credentials: &'f AuthCredentials<B>) -> Self::VerifyFuture<'f>;
}

/// 同步验证器：用闭包包装一个立即返回的 [`AuthDecision`]。
pub struct SyncVerifier<F> {
    /// 验证闭包。
    verify_: F,
}

impl<F> SyncVerifier<F> {
    /// 由验证闭包构造。
    pub const fn new(verify: F) -> Self {
        SyncVerifier { verify_: verify }
    }

    /// 取回验证闭包。
    pub const fn verifier(&self) -> &F {
        &self.verify_
    }
}

impl<F, B> TrAuthVerifier<B> for SyncVerifier<F>
where
    F: Fn(&AuthCredentials<B>) -> AuthDecision + Send + Sync + 'static,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    type VerifyFuture<'f> = core::future::Ready<AuthDecision>
    where
        Self: 'f,
        B: 'f;

    fn verify<'f>(&'f self, credentials: &'f AuthCredentials<B>) -> Self::VerifyFuture<'f> {
        core::future::ready((self.verify_)(credentials))
    }
}

/// 一次认证判定的内部结果。
enum AuthOutcome {
    /// 放行到下一环，并携带已验证身份供请求作用域使用。
    Allowed(AuthIdentity),

    /// 短路并写出挑战；`status` 为 401 或 403。
    Challenge {
        /// 短路状态码。
        status: Status,
        /// 挑战错误分类。
        error: AuthChallengeError,
    },
}

/// 只做「提取凭据 + 验证凭据」，返回 [`AuthDecision`]，不读取端点策略、不写挑战。
///
/// 缺失与形状非法的凭据直接映射成 [`AuthDecision::Missing`] /
/// [`AuthDecision::Invalid`]，不调用验证器；只有确实提取到凭据（[`AuthExtraction::Present`]）
/// 才调用 `verifier.verify`。`AuthMiddleware` 与 Head 自省等需要评估端点级授权的调用方
/// 共享本函数，避免两边对凭据提取 / 验证行为产生漂移。
///
/// Extract and verify credentials only, returning an [`AuthDecision`] without reading
/// endpoint policy or writing a challenge. Missing and malformed credentials map directly
/// to [`AuthDecision::Missing`] / [`AuthDecision::Invalid`] without touching the verifier;
/// only [`AuthExtraction::Present`] invokes `verifier.verify`.
pub(crate) async fn authenticate_headers_async<V, B>(
    verifier: &V,
    headers: &Headers<B>,
) -> AuthDecision
where
    V: TrAuthVerifier<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    let credentials = match extract_credentials(headers) {
        AuthExtraction::Missing => return AuthDecision::Missing,
        AuthExtraction::Invalid => return AuthDecision::Invalid,
        AuthExtraction::Present(credentials) => credentials,
    };
    verifier.verify(&credentials).await
}

async fn authorize_async<V, B>(
    verifier: &V,
    require: &RequireAuth,
    headers: &Headers<B>,
) -> AuthOutcome
where
    V: TrAuthVerifier<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    match authenticate_headers_async(verifier, headers).await {
        AuthDecision::Authenticated(identity) => {
            if require
                .scopes()
                .iter()
                .all(|scope| identity.has_scope(scope))
            {
                AuthOutcome::Allowed(identity)
            } else {
                AuthOutcome::Challenge {
                    status: Status::Forbidden,
                    error: AuthChallengeError::InsufficientScope,
                }
            }
        }
        AuthDecision::Missing => AuthOutcome::Challenge {
            status: Status::Unauthorized,
            error: AuthChallengeError::MissingToken,
        },
        AuthDecision::Invalid => AuthOutcome::Challenge {
            status: Status::Unauthorized,
            error: AuthChallengeError::InvalidToken,
        },
        AuthDecision::InsufficientScope => AuthOutcome::Challenge {
            status: Status::Forbidden,
            error: AuthChallengeError::InsufficientScope,
        },
    }
}

fn apply_challenge_<B>(
    headers: &mut Headers<B>,
    require: &RequireAuth,
    error: AuthChallengeError,
    alloc: B,
) -> Result<(), ServeError>
where
    B: AllocatorClone,
{
    let mut challenge = AuthChallenge::new(error, alloc.clone());
    if let Some(realm) = require.realm() {
        challenge = challenge.with_realm(realm, alloc.clone());
    }
    if !require.scopes().is_empty() {
        challenge = challenge.with_scopes(require.scopes().iter().copied(), alloc.clone());
    }
    if let Some(scheme) = require.scheme() {
        challenge = challenge.with_scheme(scheme, alloc.clone());
    }
    if let Some(location) = require.login_location() {
        challenge = challenge.with_login_location(location, alloc.clone());
    }
    let value = auth_challenge_to_header_val(&challenge, alloc)
        .map_err(|err| ServeError::Target { detail: err.to_string() })?;
    headers.set(StdHeaderKey::Auth_Challenge, value);
    Result::Ok(())
}

/// 端点认证 / 授权中间件。
///
/// 没有 [`RequireAuth`] 元数据的端点直接放行。受保护端点在调用 `next` 前完成凭据提取、
/// 验证与 scope 检查；失败时把结构化挑战写入 pending response headers，并返回
/// `Ok(Some(401/403))` 让管线短路。
pub struct AuthMiddleware<V> {
    /// 凭据验证器。
    verifier_: V,
}

impl<V> AuthMiddleware<V> {
    /// 用验证器构造中间件。
    pub const fn new(verifier: V) -> Self {
        AuthMiddleware { verifier_: verifier }
    }

    /// 取回验证器。
    pub const fn verifier(&self) -> &V {
        &self.verifier_
    }
}

impl<C, B, V> TrMiddleware<C, B> for AuthMiddleware<V>
where
    C: mptp_smux::serving::config::TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    V: TrAuthVerifier<B>,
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
            let Some(require) = endpoint.metadata().get::<RequireAuth>() else {
                return next.next(&mut *ctx).await;
            };
            let outcome = {
                let headers = ctx.headers();
                authorize_async(&self.verifier_, require, headers).await
            };
            match outcome {
                AuthOutcome::Allowed(identity) => {
                    ctx.request_state_mut().insert(identity);
                    next.next(&mut *ctx).await
                }
                AuthOutcome::Challenge { status, error } => {
                    let alloc = ctx.session().allocator();
                    apply_challenge_(ctx.pending_headers_mut(), require, error, alloc)?;
                    Result::Ok(Some(status))
                }
            }
        })
    }
}

/// 构造一条签发 / 轮换 AuthToken 的标准 `Set-Cookie` 头值。
///
/// 固定 `secure = true`、host-only（不写 Domain），Path 由调用方给出；轮换时在成功响应里
/// 再次调用本函数下发新 token 并撤销旧 token 即可。
pub fn issue_auth_token_cookie_header<B>(
    token: &AuthToken<B>,
    path: Option<&str>,
    expiration: Expiration,
    alloc: B,
) -> Result<mptp_smux::HeaderVal<B>, CookieError>
where
    B: AllocatorClone,
{
    let key = CookieKey::from_text(K_AUTH_TOKEN_COOKIE_KEY, alloc.clone());
    let value = auth_token_to_cookie_value(token, alloc.clone())?;
    let mut directive = SetCookieDirective::new(key, value, expiration, true);
    if let Some(path) = path {
        directive = directive.with_path(path, alloc.clone());
    }
    set_cookie_directive_to_header_val(&directive, alloc)
}

/// 构造一条注销 AuthToken 的标准 `Set-Cookie` 头值（MaxAge=0）。
pub fn clear_auth_token_cookie_header<B>(
    path: Option<&str>,
    alloc: B,
) -> Result<mptp_smux::HeaderVal<B>, CookieError>
where
    B: AllocatorClone,
{
    let key = CookieKey::from_text(K_AUTH_TOKEN_COOKIE_KEY, alloc.clone());
    let value = CookieValue::from_num(0u16);
    let mut directive = SetCookieDirective::new(
        key,
        value,
        Expiration::MaxAge(core::time::Duration::ZERO),
        true,
    );
    if let Some(path) = path {
        directive = directive.with_path(path, alloc.clone());
    }
    set_cookie_directive_to_header_val(&directive, alloc)
}

#[cfg(test)]
mod tests_ {
    use alloc::vec::Vec;
    use core::time::Duration;

    use crate::x_deps::abs_mptp::{
        auth::AuthChallengeError,
        cookies::{Expiration, K_AUTH_TOKEN_COOKIE_KEY},
        spec::{Status, StdHeaderKey},
    };
    use crate::x_deps::mptp_wire::{
        Headers,
        auth::auth_challenge_from_header_val,
        cookies::{
            AuthToken, CookieHeader, CookieKey, CookiePair, CookieValue,
            auth_token_from_cookie_value, auth_token_to_cookie_value, cookie_header_to_header_val,
            set_cookie_directive_from_header_val,
        },
    };

    use super::{
        AuthCredentialSource, AuthCredentials, AuthDecision, AuthExtraction, AuthIdentity,
        AuthMiddleware, AuthOutcome, RequireAuth, SyncVerifier, apply_challenge_,
        authenticate_headers_async, authorize_async, clear_auth_token_cookie_header,
        extract_credentials, issue_auth_token_cookie_header,
    };
    use crate::bump_future_::new_request_bump_;

    fn test_bump_() -> mptp_smux::BumpListAlloc {
        new_request_bump_().expect("测试 bump 初始化")
    }

    fn auth_cookie_headers_(token: &[u8]) -> Headers<mptp_smux::BumpListAlloc> {
        let token = AuthToken::from_bytes(token, test_bump_()).expect("测试 token 非空");
        let value = auth_token_to_cookie_value(&token, test_bump_()).expect("应能编码 AuthToken");
        let mut cookie = CookieHeader::new_in(test_bump_());
        cookie.push(CookiePair::new(
            CookieKey::from_text(K_AUTH_TOKEN_COOKIE_KEY, test_bump_()),
            value,
        ));
        let header = cookie_header_to_header_val(&cookie, test_bump_()).expect("应能编码 Cookie 头");
        let mut headers = Headers::new_in(test_bump_());
        headers.set(StdHeaderKey::Cookie, header);
        headers
    }

    fn assert_challenge_(outcome: AuthOutcome, status: Status, error: AuthChallengeError) {
        match outcome {
            AuthOutcome::Allowed(_) => panic!("应当短路成挑战，实际放行"),
            AuthOutcome::Challenge {
                status: actual_status,
                error: actual_error,
            } => {
                assert_eq!(actual_status, status);
                assert_eq!(actual_error, error);
            }
        }
    }

    /// 测试凭据提取：Authorization 优先、AuthToken cookie 次之、缺失与非法形状分类正确。
    /// Test credential extraction: Authorization wins, AuthToken cookie is the fallback,
    /// and missing/invalid shapes are classified correctly.
    ///
    /// - 手段：分别构造只含 Authorization、同时含两者、只含 AuthToken cookie、空头表、
    ///   非法 AuthToken 值与非法 Authorization 值的头表。
    /// - 判断：来源与 token 正确；空表为 Missing；非法值为 Invalid；非对象 Cookie 头被忽略。
    ///
    /// - Means: build header maps with Authorization only, both sources, AuthToken cookie
    ///   only, empty, an invalid AuthToken value and an invalid Authorization value.
    /// - Verdict: source and token match; empty is Missing; malformed values are Invalid; a
    ///   non-object Cookie header is ignored.
    #[test]
    fn extract_credentials_cases_() {
        let mut both = auth_cookie_headers_(b"cookie-token");
        both.set_text(StdHeaderKey::Authorization, "header-token");
        match extract_credentials(&both) {
            AuthExtraction::Present(credentials) => {
                assert_eq!(credentials.source(), AuthCredentialSource::Authorization);
                assert_eq!(credentials.token(), b"header-token");
            }
            other => panic!("应取 Authorization，实际 {other:?}"),
        }

        let cookie_only = auth_cookie_headers_(b"cookie-token");
        match extract_credentials(&cookie_only) {
            AuthExtraction::Present(credentials) => {
                assert_eq!(
                    credentials.source(),
                    AuthCredentialSource::AuthTokenCookie
                );
                assert_eq!(credentials.token(), b"cookie-token");
            }
            other => panic!("应取 cookie，实际 {other:?}"),
        }

        let empty = Headers::<mptp_smux::BumpListAlloc>::new_in(test_bump_());
        assert_eq!(extract_credentials(&empty), AuthExtraction::Missing);

        let mut bad_cookie = Headers::new_in(test_bump_());
        let mut cookie = CookieHeader::new_in(test_bump_());
        cookie.push(CookiePair::new(
            CookieKey::from_text(K_AUTH_TOKEN_COOKIE_KEY, test_bump_()),
            CookieValue::from_num(7u16),
        ));
        bad_cookie.set(
            StdHeaderKey::Cookie,
            cookie_header_to_header_val(&cookie, test_bump_()).expect("应能编码"),
        );
        assert_eq!(extract_credentials(&bad_cookie), AuthExtraction::Invalid);

        let mut bad_auth = Headers::new_in(test_bump_());
        bad_auth.set_num(StdHeaderKey::Authorization, 1u16);
        assert_eq!(extract_credentials(&bad_auth), AuthExtraction::Invalid);

        let mut legacy_cookie = Headers::new_in(test_bump_());
        legacy_cookie.set_text(StdHeaderKey::Cookie, "name=value");
        assert_eq!(extract_credentials(&legacy_cookie), AuthExtraction::Missing);
    }

    /// 测试授权决策映射到 401/403：缺失/无效凭据、scope 不足与直接拒绝。
    /// Test that authorization decisions map to 401/403: missing/invalid credentials,
    /// insufficient scopes and explicit denial.
    ///
    /// - 手段：用 `SyncVerifier` 按 Authorization 文本返回不同 `AuthDecision`，调用
    ///   `authorize_async`。
    /// - 判断：缺失与非法为 401 Missing/Invalid；scope 不足与验证器显式拒绝为 403
    ///   InsufficientScope；满足要求时放行。
    ///
    /// - Means: use `SyncVerifier` returning different `AuthDecision` values based on the
    ///   Authorization text and call `authorize_async`.
    /// - Verdict: missing/invalid credentials yield 401 Missing/Invalid; scope shortfall
    ///   and explicit verifier denial yield 403 InsufficientScope; sufficient credentials
    ///   pass.
    #[tokio::test]
    async fn authorize_decisions_() {
        let require = RequireAuth::new(&["read"])
            .with_realm("realm-a")
            .with_scheme("session")
            .with_login_location("/login");
        let verifier = SyncVerifier::new(|credentials: &AuthCredentials| match credentials.token() {
            b"good" => AuthDecision::Authenticated(AuthIdentity::new(b"u", ["read"])),
            b"noscope" => AuthDecision::Authenticated(AuthIdentity::new(b"u", ["other"])),
            b"invalid" => AuthDecision::Invalid,
            b"forbidden" => AuthDecision::InsufficientScope,
            _ => AuthDecision::Missing,
        });

        let empty = Headers::<mptp_smux::BumpListAlloc>::new_in(test_bump_());
        assert_challenge_(
            authorize_async(&verifier, &require, &empty).await,
            Status::Unauthorized,
            AuthChallengeError::MissingToken,
        );

        let mut invalid = Headers::new_in(test_bump_());
        invalid.set_text(StdHeaderKey::Authorization, "invalid");
        assert_challenge_(
            authorize_async(&verifier, &require, &invalid).await,
            Status::Unauthorized,
            AuthChallengeError::InvalidToken,
        );

        let mut noscope = Headers::new_in(test_bump_());
        noscope.set_text(StdHeaderKey::Authorization, "noscope");
        assert_challenge_(
            authorize_async(&verifier, &require, &noscope).await,
            Status::Forbidden,
            AuthChallengeError::InsufficientScope,
        );

        let mut forbidden = Headers::new_in(test_bump_());
        forbidden.set_text(StdHeaderKey::Authorization, "forbidden");
        assert_challenge_(
            authorize_async(&verifier, &require, &forbidden).await,
            Status::Forbidden,
            AuthChallengeError::InsufficientScope,
        );

        let mut good = Headers::new_in(test_bump_());
        good.set_text(StdHeaderKey::Authorization, "good");
        assert!(matches!(
            authorize_async(&verifier, &require, &good).await,
            AuthOutcome::Allowed(_)
        ));

        let _ = AuthMiddleware::new(verifier);
    }

    /// 测试共享凭据 helper：缺失 / 非法形状不调用验证器，Present 才交给验证器。
    /// Test the shared credential helper: missing / malformed shapes never call the
    /// verifier, while Present is passed to it.
    ///
    /// - 手段：用缺失 Authorization 与数值型非法 Authorization 的头表调用
    ///   `authenticate_headers_async`，配一个被调用即 panic 的验证器；再用合法
    ///   Authorization 配一个把 token 映射成 `AuthDecision` 的验证器。
    /// - 判断：前两者分别得到 `Missing` / `Invalid` 且验证器未被调用；合法凭据得到
    ///   验证器返回的 `Authenticated` 身份。
    ///
    /// - Means: call `authenticate_headers_async` with a missing Authorization header and
    ///   with a numeric (malformed) one, paired with a verifier that panics if called; then
    ///   use a well-formed Authorization with a verifier mapping the token to a decision.
    /// - Verdict: the first two yield `Missing` / `Invalid` without invoking the verifier;
    ///   valid credentials yield the verifier's `Authenticated` identity.
    #[tokio::test]
    async fn authenticate_headers_maps_and_delegates_() {
        let never_called = SyncVerifier::new(
            |_: &AuthCredentials<mptp_smux::BumpListAlloc>| -> AuthDecision {
                panic!("缺失 / 非法凭据不应调用验证器")
            },
        );

        let empty = Headers::<mptp_smux::BumpListAlloc>::new_in(test_bump_());
        assert_eq!(
            authenticate_headers_async(&never_called, &empty).await,
            AuthDecision::Missing
        );

        let mut malformed = Headers::new_in(test_bump_());
        malformed.set_num(StdHeaderKey::Authorization, 1u16);
        assert_eq!(
            authenticate_headers_async(&never_called, &malformed).await,
            AuthDecision::Invalid
        );

        let verifier = SyncVerifier::new(|credentials: &AuthCredentials| {
            assert_eq!(credentials.token(), b"good");
            AuthDecision::Authenticated(AuthIdentity::new(b"u", ["read"]))
        });
        let mut present = Headers::new_in(test_bump_());
        present.set_text(StdHeaderKey::Authorization, "good");
        assert_eq!(
            authenticate_headers_async(&verifier, &present).await,
            AuthDecision::Authenticated(AuthIdentity::new(b"u", ["read"]))
        );
    }

    /// 测试挑战头包含元数据中的 realm/scopes/scheme/login_location 与错误分类。
    /// Test that the challenge header carries realm/scopes/scheme/login_location from the
    /// metadata and the error classification.
    ///
    /// - 手段：调用 `apply_challenge_` 把挑战写入头表，再用 `auth_challenge_from_header_val`
    ///   解出。
    /// - 判断：错误分类为 MissingToken；realm/scopes/scheme/login_location 与元数据一致。
    ///
    /// - Means: call `apply_challenge_` to write the challenge header, then decode it with
    ///   `auth_challenge_from_header_val`.
    /// - Verdict: error is MissingToken and the other fields match the metadata.
    #[test]
    fn challenge_header_carries_metadata_() {
        let require = RequireAuth::new(&["read", "write"])
            .with_realm("realm-a")
            .with_scheme("session")
            .with_login_location("/login");
        let mut headers = Headers::new_in(test_bump_());
        apply_challenge_(
            &mut headers,
            &require,
            AuthChallengeError::MissingToken,
            test_bump_(),
        )
        .expect("应写入挑战头");
        let value = headers
            .try_get_val(StdHeaderKey::Auth_Challenge)
            .expect("挑战头应存在");
        let challenge = auth_challenge_from_header_val(value, test_bump_()).expect("挑战应可解码");
        assert_eq!(challenge.error(), AuthChallengeError::MissingToken);
        assert_eq!(challenge.realm(), Some("realm-a"));
        assert_eq!(
            challenge.scopes().collect::<Vec<_>>(),
            alloc::vec!["read", "write"]
        );
        assert_eq!(challenge.scheme(), Some("session"));
        assert_eq!(challenge.login_location(), Some("/login"));
    }

    /// 测试签发与注销 AuthToken cookie 头值的属性。
    /// Test the attributes of issued and cleared AuthToken cookie header values.
    ///
    /// - 手段：调用 `issue_auth_token_cookie_header` 与 `clear_auth_token_cookie_header`，
    ///   再把头值解成 `SetCookieDirective`。
    /// - 判断：key 为标准文本键、secure 为真、无 Domain、Path 保留；签发值为对应
    ///   AuthToken 且带 MaxAge；注销值为 MaxAge=0。
    ///
    /// - Means: call the issue/clear helpers and decode each header value as a
    ///   `SetCookieDirective`.
    /// - Verdict: the key is the standard text key, secure is true, Domain is absent and
    ///   Path is preserved; the issued value is the AuthToken with MaxAge; the cleared
    ///   value has MaxAge=0.
    #[test]
    fn auth_token_cookie_headers_() {
        let token = AuthToken::from_bytes(b"token-1", test_bump_()).expect("非空 token");
        let issued = issue_auth_token_cookie_header(
            &token,
            Some("/api"),
            Expiration::MaxAge(Duration::from_secs(60)),
            test_bump_(),
        )
        .expect("应能签发 cookie 头");
        let directive = set_cookie_directive_from_header_val(&issued, test_bump_())
            .expect("应能解码 Set-Cookie");
        assert_eq!(directive.key().as_text(), Some(K_AUTH_TOKEN_COOKIE_KEY));
        assert_eq!(directive.domain(), None);
        assert_eq!(directive.path(), Some("/api"));
        assert!(directive.is_secure());
        assert_eq!(directive.max_age_ms(), Some(60_000u64));
        let decoded_token = auth_token_from_cookie_value(directive.value(), test_bump_())
            .expect("值应为 AuthToken");
        assert_eq!(decoded_token.token(), token.token());

        let cleared = clear_auth_token_cookie_header(Some("/api"), test_bump_())
            .expect("应能生成注销头");
        let directive = set_cookie_directive_from_header_val(&cleared, test_bump_())
            .expect("应能解码注销指令");
        assert_eq!(directive.key().as_text(), Some(K_AUTH_TOKEN_COOKIE_KEY));
        assert_eq!(directive.domain(), None);
        assert_eq!(directive.path(), Some("/api"));
        assert!(directive.is_secure());
        assert_eq!(directive.max_age_ms(), Some(0u64));
    }
}
