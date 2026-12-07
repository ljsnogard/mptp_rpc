//! MPTP 前缀的**格式适配层**：MessagePack 的帧化、动态分派与 `mp_denco` 产品机的驱动。
//!
//! MPTP 的前缀不是单条 denco 消息：请求是 `method → location → headers` 三个连续
//! 顶层值，回复是两个。头表带两个未标记联合，但它们的可判定性不同：
//!
//! ```text
//! header-key   = uint16 | str                  → denco `NeedValueOneOf`
//! header-value = uint16 | [type_id(u32), bin]  → 本适配层
//! ```
//!
//! - `header-key` 是叶子值的联合：`NeedValueOneOf { U16 | STRING }` 在 token 层按
//!   首 tag 收敛到具体 kind，不需要预读 / 预喂；
//! - `header-value` 含数组形状，不是叶子原语能表达的联合（数组不是 leaf），仍由
//!   本层读首字节判别形状，再把已经读掉的 tag 字节预喂给对应 parser；
//! - 帧化（`nil` / map 头）由本层完成；每个叶子值仍交给 `mp_denco` 产品机
//!   （[`MpDecoder`] / [`MpEncoder`]）与 denco 的 sans-io 驱动，本层不重复实现
//!   整数 / 字符串 / bin 的字节编码。
//!
//! # `mp_frame_`: the MPTP prefix format adapter
//!
//! MPTP prefixes are several consecutive MessagePack values. The header map has two
//! untagged unions with different determinability: `header-key = uint16 | str` is a leaf
//! union handled by denco's `NeedValueOneOf` on the token layer (no peek/pre-feed), while
//! `header-value = uint16 | [type_id, bin]` contains an array shape and stays in this
//! adapter, which peeks the first tag and pre-feeds it to the chosen parser. Every leaf
//! value is still encoded/decoded by `mp_denco`'s sans-io machines.

use alloc::vec::Vec;
use core::{alloc::Allocator, fmt::Display, future::IntoFuture};

use abs_buff::{Demand, TrBuffRead, TrBuffWrite, buffer::TrSegmMut};
use abs_denco::{
    de::{TrDecodeMachine, TrDecoder},
    driver::{
        DriverError,
        buffex::{XtBuffReadDecode, XtBuffWriteEncode},
    },
    en::{EncodeMachineStatus, TrEncodeMachine, TrEncoder},
    message::{
        DecodeAction, ElemKind, EncodeAck, EncodeAction, TagWidth, TokenEvent, TokenKind,
        TokenKindMask, TrMessageDecoder, TrMessageEncoder, TrMessageError, ValueRef,
    },
};
use mp_denco::message::{MpDecoder, MpEncoder, MpFormatConfig};

use crate::x_deps::abs_cancel::{TrCancellationToken, TrMayCancel, ok_or::XtOkOr};
use crate::{
    error_::MessagingError, limited::read_exact_into_async_, num_or_str_::U16OrStr,
    x_deps::abs_buff,
};

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// MessagePack 帧标记
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// MessagePack 的 `nil`。
pub(crate) const K_MP_NIL: u8 = 0xc0;
/// fixmap 的首字节范围。
pub(crate) const K_MP_FIXMAP_BASE: u8 = 0x80;
/// fixmap 的首字节上界（低 4 位是 entry 数）。
pub(crate) const K_MP_FIXMAP_MAX: u8 = 0x8f;
/// map16 的首字节（后跟 2 字节大端 entry 数）。
pub(crate) const K_MP_MAP16: u8 = 0xde;
/// map32 的首字节（后跟 4 字节大端 entry 数）。
pub(crate) const K_MP_MAP32: u8 = 0xdf;
/// `[type_id, bin]` 的定长两元素数组：fixarray(2)。
pub(crate) const K_MP_FIXARRAY2: u8 = 0x92;

