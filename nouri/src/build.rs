use alloc::alloc::Global;
use core::alloc::{Allocator, AllocatorClone};

use abs_str::{TrStringView, str_alloc::String};

use crate::{
    error::{ErrorKind, ParseError},
    owned::OwnedUri,
    parser::parse_spans_,
    uri::{Host, UriRef},
};

fn copy_view_<A: Allocator, V: ?Sized + TrStringView<str>>(alloc: A, view: &V) -> String<A> {
    let mut out = String::new_in(alloc);
    for piece in view.substrings_iter() {
        out.push_str(piece);
    }
    out
}

fn host_matches_(host: Host<'_>, expected: &str) -> bool {
    match host {
        Host::RegName(actual) | Host::Ipv4(actual) => expected == actual,
        Host::Ipv6(actual) | Host::IpvFuture(actual) => {
            let bytes = expected.as_bytes();
            bytes.len() == actual.len() + 2
                && bytes.first() == Some(&b'[')
                && bytes.last() == Some(&b']')
                && &bytes[1..bytes.len() - 1] == actual.as_bytes()
        }
    }
}

/// 把已经编码好的 RFC 3986 组件组装成 URI-reference。
///
/// 本类型由 `uri-build` 特性提供，该特性隐含 `alloc` 与 `nightly`。
///
/// 每个 setter 只复制原始组件文本；真正的校验发生在 [`build`](UriBuilder::build)。
/// `build` 会按规范语法把组件串起来，再解析一次并逐组件比对，确保组件没有因为
/// 含有分隔符等原因被重新分界。因此 builder 接受的组件语义是“已编码的组件文本”，
/// 不会自动做 percent-encoding；从普通文本构造组件时可先使用
/// [`percent_encode_in`](crate::percent_encode_in)。
///
/// 设置 host、userinfo 或 port 中任意一个都会让结果带上 authority；要构造空 authority
/// 可以调用 `host("")`。
///
/// `A` 必须实现 [`core::alloc::AllocatorClone`]。builder 会为每个持有的组件串克隆
/// allocator，并在 `build` 时再克隆一次生成结果串；这些克隆必须彼此等价，而且丢弃其中
/// 一个 allocator 时不得使其它克隆已分配的内存失效。仅有 `Allocator + Clone` 不提供
/// 这一保证。`AllocatorClone` 目前属于 nightly 的 `allocator_ext` 特性。
///
/// # Examples
///
/// ```
/// # extern crate alloc;
/// # fn main() -> Result<(), nouri::ParseError> {
/// use nouri::UriBuilder;
///
/// // 测试：从组件组装一个带 authority、query 与 fragment 的 URI。
/// // Test: assemble a URI with authority, query, and fragment from components.
/// let uri = UriBuilder::new()
///     .scheme("https")
///     .userinfo("user")
///     .host("example.com")
///     .port("443")
///     .path("/a/b")
///     .query("x=1")
///     .fragment("top")
///     .build()?;
/// assert_eq!(uri.as_str(), "https://user@example.com:443/a/b?x=1#top");
/// # Ok(())
/// # }
/// ```
pub struct UriBuilder<A: AllocatorClone> {
    alloc_: A,
    scheme_: Option<String<A>>,
    userinfo_: Option<String<A>>,
    host_: Option<String<A>>,
    port_: Option<String<A>>,
    has_authority_: bool,
    path_: String<A>,
    query_: Option<String<A>>,
    fragment_: Option<String<A>>,
}

impl<A: AllocatorClone> UriBuilder<A> {
    /// 使用指定 allocator 创建空 builder。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::alloc::Global;
    /// use nouri::UriBuilder;
    ///
    /// let uri = UriBuilder::new_in(Global).path("/a").build()?;
    /// assert_eq!(uri.as_str(), "/a");
    /// # Ok(())
    /// # }
    /// ```
    pub fn new_in(alloc: A) -> Self {
        let path = String::new_in(alloc.clone());
        Self {
            alloc_: alloc,
            scheme_: None,
            userinfo_: None,
            host_: None,
            port_: None,
            has_authority_: false,
            path_: path,
            query_: None,
            fragment_: None,
        }
    }

    /// 设置 scheme，覆盖之前的值。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().scheme("https").host("example.com").build()?;
    /// assert_eq!(uri.as_str(), "https://example.com");
    /// # Ok(())
    /// # }
    /// ```
    pub fn scheme<V: ?Sized + TrStringView<str>>(mut self, scheme: &V) -> Self {
        self.scheme_ = Some(copy_view_(self.alloc_.clone(), scheme));
        self
    }

    /// 设置 userinfo，覆盖之前的值，并使结果带有 authority。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().userinfo("user").host("example.com").build()?;
    /// assert_eq!(uri.as_str(), "//user@example.com");
    /// # Ok(())
    /// # }
    /// ```
    pub fn userinfo<V: ?Sized + TrStringView<str>>(mut self, userinfo: &V) -> Self {
        self.userinfo_ = Some(copy_view_(self.alloc_.clone(), userinfo));
        self.has_authority_ = true;
        self
    }

