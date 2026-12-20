using System.Security.Claims;

namespace AspNetCoreChat;

/// <summary>从 Cookie 认证产生的 ClaimsPrincipal 读取用户与会话信息。</summary>
public static class ClaimsExtensions
{
    /// <summary>会话 ID 的 Claim 类型。</summary>
    public const string SessionIdClaimType = "sid";

    /// <summary>读取用户 ID。</summary>
    public static long? GetUserId(this ClaimsPrincipal user)
    {
        return long.TryParse(user.FindFirstValue(ClaimTypes.NameIdentifier), out var id) ? id : null;
    }

    /// <summary>读取会话 ID。</summary>
    public static string? GetSessionId(this ClaimsPrincipal user)
    {
        return user.FindFirstValue(SessionIdClaimType);
    }
}
