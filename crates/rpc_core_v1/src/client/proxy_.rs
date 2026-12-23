//! 客户端极简代理与通用 unary 调用。
//!
//! 客户端侧**只保留一个**代理：[`ClientProxy`] 在运行期只持有 `&PluggableMptpClient<C, P>`，
//! interface 信息由零大小的类型参数 `I` 携带。它没有 `Client` 包装层，也没有
//! `base_path` 字段；一个代理可以实现协议端里的**所有** service trait。
//!
//! 一次 unary 调用由 [`call_unary_async`] 完成：拼路径 → 请求头声明分块 →
//! 编码器与 `send_req_body_async` 通过 ring 边编码边发送 → 检查状态 → 流式解码回复。
//! 调用方构造 body 后把这一步交给本模块。
//!
//! # `proxy_`: the minimal client proxy and unary calls
//!
//! The client keeps exactly one proxy: [`ClientProxy`] holds only `&PluggableMptpClient<C, P>` at
//! runtime, while the interface is a zero-sized type parameter. [`call_unary_async`]
//! performs one unary exchange; macro-generated methods only build the body enum variant.

use alloc::{
    alloc::Global,
    format,
    string::{String, ToString},
};
use core::{borrow::Borrow, marker::PhantomData, mem::MaybeUninit};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_denco::message::{TrDecode, TrEncode};
use abs_mptp::{
    client::{TrMptpClient, TrRoundtripSession},
    spec::{Status, StdHeaderKey, StdHeaderVal, access_method::AccessMethod},
};
use gen_mcf2::gen_may_cancel_future;
use mptp_client::{PluggableMptpClient, TrMptpPluginsManager};
use mptp_smux::DefaultBump;
use mptp_wire::{Headers, RequestPrefix};

use crate::{
    client as rpc_client,
    messaging::body_::{
        BodyRing_, K_BODY_RING_CAP_, decode_from_async_, encode_into_async_, read_body_async_,
    },
    messaging::{RpcError, RpcResult, TrRpcInterface, concat_location},
    stream::{RpcDataTypeInfo, apply_request_type_headers, validate_response_types, write_accept},
    x_deps::{abs_cancel, abs_mptp, gen_mcf2},
};

/// 客户端极简代理。
///
/// 运行期只有 `client_` 一个字段；`I` 是零大小的 interface marker，只用来携带
/// [`TrRpcInterface::PREFIX`]。它实现协议端声明的 service trait（由 `#[rpc]` 宏生成），
/// 因此调用点可以写成：
///
/// ```text
/// let proxy = client.call::<ApiV1>();
/// let goods = proxy.find("name").await?;
/// ```
pub struct ClientProxy<'a, C, P, I>
where
    C: rpc_client::TrRpcClientConfig,
    P: TrMptpPluginsManager,
    I: TrRpcInterface,
{
    /// 底层插件客户端。
    client_: &'a PluggableMptpClient<C, P>,

    /// 附加到本代理 unary 调用的请求头（缺省无）。
    ///
    /// 它只在**显式**调用 [`with_headers`](Self::with_headers) 后才有值：业务方法参数表
    /// 不出现凭据，头由代理作为切面数据携带。
    headers_: Option<Headers<Global>>,

    /// interface marker。
    _iface_: PhantomData<I>,
}

