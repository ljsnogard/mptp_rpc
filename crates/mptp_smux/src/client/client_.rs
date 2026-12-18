//! 客户端的默认实现：在 `abs_smux` 的连接上完成「建流 → 交出 ring → 发请求」。
//!
//! 一次请求要走的五步（与 `abs_smux` 的建流契约一一对应）：
//!
//! 1. `bind_async(unspecified)`：由连接自行安排一个空闲的本端 dock（`bind(2)` 传 `0` 的
//!    语义）；
//! 2. `open_channel_async(remote_dock, message)`：登记子流身份；此时**不发任何帧**；
//! 3. **准备 ring 内存**：按本条子流的环境（两个 dock + 角色）现场构造工厂，让它生产一份
//!    准备器——这是本模块与上游契约的接缝，也是「内存从哪来」唯一的决策点；
//! 4. `accept_async(welcome, prepare)`：交出准备器，换回该子流的收发半边——建流唯一的提交点；
//! 5. 写出请求前缀（[`XtWritePrefixAsync`](crate::messaging::XtWritePrefixAsync)），
//!    把两个半边包成 [`MptpSession`](super::MptpSession) 交给调用者。
//!
//! # ring 内存的两条来源
//!
//! - [`TrMptpClient::request_async`](abs_mptp::client::TrMptpClient::request_async) /
//!   [`MptpClient::request_to_dock_async`](super::MptpClient::request_to_dock_async)：走配置里声明的默认准备
//!   **工厂**——由本 crate 用本条子流的环境现场构造工厂，再让它生产一份准备器；
//! - [`MptpClient::request_to_dock_with_prep_async`](super::MptpClient::request_to_dock_with_prep_async)：
//!   调用者**当场交出**准备器（容量、来源都由自己定），
//!   这条路径连环境都不需要构造。
//!
//! # 垛口从哪来
//!
//! `abs_mptp` 的协议形状里没有 dock（那是 `abs_smux` 的概念），因此 dock 只能落在本 crate：
//! 缺省走配置声明的 [`default_serving_dock`](super::config::TrConfig::default_serving_dock)
//! （协议约定的 [`K_DEFAULT_SERVING_DOCK`](crate::K_DEFAULT_SERVING_DOCK)），要去别处就用
//! [`MptpClient::request_to_dock_async`](super::MptpClient::request_to_dock_async)。`MptpClient`
//! **自己不持有任何垛口**：本端每次由连接安排，远端每次由调用决定。

use alloc::{alloc::Global, string::ToString};
use core::{
    alloc::AllocatorClone,
    mem::MaybeUninit,
    ops::Deref,
};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mm::res_man::{TrAllocBy, TrUnique};
use abs_mptp::{client::TrMptpClient, messaging::TrRequestPrefix, spec::access_method::AccessMethod};
use abs_smux::{
    chan::{TrChannelHandle, TrPrepareRing},
    conn::{TrConnection, TrDockBinding},
    dock::TrDock,
};
use bumplist_alloc::{
    BigPage, BumpListAlloc, BumpListAllocError, MostFullFirst, PageSize, TrBumpListAlloc,
};
use gen_mcf2::gen_may_cancel_future;
use mptp_request::TrMptpClientBumpExt;
use mptp_wire::XtWritePrefixAsync;

use super::{
    config::{self, ChannelHandle, Dock, TrConfig},
    method_::RequestBuilder,
    prep_ctx_::ClientPrepCtx,
    session::MptpSession,
};
use crate::{
    client::{NilBody, NoSuffix},
    error_::{ClientError, ProtocolError, TransportError},
    ring_prepare_::TrPrepFactory,
    x_deps::{abs_cancel, abs_mm, abs_mptp, abs_smux, gen_mcf2, mptp_wire},
};

/// 客户端持有的连接智能指针。
type SharedConn<C> = <C as abs_mptp::client::config::TrConfig>::SharedConn;

pub use crate::DefaultBump;

