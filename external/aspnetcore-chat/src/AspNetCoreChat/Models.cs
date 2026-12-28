using System.ComponentModel.DataAnnotations;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace AspNetCoreChat;

/// <summary>用户角色（Claim 中的角色值与 [Authorize(Roles=...)] 共用）。</summary>
public enum UserRole
{
    /// <summary>普通用户。</summary>
    User,

    /// <summary>管理员。</summary>
    Admin,
}

/// <summary>角色字符串常量。</summary>
public static class ChatRoles
{
    public const string User = "user";
    public const string Admin = "admin";
}

/// <summary>内存用户记录（密码哈希存储）。</summary>
public sealed record UserRecord(
    long Id,
    string Username,
    string DisplayName,
    UserRole Role,
    string PasswordHash,
    DateTimeOffset CreatedAt);

/// <summary>内存消息记录。</summary>
public sealed record MessageRecord(
    long Seq,
    long RoomId,
    long SenderId,
    string SenderName,
    string Text,
    DateTimeOffset CreatedAt);

/// <summary>内存表情包记录（含内容字节；仅元数据对外列表）。</summary>
public sealed record EmoticonRecord(
    long Id,
    string Name,
    long OwnerId,
    string ContentType,
    long Size,
    DateTimeOffset CreatedAt,
    byte[] Content);

/// <summary>统一错误响应体。</summary>
public sealed record ApiError(
    string Error,
    string? Message = null,
    IReadOnlyDictionary<string, string[]>? Errors = null);

/// <summary>用户摘要（不返回密码）。</summary>
public sealed record UserDto(
    long UserId,
    string Username,
    string DisplayName,
    string Role,
    DateTimeOffset CreatedAt);

/// <summary>注册请求。</summary>
public sealed class RegisterRequest
{
    [Required]
    [StringLength(32, MinimumLength = 3)]
    [RegularExpression("^[A-Za-z0-9_.-]+$")]
    public string Username { get; set; } = string.Empty;

    [Required]
    [StringLength(128, MinimumLength = 6)]
    public string Password { get; set; } = string.Empty;

    [StringLength(50)]
    public string? DisplayName { get; set; }
}

/// <summary>登录请求。</summary>
public sealed class LoginRequest
{
    [Required]
    public string Username { get; set; } = string.Empty;

    [Required]
    public string Password { get; set; } = string.Empty;
}

/// <summary>登录成功响应；sessionId 方便演示与测试按 Q-03 路径删除指定会话。</summary>
public sealed record AuthResponse(string SessionId, UserDto User, DateTimeOffset ExpiresAt);

/// <summary>管理员可见的会话摘要。</summary>
public sealed record SessionInfoDto(
    string SessionId,
    long UserId,
    string Username,
    string Role,
    DateTimeOffset CreatedAt,
    DateTimeOffset ExpiresAt);

/// <summary>图片表情包元数据。</summary>
public sealed record EmoticonDto(
    long EmoticonId,
    string Name,
    long OwnerId,
    string ContentType,
    long Size,
    DateTimeOffset CreatedAt);

/// <summary>表情包上传表单（multipart/form-data）。</summary>
public sealed class UploadEmoticonRequest
{
    [Required]
    public IFormFile? File { get; set; }

    [Required]
    [StringLength(100, MinimumLength = 1)]
    public string Name { get; set; } = string.Empty;
}

/// <summary>房间摘要。</summary>
public sealed record RoomDto(
    long RoomId,
    string Name,
    string? Description,
    long CreatedBy,
    DateTimeOffset CreatedAt,
    int ParticipantCount);

/// <summary>创建房间请求。</summary>
public sealed class CreateRoomRequest
{
    [Required]
    [StringLength(100, MinimumLength = 1)]
    public string Name { get; set; } = string.Empty;

    [StringLength(500)]
    public string? Description { get; set; }
}

/// <summary>消息摘要。</summary>
public sealed record MessageDto(
    long Seq,
    long RoomId,
    long SenderId,
    string SenderName,
    string Text,
    DateTimeOffset CreatedAt);

/// <summary>发送消息项（SignalR 客户端到服务端流 / WebSocket Push 消息体）。</summary>
public sealed class SendMessageRequest
{
    public string? Text { get; set; }
}

/// <summary>历史分页响应。</summary>
public sealed record HistoryPageDto(
    IReadOnlyList<MessageDto> Items,
    long? NextSeq,
    long LatestSeq,
    string Order);

/// <summary>Call 等价接口的请求信封（方法名位于请求体内，对应 MPTP 的 Call 形状）。</summary>
public sealed class RpcCallRequest
{
    [Required]
    public string Method { get; set; } = string.Empty;

    [JsonPropertyName("params")]
    public JsonElement? Params { get; set; }
}

/// <summary>Call 等价接口的响应体。</summary>
public sealed record RpcCallResponse(string Method, UserDto Result);

/// <summary>映射辅助。</summary>
public static class DtoMapping
{
    public static string RoleText(UserRole role)
    {
        return role == UserRole.Admin ? ChatRoles.Admin : ChatRoles.User;
    }

    public static UserDto ToDto(UserRecord user)
    {
        return new UserDto(user.Id, user.Username, user.DisplayName, RoleText(user.Role), user.CreatedAt);
    }

    public static MessageDto ToDto(MessageRecord message)
    {
        return new MessageDto(
            message.Seq,
            message.RoomId,
            message.SenderId,
            message.SenderName,
            message.Text,
            message.CreatedAt);
    }

    public static EmoticonDto ToDto(EmoticonRecord emoticon)
    {
        return new EmoticonDto(
            emoticon.Id,
            emoticon.Name,
            emoticon.OwnerId,
            emoticon.ContentType,
            emoticon.Size,
            emoticon.CreatedAt);
    }
}
