//! `mptp_cli` 的 Cookie 存储、文件读写与 `mptp_client` Cookie 插件包装。
//!
//! 本模块把 [`InMemCookiesJar`]（按 host / host-only / Domain、path、Secure 与过期时间
//! 匹配）接入 CLI 的连接状态：请求发出前由 [`MptpCookiePlugin`] 自动附加 `Cookie` 头，
//! 回复（包括 401/403 与登录响应）中的 `Set-Cookie` 自动写回 jar；同时维护一份可序列化
//! 的存活 cookie 记录，支持 `--cookie` / `--cookie-jar` 文件跨进程复用。
//!
//! # `cookies_`: cookie store, file persistence and plugin wrapper
//!
//! Wraps the in-memory jar and the standard cookie plugin, records the live cookies with
//! their host/path scope, and persists them to a small line-oriented file so the CLI can
//! reload cookies in a later invocation.

use core::time::Duration;
use std::{
    alloc::Global,
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use gen_mcf2::gen_may_cancel_future;
use mptp_client::{
    MptpCookiePlugin, MptpCookieTargetSpec, MptpPluginError, MptpRequestMeta, TrMptpCookiesPlugin,
    TrMptpElapsedClock,
    x_deps::{
        abs_cancel::{self, TrCancellationToken, TrMayCancel},
        abs_mm::CoreAlloc,
        abs_mptp::{
            cookies::{Expiration, TrCookieRequest, TrCookiesJar},
            spec::{StdHeaderKey, TrHeaders, TrHeadersMut, TrNumOrObj, TrTypedEnvelope},
        },
        mm_ptr::Shared,
        mptp_wire::{
            HeaderVal,
            cookies::{
                CookieKey, CookieRequestTarget, InMemCookiesJar, SetCookieDirective, default_path,
                domain_matches, is_ip_host, normalize_domain, normalize_path,
                set_cookie_directive_from_header_val,
            },
        },
    },
};

use crate::error::CliError;

/// cookie 文件头版本标记。
const K_COOKIE_FILE_VERSION_: &str = "mptp-cookie-v1";

/// 基于单调时钟的 elapsed 适配器。
struct CliClock_ {
    /// 构造时捕获的单调起点。
    start_: std::time::Instant,
}

impl CliClock_ {
    /// 捕获当前单调时刻作为共同基点。
    fn new_() -> Self {
        CliClock_ {
            start_: std::time::Instant::now(),
        }
    }
}

impl TrMptpElapsedClock for CliClock_ {
    fn elapsed(&self) -> Duration {
        self.start_.elapsed()
    }
}

/// cookie 键的持久化/比较身份。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum CookieKeyId_ {
    /// 数值键。
    Num(u16),
    /// 文本键。
    Text(String),
}

impl CookieKeyId_ {
    /// 从协议 CookieKey 复制身份。
    fn from_key_(key: &CookieKey<Global>) -> Self {
        match key {
            CookieKey::Num(num) => CookieKeyId_::Num(*num),
            CookieKey::Text(text) => CookieKeyId_::Text(text.as_str().to_string()),
        }
    }
}

/// 一条 cookie 的身份：键 + 生效 host + host-only + 生效 path。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct CookieIdentity_ {
    /// cookie 键身份。
    key_: CookieKeyId_,
    /// 生效 host。
    host_: String,
    /// 是否 host-only。
    host_only_: bool,
    /// 生效 path。
    path_: String,
}

/// 可用于 `--cookie-jar` 文件的一条存活 cookie 记录。
#[derive(Clone, Debug)]
struct CookieRecord_ {
    /// `Set-Cookie` 对象头的类型标识。
    type_id_: u32,
    /// `Set-Cookie` 指令的 MessagePack 载荷。
    data_: Vec<u8>,
    /// 绝对过期时间（Unix 毫秒）；会话 cookie 为 `None`。
    expires_unix_ms_: Option<u64>,
}

/// 连接级共享的 Cookie 存储。
#[derive(Clone)]
pub(crate) struct CookieStore_ {
    /// 真正执行 host/path 匹配与 Set-Cookie 应用的 jar。
    jar_: Shared<InMemCookiesJar<Global>, CoreAlloc>,
    /// 共享 elapsed 时钟。
    clock_: Shared<dyn TrMptpElapsedClock, CoreAlloc>,
    /// 存活 cookie 的可序列化记录。
    records_: Arc<Mutex<BTreeMap<CookieIdentity_, CookieRecord_>>>,
}

