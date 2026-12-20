using System.Net;
using System.Net.WebSockets;
using System.Text.Json;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>T2.5 SSE 路线与最小 WebSocket Push 对照：fan-out、多房间、取消、断开、撤销与错误关闭。</summary>
public sealed class SseWebSocketTests
{
    /// <summary>
    /// 测试 SSE 订阅 + WebSocket Push 的 fan-out、发送者回显、重复订阅、多房间隔离与断开清理。
    /// - 目标：验证 R-API-03/R-STREAM-01/02/Q-04/Q-08 在 SSE+WebSocket 路线的行为。
    /// - 手段：alice/bob 用 SSE 订阅房间 A；alice 再用第二条 SSE 与 WebSocket 推流；创建房间 B 并用 SSE/WebSocket 验证隔离；逐步关闭订阅与连接。
    /// - 判断：A 的所有 SSE 订阅者按 seq 收到消息且 alice 回显；B 的消息不进入 A；重复订阅各自独立且参与者按用户去重；关闭一条不影响其他；全部关闭后房间关闭并记录事件。
    /// </summary>
    /// <remarks>
    /// Tests SSE subscription + WebSocket push fan-out, sender echo, duplicate subscriptions, multi-room isolation, and disconnect cleanup.
    /// - Goal: verify R-API-03/R-STREAM-01/02/Q-04/Q-08 on the SSE + WebSocket route.
    /// - Means: alice/bob subscribe to room A via SSE; alice opens a second SSE and a WebSocket push; room B verifies isolation via SSE/WebSocket; close subscriptions and connections step by step.
    /// - Verdict: all SSE subscribers of A receive messages in seq order with alice's echo; B's messages do not enter A; duplicate subscriptions are independent while participants dedupe by user; closing one leaves others intact; closing all closes the room and records events.
    /// </remarks>
    [Fact]
    public async Task SseAndWebSocket_FanOutMultiRoomAndLifecycle()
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
        var roomA = (await CreateRoomAsync(aliceHttp, "sse-a")).RoomId;
        var roomB = (await CreateRoomAsync(aliceHttp, "sse-b")).RoomId;

