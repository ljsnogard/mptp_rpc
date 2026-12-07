//! MPTP 头表：标准键值、可变契约与 MessagePack 表示。
//!
//! 头表是前缀里**唯一的开放部分**：方法与状态是固定取值，`location` 是一段文本，而头表允许
//! 两端在标准键之外携带自定义键。本模块把这张表实现成一个便宜的句柄
//! （`Arc<BTreeMap<HeaderKey<A>, HeaderVal<A>, A>, A>`），因此前缀解码一次之后，handler
//! 拿到的克隆与框架手里的头表共享同一份存储；`A` 是调用方选择的 [`Allocator`]。
//!
//! # 键与值
//!
//! 键仍然是「数字或字符串」：[`HeaderKey`] 是 [`U16OrStr<A>`] 的别名，数字形态是协议
//! 标准键值（`u16`），字符串形态是 `abs_str::String<A>`。值改用 [`HeaderVal`]，它只有
//! 两种形态：
//!
//! - [`HeaderVal::from_num`]：简单标准头值（`Body_Size`、`Body_Transfer`……）；
//! - [`HeaderVal::from_obj`]：复杂值，承载 `abs_mptp::spec::ObjEnvelope` 的
//!   MessagePack 字节流与逻辑类型 `type_id`。
//!
//! 键与值的字符串 / 字节容器都由 `A` 分配；类型自身只要求 `A: Allocator`，构造与解码
//! 另需 `A: Clone` / `A: TrAllocSource`。
//!
//! # 线上形态
//!
//! 头表被编码成 MessagePack 的映射。键直接写整数或字符串；值写整数，
//! 或写一个两元素数组 `[type_id(u32), bin]`。不写变体标签。
//!
//! # `headers_`: the MPTP header map
//!
//! The header map is a cheap handle over an allocator-aware `BTreeMap`. Keys stay
//! numeric-or-textual; values are either numbers or a two-element MessagePack array
//! `[type_id(u32), bin]`. Every string / byte container is allocated by `A: Allocator`.

use alloc::{
    collections::BTreeMap,
    vec::Vec,
};
use core::{
    alloc::{Allocator, AllocatorClone},
    borrow::Borrow,
    fmt, future,
};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_denco::{
    de::{
        Error as DencoError, MapAccess, MapAccessExt, SeqAccess, SeqAccessExt, TrAllocSource,
        TrArena, TrDecodable, TrDecoder, Unexpected, Visitor,
    },
    ser::{TrEncodable, TrEncodeMap, TrEncodeSeq, TrEncoder},
};
use abs_mptp::spec::{
    NumOrObj as AbsNumOrObj, ObjEnvelope, StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut,
    TrNumOrObj,
};
use gen_mcf2::gen_may_cancel_future;
use mp_denco::MpEncoder;

use crate::x_deps::{abs_cancel, abs_mptp};
use super::num_or_str_::U16OrStr;

/// 一个头键：数字形态是协议标准键，字符串形态由 [`Allocator`] 分配。
///
/// 它等价于 [`U16OrStr<A>`]；保留这个名字是为了让 [`HeaderEntry`] 的键字段有强类型，
/// 并保持原有调用点可读。
///
/// A header key: a numeric protocol key or a string allocated by `A`. It is the same type
/// as [`U16OrStr<A>`].
pub type HeaderKey<A> = U16OrStr<A>;

/// 文本头值的逻辑类型标识：与 `str` / `String` 的 denco 结构化指纹一致。
///
/// 文本仍写成 `Obj`，载荷是 **MessagePack string**（不是裸 UTF-8）；这样 `Allow`、
/// `Accept` 这类标准文本头仍然可以往返，同时保持「值是 Num 或带 type_id 的 MessagePack
/// 字节流」这一条协议形状。
pub const K_TEXT_HEADER_TYPE_ID: u32 = <str as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum HeaderVal<B>
where
    B: Borrow<[u8]>,
{
    /// 数字形态。
    Num(u16),

    /// 对象形态：逻辑类型 + MessagePack 字节流。
    Obj(ObjEnvelope<B>),
}

impl<B> HeaderVal<B>
where
    B: Borrow<[u8]>,
{
    /// 由标准头的固定取值构造数字形态。
    ///
    /// Build the numeric form from a standard-header value.
    pub const fn from_std_header_val(v: StdHeaderVal) -> Self {
        Self::from_u16(v.into_inner())
    }

    /// 由裸 `u16` 构造数字形态（不校验它是否是标准值）。
    ///
    /// Build the numeric form from a bare `u16` without checking its standard meaning.
    pub const fn from_u16(num: u16) -> Self {
        HeaderVal::Num(num)
    }

    /// 由 `type_id` 与已分配的 MessagePack 字节流构造对象形态。
    ///
    /// Build the object form from a logical `type_id` and an already allocated MessagePack
    /// byte stream.
    pub const fn from_obj(type_id: u32, data: B) -> Self {
        HeaderVal::Obj(ObjEnvelope::new(type_id, data))
    }
}

impl<'a> HeaderVal<&'a [u8]> {
    pub const fn from_borrowed_bytes(
        type_id: u32,
        data: &'a [u8],
    ) -> Self {
        HeaderVal::from_obj(type_id, data)
    }
}

impl<B> HeaderVal<B>
where
    B: Borrow<[u8]>,
{
    /// 数字形态的取值；对象形态返回 `None`。
    ///
    /// The numeric value, or `None` for the object form.
    pub const fn as_num(&self) -> Option<u16> {
        match self {
            HeaderVal::Num(num) => Option::Some(*num),
            HeaderVal::Obj(_) => Option::None,
        }
    }

    /// 对象形态的借用；数字形态返回 `None`。
    ///
    /// Borrow the object form, or `None` for a numeric value.
    pub fn as_obj(&self) -> Option<&ObjEnvelope<B>> {
        match self {
            HeaderVal::Num(_) => Option::None,
            HeaderVal::Obj(obj) => Option::Some(obj),
        }
    }

    /// 对象形态的逻辑类型标识；数字形态返回 `None`。
    ///
    /// The logical type identifier of the object form, or `None` for a number.
    pub fn type_id(&self) -> Option<u32> {
        self.as_obj().map(ObjEnvelope::type_id)
    }

    /// 对象形态的 MessagePack 字节流；数字形态返回 `None`。
    ///
    /// The MessagePack byte stream of the object form, or `None` for a number.
    pub fn data(&self) -> Option<&[u8]> {
        self.as_obj().map(ObjEnvelope::data)
    }
}

