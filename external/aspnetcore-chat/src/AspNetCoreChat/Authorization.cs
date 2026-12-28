using Microsoft.AspNetCore.Authorization;

namespace AspNetCoreChat;

/// <summary>策略名常量。</summary>
public static class ChatPolicies
{
    /// <summary>资源所有者（表情包、房间；管理员不自动通过，符合 Q-08）。</summary>
    public const string ResourceOwner = "ChatResourceOwner";

    /// <summary>删除会话：本人或管理员。</summary>
    public const string SessionDelete = "ChatSessionDelete";
}

/// <summary>资源所有者需求。</summary>
public sealed record ResourceOwnerRequirement : IAuthorizationRequirement;

/// <summary>会话删除需求（调用者 + 操作 + 资源）。</summary>
public sealed record SessionDeleteRequirement : IAuthorizationRequirement;

/// <summary>表情包授权资源（只暴露所有者 ID 与操作所需字段）。</summary>
public sealed record EmoticonResource(long OwnerId);

/// <summary>房间授权资源。</summary>
public sealed record RoomResource(long OwnerId);

/// <summary>会话授权资源（目标会话 ID 与所属用户）。</summary>
public sealed record SessionResource(string SessionId, long UserId);

/// <summary>表情包/房间所有者授权处理器；管理员不自动获得资源所有者权限。</summary>
public sealed class ResourceOwnerHandler : AuthorizationHandler<ResourceOwnerRequirement>
{
    /// <inheritdoc />
    protected override Task HandleRequirementAsync(
        AuthorizationHandlerContext context,
        ResourceOwnerRequirement requirement)
    {
        var userId = context.User.GetUserId();
        if (userId is not null)
        {
            var owned = context.Resource switch
            {
                EmoticonResource emoticon => emoticon.OwnerId == userId.Value,
                RoomResource room => room.OwnerId == userId.Value,
                _ => false,
            };
            if (owned)
            {
                context.Succeed(requirement);
            }
        }
        return Task.CompletedTask;
    }
}

/// <summary>会话删除授权处理器：调用者是会话本人或管理员。</summary>
public sealed class SessionDeleteHandler : AuthorizationHandler<SessionDeleteRequirement>
{
    /// <inheritdoc />
    protected override Task HandleRequirementAsync(
        AuthorizationHandlerContext context,
        SessionDeleteRequirement requirement)
    {
        if (context.Resource is SessionResource session
            && (context.User.GetUserId() == session.UserId
                || context.User.IsInRole(ChatRoles.Admin)))
        {
            context.Succeed(requirement);
        }
        return Task.CompletedTask;
    }
}
