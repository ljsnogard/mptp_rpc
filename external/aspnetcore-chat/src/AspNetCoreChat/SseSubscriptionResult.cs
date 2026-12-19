using System.Text;
using System.Text.Json;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// SSE 订阅结果（text/event-stream）。每条请求一条独立订阅与有界 Channel；
/// 客户端断开、会话撤销或房间关闭都会结束结果并把订阅从房间移除。
/// </summary>
public sealed class SseSubscriptionResult : IActionResult
{
    private static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web);
    private readonly RoomBroker _broker_;
    private readonly long _roomId_;
    private readonly long _userId_;
    private readonly CancellationToken _sessionToken_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<SseSubscriptionResult> _logger_;

    public SseSubscriptionResult(
        RoomBroker broker,
        long roomId,
        long userId,
        CancellationToken sessionToken,
        ChatMetrics metrics,
        ILogger<SseSubscriptionResult> logger)
    {
        _broker_ = broker;
        _roomId_ = roomId;
        _userId_ = userId;
        _sessionToken_ = sessionToken;
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <inheritdoc />
    public async Task ExecuteResultAsync(ActionContext context)
    {
        var http = context.HttpContext;
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(
            http.RequestAborted,
            _sessionToken_);
        var token = linked.Token;
        var subscription = _broker_.Subscribe(_roomId_, _userId_);
        if (subscription is null)
        {
            http.Response.StatusCode = StatusCodes.Status404NotFound;
            return;
        }

        _metrics_.Record(ChatEventTypes.SseStarted, roomId: _roomId_, userId: _userId_);
        http.Response.StatusCode = StatusCodes.Status200OK;
        http.Response.ContentType = "text/event-stream; charset=utf-8";
        http.Response.Headers["Cache-Control"] = "no-cache";
        http.Response.Headers["X-Accel-Buffering"] = "no";
        var body = http.Response.Body;
        try
        {
            await WriteEventAsync(body, "ready", new { roomId = _roomId_ }, token);
            while (true)
            {
                bool hasData;
                try
                {
                    hasData = await subscription.Reader.WaitToReadAsync(token);
                }
                catch (OperationCanceledException)
                {
                    break;
                }
                catch (RoomClosedException)
                {
                    await TryWriteEventAsync(
                        body,
                        "closed",
                        new { roomId = _roomId_, reason = "room_closed" },
                        token);
                    break;
                }
                catch (SlowConsumerException)
                {
                    // Q-08：有界缓冲满则断开该订阅者，避免慢消费者阻塞其他订阅者/发布者。
                    break;
                }
                if (!hasData)
                {
                    break;
                }
                while (subscription.Reader.TryRead(out var message))
                {
                    await WriteEventAsync(body, "message", message, token);
                }
            }
        }
        catch (OperationCanceledException)
        {
        }
        catch (IOException)
        {
            // 客户端断开时写响应体可能直接失败；清理在 finally 中完成。
        }
        finally
        {
            _broker_.Unsubscribe(subscription);
            _metrics_.Record(ChatEventTypes.SseEnded, roomId: _roomId_, userId: _userId_);
            _logger_.LogInformation(
                "SSE subscription ended in room {RoomId} for user {UserId}",
                _roomId_,
                _userId_);
        }
    }

    private static async Task WriteEventAsync(
        Stream body,
        string eventName,
        object payload,
        CancellationToken token)
    {
        var json = JsonSerializer.Serialize(payload, JsonOptions);
        var bytes = Encoding.UTF8.GetBytes($"event: {eventName}\ndata: {json}\n\n");
        await body.WriteAsync(bytes, token);
        await body.FlushAsync(token);
    }

    private static async Task TryWriteEventAsync(
        Stream body,
        string eventName,
        object payload,
        CancellationToken token)
    {
        try
        {
            await WriteEventAsync(body, eventName, payload, token);
        }
        catch (OperationCanceledException)
        {
        }
        catch (IOException)
        {
        }
    }
}
