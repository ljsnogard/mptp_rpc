//! 类型化 Pull / Push 的客户端入口。
//!
//! 这两个 helper 把「方法 + 路径 + 端点类型元信息」落到线上头表，再返回
//! [`TypedJustFlux`] / [`TypedSlotFlux`]。它们通过标准插件客户端的请求生命周期驱动，
//! 不把 denco / 业务类型压进传输层。
//!
//! # `typed_`: typed Pull / Push client entries
//!
//! The helpers write the endpoint type metadata onto the request prefix and hand back a
//! typed flux. They run through the standard pluggable client request lifecycle; the
//! transport stays byte-only.

use alloc::format;
use core::{alloc::AllocatorClone, borrow::Borrow};

use abs_buff::{TrBuffRead, buffer::TrConsumerState};
use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_denco::message::{TrDecode, TrEncode};
use abs_mptp::{
    client::{TrMptpClient, TrRoundtripSession},
    spec::{Status, access_method::AccessMethod},
};
use gen_mcf2::gen_may_cancel_future;
use mptp_client::{PluggableMptpClient, TrMptpPluginsManager};
use mptp_smux::{
    client::{RequestSuffixStream, config::ChannelRx},
    x_deps::bumplist_alloc::TrBumpListAlloc,
};
use mptp_wire::{Headers, RequestPrefix};

use crate::{
    client::TrRpcClientConfig,
    messaging::{RpcError, RpcResult, body_::read_body_async_},
    stream::{
        AcceptType, RpcDataTypeInfo, TypedJustFlux, TypedSlotFlux, apply_request_type_headers,
        validate_response_types, write_accept,
    },
    x_deps::{abs_buff, abs_cancel, abs_mptp, gen_mcf2, mptp_smux, mptp_wire},
};

/// 打开一条类型化 Pull 流。
///
/// 请求头写 `Body_Type`（suffix codec）与 `Accept`（期望的 item codec + 类型 ID）；
/// 回复为 `200` 时交出拥有接收半边的 [`TypedJustFlux`]，否则把错误体读成
/// [`RpcError::Remote`]。流式请求不自动重放：插件客户端在收到回复前缀前负责
/// cookie / 凭据观察与必要的 401 恢复，`200` 之后由本 helper 交出 owned reader。
///
/// # Errors
///
/// `decode_alloc` 必须与 `T::Alloc` 一致：Pull 的逐项解码使用它（allocator 泛型 DTO 由
/// 调用方传入客户端 arena 的 clone，`Global` DTO 传 `Global`）。
///
/// 建流 / 发前缀失败、远端非 `200`、回复前缀解码失败、排空回复体失败都返回
/// [`RpcError`]；具体变体与 [`call_endpoint_async`](crate::client::call_endpoint_async)
/// 一致。响应前缀的 `Body_Type` / `Data_Type_Id` 与请求的 `Accept` 不一致时返回
/// [`RpcError::Decode`]（对端违反类型契约），不会把错误类型的 suffix 交给 flux。
#[allow(clippy::needless_lifetimes)]
pub fn open_pull_async<'f, C, P, B, A, T>(
    client: &'f PluggableMptpClient<C, P, B>,
    path: &'f str,
    info: RpcDataTypeInfo,
    decode_alloc: A,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<TypedJustFlux<'static, ChannelRx<C>, T>>> + 'f
where
    C: TrRpcClientConfig<B> + 'static,
    P: TrMptpPluginsManager + 'f,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState + 'static,
    T: TrDecode<Alloc = A> + 'static,
    A: Clone + 'static,
{
    OpenPullAsync::new(client, path, info, decode_alloc)
}