/// MPTP 客户端：持有共享连接与请求所用的 `BumpListAlloc`。
///
/// 它只持有连接与 arena 句柄：**没有**本端垛口（每次由连接安排），**也没有**远端垛口
/// （每次调用的实参或配置声明的缺省值）。于是同一个 `Client` 可以向任意垛口发起请求。
///
/// # 内存作用域
///
/// `MptpClient` 自己持有一份 arena 句柄。一次请求从 [`MptpClient::request`] 开始
/// **克隆**一个句柄（只增加引用计数，不申请 Page）：它随请求前缀进入 `RequestBuilder`，
/// 再由 builder 随请求一起交给 `MptpSession`；两者都 drop 后引用计数回到客户端持有的
/// 那一份。
pub struct MptpClient<C, B = DefaultBump>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 共享连接。
    conn_: SharedConn<C>,

    /// 本客户端共享的 arena；句柄本身可以随客户端移动，arena 的地址稳定在初始化页里。
    bump_: B,
}

impl<C> MptpClient<C, DefaultBump>
where
    C: TrConfig<DefaultBump>,
{
    /// 由共享连接构造客户端；页大小取 [`PageSize::P2K`]。
    ///
    /// 没有策略参数：默认的 ring 准备工厂是一个**类型**
    /// （[`TrConfig::DefaultPrepFactory`]），由本 crate 在每次裁决前用环境现场构造，没有实例
    /// 需要提前注入；目标垛口也是每次调用的实参（缺省时读配置）。
    ///
    /// # Panics
    ///
    /// [`PageSize::P2K`] 在支持 16 位 cell 下标的平台上总是受支持；不支持的目标会在
    /// 构造客户端 root arena 时 panic。需要显式处理时用
    /// [`MptpClient::new_with_page_size`]。
    pub fn new(conn: SharedConn<C>) -> Self {
        Self::new_with_page_size(conn, PageSize::P2K)
            .expect("PageSize::P2K 应当在当前平台受支持")
    }

    /// 由共享连接与页大小构造客户端。
    ///
    /// # Errors
    ///
    /// 页大小在当前平台不受支持时返回 [`BumpListAllocError::UnsupportedPageSize`]。
    pub fn new_with_page_size(
        conn: SharedConn<C>,
        page_size: PageSize,
    ) -> Result<Self, BumpListAllocError> {
        // 构造时立即申请初始化页；之后所有请求的分配都从这一片页池里走。
        // 客户端 root bump 使用大页策略；请求 / 会话继续克隆同一个句柄。
        let bump =
            BumpListAlloc::with_policy::<BigPage<MostFullFirst>>(Global, page_size)?;
        Result::Ok(MptpClient { conn_: conn, bump_: bump })
    }
}

impl<C, B> core::borrow::Borrow<B> for MptpClient<C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    fn borrow(&self) -> &B {
        &self.bump_
    }
}

impl<C, B> TrMptpClientBumpExt for MptpClient<C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    type Bump = B;
}