impl CookieStore_ {
    /// 构造一个空的 cookie 存储。
    pub(crate) fn new_() -> Self {
        let clock_ = Shared::new(CliClock_::new_(), CoreAlloc);
        CookieStore_ {
            jar_: Shared::new(InMemCookiesJar::new(Global), CoreAlloc),
            clock_,
            records_: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// 共享 jar 句柄。
    fn jar_(&self) -> Shared<InMemCookiesJar<Global>, CoreAlloc> {
        self.jar_.clone()
    }

    /// 共享 elapsed 时钟句柄。
    fn clock_(&self) -> Shared<dyn TrMptpElapsedClock, CoreAlloc> {
        self.clock_.clone()
    }

    /// 从 `--cookie` 文件加载 cookie（失败的行按 cookie 语义忽略）。
    ///
    /// 文件格式由 [`Self::save_`] 写出：`mptp-cookie-v1<TAB>host_hex<TAB>path_hex<TAB>
    /// type_id_hex<TAB>data_hex<TAB>expires_unix_ms`。`expires_unix_ms` 为空表示会话
    /// cookie；过期的条目不会被加载。
    pub(crate) async fn load_(&self, path: &Path) -> Result<(), CliError> {
        let text = fs::read_to_string(path)?;
        let now = now_unix_ms_();
        let elapsed = self.clock_.elapsed();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            if fields.next() != Some(K_COOKIE_FILE_VERSION_) {
                continue;
            }
            let (Some(host_hex), Some(path_hex), Some(type_hex), Some(data_hex)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let expires = fields
                .next()
                .filter(|field| !field.is_empty())
                .and_then(|field| field.parse::<u64>().ok());
            if expires.is_some_and(|deadline| deadline <= now) {
                continue;
            }
            let (Some(host), Some(cookie_path), Some(type_id), Some(data)) = (
                decode_hex_(host_hex).and_then(|bytes| String::from_utf8(bytes).ok()),
                decode_hex_(path_hex).and_then(|bytes| String::from_utf8(bytes).ok()),
                u32::from_str_radix(type_hex, 16u32).ok(),
                decode_hex_(data_hex),
            ) else {
                continue;
            };
            let value = HeaderVal::from_bytes(type_id, &data, Global);
            let Ok(directive) = set_cookie_directive_from_header_val(&value, Global) else {
                continue;
            };
            let Some(adjusted) = adjusted_directive_(&directive, &cookie_path, expires, now) else {
                continue;
            };
            let Ok(target) = CookieRequestTarget::from_parts(Some(&host), "/", true, Global) else {
                continue;
            };
            let _ = self.jar_.set_cookie_async(&target, elapsed, adjusted).await;
        }
        Ok(())
    }

    /// 把当前存活的 cookie 记录写入 `--cookie-jar` 文件。
    pub(crate) fn save_(&self, path: &Path) -> Result<(), CliError> {
        let now = now_unix_ms_();
        let mut out = String::new();
        {
            let records = self.records_.lock().expect("cookie 记录锁不应中毒");
            for (identity, record) in records.iter() {
                if record
                    .expires_unix_ms_
                    .is_some_and(|deadline| deadline <= now)
                {
                    continue;
                }
                out.push_str(K_COOKIE_FILE_VERSION_);
                out.push('\t');
                out.push_str(&encode_hex_(identity.host_.as_bytes()));
                out.push('\t');
                out.push_str(&encode_hex_(identity.path_.as_bytes()));
                out.push('\t');
                out.push_str(&format!("{:08x}", record.type_id_));
                out.push('\t');
                out.push_str(&encode_hex_(&record.data_));
                out.push('\t');
                if let Some(deadline) = record.expires_unix_ms_ {
                    out.push_str(&deadline.to_string());
                }
                out.push('\n');
            }
        }
        fs::write(path, out.as_bytes())?;
        Ok(())
    }

    /// 记录一个 `Set-Cookie` 对象头中的指令；供 cookie 插件在应用回复头时调用。
    fn record_header_<R>(&self, target: &R, value: &HeaderVal<Global>)
    where
        R: TrCookieRequest + ?Sized,
    {
        let Some(type_id) = value.type_id() else {
            return;
        };
        let Some(data) = value.data() else {
            return;
        };
        let Ok(directive) = set_cookie_directive_from_header_val(value, Global) else {
            return;
        };
        self.record_directive_(target, &directive, type_id, data);
    }

    /// 记录/替换一条已经解码的 `Set-Cookie` 指令。
    fn record_directive_<R>(
        &self,
        target: &R,
        directive: &SetCookieDirective<Global>,
        type_id: u32,
        data: &[u8],
    ) where
        R: TrCookieRequest + ?Sized,
    {
        let Some(identity) = directive_identity_(target, directive) else {
            return;
        };
        let mut records = self.records_.lock().expect("cookie 记录锁不应中毒");
        if directive.max_age_ms() == Some(0) {
            records.remove(&identity);
            return;
        }
        let expires = directive
            .max_age_ms()
            .map(|max_age_ms| now_unix_ms_().saturating_add(max_age_ms));
        records.insert(
            identity,
            CookieRecord_ {
                type_id_: type_id,
                data_: data.to_vec(),
                expires_unix_ms_: expires,
            },
        );
    }
}

/// 计算一条 `Set-Cookie` 指令在目标作用域下的身份（与 jar 的作用域规则一致）。
fn directive_identity_<R>(
    target: &R,
    directive: &SetCookieDirective<Global>,
) -> Option<CookieIdentity_>
where
    R: TrCookieRequest + ?Sized,
{
    if directive.is_secure() && !target.secure() {
        return None;
    }
    let target_host = target.host()?;
    if target_host.is_empty() {
        return None;
    }
    let (host, host_only) = match directive.domain() {
        Some(domain) => {
            let normalized = normalize_domain(domain, Global).ok()?;
            (normalized.as_str().to_string(), false)
        }
        None => (target_host.to_string(), true),
    };
    if !host_only {
        let is_ip = is_ip_host(target_host);
        let matched = if is_ip {
            host == target_host
        } else {
            domain_matches(target_host, &host)
        };
        if !matched {
            return None;
        }
    }
    let path = match directive.path() {
        Some(path) => normalize_path(path, Global).as_str().to_string(),
        None => normalize_path(default_path(target.path()), Global)
            .as_str()
            .to_string(),
    };
    Some(CookieIdentity_ {
        key_: CookieKeyId_::from_key_(directive.key()),
        host_: host,
        host_only_: host_only,
        path_: path,
    })
}

/// 按加载时刻剩余寿命重建一条指令，并写死生效 Path。
fn adjusted_directive_(
    directive: &SetCookieDirective<Global>,
    path: &str,
    expires_unix_ms: Option<u64>,
    now_unix_ms: u64,
) -> Option<SetCookieDirective<Global>> {
    let expiration = match directive.max_age_ms() {
        Some(_) => {
            let deadline = expires_unix_ms?;
            if deadline <= now_unix_ms {
                return None;
            }
            Expiration::MaxAge(Duration::from_millis(deadline - now_unix_ms))
        }
        None => Expiration::Session,
    };
    let mut adjusted = SetCookieDirective::new(
        directive.key().clone(),
        directive.value().clone(),
        expiration,
        directive.is_secure(),
    );
    if let Some(domain) = directive.domain() {
        adjusted = adjusted.with_domain(domain, Global);
    }
    adjusted = adjusted.with_path(path, Global);
    Some(adjusted)
}

/// 当前 Unix 毫秒时间。
fn now_unix_ms_() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0u64)
}

