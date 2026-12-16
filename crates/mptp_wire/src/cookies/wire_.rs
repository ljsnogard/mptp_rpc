//! Cookie / Set-Cookie 头值的线格式。
//!
//! 请求 `Cookie` 头是一个 `Obj`，载荷为有序数组 `[(CookieKey, CookieValue), ...]`；
//! 每条 `Set-Cookie` 头是一个 `Obj`，载荷为六字段数组
//! `[key, value, domain?, path?, max_age_ms?, secure]`。内部键值保持 header 的
//! tagless 编码：整数或字符串；值写整数或 `[type_id(u32), bin]`，不额外套变体标签。
//!
//! # `wire_`: wire format of Cookie and Set-Cookie header values
//!
//! The request `Cookie` header is one object array of ordered pairs; each `Set-Cookie`
//! header is one object array of six fields. Inner keys and values keep the tagless
//! header encoding.

use alloc::{alloc::Global, vec::Vec};
use core::alloc::Allocator;

use crate::x_deps::abs_buff::{SliceBuffRead, TrBuffRead, TrBuffWrite, buffer::TrConsumerState};
use abs_denco::{TrDecode, message::DecodeCtx};
use abs_str::str_alloc::String;

use super::shape_::{
    AuthToken, CookieError, CookieHeader, CookieKey, CookiePair, CookieValue, SetCookieDirective,
};
use crate::{
    HeaderVal, MessagingError, ObjEnvelope,
    headers_::{K_MP_FIXARRAY2, K_MP_NIL, is_uint_tag_},
    io_::{
        decode_value_async_, decode_value_with_prefix_async_, encode_value_async_, format_config_,
        read_byte_async_, write_all_async_,
    },
    object_wire_::{block_on_ready_, decode_value_from_bytes_, encode_payload_to_vec_, encode_value_to_vec_},
    x_deps::abs_cancel::{NonCancellableToken, TrCancellationToken},
};

const K_MP_FIXARRAY_BASE: u8 = 0x90;
const K_MP_FIXARRAY_MAX: u8 = 0x9f;
const K_MP_ARRAY16: u8 = 0xdc;
const K_MP_ARRAY32: u8 = 0xdd;

async fn write_seq_header_async_<W, K>(
    tx: &mut W,
    count: usize,
    cancel: K,
) -> Result<(), MessagingError>
where
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    if count <= 15usize {
        let head = [K_MP_FIXARRAY_BASE | (count as u8)];
        return write_all_async_(tx, &head, cancel).await;
    }
    if count <= u16::MAX as usize {
        let head = (count as u16).to_be_bytes();
        return write_all_async_(tx, &[K_MP_ARRAY16, head[0], head[1]], cancel).await;
    }
    let head = u32::try_from(count)
        .map_err(|_| MessagingError::Contract)?
        .to_be_bytes();
    write_all_async_(
        tx,
        &[K_MP_ARRAY32, head[0], head[1], head[2], head[3]],
        cancel,
    )
    .await
}

async fn read_seq_len_async_<R, K>(
    rx: &mut R,
    first: u8,
    cancel: K,
) -> Result<usize, MessagingError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    match first {
        K_MP_FIXARRAY_BASE..=K_MP_FIXARRAY_MAX => Ok((first & 0x0f) as usize),
        K_MP_ARRAY16 => {
            let mut head = [0u8; 2usize];
            crate::limited::read_exact_into_async_(rx, &mut head, cancel).await?;
            Ok(u16::from_be_bytes(head) as usize)
        }
        K_MP_ARRAY32 => {
            let mut head = [0u8; 4usize];
            crate::limited::read_exact_into_async_(rx, &mut head, cancel).await?;
            Ok(u32::from_be_bytes(head) as usize)
        }
        other => Err(MessagingError::BadTag { tag: other }),
    }
}

