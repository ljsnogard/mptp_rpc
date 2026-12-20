using System.Globalization;
using System.Security.Claims;
using Microsoft.AspNetCore.Authentication;
using Microsoft.AspNetCore.Authentication.Cookies;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// 注册/登录/登出与管理员会话管理。Cookie 认证只在这里签发/清除；
/// 登出与登录不进入 Call 路径，符合 S-Q-11。
/// </summary>
[ApiController]
public sealed class AuthController : ControllerBase
{
    private readonly UserStore _users_;
    private readonly SessionRegistry _sessions_;
    private readonly IAuthorizationService _authorization_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<AuthController> _logger_;

    public AuthController(
        UserStore users,
        SessionRegistry sessions,
        IAuthorizationService authorization,
        ChatMetrics metrics,
        ILogger<AuthController> logger)
    {
        _users_ = users;
        _sessions_ = sessions;
        _authorization_ = authorization;
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <summary>注册普通用户；注册成功不自动登录。</summary>
    [HttpPost("auth/register")]
    [AllowAnonymous]
    [ChatAccessMethod(ChatAccessMethods.Post)]
    public ActionResult<UserDto> Register([FromBody] RegisterRequest request)
    {
        if (!_users_.TryRegister(request.Username, request.Password, request.DisplayName, out var user, out var error))
        {
            return BadRequest(new ApiError(error, ErrorMessage_(error)));
        }
        return Created($"/users/{user.Id}", DtoMapping.ToDto(user));
    }

    /// <summary>登录；成功签发 Cookie，失败返回 401 + 挑战。</summary>
    [HttpPost("auth/login")]
    [AllowAnonymous]
    [ChatAccessMethod(ChatAccessMethods.Post)]
    public async Task<IActionResult> Login([FromBody] LoginRequest request)
    {
        var user = _users_.FindByUsername(request.Username.Trim());
        if (user is null || !PasswordHasher.Verify(request.Password, user.PasswordHash))
        {
            _metrics_.Record(ChatEventTypes.LoginFailure);
            _logger_.LogInformation("Login failed");
            AuthChallenge.Write(HttpContext.Response, "invalid_credentials");
            return Unauthorized(new ApiError("invalid_credentials", "Invalid username or password."));
        }

        // 轮换：请求若已带有效旧会话，登录成功时撤销旧会话，再签发新会话。
        var previousSessionId = User.GetSessionId();
        if (!string.IsNullOrEmpty(previousSessionId))
        {
            _sessions_.Revoke(previousSessionId, "rotated_by_login");
        }

        var session = _sessions_.Create(user.Id);
        var claims = new List<Claim>
        {
            new(ClaimTypes.NameIdentifier, user.Id.ToString(CultureInfo.InvariantCulture)),
            new(ClaimTypes.Name, user.Username),
            new(ClaimTypes.Role, DtoMapping.RoleText(user.Role)),
            new(ClaimsExtensions.SessionIdClaimType, session.Id),
            new("display_name", user.DisplayName),
        };
        var identity = new ClaimsIdentity(claims, CookieAuthenticationDefaults.AuthenticationScheme);
        var principal = new ClaimsPrincipal(identity);
        var properties = new AuthenticationProperties
        {
            IsPersistent = false,
            ExpiresUtc = session.ExpiresAt,
        };
        await HttpContext.SignInAsync(CookieAuthenticationDefaults.AuthenticationScheme, principal, properties);
        _metrics_.Record(ChatEventTypes.LoginSuccess, userId: user.Id);
        _logger_.LogInformation("Login succeeded for user {UserId}", user.Id);
        return Ok(new AuthResponse(session.Id, DtoMapping.ToDto(user), session.ExpiresAt));
    }

    /// <summary>本人登出：撤销当前会话并清除 Cookie。</summary>
    [HttpDelete("auth/session")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.Drop)]
    public async Task<IActionResult> Logout()
    {
        var sessionId = User.GetSessionId();
        if (!string.IsNullOrEmpty(sessionId))
        {
            _sessions_.Revoke(sessionId, "logout");
        }
        await HttpContext.SignOutAsync(CookieAuthenticationDefaults.AuthenticationScheme);
        return NoContent();
    }

    /// <summary>管理员列出活动会话。</summary>
    [HttpGet("auth/sessions")]
    [Authorize(Roles = ChatRoles.Admin)]
    [ChatAccessMethod(ChatAccessMethods.View)]
    public ActionResult<IReadOnlyList<SessionInfoDto>> ListSessions()
    {
        var result = new List<SessionInfoDto>();
        foreach (var session in _sessions_.ListActive())
        {
            var user = _users_.Find(session.UserId);
            result.Add(new SessionInfoDto(
                session.Id,
                session.UserId,
                user?.Username ?? "unknown",
                user is null ? ChatRoles.User : DtoMapping.RoleText(user.Role),
                session.CreatedAt,
                session.ExpiresAt));
        }
        return Ok(result);
    }

    /// <summary>按标识删除会话（Q-03）：本人或管理员；普通用户删除他人返回 403。</summary>
    [HttpDelete("auth/sessions/{sessionId}")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.Drop)]
    public async Task<IActionResult> DeleteSession(string sessionId)
    {
        var target = _sessions_.FindActive(sessionId);
        if (target is null)
        {
            return NotFound(new ApiError("session_not_found", "Session not found."));
        }
        var authorization = await _authorization_.AuthorizeAsync(
            User,
            new SessionResource(target.Id, target.UserId),
            ChatPolicies.SessionDelete);
        if (!authorization.Succeeded)
        {
            return Forbid();
        }
        var callerId = User.GetUserId();
        var isSelf = target.UserId == callerId;
        _sessions_.Revoke(target.Id, isSelf ? "self_deleted" : "admin_deleted");
        if (isSelf)
        {
            await HttpContext.SignOutAsync(CookieAuthenticationDefaults.AuthenticationScheme);
        }
        return NoContent();
    }

    private static string ErrorMessage_(string error)
    {
        return error switch
        {
            "invalid_username" => "Username must be 3-32 letters, digits, '_', '-', or '.'.",
            "invalid_password" => "Password must be 6-128 characters.",
            "invalid_display_name" => "Display name must be 1-50 characters.",
            "username_taken" => "Username is already taken.",
            _ => "Invalid registration request.",
        };
    }
}
