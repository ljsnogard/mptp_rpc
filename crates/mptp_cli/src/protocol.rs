//! MPTP 通用请求的构造、发送与往返报告。
//!
//! 请求层直接复用 `mptp_client` 的标准 `TrMptpClientBumpExt` 方法糖；本模块只负责把
//! 命令行/表单数据映射为头与体，并把回复前缀、头与字节体收敛成可用 denco 编码的报告。
//!
//! # `protocol`: generic MPTP request sending and roundtrip reports
//!
//! Requests reuse the standard `mptp_client` builder. This module maps form/CLI data to
//! headers and bodies and turns response prefixes, headers and raw body bytes into a
//! report encoded by denco.

use std::{borrow::Borrow, time::Duration};

use denco_derive::{Decode, Encode};
use mptp_client::{PluggableMptpClient, TrMptpClientBumpExt, TrMptpPluginsManager};
use mptp_smux::{
    DefaultBump, HeaderKey, HeaderVal, Headers, U16OrStr,
    client::MptpClient,
    x_deps::{
        abs_buff::{
            Demand, SliceBuffRead, TrBuffRead,
            buffer::{TrConsumerState, TrSegmRef},
            error::{ReadErrTag, TrTaggedError},
        },
        abs_mm::CoreAlloc,
        abs_mptp::{
            messaging::content::TrMptpContRecv,
            spec::{StdHeaderKey, StdHeaderVal},
        },
        mm_ptr::Shared,
    },
};

use crate::{cli::Method, connection::CliConnection, error::CliError, header_names};

/// 请求头键的命令行形态。
///
/// A request header key as written on the command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeaderKeySpec {
    /// 文本键（自定义头）。
    Text(String),
    /// 数值键（协议标准头或用户自定义数值）。
    Num(u16),
}

/// 请求头值的命令行形态。
///
/// A request header value as written on the command line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeaderValueSpec {
    /// 文本值，线上以 `abs_mptp::spec::HeaderValueRef::Text` 编码。
    Text(String),
    /// 数值值，线上以 u16 整数发送。
    Num(u16),
}

/// 一条用户请求头。
///
/// # 语法
///
/// - `KEY`：标准头名（如 `Body_Size`、`x-custom`）、`0x` 十六进制数值或 `#` 十进制数值；
/// - `VALUE`：普通文本，或 `num:12` / `num:0x20` 形式的数值。
///
/// # Examples
///
/// ```
/// use mptp_cli::protocol::{HeaderKeySpec, HeaderValueSpec, RequestHeader};
///
/// let header = RequestHeader::parse("Body_Size: num: 12").expect("合法头");
/// assert_eq!(header.key, HeaderKeySpec::Num(0xA1));
/// assert_eq!(header.value, HeaderValueSpec::Num(12));
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestHeader {
    /// 头键。
    pub key: HeaderKeySpec,
    /// 头值。
    pub value: HeaderValueSpec,
}

impl RequestHeader {
    /// 解析一行 `KEY: VALUE`。
    ///
    /// Parse one `KEY: VALUE` line.
    pub fn parse(line: &str) -> Result<Self, CliError> {
        let (key_part, value_part) = line
            .split_once(':')
            .ok_or_else(|| CliError::Usage(format!("请求头缺少 ':'：{line}")))?;
        let key_part = key_part.trim();
        if key_part.is_empty() {
            return Err(CliError::Usage(format!("请求头键为空：{line}")));
        }
        let key = parse_key_(key_part)?;
        let value = parse_value_(value_part.trim())?;
        Ok(RequestHeader { key, value })
    }

    /// 生成展示用头报告。
    ///
    /// Build a display-oriented header report.
    pub fn to_report(&self) -> HeaderReport {
        let (key, key_kind) = match &self.key {
            HeaderKeySpec::Text(text) => (text.clone(), "text".to_string()),
            HeaderKeySpec::Num(code) => (header_names::display_code_(*code), "num".to_string()),
        };
        let (value, value_kind) = match &self.value {
            HeaderValueSpec::Text(text) => (text.clone(), "text".to_string()),
            HeaderValueSpec::Num(num) => (num.to_string(), "num".to_string()),
        };
        HeaderReport {
            key,
            value,
            key_kind,
            value_kind,
        }
    }
}

