//! 纯内存 cookie jar：`InMemCookiesJar`。
//!
//! 并发控制使用 `atomic_sync` 的协作式异步读写锁：等待许可时可以取消，不阻塞运行时
//! 线程，也不在持锁期间 await。读路径只跳过过期条目；写入路径会清理过期条目并检查
//! 容量。返回的快照拥有所有权，不把锁守卫内部的引用借给调用方。
//!
//! # `jar_`: the in-memory cookie jar
//!
//! `InMemCookiesJar` uses the runtime-agnostic cooperative async rwlock from
//! `atomic_sync`. Lock acquisition is cancellation-aware, no await happens while holding
//! the lock, reads skip expired entries, writes prune them and enforce limits, and every
//! snapshot is owned by the caller.

use alloc::{
    alloc::Global,
    collections::{BTreeMap, btree_map::Entry},
    vec::Vec,
};
use core::{alloc::AllocatorClone, time::Duration};

use abs_denco::type_id::TrHasTypeId;
use abs_mptp::{
    cookies::TrCookieRequest,
    spec::{
        HeaderKeyRef, HeaderValueRef, StdHeaderKey, TrHeaders, TrHeadersMut, TrNumOrObj,
        TrTypedEnvelope,
    },
};
use abs_str::str_alloc::String;
use atomic_sync::rwlock::cooperative::CooperativeRwLockOwned;
use gen_mcf2::gen_may_cancel_future;

use super::{
    request_target_::{default_path, domain_matches, is_ip_host, normalize_domain, path_matches},
    shape_::{
        CookieError, CookieHeader, CookieKey, CookieLimits, CookiePair, CookieValue,
        SetCookieDirective, StoredCookie, value_size_,
    },
    wire_::{decode_set_cookie_payload, encode_cookie_header_payload},
};
use crate::{
    path::normalize_path,
    x_deps::{
        abs_cancel,
        abs_cancel::{TrCancellationToken, TrMayCancel},
        gen_mcf2,
    },
};

/// cookie 身份：key + 生效 host + host-only + 生效 path。
struct CookieId_<A: AllocatorClone> {
    key_: CookieKey<A>,
    host_: String<A>,
    host_only_: bool,
    path_: String<A>,
}

impl<A: AllocatorClone> PartialEq for CookieId_<A> {
    fn eq(&self, other: &Self) -> bool {
        self.key_ == other.key_
            && self.host_ == other.host_
            && self.host_only_ == other.host_only_
            && self.path_ == other.path_
    }
}

impl<A: AllocatorClone> Eq for CookieId_<A> {}

impl<A: AllocatorClone> PartialOrd for CookieId_<A> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<A: AllocatorClone> Ord for CookieId_<A> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.key_
            .cmp(&other.key_)
            .then_with(|| self.host_.cmp(&other.host_))
            .then_with(|| self.host_only_.cmp(&other.host_only_))
            .then_with(|| self.path_.cmp(&other.path_))
    }
}

struct CookieEntry_<A: AllocatorClone> {
    value_: CookieValue<A>,
    expires_at_: Option<Duration>,
    secure_: bool,
    creation_: u64,
    size_: usize,
}

struct Inner_<A: AllocatorClone> {
    cookies_: BTreeMap<CookieId_<A>, CookieEntry_<A>, A>,
    next_creation_: u64,
    total_bytes_: usize,
}

impl<A: AllocatorClone> Inner_<A> {
    fn new_in(alloc: A) -> Self {
        Inner_ {
            cookies_: BTreeMap::new_in(alloc),
            next_creation_: 0u64,
            total_bytes_: 0usize,
        }
    }
}

fn key_bytes_<A: AllocatorClone>(key: &CookieKey<A>) -> usize {
    match key {
        CookieKey::Num(_) => 2usize,
        CookieKey::Text(text) => text.as_str().len(),
    }
}

fn entry_size_<A: AllocatorClone>(id: &CookieId_<A>, value: &CookieValue<A>) -> usize {
    key_bytes_(&id.key_)
        + value_size_(value)
        + id.host_.as_str().len()
        + id.path_.as_str().len()
        + 2usize
}

