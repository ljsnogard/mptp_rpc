//! request target 解析与 cookie 作用域匹配。
//!
//! `nouri` 负责 RFC 3986 的 request target 解析；本模块补上 cookie 层明确要求的
//! 规范化：host 的 ASCII 小写、percent-decoding、IP 文本规范化，path 的前导 `/` 与
//! dot-segment 删除，以及 RFC 6265 的 domain-match / path-match / default-path。
//! v1 不做 IDNA（非 ASCII host 会被拒绝），也不内置 Public Suffix List。
//!
//! # `request_target_`: request target parsing and cookie scope matching
//!
//! `nouri` performs RFC 3986 parsing. This module adds the normalization the cookie layer
//! requires: ASCII-lowercased and percent-decoded hosts, canonical IP text, dot-segment
//! removal for paths, and RFC 6265 matching helpers. IDNA and the Public Suffix List are
//! intentionally out of scope for v1.

use alloc::vec::Vec;
use core::{
    alloc::Allocator,
    fmt::Write,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use abs_mptp::{
    cookies::TrCookieRequest,
    x_deps::nouri::{Host, UriRef},
};
use abs_str::str_alloc::String;

use super::shape_::CookieError;

/// 一次请求目标解析并规范化后的 cookie 视图。
///
/// `host_` 为 `None` 表示 request target 没有 authority；此时 jar 不会猜测默认 host。
#[derive(Clone)]
pub struct CookieRequestTarget<A: Allocator> {
    /// 规范化后的 host（不含 userinfo / port）。
    host_: Option<String<A>>,

    /// 规范化后的 path。
    path_: String<A>,

    /// 当前连接是否安全。
    secure_: bool,
}

impl<A: Allocator + Clone> CookieRequestTarget<A> {
    /// 由已经规范化的 host/path 部件构造。
    ///
    /// `host` 为 `None` 表示没有 authority；`path` 会补前导 `/` 并删除 dot-segment。
    pub fn from_parts(
        host: Option<&str>,
        path: &str,
        secure: bool,
        alloc: A,
    ) -> Result<Self, CookieError> {
        let host_ = match host {
            Some(host) => Some(normalize_host(host, alloc.clone())?),
            None => None,
        };
        let path_ = normalize_path(path, alloc);
        Ok(CookieRequestTarget {
            host_: host_,
            path_: path_,
            secure_: secure,
        })
    }

    /// 解析 request target 字符串（可带 scheme / authority / path / query / fragment）。
    ///
    /// `secure` 由连接/传输层给出，不从 URI scheme 推导。
    pub fn from_target(target: &str, secure: bool, alloc: A) -> Result<Self, CookieError> {
        let uri = UriRef::parse(target).map_err(|_| CookieError::InvalidTarget)?;
        let host_ = match uri.authority() {
            Some(authority) => match authority.host() {
                Host::RegName(host) | Host::Ipv4(host) | Host::Ipv6(host) => {
                    Some(normalize_host(host, alloc.clone())?)
                }
                Host::IpvFuture(_) => return Err(CookieError::InvalidHost),
            },
            None => None,
        };
        let path_ = normalize_path(uri.path(), alloc);
        Ok(CookieRequestTarget {
            host_: host_,
            path_: path_,
            secure_: secure,
        })
    }

    /// 规范化后的 host 借用。
    pub fn host_str(&self) -> Option<&str> {
        self.host_.as_ref().map(String::as_str)
    }

    /// 规范化后的 path 借用。
    pub fn path_str(&self) -> &str {
        self.path_.as_str()
    }

    /// 当前连接是否安全。
    pub const fn is_secure(&self) -> bool {
        self.secure_
    }
}

impl<A: Allocator> TrCookieRequest for CookieRequestTarget<A> {
    fn host(&self) -> Option<&str> {
        self.host_.as_ref().map(String::as_str)
    }

    fn path(&self) -> &str {
        self.path_.as_str()
    }

    fn secure(&self) -> bool {
        self.secure_
    }
}

/// 规范化 host：ASCII 小写、percent-decoding、IP 文本规范化。
///
/// 接受不带方括号的普通 host，以及 `[...]` 包裹的 IPv6 文本。非 ASCII host、
/// IPvFuture、非法 percent-encoding 与含非法字符的 reg-name 会被拒绝。
pub fn normalize_host<A: Allocator + Clone>(host: &str, alloc: A) -> Result<String<A>, CookieError> {
    if host.is_empty() {
        return Err(CookieError::InvalidHost);
    }
    if let Some(rest) = host.strip_prefix('[') {
        let Some(inner) = rest.strip_suffix(']') else {
            return Err(CookieError::InvalidHost);
        };
        return format_ipv6_(inner, alloc);
    }
    if let Ok(addr) = host.parse::<Ipv4Addr>() {
        return format_ipv4_(addr, alloc);
    }
    if host.contains(':') {
        return format_ipv6_(host, alloc);
    }
    normalize_reg_name_(host, alloc)
}

/// 规范化 Domain 属性：忽略前导点后按 host 规则处理。
pub fn normalize_domain<A: Allocator + Clone>(
    domain: &str,
    alloc: A,
) -> Result<String<A>, CookieError> {
    let trimmed = domain.trim_start_matches('.');
    if trimmed.is_empty() {
        return Err(CookieError::InvalidHost);
    }
    normalize_host(trimmed, alloc)
}

/// 规范化 path：补前导 `/`、删除 dot-segment、保留末尾 `/`。
///
/// 不做 percent-decoding；重复斜杠按空 segment 丢弃（即折叠）。
pub fn normalize_path<A: Allocator + Clone>(path: &str, alloc: A) -> String<A> {
    let mut segments = Vec::<&str, A>::new_in(alloc.clone());
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                let _ = segments.pop();
            }
            other => segments.push(other),
        }
    }
    let trailing = path.ends_with('/')
        || path.ends_with("/.")
        || path.ends_with("/..")
        || path.is_empty();
    let mut out = String::new_in(alloc);
    out.push_str("/");
    for (index, segment) in segments.iter().enumerate() {
        if index > 0usize {
            out.push_str("/");
        }
        out.push_str(segment);
    }
    if trailing && !segments.is_empty() {
        out.push_str("/");
    }
    out
}

