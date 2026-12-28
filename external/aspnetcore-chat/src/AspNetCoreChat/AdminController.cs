using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;

namespace AspNetCoreChat;

/// <summary>管理员观测端点：同时用于观察端点级角色策略与默认 Head 自省的身份差异。</summary>
[ApiController]
public sealed class AdminController : ControllerBase
{
    private readonly UserStore _users_;
    private readonly SessionRegistry _sessions_;
    private readonly RoomBroker _broker_;
    private readonly EmoticonStore _emoticons_;
    private readonly ChatMetrics _metrics_;

    public AdminController(
        UserStore users,
        SessionRegistry sessions,
        RoomBroker broker,
        EmoticonStore emoticons,
        ChatMetrics metrics)
    {
        _users_ = users;
        _sessions_ = sessions;
        _broker_ = broker;
        _emoticons_ = emoticons;
        _metrics_ = metrics;
    }

    /// <summary>管理员查看计数与事件环摘要。</summary>
    [HttpGet("admin/overview")]
    [Authorize(Roles = ChatRoles.Admin)]
    [ChatAccessMethod(ChatAccessMethods.View)]
    public IActionResult Overview()
    {
        return Ok(new
        {
            users = _users_.List().Count,
            activeSessions = _sessions_.ListActive().Count,
            rooms = _broker_.ListRooms().Count,
            emoticons = _emoticons_.List().Count,
            counters = _metrics_.Counters(),
            recentEvents = _metrics_.RecentEvents(50),
        });
    }
}
