//! MPTP 结构化 Cookie 的 wire 形状、编解码、request target 与内存 jar。
//!
//! 键值形状与头表同构但拥有独立类型命名空间：`CookieKey` 是数字或字符串，
//! `CookieValue` 是数字或带 `type_id` 的 MessagePack 对象。请求 `Cookie` 头是单个
//! 聚合有序数组；响应 `Set-Cookie` 可重复，每个值是一条指令。
//!
//! # `cookies`: structured cookies, codecs and the in-memory jar
//!
//! Header-shaped key/value types in their own namespace, a single aggregate request
//! `Cookie` header, repeated per-directive `Set-Cookie` headers, request target
//! normalization and [`InMemCookiesJar`].

mod jar_;
mod request_target_;
mod shape_;
mod wire_;

#[cfg(test)]
mod tests_;

pub use jar_::InMemCookiesJar;
pub use crate::path::normalize_path;
pub use request_target_::{
    CookieRequestTarget, default_path, domain_matches, is_ip_host, normalize_domain,
    normalize_host, path_matches,
};
pub use shape_::{
    AuthToken, CookieError, CookieHeader, CookieKey, CookieLimits, CookiePair, CookieValue,
    SetCookieDirective, StoredCookie,
};
pub use wire_::{
    auth_token_from_cookie_value, auth_token_to_cookie_value, cookie_header_from_header_val,
    cookie_header_from_header_val_in, cookie_header_to_header_val, decode_cookie_header_payload,
    decode_set_cookie_payload, encode_cookie_header_payload, encode_set_cookie_payload,
    set_cookie_directive_from_header_val, set_cookie_directive_from_header_val_in,
    set_cookie_directive_to_header_val,
};
