//! Cookie 的具体数据形状与错误类型。
//!
//! 这里定义与 header 键值同构、但命名空间独立的 `CookieKey` / `CookieValue`，
//! 以及请求 `Cookie` 头、响应 `Set-Cookie` 指令、AuthToken 载荷与 jar 快照视图。
//! 编解码在 `wire_`，内存实现在 `jar_`，作用域匹配在 `request_target_`。
//!
//! # `shape_`: concrete cookie shapes
//!
//! Cookie keys and values are header-shaped but live in their own type namespace. This
//! module defines the request/response payloads, the AuthToken payload and the snapshot
//! view returned by the jar.

use alloc::vec::Vec;
use core::{
    alloc::Allocator,
    cmp::Ordering,
    fmt,
    time::Duration,
};

use abs_mptp::{
    auth::TrAuthToken,
    cookies::{Expiration, TrCookieView, TrScopeMatch, TrSetCookie},
    spec::{TrNumOrObj, TrNumOrStr},
};
use abs_str::str_alloc::String;
use denco_derive::{Decode, Encode, TrHasTypeId};

use super::request_target_::{domain_matches, path_matches};
use crate::ObjEnvelope;

/// Cookie 键：数字 `u16` 或字符串。
///
/// 它与 [`HeaderKey`](crate::HeaderKey) 形状相同，但类型独立：数字 `0xB3` 作为 cookie
/// key 表示「名为 179 的 cookie」，不是 `Cookie` 头。字符串由 `A` 分配。
#[derive(Encode, Decode, TrHasTypeId)]
pub enum CookieKey<A: Allocator> {
    /// 数字形态。
    Num(u16),

    /// 字符串形态，由 `A` 分配。
    Text(String<A>),
}

impl<A: Allocator> CookieKey<A> {
    /// 由裸 `u16` 构造数字形态。
    pub const fn from_num(num: u16) -> Self {
        CookieKey::Num(num)
    }

    /// 由文本与 allocator 构造字符串形态。
    pub fn from_text(text: &str, alloc: A) -> Self {
        CookieKey::Text(String::from_str_in(text, alloc))
    }

    /// 数字形态的取值；字符串形态返回 `None`。
    pub const fn as_num(&self) -> Option<u16> {
        match self {
            CookieKey::Num(num) => Some(*num),
            CookieKey::Text(_) => None,
        }
    }

    /// 字符串形态的取值；数字形态返回 `None`。
    pub fn as_text(&self) -> Option<&str> {
        match self {
            CookieKey::Num(_) => None,
            CookieKey::Text(text) => Some(text.as_str()),
        }
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> CookieKey<B> {
        match self {
            CookieKey::Num(num) => CookieKey::Num(*num),
            CookieKey::Text(text) => CookieKey::from_text(text.as_str(), alloc),
        }
    }
}

impl<A: Allocator + Clone> Clone for CookieKey<A> {
    fn clone(&self) -> Self {
        match self {
            CookieKey::Num(num) => CookieKey::Num(*num),
            CookieKey::Text(text) => CookieKey::Text(text.clone()),
        }
    }
}

impl<A: Allocator> PartialEq for CookieKey<A> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (CookieKey::Num(left), CookieKey::Num(right)) => left == right,
            (CookieKey::Text(left), CookieKey::Text(right)) => left == right,
            _ => false,
        }
    }
}

impl<A: Allocator> Eq for CookieKey<A> {}

impl<A: Allocator> PartialOrd for CookieKey<A> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<A: Allocator> Ord for CookieKey<A> {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (CookieKey::Num(left), CookieKey::Num(right)) => left.cmp(right),
            (CookieKey::Text(left), CookieKey::Text(right)) => left.cmp(right),
            (CookieKey::Num(_), CookieKey::Text(_)) => Ordering::Less,
            (CookieKey::Text(_), CookieKey::Num(_)) => Ordering::Greater,
        }
    }
}

