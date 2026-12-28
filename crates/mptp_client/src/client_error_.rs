//! 标准插件客户端的错误边界。
//!
//! 插件错误仍归插件自己的 allocator 所有；客户端只把自己的错误包装对象放入自身
//! allocator，不复制、不改写插件内部的数据。传输/协议错误保留低层 [`ClientError`]，
//! 取消单独成类，避免把取消伪装成插件失败或传输失败。
//!
//! # `client_error_`: the standard client's error boundary
//!
//! Plugin errors remain owned by the plugin allocator. The client only places the error
//! wrapper object in its own allocator; it never copies or rewrites the plugin's internal
//! data. Transport/protocol failures keep the low-level [`ClientError`], and cancellation
//! is a separate class instead of being disguised as a plugin or transport failure.

use alloc::{alloc::Global, boxed::Box};
use core::{alloc::Allocator, fmt};

use mptp_smux::ClientError;
use mptp_wire::cookies::CookieError;

use crate::x_deps::{mptp_smux, mptp_wire};

/// 一次标准插件客户端操作失败的原因。
///
/// 插件错误以关联插件的 [`core::error::Error`] 装箱保存，客户端只决定放置错误对象的
/// allocator（`A`），不接管插件错误文本的内部 allocator；`source()` 保留原始错误链。
/// 非 200 状态与最终挑战不是错误，仍通过正常的回复前缀返回。
///
/// Plugin errors are stored as boxed [`core::error::Error`] trait objects; the client only
/// chooses the allocator (`A`) for the error object itself and does not take over the
/// plugin's internal allocator. `source()` preserves the original error chain. Non-200
/// statuses and final challenges are not errors; they are returned through the normal
/// response prefix.
pub enum MptpClientError<A: Allocator = Global> {
    /// 低层传输或协议失败（取消已单独映射到 [`Self::Cancelled`]）。
    ///
    /// A low-level transport or protocol failure; cancellation is mapped to
    /// [`Self::Cancelled`] instead.
    Transport(ClientError),

    /// cookie 插件钩子失败；错误对象由客户端的 `A` 装箱，内部数据归插件。
    ///
    /// A cookie plugin hook failed. The error object is boxed in the client allocator
    /// `A`; its internal data still belongs to the plugin.
    CookiePlugin(Box<dyn core::error::Error + 'static, A>),

    /// credential 插件钩子失败；错误对象由客户端的 `A` 装箱，内部数据归插件。
    ///
    /// A credential plugin hook failed. The error object is boxed in the client
    /// allocator `A`; its internal data still belongs to the plugin.
    CredentialPlugin(Box<dyn core::error::Error + 'static, A>),

    /// 客户端用插件给出的目标配置与请求位置构造 cookie 目标失败。
    ///
    /// The client failed to build the cookie target from the plugin's target
    /// configuration and the request location.
    InvalidCookieTarget(CookieError),

    /// 请求初始化器返回了客户端错误；错误对象由客户端的 `A` 装箱。
    ///
    /// A request initialiser returned a client error; the error object is boxed in the
    /// client allocator `A`.
    RequestInitialiser(Box<dyn core::error::Error + 'static, A>),

    /// 通用中间件返回了客户端错误；错误对象由客户端的 `A` 装箱。
    ///
    /// A generic middleware returned a client error; the error object is boxed in the
    /// client allocator `A`.
    Middleware(Box<dyn core::error::Error + 'static, A>),

    /// 重定向策略以错误终止逻辑操作。
    ///
    /// A redirect policy aborted the logical operation with an error.
    Redirect(&'static str),

    /// 中间件短路合成响应没有可读的回复体或后缀流。
    ///
    /// A middleware short-circuit synthetic response has no readable body or suffix stream.
    ShortCircuit,

    /// 调用方取消；不得用陈旧的 401 响应冒充成功。
    ///
    /// The caller cancelled; a stale 401 response must not be returned as success.
    Cancelled,
}

impl<A: Allocator> fmt::Debug for MptpClientError<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MptpClientError::Transport(error) => {
                formatter.debug_tuple("Transport").field(error).finish()
            }
            MptpClientError::CookiePlugin(error) => formatter
                .debug_tuple("CookiePlugin")
                .field(&error.as_ref())
                .finish(),
            MptpClientError::CredentialPlugin(error) => formatter
                .debug_tuple("CredentialPlugin")
                .field(&error.as_ref())
                .finish(),
            MptpClientError::InvalidCookieTarget(error) => formatter
                .debug_tuple("InvalidCookieTarget")
                .field(error)
                .finish(),
            MptpClientError::RequestInitialiser(error) => formatter
                .debug_tuple("RequestInitialiser")
                .field(&error.as_ref())
                .finish(),
            MptpClientError::Middleware(error) => formatter
                .debug_tuple("Middleware")
                .field(&error.as_ref())
                .finish(),
            MptpClientError::Redirect(message) => {
                formatter.debug_tuple("Redirect").field(message).finish()
            }
            MptpClientError::ShortCircuit => formatter.write_str("ShortCircuit"),
            MptpClientError::Cancelled => formatter.write_str("Cancelled"),
        }
    }
}

impl<A: Allocator> fmt::Display for MptpClientError<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MptpClientError::Transport(error) => write!(formatter, "MPTP 传输或协议失败：{error}"),
            MptpClientError::CookiePlugin(error) => {
                write!(formatter, "cookie 插件失败：{error}")
            }
            MptpClientError::CredentialPlugin(error) => {
                write!(formatter, "credential 插件失败：{error}")
            }
            MptpClientError::InvalidCookieTarget(error) => {
                write!(formatter, "构造 cookie 目标失败：{error}")
            }
            MptpClientError::RequestInitialiser(error) => {
                write!(formatter, "请求初始化器失败：{error}")
            }
            MptpClientError::Middleware(error) => {
                write!(formatter, "客户端中间件失败：{error}")
            }
            MptpClientError::Redirect(message) => {
                write!(formatter, "重定向策略失败：{message}")
            }
            MptpClientError::ShortCircuit => {
                formatter.write_str("中间件短路响应没有可读的回复体或后缀流")
            }
            MptpClientError::Cancelled => formatter.write_str("MPTP 操作被取消"),
        }
    }
}

