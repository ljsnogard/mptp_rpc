use core::{
    alloc::Allocator,
    fmt::{self, Write},
};

use abs_str::{TrStringView, str_alloc::String};

use crate::{error::ParseError, parser::parse_spans_, spans::UriSpans, uri::UriRef};

/// 持有完整 URI 文本与组件区间的 URI-reference。
///
/// 文本由 [`abs_str::String<A>`](abs_str::str_alloc::String) 保存，因此可以携带调用者
/// 指定的 allocator。`OwnedUri` 的组件访问通过借用文本和预先解析的 [`UriSpans`] 完成，
/// 不会重复解析。
///
/// # Examples
///
/// ```
/// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
/// // Test goal/method/verdict: call shown API, build input, assert result.
/// # extern crate alloc;
/// # fn main() -> Result<(), nouri::ParseError> {
/// use alloc::alloc::Global;
/// use nouri::{Host, OwnedUri};
///
/// let uri = OwnedUri::parse_in("https://example.com/a?b#c", Global)?;
/// assert_eq!(uri.as_str(), "https://example.com/a?b#c");
/// assert_eq!(uri.as_uri_ref().authority().unwrap().host(), Host::RegName("example.com"));
/// # Ok(())
/// # }
/// ```
pub struct OwnedUri<A: Allocator> {
    text_: String<A>,
    spans_: UriSpans,
}

impl<A: Allocator> OwnedUri<A> {
    pub(crate) fn from_text_spans_(text: String<A>, spans: UriSpans) -> Self {
        Self {
            text_: text,
            spans_: spans,
        }
    }

    /// 复制并解析 `&str`。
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
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::alloc::Global;
    /// use nouri::OwnedUri;
    ///
    /// let uri = OwnedUri::parse_in("/path?q", Global)?;
    /// assert_eq!(uri.as_uri_ref().path(), "/path");
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse_in(input: &str, alloc: A) -> Result<Self, ParseError> {
        let spans = parse_spans_(input)?;
        let text = String::from_str_in(input, alloc);
        Ok(Self::from_text_spans_(text, spans))
    }

    /// 复制并解析任意 `TrStringView<str>`。
    ///
    /// 复制使用 `substrings_iter()` 依次追加片段，因此对分段存储的 view 也能得到完整的
    /// 连续文本。
    ///
    /// # Errors
    ///
    /// view 的内容违反 RFC 3986 文法时返回带逻辑字节偏移的 [`ParseError`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::{alloc::Global, string::String};
    /// use nouri::OwnedUri;
    ///
    /// let input = String::from("//example.com/a");
    /// let uri = OwnedUri::parse_view_in(&input, Global)?;
    /// assert_eq!(uri.as_str(), "//example.com/a");
    /// # Ok(())
    /// # }
    /// ```
    pub fn parse_view_in<S: ?Sized + TrStringView<str>>(
        input: &S,
        alloc: A,
    ) -> Result<Self, ParseError> {
        let spans = UriSpans::parse_view(input)?;
        let mut text = String::new_in(alloc);
        for piece in input.substrings_iter() {
            text.push_str(piece);
        }
        Ok(Self::from_text_spans_(text, spans))
    }

    /// 返回完整的 URI 文本。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::alloc::Global;
    /// use nouri::OwnedUri;
    ///
    /// let uri = OwnedUri::parse_in("https://example.com/", Global)?;
    /// assert_eq!(uri.as_str(), "https://example.com/");
    /// # Ok(())
    /// # }
    /// ```
    pub fn as_str(&self) -> &str {
        self.text_.as_str()
    }

    /// 返回预先解析好的组件区间。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::alloc::Global;
    /// use nouri::OwnedUri;
    ///
    /// let uri = OwnedUri::parse_in("https://example.com/a", Global)?;
    /// assert_eq!(uri.spans().path(), 19..21);
    /// # Ok(())
    /// # }
    /// ```
    pub fn spans(&self) -> UriSpans {
        self.spans_.clone()
    }

    /// 以借用形式返回 [`UriRef`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::alloc::Global;
    /// use nouri::OwnedUri;
    ///
    /// let owned = OwnedUri::parse_in("https://example.com/a", Global)?;
    /// let borrowed = owned.as_uri_ref();
    /// assert_eq!(borrowed.scheme(), Some("https"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn as_uri_ref(&self) -> UriRef<'_> {
        UriRef::from_spans_(self.text_.as_str(), &self.spans_)
    }

    /// 把完整 URI 文本写入任意 [`fmt::Write`] 目标。
    ///
    /// 例如写入 `alloc::string::String` 即可得到由标准 `alloc` 字符串拥有的副本。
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
    /// # extern crate alloc;
    /// # fn main() {
    /// use alloc::{alloc::Global, string::String};
    /// use nouri::OwnedUri;
    ///
    /// let uri = OwnedUri::parse_in("https://example.com/a", Global).unwrap();
    /// let mut out = String::new();
    /// uri.write_to(&mut out).unwrap();
    /// assert_eq!(out, "https://example.com/a");
    /// # }
    /// ```
    pub fn write_to<W: Write>(&self, writer: &mut W) -> fmt::Result {
        writer.write_str(self.text_.as_str())
    }

    /// 取出内部的 [`abs_str::String<A>`](abs_str::str_alloc::String)。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # extern crate alloc;
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// use alloc::alloc::Global;
    /// use nouri::OwnedUri;
    ///
    /// let uri = OwnedUri::parse_in("https://example.com/", Global)?;
    /// let text = uri.into_string();
    /// assert_eq!(text.as_str(), "https://example.com/");
    /// # Ok(())
    /// # }
    /// ```
    pub fn into_string(self) -> String<A> {
        self.text_
    }
}

impl<A: Allocator> fmt::Display for OwnedUri<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_to(f)
    }
}

impl<A: Allocator> fmt::Debug for OwnedUri<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("OwnedUri")
            .field(&self.text_.as_str())
            .finish()
    }
}
