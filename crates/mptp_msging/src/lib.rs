//! `mptp_msging`：`TrMptpClient` 可复用的传输无关请求构建层。
//!
//! 本 crate 只依赖 `abs_mptp` 的客户端 / 会话 trait 与 `mptp_wire` 的前缀工具，不依赖
//! smux 的 dock、ring、prepare 工厂或具体 `MptpClient`。客户端实现
//! [`TrMptpClientBumpExt`]（关联 `Bump` 需满足
//! `TrBumpListAlloc + AllocatorClone + Send + Sync`，且自身实现 `Borrow<Bump>`）后即可
//! 使用 `request` / `head` / `view` / `post` / `drop` / `push` / `pull` / `invoke` 与
//! `request_prefix` 方法糖。
//!
//! [`RequestBuilder`] 持有独立的 Bump 句柄；请求前缀构造完成后，Bump 随前缀一起移交给
//! 客户端返回的会话。发送流程只走 `TrMptpClient::request_roundtrip_async` 的默认目标路径，
//! 并通过 `TrMptpCloseReqSession` 子 trait 在请求体 / 后缀发送完成后半关闭写端。
//!
//! # Examples
//!
//! ```
//! #![feature(allocator_ext)]
//!
//! use core::borrow::Borrow;
//! use mptp_msging::TrMptpClientBumpExt;
//!
//! fn assert_method_sugar<C, B>()
//! where
//!     C: TrMptpClientBumpExt<Bump = B>,
//!     B: bumplist_alloc::TrBumpListAlloc + core::alloc::AllocatorClone + Send + Sync,
//! {
//! }
//! ```

#![no_std]
#![feature(allocator_ext)]
#![feature(impl_trait_in_assoc_type)]

mod body_;
mod request_;

pub use body_::{
    BytesBody, ChunkedBody, NilBody, NoSuffix, SizedBody, Suffix,
    TrRequestBodySend, TrRequestSuffixSend,
};
pub use request_::{RequestBuilder, Response, TrMptpClientBumpExt};

pub mod x_deps {
    pub use mptp_wire;

    pub use mptp_wire::x_deps::{
        abs_buff, abs_cancel, abs_denco, abs_mm, abs_mptp, abs_smux, abs_str,
        anylr, gen_mcf2, mp_denco,
    };
}