impl<C, B> MptpClient<C, B>
where
    C: TrConfig<B>,
    B: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    /// 由共享连接与现成的 root arena 构造客户端。
    pub const fn new_in(
        conn: SharedConn<C>,
        bump: B,
    ) -> Self {
        MptpClient {
            conn_: conn,
            bump_: bump,
        }
    }

    /// 本客户端使用的页大小。
    pub fn page_size(&self) -> PageSize {
        self.bump_.page_size()
    }

    /// 本客户端 bump 的借用句柄。
    ///
    /// `&B` 实现 `AllocatorClone`（`Allocator` 的共享借用实现），因此可以直接拿它
    /// 作为前缀 / 头表的 allocator，生命周期跟随客户端；需要一份拥有所有权的句柄时
    /// 由调用者自行 `clone()`（只增加引用计数，不申请 Page）。
    pub fn bump(&self) -> &B {
        &self.bump_
    }

    /// 统一入口：显式方法 + 位置。
    pub fn request<'a>(
        &'a self,
        method: AccessMethod,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        // builder / session 需要拥有自己的句柄，因此这里显式克隆一份；公开的
        // `bump()` 仍然只借出 `&B`。
        let alloc = self.bump_.clone();
        let prefix = mptp_wire::RequestPrefix::new_in(method, location, alloc.clone());
        RequestBuilder::new_(self, prefix, alloc)
    }

    /// `Head`：查看资源元信息；回复不应有体。
    pub fn head<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::Head, location)
    }

    /// `View`：查看资源内容；请求通常无体，回复通常有体。
    pub fn view<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::View, location)
    }

    /// `Post`：上传资源；请求通常有体。
    pub fn post<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::Post, location)
    }

    /// `Drop`：删除资源；请求与回复都不应有体。
    pub fn drop<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::Drop, location)
    }

    /// `Push`：向资源端推送流式数据；请求后缀流必需。
    pub fn push<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::Push, location)
    }

    /// `Pull`：从资源端拉取流式数据；回复后缀流由服务端写。
    pub fn pull<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::Pull, location)
    }

    /// `Call`：调用功能；请求 / 回复体通常都有，后缀流可选。
    ///
    /// 名字取 `invoke` 而不是 `call`，避免与 RPC 层 `TrRpcClientExt::call::<I>()` 的
    /// 固有方法同名——固有方法会遮蔽扩展 trait 方法，改名是唯一不破坏后者的办法。
    pub fn invoke<'a>(
        &'a self,
        location: &str,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        self.request(AccessMethod::Call, location)
    }

    /// escape hatch：完全自定义前缀（含头、方法、位置）。
    ///
    /// 前缀的 allocator 必须是本客户端 bump 的克隆（用 [`MptpClient::bump`] 得到）；
    /// 会话随后用同一片 arena 解码回复前缀，混用两个 arena 会让先 drop 的一方
    /// 释放另一方仍在引用的页。
    pub fn request_prefix<'a>(
        &'a self,
        prefix: mptp_wire::RequestPrefix<B>,
    ) -> RequestBuilder<'a, C, NilBody, NoSuffix, B> {
        let alloc = self.bump_.clone();
        RequestBuilder::new_(self, prefix, alloc)
    }

    /// 开一条通往**指定垛口**的子流并发出一条请求——ring 内存走配置声明的默认工厂。
    ///
    /// `alloc` 是**调用者（通常是 `RequestBuilder`）自己的** arena 句柄：前缀就是由它分配
    /// 的，写完前缀后同一个句柄交给返回的 [`MptpSession`](super::MptpSession)，用于解码
    /// 回复前缀。句柄随请求从 builder 流到 session；二者都 drop 后引用计数回到客户端持有
    /// 的那一份。
    ///
    /// 与 [`TrMptpClient::request_async`](abs_mptp::client::TrMptpClient::request_async) 的唯一差别是目标垛口由调用者当场给出。
    pub fn request_to_dock_async<'f, R>(
        &'f self,
        dock: Dock<C>,
        prefix: R,
        alloc: B,
    ) -> ClientRequestToDockAsync<'f, 'f, C, R, B>
    where
        C: 'f,
        R: TrRequestPrefix,
    {
        ClientRequestToDockAsync::new(self, dock, prefix, alloc)
    }

    /// 同 [`MptpClient::request_to_dock_async`](super::MptpClient::request_to_dock_async)，但本条子流的 ring 内存由**调用者当场交出的准备器**
    /// 生产，而不是走配置里声明的默认工厂。
    ///
    /// 这条路径不构造环境、也不碰工厂：内存的来源调用者自己最清楚。想「按本条子流的环境决定
    /// 内存来源」时用 [`MptpClient::request_to_dock_async`](super::MptpClient::request_to_dock_async)。
    pub fn request_to_dock_with_prep_async<'f, R, P, TyBuff>(
        &'f self,
        dock: Dock<C>,
        prefix: R,
        alloc: B,
        prepare: P,
    ) -> ClientRequestToDockWithPrepAsync<'f, 'f, C, R, P, TyBuff, B>
    where
        C: 'f,
        R: TrRequestPrefix,
        P: 'static + TrPrepareRing<TyBuff, u8>,
        TyBuff: 'static
            + Send + Sync
            + TrUnique<Item = [MaybeUninit<u8>]>
            + TrAllocBy<Alloc: AllocatorClone>,
    {
        ClientRequestToDockWithPrepAsync::new(self, dock, prefix, alloc, prepare)
    }
}

