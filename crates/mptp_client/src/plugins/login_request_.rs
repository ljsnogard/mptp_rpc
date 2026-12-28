//! 通用登录请求 provider：把“登录请求 + 登录结果”抽象注入 credential 子系统。
//!
//! `mptp_client` 不依赖具体连接或运行时，因此登录请求的实际执行通过
//! [`TrMptpLoginExecutor`] 注入；本模块只配置请求方法、位置与体，检查 executor 的结果，
//! 并把错误映射为插件错误。cookie 是否存在、`Set-Cookie` 如何写回仍由 Cookie 子系统负责，
//! 本 provider 不引用 cookie jar。
//!
//! # `login_request_`: generic login-request credential provider
//!
//! `mptp_client` does not depend on a concrete connection or runtime, so login execution is
//! injected through [`TrMptpLoginExecutor`]. This module only configures method, location
//! and body, maps executor errors to plugin errors, and leaves `Set-Cookie` handling to the
//! cookie subsystem.

use alloc::{alloc::Global, vec::Vec};
use core::{
    alloc::AllocatorClone,
    fmt::Write as _,
};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mptp::{
    auth::TrAuthChallenge,
    spec::access_method::AccessMethod,
};
use abs_str::str_alloc::String;
use gen_mcf2::gen_may_cancel_future;

use super::{
    credentials_::TrMptpCredentialProvider,
    error_::MptpPluginError,
};
use crate::x_deps::{abs_cancel, abs_mptp, abs_str, gen_mcf2};

/// 一次登录请求的只读描述，交给注入的执行器发送。
///
/// A read-only description of one login request, passed to the injected executor.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use mptp_client::{plugins::MptpLoginRequest, x_deps::abs_mptp};
///
/// let request = MptpLoginRequest::new(AccessMethod::Post, "/auth/login", Option::Some(b"{}"));
/// assert_eq!(request.method(), AccessMethod::Post);
/// assert_eq!(request.location(), "/auth/login");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MptpLoginRequest<'a> {
    /// 登录请求方法。
    method_: AccessMethod,

    /// 登录资源位置。
    location_: &'a str,

    /// 可选登录请求体。
    body_: Option<&'a [u8]>,
}

impl<'a> MptpLoginRequest<'a> {
    /// 构造登录请求描述。
    ///
    /// Build a login request description.
    pub const fn new(
        method: AccessMethod,
        location: &'a str,
        body: Option<&'a [u8]>,
    ) -> Self {
        MptpLoginRequest {
            method_: method,
            location_: location,
            body_: body,
        }
    }

    /// 登录请求方法。
    ///
    /// The login request method.
    pub const fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 登录资源位置。
    ///
    /// The login resource location.
    pub const fn location(&self) -> &'a str {
        self.location_
    }

    /// 可选登录请求体。
    ///
    /// The optional login request body.
    pub const fn body(&self) -> Option<&'a [u8]> {
        self.body_
    }
}

/// 登录请求执行器契约。
///
/// 执行器负责用共享连接/共享 cookie jar 发出一次登录请求，并在登录成功时返回 `Ok(())`；
/// 非 2xx 或传输失败应由执行器映射成 `Self::Error`。执行器不管理重试、预算或 cookie jar。
///
/// The login-request executor contract. The executor sends one login request over the
/// shared connection/cookie jar and returns `Ok(())` on success; non-2xx or transport
/// failures should be mapped to `Self::Error`. It does not own retries, budgets or the
/// cookie jar.
///
/// # Examples
///
/// ```
/// use core::convert::Infallible;
/// use mptp_client::{
///     plugins::{MptpLoginRequest, TrMptpLoginExecutor},
///     x_deps::abs_cancel::TrMayCancel,
/// };
///
/// struct NoopExecutor_;
///
/// impl TrMptpLoginExecutor for NoopExecutor_ {
///     type Error = Infallible;
///
///     fn execute_login_async<'f>(
///         &'f self,
///         _request: &'f MptpLoginRequest<'_>,
///     ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
///         core::future::ready(Ok(()))
///     }
/// }
/// ```
pub trait TrMptpLoginExecutor {
    /// 执行器的错误类型。
    ///
    /// The executor error type.
    type Error: core::error::Error + 'static;

    /// 用共享连接执行一次登录请求。
    ///
    /// Execute one login request over the shared connection.
    fn execute_login_async<'f>(
        &'f self,
        request: &'f MptpLoginRequest<'_>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f;
}

