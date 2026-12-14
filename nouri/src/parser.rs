use core::ops::Range;

use crate::{
    error::{ErrorKind, ParseError},
    grammar::{
        is_alpha_, is_digit_, is_hexdig_, is_ipvfuture_body_char_, is_path_char_,
        is_query_fragment_char_, is_reg_name_char_, is_scheme_char_, is_userinfo_char_,
        is_valid_ipv6_,
    },
    spans::{AuthoritySpans, HostForm, UriSpans},
};

const IPV6_BUFFER_LEN: usize = 45;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Start,
    SchemeOrPath,
    RelativeFirst,
    SlashStart,
    AfterSchemeColon,
    SlashAfterScheme,
    AuthorityStart,
    AuthorityPreAt,
    HostStart,
    HostRegName,
    IpLiteralStart,
    IpLiteralIpv6,
    IpLiteralVFutureHexStart,
    IpLiteralVFutureHex,
    IpLiteralVFutureDot,
    IpLiteralVFutureBody,
    AfterIpLiteral,
    Port,
    Path,
    Query,
    Fragment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ipv4Tracker {
    possible_: bool,
    completed_: u8,
    digits_: u8,
    value_: u16,
}

impl Ipv4Tracker {
    const fn new_() -> Self {
        Self {
            possible_: true,
            completed_: 0,
            digits_: 0,
            value_: 0,
        }
    }

    fn invalidate_(&mut self) {
        self.possible_ = false;
    }

    fn push_byte_(&mut self, byte: u8) {
        if !self.possible_ {
            return;
        }
        if is_digit_(byte) {
            if self.digits_ == 1 && self.value_ == 0 {
                self.possible_ = false;
                return;
            }
            self.digits_ += 1;
            if self.digits_ > 3 {
                self.possible_ = false;
                return;
            }
            self.value_ = self.value_ * 10 + u16::from(byte - b'0');
            if self.value_ > 255 {
                self.possible_ = false;
            }
        } else if byte == b'.' {
            if self.digits_ == 0 || self.completed_ >= 3 {
                self.possible_ = false;
                return;
            }
            self.completed_ += 1;
            self.digits_ = 0;
            self.value_ = 0;
        } else {
            self.possible_ = false;
        }
    }

    fn is_valid_(&self) -> bool {
        self.possible_ && self.completed_ == 3 && self.digits_ >= 1
    }
}

#[derive(Clone, Debug)]
struct AuthorityState {
    content_start_: usize,
    userinfo_: Option<Range<usize>>,
    host_start_: usize,
    host_end_: Option<usize>,
    host_form_: Option<HostForm>,
    port_start_: Option<usize>,
    port_end_: Option<usize>,
}

