//! 前缀的线格式：**四个入口，一套格式**。
//!
//! | 方向 | 线上顺序 | 入口 |
//! | --- | --- | --- |
//! | 客户端发请求 | `access_method → location → headers` | [`write_request_prefix_async`] |
//! | 服务端收请求 | 同上 | [`read_request_prefix_in_async`] |
//! | 服务端发回复 | `status → headers` | [`write_response_prefix_async`] |
//! | 客户端收回复 | 同上 | [`read_response_prefix_in_async`] |
//!
//! 每个值都是一个**连续的 MessagePack 值**，不额外包一层数组或结构体：把三个值装进
//! 元组会多写一个数组头，直接改变线上字节。头表本身是「数字或字符串键 → 数字或
//! `[type_id, bin]` 值」的映射，没有头时写 `nil`。
//!
//! # 编解码分工
//!
//! - 每个叶子值的字节由 `mp_denco` 的产品机（[`MpDecoder`] / [`MpEncoder`]）与
//!   `abs_denco` 内置的叶子 `TrEncode` / `TrDecode` 状态机负责；本模块不再手写
//!   `u8` / `u16` / `str` 的 Gen / Parser（denco issue #26 方案 A + B）；
//! - MPTP 特有的部分——三个 / 两个连续值、`nil` 与 map 头的帧化、头表键值的
//!   **未标记联合**——由本模块的格式适配层负责。denco v0.2 明确把 untagged
//!   复合划给格式 / 适配层，而不是消息层原语；头键的 `uint16 | str` 叶子联合由
//!   `num_or_str_` 的 `NeedValueOneOf` 子机承担。
//!
//! # 两个解码入口族
//!
//! - [`read_request_prefix_in_async`] / [`read_response_prefix_in_async`] 返回
//!   allocator 为 `&'alloc A` 的前缀，不能活过调用方给的 arena；
//! - [`read_request_prefix_with_async`] / [`read_response_prefix_with_async`] 返回
//!   **拥有** allocator `A` 的前缀，适合 `Arc` / `BumpListAlloc` 这类可克隆句柄。
//!
//! 两类都要求调用者显式提供 arena；本 crate 不提供解码到 `Global` 的隐式入口。
//!
//! # `wire_`: the prefix wire format
//!
//! Requests are `method → location → headers`; responses are `status → headers`, each as a
//! **separate** MessagePack value. Every decode entry takes a caller-supplied arena.

use alloc::alloc::Global;
use core::{
    alloc::{Allocator, AllocatorClone},
    fmt::Display,
    future::Future,
};

use abs_buff::{IncompleteError, TrBuffRead, TrBuffWrite};
use abs_cancel::TrCancellationToken;
use abs_denco::{
    TrDecode, TrEncode,
    de::{TrDecodeMachine, TrDecoder},
    driver::{
        DriverError,
        buffex::{TrMayCancel, XtBuffReadDecode, XtBuffWriteEncode},
    },
    message::{DecodeCtx, TrMessageDecoder},
};
use abs_mptp::{
    messaging::{TrRequestPrefix, TrResponsePrefix},
    spec::{
        Status, StdHeaderKey, StdHeaderVal, TrNumOrObj, TrNumOrStr, TrTypedEnvelope,
        access_method::AccessMethod,
    },
};
use gen_mcf2::gen_may_cancel_future;
use mp_denco::message::{MpDecoder, MpEncoder, MpFormatConfig};

use crate::{
    error_::MessagingError,
    headers_::{HeaderKey, HeaderVal, Headers, ObjEnvelope, TrHeadersIter},
    prefix_::{RequestPrefix, ResponsePrefix},
    x_deps::{abs_buff, abs_cancel},
};

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 线上取值 ↔ 本端取值
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把线上的方法位还原成本端的方法值。
const fn method_from_u8_(code: u8) -> Option<AccessMethod> {
    let method = match code {
        0 => AccessMethod::Head,
        0b0000_0001 => AccessMethod::View,
        0b0000_0010 => AccessMethod::Post,
        0b0000_0100 => AccessMethod::Drop,
        0b0001_0000 => AccessMethod::Push,
        0b0010_0000 => AccessMethod::Pull,
        0b0100_0000 => AccessMethod::Call,
        _ => return Option::None,
    };
    Option::Some(method)
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// MessagePack 帧标记、叶子状态机与产品机驱动
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// MessagePack 的 `nil`。
const K_MP_NIL: u8 = 0xc0;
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

/// 前缀里所有 MP 值共用的格式配置。
///
/// `ObjEnvelope<A>` 是两字段 struct，只有 array 布局才得到协议要求的
/// `[type_id, bin]`；叶子值（方法 / 状态 / 位置 / 头键）不受布局影响。
fn format_config_() -> MpFormatConfig {
    MpFormatConfig::array_compat()
}

/// 把解码驱动错误映射成前缀错误。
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

/// 把编码驱动错误映射成前缀错误。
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

/// 读一个字节。
async fn read_byte_async_<R, K>(rx: &mut R, cancel: K) -> Result<u8, MessagingError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let mut byte = [0u8; 1usize];
    crate::limited::read_exact_into_async_(rx, &mut byte, cancel).await?;
    Result::Ok(byte[0usize])
}

