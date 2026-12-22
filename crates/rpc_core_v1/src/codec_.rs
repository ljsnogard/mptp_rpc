//! 业务体的 denco v0.2 编解码契约。
//!
//! denco v0.2 删除了旧的单层用户类型层（`TrEncodable` / `TrDecodableOwned`）：
//! 一个类型不再「天然可编码」，而是由 derive 在类型上生成
//! `denco_encoder(&MessageConfig) -> impl TrMessageEncoder` 与
//! `denco_decoder(&MessageConfig) -> impl TrMessageDecoder<Output = Self>` 两个入口。
//!
//! 因此 RPC 层需要一个**本地的 codec 契约**来表达「这个类型能作为 RPC body 往返」。
//! [`TrBodyCodec`] 就是它：实现者从 derive 生成物构造 encoder / parser，RPC 层只负责
//! 把它们接到 `mp_denco` 的产品机与 sans-io 驱动上。
//!
//! # wire 兼容性
//!
//! 旧 `MpEncoder::new` 的默认行为是「结构体编码为位置数组」，对应
//! `MpFormatConfig::array_default()`；[`K_BODY_FORMAT`] 固定用它，避免本轮迁移改变
//! 线上字节。
//!
//! # `codec_`: the business-body codec contract for denco v0.2
//!
//! denco v0.2 removed the single-layer `TrEncodable` / `TrDecodableOwned` traits; derives
//! now emit `denco_encoder` / `denco_decoder` entry points. [`TrBodyCodec`] is the local
//! contract that adapts those entries to `mp_denco`'s product machines and drivers.

use alloc::{alloc::Global, string::String};
use core::fmt;

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_denco::{
    driver::buffex::{XtBuffReadDecode, XtBuffWriteEncode},
    message::{
        DecodeAction, DecodeCtx, EncodeAck, EncodeAction, MessageConfig, TagWidth, TokenEvent,
        TokenKind, TrDecode, TrEncode, TrMessageDecoder, TrMessageEncoder, TrMessageError,
        ValueRef,
    },
};
use mp_denco::message::{MpDecoder, MpEncoder, MpFormatConfig};

use crate::x_deps::{
    abs_buff::{TrBuffRead, TrBuffWrite},
    abs_cancel,
};

/// RPC body 使用的 MP 格式配置：结构体为位置数组，与旧默认行为一致。
pub const K_BODY_FORMAT: MpFormatConfig = MpFormatConfig::array_default();

/// [`K_BODY_FORMAT`] 的消息语义部分；derive 生成的入口需要它。
pub const K_BODY_MESSAGE: MessageConfig = K_BODY_FORMAT.message;

/// 业务体编解码失败。
#[derive(Debug)]
pub enum CodecError {
    /// 编码失败（值为 schema 不支持的形状，或设备写失败）。
    Encode(String),

    /// 解码失败（字节不是合法编码，或 schema 语义不匹配）。
    Decode(String),
}

impl fmt::Display for CodecError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::Encode(detail) => write!(formatter, "编码失败：{detail}"),
            CodecError::Decode(detail) => write!(formatter, "解码失败：{detail}"),
        }
    }
}

impl core::error::Error for CodecError {}

/// 「能作为 RPC body 往返」的类型契约。
///
/// 通常由 derive + 一条手工 impl 提供：
///
/// ```ignore
/// #[derive(denco_macro::Encode, denco_macro::Decode)]
/// struct Dto { /* ... */ }
///
/// impl TrBodyCodec for Dto {
///     fn body_encoder(&self) -> impl TrMessageEncoder<'_> {
///         self.denco_encoder(&rpc_core_v1::codec_::K_BODY_MESSAGE)
///     }
///     fn body_decoder() -> impl TrMessageDecoder<Output = Self> {
///         Self::denco_decoder(&rpc_core_v1::codec_::K_BODY_MESSAGE)
///     }
/// }
/// ```
///
/// [`denco_macro::impl_body_codec!`](crate::impl_body_codec) 把这段模板封装成一条宏。
pub trait TrBodyCodec: Sized {
    /// encoder 实际借出的源值类型（例如 `String` 借出 `str`）。
    ///
    /// denco v0.2 的 format wrapper 只实现 `TrEncoder<G::Value>`，因此必须把
    /// generator 的 `Value` 显式带到 trait 上，驱动层才能校验类型。
    type EncodeValue: ?Sized;

    /// 由要发送的值构造 encoder（借出值的生命周期）。
    fn body_encoder<'v>(&'v self) -> impl TrMessageEncoder<'v, Value = Self::EncodeValue> + 'v;

    /// 构造该类型的 parser。
    fn body_decoder() -> impl TrMessageDecoder<Output = Self>;
}

