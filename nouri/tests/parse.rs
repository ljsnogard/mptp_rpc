use nouri::{ErrorKind, Host, Uri, UriRef};

fn host_of_(input: &str) -> Host<'_> {
    UriRef::parse(input)
        .expect("valid URI")
        .authority()
        .expect("authority present")
        .host()
}

/// 测试绝对 URI 的完整组件拆分与序列化往返。
/// - 手段：解析 `https://user:pass@example.com:8443/a/b?x=1&y=2#frag`。
/// - 判断：scheme、userinfo、host、port、path、query、fragment 均与预期一致，且 Display 还原原串。
///
/// Tests complete component splitting and serialization round-trip of an absolute URI.
/// - Method: parse `https://user:pass@example.com:8443/a/b?x=1&y=2#frag`.
/// - Verdict: scheme, userinfo, host, port, path, query, and fragment match expectations,
///   and Display reproduces the original text.
#[test]
fn parses_absolute_uri_components_() {
    let input = "https://user:pass@example.com:8443/a/b?x=1&y=2#frag";
    let uri = UriRef::parse(input).expect("valid URI");
    assert_eq!(uri.scheme(), Some("https"));
    let authority = uri.authority().expect("authority present");
    assert_eq!(authority.userinfo(), Some("user:pass"));
    assert_eq!(authority.host(), Host::RegName("example.com"));
    assert_eq!(authority.port(), Some("8443"));
    assert_eq!(uri.path(), "/a/b");
    assert_eq!(uri.query(), Some("x=1&y=2"));
    assert_eq!(uri.fragment(), Some("frag"));
    assert_eq!(format!("{uri}"), input);
}

/// 测试相对引用与空引用按 RFC 3986 解析。
/// - 手段：解析空串、`?`、`#`、相对路径、以 `//` 开头的网络路径引用和绝对路径。
/// - 判断：缺少的组件为 None，空组件、空 query/fragment 保留空字符串，网络路径解析出 authority。
///
/// Tests relative references and the empty reference per RFC 3986.
/// - Method: parse the empty string, `?`, `#`, relative paths, a network-path
///   reference starting with `//`, and an absolute path.
/// - Verdict: absent components are None; empty components and empty
///   query/fragment remain empty strings; the network-path reference yields an authority.
#[test]
fn parses_relative_references_() {
    let empty = UriRef::parse("").expect("empty reference is valid");
    assert_eq!(empty.scheme(), None);
    assert!(empty.authority().is_none());
    assert_eq!(empty.path(), "");
    assert_eq!(empty.query(), None);
    assert_eq!(empty.fragment(), None);

    let query_only = UriRef::parse("?").expect("query-only reference");
    assert_eq!(query_only.path(), "");
    assert_eq!(query_only.query(), Some(""));

    let fragment_only = UriRef::parse("#").expect("fragment-only reference");
    assert_eq!(fragment_only.path(), "");
    assert_eq!(fragment_only.fragment(), Some(""));

    let relative = UriRef::parse("../a/b?x#f").expect("relative reference");
    assert_eq!(relative.scheme(), None);
    assert_eq!(relative.path(), "../a/b");
    assert_eq!(relative.query(), Some("x"));
    assert_eq!(relative.fragment(), Some("f"));

    let network = UriRef::parse("//example.com/p").expect("network-path reference");
    assert_eq!(network.scheme(), None);
    assert_eq!(
        network.authority().unwrap().host(),
        Host::RegName("example.com")
    );
    assert_eq!(network.path(), "/p");

    let absolute_path = UriRef::parse("/a/b").expect("absolute path");
    assert!(absolute_path.authority().is_none());
    assert_eq!(absolute_path.path(), "/a/b");
}

