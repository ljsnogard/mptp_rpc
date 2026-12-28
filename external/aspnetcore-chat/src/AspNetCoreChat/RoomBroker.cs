using System.Threading.Channels;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>房间已关闭（最后参与者离开或被删除）。</summary>
public sealed class RoomClosedException : Exception
{
    public RoomClosedException(long roomId)
        : base($"Room {roomId} is closed")
    {
        RoomId = roomId;
    }

    /// <summary>被关闭的房间 ID。</summary>
    public long RoomId { get; }
}

/// <summary>订阅者有界缓冲已满，被服务端从这个房间断开。</summary>
public sealed class SlowConsumerException : Exception
{
    public SlowConsumerException(Guid subscriptionId, long userId)
        : base($"Subscription {subscriptionId} of user {userId} is too slow")
    {
        SubscriptionId = subscriptionId;
        UserId = userId;
    }

    /// <summary>被断开的订阅 ID。</summary>
    public Guid SubscriptionId { get; }

    /// <summary>被断开的用户 ID。</summary>
    public long UserId { get; }
}

/// <summary>一条房间订阅（一次 Pull 流对应一条订阅）。</summary>
public sealed class RoomSubscription
{
    private readonly Channel<MessageDto> _channel_;

    internal RoomSubscription(Guid id, long roomId, long userId, Channel<MessageDto> channel)
    {
        Id = id;
        RoomId = roomId;
        UserId = userId;
        _channel_ = channel;
    }

    /// <summary>订阅标识（仅用于日志与流观察）。</summary>
    public Guid Id { get; }

    /// <summary>房间 ID。</summary>
    public long RoomId { get; }

    /// <summary>订阅者用户 ID。</summary>
    public long UserId { get; }

    /// <summary>有界缓冲的读取端。</summary>
    public ChannelReader<MessageDto> Reader => _channel_.Reader;

    internal Channel<MessageDto> Channel => _channel_;
}

/// <summary>用户 Push 流在房间中的租约；随流结束释放。</summary>
public sealed class RoomPushLease : IDisposable
{
    private readonly CancellationTokenSource _closed_ = new();

    internal RoomPushLease(Guid id, long roomId, long userId)
    {
        Id = id;
        RoomId = roomId;
        UserId = userId;
    }

    /// <summary>租约标识。</summary>
    public Guid Id { get; }

    /// <summary>房间 ID。</summary>
    public long RoomId { get; }

    /// <summary>发送者用户 ID。</summary>
    public long UserId { get; }

    /// <summary>房间被删除/关闭时取消，Push 流据此终止。</summary>
    public CancellationToken ClosedToken => _closed_.Token;

    internal void CancelFromRoom()
    {
        try
        {
            _closed_.Cancel();
        }
        catch (AggregateException)
        {
        }
        catch (ObjectDisposedException)
        {
        }
    }

    /// <inheritdoc />
    public void Dispose()
    {
        _closed_.Dispose();
    }
}

/// <summary>一次消息接受的结果。</summary>
public sealed record MessageAcceptResult(bool Ok, MessageDto? Message, string? Error)
{
    public static MessageAcceptResult Success(MessageDto message)
    {
        return new MessageAcceptResult(true, message, null);
    }

    public static MessageAcceptResult Failed(string error)
    {
        return new MessageAcceptResult(false, null, error);
    }
}

/// <summary>
/// 内存房间中心：房间/历史、参与者去重、Pull 订阅的有界缓冲 fan-out、Push 流租约与房间关闭。
/// 所有状态变更都在同一把内存锁下完成；消息序号分配、历史追加与 fan-out 在同一临界区内，
/// 因此同一房间的提交顺序与所有订阅者看到的顺序一致。
/// </summary>
public sealed class RoomBroker
{
    private readonly object _sync_ = new();
    private readonly Dictionary<long, RoomState_> _rooms_ = new();
    private readonly IOptions<ChatOptions> _options_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<RoomBroker> _logger_;
    private readonly UserStore _users_;
    private readonly int _subscriberBufferCapacity_;
    private long _nextRoomId_;

    public RoomBroker(
        IOptions<ChatOptions> options,
        ChatMetrics metrics,
        ILogger<RoomBroker> logger,
        UserStore users)
    {
        _options_ = options;
        _metrics_ = metrics;
        _logger_ = logger;
        _users_ = users;
        _subscriberBufferCapacity_ = Math.Max(1, options.Value.RoomSubscriberBufferCapacity);
    }

