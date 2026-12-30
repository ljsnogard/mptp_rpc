//! MPTP 头表：标准键值、可变契约与 MessagePack 表示。
//!
//! 头表是前缀里**唯一的开放部分**：方法与状态是固定取值，`location` 是一段文本，而头表允许
//! 两端在标准键之外携带自定义键。本模块把这张表实现成一个便宜的句柄
//! （`BTreeMap<HeaderKey<A>, LinkedList<HeaderVal<A>, A>, A>`），同一个键可以保存多个值，
//! 值的顺序保留插入 / 线上顺序；map 自身、每个键 / 值以及值链表的节点都由 `A` 分配；
//! `A` 是调用方选择的 [`Allocator`]。
//!
//! # 键与值
//!
//! 键仍然是「数字或字符串」：[`HeaderKey`] 是 [`U16OrStr`] 的别名，数字形态是语义
//! 类型 [`StdHeaderKey`]（线上仍写裸 `u16`），字符串形态是 `abs_str::String<A>`。值改用
//! [`HeaderVal`]，它有三种形态：
//!
//! - [`HeaderVal::Std`]：已登记数字形态，保存 [`StdHeaderVal`]（合法编码来自 `abs_mptp`
//!   的唯一白名单，未登记的 `u16` 经 [`StdHeaderVal::try_from`] 拒绝；线上仍写裸 `u16`）；
//! - [`HeaderVal::Num`]：兼容保留的裸 `u16` 数字形态；写上线时仍走同一白名单校验；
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
//! The header map is a cheap handle over an allocator-aware `BTreeMap` whose values are
//! `LinkedList`s, so one key may carry multiple values in insertion order. Keys stay
//! numeric-or-textual; values are either numbers or a two-element MessagePack array
//! `[type_id(u32), bin]`. Every string / byte container is allocated by `A: Allocator`.

use alloc::{
    alloc::Global,
    collections::{BTreeMap, LinkedList, btree_map::Entry},
    vec::Vec,
};
use core::{
    alloc::{Allocator, AllocatorClone},
    cmp::Ordering,
    borrow::Borrow,
    fmt,
};

use abs_denco::{
    TrDecode,
    adapters::TryFromInto,
    de::{TrBorrowingDecodeMachine, TrBorrowingDecoder},
    en::{EncodeMachineStatus, TrEncodeMachine, TrEncoder},
    message::DecodeCtx,
};
use abs_mptp::spec::{
    HeaderKeyRef, HeaderValueRef, InvalidStdHeaderCode, StdHeaderKey, StdHeaderVal, TrHeaders,
    TrHeadersMut, TrNumOrObj, TrNumOrStr, TrTypedEnvelope,
};
use abs_str::String;
use denco_derive::{Decode, Encode, TrHasTypeId};

use super::num_or_str_::U16OrStr;
use crate::{
    error_::MessagingError,
    io_,
    x_deps::{
        abs_buff::{TrBuffRead, TrBuffWrite},
        abs_cancel::TrCancellationToken,
    },
};

/// 一个头键：数字形态是协议标准键，字符串形态由 [`Allocator`] 分配。
///
/// 它等价于 [`U16OrStr<abs_str::String<A>>`]；保留这个名字是为了保持头键语义类型
/// 与既有调用点可读。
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

/// 头值：已登记数字形态（[`HeaderVal::Std`]）、兼容保留的裸数字形态
/// （[`HeaderVal::Num`]）或带逻辑类型标识的对象形态（[`HeaderVal::Obj`]）。
///
/// [`StdHeaderVal`]（以及 [`HeaderVal::try_from`]）只接受 `abs_mptp` 登记的编码；未登记的
/// `u16` 在 [`HeaderVal::try_from`] / [`StdHeaderVal::try_from`] 处被拒绝；
/// [`HeaderVal::Num`] 可承载裸 `u16`，但写上线时仍会经过同一白名单校验。对象形态承载已
/// 分配的 MessagePack 字节流与 `type_id`。
///
/// A header value: a validated numeric form ([`HeaderVal::Std`]), a compatibility raw
/// numeric form ([`HeaderVal::Num`]) or an object form ([`HeaderVal::Obj`]) carrying a
/// logical type id and allocated MessagePack bytes. [`StdHeaderVal`] and
/// [`HeaderVal::try_from`] accept only the codes registered in `abs_mptp`; raw
/// [`HeaderVal::Num`] values are still checked against the same allowlist when written to
/// the wire.
pub enum HeaderVal<A = Global>
where
    A: Allocator,
{
    /// 数字形态：语义类型 [`StdHeaderVal`]，合法编码来自 `abs_mptp` 的唯一白名单；
    /// 线上仍写裸 `u16`。
    Std(StdHeaderVal),

    Num(u16),

    /// 对象形态：逻辑类型 + 已由 `A` 分配的 MessagePack 字节流。
    Obj(ObjEnvelope<A>),
}

impl<A: Allocator> HeaderVal<A> {
    /// 由已登记的语义头值构造数字形态。
    ///
    /// Build the numeric form from a registered semantic header value.
    pub const fn from_std_header_val(v: StdHeaderVal) -> Self {
        HeaderVal::<A>::Std(v)
    }

    pub const fn from_number(n: u16) -> Self {
        HeaderVal::Num(n)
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

    fn from_header_value_ref_in(value: HeaderValueRef<'_>, alloc: A) -> Self {
        match value {
            HeaderValueRef::Std(val) => HeaderVal::Std(val),
            HeaderValueRef::Num(num) => match StdHeaderVal::try_from(num) {
                Result::Ok(val) => HeaderVal::Std(val),
                Result::Err(_) => HeaderVal::Num(num),
            },
            HeaderValueRef::Text(text) => HeaderVal::from_text(text, alloc),
            HeaderValueRef::Obj { type_id, data } => {
                HeaderVal::from_bytes(type_id, data, alloc)
            }
        }
    }

    /// 数字形态的原始 `u16` 取值；对象形态返回 `None`。
    ///
    /// The raw `u16` of the numeric form, or `None` for the object form.
    pub const fn as_num(&self) -> Option<u16> {
        match self {
            HeaderVal::Std(val) => Option::Some(val.into_inner()),
            HeaderVal::Num(num) => Option::Some(*num),
            HeaderVal::Obj(_) => Option::None,
        }
    }

    /// 数字形态的语义类型；裸 `u16` 已登记时也能还原，对象形态返回 `None`。
    ///
    /// The semantic numeric value; a registered raw `u16` also resolves, while the object
    /// form returns `None`.
    pub fn as_std_header_val(&self) -> Option<StdHeaderVal> {
        match self {
            HeaderVal::Std(val) => Option::Some(*val),
            HeaderVal::Num(num) => StdHeaderVal::try_from(*num).ok(),
            HeaderVal::Obj(_) => Option::None,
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
            HeaderVal::Std(val) => HeaderVal::Std(*val),
            HeaderVal::Num(num) => HeaderVal::Num(*num),
            HeaderVal::Obj(obj) => HeaderVal::from_bytes(obj.type_id(), obj.data(), alloc),
        }
    }
}

impl<A: Allocator> fmt::Debug for HeaderVal<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeaderVal::Std(val) => val.fmt(formatter),
            HeaderVal::Num(num) => formatter
                .debug_tuple("Num")
                .field(num)
                .finish(),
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
            (HeaderVal::Std(left), HeaderVal::Std(right)) => left == right,
            (HeaderVal::Num(left), HeaderVal::Num(right)) => left == right,
            (HeaderVal::Std(left), HeaderVal::Num(right)) => left.as_u16() == right,
            (HeaderVal::Num(left), HeaderVal::Std(right)) => left == right.as_u16(),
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
            (HeaderVal::Std(left), HeaderVal::Std(right)) => left.cmp(right),
            (HeaderVal::Num(left), HeaderVal::Num(right)) => left.cmp(right),
            // --
            (HeaderVal::Std(left), HeaderVal::Num(right)) => left.as_u16().cmp(right),
            (HeaderVal::Num(left), HeaderVal::Std(right)) => left.cmp(right.as_u16()),
            // --
            (HeaderVal::Num(_), HeaderVal::Obj(_)) => Ordering::Less,
            (HeaderVal::Obj(_), HeaderVal::Num(_)) => Ordering::Greater,
            // --
            (HeaderVal::Obj(left), HeaderVal::Obj(right)) => left
                .type_id()
                .cmp(&right.type_id())
                .then_with(|| left.data().cmp(right.data())),
            // --
            (HeaderVal::Std(_), HeaderVal::Obj(_)) => Ordering::Less,
            (HeaderVal::Obj(_), HeaderVal::Std(_)) => Ordering::Greater,
        }
    }
}

