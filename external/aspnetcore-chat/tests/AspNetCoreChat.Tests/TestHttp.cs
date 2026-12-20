using System.Net;
using System.Net.Http.Json;
using System.Text;
using System.Text.Json;

namespace AspNetCoreChat.Tests;

internal static class TestHttp
{
    public static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web);

    public static StringContent JsonContent(object value)
    {
        return new StringContent(
            JsonSerializer.Serialize(value, JsonOptions),
            Encoding.UTF8,
            "application/json");
    }

    public static Task<HttpResponseMessage> PostJsonAsync(
        this HttpClient client,
        string requestUri,
        object value)
    {
        return client.PostAsync(requestUri, JsonContent(value));
    }

    public static async Task<T> ReadJsonAsync<T>(this HttpResponseMessage response)
    {
        var result = await response.Content.ReadFromJsonAsync<T>(JsonOptions);
        return result ?? throw new InvalidOperationException("响应体为空或无法反序列化");
    }

    public static async Task<AuthResponse> LoginAsync(
        this HttpClient client,
        string username,
        string password)
    {
        var response = await client.PostJsonAsync("auth/login", new { username, password });
        Assert.Equal(HttpStatusCode.OK, response.StatusCode);
        return await response.ReadJsonAsync<AuthResponse>();
    }

    public static string? GetCookieValue(this CookieContainer cookies, Uri baseUri, string name)
    {
        foreach (Cookie cookie in cookies.GetCookies(baseUri))
        {
            if (cookie.Name == name)
            {
                return cookie.Value;
            }
        }
        return null;
    }

    public static string Header(this HttpResponseMessage response, string name)
    {
        return response.Headers.TryGetValues(name, out var values)
            ? string.Join(",", values)
            : string.Empty;
    }
}