impl<C, A> TrMptpClient for MptpClient<C, A>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
{
    type Config = C;

    type Roundtrip<'f, R> = MptpSession<C, R, A>
    where
        R: 'f + TrRequestPrefix,
        Self: 'f;

    type Err = ClientError;

    type RequestAsync<'f, P> = SendClientRequestAsync<'f, 'f, C, P, A>
    where
        P: 'f + TrRequestPrefix,
        Self: 'f;

    /// 开一条通往**配置声明的缺省垛口**的子流并发出一条请求。
    fn request_roundtrip_async<'f, R>(
        &'f self,
        prefix: R,
    ) -> Self::RequestAsync<'f, R>
    where
        R: 'f + TrRequestPrefix,
    {
        SendClientRequestAsync::new(self, prefix)
    }
}

/// 建流的前两步：安排本端 dock、登记子流身份。
///
/// 返回 `(句柄, 本端实际 dock)`。dock 取**实际绑到的**那个：`bind_async` 传 `unspecified`
/// 时由连接安排，只有从 binding 才读得回来；默认路径要用它构造环境。
// `gen_may_cancel_future` 要求被包装的 `async fn` 显式声明所需生命周期，因此这里的 `'f`
// 虽然可以被编译器省略，也必须照写——这正是 clippy 提示需要豁免的原因。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(OpenChannelDock, pub(crate), new(pub(crate)))]
async fn open_channel_dock_async_<'f, C, A, K>(
    client: &'f MptpClient<C, A>,
    remote: Dock<C>,
    cancel: K,
) -> Result<(ChannelHandle<C>, Dock<C>), ClientError>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
    K: TrCancellationToken,
{
    let conn = client.conn_.deref();

    // 1. 由连接自行安排一个空闲的本端 dock（`Client` 不持有本端垛口）。
    let unspecified = <Dock<C> as TrDock>::unspecified();
    let mut binding = match conn
        .bind_async(unspecified)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(binding) => binding,
        Result::Err(err) => {
            return Result::Err(ClientError::Transport(TransportError::Bind {
                detail: err.to_string(),
            }));
        }
    };
    let actual_local_dock = binding.local_dock().clone();

    // 2. 登记子流身份。开场消息当前不由 MPTP 使用（`smux_v1` 的响应方读循环还没有把
    //    `OPEN` 载荷交给调用方），因此请求前缀只能等到裁决之后才进环。
    let open_message: &[u8] = &[];
    let handle = match binding
        .open_channel_async(remote, open_message)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(handle) => handle,
        Result::Err(err) => {
            return Result::Err(ClientError::Transport(TransportError::OpenChannel {
                detail: err.to_string(),
            }));
        }
    };

    Result::Ok((handle, actual_local_dock))
}

