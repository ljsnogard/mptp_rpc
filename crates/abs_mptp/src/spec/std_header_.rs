//! 标准头：两端都必须认识的键与值，以及头表本身的契约。
//!
//! 键值按区段划分，用户自定义与协议保留互不干扰：
//!
//! - `0x00`–`0x9F`：用户自定义；
//! - `0xA0`–`0xAF`：两端通用的标准头（`Body_Size`、`Body_Transfer`……）；
//! - `0xB0`–`0xCF`：客户端常用的标准请求头；
//! - `0xD0`–`0xFF`：服务端常用的标准响应头。
//!
//! [`StdHeaderKey`] / [`StdHeaderVal`] 只接受**唯一白名单**中登记的编码；白名单就是它们
//! `TryFrom<u16>` 实现里的 `match`（全部标准常量 + 仓库中用到的具体值）。其余 `u16` 在
//! `TryFrom<u16>` 处被拒绝；新增合法值时只改那一处 `match`，方法与常量不变。
//!
//! # `std_header_`: standard headers
//!
//! The keys and values both ends must understand, plus the contract of the header map.
//! Ranges keep user extensions and protocol reservations apart: `0x00`–`0x9F` is
//! user-defined, `0xA0`–`0xAF` is the shared standard set, `0xB0`–`0xCF` holds client
//! request headers and `0xD0`–`0xFF` holds server response headers.
//!
//! [`StdHeaderKey`] / [`StdHeaderVal`] accept only the codes registered in their single
//! allowlist — the `match` inside each `TryFrom<u16>` impl (all standard constants plus
//! the concrete values used in the repository). Every other `u16` is rejected by
//! `TryFrom<u16>`; adding a valid value only requires editing that one `match`.

use core::{borrow::Borrow, fmt};

use crate::x_deps::funty;

/// 非法的标准头键 / 头值编码。
///
/// `StdHeaderKey` / `StdHeaderVal` 的合法值来自各自唯一的硬编码白名单；白名单之外
/// 的 `u16` 在 `TryFrom<u16>` 处被拒绝，并携带原始编码。
///
/// An invalid standard header key / value code. The valid values come from the single
/// hard-coded allowlists; any other `u16` is rejected by `TryFrom<u16>` with the raw code.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::StdHeaderKey;
///
/// assert!(StdHeaderKey::try_from(0xA1).is_ok());
/// let error = StdHeaderKey::try_from(0x42).expect_err("0x42 未登记");
/// assert_eq!(error.code(), 0x42);
/// assert!(error.to_string().contains("0x0042"));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidStdHeaderCode {
    code_: u16,
}

impl InvalidStdHeaderCode {
    const fn new_(code: u16) -> Self {
        InvalidStdHeaderCode { code_: code }
    }

    /// 非法的原始 `u16` 编码。
    ///
    /// The invalid raw `u16` code.
    pub const fn code(self) -> u16 {
        self.code_
    }
}

impl fmt::Display for InvalidStdHeaderCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "非法的标准头编码：{:#06x}", self.code_)
    }
}

impl core::error::Error for InvalidStdHeaderCode {}

/// 头键的语义输入视图。
///
/// 标准数字键与自定义数字键统一用 [`Num`](Self::Num)，自定义文本键用
/// [`Text`](Self::Text)。它只借用调用方数据，不携带 allocator；头表实现负责映射到自己的
/// 存储键类型。
///
/// A borrowed semantic view of a header key. Standard and custom numeric keys use
/// [`Num`](Self::Num), while custom textual keys use [`Text`](Self::Text). The view borrows
/// caller data and carries no allocator; the header map maps it to its own stored key type.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::{HeaderKeyRef, StdHeaderKey};
///
/// let standard: HeaderKeyRef<'_> = HeaderKeyRef::from(StdHeaderKey::Cookie);
/// assert_eq!(standard, HeaderKeyRef::Num(StdHeaderKey::Cookie));
///
/// let custom = HeaderKeyRef::from("x-custom");
/// assert_eq!(custom, HeaderKeyRef::Text("x-custom"));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeaderKeyRef<'a> {
    /// 数字键；标准键与已登记的自定义数字键均使用这一形态。
    Num(StdHeaderKey),

    /// 文本键；用于自定义头。
    Text(&'a str),
}

impl<'a> From<StdHeaderKey> for HeaderKeyRef<'a> {
    fn from(value: StdHeaderKey) -> Self {
        HeaderKeyRef::Num(value)
    }
}

impl<'a> From<&'a str> for HeaderKeyRef<'a> {
    fn from(value: &'a str) -> Self {
        HeaderKeyRef::Text(value)
    }
}

/// 头值的语义输入视图。
///
/// 已登记数字值、普通数字、文本值与已经编码的对象值分别用 [`Std`](Self::Std)、
/// [`Num`](Self::Num)、[`Text`](Self::Text) 与 [`Obj`](Self::Obj) 表达。所有字节只借用
/// 调用方数据；头表实现使用自己的 allocator 构造存储值。
///
/// A borrowed semantic view of a header value. Registered numeric, plain numeric, textual
/// and already encoded object values use [`Std`](Self::Std), [`Num`](Self::Num),
/// [`Text`](Self::Text) and [`Obj`](Self::Obj). All bytes are borrowed from the caller; the
/// header map constructs its stored value with its own allocator.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::{HeaderValueRef, StdHeaderVal};
///
/// let number = HeaderValueRef::from(StdHeaderVal::Body_Transfer_Chunked);
/// assert_eq!(number, HeaderValueRef::Std(StdHeaderVal::Body_Transfer_Chunked));
/// let text = HeaderValueRef::from("application/json");
/// assert_eq!(text, HeaderValueRef::Text("application/json"));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeaderValueRef<'a> {
    /// MPTP 标准键值
    Std(StdHeaderVal),

    /// 普通的数值（例如长度、数量等）
    Num(u16),

    /// 文本值；由头表按自己的表示编码。
    Text(&'a str),

    /// 已按逻辑类型编码的对象值；由头表复制到自己的存储。
    Obj {
        /// 逻辑类型的 `u32` 指纹。
        type_id: u32,
        /// MessagePack 编码后的字节流。
        data: &'a [u8],
    },
}

