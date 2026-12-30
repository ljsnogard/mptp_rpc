//! 往返报告的呈现格式。
//!
//! - `text`：面向人的请求/回复摘要；
//! - `json`：完整的结构化往返（目标、耗时、请求、回复、错误）；
//! - `raw`：只把回复体原始字节写到 stdout，适合管道与文件重定向。
//!
//! # `output`: rendering roundtrip reports
//!
//! `text` renders a human summary, `json` emits the full structured exchange through
//! denco/json_denco, and `raw` writes only the raw response body bytes.

use std::{alloc::Global, fmt::Write as _, io::Write as _};

use clap::ValueEnum;

use abs_denco::{
    TrEncodeExt as _,
    driver::sync::XtWriteEncode as _,
    message::{DuplicatePolicy, MessageConfig, OptionRepr, OrderPolicy, UnknownPolicy},
};
use json_denco::message::{JsonEncoder, JsonFormatConfig};
use mptp_client::x_deps::mptp_wire::{
    HeaderVal, auth::auth_challenge_from_header_val, cookies::set_cookie_directive_from_header_val,
};

use crate::{
    error::CliError,
    protocol::{BodyReport, ExchangeReport, HeaderReport},
};

/// 命令行输出格式。
///
/// # Examples
///
/// ```
/// use mptp_cli::output::OutputFormat;
///
/// assert_eq!(OutputFormat::default(), OutputFormat::Text);
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum OutputFormat {
    /// 可读文本摘要。
    #[default]
    #[value(name = "text")]
    Text,
    /// 结构化 JSON。
    #[value(name = "json")]
    Json,
    /// 只输出回复体原始字节。
    #[value(name = "raw")]
    Raw,
}

/// 把报告渲染为文本。
///
/// Render a report as human-readable text.
pub fn render_text(report: &ExchangeReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "目标: {}", report.target);
    let _ = writeln!(out, "耗时: {} ms", report.elapsed_ms);
    let _ = writeln!(out, "[请求]");
    let _ = writeln!(out, "{} {}", report.request.method, report.request.location);
    if report.request.headers.is_empty() {
        let _ = writeln!(out, "请求头: (无)");
    } else {
        let _ = writeln!(out, "请求头:");
        for header in &report.request.headers {
            let _ = writeln!(out, "  {}: {}", header.key, render_header_value_(header));
        }
    }
    render_body_line_("请求体", &report.request.body, &mut out);
    if let Some(response) = &report.response {
        let _ = writeln!(out, "[回复]");
        let _ = writeln!(out, "{} {}", response.status, response.status_text);
        if response.headers.is_empty() {
            let _ = writeln!(out, "回复头: (无)");
        } else {
            let _ = writeln!(out, "回复头:");
            for header in &response.headers {
                let _ = writeln!(out, "  {}: {}", header.key, render_header_value_(header));
            }
        }
        render_body_line_("回复体", &response.body, &mut out);
    }
    if let Some(error) = &report.error {
        let _ = writeln!(out, "[错误]");
        let _ = writeln!(out, "{error}");
    }
    out
}

