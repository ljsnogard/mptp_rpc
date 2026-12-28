using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Authentication;
using Microsoft.AspNetCore.Authentication.Cookies;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Http;
using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.Routing;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Options;

namespace AspNetCoreChat;

/// <summary>
/// 参考应用的装配入口：宿主、DI、中间件、端点都从这里建立。
/// 测试项目复用它启动真实 Kestrel 端口，而不是使用 TestServer 模拟。
/// </summary>
public static class ChatApp
{
    /// <summary>
    /// 构造 Web 应用；调用方负责 <c>RunAsync</c>/<c>StartAsync</c>。
    /// </summary>
    /// <param name="args">命令行参数（例如 <c>--urls http://127.0.0.1:0</c>）。</param>
    /// <param name="configure">测试或宿主可追加的选项覆写。</param>
    public static WebApplication Build(string[] args, Action<ChatOptions>? configure = null)
    {
        var builder = WebApplication.CreateBuilder(args);

        // 启动失败时 Program 统一输出简短提示；这里避免 Host 再重复打印整段堆栈。
        builder.Logging.AddFilter("Microsoft.Extensions.Hosting.Internal.Host", LogLevel.Critical);

        builder.Services.Configure<ChatOptions>(builder.Configuration.GetSection(ChatOptions.SectionName));
        if (configure is not null)
        {
            builder.Services.Configure<ChatOptions>(configure);
        }

        // 传输层上限故意高于应用层上限（MaxEmoticonBytes）：应用层超限统一返回 400；
        // 越过 Kestrel 上限的请求由框架直接拒绝（观察点：可能是 413，而不是 MPTP 约定的 400）。
        builder.WebHost.ConfigureKestrel(options =>
        {
            options.Limits.MaxRequestBodySize = 2 * 1024 * 1024;
        });

        builder.Services.AddControllers(options =>
            {
                // 请求头分页 → 强类型 HistoryPaging 的显式绑定器（O-12 观察点）。
                options.ModelBinderProviders.Insert(0, new HistoryPagingModelBinderProvider());
                options.Filters.AddService<ActionTraceFilter>();
            })
            // 测试进程的入口程序集是 testhost 而不是 Web 项目；显式加入参考应用程序集，
            // 保证控制器在测试宿主与 dotnet run 下都能被发现。
            .AddApplicationPart(typeof(ChatApp).Assembly)
            .ConfigureApiBehaviorOptions(options =>
            {
                options.InvalidModelStateResponseFactory = context =>
                {
                    var errors = context.ModelState
                        .Where(pair => pair.Value is { Errors.Count: > 0 })
                        .ToDictionary(
                            pair => pair.Key,
                            pair => pair.Value!.Errors
                                .Select(error => string.IsNullOrWhiteSpace(error.ErrorMessage)
                                    ? "invalid value"
                                    : error.ErrorMessage)
                                .ToArray());
                    return new BadRequestObjectResult(new ApiError(
                        "invalid_request",
                        "One or more fields are invalid.",
                        errors));
                };
            });
        builder.Services.AddSingleton<ChatMetrics>();
        builder.Services.AddSingleton<UserStore>();
        builder.Services.AddSingleton<EmoticonStore>();
        builder.Services.AddSingleton<SessionRegistry>();
        builder.Services.AddSingleton<RoomBroker>();
        builder.Services.AddSingleton<EndpointCatalog>();
        builder.Services.AddSingleton<IAuthorizationHandler, ResourceOwnerHandler>();
        builder.Services.AddSingleton<IAuthorizationHandler, SessionDeleteHandler>();
        builder.Services.AddScoped<ActionTraceFilter>();
        builder.Services.AddHostedService<SessionCleanupService>();
        builder.Services.AddSignalR();

        builder.Services.AddAuthentication(CookieAuthenticationDefaults.AuthenticationScheme)
            .AddCookie(options =>
            {
                options.Cookie.Name = "mptp.auth_token";
                options.Cookie.HttpOnly = true;
                options.Cookie.SameSite = SameSiteMode.Lax;
                options.Cookie.SecurePolicy = CookieSecurePolicy.SameAsRequest;
                options.Cookie.IsEssential = true;
                options.SlidingExpiration = false;
                options.ExpireTimeSpan = TimeSpan.FromHours(2);
                options.Events.OnRedirectToLogin = context =>
                {
                    AuthChallenge.Write(context.Response, "login_required");
                    return Task.CompletedTask;
                };
                options.Events.OnRedirectToAccessDenied = context =>
                {
                    context.Response.StatusCode = StatusCodes.Status403Forbidden;
                    context.Response.Headers[AuthChallenge.HeaderName] =
                        "{\"error\":\"forbidden\",\"realm\":\"aspnetcore-chat\"}";
                    return Task.CompletedTask;
                };
                options.Events.OnValidatePrincipal = async context =>
                {
                    var sessions = context.HttpContext.RequestServices
                        .GetRequiredService<SessionRegistry>();
                    var sessionId = context.Principal?.GetSessionId();
                    if (string.IsNullOrEmpty(sessionId)
                        || !sessions.TryGetActive(sessionId, out _))
                    {
                        context.RejectPrincipal();
                        context.HttpContext.RequestServices
                            .GetRequiredService<ChatMetrics>()
                            .Record(ChatEventTypes.SessionRejected, detail: "cookie_rejected");
                        await context.HttpContext.SignOutAsync(
                            CookieAuthenticationDefaults.AuthenticationScheme);
                    }
                };
            });
        builder.Services.AddAuthorization(options =>
        {
            options.AddPolicy(ChatPolicies.ResourceOwner, policy =>
                policy.RequireAuthenticatedUser()
                    .AddRequirements(new ResourceOwnerRequirement()));
            options.AddPolicy(ChatPolicies.SessionDelete, policy =>
                policy.RequireAuthenticatedUser()
                    .AddRequirements(new SessionDeleteRequirement()));
        });

        var app = builder.Build();

        app.UseMiddleware<ExceptionHandlingMiddleware>();
        app.UseDefaultFiles();
        app.UseStaticFiles();
        app.UseWebSockets(new WebSocketOptions
        {
            KeepAliveInterval = TimeSpan.FromSeconds(30),
        });
        app.UseRouting();
        app.UseAuthentication();
        app.UseMiddleware<RequestLogMiddleware>();
        app.UseMiddleware<DefaultHeadIntrospectionMiddleware>();
        app.UseAuthorization();
        app.MapControllers();
        app.MapHub<ChatHub>("/hubs/chat").RequireAuthorization();
        app.MapMethods(
                "/ws/rooms/{roomId}/messages",
                ["GET"],
                async (
                    HttpContext context,
                    long roomId,
                    RoomBroker broker,
                    SessionRegistry sessions,
                    ChatMetrics metrics,
                    IOptions<ChatOptions> options,
                    ILoggerFactory loggerFactory) =>
                {
                    await WebSocketPushEndpoint.HandleAsync(
                        context,
                        roomId,
                        broker,
                        sessions,
                        metrics,
                        options,
                        loggerFactory);
                })
            .RequireAuthorization();
        app.MapGet("/health", () => Results.Json(new { status = "ok" }));

        // 端点数据源来自 WebApplication 的 EndpointRouteBuilder 与 DI 中登记的数据源；
        // 收集在全部映射完成后进行，供默认 Head 自省只读枚举。
        var catalog = app.Services.GetRequiredService<EndpointCatalog>();
        catalog.AddRange(((IEndpointRouteBuilder)app).DataSources);
        catalog.AddRange(app.Services.GetServices<EndpointDataSource>());

        return app;
    }
}