impl<'a, C, P, I> ClientProxy<'a, C, P, I>
where
    C: rpc_client::TrRpcClientConfig,
    P: TrMptpPluginsManager,
    I: TrRpcInterface,
{
    /// 由底层客户端构造代理。
    ///
    /// 通常不需要直接调用：使用 [`TrRpcClientExt::call`] 即可。
    pub const fn new(client: &'a PluggableMptpClient<C, P>) -> Self {
        ClientProxy {
            client_: client,
            headers_: Option::None,
            _iface_: PhantomData,
        }
    }

    /// 取底层客户端。
    pub const fn client(&self) -> &'a PluggableMptpClient<C, P> {
        self.client_
    }

    /// 给本代理附加额外请求头（消费式构建）。
    ///
    /// 这些头由宏生成的客户端代理传给
    /// [`call_endpoint_typed_with_headers_async`]，因此对**本代理**上的所有 unary 方法
    /// 生效，而方法签名不需要增加参数。典型用法是 `Authorization: Bearer <token>`。
    ///
    /// 协议必需的头（`Body_Transfer` / `Body_Type` / `Data_Type_Id` / `Accept`）在合并时
    /// 后写，因此额外头不能覆盖它们。
    ///
    /// # Examples
    ///
    /// ```text
    /// let headers = Headers::new_in(std::alloc::Global);
    /// let ticket = client.call::<AdminSvc>().with_headers(headers).login().await?;
    /// ```
    pub fn with_headers(mut self, headers: Headers<Global>) -> Self {
        self.headers_ = Option::Some(headers);
        self
    }

    /// 本代理附加的请求头（未设置时为 `None`）。
    ///
    /// 宏生成的客户端方法用它把代理级头传给 unary 调用入口。
    pub fn headers(&self) -> Option<&Headers<Global>> {
        self.headers_.as_ref()
    }
}

/// 让 `PluggableMptpClient` 直接获得 `call::<I>()`。
///
/// # Examples
///
/// ```
/// use rpc_core_v1::client::{
///     PluggableMptpClient, TrMptpPluginsManager, TrRpcClientConfig, TrRpcClientExt,
/// };
/// use rpc_core_v1::messaging::TrRpcInterface;
///
/// struct ApiV1;
///
/// impl TrRpcInterface for ApiV1 {
///     const PREFIX: &'static str = "api/v1";
/// }
///
/// fn select<C, P>(client: &PluggableMptpClient<C, P>)
/// where
///     C: TrRpcClientConfig,
///     P: TrMptpPluginsManager,
/// {
///     let _proxy = client.call::<ApiV1>();
/// }
/// ```
pub trait TrRpcClientExt {
    /// 客户端配置类型。
    type Config: rpc_client::TrRpcClientConfig;

    /// 插件管理器类型。
    type Plugins: TrMptpPluginsManager;

    /// 以 `I` 为 interface 选择一份客户端视图。
    fn call<I: TrRpcInterface>(&self) -> ClientProxy<'_, Self::Config, Self::Plugins, I>;
}

impl<C, P> TrRpcClientExt for PluggableMptpClient<C, P>
where
    C: rpc_client::TrRpcClientConfig,
    P: TrMptpPluginsManager,
{
    type Config = C;
    type Plugins = P;

    fn call<I: TrRpcInterface>(&self) -> ClientProxy<'_, Self::Config, Self::Plugins, I> {
        ClientProxy::new(self)
    }
}

/// 一次 unary 调用的 step 函数。
///
/// `interface` 由类型参数 `I::PREFIX` 提供，`service` 是 trait 的 `SERVICE_PATH`；
/// 两者拼成 `/{interface}/{service}`。方法名只出现在 body enum 里，不参与路由。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(UnaryCall, pub(crate), new(pub(crate)))]
async fn unary_call_async_<'a, 'f, C, P, I, Req, Rep, TyTok>(
    proxy: &'f ClientProxy<'a, C, P, I>,
    service: &'static str,
    request: Req,
    cancel: TyTok,
) -> RpcResult<Rep>
where
    'a: 'f,
    C: rpc_client::TrRpcClientConfig,
    P: TrMptpPluginsManager,
    I: TrRpcInterface,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
    TyTok: TrCancellationToken,
{
    let client = proxy.client();
    let location = concat_location(I::PREFIX, service);

    // 业务体不预编码：请求头只声明「分块」，编码器与 `send_req_body_async` 通过
    // 一对 SPSC ring 并发推进——编码写满时等待，发送搬走多少就再编多少。
    let alloc = <PluggableMptpClient<C, P> as Borrow<DefaultBump>>::borrow(client).clone();
    let mut headers = Headers::new_in(alloc.clone());
    headers.set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked.into_inner(),
    );
    headers.set_num(
        StdHeaderKey::Body_Type,
        StdHeaderVal::Mime_Body_Type_MsgPack.into_inner(),
    );
    let prefix =
        RequestPrefix::with_headers_in(AccessMethod::Call, &location, Option::Some(headers), alloc);

    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("发起 {location} 失败：{err}")))?;

    let mut ring = BodyRing_::new_unchecked([MaybeUninit::uninit(); K_BODY_RING_CAP_]);
    let (mut writer, mut reader) = BodyRing_::split(&mut ring);
    let encode_cancel = cancel.child_token();
    let encode_fut = async move {
        let result = encode_into_async_(&request, &mut writer, encode_cancel).await;
        // 无论编码成功还是失败都关闭写端：读端据此看到 EOF，不会永久等待。
        writer.close();
        result
    };
    let send_fut = session
        .send_req_body_async(&mut reader)
        .may_cancel_with(cancel.child_token());
    let (encode_res, send_res) = futures::future::join(encode_fut, send_fut).await;
    encode_res?;
    send_res.map_err(|err| RpcError::Transport(format!("发送 {location} 请求体失败：{err}")))?;

    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("接收 {location} 回复前缀失败：{err}")))?;

    let mut body_read = session
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("取 {location} 回复体失败：{err}")))?;

    if response.status() != Status::Ok {
        let size = response
            .headers()
            .and_then(|headers| headers.body_size())
            .unwrap_or(0usize);
        let body = read_body_async_(&mut body_read, size, cancel.child_token()).await?;
        return Result::Err(RpcError::Remote {
            status: response.status(),
            body,
        });
    }

    decode_from_async_::<Rep, _, _>(&mut body_read, cancel.child_token()).await
}