/// 尝试解析 u16 字面量：十进制或 `0x` 十六进制。
///
/// Try to parse a u16 literal in decimal or `0x` hexadecimal form.
fn parse_u16_(text: &str) -> Option<u16> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u16::from_str_radix(hex, 16).ok(),
        None => text.parse::<u16>().ok(),
    }
}

/// 解析请求头键。
///
/// Parse a request header key.
fn parse_key_(text: &str) -> Result<HeaderKeySpec, CliError> {
    if let Some(code) = header_names::code_of_(text) {
        return Ok(HeaderKeySpec::Num(code));
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        let code = u16::from_str_radix(hex, 16)
            .map_err(|_| CliError::Usage(format!("无效的十六进制头键：{text}")))?;
        return Ok(HeaderKeySpec::Num(code));
    }
    if let Some(decimal) = text.strip_prefix('#') {
        let code = decimal
            .parse::<u16>()
            .map_err(|_| CliError::Usage(format!("无效的十进制头键：{text}")))?;
        return Ok(HeaderKeySpec::Num(code));
    }
    Ok(HeaderKeySpec::Text(text.to_string()))
}

/// 解析请求头值。
///
/// Parse a request header value.
fn parse_value_(text: &str) -> Result<HeaderValueSpec, CliError> {
    if let Some(rest) = text.strip_prefix("num:") {
        let num =
            parse_u16_(rest).ok_or_else(|| CliError::Usage(format!("无效的数值头值：{text}")))?;
        return Ok(HeaderValueSpec::Num(num));
    }
    Ok(HeaderValueSpec::Text(text.to_string()))
}

/// 一条完整的 MPTP 通用请求。
///
/// # Examples
///
/// ```
/// use mptp_cli::cli::Method;
/// use mptp_cli::protocol::RequestSpec;
///
/// let request = RequestSpec {
///     method: Method::Call,
///     location: "/echo".to_string(),
///     headers: Vec::new(),
///     body: Some(b"hello".to_vec()),
///     chunked: false,
/// };
/// request.validate().expect("请求合法");
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestSpec {
    /// 访问方法。
    pub method: Method,
    /// 资源位置（应带前导 `/` 的规范路径，由服务端负责规范化）。
    pub location: String,
    /// 用户请求头。
    pub headers: Vec<RequestHeader>,
    /// 请求体原始字节；`Some(empty)` 等价于没有请求体。
    pub body: Option<Vec<u8>>,
    /// 是否强制使用分块传输。
    pub chunked: bool,
}

impl RequestSpec {
    /// 返回实际会发送的非空请求体。
    ///
    /// Return the non-empty request body that will actually be sent.
    pub fn effective_body(&self) -> Option<&[u8]> {
        self.body.as_deref().filter(|bytes| !bytes.is_empty())
    }

    /// 校验请求的本地一致性。
    ///
    /// # Errors
    ///
    /// location 为空，或声明分块却没有请求体时返回 [`CliError::Usage`]。
    ///
    /// Validate local consistency; returns [`CliError::Usage`] for an empty location or
    /// chunked transfer without a body.
    pub fn validate(&self) -> Result<(), CliError> {
        if self.location.is_empty() {
            return Err(CliError::Usage("location 不能为空".to_string()));
        }
        if self.chunked && self.effective_body().is_none() {
            return Err(CliError::Usage("--chunked 需要非空请求体".to_string()));
        }
        Ok(())
    }

    /// 构造请求侧报告，包含自动体头。
    ///
    /// Build the request report, including the automatic body headers.
    pub fn to_report(&self) -> RequestReport {
        let body_bytes = self.effective_body().unwrap_or(&[]);
        let actual_chunked = self.chunked || body_bytes.len() > usize::from(u16::MAX);
        let mut headers: Vec<HeaderReport> =
            self.headers.iter().map(RequestHeader::to_report).collect();
        if !body_bytes.is_empty() {
            if actual_chunked {
                headers.push(HeaderReport {
                    key: "Body_Transfer".to_string(),
                    value: "0x20".to_string(),
                    key_kind: "num".to_string(),
                    value_kind: "num".to_string(),
                });
            } else {
                headers.push(HeaderReport {
                    key: "Body_Size".to_string(),
                    value: body_bytes.len().to_string(),
                    key_kind: "num".to_string(),
                    value_kind: "num".to_string(),
                });
            }
        }
        RequestReport {
            method: self.method.as_str().to_string(),
            location: self.location.clone(),
            headers,
            body: BodyReport::from_bytes(body_bytes),
            chunked: actual_chunked,
        }
    }
}