/// RFC 3986 URI-reference 的增量解析状态机。
///
/// 可以任意切分输入并重复调用 [`feed`](UriParser::feed)，最后调用
/// [`finish`](UriParser::finish) 取得组件区间。状态机不使用堆内存，出错后保持错误，
/// 后续 `feed` / `finish` 会返回同一个错误。
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), nouri::ParseError> {
/// // 测试：跨分片喂入仍能得到完整 URI。
/// // Test: feeding across chunks still produces the complete URI.
/// let mut parser = nouri::UriParser::new();
/// parser.feed(b"https://exa")?;
/// parser.feed(b"mple.com/a?b#c")?;
/// let spans = parser.finish()?;
/// assert_eq!(spans.scheme(), Some(0..5));
/// assert_eq!(spans.authority().unwrap().host(), 8..19);
/// # Ok(())
/// # }
/// ```
pub struct UriParser {
    state_: State,
    offset_: usize,
    failed_: Option<ParseError>,
    pct_left_: u8,
    scheme_: Option<Range<usize>>,
    authority_: Option<AuthorityState>,
    path_start_: Option<usize>,
    path_end_: Option<usize>,
    query_start_: Option<usize>,
    query_end_: Option<usize>,
    fragment_start_: Option<usize>,
    fragment_end_: Option<usize>,
    ipv4_: Ipv4Tracker,
    ip_buf_: [u8; IPV6_BUFFER_LEN],
    ip_len_: usize,
    pre_at_colon_: Option<usize>,
    pre_at_port_ok_: bool,
    pre_at_port_bad_: Option<usize>,
}

impl UriParser {
    /// 创建一个从 URI-reference 起点开始的新状态机。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"/path")?;
    /// assert_eq!(parser.finish()?.path(), 0..5);
    /// # Ok(())
    /// # }
    /// ```
    pub const fn new() -> Self {
        Self {
            state_: State::Start,
            offset_: 0,
            failed_: None,
            pct_left_: 0,
            scheme_: None,
            authority_: None,
            path_start_: None,
            path_end_: None,
            query_start_: None,
            query_end_: None,
            fragment_start_: None,
            fragment_end_: None,
            ipv4_: Ipv4Tracker::new_(),
            ip_buf_: [0; IPV6_BUFFER_LEN],
            ip_len_: 0,
            pre_at_colon_: None,
            pre_at_port_ok_: false,
            pre_at_port_bad_: None,
        }
    }

    /// 喂入一段字节。
    ///
    /// URI 只接受 ASCII；任何非 ASCII 字节按其所在组件报错。输入可以是任意分片，
    /// 分片边界不会改变解析结果。
    ///
    /// # Errors
    ///
    /// 输入违反 RFC 3986 文法时返回带绝对偏移的 [`ParseError`]。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"//example.com")?;
    /// parser.feed(b":80/p")?;
    /// let spans = parser.finish()?;
    /// assert_eq!(spans.authority().unwrap().port(), Some(14..16));
    /// # Ok(())
    /// # }
    /// ```
    pub fn feed(&mut self, chunk: &[u8]) -> Result<(), ParseError> {
        if let Some(error) = self.failed_ {
            return Err(error);
        }
        for &byte in chunk {
            if let Err(error) = self.step_(byte) {
                self.failed_ = Some(error);
                return Err(error);
            }
            self.offset_ += 1;
        }
        Ok(())
    }

    /// 结束输入并返回组件区间。
    ///
    /// # Errors
    ///
    /// 输入在组件中途结束、IPv6 字面量没有闭合、`%` 后十六进制不足，或之前 `feed`
    /// 已失败时返回错误。
    ///
    /// # Examples
    ///
    /// ```
    /// // 测试目标/手段/判定：调用所示 API，构造输入，断言结果。
    /// // Test goal/method/verdict: call shown API, build input, assert result.
    /// # fn main() -> Result<(), nouri::ParseError> {
    /// let mut parser = nouri::UriParser::new();
    /// parser.feed(b"mailto:user@example.com")?;
    /// let spans = parser.finish()?;
    /// assert_eq!(spans.scheme(), Some(0..6));
    /// assert_eq!(spans.path(), 7..23);
    /// # Ok(())
    /// # }
    /// ```
    pub fn finish(mut self) -> Result<UriSpans, ParseError> {
        if let Some(error) = self.failed_ {
            return Err(error);
        }
        if self.pct_left_ > 0 {
            return Err(ParseError::new_(
                ErrorKind::InvalidPercentEncoding,
                self.offset_,
            ));
        }

        let end = self.offset_;
        match self.state_ {
            State::Start => {
                self.path_start_ = Some(0);
                self.path_end_ = Some(0);
            }
            State::SchemeOrPath | State::RelativeFirst | State::SlashStart => {
                self.path_end_ = Some(end);
            }
            State::AfterSchemeColon => {
                self.path_start_ = Some(end);
                self.path_end_ = Some(end);
            }
            State::SlashAfterScheme => {
                self.path_end_ = Some(end);
            }
            State::AuthorityStart
            | State::HostStart
            | State::HostRegName
            | State::AfterIpLiteral
            | State::Port => {
                self.finalize_authority_(end)?;
                self.path_start_ = Some(end);
                self.path_end_ = Some(end);
            }
            State::AuthorityPreAt => {
                self.finalize_pre_at_(end)?;
                self.path_start_ = Some(end);
                self.path_end_ = Some(end);
            }
            State::IpLiteralStart
            | State::IpLiteralIpv6
            | State::IpLiteralVFutureHexStart
            | State::IpLiteralVFutureHex
            | State::IpLiteralVFutureDot
            | State::IpLiteralVFutureBody => {
                return Err(ParseError::new_(ErrorKind::InvalidHost, end));
            }
            State::Path => {
                self.path_end_ = Some(end);
            }
            State::Query => {
                self.query_end_ = Some(end);
            }
            State::Fragment => {
                self.fragment_end_ = Some(end);
            }
        }

        let authority = self.authority_.as_ref().map(|auth| {
            let host_end = auth.host_end_.unwrap_or(end);
            let host_form = auth.host_form_.unwrap_or(if self.ipv4_.is_valid_() {
                HostForm::Ipv4
            } else {
                HostForm::RegName
            });
            let port = match (auth.port_start_, auth.port_end_) {
                (Some(start), Some(port_end)) => Some(start..port_end),
                (Some(start), None) => Some(start..end),
                (None, _) => None,
            };
            AuthoritySpans::from_parts_(
                auth.userinfo_.clone(),
                auth.host_start_..host_end,
                host_form,
                port,
            )
        });
        let path_start = self.path_start_.unwrap_or(0);
        let path_end = self.path_end_.unwrap_or(end);
        let query = self
            .query_start_
            .map(|start| start..self.query_end_.unwrap_or(end));
        let fragment = self
            .fragment_start_
            .map(|start| start..self.fragment_end_.unwrap_or(end));

        Ok(UriSpans::from_parts_(
            self.scheme_.clone(),
            authority,
            path_start..path_end,
            query,
            fragment,
        ))
    }

    fn step_(&mut self, byte: u8) -> Result<(), ParseError> {
        let index = self.offset_;
        if self.pct_left_ > 0 {
            if !is_hexdig_(byte) {
                return Err(ParseError::new_(ErrorKind::InvalidPercentEncoding, index));
            }
            self.pct_left_ -= 1;
            return Ok(());
        }

        match self.state_ {
            State::Start => match byte {
                b'/' => {
                    self.path_start_ = Some(0);
                    self.state_ = State::SlashStart;
                }
                b'?' => {
                    self.path_start_ = Some(0);
                    self.path_end_ = Some(0);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_start_ = Some(0);
                    self.path_end_ = Some(0);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.path_start_ = Some(0);
                    self.state_ = State::RelativeFirst;
                    self.pct_left_ = 2;
                }
                b':' => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
                _ if is_alpha_(byte) => {
                    self.path_start_ = Some(0);
                    self.state_ = State::SchemeOrPath;
                }
                _ if is_path_char_(byte) => {
                    self.path_start_ = Some(0);
                    self.state_ = State::RelativeFirst;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::SchemeOrPath => match byte {
                b':' => {
                    self.scheme_ = Some(0..index);
                    self.path_start_ = None;
                    self.state_ = State::AfterSchemeColon;
                }
                b'/' => {
                    self.state_ = State::Path;
                }
                b'?' => {
                    self.path_end_ = Some(index);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.state_ = State::RelativeFirst;
                    self.pct_left_ = 2;
                }
                _ if is_scheme_char_(byte) => {}
                _ if is_path_char_(byte) => {
                    self.state_ = State::RelativeFirst;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::RelativeFirst => match byte {
                b':' => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
                b'/' => {
                    self.state_ = State::Path;
                }
                b'?' => {
                    self.path_end_ = Some(index);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.pct_left_ = 2;
                }
                _ if is_path_char_(byte) => {}
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::SlashStart => match byte {
                b'/' => {
                    self.begin_authority_(index + 1);
                }
                b'?' => {
                    self.path_end_ = Some(index);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.state_ = State::Path;
                    self.pct_left_ = 2;
                }
                _ if is_path_char_(byte) => {
                    self.state_ = State::Path;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::AfterSchemeColon => match byte {
                b'/' => {
                    self.path_start_ = Some(index);
                    self.state_ = State::SlashAfterScheme;
                }
                b'?' => {
                    self.path_start_ = Some(index);
                    self.path_end_ = Some(index);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_start_ = Some(index);
                    self.path_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.path_start_ = Some(index);
                    self.state_ = State::Path;
                    self.pct_left_ = 2;
                }
                _ if is_path_char_(byte) => {
                    self.path_start_ = Some(index);
                    self.state_ = State::Path;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::SlashAfterScheme => match byte {
                b'/' => {
                    self.begin_authority_(index + 1);
                }
                b'?' => {
                    self.path_end_ = Some(index);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.state_ = State::Path;
                    self.pct_left_ = 2;
                }
                _ if is_path_char_(byte) => {
                    self.state_ = State::Path;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::AuthorityStart => {
                if byte == b'[' {
                    if let Some(auth) = self.authority_.as_mut() {
                        auth.host_start_ = index + 1;
                    }
                    self.ip_len_ = 0;
                    self.state_ = State::IpLiteralStart;
                } else {
                    self.state_ = State::AuthorityPreAt;
                    self.step_pre_at_(byte, index)?;
                }
            }
            State::AuthorityPreAt => {
                self.step_pre_at_(byte, index)?;
            }
            State::HostStart => {
                if byte == b'[' {
                    if let Some(auth) = self.authority_.as_mut() {
                        auth.host_start_ = index + 1;
                    }
                    self.ip_len_ = 0;
                    self.state_ = State::IpLiteralStart;
                } else {
                    self.state_ = State::HostRegName;
                    self.step_host_reg_name_(byte, index)?;
                }
            }
            State::HostRegName => {
                self.step_host_reg_name_(byte, index)?;
            }
            State::IpLiteralStart => match byte {
                b'v' | b'V' => {
                    self.state_ = State::IpLiteralVFutureHexStart;
                }
                _ if is_hexdig_(byte) || matches!(byte, b':' | b'.') => {
                    self.push_ip_byte_(byte, index)?;
                    self.state_ = State::IpLiteralIpv6;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidHost, index)),
            },
            State::IpLiteralIpv6 => {
                if byte == b']' {
                    if !is_valid_ipv6_(&self.ip_buf_[..self.ip_len_]) {
                        return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                    }
                    let Some(auth) = self.authority_.as_mut() else {
                        return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                    };
                    auth.host_form_ = Some(HostForm::Ipv6);
                    auth.host_end_ = Some(index);
                    self.state_ = State::AfterIpLiteral;
                } else if is_hexdig_(byte) || matches!(byte, b':' | b'.') {
                    self.push_ip_byte_(byte, index)?;
                } else {
                    return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                }
            }
            State::IpLiteralVFutureHexStart => {
                if is_hexdig_(byte) {
                    self.state_ = State::IpLiteralVFutureHex;
                } else {
                    return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                }
            }
            State::IpLiteralVFutureHex => {
                if is_hexdig_(byte) {
                } else if byte == b'.' {
                    self.state_ = State::IpLiteralVFutureDot;
                } else {
                    return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                }
            }
            State::IpLiteralVFutureDot => {
                if is_ipvfuture_body_char_(byte) {
                    self.state_ = State::IpLiteralVFutureBody;
                } else {
                    return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                }
            }
            State::IpLiteralVFutureBody => {
                if byte == b']' {
                    let Some(auth) = self.authority_.as_mut() else {
                        return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                    };
                    auth.host_form_ = Some(HostForm::IpvFuture);
                    auth.host_end_ = Some(index);
                    self.state_ = State::AfterIpLiteral;
                } else if is_ipvfuture_body_char_(byte) {
                } else {
                    return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                }
            }
            State::AfterIpLiteral => match byte {
                b'/' => {
                    self.finalize_authority_(index)?;
                    self.start_path_after_authority_(index);
                }
                b'?' => {
                    self.finalize_authority_(index)?;
                    self.start_query_after_authority_(index);
                }
                b'#' => {
                    self.finalize_authority_(index)?;
                    self.start_fragment_after_authority_(index);
                }
                b':' => {
                    let Some(auth) = self.authority_.as_mut() else {
                        return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                    };
                    auth.port_start_ = Some(index + 1);
                    self.state_ = State::Port;
                }
                _ => return Err(ParseError::new_(ErrorKind::InvalidHost, index)),
            },
            State::Port => match byte {
                b'/' => {
                    self.finalize_authority_(index)?;
                    self.start_path_after_authority_(index);
                }
                b'?' => {
                    self.finalize_authority_(index)?;
                    self.start_query_after_authority_(index);
                }
                b'#' => {
                    self.finalize_authority_(index)?;
                    self.start_fragment_after_authority_(index);
                }
                _ if is_digit_(byte) => {}
                _ => return Err(ParseError::new_(ErrorKind::InvalidPort, index)),
            },
            State::Path => match byte {
                b'?' => {
                    self.path_end_ = Some(index);
                    self.query_start_ = Some(index + 1);
                    self.state_ = State::Query;
                }
                b'#' => {
                    self.path_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.pct_left_ = 2;
                }
                _ if byte == b'/' || is_path_char_(byte) => {}
                _ => return Err(ParseError::new_(ErrorKind::InvalidPath, index)),
            },
            State::Query => match byte {
                b'#' => {
                    self.query_end_ = Some(index);
                    self.fragment_start_ = Some(index + 1);
                    self.state_ = State::Fragment;
                }
                b'%' => {
                    self.pct_left_ = 2;
                }
                _ if is_query_fragment_char_(byte) => {}
                _ => return Err(ParseError::new_(ErrorKind::InvalidQuery, index)),
            },
            State::Fragment => match byte {
                b'%' => {
                    self.pct_left_ = 2;
                }
                _ if is_query_fragment_char_(byte) => {}
                _ => return Err(ParseError::new_(ErrorKind::InvalidFragment, index)),
            },
        }
        Ok(())
    }

    fn begin_authority_(&mut self, content_start: usize) {
        self.authority_ = Some(AuthorityState {
            content_start_: content_start,
            userinfo_: None,
            host_start_: content_start,
            host_end_: None,
            host_form_: None,
            port_start_: None,
            port_end_: None,
        });
        self.ipv4_ = Ipv4Tracker::new_();
        self.pre_at_colon_ = None;
        self.pre_at_port_ok_ = false;
        self.pre_at_port_bad_ = None;
        self.path_start_ = None;
        self.path_end_ = None;
        self.state_ = State::AuthorityStart;
    }

    fn start_path_after_authority_(&mut self, index: usize) {
        self.path_start_ = Some(index);
        self.path_end_ = None;
        self.state_ = State::Path;
    }

    fn start_query_after_authority_(&mut self, index: usize) {
        self.path_start_ = Some(index);
        self.path_end_ = Some(index);
        self.query_start_ = Some(index + 1);
        self.state_ = State::Query;
    }

    fn start_fragment_after_authority_(&mut self, index: usize) {
        self.path_start_ = Some(index);
        self.path_end_ = Some(index);
        self.fragment_start_ = Some(index + 1);
        self.state_ = State::Fragment;
    }

    fn step_pre_at_(&mut self, byte: u8, index: usize) -> Result<(), ParseError> {
        match byte {
            b'@' => {
                let Some(auth) = self.authority_.as_mut() else {
                    return Err(ParseError::new_(ErrorKind::InvalidAuthority, index));
                };
                auth.userinfo_ = Some(auth.content_start_..index);
                auth.host_start_ = index + 1;
                self.ipv4_ = Ipv4Tracker::new_();
                self.pre_at_colon_ = None;
                self.pre_at_port_ok_ = false;
                self.pre_at_port_bad_ = None;
                self.state_ = State::HostStart;
            }
            b'/' => {
                self.finalize_pre_at_(index)?;
                self.start_path_after_authority_(index);
            }
            b'?' => {
                self.finalize_pre_at_(index)?;
                self.start_query_after_authority_(index);
            }
            b'#' => {
                self.finalize_pre_at_(index)?;
                self.start_fragment_after_authority_(index);
            }
            b':' => {
                if self.pre_at_colon_.is_none() {
                    self.pre_at_colon_ = Some(index);
                    self.pre_at_port_ok_ = true;
                    self.pre_at_port_bad_ = None;
                } else {
                    self.pre_at_port_ok_ = false;
                    if self.pre_at_port_bad_.is_none() {
                        self.pre_at_port_bad_ = Some(index);
                    }
                }
            }
            b'%' => {
                if self.pre_at_colon_.is_some() {
                    self.pre_at_port_ok_ = false;
                    if self.pre_at_port_bad_.is_none() {
                        self.pre_at_port_bad_ = Some(index);
                    }
                } else {
                    self.ipv4_.invalidate_();
                }
                self.pct_left_ = 2;
            }
            _ if is_userinfo_char_(byte) => {
                if self.pre_at_colon_.is_some() {
                    if !is_digit_(byte) {
                        self.pre_at_port_ok_ = false;
                        if self.pre_at_port_bad_.is_none() {
                            self.pre_at_port_bad_ = Some(index);
                        }
                    }
                } else {
                    self.ipv4_.push_byte_(byte);
                }
            }
            _ => return Err(ParseError::new_(ErrorKind::InvalidAuthority, index)),
        }
        Ok(())
    }

    fn step_host_reg_name_(&mut self, byte: u8, index: usize) -> Result<(), ParseError> {
        match byte {
            b'/' => {
                self.finalize_authority_(index)?;
                self.start_path_after_authority_(index);
            }
            b'?' => {
                self.finalize_authority_(index)?;
                self.start_query_after_authority_(index);
            }
            b'#' => {
                self.finalize_authority_(index)?;
                self.start_fragment_after_authority_(index);
            }
            b':' => {
                let ipv4_valid = self.ipv4_.is_valid_();
                let Some(auth) = self.authority_.as_mut() else {
                    return Err(ParseError::new_(ErrorKind::InvalidHost, index));
                };
                auth.host_end_ = Some(index);
                auth.host_form_ = Some(if ipv4_valid {
                    HostForm::Ipv4
                } else {
                    HostForm::RegName
                });
                auth.port_start_ = Some(index + 1);
                self.state_ = State::Port;
            }
            b'%' => {
                self.ipv4_.invalidate_();
                self.pct_left_ = 2;
            }
            _ if is_reg_name_char_(byte) => {
                self.ipv4_.push_byte_(byte);
            }
            _ => return Err(ParseError::new_(ErrorKind::InvalidHost, index)),
        }
        Ok(())
    }

    fn push_ip_byte_(&mut self, byte: u8, index: usize) -> Result<(), ParseError> {
        if self.ip_len_ >= IPV6_BUFFER_LEN {
            return Err(ParseError::new_(ErrorKind::InvalidHost, index));
        }
        self.ip_buf_[self.ip_len_] = byte;
        self.ip_len_ += 1;
        Ok(())
    }

    fn finalize_pre_at_(&mut self, end: usize) -> Result<(), ParseError> {
        if let Some(colon) = self.pre_at_colon_ {
            if !self.pre_at_port_ok_ {
                return Err(ParseError::new_(
                    ErrorKind::InvalidPort,
                    self.pre_at_port_bad_.unwrap_or(end),
                ));
            }
            let Some(auth) = self.authority_.as_mut() else {
                return Err(ParseError::new_(ErrorKind::InvalidAuthority, end));
            };
            auth.host_end_ = Some(colon);
            auth.port_start_ = Some(colon + 1);
        }
        self.finalize_authority_(end)
    }

    fn finalize_authority_(&mut self, end: usize) -> Result<(), ParseError> {
        let ipv4_valid = self.ipv4_.is_valid_();
        let Some(auth) = self.authority_.as_mut() else {
            return Err(ParseError::new_(ErrorKind::InvalidAuthority, end));
        };
        if auth.host_end_.is_none() {
            auth.host_end_ = Some(end);
        }
        if auth.host_form_.is_none() {
            auth.host_form_ = Some(if ipv4_valid {
                HostForm::Ipv4
            } else {
                HostForm::RegName
            });
        }
        if auth.port_start_.is_some() && auth.port_end_.is_none() {
            auth.port_end_ = Some(end);
        }
        Ok(())
    }
}

impl Default for UriParser {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn parse_spans_(input: &str) -> Result<UriSpans, ParseError> {
    let mut parser = UriParser::new();
    parser.feed(input.as_bytes())?;
    parser.finish()
}
