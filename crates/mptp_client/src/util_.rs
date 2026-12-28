//! 客户端内部共享的头表复制与借用转换工具。
//!
//! 这些函数不改变协议语义：它们只把“存储形态”的头键/头值转换成插件/初始化器面对的
//! 语义借用视图，或在客户端自己的 allocator 上复制整张头表。集中放置避免多个模块各自
//! 重复实现同一套转换。
//!
//! # `util_`: shared header helpers
//!
//! These helpers only convert stored headers into the borrowed semantic views used by
//! plugins/initialisers and copy header maps onto a chosen allocator.

use core::alloc::AllocatorClone;

use abs_mptp::spec::{
    HeaderKeyRef, HeaderValueRef, StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut,
    TrNumOrObj, TrNumOrStr, TrTypedEnvelope,
};
use mptp_wire::Headers;

use crate::x_deps::{abs_mptp, mptp_wire};

/// 把任意标准头表复制到 `B` 的新头表。
///
/// Copy any standard header map into a fresh map allocated by `B`.
pub(crate) fn copy_headers_<B, H>(source: &H, alloc: B) -> Headers<B>
where
    B: AllocatorClone,
    H: TrHeaders + ?Sized,
{
    let mut headers = Headers::new_in(alloc);
    for (key, value) in source.iter() {
        headers.add_header(header_key_ref_(key), header_value_ref_(value));
    }
    headers
}

/// 把存储键转换为语义输入视图。
///
/// Convert a stored header key into its semantic borrowed view.
pub(crate) fn header_key_ref_<'a, K>(key: &'a K) -> HeaderKeyRef<'a>
where
    K: TrNumOrStr + ?Sized,
    K::NumType: Copy + Into<StdHeaderKey>,
{
    match key.try_as_num() {
        Result::Ok(num) => HeaderKeyRef::Num((*num).into().into_inner()),
        Result::Err(text) => HeaderKeyRef::Text(text),
    }
}

/// 把存储值转换为语义输入视图。
///
/// Convert a stored header value into its semantic borrowed view.
pub(crate) fn header_value_ref_<'a, V>(value: &'a V) -> HeaderValueRef<'a>
where
    V: TrNumOrObj + ?Sized,
    V::NumType: Copy + Into<StdHeaderVal>,
{
    match value.try_as_num() {
        Result::Ok(num) => HeaderValueRef::Num((*num).into().into_inner()),
        Result::Err(obj) => HeaderValueRef::Obj {
            type_id: TrTypedEnvelope::type_id(obj),
            data: TrTypedEnvelope::data(obj),
        },
    }
}