impl<'a> From<StdHeaderVal> for HeaderValueRef<'a> {
    fn from(value: StdHeaderVal) -> Self {
        HeaderValueRef::Std(value)
    }
}

impl<'a> From<&'a str> for HeaderValueRef<'a> {
    fn from(value: &'a str) -> Self {
        HeaderValueRef::Text(value)
    }
}

/// MPTP 的头表。
///
/// 同一个头键可以关联**多个值**，这与 HTTP 中同名头可以重复出现的语义一致。键的集合顺序
/// 无语义，但同一键下的值保留插入 / 线上出现的顺序；遍历时每个值都作为独立的键值对交出。
///
/// 它是**值语义**的：查找只借出值，因此实现者可以是一个便宜的句柄（例如 `Arc<...>` 的
/// 包装），不必在这里做深拷贝。
///
/// The MPTP header map. A key may be associated with **multiple values**, matching the
/// ability of HTTP headers to repeat. Key order is insignificant, while the order of the
/// values under one key is preserved; iteration yields every value as its own key/value
/// pair.
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::{
///     HeaderKeyRef, StdHeaderKey, TrHeaders, TrNumOrObj, TrTypedEnvelope,
/// };
///
/// struct EmptyObj;
///
/// impl TrTypedEnvelope for EmptyObj {
///     fn type_id(&self) -> u32 {
///         0u32
///     }
///
///     fn data(&self) -> &[u8] {
///         &[]
///     }
/// }
///
/// enum Value {
///     Num(u16),
///     Obj(EmptyObj),
/// }
///
/// impl TrNumOrObj for Value {
///     type NumType = u16;
///     type ObjType = EmptyObj;
///
///     fn try_as_num(&self) -> Result<&u16, &EmptyObj> {
///         match self {
///             Value::Num(num) => Result::Ok(num),
///             Value::Obj(obj) => Result::Err(obj),
///         }
///     }
///
///     fn try_as_obj(&self) -> Result<&EmptyObj, &u16> {
///         match self {
///             Value::Num(num) => Result::Err(num),
///             Value::Obj(obj) => Result::Ok(obj),
///         }
///     }
///
///     fn try_match_num(self) -> Result<u16, EmptyObj> {
///         match self {
///             Value::Num(num) => Result::Ok(num),
///             Value::Obj(obj) => Result::Err(obj),
///         }
///     }
///
///     fn try_match_obj(self) -> Result<EmptyObj, u16> {
///         match self {
///             Value::Num(num) => Result::Err(num),
///             Value::Obj(obj) => Result::Ok(obj),
///         }
///     }
/// }
///
/// struct EmptyHeaders;
///
/// impl TrHeaders for EmptyHeaders {
///     type Key = StdHeaderKey;
///     type Val = Value;
///
///     fn try_get_headers(
///         &self,
///         _key: HeaderKeyRef<'_>,
///     ) -> Option<impl Iterator<Item = &Self::Val>> {
///         Option::<core::iter::Empty<&Value>>::None
///     }
///
///     fn len(&self) -> usize {
///         0usize
///     }
///
///     fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)> {
///         core::iter::empty()
///     }
/// }
///
/// let headers = EmptyHeaders;
/// assert!(headers.try_get_std_header(StdHeaderKey::Cookie).is_none());
/// ```
pub trait TrHeaders {
    /// 头的键类型。
    ///
    /// 它可以是数字键、字符串键或自定义键；查询通过语义输入 [`HeaderKeyRef`] 进行，
    /// 不要求调用方能构造这个存储键类型。
    ///
    /// The header key type. It may be numeric, string-based, or otherwise user-defined;
    /// lookups use the semantic [`HeaderKeyRef`], so callers need not construct this
    /// stored key type.
    type Key: TrNumOrStr<NumType: Copy + Into<u16>>;

    /// 头的值类型。
    ///
    /// 简单标准头的值是数字；复杂值用 [`TrTypedEnvelope`] 承载 MessagePack 编码的字节流。
    ///
    /// The header value type. Simple standard-header values are numbers; complex values
    /// travel as a MessagePack-encoded byte stream inside a [`TrTypedEnvelope`].
    type Val: TrNumOrObj<NumType: Copy + Into<u16>>;

    /// 按键查询该键下的**全部值**；键不存在时返回 `None`。
    ///
    /// `HeaderKeyRef::Num` 同时表达标准数字键与自定义数字键，`HeaderKeyRef::Text`
    /// 表达自定义文本键。返回的迭代器按该键下值的存储顺序产出。
    ///
    /// Look up every value of a key; `None` when the key is absent. `HeaderKeyRef::Num`
    /// covers both standard and custom numeric keys, while `HeaderKeyRef::Text` covers
    /// custom textual keys. The iterator yields values in stored order.
    fn try_get_headers(&self, key: HeaderKeyRef<'_>) -> Option<impl Iterator<Item = &Self::Val>>;

    /// 按标准头键查询该键下的**全部值**；键不存在时返回 `None`。
    ///
    /// 这是 [`TrHeaders::try_get_headers`] 的标准键便利入口。
    ///
    /// Look up every value of a standard header key; `None` when the key is absent.
    /// This is the standard-key convenience form of [`TrHeaders::try_get_headers`].
    fn try_get_std_headers(&self, key: StdHeaderKey) -> Option<impl Iterator<Item = &Self::Val>> {
        self.try_get_headers(HeaderKeyRef::from(key))
    }

    /// 按标准头键取第一个值；键不存在时返回 `None`。
    ///
    /// 这是单值便利入口；需要全部值请用 [`TrHeaders::try_get_std_headers`]。重复的单值语义
    /// 标准头由上层决定如何处理，本方法固定取第一个。
    ///
    /// Look up the first value of a standard header key; `None` when the key is absent.
    /// Use [`TrHeaders::try_get_std_headers`] for all values. Duplicate single-valued
    /// standard headers are handled by the caller; this method always takes the first.
    fn try_get_std_header(&self, key: StdHeaderKey) -> Option<&Self::Val> {
        let mut values = self.try_get_std_headers(key)?;
        values.next()
    }

    /// 按键取第一个值；键不存在时返回 `None`。
    ///
    /// Look up the first value of a key; `None` when the key is absent.
    fn try_get_header(&self, key: HeaderKeyRef<'_>) -> Option<&Self::Val> {
        let mut values = self.try_get_headers(key)?;
        values.next()
    }

    /// 头表中的**键值对总数**：同键多个值时每个值各计一条，与线上 map 的 entry 数一致。
    ///
    /// The total number of key/value pairs: every value under a repeated key counts once,
    /// matching the wire map's entry count.
    fn len(&self) -> usize;

    /// 按线上写出顺序遍历全部键值对。
    ///
    /// 同一键下的多个值会依次作为独立的键值对产出，键在每一对中重复出现。键的顺序与值在
    /// 同一键下的顺序共同决定线上顺序。
    ///
    /// Borrow every key/value pair in iteration order; this is also the order the wire
    /// writer emits them in. Every value under a repeated key is emitted as its own pair,
    /// repeating the key.
    fn iter(&self) -> impl Iterator<Item = (&Self::Key, &Self::Val)>;

    /// 头表是否为空（默认按 [`len`](Self::len) 判断）。
    ///
    /// Whether the header map is empty (defaults to `len == 0`).
    fn is_empty(&self) -> bool {
        self.len() == 0usize
    }
}

/// 可变的 MPTP 头表：在 [`TrHeaders`] 之上补出追加、替换、删除。
///
/// A mutable MPTP header map: [`TrHeaders`] plus append / replace / remove.
pub trait TrHeadersMut
where
    Self: TrHeaders,
{
    /// 替换或删除某个键时交出的全部旧值。
    ///
    /// The owned old values handed over when a key is replaced or removed.
    type OwnedValues: IntoIterator<Item = Self::Val>;

    /// 向该键追加一个值：同键已有值时保留旧值，新值追加到该键值序列末尾。
    ///
    /// 调用方只提供语义键/值输入；实现者用自身的键值表示与 allocator 完成构造。
    ///
    /// Append one value to a key, keeping any existing values and appending the new one
    /// at the end of that key's sequence. Callers provide semantic key/value inputs; the
    /// implementation constructs its own stored key and value with its own allocator.
    fn add_header(&mut self, key: HeaderKeyRef<'_>, value: HeaderValueRef<'_>);

    /// 用单个值替换该键的全部旧值，返回被替换的全部旧值（若该键原本存在）。
    ///
    /// Replace every existing value of a key with one value, returning all replaced old
    /// values when the key existed.
    fn set_header(
        &mut self,
        key: HeaderKeyRef<'_>,
        value: HeaderValueRef<'_>,
    ) -> Option<Self::OwnedValues>;

    /// 删除该键及其全部值，返回被删除的全部旧值（若该键原本存在）。
    ///
    /// Remove a key and every value under it, returning all removed values when the key
    /// existed.
    fn remove_header(&mut self, key: HeaderKeyRef<'_>) -> Option<Self::OwnedValues>;
}

/// 两端都必须认识的标准头键。
///
/// 取值区段见模块文档；`0x00`–`0x9F` 留给用户自定义。`TryFrom<u16>` 只接受
/// `StdHeaderKey::try_from` 中唯一清单登记的标准键与已用到的自定义键，其余 `u16` 一律
/// 非法；新增合法值只需把该键追加到那份清单。
///
/// The standard header keys both ends must understand. See the module docs for the key
/// ranges; `0x00`–`0x9F` is reserved for user extensions. `TryFrom<u16>` accepts only the
/// standard keys and registered custom keys listed in the single allowlist inside
/// `StdHeaderKey::try_from`; every other `u16` is rejected, and adding a new valid value
/// only requires extending that list.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct StdHeaderKey(u16);

#[rustfmt::skip]
#[allow(non_upper_case_globals)]
impl StdHeaderKey {
    //-------------------------------------------------------------------------
    // 两端端常用的标准响应头 0x00-0x9F 是用户自定义的，0xA0 后是协议保留的
    //-------------------------------------------------------------------------

    /// 保留
    pub const Reserved    : StdHeaderKey = StdHeaderKey::new(0xA0);

    /// 请求体或者回复体中的数据长度，值类型应该是能转成数字的字符串
    pub const Body_Size   : StdHeaderKey = StdHeaderKey::new(Self::Reserved.0 + 0x01);

    /// 请求体或者回复体中的数据 MIME 类型
    pub const Body_Type   : StdHeaderKey = StdHeaderKey::new(Self::Reserved.0 + 0x02);

    /// 进一步指明数据期待的反序列化类型，值类型应该是一个字符串，常用 UUID 或者 Hex
    pub const Data_Type_Id: StdHeaderKey = StdHeaderKey::new(Self::Reserved.0 + 0x03);

    /// 指明本报文创建的日期和时间，值类型应该是关于日期的字符串
    pub const Created_At  : StdHeaderKey = StdHeaderKey::new(Self::Reserved.0 + 0x04);

    /// 报文体的**传输方式**。取值见 [`StdHeaderVal::Body_Transfer_Chunked`]。
    ///
    /// 它与 `Body_Size` 是**互斥**的两种声明，接收方靠「哪个头在场」唯一地判断体是
    /// 定长还是分块，不靠猜：
    ///
    /// - `Body_Size` 在场 = 定长，体恰好那么多字节；
    /// - 本头取 `Chunked` = 分块，总长不写在头里，由块自带的长度前缀给出；
    /// - 两者都不在场 = 本条报文没有体；
    /// - 两者同时在场 = 协议违规（无法判定该按哪种方式切分后续字节）。
    pub const Body_Transfer: StdHeaderKey = StdHeaderKey::new(Self::Reserved.0 + 0x05);

    //-------------------------------------------------------------------------
    // 客户端常用的标准请求头 0xB0 - 0xCF 保留了 32 个位置供扩展
    //-------------------------------------------------------------------------

    /// 标识客户端的应用程序类型、操作系统、浏览器版本等信息。
    pub const User_Agent    : StdHeaderKey = StdHeaderKey::new(0xB0);

    /// 告知服务器客户端能够处理的内容类型（MIME 类型），例如 application/json。
    pub const Accept        : StdHeaderKey = StdHeaderKey::new(Self::User_Agent.0 + 0x01);

    /// 携带身份认证凭证（如 JWT Token、Basic 认证）
    pub const Authorization : StdHeaderKey = StdHeaderKey::new(Self::User_Agent.0 + 0x02);

    /// 携带服务器之前通过 Set-Cookie 指令存储在客户端的状态信息
    pub const Cookie        : StdHeaderKey = StdHeaderKey::new(Self::User_Agent.0 + 0x03);

    pub const Forwarded     : StdHeaderKey = StdHeaderKey::new(Self::User_Agent.0 + 0x04);

    //-------------------------------------------------------------------------
    // 服务端常用的标准响应头，0xD0 - 0xFF 保留了 48 个位置供扩展
    //-------------------------------------------------------------------------

    /// 标识服务器软件的名称和版本信息
    pub const Server       : StdHeaderKey = StdHeaderKey::new(0xD0);

    /// 用于重定向，告知客户端新的资源地址，值类型应该是路径或者 URI
    pub const Location     : StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x01);

    /// 指明所请求资源的最后修改时间，值类型应该是关于日期的字符串
    pub const Last_Modified: StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x02);

    /// 服务器通过此字段向客户端设置 Cookie
    pub const Set_Cookie   : StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x03);

    /// 资源的唯一标识符（实体标签），用于缓存验证
    pub const ETag         : StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x04);

    /// 控制缓存行为（如缓存时长、是否可缓存），如：`Cache-Control: max-age=3600`
    pub const Cache_Ctrl   : StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x05);

    /// 指明响应内容的过期日期和时间，如：`Expires: Wed, 21 Oct 2023 07:28:00 GMT`
    pub const Expires      : StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x06);

    /// 结构化认证挑战：服务端在 401/403 响应中引导客户端重新认证或补充权限。
    ///
    /// 值应为 `HeaderVal::Obj`，载荷是 MessagePack 编码的 `AuthChallenge`：包含错误分类
    /// （`MissingToken` / `InvalidToken` / `InsufficientScope`）、可选 `realm` / `scheme` /
    /// `login_location` 与 `scopes` 列表。挑战中不得包含 token、密码或内部存储 id。
    ///
    /// Structured authentication challenge carried in 401/403 responses. Its value is an
    /// object header whose MessagePack payload describes the error class, optional realm,
    /// scheme, login location and required scopes; it never contains a token.
    pub const Auth_Challenge: StdHeaderKey = StdHeaderKey::new(Self::Server.0 + 0x07);

    pub const ALL_STD_KEYS: [StdHeaderKey; 18] = [
        StdHeaderKey::Body_Size,
        StdHeaderKey::Body_Type,
        StdHeaderKey::Data_Type_Id,
        StdHeaderKey::Created_At,
        StdHeaderKey::Body_Transfer,
        StdHeaderKey::User_Agent,
        StdHeaderKey::Accept,
        StdHeaderKey::Authorization,
        StdHeaderKey::Cookie,
        StdHeaderKey::Forwarded,
        StdHeaderKey::Server,
        StdHeaderKey::Location,
        StdHeaderKey::Last_Modified,
        StdHeaderKey::Set_Cookie,
        StdHeaderKey::ETag,
        StdHeaderKey::Cache_Ctrl,
        StdHeaderKey::Expires,
        StdHeaderKey::Auth_Challenge,
    ];
}

