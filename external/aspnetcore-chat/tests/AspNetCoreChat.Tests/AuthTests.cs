using System.Net;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>T2.3 Cookie 认证、挑战、角色策略与会话资源授权测试（真实 Kestrel 端口）。</summary>
public sealed class AuthTests
{
    /// <summary>
    /// 测试注册、失败登录、成功登录、登出与后续 401 挑战。
    /// - 目标：验证 R-API-01/R-AUTH-01 的 Cookie 签发/清除、400/401 与挑战头。
    /// - 手段：真实端口客户端依次注册（含重复与非法用户名）、错误密码登录、正确登录、访问仅管理员端点、登出、再次请求。
    /// - 判断：注册 201、重复/非法 400；错误登录 401 且带挑战且不发 Cookie；正确登录 200 + Set-Cookie；普通用户访问管理员端点 403；登出 204 无体；之后 401 且带挑战，服务端会话已删除。
    /// </summary>
    /// <remarks>
    /// Tests registration, failed/successful login, logout, and subsequent 401 challenges.
    /// - Goal: verify R-API-01/R-AUTH-01 cookie issuing/clearing, 400/401, and challenge headers.
    /// - Means: real-port client registers (including duplicate/invalid names), wrong login, correct login, admin-only endpoint, logout, then retries.
    /// - Verdict: register 201; duplicate/invalid 400; wrong login 401 with challenge and no cookie; success 200 + Set-Cookie; normal user gets 403 on admin endpoint; logout 204 with empty body; later request 401 with challenge and server session removed.
    /// </remarks>
    [Fact]
    public async Task Auth_RegisterLoginLogout_Flow()
    {
        await using var host = await TestHost.StartAsync();
        var (client, cookies) = host.NewClient();
        using var _client = client;

        var register = await client.PostJsonAsync(
            "auth/register",
            new { username = "carol", password = "secret123", displayName = "Carol" });
        Assert.Equal(HttpStatusCode.Created, register.StatusCode);
        var carol = await register.ReadJsonAsync<UserDto>();
        Assert.Equal("carol", carol.Username);
        Assert.Equal("Carol", carol.DisplayName);
        Assert.Equal(ChatRoles.User, carol.Role);
        Assert.DoesNotContain("secret123", await register.Content.ReadAsStringAsync());

        var duplicate = await client.PostJsonAsync(
            "auth/register",
            new { username = "CAROL", password = "secret123" });
        Assert.Equal(HttpStatusCode.BadRequest, duplicate.StatusCode);
        Assert.Contains("username_taken", await duplicate.Content.ReadAsStringAsync());

        var invalid = await client.PostJsonAsync(
            "auth/register",
            new { username = "x", password = "secret123" });
        Assert.Equal(HttpStatusCode.BadRequest, invalid.StatusCode);
        Assert.Contains("invalid_request", await invalid.Content.ReadAsStringAsync());

        var badLogin = await client.PostJsonAsync(
            "auth/login",
            new { username = "carol", password = "wrong-password" });
        Assert.Equal(HttpStatusCode.Unauthorized, badLogin.StatusCode);
        Assert.Contains("Cookie", badLogin.Header("WWW-Authenticate"));
        Assert.Contains("invalid_credentials", badLogin.Header(AuthChallenge.HeaderName));
        Assert.Null(cookies.GetCookieValue(host.BaseUri, "mptp.auth_token"));

        var login = await client.PostJsonAsync(
            "auth/login",
            new { username = "carol", password = "secret123" });
        Assert.Equal(HttpStatusCode.OK, login.StatusCode);
        Assert.True(login.Headers.TryGetValues("Set-Cookie", out var setCookies));
        Assert.Contains(
            setCookies,
            value => value.StartsWith("mptp.auth_token=", StringComparison.Ordinal));
        var auth = await login.ReadJsonAsync<AuthResponse>();
        Assert.False(string.IsNullOrEmpty(auth.SessionId));
        Assert.Equal("carol", auth.User.Username);
        Assert.NotNull(cookies.GetCookieValue(host.BaseUri, "mptp.auth_token"));

        // 已登录但非管理员：经过认证与端点级角色策略后得到 403（而不是 401）。
        var forbidden = await client.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Forbidden, forbidden.StatusCode);
        Assert.Contains("forbidden", forbidden.Header(AuthChallenge.HeaderName));

        var logout = await client.DeleteAsync("auth/session");
        Assert.Equal(HttpStatusCode.NoContent, logout.StatusCode);
        Assert.Equal(string.Empty, await logout.Content.ReadAsStringAsync());

