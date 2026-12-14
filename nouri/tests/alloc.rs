#![cfg(feature = "alloc")]

extern crate alloc;

use alloc::{alloc::Global, string::String};

use nouri::{
    EncodeSet, ErrorKind, Host, HostForm, OwnedUri, UriBuilder, UriSpans, percent_encode_in,
};

/// 测试 builder 从完整组件组装 URI 并输出到各类字符串。
/// - 手段：设置 scheme、userinfo、host、port、path、query、fragment 后调用 `build`，再写入 `alloc::string::String`。
/// - 判断：`as_str` 结果恰好是预期的完整 URI，写出的内容相同，借用视图组件正确。
///
/// Tests assembling a URI from all components and writing it to allocation-backed strings.
/// - Method: set scheme, userinfo, host, port, path, query, and fragment, call
///   `build`, then write into an `alloc::string::String`.
/// - Verdict: `as_str` is the expected URI, the written text is identical, and the
///   borrowed view exposes the right components.
#[test]
fn builder_assembles_components_() {
    let uri = UriBuilder::new()
        .scheme("https")
        .userinfo("user:pass")
        .host("example.com")
        .port("443")
        .path("/a/b")
        .query("x=1")
        .fragment("top")
        .build()
        .expect("valid components");
    let expected = "https://user:pass@example.com:443/a/b?x=1#top";
    assert_eq!(uri.as_str(), expected);
    let borrowed = uri.as_uri_ref();
    assert_eq!(borrowed.scheme(), Some("https"));
    assert_eq!(
        borrowed.authority().unwrap().host(),
        Host::RegName("example.com")
    );
    assert_eq!(borrowed.path(), "/a/b");

    let mut out = String::new();
    uri.write_to(&mut out).expect("write to String");
    assert_eq!(out, expected);
    assert_eq!(uri.to_string(), expected);
}

/// 测试 builder 接受 `alloc::string::String` 作为 `TrStringView` 组件。
/// - 手段：把 scheme、host、path 放进 `alloc::string::String`，以 `&String` 传给 builder。
/// - 判断：组装成功，结果与直接传 `&str` 一致。
///
/// Tests that the builder accepts `alloc::string::String` as a `TrStringView` component.
/// - Method: pass scheme, host, and path as `&String` values.
/// - Verdict: assembly succeeds with the same result as passing `&str`.
#[test]
fn builder_accepts_alloc_string_views_() {
    let scheme = String::from("https");
    let host = String::from("example.com");
    let path = String::from("/a");
    let uri = UriBuilder::new()
        .scheme(&scheme)
        .host(&host)
        .path(&path)
        .build()
        .expect("valid components");
    assert_eq!(uri.as_str(), "https://example.com/a");
}

/// 测试 builder 保留空 userinfo、空 port、空 query、空 fragment 与空 authority。
/// - 手段：分别构造空 authority、空端口、空 query/fragment 与空路径等组合。
/// - 判断：输出保留对应分隔符，且解析后的组件为空字符串而非缺失。
///
/// Tests that the builder preserves empty userinfo, port, query, fragment, and authority.
/// - Method: assemble combinations with empty authority, empty port, empty
///   query/fragment, and empty path.
/// - Verdict: the output keeps the relevant delimiters and the parsed components
///   are empty strings rather than absent.
#[test]
fn builder_preserves_empty_components_() {
    assert_eq!(UriBuilder::new().host("").build().unwrap().as_str(), "//");
    assert_eq!(
        UriBuilder::new()
            .host("example.com")
            .port("")
            .build()
            .unwrap()
            .as_str(),
        "//example.com:"
    );
    assert_eq!(
        UriBuilder::new()
            .path("/a")
            .query("")
            .fragment("")
            .build()
            .unwrap()
            .as_str(),
        "/a?#"
    );
    assert_eq!(
        UriBuilder::new().scheme("http").build().unwrap().as_str(),
        "http:"
    );
    assert_eq!(
        UriBuilder::new()
            .host("[::1]")
            .port("80")
            .build()
            .unwrap()
            .as_str(),
        "//[::1]:80"
    );

    let uri = UriBuilder::new()
        .host("example.com")
        .query("")
        .build()
        .unwrap();
    let borrowed = uri.as_uri_ref();
    assert_eq!(borrowed.authority().unwrap().port(), None);
    assert_eq!(borrowed.query(), Some(""));
    assert_eq!(borrowed.fragment(), None);
}

/// 测试 builder 拒绝会在序列化后重新分界或违反文法的组件。
/// - 手段：分别构造 path 缺前导斜杠、query 含 `#`、非法 scheme、非法端口与多个 `@`。
/// - 判断：返回 Err，边界移动场景的错误类别为 InvalidComponent，语法错误返回对应类别。
///
/// Tests that the builder rejects components that would be re-segmented or are invalid.
/// - Method: construct a path without a leading slash under an authority, a query
///   containing `#`, an invalid scheme, an invalid port, and a second `@`.
/// - Verdict: every build returns Err; boundary shifts use InvalidComponent while
///   syntax errors report the matching kind.
#[test]
fn builder_rejects_invalid_or_resegmented_components_() {
    let error = UriBuilder::new()
        .host("example.com")
        .path("a")
        .build()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidComponent);

    let error = UriBuilder::new()
        .path("/a")
        .query("b#c")
        .build()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidComponent);

    let error = UriBuilder::new()
        .host("example.com")
        .port("x")
        .build()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidPort);

    let error = UriBuilder::new()
        .userinfo("a@b")
        .host("c")
        .build()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidHost);

    let error = UriBuilder::new().scheme("1http").build().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidPath);

    assert!(UriBuilder::new().host("::1").build().is_err());
}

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
/// - 判断：各字符集只保留允许字符，其他字符按 UTF-8 字节输出大写 `%XX`，原有 `%` 变为 `%25`，结果可直接交给 builder。
///
/// Tests component-specific explicit percent-encoding, UTF-8 handling, and existing
/// percent signs.
/// - Method: encode text containing spaces, `/`, `?`, `#`, `%`, and CJK characters
///   with Userinfo, RegName, Path, PathSegment, Query, and Fragment sets.
/// - Verdict: each set keeps only allowed characters, other characters become
///   uppercase `%XX` over UTF-8 bytes, existing `%` becomes `%25`, and the result
///   is accepted by the builder.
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

    let mut full_path = String::from("/");
    full_path.push_str(&segment);
    let uri = UriBuilder::new()
        .scheme("https")
        .host("example.com")
        .path(&full_path)
        .build()
        .expect("encoded components are valid");
    assert_eq!(uri.as_str(), "https://example.com/a%2Fb");
}