    /// <summary>创建房间；创建请求不计入参与者，也不自动保活。</summary>
    public (RoomDto? Room, string? Error) CreateRoom(string name, string? description, long creatorId)
    {
        var normalizedName = name.Trim();
        if (normalizedName.Length is < 1 || normalizedName.Length > _options_.Value.MaxRoomNameLength)
        {
            return (null, "invalid_name");
        }
        string? normalizedDescription = description;
        if (normalizedDescription is not null)
        {
            normalizedDescription = normalizedDescription.Trim();
            if (normalizedDescription.Length == 0)
            {
                normalizedDescription = null;
            }
            else if (normalizedDescription.Length > _options_.Value.MaxRoomDescriptionLength)
            {
                return (null, "invalid_description");
            }
        }

        lock (_sync_)
        {
            if (_rooms_.Values.Any(room =>
                    string.Equals(room.Name, normalizedName, StringComparison.OrdinalIgnoreCase)))
            {
                return (null, "room_name_taken");
            }
            var id = ++_nextRoomId_;
            var room = new RoomState_(
                id,
                normalizedName,
                normalizedDescription,
                creatorId,
                DateTimeOffset.UtcNow);
            _rooms_.Add(id, room);
            _metrics_.Record(ChatEventTypes.RoomCreated, roomId: id, userId: creatorId);
            _logger_.LogInformation("Room {RoomId} created by user {UserId}", id, creatorId);
            return (ToDto_(room), null);
        }
    }

    /// <summary>列出房间。</summary>
    public IReadOnlyList<RoomDto> ListRooms()
    {
        lock (_sync_)
        {
            return _rooms_.Values.OrderBy(room => room.Id).Select(ToDto_).ToList();
        }
    }

    /// <summary>查找房间。</summary>
    public RoomDto? FindRoom(long roomId)
    {
        lock (_sync_)
        {
            return _rooms_.TryGetValue(roomId, out var room) ? ToDto_(room) : null;
        }
    }

    /// <summary>删除房间及其历史，并终止所有关联流（用于显式删除与关闭清理）。</summary>
    public bool DeleteRoom(long roomId, string reason = "dropped")
    {
        RoomClosePlan_? plan;
        lock (_sync_)
        {
            if (!_rooms_.Remove(roomId, out var room))
            {
                return false;
            }
            room.Closed_ = true;
            room.UserStreamCounts_.Clear();
            plan = new RoomClosePlan_(
                roomId,
                reason,
                room.Subscribers_.ToList(),
                room.PushLeases_.ToList());
            room.Subscribers_.Clear();
            room.PushLeases_.Clear();
        }
        ExecuteClosePlan_(plan);
        return true;
    }

    /// <summary>开始一条 Pull 订阅；房间不存在返回 null。</summary>
    public RoomSubscription? Subscribe(long roomId, long userId)
    {
        RoomSubscription subscription;
        lock (_sync_)
        {
            if (!_rooms_.TryGetValue(roomId, out var room))
            {
                return null;
            }
            var channel = Channel.CreateBounded<MessageDto>(new BoundedChannelOptions(_subscriberBufferCapacity_)
            {
                SingleReader = true,
                SingleWriter = false,
                FullMode = BoundedChannelFullMode.Wait,
                AllowSynchronousContinuations = false,
            });
            subscription = new RoomSubscription(Guid.NewGuid(), roomId, userId, channel);
            room.Subscribers_.Add(subscription);
            AddParticipant_(room, userId);
        }
        _metrics_.Record(ChatEventTypes.SubscriptionStarted, roomId: roomId, userId: userId);
        _logger_.LogInformation(
            "Pull subscription started in room {RoomId} for user {UserId}",
            roomId,
            userId);
        return subscription;
    }

    /// <summary>结束一条 Pull 订阅；若这是最后一名参与者则关闭房间。</summary>
    public bool Unsubscribe(RoomSubscription subscription)
    {
        RoomClosePlan_? plan = null;
        lock (_sync_)
        {
            if (!_rooms_.TryGetValue(subscription.RoomId, out var room)
                || !room.Subscribers_.Remove(subscription))
            {
                return false;
            }
            subscription.Channel.Writer.TryComplete();
            RemoveParticipant_(room, subscription.UserId);
            plan = RemoveRoomIfEmpty_(room, "last_participant_left");
        }
        ExecuteClosePlan_(plan);
        _metrics_.Record(
            ChatEventTypes.SubscriptionEnded,
            roomId: subscription.RoomId,
            userId: subscription.UserId);
        _logger_.LogInformation(
            "Pull subscription ended in room {RoomId} for user {UserId}",
            subscription.RoomId,
            subscription.UserId);
        return true;
    }

