namespace AspNetCoreChat;

/// <summary>
/// 参考应用的可配置项。默认值面向最小演示；自动化测试按需覆盖。
/// </summary>
public sealed class ChatOptions
{
    /// <summary>配置节名。</summary>
    public const string SectionName = "Chat";

    /// <summary>服务端会话寿命（同时决定 Cookie 票据的 ExpiresUtc）。</summary>
    public TimeSpan SessionLifetime { get; set; } = TimeSpan.FromHours(2);

    /// <summary>后台扫描过期会话的周期。</summary>
    public TimeSpan SessionSweepInterval { get; set; } = TimeSpan.FromSeconds(30);

    /// <summary>每个房间订阅流的有界缓冲容量（Q-08：满则断开该订阅者）。</summary>
    public int RoomSubscriberBufferCapacity { get; set; } = 16;

    /// <summary>表情包应用层大小上限（超过返回 400）。</summary>
    public long MaxEmoticonBytes { get; set; } = 256 * 1024;

    /// <summary>允许上传的表情包内容类型。</summary>
    public string[] AllowedEmoticonContentTypes { get; set; } =
    [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
    ];

    /// <summary>历史分页默认条数。</summary>
    public int HistoryDefaultLimit { get; set; } = 50;

    /// <summary>历史分页条数上限（超过返回 400）。</summary>
    public int HistoryMaxLimit { get; set; } = 200;

    /// <summary>单条文本消息最大长度。</summary>
    public int MaxMessageLength { get; set; } = 4096;

    /// <summary>表情包名称最大长度。</summary>
    public int MaxEmoticonNameLength { get; set; } = 100;

    /// <summary>房间名称最大长度。</summary>
    public int MaxRoomNameLength { get; set; } = 100;

    /// <summary>房间描述最大长度。</summary>
    public int MaxRoomDescriptionLength { get; set; } = 500;

    /// <summary>是否在启动时写入演示账号（admin/alice/bob）。</summary>
    public bool SeedDemoUsers { get; set; } = true;

    /// <summary>演示管理员用户名。</summary>
    public string AdminUserName { get; set; } = "admin";

    /// <summary>演示管理员密码。</summary>
    public string AdminPassword { get; set; } = "admin123";

    /// <summary>演示普通用户 alice 用户名。</summary>
    public string DemoUserName { get; set; } = "alice";

    /// <summary>演示普通用户 alice 密码。</summary>
    public string DemoPassword { get; set; } = "alice123";

    /// <summary>演示普通用户 bob 用户名。</summary>
    public string DemoUserName2 { get; set; } = "bob";

    /// <summary>演示普通用户 bob 密码。</summary>
    public string DemoPassword2 { get; set; } = "bob123";
}