impl<B> From<StdHeaderVal> for HeaderVal<B>
where
    B: Borrow<[u8]>,
{
    fn from(value: StdHeaderVal) -> Self {
        HeaderVal::from_std_header_val(value)
    }
}

impl<B> TrNumOrObj for HeaderVal<B>
where
    B: Borrow<[u8]>,
{
    type NumType = u16;

    type ObjType = ObjEnvelope<B>;

    fn as_num_or_obj(&self) -> AbsNumOrObj<Self::NumType, &[u8]> {
        match self {
            HeaderVal::Num(num) => AbsNumOrObj::Num(*num),
            HeaderVal::Obj(obj) => AbsNumOrObj::Obj(obj.as_ref()),
        }
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::ObjType> {
        match self {
            HeaderVal::Num(num) => Result::Ok(num),
            HeaderVal::Obj(obj) => Result::Err(obj),
        }
    }

    fn try_match_obj(self) -> Result<Self::ObjType, Self::NumType> {
        match self {
            HeaderVal::Obj(obj) => Result::Ok(obj),
            HeaderVal::Num(num) => Result::Err(num),
        }
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 头值的 MessagePack 编解码
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// MessagePack `bin` 段的编码适配器。
///
/// `[T]` 的 `TrEncodable` 实现写的是「整数序列」；对象载荷要的是一段 binary，因此用这个
/// 薄适配器把 `encoder.encode_bytes` 暴露成序列元素。
struct BinRef<'b>(&'b [u8]);

impl<'b> TrEncodable for BinRef<'b> {
    type EncodeAsync<'a, E> = E::EncodeBytesAsync<'a, 'b>
    where
        Self: 'a,
        E: TrEncoder + 'a,
        E::Ok: 'a,
        E::Error: 'a;

    fn encode_async<'a, E>(&'a self, encoder: E) -> Self::EncodeAsync<'a, E>
    where
        Self: 'a,
        E: TrEncoder + 'a,
        E::Ok: 'a,
        E::Error: 'a,
    {
        encoder.encode_bytes(self.0)
    }
}

impl<B> TrEncodable for HeaderVal<B>
where
    B: Borrow<[u8]>,
{
    type EncodeAsync<'a, E> = EncodeHeaderValAsync<'a, 'a, B, E>
    where
        Self: 'a,
        E: TrEncoder + 'a,
        E::Ok: 'a,
        E::Error: 'a;

    fn encode_async<'a, E>(&'a self, encoder: E) -> Self::EncodeAsync<'a, E>
    where
        Self: 'a,
        E: TrEncoder + 'a,
        E::Ok: 'a,
        E::Error: 'a,
    {
        EncodeHeaderValAsync::new(self, encoder)
    }
}

/// [`HeaderVal`] 编码的 step 函数：数字写整数，对象写 `[type_id, bin]`。
#[gen_may_cancel_future(EncodeHeaderVal, pub, new(pub(crate)))]
async fn encode_header_val_async_<'a, B, E, C>(
    value: &'a HeaderVal<B>,
    encoder: E,
    cancel: C,
) -> Result<E::Ok, E::Error>
where
    B: Borrow<[u8]>,
    E: TrEncoder + 'a,
    E::Ok: 'a,
    E::Error: 'a,
    C: TrCancellationToken,
{
    match value {
        HeaderVal::Num(num) => encoder.encode_u16(*num).may_cancel_with(cancel).await,
        HeaderVal::Obj(obj) => {
            let mut seq = encoder
                .encode_seq(Option::Some(2usize))
                .may_cancel_with(cancel.child_token())
                .await?;
            let type_id = obj.type_id();
            seq.encode_element(&type_id)
                .may_cancel_with(cancel.child_token())
                .await?;
            let bin = BinRef(obj.data());
            seq.encode_element(&bin)
                .may_cancel_with(cancel.child_token())
                .await?;
            seq.end().may_cancel_with(cancel).await
        }
    }
}

/// 从 `decoder` 读出的一段、由 `A` 分配的字节。
pub(crate) struct AllocBytes<A: Allocator>(Vec<u8, A>);

impl<A: Allocator> AllocBytes<A> {
    fn into_vec(self) -> Vec<u8, A> {
        self.0
    }
}

/// `bin` 段的访问者：把借来的字节拷进 `A`。
struct BytesVisitor<A: Allocator> {
    alloc_: A,
}

impl<'alloc, Alloc, A> Visitor<'alloc, Alloc> for BytesVisitor<A>
where
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + 'alloc,
{
    type Value = AllocBytes<A>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a MessagePack binary value")
    }

    fn visit_bytes<'a, E>(
        self,
        value: &'a [u8],
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<Self::Value, E>>
    where
        Self: 'a,
        Self::Value: 'a,
        E: DencoError + 'a,
    {
        let mut owned = Vec::with_capacity_in(value.len(), self.alloc_);
        owned.extend_from_slice(value);
        future::ready(Result::Ok(AllocBytes(owned)))
    }

    fn visit_byte_buf<'a, E>(
        self,
        value: alloc::vec::Vec<u8>,
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<Self::Value, E>>
    where
        Self: 'a,
        Self::Value: 'a,
        E: DencoError + 'a,
        'alloc: 'a,
    {
        let mut owned = Vec::with_capacity_in(value.len(), self.alloc_);
        owned.extend_from_slice(value.as_slice());
        future::ready(Result::Ok(AllocBytes(owned)))
    }
}