/// 十六进制编码。
fn encode_hex_(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2usize);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4usize)] as char);
        out.push(DIGITS[usize::from(byte & 0x0F)] as char);
    }
    out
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

/// CLI 使用的 Cookie 插件：委托标准 `MptpCookiePlugin`，并在应用 `Set-Cookie` 时
/// 同步维护可持久化的存活记录。
pub(crate) struct CliCookiePlugin_ {
    /// 标准插件，负责真正的 jar 读写。
    inner_: MptpCookiePlugin<Global, Global>,
    /// 共享记录存储。
    store_: CookieStore_,
}

impl CliCookiePlugin_ {
    /// 用共享存储、本次连接默认 host 与 secure 标志构造。
    pub(crate) fn new_(store: CookieStore_, host: Option<&str>, secure: bool) -> Self {
        let inner_ = MptpCookiePlugin::new(store.jar_(), store.clock_(), Global, host, secure);
        CliCookiePlugin_ {
            inner_,
            store_: store,
        }
    }
}

impl TrMptpCookiesPlugin for CliCookiePlugin_ {
    type Error = MptpPluginError<Global>;

    fn elapsed(&self) -> Duration {
        self.inner_.elapsed()
    }

    fn cookie_target_spec(
        &self,
        request: &MptpRequestMeta<'_>,
    ) -> Result<Option<MptpCookieTargetSpec<'_>>, Self::Error> {
        self.inner_.cookie_target_spec(request)
    }

    fn attach_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeadersMut + Send + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        self.inner_.attach_cookie_async(target, elapsed, headers)
    }

    fn apply_set_cookie_async<'f, H, Target>(
        &'f self,
        target: &'f Target,
        elapsed: Duration,
        response_headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Error>> + 'f
    where
        H: TrHeaders + Sync + ?Sized,
        Target: TrCookieRequest + Send + Sync + ?Sized,
    {
        ApplySetCookieAsync::new(self, target, elapsed, response_headers)
    }
}

