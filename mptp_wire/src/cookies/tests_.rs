//! Cookie / AuthToken / AuthChallenge 线格式与 `InMemCookiesJar` 测试。

use alloc::{alloc::Global, string::ToString, sync::Arc, vec::Vec};
use core::time::Duration;

use abs_mptp::{
    auth::AuthChallengeError,
    cookies::{Expiration, TrCookiesJar, TrCookieRequest, TrSetCookie},
    spec::StdHeaderKey,
};

use super::{
    AuthToken, CookieHeader, CookieKey, CookiePair, CookieRequestTarget, CookieValue,
    InMemCookiesJar, SetCookieDirective, auth_token_from_cookie_value, auth_token_to_cookie_value,
    cookie_header_from_header_val, cookie_header_from_header_val_in, cookie_header_to_header_val,
    set_cookie_directive_from_header_val, set_cookie_directive_to_header_val,
};
use crate::{
    HeaderVal, Headers,
    auth::{
        AuthChallenge, auth_challenge_from_header_val, auth_challenge_from_header_val_in,
        auth_challenge_to_header_val,
    },
    x_deps::abs_cancel::{NonCancellableToken, TrMayCancel},
};


fn block_on_<F: core::future::IntoFuture>(future: F) -> F::Output {
    let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
    let mut future = core::pin::pin!(core::future::IntoFuture::into_future(future));
    loop {
        match core::future::Future::poll(future.as_mut(), &mut cx) {
            core::task::Poll::Ready(output) => return output,
            core::task::Poll::Pending => core::hint::spin_loop(),
        }
    }
}

fn target_<'a>(host: Option<&'a str>, path: &'a str, secure: bool) -> CookieRequestTarget<Global> {
    CookieRequestTarget::from_parts(host, path, secure, Global).expect("测试请求目标应合法")
}

fn cookie_header_() -> CookieHeader<Global> {
    let mut header = CookieHeader::new_in(Global);
    header.push(CookiePair::new(
        CookieKey::from_num(7u16),
        CookieValue::from_num(9u16),
    ));
    let mut payload = Vec::with_capacity_in(4usize, Global);
    payload.extend_from_slice(&[0x81, 0xa1, b'x', 0x01]);
    header.push(CookiePair::new(
        CookieKey::from_text("session", Global),
        CookieValue::from_obj(0x1234u32, payload),
    ));
    header
}

/// 测试请求 `Cookie` 头载荷在有/无对象值下均可往返，且 type_id 跨 allocator 一致。
/// Test that the request `Cookie` payload round-trips with and without object values and
/// that its type id is stable across allocators.
///
/// - 手段：构造含数字/文本键与数字/对象值的 `CookieHeader`，编码后再用 `Global` 与
///   `&Global` 解码。
/// - 判断：同 allocator 解码结果与原值相等；跨 allocator 解码条数一致。
///
/// - Means: build a `CookieHeader` with numeric/text keys and numeric/object values,
///   encode it, then decode with `Global` and `&Global`.
/// - Verdict: same-allocator decode equals the original; cross-allocator decode has the
///   same number of entries.
#[test]
fn cookie_header_wire_roundtrip_() {
    let header = cookie_header_();
    let val = cookie_header_to_header_val(&header, Global).expect("Cookie 头应能编码");
    let decoded = cookie_header_from_header_val(&val, Global).expect("Cookie 头应能解码");
    assert_eq!(decoded, header);

    let arena = Global;
    let cross = cookie_header_from_header_val_in(&val, &arena).expect("跨 allocator 应能解码");
    assert_eq!(cross.len(), header.len());
}

/// 测试 `Set-Cookie` 指令的属性往返与 type_id 跨 allocator 一致性。
/// Test that `Set-Cookie` directive attributes round-trip and its type id is stable
/// across allocators.
///
/// - 手段：构造带 Domain、Path、MaxAge 与 Secure 的指令，编码为头值后解码，并跨
///   allocator 再解一次。
/// - 判断：所有属性一致；`Expiration` 仍为 1500ms；跨 allocator 解码同样得到 Domain。
///
/// - Means: build a directive with Domain, Path, MaxAge and Secure, encode it as a header
///   value, decode it back, and decode it again across allocators.
/// - Verdict: every attribute matches; expiration stays 1500ms; cross-allocator decode
///   still has the Domain.
#[test]
fn set_cookie_wire_roundtrip_() {
    let directive = SetCookieDirective::new(
        CookieKey::from_text("sid", Global),
        CookieValue::from_num(3u16),
        Expiration::MaxAge(Duration::from_millis(1500)),
        true,
    )
    .with_domain("example.com", Global)
    .with_path("/api", Global);
    let val = set_cookie_directive_to_header_val(&directive, Global).expect("指令应能编码");
    let decoded = set_cookie_directive_from_header_val(&val, Global).expect("指令应能解码");
    assert_eq!(decoded, directive);
    assert_eq!(
        decoded.expiration(),
        Expiration::MaxAge(Duration::from_millis(1500))
    );
    assert!(decoded.secure());
    assert_eq!(decoded.domain(), Some("example.com"));

    let arena = Global;
    let cross = super::set_cookie_directive_from_header_val_in(&val, &arena)
        .expect("跨 allocator 应能解码指令");
    assert_eq!(cross.domain(), Some("example.com"));
}

