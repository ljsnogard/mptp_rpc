use core::time::Duration;

pub trait TrCookieView {
    /// 名称，RFC 6265 中 cookie-name
    fn name(&self) -> &str;

    /// 值，RFC 6265 中 cookie-value
    fn value(&self) -> &str;

    /// 作用域：Domain 属性
    fn domain(&self) -> Option<&str>;

    /// 作用域：Path 属性
    fn path(&self) -> Option<&str>;

    /// 过期时间
    fn expiration(&self) -> Expiration;

    fn secure(&self) -> bool;
}

pub trait IntoCookie {
    type Into: TrCookieView;

    fn into_cookie(self) -> Self::Into;
}


/// 每个请求都会对每条候选 Cookie 调用一次，是真正的热路径。
pub trait TrScopeMatch: TrCookieView {
    /// RFC 6265 §5.1.3 domain-match
    fn domain_matches(&self, request_host: &str) -> bool;

    /// RFC 6265 §5.1.4 path-match
    fn path_matches(&self, request_path: &str) -> bool;
}

/// 过期策略
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Expiration {
    /// Max-Age，相对时间
    MaxAge(Duration),
    /// Expires，绝对时间（相对 Unix Epoch）
    ExpiresAt(Duration),
    /// 会话 cookie
    Session,
}