/// RFC 6265 §5.1.4 的 default-path。
///
/// 返回借用自 `request_path` 的父目录；请求 path 为空或不以 `/` 开头时返回 `/`。
pub fn default_path(request_path: &str) -> &str {
    if request_path.is_empty() || !request_path.starts_with('/') {
        return "/";
    }
    match request_path.rfind('/') {
        Some(0usize) | None => "/",
        Some(index) => &request_path[..index],
    }
}

/// RFC 6265 §5.1.3 domain-match（host 与 domain 均需已规范化）。
///
/// host-only 的精确匹配由调用方单独处理；本函数只做 Domain 语义。
pub fn domain_matches(host: &str, domain: &str) -> bool {
    if domain.is_empty() {
        return false;
    }
    if host == domain {
        return true;
    }
    if host.parse::<IpAddr>().is_ok() || domain.parse::<IpAddr>().is_ok() {
        return false;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1usize] == b'.'
}

/// RFC 6265 §5.1.4 path-match（两侧均已规范化）。
pub fn path_matches(cookie_path: &str, request_path: &str) -> bool {
    if cookie_path == request_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    if cookie_path.ends_with('/') {
        return true;
    }
    request_path.as_bytes().get(cookie_path.len()) == Some(&b'/')
}

/// 是否是 IP 字面量 host。
pub fn is_ip_host(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
}

fn hex_digit_(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10u8),
        b'A'..=b'F' => Some(byte - b'A' + 10u8),
        _ => None,
    }
}

fn is_reg_name_byte_(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*'
                | b'+' | b',' | b';' | b'='
        )
}

fn normalize_reg_name_<A: Allocator + Clone>(
    host: &str,
    alloc: A,
) -> Result<String<A>, CookieError> {
    let bytes = host.as_bytes();
    let mut decoded = Vec::with_capacity_in(bytes.len(), alloc.clone());
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            if index + 2usize >= bytes.len() {
                return Err(CookieError::InvalidHost);
            }
            let hi = hex_digit_(bytes[index + 1usize]).ok_or(CookieError::InvalidHost)?;
            let lo = hex_digit_(bytes[index + 2usize]).ok_or(CookieError::InvalidHost)?;
            let value = (hi << 4) | lo;
            if !value.is_ascii() {
                return Err(CookieError::InvalidHost);
            }
            decoded.push(value.to_ascii_lowercase());
            index += 3usize;
        } else {
            if !byte.is_ascii() {
                return Err(CookieError::InvalidHost);
            }
            decoded.push(byte.to_ascii_lowercase());
            index += 1usize;
        }
    }
    while decoded.last() == Some(&b'.') {
        let _ = decoded.pop();
    }
    if decoded.is_empty() || decoded.iter().any(|byte| !is_reg_name_byte_(*byte)) {
        return Err(CookieError::InvalidHost);
    }
    let text = String::from_utf8_in(decoded).map_err(|_| CookieError::InvalidHost)?;
    // 规范化后的文本若恰好是 IP 文本，统一成 IP 的规范写法。
    if let Ok(addr) = text.as_str().parse::<Ipv4Addr>() {
        return format_ipv4_(addr, alloc);
    }
    if let Ok(addr) = text.as_str().parse::<Ipv6Addr>() {
        return format_ipv6_addr_(addr, alloc);
    }
    Ok(text)
}

fn format_ipv4_<A: Allocator>(addr: Ipv4Addr, alloc: A) -> Result<String<A>, CookieError> {
    let mut out = String::new_in(alloc);
    write!(out, "{addr}").map_err(|_| CookieError::InvalidHost)?;
    Ok(out)
}

fn format_ipv6_<A: Allocator + Clone>(text: &str, alloc: A) -> Result<String<A>, CookieError> {
    let addr = text
        .parse::<Ipv6Addr>()
        .map_err(|_| CookieError::InvalidHost)?;
    format_ipv6_addr_(addr, alloc)
}