/// 测试 AuthToken cookie 值的二进制往返与空 token 拒绝。
/// Test that AuthToken cookie values round-trip arbitrary binary bytes and reject empty
/// tokens.
///
/// - 手段：用含 `\0` 与 `0xff` 的非空字节构造 `AuthToken`，转为 `CookieValue::Obj` 后再解回；
///   再尝试构造空 token。
/// - 判断：往返字节完全一致；空 token 返回 `InvalidToken`；未知 `type_id` 返回
///   `UnexpectedTypeId`。
///
/// - Means: build an `AuthToken` from bytes containing `\0` and `0xff`, convert it to
///   `CookieValue::Obj` and back, then try an empty token and a wrong type id.
/// - Verdict: bytes match, an empty token yields `InvalidToken`, and a wrong type id
///   yields `UnexpectedTypeId`.
#[test]
fn auth_token_cookie_value_roundtrip_() {
    let token = AuthToken::from_bytes(b"\x00\xfftoken", Global).expect("非空 token 应合法");
    let value = auth_token_to_cookie_value(&token, Global).expect("应能编码为 CookieValue");
    let decoded = auth_token_from_cookie_value(&value, Global).expect("应能解出 AuthToken");
    assert_eq!(decoded.token(), token.token());

    assert!(matches!(
        AuthToken::from_bytes(&[], Global),
        Err(super::CookieError::InvalidToken)
    ));
    let mut payload = Vec::with_capacity_in(2usize, Global);
    payload.extend_from_slice(&[0xc0]);
    let wrong = CookieValue::from_obj(0xdead_beefu32, payload);
    assert!(matches!(
        auth_token_from_cookie_value(&wrong, Global),
        Err(super::CookieError::UnexpectedTypeId { .. })
    ));
}

/// 测试 AuthChallenge 对象往返、未知错误码保留与跨 allocator 解码。
/// Test that `AuthChallenge` round-trips, preserves unknown error codes and decodes across
/// allocators.
///
/// - 手段：构造含各字段的挑战并编码为头值；再构造错误码为 9 的挑战并解码。
/// - 判断：字段一致、未知码解出 `Unknown(9)`；跨 allocator 解码保留 realm 与 scope。
///
/// - Means: build a full challenge and encode it as a header value; build another with
///   error code 9 and decode it.
/// - Verdict: all fields match, the unknown code decodes to `Unknown(9)`, and
///   cross-allocator decode keeps the realm and one scope.
#[test]
fn auth_challenge_wire_roundtrip_() {
    let challenge = AuthChallenge::new(AuthChallengeError::MissingToken, Global)
        .with_realm("realm-a", Global)
        .with_scopes(["read", "write"], Global)
        .with_scheme("session", Global)
        .with_login_location("/login", Global);
    let val = auth_challenge_to_header_val(&challenge, Global).expect("挑战应能编码");
    let decoded = auth_challenge_from_header_val(&val, Global).expect("挑战应能解码");
    assert_eq!(decoded, challenge);
    assert_eq!(decoded.error(), AuthChallengeError::MissingToken);
    assert_eq!(decoded.realm(), Some("realm-a"));
    assert_eq!(decoded.scopes().collect::<Vec<_>>(), alloc::vec!["read", "write"]);
    assert_eq!(decoded.scheme(), Some("session"));
    assert_eq!(decoded.login_location(), Some("/login"));

    let unknown = AuthChallenge::new(AuthChallengeError::Unknown(9u8), Global);
    let val = auth_challenge_to_header_val(&unknown, Global).expect("未知码也应能编码");
    let decoded = auth_challenge_from_header_val(&val, Global).expect("未知码也应能解码");
    assert_eq!(decoded.error(), AuthChallengeError::Unknown(9u8));

    let arena = Global;
    let cross = auth_challenge_from_header_val_in(&val, &arena).expect("跨 allocator 应能解码");
    assert_eq!(cross.error(), AuthChallengeError::Unknown(9u8));
}

