using System.Net;
using AspNetCoreChat;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting.Server;
using Microsoft.AspNetCore.Hosting.Server.Features;
using Microsoft.Extensions.DependencyInjection;

namespace AspNetCoreChat.Tests;

/// <summary>
/// 在测试进程内启动真实 Kestrel 端口的宿主；不复用 TestServer、不启动外部控制台客户端。
/// </summary>
public sealed class TestHost : IAsyncDisposable
{
    private TestHost(WebApplication app, Uri baseUri)
    {
        App = app;
        BaseUri = baseUri;
    }

    /// <summary>被测的 WebApplication。</summary>
    public WebApplication App { get; }

    /// <summary>真实监听地址（以 / 结尾）。</summary>
    public Uri BaseUri { get; }

    /// <summary>启动一份独立状态的真实端口宿主。</summary>
    public static async Task<TestHost> StartAsync(Action<ChatOptions>? configure = null)
    {
        var app = ChatApp.Build(["--urls", "http://127.0.0.1:0"], configure);
        await app.StartAsync();
        var addresses = app.Services.GetRequiredService<IServer>()
            .Features.Get<IServerAddressesFeature>()
            ?.Addresses;
        var address = addresses?.SingleOrDefault()
            ?? throw new InvalidOperationException("未取得 Kestrel 监听地址");
        if (!address.EndsWith('/'))
        {
            address += "/";
        }
        return new TestHost(app, new Uri(address));
    }

    /// <summary>创建带独立 Cookie 容器的 HTTP 客户端。</summary>
    public (HttpClient Client, CookieContainer Cookies) NewClient()
    {
        var cookies = new CookieContainer();
        var handler = new HttpClientHandler
        {
            CookieContainer = cookies,
            UseCookies = true,
            AllowAutoRedirect = false,
        };
        return (new HttpClient(handler) { BaseAddress = BaseUri }, cookies);
    }

    public async ValueTask DisposeAsync()
    {
        await App.StopAsync();
        await App.DisposeAsync();
    }
}
