# mptp_rpc 的配方。
#
# 默认（`just`）就是跑完所有配方：`just test`。
# 超时纪律：单元测试 60 秒；真实 socket / UDS 端到端 120 秒。
set shell := ["bash", "-uc"]

repo := justfile_directory()
offline := env('MPTP_CARGO_OFFLINE', '')
# 同一个开关也导出给后续工具：它会把值原样转给 cargo。
export MPTP_CARGO_OFFLINE := offline

# 默认：跑完所有配方
default: test

# 跑完所有配方：单元测试 → 协议层文档测试 → 静态检查 → 真实连接端到端 → CLI 端到端
test: unit abs-mptp clippy e2e cli

# 单元测试 + doctest（60 秒上限）
unit:
    timeout 60 cargo test --manifest-path {{repo}}/Cargo.toml {{offline}} --workspace

# `abs_mptp` 的协议层文档测试（原独立的 `abs_mptp-tests` 测试仓已移除）。
abs-mptp:
    timeout 120 cargo test --manifest-path {{repo}}/Cargo.toml {{offline}} -p abs_mptp --doc

# 静态检查
clippy:
    cargo clippy --manifest-path {{repo}}/Cargo.toml {{offline}} --workspace --all-targets

# 真实连接端到端：客户端策略 ↔ 服务端认证 / Cookie（tokio TCP + smux）。
# 该测试使用 tokio 夹具，rpc_core_v1 缺省后端已改为 compio，需显式启用 rt-tokio。
e2e:
    timeout 120 cargo test --manifest-path {{repo}}/Cargo.toml {{offline}} -p rpc_core_v1 --features rt-tokio --test policy_e2e

# `mptp_cli` 的 compio 真实连接 e2e（TCP 请求/回复、连接复用、UDS 握手）。
cli:
    timeout 120 cargo test --manifest-path {{repo}}/Cargo.toml {{offline}} -p mptp_cli --features e2e

# 兼容旧名字：此前指向 mptp_smux 场景 demo；现指向真实连接端到端测试。
e2e-smux: e2e

# `just test` 的别名
all: test
