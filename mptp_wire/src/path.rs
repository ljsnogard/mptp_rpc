//! MPTP 资源路径的 canonical path 规则。
//!
//! `location` 是资源路径，不是 RFC 3986 request target；本模块只定义路径规范化，
//! 不解析 scheme / authority / query / fragment，也不做 percent-decoding。
//!
//! 规则：
//!
//! - 补前导 `/`；
//! - 丢弃空段（折叠重复 `/`）与 `.` 段；`..` 段弹出前一段；
//! - 保留一个尾 `/`（含空串与以 `/`、`/.`、`/..` 结尾的输入）；
//! - 不做 percent-decoding（`%2F` 不拆段），也不剥离 `?` / `#`（它们只是路径文本）。
//!
//! 该规则由协议 / 请求入口统一定义；服务端路由、`MptpContext` 与 Cookie 作用域使用
//! 同一份 canonical path。路由模式（`{id}` / `{*rest}` / `{{` / `}}`）不参与这里的
//! 解析。
//!
//! # `path`: the canonical path rule
//!
//! `location` is a resource path, not an RFC 3986 request target. This module only
//! defines path canonicalization: leading slash, dot-segment removal, repeated-slash
//! folding, a single preserved trailing slash, and no percent-decoding or query/fragment
//! stripping. Routing, context and cookie scopes all consume the same canonical path.

use alloc::vec::Vec;
use core::alloc::Allocator;

use abs_str::str_alloc::String;

/// 规范化资源路径：补前导 `/`、删除 dot-segment、折叠重复 `/`、保留尾 `/`。
///
/// 不做 percent-decoding；`?` / `#` 作为路径文本原样保留，因为 `location` 是资源路径
/// 而不是 RFC 3986 request target。
///
/// # Examples
///
/// ```
/// use mptp_wire::path::normalize_path;
/// use std::alloc::Global;
///
/// assert_eq!(normalize_path("/a/../b", Global).as_str(), "/b");
/// assert_eq!(normalize_path("a//b/", Global).as_str(), "/a/b/");
/// assert_eq!(normalize_path("/a%2Fb", Global).as_str(), "/a%2Fb");
/// ```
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
    let trailing =
        path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..") || path.is_empty();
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

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use super::*;

    /// 测试 canonical path 规则覆盖 dot-segment、重复斜杠、尾斜杠与保留百分比编码。
    /// Test that the canonical path rule covers dot segments, repeated slashes, trailing
    /// slashes and preserved percent-encoding.
    ///
    /// - 手段：对若干输入调用 `normalize_path`。
    /// - 判断：`/a/../b` 变 `/b`，相对路径补前导 `/`，`/a//b` 折叠重复斜杠，
    ///   `/a/b/` 保留尾斜杠，空串变 `/`，`%2F` 与 `?` 保持原样。
    ///
    /// - Means: call `normalize_path` on several inputs.
    /// - Verdict: dot segments are removed, relative paths gain a leading slash, repeated
    ///   slashes fold, trailing slashes survive, the empty path becomes `/`, and percent
    ///   escapes and `?` are preserved verbatim.
    #[test]
    fn normalize_path_cases_() {
        assert_eq!(normalize_path("/a/../b", Global).as_str(), "/b");
        assert_eq!(normalize_path("a/b", Global).as_str(), "/a/b");
        assert_eq!(normalize_path("/a//b", Global).as_str(), "/a/b");
        assert_eq!(normalize_path("/a/b/", Global).as_str(), "/a/b/");
        assert_eq!(normalize_path("", Global).as_str(), "/");
        assert_eq!(
            normalize_path("/a/%2e%2e/b", Global).as_str(),
            "/a/%2e%2e/b"
        );
        assert_eq!(normalize_path("/a%2Fb", Global).as_str(), "/a%2Fb");
        assert_eq!(normalize_path("/a?x=1", Global).as_str(), "/a?x=1");
        assert_eq!(normalize_path("/a/..", Global).as_str(), "/");
        assert_eq!(normalize_path("/a/b/..", Global).as_str(), "/a/");
    }
}