/// 把文本输出里的结构化头值解码成人可读文本。
///
/// `Auth_Challenge` 渲染为错误/域/scope/方式/登录位置；`Set_Cookie` 渲染为键、值、
/// 生效属性与寿命。其它头或无法解码的结构化头保持原样。
fn render_header_value_(header: &HeaderReport) -> String {
    if header.value_kind != "obj" {
        return header.value.clone();
    }
    let Some(value) = decode_object_header_(header) else {
        return header.value.clone();
    };
    match header.key.as_str() {
        "Auth_Challenge" => match auth_challenge_from_header_val(&value, Global) {
            Ok(challenge) => {
                let scopes: Vec<&str> = challenge.scopes().collect();
                format!(
                    "error={:?} realm={:?} scopes={:?} scheme={:?} login_location={:?}",
                    challenge.error(),
                    challenge.realm(),
                    scopes,
                    challenge.scheme(),
                    challenge.login_location()
                )
            }
            Err(_) => header.value.clone(),
        },
        "Set_Cookie" => match set_cookie_directive_from_header_val(&value, Global) {
            Ok(directive) => {
                let key = match directive.key().as_text() {
                    Some(text) => text.to_string(),
                    None => directive
                        .key()
                        .as_num()
                        .map(|num| num.to_string())
                        .unwrap_or_default(),
                };
                let cookie_value = match directive.value().as_num() {
                    Some(num) => num.to_string(),
                    None => format!(
                        "type_id=0x{:08X}",
                        directive.value().type_id().unwrap_or(0u32)
                    ),
                };
                format!(
                    "key={} value={} domain={:?} path={:?} max_age_ms={:?} secure={}",
                    key,
                    cookie_value,
                    directive.domain(),
                    directive.path(),
                    directive.max_age_ms(),
                    directive.is_secure()
                )
            }
            Err(_) => header.value.clone(),
        },
        _ => header.value.clone(),
    }
}

/// 从展示字符串还原一个对象头 `HeaderVal`。
fn decode_object_header_(header: &HeaderReport) -> Option<HeaderVal<Global>> {
    let rest = header.value.strip_prefix("type_id=0x")?;
    let (type_hex, rest) = rest.split_once(',')?;
    let type_id = u32::from_str_radix(type_hex, 16u32).ok()?;
    let data_hex = rest.split("data=").nth(1usize)?;
    let data = decode_hex_(data_hex)?;
    Some(HeaderVal::from_bytes(type_id, &data, Global))
}

/// 十六进制文本解码。
fn decode_hex_(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2usize != 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2usize);
    let mut index = 0usize;
    while index < bytes.len() {
        let high = hex_digit_(bytes[index])?;
        let low = hex_digit_(bytes[index + 1usize])?;
        out.push((high << 4usize) | low);
        index += 2usize;
    }
    Some(out)
}

/// 单个十六进制字符转数值。
fn hex_digit_(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10u8),
        b'A'..=b'F' => Some(byte - b'A' + 10u8),
        _ => None,
    }
}

/// 在文本输出里追加一段体摘要。
///
/// Append one body summary to the text output.
fn render_body_line_(label: &str, body: &BodyReport, out: &mut String) {
    if body.len == 0u64 {
        let _ = writeln!(out, "{label}: (空)");
        return;
    }
    let _ = writeln!(out, "{label} ({} 字节, {}):", body.len, body.encoding);
    let _ = writeln!(out, "{}", body.data);
}

/// 构建 JSON 输出配置：字段顺序任意、未知/重复字段报错、`Option::None` 写成 `null`。
///
/// Build the JSON output configuration: any field order, unknown/duplicate fields are
/// rejected and `Option::None` is written as `null`.
fn json_config_() -> JsonFormatConfig {
    JsonFormatConfig::new(MessageConfig {
        order: OrderPolicy::Any,
        unknown: UnknownPolicy::Error,
        duplicate: DuplicatePolicy::Error,
        option_repr: OptionRepr::Null,
    })
}

/// 用 denco 把报告渲染为紧凑 JSON 文本。
///
/// Render a report as compact JSON text through denco.
///
/// # Errors
///
/// 编码或 UTF-8 转换失败时返回 [`CliError::Json`]。
///
/// Render a report as compact JSON text through denco/json_denco.
pub fn render_json(report: &ExchangeReport) -> Result<String, CliError> {
    let config = json_config_();
    let mut encoder = JsonEncoder::new(report.encoder_with_ctx(config.message), config);
    let mut out = Vec::new();
    let mut window = [0u8; 8192usize];
    out.encode::<ExchangeReport, _>(&mut encoder, &mut window)
        .map_err(|error| CliError::Json(error.to_string()))?;
    String::from_utf8(out)
        .map_err(|error| CliError::Json(format!("JSON 输出不是合法 UTF-8：{error}")))
}

