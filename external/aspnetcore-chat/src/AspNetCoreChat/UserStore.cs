using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>内存用户存储；按用户名去重（忽略大小写），不返回密码。</summary>
public sealed class UserStore
{
    private readonly object _sync_ = new();
    private readonly Dictionary<long, UserRecord> _users_ = new();
    private readonly Dictionary<string, long> _byUsername_ = new(StringComparer.OrdinalIgnoreCase);
    private readonly IOptions<ChatOptions> _options_;
    private long _nextId_;

    public UserStore(IOptions<ChatOptions> options)
    {
        _options_ = options;
        SeedDemoUsers_();
    }

    /// <summary>按 ID 查找用户。</summary>
    public UserRecord? Find(long id)
    {
        lock (_sync_)
        {
            return _users_.GetValueOrDefault(id);
        }
    }

    /// <summary>按用户名查找用户（忽略大小写）。</summary>
    public UserRecord? FindByUsername(string username)
    {
        lock (_sync_)
        {
            return _byUsername_.TryGetValue(username, out var id)
                ? _users_.GetValueOrDefault(id)
                : null;
        }
    }

    /// <summary>列出全部用户（按 ID）。</summary>
    public IReadOnlyList<UserRecord> List()
    {
        lock (_sync_)
        {
            return _users_.Values.OrderBy(user => user.Id).ToList();
        }
    }

    /// <summary>注册普通用户；失败时返回错误码。</summary>
    public bool TryRegister(
        string username,
        string password,
        string? displayName,
        out UserRecord user,
        out string error)
    {
        user = null!;
        var normalizedUsername = username.Trim();
        var normalizedDisplayName = string.IsNullOrWhiteSpace(displayName)
            ? normalizedUsername
            : displayName.Trim();
        if (!IsValidUsername_(normalizedUsername))
        {
            error = "invalid_username";
            return false;
        }
        if (password.Length is < 6 or > 128)
        {
            error = "invalid_password";
            return false;
        }
        if (normalizedDisplayName.Length is < 1 or > 50)
        {
            error = "invalid_display_name";
            return false;
        }

        lock (_sync_)
        {
            if (_byUsername_.ContainsKey(normalizedUsername))
            {
                error = "username_taken";
                return false;
            }
            var record = new UserRecord(
                ++_nextId_,
                normalizedUsername,
                normalizedDisplayName,
                UserRole.User,
                PasswordHasher.Hash(password),
                DateTimeOffset.UtcNow);
            _users_.Add(record.Id, record);
            _byUsername_.Add(record.Username, record.Id);
            user = record;
            error = string.Empty;
            return true;
        }
    }

    /// <summary>写入演示用户（仅首次；失败静默跳过）。</summary>
    private void SeedDemoUsers_()
    {
        if (!_options_.Value.SeedDemoUsers)
        {
            return;
        }
        AddSeeded_(_options_.Value.AdminUserName, _options_.Value.AdminPassword, "Administrator", UserRole.Admin);
        AddSeeded_(_options_.Value.DemoUserName, _options_.Value.DemoPassword, "Alice", UserRole.User);
        AddSeeded_(_options_.Value.DemoUserName2, _options_.Value.DemoPassword2, "Bob", UserRole.User);
    }

    private void AddSeeded_(string username, string password, string displayName, UserRole role)
    {
        if (!IsValidUsername_(username) || password.Length < 6)
        {
            return;
        }
        lock (_sync_)
        {
            if (_byUsername_.ContainsKey(username))
            {
                return;
            }
            var record = new UserRecord(
                ++_nextId_,
                username,
                displayName,
                role,
                PasswordHasher.Hash(password),
                DateTimeOffset.UtcNow);
            _users_.Add(record.Id, record);
            _byUsername_.Add(record.Username, record.Id);
        }
    }

    private static bool IsValidUsername_(string username)
    {
        if (username.Length is < 3 or > 32)
        {
            return false;
        }
        return username.All(c => char.IsAsciiLetterOrDigit(c) || c is '_' or '-' or '.');
    }
}
