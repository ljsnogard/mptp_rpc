using System.Net;

namespace AspNetCoreChat.Tests;

/// <summary>T2.6 浏览器最小页面与静态资源可访问性测试。</summary>
public sealed class BrowserPageTests
{
    /// <summary>
    /// 测试最小浏览器页面与 SignalR 客户端脚本可由真实 Kestrel 端口提供。
    /// - 目标：验证 T2.6 的浏览器入口存在且不依赖外部 CDN。
    /// - 手段：请求 /、/app.js、/vendor/signalr.min.js。
    /// - 判断：均返回 200；首页是 HTML 且包含注册/登录、上传、SignalR 与 SSE 两套入口的标记。
    /// </summary>
    /// <remarks>
    /// Tests that the minimal browser page and vendored SignalR script are served by the real Kestrel port.
    /// - Goal: verify the T2.6 browser entry exists without an external CDN.
    /// - Means: request /, /app.js, and /vendor/signalr.min.js.
    /// - Verdict: all return 200; the home page is HTML and contains markers for auth, upload, and both SignalR and SSE entries.
    /// </remarks>
    [Fact]
    public async Task BrowserPage_IsServed_WithBothRealtimeEntries()
    {
        await using var host = await TestHost.StartAsync();
        var (client, _) = host.NewClient();
        using var _client = client;

        var index = await client.GetAsync("/");
        Assert.Equal(HttpStatusCode.OK, index.StatusCode);
        Assert.Equal("text/html", index.Content.Headers.ContentType?.MediaType);
        var html = await index.Content.ReadAsStringAsync();
        Assert.Contains("vendor/signalr.min.js", html);
        Assert.Contains("registerForm", html);
        Assert.Contains("uploadForm", html);
        Assert.Contains("signalrConnect", html);
        Assert.Contains("sseSubscribe", html);
        Assert.Contains("WebSocket", html);

        Assert.Equal(HttpStatusCode.OK, (await client.GetAsync("/app.js")).StatusCode);
        Assert.Equal(
            HttpStatusCode.OK,
            (await client.GetAsync("/vendor/signalr.min.js")).StatusCode);
    }
}