/// 测试 host 的四种语法形状与 IPv4 首匹配规则。
/// - 手段：分别解析普通域名、合法/非法 IPv4 形状、IPv6 与 IPvFuture。
/// - 判断：合法 IPv4 归为 Ipv4，失败但合法的 reg-name 仍归为 RegName，方括号字面量归为对应类型。
///
/// Tests the four host forms and IPv4 first-match behavior.
/// - Method: parse ordinary names, valid and invalid IPv4 shapes, IPv6, and IPvFuture.
/// - Verdict: valid IPv4 becomes Ipv4, strings that fail IPv4 but are still valid
///   reg-names become RegName, and bracketed literals map to their matching variants.
#[test]
fn classifies_host_forms_() {
    assert_eq!(host_of_("//example.com"), Host::RegName("example.com"));
    assert_eq!(host_of_("//192.168.0.1"), Host::Ipv4("192.168.0.1"));
    assert_eq!(host_of_("//0.0.0.0"), Host::Ipv4("0.0.0.0"));
    assert_eq!(host_of_("//255.255.255.255"), Host::Ipv4("255.255.255.255"));
    assert_eq!(host_of_("//256.0.0.1"), Host::RegName("256.0.0.1"));
    assert_eq!(host_of_("//01.2.3.4"), Host::RegName("01.2.3.4"));
    assert_eq!(host_of_("//[::1]"), Host::Ipv6("::1"));
    assert_eq!(host_of_("//[2001:db8::1]"), Host::Ipv6("2001:db8::1"));
    assert_eq!(host_of_("//[v1.x]"), Host::IpvFuture("v1.x"));
    assert_eq!(host_of_("//[V1.x]"), Host::IpvFuture("V1.x"));
    assert_eq!(host_of_("//example.com:80"), Host::RegName("example.com"));
    assert_eq!(host_of_("//192.168.0.1:80"), Host::Ipv4("192.168.0.1"));
}

/// 测试空组件、空 authority 与 userinfo/port 的冒号歧义。
/// - 手段：解析 `//`、`http://`、空 userinfo、空 port、空 host，以及 `host:80@other`。
/// - 判断：空组件保留为空串；`host:80@other` 的 `host:80` 属于 userinfo，而不是 host 与 port。
///
/// Tests empty components, empty authorities, and colon ambiguity in userinfo/port.
/// - Method: parse `//`, `http://`, empty userinfo, empty port, empty host, and
///   `host:80@other`.
/// - Verdict: empty components remain empty strings; in `host:80@other`, `host:80`
///   is userinfo rather than a host/port pair.
#[test]
fn handles_empty_and_ambiguous_authority_() {
    let empty_authority = UriRef::parse("//").expect("empty authority");
    let authority = empty_authority.authority().expect("authority present");
    assert_eq!(authority.userinfo(), None);
    assert_eq!(authority.host(), Host::RegName(""));
    assert_eq!(authority.port(), None);
    assert_eq!(empty_authority.path(), "");

    let scheme_only = UriRef::parse("http://").expect("empty authority after scheme");
    assert_eq!(scheme_only.scheme(), Some("http"));
    assert_eq!(scheme_only.authority().unwrap().host(), Host::RegName(""));
    assert_eq!(scheme_only.path(), "");

    let triple_slash = UriRef::parse("///a").expect("empty authority plus path");
    assert_eq!(triple_slash.authority().unwrap().host(), Host::RegName(""));
    assert_eq!(triple_slash.path(), "/a");

    assert_eq!(
        UriRef::parse("//example.com:")
            .unwrap()
            .authority()
            .unwrap()
            .port(),
        Some("")
    );
    assert_eq!(
        UriRef::parse("//@host")
            .unwrap()
            .authority()
            .unwrap()
            .userinfo(),
        Some("")
    );
    assert_eq!(
        UriRef::parse("//:80").unwrap().authority().unwrap().host(),
        Host::RegName("")
    );
    assert_eq!(
        UriRef::parse("//:80").unwrap().authority().unwrap().port(),
        Some("80")
    );
    assert_eq!(
        UriRef::parse("//user:@host")
            .unwrap()
            .authority()
            .unwrap()
            .userinfo(),
        Some("user:")
    );
    let ambiguous = UriRef::parse("//host:80@other").unwrap();
    let ambiguous_authority = ambiguous.authority().unwrap();
    assert_eq!(ambiguous_authority.userinfo(), Some("host:80"));
    assert_eq!(ambiguous_authority.host(), Host::RegName("other"));
    assert_eq!(ambiguous_authority.port(), None);

    let empty_host_with_port = UriRef::parse("http://user@:80").unwrap();
    let empty_host_authority = empty_host_with_port.authority().unwrap();
    assert_eq!(empty_host_authority.userinfo(), Some("user"));
    assert_eq!(empty_host_authority.host(), Host::RegName(""));
    assert_eq!(empty_host_authority.port(), Some("80"));
}