/// 发起一次**不带回复体**的 unary 调用（`Drop` / `Head` 语义）。
///
/// 与 [`call_endpoint_async`] 的区别：成功回复不读 body，只返回 `Ok(())`；非成功状态仍
/// 读取错误体并返回 [`RpcError::Remote`]。MPTP 规定 `Head` / `Drop` 的回复不允许带体，
/// 因此语义化端点（controller 的 DROP / HEAD）与客户端适配器走本入口。
///
/// # Errors
///
/// 传输 / 编码失败；非成功状态返回 [`RpcError::Remote`]。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_no_body_async<'f, C, P, Req>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    path: &'static str,
    request: Req,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<()>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
{
    EndpointCallNoBodyAsync::new(client, method, path.to_string(), request, Option::None)
}

/// 发起一次带自有 location 与额外请求头的**无回复体** unary 调用。
///
/// `location` 由调用方按路径参数拼好（controller 客户端代理用它替换 `{name}` 占位）；
/// `extra_headers` 会合并进请求前缀，协议头后写，不能被额外头覆盖。
///
/// # Errors
///
/// 同 [`call_endpoint_no_body_async`]。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_no_body_with_headers_async<'f, C, P, Req>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    location: String,
    request: Req,
    extra_headers: Option<Headers<Global>>,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<()>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
{
    EndpointCallNoBodyAsync::new(client, method, location, request, extra_headers)
}

/// [`call_endpoint_no_body_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(EndpointCallNoBody, pub(crate), new(pub(crate)))]
async fn endpoint_call_no_body_async_<'f, C, P, Req, K>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    location: String,
    request: Req,
    extra_headers: Option<Headers<Global>>,
    cancel: K,
) -> RpcResult<()>
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    K: TrCancellationToken,
{
    let alloc = <PluggableMptpClient<C, P> as Borrow<DefaultBump>>::borrow(client).clone();
    let mut headers = Headers::new_in(alloc.clone());
    if let Option::Some(extra) = extra_headers {
        for (key, val) in extra.iter() {
            headers.set(key.realloc_in(alloc.clone()), val.realloc_in(alloc.clone()));
        }
    }
    headers.set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked.into_inner(),
    );
    headers.set_num(
        StdHeaderKey::Body_Type,
        StdHeaderVal::Mime_Body_Type_MsgPack.into_inner(),
    );
    let prefix = RequestPrefix::with_headers_in(method, &location, Option::Some(headers), alloc);
    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("发起 {location} 失败：{err}")))?;

    let mut ring = BodyRing_::new_unchecked([MaybeUninit::uninit(); K_BODY_RING_CAP_]);
    let (mut writer, mut reader) = BodyRing_::split(&mut ring);
    let encode_cancel = cancel.child_token();
    let encode_fut = async move {
        let result = encode_into_async_(&request, &mut writer, encode_cancel).await;
        writer.close();
        result
    };
    let send_fut = session
        .send_req_body_async(&mut reader)
        .may_cancel_with(cancel.child_token());
    let (encode_res, send_res) = futures::future::join(encode_fut, send_fut).await;
    encode_res?;
    send_res.map_err(|err| RpcError::Transport(format!("发送 {location} 请求体失败：{err}")))?;

    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("接收 {location} 回复前缀失败：{err}")))?;
    let mut body_read = session
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("取 {location} 回复体失败：{err}")))?;
    if response.status() != Status::Ok {
        let size = response
            .headers()
            .and_then(|headers| headers.body_size())
            .unwrap_or(0usize);
        let body = read_body_async_(&mut body_read, size, cancel.child_token()).await?;
        return Result::Err(RpcError::Remote {
            status: response.status(),
            body,
        });
    }
    // 成功：`Head` / `Drop` 的回复没有体；读 0 字节让状态机收尾，不做 body 解码。
    let _ = read_body_async_(&mut body_read, 0usize, cancel.child_token()).await?;
    Result::Ok(())
}

