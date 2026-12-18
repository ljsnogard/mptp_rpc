//! 插件钩子共享的请求元数据。
//!
//! 元数据只是借用的方法/位置视图，不拥有分配，也不携带 allocator；插件需要保留数据时
//! 必须复制到自己选择的所有权对象中。
//!
//! # `request_meta_`: shared request metadata for plugin hooks
//!
//! The metadata is a borrowed method/location view. It owns no allocation and carries no
//! allocator; plugins that need to retain data must copy it into their own owned objects.

use abs_mptp::spec::access_method::AccessMethod;

use crate::x_deps::abs_mptp;

/// 一次插件钩子的请求元数据视图。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::access_method::AccessMethod;
/// use mptp_client::{plugins::MptpRequestMeta, x_deps::*};
///
/// let meta = MptpRequestMeta::new(AccessMethod::View, "/api/me");
/// assert_eq!(meta.method(), AccessMethod::View);
/// assert_eq!(meta.location(), "/api/me");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MptpRequestMeta<'a> {
    /// 访问方法。
    method_: AccessMethod,

    /// 请求资源位置。
    location_: &'a str,
}

impl<'a> MptpRequestMeta<'a> {
    /// 由方法与位置构造请求元数据。
    ///
    /// Build request metadata from the access method and location.
    pub const fn new(method: AccessMethod, location: &'a str) -> Self {
        MptpRequestMeta {
            method_: method,
            location_: location,
        }
    }

    /// 本请求的访问方法。
    ///
    /// The access method of this request.
    pub const fn method(&self) -> AccessMethod {
        self.method_
    }

    /// 本请求的资源位置。
    ///
    /// The resource location of this request.
    pub fn location(&self) -> &'a str {
        self.location_
    }
}