async fn write_key_async_<A, W, K>(
    key: &CookieKey<A>,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    A: Allocator,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    match key {
        CookieKey::Num(num) => {
            encode_value_async_(tx, num, cancel.child_token()).await?;
        }
        CookieKey::Text(text) => {
            let text = text.as_str();
            encode_value_async_(tx, &text, cancel.child_token()).await?;
        }
    }
    Result::Ok(())
}

async fn write_value_async_<A, W, K>(
    value: &CookieValue<A>,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    A: Allocator,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    match value {
        CookieValue::Num(num) => {
            encode_value_async_(tx, num, cancel.child_token()).await?;
        }
        CookieValue::Obj(obj) => {
            write_all_async_(tx, &[K_MP_FIXARRAY2], cancel.child_token()).await?;
            encode_value_async_(tx, &obj.type_id(), cancel.child_token()).await?;
            let data = obj.data();
            encode_value_async_(tx, &data, cancel.child_token()).await?;
        }
    }
    Result::Ok(())
}

async fn write_option_str_async_<W, K>(
    text: Option<&str>,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    match text {
        Some(text) => {
            encode_value_async_(tx, &text, cancel.child_token()).await?;
        }
        None => {
            write_all_async_(tx, &[K_MP_NIL], cancel).await?;
        }
    }
    Result::Ok(())
}

async fn write_option_u64_async_<W, K>(
    value: Option<u64>,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    match value {
        Some(value) => {
            encode_value_async_(tx, &value, cancel.child_token()).await?;
        }
        None => {
            write_all_async_(tx, &[K_MP_NIL], cancel).await?;
        }
    }
    Result::Ok(())
}

async fn read_value_async_<A, R, K>(
    rx: &mut R,
    alloc: A,
    cancel: K,
) -> Result<CookieValue<A>, MessagingError>
where
    A: Allocator + Clone,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let tag = read_byte_async_(rx, cancel.child_token()).await?;
    if tag == K_MP_FIXARRAY2 {
        let obj = decode_value_with_prefix_async_(
            rx,
            <ObjEnvelope<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                format_config_().message,
                alloc,
            )),
            Some(tag),
            cancel.child_token(),
        )
        .await?;
        Ok(CookieValue::Obj(obj))
    } else if is_uint_tag_(tag) {
        let num = decode_value_with_prefix_async_(
            rx,
            <u16 as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                format_config_().message,
                Global,
            )),
            Some(tag),
            cancel.child_token(),
        )
        .await?;
        Ok(CookieValue::Num(num))
    } else {
        Err(MessagingError::BadTag { tag })
    }
}

async fn read_option_str_async_<A, R, K>(
    rx: &mut R,
    alloc: A,
    cancel: K,
) -> Result<Option<String<A>>, MessagingError>
where
    A: Allocator + Clone,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let tag = read_byte_async_(rx, cancel.child_token()).await?;
    if tag == K_MP_NIL {
        return Ok(None);
    }
    let text = decode_value_with_prefix_async_(
        rx,
        <String<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            alloc,
        )),
        Some(tag),
        cancel.child_token(),
    )
    .await?;
    Ok(Some(text))
}

async fn read_option_u64_async_<R, K>(
    rx: &mut R,
    cancel: K,
) -> Result<Option<u64>, MessagingError>
where
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let tag = read_byte_async_(rx, cancel.child_token()).await?;
    if tag == K_MP_NIL {
        return Ok(None);
    }
    let value = decode_value_with_prefix_async_(
        rx,
        <u64 as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            Global,
        )),
        Some(tag),
        cancel.child_token(),
    )
    .await?;
    Ok(Some(value))
}

async fn encode_cookie_header_payload_async_<A, W, K>(
    header: &CookieHeader<A>,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    A: Allocator,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    write_seq_header_async_(tx, header.len(), cancel.child_token()).await?;
    for pair in header.iter() {
        write_all_async_(tx, &[K_MP_FIXARRAY2], cancel.child_token()).await?;
        write_key_async_(pair.key(), tx, cancel.child_token()).await?;
        write_value_async_(pair.value(), tx, cancel.child_token()).await?;
    }
    Result::Ok(())
}

