//! `#[rpc]` 对 allocator 泛型 `B` 的编译与元信息测试。
//!
//! 覆盖带 `B: TrBumpListAlloc` 的 service trait / `impl_of`、controller 泛型 impl、
//! 客户端代理的 trait impl，以及不同 B 下的类型头指纹一致性。

#![feature(associated_type_defaults)]
#![feature(allocator_ext)]
#![feature(impl_trait_in_assoc_type)]

extern crate alloc;

use core::alloc::AllocatorClone;

use abs_cancel::{TrCancellationToken, TrMayCancel};
use denco_derive::{Decode, Encode, TrHasTypeId};
use gen_mcf2::gen_may_cancel_future;
use mptp_serving::x_deps::abs_str;
use mptp_serving::x_deps::bumplist_alloc::{
    BigPage, BumpListAlloc, SegregatedFit, TrBumpListAlloc,
};
use mptp_serving::x_deps::mptp_smux;
use rpc_core_v1::{
    client::{ClientProxy, TrMptpPluginsManager, TrRpcClientConfig},
    messaging::RpcResult,
    serving::TrReplyError,
    stream::TrDataTypeId,
    x_deps::abs_mptp::spec::Status,
};
use rpc_svc_macro::rpc;

/// 客户端策略的默认 bump（`BigPage<MostFullFirst>`）；与 `mptp_smux::DefaultBump` 同型。
type ClientBump = mptp_smux::DefaultBump;

/// 服务端策略的默认 bump（`BigPage<SegregatedFit>`）。
type ServerBump = BumpListAlloc<BigPage<SegregatedFit>>;

/// 带 allocator 泛型的 DTO。
#[derive(Clone, Decode, Encode, TrHasTypeId)]
struct EchoDto<B: TrBumpListAlloc + AllocatorClone> {
    /// 文本内容。
    text: abs_str::String<B>,
}

/// 带 `B` 的 Call service trait：请求枚举与响应都随 B 泛化。
#[rpc(service = "test/echo", api = EchoSvc)]
trait EchoService<B: TrBumpListAlloc + AllocatorClone> {
    /// 回显请求 DTO。
    fn echo(
        &self,
        body: EchoDto<B>,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<EchoDto<B>>>;

    /// 返回 Global 字符串，验证响应不引用 B 时走 Global 解码。
    fn ping(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<String>>;
}

/// 立即就绪、支持取消的测试 future。
#[gen_may_cancel_future(ReadyValue, pub(crate), new(pub(crate)))]
async fn ready_value_<'f, T, K>(value: RpcResult<T>, cancel: K) -> RpcResult<T>
where
    T: 'f,
    K: TrCancellationToken,
{
    let _ = cancel;
    value
}

/// 泛型服务实现：同一份实现可对任意 B 实例化。
struct EchoImpl<B: TrBumpListAlloc + AllocatorClone> {
    /// 服务端 arena；字段参与类型约束，避免未使用参数。
    _bump_: B,
}

#[rpc(impl_of(EchoSvc))]
impl<B: TrBumpListAlloc + AllocatorClone> EchoService<B> for EchoImpl<B> {
    fn echo(
        &self,
        body: EchoDto<B>,
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<EchoDto<B>>> {
        ReadyValueAsync::new(Result::Ok(body))
    }

    fn ping(&self) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<String>> {
        ReadyValueAsync::new(Result::Ok(String::from("pong")))
    }
}

/// 泛型 controller 的错误类型。
struct CtlError;

impl TrReplyError for CtlError {
    fn status(&self) -> Status {
        Status::InternalServerError
    }

    fn message(&self) -> String {
        String::from("ctl error")
    }
}

/// 泛型 controller：自身类型与端点类型都随 B 泛化。
struct EchoController<B: TrBumpListAlloc + AllocatorClone> {
    /// controller 持有的 arena。
    bump_: B,
}

#[rpc(controller = "test/ctl")]
impl<B: TrBumpListAlloc + AllocatorClone> EchoController<B> {
    /// 回显请求体。
    #[rpc(call = "echo")]
    async fn echo(&self, #[rpc(from = "body")] body: EchoDto<B>) -> Result<EchoDto<B>, CtlError> {
        let _ = &self.bump_;
        Ok(body)
    }

    /// 返回 Global 字符串。
    #[rpc(view = "ping")]
    async fn ping(&self) -> Result<String, CtlError> {
        Ok(String::from("pong"))
    }
}

/// 测试不同 allocator 策略下 service 元信息指纹一致，且 impl / 客户端代理按 B 泛化。
/// Test that service metadata type ids agree across allocators and that the impl and
/// client proxy are generic over B.
///
/// - 手段：读取 `EchoSvcMeta` 在两个 B 类型上的方法级类型头并比较；再用编译期 where
///   子句断言服务端 impl 与客户端代理分别对客户端 / 服务端 B 实现同一 trait。
/// - 判断：两个 B 的请求 / 响应类型 ID 相同；相关 trait bound 编译通过。
#[test]
fn generic_service_and_controller_compile_() {
    let client_info = EchoSvcMeta::<ClientBump>::ECHO_SVC_ECHO_INFO;
    let server_info = EchoSvcMeta::<ServerBump>::ECHO_SVC_ECHO_INFO;
    assert_eq!(client_info.request_body(), server_info.request_body());
    assert_eq!(client_info.response_body(), server_info.response_body());
    assert_eq!(
        <EchoDto<ClientBump> as TrDataTypeId>::DATA_TYPE_ID,
        <EchoDto<ServerBump> as TrDataTypeId>::DATA_TYPE_ID,
    );

    let ctl_client_info = EchoControllerContractMeta::<ClientBump>::ECHO_INFO;
    let ctl_server_info = EchoControllerContractMeta::<ServerBump>::ECHO_INFO;
    assert_eq!(
        ctl_client_info.request_body(),
        ctl_server_info.request_body()
    );
    assert_eq!(
        ctl_client_info.response_body(),
        ctl_server_info.response_body()
    );
}

/// 编译期断言：同一 trait 可由服务端 / 客户端的不同 B 实现，且客户端代理泛化 B。
/// Compile-time assertion that the same trait is implemented on both sides with different
/// B values and that the client proxy is generic over B.
fn _assert_generic_impls<'a, C, P>()
where
    C: TrRpcClientConfig<ClientBump>,
    P: TrMptpPluginsManager + 'a,
    EchoImpl<ClientBump>: EchoService<ClientBump>,
    EchoImpl<ServerBump>: EchoService<ServerBump>,
    ClientProxy<'a, C, P, EchoSvc, ClientBump>: EchoService<ClientBump>,
{
}