/// [`CliCookiePlugin_::apply_set_cookie_async`] 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ApplySetCookie, pub(crate), new(pub(crate)))]
async fn apply_set_cookie_async_<'f, H, Target, K>(
    plugin: &'f CliCookiePlugin_,
    target: &'f Target,
    elapsed: Duration,
    response_headers: &'f H,
    cancel: K,
) -> Result<(), MptpPluginError<Global>>
where
    H: TrHeaders + Sync + ?Sized,
    Target: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken,
{
    if let Some(values) = response_headers.try_get_std_headers(StdHeaderKey::Set_Cookie) {
        for value in values {
            let Ok(obj) = value.try_as_obj() else {
                continue;
            };
            let header = HeaderVal::from_bytes(obj.type_id(), obj.data(), Global);
            plugin.store_.record_header_(target, &header);
        }
    }
    plugin
        .inner_
        .apply_set_cookie_async(target, elapsed, response_headers)
        .may_cancel_with(cancel.child_token())
        .await
}

#[cfg(test)]
mod tests_ {
    use mptp_client::x_deps::{
        abs_cancel::NonCancellableToken,
        abs_mptp::spec::StdHeaderKey,
        mptp_wire::{
            Headers,
            cookies::{
                CookieKey, CookieValue, SetCookieDirective, cookie_header_from_header_val,
                set_cookie_directive_to_header_val,
            },
        },
    };

    use super::*;

    /// 查询给定目标匹配到的 cookie 数量。
    async fn cookie_count_(store: &CookieStore_, target: &CookieRequestTarget<Global>) -> usize {
        store
            .jar_
            .get_cookies_async(target, store.clock_.elapsed())
            .await
            .expect("应能查 cookie")
            .len()
    }

    /// 把目标与指令编码成 `Set-Cookie` 头并同时写入 jar 和记录。
    async fn apply_directive_(
        store: &CookieStore_,
        target: &CookieRequestTarget<Global>,
        directive: &SetCookieDirective<Global>,
    ) {
        let value = set_cookie_directive_to_header_val(directive, Global).expect("应能编码指令");
        let mut headers = Headers::new_in(Global);
        headers.add(StdHeaderKey::Set_Cookie, value);
        store
            .jar_
            .apply_set_cookie_header_async(target, store.clock_.elapsed(), &headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("应能应用 Set-Cookie");
        let obj = headers
            .try_get_std_header(StdHeaderKey::Set_Cookie)
            .and_then(|value| value.as_obj())
            .expect("Set-Cookie 应为对象");
        store.record_header_(
            target,
            &HeaderVal::from_bytes(obj.type_id(), obj.data(), Global),
        );
    }

    /// 测试 cookie 文件保存/加载保留 host、path、Secure 与会话值。
    /// Test that cookie save/load preserves host, path, Secure and session values.
    ///
    /// - 手段：在 `example.test` 的 `/api` 路径写入一个针对 `/api` 的会话 cookie 与
    ///   一个针对 `/` 的 Max-Age cookie，保存到临时文件，在空存储中加载后检查匹配与不匹配
    ///   的请求目标。
    /// - 判断：保存文件包含两条 v1 记录；加载后 `/api` 与 `/api/v1` 能读到 `/` cookie，
    ///   只有 `/api` 及更深路径能读到窄 path cookie；`/other` 与 `other.test` 读不到。
    ///
    /// - Means: seed a jar with a session cookie scoped to `/api` and a Max-Age cookie
    ///   scoped to `/`, save to a temp file, load into an empty store and inspect
    ///   matching/non-matching targets.
    /// - Verdict: the file has two v1 records; after loading, `/api` and `/api/v1` see
    ///   the root cookie, the narrow cookie only matches `/api` and deeper, and
    ///   `/other` or `other.test` see none.
    #[compio::test]
    async fn cookie_file_roundtrip_and_scope_() {
        let store = CookieStore_::new_();
        let target = CookieRequestTarget::from_parts(Some("example.test"), "/api", true, Global)
            .expect("目标应合法");
        let narrow = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(7u16),
            Expiration::Session,
            false,
        )
        .with_path("/api", Global);
        let wide = SetCookieDirective::new(
            CookieKey::from_text("session", Global),
            CookieValue::from_num(9u16),
            Expiration::MaxAge(Duration::from_secs(60)),
            true,
        )
        .with_path("/", Global);
        apply_directive_(&store, &target, &narrow).await;
        apply_directive_(&store, &target, &wide).await;

        let path = std::env::temp_dir().join(format!("mptp_cli_cookie_{}.txt", std::process::id()));
        store.save_(&path).expect("保存 cookie 文件应成功");
        let text = fs::read_to_string(&path).expect("应能读回文件");
        let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 2usize, "应保存两条存活记录");
        assert!(
            lines
                .iter()
                .all(|line| line.starts_with(K_COOKIE_FILE_VERSION_))
        );