impl StdHeaderKey {
    /// 内部常量构造；外部必须经 [`TryFrom<u16>`] 走白名单校验。
    ///
    /// Internal const constructor; external callers must use [`TryFrom<u16>`] so the
    /// allowlist is enforced.
    const fn new(code: u16) -> Self {
        StdHeaderKey(code)
    }

    pub const fn into_inner(self) -> u16 {
        self.0
    }

    /// 借用内部 `u16`，不复制。
    ///
    /// Borrow the inner `u16` without copying.
    pub const fn as_u16(&self) -> &u16 {
        &self.0
    }
}

impl TryFrom<u16> for StdHeaderKey {
    type Error = InvalidStdHeaderCode;

    /// 按唯一白名单构造头键：只接受下方 `match` 中列出的标准键与已登记自定义键，
    /// 其余 `u16` 一律非法；新增值只需改这一处 `match`。
    ///
    /// Build a header key from the single allowlist: only the standard constants and the
    /// registered custom numeric keys in this `match` are accepted; every other `u16` is
    /// rejected. New valid values only require editing this `match`.
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match StdHeaderKey(value) {
            StdHeaderKey::Reserved
            | StdHeaderKey::Body_Size
            | StdHeaderKey::Body_Type
            | StdHeaderKey::Data_Type_Id
            | StdHeaderKey::Created_At
            | StdHeaderKey::Body_Transfer
            | StdHeaderKey::User_Agent
            | StdHeaderKey::Accept
            | StdHeaderKey::Authorization
            | StdHeaderKey::Cookie
            | StdHeaderKey::Forwarded
            | StdHeaderKey::Server
            | StdHeaderKey::Location
            | StdHeaderKey::Last_Modified
            | StdHeaderKey::Set_Cookie
            | StdHeaderKey::ETag
            | StdHeaderKey::Cache_Ctrl
            | StdHeaderKey::Expires
            | StdHeaderKey::Auth_Challenge
            // 仓库中已使用的自定义数字键：测试夹具、405 的 Allow(0x9E) 与 Head 自省的
            // Available_Methods(0x9F) 临时结构头。
            | StdHeaderKey(0x01)
            | StdHeaderKey(0x05)
            | StdHeaderKey(0x9E)
            | StdHeaderKey(0x9F)
            | StdHeaderKey(0x1234) => Result::Ok(StdHeaderKey(value)),
            _ => Result::Err(InvalidStdHeaderCode::new_(value)),
        }
    }
}