/// 该首字节是否开启一个 MessagePack 整数。
///
/// 正 fixint、`uint8`/`uint16`/`uint32`/`uint64`。负载为有符号或浮点时由
/// `mp_denco` 的整数 parser 报类型错误。
pub(crate) const fn is_uint_tag_(tag: u8) -> bool {
    matches!(tag, 0x00..=0x7f | 0xcc..=0xcf)
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 设备读写
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把 `buf` 的全部字节写进 `tx`。
pub(crate) async fn write_all_async_<W, K>(
    tx: &mut W,
    mut buf: &[u8],
    cancel: K,
) -> Result<(), MessagingError>
where
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    while !buf.is_empty() {
        let demand = Demand::no_more_than(buf.len());
        let write_fut = tx.write_async(&demand).into_future();
        let Result::Ok(mut res) = write_fut.ok_or(cancel.child_token().cancellation()).await else {
            return Result::Err(MessagingError::Cancelled);
        };
        let moved = {
            let Option::Some(segm) = res.as_mut().pick_left() else {
                return match res.pick_right() {
                    Option::Some(err) => Result::Err(MessagingError::driver(err)),
                    Option::None => Result::Err(MessagingError::Contract),
                };
            };
            // `&[u8]` 本身就是 `IntoSegmRef` 源；`move_items_from` 会跨目标段的
            // 多个连续片搬运，不必自己拆 `first_segm_mut`。
            segm.move_items_from(buf)
        };
        if moved == 0usize {
            return Result::Err(MessagingError::Contract);
        }
        buf = &buf[moved..];
    }
    Result::Ok(())
}

/// 把一个 length-prefixed map 头写进 `tx`。
pub(crate) async fn write_map_header_async_<W, K>(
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
        return write_all_async_(tx, &[K_MP_MAP16, head[0], head[1]], cancel).await;
    }
    let head = u32::try_from(count)
        .map_err(|_| MessagingError::Contract)?
        .to_be_bytes();
    write_all_async_(
        tx,
        &[K_MP_MAP32, head[0], head[1], head[2], head[3]],
        cancel,
    )
    .await
}

/// 从已经读掉的首字节继续读出 map 的 entry 数。
pub(crate) async fn read_map_len_async_<R, K>(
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
            read_exact_into_async_(rx, &mut head, cancel).await?;
            Result::Ok(u16::from_be_bytes(head) as usize)
        }
        K_MP_MAP32 => {
            let mut head = [0u8; 4usize];
            read_exact_into_async_(rx, &mut head, cancel).await?;
            Result::Ok(u32::from_be_bytes(head) as usize)
        }
        other => Result::Err(MessagingError::BadTag { tag: other }),
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 产品机驱动
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

fn format_config_() -> MpFormatConfig {
    MpFormatConfig::map_tag_default()
}

fn map_decode_err_<TyIo>(
    err: DriverError<mp_denco::message::MpMessageDecodeError, TyIo>,
) -> MessagingError
where
    TyIo: Display,
{
    match err {
        DriverError::Machine(err) => MessagingError::Decode(err),
        DriverError::Io(err) => MessagingError::driver(err),
        DriverError::Cancelled => MessagingError::Cancelled,
        DriverError::UnexpectedEof { .. } => MessagingError::UnexpectedEof,
        DriverError::Contract => MessagingError::Contract,
    }
}

fn map_encode_err_<TyIo>(err: DriverError<mp_denco::MpEncodeError, TyIo>) -> MessagingError
where
    TyIo: Display,
{
    match err {
        DriverError::Machine(err) => MessagingError::Encode(err),
        DriverError::Io(err) => MessagingError::driver(err),
        DriverError::Cancelled => MessagingError::Cancelled,
        DriverError::UnexpectedEof { .. } => MessagingError::UnexpectedEof,
        DriverError::Contract => MessagingError::Contract,
    }
}

/// 从 `rx` 读并解码**恰好一个**完整值。
pub(crate) async fn decode_value_async_<R, P, K>(
    rx: &mut R,
    parser: P,
    cancel: K,
) -> Result<P::Output, MessagingError>
where
    R: TrBuffRead<u8>,
    P: TrMessageDecoder,
    K: TrCancellationToken,
{
    decode_value_with_prefix_async_(rx, parser, Option::None, cancel).await
}

