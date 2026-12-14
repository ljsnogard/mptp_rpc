//! RFC 3986 的字符分类与主机字面量校验。

pub(crate) fn is_alpha_(byte: u8) -> bool {
    byte.is_ascii_alphabetic()
}

pub(crate) fn is_digit_(byte: u8) -> bool {
    byte.is_ascii_digit()
}

pub(crate) fn is_hexdig_(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

pub(crate) fn is_unreserved_(byte: u8) -> bool {
    is_alpha_(byte) || is_digit_(byte) || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

pub(crate) fn is_sub_delim_(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
    )
}

pub(crate) fn is_scheme_char_(byte: u8) -> bool {
    is_alpha_(byte) || is_digit_(byte) || matches!(byte, b'+' | b'-' | b'.')
}

/// userinfo 中除 `%` 以外的合法字节。
pub(crate) fn is_userinfo_char_(byte: u8) -> bool {
    is_unreserved_(byte) || is_sub_delim_(byte) || byte == b':'
}

/// reg-name 中除 `%` 以外的合法字节。
pub(crate) fn is_reg_name_char_(byte: u8) -> bool {
    is_unreserved_(byte) || is_sub_delim_(byte)
}

/// path 中除 `/`、`%` 以外的合法字节。
pub(crate) fn is_path_char_(byte: u8) -> bool {
    is_unreserved_(byte) || is_sub_delim_(byte) || matches!(byte, b':' | b'@')
}

/// query / fragment 中除 `%` 以外的合法字节。
pub(crate) fn is_query_fragment_char_(byte: u8) -> bool {
    is_path_char_(byte) || matches!(byte, b'/' | b'?')
}

/// IPvFuture 版本号之后的正文字节。
pub(crate) fn is_ipvfuture_body_char_(byte: u8) -> bool {
    is_unreserved_(byte) || is_sub_delim_(byte) || byte == b':'
}

fn is_dec_octet_(part: &[u8]) -> bool {
    match part {
        [d] => is_digit_(*d),
        [first, second] => (b'1'..=b'9').contains(first) && is_digit_(*second),
        [first, second, third] => {
            if !(b'1'..=b'2').contains(first) || !is_digit_(*second) || !is_digit_(*third) {
                return false;
            }
            let value = u16::from(first - b'0') * 100
                + u16::from(second - b'0') * 10
                + u16::from(third - b'0');
            value <= 255
        }
        _ => false,
    }
}

/// 判断字节串是否是 RFC 3986 的 `IPv4address`。
pub(crate) fn is_valid_ipv4_(input: &[u8]) -> bool {
    if input.is_empty() {
        return false;
    }

    let mut octets = 0usize;
    let mut pos = 0usize;
    while pos < input.len() {
        let start = pos;
        while pos < input.len() && input[pos] != b'.' {
            pos += 1;
        }
        if !is_dec_octet_(&input[start..pos]) {
            return false;
        }
        octets += 1;
        if pos < input.len() {
            pos += 1;
            if pos == input.len() {
                return false;
            }
        }
    }
    octets == 4
}

fn parse_hex_groups_(input: &[u8], allow_ipv4_tail: bool) -> Option<u8> {
    if input.is_empty() {
        return Some(0);
    }

    let mut groups = 0u8;
    let mut pos = 0usize;
    loop {
        let start = pos;
        while pos < input.len() && input[pos] != b':' {
            pos += 1;
        }
        let segment = &input[start..pos];
        if segment.is_empty() {
            return None;
        }
        let last = pos == input.len();
        if segment.contains(&b'.') {
            if !allow_ipv4_tail || !last || !is_valid_ipv4_(segment) {
                return None;
            }
            groups = groups.checked_add(2)?;
        } else {
            if segment.len() > 4 || !segment.iter().all(|byte| is_hexdig_(*byte)) {
                return None;
            }
            groups = groups.checked_add(1)?;
        }
        if groups > 8 {
            return None;
        }
        if last {
            break;
        }
        pos += 1;
        if pos == input.len() {
            return None;
        }
    }
    Some(groups)
}

/// 判断字节串是否是 RFC 3986 的 `IPv6address`（不含方括号）。
pub(crate) fn is_valid_ipv6_(input: &[u8]) -> bool {
    let mut double_colon = None;
    let mut pos = 0usize;
    while pos + 1 < input.len() {
        if input[pos] == b':' && input[pos + 1] == b':' {
            if double_colon.is_some() {
                return false;
            }
            double_colon = Some(pos);
            pos += 2;
        } else {
            pos += 1;
        }
    }

    match double_colon {
        Some(index) => {
            let Some(left) = parse_hex_groups_(&input[..index], false) else {
                return false;
            };
            let Some(right) = parse_hex_groups_(&input[index + 2..], true) else {
                return false;
            };
            left.checked_add(right).is_some_and(|groups| groups <= 7)
        }
        None => parse_hex_groups_(input, true) == Some(8),
    }
}

#[cfg(test)]
mod tests_ {
    use super::{is_valid_ipv4_, is_valid_ipv6_};

    /// 测试 IPv4address 校验接受合法地址并拒绝 RFC 不允许的写法。
    /// - 手段：用一组预定义字节串逐一调用 [`is_valid_ipv4_`]。
    /// - 判断：合法组全部返回 `true`，异常组全部返回 `false`。
    ///
    /// Tests that IPv4address validation accepts valid forms and rejects
    /// spellings disallowed by the RFC.
    /// - Method: call [`is_valid_ipv4_`] for each predefined byte string.
    /// - Verdict: all valid forms return `true`, all invalid forms `false`.
    #[test]
    fn ipv4_grammar_() {
        let valid = [
            "0.0.0.0",
            "1.2.3.4",
            "192.168.0.1",
            "255.255.255.255",
            "10.0.0.255",
        ];
        for case in valid {
            assert!(is_valid_ipv4_(case.as_bytes()), "expected valid: {case}");
        }

        let invalid = [
            "",
            "1.2.3",
            "1.2.3.4.5",
            "01.2.3.4",
            "1.2.3.04",
            "256.1.1.1",
            "1.2.3.4.",
            "1..2.3",
            "a.b.c.d",
            ".1.2.3",
        ];
        for case in invalid {
            assert!(!is_valid_ipv4_(case.as_bytes()), "expected invalid: {case}");
        }
    }

    /// 测试 IPv6address 校验处理压缩、IPv4 尾段与非法分组。
    /// - 手段：用一组预定义字节串逐一调用 [`is_valid_ipv6_`]。
    /// - 判断：RFC 合法写法返回 `true`，多余分组、多个 `::`、错误 IPv4 尾段等返回 `false`。
    ///
    /// Tests that IPv6address validation handles compression, IPv4 tails, and
    /// invalid group counts.
    /// - Method: call [`is_valid_ipv6_`] for each predefined byte string.
    /// - Verdict: RFC-valid spellings return `true`; extra groups, multiple
    ///   `::`, and malformed IPv4 tails return `false`.
    #[test]
    fn ipv6_grammar_() {
        let valid = [
            "::",
            "::1",
            "1::",
            "2001:db8::1",
            "1:2:3:4:5:6:7:8",
            "1:2:3:4:5:6:192.0.2.1",
            "::ffff:192.0.2.128",
            "fe80::1",
            "1:2:3:4:5:6:7::",
        ];
        for case in valid {
            assert!(is_valid_ipv6_(case.as_bytes()), "expected valid: {case}");
        }

        let invalid = [
            ":",
            ":::",
            "1:2:3:4:5:6:7",
            "1:2:3:4:5:6:7:8:9",
            "1:2:3:4:5:6:7:8::",
            "1:2:3:4:5:6:7::8",
            "1::2::3",
            "192.0.2.1::",
            "::192.168.001.1",
            "gggg::1",
            "1:2:3:4:5:6:7:8%eth0",
            "1:2:3:4:5:6:7:192.0.2.1",
            "1:2:3:4:5:6:7:8:192.0.2.1",
        ];
        for case in invalid {
            assert!(!is_valid_ipv6_(case.as_bytes()), "expected invalid: {case}");
        }
    }
}
