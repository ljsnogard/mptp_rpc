use core::fmt;

/// 解析或组装 URI 时发生的错误类型。
///
/// 具体的文法错误由 [`ErrorKind`] 表示，[`ParseError::offset`] 给出从本次输入
/// 起点开始计算的字节偏移。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseError {
    kind_: ErrorKind,
    offset_: usize,
}

impl ParseError {
    pub(crate) const fn new_(kind: ErrorKind, offset: usize) -> Self {
        Self {
            kind_: kind,
            offset_: offset,
        }
    }

    /// 返回错误类别。
    ///
    /// # Examples
    ///
    /// ```
    /// use nouri::ErrorKind;
    ///
    /// // 测试：非法端口应返回 InvalidPort。
    /// // Test: an invalid port should report InvalidPort.
    /// let err = nouri::UriRef::parse("//example.com:443x").unwrap_err();
    /// assert_eq!(err.kind(), ErrorKind::InvalidPort);
    /// ```
    pub const fn kind(&self) -> ErrorKind {
        self.kind_
    }

    /// 返回出错位置相对本次输入起点的字节偏移。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// let err = nouri::UriRef::parse("/ok/../bad path").unwrap_err();
    /// assert_eq!(err.offset(), 10);
    /// ```
    pub const fn offset(&self) -> usize {
        self.offset_
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.kind_, self.offset_)
    }
}

impl core::error::Error for ParseError {}

/// URI 文法或组件校验失败的原因。
///
/// `offset` 的具体含义见 [`ParseError::offset`]；组装器产生的
/// [`ErrorKind::InvalidComponent`] 表示某个组件虽然单独看是文本，但序列化后会被
/// 重新分界，不能保持调用者传入的组件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// authority 中、无法归入 host/port 的非法字符。
    InvalidAuthority,
    /// host 组件不符合 RFC 3986 的 host 文法。
    InvalidHost,
    /// port 组件含非数字字符，或 authority 中的 `:` 歧义最终不是合法端口。
    InvalidPort,
    /// path 不符合 RFC 3986 的 path 文法。
    InvalidPath,
    /// query 含非法字符。
    InvalidQuery,
    /// fragment 含非法字符（包括第二个 `#`）。
    InvalidFragment,
    /// `%` 后没有紧接两位十六进制数字。
    InvalidPercentEncoding,
    /// 组装后的文本重新解析时，组件边界与调用者传入的组件不一致。
    InvalidComponent,
    /// 要求绝对 URI，但输入是不带 scheme 的相对引用。
    MissingScheme,
}

impl ErrorKind {
    fn description_(&self) -> &'static str {
        match self {
            Self::InvalidAuthority => "invalid authority",
            Self::InvalidHost => "invalid host",
            Self::InvalidPort => "invalid port",
            Self::InvalidPath => "invalid path",
            Self::InvalidQuery => "invalid query",
            Self::InvalidFragment => "invalid fragment",
            Self::InvalidPercentEncoding => "invalid percent-encoding",
            Self::InvalidComponent => "component would be re-segmented",
            Self::MissingScheme => "missing scheme",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.description_())
    }
}

#[cfg(test)]
mod tests_ {
    extern crate std;

    use super::{ErrorKind, ParseError};

    /// 测试错误显示会同时包含类别和字节偏移。
    /// - 手段：构造带类别与偏移的 [`ParseError`]，用 `format!` 渲染。
    /// - 判断：输出同时包含错误类别描述与 `at byte 7`。
    ///
    /// Tests that the error display includes both kind and byte offset.
    /// - Method: build a [`ParseError`] and render it with `format!`.
    /// - Verdict: the output contains the kind description and `at byte 7`.
    #[test]
    fn display_includes_kind_and_offset_() {
        let err = ParseError::new_(ErrorKind::InvalidPort, 7);
        let text = std::format!("{err}");
        assert!(text.contains("invalid port"));
        assert!(text.contains("at byte 7"));
    }
}
