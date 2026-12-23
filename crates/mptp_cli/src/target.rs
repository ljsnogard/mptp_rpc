//! 目标地址语法与解析。
//!
//! 支持三种目标地址：
//!
//! - `tcp://host:port`：直接连到 MPTP 服务器（TCP）；
//! - `uds:///path/to.sock`（`unix://` 同义）：通过 UNIX domain socket 连接；
//! - `socks5://[user:pass@]proxy_host:proxy_port/target_host:target_port`：经 SOCKS5
//!   代理连到目标服务器，用户名/密码与目标主机/端口都可在 URI 内指定。
//!
//! IPv6 字面量需要方括号，例如 `tcp://[::1]:9000`。
//!
//! # `target`: target address syntax and parsing
//!
//! Three target forms are supported: TCP, UNIX domain socket, and SOCKS5 proxy plus
//! destination. IPv6 literals use brackets.

use std::path::PathBuf;

use crate::error::CliError;

/// 解析后的目标地址。
///
/// # Examples
///
/// ```
/// use mptp_cli::target::TargetSpec;
///
/// let target = TargetSpec::parse("tcp://127.0.0.1:9000").expect("合法 TCP 地址");
/// assert_eq!(target.display(), "tcp://127.0.0.1:9000");
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TargetSpec {
    /// 直连 TCP 服务器。
    Tcp {
        /// 主机名或 IP 字面量（IPv6 不含方括号，展示/连接时再加）。
        host: String,
        /// TCP 端口。
        port: u16,
    },
    /// 通过 UNIX domain socket 连接。
    Uds {
        /// socket 文件路径。
        path: PathBuf,
    },
    /// 经 SOCKS5 代理连接目标服务器。
    Socks5 {
        /// 代理主机名或 IP。
        proxy_host: String,
        /// 代理端口。
        proxy_port: u16,
        /// 可选的用户名。
        username: Option<String>,
        /// 可选的密码（与用户名成对出现）。
        password: Option<String>,
        /// 目标主机名或 IP。
        dest_host: String,
        /// 目标端口。
        dest_port: u16,
    },
}

impl TargetSpec {
    /// 解析目标地址 URI。
    ///
    /// # Errors
    ///
    /// 不支持的 scheme、缺失主机/端口、端口越界或 SOCKS5 缺少目标路径时返回
    /// [`CliError::Target`]。
    ///
    /// Parse a target URI; unsupported schemes, missing host/port, out-of-range ports and
    /// SOCKS5 URIs without a destination return [`CliError::Target`].
    pub fn parse(uri: &str) -> Result<Self, CliError> {
        let uri = uri.trim();
        if let Some(rest) = uri.strip_prefix("tcp://") {
            let (host, port) = parse_host_port_(rest)?;
            return Ok(TargetSpec::Tcp { host, port });
        }
        if let Some(rest) = uri
            .strip_prefix("uds://")
            .or_else(|| uri.strip_prefix("unix://"))
        {
            if rest.is_empty() {
                return Err(CliError::Target("uds 地址缺少 socket 路径".to_string()));
            }
            return Ok(TargetSpec::Uds {
                path: PathBuf::from(rest),
            });
        }
        if let Some(rest) = uri.strip_prefix("socks5://") {
            return parse_socks5_(rest);
        }
        Err(CliError::Target(format!(
            "不支持的地址类型（需要 tcp://、uds:// 或 socks5://）：{uri}"
        )))
    }

    /// 生成用于展示/报告的目标描述；SOCKS5 凭据不进入展示文本。
    ///
    /// Render the target for display/reports. SOCKS5 credentials are omitted.
    pub fn display(&self) -> String {
        match self {
            TargetSpec::Tcp { host, port } => {
                format!("tcp://{}", format_host_port_(host, *port))
            }
            TargetSpec::Uds { path } => format!("uds://{}", path.display()),
            TargetSpec::Socks5 {
                proxy_host,
                proxy_port,
                dest_host,
                dest_port,
                ..
            } => format!(
                "socks5://{}/{}",
                format_host_port_(proxy_host, *proxy_port),
                format_host_port_(dest_host, *dest_port)
            ),
        }
    }
}

/// 解析 `socks5://` 之后的 `[userinfo@]proxy_host:port/target_host:port`。
///
/// Parse the part after `socks5://`.
fn parse_socks5_(rest: &str) -> Result<TargetSpec, CliError> {
    let (authority, target) = rest.split_once('/').ok_or_else(|| {
        CliError::Target("socks5 地址需要 /target_host:target_port 目标路径".to_string())
    })?;
    if target.is_empty() {
        return Err(CliError::Target(
            "socks5 目标路径为空，需要 target_host:target_port".to_string(),
        ));
    }
    let (userinfo, authority) = match authority.rsplit_once('@') {
        Some((userinfo, authority)) => (Some(userinfo), authority),
        None => (None, authority),
    };
    let (proxy_host, proxy_port) = parse_host_port_(authority)?;
    let (username, password) = match userinfo {
        Some(userinfo) => {
            let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
            (
                Some(percent_decode_(user)?),
                Some(percent_decode_(password)?),
            )
        }
        None => (None, None),
    };
    let (dest_host, dest_port) = parse_host_port_(target)?;
    Ok(TargetSpec::Socks5 {
        proxy_host,
        proxy_port,
        username,
        password,
        dest_host,
        dest_port,
    })
}

