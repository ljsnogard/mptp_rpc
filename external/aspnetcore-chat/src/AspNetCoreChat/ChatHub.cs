using System.Runtime.CompilerServices;
using System.Threading.Channels;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.SignalR;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>
/// SignalR 实时路由：Pull 为服务端到客户端流（返回 IAsyncEnumerable），Push 为客户端到服务端流
/// （接收 ChannelReader）。每个 Pull 流使用独立的有界订阅；组只用于观察连接生命周期/分组，
/// 广播仍走房间中心的有界订阅缓冲（SignalR 组不是安全边界）。
/// </summary>
[Authorize]
public sealed class ChatHub : Hub
{
    private readonly RoomBroker _broker_;
    private readonly SessionRegistry _sessions_;
    private readonly ChatMetrics _metrics_;
    private readonly IHubContext<ChatHub> _hubContext_;
    private readonly IOptions<ChatOptions> _options_;
    private readonly ILogger<ChatHub> _logger_;
    private const string RevocationRegistrationItemKey = "signalr_revocation_registration";

    public ChatHub(
        RoomBroker broker,
        SessionRegistry sessions,
        ChatMetrics metrics,
        IHubContext<ChatHub> hubContext,
        IOptions<ChatOptions> options,
        ILogger<ChatHub> logger)
    {
        _broker_ = broker;
        _sessions_ = sessions;
        _metrics_ = metrics;
        _hubContext_ = hubContext;
        _options_ = options;
        _logger_ = logger;
    }

    /// <inheritdoc />
    public override async Task OnConnectedAsync()
    {
        var sessionId = Context.User?.GetSessionId();
        if (string.IsNullOrEmpty(sessionId)
            || !_sessions_.TryGetActive(sessionId, out var session))
        {
            Context.Abort();
            return;
        }
        // Hub 实例按调用创建；必须捕获当前 HubCallerContext，并把登记句柄放在连接级 Items 上，
        // 不能在实例字段里保存（OnDisconnectedAsync/后续方法调用可能是另一个 Hub 实例）。
        var callerContext = Context;
        var registration = session.RegisterCallback(() =>
        {
            _metrics_.Record(ChatEventTypes.SignalRRevokedAbort, userId: session.UserId);
            try
            {
                callerContext.Abort();
            }
            catch (ObjectDisposedException)
            {
            }
        });
        callerContext.Items[RevocationRegistrationItemKey] = registration;
        _metrics_.Record(ChatEventTypes.SignalRConnected, userId: session.UserId);
        await base.OnConnectedAsync();
    }

    /// <inheritdoc />
    public override async Task OnDisconnectedAsync(Exception? exception)
    {
        if (Context.Items.TryGetValue(RevocationRegistrationItemKey, out var value)
            && value is IDisposable registration)
        {
            registration.Dispose();
            Context.Items.Remove(RevocationRegistrationItemKey);
        }
        _metrics_.Record(ChatEventTypes.SignalRDisconnected);
        await base.OnDisconnectedAsync(exception);
    }

