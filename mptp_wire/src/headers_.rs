//! MPTP 头表：标准键值、可变契约与 MessagePack 表示。
//!
//! 头表是前缀里**唯一的开放部分**：方法与状态是固定取值，`location` 是一段文本，而头表允许
//! 两端在标准键之外携带自定义键。本模块把这张表实现成一个便宜的句柄
//! （`BTreeMap<HeaderKey<A>, HeaderVal<A>, A>`），map 自身与每个键 / 值都由 `A` 分配；
//! `A` 是调用方选择的 [`Allocator`]。
//!
//! # 键与值
//!
//! 键仍然是「数字或字符串」：[`HeaderKey`] 是 [`U16OrStr`] 的别名，数字形态是协议
//! 标准键值（`u16`），字符串形态是 `abs_str::String<A>`。值改用 [`HeaderVal`]，它只有
//! 两种形态：
//!
//! - [`HeaderVal::from_u16`]：简单标准头值（`Body_Size`、`Body_Transfer`……）；
//! - [`HeaderVal::from_obj`]：复杂值，承载 `abs_mptp::spec::ObjEnvelope` 的
//!   MessagePack 字节流与逻辑类型 `type_id`。
//!
//! 键与值的字符串 / 字节容器都由 `A` 分配；类型自身只要求 `A: Allocator`，克隆与解码
//! 另需 `A: Clone`。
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

use alloc::{alloc::Global, collections::BTreeMap, vec::Vec};
use core::{
    alloc::{Allocator, AllocatorClone},
    borrow::Borrow,
    fmt,
};

use abs_denco::{
    TrDecode,
    de::{TrBorrowingDecodeMachine, TrBorrowingDecoder},
    en::{EncodeMachineStatus, TrEncodeMachine, TrEncoder},
    message::DecodeCtx,
};
use abs_mptp::spec::{
    StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut, TrNumOrObj, TrNumOrStr, TrTypedEnvelope,
};
use abs_str::String;
use denco_macro::{Decode, Encode};

use super::num_or_str_::U16OrStr;
use crate::x_deps::{
    abs_buff::{TrBuffRead, TrBuffWrite},
    abs_cancel::TrCancellationToken,
};
use crate::{
    error_::MessagingError,
    io_::{
        decode_value_async_, decode_value_with_prefix_async_, encode_value_async_, format_config_,
        read_byte_async_, write_all_async_,
    },
};

/// 一个头键：数字形态是协议标准键，字符串形态由 [`Allocator`] 分配。
///
/// 它等价于 [`U16OrStr<abs_str::String<A>>`]；保留这个名字是为了让 [`HeaderEntry`] 的键字段有强类型，
/// 并保持原有调用点可读。
///
/// A header key: a numeric protocol key or a string allocated by `A`. It is the same type
/// as [`U16OrStr<abs_str::String<A>>`].
pub type HeaderKey<A> = U16OrStr<String<A>>;

/// 文本头值的逻辑类型标识：与 `str` / `String` 的 denco 结构化指纹一致。
///
/// 文本仍写成 `Obj`，载荷是 **MessagePack string**（不是裸 UTF-8）；这样 `Allow`、
/// `Accept` 这类标准文本头仍然可以往返，同时保持「值是 Num 或带 type_id 的 MessagePack
/// 字节流」这一条协议形状。
pub const K_TEXT_HEADER_TYPE_ID: u32 = <str as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;

pub enum HeaderVal<A = Global>
where
    A: Allocator,
{
    /// 数字形态。
    Num(u16),

    /// 对象形态：逻辑类型 + 已由 `A` 分配的 MessagePack 字节流。
    Obj(ObjEnvelope<A>),
}

