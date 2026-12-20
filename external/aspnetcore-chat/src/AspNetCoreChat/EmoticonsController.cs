using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>表情包资源端点：匿名列举/下载，登录上传，所有者删除。</summary>
[ApiController]
public sealed class EmoticonsController : ControllerBase
{
    private readonly EmoticonStore _store_;
    private readonly IAuthorizationService _authorization_;
    private readonly IOptions<ChatOptions> _options_;
    private readonly ILogger<EmoticonsController> _logger_;

    public EmoticonsController(
        EmoticonStore store,
        IAuthorizationService authorization,
        IOptions<ChatOptions> options,
        ILogger<EmoticonsController> logger)
    {
        _store_ = store;
        _authorization_ = authorization;
        _options_ = options;
        _logger_ = logger;
    }

    /// <summary>匿名列举表情包元数据。</summary>
    [HttpGet("emoticons")]
    [AllowAnonymous]
    [ChatAccessMethod(ChatAccessMethods.View)]
    public ActionResult<IReadOnlyList<EmoticonDto>> List()
    {
        return Ok(_store_.List().Select(DtoMapping.ToDto).ToList());
    }

    /// <summary>匿名下载表情包内容，携带内容类型与 Content-Disposition。</summary>
    [HttpGet("emoticons/{emoticonId}/content")]
    [AllowAnonymous]
    [ChatAccessMethod(ChatAccessMethods.View)]
    public IActionResult Download(long emoticonId)
    {
        var emoticon = _store_.Find(emoticonId);
        if (emoticon is null)
        {
            return NotFound(new ApiError("emoticon_not_found", "Emoticon not found."));
        }
        return File(
            emoticon.Content,
            emoticon.ContentType,
            fileDownloadName: emoticon.Name);
    }

    /// <summary>登录用户上传表情包（multipart/form-data：name + file）。</summary>
    [HttpPost("emoticons")]
    [Authorize]
    [Consumes("multipart/form-data")]
    [ChatAccessMethod(ChatAccessMethods.Post)]
    public async Task<IActionResult> Upload([FromForm] UploadEmoticonRequest request)
    {
        var file = request.File;
        if (file is null)
        {
            return BadRequest(new ApiError("file_required", "A file is required."));
        }
        if (file.Length <= 0)
        {
            return BadRequest(new ApiError("empty_file", "The uploaded file is empty."));
        }
        if (file.Length > _options_.Value.MaxEmoticonBytes)
        {
            return BadRequest(new ApiError(
                "file_too_large",
                $"The uploaded file exceeds {_options_.Value.MaxEmoticonBytes} bytes."));
        }
        if (!_options_.Value.AllowedEmoticonContentTypes.Contains(
                file.ContentType,
                StringComparer.OrdinalIgnoreCase))
        {
            return BadRequest(new ApiError(
                "unsupported_content_type",
                "Unsupported emoticon content type."));
        }
        var userId = User.GetUserId();
        if (userId is null)
        {
            return Unauthorized(new ApiError("login_required", "Login required."));
        }

        byte[] content;
        try
        {
            await using var stream = new MemoryStream(checked((int)file.Length));
            await file.CopyToAsync(stream, HttpContext.RequestAborted);
            content = stream.ToArray();
        }
        catch (OperationCanceledException) when (HttpContext.RequestAborted.IsCancellationRequested)
        {
            throw;
        }

        var (emoticon, error) = _store_.Add(
            request.Name,
            userId.Value,
            file.ContentType,
            content);
        if (emoticon is null)
        {
            return BadRequest(new ApiError(error ?? "invalid_emoticon", "Invalid emoticon upload."));
        }
        _logger_.LogInformation(
            "Emoticon {EmoticonId} uploaded by user {UserId} ({ContentType}, {Size} bytes)",
            emoticon.Id,
            userId.Value,
            emoticon.ContentType,
            emoticon.Size);
        return Created(
            $"/emoticons/{emoticon.Id}/content",
            DtoMapping.ToDto(emoticon));
    }

    /// <summary>登录用户删除自己的表情包；非所有者 403，管理员暂按普通用户处理（Q-08）。</summary>
    [HttpDelete("emoticons/{emoticonId}")]
    [Authorize]
    [ChatAccessMethod(ChatAccessMethods.Drop)]
    public async Task<IActionResult> Delete(long emoticonId)
    {
        var emoticon = _store_.Find(emoticonId);
        if (emoticon is null)
        {
            return NotFound(new ApiError("emoticon_not_found", "Emoticon not found."));
        }
        var authorization = await _authorization_.AuthorizeAsync(
            User,
            new EmoticonResource(emoticon.OwnerId),
            ChatPolicies.ResourceOwner);
        if (!authorization.Succeeded)
        {
            return Forbid();
        }
        if (!_store_.Remove(emoticonId))
        {
            return NotFound(new ApiError("emoticon_not_found", "Emoticon not found."));
        }
        _logger_.LogInformation("Emoticon {EmoticonId} deleted", emoticonId);
        return NoContent();
    }
}