impl<A: Allocator> fmt::Debug for CookieKey<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CookieKey::Num(num) => f.debug_tuple("Num").field(num).finish(),
            CookieKey::Text(text) => f.debug_tuple("Text").field(&text.as_str()).finish(),
        }
    }
}

impl<A: Allocator> TrNumOrStr for CookieKey<A> {
    type NumType = u16;
    type StrType = String<A>;

    fn try_as_num(&self) -> Result<&Self::NumType, &str> {
        match self {
            CookieKey::Num(num) => Ok(num),
            CookieKey::Text(text) => Err(text.as_str()),
        }
    }

    fn try_as_str(&self) -> Result<&str, &Self::NumType> {
        match self {
            CookieKey::Num(num) => Err(num),
            CookieKey::Text(text) => Ok(text.as_str()),
        }
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::StrType> {
        match self {
            CookieKey::Num(num) => Ok(num),
            CookieKey::Text(text) => Err(text),
        }
    }

    fn try_match_str(self) -> Result<Self::StrType, Self::NumType> {
        match self {
            CookieKey::Num(num) => Err(num),
            CookieKey::Text(text) => Ok(text),
        }
    }
}

/// Cookie 值：数字 `u16` 或带 `type_id` 的 MessagePack 对象。
///
/// 与 [`HeaderVal`](crate::HeaderVal) 形状相同但类型独立。`Debug` 刻意不输出载荷，
/// 避免凭据 cookie 在日志中泄露。
#[derive(TrHasTypeId)]
pub enum CookieValue<A: Allocator> {
    /// 数字形态。
    Num(u16),

    /// 对象形态：逻辑类型 + MessagePack 字节流。
    Obj(ObjEnvelope<A>),
}

impl<A: Allocator> CookieValue<A> {
    /// 由裸 `u16` 构造数字形态。
    pub const fn from_num(num: u16) -> Self {
        CookieValue::Num(num)
    }

    /// 由 `type_id` 与已分配的载荷构造对象形态。
    pub const fn from_obj(type_id: u32, data: Vec<u8, A>) -> Self {
        CookieValue::Obj(ObjEnvelope::new(type_id, data))
    }

    /// 数字形态的取值。
    pub const fn as_num(&self) -> Option<u16> {
        match self {
            CookieValue::Num(num) => Some(*num),
            CookieValue::Obj(_) => None,
        }
    }

    /// 对象形态的借用。
    pub fn as_obj(&self) -> Option<&ObjEnvelope<A>> {
        match self {
            CookieValue::Num(_) => None,
            CookieValue::Obj(obj) => Some(obj),
        }
    }

    /// 对象形态的 `type_id`；数字形态返回 `None`。
    pub fn type_id(&self) -> Option<u32> {
        self.as_obj().map(ObjEnvelope::type_id)
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> CookieValue<B> {
        match self {
            CookieValue::Num(num) => CookieValue::Num(*num),
            CookieValue::Obj(obj) => {
                let mut data = Vec::with_capacity_in(obj.data().len(), alloc);
                data.extend_from_slice(obj.data());
                CookieValue::Obj(ObjEnvelope::new(obj.type_id(), data))
            }
        }
    }
}

impl<A: Allocator + Clone> Clone for CookieValue<A> {
    fn clone(&self) -> Self {
        match self {
            CookieValue::Num(num) => CookieValue::Num(*num),
            CookieValue::Obj(obj) => CookieValue::Obj(obj.clone()),
        }
    }
}

impl<A: Allocator> PartialEq for CookieValue<A> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (CookieValue::Num(left), CookieValue::Num(right)) => left == right,
            (CookieValue::Obj(left), CookieValue::Obj(right)) => {
                left.type_id() == right.type_id() && left.data() == right.data()
            }
            _ => false,
        }
    }
}

impl<A: Allocator> Eq for CookieValue<A> {}

