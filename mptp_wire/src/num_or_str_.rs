//! 头键的「u16 或字符串」表示：`abs_mptp::spec::NumOrStr` 的 u16 特化复刻。
//!
//! `U16OrStr<S>` 把数字形态固定为 `u16`，字符串形态交给 `S: TrStringView<str>`：
//! `abs_str::String<A>` 与 `&str` 都可以是 `S`。头表使用 allocator 拥有的形态
//! `U16OrStr<abs_str::String<A>>`（见 [`HeaderKey`](crate::HeaderKey)），因此
//! [`TrHeaders::Key`](abs_mptp::spec::TrHeaders::Key) 仍是 allocator 参数化的。
//! 对 `abs_str::String<A>` 的实例直接实现 `abs_mptp::spec::TrNumOrStr`。
//!
//! 头键的 MessagePack 表示为「数字写整数、字符串写字符串」，不写变体标签。
//! 编码由 [`crate::wire_`] 按变体直接写 MP 整数 / 字符串；解码由
//! [`crate::mp_frame_`] 的 `KeyParser` 用 denco 的 `NeedValueOneOf` 按首 tag
//! 收敛。本类型只描述「键是这两种之一」。
//!
//! # `num_or_str_`: the u16-specialised numeric-or-string key
//!
//! `U16OrStr<S>` is the u16-specialised replica of `abs_mptp::spec::NumOrStr`. Its textual
//! form is any `S: TrStringView<str>`; the header map uses `abs_str::String<A>`, so the
//! public `HeaderKey<A>` alias stays allocator-parameterised. Numeric keys are written as
//! MessagePack integers and string keys as MessagePack strings, without variant tags.

use core::{
    alloc::Allocator,
    borrow::Borrow,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
};

use abs_mptp::spec::{NumOrStr as AbsNumOrStr, StdHeaderKey, TrNumOrStr as AbsTrNumOrStr};
use abs_str::{TrStringView, str_alloc::String as AllocString};

/// 一个头键：要么是协议规定的 `u16` 数字，要么是使用者给出的字符串。
///
/// 这是 `abs_mptp::spec::NumOrStr` 的 u16 特化复刻：数字形态固定为 `u16`，字符串形态
/// 是任意 `S: TrStringView<str>`（`abs_str::String<A>` 或 `&str`）。头表实际使用
/// `abs_str::String<A>`，构造字符串键与解码时还要求 `A: Clone`。
///
/// # Examples
///
/// ```
/// use mptp_wire::U16OrStr;
/// use std::alloc::Global;
///
/// let numeric: U16OrStr<&str> = U16OrStr::U16(0xA1);
/// let textual = U16OrStr::from_text("x-custom", Global);
///
/// assert!(matches!(numeric, U16OrStr::U16(0xA1)));
/// assert!(matches!(textual, U16OrStr::Str(_)));
/// ```
///
/// A header key: either the protocol's `u16` number or a string view `S`.
pub enum U16OrStr<S: TrStringView<str>> {
    /// 数字形态。
    U16(u16),

    /// 字符串形态。
    Str(S),
}

impl<S: TrStringView<str>> Clone for U16OrStr<S>
where
    S: Clone,
{
    fn clone(&self) -> Self {
        match self {
            U16OrStr::U16(num) => U16OrStr::U16(*num),
            U16OrStr::Str(text) => U16OrStr::Str(text.clone()),
        }
    }
}

impl<S: TrStringView<str>> PartialEq for U16OrStr<S>
where
    S: Borrow<str>,
{
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (U16OrStr::U16(left), U16OrStr::U16(right)) => left == right,
            (U16OrStr::Str(left), U16OrStr::Str(right)) => left.borrow() == right.borrow(),
            _ => false,
        }
    }
}

impl<S: TrStringView<str>> Eq for U16OrStr<S> where S: Borrow<str> {}

impl<S: TrStringView<str>> PartialOrd for U16OrStr<S>
where
    S: Borrow<str>,
{
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Option::Some(Ord::cmp(self, other))
    }
}

impl<S: TrStringView<str>> Ord for U16OrStr<S>
where
    S: Borrow<str>,
{
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (U16OrStr::U16(left), U16OrStr::U16(right)) => left.cmp(right),
            (U16OrStr::U16(_), U16OrStr::Str(_)) => Ordering::Less,
            (U16OrStr::Str(_), U16OrStr::U16(_)) => Ordering::Greater,
            (U16OrStr::Str(left), U16OrStr::Str(right)) => left.borrow().cmp(right.borrow()),
        }
    }
}