async fn decode_cookie_header_payload_async_<A, R, K>(
    rx: &mut R,
    alloc: A,
    cancel: K,
) -> Result<CookieHeader<A>, MessagingError>
where
    A: Allocator + Clone,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let first = read_byte_async_(rx, cancel.child_token()).await?;
    let count = read_seq_len_async_(rx, first, cancel.child_token()).await?;
    let mut header = CookieHeader::new_in(alloc.clone());
    for _ in 0..count {
        let pair_first = read_byte_async_(rx, cancel.child_token()).await?;
        let pair_len = read_seq_len_async_(rx, pair_first, cancel.child_token()).await?;
        if pair_len != 2usize {
            return Err(MessagingError::Contract);
        }
        let key = decode_value_async_(
            rx,
            <CookieKey<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
                format_config_().message,
                alloc.clone(),
            )),
            cancel.child_token(),
        )
        .await?;
        let value = read_value_async_(rx, alloc.clone(), cancel.child_token()).await?;
        header.push(CookiePair::new(key, value));
    }
    Ok(header)
}

async fn encode_set_cookie_payload_async_<A, W, K>(
    directive: &SetCookieDirective<A>,
    tx: &mut W,
    cancel: K,
) -> Result<(), MessagingError>
where
    A: Allocator,
    W: TrBuffWrite<u8>,
    K: TrCancellationToken,
{
    write_seq_header_async_(tx, 6usize, cancel.child_token()).await?;
    write_key_async_(directive.key(), tx, cancel.child_token()).await?;
    write_value_async_(directive.value(), tx, cancel.child_token()).await?;
    write_option_str_async_(directive.domain(), tx, cancel.child_token()).await?;
    write_option_str_async_(directive.path(), tx, cancel.child_token()).await?;
    write_option_u64_async_(directive.max_age_ms(), tx, cancel.child_token()).await?;
    encode_value_async_(
        tx,
        &directive.is_secure(),
        cancel.child_token(),
    )
    .await?;
    Result::Ok(())
}

async fn decode_set_cookie_payload_async_<A, R, K>(
    rx: &mut R,
    alloc: A,
    cancel: K,
) -> Result<SetCookieDirective<A>, MessagingError>
where
    A: Allocator + Clone,
    R: TrBuffRead<u8>,
    K: TrCancellationToken,
{
    let first = read_byte_async_(rx, cancel.child_token()).await?;
    let count = read_seq_len_async_(rx, first, cancel.child_token()).await?;
    if count != 6usize {
        return Err(MessagingError::Contract);
    }
    let key = decode_value_async_(
        rx,
        <CookieKey<A> as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            alloc.clone(),
        )),
        cancel.child_token(),
    )
    .await?;
    let value = read_value_async_(rx, alloc.clone(), cancel.child_token()).await?;
    let domain = read_option_str_async_(rx, alloc.clone(), cancel.child_token()).await?;
    let path = read_option_str_async_(rx, alloc.clone(), cancel.child_token()).await?;
    let max_age_ms = read_option_u64_async_(rx, cancel.child_token()).await?;
    let secure = decode_value_async_(
        rx,
        <bool as TrDecode>::decoder_with_ctx(DecodeCtx::value(
            format_config_().message,
            Global,
        )),
        cancel.child_token(),
    )
    .await?;
    Ok(SetCookieDirective {
        key_: key,
        value_: value,
        domain_: domain,
        path_: path,
        max_age_ms_: max_age_ms,
        secure_: secure,
    })
}

fn key_capacity_<A: Allocator>(key: &CookieKey<A>) -> usize {
    match key {
        CookieKey::Num(_) => 5usize,
        CookieKey::Text(text) => 5usize + text.as_str().len(),
    }
}

fn value_capacity_<A: Allocator>(value: &CookieValue<A>) -> usize {
    match value {
        CookieValue::Num(_) => 5usize,
        CookieValue::Obj(obj) => 11usize + obj.data().len(),
    }
}