impl<A: Allocator> fmt::Debug for CookieValue<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CookieValue::Num(_) => f.write_str("Num(<redacted>)"),
            CookieValue::Obj(obj) => f
                .debug_struct("Obj")
                .field("type_id", &obj.type_id())
                .field("len", &obj.data().len())
                .finish(),
        }
    }
}

impl<A: Allocator> TrNumOrObj for CookieValue<A> {
    type NumType = u16;
    type ObjType = ObjEnvelope<A>;

    fn try_as_num(&self) -> Result<&Self::NumType, &Self::ObjType> {
        match self {
            CookieValue::Num(num) => Ok(num),
            CookieValue::Obj(obj) => Err(obj),
        }
    }

    fn try_as_obj(&self) -> Result<&Self::ObjType, &Self::NumType> {
        match self {
            CookieValue::Num(num) => Err(num),
            CookieValue::Obj(obj) => Ok(obj),
        }
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::ObjType> {
        match self {
            CookieValue::Num(num) => Ok(num),
            CookieValue::Obj(obj) => Err(obj),
        }
    }

    fn try_match_obj(self) -> Result<Self::ObjType, Self::NumType> {
        match self {
            CookieValue::Num(num) => Err(num),
            CookieValue::Obj(obj) => Ok(obj),
        }
    }
}

/// 请求 `Cookie` 头中的一个键值对。
#[derive(TrHasTypeId)]
pub struct CookiePair<A: Allocator> {
    /// cookie 键。
    pub(crate) key_: CookieKey<A>,

    /// cookie 值。
    pub(crate) value_: CookieValue<A>,
}

impl<A: Allocator> CookiePair<A> {
    /// 由键与值构造。
    pub const fn new(key: CookieKey<A>, value: CookieValue<A>) -> Self {
        CookiePair {
            key_: key,
            value_: value,
        }
    }

    /// cookie 键。
    pub const fn key(&self) -> &CookieKey<A> {
        &self.key_
    }

    /// cookie 值。
    pub const fn value(&self) -> &CookieValue<A> {
        &self.value_
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> CookiePair<B> {
        CookiePair {
            key_: self.key_.realloc_in(alloc.clone()),
            value_: self.value_.realloc_in(alloc),
        }
    }
}

impl<A: Allocator + Clone> Clone for CookiePair<A> {
    fn clone(&self) -> Self {
        CookiePair {
            key_: self.key_.clone(),
            value_: self.value_.clone(),
        }
    }
}

impl<A: Allocator> PartialEq for CookiePair<A> {
    fn eq(&self, other: &Self) -> bool {
        self.key_ == other.key_ && self.value_ == other.value_
    }
}

impl<A: Allocator> Eq for CookiePair<A> {}

impl<A: Allocator> fmt::Debug for CookiePair<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CookiePair")
            .field("key", &self.key_)
            .field("value", &self.value_)
            .finish()
    }
}

/// 请求 `Cookie` 头的载荷：一个有序的键值对数组。
///
/// 保留顺序与同名不同 scope 的共存；不要在内部再次套变体标签。
#[derive(TrHasTypeId)]
pub struct CookieHeader<A: Allocator> {
    /// 有序键值对。
    pub(crate) pairs_: Vec<CookiePair<A>, A>,
}

impl<A: Allocator> CookieHeader<A> {
    /// 用指定 allocator 构造空列表。
    pub fn new_in(alloc: A) -> Self {
        CookieHeader {
            pairs_: Vec::new_in(alloc),
        }
    }

    /// 键值对数量。
    pub fn len(&self) -> usize {
        self.pairs_.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.pairs_.is_empty()
    }

    /// 追加一个键值对。
    pub fn push(&mut self, pair: CookiePair<A>) {
        self.pairs_.push(pair);
    }

    /// 按键值对顺序遍历。
    pub fn iter(&self) -> impl Iterator<Item = &CookiePair<A>> {
        self.pairs_.iter()
    }

