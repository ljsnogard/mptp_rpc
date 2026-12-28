using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>兜底异常边界：未开始的响应写 500 JSON，不泄漏异常细节。</summary>
public sealed class ExceptionHandlingMiddleware
{
    private readonly RequestDelegate _next_;
    private readonly ILogger<ExceptionHandlingMiddleware> _logger_;

    public ExceptionHandlingMiddleware(RequestDelegate next, ILogger<ExceptionHandlingMiddleware> logger)
    {
        _next_ = next;
        _logger_ = logger;
    }

    /// <summary>包裹一次请求。</summary>
    public async Task InvokeAsync(HttpContext context)
    {
        try
        {
            await _next_(context);
        }
        catch (Exception exception)
        {
            _logger_.LogError(exception, "Unhandled exception in request pipeline");
            if (context.Response.HasStarted)
            {
                throw;
            }
            context.Response.Clear();
            context.Response.StatusCode = StatusCodes.Status500InternalServerError;
            context.Response.ContentType = "application/json";
            await context.Response.WriteAsJsonAsync(
                new ApiError("internal_error", "Internal server error."));
        }
    }
}