fn cookie_header_capacity_<A: Allocator>(header: &CookieHeader<A>) -> usize {
    let mut capacity = 5usize;
    for pair in header.iter() {
        capacity += 1usize + key_capacity_(pair.key()) + value_capacity_(pair.value());
    }
    capacity
}

fn set_cookie_capacity_<A: Allocator>(directive: &SetCookieDirective<A>) -> usize {
    let domain = match directive.domain() {
        Some(domain) => 5usize + domain.len(),
        None => 1usize,
    };
    let path = match directive.path() {
        Some(path) => 5usize + path.len(),
        None => 1usize,
    };
    let max_age = match directive.max_age_ms() {
        Some(_) => 9usize,
        None => 1usize,
    };
    5usize
        + key_capacity_(directive.key())
        + value_capacity_(directive.value())
        + domain
        + path
        + max_age
        + 1usize
}

/// 编码请求 `Cookie` 头的载荷字节（有序键值对数组）。
pub fn encode_cookie_header_payload<A: Allocator + Clone>(
    header: &CookieHeader<A>,
    alloc: A,
) -> Result<Vec<u8, A>, CookieError> {
    let capacity = cookie_header_capacity_(header);
    encode_payload_to_vec_(alloc, capacity, |sink| {
        block_on_ready_(encode_cookie_header_payload_async_(
            header,
            sink,
            NonCancellableToken::new(),
        ))
    })
    .map_err(CookieError::Encode)
}

/// 解码请求 `Cookie` 头的载荷字节。
pub fn decode_cookie_header_payload<A: Allocator + Clone>(
    bytes: &[u8],
    alloc: A,
) -> Result<CookieHeader<A>, CookieError> {
    let mut source = SliceBuffRead::new(bytes);
    let header = block_on_ready_(decode_cookie_header_payload_async_(
        &mut source,
        alloc,
        NonCancellableToken::new(),
    ))
    .map_err(CookieError::Decode)?;
    if source.consumer_state().is_some_and(|(left, _)| left != 0usize) {
        return Err(CookieError::Decode(MessagingError::Contract));
    }
    Ok(header)
}

/// 编码一条 `Set-Cookie` 指令的载荷字节。
pub fn encode_set_cookie_payload<A: Allocator + Clone>(
    directive: &SetCookieDirective<A>,
    alloc: A,
) -> Result<Vec<u8, A>, CookieError> {
    let capacity = set_cookie_capacity_(directive);
    encode_payload_to_vec_(alloc, capacity, |sink| {
        block_on_ready_(encode_set_cookie_payload_async_(
            directive,
            sink,
            NonCancellableToken::new(),
        ))
    })
    .map_err(CookieError::Encode)
}

/// 解码一条 `Set-Cookie` 指令的载荷字节。
pub fn decode_set_cookie_payload<A: Allocator + Clone>(
    bytes: &[u8],
    alloc: A,
) -> Result<SetCookieDirective<A>, CookieError> {
    let mut source = SliceBuffRead::new(bytes);
    let directive = block_on_ready_(decode_set_cookie_payload_async_(
        &mut source,
        alloc,
        NonCancellableToken::new(),
    ))
    .map_err(CookieError::Decode)?;
    if source.consumer_state().is_some_and(|(left, _)| left != 0usize) {
        return Err(CookieError::Decode(MessagingError::Contract));
    }
    Ok(directive)
}

/// 把 `CookieHeader` 包装成 `Cookie` 头的对象值。
pub fn cookie_header_to_header_val<A: Allocator + Clone>(
    header: &CookieHeader<A>,
    alloc: A,
) -> Result<HeaderVal<A>, CookieError> {
    let expected = <CookieHeader<A> as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;
    let data = encode_cookie_header_payload(header, alloc)?;
    Ok(HeaderVal::from_obj(expected, data))
}

