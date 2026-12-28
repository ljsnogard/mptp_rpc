//! MPTP 标准头的数值码与可读名字之间的映射。
//!
//! 命令行既允许用户用 `Body_Size` 这类名字书写标准头，也允许用 `0xA1` 这类数值
//! 书写；展示远端回复时把数值还原成名字。映射集中在次模块，解析与呈现共用同一份
//! 事实。
//!
//! # `header_names`: standard header names and numeric codes
//!
//! The command line accepts standard header names and numeric codes; remote responses
//! are rendered back with the same table.

/// 标准头名字的规范化：忽略大小写，并把 `-` 视作 `_`。
///
/// Normalize a standard header name: case-insensitive and treating `-` as `_`.
fn normalize_(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            '-' => '_',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

/// 标准头的全部「名字 → 数值」条目。
const K_STD_HEADERS_: &[(&str, u16)] = &[
    ("Reserved", 0xA0),
    ("Body_Size", 0xA1),
    ("Body_Type", 0xA2),
    ("Data_Type_Id", 0xA3),
    ("Created_At", 0xA4),
    ("Body_Transfer", 0xA5),
    ("User_Agent", 0xB0),
    ("Accept", 0xB1),
    ("Authorization", 0xB2),
    ("Cookie", 0xB3),
    ("Forwarded", 0xB4),
    ("Server", 0xD0),
    ("Location", 0xD1),
    ("Last_Modified", 0xD2),
    ("Set_Cookie", 0xD3),
    ("ETag", 0xD4),
    ("Cache_Ctrl", 0xD5),
    ("Expires", 0xD6),
    ("Auth_Challenge", 0xD7),
];

/// 按名字查标准头数值码。
///
/// Look up the numeric code of a standard header by its readable name.
pub(crate) fn code_of_(name: &str) -> Option<u16> {
    let wanted = normalize_(name);
    K_STD_HEADERS_
        .iter()
        .find_map(|(candidate, code)| (normalize_(candidate) == wanted).then_some(*code))
}

/// 按数值码查标准头名字。
///
/// Look up the readable name of a standard header by its numeric code.
pub(crate) fn name_of_(code: u16) -> Option<&'static str> {
    K_STD_HEADERS_
        .iter()
        .find_map(|(name, candidate)| (*candidate == code).then_some(*name))
}

/// 把数值码格式化成展示用文本：标准头显示名字，其余显示 `0xNNNN`。
///
/// Format a header code for display: standard headers show their name, others show
/// `0xNNNN`.
pub(crate) fn display_code_(code: u16) -> String {
    match name_of_(code) {
        Some(name) => name.to_string(),
        None => format!("0x{code:04X}"),
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试标准头名字与数值码的双向映射。
    /// Test the bidirectional mapping between standard header names and codes.
    ///
    /// - 手段：用大小写和连字符变体查询已知标准头，再按数值反查名字。
    /// - 判断：名字解析到固定数值码，反查得到规范名字，未知数值码回退为十六进制。
    ///
    /// - Means: query known headers with case/hyphen variants and reverse-lookup names.
    /// - Verdict: names resolve to the fixed codes, reverse lookup returns canonical names,
    ///   and unknown codes fall back to hexadecimal.
    #[test]
    fn std_header_name_mapping_() {
        assert_eq!(code_of_("body-size"), Some(0xA1));
        assert_eq!(code_of_("BODY_SIZE"), Some(0xA1));
        assert_eq!(code_of_("Data-Type-Id"), Some(0xA3));
        assert_eq!(name_of_(0xB1), Some("Accept"));
        assert_eq!(display_code_(0xB1), "Accept");
        assert_eq!(display_code_(0x0010), "0x0010");
        assert_eq!(code_of_("x-custom"), None);
    }
}