/// 同上，但第一个 tag 字节已经由调用方从 `rx` 读掉，作为 `prefix` 预喂给 parser。
///
/// 这是未标记联合的分派点：格式层先看首字节决定形状，再把同一个字节交给对应
/// parser 的状态机，避免为了「回退一个字节」而要求设备支持 peek。
pub(crate) async fn decode_value_with_prefix_async_<R, P, K>(
    rx: &mut R,
    parser: P,
    prefix: Option<u8>,
    cancel: K,
) -> Result<P::Output, MessagingError>
where
    R: TrBuffRead<u8>,
    P: TrMessageDecoder,
    K: TrCancellationToken,
{
    let mut decoder = MpDecoder::new(parser, format_config_());
    if let Option::Some(byte) = prefix {
        let status = {
            let mut machine = decoder.machine();
            machine.feed(&[byte]).map_err(MessagingError::Decode)?
        };
        if status.total_consumed().is_some() {
            return decoder
                .try_into_output()
                .map_err(|_| MessagingError::Incomplete);
        }
    }
    let result = rx
        .decode_async(decoder)
        .may_cancel_with(cancel)
        .await
        .map_err(map_decode_err_)?;
    Result::Ok(result)
}

/// 把一个值编码进 `tx`，返回累计写出的字节数。
pub(crate) async fn encode_value_async_<'v, W, G, T, K>(
    tx: &mut W,
    generator: G,
    cancel: K,
) -> Result<usize, MessagingError>
where
    W: TrBuffWrite<u8>,
    G: TrMessageEncoder<'v>,
    T: Sized,
    K: TrCancellationToken,
{
    let mut encoder = MpEncoder::new(generator, format_config_());
    tx.encode_async::<_, T>(&mut encoder)
        .may_cancel_with(cancel)
        .await
        .map_err(map_encode_err_)
}

/// 把一个字符串编码成 MessagePack `str`，写进一个新的 `A` 分配的 `Vec`。
///
/// 长度头最多 5 字节（`str32`），因此一次性按 `text.len() + 5` 预留即可；这里
/// 直接把 `mp_denco` 的 [`StrEncoder`](mp_denco::en::StrEncoder) 状态机喂满一个
/// 内存缓冲，不涉及任何 IO。
pub(crate) fn encode_str_in_<A>(text: &str, alloc: A) -> Vec<u8, A>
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
// 叶子类型状态机
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// `u8` 的解码状态机（访问方法位）。
#[derive(Debug)]
pub(crate) struct U8Parser {
    got_: Option<u8>,
}

impl U8Parser {
    pub(crate) const fn new_() -> Self {
        U8Parser { got_: Option::None }
    }
}

impl TrMessageDecoder for U8Parser {
    type Output = u8;

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn start(&self) -> DecodeAction {
        DecodeAction::NeedValue {
            kind: TokenKind::U8,
        }
    }

    fn on_event(&mut self, event: TokenEvent<'_>) -> Result<DecodeAction, TrMessageError> {
        match event {
            TokenEvent::Value {
                kind: TokenKind::U8,
                value: ValueRef::U8(value),
            } => {
                self.got_ = Option::Some(value);
                Result::Ok(DecodeAction::Done)
            }
            _ => Result::Err(TrMessageError::WrongType),
        }
    }

    fn finish(self) -> Result<Self::Output, Self> {
        match self.got_ {
            Option::Some(value) => Result::Ok(value),
            Option::None => Result::Err(self),
        }
    }
}

/// `u16` 的解码状态机（状态码、数字头键、数字头值）。
#[derive(Debug)]
pub(crate) struct U16Parser {
    got_: Option<u16>,
}

impl U16Parser {
    pub(crate) const fn new_() -> Self {
        U16Parser { got_: Option::None }
    }
}

impl TrMessageDecoder for U16Parser {
    type Output = u16;

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn start(&self) -> DecodeAction {
        DecodeAction::NeedValue {
            kind: TokenKind::U16,
        }
    }