impl From<StdHeaderKey> for u16 {
    fn from(value: StdHeaderKey) -> Self {
        value.0
    }
}

/// 标准头的数字取值：协议赋予固定含义的标准值。
///
/// 大多数头的值都是自由文本（资源位置、MIME 类型、日期……），只有协议赋予固定含义的
/// 少数取值才需要这里的常量——例如 [`StdHeaderVal::Body_Transfer_Chunked`]。
/// `TryFrom<u16>` 只接受唯一清单中登记的值，其余 `u16` 一律非法；新增合法值只需把该值
/// 追加到那份清单。
///
/// The numeric values of standard headers: protocol-fixed standard values plus numeric
/// header values that have appeared in the repository. Most headers carry free text; only
/// a few take one of these enumerated constants, such as
/// [`StdHeaderVal::Body_Transfer_Chunked`]. `TryFrom<u16>` accepts only the values
/// registered in the single allowlist; every other `u16` is rejected, and adding a new
/// valid value only requires extending that list.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct StdHeaderVal(u16);

#[rustfmt::skip]
#[allow(non_upper_case_globals)]
impl StdHeaderVal {

    /// `Body_Type` 的标准取值：体是 MessagePack。
    ///
    /// The standard `Body_Type` value: the body is MessagePack.
    pub const Mime_Body_Type_MsgPack: StdHeaderVal = StdHeaderVal(0x01);

