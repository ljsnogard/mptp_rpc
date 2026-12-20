using System.Net.ServerSentEvents;
using System.Runtime.CompilerServices;
using System.Text.Json;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// SSE 订阅结果：把房间有界订阅转换为 <see cref="SseItem{T}"/> 流，委托 .NET 10 内建的
/// <c>Results.ServerSentEvents&lt;JsonElement&gt;</c>（<c>ServerSentEventsResult&lt;T&gt;</c> /
/// <c>SseFormatter</c>）设置头、格式化事件并写入响应。应用负责：
/// 1) 每订阅有界 Channel 与慢消费者移除；2) 会话撤销/请求取消的链接令牌；
/// 3) ready/message/closed 事件语义与 finally 清理。
/// </summary>
public sealed class SseSubscriptionResult : IActionResult
{
    private static readonly JsonSerializerOptions SseJsonOptions = new(JsonSerializerDefaults.Web);
    private readonly RoomBroker _broker_;
    private readonly RoomSubscription _subscription_;
    private readonly CancellationToken _sessionToken_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<SseSubscriptionResult> _logger_;

    public SseSubscriptionResult(
        RoomBroker broker,
        RoomSubscription subscription,
        CancellationToken sessionToken,
        ChatMetrics metrics,
        ILogger<SseSubscriptionResult> logger)
    {
        _broker_ = broker;
        _subscription_ = subscription;
        _sessionToken_ = sessionToken;
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <inheritdoc />
    public async Task ExecuteResultAsync(ActionContext context)
    {
        var http = context.HttpContext;
        _metrics_.Record(
            ChatEventTypes.SseStarted,
            roomId: _subscription_.RoomId,
            userId: _subscription_.UserId);
        try
        {
            // .NET 10 内建结果：设置 text/event-stream 头、禁用响应缓冲、用 SseFormatter
            // 逐项写事件，并把 httpContext.RequestAborted 作为取消令牌传给枚举/写入。
            var result = Results.ServerSentEvents(BuildEventsAsync(http, _subscription_));
            await result.ExecuteAsync(http);
        }
        finally
        {
            _broker_.Unsubscribe(_subscription_);
            _metrics_.Record(
                ChatEventTypes.SseEnded,
                roomId: _subscription_.RoomId,
                userId: _subscription_.UserId);
            _logger_.LogInformation(
                "SSE subscription ended in room {RoomId} for user {UserId}",
                _subscription_.RoomId,
                _subscription_.UserId);
        }
    }

    private async IAsyncEnumerable<SseItem<JsonElement>> BuildEventsAsync(
        HttpContext http,
        RoomSubscription subscription,
        [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(
            cancellationToken,
            http.RequestAborted,
            _sessionToken_);
        var token = linked.Token;
        yield return new SseItem<JsonElement>(
            JsonSerializer.SerializeToElement(
                new { roomId = subscription.RoomId },
                SseJsonOptions),
            "ready");

        while (true)
        {
            bool hasData;
            Exception? terminal = null;
            try
            {
                hasData = await subscription.Reader.WaitToReadAsync(token);
            }
            catch (Exception exception)
            {
                hasData = false;
                terminal = exception;
            }
            if (terminal is OperationCanceledException)
            {
                yield break;
            }
            if (terminal is SlowConsumerException)
            {
                // Q-08：有界缓冲满则断开该订阅者；不阻塞发布者或其他订阅者。
                yield break;
            }
            if (terminal is RoomClosedException)
            {
                yield return new SseItem<JsonElement>(
                    JsonSerializer.SerializeToElement(
                        new { roomId = subscription.RoomId, reason = "room_closed" },
                        SseJsonOptions),
                    "closed");
                yield break;
            }
            if (terminal is not null)
            {
                throw terminal;
            }
            if (!hasData)
            {
                yield break;
            }
            while (subscription.Reader.TryRead(out var message))
            {
                yield return new SseItem<JsonElement>(
                    JsonSerializer.SerializeToElement(message, SseJsonOptions),
                    "message");
            }
        }
    }
}
