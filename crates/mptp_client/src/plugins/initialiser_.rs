//! 请求初始化器与按目标 host/path 的自动请求头规则。
//!
//! 请求初始化器在进入中间件链与客户端引擎之前同步运行，用于默认头、按 host/path
//! 附加请求头等设置。初始化器只填充调用方未显式设置的键：已有同名头时不覆盖，因此
//! 调用方的显式头仍然优先。
//!
//! # `initialiser_`: request initialisers and host/path header rules
//!
//! Request initialisers run synchronously before the middleware chain and the client
//! engine. They fill only keys the caller did not set explicitly; an existing header with
//! the same key is never overwritten, so explicit caller headers keep priority.

use alloc::{alloc::Global, vec::Vec};
use core::alloc::AllocatorClone;

use abs_str::str_alloc::String;
use mptp_wire::{HeaderKey, HeaderVal};

use abs_mptp::spec::{StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut};

use crate::{
    client_error_::MptpClientError,
    middleware::MptpRequestContext,
    util_::{header_key_ref_, header_value_ref_},
    x_deps::{abs_mptp, abs_str, mptp_wire},
};

/// 标准头名字与数值码的映射表。
const K_STD_HEADERS_: &[(&str, u16)] = &[
    ("Reserved", 0xA0u16),
    ("Body_Size", 0xA1u16),
    ("Body_Type", 0xA2u16),
    ("Data_Type_Id", 0xA3u16),
    ("Created_At", 0xA4u16),
    ("Body_Transfer", 0xA5u16),
    ("User_Agent", 0xB0u16),
    ("Accept", 0xB1u16),
    ("Authorization", 0xB2u16),
    ("Cookie", 0xB3u16),
    ("Forwarded", 0xB4u16),
    ("Server", 0xD0u16),
    ("Location", 0xD1u16),
    ("Last_Modified", 0xD2u16),
    ("Set_Cookie", 0xD3u16),
    ("ETag", 0xD4u16),
    ("Cache_Ctrl", 0xD5u16),
    ("Expires", 0xD6u16),
    ("Auth_Challenge", 0xD7u16),
];

/// 名字字节的规范化：`-` 视作 `_`，其余转小写。
fn normalized_name_byte_(byte: u8) -> u8 {
    match byte {
        b'-' => b'_',
        other => other.to_ascii_lowercase(),
    }
}

/// 两个头名字在规范化后是否相等。
fn header_name_eq_(left: &str, right: &str) -> bool {
    let mut left = left.bytes().map(normalized_name_byte_);
    let mut right = right.bytes().map(normalized_name_byte_);
    loop {
        match (left.next(), right.next()) {
            (Option::Some(a), Option::Some(b)) if a == b => {}
            (Option::None, Option::None) => return true,
            _ => return false,
        }
    }
}

/// 按名字查标准头数值码。
fn standard_header_code_(name: &str) -> Option<u16> {
    K_STD_HEADERS_
        .iter()
        .find_map(|(candidate, code)| header_name_eq_(candidate, name).then_some(*code))
}

/// 请求初始化器契约。
///
/// 初始化器按注册顺序执行，只修改请求上下文；它不能发送请求或读取响应。错误通过
/// [`MptpClientError`] 直接返回，客户端引擎以 `?` 传播。
///
/// The request-initialiser contract. Initialisers run in registration order and only mutate
/// the request context; they never send requests or read responses. Errors are returned
/// directly as [`MptpClientError`] and propagated with `?` by the engine.
///
/// # Examples
///
/// ```
/// #![feature(allocator_ext)]
///
/// use mptp_client::{
///     middleware::MptpRequestContext,
///     plugins::{NoRequestInitialiser, TrMptpRequestInitialiser},
///     MptpClientError,
/// };
///
/// fn use_initialiser<A>(ctx: &mut MptpRequestContext<'_, A>) -> Result<(), MptpClientError<A>>
/// where
///     A: core::alloc::AllocatorClone + 'static,
/// {
///     NoRequestInitialiser.init_request(ctx)
/// }
/// ```
pub trait TrMptpRequestInitialiser {
    /// 在逻辑请求进入中间件链之前初始化请求上下文。
    ///
    /// Initialise the request context before the logical request enters the middleware
    /// chain.
    fn init_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone;
}

impl<Initialiser> TrMptpRequestInitialiser for &Initialiser
where
    Initialiser: TrMptpRequestInitialiser + ?Sized,
{
    fn init_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        (*self).init_request(request)
    }
}

