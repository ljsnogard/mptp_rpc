//! Cookie 协议层标准。
//!
//! 这里只放两端共同理解的词汇与 trait：结构化 cookie 的键/值约束、Set-Cookie 指令与
//! 已存储 cookie 的视图、请求目标视图、过期策略与 jar 异步契约。具体编解码与内存 jar
//! 在 `mptp_wire`，请求 target 的解析与规范化在 URI / request-target 层。
//!
//! # `cookies`: standard cookie vocabulary
//!
//! Shared vocabulary and traits only: cookie key/value constraints, Set-Cookie directives,
//! stored-cookie views, request target views, expiration policy and the asynchronous jar
//! contract. Codecs and the in-memory jar live in `mptp_wire`.

mod cookie_;
mod cookies_jar_;

pub use cookie_::{
    Expiration, IntoCookie, K_AUTH_TOKEN_COOKIE_KEY, TrCookieRequest, TrCookieView, TrScopeMatch,
    TrSetCookie,
};
pub use cookies_jar_::TrCookiesJar;