/// 为「derive 了 `Encode` / `Decode` 的类型」生成 [`TrBodyCodec`] 实现。
///
/// # Examples
///
/// ```ignore
/// #[derive(denco_macro::Encode, denco_macro::Decode)]
/// struct Ping {
///     id: u64,
/// }
/// rpc_core_v1::impl_body_codec!(Ping);
/// ```
#[macro_export]
macro_rules! impl_body_codec {
    ($ty:ty) => {
        impl $crate::codec_::TrBodyCodec for $ty {
            type EncodeValue = Self;

            fn body_encoder<'v>(
                &'v self,
            ) -> impl $crate::x_deps::abs_denco::message::TrMessageEncoder<
                'v,
                Value = Self::EncodeValue,
            > + 'v {
                self.denco_encoder(&$crate::codec_::K_BODY_MESSAGE)
            }

            fn body_decoder()
            -> impl $crate::x_deps::abs_denco::message::TrMessageDecoder<Output = Self> {
                Self::denco_decoder(&$crate::codec_::K_BODY_MESSAGE)
            }
        }
    };
}

/// 把一个业务值编码进写口。
pub(crate) async fn encode_into_async_<V, W, K>(
    value: &V,
    tx: &mut W,
    cancel: K,
) -> Result<(), CodecError>
where
    V: TrBodyCodec,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    let generator = value.body_encoder();
    let mut encoder = MpEncoder::new(generator, K_BODY_FORMAT);
    tx.encode_async::<_, <V as TrBodyCodec>::EncodeValue>(&mut encoder)
        .may_cancel_with(cancel)
        .await
        .map_err(|err| CodecError::Encode(alloc::format!("{err}")))?;
    Result::Ok(())
}

/// 从读口解出一个业务值。
pub(crate) async fn decode_from_async_<V, R, K>(rx: &mut R, cancel: K) -> Result<V, CodecError>
where
    V: TrBodyCodec,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let decoder = MpDecoder::new(V::body_decoder(), K_BODY_FORMAT);
    rx.decode_async(decoder)
        .may_cancel_with(cancel)
        .await
        .map_err(|err| CodecError::Decode(alloc::format!("{err}")))
}

//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----
// 基础标量 / 字符串的 codec：测试与少量直接使用 String body 的调用点需要
//-- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ---- ----

/// 测试与 `String` body 使用的编码状态机。
struct StringGen<'v> {
    text_: &'v str,
    done_: bool,
}

impl<'v> TrMessageEncoder<'v> for StringGen<'v> {
    type Value = str;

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

/// `String` 的 parser。
struct StringParser {
    got_: Option<String>,
}

impl TrMessageDecoder for StringParser {
    type Output = String;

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
                self.got_ = Option::Some(String::from(text));
                Result::Ok(DecodeAction::Done)
            }
            _ => Result::Err(TrMessageError::WrongType),
        }
    }

    fn finish(self) -> Result<Self::Output, Self> {
        match self.got_ {
            Option::Some(text) => Result::Ok(text),
            Option::None => Result::Err(self),
        }
    }
}

impl TrBodyCodec for () {
    type EncodeValue = ();

    fn body_encoder<'v>(&'v self) -> impl TrMessageEncoder<'v, Value = ()> + 'v {
        TrEncode::encoder_with_ctx(self, K_BODY_MESSAGE)
    }

    fn body_decoder() -> impl TrMessageDecoder<Output = Self> {
        <() as TrDecode>::decoder_with_ctx(DecodeCtx::<Global, _>::default_alloc(K_BODY_MESSAGE))
    }
}

impl TrBodyCodec for String {
    type EncodeValue = str;

    fn body_encoder<'v>(&'v self) -> impl TrMessageEncoder<'v, Value = str> + 'v {
        StringGen {
            text_: self.as_str(),
            done_: false,
        }
    }

    fn body_decoder() -> impl TrMessageDecoder<Output = Self> {
        StringParser { got_: Option::None }
    }
}

/// `u64` 的编码状态机。
struct U64Gen {
    value_: u64,
    done_: bool,
}

impl<'v> TrMessageEncoder<'v> for U64Gen {
    type Value = u64;

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn next(&mut self) -> EncodeAction<'v> {
        if self.done_ {
            EncodeAction::Done
        } else {
            EncodeAction::WriteValue {
                kind: TokenKind::U64,
                value: ValueRef::U64(self.value_),
            }
        }
    }

    fn ack(&mut self, ack: EncodeAck) {
        if ack == EncodeAck::Value {
            self.done_ = true;
        }
    }
}

/// `u64` 的 parser。
struct U64Parser {
    got_: Option<u64>,
}

impl TrMessageDecoder for U64Parser {
    type Output = u64;

    const TAG_WIDTH: TagWidth = TagWidth::U16;

    fn start(&self) -> DecodeAction {
        DecodeAction::NeedValue {
            kind: TokenKind::U64,
        }
    }

    fn on_event(&mut self, event: TokenEvent<'_>) -> Result<DecodeAction, TrMessageError> {
        match event {
            TokenEvent::Value {
                kind: TokenKind::U64,
                value: ValueRef::U64(value),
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

impl TrBodyCodec for u64 {
    type EncodeValue = u64;

    fn body_encoder<'v>(&'v self) -> impl TrMessageEncoder<'v, Value = u64> + 'v {
        U64Gen {
            value_: *self,
            done_: false,
        }
    }

    fn body_decoder() -> impl TrMessageDecoder<Output = Self> {
        U64Parser { got_: Option::None }
    }
}