fn prune_expired_<A: AllocatorClone>(inner: &mut Inner_<A>, elapsed: Duration) -> usize {
    let mut removed_count = 0usize;
    let mut removed_bytes = 0usize;
    inner.cookies_.retain(|_, entry| {
        let expired = entry
            .expires_at_
            .is_some_and(|deadline| elapsed >= deadline);
        if expired {
            removed_count += 1usize;
            removed_bytes += entry.size_;
        }
        !expired
    });
    inner.total_bytes_ = inner.total_bytes_.saturating_sub(removed_bytes);
    removed_count
}

fn remove_identity_<A: AllocatorClone>(inner: &mut Inner_<A>, id: &CookieId_<A>) {
    if let Some(removed) = inner.cookies_.remove(id) {
        inner.total_bytes_ = inner.total_bytes_.saturating_sub(removed.size_);
    }
}

fn set_cookie_locked_<A: AllocatorClone>(
    inner: &mut Inner_<A>,
    request: &(impl TrCookieRequest + ?Sized),
    elapsed: Duration,
    directive: SetCookieDirective<A>,
    limits: CookieLimits,
) -> Result<(), CookieError> {
    let Some(request_host) = request.host() else {
        return Err(CookieError::MissingHost);
    };
    let alloc = inner.cookies_.allocator().clone();
    let (key, value, domain_attr, path_attr, max_age_ms, secure) = directive.into_parts();
    if secure && !request.secure() {
        return Err(CookieError::SecureOnInsecure);
    }
    let (host_string, host_only) = match domain_attr {
        Some(domain_str) => {
            let domain = normalize_domain(domain_str.as_str(), alloc.clone())?;
            if is_ip_host(request_host) {
                if domain.as_str() != request_host {
                    return Err(CookieError::DomainMismatch);
                }
            } else if !domain_matches(request_host, domain.as_str()) {
                return Err(CookieError::DomainMismatch);
            }
            (domain, false)
        }
        None => (String::from_str_in(request_host, alloc.clone()), true),
    };
    let path_string = match path_attr {
        Some(path_str) => normalize_path(path_str.as_str(), alloc.clone()),
        None => normalize_path(default_path(request.path()), alloc.clone()),
    };
    let id = CookieId_ {
        key_: key,
        host_: host_string,
        host_only_: host_only,
        path_: path_string,
    };
    let expires_at = match max_age_ms {
        None => None,
        Some(ms) => {
            let duration = Duration::from_millis(ms);
            let deadline = elapsed.checked_add(duration).unwrap_or(Duration::MAX);
            if duration.is_zero() || deadline <= elapsed {
                remove_identity_(inner, &id);
                return Ok(());
            }
            Some(deadline)
        }
    };
    let value_size = value_size_(&value);
    if value_size > limits.max_value_bytes {
        return Err(CookieError::ValueTooLarge {
            actual: value_size,
            limit: limits.max_value_bytes,
        });
    }
    prune_expired_(inner, elapsed);
    let new_size = entry_size_(&id, &value);
    let Inner_ {
        cookies_,
        next_creation_,
        total_bytes_,
    } = inner;
    let map_len = cookies_.len();
    match cookies_.entry(id) {
        Entry::Occupied(mut occupied) => {
            let old_size = occupied.get().size_;
            let new_total = total_bytes_
                .saturating_sub(old_size)
                .saturating_add(new_size);
            if new_total > limits.max_total_bytes {
                return Err(CookieError::TotalTooLarge {
                    actual: new_total,
                    limit: limits.max_total_bytes,
                });
            }
            let entry = occupied.get_mut();
            entry.value_ = value;
            entry.expires_at_ = expires_at;
            entry.secure_ = secure;
            entry.size_ = new_size;
            *total_bytes_ = new_total;
        }
        Entry::Vacant(vacant) => {
            if map_len >= limits.max_entries {
                return Err(CookieError::TooMany {
                    limit: limits.max_entries,
                });
            }
            let new_total = total_bytes_.saturating_add(new_size);
            if new_total > limits.max_total_bytes {
                return Err(CookieError::TotalTooLarge {
                    actual: new_total,
                    limit: limits.max_total_bytes,
                });
            }
            let creation = *next_creation_;
            *next_creation_ = next_creation_.saturating_add(1);
            vacant.insert(CookieEntry_ {
                value_: value,
                expires_at_: expires_at,
                secure_: secure,
                creation_: creation,
                size_: new_size,
            });
            *total_bytes_ = new_total;
        }
    }
    Ok(())
}