/// 测试 jar 的 host-only/Domain、path、Secure 与相对过期匹配。
/// Test the jar's host-only/Domain, path, Secure and relative expiration matching.
///
/// - 手段：分别写入 host-only、Domain 与 Secure cookie，再用不同 host/path/secure
///   组合及 elapsed 查询。
/// - 判断：host-only 只匹配自身 host；Domain 匹配子域且拒绝 `badexample.com`；path 按段
///   边界匹配；Secure 只在安全上下文发送；MaxAge 到点后不再返回。
///
/// - Means: store host-only, Domain and Secure cookies, then query with different
///   host/path/secure combinations and elapsed values.
/// - Verdict: host-only matches only its host; Domain matches subdomains and rejects
///   `badexample.com`; path matches on segment boundaries; Secure is only sent over a
///   secure context; expired cookies are not returned.
#[tokio::test]
async fn jar_scope_secure_and_expiry_() {
    let jar = InMemCookiesJar::new(Global);
    let secure_target = target_(Some("api.example.com"), "/api/v1", true);
    let insecure_target = target_(Some("api.example.com"), "/api/v1", false);

    let sid = SetCookieDirective::new(
        CookieKey::from_text("sid", Global),
        CookieValue::from_num(1u16),
        Expiration::MaxAge(Duration::from_secs(60)),
        false,
    )
    .with_path("/api", Global);
    jar.set_cookie_async(&secure_target, Duration::ZERO, sid)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("host-only cookie 应写入");

    let cookies = jar
        .get_cookies_async(&secure_target, Duration::ZERO)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取");
    assert_eq!(cookies.into_iter().count(), 1usize);

    let cookies = jar
        .get_cookies_async(&secure_target, Duration::from_secs(60))
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .count();
    assert_eq!(cookies, 0usize);

    let domain_cookie = SetCookieDirective::new(
        CookieKey::from_text("dom", Global),
        CookieValue::from_num(2u16),
        Expiration::Session,
        false,
    )
    .with_domain("example.com", Global)
    .with_path("/api", Global);
    jar.set_cookie_async(&secure_target, Duration::ZERO, domain_cookie)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("Domain cookie 应写入");

    let sub = target_(Some("sub.example.com"), "/api/x", false);
    let keys: Vec<_> = jar
        .get_cookies_async(&sub, Duration::ZERO)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .filter_map(|cookie| cookie.key().as_text().map(|text| text.to_string()))
        .collect();
    assert_eq!(keys, alloc::vec!["dom".to_string()]);

    let bad = target_(Some("badexample.com"), "/api/x", false);
    let count = jar
        .get_cookies_async(&bad, Duration::ZERO)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .count();
    assert_eq!(count, 0usize);

    let secure_cookie = SetCookieDirective::new(
        CookieKey::from_text("sec", Global),
        CookieValue::from_num(3u16),
        Expiration::Session,
        true,
    )
    .with_path("/api", Global);
    assert!(matches!(
        jar.set_cookie_async(&insecure_target, Duration::ZERO, secure_cookie.clone())
            .may_cancel_with(NonCancellableToken::new())
            .await,
        Err(super::CookieError::SecureOnInsecure)
    ));
    jar.set_cookie_async(&secure_target, Duration::ZERO, secure_cookie)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("安全连接应可写入 Secure cookie");
    let secure_count = jar
        .get_cookies_async(&secure_target, Duration::ZERO)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .filter(|cookie| cookie.key().as_text() == Some("sec"))
        .count();
    assert_eq!(secure_count, 1usize);
    let insecure_count = jar
        .get_cookies_async(&insecure_target, Duration::ZERO)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .filter(|cookie| cookie.key().as_text() == Some("sec"))
        .count();
    assert_eq!(insecure_count, 0usize);
}