impl<A: Allocator> HeaderVal<A> {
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
        HeaderVal::<A>::Num(num)
    }

    /// [`HeaderVal::from_u16`] 的兼容别名。
    ///
    /// Compatibility alias for [`HeaderVal::from_u16`].
    pub const fn from_num(num: u16) -> Self {
        HeaderVal::<A>::Num(num)
    }

    /// 由 `type_id` 与**已分配**的 MessagePack 字节流构造对象形态。
    ///
    /// Build the object form from a logical `type_id` and an already allocated MessagePack
    /// byte stream.
    pub const fn from_obj(type_id: u32, data: Vec<u8, A>) -> Self {
        HeaderVal::Obj(ObjEnvelope::new(type_id, data))
    }

    /// 把一段字节复制进 `alloc` 后构造对象形态。
    ///
    /// Copy `bytes` into `alloc` and build the object form.
    pub fn from_bytes(type_id: u32, bytes: &[u8], alloc: A) -> Self {
        let mut data = Vec::with_capacity_in(bytes.len(), alloc);
        data.extend_from_slice(bytes);
        HeaderVal::from_obj(type_id, data)
    }

    /// 把一个文本头编码成 MessagePack string 后构造对象形态。
    ///
    /// 文本头的逻辑类型是 `str`，载荷是 **MessagePack string**（不是裸 UTF-8），
    /// 这样标准文本头仍然可以和任意 `type_id` 的对象形态共用同一条 wire 形状。
    ///
    /// Encode a textual header as a MessagePack string inside the object form.
    pub fn from_text(text: &str, alloc: A) -> Self {
        let data = encode_mp_str_in_(text, alloc);
        HeaderVal::from_obj(K_TEXT_HEADER_TYPE_ID, data)
    }

    /// 数字形态的取值；对象形态返回 `None`。
    ///
    /// The numeric value, or `None` for the object form.
    pub const fn as_num(&self) -> Option<u16> {
        match self {
            HeaderVal::Num(num) => Option::Some(*num),
            _ => Option::None,
        }
    }

    /// 对象形态的借用；数字形态返回 `None`。
    ///
    /// Borrow the object form, or `None` for a numeric value.
    pub fn as_obj(&self) -> Option<&ObjEnvelope<A>> {
        match self {
            HeaderVal::Obj(obj) => Option::Some(obj),
            _ => Option::None,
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

    /// 文本头值：`type_id` 是 `str` 指纹时，把载荷按 MessagePack `str` 零拷贝解出。
    ///
    /// 数字形态、类型不是 `str` 的对象、或载荷不是合法的单条 MessagePack `str`
    /// 时返回 `None`。载荷在这里是稳定的自有字节，因此可以安全地借用。
    ///
    /// The textual value, decoded zero-copy when the payload is a MessagePack `str`
    /// carrying the `str` type id. Returns `None` for numbers and non-text objects.
    pub fn as_text(&self) -> Option<&str> {
        let obj = self.as_obj()?;
        if obj.type_id() != K_TEXT_HEADER_TYPE_ID {
            return Option::None;
        }
        let data = obj.data();
        let mut decoder = mp_denco::de::BorrowingStrDecoder::new();
        let status = {
            let mut machine = decoder.machine();
            machine.feed(data).ok()?
        };
        if status.total_consumed() != Option::Some(data.len()) {
            return Option::None;
        }
        decoder.try_into_output().ok()
    }

    /// 把头值读成 `u64`：数字形态直接拓宽；文本形态接受十进制或 `0x` 十六进制。
    ///
    /// `Data_Type_Id` 这类标准头在线上写成 `0x` 十六进制文本，因此这里不能只看
    /// [`Self::as_num`]。文本不是合法整数、或对象载荷不是文本时返回 `None`。
    ///
    /// Read the header value as `u64`: numbers widen directly, textual values accept
    /// decimal or `0x` hexadecimal.
    pub fn as_u64(&self) -> Option<u64> {
        if let Option::Some(num) = self.as_num() {
            return Option::Some(u64::from(num));
        }
        let text = self.as_text()?;
        let text = text.trim();
        match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            Option::Some(hex) => u64::from_str_radix(hex, 16).ok(),
            Option::None => text.parse::<u64>().ok(),
        }
    }

    /// 把整条头值复制到另一个 allocator。
    ///
    /// Copy this header value onto another allocator; object payloads are re-allocated.
    pub fn realloc_in<B: Allocator>(&self, alloc: B) -> HeaderVal<B> {
        match self {
            HeaderVal::Num(num) => HeaderVal::Num(*num),
            HeaderVal::Obj(obj) => HeaderVal::from_bytes(obj.type_id(), obj.data(), alloc),
        }
    }
}

impl<A: Allocator> fmt::Debug for HeaderVal<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeaderVal::Num(num) => formatter.debug_tuple("Num").field(num).finish(),
            HeaderVal::Obj(obj) => formatter
                .debug_struct("Obj")
                .field("type_id", &obj.type_id())
                .field("data", &obj.data())
                .finish(),
        }
    }
}