/// 可用 denco 编码/解码的报文头条目。
///
/// A header entry encodable and decodable with denco.
#[derive(Clone, Debug, Decode, Encode, Eq, PartialEq)]
pub struct HeaderReport {
    /// 展示用键名：标准头名字、文本键或 `0xNNNN`。
    pub key: String,
    /// 展示用值文本。
    pub value: String,
    /// 键形态：`text` 或 `num`。
    pub key_kind: String,
    /// 值形态：`text`、`num` 或 `obj`。
    pub value_kind: String,
}

/// 请求体/回复体的 denco 可编码摘要。
///
/// 合法 UTF-8 时用 `utf8` 保存文本，否则用 `hex` 保存十六进制；原始字节可由
/// [`BodyReport::to_bytes`] 还原。
///
/// # Examples
///
/// ```
/// use mptp_cli::protocol::BodyReport;
///
/// let report = BodyReport::from_bytes(b"hello");
/// assert_eq!(report.encoding, "utf8");
/// assert_eq!(report.to_bytes().unwrap(), b"hello");
/// ```
#[derive(Clone, Debug, Decode, Encode, Eq, PartialEq)]
pub struct BodyReport {
    /// 原始字节长度。
    pub len: u64,
    /// `utf8` 或 `hex`。
    pub encoding: String,
    /// 按 `encoding` 编码的文本。
    pub data: String,
}

impl BodyReport {
    /// 从原始字节构造摘要。
    ///
    /// Build a summary from raw bytes.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let len = bytes.len() as u64;
        match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => BodyReport {
                len,
                encoding: "utf8".to_string(),
                data: text.to_string(),
            },
            _ => BodyReport {
                len,
                encoding: "hex".to_string(),
                data: hex_encode_(bytes),
            },
        }
    }

    /// 还原原始字节。
    ///
    /// Restore the original bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, CliError> {
        match self.encoding.as_str() {
            "utf8" => Ok(self.data.as_bytes().to_vec()),
            "hex" => hex_decode_(&self.data)
                .ok_or_else(|| CliError::Protocol("回复体的十六进制摘要非法".to_string())),
            other => Err(CliError::Protocol(format!("未知的体编码：{other}"))),
        }
    }
}

/// 请求侧报告。
///
/// Request-side report.
#[derive(Clone, Debug, Decode, Encode, Eq, PartialEq)]
pub struct RequestReport {
    /// 小写方法名。
    pub method: String,
    /// 请求位置。
    pub location: String,
    /// 请求头（含自动体头）。
    pub headers: Vec<HeaderReport>,
    /// 请求体摘要。
    pub body: BodyReport,
    /// 是否实际按分块发送。
    pub chunked: bool,
}

/// 回复侧报告。
///
/// Response-side report.
#[derive(Clone, Debug, Decode, Encode, Eq, PartialEq)]
pub struct ResponseReport {
    /// 状态码数值。
    pub status: u16,
    /// 状态码英文短语（未知状态为空串）。
    pub status_text: String,
    /// 回复头。
    pub headers: Vec<HeaderReport>,
    /// 回复体摘要。
    pub body: BodyReport,
}

/// 一次完整往返的报告。
///
/// # Examples
///
/// ```
/// use mptp_cli::protocol::{BodyReport, RequestReport};
///
/// let report = RequestReport {
///     method: "call".to_string(),
///     location: "/echo".to_string(),
///     headers: Vec::new(),
///     body: BodyReport::from_bytes(b"hi"),
///     chunked: false,
/// };
/// assert_eq!(report.method, "call");
/// ```
#[derive(Clone, Debug, Decode, Encode, Eq, PartialEq)]
pub struct ExchangeReport {
    /// 目标 URI 的展示文本。
    pub target: String,
    /// 从发送到读完回复体的耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 请求侧数据。
    pub request: RequestReport,
    /// 回复侧数据；连接或发送失败时为 `None`。
    pub response: Option<ResponseReport>,
    /// 失败原因；成功时为 `None`。
    pub error: Option<String>,
}

