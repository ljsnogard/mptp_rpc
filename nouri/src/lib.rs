//! `nouri` 是一个默认 `no_std`、零依赖、零分配的 RFC 3986 URI-reference 解析库。
//!
//! 默认能力只处理 `&str`：
//!
//! - [`UriRef`] 把绝对 URI 或相对引用拆成 `scheme / authority / path / query /
//!   fragment`，并做完整文法校验；
//! - [`Uri`] 是保证带 scheme 的绝对 URI 子集；
//! - [`UriParser`] 是不做 IO 的增量状态机，可分段喂入输入并返回组件区间。
//!
//! 打开 `alloc` 特性后会引入 `alloc` 与 `abs_str`，额外提供：
//!
//! - 对任意 `TrStringView<str>` 的分析入口 `UriSpans::parse_view`；
//! - 持有文本与区间的 `OwnedUri`；
//! - 显式 percent-encoding 辅助 `percent_encode_in`。
//!
//! 打开 `uri-build` 特性后额外提供把组件组装成 URI 的 `UriBuilder`。该特性隐含
//! `alloc` 与 `nightly`，因为 `UriBuilder` 的 allocator 参数要求
//! `core::alloc::AllocatorClone`（nightly 的 `allocator_ext`）。只启用 `alloc`
//! 或默认构建不需要 nightly。
//!
//! 本库按 RFC 3986 做语法拆分与校验，不做 percent-decoding、大小写归一化、
//! dot-segment 删除或 IDNA；WHATWG URL 语义不在本库范围内。
//!
//! # Examples
//!
//! ```
//! # fn main() -> Result<(), nouri::ParseError> {
//! use nouri::{Host, UriRef};
//!
//! // 测试：解析绝对 URI 并取得各组件的借用文本。
//! // Test: parse an absolute URI and obtain borrowed components.
//! let uri = UriRef::parse("https://example.com:443/a?b#c")?;
//! assert_eq!(uri.scheme(), Some("https"));
//! assert_eq!(uri.authority().unwrap().host(), Host::RegName("example.com"));
//! assert_eq!(uri.authority().unwrap().port(), Some("443"));
//! assert_eq!(uri.path(), "/a");
//! assert_eq!(uri.query(), Some("b"));
//! assert_eq!(uri.fragment(), Some("c"));
//! # Ok(())
//! # }
//! ```

#![no_std]
// 当前只有 uri-build 需要 nightly 能力；单独启用 nightly 时不要打开未使用的不稳定 feature。
#![cfg_attr(
    all(feature = "nightly", feature = "uri-build"),
    feature(allocator_ext)
)]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "uri-build")]
mod build;
mod error;
mod grammar;
#[cfg(feature = "alloc")]
mod owned;
mod parser;
#[cfg(feature = "alloc")]
mod pct;
mod spans;
mod uri;
#[cfg(feature = "alloc")]
mod view;

#[cfg(feature = "uri-build")]
pub use build::UriBuilder;
pub use error::{ErrorKind, ParseError};
#[cfg(feature = "alloc")]
pub use owned::OwnedUri;
pub use parser::UriParser;
#[cfg(feature = "alloc")]
pub use pct::{EncodeSet, percent_encode_in};
pub use spans::{AuthoritySpans, HostForm, UriSpans};
pub use uri::{Authority, Host, Uri, UriRef};
