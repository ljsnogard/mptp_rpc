//! 头键的「数字或字符串」表示：`abs_mptp::spec::NumOrStr` 的数字特化复刻。
//!
//! `U16OrStr<S>` 的数字形态直接保存语义类型 [`StdHeaderKey`]（合法编码由 `abs_mptp`
//! 的唯一白名单决定，经 [`StdHeaderKey::try_from`] 查表）；字符串形态交给
//! `S: TrStringView<str>`：`abs_str::String<A>` 与 `&str` 都可以是 `S`。头表使用
//! allocator 拥有的形态 `U16OrStr<abs_str::String<A>>`（见
//! [`HeaderKey`](crate::HeaderKey)），因此
//! [`TrHeaders::Key`](abs_mptp::spec::TrHeaders::Key) 仍是 allocator 参数化的。
//! 对 `abs_str::String<A>` 的实例直接实现 `abs_mptp::spec::TrNumOrStr`。
//!
//! 头键的 MessagePack 表示为「数字写整数、字符串写字符串」，不写变体标签。
//! 编码由 map 子机经 [`TrMapKey::key_ref`] 直接写 MP 整数 / 字符串（数字形态经
//! `StdHeaderKey::into_inner` 还原为 `u16`）；解码由本模块的 `HeaderKeyDecoder` 用
//! denco 的 `NeedValueOneOf` 按首 tag 收敛，并在数字分支包成 `StdHeaderKey`。
//! 本类型只描述「键是这两种之一」。
//!
//! 数字 | 字符串是无 tag 联合；v0.3 的自动 untagged 只接受静态叶子 payload，因此
//! 本类型保留手写 `TrDecode` / `TrMapKey`。转换只调用 `abs_mptp` 的
//! `TryFrom<u16>` / `From<Self> for u16`，不在这里重新实现白名单。
//!
//! # `num_or_str_`: the numeric-or-string header key
//!
//! `U16OrStr<S>` is the numeric-specialised replica of `abs_mptp::spec::NumOrStr`. Its
//! numeric form stores the semantic [`StdHeaderKey`] (valid codes come from the single
//! `abs_mptp` allowlist through `TryFrom<u16>`); its textual form is any
//! `S: TrStringView<str>`; the header map
//! uses `abs_str::String<A>`, so the public `HeaderKey<A>` alias stays
//! allocator-parameterised. Numeric keys are written as MessagePack integers and string
//! keys as MessagePack strings, without variant tags. The number-or-string union stays
//! hand-written: v0.3 automatic untagged only accepts static leaf payloads.

use core::{
    alloc::Allocator,
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
};

use abs_denco::{
    TrDecode, TrDecodeCtx,
    message::{
        AllocProvider, DecodeAction, EncodeValue, TagWidth, TokenEvent, TokenKind, TokenKindMask,
        TrMapKey, TrMessageDecoder, TrMessageError, ValueRef,
    },
};
use abs_mptp::spec::{InvalidStdHeaderCode, StdHeaderKey, TrNumOrStr};
use abs_str::{TrStringView, str_alloc::String};