    /// <summary>开始一条 Push 流；房间不存在返回 null。</summary>
    public RoomPushLease? BeginPush(long roomId, long userId)
    {
        RoomPushLease lease;
        lock (_sync_)
        {
            if (!_rooms_.TryGetValue(roomId, out var room))
            {
                return null;
            }
            lease = new RoomPushLease(Guid.NewGuid(), roomId, userId);
            room.PushLeases_.Add(lease);
            AddParticipant_(room, userId);
        }
        _metrics_.Record(ChatEventTypes.PushStarted, roomId: roomId, userId: userId);
        _logger_.LogInformation("Push stream started in room {RoomId} for user {UserId}", roomId, userId);
        return lease;
    }

    /// <summary>结束一条 Push 流；若这是最后一名参与者则关闭房间。</summary>
    public bool EndPush(RoomPushLease lease)
    {
        RoomClosePlan_? plan = null;
        lock (_sync_)
        {
            if (!_rooms_.TryGetValue(lease.RoomId, out var room)
                || !room.PushLeases_.Remove(lease))
            {
                return false;
            }
            RemoveParticipant_(room, lease.UserId);
            plan = RemoveRoomIfEmpty_(room, "last_participant_left");
        }
        ExecuteClosePlan_(plan);
        _metrics_.Record(ChatEventTypes.PushEnded, roomId: lease.RoomId, userId: lease.UserId);
        _logger_.LogInformation("Push stream ended in room {RoomId} for user {UserId}", lease.RoomId, lease.UserId);
        return true;
    }

    /// <summary>
    /// 接受一条来自 Push 流的消息：校验文本、分配房间内 seq、写入历史，并按房间有序 fan-out。
    /// 发送者身份取自租约（服务端会话），不接受客户端伪造的发送者字段。
    /// </summary>
    public MessageAcceptResult AcceptMessage(RoomPushLease lease, long senderId, string? text)
    {
        var normalized = text?.Trim();
        if (string.IsNullOrEmpty(normalized))
        {
            return MessageAcceptResult.Failed("empty_text");
        }
        if (normalized.Length > _options_.Value.MaxMessageLength)
        {
            return MessageAcceptResult.Failed("message_too_long");
        }
        if (lease.UserId != senderId)
        {
            return MessageAcceptResult.Failed("sender_mismatch");
        }

        MessageDto dto;
        RoomClosePlan_? plan = null;
        var dropped = new List<RoomSubscription>();
        var delivered = 0;
        lock (_sync_)
        {
            if (!_rooms_.TryGetValue(lease.RoomId, out var room))
            {
                return MessageAcceptResult.Failed("room_closed");
            }
            if (!room.PushLeases_.Contains(lease))
            {
                return MessageAcceptResult.Failed("push_stream_closed");
            }
            var sender = _users_.Find(senderId);
            var seq = ++room.NextSeq_;
            var message = new MessageRecord(
                seq,
                room.Id,
                senderId,
                sender?.DisplayName ?? senderId.ToString(),
                normalized,
                DateTimeOffset.UtcNow);
            room.History_.Add(message);
            dto = DtoMapping.ToDto(message);

            foreach (var subscription in room.Subscribers_.ToList())
            {
                if (subscription.Channel.Writer.TryWrite(dto))
                {
                    delivered++;
                    continue;
                }
                // Q-08 工作默认：有界缓冲满则断开该订阅者，不阻塞发布者或其他订阅者。
                room.Subscribers_.Remove(subscription);
                subscription.Channel.Writer.TryComplete(
                    new SlowConsumerException(subscription.Id, subscription.UserId));
                RemoveParticipant_(room, subscription.UserId);
                dropped.Add(subscription);
            }
            plan = RemoveRoomIfEmpty_(room, "last_participant_left");
        }

        ExecuteClosePlan_(plan);
        _metrics_.Record(
            ChatEventTypes.MessageAccepted,
            detail: $"seq={dto.Seq}",
            roomId: dto.RoomId,
            userId: senderId);
        if (delivered > 0)
        {
            _metrics_.Increment(ChatEventTypes.MessageDelivered, delivered);
        }
        foreach (var subscription in dropped)
        {
            _metrics_.Record(
                ChatEventTypes.SubscriptionDroppedSlow,
                roomId: dto.RoomId,
                userId: subscription.UserId);
            _logger_.LogWarning(
                "Slow subscriber dropped from room {RoomId} (user {UserId})",
                dto.RoomId,
                subscription.UserId);
        }
        return MessageAcceptResult.Success(dto);
    }

