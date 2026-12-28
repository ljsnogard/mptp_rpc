using System.Net;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>T2.4 默认 Head 与调用者感知的静态自省测试。</summary>
public sealed class HeadTests
{
    /// <summary>
    /// 测试默认 Head 在匿名/普通用户/管理员下返回不同方法集、无体且不执行业务动作。
    /// - 目标：验证 R-API-05/Q-06/Q-07/O-11 的端点元数据枚举、IAuthorizationService 复用与无副作用。
    /// - 手段：对 /emoticons/1/content、/emoticons/1、/auth/sessions、/admin/overview、/rooms/1/events、/rpc/user-service 发 HEAD，分别用匿名/用户/管理员；对比 HTTP 调用结果；检查 action 计数。
    /// - 判断：匿名/登录/管理员得到预期方法集（如 /auth/sessions：Head vs Head,View；/emoticons/1：Head vs Head,Drop）；HEAD 响应体为空；action 计数器不增加；不存在路径 404。
    /// </summary>
    /// <remarks>
    /// Tests default HEAD with anonymous/user/admin callers: differing method sets, empty body, and no business action execution.
    /// - Goal: verify R-API-05/Q-06/Q-07/O-11 endpoint metadata enumeration, reuse of IAuthorizationService, and absence of side effects.
    /// - Means: HEAD /emoticons/1/content, /emoticons/1, /auth/sessions, /admin/overview, /rooms/1/events, /rpc/user-service with anonymous/user/admin callers; compare actual calls; check action counters.
    /// - Verdict: each caller gets the expected set (e.g. /auth/sessions: Head vs Head,View; /emoticons/1: Head vs Head,Drop); HEAD bodies are empty; action counters do not increase; an unknown path is 404.
    /// </remarks>
    [Fact]
    public async Task DefaultHead_ReturnsCallerAwareMethods_WithoutExecutingActions()
    {
        await using var host = await TestHost.StartAsync();
        var (anonymousClient, _) = host.NewClient();
        var (userClient, _) = host.NewClient();
        var (adminClient, _) = host.NewClient();
        using var _anonymous = anonymousClient;
        using var _user = userClient;
        using var _admin = adminClient;
        await userClient.LoginAsync("alice", "alice123");
        await adminClient.LoginAsync("admin", "admin123");
        var metrics = host.App.Services.GetRequiredService<ChatMetrics>();

        var beforeActions = metrics.Counters()
            .Where(pair => pair.Key.StartsWith("action:", StringComparison.Ordinal))
            .ToDictionary(pair => pair.Key, pair => pair.Value);

        var contentAnonymous = await HeadAsync(anonymousClient, "emoticons/1/content");
        Assert.Equal(HttpStatusCode.OK, contentAnonymous.StatusCode);
        Assert.Equal("Head,View", contentAnonymous.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        Assert.Equal(string.Empty, await contentAnonymous.Content.ReadAsStringAsync());
        Assert.Equal(0, contentAnonymous.Content.Headers.ContentLength ?? 0);

        var contentUser = await HeadAsync(userClient, "emoticons/1/content");
        Assert.Equal("Head,View", contentUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var resourceAnonymous = await HeadAsync(anonymousClient, "emoticons/1");
        Assert.Equal("Head", resourceAnonymous.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var resourceUser = await HeadAsync(userClient, "emoticons/1");
        Assert.Equal("Head,Drop", resourceUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var resourceAdmin = await HeadAsync(adminClient, "emoticons/1");
        Assert.Equal("Head,Drop", resourceAdmin.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var sessionsAnonymous = await HeadAsync(anonymousClient, "auth/sessions");
        Assert.Equal("Head", sessionsAnonymous.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var sessionsUser = await HeadAsync(userClient, "auth/sessions");
        Assert.Equal("Head", sessionsUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var sessionsAdmin = await HeadAsync(adminClient, "auth/sessions");
        Assert.Equal("Head,View", sessionsAdmin.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var overviewUser = await HeadAsync(userClient, "admin/overview");
        Assert.Equal("Head", overviewUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var overviewAdmin = await HeadAsync(adminClient, "admin/overview");
        Assert.Equal("Head,View", overviewAdmin.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var eventsAnonymous = await HeadAsync(anonymousClient, "rooms/1/events");
        Assert.Equal("Head", eventsAnonymous.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var eventsUser = await HeadAsync(userClient, "rooms/1/events");
        Assert.Equal("Head,View,Pull", eventsUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var callAnonymous = await HeadAsync(anonymousClient, "rpc/user-service");
        Assert.Equal("Head", callAnonymous.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var callUser = await HeadAsync(userClient, "rpc/user-service");
        Assert.Equal("Head,Call", callUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var roomsAnonymous = await HeadAsync(anonymousClient, "rooms");
        Assert.Equal("Head,View", roomsAnonymous.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));
        var roomsUser = await HeadAsync(userClient, "rooms");
        Assert.Equal("Head,View,Post", roomsUser.Header(DefaultHeadIntrospectionMiddleware.AvailableMethodsHeaderName));

        var missing = await HeadAsync(anonymousClient, "does-not-exist");
        Assert.Equal(HttpStatusCode.NotFound, missing.StatusCode);

        var afterActions = metrics.Counters()
            .Where(pair => pair.Key.StartsWith("action:", StringComparison.Ordinal))
            .ToDictionary(pair => pair.Key, pair => pair.Value);
        Assert.Equal(beforeActions.Values.Sum(), afterActions.Values.Sum());
        foreach (var (name, count) in beforeActions)
        {
            Assert.Equal(count, afterActions.GetValueOrDefault(name));
        }
        Assert.True(metrics.Get(ChatEventTypes.HeadIntrospected) >= 10);
    }

    private static Task<HttpResponseMessage> HeadAsync(HttpClient client, string path)
    {
        return client.SendAsync(new HttpRequestMessage(HttpMethod.Head, path));
    }
}
