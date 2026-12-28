//! Cookie 作用域身份、存活记录与行文本编码/解析。
//!
//! 记录以“键 + 生效 host + host-only + 生效 path”为身份，应用 `Set-Cookie` 时按与 jar
//! 一致的作用域规则推导；序列化只写生效 host/path 与原始 `Set-Cookie` 对象载荷，读取时
//! 以调用者传入的 Unix 毫秒时间计算剩余寿命。时间由调用者提供，本模块不读系统时钟。
//!
//! # `records_`: scope identities, live records and text codec
//!
//! A record is identified by key + effective host + host-only + effective path, derived
//! with the same scope rules as the jar. The text format stores effective host/path and
//! the original `Set-Cookie` object payload; decoding computes remaining lifetime from the
//! caller-supplied Unix milliseconds. The module never reads a system clock.

use alloc::{alloc::Global, vec::Vec};
use core::{alloc::AllocatorClone, fmt::Write as _, time::Duration};

use abs_cancel::{TrCancellationToken, TrMayCancel};
use abs_mm::CoreAlloc;
use abs_mptp::{
    cookies::{Expiration, TrCookieRequest, TrCookiesJar},
    spec::{StdHeaderKey, TrHeaders, TrNumOrObj, TrTypedEnvelope},
};
use abs_str::str_alloc::String;
use gen_mcf2::gen_may_cancel_future;
use mm_ptr::Shared;
use mptp_wire::cookies::{
    CookieKey, CookieRequestTarget, InMemCookiesJar, SetCookieDirective, default_path,
    decode_set_cookie_payload, domain_matches, is_ip_host, normalize_domain, normalize_path,
};

use crate::x_deps::{abs_cancel, abs_mm, abs_mptp, abs_str, gen_mcf2, mm_ptr, mptp_wire};

/// cookie 文件行文本的版本标记。
///
/// The version marker for the line-oriented cookie file format.
pub const MPTP_COOKIE_FILE_VERSION: &str = "mptp-cookie-v1";

/// cookie 键的持久化/比较身份。
enum CookieKeyIdentity_<A>
where
    A: AllocatorClone,
{
    /// 数值键。
    Num(u16),

    /// 文本键。
    Text(String<A>),
}

impl<A> CookieKeyIdentity_<A>
where
    A: AllocatorClone,
{
    /// 从协议 `CookieKey` 复制身份。
    fn from_key_(key: &CookieKey<A>) -> Self {
        match key {
            CookieKey::Num(num) => CookieKeyIdentity_::Num(*num),
            CookieKey::Text(text) => CookieKeyIdentity_::Text(text.clone()),
        }
    }

    /// 两个键身份是否相等。
    fn eq_(&self, other: &Self) -> bool {
        match (self, other) {
            (CookieKeyIdentity_::Num(left), CookieKeyIdentity_::Num(right)) => left == right,
            (CookieKeyIdentity_::Text(left), CookieKeyIdentity_::Text(right)) => {
                left.as_str() == right.as_str()
            }
            _ => false,
        }
    }
}

/// 一条 cookie 的作用域身份：键 + 生效 host + host-only + 生效 path。
struct CookieIdentity_<A>
where
    A: AllocatorClone,
{
    /// cookie 键身份。
    key_: CookieKeyIdentity_<A>,

    /// 生效 host。
    host_: String<A>,

    /// 是否 host-only。
    host_only_: bool,

    /// 生效 path。
    path_: String<A>,
}

impl<A> CookieIdentity_<A>
where
    A: AllocatorClone,
{
    /// 两个作用域身份是否相等。
    fn eq_(&self, other: &Self) -> bool {
        self.key_.eq_(&other.key_)
            && self.host_.as_str() == other.host_.as_str()
            && self.host_only_ == other.host_only_
            && self.path_.as_str() == other.path_.as_str()
    }
}

/// 一条存活的可持久化记录。
struct CookieRecord_<A>
where
    A: AllocatorClone,
{
    /// `Set-Cookie` 对象头的类型标识。
    type_id_: u32,

    /// `Set-Cookie` 指令的 MessagePack 载荷。
    data_: Vec<u8, A>,

    /// 绝对过期时间（Unix 毫秒）；会话 cookie 为 `None`。
    expires_unix_ms_: Option<u64>,
}