    /// <summary>
    /// 读取历史分页。afterSeq/beforeSeq 都是排他边界；升序取 after→before 的前 limit 条，
    /// 降序取 before→after 的后 limit 条。NextSeq 是同一顺序下下一页应使用的游标。
    /// </summary>
    public HistoryPageDto? GetHistory(long roomId, HistoryPaging paging)
    {
        var limit = paging.Limit <= 0 ? _options_.Value.HistoryDefaultLimit : paging.Limit;
        lock (_sync_)
        {
            if (!_rooms_.TryGetValue(roomId, out var room))
            {
                return null;
            }
            IEnumerable<MessageRecord> source = room.History_;
            if (paging.AfterSeq is long after)
            {
                source = source.Where(message => message.Seq > after);
            }
            if (paging.BeforeSeq is long before)
            {
                source = source.Where(message => message.Seq < before);
            }
            var descending = string.Equals(paging.Order, "desc", StringComparison.OrdinalIgnoreCase);
            var ordered = descending
                ? source.OrderByDescending(message => message.Seq)
                : source.OrderBy(message => message.Seq);
            var items = ordered.Take(limit).ToList();
            long? next = items.Count == limit ? items[^1].Seq : null;
            var latest = room.History_.Count == 0 ? 0 : room.History_[^1].Seq;
            return new HistoryPageDto(
                items.Select(DtoMapping.ToDto).ToList(),
                next,
                latest,
                descending ? "desc" : "asc");
        }
    }

    private static void AddParticipant_(RoomState_ room, long userId)
    {
        room.UserStreamCounts_.TryGetValue(userId, out var count);
        room.UserStreamCounts_[userId] = count + 1;
    }

    private static void RemoveParticipant_(RoomState_ room, long userId)
    {
        if (!room.UserStreamCounts_.TryGetValue(userId, out var count))
        {
            return;
        }
        if (count <= 1)
        {
            room.UserStreamCounts_.Remove(userId);
        }
        else
        {
            room.UserStreamCounts_[userId] = count - 1;
        }
    }

    private RoomClosePlan_? RemoveRoomIfEmpty_(RoomState_ room, string reason)
    {
        if (room.UserStreamCounts_.Count > 0)
        {
            return null;
        }
        if (!_rooms_.Remove(room.Id))
        {
            return null;
        }
        room.Closed_ = true;
        var plan = new RoomClosePlan_(
            room.Id,
            reason,
            room.Subscribers_.ToList(),
            room.PushLeases_.ToList());
        room.Subscribers_.Clear();
        room.PushLeases_.Clear();
        return plan;
    }

    private void ExecuteClosePlan_(RoomClosePlan_? plan)
    {
        if (plan is null)
        {
            return;
        }
        foreach (var subscription in plan.Subscribers)
        {
            subscription.Channel.Writer.TryComplete(new RoomClosedException(plan.RoomId));
        }
        foreach (var lease in plan.PushLeases)
        {
            lease.CancelFromRoom();
        }
        _metrics_.Record(ChatEventTypes.RoomClosed, detail: plan.Reason, roomId: plan.RoomId);
        _logger_.LogInformation("Room {RoomId} closed; reason {Reason}", plan.RoomId, plan.Reason);
    }

    private static RoomDto ToDto_(RoomState_ room)
    {
        return new RoomDto(
            room.Id,
            room.Name,
            room.Description,
            room.CreatedBy,
            room.CreatedAt,
            room.UserStreamCounts_.Count);
    }

    private sealed class RoomState_
    {
        public RoomState_(
            long id,
            string name,
            string? description,
            long createdBy,
            DateTimeOffset createdAt)
        {
            Id = id;
            Name = name;
            Description = description;
            CreatedBy = createdBy;
            CreatedAt = createdAt;
        }

        public long Id { get; }

        public string Name { get; }

        public string? Description { get; }

        public long CreatedBy { get; }

        public DateTimeOffset CreatedAt { get; }

        public long NextSeq_ { get; set; }

        public bool Closed_ { get; set; }

        public List<MessageRecord> History_ { get; } = new();

        public HashSet<RoomSubscription> Subscribers_ { get; } = new();

        public List<RoomPushLease> PushLeases_ { get; } = new();

        public Dictionary<long, int> UserStreamCounts_ { get; } = new();
    }

    private sealed record RoomClosePlan_(
        long RoomId,
        string Reason,
        List<RoomSubscription> Subscribers,
        List<RoomPushLease> PushLeases);
}