/// 把 `buf` 的全部字节写进 `tx`。
///
/// 全量写的主体由 [`TrBuffWrite::write_all_async`] 承担；这里只把它的
/// [`IncompleteError`] 适配成前缀错误：取消与设备错误分开，设备未报错却写不动
/// 属于驱动契约违规。
async fn write_all_async_<W, K>(tx: &mut W, buf: &[u8], cancel: K) -> Result<(), MessagingError>
where
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    match tx
        .write_all_async(buf)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(_) => Result::Ok(()),
        Result::Err(IncompleteError::Io { err, .. }) => {
            if cancel.is_cancelled() {
                Result::Err(MessagingError::Cancelled)
            } else {
                Result::Err(MessagingError::driver(err))
            }
        }
        Result::Err(IncompleteError::Unsatisfied { .. }) => Result::Err(MessagingError::Contract),
    }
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

/// 用 `T` 自己的 [`TrEncode`] 机器把一个值以 MessagePack 格式编码进 `tx`，返回累计
/// 写出的字节数。
///
/// 源值类型由实参唯一决定，生成器由 [`TrEncode::encoder_with_ctx`] 提供；产品机
/// [`MpEncoder`] 只实现 `TrEncoder<G::Value>`，因此这里既不需要 turbofish，也无法把
/// 生成器和源值类型写错。内置叶子（`u8` / `u16` / `&str` / `abs_str::String<A>` …）
/// 与 `#[derive(Encode)]` 类型走同一条入口。
async fn encode_value_async_<'v, T, W, K>(
    tx: &mut W,
    value: &'v T,
    cancel: K,
) -> Result<usize, MessagingError>
where
    T: TrEncode + 'v,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    let generator = value.encoder_with_ctx(format_config_().message);
    let mut encoder = MpEncoder::new(generator, format_config_());
    tx.encode_async(&mut encoder)
        .may_cancel_with(cancel)
        .await
        .map_err(map_encode_err_)
}