fn remove_cookies_locked_<A: AllocatorClone>(
    inner: &mut Inner_<A>,
    request: &(impl TrCookieRequest + ?Sized),
) -> Result<usize, CookieError> {
    let Some(request_host) = request.host() else {
        return Err(CookieError::MissingHost);
    };
    let mut removed_count = 0usize;
    let mut removed_bytes = 0usize;
    inner.cookies_.retain(|id, entry| {
        let host_match = if id.host_only_ {
            request_host == id.host_.as_str()
        } else {
            domain_matches(request_host, id.host_.as_str())
        };
        let matched = host_match && path_matches(id.path_.as_str(), request.path());
        if matched {
            removed_count += 1usize;
            removed_bytes += entry.size_;
        }
        !matched
    });
    inner.total_bytes_ = inner.total_bytes_.saturating_sub(removed_bytes);
    Ok(removed_count)
}

fn snapshot_locked_<A: AllocatorClone>(
    inner: &Inner_<A>,
    request: &(impl TrCookieRequest + ?Sized),
    elapsed: Duration,
) -> Vec<StoredCookie<A>, A> {
    let alloc = inner.cookies_.allocator().clone();
    let mut out = Vec::with_capacity_in(inner.cookies_.len(), alloc);
    let Some(request_host) = request.host() else {
        return out;
    };
    for (id, entry) in inner.cookies_.iter() {
        let host_match = if id.host_only_ {
            request_host == id.host_.as_str()
        } else {
            domain_matches(request_host, id.host_.as_str())
        };
        if !host_match || !path_matches(id.path_.as_str(), request.path()) {
            continue;
        }
        if entry.secure_ && !request.secure() {
            continue;
        }
        if let Some(deadline) = entry.expires_at_
            && elapsed >= deadline
        {
            continue;
        }
        out.push(StoredCookie {
            key_: id.key_.clone(),
            value_: entry.value_.clone(),
            host_: id.host_.clone(),
            host_only_: id.host_only_,
            path_: id.path_.clone(),
            secure_: entry.secure_,
            creation_: entry.creation_,
        });
    }
    out.sort_unstable_by(|left, right| {
        right
            .path_
            .as_str()
            .len()
            .cmp(&left.path_.as_str().len())
            .then_with(|| left.creation_.cmp(&right.creation_))
    });
    out
}

/// 纯内存 cookie jar。
pub struct InMemCookiesJar<A: AllocatorClone + Send + Sync + 'static = Global> {
    /// 协作式异步读写锁；等待队列使用 Global 分配器，数据由 `A` 分配。
    state_: CooperativeRwLockOwned<Inner_<A>>,

    /// 容量与载荷上限。
    limits_: CookieLimits,

    /// jar 数据的 allocator 句柄；用于在编码临时 Cookie 头载荷时分配。
    alloc_: A,
}

impl<A: AllocatorClone + Send + Sync + 'static> InMemCookiesJar<A> {
    /// 用默认容量上限构造空 jar。
    pub fn new(alloc: A) -> Self {
        Self::with_limits(alloc, CookieLimits::default())
    }

    /// 用指定容量上限构造空 jar。
    pub fn with_limits(alloc: A, limits: CookieLimits) -> Self {
        let state_ = CooperativeRwLockOwned::new_owned(Inner_::new_in(alloc.clone()));
        InMemCookiesJar {
            state_,
            limits_: limits,
            alloc_: alloc,
        }
    }

    /// 当前容量上限。
    pub const fn limits(&self) -> CookieLimits {
        self.limits_
    }

    /// 清理过期条目，返回清理数量。
    pub fn prune_async<'f>(
        &'f self,
        elapsed: Duration,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, CookieError>> + Send {
        PruneAsync::new(self, elapsed)
    }

    /// 把匹配的 cookie 编码为请求 `Cookie` 头写入头表；已有显式 `Cookie` 头时不合并。
    ///
    /// 返回写入的 cookie 条数。不会覆盖已有的显式 `Cookie` 头（整头优先）。
    pub fn attach_cookie_header_async<'f, R, H>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
        headers: &'f mut H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, CookieError>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized,
        H: TrHeadersMut + Send + ?Sized,
    {
        AttachCookieHeaderAsync::new(self, request, elapsed, headers)
    }

    /// 消费回复头中的全部 `Set-Cookie` 值并写回 jar。
    ///
    /// 单条解码或作用域校验失败会被忽略，不影响其它条目。调用方应负责在最终响应
    /// （非 1xx）上调用本方法。
    pub fn apply_set_cookie_header_async<'f, R, H>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
        headers: &'f H,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, CookieError>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized,
        H: TrHeaders + Sync + ?Sized,
    {
        ApplySetCookieHeaderAsync::new(self, request, elapsed, headers)
    }
}