/// 取回复体的原始字节；没有回复时返回 `None`。
///
/// Extract raw response-body bytes; returns `None` when there is no response.
///
/// # Errors
///
/// 体摘要的编码标记非法或十六进制数据损坏时返回 [`CliError::Protocol`]。
pub fn raw_body(report: &ExchangeReport) -> Result<Option<Vec<u8>>, CliError> {
    match &report.response {
        Some(response) => Ok(Some(response.body.to_bytes()?)),
        None => Ok(None),
    }
}

/// 按指定格式把报告写到标准输出。
///
/// Write a report to standard output in the requested format.
///
/// # Errors
///
/// 序列化、体解码或 stdout 写入失败时返回错误。
pub fn write_report(report: &ExchangeReport, format: OutputFormat) -> Result<(), CliError> {
    match format {
        OutputFormat::Text => {
            let text = render_text(report);
            std::io::stdout().write_all(text.as_bytes())?;
        }
        OutputFormat::Json => {
            let text = render_json(report)?;
            let mut stdout = std::io::stdout();
            stdout.write_all(text.as_bytes())?;
            stdout.write_all(b"\n")?;
        }
        OutputFormat::Raw => {
            if let Some(bytes) = raw_body(report)? {
                std::io::stdout().write_all(&bytes)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests_ {
    use super::*;
    use crate::protocol::{
        BodyReport, ExchangeReport, HeaderReport, RequestReport, ResponseReport,
    };

    /// 构造一份用于呈现测试的完整往返报告。
    ///
    /// Build a complete exchange report for rendering tests.
    fn sample_report_() -> ExchangeReport {
        ExchangeReport {
            target: "tcp://127.0.0.1:9000".to_string(),
            elapsed_ms: 7u64,
            request: RequestReport {
                method: "call".to_string(),
                location: "/echo".to_string(),
                headers: vec![HeaderReport {
                    key: "x-trace".to_string(),
                    value: "1".to_string(),
                    key_kind: "text".to_string(),
                    value_kind: "text".to_string(),
                }],
                body: BodyReport::from_bytes(b"ping"),
                chunked: false,
            },
            response: Some(ResponseReport {
                status: 200u16,
                status_text: "OK".to_string(),
                headers: vec![HeaderReport {
                    key: "Body_Size".to_string(),
                    value: "4".to_string(),
                    key_kind: "num".to_string(),
                    value_kind: "num".to_string(),
                }],
                body: BodyReport::from_bytes(b"pong"),
            }),
            error: None,
        }
    }

    /// 测试文本渲染包含请求、回复与错误信息。
    /// Test that text rendering includes request, response and error details.
    ///
    /// - 手段：用样例报告调用 `render_text`，再构造带错误的报告调用一次。
    /// - 判断：成功报告包含方法、路径、状态码与体内容；错误报告包含错误段。
    ///
    /// - Means: call `render_text` on the sample report and on a report carrying an error.
    /// - Verdict: the success text contains method/path/status/bodies and the error text
    ///   contains the error section.
    #[test]
    fn text_rendering_() {
        let text = render_text(&sample_report_());
        assert!(text.contains("call /echo"));
        assert!(text.contains("200 OK"));
        assert!(text.contains("ping"));
        assert!(text.contains("pong"));
        let mut failed = sample_report_();
        failed.response = None;
        failed.error = Some("连接中断".to_string());
        let text = render_text(&failed);
        assert!(text.contains("[错误]"));
        assert!(text.contains("连接中断"));
    }

    /// 测试 JSON 渲染保留请求与回复的结构字段。
    /// Test that JSON rendering preserves structured request and response fields.
    ///
    /// - 手段：渲染样例报告，再用 denco 的 `JsonDecoder` 解码回 `ExchangeReport`。
    /// - 判断：解码结果与原始样例报告完全相等。
    ///
    /// - Means: render the sample report and decode it back into `ExchangeReport` with
    ///   denco's `JsonDecoder`.
    /// - Verdict: the decoded report equals the original sample report.
    #[test]
    fn json_rendering_() {
        let text = render_json(&sample_report_()).expect("JSON 应能序列化");
        use std::alloc::Global;

        use abs_denco::{
            driver::sync::XtReadDecode as _,
            message::{DecodeCtx, TrDecode},
        };
        use json_denco::message::JsonDecoder;

        let config = json_config_();
        let parser =
            ExchangeReport::decoder_with_ctx(DecodeCtx::<Global, _>::default_alloc(config.message));
        let decoder = JsonDecoder::new(parser, config);
        let mut cursor: &[u8] = text.as_bytes();
        let mut window = [0u8; 8192usize];
        let decoded: ExchangeReport = cursor
            .decode(decoder, &mut window)
            .expect("输出应能被 denco 解码为合法 JSON");
        assert_eq!(decoded, sample_report_());
    }

    /// 测试文本输出把 `Auth_Challenge` 对象头解码成可读字段。
    /// Test that text output decodes the Auth_Challenge object header into fields.
    ///
    /// - 手段：用 `AuthChallenge` 编码出对象头并拼成 `HeaderReport` 的展示字符串，加入
    ///   样例回复头后调用 `render_text`。
    /// - 判断：文本包含 `error=MissingToken` 与 realm/scope 字段，不再只显示十六进制载荷。
    ///
    /// - Means: encode an AuthChallenge object header, build its display string, append it
    ///   to a sample response and call render_text.
    /// - Verdict: the text contains `error=MissingToken` and realm/scope fields instead
    ///   of only the hex payload.
    #[test]
    fn auth_challenge_text_decoding_() {
        use mptp_client::x_deps::{
            abs_mptp::auth::AuthChallengeError,
            mptp_wire::auth::{AuthChallenge, auth_challenge_to_header_val},
        };

        fn hex_(bytes: &[u8]) -> String {
            let mut out = String::new();
            for byte in bytes {
                out.push_str(&format!("{byte:02x}"));
            }
            out
        }

        let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global)
            .with_realm("chat", Global)
            .with_scopes(["read"], Global);
        let value = auth_challenge_to_header_val(&challenge, Global).expect("应能编码挑战");
        let obj = value.as_obj().expect("挑战头应为对象");
        let header_report = HeaderReport {
            key: "Auth_Challenge".to_string(),
            value: format!(
                "type_id=0x{:08X}, len={}, data={}",
                obj.type_id(),
                obj.data().len(),
                hex_(obj.data())
            ),
            key_kind: "num".to_string(),
            value_kind: "obj".to_string(),
        };
        let mut exchange = sample_report_();
        if let Some(response) = exchange.response.as_mut() {
            response.headers.push(header_report);
        }
        let text = render_text(&exchange);
        assert!(
            text.contains("error=MissingToken"),
            "文本应解码挑战：{text}"
        );
        assert!(text.contains("realm=Some(\"chat\")"));
        assert!(text.contains("scopes=[\"read\"]"));
    }

    /// 测试 raw 模式能还原回复体原始字节。
    /// Test that raw mode restores the exact response body bytes.
    ///
    /// - 手段：用二进制体构造报告并调用 `raw_body`。
    /// - 判断：返回的字节与原二进制体完全相等。
    ///
    /// - Means: build a report with binary body bytes and call `raw_body`.
    /// - Verdict: returned bytes equal the original binary body.
    #[test]
    fn raw_body_bytes_() {
        let mut report = sample_report_();
        if let Some(response) = &mut report.response {
            response.body = BodyReport::from_bytes(&[0x00, 0xFF, 0x7F]);
        }
        assert_eq!(
            raw_body(&report).expect("应能还原字节").expect("有回复"),
            vec![0x00, 0xFF, 0x7F]
        );
    }
}