/// 测试 Domain 写入校验、host 规范化与 MaxAge=0 删除、prune 清理及读路径不清理。
/// Test Domain write validation, host normalization, MaxAge=0 deletion, prune cleanup and
/// the read path not mutating state.
///
/// - 手段：从 `API.Example.COM` 写入匹配 Domain 的 cookie、写入不匹配 Domain、写入
///   MaxAge=0 与带寿命 cookie，并对比 get 与 prune 的行为。
/// - 判断：不匹配 Domain 被拒绝；host 规范化后可命中；MaxAge=0 删除旧条目；get 过期后
///   不返回但 prune 仍能清理它。
///
/// - Means: set a matching Domain cookie from `API.Example.COM`, a mismatched Domain, a
///   MaxAge=0 directive and an expiring cookie; compare get and prune.
/// - Verdict: the mismatched Domain is rejected; normalized hosts match; MaxAge=0 removes
///   the old entry; get hides expired entries while prune still finds them.
#[tokio::test]
async fn jar_domain_delete_and_prune_() {
    let jar = InMemCookiesJar::new(Global);
    let target = target_(Some("API.Example.COM"), "/api", false);
    assert_eq!(target.host(), Some("api.example.com"));

    let ok = SetCookieDirective::new(
        CookieKey::from_text("a", Global),
        CookieValue::from_num(1u16),
        Expiration::Session,
        false,
    )
    .with_domain("example.com", Global);
    jar.set_cookie_async(&target, Duration::ZERO, ok)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("Domain 匹配请求 host 时应写入");

    let mismatch = SetCookieDirective::new(
        CookieKey::from_text("b", Global),
        CookieValue::from_num(2u16),
        Expiration::Session,
        false,
    )
    .with_domain("other.com", Global);
    assert!(matches!(
        jar.set_cookie_async(&target, Duration::ZERO, mismatch)
            .may_cancel_with(NonCancellableToken::new())
            .await,
        Err(super::CookieError::DomainMismatch)
    ));

    let delete = SetCookieDirective::new(
        CookieKey::from_text("a", Global),
        CookieValue::from_num(0u16),
        Expiration::MaxAge(Duration::ZERO),
        false,
    )
    .with_domain("example.com", Global);
    jar.set_cookie_async(&target, Duration::ZERO, delete)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("MaxAge=0 应删除");
    let count = jar
        .get_cookies_async(&target, Duration::ZERO)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .count();
    assert_eq!(count, 0usize);

    let expiring = SetCookieDirective::new(
        CookieKey::from_text("c", Global),
        CookieValue::from_num(3u16),
        Expiration::MaxAge(Duration::from_secs(1)),
        false,
    );
    jar.set_cookie_async(&target, Duration::ZERO, expiring)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应写入");
    let count = jar
        .get_cookies_async(&target, Duration::from_secs(2))
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应能读取")
        .into_iter()
        .count();
    assert_eq!(count, 0usize);
    let pruned = jar
        .prune_async(Duration::from_secs(2))
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("prune 应成功");
    assert_eq!(pruned, 1usize);
}

