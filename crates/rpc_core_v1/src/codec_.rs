//! RPC body 与 denco 编解码的接缝。
//!
//! RPC 层不再定义自己的 body codec trait。业务体的编解码直接使用 denco 的
//! [`TrEncode`] / [`TrDecode`]，本模块只负责：
//!
//! 1. 固定 RPC body 的 MessagePack 格式配置（[`K_BODY_FORMAT`] / [`K_BODY_MESSAGE`]）；
//! 2. 把业务值接到 `mp_denco` 的 encoder/decoder 与 buffex 的异步读写驱动上；
//! 3. 统一 [`CodecError`] 的错误分类。
//!
//! # wire 兼容性
//!
//! 旧 `MpEncoder::new` 的默认行为是「结构体编码为位置数组」，对应
//! `MpFormatConfig::array_default()`；[`K_BODY_FORMAT`] 固定用它，避免本轮迁移改变
//! 线上字节。
//!
//! # `codec_`: the seam between RPC body IO and denco codecs
//!
//! The RPC layer no longer defines its own body-codec trait. Business values use denco's
//! [`TrEncode`] / [`TrDecode`] directly; this module only pins the RPC MessagePack format
//! configuration and adapts those traits to `mp_denco` and the buffex async drivers.

use alloc::string::String;
use core::fmt;

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_denco::{
    driver::buffex::{XtBuffReadDecode, XtBuffWriteEncode},
    message::{DecodeCtx, MessageConfig, TrDecode, TrEncode, TrEncodeExt},
};
use mp_denco::message::{MpDecoder, MpEncoder, MpFormatConfig};

use crate::x_deps::{
    abs_buff::{TrBuffRead, TrBuffWrite},
    abs_cancel,
};

/// RPC body 使用的 MP 格式配置：结构体为位置数组，与旧默认行为一致。
pub const K_BODY_FORMAT: MpFormatConfig = MpFormatConfig::array_default();

/// [`K_BODY_FORMAT`] 的消息语义部分；denco 的代码入口需要它。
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

/// 把一个业务值编码进写口。
///
/// 业务值只需要满足 denco 的 [`TrEncode`]；RPC 层不额外要求实现自己的 codec trait。
pub(crate) async fn encode_into_async_<V, W, K>(
    value: &V,
    tx: &mut W,
    cancel: K,
) -> Result<(), CodecError>
where
    V: TrEncode,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    let generator = value.encoder_with_ctx(K_BODY_MESSAGE);
    let mut encoder = MpEncoder::new(generator, K_BODY_FORMAT);
    tx.encode_async::<_, V>(&mut encoder)
        .may_cancel_with(cancel)
        .await
        .map_err(|err| CodecError::Encode(alloc::format!("{err}")))?;
    Result::Ok(())
}

/// 从读口解出一个业务值，并用调用者传入的 arena 承载分配。
///
/// `V::Alloc` 由 denco 的 [`TrDecode`] 决定：0 个 allocator 参数的 DTO 是 `Global`，
/// 带一个 allocator 参数的 DTO 是调用者选择的 `B`（例如 `BumpListAlloc`）。这里不再
/// 硬编码 `Global`，而是以 [`DecodeCtx::value`] 把 `alloc` 交给 decoder。
pub(crate) async fn decode_from_async_<V, R, K>(
    rx: &mut R,
    alloc: V::Alloc,
    cancel: K,
) -> Result<V, CodecError>
where
    V: TrDecode,
    V::Alloc: Clone,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let ctx = DecodeCtx::value(K_BODY_MESSAGE, alloc);
    let decoder = MpDecoder::new(<V as TrDecode>::decoder_with_ctx(ctx), K_BODY_FORMAT);
    rx.decode_async(decoder)
        .may_cancel_with(cancel)
        .await
        .map_err(|err| CodecError::Decode(alloc::format!("{err}")))
}