/// 不修改任何内容的默认请求初始化器。
///
/// The default no-op request initialiser.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::NoRequestInitialiser;
///
/// let _ = NoRequestInitialiser;
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoRequestInitialiser;

impl TrMptpRequestInitialiser for NoRequestInitialiser {
    fn init_request<A>(
        &self,
        _request: &mut MptpRequestContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        Result::Ok(())
    }
}

/// 两个请求初始化器/链的组合：按注册顺序先 First 后 Second。
///
/// A composition of two request initialisers/chains, running First then Second.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::{NoRequestInitialiser, RequestInitialiserChain};
///
/// let chain = RequestInitialiserChain::new(NoRequestInitialiser, NoRequestInitialiser);
/// let _ = chain;
/// ```
pub struct RequestInitialiserChain<First, Second> {
    /// 先注册的初始化器/链。
    first_: First,

    /// 后注册的初始化器/链。
    second_: Second,
}

impl<First, Second> RequestInitialiserChain<First, Second> {
    /// 按注册顺序组合两个请求初始化器/链。
    ///
    /// Compose two request initialisers/chains in registration order.
    pub const fn new(first: First, second: Second) -> Self {
        RequestInitialiserChain {
            first_: first,
            second_: second,
        }
    }
}

impl<First, Second> TrMptpRequestInitialiser for RequestInitialiserChain<First, Second>
where
    First: TrMptpRequestInitialiser,
    Second: TrMptpRequestInitialiser,
{
    fn init_request<A>(
        &self,
        request: &mut MptpRequestContext<'_, A>,
    ) -> Result<(), MptpClientError<A>>
    where
        A: AllocatorClone,
    {
        self.first_.init_request(request)?;
        self.second_.init_request(request)
    }
}

/// 按目标主机与请求路径前缀匹配的自动请求头规则。
///
/// `host` 精确匹配（忽略 ASCII 大小写，`None` 表示任意主机）；`path_prefix` 按请求
/// location 前缀匹配（`None` 表示任意路径）。规则命中的头只在请求尚未显式设置同名键时
/// 填入，显式头优先。
///
/// An automatic request-header rule matched by target host and request path prefix. `host`
/// is an exact case-insensitive match (`None` matches any host); `path_prefix` matches the
/// request location prefix (`None` matches any path). Matched headers are added only when
/// the request does not already carry that key; explicit headers win.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::HeaderRule;
///
/// let rule = HeaderRule::host("chat.example.com")
///     .path_prefix("/admin")
///     .header("Authorization", "admin-token");
/// let _ = rule;
/// ```
#[derive(Clone, Debug)]
pub struct HeaderRule<A = Global>
where
    A: AllocatorClone + 'static,
{
    /// 规则配置与头值的 allocator。
    alloc_: A,

    /// 目标主机精确匹配条件。
    host_: Option<String<A>>,

    /// 请求 location 前缀匹配条件。
    path_prefix_: Option<String<A>>,

    /// 规则命中时附加的请求头。
    headers_: Vec<(HeaderKey<A>, HeaderVal<A>), A>,
}

impl HeaderRule<Global> {
    /// 构造没有匹配条件和头的空规则。
    ///
    /// Build an empty rule with no conditions and no headers.
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    /// 构造按目标主机匹配的规则。
    ///
    /// Build a rule matching an exact target host.
    pub fn host(host: &str) -> Self {
        Self::host_in(host, Global)
    }
}