impl Default for InMemCookiesJar<Global> {
    fn default() -> Self {
        Self::new(Global)
    }
}

impl<A: AllocatorClone + Send + Sync + 'static> abs_mptp::cookies::TrCookiesJar
    for InMemCookiesJar<A>
{
    type Cookie = StoredCookie<A>;
    type SetCookie = SetCookieDirective<A>;
    type Cookies = alloc::vec::IntoIter<StoredCookie<A>, A>;
    type Err = CookieError;

    fn set_cookie_async<'f, R>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
        cookie: Self::SetCookie,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<(), Self::Err>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized,
    {
        SetCookieAsync::new(self, request, elapsed, cookie)
    }

    fn get_cookies_async<'f, R>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<Self::Cookies, Self::Err>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized,
    {
        GetCookiesAsync::new(self, request, elapsed)
    }

    fn remove_cookies_async<'f, R>(
        &'f self,
        request: &'f R,
        elapsed: Duration,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, Self::Err>> + Send
    where
        R: TrCookieRequest + Send + Sync + ?Sized,
    {
        RemoveCookiesAsync::new(self, request, elapsed)
    }

    fn clear_async<'f>(
        &'f self,
    ) -> impl TrMayCancel<'f, MayCancelOutput = Result<usize, Self::Err>> + Send {
        ClearAsync::new(self)
    }
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(SetCookie, pub(crate), new(pub(crate)))]
async fn set_cookie_async_<'f, A, R, K>(
    jar: &'f InMemCookiesJar<A>,
    request: &'f R,
    elapsed: Duration,
    cookie: SetCookieDirective<A>,
    cancel: K,
) -> Result<(), CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    R: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken + Send + Sync,
{
    let mut session = jar.state_.acquire_session();
    let mut guard = session
        .write_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(CookieError::Lock)?;
    set_cookie_locked_(&mut *guard, request, elapsed, cookie, jar.limits_)
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(GetCookies, pub(crate), new(pub(crate)))]
async fn get_cookies_async_<'f, A, R, K>(
    jar: &'f InMemCookiesJar<A>,
    request: &'f R,
    elapsed: Duration,
    cancel: K,
) -> Result<alloc::vec::IntoIter<StoredCookie<A>, A>, CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    R: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken + Send + Sync,
{
    let mut session = jar.state_.acquire_session();
    let guard = session
        .read_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(CookieError::Lock)?;
    let cookies = snapshot_locked_(&*guard, request, elapsed);
    Ok(cookies.into_iter())
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(RemoveCookies, pub(crate), new(pub(crate)))]
async fn remove_cookies_async_<'f, A, R, K>(
    jar: &'f InMemCookiesJar<A>,
    request: &'f R,
    elapsed: Duration,
    cancel: K,
) -> Result<usize, CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    R: TrCookieRequest + Send + Sync + ?Sized,
    K: TrCancellationToken + Send + Sync,
{
    let _ = elapsed;
    let mut session = jar.state_.acquire_session();
    let mut guard = session
        .write_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(CookieError::Lock)?;
    remove_cookies_locked_(&mut *guard, request)
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(Clear, pub(crate), new(pub(crate)))]
async fn clear_async_<'f, A, K>(
    jar: &'f InMemCookiesJar<A>,
    cancel: K,
) -> Result<usize, CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    K: TrCancellationToken,
{
    let mut session = jar.state_.acquire_session();
    let mut guard = session
        .write_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(CookieError::Lock)?;
    let inner = &mut *guard;
    let removed = inner.cookies_.len();
    inner.cookies_.clear();
    inner.total_bytes_ = 0usize;
    Ok(removed)
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(Prune, pub(crate), new(pub(crate)))]
async fn prune_async_<'f, A, K>(
    jar: &'f InMemCookiesJar<A>,
    elapsed: Duration,
    cancel: K,
) -> Result<usize, CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    K: TrCancellationToken,
{
    let mut session = jar.state_.acquire_session();
    let mut guard = session
        .write_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(CookieError::Lock)?;
    Ok(prune_expired_(&mut *guard, elapsed))
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(AttachCookieHeader, pub(crate), new(pub(crate)))]
async fn attach_cookie_header_async_<'f, A, R, H, K>(
    jar: &'f InMemCookiesJar<A>,
    request: &'f R,
    elapsed: Duration,
    headers: &'f mut H,
    cancel: K,
) -> Result<usize, CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    R: TrCookieRequest + Send + Sync + ?Sized,
    H: TrHeadersMut + Send + ?Sized,
    K: TrCancellationToken,
{
    if headers.try_get_std_header(StdHeaderKey::Cookie).is_some() {
        return Ok(0);
    }
    let cookies = get_cookies_async_(jar, request, elapsed, cancel.child_token()).await?;
    let alloc = jar.alloc_.clone();
    let mut cookie_header = CookieHeader::<A>::new_in(alloc.clone());
    for cookie in cookies {
        let key = cookie.key().realloc_in(alloc.clone());
        let value = cookie.value().realloc_in(alloc.clone());
        cookie_header.push(CookiePair::new(key, value));
    }
    let count = cookie_header.len();
    if count == 0usize {
        return Ok(0);
    }
    let type_id = <CookieHeader<A> as TrHasTypeId>::TYPE_ID_32;
    let data = encode_cookie_header_payload(&cookie_header, alloc)?;
    headers.add_header(
        HeaderKeyRef::from(StdHeaderKey::Cookie),
        HeaderValueRef::Obj {
            type_id,
            data: &data,
        },
    );
    Ok(count)
}