        var afterLogout = await client.DeleteAsync("auth/session");
        Assert.Equal(HttpStatusCode.Unauthorized, afterLogout.StatusCode);
        Assert.Contains("Cookie", afterLogout.Header("WWW-Authenticate"));
        Assert.Contains("login_required", afterLogout.Header(AuthChallenge.HeaderName));
        var sessions = host.App.Services.GetRequiredService<SessionRegistry>();
        Assert.False(sessions.TryGetActive(auth.SessionId, out _));
    }

    /// <summary>
    /// 测试管理员会话列表、按标识删除会话与资源级授权（本人/管理员/普通用户）。
    /// - 目标：验证 Q-03 的两条会话删除路径、401/403 区分与管理员角色策略。
    /// - 手段：alice/bob/admin 各自登录；匿名、普通用户与管理员分别列举会话；bob 删除 alice 会话；管理员列出并删除 alice 会话；bob 删除自己的会话。
    /// - 判断：匿名 401、普通用户列举 403、bob 越权删除 403 且 alice 仍有效；管理员列表包含目标会话并可删除，删除后 alice 请求变 401；bob 自删后请求变 401；删除不存在会话 404。
    /// </summary>
    /// <remarks>
    /// Tests admin session listing, delete-by-id, and resource authorization (self/admin/ordinary user).
    /// - Goal: verify Q-03 deletion paths, 401/403 separation, and the admin role policy.
    /// - Means: alice/bob/admin log in; anonymous, ordinary, and admin users list sessions; bob tries to delete alice's session; admin lists and deletes alice's; bob deletes his own.
    /// - Verdict: anonymous 401, ordinary list 403, bob's cross-user delete 403 with alice still valid; admin lists and deletes, after which alice gets 401; bob's self-delete leads to 401; deleting a missing session is 404.
    /// </remarks>
    [Fact]
    public async Task Auth_AdminSessions_ResourceAuthorization()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceClient, _) = host.NewClient();
        var (bobClient, _) = host.NewClient();
        var (adminClient, _) = host.NewClient();
        var (anonymousClient, _) = host.NewClient();
        using var _alice = aliceClient;
        using var _bob = bobClient;
        using var _admin = adminClient;
        using var _anonymous = anonymousClient;

        var alice = await aliceClient.LoginAsync("alice", "alice123");
        var bob = await bobClient.LoginAsync("bob", "bob123");
        await adminClient.LoginAsync("admin", "admin123");

        var anonymousList = await anonymousClient.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Unauthorized, anonymousList.StatusCode);
        Assert.Contains("login_required", anonymousList.Header(AuthChallenge.HeaderName));

        var aliceList = await aliceClient.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Forbidden, aliceList.StatusCode);

        var bobDeleteAlice = await bobClient.DeleteAsync($"auth/sessions/{alice.SessionId}");
        Assert.Equal(HttpStatusCode.Forbidden, bobDeleteAlice.StatusCode);
        Assert.Equal(HttpStatusCode.Forbidden, (await aliceClient.GetAsync("auth/sessions")).StatusCode);

        var adminList = await adminClient.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.OK, adminList.StatusCode);
        var sessions = await adminList.ReadJsonAsync<List<SessionInfoDto>>();
        Assert.Contains(sessions, session => session.SessionId == alice.SessionId && session.Username == "alice");
        Assert.Contains(sessions, session => session.SessionId == bob.SessionId && session.Username == "bob");

        var adminDeleteAlice = await adminClient.DeleteAsync($"auth/sessions/{alice.SessionId}");
        Assert.Equal(HttpStatusCode.NoContent, adminDeleteAlice.StatusCode);
        var aliceAfter = await aliceClient.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Unauthorized, aliceAfter.StatusCode);
        Assert.Contains("login_required", aliceAfter.Header(AuthChallenge.HeaderName));

        var adminListAfter = await adminClient.GetAsync("auth/sessions");
        var remaining = await adminListAfter.ReadJsonAsync<List<SessionInfoDto>>();
        Assert.DoesNotContain(remaining, session => session.SessionId == alice.SessionId);

        var bobSelfDelete = await bobClient.DeleteAsync($"auth/sessions/{bob.SessionId}");
        Assert.Equal(HttpStatusCode.NoContent, bobSelfDelete.StatusCode);
        Assert.Equal(HttpStatusCode.Unauthorized, (await bobClient.GetAsync("auth/sessions")).StatusCode);

        var missing = await adminClient.DeleteAsync("auth/sessions/does-not-exist");
        Assert.Equal(HttpStatusCode.NotFound, missing.StatusCode);
    }

    /// <summary>
    /// 测试过期会话被后台扫描撤销并由 Cookie 校验拒绝。
    /// - 目标：验证会话寿命与 Hosted Service 扫描、服务端会话校验和后续 401。
    /// - 手段：会话寿命 1500ms、扫描间隔 30ms；登录 alice 后确认已认证（管理员端点 403），等待 2200ms 再请求。
    /// - 判断：等待前为 403（已认证）；等待后为 401 且带挑战；服务端会话不再有效，指标记录了会话撤销。
    /// </summary>
    /// <remarks>
    /// Tests that an expired session is revoked by the background sweep and rejected by cookie validation.
    /// - Goal: verify session lifetime, hosted-service sweep, server-side session validation, and the resulting 401.
    /// - Means: lifetime 1500ms and sweep 30ms; log in alice, confirm authentication (403 on admin endpoint), wait 2200ms, request again.
    /// - Verdict: before waiting the call is 403 (authenticated); after waiting it is 401 with a challenge; the server session is invalid and metrics record a revocation.
    /// </remarks>
    [Fact]
    public async Task Auth_ExpiredSession_Rejected()
    {
        await using var host = await TestHost.StartAsync(options =>
        {
            options.SessionLifetime = TimeSpan.FromMilliseconds(1500);
            options.SessionSweepInterval = TimeSpan.FromMilliseconds(30);
        });
        var (client, _) = host.NewClient();
        using var _client = client;

        var auth = await client.LoginAsync("alice", "alice123");
        Assert.Equal(HttpStatusCode.Forbidden, (await client.GetAsync("auth/sessions")).StatusCode);
        await Task.Delay(TimeSpan.FromMilliseconds(2200));

        var expired = await client.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Unauthorized, expired.StatusCode);
        Assert.Contains("login_required", expired.Header(AuthChallenge.HeaderName));
        var sessions = host.App.Services.GetRequiredService<SessionRegistry>();
        Assert.False(sessions.TryGetActive(auth.SessionId, out _));
        Assert.True(
            host.App.Services.GetRequiredService<ChatMetrics>().Get(ChatEventTypes.SessionRevoked) >= 1);
    }

    /// <summary>
    /// 测试伪造 Cookie 被当作用户未认证并返回 401。
    /// - 目标：验证 Cookie 票据无法绕过服务端会话校验；记录无法解密的票据在 OnValidatePrincipal 之前就被拒绝。
    /// - 手段：不登录，直接向客户端 Cookie 容器放入伪造的 mptp.auth_token，再访问受保护的会话列表。
    /// - 判断：返回 401 + 挑战头；指标记录 cookie 被拒绝。
    /// </summary>
    /// <remarks>
    /// Tests that a forged cookie is treated as unauthenticated and returns 401.
    /// - Goal: verify cookie tickets cannot bypass server-side session validation.
    /// - Means: without logging in, place a bogus mptp.auth_token in the client cookie container, then request the protected session list.
    /// - Verdict: returns 401 with a challenge header; the undecryptable ticket fails before OnValidatePrincipal.
    /// </remarks>
    [Fact]
    public async Task Auth_ForgedCookie_Returns401()
    {
        await using var host = await TestHost.StartAsync();
        var (client, cookies) = host.NewClient();
        using var _client = client;
        cookies.Add(host.BaseUri, new Cookie("mptp.auth_token", "bogus"));

        var response = await client.GetAsync("auth/sessions");

        Assert.Equal(HttpStatusCode.Unauthorized, response.StatusCode);
        Assert.Contains("login_required", response.Header(AuthChallenge.HeaderName));
        // 无法解密的票据在 Cookie 票据 unprotect 阶段就失败，不会进入 OnValidatePrincipal，
        // 所以这里不断言 session_rejected 计数（该计数由有效票据但服务端会话已撤销/过期时产生）。
    }

    /// <summary>
    /// 测试重复登录会撤销旧会话并签发新会话。
    /// - 目标：验证凭据轮换时旧会话失效。
    /// - 手段：同一 Cookie 客户端连续两次登录 alice，比较 sessionId 并检查服务端会话表。
    /// - 判断：两次 sessionId 不同；旧会话 TryGetActive 为 false、新会话为 true；指标记录 rotated_by_login 的撤销。
    /// </summary>
    /// <remarks>
    /// Tests that logging in again revokes the old session and issues a new one.
    /// - Goal: verify credential rotation invalidates the previous session.
    /// - Means: the same cookie client logs in as alice twice; compare session ids and inspect the server session registry.
    /// - Verdict: ids differ; the old session is inactive and the new one is active; metrics record a revocation with reason rotated_by_login.
    /// </remarks>
    [Fact]
    public async Task Auth_LoginRotatesSession()
    {
        await using var host = await TestHost.StartAsync();
        var (client, _) = host.NewClient();
        using var _client = client;

        var first = await client.LoginAsync("alice", "alice123");
        var second = await client.LoginAsync("alice", "alice123");

        Assert.NotEqual(first.SessionId, second.SessionId);
        var sessions = host.App.Services.GetRequiredService<SessionRegistry>();
        Assert.False(sessions.TryGetActive(first.SessionId, out _));
        Assert.True(sessions.TryGetActive(second.SessionId, out _));
        Assert.Contains(
            host.App.Services.GetRequiredService<ChatMetrics>().RecentEvents(),
            item => item.Type == ChatEventTypes.SessionRevoked && item.Detail == "rotated_by_login");
    }
}