impl Default for HeaderRule<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> HeaderRule<A>
where
    A: AllocatorClone + 'static,
{
    /// 用给定 allocator 构造空规则。
    ///
    /// Build an empty rule with the given allocator.
    pub fn new_in(alloc: A) -> Self {
        let headers_ = Vec::new_in(alloc.clone());
        HeaderRule {
            alloc_: alloc,
            host_: Option::None,
            path_prefix_: Option::None,
            headers_,
        }
    }

    /// 用给定 allocator 构造按目标主机匹配的规则。
    ///
    /// Build a rule matching an exact target host with the given allocator.
    pub fn host_in(host: &str, alloc: A) -> Self {
        let host_ = Option::Some(String::from_str_in(host, alloc.clone()));
        let headers_ = Vec::new_in(alloc.clone());
        HeaderRule {
            alloc_: alloc,
            host_,
            path_prefix_: Option::None,
            headers_,
        }
    }

    /// 追加按请求 location 前缀匹配的条件。
    ///
    /// Add a request-location prefix match condition.
    pub fn path_prefix(mut self, prefix: &str) -> Self {
        self.path_prefix_ = Option::Some(String::from_str_in(prefix, self.alloc_.clone()));
        self
    }

    /// 追加一个已构造的头键/头值。
    ///
    /// Add an already-built header key/value pair.
    pub fn header_entry(mut self, key: HeaderKey<A>, value: HeaderVal<A>) -> Self {
        self.headers_.push((key, value));
        self
    }

    /// 追加一个按名字给出的文本请求头。
    ///
    /// 标准头名字（忽略大小写与 `-`/`_` 差异，例如 `Authorization`、`Body_Size`）会映射
    /// 到协议数值键；其余名字按文本键保存。
    ///
    /// Add a textual request header given by name. Standard header names (case-insensitive
    /// and treating `-`/`_` alike, such as `Authorization` or `Body_Size`) map to protocol
    /// numeric keys; other names stay textual.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        let alloc = self.alloc_.clone();
        let key = match standard_header_code_(name) {
            Option::Some(code) => match StdHeaderKey::try_from(code) {
                Result::Ok(key) => HeaderKey::from(key),
                // 表里的名字若尚未登记进 `abs_mptp` 白名单，保留为文本键而不是静默丢头。
                Result::Err(_) => HeaderKey::from_text(name, alloc.clone()),
            },
            Option::None => HeaderKey::from_text(name, alloc.clone()),
        };
        let value = HeaderVal::from_text(value, alloc);
        self.headers_.push((key, value));
        self
    }

    /// 追加一个数字键/数字值的请求头。
    ///
    /// 数字编码只接受 `abs_mptp` 白名单里登记过的 `StdHeaderKey` / `StdHeaderVal`；
    /// 任一未登记时整条规则被忽略（未登记编码本来也不能合法上线）。
    ///
    /// Add a numeric-key, numeric-value request header. Numeric codes must be registered in
    /// the `abs_mptp` allowlist (`StdHeaderKey` / `StdHeaderVal`); if either is unregistered
    /// the entry is ignored, since unregistered codes cannot legally go on the wire.
    pub fn header_num(mut self, key: u16, value: u16) -> Self {
        let (Result::Ok(key), Result::Ok(value)) =
            (StdHeaderKey::try_from(key), StdHeaderVal::try_from(value))
        else {
            return self;
        };
        self.headers_.push((
            HeaderKey::from(key),
            HeaderVal::from_std_header_val(value),
        ));
        self
    }

    /// 规则配置的目标主机条件；`None` 表示任意主机。
    ///
    /// The configured target host condition, or `None` for any host.
    pub fn host_condition(&self) -> Option<&str> {
        self.host_.as_deref()
    }

    /// 规则配置的请求位置前缀条件；`None` 表示任意路径。
    ///
    /// The configured request-location prefix condition, or `None` for any path.
    pub fn path_prefix_condition(&self) -> Option<&str> {
        self.path_prefix_.as_deref()
    }

    /// 规则携带的请求头条目。
    ///
    /// The request header entries carried by this rule.
    pub fn header_entries(
        &self,
    ) -> impl Iterator<Item = (&HeaderKey<A>, &HeaderVal<A>)> + '_ {
        self.headers_.iter().map(|(key, value)| (key, value))
    }

    /// 本规则是否匹配给定目标主机与请求位置。
    ///
    /// Whether this rule matches the given target host and request location.
    fn matches_(&self, host: Option<&str>, location: &str) -> bool {
        if let Option::Some(wanted) = self.host_.as_deref()
            && !host.is_some_and(|host| host.eq_ignore_ascii_case(wanted))
        {
            return false;
        }
        if let Option::Some(prefix) = self.path_prefix_.as_deref()
            && !location.starts_with(prefix)
        {
            return false;
        }
        true
    }
}

impl<A> TrMptpRequestInitialiser for HeaderRule<A>
where
    A: AllocatorClone + 'static,
{
    fn init_request<B>(
        &self,
        request: &mut MptpRequestContext<'_, B>,
    ) -> Result<(), MptpClientError<B>>
    where
        B: AllocatorClone,
    {
        if !self.matches_(request.host(), request.location()) {
            return Result::Ok(());
        }
        for (key, value) in self.headers_.iter() {
            // 未登记的数字键/值无法表示成语义头视图，跳过（它们本来也不能合法上线）。
            let (Option::Some(key_ref), Option::Some(value_ref)) =
                (header_key_ref_(key), header_value_ref_(value))
            else {
                continue;
            };
            let present = request
                .headers()
                .is_some_and(|headers| headers.try_get_header(key_ref).is_some());
            if present {
                continue;
            }
            request.headers_mut().add_header(key_ref, value_ref);
        }
        Result::Ok(())
    }
}