/// 按请求作用域维护的可持久化 Cookie 记录集。
///
/// 记录集本身不含锁、不读时钟、不做文件 I/O；并发共享与标准库锁由调用者的
/// [`TrMptpCookieRecordSink`](super::TrMptpCookieRecordSink) 适配。
///
/// A set of persistable cookie records keyed by request scope. The set has no lock, reads no
/// clock and performs no file I/O; sharing and standard-library locking are adapted by the
/// caller's [`TrMptpCookieRecordSink`](super::TrMptpCookieRecordSink).
///
/// # Examples
///
/// ```
/// use mptp_client::cookies::MptpCookieRecords;
///
/// let records = MptpCookieRecords::new_in(std::alloc::Global);
/// assert!(records.is_empty());
/// assert_eq!(records.encode_text(0u64).as_str(), "");
/// ```
pub struct MptpCookieRecords<A = Global>
where
    A: AllocatorClone,
{
    /// 记录与文本的 allocator。
    alloc_: A,

    /// 存活记录表；数量通常很小，按插入顺序保存。
    items_: Vec<(CookieIdentity_<A>, CookieRecord_<A>), A>,
}

impl<A> MptpCookieRecords<A>
where
    A: AllocatorClone,
{
    /// 用给定 allocator 构造空记录集。
    ///
    /// Build an empty record set with the given allocator.
    pub fn new_in(alloc: A) -> Self {
        let items_ = Vec::new_in(alloc.clone());
        MptpCookieRecords {
            alloc_: alloc,
            items_,
        }
    }

    /// 当前记录数量（含已过期但尚未清理的条目）。
    ///
    /// The current number of records, including expired entries not yet pruned.
    pub fn len(&self) -> usize {
        self.items_.len()
    }

    /// 是否没有记录。
    ///
    /// Whether there are no records.
    pub fn is_empty(&self) -> bool {
        self.items_.is_empty()
    }

    /// 清空全部记录。
    ///
    /// Remove every record.
    pub fn clear(&mut self) {
        self.items_.clear();
    }

    /// 用回复头里的全部 `Set-Cookie` 值更新记录集。
    ///
    /// 只处理对象形态且能解码为 `Set-Cookie` 指令的值；单条失败忽略，不影响其它条目。
    /// `now_unix_ms` 由调用者提供，用于计算绝对过期时间。
    ///
    /// Update the record set from every `Set-Cookie` value in response headers. Only object
    /// values decodable as `Set-Cookie` directives are handled; a failing entry is ignored
    /// without affecting the others. `now_unix_ms` is supplied by the caller to compute
    /// absolute expiry.
    pub fn record_response_headers<H, R>(
        &mut self,
        target: &R,
        response_headers: &H,
        now_unix_ms: u64,
    ) where
        H: TrHeaders + ?Sized,
        R: TrCookieRequest + ?Sized,
    {
        let Some(values) = response_headers.try_get_std_headers(StdHeaderKey::Set_Cookie) else {
            return;
        };
        for value in values {
            let obj = match value.try_as_num() {
                Result::Ok(_) => continue,
                Result::Err(obj) => obj,
            };
            let type_id = TrTypedEnvelope::type_id(obj);
            let data = TrTypedEnvelope::data(obj);
            let alloc = self.alloc_.clone();
            let Ok(directive) = decode_set_cookie_payload(data, alloc) else {
                continue;
            };
            self.record_directive_(target, &directive, type_id, data, now_unix_ms);
        }
    }

    /// 记录/替换一条已经解码的 `Set-Cookie` 指令。
    fn record_directive_<R>(
        &mut self,
        target: &R,
        directive: &SetCookieDirective<A>,
        type_id: u32,
        data: &[u8],
        now_unix_ms: u64,
    ) where
        R: TrCookieRequest + ?Sized,
    {
        let Option::Some(identity) = identity_for_(target, directive, self.alloc_.clone()) else {
            return;
        };
        if directive.max_age_ms() == Some(0) {
            if let Option::Some(index) = self
                .items_
                .iter()
                .position(|(existing, _)| existing.eq_(&identity))
            {
                let _ = self.items_.remove(index);
            }
            return;
        }
        let expires_unix_ms_ = directive
            .max_age_ms()
            .map(|max_age_ms| now_unix_ms.saturating_add(max_age_ms));
        let mut data_ = Vec::with_capacity_in(data.len(), self.alloc_.clone());
        data_.extend_from_slice(data);
        let record_ = CookieRecord_ {
            type_id_: type_id,
            data_,
            expires_unix_ms_,
        };
        if let Option::Some((_, existing)) = self
            .items_
            .iter_mut()
            .find(|(existing, _)| existing.eq_(&identity))
        {
            *existing = record_;
            return;
        }
        self.items_.push((identity, record_));
    }

    /// 把当前存活记录编码成行文本。
    ///
    /// 格式为每行 `mptp-cookie-v1<TAB>host_hex<TAB>path_hex<TAB>type_hex<TAB>data_hex<TAB>
    /// expires_unix_ms`；最后一项为空表示会话 cookie。已过期的记录不会写出。
    ///
    /// Encode live records as line text. Each line is
    /// `mptp-cookie-v1<TAB>host_hex<TAB>path_hex<TAB>type_hex<TAB>data_hex<TAB>expires_unix_ms`;
    /// an empty last field means a session cookie. Expired records are omitted.
    pub fn encode_text(&self, now_unix_ms: u64) -> String<A> {
        let mut out = String::new_in(self.alloc_.clone());
        for (identity, record) in self.items_.iter() {
            if record
                .expires_unix_ms_
                .is_some_and(|deadline| deadline <= now_unix_ms)
            {
                continue;
            }
            out.push_str(MPTP_COOKIE_FILE_VERSION);
            out.push('\t');
            push_hex_(&mut out, identity.host_.as_bytes());
            out.push('\t');
            push_hex_(&mut out, identity.path_.as_bytes());
            out.push('\t');
            let _ = write!(&mut out, "{:08x}", record.type_id_);
            out.push('\t');
            push_hex_(&mut out, &record.data_);
            out.push('\t');
            if let Option::Some(deadline) = record.expires_unix_ms_ {
                let _ = write!(&mut out, "{deadline}");
            }
            out.push('\n');
        }
        out
    }

    /// 解析行文本：仍存活的条目写入本记录集，并返回需要重新写进 jar 的指令批次。
    ///
    /// 非法行、过期条目与无法解码的载荷按 cookie 语义忽略。返回值可直接交给
    /// [`apply_cookie_batch_async`] 应用到 jar。
    ///
    /// Parse line text: live entries are recorded in this set and returned as a batch to
    /// replay into the jar. Invalid lines, expired entries and undecodable payloads are
    /// ignored. The returned batch can be passed to [`apply_cookie_batch_async`].
    pub fn load_text(&mut self, text: &str, now_unix_ms: u64) -> MptpCookieBatch<A> {
        let mut entries_ = Vec::new_in(self.alloc_.clone());
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            if fields.next() != Option::Some(MPTP_COOKIE_FILE_VERSION) {
                continue;
            }
            let (
                Option::Some(host_hex),
                Option::Some(path_hex),
                Option::Some(type_hex),
                Option::Some(data_hex),
            ) = (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let expires_unix_ms = fields
                .next()
                .filter(|field| !field.is_empty())
                .and_then(|field| field.parse::<u64>().ok());
            if expires_unix_ms.is_some_and(|deadline| deadline <= now_unix_ms) {
                continue;
            }
            let Option::Some(type_id) = u32::from_str_radix(type_hex, 16u32).ok() else {
                continue;
            };
            let Option::Some(data) = decode_hex_(data_hex, self.alloc_.clone()) else {
                continue;
            };
            let Option::Some(host_bytes) = decode_hex_(host_hex, self.alloc_.clone()) else {
                continue;
            };
            let Option::Some(path_bytes) = decode_hex_(path_hex, self.alloc_.clone()) else {
                continue;
            };
            let (Result::Ok(host_text), Result::Ok(path_text)) = (
                core::str::from_utf8(&host_bytes),
                core::str::from_utf8(&path_bytes),
            ) else {
                continue;
            };
            let Result::Ok(directive) = decode_set_cookie_payload(&data, self.alloc_.clone())
            else {
                continue;
            };
            let expiration = match directive.max_age_ms() {
                Option::Some(_) => {
                    let Option::Some(deadline) = expires_unix_ms else {
                        continue;
                    };
                    if deadline <= now_unix_ms {
                        continue;
                    }
                    Expiration::MaxAge(Duration::from_millis(deadline - now_unix_ms))
                }
                Option::None => Expiration::Session,
            };
            let mut adjusted = SetCookieDirective::new(
                directive.key().clone(),
                directive.value().clone(),
                expiration,
                directive.is_secure(),
            );
            if let Option::Some(domain) = directive.domain() {
                adjusted = adjusted.with_domain(domain, self.alloc_.clone());
            }
            adjusted = adjusted.with_path(path_text, self.alloc_.clone());
            let host_ = String::from_str_in(host_text, self.alloc_.clone());
            let Result::Ok(target) =
                CookieRequestTarget::from_parts(Option::Some(host_text), "/", true, self.alloc_.clone())
            else {
                continue;
            };
            self.record_directive_(&target, &adjusted, type_id, &data, now_unix_ms);
            entries_.push((host_, adjusted));
        }
        MptpCookieBatch {
            alloc_: self.alloc_.clone(),
            entries_,
        }
    }
}