impl<A: Allocator> PartialEq for HeaderVal<A> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (HeaderVal::Num(left), HeaderVal::Num(right)) => left == right,
            (HeaderVal::Obj(left), HeaderVal::Obj(right)) => {
                left.type_id() == right.type_id() && left.data() == right.data()
            }
            _ => false,
        }
    }
}

impl<A: Allocator> Eq for HeaderVal<A> {}

impl<A: Allocator> PartialOrd for HeaderVal<A> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Option::Some(self.cmp(other))
    }
}

impl<A: Allocator> Ord for HeaderVal<A> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        match (self, other) {
            (HeaderVal::Num(left), HeaderVal::Num(right)) => left.cmp(right),
            (HeaderVal::Num(_), HeaderVal::Obj(_)) => core::cmp::Ordering::Less,
            (HeaderVal::Obj(_), HeaderVal::Num(_)) => core::cmp::Ordering::Greater,
            (HeaderVal::Obj(left), HeaderVal::Obj(right)) => left
                .type_id()
                .cmp(&right.type_id())
                .then_with(|| left.data().cmp(right.data())),
        }
    }
}

impl<A: Allocator + Clone> Clone for HeaderVal<A> {
    fn clone(&self) -> Self {
        match self {
            HeaderVal::Num(num) => HeaderVal::Num(*num),
            HeaderVal::Obj(obj) => HeaderVal::Obj(obj.clone()),
        }
    }
}

impl<A: Allocator> From<StdHeaderVal> for HeaderVal<A> {
    fn from(value: StdHeaderVal) -> Self {
        HeaderVal::from_std_header_val(value)
    }
}

impl<A: Allocator> TrNumOrObj for HeaderVal<A> {
    type NumType = u16;
    type ObjType = ObjEnvelope<A>;

    fn try_as_num(&self) -> Result<&Self::NumType, &Self::ObjType> {
        match self {
            HeaderVal::Num(num) => Result::Ok(num),
            HeaderVal::Obj(obj) => Result::Err(obj),
        }
    }

