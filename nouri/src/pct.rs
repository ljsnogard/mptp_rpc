use core::alloc::Allocator;

use abs_str::{TrStringView, str_alloc::String};

use crate::grammar::{
    is_path_char_, is_query_fragment_char_, is_reg_name_char_, is_userinfo_char_,
};

/// 显式 percent-encoding 时使用的组件字符集。
///
/// 这些字符集对应 RFC 3986 中各组件允许的未编码字节；`%` 本身不在任何字符集中，
/// 因此输入中已有的 `%` 会被编码成 `%25`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodeSet {
    /// `userinfo`：`unreserved / sub-delims / ":"`。
    Userinfo,
    /// `reg-name`：`unreserved / sub-delims`。不做 IDNA。
    RegName,
    /// 完整 path：`pchar / "/"`。
    Path,
    /// 单个 path segment：`pchar`，会编码 `/`。
    PathSegment,
    /// `query`：`pchar / "/" / "?"`。
    Query,
    /// `fragment`：`pchar / "/" / "?"`。
    Fragment,
}

impl EncodeSet {
    fn is_allowed_(&self, byte: u8) -> bool {
        match self {
            Self::Userinfo => is_userinfo_char_(byte),
            Self::RegName => is_reg_name_char_(byte),
            Self::Path => is_path_char_(byte) || byte == b'/',
            Self::PathSegment => is_path_char_(byte),
            Self::Query | Self::Fragment => is_query_fragment_char_(byte),
        }
    }
}

/// 把未编码文本按指定组件字符集做显式 percent-encoding。
///
/// 输入中的 `%` 不做转义识别，会被编码为 `%25`；非 ASCII 字符按 UTF-8 字节逐个编码，
/// 十六进制数字使用大写。该函数不做 IDNA、大小写归一化或 dot-segment 处理。
///
/// # Examples
///
/// ```
/// # extern crate alloc;
/// use alloc::alloc::Global;
/// use nouri::{EncodeSet, percent_encode_in};
///
/// // 测试：Path 保留斜杠，PathSegment 编码斜杠，非 ASCII 按 UTF-8 编码。
/// // Test: Path keeps slashes, PathSegment encodes slashes, and non-ASCII
/// // text is encoded as UTF-8 octets.
/// let path = percent_encode_in("a b/中", EncodeSet::Path, Global);
/// assert_eq!(path.as_str(), "a%20b/%E4%B8%AD");
/// let segment = percent_encode_in("a/b", EncodeSet::PathSegment, Global);
/// assert_eq!(segment.as_str(), "a%2Fb");
/// ```
pub fn percent_encode_in<A, V>(input: &V, set: EncodeSet, alloc: A) -> String<A>
where
    A: Allocator,
    V: ?Sized + TrStringView<str>,
{
    const HEX_DIGITS: [u8; 16] = *b"0123456789ABCDEF";

    let mut out = String::new_in(alloc);
    let mut utf8 = [0u8; 4];
    for character in input.chars() {
        if character.is_ascii() && set.is_allowed_(character as u8) {
            out.push(character);
        } else {
            for &byte in character.encode_utf8(&mut utf8).as_bytes() {
                out.push('%');
                out.push(HEX_DIGITS[(byte >> 4) as usize] as char);
                out.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
            }
        }
    }
    out
}
