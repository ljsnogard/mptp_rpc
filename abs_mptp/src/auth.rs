//! 认证协议词汇：挑战错误分类与标准对象视图。
//!
//! 协议层只定义 401/403 语义、结构化挑战与 AuthToken 的公共词汇；具体 MessagePack 类型、
//! 头值编解码、登录算法、token 校验与授权策略分别在 `mptp_wire`、服务端中间件和客户端
//! 策略层实现。
//!
//! # `auth`: authentication protocol vocabulary
//!
//! The protocol layer defines 401/403 semantics and the shared vocabulary of structured
//! challenges and AuthToken values. Concrete codecs, login algorithms, token verification
//! and authorization live in `mptp_wire` and the policy layers.

/// 认证挑战的错误分类。
///
/// - [`AuthChallengeError::MissingToken`]：请求未带凭据；
/// - [`AuthChallengeError::InvalidToken`]：token 过期、失效或被撤销；
/// - [`AuthChallengeError::InsufficientScope`]：token 有效，但当前 scope 不足；
/// - [`AuthChallengeError::Unknown`]：对端给出了本端不认识的错误码。
///
/// 前两者对应 401（请求未执行），后者对应 403；挑战中不得包含 token 或内部状态。
/// 未知错误码由 [`AuthChallengeError::Unknown`] 保留，调用方不得把它当作可重试的
/// 缺失/无效凭据。
///
/// # Examples
///
/// ```
/// use abs_mptp::auth::AuthChallengeError;
///
/// assert_eq!(AuthChallengeError::MissingToken.code(), 0);
/// assert_eq!(AuthChallengeError::from_code(2), Some(AuthChallengeError::InsufficientScope));
/// assert_eq!(AuthChallengeError::from_code(9), Some(AuthChallengeError::Unknown(9)));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthChallengeError {
    /// 缺少凭据。
    MissingToken,

    /// 凭据存在但无效 / 过期 / 被撤销。
    InvalidToken,

    /// 凭据有效但权限 / scope 不足。
    InsufficientScope,

    /// 对端给出了本端不认识的错误码；保留原始数值，默认不触发重试。
    Unknown(u8),
}

impl AuthChallengeError {
    /// 协议线上的错误码。
    ///
    /// The on-wire error code.
    pub const fn code(self) -> u8 {
        match self {
            AuthChallengeError::MissingToken => 0u8,
            AuthChallengeError::InvalidToken => 1u8,
            AuthChallengeError::InsufficientScope => 2u8,
            AuthChallengeError::Unknown(code) => code,
        }
    }

    /// 由协议错误码还原分类；未知码返回 `None`。
    ///
    /// Restore the classification from an on-wire code; unknown codes yield `None`.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0u8 => Some(AuthChallengeError::MissingToken),
            1u8 => Some(AuthChallengeError::InvalidToken),
            2u8 => Some(AuthChallengeError::InsufficientScope),
            other => Some(AuthChallengeError::Unknown(other)),
        }
    }
}

/// 结构化认证挑战视图。
///
/// 挑战由服务端在 401/403 响应中给出，是公开引导信息，不含 token。
pub trait TrAuthChallenge {
    /// 挑战的错误分类。
    fn error(&self) -> AuthChallengeError;

    /// 认证域。
    fn realm(&self) -> Option<&str>;

    /// 当前请求所需的权限范围；可为空。
    fn scopes(&self) -> impl Iterator<Item = &str>;

    /// 可选的认证方式名称（例如应用自定义的 `"session"` / `"bearer"`）。
    fn scheme(&self) -> Option<&str>;

    /// 可选的认证资源位置 / 登录 API 的 location 或 URI。
    fn login_location(&self) -> Option<&str>;
}

/// AuthToken cookie 值视图。
///
/// token 是不透明字节串；协议层不解析它，也不允许把它当作数字或未知 type_id 的对象。
pub trait TrAuthToken {
    /// 不透明的 token 字节。
    fn token(&self) -> &[u8];
}