/// 多条按目标 host/path 匹配规则组成的请求初始化器集合。
///
/// 规则按加入顺序依次应用；每条规则只填充请求尚未显式设置的相同头键。
///
/// A collection of host/path header rules acting as one request initialiser. Rules apply in
/// insertion order and each only fills header keys the request does not already carry.
///
/// # Examples
///
/// ```
/// use mptp_client::plugins::{HeaderRule, HeaderRules};
///
/// let rules = HeaderRules::new()
///     .push(HeaderRule::host("api.example.com").header("x-client", "worker-7"))
///     .push(HeaderRule::new().path_prefix("/admin").header("x-admin", "1"));
/// assert_eq!(rules.len(), 2usize);
/// ```
pub struct HeaderRules<A = Global>
where
    A: AllocatorClone + 'static,
{
    /// 规则列表与其 allocator。
    rules_: Vec<HeaderRule<A>, A>,

    /// 集合自身的 allocator（保留给后续扩展）。
    alloc_: A,
}

impl HeaderRules<Global> {
    /// 构造空规则集合。
    ///
    /// Build an empty rule collection.
    pub fn new() -> Self {
        Self::new_in(Global)
    }
}

impl Default for HeaderRules<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> HeaderRules<A>
where
    A: AllocatorClone + 'static,
{
    /// 用给定 allocator 构造空规则集合。
    ///
    /// Build an empty rule collection with the given allocator.
    pub fn new_in(alloc: A) -> Self {
        let rules_ = Vec::new_in(alloc.clone());
        HeaderRules {
            rules_,
            alloc_: alloc,
        }
    }

    /// 追加一条规则。
    ///
    /// Append one rule.
    pub fn push(mut self, rule: HeaderRule<A>) -> Self {
        self.rules_.push(rule);
        self
    }

    /// 规则数量。
    ///
    /// The number of rules.
    pub fn len(&self) -> usize {
        self.rules_.len()
    }

    /// 是否没有规则。
    ///
    /// Whether there are no rules.
    pub fn is_empty(&self) -> bool {
        self.rules_.is_empty()
    }

    /// 集合的 allocator 句柄副本。
    ///
    /// A copy of the collection's allocator handle.
    pub fn alloc(&self) -> A {
        self.alloc_.clone()
    }
}

impl<A> TrMptpRequestInitialiser for HeaderRules<A>
where
    A: AllocatorClone + 'static,
{
    fn init_request<B>(
        &self,
        request: &mut MptpRequestContext<'_, B>,
    ) -> Result<(), MptpClientError<B>>
    where
        B: AllocatorClone,
    {
        for rule in self.rules_.iter() {
            rule.init_request(request)?;
        }
        Result::Ok(())
    }
}

#[cfg(test)]
mod tests_ {
    use abs_mptp::{
        messaging::RequestReplayability,
        spec::{
            HeaderKeyRef, HeaderValueRef, StdHeaderKey, access_method::AccessMethod,
        },
    };
    use mptp_wire::{HeaderVal as WireHeaderVal, Headers};

    use super::*;
    use crate::{middleware::MptpRequestExtensions, x_deps::{abs_mptp, mptp_wire}};

