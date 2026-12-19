using System.Collections.Concurrent;

namespace AspNetCoreChat;

/// <summary>
/// 参考应用的最小观测面：计数器 + 有界事件环。
/// 事件只记录类型、房间/用户 ID 与少量非敏感细节，不记录密码、Cookie 或消息正文。
/// </summary>
public sealed class ChatMetrics
{
    private const int MaxEvents = 512;
    private readonly ConcurrentDictionary<string, long> _counters_ = new(StringComparer.Ordinal);
    private readonly ConcurrentQueue<ChatEvent> _events_ = new();

    /// <summary>增加一个计数器。</summary>
    public void Increment(string name, long delta = 1)
    {
        _counters_.AddOrUpdate(name, delta, (_, old) => old + delta);
    }

    /// <summary>读取计数器；不存在时返回 0。</summary>
    public long Get(string name)
    {
        return _counters_.TryGetValue(name, out var value) ? value : 0;
    }

    /// <summary>记录一个事件并递增同名计数器。</summary>
    public void Record(string type, string? detail = null, long? roomId = null, long? userId = null)
    {
        Increment(type);
        _events_.Enqueue(new ChatEvent(type, DateTimeOffset.UtcNow, detail, roomId, userId));
        while (_events_.Count > MaxEvents && _events_.TryDequeue(out _))
        {
        }
    }

    /// <summary>最近的事件快照（按发生顺序）。</summary>
    public IReadOnlyList<ChatEvent> RecentEvents(int max = 100)
    {
        var snapshot = _events_.ToArray();
        var take = Math.Clamp(max, 0, snapshot.Length);
        return snapshot.Skip(snapshot.Length - take).ToArray();
    }

    /// <summary>计数器快照。</summary>
    public IReadOnlyDictionary<string, long> Counters()
    {
        return new Dictionary<string, long>(_counters_, StringComparer.Ordinal);
    }
}

/// <summary>一条可观察事件。</summary>
public sealed record ChatEvent(string Type, DateTimeOffset Timestamp, string? Detail, long? RoomId, long? UserId);

/// <summary>事件类型常量（测试与文档共用，避免拼写漂移）。</summary>
public static class ChatEventTypes
{
    public const string LoginSuccess = "login_success";
    public const string LoginFailure = "login_failure";
    public const string SessionCreated = "session_created";
    public const string SessionRevoked = "session_revoked";
    public const string SessionRejected = "session_rejected";
    public const string RoomCreated = "room_created";
    public const string RoomClosed = "room_closed";
    public const string SubscriptionStarted = "subscription_started";
    public const string SubscriptionEnded = "subscription_ended";
    public const string SubscriptionDroppedSlow = "subscription_dropped_slow";
    public const string PushStarted = "push_started";
    public const string PushEnded = "push_ended";
    public const string PushItemAccepted = "push_item_accepted";
    public const string PushInvalidItem = "push_invalid_item";
    public const string MessageAccepted = "message_accepted";
    public const string MessageDelivered = "message_delivered";
    public const string SseStarted = "sse_started";
    public const string SseEnded = "sse_ended";
    public const string WebSocketStarted = "websocket_started";
    public const string WebSocketEnded = "websocket_ended";
    public const string SignalRConnected = "signalr_connected";
    public const string SignalRDisconnected = "signalr_disconnected";
    public const string SignalRRevokedAbort = "signalr_revoked_abort";
    public const string SignalRPullStarted = "signalr_pull_started";
    public const string SignalRPullEnded = "signalr_pull_ended";
    public const string SignalRGroupJoined = "signalr_group_joined";
    public const string SignalRGroupLeft = "signalr_group_left";
    public const string HeadIntrospected = "head_introspected";
    public const string EmoticonCreated = "emoticon_created";
    public const string EmoticonDeleted = "emoticon_deleted";
    public const string CallInvoked = "call_invoked";
    public const string HttpRequest = "http_request";
}
