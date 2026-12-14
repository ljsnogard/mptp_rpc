# nouri

一个默认 `#![no_std]`、零依赖、零分配的 RFC 3986 URI-reference 解析库。

`nouri` 把 URI 拆成 `scheme / authority(userinfo, host, port) / path / query / fragment`，
并在扫描时按 RFC 3986 文法完整校验，而不是只按分隔符做宽松切分。默认只处理 `&str`：
解析结果全部借用输入，不分配内存，也不使用任何第三方依赖。

## Parser

### 解析 `&str`

`UriRef` 同时覆盖绝对 URI 与相对引用：

```rust
use nouri::{Host, UriRef};

fn main() -> Result<(), nouri::ParseError> {
    let uri = UriRef::parse("https://user:pass@example.com:8443/a/b?x=1#top")?;

    assert_eq!(uri.scheme(), Some("https"));

    let authority = uri.authority().unwrap();
    assert_eq!(authority.userinfo(), Some("user:pass"));
    assert_eq!(authority.host(), Host::RegName("example.com"));
    assert_eq!(authority.port(), Some("8443"));

    assert_eq!(uri.path(), "/a/b");
    assert_eq!(uri.query(), Some("x=1"));
    assert_eq!(uri.fragment(), Some("top"));
    Ok(())
}
```

解析器会分别处理 RFC 3986 的各个组件语法：

- scheme 必须满足 `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`；
- authority 支持 userinfo、reg-name / IPv4address / IPv6address / IPvFuture 与 port；
- path 按是否存在 authority、是否带 scheme 区分 `path-abempty` / `path-absolute` /
  `path-rootless` / `path-noscheme` / `path-empty`；
- `path-noscheme` 的第一段不含 `:`；冒号出现在第一段时，前缀必须构成合法 scheme；
- query 与 fragment 使用同一字符集（`pchar / "/" / "?"`），但 `#` 会结束 query 并
  开始 fragment，fragment 中的第二个 `#` 会被拒绝；
- 只接受 ASCII 语法文本，非 ASCII 字符必须使用 percent-encoding；
- `%` 必须后接两位十六进制数字；
- 空的 userinfo、port、query、fragment 与空 authority 都会保留，不会被折叠成“缺失”。

authority 中容易误判的 `:` 会推迟到确定是否存在 `@` 后再判定。例如
`//host:80@other` 中的 `host:80` 属于 userinfo，不是 host 加 port；解析器不会因为看到
第一个 `:` 就提前把它当成端口分隔符。

host 会区分 `RegName`、`Ipv4`、`Ipv6`、`IpvFuture`。IPv6 与 IPvFuture 必须写在方括号内；
不符合 IPv4address 的点分数字串仍可以作为 reg-name 接受，这与 RFC 3986 的 host 文法
一致。

### 必须带 scheme 的绝对 URI

`Uri` 是 `UriRef` 中保证带 scheme 的子集：

```rust
use nouri::{ErrorKind, Uri, UriRef};

fn main() -> Result<(), nouri::ParseError> {
    let uri = Uri::try_from(UriRef::parse("https://example.com/")?)?;
    assert_eq!(uri.scheme(), Some("https"));

    let from_str: Uri<'_> = "https://example.com/".try_into()?;
    assert_eq!(from_str.path(), "/");

    let error = Uri::try_from(UriRef::parse("/relative")?).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::MissingScheme);
    Ok(())
}
```

`Uri::parse` 也会在缺少 scheme 时返回 `ErrorKind::MissingScheme`。

### 错误定位

文法错误统一返回 `ParseError`，带有错误类别与从输入起点开始的字节偏移。
`ParseError` 实现了 `core::error::Error` 与 `Display`，可直接用于 `no_std` 错误传播。

### 组件区间

需要不借用输入的组件区间时，可以使用 `UriParser`。它是不做 IO 的增量状态机，
输入按字节分片喂入，结果以 `UriSpans` / `AuthoritySpans` 返回：