#[allow(clippy::needless_lifetimes)]
#[gen_may_cancel_future(ApplySetCookieHeader, pub(crate), new(pub(crate)))]
async fn apply_set_cookie_header_async_<'f, A, R, H, K>(
    jar: &'f InMemCookiesJar<A>,
    request: &'f R,
    elapsed: Duration,
    headers: &'f H,
    cancel: K,
) -> Result<usize, CookieError>
where
    A: AllocatorClone + Send + Sync + 'static,
    R: TrCookieRequest + Send + Sync + ?Sized,
    H: TrHeaders + Sync + ?Sized,
    K: TrCancellationToken,
{
    let alloc = jar.alloc_.clone();
    let directives = {
        let Some(values) = headers.try_get_headers(HeaderKeyRef::from(StdHeaderKey::Set_Cookie))
        else {
            return Ok(0);
        };
        if request.host().is_none() {
            return Err(CookieError::MissingHost);
        }
        let mut directives = Vec::new_in(alloc.clone());
        for value in values {
            if let Ok(directive) = set_cookie_directive_from_val_(value, alloc.clone()) {
                directives.push(directive);
            }
        }
        directives
    };
    let mut session = jar.state_.acquire_session();
    let mut guard = session
        .write_async()
        .may_cancel_with(cancel.child_token())
        .await
        .map_err(CookieError::Lock)?;
    let inner = &mut *guard;
    let mut applied = 0usize;
    for directive in directives {
        if set_cookie_locked_(inner, request, elapsed, directive, jar.limits_).is_ok() {
            applied += 1usize;
        }
    }
    Ok(applied)
}

/// 把任意 `TrNumOrObj` 头值解析成 Set-Cookie 指令。
///
/// Parse a generic `TrNumOrObj` header value into a Set-Cookie directive.
fn set_cookie_directive_from_val_<V, A>(
    value: &V,
    alloc: A,
) -> Result<SetCookieDirective<A>, CookieError>
where
    V: TrNumOrObj,
    A: AllocatorClone,
{
    let expected = <SetCookieDirective<A> as TrHasTypeId>::TYPE_ID_32;
    let object = value
        .try_as_obj()
        .map_err(|_| CookieError::NotObject { expected })?;
    if object.type_id() != expected {
        return Err(CookieError::UnexpectedTypeId {
            expected,
            actual: object.type_id(),
        });
    }
    decode_set_cookie_payload(object.data(), alloc)
}