        let loaded = CookieStore_::new_();
        loaded.load_(&path).await.expect("加载应成功");
        let api = CookieRequestTarget::from_parts(Some("example.test"), "/api", true, Global)
            .expect("目标应合法");
        let api_v1 = CookieRequestTarget::from_parts(Some("example.test"), "/api/v1", true, Global)
            .expect("目标应合法");
        let other = CookieRequestTarget::from_parts(Some("example.test"), "/other", true, Global)
            .expect("目标应合法");
        let other_host = CookieRequestTarget::from_parts(Some("other.test"), "/api", true, Global)
            .expect("目标应合法");
        assert_eq!(cookie_count_(&loaded, &api).await, 2usize);
        assert_eq!(cookie_count_(&loaded, &api_v1).await, 2usize);
        assert_eq!(cookie_count_(&loaded, &other).await, 1usize);
        assert_eq!(cookie_count_(&loaded, &other_host).await, 0usize);
        let _ = fs::remove_file(&path);
    }

    /// 测试 Cookie 插件按目标 host/path 自动挂头且拒绝不匹配目标。
    /// Test that the cookie plugin attaches by host/path and skips non-matching targets.
    ///
    /// - 手段：在 `example.test` 写入一个 `/api` 范围的 cookie；构造 host 为
    ///   `example.test`、`secure=true` 的插件，分别对 `/api`、`/other` 目标调用
    ///   `attach_cookie_async`。
    /// - 判断：`/api` 目标得到非空 `Cookie` 对象头，`/other` 目标不产生 `Cookie` 头。
    ///
    /// - Means: set a cookie scoped to `example.test/api`, build a plugin for that host
    ///   and call attach for `/api` and `/other`.
    /// - Verdict: the `/api` target gets a Cookie header object, while `/other` gets
    ///   none.
    #[compio::test]
    async fn cookie_plugin_attaches_by_host_and_path_() {
        let store = CookieStore_::new_();
        let target = CookieRequestTarget::from_parts(Some("example.test"), "/api", true, Global)
            .expect("目标应合法");
        let directive = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(7u16),
            Expiration::Session,
            false,
        )
        .with_path("/api", Global);
        apply_directive_(&store, &target, &directive).await;

        let plugin = CliCookiePlugin_::new_(store, Some("example.test"), true);
        let api = CookieRequestTarget::from_parts(Some("example.test"), "/api/login", true, Global)
            .expect("目标应合法");
        let mut api_headers = Headers::new_in(Global);
        plugin
            .attach_cookie_async(&api, Duration::ZERO, &mut api_headers)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("挂头应成功");
        let cookie_value = api_headers
            .try_get_std_header(StdHeaderKey::Cookie)
            .expect("匹配目标应有 Cookie 头");
        let cookie_header =
            cookie_header_from_header_val(cookie_value, Global).expect("Cookie 头应为合法对象");
        assert_eq!(cookie_header.iter().count(), 1usize);
        assert_eq!(
            cookie_header
                .iter()
                .next()
                .and_then(|pair| pair.key().as_text()),
            Some("sid")
        );
        assert!(
            ApiTargetCheck_::no_cookie(&plugin, "example.test", "/other").await,
            "不匹配 path 的目标不应附加 Cookie"
        );
        assert!(
            ApiTargetCheck_::no_cookie(&plugin, "other.test", "/api").await,
            "不匹配 host 的目标不应附加 Cookie"
        );
    }

    /// 小工具：检查某目标是否不会得到 Cookie 头。
    struct ApiTargetCheck_;

    impl ApiTargetCheck_ {
        /// 对给定 host/path 调用插件的 attach，判断头表是否仍无 Cookie。
        async fn no_cookie(plugin: &CliCookiePlugin_, host: &str, path: &str) -> bool {
            let target = CookieRequestTarget::from_parts(Some(host), path, true, Global)
                .expect("目标应合法");
            let mut headers = Headers::new_in(Global);
            plugin
                .attach_cookie_async(&target, Duration::ZERO, &mut headers)
                .may_cancel_with(NonCancellableToken::new())
                .await
                .expect("挂头应成功");
            headers.try_get_std_header(StdHeaderKey::Cookie).is_none()
        }
    }
}