```rust
use nouri::UriParser;

fn main() -> Result<(), nouri::ParseError> {
    let mut parser = UriParser::new();
    parser.feed(b"https://exa")?;
    parser.feed(b"mple.com/a?b#c")?;

    let spans = parser.finish()?;
    assert_eq!(spans.scheme(), Some(0..5));

    let authority = spans.authority().unwrap();
    assert_eq!(authority.host(), 8..19);
    assert_eq!(spans.path(), 19..21);
    assert_eq!(spans.query(), Some(22..23));
    assert_eq!(spans.fragment(), Some(24..25));
    Ok(())
}
```

分片边界不会改变解析结果：`//`、`%HH`、IPv6 字面量、`:` / `@` 的歧义都可以跨分片
处理。状态机只保存当前解析状态、组件偏移和有限的校验用缓冲区；IPv6 内容最多 45 字节。
一旦出错，后续 `feed` / `finish` 会继续返回同一个错误。

### 不做什么

`nouri` 只按 RFC 3986 做语法拆分与校验，明确不做：

- percent-decoding；
- 大小写归一化；
- dot-segment 删除；
- WHATWG URL 语义；
- IRI / IDNA；
- RFC 3986 §5 的 base URI 引用解析。

例如 `HTTP://Example.COM/a/../b` 会原样保留 scheme、host 与 path 的文本，不会变成
`http://example.com/b`。`UriRef` / `Uri` 的 `Display` 与 `write_to` 会按原组件重新序列化，
可用于无分配的 `fmt::Write` 目标。

## no_std

- crate 始终声明 `#![no_std]`，默认特性不依赖 `alloc`，也不依赖任何第三方 crate；
- `UriRef` / `Uri` 的组件全部借用输入，parser 与状态机不分配堆内存；
- 错误类型使用 `core::error::Error`，不依赖 `std`；
- crate 禁止 `unsafe`（`#![forbid(unsafe_code)]`）；
- 通过 `Display` 或 `write_to` 可以把已解析的 URI 写到任意 `fmt::Write`。

默认配置与仅启用 `alloc` 的配置都可以在 stable 工具链上构建。

## Features

默认 `default = []`。可选特性如下：

| feature | 额外提供 | 工具链 |
| --- | --- | --- |
| `alloc` | 引入 `alloc` 与 `abs_str`；提供任意 `TrStringView<str>` 的分析入口 `UriSpans::parse_view`、持有完整文本与区间的 `OwnedUri<A>`，以及显式 percent-encoding 的 `percent_encode_in` / `EncodeSet` | stable 可用 |
| `nightly` | 启用需要 nightly 工具链能力的开关；目前仅由 `uri-build` 消费 | 能力标记；单独启用目前没有额外 API 效果 |
| `uri-build` | 隐含 `alloc` 与 `nightly`，提供 `UriBuilder<A>`，把已编码的合法组件组装成 URI | 需要 nightly |

`alloc` 下的 `UriSpans::parse_view` 不要求 `TrStringView` 支持切片，所以返回的
还是逻辑文本上的组件区间；需要连续文本时可用 `OwnedUri`，其 `write_to` 可以写入
`alloc::string::String`。`UriBuilder` 只做“严格拼装 + 回读校验”，不会自动编码输入；
需要从普通文本生成组件时先调用 `percent_encode_in`。

### nightly 工具链

`alloc` 本身不需要 nightly：`abs_str` 使用的 `core::alloc::Allocator` API 在 stable 上可用。
只有 `UriBuilder` 需要 nightly 的 `core::alloc::AllocatorClone`（`allocator_ext`）：
builder 会为多个 `String<A>` 分别持有 allocator 的克隆，并在丢弃原 builder 后继续保留
结果串，因此这些克隆必须是等价的，且销毁其中一个不能使其他克隆分配的内存失效。

因此 `uri-build` 定义为 `["alloc", "nightly"]`，启用它时必须使用 nightly 工具链；
单独启用 `nightly` 目前不会额外暴露 API。默认配置与 `alloc` 配置仍可保持在 stable 上。