/// 发起一次带方法级类型头的 unary 调用。
///
/// 与 [`call_endpoint_async`] 的区别：请求头由 `info` 写全
/// （`Body_Type` / `Data_Type_Id` / `Accept`），响应头在解码前按 `info` 校验。
/// Call 请求枚举模式的客户端代理方法体使用本入口：`path` 是
/// `TrRpcInterface::PREFIX`（完整服务前缀），`request` 是请求枚举变体，
/// `info` 是该方法的 `RpcDataTypeInfo`。
///
/// # Errors
///
/// 同 [`call_endpoint_async`]；另外响应类型头不匹配时返回
/// [`RpcError::Remote`]（`status` = 406，`body` = 拒绝原因）。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_typed_async<'f, C, P, Req, Rep>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    path: &'static str,
    info: &'static RpcDataTypeInfo,
    request: Req,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<Rep>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
{
    call_endpoint_typed_with_headers_async::<C, P, Req, Rep>(
        client,
        method,
        path,
        info,
        request,
        Option::None,
    )
}

/// 发起一次带方法级类型头**和调用方额外请求头**的 unary 调用。
///
/// 与 [`call_endpoint_typed_async`] 的区别只有 `extra_headers`：它被合并进请求前缀，
/// 使「凭据走请求头」这类横切数据不必出现在业务方法参数表里。合并顺序是「额外头先写、
/// 协议头后写」，因此 `Body_Transfer` / `Body_Type` / `Data_Type_Id` / `Accept` 不会被
/// 额外头覆盖。
///
/// `ClientProxy::with_headers` 配合宏生成的客户端代理会自动走本入口。
///
/// # Errors
///
/// 同 [`call_endpoint_typed_async`]。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_typed_with_headers_async<'f, C, P, Req, Rep>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    path: &'static str,
    info: &'static RpcDataTypeInfo,
    request: Req,
    extra_headers: Option<&Headers<Global>>,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<Rep>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
{
    EndpointCallTypedAsync::<'f, 'f, C, P, Req, Rep>::new(
        client,
        method,
        path.to_string(),
        info,
        request,
        extra_headers.map(|headers| headers.realloc_in(Global)),
    )
}

/// 发起一次带方法级类型头、自有 location 与额外请求头的 unary 调用。
///
/// 与 [`call_endpoint_typed_with_headers_async`] 的区别：`location` 直接由调用方拼好
/// （controller 客户端代理用它替换路径占位），额外请求头由调用方按 `Global` 分配好；
/// 字节复制到客户端自己的请求 arena 后原对象即释放。
///
/// # Errors
///
/// 同 [`call_endpoint_typed_async`]。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_typed_with_owned_location_async<'f, C, P, Req, Rep>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    location: String,
    info: &'static RpcDataTypeInfo,
    request: Req,
    extra_headers: Option<Headers<Global>>,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<Rep>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
{
    EndpointCallTypedAsync::<'f, 'f, C, P, Req, Rep>::new(
        client,
        method,
        location,
        info,
        request,
        extra_headers,
    )
}