    /// `Body_Type` 的标准取值：体是 JSON。
    ///
    /// The standard `Body_Type` value: the body is JSON.
    pub const Mime_Body_Type_Json   : StdHeaderVal = StdHeaderVal(0x02);

    /// 表明客户端支持 Cookie
    ///
    /// Declare that the client supportes Cookies
    pub const User_Cookie_Client    : StdHeaderVal = StdHeaderVal(0x10);

    /// 表明客户端的主要目的是代理
    ///
    /// Signals that the client's main purpose is proxying.
    pub const User_Proxy_Client     : StdHeaderVal = StdHeaderVal(0x11);

    /// `Body_Transfer` 的标准取值：报文体按**分块**方式传输。
    ///
    /// 每个块自带 2 字节大端长度前缀，以长度 `0` 的块结束；总长不写在 `Body_Size` 里。
    ///
    /// The standard `Body_Transfer` value: the body is transferred in **chunks**. Each
    /// chunk carries its own 2-byte big-endian length prefix and a zero-length chunk ends
    /// the body; the total length is not declared in `Body_Size`.
    pub const Body_Transfer_Chunked : StdHeaderVal = StdHeaderVal(0x20);
}

impl StdHeaderVal {
    /// 取出数值形态。
    ///
    /// The numeric representation.
    pub const fn into_inner(self) -> u16 {
        self.0
    }

    /// 借用内部 `u16`，不复制。
    ///
    /// Borrow the inner `u16` without copying.
    pub const fn as_u16(&self) -> &u16 {
        &self.0
    }
}

impl TryFrom<u16> for StdHeaderVal {
    type Error = InvalidStdHeaderCode;