    /// 设置 host，覆盖之前的值，并使结果带有 authority。
    ///
    /// 传入的是完整 host 组件文本；IPv6 / IPvFuture 需要自带方括号，例如 `"[::1]"`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().host("[::1]").build()?;
    /// assert_eq!(uri.as_str(), "//[::1]");
    /// # Ok(())
    /// # }
    /// ```
    pub fn host<V: ?Sized + TrStringView<str>>(mut self, host: &V) -> Self {
        self.host_ = Some(copy_view_(self.alloc_.clone(), host));
        self.has_authority_ = true;
        self
    }

    /// 设置 port，覆盖之前的值，并使结果带有 authority。
    ///
    /// 空字符串表示保留冒号后的空端口（`host:`）。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().host("example.com").port("443").build()?;
    /// assert_eq!(uri.as_str(), "//example.com:443");
    /// # Ok(())
    /// # }
    /// ```
    pub fn port<V: ?Sized + TrStringView<str>>(mut self, port: &V) -> Self {
        self.port_ = Some(copy_view_(self.alloc_.clone(), port));
        self.has_authority_ = true;
        self
    }

    /// 设置 path，覆盖之前的值。默认 path 为空。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().scheme("mailto").path("user@example.com").build()?;
    /// assert_eq!(uri.as_str(), "mailto:user@example.com");
    /// # Ok(())
    /// # }
    /// ```
    pub fn path<V: ?Sized + TrStringView<str>>(mut self, path: &V) -> Self {
        self.path_.clear();
        for piece in path.substrings_iter() {
            self.path_.push_str(piece);
        }
        self
    }

    /// 设置 query，覆盖之前的值；空字符串会生成单独的 `?`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().path("/a").query("x=1").build()?;
    /// assert_eq!(uri.as_str(), "/a?x=1");
    /// # Ok(())
    /// # }
    /// ```
    pub fn query<V: ?Sized + TrStringView<str>>(mut self, query: &V) -> Self {
        self.query_ = Some(copy_view_(self.alloc_.clone(), query));
        self
    }

    /// 设置 fragment，覆盖之前的值；空字符串会生成单独的 `#`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().path("/a").fragment("top").build()?;
    /// assert_eq!(uri.as_str(), "/a#top");
    /// # Ok(())
    /// # }
    /// ```
    pub fn fragment<V: ?Sized + TrStringView<str>>(mut self, fragment: &V) -> Self {
        self.fragment_ = Some(copy_view_(self.alloc_.clone(), fragment));
        self
    }

    /// 序列化并校验组件，返回拥有的 URI-reference。
    ///
    /// # Errors
    ///
    /// 组件不是合法的 RFC 3986 文本时返回解析错误；如果组件本身看起来合法，但串起来后
    /// 会被重新分界（例如 path 在 authority 存在时不以 `/` 开头），返回
    /// [`ErrorKind::InvalidComponent`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() {
    /// let uri = nouri::UriBuilder::new().host("example.com").path("a");
    /// let error = uri.build().unwrap_err();
    /// assert_eq!(error.kind(), nouri::ErrorKind::InvalidComponent);
    /// # }
    /// ```
    pub fn build(self) -> Result<OwnedUri<A>, ParseError> {
        let mut text = String::new_in(self.alloc_.clone());
        if let Some(scheme) = &self.scheme_ {
            text.push_str(scheme.as_str());
            text.push(':');
        }
        if self.has_authority_ {
            text.push_str("//");
            if let Some(userinfo) = &self.userinfo_ {
                text.push_str(userinfo.as_str());
                text.push('@');
            }
            if let Some(host) = &self.host_ {
                text.push_str(host.as_str());
            }
            if let Some(port) = &self.port_ {
                text.push(':');
                text.push_str(port.as_str());
            }
        }
        text.push_str(self.path_.as_str());
        if let Some(query) = &self.query_ {
            text.push('?');
            text.push_str(query.as_str());
        }
        if let Some(fragment) = &self.fragment_ {
            text.push('#');
            text.push_str(fragment.as_str());
        }

        let spans = parse_spans_(text.as_str())?;
        let parsed = UriRef::from_spans_(text.as_str(), &spans);
        if !self.matches_(&parsed) {
            return Err(ParseError::new_(ErrorKind::InvalidComponent, 0));
        }
        Ok(OwnedUri::from_text_spans_(text, spans))
    }

    fn matches_(&self, parsed: &UriRef<'_>) -> bool {
        if parsed.scheme() != self.scheme_.as_deref() {
            return false;
        }
        match (parsed.authority(), self.has_authority_) {
            (None, false) => {}
            (Some(authority), true) => {
                if authority.userinfo() != self.userinfo_.as_deref() {
                    return false;
                }
                if authority.port() != self.port_.as_deref() {
                    return false;
                }
                let expected_host = self.host_.as_deref().unwrap_or("");
                if !host_matches_(authority.host(), expected_host) {
                    return false;
                }
            }
            _ => return false,
        }
        parsed.path() == self.path_.as_str()
            && parsed.query() == self.query_.as_deref()
            && parsed.fragment() == self.fragment_.as_deref()
    }
}

impl UriBuilder<Global> {
    /// 使用 `alloc::alloc::Global` 创建空 builder。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriBuilder::new().path("/a").build()?;
    /// assert_eq!(uri.as_str(), "/a");
    /// # Ok(())
    /// # }
    /// ```
    pub fn new() -> Self {
        Self::new_in(Global)
    }
}

impl Default for UriBuilder<Global> {
    fn default() -> Self {
        Self::new()
    }
}