    /// 拆出底层键值对列表。
    pub fn into_pairs(self) -> Vec<CookiePair<A>, A> {
        self.pairs_
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> CookieHeader<B> {
        let mut pairs = Vec::with_capacity_in(self.pairs_.len(), alloc.clone());
        for pair in self.pairs_.iter() {
            pairs.push(pair.realloc_in(alloc.clone()));
        }
        CookieHeader { pairs_: pairs }
    }
}

impl<A: Allocator + Clone> Clone for CookieHeader<A> {
    fn clone(&self) -> Self {
        CookieHeader {
            pairs_: self.pairs_.clone(),
        }
    }
}

impl<A: Allocator> PartialEq for CookieHeader<A> {
    fn eq(&self, other: &Self) -> bool {
        self.pairs_ == other.pairs_
    }
}

impl<A: Allocator> Eq for CookieHeader<A> {}

impl<A: Allocator> fmt::Debug for CookieHeader<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.pairs_.iter()).finish()
    }
}

/// `SetCookieDirective` 拆出后的内部部件。
pub(crate) type SetCookieParts<A> = (
    CookieKey<A>,
    CookieValue<A>,
    Option<String<A>>,
    Option<String<A>>,
    Option<u64>,
    bool,
);

/// 响应中的一条 Set-Cookie 指令。
///
/// 属性尚未与请求 host 结合。`Debug` 不输出 value 载荷。
#[derive(TrHasTypeId)]
pub struct SetCookieDirective<A: Allocator> {
    /// cookie 键。
    pub(crate) key_: CookieKey<A>,

    /// cookie 值。
    pub(crate) value_: CookieValue<A>,

    /// 可选 Domain；`None` 为 host-only。
    pub(crate) domain_: Option<String<A>>,

    /// 可选 Path；`None` 使用请求 path 的默认路径。
    pub(crate) path_: Option<String<A>>,

    /// 相对寿命（毫秒）；`None` 为会话 cookie。
    pub(crate) max_age_ms_: Option<u64>,

    /// Secure 属性。
    pub(crate) secure_: bool,
}

impl<A: Allocator> SetCookieDirective<A> {
    /// 由键、值、过期策略与 Secure 属性构造。
    pub fn new(key: CookieKey<A>, value: CookieValue<A>, expiration: Expiration, secure: bool) -> Self {
        let max_age_ms = expiration
            .max_age()
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
        SetCookieDirective {
            key_: key,
            value_: value,
            domain_: None,
            path_: None,
            max_age_ms_: max_age_ms,
            secure_: secure,
        }
    }

    /// 设置 Domain 属性；文本由 `alloc` 分配。
    pub fn with_domain(mut self, domain: &str, alloc: A) -> Self {
        self.domain_ = Some(String::from_str_in(domain, alloc));
        self
    }

    /// 设置 Path 属性；文本由 `alloc` 分配。
    pub fn with_path(mut self, path: &str, alloc: A) -> Self {
        self.path_ = Some(String::from_str_in(path, alloc));
        self
    }

    /// cookie 键。
    pub const fn key(&self) -> &CookieKey<A> {
        &self.key_
    }

    /// cookie 值。
    pub const fn value(&self) -> &CookieValue<A> {
        &self.value_
    }

    /// 可选的 Domain 属性。
    pub fn domain(&self) -> Option<&str> {
        self.domain_.as_ref().map(String::as_str)
    }

    /// 可选的 Path 属性。
    pub fn path(&self) -> Option<&str> {
        self.path_.as_ref().map(String::as_str)
    }

    /// 相对寿命（毫秒）；会话 cookie 返回 `None`。
    pub const fn max_age_ms(&self) -> Option<u64> {
        self.max_age_ms_
    }