/// [`call_endpoint_typed_with_headers_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(EndpointCallTyped, pub(crate), new(pub(crate)))]
async fn endpoint_call_typed_async_<'f, C, P, Req, Rep, K>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    location: String,
    info: &'static RpcDataTypeInfo,
    request: Req,
    extra_headers: Option<Headers<Global>>,
    cancel: K,
) -> RpcResult<Rep>
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
    K: TrCancellationToken,
{
    let alloc = <PluggableMptpClient<C, P> as Borrow<DefaultBump>>::borrow(client).clone();
    let mut headers = Headers::new_in(alloc.clone());
    if let Option::Some(extra) = extra_headers {
        for (key, val) in extra.iter() {
            headers.set(key.realloc_in(alloc.clone()), val.realloc_in(alloc.clone()));
        }
    }
    headers.set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked.into_inner(),
    );
    apply_request_type_headers(&mut headers, method, info);
    if let Option::Some(accept) = info.accept() {
        write_accept(&mut headers, accept);
    }
    let prefix =
        RequestPrefix::with_headers_in(method, &location, Option::Some(headers), alloc.clone());
    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("发起 {location} 失败：{err}")))?;

    let mut ring = BodyRing_::new_unchecked([MaybeUninit::uninit(); K_BODY_RING_CAP_]);
    let (mut writer, mut reader) = BodyRing_::split(&mut ring);
    let encode_cancel = cancel.child_token();
    let encode_fut = async move {
        let result = encode_into_async_(&request, &mut writer, encode_cancel).await;
        writer.close();
        result
    };
    let send_fut = session
        .send_req_body_async(&mut reader)
        .may_cancel_with(cancel.child_token());
    let (encode_res, send_res) = futures::future::join(encode_fut, send_fut).await;
    encode_res?;
    send_res.map_err(|err| RpcError::Transport(format!("发送 {location} 请求体失败：{err}")))?;

    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("接收 {location} 回复前缀失败：{err}")))?;
    let mut body_read = session
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("取 {location} 回复体失败：{err}")))?;
    if response.status() != Status::Ok {
        let size = response
            .headers()
            .and_then(|headers| headers.body_size())
            .unwrap_or(0usize);
        let body = read_body_async_(&mut body_read, size, cancel.child_token()).await?;
        return Result::Err(RpcError::Remote {
            status: response.status(),
            body,
        });
    }

    let empty_headers = Headers::new_in(alloc.clone());
    let response_headers = response.headers().unwrap_or(&empty_headers);
    validate_response_types(method, response_headers, info).map_err(|rejection| {
        RpcError::Remote {
            status: rejection.status(),
            body: rejection.to_string().into_bytes(),
        }
    })?;

    decode_from_async_::<Rep, _, _>(&mut body_read, cancel.child_token()).await
}