/// 从文本解析出的、待重新写入 jar 的 cookie 指令批次。
///
/// A batch of cookie directives parsed from text, ready to be replayed into a jar.
///
/// # Examples
///
/// ```
/// use mptp_client::cookies::MptpCookieRecords;
///
/// let batch = MptpCookieRecords::new_in(std::alloc::Global).load_text("", 0u64);
/// assert!(batch.is_empty());
/// ```
pub struct MptpCookieBatch<A = Global>
where
    A: AllocatorClone,
{
    /// 批次文本/目标的 allocator。
    alloc_: A,

    /// 待写入 jar 的 (host, directive) 列表。
    entries_: Vec<(String<A>, SetCookieDirective<A>), A>,
}

impl<A> MptpCookieBatch<A>
where
    A: AllocatorClone,
{
    /// 批次条目数量。
    ///
    /// The number of entries in the batch.
    pub fn len(&self) -> usize {
        self.entries_.len()
    }

    /// 是否没有条目。
    ///
    /// Whether the batch is empty.
    pub fn is_empty(&self) -> bool {
        self.entries_.is_empty()
    }
}

/// 把一批已解析 cookie 指令写进内存 jar 的 step 函数。
#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ApplyCookieBatch, pub(crate), new(pub(crate)))]
async fn apply_cookie_batch_async_<'f, A, K>(
    jar: &'f Shared<InMemCookiesJar<A>, CoreAlloc>,
    elapsed: Duration,
    batch: &'f MptpCookieBatch<A>,
    cancel: K,
) where
    A: AllocatorClone + Send + Sync + 'static,
    K: TrCancellationToken,
{
    for (host_, directive_) in batch.entries_.iter() {
        if cancel.is_cancelled() {
            return;
        }
        let alloc = batch.alloc_.clone();
        let Result::Ok(target) =
            CookieRequestTarget::from_parts(Option::Some(host_.as_str()), "/", true, alloc)
        else {
            continue;
        };
        let _ = jar
            .set_cookie_async(&target, elapsed, directive_.clone())
            .may_cancel_with(cancel.child_token())
            .await;
        if cancel.is_cancelled() {
            return;
        }
    }
}

