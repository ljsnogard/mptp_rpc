//! `mptp_cli` 在真实 compio TCP 连接上的端到端测试。
//!
//! 测试在进程内启动一个 `mptp_serving` + `rpc_core_v1` 测试服务器：处理 `Call /echo`，
//! 把 MessagePack 字符串请求解码后以纯文本回复。客户端一侧使用 `mptp_cli` 的公开目标/
//! 连接/请求 API，验证握手、请求发送、回复读取与报告内容。
//!
//! # `e2e_compio`: real-compio TCP end-to-end test for `mptp_cli`
//!
//! An in-process server handles `Call /echo` and replies with plain text. The client uses
//! `mptp_cli`'s public target/connection/request API to verify handshake, request sending,
//! response reading and report contents.

#![cfg(feature = "e2e")]
#![feature(allocator_ext)]
// 测试服务器保留作者 trait 的显式 `impl Future` 返回形状，和现有集成测试夹具一致。
#![allow(clippy::manual_async_fn)]

use std::{alloc::Global, future::Future, sync::Arc, time::Duration};

use buffex_compio_adapt::{BuffRead, BuffWrite, DefaultAllocConfig};
use compio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use mptp_cli::{
    cli::Method, connection::connect_target, protocol::RequestSpec, target::TargetSpec,
};
use mptp_serving::{
    AppServices, DefaultBump, Endpoint, MethodSet, MptpContext, RadixRouter, TrEndpointHandler,
    TrEndpointHandlerBumpExt,
};
use mptp_smux::{
    K_DEFAULT_SERVING_DOCK, ServeError,
    serving::MptpServlet,
    x_deps::{abs_buff::SliceBuffRead, abs_mptp::spec::Status, abs_smux::conn::TrConnection},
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

/// 把一段短文本编码成 MessagePack 字符串（长度 < 32）。
fn msgpack_string_(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    assert!(bytes.len() < 32usize, "测试只编码短字符串");
    let mut out = vec![0xA0u8 | bytes.len() as u8];
    out.extend_from_slice(bytes);
    out
}

/// 未匹配路径的兜底处理器：回 404 无体。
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

/// `Call /echo` 处理器：解码请求里的 MessagePack 字符串，回复 `echo:<text>` 纯文本。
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
            let text: String =
                rpc_core_v1::serving::decode_body_async(ctx.session_mut(), Global).await?;
            let reply = format!("echo:{text}");
            let bytes = reply.into_bytes();
            let mut reader = SliceBuffRead::new(&bytes[..]);
            ctx.response(Status::Ok)
                .sized_async(&mut reader, bytes.len())
                .await?;
            Ok(())
        }
    }
}

/// 构造带 `/echo` 端点的测试路由。
fn build_router_() -> SrvRouter {
    use mptp_serving::x_deps::bumplist_alloc::{BigPage, BumpListAlloc, PageSize, SegregatedFit};

    let bump = BumpListAlloc::with_policy::<BigPage<SegregatedFit>>(Global, PageSize::P2K)
        .expect("测试 bump 初始化");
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

/// 测试目标、手段与判断：真实 compio TCP 连接上跑完一次 `Call /echo` 往返。
/// Test target, means and verdict: run one `Call /echo` roundtrip over a real compio TCP
/// connection.
///
/// - 手段：监听本地 TCP，服务端完成 smux listen 握手并启动 `MptpServlet`；客户端用
///   `mptp_cli` 的 `TargetSpec` → `connect_target` → `send_request` 发送 MessagePack
///   字符串请求并读取回复。
/// - 判断：第一次定长请求与第二次分块请求都得到 200 OK，回复头包含 `Body_Size`，回复体
///   字节分别恰好是 `echo:hello` 与 `echo:world`（同时验证连接复用）。
///
/// - Means: listen on local TCP, complete the server smux listen handshake and start an
///   `MptpServlet`; the client uses `mptp_cli`'s public APIs to send a MessagePack string
///   and read the reply.
/// - Verdict: both the sized first request and the chunked second request return 200 OK
///   with a `Body_Size` header and body bytes `echo:hello` and `echo:world`, proving connection
///   reuse as well.
#[compio::test]
async fn tcp_call_echo_roundtrip_() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定测试 TCP 端口");
    let address = listener.local_addr().expect("取本地地址");

    let server = compio::runtime::spawn(async move {
        let (stream, _) = listener.accept().await.expect("接受客户端连接");
        stream.set_nodelay(true).expect("设置 TCP_NODELAY");
        let (read_half, write_half) = stream.into_split();
        let rx = BuffRead::<TcpStream>::try_new(read_half, 64usize * 1024usize, DefaultAllocConfig)
            .expect("服务端读环");
        let tx =
            BuffWrite::<TcpStream>::try_new(write_half, 64usize * 1024usize, DefaultAllocConfig)
                .expect("服务端写环");
        let delivery = HandshakeAgent::new(tx, rx)
            .listen_async(&BasicOpts::default(), AcceptAllEntries)
            .await
            .expect("服务端握手");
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
            .expect("服务端绑定默认服务垛口");
        let servlet = MptpServlet::<SrvCfg, SrvRouter>::new(build_router_());
        servlet.serve_listener_async(&mut binding, 16usize).await
    });

    let target = TargetSpec::Tcp {
        host: "127.0.0.1".to_string(),
        port: address.port(),
    };
    let connection = connect_target(&target)
        .await
        .expect("客户端连接与 smux 握手应成功");
    let request = RequestSpec {
        method: Method::Call,
        location: "/echo".to_string(),
        headers: Vec::new(),
        body: Some(msgpack_string_("hello")),
        chunked: false,
    };
    let response = connection
        .send_request(&request, Some(Duration::from_secs(5u64)))
        .await
        .expect("请求应成功完成");
    assert_eq!(response.status, 200u16);
    assert_eq!(response.status_text, "OK");
    assert!(
        response
            .headers
            .iter()
            .any(|header| header.key == "Body_Size"),
        "回复头应包含自动的 Body_Size"
    );
    assert_eq!(
        response.body.to_bytes().expect("回复体摘要应可还原"),
        b"echo:hello"
    );

    let chunked_request = RequestSpec {
        method: Method::Call,
        location: "/echo".to_string(),
        headers: Vec::new(),
        body: Some(msgpack_string_("world")),
        chunked: true,
    };
    let response = connection
        .send_request(&chunked_request, Some(Duration::from_secs(5u64)))
        .await
        .expect("分块请求应成功完成");
    assert_eq!(response.status, 200u16);
    assert_eq!(
        response.body.to_bytes().expect("分块回复体摘要应可还原"),
        b"echo:world"
    );

    let _ = server.cancel().await;
}