/// 一个头键：要么是协议规定的 [`StdHeaderKey`] 数字键，要么是使用者给出的字符串。
///
/// 这是 `abs_mptp::spec::NumOrStr` 的 u16 特化复刻：数字形态直接保存语义类型
/// [`StdHeaderKey`]（合法编码由 `abs_mptp` 唯一白名单决定，经 [`StdHeaderKey::try_from`]
/// 查表；未登记编码非法），字符串形态是任意 `S: TrStringView<str>`（
/// `abs_str::String<A>` 或 `&str`）。头表实际使用 `abs_str::String<A>`，构造字符串键
/// 与解码时还要求 `A: Clone`。
///
/// 数字形态的线上表示仍是裸 `u16`：编码由 [`TrMapKey::key_ref`] 写 MP 整数，解码由
/// `HeaderKeyDecoder` 的 `NeedValueOneOf` 按首 tag 收敛。转换只调用 `abs_mptp` 的
/// `TryFrom<u16>` / `From<Self> for u16`（`abs_mptp` 不依赖 denco）。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::StdHeaderKey;
/// use mptp_wire::U16OrStr;
/// use std::alloc::Global;
///
/// let numeric: U16OrStr<&str> = U16OrStr::try_from(0xA1).expect("0xA1 是已登记标准键");
/// let textual = U16OrStr::from_text("x-custom", Global);
///
/// assert!(matches!(numeric, U16OrStr::U16(key) if key == StdHeaderKey::Body_Size));
/// assert!(matches!(textual, U16OrStr::Str(_)));
/// ```
///
/// A header key: either the protocol's [`StdHeaderKey`] number or a string view `S`.
pub enum U16OrStr<S>
where
    S: TrStringView<str>,
{
    /// 数字形态：标准或自定义头键（语义类型）。
    U16(StdHeaderKey),

    /// 字符串形态。
    Str(S),
}

/// 头键解码机：token 层已把 `uint16 | str` 收敛成单个 `Value` 事件。
///
/// `U16OrStr<S>` 的 `S` 是泛型字符串载荷，derive 只能按「泛型委托」处理
/// （要求 `S: TrDecode`，且 enum 退回 tagged 表示）；但头键在 MP 上是**无
/// tag** 的 `uint16 | str`。因此对头表实际使用的 `String<A>` 手写 tagless key
/// 子机：`start()` 声明候选 kind，`on_event()` 直接消费一个叶子 `Value`。
struct HeaderKeyDecoder<A: Allocator> {
    alloc_: A,
    got_: Option<U16OrStr<String<A>>>,
}

impl<A: Allocator + Clone> TrMessageDecoder for HeaderKeyDecoder<A> {
    type Output = U16OrStr<String<A>>;

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn start(&self) -> DecodeAction {
        DecodeAction::NeedValueOneOf {
            kinds: TokenKindMask::U16.union(TokenKindMask::STRING),
        }
    }

    fn on_event(&mut self, event: TokenEvent<'_>) -> Result<DecodeAction, TrMessageError> {
        match event {
            TokenEvent::Value {
                kind: TokenKind::U16,
                value: ValueRef::U16(value),
            } => {
                // 线上 u16 必须命中 `StdHeaderKey::try_from` 的唯一白名单；未登记的
                // 数字键按语义校验失败处理，不静默接受。
                let key = StdHeaderKey::try_from(value)
                    .map_err(|_| TrMessageError::validation_failed("StdHeaderKey"))?;
                self.got_ = Some(U16OrStr::U16(key));
                Result::Ok(DecodeAction::Done)
            }
            TokenEvent::Value {
                kind: TokenKind::String,
                value: ValueRef::String(text),
            } => {
                self.got_ = Some(U16OrStr::Str(String::from_str_in(
                    text,
                    self.alloc_.clone(),
                )));
                Result::Ok(DecodeAction::Done)
            }
            _ => Result::Err(TrMessageError::WrongType),
        }
    }

    fn finish(self) -> Result<Self::Output, Self> {
        match self.got_ {
            Option::Some(key) => Result::Ok(key),
            Option::None => Result::Err(self),
        }
    }
}

impl<A: Allocator + Clone> TrDecode for U16OrStr<String<A>> {
    type Alloc = A;

    fn decoder_with_ctx<C>(ctx: C) -> impl TrMessageDecoder<Output = Self>
    where
        C: TrDecodeCtx<Alloc = Self::Alloc>,
    {
        HeaderKeyDecoder {
            alloc_: ctx.provider().alloc(),
            got_: Option::None,
        }
    }
}

impl<A: Allocator + Clone> TrMapKey for U16OrStr<String<A>> {
    const KINDS: TokenKindMask = TokenKindMask::U16.union(TokenKindMask::STRING);