/// 测试绝对 URI 子集的 `TryFrom` 转换与 MissingScheme 错误。
/// - 手段：分别用 `Uri::parse`、`TryFrom<&str>`、`TryFrom<UriRef>` 转换绝对与相对输入。
/// - 判断：合法绝对 URI 成功且三种入口结果相同；相对输入返回 MissingScheme。
///
/// Tests the absolute-URI subset conversions and the MissingScheme error.
/// - Method: convert absolute and relative inputs via `Uri::parse`,
///   `TryFrom<&str>`, and `TryFrom<UriRef>`.
/// - Verdict: valid absolute URIs succeed and all three entry points agree;
///   relative inputs return MissingScheme.
#[test]
fn absolute_uri_conversions_() {
    let parsed = Uri::parse("https://example.com/").expect("absolute URI");
    let from_str: Uri<'_> = "https://example.com/".try_into().expect("TryFrom<&str>");
    let reference = UriRef::parse("https://example.com/").expect("valid reference");
    let from_ref: Uri<'_> = reference.try_into().expect("TryFrom<UriRef>");
    assert_eq!(parsed, from_str);
    assert_eq!(parsed, from_ref);

    let missing = Uri::parse("/relative").unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::MissingScheme);
    let missing = Uri::try_from(UriRef::parse("?q").unwrap()).unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::MissingScheme);
    let missing = Uri::parse("http://host:bad").unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::InvalidPort);
}

/// 测试 RFC 3986 非法输入被拒绝且错误类别符合预期。
/// - 手段：逐个解析预定义的非法 URI，记录 `ParseError::kind`。
/// - 判断：每个输入都返回 Err，且错误类别与表中预期一致。
///
/// Tests that RFC 3986-invalid inputs are rejected with the expected error kinds.
/// - Method: parse predefined invalid URIs and inspect `ParseError::kind`.
/// - Verdict: every input returns Err and its kind matches the expected table entry.
#[test]
fn rejects_invalid_cases_() {
    let cases = [
        ("http://example.com:abc", ErrorKind::InvalidPort),
        ("http://host:80:90", ErrorKind::InvalidPort),
        ("http://user:pass", ErrorKind::InvalidPort),
        ("http://host:8a", ErrorKind::InvalidPort),
        ("http://user@host@other", ErrorKind::InvalidHost),
        ("http://[::1", ErrorKind::InvalidHost),
        ("http://[gg::1]", ErrorKind::InvalidHost),
        ("http://[::1]x", ErrorKind::InvalidHost),
        ("//[]", ErrorKind::InvalidHost),
        ("//[v1.]", ErrorKind::InvalidHost),
        ("//[v1.x", ErrorKind::InvalidHost),
        ("http://host/path with space", ErrorKind::InvalidPath),
        ("http://host/path/ü", ErrorKind::InvalidPath),
        ("http://host/a?q b", ErrorKind::InvalidQuery),
        ("http://host/a#f#g", ErrorKind::InvalidFragment),
        ("http://host/%", ErrorKind::InvalidPercentEncoding),
        ("http://host/%2", ErrorKind::InvalidPercentEncoding),
        ("http://host/%zz", ErrorKind::InvalidPercentEncoding),
        ("http://host/%2G", ErrorKind::InvalidPercentEncoding),
        ("http://exa mple.com", ErrorKind::InvalidAuthority),
        ("a b", ErrorKind::InvalidPath),
        ("1a:b", ErrorKind::InvalidPath),
        (":foo", ErrorKind::InvalidPath),
    ];
    for (input, expected) in cases {
        let error = UriRef::parse(input).expect_err(input);
        assert_eq!(error.kind(), expected, "input: {input}");
    }
}

