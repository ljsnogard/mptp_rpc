use core::{
    fmt::{self, Write},
    ops::Deref,
};

use crate::{
    error::{ErrorKind, ParseError},
    parser::parse_spans_,
    spans::{HostForm, UriSpans},
};

/// 一个按 RFC 3986 解析的 URI-reference，组件全部借用输入文本。
///
/// 绝对 URI 与相对引用都使用这个类型；需要保证带 scheme 时请使用 [`Uri`]。
/// 解析会校验完整文法，但不做 percent-decoding、大小写归一化或 dot-segment 删除。
///
/// # Examples
///
/// ```
/// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
/// // Test goal/method/verdict: call shown API, build input, assert result.
/// # fn main() -> Result<(), nouri::ParseError> {
/// use nouri::{Host, UriRef};
///
/// let uri = UriRef::parse("https://user@example.com:443/a/b?q=1#top")?;
/// assert_eq!(uri.scheme(), Some("https"));
/// assert_eq!(uri.authority().unwrap().userinfo(), Some("user"));
/// assert_eq!(uri.authority().unwrap().host(), Host::RegName("example.com"));
/// assert_eq!(uri.authority().unwrap().port(), Some("443"));
/// assert_eq!(uri.path(), "/a/b");
/// assert_eq!(uri.query(), Some("q=1"));
/// assert_eq!(uri.fragment(), Some("top"));
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UriRef<'a> {
    scheme_: Option<&'a str>,
    authority_: Option<Authority<'a>>,
    path_: &'a str,
    query_: Option<&'a str>,
    fragment_: Option<&'a str>,
}

impl<'a> UriRef<'a> {
    pub(crate) fn from_spans_(input: &'a str, spans: &UriSpans) -> Self {
        let authority = spans.authority().map(|spans| {
            let host = match spans.host_form() {
                HostForm::RegName => Host::RegName(&input[spans.host()]),
                HostForm::Ipv4 => Host::Ipv4(&input[spans.host()]),
                HostForm::Ipv6 => Host::Ipv6(&input[spans.host()]),
                HostForm::IpvFuture => Host::IpvFuture(&input[spans.host()]),
            };
            Authority {
                userinfo_: spans.userinfo().map(|range| &input[range]),
                host_: host,
                port_: spans.port().map(|range| &input[range]),
            }
        });
        Self {
            scheme_: spans.scheme().map(|range| &input[range]),
            authority_: authority,
            path_: &input[spans.path()],
            query_: spans.query().map(|range| &input[range]),
            fragment_: spans.fragment().map(|range| &input[range]),
        }
    }

    /// 解析任意 RFC 3986 URI-reference（绝对 URI 或相对引用）。
    ///
    /// # Errors
    ///
    /// 输入违反 RFC 3986 文法时返回带字节偏移的 [`ParseError`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriRef::parse("../a/b?x#f")?;
    /// assert_eq!(uri.scheme(), None);
    /// assert_eq!(uri.path(), "../a/b");
    /// assert_eq!(uri.query(), Some("x"));
    /// assert_eq!(uri.fragment(), Some("f"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse(input: &'a str) -> Result<Self, ParseError> {
        let spans = parse_spans_(input)?;
        Ok(Self::from_spans_(input, &spans))
    }

    /// 返回 scheme。
    ///
    /// 相对引用或没有 scheme 的 reference 返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriRef::parse("http://example.com")?;
    /// assert_eq!(uri.scheme(), Some("http"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn scheme(&self) -> Option<&'a str> {
        self.scheme_
    }

    /// 返回 authority；没有 `//` 时返回 `None`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriRef::parse("//example.com")?;
    /// assert!(uri.authority().is_some());
    /// assert!(nouri::UriRef::parse("/path")?.authority().is_none());
    /// # Ok(())
    /// # }
    /// ```
    pub fn authority(&self) -> Option<Authority<'a>> {
        self.authority_
    }

    /// 返回 path。path 始终存在，允许为空。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriRef::parse("?query")?;
    /// assert_eq!(uri.path(), "");
    /// # Ok(())
    /// # }
    /// ```
    pub fn path(&self) -> &'a str {
        self.path_
    }

    /// 返回 query；没有 `?` 时返回 `None`，单独的 `?` 返回 `Some("")`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// assert_eq!(nouri::UriRef::parse("/p?")?.query(), Some(""));
    /// assert_eq!(nouri::UriRef::parse("/p")?.query(), None);
    /// # Ok(())
    /// # }
    /// ```
    pub fn query(&self) -> Option<&'a str> {
        self.query_
    }

    /// 返回 fragment；没有 `#` 时返回 `None`，单独的 `#` 返回 `Some("")`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// assert_eq!(nouri::UriRef::parse("/p#")?.fragment(), Some(""));
    /// assert_eq!(nouri::UriRef::parse("/p")?.fragment(), None);
    /// # Ok(())
    /// # }
    /// ```
    pub fn fragment(&self) -> Option<&'a str> {
        self.fragment_
    }

    /// 按 RFC 3986 的语法重新序列化到任意 [`fmt::Write`] 目标。
    ///
    /// 输出与输入的有效组件一一对应；不会补做归一化。IPv6 / IPvFuture 会重新加上方括号。
    ///
    /// # Errors
    ///
    /// 当底层 writer 返回格式化错误时返回该错误。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() {
    /// use core::fmt::Write;
    /// use nouri::UriRef;
    ///
    /// let uri = UriRef::parse("https://example.com/a?b#c").unwrap();
    /// let mut out = String::new();
    /// uri.write_to(&mut out).unwrap();
    /// assert_eq!(out, "https://example.com/a?b#c");
    /// # }
    /// ```
    pub fn write_to<W: Write>(&self, writer: &mut W) -> fmt::Result {
        if let Some(scheme) = self.scheme_ {
            writer.write_str(scheme)?;
            writer.write_char(':')?;
        }
        if let Some(authority) = self.authority_ {
            writer.write_str("//")?;
            if let Some(userinfo) = authority.userinfo_ {
                writer.write_str(userinfo)?;
                writer.write_char('@')?;
            }
            authority.host_.write_to_(writer)?;
            if let Some(port) = authority.port_ {
                writer.write_char(':')?;
                writer.write_str(port)?;
            }
        }
        writer.write_str(self.path_)?;
        if let Some(query) = self.query_ {
            writer.write_char('?')?;
            writer.write_str(query)?;
        }
        if let Some(fragment) = self.fragment_ {
            writer.write_char('#')?;
            writer.write_str(fragment)?;
        }
        Ok(())
    }
}

