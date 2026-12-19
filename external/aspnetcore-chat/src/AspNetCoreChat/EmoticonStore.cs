using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>内存表情包存储；内容字节与元数据同在内存，列表只返回元数据。</summary>
public sealed class EmoticonStore
{
    private readonly object _sync_ = new();
    private readonly Dictionary<long, EmoticonRecord> _items_ = new();
    private readonly IOptions<ChatOptions> _options_;
    private readonly ChatMetrics _metrics_;
    private long _nextId_;

    public EmoticonStore(IOptions<ChatOptions> options, ChatMetrics metrics)
    {
        _options_ = options;
        _metrics_ = metrics;
    }

    /// <summary>新增表情包；同一所有者下名称重复返回错误。</summary>
    public (EmoticonRecord? Item, string? Error) Add(
        string name,
        long ownerId,
        string contentType,
        byte[] content)
    {
        var normalizedName = name.Trim();
        if (normalizedName.Length is < 1 || normalizedName.Length > _options_.Value.MaxEmoticonNameLength)
        {
            return (null, "invalid_name");
        }
        if (content.Length == 0)
        {
            return (null, "empty_content");
        }
        if (content.LongLength > _options_.Value.MaxEmoticonBytes)
        {
            return (null, "file_too_large");
        }
        if (!_options_.Value.AllowedEmoticonContentTypes.Contains(contentType, StringComparer.OrdinalIgnoreCase))
        {
            return (null, "unsupported_content_type");
        }

        lock (_sync_)
        {
            if (_items_.Values.Any(item =>
                    item.OwnerId == ownerId
                    && string.Equals(item.Name, normalizedName, StringComparison.OrdinalIgnoreCase)))
            {
                return (null, "emoticon_name_taken");
            }
            var id = ++_nextId_;
            var record = new EmoticonRecord(
                id,
                normalizedName,
                ownerId,
                contentType,
                content.LongLength,
                DateTimeOffset.UtcNow,
                content);
            _items_.Add(id, record);
            _metrics_.Record(ChatEventTypes.EmoticonCreated, detail: contentType, userId: ownerId);
            return (record, null);
        }
    }

    /// <summary>按 ID 查找。</summary>
    public EmoticonRecord? Find(long id)
    {
        lock (_sync_)
        {
            return _items_.GetValueOrDefault(id);
        }
    }

    /// <summary>列出所有表情包元数据（按 ID）。</summary>
    public IReadOnlyList<EmoticonRecord> List()
    {
        lock (_sync_)
        {
            return _items_.Values.OrderBy(item => item.Id).ToList();
        }
    }

    /// <summary>删除表情包。</summary>
    public bool Remove(long id)
    {
        lock (_sync_)
        {
            if (!_items_.Remove(id))
            {
                return false;
            }
            _metrics_.Record(ChatEventTypes.EmoticonDeleted);
            return true;
        }
    }
}
