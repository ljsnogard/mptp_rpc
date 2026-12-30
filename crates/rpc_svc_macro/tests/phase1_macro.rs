//! `#[rpc]` 新宏形状在步骤 3 第一阶段目标 API 上的编译与形状测试。
//!
//! 测试覆盖：Call service trait / `impl_of`、controller 的 `Call` 与 `Pull` 端点、自
//! 由函数端点、`install_into` 的当前 `RadixRouter<C, B>` 与 `mm_ptr::Shared` 形状，以及
//! 新插件客户端 `ClientProxy` 的泛型编译。
//!
//! # Compile-shape tests for the step-3 phase-1 macro contract
//!
//! These tests cover the Call service trait / `impl_of`, controller `Call` and `Pull`
//! endpoints, free-function endpoints, the current `RadixRouter<C, B>` / `mm_ptr::Shared`
//! `install_into` shape, and compilation of the new pluggable-client `ClientProxy`.

#![feature(associated_type_defaults)]
#![feature(impl_trait_in_assoc_type)]
#![feature(allocator_ext)]
#![recursion_limit = "256"]
// 测试显式 `impl Future` 返回形状（非 async fn）的中间件实现，覆盖作者 trait 的普通函数形态。
#![allow(clippy::manual_async_fn)]

extern crate alloc;

use abs_cancel::{NonCancellableToken, TrCancellationToken, TrMayCancel};
use gen_mcf2::gen_may_cancel_future;
use mptp_serving::AuthIdentity;
use rpc_core_v1::{
    client::{PluggableMptpClient, TrMptpPluginsManager, TrRpcClientConfig, TrRpcClientExt},
    messaging::{RpcResult, TrRpcInterface},
    serving::TrReplyError,
    x_deps::{
        abs_mptp::spec::Status,
        denco_derive::{Decode, Encode, TrHasTypeId},
    },
};
use rpc_svc_macro::rpc;

/// 线上房间摘要。
#[derive(Clone, Debug, PartialEq, Decode, Encode, TrHasTypeId)]
pub struct RoomSummary {
    /// 房间标识。
    pub id: u64,

    /// 房间名。
    pub name: String,
}

/// 线上房间快照。
#[derive(Clone, Debug, PartialEq, Decode, Encode, TrHasTypeId)]
pub struct RoomSnapshot {
    /// 房间标识。
    pub room_id: u64,
}

/// 线上消息。
#[derive(Clone, Debug, PartialEq, Decode, Encode, TrHasTypeId)]
pub struct Message {
    /// 文本。
    pub text: String,
}

