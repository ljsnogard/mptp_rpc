using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.DependencyInjection;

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

        builder.Services.AddControllers();
        builder.Services.AddSingleton<ChatMetrics>();
        builder.Services.AddSingleton<UserStore>();
        builder.Services.AddSingleton<EmoticonStore>();
        builder.Services.AddSingleton<SessionRegistry>();
        builder.Services.AddSingleton<RoomBroker>();
        builder.Services.AddHostedService<SessionCleanupService>();

        var app = builder.Build();

        app.UseDefaultFiles();
        app.UseStaticFiles();
        app.MapControllers();
        app.MapGet("/health", () => Results.Json(new { status = "ok" }));

        return app;
    }
}
