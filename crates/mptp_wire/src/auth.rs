//! 结构化认证挑战 `AuthChallenge` 的 wire 类型与头值编解码。
//!
//! 挑战由服务端在 401/403 响应中通过 `Auth_Challenge` 标准头下发，值为 `Obj`，
//! 载荷是 MessagePack 编码的 `AuthChallenge`。它不含 token、密码或内部存储 id。
//! `error` 的不认识错误码由 [`AuthChallengeError::Unknown`] 保留，客户端不得把它当作
//! 可重试的缺失/无效凭据。
//!
//! # `auth`: structured authentication challenge
//!
//! `AuthChallenge` is carried in the `Auth_Challenge` response header as an object value.
//! It never contains tokens, passwords or internal storage ids.

use alloc::{alloc::Global, vec::Vec};
use core::{alloc::Allocator, fmt};

use abs_denco::type_id::TrHasTypeId;
use abs_mptp::{
    auth::{AuthChallengeError, TrAuthChallenge},
    spec::{TrNumOrObj, TrTypedEnvelope},
};
use abs_str::str_alloc::String;
use denco_derive::{Decode, Encode, TrHasTypeId};

use crate::{
    HeaderVal, MessagingError,
    object_wire_::{decode_value_from_bytes_, encode_value_to_vec_},
};

/// 认证挑战对象。
///
/// 字段顺序在线上是位置数组：`[error, realm, scopes, scheme, login_location]`。
#[derive(Encode, Decode, TrHasTypeId)]
pub struct AuthChallenge<A: Allocator> {
    /// 错误码（`AuthChallengeError::code`）。
    pub(crate) error_: u8,

    /// 可选认证域。
    pub(crate) realm_: Option<String<A>>,

    /// 当前请求所需的权限范围；可为空。
    pub(crate) scopes_: Vec<String<A>, A>,

    /// 可选认证方式名称。
    pub(crate) scheme_: Option<String<A>>,

    /// 可选登录资源位置。
    pub(crate) login_location_: Option<String<A>>,
}

impl<A: Allocator + Clone> Clone for AuthChallenge<A> {
    fn clone(&self) -> Self {
        AuthChallenge {
            error_: self.error_,
            realm_: self.realm_.clone(),
            scopes_: self.scopes_.clone(),
            scheme_: self.scheme_.clone(),
            login_location_: self.login_location_.clone(),
        }
    }
}

impl<A: Allocator> PartialEq for AuthChallenge<A> {
    fn eq(&self, other: &Self) -> bool {
        self.error_ == other.error_
            && self.realm_ == other.realm_
            && self.scopes_ == other.scopes_
            && self.scheme_ == other.scheme_
            && self.login_location_ == other.login_location_
    }
}

impl<A: Allocator> Eq for AuthChallenge<A> {}

impl<A: Allocator> fmt::Debug for AuthChallenge<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthChallenge")
            .field("error_code", &self.error_)
            .field("realm", &self.realm_.as_ref().map(String::as_str))
            .field(
                "scopes",
                &self
                    .scopes_
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<&str, Global>>(),
            )
            .field("scheme", &self.scheme_.as_ref().map(String::as_str))
            .field(
                "login_location",
                &self.login_location_.as_ref().map(String::as_str),
            )
            .finish()
    }
}

impl<A: Allocator> AuthChallenge<A> {
    /// 构造一条只有错误分类的空挑战。
    pub fn new(error: AuthChallengeError, alloc: A) -> Self {
        let scopes_ = Vec::new_in(alloc);
        AuthChallenge {
            error_: error.code(),
            realm_: None,
            scopes_,
            scheme_: None,
            login_location_: None,
        }
    }

    /// 设置认证域。
    pub fn with_realm(mut self, realm: &str, alloc: A) -> Self {
        self.realm_ = Some(String::from_str_in(realm, alloc));
        self
    }

