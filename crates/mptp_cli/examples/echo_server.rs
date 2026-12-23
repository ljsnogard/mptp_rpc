//! 供手工试用 `mptp_cli` 的最小 MPTP echo 服务器。
//!
//! 监听一个 TCP 地址，接受 smux 连接；`Call /echo` 把请求体原始字节原样作为回复体写回，
//! 其他路径回 `404`。该示例只用于本地联调，不做认证、限流或错误恢复。
//!
//! # A minimal MPTP echo server for trying `mptp_cli`
//!
//! `Call /echo` echoes the raw request body; every other path returns `404`. This example
//! is for local experimentation only.

#![feature(allocator_ext)]
// handler 保留作者 trait 的显式 `impl Future` 返回形状。
#![allow(clippy::manual_async_fn)]

use std::{alloc::Global, future::Future, sync::Arc};

use buffex_compio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use compio::net::{TcpListener, TcpStream};
use mptp_serving::{
    AppServices, DefaultBump, Endpoint, MethodSet, MptpContext, RadixRouter, TrEndpointHandler,
    TrEndpointHandlerBumpExt,
};
use mptp_smux::{
    K_DEFAULT_SERVING_DOCK, ServeError,
    serving::MptpServlet,
    x_deps::{
        abs_buff::{
            Demand, SliceBuffRead, TrBuffRead,
            buffer::{TrConsumerState, TrSegmRef},
            error::{ReadErrTag, TrTaggedError},
        },
        abs_mptp::{messaging::content::TrMptpContRecv, spec::Status},
        abs_smux::conn::TrConnection,
    },
};
use smux_core::{
    connection::{DefaultConnCfg, Dock, MuxConnection},
    flow_ctrl::DefaultPolicy,
    handshake::{
        agent::{AcceptAllEntries, HandshakeAgent},
        opts::BasicOpts,
    },
    metrics::NoMetrics,
    x_deps::abs_art_facade,
};

/// 服务端读半边类型。
type SrvRx = BuffRead<TcpStream>;
/// 服务端写半边类型。
type SrvTx = BuffWrite<TcpStream>;
/// 服务端 smux 连接类型。
type SrvConn =
    MuxConnection<DefaultConnCfg<SrvTx, SrvRx, NoMetrics, DefaultPolicy, abs_art_facade::Runtime>>;
/// 服务端 RPC 配置。
type SrvCfg = rpc_core_v1::ServingConfig<SrvConn>;
/// 服务端路由。
type SrvRouter = RadixRouter<SrvCfg>;

/// 未匹配路径：回 404 无体。
struct NotFoundHandler_;

impl TrEndpointHandler<SrvCfg> for NotFoundHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            ctx.response(Status::NotFound).no_body_async().await?;
            Ok(())
        }
    }
}

/// `Call /echo`：原样回显请求体字节。
struct EchoHandler_;

impl TrEndpointHandler<SrvCfg> for EchoHandler_ {
    fn handle<'f, 'x>(
        &'x self,
        ctx: &'x mut MptpContext<'f, SrvCfg>,
    ) -> impl Future<Output = Result<(), ServeError>> + 'x
    where
        'f: 'x,
    {
        async move {
            let body = read_request_body_(ctx).await?;
            let mut reader = SliceBuffRead::new(&body[..]);
            ctx.response(Status::Ok)
                .sized_async(&mut reader, body.len())
                .await?;
            Ok(())
        }
    }
}

/// 读到请求体结束为止。
async fn read_request_body_(ctx: &mut MptpContext<'_, SrvCfg>) -> Result<Vec<u8>, ServeError> {
    let body = ctx.req_body_async().await?;
    match body.try_into_limited() {
        Ok(limited) => read_buff_all_(limited).await,
        Err(chunked) => read_buff_all_(chunked).await,
    }
}