/// 状态码到英文短语的映射，沿用 HTTP 风格约定。
///
/// Map a status code to its HTTP-style reason phrase.
pub fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// 发送一次通用 MPTP 请求并读完回复体（空插件组合）。
///
/// 该函数创建一次性的标准插件客户端（空插件组合），复用传入的共享连接。需要 Cookie /
/// 凭据 / 尝试策略插件时走 [`send_request_with_plugins`]。
///
/// # Errors
///
/// 请求前缀/体写入失败、服务端回复非法或读取回复体失败时返回协议或传输错误；设置了
/// `timeout` 且超时返回 [`CliError::Timeout`]。
///
/// Send one generic MPTP request and read its response body to completion with an empty
/// plugin set.
pub async fn send_request<Conn>(
    shared: Shared<Conn, CoreAlloc>,
    request: &RequestSpec,
    timeout: Option<Duration>,
) -> Result<ResponseReport, CliError>
where
    Conn: CliConnection,
{
    send_request_with_plugins(shared, mptp_client::MptpPlugins::empty(), request, timeout).await
}

/// 使用给定插件组合发送一次通用 MPTP 请求并读完回复体。
///
/// `mptp_cli` 的连接发送路径用它注入 Cookie、凭据与尝试策略插件；空插件组合即
/// [`send_request`] 的旧行为。请求前缀/体、回复前缀/体与报告构造逻辑共用一套。
///
/// # Errors
///
/// 与 [`send_request`] 相同，另包括插件观察回复或认证恢复时返回的错误。
///
/// Send one generic MPTP request with the given plugin manager. The CLI connection uses
/// this to inject cookie, credential and attempt-policy plugins.
pub(crate) async fn send_request_with_plugins<Conn, P>(
    shared: Shared<Conn, CoreAlloc>,
    plugins: P,
    request: &RequestSpec,
    timeout: Option<Duration>,
) -> Result<ResponseReport, CliError>
where
    Conn: CliConnection,
    P: TrMptpPluginsManager,
{
    request.validate()?;
    let body = request.effective_body();
    // 分块体源必须活过请求 future；它在 `body_chunked` 中被借用为与客户端同样的
    // 生命周期，因此声明在客户端之前，随整个发送流程共存。
    let mut chunk_source = body.map(SliceBuffRead::new);
    let low = MptpClient::<rpc_core_v1::ClientConfig<Conn>>::new(shared);
    let client: PluggableMptpClient<rpc_core_v1::ClientConfig<Conn>, P, DefaultBump> =
        PluggableMptpClient::new(low, plugins);
    let alloc = <PluggableMptpClient<rpc_core_v1::ClientConfig<Conn>, P, DefaultBump> as Borrow<
        DefaultBump,
    >>::borrow(&client)
    .clone();
    let mut builder = client.request(request.method.access_method(), &request.location);
    for header in &request.headers {
        builder = match (&header.key, &header.value) {
            (HeaderKeySpec::Text(key), HeaderValueSpec::Text(value)) => {
                builder.header_text_named(key, value)
            }
            (HeaderKeySpec::Num(key), HeaderValueSpec::Text(value)) => {
                // 数字键必须是 `abs_mptp` 唯一白名单里登记过的编码。
                let key = StdHeaderKey::try_from(*key)
                    .map_err(|_| CliError::Protocol(format!("未登记的数字头键：{key:#06x}")))?;
                builder.header(
                    HeaderKey::from(key),
                    HeaderVal::from_text(value, alloc.clone()),
                )
            }
            (HeaderKeySpec::Text(key), HeaderValueSpec::Num(value)) => {
                // 数字头值同样走 `abs_mptp` 的唯一白名单。
                let value = StdHeaderVal::try_from(*value)
                    .map_err(|_| CliError::Protocol(format!("未登记的数字头值：{value:#06x}")))?;
                builder.header(
                    HeaderKey::from_text(key, alloc.clone()),
                    HeaderVal::from_std_header_val(value),
                )
            }
            (HeaderKeySpec::Num(key), HeaderValueSpec::Num(value)) => {
                let key = StdHeaderKey::try_from(*key)
                    .map_err(|_| CliError::Protocol(format!("未登记的数字头键：{key:#06x}")))?;
                let value = StdHeaderVal::try_from(*value)
                    .map_err(|_| CliError::Protocol(format!("未登记的数字头值：{value:#06x}")))?;
                builder.header(HeaderKey::from(key), HeaderVal::from_std_header_val(value))
            }
        };
    }

    let flow = async {
        let mut response = match (body, request.chunked) {
            (Some(_), true) => {
                let source = chunk_source
                    .as_mut()
                    .ok_or_else(|| CliError::Protocol("分块请求缺少请求体源".to_string()))?;
                builder.body_chunked(source).send_async().await
            }
            (Some(bytes), false) => builder.body_bytes(bytes).send_async().await,
            (None, _) => builder.send_async().await,
        }
        .map_err(CliError::protocol)?;

        let status = response.status();
        let headers = header_reports_(response.headers());
        let body_read = response.body_async().await.map_err(CliError::protocol)?;
        let bytes = read_body_bytes_(body_read).await?;
        Ok(ResponseReport {
            status: status.inner(),
            status_text: status_text(status.inner()).to_string(),
            headers,
            body: BodyReport::from_bytes(&bytes),
        })
    };

    match timeout {
        Some(duration) => compio::time::timeout(duration, flow)
            .await
            .map_err(|_| CliError::timeout(duration))?,
        None => flow.await,
    }
}