impl<A: Allocator> core::error::Error for MptpClientError<A> {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            MptpClientError::Transport(error) => Option::Some(error),
            MptpClientError::CookiePlugin(error) => Option::Some(error.as_ref()),
            MptpClientError::CredentialPlugin(error) => Option::Some(error.as_ref()),
            MptpClientError::InvalidCookieTarget(error) => Option::Some(error),
            MptpClientError::RequestInitialiser(error) => Option::Some(error.as_ref()),
            MptpClientError::Middleware(error) => Option::Some(error.as_ref()),
            MptpClientError::Redirect(_) => Option::None,
            MptpClientError::ShortCircuit => Option::None,
            MptpClientError::Cancelled => Option::None,
        }
    }
}

impl<A: Allocator> From<ClientError> for MptpClientError<A> {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Cancelled => MptpClientError::Cancelled,
            other => MptpClientError::Transport(other),
        }
    }
}

#[cfg(test)]
mod tests_ {
    use alloc::{
        boxed::Box,
        string::{String, ToString as _},
    };
    use core::error::Error as _;

    use abs_str::str_alloc::String as AllocString;
    use mptp_smux::{ClientError, TransportError};

    use super::*;
    use crate::{plugins::MptpPluginError, x_deps::abs_str};

    /// 测试客户端错误保留插件错误的来源与显示文本。
    /// Test that the client error preserves the plugin error's source and display text.
    ///
    /// - 手段：把一个带文本的 `MptpPluginError` 装箱进 `CredentialPlugin`，再读取
    ///   `Display` 与 `source`。
    /// - 判断：显示文本包含插件原文，错误链中能取到原始插件错误。
    ///
    /// - Means: box a textual `MptpPluginError` into `CredentialPlugin`, then read
    ///   `Display` and `source`.
    /// - Verdict: the display text contains the plugin message and the error chain exposes
    ///   the original plugin error.
    #[test]
    fn plugin_error_is_boxed_with_source_() {
        let detail = AllocString::from_str_in("登录失败", Global);
        let plugin_error = MptpPluginError::<Global>::Failed(detail);
        let boxed: Box<dyn core::error::Error + 'static, Global> =
            Box::new_in(plugin_error, Global);
        let error: MptpClientError = MptpClientError::CredentialPlugin(boxed);
        assert!(error.to_string().contains("credential 插件失败"));
        assert!(error.to_string().contains("登录失败"));
        assert!(error.source().is_some(), "插件错误应保留为 source");
    }

    /// 测试取消与低层错误的映射。
    /// Test the mapping of cancellation and low-level errors.
    ///
    /// - 手段：把 `ClientError::Cancelled` 与一个传输错误分别转换成
    ///   `MptpClientError`。
    /// - 判断：前者变为取消，后者保留在 `Transport` 中并可作为 source 读取。
    ///
    /// - Means: convert `ClientError::Cancelled` and a transport error into
    ///   `MptpClientError` separately.
    /// - Verdict: the former becomes cancelled; the latter stays in `Transport` and is
    ///   available as a source.
    #[test]
    fn low_level_errors_map_to_cancelled_or_transport_() {
        let cancelled: MptpClientError = MptpClientError::from(ClientError::Cancelled);
        assert!(matches!(cancelled, MptpClientError::Cancelled));

        let transport = ClientError::Transport(TransportError::Bind {
            detail: String::from("连接失败"),
        });
        let mapped: MptpClientError = MptpClientError::from(transport);
        assert!(matches!(mapped, MptpClientError::Transport(_)));
        assert!(mapped.source().is_some(), "传输错误应保留为 source");
    }
}