    fn on_event(&mut self, event: TokenEvent<'_>) -> Result<DecodeAction, TrMessageError> {
        match event {
            TokenEvent::Value {
                kind: TokenKind::U16,
                value: ValueRef::U16(value),
            } => {
                self.got_ = Option::Some(value);
                Result::Ok(DecodeAction::Done)
            }
            _ => Result::Err(TrMessageError::WrongType),
        }
    }

    fn finish(self) -> Result<Self::Output, Self> {
        match self.got_ {
            Option::Some(value) => Result::Ok(value),
            Option::None => Result::Err(self),
        }
    }
}

/// MessagePack `str` 的解码状态机，输出由 `A` 分配的 [`abs_str::String`]。
#[derive(Debug)]
pub(crate) struct StrParser<A: Allocator> {
    alloc_: A,
    got_: Option<abs_str::str_alloc::String<A>>,
}

impl<A> StrParser<A>
where
    A: Allocator,
{
    pub(crate) const fn new_(alloc: A) -> Self {
        StrParser {
            alloc_: alloc,
            got_: Option::None,
        }
    }
}

impl<A> TrMessageDecoder for StrParser<A>
where
    A: Allocator + Clone,
{
    type Output = abs_str::str_alloc::String<A>;

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn start(&self) -> DecodeAction {
        DecodeAction::NeedValue {
            kind: TokenKind::String,
        }
    }

    fn on_event(&mut self, event: TokenEvent<'_>) -> Result<DecodeAction, TrMessageError> {
        match event {
            TokenEvent::Value {
                kind: TokenKind::String,
                value: ValueRef::String(text),
            } => {
                self.got_ = Option::Some(abs_str::str_alloc::String::from_str_in(
                    text,
                    self.alloc_.clone(),
                ));
                Result::Ok(DecodeAction::Done)
            }
            _ => Result::Err(TrMessageError::WrongType),
        }
    }

    fn finish(self) -> Result<Self::Output, Self> {
        match self.got_ {
            Option::Some(value) => Result::Ok(value),
            Option::None => Result::Err(self),
        }
    }
}

/// 头键（`U16OrStr`）的解码状态机：用 denco 的叶子级无 tag 联合原语。
///
/// `NeedValueOneOf { U16 | STRING }` 让 token 层按首 tag 收敛到具体 kind：
/// 整数 tag（positive fixint / `uint8..64`）走 `U16`，str tag 走 `String`。
/// 调用方不再需要先读首字节、再按 tag 分支、再把同一个字节预喂给解析器。
///
/// 整数键的 wire 就是 MessagePack 整数本身，字符串键就是 MessagePack 字符串；
/// 这里**不写**任何变体 tag（见 `wire_.rs` 的 `u16_or_str_*_has_no_tag_` 测试）。
#[derive(Debug)]
pub(crate) struct KeyParser<A: Allocator> {
    alloc_: A,
    got_: Option<U16OrStr<abs_str::str_alloc::String<A>>>,
}

impl<A> KeyParser<A>
where
    A: Allocator,
{
    pub(crate) const fn new_(alloc: A) -> Self {
        KeyParser {
            alloc_: alloc,
            got_: Option::None,
        }
    }
}