/// 把一批已解析 cookie 指令写回内存 jar（可取消）。
///
/// 单条写入失败按 cookie 语义忽略；取消时提前停止。
///
/// Replay a parsed cookie batch into the in-memory jar (cancellable). Individual write
/// failures are ignored per cookie semantics; cancellation stops early.
///
/// # Examples
///
/// ```
/// use mptp_client::{
///     cookies::{MptpCookieRecords, apply_cookie_batch_async},
///     x_deps::{
///         abs_mm::CoreAlloc,
///         mm_ptr::Shared,
///         mptp_wire::cookies::InMemCookiesJar,
///     },
/// };
///
/// let batch = MptpCookieRecords::new_in(std::alloc::Global).load_text("", 0u64);
/// let jar = Shared::new(InMemCookiesJar::new(std::alloc::Global), CoreAlloc);
/// let _future = apply_cookie_batch_async(&jar, core::time::Duration::ZERO, &batch);
/// ```
pub fn apply_cookie_batch_async<'f, A>(
    jar: &'f Shared<InMemCookiesJar<A>, CoreAlloc>,
    elapsed: Duration,
    batch: &'f MptpCookieBatch<A>,
) -> impl TrMayCancel<'f, MayCancelOutput = ()> + 'f
where
    A: AllocatorClone + Send + Sync + 'static,
{
    ApplyCookieBatchAsync::new(jar, elapsed, batch)
}

