#![cfg(feature = "alloc")]

extern crate alloc;

use alloc::{alloc::Global, string::String};

use nouri::{EncodeSet, HostForm, OwnedUri, UriSpans, percent_encode_in};

/// 测试 owned URI 可从 `&str` 与 `alloc::string::String` 构建并保留组件信息。
/// - 手段：用 `OwnedUri::parse_in`、`OwnedUri::parse_view_in` 与 `UriSpans::parse_view` 解析同一 URI。
/// - 判断：文本、span、借用组件与 host 形状一致，`into_string` 与写入 `alloc::string::String` 的结果一致。
///
/// Tests that an owned URI can be built from `&str` and `alloc::string::String`
/// while retaining component information.
/// - Method: parse the same URI with `OwnedUri::parse_in`,
///   `OwnedUri::parse_view_in`, and `UriSpans::parse_view`.
/// - Verdict: text, spans, borrowed components, and host form agree; `into_string`
///   and writing to an `alloc::string::String` produce the same text.
#[test]
fn owned_uri_supports_views_and_writes_() {
    let input = "https://example.com/a?b#c";
    let owned = OwnedUri::parse_in(input, Global).expect("valid URI");
    assert_eq!(owned.as_str(), input);
    assert_eq!(owned.spans().path(), 19..21);
    assert_eq!(
        owned.spans().authority().unwrap().host_form(),
        HostForm::RegName
    );
    let text = owned.into_string();
    assert_eq!(text.as_str(), input);

    let view = String::from(input);
    let spans = UriSpans::parse_view(&view).expect("valid view");
    assert_eq!(spans.authority().unwrap().host_form(), HostForm::RegName);
    let owned = OwnedUri::parse_view_in(&view, Global).expect("valid view");
    assert_eq!(owned.as_str(), input);
    let mut out = String::new();
    owned.write_to(&mut out).expect("write to String");
    assert_eq!(out, input);
}

/// 测试显式 percent-encoding 的字符集差异、UTF-8 编码与已有百分号处理。
/// - 手段：分别用 Userinfo、RegName、Path、PathSegment、Query、Fragment 编码包含空格、`/`、`?`、`#`、`%` 与中文字符的文本。
/// - 判断：各字符集只保留允许字符，其他字符按 UTF-8 字节输出大写 `%XX`，原有 `%` 变为 `%25`。
///
/// Tests component-specific explicit percent-encoding, UTF-8 handling, and existing
/// percent signs.
/// - Method: encode text containing spaces, `/`, `?`, `#`, `%`, and CJK characters
///   with Userinfo, RegName, Path, PathSegment, Query, and Fragment sets.
/// - Verdict: each set keeps only allowed characters, other characters become
///   uppercase `%XX` over UTF-8 bytes, and existing `%` becomes `%25`.
#[test]
fn percent_encode_helpers_match_component_sets_() {
    let path = percent_encode_in("a b/中?x", EncodeSet::Path, Global);
    assert_eq!(path.as_str(), "a%20b/%E4%B8%AD%3Fx");

    let segment = percent_encode_in("a/b", EncodeSet::PathSegment, Global);
    assert_eq!(segment.as_str(), "a%2Fb");

    let userinfo = percent_encode_in("user:name@host", EncodeSet::Userinfo, Global);
    assert_eq!(userinfo.as_str(), "user:name%40host");

    let reg_name = percent_encode_in("例.com", EncodeSet::RegName, Global);
    assert_eq!(reg_name.as_str(), "%E4%BE%8B.com");

    let query = percent_encode_in("a b?/c#d%", EncodeSet::Query, Global);
    assert_eq!(query.as_str(), "a%20b?/c%23d%25");

    let fragment = percent_encode_in("a b?/c#d%", EncodeSet::Fragment, Global);
    assert_eq!(fragment.as_str(), "a%20b?/c%23d%25");
}