/// [`open_pull_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(OpenPull, new(pub(crate)))]
async fn open_pull_async_<'f, C, P, B, A, T, K>(
    client: &'f PluggableMptpClient<C, P, B>,
    path: &'f str,
    info: RpcDataTypeInfo,
    decode_alloc: A,
    cancel: K,
) -> RpcResult<TypedJustFlux<'static, ChannelRx<C>, T>>
where
    C: TrRpcClientConfig<B> + 'static,
    P: TrMptpPluginsManager + 'f,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState + 'static,
    T: TrDecode<Alloc = A> + 'static,
    A: Clone + 'static,
    K: TrCancellationToken,
{
    let accept = info
        .accept()
        .unwrap_or_else(|| AcceptType::new(info.body_codec(), info.response_suffix()));
    let alloc = <PluggableMptpClient<C, P, B> as Borrow<B>>::borrow(client).clone();
    let mut headers = Headers::new_in(alloc.clone());
    apply_request_type_headers(&mut headers, AccessMethod::Pull, &info);
    write_accept(&mut headers, accept);
    let prefix = RequestPrefix::with_headers_in(
        AccessMethod::Pull,
        path,
        Option::Some(headers),
        alloc.clone(),
    );

    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("发起 Pull {path} 失败：{err}")))?;
    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("接收 Pull {path} 回复前缀失败：{err}")))?;

    if response.status() != Status::Ok {
        let status = response.status();
        let size = response
            .headers()
            .and_then(|headers| headers.body_size())
            .unwrap_or(0usize);
        let mut body = session
            .recv_resp_body_async()
            .may_cancel_with(cancel.child_token())
            .await
            .map_err(|err| RpcError::Transport(format!("取 {path} 错误体视图失败：{err}")))?;
        let body = read_body_async_(&mut body, size, cancel.child_token()).await?;
        return Result::Err(RpcError::Remote { status, body });
    }

    // 从响应前缀核对 suffix codec 与 item 类型：对端返回 200 不代表类型契约成立。
    {
        let empty_headers = Headers::new_in(alloc.clone());
        let resp_headers = response.headers().unwrap_or(&empty_headers);
        if let Result::Err(rejection) =
            validate_response_types(AccessMethod::Pull, resp_headers, &info)
        {
            return Result::Err(RpcError::Decode(format!(
                "Pull {path} 响应类型与请求的 Accept 不一致：{rejection}"
            )));
        }
    }

    let reader = session
        .into_resp_suffix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("取 {path} 回复后缀失败：{err}")))?;
    Result::Ok(TypedJustFlux::new_in(reader, decode_alloc))
}

/// 打开一条类型化有限 Push 流。
///
/// 请求头写 `Body_Type`（suffix codec）与 `Data_Type_Id`（请求 suffix item 类型）；
/// 请求**没有 body**，调用者通过 `TypedSlotFlux::pull_async` 逐槽
/// [`Slot::set_async`](crate::stream::Slot::set_async) 写入，最后
/// [`SlotIter::finish_async`](crate::stream::SlotIter::finish_async) 半关闭请求并取回复。
/// 一次 Push 流建立后不再进入自动重放路径。
///
/// # Errors
///
/// 元信息没有声明请求 suffix 类型时返回 [`RpcError::Unsupported`]；建流 / 发前缀失败
/// 返回 [`RpcError::Transport`]。请求前缀与流本身使用客户端的 `B` arena；元素的编码来自
/// `T: TrEncode`，不涉及 decode arena。
// 返回类型完整写出 typed flux 与请求后缀流的 allocator 参数，避免引入只在本文件使用的
// 私有别名而让公开签名更难读。
#[allow(clippy::needless_lifetimes, clippy::type_complexity)]
pub fn open_push_async<'f, C, P, B, T>(
    client: &'f PluggableMptpClient<C, P, B>,
    path: &'f str,
    info: RpcDataTypeInfo,
) -> impl TrMayCancel<
    'f,
    MayCancelOutput = RpcResult<
        TypedSlotFlux<'static, RequestSuffixStream<C, RequestPrefix<B>, B>, T>,
    >,
> + 'f
where
    C: TrRpcClientConfig<B> + 'static,
    P: TrMptpPluginsManager + 'f,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'static,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState + 'static,
    T: TrEncode + 'static,
{
    OpenPushAsync::new(client, path, info)
}

/// [`open_push_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(OpenPush, new(pub(crate)))]
async fn open_push_async_<'f, C, P, B, T, K>(
    client: &'f PluggableMptpClient<C, P, B>,
    path: &'f str,
    info: RpcDataTypeInfo,
    cancel: K,
) -> RpcResult<TypedSlotFlux<'static, RequestSuffixStream<C, RequestPrefix<B>, B>, T>>
where
    C: TrRpcClientConfig<B> + 'static,
    P: TrMptpPluginsManager + 'f,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync + 'static,
    ChannelRx<C>: TrBuffRead<u8> + TrConsumerState + 'static,
    T: TrEncode + 'static,
    K: TrCancellationToken,
{
    let Some(_id) = info.request_suffix() else {
        return Result::Err(RpcError::Unsupported(format!(
            "Push {path} 的端点元信息没有声明 request_suffix 类型 ID"
        )));
    };
    let alloc = <PluggableMptpClient<C, P, B> as Borrow<B>>::borrow(client).clone();
    let mut headers = Headers::new_in(alloc.clone());
    apply_request_type_headers(&mut headers, AccessMethod::Push, &info);
    let prefix =
        RequestPrefix::with_headers_in(AccessMethod::Push, path, Option::Some(headers), alloc);

    let session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("发起 Push {path} 失败：{err}")))?;
    let stream = session
        .into_request_suffix_stream()
        .map_err(|err| RpcError::Transport(format!("打开 {path} 请求后缀写端失败：{err}")))?;
    Result::Ok(TypedSlotFlux::new(stream))
}
