using System.Net;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>T2.7 R-OBS-01：管理观测面、指标事件与敏感内容不泄漏。</summary>
public sealed class ObservabilityTests
{
    /// <summary>
    /// 测试管理员观测端点可见计数/事件、普通用户 403、匿名 401，且不泄漏消息正文。
    /// - 目标：验证 R-OBS-01 的可观测性与凭据/正文保密边界。
    /// - 手段：alice 创建房间并用 RoomBroker 发一条带标记正文的消息；admin 登录后 GET /admin/overview；检查 JSON 与 ChatMetrics 事件；另用 bob 与匿名访问。
    /// - 判断：admin 200 且包含 message_accepted 等计数与 load 事件；响应与事件中都不含消息正文；bob 403、匿名 401。
    /// </summary>
    /// <remarks>
    /// Tests that the admin observability endpoint exposes counters/events, normal user gets 403, anonymous gets 401, and message text is not leaked.
    /// - Goal: verify R-OBS-01 observability and the confidentiality boundary for credentials/message bodies.
    /// - Means: alice creates a room and sends a marked message via RoomBroker; admin logs in and GETs /admin/overview; inspect JSON and ChatMetrics events; bob and anonymous also access.
    /// - Verdict: admin gets 200 with counters such as message_accepted and recent events; neither response nor events contain the message text; bob gets 403; anonymous gets 401.
    /// </remarks>
    [Fact]
    public async Task AdminOverview_ShowsObservability_WithoutMessageBody()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceHttp, _) = host.NewClient();
        var (bobHttp, _) = host.NewClient();
        var (adminHttp, _) = host.NewClient();
        var (anonymousHttp, _) = host.NewClient();
        using var _alice = aliceHttp;
        using var _bob = bobHttp;
        using var _admin = adminHttp;
        using var _anonymous = anonymousHttp;
        await aliceHttp.LoginAsync("alice", "alice123");
        await bobHttp.LoginAsync("bob", "bob123");
        await adminHttp.LoginAsync("admin", "admin123");
        var metrics = host.App.Services.GetRequiredService<ChatMetrics>();
        var users = host.App.Services.GetRequiredService<UserStore>();
        var broker = host.App.Services.GetRequiredService<RoomBroker>();
        var alice = users.FindByUsername("alice")!;
        const string secret = "TOP_SECRET_MESSAGE_TEXT";
        var room = broker.CreateRoom("observability-room", null, alice.Id).Room!;
        var lease = broker.BeginPush(room.RoomId, alice.Id)!;
        Assert.True(broker.AcceptMessage(lease, alice.Id, secret).Ok);

        var overview = await adminHttp.GetAsync("admin/overview");
        Assert.Equal(HttpStatusCode.OK, overview.StatusCode);
        var json = await overview.Content.ReadAsStringAsync();
        Assert.Contains("message_accepted", json);
        Assert.Contains("recentEvents", json);
        Assert.DoesNotContain(secret, json);
        Assert.DoesNotContain(
            metrics.RecentEvents().Select(item => item.Detail ?? string.Empty),
            detail => detail.Contains(secret, StringComparison.Ordinal));

        Assert.Equal(HttpStatusCode.Forbidden, (await bobHttp.GetAsync("admin/overview")).StatusCode);
        var anonymous = await anonymousHttp.GetAsync("admin/overview");
        Assert.Equal(HttpStatusCode.Unauthorized, anonymous.StatusCode);
        Assert.Contains("login_required", anonymous.Header(AuthChallenge.HeaderName));

        Assert.True(broker.EndPush(lease));
        lease.Dispose();
    }
}