/// 测试 percent-encoding 只做语法校验而不解码，且不做大小写或 dot-segment 归一化。
/// - 手段：解析含 `%2F`、UTF-8 百分号序列、大小写混合和 `..` 的输入。
/// - 判断：组件文本保持原样，Display 还原输入。
///
/// Tests that percent-encoding is syntax-checked but not decoded, and that case or
/// dot-segment normalization is not performed.
/// - Method: parse inputs containing `%2F`, UTF-8 percent sequences, mixed case, and `..`.
/// - Verdict: component text is preserved verbatim and Display reproduces the input.
#[test]
fn preserves_encoded_and_unnormalized_text_() {
    let input = "HTTP://Example.COM/a/../%2F%3f/%E4%B8%AD?q=%26#%23";
    let uri = UriRef::parse(input).expect("valid URI");
    assert_eq!(uri.scheme(), Some("HTTP"));
    assert_eq!(
        uri.authority().unwrap().host(),
        Host::RegName("Example.COM")
    );
    assert_eq!(uri.path(), "/a/../%2F%3f/%E4%B8%AD");
    assert_eq!(uri.query(), Some("q=%26"));
    assert_eq!(uri.fragment(), Some("%23"));
    assert_eq!(uri.to_string(), input);

    let encoded_host = UriRef::parse("http://ex%61mple.com/").expect("valid URI");
    assert_eq!(
        encoded_host.authority().unwrap().host(),
        Host::RegName("ex%61mple.com")
    );
}

/// 测试有效 URI 的 Display 输出与输入逐字节一致。
/// - 手段：对覆盖空引用、各种 authority、percent-encoding、IPv6 等的有效输入做解析再格式化。
/// - 判断：所有输入的格式化结果都等于原始输入。
///
/// Tests that Display reproduces every valid input byte for byte.
/// - Method: parse valid inputs covering empty references, authorities,
///   percent-encoding, IPv6, and more, then format them.
/// - Verdict: every formatted result equals the original input.
#[test]
fn display_round_trips_valid_inputs_() {
    let inputs = [
        "",
        "/",
        "//",
        "///",
        "?q",
        "#f",
        "a",
        "a/b",
        "a:b",
        "a:/b",
        "a://b",
        "a://b/",
        "mailto:user@example.com",
        "urn:isbn:0451450523",
        "//user:pass@example.com:8080/p?q#f",
        "//[::1]:80",
        "//[v1.x]",
        "HTTP://Example.COM/A/../B",
        "http://host/%2F%3f/%E4%B8%AD?q=%26#%23",
        "//host:80@other",
        "//:80",
        "//@host",
        "//user@",
        "//host:",
        "http://",
        "/a?#",
    ];
    for input in inputs {
        let uri = UriRef::parse(input).unwrap_or_else(|error| panic!("{input}: {error}"));
        assert_eq!(uri.to_string(), input);
    }
}

/// 测试 RFC 3986 第 5.4 节与附录 B 中的合法引用示例。
/// - 手段：逐个解析 RFC 列出的相对引用、路径、query、fragment 与 `g:h` / `http:g` 形式的引用。
/// - 判断：每个示例都解析成功，Display 还原原始文本；`g:h` 与 `http:g` 被识别为带 scheme 的路径。
///
/// Tests the valid reference examples from RFC 3986 section 5.4 and appendix B.
/// - Method: parse each listed relative reference, path, query, fragment, and
///   references such as `g:h` and `http:g`.
/// - Verdict: every example parses and Display reproduces it; `g:h` and `http:g`
///   are recognized as having a scheme and a path.
#[test]
fn parses_rfc3986_reference_examples_() {
    let inputs = [
        "g:h",
        "g",
        "./g",
        "g/",
        "/g",
        "//g",
        "?y",
        "g?y",
        "#s",
        "g#s",
        "g?y#s",
        ";x",
        "g;x",
        "g;x?y#s",
        "",
        ".",
        "./",
        "..",
        "../",
        "../g",
        "../..",
        "../../",
        "../../g",
        "../../../g",
        "../../../../g",
        "/./g",
        "/../g",
        "g.",
        ".g",
        "g..",
        "..g",
        "./../g",
        "./g/.",
        "g/./h",
        "g/../h",
        "g;x=1/./y",
        "g;x=1/../y",
        "g?y/./x",
        "g?y/../x",
        "g#s/./x",
        "g#s/../x",
        "http:g",
    ];
    for input in inputs {
        let uri = UriRef::parse(input).unwrap_or_else(|error| panic!("{input}: {error}"));
        assert_eq!(uri.to_string(), input);
    }
    let scheme_path = UriRef::parse("g:h").expect("scheme and path");
    assert_eq!(scheme_path.scheme(), Some("g"));
    assert_eq!(scheme_path.path(), "h");
    let strict_http = UriRef::parse("http:g").expect("scheme and path");
    assert_eq!(strict_http.scheme(), Some("http"));
    assert_eq!(strict_http.path(), "g");
}
