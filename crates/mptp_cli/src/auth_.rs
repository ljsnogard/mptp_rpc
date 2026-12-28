//! `AuthChallenge` 自动登录 provider。
//!
//! 当可重放请求收到 `401 Unauthorized` 且带 `Auth_Challenge`（`MissingToken` /
//! `InvalidToken`）时，`mptp_client` 的凭据插件会调用本模块的登录 provider：它以同一条
//! 共享连接和同一个 cookie jar 发出登录请求（位置来自 `--login` 或挑战里的
//! `login_location`），登录响应中的 `Set-Cookie` 由 cookie 插件自动写入 jar；客户端随后
//! 重试原请求，`Cookie` 头按目标 host / 请求 path 自动附加。
//!
//! # `auth_`: auth-challenge login provider
//!
//! When a replayable request receives a 401 with a `MissingToken`/`InvalidToken`
//! challenge, the credential plugin asks this provider to log in on the same shared
//! connection and cookie jar. The login response's `Set-Cookie` is applied by the cookie
//! plugin and the original request is retried automatically.

use std::{alloc::Global, sync::Arc};

use gen_mcf2::gen_may_cancel_future;
use mptp_client::{
    MptpPluginError, MptpPlugins, NoAttemptPolicy, NoCredentials, PluggableMptpClient,
    TrMptpClientBumpExt, TrMptpCredentialProvider,
    x_deps::{
        abs_cancel::{self, TrCancellationToken, TrMayCancel},
        abs_mm::CoreAlloc,
        abs_mptp::auth::TrAuthChallenge,
        abs_str,
        mm_ptr::Shared,
    },
};
use mptp_smux::{DefaultBump, client::MptpClient};

use crate::{
    cli::Method,
    connection::CliConnection,
    cookies_::{CliCookiePlugin_, CookieStore_},
};

/// 登录请求配置。
#[derive(Clone, Debug)]
pub(crate) struct LoginConfig_ {
    /// 登录资源位置；`None` 时使用挑战中的 `login_location`。
    pub(crate) location_: Option<String>,
    /// 登录请求方法。
    pub(crate) method_: Method,
    /// 登录请求体。
    pub(crate) body_: Option<Vec<u8>>,
}

/// `mptp_client` 凭据插件的登录 provider。
pub(crate) struct LoginProvider_<Conn: CliConnection> {
    /// 与主请求共享的连接。
    pub(crate) shared_: Shared<Conn, CoreAlloc>,
    /// 与主请求共享的 cookie 存储。
    pub(crate) store_: CookieStore_,
    /// 目标 host（cookie 默认 host）。
    pub(crate) host_: Option<String>,
    /// 是否把连接视作 secure。
    pub(crate) secure_: bool,
    /// 登录配置；`None` 表示未启用自动登录。
    pub(crate) login_: Option<Arc<LoginConfig_>>,
}

impl<Conn> TrMptpCredentialProvider for LoginProvider_<Conn>
where
    Conn: CliConnection,
{
    type Error = MptpPluginError<Global>;

    fn login_async<'f, C>(
        &'f self,
        challenge: &'f C,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        C: TrAuthChallenge + ?Sized,
    {
        LoginAsync::new(self, challenge)
    }
}

/// 把任意可显示错误包装为插件失败文本。
fn failed_<E: core::fmt::Display>(error: E) -> MptpPluginError<Global> {
    MptpPluginError::Failed(abs_str::String::from_str_in(&error.to_string(), Global))
}

/// 登录 provider 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(Login, pub(crate), new(pub(crate)))]
async fn login_async_<'f, Conn, C, K>(
    provider: &'f LoginProvider_<Conn>,
    challenge: &'f C,
    cancel: K,
) -> Result<(), MptpPluginError<Global>>
where
    Conn: CliConnection,
    C: TrAuthChallenge + ?Sized,
    K: TrCancellationToken,
{
    let Some(login) = provider.login_.as_ref() else {
        return Result::Err(MptpPluginError::Unavailable);
    };
    let Some(location) = login
        .location_
        .as_deref()
        .or_else(|| challenge.login_location())
    else {
        return Result::Err(MptpPluginError::Unavailable);
    };
    let plugins = MptpPlugins::new(
        CliCookiePlugin_::new_(
            provider.store_.clone(),
            provider.host_.as_deref(),
            provider.secure_,
        ),
        NoCredentials,
        NoAttemptPolicy,
    );
    let low = MptpClient::<rpc_core_v1::ClientConfig<Conn>>::new(provider.shared_.clone());
    let client: PluggableMptpClient<_, _, DefaultBump> = PluggableMptpClient::new(low, plugins);
    let builder = client.request(login.method_.access_method(), location);
    let sent = if let Some(body) = login.body_.as_deref() {
        builder
            .body_bytes(body)
            .send_async()
            .may_cancel_with(cancel.child_token())
            .await
    } else {
        builder
            .send_async()
            .may_cancel_with(cancel.child_token())
            .await
    };
    let response = match sent {
        Result::Ok(response) => response,
        Result::Err(_) if cancel.is_cancelled() => {
            return Result::Err(MptpPluginError::Cancelled);
        }
        Result::Err(error) => return Result::Err(failed_(error)),
    };
    let status = response.status().inner();
    if (200u16..300u16).contains(&status) {
        Result::Ok(())
    } else {
        Result::Err(failed_(format!("登录返回状态 {}", status)))
    }
}
