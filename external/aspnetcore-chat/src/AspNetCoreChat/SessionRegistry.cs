using System.Collections.Concurrent;
using System.Security.Cryptography;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>一条服务端会话；撤销会取消令牌并通知已登记的回调。</summary>
public sealed class SessionRecord
{
    private readonly object _sync_ = new();
    private readonly List<Action> _callbacks_ = new();
    private readonly CancellationTokenSource _cancellation_ = new();
    private bool _revoked_;

    internal SessionRecord(string id, long userId, DateTimeOffset createdAt, DateTimeOffset expiresAt)
    {
        Id = id;
        UserId = userId;
        CreatedAt = createdAt;
        ExpiresAt = expiresAt;
    }

    /// <summary>不透明的会话 ID（只保存在服务端与 Cookie 票据内，不写日志）。</summary>
    public string Id { get; }

    /// <summary>会话所属用户。</summary>
    public long UserId { get; }

    /// <summary>创建时间。</summary>
    public DateTimeOffset CreatedAt { get; }

    /// <summary>过期时间。</summary>
    public DateTimeOffset ExpiresAt { get; }

    /// <summary>会话撤销时取消的令牌（SSE/WebSocket/SignalR 流据此终止）。</summary>
    public CancellationToken Token => _cancellation_.Token;

    /// <summary>是否已经被撤销。</summary>
    public bool IsRevoked
    {
        get
        {
            lock (_sync_)
            {
                return _revoked_;
            }
        }
    }

    /// <summary>在指定时间点是否已过期。</summary>
    public bool IsExpired(DateTimeOffset now)
    {
        return now >= ExpiresAt;
    }

    /// <summary>
    /// 登记撤销回调。已撤销的会话会立即调用回调。
    /// 返回的对象用于注销回调；回调可能在线程池线程执行。
    /// </summary>
    public IDisposable RegisterCallback(Action callback)
    {
        bool invokeNow;
        lock (_sync_)
        {
            if (_revoked_)
            {
                invokeNow = true;
            }
            else
            {
                _callbacks_.Add(callback);
                invokeNow = false;
            }
        }
        if (invokeNow)
        {
            SafeInvoke_(callback);
            return NoopDisposable_.Instance;
        }
        return new Registration_(this, callback);
    }

    internal void Revoke()
    {
        Action[] callbacks;
        lock (_sync_)
        {
            if (_revoked_)
            {
                return;
            }
            _revoked_ = true;
            callbacks = _callbacks_.ToArray();
            _callbacks_.Clear();
        }

        try
        {
            _cancellation_.Cancel();
        }
        catch (AggregateException)
        {
            // 单个令牌回调的异常不能阻止其余会话清理。
        }
        catch (ObjectDisposedException)
        {
        }

        foreach (var callback in callbacks)
        {
            SafeInvoke_(callback);
        }
    }

    private void RemoveCallback_(Action callback)
    {
        lock (_sync_)
        {
            _callbacks_.Remove(callback);
        }
    }

    private static void SafeInvoke_(Action callback)
    {
        try
        {
            callback();
        }
        catch
        {
            // 撤销通知是尽力而为；回调异常不能破坏会话撤销本身。
        }
    }

    private sealed class Registration_ : IDisposable
    {
        private readonly SessionRecord _owner_;
        private readonly Action _callback_;
        private int _disposed_;

        public Registration_(SessionRecord owner, Action callback)
        {
            _owner_ = owner;
            _callback_ = callback;
        }

        public void Dispose()
        {
            if (Interlocked.Exchange(ref _disposed_, 1) == 0)
            {
                _owner_.RemoveCallback_(_callback_);
            }
        }
    }

    private sealed class NoopDisposable_ : IDisposable
    {
        public static readonly NoopDisposable_ Instance = new();

        private NoopDisposable_()
        {
        }

        public void Dispose()
        {
        }
    }
}

/// <summary>
/// 服务端会话注册表。Cookie 票据只携带会话 ID；真正撤销由这里完成，
/// 并同时取消令牌、通知流/连接回调。
/// </summary>
public sealed class SessionRegistry
{
    private readonly ConcurrentDictionary<string, SessionRecord> _sessions_ = new(StringComparer.Ordinal);
    private readonly IOptions<ChatOptions> _options_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<SessionRegistry> _logger_;

    public SessionRegistry(
        IOptions<ChatOptions> options,
        ChatMetrics metrics,
        ILogger<SessionRegistry> logger)
    {
        _options_ = options;
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <summary>为指定用户创建会话。</summary>
    public SessionRecord Create(long userId)
    {
        var now = DateTimeOffset.UtcNow;
        var id = Convert.ToHexString(RandomNumberGenerator.GetBytes(16)).ToLowerInvariant();
        var record = new SessionRecord(id, userId, now, now + _options_.Value.SessionLifetime);
        _sessions_[id] = record;
        _metrics_.Record(ChatEventTypes.SessionCreated, userId: userId);
        _logger_.LogInformation(
            "Session created for user {UserId}; expires at {ExpiresAt:o}",
            userId,
            record.ExpiresAt);
        return record;
    }

    /// <summary>按 ID 读取仍然有效的会话；过期或已撤销返回 false。</summary>
    public bool TryGetActive(string? sessionId, out SessionRecord session)
    {
        session = null!;
        if (string.IsNullOrWhiteSpace(sessionId))
        {
            return false;
        }
        if (!_sessions_.TryGetValue(sessionId, out var record))
        {
            return false;
        }
        var now = DateTimeOffset.UtcNow;
        if (record.IsRevoked || record.IsExpired(now))
        {
            Revoke(sessionId, record.IsExpired(now) ? "expired" : "revoked");
            return false;
        }
        session = record;
        return true;
    }

    /// <summary>按 ID 读取仍然有效的会话；不存在返回 null。</summary>
    public SessionRecord? FindActive(string? sessionId)
    {
        return TryGetActive(sessionId, out var session) ? session : null;
    }

    /// <summary>列出仍然有效的会话（按创建时间）。</summary>
    public IReadOnlyList<SessionRecord> ListActive()
    {
        foreach (var pair in _sessions_)
        {
            TryGetActive(pair.Key, out _);
        }
        return _sessions_.Values
            .Where(session => !session.IsRevoked && !session.IsExpired(DateTimeOffset.UtcNow))
            .OrderBy(session => session.CreatedAt)
            .ToList();
    }

    /// <summary>撤销会话；返回是否找到并移除了该会话。</summary>
    public bool Revoke(string? sessionId, string reason)
    {
        if (string.IsNullOrWhiteSpace(sessionId))
        {
            return false;
        }
        if (!_sessions_.TryRemove(sessionId, out var record))
        {
            return false;
        }
        record.Revoke();
        _metrics_.Record(ChatEventTypes.SessionRevoked, detail: reason, userId: record.UserId);
        _logger_.LogInformation(
            "Session revoked for user {UserId}; reason {Reason}",
            record.UserId,
            reason);
        return true;
    }

    /// <summary>后台扫描：撤销所有过期会话。</summary>
    public void SweepExpired()
    {
        var now = DateTimeOffset.UtcNow;
        foreach (var pair in _sessions_)
        {
            if (pair.Value.IsExpired(now))
            {
                Revoke(pair.Key, "expired");
            }
        }
    }
}
