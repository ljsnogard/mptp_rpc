//! 报文 IO 的公共地基：精确读满固定长度时的**具体**错误类型。
//!
//! 这一层刻意不含任何缓冲：限长与分块两个视图都建立在
//! [`TrBuffRead`](abs_buff::TrBuffRead) 的段接口之上，本模块只提供它们共用的错误。

use core::{error::Error, fmt, fmt::Display};

use abs_buff::{
    IncompleteError, TrBuffRead, TrBuffWrite,
    error::{ReadErrTag, TrTaggedError},
};
use abs_cancel::TrCancellationToken;
use abs_denco::{
    TrEncode, TrEncodeExt,
    de::{TrDecodeMachine, TrDecoder},
    driver::{
        DriverError,
        buffex::{TrMayCancel, XtBuffReadDecode, XtBuffWriteEncode},
    },
    message::TrMessageDecoder,
};
use mp_denco::message::{MpDecoder, MpEncoder, MpFormatConfig};

use crate::{
    error_::MessagingError,
    x_deps::{abs_buff, abs_cancel},
};

/// 从读缓冲精确读满一段字节时的错误。
///
/// 与旧的字符串错误不同，每个分支都保留「期望多少、已读多少」这两个可判定的字段；
/// 底层缓冲的错误原样放进 [`ReadExactError::Inner`]，不会退化成一段文本。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadExactError<TyErr> {
    /// 读满之前调用方通过取消令牌取消了等待。
    Cancelled {
        /// 本次读取期望的总字节数。
        expected: usize,
        /// 取消前已经搬走的字节数。
        filled: usize,
    },

    /// 底层缓冲让出的段一个字节都搬不动，继续等待只会空转。
    Stalled {
        /// 本次读取期望的总字节数。
        expected: usize,
        /// 报错前已经搬走的字节数。
        filled: usize,
    },

    /// 底层读缓冲自身报错（包括对端提前关闭）。
    Inner(TyErr),
}

impl<TyErr> fmt::Display for ReadExactError<TyErr>
where
    TyErr: fmt::Display,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadExactError::Cancelled { expected, filled } => {
                write!(
                    f,
                    "精确读取被取消：期望 {expected} 字节，已读 {filled} 字节"
                )
            }
            ReadExactError::Stalled { expected, filled } => {
                write!(
                    f,
                    "精确读取没有进展：期望 {expected} 字节，已读 {filled} 字节"
                )
            }
            ReadExactError::Inner(err) => write!(f, "精确读取时底层缓冲报错：{err}"),
        }
    }
}

// 不实现 `source()`：错误类型参数不要求 `'static`，保留它可以让调用方
// 继续把非 `'static` 的底层错误放进 `Inner`。
impl<TyErr> Error for ReadExactError<TyErr> where TyErr: Error {}

impl<TyErr> TrTaggedError<ReadErrTag> for ReadExactError<TyErr>
where
    TyErr: Error + TrTaggedError<ReadErrTag>,
{
    fn err_tag(&self) -> ReadErrTag {
        match self {
            ReadExactError::Cancelled { .. } => ReadErrTag::Cancelled,
            ReadExactError::Stalled { .. } => ReadErrTag::Unsatisfied,
            ReadExactError::Inner(err) => err.err_tag(),
        }
    }
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 前缀值的编解码底座（由 headers_ / prefix_ 共用）
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 前缀里所有 MP 值共用的格式配置。
///
/// `ObjEnvelope<A>` 是两字段 struct，只有 array 布局才得到协议要求的
/// `[type_id, bin]`；叶子值（方法 / 状态 / 位置 / 头键）不受布局影响。
pub(crate) fn format_config_() -> MpFormatConfig {
    MpFormatConfig::array_compat()
}

/// 把解码驱动错误映射成前缀错误。
pub(crate) fn map_decode_err_<TyIo>(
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
pub(crate) fn map_encode_err_<TyIo>(
    err: DriverError<mp_denco::MpEncodeError, TyIo>,
) -> MessagingError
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
pub(crate) async fn read_byte_async_<R, K>(rx: &mut R, cancel: K) -> Result<u8, MessagingError>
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
pub(crate) async fn write_all_async_<W, K>(
    tx: &mut W,
    buf: &[u8],
    cancel: K,
) -> Result<(), MessagingError>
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

/// 用 `T` 自己的 [`TrEncode`] 机器把一个值以 MessagePack 格式编码进 `tx`，返回累计
/// 写出的字节数。
///
/// 源值类型由实参唯一决定，生成器由 [`TrEncode::encoder_with_ctx`] 提供；产品机
/// [`MpEncoder`] 只实现 `TrEncoder<G::Value>`，因此这里既不需要 turbofish，也无法把
/// 生成器和源值类型写错。内置叶子（`u8` / `u16` / `&str` / `abs_str::String<A>` …）
/// 与 `#[derive(Encode)]` 类型走同一条入口。
pub(crate) async fn encode_value_async_<'v, T, W, K>(
    tx: &mut W,
    value: &'v T,
    cancel: K,
) -> Result<usize, MessagingError>
where
    T: TrEncode<T> + 'v,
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

/// 同 `decode_value_async_`，但第一个 tag 字节已经由调用方从 `rx` 读掉，作为
/// `prefix` 预喂给 parser。
///
/// 这是 `u16 | [type_id, bin]` 未标记联合的分派点：格式层先看首字节决定形状，
/// 再把同一个字节交给对应 parser 的状态机，避免要求设备支持 peek。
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
    rx.decode_async(decoder)
        .may_cancel_with(cancel)
        .await
        .map_err(map_decode_err_)
}