impl fmt::Display for UriRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_to(f)
    }
}

/// authority 的借用组件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Authority<'a> {
    userinfo_: Option<&'a str>,
    host_: Host<'a>,
    port_: Option<&'a str>,
}

impl<'a> Authority<'a> {
    /// 返回 userinfo；没有 `@` 时返回 `None`。
    ///
    /// 不进一步拆分 user/password；空 userinfo 返回 `Some("")`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriRef::parse("//user:pass@example.com")?;
    /// assert_eq!(uri.authority().unwrap().userinfo(), Some("user:pass"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn userinfo(&self) -> Option<&'a str> {
        self.userinfo_
    }

    /// 返回 host。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use nouri::{Host, UriRef};
    ///
    /// let uri = UriRef::parse("//[::1]")?;
    /// assert_eq!(uri.authority().unwrap().host(), Host::Ipv6("::1"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn host(&self) -> Host<'a> {
        self.host_
    }

    /// 返回 port；没有 `:` 时返回 `None`，空端口返回 `Some("")`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::UriRef::parse("//example.com:")?;
    /// assert_eq!(uri.authority().unwrap().port(), Some(""));
    /// # Ok(())
    /// # }
    /// ```
    pub fn port(&self) -> Option<&'a str> {
        self.port_
    }
}

/// host 的语法形状，内容借用输入。
///
/// IPv6 / IPvFuture 的内容不包含外层方括号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host<'a> {
    /// `reg-name`，其中也包含看起来像数字和点但不符合 IPv4address 的 host。
    RegName(&'a str),
    /// `IPv4address`。
    Ipv4(&'a str),
    /// 方括号内的 `IPv6address`。
    Ipv6(&'a str),
    /// 方括号内的 `IPvFuture`。
    IpvFuture(&'a str),
}

impl<'a> Host<'a> {
    fn write_to_<W: Write>(&self, writer: &mut W) -> fmt::Result {
        match self {
            Self::RegName(host) | Self::Ipv4(host) => writer.write_str(host),
            Self::Ipv6(host) | Self::IpvFuture(host) => {
                writer.write_char('[')?;
                writer.write_str(host)?;
                writer.write_char(']')
            }
        }
    }
}

/// 保证带 scheme 的绝对 URI。
///
/// 该类型是 [`UriRef`] 的子集；通过 [`TryFrom`] 从解析结果转换，缺少 scheme 时返回
/// [`ErrorKind::MissingScheme`]。
///
/// # Examples
///
/// ```
/// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
/// // Test goal/method/verdict: call shown API, build input, assert result.
/// # fn main() -> Result<(), nouri::ParseError> {
/// use nouri::{Uri, UriRef};
///
/// let absolute = Uri::try_from(UriRef::parse("https://example.com/")?)?;
/// assert_eq!(absolute.scheme(), Some("https"));
/// assert!(Uri::try_from(UriRef::parse("/relative")?).is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uri<'a> {
    inner_: UriRef<'a>,
}

impl<'a> Uri<'a> {
    /// 解析一个必须带 scheme 的绝对 URI。
    ///
    /// # Errors
    ///
    /// 文法错误返回对应的 [`ParseError`]；缺少 scheme 时返回
    /// [`ErrorKind::MissingScheme`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let uri = nouri::Uri::parse("https://example.com/")?;
    /// assert_eq!(uri.path(), "/");
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse(input: &'a str) -> Result<Self, ParseError> {
        let reference = UriRef::parse(input)?;
        Self::try_from(reference)
    }
}

impl<'a> TryFrom<UriRef<'a>> for Uri<'a> {
    type Error = ParseError;

    fn try_from(value: UriRef<'a>) -> Result<Self, Self::Error> {
        if value.scheme_.is_none() {
            return Err(ParseError::new_(ErrorKind::MissingScheme, 0));
        }
        Ok(Self { inner_: value })
    }
}

impl<'a> TryFrom<&'a str> for Uri<'a> {
    type Error = ParseError;

    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl<'a> Deref for Uri<'a> {
    type Target = UriRef<'a>;

    fn deref(&self) -> &Self::Target {
        &self.inner_
    }
}

impl fmt::Display for Uri<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner_.write_to(f)
    }
}