/// 测试目标、手段与判断：经 UDS 目标建立 compio 流并完成 smux 握手。
/// Test target, means and verdict: connect over a UDS target and complete the smux
/// handshake.
///
/// - 手段：在唯一临时路径绑定 `UnixListener`，服务端接受连接后完成 smux listen 握手并
///   保持连接；客户端调用 `mptp_cli` 的 `connect_target` 连接 `uds://` 目标。
/// - 判断：`connect_target` 返回 `Ok(Connection::Uds(_))`，说明 UDS 路径的 compio 流、
///   buffex 环与 smux invite 握手全部成立。
///
/// - Means: bind a `UnixListener` on a unique temporary path, complete the server smux listen
///   handshake and keep the connection alive; the client uses `connect_target` with `uds://`.
/// - Verdict: `connect_target` returns `Ok(Connection::Uds(_))`, proving the UDS compio
///   stream, buffex rings and smux invite handshake all work.
#[compio::test]
async fn uds_connect_and_handshake_() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("系统时间应晚于 UNIX_EPOCH")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "mptp_cli_uds_{}_{}.sock",
        std::process::id(),
        unique
    ));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).await.expect("绑定测试 UDS");

    type UdsSrvConn = MuxConnection<
        DefaultConnCfg<
            BuffWrite<UnixStream>,
            BuffRead<UnixStream>,
            NoMetrics,
            DefaultPolicy,
            abs_art_facade::Runtime,
        >,
    >;

    let server = compio::runtime::spawn(async move {
        let (stream, _) = listener.accept().await.expect("接受 UDS 客户端");
        let (read_half, write_half) = stream.into_split();
        let rx =
            BuffRead::<UnixStream>::try_new(read_half, 64usize * 1024usize, DefaultAllocConfig)
                .expect("UDS 服务端读环");
        let tx =
            BuffWrite::<UnixStream>::try_new(write_half, 64usize * 1024usize, DefaultAllocConfig)
                .expect("UDS 服务端写环");
        let delivery = HandshakeAgent::new(tx, rx)
            .listen_async(&BasicOpts::default(), AcceptAllEntries)
            .await
            .expect("UDS 服务端握手");
        let runtime = abs_art_facade::default_rt_();
        let (delivery, cfg) = DefaultConnCfg::<
            BuffWrite<UnixStream>,
            BuffRead<UnixStream>,
            NoMetrics,
            DefaultPolicy,
            abs_art_facade::Runtime,
        >::new_with_rt(delivery, DefaultPolicy, runtime);
        let _connection: UdsSrvConn = MuxConnection::new(delivery, cfg);
        compio::time::sleep(Duration::from_secs(10u64)).await;
    });

    let target = TargetSpec::Uds { path: path.clone() };
    let connection = connect_target(&target)
        .await
        .expect("UDS 目标应能完成 smux 握手");
    assert!(
        matches!(connection, mptp_cli::connection::Connection::Uds(_)),
        "UDS 目标应返回 Uds 连接分支"
    );
    drop(connection);
    let _ = server.cancel().await;
    let _ = std::fs::remove_file(&path);
}