impl<A> TrMessageDecoder for KeyParser<A>
where
    A: Allocator + Clone,
{
    type Output = U16OrStr<abs_str::str_alloc::String<A>>;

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
                self.got_ = Option::Some(U16OrStr::U16(value));
                Result::Ok(DecodeAction::Done)
            }
            TokenEvent::Value {
                kind: TokenKind::String,
                value: ValueRef::String(text),
            } => {
                self.got_ = Option::Some(U16OrStr::Str(abs_str::str_alloc::String::from_str_in(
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
            Option::Some(value) => Result::Ok(value),
            Option::None => Result::Err(self),
        }
    }
}

/// `[type_id(u32), bin]` 的解码状态机；输出 `(type_id, 已分配的字节流)`。
#[derive(Debug)]
pub(crate) struct ObjParser<A: Allocator> {
    alloc_: A,
    type_id_: Option<u32>,
    data_: Option<Vec<u8, A>>,
    state_: ObjParseState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjParseState {
    Start,
    TypeId,
    Data,
    End,
}

impl<A> ObjParser<A>
where
    A: Allocator,
{
    pub(crate) const fn new_(alloc: A) -> Self {
        ObjParser {
            alloc_: alloc,
            type_id_: Option::None,
            data_: Option::None,
            state_: ObjParseState::Start,
        }
    }
}

impl<A> TrMessageDecoder for ObjParser<A>
where
    A: Allocator + Clone,
{
    type Output = (u32, Vec<u8, A>);

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn start(&self) -> DecodeAction {
        DecodeAction::NeedSeqBegin
    }

    fn on_event(&mut self, event: TokenEvent<'_>) -> Result<DecodeAction, TrMessageError> {
        match (self.state_, event) {
            (ObjParseState::Start, TokenEvent::SeqBegin { count }) => {
                if let Option::Some(count) = count
                    && count != 2usize
                {
                    return Result::Err(TrMessageError::CountMismatch);
                }
                self.state_ = ObjParseState::TypeId;
                Result::Ok(DecodeAction::NeedElemOrEnd {
                    elem: ElemKind::Value(TokenKind::U32),
                    allow_null: false,
                })
            }
            (
                ObjParseState::TypeId,
                TokenEvent::Value {
                    kind: TokenKind::U32,
                    value: ValueRef::U32(value),
                },
            ) => {
                self.type_id_ = Option::Some(value);
                self.state_ = ObjParseState::Data;
                Result::Ok(DecodeAction::NeedElemOrEnd {
                    elem: ElemKind::Value(TokenKind::Bytes),
                    allow_null: false,
                })
            }
            (
                ObjParseState::Data,
                TokenEvent::Value {
                    kind: TokenKind::Bytes,
                    value: ValueRef::Bytes(bytes),
                },
            ) => {
                let mut data = Vec::with_capacity_in(bytes.len(), self.alloc_.clone());
                data.extend_from_slice(bytes);
                self.data_ = Option::Some(data);
                self.state_ = ObjParseState::End;
                Result::Ok(DecodeAction::NeedElemOrEnd {
                    elem: ElemKind::Value(TokenKind::Bytes),
                    allow_null: false,
                })
            }
            (ObjParseState::End, TokenEvent::SeqEnd) => {
                self.state_ = ObjParseState::Start;
                Result::Ok(DecodeAction::Done)
            }
            (_, TokenEvent::Value { .. }) => Result::Err(TrMessageError::WrongType),
            _ => Result::Err(TrMessageError::UnexpectedToken),
        }
    }

    fn finish(self) -> Result<Self::Output, Self> {
        let ObjParser {
            alloc_,
            type_id_,
            data_,
            state_,
        } = self;
        match (type_id_, data_) {
            (Option::Some(type_id), Option::Some(data)) => Result::Ok((type_id, data)),
            (type_id_, data_) => Result::Err(ObjParser {
                alloc_,
                type_id_,
                data_,
                state_,
            }),
        }
    }
}

/// `u8` 的编码状态机。
#[derive(Debug)]
pub(crate) struct U8Gen {
    value_: u8,
    done_: bool,
}

impl U8Gen {
    pub(crate) const fn new_(value: u8) -> Self {
        U8Gen {
            value_: value,
            done_: false,
        }
    }
}

impl<'v> TrMessageEncoder<'v> for U8Gen {
    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn next(&mut self) -> EncodeAction<'v> {
        if self.done_ {
            EncodeAction::Done
        } else {
            EncodeAction::WriteValue {
                kind: TokenKind::U8,
                value: ValueRef::U8(self.value_),
            }
        }
    }

    fn ack(&mut self, ack: EncodeAck) {
        if ack == EncodeAck::Value {
            self.done_ = true;
        }
    }
}

/// `u16` 的编码状态机。
#[derive(Debug)]
pub(crate) struct U16Gen {
    value_: u16,
    done_: bool,
}

impl U16Gen {
    pub(crate) const fn new_(value: u16) -> Self {
        U16Gen {
            value_: value,
            done_: false,
        }
    }
}

impl<'v> TrMessageEncoder<'v> for U16Gen {
    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn next(&mut self) -> EncodeAction<'v> {
        if self.done_ {
            EncodeAction::Done
        } else {
            EncodeAction::WriteValue {
                kind: TokenKind::U16,
                value: ValueRef::U16(self.value_),
            }
        }
    }

    fn ack(&mut self, ack: EncodeAck) {
        if ack == EncodeAck::Value {
            self.done_ = true;
        }
    }
}