    /// <summary>
    /// 服务端到客户端 Pull 流。客户端用 connection.stream("PullRoom", roomId) 订阅；
    /// 取消令牌由 SignalR（流取消/连接断开）与会话撤销共同驱动。
    /// </summary>
    public async IAsyncEnumerable<MessageDto> PullRoom(
        long roomId,
        [EnumeratorCancellation] CancellationToken cancellationToken)
    {
        var sessionId = Context.User?.GetSessionId();
        if (string.IsNullOrEmpty(sessionId)
            || !_sessions_.TryGetActive(sessionId, out var session))
        {
            throw new HubException("session_invalid");
        }
        var connectionId = Context.ConnectionId;
        var connectionAborted = Context.ConnectionAborted;
        var subscription = _broker_.Subscribe(roomId, session.UserId);
        if (subscription is null)
        {
            throw new HubException("room_not_found");
        }
        _metrics_.Record(ChatEventTypes.SignalRPullStarted, roomId: roomId, userId: session.UserId);
        var groupName = $"room:{roomId}";
        try
        {
            await _hubContext_.Groups.AddToGroupAsync(connectionId, groupName, cancellationToken);
            _metrics_.Record(
                ChatEventTypes.SignalRGroupJoined,
                detail: groupName,
                roomId: roomId,
                userId: session.UserId);
        }
        catch (OperationCanceledException)
        {
        }
        catch (Exception ex)
        {
            _logger_.LogWarning(ex, "Failed to add connection to room group {Group}", groupName);
        }

        using var linked = CancellationTokenSource.CreateLinkedTokenSource(
            cancellationToken,
            connectionAborted,
            session.Token);
        Exception? terminal = null;
        try
        {
            while (true)
            {
                bool hasData;
                try
                {
                    hasData = await subscription.Reader.WaitToReadAsync(linked.Token);
                }
                catch (OperationCanceledException)
                {
                    break;
                }
                catch (Exception ex)
                {
                    terminal = ex;
                    break;
                }
                if (!hasData)
                {
                    break;
                }
                while (subscription.Reader.TryRead(out var message))
                {
                    yield return message;
                }
            }
        }
        finally
        {
            _broker_.Unsubscribe(subscription);
            try
            {
                await _hubContext_.Groups.RemoveFromGroupAsync(
                    connectionId,
                    groupName,
                    CancellationToken.None);
                _metrics_.Record(
                    ChatEventTypes.SignalRGroupLeft,
                    detail: groupName,
                    roomId: roomId,
                    userId: session.UserId);
            }
            catch (Exception ex)
            {
                _logger_.LogDebug(ex, "Failed to remove connection from room group {Group}", groupName);
            }
            _metrics_.Record(ChatEventTypes.SignalRPullEnded, roomId: roomId, userId: session.UserId);
        }

        if (terminal is SlowConsumerException)
        {
            throw new HubException("slow_consumer");
        }
        if (terminal is RoomClosedException)
        {
            throw new HubException("room_closed");
        }
        if (terminal is not null)
        {
            throw new HubException("stream_error");
        }
    }

    /// <summary>
    /// 客户端到服务端 Push 流。客户端用 connection.send("PushRoom", roomId, channelReader) 发送；
    /// 无效项不写入不广播并终止该流；正常完成不追加协议级最终回执。
    /// </summary>
    public async Task PushRoom(
        long roomId,
        ChannelReader<SendMessageRequest> messages)
    {
        var sessionId = Context.User?.GetSessionId();
        if (string.IsNullOrEmpty(sessionId)
            || !_sessions_.TryGetActive(sessionId, out var session))
        {
            throw new HubException("session_invalid");
        }
        var lease = _broker_.BeginPush(roomId, session.UserId);
        if (lease is null)
        {
            throw new HubException("room_not_found");
        }
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(
            Context.ConnectionAborted,
            session.Token,
            lease.ClosedToken);
        try
        {
            try
            {
                await foreach (var item in messages.ReadAllAsync(linked.Token))
                {
                    var text = item?.Text?.Trim();
                    if (string.IsNullOrEmpty(text))
                    {
                        _metrics_.Record(
                            ChatEventTypes.PushInvalidItem,
                            detail: "empty_text",
                            roomId: roomId,
                            userId: session.UserId);
                        throw new HubException("invalid_message");
                    }
                    if (text.Length > _options_.Value.MaxMessageLength)
                    {
                        _metrics_.Record(
                            ChatEventTypes.PushInvalidItem,
                            detail: "message_too_long",
                            roomId: roomId,
                            userId: session.UserId);
                        throw new HubException("invalid_message");
                    }
                    var result = _broker_.AcceptMessage(lease, session.UserId, text);
                    if (!result.Ok)
                    {
                        _metrics_.Record(
                            ChatEventTypes.PushInvalidItem,
                            detail: result.Error,
                            roomId: roomId,
                            userId: session.UserId);
                        throw new HubException(result.Error ?? "message_rejected");
                    }
                    _metrics_.Record(
                        ChatEventTypes.PushItemAccepted,
                        roomId: roomId,
                        userId: session.UserId);
                }
            }
            catch (OperationCanceledException) when (linked.IsCancellationRequested)
            {
            }
            catch (ChannelClosedException)
            {
            }
        }
        finally
        {
            _broker_.EndPush(lease);
            lease.Dispose();
        }
    }
}
