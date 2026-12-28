using System.Net;

namespace AspNetCoreChat.Tests;

public sealed class SmokeTests
{
    /// <summary>
    /// 测试真实 Kestrel 端口可以启动并响应健康检查。
    /// - 目标：验证参考应用通过真实 Kestrel 端口启动，不使用 TestServer 模拟。
    /// - 手段：启动 TestHost（--urls 127.0.0.1:0），用 HttpClient 请求 /health。
    /// - 判断：状态码为 200，JSON 中包含 status=ok。
    /// </summary>
    /// <remarks>
    /// Tests that the reference host starts on a real Kestrel port and serves health.
    /// - Goal: verify the reference app runs on a real Kestrel port, not an in-process TestServer.
    /// - Means: start TestHost with --urls 127.0.0.1:0 and GET /health with HttpClient.
    /// - Verdict: HTTP 200 and the JSON body contains status=ok.
    /// </remarks>
    [Fact]
    public async Task Health_ReturnOk_OnRealKestrelPort()
    {
        await using var host = await TestHost.StartAsync();
        var (client, _) = host.NewClient();
        using var _client = client;

        var response = await client.GetAsync("health");

        Assert.Equal(HttpStatusCode.OK, response.StatusCode);
        Assert.Contains("\"status\":\"ok\"", await response.Content.ReadAsStringAsync());
    }
}