/// 房间服务：0 参 / 1 参 / 多参 / 借用参数各一个方法。
#[rpc(service = "im/v1/room", api = RoomSvc)]
pub trait RoomService {
    /// 我加入的房间。
    fn list_my_rooms(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RoomSnapshot>>;

    /// 创建房间。
    fn create_room(
        &self,
        name: String,
        topic: Option<String>,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RoomSummary>>;

    /// 加入房间。
    fn join_room(
        &self,
        room_id: u64,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RoomSnapshot>>;

    /// 发送消息（`text` 是借用参数，线上载荷必须转成 owned `String`）。
    fn send_message(
        &self,
        room_id: u64,
        text: &str,
        client_msg_id: u64,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Message>>;
}

/// 立即就绪、支持取消的测试实现。
#[gen_may_cancel_future(ReadyTest, pub(crate), new(pub(crate)))]
async fn ready_test_<'f, T, K>(value: RpcResult<T>, cancel: K) -> RpcResult<T>
where
    T: 'f,
    K: TrCancellationToken,
{
    let _ = cancel;
    value
}

/// 业务实现：所有方法都以已经算好的结果应答。
pub struct RoomServiceImpl;

#[rpc(impl_of(RoomSvc))]
impl RoomService for RoomServiceImpl {
    fn list_my_rooms(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RoomSnapshot>> {
        ReadyTestAsync::new(Result::Ok(RoomSnapshot { room_id: 0 }))
    }

    fn create_room(
        &self,
        name: String,
        topic: Option<String>,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RoomSummary>> {
        ReadyTestAsync::new(Result::Ok(RoomSummary {
            id: 7u64,
            name: format!("{name}/{topic:?}"),
        }))
    }

    fn join_room(
        &self,
        room_id: u64,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<RoomSnapshot>> {
        ReadyTestAsync::new(Result::Ok(RoomSnapshot { room_id }))
    }

    fn send_message(
        &self,
        room_id: u64,
        text: &str,
        _client_msg_id: u64,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<Message>> {
        ReadyTestAsync::new(Result::Ok(Message {
            text: format!("{room_id}:{text}"),
        }))
    }
}

/// 场景请求体。
#[derive(Clone, Debug, PartialEq, Decode, Encode, TrHasTypeId)]
pub struct JoinRequest {
    /// 期望显示名。
    pub name: String,
}

/// 场景响应。
#[derive(Clone, Debug, PartialEq, Decode, Encode, TrHasTypeId)]
pub struct PlanetDescriptor {
    /// 行星标识。
    pub id: u64,

    /// 行星名。
    pub name: String,
}

/// 场景业务错误。
#[derive(Debug)]
pub struct SceneError;

impl TrReplyError for SceneError {
    fn status(&self) -> Status {
        Status::BadRequest
    }

    fn message(&self) -> String {
        String::from("scene error")
    }
}

/// 只做放行的测试中间件：验证 `middleware = ...` 属性能进入生成的 installer。
struct PassThrough_;

impl<C, B> mptp_serving::TrMiddleware<C, B> for PassThrough_
where
    C: mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<B> + 'static,
    B: mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
        + core::alloc::AllocatorClone
        + Send
        + Sync
        + 'static,
{
    fn call<'x, 'f>(
        &'x self,
        _endpoint: &'x mptp_serving::Endpoint<C, B>,
        ctx: &'x mut mptp_serving::MptpContext<'f, C, B>,
        next: &'x mut dyn mptp_serving::TrMiddlewareNext<'f, C, B>,
    ) -> impl core::future::Future<Output = Result<Option<Status>, mptp_serving::ServeError>> + 'x
    where
        'f: 'x,
    {
        async move { next.next(&mut *ctx).await }
    }
}

/// 检查全部请求来源与 controller 中间件声明的测试 controller。
struct InspectController;

#[rpc(controller = "inspect", middleware = PassThrough_)]
impl InspectController {
    /// Post `/inspect`：`.` 表示 controller 基础路径本身。
    #[rpc(post = ".")]
    #[allow(dead_code)]
    async fn inspect_root(
        &self,
        #[rpc(from = "body")] req: JoinRequest,
    ) -> Result<PlanetDescriptor, SceneError> {
        Ok(PlanetDescriptor {
            id: 0,
            name: req.name,
        })
    }

    /// View `/inspect/items/{item_id}`：path + header + body + parts 组合。
    #[rpc(view = "items/{item_id}")]
    #[allow(dead_code)]
    async fn inspect_item(
        &self,
        item_id: u64,
        #[rpc(from = "header", param = "X-Trace-Id")] trace_id: String,
        #[rpc(from = "body")] req: JoinRequest,
        #[rpc(from = "parts")] caller: AuthIdentity,
    ) -> Result<PlanetDescriptor, SceneError> {
        let _ = caller;
        Ok(PlanetDescriptor {
            id: item_id,
            name: format!("{}:{trace_id}", req.name),
        })
    }
}

/// 场景服务：一个 controller。
pub struct SceneService {
    /// 下一个行星标识。
    pub next_id: u64,
}

#[rpc(controller = "scene")]
impl SceneService {
    /// 加入场景。
    #[rpc(call = "join")]
    #[allow(dead_code)]
    async fn join(&self, req: JoinRequest) -> Result<PlanetDescriptor, SceneError> {
        let _ = self.next_id;
        Ok(PlanetDescriptor {
            id: 1,
            name: req.name,
        })
    }

    /// 拉取某颗行星的数据流（示意：返回一个单元素迭代器）。
    #[rpc(pull = "planets/{id}")]
    #[allow(dead_code)]
    fn pull_planet(
        &self,
        id: u64,
    ) -> impl rpc_core_v1::x_deps::abs_async_iter::TrAsyncIterator<Item = u64> {
        core::iter::once(id)
    }

    /// `Drop` 端点：回复不允许带体。
    #[rpc(drop = "leave")]
    #[allow(dead_code)]
    async fn leave(&self, room_id: u64) -> Result<(), SceneError> {
        let _ = (self.next_id, room_id);
        Ok(())
    }

    /// `Head` 端点：只写状态与头，不写体。
    #[rpc(head = "planet/info")]
    #[allow(dead_code)]
    async fn planet_info(&self) -> Result<(), SceneError> {
        let _ = self.next_id;
        Ok(())
    }

    /// `View` 端点：读取资源本体。
    #[rpc(view = "planet")]
    #[allow(dead_code)]
    async fn view_planet(&self) -> Result<PlanetDescriptor, SceneError> {
        let _ = self.next_id;
        Ok(PlanetDescriptor {
            id: 5,
            name: String::from("view"),
        })
    }

    /// `Post` 端点：带请求体创建资源。
    #[rpc(post = "planet")]
    #[allow(dead_code)]
    async fn create_planet(&self, req: JoinRequest) -> Result<PlanetDescriptor, SceneError> {
        let _ = self.next_id;
        Ok(PlanetDescriptor {
            id: 6,
            name: req.name,
        })
    }
}

/// 自由函数端点。
#[rpc(call = "scene/ping")]
#[allow(dead_code)]
async fn ping(req: JoinRequest) -> Result<PlanetDescriptor, SceneError> {
    Ok(PlanetDescriptor {
        id: 3,
        name: req.name,
    })
}

/// 测试 marker 携带完整服务前缀。
/// Test that the generated marker carries the full service prefix.
///
/// - 手段：读取 `RoomSvc::PREFIX`。
/// - 判断：等于 `im/v1/room`。
///
/// - Means: read `RoomSvc::PREFIX`.
/// - Verdict: it equals `im/v1/room`.
#[test]
fn marker_prefix_is_service_path_() {
    assert_eq!(RoomSvc::PREFIX, "im/v1/room");
}

/// 测试方法级类型头常量携带请求/响应类型 ID。
/// Test that method-level type-info constants carry request/response type IDs.
///
/// - 手段：读取 `ROOM_SVC_CREATE_ROOM_INFO` 的请求与响应 body 类型。
/// - 判断：分别等于 `RoomService::__Req_create_room` 与 `RoomSummary` 的类型 ID。
///
/// - Means: read the request/response body types of `ROOM_SVC_CREATE_ROOM_INFO`.
/// - Verdict: they equal the type IDs of `RoomService::__Req_create_room` and `RoomSummary`.
#[test]
fn method_info_carries_payload_and_response_types_() {
    use rpc_core_v1::stream::TrDataTypeId;

    let info = ROOM_SVC_CREATE_ROOM_INFO;
    assert_eq!(
        info.request_body(),
        Some(<<RoomServiceImpl as RoomService>::__Req_create_room as TrDataTypeId>::DATA_TYPE_ID)
    );
    assert_eq!(
        info.response_body(),
        Some(<RoomSummary as TrDataTypeId>::DATA_TYPE_ID)
    );
}

/// 测试 `impl_of` 与 controller 的 `install_into` 在当前 `RadixRouter<C, B>` / Shared 形状下可编译。
/// Test that `impl_of` and controller `install_into` compile against the current
/// `RadixRouter<C, B>` / Shared shape.
///
/// - 手段：用泛型函数引用生成的两个 `install_into` 与自由函数 `install_into`。
/// - 判断：函数体通过类型检查（不需要真实连接或配置实例）。
///
/// - Means: reference the generated `impl_of`, controller and free-function `install_into`
///   from generic functions.
/// - Verdict: the bodies type-check without a real connection or config instance.
#[test]
fn installers_use_current_router_and_shared_shape_() {
    #[allow(dead_code)]
    fn assert_impl_of<C, B, A>()
    where
        C: mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<B> + 'static,
        B: mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
            + core::alloc::AllocatorClone
            + Send
            + Sync
            + 'static,
        A: core::alloc::AllocatorClone + Send + Sync + 'static,
        RoomServiceImpl: Send + Sync + 'static,
    {
        let _ = __rpc_impl_of_RoomServiceImpl_via_RoomSvc::install_into::<C, B, A>;
    }

    #[allow(dead_code)]
    fn assert_controller<C, B, A>()
    where
        C: mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<B> + 'static,
        B: mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
            + core::alloc::AllocatorClone
            + Send
            + Sync
            + 'static,
        A: core::alloc::AllocatorClone + Send + Sync + 'static,
        SceneService: Send + Sync + 'static,
    {
        let _ = __rpc_controller_SceneService::install_into::<C, B, A>;
    }

    #[allow(dead_code)]
    fn assert_free<C, B>()
    where
        C: mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<B> + 'static,
        B: mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
            + core::alloc::AllocatorClone
            + Send
            + Sync
            + 'static,
    {
        let _ = __rpc_handler_ping::install_into::<C, B>;
    }
}

/// 测试 controller 公共契约常量、类型头与 `TrController` 实现可被引用。
/// Test that the controller contract constants, type info and `TrController` impl are
/// referenceable.
///
/// - 手段：读取生成的契约常量并检查 path/header/body 组合端点的类型头。
/// - 判断：interface 与完整 pattern 正确，请求/响应类型头都存在；`TrController` 约束
///   在泛型函数中成立。
///
/// - Means: read generated contract constants and inspect the type info of the combined
///   path/header/body endpoint.
/// - Verdict: interface and pattern are right, request/response type info are present,
///   and the `TrController` bound holds in a generic function.
#[test]
fn controller_contract_and_trait_are_usable_() {
    assert_eq!(InspectControllerContract::CONTROLLER, "inspect");
    assert_eq!(
        InspectControllerContract::INSPECT_ITEM_PATTERN,
        "inspect/items/{item_id}"
    );
    assert_eq!(InspectControllerContract::INSPECT_ROOT_PATTERN, "inspect");
    let info = InspectControllerContract::INSPECT_ITEM_INFO;
    assert!(info.request_body().is_some());
    assert!(info.response_body().is_some());

    #[allow(dead_code)]
    fn assert_controller<C, B>()
    where
        C: mptp_serving::x_deps::mptp_smux::serving::config::TrConfig<B> + 'static,
        B: mptp_serving::x_deps::bumplist_alloc::TrBumpListAlloc
            + core::alloc::AllocatorClone
            + Send
            + Sync
            + 'static,
        InspectController: mptp_serving::TrController<C, B>,
    {
    }
}

/// 测试服务 trait 为新的插件客户端 `ClientProxy<'a, C, P, Marker>` 生成 impl 并可编译。
/// Test that the service trait impl for the new pluggable-client
/// `ClientProxy<'a, C, P, Marker>` compiles.
///
/// - 手段：用泛型函数从 `PluggableMptpClient<C, P>` 取 `RoomSvc` 视图并调用一个生成方法。
/// - 判断：通过类型检查；调用返回可取消 future（不实际建连）。
///
/// - Means: take the `RoomSvc` view from `PluggableMptpClient<C, P>` and call a generated
///   method in a generic function.
/// - Verdict: it type-checks; the call returns a cancellable future without a connection.
#[test]
fn client_proxy_compiles_for_pluggable_client_() {
    #[allow(dead_code)]
    fn assert_client<C, P>(client: &PluggableMptpClient<C, P>)
    where
        C: TrRpcClientConfig,
        P: TrMptpPluginsManager,
    {
        let proxy = client.call::<RoomSvc>();
        let _ = proxy
            .list_my_rooms()
            .may_cancel_with(NonCancellableToken::new());
        let _ = proxy
            .send_message(1u64, "hi", 2u64)
            .may_cancel_with(NonCancellableToken::new());
    }
}