/// `str` 的编码状态机。
#[derive(Debug)]
pub(crate) struct StrGen<'v> {
    text_: &'v str,
    done_: bool,
}

impl<'v> StrGen<'v> {
    pub(crate) const fn new_(text: &'v str) -> Self {
        StrGen {
            text_: text,
            done_: false,
        }
    }
}

impl<'v> TrMessageEncoder<'v> for StrGen<'v> {
    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn next(&mut self) -> EncodeAction<'v> {
        if self.done_ {
            EncodeAction::Done
        } else {
            EncodeAction::WriteValue {
                kind: TokenKind::String,
                value: ValueRef::String(self.text_),
            }
        }
    }

    fn ack(&mut self, ack: EncodeAck) {
        if ack == EncodeAck::Value {
            self.done_ = true;
        }
    }
}

/// `[type_id(u32), bin]` 的编码状态机。
#[derive(Debug)]
pub(crate) struct ObjGen<'v> {
    type_id_: u32,
    data_: &'v [u8],
    state_: ObjGenState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjGenState {
    Start,
    TypeId,
    Data,
    End,
    Done,
}

impl<'v> ObjGen<'v> {
    pub(crate) const fn new_(type_id: u32, data: &'v [u8]) -> Self {
        ObjGen {
            type_id_: type_id,
            data_: data,
            state_: ObjGenState::Start,
        }
    }
}