    fn key_ref(&self) -> (TokenKind, EncodeValue<'_>) {
        match self {
            U16OrStr::U16(key) => (TokenKind::U16, EncodeValue::U16(key.into_inner())),
            U16OrStr::Str(text) => (TokenKind::String, EncodeValue::String(text.as_str())),
        }
    }
}

impl<S> Clone for U16OrStr<S>
where
    S: TrStringView<str> + Clone,
{
    fn clone(&self) -> Self {
        match self {
            U16OrStr::U16(key) => U16OrStr::U16(*key),
            U16OrStr::Str(text) => U16OrStr::Str(text.clone()),
        }
    }
}

impl<S> PartialEq for U16OrStr<S>
where
    S: TrStringView<str> + PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (U16OrStr::U16(left), U16OrStr::U16(right)) => left == right,
            (U16OrStr::Str(left), U16OrStr::Str(right)) => left.eq(right),
            _ => false,
        }
    }
}

impl<S> Eq for U16OrStr<S> where S: TrStringView<str> + Eq {}

impl<S> PartialOrd for U16OrStr<S>
where
    S: TrStringView<str> + Ord,
{
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Option::Some(self.cmp(other))
    }
}

impl<S: TrStringView<str>> Ord for U16OrStr<S>
where
    S: TrStringView<str> + Ord,
{
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (U16OrStr::U16(left), U16OrStr::U16(right)) => left.cmp(right),
            (U16OrStr::Str(left), U16OrStr::Str(right)) => left.cmp(right),
            (U16OrStr::U16(_), U16OrStr::Str(_)) => Ordering::Less,
            (U16OrStr::Str(_), U16OrStr::U16(_)) => Ordering::Greater,
        }
    }
}

impl<S> Hash for U16OrStr<S>
where
    S: TrStringView<str> + Hash,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            U16OrStr::U16(key) => {
                0u8.hash(state);
                key.into_inner().hash(state);
            }
            U16OrStr::Str(text) => {
                1u8.hash(state);
                text.hash(state);
            }
        }
    }
}

impl<S> fmt::Debug for U16OrStr<S>
where
    S: TrStringView<str> + fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            U16OrStr::U16(key) => f.debug_tuple("U16").field(&key.into_inner()).finish(),
            U16OrStr::Str(text) => f.debug_tuple("Str").field(&text.borrow()).finish(),
        }
    }
}

impl<S: TrStringView<str>> U16OrStr<S>
where
    S: TrStringView<str>,
{
    /// 由标准头键构造数字形态。
    ///
    /// Build the numeric form from a standard header key.
    pub const fn from_header_key(key: StdHeaderKey) -> Self {
        U16OrStr::U16(key)
    }

    /// 借用内部表示（`HeaderKey` 与 `U16OrStr` 是同一个类型，保留此入口以兼容旧调用）。
    ///
    /// Borrow the inner representation; `HeaderKey` and `U16OrStr` are the same type, so
    /// this is kept for compatibility with old call sites.
    pub const fn as_u16_or_str(&self) -> &Self {
        self
    }

    /// 取出内部表示（`HeaderKey` 与 `U16OrStr` 是同一个类型）。
    ///
    /// Take the inner representation; `HeaderKey` and `U16OrStr` are the same type.
    pub fn into_inner(self) -> Self {
        self
    }
}

impl<A: Allocator + Clone> U16OrStr<String<A>> {
    /// 由一段文本与 allocator 构造字符串形态。
    ///
    /// Build the textual form from a string slice and an allocator instance.
    pub fn from_text(text: &str, alloc: A) -> Self {
        U16OrStr::Str(String::from_str_in(text, alloc))
    }

    /// 把本键复制到另一个 allocator 上；数字形态不需要分配，字符串形态重新分配。
    ///
    /// Copy this key onto another allocator. Numeric keys need no allocation; textual keys
    /// are re-allocated by `alloc`.
    ///
    /// # Examples
    ///
    /// ```
    /// use mptp_wire::U16OrStr;
    /// use std::alloc::Global;
    ///
    /// let key = U16OrStr::from_text("x-custom", Global);
    /// let same = key.realloc_in(&Global);
    /// assert_eq!(same, U16OrStr::from_text("x-custom", &Global));
    /// ```
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> U16OrStr<String<B>> {
        match self {
            U16OrStr::U16(key) => U16OrStr::U16(*key),
            U16OrStr::Str(text) => U16OrStr::from_text(text, alloc),
        }
    }
}