    /// 按唯一白名单构造头值：只接受下方 `match` 中列出的标准值常量与仓库中出现过
    /// 的数字头值，其余 `u16` 一律非法；新增合法值只需改这一处 `match`。
    ///
    /// Build a header value from the single allowlist: only the standard constants and the
    /// numeric header values that have appeared in the repository (listed in this `match`)
    /// are accepted; every other `u16` is rejected. New valid values only require editing
    /// this `match`.
    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match StdHeaderVal(value) {
            StdHeaderVal::Mime_Body_Type_MsgPack
            | StdHeaderVal::Mime_Body_Type_Json
            | StdHeaderVal::User_Cookie_Client
            | StdHeaderVal::User_Proxy_Client
            | StdHeaderVal::Body_Transfer_Chunked
            // 仓库中已使用的具体数字头值：测试夹具里的长度、类型码与自定义值。
            | StdHeaderVal(0x00)
            | StdHeaderVal(0x03)
            | StdHeaderVal(0x04)
            | StdHeaderVal(0x05)
            | StdHeaderVal(0x07)
            | StdHeaderVal(0x08)
            | StdHeaderVal(0x09)
            | StdHeaderVal(0x0A)
            | StdHeaderVal(0x0C)
            | StdHeaderVal(0x0E)
            | StdHeaderVal(0x03E7)
            | StdHeaderVal(0x1234)
            => Result::Ok(StdHeaderVal(value)),
            _ => Result::Err(InvalidStdHeaderCode::new_(value)),
        }
    }
}

impl From<StdHeaderVal> for u16 {
    fn from(value: StdHeaderVal) -> Self {
        value.0
    }
}

/// 头键的「数字或字符串」表示。
///
/// 键保留字符串形态：用户自定义的键仍然可以写成文本；值则改用 [`TrNumOrObj`]。
///
/// The numeric-or-string representation of a header key. Keys may still be textual;
/// values use [`TrNumOrObj`] instead.
pub trait TrNumOrStr {
    /// 数字形态的标量类型。
    type NumType: funty::Unsigned;

    /// 字符串形态的类型。
    type StrType: Borrow<str>;

    fn try_as_num(&self) -> Result<&Self::NumType, &str>;

    fn try_as_str(&self) -> Result<&str, &Self::NumType>;

    /// 按数字取用；字符串形态原样返回。
    fn try_match_num(self) -> Result<Self::NumType, Self::StrType>;

    /// 按字符串取用；数字形态原样返回。
    fn try_match_str(self) -> Result<Self::StrType, Self::NumType>;
}

/// 头值的「数字或对象」表示。
///
/// 简单的标准头取值（`Body_Size`、`Body_Transfer`……）用数字；复杂取值（例如 Cookie）
/// 不再写成文本，而是按 MessagePack 编码成字节流，并随字节流携带逻辑类型的 `type_id`。
/// 后者由 [`TrTypedEnvelope`] 描述，`type_id` 取 `abs_denco` 的 `TrHasTypeId` 生成值。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::{TrNumOrObj, TrTypedEnvelope};
///
/// struct Envelope {
///     type_id_: u32,
///     data_: &'static [u8],
/// }
///
/// impl TrTypedEnvelope for Envelope {
///     fn type_id(&self) -> u32 { self.type_id_ }
///     fn data(&self) -> &[u8] { self.data_ }
/// }
///
/// enum Value {
///     Num(u16),
///     Obj(Envelope),
/// }
///
/// impl TrNumOrObj for Value {
///     type NumType = u16;
///     type ObjType = Envelope;
///
///     fn try_as_num(&self) -> Result<&u16, &Envelope> {
///         match self {
///             Value::Num(num) => Ok(num),
///             Value::Obj(obj) => Err(obj),
///         }
///     }
///
///     fn try_as_obj(&self) -> Result<&Envelope, &u16> {
///         match self {
///             Value::Num(num) => Err(num),
///             Value::Obj(obj) => Ok(obj),
///         }
///     }
///
///     fn try_match_num(self) -> Result<u16, Envelope> {
///         match self {
///             Value::Num(num) => Ok(num),
///             Value::Obj(obj) => Err(obj),
///         }
///     }
///
///     fn try_match_obj(self) -> Result<Envelope, u16> {
///         match self {
///             Value::Num(num) => Err(num),
///             Value::Obj(obj) => Ok(obj),
///         }
///     }
/// }
///
/// let num = Value::Num(7);
/// assert_eq!(num.try_match_num().ok(), Some(7u16));
///
/// let obj = Value::Obj(Envelope { type_id_: 0x1234, data_: &[0xC0] });
/// assert_eq!(obj.try_match_obj().ok().map(|e| e.type_id()), Some(0x1234));
/// ```
///
/// The numeric-or-object representation of a header value. Simple standard-header values
/// are numbers; complex values are MessagePack byte streams tagged with a logical
/// `type_id`.
pub trait TrNumOrObj {
    /// 数字形态的标量类型。
    type NumType: funty::Unsigned;

    /// 对象形态的封装类型。
    type ObjType: TrTypedEnvelope;

    /// 借成 `NumOrObj`；对象形态只借出其字节流，不复制存储。
    fn try_as_num(&self) -> Result<&Self::NumType, &Self::ObjType>;

    fn try_as_obj(&self) -> Result<&Self::ObjType, &Self::NumType>;

    /// 按数字取用；对象形态原样返回。
    fn try_match_num(self) -> Result<Self::NumType, Self::ObjType>;

    /// 按对象取用；数字形态原样返回。
    fn try_match_obj(self) -> Result<Self::ObjType, Self::NumType>;
}