    fn try_as_obj(&self) -> Result<&Self::ObjType, &Self::NumType> {
        match self {
            HeaderVal::Obj(obj) => Result::Ok(obj),
            HeaderVal::Num(num) => Result::Err(num),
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

/// 头表里的一条：**同时**能借成键与值。
#[derive(Debug, PartialEq, Eq)]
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
}

impl<A> fmt::Debug for Headers<A>
where
    A: AllocatorClone,
    HeaderKey<A>: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.map_.iter()).finish()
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
            map_: BTreeMap::new_in(alloc),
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
            out.set(key.realloc_in(alloc.clone()), val.realloc_in(alloc.clone()));
        }
        out
    }

    /// 按标准键写一个文本值（覆盖已有值）；文本写成带 `str` 类型标识的 MessagePack 载荷。
    ///
    /// Write a textual value; the payload is a MessagePack string tagged with the `str`
    /// type fingerprint.
    pub fn set_text(&mut self, key: StdHeaderKey, text: impl AsRef<str>) {
        let alloc = self.map_.allocator().clone();
        self.set(key, HeaderVal::from_text(text.as_ref(), alloc));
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
    pub fn set_text_named(&mut self, name: &str, text: impl AsRef<str>) {
        let alloc = self.map_.allocator().clone();
        self.set(
            HeaderKey::from_text(name, alloc.clone()),
            HeaderVal::from_text(text.as_ref(), alloc),
        );
    }

    /// 按标准键写一个数字值（覆盖已有值）。
    pub fn set_num(&mut self, key: StdHeaderKey, num: u16) {
        self.set(HeaderKey::from(key), HeaderVal::from_u16(num));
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
        self.map_.remove_entry(key.borrow()).map(|(_, val)| val)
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

/// 可按条目遍历的 MPTP 头表。
///
/// [`TrHeaders`] 只提供按键查询；前缀写侧需要按表顺序写出每个键值，因此在这里补出
/// 条目数与遍历入口。本 crate 已为 [`Headers`] 实现本 trait；自定义头表只要实现
/// `len` / `iter`，就能通过 [`TrRequestPrefixWrite`](crate::TrRequestPrefixWrite) /
/// [`TrResponsePrefixWrite`](crate::TrResponsePrefixWrite) 写出其前缀。
///
/// A header map whose entries can be iterated. [`TrHeaders`] only supports lookup by key;
/// the prefix writer needs to emit every entry in wire order, hence `len` / `iter`.
///
/// # Examples
///
/// ```
/// use std::alloc::Global;
///
/// use mptp_wire::{
///     Headers, TrHeadersIter,
///     x_deps::abs_mptp::spec::StdHeaderKey,
/// };
///
/// let mut headers = Headers::<Global>::new_in(Global);
/// headers.set_num(StdHeaderKey::Body_Size, 7u16);
/// assert_eq!(<Headers<Global> as TrHeadersIter>::len(&headers), 1usize);
/// assert_eq!(<Headers<Global> as TrHeadersIter>::iter(&headers).count(), 1usize);
/// ```
pub trait TrHeadersIter: TrHeaders
where
    Self::Key: TrNumOrStr<NumType: Copy>,
    Self::Val: TrNumOrObj<NumType: Copy>,
{
    /// 条目数（线上 map 头的 entry 数）。
    ///
    /// The number of entries (the wire map header's entry count).
    fn len(&self) -> usize;

    /// 按条目借出键与值。
    ///
    /// Borrow every key/value pair in iteration order.
    fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)>;

    /// 头表是否为空（默认按 `len` 判断）。
    ///
    /// Whether the header map is empty (defaults to `len == 0`).
    fn is_empty(&self) -> bool {
        self.len() == 0usize
    }
}

impl<A: AllocatorClone> TrHeadersIter for Headers<A> {
    fn len(&self) -> usize {
        self.len()
    }

    fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)> {
        self.iter()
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

//== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ====
// ObjEnvelope
//== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ==== ====

/// 一个带逻辑类型标识的 MessagePack 字节流。
///
/// 它是头值 `Num | Obj` 的对象形态载荷，只保存 `type_id` 与已由 `A` 分配的原始
/// 字节；MessagePack 的解释由拿到它的上层（知道 `type_id` 对应哪个 Rust 类型
/// 的一方）完成。
///
/// # Examples
///
/// ```
/// use mptp_wire::ObjEnvelope;
/// use std::alloc::Global;
///
/// let envelope: ObjEnvelope<Global> = ObjEnvelope::new(9, std::vec::Vec::new());
/// assert_eq!(envelope.type_id(), 9);
/// assert!(envelope.data().is_empty());
/// ```
///
/// A MessagePack byte stream tagged with a logical type identifier.
#[derive(Clone, Debug, Encode, Decode)]
pub struct ObjEnvelope<A>
where
    A: Allocator,
{
    /// 逻辑类型的 `u32` 指纹（`abs_denco` 的 `TrHasTypeId` 生成）。
    type_: u32,

    /// MessagePack 编码后的字节流。
    data_: Vec<u8, A>,
}

impl<A> ObjEnvelope<A>
where
    A: Allocator,
{
    /// 由 `type_id` 与 MessagePack 字节流构造。
    ///
    /// Build an envelope from a logical `type_id` and a MessagePack byte stream.
    pub const fn new(type_id: u32, data: Vec<u8, A>) -> Self {
        ObjEnvelope {
            type_: type_id,
            data_: data,
        }
    }

    pub const fn type_id(&self) -> u32 {
        self.type_
    }

    pub const fn data(&self) -> &[u8] {
        self.data_.as_slice()
    }

    /// 拆出 `type_id` 与字节流存储。
    ///
    /// Split the envelope into its logical `type_id` and byte-stream storage.
    pub fn into_parts(self) -> (u32, Vec<u8, A>) {
        (self.type_, self.data_)
    }
}

impl<A> TrTypedEnvelope for ObjEnvelope<A>
where
    A: Allocator,
{
    fn type_id(&self) -> u32 {
        ObjEnvelope::type_id(self)
    }

    fn data(&self) -> &[u8] {
        ObjEnvelope::data(self)
    }
}

/// 把一段文本编码成 MessagePack `str`，写进一个新的 `A` 分配的 `Vec`。
///
/// 长度头最多 5 字节（`str32`），因此一次性按 `text.len() + 5` 预留即可；这里
/// 直接把 `mp_denco` 的 [`StrEncoder`](mp_denco::en::StrEncoder) 状态机喂满一个
/// 内存缓冲，不涉及任何 IO。
fn encode_mp_str_in_<A>(text: &str, alloc: A) -> Vec<u8, A>
where
    A: Allocator,
{
    let capacity = text.len().saturating_add(5usize);
    let mut buffer = Vec::with_capacity_in(capacity, alloc);
    buffer.resize(capacity, 0u8);
    let mut encoder = mp_denco::en::StrEncoder::new(text);
    let mut filled = 0usize;
    let mut machine = encoder.machine();
    loop {
        match machine.feed(&mut buffer[filled..]) {
            Result::Ok(EncodeMachineStatus::Success { written, .. }) => {
                filled += written;
                break;
            }
            Result::Ok(EncodeMachineStatus::Progress { written, .. }) => {
                filled += written;
                if filled >= buffer.len() {
                    break;
                }
            }
            Result::Err(_) => break,
        }
    }
    buffer.truncate(filled);
    buffer
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// MessagePack 帧标记、叶子状态机与产品机驱动
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// MessagePack 的 `nil`。
pub(crate) const K_MP_NIL: u8 = 0xc0;
/// fixmap 的首字节范围起点。
const K_MP_FIXMAP_BASE: u8 = 0x80;
/// fixmap 的首字节范围终点（低 4 位是 entry 数）。
const K_MP_FIXMAP_MAX: u8 = 0x8f;
/// map16 的首字节（后跟 2 字节大端 entry 数）。
const K_MP_MAP16: u8 = 0xde;
/// map32 的首字节（后跟 4 字节大端 entry 数）。
const K_MP_MAP32: u8 = 0xdf;
/// `[type_id(u32), bin]` 的定长两元素数组：fixarray(2)。
const K_MP_FIXARRAY2: u8 = 0x92;

/// 该首字节是否开启一个 MessagePack 整数。
const fn is_uint_tag_(tag: u8) -> bool {
    matches!(tag, 0x00..=0x7f | 0xcc..=0xcf)
}

/// 把一个 length-prefixed map 头写进 `tx`。
async fn write_map_header_async_<W, K>(
    tx: &mut W,
    count: usize,
    cancel: K,
) -> Result<(), MessagingError>
where
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    if count <= 15usize {
        let head = [K_MP_FIXMAP_BASE | (count as u8)];
        return write_all_async_(tx, &head, cancel).await;
    }
    if count <= u16::MAX as usize {
        let head = (count as u16).to_be_bytes();
        return write_all_async_(tx, &[K_MP_MAP16, head[0usize], head[1usize]], cancel).await;
    }
    let head = u32::try_from(count)
        .map_err(|_| MessagingError::Contract)?
        .to_be_bytes();
    write_all_async_(
        tx,
        &[
            K_MP_MAP32,
            head[0usize],
            head[1usize],
            head[2usize],
            head[3usize],
        ],
        cancel,
    )
    .await
}

/// 从已经读掉的首字节继续读出 map 的 entry 数。
async fn read_map_len_async_<R, K>(
    rx: &mut R,
    first: u8,
    cancel: K,
) -> Result<usize, MessagingError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    match first {
        K_MP_FIXMAP_BASE..=K_MP_FIXMAP_MAX => Result::Ok((first & 0x0f) as usize),
        K_MP_MAP16 => {
            let mut head = [0u8; 2usize];
            crate::limited::read_exact_into_async_(rx, &mut head, cancel).await?;
            Result::Ok(u16::from_be_bytes(head) as usize)
        }
        K_MP_MAP32 => {
            let mut head = [0u8; 4usize];
            crate::limited::read_exact_into_async_(rx, &mut head, cancel).await?;
            Result::Ok(u32::from_be_bytes(head) as usize)
        }
        other => Result::Err(MessagingError::BadTag { tag: other }),
    }
}

/// 写出一张非空头表的 map 帧与全部条目。
///
/// `nil` 帧化由前缀写侧决定。键 / 值完全通过 [`TrHeadersIter`] 与 `abs_mptp` 的
/// `TrNumOrStr` / `TrNumOrObj` 契约取出，因此本函数不依赖 [`Headers`] 这一具体实现：
/// 头键写裸整数或字符串，头值写裸整数或 `[type_id(u32), bin]`，都不写变体 tag。
pub(crate) async fn write_headers_async_<H, W, K>(
    headers: &H,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    H: TrHeadersIter,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    write_map_header_async_(tx, headers.len(), cancel.child_token()).await?;
    for (key, val) in headers.iter() {
        match key.try_as_num() {
            Result::Ok(code) => {
                let code: u16 = u16::from(Into::<StdHeaderKey>::into(*code));
                encode_value_async_(tx, &code, cancel.child_token()).await?;
            }
            Result::Err(text) => {
                encode_value_async_(tx, &text, cancel.child_token()).await?;
            }
        }
        match val.try_as_num() {
            Result::Ok(num) => {
                let code = Into::<StdHeaderVal>::into(*num).into_inner();
                encode_value_async_(tx, &code, cancel.child_token()).await?;
            }
            Result::Err(obj) => {
                write_all_async_(tx, &[K_MP_FIXARRAY2], cancel.child_token()).await?;
                let type_id = obj.type_id();
                encode_value_async_(tx, &type_id, cancel.child_token()).await?;
                let data = obj.data();
                encode_value_async_(tx, &data, cancel.child_token()).await?;
            }
        }
    }
    Result::Ok(())
}

/// 读一张头表；线上是 `nil` 时返回 `None`。
pub(crate) async fn read_headers_async_<A, R, K>(
    rx: &mut R,
    arena: &A,
    cancel: K,
) -> Result<Option<Headers<A>>, MessagingError>
where
    A: AllocatorClone,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let first = read_byte_async_(rx, cancel.child_token()).await?;
    if first == K_MP_NIL {
        return Result::Ok(Option::None);
    }
    let count = read_map_len_async_(rx, first, cancel.child_token()).await?;
    let mut headers = Headers::new_in(arena.clone());
    for _ in 0..count {
        // 头键是叶子级无 tag 联合：token 层按首 tag 收敛到 U16 / STRING，
        // 再交给 `U16OrStr<String<A>>` 的 `TrDecode` 子机。
        let key = decode_value_async_(
            rx,
            <HeaderKey<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                format_config_().message,
                arena.clone(),
            )),
            cancel.child_token(),
        )
        .await?;

        let tag = read_byte_async_(rx, cancel.child_token()).await?;
        let val = if tag == K_MP_FIXARRAY2 {
            let obj = decode_value_with_prefix_async_(
                rx,
                <ObjEnvelope<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                    format_config_().message,
                    arena.clone(),
                )),
                Option::Some(tag),
                cancel.child_token(),
            )
            .await?;
            HeaderVal::Obj(obj)
        } else if is_uint_tag_(tag) {
            HeaderVal::from_u16(
                decode_value_with_prefix_async_(
                    rx,
                    <u16 as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                        format_config_().message,
                        Global,
                    )),
                    Option::Some(tag),
                    cancel.child_token(),
                )
                .await?,
            )
        } else {
            return Result::Err(MessagingError::BadTag { tag });
        };
        headers.set(key, val);
    }
    Result::Ok(Option::Some(headers))
}