    /// 设置所需权限范围列表。
    pub fn with_scopes<I, S>(mut self, scopes: I, alloc: A) -> Self
    where
        A: Clone,
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.scopes_ = Vec::new_in(alloc.clone());
        for scope in scopes {
            self.scopes_
                .push(String::from_str_in(scope.as_ref(), alloc.clone()));
        }
        self
    }

    /// 设置认证方式名称。
    pub fn with_scheme(mut self, scheme: &str, alloc: A) -> Self {
        self.scheme_ = Some(String::from_str_in(scheme, alloc));
        self
    }

    /// 设置登录资源位置。
    pub fn with_login_location(mut self, location: &str, alloc: A) -> Self {
        self.login_location_ = Some(String::from_str_in(location, alloc));
        self
    }

    /// 线上错误码。
    pub const fn error_code(&self) -> u8 {
        self.error_
    }

    /// 解析后的错误分类；未知码表示为 [`AuthChallengeError::Unknown`]。
    pub fn error(&self) -> AuthChallengeError {
        AuthChallengeError::from_code(self.error_)
            .unwrap_or(AuthChallengeError::Unknown(self.error_))
    }

    /// 认证域。
    pub fn realm(&self) -> Option<&str> {
        self.realm_.as_ref().map(String::as_str)
    }

    /// 所需权限范围。
    pub fn scopes(&self) -> impl Iterator<Item = &str> {
        self.scopes_.iter().map(String::as_str)
    }

    /// 认证方式名称。
    pub fn scheme(&self) -> Option<&str> {
        self.scheme_.as_ref().map(String::as_str)
    }

    /// 登录资源位置。
    pub fn login_location(&self) -> Option<&str> {
        self.login_location_.as_ref().map(String::as_str)
    }

    /// 复制到另一个 allocator。
    pub fn realloc_in<B: Allocator + Clone>(&self, alloc: B) -> AuthChallenge<B> {
        let mut scopes = Vec::with_capacity_in(self.scopes_.len(), alloc.clone());
        for scope in self.scopes_.iter() {
            scopes.push(String::from_str_in(scope.as_str(), alloc.clone()));
        }
        AuthChallenge {
            error_: self.error_,
            realm_: self
                .realm_
                .as_ref()
                .map(|realm| String::from_str_in(realm.as_str(), alloc.clone())),
            scopes_: scopes,
            scheme_: self
                .scheme_
                .as_ref()
                .map(|scheme| String::from_str_in(scheme.as_str(), alloc.clone())),
            login_location_: self
                .login_location_
                .as_ref()
                .map(|location| String::from_str_in(location.as_str(), alloc.clone())),
        }
    }
}

impl<A: Allocator> TrAuthChallenge for AuthChallenge<A> {
    fn error(&self) -> AuthChallengeError {
        AuthChallenge::error(self)
    }

    fn realm(&self) -> Option<&str> {
        AuthChallenge::realm(self)
    }

    fn scopes(&self) -> impl Iterator<Item = &str> {
        AuthChallenge::scopes(self)
    }

    fn scheme(&self) -> Option<&str> {
        AuthChallenge::scheme(self)
    }

    fn login_location(&self) -> Option<&str> {
        AuthChallenge::login_location(self)
    }
}

/// AuthChallenge 头值编解码失败。
#[derive(Debug)]
pub enum AuthError {
    /// 编码为 MessagePack 失败。
    Encode(MessagingError),

    /// 从 MessagePack 解码失败。
    Decode(MessagingError),

    /// 期望对象值但实际是数字。
    NotObject {
        /// 预期类型。
        expected: u32,
    },

    /// 对象头的 `type_id` 与预期不一致。
    UnexpectedTypeId {
        /// 预期类型。
        expected: u32,
        /// 实际类型。
        actual: u32,
    },
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Encode(err) => write!(f, "认证挑战编码失败：{err}"),
            AuthError::Decode(err) => write!(f, "认证挑战解码失败：{err}"),
            AuthError::NotObject { expected } => {
                write!(f, "期望对象形态的认证挑战，期望 type_id {expected:#x}")
            }
            AuthError::UnexpectedTypeId { expected, actual } => {
                write!(
                    f,
                    "认证挑战 type_id 不匹配：期望 {expected:#x}，实际 {actual:#x}"
                )
            }
        }
    }
}