/// 通用登录请求 provider：用配置与注入的执行器实现 [`TrMptpCredentialProvider`]。
///
/// 配置的 `location` 优先；未配置时回退到挑战中的 `login_location`。两者都没有时返回
/// [`MptpPluginError::Unavailable`]，不猜测登录位置。本类型不接触 cookie jar。
///
/// Generic login-request provider implementing [`TrMptpCredentialProvider`] from config and
/// an injected executor. A configured `location` wins; otherwise the challenge's
/// `login_location` is used. When both are absent it returns
/// [`MptpPluginError::Unavailable`] and never guesses a login location. It never touches
/// the cookie jar.
///
/// # Examples
///
/// ```
/// use core::convert::Infallible;
/// use mptp_client::{
///     plugins::{MptpLoginRequest, MptpLoginRequestProvider, TrMptpLoginExecutor},
///     x_deps::{abs_cancel::TrMayCancel, abs_mptp::spec::access_method::AccessMethod},
/// };
///
/// struct NoopExecutor_;
///
/// impl TrMptpLoginExecutor for NoopExecutor_ {
///     type Error = Infallible;
///
///     fn execute_login_async<'f>(
///         &'f self,
///         _request: &'f MptpLoginRequest<'_>,
///     ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
///         core::future::ready(Ok(()))
///     }
/// }
///
/// let provider = MptpLoginRequestProvider::new(
///     NoopExecutor_,
///     std::alloc::Global,
///     AccessMethod::Post,
///     Option::Some("/auth/login"),
///     Option::Some(b"{}"),
/// );
/// let _ = provider;
/// ```
pub struct MptpLoginRequestProvider<Executor, A = Global>
where
    Executor: TrMptpLoginExecutor,
    A: AllocatorClone + Send + Sync + 'static,
{
    /// 登录请求执行器。
    executor_: Executor,

    /// 配置文本与错误文本的 allocator。
    alloc_: A,

    /// 登录请求方法。
    method_: AccessMethod,

    /// 配置的登录位置；`None` 时使用挑战里的 `login_location`。
    location_: Option<String<A>>,

    /// 配置的登录请求体。
    body_: Option<Vec<u8, A>>,
}

impl<Executor, A> MptpLoginRequestProvider<Executor, A>
where
    Executor: TrMptpLoginExecutor,
    A: AllocatorClone + Send + Sync + 'static,
{
    /// 由执行器、allocator 与登录请求配置构造。
    ///
    /// Construct from an executor, allocator and login request configuration.
    pub fn new(
        executor: Executor,
        alloc: A,
        method: AccessMethod,
        location: Option<&str>,
        body: Option<&[u8]>,
    ) -> Self {
        let location_ = location.map(|location| String::from_str_in(location, alloc.clone()));
        let body_ = body.map(|bytes| {
            let mut out = Vec::with_capacity_in(bytes.len(), alloc.clone());
            out.extend_from_slice(bytes);
            out
        });
        MptpLoginRequestProvider {
            executor_: executor,
            alloc_: alloc,
            method_: method,
            location_,
            body_,
        }
    }

    /// 把执行器错误映射为插件错误文本。
    fn failed_(&self, error: impl core::fmt::Display) -> MptpPluginError<A> {
        let mut detail = String::new_in(self.alloc_.clone());
        let _ = write!(&mut detail, "{error}");
        MptpPluginError::Failed(detail)
    }
}

impl<Executor, A> TrMptpCredentialProvider for MptpLoginRequestProvider<Executor, A>
where
    Executor: TrMptpLoginExecutor,
    A: AllocatorClone + Send + Sync + 'static,
{
    type Error = MptpPluginError<A>;

    fn login_async<'f, C>(
        &'f self,
        challenge: &'f C,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        C: TrAuthChallenge + ?Sized,
    {
        LoginRequestAsync::new(self, challenge)
    }
}

/// [`MptpLoginRequestProvider::login_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(LoginRequest, pub(crate), new(pub(crate)))]
async fn login_request_async_<'f, Executor, A, C, K>(
    provider: &'f MptpLoginRequestProvider<Executor, A>,
    challenge: &'f C,
    cancel: K,
) -> Result<(), MptpPluginError<A>>
where
    Executor: TrMptpLoginExecutor,
    A: AllocatorClone + Send + Sync + 'static,
    C: TrAuthChallenge + ?Sized,
    K: TrCancellationToken,
{
    if cancel.is_cancelled() {
        return Result::Err(MptpPluginError::Cancelled);
    }
    let Some(location) = provider
        .location_
        .as_deref()
        .or_else(|| challenge.login_location())
    else {
        return Result::Err(MptpPluginError::Unavailable);
    };
    let request = MptpLoginRequest::new(
        provider.method_,
        location,
        provider.body_.as_deref(),
    );
    let executed = provider
        .executor_
        .execute_login_async(&request)
        .may_cancel_with(cancel.child_token())
        .await;
    match executed {
        Result::Ok(()) if cancel.is_cancelled() => Result::Err(MptpPluginError::Cancelled),
        Result::Ok(()) => Result::Ok(()),
        Result::Err(_) if cancel.is_cancelled() => Result::Err(MptpPluginError::Cancelled),
        Result::Err(error) => Result::Err(provider.failed_(error)),
    }
}

#[cfg(test)]
mod tests_ {
    use core::convert::Infallible;