    /// Secure 属性。
    pub const fn is_secure(&self) -> bool {
        self.secure_
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> SetCookieDirective<B> {
        SetCookieDirective {
            key_: self.key_.realloc_in(alloc.clone()),
            value_: self.value_.realloc_in(alloc.clone()),
            domain_: self
                .domain_
                .as_ref()
                .map(|domain| String::from_str_in(domain.as_str(), alloc.clone())),
            path_: self
                .path_
                .as_ref()
                .map(|path| String::from_str_in(path.as_str(), alloc.clone())),
            max_age_ms_: self.max_age_ms_,
            secure_: self.secure_,
        }
    }

    /// 拆出内部部件；供 jar 在不复制值的情况下接管指令。
    pub(crate) fn into_parts(self) -> SetCookieParts<A> {
        (
            self.key_,
            self.value_,
            self.domain_,
            self.path_,
            self.max_age_ms_,
            self.secure_,
        )
    }
}

impl<A: Allocator + Clone> Clone for SetCookieDirective<A> {
    fn clone(&self) -> Self {
        SetCookieDirective {
            key_: self.key_.clone(),
            value_: self.value_.clone(),
            domain_: self.domain_.clone(),
            path_: self.path_.clone(),
            max_age_ms_: self.max_age_ms_,
            secure_: self.secure_,
        }
    }
}

impl<A: Allocator> PartialEq for SetCookieDirective<A> {
    fn eq(&self, other: &Self) -> bool {
        self.key_ == other.key_
            && self.value_ == other.value_
            && self.domain_ == other.domain_
            && self.path_ == other.path_
            && self.max_age_ms_ == other.max_age_ms_
            && self.secure_ == other.secure_
    }
}

impl<A: Allocator> Eq for SetCookieDirective<A> {}

impl<A: Allocator> fmt::Debug for SetCookieDirective<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetCookieDirective")
            .field("key", &self.key_)
            .field("value", &self.value_)
            .field("domain", &self.domain_.as_ref().map(String::as_str))
            .field("path", &self.path_.as_ref().map(String::as_str))
            .field("max_age_ms", &self.max_age_ms_)
            .field("secure", &self.secure_)
            .finish()
    }
}

impl<A: Allocator> TrSetCookie for SetCookieDirective<A> {
    type Key = CookieKey<A>;
    type Val = CookieValue<A>;

    fn key(&self) -> &Self::Key {
        &self.key_
    }

    fn value(&self) -> &Self::Val {
        &self.value_
    }

    fn domain(&self) -> Option<&str> {
        self.domain_.as_ref().map(String::as_str)
    }

    fn path(&self) -> Option<&str> {
        self.path_.as_ref().map(String::as_str)
    }

    fn expiration(&self) -> Expiration {
        match self.max_age_ms_ {
            Some(ms) => Expiration::MaxAge(Duration::from_millis(ms)),
            None => Expiration::Session,
        }
    }

    fn secure(&self) -> bool {
        self.secure_
    }
}

/// jar 返回给调用方的拥有所有权的 cookie 快照视图。
///
/// 字段来自写入时解析并规范化后的生效作用域。
#[derive(Clone)]
pub struct StoredCookie<A: Allocator> {
    /// cookie 键。
    pub(crate) key_: CookieKey<A>,

    /// cookie 值。
    pub(crate) value_: CookieValue<A>,

    /// 生效 host。
    pub(crate) host_: String<A>,

    /// 是否 host-only。
    pub(crate) host_only_: bool,

    /// 生效 path。
    pub(crate) path_: String<A>,

    /// Secure 属性。
    pub(crate) secure_: bool,

    /// 创建序号；只用于 jar 内部的发送顺序，不对外暴露语义。
    pub(crate) creation_: u64,
}

impl<A: Allocator> StoredCookie<A> {
    /// cookie 键。
    pub const fn key(&self) -> &CookieKey<A> {
        &self.key_
    }

    /// cookie 值。
    pub const fn value(&self) -> &CookieValue<A> {
        &self.value_
    }

    /// 生效 host。
    pub fn host(&self) -> &str {
        self.host_.as_str()
    }

    /// 是否 host-only。
    pub const fn host_only(&self) -> bool {
        self.host_only_
    }

    /// 生效 path。
    pub fn path(&self) -> &str {
        self.path_.as_str()
    }