    /// 测试 HeaderRule 按 host/path 匹配并只填充缺失头。
    /// Test that HeaderRule matches host/path and only fills missing headers.
    ///
    /// - 手段：构造 host + path 规则，分别用匹配与不匹配的 host/path 初始化带显式头的请求。
    /// - 判断：匹配时新增规则头且不覆盖显式头；不匹配时头表不变。
    ///
    /// - Means: build a host + path rule and initialise requests with explicit headers using
    ///   matching and non-matching host/path combinations.
    /// - Verdict: on a match the rule header is added and explicit headers stay; on a
    ///   mismatch the headers are unchanged.
    #[test]
    fn header_rule_matches_host_and_path_() {
        let rule = HeaderRule::host("example.test")
            .path_prefix("/admin")
            .header("Authorization", "admin-token")
            .header("x-rule", "yes");

        let mut extensions = MptpRequestExtensions::new_in(Global);
        let alloc = Global;
        let mut headers = Option::Some(Headers::new_in(alloc));
        {
            let headers_ref = headers.as_mut().expect("应有头表");
            headers_ref.add_header(
                HeaderKeyRef::from(StdHeaderKey::Authorization),
                HeaderValueRef::Text("explicit"),
            );
        }
        let mut entered = 0usize;
        {
            let mut ctx = MptpRequestContext::new_(
                AccessMethod::View,
                "/admin/users",
                Option::Some("example.test"),
                &mut headers,
                RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            rule.init_request(&mut ctx).expect("初始化应成功");
        }
        let headers_ref = headers.as_ref().expect("应保留头表");
        assert_eq!(
            headers_ref
                .try_get_std_header(StdHeaderKey::Authorization)
                .and_then(WireHeaderVal::as_text),
            Option::Some("explicit")
        );
        assert_eq!(
            headers_ref
                .try_get_header(HeaderKeyRef::Text("x-rule"))
                .and_then(WireHeaderVal::as_text),
            Option::Some("yes")
        );

        let mut headers = Option::Some(Headers::new_in(alloc));
        let mut entered = 0usize;
        {
            let mut ctx = MptpRequestContext::new_(
                AccessMethod::View,
                "/public",
                Option::Some("example.test"),
                &mut headers,
                RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            rule.init_request(&mut ctx).expect("初始化应成功");
        }
        assert!(headers.as_ref().expect("应保留头表").is_empty());

        let mut headers = Option::Some(Headers::new_in(alloc));
        let mut entered = 0usize;
        {
            let mut ctx = MptpRequestContext::new_(
                AccessMethod::View,
                "/admin/users",
                Option::Some("other.test"),
                &mut headers,
                RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            rule.init_request(&mut ctx).expect("初始化应成功");
        }
        assert!(headers.as_ref().expect("应保留头表").is_empty());
    }

    /// 测试规则的名字头解析为标准数值键，并可通过 HeaderRules 集合组合应用。
    /// Test that rule header names resolve to standard numeric keys and compose through
    /// HeaderRules.
    ///
    /// - 手段：用 `HeaderRule::header("Authorization", ...)` 与 `HeaderRules` 组合处理无头请求。
    /// - 判断：请求头表中出现标准 `Authorization` 数值头的文本值。
    ///
    /// - Means: apply `HeaderRule::header("Authorization", ...)` and a composed
    ///   `HeaderRules` collection to a header-less request.
    /// - Verdict: the request header map contains the standard numeric `Authorization`
    ///   header with the text value.
    #[test]
    fn header_rule_standard_names_and_collection_() {
        let rules = HeaderRules::new()
            .push(HeaderRule::new().header("Authorization", "admin-token"))
            .push(HeaderRule::new().header("x-custom", "text"));
        let alloc = Global;
        let mut headers = Option::None;
        let mut extensions = MptpRequestExtensions::new_in(alloc);
        let mut entered = 0usize;
        {
            let mut ctx = MptpRequestContext::new_(
                AccessMethod::View,
                "/",
                Option::None,
                &mut headers,
                RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            rules.init_request(&mut ctx).expect("初始化应成功");
        }
        let headers = headers.expect("应创建头表");
        assert_eq!(
            headers
                .try_get_std_header(StdHeaderKey::Authorization)
                .and_then(WireHeaderVal::as_text),
            Option::Some("admin-token")
        );
        assert_eq!(
            headers
                .try_get_header(HeaderKeyRef::Text("x-custom"))
                .and_then(WireHeaderVal::as_text),
            Option::Some("text")
        );
    }

    /// 测试默认初始化器不产生任何修改。
    /// Test that the default initialiser makes no changes.
    ///
    /// - 手段：用 `NoRequestInitialiser` 处理无头请求。
    /// - 判断：调用成功且头表仍为 `None`。
    ///
    /// - Means: run `NoRequestInitialiser` on a header-less request.
    /// - Verdict: the call succeeds and the header map stays `None`.
    #[test]
    fn no_request_initialiser_is_nop_() {
        let alloc = Global;
        let mut headers = Option::None;
        let mut extensions = MptpRequestExtensions::new_in(alloc);
        let mut entered = 0usize;
        {
            let mut ctx = MptpRequestContext::new_(
                AccessMethod::View,
                "/",
                Option::None,
                &mut headers,
                RequestReplayability::NonReplayable,
                &alloc,
                &mut extensions,
                &mut entered,
            );
            NoRequestInitialiser
                .init_request(&mut ctx)
                .expect("默认初始化器应成功");
        }
        assert!(headers.is_none());
    }
}