impl<'alloc, Alloc, A> TrDecodable<'alloc, Alloc> for AllocBytes<A>
where
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + TrAllocSource<'alloc, Alloc> + 'alloc,
{
    type DecodeAsync<'a, D>
        = DecodeAllocBytesAsync<'alloc, 'a, 'a, Alloc, A, D>
    where
        'alloc: 'a,
        D: TrDecoder<'alloc, Alloc> + 'a,
        D::Error: 'a,
        Self: 'a;

    fn decode_async<'a, D>(de: D) -> Self::DecodeAsync<'a, D>
    where
        'alloc: 'a,
        D: TrDecoder<'alloc, Alloc> + 'a,
        D::Error: 'a,
        Self: 'a,
    {
        let alloc = A::alloc_from(de.allocator());
        DecodeAllocBytesAsync::new(de, alloc)
    }
}

/// [`AllocBytes`] 解码的 step 函数。
#[gen_may_cancel_future(DecodeAllocBytes, pub(crate), new(pub(crate)))]
async fn decode_alloc_bytes_async_<'alloc, 'a, Alloc, A, D, C>(
    de: D,
    alloc: A,
    cancel: C,
) -> Result<AllocBytes<A>, D::Error>
where
    'alloc: 'a,
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + TrAllocSource<'alloc, Alloc> + 'alloc + 'a,
    D: TrDecoder<'alloc, Alloc> + 'a,
    D::Error: 'a,
    C: TrCancellationToken,
{
    de.decode_bytes(BytesVisitor { alloc_: alloc })
        .may_cancel_with(cancel)
        .await
}

/// [`HeaderVal`] 的访问者：数字或两元素数组。
struct ValVisitor<A: Allocator> {
    alloc_: A,
}

impl<'alloc, Alloc, A> Visitor<'alloc, Alloc> for ValVisitor<A>
where
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + TrAllocSource<'alloc, Alloc> + 'alloc,
{
    type Value = HeaderVal<A>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a non-negative integer or a [type_id, bin] array")
    }

    fn visit_u64<'a, E>(
        self,
        value: u64,
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<Self::Value, E>>
    where
        Self: 'a,
        Self::Value: 'a,
        E: DencoError + 'a,
    {
        let result = u16::try_from(value).map(HeaderVal::from_u16).map_err(|_| {
            <E as DencoError>::invalid_value(
                Unexpected::Unsigned(value),
                &"a non-negative integer or a [type_id, bin] array",
            )
        });
        future::ready(result)
    }

    fn visit_i64<'a, E>(
        self,
        value: i64,
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<Self::Value, E>>
    where
        Self: 'a,
        Self::Value: 'a,
        E: DencoError + 'a,
    {
        let result = u16::try_from(value).map(HeaderVal::from_u16).map_err(|_| {
            <E as DencoError>::invalid_value(
                Unexpected::Signed(value),
                &"a non-negative integer or a [type_id, bin] array",
            )
        });
        future::ready(result)
    }

    fn visit_seq<'a, S>(
        self,
        seq: S,
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<Self::Value, S::Error>>
    where
        'alloc: 'a,
        Self: 'a,
        Self::Value: 'a,
        S: SeqAccess<'alloc, Alloc> + 'a,
        S::Error: 'a,
    {
        DecodeHeaderObjAsync::new(seq, self.alloc_)
    }
}

/// [`ValVisitor::visit_seq`] 的 step 函数：读 `[type_id, bin]`。
#[gen_may_cancel_future(DecodeHeaderObj, pub(crate), new(pub(crate)))]
async fn decode_header_obj_async_<'alloc, 'a, Alloc, A, S, C>(
    mut seq: S,
    alloc: A,
    cancel: C,
) -> Result<HeaderVal<A>, S::Error>
where
    'alloc: 'a,
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + TrAllocSource<'alloc, Alloc> + 'alloc + 'a,
    S: SeqAccess<'alloc, Alloc> + 'a,
    S::Error: 'a,
    C: TrCancellationToken,
{
    let _ = alloc;
    let type_id = seq
        .next_element::<u32>()
        .may_cancel_with(cancel.child_token())
        .await?
        .ok_or_else(|| {
            <S::Error as DencoError>::invalid_length(0usize, &"a [type_id, bin] array")
        })?;
    let data = seq
        .next_element::<AllocBytes<A>>()
        .may_cancel_with(cancel.child_token())
        .await?
        .ok_or_else(|| {
            <S::Error as DencoError>::invalid_length(1usize, &"a [type_id, bin] array")
        })?;
    if seq
        .next_element::<()>()
        .may_cancel_with(cancel.child_token())
        .await?
        .is_some()
    {
        return Result::Err(<S::Error as DencoError>::invalid_length(
            3usize,
            &"a [type_id, bin] array",
        ));
    }
    Result::Ok(HeaderVal::from_obj(type_id, data.into_vec()))
}

impl<'alloc, Alloc, A> TrDecodable<'alloc, Alloc> for HeaderVal<A>
where
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + TrAllocSource<'alloc, Alloc> + 'alloc,
{
    type DecodeAsync<'a, D>
        = DecodeHeaderValAsync<'alloc, 'a, 'a, Alloc, A, D>
    where
        'alloc: 'a,
        D: TrDecoder<'alloc, Alloc> + 'a,
        D::Error: 'a,
        Self: 'a;

    fn decode_async<'a, D>(de: D) -> Self::DecodeAsync<'a, D>
    where
        'alloc: 'a,
        D: TrDecoder<'alloc, Alloc> + 'a,
        D::Error: 'a,
        Self: 'a,
    {
        let alloc = A::alloc_from(de.allocator());
        DecodeHeaderValAsync::new(de, alloc)
    }
}

/// [`HeaderVal`] 解码的 step 函数：交给 `decode_any`，由 [`ValVisitor`] 分派。
#[gen_may_cancel_future(DecodeHeaderVal, pub, new(pub(crate)))]
async fn decode_header_val_async_<'alloc, 'a, Alloc, A, D, C>(
    de: D,
    alloc: A,
    cancel: C,
) -> Result<HeaderVal<A>, D::Error>
where
    'alloc: 'a,
    Alloc: TrArena<'alloc> + 'alloc,
    A: Allocator + Clone + TrAllocSource<'alloc, Alloc> + 'alloc + 'a,
    D: TrDecoder<'alloc, Alloc> + 'a,
    D::Error: 'a,
    C: TrCancellationToken,
{
    de.decode_any(ValVisitor { alloc_: alloc })
        .may_cancel_with(cancel)
        .await
}