    /// Secure 属性。
    pub const fn is_secure(&self) -> bool {
        self.secure_
    }
}

impl<A: Allocator> TrCookieView for StoredCookie<A> {
    type Key = CookieKey<A>;
    type Val = CookieValue<A>;

    fn key(&self) -> &Self::Key {
        &self.key_
    }

    fn value(&self) -> &Self::Val {
        &self.value_
    }

    fn host(&self) -> &str {
        self.host_.as_str()
    }

    fn host_only(&self) -> bool {
        self.host_only_
    }

    fn path(&self) -> &str {
        self.path_.as_str()
    }

    fn secure(&self) -> bool {
        self.secure_
    }
}

impl<A: Allocator> TrScopeMatch for StoredCookie<A> {
    fn domain_matches(&self, request_host: &str) -> bool {
        if self.host_only_ {
            request_host == self.host_.as_str()
        } else {
            domain_matches(request_host, self.host_.as_str())
        }
    }

    fn path_matches(&self, request_path: &str) -> bool {
        path_matches(self.path_.as_str(), request_path)
    }
}

impl<A: Allocator> fmt::Debug for StoredCookie<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCookie")
            .field("key", &self.key_)
            .field("value", &self.value_)
            .field("host", &self.host_.as_str())
            .field("host_only", &self.host_only_)
            .field("path", &self.path_.as_str())
            .field("secure", &self.secure_)
            .field("creation", &self.creation_)
            .finish()
    }
}

/// AuthToken cookie 的结构化值：不透明 token 字节。
///
/// 标准要求 token 非空、只作为 `Obj` 值使用；`Debug` 不输出 token 内容。
#[derive(Encode, Decode, TrHasTypeId)]
pub struct AuthToken<A: Allocator> {
    /// 不透明 token 字节。
    pub(crate) token_: Vec<u8, A>,
}

impl<A: Allocator> AuthToken<A> {
    /// 由非空 token 字节构造；空 token 返回错误。
    pub fn new(token: Vec<u8, A>) -> Result<Self, CookieError> {
        if token.is_empty() {
            return Err(CookieError::InvalidToken);
        }
        Ok(AuthToken { token_: token })
    }

    /// 由字节切片与 allocator 构造；空 token 返回错误。
    pub fn from_bytes(token: &[u8], alloc: A) -> Result<Self, CookieError> {
        if token.is_empty() {
            return Err(CookieError::InvalidToken);
        }
        let mut data = Vec::with_capacity_in(token.len(), alloc);
        data.extend_from_slice(token);
        Ok(AuthToken { token_: data })
    }

    /// 不透明 token 字节。
    pub fn token(&self) -> &[u8] {
        self.token_.as_slice()
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> AuthToken<B> {
        let mut data = Vec::with_capacity_in(self.token_.len(), alloc);
        data.extend_from_slice(self.token_.as_slice());
        AuthToken { token_: data }
    }
}

impl<A: Allocator + Clone> Clone for AuthToken<A> {
    fn clone(&self) -> Self {
        AuthToken {
            token_: self.token_.clone(),
        }
    }
}

impl<A: Allocator> PartialEq for AuthToken<A> {
    fn eq(&self, other: &Self) -> bool {
        self.token_ == other.token_
    }
}

impl<A: Allocator> Eq for AuthToken<A> {}

impl<A: Allocator> fmt::Debug for AuthToken<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthToken")
            .field("len", &self.token_.len())
            .finish()
    }
}

impl<A: Allocator> TrAuthToken for AuthToken<A> {
    fn token(&self) -> &[u8] {
        self.token_.as_slice()
    }
}

/// Cookie 编解码 / jar 操作错误。
///
/// 错误文案不回显 cookie 值或 token 字节。
#[derive(Debug)]
pub enum CookieError {
    /// 编码为 MessagePack 失败。
    Encode(crate::MessagingError),

