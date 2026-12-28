using Microsoft.AspNetCore.Mvc.Controllers;
using Microsoft.AspNetCore.Mvc.Filters;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// 自定义 MVC 动作过滤器：动作执行前计数并写响应头，动作返回后记录结果。
/// 用于观察过滤器管线顺序，以及证明默认 Head 自省没有执行业务动作。
/// </summary>
public sealed class ActionTraceFilter : IAsyncActionFilter
{
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<ActionTraceFilter> _logger_;

    public ActionTraceFilter(ChatMetrics metrics, ILogger<ActionTraceFilter> logger)
    {
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <inheritdoc />
    public async Task OnActionExecutionAsync(ActionExecutingContext context, ActionExecutionDelegate next)
    {
        var descriptor = context.ActionDescriptor;
        var actionName = descriptor is ControllerActionDescriptor controller
            ? $"{controller.ControllerName}.{controller.ActionName}"
            : descriptor.DisplayName ?? "unknown";
        _metrics_.Increment($"action:{actionName}");
        context.HttpContext.Response.Headers["X-Chat-Action"] = actionName;

        var executed = await next();
        if (executed.Exception is { } exception && !executed.ExceptionHandled)
        {
            _logger_.LogError(exception, "Action {Action} threw", actionName);
        }
        else
        {
            _logger_.LogDebug("Action {Action} returned", actionName);
        }
    }
}