/// 头表里的一条：**同时**能借成键与值。
#[derive(PartialEq, Eq)]
pub struct HeaderEntry<A: Allocator> {
    /// 头键。
    key_: HeaderKey<A>,

    /// 头值。
    val_: HeaderVal<A>,
}

impl<A: Allocator + Clone> Clone for HeaderEntry<A> {
    fn clone(&self) -> Self {
        HeaderEntry {
            key_: self.key_.clone(),
            val_: self.val_.clone(),
        }
    }
}

impl<A: Allocator> fmt::Debug for HeaderEntry<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HeaderEntry")
            .field("key", &self.key_)
            .field("val", &self.val_)
            .finish()
    }
}

impl<A: Allocator> HeaderEntry<A> {
    /// 由新键类型与值构造一条头。
    pub const fn from_kv(key: HeaderKey<A>, val: HeaderVal<A>) -> Self {
        HeaderEntry {
            key_: key,
            val_: val,
        }
    }

    /// 本条头的键。
    pub const fn key(&self) -> &HeaderKey<A> {
        &self.key_
    }

    /// 本条头的值。
    pub const fn value(&self) -> &HeaderVal<A> {
        &self.val_
    }

    /// 由标准键与值构造一条头。
    pub fn new(key: StdHeaderKey, val: HeaderVal<A>) -> Self {
        HeaderEntry {
            key_: HeaderKey::from(key),
            val_: val,
        }
    }

    /// 若键是数字形态，还原成 [`StdHeaderKey`]；字符串键返回 `None`。
    pub fn key_std(&self) -> Option<StdHeaderKey> {
        match self.key_.as_u16_or_str() {
            U16OrStr::U16(code) => Option::Some(StdHeaderKey::new(*code)),
            U16OrStr::Str(_) => Option::None,
        }
    }
}

impl<A: Allocator> Borrow<HeaderKey<A>> for HeaderEntry<A> {
    fn borrow(&self) -> &HeaderKey<A> {
        &self.key_
    }
}

impl<A: Allocator> Borrow<HeaderVal<A>> for HeaderEntry<A> {
    fn borrow(&self) -> &HeaderVal<A> {
        &self.val_
    }
}

/// MPTP 头表：`HeaderKey<A>` → [`HeaderVal<A>`]。
///
/// # 为什么内部是 `Arc<BTreeMap<.., A>, A>`
///
/// `abs_mptp` 的 [`TrHeadersMut`] 把所有修改入口都定义成按值收 `self`，却只交出旧值；修改
/// 只可能发生在**共享状态**里，否则就丢了。因此这一档实现是一个句柄，而不是一个独占的 map。
///
/// `Arc::make_mut` 是它的写时复制版本：唯一持有者时修改**就地生效**；多持有者时修改落在
/// 临时副本上。框架只在把请求交给 handler 之前克隆一次头表，之后的修改路径不共享句柄。
/// map 与 `Arc` 自己都用 `A` 分配。
///
/// # Examples
///
/// ```
/// use mptp_wire::{HeaderKey, HeaderVal, Headers};
/// use std::alloc::Global;
///
/// let mut headers = Headers::new_in(Global);
/// headers.set_num(abs_mptp::spec::StdHeaderKey::Body_Size, 12);
/// headers.set_num(abs_mptp::spec::StdHeaderKey::Body_Type, 1);
///
/// let custom = HeaderKey::from_text("x-custom", Global);
/// headers.set(custom.clone(), HeaderVal::from_num(7));
///
/// assert_eq!(headers.body_size(), Some(12usize));
/// assert_eq!(headers.try_get(custom), Some(&HeaderVal::from_num(7)));
/// ```
pub struct Headers<A>
where
    A: AllocatorClone,
{
    map_: BTreeMap<HeaderKey<A>, HeaderVal<A>, A>,
    alloc_: A,
}

impl<A: AllocatorClone> fmt::Debug for Headers<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.map_.iter())
            .finish()
    }
}

impl<A: AllocatorClone> PartialEq for Headers<A> {
    fn eq(&self, other: &Self) -> bool {
        self.map_ == other.map_
    }
}

impl<A: AllocatorClone> Eq for Headers<A> {}

impl<A: AllocatorClone> Headers<A> {
    /// 造一张空头表；map 与 `Arc` 都由 `alloc` 分配。
    ///
    /// Build an empty header map; both the map and the `Arc` are allocated by `alloc`.
    pub fn new_in(alloc: A) -> Self {
        Headers {
            map_: BTreeMap::new_in(alloc.clone()),
            alloc_: alloc,
        }
    }
}

impl<A: AllocatorClone> Headers<A> {
    /// 把整张头表复制到另一个 allocator 上；所有键与值都重新分配。
    ///
    /// Copy the whole header map onto another allocator; every key and value is
    /// re-allocated. This is the bridge between an assembly-time map (for example a
    /// `Global`-allocated proxy header set) and a request-scoped arena.
    ///
    /// # Examples
    ///
    /// ```
    /// use abs_mptp::spec::StdHeaderKey;
    /// use mptp_wire::Headers;
    /// use std::alloc::Global;
    ///
    /// let mut source = Headers::new_in(Global);
    /// source.set_num(StdHeaderKey::Body_Size, 12);
    ///
    /// let other = Global;
    /// let copied: Headers<&Global> = source.realloc_in(&other);
    /// assert_eq!(copied.body_size(), Some(12usize));
    /// ```
    pub fn realloc_in<B: AllocatorClone>(&self, alloc: B) -> Headers<B> {
        let mut out = Headers::new_in(alloc.clone());
        for (key, val) in self.map_.iter() {
            out.set(
                key.realloc_in(alloc.clone()),
                val.realloc_in(alloc.clone()),
            );
        }
        out
    }