/// 把响应头表转换为展示条目。
///
/// Convert the response header map into display entries.
fn header_reports_(headers: Option<&Headers<DefaultBump>>) -> Vec<HeaderReport> {
    let Some(headers) = headers else {
        return Vec::new();
    };
    headers
        .iter()
        .map(|(key, value)| {
            let (key_text, key_kind) = match key {
                U16OrStr::U16(code) => (
                    header_names::display_code_(u16::from(*code)),
                    "num".to_string(),
                ),
                U16OrStr::Str(text) => (text.as_str().to_string(), "text".to_string()),
            };
            let (value_text, value_kind) = if let Some(text) = value.as_text() {
                (text.to_string(), "text".to_string())
            } else if let Some(num) = value.as_num() {
                (num.to_string(), "num".to_string())
            } else if let Some(obj) = value.as_obj() {
                (
                    format!(
                        "type_id=0x{:08X}, len={}, data={}",
                        obj.type_id(),
                        obj.data().len(),
                        hex_encode_(obj.data())
                    ),
                    "obj".to_string(),
                )
            } else {
                (format!("{value:?}"), "obj".to_string())
            };
            HeaderReport {
                key: key_text,
                value: value_text,
                key_kind,
                value_kind,
            }
        })
        .collect()
}

/// 读取报文体视图的全部字节：定长与分块由前缀决定，这里统一消费到结束。
///
/// Read all bytes from a body view: the prefix already chose sized or chunked, so this
/// drains whichever reader is returned.
async fn read_body_bytes_<R>(body: R) -> Result<Vec<u8>, CliError>
where
    R: TrMptpContRecv,
{
    match body.try_into_limited() {
        Ok(limited) => read_buff_all_(limited).await,
        Err(chunked) => read_buff_all_(chunked).await,
    }
}

/// 从通用 `TrBuffRead` 消费到流结束（`Closing`）。
///
/// Drain a generic `TrBuffRead` until the closing tag is reported.
async fn read_buff_all_<R>(mut reader: R) -> Result<Vec<u8>, CliError>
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
            return Err(CliError::protocol(err));
        } else {
            return Err(CliError::protocol("读取回复体：既没有数据也没有错误"));
        }
    }
}

/// 十六进制编码。
///
/// Hex-encode bytes.
fn hex_encode_(bytes: &[u8]) -> String {
    const K_DIGITS_: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2usize);
    for byte in bytes {
        text.push(K_DIGITS_[usize::from(byte >> 4)] as char);
        text.push(K_DIGITS_[usize::from(byte & 0x0F)] as char);
    }
    text
}

/// 十六进制解码；非法字符或奇数长度返回 `None`。
///
/// Hex-decode; returns `None` for invalid characters or odd length.
fn hex_decode_(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2usize != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2usize);
    let mut index = 0usize;
    while index < bytes.len() {
        let high = hex_digit_(bytes[index])?;
        let low = hex_digit_(bytes[index + 1usize])?;
        out.push((high << 4) | low);
        index += 2usize;
    }
    Some(out)
}