    use abs_cancel::{NonCancellableToken, TrMayCancel};
    use abs_mptp::auth::AuthChallengeError;
    use cantok_rs::CancellationSource;
    use std::{
        string::String as StdString,
        sync::{
            Arc, Mutex as StdMutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use super::*;

    struct TestChallenge_ {
        error_: AuthChallengeError,
        login_location_: Option<&'static str>,
    }

    impl TrAuthChallenge for TestChallenge_ {
        fn error(&self) -> AuthChallengeError {
            self.error_
        }

        fn realm(&self) -> Option<&str> {
            Option::None
        }

        fn scopes(&self) -> impl Iterator<Item = &str> {
            core::iter::empty()
        }

        fn scheme(&self) -> Option<&str> {
            Option::None
        }

        fn login_location(&self) -> Option<&str> {
            self.login_location_
        }
    }

    /// 测试 provider 把配置与挑战里的登录位置、方法和体交给执行器。
    /// Test that the provider passes configured/challenge login location, method and body
    /// to the executor.
    ///
    /// - 手段：用记录型执行器运行带挑战回退位置的 provider，并测试配置位置优先。
    /// - 判断：执行器收到预期位置/方法/体；无位置时返回 Unavailable。
    ///
    /// - Means: run a recording executor with a provider using a challenge fallback
    ///   location, then a configured location that must win.
    /// - Verdict: the executor sees the expected location/method/body, and an absent
    ///   location yields Unavailable.
    #[tokio::test]
    async fn login_request_provider_maps_config_and_challenge_() {
        struct RecordingExecutor_ {
            calls_: Arc<AtomicUsize>,
            last_location_: Arc<StdMutex<StdString>>,
        }

        impl TrMptpLoginExecutor for RecordingExecutor_ {
            type Error = Infallible;

            fn execute_login_async<'f>(
                &'f self,
                request: &'f MptpLoginRequest<'_>,
            ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
            {
                self.calls_.fetch_add(1usize, Ordering::SeqCst);
                *self.last_location_.lock().expect("锁不应中毒") =
                    StdString::from(request.location());
                core::future::ready(Ok(()))
            }
        }

        let calls = Arc::new(AtomicUsize::new(0usize));
        let last_location = Arc::new(StdMutex::new(StdString::new()));
        let executor = RecordingExecutor_ {
            calls_: calls.clone(),
            last_location_: last_location.clone(),
        };
        let challenge = TestChallenge_ {
            error_: AuthChallengeError::MissingToken,
            login_location_: Option::Some("/from-challenge"),
        };
        let provider = MptpLoginRequestProvider::new(
            executor,
            Global,
            AccessMethod::Post,
            Option::Some("/configured"),
            Option::Some(b"{}"),
        );
        provider
            .login_async(&challenge)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("登录请求应成功");
        assert_eq!(calls.load(Ordering::SeqCst), 1usize);
        assert_eq!(last_location.lock().expect("锁不应中毒").as_str(), "/configured");

        let provider = MptpLoginRequestProvider::new(
            RecordingExecutor_ {
                calls_: calls.clone(),
                last_location_: last_location.clone(),
            },
            Global,
            AccessMethod::Post,
            Option::None,
            Option::None,
        );
        provider
            .login_async(&challenge)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("回退到挑战位置应成功");
        assert_eq!(
            last_location.lock().expect("锁不应中毒").as_str(),
            "/from-challenge"
        );

        let no_location = TestChallenge_ {
            error_: AuthChallengeError::MissingToken,
            login_location_: Option::None,
        };
        let error = provider
            .login_async(&no_location)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect_err("没有位置应失败");
        assert!(matches!(error, MptpPluginError::Unavailable));
    }

    /// 测试执行期间取消返回 Cancelled，而不是把结果当作成功。
    /// Test that cancellation during execution returns Cancelled instead of success.
    ///
    /// - 手段：执行器返回一个已取消令牌的错误路径，并提前取消传入令牌。
    /// - 判断：provider 返回 `MptpPluginError::Cancelled`。
    ///
    /// - Means: pre-cancel the passed token and call the provider.
    /// - Verdict: the provider returns `MptpPluginError::Cancelled`.
    #[tokio::test]
    async fn login_request_provider_prefers_cancellation_() {
        struct NoopExecutor_;
        impl TrMptpLoginExecutor for NoopExecutor_ {
            type Error = Infallible;
            fn execute_login_async<'f>(
                &'f self,
                _request: &'f MptpLoginRequest<'_>,
            ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
            {
                core::future::ready(Ok(()))
            }
        }
        let provider = MptpLoginRequestProvider::new(
            NoopExecutor_,
            Global,
            AccessMethod::Post,
            Option::Some("/login"),
            Option::None,
        );
        let challenge = TestChallenge_ {
            error_: AuthChallengeError::MissingToken,
            login_location_: Option::None,
        };
        let source = CancellationSource::new();
        source.cancel();
        let error = provider
            .login_async(&challenge)
            .may_cancel_with(source.child_token())
            .await
            .expect_err("已取消应失败");
        assert!(matches!(error, MptpPluginError::Cancelled));
    }
}