    /// 按标准键写一个文本值（覆盖已有值）；文本写成带 `str` 类型标识的 MessagePack 载荷。
    ///
    /// Write a textual value; the payload is a MessagePack string tagged with the `str`
    /// type fingerprint.
    pub fn set_text(
        &mut self,
        key: StdHeaderKey,
        text: impl AsRef<str>,
    ) {
        let alloc = self.alloc_.clone();
        self.set(key, HeaderVal::from_text(text, alloc));
    }

    /// 按**文本键名**写一个文本值；键与值都由本头表自身的 allocator 分配。
    ///
    /// 这是 [`Headers::set_text`] 的字符串键版本：常见于中间件把 `Authorization` 这类
    /// 自定义头原样搬到同一张表上，调用者不需要再取一次 allocator。
    ///
    /// # Examples
    ///
    /// ```
    /// use mptp_wire::{HeaderVal, Headers};
    /// use std::alloc::Global;
    ///
    /// let mut headers = Headers::new_in(Global);
    /// headers.set_text_named("x-custom", "value");
    /// assert_eq!(
    ///     headers.try_get_str("x-custom").and_then(HeaderVal::as_text),
    ///     Some("value")
    /// );
    /// ```
    pub fn set_text_named(
        &mut self,
        name: &str,
        text: impl AsRef<str>,
    ) {
        let alloc = self.alloc_.clone();
        self.set(
            HeaderKey::from_text(name, alloc.clone()),
            HeaderVal::from_text(text, alloc),
        );
    }

    /// 按标准键写一个数字值（覆盖已有值）。
    pub fn set_num(&mut self, key: StdHeaderKey, num: u16) {
        self.set(
            HeaderKey::from(key),
            HeaderVal::from_u16(num),
        );
    }

    /// 按任意头键写一个值（覆盖已有值）。
    pub fn set<K>(&mut self, key: K, val: HeaderVal<A>)
    where
        K: Into<HeaderKey<A>>,
    {
        self.map_.insert(key.into(), val);
    }

    /// 删除一个标准键，返回被删掉的值。
    pub fn remove(&mut self, key: StdHeaderKey) -> Option<HeaderVal<A>> {
        self.remove_key(HeaderKey::from(key))
    }

    /// 删除一个任意头键，返回被删掉的值。
    pub fn remove_key<K>(&mut self, key: K) -> Option<HeaderVal<A>>
    where
        K: Borrow<HeaderKey<A>>,
    {
        self.map_
            .remove_entry(key.borrow())
            .map(|(_, val)| val)
    }
}

impl<A: AllocatorClone> Headers<A> {
    /// 头表里有多少条。
    pub fn len(&self) -> usize {
        self.map_.len()
    }

    /// 头表是否为空。
    pub fn is_empty(&self) -> bool {
        self.map_.is_empty()
    }

    /// 按标准键查一个值。
    pub fn try_get_val(&self, key: StdHeaderKey) -> Option<&HeaderVal<A>> {
        self.try_get(HeaderKey::from(key))
    }

    /// 按任意头键查一个值。
    pub fn try_get<K>(&self, key: K) -> Option<&HeaderVal<A>>
    where
        K: Borrow<HeaderKey<A>>,
    {
        self.map_.get(key.borrow())
    }

    /// 按文本键名查一个值；不需要为查询构造一个带 allocator 的 `HeaderKey`。
    ///
    /// 只匹配字符串形态的键；数字键请走 [`Headers::try_get_val`] 或
    /// [`Headers::try_get_std_header`]。
    ///
    /// # Examples
    ///
    /// ```
    /// use mptp_wire::{HeaderKey, HeaderVal, Headers};
    /// use std::alloc::Global;
    ///
    /// let mut headers = Headers::new_in(Global);
    /// headers.set(
    ///     HeaderKey::from_text("x-custom", Global),
    ///     HeaderVal::from_text("value", Global),
    /// );
    /// assert_eq!(
    ///     headers.try_get_str("x-custom").and_then(HeaderVal::as_text),
    ///     Some("value")
    /// );
    /// ```
    pub fn try_get_str(&self, name: &str) -> Option<&HeaderVal<A>> {
        self.map_
            .iter()
            .find_map(|(key, val)| match key.as_u16_or_str() {
                U16OrStr::Str(text) if **text == *name => Option::Some(val),
                _ => Option::None,
            })
    }

    /// 遍历全部条目。
    pub fn iter(&self) -> impl Iterator<Item = (&HeaderKey<A>, &HeaderVal<A>)> + '_ {
        self.map_.iter()
    }

    /// 只遍历数字键，并还原成本端的 [`StdHeaderKey`]。
    pub fn iter_std(&self) -> impl Iterator<Item = (StdHeaderKey, &HeaderVal<A>)> + '_ {
        self.map_
            .iter()
            .filter_map(|(key, val)| match key.as_u16_or_str() {
                U16OrStr::U16(code) => Option::Some((StdHeaderKey::new(*code), val)),
                U16OrStr::Str(_) => Option::None,
            })
    }

    /// `Body_Size` 头声明的长度；只有数字形态才是长度声明。
    pub fn body_size(&self) -> Option<usize> {
        self.try_get_val(StdHeaderKey::Body_Size)?
            .as_num()
            .map(usize::from)
    }

    /// `Data_Type_Id` 头声明的类型标识。
    pub fn data_type_id(&self) -> Option<u64> {
        self.try_get_val(StdHeaderKey::Data_Type_Id)?.as_u64()
    }

    /// 是否声明了 `Body_Transfer: Chunked`。
    ///
    /// 与 `abs_mptp` 的默认 [`body_info`](abs_mptp::messaging::TrMsgPrefix::body_info) 同一个
    /// 判据：只有数字 `0x20` 算分块；对象形态不是分块声明。
    pub fn is_chunked(&self) -> bool {
        let Option::Some(val) = self.try_get_val(StdHeaderKey::Body_Transfer) else {
            return false;
        };
        val.as_num()
            .map(StdHeaderVal::from)
            .is_some_and(|code| code == StdHeaderVal::Body_Transfer_Chunked)
    }
}

impl<A: AllocatorClone> TrHeaders for Headers<A> {
    type Key = HeaderKey<A>;

    type Val = HeaderVal<A>;

    type Entry = HeaderEntry<A>;