/// 计算一条 `Set-Cookie` 指令在目标作用域下的身份（与 jar 的作用域规则一致）。
fn identity_for_<A, R>(
    target: &R,
    directive: &SetCookieDirective<A>,
    alloc: A,
) -> Option<CookieIdentity_<A>>
where
    A: AllocatorClone,
    R: TrCookieRequest + ?Sized,
{
    if directive.is_secure() && !target.secure() {
        return Option::None;
    }
    let target_host = target.host()?;
    if target_host.is_empty() {
        return Option::None;
    }
    let (host, host_only) = match directive.domain() {
        Option::Some(domain) => {
            let normalized = normalize_domain(domain, alloc.clone()).ok()?;
            (normalized, false)
        }
        Option::None => (
            String::from_str_in(target_host, alloc.clone()),
            true,
        ),
    };
    if !host_only {
        let is_ip = is_ip_host(target_host);
        let matched = if is_ip {
            host.as_str() == target_host
        } else {
            domain_matches(target_host, host.as_str())
        };
        if !matched {
            return Option::None;
        }
    }
    let path = match directive.path() {
        Option::Some(path) => normalize_path(path, alloc),
        Option::None => normalize_path(default_path(target.path()), alloc),
    };
    Option::Some(CookieIdentity_ {
        key_: CookieKeyIdentity_::from_key_(directive.key()),
        host_: host,
        host_only_: host_only,
        path_: path,
    })
}

/// 十六进制编码追加到文本。
fn push_hex_<A>(out: &mut String<A>, bytes: &[u8])
where
    A: AllocatorClone,
{
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4usize)] as char);
        out.push(DIGITS[usize::from(byte & 0x0F)] as char);
    }
}

/// 单个十六进制字符转数值。
fn hex_digit_(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Option::Some(byte - b'0'),
        b'a'..=b'f' => Option::Some(byte - b'a' + 10u8),
        b'A'..=b'F' => Option::Some(byte - b'A' + 10u8),
        _ => Option::None,
    }
}

