use core::ops::Range;

/// 对任意输入文本解析后得到的组件字节区间。
///
/// 所有偏移都从输入起点开始计算，并且是 UTF-8 字节偏移。组件区间不包含
/// `:`、`//`、`?`、`#` 这些分隔符；IPv6 / IPvFuture 的 host 区间也不包含
/// 方括号，形状由 [`AuthoritySpans::host_form`] 给出。
///
/// 该类型不借用输入，因此可以用于无法返回连续切片的 [`TrStringView`](https://docs.rs/abs_str)；
/// 需要组件文本时，可以用偏移切连续文本，或使用 `alloc` 特性提供的 owned 接口。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UriSpans {
    scheme_: Option<Range<usize>>,
    authority_: Option<AuthoritySpans>,
    path_: Range<usize>,
    query_: Option<Range<usize>>,
    fragment_: Option<Range<usize>>,
}

impl UriSpans {
    pub(crate) fn from_parts_(
        scheme: Option<Range<usize>>,
        authority: Option<AuthoritySpans>,
        path: Range<usize>,
        query: Option<Range<usize>>,
        fragment: Option<Range<usize>>,
    ) -> Self {
        Self {
            scheme_: scheme,
            authority_: authority,
            path_: path,
            query_: query,
            fragment_: fragment,
        }
    }

    /// 返回 scheme 的字节区间；相对引用没有 scheme。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"https://example.com/a")?;
    /// let spans = parser.finish()?;
    /// assert_eq!(spans.scheme(), Some(0..5));
    /// # Ok(())
    /// # }
    /// ```
    pub fn scheme(&self) -> Option<Range<usize>> {
        self.scheme_.clone()
    }

    /// 返回 authority 各组件的区间；输入中没有 `//` 时返回 `None`。
    ///
    /// 即使 authority 为空（例如 `//`），也会返回 `Some`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"//example.com:80/p")?;
    /// let authority = parser.finish()?.authority().unwrap();
    /// assert_eq!(authority.host(), 2..13);
    /// assert_eq!(authority.port(), Some(14..16));
    /// # Ok(())
    /// # }
    /// ```
    pub fn authority(&self) -> Option<AuthoritySpans> {
        self.authority_.clone()
    }

    /// 返回 path 的字节区间。path 始终存在，允许为空。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"mailto:user@example.com")?;
    /// assert_eq!(parser.finish()?.path(), 7..23);
    /// # Ok(())
    /// # }
    /// ```
    pub fn path(&self) -> Range<usize> {
        self.path_.clone()
    }

    /// 返回 query 的字节区间；没有 `?` 时返回 `None`。
    ///
    /// 单独的 `?` 会产生一个空区间。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"/p?")?;
    /// assert_eq!(parser.finish()?.query(), Some(3..3));
    /// # Ok(())
    /// # }
    /// ```
    pub fn query(&self) -> Option<Range<usize>> {
        self.query_.clone()
    }

    /// 返回 fragment 的字节区间；没有 `#` 时返回 `None`。
    ///
    /// 单独的 `#` 会产生一个空区间。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"/p#top")?;
    /// assert_eq!(parser.finish()?.fragment(), Some(3..6));
    /// # Ok(())
    /// # }
    /// ```
    pub fn fragment(&self) -> Option<Range<usize>> {
        self.fragment_.clone()
    }
}

/// authority 各组件的字节区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthoritySpans {
    userinfo_: Option<Range<usize>>,
    host_: Range<usize>,
    host_form_: HostForm,
    port_: Option<Range<usize>>,
}

impl AuthoritySpans {
    pub(crate) fn from_parts_(
        userinfo: Option<Range<usize>>,
        host: Range<usize>,
        host_form: HostForm,
        port: Option<Range<usize>>,
    ) -> Self {
        Self {
            userinfo_: userinfo,
            host_: host,
            host_form_: host_form,
            port_: port,
        }
    }

    /// 返回 userinfo 的字节区间；没有 `@` 时返回 `None`。
    ///
    /// 空 userinfo（`@host`）会产生空区间。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"//user@example.com")?;
    /// assert_eq!(parser.finish()?.authority().unwrap().userinfo(), Some(2..6));
    /// # Ok(())
    /// # }
    /// ```
    pub fn userinfo(&self) -> Option<Range<usize>> {
        self.userinfo_.clone()
    }

    /// 返回 host 的字节区间。
    ///
    /// 对于 IPv6 / IPvFuture，这个区间不含外层的 `[` 与 `]`。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"//[::1]")?;
    /// assert_eq!(parser.finish()?.authority().unwrap().host(), 3..6);
    /// # Ok(())
    /// # }
    /// ```
    pub fn host(&self) -> Range<usize> {
        self.host_.clone()
    }

    /// 返回 host 的语法形状。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use nouri::HostForm;
    ///
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"//[::1]")?;
    /// assert_eq!(parser.finish()?.authority().unwrap().host_form(), HostForm::Ipv6);
    /// # Ok(())
    /// # }
    /// ```
    pub fn host_form(&self) -> HostForm {
        self.host_form_
    }

    /// 返回 port 的字节区间；没有 `:` 时返回 `None`。
    ///
    /// 空端口（`host:`）会产生空区间。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"//example.com:")?;
    /// assert_eq!(parser.finish()?.authority().unwrap().port(), Some(14..14));
    /// # Ok(())
    /// # }
    /// ```
    pub fn port(&self) -> Option<Range<usize>> {
        self.port_.clone()
    }
}

/// host 的 RFC 3986 语法形状。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostForm {
    /// `reg-name`，例如 `example.com`。
    RegName,
    /// `IPv4address`。
    Ipv4,
    /// 方括号内的 `IPv6address`。
    Ipv6,
    /// 方括号内的 `IPvFuture`。
    IpvFuture,
}
