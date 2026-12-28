//! 请求头参数：把单个文本头值解析成业务类型。
//!
//! [`TrFromRouteParam`](crate::TrFromRouteParam) 负责路径参数；本模块提供对称的请求头
//! 参数解析契约，供 `#[rpc(param = "...", from = "header")]` 生成的处理器在业务方法前
//! 完成转换。头名匹配由 [`ControllerBase`](crate::ControllerBase) 负责：文本头名按 ASCII
//! 大小写不敏感匹配，重复头只取第一个值。
//!
//! # `header_param_`: typed request-header parameters
//!
//! This module is the header counterpart of `TrFromRouteParam`. Header lookup is
//! case-insensitive and uses the first value; parsing itself lives here.

use alloc::string::{String, ToString};
use core::fmt;

/// 一个请求头文本值 → Rust 类型。
///
/// 内置实现覆盖 `String`、`bool` 与整数类型；自定义类型可自行实现。解析只接收已经
/// 取出的文本头值，不接触头表，因此不需要 allocator 参数。
pub trait TrFromHeaderParam: Sized {
    /// 从请求头文本解析；缺失由调用方判断，非法值返回 [`HeaderParamError`]。
    fn from_header_value(value: &str) -> Result<Self, HeaderParamError>;
}

/// 请求头参数解析失败。
///
/// 只带静态原因，避免在错误路径上分配；处理器通常据此写 `400 Bad Request`。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeaderParamError {
    /// 失败原因（静态文本）。
    reason_: &'static str,
}

impl HeaderParamError {
    /// 由静态原因构造。
    pub const fn new(reason: &'static str) -> Self {
        HeaderParamError { reason_: reason }
    }

    /// 失败原因。
    pub const fn reason(&self) -> &'static str {
        self.reason_
    }
}

impl fmt::Display for HeaderParamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "非法请求头参数：{}", self.reason_)
    }
}

impl core::error::Error for HeaderParamError {}

impl TrFromHeaderParam for String {
    fn from_header_value(value: &str) -> Result<Self, HeaderParamError> {
        Result::Ok(value.to_string())
    }
}

impl TrFromHeaderParam for bool {
    fn from_header_value(value: &str) -> Result<Self, HeaderParamError> {
        value
            .parse::<bool>()
            .map_err(|_| HeaderParamError::new("不是合法布尔值"))
    }
}

/// 为整数类型生成 `TrFromHeaderParam` 实现。
macro_rules! impl_from_header_param_int_ {
    ($($t:ty),* $(,)?) => {
        $(
            impl TrFromHeaderParam for $t {
                fn from_header_value(value: &str) -> Result<Self, HeaderParamError> {
                    value
                        .parse::<$t>()
                        .map_err(|_| HeaderParamError::new("不是合法整数"))
                }
            }
        )*
    };
}

impl_from_header_param_int_!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试内置请求头解析覆盖字符串、布尔与整数，并拒绝非法值。
    /// Test that built-in header parsing covers strings, bools and integers and rejects
    /// invalid input.
    ///
    /// - 手段：分别用合法/非法文本调用 `String`、`bool`、`u64` 的解析函数。
    /// - 判断：合法输入得到期望值；非法整数与布尔值返回 `Err` 且带静态原因。
    ///
    /// - Means: call the string, bool and integer parsers with valid and invalid text.
    /// - Verdict: valid input yields the expected value; invalid numbers/bools fail with a
    ///   static reason.
    #[test]
    fn header_param_parses_builtins_() {
        assert_eq!(
            String::from_header_value("x-trace"),
            Result::Ok("x-trace".to_string())
        );
        assert_eq!(bool::from_header_value("true"), Result::Ok(true));
        assert_eq!(u64::from_header_value("42"), Result::Ok(42u64));
        assert!(u64::from_header_value("abc").is_err());
        assert!(bool::from_header_value("yes").is_err());
    }

    /// 测试头参数解析错误能映射为稳定原因与可读文本。
    /// Test that a header parsing error exposes a stable reason and readable display text.
    ///
    /// - 手段：构造一个带静态原因的 `HeaderParamError`，读取原因并格式化。
    /// - 判断：`reason()` 返回原原因，`Display` 文本包含该原因。
    ///
    /// - Means: build a `HeaderParamError` with a static reason, read it and format it.
    /// - Verdict: `reason()` returns the original reason and `Display` contains it.
    #[test]
    fn header_param_error_display_() {
        let error = HeaderParamError::new("缺失");
        assert_eq!(error.reason(), "缺失");
        assert!(error.to_string().contains("缺失"));
    }
}