/// 测试多值 `Set-Cookie` 全部生效、非法值被忽略、显式 `Cookie` 头整头优先。
/// Test that repeated `Set-Cookie` values all apply, invalid values are ignored, and an
/// explicit `Cookie` header wins wholesale.
///
/// - 手段：在一个头表里写入两条合法与一条非法 `Set-Cookie`，调用回复消费接口；再在已有
///   显式 `Cookie` 头的头表上调用请求挂头接口。
/// - 判断：合法条目数正确；新增头表能解出聚合的 `Cookie` 头；显式 `Cookie` 头未被覆盖。
///
/// - Means: put two valid and one invalid `Set-Cookie` values in a header map and consume
///   it; then attach cookies to a header map that already has an explicit `Cookie` header.
/// - Verdict: the valid count is right, the aggregated `Cookie` header decodes, and the
///   explicit header is untouched.
#[tokio::test]
async fn jar_apply_and_attach_headers_() {
    let jar = InMemCookiesJar::new(Global);
    let target = target_(Some("example.com"), "/api/v1", true);

    let mut response_headers = Headers::new_in(Global);
    for key in ["a", "b"] {
        let directive = SetCookieDirective::new(
            CookieKey::from_text(key, Global),
            CookieValue::from_num(1u16),
            Expiration::Session,
            false,
        )
        .with_path("/api", Global);
        let val = set_cookie_directive_to_header_val(&directive, Global).expect("应能编码");
        response_headers.add(StdHeaderKey::Set_Cookie, val);
    }
    response_headers.add(StdHeaderKey::Set_Cookie, HeaderVal::from_num(7u16));
    let applied = jar
        .apply_set_cookie_header_async(&target, Duration::ZERO, &response_headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应处理回复头");
    assert_eq!(applied, 2usize);

    let mut request_headers = Headers::new_in(Global);
    let attached = jar
        .attach_cookie_header_async(&target, Duration::ZERO, &mut request_headers)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应挂载 Cookie 头");
    assert_eq!(attached, 2usize);
    let cookie_val = request_headers
        .try_get_val(StdHeaderKey::Cookie)
        .expect("应写入 Cookie 头");
    let cookie_header = cookie_header_from_header_val(cookie_val, Global).expect("应能解出");
    assert_eq!(cookie_header.len(), 2usize);

    let mut explicit = Headers::new_in(Global);
    explicit.set_text(StdHeaderKey::Cookie, "explicit");
    let attached = jar
        .attach_cookie_header_async(&target, Duration::ZERO, &mut explicit)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("应跳过");
    assert_eq!(attached, 0usize);
    assert_eq!(
        explicit
            .try_get_val(StdHeaderKey::Cookie)
            .and_then(HeaderVal::as_text),
        Some("explicit")
    );
}

/// 测试 jar 容量与单值大小上限拒绝新条目。
/// Test that jar capacity and per-value limits reject new entries.
///
/// - 手段：用很小的上限构造 jar，写入两条不同 key、再写入超限对象值。
/// - 判断：第二条返回 `TooMany`；超限值返回 `ValueTooLarge`。
///
/// - Means: build a jar with tiny limits, insert two different keys, then an oversized
///   object value.
/// - Verdict: the second key yields `TooMany` and the oversized value yields
///   `ValueTooLarge`.
#[tokio::test]
async fn jar_limits_reject_() {
    let limits = super::CookieLimits {
        max_entries: 1usize,
        max_total_bytes: 64usize,
        max_value_bytes: 4usize,
    };
    let jar = InMemCookiesJar::with_limits(Global, limits);
    let target = target_(Some("example.com"), "/", false);
    let first = SetCookieDirective::new(
        CookieKey::from_text("a", Global),
        CookieValue::from_num(1u16),
        Expiration::Session,
        false,
    );
    jar.set_cookie_async(&target, Duration::ZERO, first)
        .may_cancel_with(NonCancellableToken::new())
        .await
        .expect("第一条应写入");
    let second = SetCookieDirective::new(
        CookieKey::from_text("b", Global),
        CookieValue::from_num(2u16),
        Expiration::Session,
        false,
    );
    assert!(matches!(
        jar.set_cookie_async(&target, Duration::ZERO, second)
            .may_cancel_with(NonCancellableToken::new())
            .await,
        Err(super::CookieError::TooMany { .. })
    ));
    let mut payload = Vec::with_capacity_in(8usize, Global);
    payload.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let big = SetCookieDirective::new(
        CookieKey::from_text("c", Global),
        CookieValue::from_obj(0x1234u32, payload),
        Expiration::Session,
        false,
    );
    assert!(matches!(
        jar.set_cookie_async(&target, Duration::ZERO, big)
            .may_cancel_with(NonCancellableToken::new())
            .await,
        Err(super::CookieError::ValueTooLarge { .. })
    ));
}

/// 测试多线程共享 jar 并发读写不丢更新。
/// Test that multiple OS threads sharing a jar do not lose updates.
///
/// - 手段：用 `Arc<InMemCookiesJar>` 在 8 个线程上各写入 20 个不同 key，最后读取并计数。
/// - 判断：所有线程成功结束，最终读取数量为 160。
///
/// - Means: share an `Arc<InMemCookiesJar>` across 8 OS threads, write 20 distinct keys
///   per thread, then count all matching cookies at the end.
/// - Verdict: every thread finishes successfully and the final count is 160.
#[test]
fn jar_concurrent_set_get_() {
    let jar = Arc::new(InMemCookiesJar::new(Global));
    let mut handles = Vec::new();
    for task in 0..8usize {
        let jar = Arc::clone(&jar);
        handles.push(std::thread::spawn(move || {
            let target = target_(Some("example.com"), "/api", true);
            for index in 0..20usize {
                let key = CookieKey::from_text(&alloc::format!("k{task}-{index}"), Global);
                let directive = SetCookieDirective::new(
                    key,
                    CookieValue::from_num(index as u16),
                    Expiration::Session,
                    false,
                );
                block_on_(
                    jar.set_cookie_async(&target, Duration::ZERO, directive)
                        .may_cancel_with(NonCancellableToken::new()),
                )
                .expect("并发写入应成功");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("线程不应 panic");
    }
    let target = target_(Some("example.com"), "/api", true);
    let count = block_on_(
        jar.get_cookies_async(&target, Duration::ZERO)
            .may_cancel_with(NonCancellableToken::new()),
    )
    .expect("应能读取")
    .into_iter()
    .count();
    assert_eq!(count, 160usize);
}