    fn try_get_std_header(&self, key: StdHeaderKey) -> Option<&Self::Val> {
        self.try_get_val(key)
    }

    fn try_get_header<K>(&self, key: K) -> Option<&Self::Val>
    where
        K: Borrow<Self::Key>,
    {
        self.map_.get(key.borrow())
    }
}

impl<A: AllocatorClone> TrHeadersMut for Headers<A> {
    fn try_add_header<K>(
        &mut self,
        key: K,
        factory: impl FnOnce(K) -> Self::Val,
    ) -> Result<Self::Entry, K>
    where
        K: Borrow<Self::Key>,
    {
        let key_ = key.borrow().clone();
        if self.map_.contains_key(&key_) {
            return Result::Err(key);
        }
        let val_ = factory(key);
        self.map_.insert(key_.clone(), val_.clone());
        Result::Ok(HeaderEntry::from_kv(key_, val_))
    }

    fn add_or_set_header<K, V>(&mut self, key: K, val: V) -> Option<(Self::Key, Self::Val)>
    where
        K: Into<Self::Key>,
        V: Into<Self::Val>,
    {
        let key_ = key.into();
        self.map_
            .insert(key_.clone(), val.into())
            .map(|old| (key_, old))
    }

    fn remove_header<K>(&mut self, key: K) -> Option<(Self::Key, Self::Val)>
    where
        K: Borrow<Self::Key>,
    {
        self.map_.remove_entry(key.borrow())
    }
}

impl<A: AllocatorClone> TrEncodable for Headers<A> {
    type EncodeAsync<'a, E>
        = EncodeHeadersAsync<'a, 'a, A, E>
    where
        Self: 'a,
        E: TrEncoder + 'a,
        E::Ok: 'a,
        E::Error: 'a;

    fn encode_async<'a, E>(&'a self, encoder: E) -> Self::EncodeAsync<'a, E>
    where
        Self: 'a,
        E: TrEncoder + 'a,
        E::Ok: 'a,
        E::Error: 'a,
    {
        EncodeHeadersAsync::new(self, encoder)
    }
}

/// [`Headers`] 编码的 step 函数：键交给 [`HeaderKey`]，值交给 [`HeaderVal`]。
#[gen_may_cancel_future(EncodeHeaders, pub, new(pub(crate)))]
async fn encode_headers_async_<'a, A, E, C>(
    headers: &'a Headers<A>,
    encoder: E,
    cancel: C,
) -> Result<E::Ok, E::Error>
where
    A: AllocatorClone + 'a,
    E: TrEncoder + 'a,
    E::Ok: 'a,
    E::Error: 'a,
    C: TrCancellationToken,
{
    let mut map = encoder
        .encode_map(Option::Some(headers.map_.len()))
        .may_cancel_with(cancel.child_token())
        .await?;
    for (key, val) in headers.map_.iter() {
        map.encode_key(key)
            .may_cancel_with(cancel.child_token())
            .await?;
        map.encode_value(val)
            .may_cancel_with(cancel.child_token())
            .await?;
    }
    map.end().may_cancel_with(cancel).await
}

/// [`Headers`] 的访问者：遍历 MessagePack 映射，键交给 [`HeaderKey`]，值交给 [`HeaderVal`]。
struct HeadersVisitor<A: Allocator> {
    alloc_: A,
}

impl<'alloc, Alloc, A> Visitor<'alloc, Alloc> for HeadersVisitor<A>
where
    Alloc: TrArena<'alloc> + 'alloc,
    A: AllocatorClone + TrAllocSource<'alloc, Alloc> + 'alloc,
{
    type Value = Headers<A>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map with numeric or string header keys")
    }

    fn visit_map<'a, M>(
        self,
        map: M,
    ) -> impl TrMayCancel<'a, MayCancelOutput = Result<Self::Value, M::Error>>
    where
        'alloc: 'a,
        Self: 'a,
        Self::Value: 'a,
        M: MapAccess<'alloc, Alloc> + 'a,
        M::Error: 'a,
    {
        DecodeHeadersMapAsync::new(map, self.alloc_)
    }
}

/// [`Headers`] 解码的 step 函数：读出整张映射，再交给 [`Headers`]。
#[gen_may_cancel_future(DecodeHeadersMap, pub(crate), new(pub(crate)))]
async fn decode_headers_map_async_<'alloc, 'a, Alloc, A, M, C>(
    mut map: M,
    alloc: A,
    cancel: C,
) -> Result<Headers<A>, M::Error>
where
    'alloc: 'a,
    Alloc: TrArena<'alloc> + 'alloc,
    A: AllocatorClone + TrAllocSource<'alloc, Alloc> + 'alloc + 'a,
    M: MapAccess<'alloc, Alloc> + 'a,
    M::Error: 'a,
    C: TrCancellationToken,
{
    let mut values = BTreeMap::new_in(alloc.clone());
    while let Option::Some((key, val)) = map
        .next_entry::<HeaderKey<A>, HeaderVal<A>>()
        .may_cancel_with(cancel.child_token())
        .await?
    {
        values.insert(key, val);
    }
    Result::Ok(Headers {
        map_: values,
        alloc_: alloc,
    })
}

impl<'alloc, Alloc, A> TrDecodable<'alloc, Alloc> for Headers<A>
where
    Alloc: TrArena<'alloc> + 'alloc,
    A: AllocatorClone + TrAllocSource<'alloc, Alloc> + 'alloc,
{
    type DecodeAsync<'a, D>
        = DecodeHeadersAsync<'alloc, 'a, 'a, Alloc, A, D>
    where
        'alloc: 'a,
        D: TrDecoder<'alloc, Alloc> + 'a,
        D::Error: 'a,
        Self: 'a;

    fn decode_async<'a, D>(decoder: D) -> Self::DecodeAsync<'a, D>
    where
        'alloc: 'a,
        D: TrDecoder<'alloc, Alloc> + 'a,
        D::Error: 'a,
        Self: 'a,
    {
        let alloc = A::alloc_from(decoder.allocator());
        DecodeHeadersAsync::new(decoder, alloc)
    }
}