/// 一段带逻辑类型标识的 MessagePack 字节流。
///
/// `type_id` 是 `abs_denco` 的 `TrHasTypeId` 生成的 `u32` 指纹，`data` 是该类型的
/// MessagePack 编码结果。头表把它们写成一个两元素数组 `[type_id, bin]`；本 trait 只描述
/// 解出来的逻辑形状，不解析 MessagePack 本身。
///
/// # Examples
///
/// ```
/// use abs_mptp::spec::TrTypedEnvelope;
///
/// struct Envelope {
///     type_id_: u32,
///     data_: &'static [u8],
/// }
///
/// impl TrTypedEnvelope for Envelope {
///     fn type_id(&self) -> u32 { self.type_id_ }
///     fn data(&self) -> &[u8] { self.data_ }
/// }
///
/// let envelope = Envelope { type_id_: 42, data_: &[0x81, 0xA1, 0x78, 0x01] };
/// assert_eq!(envelope.type_id(), 42);
/// assert_eq!(envelope.data(), &[0x81, 0xA1, 0x78, 0x01][..]);
/// ```
///
/// A MessagePack byte stream tagged with a logical type identifier.
pub trait TrTypedEnvelope {
    /// 逻辑类型的 `u32` 指纹。
    fn type_id(&self) -> u32;

    /// MessagePack 编码后的字节流。
    fn data(&self) -> &[u8];
}

impl TrNumOrStr for StdHeaderKey {
    type NumType = u16;
    type StrType = &'static str;

    fn try_as_num(&self) -> Result<&Self::NumType, &str> {
        Result::Ok(&self.0)
    }

    fn try_as_str(&self) -> Result<&str, &Self::NumType> {
        Result::Err(&self.0)
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::StrType> {
        Result::Ok(self.0)
    }

    fn try_match_str(self) -> Result<Self::StrType, Self::NumType> {
        Result::Err(self.0)
    }
}

impl TrNumOrStr for StdHeaderVal {
    type NumType = u16;
    type StrType = &'static str;

    fn try_as_num(&self) -> Result<&Self::NumType, &str> {
        Result::Ok(&self.0)
    }

    fn try_as_str(&self) -> Result<&str, &Self::NumType> {
        Result::Err(&self.0)
    }

    fn try_match_num(self) -> Result<Self::NumType, Self::StrType> {
        Result::Ok(self.0)
    }

    fn try_match_str(self) -> Result<Self::StrType, Self::NumType> {
        Result::Err(self.0)
    }
}

#[cfg(test)]
mod tests_ {
    //! 标准头白名单的本地测试。
    //!
    //! Local tests for the standard-header allowlists.

    use super::*;

    /// 测试全部标准键常量都被唯一白名单接受且 `u16` 往返一致。
    /// Test that every standard key constant is accepted by the single allowlist and
    /// round-trips through `u16`.
    ///
    /// - 目标 / Goal：标准键常量与 `TryFrom<u16>` 白名单一致，`into_inner` /
    ///   `From<Self> for u16` / `as_u16` / `TryInto<u16>` 给出同一编码，且各常量编码互不
    ///   相同。 / Standard key constants match the `TryFrom<u16>` allowlist; `into_inner`,
    ///   `From<Self> for u16`, `as_u16` and `TryInto<u16>` agree, and all codes are distinct.
    /// - 手段 / Method：遍历本地列出的全部标准键，逐一检查数值、往返与唯一性。 /
    ///   Iterate all standard keys listed locally and check codes, round-trips and uniqueness.
    /// - 判定 / Criteria：每次 `TryFrom` 都成功并还原为同一常量；任何重复编码都会断言失败。
    ///   / Every `TryFrom` succeeds and recovers the same constant; a duplicate code fails
    ///   an assertion.
    #[test]
    fn standard_keys_roundtrip_through_allowlist_() {
        let keys = &StdHeaderKey::ALL_STD_KEYS;
        let mut seen = [0u16; StdHeaderKey::ALL_STD_KEYS.len()];
        for (index, &key) in keys.iter().enumerate() {
            let raw = key.into_inner();
            assert_eq!(u16::from(key), raw);
            assert_eq!(*key.as_u16(), raw);
            assert_eq!(
                StdHeaderKey::try_from(raw).expect("标准键必须已登记进白名单"),
                key
            );
            // 编码方向由 `From<StdHeaderKey> for u16` 提供 `TryInto<u16>`；这里显式验证该
            // blanket 实现可用，因此保留 fallible 写法并放行 clippy 的 infallible 提示。
            #[allow(clippy::unnecessary_fallible_conversions)]
            let via_try_into: u16 = key.try_into().expect("编码方向恒成功");
            assert_eq!(via_try_into, raw);
            for &previous in &seen[..index] {
                assert_ne!(previous, raw, "标准键编码必须互不相同");
            }
            seen[index] = raw;
        }
    }

