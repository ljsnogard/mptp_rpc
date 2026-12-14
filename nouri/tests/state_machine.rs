use nouri::{ErrorKind, HostForm, ParseError, UriParser, UriSpans};

fn parse_whole_(input: &str) -> Result<UriSpans, ParseError> {
    let mut parser = UriParser::new();
    parser.feed(input.as_bytes())?;
    parser.finish()
}

fn parse_split_(input: &str, split: usize) -> Result<UriSpans, ParseError> {
    let bytes = input.as_bytes();
    let mut parser = UriParser::new();
    parser.feed(&bytes[..split])?;
    parser.feed(&bytes[split..])?;
    parser.finish()
}

fn parse_bytewise_(input: &str) -> Result<UriSpans, ParseError> {
    let mut parser = UriParser::new();
    for byte in input.as_bytes() {
        parser.feed(&[*byte])?;
    }
    parser.finish()
}

fn parse_bytes_whole_(input: &[u8]) -> Result<UriSpans, ParseError> {
    let mut parser = UriParser::new();
    parser.feed(input)?;
    parser.finish()
}

fn parse_bytes_split_(input: &[u8], split: usize) -> Result<UriSpans, ParseError> {
    let mut parser = UriParser::new();
    parser.feed(&input[..split])?;
    parser.feed(&input[split..])?;
    parser.finish()
}

fn parse_bytes_bytewise_(input: &[u8]) -> Result<UriSpans, ParseError> {
    let mut parser = UriParser::new();
    for byte in input {
        parser.feed(&[*byte])?;
    }
    parser.finish()
}

fn check_byte_chunks_(input: &[u8]) {
    let whole = parse_bytes_whole_(input);
    for split in 0..=input.len() {
        assert_eq!(
            parse_bytes_split_(input, split),
            whole,
            "input: {input:?}, split: {split}"
        );
    }
    assert_eq!(
        parse_bytes_bytewise_(input),
        whole,
        "input: {input:?}, bytewise"
    );
}

/// 测试任意切分喂入与整段喂入得到相同的组件区间。
/// - 手段：对一组有效 URI，分别整段、在每个字节位置切成两段、逐字节喂入 `UriParser`。
/// - 判断：所有分片方式得到的 `UriSpans` 完全相等且解析成功。
///
/// Tests that arbitrary chunking and whole-input feeding produce identical spans.
/// - Method: for a set of valid URIs, feed each whole, split at every byte position,
///   and feed byte by byte into `UriParser`.
/// - Verdict: every chunking yields exactly the same `UriSpans` and succeeds.
#[test]
fn chunking_does_not_change_spans_() {
    let inputs = [
        "https://user:pass@example.com:443/a?b#c",
        "//[::1]:80/p",
        "//[v1.x]?q",
        "//host:80@other/p",
        "//user:@host",
        "mailto:user@example.com",
        "a:b/c?d#e",
        "../a/b?x#f",
        "///a",
        "//",
        "http://host/%2F%3f/%E4%B8%AD?q=%26#%23",
        "/a?#",
    ];
    for input in inputs {
        let whole = parse_whole_(input).unwrap_or_else(|error| panic!("{input}: {error}"));
        for split in 0..=input.len() {
            assert_eq!(
                parse_split_(input, split).unwrap_or_else(|error| panic!("{input}: {error}")),
                whole,
                "input: {input}, split: {split}"
            );
        }
        assert_eq!(
            parse_bytewise_(input).unwrap_or_else(|error| panic!("{input}: {error}")),
            whole,
            "input: {input}, bytewise"
        );
    }
}

/// 测试任意切分喂入与整段喂入得到相同的错误类别和字节偏移。
/// - 手段：对一组非法 URI，比较整段、逐字节与所有二分位置的结果。
/// - 判断：所有方式都返回 Err，且 `ParseError` 完全相等。
///
/// Tests that arbitrary chunking and whole-input feeding produce the same error kind
/// and byte offset.
/// - Method: for a set of invalid URIs, compare whole input, byte-by-byte input,
///   and every two-way split.
/// - Verdict: every mode returns Err with an identical `ParseError`.
#[test]
fn chunking_does_not_change_errors_() {
    let inputs = [
        "http://host:abc",
        "http://host:80:90",
        "http://host/%zz",
        "http://host/%2",
        "http://host/%",
        "http://[::1",
        "http://[gg::1]",
        "http://host/path with space",
        "//[v1.x",
        "//@host@other",
        "a b",
        "1a:b",
        ":foo",
        "?q#f#g",
        "http://host:80/path?q b",
        "http://host/#ü",
        "a%",
        "a%2G",
        "http://用户",
    ];
    for input in inputs {
        let whole = parse_whole_(input).expect_err(input);
        for split in 0..=input.len() {
            let error = parse_split_(input, split).expect_err(input);
            assert_eq!(error, whole, "input: {input}, split: {split}");
        }
        let error = parse_bytewise_(input).expect_err(input);
        assert_eq!(error, whole, "input: {input}, bytewise");
    }
}