/// 十六进制文本解码。
fn decode_hex_<A>(text: &str, alloc: A) -> Option<Vec<u8, A>>
where
    A: AllocatorClone,
{
    if text.len() % 2usize != 0 {
        return Option::None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity_in(bytes.len() / 2usize, alloc);
    let mut index = 0usize;
    while index < bytes.len() {
        let high = hex_digit_(bytes[index])?;
        let low = hex_digit_(bytes[index + 1usize])?;
        out.push((high << 4usize) | low);
        index += 2usize;
    }
    Option::Some(out)
}

#[cfg(test)]
mod tests_ {
    use alloc::{string::ToString as _, vec::Vec};

    use abs_cancel::{NonCancellableToken, TrMayCancel};
    use abs_mptp::cookies::{Expiration, TrCookiesJar};
    use abs_mptp::spec::StdHeaderKey;
    use mptp_wire::{
        Headers,
        cookies::{
            CookieKey, CookieValue, InMemCookiesJar, SetCookieDirective,
            set_cookie_directive_to_header_val,
        },
    };

    use super::*;

    fn header_with_directives_(
        directives: &[SetCookieDirective<Global>],
    ) -> Headers<Global> {
        let mut headers = Headers::new_in(Global);
        for directive in directives {
            let value =
                set_cookie_directive_to_header_val(directive, Global).expect("应能编码指令");
            headers.add(StdHeaderKey::Set_Cookie, value);
        }
        headers
    }

    /// 测试 Cookie 记录按 host/path/过期作用域维护并在文本往返后正确写回 jar。
    /// Test that cookie records keep host/path/expiry scopes and replay into the jar after
    /// a text roundtrip.
    ///
    /// - 手段：在 `example.test` 的 `/api` 写入窄 path 会话 cookie 与宽 path Max-Age
    ///   cookie，编码为文本后在空记录集解析并写入新 jar，再检查 `/api`、`/api/v1`、
    ///   `/other` 与另一 host 的匹配数量。
    /// - 判断：文本有两条 v1 记录；解析后 jar 对 `/api`/`/api/v1` 返回两条、`/other`
    ///   一条、其它 host 零条；过期记录不会写出。
    ///
    /// - Means: write a narrow-path session cookie and a wide-path Max-Age cookie for
    ///   `example.test`, encode to text, parse into an empty set, replay into a new jar and
    ///   inspect match counts for `/api`, `/api/v1`, `/other` and another host.
    /// - Verdict: the text has two v1 lines; the replayed jar returns two cookies for
    ///   `/api` and `/api/v1`, one for `/other`, and zero for another host; expired records
    ///   are not written.
    #[tokio::test]
    async fn cookie_text_roundtrip_and_scope_() {
        let now = 1_000_000u64;
        let mut records = MptpCookieRecords::new_in(Global);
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
        let headers = header_with_directives_(&[narrow, wide]);
        records.record_response_headers(&target, &headers, now);
        assert_eq!(records.len(), 2usize);

        let text = records.encode_text(now);
        let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 2usize);
        assert!(
            lines
                .iter()
                .all(|line| line.starts_with(MPTP_COOKIE_FILE_VERSION))
        );
        // 过期后只保留会话 cookie，不再写出 Max-Age 记录。
        assert_eq!(
            records.encode_text(now + 61_000u64).lines().count(),
            1usize
        );

        let mut loaded = MptpCookieRecords::new_in(Global);
        let batch = loaded.load_text(&text, now);
        assert_eq!(batch.len(), 2usize);
        let jar = Shared::new(InMemCookiesJar::new(Global), CoreAlloc);
        apply_cookie_batch_async(&jar, Duration::ZERO, &batch).await;
        let count_ = async |host: &str, path: &str| -> usize {
            let target = CookieRequestTarget::from_parts(Some(host), path, true, Global)
                .expect("目标应合法");
            jar.get_cookies_async(&target, Duration::ZERO)
                .may_cancel_with(NonCancellableToken::new())
                .await
                .expect("应能查 cookie")
                .len()
        };
        assert_eq!(count_("example.test", "/api").await, 2usize);
        assert_eq!(count_("example.test", "/api/v1").await, 2usize);
        assert_eq!(count_("example.test", "/other").await, 1usize);
        assert_eq!(count_("other.test", "/api").await, 0usize);
    }

    /// 测试过期记录写入时被跳过、Max-Age=0 会移除已有记录。
    /// Test that expired records are skipped in text and Max-Age=0 removes an existing
    /// record.
    ///
    /// - 手段：写入一条 Max-Age 60 秒 cookie，分别在当前时刻与超过过期时刻编码；再写一条
    ///   同键 Max-Age=0 指令并检查记录集为空。
    /// - 判断：第一份文本含一条记录，过期后文本为空；Max-Age=0 后记录数量为零。
    ///
    /// - Means: write a Max-Age 60s cookie and encode at the current and expired times, then
    ///   write a same-key Max-Age=0 directive and inspect the record set.
    /// - Verdict: the first text has one line, expired text is empty, and Max-Age=0 leaves
    ///   zero records.
    #[test]
    fn expired_and_removing_directives_update_records_() {
        let now = 5_000u64;
        let mut records = MptpCookieRecords::new_in(Global);
        let target = CookieRequestTarget::from_parts(Some("example.test"), "/", true, Global)
            .expect("目标应合法");
        let directive = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(1u16),
            Expiration::MaxAge(Duration::from_secs(60)),
            false,
        );
        let headers = header_with_directives_(&[directive]);
        records.record_response_headers(&target, &headers, now);
        assert!(!records.encode_text(now).is_empty());
        assert!(records.encode_text(now + 60_000u64).is_empty());

        let remove = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(1u16),
            Expiration::MaxAge(Duration::ZERO),
            false,
        );
        let headers = header_with_directives_(&[remove]);
        records.record_response_headers(&target, &headers, now);
        assert!(records.is_empty());
    }

    /// 测试非法行被忽略且剩余合法行仍能解析。
    /// Test that invalid lines are ignored while valid lines still parse.
    ///
    /// - 手段：拼接版本错误行、字段缺失行、合法记录与随机文本后调用 `load_text`。
    /// - 判断：批次只包含合法记录一条，且记录集长度为 1。
    ///
    /// - Means: concatenate a wrong-version line, a missing-field line, a valid record and
    ///   garbage text, then call `load_text`.
    /// - Verdict: the batch contains only the valid record and the record set length is one.
    #[test]
    fn load_text_ignores_invalid_lines_() {
        let now = 10u64;
        let mut source = MptpCookieRecords::new_in(Global);
        let target = CookieRequestTarget::from_parts(Some("example.test"), "/", true, Global)
            .expect("目标应合法");
        let directive = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(3u16),
            Expiration::Session,
            false,
        );
        let text = source
            .encode_text(now)
            .as_str()
            .to_string();
        assert!(text.is_empty());
        let headers = header_with_directives_(&[directive]);
        source.record_response_headers(&target, &headers, now);
        let valid = source.encode_text(now);
        let combined = alloc::format!(
            "mptp-cookie-v0\t00\t00\t00\t00\t\nmissing\tfields\n{}\ngarbage",
            valid.as_str()
        );
        let mut loaded = MptpCookieRecords::new_in(Global);
        let batch = loaded.load_text(&combined, now);
        assert_eq!(batch.len(), 1usize);
        assert_eq!(loaded.len(), 1usize);
    }

    /// 测试重复 Set-Cookie 同一身份会替换旧记录。
    /// Test that a repeated Set-Cookie with the same identity replaces the old record.
    ///
    /// - 手段：对同一 host/path/key 写入两条不同值的 cookie。
    /// - 判断：记录数量保持为一，文本中只出现最新值对应的载荷。
    ///
    /// - Means: write two cookies with the same host/path/key but different values.
    /// - Verdict: the record count stays one and the text only contains the latest payload.
    #[test]
    fn duplicate_identity_replaces_record_() {
        let now = 0u64;
        let mut records = MptpCookieRecords::new_in(Global);
        let target = CookieRequestTarget::from_parts(Some("example.test"), "/", true, Global)
            .expect("目标应合法");
        let first = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(1u16),
            Expiration::Session,
            false,
        );
        let second = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(2u16),
            Expiration::Session,
            false,
        );
        let headers = header_with_directives_(&[first]);
        records.record_response_headers(&target, &headers, now);
        let first_text = records.encode_text(now);
        let headers = header_with_directives_(&[second]);
        records.record_response_headers(&target, &headers, now);
        let second_text = records.encode_text(now);
        assert_eq!(records.len(), 1usize);
        assert_ne!(first_text.as_str(), second_text.as_str());
    }

    /// 测试 Secure 指令在非安全目标上不被记录。
    /// Test that a Secure directive is not recorded for an insecure target.
    ///
    /// - 手段：对 `secure=false` 目标写入 Secure cookie。
    /// - 判断：记录集保持为空。
    ///
    /// - Means: write a Secure cookie for a `secure=false` target.
    /// - Verdict: the record set stays empty.
    #[test]
    fn secure_directive_on_insecure_target_is_ignored_() {
        let mut records = MptpCookieRecords::new_in(Global);
        let target = CookieRequestTarget::from_parts(Some("example.test"), "/", false, Global)
            .expect("目标应合法");
        let directive = SetCookieDirective::new(
            CookieKey::from_text("sid", Global),
            CookieValue::from_num(1u16),
            Expiration::Session,
            true,
        );
        let headers = header_with_directives_(&[directive]);
        records.record_response_headers(&target, &headers, 12u64);
        assert!(records.is_empty());
    }
}
