//! `no_std` 协议端借用参数生成代码的编译检查。
//!
//! 测试 crate 本身不启用 `std` 预导入；只有测试断言使用宿主提供的 `std` 测试框架。
//! 被检查的 service trait 使用 `&str` / `&[u8]` 借用参数，生成载荷必须落到
//! `::alloc::string::String` / `::alloc::vec::Vec`，不能再引用 `::std`。
//!
//! # `no_std` borrow-payload compile check
//!
//! The test crate disables the `std` prelude; the service trait uses borrowed `&str` /
//! `&[u8]` parameters, so generated payloads must use `::alloc` paths rather than `::std`.

#![no_std]
#![feature(associated_type_defaults)]

extern crate alloc;
extern crate std;

use alloc::string::String;

use abs_cancel::TrMayCancel;
use rpc_core_v1::{
    messaging::RpcResult,
    x_deps::denco_macro::{Decode, Encode, TrHasTypeId},
};
use rpc_svc_macro::rpc;

/// 借用参数响应 DTO。
#[derive(Clone, Debug, Decode, Encode, TrHasTypeId)]
pub struct EchoReply {
    /// 回显文本。
    pub text: String,
}

rpc_core_v1::impl_body_codec!(EchoReply);

/// 使用借用参数的 service 契约。
#[rpc(service = "no-std/probe", api = ProbeSvc)]
pub trait ProbeService {
    /// 回显 `&str` 与 `&[u8]`；二者在线上都必须转成 owned 载荷。
    fn echo(
        &self,
        text: &str,
        bytes: &[u8],
    ) -> impl TrMayCancel<'_, MayCancelOutput = RpcResult<EchoReply>>;
}

/// 测试 no_std 生成物可被引用且 service 前缀正确。
/// Test that the no_std output is referenceable and the service prefix is correct.
///
/// - 手段：读取生成的 marker 常量。
/// - 判断：前缀等于 `no-std/probe`；若生成物泄漏 `::std` 路径，本测试目标无法编译。
///
/// - Means: read the generated marker constant.
/// - Verdict: the prefix equals `no-std/probe`; a leaked `::std` path would fail compilation.
#[test]
fn no_std_borrow_payload_compiles_() {
    assert_eq!(
        <ProbeSvc as rpc_core_v1::messaging::TrRpcInterface>::PREFIX,
        "no-std/probe"
    );
}