impl<'v> TrMessageEncoder<'v> for ObjGen<'v> {
    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn next(&mut self) -> EncodeAction<'v> {
        match self.state_ {
            ObjGenState::Start => EncodeAction::WriteSeqBegin { count: 2usize },
            ObjGenState::TypeId => EncodeAction::WriteValue {
                kind: TokenKind::U32,
                value: ValueRef::U32(self.type_id_),
            },
            ObjGenState::Data => EncodeAction::WriteValue {
                kind: TokenKind::Bytes,
                value: ValueRef::Bytes(self.data_),
            },
            ObjGenState::End => EncodeAction::WriteSeqEnd,
            ObjGenState::Done => EncodeAction::Done,
        }
    }

    fn ack(&mut self, ack: EncodeAck) {
        match (self.state_, ack) {
            (ObjGenState::Start, EncodeAck::SeqBegin) => self.state_ = ObjGenState::TypeId,
            (ObjGenState::TypeId, EncodeAck::Value) => self.state_ = ObjGenState::Data,
            (ObjGenState::Data, EncodeAck::Value) => self.state_ = ObjGenState::End,
            (ObjGenState::End, EncodeAck::SeqEnd) => self.state_ = ObjGenState::Done,
            _ => {}
        }
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 测试
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;

    use abs_buff::{SliceBuffRead, SliceBuffWrite};

    use super::*;
    use crate::x_deps::abs_cancel::NonCancellableToken;

    /// 立即完成的测试执行器：所有设备都是内存切片，会一直 `Ready`。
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

    /// 验证 `u8` / `u16` / `str` 状态机的往返。
    /// Verify round-trips of the `u8` / `u16` / `str` state machines.
    ///
    /// - 目标 / Goal：三类叶子值编码后再解码得到原值。
    /// - 手段 / Method：用 `SliceBuffWrite` 编码、`SliceBuffRead` 解码。
    /// - 判定 / Criteria：解码结果与原值相等，且写出的字节数等于编码器报告的字节数。
    ///   / The decoded values equal the originals and the written byte counts match.
    #[test]
    fn leaf_machines_roundtrip_() {
        let mut storage = [0u8; 64usize];
        let consumed = {
            let mut sink = SliceBuffWrite::new(&mut storage[..]);
            block_on_(encode_value_async_::<_, _, u8, _>(
                &mut sink,
                U8Gen::new_(7u8),
                NonCancellableToken::new(),
            ))
            .expect("编码 u8 应当成功")
        };
        assert_eq!(consumed, 1usize);
        assert_eq!(storage[0usize], 0x07u8);

        let wire = [0x07u8, 0xcc, 0x2a, 0xa2, b'o', b'k'];
        let mut src = SliceBuffRead::new(&wire[..]);
        let value = block_on_(decode_value_async_(
            &mut src,
            U8Parser::new_(),
            NonCancellableToken::new(),
        ))
        .expect("解码 u8");
        assert_eq!(value, 7u8);

        let value = block_on_(decode_value_async_(
            &mut src,
            U16Parser::new_(),
            NonCancellableToken::new(),
        ))
        .expect("解码 u16");
        assert_eq!(value, 42u16);

        let text = block_on_(decode_value_async_(
            &mut src,
            StrParser::new_(Global),
            NonCancellableToken::new(),
        ))
        .expect("解码 str");
        assert_eq!(&*text, "ok");

        let mut storage = [0u8; 3usize];
        let consumed = {
            let mut sink = SliceBuffWrite::new(&mut storage[..]);
            block_on_(encode_value_async_::<_, _, u16, _>(
                &mut sink,
                U16Gen::new_(200u16),
                NonCancellableToken::new(),
            ))
            .expect("编码 u16")
        };
        assert_eq!(consumed, 2usize);
        assert_eq!(&storage[..consumed], &[0xcc, 0xc8]);
    }

    /// 验证字符串编码 helper 产出可被同一套状态机解回的 MessagePack `str`。
    /// Verify `encode_str_in_` produces a MessagePack `str` that the same machine decodes.
    ///
    /// - 目标 / Goal：`from_text` 使用的同步编码与产品机解码互逆。
    /// - 手段 / Method：把 `encode_str_in_` 的结果交给 `StrParser`。
    /// - 判定 / Criteria：解出的文本与输入一致，字节数与 MP 长度头一致。
    ///   / The decoded text equals the input and the length matches the MP header.
    #[test]
    fn encode_str_in_roundtrip_() {
        let encoded = encode_str_in_("denco 🚀", Global);
        let mut src = SliceBuffRead::new(&encoded[..]);
        let decoded = block_on_(decode_value_async_(
            &mut src,
            StrParser::new_(Global),
            NonCancellableToken::new(),
        ))
        .expect("解码编码结果");
        assert_eq!(&*decoded, "denco 🚀");
    }

    /// 验证 `[type_id, bin]` 对象值的往返。
    /// Verify the `[type_id, bin]` object round-trip.
    ///
    /// - 目标 / Goal：两元素数组被编码成 `0x92` + `u32` + `bin`，并可解回。
    /// - 手段 / Method：用 `ObjGen` 编码、`ObjParser` 解码。
    /// - 判定 / Criteria：`type_id` 与字节流一致，首字节是 `0x92`。
    ///   / The type id and bytes match and the first byte is `0x92`.
    #[test]
    fn obj_roundtrip_() {
        let mut storage = [0u8; 32usize];
        let consumed = {
            let mut sink = SliceBuffWrite::new(&mut storage[..]);
            block_on_(encode_value_async_::<_, _, (), _>(
                &mut sink,
                ObjGen::new_(0x1234u32, b"v"),
                NonCancellableToken::new(),
            ))
            .expect("编码对象头")
        };
        assert!(consumed > 0usize);
        assert_eq!(storage[0usize], K_MP_FIXARRAY2);

        let mut src = SliceBuffRead::new(&storage[..consumed]);
        let (type_id, data) = block_on_(decode_value_async_(
            &mut src,
            ObjParser::new_(Global),
            NonCancellableToken::new(),
        ))
        .expect("解码对象头");
        assert_eq!(type_id, 0x1234u32);
        assert_eq!(&data[..], b"v");
    }
}