impl core::error::Error for AuthError {}

fn option_str_capacity_(text: Option<&str>) -> usize {
    match text {
        Some(text) => 5usize + text.len(),
        None => 1usize,
    }
}

fn challenge_capacity_<A: Allocator>(challenge: &AuthChallenge<A>) -> usize {
    let scopes_capacity = {
        let mut total = 5usize;
        for scope in challenge.scopes_.iter() {
            total += 5usize + scope.as_str().len();
        }
        total
    };
    5usize
        + 5usize
        + option_str_capacity_(challenge.realm())
        + scopes_capacity
        + option_str_capacity_(challenge.scheme())
        + option_str_capacity_(challenge.login_location())
}

/// 把 `AuthChallenge` 编码为 `Auth_Challenge` 头的对象值。
pub fn auth_challenge_to_header_val<A: Allocator + Clone>(
    challenge: &AuthChallenge<A>,
    alloc: A,
) -> Result<HeaderVal<A>, AuthError> {
    let expected = <AuthChallenge<A> as TrHasTypeId>::TYPE_ID_32;
    let capacity = challenge_capacity_(challenge);
    let data = encode_value_to_vec_(challenge, alloc, capacity).map_err(AuthError::Encode)?;
    Ok(HeaderVal::from_obj(expected, data))
}

/// 从 `Auth_Challenge` 头对象值解出挑战（同 allocator）。
pub fn auth_challenge_from_header_val<A: Allocator + Clone>(
    val: &HeaderVal<A>,
    alloc: A,
) -> Result<AuthChallenge<A>, AuthError> {
    auth_challenge_from_header_val_in(val, alloc)
}

/// 从任意 allocator 的 `Auth_Challenge` 头对象值解出目标 allocator 的挑战。
pub fn auth_challenge_from_header_val_in<B: Allocator, A: Allocator + Clone>(
    val: &HeaderVal<B>,
    alloc: A,
) -> Result<AuthChallenge<A>, AuthError> {
    auth_challenge_from_header_value_in(val, alloc)
}

/// 从任意 `TrNumOrObj` 头值解出认证挑战。
///
/// 头表实现的 `Val` 不一定等于具体 `HeaderVal`，但标准头表的对象值仍满足
/// [`TrNumOrObj`]；本函数把该协议视图解析成目标 allocator 上的
/// [`AuthChallenge`]。
///
/// Decode an authentication challenge from any `TrNumOrObj` header value. A header map's
/// stored `Val` need not be the concrete `HeaderVal`, but standard object values still
/// satisfy [`TrNumOrObj`]; this function decodes that protocol view into a challenge on
/// the target allocator.
///
/// # Examples
///
/// ```
/// use abs_mptp::auth::AuthChallengeError;
/// use std::alloc::Global;
/// use mptp_wire::auth::{
///     AuthChallenge, auth_challenge_from_header_value_in,
///     auth_challenge_to_header_val,
/// };
///
/// let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global);
/// let val = auth_challenge_to_header_val(&challenge, Global).expect("应能编码");
/// let decoded = auth_challenge_from_header_value_in(&val, Global).expect("应能解码");
/// assert_eq!(decoded.error(), AuthChallengeError::MissingToken);
/// ```
pub fn auth_challenge_from_header_value_in<V, A>(
    val: &V,
    alloc: A,
) -> Result<AuthChallenge<A>, AuthError>
where
    V: TrNumOrObj,
    A: Allocator + Clone,
{
    let expected = <AuthChallenge<A> as TrHasTypeId>::TYPE_ID_32;
    let obj = val
        .try_as_obj()
        .map_err(|_| AuthError::NotObject { expected })?;
    if obj.type_id() != expected {
        return Err(AuthError::UnexpectedTypeId {
            expected,
            actual: obj.type_id(),
        });
    }
    decode_value_from_bytes_::<A, AuthChallenge<A>>(obj.data(), alloc).map_err(AuthError::Decode)
}