/// 从 `rx` 读并解码**恰好一个**完整值。
async fn decode_value_async_<R, P, K>(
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
/// 这是 `u16 | [type_id, bin]` 未标记联合的分派点：格式层先看首字节决定形状，
/// 再把同一个字节交给对应 parser 的状态机，避免要求设备支持 peek。
async fn decode_value_with_prefix_async_<R, P, K>(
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
    rx.decode_async(decoder)
        .may_cancel_with(cancel)
        .await
        .map_err(map_decode_err_)
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 头表
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 写出一张非空头表的 map 帧与全部条目。
///
/// `nil` 帧化由前缀写侧决定。键 / 值完全通过 [`TrHeadersIter`] 与 `abs_mptp` 的
/// `TrNumOrStr` / `TrNumOrObj` 契约取出，因此本函数不依赖 [`Headers`] 这一具体实现：
/// 头键写裸整数或字符串，头值写裸整数或 `[type_id(u32), bin]`，都不写变体 tag。
async fn write_headers_async_<H, W, K>(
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

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 写侧扩展 trait
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 请求前缀的写侧扩展：任何 [`TrRequestPrefix`] 只要头表实现 [`TrHeadersIter`]，
/// 就能按 MPTP 线格式写出。
///
/// 这是「扩展方法」风格的 trait：调用方无需把前缀转成本 crate 的 [`RequestPrefix`]。
/// 解码侧仍是本 crate 的两个具体类型（前缀的读入需要 arena 与具体 allocator，
/// 由 [`read_request_prefix_in_async`] / [`read_request_prefix_with_async`] 承担）。
///
/// # Examples
///
/// ```
/// use std::alloc::Global;
///
/// use mptp_wire::x_deps::{
///     abs_buff::TrBuffWrite,
///     abs_cancel::NonCancellableToken,
///     abs_mptp::spec::access_method::AccessMethod,
/// };
/// use mptp_wire::{RequestPrefix, TrRequestPrefixWrite};
///
/// async fn demo(tx: &mut impl TrBuffWrite<u8>) {
///     let prefix = RequestPrefix::new_in(AccessMethod::View, "/x", Global);
///     prefix
///         .write_prefix_async(tx, NonCancellableToken::new())
///         .await
///         .expect("请求前缀应当写出");
/// }
/// ```
///
/// A request-prefix write extension: any [`TrRequestPrefix`] whose header map implements
/// [`TrHeadersIter`] can be written in MPTP wire order.
pub trait TrRequestPrefixWrite: TrRequestPrefix {
    /// 按 `access_method → location → headers` 写出本前缀。
    ///
    /// 三个部分各是一个独立的顶层 MessagePack 值；`headers()` 为 `None` 时写
    /// MessagePack `nil`，而不是空 map。
    ///
    /// # Errors
    ///
    /// 编码失败、写子流失败，或等待期间被取消时返回 [`MessagingError`]。
    fn write_prefix_async<'f, W, K>(
        &'f self,
        tx: &'f mut W,
        cancel: K,
    ) -> impl Future<Output = Result<(), MessagingError>>
    where
        W: TrBuffWrite<u8>,
        K: TrCancellationToken,
        Self::Headers<'f>: TrHeadersIter,
    {
        async move {
            let method_code = self.method() as u8;
            let location = self.location();
            encode_value_async_(tx, &method_code, cancel.child_token()).await?;
            encode_value_async_(tx, &location, cancel.child_token()).await?;
            match self.headers() {
                Option::Some(headers) => {
                    write_headers_async_(headers, tx, cancel).await?;
                }
                Option::None => {
                    write_all_async_(tx, &[K_MP_NIL], cancel).await?;
                }
            }
            Result::Ok(())
        }
    }
}

impl<P> TrRequestPrefixWrite for P where P: TrRequestPrefix {}

/// 回复前缀的写侧扩展：任何 [`TrResponsePrefix`] 只要头表实现 [`TrHeadersIter`]，
/// 就能按 MPTP 线格式写出。
///
/// 解码侧仍是本 crate 的具体 [`ResponsePrefix`]，理由同 [`TrRequestPrefixWrite`]。
///
/// A response-prefix write extension: any [`TrResponsePrefix`] whose header map implements
/// [`TrHeadersIter`] can be written in MPTP wire order.
pub trait TrResponsePrefixWrite: TrResponsePrefix {
    /// 按 `status → headers` 写出本前缀。
    ///
    /// 两个部分各是一个独立的顶层 MessagePack 值；`headers()` 为 `None` 时写
    /// MessagePack `nil`，而不是空 map。
    ///
    /// # Errors
    ///
    /// 编码失败、写子流失败，或等待期间被取消时返回 [`MessagingError`]。
    fn write_prefix_async<'f, W, K>(
        &'f self,
        tx: &'f mut W,
        cancel: K,
    ) -> impl Future<Output = Result<(), MessagingError>>
    where
        W: TrBuffWrite<u8>,
        K: TrCancellationToken,
        Self::Headers<'f>: TrHeadersIter,
    {
        async move {
            let status_code = self.status().inner();
            encode_value_async_(tx, &status_code, cancel.child_token()).await?;
            match self.headers() {
                Option::Some(headers) => {
                    write_headers_async_(headers, tx, cancel).await?;
                }
                Option::None => {
                    write_all_async_(tx, &[K_MP_NIL], cancel).await?;
                }
            }
            Result::Ok(())
        }
    }
}

impl<P> TrResponsePrefixWrite for P where P: TrResponsePrefix {}

/// 读一张头表；线上是 `nil` 时返回 `None`。
async fn read_headers_async_<A, R, K>(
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

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 请求前缀
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把请求前缀按 `access_method → location → headers` 写出去。
///
/// 返回的 future 在 `.may_cancel_with(token)` 之后才携带取消令牌。
///
/// # Errors
///
/// 编码失败、写子流失败，或等待期间被取消时返回 [`MessagingError`]。
pub fn write_request_prefix_async<'f, A, W>(
    prefix: &'f RequestPrefix<A>,
    tx: &'f mut W,
) -> WriteRequestPrefixAsync<'f, 'f, A, W>
where
    A: AllocatorClone,
    W: 'f + TrBuffWrite<u8>,
{
    WriteRequestPrefixAsync::new(prefix, tx)
}

/// [`write_request_prefix_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(WriteRequestPrefix, pub, new(pub(crate)))]
async fn write_request_prefix_async_<'f, A, W, K>(
    prefix: &'f RequestPrefix<A>,
    tx: &'f mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    A: AllocatorClone,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    <RequestPrefix<A> as TrRequestPrefixWrite>::write_prefix_async(prefix, tx, cancel).await
}