        var aliceSseA = await StreamingHelpers.OpenSseAsync(aliceHttp, roomA);
        await using var _aliceSseA = aliceSseA;
        var bobSseA = await StreamingHelpers.OpenSseAsync(bobHttp, roomA);
        await using var _bobSseA = bobSseA;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SseStarted) >= 2);
        Assert.Equal(2, broker.FindRoom(roomA)!.ParticipantCount);

        var socketA = await StreamingHelpers.ConnectWebSocketAsync(host, aliceCookies, roomA);
        using var _socketA = socketA;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushStarted) >= 1
                && metrics.Get(ChatEventTypes.WebSocketStarted) >= 1);

        await StreamingHelpers.SendWebSocketJsonAsync(
            socketA,
            JsonSerializer.Serialize(
                new SendMessageRequest { Text = "sse-1" },
                TestHttp.JsonOptions));
        var aliceEvent1 = await aliceSseA.ReadEventAsync();
        var bobEvent1 = await bobSseA.ReadEventAsync();
        Assert.Equal("message", aliceEvent1.Event);
        Assert.Equal("message", bobEvent1.Event);
        var aliceMessage1 = JsonSerializer.Deserialize<MessageDto>(
            aliceEvent1.Data!,
            TestHttp.JsonOptions);
        var bobMessage1 = JsonSerializer.Deserialize<MessageDto>(
            bobEvent1.Data!,
            TestHttp.JsonOptions);
        Assert.Equal(1, aliceMessage1!.Seq);
        Assert.Equal("sse-1", aliceMessage1.Text);
        Assert.Equal("Alice", aliceMessage1.SenderName);
        Assert.Equal(aliceMessage1.Seq, bobMessage1!.Seq);
        Assert.Equal(2, broker.FindRoom(roomA)!.ParticipantCount);

        var aliceSseA2 = await StreamingHelpers.OpenSseAsync(aliceHttp, roomA);
        await using var _aliceSseA2 = aliceSseA2;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SseStarted) >= 3);
        Assert.Equal(2, broker.FindRoom(roomA)!.ParticipantCount);
        await StreamingHelpers.SendWebSocketJsonAsync(
            socketA,
            JsonSerializer.Serialize(
                new SendMessageRequest { Text = "sse-2" },
                TestHttp.JsonOptions));
        var events2 = new[]
        {
            await aliceSseA.ReadEventAsync(),
            await bobSseA.ReadEventAsync(),
            await aliceSseA2.ReadEventAsync(),
        };
        foreach (var sseEvent in events2)
        {
            Assert.Equal("message", sseEvent.Event);
            var message = JsonSerializer.Deserialize<MessageDto>(
                sseEvent.Data!,
                TestHttp.JsonOptions)!;
            Assert.Equal(2, message.Seq);
        }

        var aliceSseB = await StreamingHelpers.OpenSseAsync(aliceHttp, roomB);
        await using var _aliceSseB = aliceSseB;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SseStarted) >= 4);
        var socketB = await StreamingHelpers.ConnectWebSocketAsync(host, aliceCookies, roomB);
        using var _socketB = socketB;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushStarted) >= 2
                && metrics.Get(ChatEventTypes.WebSocketStarted) >= 2);
        await StreamingHelpers.SendWebSocketJsonAsync(
            socketB,
            JsonSerializer.Serialize(
                new SendMessageRequest { Text = "room-b" },
                TestHttp.JsonOptions));
        var bEvent = await aliceSseB.ReadEventAsync();
        var bMessage = JsonSerializer.Deserialize<MessageDto>(
            bEvent.Data!,
            TestHttp.JsonOptions)!;
        Assert.Equal(1, bMessage.Seq);

        await socketB.CloseAsync(WebSocketCloseStatus.NormalClosure, "done", CancellationToken.None);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.WebSocketEnded) >= 1);
        await aliceSseB.DisposeAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => broker.FindRoom(roomB) is null,
            because: "room B was not closed after its SSE and WebSocket participants left");

        await aliceSseA2.DisposeAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SubscriptionEnded) >= 1);
        await StreamingHelpers.SendWebSocketJsonAsync(
            socketA,
            JsonSerializer.Serialize(
                new SendMessageRequest { Text = "sse-3" },
                TestHttp.JsonOptions));
        var aliceEvent3 = await aliceSseA.ReadEventAsync();
        var bobEvent3 = await bobSseA.ReadEventAsync();
        var aliceMessage3 = JsonSerializer.Deserialize<MessageDto>(
            aliceEvent3.Data!,
            TestHttp.JsonOptions)!;
        var bobMessage3 = JsonSerializer.Deserialize<MessageDto>(
            bobEvent3.Data!,
            TestHttp.JsonOptions)!;
        Assert.Equal(3, aliceMessage3.Seq);
        Assert.Equal(aliceMessage3.Seq, bobMessage3.Seq);

        await bobSseA.DisposeAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => HasParticipantCount(broker, roomA, expected: 1));
        await aliceSseA.DisposeAsync();
        await StreamingHelpers.WaitUntilAsync(
            () => HasParticipantCount(broker, roomA, expected: 1));
        await socketA.CloseAsync(WebSocketCloseStatus.NormalClosure, "done", CancellationToken.None);
        await StreamingHelpers.WaitUntilAsync(
            () => broker.FindRoom(roomA) is null,
            because: "room A was not closed after the WebSocket push stream ended");
        Assert.True(metrics.Get(ChatEventTypes.WebSocketEnded) >= 2);
        Assert.True(metrics.Get(ChatEventTypes.SseEnded) >= 4);
    }

    /// <summary>
    /// 测试 SSE 的认证与房间不存在语义（匿名 401 + 挑战、缺失房间 404）。
    /// - 目标：验证流建立前认证与资源不存在状态在 SSE 路由上的表现。
    /// - 手段：匿名客户端带 Accept: text/event-stream 请求已有房间；登录客户端请求不存在的房间。
    /// - 判断：匿名请求 401 且带挑战头；不存在房间的登录请求 404。
    /// </summary>
    /// <remarks>
    /// Tests SSE auth and missing-room semantics (anonymous 401 + challenge, missing room 404).
    /// - Goal: verify pre-stream authentication and not-found status on the SSE route.
    /// - Means: an anonymous client requests an existing room with Accept: text/event-stream; a logged-in client requests a nonexistent room.
    /// - Verdict: anonymous request is 401 with a challenge header; the logged-in request for a missing room is 404.
    /// </remarks>
    [Fact]
    public async Task Sse_AuthAndMissingRoom()
    {
        await using var host = await TestHost.StartAsync();
        var (aliceHttp, _) = host.NewClient();
        var (anonymousHttp, _) = host.NewClient();
        using var _aliceHttp = aliceHttp;
        using var _anonymousHttp = anonymousHttp;
        await aliceHttp.LoginAsync("alice", "alice123");
        var roomId = (await CreateRoomAsync(aliceHttp, "sse-auth")).RoomId;

        using var anonymousRequest = new HttpRequestMessage(
            HttpMethod.Get,
            $"rooms/{roomId}/events");
        anonymousRequest.Headers.Accept.ParseAdd("text/event-stream");
        var anonymousResponse = await anonymousHttp.SendAsync(
            anonymousRequest,
            HttpCompletionOption.ResponseHeadersRead);
        Assert.Equal(HttpStatusCode.Unauthorized, anonymousResponse.StatusCode);
        Assert.Contains("login_required", anonymousResponse.Header(AuthChallenge.HeaderName));

        using var missingRequest = new HttpRequestMessage(
            HttpMethod.Get,
            "rooms/999999/events");
        missingRequest.Headers.Accept.ParseAdd("text/event-stream");
        var missingResponse = await aliceHttp.SendAsync(
            missingRequest,
            HttpCompletionOption.ResponseHeadersRead);
        Assert.Equal(HttpStatusCode.NotFound, missingResponse.StatusCode);
    }

    /// <summary>
    /// 测试 WebSocket Push 无效项关闭连接、不写入不广播，且认证与房间不存在时不能升级。
    /// - 目标：验证 Q-08 的无效 Push 项、流错误语义与 WebSocket 端点的认证顺序。
    /// - 手段：bob 保持 SSE 订阅；alice 通过 WebSocket 发送空白消息；另用匿名/无房间连接尝试升级；查看历史与 SSE 事件。
    /// - 判断：无效消息触发 WebSocket 以 InvalidPayloadData 关闭，bob 的 SSE 不收到消息，历史为空且房间仍存在；匿名或不存在房间的 WebSocket 连接失败。
    /// </summary>
    /// <remarks>
    /// Tests that an invalid WebSocket push item closes the connection without storing/broadcasting, and that unauthenticated or missing-room upgrades fail.
    /// - Goal: verify Q-08 invalid push semantics, stream errors, and WebSocket endpoint authorization order.
    /// - Means: bob keeps an SSE subscription; alice sends a blank message over WebSocket; anonymous and missing-room upgrade attempts are made; inspect history and SSE events.
    /// - Verdict: the invalid message makes WebSocket close with InvalidPayloadData, bob's SSE receives nothing, history is empty and the room remains; anonymous or missing-room WebSocket connections fail.
    /// </remarks>
    [Fact]
    public async Task WebSocket_InvalidItemCloses_AndAuthIsEnforced()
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
        var roomId = (await CreateRoomAsync(aliceHttp, "ws-invalid")).RoomId;
        var bobSse = await StreamingHelpers.OpenSseAsync(bobHttp, roomId);
        await using var _bobSse = bobSse;
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SseStarted) >= 1);

        using var socket = await StreamingHelpers.ConnectWebSocketAsync(host, aliceCookies, roomId);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushStarted) >= 1
                && metrics.Get(ChatEventTypes.WebSocketStarted) >= 1);
        await StreamingHelpers.SendWebSocketJsonAsync(
            socket,
            JsonSerializer.Serialize(
                new SendMessageRequest { Text = "   " },
                TestHttp.JsonOptions));
        var (status, description) = await StreamingHelpers.ReceiveCloseAsync(socket);
        Assert.Equal(WebSocketCloseStatus.InvalidPayloadData, status);
        Assert.Equal("invalid_message", description);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.PushInvalidItem) >= 1
                && metrics.Get(ChatEventTypes.PushEnded) >= 1
                && metrics.Get(ChatEventTypes.WebSocketEnded) >= 1);
        Assert.Equal(0, metrics.Get(ChatEventTypes.MessageAccepted));
        Assert.Equal(0, metrics.Get(ChatEventTypes.MessageDelivered));
        var history = broker.GetHistory(roomId, new HistoryPaging { Limit = 10 });
        Assert.NotNull(history);
        Assert.Empty(history!.Items);
        Assert.NotNull(broker.FindRoom(roomId));
        Assert.Equal(1, broker.FindRoom(roomId)!.ParticipantCount);

        var anonymousCookies = new CookieContainer();
        using var anonymousSocket = new ClientWebSocket();
        anonymousSocket.Options.Cookies = anonymousCookies;
        var wsUri = new Uri($"ws://{host.BaseUri.Authority}/ws/rooms/{roomId}/messages");
        var anonymousException = await Record.ExceptionAsync(
            () => anonymousSocket.ConnectAsync(wsUri, CancellationToken.None));
        Assert.NotNull(anonymousException);

        using var missingSocket = new ClientWebSocket();
        missingSocket.Options.Cookies = aliceCookies;
        var missingUri = new Uri($"ws://{host.BaseUri.Authority}/ws/rooms/999999/messages");
        var missingException = await Record.ExceptionAsync(
            () => missingSocket.ConnectAsync(missingUri, CancellationToken.None));
        Assert.NotNull(missingException);
    }

    /// <summary>
    /// 测试管理员撤销 alice 会话会终止现有 SSE 与 WebSocket 流并关闭房间。
    /// - 目标：验证 R-AUTH-03/S-E2E-10 在 SSE/WebSocket 路线的撤销级联。
    /// - 手段：alice 打开 SSE 与 WebSocket Push 并等待建立；管理员按 Q-03 路径删除 alice 会话；读取 SSE 结束与 WebSocket 关闭帧；再发 HTTP 请求。
    /// - 判断：SSE 读取到 eof；WebSocket 收到 NormalClosure（描述 session_revoked）；SseEnded/WebSocketEnded 指标出现；房间关闭；后续 HTTP 请求 401。
    /// </summary>
    /// <remarks>
    /// Tests that an admin session revocation terminates existing SSE and WebSocket streams and closes the room.
    /// - Goal: verify R-AUTH-03/S-E2E-10 revocation cascade on the SSE/WebSocket route.
    /// - Means: alice opens an SSE subscription and a WebSocket push and waits for establishment; admin deletes alice's session via the Q-03 path; read SSE EOF and the WebSocket close frame; issue a later HTTP request.
    /// - Verdict: SSE reads eof; WebSocket receives NormalClosure with description session_revoked; SseEnded/WebSocketEnded counters appear; the room closes; the later HTTP request is 401.
    /// </remarks>
    [Fact]
    public async Task SessionRevocation_TerminatesSseAndWebSocket()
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
        var roomId = (await CreateRoomAsync(aliceHttp, "sse-revoke")).RoomId;

        var sse = await StreamingHelpers.OpenSseAsync(aliceHttp, roomId);
        await using var _sse = sse;
        using var socket = await StreamingHelpers.ConnectWebSocketAsync(host, aliceCookies, roomId);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.WebSocketStarted) >= 1);

        var delete = await adminHttp.DeleteAsync($"auth/sessions/{aliceAuth.SessionId}");
        Assert.Equal(HttpStatusCode.NoContent, delete.StatusCode);
        var sseEnd = await sse.ReadEventAsync();
        Assert.Equal("eof", sseEnd.Event);
        var (status, description) = await StreamingHelpers.ReceiveCloseAsync(socket);
        Assert.Equal(WebSocketCloseStatus.NormalClosure, status);
        Assert.Equal("session_revoked", description);
        await StreamingHelpers.WaitUntilAsync(
            () => metrics.Get(ChatEventTypes.SseEnded) >= 1
                && metrics.Get(ChatEventTypes.WebSocketEnded) >= 1);
        await StreamingHelpers.WaitUntilAsync(
            () => broker.FindRoom(roomId) is null,
            because: "room was not closed after session revocation terminated all its streams");
        var after = await aliceHttp.GetAsync("auth/sessions");
        Assert.Equal(HttpStatusCode.Unauthorized, after.StatusCode);
    }

    private static bool HasParticipantCount(RoomBroker broker, long roomId, int expected)
    {
        return broker.FindRoom(roomId)?.ParticipantCount == expected;
    }

    private static async Task<RoomDto> CreateRoomAsync(HttpClient client, string name)
    {
        var response = await client.PostJsonAsync("rooms", new { name });
        Assert.Equal(HttpStatusCode.Created, response.StatusCode);
        return await response.ReadJsonAsync<RoomDto>();
    }
}