/// 解析 `host:port`；IPv6 字面量必须写成 `[addr]:port`。
///
/// Parse `host:port`; IPv6 literals must use brackets.
fn parse_host_port_(text: &str) -> Result<(String, u16), CliError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(CliError::Target("地址缺少 host:port".to_string()));
    }
    if let Some(rest) = text.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| CliError::Target(format!("IPv6 地址缺少 ']'：{text}")))?;
        let port_text = after
            .strip_prefix(':')
            .ok_or_else(|| CliError::Target(format!("地址缺少端口：{text}")))?;
        let port = port_text
            .parse::<u16>()
            .map_err(|_| CliError::Target(format!("端口不是 0..=65535：{text}")))?;
        if host.is_empty() {
            return Err(CliError::Target(format!("地址缺少主机：{text}")));
        }
        return Ok((host.to_string(), port));
    }
    let (host, port_text) = text
        .rsplit_once(':')
        .ok_or_else(|| CliError::Target(format!("地址缺少端口：{text}")))?;
    if host.contains(':') {
        return Err(CliError::Target(format!(
            "IPv6 地址必须用方括号包裹：{text}"
        )));
    }
    if host.is_empty() {
        return Err(CliError::Target(format!("地址缺少主机：{text}")));
    }
    let port = port_text
        .parse::<u16>()
        .map_err(|_| CliError::Target(format!("端口不是 0..=65535：{text}")))?;
    Ok((host.to_string(), port))
}

/// 把主机与端口格式化为连接字符串；IPv6 自动加方括号。
///
/// Format host and port for connecting; IPv6 literals are bracketed.
pub(crate) fn format_host_port_(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// 解析 URI 中的百分号编码。
///
/// Decode percent-encoding in a URI component.
fn percent_decode_(text: &str) -> Result<String, CliError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2usize >= bytes.len() {
                return Err(CliError::Target(format!("百分号编码不完整：{text}")));
            }
            let high = hex_digit_(bytes[index + 1usize])
                .ok_or_else(|| CliError::Target(format!("百分号编码非法：{text}")))?;
            let low = hex_digit_(bytes[index + 2usize])
                .ok_or_else(|| CliError::Target(format!("百分号编码非法：{text}")))?;
            out.push((high << 4) | low);
            index += 3usize;
        } else {
            out.push(bytes[index]);
            index += 1usize;
        }
    }
    String::from_utf8(out)
        .map_err(|_| CliError::Target(format!("百分号解码不是合法 UTF-8：{text}")))
}

/// 十六进制字符转数值。
///
/// Convert one hex digit to its value.
fn hex_digit_(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10u8),
        b'A'..=b'F' => Some(byte - b'A' + 10u8),
        _ => None,
    }
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试 tcp、uds 与 socks5 目标 URI 的解析。
    /// Test parsing of tcp, uds and socks5 target URIs.
    ///
    /// - 手段：分别解析三种合法 URI（含 SOCKS5 用户名/密码与 IPv6）。
    /// - 判断：得到对应枚举变体、主机端口与凭据字段；展示文本隐藏凭据。
    ///
    /// - Means: parse all three URI forms, including SOCKS5 credentials and IPv6.
    /// - Verdict: expected variants and fields are produced; display text omits credentials.
    #[test]
    fn parse_targets_() {
        assert_eq!(
            TargetSpec::parse("tcp://127.0.0.1:9000").unwrap(),
            TargetSpec::Tcp {
                host: "127.0.0.1".to_string(),
                port: 9000,
            }
        );
        assert_eq!(
            TargetSpec::parse("tcp://[::1]:9001").unwrap(),
            TargetSpec::Tcp {
                host: "::1".to_string(),
                port: 9001,
            }
        );
        assert_eq!(
            TargetSpec::parse("uds:///tmp/mptp.sock").unwrap(),
            TargetSpec::Uds {
                path: PathBuf::from("/tmp/mptp.sock"),
            }
        );
        let socks = TargetSpec::parse("socks5://alice:p%40ss@127.0.0.1:1080/example.com:80")
            .expect("合法 socks5 地址");
        assert_eq!(
            socks,
            TargetSpec::Socks5 {
                proxy_host: "127.0.0.1".to_string(),
                proxy_port: 1080,
                username: Some("alice".to_string()),
                password: Some("p@ss".to_string()),
                dest_host: "example.com".to_string(),
                dest_port: 80,
            }
        );
        assert_eq!(socks.display(), "socks5://127.0.0.1:1080/example.com:80");
        assert_eq!(
            TargetSpec::parse("tcp://[::1]:9000").unwrap().display(),
            "tcp://[::1]:9000"
        );
    }

    /// 测试非法目标 URI 的拒绝路径。
    /// Test rejection of malformed target URIs.
    ///
    /// - 手段：构造未知 scheme、缺端口、未加方括号的 IPv6、缺目标的 socks5 地址。
    /// - 判断：均返回 `Target` 错误而不是 panic。
    ///
    /// - Means: feed unknown schemes, missing ports, unbracketed IPv6 and socks5 without
    ///   a destination.
    /// - Verdict: all return `Target` errors instead of panicking.
    #[test]
    fn reject_bad_targets_() {
        for uri in [
            "http://127.0.0.1:80",
            "tcp://127.0.0.1",
            "tcp://::1:9000",
            "uds://",
            "socks5://127.0.0.1:1080",
            "socks5://127.0.0.1:1080/",
            "socks5://user%zz@127.0.0.1:1080/host:1",
        ] {
            assert!(
                matches!(TargetSpec::parse(uri), Err(CliError::Target(_))),
                "应当拒绝：{uri}"
            );
        }
    }
}
