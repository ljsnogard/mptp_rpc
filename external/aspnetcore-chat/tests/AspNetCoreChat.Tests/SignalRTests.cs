using System.Net;
using System.Threading.Channels;
using Microsoft.AspNetCore.SignalR.Client;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>T2.5 SignalR 路线：Pull/Push 流、fan-out、回显、多房间、取消、身份与撤销清理。</summary>
public sealed class SignalRTests
{
    /// <summary>
    /// 测试 SignalR Pull/Push 的 fan-out、发送者回显、多房间隔离、重复订阅独立与取消/断开清理。
    /// - 目标：验证 R-API-03/R-STREAM-01/02/R-AUTH-03/Q-08 在 SignalR 路线的行为。
    /// - 手段：alice/bob 登录；创建房间 A/B；两条 Pull 订阅 A 与一条 Pull 订阅 B；alice/bob 各用客户端到服务端 Push 流发送；取消一条订阅；最后停止连接。
    /// - 判断：A 的订阅者按 seq 收到消息且发送者回显；B 不收到 A 的消息；重复订阅各自收到；取消一条不影响其他流；停止连接后房间 A/B 关闭并清理订阅；连接与组计数可观察。
    /// </summary>
    /// <remarks>
    /// Tests SignalR pull/push fan-out, sender echo, multi-room isolation, duplicate-subscription independence, and cancel/cleanup.
    /// - Goal: verify R-API-03/R-STREAM-01/02/R-AUTH-03/Q-08 behavior on the SignalR route.
    /// - Means: alice/bob log in; create rooms A/B; two Pulls on A and one Pull on B; alice/bob send via client-to-server Push streams; cancel one subscription; stop the connections.
    /// - Verdict: subscribers of A receive messages in seq order with echo; B receives no A message; duplicate subscriptions each receive; cancelling one leaves others intact; stopping connections closes A/B and clears subscriptions; connection/group counters are observable.
    /// </remarks>
    [Fact]
    public async Task SignalR_PullPush_FanOutEchoMultiRoomAndLifecycle()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceHttp, aliceCookies) = host.NewClient();
        var (bobHttp, bobCookies) = host.NewClient();
        using var _aliceHttp = aliceHttp;
        using var _bobHttp = bobHttp;
        await aliceHttp.LoginAsync("alice", "alice123");
        await bobHttp.LoginAsync("bob", "bob123");
        var metrics = host.App.Services.GetRequiredService<ChatMetrics>();
        var broker = host.App.Services.GetRequiredService<RoomBroker>();
        var roomA = (await CreateRoomAsync(aliceHttp, "signalr-a")).RoomId;
        var roomB = (await CreateRoomAsync(aliceHttp, "signalr-b")).RoomId;

        await using var aliceConnection = StreamingHelpers.CreateHubConnection(host, aliceCookies);
        await using var bobConnection = StreamingHelpers.CreateHubConnection(host, bobCookies);
        await aliceConnection.StartAsync();
        await bobConnection.StartAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SignalRConnected) >= 2);

        var alicePullA = new TestStream<MessageDto>(
            aliceConnection.StreamAsync<MessageDto>("PullRoom", roomA));
        await using var _alicePullA = alicePullA;
        var alicePullB = new TestStream<MessageDto>(
            aliceConnection.StreamAsync<MessageDto>("PullRoom", roomB));
        await using var _alicePullB = alicePullB;
        var bobPullA = new TestStream<MessageDto>(
            bobConnection.StreamAsync<MessageDto>("PullRoom", roomA));
        await using var _bobPullA = bobPullA;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionStarted) >= 3);
        Assert.True(metrics.Get(ChatEventTypes.SignalRGroupJoined) >= 3);

        var alicePush = Channel.CreateUnbounded<SendMessageRequest>();
        var aliceSendTask = aliceConnection.SendAsync("PushRoom", roomA, alicePush.Reader);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushStarted) >= 1);
        await alicePush.Writer.WriteAsync(new SendMessageRequest { Text = "hello-1" });
        var aliceFirst = await StreamingHelpers.ReadOneAsync(alicePullA.Reader);
        var bobFirst = await StreamingHelpers.ReadOneAsync(bobPullA.Reader);
        Assert.Equal(1, aliceFirst.Seq);
        Assert.Equal("hello-1", aliceFirst.Text);
        Assert.Equal("Alice", aliceFirst.SenderName);
        Assert.Equal(aliceFirst.Seq, bobFirst.Seq);
        Assert.False(await StreamingHelpers.HasItemWithinAsync(alicePullB.Reader));

        var bobPush = Channel.CreateUnbounded<SendMessageRequest>();
        var bobSendTask = bobConnection.SendAsync("PushRoom", roomA, bobPush.Reader);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushStarted) >= 2);
        await bobPush.Writer.WriteAsync(new SendMessageRequest { Text = "hello-2" });
        var aliceSecond = await StreamingHelpers.ReadOneAsync(alicePullA.Reader);
        var bobSecond = await StreamingHelpers.ReadOneAsync(bobPullA.Reader);
        Assert.Equal(2, aliceSecond.Seq);
        Assert.Equal("Bob", aliceSecond.SenderName);
        Assert.Equal(aliceSecond.Seq, bobSecond.Seq);

        var alicePullA2 = new TestStream<MessageDto>(
            aliceConnection.StreamAsync<MessageDto>("PullRoom", roomA));
        await using var _alicePullA2 = alicePullA2;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionStarted) >= 4);
        Assert.Equal(2, broker.FindRoom(roomA)!.ParticipantCount);
        await bobPush.Writer.WriteAsync(new SendMessageRequest { Text = "hello-3" });
        var a3 = await StreamingHelpers.ReadOneAsync(alicePullA.Reader);
        var b3 = await StreamingHelpers.ReadOneAsync(bobPullA.Reader);
        var a2Third = await StreamingHelpers.ReadOneAsync(alicePullA2.Reader);
        Assert.Equal(3, a3.Seq);
        Assert.Equal(a3.Seq, b3.Seq);
        Assert.Equal(a3.Seq, a2Third.Seq);

        await alicePullA2.DisposeAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionEnded) >= 1,
            because: "cancelled SignalR pull stream was not cleaned up");
        await bobPush.Writer.WriteAsync(new SendMessageRequest { Text = "hello-4" });
        var a4 = await StreamingHelpers.ReadOneAsync(alicePullA.Reader);
        var b4 = await StreamingHelpers.ReadOneAsync(bobPullA.Reader);
        Assert.Equal(4, a4.Seq);
        Assert.Equal(a4.Seq, b4.Seq);
        Assert.False(await StreamingHelpers.HasItemWithinAsync(alicePullA2.Reader, 100));

        alicePush.Writer.TryComplete();
        bobPush.Writer.TryComplete();
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushEnded) >= 2,
            because: "SignalR push streams did not end after client completion");
        await Task.WhenAll(aliceSendTask, bobSendTask).WaitAsync(TimeSpan.FromSeconds(5));

        await alicePullA.DisposeAsync();
        await alicePullB.DisposeAsync();
        await bobPullA.DisposeAsync();
        await aliceConnection.StopAsync();
        await bobConnection.StopAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => broker.FindRoom(roomA) is null,
            because: "room A was not closed after its last participant left");
        await StreamingHelpers.WaitUntilAsync(
            () => broker.FindRoom(roomB) is null,
            because: "room B was not closed after its last participant left");
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SignalRDisconnected) >= 2,
            because: "SignalR OnDisconnectedAsync did not run for both connections");
        Assert.True(metrics.Get(ChatEventTypes.SignalRGroupLeft) >= 3);
    }

    /// <summary>
    /// 测试 SignalR Push 无效项不写入不广播并终止该流，正常完成/错误语义可观察。
    /// - 目标：验证 Q-08 的无效 Push 项策略与 O-06 的完成/错误观察点。
    /// - 手段：alice/bob 订阅同一房间；alice 的客户端到服务端 Push 先发有效项，再发空白文本。
    /// - 判断：有效项被两个 Pull 流收到且 history 只有 seq=1；无效项后 push_ended/push_invalid_item 指标出现，两个 Pull 流不再收到新消息，历史没有新增；发送流任务结果作为观察记录。
    /// </summary>
    /// <remarks>
    /// Tests that an invalid SignalR push item is not stored or broadcast and terminates that stream.
    /// - Goal: verify Q-08 invalid-push behavior and the O-06 completion/error observation.
    /// - Means: alice/bob subscribe to one room; alice sends a valid item then a blank text through the client-to-server Push stream.
    /// - Verdict: the valid item reaches both Pull streams and history has only seq=1; after the invalid item, push_ended/push_invalid_item counters appear, neither Pull receives more items, and history gains nothing; the send task outcome is recorded as an observation.
    /// </remarks>
    [Fact]
    public async Task SignalR_InvalidPushItem_TerminatesStreamWithoutStoring()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceHttp, aliceCookies) = host.NewClient();
        var (bobHttp, bobCookies) = host.NewClient();
        using var _aliceHttp = aliceHttp;
        using var _bobHttp = bobHttp;
        await aliceHttp.LoginAsync("alice", "alice123");
        await bobHttp.LoginAsync("bob", "bob123");
        var metrics = host.App.Services.GetRequiredService<ChatMetrics>();
        var broker = host.App.Services.GetRequiredService<RoomBroker>();
        var roomId = (await CreateRoomAsync(aliceHttp, "signalr-invalid")).RoomId;

        await using var aliceConnection = StreamingHelpers.CreateHubConnection(host, aliceCookies);
        await using var bobConnection = StreamingHelpers.CreateHubConnection(host, bobCookies);
        await aliceConnection.StartAsync();
        await bobConnection.StartAsync();
        var alicePull = new TestStream<MessageDto>(
            aliceConnection.StreamAsync<MessageDto>("PullRoom", roomId));
        await using var _alicePull = alicePull;
        var bobPull = new TestStream<MessageDto>(
            bobConnection.StreamAsync<MessageDto>("PullRoom", roomId));
        await using var _bobPull = bobPull;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionStarted) >= 2);

        var push = Channel.CreateUnbounded<SendMessageRequest>();
        var sendTask = aliceConnection.SendAsync("PushRoom", roomId, push.Reader);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushStarted) >= 1);
        await push.Writer.WriteAsync(new SendMessageRequest { Text = "ok" });
        var aliceFirst = await StreamingHelpers.ReadOneAsync(alicePull.Reader);
        var bobFirst = await StreamingHelpers.ReadOneAsync(bobPull.Reader);
        Assert.Equal(1, aliceFirst.Seq);
        Assert.Equal(aliceFirst.Seq, bobFirst.Seq);

        await push.Writer.WriteAsync(new SendMessageRequest { Text = "   " });
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushInvalidItem) >= 1
                && metrics.Get(ChatEventTypes.PushEnded) >= 1,
            because: "invalid SignalR push item did not terminate the stream");
        Assert.False(await StreamingHelpers.HasItemWithinAsync(alicePull.Reader, 300));
        Assert.False(await StreamingHelpers.HasItemWithinAsync(bobPull.Reader, 300));
        var history = broker.GetHistory(roomId, new HistoryPaging { Limit = 10 });
        Assert.NotNull(history);
        Assert.Single(history!.Items);
        Assert.Equal(1, history.Items[0].Seq);
        Assert.Equal(2, broker.FindRoom(roomId)!.ParticipantCount);

        // 观测：客户端发流任务可能完成、fault 或仍在等待，取决于 SignalR 的错误完成通知；
        // 记录但不把它当协议级最终回执（O-06）。
        var completed = await Task.WhenAny(sendTask, Task.Delay(TimeSpan.FromSeconds(2))) == sendTask;
        var sendOutcome = !completed
            ? "pending"
            : sendTask.IsFaulted
                ? sendTask.Exception?.GetBaseException().GetType().Name ?? "faulted"
                : "completed";
        metrics.Record("test_signalr_send_task_outcome", detail: sendOutcome);
    }

    /// <summary>
    /// 测试管理员撤销 alice 的会话会中止其 SignalR 连接与现有 Pull 流并清理房间。
    /// - 目标：验证 R-AUTH-03/S-E2E-10 的会话撤销级联与请求级身份失效。
    /// - 手段：alice 登录并连接 Hub、订阅房间；管理员按 Q-03 路径删除 alice 会话；观察 Closed 事件、订阅清理与后续 HTTP 请求。
    /// - 判断：管理员删除成功；alice 连接收到 Closed；pull 订阅结束、房间在最后参与者离开后关闭；SignalR 撤销中止指标出现；alice 后续 HTTP 请求 401。
    /// </summary>
    /// <remarks>
    /// Tests that an admin session revocation aborts alice's SignalR connection and pull stream and cleans up the room.
    /// - Goal: verify R-AUTH-03/S-E2E-10 revocation cascade and per-request identity invalidation.
    /// - Means: alice logs in, connects to the hub and subscribes; admin deletes alice's session via the Q-03 path; observe the Closed event, subscription cleanup, and a later HTTP request.
    /// - Verdict: admin delete succeeds; alice's connection raises Closed; the pull subscription ends and the room closes after its last participant leaves; the SignalR revocation metric appears; alice's next HTTP request is 401.
    /// </remarks>
    [Fact]
    public async Task SignalR_SessionRevocation_AbortsConnectionAndStreams()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceHttp, aliceCookies) = host.NewClient();
        var (adminHttp, _) = host.NewClient();
        using var _aliceHttp = aliceHttp;
        using var _adminHttp = adminHttp;
        var aliceAuth = await aliceHttp.LoginAsync("alice", "alice123");
        await adminHttp.LoginAsync("admin", "admin123");
        var metrics = host.App.Services.GetRequiredService<ChatMetrics>();
        var broker = host.App.Services.GetRequiredService<RoomBroker>();
        var roomId = (await CreateRoomAsync(aliceHttp, "signalr-revoke")).RoomId;

        await using var connection = StreamingHelpers.CreateHubConnection(host, aliceCookies);
        var closed = new TaskCompletionSource<Exception?>(
            TaskCreationOptions.RunContinuationsAsynchronously);
        connection.Closed += exception =>
        {
            closed.TrySetResult(exception);
            return Task.CompletedTask;
        };
        await connection.StartAsync();
        var pull = new TestStream<MessageDto>(
            connection.StreamAsync<MessageDto>("PullRoom", roomId));
        await using var _pull = pull;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionStarted) >= 1);

        var delete = await adminHttp.DeleteAsync($"auth/sessions/{aliceAuth.SessionId}");
        Assert.Equal(HttpStatusCode.NoContent, delete.StatusCode);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SignalRRevokedAbort) >= 1,
            because: "SignalR revocation callback was not invoked");
        await closed.Task.WaitAsync(TimeSpan.FromSeconds(5));
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionEnded) >= 1,
            because: "pull subscription was not cleaned up on session revocation");
        await StreamingHelpers.WaitUntilAsync(
            () => broker.FindRoom(roomId) is null,
            because: "room was not closed after revocation ended its last participant");
        Assert.True(metrics.Get(ChatEventTypes.SignalRRevokedAbort) >= 1);
        var after = await aliceHttp.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Unauthorized, after.StatusCode);
        Assert.Contains("login_required", after.Header(AuthChallenge.HeaderName));
    }

    /// <summary>
    /// 测试未登录不能建立 SignalR 连接。
    /// - 目标：验证流建立前认证（R-AUTH-03）在 Hub 端点与 Hub [Authorize] 上的效果。
    /// - 手段：不登录，用空 Cookie 容器创建 HubConnection 并 StartAsync。
    /// - 判断：连接启动抛出认证/HTTP 握手异常，无法建立连接。
    /// </summary>
    /// <remarks>
    /// Tests that an anonymous client cannot establish a SignalR connection.
    /// - Goal: verify pre-stream authentication (R-AUTH-03) via hub endpoint authorization and the hub [Authorize].
    /// - Means: without logging in, build a HubConnection with an empty cookie container and call StartAsync.
    /// - Verdict: StartAsync throws an authentication/HTTP handshake exception and no connection is established.
    /// </remarks>
    [Fact]
    public async Task SignalR_AnonymousConnection_IsRejected()
    {
        await using var host = await TestHost.StartAsync();
        var cookies = new CookieContainer();
        await using var connection = StreamingHelpers.CreateHubConnection(host, cookies);
        var exception = await Record.ExceptionAsync(() => connection.StartAsync());
        Assert.NotNull(exception);
        Assert.Equal(HubConnectionState.Disconnected, connection.State);
    }

    private static async Task<RoomDto> CreateRoomAsync(HttpClient client, string name)
    {
        var response = await client.PostJsonAsync("rooms", new { name });
        Assert.Equal(HttpStatusCode.Created, response.StatusCode);
        return await response.ReadJsonAsync<RoomDto>();
    }
}