/// 从接收半边解出一个请求前缀，所有堆内存都由 `arena` 分配。
///
/// 返回的前缀 allocator 是 `&'alloc A`，因此它不能活过 `arena`。
///
/// # Errors
///
/// 报文不是合法编码、方法位不可识别、对端提前关闭，或读子流失败时返回错误。
pub fn read_request_prefix_in_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadRequestPrefixInAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: Allocator + 'alloc,
    'alloc: 'f,
{
    ReadRequestPrefixInAsync::new(rx, arena)
}

/// [`read_request_prefix_in_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadRequestPrefixIn, pub, new(pub(crate)))]
async fn read_request_prefix_in_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<RequestPrefix<&'alloc A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: Allocator + 'alloc,
    K: TrCancellationToken,
{
    let method_ = read_method_async_(rx, cancel.child_token()).await?;
    let location_ = decode_value_async_(
        rx,
        <abs_str::String<&'alloc A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            arena,
        )),
        cancel.child_token(),
    )
    .await?;
    let headers_ = read_headers_async_(rx, &arena, cancel).await?;
    Result::Ok(RequestPrefix::from_parts_(method_, location_, headers_))
}

/// 从接收半边解出一个请求前缀，所有堆内存都由 `arena` 分配，但返回**拥有** allocator
/// `A` 的前缀。
///
/// # Errors
///
/// 同 [`read_request_prefix_in_async`]。
pub fn read_request_prefix_with_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadRequestPrefixWithAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
{
    ReadRequestPrefixWithAsync::new(rx, arena)
}

/// [`read_request_prefix_with_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadRequestPrefixWith, pub, new(pub(crate)))]
async fn read_request_prefix_with_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<RequestPrefix<A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
    'alloc: 'f,
    K: TrCancellationToken,
{
    let method_ = read_method_async_(rx, cancel.child_token()).await?;
    let location_ = decode_value_async_(
        rx,
        <abs_str::String<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            arena.clone(),
        )),
        cancel.child_token(),
    )
    .await?;
    let headers_ = read_headers_async_(rx, arena, cancel).await?;
    Result::Ok(RequestPrefix::from_parts_(method_, location_, headers_))
}

/// 读访问方法位并还原成 [`AccessMethod`]。
async fn read_method_async_<R, K>(rx: &mut R, cancel: K) -> Result<AccessMethod, MessagingError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let code = decode_value_async_(
        rx,
        <u8 as TrDecode>::decoder_with_ctx(DecodeCtx::value(format_config_().message, Global)),
        cancel,
    )
    .await?;
    method_from_u8_(code).ok_or(MessagingError::UnknownMethod { code })
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 回复前缀
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 把回复前缀按 `status → headers` 写出去。
///
/// # Errors
///
/// 编码失败、写子流失败，或等待期间被取消时返回 [`MessagingError`]。
pub fn write_response_prefix_async<'f, A, W>(
    prefix: &'f ResponsePrefix<A>,
    tx: &'f mut W,
) -> WriteResponsePrefixAsync<'f, 'f, A, W>
where
    A: AllocatorClone,
    W: 'f + TrBuffWrite<u8>,
{
    WriteResponsePrefixAsync::new(prefix, tx)
}

/// [`write_response_prefix_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(WriteResponsePrefix, pub, new(pub(crate)))]
async fn write_response_prefix_async_<'f, A, W, K>(
    prefix: &'f ResponsePrefix<A>,
    tx: &'f mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    A: AllocatorClone,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    <ResponsePrefix<A> as TrResponsePrefixWrite>::write_prefix_async(prefix, tx, cancel).await
}

