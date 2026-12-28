using System.Text.Json;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// Call 最小场景的 HTTP 等价物：方法名位于单个端点的请求信封内。
/// 当前只实现 <c>get_profile</c>；服务端身份来自请求级 HttpContext.User，而不是连接建立时缓存。
/// </summary>
[ApiController]
public sealed class RpcController : ControllerBase
{
    private readonly UserStore _users_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<RpcController> _logger_;

    public RpcController(
        UserStore users,
        ChatMetrics metrics,
        ILogger<RpcController> logger)
    {
        _users_ = users;
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <summary>处理 Call 信封：decode → 按方法分派 → 写 typed 回复或错误。</summary>
    [HttpPost("rpc/user-service")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.Call)]
    public ActionResult<RpcCallResponse> Call([FromBody] RpcCallRequest request)
    {
        _metrics_.Record(ChatEventTypes.CallInvoked, detail: request.Method);
        if (!string.Equals(request.Method, "get_profile", StringComparison.Ordinal))
        {
            return BadRequest(new ApiError("unknown_method", "Unknown method."));
        }
        if (request.Params is { } parameters
            && parameters.ValueKind is not JsonValueKind.Null)
        {
            if (parameters.ValueKind != JsonValueKind.Object || parameters.EnumerateObject().Any())
            {
                return BadRequest(new ApiError(
                    "invalid_params",
                    "get_profile takes no parameters."));
            }
        }
        var userId = User.GetUserId();
        if (userId is null)
        {
            return Unauthorized(new ApiError("login_required", "Login required."));
        }
        var user = _users_.Find(userId.Value);
        if (user is null)
        {
            return Unauthorized(new ApiError("login_required", "Login required."));
        }
        _logger_.LogInformation("Call get_profile handled for user {UserId}", userId.Value);
        return Ok(new RpcCallResponse("get_profile", DtoMapping.ToDto(user)));
    }
}