    /// 测试头键白名单只接受标准键与已登记自定义键，其余编码一律拒绝。
    /// Test that the key allowlist accepts only standard keys and registered custom keys
    /// and rejects every other code.
    ///
    /// - 目标 / Goal：`StdHeaderKey::try_from` 的 `match` 是唯一权威名单；已登记自定义键
    ///   `0x01` / `0x05` / `0x9E` / `0x9F` / `0x1234` 合法，未登记编码（含未分配区）在
    ///   `TryFrom` 处失败并携带原编码。 / The `match` inside `StdHeaderKey::try_from` is
    ///   the single authority; registered custom keys `0x01`, `0x05`, `0x9E`, `0x9F`,
    ///   `0x1234` are valid, while unregistered codes (including unassigned ranges) fail
    ///   with the raw code.
    /// - 手段 / Method：对已登记键断言往返；对未登记键调用 `try_from` 并检查错误。
    ///   / Round-trip registered keys; call `try_from` on unregistered keys and inspect the
    ///   error.
    /// - 判定 / Criteria：已登记键还原为原编码；未登记键全部返回
    ///   `InvalidStdHeaderCode { code }`。 / Registered keys recover their codes; every
    ///   unregistered key returns `InvalidStdHeaderCode { code }`.
    #[test]
    fn key_allowlist_has_only_registered_codes_() {
        for raw in [0x01u16, 0x05, 0x9E, 0x9F, 0x1234] {
            let key = StdHeaderKey::try_from(raw).expect("自定义键必须已登记");
            assert_eq!(key.into_inner(), raw);
        }
        for raw in [
            0x00u16, 0x02, 0x03, 0x04, 0x06, 0x42, 0xA6, 0xAF, 0xB5, 0xCF, 0xD8, 0xFF, 0xFFFF,
        ] {
            let error = StdHeaderKey::try_from(raw).expect_err("未登记键必须被拒绝");
            assert_eq!(error.code(), raw);
        }
    }

    /// 测试头值白名单只接受标准值常量与仓库中出现过的数字头值。
    /// Test that the value allowlist accepts only the standard constants and numeric
    /// header values observed in the repository.
    ///
    /// - 目标 / Goal：5 个标准值常量与 `0x00` / `0x03` / `0x04` / `0x05` / `0x07` /
    ///   `0x08` / `0x09` / `0x0A` / `0x0C` / `0x0E` / `0x03E7` / `0x1234` 合法；其余编码
    ///   （如 `0x06`）一律非法。 / The five standard constants and `0x00`, `0x03`, `0x04`,
    ///   `0x05`, `0x07`, `0x08`, `0x09`, `0x0A`, `0x0C`, `0x0E`, `0x03E7`, `0x1234` are
    ///   valid; all other codes (such as `0x06`) are invalid.
    /// - 手段 / Method：逐一检查标准常量的 `into_inner` / `u16` 转换 / `TryFrom` 往返，
    ///   再检查已登记与未登记的数字编码。 / Check each standard constant's `into_inner`,
    ///   `u16` conversion and `TryFrom` round-trip, then inspect registered and unregistered
    ///   numeric codes.
    /// - 判定 / Criteria：合法值还原为原常量或原编码；未登记值返回
    ///   `InvalidStdHeaderCode` 且携带原编码。 / Valid values recover the constant or raw
    ///   code; unregistered values return `InvalidStdHeaderCode` carrying the raw code.
    #[test]
    fn value_allowlist_has_only_registered_codes_() {
        let standard = [
            StdHeaderVal::Mime_Body_Type_MsgPack,
            StdHeaderVal::Mime_Body_Type_Json,
            StdHeaderVal::User_Cookie_Client,
            StdHeaderVal::User_Proxy_Client,
            StdHeaderVal::Body_Transfer_Chunked,
        ];
        for &value in &standard {
            let raw = value.into_inner();
            assert_eq!(u16::from(value), raw);
            assert_eq!(*value.as_u16(), raw);
            assert_eq!(
                StdHeaderVal::try_from(raw).expect("标准值必须已登记进白名单"),
                value
            );
        }
        for raw in [
            0x00u16, 0x03, 0x04, 0x05, 0x07, 0x08, 0x09, 0x0A, 0x0C, 0x0E, 0x03E7, 0x1234,
        ] {
            let value = StdHeaderVal::try_from(raw).expect("已登记数字头值必须被接受");
            assert_eq!(value.into_inner(), raw);
        }
        for raw in [0x06u16, 0x0B, 0x0D, 0x0F, 0x12, 0x21, 0xFF, 0xFFFF] {
            let error = StdHeaderVal::try_from(raw).expect_err("未登记头值必须被拒绝");
            assert_eq!(error.code(), raw);
        }
    }

    /// 测试语义输入视图直接携带 `StdHeaderKey` / `StdHeaderVal`。
    /// Test that semantic input views carry `StdHeaderKey` / `StdHeaderVal` directly.
    ///
    /// - 目标 / Goal：`HeaderKeyRef::Num` 与 `HeaderValueRef::Std` 保存语义类型而不是裸
    ///   `u16`，转换只发生在类型边界。 / `HeaderKeyRef::Num` and `HeaderValueRef::Std`
    ///   hold semantic types rather than raw `u16`; conversion happens only at the type
    ///   boundary.
    /// - 手段 / Method：用 `From<StdHeaderKey>` / `From<StdHeaderVal>` 构造视图并与
    ///   `Num(...)` 比较。 / Build views through `From<StdHeaderKey>` / `From<StdHeaderVal>`
    ///   and compare with `Num(...)`.
    /// - 判定 / Criteria：视图等于对应的 `Num(语义值)`。 / Each view equals its
    ///   `Num(semantic value)`.
    #[test]
    fn header_refs_carry_semantic_types_() {
        assert_eq!(
            HeaderKeyRef::from(StdHeaderKey::Cookie),
            HeaderKeyRef::Num(StdHeaderKey::Cookie)
        );
        assert_eq!(
            HeaderValueRef::from(StdHeaderVal::Body_Transfer_Chunked),
            HeaderValueRef::Std(StdHeaderVal::Body_Transfer_Chunked)
        );
    }
}
