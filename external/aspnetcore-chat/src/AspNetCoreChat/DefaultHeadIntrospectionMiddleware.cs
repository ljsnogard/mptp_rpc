using System.Security.Claims;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Routing;
using Microsoft.AspNetCore.Routing.Patterns;
using Microsoft.AspNetCore.Routing.Template;
using Microsoft.Extensions.Logging;

namespace AspNetCoreChat;

/// <summary>
/// 默认 Head 自省的步骤 2 临时实现：
/// 不提供显式 HEAD 端点时，枚举同一路径下的候选路由端点，按调用者身份评估**端点级**授权，
/// 把可用 MPTP 方法集合写入专用结构化响应头并返回空体。
/// 不解析具体资源、不调用资源级授权、不执行业务动作（T1.5 Q-06/Q-07 工作默认）。
/// </summary>
public sealed class DefaultHeadIntrospectionMiddleware
{
    /// <summary>临时专用结构化响应头；最终头键/schema 留待设计评审。</summary>
    public const string AvailableMethodsHeaderName = "X-Chat-Available-Methods";

    private readonly RequestDelegate _next_;
    private readonly EndpointCatalog _catalog_;
    private readonly IAuthorizationPolicyProvider _policyProvider_;
    private readonly IAuthorizationService _authorizationService_;
    private readonly ChatMetrics _metrics_;
    private readonly ILogger<DefaultHeadIntrospectionMiddleware> _logger_;

    public DefaultHeadIntrospectionMiddleware(
        RequestDelegate next,
        EndpointCatalog catalog,
        IAuthorizationPolicyProvider policyProvider,
        IAuthorizationService authorizationService,
        ChatMetrics metrics,
        ILogger<DefaultHeadIntrospectionMiddleware> logger)
    {
        _next_ = next;
        _catalog_ = catalog;
        _policyProvider_ = policyProvider;
        _authorizationService_ = authorizationService;
        _metrics_ = metrics;
        _logger_ = logger;
    }

    /// <summary>处理一次请求。</summary>
    public async Task InvokeAsync(HttpContext context)
    {
        if (!HttpMethods.IsHead(context.Request.Method))
        {
            await _next_(context);
            return;
        }

        var matched = context.GetEndpoint();
        if (matched is not null && HasExplicitHead_(matched))
        {
            await _next_(context);
            return;
        }

        var candidates = new List<(RouteEndpoint Endpoint, string[] Methods)>();
        foreach (var endpoint in _catalog_.Endpoints())
        {
            if (endpoint is not RouteEndpoint routeEndpoint)
            {
                continue;
            }
            var methods = routeEndpoint.Metadata
                .OfType<ChatAccessMethodAttribute>()
                .SelectMany(attribute => attribute.Methods)
                .Distinct(StringComparer.Ordinal)
                .ToArray();
            if (methods.Length == 0)
            {
                continue;
            }
            if (!RouteMatches_(routeEndpoint.RoutePattern, context.Request.Path))
            {
                continue;
            }
            candidates.Add((routeEndpoint, methods));
        }

        if (candidates.Count == 0)
        {
            await _next_(context);
            return;
        }

        var allowed = new HashSet<string>(StringComparer.Ordinal)
        {
            ChatAccessMethods.Head,
        };
        foreach (var (endpoint, methods) in candidates)
        {
            if (!await EndpointAllowsAsync_(context.User, endpoint))
            {
                continue;
            }
            foreach (var method in methods)
            {
                allowed.Add(method);
            }
        }

        var headerValue = string.Join(
            ",",
            ChatAccessMethods.Order.Where(allowed.Contains));
        context.Response.StatusCode = StatusCodes.Status200OK;
        context.Response.Headers[AvailableMethodsHeaderName] = headerValue;
        context.Response.ContentLength = 0;
        _metrics_.Record(ChatEventTypes.HeadIntrospected, detail: headerValue);
        _logger_.LogInformation(
            "Default HEAD introspection for path {Path} produced {Methods}",
            context.Request.Path,
            headerValue);
    }

    private static bool HasExplicitHead_(Endpoint endpoint)
    {
        var methods = endpoint.Metadata.GetMetadata<IHttpMethodMetadata>()?.HttpMethods;
        return methods is not null
            && methods.Any(method => string.Equals(method, "HEAD", StringComparison.OrdinalIgnoreCase));
    }

    private static bool RouteMatches_(RoutePattern pattern, PathString path)
    {
        var rawText = pattern.RawText;
        if (string.IsNullOrEmpty(rawText))
        {
            return false;
        }
        var template = TemplateParser.Parse(rawText);
        var matcher = new TemplateMatcher(template, new RouteValueDictionary());
        return matcher.TryMatch(path, new RouteValueDictionary());
    }

    private async Task<bool> EndpointAllowsAsync_(ClaimsPrincipal user, RouteEndpoint endpoint)
    {
        if (endpoint.Metadata.GetMetadata<IAllowAnonymous>() is not null)
        {
            return true;
        }
        var authorizeData = endpoint.Metadata.OfType<IAuthorizeData>().ToArray();
        if (authorizeData.Length == 0)
        {
            return true;
        }
        var policy = await AuthorizationPolicy.CombineAsync(_policyProvider_, authorizeData);
        if (policy is null)
        {
            return true;
        }
        var result = await _authorizationService_.AuthorizeAsync(user, resource: null, policy);
        return result.Succeeded;
    }
}
