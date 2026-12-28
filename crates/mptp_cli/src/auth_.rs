//! CLI 登录请求执行器：把共享连接上的登录请求执行适配给 `mptp_client` 的通用 provider。
//!
//! 登录位置/方法/请求体配置与登录策略都在 `mptp_client`；本模块只实现
//! [`TrMptpLoginExecutor`]，用共享连接与共享 Cookie 存储发出一次登录请求，并把非 2xx
//! 或传输失败映射成插件错误。这里不包含重试、策略或 Cookie 作用域逻辑。
//!
//! # `auth_`: CLI login-request executor adapter
//!
//! Login location/method/body configuration and login policy live in `mptp_client`. This
//! module only implements [`TrMptpLoginExecutor`]: it sends one login request over the
//! shared connection and cookie store and maps non-2xx/transport failures to plugin errors.
//! It contains no retry, policy or cookie-scope logic.

use std::alloc::Global;

use gen_mcf2::gen_may_cancel_future;
use mptp_client::{
    MptpLoginRequest, MptpPluginError, MptpPlugins, PluggableMptpClient, TrMptpClientBumpExt,
    TrMptpLoginExecutor,
    x_deps::{
        abs_cancel::{self, TrCancellationToken, TrMayCancel},
        abs_mm::CoreAlloc,
        abs_str,
        mm_ptr::Shared,
    },
};
use mptp_smux::{DefaultBump, client::MptpClient};

use crate::{connection::CliConnection, cookies_::CookieStore_};

/// `mptp_client` 登录请求执行器的 CLI 实现。
pub(crate) struct CliLoginExecutor_<Conn: CliConnection> {
    /// 与主请求共享的连接。
    pub(crate) shared_: Shared<Conn, CoreAlloc>,
    /// 与主请求共享的 cookie 存储。
    pub(crate) store_: CookieStore_,
    /// 目标 host（cookie 默认 host）。
    pub(crate) host_: Option<String>,
    /// 是否把连接视作 secure。
    pub(crate) secure_: bool,
}

impl<Conn> TrMptpLoginExecutor for CliLoginExecutor_<Conn>
where
    Conn: CliConnection,
{
    type Error = MptpPluginError<Global>;

    fn execute_login_async<'f, 'r>(
        &'f self,
        request: &'f MptpLoginRequest<'r>,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f {
        LoginExecuteAsync::new(self, request)
    }
}

/// 把任意可显示错误包装为插件失败文本。
fn failed_<E: core::fmt::Display>(error: E) -> MptpPluginError<Global> {
    MptpPluginError::Failed(abs_str::String::from_str_in(
        &error.to_string(),
        Global,
    ))
}

/// 登录请求执行器的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(LoginExecute, pub(crate), new(pub(crate)))]
async fn login_execute_async_<'f, 'r, Conn, K>(
    executor: &'f CliLoginExecutor_<Conn>,
    request: &'f MptpLoginRequest<'r>,
    cancel: K,
) -> Result<(), MptpPluginError<Global>>
where
    Conn: CliConnection,
    K: TrCancellationToken,
{
    let plugins = MptpPlugins::empty().with_cookies(
        executor
            .store_
            .plugin_(executor.host_.as_deref(), executor.secure_),
    );
    let low = MptpClient::<rpc_core_v1::ClientConfig<Conn>>::new(executor.shared_.clone());
    let client: PluggableMptpClient<_, _, DefaultBump> = PluggableMptpClient::new(low, plugins);
    let builder = client.request(request.method(), request.location());
    let sent = if let Some(body) = request.body() {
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
        Result::Err(failed_(format!("登录返回状态 {status}")))
    }
}