impl<A: Allocator + Clone> Clone for HeaderVal<A> {
    fn clone(&self) -> Self {
        match self {
            HeaderVal::Std(val) => HeaderVal::Std(*val),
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

impl<A: Allocator> TryFrom<u16> for HeaderVal<A> {
    type Error = InvalidStdHeaderCode;

    /// 数字形态构造走 [`StdHeaderVal::try_from`] 的唯一白名单；未登记的数字头值非法。
    ///
    /// Numeric construction goes through the single [`StdHeaderVal::try_from`] allowlist;
    /// unregistered numeric header values are rejected.
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Result::Ok(HeaderVal::Std(StdHeaderVal::try_from(value)?))
    }
}

impl<A: Allocator> TrNumOrObj for HeaderVal<A> {
    type NumType = u16;
    type ObjType = ObjEnvelope<A>;

    fn try_as_num(&self) -> Result<&Self::NumType, &Self::ObjType> {
        match self {
            HeaderVal::Std(val) => Result::Ok(val.as_u16()),
            HeaderVal::Num(num) => Result::Ok(num),
            HeaderVal::Obj(obj) => Result::Err(obj),
        }
    }

    fn try_as_obj(&self) -> Result<&Self::ObjType, &Self::NumType> {
        match self {
            HeaderVal::Obj(obj) => Result::Ok(obj),
            HeaderVal::Num(num) => Result::Err(num),
            HeaderVal::Std(val) => Result::Err(val.as_u16()),
        }
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::ObjType> {
        match self {
            HeaderVal::Std(val) => Result::Ok(val.into_inner()),
            HeaderVal::Num(num) => Result::Ok(num),
            HeaderVal::Obj(obj) => Result::Err(obj),
        }
    }

    fn try_match_obj(self) -> Result<Self::ObjType, Self::NumType> {
        match self {
            HeaderVal::Obj(obj) => Result::Ok(obj),
            HeaderVal::Num(num) => Result::Err(num),
            HeaderVal::Std(val) => Result::Err(val.into_inner()),
        }
    }
}

/// MPTP 头表：`HeaderKey<A>` → [`HeaderVal<A>`] 的**有序值序列**。
///
/// 一个键可以保存多个值；同一键下的值按追加顺序排列，`set` 会用单个值替换该键的全部旧值，
/// `add` 则把新值追加到末尾。键的集合顺序由 `BTreeMap` 决定，遍历时每个值都作为独立的
/// 键值对交出（键在每一对中重复）。
///
/// 内部 map 与其值链表都由 `A` 分配；值为 [`LinkedList`] 以保持同键多值的插入顺序，
/// 且不需要在删除其中一个值时搬移其它键值对。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::{StdHeaderKey, StdHeaderVal};
/// use mptp_wire::{HeaderKey, HeaderVal, Headers};
/// use std::alloc::Global;
///
/// let mut headers = Headers::new_in(Global);
/// headers.set_num(StdHeaderKey::Body_Size, StdHeaderVal::try_from(12).expect("已登记长度"));
/// headers.set_num(StdHeaderKey::Body_Type, StdHeaderVal::Mime_Body_Type_MsgPack);
///
/// let custom = HeaderKey::from_text("x-custom", Global);
/// headers.set(custom.clone(), HeaderVal::try_from(7).expect("已登记头值"));
///
/// assert_eq!(headers.body_size(), Some(12usize));
/// assert_eq!(headers.try_get(custom), Some(&HeaderVal::try_from(7).expect("已登记头值")));
/// ```
pub struct Headers<A>
where
    A: AllocatorClone,
{
    map_: BTreeMap<HeaderKey<A>, LinkedList<HeaderVal<A>, A>, A>,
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
    /// 造一张空头表；map 由 `alloc` 分配。
    ///
    /// Build an empty header map; the map is allocated by `alloc`.
    pub fn new_in(alloc: A) -> Self {
        Headers {
            map_: BTreeMap::new_in(alloc),
        }
    }

    /// 返回本头表的分配器句柄副本。
    ///
    /// 供需要把别的对象重新分配到同一张头表时使用；它只克隆分配器句柄，不复制数据。
    ///
    /// The allocator handle of this header map, cloned; no data is copied.
    pub fn allocator(&self) -> A
    where
        A: AllocatorClone,
    {
        self.map_.allocator().clone()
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
    /// use abs_mptp::spec::{StdHeaderKey, StdHeaderVal};
    /// use mptp_wire::Headers;
    /// use std::alloc::Global;
    ///
    /// let mut source = Headers::new_in(Global);
    /// source.set_num(StdHeaderKey::Body_Size, StdHeaderVal::try_from(12).expect("已登记长度"));
    ///
    /// let other = Global;
    /// let copied: Headers<&Global> = source.realloc_in(&other);
    /// assert_eq!(copied.body_size(), Some(12usize));
    /// ```
    pub fn realloc_in<B: AllocatorClone>(&self, alloc: B) -> Headers<B> {
        let mut out = Headers::new_in(alloc.clone());
        for (key, values) in self.map_.iter() {
            for val in values {
                out.add(key.realloc_in(alloc.clone()), val.realloc_in(alloc.clone()));
            }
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

    /// 按标准键追加一个文本值（保留已有值）；文本写成带 `str` 类型标识的 MessagePack 载荷。
    ///
    /// Append a textual value under a standard key, keeping existing values.
    pub fn add_text(&mut self, key: StdHeaderKey, text: impl AsRef<str>) {
        let alloc = self.map_.allocator().clone();
        self.add(key, HeaderVal::from_text(text.as_ref(), alloc));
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

    /// 按**文本键名**追加一个文本值（保留同键已有值）。
    ///
    /// Append a textual value under a textual key, keeping existing values.
    pub fn add_text_named(&mut self, name: &str, text: impl AsRef<str>) {
        let alloc = self.map_.allocator().clone();
        self.add(
            HeaderKey::from_text(name, alloc.clone()),
            HeaderVal::from_text(text.as_ref(), alloc),
        );
    }

    /// 按标准键写一个数字值（覆盖已有值）。
    ///
    /// 数字值必须是已通过唯一白名单校验的 [`StdHeaderVal`]；从裸 `u16` 构造时使用
    /// [`StdHeaderVal::try_from`]。
    ///
    /// Write a numeric value under a standard key (replacing existing values). The value
    /// must be a validated [`StdHeaderVal`]; use [`StdHeaderVal::try_from`] for a raw
    /// `u16`.
    pub fn set_num(&mut self, key: StdHeaderKey, num: StdHeaderVal) {
        self.set(HeaderKey::from(key), HeaderVal::Std(num));
    }

    /// 按标准键追加一个数字值（保留已有值）。
    ///
    /// `num` 必须是已登记的 [`StdHeaderVal`]；外部裸 `u16` 先经
    /// [`StdHeaderVal::try_from`] 校验。
    ///
    /// Append a numeric value under a standard key. `num` must be a registered
    /// [`StdHeaderVal`]; validate raw `u16` through [`StdHeaderVal::try_from`] first.
    pub fn add_num(&mut self, key: StdHeaderKey, num: StdHeaderVal) {
        self.add(HeaderKey::from(key), HeaderVal::Std(num));
    }

    /// 按任意头键写一个值（覆盖该键的全部旧值）。
    pub fn set<K>(&mut self, key: K, val: HeaderVal<A>)
    where
        K: Into<HeaderKey<A>>,
    {
        let _ = self.replace_values_(key.into(), val);
    }

    /// 按任意头键追加一个值；同键已有值时保留旧值，新值追加到末尾。
    pub fn add<K>(&mut self, key: K, val: HeaderVal<A>)
    where
        K: Into<HeaderKey<A>>,
    {
        let alloc = self.map_.allocator().clone();
        match self.map_.entry(key.into()) {
            Entry::Occupied(mut entry) => entry.get_mut().push_back(val),
            Entry::Vacant(entry) => {
                let mut values = LinkedList::new_in(alloc);
                values.push_back(val);
                entry.insert(values);
            }
        }
    }

    /// 删除一个标准键及其全部值，返回被删除的值序列。
    pub fn remove(&mut self, key: StdHeaderKey) -> Option<LinkedList<HeaderVal<A>, A>> {
        self.remove_key(HeaderKey::from(key))
    }

    /// 删除一个任意头键及其全部值，返回被删除的值序列。
    pub fn remove_key<K>(&mut self, key: K) -> Option<LinkedList<HeaderVal<A>, A>>
    where
        K: Borrow<HeaderKey<A>>,
    {
        self.remove_values_(key)
    }

    /// 用单个值替换某个键下的全部值，返回旧值序列。
    fn replace_values_<K>(
        &mut self,
        key: K,
        val: HeaderVal<A>,
    ) -> Option<LinkedList<HeaderVal<A>, A>>
    where
        K: Into<HeaderKey<A>>,
    {
        let alloc = self.map_.allocator().clone();
        let mut values = LinkedList::new_in(alloc);
        values.push_back(val);
        self.map_.insert(key.into(), values)
    }

    /// 删除某个键及其全部值，返回旧值序列。
    fn remove_values_<K>(&mut self, key: K) -> Option<LinkedList<HeaderVal<A>, A>>
    where
        K: Borrow<HeaderKey<A>>,
    {
        self.map_
            .remove_entry(key.borrow())
            .map(|(_, values)| values)
    }
}

impl<A: AllocatorClone> Headers<A> {
    /// 头表里的键值对总数（同键多值时每个值各计一条，与线上 map 的 entry 数一致）。
    pub fn len(&self) -> usize {
        self.map_.values().map(LinkedList::len).sum()
    }

    /// 头表是否为空。
    pub fn is_empty(&self) -> bool {
        self.map_.is_empty()
    }

    /// 按标准键查第一个值。
    pub fn try_get_val(&self, key: StdHeaderKey) -> Option<&HeaderVal<A>> {
        self.try_get(HeaderKey::from(key))
    }

    /// 按任意头键查第一个值。
    pub fn try_get<K>(&self, key: K) -> Option<&HeaderVal<A>>
    where
        K: Borrow<HeaderKey<A>>,
    {
        self.map_
            .get(key.borrow())
            .and_then(|values| values.front())
    }

    /// 按标准键查全部值（按该键下的值顺序）。
    pub fn try_get_vals(&self, key: StdHeaderKey) -> Option<impl Iterator<Item = &HeaderVal<A>>> {
        self.try_get_all(HeaderKey::from(key))
    }

    /// 按任意头键查全部值（按该键下的值顺序）。
    pub fn try_get_all<K>(&self, key: K) -> Option<impl Iterator<Item = &HeaderVal<A>>>
    where
        K: Borrow<HeaderKey<A>>,
    {
        self.map_.get(key.borrow()).map(|values| values.iter())
    }

    /// 按文本键名查第一个值；不需要为查询构造一个带 allocator 的 `HeaderKey`。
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
        self.try_get_str_all(name)
            .and_then(|mut values| values.next())
    }

    /// 按文本键名查全部值；不需要为查询构造一个带 allocator 的 `HeaderKey`。
    pub fn try_get_str_all(&self, name: &str) -> Option<impl Iterator<Item = &HeaderVal<A>>> {
        self.map_
            .iter()
            .find_map(|(key, values)| match key.as_u16_or_str() {
                U16OrStr::Str(text) if **text == *name => Option::Some(values.iter()),
                _ => Option::None,
            })
    }

    /// 按线上顺序遍历全部键值对；同键多值时键会重复出现。
    pub fn iter(&self) -> impl Iterator<Item = (&HeaderKey<A>, &HeaderVal<A>)> + '_ {
        self.map_
            .iter()
            .flat_map(|(key, values)| values.iter().map(move |val| (key, val)))
    }

    /// 只遍历数字键，并还原成本端的 [`StdHeaderKey`]；同键多值同样逐值展开。
    pub fn iter_std(&self) -> impl Iterator<Item = (StdHeaderKey, &HeaderVal<A>)> + '_ {
        self.map_
            .iter()
            .filter_map(|(key, values)| match key.as_u16_or_str() {
                U16OrStr::U16(key) => Option::Some((*key, values)),
                U16OrStr::Str(_) => Option::None,
            })
            .flat_map(|(key, values)| values.iter().map(move |val| (key, val)))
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
        val.as_std_header_val()
            .is_some_and(|code| code == StdHeaderVal::Body_Transfer_Chunked)
    }
}

impl<A: AllocatorClone> TrHeaders for Headers<A> {
    type Key = HeaderKey<A>;

    type Val = HeaderVal<A>;

    fn try_get_headers(&self, key: HeaderKeyRef<'_>) -> Option<impl Iterator<Item = &Self::Val>> {
        match key {
            HeaderKeyRef::Num(key) => self
                .map_
                .get(&HeaderKey::from(key))
                .map(|values| values.iter()),
            HeaderKeyRef::Text(name) => self.map_.iter().find_map(|(stored, values)| match stored
                .as_u16_or_str()
            {
                U16OrStr::Str(text) if **text == *name => Option::Some(values.iter()),
                _ => Option::None,
            }),
        }
    }

    fn len(&self) -> usize {
        Headers::len(self)
    }

    fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)> {
        Headers::iter(self)
    }
}

impl<A: AllocatorClone> TrHeadersMut for Headers<A> {
    type OwnedValues = LinkedList<HeaderVal<A>, A>;

    fn add_header(&mut self, key: HeaderKeyRef<'_>, value: HeaderValueRef<'_>) {
        let alloc = self.map_.allocator().clone();
        let key_ = match key {
            HeaderKeyRef::Num(key) => HeaderKey::from(key),
            HeaderKeyRef::Text(name) => HeaderKey::from_text(name, alloc.clone()),
        };
        let value_ = HeaderVal::from_header_value_ref_in(value, alloc);
        self.add(key_, value_);
    }

    fn set_header(
        &mut self,
        key: HeaderKeyRef<'_>,
        value: HeaderValueRef<'_>,
    ) -> Option<Self::OwnedValues> {
        let alloc = self.map_.allocator().clone();
        let key_ = match key {
            HeaderKeyRef::Num(key) => HeaderKey::from(key),
            HeaderKeyRef::Text(name) => HeaderKey::from_text(name, alloc.clone()),
        };
        let value_ = HeaderVal::from_header_value_ref_in(value, alloc);
        self.replace_values_(key_, value_)
    }

    fn remove_header(&mut self, key: HeaderKeyRef<'_>) -> Option<Self::OwnedValues> {
        let alloc = self.map_.allocator().clone();
        let key_ = match key {
            HeaderKeyRef::Num(key) => HeaderKey::from(key),
            HeaderKeyRef::Text(name) => HeaderKey::from_text(name, alloc),
        };
        self.remove_values_(&key_)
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
#[derive(Clone, Debug, Encode, Decode, TrHasTypeId)]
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
pub(crate) const K_MP_FIXARRAY2: u8 = 0x92;

/// 该首字节是否开启一个 MessagePack 整数。
pub(crate) const fn is_uint_tag_(tag: u8) -> bool {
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
        return io_::write_all_async_(tx, &head, cancel).await;
    }
    if count <= u16::MAX as usize {
        let head = (count as u16).to_be_bytes();
        return io_::write_all_async_(tx, &[K_MP_MAP16, head[0usize], head[1usize]], cancel).await;
    }
    let head = u32::try_from(count)
        .map_err(|_| MessagingError::Contract)?
        .to_be_bytes();
    io_::write_all_async_(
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
/// `nil` 帧化由前缀写侧决定。键 / 值完全通过 [`TrHeaders`] 的遍历契约与 `abs_mptp` 的
/// `TrNumOrStr` / `TrNumOrObj` 契约取出，因此本函数不依赖 [`Headers`] 这一具体实现：
/// 头键写裸整数或字符串，头值写裸整数或 `[type_id(u32), bin]`，都不写变体 tag。
pub(crate) async fn write_headers_async_<H, W, K>(
    headers: &H,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    H: TrHeaders,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    write_map_header_async_(tx, headers.len(), cancel.child_token()).await?;
    for (key, val) in headers.iter() {
        match key.try_as_num() {
            Result::Ok(code) => {
                let raw: u16 = (*code).into();
                let key = StdHeaderKey::try_from(raw)
                    .map_err(|_| MessagingError::InvalidHeaderCode { code: raw })?;
                io_::encode_value_async_(tx, &key.into_inner(), cancel.child_token()).await?;
            }
            Result::Err(text) => {
                io_::encode_value_async_(tx, &text, cancel.child_token()).await?;
            }
        }
        match val.try_as_num() {
            Result::Ok(num) => {
                let raw: u16 = (*num).into();
                let value = StdHeaderVal::try_from(raw)
                    .map_err(|_| MessagingError::InvalidHeaderCode { code: raw })?;
                io_::encode_value_async_(tx, &value.into_inner(), cancel.child_token()).await?;
            }
            Result::Err(obj) => {
                io_::write_all_async_(tx, &[K_MP_FIXARRAY2], cancel.child_token()).await?;
                let type_id = obj.type_id();
                io_::encode_value_async_(tx, &type_id, cancel.child_token()).await?;
                let data = obj.data();
                io_::encode_value_async_(tx, &data, cancel.child_token()).await?;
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
    let first = io_::read_byte_async_(rx, cancel.child_token()).await?;
    if first == K_MP_NIL {
        return Result::Ok(Option::None);
    }
    let count = read_map_len_async_(rx, first, cancel.child_token()).await?;
    let mut headers = Headers::new_in(arena.clone());
    for _ in 0..count {
        // 头键是叶子级无 tag 联合：token 层按首 tag 收敛到 U16 / STRING，
        // 再交给 `U16OrStr<String<A>>` 的 `TrDecode` 子机。
        let key = io_::decode_value_async_(
            rx,
            <HeaderKey<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                io_::format_config_().message,
                arena.clone(),
            )),
            cancel.child_token(),
        )
        .await?;

        let tag = io_::read_byte_async_(rx, cancel.child_token()).await?;
        let val = if tag == K_MP_FIXARRAY2 {
            let obj = io_::decode_value_with_prefix_async_(
                rx,
                <ObjEnvelope<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                    io_::format_config_().message,
                    arena.clone(),
                )),
                Option::Some(tag),
                cancel.child_token(),
            )
            .await?;
            HeaderVal::Obj(obj)
        } else if is_uint_tag_(tag) {
            // 数字头值经 denco 的 `TryFromInto<u16>` 适配器调用
            // `StdHeaderVal::try_from`：合法值原样包成 `StdHeaderVal`，未登记的值由
            // 适配器上报 `ValidationFailed`，不在这里重新实现校验。
            let value: StdHeaderVal = io_::decode_value_with_prefix_async_(
                rx,
                <TryFromInto<u16> as TrDecode<StdHeaderVal>>::decoder_with_ctx(
                    DecodeCtx::value(
                        io_::format_config_().message,
                        Global, // FIXME: 为什么这里只能是 Global
                )),
                Option::Some(tag),
                cancel.child_token(),
            )
            .await?;
            HeaderVal::Std(value)
        } else {
            return Result::Err(MessagingError::BadTag { tag });
        };
        headers.add(key, val);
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

    /// 测试用：从已登记的裸 `u16` 构造 `HeaderVal`（未登记则 panic）。
    /// Test helper: build `HeaderVal` from a registered raw `u16` (panics otherwise).
    fn num_val_(num: u16) -> HeaderVal<Global> {
        HeaderVal::try_from(num).expect("测试头值必须已登记进白名单")
    }

    /// 测试用：从已登记的裸 `u16` 构造 `StdHeaderVal`（未登记则 panic）。
    /// Test helper: build `StdHeaderVal` from a registered raw `u16` (panics otherwise).
    fn std_val_(num: u16) -> StdHeaderVal {
        StdHeaderVal::try_from(num).expect("测试头值必须已登记进白名单")
    }

    /// 测试用：从已登记的裸 `u16` 构造 `StdHeaderKey`（未登记则 panic）。
    /// Test helper: build `StdHeaderKey` from a registered raw `u16` (panics otherwise).
    fn std_key_(num: u16) -> StdHeaderKey {
        StdHeaderKey::try_from(num).expect("测试头键必须已登记进白名单")
    }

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
        headers.set_num(StdHeaderKey::Body_Size, std_val_(12));
        headers.set_num(StdHeaderKey::Body_Type, std_val_(1u16));

        assert_eq!(headers.body_size(), Option::Some(12usize));
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Body_Type),
            Option::Some(&num_val_(1u16))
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
            StdHeaderVal::Body_Transfer_Chunked,
        );
        assert!(chunked.is_chunked());
        assert_eq!(chunked.body_size(), Option::None);

        let mut both = chunked.realloc_in(Global);
        both.set_num(StdHeaderKey::Body_Size, std_val_(8));
        assert!(both.is_chunked());
        assert_eq!(both.body_size(), Option::Some(8usize));
    }

    /// 测试自定义数字键与标准键共存，且删除返回旧值序列。
    /// Test that custom numeric keys coexist with standard keys and removal returns the old
    /// values.
    ///
    /// - 手段：用 `std_key_(0x01)` 写一条自定义头，再删除它。
    /// - 判断：`try_get_val` 读得到，删除返回只含原值的一项序列，表随之为空。
    ///
    /// - Means: write a custom header under `std_key_(0x01)` and remove it.
    /// - Verdict: the lookup finds it, removal hands back a one-item sequence with the old
    ///   value, and the map is empty afterwards.
    #[test]
    fn custom_numeric_key_roundtrips_() {
        let key = std_key_(0x01);
        let mut headers = Headers::new_in(Global);
        headers.set_num(key, std_val_(0x1234u16));

        assert_eq!(headers.try_get_val(key), Option::Some(&num_val_(0x1234u16)));
        let removed: Vec<HeaderVal<Global>> = headers
            .remove(key)
            .expect("自定义头应当存在")
            .into_iter()
            .collect();
        assert_eq!(removed, alloc::vec![num_val_(0x1234u16)]);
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
        headers.set(key.clone(), num_val_(7u16));

        assert_eq!(headers.try_get(&key), Option::Some(&num_val_(7u16)));
        assert_eq!(headers.len(), 1usize);
        assert_eq!(headers.iter().count(), 1usize);
        assert_eq!(headers.iter_std().count(), 0usize);
        let removed: Vec<HeaderVal<Global>> = headers
            .remove_key(&key)
            .expect("字符串键应当存在")
            .into_iter()
            .collect();
        assert_eq!(removed, alloc::vec![num_val_(7u16)]);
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
        assert_eq!(num_val_(7u16).as_text(), Option::None);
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
        source.set_num(StdHeaderKey::Body_Size, std_val_(12u16));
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
        headers.set_num(StdHeaderKey::Body_Type, std_val_(1u16));
        headers.set(
            HeaderKey::from(StdHeaderKey::Cookie),
            HeaderVal::from_bytes(0xabc, b"v", Global),
        );

        assert_eq!(
            headers.try_get_header(HeaderKeyRef::from(StdHeaderKey::Body_Type)),
            Option::Some(&num_val_(1u16))
        );

        let all: Vec<&HeaderVal<Global>> = headers.iter().map(|(_, val)| val).collect();
        assert_eq!(all.len(), 2usize);
        for borrowed_val in all {
            assert!(borrowed_val.as_num().is_some() || borrowed_val.type_id().is_some());
        }
        for (borrowed_key, _) in headers.iter() {
            assert!(matches!(
                borrowed_key.as_u16_or_str(),
                U16OrStr::U16(key)
                    if *key == StdHeaderKey::Body_Type
                        || *key == StdHeaderKey::Cookie
            ));
        }
    }

    /// 测试同键多值按追加顺序保存，且 `set` 会替换全部旧值。
    /// Test that repeated keys keep insertion order and `set` replaces every old value.
    ///
    /// - 手段：向 `Cookie` 键 `add_num` 两次，再用 `try_get_val` / `try_get_vals` / `iter`
    ///   读取，最后 `set_num` 一次。
    /// - 判断：`len` 按值计为 2，第一个值仍是首项，全部值与遍历都按 1、2 的顺序出现；
    ///   `set_num` 后只剩一个新值。
    ///
    /// - Means: call `add_num` twice under `Cookie`, read through `try_get_val` /
    ///   `try_get_vals` / `iter`, then call `set_num` once.
    /// - Verdict: `len` counts values (2), the first lookup stays on the first item, all
    ///   values and iteration appear in 1, 2 order, and `set_num` leaves exactly one value.
    #[test]
    fn duplicate_key_keeps_values_in_order_() {
        let mut headers = Headers::new_in(Global);
        headers.add_num(StdHeaderKey::Cookie, std_val_(1u16));
        headers.add_num(StdHeaderKey::Cookie, std_val_(2u16));

        assert_eq!(headers.len(), 2usize);
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Cookie),
            Option::Some(&num_val_(1u16))
        );
        let values: Vec<&HeaderVal<Global>> = headers
            .try_get_vals(StdHeaderKey::Cookie)
            .expect("重复键应当存在")
            .collect();
        assert_eq!(values, alloc::vec![&num_val_(1u16), &num_val_(2u16)]);
        let pairs: Vec<u16> = headers
            .iter()
            .filter_map(|(key, val)| match key.as_u16_or_str() {
                U16OrStr::U16(key) if *key == StdHeaderKey::Cookie => val.as_num(),
                _ => Option::None,
            })
            .collect();
        assert_eq!(pairs, alloc::vec![1u16, 2u16]);

        headers.set_num(StdHeaderKey::Cookie, std_val_(3u16));
        assert_eq!(headers.len(), 1usize);
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Cookie),
            Option::Some(&num_val_(3u16))
        );
    }

    /// 测试 `TrHeadersMut` 语义输入的追加、替换、删除契约。
    /// Test the `TrHeadersMut` semantic-input append / replace / remove contract.
    ///
    /// - 手段：用 `HeaderKeyRef` / `HeaderValueRef` 依次追加、替换、删除标准键。
    /// - 判断：`add_header` 保留旧值并追加；`set_header` 返回全部旧值且只留下新值；
    ///   `remove_header` 返回全部值并清空表，重复删除返回 `None`。
    ///
    /// - Means: append, replace and remove a standard key through `HeaderKeyRef` /
    ///   `HeaderValueRef`.
    /// - Verdict: `add_header` keeps old values; `set_header` returns all old values and
    ///   leaves only the new one; `remove_header` returns every value and empties the map;
    ///   removing it again returns `None`.
    #[test]
    fn tr_headers_mut_reports_contract_() {
        let accept = HeaderKeyRef::from(StdHeaderKey::Accept);

        let mut headers = Headers::new_in(Global);
        headers.add_header(accept, HeaderValueRef::from(std_val_(1u16)));
        assert_eq!(headers.len(), 1usize);

        headers.add_header(accept, HeaderValueRef::from(std_val_(2u16)));
        assert_eq!(headers.len(), 2usize);
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Accept),
            Option::Some(&num_val_(1u16))
        );

        let old: Vec<HeaderVal<Global>> = headers
            .set_header(accept, HeaderValueRef::from(std_val_(3u16)))
            .expect("已有值应当被替换")
            .into_iter()
            .collect();
        assert_eq!(old, alloc::vec![num_val_(1u16), num_val_(2u16)]);
        assert_eq!(headers.len(), 1usize);

        let removed: Vec<HeaderVal<Global>> = headers
            .remove_header(accept)
            .expect("已有值应当被删除")
            .into_iter()
            .collect();
        assert_eq!(removed, alloc::vec![num_val_(3u16)]);
        assert!(headers.is_empty());
        assert_eq!(headers.remove_header(accept), Option::None);
    }

    /// 测试语义键值输入覆盖自定义文本键、文本值与对象值。
    /// Test semantic key/value inputs for custom textual keys, text and object values.
    ///
    /// - 手段：用 `HeaderKeyRef::Text` 写入对象值和文本值，再以同一语义键查询。
    /// - 判断：返回两条值，对象载荷按 `type_id`/字节读回，文本值可按文本读回。
    ///
    /// - Means: write an object and a text value under `HeaderKeyRef::Text`, then query
    ///   with the same semantic key.
    /// - Verdict: two values return; the object payload matches by `type_id`/bytes and the
    ///   text value reads back as text.
    #[test]
    fn semantic_header_inputs_cover_custom_keys_() {
        let mut headers = Headers::new_in(Global);
        let key = HeaderKeyRef::from("x-semantic");
        headers.add_header(
            key,
            HeaderValueRef::Obj {
                type_id: 0xabc,
                data: b"v",
            },
        );
        headers.add_header(key, HeaderValueRef::Text("hello"));

        let values: Vec<&HeaderVal<Global>> = headers
            .try_get_headers(key)
            .expect("自定义文本键应当能命中")
            .collect();
        assert_eq!(values.len(), 2usize);
        assert_eq!(values[0].type_id(), Option::Some(0xabc));
        assert_eq!(values[0].data(), Option::Some(&b"v"[..]));
        assert_eq!(values[1].as_text(), Option::Some("hello"));
    }

    /// 测试同键多值可以跨 allocator 复制并保留顺序。
    /// Test that repeated values are copied across allocators in order.
    ///
    /// - 手段：在 `Global` 上向同一键追加两个值，再 `realloc_in(&Global)` 复制。
    /// - 判断：目标表 `len` 为 2，`try_get_vals` 按原顺序返回两个值。
    ///
    /// - Means: append two values under one key on `Global`, then copy through
    ///   `realloc_in(&Global)`.
    /// - Verdict: the target has `len == 2` and `try_get_vals` yields both values in the
    ///   original order.
    #[test]
    fn duplicate_values_survive_realloc_() {
        let mut source = Headers::new_in(Global);
        source.add_num(StdHeaderKey::Cookie, std_val_(4u16));
        source.add_num(StdHeaderKey::Cookie, std_val_(5u16));

        let other = Global;
        let copied: Headers<&Global> = source.realloc_in(&other);
        let values: Vec<u16> = copied
            .try_get_vals(StdHeaderKey::Cookie)
            .expect("重复键应当被复制")
            .filter_map(HeaderVal::as_num)
            .collect();
        assert_eq!(values, alloc::vec![4u16, 5u16]);
        assert_eq!(copied.len(), 2usize);
    }

    /// 测试头表 wire 允许同一键出现多次，并按出现顺序解码为值序列。
    /// Test that the header wire allows repeated keys and decodes them into an ordered
    /// sequence of values.
    ///
    /// - 手段：编码同键两个 `Body_Size` 值，断言线上字节为重复 map 项；再解码一段等价的
    ///   手写字节，读取两个值。
    /// - 判断：线上字节中同一键出现两次；解码后 `len == 2`，第一个值与全部值顺序正确。
    ///
    /// - Means: encode two `Body_Size` values under the same key and assert the wire bytes
    ///   repeat the map key; then decode equivalent hand-written bytes and read both values.
    /// - Verdict: the key appears twice on the wire; after decoding `len == 2`, and the first
    ///   value plus the full value sequence match the input order.
    #[test]
    fn duplicate_key_roundtrips_over_wire_() {
        let mut headers = Headers::new_in(Global);
        headers.add_num(StdHeaderKey::Body_Size, std_val_(1u16));
        headers.add_num(StdHeaderKey::Body_Size, std_val_(2u16));
        assert_eq!(
            encode_headers_(&headers),
            alloc::vec![0x82, 0xcc, 0xa1, 0x01, 0xcc, 0xa1, 0x02]
        );

        let decoded = decode_headers_(&[0x82, 0xcc, 0xa1, 0x01, 0xcc, 0xa1, 0x02])
            .expect("重复键的头表应当可解码");
        assert_eq!(decoded.len(), 2usize);
        assert_eq!(
            decoded.try_get_val(StdHeaderKey::Body_Size),
            Option::Some(&num_val_(1u16))
        );
        let values: Vec<u16> = decoded
            .try_get_vals(StdHeaderKey::Body_Size)
            .expect("重复键应当存在")
            .filter_map(HeaderVal::as_num)
            .collect();
        assert_eq!(values, alloc::vec![1u16, 2u16]);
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
            headers.set(
                U16OrStr::try_from(key).expect("测试键必须已登记"),
                num_val_(7u16),
            );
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
            headers.set(U16OrStr::from_text(text, Global), num_val_(7u16));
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
                U16OrStr::<String<Global>>::try_from(0x05u16).expect("0x05 已登记"),
                &[0x81u8, 0x05, 0x07][..],
            ),
            (
                U16OrStr::try_from(0xA1u16).expect("测试键必须已登记"),
                &[0x81, 0xcc, 0xA1, 0x07][..],
            ),
            (
                U16OrStr::try_from(0x1234u16).expect("测试键必须已登记"),
                &[0x81, 0xcd, 0x12, 0x34, 0x07][..],
            ),
        ] {
            let decoded = decode_headers_(bytes).expect("数字键头表");
            let (decoded_key, decoded_val) = decoded.iter().next().expect("应有一个头");
            assert_eq!(decoded_key, &key, "数字键应解回 U16 形态");
            assert_eq!(decoded_val, &num_val_(7u16));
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
            assert_eq!(decoded_val, &num_val_(7u16));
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

    /// 验证语义头键 / 头值在整张头表的线上往返中保持 `StdHeaderKey` / `StdHeaderVal` 形态。
    /// Verify semantic header keys/values keep their `StdHeaderKey` / `StdHeaderVal` forms
    /// across a full header-map wire round-trip.
    ///
    /// - 目标 / Goal：`U16OrStr::U16(StdHeaderKey)` 与 `HeaderVal::Num(StdHeaderVal)`
    ///   经 `write_headers_async_` / `read_headers_async_` 后仍是同一语义值；全部标准键与
    ///   标准值都能由 `u16` 往返还原。 / `U16OrStr::U16(StdHeaderKey)` and
    ///   `HeaderVal::Num(StdHeaderVal)` keep their semantic values across the header-map
    ///   wire round-trip; every standard key/value round-trips through `u16`.
    /// - 手段 / Method：把所有标准键常量写入头表（值统一用已登记的标准值 `0x01`），再把
    ///   所有标准值常量逐个挂到标准键上；编码后解码并逐个断言。 / Write every standard
    ///   key constant (value = registered `0x01`) plus every standard value constant under
    ///   distinct standard keys, encode, decode, then assert each.
    /// - 判定 / Criteria：所有标准键解码后仍是同一 `StdHeaderKey` 且值保持 `0x01`；所有
    ///   标准头值解码后 `as_std_header_val()` 等于原常量，`as_num()` 与原 `u16` 一致。 /
    ///   Every standard key decodes to the same `StdHeaderKey` with value `0x01`; every
    ///   standard value satisfies `as_std_header_val() == Some(constant)` and `as_num()`
    ///   equals its `u16`.
    #[test]
    fn typed_std_header_wire_roundtrip_() {
        let standard_keys = [
            StdHeaderKey::Reserved,
            StdHeaderKey::Body_Size,
            StdHeaderKey::Body_Type,
            StdHeaderKey::Data_Type_Id,
            StdHeaderKey::Created_At,
            StdHeaderKey::Body_Transfer,
            StdHeaderKey::User_Agent,
            StdHeaderKey::Accept,
            StdHeaderKey::Authorization,
            StdHeaderKey::Cookie,
            StdHeaderKey::Forwarded,
            StdHeaderKey::Server,
            StdHeaderKey::Location,
            StdHeaderKey::Last_Modified,
            StdHeaderKey::Set_Cookie,
            StdHeaderKey::ETag,
            StdHeaderKey::Cache_Ctrl,
            StdHeaderKey::Expires,
            StdHeaderKey::Auth_Challenge,
        ];
        let standard_values = [
            StdHeaderVal::Mime_Body_Type_MsgPack,
            StdHeaderVal::Mime_Body_Type_Json,
            StdHeaderVal::User_Cookie_Client,
            StdHeaderVal::User_Proxy_Client,
            StdHeaderVal::Body_Transfer_Chunked,
        ];
        let mut keys = Headers::<Global>::new_in(Global);
        for &key in &standard_keys {
            keys.set(U16OrStr::<String<Global>>::U16(key), num_val_(0x01u16));
        }
        let decoded_keys = decode_headers_(&encode_headers_(&keys)).expect("标准键头表应可解码");
        assert!(
            decoded_keys
                .iter()
                .all(|(key, _)| matches!(key, U16OrStr::U16(_)))
        );
        for &key in &standard_keys {
            let value = decoded_keys.try_get_val(key).expect("标准键应存在");
            assert_eq!(value.as_num(), Option::Some(0x01u16));
            assert_eq!(value.as_std_header_val(), Option::Some(std_val_(0x01u16)));
        }

        let value_keys = [
            StdHeaderKey::Cookie,
            StdHeaderKey::Accept,
            StdHeaderKey::Authorization,
            StdHeaderKey::User_Agent,
            StdHeaderKey::Server,
        ];
        let mut values = Headers::<Global>::new_in(Global);
        for (&key, &value) in value_keys.iter().zip(standard_values.iter()) {
            values.set_num(key, value);
        }
        let decoded_values =
            decode_headers_(&encode_headers_(&values)).expect("标准值头表应可解码");
        for (&key, &value) in value_keys.iter().zip(standard_values.iter()) {
            let found = decoded_values.try_get_val(key).expect("标准值条目应存在");
            assert_eq!(found.as_std_header_val(), Option::Some(value));
            assert_eq!(found.as_num(), Option::Some(value.into_inner()));
        }
    }

    /// 验证已登记的自定义数字键与数字头值能经线上往返还原。
    /// Verify registered custom numeric keys and numeric header values round-trip over the
    /// wire.
    ///
    /// - 目标 / Goal：`0x01` / `0x05` / `0x9E` / `0x1234` 这些已登记自定义键，以及
    ///   `0x00` / `0x03` / `0x04` / `0x05` / `0x07` / `0x08` / `0x09` / `0x0C` / `0x0E` /
    ///   `0x03E7` / `0x1234` 这些已登记数字头值，经 `U16OrStr::try_from` /
    ///   `HeaderVal::try_from` 构造并编码、解码后仍是同一 `u16`。 / Registered custom
    ///   keys (`0x01`, `0x05`, `0x9E`, `0x1234`) and numeric values (`0x00`, `0x03`,
    ///   `0x04`, `0x05`, `0x07`, `0x08`, `0x09`, `0x0C`, `0x0E`, `0x03E7`, `0x1234`) built
    ///   through
    ///   `U16OrStr::try_from` / `HeaderVal::try_from` round-trip to the same `u16`.
    /// - 手段 / Method：逐组写入单 entry 头表，`encode_headers_` 后 `decode_headers_`，
    ///   比较键和值的原始 `u16`。 / Write one entry per pair, encode and decode, then
    ///   compare the raw `u16` key and value.
    /// - 判定 / Criteria：键为 `U16OrStr::U16` 且 `into_inner()` 等于输入；值为
    ///   `HeaderVal::Num` 且 `as_num()` 等于输入。 / The key is a semantic `U16` equal to
    ///   the input, and the value's `as_num()` equals the input.
    #[test]
    fn registered_custom_numeric_headers_roundtrip_() {
        for key in [0x01u16, 0x05, 0x9E, 0x1234] {
            for value in [
                0x00u16, 0x03, 0x04, 0x05, 0x07, 0x08, 0x09, 0x0C, 0x0E, 0x03E7, 0x1234,
            ] {
                let mut headers = Headers::<Global>::new_in(Global);
                headers.set(
                    U16OrStr::<String<Global>>::try_from(key).expect("测试键必须已登记"),
                    HeaderVal::try_from(value).expect("测试头值必须已登记"),
                );
                let decoded =
                    decode_headers_(&encode_headers_(&headers)).expect("已登记头应可解码");
                let (decoded_key, decoded_val) = decoded.iter().next().expect("应有一个头");
                assert!(
                    matches!(decoded_key, U16OrStr::U16(found) if found.into_inner() == key),
                    "键 {key:#06x} 应解回同一数字键"
                );
                assert_eq!(decoded_val.as_num(), Option::Some(value));
            }
        }
    }

    /// 验证未登记的数字头键与数字头值在解码时被拒绝。
    /// Verify that unregistered numeric header keys and values are rejected while decoding.
    ///
    /// - 目标 / Goal：严格白名单只接受 `abs_mptp` 登记的值；线上出现未登记编码时，
    ///   `read_headers_async_` 报 [`MessagingError::Decode`]，且错误来自
    ///   `StdHeaderKey::try_from`（键）或 `TryFromInto<u16>` 适配器（值），不是
    ///   `mptp_wire` 自己另写校验。 / The strict allowlist accepts only codes registered
    ///   in `abs_mptp`; an unregistered code on the wire makes `read_headers_async_` return
    ///   [`MessagingError::Decode`], produced by `StdHeaderKey::try_from` (key) or the
    ///   `TryFromInto<u16>` adapter (value), not by logic re-implemented in `mptp_wire`.
    /// - 手段 / Method：构造手写头表字节：键 `0x42`（未登记数字键）与 `Body_Size` 键 +
    ///   值 `0x06`（未登记数字头值），分别解码并检查错误文本。 / Hand-write header-map
    ///   bytes with key `0x42` (unregistered) and with `Body_Size` plus value `0x06`
    ///   (unregistered), decode both, and inspect the error text.
    /// - 判定 / Criteria：两者都是 `MessagingError::Decode`；键错误的 `Display` 含
    ///   `StdHeaderKey`，值错误的 `Display` 含 `TryFromInto`。 / Both are
    ///   `MessagingError::Decode`; the key error's `Display` contains `StdHeaderKey` and
    ///   the value error's contains `TryFromInto`.
    #[test]
    fn unregistered_header_codes_are_rejected_() {
        let invalid_key = [0x81u8, 0x42, 0x01];
        let mut src = SliceBuffRead::new(&invalid_key[..]);
        let err = block_on_(super::read_headers_async_(
            &mut src,
            &Global,
            NonCancellableToken::new(),
        ))
        .expect_err("未登记数字键应被拒绝");
        assert!(
            matches!(err, MessagingError::Decode(_)),
            "实际错误：{err:?}"
        );
        assert!(
            alloc::format!("{err}").contains("StdHeaderKey"),
            "实际错误：{err}"
        );

        let invalid_value = [0x81u8, 0xcc, 0xA1, 0x06];
        let mut src = SliceBuffRead::new(&invalid_value[..]);
        let err = block_on_(super::read_headers_async_(
            &mut src,
            &Global,
            NonCancellableToken::new(),
        ))
        .expect_err("未登记数字头值应被拒绝");
        assert!(
            matches!(err, MessagingError::Decode(_)),
            "实际错误：{err:?}"
        );
        assert!(
            alloc::format!("{err}").contains("TryFromInto"),
            "实际错误：{err}"
        );
    }

    /// 测试用派生结构：字段直接是 `StdHeaderKey` / `StdHeaderVal`，只靠 denco 的
    /// `TryFromInto<u16>` 适配器调用 `abs_mptp` 的 `TryFrom` / `Into` 转换。
    /// Test-only derived struct: fields are directly `StdHeaderKey` / `StdHeaderVal`;
    /// denco's `TryFromInto<u16>` adapter calls `abs_mptp`'s `TryFrom` / `Into` conversions.
    #[derive(Debug, PartialEq, Encode, Decode)]
    struct StdHeaderFields(
        #[denco(as = TryFromInto<u16>)] StdHeaderKey,
        #[denco(as = TryFromInto<u16>)] StdHeaderVal,
    );

    /// 验证派生字段经 denco 的 `TryFromInto<u16>` 适配器调用 `abs_mptp` 的转换实现。
    /// Verify derived fields call `abs_mptp`'s conversion impls through denco's
    /// `TryFromInto<u16>` adapter.
    ///
    /// - 目标 / Goal：`abs_mptp` 不依赖 denco，`mptp_wire` 也不做本地包装；派生结构体的
    ///   字段直接写 `StdHeaderKey` / `StdHeaderVal`，合法值往返，非法值由 denco 经
    ///   `TryFromInto` 调用 `TryFrom<u16>` 后报 `ValidationFailed("TryFromInto")`。 /
    ///   `abs_mptp` does not depend on denco and `mptp_wire` adds no local wrapper; derived
    ///   fields are directly `StdHeaderKey` / `StdHeaderVal`, valid values round-trip, and
    ///   invalid values are rejected by denco after `TryFromInto` calls `TryFrom<u16>`.
    /// - 手段 / Method：用 `io_::encode_value_async_` 编码 `StdHeaderFields(Body_Size,
    ///   Body_Transfer_Chunked)` 再解码；随后对未登记键 `0x42` 与未登记值 `0x06` 的手写
    ///   字节解码并检查错误文本。 / Encode and decode `StdHeaderFields(Body_Size,
    ///   Body_Transfer_Chunked)` through `io_::encode_value_async_`; then decode
    ///   hand-written bytes with unregistered key `0x42` and value `0x06` and inspect the
    ///   error text.
    /// - 判定 / Criteria：合法值编码为 `[0x92, 0xcc, 0xA1, 0x20]` 并原样解回；非法输入
    ///   报 `MessagingError::Decode` 且文本含 `TryFromInto`。 / The valid value encodes to
    ///   `[0x92, 0xcc, 0xA1, 0x20]` and decodes back unchanged; invalid inputs yield
    ///   `MessagingError::Decode` whose text contains `TryFromInto`.
    #[test]
    fn derived_std_header_fields_use_abs_mptp_try_from_() {
        let value = StdHeaderFields(StdHeaderKey::Body_Size, StdHeaderVal::Body_Transfer_Chunked);
        let mut storage = [0u8; 64usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        let written = block_on_(io_::encode_value_async_(
            &mut sink,
            &value,
            NonCancellableToken::new(),
        ))
        .expect("派生字段编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        assert_eq!(storage.len() - left, written);
        let bytes = &storage[..written];
        assert_eq!(bytes, &[0x92u8, 0xcc, 0xA1, 0x20]);

        let parser = <StdHeaderFields as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            io_::format_config_().message,
            Global,
        ));
        let mut src = SliceBuffRead::new(bytes);
        let decoded: StdHeaderFields = block_on_(io_::decode_value_async_(
            &mut src,
            parser,
            NonCancellableToken::new(),
        ))
        .expect("合法语义值应能解码");
        assert_eq!(decoded, value);

        for bad in [&[0x92u8, 0x42, 0x20][..], &[0x92, 0xcc, 0xA1, 0x06][..]] {
            let parser = <StdHeaderFields as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                io_::format_config_().message,
                Global,
            ));
            let mut src = SliceBuffRead::new(bad);
            let err = block_on_(io_::decode_value_async_(
                &mut src,
                parser,
                NonCancellableToken::new(),
            ))
            .expect_err("未登记语义值应被拒绝");
            assert!(
                matches!(err, MessagingError::Decode(_)),
                "实际错误：{err:?}"
            );
            assert!(
                alloc::format!("{err}").contains("TryFromInto"),
                "实际错误：{err}"
            );
        }
    }
}