/// [`Headers`] 解码的 step 函数：交给 `decode_map`，由 [`HeadersVisitor`] 遍历。
#[gen_may_cancel_future(DecodeHeaders, pub, new(pub(crate)))]
async fn decode_headers_async_<'alloc, 'a, Alloc, A, D, C>(
    decoder: D,
    alloc: A,
    cancel: C,
) -> Result<Headers<A>, D::Error>
where
    'alloc: 'a,
    Alloc: TrArena<'alloc> + 'alloc,
    A: AllocatorClone + TrAllocSource<'alloc, Alloc> + 'alloc + 'a,
    D: TrDecoder<'alloc, Alloc> + 'a,
    D::Error: 'a,
    C: TrCancellationToken,
{
    decoder
        .decode_map(HeadersVisitor { alloc_: alloc })
        .may_cancel_with(cancel)
        .await
}

#[cfg(test)]
mod tests_ {
    //! 头表的纯本地点判定：取值、增删与两个 `abs_mptp` 契约。
    //!
    //! Local tests for the header map: accessors, mutation and the two `abs_mptp`
    //! contracts.

    use alloc::alloc::Global;

    use super::*;

    /// 造一个标准数字键。
    fn std_key_(key: StdHeaderKey) -> HeaderKey<Global> {
        HeaderKey::from_num(u16::from(key))
    }