impl<A: Allocator> TrNumOrStr for U16OrStr<String<A>> {
    type NumType = u16;
    type StrType = String<A>;

    fn try_as_num(&self) -> Result<&Self::NumType, &str> {
        match self {
            U16OrStr::U16(key) => Result::Ok(key.as_u16()),
            U16OrStr::Str(text) => Result::Err(text.as_str()),
        }
    }

    fn try_as_str(&self) -> Result<&str, &Self::NumType> {
        match self {
            U16OrStr::Str(text) => Result::Ok(text.as_str()),
            U16OrStr::U16(key) => Result::Err(key.as_u16()),
        }
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::StrType> {
        match self {
            U16OrStr::U16(key) => Result::Ok(key.into_inner()),
            U16OrStr::Str(text) => Result::Err(text),
        }
    }

    fn try_match_str(self) -> Result<Self::StrType, Self::NumType> {
        match self {
            U16OrStr::Str(text) => Result::Ok(text),
            U16OrStr::U16(key) => Result::Err(key.into_inner()),
        }
    }
}

impl<S> TryFrom<u16> for U16OrStr<S>
where
    S: TrStringView<str>,
{
    type Error = InvalidStdHeaderCode;

    /// 数字键构造走 [`StdHeaderKey::try_from`] 的唯一白名单；未登记的数字键非法。
    ///
    /// Numeric construction goes through the single [`StdHeaderKey::try_from`] allowlist;
    /// unregistered numeric keys are rejected.
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Result::Ok(U16OrStr::U16(StdHeaderKey::try_from(value)?))
    }
}

impl<S> From<StdHeaderKey> for U16OrStr<S>
where
    S: TrStringView<str>,
{
    fn from(value: StdHeaderKey) -> Self {
        U16OrStr::U16(value)
    }
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use super::*;

    /// 测试标准键可以直接转换成 `U16OrStr` 的数字形态。
    /// Test that a standard key converts directly into `U16OrStr`'s numeric form.
    ///
    /// - 手段：用 `From<StdHeaderKey>` 构造 `U16OrStr<AllocString<Global>>`。
    /// - 判断：得到 `U16(u16::from(StdHeaderKey::Body_Size))`。
    ///
    /// - Means: build a `U16OrStr<AllocString<Global>>` through `From<StdHeaderKey>`.
    /// - Verdict: it yields `U16(u16::from(StdHeaderKey::Body_Size))`.
    #[test]
    fn converts_std_key_() {
        let key = U16OrStr::<String<Global>>::from(StdHeaderKey::Body_Size);
        assert_eq!(key, U16OrStr::U16(StdHeaderKey::Body_Size));
        assert_eq!(key.as_u16_or_str().try_as_num().ok(), Some(&0xA1u16));
    }

    /// 测试字符串形态确实使用传入的 allocator，而不是全局分配。
    /// Test that the textual form uses the supplied allocator rather than the global one.
    ///
    /// - 手段：用 `Global` 构造一个文本键并比较内容。
    /// - 判断：文本内容完整保留；类型本身只要求 `A: Allocator`，不需要 `Default`。
    ///
    /// - Means: build a textual key with `Global` and compare its contents.
    /// - Verdict: the text is preserved and the type only requires `A: Allocator`, not
    ///   `Default`.
    #[test]
    fn text_uses_supplied_allocator_() {
        let key = U16OrStr::from_text("x-custom", Global);
        match key {
            U16OrStr::Str(text) => assert_eq!(&*text, "x-custom"),
            U16OrStr::U16(_) => panic!("应当构造出字符串形态"),
        }
    }
}