/// 测试状态机返回的组件区间与 host 形状。
/// - 手段：分段喂入 `https://user@example.com:443/a?b#c` 并检查各区间和 `HostForm`。
/// - 判断：scheme、userinfo、host、port、path、query、fragment 的偏移都精确匹配。
///
/// Tests the component spans and host form returned by the state machine.
/// - Method: feed `https://user@example.com:443/a?b#c` in chunks and inspect spans.
/// - Verdict: scheme, userinfo, host, port, path, query, and fragment offsets all match.
#[test]
fn reports_expected_spans_() {
    let mut parser = UriParser::new();
    parser.feed(b"https://user@").unwrap();
    parser.feed(b"example.com:443/a?b#c").unwrap();
    let spans = parser.finish().expect("valid URI");
    assert_eq!(spans.scheme(), Some(0..5));
    let authority = spans.authority().expect("authority present");
    assert_eq!(authority.userinfo(), Some(8..12));
    assert_eq!(authority.host(), 13..24);
    assert_eq!(authority.host_form(), HostForm::RegName);
    assert_eq!(authority.port(), Some(25..28));
    assert_eq!(spans.path(), 28..30);
    assert_eq!(spans.query(), Some(31..32));
    assert_eq!(spans.fragment(), Some(33..34));

    let mut ipv6_parser = UriParser::new();
    ipv6_parser.feed(b"//[::1]").unwrap();
    let ipv6 = ipv6_parser.finish().expect("valid URI");
    let ipv6_authority = ipv6.authority().expect("authority present");
    assert_eq!(ipv6_authority.host(), 3..6);
    assert_eq!(ipv6_authority.host_form(), HostForm::Ipv6);

    let mut ipv4_parser = UriParser::new();
    ipv4_parser.feed(b"//192.0.2.1").unwrap();
    let ipv4 = ipv4_parser.finish().expect("valid URI");
    assert_eq!(
        ipv4.authority().expect("authority present").host_form(),
        HostForm::Ipv4
    );
}

/// 测试状态机在失败后保持同一个错误。
/// - 手段：让一次 `feed` 失败，随后再次 `feed` 并调用 `finish`。
/// - 判断：后续两次调用都返回与第一次完全相同的错误。
///
/// Tests that the state machine keeps returning the same error after failure.
/// - Method: trigger a failure in `feed`, then call `feed` and `finish` again.
/// - Verdict: both later calls return exactly the original error.
#[test]
fn keeps_error_after_failure_() {
    let mut parser = UriParser::new();
    let first = parser
        .feed(b"http://host/%zz")
        .expect_err("invalid percent-encoding");
    assert_eq!(first.kind(), ErrorKind::InvalidPercentEncoding);
    assert_eq!(parser.feed(b"/more").expect_err("still failed"), first);
    assert_eq!(parser.finish().expect_err("still failed"), first);
}

/// 测试 `UriParser::default` 与 `new` 等价。
/// - 手段：分别用两个构造入口解析相同的 URI。
/// - 判断：两者返回的组件区间完全一致。
///
/// Tests that `UriParser::default` is equivalent to `new`.
/// - Method: parse the same URI through both constructors.
/// - Verdict: both return identical component spans.
#[test]
fn default_equals_new_() {
    let mut from_default = UriParser::default();
    from_default.feed(b"a://b/c").unwrap();
    let mut from_new = UriParser::new();
    from_new.feed(b"a://b/c").unwrap();
    assert_eq!(from_default.finish().unwrap(), from_new.finish().unwrap());
}

/// 测试小长度任意字节串的所有切分方式结果一致。
/// - 手段：用包含分隔符、非法字符与一个非 ASCII 字节的字母表穷举长度 0 到 3 的字节串，
///   分别整段、所有二分位置与逐字节喂入状态机。
/// - 判断：同一字节串的所有喂入方式得到完全相同的 `Result<UriSpans, ParseError>`，且不 panic。
///
/// Tests that all chunking modes agree for every short arbitrary byte string.
/// - Method: enumerate byte strings of length 0 through 3 over an alphabet containing
///   delimiters, invalid characters, and one non-ASCII byte; feed each whole, split at
///   every position, and feed byte by byte.
/// - Verdict: every feeding mode yields the identical `Result<UriSpans, ParseError>`
///   and nothing panics.
#[test]
fn exhaustive_short_byte_sequences_() {
    let alphabet = b"a:/@%?#[]v.02F V\\\x80";
    check_byte_chunks_(&[]);
    for &first in alphabet {
        check_byte_chunks_(&[first]);
        for &second in alphabet {
            check_byte_chunks_(&[first, second]);
            for &third in alphabet {
                check_byte_chunks_(&[first, second, third]);
            }
        }
    }
}