    /// 测试标准头访问器把数字与体声明各归各位。
    /// Test that the standard-header accessors map numeric and body declarations.
    ///
    /// - 手段：写入 `Body_Size: 12`、`Body_Type: 1`，分别调用 `body_size` /
    ///   `try_get_val` / `is_chunked`。
    /// - 判断：长度是 12，`Body_Type` 是数字 1，且没有分块声明。
    ///
    /// - Means: store `Body_Size: 12` and `Body_Type: 1`, then call `body_size` /
    ///   `try_get_val` / `is_chunked`.
    /// - Verdict: the size is 12, `Body_Type` is numeric 1, and there is no chunked
    ///   declaration.
    #[test]
    fn header_accessors_map_values_() {
        let mut headers = Headers::new_in(Global);
        headers.set_num(StdHeaderKey::Body_Size, 12);
        headers.set_num(StdHeaderKey::Body_Type, 1u16);

        assert_eq!(headers.body_size(), Option::Some(12usize));
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Body_Type),
            Option::Some(&HeaderVal::from_u16(1u16))
        );
        assert!(!headers.is_chunked());
    }

    /// 测试分块声明与长度声明可分别读出。
    /// Test that the chunked and sized declarations are independent.
    ///
    /// - 手段：写数字 `0x20` 的 `Body_Transfer`，再写一张同时带 `Body_Size` 的表。
    /// - 判断：分块表 `is_chunked` 为真且 `body_size` 为 `None`；同时带长度时两者都成立。
    ///
    /// - Means: store numeric `0x20` for `Body_Transfer`, then a map that also carries
    ///   `Body_Size`.
    /// - Verdict: the chunked map reports chunked with no size; adding a size keeps both
    ///   declarations readable.
    #[test]
    fn chunked_and_sized_are_independent_() {
        let mut chunked = Headers::new_in(Global);
        chunked.set_num(
            StdHeaderKey::Body_Transfer,
            StdHeaderVal::Body_Transfer_Chunked.into_inner(),
        );
        assert!(chunked.is_chunked());
        assert_eq!(chunked.body_size(), Option::None);

        let mut both = chunked.realloc_in(Global);
        both.set_num(StdHeaderKey::Body_Size, 8);
        assert!(both.is_chunked());
        assert_eq!(both.body_size(), Option::Some(8usize));
    }

    /// 测试自定义数字键与标准键共存，且删除返回旧值。
    /// Test that custom numeric keys coexist with standard keys and removal returns the old
    /// value.
    ///
    /// - 手段：用 `StdHeaderKey::new(0x01)` 写一条自定义头，再删除它。
    /// - 判断：`try_get_val` 读得到，删除返回原值，表随之为空。
    ///
    /// - Means: write a custom header under `StdHeaderKey::new(0x01)` and remove it.
    /// - Verdict: the lookup finds it, removal hands the old value back, and the map is empty
    ///   afterwards.
    #[test]
    fn custom_numeric_key_roundtrips_() {
        let key = StdHeaderKey::new(0x01);
        let mut headers = Headers::new_in(Global);
        headers.set_num(key, 0x1234u16);

        assert_eq!(
            headers.try_get_val(key),
            Option::Some(&HeaderVal::from_u16(0x1234u16))
        );
        assert_eq!(
            headers.remove(key),
            Option::Some(HeaderVal::from_u16(0x1234u16))
        );
        assert!(headers.is_empty());
    }

    /// 测试字符串键可写入、读取、遍历与删除。
    /// Test that a string key can be written, read, iterated and removed.
    ///
    /// - 手段：用 `HeaderKey::from_text` 写一条自定义头，分别调用 `try_get` / `iter` /
    ///   `remove_key`。
    /// - 判断：读到的值一致，遍历只看到这一条，删除后表为空。
    ///
    /// - Means: write a custom header through `HeaderKey::from_text`, then call `try_get` /
    ///   `iter` / `remove_key`.
    /// - Verdict: the value matches, iteration sees exactly that entry, and the map is empty
    ///   after removal.
    #[test]
    fn string_key_roundtrips_() {
        let key = HeaderKey::from_text("x-custom", Global);
        let mut headers = Headers::new_in(Global);
        headers.set(key.clone(), HeaderVal::from_u16(7u16));

        assert_eq!(
            headers.try_get(&key),
            Option::Some(&HeaderVal::from_u16(7u16))
        );
        assert_eq!(headers.len(), 1usize);
        assert_eq!(headers.iter().count(), 1usize);
        assert_eq!(headers.iter_std().count(), 0usize);
        assert_eq!(
            headers.remove_key(&key),
            Option::Some(HeaderVal::from_u16(7u16))
        );
        assert!(headers.is_empty());
    }

    /// 测试整张头表可以跨 allocator 复制，数字与对象值都保留。
    /// Test that a whole header map can be copied across allocators, keeping numeric and
    /// object values.
    ///
    /// - 手段：在 `Global` 上写一个数字头与一个对象头，再 `realloc_in(&Global)` 到 `&Global`。
    /// - 判断：目标表的 `body_size`、对象头的 `type_id` 与载荷都与源表一致。
    ///
    /// - Means: write a numeric and an object header on `Global`, then call
    ///   `realloc_in(&Global)` to copy them onto `&Global`.
    /// - Verdict: the target map's `body_size`, object `type_id` and payload match the
    ///   source.
    #[test]
    fn headers_realloc_in_copies_entries_() {
        let mut source = Headers::new_in(Global);
        source.set_num(StdHeaderKey::Body_Size, 12u16);
        source.set(
            HeaderKey::from_text("x-custom", Global),
            HeaderVal::from_bytes(0x1234, b"payload", Global),
        );

        let other = Global;
        let copied: Headers<&Global> = source.realloc_in(&other);

        assert_eq!(copied.body_size(), Option::Some(12usize));
        let value = copied
            .try_get(HeaderKey::from_text("x-custom", &other))
            .expect("自定义头应当被复制");
        assert_eq!(value.type_id(), Option::Some(0x1234));
        assert_eq!(value.data(), Option::Some(&b"payload"[..]));
    }

    /// 测试对象形态的头值保留 `type_id` 与字节流。
    /// Test that an object header value keeps its `type_id` and byte stream.
    ///
    /// - 手段：用 `HeaderVal::from_bytes` 写入 `type_id = 0x1234` 与 `b"msgpack"`，再读回。
    /// - 判断：`as_num` 为 `None`，`type_id` 与 `data` 与写入值一致。
    ///
    /// - Means: store `type_id = 0x1234` with `b"msgpack"` through `HeaderVal::from_bytes`,
    ///   then read it back.
    /// - Verdict: `as_num` is `None`, while `type_id` and `data` match the inputs.
    #[test]
    fn obj_value_roundtrips_() {
        let mut headers = Headers::new_in(Global);
        headers.set(
            HeaderKey::from(StdHeaderKey::Cookie),
            HeaderVal::from_bytes(0x1234, b"msgpack", Global),
        );

        let value = headers
            .try_get_val(StdHeaderKey::Cookie)
            .expect("对象头应当存在");
        assert_eq!(value.as_num(), Option::None);
        assert_eq!(value.type_id(), Option::Some(0x1234));
        assert_eq!(value.data(), Option::Some(&b"msgpack"[..]));
    }

    /// 测试 `TrHeaders` 的按键查询与全量遍历都成立。
    /// Test that `TrHeaders` lookups and full iteration both work.
    ///
    /// - 手段：写入一个数字头与一个对象头，先 `try_get_header`，再用 `iter` 遍历。
    /// - 判断：两次查询命中写入的值；遍历得到两条，且每条对键与值都能 `Borrow`。
    ///
    /// - Means: store one numeric and one object header, look them up through
    ///   `try_get_header`, then walk everything through `iter`.
    /// - Verdict: both lookups hit, the walk yields two entries, and each entry borrows as
    ///   both key and value.
    #[test]
    fn tr_headers_answers_lookups_and_entries_() {
        let mut headers = Headers::new_in(Global);
        headers.set_num(StdHeaderKey::Body_Type, 1u16);
        headers.set(
            HeaderKey::from(StdHeaderKey::Cookie),
            HeaderVal::from_bytes(0xabc, b"v", Global),
        );

        assert_eq!(
            headers.try_get_header(std_key_(StdHeaderKey::Body_Type)),
            Option::Some(&HeaderVal::from_u16(1u16))
        );

        let all: Vec<&HeaderVal<Global>> = headers.iter().map(|(_, val)| val).collect();
        assert_eq!(all.len(), 2usize);
        for borrowed_val in all {
            assert!(borrowed_val.as_num().is_some() || borrowed_val.type_id().is_some());
        }
        for (borrowed_key, _) in headers.iter() {
            assert!(matches!(
                borrowed_key.as_u16_or_str(),
                U16OrStr::U16(code)
                    if *code == u16::from(StdHeaderKey::Body_Type)
                        || *code == u16::from(StdHeaderKey::Cookie)
            ));
        }
    }

    /// 测试 `TrHeadersMut` 在空表与非空表上的回报符合契约。
    /// Test that `TrHeadersMut` reports what the contract says on empty and filled maps.
    ///
    /// - 手段：在空表上 `try_add_header`、`remove_header`、`add_or_set_header`；再在已有键上
    ///   重复添加一次。
    /// - 判断：空表的添加成功、删除与覆盖式加都返回 `None`；重复添加返回 `Err` 并交回冲突
    ///   键，且表长不变。
    ///
    /// - Means: call `try_add_header`, `remove_header` and `add_or_set_header` on an empty
    ///   map, then try to add an existing key again.
    /// - Verdict: the first add succeeds, removal and upsert report `None`, and the duplicate
    ///   add returns `Err` with the conflicting key while the length stays put.
    #[test]
    fn tr_headers_mut_reports_contract_() {
        let accept = std_key_(StdHeaderKey::Accept);

        let mut headers = Headers::new_in(Global);
        let added = headers.try_add_header(accept.clone(), |_| HeaderVal::from_u16(1));
        assert!(added.is_ok(), "空表上添加应当成功");

        let mut empty = Headers::new_in(Global);
        assert_eq!(empty.remove_header(accept.clone()), Option::None);

        let mut empty = Headers::new_in(Global);
        assert_eq!(
            empty.add_or_set_header(accept.clone(), HeaderVal::from_u16(2)),
            Option::None
        );

        let mut non_empty = Headers::new_in(Global);
        non_empty.set_num(StdHeaderKey::Accept, 1);
        let duplicate = non_empty.try_add_header(accept.clone(), |_| HeaderVal::from_u16(2));
        assert!(
            matches!(duplicate, Result::Err(key) if key == accept),
            "已有键上重复添加必须交回冲突键"
        );
        assert_eq!(non_empty.len(), 1usize);
    }
}