/// 建流的后两步：最终裁决（交出准备器）→ 写出请求前缀 → 包成 [`Session`]。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AcceptSend, pub(crate), new(pub(super)))]
async fn accept_send_async_<'h, C, R, P, B, A, K>(
    handle: &'h mut ChannelHandle<C>,
    req_prefix: R,
    alloc: A,
    prepare: P,
    cancel: K,
) -> Result<MptpSession<C, R, A>, ClientError>
where
    C: 'h + TrConfig<A>,
    R: 'h + TrRequestPrefix,
    A: 'h + TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'static + TrPrepareRing<B, u8>,
    B: 'static
        + Send + Sync
        + TrUnique<Item = [MaybeUninit<u8>]>
        + TrAllocBy<Alloc: AllocatorClone>,
    K: TrCancellationToken,
{
    // 欢迎信息当前不由 MPTP 使用：传一个空读源，smux 会编码成空 message（`0x0000`）。
    let welcome: &[u8] = &[];
    let (mut tx, rx) = match handle
        .accept_async(welcome, prepare)
        .may_cancel_with(cancel.child_token())
        .await
    {
        Result::Ok(halves) => halves,
        Result::Err(err) => {
            return Result::Err(ClientError::Transport(TransportError::Accept {
                detail: err.to_string(),
            }));
        }
    };
    // 前缀必须**一次写完**：顺序由 `messaging` 负责，调用者不背顺序。
    if let Result::Err(err) = tx
        .write_request_prefix_async(&req_prefix)
        .may_cancel_with(cancel.child_token())
        .await
    {
        return Result::Err(ClientError::Protocol(ProtocolError::RequestPrefixEncode(
            err,
        )));
    }
    MptpSession::new_(req_prefix, tx, rx, alloc)
}

/// 缺省路径的 step 函数：目标垛口取配置声明的默认服务垛口。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SendClientRequest, pub, new(pub(crate)))]
async fn client_request_async_<'f, C, P, A, K>(
    client: &'f MptpClient<C, A>,
    prefix: P,
    cancel: K,
) -> Result<MptpSession<C, P, A>, ClientError>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    K: TrCancellationToken,
{
    let dock = C::default_serving_dock();
    let alloc = client.bump_.clone();
    client_request_to_dock_async_(client, dock, prefix, alloc, cancel).await
}

/// 指定垛口路径的 step 函数：ring 内存由配置声明的默认工厂按环境生产。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ClientRequestToDock, pub, new(pub(crate)))]
async fn client_request_to_dock_async_<'f, C, P, A, K>(
    client: &'f MptpClient<C, A>,
    dock: Dock<C>,
    prefix: P,
    alloc: A,
    cancel: K,
) -> Result<MptpSession<C, P, A>, ClientError>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
    P: 'f + TrRequestPrefix,
    K: TrCancellationToken,
{
    let (mut handle, local_dock) = open_channel_dock_async_(
        client,
        dock.clone(),
        cancel.child_token(),
    ).await?;
    // 环境类型由本 crate 给出（不是使用者定义的），工厂只是它的读者；工厂实例短命
    // （每条子流一个），所以可以放心用 `&mut`。
    let ctx = ClientPrepCtx::new(&local_dock, &dock);
    let mut factory = config::DefaultPrepFactory::<C, A>::with_ctx(&ctx);
    let prepare = factory
        .get_prepared_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(|err| {
            ClientError::Transport(TransportError::RingPrepare {
                detail: err.to_string(),
            })
        })?;

    accept_send_async_(&mut handle, prefix, alloc, prepare, cancel.child_token()).await
}

/// 覆盖路径的 step 函数：ring 内存由调用者当场交出，因此这里不构造环境、也不碰工厂。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ClientRequestToDockWithPrep, pub, new(pub(crate)))]
async fn client_request_to_dock_with_prep_async_<'f, C, R, P, B, A, K>(
    client: &'f MptpClient<C, A>,
    dock: Dock<C>,
    prefix: R,
    alloc: A,
    prepare: P,
    cancel: K,
) -> Result<MptpSession<C, R, A>, ClientError>
where
    C: TrConfig<A>,
    A: TrBumpListAlloc + AllocatorClone + Send + Sync,
    R: 'f + TrRequestPrefix,
    P: 'static + TrPrepareRing<B, u8>,
    B: 'static
        + Send + Sync
        + TrUnique<Item = [MaybeUninit<u8>]>
        + TrAllocBy<Alloc: AllocatorClone>,
    K: TrCancellationToken,
{
    let (mut handle, _local_dock) = open_channel_dock_async_(
        client,
        dock,
        cancel.child_token(),
    ).await?;
    accept_send_async_(
        &mut handle,
        prefix,
        alloc,
        prepare,
        cancel.child_token(),
    ).await
}