/// 从 `Cookie` 头的对象值解出 `CookieHeader`（同 allocator）。
pub fn cookie_header_from_header_val<A: Allocator + Clone>(
    val: &HeaderVal<A>,
    alloc: A,
) -> Result<CookieHeader<A>, CookieError> {
    cookie_header_from_header_val_in(val, alloc)
}

/// 从任意 allocator 的 `Cookie` 头对象值解出目标 allocator 的 `CookieHeader`。
pub fn cookie_header_from_header_val_in<B: Allocator, A: Allocator + Clone>(
    val: &HeaderVal<B>,
    alloc: A,
) -> Result<CookieHeader<A>, CookieError> {
    let expected = <CookieHeader<A> as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;
    let obj = val
        .as_obj()
        .ok_or(CookieError::NotObject { expected })?;
    if obj.type_id() != expected {
        return Err(CookieError::UnexpectedTypeId {
            expected,
            actual: obj.type_id(),
        });
    }
    decode_cookie_header_payload(obj.data(), alloc)
}

/// 把 `SetCookieDirective` 包装成 `Set-Cookie` 头的对象值。
pub fn set_cookie_directive_to_header_val<A: Allocator + Clone>(
    directive: &SetCookieDirective<A>,
    alloc: A,
) -> Result<HeaderVal<A>, CookieError> {
    let expected = <SetCookieDirective<A> as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;
    let data = encode_set_cookie_payload(directive, alloc)?;
    Ok(HeaderVal::from_obj(expected, data))
}

/// 从 `Set-Cookie` 头的对象值解出一条指令（同 allocator）。
pub fn set_cookie_directive_from_header_val<A: Allocator + Clone>(
    val: &HeaderVal<A>,
    alloc: A,
) -> Result<SetCookieDirective<A>, CookieError> {
    set_cookie_directive_from_header_val_in(val, alloc)
}

/// 从任意 allocator 的 `Set-Cookie` 头对象值解出目标 allocator 的指令。
pub fn set_cookie_directive_from_header_val_in<B: Allocator, A: Allocator + Clone>(
    val: &HeaderVal<B>,
    alloc: A,
) -> Result<SetCookieDirective<A>, CookieError> {
    let expected = <SetCookieDirective<A> as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;
    let obj = val
        .as_obj()
        .ok_or(CookieError::NotObject { expected })?;
    if obj.type_id() != expected {
        return Err(CookieError::UnexpectedTypeId {
            expected,
            actual: obj.type_id(),
        });
    }
    decode_set_cookie_payload(obj.data(), alloc)
}

/// 把 `AuthToken` 编码成 `CookieValue::Obj`。
pub fn auth_token_to_cookie_value<A: Allocator + Clone>(
    token: &AuthToken<A>,
    alloc: A,
) -> Result<CookieValue<A>, CookieError> {
    let expected = <AuthToken<A> as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;
    let capacity = 5usize + 5usize + token.token().len();
    let data = encode_value_to_vec_(token, alloc, capacity).map_err(CookieError::Encode)?;
    Ok(CookieValue::from_obj(expected, data))
}

/// 从 `CookieValue::Obj` 解出 `AuthToken`。
pub fn auth_token_from_cookie_value<A: Allocator + Clone>(
    value: &CookieValue<A>,
    alloc: A,
) -> Result<AuthToken<A>, CookieError> {
    let expected = <AuthToken<A> as abs_denco::type_id::TrHasTypeId>::TYPE_ID_32;
    let obj = value
        .as_obj()
        .ok_or(CookieError::NotObject { expected })?;
    if obj.type_id() != expected {
        return Err(CookieError::UnexpectedTypeId {
            expected,
            actual: obj.type_id(),
        });
    }
    let token = decode_value_from_bytes_::<A, AuthToken<A>>(obj.data(), alloc)
        .map_err(CookieError::Decode)?;
    if token.token().is_empty() {
        return Err(CookieError::InvalidToken);
    }
    Ok(token)
}