/// 从通用读口消费到 `Closing`。
async fn read_buff_all_<R>(mut reader: R) -> Result<Vec<u8>, ServeError>
where
    R: TrBuffRead<u8> + TrConsumerState,
{
    let mut out = Vec::new();
    loop {
        let demand = Demand::at_least(1usize);
        let mut outcome = reader.read_async(&demand).await;
        if let Some(segm) = outcome.as_mut().pick_left() {
            loop {
                let Some(child) = segm.first_segm_ref() else {
                    break;
                };
                let manual = child.into_manual_commit();
                out.extend_from_slice(&manual[..]);
                let len = manual.len();
                let _ = manual.commit(len);
            }
        } else if let Some(err) = outcome.pick_right() {
            if err.err_tag() == ReadErrTag::Closing {
                return Ok(out);
            }
            return Err(ServeError::Target {
                detail: err.to_string(),
            });
        } else {
            return Err(ServeError::Target {
                detail: "读请求体：既没有数据也没有错误".to_string(),
            });
        }
    }
}

/// 构造带 `echo` 端点的路由。
fn build_router_() -> SrvRouter {
    use mptp_serving::x_deps::bumplist_alloc::{BigPage, BumpListAlloc, PageSize, SegregatedFit};

    let bump = BumpListAlloc::with_policy::<BigPage<SegregatedFit>>(Global, PageSize::P2K)
        .expect("示例 bump 初始化");
    let root: Arc<dyn TrEndpointHandlerBumpExt<SrvCfg>, DefaultBump> =
        Arc::new_in(NotFoundHandler_, bump.clone());
    let app_services = Arc::new_in(AppServices::new_in(bump.clone()), bump.clone());
    let connection_services = AppServices::new_connection_in(&app_services, bump.clone());
    let router = RadixRouter::<SrvCfg>::new_in(root, connection_services, bump.clone());
    router
        .bind_endpoint(Endpoint::new(
            "echo",
            MethodSet::CALL,
            Arc::new_in(EchoHandler_, bump.clone()),
        ))
        .expect("绑定 /echo 端点")
}

/// 在一条已接受的 TCP 流上完成 smux 握手并持续服务。
async fn serve_connection_(stream: TcpStream) -> Result<(), String> {
    let (read_half, write_half) = stream.into_split();
    let rx = BuffRead::<TcpStream>::try_new(read_half, 64usize * 1024usize, DefaultAllocConfig)
        .map_err(|error| error.to_string())?;
    let tx = BuffWrite::<TcpStream>::try_new(write_half, 64usize * 1024usize, DefaultAllocConfig)
        .map_err(|error| error.to_string())?;
    let delivery = HandshakeAgent::new(tx, rx)
        .listen_async(&BasicOpts::default(), AcceptAllEntries)
        .await
        .map_err(|error| error.to_string())?;
    let runtime = abs_art_facade::default_rt_();
    let (delivery, cfg) = DefaultConnCfg::<
        SrvTx,
        SrvRx,
        NoMetrics,
        DefaultPolicy,
        abs_art_facade::Runtime,
    >::new_with_rt(delivery, DefaultPolicy, runtime);
    let connection = MuxConnection::new(delivery, cfg);
    let mut binding = connection
        .bind_async(Dock::new(u32::from(K_DEFAULT_SERVING_DOCK)))
        .await
        .map_err(|error| error.to_string())?;
    let servlet = MptpServlet::<SrvCfg, SrvRouter>::new(build_router_());
    servlet
        .serve_listener_async(&mut binding, 16usize)
        .await
        .map_err(|error| error.to_string())
}

/// 启动示例服务器；参数可选，缺省 `127.0.0.1:9000`。
#[compio::main]
async fn main() {
    let address = std::env::args()
        .nth(1usize)
        .unwrap_or_else(|| "127.0.0.1:9000".to_string());
    let listener = TcpListener::bind(&address)
        .await
        .expect("绑定示例 echo 服务器地址");
    let local = listener.local_addr().expect("取本地监听地址");
    println!("mptp_cli echo server listening on tcp://{local}");
    loop {
        let (stream, peer) = listener.accept().await.expect("接受客户端连接");
        let _ = stream.set_nodelay(true);
        println!("accepted connection from {peer}");
        compio::runtime::spawn(async move {
            if let Err(error) = serve_connection_(stream).await {
                eprintln!("connection {peer} ended: {error}");
            }
        })
        .detach();
    }
}