#[cfg(test)]
mod tests_ {
    use alloc::alloc::Global;
    use core::time::Duration;

    use abs_mptp::cookies::{Expiration, TrCookiesJar};
    use atomic_sync::rwlock::cooperative::CoopRwLockError;

    use super::InMemCookiesJar;
    use crate::cookies::{
        request_target_::CookieRequestTarget,
        shape_::{CookieError, CookieKey, CookieValue, SetCookieDirective},
    };
    use crate::x_deps::abs_cancel::{CancelledToken, NonCancellableToken, TrMayCancel};

    fn target_() -> CookieRequestTarget<Global> {
        CookieRequestTarget::from_parts(Some("example.com"), "/", false, Global)
            .expect("测试目标应合法")
    }

    fn directive_(key: &str) -> SetCookieDirective<Global> {
        SetCookieDirective::new(
            CookieKey::from_text(key, Global),
            CookieValue::from_num(1u16),
            Expiration::Session,
            false,
        )
    }

    /// 测试等待写锁时可被取消且不改变 jar 状态，之后 jar 仍可用。
    /// Test that waiting for the write lock can be cancelled without changing jar state
    /// and that the jar remains usable afterwards.
    ///
    /// - 手段：持有一份读锁时用已取消令牌发起写入，随后释放读锁再正常写入。
    /// - 判断：被取消的写入返回锁定取消错误；释放读锁后的写入成功。
    ///
    /// - Means: hold a read guard, start a write with a cancelled token, then release the
    ///   read guard and write normally.
    /// - Verdict: the cancelled write reports a lock cancellation; the later write
    ///   succeeds.
    #[tokio::test]
    async fn waiting_writer_can_be_cancelled_() {
        let jar = InMemCookiesJar::new(Global);
        let target = target_();
        let mut session = jar.state_.acquire_session();
        let guard = session
            .read_async()
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("读锁应获取成功");
        let result = jar
            .set_cookie_async(&target, Duration::ZERO, directive_("a"))
            .may_cancel_with(CancelledToken::new())
            .await;
        assert!(matches!(
            result,
            Err(CookieError::Lock(CoopRwLockError::Cancelled))
        ));
        drop(guard);
        jar.set_cookie_async(&target, Duration::ZERO, directive_("a"))
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("释放读锁后应可写入");
    }

    /// 测试等待读锁时可被取消且之后仍可读取。
    /// Test that waiting for the read lock can be cancelled and reads still work
    /// afterwards.
    ///
    /// - 手段：持有一份写锁时用已取消令牌发起读取，随后释放写锁再正常读取。
    /// - 判断：被取消的读取返回锁定取消错误；释放写锁后的读取成功且看到先前写入的条目。
    ///
    /// - Means: hold a write guard, start a read with a cancelled token, then release the
    ///   write guard and read normally.
    /// - Verdict: the cancelled read reports a lock cancellation; the later read succeeds
    ///   and sees the previously written entry.
    #[tokio::test]
    async fn waiting_reader_can_be_cancelled_() {
        let jar = InMemCookiesJar::new(Global);
        let target = target_();
        jar.set_cookie_async(&target, Duration::ZERO, directive_("a"))
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("初始写入应成功");
        let mut session = jar.state_.acquire_session();
        let guard = session
            .write_async()
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("写锁应获取成功");
        let result = jar
            .get_cookies_async(&target, Duration::ZERO)
            .may_cancel_with(CancelledToken::new())
            .await;
        assert!(matches!(
            result,
            Err(CookieError::Lock(CoopRwLockError::Cancelled))
        ));
        drop(guard);
        let count = jar
            .get_cookies_async(&target, Duration::ZERO)
            .may_cancel_with(NonCancellableToken::new())
            .await
            .expect("释放写锁后应可读取")
            .count();
        assert_eq!(count, 1usize);
    }
}