/// 单个十六进制字符转数值。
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

    /// 测试请求头文本/数值键值与标准头名解析。
    /// Test text/numeric header keys and values plus standard name parsing.
    ///
    /// - 手段：解析标准头、十六进制键、十进制键、文本键与 `num:` 值。
    /// - 判断：每种输入得到预期枚举变体，缺少冒号或非法数值返回 `Usage`。
    ///
    /// - Means: parse standard names, hex/decimal/text keys and `num:` values.
    /// - Verdict: each form yields the expected variant and malformed inputs are rejected.
    #[test]
    fn parse_request_headers_() {
        assert_eq!(
            RequestHeader::parse("Body_Size: num: 12").unwrap(),
            RequestHeader {
                key: HeaderKeySpec::Num(0xA1),
                value: HeaderValueSpec::Num(12),
            }
        );
        assert_eq!(
            RequestHeader::parse("0x0010: num:0x20").unwrap(),
            RequestHeader {
                key: HeaderKeySpec::Num(0x10),
                value: HeaderValueSpec::Num(0x20),
            }
        );
        assert_eq!(
            RequestHeader::parse("#17: text:value").unwrap(),
            RequestHeader {
                key: HeaderKeySpec::Num(17),
                value: HeaderValueSpec::Text("text:value".to_string()),
            }
        );
        assert_eq!(
            RequestHeader::parse("x-custom: hello").unwrap(),
            RequestHeader {
                key: HeaderKeySpec::Text("x-custom".to_string()),
                value: HeaderValueSpec::Text("hello".to_string()),
            }
        );
        assert!(matches!(
            RequestHeader::parse("no-colon"),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            RequestHeader::parse("x-num: num:not-a-number"),
            Err(CliError::Usage(_))
        ));
    }

    /// 测试体摘要的 UTF-8/十六进制往返与请求报告自动体头。
    /// Test UTF-8/hex body roundtrips and automatic body headers in request reports.
    ///
    /// - 手段：分别用文本、非 UTF-8 字节和分块请求构造 `BodyReport` / `RequestReport`。
    /// - 判断：`to_bytes` 还原原始字节；分块与定长请求分别出现对应体头。
    ///
    /// - Means: build body and request reports from text, non-UTF-8 bytes and chunked data.
    /// - Verdict: `to_bytes` restores the exact bytes and the expected body header appears.
    #[test]
    fn body_and_request_report_() {
        let text = BodyReport::from_bytes(b"hello");
        assert_eq!(text.encoding, "utf8");
        assert_eq!(text.to_bytes().unwrap(), b"hello");
        let binary = BodyReport::from_bytes(&[0x00, 0xFF, 0x10]);
        assert_eq!(binary.encoding, "hex");
        assert_eq!(binary.to_bytes().unwrap(), vec![0x00, 0xFF, 0x10]);

        let request = RequestSpec {
            method: Method::Post,
            location: "/items".to_string(),
            headers: Vec::new(),
            body: Some(b"abcd".to_vec()),
            chunked: false,
        };
        let report = request.to_report();
        assert_eq!(report.method, "post");
        assert!(
            report
                .headers
                .iter()
                .any(|h| h.key == "Body_Size" && h.value == "4")
        );

        let chunked = RequestSpec {
            chunked: true,
            ..request
        };
        let report = chunked.to_report();
        assert!(report.chunked);
        assert!(
            report
                .headers
                .iter()
                .any(|h| h.key == "Body_Transfer" && h.value == "0x20")
        );
        assert!(matches!(
            RequestSpec {
                method: Method::Call,
                location: String::new(),
                headers: Vec::new(),
                body: None,
                chunked: false,
            }
            .validate(),
            Err(CliError::Usage(_))
        ));
    }

    /// 测试状态码短语映射。
    /// Test the status-code reason phrase mapping.
    ///
    /// - 手段：查询已知状态码与未知状态码。
    /// - 判断：已知状态返回对应短语，未知状态返回空串。
    ///
    /// - Means: query known and unknown status codes.
    /// - Verdict: known codes return their phrase and unknown codes return an empty string.
    #[test]
    fn status_phrases_() {
        assert_eq!(status_text(200), "OK");
        assert_eq!(status_text(404), "Not Found");
        assert_eq!(status_text(299), "");
    }
}