/// 从接收半边解出一个回复前缀，所有堆内存都由 `arena` 分配。
///
/// # Errors
///
/// 报文不是合法编码、对端提前关闭，或读子流失败时返回错误。
pub fn read_response_prefix_in_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadResponsePrefixInAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: Allocator + 'alloc,
    'alloc: 'f,
{
    ReadResponsePrefixInAsync::new(rx, arena)
}

/// [`read_response_prefix_in_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadResponsePrefixIn, pub, new(pub(crate)))]
async fn read_response_prefix_in_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<ResponsePrefix<&'alloc A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: Allocator + 'alloc,
    K: TrCancellationToken,
{
    let code = decode_value_async_(
        rx,
        <u16 as TrDecode>::decoder_with_ctx(DecodeCtx::value(format_config_().message, Global)),
        cancel.child_token(),
    )
    .await?;
    let status_ = Status::new(code);
    let headers_ = read_headers_async_(rx, &arena, cancel).await?;
    Result::Ok(ResponsePrefix::from_parts_(status_, headers_))
}

/// 从接收半边解出一个回复前缀，所有堆内存都由 `arena` 分配，但返回**拥有** allocator
/// `A` 的前缀。
///
/// # Errors
///
/// 同 [`read_response_prefix_in_async`]。
pub fn read_response_prefix_with_async<'f, 'alloc, R, A>(
    rx: &'f mut R,
    arena: &'alloc A,
) -> ReadResponsePrefixWithAsync<'f, 'alloc, 'f, R, A>
where
    R: 'f + TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
{
    ReadResponsePrefixWithAsync::new(rx, arena)
}

/// [`read_response_prefix_with_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ReadResponsePrefixWith, pub, new(pub(crate)))]
async fn read_response_prefix_with_async_<'f, 'alloc, R, A, K>(
    rx: &'f mut R,
    arena: &'alloc A,
    cancel: K,
) -> Result<ResponsePrefix<A>, MessagingError>
where
    R: TrBuffRead<u8>,
    A: AllocatorClone + 'alloc + 'f,
    'alloc: 'f,
    K: TrCancellationToken,
{
    let code = decode_value_async_(
        rx,
        <u16 as TrDecode>::decoder_with_ctx(DecodeCtx::value(format_config_().message, Global)),
        cancel.child_token(),
    )
    .await?;
    let status_ = Status::new(code);
    let headers_ = read_headers_async_(rx, arena, cancel).await?;
    Result::Ok(ResponsePrefix::from_parts_(status_, headers_))
}

#[cfg(test)]
mod tests_ {
    //! 四个线格式入口的往返、字节顺序与「不碰体」性质。
    //!
    //! Round-trip, wire order and the "never touch the body" property of the four entry
    //! points.

    use alloc::{alloc::Global, string::String, vec::Vec};

    use abs_buff::{
        SliceBuffRead, SliceBuffWrite,
        buffer::{TrConsumerState, TrProducerState},
    };
    use abs_cancel::{NonCancellableToken, TrMayCancel};
    use abs_mptp::messaging::{TrMsgPrefix, TrRequestPrefix, TrResponsePrefix};
    use abs_mptp::spec::{StdHeaderKey, StdHeaderVal};

    use super::*;
    use crate::{HeaderKey, U16OrStr, headers_::HeaderVal};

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