    /// 从 MessagePack 解码失败。
    Decode(crate::MessagingError),

    /// 需要写入作用域时请求没有 host（无 authority）。
    MissingHost,

    /// host 不是合法的、本端可规范化的形式。
    InvalidHost,

    /// request target 不是合法的 URI-reference。
    InvalidTarget,

    /// Domain 与请求 host 不匹配，拒绝扩大作用域。
    DomainMismatch,

    /// 在不安全连接上拒绝存储 Secure 指令。
    SecureOnInsecure,

    /// token 为空或类型/载荷不符合 AuthToken 标准。
    InvalidToken,

    /// 期望对象值但实际是数字。
    NotObject {
        /// 预期类型。
        expected: u32,
    },

    /// 对象头的 `type_id` 与预期不一致。
    UnexpectedTypeId {
        /// 预期类型。
        expected: u32,
        /// 实际类型。
        actual: u32,
    },

    /// 单条 cookie 超过大小限制。
    ValueTooLarge {
        /// 实际字节数。
        actual: usize,
        /// 上限。
        limit: usize,
    },

    /// cookie 数量超过上限。
    TooMany {
        /// 上限。
        limit: usize,
    },

    /// jar 总字节数超过上限。
    TotalTooLarge {
        /// 实际字节数。
        actual: usize,
        /// 上限。
        limit: usize,
    },

    /// 等待协作锁时失败或被取消。
    Lock(atomic_sync::rwlock::cooperative::CoopRwLockError),
}

impl fmt::Display for CookieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CookieError::Encode(err) => write!(f, "Cookie 编码失败：{err}"),
            CookieError::Decode(err) => write!(f, "Cookie 解码失败：{err}"),
            CookieError::MissingHost => f.write_str("请求没有 host，无法确定 cookie 作用域"),
            CookieError::InvalidHost => f.write_str("host 不是合法形式"),
            CookieError::InvalidTarget => f.write_str("request target 不是合法 URI-reference"),
            CookieError::DomainMismatch => f.write_str("Domain 属性与请求 host 不匹配"),
            CookieError::SecureOnInsecure => f.write_str("不安全连接上拒绝 Secure cookie"),
            CookieError::InvalidToken => f.write_str("AuthToken 为空或形状非法"),
            CookieError::NotObject { expected } => {
                write!(f, "期望对象形态，期望 type_id {expected:#x}")
            }
            CookieError::UnexpectedTypeId { expected, actual } => {
                write!(f, "对象 type_id 不匹配：期望 {expected:#x}，实际 {actual:#x}")
            }
            CookieError::ValueTooLarge { actual, limit } => {
                write!(f, "cookie 值过大：{actual} > {limit}")
            }
            CookieError::TooMany { limit } => write!(f, "cookie 数量超过上限 {limit}"),
            CookieError::TotalTooLarge { actual, limit } => {
                write!(f, "cookie 总量过大：{actual} > {limit}")
            }
            CookieError::Lock(err) => write!(f, "cookie jar 锁获取失败：{err}"),
        }
    }
}

impl core::error::Error for CookieError {}

/// InMemCookiesJar 的容量与载荷上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CookieLimits {
    /// 最多保存的 cookie 条数。
    pub max_entries: usize,

    /// jar 中全部 cookie 的总字节上限。
    pub max_total_bytes: usize,

    /// 单条 cookie 值的字节上限。
    pub max_value_bytes: usize,
}

impl Default for CookieLimits {
    fn default() -> Self {
        CookieLimits {
            max_entries: 512usize,
            max_total_bytes: 64 * 1024usize,
            max_value_bytes: 4096usize,
        }
    }
}

/// 估算一条已存储 cookie 的字节占用（不含域名字符串之外的属性）。
pub(crate) fn value_size_<A: Allocator>(value: &CookieValue<A>) -> usize {
    match value {
        CookieValue::Num(_) => 2usize,
        CookieValue::Obj(obj) => 4usize + obj.data().len(),
    }
}
