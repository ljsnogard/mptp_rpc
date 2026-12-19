using System.Text.Json;
using Microsoft.AspNetCore.Http;

namespace AspNetCoreChat;

/// <summary>
/// 参考应用的 401 挑战输出：使用框架原生的 WWW-Authenticate，再附一个应用级结构化头，
/// 用来对照 MPTP 的结构化 AuthChallenge；它不是 MPTP 线上格式。
/// </summary>
public static class AuthChallenge
{
    /// <summary>应用级结构化挑战头名（步骤 2 临时约定）。</summary>
    public const string HeaderName = "X-Chat-Auth-Challenge";

    /// <summary>写出 401 与挑战头。</summary>
    public static void Write(HttpResponse response, string error)
    {
        response.StatusCode = StatusCodes.Status401Unauthorized;
        response.Headers["WWW-Authenticate"] = "Cookie realm=\"aspnetcore-chat\"";
        response.Headers[HeaderName] = JsonSerializer.Serialize(new
        {
            error,
            realm = "aspnetcore-chat",
        });
    }
}
