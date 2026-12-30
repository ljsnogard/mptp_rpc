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
    HeaderKeyRef, HeaderValueRef, StdHeaderKey, StdHeaderVal, TrHeaders, TrHeadersMut, TrNumOrObj,
    TrNumOrStr, TrTypedEnvelope,
};
use mptp_wire::Headers;

use crate::x_deps::{abs_mptp, mptp_wire};

/// 把任意标准头表复制到 `B` 的新头表。
///
/// 源表的数字键 / 数字值经 `StdHeaderKey::try_from` / `StdHeaderVal::try_from` 转成语义
/// 类型；未登记编码无法表示成 `HeaderKeyRef` / `HeaderValueRef`，会被跳过——它们本来也
/// 不能合法上线。文本键、文本值与对象值原样复制。
///
/// Copy any standard header map into a fresh map allocated by `B`. Numeric keys / values go
/// through `StdHeaderKey::try_from` / `StdHeaderVal::try_from`; unregistered codes cannot be
/// represented as `HeaderKeyRef` / `HeaderValueRef` and are skipped — they could not legally go
/// on the wire anyway. Textual keys, textual values and object values are copied as-is.
pub(crate) fn copy_headers_<B, H>(source: &H, alloc: B) -> Headers<B>
where
    B: AllocatorClone,
    H: TrHeaders + ?Sized,
{
    let mut headers = Headers::new_in(alloc);
    for (key, value) in source.iter() {
        let (Option::Some(key_ref), Option::Some(value_ref)) =
            (header_key_ref_(key), header_value_ref_(value))
        else {
            continue;
        };
        headers.add_header(key_ref, value_ref);
    }
    headers
}

/// 把存储键转换为语义输入视图；未登记的数字键返回 `None`。
///
/// Convert a stored header key into its semantic borrowed view; an unregistered numeric key
/// yields `None`.
pub(crate) fn header_key_ref_<'a, K>(key: &'a K) -> Option<HeaderKeyRef<'a>>
where
    K: TrNumOrStr + ?Sized,
    K::NumType: Copy + Into<u16>,
{
    match key.try_as_num() {
        Result::Ok(num) => {
            let raw: u16 = (*num).into();
            StdHeaderKey::try_from(raw).ok().map(HeaderKeyRef::Num)
        }
        Result::Err(text) => Option::Some(HeaderKeyRef::Text(text)),
    }
}

/// 把存储值转换为语义输入视图；未登记的数字值返回 `None`。
///
/// Convert a stored header value into its semantic borrowed view; an unregistered numeric value
/// yields `None`.
pub(crate) fn header_value_ref_<'a, V>(value: &'a V) -> Option<HeaderValueRef<'a>>
where
    V: TrNumOrObj + ?Sized,
    V::NumType: Copy + Into<u16>,
{
    match value.try_as_num() {
        Result::Ok(num) => {
            let raw: u16 = (*num).into();
            StdHeaderVal::try_from(raw).ok().map(HeaderValueRef::Std)
        }
        Result::Err(obj) => Option::Some(HeaderValueRef::Obj {
            type_id: TrTypedEnvelope::type_id(obj),
            data: TrTypedEnvelope::data(obj),
        }),
    }
}