#[cfg(test)]
mod tests_ {
    //! 头表的纯本地点判定：取值、增删与两个 `abs_mptp` 契约。
    //!
    //! Local tests for the header map: accessors, mutation and the two `abs_mptp`
    //! contracts.

    use alloc::{alloc::Global, vec::Vec};

    use super::*;
    use crate::x_deps::{
        abs_buff::{SliceBuffRead, SliceBuffWrite, buffer::TrProducerState},
        abs_cancel::NonCancellableToken,
    };

    /// 立即完成的测试执行器：所有操作都是纯内存的，会一直 `Ready`。
    fn block_on_<TyFut>(future: TyFut) -> TyFut::Output
    where
        TyFut: core::future::Future,
    {
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        let mut future = core::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut cx) {
                core::task::Poll::Ready(output) => return output,
                core::task::Poll::Pending => core::hint::spin_loop(),
            }
        }
    }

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

    /// 测试文本头值可以编码成对象形态并零拷贝解回。
    /// Test that a textual header value round-trips through the object form zero-copy.
    ///
    /// - 手段：用 `HeaderVal::from_text` 构造文本值，再调用 `as_text`。
    /// - 判断：文本内容与输入一致；数字形态与非 `str` 类型都返回 `None`。
    ///
    /// - Means: build a textual value through `HeaderVal::from_text` and call `as_text`.
    /// - Verdict: the text matches; numbers and non-`str` type ids return `None`.
    #[test]
    fn text_header_val_roundtrips_() {
        let val: HeaderVal<Global> = HeaderVal::from_text("text/plain", Global);
        assert_eq!(val.as_text(), Option::Some("text/plain"));
        assert_eq!(HeaderVal::<Global>::from_u16(7u16).as_text(), Option::None);
        assert_eq!(
            HeaderVal::from_bytes(0x1234u32, b"v", Global).as_text(),
            Option::None
        );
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

    /// 只编码头表，返回写出的字节。
    fn encode_headers_(headers: &Headers<Global>) -> Vec<u8> {
        let mut storage = [0u8; 256usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(super::write_headers_async_(
            headers,
            &mut sink,
            NonCancellableToken::new(),
        ))
        .expect("头表编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        storage[..written].to_vec()
    }

    /// 验证 `U16OrStr` 的序列化没有变体 tag：整数键就是 MessagePack 整数，
    /// 字符串键就是 MessagePack 字符串。
    /// Verify `U16OrStr` serializes without a variant tag: numeric keys are plain
    /// MessagePack integers and textual keys are plain MessagePack strings.
    ///
    /// - 目标 / Goal：头键不写 `[tag, value]` / `{tag: value}` 之类的变体包裹。
    ///   / Header keys do not get a `[tag, value]` or `{tag: value}` variant
    ///   wrapper.
    /// - 手段 / Method：分别用 fixint / uint8 / uint16 数字键与空 / 非空字符串键
    ///   编码单 entry 头表，逐字节断言（`0x81` 是头表自己的 fixmap 头，
    ///   紧随其后的就是键本身的 MP tag）。
    ///   / Encode a one-entry header map with fixint / uint8 / uint16 numeric keys
    ///   and empty / non-empty textual keys, asserting bytes (the leading `0x81`
    ///   is the header map's own fixmap header; the next bytes are the key's own
    ///   MP tag).
    /// - 判定 / Criteria：字节序列与预期完全一致；若多写一个变体 tag，断言会失败。
    ///   / The byte sequence matches exactly; an extra variant tag would fail the
    ///   assertion.
    #[test]
    fn u16_or_str_key_serializes_without_tag_() {
        let numeric_cases: [(u16, &[u8]); 3] = [
            // fixint 键 + fixint 值
            (0x05u16, &[0x81, 0x05, 0x07]),
            // uint8 键（0xA1 = StdHeaderKey::Body_Size）
            (0xA1u16, &[0x81, 0xcc, 0xA1, 0x07]),
            // uint16 键
            (0x1234u16, &[0x81, 0xcd, 0x12, 0x34, 0x07]),
        ];
        for (key, expected) in numeric_cases {
            let mut headers = Headers::<Global>::new_in(Global);
            headers.set(U16OrStr::U16(key), HeaderVal::from_u16(7u16));
            assert_eq!(
                encode_headers_(&headers),
                expected,
                "整数键 {key:#06x} 的序列化不应包含变体 tag"
            );
        }

        let text_cases: [(&str, &[u8]); 2] = [
            // 空字符串键：fixstr(0)
            ("", &[0x81, 0xa0, 0x07]),
            // "x-custom"：fixstr(8)
            (
                "x-custom",
                &[
                    0x81, 0xa8, b'x', b'-', b'c', b'u', b's', b't', b'o', b'm', 0x07,
                ],
            ),
        ];
        for (text, expected) in text_cases {
            let mut headers = Headers::<Global>::new_in(Global);
            headers.set(U16OrStr::from_text(text, Global), HeaderVal::from_u16(7u16));
            assert_eq!(
                encode_headers_(&headers),
                expected,
                "字符串键 {text:?} 的序列化不应包含变体 tag"
            );
        }
    }

    /// 解码一段头表字节，返回头表。
    fn decode_headers_(bytes: &[u8]) -> Option<Headers<Global>> {
        let mut src = SliceBuffRead::new(bytes);
        block_on_(super::read_headers_async_(
            &mut src,
            &Global,
            NonCancellableToken::new(),
        ))
        .expect("头表解码应当成功")
    }

    /// 验证无 tag 的 `U16OrStr` 字节能由新的 `NeedValueOneOf` 键 parser 解回。
    /// Verify tagless `U16OrStr` bytes decode through the new `NeedValueOneOf`
    /// key parser.
    ///
    /// - 目标 / Goal：fixint / uint8 / uint16 数字键与字符串键都能由同一条
    ///   `NeedValueOneOf { U16 | STRING }` 路径解回，且值不变。
    ///   / fixint / uint8 / uint16 numeric keys and textual keys all decode
    ///   through the same `NeedValueOneOf { U16 | STRING }` path with the value
    ///   preserved.
    /// - 手段 / Method：直接解码不含变体 tag 的头表字节（与序列化测试共用
    ///   期望字节），逐项比较键和值。
    ///   / Decode tagless header-map bytes (same expected bytes as the
    ///   serialization test) and compare key and value.
    /// - 判定 / Criteria：键形态、键值与 `HeaderVal::Num(7)` 全部一致。
    ///   / The key shape, key value and `HeaderVal::Num(7)` all match.
    #[test]
    fn u16_or_str_key_decodes_without_tag_() {
        for (key, bytes) in [
            (
                U16OrStr::<abs_str::str_alloc::String<Global>>::U16(0x05u16),
                &[0x81u8, 0x05, 0x07][..],
            ),
            (U16OrStr::U16(0xA1u16), &[0x81, 0xcc, 0xA1, 0x07][..]),
            (
                U16OrStr::U16(0x1234u16),
                &[0x81, 0xcd, 0x12, 0x34, 0x07][..],
            ),
        ] {
            let decoded = decode_headers_(bytes).expect("数字键头表");
            let (decoded_key, decoded_val) = decoded.iter().next().expect("应有一个头");
            assert_eq!(decoded_key, &key, "数字键应解回 U16 形态");
            assert_eq!(decoded_val, &HeaderVal::from_u16(7u16));
        }

        for (text, bytes) in [
            ("", &[0x81u8, 0xa0, 0x07][..]),
            (
                "x-custom",
                &[
                    0x81, 0xa8, b'x', b'-', b'c', b'u', b's', b't', b'o', b'm', 0x07,
                ][..],
            ),
        ] {
            let decoded = decode_headers_(bytes).expect("字符串键头表");
            let (decoded_key, decoded_val) = decoded.iter().next().expect("应有一个头");
            assert_eq!(
                decoded_key,
                &U16OrStr::from_text(text, Global),
                "字符串键应解回 Str 形态"
            );
            assert_eq!(decoded_val, &HeaderVal::from_u16(7u16));
        }
    }

    /// 测试 `StdHeaderVal` 转换出来的数字头与 `HeaderVal` 等价。
    /// Test that a `StdHeaderVal`-converted numeric header equals the `HeaderVal` form.
    ///
    /// - 手段：用同一个标准头值分别构造 `HeaderVal` 与 `StdHeaderVal`。
    /// - 判断：两者相等。
    ///
    /// - Means: build a `HeaderVal` and a `StdHeaderVal` from the same standard value.
    /// - Verdict: they are equal.
    #[test]
    fn header_val_from_std_header_val_() {
        let val: HeaderVal<Global> =
            HeaderVal::from_std_header_val(StdHeaderVal::Body_Transfer_Chunked);
        assert_eq!(val.as_num(), Option::Some(0x20u16));
    }

    /// 验证 tagged 形式的头键不会被接受。
    /// Verify that a tagged header key is rejected.
    ///
    /// - 目标 / Goal：头键是无 tag 的 `uint16 | str`；`[0, 5]` 这种 tagged 变体不是合法键。
    /// - 手段 / Method：构造单 entry 头表，键写成 `fixarray(2)`（`0x92 0x00 0x05`），
    ///   值是 `fixint(7)`。
    /// - 判定 / Criteria：`read_headers_async_` 返回 [`MessagingError::Decode`]。
    ///
    /// - Goal: a header key is an untagged `uint16 | str`; a tagged variant such as
    ///   `[0, 5]` is not a valid key.
    /// - Method: build a one-entry header map whose key is `fixarray(2)`
    ///   (`0x92 0x00 0x05`) and whose value is `fixint(7)`.
    /// - Criteria: `read_headers_async_` returns [`MessagingError::Decode`].
    #[test]
    fn header_key_rejects_tagged_enum_() {
        let bytes = [0x81u8, 0x92, 0x00, 0x05, 0x07];
        let mut src = SliceBuffRead::new(&bytes[..]);
        let result = block_on_(super::read_headers_async_(
            &mut src,
            &Global,
            NonCancellableToken::new(),
        ));
        assert!(matches!(result, Result::Err(MessagingError::Decode(_))));
    }
}