fn format_ipv6_addr_<A: Allocator>(addr: Ipv6Addr, alloc: A) -> Result<String<A>, CookieError> {
    let mut out = String::new_in(alloc);
    write!(out, "{addr}").map_err(|_| CookieError::InvalidHost)?;
    Ok(out)
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use super::*;

    /// 测试 host 规范化覆盖大小写、percent-decoding、IPv4/IPv6 与非法输入。
    /// Test host normalization covers case folding, percent-decoding, IP forms and
    /// invalid inputs.
    ///
    /// - 手段：对若干输入调用 `normalize_host`。
    /// - 判断：`API.Example.COM` 变 lowercase，`ex%61mple.com` 解码，IPv6 压缩为规范文本，
    ///   非 ASCII 与 IPvFuture 形式报错。
    ///
    /// - Means: call `normalize_host` on several inputs.
    /// - Verdict: uppercase folds to lowercase, percent escapes decode, IPv6 is canonical,
    ///   non-ASCII and bracket/IPvFuture forms are rejected.
    #[test]
    fn normalize_host_cases_() {
        assert_eq!(
            normalize_host("API.Example.COM", Global).expect("合法 host").as_str(),
            "api.example.com"
        );
        assert_eq!(
            normalize_host("ex%61mple.com", Global).expect("合法 host").as_str(),
            "example.com"
        );
        assert_eq!(
            normalize_host("[0:0:0:0:0:0:0:1]", Global)
                .expect("合法 IPv6")
                .as_str(),
            "::1"
        );
        assert_eq!(
            normalize_host("127.0.0.1", Global).expect("合法 IPv4").as_str(),
            "127.0.0.1"
        );
        assert!(normalize_host("例子.com", Global).is_err());
        assert!(normalize_host("[v1.fe80]", Global).is_err());
    }

    /// 测试 path 规范化补前导 `/`、删除 dot-segment 并保留末尾斜杠。
    /// Test path normalization adds a leading slash, removes dot segments and preserves
    /// the trailing slash.
    ///
    /// - 手段：对若干路径调用 `normalize_path`。
    /// - 判断：`/a/../b` 变 `/b`，相对路径变 `/a/b`，`/a//b` 折叠为 `/a/b`，`/a/b/` 保留尾斜杠。
    ///
    /// - Means: call `normalize_path` on several inputs.
    /// - Verdict: dot segments are removed, relative paths gain a leading slash, repeated
    ///   slashes fold, and trailing slashes survive.
    #[test]
    fn normalize_path_cases_() {
        assert_eq!(normalize_path("/a/../b", Global).as_str(), "/b");
        assert_eq!(normalize_path("a/b", Global).as_str(), "/a/b");
        assert_eq!(normalize_path("/a//b", Global).as_str(), "/a/b");
        assert_eq!(normalize_path("/a/b/", Global).as_str(), "/a/b/");
        assert_eq!(normalize_path("", Global).as_str(), "/");
    }

    /// 测试 domain-match 与 path-match 的边界语义。
    /// Test the boundary semantics of domain-match and path-match.
    ///
    /// - 手段：直接调用 `domain_matches` 与 `path_matches`。
    /// - 判断：子域匹配、`badexample.com` 不匹配、IP 不做后缀匹配；`/api/v1` 匹配
    ///   `/api/v1/x` 但不匹配 `/api/v10`。
    ///
    /// - Means: call `domain_matches` and `path_matches` directly.
    /// - Verdict: subdomains match, `badexample.com` does not, IPs do not suffix-match;
    ///   `/api/v1` matches `/api/v1/x` but not `/api/v10`.
    #[test]
    fn match_helpers_() {
        assert!(domain_matches("a.example.com", "example.com"));
        assert!(!domain_matches("badexample.com", "example.com"));
        assert!(!domain_matches("1.2.3.4", "2.3.4"));
        assert!(path_matches("/api/v1", "/api/v1/x"));
        assert!(!path_matches("/api/v1", "/api/v10"));
        assert!(path_matches("/", "/anything"));
    }

    /// 测试从 request target 提取 authority host 与 path 时忽略 port/userinfo 与 query。
    /// Test that parsing a request target extracts host/path while ignoring port, userinfo
    /// and query.
    ///
    /// - 手段：解析 `//user@example.com:8080/api/v1?x=1` 与纯路径 `/api/v1`。
    /// - 判断：前者 host 为 `example.com`、path 为 `/api/v1`；后者 host 为 `None`。
    ///
    /// - Means: parse an authority-bearing target and a path-only target.
    /// - Verdict: the former reports `example.com` and `/api/v1`; the latter has no host.
    #[test]
    fn target_parsing_() {
        let target = CookieRequestTarget::from_target(
            "//user@example.com:8080/api/v1?x=1",
            false,
            Global,
        )
        .expect("合法 target");
        assert_eq!(target.host(), Some("example.com"));
        assert_eq!(target.path(), "/api/v1");
        assert!(!target.secure());

        let path_only =
            CookieRequestTarget::from_target("/api/v1", true, Global).expect("合法 target");
        assert_eq!(path_only.host(), None);
        assert_eq!(path_only.path(), "/api/v1");
        assert!(path_only.secure());
    }
}
