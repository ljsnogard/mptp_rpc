using System.Net.WebSockets;
using System.Text.Json;
using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>
/// SSE 路线的最小 WebSocket Push 对照端点（Q-04）。一条 WebSocket 连接承载一条 Push 流：
/// 每个文本帧是一条 JSON 消息对象；无效项不写入不广播并关闭该连接。
/// 这是应用层拼装的对照端点，不是 MPTP 的传输抽象。
/// </summary>
public static class WebSocketPushEndpoint
{
    private static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web);

    /// <summary>处理一次 GET /ws/rooms/{roomId}/messages 请求（WebSocket 升级）。</summary>
    public static async Task HandleAsync(
        HttpContext context,
        long roomId,
        RoomBroker broker,
        SessionRegistry sessions,
        ChatMetrics metrics,
        IOptions<ChatOptions> options,
        ILoggerFactory loggerFactory)
    {
        var logger = loggerFactory.CreateLogger("WebSocketPushEndpoint");
        if (!context.WebSockets.IsWebSocketRequest)
        {
            context.Response.StatusCode = StatusCodes.Status400BadRequest;
            await context.Response.WriteAsJsonAsync(
                new ApiError("websocket_required", "A WebSocket upgrade is required."));
            return;
        }
        var sessionId = context.User.GetSessionId();
        if (string.IsNullOrEmpty(sessionId)
            || !sessions.TryGetActive(sessionId, out var session))
        {
            AuthChallenge.Write(context.Response, "login_required");
            await context.Response.WriteAsJsonAsync(
                new ApiError("login_required", "Login required."));
            return;
        }
        var lease = broker.BeginPush(roomId, session.UserId);
        if (lease is null)
        {
            context.Response.StatusCode = StatusCodes.Status404NotFound;
            await context.Response.WriteAsJsonAsync(
                new ApiError("room_not_found", "Room not found."));
            return;
        }

        WebSocket socket;
        try
        {
            socket = await context.WebSockets.AcceptWebSocketAsync();
        }
        catch
        {
            broker.EndPush(lease);
            lease.Dispose();
            throw;
        }

        metrics.Record(ChatEventTypes.WebSocketStarted, roomId: roomId, userId: session.UserId);
        var maxMessageBytes = Math.Max(4096, options.Value.MaxMessageLength * 4 + 1024);
        using var wake = CancellationTokenSource.CreateLinkedTokenSource(
            session.Token,
            lease.ClosedToken);
        var wakeTask = Task.Delay(Timeout.Infinite, wake.Token);
        var buffer = new byte[8192];
        using var messageBuffer = new MemoryStream();
        var closeSent = false;
        try
        {
            while (socket.State == WebSocketState.Open && !wake.IsCancellationRequested)
            {
                WebSocketReceiveResult result;
                var receiveTask = socket.ReceiveAsync(
                    new ArraySegment<byte>(buffer),
                    context.RequestAborted);
                var completed = await Task.WhenAny(receiveTask, wakeTask);
                if (completed == wakeTask)
                {
                    var reason = lease.ClosedToken.IsCancellationRequested
                        ? "room_closed"
                        : "session_revoked";
                    await CloseQuietlyAsync(
                        socket,
                        WebSocketCloseStatus.NormalClosure,
                        reason,
                        CancellationToken.None);
                    closeSent = true;
                    try
                    {
                        await receiveTask.WaitAsync(TimeSpan.FromMilliseconds(500));
                    }
                    catch
                    {
                    }
                    break;
                }
                try
                {
                    result = await receiveTask;
                }
                catch (OperationCanceledException)
                {
                    break;
                }
                catch (WebSocketException)
                {
                    break;
                }

                if (result.MessageType == WebSocketMessageType.Close)
                {
                    await CloseQuietlyAsync(
                        socket,
                        WebSocketCloseStatus.NormalClosure,
                        "bye",
                        CancellationToken.None);
                    closeSent = true;
                    break;
                }
                if (result.MessageType != WebSocketMessageType.Text)
                {
                    metrics.Record(
                        ChatEventTypes.PushInvalidItem,
                        detail: "binary_frame",
                        roomId: roomId,
                        userId: session.UserId);
                    await CloseQuietlyAsync(
                        socket,
                        WebSocketCloseStatus.InvalidMessageType,
                        "text_required",
                        CancellationToken.None);
                    closeSent = true;
                    break;
                }

                messageBuffer.Write(buffer, 0, result.Count);
                if (messageBuffer.Length > maxMessageBytes)
                {
                    metrics.Record(
                        ChatEventTypes.PushInvalidItem,
                        detail: "message_too_large",
                        roomId: roomId,
                        userId: session.UserId);
                    await CloseQuietlyAsync(
                        socket,
                        WebSocketCloseStatus.MessageTooBig,
                        "message_too_large",
                        CancellationToken.None);
                    closeSent = true;
                    break;
                }
                if (!result.EndOfMessage)
                {
                    continue;
                }

                SendMessageRequest? item;
                try
                {
                    item = JsonSerializer.Deserialize<SendMessageRequest>(
                        messageBuffer.GetBuffer().AsSpan(0, (int)messageBuffer.Length),
                        JsonOptions);
                }
                catch (JsonException)
                {
                    item = null;
                }
                messageBuffer.SetLength(0);

                var text = item?.Text?.Trim();
                if (string.IsNullOrEmpty(text) || text.Length > options.Value.MaxMessageLength)
                {
                    metrics.Record(
                        ChatEventTypes.PushInvalidItem,
                        detail: item is null ? "invalid_json" : "invalid_message",
                        roomId: roomId,
                        userId: session.UserId);
                    await CloseQuietlyAsync(
                        socket,
                        WebSocketCloseStatus.InvalidPayloadData,
                        "invalid_message",
                        CancellationToken.None);
                    closeSent = true;
                    break;
                }

                var accepted = broker.AcceptMessage(lease, session.UserId, text);
                if (!accepted.Ok)
                {
                    metrics.Record(
                        ChatEventTypes.PushInvalidItem,
                        detail: accepted.Error,
                        roomId: roomId,
                        userId: session.UserId);
                    await CloseQuietlyAsync(
                        socket,
                        WebSocketCloseStatus.PolicyViolation,
                        accepted.Error ?? "message_rejected",
                        CancellationToken.None);
                    closeSent = true;
                    break;
                }
                metrics.Record(ChatEventTypes.PushItemAccepted, roomId: roomId, userId: session.UserId);
            }
        }
        finally
        {
            if (!closeSent
                && !context.RequestAborted.IsCancellationRequested
                && socket.State is WebSocketState.Open or WebSocketState.CloseReceived)
            {
                var reason = lease.ClosedToken.IsCancellationRequested
                    ? "room_closed"
                    : session.Token.IsCancellationRequested
                        ? "session_revoked"
                        : "stream_ended";
                await CloseQuietlyAsync(
                    socket,
                    WebSocketCloseStatus.NormalClosure,
                    reason,
                    CancellationToken.None);
            }
            socket.Dispose();
            broker.EndPush(lease);
            lease.Dispose();
            metrics.Record(ChatEventTypes.WebSocketEnded, roomId: roomId, userId: session.UserId);
            logger.LogInformation("WebSocket push stream ended in room {RoomId}", roomId);
        }
    }

    private static async Task CloseQuietlyAsync(
        WebSocket socket,
        WebSocketCloseStatus status,
        string description,
        CancellationToken token)
    {
        try
        {
            if (socket.State is WebSocketState.Open or WebSocketState.CloseReceived)
            {
                await socket.CloseOutputAsync(status, description, token);
            }
        }
        catch (Exception)
        {
            // 对端已经断开或升级连接已损坏时，关闭帧失败不影响本地清理。
        }
    }
}