    /// 测试请求前缀的线上字节就是「方法 → 位置 → 头」三个连续值。
    /// Test that a request prefix is exactly three consecutive values in wire order.
    ///
    /// - 手段：以 `View` + `"/x"` + 无头编码，读出被写走的字节。
    /// - 判断：字节为 `01 a2 2f 78 c0`。
    ///
    /// - Means: encode `View` + `"/x"` + no headers and read back the written bytes.
    /// - Verdict: `01 a2 2f 78 c0`.
    #[test]
    fn request_prefix_wire_order_() {
        let prefix = RequestPrefix::new_in(AccessMethod::View, "/x", Global);
        let mut storage = [0u8; 32usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        assert_eq!(&storage[..written], &[0x01, 0xa2, b'/', b'x', 0xc0]);
    }

    /// 测试请求前缀（含数字头、字符串键与对象值）的往返。
    /// Test the request-prefix round-trip with numeric headers, a textual key and an
    /// object value.
    ///
    /// - 手段：构造带 `Body_Size`、`Body_Type`、字符串键与对象值的请求前缀，编码后再解码。
    /// - 判断：方法、位置、长度头、数字头与对象头的 `type_id` / 载荷全部一致。
    ///
    /// - Means: build a request prefix with `Body_Size`, `Body_Type`, a textual key and an
    ///   object value, encode and decode it.
    /// - Verdict: method, location, size header, numeric header and object payload all match.
    #[test]
    fn request_prefix_roundtrip_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/api/goods", Global);
        {
            let headers = prefix.headers_mut(Global);
            headers.set_num(StdHeaderKey::Body_Size, 12u16);
            headers.set_num(StdHeaderKey::Body_Type, 1u16);
            headers.set(
                HeaderKey::from_text("x-custom", Global),
                HeaderVal::from_bytes(0x1234u32, b"v", Global),
            );
        }

        let mut storage = [0u8; 256usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: RequestPrefix<Global> = block_on_(
            read_request_prefix_with_async(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀解码应当成功");
        assert_eq!(decoded.method(), AccessMethod::Call);
        assert_eq!(decoded.location(), "/api/goods");
        let headers = decoded.headers().expect("应该有头表");
        assert_eq!(headers.body_size(), Option::Some(12usize));
        assert_eq!(
            headers.try_get_val(StdHeaderKey::Body_Type),
            Option::Some(&HeaderVal::from_u16(1u16))
        );
        let custom = headers
            .try_get(HeaderKey::from_text("x-custom", Global))
            .expect("字符串键应当往返");
        assert_eq!(custom.type_id(), Option::Some(0x1234u32));
        assert_eq!(custom.data(), Option::Some(&b"v"[..]));
        assert_eq!(src.consumer_state(), Option::Some((0usize, true)));
    }

    /// 测试回复前缀的线上字节就是「状态 → 头」两个连续值。
    /// Test that a response prefix is exactly two consecutive values in wire order.
    ///
    /// - 手段：以 `Status::Ok` + 无头编码，读出字节。
    /// - 判断：字节为 `cc c8 c0`。
    ///
    /// - Means: encode `Status::Ok` + no headers and read back the bytes.
    /// - Verdict: `cc c8 c0`.
    #[test]
    fn response_prefix_wire_order_() {
        let prefix: ResponsePrefix<Global> = ResponsePrefix::new(Status::Ok);
        let mut storage = [0u8; 16usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_response_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("回复前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        assert_eq!(&storage[..written], &[0xcc, 0xc8, 0xc0]);
    }

    /// 测试回复前缀带数字头的往返。
    /// Test the response-prefix round-trip with numeric headers.
    ///
    /// - 手段：`Status::new(200)` + `Body_Size: 3`，编码后用 `_in_` 入口解码。
    /// - 判断：状态、长度头一致，且 arena 借用形式的 allocator 是 `&Global`。
    ///
    /// - Means: encode `Status::new(200)` + `Body_Size: 3` and decode through the `_in_`
    ///   entry.
    /// - Verdict: status and size match, with `&Global` as the prefix allocator.
    #[test]
    fn response_prefix_roundtrip_() {
        let mut prefix: ResponsePrefix<Global> = ResponsePrefix::new(Status::new(200));
        prefix
            .headers_mut(Global)
            .set_num(StdHeaderKey::Body_Size, 3u16);
        let mut storage = [0u8; 64usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_response_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("回复前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;

        let mut src = SliceBuffRead::new(&storage[..written]);
        let decoded: ResponsePrefix<&Global> = block_on_(
            read_response_prefix_in_async(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("回复前缀解码应当成功");
        assert_eq!(decoded.status().inner(), 200u16);
        assert_eq!(
            decoded.headers().and_then(Headers::body_size),
            Option::Some(3usize)
        );
    }

    /// 测试未知方法位报 `UnknownMethod`，且保留下原始数值。
    /// Test that an unknown method bit reports `UnknownMethod` with the raw value.
    ///
    /// - 手段：把 `0x7f` 作为方法位（后跟空位置与 `nil` 头）喂给请求前缀解码。
    /// - 判断：错误是 `UnknownMethod { code: 0x7f }`。
    ///
    /// - Means: feed `0x7f` as the method bit (followed by an empty location and a nil
    ///   header map) to the request-prefix decoder.
    /// - Verdict: the error is `UnknownMethod { code: 0x7f }`.
    #[test]
    fn unknown_method_is_reported_() {
        let bytes = [0x7fu8, 0xa0u8, 0xc0u8];
        let mut src = SliceBuffRead::new(&bytes[..]);
        let result = block_on_(
            read_request_prefix_with_async::<_, Global>(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        );
        assert!(matches!(
            result,
            Result::Err(MessagingError::UnknownMethod { code: 0x7f })
        ));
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

    /// 验证公开请求前缀入口写出的 `U16OrStr` 头键也没有变体 tag。
    /// Verify the public request-prefix entry also writes a tagless `U16OrStr`
    /// header key.
    ///
    /// - 目标 / Goal：端到端（`write_request_prefix_async`）写出的自定义数字头键
    ///   是裸 MP 整数，而不是 `[tag, key]` / `{tag: key}`。
    ///   / End to end (`write_request_prefix_async`) a custom numeric header key is
    ///   a bare MP integer, not `[tag, key]` / `{tag: key}`.
    /// - 手段 / Method：`Call` + `"/x"` + 自定义键 `0x1234`（值 7），断言整个前缀
    ///   字节为 `40 a2 2f 78 81 cd 12 34 07`。
    ///   / `Call` + `"/x"` + custom key `0x1234` (value 7) and assert the whole
    ///   prefix bytes are `40 a2 2f 78 81 cd 12 34 07`.
    /// - 判定 / Criteria：逐字节相等；多写一个 tag 会让长度和内容都不符。
    ///   / Byte-for-byte equality; an extra tag would change both length and
    ///   content.
    #[test]
    fn request_prefix_custom_header_key_has_no_tag_() {
        let mut prefix = RequestPrefix::new_in(AccessMethod::Call, "/x", Global);
        prefix
            .headers_mut(Global)
            .set(U16OrStr::U16(0x1234u16), HeaderVal::from_u16(7u16));
        let mut storage = [0u8; 32usize];
        let mut sink = SliceBuffWrite::new(storage.as_mut_slice());
        block_on_(
            write_request_prefix_async(&prefix, &mut sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("请求前缀编码应当成功");
        let left = sink.producer_state().expect("切片设备恒有状态").0;
        let written = storage.len() - left;
        assert_eq!(
            &storage[..written],
            &[0x40, 0xa2, 0x2f, 0x78, 0x81, 0xcd, 0x12, 0x34, 0x07],
            "自定义头键应是裸 MP 整数"
        );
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

    /// 验证请求前缀不会被当成一个 MessagePack 容器接受。
    /// Verify that a request prefix wrapped in a MessagePack container is rejected.
    ///
    /// - 目标 / Goal：线上前缀必须是三个**连续顶层值**；`[method, location, headers]`
    ///   这样的 `fixarray(3)` 不是合法前缀。
    /// - 手段 / Method：把同一组字段包成 `fixarray(3)`（首字节 `0x93`）后喂给
    ///   `read_request_prefix_with_async`。
    /// - 判定 / Criteria：解码返回 [`MessagingError::Decode`]，而不是把 `0x93` 当成方法位。
    ///
    /// - Goal: a wire prefix is exactly three **consecutive top-level values**; a
    ///   `fixarray(3)` of `[method, location, headers]` is not a valid prefix.
    /// - Method: wrap the same fields in `fixarray(3)` (first byte `0x93`) and feed it to
    ///   `read_request_prefix_with_async`.
    /// - Criteria: decoding returns [`MessagingError::Decode`] instead of treating `0x93`
    ///   as the method byte.
    #[test]
    fn request_prefix_rejects_container_wrapping_() {
        let bytes = [0x93u8, 0x01, 0xa2, b'/', b'x', 0xc0];
        let mut src = SliceBuffRead::new(&bytes[..]);
        let result = block_on_(
            read_request_prefix_with_async::<_, Global>(&mut src, &Global)
                .may_cancel_with(NonCancellableToken::new()),
        );
        assert!(matches!(result, Result::Err(MessagingError::Decode(_))));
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

    /// 自定义请求前缀：只实现 `TrMsgPrefix` / `TrRequestPrefix`，用于验证写侧扩展。
    /// A custom request prefix implementing only `TrMsgPrefix` / `TrRequestPrefix`.
    struct CustomRequestPrefix {
        method_: AccessMethod,
        location_: String,
        headers_: Option<Headers<Global>>,
    }

    impl TrMsgPrefix for CustomRequestPrefix {
        type Headers<'f> = Headers<Global>;

        fn headers(&self) -> Option<&Self::Headers<'_>> {
            self.headers_.as_ref()
        }
    }

    impl TrRequestPrefix for CustomRequestPrefix {
        fn method(&self) -> AccessMethod {
            self.method_
        }

        fn location(&self) -> &str {
            self.location_.as_str()
        }
    }

    /// 自定义回复前缀。
    /// A custom response prefix.
    struct CustomResponsePrefix {
        status_: Status,
        headers_: Option<Headers<Global>>,
    }

    impl TrMsgPrefix for CustomResponsePrefix {
        type Headers<'f> = Headers<Global>;

        fn headers(&self) -> Option<&Self::Headers<'_>> {
            self.headers_.as_ref()
        }
    }

    impl TrResponsePrefix for CustomResponsePrefix {
        fn status(&self) -> Status {
            self.status_
        }
    }

    /// 验证写侧扩展 trait 对任意 `TrRequestPrefix` 生效，且字节与本 crate 的具体类型一致。
    /// Test that the write extension works for any `TrRequestPrefix` and emits the same
    /// bytes as the concrete type.
    ///
    /// - 手段 / Means：构造字段相同的 `RequestPrefix` 与自定义前缀（含数字头），分别写出。
    /// - 判断 / Verdict：两者的字节序列完全一致。
    #[test]
    fn write_extension_writes_custom_request_prefix_() {
        let mut concrete = RequestPrefix::new_in(AccessMethod::Call, "/x", Global);
        concrete
            .headers_mut(Global)
            .set(U16OrStr::U16(0x1234u16), HeaderVal::from_u16(7u16));
        let mut headers = Headers::<Global>::new_in(Global);
        headers.set(U16OrStr::U16(0x1234u16), HeaderVal::from_u16(7u16));
        let custom = CustomRequestPrefix {
            method_: AccessMethod::Call,
            location_: String::from("/x"),
            headers_: Option::Some(headers),
        };

        let mut concrete_bytes = [0u8; 64usize];
        let mut concrete_sink = SliceBuffWrite::new(concrete_bytes.as_mut_slice());
        block_on_(
            write_request_prefix_async(&concrete, &mut concrete_sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("具体请求前缀编码应当成功");
        let left = concrete_sink.producer_state().expect("切片设备恒有状态").0;
        let written = concrete_bytes.len() - left;

        let mut custom_bytes = [0u8; 64usize];
        let mut custom_sink = SliceBuffWrite::new(custom_bytes.as_mut_slice());
        block_on_(custom.write_prefix_async(&mut custom_sink, NonCancellableToken::new()))
            .expect("自定义请求前缀编码应当成功");
        let left = custom_sink.producer_state().expect("切片设备恒有状态").0;
        let written_custom = custom_bytes.len() - left;

        assert_eq!(
            &concrete_bytes[..written],
            &custom_bytes[..written_custom],
            "扩展 trait 与具体类型的字节必须一致"
        );
    }

    /// 验证写侧扩展 trait 对任意 `TrResponsePrefix` 生效（含无头 `nil` 分支）。
    /// Test that the write extension works for any `TrResponsePrefix`, including the
    /// header-less `nil` branch.
    ///
    /// - 手段 / Means：构造字段相同的 `ResponsePrefix` 与自定义前缀（都无头），分别写出。
    /// - 判断 / Verdict：两者的字节序列完全一致。
    #[test]
    fn write_extension_writes_custom_response_prefix_() {
        let concrete: ResponsePrefix<Global> = ResponsePrefix::new(Status::Ok);
        let custom = CustomResponsePrefix {
            status_: Status::Ok,
            headers_: Option::None,
        };

        let mut concrete_bytes = [0u8; 16usize];
        let mut concrete_sink = SliceBuffWrite::new(concrete_bytes.as_mut_slice());
        block_on_(
            write_response_prefix_async(&concrete, &mut concrete_sink)
                .may_cancel_with(NonCancellableToken::new()),
        )
        .expect("具体回复前缀编码应当成功");
        let left = concrete_sink.producer_state().expect("切片设备恒有状态").0;
        let written = concrete_bytes.len() - left;

        let mut custom_bytes = [0u8; 16usize];
        let mut custom_sink = SliceBuffWrite::new(custom_bytes.as_mut_slice());
        block_on_(custom.write_prefix_async(&mut custom_sink, NonCancellableToken::new()))
            .expect("自定义回复前缀编码应当成功");
        let left = custom_sink.producer_state().expect("切片设备恒有状态").0;
        let written_custom = custom_bytes.len() - left;

        assert_eq!(
            &concrete_bytes[..written],
            &custom_bytes[..written_custom],
            "扩展 trait 与具体类型的字节必须一致"
        );
    }
}
