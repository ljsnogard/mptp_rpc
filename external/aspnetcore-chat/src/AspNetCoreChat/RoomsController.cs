using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>房间资源端点：匿名列举，登录创建/删除，登录读取同一 resource 的历史（请求头分页）。</summary>
[ApiController]
public sealed class RoomsController : ControllerBase
{
    private readonly RoomBroker _broker_;
    private readonly IAuthorizationService _authorization_;
    private readonly SessionRegistry _sessions_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<SseSubscriptionResult> _sseLogger_;
    private readonly ILogger<RoomsController> _logger_;

    public RoomsController(
        RoomBroker broker,
        IAuthorizationService authorization,
        SessionRegistry sessions,
        ChatMetrics metrics,
        ILogger<SseSubscriptionResult> sseLogger,
        ILogger<RoomsController> logger)
    {
        _broker_ = broker;
        _authorization_ = authorization;
        _sessions_ = sessions;
        _metrics_ = metrics;
        _sseLogger_ = sseLogger;
        _logger_ = logger;
    }

    /// <summary>匿名列举房间。</summary>
    [HttpGet("rooms")]
    [AllowAnonymous]
    [ChatAccessMethod(ChatAccessMethods.View)]
    public ActionResult<IReadOnlyList<RoomDto>> List()
    {
        return Ok(_broker_.ListRooms());
    }

    /// <summary>登录用户创建房间；创建请求不成为参与者，也不自动保活（Q-01）。</summary>
    [HttpPost("rooms")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.Post)]
    public IActionResult Create([FromBody] CreateRoomRequest request)
    {
        var userId = User.GetUserId();
        if (userId is null)
        {
            return Unauthorized(new ApiError("login_required", "Login required."));
        }
        var (room, error) = _broker_.CreateRoom(request.Name, request.Description, userId.Value);
        if (room is null)
        {
            return BadRequest(new ApiError(error ?? "invalid_room", "Could not create room."));
        }
        _logger_.LogInformation("Room {RoomId} created", room.RoomId);
        return Created($"/rooms/{room.RoomId}", room);
    }

    /// <summary>所有者删除房间；删除会终止所有关联流并删除历史。</summary>
    [HttpDelete("rooms/{roomId}")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.Drop)]
    public async Task<IActionResult> Delete(long roomId)
    {
        var room = _broker_.FindRoom(roomId);
        if (room is null)
        {
            return NotFound(new ApiError("room_not_found", "Room not found."));
        }
        var authorization = await _authorization_.AuthorizeAsync(
            User,
            new RoomResource(room.CreatedBy),
            ChatPolicies.ResourceOwner);
        if (!authorization.Succeeded)
        {
            return Forbid();
        }
        if (!_broker_.DeleteRoom(roomId, "deleted_by_owner"))
        {
            return NotFound(new ApiError("room_not_found", "Room not found."));
        }
        _logger_.LogInformation("Room {RoomId} deleted", roomId);
        return NoContent();
    }

    /// <summary>
    /// 与 Pull 同一 resource 的历史 View：分页参数来自请求头，由 HistoryPagingModelBinder
    /// 绑定为强类型参数；缺失/重复/非法/越界返回 400。
    /// </summary>
    [HttpGet("rooms/{roomId}/events")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.View, ChatAccessMethods.Pull)]
    public IActionResult Events(long roomId, HistoryPaging paging)
    {
        if (AcceptsEventStream(Request))
        {
            var sessionId = User.GetSessionId();
            if (string.IsNullOrEmpty(sessionId)
                || !_sessions_.TryGetActive(sessionId, out var session))
            {
                AuthChallenge.Write(Response, "login_required");
                return Unauthorized(new ApiError("login_required", "Login required."));
            }
            if (_broker_.FindRoom(roomId) is null)
            {
                return NotFound(new ApiError("room_not_found", "Room not found."));
            }
            var subscription = _broker_.Subscribe(roomId, session.UserId);
            if (subscription is null)
            {
                return NotFound(new ApiError("room_not_found", "Room not found."));
            }
            return new SseSubscriptionResult(
                _broker_,
                subscription,
                session.Token,
                _metrics_,
                _sseLogger_);
        }
        var page = _broker_.GetHistory(roomId, paging);
        if (page is null)
        {
            return NotFound(new ApiError("room_not_found", "Room not found."));
        }
        return Ok(page);
    }

    private static bool AcceptsEventStream(HttpRequest request)
    {
        if (!request.Headers.TryGetValue("Accept", out var values))
        {
            return false;
        }
        foreach (var value in values)
        {
            if (value is not null
                && value.Contains("text/event-stream", StringComparison.OrdinalIgnoreCase))
            {
                return true;
            }
        }
        return false;
    }
}