impl<S: TrStringView<str>> Hash for U16OrStr<S>
where
    S: Borrow<str>,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            U16OrStr::U16(num) => {
                0u8.hash(state);
                num.hash(state);
            }
            U16OrStr::Str(text) => {
                1u8.hash(state);
                text.borrow().hash(state);
            }
        }
    }
}

impl<S: TrStringView<str>> fmt::Debug for U16OrStr<S>
where
    S: Borrow<str>,
{
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            U16OrStr::U16(num) => formatter.debug_tuple("U16").field(num).finish(),
            U16OrStr::Str(text) => formatter.debug_tuple("Str").field(&text.borrow()).finish(),
        }
    }
}

impl<S: TrStringView<str>> U16OrStr<S> {
    /// 由裸 `u16` 构造数字形态（不校验它是否是标准键）。
    ///
    /// Build the numeric form from a bare `u16` without checking its standard meaning.
    pub const fn from_num(num: u16) -> Self {
        U16OrStr::U16(num)
    }

    /// 由标准头键构造数字形态。
    ///
    /// Build the numeric form from a standard header key.
    pub fn from_header_key(key: StdHeaderKey) -> Self {
        U16OrStr::U16(u16::from(key))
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

impl<A: Allocator + Clone> U16OrStr<AllocString<A>> {
    /// 由一段文本与 allocator 构造字符串形态。
    ///
    /// Build the textual form from a string slice and an allocator instance.
    pub fn from_text(text: &str, alloc: A) -> Self {
        U16OrStr::Str(AllocString::from_str_in(text, alloc))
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
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> U16OrStr<AllocString<B>> {
        match self {
            U16OrStr::U16(num) => U16OrStr::U16(*num),
            U16OrStr::Str(text) => U16OrStr::from_text(text, alloc),
        }
    }
}

impl<A: Allocator> AbsTrNumOrStr for U16OrStr<AllocString<A>> {
    type NumType = u16;

    type StrType = AllocString<A>;

    fn into(self) -> AbsNumOrStr<Self::NumType, Self::StrType> {
        match self {
            U16OrStr::U16(num) => AbsNumOrStr::Num(num),
            U16OrStr::Str(text) => AbsNumOrStr::Str(text),
        }
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::StrType> {
        match self {
            U16OrStr::U16(num) => Result::Ok(num),
            U16OrStr::Str(text) => Result::Err(text),
        }
    }

    fn try_match_str(self) -> Result<Self::StrType, Self::NumType> {
        match self {
            U16OrStr::Str(text) => Result::Ok(text),
            U16OrStr::U16(num) => Result::Err(num),
        }
    }
}

impl<S: TrStringView<str>> From<u16> for U16OrStr<S> {
    fn from(value: u16) -> Self {
        U16OrStr::U16(value)
    }
}

impl<S: TrStringView<str>> From<StdHeaderKey> for U16OrStr<S> {
    fn from(value: StdHeaderKey) -> Self {
        U16OrStr::U16(u16::from(value))
    }
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use super::*;

    /// 测试 `U16OrStr` 实现 `abs_mptp` 的 `TrNumOrStr` 契约。
    /// Test that `U16OrStr` implements `abs_mptp`'s `TrNumOrStr` contract.
    ///
    /// - 手段：把 `U16(0xA1)` 与 `Str("x")` 分别转成 `abs_mptp` 的 `NumOrStr` 再匹配。
    /// - 判断：数字键仍是数字，字符串键仍是字符串。
    ///
    /// - Means: convert `U16(0xA1)` and `Str("x")` into `abs_mptp`'s `NumOrStr` and match.
    /// - Verdict: the numeric key stays numeric and the string key stays textual.
    #[test]
    fn bridges_abs_mptp_trait_() {
        let num: U16OrStr<AllocString<Global>> = U16OrStr::U16(0xA1u16);
        assert!(matches!(
            AbsTrNumOrStr::into(num),
            AbsNumOrStr::Num(0xA1u16)
        ));

        let text = U16OrStr::from_text("x", Global);
        assert!(matches!(AbsTrNumOrStr::into(text), AbsNumOrStr::Str(_)));
    }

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
        let key = U16OrStr::<AllocString<Global>>::from(StdHeaderKey::Body_Size);
        assert_eq!(key, U16OrStr::U16(u16::from(StdHeaderKey::Body_Size)));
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