/// 发起一次 unary 调用，返回具名、可取消的 future。
///
/// 这是 unary 客户端方法体使用的入口；普通使用者通常经由更高层的代理方法调用，不需要
/// 直接调用它。
///
/// # Errors
///
/// future 完成后返回：
///
/// - [`RpcError::Transport`]：建流、发前缀 / body 或收前缀 / body 失败；
/// - [`RpcError::Encode`] / [`RpcError::Decode`]：业务体编解码失败；
/// - [`RpcError::Remote`]：对端返回非 `200` 状态，`body` 保留原始错误体。
#[allow(clippy::needless_lifetimes)]
pub fn call_unary_async<'a, 'f, C, P, I, Req, Rep>(
    proxy: &'f ClientProxy<'a, C, P, I>,
    service: &'static str,
    request: Req,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<Rep>> + 'f
where
    'a: 'f,
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    I: TrRpcInterface + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
{
    UnaryCallAsync::<'a, 'f, 'f, C, P, I, Req, Rep>::new(proxy, service, request)
}

/// 发起一次按指定访问方法 + 完整路径的 unary 调用。
///
/// 这是 `#[rpc(controller = "...")]` controller 形态生成的客户端代理方法体使用的入口：
/// 与 [`call_unary_async`] 不同，这里直接给 `client` + `method` + 完整路径，不经过
/// interface / service 拼接。
///
/// # Errors
///
/// 同 [`call_unary_async`]：传输 / 编解码 / 远端非 `200` 状态分别映射成对应的
/// [`RpcError`]。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_async<'f, C, P, Req, Rep>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    path: &'static str,
    request: Req,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<Rep>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
{
    EndpointCallAsync::new(client, method, path.to_string(), request)
}

/// 发起一次按指定访问方法与**运行期 location** 的 unary 调用。
///
/// 与 [`call_endpoint_async`] 的区别只在路径不需要是 `&'static str`：适用 controller
/// 形态中由路径参数拼出的动态 location（例如 `/im/v1/rooms/3/channels/7/join`）。
/// 不使用方法级类型头（由服务端 `TypePolicy::Optional` 放行缺省类型头），因此调用方
/// 不需要持有服务端 controller 生成的 `RpcDataTypeInfo` 常量。
///
/// # Errors
///
/// 同 [`call_endpoint_async`]：传输 / 编解码 / 远端非 `200` 状态分别映射成对应的
/// [`RpcError`]。
#[allow(clippy::needless_lifetimes)]
pub fn call_endpoint_with_owned_location_async<'f, C, P, Req, Rep>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    location: String,
    request: Req,
) -> impl TrMayCancel<'f, MayCancelOutput = RpcResult<Rep>> + 'f
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
{
    EndpointCallAsync::new(client, method, location, request)
}

/// [`call_endpoint_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(EndpointCall, pub(crate), new(pub(crate)))]
async fn endpoint_call_async_<'f, C, P, Req, Rep, K>(
    client: &'f PluggableMptpClient<C, P>,
    method: AccessMethod,
    location: String,
    request: Req,
    cancel: K,
) -> RpcResult<Rep>
where
    C: crate::client::TrRpcClientConfig + 'f,
    P: TrMptpPluginsManager + 'f,
    Req: TrEncode + 'f,
    Rep: TrDecode<Alloc = Global> + 'f,
    K: TrCancellationToken,
{
    let alloc = <PluggableMptpClient<C, P> as Borrow<DefaultBump>>::borrow(client).clone();
    let mut headers = Headers::new_in(alloc.clone());
    headers.set_num(
        StdHeaderKey::Body_Transfer,
        StdHeaderVal::Body_Transfer_Chunked.into_inner(),
    );
    headers.set_num(
        StdHeaderKey::Body_Type,
        StdHeaderVal::Mime_Body_Type_MsgPack.into_inner(),
    );
    let prefix = RequestPrefix::with_headers_in(method, &location, Option::Some(headers), alloc);
    let mut session = client
        .request_roundtrip_async(prefix)
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("发起 {location} 失败：{err}")))?;

    let mut ring = BodyRing_::new_unchecked([MaybeUninit::uninit(); K_BODY_RING_CAP_]);
    let (mut writer, mut reader) = BodyRing_::split(&mut ring);
    let encode_cancel = cancel.child_token();
    let encode_fut = async move {
        let result = encode_into_async_(&request, &mut writer, encode_cancel).await;
        writer.close();
        result
    };
    let send_fut = session
        .send_req_body_async(&mut reader)
        .may_cancel_with(cancel.child_token());
    let (encode_res, send_res) = futures::future::join(encode_fut, send_fut).await;
    encode_res?;
    send_res.map_err(|err| RpcError::Transport(format!("发送 {location} 请求体失败：{err}")))?;

    let response = session
        .recv_resp_prefix_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("接收 {location} 回复前缀失败：{err}")))?;
    let mut body_read = session
        .recv_resp_body_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| RpcError::Transport(format!("取 {location} 回复体失败：{err}")))?;
    if response.status() != Status::Ok {
        let size = response
            .headers()
            .and_then(|headers| headers.body_size())
            .unwrap_or(0usize);
        let body = read_body_async_(&mut body_read, size, cancel.child_token()).await?;
        return Result::Err(RpcError::Remote {
            status: response.status(),
            body,
        });
    }
    decode_from_async_::<Rep, _, _>(&mut body_read, cancel.child_token()).await
}
