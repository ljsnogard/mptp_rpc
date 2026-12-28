using System.Diagnostics;
using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// 请求管线观测中间件：在 next 之后记录方法/端点/状态/耗时，体现中间件的后置收尾半边。
/// 只记录端点显示名（不回显 Cookie、密码或消息正文）。
/// </summary>
public sealed class RequestLogMiddleware
{
    private readonly RequestDelegate _next_;
    private readonly ILogger<RequestLogMiddleware> _logger_;
    private readonly ChatMetrics _metrics_;

    public RequestLogMiddleware(
        RequestDelegate next,
        ILogger<RequestLogMiddleware> logger,
        ChatMetrics metrics)
    {
        _next_ = next;
        _logger_ = logger;
        _metrics_ = metrics;
    }

    /// <summary>包裹一次请求。</summary>
    public async Task InvokeAsync(HttpContext context)
    {
        var stopwatch = Stopwatch.StartNew();
        try
        {
            await _next_(context);
        }
        finally
        {
            stopwatch.Stop();
            var endpoint = context.GetEndpoint()?.DisplayName ?? context.Request.Path.ToString();
            _metrics_.Increment(ChatEventTypes.HttpRequest);
            _logger_.LogInformation(
                "HTTP {Method} {Endpoint} -> {Status} in {ElapsedMs}ms",
                context.Request.Method,
                endpoint,
                context.Response.StatusCode,
                stopwatch.ElapsedMilliseconds);
        }
    }
}
